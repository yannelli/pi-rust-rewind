//! The stat cache, and two processes with one store.

use std::fs::{self, File, FileTimes};
use std::time::{Duration, SystemTime};

use super::super::node::Item;
use super::*;

fn id_of(world: &World, name: &[u8]) -> ObjectId {
    let root = world.engine.store.read_node(&world.snapshot()).unwrap();
    let entry = root.entries().iter().find(|(entry, _)| entry == name);
    entry.and_then(|(_, item)| item.id()).unwrap()
}

fn set_modified(path: &Path, time: SystemTime) {
    let file = File::options().write(true).open(path).unwrap();
    file.set_times(FileTimes::new().set_modified(time)).unwrap();
}

/// Rewrites the file with content of the same size and gives it the same mtime.
fn edit_unseen(world: &World, path: &str, content: &str) {
    let file = world.path(path);
    let time = file.metadata().unwrap().modified().unwrap();
    assert_eq!(file.metadata().unwrap().len(), content.len() as u64);
    fs::write(&file, content).unwrap();
    set_modified(&file, time);
}

#[test]
fn an_edit_within_two_seconds_of_a_scan_is_seen() {
    let world = World::new();
    world.write("a", "one");
    for content in ["two", "six", "ten"] {
        world.snapshot();
        edit_unseen(&world, "a", content);
        assert_eq!(id_of(&world, b"a"), ObjectId::of(content.as_bytes()));
    }
}

// Windows has no ctime, so there size and mtime decide.
#[cfg(unix)]
#[test]
fn an_edit_with_the_same_size_and_mtime_is_seen() {
    let world = World::new();
    world.write("a", "one");
    set_modified(
        &world.path("a"),
        SystemTime::now() - Duration::from_secs(60),
    );
    std::thread::sleep(Duration::from_millis(3100));
    assert_eq!(id_of(&world, b"a"), ObjectId::of(b"one"));
    assert!(world.engine.last().tree.dirs[&RelPath::default()].records[0].settled);
    edit_unseen(&world, "a", "two");
    assert_eq!(id_of(&world, b"a"), ObjectId::of(b"two"));
}

#[test]
fn a_file_replaced_by_rename_is_seen() {
    let world = World::new();
    let old = SystemTime::now() - Duration::from_secs(3600);
    world.write("a", "one");
    world.write("b", "two");
    set_modified(&world.path("a"), old);
    set_modified(&world.path("b"), old);
    world.snapshot();
    fs::rename(world.path("b"), world.path("a")).unwrap();
    assert_eq!(id_of(&world, b"a"), ObjectId::of(b"two"));
}

#[cfg(unix)]
#[test]
fn a_change_of_the_mode_is_seen() {
    let world = World::new();
    world.write("a", "one");
    set_mode(&world.path("a"), 0o644);
    let before = world.snapshot();
    set_mode(&world.path("a"), 0o755);
    let after = world.snapshot();
    let changes = world.engine.compare(&before, &after).unwrap();
    assert_eq!(changes.changed.len(), 1);
}

/// The cache of an old file is used: a wrong record for it survives the next scan.
#[test]
fn an_unchanged_old_file_is_not_read_again() {
    let world = World::new();
    world.write("a", "one");
    world.snapshot();
    let wrong = ObjectId::of(b"wrong");
    world.edit_last_scan(|record| {
        record.settled = true;
        if let Item::File { id, .. } = &mut record.item {
            *id = wrong;
        }
    });
    world.snapshot();
    let last = world.engine.last();
    let record = &last.tree.dirs[&RelPath::default()].records[0];
    assert_eq!(record.item.id(), Some(wrong));
}

#[test]
fn a_store_that_lost_objects_heals_in_the_next_session() {
    let world = World::new();
    world.write("a", "one");
    world.write("dir/b", "two");
    world.snapshot();
    world.engine.save_scan().unwrap();
    fs::remove_file(world.object(b"one")).unwrap();
    fs::remove_file(world.object(b"two")).unwrap();
    let world = world.reopen(&coverage());
    let snapshot = world.snapshot();
    assert!(world.object(b"one").exists() && world.object(b"two").exists());
    world.write("a", "x");
    world.restore(snapshot);
    assert_eq!(world.read("a"), "one");
}

