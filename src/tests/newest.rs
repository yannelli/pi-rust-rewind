//! After several restores, `/rewind` still leads to the newest files.

use super::*;

const NEWEST: &str = "The newest files, from before you restored older ones";
const UNDO: &str = "Undo the last file restore";

fn config(pi: &Pi, config: Value) {
    write(&pi.agent().join("ext/rewind.json"), &config.to_string());
}

/// Turns 0 to 4 write their number to `a`. Turn 5 only chats.
async fn six_turns(setup: impl FnOnce(&mut Pi)) -> Pi {
    let mut pi = Pi::with(setup).await;
    pi.write("a", "before");
    pi.start("startup").await;
    for turn in 0..5 {
        let text = format!("turn {turn}");
        pi.turn(&text, |pi| pi.write("a", &turn.to_string())).await;
    }
    pi.chat("turn 5").await;
    pi
}

impl Pi {
    async fn chat(&mut self, text: &str) -> String {
        self.event("agent_start", json!({})).await;
        let user = self.say(text);
        self.answer();
        self.event("agent_end", json!({ "messages": [] })).await;
        user
    }

    async fn files_only(&mut self, message: &'static str) {
        self.rewind([Answer::Pick(message), Answer::Pick("Files only")])
            .await;
    }

    /// Whether the first dialog offers the newest files.
    async fn offers_newest(&mut self) -> bool {
        self.rewind([Answer::Dismiss]).await;
        let options = self.options(0);
        options.iter().any(|option| option.starts_with(NEWEST))
    }

    fn a(&self) -> String {
        self.read("a").unwrap()
    }

