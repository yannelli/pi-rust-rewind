"""Offline experiments on disposable copies from --save-stores. Not a rewind file format."""

import argparse
from compression import zstd
import csv
from hashlib import sha256
import os
from pathlib import Path
import random
import struct
import sys
import tempfile
from time import perf_counter_ns

from . import METHODS
from .workloads import CASES, Size, measure

BLOCK = 64 * 1024
LIMIT = 4 * BLOCK
GEAR = random.Random(1).choices(range(1 << 32), k=256)
HEADER = struct.Struct("<8sQ")
ENTRY = struct.Struct("<32sQQB")  # id, offset, length, representation
RAW, COMPRESSED, PARTS = range(3)


def anchored(data: bytes, anchors: dict[int, bytes]):
    """Look around each boundary for a sample from the previous large object."""
    start = 0
    previous = anchors.copy()
    anchors.clear()
    for offset in range(BLOCK, len(data), BLOCK):
        end = offset
        sample = previous.get(offset)
        if sample and not data.startswith(sample, offset):
            match = data.find(sample, offset - BLOCK // 2, offset + BLOCK // 2)
            if match != -1:
                end = match
        # A match only moves the cut. The full chunk still gets its own hash.
        if end - start >= BLOCK // 4 and len(data) - end >= 16:
            anchors[offset] = data[end:end + 16]
            yield data[start:end]
            start = end
    yield data[start:]


def chunks(data: bytes, method: str, anchors: dict[int, bytes]):
    """A boundary chosen from nearby bytes can reappear after an insertion."""
    if method == "anchors":
        yield from anchored(data, anchors)
        return
    start = 0
    while start < len(data):
        if method == "fixed":
            end = start + BLOCK
        else:
            end = min(start + LIMIT, len(data))
            state = 0
            for i in range(start + BLOCK // 4, end):
                state = ((state << 1) + GEAR[data[i]]) & 0xffff
                if state == 0:
                    end = i + 1
                    break
        yield data[start:end]
        start = end


def objects(folder: Path):
    paths = {}
    for shard in folder.iterdir():
        if not shard.is_dir() or shard.is_symlink() or len(shard.name) != 2:
            raise ValueError(f"Unexpected object shard: {shard}")
        for path in shard.iterdir():
            key = bytes.fromhex(shard.name + path.name)
            if len(key) != 32 or path.is_symlink() or not path.is_file():
                raise ValueError(f"Unexpected object: {path}")
            paths[key] = path
    if not paths:
        raise ValueError("No objects to pack")
    return paths


def pack(file, paths, method: str):
    compressor = zstd.ZstdCompressor(level=1)
    index = {}
    file.write(HEADER.pack(b"trial-v1", 0))

    def add(key, data, kind=RAW):
        if key in index:
            return
        if kind == RAW and method != "raw":
            frame = compressor.compress(data, zstd.ZstdCompressor.FLUSH_FRAME)
            if len(frame) < len(data):
                kind, data = COMPRESSED, frame
        index[key] = (file.tell(), len(data), kind)
        file.write(data)

    # Hash order gives no method the edit sequence or original filenames.
    anchors = {}
    for key, path in sorted(paths.items()):
        data = path.read_bytes()
        if method in ("fixed", "gear", "anchors") and len(data) > LIMIT:
            parts = bytearray()
            for piece in chunks(data, method, anchors):
                chunk_id = sha256(piece).digest()
                add(chunk_id, piece)
                parts.extend(chunk_id)
            add(key, parts, PARTS)
        else:
            add(key, data)
    start = file.tell()
    for key, location in sorted(index.items()):
        file.write(ENTRY.pack(key, *location))
    file.seek(0)
    file.write(HEADER.pack(b"trial-v1", start))


def reader(file):
    magic, start = HEADER.unpack(file.read(HEADER.size))
    if magic != b"trial-v1" or start < HEADER.size:
        raise ValueError("Invalid trial pack")
    file.seek(start)
    index = {key: (pos, length, kind) for key, pos, length, kind in ENTRY.iter_unpack(file.read())}

    def fragment(key):
        pos, length, kind = index[key]
        file.seek(pos)
        data = file.read(length)
        if len(data) != length:
            raise ValueError("Truncated trial pack")
        if kind == COMPRESSED:
            return zstd.decompress(data)
        if kind != RAW:
            raise ValueError("Expected a single fragment")
        return data

    def read(key):
        pos, length, kind = index[key]
        if kind == PARTS:
            file.seek(pos)
            ids = file.read(length)
            data = b"".join(fragment(part) for (part,) in struct.iter_unpack("32s", ids))
        else:
            data = fragment(key)
        if sha256(data).digest() != key:
            raise ValueError(f"Object {key.hex()} did not round-trip")
        return data

    return read


def trial(path, paths, method):
    start = perf_counter_ns()
    with path.open("wb") as file:
        pack(file, paths, method)
        file.flush()
        os.fsync(file.fileno())
    build = perf_counter_ns() - start
    keys = sorted(paths)
    random.Random(1).shuffle(keys)
    with path.open("rb") as file:
        start = perf_counter_ns()
        read = reader(file)
        elapsed = perf_counter_ns() - start
        for key in keys:
            start = perf_counter_ns()
            data = read(key)
            elapsed += perf_counter_ns() - start
            if data != paths[key].read_bytes():
                raise ValueError("Bytes differ from the original")
    stat = path.stat()
    return Size(1, stat.st_size, stat.st_blocks * 512), build // 1000, elapsed // 1000


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("copies", type=Path, help="output of compare.py --save-stores")
    parser.add_argument("--rounds", type=int, default=len(METHODS))
    parser.add_argument("--cases", nargs="+", choices=CASES, default=CASES)
    args = parser.parse_args()
    if args.rounds < 1:
        parser.error("use at least one round")
    out = csv.writer(sys.stdout, lineterminator="\n")
    out.writerow(["round", "case", "method", "files", "logical", "allocated", "build_us", "read_us"])
    with tempfile.TemporaryDirectory(dir=args.copies, prefix="trial-") as directory:
        for case in args.cases:
            source = args.copies / case
            folder = source / "store/objects"
            if any((folder.parent / "packs").glob("*.pack")):
                raise ValueError("This experiment requires a v0.7.0 loose-object store")
            paths = objects(folder)
            before = measure(source)
            other = before - measure(folder)
            out.writerow([0, case, "loose", before.files, before.logical, before.allocated, "", ""])
            for i in range(args.rounds):
                offset = i % len(METHODS)
                for method in METHODS[offset:] + METHODS[:offset]:
                    file = Path(directory, "trial.pack")
                    packed, build, read = trial(file, paths, method)
                    file.unlink()
                    total = other + packed
                    out.writerow([i + 1, case, method, total.files, total.logical, total.allocated, build, read])
                    sys.stdout.flush()


if __name__ == "__main__":
    main()
