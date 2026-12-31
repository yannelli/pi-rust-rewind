//! Settings in all layers, project trust, and malformed files.

use super::*;

#[tokio::test]
async fn later_layers_win() {
    let mut pi = Pi::with(|pi| {
        pi.ayu = json!({ "checkpoint": { "exclude": ["a"], "maxFileMB": 0.00001 } });
        let own = json!({ "checkpoint": { "exclude": ["b"], "include": ["x.log"] } });
        write(&pi.agent().join("ext/rewind.json"), &own.to_string());
        let project = json!({ "checkpoint": { "exclude": ["c"] } });
        pi.write(".pi/ext/rewind.json", &project.to_string());
        pi.write(".gitignore", "*.log\n");
    })
    .await;
    pi.start("startup").await;
    pi.turn("go", |pi| {
        for file in ["a", "b", "c", "x.log", "y.log"] {
            pi.write(file, "small");
        }
        pi.write("big", "more than ten bytes");
    })
    .await;
    assert_eq!(pi.turns()[0]["files"], json!(["a", "b", "x.log"]));
    assert_eq!(pi.notices, []);
    pi.finish().await;
}

#[tokio::test]
async fn an_untrusted_project_cannot_restore_on_its_own() {
    let mut pi = Pi::with(|pi| {
        pi.trusted = false;
        let on = json!({ "rewind": { "restoreOnTree": "always" },
            "checkpoint": { "restoreOnResume": true, "exclude": ["skipped"] } });
        pi.write(".pi/ext/rewind.json", &on.to_string());
        pi.write(".pi/settings.json", &json!({ "ayu": on }).to_string());
        pi.ayu = on;
        pi.write("a", "one");
    })
    .await;
    pi.start("startup").await;
    assert_eq!(pi.notices.len(), 4, "{:?}", pi.notices);
    assert!(
        pi.notices
            .iter()
            .all(|(_, text)| text.contains("you do not trust this project"))
    );
    let first = pi
        .turn("go", |pi| {
            pi.write("a", "two");
            pi.write("skipped", "x");
        })
        .await;
    assert_eq!(pi.turns()[0]["files"], json!(["a"]), "other keys apply");
    pi.answers.push_back(Answer::No);
    pi.navigate(&first).await;
    assert_eq!(
        (pi.dialogs.len(), pi.read("a").as_deref()),
        (1, Some("two"))
    );
    let mut pi = pi.restart("one").await;
    pi.write("a", "three");
    pi.start("resume").await;
    assert_eq!(pi.read("a").as_deref(), Some("three"));
    pi.finish().await;
}

/// The user's own files turn the restores on, and the project is not trusted.
#[tokio::test]
async fn the_users_own_settings_apply_in_an_untrusted_project() {
    for in_settings in [true, false] {
        let mut pi = Pi::with(|pi| {
            pi.trusted = false;
            let on = json!({ "checkpoint": { "restoreOnResume": true } });
            if in_settings {
                write(
                    &pi.agent().join("settings.json"),
                    &json!({ "ayu": on }).to_string(),
                );
                pi.ayu = on;
            } else {
                write(&pi.agent().join("ext/rewind.json"), &on.to_string());
            }
            pi.write("a", "one");
        })
        .await;
        pi.start("startup").await;
        pi.turn("go", |pi| pi.write("a", "two")).await;
        pi.write("a", "three");
        let mut pi = pi.restart("one").await;
        pi.start("resume").await;
        assert_eq!(pi.read("a").as_deref(), Some("two"));
        pi.finish().await;
    }
}

#[tokio::test]
async fn malformed_files_and_values_give_one_warning_each() {
    let mut pi = Pi::with(|pi| {
        pi.ayu = json!("text");
        let wrong = json!({ "checkpoint": { "enabled": "no", "exclude": ["a"] } });
        write(&pi.agent().join("ext/rewind.json"), &wrong.to_string());
        pi.write(".pi/ext/rewind.json", "{ not json");
    })
    .await;
    pi.start("startup").await;
    pi.turn("go", |pi| pi.write("b", "x")).await;
    assert_eq!(pi.turns().len(), 1, "the defaults apply");
    let texts: Vec<&str> = pi.notices.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert!(texts[0].contains("rewind.json is ignored: it is not valid JSON"));
    assert!(texts[1].ends_with("checkpoint.enabled must be true or false."));
    pi.finish().await;
}

#[tokio::test]
async fn checkpoints_can_be_off() {
    for (key, restores) in [("enabled", false), ("autoCheckpoint", true)] {
        let mut pi = Pi::new().await;
        pi.write("a", "one");
        pi.start("startup").await;
        pi.turn("first", |pi| pi.write("a", "two")).await;
        let off = json!({ "checkpoint": { (key): false } });
        write(&pi.agent().join("ext/rewind.json"), &off.to_string());
        let mut pi = pi.restart("one").await;
        pi.start("startup").await;
        pi.turn("second", |pi| pi.write("a", "three")).await;
        assert_eq!(pi.turns().len(), 1);
        let choice = if restores {
            "Files and chat"
        } else {
            "Chat only"
        };
        pi.rewind([Answer::Pick("first"), Answer::Pick(choice)])
            .await;
        let expected = if restores { "one" } else { "three" };
        assert_eq!(pi.read("a").as_deref(), Some(expected), "{key}");
        assert_eq!(pi.editor.as_deref(), Some("first"));
        pi.finish().await;
    }
}
