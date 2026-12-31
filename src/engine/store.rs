//! The object store: immutable files named by the SHA-256 of their content, shared by all
//! sessions, workspaces, and pi processes of one agent directory.

use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::hash::{BuildHasher, Hasher as _};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use super::files::{self, Durability};
use super::id::{Hasher, ObjectId};
use super::node::Node;

/// Files up to this size are read as a whole, so an object that exists costs no write.
const SMALL: u64 = 1024 * 1024;
const PIECE: usize = 256 * 1024;

pub struct Store {
    root: PathBuf,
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
        Ok(Store { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn objects_dir(&self) -> PathBuf {
        self.root.join("objects")
    }

    fn path(&self, id: &ObjectId) -> PathBuf {
        let hex = id.to_string();
        let mut path = self.objects_dir();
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
        let random = || std::hash::RandomState::new().build_hasher().finish();
        let id = format!("{:016x}{:016x}", random(), random());
        files::write_atomic(&self.root.join("id"), id.as_bytes(), Durability::Synced)?;
        Ok(id)
    }

    /// Held by snapshots and restores. It waits while another process cleans up.
    pub fn share(&self) -> StoreLock {
        let lock = files::open_lock(&self.root.join("lock"));
        StoreLock(lock.and_then(|file| file.lock_shared().map(|()| file)).ok())
    }

    /// Held by cleanup. `None` when any process uses the store.
    pub fn try_own(&self) -> Option<StoreLock> {
        let file = files::open_lock(&self.root.join("lock")).ok()?;
        file.try_lock().ok()?;
        Some(StoreLock(Some(file)))
    }

    /// Whether the object exists with this size. A file that a power failure cut short does not
    /// count, so it is written again.
    fn has(&self, path: &Path, len: u64) -> io::Result<bool> {
        match fs::metadata(path) {
            Ok(meta) => Ok(meta.len() == len),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    pub fn put(&self, content: &[u8]) -> io::Result<ObjectId> {
        let id = ObjectId::of(content);
        let path = self.path(&id);
        if self.has(&path, content.len() as u64)? {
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
        self.finish(&temp, written, &path, content.len() as u64)?;
        Ok(id)
    }

    /// Names a finished temporary file. Another process can win the race for the same content.
    fn finish(
        &self,
        temp: &Path,
        written: io::Result<()>,
        path: &Path,
        len: u64,
    ) -> io::Result<()> {
        let result = written.and_then(|()| fs::rename(temp, path));
        if result.is_err() {
            let _ = fs::remove_file(temp);
            if self.has(path, len).unwrap_or(false) {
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
        // One byte more shows that there is more, also when a file grows without end.
        let mut source = source.take(size + 1);
        let id = if size > SMALL {
            self.put_large(&mut source, buffer)?
        } else {
            buffer.clear();
            source.read_to_end(buffer).map_err(CopyError::Source)?;
            self.put(buffer).map_err(CopyError::Store)?
        };
        match source.limit() {
            1 => Ok(id),
            _ => Err(CopyError::Source(io::Error::other("its size changed"))),
        }
    }

    fn put_large(
        &self,
        source: &mut dyn Read,
        buffer: &mut Vec<u8>,
    ) -> Result<ObjectId, CopyError> {
        let created = files::create_temp(&self.objects_dir());
        let (temp, mut file) = created.map_err(CopyError::Store)?;
        let copied = copy_and_hash(source, &mut file, buffer);
        drop(file);
        let (id, len) = copied.inspect_err(|_| {
            let _ = fs::remove_file(&temp);
        })?;
        let path = self.path(&id);
        let shard = files::create_private_dir(path.parent().unwrap_or(&self.root));
        self.finish(&temp, shard, &path, len)
            .map_err(CopyError::Store)?;
        Ok(id)
    }

    /// Copies an object to `target` and checks its content on the way.
    pub fn copy_to(&self, id: &ObjectId, target: &mut dyn Write) -> Result<(), ObjectError> {
        let mut source = self.open_object(id)?;
        let mut hasher = Hasher::default();
        let mut buffer = vec![0; PIECE];
        loop {
            let len = read_piece(&mut source, &mut buffer).map_err(ObjectError::Io)?;
            if len == 0 {
                break;
            }
            hasher.update(&buffer[..len]);
            target.write_all(&buffer[..len]).map_err(ObjectError::Io)?;
        }
        if hasher.finish() == *id {
            return Ok(());
        }
        Err(ObjectError::Damaged(*id))
    }

    pub fn read(&self, id: &ObjectId) -> Result<Vec<u8>, ObjectError> {
        let mut content = Vec::new();
        self.copy_to(id, &mut content)?;
        Ok(content)
    }

    pub fn read_node(&self, id: &ObjectId) -> Result<Node, ObjectError> {
        Node::decode(&self.read(id)?).ok_or(ObjectError::Damaged(*id))
    }

    pub fn verify(&self, id: &ObjectId) -> Result<(), ObjectError> {
        self.copy_to(id, &mut io::sink())
    }

    fn open_object(&self, id: &ObjectId) -> Result<File, ObjectError> {
        File::open(self.path(id)).map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => ObjectError::Missing(*id),
            _ => ObjectError::Io(err),
        })
    }

    /// Puts the object on the disk, so it survives a power failure.
    pub fn sync(&self, id: &ObjectId) -> io::Result<()> {
        let mut options = OpenOptions::new();
        // Windows syncs only a handle that can write.
        options.read(true).write(cfg!(windows));
        options.open(self.path(id))?.sync_all()
    }

    /// Removes an object whose content does not match its id. The next scan writes it again when
    /// a file still has the content.
    pub fn discard_damaged(&self, id: &ObjectId) {
        if fs::remove_file(self.path(id)).is_ok() {
            let _ = self.renew_generation();
        }
    }

    /// The ids of all objects.
    pub fn ids(&self) -> io::Result<HashSet<ObjectId>> {
        let mut ids = HashSet::new();
        for shard in fs::read_dir(self.objects_dir())? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            let start = shard.file_name();
            for object in fs::read_dir(shard.path())? {
                let name = object?.file_name();
                ids.extend(object_id(&start, &name));
            }
        }
        Ok(ids)
    }
}

/// The id of the object file `name` in the directory `shard`.
pub fn object_id(shard: &std::ffi::OsStr, name: &std::ffi::OsStr) -> Option<ObjectId> {
    ObjectId::parse(&format!("{}{}", shard.to_str()?, name.to_str()?))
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
    target: &mut File,
    buffer: &mut Vec<u8>,
) -> Result<(ObjectId, u64), CopyError> {
    buffer.resize(PIECE, 0);
    let (mut hasher, mut total) = (Hasher::default(), 0);
    loop {
        let len = read_piece(source, buffer).map_err(CopyError::Source)?;
        if len == 0 {
            return Ok((hasher.finish(), total));
        }
        hasher.update(&buffer[..len]);
        target.write_all(&buffer[..len]).map_err(CopyError::Store)?;
        total += len as u64;
    }
}
