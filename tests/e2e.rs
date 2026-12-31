//! The extension in the real pi, in RPC mode. Set `PI_BIN` to a pi binary to run them.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use pi_ext_e2e::{MockProvider, TempDir, Turn, Value, json, pi_bin_or_skip};

const LIMIT: Duration = Duration::from_secs(60);

struct Pi {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<Value>,
    /// Everything that is not the reply to a command.
    events: Vec<Value>,
    next_id: u64,
}

impl Pi {
    fn start(pi: &Path, root: &Path, args: &[&str]) -> Pi {
        let log = root.join("stderr.log");
        let log = std::fs::File::options().create(true).append(true).open(log);
        let mut child = Command::new(pi)
            .args(["--mode", "rpc", "--approve"])
            .args(args)
            .current_dir(root.join("work"))
            .env_clear()
            .env("HOME", root.join("home"))
            .env("PI_CODING_AGENT_DIR", root.join("agent"))
            .env("PI_OFFLINE", "1")
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log.unwrap())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(value) = serde_json::from_str(&line)
                    && sender.send(value).is_err()
                {
                    break;
                }
            }
        });
        Pi {
            stdin: child.stdin.take(),
            child,
            lines,
            events: Vec::new(),
            next_id: 0,
        }
    }

    fn send(&mut self, message: &Value) {
        writeln!(self.stdin.as_mut().unwrap(), "{message}").unwrap();
    }

    /// Reads until a message fits. The others go to `events`.
    fn wait_for(&mut self, what: &str, fits: impl Fn(&Value) -> bool) -> Value {
        if let Some(at) = self.events.iter().position(&fits) {
            return self.events.remove(at);
        }
        let deadline = Instant::now() + LIMIT;
        while let Ok(message) = self
            .lines
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        {
            if fits(&message) {
                return message;
            }
            self.events.push(message);
        }
        panic!("no {what}: {:?}", self.events);
    }

    fn command(&mut self, mut command: Value) -> Value {
        self.next_id += 1;
        let id = format!("c{}", self.next_id);
        command["id"] = json!(id);
        self.send(&command);
        let reply = self.wait_for("reply", |m| {
            m["type"] == "response" && m["id"] == id.as_str()
        });
        assert_eq!(reply["success"], true, "{reply}");
        reply["data"].clone()
    }

    fn prompt(&mut self, text: &str) {
        self.events.clear();
        self.command(json!({ "type": "prompt", "message": text }));
        self.wait_for("end of the run", |m| m["type"] == "agent_settled");
    }

    /// Runs `/rewind` and answers its dialogs with the options that start with `picks`.
    /// `yes` agrees to a question.
    fn rewind(&mut self, picks: &[&str]) {
        self.events.clear();
        let command = json!({ "type": "prompt", "message": "/rewind", "id": "rewind" });
        self.send(&command);
        for pick in picks {
            let is_dialog = |m: &Value| m["method"] == "select" || m["method"] == "confirm";
            let dialog = self.wait_for("dialog", is_dialog);
            if *pick == "yes" {
                let answer = json!({ "type": "extension_ui_response", "id": dialog["id"], "confirmed": true });
                self.send(&answer);
                continue;
            }
            let options = dialog["options"].as_array().unwrap();
            let option = options
                .iter()
                .find(|o| o.as_str().unwrap().starts_with(pick));
            let option = option.unwrap_or_else(|| panic!("no option {pick}: {options:?}"));
            let answer =
                json!({ "type": "extension_ui_response", "id": dialog["id"], "value": option });
            self.send(&answer);
        }
        self.wait_for("reply", |m| m["id"] == "rewind");
    }

    fn quit(mut self) {
        drop(self.stdin.take());
        let deadline = Instant::now() + LIMIT;
        while self.child.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "pi does not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

struct Scene {
    root: TempDir,
    pi: PathBuf,
    _provider: MockProvider,
}

impl Scene {
    /// `None` when there is no pi binary to test with.
    fn new(turns: impl IntoIterator<Item = Turn>) -> Option<Scene> {
        let pi = pi_bin_or_skip()?;
        let root = TempDir::new().unwrap();
        let provider = MockProvider::start(turns.into_iter().collect()).unwrap();
        for dir in ["work", "agent", "home", "package"] {
            std::fs::create_dir_all(root.path().join(dir)).unwrap();
        }
        let write = |path: &str, value: Value| {
            std::fs::write(root.path().join(path), value.to_string()).unwrap();
        };
        let model = json!({ "id": "mock-model", "contextWindow": 100_000, "maxTokens": 4000 });
        let mock = json!({ "baseUrl": provider.url(), "api": "openai-completions", "apiKey": "x",
            "models": [model] });
        write(
            "agent/models.json",
            json!({ "providers": { "mock": mock } }),
        );
        write(
            "package/package.json",
            json!({ "name": "e2e", "pi": { "native": [
                { "command": env!("CARGO_BIN_EXE_pi-rust-rewind"), "args": [] }] } }),
        );
        write(
            "agent/settings.json",
            json!({ "defaultProvider": "mock", "defaultModel": "mock-model",
                "packages": [root.path().join("package")] }),
        );
        Some(Scene {
            root,
            pi,
            _provider: provider,
        })
    }

    fn start(&self, args: &[&str]) -> Pi {
        Pi::start(&self.pi, self.root.path(), args)
    }

    fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.root.path().join("work").join(path)).ok()
    }

    fn config(&self, config: Value) {
        std::fs::create_dir_all(self.root.path().join("agent/ext")).unwrap();
        let file = self.root.path().join("agent/ext/rewind.json");
        std::fs::write(file, config.to_string()).unwrap();
    }

    /// The messages and own entries of all session files, by file.
    fn sessions(&self) -> Vec<Vec<Value>> {
        let mut files = Vec::new();
        let mut dirs = vec![self.root.path().join("agent/sessions")];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files.sort();
        let parse = |file: PathBuf| {
            let text = std::fs::read_to_string(file).unwrap();
            text.lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };
        files.into_iter().map(parse).collect()
    }
}

