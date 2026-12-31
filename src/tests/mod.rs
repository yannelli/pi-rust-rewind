//! The extension over the protocol, against a small pi that keeps a session.

mod events;
mod newest;
mod old_sessions;
mod random;
mod rewind;
mod serve;
mod settings;
mod turns;

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pi_ext_e2e::TempDir;
use pi_ext_sdk::prelude::*;
use pi_ext_sdk::test_util::TestHost;

use crate::engine::journal::{JournalFiles, WorkspaceLock};
use crate::engine::restore::now_millis;
use crate::engine::workspace;
use crate::history::ENTRY_TYPE;

/// How long the extension can be silent.
const LIMIT: Duration = Duration::from_secs(60);

/// How a dialog is answered.
pub enum Answer {
    /// The option that starts with this text.
    Pick(&'static str),
    Dismiss,
    Yes,
    No,
}

type Work = Box<dyn Fn(&Pi) + Send>;

/// One pi process. [`Pi::restart`] starts the next one with the same files.
pub struct Pi {
    host: TestHost,
    pub temp: TempDir,
    /// The session file, as entries with ids and parents.
    pub entries: Vec<Value>,
    pub leaf: Option<String>,
    pub session: String,
    pub answers: VecDeque<Answer>,
    /// `(type, message)` of each notice.
    pub notices: Vec<(String, String)>,
    /// `(title, options or question)` of each dialog.
    pub dialogs: Vec<(String, Vec<String>)>,
    pub editor: Option<String>,
    pub statuses: Vec<Value>,
    /// Released when the extension sets a status.
    pub until_status: Option<WorkspaceLock>,
    /// How often the extension read the whole branch.
    pub branch_reads: usize,
    pub ayu: Value,
    pub has_ui: bool,
    pub trusted: bool,
    pub idle: bool,
    /// Runs while a dialog is open.
    pub before_answer: Option<Work>,
    next_id: u64,
    replies: HashMap<u64, Value>,
}

impl Pi {
    pub async fn new() -> Pi {
        Pi::with(|_| {}).await
    }

    /// `setup` can write files before the session starts.
    pub async fn with(setup: impl FnOnce(&mut Pi)) -> Pi {
        let temp = TempDir::new().unwrap();
        for dir in ["work", "agent/sessions/p"] {
            fs::create_dir_all(temp.path().join(dir)).unwrap();
        }
        let mut pi = Pi {
            host: start(temp.path()),
            temp,
            entries: Vec::new(),
            leaf: None,
            session: "one".to_owned(),
            answers: VecDeque::new(),
            notices: Vec::new(),
            dialogs: Vec::new(),
            editor: None,
            statuses: Vec::new(),
            until_status: None,
            branch_reads: 0,
            ayu: Value::Null,
            has_ui: true,
            trusted: true,
            idle: true,
            before_answer: None,
            next_id: 0,
            replies: HashMap::new(),
        };
        setup(&mut pi);
        pi.write_session_file();
        pi.host.initialize().await;
        pi
    }

    /// Ends the process and starts one for the session `session`.
    pub async fn restart(mut self, session: &str) -> Pi {
        let host = std::mem::replace(&mut self.host, start(self.temp.path()));
        host.finish().await.unwrap();
        self.session = session.to_owned();
        self.write_session_file();
        self.host.initialize().await;
        self
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.temp.path().join("work").join(path)
    }

    pub fn agent(&self) -> PathBuf {
        self.temp.path().join("agent")
    }

    pub fn store(&self) -> PathBuf {
        self.agent().join("ext/rewind/store")
    }

    pub fn write(&self, path: &str, content: &str) {
        write(&self.path(path), content);
    }

