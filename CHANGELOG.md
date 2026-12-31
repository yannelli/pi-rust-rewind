# Changelog

## [0.6.0] - 2026-12-31

First release from this repository. Earlier versions were part of [pi-rust-extensions](https://github.com/yannelli/pi-rust-extensions).

- The extension has its own program, `pi-rust-rewind`, and is licensed under GPL-3.0-or-later like the original.
- `/rewind`, the settings, and the saved checkpoints stay the same.
- On Windows, git repositories more than one directory deep in the workspace are left out of checkpoints, as on macOS and Linux.
- On Windows, a git command that takes too long is stopped completely, so the next checkpoint can start.
