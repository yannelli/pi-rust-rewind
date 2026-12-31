//! `/rewind`: choose a message, then what goes back to it.

use std::sync::Arc;

use pi_ext_sdk::{Error, Result};
use serde_json::{Value, json};

use crate::engine::apply::Goal;
use crate::engine::id::ObjectId;
use crate::engine::restore::now_millis;
use crate::history::{Source, UserMessage};
use crate::restores::Files;
use crate::session::Session;
use crate::text;

/// Columns of a line in the list when pi does not know the width of the client.
const WIDTH: usize = 100;
/// Columns that pi needs around an option.
const MARGIN: usize = 6;

/// What the user picks in the first dialog.
enum Pick {
    /// The files before the last restore.
    LastRestore(ObjectId),
    /// The files before the restore that led away from the newest state.
    Newest(ObjectId),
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
            Some(Pick::LastRestore(files)) => {
                self.restore_if_wanted(files, "Undo the last file restore?")
                    .await
            }
            Some(Pick::Newest(files)) => {
                self.restore_if_wanted(files, "Go back to the newest files?")
                    .await
            }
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
                    Ok(kept) => {
                        let text = format!("The files stay as they are.{}", text::recovered(&kept));
                        self.host.notify_info(text).await?;
                    }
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
        let leaf = self
            .host
            .branch(None)
            .await?
            .last()
            .and_then(|entry| entry.get("id")?.as_str())
            .unwrap_or_default()
            .to_owned();
        let history = self.history().await?;
        let branch = history.branch_to(&leaf);
        let (now, width) = (now_millis(), self.width());

        let mut restores = Vec::new();
        let mut options = Vec::new();
        let last = self.last_restore().await;
        let newest = self.busy(async { Ok(self.newest().await) }).await?;
        if let Some(last) = &last {
            let age = text::age(last.at, now);
            options.push(format!("Undo the last file restore ({age})"));
            restores.push(Pick::LastRestore(last.undo));
        }
        if let Some(newest) = &newest
            && self.is_out_of_reach(newest, last.as_ref()).await?
        {
            let age = text::age(newest.at, now);
            options.push(format!(
                "The newest files, from before you restored older ones ({age})"
            ));
            restores.push(Pick::Newest(newest.files));
        }
        for message in branch.user_messages().rev() {
            let checkpoints = branch.checkpoints(&message.id);
            options.push(text::message_option(message, checkpoints, now, width));
        }
        if options.is_empty() {
            self.host
                .notify_info("This session has no message to go back to.")
                .await?;
            return Ok(None);
        }
        text::number_equal(&mut options);
        let title = "Go back to the moment before which message?";
        let choice = self.host.select(title, &options).await?;
        let at = choice.and_then(|choice| options.iter().position(|option| *option == choice));
        let Some(at) = at else { return Ok(None) };
        if at < restores.len() {
            return Ok(Some(restores.swap_remove(at)));
        }

        // Finding the files can walk every branch. Do it only for the selected message.
        let message = branch.user_messages().rev().nth(at - restores.len());
        Ok(message.map(|message| Pick::Message {
            message: message.clone(),
            files: branch.files_or_newest(&message.id, newest.as_ref()),
        }))
    }

    fn width(&self) -> usize {
        let columns = self
            .host
            .snapshot()
            .and_then(|snapshot| snapshot.terminal_width);
        columns.map_or(WIDTH, |columns| (columns as usize).saturating_sub(MARGIN))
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