    pub fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.path(path)).ok()
    }

    pub fn session_file(&self, session: &str) -> PathBuf {
        self.agent().join(format!("sessions/p/{session}.jsonl"))
    }

    fn write_session_file(&self) {
        write(
            &self.session_file(&self.session),
            "{\"type\":\"session\"}\n",
        );
    }

    fn ctx(&self) -> Value {
        json!({
            "cwd": self.path(""), "mode": "rpc", "hasUI": self.has_ui, "isIdle": self.idle,
            "sessionId": self.session, "sessionFile": self.session_file(&self.session),
            "isProjectTrusted": self.trusted, "flags": {}
        })
    }

    /// Adds an entry below the leaf and returns its id.
    pub fn add(&mut self, mut entry: Value) -> String {
        let id = format!("e{}", self.entries.len());
        entry["id"] = json!(id);
        entry["parentId"] = json!(self.leaf);
        self.entries.push(entry);
        self.leaf = Some(id.clone());
        id
    }

    pub fn say(&mut self, text: &str) -> String {
        let content = json!([{ "type": "text", "text": text }]);
        self.add(json!({ "type": "message", "message":
            { "role": "user", "content": content, "timestamp": now_millis() } }))
    }

    pub fn answer(&mut self) -> String {
        self.add(json!({ "type": "message", "message": { "role": "assistant", "content": [] } }))
    }

    /// The data of the session entries of the extension.
    pub fn turns(&self) -> Vec<Value> {
        let own = |entry: &&Value| entry["customType"] == ENTRY_TYPE;
        let entries = self.entries.iter().filter(own);
        entries.map(|entry| entry["data"].clone()).collect()
    }

    /// Sends a request without waiting for its answer.
    pub async fn send(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        self.host.request(self.next_id, method, params).await;
        self.next_id
    }

    /// Answers the extension until the request `id` has its reply.
    pub async fn wait(&mut self, id: u64) -> Value {
        loop {
            if let Some(reply) = self.replies.remove(&id) {
                assert!(reply.get("error").is_none(), "{reply}");
                return reply["result"].clone();
            }
            self.pump().await;
        }
    }

    pub fn has_reply(&self, id: u64) -> bool {
        self.replies.contains_key(&id)
    }

    /// Waits longer than [`TestHost::recv`] does, for slow machines.
    async fn recv(&mut self) -> Value {
        for _ in 0..LIMIT.as_secs() {
            let wait = tokio::time::timeout(Duration::from_secs(1), self.host.recv());
            if let Ok(message) = wait.await {
                return message;
            }
        }
        panic!(
            "the extension sent nothing for {LIMIT:?}; statuses: {:?}, dialogs: {:?}",
            self.statuses, self.dialogs
        );
    }

    /// Handles one message of the extension.
    pub async fn pump(&mut self) {
        let message = self.recv().await;
        let Some(method) = message["method"].as_str() else {
            let id = message["id"].as_u64().unwrap();
            self.replies.insert(id, message);
            return;
        };
        if let Some(id) = message.get("id") {
            let result = Box::pin(self.serve(method, &message["params"])).await;
            self.host.answer(id, result).await;
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.send(method, params).await;
        self.wait(id).await
    }

    fn event_params(&self, name: &str, mut event: Value) -> Value {
        event["type"] = json!(name);
        json!({ "name": name, "event": event, "ctx": self.ctx() })
    }

    pub async fn event(&mut self, name: &str, event: Value) -> Value {
        let params = self.event_params(name, event);
        self.call("event", params).await
    }

    pub async fn send_event(&mut self, name: &str, event: Value) -> u64 {
        let params = self.event_params(name, event);
        self.send("event", params).await
    }

    pub async fn start(&mut self, reason: &str) {
        self.event("session_start", json!({ "reason": reason }))
            .await;
    }

    pub async fn tool(&mut self, name: &str) {
        self.event("tool_call", tool_event(name)).await;
    }

    /// One run of the agent: a message, one tool call that does `work`, and the answer.
    pub async fn turn(&mut self, text: &str, work: impl FnOnce(&Pi)) -> String {
        self.idle = false;
        self.event("agent_start", json!({})).await;
        let user = self.say(text);
        self.answer();
        self.tool("bash").await;
        work(self);
        self.answer();
        self.event("agent_end", json!({ "messages": [] })).await;
        self.idle = true;
        user
    }

    pub async fn rewind(&mut self, answers: impl IntoIterator<Item = Answer>) {
        self.answers.extend(answers);
        let params = json!({ "name": "rewind", "args": "", "ctx": self.ctx() });
        self.call("command.run", params).await;
        assert!(
            self.answers.is_empty(),
            "a dialog did not open: {:?}",
            self.dialogs
        );
    }

    /// Moves in the session tree as pi does: to the parent of a user message, else to the entry.
    pub async fn navigate(&mut self, target: &str) {
        let old = self.leaf.clone();
        let preparation = json!({ "targetId": target, "oldLeafId": old });
        self.event("session_before_tree", json!({ "preparation": preparation }))
            .await;
        let entry = self
            .entries
            .iter()
            .find(|entry| entry["id"] == target)
            .unwrap();
        self.leaf = match entry["message"]["role"] == "user" {
            true => entry["parentId"].as_str().map(str::to_owned),
            false => Some(target.to_owned()),
        };
        let event = json!({ "newLeafId": self.leaf, "oldLeafId": old });
        self.event("session_tree", event).await;
    }

    fn branch(&self) -> Vec<Value> {
        let mut branch = Vec::new();
        let mut next = self.leaf.clone();
        while let Some(id) = next {
            let entry = self
                .entries
                .iter()
                .find(|entry| entry["id"] == id.as_str())
                .unwrap();
            next = entry["parentId"].as_str().map(str::to_owned);
            branch.push(entry.clone());
        }
        branch.reverse();
        branch
    }

    /// Forks before a user message (`position` `before`) or at an entry (`at`), and starts the
    /// process of the new session.
    pub async fn fork(mut self, entry: &str, position: &str) -> Pi {
        let event = json!({ "entryId": entry, "position": position });
        self.event("session_before_fork", event).await;
        let file = self.session_file("fork");
        let event = json!({ "reason": "fork", "targetSessionFile": file });
        self.event("session_shutdown", event).await;
        let found = self.entries.iter().find(|e| e["id"] == entry).unwrap();
        self.leaf = match position {
            "before" => found["parentId"].as_str().map(str::to_owned),
            _ => Some(entry.to_owned()),
        };
        self.entries = self.branch();
        let previous = self.session_file(&self.session);
        let mut pi = self.restart("fork").await;
        let event = json!({ "reason": "fork", "previousSessionFile": previous });
        pi.event("session_start", event).await;
        pi
    }

    /// Holds the lock that a restore in another process has, so every snapshot waits.
    pub fn block_snapshots(&self) -> WorkspaceLock {
        let workspace = self.path("").canonicalize().unwrap();
        let files = JournalFiles::new(&self.store(), &workspace::key(&workspace)).unwrap();
        let lock = files.own().unwrap().expect("the lock is free");
        assert!(lock.is_held(), "this file system has no locks");
        lock
    }

    /// The options of the last dialog but `back` ones.
    pub fn options(&self, back: usize) -> &[String] {
        &self.dialogs[self.dialogs.len() - 1 - back].1
    }

    pub fn last_notice(&self) -> &str {
        &self.notices.last().expect("a notice").1
    }

    pub async fn finish(self) {
        self.host.finish().await.unwrap();
    }
}

pub fn tool_event(name: &str) -> Value {
    json!({ "toolName": name, "toolCallId": "c1", "input": {} })
}

fn start(root: &Path) -> TestHost {
    TestHost::start(crate::extension())
        .cwd(root.join("work").to_str().unwrap())
        .agent_dir(root.join("agent").to_str().unwrap())
}

pub fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}
