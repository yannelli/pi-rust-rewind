//! Restores for the dialogs and events: what a restore would change, and how it went.

use std::pin::pin;
use std::time::Duration;

use pi_ext_sdk::Result;

use crate::NAME;
use crate::engine::id::ObjectId;
use crate::engine::plan::Target;
use crate::engine::restore::Report;
use crate::engine::sessions::{LastRestore, Newest};
use crate::history::Source;
use crate::session::Session;
use crate::text;

/// Work that takes longer shows a status.
const QUIET: Duration = Duration::from_millis(300);

/// Files that a restore can go to, or why there is nothing to restore.
pub enum Files {
    Available(Target, Report),
    Nothing(String),
}

impl Session {
    pub async fn last_restore(&self) -> Option<LastRestore> {
        if !self.config.enabled {
            return None;
        }
        let key = self.key.clone();
        let list = self
            .with_engine(move |engine| engine.sessions.read(&key))
            .await;
        list.ok()?.ok()??.last_restore
    }

    pub async fn newest(&self) -> Option<Newest> {
        if !self.config.enabled {
            return None;
        }
        let key = self.key.clone();
        let newest = self.with_engine(move |engine| engine.newest(&key)).await;
        newest.ok()?.ok()?
    }

    /// Whether the workspace differs from the newest files, and the undo of the last restore
    /// leads elsewhere.
    pub async fn is_out_of_reach(
        &self,
        newest: &Newest,
        last: Option<&LastRestore>,
    ) -> Result<bool> {
        let (files, undo) = (newest.files, last.map(|last| last.undo));
        let differs = self.with_engine(move |engine| {
            let changes = undo.map(|undo| engine.compare(&undo, &files));
            let undo_leads_there = matches!(changes, Some(Ok(changes)) if changes.is_empty());
            let preview = || engine.preview(&Target::from(files));
            !undo_leads_there && preview().is_ok_and(|report| report.counts.total() > 0)
        });
        self.busy(differs).await
    }

    /// The files can have changed since the last restore, so this shows what will happen and asks.
    pub async fn restore_if_wanted(&self, files: ObjectId, title: &str) -> Result<()> {
        let files = Source::Snapshot(files);
        match self.busy(self.compare(Some(files))).await? {
            Files::Nothing(why) => self.host.notify_info(why).await,
            Files::Available(target, report) => {
                let question = format!("{}.", text::counts(report.counts));
                match self.host.confirm(title, &question).await? {
                    true => self.restore(target, report.plan).await.map(drop),
                    false => Ok(()),
                }
            }
        }
    }

    /// Shows a status while slow work runs.
    pub async fn busy<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
        let mut work = pin!(work);
        tokio::select! {
            result = &mut work => return result,
            () = tokio::time::sleep(QUIET) => {}
        }
        self.host.set_status(NAME, Some("Reading files…")).await?;
        let result = work.await;
        self.host.set_status(NAME, None).await?;
        result
    }

    /// Compares the workspace with the files at a message.
    pub async fn compare(&self, files: Option<Source>) -> Result<Files> {
        let nothing = |why: String| Ok(Files::Nothing(why));
        if !self.config.enabled {
            return nothing("File checkpoints are turned off.".to_owned());
        }
        if let Err(why) = &self.engine {
            return nothing(format!("There are no file checkpoints: {why}."));
        }
        let Some(files) = files else {
            return nothing("No checkpoint since then has file changes.".to_owned());
        };
        let target = match self.target(&files).await {
            Ok(target) => target,
            Err(why) => return nothing(format!("The files are not available: {why}.")),
        };
        let preview = {
            let target = target.clone();
            self.with_engine(move |engine| engine.preview(&target))
                .await?
        };
        match preview {
            Ok(report) if report.counts.total() > 0 => Ok(Files::Available(target, report)),
            Ok(_) => nothing("The files already match.".to_owned()),
            Err(err) => nothing(format!("The files are not available: {err}")),
        }
    }

    /// Restores files and tells the user how it went. `plan` is what the user agreed to. Returns
    /// whether it worked.
    pub async fn restore(&self, target: Target, plan: Option<ObjectId>) -> Result<bool> {
        let key = self.key.clone();
        let restore = self.with_engine(move |engine| engine.restore(&key, &target, plan));
        let restored = self.busy(restore).await?;
        match restored {
            Ok(report) => {
                let text = format!("{} /rewind can undo it.", text::restored(&report));
                self.host.notify_info(text).await?;
                Ok(true)
            }
            Err(err) => {
                self.host
                    .notify_error(format!("The files were not restored. {err}"))
                    .await?;
                Ok(false)
            }
        }
    }
}
