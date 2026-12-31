//! Removes repositories that no session needs any more. A repository does not say where its
//! session file is, and pi can keep sessions in any directory, so a session that nobody finds
//! can still exist. That is why this waits much longer than the cleanup of the store, looks at
//! the repository too, and removes nothing after a look that was not complete.

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{key_of, read_parent, repositories_dir};
use crate::engine::cleanup::{Cleanup, DAY, age_of};

/// How long a session must be missing, and its repository unchanged.
const GRACE: u64 = 90 * DAY;
/// pi keeps sessions in `<dir>/<directory of the project>/<file>`.
const DEPTH: usize = 3;

/// `session_dirs` are the places to look for session files besides those of the lists. An error
/// there, or in any of these places, counts as if every repository had a session.
pub fn clean_repositories(
    cleanup: &Cleanup<'_>,
    agent_dir: &Path,
    session_dirs: io::Result<Vec<PathBuf>>,
) -> io::Result<usize> {
    let dir = repositories_dir(agent_dir);
    let repositories = repositories(&dir)?;
    if repositories.is_empty() {
        return Ok(0);
    }
    let used = session_dirs.and_then(|dirs| used_keys(cleanup, dirs));
    let mut unused = Vec::new();
    cleanup.update_state(|state| match &used {
        Ok(used) => {
            state
                .missing_repositories
                .retain(|key, _| repositories.contains(key) && !used.contains(key));
            let missing = repositories.iter().filter(|key| !used.contains(*key));
            unused = missing
                .filter(|key| state.missing_for(key, cleanup.now) > GRACE)
                .collect();
        }
        Err(_) => state.missing_repositories.clear(),
    })?;
    used?;
    let mut removed = 0;
    for key in unused {
        let repository = dir.join(key).join(".git");
        if is_unchanged(&repository, cleanup.now).unwrap_or(false) {
            fs::remove_dir_all(&repository)?;
            // Other files in the directory are not from this extension, so they stay.
            let _ = fs::remove_dir(dir.join(key));
            removed += 1;
        }
    }
    Ok(removed)
}

fn repositories(dir: &Path) -> io::Result<BTreeSet<String>> {
    let entries = match fs::read_dir(dir) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(BTreeSet::new()),
        entries => entries?,
    };
    let mut keys = BTreeSet::new();
    for entry in entries {
        let entry = entry?;
        let repository = entry.path().join(".git").symlink_metadata();
        if repository.is_ok_and(|meta| meta.is_dir()) {
            keys.extend(entry.file_name().into_string());
        }
    }
    Ok(keys)
}

/// Whether nothing in the repository was modified for [`GRACE`].
fn is_unchanged(path: &Path, now: u64) -> io::Result<bool> {
    let meta = path.symlink_metadata()?;
    if age_of(&meta, now)? <= GRACE {
        return Ok(false);
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            if !is_unchanged(&entry?.path(), now)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// The names of the repositories that a session can need.
fn used_keys(cleanup: &Cleanup<'_>, dirs: Vec<PathBuf>) -> io::Result<HashSet<String>> {
    let mut used = HashSet::new();
    let mut dirs: BTreeSet<PathBuf> = dirs.into_iter().collect();
    for file in cleanup.session_files()? {
        if file.try_exists()? {
            add_session(&file, &mut used)?;
        }
        dirs.extend(file.parent().map(Path::to_path_buf));
    }
    for dir in dirs {
        add_sessions(&dir, DEPTH, &mut used)?;
    }
    Ok(used)
}

fn add_sessions(dir: &Path, depth: usize, used: &mut HashSet<String>) -> io::Result<()> {
    if depth == 0 {
        let text = format!("{} is too deep to look for sessions", dir.display());
        return Err(io::Error::other(text));
    }
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        // Follows links: a directory of sessions can be a link to another drive.
        if fs::metadata(&path)?.is_dir() {
            add_sessions(&path, depth - 1, used)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "jsonl")
        {
            add_session(&path, used)?;
        }
    }
    Ok(())
}

/// A fork can need the commits of its parent.
fn add_session(file: &Path, used: &mut HashSet<String>) -> io::Result<()> {
    used.extend(read_parent(file)?.map(|parent| key_of(&parent)));
    used.insert(key_of(file));
    Ok(())
}
