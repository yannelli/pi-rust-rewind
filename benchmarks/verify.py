"""Check saved before/after trees independently, after the timed sessions."""

from functools import lru_cache
from hashlib import sha1, sha256
import json
from pathlib import Path
import struct

from .packed import object_reader
from .workloads import git


def digest(data: bytes, native: bool) -> str:
    if native:
        return sha256(data).hexdigest()
    return sha1(f"blob {len(data)}\0".encode() + data).hexdigest()


def originals(work: Path, native: bool) -> dict[str, str]:
    return {p.relative_to(work).as_posix(): digest(p.read_bytes(), native)
            for p in work.rglob("*") if p.is_file()}


def entries(session: Path) -> list[dict]:
    return [json.loads(line) for line in session.read_bytes().splitlines()]


def ledger(session: Path) -> int:
    return sum(len(line) for line in session.read_bytes().splitlines(keepends=True)
               if json.loads(line)["type"] == "custom")


def roots(backend: str, session: Path, work: Path) -> list[tuple[str, str]]:
    records = entries(session)
    users = [e["id"] for e in records if e.get("message", {}).get("role") == "user"]
    if backend == "tduyng":
        namespace = f"refs/pi-rewind/{records[0]['id']}"
        refs = git(work, "for-each-ref", "--format=%(refname) %(objectname)", namespace)
        refs = dict(line.split() for line in refs.decode().splitlines())
        before = [refs[f"{namespace}/before/{user}"] for user in users]
        replies = [e["id"] for e in records if e.get("message", {}).get("role") == "assistant"
                   and e["message"].get("stopReason") == "stop"]
        after = [refs[f"{namespace}/after/{reply}"] for reply in replies]
        if not after or refs[f"{namespace}/settled"] != after[-1]:
            raise ValueError("Missing or inconsistent final checkpoint")
        return list(zip(before, after, strict=True))
    native = backend == "rewind"
    kind = "rewind-turn" if native else "pi-checkpoint"
    turns = [e["data"] for e in records if e.get("customType") == kind]
    if [t["userEntryId"] for t in turns] != users:
        raise ValueError(f"Missing checkpoints: {len(turns)} for {len(users)} prompts")
    keys = ("before", "after") if native else ("beforeCommit", "afterCommit")
    return [(t[keys[0]], t[keys[1]]) for t in turns]


def native_reader(store: Path):
    get = object_reader(store)

    def read(key):
        if len(key) != 64 or bytes.fromhex(key).hex() != key:
            raise ValueError("Invalid object ID")
        return get(bytes.fromhex(key))

    @lru_cache(maxsize=None)
    def tree(key):
        # v0.7.0 directory objects. The fixtures contain only regular files and directories.
        data = read(key)
        magic = b"pi-rewind node 1\n"
        if not data.startswith(magic):
            raise ValueError("Expected a v1 directory object")
        result = {}
        pos = len(magic)
        while pos < len(data):
            size, = struct.unpack_from("<I", data, pos)
            pos += 4
            name = data[pos:pos + size].decode()
            pos += size
            tag = data[pos:pos + 1]
            pos += 3
            if tag == b"u":
                continue
            child = data[pos:pos + 32].hex()
            pos += 32
            if tag == b"d":
                result.update({f"{name}/{path}": oid for path, oid in tree(child).items()})
            elif tag == b"f":
                result[name] = child
            else:
                raise ValueError(f"Unexpected object type: {tag}")
        return result

    return tree, read


def git_reader(repo: Path):
    def tree(commit):
        listing = git(repo, "ls-tree", "-rz", commit)
        result = {}
        for line in listing.decode().split("\0"):
            if line:
                metadata, path = line.split("\t")
                result[path] = metadata.split()[2]
        return result

    def read(key):
        return git(repo, "cat-file", "blob", key)

    return tree, read


def verify(backend, work, store, sessions, expected, target, versions):
    native = backend == "rewind"
    if native:
        tree, read = native_reader(store / "store")
    checked = set()
    index = 0
    for session in sessions:
        if not native:
            repo = store / "sessions" / session.stem / ".git" if backend == "ayulab" else work
            tree, read = git_reader(repo)
        pairs = roots(backend, session, work)
        if len(pairs) * len(sessions) != len(versions) - 1:
            raise ValueError(f"Wrong number of checkpoints in {session}: {len(pairs)}")
        for before, after in pairs:
            for offset, commit in enumerate((before, after)):
                data = versions[index + offset]
                expected[target] = digest(data, native)
                if tree(commit) != expected:
                    raise ValueError(f"{backend}: unexpected tree at turn {index + 1}, side {offset}")
                if not native and read(expected[target]) != data:
                    raise ValueError("Edited file content differs")
                if native:
                    for key in expected.values():
                        if key not in checked:
                            read(key)
                            checked.add(key)
            index += 1
