# rewind design

`/rewind` takes the files, the chat, or both back to an earlier turn. This document is the design record of the implementation in `src/`. Change both together.

## Goals

1. A read-only tool does not wait for a snapshot. An unchanged turn adds no checkpoint.
2. The first snapshot of a workspace is paid once, not once per session.
3. A restore never loses data: it touches only files it knows, it can be undone, and a crash halfway can be recovered.
4. Existing users keep their settings, their command, and their old checkpoints.

## Terms

- **Workspace**: the session's cwd. All paths are relative to its canonical path.
- **Store**: `<agentDir>/ext/rewind/store/`, shared by all sessions and workspaces.
- **Object**: immutable bytes identified by their SHA-256. A loose file, a packed record or a list of shared regions can represent the same object.
- **Snapshot**: the id of the root directory node of a workspace at one moment.
- **Covered** path: a file, symlink, or directory that a snapshot records. Everything else is **uncovered**.

## Snapshots

- A directory node is an object that lists its entries in sorted order: name, kind (file, symlink, directory), permission bits, and the object id of the content, the link target, or the child node. Equal directories share one object, so comparing two snapshots skips equal subtrees. Empty directories have a node too.
- The permission bits are recorded as a whole on Unix, not only the executable bit: a deleted file with mode 600 must not come back readable for others. The bits of a git tree are only "executable" or not, and Windows has none. Such a mode is equal to every mode with the same executable bit, and a file that replaces another one then keeps the other bits.
- A node also lists the topmost uncovered paths directly below it, with a reason (excluded, nested repository, too large, unreadable, special file). Restores need them.
- Names are bytes on Unix. A name that is not UTF-8 survives a round trip, also in the JSON files of the store, which write such bytes as `%XX`. On Windows, a name that is not valid Unicode is uncovered.
- Scanning stats every covered candidate. Reusing a file without hashing it requires a settled cache record with matching metadata: size, mtime in nanoseconds, and on Unix also ctime, inode, and mode. A cached entry is not trusted when its mtime or ctime is less than 2 seconds before the scan that recorded it, or after it, because a later write can leave the same stat data.
- A scan sorts each directory once and reuses its records until something changes. On Linux a repeat listing reads names into one buffer and sorts slices of it. A byte-for-byte match lets the scan reuse the names, not skip any stat checks. A covered file or link can skip another rule match only in the same session, with unchanged metadata, the same inclusion state and the same ignore rules all the way to the root. A scan loaded from disk has no saved rule decisions.
- Files up to 1 MiB are hashed in memory. Larger files stream through a bounded buffer. The scan hashes every byte of an unsettled file even when its metadata matches. After a copy it checks both the open file and the path again. When the file changed meanwhile, it copies it again, at most 3 times, then records it as unreadable. A file whose content has another size than its stat data counts as changed.
- A path that goes away between the listing and the stat is recorded as unreadable, and a directory whose stat data changes during its listing is listed again. A snapshot that misses a file for this reason would let a restore delete it.
- Scanning and hashing use up to 8 threads. No subprocess runs for a scan.
- Objects are immutable. A scan can reuse loose objects from v0.7.0 and packed objects from other sessions. A missing or truncated copy cannot satisfy a cache hit on reopen.
- The scan cache is one file per workspace in `store/scans/`, with a checksum. Version 2 stores directory paths and node IDs followed by differences between consecutive stat records. Names and content IDs come from the verified directory nodes. Invalid metadata or a missing node invalidates the cache. Version 1 remains readable. The warm-up and first successful snapshot save it if it changed. Later snapshots refresh it at most once a minute. Shutdown uses the time left in the checkpoint budget for a final save. Only this cache can lag behind. A crash can mean more work on the next scan, not a lost checkpoint.
- `store/id` changes when objects are removed. A new session, a generation change or an invalidated pack makes the scan check the objects in this workspace's cache. For a packed file it checks the index and any referenced regions. For loose objects Unix checks the paths directly. Windows reads at most eight directory entries per requested object in each shard before checking the remaining paths directly. The old record stays until the scan can tell whether the file itself was deleted.

