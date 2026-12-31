//! What the session knows about earlier files: its user messages and its checkpoints.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::engine::compare::Changes;
use crate::engine::id::ObjectId;
use crate::engine::sessions::Newest;
use crate::legacy::{self, OldCheckpoint};

pub const ENTRY_TYPE: &str = "rewind-turn";
const VERSION: u64 = 1;
/// How many file names an entry has at most.
const MAX_FILES: usize = 5;

/// The data of a `rewind-turn` entry: what the turn of one user message changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnEntry {
    v: u64,
    pub user_entry_id: String,
    pub before: ObjectId,
    pub after: ObjectId,
    pub changed: usize,
    pub created: usize,
    pub deleted: usize,
    pub files: Vec<String>,
}

impl TurnEntry {
    pub fn new(user: String, before: ObjectId, after: ObjectId, changes: &Changes) -> TurnEntry {
        let files = changes.paths().into_iter().take(MAX_FILES);
        TurnEntry {
            v: VERSION,
            user_entry_id: user,
            before,
            after,
            changed: changes.changed.len(),
            created: changes.created.len(),
            deleted: changes.deleted.len(),
            files: files.map(ToString::to_string).collect(),
        }
    }
}

/// Where the files of an earlier moment are.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    Snapshot(ObjectId),
    /// A commit in the repository of an old release.
    Commit(String),
}

/// What one or more runs after a user message changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    id: String,
    before: Option<Source>,
    after: Option<Source>,
    pub count: usize,
    pub files: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserMessage {
    pub id: String,
    pub text: String,
    /// Unix milliseconds.
    pub at: Option<u64>,
}

struct Entry {
    id: String,
    parent: Option<String>,
    user: Option<UserMessage>,
}

/// All entries of a session, on every branch.
pub struct History {
    entries: Vec<Entry>,
    places: HashMap<String, usize>,
    /// By user message, in the order of the session file.
    checkpoints: HashMap<String, Vec<Checkpoint>>,
}

fn text_of<'a>(entry: &'a Value, key: &str) -> Option<&'a str> {
    entry.get(key)?.as_str()
}

impl History {
    /// `entries` is the answer to `session.getEntries`.
    pub fn new(entries: &[Value]) -> History {
        let mut history = History {
            entries: Vec::with_capacity(entries.len()),
            places: HashMap::with_capacity(entries.len()),
            checkpoints: HashMap::new(),
        };
        for entry in entries {
            let Some(id) = text_of(entry, "id") else {
                continue;
            };
            if let Some((user, checkpoint)) = checkpoint_of(id, entry) {
                history
                    .checkpoints
                    .entry(user)
                    .or_default()
                    .push(checkpoint);
            }
            history.places.insert(id.to_owned(), history.entries.len());
            history.entries.push(Entry {
                id: id.to_owned(),
                parent: text_of(entry, "parentId").map(str::to_owned),
                user: user_message(id, entry),
            });
        }
        history
    }

    /// All snapshots that the checkpoints name.
    pub fn snapshots(&self) -> Vec<ObjectId> {
        let checkpoints = self.checkpoints.values().flatten();
        let sources = checkpoints.flat_map(|c| [&c.before, &c.after]).flatten();
        let snapshot = |source: &Source| match source {
            Source::Snapshot(id) => Some(*id),
            Source::Commit(_) => None,
        };
        sources.filter_map(snapshot).collect()
    }

    fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.get(*self.places.get(id)?)
    }

    pub fn user_message(&self, id: &str) -> Option<&UserMessage> {
        self.get(id)?.user.as_ref()
    }

    /// The entries from the first one to `leaf`.
    fn path_to(&self, leaf: &str) -> Vec<&Entry> {
        let mut path = Vec::new();
        let mut entry = self.get(leaf);
        while let Some(current) = entry.filter(|_| path.len() < self.entries.len()) {
            path.push(current);
            entry = current.parent.as_ref().and_then(|parent| self.get(parent));
        }
        path.reverse();
        path
    }

    /// The entries below `id` on every branch, in the order of the session file.
    fn below(&self, id: &str) -> Vec<&Entry> {
        let mut known: HashSet<&str> = HashSet::from([id]);
        let mut below = Vec::new();
        for entry in &self.entries {
            // An entry always comes after its parent.
            let parent = entry.parent.as_deref();
            if parent.is_some_and(|parent| known.contains(parent)) {
                known.insert(&entry.id);
                below.push(entry);
            }
        }
        below
    }

    /// The branch that goes through `id` to the newest entry below it.
    pub fn branch_through(&self, id: &str) -> Branch<'_> {
        let below = self.below(id);
        self.branch_to(below.last().map_or(id, |entry| &entry.id))
    }

    /// The state before the first run below `id`, on any branch, that changed files.
    fn files_below(&self, id: &str) -> Option<&Source> {
        let users = self.below(id).into_iter().filter(|e| e.user.is_some());
        let mut first = users.filter_map(|user| self.checkpoints.get(&user.id)?.first());
        first.find_map(|checkpoint| checkpoint.before.as_ref())
    }

    pub fn branch_to(&self, leaf: &str) -> Branch<'_> {
        Branch {
            history: self,
            entries: self.path_to(leaf),
        }
    }
}

