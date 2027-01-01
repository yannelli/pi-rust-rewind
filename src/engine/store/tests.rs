mod packed;

use super::*;
use crate::engine::tests::{World, coverage};

fn scan_large(world: &World, size: u64, previous: Option<ObjectId>) -> Result<ObjectId, CopyError> {
    let mut file = File::open(world.path("large")).unwrap();
    world
        .engine
        .store
        .put_scanned_file(&mut file, size, &mut Vec::new(), previous)
}

#[test]
fn a_large_file_is_reused_only_when_both_copies_still_match_the_id() {
    use std::fs::FileTimes;
    use std::time::{Duration, UNIX_EPOCH};

    let world = World::new();
    let store = &world.engine.store;
    let size = SMALL + 7;
    let mut data = vec![1; size as usize];
    world.write("large", &data);
    let id = scan_large(&world, size, None).unwrap();
    let path = store.path(&id);
    let old = UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(old))
        .unwrap();
    let modified = || path.metadata().unwrap().modified().unwrap();
    let before = modified();
    assert_eq!(scan_large(&world, size, Some(id)).unwrap(), id);
    assert_eq!(modified(), before);

    *data.last_mut().unwrap() = 2;
    world.write("large", &data);
    let new = ObjectId::of(&data);
    assert_eq!(scan_large(&world, size, Some(id)).unwrap(), new);
    store.verify(&id).unwrap();
    store.verify(&new).unwrap();
    // An equal pair of byte streams under the wrong name must not bypass hashing.
    fs::write(&path, &data).unwrap();
    assert_eq!(scan_large(&world, size, Some(id)).unwrap(), new);
}

#[test]
fn a_large_file_repairs_missing_short_and_corrupt_copies() {
    let world = World::new();
    let store = &world.engine.store;
    let size = SMALL + 7;
    let data = vec![1; size as usize];
    world.write("large", &data);
    let id = ObjectId::of(&data);
    let path = store.path(&id);
    let repair = || {
        assert_eq!(scan_large(&world, size, Some(id)).unwrap(), id);
        store.verify(&id).unwrap();
    };
    repair();
    fs::write(&path, b"short").unwrap();
    repair();
    fs::write(&path, vec![2; size as usize]).unwrap();
    assert!(
        store
            .finish(&world.path("absent"), Ok(()), &path, &id, size)
            .is_err()
    );
    repair();

    for actual in [size - 1, size + 1] {
        world.write("large", vec![1; actual as usize]);
        assert!(matches!(
            scan_large(&world, size, Some(id)),
            Err(CopyError::Source(_))
        ));
    }
}

#[test]
fn a_missing_object_cannot_hide_a_deleted_file() {
    let world = World::new();
    world.write("gone", "one");
    let before = world.snapshot();
    world.engine.save_scan().unwrap();
    world.remove("gone");
    fs::remove_file(world.object(b"one")).unwrap();

    let world = world.reopen(&coverage());
    let after = world.snapshot();
    assert_ne!(after, before);
    let root = world.engine.store.read_node(&after).unwrap();
    assert!(root.entries().is_empty());
}

#[test]
fn a_settled_file_heals_on_reopen_and_after_cleanup() {
    let world = World::new();
    world.write("a", "one");
    let root = world.snapshot();
    world.edit_last_scan(|record| record.settled = true);
    world.engine.save_scan().unwrap();
    fs::write(world.object(b"one"), b"o").unwrap();

    let world = world.reopen(&coverage());
    let store = &world.engine.store;
    let file = ObjectId::of(b"one");
    assert_eq!(world.snapshot(), root);
    store.verify(&file).unwrap();

    world.edit_last_scan(|record| record.settled = true);
    store.discard_damaged(&file);
    assert_eq!(world.snapshot(), root);
    store.verify(&file).unwrap();

    store.discard_damaged(&root);
    assert_eq!(world.snapshot(), root);
    store.verify(&root).unwrap();
}

#[test]
fn a_crowded_shard_checks_only_requested_objects() {
    let world = World::new();
    let store = &world.engine.store;
    let present = store.put(b"present").unwrap();
    let mut bytes = *present.as_bytes();
    bytes[1] ^= 1;
    let absent = ObjectId::from_bytes(bytes);
    bytes[1] ^= 2;
    let directory = ObjectId::from_bytes(bytes);
    fs::create_dir(store.path(&directory)).unwrap();
    let path = store.path(&present);
    let shard = path.parent().unwrap();
    for i in 0..64 {
        fs::write(shard.join(format!("{i:062x}")), b"unrelated").unwrap();
    }

    let wanted = [(present, Some(7)), (absent, None), (directory, None)];
    let missing = store.missing(wanted.into_iter()).unwrap();
    assert_eq!(missing, [absent, directory].into_iter().collect());
    let short = [(present, None), (present, Some(8)), (present, None)];
    assert!(store.missing(short.into_iter()).unwrap().contains(&present));
}

#[test]
fn only_lowercase_ids_with_a_two_digit_prefix_are_objects() {
    use std::ffi::OsStr;
    let id = ObjectId::of(b"abc");
    let parse = |hex: &str, at: usize| object_id(OsStr::new(&hex[..at]), OsStr::new(&hex[at..]));
    let hex = id.to_string();
    assert_eq!(parse(&hex, 2), Some(id));
    assert_eq!(parse(&hex, 1), None);
    assert_eq!(parse(&hex, 3), None);
    assert_eq!(parse(&hex.to_uppercase(), 2), None);
}

#[test]
fn reading_and_streaming_check_the_entire_object() {
    let world = World::new();
    let store = &world.engine.store;
    for size in [0, 17, PIECE * 2 + 7] {
        let mut data = vec![1; size];
        let id = store.put(&data).unwrap();
        let mut copy = Vec::new();
        store.copy_to(&id, &mut copy).unwrap();
        assert_eq!(copy, data);
        assert_eq!(store.read(&id).unwrap(), data);
        store.verify(&id).unwrap();

        if let Some(byte) = data.last_mut() {
            *byte += 1;
        } else {
            data.push(2);
        }
        fs::write(store.path(&id), data).unwrap();
        assert!(matches!(store.read(&id), Err(ObjectError::Damaged(actual)) if actual == id));
        assert!(matches!(store.verify(&id), Err(ObjectError::Damaged(actual)) if actual == id));

        fs::remove_file(store.path(&id)).unwrap();
        assert!(matches!(store.read(&id), Err(ObjectError::Missing(actual)) if actual == id));
        assert!(matches!(store.verify(&id), Err(ObjectError::Missing(actual)) if actual == id));
    }
}