### What is covered

- Regular files, symlinks, and directories below the workspace. A symlink is recorded by its target and never followed.
- `.gitignore`, `.ignore`, `.git/info/exclude`, and the user's global git excludes apply, also outside a git repository. When the workspace is below the top of a repository, the ignore files between them apply too. git applies ignore rules only to untracked files. A snapshot does not read the git index, so ignored files that git tracks are uncovered.
- Always uncovered: `.git`, the store, the agent directory when it is inside the workspace, the `.jsonl` files in the directory of the running session file, the temporary files of a restore, a directory below the workspace that has its own `.git` (file or directory), and a directory tagged with a valid `CACHEDIR.TAG`.
- A short built-in list of dependency, build, and cache directories and editor or OS litter applies as well. It names only what tools create under names that projects do not use for sources, so `build`, `dist`, `out`, and `vendor` are not in it.
- Precedence, the first match decides: the always uncovered paths, `checkpoint.include`, `checkpoint.exclude`, the ignore files from the closest directory to the top, `info/exclude`, the global excludes, the built-in list. A `!pattern` in an ignore file therefore brings back a path of the built-in list.
- Below an excluded directory, only an include pattern with a `/` applies, and the scan looks only into the directories that the pattern names. An include such as `.env` would otherwise read all of `node_modules`.
- A file above `checkpoint.maxFileMB` is uncovered. The default is 256.
- No snapshots when the workspace is the home directory or a directory above it, a file system root, the agent directory, or in the directory of the sessions. The extension says so once per session.

## When snapshots happen

- `before`: right before the first tool call of a turn that may change files. The tool waits for it. Tools that cannot change files are pi's built-in `read`, `grep`, `find`, and `ls`. Every other tool counts as one that can. Tool calls that arrive while the snapshot runs wait for the same snapshot.
- `after`: when the run ends (`agent_end`), and at `session_shutdown` for a run that was cut off. Only when `before` exists.
- At the first run of a session, a background scan starts at `agent_start`. It fills the cache and the store while the model thinks. It is never used as a snapshot, because tools may already be writing. It ends early when a snapshot already waits.
- The wait for `before` is limited by `checkpoint.stageBudgetSeconds` (default 10). After that, the tool runs, the turn has no checkpoint, and one notice per session says so. The scan continues in the background to fill the store, so a later turn can finish in time.
- A turn whose `before` and `after` have the same covered files writes no session entry. The ids can still differ, for example by a new ignored file.
- When the next tool that can change files comes before `after` is done, it waits for `after` first within the same budget, else that turn is dropped with one notice. A turn never records edits of a later turn.
- A user message that pi delivers during a run (steering or a follow-up) starts a turn of its own. The next tool that can change files takes one snapshot, which is the `after` of the old turn and the `before` of the new one. Without this, the files at that message could not be restored. The `input` event tells that such a message waits, so other runs read the session only when files changed.
- An error of the store does not stop a tool. The turn has no checkpoint, and one notice per session says why.

The session entry has the custom type `rewind-turn`:

```json
{ "v": 1, "userEntryId": "…", "before": "<id>", "after": "<id>", "changed": 2, "created": 1, "deleted": 0, "files": ["src/a.rs", "src/b.rs"] }
```

`files` has at most 5 names. Readers ignore unknown fields and entries with another `v`. A run without any user message before it writes no entry.

## The state of an earlier turn

The files at a user message are the `before` of the first checkpoint at or after that message on the branch. Without one, no turn since then changed files. The message then has the newest files of the session, see below. Without newest files there is nothing to restore. It never falls back to the `after` of an older checkpoint, because that could throw away edits made by hand.

