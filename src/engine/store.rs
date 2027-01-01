//! The object store: immutable packs and loose objects addressed by SHA-256, shared by all
//! sessions, workspaces, and pi processes of one agent directory.

mod batch;
mod catalog;
mod check;
mod format;
mod read;
mod reclaim;
mod regions;
mod scanned;
mod segment;
#[cfg(test)]
mod tests;

use std::fmt;
use std::fs::{self, File};
use std::hash::{BuildHasher, Hasher as _};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::Ordering};

use super::files::{self, Durability};
use super::id::{Hasher, ObjectId};
use super::node::Node;
pub use check::object_id;

/// Files up to this size are read as a whole, so an object that exists costs no write.
const SMALL: u64 = 1024 * 1024;
const PIECE: usize = 256 * 1024;
// At least 16 KiB per region except the tail. Leave room for the recipe checksum.
const PACK_LIMIT: u64 = (format::MAX_PAYLOAD as u64 / 32 - 1) * 16 * 1024;

pub struct Store {
    root: PathBuf,
    packs: Arc<catalog::Packs>,
    batch: Option<batch::Batch>,
}

#[derive(Debug)]
pub enum ObjectError {
    Missing(ObjectId),
    /// The content does not match the id.
    Damaged(ObjectId),
    Io(io::Error),
}

impl fmt::Display for ObjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ObjectError::Missing(id) => write!(f, "object {id} is missing from the store"),
            ObjectError::Damaged(id) => write!(f, "object {id} in the store is damaged"),
            ObjectError::Io(err) => err.fmt(f),
        }
    }
}

/// Tells a file that cannot be read from a store that cannot be written.
#[derive(Debug)]
pub enum CopyError {
    Source(io::Error),
    Store(io::Error),
}

impl fmt::Display for CopyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CopyError::Source(err) | CopyError::Store(err) => err.fmt(f),
        }
    }
}

