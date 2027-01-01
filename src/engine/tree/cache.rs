//! Version 2 stores only the stat data in each directory's node order. Directory paths
//! and ids let us load the nodes in parallel. A bad node invalidates the whole cache.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use super::{DirRecord, Item, ObjectId, Record, RelPath, Stat, Tree, legacy, packed};
use crate::engine::codec::{Reader, Writer};
use crate::engine::files::{self, Durability};
use crate::engine::pool;
use crate::engine::store::Store;

const MAGIC: &[u8] = b"pi-rewind scan 2\n";
// An oversized advisory cache costs a fresh scan, not an unbounded allocation.
const MAX_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000_000;

impl Tree {
    /// Writes the tree for the next session. Only a complete scan has a root node.
    pub fn save(&self, path: &Path, workspace: &Path, generation: &str) -> io::Result<()> {
        let compact = self.dirs.contains_key(&RelPath::default());
        let bytes = self.serialize(workspace, generation, compact)?;
        files::write_atomic(path, &bytes, Durability::Cached)
    }

    pub(super) fn serialize(
        &self,
        workspace: &Path,
        generation: &str,
        compact: bool,
    ) -> io::Result<Vec<u8>> {
        let magic = if compact { MAGIC } else { legacy::MAGIC };
        let mut out = Writer(magic.to_vec());
        out.raw(&[0; 32]);
        let body = out.0.len();
        out.bytes(workspace.as_os_str().as_encoded_bytes());
        out.bytes(generation.as_bytes());
        let mut dirs: Vec<_> = self.dirs.iter().collect();
        dirs.sort_unstable_by_key(|(path, _)| *path);
        if compact {
            out.u64(dirs.len() as u64);
        }
        for (path, dir) in dirs {
            out.bytes(path.as_bytes());
            out.raw(dir.node.as_bytes());
            out.u32(u32::try_from(dir.records.len()).map_err(io::Error::other)?);
            if compact {
                let at = out.0.len();
                out.u32(0);
                packed::encode(&dir.records, &mut out);
                let len = u32::try_from(out.0.len() - at - 4).map_err(io::Error::other)?;
                out.0[at..at + 4].copy_from_slice(&len.to_le_bytes());
            } else {
                legacy::encode(&dir.records, &mut out);
            }
        }
        let checksum = ObjectId::of(&out.0[body..]);
        out.0[magic.len()..body].copy_from_slice(checksum.as_bytes());
        Ok(out.0)
    }

    /// Returns the saved scan and its generation. The engine checks the generation and
    /// missing objects on every reopen, even when all the directory nodes are intact.
    pub fn load_from(path: &Path, workspace: &Path, store: &Store) -> Option<(Tree, String)> {
        load(path, workspace, Some(store))
    }

    #[cfg(test)]
    pub fn load(path: &Path, workspace: &Path) -> Option<(Tree, String)> {
        load(path, workspace, None)
    }
}

fn load(path: &Path, workspace: &Path, store: Option<&Store>) -> Option<(Tree, String)> {
    let file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(len + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != len {
        return None;
    }
    let compact = bytes.starts_with(MAGIC);
    let magic = if compact { MAGIC } else { legacy::MAGIC };
    let mut input = Reader(bytes.strip_prefix(magic)?);
    let checksum = ObjectId::from_bytes(input.array()?);
    if ObjectId::of(input.0) != checksum
        || input.bytes()? != workspace.as_os_str().as_encoded_bytes()
    {
        return None;
    }
    let generation = std::str::from_utf8(input.bytes()?).ok()?;
    if generation.is_empty() {
        return None;
    }
    let tree = if compact {
        decode(input, store?)?
    } else {
        legacy::decode(input)?
    };
    Some((tree, generation.to_owned()))
}

struct Directory<'a> {
    path: RelPath,
    node: ObjectId,
    count: usize,
    data: &'a [u8],
}

impl Directory<'_> {
    fn read(&self, store: &Store) -> Option<Arc<DirRecord>> {
        let node = store.read_node(&self.node).ok()?;
        if node.entries().len() != self.count {
            return None;
        }
        let mut input = Reader(self.data);
        let mut previous = Stat::default();
        let mut records = Vec::with_capacity(self.count);
        for (name, item) in node.entries() {
            let (stat, settled) = packed::decode(&mut input, previous)?;
            previous = stat;
            records.push(Record {
                name: name.clone(),
                item: *item,
                stat,
                settled,
            });
        }
        input.is_empty().then(|| {
            Arc::new(DirRecord {
                node: self.node,
                records,
            })
        })
    }
}

fn decode(mut input: Reader<'_>, store: &Store) -> Option<Tree> {
    let count = usize::try_from(input.u64()?).ok()?;
    let mut budget = MAX_ENTRIES.checked_sub(count)?;
    let mut dirs = Vec::<Directory<'_>>::new();
    for _ in 0..count {
        let path = RelPath::parse(input.bytes()?)?;
        if dirs.last().is_some_and(|prev| prev.path >= path) {
            return None;
        }
        let node = ObjectId::from_bytes(input.array()?);
        let count = input.u32()? as usize;
        let data = input.bytes()?;
        // Each entry has at least a flag byte. Never allocate from a saved count alone.
        budget = budget.checked_sub(count)?;
        if count > data.len() {
            return None;
        }
        dirs.push(Directory {
            path,
            node,
            count,
            data,
        });
    }
    if !input.is_empty() || !dirs.first()?.path.is_root() {
        return None;
    }
    let load = |dir: &Directory<'_>| dir.read(store);
    let records = if dirs.len() < 8 {
        dirs.iter().map(load).collect()
    } else {
        pool::map(&dirs, load)
    };
    let mut tree = Tree::default();
    for (dir, records) in dirs.into_iter().zip(records) {
        tree.dirs.insert(dir.path, records?);
    }
    let mut reachable = 1;
    for (path, dir) in &tree.dirs {
        for record in &dir.records {
            if let Item::Dir { id, .. } = record.item {
                if tree.dirs.get(&path.join(&record.name))?.node != id {
                    return None;
                }
                reachable += 1;
            }
        }
    }
    (reachable == count).then_some(tree)
}
