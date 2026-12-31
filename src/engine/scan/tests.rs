use std::fs::{File, FileTimes};

use super::*;
use crate::engine::id::ObjectId;
use crate::engine::rules::Coverage;
use crate::engine::tests::{MEGABYTE, World, coverage};

fn scan(world: &World, known: &Tree, started: Time) -> Tree {
    Scan {
        root: Dir::open(world.engine.workspace()).unwrap(),
        store: &world.engine.store,
        rules: &world.engine.rules,
        known,
        started,
    }
    .run()
    .unwrap()
}

/// Give the existing files settled timestamps without waiting for the clock.
fn settled(world: &World) -> Tree {
    let mut later = Time::now();
    later.seconds += 10;
    scan(world, &Tree::default(), later)
}

#[test]
fn a_rename_and_an_edit_change_only_their_branch() {
    let world = World::new();
    world.write("src/a", "a");
    world.write("src/b", "b");
    world.write("docs/.hidden", "doc");
    let known = settled(&world);
    let same = scan(&world, &known, Time::now());
    assert!(same.is_same_as(&known));

    world.remove("src/a");
    world.write("src/z", "new");
    world.write("src/b", "edited");
    let changed = scan(&world, &same, Time::now());
    let docs = RelPath::parse(b"docs").unwrap();
    assert!(Arc::ptr_eq(&same.dirs[&docs], &changed.dirs[&docs]));
    let root = RelPath::default();
    assert_ne!(same.dirs[&root].node, changed.dirs[&root].node);
    let records = &changed.dirs[&root.join(b"src")].records;
    assert_eq!(records.len(), 2);
    assert_eq!(records[0].name, b"b");
    assert_eq!(records[0].item.id(), Some(ObjectId::of(b"edited")));
    assert_eq!(records[1].name, b"z");
    assert_eq!(records[1].item.id(), Some(ObjectId::of(b"new")));
}

#[test]
fn an_ancestor_ignore_edit_invalidates_matches_below_a_cached_ignore_file() {
    let world = World::new();
    world.write("src/.ignore", "*.tmp\n");
    world.write("src/a", "a");
    world.write("src/b", "b");
    let known = settled(&world);
    let src = RelPath::parse(b"src").unwrap();
    let item = |tree: &Tree, name: &[u8]| tree.dirs[&src].get(name).unwrap().item;
    let excluded = Item::Uncovered(Reason::Excluded);
    world.write(".gitignore", "src/a\n");
    let first = scan(&world, &known, Time::now());
    assert_eq!(item(&first, b"a"), excluded);
    assert!(first.dirs[&src].get(b"b").unwrap().settled);

    let file = world.path(".gitignore");
    let modified = file.metadata().unwrap().modified().unwrap();
    world.write(".gitignore", "src/b\n");
    File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_times(FileTimes::new().set_modified(modified))
        .unwrap();
    let second = scan(&world, &first, Time::now());
    assert_eq!(item(&second, b"a").id(), Some(ObjectId::of(b"a")));
    assert_eq!(item(&second, b"b"), excluded);

    world.remove(".gitignore");
    let third = scan(&world, &second, Time::now());
    assert_eq!(item(&third, b"b").id(), Some(ObjectId::of(b"b")));
}

#[test]
fn a_saved_scan_does_not_override_new_exclusions() {
    let world = World::new();
    world.write(".hidden", "old");
    world.snapshot();
    world.edit_last_scan(|record| record.settled = true);
    world.engine.save_scan().unwrap();

    let world = world.reopen(&Coverage {
        exclude: vec![".hidden".to_owned()],
        ..coverage()
    });
    world.snapshot();
    let last = world.engine.last();
    let entry = last.tree.dirs[&RelPath::default()].get(b".hidden").unwrap();
    assert_eq!(entry.item, Item::Uncovered(Reason::Excluded));
}

#[test]
fn an_unsettled_large_file_is_rehashed_even_when_its_stat_matches() {
    let world = World::new();
    let mut content = vec![0; 2 * MEGABYTE as usize];
    world.write("large", &content);
    let before = world.snapshot();

    *content.last_mut().unwrap() = 1;
    world.write("large", &content);
    let dir = Dir::open(world.engine.workspace()).unwrap();
    let stat = dir.meta(b"large").unwrap().unwrap().stat;
    world.edit_last_scan(|record| {
        record.stat = stat;
        record.settled = false;
    });
    assert_ne!(world.snapshot(), before);
    let id = ObjectId::of(&content);
    world.engine.store.verify(&id).unwrap();
    let last = world.engine.last();
    assert_eq!(
        last.tree.dirs[&RelPath::default()].records[0].item.id(),
        Some(id)
    );
}

#[test]
fn equal_stat_data_cannot_turn_a_file_into_a_cached_link() {
    let world = World::new();
    world.write("x", "file");
    world.snapshot();
    world.edit_last_scan(|record| {
        record.settled = true;
        record.item = Item::Link {
            id: ObjectId::of(b"link"),
            directory: false,
        };
    });
    world.snapshot();
    let last = world.engine.last();
    let entry = last.tree.dirs[&RelPath::default()].get(b"x").unwrap();
    assert!(matches!(entry.item, Item::File { .. }));
    assert_eq!(entry.item.id(), Some(ObjectId::of(b"file")));
}
