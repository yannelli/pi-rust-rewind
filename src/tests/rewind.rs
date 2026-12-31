//! The `/rewind` command.

use std::fs;

use super::*;

/// Two turns: `first` changes `a`, `second` creates `b` and deletes `old`.
async fn two_turns() -> (Pi, String, String) {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    pi.write("old", "old");
    pi.start("startup").await;
    let first = pi.turn("first\nmore text", |pi| pi.write("a", "two")).await;
    let second = pi
        .turn("second", |pi| {
            pi.write("b", "new");
            fs::remove_file(pi.path("old")).unwrap();
        })
        .await;
    (pi, first, second)
}

#[tokio::test]
async fn files_and_chat_go_back_to_a_message() {
    let (mut pi, first, _) = two_turns().await;
    pi.rewind([Answer::Pick("first"), Answer::Pick("Files and chat")])
        .await;
    assert_eq!(pi.read("a").as_deref(), Some("one"));
    assert_eq!(
        (pi.read("b"), pi.read("old").as_deref()),
        (None, Some("old"))
    );
    assert_eq!(
        pi.leaf,
        pi.entries[0]["parentId"].as_str().map(str::to_owned)
    );
    assert_eq!(pi.entries[0]["id"], first);
    assert_eq!(pi.editor.as_deref(), Some("first\nmore text"));

    let (title, options) = &pi.dialogs[0];
    assert_eq!(title, "Go back to the moment before which message?");
    let is_second =
        options[0].starts_with("second (") && options[0].ends_with(", 2 files: b, old)");
    assert!(
        is_second && options[1].ends_with(", 1 file: a)"),
        "{options:?}"
    );
    let counts = "1 changed, 1 created, 1 deleted";
    let expected = [
        format!("Files and chat ({counts})"),
        format!("Files only ({counts})"),
        "Chat only".to_owned(),
    ];
    assert_eq!(pi.dialogs[1].1, expected);
    // The move in the tree asks no second question.
    assert_eq!((pi.dialogs.len(), pi.notices.len()), (2, 1));
    let text = format!("Files restored: {counts}. /rewind can undo it.");
    assert_eq!(pi.last_notice(), text);
    pi.finish().await;
}

#[tokio::test]
async fn only_files_only_chat_or_nothing() {
    let (mut pi, ..) = two_turns().await;
    let leaf = pi.leaf.clone();
    pi.rewind([Answer::Dismiss]).await;
    pi.rewind([Answer::Pick("second"), Answer::Dismiss]).await;
    assert_eq!((pi.read("b").as_deref(), &pi.leaf), (Some("new"), &leaf));

    pi.rewind([Answer::Pick("second"), Answer::Pick("Files only")])
        .await;
    assert_eq!((pi.read("b"), pi.read("a").as_deref()), (None, Some("two")));
    assert_eq!((&pi.leaf, &pi.editor), (&leaf, &None));

    pi.rewind([Answer::Pick("second"), Answer::Pick("Chat only")])
        .await;
    assert_eq!(
        pi.dialogs.last().unwrap().0,
        "What should go back? The files already match."
    );
    assert_eq!(pi.options(0), ["Chat only"]);
    assert_eq!(pi.editor.as_deref(), Some("second"));
    assert_ne!(pi.leaf, leaf);
    pi.finish().await;
}

#[tokio::test]
async fn the_last_restore_can_be_undone_and_redone() {
    let (mut pi, ..) = two_turns().await;
    pi.write("mine", "by the user");
    pi.rewind([Answer::Pick("first"), Answer::Pick("Files only")])
        .await;
    assert_eq!(
        (pi.read("mine"), pi.read("a").as_deref()),
        (None, Some("one"))
    );
    let mut pi = pi.restart("one").await;
    pi.start("startup").await;
    let undo = || Answer::Pick("Undo the last file restore (just now)");
    pi.rewind([undo(), Answer::No]).await;
    assert_eq!(pi.read("mine"), None);
    let counts = "1 changed, 2 created, 1 deleted.";
    assert_eq!(pi.dialogs.last().unwrap().1, [counts]);
    pi.rewind([undo(), Answer::Yes]).await;
    assert_eq!(pi.read("mine").as_deref(), Some("by the user"));
    assert_eq!(
        (pi.read("a").as_deref(), pi.read("old")),
        (Some("two"), None)
    );
    pi.rewind([undo(), Answer::Yes]).await;
    assert_eq!(
        (pi.read("mine"), pi.read("a").as_deref()),
        (None, Some("one"))
    );
    pi.write("a", "by the user");
    pi.rewind([undo(), Answer::Yes]).await;
    pi.rewind([undo(), Answer::Yes]).await;
    assert_eq!(pi.read("a").as_deref(), Some("by the user"));
    pi.finish().await;
}

