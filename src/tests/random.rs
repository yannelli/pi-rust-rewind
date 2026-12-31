//! Random sessions: runs, chats, edits by hand, restores, restarts, and kills. In between,
//! `/rewind` goes to every message of the branch and to the newest files, and a model with full
//! copies of the files says what must be there.

use std::collections::BTreeMap;

use super::*;

type Files = BTreeMap<String, String>;

const NAMES: [&str; 5] = ["a", "b", "dir/c", "dir/d", "e.log"];

/// xorshift, so that every run does the same.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

/// What the test knows, without any code of the extension.
#[derive(Default)]
struct Model {
    /// The files before each run that changed some, by its message, the oldest first.
    runs: Vec<(String, Files)>,
    newest: Option<Newest>,
    undo: Option<Files>,
}

struct Newest {
    files: Files,
    /// How many entries the session had at the first restore since the last run with changes.
    entries: usize,
    /// The last restore led back to them, so the workspace is newer.
    is_back: bool,
}

impl Model {
    fn before_run(&self, message: &str) -> Option<&Files> {
        let run = self.runs.iter().find(|(user, _)| user == message);
        run.map(|(_, files)| files)
    }

    /// The files that `/rewind` must offer for a message of the branch.
    fn files_at(&self, pi: &Pi, message: &str) -> Option<Files> {
        let ids = |entries: &[Value]| -> Vec<String> {
            let ids = entries
                .iter()
                .map(|entry| entry["id"].as_str().unwrap().to_owned());
            ids.collect()
        };
        let branch = ids(&pi.branch());
        let after = branch.iter().skip_while(|id| *id != message);
        let on_branch = after.into_iter().find_map(|id| self.before_run(id));
        on_branch.cloned().or_else(|| {
            let newest = self.newest.as_ref()?;
            let place = pi.entries.iter().position(|entry| entry["id"] == message);
            if place.unwrap() >= newest.entries {
                return None;
            }
            let now = match newest.is_back {
                true => files(pi),
                false => newest.files.clone(),
            };
            // Runs below the message on other branches.
            let mut below = vec![message.to_owned()];
            for entry in &pi.entries {
                let parent = entry["parentId"].as_str().unwrap_or_default();
                if below.iter().any(|id| id == parent) {
                    below.push(entry["id"].as_str().unwrap().to_owned());
                }
            }
            let mut runs = self.runs.iter().filter(|(user, _)| below.contains(user));
            Some(runs.next().map_or(now, |(_, files)| files.clone()))
        })
    }

    fn restored(&mut self, pi: &Pi, before: Files) {
        let newest = self.newest.get_or_insert_with(|| Newest {
            files: before.clone(),
            entries: pi.entries.len(),
            is_back: false,
        });
        if newest.is_back {
            newest.files.clone_from(&before);
        }
        newest.is_back = covered(files(pi)) == covered(newest.files.clone());
        self.undo = Some(before);
    }
}

fn files(pi: &Pi) -> Files {
    let read = |name: &&str| Some(((*name).to_owned(), pi.read(name)?));
    NAMES.iter().filter_map(read).collect()
}

/// Without the ignored file, which no restore may touch.
fn covered(mut files: Files) -> Files {
    files.remove("e.log");
    files
}

fn edit(pi: &Pi, random: &mut Random) {
    for _ in 0..=random.below(3) {
        let name = NAMES[random.below(NAMES.len())];
        if random.below(4) == 0 {
            let _ = fs::remove_file(pi.path(name));
        } else {
            pi.write(name, &random.below(1000).to_string());
        }
    }
}

struct Play {
    pi: Pi,
    model: Model,
    random: Random,
    messages: usize,
    context: String,
}

impl Play {
    fn next_text(&mut self) -> String {
        self.messages += 1;
        // No text starts with another one.
        format!("message {:03}", self.messages)
    }

    async fn run(&mut self, is_killed: bool) {
        let text = self.next_text();
        let before = files(&self.pi);
        let has_edits = self.random.below(3) > 0;
        self.pi.event("agent_start", json!({})).await;
        let user = self.pi.say(&text);
        self.pi.tool("bash").await;
        if has_edits {
            edit(&self.pi, &mut self.random);
        }
        let has_changes = covered(files(&self.pi)) != covered(before.clone());
        if has_changes {
            self.model.newest = None;
        }
        if is_killed {
            return self.restart().await;
        }
        self.pi.answer();
        self.pi.event("agent_end", json!({ "messages": [] })).await;
        if has_changes {
            self.model.runs.push((user, before));
        }
    }

    async fn restart(&mut self) {
        let pi = std::mem::replace(&mut self.pi, Pi::new().await);
        self.pi = pi.restart("one").await;
        self.pi.start("startup").await;
    }

    fn assert_files(&self, expected: &Files) {
        let now = covered(files(&self.pi));
        assert_eq!(now, covered(expected.clone()), "{}", self.context);
    }

    fn differs(&self, files_: &Files) -> bool {
        covered(files(&self.pi)) != covered(files_.clone())
    }

    fn last_options(&self) -> &[String] {
        self.pi.options(0)
    }