#[test]
fn a_store_that_was_deleted_starts_again() {
    let world = World::new();
    world.write("a", "one");
    world.snapshot();
    fs::remove_dir_all(world.engine.store.root()).unwrap();
    let world = world.reopen(&coverage());
    let snapshot = world.snapshot();
    world.write("a", "two");
    world.restore(snapshot);
    assert_eq!(world.read("a"), "one");
}

/// Two engines share nothing in memory, as two pi processes.
#[test]
fn two_processes_write_the_same_store() {
    let world = World::new();
    for n in 0..200 {
        world.write(&format!("d{}/f{n}", n % 7), format!("content {}", n % 50));
    }
    let expected = world.files();
    let root = world.temp.path().join("store");
    let snapshots: Vec<ObjectId> = std::thread::scope(|scope| {
        let run = |n: usize| {
            let work = world.engine.workspace();
            let engine = Engine::open(&root, work, &coverage()).unwrap();
            let key = SessionKey::new(None, &format!("s{n}"));
            (0..5).map(|_| engine.snapshot(&key).unwrap()).next_back()
        };
        let threads: Vec<_> = (0..4).map(|n| scope.spawn(move || run(n))).collect();
        let snapshots = threads.into_iter().map(|t| t.join().unwrap().unwrap());
        snapshots.collect()
    });
    assert!(snapshots.windows(2).all(|pair| pair[0] == pair[1]));
    world.remove("d0");
    world.write("d1/f1", "changed");
    world.restore(snapshots[0]);
    assert_eq!(world.files(), expected);
}

/// Both processes add snapshots to the list of one session.
#[test]
fn a_session_list_keeps_the_snapshots_of_both_processes() {
    let world = World::new();
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let world = &world;
            scope.spawn(move || {
                for n in 0..20 {
                    let id = ObjectId::of(format!("{thread}-{n}").as_bytes());
                    world.engine.sessions.add(&world.session, &[id]).unwrap();
                }
            });
        }
    });
    let list = world.engine.sessions.read(&world.session).unwrap().unwrap();
    assert_eq!(list.snapshots.len(), 80);
}

/// An editor saves a file by renaming a new one over it. The file is there all the time, so no
/// snapshot may miss it: a restore would delete it.
#[test]
fn a_file_that_is_replaced_all_the_time_is_never_missing() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let world = World::new();
    for n in 0..60 {
        world.write(&format!("f{n}"), "x");
    }
    let is_done = AtomicBool::new(false);
    let has_it = std::thread::scope(|scope| {
        scope.spawn(|| {
            let new = world.temp.path().join("new");
            while !is_done.load(Ordering::Relaxed) {
                fs::write(&new, "new").unwrap();
                let _ = fs::rename(&new, world.path("f7"));
            }
        });
        let has_it = (0..300).all(|_| {
            world.engine.warm_up().unwrap();
            let last = world.engine.last();
            last.tree.dirs[&RelPath::default()].get(b"f7").is_some()
        });
        is_done.store(true, Ordering::Relaxed);
        has_it
    });
    assert!(has_it);
}

#[test]
fn content_with_another_size_than_the_file_system_says_is_no_object() {
    use super::super::store::CopyError;
    let world = World::new();
    let copy = |content: &[u8], size: u64| {
        let store = &world.engine.store;
        store.put_file(content, size, &mut Vec::new())
    };
    assert_eq!(copy(b"abc", 3).unwrap(), ObjectId::of(b"abc"));
    let large = vec![1; 2 * MEGABYTE as usize];
    assert_eq!(
        copy(&large, large.len() as u64).unwrap(),
        ObjectId::of(&large)
    );
    for (content, size) in [
        (&b"abc"[..], 0),
        (b"abc", 2),
        (b"abc", 4),
        (&large, 1),
        (&large, 3 * MEGABYTE),
    ] {
        assert!(
            matches!(copy(content, size), Err(CopyError::Source(_))),
            "{size}"
        );
    }
}
