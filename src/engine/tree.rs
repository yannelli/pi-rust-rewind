//! The result of a scan in memory: what the workspace has now, with the stat data to notice
//! changes. The next scan uses it as its cache, also in a later session.

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use super::codec::{Reader, Writer};
use super::files::{self, Durability};
use super::id::ObjectId;
use super::node::{self, Item};
use super::path::{Name, RelPath};
use super::stat::{Stat, Time};

const MAGIC: &[u8] = b"pi-rewind scan 1\n";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub name: Name,
    pub item: Item,
    /// Of files and symlinks. `Default` for the rest.
    pub stat: Stat,
    /// Whether equal stat data proves that the content is the same.
    pub settled: bool,
}

#[derive(Debug, PartialEq, Eq)]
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
    /// Writes the tree for the next session. `generation` tells it whether objects were removed
    /// since. The checksum matters: a damaged file could name a wrong object for a file.
    pub fn save(&self, path: &Path, workspace: &Path, generation: &str) -> io::Result<()> {
        let mut out = Writer::default();
        out.bytes(workspace.as_os_str().as_encoded_bytes());
        out.bytes(generation.as_bytes());
        for (path, dir) in &self.dirs {
            out.bytes(path.as_bytes());
            out.raw(dir.node.as_bytes());
            out.u32(dir.records.len() as u32);
            dir.records
                .iter()
                .for_each(|record| record.encode(&mut out));
        }
        let mut content = MAGIC.to_vec();
        content.extend_from_slice(ObjectId::of(&out.0).as_bytes());
        content.append(&mut out.0);
        files::write_atomic(path, &content, Durability::Cached)
    }

    /// The saved tree and its generation; `None` when there is none for this workspace.
    pub fn load(path: &Path, workspace: &Path) -> Option<(Tree, String)> {
        let content = std::fs::read(path).ok()?;
        let mut input = Reader(content.strip_prefix(MAGIC)?);
        let checksum = ObjectId::from_bytes(input.array()?);
        if ObjectId::of(input.0) != checksum
            || input.bytes()? != workspace.as_os_str().as_encoded_bytes()
        {
            return None;
        }
        let generation = std::str::from_utf8(input.bytes()?).ok()?.to_owned();
        let mut tree = Tree::default();
        while !input.is_empty() {
            let path = RelPath::parse(input.bytes()?)?;
            let node = ObjectId::from_bytes(input.array()?);
            let count = input.u32()?;
            let records = (0..count).map(|_| Record::decode(&mut input));
            let records = records.collect::<Option<Vec<Record>>>()?;
            tree.dirs
                .insert(path, Arc::new(DirRecord { node, records }));
        }
        Some((tree, generation))
    }

    /// Whether both scans found the same files with the same stat data.
    pub fn is_same_as(&self, other: &Tree) -> bool {
        let is_known = |(path, dir): (&RelPath, &Arc<DirRecord>)| {
            let known = other.dirs.get(path);
            known.is_some_and(|known| Arc::ptr_eq(known, dir))
        };
        self.dirs.len() == other.dirs.len() && self.dirs.iter().all(is_known)
    }

    /// Forgets the records whose objects do not exist, so the next scan copies them again.
    pub fn retain_objects(&mut self, exists: impl Fn(&ObjectId) -> bool) {
        let is_known = |item: &Item| item.id().is_none_or(|id| exists(&id));
        self.dirs.retain(|_, dir| exists(&dir.node));
        for dir in self.dirs.values_mut() {
            if !dir.records.iter().all(|record| is_known(&record.item)) {
                let records = dir.records.iter().filter(|record| is_known(&record.item));
                *dir = Arc::new(DirRecord {
                    node: dir.node,
                    records: records.cloned().collect(),
                });
            }
        }
    }
}

impl Record {
    fn encode(&self, out: &mut Writer) {
        out.bytes(&self.name);
        self.item.encode(out);
        out.u8(u8::from(self.settled));
        out.u64(self.stat.size);
        out.u64(self.stat.inode);
        out.u32(self.stat.mode);
        for time in [self.stat.modified, self.stat.changed] {
            out.u64(time.seconds as u64);
            out.u32(time.nanos);
        }
    }

    fn decode(input: &mut Reader<'_>) -> Option<Record> {
        let name = input.bytes()?.to_vec();
        let item = Item::decode(input)?;
        let settled = input.u8()? == 1;
        let (size, inode, mode) = (input.u64()?, input.u64()?, input.u32()?);
        let mut time = || {
            Some(Time {
                seconds: input.u64()? as i64,
                nanos: input.u32()?,
            })
        };
        let (modified, changed) = (time()?, time()?);
        Some(Record {
            name,
            item,
            stat: Stat {
                size,
                modified,
                changed,
                inode,
                mode,
            },
            settled,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::node::{Mode, Reason};
    use pi_ext_e2e::TempDir;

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
    fn records_without_their_object_are_forgotten() {
        let mut tree = sample();
        let dir = RelPath::parse(b"d/e").unwrap();
        tree.retain_objects(|id| *id == ObjectId::of(b"node"));
        assert_eq!(tree.dirs[&dir].records.len(), 1);
        tree.retain_objects(|_| false);
        assert!(tree.dirs.is_empty());
    }
}
