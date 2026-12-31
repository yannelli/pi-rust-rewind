//! The last step of a scan: writes the directory nodes.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use super::{Entries, Job, Scan, Visit, store_failed, uncovered};
use crate::engine::node::{self, Item, Reason};
use crate::engine::path::RelPath;
use crate::engine::pool;
use crate::engine::rules::Applied;
use crate::engine::tree::{DirRecord, Record, Tree};

impl Scan<'_> {
    /// Writes the nodes, the deepest directories first.
    pub(super) fn build(
        &self,
        visits: Vec<Visit<'_>>,
        applied: &mut HashMap<RelPath, Applied>,
    ) -> io::Result<Tree> {
        let mut tree = Tree {
            dirs: HashMap::with_capacity(visits.len()),
        };
        let mut uncovered = HashMap::new();
        let mut levels: Vec<Vec<Visit<'_>>> = Vec::new();
        for visit in visits {
            let depth = visit.job.path.depth();
            levels.resize_with(levels.len().max(depth + 1), Vec::new);
            levels[depth].push(visit);
        }
        while let Some(level) = levels.pop() {
            let mut changed = Vec::new();
            for Visit { job, result } in level {
                match result.and_then(|entries| entries.resolve(&job, &tree, &uncovered)) {
                    Err(reason) => {
                        uncovered.insert(job.path, reason);
                    }
                    Ok(Cow::Borrowed(_)) => {
                        let dir = self.known.dirs[&job.path].clone();
                        job.finish(dir, &mut tree, applied);
                    }
                    Ok(Cow::Owned(records)) => changed.push((job, records)),
                }
            }
            let nodes = pool::map(&changed, |(_, records)| {
                let entries = records.iter().map(|record| (&record.name[..], record.item));
                self.store.put(&node::encode(entries)).map_err(store_failed)
            });
            for ((job, records), node) in changed.into_iter().zip(nodes) {
                let dir = Arc::new(DirRecord {
                    node: node?,
                    records,
                });
                job.finish(dir, &mut tree, applied);
            }
        }
        Ok(tree)
    }
}

impl Job {
    fn finish(self, dir: Arc<DirRecord>, tree: &mut Tree, applied: &mut HashMap<RelPath, Applied>) {
        applied.insert(
            self.path.clone(),
            Applied {
                chain: self.rules,
                only_included: self.only_included,
                dir: Arc::downgrade(&dir),
            },
        );
        tree.dirs.insert(self.path, dir);
    }
}

impl<'a> Entries<'a> {
    fn resolve(
        mut self,
        job: &Job,
        tree: &Tree,
        uncovered_dirs: &HashMap<RelPath, Reason>,
    ) -> Result<Cow<'a, [Record]>, Reason> {
        for (at, mode) in std::mem::take(&mut self.children) {
            let child = job.path.join(&self.records[at].name);
            let item = match tree.dirs.get(&child) {
                Some(dir) => Item::Dir { id: dir.node, mode },
                None => Item::Uncovered(*uncovered_dirs.get(&child).unwrap_or(&Reason::Unreadable)),
            };
            self.set_item(at, item);
        }
        if job.only_included
            && self
                .records
                .iter()
                .all(|r| matches!(r.item, Item::Uncovered(_)))
        {
            return Err(Reason::Excluded);
        }
        // Lossy Windows names can collide with each other or a valid name.
        if !self.unusable.is_empty() {
            let records = self.records.to_mut();
            records.extend(
                self.unusable
                    .into_iter()
                    .map(|name| uncovered(name, Reason::Unreadable)),
            );
            records.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            records.dedup_by(|a, b| a.name == b.name);
        }
        Ok(self.records)
    }
}
