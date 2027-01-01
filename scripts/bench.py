#!/usr/bin/env python3
"""Measure how long pi waits for the rewind extension, without pi and without a model.

    cargo build --release
    python3 scripts/bench.py target/release/pi-rust-rewind --rewind [--files 20000] [--rounds 3]

For releases before 0.7.0 omit --rewind. Arguments after -- go to the program.
The script plays pi over the extension protocol in a temporary workspace. It measures
only events the extension listens to. Dialog replies are immediate.
"""

import argparse
import os
from pathlib import Path
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

if __package__:
    from .bench_session import Session
else:
    from bench_session import Session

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


def write_files(work, files):
    rng = random.Random(1)
    for number in range(files):
        directory = f"{work}/src/m{number // 100}"
        os.makedirs(directory, exist_ok=True)
        line = f"line {number} {int(rng.random() * 1e9)}\n"
        with open(f"{directory}/f{number}.txt", "w") as file:
            file.write(line * rng.randint(20, 300))


def make_workspace(root, files):
    work = os.path.join(root, "work")
    write_files(work, files)
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
    commit = ["-c", "user.name=t", "-c", "user.email=t@example.com", "commit", "-qm", "i"]
    for args in (["init", "-q"], ["add", "-A"], commit):
        subprocess.run(["git", *args], cwd=work, env=env, check=True)
    return work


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

        # A late agent_end can still append its checkpoint during session_shutdown.
        with Session(command, root, work, "immediate") as first:
            waits[CASES[0]].append(first.turn(change="src/m0/f0.txt")[0])
        first.check_saved(1)
        shutil.rmtree(first.agent)
        with Session(command, root, work, "warmup") as first:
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
    for index in range(options.rounds):
        for program in programs:
            if options.baseline:
                print(f"Round {index + 1}/{options.rounds}: {program}", file=sys.stderr, flush=True)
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
