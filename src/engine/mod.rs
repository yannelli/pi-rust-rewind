//! Snapshots of a workspace and restores. DESIGN.md explains the rules. Everything here blocks,
//! so call it from a blocking thread.

pub mod apply;
mod block;
pub mod cleanup;
mod codec;
pub mod compare;
pub mod dir;
mod exclude;
pub mod files;
pub mod id;
pub mod ignore_files;
pub mod journal;
mod newest;
pub mod node;
pub mod path;
pub mod plan;
mod pool;
mod recover;
pub mod restore;
pub mod rules;
mod scan;
pub mod sessions;
mod stat;
pub mod store;
mod tree;
pub mod workspace;

#[cfg(test)]
mod tests;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use compare::Changes;
use dir::Dir;
use id::ObjectId;
use journal::JournalFiles;
use path::RelPath;
use rules::{Coverage, Rules};
use scan::{Scan, context};
use sessions::{SessionKey, Sessions};
use stat::Time;
use store::{ObjectError, Store};
use tree::Tree;
#[cfg(test)]
pub(crate) use tree::Tree as SavedTree;

/// The files of one workspace and their history in the store.
pub struct Engine {
    workspace: PathBuf,
    pub store: Store,
    pub sessions: Sessions,
    rules: Rules,
    journal: JournalFiles,
    scan_file: PathBuf,
    /// Also makes scans and restores of this process take turns.
    last: Mutex<LastScan>,
    /// Snapshots that wait for `last`.
    waiting: AtomicUsize,
    #[cfg(test)]
    hook: Option<Hook>,
}

/// Runs before each change of a restore. An error ends the restore there, as a crash would.
#[cfg(test)]
type Hook = Box<dyn Fn() -> io::Result<()> + Send + Sync>;

#[derive(Default)]
struct LastScan {
    tree: Arc<Tree>,
    generation: String,
    pack_revision: u64,
    is_saved: bool,
}

impl LastScan {
    fn root(&self) -> Option<ObjectId> {
        Some(self.tree.dirs.get(&RelPath::default())?.node)
    }
}

impl Engine {
    /// `workspace` comes from [`workspace::locate`].
    pub fn open(store: &Path, workspace: &Path, coverage: &Coverage) -> io::Result<Engine> {
        let store = Store::open(store.to_path_buf())?;
        let mut coverage = coverage.clone();
        coverage.never.push(store.root().to_path_buf());
        for path in coverage.never.iter_mut().chain(&mut coverage.session_dir) {
            *path = workspace::canonical_or_same(path);
        }
        let key = workspace::key(workspace);
        Ok(Engine {
            sessions: Sessions::open(store.root(), workspace, &key)?,
            rules: Rules::new(workspace, &coverage),
            journal: JournalFiles::new(store.root(), &key)?,
            scan_file: scans_dir(store.root()).join(&key),
            last: Mutex::default(),
            waiting: AtomicUsize::new(0),
            #[cfg(test)]
            hook: None,
            workspace: workspace.to_path_buf(),
            store,
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Records the files as they are now and names the snapshot in the list of the session.
    pub fn snapshot(&self, session: &SessionKey) -> io::Result<ObjectId> {
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let mut last = self.last();
        self.waiting.fetch_sub(1, Ordering::Relaxed);
        let _workspace = self.journal.share();
        let _store = self.store.share();
        let root = self.scan(&mut last)?;
        // Still under the store lock: cleanup must not come between the scan and the name.
        self.sessions
            .add(session, &[root])
            .map_err(|err| context("cannot write to the store", err))?;
        Ok(root)
    }

    /// Fills the store and the cache before a snapshot needs them. It ends early when one
    /// already waits, because that one would do the same work again.
    pub fn warm_up(&self) -> io::Result<()> {
        let mut last = self.last();
        let _workspace = self.journal.share();
        let _store = self.store.share();
        self.refresh(&mut last)?;
        if self.waiting.load(Ordering::Relaxed) > 0 {
            return Ok(());
        }
        self.scan(&mut last).map(drop)
    }

    pub fn compare(&self, before: &ObjectId, after: &ObjectId) -> Result<Changes, ObjectError> {
        compare::compare(&self.store, before, after)
    }

    /// Keeps the last scan for the next session.
    pub fn save_scan(&self) -> io::Result<()> {
        let mut last = self.last();
        if !last.is_saved && !last.generation.is_empty() {
            last.tree
                .save(&self.scan_file, &self.workspace, &last.generation)?;
            last.is_saved = true;
        }
        Ok(())
    }

    /// Always the first lock, before those of the workspace and of the store.
    fn last(&self) -> MutexGuard<'_, LastScan> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Scans the workspace. The caller holds the locks.
    fn scan(&self, last: &mut LastScan) -> io::Result<ObjectId> {
        self.refresh(last)
            .map_err(|err| context("cannot read the store", err))?;
        let root = Dir::open(&self.workspace);
        let scan = Scan {
            root: root.map_err(|err| context("cannot read the workspace", err))?,
            store: &self.store,
            rules: &self.rules,
            known: &last.tree,
            started: Time::now(),
        };
        let tree = scan.run()?;
        last.is_saved &= tree.is_same_as(&last.tree);
        last.tree = Arc::new(tree);
        last.root()
            .ok_or_else(|| io::Error::other("the workspace disappeared during the scan"))
    }

    /// Loads the scan of an earlier session, and forgets objects that cleanup removed.
    fn refresh(&self, last: &mut LastScan) -> io::Result<()> {
        let generation = self.store.generation()?;
        let revision = self.store.refresh_packs()?;
        if last.generation == generation && last.pack_revision == revision {
            return Ok(());
        }
        let loaded = match last.generation.is_empty() {
            true => Tree::load_from(&self.scan_file, &self.workspace, &self.store),
            false => None,
        };
        last.is_saved = loaded
            .as_ref()
            .is_some_and(|(_, known)| *known == generation);
        let mut tree = match loaded {
            Some((tree, _)) => Arc::new(tree),
            None => last.tree.clone(),
        };
        // Once per session also without a cleanup, so a store that lost files heals itself.
        if !tree.dirs.is_empty() {
            let missing = self.store.missing(tree.objects())?;
            if !missing.is_empty() {
                Arc::make_mut(&mut tree).forget_missing(&missing);
                last.is_saved = false;
            }
        }
        last.tree = tree;
        last.generation = generation;
        last.pack_revision = revision;
        Ok(())
    }
}

pub fn scans_dir(store: &Path) -> PathBuf {
    store.join("scans")
}
