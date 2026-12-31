use super::*;
use serde_json::json;

fn layer(name: &str, scope: Scope, value: Value) -> Layer {
    Layer {
        name: name.to_owned(),
        value,
        scope,
    }
}

#[test]
fn later_layers_win_for_each_key() {
    let (config, warnings) = merge(&[
        layer(
            "a",
            Scope::Full,
            json!({ "rewind": { "restoreOnTree": "never" },
                "checkpoint": { "exclude": ["a", "b"], "maxFileMB": 1.5, "enabled": false } }),
        ),
        layer(
            "b",
            Scope::Full,
            json!({ "checkpoint": { "exclude": ["c"], "stageBudgetSeconds": 0, "other": 1 } }),
        ),
    ]);
    assert_eq!(warnings, Vec::<String>::new());
    let expected = Config {
        restore_on_tree: TreeMode::Never,
        enabled: false,
        exclude: vec!["c".into()],
        max_file_bytes: 1024 * 1024 * 3 / 2,
        stage_budget: Duration::ZERO,
        ..Config::default()
    };
    assert_eq!(config, expected);
}

#[test]
fn a_wrong_value_gives_one_warning_and_keeps_the_layer_below() {
    let wrong = json!({ "rewind": { "restoreOnTree": "sometimes" }, "checkpoint": {
        "enabled": "yes", "exclude": "x", "include": [1], "maxFileMB": 0,
        "stageBudgetSeconds": -1, "gitTimeoutSeconds": 0, "autoCheckpoint": null } });
    let (config, warnings) = merge(&[
        layer(
            "a",
            Scope::Full,
            json!({ "checkpoint": { "maxFileMB": 2 } }),
        ),
        layer("b", Scope::Full, wrong),
    ]);
    assert_eq!(config.max_file_bytes, 2 * 1024 * 1024);
    assert_eq!(warnings.len(), 8, "{warnings:?}");
    assert!(warnings.contains(&"b: checkpoint.enabled must be true or false".to_owned()));
    for value in [json!(1), json!({ "checkpoint": [] }), json!(null)] {
        assert_eq!(
            merge(&[layer("c", Scope::Full, value)]).0,
            Config::default()
        );
    }
}

#[test]
fn an_untrusted_project_cannot_turn_on_restores() {
    let restores = json!({ "rewind": { "restoreOnTree": "always" }, "checkpoint": {
        "restoreOnResume": true, "restoreOnFork": true, "restoreOnClone": true,
        "maxFileMB": 1 } });
    let (config, warnings) = merge(&[layer("p", Scope::Untrusted, restores.clone())]);
    let expected = Config {
        max_file_bytes: 1024 * 1024,
        ..Config::default()
    };
    assert_eq!((config, warnings.len()), (expected, 4));

    let user = layer("u", Scope::OnlyRestores, restores);
    let off = json!({ "rewind": { "restoreOnTree": "ask" },
        "checkpoint": { "restoreOnFork": false } });
    let (config, warnings) = merge(&[user, layer("p", Scope::Untrusted, off)]);
    assert_eq!(warnings, Vec::<String>::new());
    assert!(config.restore_on_resume && config.restore_on_clone && !config.restore_on_fork);
    assert_eq!(config.restore_on_tree, TreeMode::Ask);
    assert_eq!(config.max_file_bytes, Config::default().max_file_bytes);
}

#[test]
fn unreadable_settings_leave_the_session_directories_unknown() {
    let temp = pi_ext_e2e::TempDir::new().unwrap();
    let (agent, cwd) = (temp.path(), Path::new("/work"));
    let has = |dir: &Path| {
        let dirs = session_dirs(agent, cwd).unwrap();
        dirs.iter().any(|known| known == dir)
    };
    assert!(has(&agent.join("sessions")));
    std::fs::write(agent.join("settings.json"), r#"{ "sessionDir": "mine" }"#).unwrap();
    assert!(has(&agent.join("sessions")) && has(&cwd.join("mine")));
    std::fs::write(agent.join("settings.json"), "{").unwrap();
    assert!(session_dirs(agent, cwd).is_err());
}
