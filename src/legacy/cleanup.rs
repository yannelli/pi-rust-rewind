//! Removes repositories whose session is gone, by the rule for the lists of the store: a week
//! after nobody could find the session file.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{key_of, parent_session, repositories_dir};
use crate::engine::cleanup::Cleanup;

/// pi keeps sessions in `<dir>/<directory of the project>/<file>`.
const DEPTH: usize = 3;

/// `session_dirs` are the places to look for session files besides those of the lists.
pub fn clean_repositories(
    cleanup: &Cleanup<'_>,
    agent_dir: &Path,
    session_dirs: &[PathBuf],
) -> io::Result<usize> {
    let repositories = repositories(&repositories_dir(agent_dir))?;
    if repositories.is_empty() {
        return Ok(0);
    }
    let mut dirs: BTreeSet<PathBuf> = cleanup.session_dirs()?;
    dirs.extend(session_dirs.iter().cloned());
    let mut used = HashSet::new();
    for dir in dirs {
        add_sessions(&dir, DEPTH, &mut used)?;
    }
    let mut abandoned = Vec::new();
    cleanup.update_state(|state| {
        state
            .missing_repositories
            .retain(|key, _| repositories.contains(key) && !used.contains(key));
        let unused = repositories.iter().filter(|key| !used.contains(*key));
        abandoned = unused
            .filter(|key| state.is_abandoned(key, cleanup.now))
            .collect();
    })?;
    for key in &abandoned {
        let dir = repositories_dir(agent_dir).join(key);
        fs::remove_dir_all(dir.join(".git"))?;
        // Other files in the directory are not from this extension, so they stay.
        let _ = fs::remove_dir(&dir);
    }
    Ok(abandoned.len())
}

fn repositories(dir: &Path) -> io::Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    for entry in read_dir(dir)? {
        if entry.path().join(".git").is_dir() {
            keys.extend(entry.file_name().into_string());
        }
    }
    Ok(keys)
}

/// Adds the keys of the sessions in `dir` and of their parents, whose commits a fork can need.
fn add_sessions(dir: &Path, depth: usize, used: &mut HashSet<String>) -> io::Result<()> {
    for entry in read_dir(dir)? {
        let path = entry.path();
        if entry.file_type()?.is_dir() {
            if depth > 1 {
                add_sessions(&path, depth - 1, used)?;
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            used.extend(parent_session(&path).map(|parent| key_of(&parent)));
            used.insert(key_of(&path));
        }
    }
    Ok(())
}

fn read_dir(dir: &Path) -> io::Result<Vec<fs::DirEntry>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}
