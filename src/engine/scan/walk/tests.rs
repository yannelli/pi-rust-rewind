use super::*;
use crate::engine::id::ObjectId;
use crate::engine::tests::World;

#[cfg(all(target_os = "linux", not(feature = "portable-dir")))]
#[test]
fn repeated_listings_match_every_byte_across_read_buffers() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let world = World::new();
    let root = world.engine.workspace();
    for n in 0..96 {
        let mut name = format!("{n:02}\n").into_bytes();
        name.resize(255, 0xff);
        std::fs::write(root.join(OsStr::from_bytes(&name)), b"x").unwrap();
    }
    world.write("Case", "x");
    world.snapshot();
    let last = world.engine.last();
    let known = &last.tree.dirs[&RelPath::default()];
    assert_eq!(known.records.len(), 97);

    let dir = Dir::open(root).unwrap();
    let read = || Entries::list(&dir, Some(known)).unwrap();
    for _ in 0..2 {
        assert!(matches!(read().records, Cow::Borrowed(_)));
    }
    std::fs::rename(root.join("Case"), root.join("case")).unwrap();
    let changed = read();
    assert!(matches!(changed.records, Cow::Owned(_)));
    let mut expected = dir.list().unwrap().names;
    expected.sort_unstable();
    assert!(changed.names().eq(expected.iter().map(Name::as_slice)));
    assert!(changed.names().any(|name| name == b"case"));
}

#[cfg(all(target_os = "linux", not(feature = "portable-dir")))]
#[test]
fn a_directory_change_restarts_the_packed_listing() {
    let world = World::new();
    let dir = Dir::open(world.engine.workspace()).unwrap();
    dir.set_own_bits(0o700).unwrap();
    let mut attempts = 0;
    let names = list_settled(&dir, |dir| {
        attempts += 1;
        let names = dir.list_packed()?;
        if attempts == 1 {
            world.write("added", "x");
            // Ensure even a coarse timestamp file system reports a change.
            dir.set_own_bits(0o750)?;
        }
        Ok(names)
    })
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(names, b"added\0");
}

#[test]
fn an_unchanged_listing_still_reads_ignore_files_and_cache_tags() {
    let world = World::new();
    world.write("sub/.gitignore", "a\n");
    world.write("sub/.ignore", "!a\nb\n");
    world.write("sub/CACHEDIR.TAG", "invalid");
    world.write("sub/a", "a");
    world.write("sub/b", "b");
    let sub = RelPath::parse(b"sub").unwrap();
    let item = |name: &[u8]| world.engine.last().tree.dirs[&sub].get(name).unwrap().item;
    let excluded = Item::Uncovered(Reason::Excluded);
    world.snapshot();
    assert_eq!(item(b"a").id(), Some(ObjectId::of(b"a")));
    assert_eq!(item(b"b"), excluded);
    world.write("sub/.ignore", "!b\n");
    world.snapshot();
    assert_eq!(item(b"a"), excluded);
    assert_eq!(item(b"b").id(), Some(ObjectId::of(b"b")));
    world.write(
        "sub/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55",
    );
    world.snapshot();
    let last = world.engine.last();
    assert_eq!(
        last.tree.dirs[&RelPath::default()]
            .get(b"sub")
            .unwrap()
            .item,
        excluded
    );
}
