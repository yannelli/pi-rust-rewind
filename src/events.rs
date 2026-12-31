//! Session events other than turns: starts, forks, and moves in the session tree.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pi_ext_sdk::event_types::{SessionShutdownEvent, SessionStartEvent};
use pi_ext_sdk::{EventCtx, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::TreeMode;
use crate::engine::files::{self, Durability};
use crate::engine::sessions::SessionKey;
use crate::history::{History, Source};
use crate::session::{Session, fork_file};
use crate::text;

/// What pi announced about a move or a fork that is not done yet.
#[derive(Default)]
pub struct Navigation {
    /// The session that this one was forked from.
    pub parent: Option<PathBuf>,
    /// The entry that the user goes to.
    target: Option<String>,
    /// `/rewind` moves in the tree and takes care of the files itself.
    pub is_own: bool,
    fork: Option<Fork>,
}

/// What the process of a forked session needs to know.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Fork {
    position: Position,
    files: Source,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Position {
    /// The new session ends before a user message.
    Before,
    /// The new session is a copy up to an entry.
    At,
}

impl Session {
    pub async fn history(&self) -> Result<History> {
        Ok(History::new(&self.host.entries().await?))
    }

    pub async fn started(self: &Arc<Session>, ev: &EventCtx) -> Result<()> {
        let event: SessionStartEvent = ev.event_as().unwrap_or_default();
        let is_fork = event.reason == "fork";
        self.navigation().parent = event
            .previous_session_file
            .filter(|_| is_fork)
            .map(PathBuf::from);
        if is_fork {
            // Before this session restores anything itself.
            self.inherit().await;
        }
        // The last process of this session can have died in the middle of a run.
        self.settle_newest(self.config.stage_budget).await;
        let session = self.clone();
        tokio::spawn(async move {
            session.adopt_snapshots().await;
            session.start_cleanup();
        });
        if !self.config.enabled || self.engine.is_err() {
            return Ok(());
        }
        let unfinished = self.with_engine(|engine| engine.unfinished()).await?;
        if !matches!(unfinished, Ok(None)) {
            self.warn("A restore of the files in this directory did not finish. Run /rewind to finish or undo it.")
                .await;
            return Ok(());
        }
        let files = match event.reason.as_str() {
            "resume" if self.config.restore_on_resume => self.files_at_leaf().await?,
            "fork" => self.files_of_fork(),
            _ => None,
        };
        match files {
            Some(files) => self.restore_from_event(&files, false).await,
            None => Ok(()),
        }
    }

    async fn files_at_leaf(&self) -> Result<Option<Source>> {
        let branch = self.host.branch(None).await?;
        let leaf = branch.last().and_then(|entry| entry.get("id")?.as_str());
        let Some(leaf) = leaf else { return Ok(None) };
        Ok(self
            .history()
            .await?
            .branch_to(leaf)
            .files_at_end()
            .cloned())
    }

    /// Reads and removes what the parent process left for this session.
    fn files_of_fork(&self) -> Option<Source> {
        let file = fork_file(&self.host.agent_dir(), self.file.as_deref()?);
        let fork: Option<Fork> = files::read_json(&file).ok().flatten();
        let _ = files::remove_if_present(&file);
        let fork = fork?;
        let is_on = match fork.position {
            Position::Before => self.config.restore_on_fork,
            Position::At => self.config.restore_on_clone,
        };
        is_on.then_some(fork.files)
    }

    /// Takes over the checkpoints and the newest files of the session that this one is a fork of.
    async fn inherit(&self) {
        let parent = self.navigation().parent.clone();
        let Some(parent) = parent.as_ref().and_then(|file| file.to_str()) else {
            return;
        };
        let (key, parent) = (self.key.clone(), SessionKey::new(Some(parent), ""));
        let inherited = self.with_engine(move |engine| engine.sessions.inherit(&key, &parent));
        if let Ok(Err(err)) = inherited.await {
            pi_ext_sdk::warn!("cannot read the checkpoints of the parent session: {err}");
        }
    }

    /// Names the snapshots of the session in its list: a copied or moved session file has
    /// checkpoints that the list of another session names.
    async fn adopt_snapshots(&self) {
        let key = self.key.clone();
        let is_known =
            self.with_engine(move |engine| matches!(engine.sessions.read(&key), Ok(Some(_))));
        if is_known.await.unwrap_or(true) {
            return;
        }
        let Ok(history) = self.history().await else {
            return;
        };
        let (key, snapshots) = (self.key.clone(), history.snapshots());
        if !snapshots.is_empty() {
            let added = self.with_engine(move |engine| engine.sessions.add(&key, &snapshots));
            let _ = added.await;
        }
    }

    pub async fn tree_announced(self: &Arc<Session>, ev: &EventCtx) {
        // An entry of the last turn has to go on the branch that the user leaves.
        self.end_run(self.config.stage_budget).await;
        let target = ev.event().pointer("/preparation/targetId");
        self.navigation().target = target.and_then(Value::as_str).map(str::to_owned);
    }

    pub async fn tree_changed(&self, ev: &EventCtx) -> Result<()> {
        let (target, is_own) = {
            let mut navigation = self.navigation();
            (navigation.target.take(), navigation.is_own)
        };
        let has_summary = ev.get("summaryEntry").is_some_and(|entry| !entry.is_null());
        let is_off = !self.config.enabled || self.config.restore_on_tree == TreeMode::Never;
        if is_own || has_summary || is_off || self.engine.is_err() {
            return Ok(());
        }
        let leaf = ev.get("newLeafId").and_then(Value::as_str);
        let Some(target) = target.as_deref().or(leaf) else {
            return Ok(());
        };
        let newest = self.newest().await.map(|newest| newest.files);
        let history = self.history().await?;
        let files = match history.user_message(target) {
            Some(_) => history
                .branch_through(target)
                .files_or_newest(target, newest),
            None => history.branch_to(target).files_at_end().cloned(),
        };
        match files {
            Some(files) => {
                let asks = self.config.restore_on_tree == TreeMode::Ask;
                self.restore_from_event(&files, asks).await
            }
            None => Ok(()),
        }
    }

    pub async fn fork_announced(self: &Arc<Session>, ev: &EventCtx) -> Result<()> {
        self.end_run(self.config.stage_budget).await;
        self.navigation().fork = None;
        let position = ev.get("position").cloned().unwrap_or_default();
        let (Some(entry), Ok(position)) = (
            ev.get("entryId").and_then(Value::as_str),
            Position::deserialize(position),
        ) else {
            return Ok(());
        };
        let is_on = self.config.restore_on_fork || self.config.restore_on_clone;
        if !self.config.enabled || !is_on {
            return Ok(());
        }
        let newest = self.newest().await.map(|newest| newest.files);
        let history = self.history().await?;
        let files = match position {
            Position::Before => history.branch_through(entry).files_or_newest(entry, newest),
            Position::At => history.branch_to(entry).files_at_end().cloned(),
        };
        self.navigation().fork = files.map(|files| Fork { position, files });
        Ok(())
    }

    pub async fn stopped(self: &Arc<Session>, ev: &EventCtx) {
        self.shut_down().await;
        let event: SessionShutdownEvent = ev.event_as().unwrap_or_default();
        let fork = self.navigation().fork.take();
        if let (Some(fork), Some(file), "fork") =
            (fork, &event.target_session_file, event.reason.as_str())
        {
            self.leave_note(&fork, Path::new(&fork_file(&self.host.agent_dir(), file)));
        }
    }

    fn leave_note(&self, fork: &Fork, file: &Path) {
        if let Err(err) = files::write_json(file, fork, Durability::Cached) {
            pi_ext_sdk::warn!("the fork will not restore its files: {err}");
        }
    }

    /// Restores files after an event. `asks`: only when the user agrees.
    async fn restore_from_event(&self, files: &Source, asks: bool) -> Result<()> {
        let target = match self.target(files).await {
            Ok(target) => target,
            Err(why) => {
                self.warn(&format!("The files were not restored: {why}."))
                    .await;
                return Ok(());
            }
        };
        let preview = {
            let target = target.clone();
            self.with_engine(move |engine| engine.preview(&target))
                .await?
        };
        let (counts, plan) = match preview {
            Ok(report) => (report.counts, report.plan),
            Err(err) => {
                self.warn(&format!("The files were not restored. {err}"))
                    .await;
                return Ok(());
            }
        };
        if counts.total() == 0 {
            return Ok(());
        }
        if asks {
            let question = format!("{}. /rewind can undo it.", text::counts(counts));
            let is_yes = self.host.has_ui()
                && self
                    .host
                    .confirm("Restore the files too?", &question)
                    .await?;
            if !is_yes {
                return Ok(());
            }
        }
        self.restore(target, plan).await.map(drop)
    }
}