- A checkpoint belongs to its user message by `userEntryId`, wherever the entry is. A user who moves in the tree to the last answer of a turn leaves the entry of that turn beside the new branch.
- Several entries can name the same user message, because a retry or a notification starts another run without a new message. For the files at the message, the first one counts: its `before` is the state when the user sent the message. For the end of a branch, the last one on the branch counts.

## Newest files

After two restores in a row, the undo leads only to the state between them. The newest files keep the state before the first one in reach.

- They are the workspace right before the restore that led away from the newest state: the undo snapshot of that restore, so they have the edits that the user made by hand. The first restore since the last run that changed files leads away from it.
- Later restores and undos do not replace them, and edits by hand between those are not part of them.
- A restore that brings the workspace back to them ends the way out. From then on the workspace is the newest state, with every edit by hand, and nothing offers to replace it. The next restore leads away again, and its undo snapshot becomes the newest files.
- A run that changes files ends them, because its own checkpoint is newer. A run without changes does not.
- A restore that was refused or rolled back changes nothing about them.
- A message without a checkpoint at or after it has them when the user sent it before the first restore since the last run that changed files. A message that was sent later can have seen older files, so it offers only the chat. This holds also after a way back, where the message did see the newest state: the option in the first dialog leads there.
- A run below the message on another branch also came after it: when only such a run changed files, the message has the `before` of that run, not the newest files. Otherwise, going back to a turn and then to a question before it would bring newer files.
- When the workspace differs from them and the undo of the last restore leads elsewhere, the first dialog has an option for them.
- They belong to one session and are in its list, so they survive a restart and count as used for the cleanup.

A restore led back when its target has everything that the newest files cover, and when no path stayed as it is. When rules left a path alone, a scan at the end tells whether its content is right. The list then gets the token of that restore (`back`), and `restores/<workspace>.last` always has the token of the last restore in the workspace. Only when both are equal, the workspace is the newest state. A fork or a second session in the same directory can restore in between, and then the older newest files stay.

Both notes come after the change and before the journal goes. A note before the change could replace the newest files by half of them after a crash. While the journal exists no other restore starts, so a missing note cannot do harm.

A run whose end nobody noted needs a decision: pi was killed, the snapshot was too slow, or checkpoints are off. Before its first tool that can change files, the list gets the id of the files at that moment (`openRun`), or of the target of the last restore when there is no snapshot. At the end of the run or the next start of the session, the files are compared with it. When they differ, the run ended the newest files. This costs nothing in a session without newest files.

How the other restores fit:

- Restores on a resume, a fork, a clone, or a move in the tree are file restores. They set and keep the newest files as those of `/rewind` do.
- A move in the tree to a user message, and a fork before one, use the files of that message by the rule above.
- An answer, a resume, and a clone name the end of a branch. They have the `after` of its last checkpoint as before, also when there are newest files: it is the moment after that turn, and the newest files stay in reach.
- A fork and a clone take the newest files of their parent along before they restore anything, because the user goes on with the same workspace. A new session, `pi --fork`, and another session in the same directory have none of them.

## `/rewind`

1. List the user messages of the current branch, newest first: the first line of the message shortened to fit, how long ago it was, and what its turn changed, for example `3 files: src/a.rs, src/b.rs, …`. Add an entry to undo the last restore when there is one, and one for the newest files when they are out of its reach.
2. Resolve the files for the selected message only. Compare the workspace with the target and offer what applies, with the effect in the text, for example `Files and chat (2 changed, 1 deleted)`, `Files only (…)`, `Chat only`. When the files already match, or are not available, offer only the chat and say why. An undo and the newest files ask with the same counts, because the files can have changed since the restore.
3. Restore the files first, then the chat with `ctx.navigateTree(userEntryId, { summarize: false })` through `pi.call`, and put the message text back in the editor.
4. A restore carries out only the plan that the user saw. When the files changed while the dialog was open, it refuses.
5. When the file restore fails, say what happened and change nothing else. The chat goes back only when the user confirms it.

