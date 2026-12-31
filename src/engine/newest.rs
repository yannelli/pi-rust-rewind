//! The newest files of a session: the workspace right before the restore that led away from the
//! newest state. Later restores do not replace them, so the user can always go back. After the
//! way back, the workspace is the newest state again, with every later edit by hand.

use std::io;

use super::id::ObjectId;
use super::journal::Journal;
use super::sessions::{Newest, SessionKey};
use super::{Engine, LastScan, compare};

/// The newest files after a restore, which found the files `before`. `last` is the token of the
/// restore before it. Without `before`, the known files stay.
pub(super) fn after_restore(
    known: Option<Newest>,
    before: Option<ObjectId>,
    last: Option<&str>,
    at: u64,
) -> Option<Newest> {
    let Some(known) = known else {
        return before.map(|files| Newest::new(files, at));
    };
    let is_back = known.back.is_some() && known.back.as_deref() == last;
    let (files, at) = match before.filter(|_| is_back) {
        Some(before) => (before, at),
        None => (known.files, known.at),
    };
    Some(Newest {
        files,
        at,
        back: None,
        ..known
    })
}

impl Engine {
    /// `None` when no restore ran since the last run that changed files. After the way back to
    /// them, these are the files as they are now.
    pub fn newest(&self, session: &SessionKey) -> io::Result<Option<Newest>> {
        let Some(newest) = self.known_newest(session)? else {
            return Ok(None);
        };
        let is_back = newest.back.is_some() && newest.back == self.journal.last()?;
        if !is_back && newest.open_run.is_none() {
            return Ok(Some(newest));
        }
        let now = self.snapshot(session)?;
        let newest = self.settle(newest, &now);
        Ok(newest.map(|newest| Newest {
            files: if is_back { now } else { newest.files },
            ..newest
        }))
    }

    /// Whether a restore of `target` brings back everything of `files`.
    pub fn leads_to(&self, target: &ObjectId, files: &ObjectId) -> bool {
        compare::leads_to(&self.store, target, files).unwrap_or(false)
    }

    /// Notes at the end of a restore that it was the last one, and that it led back to the newest
    /// files. This comes after the change: a note before it could replace the newest files by
    /// half of them after a crash.
    pub(super) fn note_end(
        &self,
        last: &mut LastScan,
        sessions: &[&SessionKey],
        journal: &Journal,
    ) -> io::Result<()> {
        // When paths stayed as they are, only a look tells whether they have the right content.
        let reached = match journal.has_left {
            true => self.scan(last).ok(),
            false => Some(journal.target),
        };
        for session in sessions {
            let newest = self.known_newest(session)?.map(|newest| newest.files);
            let is_back = newest.zip(reached).is_some_and(|(newest, reached)| {
                self.leads_to(&journal.target, &newest) && self.leads_to(&reached, &newest)
            });
            if is_back {
                self.step()?;
                self.sessions.update(session, |list| {
                    if let Some(newest) = &mut list.newest {
                        newest.back = Some(journal.token.clone());
                    }
                })?;
            }
        }
        self.note_last(Some(&journal.token))
    }

    pub(super) fn note_last(&self, token: Option<&str>) -> io::Result<()> {
        self.step()?;
        self.journal.set_last(token)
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