/// A lock on the store. `None` when the file system has no locks; cleanup never runs there.
pub struct StoreLock(#[allow(dead_code)] Option<File>);

impl Store {
    pub fn open(root: PathBuf) -> io::Result<Store> {
        files::create_private_dir(&root.join("objects"))?;
        let packs = Arc::new(catalog::Packs::new(root.join("packs")));
        packs.refresh()?;
        Ok(Store {
            root,
            packs,
            batch: None,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.root.join("objects")
    }

    fn path(&self, id: &ObjectId) -> PathBuf {
        let hex = id.hex();
        let hex = std::str::from_utf8(&hex).expect("hex is ASCII");
        let capacity = self.root.as_os_str().len() + "/objects//".len() + hex.len();
        let mut path = PathBuf::with_capacity(capacity);
        path.push(&self.root);
        path.push("objects");
        path.push(&hex[..2]);
        path.push(&hex[2..]);
        path
    }

    /// Changes when objects were removed, so a scan cache knows when to look at them again.
    pub fn generation(&self) -> io::Result<String> {
        let path = self.root.join("id");
        match fs::read_to_string(&path) {
            Ok(id) if !id.is_empty() => Ok(id),
            Ok(_) => self.renew_generation(),
            Err(err) if err.kind() == io::ErrorKind::NotFound => self.renew_generation(),
            Err(err) => Err(err),
        }
    }

    pub fn renew_generation(&self) -> io::Result<String> {
        let id = random_id();
        files::write_atomic(&self.root.join("id"), id.as_bytes(), Durability::Synced)?;
        Ok(id)
    }

    /// Held by snapshots and restores. It waits while another process cleans up.
    pub fn share(&self) -> StoreLock {
        let path = self.root.join("lock");
        let lock = files::open_lock(&path).or_else(|err| {
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err);
            }
            files::create_private_dir(&self.objects_dir())?;
            files::open_lock(&path)
        });
        StoreLock(lock.and_then(|file| file.lock_shared().map(|()| file)).ok())
    }

    /// Held by cleanup. `None` when any process uses the store.
    pub fn try_own(&self) -> Option<StoreLock> {
        let file = files::open_lock(&self.root.join("lock")).ok()?;
        file.try_lock().ok()?;
        Some(StoreLock(Some(file)))
    }

    pub fn put(&self, content: &[u8]) -> io::Result<ObjectId> {
        if let Some(batch) = &self.batch
            && batch.enabled.load(Ordering::Relaxed)
            && content.len() as u64 <= PACK_LIMIT
        {
            return batch.put(self, content);
        }
        let id = ObjectId::of(content);
        if self.batch.is_none() && self.packs.find(&id, None)?.is_some() {
            let batch = self.scan_batch();
            batch.put(content)?;
            batch.publish()?;
            return Ok(id);
        }
        let path = self.path(&id);
        if self.has(&path, Some(content.len() as u64))? {
            return Ok(id);
        }
        let shard = path.parent().unwrap_or(&self.root);
        let (temp, mut file) = match files::create_temp(shard) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                files::create_private_dir(shard)?;
                files::create_temp(shard)?
            }
            other => other?,
        };
        let written = file.write_all(content);
        drop(file);
        self.finish(&temp, written, &path, &id, content.len() as u64)?;
        Ok(id)
    }

    /// Names a finished temporary file. Another process can win the race for the same content.
    fn finish(
        &self,
        temp: &Path,
        written: io::Result<()>,
        path: &Path,
        id: &ObjectId,
        len: u64,
    ) -> io::Result<()> {
        let result = written.and_then(|()| fs::rename(temp, path));
        if result.is_err() {
            let _ = fs::remove_file(temp);
            if self.has(path, Some(len)).unwrap_or(false) && self.verify(id).is_ok() {
                return Ok(());
            }
        }
        result
    }

    /// Copies content of `size` bytes. `buffer` keeps its memory between calls. Content with
    /// another size is an error: the file changes, or its file system reports a wrong size.
    pub fn put_file(
        &self,
        source: impl Read,
        size: u64,
        buffer: &mut Vec<u8>,
    ) -> Result<ObjectId, CopyError> {
        if size > SMALL && size <= PACK_LIMIT {
            if let Some(batch) = &self.batch {
                return batch.large(self, source, size, buffer);
            }
            if !self.packs.is_empty() {
                let batch = self.scan_batch();
                let id = batch.put_file(source, size, buffer)?;
                batch.publish().map_err(CopyError::Store)?;
                return Ok(id);
            }
        }
        // One byte more shows that there is more, also when a file grows without end.
        let limit = size
            .checked_add(1)
            .ok_or_else(|| CopyError::Source(size_changed()))?;
        let mut source = source.take(limit);
        let id = if size > SMALL {
            self.put_large(&mut source, buffer)?
        } else {
            buffer.clear();
            buffer.reserve(size as usize + 1);
            source.read_to_end(buffer).map_err(CopyError::Source)?;
            self.put(buffer).map_err(CopyError::Store)?
        };
        match source.limit() {
            1 => Ok(id),
            _ => Err(CopyError::Source(size_changed())),
        }
    }

    fn put_large(
        &self,
        source: &mut dyn Read,
        buffer: &mut Vec<u8>,
    ) -> Result<ObjectId, CopyError> {
        let created = files::create_temp(&self.objects_dir());
        let (temp, mut file) = created.map_err(CopyError::Store)?;
        buffer.resize(PIECE, 0);
        let copied = copy_and_hash(source, &mut file, buffer);
        drop(file);
        let (id, len) = copied.inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })?;
        let path = self.path(&id);
        let shard = files::create_private_dir(path.parent().unwrap_or(&self.root));
        self.finish(&temp, shard, &path, &id, len)
            .map_err(CopyError::Store)?;
        Ok(id)
    }

    pub fn read_node(&self, id: &ObjectId) -> Result<Node, ObjectError> {
        Node::decode(&self.read(id)?).ok_or(ObjectError::Damaged(*id))
    }

    /// Never unlink a whole pack for one damaged member. Its next good copy
    /// is published separately and other readers can still use its siblings.
    pub fn discard_damaged(&self, id: &ObjectId) {
        let packed = self.packs.find(id, None).ok().flatten();
        if let Some(hit) = &packed {
            self.packs.checked(hit, false);
        }
        if fs::remove_file(self.path(id)).is_ok() || packed.is_some() {
            let _ = self.renew_generation();
        }
    }
}

fn random_id() -> String {
    let random = || std::hash::RandomState::new().build_hasher().finish();
    format!("{:016x}{:016x}", random(), random())
}

fn size_changed() -> io::Error {
    io::Error::other("its size changed")
}

fn read_piece(source: &mut dyn Read, buffer: &mut [u8]) -> io::Result<usize> {
    loop {
        match source.read(buffer) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

fn copy_and_hash(
    source: &mut dyn Read,
    target: &mut dyn Write,
    buffer: &mut Vec<u8>,
) -> Result<(ObjectId, u64), CopyError> {
    let (mut hasher, mut total) = (Hasher::default(), 0);
    loop {
        let len = read_piece(source, buffer).map_err(CopyError::Source)?;
        if len == 0 {
            return Ok((hasher.finish(), total));
        }
        hasher.update(&buffer[..len]);
        target.write_all(&buffer[..len]).map_err(CopyError::Store)?;
        total += len as u64;
        if len == buffer.len() && len < PIECE {
            buffer.resize(PIECE, 0);
        }
    }
}
