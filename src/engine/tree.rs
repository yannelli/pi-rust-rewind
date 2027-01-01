//! The result of a scan in memory: what the workspace has now, with the stat data to notice
//! changes. The next scan uses it as its cache, also in a later session.

mod cache;
#[cfg(test)]
mod cache_tests;
mod legacy;
#[cfg(test)]
mod measure;
mod packed;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::id::ObjectId;
use super::node::{self, Item};
use super::path::{Name, RelPath};
use super::stat::Stat;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: Name,
    pub item: Item,
    /// Of files and symlinks. `Default` for the rest.
    pub stat: Stat,
    /// Whether equal stat data proves that the content is the same.
    pub settled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirRecord {
    /// The id of the node with these entries.
    pub node: ObjectId,
    /// Sorted by name.
    pub records: Vec<Record>,
}

impl DirRecord {
    /// The content of the node.
    pub fn encode(&self) -> Vec<u8> {
        let entries = self.records.iter();
        node::encode(entries.map(|record| (&record.name[..], record.item)))
    }

    pub fn get(&self, name: &[u8]) -> Option<&Record> {
        let at = self
            .records
            .binary_search_by(|record| record.name[..].cmp(name));
        at.ok().map(|at| &self.records[at])
    }
}

/// The covered directories of a workspace by path.
#[derive(Clone, Debug, Default)]
pub struct Tree {
    pub dirs: HashMap<RelPath, Arc<DirRecord>>,
}

impl Tree {
    /// Whether both scans found the same files with the same stat data.
    pub fn is_same_as(&self, other: &Tree) -> bool {
        let is_known = |(path, dir): (&RelPath, &Arc<DirRecord>)| {
            let known = other.dirs.get(path);
            known.is_some_and(|known| Arc::ptr_eq(known, dir))
        };
        self.dirs.len() == other.dirs.len() && self.dirs.iter().all(is_known)
    }

    /// Cached objects and their sizes when known. A link's stat size need not be its target length.
    pub fn objects(&self) -> impl Iterator<Item = (ObjectId, Option<u64>)> {
        self.dirs.values().flat_map(|dir| {
            let contents = dir.records.iter().filter_map(|record| {
                let size = matches!(record.item, Item::File { .. }).then_some(record.stat.size);
                Some((record.item.id()?, size))
            });
            std::iter::once((dir.node, None)).chain(contents)
        })
    }

    pub fn forget_missing(&mut self, missing: &HashSet<ObjectId>) {
        self.dirs.retain(|_, dir| !missing.contains(&dir.node));
        for dir in self.dirs.values_mut() {
            // Removing the record would let a scan reuse the old node if the file went away too.
            let needs_copy =
                |r: &Record| r.settled && r.item.id().is_some_and(|id| missing.contains(&id));
            if dir.records.iter().any(needs_copy) {
                for record in &mut Arc::make_mut(dir).records {
                    if needs_copy(record) {
                        record.settled = false;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::node::{Mode, Reason};
    use crate::engine::stat::Time;
    use pi_ext_e2e::TempDir;
    use std::path::Path;

    fn sample() -> Tree {
        let id = ObjectId::of(b"x");
        let record = |name: &[u8], item: Item| Record {
            name: name.to_vec(),
            item,
            stat: Stat {
                size: 3,
                modified: Time {
                    seconds: -5,
                    nanos: 7,
                },
                changed: Time::now(),
                inode: u64::MAX,
                mode: 0o100_644,
            },
            settled: true,
        };
        let records = vec![
            record(
                b"a\xff",
                Item::File {
                    id,
                    mode: Mode::Bits(0o644),
                },
            ),
            record(b"b", Item::Uncovered(Reason::Excluded)),
        ];
        let dir = DirRecord {
            node: ObjectId::of(b"node"),
            records,
        };
        let mut tree = Tree::default();
        let path = RelPath::parse(b"d/e").unwrap();
        tree.dirs.insert(path, Arc::new(dir));
        tree
    }

    #[test]
    fn a_saved_tree_loads_only_whole_and_for_its_workspace() {
        let temp = TempDir::new().unwrap();
        let (file, work) = (temp.path().join("scan"), Path::new("/work"));
        let tree = sample();
        tree.save(&file, work, "g1").unwrap();
        let (loaded, generation) = Tree::load(&file, work).unwrap();
        assert_eq!((loaded.dirs, generation.as_str()), (tree.dirs, "g1"));
        assert!(Tree::load(&file, Path::new("/other")).is_none());

        let content = std::fs::read(&file).unwrap();
        for at in [0, 20, 60, content.len() - 1] {
            let mut damaged = content.clone();
            damaged[at] ^= 1;
            std::fs::write(&file, damaged).unwrap();
            assert!(Tree::load(&file, work).is_none(), "byte {at}");
        }
        std::fs::write(&file, &content[..content.len() - 1]).unwrap();
        assert!(Tree::load(&file, work).is_none());
    }

    #[test]
    fn records_without_their_object_need_a_new_copy() {
        let mut tree = sample();
        let dir = RelPath::parse(b"d/e").unwrap();
        tree.forget_missing(&HashSet::from([ObjectId::of(b"x")]));
        assert!(!tree.dirs[&dir].records[0].settled);
        assert!(tree.dirs[&dir].records[1].settled);
        tree.forget_missing(&HashSet::from([ObjectId::of(b"node")]));
        assert!(tree.dirs.is_empty());
    }
}
