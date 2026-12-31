use super::*;
use serde_json::json;

fn user(id: &str, parent: &str) -> Value {
    json!({ "type": "message", "id": id, "parentId": parent,
        "message": { "role": "user", "content": [{ "type": "text", "text": id }], "timestamp": 5 } })
}

fn answer(id: &str, parent: &str) -> Value {
    json!({ "type": "message", "id": id, "parentId": parent, "message": { "role": "assistant" } })
}

fn turn(id: &str, parent: &str, user: &str, before: &str, after: &str) -> Value {
    let hash = |text: &str| ObjectId::of(text.as_bytes());
    json!({ "type": "custom", "id": id, "parentId": parent, "customType": "rewind-turn", "data": {
        "v": 1, "userEntryId": user, "before": hash(before), "after": hash(after),
        "changed": 1, "created": 0, "deleted": 0, "files": ["a"], "new": true } })
}

fn snapshot(text: &str) -> Source {
    Source::Snapshot(ObjectId::of(text.as_bytes()))
}

#[test]
fn files_at_a_message_come_from_the_first_run_at_or_after_it() {
    let history = History::new(&[
        user("u1", ""),
        answer("a1", "u1"),
        user("u2", "a1"),
        turn("c2", "u2", "u2", "A", "B"),
        turn("c2b", "c2", "u2", "B", "C"),
        user("u3", "c2b"),
    ]);
    let branch = history.branch_to("u3");
    assert_eq!(branch.files_at("u1"), Some(&snapshot("A")));
    assert_eq!(branch.files_at("u2"), Some(&snapshot("A")));
    assert_eq!(branch.files_at("u3"), None);
    assert_eq!(branch.files_at_end(), Some(&snapshot("C")));
    assert_eq!(history.branch_to("a1").files_at_end(), None);
    assert_eq!(history.branch_to("c2").files_at_end(), Some(&snapshot("B")));
    assert_eq!(history.branch_through("u1").user_messages().count(), 3);
}

/// The user went back to the answer `a1`, so `c1` is not on the new branch.
#[test]
fn a_checkpoint_counts_also_beside_the_branch() {
    let history = History::new(&[
        user("u1", ""),
        answer("a1", "u1"),
        turn("c1", "a1", "u1", "A", "B"),
        user("u2", "a1"),
    ]);
    let branch = history.branch_to("u2");
    assert_eq!(branch.files_at("u1"), Some(&snapshot("A")));
    assert_eq!(branch.files_at_end(), Some(&snapshot("B")));
}

#[test]
fn old_new_and_unknown_entries() {
    let mut newer = turn("c1", "u1", "u1", "A", "B");
    newer["data"]["v"] = json!(2);
    let old = json!({ "type": "custom", "id": "c2", "parentId": "c1", "customType": "pi-checkpoint",
        "data": { "v": 2, "kind": "checkpoint", "userEntryId": "u1", "beforeCommit": "aa",
            "afterCommit": null, "prompt": "x", "fileCount": 7,
            "fileChanges": [{ "path": "x", "added": 1, "removed": 0 }] } });
    let mut other = old.clone();
    other["data"]["kind"] = json!("something");
    let history = History::new(&[user("u1", ""), newer, other, old]);
    let branch = history.branch_to("c2");
    assert_eq!(branch.files_at("u1"), Some(&Source::Commit("aa".into())));
    assert_eq!(branch.files_at_end(), None);
    let checkpoints = branch.checkpoints("u1");
    assert_eq!((checkpoints.len(), checkpoints[0].count), (1, 7));
    assert_eq!(checkpoints[0].files, ["x"]);
}

#[test]
fn files_below_use_the_first_eligible_message_across_forks() {
    let old = |id: &str, user: &str, before: Option<&str>| {
        json!({ "type": "custom", "id": id, "parentId": user, "customType": "pi-checkpoint",
            "data": { "v": 2, "kind": "checkpoint", "userEntryId": user, "beforeCommit": before } })
    };
    let history = History::new(&[
        user("question", ""),
        user("missing", "question"),
        old("old1", "missing", None),
        turn("retry", "old1", "missing", "retry", "after"),
        user("first", "retry"),
        old("old2", "first", Some("original")),
        user("later", "question"),
        turn("c", "later", "later", "later", "after"),
        user("current", "question"),
    ]);
    let newest = Newest::new(ObjectId::of(b"latest"), 5);
    let branch = history.branch_to("current");
    assert_eq!(
        branch.files_or_newest("question", Some(&newest)),
        Some(Source::Commit("original".into()))
    );
    assert_eq!(
        branch.files_or_newest("current", Some(&newest)),
        Some(snapshot("latest"))
    );
}

#[test]
fn a_loop_in_the_entries_ends() {
    let history = History::new(&[user("u1", "u2"), user("u2", "u1")]);
    assert!(history.branch_to("u1").user_messages().count() <= 2);
}
