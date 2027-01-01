from contextlib import redirect_stdout
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import random
import tempfile
import unittest

from . import METHODS, packed
from .report import check_trials, report, sessions
from .verify import digest, native_reader, roots
from .workloads import Size, measure, populate

try:
    from . import pack
except ModuleNotFoundError as error:
    if error.name not in ("compression", "compression.zstd"):
        raise
    pack = None


class ComparisonTests(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory()
        self.addCleanup(root.cleanup)
        self.root = Path(root.name)

    def test_blocks_include_directories_and_count_hard_links_once(self):
        folder = self.root / "objects"
        folder.mkdir()
        before = measure(self.root)
        file = folder / "one"
        file.write_bytes(b"example")
        (folder / "two").hardlink_to(file)
        after = measure(self.root)
        self.assertEqual(after - before, Size(1, 7, os.stat(file).st_blocks * 512))
        self.assertEqual(after.allocated, sum(os.stat(p).st_blocks * 512 for p in (self.root, folder, file)))
        self.assertEqual(measure(self.root / "missing"), Size())

    def test_binary_edits_start_with_identical_content(self):
        data = []
        for case in ("binary", "prepend"):
            folder = self.root / case
            data.append((folder / populate(folder, case)).read_bytes())
        self.assertEqual(len(data[0]), 4 * 1024**2)
        self.assertEqual(*data)

    def test_rejects_missing_turns_and_misattributed_turns(self):
        path = self.root / "session.jsonl"
        user = {"id": "a", "message": {"role": "user"}}
        for backend, kind in (("rewind", "rewind-turn"), ("ayulab", "pi-checkpoint")):
            custom = {"customType": kind, "data": {"userEntryId": "b"}}
            for records in ([user], [user, custom]):
                path.write_text("\n".join(map(json.dumps, records)))
                with self.assertRaisesRegex(ValueError, "Missing checkpoints"):
                    roots(backend, path, self.root)

    def test_rejects_missing_or_damaged_native_copy(self):
        key = digest(b"right", True)
        _, read = native_reader(self.root)
        with self.assertRaises(FileNotFoundError):
            read(key)
        file = self.root / "objects" / key[:2] / key[2:]
        file.parent.mkdir(parents=True)
        file.write_bytes(b"wrong")
        with self.assertRaisesRegex(ValueError, "Damaged"):
            read(key)
        with self.assertRaises(ValueError):
            read("../wrong")

    def test_native_chunk_list_reads_across_packs(self):
        folder = self.root / "packs"
        folder.mkdir()

        def save(name, original, payload, kind):
            key = sha256(original).digest()
            index = packed.ENTRY.pack(key, len(packed.MAGIC), len(payload), len(original), kind)
            footer = packed.FOOTER.pack(1, sha256(index).digest())
            (folder / name).write_bytes(packed.MAGIC + payload + index + footer)
            return key

        piece = bytes(range(256)) * 512
        plain = save("a.pack", piece, piece, 0)
        runs = save("b.pack", b"xy" * 4, b"\x01xy\xa0\x01", 1)
        parts = plain * 8 + runs
        expected = piece * 8 + b"xy" * 4
        recipe = sha256(parts).digest() + parts
        key = save("c.pack", expected, recipe, 2)
        self.assertEqual(packed.object_reader(self.root)(key), expected)
        save("c.pack", expected, recipe[:-1] + bytes([recipe[-1] ^ 1]), 2)
        with self.assertRaisesRegex(ValueError, "chunk list"):
            packed.object_reader(self.root)(key)
        file = folder / "a.pack"
        data = file.read_bytes()
        file.write_bytes(data[:-1] + bytes([data[-1] ^ 1]))
        with self.assertRaisesRegex(ValueError, "index"):
            packed.object_reader(self.root)

    def test_pack_payload_must_fit_a_segment(self):
        file = self.root / "oversized.pack"
        with file.open("wb") as output:
            output.write(packed.MAGIC)
            output.seek(packed.PAYLOAD_LIMIT + 1, 1)
            index = packed.ENTRY.pack(sha256(b"").digest(), len(packed.MAGIC), 0, 0, 0)
            output.write(index + packed.FOOTER.pack(1, sha256(index).digest()))
        with self.assertRaisesRegex(ValueError, "Invalid index length"):
            list(packed.entries(file))

    def test_block_expansion_requires_exact_lengths(self):
        self.assertEqual(packed.expand(b"\x00q\xf0\x00\xff\x00\x01\x00\x00", 523), b"q" * 523)
        for data, length in [(b"", 4), (b"\x80\x00", 4), (b"\x02a", 3),
                             (b"\x00q\xf0\x00", 12), (b"\x00q\xf0\x00\xff", 12),
                             (b"\x00q\x80\x00", 2), (b"\x00q", packed.BLOCK_LIMIT + 1)]:
            with self.assertRaises(ValueError):
                packed.expand(data, length)

    def test_included_measurements_match_documentation(self):
        root = Path(__file__).resolve().parent
        results = root / "results"
        output = io.StringIO()
        with redirect_stdout(output):
            report(results / "sessions.csv", results / "packs.csv")
            print()
            report(results / "paired.csv", None)
        document = (root / "README.md").read_text(encoding="utf-8")
        for table in output.getvalue().strip().split("\n\n"):
            self.assertIn(table, document)

    def test_paired_run_cannot_use_loose_pack_trials(self):
        results = Path(__file__).resolve().parent / "results"
        with self.assertRaisesRegex(ValueError, "loose stores"):
            report(results / "paired.csv", results / "packs.csv")

    def test_rejects_incomplete_packing_trial(self):
        with self.assertRaisesRegex(ValueError, "pack measurements"):
            check_trials([dict(case="source", method="loose", round="0")])

    def test_rejects_incomplete_comparison(self):
        rows = [dict(case="source", backend="rewind", round="1", session="1")]
        with self.assertRaisesRegex(ValueError, "two sessions"):
            list(sessions(rows))


@unittest.skipIf(pack is None, "the packing trial requires Python 3.14 with zstd")
class PackTests(unittest.TestCase):
    def test_random_access_round_trip_and_shifted_data(self):
        data = random.Random(1).randbytes(1024**2)
        with tempfile.TemporaryDirectory() as directory:
            paths = {}
            for i, value in enumerate((b"", b"test", b"word" * 90_000, data, b"added" + data)):
                file = Path(directory, str(i))
                file.write_bytes(value)
                paths[bytes.fromhex(digest(value, True))] = file
            sizes = {}
            for method in METHODS:
                file = io.BytesIO()
                pack.pack(file, paths, method)
                sizes[method] = len(file.getbuffer())
                file.seek(0)
                read = pack.reader(file)
                for key, original in reversed(paths.items()):
                    self.assertEqual(read(key), original.read_bytes())
            self.assertLess(sizes["gear"], sizes["fixed"])
            self.assertLess(sizes["anchors"], sizes["fixed"])

    def test_anchor_reuse_after_a_middle_insertion(self):
        data = random.Random(7).randbytes(16 * pack.BLOCK)
        anchors = {}
        old = set(pack.anchored(data, anchors))
        pivot = len(data) // 2 + 5
        inserted = data[:pivot] + b"inserted" + data[pivot:]
        pieces = list(pack.anchored(inserted, anchors))
        self.assertEqual(b"".join(pieces), inserted)
        self.assertGreaterEqual(len(old.intersection(pieces)), 14)
        changed = inserted[:pack.BLOCK + 25] + b"new" + inserted[pack.BLOCK + 28:]
        self.assertEqual(b"".join(pack.anchored(changed, anchors)), changed)

    def test_damaged_pack_is_not_counted_as_a_saving(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory, "original")
            path.write_bytes(b"content")
            key = bytes.fromhex(digest(b"content", True))
            file = io.BytesIO()
            pack.pack(file, {key: path}, "raw")
            file.seek(pack.HEADER.size)
            file.write(b"X")
            file.seek(0)
            with self.assertRaisesRegex(ValueError, "round-trip"):
                pack.reader(file)(key)