fn write_tool(path: &str, content: &str) -> Turn {
    Turn::tool_call("write", json!({ "path": path, "content": content }))
}

fn bash(command: &str) -> Turn {
    Turn::tool_call("bash", json!({ "command": command }))
}

fn turns_of(session: &[Value]) -> Vec<&Value> {
    let entries = session
        .iter()
        .filter(|entry| entry["customType"] == "rewind-turn");
    entries.map(|entry| &entry["data"]).collect()
}

#[test]
fn a_session_goes_back_and_forth() {
    let turns = [
        write_tool("a.txt", "one"),
        Turn::text("done"),
        Turn::text("only text"),
        bash("printf two > a.txt; mkdir new; printf x > new/b.txt"),
        Turn::text("done"),
        Turn::text("after the rewind"),
    ];
    let Some(scene) = Scene::new(turns) else {
        return;
    };
    std::fs::write(scene.root.path().join("work/mine.txt"), "by the user").unwrap();
    let mut pi = scene.start(&[]);
    for prompt in ["first", "chat", "second"] {
        pi.prompt(prompt);
    }
    assert_eq!(scene.read("a.txt").as_deref(), Some("two"));
    pi.rewind(&["second (", "Files and chat (1 changed, 1 deleted)"]);
    assert_eq!(
        (scene.read("a.txt").as_deref(), scene.read("new/b.txt")),
        (Some("one"), None)
    );
    assert_eq!(scene.read("mine.txt").as_deref(), Some("by the user"));
    pi.wait_for("editor text", |m| {
        m["method"] == "set_editor_text" && m["text"] == "second"
    });
    pi.prompt("another second");
    pi.quit();

    let sessions = scene.sessions();
    let turns = turns_of(&sessions[0]);
    assert_eq!(turns.len(), 2, "{turns:?}");
    assert_eq!(
        (&turns[0]["files"], &turns[0]["created"]),
        (&json!(["a.txt"]), &json!(1))
    );
    assert_eq!(turns[1]["files"], json!(["a.txt", "new/b.txt"]));

    // A new process finds the checkpoints and the last restore.
    let mut pi = scene.start(&["--continue"]);
    pi.rewind(&["Undo the last file restore", "yes"]);
    assert_eq!(scene.read("new/b.txt").as_deref(), Some("x"));
    pi.rewind(&["first (", "Files only"]);
    assert_eq!(scene.read("a.txt"), None);
    pi.quit();
}

