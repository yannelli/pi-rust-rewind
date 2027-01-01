# Rewind benchmarks

[Compact checkpoints](#compact-checkpoints) · [Turn times](#turn-times) · [Checkpoint storage](#checkpoint-storage) · [Install size](#install-size) · [Space savings](#space-savings) · [Reproduce](#reproduce)

The tests run real coding agents against a local scripted model. One comparison covers compact checkpoints, [Rewind v0.7.0](https://github.com/yannelli/pi-rust-rewind/tree/v0.7.0) and Tduyng. Another compares the three published extensions below, with both hosts also running alone. The [engine benchmarks](../DESIGN.md#cost) time individual steps over the extension protocol. Those timings are not full turns.

| Extension | Host | Where checkpoints live |
| --- | --- | --- |
| Rewind · [v0.7.0](https://github.com/yannelli/pi-rust-extensions/releases/tag/v0.5.62) | [pi-rust 1.4.7+dev.33](https://github.com/yannelli/pi-rust/releases/tag/v1.4.7-dev.33) | One store shared by all sessions, outside the project |
| [@ayulab/pi-rewind 0.4.6](https://www.npmjs.com/package/@ayulab/pi-rewind/v/0.4.6) | [pi 0.84.4](https://www.npmjs.com/package/@earendil-works/pi-coding-agent/v/0.84.4) | One separate Git repository per session |
| [@tduyng/pi-rewind 0.0.7](https://www.npmjs.com/package/@tduyng/pi-rewind/v/0.0.7) | pi 0.84.4 | Objects and refs in the project's existing Git repository |

## Compact checkpoints

This run compares the locally built v0.8.0 engine (**rewind**) with the published v0.7.0 **baseline** and **tduyng** 0.0.7. The two native builds ran on the same pi-rust host. Tduyng ran on upstream pi. The times include the host, two scripted model responses and a shell edit.

**First** and **Reopen** are the median first turns in sessions one and two, each over three rounds. **Later** is the median of the other 24 turns per case and tool. **Disk** and **Files** count what the two sessions added after ten edits, including growth in the project's Git directory. The [126 raw session records](results/paired.csv) cover 630 turns. Each recorded pair of before and after trees was checked against the expected files.

| Case | Engine | First ms | Reopen ms | Later ms | Disk MiB | Files |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Source | rewind | 41.0 | 24.3 | 15.9 | 0.83 | 20 |
| Source | baseline | 30.4 | 22.3 | 12.0 | 2.04 | 155 |
| Source | tduyng | 73.1 | 73.5 | 44.3 | 0.35 | 54 |
| Untracked | rewind | 40.0 | 24.4 | 15.8 | 0.83 | 20 |
| Untracked | baseline | 31.0 | 21.6 | 11.7 | 2.04 | 155 |
| Untracked | tduyng | 113.0 | 91.9 | 61.2 | 1.65 | 180 |
| Tiny files | rewind | 56.0 | 34.5 | 17.3 | 0.58 | 20 |
| Tiny files | baseline | 61.2 | 37.6 | 20.0 | 17.82 | 4,210 |
| Tiny files | tduyng | 78.8 | 80.8 | 51.4 | 0.31 | 73 |
| 20,000 files | rewind | 126.7 | 77.4 | 21.9 | 2.55 | 20 |
| 20,000 files | baseline | 195.1 | 102.5 | 50.6 | 112.36 | 20,250 |
| 20,000 files | tduyng | 100.7 | 109.9 | 84.5 | 0.38 | 74 |
| Text | rewind | 62.8 | 36.2 | 25.7 | 1.59 | 20 |
| Text | baseline | 30.7 | 30.0 | 18.3 | 44.21 | 30 |
| Text | tduyng | 117.6 | 121.9 | 101.2 | 9.89 | 53 |
| Binary | rewind | 61.5 | 36.8 | 26.3 | 4.48 | 20 |
| Binary | baseline | 30.6 | 30.3 | 18.6 | 44.21 | 30 |
| Binary | tduyng | 164.2 | 168.7 | 148.5 | 40.35 | 53 |
| Prepend | rewind | 66.2 | 46.2 | 34.5 | 4.72 | 20 |
| Prepend | baseline | 35.6 | 39.2 | 25.4 | 44.21 | 30 |
| Prepend | tduyng | 170.0 | 178.2 | 152.0 | 40.36 | 55 |

Compact Rewind finished the first turn sooner than Tduyng in six of seven cases and had shorter reopen and later turns in all seven. On the 20,000-file checkout, Tduyng still finished the first turn 26 ms sooner. The hosts differ, so these numbers describe the complete setups. The [host-only runs](#turn-times) below are from a separate trial.

**Where Git helps.** Tduyng used less added space for the tracked source, tiny files and 20,000-file projects. It can reference content already in Git. With the same source files untracked, Tduyng grew from 0.35 to 1.65 MiB. Rewind used 0.83 MiB either way. Neither native build added files or bytes to `.git`.

**Where sharing helps.** Ten small edits to a 4 MiB binary left 4.48 MiB with compact Rewind, 44.21 MiB with v0.7.0 and 40.35 MiB with Tduyng. Inserting the edits at the start instead of appending them raised the compact total to 4.72 MiB.

**Cost versus v0.7.0.** Compact Rewind retained less disk space and fewer files in all seven cases. It reduced later turns on the two largest file counts, but added about 4 ms per later turn on the source trees and 7–9 ms on the three large-file workloads. The [direct measurements](../DESIGN.md#compact-checkpoint-costs) cover restore, undo, writes and longer histories.

## Turn times

**Published extensions.** Rewind v0.7.0 had the shortest median later turn in all seven cases. On the 20,000-file project, Tduyng finished the first turn in 103.6 ms compared with Rewind’s 244.3 ms. On later turns the medians were 86.1 ms and 50.5 ms respectively.

| Case | Rewind | Ayulab | Tduyng | Rust host | Node host |
| --- | ---: | ---: | ---: | ---: | ---: |
| Source | 13.0 | 43.6 | 44.0 | 1.9 | 8.1 |
| Untracked | 13.2 | 44.4 | 61.7 | 1.9 | 8.2 |
| Tiny files | 24.9 | 68.2 | 114.5 | 2.0 | 8.3 |
| 20,000 files | 50.5 | 154.3 | 86.1 | 1.9 | 8.4 |
| Text | 18.8 | 144.4 | 102.7 | 2.0 | 8.4 |
| Binary | 19.0 | 158.2 | 149.6 | 1.9 | 8.4 |
| Prepend | 25.9 | 160.9 | 155.7 | 5.6 | 12.5 |

Each cell is the median of 40 later turns (turns 2–5 in each session, five rounds). [Raw sessions and turn times](results/sessions.csv) include all 1,750 turns, of which 1,050 had a checkpoint extension enabled.

The timer runs from sending a prompt over RPC to `agent_settled`, in milliseconds. Every turn includes two loopback model responses and one shell edit. Host startup and verification are outside the timer. The last two columns run the same turns with **no checkpoint extension**. They show how much of a comparison can come from the hosts themselves. The table reports observed times without subtracting the controls.

## Checkpoint storage

The table uses the same five rounds of the published extensions as [Turn times](#turn-times).

**Disk 1** and **Disk 2** are cumulative MiB allocated after the first and second sessions. **Content 2** counts file lengths in MiB. **Files 2** counts retained files. **First** and **Reopen** time the first turn of each session in milliseconds. Reopen starts a fresh process and session on the same working directory, not a continuation of the conversation.

| Case | Tool | First ms | Reopen ms | Disk 1 | Disk 2 | Content 2 | Files 2 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Source | rewind | 30.2 | 22.4 | 1.93 | 2.04 | 1.18 | 155 |
| Source | ayulab | 120.0 | 122.8 | 1.60 | 3.19 | 1.36 | 334 |
| Source | tduyng | 73.3 | 74.4 | 0.18 | 0.34 | 0.05 | 53 |
| Untracked | rewind | 32.2 | 21.5 | 1.93 | 2.04 | 1.18 | 155 |
| Untracked | ayulab | 127.6 | 127.4 | 1.60 | 3.19 | 1.36 | 334 |
| Untracked | tduyng | 112.8 | 91.3 | 1.49 | 1.66 | 0.67 | 180 |
| Tiny files | rewind | 71.1 | 42.0 | 17.74 | 17.82 | 1.12 | 4,210 |
| Tiny files | ayulab | 354.2 | 357.6 | 17.84 | 35.66 | 1.17 | 8,424 |
| Tiny files | tduyng | 138.4 | 141.2 | 0.16 | 0.32 | 0.03 | 74 |
| 20,000 files | rewind | 244.3 | 103.6 | 112.23 | 112.37 | 64.74 | 20,250 |
| 20,000 files | ayulab | 1443.6 | 1447.5 | 82.36 | 164.72 | 7.01 | 40,504 |
| 20,000 files | tduyng | 103.6 | 111.5 | 0.18 | 0.37 | 0.07 | 74 |
| Text | rewind | 31.5 | 32.3 | 24.12 | 44.21 | 44.00 | 30 |
| Text | ayulab | 223.7 | 228.7 | 6.02 | 12.04 | 11.53 | 84 |
| Text | tduyng | 120.4 | 127.5 | 4.95 | 9.88 | 9.56 | 53 |
| Binary | rewind | 34.9 | 30.4 | 24.13 | 44.21 | 44.00 | 30 |
| Binary | ayulab | 280.6 | 280.6 | 24.30 | 48.59 | 48.07 | 84 |
| Binary | tduyng | 168.0 | 174.6 | 20.18 | 40.34 | 40.02 | 53 |
| Prepend | rewind | 37.9 | 39.2 | 24.13 | 44.21 | 44.00 | 30 |
| Prepend | ayulab | 281.3 | 286.3 | 24.30 | 48.60 | 48.07 | 84 |
| Prepend | tduyng | 170.2 | 179.0 | 20.18 | 40.34 | 40.02 | 54 |

These are medians across five rounds. Tduyng used the least additional disk space on every project. Its 0.34 MiB on the source checkout grew to 1.66 MiB when none of the files were already in Git. Rewind kept a separate copy in either case. It used less space than Ayulab after two sessions except on the text fixture, where Git compressed the file versions and Rewind stored all 11 in full.

A small update doesn't always mean a small checkpoint. Adding 100 bytes to a 4 MiB file across ten turns left Rewind with 44.21 MiB on disk. The 4,096 small files with a combined length of 512 KiB produced 4,210 stored files. Their contents took just 1.12 MiB but their filesystem blocks took 17.82 MiB.

## Install size

One-time costs, separate from the checkpoint measurements. Rewind ships a standalone executable. The npm packages rely on the host's JavaScript runtime. These figures exclude the hosts, package manager caches and generated install manifests.

| Linux ARM64 | Download | Installed files | Installed file lengths |
| --- | ---: | ---: | ---: |
| Rewind | 1,351,451 B | 1 | 3,051,824 B |
| @ayulab/pi-rewind | 36,558 B | 5 | 151,797 B |
| @tduyng/pi-rewind | 10,633 B | 5 | 31,002 B |

Rewind's download includes the license, notice and README. The [marketplace archives](https://github.com/yannelli/pi-rust-extensions/releases/tag/v0.5.62) range from 1.27 to 1.43 MiB across the five Linux, macOS and Windows builds.

The compact executable is 3,281,304 bytes. A local v0.7.0 build with the same Rust 1.98.1 toolchain, release settings and ARM64 musl target is 3,150,232 bytes. The difference is 128 KiB. Neither is a marketplace archive.

## Space savings

**Offline experiment, not in v0.7.0.** [pack.py](pack.py) packs a disposable copy of each first-round Rewind store after both sessions. It never modifies the live store. The release cannot read these trial packs.

Packing small objects together reduced the tiny-file store from 17.82 to 1.35 MiB before compression. With Zstandard, it took 0.91 MiB. The real source tree fell from 2.04 to 0.73 MiB. The larger 96% reduction on the 20,000-file fixture depends on its highly repetitive text.

**Allocated MiB, including the index and remaining store files.** Loose is the copy before packing. Files counts the files left in each packed layout. Copying a directory can change its block allocation: the loose copy for 20,000 files measured 112.65 MiB, compared with 112.37 MiB for the original store.

| Case | Loose | Raw | Zstd | Fixed | Gear | Anchors | Files |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Source | 2.04 | 1.23 | 0.73 | 0.73 | 0.73 | 0.73 | 9 |
| Untracked | 2.04 | 1.23 | 0.73 | 0.73 | 0.73 | 0.73 | 9 |
| Tiny files | 17.82 | 1.35 | 0.91 | 0.91 | 0.91 | 0.91 | 9 |
| 20,000 files | 112.65 | 65.72 | 4.30 | 4.30 | 4.30 | 4.30 | 9 |
| Text | 44.21 | 44.04 | 7.39 | 0.73 | 0.80 | 0.74 | 9 |
| Binary | 44.21 | 44.05 | 44.05 | 4.07 | 4.16 | 4.13 | 9 |
| Prepend | 44.21 | 44.05 | 44.04 | 44.10 | 5.46 | 4.82 | 9 |

The 4 MiB binary barely compressed. Sharing 64 KiB chunks brought the append case down to 4.07 MiB, but inserting at the start shifted every chunk and left 44.10 MiB. Matching nearby content at chunk boundaries (Anchors) kept the prepended versions at 4.82 MiB.

Each trial keeps all non-object files, including the scan cache, session metadata and locks. It replaces the loose object directory in the accounting with one measured file. That file includes a 16-byte header and a sorted 49-byte index entry per object or distinct chunk. The reader reopens the pack, loads the index, visits all original objects in shuffled order and checks both their SHA-256 IDs and their exact bytes.

- **Raw:** pack unchanged objects. This isolates the cost of separate files and directories.
- **Zstd:** compress each object independently at level 1. Keep the original bytes when compression doesn't help.
- **Fixed:** also split objects larger than 256 KiB into 64 KiB chunks. Store each distinct chunk once, plus an ordered list of 32-byte chunk IDs per object.
- **Gear:** choose boundaries from the bytes instead of their position. After 16 KiB, split when the low 16 bits of a rolling Gear hash are zero, or at 256 KiB. This lets two versions share data even when an insertion moves it.
- **Anchors:** remember a 16-byte sample at each cut in the previous large object. Look for the sample within 32 KiB of each 64 KiB boundary. If it moved, shift the cut with it. A match never authorizes reuse on its own. The packer hashes the entire chunk.

### Packing cost

Median **build / read** milliseconds over five rounds, rotating the method order. Build includes reading source objects, writing the pack and syncing it. Read includes opening the index, fetching all original objects in shuffled order, decompressing and checking their hashes. The extra comparison against each original file is outside the timer. The OS cache was not cleared. [Raw pack measurements](results/packs.csv).

| Case | Raw | Zstd | Fixed | Gear | Anchors |
| --- | ---: | ---: | ---: | ---: | ---: |
| Source | 6.3 / 1.5 | 9.7 / 2.4 | 9.2 / 2.4 | 9.0 / 2.4 | 9.1 / 2.4 |
| Untracked | 6.3 / 1.5 | 9.2 / 2.4 | 9.2 / 2.4 | 9.2 / 2.4 | 9.1 / 2.4 |
| Tiny files | 27.9 / 22.4 | 33.4 / 22.0 | 33.9 / 22.1 | 34.0 / 22.1 | 34.3 / 22.0 |
| 20,000 files | 164.2 / 227.5 | 164.1 / 188.9 | 164.8 / 189.2 | 167.1 / 188.6 | 165.1 / 189.1 |
| Text | 37.9 / 28.9 | 66.8 / 54.2 | 43.4 / 54.4 | 3566.9 / 56.1 | 42.9 / 54.6 |
| Binary | 38.3 / 30.8 | 47.5 / 31.5 | 39.2 / 39.5 | 3320.0 / 39.8 | 40.1 / 38.9 |
| Prepend | 37.4 / 30.8 | 45.2 / 31.0 | 70.4 / 41.8 | 3315.9 / 37.4 | 49.0 / 39.3 |

These are costs for processing a **whole store** with the Python prototype. They do not predict Rust checkpoint or restore latency. Gear scans in Python while Anchors uses a native byte search. On the prepend case Anchors built the pack in 49.0 ms, but reading it took 39.3 ms versus 30.8 ms for raw. The test processes objects in hash order. The single-file workloads put related versions next to one another among large objects. Unrelated large files can defeat that reuse.

### What went into the engine

The [Rust implementation](../DESIGN.md#packed-objects) writes indexed packs directly. It uses a bounded literal and back-reference codec instead of Zstandard. It chooses region boundaries from the data rather than sampling the previous object in hash order. That makes sharing independent of the order in which unrelated files arrive.

The engine still owns its data. A Git commit with no remaining references can disappear during garbage collection. Pinning it would change the project's refs. A directory notification alone is also not enough to skip the normal metadata checks: a write through a hard link outside the project can change a covered file without an event in the project directory.

## Method

Linux ARM64, 16 cores (Neoverse-V3), ext4 with 4 KiB blocks, Git 2.43.0, Node 24.19.0, Python 3.14.6, Zstandard 1.5.7. These are local measurements, not cross-platform estimates. For an earlier-engine comparison on Linux, macOS and Windows see [the native runner results](https://github.com/yannelli/pi-rust-rewind/pull/1).

Each round uses a fresh home, agent directory and Git repository per tool. Every configuration runs in each position once: three rounds for the compact comparison and five for the published extensions and controls. Each configuration runs two sessions of five turns. Every turn adds a different ten-byte line to the same file. There is no delay between turns to make later edits look old.

The engine compares file timestamps in whole seconds. The five-way run aged input files for at least 2.1 seconds before the first turn, which can leave some files inside the recheck window. The three-way run uses 3.1 seconds for all tools. Compare results within each run.

| Case | Starting files | Edit |
| --- | --- | --- |
| Source | 107 tracked files from the complete [v0.7.0 tree](https://github.com/yannelli/pi-rust-rewind/tree/f18c87e45e3b34381b9a8ababcf4e19384f83da1), including the artwork | Append to README.md |
| Untracked | Same 107 files, empty initial commit | Same edit |
| Tiny files | 4,096 unique 128-byte files | Append to one file |
| 20,000 files | [Original synthetic fixture](../scripts/bench.py), one distinct line repeated 20–300 times per file | Append to one file |
| Text | 4 MiB of structured records with seeded random keys | Append |
| Binary | 4 MiB of seeded pseudorandom bytes | Append |
| Prepend | Same 4 MiB binary | Insert at the start |

Git auto-GC is disabled so the measurements don't depend on when Git decides to repack. Except for Untracked, the files are committed before measurement. Git-backed stores may shrink after a later repack. Repeated lines compress particularly well; the 20,000-file case isn't a typical source tree.

After normal shutdown, the harness adds the extension's private store to the change in the project's `.git` since setup. It counts each inode once per tree, includes directory blocks in disk usage, and uses `st_blocks × 512` rather than rounding file lengths. Existing Git objects are not charged twice. The workspace, host caches and chat transcripts are excluded. The CSV reports the exact bytes of extension entries embedded in session JSONL separately as `custom_bytes`. These occupy part of a shared file and don't have a separate block count. Across both sessions the entries added 3,700–3,750 bytes for Rewind and 4,781–4,831 bytes for Ayulab. Tduyng used Git refs rather than custom entries.

Each edit must produce the expected bytes without changing HEAD or staged contents. For every checkpoint, [verify.py](verify.py) checks the saved paths and file IDs against both expected trees and reads the edited content. [packed.py](packed.py) independently decodes native packs and verifies index checksums, region lists and file hashes. Native runs also check Git refs. Missing or misattributed checkpoints fail the comparison. The timed runs test recorded states, not each extension's interactive restore UI.

## Reproduce

Run from the repository root with a checkout containing the v0.7.0 commit. Use Python 3.12+ on Linux or macOS for the comparison, Python 3.14 with `compression.zstd` for packing. The examples below use Linux ARM64. Install the two pi hosts above separately. Set the absolute paths before running the commands. The npm packages run as extensions in the upstream host. No provider credentials or model service are used.

```sh
rust_pi=/path/to/pi-rust
node_pi=/path/to/upstream/pi
tmp=$(mktemp -d)
mkdir "$tmp/home" "$tmp/agent" "$tmp/peers"
HOME="$tmp/home" PI_CODING_AGENT_DIR="$tmp/agent" "$rust_pi" install marketplace:rewind@v0.5.62
native="$tmp/agent/marketplace/bin/v0.5.62/aarch64-unknown-linux-musl/pi-rust-rewind"
npm install --prefix "$tmp/peers" --ignore-scripts --legacy-peer-deps --no-save --package-lock=false \
  @ayulab/pi-rewind@0.4.6 @tduyng/pi-rewind@0.0.7

python3 -m benchmarks.compare --native "$native" --rust-pi "$rust_pi" --node-pi "$node_pi" \
  --packages "$tmp/peers/node_modules" --save-stores "$tmp/stores" > "$tmp/sessions.csv"
python3.14 -m benchmarks.pack "$tmp/stores" > "$tmp/packs.csv"
python3 -m benchmarks.report "$tmp/sessions.csv" "$tmp/packs.csv"
```

For the compact comparison, use the same hosts and npm setup with a locally built release binary. The example assumes the ARM64 musl target is installed:

```sh
cargo build --release --locked --target aarch64-unknown-linux-musl
candidate="$PWD/target/aarch64-unknown-linux-musl/release/pi-rust-rewind"
python3 -m benchmarks.compare --native "$candidate" --baseline "$native" --rounds 3 \
  --rust-pi "$rust_pi" --node-pi "$node_pi" --packages "$tmp/peers/node_modules" > "$tmp/paired.csv"
python3 -m benchmarks.report "$tmp/paired.csv"
python3 -m benchmarks.upgrade --rust-pi "$rust_pi" "$candidate" "$native"
```

The [upgrade check](upgrade.py) runs real `/rewind` commands across a binary change. It checks both checkpoint versions, undo across a restart, hand edits, ignored files, the index, HEAD and refs. Pass more previous binaries after `"$native"` to exercise additional upgrades.

For a quick native-only check, use `--backends rewind --cases source --turns 2 --rounds 1` and omit `--baseline`, `--node-pi` and `--packages`. The report requires the full matrix. The comparison writes raw CSV to stdout and progress to stderr. Use a fresh output directory for each run.

```sh
python3.14 -m unittest benchmarks.test_benchmarks
python3 -m benchmarks.edits /path/to/baseline "$candidate"   # Linux, GNU time
python3 -m benchmarks.history /path/to/baseline "$candidate"
```

To regenerate the tables from the included measurements without installing pi or the npm packages:

```sh
python3 -m benchmarks.report benchmarks/results/paired.csv
python3 -m benchmarks.report benchmarks/results/sessions.csv benchmarks/results/packs.csv
```

The [25-edit test](edits.py) starts after a warm-up session and includes shutdown. It measures the extension process, not the workspace generator. CPU time adds user and system seconds across threads. Filesystem output counts blocks charged to that process, not bytes retained or physical drive traffic.

The [history test](history.py) creates 4,000 files and runs five sessions of 10, 90, 10, 100 and 10 edits before daily cleanup. Each ten-edit session checks restore and undo. Its first number is the wait for the first tool plus the end of the turn, and its later number is the median sum of those waits over the next nine turns. These are extension protocol times, not full agent turns.
