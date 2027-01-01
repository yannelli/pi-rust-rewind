"""Check actual /rewind and undo across a native extension upgrade and restarts."""

import argparse
from pathlib import Path
import random
import tempfile

from .host import Host, configure, install_native, model
from .verify import entries
from .workloads import environment, git, prepare


def git_state(work: Path) -> tuple[bytes, ...]:
    return (git(work, "rev-parse", "HEAD"), git(work, "ls-files", "--stage"),
            git(work, "for-each-ref"))


def check_upgrade(pi: Path, previous: Path, candidate: Path, root: Path, server):
    work, home = root / "work", root / "home"
    agent = home / ".pi/agent"
    work.mkdir()
    configure(agent, server.server_port, previous)
    target = work / "records.dat"
    ignored = work / "ignored.txt"
    original = random.Random(42).randbytes(2 * 1024**2)
    target.write_bytes(original)
    (work / ".gitignore").write_text("ignored.txt\n")
    ignored.write_text("keep")
    for i in range(40):
        (work / f"file-{i}").write_text(f"file {i}\n" * 256)
    prepare(work, "source")
    staged = work / "file-0"
    staged.write_text("staged")
    git(work, "add", "file-0")
    staged.write_text("unstaged")
    state = git_state(work)

    def check(value: bytes):
        if target.read_bytes() != value or staged.read_text() != "unstaged":
            raise ValueError("Restored bytes differ")
        if git_state(work) != state or ignored.read_text() != "keep":
            raise ValueError("Git or ignored content changed")

    server.requests = 0
    server.commands = ["printf old >> records.dat", "printf new >> records.dat"]
    command = [pi, "--mode", "rpc", "--approve"]
    env = environment(home)
    with Host(command, work, env) as old:
        session = old.ready()
        old.edit("before upgrade")
        check(original + b"old")

    install_native(agent / "package", candidate)
    command.append("--continue")
    with Host(command, work, env) as new:
        if new.ready() != session:
            raise ValueError("Upgrade did not resume the original session")
        new.edit("after upgrade")
        check(original + b"oldnew")
        new.rewind("before upgrade (", "Files only")
        check(original)

    with Host(command, work, env) as resumed:
        if resumed.ready() != session:
            raise ValueError("Restart did not resume the original session")
        resumed.rewind("Undo the last file restore", "yes")
        check(original + b"oldnew")
        target.write_bytes(original + b"manual")
        resumed.rewind("after upgrade (", "Files only")
        check(original + b"old")
        resumed.rewind("Undo the last file restore", "yes")
        check(original + b"manual")
    types = [e["customType"] for e in entries(session) if e.get("type") == "custom"]
    if server.requests != 4 or types not in (["pi-checkpoint", "rewind-turn"], ["rewind-turn"] * 2):
        raise ValueError(f"Unexpected checkpoints: {types}")
    print(f"Verified {previous.name} → {candidate.name}: {types}, restore, restart, undo and Git")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust-pi", type=Path, required=True)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("previous", type=Path, nargs="+")
    args = parser.parse_args()
    with model() as server:
        for previous in args.previous:
            with tempfile.TemporaryDirectory(prefix="rewind-upgrade-") as directory:
                check_upgrade(args.rust_pi.absolute(), previous.absolute(), args.candidate.absolute(),
                              Path(directory), server)