    fn message(&self, text: &str) -> String {
        let is_it = |entry: &&Value| entry["message"]["content"][0]["text"] == text;
        let entry = self.entries.iter().find(is_it).unwrap();
        entry["id"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn two_restores_in_a_row_do_not_hide_them() {
    let mut pi = six_turns(|_| {}).await;
    pi.files_only("turn 3").await;
    assert_eq!(pi.a(), "2");
    assert!(!pi.offers_newest().await, "the undo leads to them");
    pi.files_only("turn 1").await;
    assert_eq!(pi.a(), "0");

    let mut pi = pi.restart("one").await;
    pi.start("startup").await;
    pi.rewind([Answer::Pick(NEWEST), Answer::No]).await;
    assert_eq!(pi.a(), "0");
    let (title, question) = pi.dialogs.last().unwrap();
    assert_eq!(
        (title.as_str(), question[0].as_str()),
        ("Go back to the newest files?", "1 changed.")
    );
    let options = pi.options(1);
    assert!(
        options[0].starts_with(UNDO) && options[1].starts_with(NEWEST),
        "{options:?}"
    );
    pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
    assert_eq!(pi.a(), "4");
    assert!(!pi.offers_newest().await, "the files are the newest");

    // The message at the end leads to them too, and the chat goes along when the user wants it.
    pi.files_only("turn 1").await;
    pi.files_only("turn 2").await;
    pi.rewind([
        Answer::Pick("turn 5"),
        Answer::Pick("Files and chat (1 changed)"),
    ])
    .await;
    assert_eq!(
        (pi.a().as_str(), pi.editor.as_deref()),
        ("4", Some("turn 5"))
    );
    pi.rewind([Answer::Pick("turn 4"), Answer::Pick("Files only")])
        .await;
    assert_eq!(pi.a(), "3");
    pi.finish().await;
}

#[tokio::test]
async fn they_have_the_edits_made_by_hand() {
    let mut pi = six_turns(|_| {}).await;
    pi.write("a", "by hand");
    pi.write("notes", "by hand");
    // Without a restore there are none, so nothing offers to throw the edits away.
    pi.rewind([Answer::Pick("turn 5"), Answer::Pick("Chat only")])
        .await;
    assert_eq!(pi.options(0), ["Chat only"]);
    pi.chat("turn 5").await;
    pi.files_only("turn 3").await;
    pi.files_only("turn 1").await;
    pi.files_only("turn 5").await;
    assert_eq!(
        (pi.a().as_str(), pi.read("notes").as_deref()),
        ("by hand", Some("by hand"))
    );
    pi.rewind([Answer::Pick("turn 5"), Answer::Pick("Chat only")])
        .await;
    assert!(
        pi.dialogs
            .last()
            .unwrap()
            .0
            .contains("The files already match.")
    );
    pi.finish().await;
}

#[tokio::test]
async fn a_run_that_changes_files_ends_them() {
    let mut pi = six_turns(|_| {}).await;
    pi.files_only("turn 3").await;
    pi.chat("a question").await;
    pi.turn("looks around", |_| {}).await;
    pi.files_only("turn 1").await;
    assert!(pi.offers_newest().await, "runs without changes keep them");

    pi.turn("turn 6", |pi| pi.write("a", "6")).await;
    assert!(!pi.offers_newest().await);
    pi.chat("turn 7").await;
    pi.rewind([Answer::Pick("turn 7"), Answer::Pick("Chat only")])
        .await;
    assert!(
        pi.dialogs
            .last()
            .unwrap()
            .0
            .contains("No checkpoint since then")
    );
    pi.chat("turn 7").await;
    pi.files_only("turn 1").await;
    pi.files_only("turn 2").await;
    pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
    assert_eq!(pi.a(), "6");
    pi.finish().await;
}

/// A message during the run splits it. The second part changes the file back, but both parts
/// have checkpoints, which are newer.
#[tokio::test]
async fn a_run_that_changes_a_file_back_ends_them() {
    let mut pi = six_turns(|_| {}).await;
    pi.files_only("turn 3").await;
    pi.files_only("turn 1").await;
    let turns = pi.turns().len();
    pi.event("agent_start", json!({})).await;
    pi.say("change it");
    pi.tool("bash").await;
    pi.write("a", "changed");
    let steer = json!({ "text": "x", "source": "rpc", "streamingBehavior": "steer" });
    pi.event("input", steer).await;
    pi.say("change it back");
    pi.tool("bash").await;
    pi.write("a", "0");
    pi.event("agent_end", json!({ "messages": [] })).await;
    assert_eq!(pi.turns().len(), turns + 2);
    assert!(!pi.offers_newest().await);
    pi.finish().await;
}

/// pi dies while a tool works, so the run leaves no checkpoint.
#[tokio::test]
async fn a_run_that_was_killed_counts_by_what_it_changed() {
    for is_changing in [false, true] {
        let mut pi = six_turns(|_| {}).await;
        pi.files_only("turn 3").await;
        pi.files_only("turn 1").await;
        pi.event("agent_start", json!({})).await;
        pi.say("killed");
        pi.tool("bash").await;
        if is_changing {
            pi.write("a", "half done");
        }
        let mut pi = pi.restart("one").await;
        pi.start("startup").await;
        assert_eq!(pi.offers_newest().await, !is_changing);
        // This edit is not one of the run.
        pi.write("notes", "by hand");
        assert_eq!(pi.offers_newest().await, !is_changing);
        pi.files_only("turn 2").await;
        pi.files_only("turn 3").await;
        pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
        assert_eq!(pi.a(), if is_changing { "half done" } else { "4" });
        pi.finish().await;
    }
}

#[tokio::test]
async fn a_run_without_checkpoints_counts_by_what_it_changed() {
    for is_changing in [false, true] {
        let mut pi = six_turns(|_| {}).await;
        pi.files_only("turn 3").await;
        pi.files_only("turn 1").await;
        config(&pi, json!({ "checkpoint": { "autoCheckpoint": false } }));
        let mut pi = pi.restart("one").await;
        pi.start("startup").await;
        pi.turn("no checkpoint", |pi| {
            if is_changing {
                pi.write("a", "unrecorded");
            }
        })
        .await;
        pi.write("notes", "by hand");
        assert_eq!(pi.offers_newest().await, !is_changing);
        pi.finish().await;
    }
}

/// The question is about the files as they are, and nothing changes when they move on.
#[tokio::test]
async fn a_late_answer_does_not_take_newer_edits() {
    let mut pi = six_turns(|_| {}).await;
    pi.files_only("turn 3").await;
    pi.files_only("turn 1").await;
    let dialogs = pi.dialogs.len();
    pi.before_answer = Some(Box::new(move |pi| {
        if pi.dialogs.len() == dialogs + 2 {
            pi.write("a", "newer");
        }
    }));
    pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
    assert_eq!(pi.a(), "newer");
    assert!(
        pi.last_notice()
            .contains("The files changed after the question.")
    );
    pi.finish().await;
}

/// A message before a turn that is now on another branch has the files of its own time.
#[tokio::test]
async fn a_message_before_a_turn_on_another_branch_keeps_its_files() {
    let mut pi = Pi::new().await;
    pi.write("a", "before");
    pi.start("startup").await;
    pi.turn("turn 0", |pi| pi.write("a", "0")).await;
    pi.chat("a question").await;
    pi.turn("turn 1", |pi| pi.write("a", "1")).await;
    pi.rewind([Answer::Pick("turn 1"), Answer::Pick("Files and chat")])
        .await;
    pi.rewind([Answer::Pick("a question"), Answer::Dismiss])
        .await;
    assert!(
        pi.dialogs
            .last()
            .unwrap()
            .0
            .contains("The files already match.")
    );
    pi.files_only("turn 0").await;
    pi.files_only("a question").await;
    assert_eq!(pi.a(), "0");
    pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
    assert_eq!(pi.a(), "1");
    pi.finish().await;
}

#[tokio::test]
async fn a_move_in_the_tree_follows_the_rule() {
    let always = json!({ "rewind": { "restoreOnTree": "always" } });
    let mut pi = six_turns(|pi| config(pi, always)).await;
    pi.write("a", "by hand");
    let (first, last) = (pi.message("turn 1"), pi.message("turn 5"));
    // The first restore of a move sets them, the next one keeps them.
    pi.navigate(&first).await;
    assert_eq!(pi.a(), "0");
    pi.navigate(&pi.message("turn 3")).await;
    assert_eq!(pi.a(), "2");
    pi.navigate(&last).await;
    assert_eq!(pi.a(), "by hand");
    // An answer is the end of a turn, so it has the files of that moment.
    let answer = pi.entries.last().unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    pi.navigate(&answer).await;
    assert_eq!(pi.a(), "4");
    pi.finish().await;
}

#[tokio::test]
async fn a_fork_takes_them_along() {
    for is_on in [false, true] {
        let on = json!({ "checkpoint": { "restoreOnFork": is_on } });
        let mut pi = six_turns(|pi| config(pi, on)).await;
        pi.write("a", "by hand");
        pi.files_only("turn 3").await;
        pi.files_only("turn 1").await;
        let last = pi.message("turn 5");
        let mut pi = pi.fork(&last, "before").await;
        assert_eq!(pi.a(), if is_on { "by hand" } else { "0" });
        pi.files_only("turn 2").await;
        pi.files_only("turn 1").await;
        pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
        assert_eq!(pi.a(), "by hand");
        pi.finish().await;
    }
}

#[tokio::test]
async fn a_clone_and_a_resume_restore_the_end_of_the_branch() {
    let on = json!({ "checkpoint": { "restoreOnClone": true, "restoreOnResume": true } });
    let mut pi = six_turns(|pi| config(pi, on)).await;
    pi.write("a", "by hand");
    pi.files_only("turn 3").await;
    pi.files_only("turn 1").await;
    let mut pi = pi.restart("one").await;
    pi.start("resume").await;
    assert_eq!(pi.a(), "4");
    assert!(pi.offers_newest().await);
    pi.files_only("turn 1").await;
    let end = pi.leaf.clone().unwrap();
    let mut pi = pi.fork(&end, "at").await;
    assert_eq!(pi.a(), "4");
    pi.files_only("turn 5").await;
    assert_eq!(pi.a(), "by hand");
    pi.finish().await;
}

/// The user asks something after going back. The files at that question were older ones.
#[tokio::test]
async fn a_message_after_a_restore_does_not_lead_to_them() {
    let always = json!({ "rewind": { "restoreOnTree": "always" } });
    let mut pi = six_turns(|pi| config(pi, always)).await;
    pi.files_only("turn 3").await;
    let question = pi.chat("a question").await;
    pi.files_only("turn 1").await;
    pi.rewind([Answer::Pick("a question"), Answer::Dismiss])
        .await;
    assert_eq!(pi.options(0), ["Chat only"]);
    assert!(
        pi.dialogs
            .last()
            .unwrap()
            .0
            .contains("No checkpoint since then")
    );

    // Also after the way back and out again, and in a new process.
    pi.files_only("turn 5").await;
    pi.chat("another question").await;
    pi.files_only("turn 2").await;
    let mut pi = pi.restart("one").await;
    pi.start("startup").await;
    for message in ["a question", "another question"] {
        pi.rewind([Answer::Pick(message), Answer::Dismiss]).await;
        assert_eq!(pi.options(0), ["Chat only"], "{message}");
    }
    pi.navigate(&question).await;
    assert_eq!(pi.a(), "1", "a move in the tree follows the same rule");

    // A run with changes starts over: now the question came before the first restore.
    pi.turn("turn 6", |pi| pi.write("a", "6")).await;
    let late = pi.chat("a late question").await;
    pi.files_only("turn 1").await;
    pi.files_only("turn 2").await;
    pi.navigate(&late).await;
    assert_eq!(pi.a(), "6");
    pi.finish().await;
}

#[tokio::test]
async fn a_fork_before_a_message_after_a_restore_leaves_the_files() {
    let on = json!({ "checkpoint": { "restoreOnFork": true } });
    let mut pi = six_turns(|pi| config(pi, on)).await;
    pi.files_only("turn 3").await;
    let question = pi.chat("a question").await;
    pi.files_only("turn 1").await;
    let mut pi = pi.fork(&question, "before").await;
    assert_eq!(pi.a(), "0");
    pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
    assert_eq!(pi.a(), "4");
    pi.finish().await;
}

/// Three ways back, then an edit by hand, then two restores that lead away.
#[tokio::test]
async fn edits_after_the_way_back_stay_in_reach() {
    for way in ["option", "message", "undo"] {
        let mut pi = six_turns(|_| {}).await;
        pi.files_only("turn 1").await;
        match way {
            "option" => {
                pi.files_only("turn 3").await;
                pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
            }
            "message" => pi.files_only("turn 5").await,
            _ => pi.rewind([Answer::Pick(UNDO), Answer::Yes]).await,
        }
        assert_eq!(pi.a(), "4", "{way}");
        pi.write("a", "by hand");
        pi.write("notes", "by hand");

        // The workspace is the newest state now, so nothing offers to throw the edits away.
        assert!(!pi.offers_newest().await, "{way}");
        pi.rewind([Answer::Pick("turn 5"), Answer::Dismiss]).await;
        assert_eq!(pi.options(0), ["Chat only"], "{way}");

        let mut pi = pi.restart("one").await;
        pi.start("startup").await;
        pi.files_only("turn 3").await;
        pi.files_only("turn 1").await;
        assert_eq!(pi.read("notes"), None, "{way}");
        pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
        let files = (pi.a(), pi.read("notes"));
        assert_eq!(
            files,
            ("by hand".to_owned(), Some("by hand".to_owned())),
            "{way}"
        );

        // And once more.
        pi.write("a", "more by hand");
        pi.files_only("turn 2").await;
        pi.files_only("turn 1").await;
        pi.files_only("turn 5").await;
        assert_eq!(pi.a(), "more by hand", "{way}");
        pi.finish().await;
    }
}

/// An edit between two restores that lead away is not one of the newest state.
#[tokio::test]
async fn edits_of_older_files_do_not_replace_them() {
    let mut pi = six_turns(|_| {}).await;
    pi.files_only("turn 3").await;
    pi.write("a", "an edit of older files");
    pi.files_only("turn 1").await;
    pi.rewind([Answer::Pick(NEWEST), Answer::Yes]).await;
    assert_eq!(pi.a(), "4");
    pi.finish().await;
}
