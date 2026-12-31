//! Checkpoints of turns. The first tool that can change files waits for a snapshot, and the end
//! of the run takes the second one.

mod ending;

use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::time::{Instant, timeout_at};

use crate::engine::Engine;
use crate::engine::id::ObjectId;
use crate::session::{Notice, Session, save_scan};
use ending::{Ending, NoSnapshot, Turn};

/// pi's own tools that never change files.
const READ_ONLY_TOOLS: [&str; 4] = ["read", "grep", "find", "ls"];
/// pi waits for `session_shutdown` before it exits, so this wait has its own limit.
const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct Turns {
    /// Tool calls that arrive together wait here for one snapshot.
    state: tokio::sync::Mutex<State>,
    is_open: AtomicBool,
    /// User messages that pi delivers during the run, and that no checkpoint knows yet.
    queued: AtomicUsize,
    /// The user message of the run, noted before pi delivers another one.
    user: Mutex<Option<String>>,
}

#[derive(Default)]
struct State {
    phase: Phase,
    /// The end of an earlier turn that is not done.
    late: Option<Ending>,
    is_warm: bool,
}

#[derive(Default)]
enum Phase {
    /// No tool of the run can have changed a file.
    #[default]
    Untouched,
    Open(Turn),
    /// A tool ran without a snapshot.
    Skipped,
}

impl Session {
    /// The engine when turns make checkpoints here.
    async fn turn_engine(&self) -> Option<Arc<Engine>> {
        if !self.takes_snapshots() {
            return None;
        }
        match &self.engine {
            Ok(engine) => Some(engine.clone()),
            Err(why) => {
                let text = format!("/rewind makes no file checkpoints here: {why}.");
                self.warn_once(Notice::NoWorkspace, &text).await;
                None
            }
        }
    }

    pub async fn run_started(self: &Arc<Session>) {
        let Some(engine) = self.turn_engine().await else {
            return;
        };
        let mut state = self.turns.state.lock().await;
        if let Phase::Open(turn) = std::mem::take(&mut state.phase) {
            state.late = Some(self.end_turn(engine.clone(), turn));
        }
        self.turns.reset();
        if !std::mem::replace(&mut state.is_warm, true) {
            tokio::task::spawn_blocking(move || match engine.warm_up() {
                Ok(()) => {
                    save_scan(&engine);
                }
                Err(err) => pi_ext_sdk::info!("the first scan failed: {err}"),
            });
        }
    }

    /// Returns when the tool may run.
    pub async fn before_tool(self: &Arc<Session>, tool: &str) {
        if READ_ONLY_TOOLS.contains(&tool) {
            return;
        }
        let Some(engine) = self.turn_engine().await else {
            // The run can still change files that a restore left there.
            self.note_run(|engine, key| engine.run_begins(key, None))
                .await;
            return;
        };
        let deadline = Instant::now() + self.config.stage_budget;
        let mut state = self.turns.state.lock().await;
        match &state.phase {
            Phase::Skipped => {}
            Phase::Open(_) if self.turns.queued.load(Ordering::Acquire) == 0 => {}
            Phase::Open(_) => self.split(&mut state, engine, deadline).await,
            Phase::Untouched => self.open_turn(&mut state, engine, deadline).await,
        }
    }

    async fn open_turn(
        self: &Arc<Session>,
        state: &mut State,
        engine: Arc<Engine>,
        deadline: Instant,
    ) {
        // `late` stays in the state while it is not decided: pi can cancel this wait.
        let is_late = match &mut state.late {
            Some(late) => !late.finish(deadline).await,
            None => false,
        };
        state.late = None;
        let snapshot = match is_late {
            true => Err(NoSnapshot::TooSlow),
            false => self.snapshot(engine, deadline).await,
        };
        let before = snapshot.as_ref().ok().copied();
        self.note_run(move |engine, key| engine.run_begins(key, before))
            .await;
        state.phase = match snapshot {
            Ok(before) => {
                self.turns.is_open.store(true, Ordering::Release);
                // Usually the user message is looked up only when files changed.
                let has_more = self.turns.queued.load(Ordering::Acquire) > 0;
                let user = if has_more {
                    self.last_user().await
                } else {
                    None
                };
                Phase::Open(Turn { before, user })
            }
            Err(why) => {
                self.tell(why).await;
                Phase::Skipped
            }
        };
    }

