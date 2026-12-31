<p align="center">
  <img src="brand/cover.jpg" width="100%" alt="pi-rust-rewind: a cream chevron plate pulled left out of a stack of rust-colored plates, beside yannelli/pi-rust-rewind.">
</p>

<h1 align="center">pi-rust-rewind: checkpoints and /rewind for the pi-rust coding agent</h1>

<p align="center">
  <b>Undo your coding agent's changes.</b> Go back to any earlier turn and restore the files, the conversation, or both.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#commands">Commands</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#settings">Settings</a> ·
  <a href="#faq">FAQ</a> ·
  <a href="LICENSE">GPL-3.0-or-later</a>
</p>

pi-rust-rewind is an extension for [pi-rust](https://github.com/yannelli/pi-rust), a terminal coding agent. It saves a checkpoint of the working directory for each turn of the agent. `/rewind` lists the earlier turns and restores the one you pick. Your own Git history, branches, and staged changes stay as they are.

This is a Rust port of [`@ayulab/pi-rewind`](https://www.npmjs.com/package/@ayulab/pi-rewind/v/0.4.6) 0.4.6 by [ayu](https://github.com/ayu-exorcist) and the [oh-my-pi](https://github.com/ayu-exorcist/oh-my-pi) contributors. It has the same license, [GPL-3.0-or-later](LICENSE). For upstream pi, use the original.

## Install

```sh
pi install marketplace:rewind
```

To build it from source, which needs [Rust](https://rustup.rs):

```sh
pi install git:github.com/yannelli/pi-rust-rewind
```

The extension needs `git`.

## How it works

- At the first assistant message of a turn, the extension snapshots the work tree (`beforeCommit`). At `agent_end` it snapshots again (`afterCommit`) and appends a `pi-checkpoint` session entry: `{ v: 2, kind: "checkpoint", turnId, userEntryId, beforeCommit, afterCommit, prompt, fileCount, fileChanges: [{ path, added, removed }], createdAt }`. `createdAt` is milliseconds since the epoch.
- Snapshots go to a bare shadow repo, `<agentDir>/ext/rewind/sessions/<session file stem>/.git` (`ephemeral-<session id>` without a session file). Git runs with `--git-dir` set to the shadow repo and `--work-tree` set to the session cwd. `GIT_DIR`, `GIT_INDEX_FILE`, and related variables are removed from the environment. The user's `.git`, refs, and index stay unchanged.
- An unchanged work tree reuses the previous commit. Every turn still gets an entry, so conversation restore works.
- Staging runs in batches of up to 500 files or 16 MiB; a file of 16 MiB or more gets a batch of its own. Each batch updates the shadow index, so its work is kept when a turn stops waiting.
- A turn waits up to `stageBudgetSeconds` for its pre-turn snapshot. When the work tree is large (for example a home directory as cwd), the first snapshot can take longer. The turn then runs without a checkpoint, the extension shows one notice per session, and staging continues after each turn until the snapshot is complete. A snapshot commits only a complete tree, so every checkpoint restores consistently. When a turn's post-turn snapshot is still unfinished as the next turn starts, the extension drops that turn's checkpoint with one warning, so the checkpoint never takes in later edits. Restores and fork copies stage the whole tree first and do not use the budget.
- A file that git cannot store within `gitTimeoutSeconds` is left out of later snapshots of the session (listed in `<storage>/.git/info/pi-rewind-skip`), with one warning that names it.
- The shadow repo honors the work tree's `.gitignore` files, the built-in excludes, and the `exclude` and `include` settings. Nested git repos and the storage dir are excluded. Files over `maxFileMB` are not snapshotted.
- Snapshots, restores, work-tree comparisons, and fork copies share `<storage>/.pi-checkpoint-lock/`. The lock uses numbered files created exclusively and records the holder's PID and timestamp. It expires after 3 minutes without refresh; other processes wait up to 30 seconds before reporting the holder's PID.
- A restore first takes a safety snapshot, then runs `git reset --hard <commit>` in the shadow repo. Files that are ignored or not snapshotted stay unchanged. When the reset fails, the extension restores the safety snapshot.

## Commands

- `/rewind`: lists the checkpoints of the current branch as `[n] prompt · N files changed +A -R`, plus `(current)`. Then asks for a mode:
  - `Restore code and conversation`
  - `Restore conversation`
  - `Restore code`

  When no turn from the selected one onward changed files and the work tree already matches, only `Restore conversation` shows. Code restore writes the turn's `beforeCommit`. Conversation restore calls `ctx.navigateTree(userEntryId, { summarize: false })` through `pi.call` and puts the prompt back in the editor. A failed file restore does not stop the conversation restore. It shows the `pi-rewind-code-restore-warning` widget above the editor until the next input.

## Events

- `session_start`: loads config. `resume` restores the branch's latest `afterCommit` when `restoreOnResume` is true. `fork` copies the parent session's shadow repo (`git clone --bare --local`). A fork before a user message (`/fork`) restores that turn's `beforeCommit` when `restoreOnFork` is true. A fork at an entry (clone) restores the new branch's latest `afterCommit` when `restoreOnClone` is true.
- `session_before_fork`: writes `fork-intent.json` in the parent storage for the next `session_start`.
- `session_before_tree` and `session_tree`: `/tree` navigation without a summary syncs files per `restoreOnTree`. A user message target restores its `beforeCommit`; another target restores the latest `afterCommit` on the new branch.
- `message_start`, `agent_end`, `session_shutdown`: capture checkpoints. `session_compact`: re-reads the latest `afterCommit` from the branch as the diff base. `input`: clears the warning widget.

## Settings

Same keys as upstream. Layers, later wins per key: pi settings `ayu` (`settings.get`), `<agentDir>/ext/rewind.json`, `<cwd>/.pi/ext/rewind.json`. The two files use the shape of the `ayu` tree: `{ "rewind": {...}, "checkpoint": {...} }`. A malformed file shows a warning and is skipped. In a git worktree without this file, the main checkout's copy applies.

| Key | Default | Use |
| --- | --- | --- |
| `rewind.restoreOnTree` | `"ask"` | `"ask"`, `"never"`, or `"always"`: sync files on `/tree` navigation. |
| `checkpoint.enabled` | `true` | `false` turns off checkpoints and restores. |
| `checkpoint.autoCheckpoint` | `true` | `false` turns off per-turn checkpoints. |
| `checkpoint.restoreOnResume` | `false` | Restore files when a session is resumed. |
| `checkpoint.restoreOnFork` | `false` | Restore files on fork. |
| `checkpoint.restoreOnClone` | `false` | Restore files on clone. |
| `checkpoint.exclude` | `[]` | More exclude patterns (gitignore syntax), after the built-in list. |
| `checkpoint.include` | `[]` | Patterns to keep even when excluded (written as `!pattern`). |
| `checkpoint.maxFileMB` | none | Skip files larger than this. |
| `checkpoint.stageBudgetSeconds` | `10` | How long a turn waits for its pre-turn snapshot. |
| `checkpoint.gitTimeoutSeconds` | `120` | How long git may take to store one batch of files. |

Values of `stageBudgetSeconds` and `gitTimeoutSeconds` that are not positive numbers, or too large for a duration, use the default.

When `ctx.isProjectTrusted` is false, the extension ignores `restoreOnResume`, `restoreOnFork`, `restoreOnClone`, and `restoreOnTree: "always"` from the merged pi settings and `<cwd>/.pi/ext/rewind.json`, and shows a warning. The same keys from `<agentDir>/settings.json` `ayu` and `<agentDir>/ext/rewind.json` still apply.

## Differences from the original

- The `/checkpoint` storage manager overlay is not ported.
- Staging runs in batches with a time budget, and files that git cannot store in time are left out (`checkpoint.stageBudgetSeconds`, `checkpoint.gitTimeoutSeconds`).
- Settings are also read from `ext/rewind.json` files, and restore settings of an untrusted project are ignored.
- Checkpoints are in `<agentDir>/ext/rewind/sessions/`, and the storage lock works across processes in a different way.

## FAQ

### How do I undo changes that my coding agent made?

Run `/rewind` in pi-rust, pick the turn, and choose **Restore code**. The files go back to how they were before that prompt. Changes from later turns, and edits you made yourself since then, go back too.

### Can I edit an earlier prompt and keep my current code?

Yes. Run `/rewind`, pick the turn, and choose **Restore conversation**. The files stay as they are, and the prompt returns to the editor.

### Does /rewind change my Git history or staged changes?

No. Checkpoints are in a separate repository outside your project. The extension does not write to the project's `.git`, so commits, branches, and the index stay the same.

### Does my project have to be a Git repository?

No. The extension needs `git` on your computer, but the project can be any directory.

### Which files does a checkpoint skip?

Files that `.gitignore` ignores, dependencies and caches such as `node_modules`, and Git repositories inside the project. A restore leaves them unchanged. `checkpoint.exclude`, `checkpoint.include`, and `checkpoint.maxFileMB` in the [settings](#settings) change what is covered.

### Where are the checkpoints?

On your computer, in `~/.pi/agent/ext/rewind`. Nothing is uploaded.

### Does it work with the original pi?

No. This extension is for pi-rust. For pi, use [`@ayulab/pi-rewind`](https://www.npmjs.com/package/@ayulab/pi-rewind).

## Development

```sh
cargo fmt --all --check
cargo clippy --all-targets --locked -- -D warnings
cargo test --locked
```

The tests cover config merging and project trust, shadow git on temporary repositories (the user's HEAD, index, status, and refs stay the same), budgeted staging, the storage lock, and the protocol with an in-memory host. The tests in `tests/e2e.rs` and `tests/warnings.rs` run with a real pi when `PI_BIN` is set.

## License

[GPL-3.0-or-later](LICENSE). [NOTICE](NOTICE) has the copyright holders.
