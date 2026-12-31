//! The last step of a scan: writes the directory nodes.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use super::{Scan, State, Visit, record, store_failed};
use crate::engine::node::{self, Item, Reason};
use crate::engine::path::RelPath;
use crate::engine::pool;
use crate::engine::tree::{DirRecord, Record, Tree};

/// A directory that is done, or why it has no node.
type Built = Result<Arc<DirRecord>, Reason>;

impl Scan<'_> {
    /// Writes the nodes, the deepest directories first.
    pub(super) fn build(&self, visits: Vec<Visit>) -> io::Result<Tree> {
        let mut levels: Vec<Vec<Visit>> = Vec::new();
        for visit in visits {
            let depth = visit.path.depth();
            levels.resize_with(levels.len().max(depth + 1), Vec::new);
            levels[depth].push(visit);
        }
        let mut built = HashMap::new();
        while let Some(level) = levels.pop() {
            let dirs = pool::map(&level, |visit| self.build_dir(visit, &built));
            for (visit, dir) in level.into_iter().zip(dirs) {
                built.insert(visit.path, dir?);
            }
        }
        let dirs = built
            .into_iter()
            .filter_map(|(path, dir)| Some((path, dir.ok()?)));
        Ok(Tree {
            dirs: dirs.collect(),
        })
    }

    fn build_dir(&self, visit: &Visit, below: &HashMap<RelPath, Built>) -> io::Result<Built> {
        let drafts = match &visit.result {
            Ok(drafts) => drafts,
            Err(reason) => return Ok(Err(*reason)),
        };
        let mut records = Vec::with_capacity(drafts.len());
        for draft in drafts {
            match &draft.state {
                State::Done(record) => records.push(record.clone()),
                State::Copy => {}
                State::Dir(mode) => {
                    let item = match below.get(&visit.path.join(&draft.name)) {
                        Some(Ok(dir)) => Item::Dir {
                            id: dir.node,
                            mode: *mode,
                        },
                        Some(Err(reason)) => Item::Uncovered(*reason),
                        None => Item::Uncovered(Reason::Unreadable),
                    };
                    records.push(record(&draft.name, item));
                }
            }
        }
        let is_covered = |record: &Record| !matches!(record.item, Item::Uncovered(_));
        if visit.only_included && !records.iter().any(is_covered) {
            return Ok(Err(Reason::Excluded));
        }
        records.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        records.dedup_by(|a, b| a.name == b.name);
        if let Some(known) = self.known.dirs.get(&visit.path)
            && known.records == records
        {
            return Ok(Ok(known.clone()));
        }
        let entries = records.iter().map(|record| (&record.name[..], record.item));
        let node = self
            .store
            .put(&node::encode(entries))
            .map_err(store_failed)?;
        Ok(Ok(Arc::new(DirRecord { node, records })))
    }
}
