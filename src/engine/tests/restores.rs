//! Round trips: a snapshot, changes, a restore, and its undo.

use std::fs;

use super::super::plan::Counts;
use super::*;

/// Changes the files, restores, and undoes. Both times the files must be exactly as before.
fn round_trip(world: &World, change: impl FnOnce(&World)) -> Counts {
    let before = world.files();
    let snapshot = world.snapshot();
    change(world);
    let after = world.files();
    assert_ne!(before, after, "the change does nothing");
    let report = world.restore(snapshot);
    assert_eq!(world.files(), before);
    assert_eq!(report.left, []);
    world.restore(world.undo());
    assert_eq!(world.files(), after);
    report.counts
}

#[test]
fn edits_new_files_and_deleted_trees() {
    let world = World::new();
    world.write("a.txt", "one");
    world.write("empty", "");
    world.write("src/deep/er/x.rs", "x");
    world.write("gone/1.txt", "1");
    world.write("gone/sub/2.txt", "2");
    fs::create_dir_all(world.path("hollow/dir")).unwrap();
    let counts = round_trip(&world, |world| {
        world.write("a.txt", "two");
        world.write("empty", "not empty");
        world.write("new/deep/file", "n");
        world.remove("gone");
        world.remove("hollow");
        fs::create_dir_all(world.path("another/hollow")).unwrap();
    });
    let expected = Counts {
        changed: 2,
        created: 2,
        deleted: 1,
    };
    assert_eq!(counts, expected);
}

#[test]
fn a_file_becomes_a_directory_and_a_directory_a_file() {
    let world = World::new();
    world.write("file", "f");
    world.write("dir/a/b", "b");
    world.write("dir/c", "c");
    round_trip(&world, |world| {
        world.remove("file");
        world.write("file/x/y", "y");
        world.remove("dir");
        world.write("dir", "now a file");
    });
}

#[test]
fn large_files_and_equal_files() {
    let world = World::new();
    let large: Vec<u8> = (0..3 * MEGABYTE as u32).map(|n| (n % 251) as u8).collect();
    world.write("large", &large);
    world.write("copy", &large);
    round_trip(&world, |world| {
        world.write("large", [&large[..], b"!"].concat());
        world.remove("copy");
    });
    let id = ObjectId::of(&large);
    assert!(world.engine.store.ids().unwrap().contains(&id));
    assert_eq!(world.engine.store.read(&id).unwrap(), large);
}

#[test]
fn a_restore_to_the_same_files_changes_nothing() {
    let world = World::new();
    world.write("a", "a");
    let snapshot = world.snapshot();
    let report = world.restore(snapshot);
    assert_eq!((report.counts.total(), report.left), (0, Vec::new()));
    let list = world.engine.sessions.read(&world.session).unwrap().unwrap();
    assert_eq!(list.last_restore, None);
}

#[test]
fn a_restore_works_in_a_later_process() {
    let world = World::new();
    world.write("a", "one");
    let snapshot = world.snapshot();
    world.engine.save_scan().unwrap();
    world.write("a", "two");
    let world = world.reopen(&coverage());
    world.restore(snapshot);
    assert_eq!(world.read("a"), "one");
}

#[cfg(unix)]
mod unix {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn symlinks_are_restored_and_never_followed() {
        let world = World::new();
        let outside = world.temp.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("file"), "outside").unwrap();
        world.write("dir/file", "inside");
        symlink("dir/file", world.path("to-file")).unwrap();
        symlink("dir", world.path("to-dir")).unwrap();
        symlink("nowhere/at/all", world.path("dangling")).unwrap();
        symlink(&outside, world.path("out")).unwrap();
        round_trip(&world, |world| {
            world.remove("to-file");
            symlink("other", world.path("to-file")).unwrap();
            world.remove("to-dir");
            world.write("to-dir/file", "a real directory now");
            world.remove("dangling");
            world.write("dangling", "a file now");
            world.remove("out");
        });
        assert_eq!(files_of(&outside).len(), 1);
        assert_eq!(fs::read_to_string(outside.join("file")).unwrap(), "outside");
    }

    #[test]
    fn a_file_behind_a_link_does_not_change() {
        let world = World::new();
        let outside = world.temp.path().join("target");
        fs::write(&outside, "outside").unwrap();
        world.write("x", "a file");
        let snapshot = world.snapshot();
        world.remove("x");
        symlink(&outside, world.path("x")).unwrap();
        world.restore(snapshot);
        assert_eq!(world.read("x"), "a file");
        assert_eq!(fs::read_to_string(&outside).unwrap(), "outside");
    }

    #[test]
    fn permission_bits_come_back() {
        let world = World::new();
        world.write("run.sh", "#!/bin/sh");
        set_mode(&world.path("run.sh"), 0o755);
        world.write("secret", "s");
        set_mode(&world.path("secret"), 0o600);
        world.write("private/key", "k");
        set_mode(&world.path("private"), 0o700);
        world.write("closed/file", "c");
        set_mode(&world.path("closed"), 0o555);
        let snapshot = world.snapshot();

        set_mode(&world.path("run.sh"), 0o644);
        world.write("secret", "changed");
        set_mode(&world.path("secret"), 0o644);
        world.remove("private");
        set_mode(&world.path("closed"), 0o755);
        world.remove("closed");
        let report = world.restore(snapshot);
        assert_eq!((report.counts.changed, report.counts.created), (2, 2));
        let bits = ["run.sh", "secret", "private", "closed"].map(|path| mode(&world.path(path)));
        assert_eq!(bits, [0o755, 0o600, 0o700, 0o555]);
        set_mode(&world.path("closed"), 0o755);
    }

    #[test]
    fn a_read_only_directory_goes_away_and_comes_back() {
        let world = World::new();
        let snapshot = world.snapshot();
        world.write("closed/sub/file", "x");
        set_mode(&world.path("closed/sub"), 0o555);
        set_mode(&world.path("closed"), 0o555);
        let files = world.files();
        world.restore(snapshot);
        assert!(!world.exists("closed"));
        world.restore(world.undo());
        assert_eq!(world.files(), files);
        assert_eq!(mode(&world.path("closed/sub")), 0o555);
        set_mode(&world.path("closed"), 0o755);
        set_mode(&world.path("closed/sub"), 0o755);
    }

    #[test]
    fn names_can_be_any_bytes() {
        let world = World::new();
        let names: [&[u8]; 6] = [
            b"with space",
            b"new\nline",
            "ünïcode 日本".as_bytes(),
            b"100% \"quoted\" \\ back",
            b"-rf",
            b" ",
        ];
        for name in names {
            let dir = world.engine.workspace().join(OsStr::from_bytes(name));
            fs::create_dir(&dir).unwrap();
            fs::write(dir.join(OsStr::from_bytes(name)), name).unwrap();
        }
        round_trip(&world, |world| {
            for name in &names[..4] {
                fs::remove_dir_all(world.engine.workspace().join(OsStr::from_bytes(name))).unwrap();
            }
            fs::write(world.path("-rf/-rf"), "x").unwrap();
        });
    }

    // macOS allows only UTF-8 names.
    #[cfg(target_os = "linux")]
    #[test]
    fn names_that_are_not_utf_8_survive() {
        let world = World::new();
        let name = OsStr::from_bytes(b"caf\xe9\xff");
        fs::create_dir(world.engine.workspace().join(name)).unwrap();
        fs::write(world.engine.workspace().join(name).join(name), "x").unwrap();
        round_trip(&world, |world| {
            fs::remove_dir_all(world.engine.workspace().join(name)).unwrap();
        });
    }
}
