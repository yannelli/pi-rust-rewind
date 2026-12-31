//! What is left of a restore that a crash cut off. The user decides about it, often in another
//! session than the one that restored.

use std::collections::HashSet;
use std::fmt::Display;
use std::io;

use super::apply::{Foreign, Goal, Progress};
use super::id::ObjectId;
use super::journal::Journal;
use super::newest::after_restore;
use super::path::RelPath;
use super::restore::{RestoreError, now_millis, refused};
use super::sessions::{LastRestore, Newest, SessionKey};
use super::{Engine, LastScan};

/// In the place of a token that nobody can read.
const UNKNOWN: &str = "unknown";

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
        let now = self.scan(&mut last).map_err(unfinished)?;
        let sessions = sessions_of(&journal, session);
        // The files that a run left are here only until this changes them.
        for session in &sessions {
            self.run_ends(session, &now).map_err(unfinished)?;
        }
        if goal == Goal::Target {
            let progress = apply.progress().map_err(unfinished)?;
            if !progress.has_begun {
                // Then it begins only now, with the edits by hand since the crash.
                self.take_back(session, &journal).map_err(unfinished)?;
            }
            let (before, at) = match self.is_untouched(&journal, progress, &now) {
                true if progress.has_begun => (journal.undo, journal.at),
                true => (journal.undo, now_millis()),
                false => (now, now_millis()),
            };
            self.note_restore(&sessions, &journal, Some((before, at)))
                .map_err(unfinished)?;
        }
        let kept = apply.run(goal, Foreign::Keep).map_err(unfinished)?;
        let noted = match goal {
            Goal::Undo => self.take_back(session, &journal),
            Goal::Target if kept.is_empty() => self.note_end(&mut last, &sessions, &journal),
            Goal::Target => self.note_last(Some(&journal.token)),
        };
        noted
            .and_then(|()| self.drop_journal())
            .map_err(unfinished)?;
        Ok(kept)
    }

    /// Forgets the restore of [`Engine::unfinished`] and keeps the files as they are. This works
    /// also for a journal that cannot be read. Returns the files that the crash caught between
    /// two names, under their new names.
    pub fn abandon(&self, session: &SessionKey) -> Result<Vec<RelPath>, RestoreError> {
        let mut last = self.last();
        let _workspace = self.own_workspace()?;
        let _store = self.store.share();
        let kept = match self.journal.read() {
            Ok(Some(journal)) => self.keep_files(&mut last, session, &journal),
            // Nobody knows what it changed, so it led back to nothing.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                self.note_last(Some(UNKNOWN)).map(|()| Vec::new())
            }
            Err(err) => return Err(refused(err)),
            Ok(None) => Ok(Vec::new()),
        };
        let kept = kept.map_err(unfinished)?;
        self.drop_journal().map_err(unfinished)?;
        Ok(kept)
    }

    fn keep_files(
        &self,
        last: &mut LastScan,
        session: &SessionKey,
        journal: &Journal,
    ) -> io::Result<Vec<RelPath>> {
        let apply = self.apply(journal)?;
        let clear_temps = || {
            let kept = apply.clear_temps();
            kept.map_err(|failure| io::Error::other(failure.to_string()))
        };
        let now = self.scan(last).ok();
        let sessions = sessions_of(journal, session);
        if let Some(now) = &now {
            for session in &sessions {
                self.run_ends(session, now)?;
            }
        }
        // An error counts as if files changed: then the way back stays.
        let progress = apply.progress().ok();
        if progress.is_some_and(|progress| !progress.has_begun) {
            self.take_back(session, journal)?;
            return clear_temps();
        }
        let is_untouched = progress
            .zip(now)
            .is_some_and(|(progress, now)| self.is_untouched(journal, progress, &now));
        let before = is_untouched.then_some((journal.undo, journal.at));
        self.note_restore(&sessions, journal, before)?;
        let kept = clear_temps()?;
        match progress.is_some_and(|progress| progress.is_complete) && kept.is_empty() {
            true => self.note_end(last, &sessions, journal)?,
            false => self.note_last(Some(&journal.token))?,
        }
        Ok(kept)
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

    /// Notes that the restore happens. `before` has the files that it leads away from, and since
    /// when.
    fn note_restore(
        &self,
        sessions: &[&SessionKey],
        journal: &Journal,
        before: Option<(ObjectId, u64)>,
    ) -> io::Result<()> {
        let (before, since) = before.unzip();
        let since = since.unwrap_or(journal.at);
        for key in sessions {
            self.step()?;
            self.sessions.update(key, |list| {
                list.snapshots.extend([journal.undo, journal.target]);
                list.snapshots.extend(before);
                list.last_restore = Some(LastRestore {
                    undo: journal.undo,
                    target: Some(journal.target),
                    at: now_millis(),
                });
                let known = list.newest.take();
                list.newest = after_restore(known, before, journal.last.as_deref(), since);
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
            // Without them, a run ended the newest files since the crash.
            list.newest = list.newest.take().and_then(|newest| {
                Some(Newest {
                    open_run: newest.open_run,
                    ..journal.newest.clone()?
                })
            });
        })?;
        self.note_last(journal.last.as_deref())
    }

    pub(super) fn drop_journal(&self) -> io::Result<()> {
        self.step()?;
        self.journal.remove()
    }
}
