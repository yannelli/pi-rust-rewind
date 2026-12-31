//! `/rewind`: choose a message, then what goes back to it.

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use pi_ext_sdk::{Error, Result};
use serde_json::{Value, json};

use crate::NAME;
use crate::engine::apply::Goal;
use crate::engine::id::ObjectId;
use crate::engine::plan::Target;
use crate::engine::restore::{Report, now_millis};
use crate::engine::sessions::LastRestore;
use crate::history::{Source, UserMessage};
use crate::session::Session;
use crate::text;

/// Work that takes longer shows a status.
const QUIET: Duration = Duration::from_millis(300);
/// Columns of a line in the list when pi does not know the width of the client.
const WIDTH: usize = 100;
/// Columns that pi needs around an option.
const MARGIN: usize = 6;

/// What the user picks in the first dialog.
enum Pick {
    UndoLastRestore(LastRestore),
    Message {
        message: UserMessage,
        files: Option<Source>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    FilesAndChat,
    FilesOnly,
    ChatOnly,
}

/// The files of the chosen message, or why there is nothing to restore.
enum Files {
    Available(Target, Report),
    Nothing(String),
}

impl Session {
    pub async fn rewind(self: &Arc<Session>) -> Result<()> {
        if !self.host.has_ui() {
            let text =
                "/rewind asks what to restore, so it needs a terminal or a client with dialogs.";
            return self.host.notify_info(text).await;
        }
        if !self.host.is_idle().await.unwrap_or(true) {
            let text = "The agent is running. Wait for it or stop it, then run /rewind again.";
            return self.host.notify_warning(text).await;
        }
        self.end_run(self.config.stage_budget).await;
        if self.config.enabled && self.engine.is_ok() && self.settle_unfinished().await? {
            return Ok(());
        }
        match self.pick().await? {
            None => Ok(()),
            Some(Pick::UndoLastRestore(last)) => self.undo(&last).await,
            Some(Pick::Message { message, files }) => self.go_back(&message, files).await,
        }
    }

    /// Asks what to do with a restore that a crash cut off. Returns whether there was one.
    async fn settle_unfinished(&self) -> Result<bool> {
        let unfinished = self.with_engine(|engine| engine.unfinished()).await?;
        const FINISH: &str = "Finish the restore";
        const UNDO: &str = "Undo the restore";
        const KEEP: &str = "Keep the files as they are now";
        let (title, options) = match unfinished {
            Ok(None) => return Ok(false),
            Ok(Some(_)) => (
                "A restore of the files did not finish",
                vec![FINISH, UNDO, KEEP],
            ),
            Err(_) => (
                "A restore of the files did not finish, and its record cannot be read",
                vec![KEEP],
            ),
        };
        let choice = self.host.select(title, &options).await?;
        let key = self.key.clone();
        let (goal, done) = match choice.as_deref() {
            Some(FINISH) => (Goal::Target, "The restore is finished."),
            Some(UNDO) => (Goal::Undo, "The restore is undone."),
            Some(_) => {
                let abandoned = self.with_engine(move |engine| engine.abandon(&key)).await?;
                match abandoned {
                    Ok(()) => self.host.notify_info("The files stay as they are.").await?,
                    Err(err) => self.host.notify_error(err.to_string()).await?,
                }
                return Ok(true);
            }
            None => return Ok(true),
        };
        match self
            .with_engine(move |engine| engine.recover(&key, goal))
            .await?
        {
            Ok(kept) => {
                let text = format!("{done}{}", text::recovered(&kept));
                self.host.notify_info(text).await?;
            }
            Err(err) => self.host.notify_error(err.to_string()).await?,
        }
        Ok(true)
    }