    /// pi delivered another user message during the run. Its turn starts here, so the files at
    /// that message can be restored too.
    async fn split(self: &Arc<Session>, state: &mut State, engine: Arc<Engine>, deadline: Instant) {
        let Phase::Open(turn) = &mut state.phase else {
            return;
        };
        let users = self.users().await;
        let known = turn.user.clone().or_else(|| self.turns.user());
        let at = known
            .as_ref()
            .and_then(|known| users.iter().position(|user| user == known));
        let delivered = at.map_or(0, |at| users.len() - at - 1);
        let Some(last) = users.last().filter(|_| delivered > 0) else {
            return;
        };
        let queued = &self.turns.queued;
        let left = queued.load(Ordering::Acquire).saturating_sub(delivered);
        queued.store(left, Ordering::Release);
        // Without the snapshot, one checkpoint covers both messages.
        if let Ok(now) = self.snapshot(engine, deadline).await {
            let next = Turn {
                before: now,
                user: Some(last.clone()),
            };
            let mut done = std::mem::replace(turn, next);
            done.user = known;
            let session = self.clone();
            tokio::spawn(async move { session.record(done, now).await });
        }
    }

    /// pi got a user message. `is_queued`: a run is active, so pi delivers it later.
    pub async fn input_received(&self, is_queued: bool) {
        if !is_queued || !self.takes_snapshots() {
            return;
        }
        if self.turns.is_open.load(Ordering::Acquire) && self.turns.user().is_none() {
            let user = self.last_user().await;
            *self.turns.lock_user() = user;
        }
        self.turns.queued.fetch_add(1, Ordering::AcqRel);
    }

    pub async fn run_ended(self: &Arc<Session>) {
        self.end_run(self.config.stage_budget).await;
    }

    pub async fn shut_down(self: &Arc<Session>) {
        let limit = self.config.stage_budget.min(SHUTDOWN_LIMIT);
        let deadline = Instant::now() + limit;
        self.end_run(limit).await;
        if Instant::now() < deadline {
            let _ = timeout_at(deadline, self.with_engine(save_scan)).await;
        }
    }

    /// Waits until the checkpoint of the last turn is in the session. A checkpoint that takes
    /// longer than `limit` goes on in the background.
    pub async fn end_run(self: &Arc<Session>, limit: Duration) {
        let (true, Ok(engine)) = (self.takes_snapshots(), &self.engine) else {
            return self.settle_newest(limit).await;
        };
        let deadline = Instant::now() + limit;
        let mut state = self.turns.state.lock().await;
        match std::mem::take(&mut state.phase) {
            Phase::Untouched => {}
            Phase::Skipped => return self.settle_newest(limit).await,
            Phase::Open(turn) => {
                self.turns.is_open.store(false, Ordering::Release);
                state.late = Some(self.end_turn(engine.clone(), turn));
            }
        }
        let Some(late) = &mut state.late else { return };
        if late.wait(deadline).await {
            state.late = None;
        } else {
            let user = self.last_user().await;
            let mut known = late.user.lock().unwrap_or_else(PoisonError::into_inner);
            *known = known.take().or(user);
        }
    }

    async fn snapshot(
        &self,
        engine: Arc<Engine>,
        deadline: Instant,
    ) -> Result<ObjectId, NoSnapshot> {
        match timeout_at(deadline, self.start_snapshot(engine)).await {
            Ok(Ok(Ok(id))) => Ok(id),
            Ok(Ok(Err(err))) => Err(NoSnapshot::Failed(err)),
            Ok(Err(_)) => Err(NoSnapshot::Failed(io::Error::other("the scan ended early"))),
            Err(_) => Err(NoSnapshot::TooSlow),
        }
    }
}

impl Turns {
    fn reset(&self) {
        self.is_open.store(false, Ordering::Release);
        self.queued.store(0, Ordering::Release);
        *self.lock_user() = None;
    }

    fn lock_user(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.user.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn user(&self) -> Option<String> {
        self.lock_user().clone()
    }
}
