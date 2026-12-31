//! The newest files of a session: the workspace right before the first restore since the last run
//! that changed files. Later restores do not replace them, so the user can always go back.

use std::io;

use super::Engine;
use super::id::ObjectId;
use super::sessions::{Newest, SessionKey};

impl Engine {
    /// `None` when no restore ran since the last run that changed files.
    pub fn newest(&self, session: &SessionKey) -> io::Result<Option<Newest>> {
        match self.known_newest(session)? {
            Some(newest) if newest.open_run.is_some() => {
                let now = self.snapshot(session)?;
                Ok(self.settle(newest, &now))
            }
            newest => Ok(newest),
        }
    }

    fn known_newest(&self, session: &SessionKey) -> io::Result<Option<Newest>> {
        Ok(self.sessions.read(session)?.and_then(|list| list.newest))
    }

    /// Call it before a tool of a run can change files. Without `before`, the run has no
    /// snapshot, and the files of the last restore have to do.
    pub fn run_begins(&self, session: &SessionKey, before: Option<ObjectId>) -> io::Result<()> {
        if self.known_newest(session)?.is_none() {
            return Ok(());
        }
        self.sessions.update(session, |list| {
            let last_target = list.last_restore.as_ref().and_then(|last| last.target);
            let newest = list.newest.take().and_then(|newest| match &before {
                Some(before) => self.settle(newest, before),
                None => Some(newest),
            });
            list.newest = newest.and_then(|newest| {
                let start = newest.open_run.or(before).or(last_target)?;
                Some(Newest {
                    open_run: Some(start),
                    ..newest
                })
            });
        })
    }

    /// The run of [`Engine::run_begins`] is over and left the files `after`.
    pub fn run_ends(&self, session: &SessionKey, after: &ObjectId) -> io::Result<()> {
        match self.known_newest(session)? {
            Some(newest) if newest.open_run.is_some() => self.sessions.update(session, |list| {
                let newest = list.newest.take();
                list.newest = newest.and_then(|newest| self.settle(newest, after));
            }),
            _ => Ok(()),
        }
    }

    /// Call it as soon as no run is active, so that a later edit by hand does not count as one of
    /// a run whose end nobody noted. It looks at the workspace only after such a run.
    pub fn settle_newest(&self, session: &SessionKey) -> io::Result<()> {
        match self.known_newest(session)? {
            Some(newest) if newest.open_run.is_some() => {
                let now = self.snapshot(session)?;
                self.run_ends(session, &now)
            }
            _ => Ok(()),
        }
    }

    /// The run has a checkpoint of its own, which is newer.
    pub fn run_changed_files(&self, session: &SessionKey) -> io::Result<()> {
        match self.known_newest(session)? {
            Some(_) => self.sessions.update(session, |list| list.newest = None),
            None => Ok(()),
        }
    }

    /// Decides about a run whose end nobody noted, by the files at a moment after it. An edit
    /// by hand since then looks like one of the run.
    pub(super) fn settle(&self, newest: Newest, now: &ObjectId) -> Option<Newest> {
        let Some(start) = newest.open_run else {
            return Some(newest);
        };
        match self.compare(&start, now) {
            Ok(changes) if changes.is_empty() => Some(Newest {
                open_run: None,
                ..newest
            }),
            Ok(_) => None,
            Err(_) => Some(newest),
        }
    }
}
