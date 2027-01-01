//! When snapshots happen, and what a turn records.

use std::fs;
use std::time::{Duration, Instant};

use super::*;
use crate::engine::id::ObjectId;
use crate::engine::node::Item;
use crate::engine::path::RelPath;
use crate::engine::rules::Coverage;
use crate::engine::store::Store;
use crate::engine::{Engine, SavedTree, scans_dir};

fn budget(seconds: f64) -> impl FnOnce(&mut Pi) {
    move |pi| {
        let config = json!({ "checkpoint": { "stageBudgetSeconds": seconds } });
        write(&pi.agent().join("ext/rewind.json"), &config.to_string());
    }
}

fn objects(pi: &Pi) -> usize {
    let work = pi.path("").canonicalize().unwrap();
    let engine = Engine::open(&pi.store(), &work, &Coverage::default()).unwrap();
    engine.store.ids().unwrap().len()
}

#[tokio::test]
async fn a_turn_records_what_changed() {
    let mut pi = Pi::new().await;
    for file in ["a", "b", "c", "d", "e", "gone"] {
        pi.write(file, "one");
    }
    pi.start("startup").await;
    let user = pi
        .turn("change things", |pi| {
            for file in ["a", "b", "c", "d", "e"] {
                pi.write(file, "two");
            }
            pi.write("src/new.rs", "new");
            fs::remove_file(pi.path("gone")).unwrap();
        })
        .await;
    let turns = pi.turns();
    assert_eq!(turns.len(), 1);
    let turn = &turns[0];
    assert_eq!(
        (&turn["v"], &turn["userEntryId"]),
        (&json!(1), &json!(user))
    );
    let counts = ["changed", "created", "deleted"].map(|key| turn[key].as_u64().unwrap());
    assert_eq!(counts, [5, 1, 1]);
    assert_eq!(turn["files"], json!(["a", "b", "c", "d", "e"]));
    assert!(turn["before"].is_string() && turn["before"] != turn["after"]);
    assert_eq!(pi.notices, []);
    pi.finish().await;
}

#[tokio::test]
async fn a_turn_without_changing_tools_costs_nothing() {
    let mut pi = Pi::new().await;
    pi.start("startup").await;
    pi.turn("warm up", |_| {}).await;
    let (before, reads) = (objects(&pi), pi.branch_reads);
    pi.write("by-the-user", "edit");
    pi.event("agent_start", json!({})).await;
    pi.say("hello");
    for tool in ["read", "grep", "find", "ls"] {
        pi.tool(tool).await;
    }
    pi.event("agent_end", json!({ "messages": [] })).await;
    assert_eq!((objects(&pi), pi.branch_reads), (before, reads));
    assert_eq!(pi.turns(), Vec::<Value>::new());
    pi.finish().await;
}

#[tokio::test]
async fn a_turn_whose_tools_change_nothing_leaves_no_entry() {
    let mut pi = Pi::new().await;
    pi.write(".gitignore", "*.log\n");
    pi.write("a", "one");
    pi.start("startup").await;
    pi.turn("look", |_| {}).await;
    pi.turn("log", |pi| pi.write("x.log", "ignored")).await;
    assert_eq!(pi.turns(), Vec::<Value>::new());
    pi.finish().await;
}

/// The user edits a file between two turns. No turn records that edit.
#[tokio::test]
async fn edits_between_turns_belong_to_no_turn() {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.turn("first", |pi| pi.write("a", "two")).await;
    pi.write("mine", "by the user");
    pi.turn("second", |pi| pi.write("a", "three")).await;
    let turns = pi.turns();
    assert_eq!(turns.len(), 2);
    assert_ne!(turns[0]["after"], turns[1]["before"]);
    assert_eq!(turns[1]["files"], json!(["a"]));
    pi.finish().await;
}

