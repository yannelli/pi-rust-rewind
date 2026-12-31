//! Restores never delete or change what a snapshot does not cover.

use super::super::plan::Left;
use super::super::rules::Coverage;
use super::*;

fn left(paths: &[(&str, Left)]) -> Vec<(RelPath, Left)> {
    let path = |path: &str| RelPath::parse(path.as_bytes()).unwrap();
    paths.iter().map(|(p, why)| (path(p), *why)).collect()
}

#[test]
fn a_file_that_was_ignored_then_is_not_deleted_now() {
    let world = World::new();
    world.write(".gitignore", "*.env\nprivate/\n");
    world.write("my.env", "secret");
    world.write("private/a", "secret");
    let snapshot = world.snapshot();
    world.write(".gitignore", "");
    world.write("new.txt", "new");
    let report = world.restore(snapshot);
    assert_eq!(
        report.left,
        left(&[
            ("my.env", Left::UncoveredThen),
            ("private", Left::UncoveredThen)
        ])
    );
    assert_eq!(
        (world.read("my.env"), world.read("private/a")),
        ("secret".into(), "secret".into())
    );
    assert!(!world.exists("new.txt"));
    assert_eq!(world.read(".gitignore"), "*.env\nprivate/\n");
}

#[test]
fn a_file_that_is_ignored_now_does_not_change() {
    let world = World::new();
    world.write("data.txt", "one");
    world.write("dir/a", "one");
    let snapshot = world.snapshot();
    world.write(".gitignore", "data.txt\ndir/\n");
    world.write("data.txt", "two");
    world.write("dir/a", "two");
    let report = world.restore(snapshot);
    assert_eq!(
        report.left,
        left(&[
            ("data.txt", Left::UncoveredNow),
            ("dir", Left::UncoveredNow)
        ])
    );
    assert_eq!(
        (world.read("data.txt"), world.read("dir/a")),
        ("two".into(), "two".into())
    );
}

#[test]
fn a_directory_with_ignored_files_does_not_become_a_file() {
    let world = World::new();
    world.write(".gitignore", "*.log\n");
    world.write("thing", "a file");
    let snapshot = world.snapshot();
    world.remove("thing");
    world.write("thing/a.log", "ignored");
    world.write("thing/b.txt", "covered");
    let report = world.restore(snapshot);
    assert_eq!(report.left, left(&[("thing", Left::HoldsUncovered)]));
    assert_eq!(world.read("thing/a.log"), "ignored");
    assert_eq!(world.read("thing/b.txt"), "covered");
}

#[test]
fn a_new_directory_goes_away_without_its_ignored_files() {
    let world = World::new();
    world.write(".gitignore", "*.log\n");
    let snapshot = world.snapshot();
    world.write("new/a.log", "ignored");
    world.write("new/b.txt", "covered");
    world.write("new/sub/c.txt", "covered");
    world.restore(snapshot);
    assert!(!world.exists("new/b.txt") && !world.exists("new/sub"));
    assert_eq!(world.read("new/a.log"), "ignored");
}

#[test]
fn too_large_files_stay() {
    let world = World::with(&Coverage {
        max_file_bytes: 10,
        ..coverage()
    });
    world.write("grows", "small");
    world.write("large", "more than ten bytes");
    let snapshot = world.snapshot();
    world.write("grows", "now it is large");
    world.write("large", "small");
    world.write("new-large", "another large file");
    let report = world.restore(snapshot);
    assert_eq!(
        report.left,
        left(&[
            ("grows", Left::UncoveredNow),
            ("large", Left::UncoveredThen)
        ])
    );
    assert_eq!(world.read("grows"), "now it is large");
    assert_eq!(world.read("large"), "small");
    assert_eq!(world.read("new-large"), "another large file");
}

#[test]
fn a_nested_repository_stays() {
    let world = World::new();
    world.write("lib/a", "one");
    let snapshot = world.snapshot();
    world.write("lib/a", "two");
    world.write("lib/.git/HEAD", "ref");
    world.write("other/.git/HEAD", "ref");
    world.write("other/b", "b");
    let before = world.files();
    world.restore(snapshot);
    assert_eq!(world.files(), before);
}

#[cfg(unix)]
#[test]
fn unreadable_files_and_special_files_stay() {
    let world = World::new();
    world.write("closed", "one");
    world.write("dir/a", "one");
    let snapshot = world.snapshot();
    world.write("closed", "two");
    set_mode(&world.path("closed"), 0);
    world.write("dir/a", "two");
    set_mode(&world.path("dir"), 0);
    world.write("new-closed", "x");
    set_mode(&world.path("new-closed"), 0);
    let pipe = std::process::Command::new("mkfifo")
        .arg(world.path("pipe"))
        .status();
    assert!(pipe.unwrap().success());
    if std::fs::read(world.path("closed")).is_ok() {
        return; // root reads everything
    }
    let report = world.restore(snapshot);
    assert_eq!(
        report.left,
        left(&[("closed", Left::UncoveredNow), ("dir", Left::UncoveredNow)])
    );
    assert!(world.exists("pipe") && world.exists("new-closed"));
    for path in ["closed", "dir", "new-closed"] {
        set_mode(&world.path(path), 0o700);
    }
    assert_eq!(
        (world.read("closed"), world.read("dir/a")),
        ("two".into(), "two".into())
    );
}
