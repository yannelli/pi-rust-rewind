//! Tests of the whole engine on real files in a temporary directory.

mod aliases;
mod cleanups;
mod coverage;
mod failures;
mod kills;
mod locks;
mod newest;
mod random;
mod restores;
mod safety;
mod scans;
#[cfg(unix)]
mod swaps;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pi_ext_e2e::TempDir;

use super::Engine;
use super::id::ObjectId;
use super::path::{Name, RelPath, name_from_os};
use super::plan::Target;
use super::restore::Report;
use super::rules::Coverage;
use super::sessions::SessionKey;
use super::tree::{DirRecord, Record, Tree};

pub(super) const MEGABYTE: u64 = 1024 * 1024;

/// A workspace and a store in a temporary directory.
pub(super) struct World {
    pub temp: TempDir,
    pub engine: Engine,
    pub session: SessionKey,
}

/// What a path holds, for comparisons with what the test expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Thing {
    File(Vec<u8>, bool),
    Link(PathBuf),
    Dir,
}

pub(super) type Files = BTreeMap<RelPath, Thing>;

pub(super) fn coverage() -> Coverage {
    Coverage {
        max_file_bytes: 256 * MEGABYTE,
        ..Coverage::default()
    }
}

impl World {
    pub fn new() -> World {
        World::with(&coverage())
    }

    pub fn with(coverage: &Coverage) -> World {
        let temp = TempDir::new().unwrap();
        fs::create_dir(temp.path().join("work")).unwrap();
        World::on(temp, coverage)
    }

    /// Opens the store again, as a new pi process does.
    pub fn on(temp: TempDir, coverage: &Coverage) -> World {
        let work = temp.path().join("work").canonicalize().unwrap();
        let engine = Engine::open(&temp.path().join("store"), &work, coverage).unwrap();
        World {
            temp,
            engine,
            session: SessionKey::new(Some("/sessions/one.jsonl"), "one"),
        }
    }

    pub fn reopen(self, coverage: &Coverage) -> World {
        World::on(self.temp, coverage)
    }

    pub fn path(&self, path: &str) -> PathBuf {
        self.engine.workspace().join(path)
    }

    pub fn write(&self, path: &str, content: impl AsRef<[u8]>) {
        let path = self.path(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }

    pub fn exists(&self, path: &str) -> bool {
        self.path(path).symlink_metadata().is_ok()
    }

    pub fn remove(&self, path: &str) {
        let path = self.path(path);
        if path.symlink_metadata().unwrap().is_dir() {
            fs::remove_dir_all(path).unwrap();
        } else {
            fs::remove_file(path).unwrap();
        }
    }

    pub fn snapshot(&self) -> ObjectId {
        self.engine.snapshot(&self.session).unwrap()
    }

    pub fn restore(&self, snapshot: ObjectId) -> Report {
        let target = Target::from(snapshot);
        self.engine.restore(&self.session, &target, None).unwrap()
    }

    /// The snapshot of the files before the last restore.
    pub fn undo(&self) -> ObjectId {
        let list = self.engine.sessions.read(&self.session).unwrap().unwrap();
        list.last_restore.unwrap().undo
    }

    pub fn newest(&self) -> Option<ObjectId> {
        Some(self.engine.newest(&self.session).unwrap()?.files)
    }

    /// Changes what the last scan knows about the only file of the workspace.
    pub fn edit_last_scan(&self, edit: impl FnOnce(&mut Record)) {
        let mut last = self.engine.last();
        let mut tree = Tree::clone(&last.tree);
        let root = tree.dirs.get_mut(&RelPath::default()).unwrap();
        let mut record = root.records[0].clone();
        edit(&mut record);
        *root = Arc::new(DirRecord {
            node: root.node,
            records: vec![record],
        });
        last.tree = Arc::new(tree);
    }

    /// Everything in the workspace.
    pub fn files(&self) -> Files {
        files_of(self.engine.workspace())
    }

    pub fn object(&self, content: &[u8]) -> PathBuf {
        let id = ObjectId::of(content).to_string();
        let objects = self.engine.store.objects_dir();
        objects.join(&id[..2]).join(&id[2..])
    }
}

pub(super) fn files_of(root: &Path) -> Files {
    let mut files = Files::new();
    add_files(root, &RelPath::default(), &mut files);
    files
}

fn add_files(dir: &Path, path: &RelPath, files: &mut Files) {
    for entry in fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        let name: Name = name_from_os(&entry.file_name()).unwrap();
        let (path, file) = (path.join(&name), entry.path());
        let meta = file.symlink_metadata().unwrap();
        let thing = if meta.is_symlink() {
            Thing::Link(fs::read_link(&file).unwrap())
        } else if meta.is_dir() {
            add_files(&file, &path, files);
            Thing::Dir
        } else {
            let content = fs::read(&file).unwrap_or_else(|_| b"<unreadable>".to_vec());
            Thing::File(content, is_executable(&meta))
        };
        files.insert(path, thing);
    }
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.is_file() && meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(unix)]
pub(super) fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    path.symlink_metadata().unwrap().permissions().mode() & 0o777
}
