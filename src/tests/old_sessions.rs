//! Sessions with checkpoints of the old releases.

use std::process::Command;

use super::*;
use crate::legacy::repositories_dir;

/// Commits the workspace to the bare repository of a session, as the old releases did.
fn commit(pi: &Pi, session: &str) -> String {
    let repository = repositories_dir(&pi.agent()).join(session).join(".git");
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", pi.agent().join("no-such-config"))
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(["-c", "core.autocrlf=false", "--git-dir"])
            .arg(&repository)
            .arg("--work-tree")
            .arg(pi.path(""))
            .args(args)
            .current_dir(pi.path(""))
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{args:?}: {text}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    if !repository.exists() {
        std::fs::create_dir_all(&repository).unwrap();
        let init = Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&repository)
            .status();
        assert!(init.unwrap().success());
    }
    git(&["add", "-A"]);
    git(&["commit", "-q", "--allow-empty", "-m", "x"]);
    git(&["rev-parse", "HEAD"])
}

/// A turn of an old release, whose commits go to the repository of `session`.
fn old_turn(pi: &mut Pi, session: &str, text: &str, work: impl FnOnce(&Pi)) {
    let before = commit(pi, session);
    let user = pi.say(text);
    pi.answer();
    work(pi);
    let after = commit(pi, session);
    let data = json!({
        "v": 2, "kind": "checkpoint", "userEntryId": user, "beforeCommit": before,
        "afterCommit": after, "prompt": text, "fileCount": 1,
        "fileChanges": [{ "path": "a", "added": 1, "removed": 1 }], "createdAt": 5
    });
    pi.add(json!({ "type": "custom", "customType": "pi-checkpoint", "data": data }));
}

async fn old_session() -> Pi {
    let mut pi = Pi::new().await;
    pi.write("a", "one");
    old_turn(&mut pi, "one", "old turn", |pi| pi.write("a", "two"));
    pi
}

#[tokio::test]
async fn old_and_new_checkpoints_work_together() {
    let mut pi = old_session().await;
    pi.start("startup").await;
    pi.turn("new turn", |pi| {
        pi.write("a", "three");
        pi.write("b", "new");
    })
    .await;
    pi.rewind([
        Answer::Pick("new turn"),
        Answer::Pick("Files only (1 changed, 1 deleted)"),
    ])
    .await;
    assert_eq!(pi.read("a").as_deref(), Some("two"));
    pi.write("unrelated", "x");
    pi.rewind([
        Answer::Pick("old turn"),
        Answer::Pick("Files and chat (1 changed, 1 deleted)"),
    ])
    .await;
    assert!(
        pi.dialogs[2].1[2].ends_with(", 1 file: a)"),
        "{:?}",
        pi.dialogs[2]
    );
    assert_eq!(
        (pi.read("a").as_deref(), pi.read("unrelated")),
        (Some("one"), None)
    );
    pi.rewind([Answer::Pick("Undo the last file restore"), Answer::Yes])
        .await;
    assert_eq!(pi.read("unrelated").as_deref(), Some("x"));
    pi.finish().await;
}

#[tokio::test]
async fn without_the_repository_only_the_chat_goes_back() {
    let mut pi = old_session().await;
    std::fs::remove_dir_all(repositories_dir(&pi.agent())).unwrap();
    pi.start("startup").await;
    pi.rewind([Answer::Pick("old turn"), Answer::Pick("Chat only")])
        .await;
    assert_eq!(pi.options(0), ["Chat only"]);
    let title = &pi.dialogs.last().unwrap().0;
    assert!(
        title.contains("the repository of this session is gone"),
        "{title}"
    );
    assert_eq!(pi.read("a").as_deref(), Some("two"));
    pi.finish().await;
}

#[tokio::test]
async fn a_fork_reads_the_repository_of_its_parent() {
    let mut pi = old_session().await;
    pi.start("startup").await;
    let entry = pi.leaf.clone().unwrap();
    let mut pi = pi.fork(&entry, "at").await;
    pi.rewind([Answer::Pick("old turn"), Answer::Pick("Files only")])
        .await;
    assert_eq!(pi.read("a").as_deref(), Some("one"));
    pi.finish().await;
}

#[tokio::test]
async fn old_checkpoints_restore_on_resume_and_in_the_tree() {
    let mut pi = old_session().await;
    let on = json!({ "rewind": { "restoreOnTree": "always" },
        "checkpoint": { "restoreOnResume": true } });
    write(&pi.agent().join("ext/rewind.json"), &on.to_string());
    pi.write("a", "elsewhere");
    pi.start("resume").await;
    assert_eq!(pi.read("a").as_deref(), Some("two"));
    let user = pi.entries[0]["id"].as_str().unwrap().to_owned();
    pi.navigate(&user).await;
    assert_eq!(pi.read("a").as_deref(), Some("one"));
    pi.finish().await;
}
