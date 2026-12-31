# Changelog

## [0.7.0] - 2026-12-31

A new engine for checkpoints and restores.

- A new session reuses the project's snapshots. In a [20,000-file Linux benchmark](DESIGN.md#cost), the first tool in a later session waited 21 ms instead of 2.4 s.
- Read-only tools do not wait for a snapshot. An unchanged turn adds no checkpoint.
- `/rewind` shows how many files change before you choose, and it can undo the last file restore.
- After several restores, `/rewind` still offers the newest files, with the edits you made yourself.
- A restore that fails puts the files back. After a crash, `/rewind` offers to finish or undo it.
- Sessions and projects share one store, and a daily cleanup removes what no session uses.
- Snapshots do not need git. Checkpoints of earlier versions still work and need git to be read.
- Files above 256 MB stay out of checkpoints by default (`checkpoint.maxFileMB`).

## [0.6.0] - 2026-12-31

First release from this repository. Earlier versions were part of [pi-rust-extensions](https://github.com/yannelli/pi-rust-extensions).

- The extension has its own program, `pi-rust-rewind`, and is licensed under GPL-3.0-or-later like the original.
- `/rewind`, the settings, and the saved checkpoints stay the same.
- On Windows, git repositories more than one directory deep in the workspace are left out of checkpoints, as on macOS and Linux.
- On Windows, a git command that takes too long is stopped completely, so the next checkpoint can start.