    /// Goes to a message with `part`, and checks what the dialogs offer.
    async fn go_to(&mut self, message: &str, text: &str, part: &'static str) {
        let expected = self.model.files_at(&self.pi, message);
        let target = expected.filter(|files| self.differs(files));
        let before = files(&self.pi);
        let text: &'static str = Box::leak(text.to_owned().into_boxed_str());
        let part = if target.is_some() { part } else { "Chat only" };
        let answer = match part {
            // It would leave the branch that the test walks through.
            "Chat only" => Answer::Dismiss,
            part => Answer::Pick(part),
        };
        self.pi.rewind([Answer::Pick(text), answer]).await;
        let has_files = self.last_options().len() == 3;
        assert_eq!(has_files, target.is_some(), "{}, {text}", self.context);
        if let Some(target) = target {
            self.assert_files(&target);
            assert_eq!(files(&self.pi).get("e.log"), before.get("e.log"));
            self.model.restored(&self.pi, before);
        }
    }

    fn branch_messages(&self) -> Vec<(String, String)> {
        let branch = self.pi.branch().into_iter();
        let users = branch.filter(|entry| entry["message"]["role"] == "user");
        let texts = users.map(|entry| {
            let text = entry["message"]["content"][0]["text"].as_str().unwrap();
            (entry["id"].as_str().unwrap().to_owned(), text.to_owned())
        });
        texts.collect()
    }

    async fn restore_somewhere(&mut self) {
        let messages = self.branch_messages();
        if messages.is_empty() {
            return;
        }
        let (id, text) = messages[self.random.below(messages.len())].clone();
        let parts = ["Files only", "Files only", "Files and chat"];
        let part = parts[self.random.below(parts.len())];
        self.go_to(&id, &text, part).await;
    }

    async fn undo(&mut self) {
        let Some(undo) = self.model.undo.clone() else {
            return;
        };
        let before = files(&self.pi);
        let is_other = self.differs(&undo);
        let answers = [Answer::Pick("Undo the last"), Answer::Yes];
        let answers = answers.into_iter().take(1 + usize::from(is_other));
        self.pi.rewind(answers).await;
        self.assert_files(&undo);
        if is_other {
            self.model.restored(&self.pi, before);
        }
    }

    async fn chat(&mut self) {
        let text = self.next_text();
        self.pi.event("agent_start", json!({})).await;
        self.pi.say(&text);
        self.pi.answer();
        self.pi.event("agent_end", json!({ "messages": [] })).await;
    }

    /// Goes back to the newest files, works on by hand, and leaves again.
    async fn return_and_leave(&mut self) {
        self.restore_somewhere().await;
        self.restore_somewhere().await;
        self.visit_all().await;
        edit(&self.pi, &mut self.random);
        if self.random.below(2) == 0 {
            self.chat().await;
        }
        if self.random.below(3) == 0 {
            self.restart().await;
        }
        self.restore_somewhere().await;
        self.restore_somewhere().await;
        self.visit_all().await;
    }

    /// Goes to every message of the branch, then back to the newest files.
    async fn visit_all(&mut self) {
        let messages = self.branch_messages();
        if messages.is_empty() && self.model.undo.is_none() {
            return;
        }
        for (id, text) in messages.into_iter().rev() {
            self.go_to(&id, &text, "Files only").await;
        }
        self.pi.rewind([Answer::Dismiss]).await;
        let options = self.last_options().iter();
        let offered = options
            .filter(|option| option.starts_with("The newest files"))
            .count();
        let is_same = |a: &Files, b: &Files| covered(a.clone()) == covered(b.clone());
        let undo = self.model.undo.as_ref();
        let newest = self.model.newest.as_ref().filter(|newest| !newest.is_back);
        let newest = newest.map(|newest| newest.files.clone()).filter(|newest| {
            self.differs(newest) && !undo.is_some_and(|undo| is_same(undo, newest))
        });
        assert_eq!(offered, usize::from(newest.is_some()), "{}", self.context);
        if let Some(newest) = newest {
            let before = files(&self.pi);
            self.pi
                .rewind([Answer::Pick("The newest files"), Answer::Yes])
                .await;
            self.assert_files(&newest);
            self.model.restored(&self.pi, before);
        }
    }
}

async fn play(seed: u64, steps: usize) {
    let mut pi = Pi::with(|pi| pi.write(".gitignore", "*.log\n")).await;
    pi.start("startup").await;
    let mut play = Play {
        pi,
        model: Model::default(),
        random: Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)),
        messages: 0,
        context: String::new(),
    };
    for step in 0..steps {
        play.context = format!("seed {seed}, step {step}");
        match play.random.below(18) {
            0..=4 => play.run(false).await,
            5 => play.run(true).await,
            6 | 7 => play.chat().await,
            8 | 9 => edit(&play.pi, &mut play.random),
            10..=12 => play.restore_somewhere().await,
            13 => play.undo().await,
            14 => play.restart().await,
            15 | 16 => play.visit_all().await,
            _ => play.return_and_leave().await,
        }
    }
    play.context = format!("seed {seed}, end");
    for _ in 0..3 {
        play.restore_somewhere().await;
    }
    play.visit_all().await;
    play.return_and_leave().await;
    play.pi.finish().await;
}

/// `PI_REWIND_TEST_SEEDS=500` runs more of them.
#[tokio::test]
async fn every_message_leads_to_its_files() {
    let seeds = std::env::var("PI_REWIND_TEST_SEEDS").ok();
    let seeds: u64 = seeds.and_then(|seeds| seeds.parse().ok()).unwrap_or(12);
    for seed in 1..=seeds {
        play(seed, 40).await;
    }
}