It works through the dialogs of RPC clients and in the TUI. Without a UI, or while the agent runs, it answers with a notice.

## Restores

A restore compares the workspace with the target snapshot and plans three lists: write, delete, and leave.

1. Take the lock of the workspace. Snapshots share it, so no process records half of a restore. Refuse when an earlier restore did not finish.
2. Scan the workspace now. This is the undo snapshot. When it cannot complete, stop before any change. Restores do not use the turn budget.
3. Plan against the target. Delete a path only when it is covered now, absent from the target, and not at or below a path that the target records as uncovered. Leave a path alone when it exists now but is uncovered, even when the target has content for it: no snapshot has its current content. Leave a directory that should become a file when it holds an uncovered path. The notice names what was left.
4. Check that every object the plan needs exists and matches its id: the new content, and the old content for the way back. A damaged copy of something that is still in the workspace is made again. Otherwise stop before any change. Then sync these objects to the disk.
5. Write a journal with the undo snapshot, the target, the plan, the session, and what its list says about restores. Then name the undo snapshot in the list as the last restore, and as the newest files when the restore leads away from the newest state. At the end, note the token of the restore and a way back, and remove the journal. The journal comes first, because it can correct the list after a crash. A rollback corrects the list before it removes the journal, for the same reason.
6. Look at every path of the plan and hash what is there. A path that does not have the content of the scan stops the restore, also when its stat data is the same: a scan can miss a change, and here that would overwrite the only copy. The path must be in the directory listing with exactly its name, because on a file system that ignores case, `readme` also opens `README`.
7. Prepare: write every new file and symlink under a temporary name (`.pi-rewind-…`) in the closest directory that exists before and after the restore. A full disk or a directory without write permission stops the restore here, before any change.
8. Mark that the changes begin. The mark stays until the journal goes. Then change names only: deletes, removed directories, new directories, writes, and the permission bits of new directories. Deletes come first to make room for a directory in the place of a file, and for names that differ only in case.
9. Right before each change, check that the file is still the one from step 6. A replaced file is exchanged atomically with the prepared one and checked once more under the temporary name. A deleted file first moves to the temporary name and is checked there. When it changed at the last moment, it goes back. Without an atomic exchange (Windows, some file systems), the check comes right before the rename.
10. Remove directories that the target does not have, once they are empty. The undo snapshot records them, so an undo creates them again. A directory with uncovered paths stays.
11. When a step fails, roll back and report both outcomes. A rollback is steps 6 to 10 in the other direction. It keeps files that someone else changed and names them.

Every step opens the directories from the workspace down with `openat` and `O_NOFOLLOW`, so no step follows a symlink out of the workspace, even when another program swaps a directory at that moment. When the target has a directory where a symlink is now, the restore replaces the link. This is why the crate uses `rustix`: std has no call relative to a directory handle. On Windows, each step checks the path for links and then acts, which leaves a gap of microseconds.

### After a crash

A journal without an owner of the workspace lock is from a dead process. A lock counts as owned only when it lasts for 0.3 seconds, because a program that is being started holds a copy of it for a moment. At `session_start` it gives a notice, and nothing changes on its own. `/rewind` then offers to finish the restore, to undo it, or to keep the files as they are. Finishing and undoing use the paths of the plan only. A path that has neither the old nor the new content was changed after the crash and stays as it is.

The answer goes to the list of the session that restored and to that of the session in which the user answers, which is often a new one:

- Finish: the restore happened. When it had not changed any file before the crash, it begins only now, so edits by hand since the crash belong to the newest files. When a run ended the newest files after the crash, they become the workspace right before the finish. This is written before the first change, so a second crash does not lose it.
- Undo: the restore did not happen.
- Keep: the restore happened when it changed any file, else not. Its temporary files go away.

A finished restore led back only when no path was kept, and a kept one only when every path has its new content. Otherwise the newest files stay as they were.

