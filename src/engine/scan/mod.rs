//! Scans the workspace and stores what changed. A scan reads directories and stat data, copies
//! the files that are new to the cache, and writes one node for each directory from the bottom
//! up. The id of the top node is the snapshot.

mod build;
mod copy;
mod walk;

use std::io;
use std::sync::Arc;

use super::dir::Dir;
use super::ignore_files::Chain;
use super::node::{Item, Mode, Reason};
use super::path::{Name, RelPath};
use super::pool;
use super::rules::Rules;
use super::stat::Time;
use super::store::Store;
use super::tree::{Record, Tree};

pub struct Scan<'a> {
    pub root: Dir,
    pub store: &'a Store,
    pub rules: &'a Rules,
    /// The last scan.
    pub known: &'a Tree,
    pub started: Time,
}

struct Job {
    path: RelPath,
    rules: Arc<Chain>,
    only_included: bool,
}

struct Visit {
    path: RelPath,
    only_included: bool,
    result: Result<Vec<Draft>, Reason>,
}

struct Draft {
    name: Name,
    state: State,
}

enum State {
    Done(Record),
    Copy,
    Dir(Mode),
}

impl Scan<'_> {
    pub fn run(&self) -> io::Result<Tree> {
        let first = Job {
            path: RelPath::default(),
            rules: self.rules.outer(),
            only_included: false,
        };
        let visits = pool::walk(first, |job, added| self.visit(job, added));
        let mut visits = visits.into_iter().collect::<io::Result<Vec<Visit>>>()?;
        self.copy_files(&mut visits)?;
        self.build(visits)
    }
}

fn record(name: &[u8], item: Item) -> Record {
    Record {
        name: name.to_vec(),
        item,
        stat: Default::default(),
        settled: false,
    }
}

/// A path that goes away during the scan is [`Reason::Unreadable`]. Many programs save a file by
/// replacing it, and a snapshot without the file would let a restore delete it.
fn uncovered(name: &[u8], reason: Reason) -> State {
    State::Done(record(name, Item::Uncovered(reason)))
}

fn store_failed(err: io::Error) -> io::Error {
    context("cannot write to the store", err)
}

/// Adds what failed to an error and keeps its kind.
pub fn context(what: &str, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{what}: {err}"))
}
