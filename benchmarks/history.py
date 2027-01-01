"""Measure a 4,000-file store as five sessions add 220 edits, without daily cleanup."""

import argparse
from pathlib import Path
from statistics import median
import tempfile
import time

from scripts.bench import check_restore, make_workspace
from scripts.bench_session import Session

from .workloads import measure


def history(binary: Path):
    print(binary)
    with tempfile.TemporaryDirectory(prefix="rewind-history-") as folder:
        Path(folder, "home").mkdir()
        work = make_workspace(folder, 4_000)
        time.sleep(3.1)
        prior = 0
        for edits in (10, 90, 10, 100, 10):
            with Session([binary], folder, work, f"hist-{prior}") as session:
                waits = []
                for i in range(edits):
                    # The restore picker needs a unique prompt for the last edit.
                    target = "src/m0/f1.txt" if i == edits - 1 else "src/m0/f0.txt"
                    before = (Path(work) / target).read_bytes()
                    waits.append(sum(session.turn(change=target)))
                if edits == 10:
                    check_restore(session, target, before, {})
            session.check_saved(edits)
            prior += edits
            if edits == 10:
                store = measure(Path(session.agent) / "ext/rewind")
                print(f"{prior} edits: first {waits[0]:.1f} ms, later {median(waits[1:]):.1f} ms, "
                      f"{store.files} files, {store.allocated / 1024**2:.2f} MiB")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("programs", nargs="+", type=Path)
    for program in parser.parse_args().programs:
        history(program.absolute())
