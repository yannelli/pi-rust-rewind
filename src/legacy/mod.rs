//! Checkpoints of the releases before 0.7.0: session entries that name commits in one bare git
//! repository for each session. This module reads them and never writes to a repository.

mod cleanup;
mod git;
mod import;
#[cfg(test)]
mod tests;

pub use cleanup::clean_repositories;

use std::fmt;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::engine::Engine;
use crate::engine::plan::Target;
use crate::engine::sessions::{file_stem, plain};

pub const ENTRY_TYPE: &str = "pi-checkpoint";
/// Longer first lines are not a session header.
const MAX_HEADER: u64 = 64 * 1024;
/// How many parents of a forked session to look at.
const MAX_PARENTS: usize = 32;

/// The data of a `pi-checkpoint` entry.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OldCheckpoint {
    v: u64,
    kind: String,
    pub user_entry_id: String,
    pub before_commit: Option<String>,
    pub after_commit: Option<String>,
    #[serde(default)]
    pub file_count: Option<usize>,
    #[serde(default)]
    pub file_changes: Option<Vec<OldChange>>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OldChange {
    pub path: String,
}

impl OldCheckpoint {
    /// `None` for entries of another kind.
    pub fn parse(data: &serde_json::Value) -> Option<OldCheckpoint> {
        let checkpoint = OldCheckpoint::deserialize(data).ok()?;
        (checkpoint.v == 2 && checkpoint.kind == "checkpoint").then_some(checkpoint)
    }
}

/// Why the files of an old checkpoint are not available.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    NoGit,
    NoRepository,
    /// The repositories of the session and of its parents exist without this commit.
    NoCommit,
    TimedOut,
    Failed(String),
}

impl fmt::Display for Unavailable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Unavailable::NoGit => f.write_str("git is not installed"),
            Unavailable::NoRepository => f.write_str("the repository of this session is gone"),
            Unavailable::NoCommit => f.write_str("the repository does not have this checkpoint"),
            Unavailable::TimedOut => f.write_str("git took too long"),
            Unavailable::Failed(cause) => f.write_str(cause),
        }
    }
}

/// Where the repositories of a session can be.
#[derive(Clone, Debug)]
pub struct OldRepositories {
    dir: PathBuf,
    session_file: Option<PathBuf>,
    session_id: String,
    parent: Option<PathBuf>,
    timeout: Duration,
}

impl OldRepositories {
    pub fn new(
        agent_dir: &Path,
        session_file: Option<&str>,
        session_id: &str,
        timeout: Duration,
    ) -> OldRepositories {
        OldRepositories {
            dir: repositories_dir(agent_dir),
            session_file: session_file.map(PathBuf::from),
            session_id: session_id.to_owned(),
            parent: None,
            timeout,
        }
    }

    /// The parent of a new fork, whose file can still be missing.
    pub fn with_parent(self, parent: Option<PathBuf>) -> OldRepositories {
        OldRepositories { parent, ..self }
    }

    /// The repository of the session, then those of the sessions it was forked from.
    fn candidates(&self) -> Vec<PathBuf> {
        let Some(file) = &self.session_file else {
            let key = plain(&format!("ephemeral-{}", self.session_id));
            return vec![self.dir.join(key).join(".git")];
        };
        let mut files = vec![file.clone()];
        while files.len() <= MAX_PARENTS {
            let known = self.parent.clone().filter(|_| files.len() == 1);
            match known.or_else(|| parent_session(files.last()?)) {
                Some(parent) if !files.contains(&parent) => files.push(parent),
                _ => break,
            }
        }
        let repository = |file: &PathBuf| self.dir.join(key_of(file)).join(".git");
        files.iter().map(repository).collect()
    }

    /// Reads the files of a commit into the store.
    pub fn read(&self, engine: &Engine, commit: &str) -> Result<Target, Unavailable> {
        let is_hash =
            matches!(commit.len(), 40 | 64) && commit.bytes().all(|byte| byte.is_ascii_hexdigit());
        if !is_hash {
            return Err(Unavailable::NoCommit);
        }
        let deadline = Instant::now() + self.timeout;
        let mut missing = Unavailable::NoRepository;
        for repository in self.candidates().into_iter().filter(|path| path.is_dir()) {
            let git = git::Git {
                repository,
                deadline,
            };
            if git.has_commit(commit)? {
                return import::import(engine, &git, commit);
            }
            missing = Unavailable::NoCommit;
        }
        Err(missing)
    }
}

pub fn repositories_dir(agent_dir: &Path) -> PathBuf {
    agent_dir.join("ext/rewind/sessions")
}

/// The name of the repository of a session file.
fn key_of(session_file: &Path) -> String {
    file_stem(&session_file.to_string_lossy())
}

/// The session that `file` was forked from; `None` also when the file cannot be read.
fn parent_session(file: &Path) -> Option<PathBuf> {
    read_parent(file).ok().flatten()
}

/// The session that `file` was forked from, by the first line of the file.
fn read_parent(file: &Path) -> io::Result<Option<PathBuf>> {
    let file = std::fs::File::open(file)?;
    let mut line = String::new();
    BufReader::new(file.take(MAX_HEADER)).read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(None);
    }
    let header: serde_json::Value = serde_json::from_str(&line)?;
    let parent = header.get("parentSession").and_then(|path| path.as_str());
    Ok(parent.map(PathBuf::from))
}
