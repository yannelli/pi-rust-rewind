//! `/rewind` for pi: takes the files, the chat, or both back to an earlier turn. DESIGN.md
//! describes the checkpoints and the rules for restores.

mod command;
mod config;
#[cfg(test)]
mod describe;
mod engine;
mod events;
mod history;
mod legacy;
mod restores;
mod session;
#[cfg(test)]
mod tests;
mod text;
mod turns;

use std::process::ExitCode;
use std::sync::Arc;

use pi_ext_sdk::prelude::*;
use tokio::sync::OnceCell;

use session::Session;

/// The name of the extension, of its command, and of its files.
pub const NAME: &str = "rewind";

/// pi starts one process for each session. The first request opens it.
#[derive(Clone, Default)]
struct App(Arc<OnceCell<Arc<Session>>>);

impl App {
    async fn session(&self, host: &Host, snapshot: &Snapshot) -> Arc<Session> {
        let open = || Session::open(host, snapshot);
        self.0.get_or_init(open).await.clone()
    }

    async fn of(&self, ev: &EventCtx) -> Arc<Session> {
        self.session(ev.host(), ev.snapshot()).await
    }
}

pub fn main() -> ExitCode {
    extension().run()
}

pub fn extension() -> Extension {
    let app = App::default();
    let ext = Extension::new(NAME).description(include_str!("../describe.json"));
    let command = app.clone();
    let ext = ext.command(
        NAME,
        "Go back to an earlier message: files, chat, or both",
        move |_args, ctx: CommandCtx| {
            let app = command.clone();
            async move { app.session(ctx.host(), ctx.snapshot()).await.rewind().await }
        },
    );
    let ext = turn_events(ext, &app);
    session_events(ext, &app)
}

fn turn_events(ext: Extension, app: &App) -> Extension {
    let (start, tool, input, end) = (app.clone(), app.clone(), app.clone(), app.clone());
    ext.on("agent_start", move |ev: EventCtx| {
        let app = start.clone();
        async move {
            app.of(&ev).await.run_started().await;
            Ok(())
        }
    })
    .on("tool_call", move |ev: EventCtx| {
        let app = tool.clone();
        async move {
            let tool = ev.get("toolName").and_then(Value::as_str);
            app.of(&ev)
                .await
                .before_tool(tool.unwrap_or_default())
                .await;
            Ok(())
        }
    })
    .on("input", move |ev: EventCtx| {
        let app = input.clone();
        async move {
            let is_queued = ev.get("streamingBehavior").is_some_and(Value::is_string);
            app.of(&ev).await.input_received(is_queued).await;
            Ok(())
        }
    })
    .on("agent_end", move |ev: EventCtx| {
        let app = end.clone();
        async move {
            app.of(&ev).await.run_ended().await;
            Ok(())
        }
    })
}

fn session_events(ext: Extension, app: &App) -> Extension {
    let (start, stop) = (app.clone(), app.clone());
    let (before_tree, tree, fork) = (app.clone(), app.clone(), app.clone());
    ext.on("session_start", move |ev: EventCtx| {
        let app = start.clone();
        async move { app.of(&ev).await.started(&ev).await }
    })
    .on("session_shutdown", move |ev: EventCtx| {
        let app = stop.clone();
        async move {
            app.of(&ev).await.stopped(&ev).await;
            Ok(())
        }
    })
    .on("session_before_tree", move |ev: EventCtx| {
        let app = before_tree.clone();
        async move {
            app.of(&ev).await.tree_announced(&ev).await;
            Ok(())
        }
    })
    .on("session_tree", move |ev: EventCtx| {
        let app = tree.clone();
        async move { app.of(&ev).await.tree_changed(&ev).await }
    })
    .on("session_before_fork", move |ev: EventCtx| {
        let app = fork.clone();
        async move { app.of(&ev).await.fork_announced(&ev).await }
    })
}
