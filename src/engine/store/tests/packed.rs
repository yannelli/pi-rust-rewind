mod cleanup;

use std::fs::{FileTimes, OpenOptions};
use std::io::{Seek, SeekFrom};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, UNIX_EPOCH};

use super::*;
use crate::engine::Engine;
use crate::engine::cleanup::{Cleanup, DAY};
use crate::engine::restore::now_millis;
use crate::engine::sessions::SessionKey;

fn project() -> World {
    let world = World::new();
    for n in 0..96 {
        world.write(&format!("dir/f{n}"), format!("data {n}"));
    }
    world
}

fn flip(store: &Store, id: ObjectId) -> PathBuf {
    let hit = store.packs.find(&id, None).unwrap().unwrap();
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(&hit.path)
        .unwrap();
    file.seek(SeekFrom::Start(hit.entry.offset.into())).unwrap();
    let mut byte = [0];
    file.read_exact(&mut byte).unwrap();
    file.seek(SeekFrom::Current(-1)).unwrap();
    file.write_all(&[byte[0] ^ 1]).unwrap();
    let old = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    file.set_times(FileTimes::new().set_modified(old)).unwrap();
    hit.path.to_path_buf()
}

fn large() -> Vec<u8> {
    (0..2 * SMALL as usize + 71)
        .map(|n| (n % 251) as u8)
        .collect()
}

#[test]
fn batch_publication_is_atomic_and_a_failed_scan_adds_no_snapshot() {
    let world = project();
    let store = &world.engine.store;
    let batch = store.scan_batch();
    let id = batch.put(b"pending").unwrap();
    assert!(matches!(store.read(&id), Err(ObjectError::Missing(_))));
    drop(batch);
    assert_eq!(fs::read_dir(&store.packs.dir).unwrap().count(), 0);
    let root = world.snapshot();
    let lock = store.root().join("packs.lock");
    fs::remove_file(&lock).unwrap();
    fs::create_dir(&lock).unwrap();
    world.write("dir/f0", "changed");
    assert!(world.engine.snapshot(&world.session).is_err());
    assert_eq!(world.engine.last().root(), Some(root));
    let list = world.engine.sessions.read(&world.session).unwrap().unwrap();
    assert_eq!(list.snapshots.into_iter().collect::<Vec<_>>(), [root]);
    assert_eq!(store.packs.paths().len(), 1);
    fs::remove_dir(&lock).unwrap();
    assert_ne!(world.snapshot(), root);
}

#[test]
fn independent_scans_deduplicate_and_readers_discover_small_changes() {
    let world = project();
    let store = &world.engine.store;
    let reader = Store::open(store.root().to_path_buf()).unwrap();
    let roots: Vec<_> = std::thread::scope(|scope| {
        let scans: Vec<_> = (0..4)
            .map(|n| {
                let engine =
                    Engine::open(store.root(), world.engine.workspace(), &coverage()).unwrap();
                scope.spawn(move || {
                    engine
                        .snapshot(&SessionKey::new(None, &format!("s{n}")))
                        .unwrap()
                })
            })
            .collect();
        scans.into_iter().map(|scan| scan.join().unwrap()).collect()
    });
    assert!(roots.iter().all(|id| *id == roots[0]));
    reader.verify(&roots[0]).unwrap();
    assert_eq!(reader.packs.paths().len(), 1);
    assert_eq!(fs::read_dir(store.objects_dir()).unwrap().count(), 0);
    assert_eq!(world.snapshot(), roots[0]);
    world.write("dir/f0", "update");
    let changed = world.snapshot();
    assert_ne!(roots[0], changed);
    reader.sync(&changed).unwrap();
    reader.verify(&changed).unwrap();
    let id = ObjectId::of(b"update");
    assert_eq!(reader.read(&id).unwrap(), b"update");
    assert_eq!(reader.packs.paths().len(), 2);
    assert_eq!(fs::read_dir(store.objects_dir()).unwrap().count(), 0);
    world.engine.save_scan().unwrap();
    let world = world.reopen(&coverage());
    assert_eq!(world.snapshot(), changed);
    assert_eq!(world.engine.store.packs.paths().len(), 2);
    world.restore(roots[0]);
    assert_eq!(world.read("dir/f0"), "data 0");
}

