"""Render tables from the session and pack CSVs. Refuse missing or unmatched runs."""

import argparse
import csv
from itertools import product
from pathlib import Path
from statistics import median

from . import METHODS
from .compare import BACKENDS, PAIRED
from .workloads import CASES

LABELS = ("Source", "Untracked", "Tiny files", "20,000 files", "Text", "Binary", "Prepend")
MIB = 1024**2


def rows(file):
    with file.open(newline="") as data:
        return list(csv.DictReader(data))


def total(records, field):
    return median(int(r[f"store_{field}"]) + int(r[f"git_{field}"]) for r in records)


def sessions(data, backends=BACKENDS):
    groups = {(r["case"], r["backend"], int(r["round"]), int(r["session"])): r for r in data}
    rounds = range(1, 1 + max(key[2] for key in groups))
    if len(groups) != len(data) or set(groups) != set(product(CASES, backends, rounds, (1, 2))):
        raise ValueError("Expected two sessions per tool, case and round")
    lengths = {len(row["turn_us"].split()) for row in data}
    if len(lengths) != 1 or min(lengths) < 2:
        raise ValueError("Need matched sessions of at least two turns")
    for case in CASES:
        inputs = {(r["source_files"], r["source_bytes"]) for r in data if r["case"] == case}
        if len(inputs) != 1:
            raise ValueError(f"Unmatched workspaces: {case}")
        for tool in backends:
            first = [groups[case, tool, i, 1] for i in rounds]
            second = [groups[case, tool, i, 2] for i in rounds]
            times = [int(t) for row in first + second for t in row["turn_us"].split()[1:]]
            yield (case, tool), (
                median(int(r["turn_us"].split()[0]) for r in first) / 1000,
                median(int(r["turn_us"].split()[0]) for r in second) / 1000,
                median(times) / 1000,
                total(first, "disk") / MIB, total(second, "disk") / MIB,
                total(second, "bytes") / MIB, total(second, "files"))


def check_trials(trials):
    keys = {(r["case"], r["method"], int(r["round"])) for r in trials}
    rounds = range(1, 1 + max(key[2] for key in keys))
    expected = set(product(CASES, METHODS, rounds))
    expected.update((case, "loose", 0) for case in CASES)
    if not rounds or len(keys) != len(trials) or keys != expected:
        raise ValueError("Missing or repeated pack measurements")


def table_row(*fields):
    print("|", " | ".join(map(str, fields)), "|")


def paired(results):
    table_row("Case", "Engine", "First ms", "Reopen ms", "Later ms", "Disk MiB", "Files")
    table_row("---", "---", *(["---:"] * 5))
    for case, label in zip(CASES, LABELS, strict=True):
        for tool in PAIRED:
            first, reopen, later, _, disk, _, files = results[case, tool]
            table_row(label, tool, f"{first:.1f}", f"{reopen:.1f}", f"{later:.1f}",
                      f"{disk:.2f}", f"{files:,}")


def report(session_file: Path, pack_file: Path | None):
    data = rows(session_file)
    if any(row["backend"] == "baseline" for row in data):
        if pack_file:
            raise ValueError("Offline packing only applies to loose stores")
        paired(dict(sessions(data, PAIRED)))
        return
    results = dict(sessions(data))
    table_row("Case", "Rewind", "Ayulab", "Tduyng", "Rust host", "Node host")
    table_row("---", *(["---:"] * 5))
    for case, label in zip(CASES, LABELS, strict=True):
        table_row(label, *(f"{results[case, tool][2]:.1f}" for tool in BACKENDS))
    print()
    table_row("Case", "Tool", "First ms", "Reopen ms", "Disk 1", "Disk 2", "Content 2", "Files 2")
    table_row("---", "---", *(["---:"] * 6))
    for case, label in zip(CASES, LABELS, strict=True):
        for tool in BACKENDS[:3]:
            first, reopen, _, one, two, size, files = results[case, tool]
            table_row(label, tool, f"{first:.1f}", f"{reopen:.1f}", f"{one:.2f}", f"{two:.2f}",
                      f"{size:.2f}", f"{files:,}")
    if pack_file:
        trials = rows(pack_file)
        check_trials(trials)
        print()
        table_row("Case", "Loose", "Raw", "Zstd", "Fixed", "Gear", "Anchors", "Files")
        table_row("---", *(["---:"] * 7))
        for case, label in zip(CASES, LABELS, strict=True):
            values = [r for r in trials if r["case"] == case]
            sizes = [median(int(r["allocated"]) for r in values if r["method"] == method) / MIB
                     for method in ("loose", *METHODS)]
            counts = {r["files"] for r in values if r["method"] != "loose"}
            count, = counts
            table_row(label, *(f"{size:.2f}" for size in sizes), count)
        print()
        table_row("Case", "Raw", "Zstd", "Fixed", "Gear", "Anchors")
        table_row("---", *(["---:"] * 5))
        for case, label in zip(CASES, LABELS, strict=True):
            costs = []
            for method in METHODS:
                runs = [r for r in trials if r["case"] == case and r["method"] == method]
                costs.append(" / ".join(f"{median(int(r[k]) for r in runs)/1000:.1f}"
                                        for k in ("build_us", "read_us")))
            table_row(label, *costs)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sessions", type=Path)
    parser.add_argument("packs", type=Path, nargs="?")
    args = parser.parse_args()
    report(args.sessions, args.packs)