/// The entries from the root of the session to one entry.
pub struct Branch<'a> {
    history: &'a History,
    entries: Vec<&'a Entry>,
}

impl<'a> Branch<'a> {
    /// The oldest one first.
    pub fn user_messages(&self) -> impl DoubleEndedIterator<Item = &'a UserMessage> + '_ {
        self.entries.iter().filter_map(|entry| entry.user.as_ref())
    }

    /// The checkpoints of the runs after a user message. They count also when they are on
    /// another branch: a user who moves to the last answer of a turn leaves the entry behind it.
    pub fn checkpoints(&self, user: &str) -> &'a [Checkpoint] {
        let checkpoints = self.history.checkpoints.get(user);
        checkpoints.map_or(&[], Vec::as_slice)
    }

    /// The files at a user message: the state before the first run, at or after the message, that
    /// changed any. `None` when no file changed since.
    pub fn files_at(&self, user: &str) -> Option<&'a Source> {
        let messages = self
            .user_messages()
            .skip_while(|message| message.id != user);
        messages
            .filter_map(|message| self.checkpoints(&message.id).first())
            .find_map(|checkpoint| checkpoint.before.as_ref())
    }

    /// Like [`Branch::files_at`] in a session with newest files: a message that has no run with
    /// changes after it has them. A run below the message on another branch also came after it.
    /// A message that was sent after a restore can have seen older files, so it has none.
    pub fn files_or_newest(&self, user: &str, newest: Option<&Newest>) -> Option<Source> {
        let files = self.files_at(user).cloned();
        files.or_else(|| {
            let newest = newest?;
            let sent = self.history.user_message(user)?.at?;
            let is_before = sent <= newest.since;
            is_before.then(|| match self.history.files_below(user) {
                Some(files) => files.clone(),
                None => Source::Snapshot(newest.files),
            })
        })
    }

    /// The files at the end of the branch: the state after its last checkpoint.
    pub fn files_at_end(&self) -> Option<&'a Source> {
        let on_branch: HashSet<&str> = self.entries.iter().map(|e| e.id.as_str()).collect();
        let last = |message: &UserMessage| {
            let checkpoints = self.checkpoints(&message.id);
            let mut here = checkpoints.iter().rev();
            here.find(|checkpoint| on_branch.contains(checkpoint.id.as_str()))
                .or(checkpoints.first())
        };
        let mut messages = self.user_messages().rev();
        messages.find_map(|message| last(message)?.after.as_ref())
    }
}

/// The user message that an entry belongs to, and its checkpoint.
fn checkpoint_of(id: &str, entry: &Value) -> Option<(String, Checkpoint)> {
    if text_of(entry, "type") != Some("custom") {
        return None;
    }
    let data = entry.get("data")?;
    match text_of(entry, "customType")? {
        ENTRY_TYPE => {
            let turn = TurnEntry::deserialize(data).ok()?;
            let checkpoint = Checkpoint {
                id: id.to_owned(),
                before: Some(Source::Snapshot(turn.before)),
                after: Some(Source::Snapshot(turn.after)),
                count: turn.changed + turn.created + turn.deleted,
                files: turn.files,
            };
            (turn.v == VERSION).then_some((turn.user_entry_id, checkpoint))
        }
        legacy::ENTRY_TYPE => {
            let old = OldCheckpoint::parse(data)?;
            let files = old.file_changes.unwrap_or_default().into_iter();
            let files: Vec<String> = files.map(|change| change.path).collect();
            let checkpoint = Checkpoint {
                id: id.to_owned(),
                before: old.before_commit.map(Source::Commit),
                after: old.after_commit.map(Source::Commit),
                count: old.file_count.unwrap_or(files.len()),
                files,
            };
            Some((old.user_entry_id, checkpoint))
        }
        _ => None,
    }
}

fn user_message(id: &str, entry: &Value) -> Option<UserMessage> {
    let message = entry
        .get("message")
        .filter(|_| text_of(entry, "type") == Some("message"))?;
    if text_of(message, "role") != Some("user") {
        return None;
    }
    let text = match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(blocks)) => {
            let texts = blocks.iter().filter_map(|block| text_of(block, "text"));
            texts.collect::<Vec<&str>>().join("\n")
        }
        _ => String::new(),
    };
    Some(UserMessage {
        id: id.to_owned(),
        text,
        at: message.get("timestamp").and_then(Value::as_u64),
    })
}

/// The ids of the user messages in entries of `session.getBranch`, the oldest first.
pub fn user_ids(branch: &[Value]) -> Vec<String> {
    let is_user = |entry: &&Value| {
        text_of(entry, "type") == Some("message")
            && entry.pointer("/message/role").and_then(Value::as_str) == Some("user")
    };
    let users = branch.iter().filter(is_user);
    users
        .filter_map(|entry| Some(text_of(entry, "id")?.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests;
