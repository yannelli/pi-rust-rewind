//! Recheck the objects of one workspace after a restart or cleanup.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::Path;

use super::{ObjectId, Store};
use crate::engine::pool;

/// The cached ids under one two-digit prefix, with file sizes when known.
type Shard = HashMap<ObjectId, Option<u64>>;

impl Store {
    pub(in crate::engine) fn missing(
        &self,
        objects: impl Iterator<Item = (ObjectId, Option<u64>)>,
    ) -> io::Result<HashSet<ObjectId>> {
        let mut shards = vec![Shard::new(); 256];
        for (id, size) in objects {
            let shard = &mut shards[id.as_bytes()[0] as usize];
            let known = shard.entry(id).or_default();
            if size.is_some() {
                *known = size;
            }
        }
        shards.retain(|shard| !shard.is_empty());
        let mut missing = HashSet::new();
        for result in pool::map(&shards, |shard| self.missing_in(shard)) {
            missing.extend(result?);
        }
        Ok(missing)
    }

    fn missing_in(&self, shard: &Shard) -> io::Result<Vec<ObjectId>> {
        if !cfg!(any(windows, feature = "portable-dir")) {
            return self.check_paths(shard);
        }
        // Windows directory entries already carry size and type. Bound the listing when most
        // objects belong to other workspaces and look up only the remaining ids individually.
        let mut dir = self.path(shard.keys().next().unwrap());
        dir.pop();
        let prefix = dir.file_name().unwrap();
        let mut entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(shard.keys().copied().collect());
            }
            Err(err) => return Err(err),
        };
        let mut pending = shard.clone();
        for _ in 0..8 * shard.len() {
            let Some(entry) = entries.next() else {
                return Ok(pending.into_keys().collect());
            };
            let entry = entry?;
            if let Some(id) = object_id(prefix, &entry.file_name())
                && let Some(size) = pending.get(&id)
                && matches_object(&entry.metadata()?, *size)
            {
                pending.remove(&id);
                if pending.is_empty() {
                    return Ok(Vec::new());
                }
            }
        }
        self.check_paths(&pending)
    }

    fn check_paths(&self, shard: &Shard) -> io::Result<Vec<ObjectId>> {
        let mut missing = Vec::new();
        for (id, size) in shard {
            if !self.has(&self.path(id), *size)? {
                missing.push(*id);
            }
        }
        Ok(missing)
    }

    /// A file cut short by a power failure does not count, so it is written again.
    pub(super) fn has(&self, path: &Path, size: Option<u64>) -> io::Result<bool> {
        match fs::symlink_metadata(path) {
            Ok(meta) => Ok(matches_object(&meta, size)),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    }

    #[cfg(test)]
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

fn matches_object(meta: &fs::Metadata, size: Option<u64>) -> bool {
    meta.is_file() && size.is_none_or(|size| size == meta.len())
}

/// The id of the object file `name` in the directory `shard`.
pub fn object_id(shard: &OsStr, name: &OsStr) -> Option<ObjectId> {
    if shard.len() != 2 || name.len() != 62 {
        return None;
    }
    let mut hex = [0; 64];
    hex[..2].copy_from_slice(shard.as_encoded_bytes());
    hex[2..].copy_from_slice(name.as_encoded_bytes());
    ObjectId::parse(std::str::from_utf8(&hex).ok()?)
}
