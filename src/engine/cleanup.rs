//! Removes what no session uses any more, at most once a day. It runs only while no process
//! takes a snapshot or restores.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use super::files::{self, Durability, TEMP_PREFIX};
use super::id::ObjectId;
use super::journal::{self, Journal};
use super::node::Item;
use super::restore::now_millis;
use super::sessions::{self, Newest, SessionList};
use super::store::{ObjectError, Store, object_id};

pub const DAY: u64 = 24 * 60 * 60 * 1000;
/// How long a session file can be missing before its checkpoints go. It can be on a drive that
/// is not connected.
const GRACE: u64 = 7 * DAY;

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CleanupState {
    /// Unix milliseconds.
    last_run: u64,
    /// Repositories of old releases without a session file, and since when.
    pub missing_repositories: BTreeMap<String, u64>,
}

/// How many files went away.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cleaned {
    pub lists: usize,
    pub objects: usize,
}

pub struct Cleanup<'a> {
    pub store: &'a Store,
    pub now: u64,
    /// Set when a snapshot of this process waits for the store.
    pub stop: &'a AtomicBool,
}

impl Cleanup<'_> {
    pub fn is_due(&self) -> bool {
        self.now.saturating_sub(self.state().last_run) >= DAY
    }

    fn state_file(&self) -> PathBuf {
        self.store.root().join("cleanup.json")
    }

    fn state(&self) -> CleanupState {
        files::read_json(&self.state_file())
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// `None` when it is not due or another process uses the store. `repositories` cleans up
    /// after the old releases and keeps its notes in the state.
    pub fn run(&self) -> io::Result<Option<Cleaned>> {
        if !self.is_due() {
            return Ok(None);
        }
        let Some(_lock) = self.store.try_own() else {
            return Ok(None);
        };
        self.update_state(|state| state.last_run = self.now)?;
        self.clean().map(Some)
    }

    pub fn update_state(&self, change: impl FnOnce(&mut CleanupState)) -> io::Result<()> {
        let mut state = self.state();
        change(&mut state);
        files::write_json(&self.state_file(), &state, Durability::Cached)
    }

    /// The session files that the lists name.
    pub fn session_files(&self) -> io::Result<Vec<PathBuf>> {
        let mut named = Vec::new();
        for file in json_files(&sessions::dir(self.store.root()))? {
            let list = files::read_json::<SessionList>(&file)?;
            let session = list.and_then(|list| list.session_file);
            named.extend(session.map(PathBuf::from));
        }
        Ok(named)
    }

    fn clean(&self) -> io::Result<Cleaned> {
        self.store.refresh_packs()?;
        let mut cleaned = Cleaned::default();
        let mut roots = self.journal_roots()?;
        let mut workspaces = HashSet::new();
        for file in json_files(&sessions::dir(self.store.root()))? {
            match self.check_list(&file)? {
                Some(list) => {
                    workspaces.insert(list.workspace_key);
                    roots.extend(list.snapshots);
                    roots.extend(list.last_restore.map(|restore| restore.undo));
                    roots.extend(list.newest.iter().flat_map(objects_of));
                }
                None => cleaned.lists += 1,
            }
        }
        if let Some(mut used) = self.reachable(roots)?
            && let Some(packed) = self.store.reclaim(&mut used, self.now, self.stop)?
        {
            cleaned.objects = packed + self.sweep(&used)?;
        }
        self.remove_old_scans(&workspaces)?;
        Ok(cleaned)
    }

    /// A restore that did not finish needs its snapshots. An unreadable journal could name any
    /// object, so it ends the cleanup.
    fn journal_roots(&self) -> io::Result<BTreeSet<ObjectId>> {
        let mut roots = BTreeSet::new();
        for file in json_files(&journal::dir(self.store.root()))? {
            if let Some(journal) = files::read_json::<Journal>(&file)? {
                roots.extend([journal.undo, journal.target]);
                roots.extend(journal.newest.iter().flat_map(objects_of));
            }
        }
        Ok(roots)
    }

    /// Removes the list of a session whose file is missing for a week. `None` when it is gone.
    fn check_list(&self, file: &Path) -> io::Result<Option<SessionList>> {
        let mut list = match files::read_json::<SessionList>(file) {
            Ok(Some(list)) => list,
            Ok(None) => return Ok(None),
            // Nobody can read it, so its age decides.
            Err(err) if err.kind() == io::ErrorKind::InvalidData => {
                if age(file, self.now)? > GRACE {
                    fs::remove_file(file)?;
                    return Ok(None);
                }
                return Err(err);
            }
            Err(err) => return Err(err),
        };
        // An error, such as a missing permission, does not mean that the file is gone.
        let exists = |file: &String| Path::new(file).try_exists().unwrap_or(true);
        let is_missing = !list.session_file.as_ref().is_some_and(exists);
        match (is_missing, list.missing_since) {
            (false, None) => return Ok(Some(list)),
            (true, Some(since)) if self.now.saturating_sub(since) > GRACE => {
                fs::remove_file(file)?;
                return Ok(None);
            }
            (true, Some(_)) => return Ok(Some(list)),
            (true, None) => list.missing_since = Some(self.now),
            (false, Some(_)) => list.missing_since = None,
        }
        files::write_json(file, &list, Durability::Cached)?;
        Ok(Some(list))
    }

    /// Every object that the snapshots need. `None` when it was stopped.
    fn reachable(&self, roots: BTreeSet<ObjectId>) -> io::Result<Option<HashSet<ObjectId>>> {
        let mut seen: HashSet<ObjectId> = roots.iter().copied().collect();
        let mut directories = seen.clone();
        let mut nodes: Vec<ObjectId> = roots.into_iter().collect();
        while let Some(id) = nodes.pop() {
            if self.stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let node = match self.store.read_node(&id) {
                Ok(node) => node,
                // A lost node could name any object, including a recipe in another pack.
                Err(ObjectError::Missing(_) | ObjectError::Damaged(_)) => return Ok(None),
                Err(ObjectError::Io(err)) => return Err(err),
            };
            for (_, item) in node.entries() {
                seen.extend(item.id());
                if let Item::Dir { id, .. } = item
                    && directories.insert(*id)
                {
                    nodes.push(*id);
                }
            }
        }
        Ok(Some(seen))
    }

    /// Removes objects and unfinished files that are not in `used` and older than a day.
    fn sweep(&self, used: &HashSet<ObjectId>) -> io::Result<usize> {
        let mut removed = 0;
        let objects = self.store.objects_dir();
        for entry in fs::read_dir(&objects)? {
            let shard = entry?;
            if !shard.file_type()?.is_dir() {
                self.remove_unfinished(&shard.path())?;
                continue;
            }
            for object in fs::read_dir(shard.path())? {
                if self.stop.load(Ordering::Relaxed) {
                    return Ok(removed);
                }
                let object = object?;
                match object_id(&shard.file_name(), &object.file_name()) {
                    Some(id) if !used.contains(&id) && age(&object.path(), self.now)? > DAY => {
                        if removed == 0 {
                            // Other processes must not trust their caches from here on.
                            self.store.renew_generation()?;
                        }
                        fs::remove_file(object.path())?;
                        removed += 1;
                    }
                    Some(_) => {}
                    None => self.remove_unfinished(&object.path())?,
                }
            }
        }
        Ok(removed)
    }

    fn remove_unfinished(&self, path: &Path) -> io::Result<()> {
        let name = path.file_name().and_then(OsStr::to_str).unwrap_or_default();
        if name.starts_with(TEMP_PREFIX) && age(path, self.now)? > DAY {
            fs::remove_file(path)?;
        }
        Ok(())
    }

    fn remove_old_scans(&self, workspaces: &HashSet<String>) -> io::Result<()> {
        let dir = super::scans_dir(self.store.root());
        for file in entries(&dir)? {
            let name = file.file_name().and_then(OsStr::to_str).unwrap_or_default();
            if !workspaces.contains(name) && age(&file, self.now)? > DAY {
                fs::remove_file(&file)?;
            }
        }
        Ok(())
    }
}

