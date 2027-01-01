//! Scans the workspace and stores what changed. A scan reads directories and stat data, copies
//! the files that are new to the cache, and writes one node for each directory from the bottom
//! up. The id of the top node is the snapshot.

mod build;
mod copy;
#[cfg(test)]
mod tests;
mod walk;

use std::borrow::Cow;
use std::io;
use std::sync::{Arc, PoisonError};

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

struct Visit<'a> {
    job: Job,
    result: Result<Entries<'a>, Reason>,
}

struct Entries<'a> {
    records: Cow<'a, [Record]>,
    copies: Vec<usize>,
    children: Vec<(usize, Mode)>,
    unusable: Vec<Name>,
}

impl Entries<'_> {
    /// Directories and uncovered names have no cached stat data.
    fn set_item(&mut self, at: usize, item: Item) {
        if self.records[at].item != item {
            let record = &mut self.records.to_mut()[at];
            record.item = item;
            record.stat = Default::default();
            record.settled = false;
        }
    }

    fn set_record(&mut self, at: usize, record: Record) {
        if self.records[at] != record {
            self.records.to_mut()[at] = record;
        }
    }
}

impl Scan<'_> {
    pub fn run(self) -> io::Result<Tree> {
        let batch = self.store.scan_batch();
        let tree = Scan {
            store: &batch,
            ..self
        }
        .collect()?;
        batch.publish().map_err(store_failed)?;
        Ok(tree)
    }

    fn collect(&self) -> io::Result<Tree> {
        let first = Job {
            path: RelPath::default(),
            rules: self.rules.outer(),
            only_included: false,
        };
        let mut applied = self
            .rules
            .applied
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let visits = pool::walk(first, |job, added| self.visit(job, added, &applied));
        let mut visits = visits.into_iter().collect::<io::Result<Vec<Visit<'_>>>>()?;
        let entries = visits
            .iter()
            .filter_map(|v| v.result.as_ref().ok())
            .map(|entries| entries.records.len())
            .sum();
        self.store.listed(entries);
        self.copy_files(&mut visits)?;
        applied.clear();
        self.build(visits, &mut applied)
    }
}

/// A path that goes away during the scan is [`Reason::Unreadable`]. Many programs save a file by
/// replacing it, and a snapshot without the file would let a restore delete it.
fn uncovered(name: Name, reason: Reason) -> Record {
    Record {
        name,
        item: Item::Uncovered(reason),
        stat: Default::default(),
        settled: false,
    }
}

fn store_failed(err: io::Error) -> io::Error {
    context("cannot write to the store", err)
}

/// Adds what failed to an error and keeps its kind.
pub fn context(what: &str, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{what}: {err}"))
}