A temporary file that a crash left is removed when its content is known: before the changes of step 8, each one is a copy from the store, and after that, its hash must be that of the old or the new content. Any other one is a file of the user from the last moment before the crash. It gets the name of its path with `.kept-1`, and the notice names it.

The undo snapshot stays available as the last restore of the session until the next restore. A rollback puts the earlier one back.

## Other session events

| Event | Behavior |
| --- | --- |
| `session_start`, reason `resume` | With `checkpoint.restoreOnResume`, restore the files of the end of the branch |
| `session_start` after a fork before a user message | With `checkpoint.restoreOnFork`, restore the files at that message |
| `session_start` after a fork at an entry (clone) | With `checkpoint.restoreOnClone`, restore the files of the end of the new branch |
| `session_before_tree`, `session_tree` without a summary | `rewind.restoreOnTree`: `ask` shows a confirmation when the files would change, `always` restores, `never` does nothing. A target that is a user message uses the files at that message. Another target uses the files of the end of its branch. |
| `session_compact` | Not used. Old entries can be gone from the context but not from the session, so checkpoints keep working. |

- The files of the end of a branch are the `after` of its last checkpoint.
- A restore that `/rewind` starts does not make the `session_tree` handler ask again.
- `session_before_fork` says where the fork is, and `session_shutdown` names the session file of the fork. The old process then leaves a note in `store/forks/`, and the new one reads and removes it.
- `pi --continue` and `pi --fork` start with the reason `startup`, so they restore nothing.

## Settings

The keys are fixed, because users have them in their files. Later layers win per key: the `ayu` object in pi's settings (`settings.get`), `<agentDir>/ext/rewind.json`, and `<cwd>/.pi/ext/rewind.json` (in a git worktree without the file, the main checkout's copy). Each has the shape `{ "rewind": {…}, "checkpoint": {…} }`.

| Key | Default | Meaning |
| --- | --- | --- |
| `rewind.restoreOnTree` | `"ask"` | `"ask"`, `"always"`, or `"never"` |
| `checkpoint.enabled` | `true` | `false` turns off snapshots and restores. `/rewind` then restores only the chat. |
| `checkpoint.autoCheckpoint` | `true` | `false` takes no snapshots. Restores still work. |
| `checkpoint.restoreOnResume`, `restoreOnFork`, `restoreOnClone` | `false` | See above |
| `checkpoint.exclude`, `checkpoint.include` | `[]` | gitignore patterns |
| `checkpoint.maxFileMB` | `256` | Larger files are uncovered |
| `checkpoint.stageBudgetSeconds` | `10` | How long a tool waits for `before` |
| `checkpoint.gitTimeoutSeconds` | `120` | Limit for git when it reads old checkpoints |

A malformed file or value gives one warning and is skipped. In a project that pi does not trust, the three `restoreOn…` keys and `restoreOnTree: "always"` from the project file and from the project's part of pi's settings are ignored with a warning. The same keys from the user's own files still apply. pi's answer can mix both, so in such a project these keys come from the user's `settings.json` itself.

## Old checkpoints

Releases before 0.7.0 wrote session entries with the custom type `pi-checkpoint`: `{ "v": 2, "kind": "checkpoint", "userEntryId", "beforeCommit", "afterCommit", "prompt", "fileCount", "fileChanges": [{ "path", "added", "removed" }], … }`. The commits are in a bare git repository at `<agentDir>/ext/rewind/sessions/<key>/.git`. `<key>` is the stem of the session file, or `ephemeral-<session id>` without one, with every character other than ASCII letters, digits, `-`, `_`, and `.` replaced by `_`. A forked session can name commits that are only in the repository of its parent session, which the first line of its session file names (`parentSession`).

