//! Restores.

use std::collections::BTreeSet;
use std::fmt;
use std::io;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::apply::{Apply, Foreign, Goal};
use super::dir::Dir;
use super::id::ObjectId;
use super::journal::Journal;
use super::newest::after_restore;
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

pub(super) fn refused(cause: impl fmt::Display) -> RestoreError {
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
        let known = self.sessions.read(session).ok().flatten();
        let known = known.unwrap_or_default();
        let at = now_millis();
        let journal = Journal {
            token: undo.to_string()[..8].to_owned() + &at.to_string(),
            at,
            undo,
            target: target.snapshot,
            has_left: !plan.left.is_empty(),
            plan,
            last: self.journal.last().map_err(refused)?,
            session: Some(session.clone()),
            previous: known.last_restore,
            newest: known.newest.and_then(|newest| self.settle(newest, &undo)),
        };
        let result = self.begin(session, &journal);
        let result = result.and_then(|()| self.run_or_roll_back(&mut last, session, &journal));
        if let Err(err) = result {
            // The scan can have missed a change that keeps the stat data. Do not trust it again.
            last.tree = Arc::default();
            last.is_saved = false;
            return Err(err);
        }
        Ok(report)
    }

    /// Puts the way back and the newest files on the disk before the first change. The journal
    /// comes first: it can repair the list, and nothing could repair a list without it.
    fn begin(&self, session: &SessionKey, journal: &Journal) -> Result<(), RestoreError> {
        let written = self.step().and_then(|()| self.journal.write(journal));
        written.map_err(refused)?;
        let listed = self.step().and_then(|()| {
            self.sessions.update(session, |list| {
                list.snapshots.extend([journal.undo, journal.target]);
                list.last_restore = Some(LastRestore {
                    undo: journal.undo,
                    target: Some(journal.target),
                    at: journal.at,
                });
                let (known, last) = (journal.newest.clone(), journal.last.as_deref());
                list.newest = after_restore(known, Some(journal.undo), last, journal.at);
            })
        });
        listed.map_err(|err| match self.drop_journal() {
            Ok(()) => refused(err),
            Err(rollback) => RestoreError::Unfinished {
                cause: err.to_string(),
                rollback: rollback.to_string(),
            },
        })
    }

    pub(super) fn own_workspace(&self) -> Result<super::journal::WorkspaceLock, RestoreError> {
        let lock = self.journal.own().map_err(refused)?;
        lock.ok_or_else(|| {
            refused("Another pi process is working with the files of this directory")
        })
    }

    fn run_or_roll_back(
        &self,
        last: &mut LastScan,
        session: &SessionKey,
        journal: &Journal,
    ) -> Result<(), RestoreError> {
        let apply = self.apply(journal);
        let run = |goal: Goal, foreign: Foreign| match &apply {
            Ok(apply) => apply.run(goal, foreign).map_err(|err| err.to_string()),
            Err(err) => Err(err.to_string()),
        };
        let Err(cause) = run(Goal::Target, Foreign::Stop) else {
            // The files are restored. A journal that stays only makes /rewind ask about it.
            let noted = self.note_end(last, &[session], journal);
            let _ = noted.and_then(|()| self.drop_journal());
            return Ok(());
        };
        let was_changing = self.journal.is_changing();
        let kept = match apply {
            Ok(_) => run(Goal::Undo, Foreign::Keep),
            Err(_) => Ok(Vec::new()),
        };
        // The list first: without the journal nothing could correct it after a crash.
        let is_back = kept.and_then(|kept| {
            let taken_back = self.take_back(session, journal);
            let result = taken_back.and_then(|()| self.drop_journal());
            result.map(|()| kept).map_err(|err| err.to_string())
        });
        Err(match is_back {
            Ok(kept) if was_changing => RestoreError::RolledBack { cause, kept },
            Ok(_) => RestoreError::Refused(cause),
            Err(rollback) => RestoreError::Unfinished { cause, rollback },
        })
    }

    /// Called before each change of the store that a restore needs. Tests stop it here.
    pub(super) fn step(&self) -> io::Result<()> {
        #[cfg(test)]
        if let Some(hook) = &self.hook {
            return hook();
        }
        Ok(())
    }

    pub(super) fn apply<'a>(&'a self, journal: &'a Journal) -> io::Result<Apply<'a>> {
        Ok(Apply {
            root: Dir::open(&self.workspace)?,
            store: &self.store,
            files: &self.journal,
            journal,
            #[cfg(test)]
            hook: self.hook.as_ref(),
        })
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
