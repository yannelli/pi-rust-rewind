//! The journal of a restore. It is on the disk before the first change and goes away after the
//! last one, so a restore that a crash cut off can be finished or undone.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::files::{self, Durability};
use super::id::ObjectId;
use super::plan::Plan;
use super::sessions::{LastRestore, Newest, SessionKey};

/// How long a restore waits for the snapshots of other pi processes in the workspace.
const LOCK_WAIT: Duration = Duration::from_secs(10);
const LOCK_RETRY: Duration = Duration::from_millis(20);
/// How often a lock must be taken in a row to count as held.
const LOCK_CHECKS: usize = 15;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Journal {
    /// Names this restore and its temporary files.
    pub token: String,
    /// When it began, in Unix milliseconds.
    pub at: u64,
    /// The files before the restore.
    pub undo: ObjectId,
    pub target: ObjectId,
    pub plan: Plan,
    /// Whether paths that differ from the target stay as they are.
    pub has_left: bool,
    /// The token of the restore before this one in the workspace, by any session.
    pub last: Option<String>,
    /// The session that restores.
    pub session: Option<SessionKey>,
    /// What `/rewind` offered to undo before this restore.
    pub previous: Option<LastRestore>,
    /// The newest files of the session before this restore.
    pub newest: Option<Newest>,
}

/// The journal of one workspace, its lock, and the mark that the changes began.
pub struct JournalFiles {
    journal: PathBuf,
    lock: PathBuf,
    mark: PathBuf,
    last: PathBuf,
}

/// The mark while no names change: some already did.
const PAUSED: &[u8] = b"paused";

/// Snapshots of a workspace share this lock and a restore owns it, so no snapshot sees half of
/// a restore, and a journal without an owner is from a dead process.
pub struct WorkspaceLock(#[allow(dead_code)] Option<File>);

#[cfg(test)]
impl WorkspaceLock {
    /// False on a file system without locks.
    pub fn is_held(&self) -> bool {
        self.0.is_some()
    }
}

pub fn dir(store: &Path) -> PathBuf {
    store.join("restores")
}

impl JournalFiles {
    pub fn new(store: &Path, workspace_key: &str) -> io::Result<JournalFiles> {
        let dir = dir(store);
        files::create_private_dir(&dir)?;
        let path = |extension: &str| dir.join(format!("{workspace_key}.{extension}"));
        Ok(JournalFiles {
            journal: path("json"),
            lock: path("lock"),
            mark: path("changing"),
            last: path("last"),
        })
    }

    pub fn share(&self) -> WorkspaceLock {
        let lock = files::open_lock(&self.lock);
        WorkspaceLock(lock.and_then(|file| file.lock_shared().map(|()| file)).ok())
    }

    /// `None` when another process keeps using the workspace. A file system without locks gives
    /// a lock that locks nothing.
    pub fn own(&self) -> io::Result<Option<WorkspaceLock>> {
        let file = files::open_lock(&self.lock)?;
        let deadline = Instant::now() + LOCK_WAIT;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Some(WorkspaceLock(Some(file)))),
                Err(std::fs::TryLockError::Error(_)) => return Ok(Some(WorkspaceLock(None))),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(LOCK_RETRY);
                }
                Err(std::fs::TryLockError::WouldBlock) => return Ok(None),
            }
        }
    }

    /// Whether a restore of this workspace runs in some process. Only a lock that lasts counts:
    /// a process that starts a program has a second copy of its locks for a moment, also of one
    /// that it just gave back.
    pub fn is_restoring(&self) -> bool {
        let is_locked = || {
            let file = files::open_lock(&self.lock);
            let lock = file.map(|file| file.try_lock_shared());
            matches!(lock, Ok(Err(std::fs::TryLockError::WouldBlock)))
        };
        (0..LOCK_CHECKS).all(|check| {
            if check > 0 {
                std::thread::sleep(LOCK_RETRY);
            }
            is_locked()
        })
    }

    /// [`io::ErrorKind::InvalidData`] for a journal that this release cannot read.
    pub fn read(&self) -> io::Result<Option<Journal>> {
        files::read_json(&self.journal)
    }

    pub fn write(&self, journal: &Journal) -> io::Result<()> {
        files::write_json(&self.journal, journal, Durability::Synced)
    }

    pub fn remove(&self) -> io::Result<()> {
        files::remove_if_present(&self.journal)?;
        files::remove_if_present(&self.mark)
    }

    /// While the mark is not set, every temporary file of the restore is a copy from the store.
    /// Otherwise it can be a file of the user that a change moved out of the way.
    pub fn set_changing(&self, changing: bool) -> io::Result<()> {
        match changing {
            true => files::write_atomic(&self.mark, b"changing", Durability::Synced),
            false if self.has_changed() => {
                files::write_atomic(&self.mark, PAUSED, Durability::Synced)
            }
            false => Ok(()),
        }
    }

    pub fn is_changing(&self) -> bool {
        self.has_changed() && !std::fs::read(&self.mark).is_ok_and(|mark| mark == PAUSED)
    }

    /// Whether the restore came as far as its first change of a name.
    pub fn has_changed(&self) -> bool {
        self.mark.try_exists().unwrap_or(true)
    }

    /// The token of the last restore in the workspace, by any session. While a journal exists,
    /// this can still be the one before it.
    pub fn last(&self) -> io::Result<Option<String>> {
        match std::fs::read_to_string(&self.last) {
            Ok(token) => Ok(Some(token)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn set_last(&self, token: Option<&str>) -> io::Result<()> {
        if self.last().is_ok_and(|last| last.as_deref() == token) {
            return Ok(());
        }
        match token {
            Some(token) => files::write_atomic(&self.last, token.as_bytes(), Durability::Synced),
            None => files::remove_if_present(&self.last),
        }
    }
}