- These entries appear in `/rewind` like new ones.
- When one is chosen, its tree is read with `git ls-tree` and `git cat-file --batch` into the store and restored like any snapshot.
- Old commits do not record uncovered paths. For them, a restore never deletes a path that the current rules, the old repository's `info/exclude`, or the ignore files in the commit itself leave uncovered. The last ones matter when the user stopped ignoring a file since. It also keeps empty directories, which git does not record, and submodules. The option shows the number of deletes.
- git runs with a time limit and without the variables that point it to another repository. Nothing writes to an old repository. Without git or without the repository, `/rewind` offers only the chat and says why.
- All of this is in `src/legacy/`.

## Storage

| Path in the store | Content |
| --- | --- |
| `objects/ab/cdef…` | Loose objects, including v0.7.0 checkpoints |
| `packs/*.pack` | Immutable data and its index |
| `packs.lock` | Serializes pack publication between writers |
| `id` | Changes when objects are removed |
| `lock` | Snapshots and restores share it, cleanup owns it |
| `scans/<workspace>` | The scan cache |
| `sessions/<key>.json` | The snapshots that a session uses, the paths of its session file and its workspace, its last restore, and its newest files |
| `restores/<workspace>.*` | The journal, the mark of step 8, the token of the last restore, and the lock of a workspace |
| `forks/<key>.json` | Notes for forked sessions |
| `cleanup.json` | When the last cleanup ran, and since when no session was found for an old repository |

- The store is readable only for the user, because it holds copies of the user's files.
- `<key>` of a list is the stem of the session file and a part of the hash of its path: session files in two directories can have the same name.
- A snapshot is named in the list of its session under the same lock as its scan. A fork copies the list of its parent. A session without a list, such as a copied session file, gets one from its entries.
- At most once a day, in the background, cleanup removes objects that no list and no journal names, and lists whose session file has been missing for 7 days (from the first time it was seen missing). It never removes an object that is younger than a day.
- An old repository belongs to a session by the name only and does not say where the session file is. Cleanup looks in `<agentDir>/sessions`, in the session directories of the environment and the user's settings, and at and next to the session files of all lists. pi can keep sessions elsewhere (`--session-dir`, another environment, a project's settings), so a session that is not found can still exist. An old repository therefore goes only when no session was found for it for 90 days and nothing in it was modified for 90 days. The repository of a parent stays while a fork of it is found.
- A look for sessions that is not complete counts as if every old repository had a session, and the 90 days start again. This applies to a directory that is missing, unreadable, or too deep, a session file whose parent cannot be read, and a `settings.json` or list that cannot be read. Links are followed.
- Cleanup gives up when it cannot get the lock at once, and ends early when a snapshot of the same process needs the store. A list or journal that it cannot read ends it, because it could name any object. A list that stays unreadable for 7 days is removed.
- Locks are `std::fs::File` locks. On a file system without locks, snapshots go on and cleanup does not run.

### Packed objects

A file keeps the same SHA-256 ID whether stored loose, compressed or split into regions. Small objects use raw bytes or independent compressed blocks, whichever is shorter. A block expands to at most 1 MiB. Its instructions copy a literal run or refer to bytes already decoded in that block.

Files over 1 MiB split into regions of 16–128 KiB, except for a possible shorter tail. Each cut depends on nearby bytes, not the distance from the start of the file. Inserting a line can shift a later region without changing its ID. The large-file record contains an ordered list of region IDs and a checksum of the list. The reader verifies each region and checks the size and SHA-256 of the reassembled file. A region cannot name another list. Files too large for the worst-case list (just under 32 GiB of input) stream to loose objects if the configured limit allows them.

A pack holds at most 64 MiB of payloads and 65,536 entries. It starts with `RWPCK001`. Payloads precede a sorted index of 49-byte entries: content ID, absolute offset, stored length, original length and representation. The footer contains the entry count and SHA-256 of the index. Larger indexes have a separate checked membership filter. A bad filter cannot make an object disappear. There is no second on-disk catalog to commit. A writer syncs a private temporary file before renaming it into the pack directory. A snapshot cannot be recorded until all its packs have been published.