#[test]
fn a_fork_restores_its_files() {
    let turns = [
        write_tool("a.txt", "one"),
        Turn::text("done"),
        write_tool("a.txt", "two"),
        Turn::text("done"),
    ];
    let Some(scene) = Scene::new(turns) else {
        return;
    };
    scene.config(json!({ "checkpoint": { "restoreOnFork": true } }));
    let mut pi = scene.start(&[]);
    pi.prompt("first");
    pi.prompt("second");
    let messages = pi.command(json!({ "type": "get_fork_messages" }));
    let second = messages["messages"][1]["entryId"].clone();
    pi.command(json!({ "type": "fork", "entryId": second }));
    pi.wait_for("notice", |m| {
        m["message"]
            .as_str()
            .is_some_and(|text| text.starts_with("Files restored"))
    });
    assert_eq!(scene.read("a.txt").as_deref(), Some("one"));
    pi.rewind(&["first (", "Files only"]);
    assert_eq!(scene.read("a.txt"), None);
    pi.quit();
}

#[test]
fn an_aborted_run_has_a_checkpoint() {
    let turns = [
        bash("printf two > a.txt; sleep 30"),
        Turn::text("never sent"),
    ];
    let Some(scene) = Scene::new(turns) else {
        return;
    };
    std::fs::write(scene.root.path().join("work/a.txt"), "one").unwrap();
    let mut pi = scene.start(&[]);
    pi.command(json!({ "type": "prompt", "message": "slow" }));
    let deadline = Instant::now() + LIMIT;
    while scene.read("a.txt").as_deref() != Some("two") {
        assert!(Instant::now() < deadline, "the tool does not run");
        std::thread::sleep(Duration::from_millis(20));
    }
    pi.command(json!({ "type": "abort" }));
    pi.wait_for("end of the run", |m| m["type"] == "agent_settled");
    pi.rewind(&["slow (", "Files only (1 changed)"]);
    assert_eq!(scene.read("a.txt").as_deref(), Some("one"));
    pi.quit();
}

#[test]
fn the_newest_files_stay_in_reach() {
    let turns = [
        write_tool("a.txt", "one"),
        Turn::text("done"),
        write_tool("a.txt", "two"),
        Turn::text("done"),
        Turn::text("only text"),
        Turn::text("only text"),
    ];
    let Some(scene) = Scene::new(turns) else {
        return;
    };
    let mut pi = scene.start(&[]);
    for prompt in ["first", "second", "chat"] {
        pi.prompt(prompt);
    }
    std::fs::write(scene.root.path().join("work/a.txt"), "by hand").unwrap();
    pi.rewind(&["second (", "Files only (1 changed)"]);
    pi.rewind(&["first (", "Files only (1 deleted)"]);
    pi.quit();
    let mut pi = scene.start(&["--continue"]);
    pi.rewind(&["The newest files", "yes"]);
    assert_eq!(scene.read("a.txt").as_deref(), Some("by hand"));
    // The workspace is the newest state again, so this edit is part of it.
    std::fs::write(scene.root.path().join("work/a.txt"), "again by hand").unwrap();
    pi.rewind(&["second (", "Files only (1 changed)"]);
    pi.rewind(&["first (", "Files only (1 deleted)"]);
    pi.prompt("late");
    pi.rewind(&["late (", "Chat only"]);
    pi.rewind(&["chat (", "Files only (1 created)"]);
    assert_eq!(scene.read("a.txt").as_deref(), Some("again by hand"));
    pi.quit();
}
