<p align="center">
  <img src="brand/cover.jpg" width="100%" alt="pi-rust-rewind: a cream chevron plate pulled left out of a stack of rust-colored plates, beside yannelli/pi-rust-rewind.">
</p>

<h1 align="center">pi-rust-rewind: checkpoints for your coding agent</h1>

<p align="center">
  <b>Undo your coding agent's changes.</b> Go back to any earlier turn and restore the files, the conversation, or both.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#use">Use</a> ·
  <a href="#what-it-covers">What it covers</a> ·
  <a href="#settings">Settings</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="LICENSE">GPL-3.0-or-later</a>
</p>

pi-rust-rewind is an extension for [pi-rust](https://github.com/yannelli/pi-rust), a terminal coding agent. `/rewind` takes the files, the chat, or both back to an earlier message. Your own Git history, branches, and staged changes stay as they are.

Before the first tool of a turn that can change files, the extension takes a snapshot of the working directory. When the run ends, it takes a second one. A turn that changes files gets an entry in the session. A turn that changes nothing adds no checkpoint.

## Install

```sh
pi install marketplace:rewind
```

To build it from source, which needs [Rust](https://rustup.rs):

```sh
pi install git:github.com/yannelli/pi-rust-rewind
```

## Use

Run `/rewind`:

1. Choose a message. Each line shows how long ago it was and what its turn changed.
2. Choose what goes back: **Files and chat**, **Files only**, or **Chat only**. The options show how many files change.

When the chat goes back, the text of the message returns to the editor.

`/rewind` also offers:

- **Undo the last file restore**. It brings back the files as they were before the last restore of the session.
- **The newest files**, when the undo does not lead to them. They are the files as they were before a restore took you to older ones, with your own edits. They stay in reach through any number of restores, until a turn changes files again. After you go back to them, your next edits belong to them too. A message at the end of the session, without file changes after it, leads to them as well, unless you sent it after a restore.
- **Finish** or **undo** a restore that a crash cut off.

A restore stops before it changes anything when the store misses a file or the disk is full. When a later step fails, or another program changes a file in the meantime, it puts the files back.

## What it covers

Files and symlinks in the working directory of the session. These stay out of snapshots, and no restore changes or deletes them:

- Files that `.gitignore`, `.ignore`, `.git/info/exclude`, or your global git excludes ignore. This also applies outside a git repository, and to ignored files that git tracks.
- `.git`, and directories below the working directory with their own `.git`, such as submodules
- Directories with a `CACHEDIR.TAG`, such as Rust's `target`
- Dependencies and caches, such as `node_modules`, `.venv`, and `__pycache__`. The list is in [`exclude.rs`](src/engine/exclude.rs).
- Files above 256 MB, unreadable files, pipes, sockets, and devices
- pi's own files, when they are in the working directory

There are no file checkpoints in your home directory, in a directory above it, in the root of a file system, and in pi's agent directory.

## Settings

`<agentDir>/ext/rewind.json`, and `<cwd>/.pi/ext/rewind.json` for one project. The agent directory is `~/.pi/agent` or `$PI_CODING_AGENT_DIR`. The project file wins for each key. Changes apply to new sessions and after `/reload`.

```json
{
  "rewind": { "restoreOnTree": "ask" },
  "checkpoint": { "exclude": ["*.csv"], "include": [".env"] }
}
```

| Key | Default | Meaning |
| --- | --- | --- |
| `rewind.restoreOnTree` | `"ask"` | What happens to the files when you move in `/tree`: `"ask"`, `"always"` restores them, `"never"` leaves them |
| `checkpoint.enabled` | `true` | `false`: `/rewind` restores only the chat |
| `checkpoint.autoCheckpoint` | `true` | `false`: no new checkpoints. Old ones still work. |
| `checkpoint.restoreOnResume` | `false` | Restore the files of the end of a session when you switch to it with `/resume` |
| `checkpoint.restoreOnFork` | `false` | Restore the files at the message that you fork from |
| `checkpoint.restoreOnClone` | `false` | Restore the files of the end of the copy when you clone a session |
| `checkpoint.exclude` | `[]` | gitignore patterns of files to leave out |
| `checkpoint.include` | `[]` | gitignore patterns of files to cover although they are excluded |
| `checkpoint.maxFileMB` | `256` | Larger files stay out |
| `checkpoint.stageBudgetSeconds` | `10` | How long a tool waits for the snapshot. After that, the turn has no checkpoint. |
| `checkpoint.gitTimeoutSeconds` | `120` | Time limit for git when it reads old checkpoints |

- An include pattern without a `/`, such as `.env`, does not look into excluded directories. Name the path for that: `dist/config.json`.
- The `ayu` object in pi's `settings.json` has the same shape. The files above win over it.
- In a project that you do not trust, `restoreOnTree: "always"` and the three `restoreOn…` switches of the project have no effect.

## Storage

Snapshots live in `<agentDir>/ext/rewind/store`. Sessions and projects share identical content. The directory is private to your user and keeps copies of files you later delete.

Rewind groups new objects in indexed files called packs. It compresses data only when the result is smaller. For files over 1 MiB, it can reuse unchanged regions after an edit, even when an insertion moves them. Restores check the original file’s SHA-256 before replacing anything.

Once a day, a cleanup removes what no session uses. The checkpoints of a session go away 7 days after its session file. To remove all checkpoints, quit pi and delete the directory.

## Limits

- A snapshot has everything that changed between two moments. When you or another program edits files during a run, the edits belong to the turn.
- A restored file is a new file. It keeps its permission bits, but not hard links, extended attributes, ACLs, or its modification time.
- On Windows, a restore cannot replace a file that another program has open. Symlinks need the Windows permission to create them. File changes that keep both the size and the modification time are not seen.
- A change during a restore is noticed on Linux and macOS until the moment a file is replaced. On Windows and on file systems without an atomic exchange, a change in the last microseconds before that is lost.

## Checkpoints of older releases

Rewind v0.8.0 reads v0.7.0 checkpoints without a migration. Older binaries cannot read new packed checkpoints. Update all pi clients that share an agent directory before making new checkpoints.

Releases before 0.7.0 kept checkpoints in git repositories in `<agentDir>/ext/rewind/sessions`. They appear in `/rewind` like new ones as long as git is installed and the repository exists. The extension reads these repositories and does not write to them. The cleanup removes a repository when it found no session for it for 90 days and nothing in it was modified for 90 days. When it cannot read a place where sessions can be, it removes none and the 90 days start again.

An old checkpoint does not say which files it left out. A restore keeps the files that the ignore rules of that time or of today exclude, and deletes other new files. The option shows how many.

## FAQ

### How do I undo changes that my coding agent made?

Run `/rewind` in pi-rust, choose the message, and choose **Files only**. The files go back to how they were before the agent worked on that message. Changes from later turns, and edits you made yourself since then, go back too.

### Can I undo a restore?

Yes. Run `/rewind` again and choose **Undo the last file restore**. After several restores, **The newest files** brings back the files from before the first one.

### Can I edit an earlier prompt and keep my current code?

Yes. Run `/rewind`, choose the message, and choose **Chat only**. The files stay as they are, and the text of the message returns to the editor.

### Does /rewind change my Git history or staged changes?

No. The extension does not write to the project's `.git`, so commits, branches, and the index stay the same.

### Does my project have to be a Git repository?

No. The project can be any directory except your home directory and the directories above it, and git does not have to be installed. Only checkpoints of releases before 0.7.0 need git.

### Which files does a checkpoint skip?

Ignored files, dependencies and caches such as `node_modules`, Git repositories inside the project, and files above 256 MB. A restore leaves them unchanged. [What it covers](#what-it-covers) has the full list, and the [settings](#settings) change it.

### Where are the checkpoints?

On your computer, in `~/.pi/agent/ext/rewind`. Nothing is uploaded.

### Does it work with the original pi?

No. This extension is for pi-rust. For pi, use [`@ayulab/pi-rewind`](https://www.npmjs.com/package/@ayulab/pi-rewind).

## Benchmarks

### Compact checkpoints

On a synthetic 20,000-file Git checkout, the compact build used **97.7% less disk** than v0.7.0. It kept 20 files after ten edits instead of 20,250. Tduyng reused the project's Git objects and still needed less additional space.

| Linux ARM64 · 10 edits | First turn | Reopen | Later turns | Extra disk | Files added |
| --- | ---: | ---: | ---: | ---: | ---: |
| Rewind · v0.8.0 | 126.7 ms | **77.4 ms** | **21.9 ms** | 2.55 MiB | **20** |
| Rewind · v0.7.0 | 195.1 ms | 102.5 ms | 50.6 ms | 112.36 MiB | 20,250 |
| @tduyng/pi-rewind 0.0.7 | **100.7 ms** | 109.9 ms | 84.5 ms | **0.38 MiB** | 74 |

The compact build had shorter later turns than Tduyng in all seven workloads. It used less disk in four: untracked source, text, binary appends and binary insertions. Compared with v0.7.0, it saved space in every case, but later turns on the two source trees and three large files took 4–9 ms longer.

These are medians over three rounds with two sessions each. They include the host, a local scripted model and a shell edit. Rewind ran on pi-rust and Tduyng on upstream pi. See [all seven workloads and raw data](benchmarks/README.md#compact-checkpoints), the [published extensions including Ayulab](benchmarks/README.md#turn-times) and [restore, memory and write costs](DESIGN.md#compact-checkpoint-costs).

### v0.7.0 performance gains

These earlier tests timed Rewind directly on Linux ARM64 with 20,000 files. The first row compares releases. The other rows compare the v0.7.0 engine before and after optimization.

| Measurement | Baseline | Before | Optimized |
| --- | --- | ---: | ---: |
| First tool in a later session | v0.6.0 | 2,365 ms | **21 ms** |
| Later tool wait | [Earlier engine][earlier] | 9.3 ms | **3.1 ms** |
| Restore with preview | [Earlier engine][earlier] | 44.4 ms | **33.5 ms** |
| List 1,000 repeated prompts | [Earlier engine][earlier] | 326 ms | **7.7 ms** |
| Peak memory over 25 edits | [Earlier engine][earlier] | 45.5 MiB | **17.1 MiB** |
| Filesystem output over 25 edits | [Earlier engine][earlier] | 46.0 MiB | **2.6 MiB** |

[earlier]: https://github.com/yannelli/pi-rust-rewind/commit/8624d23

The optimization pass reduced writes but left the store at 109.3 MiB in [this test](DESIGN.md#cost). [Linux, macOS and Windows runs](https://github.com/yannelli/pi-rust-rewind/pull/1) also showed faster restores and prompt selection. Cold imports, later tool waits and undo varied by platform.

## Development

```sh
cargo test
PI_BIN=/path/to/pi PI_REQUIRE_E2E=1 cargo test --test e2e   # in the real pi
cargo test --lib --features portable-dir                    # the Windows file access
PI_REWIND_TEST_SEEDS=500 cargo test --release random        # more random restores
cargo build --release --locked
python3 scripts/bench.py target/release/pi-rust-rewind --rewind
cargo about generate --locked --fail -c about.toml about.hbs -o THIRD-PARTY-LICENSES.md  # after a dependency change
```

The benchmark uses a temporary Git project with 20,000 files. `--rewind` also checks restore and undo, opens a second project in the same store, lists 1,000 repeated prompts and rescans a recent 16 MiB file. On Windows use `python` and `target/release/pi-rust-rewind.exe`.

To compare locally, add `--baseline /path/to/earlier/build`. For Linux, macOS and Windows, run the CI workflow on the branch to measure. Enter the earlier snapshot engine commit in `baseline`. This runs a release comparison instead of the debug test suite. Each runner measures both builds with 4,000 files for six rounds, alternating which runs first.

[DESIGN.md](DESIGN.md) describes the snapshots, the store, and the rules for restores.

## License and credits

[GPL-3.0-or-later](LICENSE).

The `/rewind` command and its settings follow [`@ayulab/pi-rewind`](https://www.npmjs.com/package/@ayulab/pi-rewind) by [ayu](https://github.com/ayu-exorcist) and the [oh-my-pi](https://github.com/ayu-exorcist/oh-my-pi) contributors. Version 0.6.0 of this repository was a Rust port of it. Version 0.7.0 has a new engine that was written from [DESIGN.md](DESIGN.md). [NOTICE](NOTICE) has the copyright holders. [THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md) has the licenses of the Rust crates in the binary.
