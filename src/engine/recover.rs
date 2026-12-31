//! What is left of a restore that a crash cut off. The user decides about it, often in another
//! session than the one that restored.

use std::collections::HashSet;
use std::fmt::Display;
use std::io;

use super::apply::{Foreign, Goal, Progress};
use super::id::ObjectId;
use super::journal::Journal;
use super::path::RelPath;
use super::restore::{RestoreError, now_millis, refused};
use super::sessions::{LastRestore, Newest, SessionKey};
use super::{Engine, LastScan};

fn unfinished(cause: impl Display) -> RestoreError {
    RestoreError::StillUnfinished(cause.to_string())
}

/// The session that restored, and the one in which the user decides.
fn sessions_of<'a>(journal: &'a Journal, session: &'a SessionKey) -> Vec<&'a SessionKey> {
    let owner = journal.session.as_ref().filter(|owner| *owner != session);
    owner.into_iter().chain([session]).collect()
}

impl Engine {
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
        let mut last = self.last();
        let _workspace = self.own_workspace()?;
        let _store = self.store.share();
        let Some(journal) = self.journal.read().map_err(refused)? else {
            return Err(refused("The restore is already finished or undone"));
        };
        let apply = self.apply(&journal).map_err(refused)?;
        if goal == Goal::Target {
            let now = self.scan(&mut last).map_err(unfinished)?;
            let progress = apply.progress().map_err(unfinished)?;
            let before = match self.is_untouched(&journal, progress, &now) {
                true => journal.undo,
                false => now,
            };
            self.note_restore(session, &journal, Some(&now), Some(before))
                .map_err(unfinished)?;
        }
        let kept = apply.run(goal, Foreign::Keep).map_err(unfinished)?;
        if goal == Goal::Undo {
            self.take_back(session, &journal).map_err(unfinished)?;
        }
        self.drop_journal().map_err(unfinished)?;
        Ok(kept)
    }

    /// Forgets the restore of [`Engine::unfinished`] and keeps the files as they are. This works
    /// also for a journal that cannot be read. Returns the files that the crash caught between
    /// two names, under their new names.
    pub fn abandon(&self, session: &SessionKey) -> Result<Vec<RelPath>, RestoreError> {
        let mut last = self.last();
        let _workspace = self.own_workspace()?;
        let _store = self.store.share();
        let mut kept = Vec::new();
        match self.journal.read() {
            Ok(Some(journal)) => {
                self.keep_files(&mut last, session, &journal)
                    .map_err(unfinished)?;
                let apply = self.apply(&journal).map_err(unfinished)?;
                kept = apply.clear_temps().map_err(unfinished)?;
            }
            Err(err) if err.kind() != io::ErrorKind::InvalidData => return Err(refused(err)),
            Ok(None) | Err(_) => {}
        }
        self.drop_journal().map_err(unfinished)?;
        Ok(kept)
    }

    fn keep_files(
        &self,
        last: &mut LastScan,
        session: &SessionKey,
        journal: &Journal,
    ) -> io::Result<()> {
        // An error counts as if files changed: then the way back stays.
        let progress = self.apply(journal).ok();
        let progress = progress.and_then(|apply| apply.progress().ok());
        if progress.is_some_and(|progress| !progress.has_begun) {
            return self.take_back(session, journal);
        }
        let now = self.scan(last).ok();
        let is_untouched = progress
            .zip(now)
            .is_some_and(|(progress, now)| self.is_untouched(journal, progress, &now));
        let before = is_untouched.then_some(journal.undo);
        self.note_restore(session, journal, now.as_ref(), before)
    }

    /// Whether only the restore changed files since it began. Otherwise a run or the user went
    /// on with the files as the crash left them.
    fn is_untouched(&self, journal: &Journal, progress: Progress, now: &ObjectId) -> bool {
        let planned: HashSet<&RelPath> = journal.plan.changes.iter().map(|c| &c.path).collect();
        let changes = self.compare(&journal.undo, now);
        let is_planned = |changes: &super::compare::Changes| {
            let mut paths = changes.paths().into_iter();
            paths.all(|path| planned.contains(path))
        };
        !progress.is_foreign && changes.is_ok_and(|changes| is_planned(&changes))
    }

    /// Notes that the restore happened. `now` are the files at this moment. `before` become the
    /// newest files of a session that has none.
    fn note_restore(
        &self,
        session: &SessionKey,
        journal: &Journal,
        now: Option<&ObjectId>,
        before: Option<ObjectId>,
    ) -> io::Result<()> {
        let at = now_millis();
        for key in sessions_of(journal, session) {
            self.step()?;
            self.sessions.update(key, |list| {
                list.snapshots.extend([journal.undo, journal.target]);
                list.snapshots.extend(before);
                list.last_restore = Some(LastRestore {
                    undo: journal.undo,
                    target: Some(journal.target),
                    at,
                });
                let known = list.newest.take().and_then(|newest| match now {
                    Some(now) => self.settle(newest, now),
                    None => Some(newest),
                });
                list.newest = known.or(before.map(|files| Newest::new(files, at)));
            })?;
        }
        Ok(())
    }

    /// Notes that the restore did not happen, in the list of the session that tried.
    pub(super) fn take_back(&self, session: &SessionKey, journal: &Journal) -> io::Result<()> {
        self.step()?;
        let owner = journal.session.as_ref().unwrap_or(session);
        self.sessions.update(owner, |list| {
            let last = list.last_restore.as_ref();
            if last.is_some_and(|last| last.undo == journal.undo) {
                list.last_restore.clone_from(&journal.previous);
            }
            let newest = list.newest.as_ref();
            let is_new = newest.is_some_and(|newest| newest.files == journal.undo);
            if is_new && journal.newest.is_none() {
                list.newest = None;
            }
        })
    }

    pub(super) fn drop_journal(&self) -> io::Result<()> {
        self.step()?;
        self.journal.remove()
    }
}
