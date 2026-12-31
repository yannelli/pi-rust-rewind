#!/usr/bin/env python3
"""Measure how long pi waits for the rewind extension, without pi and without a model.

    cargo build --release
    python3 scripts/bench.py target/release/pi-rust-rewind --rewind [--files 20000] [--rounds 3]

For releases before 0.7.0 omit --rewind. Arguments after -- go to the program.
The script plays pi over the extension protocol in a temporary workspace. It measures
only events the extension listens to. Dialog replies are immediate.
"""

import argparse
import json
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

CASES = [
    "tool wait, first session ever, tool at once",
    "tool wait, first session ever, model thinks 1.5 s",
    "tool wait, first turn of a later session",
    "tool wait, later turns",
    "end of a turn with changes",
    "end of a turn without changes",
    "turn without a tool that can change files",
]
RESTORE = "restore the last edit (including preview)"
UNDO = "undo the restore (including preview)"
PICKER = "list 1,000 identical prompts"
REOPEN = "reopen a one-file project sharing the store"
RECENT = "tool wait with an unsettled 16 MiB file"


def make_workspace(root, files):
    work = os.path.join(root, "work")
    random.seed(1)
    for number in range(files):
        directory = f"{work}/src/m{number // 100}"
        os.makedirs(directory, exist_ok=True)
        line = f"line {number} {int(random.random() * 1e9)}\n"
        with open(f"{directory}/f{number}.txt", "w") as file:
            file.write(line * random.randint(20, 300))
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    commit = ["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "i"]
    for args in (["init", "-q"], ["add", "-A"], commit):
        subprocess.run(["git", *args], cwd=work, env=env, check=True)
    return work


class Session:
    """One pi session with its own process of the extension."""

    def __init__(self, command, root, work, name):
        self.work = work
        self.entries = []
        self.picks = []
        self.options = []
        self.next_id = 0
        self.agent = os.path.join(root, "agent")
        os.makedirs(self.agent, exist_ok=True)
        file = os.path.join(root, f"{name}.jsonl")
        open(file, "w").close()
        env = {key: value for key, value in os.environ.items() if not key.startswith("PI_")}
        env["HOME"] = env["USERPROFILE"] = os.path.join(root, "home")
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        encoding="utf-8", cwd=work, env=env)
        self.ctx = {"cwd": work, "mode": "rpc", "hasUI": True, "isProjectTrusted": True,
                    "sessionFile": file, "sessionId": name, "isIdle": True}
        init = self.call("initialize", {
            "protocolVersion": 1, "piVersion": "0.13.9", "cwd": work, "agentDir": self.agent,
            "extensionPath": "native:bench/rewind", "platform": sys.platform, "mode": "rpc",
            "hasUI": True, "flags": {}, "features": []})
        self.events = set(init["events"])
        self.send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
        self.event("session_start", {"reason": "startup"})

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, traceback):
        if exc_type is None:
            self.event("session_shutdown", {"reason": "quit"})
            self.call("shutdown", {})
        else:
            self.process.kill()
        self.process.communicate(timeout=30)
        if exc_type is None and self.process.returncode:
            raise RuntimeError("extension failed during shutdown")

    def send(self, message):
        self.process.stdin.write(json.dumps(message) + "\n")
        self.process.stdin.flush()

    def add(self, entry):
        parent = self.entries[-1]["id"] if self.entries else None
        self.entries.append({"id": f"e{len(self.entries)}", "parentId": parent, **entry})

    def serve(self, method, params):
        if method in ("session.getEntries", "session.getBranch"):
            return self.entries
        if method == "session.appendEntry":
            self.add({"type": "custom", **params})
        if method == "register.events":
            self.events.update(params["events"])
        if method in ("ctx.isIdle", "ui.confirm"):
            return True
        if method == "ui.select":
            self.options = params["options"]
            if self.picks:
                prefix = self.picks.pop(0)
                return next((option for option in self.options if option.startswith(prefix)), None)
        return None

    def call(self, method, params):
        self.next_id += 1
        me = self.next_id
        self.send({"jsonrpc": "2.0", "id": me, "method": method, "params": params})
        while True:
            message = json.loads(self.process.stdout.readline())
            if "method" in message:
                result = self.serve(message["method"], message.get("params") or {})
                if "id" in message:
                    self.send({"jsonrpc": "2.0", "id": message["id"], "result": result})
            elif message.get("id") == me:
                if "error" in message:
                    raise RuntimeError(message["error"])
                return message.get("result")

    def event(self, name, event):
        """Milliseconds that pi waits for the answer; 0 when the extension does not listen."""
        if name not in self.events:
            return 0.0
        start = time.perf_counter()
        self.call("event", {"name": name, "event": {"type": name, **event}, "ctx": self.ctx})
        return (time.perf_counter() - start) * 1000

    def prompt(self, text):
        message = {"role": "user", "content": text, "timestamp": time.time_ns() // 1_000_000}
        self.add({"type": "message", "message": message})

    def turn(self, tool="bash", think=0.0, change=None):
        """The waits before the tool runs and at the end of the run."""
        prompt = change or "x"
        before = self.event("input", {"text": prompt, "source": "rpc"})
        before += self.event("before_agent_start", {"prompt": prompt})
        before += self.event("agent_start", {})
        self.prompt(prompt)
        before += self.event("message_start", {"message": {"role": "assistant", "content": []}})
        time.sleep(think)
        call = {"toolName": tool, "toolCallId": "1", "input": {"command": "x"}}
        before += self.event("tool_call", call)
        if change:
            with open(f"{self.work}/{change}", "a") as file:
                file.write("changed\n")
        after = self.event("agent_end", {"messages": []})
        return before, after

    def rewind(self, *picks):
        self.picks = list(picks)
        self.options = []
        start = time.perf_counter()
        self.call("command.run", {"name": "rewind", "args": "", "ctx": self.ctx})
        elapsed = (time.perf_counter() - start) * 1000
        if self.picks:
            raise RuntimeError(f"missing /rewind dialog for {self.picks[0]}")
        return elapsed

    def check_saved(self, expected):
        saved = sum(entry.get("customType") in ("rewind-turn", "pi-checkpoint") for entry in self.entries)
        if saved < expected:
            raise RuntimeError(f"only {saved} of {expected} checkpoints saved")


def megabytes(path):
    # POSIX reports allocated blocks. On Windows report file lengths instead.
    def size(item):
        stat = os.stat(item)
        return stat.st_blocks * 512 if hasattr(stat, "st_blocks") else stat.st_size

    return sum(size(os.path.join(base, file)) for base, _, files in os.walk(path) for file in files) / 2**20


def check_restore(session, change, before, waits):
    path = Path(session.work, change)
    after = path.read_bytes()
    waits[RESTORE] = [session.rewind(change + " (", "Files only")]
    if before == after or path.read_bytes() != before:
        raise RuntimeError("/rewind did not restore the original bytes")
    waits[UNDO] = [session.rewind("Undo the last file restore")]
    if path.read_bytes() != after:
        raise RuntimeError("undo did not restore the edited bytes")


def shared_store(command, root, waits):
    small = os.path.join(root, "small")
    os.mkdir(small)
    Path(small, "one").write_text("before")
    with Session(command, root, small, "small") as first:
        first.turn(change="one")
        first.check_saved(1)
    with Session(command, root, small, "reopened") as second:
        waits[REOPEN] = [second.turn(change="one")[0]]
        second.check_saved(1)
        for _ in range(1000):
            second.prompt("try again")
        waits[PICKER] = [second.rewind()]
        if len(set(second.options)) != 1001:
            raise RuntimeError("/rewind did not list every message with a unique label")

    # Keep the timestamp too recent to trust for all ten scans, even on slower machines.
    binary = Path(small, "recent.bin")
    binary.write_bytes(b"x" * (16 * 1024**2))
    future = time.time() + 60
    os.utime(binary, (future, future))
    with Session(command, root, small, "recent") as recent:
        recent.turn(change="one")
        recent.check_saved(1)
        waits[RECENT] = [recent.turn()[0] for _ in range(5)]


def run(command, files, rewind=False):
    """One round with a fresh store. Returns the waits by case and the sizes."""
    with tempfile.TemporaryDirectory(prefix="rewind-bench-") as root:
        os.makedirs(os.path.join(root, "home"))
        work = make_workspace(root, files)
        waits = {case: [] for case in CASES}

        with Session(command, root, work, "first") as first:
            waits[CASES[0]].append(first.turn(change="src/m0/f0.txt")[0])
            first.check_saved(1)
        shutil.rmtree(first.agent)
        with Session(command, root, work, "first") as first:
            waits[CASES[1]].append(first.turn(think=1.5, change="src/m0/f1.txt")[0])
            first.check_saved(1)

        with Session(command, root, work, "second") as second:
            waits[CASES[2]].append(second.turn(change="src/m0/f2.txt")[0])
            start = 100 if files >= 105 else 3
            for index in range(start, start + 5):
                change = f"src/m{index // 100}/f{index}.txt"
                original = Path(work, change).read_bytes()
                before, after = second.turn(change=change)
                waits[CASES[3]].append(before)
                waits[CASES[4]].append(after)
            for _ in range(3):
                waits[CASES[5]].append(second.turn()[1])
            for _ in range(3):
                waits[CASES[6]].append(sum(second.turn(tool="read")))
            second.check_saved(6)
            if rewind:
                check_restore(second, change, original, waits)
        store = megabytes(second.agent)
        if rewind:
            shared_store(command, root, waits)
        return waits, store, megabytes(os.path.join(work, "src"))


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    parser.add_argument("program")
    parser.add_argument("args", nargs="*", help="arguments of the program, after --")
    parser.add_argument("--files", type=int, default=20000)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--baseline", help="compare another build, alternating which runs first")
    parser.add_argument("--rewind", action="store_true",
                        help="also verify restore, undo, the picker and a shared store")
    options = parser.parse_intermixed_args()
    if options.files < 8 or options.rounds < 1:
        parser.error("use at least 8 files and 1 round")
    programs = [options.baseline, options.program] if options.baseline else [options.program]
    waits = {program: {} for program in programs}
    stores = {program: [] for program in programs}
    for _ in range(options.rounds):
        for program in programs:
            command = [os.path.abspath(program), *options.args]
            times, store, work = run(command, options.files, options.rewind)
            stores[program].append(store)
            for case, values in times.items():
                waits[program].setdefault(case, []).extend(values)
        programs.reverse()

    unit = "MiB allocated" if hasattr(os.stat_result, "st_blocks") else "MiB of content"
    print(f"{options.files} files, {work:.1f} {unit}, {options.rounds} rounds")
    for program, cases in waits.items():
        if options.baseline:
            print(program)
        print(f"{'case':<52}{'median':>10}{'max':>10}")
        for case, values in cases.items():
            print(f"{case:<52}{statistics.median(values):>7.1f} ms{max(values):>7.1f} ms")
        print(f"{'store after two sessions':<52}{statistics.median(stores[program]):>7.1f} {unit}")


if __name__ == "__main__":
    main()
