//! Which directories can have snapshots.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use super::id::ObjectId;

/// Why a directory gets no snapshots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unsupported {
    /// The home directory, or a directory that holds it.
    Home,
    /// The top of a file system or a drive.
    Root,
    /// pi's agent directory, or a directory that holds only parts of it.
    AgentDir,
    Unreadable(String),
}

impl fmt::Display for Unsupported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unsupported::Home => f.write_str("this directory is or contains your home directory"),
            Unsupported::Root => f.write_str("this directory is the root of a file system"),
            Unsupported::AgentDir => f.write_str("this directory belongs to pi's own files"),
            Unsupported::Unreadable(err) => write!(f, "this directory cannot be read: {err}"),
        }
    }
}

/// The canonical path of the workspace `cwd`, when it can have snapshots.
pub fn locate(cwd: &Path, home: &Path, agent_dir: &Path) -> Result<PathBuf, Unsupported> {
    let canonical = |path: &Path| path.canonicalize();
    let workspace = canonical(cwd).map_err(|err| Unsupported::Unreadable(err.to_string()))?;
    let holds = |path: &Path| canonical(path).is_ok_and(|path| path.starts_with(&workspace));
    if workspace.parent().is_none() {
        return Err(Unsupported::Root);
    }
    if !home.as_os_str().is_empty() && holds(home) {
        return Err(Unsupported::Home);
    }
    // Session files change all the time. A restore of the running one would lose messages.
    let own = [agent_dir.to_path_buf(), agent_dir.join("sessions")];
    let is_own = own.iter().any(|dir| same_path(dir, &workspace))
        || workspace.starts_with(canonical_or_same(&agent_dir.join("sessions")))
        || workspace.starts_with(canonical_or_same(&agent_dir.join("ext/rewind")));
    if is_own {
        return Err(Unsupported::AgentDir);
    }
    Ok(workspace)
}

fn same_path(path: &Path, canonical: &Path) -> bool {
    path.canonicalize().is_ok_and(|path| path == canonical)
}

/// The canonical path, or the path itself when nothing is there yet.
pub fn canonical_or_same(path: &Path) -> PathBuf {
    let canonical: io::Result<PathBuf> = path.canonicalize();
    canonical.unwrap_or_else(|_| path.to_path_buf())
}

/// Names the files of a workspace in the store.
pub fn key(workspace: &Path) -> String {
    let id = ObjectId::of(workspace.as_os_str().as_encoded_bytes());
    id.to_string()[..32].to_owned()
}
