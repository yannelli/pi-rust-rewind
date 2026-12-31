//! Which snapshots each session uses. Cleanup keeps the objects of these snapshots.

use std::collections::BTreeSet;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::files::{self, Durability};
use super::id::ObjectId;

const VERSION: u32 = 1;

/// Names the list of one session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionKey {
    name: String,
    file: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionList {
    v: u32,
    pub session_file: Option<String>,
    pub workspace: String,
    /// The key of the workspace in the store.
    pub workspace_key: String,
    pub snapshots: BTreeSet<ObjectId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_restore: Option<LastRestore>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub newest: Option<Newest>,
    /// When cleanup first found no session file, in Unix milliseconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub missing_since: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRestore {
    /// The files before the restore.
    pub undo: ObjectId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<ObjectId>,
    /// When it ran, in Unix milliseconds.
    pub at: u64,
}

/// The files right before the restore that led away from the newest state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Newest {
    pub files: ObjectId,
    /// When that restore ran, in Unix milliseconds.
    pub at: u64,
    /// When the first restore since the last run that changed files ran. A message that was sent
    /// later can have seen older files.
    pub since: u64,
    /// The token of a restore that led back to them. While it is the last one in the workspace,
    /// the workspace is the newest state, with every edit by hand since then.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub back: Option<String>,
    /// The files before a run whose end is not noted. When it changed files, these files are not
    /// the newest any more.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub open_run: Option<ObjectId>,
}

impl Newest {
    pub fn new(files: ObjectId, at: u64) -> Newest {
        Newest {
            files,
            at,
            since: at,
            back: None,
            open_run: None,
        }
    }
}

impl SessionKey {
    /// Sessions in different directories can have files with the same name, so the key also has
    /// a part of the hash of the path.
    pub fn new(session_file: Option<&str>, session_id: &str) -> SessionKey {
        let file = session_file.filter(|file| !file.is_empty());
        let name = match file {
            Some(file) => {
                let hash = ObjectId::of(file.as_bytes()).to_string();
                format!("{}-{}", file_stem(file), &hash[..12])
            }
            None => plain(&format!("ephemeral-{session_id}")),
        };
        SessionKey {
            name,
            file: file.map(str::to_owned),
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// The stem of a session file with only plain characters.
pub fn file_stem(file: &str) -> String {
    let stem = Path::new(file).file_stem().unwrap_or_default();
    plain(&stem.to_string_lossy())
}

/// Replaces everything other than ASCII letters, digits, `-`, `_`, and `.` with `_`.
pub fn plain(text: &str) -> String {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    text.chars()
        .map(|c| if is_plain(c) { c } else { '_' })
        .collect()
}

/// The lists of all sessions.
pub struct Sessions {
    dir: PathBuf,
    workspace: String,
    workspace_key: String,
}

impl Sessions {
    pub fn open(store: &Path, workspace: &Path, workspace_key: &str) -> io::Result<Sessions> {
        let dir = dir(store);
        files::create_private_dir(&dir)?;
        Ok(Sessions {
            dir,
            workspace: workspace.to_string_lossy().into_owned(),
            workspace_key: workspace_key.to_owned(),
        })
    }

    fn path(&self, key: &SessionKey) -> PathBuf {
        self.dir.join(format!("{}.json", key.name))
    }

    /// Lists are read, changed, and written back, so two processes must take turns.
    fn lock(&self) -> Option<File> {
        let file = files::open_lock(&self.dir.join("lock")).ok()?;
        file.lock().ok()?;
        Some(file)
    }

    pub fn read(&self, key: &SessionKey) -> io::Result<Option<SessionList>> {
        files::read_json(&self.path(key))
    }

    pub fn update(
        &self,
        key: &SessionKey,
        change: impl FnOnce(&mut SessionList),
    ) -> io::Result<()> {
        let _lock = self.lock();
        let list = match self.read(key) {
            // Its snapshots are unknown now. They stay in the store until cleanup takes them.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => None,
            list => list?,
        };
        let mut list = list.unwrap_or_default();
        change(&mut list);
        list.v = VERSION;
        list.session_file = key.file.clone();
        list.workspace.clone_from(&self.workspace);
        list.workspace_key.clone_from(&self.workspace_key);
        list.missing_since = None;
        files::write_json(&self.path(key), &list, Durability::Synced)
    }

    pub fn add(&self, key: &SessionKey, snapshots: &[ObjectId]) -> io::Result<()> {
        let known = self.read(key).ok().flatten();
        let has_all = |list: &SessionList| snapshots.iter().all(|id| list.snapshots.contains(id));
        if known.is_some_and(|list| has_all(&list)) {
            return Ok(());
        }
        self.update(key, |list| list.snapshots.extend(snapshots))
    }

    /// A fork has the checkpoints and the newest files of its parent.
    pub fn inherit(&self, key: &SessionKey, parent: &SessionKey) -> io::Result<()> {
        match self.read(parent)? {
            Some(parent) => self.update(key, |list| {
                list.snapshots.extend(&parent.snapshots);
                list.newest = list.newest.take().or(parent.newest);
            }),
            None => Ok(()),
        }
    }
}

pub fn dir(store: &Path) -> PathBuf {
    store.join("sessions")
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_ext_e2e::TempDir;

    #[test]
    fn keys_are_plain_and_differ_by_directory() {
        let key = SessionKey::new(Some("/a/2026 x:1.jsonl"), "id");
        assert!(key.name().starts_with("2026_x_1-"), "{}", key.name());
        assert_ne!(key, SessionKey::new(Some("/b/2026 x:1.jsonl"), "id"));
        let ephemeral = SessionKey::new(None, "0/1");
        assert_eq!(ephemeral.name(), "ephemeral-0_1");
        assert_eq!(SessionKey::new(Some(""), "0/1"), ephemeral);
    }

    #[test]
    fn a_fork_inherits_all_but_the_last_restore() {
        let temp = TempDir::new().unwrap();
        let sessions = Sessions::open(temp.path(), Path::new("/w"), "k").unwrap();
        let (parent, fork) = (
            SessionKey::new(Some("/s/a.jsonl"), ""),
            SessionKey::new(Some("/s/b.jsonl"), ""),
        );
        let ids = [ObjectId::of(b"1"), ObjectId::of(b"2")];
        sessions.add(&parent, &ids).unwrap();
        let undo = LastRestore {
            undo: ids[0],
            target: None,
            at: 1,
        };
        let newest = Newest::new(ids[1], 1);
        sessions
            .update(&parent, |list| {
                list.last_restore = Some(undo);
                list.newest = Some(newest.clone());
            })
            .unwrap();
        sessions.add(&fork, &[ObjectId::of(b"3")]).unwrap();
        sessions.inherit(&fork, &parent).unwrap();
        let list = sessions.read(&fork).unwrap().unwrap();
        assert_eq!((list.snapshots.len(), list.last_restore), (3, None));
        assert_eq!(list.newest, Some(newest));
        assert_eq!(list.session_file.as_deref(), Some("/s/b.jsonl"));
    }

    #[test]
    fn a_damaged_list_starts_again() {
        let temp = TempDir::new().unwrap();
        let sessions = Sessions::open(temp.path(), Path::new("/w"), "k").unwrap();
        let key = SessionKey::new(None, "x");
        std::fs::write(sessions.path(&key), "{").unwrap();
        sessions.add(&key, &[ObjectId::of(b"1")]).unwrap();
        assert_eq!(sessions.read(&key).unwrap().unwrap().snapshots.len(), 1);
    }
}
