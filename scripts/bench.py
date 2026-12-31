#!/usr/bin/env python3
"""Measure how long pi waits for the rewind extension, without pi and without a model.

    cargo build --release
    python3 scripts/bench.py target/release/pi-rust-rewind [--files 20000] [--rounds 3] [-- ARGS]

ARGS go to the program. The script plays pi over the extension protocol: it sends the events
of a run in pi's order, but only those that the extension subscribes to, and it adds up the
time until each answer. It works in a new temporary directory and removes it.
"""

import argparse
import json
import os
import random
import shutil
import statistics
import subprocess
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


def make_workspace(root, files):
    work = os.path.join(root, "work")
    random.seed(1)
    for number in range(files):
        directory = f"{work}/src/m{number // 100}"
        os.makedirs(directory, exist_ok=True)
        line = f"line {number} {int(random.random() * 1e9)}\n"
        with open(f"{directory}/f{number}.txt", "w") as file:
            file.write(line * random.randint(20, 300))
    git = "git init -q && git add -A && git -c user.name=t -c user.email=t@example.com commit -qm i"
    subprocess.run(git, shell=True, cwd=work, check=True)
    return work


class Session:
    """One pi session with its own process of the extension."""

    def __init__(self, command, root, work, name):
        self.work = work
        self.entries = []
        self.next_id = 0
        self.agent = os.path.join(root, "agent")
        os.makedirs(self.agent, exist_ok=True)
        file = os.path.join(root, f"{name}.jsonl")
        open(file, "w").close()
        env = {key: value for key, value in os.environ.items() if not key.startswith("PI_")}
        env["HOME"] = os.path.join(root, "home")
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=subprocess.DEVNULL, text=True, cwd=work, env=env)
        self.ctx = {"cwd": work, "mode": "rpc", "hasUI": False, "isProjectTrusted": True,
                    "sessionFile": file, "sessionId": name, "isIdle": True}
        init = self.call("initialize", {
            "protocolVersion": 1, "piVersion": "0.13.9", "cwd": work, "agentDir": self.agent,
            "extensionPath": "native:bench/rewind", "platform": "linux", "mode": "rpc",
            "hasUI": False, "flags": {}, "features": []})
        self.events = set(init["events"])
        self.send({"jsonrpc": "2.0", "method": "initialized", "params": {}})
        self.event("session_start", {"reason": "startup"})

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
                return message.get("result")

    def event(self, name, event):
        """Milliseconds that pi waits for the answer; 0 when the extension does not listen."""
        if name not in self.events:
            return 0.0
        start = time.perf_counter()
        self.call("event", {"name": name, "event": {"type": name, **event}, "ctx": self.ctx})
        return (time.perf_counter() - start) * 1000

    def turn(self, tool="bash", think=0.0, change=None):
        """The waits before the tool runs and at the end of the run."""
        before = self.event("input", {"text": "x", "source": "rpc"})
        before += self.event("before_agent_start", {"prompt": "x"})
        before += self.event("agent_start", {})
        self.add({"type": "message", "message": {"role": "user", "content": "x"}})
        before += self.event("message_start", {"message": {"role": "assistant", "content": []}})
        time.sleep(think)
        call = {"toolName": tool, "toolCallId": "1", "input": {"command": "x"}}
        before += self.event("tool_call", call)
        if change:
            with open(f"{self.work}/{change}", "a") as file:
                file.write("changed\n")
        after = self.event("agent_end", {"messages": []})
        return before, after

    def close(self):
        self.event("session_shutdown", {"reason": "quit"})
        self.call("shutdown", {})
        self.process.stdin.close()
        self.process.wait(timeout=30)


def megabytes(path, *options):
    result = subprocess.run(["du", "-sk", *options, path], capture_output=True, text=True, check=True)
    return int(result.stdout.split()[0]) / 1024


def run(command, files):
    """One round: a new store and two sessions. Returns the waits by case and the sizes."""
    root = tempfile.mkdtemp(prefix="rewind-bench-")
    try:
        os.makedirs(os.path.join(root, "home"))
        work = make_workspace(root, files)
        waits = {case: [] for case in CASES}

        first = Session(command, root, work, "first")
        waits[CASES[0]].append(first.turn(change="src/m0/f0.txt")[0])
        first.close()
        shutil.rmtree(first.agent)
        first = Session(command, root, work, "first")
        waits[CASES[1]].append(first.turn(think=1.5, change="src/m0/f1.txt")[0])
        first.close()

        second = Session(command, root, work, "second")
        waits[CASES[2]].append(second.turn(change="src/m0/f2.txt")[0])
        for number in range(5):
            before, after = second.turn(change=f"src/m1/f{100 + number}.txt")
            waits[CASES[3]].append(before)
            waits[CASES[4]].append(after)
        for _ in range(3):
            waits[CASES[5]].append(second.turn()[1])
        for _ in range(3):
            waits[CASES[6]].append(sum(second.turn(tool="read")))
        saved = sum(entry["type"] == "custom" for entry in second.entries)
        second.close()
        if saved < 6:
            raise SystemExit(f"the session has only {saved} checkpoints, so the numbers mean nothing")
        return waits, megabytes(second.agent), megabytes(work, "--exclude=.git")
    finally:
        shutil.rmtree(root)


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawTextHelpFormatter)
    parser.add_argument("program")
    parser.add_argument("args", nargs="*", help="arguments of the program, after --")
    parser.add_argument("--files", type=int, default=20000)
    parser.add_argument("--rounds", type=int, default=3)
    options = parser.parse_args()
    command = [os.path.abspath(options.program), *options.args]
    waits = {case: [] for case in CASES}
    for _ in range(options.rounds):
        round_waits, store, work = run(command, options.files)
        for case, values in round_waits.items():
            waits[case].extend(values)
    print(f"{options.files} files, {work:.0f} MB, {options.rounds} rounds")
    print(f"{'case':<52}{'median':>10}{'max':>10}")
    for case, values in waits.items():
        print(f"{case:<52}{statistics.median(values):>7.1f} ms{max(values):>7.1f} ms")
    print(f"{'store after two sessions':<52}{store:>7.0f} MB")


if __name__ == "__main__":
    main()