fn objects_of(newest: &Newest) -> impl Iterator<Item = ObjectId> + use<> {
    [newest.files].into_iter().chain(newest.open_run)
}

/// The files in `dir`; none when it does not exist.
fn entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(dir) {
        Ok(entries) => entries.map(|entry| Ok(entry?.path())).collect(),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn json_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = entries(dir)?;
    files.retain(|file| file.extension() == Some(OsStr::new("json")));
    Ok(files)
}

/// Milliseconds since the last write. A time in the future counts as now.
fn age(path: &Path, now: u64) -> io::Result<u64> {
    age_of(&fs::metadata(path)?, now)
}

pub fn age_of(meta: &fs::Metadata, now: u64) -> io::Result<u64> {
    let since = meta.modified()?.duration_since(SystemTime::UNIX_EPOCH);
    let modified = since.unwrap_or(Duration::ZERO).as_millis() as u64;
    Ok(now.saturating_sub(modified))
}

impl CleanupState {
    /// Notes that no session was found for the repository `key`. Returns for how many
    /// milliseconds that is so.
    pub fn missing_for(&mut self, key: &str, now: u64) -> u64 {
        let since = self.missing_repositories.entry(key.to_owned());
        now.saturating_sub(*since.or_insert(now))
    }
}

impl super::Engine {
    pub fn cleanup<'a>(&'a self, stop: &'a AtomicBool) -> Cleanup<'a> {
        Cleanup {
            store: &self.store,
            now: now_millis(),
            stop,
        }
    }
}