#[tokio::test]
async fn parallel_tool_calls_share_one_snapshot() {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.event("agent_start", json!({})).await;
    pi.say("go");
    let lock = pi.block_snapshots();
    let mut calls = Vec::new();
    for tool in ["bash", "write", "edit", "mcp__x__y"] {
        calls.push(pi.send_event("tool_call", tool_event(tool)).await);
    }
    let read = pi.send_event("tool_call", tool_event("read")).await;
    pi.wait(read).await;
    assert!(calls.iter().all(|call| !pi.has_reply(*call)));
    drop(lock);
    for call in calls {
        pi.wait(call).await;
    }
    pi.write("a", "two");
    pi.event("agent_end", json!({ "messages": [] })).await;
    assert_eq!(pi.turns().len(), 1);
    let list = fs::read_dir(pi.store().join("sessions")).unwrap();
    let list = list.map(|file| file.unwrap().path());
    let list = list.filter(|file| file.extension().is_some_and(|e| e == "json"));
    let lists: Vec<Value> = list
        .map(|file| serde_json::from_slice(&fs::read(file).unwrap()).unwrap())
        .collect();
    assert_eq!(lists.len(), 1);
    assert_eq!(lists[0]["snapshots"].as_array().unwrap().len(), 2);
    pi.finish().await;
}

// Only the waits behind the test lock should spend the budget. Tokio does not
// auto-advance paused time while a blocking scan is running.
async fn within_budget<F: Future>(work: F) -> F::Output {
    tokio::time::pause();
    let result = work.await;
    tokio::time::resume();
    result
}

async fn check_recovery(mut pi: Pi, text: &str) {
    let user = within_budget(pi.turn(text, |pi| pi.write("a", "four"))).await;
    let turns = pi.turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0]["userEntryId"], json!(user));
    assert_eq!(pi.notices.len(), 1, "{:?}", pi.notices);
    pi.finish().await;
}

#[tokio::test]
async fn the_budget_ends_a_wait_with_one_notice() {
    let mut pi = Pi::with(budget(0.2)).await;
    pi.write("a", "one");
    pi.start("startup").await;
    let lock = pi.block_snapshots();
    let started = Instant::now();
    pi.turn("slow", |pi| pi.write("a", "two")).await;
    let waited = started.elapsed();
    assert!(
        waited >= Duration::from_millis(200) && waited < Duration::from_secs(3),
        "{waited:?}"
    );
    pi.turn("slow again", |pi| pi.write("a", "three")).await;
    assert_eq!(pi.turns(), Vec::<Value>::new());
    assert_eq!(pi.notices.len(), 1, "{:?}", pi.notices);
    assert!(
        pi.last_notice().contains("longer than 0.2 s"),
        "{}",
        pi.last_notice()
    );
    drop(lock);
    check_recovery(pi, "quick").await;
}

/// `after` takes longer than the budget, and is done before the next tool runs.
#[tokio::test]
async fn a_late_end_of_a_turn_still_counts() {
    let mut pi = Pi::with(budget(0.4)).await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.event("agent_start", json!({})).await;
    let first = pi.say("first");
    within_budget(pi.tool("bash")).await;
    pi.write("a", "two");
    let lock = pi.block_snapshots();
    pi.event("agent_end", json!({ "messages": [] })).await;
    assert_eq!(pi.turns(), Vec::<Value>::new());
    pi.event("agent_start", json!({})).await;
    let second = pi.say("second");
    let call = pi.send_event("tool_call", tool_event("bash")).await;
    pi.tool("read").await;
    assert!(!pi.has_reply(call));
    drop(lock);
    within_budget(async {
        pi.wait(call).await;
        pi.write("a", "three");
        pi.event("agent_end", json!({ "messages": [] })).await;
    })
    .await;
    let turns = pi.turns();
    let users: Vec<&Value> = turns.iter().map(|turn| &turn["userEntryId"]).collect();
    assert_eq!(users, [&json!(first), &json!(second)]);
    assert_eq!(turns[0]["after"], turns[1]["before"]);
    pi.finish().await;
}

/// `after` is not done when the next tool has to run. Both turns have no checkpoint, so none
/// records an edit of the other.
#[tokio::test]
async fn an_end_that_is_too_late_drops_the_turn() {
    let mut pi = Pi::with(budget(0.2)).await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.event("agent_start", json!({})).await;
    pi.say("first");
    within_budget(pi.tool("bash")).await;
    pi.write("a", "two");
    let lock = pi.block_snapshots();
    pi.event("agent_end", json!({ "messages": [] })).await;
    pi.turn("second", |pi| pi.write("a", "three")).await;
    assert_eq!(pi.turns(), Vec::<Value>::new());
    drop(lock);
    check_recovery(pi, "third").await;
}

