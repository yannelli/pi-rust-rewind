//! Restores, and what is left of one that a crash cut off.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::apply::{Apply, Foreign, Goal};
use super::dir::Dir;
use super::id::ObjectId;
use super::journal::Journal;
use super::path::RelPath;
use super::plan::{Change, Content, Counts, Left, Plan, Target};
use super::sessions::{LastRestore, SessionKey};
use super::store::{ObjectError, Store};
use super::{Engine, LastScan, pool};

/// What a restore did, or would do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub counts: Counts,
    /// Paths that differ from the snapshot and stay as they are.
    pub left: Vec<(RelPath, Left)>,
    /// Identifies the plan. A restore can insist on the plan that the user saw.
    pub plan: Option<ObjectId>,
}

impl Report {
    fn of(plan: &Plan) -> Report {
        Report {
            counts: plan.counts(),
            left: plan.left.clone(),
            plan: Some(plan.digest()),
        }
    }
}

#[derive(Debug)]
pub enum RestoreError {
    /// No file changed.
    Refused(String),
    /// A step failed and the files are as before, except those that someone else changed.
    RolledBack { cause: String, kept: Vec<RelPath> },
    /// The way back failed too. The journal stays, so the restore can be finished or undone.
    Unfinished { cause: String, rollback: String },
    /// Finishing or undoing the restore of a journal failed. The journal stays.
    StillUnfinished(String),
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RestoreError::Refused(cause) => write!(f, "{cause}. No file was changed."),
            RestoreError::RolledBack { cause, kept } => {
                write!(f, "{cause}. The files are back as they were before.")?;
                match kept.first() {
                    Some(first) => write!(
                        f,
                        " {} changed meanwhile and stayed as it is, for example {first}.",
                        files(kept.len())
                    ),
                    None => Ok(()),
                }
            }
            RestoreError::Unfinished { cause, rollback } => write!(
                f,
                "{cause}. Going back failed as well: {rollback}. Run /rewind to finish or undo the restore."
            ),
            RestoreError::StillUnfinished(cause) => {
                write!(f, "The restore is still not finished: {cause}.")
            }
        }
    }
}

fn files(count: usize) -> String {
    match count {
        1 => "1 file".to_owned(),
        count => format!("{count} files"),
    }
}

fn refused(cause: impl fmt::Display) -> RestoreError {
    RestoreError::Refused(cause.to_string())
}

impl Engine {
    /// What a restore of `target` would do to the files as they are now.
    pub fn preview(&self, target: &Target) -> Result<Report, RestoreError> {
        let mut last = self.last();
        let _workspace = self.journal.share();
        let _store = self.store.share();
        let plan = self.plan(&mut last, target)?;
        Ok(Report::of(&plan))
    }

    fn plan(&self, last: &mut LastScan, target: &Target) -> Result<Plan, RestoreError> {
        let root = self.scan(last).map_err(refused)?;
        let plan = Plan::new(&self.store, &last.tree, &root, target);
        plan.map_err(|err| refused(format!("The checkpoint cannot be read: {err}")))
    }

