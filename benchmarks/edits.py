"""Linux: measure the extension process during 25 edits and normal shutdown."""

import argparse
from pathlib import Path
from statistics import median
import tempfile

from scripts.bench import make_workspace
from scripts.bench_session import Session


def sample(binary: Path, files: int) -> tuple[float, float, float]:
    with tempfile.TemporaryDirectory(prefix="rewind-edits-") as root:
        Path(root, "home").mkdir()
        work = make_workspace(root, files)
        with Session([binary], root, work, "initial") as warm:
            warm.turn(think=1.5, change="src/m1/f111.txt")
        warm.check_saved(1)
        report = Path(root, "resource")
        command = ["/usr/bin/time", "-o", report, "-f", "%M %O %U %S", binary]
        with Session(command, root, work, "edits") as active:
            for index in range(25):
                active.turn(change=f"src/m0/f{index}.txt")
        active.check_saved(25)
        rss, blocks, user, system = map(float, report.read_text().split())
        return rss / 1024, blocks / 2048, user + system


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("programs", nargs="+", type=Path)
    parser.add_argument("--files", type=int, default=20_000)
    parser.add_argument("--rounds", type=int, default=4)
    args = parser.parse_args()
    if args.rounds < 1 or args.files < 112:
        parser.error("use at least 112 files and one round")
    runs = {binary.absolute(): [] for binary in args.programs}
    for i in range(args.rounds):
        for binary in reversed(runs) if i % 2 else runs:
            runs[binary].append(sample(binary, args.files))
    for binary, samples in runs.items():
        rss, writes, cpu = map(median, zip(*samples))
        print(f"{binary}: peak RSS {rss:.2f} MiB, filesystem output {writes:.2f} MiB, CPU {cpu:.2f} s")


if __name__ == "__main__":
    main()