    async fn pick(&self) -> Result<Option<Pick>> {
        let branch = self.host.branch(None).await?;
        let leaf = branch.last().and_then(|entry| entry.get("id")?.as_str());
        let history = self.history().await?;
        let branch = history.branch_to(leaf.unwrap_or_default());
        let (now, width) = (now_millis(), self.width());

        let mut picks = Vec::new();
        let mut options = Vec::new();
        if let Some(last) = self.last_restore().await {
            options.push(format!(
                "Undo the last file restore ({})",
                text::age(last.at, now)
            ));
            picks.push(Pick::UndoLastRestore(last));
        }
        for message in branch.user_messages().rev() {
            let checkpoints = branch.checkpoints(&message.id);
            options.push(text::message_option(message, checkpoints, now, width));
            picks.push(Pick::Message {
                message: message.clone(),
                files: branch.files_at(&message.id).cloned(),
            });
        }
        if picks.is_empty() {
            self.host
                .notify_info("This session has no message to go back to.")
                .await?;
            return Ok(None);
        }
        text::number_equal(&mut options);
        let title = "Go back to the moment before which message?";
        let choice = self.host.select(title, &options).await?;
        let at = choice.and_then(|choice| options.iter().position(|option| *option == choice));
        Ok(at.map(|at| picks.swap_remove(at)))
    }

    fn width(&self) -> usize {
        let columns = self
            .host
            .snapshot()
            .and_then(|snapshot| snapshot.terminal_width);
        columns.map_or(WIDTH, |columns| (columns as usize).saturating_sub(MARGIN))
    }

    async fn last_restore(&self) -> Option<LastRestore> {
        if !self.config.enabled {
            return None;
        }
        let key = self.key.clone();
        let list = self
            .with_engine(move |engine| engine.sessions.read(&key))
            .await;
        list.ok()?.ok()??.last_restore
    }

    /// The files can have changed since the last restore, so this shows what will happen too.
    async fn undo(&self, last: &LastRestore) -> Result<()> {
        let undo = Source::Snapshot(last.undo);
        match self.busy(self.compare(Some(undo))).await? {
            Files::Nothing(why) => self.host.notify_info(why).await,
            Files::Available(target, report) => {
                let question = format!("{}.", text::counts(report.counts));
                let title = "Undo the last file restore?";
                match self.host.confirm(title, &question).await? {
                    true => self.restore(target, report.plan).await.map(drop),
                    false => Ok(()),
                }
            }
        }
    }

    async fn go_back(&self, message: &UserMessage, files: Option<Source>) -> Result<()> {
        let files = self.busy(self.compare(files)).await?;
        let (title, options) = match &files {
            Files::Available(_, report) => {
                let counts = text::counts(report.counts);
                let options = vec![
                    (format!("Files and chat ({counts})"), Part::FilesAndChat),
                    (format!("Files only ({counts})"), Part::FilesOnly),
                    ("Chat only".to_owned(), Part::ChatOnly),
                ];
                ("What should go back?".to_owned(), options)
            }
            Files::Nothing(why) => {
                let title = format!("What should go back? {why}");
                (title, vec![("Chat only".to_owned(), Part::ChatOnly)])
            }
        };
        let labels: Vec<&str> = options.iter().map(|(label, _)| label.as_str()).collect();
        let choice = self.host.select(&title, &labels).await?;
        let part = options
            .iter()
            .find(|(label, _)| choice.as_ref() == Some(label));
        let Some((_, part)) = part else { return Ok(()) };

        let mut go_on = *part != Part::FilesOnly;
        if let (Files::Available(target, report), true) = (files, *part != Part::ChatOnly) {
            let is_restored = self.restore(target, report.plan).await?;
            if !is_restored && go_on {
                let question = "The files were not restored. Go back in the chat anyway?";
                go_on = self.host.confirm("Only the chat?", question).await?;
            }
        }
        if go_on {
            self.move_chat(message).await?;
        }
        Ok(())
    }

    /// Shows a status while slow work runs.
    async fn busy<T>(&self, work: impl Future<Output = Result<T>>) -> Result<T> {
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
    async fn compare(&self, files: Option<Source>) -> Result<Files> {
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

    /// Moves the chat before the message and puts its text in the editor.
    async fn move_chat(&self, message: &UserMessage) -> Result<()> {
        self.navigation().is_own = true;
        let args = vec![json!(message.id), json!({ "summarize": false })];
        let moved = self.host.pi_call("ctx", "navigateTree", args).await;
        self.navigation().is_own = false;
        let is_cancelled = |answer: &Value| answer.get("cancelled") == Some(&json!(true));
        match moved {
            Ok(answer) if !is_cancelled(&answer) => self.host.set_editor_text(&message.text).await,
            Ok(_) => self.host.notify_warning("The chat did not go back.").await,
            Err(err) => Err(Error::msg(format!(
                "the chat did not go back: {}",
                err.message()
            ))),
        }
    }
}