#[tokio::test]
async fn a_message_after_the_last_change_offers_only_the_chat() {
    let (mut pi, ..) = two_turns().await;
    pi.turn("third", |_| {}).await;
    pi.rewind([Answer::Pick("third"), Answer::Pick("Chat only")])
        .await;
    assert_eq!(pi.options(0), ["Chat only"]);
    assert!(
        pi.dialogs[1]
            .0
            .contains("No checkpoint since then has file changes")
    );
    assert_eq!(pi.read("b").as_deref(), Some("new"));
    pi.finish().await;
}

#[tokio::test]
async fn equal_messages_are_different_options() {
    let mut pi = Pi::new().await;
    pi.write("a", "0");
    pi.start("startup").await;
    pi.turn("again\none", |pi| pi.write("a", "1")).await;
    let after_first = pi.leaf.clone();
    pi.turn("again\ntwo", |pi| pi.write("a", "2")).await;
    pi.turn("again\nthree", |pi| pi.write("a", "3")).await;

    const FIRST: &str = "again (just now, 1 file: a)";
    const SECOND: &str = "again (just now, 1 file: a) #2";
    const THIRD: &str = "again (just now, 1 file: a) #3";
    pi.rewind([Answer::Pick(THIRD), Answer::Pick("Files only")])
        .await;
    assert_eq!(pi.options(1), [FIRST, SECOND, THIRD]);
    assert_eq!(pi.read("a").as_deref(), Some("0"));

    pi.rewind([Answer::Pick(SECOND), Answer::Pick("Files and chat")])
        .await;
    assert!(pi.options(1)[0].starts_with("Undo the last file restore"));
    assert_eq!(pi.read("a").as_deref(), Some("1"));
    assert_eq!(pi.leaf, after_first);
    assert_eq!(pi.editor.as_deref(), Some("again\ntwo"));
    pi.finish().await;
}

#[tokio::test]
async fn a_failed_restore_changes_the_chat_only_on_request() {
    for (answer, moves) in [(Answer::No, false), (Answer::Yes, true)] {
        let (mut pi, ..) = two_turns().await;
        let leaf = pi.leaf.clone();
        let objects = pi.store().join("objects");
        let old = crate::engine::id::ObjectId::of(b"old").to_string();
        fs::write(objects.join(&old[..2]).join(&old[2..]), "bad").unwrap();
        pi.rewind([
            Answer::Pick("first"),
            Answer::Pick("Files and chat"),
            answer,
        ])
        .await;
        assert_eq!(pi.read("a").as_deref(), Some("two"));
        let (kind, text) = pi.notices.last().unwrap();
        assert_eq!(kind, "error");
        assert!(
            text.contains("old: object") && text.contains("No file was changed."),
            "{text}"
        );
        assert_eq!(pi.leaf != leaf, moves);
        pi.finish().await;
    }
}

#[tokio::test]
async fn it_needs_a_user_and_an_idle_agent() {
    let (mut pi, ..) = two_turns().await;
    pi.idle = false;
    pi.rewind([]).await;
    assert!(pi.last_notice().starts_with("The agent is running."));
    pi.idle = true;
    pi.has_ui = false;
    pi.rewind([]).await;
    assert!(
        pi.last_notice()
            .contains("needs a terminal or a client with dialogs")
    );
    assert_eq!(pi.dialogs, []);
    pi.finish().await;

    let mut pi = Pi::new().await;
    pi.start("startup").await;
    pi.rewind([]).await;
    assert_eq!(
        pi.last_notice(),
        "This session has no message to go back to."
    );
    pi.finish().await;
}