#[test]
fn history_can_mix_loose_and_packed_objects() {
    let world = World::new();
    world.write("old", "legacy");
    let first = world.snapshot();
    let path = world.object(b"legacy");
    assert_eq!(fs::read(&path).unwrap(), b"legacy");
    for n in 0..24 {
        world.write(&format!("dir/f{n}"), format!("new {n}"));
    }
    let second = world.snapshot();
    let legacy = ObjectId::of(b"legacy");
    assert!(
        world
            .engine
            .store
            .packs
            .find(&legacy, None)
            .unwrap()
            .is_none()
    );
    let world = world.reopen(&coverage());
    world.restore(first);
    assert_eq!(world.read("old"), "legacy");
    assert!(!world.exists("dir"));
    world.restore(second);
    assert_eq!(world.read("dir/f3"), "new 3");
    assert_eq!(fs::read(&path).unwrap(), b"legacy");
}

#[test]
fn a_damaged_member_does_not_take_its_neighbors_with_it() {
    let world = project();
    let root = world.snapshot();
    world.engine.save_scan().unwrap();
    let file = ObjectId::of(b"data 0");
    let neighbor = ObjectId::of(b"data 1");
    let path = flip(&world.engine.store, file);
    let store = &world.engine.store;
    assert!(matches!(store.verify(&file), Err(ObjectError::Damaged(bad)) if bad == file));
    assert_eq!(store.read(&neighbor).unwrap(), b"data 1");
    store.discard_damaged(&file);
    assert!(path.is_file());
    assert_eq!(world.snapshot(), root);
    assert_eq!(store.read(&file).unwrap(), b"data 0");
    flip(store, root);
    let world = world.reopen(&coverage());
    assert_eq!(world.snapshot(), root);
    let store = &world.engine.store;
    store.read_node(&root).unwrap();
    store.verify(&neighbor).unwrap();
    assert_eq!(store.read(&file).unwrap(), b"data 0");
    assert!(path.is_file());
}

#[test]
fn a_truncated_pack_and_a_lost_store_heal_in_a_running_engine() {
    let world = project();
    let root = world.snapshot();
    let store = &world.engine.store;
    let id = ObjectId::of(b"data 0");
    let hit = store.packs.find(&id, None).unwrap().unwrap();
    let file = File::options().write(true).open(&hit.path).unwrap();
    file.set_len(hit.len - 1).unwrap();
    drop(file);
    assert!(store.sync(&id).is_err());
    assert!(store.verify(&id).is_err());
    let missing = store.missing([(id, Some(6))].into_iter()).unwrap();
    assert!(missing.contains(&id));
    assert_eq!(world.snapshot(), root);
    store.verify(&id).unwrap();
    fs::remove_dir_all(store.root()).unwrap();
    assert_eq!(world.snapshot(), root);
    store.verify(&id).unwrap();
    store.verify(&root).unwrap();
}

#[test]
fn packed_recipes_repair_damaged_blocks_and_check_both_size_edges() {
    let world = World::new();
    let bytes = large();
    world.write("big", &bytes);
    let root = world.snapshot();
    let store = &world.engine.store;
    let id = ObjectId::of(&bytes);
    let hit = store.packs.find(&id, None).unwrap().unwrap();
    let recipe = read::Input::default().read(&hit).unwrap();
    let block = read::chunks(&recipe).next().unwrap();
    flip(store, block);
    assert!(matches!(store.verify(&id), Err(ObjectError::Damaged(bad)) if bad == id));
    assert_eq!(world.snapshot(), root);
    assert_eq!(store.read(&id).unwrap(), bytes);
    flip(store, id);
    assert!(store.read(&id).is_err());
    assert_eq!(world.snapshot(), root);
    store.verify(&id).unwrap();
    let batch = store.scan_batch();
    for expected in [bytes.len() - 1, bytes.len() + 1] {
        assert!(matches!(
            batch.put_file(bytes.as_slice(), expected as u64, &mut Vec::new()),
            Err(CopyError::Source(_))
        ));
    }
    for expected in [PACK_LIMIT + 1, u64::MAX] {
        assert!(matches!(
            batch.put_file(&b"short"[..], expected, &mut Vec::new()),
            Err(CopyError::Source(_))
        ));
    }
    let mut copied = Vec::new();
    store.copy_to(&id, &mut copied).unwrap();
    assert_eq!(copied, bytes);
    assert!(store.sync(&id).is_ok());
}
