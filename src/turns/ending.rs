//! The end of a turn: its second snapshot and its session entry.

use std::io;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::{Instant, timeout_at};

use crate::engine::Engine;
use crate::engine::id::ObjectId;
use crate::engine::sessions::SessionKey;
use crate::history::{ENTRY_TYPE, TurnEntry, user_ids};
use crate::session::{Notice, Session};

/// A run, or the part of it after a user message, in which a tool can change files.
pub(super) struct Turn {
    pub before: ObjectId,
    pub user: Option<String>,
}

/// Why a turn has no checkpoint.
pub(super) enum NoSnapshot {
    TooSlow,
    Failed(io::Error),
}

/// The second snapshot of a turn on its way.
pub(super) struct Ending {
    done: oneshot::Receiver<()>,
    claim: Arc<Claim>,
    /// The user message of the turn, when it must be known before the next message comes.
    pub(super) user: Arc<Mutex<Option<String>>>,
}

/// Decides once whether the second snapshot came before the next change.
#[derive(Default)]
struct Claim(AtomicU8);

impl Claim {
    const TAKEN: u8 = 1;
    const DROPPED: u8 = 2;

    fn set(&self, state: u8) -> bool {
        let set = self
            .0
            .compare_exchange(0, state, Ordering::AcqRel, Ordering::Acquire);
        set.is_ok()
    }
}

impl Ending {
    pub(super) async fn wait(&mut self, deadline: Instant) -> bool {
        timeout_at(deadline, &mut self.done).await.is_ok()
    }

    /// False when the snapshot is not done at the deadline. It then does not count any more.
    pub(super) async fn finish(&mut self, deadline: Instant) -> bool {
        self.wait(deadline).await || !self.claim.set(Claim::DROPPED)
    }
}

impl Session {
    pub(super) fn end_turn(self: &Arc<Session>, engine: Arc<Engine>, mut turn: Turn) -> Ending {
        let (finished, done) = oneshot::channel();
        let claim = Arc::new(Claim::default());
        let user = Arc::new(Mutex::new(turn.user.take().or_else(|| self.turns.user())));
        let after = self.start_snapshot(engine);
        let (session, owner, known) = (self.clone(), claim.clone(), user.clone());
        tokio::spawn(async move {
            let after = after.await;
            if owner.set(Claim::TAKEN) {
                turn.user = known.lock().unwrap_or_else(PoisonError::into_inner).take();
                match after {
                    Ok(Ok(after)) => {
                        session.record(turn, after).await;
                        session
                            .note_run(move |engine, key| engine.run_ends(key, &after))
                            .await;
                    }
                    Ok(Err(err)) => session.tell(NoSnapshot::Failed(err)).await,
                    Err(_) => {}
                }
            }
            let _ = finished.send(());
        });
        Ending { done, claim, user }
    }

    /// Writes the session entry of a turn that changed files.
    pub(super) async fn record(&self, turn: Turn, after: ObjectId) {
        let before = turn.before;
        if before == after {
            return;
        }
        let changes = self.with_engine(move |engine| engine.compare(&before, &after));
        let changes = match changes.await {
            Ok(Ok(changes)) => changes,
            Ok(Err(err)) => {
                return self
                    .tell(NoSnapshot::Failed(io::Error::other(err.to_string())))
                    .await;
            }
            Err(err) => {
                return self
                    .tell(NoSnapshot::Failed(io::Error::other(err.to_string())))
                    .await;
            }
        };
        if changes.is_empty() {
            return;
        }
        let user = match turn.user {
            Some(user) => Some(user),
            None => self.last_user().await,
        };
        // A run that no user message started has no place in /rewind.
        if let Some(user) = user {
            let entry = TurnEntry::new(user, before, after, &changes);
            if let Err(err) = self.host.append_entry(ENTRY_TYPE, &entry).await {
                pi_ext_sdk::warn!("cannot write the checkpoint to the session: {err}");
            }
        }
        // After the entry: a crash in between leaves both, and `Engine::settle` decides.
        self.note_run(|engine, key| engine.run_changed_files(key))
            .await;
    }

    /// Tells the engine about a run, for the newest files. An error is not worth a notice: the
    /// next use of the newest files looks at the workspace.
    pub(super) async fn note_run(
        &self,
        note: impl FnOnce(&Engine, &SessionKey) -> io::Result<()> + Send + 'static,
    ) {
        let key = self.key.clone();
        if let Ok(Err(err)) = self.with_engine(move |engine| note(engine, &key)).await {
            pi_ext_sdk::info!("cannot note the run: {err}");
        }
    }

    /// See [`Engine::settle_newest`]. Longer than `limit` it goes on in the background.
    pub async fn settle_newest(&self, limit: Duration) {
        let settled = self.note_run(Engine::settle_newest);
        let _ = tokio::time::timeout(limit, settled).await;
    }

    pub(super) async fn tell(&self, why: NoSnapshot) {
        match why {
            NoSnapshot::TooSlow => {
                let seconds = self.config.stage_budget.as_secs_f64();
                let text = format!(
                    "This turn has no file checkpoint: reading the files took longer than \
                     {seconds} s (checkpoint.stageBudgetSeconds). It goes on in the background."
                );
                self.warn_once(Notice::TooSlow, &text).await;
            }
            NoSnapshot::Failed(err) => {
                let text = format!("This turn has no file checkpoint: {err}.");
                self.warn_once(Notice::SnapshotFailed, &text).await;
            }
        }
    }

    pub(super) async fn users(&self) -> Vec<String> {
        match self.host.branch(None).await {
            Ok(branch) => user_ids(&branch),
            Err(err) => {
                pi_ext_sdk::warn!("cannot read the session: {err}");
                Vec::new()
            }
        }
    }

    pub(super) async fn last_user(&self) -> Option<String> {
        self.users().await.pop()
    }
}