Projects share the pack directory. Readers can use a newly published pack without restarting. The first packed write in a scan takes a separate writer lock and checks for concurrent publications. Scans with fewer than eight entries and no existing packs can still use loose files for small objects. Pack names contain the file modification time and a random ID. A changed timestamp prompts revalidation rather than rejecting a copy restored from backup.

Daily cleanup marks file regions as well as directory and file objects. It keeps regions referenced by new packs even if no session names those packs yet. Under the exclusive lock, cleanup can merge older small packs and rewrite a partially live pack. It verifies live payloads and publishes their replacements before retiring old files. A missing root or an unreadable index stops reclamation rather than guessing what a snapshot needs.

## Tests

- `src/engine/tests/`: the engine on real files. `random.rs` compares random edits, snapshots, and restores with full copies. `kills.rs` ends a restore at each step, also in a real process, and recovers it both ways. `swaps.rs` swaps directories for symlinks. `aliases.rs` plays a file system that ignores case.
- `src/tests/`: the extension over the protocol, against a small pi with a session. `random.rs` plays random sessions, goes to every message after several restores, and compares the files with a model that has full copies.
- `tests/`: the program itself, and the real pi in RPC mode.
- The feature `portable-dir` runs the engine tests on the file access that Windows uses.

## Cost

The [extension comparison](benchmarks/README.md) measures retained disk space and complete turns. The tests below measure the engine separately.

### Compact checkpoint costs