/// Leaves a journal as a crash before the first change does.
fn leave_unfinished_restore(pi: &Pi) {
    use crate::engine::journal::{Journal, JournalFiles};
    use crate::engine::plan::{Plan, Target};
    use crate::engine::rules::Coverage;
    use crate::engine::sessions::SessionKey;
    use crate::engine::{Engine, workspace};
    let work = pi.path("").canonicalize().unwrap();
    let coverage = Coverage {
        max_file_bytes: 1 << 20,
        ..Coverage::default()
    };
    let engine = Engine::open(&pi.store(), &work, &coverage).unwrap();
    let key = SessionKey::new(None, "crashed");
    let target = engine.snapshot(&key).unwrap();
    pi.write("a", "two");
    let undo = engine.snapshot(&key).unwrap();
    // `Plan` skips what it does not write to the journal.
    let plan = {
        let from = crate::engine::plan::Content::File {
            id: engine.store.put(b"two").unwrap(),
            mode: crate::engine::node::Mode::Plain,
        };
        let to = crate::engine::plan::Content::File {
            id: engine.store.put(b"one").unwrap(),
            mode: crate::engine::node::Mode::Plain,
        };
        let path = crate::engine::path::RelPath::parse(b"a").unwrap();
        let change = json!({ "path": path, "from": from, "to": to, "stage": "" });
        let plan = json!({ "changes": [change], "createDirs": [], "removeDirs": [] });
        serde_json::from_value::<Plan>(plan).unwrap()
    };
    let _ = Target::from(target);
    let journal = Journal {
        token: "x".to_owned(),
        undo,
        target,
        plan,
        at: 1,
        has_left: false,
        last: None,
        session: None,
        previous: None,
        newest: None,
    };
    let files = JournalFiles::new(&pi.store(), &workspace::key(&work)).unwrap();
    files.write(&journal).unwrap();
}

#[tokio::test]
async fn a_restore_that_a_crash_cut_off_is_offered() {
    let cases = [
        ("Finish the restore", "one", "The restore is finished."),
        ("Undo the restore", "two", "The restore is undone."),
        ("Keep the files", "two", "The files stay as they are."),
    ];
    for (choice, content, notice) in cases {
        let mut pi = Pi::with(|pi| {
            pi.write("a", "one");
            leave_unfinished_restore(pi);
        })
        .await;
        pi.start("startup").await;
        assert!(pi.last_notice().contains("did not finish. Run /rewind"));
        assert_eq!(
            pi.read("a").as_deref(),
            Some("two"),
            "nothing changes on its own"
        );
        pi.rewind([Answer::Dismiss]).await;
        pi.rewind([Answer::Pick(choice)]).await;
        assert_eq!(pi.read("a").as_deref(), Some(content), "{choice}");
        assert_eq!(pi.last_notice(), notice);
        pi.say("next");
        pi.rewind([Answer::Dismiss]).await;
        let first = &pi.options(0)[0];
        let has_undo = first.starts_with("Undo the last file restore");
        // The crash came before the first change, so keeping the files leaves nothing to undo.
        assert_eq!(has_undo, choice == "Finish the restore", "{first}");
        pi.finish().await;
    }
}

/// A file changes while the dialog is open. The user agreed to something else.
#[tokio::test]
async fn a_restore_after_a_late_answer_does_not_take_newer_edits() {
    let (mut pi, ..) = two_turns().await;
    pi.before_answer = Some(Box::new(|pi| {
        if pi.dialogs.len() == 2 {
            pi.write("a", "newer");
        }
    }));
    pi.rewind([Answer::Pick("first"), Answer::Pick("Files only")])
        .await;
    assert_eq!(pi.read("a").as_deref(), Some("newer"));
    let text = pi.last_notice();
    assert!(
        text.contains("The files changed after the question."),
        "{text}"
    );
    pi.finish().await;
}

#[tokio::test]
async fn an_unreadable_record_of_a_restore_can_be_dropped() {
    let mut pi = Pi::with(|pi| {
        pi.write("a", "one");
        leave_unfinished_restore(pi);
        let dir = pi.store().join("restores");
        let files = fs::read_dir(dir).unwrap().map(|file| file.unwrap().path());
        let journal = files.filter(|file| file.extension().is_some_and(|e| e == "json"));
        journal.for_each(|file| fs::write(file, "{").unwrap());
    })
    .await;
    pi.start("startup").await;
    assert!(pi.last_notice().contains("did not finish"));
    pi.rewind([Answer::Pick("Keep the files")]).await;
    assert_eq!(pi.options(0), ["Keep the files as they are now"]);
    pi.turn("go", |pi| pi.write("a", "three")).await;
    pi.rewind([Answer::Pick("go"), Answer::Pick("Files only")])
        .await;
    assert_eq!(pi.read("a").as_deref(), Some("two"));
    pi.finish().await;
}

/// A restore in another process holds the lock until the status shows.
#[tokio::test]
async fn slow_work_shows_a_status() {
    let (mut pi, ..) = two_turns().await;
    pi.until_status = Some(pi.block_snapshots());
    pi.rewind([Answer::Pick("first"), Answer::Dismiss]).await;
    assert!(
        pi.until_status.is_none(),
        "the lock did not block: /rewind compared the files while it was held"
    );
    assert_eq!(pi.statuses, [json!("Reading files…"), Value::Null]);
    pi.finish().await;
}
