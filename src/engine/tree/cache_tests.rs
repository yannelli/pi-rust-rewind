use std::fs;
use std::path::Path;

use super::*;
use crate::engine::codec::{Reader, Writer};
use crate::engine::node::{Mode, Reason};
use crate::engine::stat::Time;
use crate::engine::tests::{World, coverage};

fn load(world: &World) -> Option<(Tree, String)> {
    let engine = &world.engine;
    Tree::load_from(&engine.scan_file, engine.workspace(), &engine.store)
}

#[test]
fn both_formats_keep_distinct_metadata_for_shared_nodes() {
    let world = World::new();
    let engine = &world.engine;
    let mut tree = Tree::default();
    let mut add = |path: RelPath, records: Vec<Record>| {
        let entries = records.iter().map(|r| (&r.name[..], r.item));
        let node = engine.store.put(&node::encode(entries)).unwrap();
        tree.dirs
            .insert(path, Arc::new(DirRecord { node, records }));
        node
    };
    let file = engine.store.put(b"abc").unwrap();
    let target = engine.store.put(b"dst").unwrap();
    let mut root = Vec::new();
    for index in 0..12 {
        let name = vec![b'a' + index];
        let stat = Stat {
            size: 3,
            mode: 0o100_600,
            inode: u64::MAX - u64::from(index),
            modified: Time {
                seconds: -5,
                nanos: u32::from(index),
            },
            changed: Time {
                seconds: 2,
                nanos: 999_999_999,
            },
        };
        let records = vec![
            Record {
                name: b".git".to_vec(),
                item: Item::Uncovered(Reason::Excluded),
                stat: Stat::default(),
                settled: false,
            },
            Record {
                name: b"f-\xff-confidential".to_vec(),
                item: Item::File {
                    id: file,
                    mode: Mode::Bits(0o600),
                },
                stat,
                settled: index % 2 == 0,
            },
            Record {
                name: b"link".to_vec(),
                item: Item::Link {
                    id: target,
                    directory: true,
                },
                stat: Stat {
                    size: 42,
                    mode: 0o120_777,
                    ..stat
                },
                settled: index % 2 != 0,
            },
        ];
        let id = add(RelPath::parse(&name).unwrap(), records);
        root.push(Record {
            name,
            item: Item::Dir {
                id,
                mode: Mode::Bits(0o700),
            },
            stat: Stat::default(),
            settled: false,
        });
    }
    add(RelPath::default(), root);
    let scan = &engine.scan_file;
    let work = engine.workspace();
    tree.save(scan, work, "g1").unwrap();
    let bytes = fs::read(scan).unwrap();
    assert!(bytes.starts_with(b"pi-rewind scan 2\n"));
    for absent in [
        file.as_bytes().as_slice(),
        target.as_bytes(),
        b"f-\xff-confidential",
    ] {
        assert!(!bytes.windows(absent.len()).any(|part| part == absent));
    }
    let (loaded, generation) = load(&world).unwrap();
    assert_eq!(loaded.dirs, tree.dirs);
    assert_eq!(generation, "g1");
    loaded.save(scan, work, &generation).unwrap();
    assert_eq!(fs::read(scan).unwrap(), bytes);
    assert!(Tree::load_from(scan, Path::new("/other"), &engine.store).is_none());
    for at in [0, 19, 60, bytes.len() - 1] {
        let mut damaged = bytes.clone();
        damaged[at] ^= 1;
        fs::write(scan, damaged).unwrap();
        assert!(load(&world).is_none());
    }
    let legacy = tree.serialize(work, "g0", false).unwrap();
    assert!(legacy.starts_with(b"pi-rewind scan 1\n"));
    fs::write(scan, legacy).unwrap();
    let (loaded, generation) = load(&world).unwrap();
    assert_eq!(loaded.dirs, tree.dirs);
    assert_eq!(generation, "g0");
}

#[test]
fn a_missing_or_damaged_child_node_forces_a_fresh_scan() {
    for missing in [true, false] {
        let world = World::new();
        world.write("src/a", "old");
        world.write("src/gone", "gone");
        let before = world.snapshot();
        world.engine.save_scan().unwrap();
        let tree = load(&world).unwrap().0;
        let bytes = tree.dirs[&RelPath::parse(b"src").unwrap()].encode();
        let path = world.object(&bytes);
        if missing {
            fs::remove_file(&path).unwrap();
        } else {
            fs::write(&path, vec![0; bytes.len()]).unwrap();
        }
        assert!(load(&world).is_none());
        assert_eq!(path.exists(), !missing);
        world.remove("src/gone");
        world.write("src/a", "new");
        let world = world.reopen(&coverage());
        let after = world.snapshot();
        assert_ne!(after, before);
        let root = world.engine.store.read_node(&after).unwrap();
        let child = root.entries()[0].1.id().unwrap();
        let node = world.engine.store.read_node(&child).unwrap();
        assert_eq!(node.entries().len(), 1);
        assert_eq!(node.entries()[0].1.id(), Some(ObjectId::of(b"new")));
    }
}