These median waits are for the extension protocol alone on Linux ARM64, with 20,000 files and six rounds alternating the order of the builds. Both executables were built locally with Rust 1.98.1 for `aarch64-unknown-linux-musl`, the Linux ARM64 marketplace target. The [full-turn comparison](benchmarks/README.md#compact-checkpoints) uses the published v0.7.0 binary, two real hosts and different edits. The older release measurements below used native GNU builds of the engine.

| Wait in ms | v0.7.0 | Compact |
| --- | ---: | ---: |
| First tool, empty store | 180.2 | 130.7 |
| First tool after 1.5 s of background scanning | 87.0 | 61.0 |
| First tool in a later session | 66.6 | 57.7 |
| Tool on a later turn | 19.8 | 3.3 |
| End of a turn with changes | 27.1 | 14.1 |
| End of an unchanged turn | 19.7 | 3.1 |
| Read-only turn | 0.2 | 0.2 |
| Restore with preview | 67.9 | 29.4 |
| Undo with preview | 73.4 | 33.8 |
| Reopen a one-file project sharing the store | 6.5 | 5.8 |
| List 1,000 repeated prompts | 9.7 | 9.7 |
| Tool with an unsettled 16 MiB file | 16.6 | 10.5 |

The store's regular files occupied 109.3 MiB on v0.7.0 and 2.5 MiB with packs after two sessions. The median later tool wait fell, but the longest observed wait rose from 21.8 to 27.5 ms. The longest end of a changed turn rose from 31.7 to 37.5 ms.

The [25-edit test](benchmarks/edits.py) starts a fresh process after import. Over four alternating rounds, GNU `time` measured these medians through normal shutdown:

| Resource | v0.7.0 | Compact |
| --- | ---: | ---: |
| Peak RSS | 8.66 MiB | 7.52 MiB |
| User + system CPU time | 7.33 s | 1.87 s |
| Filesystem output | 2.63 MiB | 0.53 MiB |

The [longer run](benchmarks/history.py) used 4,000 files and five sessions before daily cleanup. Each row shows one ten-edit session. The first wait includes starting that session's first snapshot and finishing the turn. Later waits are the median of the next nine turns. The test restores the last edit and undoes the restore before measuring the store.

| Edits so far | Build | First ms | Later ms | Files | Disk MiB |
| ---: | --- | ---: | ---: | ---: | ---: |
| 10 | v0.7.0 | 54.9 | 15.0 | 4,090 | 22.83 |
| 10 | Compact | 57.2 | 12.7 | 20 | 0.60 |
| 110 | v0.7.0 | 28.3 | 14.6 | 4,492 | 24.80 |
| 110 | Compact | 30.5 | 13.4 | 122 | 1.40 |
| 220 | v0.7.0 | 28.0 | 14.7 | 4,934 | 26.97 |
| 220 | Compact | 32.7 | 14.8 | 234 | 2.29 |

To reproduce, build v0.7.0 and the compact revision separately with `cargo build --release --locked --target aarch64-unknown-linux-musl`. Save the two executables as `$baseline` and `$candidate`, then run from the compact checkout:

```sh
python3 scripts/bench.py "$candidate" --baseline "$baseline" --rewind --files 20000 --rounds 6
python3 -m benchmarks.edits "$baseline" "$candidate" --files 20000 --rounds 4
python3 -m benchmarks.history "$baseline" "$candidate"
```

### Scan cache

On a 20,000-file fixture, the v2 cache took 128,345 bytes instead of 1,887,488. The median save fell from 2.58 to 0.55 ms and load from 2.15 to 0.90 ms. These are seven alternating samples on Linux ARM64 using the native GNU release build, not full session starts. Both representations must decode to identical directory records and reopen to the same snapshot. Run `cargo test --release measure_scan_cache -- --ignored --nocapture`.

### v0.7.0 release measurements

These are median waits in milliseconds on Linux ARM64 (16 cores, ext4). The benchmark creates a temporary Git project with 20,000 files occupying 105.7 MiB. It drives the extension over RPC without a model. Restore and undo include the preview, with immediate answers to dialogs. The benchmark checks the resulting bytes.

| Case | v0.6.0 | Earlier engine (`8624d23`) | Optimized (`2d604ee`) |
| --- | ---: | ---: | ---: |
| First tool, empty store | 2,426 | 116.8 | 110.5 |
| First tool after 1.5 s of background scanning | 2,384 | 36.2 | 35.2 |
| First tool in a later session | 2,365 | 32.7 | 21.0 |
| Tool on a later turn | 76.9 | 9.3 | 3.1 |
| End of a turn with changes | 101.5 | 14.3 | 10.0 |
| End of an unchanged turn | 76.1 | 6.4 | 3.0 |
| Read-only turn | 151.7 | 0.14 | 0.13 |
| Restore the last edit | — | 44.4 | 33.5 |
| Undo the restore | — | 46.3 | 38.1 |
| Reopen a one-file project sharing the store | — | 19.3 | 6.6 |
| List 1,000 repeated prompts | — | 326.1 | 7.7 |
| Tool with a recent 16 MiB file | — | 29.0 | 11.6 |

Run `cargo build --release --locked` at each revision. Use the same [benchmark](scripts/bench.py) with each executable. The two engine builds ran six rounds each, alternating which ran first. The published version ran three rounds without the extra cases.

```sh
python3 scripts/bench.py /path/to/engine --baseline /path/to/earlier --rewind --files 20000 --rounds 6
python3 scripts/bench.py /path/to/v0.6.0 --files 20000 --rounds 3 -- rewind
python3 -m benchmarks.edits /path/to/earlier /path/to/engine   # Linux, GNU time
```

The first scan still has to read every covered file. After the background scan, files created within the two-second timestamp window still need a full hash. The first two rows vary with disk load and file age.

Counting blocks allocated to regular files, the store after two sessions occupied 161.4 MiB on v0.6.0 and 109.3 MiB on both engine builds. The optimized Linux ARM64 binary grew by 64 KiB. The [comparison with other extensions](benchmarks/README.md) also counts directories and growth in the project’s `.git`, and uses a different sequence of edits.

For a separate write test, start a new session after importing the project, append one line to each of 25 different files in separate turns, then shut down normally. GNU `time` measured the extension process including shutdown, not workspace creation. Over four alternating rounds, median peak RSS fell from 45.5 to 17.1 MiB and filesystem output from 46.0 to 2.6 MiB (512-byte blocks). These are writes charged to the process, not physical disk traffic.