    /// Changes the files to those of `target`. The files as they were stay available as the
    /// last restore of the session. With `expected`, from [`Report::plan`] of a preview, it
    /// refuses when the files changed since.
    pub fn restore(
        &self,
        session: &SessionKey,
        target: &Target,
        expected: Option<ObjectId>,
    ) -> Result<Report, RestoreError> {
        let mut last = self.last();
        let _workspace = self.own_workspace()?;
        let _store = self.store.share();
        if !matches!(self.journal.read(), Ok(None)) {
            return Err(refused(
                "An earlier restore did not finish. Run /rewind to finish or undo it",
            ));
        }
        let plan = self.plan(&mut last, target)?;
        let Some(undo) = last.root() else {
            return Err(refused("The workspace cannot be read"));
        };
        let report = Report::of(&plan);
        if expected.is_some() && expected != report.plan {
            return Err(refused("The files changed after the question. Try again"));
        }
        if plan.is_empty() {
            return Ok(report);
        }
        self.check_objects(&last, &plan)?;
        self.sync_objects(&last, &plan).map_err(refused)?;
        let list = self.sessions.read(session).ok().flatten();
        let journal = Journal {
            token: undo.to_string()[..8].to_owned() + &now_millis().to_string(),
            undo,
            target: target.snapshot,
            plan,
            previous: list.and_then(|list| list.last_restore),
        };
        // The way back is on the disk before the first change.
        self.set_last_restore(session, &journal, Goal::Target)
            .map_err(refused)?;
        let result = self.journal.write(&journal).map_err(refused);
        let result = result.and_then(|()| self.run_or_roll_back(&journal));
        if let Err(err) = result {
            // The scan can have missed a change that keeps the stat data. Do not trust it again.
            last.tree = Arc::default();
            last.is_saved = false;
            if !matches!(err, RestoreError::Unfinished { .. }) {
                let _ = self.set_last_restore(session, &journal, Goal::Undo);
            }
            return Err(err);
        }
        let _ = self.journal.remove();
        Ok(report)
    }

    /// Names what `/rewind` can undo when the restore of `journal` has come to `goal`.
    fn set_last_restore(
        &self,
        session: &SessionKey,
        journal: &Journal,
        goal: Goal,
    ) -> io::Result<()> {
        self.sessions.update(session, |list| {
            list.snapshots.extend([journal.undo, journal.target]);
            let is_this = |last: &LastRestore| last.undo == journal.undo;
            if goal == Goal::Target {
                list.last_restore = Some(LastRestore {
                    undo: journal.undo,
                    at: now_millis(),
                });
            } else if list.last_restore.as_ref().is_some_and(is_this) {
                list.last_restore.clone_from(&journal.previous);
            }
        })
    }

    fn own_workspace(&self) -> Result<super::journal::WorkspaceLock, RestoreError> {
        let lock = self.journal.own().map_err(refused)?;
        lock.ok_or_else(|| {
            refused("Another pi process is working with the files of this directory")
        })
    }

    fn run_or_roll_back(&self, journal: &Journal) -> Result<(), RestoreError> {
        let apply = self.apply(journal).map_err(refused)?;
        let Err(failure) = apply.run(Goal::Target, Foreign::Stop) else {
            return Ok(());
        };
        let cause = failure.to_string();
        let was_changing = self.journal.is_changing();
        match apply.run(Goal::Undo, Foreign::Keep) {
            Ok(kept) => {
                let _ = self.journal.remove();
                Err(match was_changing {
                    true => RestoreError::RolledBack { cause, kept },
                    false => RestoreError::Refused(cause),
                })
            }
            Err(rollback) => Err(RestoreError::Unfinished {
                cause,
                rollback: rollback.to_string(),
            }),
        }
    }

    fn apply<'a>(&'a self, journal: &'a Journal) -> io::Result<Apply<'a>> {
        Ok(Apply {
            root: Dir::open(&self.workspace)?,
            store: &self.store,
            files: &self.journal,
            journal,
            #[cfg(test)]
            hook: self.hook.as_ref(),
        })
    }

    /// The journal of a restore that a dead process left behind.
    pub fn unfinished(&self) -> io::Result<Option<Journal>> {
        if self.journal.is_restoring() {
            return Ok(None);
        }
        self.journal.read()
    }

    /// Finishes or undoes the restore of [`Engine::unfinished`]. Returns the paths that stay as
    /// they are because they changed since.
    pub fn recover(&self, session: &SessionKey, goal: Goal) -> Result<Vec<RelPath>, RestoreError> {
        let _last = self.last();
        let _workspace = self.own_workspace()?;
        let _store = self.store.share();
        let Some(journal) = self.journal.read().map_err(refused)? else {
            return Err(refused("The restore is already finished or undone"));
        };
        let apply = self.apply(&journal).map_err(refused)?;
        let kept = apply
            .run(goal, Foreign::Keep)
            .map_err(|failure| RestoreError::StillUnfinished(failure.to_string()))?;
        let _ = self.set_last_restore(session, &journal, goal);
        let _ = self.journal.remove();
        Ok(kept)
    }