#[test]
fn stale_generation_keeps_a_missing_file_record_until_the_scan() {
    let world = World::new();
    world.write("gone", "old");
    let before = world.snapshot();
    world.edit_last_scan(|record| record.settled = true);
    world.engine.save_scan().unwrap();
    let previous = world.engine.store.generation().unwrap();
    fs::remove_file(world.object(b"old")).unwrap();
    let current = world.engine.store.renew_generation().unwrap();
    world.remove("gone");
    let world = world.reopen(&coverage());
    assert_eq!(load(&world).unwrap().1, previous);
    {
        let mut last = world.engine.last();
        world.engine.refresh(&mut last).unwrap();
        assert_eq!(last.generation, current);
        assert!(!last.is_saved);
        let dir = &last.tree.dirs[&RelPath::default()];
        assert!(!dir.get(b"gone").unwrap().settled);
    }
    let after = world.snapshot();
    assert_ne!(before, after);
    assert!(
        world
            .engine
            .store
            .read_node(&after)
            .unwrap()
            .entries()
            .is_empty()
    );
    world.engine.save_scan().unwrap();
    assert_eq!(load(&world).unwrap().1, current);
}

#[test]
fn rejects_malformed_tables_even_with_a_valid_checksum() {
    let world = World::new();
    world.write("a", "x");
    let id = world.snapshot();
    let file = world.temp.path().join("scan");
    let work = world.engine.workspace();
    let accepts = |generation: &[u8], body: &[u8]| {
        let mut data = Writer::default();
        data.bytes(work.as_os_str().as_encoded_bytes());
        data.bytes(generation);
        data.raw(body);
        let mut bytes = Writer(b"pi-rewind scan 2\n".to_vec());
        bytes.raw(ObjectId::of(&data.0).as_bytes());
        bytes.raw(&data.0);
        fs::write(&file, bytes.0).unwrap();
        Tree::load_from(&file, work, &world.engine.store).is_some()
    };
    let table = |paths: &[&[u8]], count: u32, metadata: &[u8]| {
        let mut out = Writer::default();
        out.u64(paths.len() as u64);
        for path in paths {
            out.bytes(path);
            out.raw(id.as_bytes());
            out.u32(count);
            out.bytes(metadata);
        }
        out.0
    };
    let valid = table(&[b""], 1, &[0]);
    assert!(accepts(b"g", &valid));
    assert!(!accepts(b"", &valid));
    assert!(!accepts(b"\xff", &valid));
    for end in 0..valid.len() {
        assert!(!accepts(b"g", &valid[..end]));
    }
    for bad in [
        u64::MAX.to_le_bytes().to_vec(),
        table(&[b""], u32::MAX, &[0]),
        table(&[b""], 0, &[]),
        table(&[b""], 1, &[0, 0]),
        table(&[b""], 1, &[0x80]),
        table(&[b"", b""], 1, &[0]),
        table(&[b"", b"orphan"], 1, &[0]),
        table(&[b".."], 1, &[0]),
        [valid, vec![0]].concat(),
    ] {
        assert!(!accepts(b"g", &bad));
    }
}

#[test]
fn rejects_malformed_legacy_records() {
    let dir = |count, name: &[u8], settled, nanos| {
        let mut out = Writer::default();
        out.bytes(&[]);
        out.raw(&[0; 32]);
        out.u32(count);
        out.bytes(name);
        Item::Uncovered(Reason::Excluded).encode(&mut out);
        out.u8(settled);
        out.raw(&[0; 40]);
        out.u32(nanos);
        out.0
    };
    let valid = dir(1, b"a", 0, 0);
    assert!(legacy::decode(Reader(&valid)).is_some());
    for bytes in [
        dir(u32::MAX, b"a", 0, 0),
        dir(1, b"a/b", 0, 0),
        dir(1, b"a", 2, 0),
        dir(1, b"a", 0, 1_000_000_000),
        [valid.clone(), valid].concat(),
    ] {
        assert!(legacy::decode(Reader(&bytes)).is_none());
    }
}
