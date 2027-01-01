//! Read only the requested ranges. Each block is a complete content-addressed
//! object; recipes can reference blocks, never other recipes.

use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use super::catalog::Hit;
use super::format::{Entry, Kind, damaged, unavailable};
use super::{CopyError, Hasher, ObjectError, ObjectId, Store, copy_and_hash};
use crate::engine::block;

#[derive(Default)]
pub(super) struct Input {
    open: Option<(Arc<Path>, File)>,
}

pub(super) fn payload(file: &mut File, entry: Entry) -> io::Result<Vec<u8>> {
    let mut data = vec![0; entry.stored as usize];
    file.seek(SeekFrom::Start(entry.offset.into()))?;
    file.read_exact(&mut data)?;
    Ok(data)
}

pub(super) fn decode(entry: Entry, data: Vec<u8>) -> io::Result<Vec<u8>> {
    let raw = match entry.kind {
        Kind::Recipe => {
            if ObjectId::of(&data[32..]).as_bytes() != &data[..32] {
                return Err(damaged());
            }
            return Ok(data);
        }
        Kind::Raw => data,
        Kind::Compressed => block::decompress(&data, entry.size as usize).ok_or_else(damaged)?,
    };
    if raw.len() as u64 != entry.size || ObjectId::of(&raw) != entry.id {
        return Err(damaged());
    }
    Ok(raw)
}

pub(super) fn chunks(recipe: &[u8]) -> impl Iterator<Item = ObjectId> + '_ {
    recipe[32..]
        .as_chunks::<32>()
        .0
        .iter()
        .copied()
        .map(ObjectId::from_bytes)
}

impl Input {
    pub fn read(&mut self, hit: &Hit) -> io::Result<Vec<u8>> {
        if self.open.as_ref().is_none_or(|(path, _)| *path != hit.path) {
            let file = File::open(&hit.path)?;
            if file.metadata()?.len() != hit.len {
                return Err(damaged());
            }
            self.open = Some((hit.path.clone(), file));
        }
        let file = &mut self.open.as_mut().unwrap().1;
        decode(hit.entry, payload(file, hit.entry)?)
    }

    fn lookup(&mut self, store: &Store, id: &ObjectId) -> io::Result<Option<(Entry, Vec<u8>)>> {
        let mut before = None;
        let mut invalid = false;
        while let Some(hit) = store.packs.find(id, before.as_deref())? {
            if hit.entry.damaged {
                invalid = true;
                before = Some(hit.path);
                continue;
            }
            match self.read(&hit) {
                Ok(data) => {
                    if !hit.entry.checked {
                        store.packs.checked(&hit, true);
                    }
                    return Ok(Some((hit.entry, data)));
                }
                Err(err) if unavailable(&err) => {
                    invalid |= err.kind() != io::ErrorKind::NotFound;
                    store.packs.checked(&hit, false);
                    before = Some(hit.path);
                }
                Err(err) => return Err(err),
            }
        }
        if invalid { Err(damaged()) } else { Ok(None) }
    }

    fn copy(
        &mut self,
        store: &Store,
        entry: Entry,
        bytes: &[u8],
        target: &mut dyn Write,
    ) -> Result<(), ObjectError> {
        if entry.kind != Kind::Recipe {
            return target.write_all(bytes).map_err(ObjectError::Io);
        }
        let mut hash = Hasher::default();
        let mut remaining = entry.size;
        for id in chunks(bytes) {
            let mut piece = self.lookup(store, &id);
            if !matches!(piece, Ok(Some(_))) {
                store.packs.refresh().map_err(ObjectError::Io)?;
                piece = self.lookup(store, &id);
            }
            let part = match piece {
                Ok(Some((part, data))) if part.kind != Kind::Recipe && part.size <= remaining => {
                    data
                }
                Err(err) if !unavailable(&err) => return Err(ObjectError::Io(err)),
                _ => return Err(ObjectError::Damaged(entry.id)),
            };
            remaining -= part.len() as u64;
            hash.update(&part);
            target.write_all(&part).map_err(ObjectError::Io)?;
        }
        if remaining != 0 || hash.finish() != entry.id {
            return Err(ObjectError::Damaged(entry.id));
        }
        Ok(())
    }
}

impl Store {
    /// Copies an object to `target` and checks its content on the way.
    pub fn copy_to(&self, id: &ObjectId, target: &mut dyn Write) -> Result<(), ObjectError> {
        let mut input = Input::default();
        let mut invalid = false;
        for retry in [false, true] {
            if retry {
                // A different process may have published or compacted it.
                self.packs.refresh().map_err(ObjectError::Io)?;
            }
            match input.lookup(self, id) {
                Ok(Some((entry, data))) => return input.copy(self, entry, &data, target),
                Ok(None) => {}
                Err(err) if unavailable(&err) => invalid = true,
                Err(err) => return Err(ObjectError::Io(err)),
            }
            match File::open(self.path(id)) {
                Ok(mut file) => return copy_loose(&mut file, id, target),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(ObjectError::Io(err)),
            }
        }
        Err(if invalid {
            ObjectError::Damaged(*id)
        } else {
            ObjectError::Missing(*id)
        })
    }

    pub fn read(&self, id: &ObjectId) -> Result<Vec<u8>, ObjectError> {
        let mut content = Vec::new();
        self.copy_to(id, &mut content)?;
        Ok(content)
    }

    pub fn verify(&self, id: &ObjectId) -> Result<(), ObjectError> {
        self.copy_to(id, &mut io::sink())
    }

    pub fn sync(&self, id: &ObjectId) -> io::Result<()> {
        match self.sync_current(id) {
            Err(err) if unavailable(&err) => {
                self.packs.refresh()?;
                self.sync_current(id)
            }
            result => result,
        }
    }

    fn sync_current(&self, id: &ObjectId) -> io::Result<()> {
        let mut input = Input::default();
        let Some(hit) = self.member(&mut input, id, true)? else {
            return sync_file(&self.path(id), None);
        };
        if hit.entry.kind == Kind::Recipe {
            let mut synced = HashSet::from([hit.path.clone()]);
            for chunk in chunks(&input.read(&hit)?) {
                let part = self
                    .member(&mut input, &chunk, false)?
                    .ok_or_else(damaged)?;
                if synced.insert(part.path.clone()) {
                    sync_file(&part.path, Some(part.len))?;
                }
            }
        }
        sync_file(&hit.path, Some(hit.len))
    }
}

fn sync_file(path: &Path, expected: Option<u64>) -> io::Result<()> {
    // Windows syncs only a handle that can write.
    let file = OpenOptions::new()
        .read(true)
        .write(cfg!(windows))
        .open(path)?;
    if let Some(expected) = expected
        && file.metadata()?.len() != expected
    {
        return Err(damaged());
    }
    file.sync_all()
}

fn copy_loose(source: &mut File, id: &ObjectId, target: &mut dyn Write) -> Result<(), ObjectError> {
    let mut buffer = vec![0; 16 * 1024];
    let (actual, _) = copy_and_hash(source, target, &mut buffer).map_err(|err| match err {
        CopyError::Source(err) | CopyError::Store(err) => ObjectError::Io(err),
    })?;
    if actual == *id {
        Ok(())
    } else {
        Err(ObjectError::Damaged(*id))
    }
}
