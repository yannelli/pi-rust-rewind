//! Moves in the session tree, resumes, forks, and clones.

use super::*;

fn with_config(config: Value) -> impl FnOnce(&mut Pi) {
    move |pi| write(&pi.agent().join("ext/rewind.json"), &config.to_string())
}

/// Two turns that write `two` and `three` to `a`.
async fn two_turns(config: Value) -> (Pi, String, String) {
    let mut pi = Pi::with(with_config(config)).await;
    pi.write("a", "one");
    pi.start("startup").await;
    let first = pi.turn("first", |pi| pi.write("a", "two")).await;
    let second = pi.turn("second", |pi| pi.write("a", "three")).await;
    (pi, first, second)
}

fn mode(mode: &str) -> Value {
    json!({ "rewind": { "restoreOnTree": mode } })
}

#[tokio::test]
async fn a_move_in_the_tree_asks_first() {
    let (mut pi, first, second) = two_turns(json!({})).await;
    let last_answer = pi.entries[pi.entries.len() - 2]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    pi.answers.push_back(Answer::No);
    pi.navigate(&first).await;
    assert_eq!(pi.read("a").as_deref(), Some("three"));
    let expected = (
        "Restore the files too?".to_owned(),
        vec!["1 changed. /rewind can undo it.".into()],
    );
    assert_eq!(pi.dialogs, [expected]);
    pi.answers.push_back(Answer::Yes);
    pi.navigate(&second).await;
    assert_eq!(pi.read("a").as_deref(), Some("two"));
    // The end of the branch, by an answer that has its checkpoint behind it.
    pi.answers.push_back(Answer::Yes);
    pi.navigate(&last_answer).await;
    assert_eq!(pi.read("a").as_deref(), Some("three"));
    // The files match, so there is no question.
    pi.navigate(&last_answer).await;
    assert_eq!(pi.dialogs.len(), 3);
    pi.finish().await;
}

#[tokio::test]
async fn a_move_in_the_tree_always_or_never_restores() {
    let (mut pi, first, _) = two_turns(mode("always")).await;
    pi.navigate(&first).await;
    assert_eq!(pi.read("a").as_deref(), Some("one"));
    assert_eq!(
        pi.last_notice(),
        "Files restored: 1 changed. /rewind can undo it."
    );
    pi.finish().await;

    let (mut pi, first, _) = two_turns(mode("never")).await;
    pi.navigate(&first).await;
    assert_eq!(
        (pi.read("a").as_deref(), pi.notices.len()),
        (Some("three"), 0)
    );
    pi.finish().await;

    let (mut pi, first, _) = two_turns(json!({})).await;
    pi.has_ui = false;
    pi.navigate(&first).await;
    assert_eq!(pi.read("a").as_deref(), Some("three"));
    pi.finish().await;
}

#[tokio::test]
async fn a_move_with_a_summary_leaves_the_files() {
    let (mut pi, first, _) = two_turns(mode("always")).await;
    let preparation = json!({ "preparation": { "targetId": first } });
    pi.event("session_before_tree", preparation).await;
    let event = json!({ "newLeafId": "x", "summaryEntry": { "id": "x" } });
    pi.event("session_tree", event).await;
    assert_eq!(pi.read("a").as_deref(), Some("three"));
    pi.finish().await;
}

#[tokio::test]
async fn a_resume_restores_the_end_of_the_branch_when_it_is_on() {
    for (on, expected) in [(true, "three"), (false, "elsewhere")] {
        let config = json!({ "checkpoint": { "restoreOnResume": on } });
        let (pi, ..) = two_turns(config).await;
        pi.write("a", "elsewhere");
        let mut pi = pi.restart("one").await;
        pi.start("startup").await;
        assert_eq!(
            pi.read("a").as_deref(),
            Some("elsewhere"),
            "only a resume restores"
        );
        let mut pi = pi.restart("one").await;
        pi.start("resume").await;
        assert_eq!(pi.read("a").as_deref(), Some(expected));
        assert_eq!(pi.notices.len(), usize::from(on));
        pi.finish().await;
    }
}

#[tokio::test]
async fn a_fork_restores_the_files_at_its_message_when_it_is_on() {
    for (on, expected) in [(true, "two"), (false, "three")] {
        let config = json!({ "checkpoint": { "restoreOnFork": on, "restoreOnClone": !on } });
        let (pi, _, second) = two_turns(config).await;
        let mut pi = pi.fork(&second, "before").await;
        assert_eq!(pi.read("a").as_deref(), Some(expected));
        let forks = pi.store().join("forks");
        assert_eq!(
            std::fs::read_dir(forks).unwrap().count(),
            0,
            "the note is gone"
        );
        // The fork can go back further.
        pi.rewind([Answer::Pick("first"), Answer::Pick("Files only")])
            .await;
        assert_eq!(pi.read("a").as_deref(), Some("one"));
        pi.finish().await;
    }
}

#[tokio::test]
async fn a_clone_restores_the_end_of_the_copy_when_it_is_on() {
    for (on, expected) in [(true, "two"), (false, "three")] {
        let config = json!({ "checkpoint": { "restoreOnClone": on } });
        let (pi, _, second) = two_turns(config).await;
        let entry = pi
            .entries
            .iter()
            .find(|entry| entry["id"] == second.as_str())
            .unwrap();
        let end_of_first = entry["parentId"].as_str().unwrap().to_owned();
        let pi = pi.fork(&end_of_first, "at").await;
        assert_eq!(pi.read("a").as_deref(), Some(expected));
        pi.finish().await;
    }
}

/// The list of a session names all its checkpoints, also those from another session file.
#[tokio::test]
async fn copied_sessions_keep_their_checkpoints() {
    use crate::engine::sessions::{SessionKey, SessionList};
    let (pi, ..) = two_turns(json!({})).await;
    let mut pi = pi.restart("copied-by-hand").await;
    pi.start("startup").await;
    let file = pi.session_file("copied-by-hand");
    let key = SessionKey::new(file.to_str(), "");
    let list = pi.store().join(format!("sessions/{}.json", key.name()));
    for _ in 0..50 {
        pi.tool("read").await;
        if list.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let list: SessionList = serde_json::from_slice(&std::fs::read(list).unwrap()).unwrap();
    assert_eq!(list.snapshots.len(), 3);
    pi.finish().await;
}
