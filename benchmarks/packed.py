"""Independent read-only checks for the native engine's immutable packs."""

from hashlib import sha256
from pathlib import Path
import struct

MAGIC = b"RWPCK001"
ENTRY = struct.Struct("<32sIIQB")
FOOTER = struct.Struct("<I32s")
BLOCK_LIMIT = 1024**2
PAYLOAD_LIMIT = 64 * 1024**2


def expand(encoded: bytes, size: int) -> bytes:
    if not 0 < size <= BLOCK_LIMIT:
        raise ValueError("Invalid expanded length")
    output = bytearray()
    pos = 0

    def take(count: int) -> bytes:
        nonlocal pos
        pos += count
        if pos > len(encoded):
            raise ValueError("Truncated block")
        return encoded[pos - count:pos]

    while pos < len(encoded):
        tag = take(1)[0]
        if tag < 128:
            output.extend(take(tag + 1))
            if len(output) > size:
                raise ValueError("Literal exceeds block")
            continue
        high = tag & 15
        if high == 15:
            distance = 3841 + int.from_bytes(take(2), "little")
        else:
            distance = 1 + 256 * high + take(1)[0]
        length = 4 + ((tag >> 4) & 7)
        if length == 11:
            more = take(1)[0]
            length += more
            if more == 255:
                length += int.from_bytes(take(4), "little")
        if distance > len(output) or len(output) + length > size:
            raise ValueError("Invalid block match")
        pattern = output[-distance:][:length]
        repeats, tail = divmod(length, len(pattern))
        output.extend(pattern * repeats)
        output.extend(pattern[:tail])
    if len(output) != size:
        raise ValueError("Wrong expanded length")
    return bytes(output)


def entries(path: Path):
    with path.open("rb") as file:
        if file.read(len(MAGIC)) != MAGIC:
            raise ValueError(f"Unexpected pack header: {path}")
        end = file.seek(-FOOTER.size, 2)
        count, checksum = FOOTER.unpack(file.read())
        start = end - count * ENTRY.size
        payload_end = start - (count * 2 + 32 if count >= 64 else 0)
        if not 0 < count <= 65_536 or not 0 <= payload_end - len(MAGIC) <= PAYLOAD_LIMIT:
            raise ValueError(f"Invalid index length: {path}")
        file.seek(payload_end)
        if count >= 64 and sha256(file.read(count * 2)).digest() != file.read(32):
            raise ValueError(f"Damaged lookup filter: {path}")
        index = file.read(end - start)
    if sha256(index).digest() != checksum:
        raise ValueError(f"Damaged pack index: {path}")
    previous = b""
    for key, offset, length, size, kind in ENTRY.iter_unpack(index):
        if key <= previous or offset < len(MAGIC) or offset + length > payload_end:
            raise ValueError(f"Invalid pack entry: {path}")
        if not ((kind == 0 and length == size <= BLOCK_LIMIT)
                or (kind == 1 and length < size <= BLOCK_LIMIT)
                or (kind == 2 and size > BLOCK_LIMIT and length >= 64 and length % 32 == 0)):
            raise ValueError(f"Invalid pack representation: {path}")
        previous = key
        yield key, (path, offset, length, size, kind)


def object_reader(store: Path):
    index = {}
    for pack in sorted((store / "packs").glob("*.pack")):
        index.update(entries(pack))

    def read(key: bytes, part: bool = False) -> bytes:
        if key not in index:
            name = key.hex()
            data = (store / "objects" / name[:2] / name[2:]).read_bytes()
        else:
            path, offset, length, size, kind = index[key]
            with path.open("rb") as file:
                file.seek(offset)
                data = file.read(length)
            if len(data) != length:
                raise ValueError(f"Truncated pack: {path}")
            if kind == 1:
                data = expand(data, size)
            if kind == 2:
                parts = data[32:]
                if (part or not parts or len(parts) % 32
                        or sha256(parts).digest() != data[:32]):
                    raise ValueError("Damaged chunk list")
                data = b"".join(read(chunk, True) for chunk, in struct.iter_unpack("32s", parts))
            if len(data) != size:
                raise ValueError(f"Wrong object length: {key.hex()}")
        if sha256(data).digest() != key:
            raise ValueError(f"Damaged object: {key.hex()}")
        return data

    return read
