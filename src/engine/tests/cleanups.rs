//! Cleanup removes only old objects that no session names.

use std::fs::{self, File, FileTimes};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, SystemTime};

use super::super::cleanup::{Cleaned, Cleanup};
use super::super::restore::now_millis;
use super::*;

const DAY: u64 = 24 * 60 * 60 * 1000;
static RUN: AtomicBool = AtomicBool::new(false);

/// Runs a cleanup `days` from now, when all objects are old.
fn clean_after(world: &World, days: u64) -> Option<Cleaned> {
    let cleanup = Cleanup {
        store: &world.engine.store,
        now: now_millis() + days * DAY,
        stop: &RUN,
    };
    cleanup.run().unwrap()
}

/// A world whose session file exists.
fn world_with_session() -> World {
    let mut world = World::new();
    let file = world.temp.path().join("one.jsonl");
    fs::write(&file, "").unwrap();
    world.session = SessionKey::new(file.to_str(), "one");
    world
}

#[test]
fn unnamed_objects_go_after_a_day_and_named_ones_stay() {
    let world = world_with_session();
    world.write("a", "one");
    world.write("dir/b", "two");
    let snapshot = world.snapshot();
    let unnamed = world.engine.store.put(b"unnamed").unwrap();
    assert_eq!(clean_after(&world, 0), Some(Cleaned::default()));
    assert_eq!(clean_after(&world, 0), None, "once a day");
    let cleaned = clean_after(&world, 2).unwrap();
    assert_eq!(
        cleaned,
        Cleaned {
            lists: 0,
            objects: 1
        }
    );
    assert!(world.engine.store.verify(&unnamed).is_err());
    world.write("a", "changed");
    world.remove("dir");
    world.restore(snapshot);
    assert_eq!(
        (world.read("a"), world.read("dir/b")),
        ("one".into(), "two".into())
    );
}

#[test]
fn lists_go_a_week_after_their_session_file() {
    let world = world_with_session();
    world.write("a", "one");
    world.snapshot();
    let session = world.temp.path().join("one.jsonl");
    fs::rename(&session, world.temp.path().join("away")).unwrap();
    assert_eq!(clean_after(&world, 2), Some(Cleaned::default()));
    fs::rename(world.temp.path().join("away"), &session).unwrap();
    assert_eq!(clean_after(&world, 6), Some(Cleaned::default()));
    fs::remove_file(&session).unwrap();
    assert_eq!(
        clean_after(&world, 11),
        Some(Cleaned::default()),
        "missing again since now"
    );
    assert_eq!(clean_after(&world, 17), Some(Cleaned::default()));
    let cleaned = clean_after(&world, 19).unwrap();
    assert_eq!(cleaned.lists, 1);
    assert!(cleaned.objects >= 2);
}

#[test]
fn a_snapshot_after_a_cleanup_does_not_trust_the_old_cache() {
    let world = world_with_session();
    world.write("a", "one");
    let old = SystemTime::now() - Duration::from_secs(3600);
    let file = File::options().write(true).open(world.path("a")).unwrap();
    file.set_times(FileTimes::new().set_modified(old)).unwrap();
    world.engine.warm_up().unwrap();
    world.engine.save_scan().unwrap();
    // No list names the objects of a warm-up.
    assert!(clean_after(&world, 2).unwrap().objects >= 2);
    let snapshot = world.snapshot();
    world.write("a", "two");
    world.restore(snapshot);
    assert_eq!(world.read("a"), "one");
}

#[test]
fn a_cleanup_never_runs_during_a_snapshot_or_a_restore() {
    let world = world_with_session();
    let lock = world.engine.store.share();
    assert_eq!(clean_after(&world, 2), None);
    drop(lock);
    assert!(clean_after(&world, 2).is_some());
}

#[test]
fn a_restore_that_did_not_finish_keeps_its_objects() {
    let mut world = World::new();
    world.write("a", "one");
    let target = world.snapshot();
    world.write("a", "two");
    world.write("b", "two");
    let steps = std::sync::atomic::AtomicUsize::new(0);
    world.engine.hook = Some(Box::new(move || {
        match steps.fetch_add(1, std::sync::atomic::Ordering::SeqCst) < 4 {
            true => Ok(()),
            false => Err(std::io::Error::other("killed")),
        }
    }));
    let restored = world.engine.restore(&world.session, &target.into(), None);
    restored.unwrap_err();
    world.engine.hook = None;
    // The session file does not exist, so the list goes.
    clean_after(&world, 2).unwrap();
    assert_eq!(clean_after(&world, 10).unwrap().lists, 1);
    let undo = super::super::apply::Goal::Undo;
    assert_eq!(world.engine.recover(&world.session, undo).unwrap(), []);
    assert_eq!(
        (world.read("a"), world.read("b")),
        ("two".into(), "two".into())
    );
}

#[test]
fn an_unreadable_list_or_journal_stops_the_cleanup() {
    let world = world_with_session();
    world.write("a", "one");
    let snapshot = world.snapshot();
    let store = world.engine.store.root();
    for file in ["sessions/x.json", "restores/x.json"] {
        let file = store.join(file);
        fs::write(&file, "{").unwrap();
        let cleanup = Cleanup {
            store: &world.engine.store,
            now: now_millis() + 2 * DAY,
            stop: &RUN,
        };
        assert!(cleanup.run().is_err());
        fs::remove_file(&file).unwrap();
        fs::remove_file(store.join("cleanup.json")).unwrap();
    }
    assert!(world.engine.store.verify(&snapshot).is_ok());
}

/// Snapshots and cleanups of several processes at the same time.
#[test]
fn cleanups_and_snapshots_take_turns() {
    let world = world_with_session();
    for n in 0..40 {
        world.write(&format!("d/{n}"), format!("{n}"));
    }
    let root = world.temp.path().join("store");
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for day in 2..60 {
                clean_after(&world, day * 2);
                std::thread::sleep(Duration::from_millis(3));
            }
        });
        for n in 0..3 {
            let (world, root) = (&world, &root);
            scope.spawn(move || {
                let work = world.engine.workspace();
                let engine = Engine::open(root, work, &coverage()).unwrap();
                for _ in 0..15 {
                    let file = world.temp.path().join(format!("s{n}.jsonl"));
                    fs::write(&file, "").unwrap();
                    let key = SessionKey::new(file.to_str(), "");
                    let snapshot = engine.snapshot(&key).unwrap();
                    let node = engine.store.read_node(&snapshot).unwrap();
                    let dir = node.entries()[0].1.id().unwrap();
                    for (_, item) in engine.store.read_node(&dir).unwrap().entries() {
                        engine.store.verify(&item.id().unwrap()).unwrap();
                    }
                }
            });
        }
    });
}

/// Nothing else names the newest files here: not the snapshots of the list, and no journal.
#[test]
fn the_newest_files_survive_every_cleanup() {
    let world = world_with_session();
    world.write("a", "one");
    let old = world.snapshot();
    world.write("a", "by hand");
    world.write("dir/b", "by hand");
    world.restore(old);
    let newest = world.newest().unwrap();
    let forget = |list: &mut super::super::sessions::SessionList| {
        list.snapshots.clear();
        list.last_restore = None;
    };
    let sessions = &world.engine.sessions;
    sessions.update(&world.session, forget).unwrap();
    for days in [2, 9, 100] {
        assert!(clean_after(&world, days).is_some());
    }
    world.restore(newest);
    assert_eq!(
        (world.read("a"), world.read("dir/b")),
        ("by hand".into(), "by hand".into())
    );
}