#[tokio::test]
async fn shutdown_saves_the_last_scan_after_a_burst_of_edits() {
    let mut pi = Pi::new().await;
    pi.write("a", "zero");
    pi.start("startup").await;
    for content in ["one", "two", "three"] {
        pi.turn(content, |pi| pi.write("a", content)).await;
    }
    let turns = pi.turns();
    assert_eq!(turns.len(), 3);
    pi.event("session_shutdown", json!({ "reason": "quit" }))
        .await;
    let work = pi.path("").canonicalize().unwrap();
    let cache = scans_dir(&pi.store()).join(workspace::key(&work));
    let store = Store::open(pi.store()).unwrap();
    let (tree, _) = SavedTree::load_from(&cache, &work, &store).unwrap();
    let root = &tree.dirs[&RelPath::default()];
    assert_eq!(turns[2]["after"], json!(root.node));
    let Item::File { id, .. } = root.get(b"a").unwrap().item else {
        panic!("the saved scan must contain a regular file a");
    };
    assert_eq!(id, ObjectId::of(b"three"));
    assert_eq!(store.read(&id).unwrap(), b"three");
    pi.finish().await;
}

/// A run that ends with an abort sends `agent_end` like any other. A run that pi cuts off at
/// its exit does not.
#[tokio::test]
async fn a_run_that_was_cut_off_is_recorded_at_shutdown() {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.event("agent_start", json!({})).await;
    let user = pi.say("go");
    pi.tool("bash").await;
    pi.write("a", "two");
    pi.event("session_shutdown", json!({ "reason": "quit" }))
        .await;
    let turns = pi.turns();
    assert_eq!((turns.len(), &turns[0]["userEntryId"]), (1, &json!(user)));
    pi.finish().await;
}

/// pi delivers a message during the run. The files at both messages can be restored.
#[tokio::test]
async fn a_message_during_a_run_starts_a_turn() {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.event("agent_start", json!({})).await;
    let first = pi.say("first");
    pi.tool("bash").await;
    pi.write("a", "two");
    let steer = json!({ "text": "second", "source": "rpc", "streamingBehavior": "steer" });
    pi.event("input", steer).await;
    pi.tool("bash").await;
    pi.write("b", "still the first turn");
    let second = pi.say("second");
    pi.tool("bash").await;
    pi.write("a", "three");
    pi.tool("bash").await;
    pi.event("agent_end", json!({ "messages": [] })).await;
    let mut turns = pi.turns();
    turns.sort_by_key(|turn| turn["userEntryId"] != json!(first));
    let users: Vec<&Value> = turns.iter().map(|turn| &turn["userEntryId"]).collect();
    assert_eq!(users, [&json!(first), &json!(second)]);
    assert_eq!(turns[0]["after"], turns[1]["before"]);
    assert_eq!(
        (&turns[0]["files"], &turns[1]["files"]),
        (&json!(["a", "b"]), &json!(["a"]))
    );
    pi.rewind([Answer::Pick("second"), Answer::Pick("Files only")])
        .await;
    assert_eq!(pi.read("a").as_deref(), Some("two"));
    assert_eq!(pi.read("b").as_deref(), Some("still the first turn"));
    pi.finish().await;
}

/// The message arrives, but no tool changes a file after it.
#[tokio::test]
async fn a_message_at_the_end_of_a_run_does_not_take_its_changes() {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.event("agent_start", json!({})).await;
    let first = pi.say("first");
    pi.tool("bash").await;
    pi.write("a", "two");
    pi.event(
        "input",
        json!({ "text": "x", "streamingBehavior": "followUp" }),
    )
    .await;
    pi.say("second");
    pi.tool("read").await;
    pi.event("agent_end", json!({ "messages": [] })).await;
    let turns = pi.turns();
    assert_eq!((turns.len(), &turns[0]["userEntryId"]), (1, &json!(first)));
    pi.finish().await;
}

#[tokio::test]
async fn a_store_that_cannot_be_written_gives_one_notice() {
    let mut pi = Pi::with(|pi| write(&pi.agent().join("ext/rewind/store"), "a file")).await;
    pi.write("a", "one");
    pi.start("startup").await;
    pi.turn("first", |pi| pi.write("a", "two")).await;
    pi.turn("second", |pi| pi.write("a", "three")).await;
    assert_eq!(
        (pi.turns().len(), pi.notices.len()),
        (0, 1),
        "{:?}",
        pi.notices
    );
    assert!(pi.last_notice().contains("the store cannot be opened"));
    pi.rewind([Answer::Pick("first"), Answer::Pick("Chat only")])
        .await;
    assert_eq!(pi.read("a").as_deref(), Some("three"));
    pi.finish().await;
}