    /// Forgets the restore of [`Engine::unfinished`] and keeps the files as they are. This works
    /// also for a journal that cannot be read.
    pub fn abandon(&self, session: &SessionKey) -> Result<(), RestoreError> {
        let _last = self.last();
        let _workspace = self.own_workspace()?;
        match self.journal.read() {
            Ok(Some(journal)) => {
                let _ = self.set_last_restore(session, &journal, Goal::Target);
            }
            Err(err) if err.kind() != io::ErrorKind::InvalidData => return Err(refused(err)),
            Ok(None) | Err(_) => {}
        }
        self.journal.remove().map_err(refused)
    }

    /// Checks every object before the first change: the new content, and the old content that a
    /// rollback needs. A damaged copy of something that is still there is made again.
    fn check_objects(&self, last: &LastScan, plan: &Plan) -> Result<(), RestoreError> {
        for dir in plan.parents() {
            if let Some(dir) = last.tree.dirs.get(&dir)
                && self.store.verify(&dir.node).is_err()
            {
                self.store.discard_damaged(&dir.node);
                self.store.put(&dir.encode()).map_err(refused)?;
            }
        }
        let checked = pool::map(&plan.changes, |change| {
            if let Some(id) = change.to.id() {
                self.store.verify(&id)?;
            }
            match change.from.id().map(|id| (id, self.store.verify(&id))) {
                Some((id, Err(ObjectError::Missing(_) | ObjectError::Damaged(_)))) => {
                    self.copy_again(change, id)
                }
                Some((_, result)) => result,
                None => Ok(()),
            }
        });
        for (change, result) in plan.changes.iter().zip(checked) {
            if let Err(err) = result {
                return Err(refused(format!("{}: {err}", change.path)));
            }
        }
        Ok(())
    }

    fn copy_again(&self, change: &Change, id: ObjectId) -> Result<(), ObjectError> {
        self.store.discard_damaged(&id);
        let again = || -> io::Result<ObjectId> {
            let (parent, name) = change.path.split().ok_or(io::ErrorKind::NotFound)?;
            let dir = Dir::open(&self.workspace)?.open_below(&parent)?;
            if let Content::Link { .. } = change.from {
                return self.store.put(&dir.read_link(name)?);
            }
            let mut file = dir.open_file(name)?;
            let size = Dir::meta_of_file(&file)?.stat.size;
            let copied = self.store.put_file(&mut file, size, &mut Vec::new());
            copied.map_err(|err| io::Error::other(err.to_string()))
        };
        match again() {
            Ok(copy) if copy == id => self.store.verify(&id),
            _ => Err(ObjectError::Missing(id)),
        }
    }

    /// Puts the old and the new content on the disk before the files change. After a power
    /// failure, each of them can then be restored again.
    fn sync_objects(&self, last: &LastScan, plan: &Plan) -> io::Result<()> {
        let nodes = plan.parents().into_iter();
        let nodes = nodes.filter_map(|dir| Some(last.tree.dirs.get(&dir)?.node));
        let contents = plan.changes.iter().flat_map(|c| [c.from.id(), c.to.id()]);
        let ids: BTreeSet<ObjectId> = nodes.chain(contents.flatten()).collect();
        let ids: Vec<ObjectId> = ids.into_iter().collect();
        sync_all(&self.store, &ids)
    }
}

fn sync_all(store: &Store, ids: &[ObjectId]) -> io::Result<()> {
    pool::map(ids, |id| store.sync(id)).into_iter().collect()
}

pub fn now_millis() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as u64)
}
