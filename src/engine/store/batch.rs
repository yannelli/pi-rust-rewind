//! One scan writes directly into a segment. Hashing and compression happen
//! outside the writer lock, on the scan workers.

use std::fs::{self, File};
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::format::{Entry, Kind, MAX_PAYLOAD, unavailable};
use super::read::Input;
use super::segment::Segment;
use super::{
    CopyError, Hasher, ObjectId, PIECE, SMALL, Store, files, read_piece, regions, size_changed,
};
use crate::engine::block;

pub(super) struct Batch {
    pub enabled: AtomicBool,
    state: Mutex<State>,
    version: u64,
    largest: Option<Arc<Vec<Entry>>>,
    input: Mutex<Input>,
}

#[derive(Default)]
struct State {
    segment: Option<Segment>,
    lock: Option<File>,
    loose: Option<[bool; 256]>,
}

impl State {
    /// Only writers take this lock, and only on their first miss. Refresh after
    /// acquiring it in case a racing scan has just finished the same work.
    fn start(&mut self, store: &Store) -> io::Result<()> {
        let file = files::open_lock(&store.root.join("packs.lock"))?;
        let lock = match file.lock() {
            Ok(()) => Some(file),
            Err(err) if err.kind() == io::ErrorKind::Unsupported => None,
            Err(err) => return Err(err),
        };
        store.packs.refresh()?;
        let mut loose = [false; 256];
        let shards = fs::read_dir(store.objects_dir()).or_else(|err| {
            if err.kind() != io::ErrorKind::NotFound {
                return Err(err);
            }
            files::create_private_dir(&store.objects_dir())?;
            fs::read_dir(store.objects_dir())
        })?;
        for shard in shards {
            let name = shard?.file_name();
            if let Some(name) = name.to_str()
                && name.len() == 2
                && let Ok(prefix) = u8::from_str_radix(name, 16)
            {
                loose[prefix as usize] = true;
            }
        }
        self.lock = lock;
        self.loose = Some(loose);
        Ok(())
    }

    fn contains(&self, id: &ObjectId) -> bool {
        self.segment.as_ref().is_some_and(|s| s.contains(id))
    }
}

impl Batch {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reused(&self, store: &Store, id: &ObjectId, size: u64) -> io::Result<bool> {
        let mut before = None;
        while let Some(hit) = store.packs.find(id, before.as_deref())? {
            if hit.entry.size == size && !hit.entry.damaged {
                if hit.entry.checked {
                    return Ok(true);
                }
                let mut input = self.input.lock().unwrap_or_else(PoisonError::into_inner);
                match input.read(&hit) {
                    Ok(_) => {
                        store.packs.checked(&hit, true);
                        return Ok(true);
                    }
                    Err(err) if unavailable(&err) => store.packs.checked(&hit, false),
                    Err(err) => return Err(err),
                }
            }
            before = Some(hit.path);
        }
        Ok(false)
    }

    fn stage(
        &self,
        store: &Store,
        id: ObjectId,
        size: u64,
        data: &[u8],
        chunk: bool,
    ) -> io::Result<()> {
        let version = store.packs.version();
        if version == self.version
            && let Some(index) = &self.largest
            && let Ok(at) = index.binary_search_by_key(&id, |e| e.id)
            && index[at].checked
            && index[at].size == size
        {
            return Ok(());
        }
        if (version != 0 && self.reused(store, &id, size)?) || (chunk && self.state().contains(&id))
        {
            return Ok(());
        }
        let write = |compressed: Option<&[u8]>| {
            let (kind, payload) = match compressed {
                Some(bytes) if bytes.len() < data.len() => (Kind::Compressed, bytes),
                _ if size > SMALL => (Kind::Recipe, data),
                _ => (Kind::Raw, data),
            };
            let mut state = self.state();
            if state.loose.is_none() {
                state.start(store)?;
            }
            if state.contains(&id)
                || (version != store.packs.version() && self.reused(store, &id, size)?)
            {
                return Ok(());
            }
            // Chunk references never depend on retiring a legacy loose file.
            if !chunk
                && size <= SMALL
                && state.loose.as_ref().unwrap()[id.as_bytes()[0] as usize]
                && store.has(&store.path(&id), Some(size))?
            {
                return Ok(());
            }
            Segment::append(&mut state.segment, &store.packs, id, size, kind, payload)
        };
        if size <= SMALL {
            block::with_compressed(data, write)
        } else {
            write(None)
        }
    }

    pub fn put(&self, store: &Store, data: &[u8]) -> io::Result<ObjectId> {
        if data.len() as u64 > SMALL {
            return self
                .large(store, data, data.len() as u64, &mut Vec::new())
                .map_err(|err| match err {
                    CopyError::Store(err) | CopyError::Source(err) => err,
                });
        }
        let id = ObjectId::of(data);
        self.stage(store, id, data.len() as u64, data, false)?;
        Ok(id)
    }

    pub fn large(
        &self,
        store: &Store,
        source: impl Read,
        size: u64,
        buffer: &mut Vec<u8>,
    ) -> Result<ObjectId, CopyError> {
        self.enabled.store(true, Ordering::Relaxed);
        let mut source = source.take(size + 1);
        let mut hasher = Hasher::default();
        let mut recipe = vec![0; 32];
        buffer.resize(PIECE, 0);
        let (mut start, mut end) = (0, 0);
        let mut eof = false;
        loop {
            if !eof && end - start < regions::MAX {
                buffer.copy_within(start..end, 0);
                end -= start;
                start = 0;
                let n = read_piece(&mut source, &mut buffer[end..]).map_err(CopyError::Source)?;
                eof = n == 0;
                if source.limit() == 0 || (eof && source.limit() != 1) {
                    return Err(CopyError::Source(size_changed()));
                }
                end += n;
                continue;
            }
            if start == end {
                break;
            }
            let len = regions::next_len(&buffer[start..end]);
            let part = &buffer[start..start + len];
            start += len;
            hasher.update(part);
            let id = ObjectId::of(part);
            self.stage(store, id, len as u64, part, true)
                .map_err(CopyError::Store)?;
            if recipe.len() == MAX_PAYLOAD as usize {
                return Err(CopyError::Store(io::Error::other(
                    "object recipe too large",
                )));
            }
            recipe.extend(id.as_bytes());
        }
        let hash = ObjectId::of(&recipe[32..]);
        recipe[..32].copy_from_slice(hash.as_bytes());
        let id = hasher.finish();
        self.stage(store, id, size, &recipe, false)
            .map_err(CopyError::Store)?;
        Ok(id)
    }
}

impl Store {
    pub(in crate::engine) fn scan_batch(&self) -> Self {
        Store {
            root: self.root.clone(),
            packs: self.packs.clone(),
            batch: Some(Batch {
                enabled: AtomicBool::new(true),
                state: Mutex::default(),
                version: self.packs.version(),
                largest: self.packs.largest(),
                input: Mutex::default(),
            }),
        }
    }

    pub(in crate::engine) fn listed(&self, entries: usize) {
        if let Some(batch) = &self.batch
            && entries < 8
            && self.packs.is_empty()
            && batch.state().segment.is_none()
        {
            batch.enabled.store(false, Ordering::Relaxed);
        }
    }

    pub(in crate::engine) fn publish(self) -> io::Result<()> {
        if let Some(batch) = self.batch {
            let mut state = batch.state();
            if let Some(segment) = state.segment.take() {
                segment.publish(&self.packs)?;
            }
        }
        Ok(())
    }
}
