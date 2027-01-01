"""Generate identical, standalone projects and count persistent files, not writes."""

from dataclasses import dataclass
import io
import os
from pathlib import Path
import random
import subprocess
import tarfile

from scripts.bench import write_files

SOURCE = "f18c87e45e3b34381b9a8ababcf4e19384f83da1"  # v0.7.0
CASES = ("source", "untracked", "tiny", "lines", "text", "binary", "prepend")


def environment(home: Path) -> dict[str, str]:
    return dict(PATH=os.environ["PATH"], HOME=str(home), LANG="C.UTF-8", PI_OFFLINE="1",
                PI_CODING_AGENT_DIR=str(home / ".pi/agent"), GIT_CONFIG_GLOBAL=os.devnull,
                GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_COUNT="1", GIT_CONFIG_KEY_0="gc.auto",
                GIT_CONFIG_VALUE_0="0", GIT_AUTHOR_NAME="bench", GIT_COMMITTER_NAME="bench",
                GIT_AUTHOR_EMAIL="bench@example.org", GIT_COMMITTER_EMAIL="bench@example.org")


def git(work: Path, *args: str) -> bytes:
    return subprocess.check_output(["git", *args], cwd=work, env=environment(work.parent / "home"))


def populate(work: Path, case: str) -> str:
    work.mkdir()
    if case in ("source", "untracked"):
        repo = Path(__file__).resolve().parents[1]
        archive = git(repo, "archive", SOURCE)
        with tarfile.open(fileobj=io.BytesIO(archive)) as files:
            files.extractall(work, filter="data")
        return "README.md"
    if case == "lines":
        write_files(work, 20_000)
        return "src/m0/f0.txt"
    if case == "tiny":
        for i in range(4096):
            file = work / f"src/m{i // 64}/f{i}.txt"
            file.parent.mkdir(parents=True, exist_ok=True)
            file.write_bytes(f"record {i:08d}\n".encode() * 8)
        return "src/m0/f0.txt"
    rng = random.Random(1)
    if case == "text":
        with (work / "data.txt").open("wb") as file:
            for i in range(65_536):
                line = f"record {i:06d} key={rng.getrandbits(64):016x} state=ready"
                file.write(line.ljust(63).encode() + b"\n")
        return "data.txt"
    if case in ("binary", "prepend"):
        (work / "data.bin").write_bytes(rng.randbytes(4 * 1024**2))
        return "data.bin"
    raise ValueError(case)


def prepare(work: Path, case: str):
    git(work, "init", "-q", "-b", "main")
    if case != "untracked":
        git(work, "add", "-A")
    git(work, "commit", "-qm", "Initial files", "--allow-empty")


@dataclass(frozen=True)
class Size:
    files: int = 0
    logical: int = 0
    allocated: int = 0

    def __add__(self, other):
        return Size(self.files + other.files, self.logical + other.logical,
                    self.allocated + other.allocated)

    def __sub__(self, other):
        return Size(self.files - other.files, self.logical - other.logical,
                    self.allocated - other.allocated)


def measure(root: Path) -> Size:
    """Regular file lengths and POSIX allocated bytes, including directory blocks."""
    if not root.exists():
        return Size()
    seen = set()
    files = logical = blocks = 0
    for directory, _, names in os.walk(root):
        blocks += os.stat(directory).st_blocks
        for name in names:
            stat = os.lstat(os.path.join(directory, name))
            key = stat.st_dev, stat.st_ino
            if key in seen:
                continue
            seen.add(key)
            files += 1
            logical += stat.st_size
            blocks += stat.st_blocks
    return Size(files, logical, blocks * 512)
