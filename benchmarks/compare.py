"""Measure real pi turns, recorded checkpoints, and extra disk use on Linux or macOS."""

import argparse
import csv
import json
import os
from pathlib import Path
import platform
import shlex
import shutil
import subprocess
import sys
import tempfile
import time

from .host import Host, configure, model
from .verify import ledger, originals, verify
from .workloads import CASES, SOURCE, environment, git, measure, populate, prepare

BACKENDS = ("rewind", "ayulab", "tduyng", "rust-only", "node-only")
PAIRED = ("rewind", "baseline", "tduyng")
PEERS = {"ayulab": "0.4.6", "tduyng": "0.0.7"}
FIELDS = ["round", "case", "backend", "session", "source_files", "source_bytes", "source_disk",
          "store_files", "store_bytes", "store_disk", "git_files", "git_bytes", "git_disk",
          "custom_bytes", "turn_us"]


def command(options, backend):
    if backend in ("rewind", "baseline", "rust-only"):
        return [options.rust_pi, "--mode", "rpc", "--approve"]
    cmd = [options.node_pi, "--mode", "rpc", "--no-extensions"]
    if backend in PEERS:
        package = options.packages / f"@{backend}" / "pi-rewind"
        manifest = json.loads((package / "package.json").read_text())
        if (manifest["name"], manifest["version"]) != (f"@{backend}/pi-rewind", PEERS[backend]):
            raise ValueError(f"Unexpected package at {package}")
        cmd.extend(["-e", package / manifest["pi"]["extensions"][0]])
    return cmd


def run(options, server, root, backend, case, number):
    home, work = root / "home", root / "work"
    agent = home / ".pi/agent"
    native = {"rewind": options.native, "baseline": options.baseline}.get(backend)
    configure(agent, server.server_port, native)
    store = agent / ("ayu/checkpoints" if backend == "ayulab" else "ext/rewind")
    target = populate(work, case)
    # The paired runs cover the engine's whole-second timestamp window.
    settle_at = time.monotonic() + (3.1 if options.baseline else 2.1)
    size = measure(work)
    expected = originals(work, native is not None)
    versions = [(work / target).read_bytes()]
    prepare(work, case)
    initial_git = measure(work / ".git")
    head = git(work, "rev-parse", "HEAD")
    index = git(work, "ls-files", "--stage")
    refs = git(work, "for-each-ref") if native else None
    sessions, rows = [], []
    time.sleep(max(0, settle_at - time.monotonic()))
    for session in (1, 2):
        server.requests = 0
        server.commands = []
        times = []
        for _ in range(options.turns):
            line = f"edit-{len(versions):04d}"
            print_line = f"printf '%s\\n' {line}"
            addition = line.encode() + b"\n"
            if case == "prepend":
                server.commands.append(f"{print_line} > next && dd if=data.bin bs=65536 "
                                       "2>/dev/null >> next && mv next data.bin")
                versions.append(addition + versions[-1])
            else:
                server.commands.append(f"{print_line} >> {shlex.quote(target)}")
                versions.append(versions[-1] + addition)
        with Host(command(options, backend), work, environment(home)) as host:
            sessions.append(host.ready())
            for turn in range(options.turns):
                step = (session - 1) * options.turns + turn + 1
                times.append(host.edit(f"change {step}") // 1000)
                if (work / target).read_bytes() != versions[step]:
                    raise RuntimeError(f"Incorrect edit {step}")
        if server.requests != 2 * options.turns:
            raise RuntimeError(f"Unexpected model request count: {server.requests}")
        data = measure(store)
        extra = measure(work / ".git") - initial_git
        if git(work, "rev-parse", "HEAD") != head or git(work, "ls-files", "--stage") != index:
            raise RuntimeError("HEAD or the staged files changed")
        if native and git(work, "for-each-ref") != refs:
            raise RuntimeError("Native checkpoint changed Git refs")
        rows.append([number, case, backend, session, size.files, size.logical, size.allocated,
                     data.files, data.logical, data.allocated, extra.files, extra.logical,
                     extra.allocated, sum(map(ledger, sessions)), " ".join(map(str, times))])
    if native or backend in PEERS:
        verify("rewind" if native else backend, work, store, sessions, expected, target, versions)
    if options.save_stores and backend == "rewind" and number == 1:
        shutil.copytree(store, options.save_stores / case)
    return rows


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--native", required=True, type=Path, help="pi-rust-rewind executable")
    parser.add_argument("--rust-pi", type=Path, required=True, help="pi-rust executable")
    parser.add_argument("--node-pi", type=Path, help="upstream pi executable")
    parser.add_argument("--packages", type=Path, help="peer node_modules directory")
    parser.add_argument("--cases", choices=CASES, nargs="+", default=CASES)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--backends", choices=BACKENDS, nargs="+", default=BACKENDS)
    mode.add_argument("--baseline", type=Path, help="rotate native, a previous native binary and Tduyng")
    parser.add_argument("--rounds", type=int, default=5)
    parser.add_argument("--turns", type=int, default=5, help="edits per session")
    parser.add_argument("--save-stores", type=Path, help="copy first-round native stores for packing trials")
    options = parser.parse_args()
    if options.baseline:
        options.backends = PAIRED
    if not hasattr(os.stat_result, "st_blocks"):
        parser.error("this comparison requires POSIX st_blocks")
    if options.turns < 1 or options.rounds < 1:
        parser.error("turns and rounds must be positive")
    if any(b in options.backends for b in (*PEERS, "node-only")) and not options.node_pi:
        parser.error("provide --node-pi to run upstream pi")
    if any(b in options.backends for b in PEERS) and not options.packages:
        parser.error("provide --packages to run the npm extensions")
    for name in ("native", "baseline", "rust_pi", "node_pi", "packages"):
        path = getattr(options, name)
        if path:
            setattr(options, name, path.absolute())
    print(f"{platform.platform()} | Python {platform.python_version()} | source {SOURCE}", file=sys.stderr)
    for executable in ("git", options.rust_pi, options.node_pi):
        if executable:
            version = subprocess.check_output([executable, "--version"], text=True)
            print(f"{executable}: {version.strip()}", file=sys.stderr)
    out = csv.writer(sys.stdout, lineterminator="\n")
    out.writerow(FIELDS)
    with model() as server:
        for i in range(options.rounds):
            order = options.backends[i % len(options.backends):] + options.backends[:i % len(options.backends)]
            for case in options.cases:
                for backend in order:
                    print(f"[{i + 1}/{options.rounds}] {case} {backend}", file=sys.stderr, flush=True)
                    with tempfile.TemporaryDirectory(prefix="rewind-compare-") as directory:
                        out.writerows(run(options, server, Path(directory), backend, case, i + 1))
                        sys.stdout.flush()


if __name__ == "__main__":
    main()
