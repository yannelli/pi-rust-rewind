use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::engine::apply::Goal;
use crate::engine::cleanup::Cleaned;

fn clean(world: &World, days: u64) -> Option<Cleaned> {
    Cleanup {
        store: &world.engine.store,
        now: now_millis() + days * DAY,
        stop: &AtomicBool::new(false),
    }
    .run()
    .unwrap()
}

#[test]
fn mixed_packs_retain_shared_chunks_across_compaction_and_restart() {
    let world = project();
    let mut bytes = large();
    world.write("big", &bytes);
    world.engine.warm_up().unwrap();
    let old = ObjectId::of(&bytes);
    let store = &world.engine.store;
    let first = store.packs.find(&old, None).unwrap().unwrap().path;
    let reader = Store::open(store.root().to_path_buf()).unwrap();

    bytes.extend(b"a small change");
    world.write("big", &bytes);
    let root = world.snapshot();
    let current = ObjectId::of(&bytes);
    let hit = store.packs.find(&current, None).unwrap().unwrap();
    let recipe = read::Input::default().read(&hit).unwrap();
    let shared = read::chunks(&recipe).next().unwrap();
    assert_ne!(first, hit.path);
    assert_eq!(
        first,
        store.packs.find(&shared, None).unwrap().unwrap().path
    );
    let lock = reader.share();
    assert_eq!(clean(&world, 2), None);
    drop(lock);
    assert!(clean(&world, 2).unwrap().objects >= 2);
    assert!(!first.exists());
    assert!(store.read(&old).is_err());
    reader.sync(&shared).unwrap();
    assert_eq!(reader.read(&current).unwrap(), bytes);
    reader.verify(&shared).unwrap();
    let world = world.reopen(&coverage());
    world.remove("big");
    world.restore(root);
    assert_eq!(fs::read(world.path("big")).unwrap(), bytes);
}

#[test]
fn old_small_batches_merge_without_losing_a_turn() {
    let world = project();
    let mut roots = vec![world.snapshot()];
    for n in 0..100 {
        world.write("dir/f0", format!("change {n}"));
        roots.push(world.snapshot());
    }
    world.engine.save_scan().unwrap();
    let world = world.reopen(&coverage());
    let store = &world.engine.store;
    assert_eq!(world.snapshot(), *roots.last().unwrap());
    assert_eq!(store.packs.paths().len(), 101);
    let reader = Store::open(store.root().to_path_buf()).unwrap();
    assert_eq!(clean(&world, 2).unwrap().objects, 0);
    assert_eq!(store.packs.paths().len(), 1);
    for root in roots {
        reader.read_node(&root).unwrap();
    }
    for n in 0..100 {
        let id = ObjectId::of(format!("change {n}").as_bytes());
        store.verify(&id).unwrap();
    }
}

#[test]
fn a_missing_root_or_damaged_index_never_sweeps_hidden_references() {
    let world = project();
    let root = world.snapshot();
    let store = &world.engine.store;
    let unlisted = store.put(b"unused").unwrap();
    let pack = store.packs.find(&root, None).unwrap().unwrap().path;
    let original = fs::read(&pack).unwrap();
    let mut bad = original.clone();
    *bad.last_mut().unwrap() ^= 1;
    fs::write(&pack, &bad).unwrap();
    assert_eq!(clean(&world, 2).unwrap().objects, 0);
    assert!(pack.is_file());
    store.verify(&unlisted).unwrap();
    fs::remove_file(&pack).unwrap();
    assert_eq!(clean(&world, 4).unwrap().objects, 0);
    store.verify(&unlisted).unwrap();
    fs::write(&pack, original).unwrap();
    store.verify(&root).unwrap();
    assert_eq!(clean(&world, 6).unwrap().objects, 1);
    assert!(store.verify(&unlisted).is_err());
}

#[test]
fn copied_packs_remain_readable_and_cleanup_only_owns_known_names() {
    let world = project();
    world.engine.warm_up().unwrap();
    let store = &world.engine.store;
    let dir = &store.packs.dir;
    let old = &store.packs.paths()[0];
    let imported = dir.join("import.pack");
    fs::copy(old, &imported).unwrap();
    fs::remove_file(old).unwrap();
    let temp = dir.join(".tmp-42-1");
    let other = dir.join(".tmp-a-note");
    fs::write(&temp, b"partial").unwrap();
    fs::write(&other, b"keep").unwrap();
    assert_eq!(clean(&world, 2).unwrap().objects, 0);
    assert!(!temp.exists());
    assert!(other.is_file());
    assert!(imported.is_file());
    assert_eq!(store.read(&ObjectId::of(b"data 5")).unwrap(), b"data 5");
}

#[test]
fn a_restore_journal_keeps_both_versions_alive_without_a_session() {
    let mut world = project();
    let root = world.snapshot();
    world.write("dir/f0", "later");
    world.write("extra", "also later");
    let count = AtomicUsize::new(0);
    world.engine.hook = Some(Box::new(move || {
        if count.fetch_add(1, Ordering::SeqCst) >= 4 {
            Err(io::Error::other("interrupted"))
        } else {
            Ok(())
        }
    }));
    assert!(
        world
            .engine
            .restore(&world.session, &root.into(), None)
            .is_err()
    );
    assert!(world.engine.unfinished().unwrap().is_some());
    world.engine.hook = None;
    clean(&world, 2).unwrap();
    assert_eq!(clean(&world, 10).unwrap().lists, 1);
    let world = world.reopen(&coverage());
    assert_eq!(
        world.engine.recover(&world.session, Goal::Undo).unwrap(),
        []
    );
    assert_eq!(world.read("dir/f0"), "later");
    assert_eq!(world.read("extra"), "also later");
    world.restore(root);
    assert_eq!(world.read("dir/f0"), "data 0");
}
