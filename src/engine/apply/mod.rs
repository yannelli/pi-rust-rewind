//! Brings the files of a plan to one of its two states. A first restore, its rollback, and the
//! recovery after a crash are the same work: look at each path, prepare the new files next to
//! their place, then change the names.

mod commit;
mod look;
mod stage;

use std::fmt;
use std::io;

use super::dir::Dir;
use super::journal::{Journal, JournalFiles};
use super::path::RelPath;
use super::plan::{Change, Content};
use super::stat::Stat;
use super::store::{ObjectError, Store};

/// How the names of temporary files in the workspace start. No snapshot covers them.
pub const TEMP_PREFIX: &[u8] = b".pi-rewind-";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Goal {
    /// The files that the restore was asked for.
    Target,
    /// The files before the restore.
    Undo,
}

/// What to do with a path that has neither the content before nor the content after the restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Foreign {
    /// Fail before anything else changes.
    Stop,
    /// Leave it as it is and go on.
    Keep,
}

pub struct Apply<'a> {
    pub root: Dir,
    pub store: &'a Store,
    pub files: &'a JournalFiles,
    pub journal: &'a Journal,
    #[cfg(test)]
    pub hook: Option<&'a super::Hook>,
}

/// The step that failed.
#[derive(Debug)]
pub struct Failure {
    pub path: Option<RelPath>,
    pub cause: String,
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{path}: {}", self.cause),
            None => f.write_str(&self.cause),
        }
    }
}

impl From<io::Error> for Failure {
    fn from(err: io::Error) -> Failure {
        Failure {
            path: None,
            cause: err.to_string(),
        }
    }
}

trait At<T> {
    fn at(self, path: &RelPath) -> Result<T, Failure>;
}

impl<T> At<T> for io::Result<T> {
    fn at(self, path: &RelPath) -> Result<T, Failure> {
        self.map_err(|err| failure(path, &err))
    }
}

impl<T> At<T> for Result<T, ObjectError> {
    fn at(self, path: &RelPath) -> Result<T, Failure> {
        self.map_err(|err| failure(path, &err))
    }
}

fn failure(path: &RelPath, cause: &dyn fmt::Display) -> Failure {
    Failure {
        path: Some(path.clone()),
        cause: cause.to_string(),
    }
}

/// A path that is not at the goal yet.
struct Move<'a> {
    /// Its place in the plan, which names its temporary file.
    index: usize,
    change: &'a Change,
    end: &'a Content,
    /// The stat data of the file that is there now.
    seen: Option<Stat>,
}

impl Change {
    fn ends(&self, goal: Goal) -> (&Content, &Content) {
        match goal {
            Goal::Target => (&self.from, &self.to),
            Goal::Undo => (&self.to, &self.from),
        }
    }
}

/// How far a restore that a crash cut off has come.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    /// The restore changed files, and some path is not as it was before.
    pub has_begun: bool,
    /// Every path has its new content.
    pub is_complete: bool,
    /// Some path of the plan has neither its old nor its new content.
    pub is_foreign: bool,
}

impl Apply<'_> {
    pub fn progress(&self) -> Result<Progress, Failure> {
        let plan = &self.journal.plan;
        let mut look = self.looks(plan);
        let has_changed = self.files.has_changed();
        let mut progress = Progress {
            is_complete: true,
            ..Progress::default()
        };
        for change in &plan.changes {
            let content = look.at(&change.path).at(&change.path)?.content;
            let is = |known: &Content| content.is_some_and(|content| content.agrees_with(known));
            let (is_old, is_new) = (is(&change.from), is(&change.to));
            progress.has_begun |= has_changed && !is_old;
            progress.is_complete &= is_new;
            progress.is_foreign |= !is_old && !is_new;
        }
        Ok(progress)
    }

    /// Brings every path of the plan to the goal. Returns the paths that stay as they are
    /// because someone else changed them.
    pub fn run(&self, goal: Goal, foreign: Foreign) -> Result<Vec<RelPath>, Failure> {
        let mut kept = self.clear_temps()?;
        self.step()?;
        self.files.set_changing(false)?;
        let plan = &self.journal.plan;
        let mut look = self.looks(plan);
        let mut moves = Vec::new();
        for (index, change) in plan.changes.iter().enumerate() {
            let (start, end) = change.ends(goal);
            let current = look.at(&change.path).at(&change.path)?;
            if current
                .content
                .is_some_and(|content| content.agrees_with(end))
            {
                continue;
            }
            if current
                .content
                .is_some_and(|content| content.agrees_with(start))
            {
                moves.push(Move {
                    index,
                    change,
                    end,
                    seen: current.stat,
                });
            } else if foreign == Foreign::Keep {
                kept.push(change.path.clone());
            } else {
                return Err(super::dir::changed()).at(&change.path);
            }
        }
        if let Err(failure) = self.stage(&moves) {
            self.clear_temps()?;
            return Err(failure);
        }
        self.step()?;
        self.files.set_changing(true)?;
        kept.extend(self.commit(&moves, goal, foreign)?);
        Ok(kept)
    }

    fn temp_name(&self, index: usize) -> Vec<u8> {
        let suffix = format!("{}-{index}", self.journal.token);
        [TEMP_PREFIX, suffix.as_bytes()].concat()
    }

    /// Called between the last look at a file and its exchange. Tests change the file here. The
    /// file access without an atomic exchange cannot notice that.
    fn last_moment(&self) -> io::Result<()> {
        #[cfg(all(test, unix, not(feature = "portable-dir")))]
        self.step()?;
        Ok(())
    }

    /// Called before each change of the file system. Tests stop the restore here.
    fn step(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(hook) = self.hook {
            return hook();
        }
        Ok(())
    }
}
