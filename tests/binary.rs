//! The program itself, for what depends on its environment.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use pi_ext_e2e::{TempDir, Value, json};

const PROGRAM: &str = env!("CARGO_BIN_EXE_pi-rust-rewind");

struct Extension {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    root: TempDir,
    entries: Vec<Value>,
    notices: Vec<String>,
    /// The options of the last dialog. The answer is the first one.
    options: Vec<String>,
    titles: Vec<String>,
    next_id: u64,
}

impl Extension {
    fn start(root: TempDir, set: impl FnOnce(&mut Command, &Path)) -> Extension {
        for dir in ["work", "agent", "home"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let mut command = Command::new(PROGRAM);
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("PI_") {
                command.env_remove(name);
            }
        }
        let home = root.path().join("home");
        command.env("HOME", &home).env("USERPROFILE", &home);
        set(&mut command, root.path());
        let pipes = command.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = pipes.spawn().unwrap();
        let mut extension = Extension {
            stdin: child.stdin.take().unwrap(),
            stdout: BufReader::new(child.stdout.take().unwrap()),
            child,
            root,
            entries: Vec::new(),
            notices: Vec::new(),
            options: Vec::new(),
            titles: Vec::new(),
            next_id: 0,
        };
        let agent = extension.root.path().join("agent");
        let params = json!({ "protocolVersion": 1, "piVersion": "0.13.9", "agentDir": agent,
            "cwd": extension.root.path().join("work"), "mode": "rpc", "hasUI": true });
        extension.call("initialize", params);
        extension.event("session_start", json!({ "reason": "startup" }));
        extension
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let mut line = String::new();
            assert!(self.stdout.read_line(&mut line).unwrap() > 0, "it ended");
            let message: Value = serde_json::from_str(&line).unwrap();
            let Some(method) = message["method"].as_str() else {
                assert_eq!((&message["id"], message.get("error")), (&json!(id), None));
                return message["result"].clone();
            };
            let result = self.serve(method, &message["params"]);
            if let Some(id) = message.get("id") {
                self.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
            }
        }
    }

    fn serve(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "session.getEntries" | "session.getBranch" => json!(self.entries),
            "session.appendEntry" => {
                let id = format!("c{}", self.entries.len());
                let mut entry = params.clone();
                entry["type"] = json!("custom");
                self.add(&id, entry);
                Value::Null
            }
            "ui.notify" => {
                self.notices
                    .push(params["message"].as_str().unwrap().to_owned());
                Value::Null
            }
            "ui.select" => {
                let options = params["options"].as_array().unwrap();
                self.options = options
                    .iter()
                    .map(|o| o.as_str().unwrap().to_owned())
                    .collect();
                self.titles
                    .push(params["title"].as_str().unwrap().to_owned());
                options[0].clone()
            }
            "ctx.isIdle" => json!(true),
            _ => Value::Null,
        }
    }

    fn add(&mut self, id: &str, mut entry: Value) {
        entry["id"] = json!(id);
        entry["parentId"] = self
            .entries
            .last()
            .map_or(Value::Null, |last| last["id"].clone());
        self.entries.push(entry);
    }

    fn ctx(&self) -> Value {
        json!({ "cwd": self.root.path().join("work"), "hasUI": true, "sessionId": "s",
            "sessionFile": self.root.path().join("agent/sessions/p/s.jsonl"),
            "isProjectTrusted": true })
    }

    fn event(&mut self, name: &str, mut event: Value) {
        event["type"] = json!(name);
        let params = json!({ "name": name, "event": event, "ctx": self.ctx() });
        self.call("event", params);
    }

    fn turn(&mut self, work: impl FnOnce(&Path)) {
        self.event("agent_start", json!({}));
        let id = format!("u{}", self.entries.len());
        let message = json!({ "role": "user", "content": "do it", "timestamp": 1 });
        self.add(&id, json!({ "type": "message", "message": message }));
        self.event("tool_call", json!({ "toolName": "bash", "input": {} }));
        work(&self.root.path().join("work"));
        self.event("agent_end", json!({ "messages": [] }));
    }

    fn rewind(&mut self) {
        let params = json!({ "name": "rewind", "args": "", "ctx": self.ctx() });
        self.call("command.run", params);
    }

    fn finish(mut self) {
        self.call("shutdown", json!({}));
        drop(self.stdin);
        assert!(self.child.wait().unwrap().success());
    }
}

#[test]
fn a_turn_and_a_rewind() {
    let mut extension = Extension::start(TempDir::new().unwrap(), |_, _| {});
    let file = extension.root.path().join("work/a.txt");
    std::fs::write(&file, "one").unwrap();
    extension.turn(|work| std::fs::write(work.join("a.txt"), "two").unwrap());
    let turn = extension.entries.last().unwrap();
    assert_eq!(
        (&turn["customType"], &turn["data"]["changed"]),
        (&json!("rewind-turn"), &json!(1))
    );
    extension.rewind();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "one");
    extension.finish();
}

/// The home directory holds everything, so it has no checkpoints. The user hears it once.
#[test]
fn the_home_directory_has_no_checkpoints() {
    for home in ["work", "work/home"] {
        let mut extension = Extension::start(TempDir::new().unwrap(), |command, root| {
            std::fs::create_dir_all(root.join(home)).unwrap();
            command
                .env("HOME", root.join(home))
                .env("USERPROFILE", root.join(home));
        });
        for name in ["a", "b"] {
            extension.turn(|work| std::fs::write(work.join(name), "x").unwrap());
        }
        assert_eq!(extension.notices.len(), 1, "{:?}", extension.notices);
        assert!(extension.notices[0].contains("your home directory"));
        assert!(!extension.root.path().join("agent/ext").exists());
        extension.rewind();
        assert_eq!(extension.options, ["Chat only"]);
        extension.finish();
    }
}

#[test]
fn old_checkpoints_without_git() {
    let root = TempDir::new().unwrap();
    let repository = root.path().join("agent/ext/rewind/sessions/s/.git");
    std::fs::create_dir_all(repository).unwrap();
    let mut extension = Extension::start(root, |command, root| {
        command.env("PATH", root.join("empty"));
    });
    let message = json!({ "role": "user", "content": "old", "timestamp": 1 });
    extension.add("u", json!({ "type": "message", "message": message }));
    let commit = "0123456789012345678901234567890123456789";
    let data = json!({ "v": 2, "kind": "checkpoint", "userEntryId": "u", "beforeCommit": commit,
        "afterCommit": commit, "prompt": "old", "fileCount": 1, "fileChanges": [] });
    let entry = json!({ "type": "custom", "customType": "pi-checkpoint", "data": data });
    extension.add("c", entry);
    extension.rewind();
    assert_eq!(extension.options, ["Chat only"]);
    let title = extension.titles.last().unwrap();
    assert!(title.contains("git is not installed"), "{title}");
    extension.finish();
}

#[test]
fn it_describes_itself() {
    let output = Command::new(PROGRAM).arg("--describe").output().unwrap();
    assert!(output.status.success());
    let document: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        (&document["name"], &document["commands"][0]["name"]),
        (&json!("rewind"), &json!("rewind"))
    );
    assert_eq!(
        document["settings"][0]["location"]["path"],
        "ext/rewind.json"
    );
}
