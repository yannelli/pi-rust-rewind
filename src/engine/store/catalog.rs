//! Pack membership is the directory itself. No separately published catalog can
//! hide a segment after a crash or lose another writer's updates.

mod lookup;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{self, File, Metadata};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use super::format::{Entry, Index, unavailable};
use super::{ObjectId, Store};

const INDEX_BUDGET: usize = 16 * 1024 * 1024;
const FILTER_BUDGET: usize = 8 * 1024 * 1024;
const DIRECT_LIMIT: usize = 65_536;

pub(super) struct Packs {
    pub dir: PathBuf,
    catalog: Mutex<Catalog>,
    version: AtomicU64,
}

#[derive(Default)]
struct Catalog {
    packs: BTreeMap<Arc<Path>, Pack>,
    direct: HashMap<ObjectId, Arc<Path>>,
    larger: BTreeSet<Arc<Path>>,
    filters: usize,
    resident: usize,
    clock: u64,
    revision: u64,
}

struct Pack {
    stamp: Stamp,
    index: Option<Index>,
    entries: Option<Arc<Vec<Entry>>>,
    suspect: bool,
    last_used: u64,
}

#[derive(PartialEq)]
struct Stamp {
    len: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, i64, i64),
}

impl Stamp {
    fn of(meta: &Metadata) -> io::Result<Self> {
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: {
                use std::os::unix::fs::MetadataExt;
                (meta.ino(), meta.ctime(), meta.ctime_nsec())
            },
        })
    }
}

pub(super) struct Hit {
    pub path: Arc<Path>,
    pub entry: Entry,
    pub len: u64,
}

impl Packs {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            catalog: Mutex::default(),
            version: AtomicU64::new(0),
        }
    }

    fn catalog(&self) -> MutexGuard<'_, Catalog> {
        self.catalog.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn version(&self) -> u64 {
        self.version.load(Ordering::Acquire)
    }

    pub fn largest(&self) -> Option<Arc<Vec<Entry>>> {
        self.catalog()
            .packs
            .values()
            .filter_map(|p| p.entries.as_ref())
            .max_by_key(|entries| entries.len())
            .cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.catalog().packs.is_empty()
    }

    pub fn paths(&self) -> Vec<Arc<Path>> {
        self.catalog().packs.keys().cloned().collect()
    }

    pub fn refresh(&self) -> io::Result<u64> {
        let mut catalog = self.catalog();
        let mut seen = HashSet::new();
        let files = match fs::read_dir(&self.dir) {
            Ok(files) => Some(files),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(err) => return Err(err),
        };
        for file in files.into_iter().flatten() {
            let file = file?;
            let path = file.path();
            if path.extension().is_none_or(|ext| ext != "pack") {
                continue;
            }
            let meta = match file.metadata() {
                Ok(meta) if meta.is_file() => meta,
                Ok(_) => continue,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let stamp = Stamp::of(&meta)?;
            let path = Arc::<Path>::from(path);
            seen.insert(path.clone());
            if catalog.packs.get(&path).is_some_and(|p| p.stamp == stamp) {
                continue;
            }
            let available = FILTER_BUDGET.saturating_sub(catalog.filters);
            let read = File::open(&path).and_then(|mut f| {
                let index = Index::open(&mut f, stamp.len, available)?;
                let entries = (index.count < 64 && catalog.direct.len() < DIRECT_LIMIT)
                    .then(|| index.entries(&mut f))
                    .transpose()?;
                Ok((Some(index), entries))
            });
            let (index, entries) = match read {
                Ok(pair) => pair,
                Err(err) if unavailable(&err) => (None, None),
                Err(err) => return Err(err),
            };
            // A changed timestamp is a reason to recheck bytes, not proof of loss.
            let written = path
                .file_stem()
                .and_then(|s| s.to_str())
                .and_then(|name| name.split_once('-'))
                .and_then(|(time, _)| u128::from_str_radix(time, 16).ok());
            let modified = stamp
                .modified
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .map(|d| d.as_nanos());
            let suspect = catalog.packs.contains_key(&path) || written != modified;
            catalog.remove(&path);
            catalog.insert(path, stamp, index, entries, suspect);
            self.version.fetch_add(1, Ordering::Release);
        }
        let gone: Vec<_> = catalog
            .packs
            .keys()
            .filter(|p| !seen.contains(*p))
            .cloned()
            .collect();
        for path in gone {
            catalog.remove(&path);
            self.version.fetch_add(1, Ordering::Release);
        }
        Ok(catalog.revision)
    }

    pub fn published(&self, path: PathBuf, index: Index, entries: Vec<Entry>) -> io::Result<()> {
        let stamp = Stamp::of(&fs::metadata(&path)?)?;
        let mut catalog = self.catalog();
        catalog.remove(&path);
        catalog.insert(path.into(), stamp, Some(index), Some(entries), false);
        self.version.fetch_add(1, Ordering::Release);
        Ok(())
    }

    /// Try a different copy after an invalid payload. The pathname is a cursor,
    /// not an assumption that a particular pack is still in the directory.
    pub fn find(&self, id: &ObjectId, before: Option<&Path>) -> io::Result<Option<Hit>> {
        let mut catalog = self.catalog();
        let result = catalog.find(id, before);
        catalog.evict();
        result
    }

    pub fn checked(&self, hit: &Hit, valid: bool) {
        let mut catalog = self.catalog();
        if let Some(pack) = catalog.packs.get_mut(&hit.path)
            && let Some(entries) = &mut pack.entries
            && let Ok(at) = entries.binary_search_by_key(&hit.entry.id, |entry| entry.id)
        {
            let entry = &mut Arc::make_mut(entries)[at];
            let changed = !valid && !entry.damaged;
            entry.checked = valid;
            entry.damaged = !valid;
            if changed {
                catalog.revision += 1;
                self.version.fetch_add(1, Ordering::Release);
            }
        }
    }
}

impl Store {
    pub(in crate::engine) fn refresh_packs(&self) -> io::Result<u64> {
        self.packs.refresh()
    }
}
