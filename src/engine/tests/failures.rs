//! Restores that cannot run or that fail in the middle.

use std::fs;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::super::plan::Counts;
use super::super::restore::RestoreError;
use super::*;

fn try_restore(world: &World, snapshot: ObjectId) -> Result<Report, RestoreError> {
    let target = Target::from(snapshot);
    world.engine.restore(&world.session, &target, None)
}

/// The restore must change nothing, and the error must say so.
fn assert_refused(world: &World, snapshot: ObjectId, cause: &str) {
    let before = world.files();
    let error = try_restore(world, snapshot).unwrap_err();
    let text = error.to_string();
    assert!(matches!(error, RestoreError::Refused(_)), "{text}");
    assert!(
        text.contains(cause) && text.ends_with("No file was changed."),
        "{text}"
    );
    assert_eq!(world.files(), before);
    assert!(world.engine.unfinished().unwrap().is_none());
}

fn changed_world() -> (World, ObjectId) {
    let world = World::new();
    world.write("dir/a", "one");
    world.write("dir/b", "keep");
    let snapshot = world.snapshot();
    world.write("dir/a", "two");
    world.write("new", "new");
    (world, snapshot)
}

#[test]
fn a_missing_or_damaged_object_stops_a_restore() {
    let (world, snapshot) = changed_world();
    fs::write(world.object(b"one"), "ona").unwrap();
    assert_refused(&world, snapshot, "dir/a: object");
    fs::write(world.object(b"one"), "").unwrap();
    assert_refused(&world, snapshot, "is damaged");
    fs::remove_file(world.object(b"one")).unwrap();
    assert_refused(&world, snapshot, "is missing");

    let (world, snapshot) = changed_world();
    let node = world.engine.store.objects_dir();
    let id = snapshot.to_string();
    fs::write(node.join(&id[..2]).join(&id[2..]), "x").unwrap();
    assert_refused(&world, snapshot, "The checkpoint cannot be read");
}

/// The file itself still has the content that the store lost.
#[test]
fn a_damaged_copy_of_a_current_file_is_made_again() {
    let (world, snapshot) = changed_world();
    world.snapshot();
    fs::write(world.object(b"two"), "twa").unwrap();
    fs::remove_file(world.object(b"new")).unwrap();
    let before = world.files();
    world.restore(snapshot);
    assert_eq!(world.read("dir/a"), "one");
    world.restore(world.undo());
    assert_eq!(world.files(), before);
}

#[cfg(unix)]
mod unix {
    use super::*;

    /// Root ignores permission bits.
    fn is_root() -> bool {
        let output = std::process::Command::new("id").arg("-u").output();
        output.unwrap().stdout == b"0\n"
    }

    #[test]
    fn a_directory_without_write_permission_stops_a_restore() {
        if is_root() {
            return;
        }
        let (world, snapshot) = changed_world();
        set_mode(&world.path("dir"), 0o555);
        assert_refused(&world, snapshot, "dir/a: ");
        set_mode(&world.path("dir"), 0o755);
    }

    #[test]
    fn a_failed_delete_rolls_back() {
        if is_root() {
            return;
        }
        let world = World::new();
        world.write("a", "one");
        world.write("zz/old", "old");
        world.write("dir/keep", "keep");
        let snapshot = world.snapshot();
        world.write("a", "two");
        world.write("aa-new", "new");
        world.remove("zz");
        world.write("dir/new", "new");
        set_mode(&world.path("dir"), 0o555);
        let before = world.files();
        let error = try_restore(&world, snapshot).unwrap_err();
        assert!(matches!(&error, RestoreError::RolledBack { kept, .. } if kept.is_empty()));
        assert!(error.to_string().starts_with("dir/new: "), "{error}");
        assert_eq!(world.files(), before);
        assert!(world.engine.unfinished().unwrap().is_none());
        set_mode(&world.path("dir"), 0o755);
        world.restore(snapshot);
        assert!(!world.exists("dir/new") && world.exists("zz/old"));
    }

    #[test]
    fn a_store_without_write_permission_stops_snapshots_and_restores() {
        if is_root() {
            return;
        }
        let (world, snapshot) = changed_world();
        let store = world.engine.store.root().to_path_buf();
        let dirs = || {
            let objects = fs::read_dir(store.join("objects")).unwrap();
            let shards = objects.map(|entry| entry.unwrap().path());
            shards.chain([store.join("objects"), store.join("sessions"), store.clone()])
        };
        dirs().for_each(|dir| set_mode(&dir, 0o500));
        let error = world.engine.snapshot(&world.session).unwrap_err();
        assert!(
            error.to_string().starts_with("cannot write to the store"),
            "{error}"
        );
        assert_refused(&world, snapshot, "cannot write to the store");
        dirs().for_each(|dir| set_mode(&dir, 0o700));
        world.restore(snapshot);
        assert_eq!(world.read("dir/a"), "one");
    }

    /// Runs in a child process that cannot write more than 1 MB to a file.
    #[test]
    fn child_on_a_full_disk() {
        let Some(dir) = std::env::var_os("PI_REWIND_TEST_FULL_DISK") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let work = dir.join("work").canonicalize().unwrap();
        let engine = Engine::open(&dir.join("store"), &work, &coverage()).unwrap();
        let session = SessionKey::new(None, "child");
        let before = files_of(&work);
        let error = engine.snapshot(&session).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::FileTooLarge, "{error}");
        assert!(
            error.to_string().starts_with("cannot write to the store"),
            "{error}"
        );
        fs::remove_file(work.join("large")).unwrap();

        // Now the store has room, but the workspace has none for the old file.
        let target = std::env::var("PI_REWIND_TEST_TARGET").unwrap();
        let target = Target::from(ObjectId::parse(&target).unwrap());
        let error = engine.restore(&session, &target, None).unwrap_err();
        assert!(matches!(error, RestoreError::Refused(_)), "{error}");
        assert!(error.to_string().starts_with("large: "), "{error}");
        let mut now = files_of(&work);
        let large = RelPath::parse(b"large").unwrap();
        now.insert(large.clone(), before[&large].clone());
        assert_eq!(now, before);
        assert!(engine.unfinished().unwrap().is_none());
        println!("the full disk was tested");
    }

    #[test]
    fn a_full_disk_stops_snapshots_and_restores() {
        // Distinct, incompressible data must still exhaust the per-file limit
        // with compression and chunk deduplication enabled.
        let data = |mut state: u64| {
            let mut bytes = vec![0; 4 * MEGABYTE as usize];
            for word in bytes.as_chunks_mut::<8>().0 {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                word.copy_from_slice(&state.to_le_bytes());
            }
            bytes
        };
        let world = World::new();
        world.write("a", "one");
        world.write("large", data(7));
        let snapshot = world.snapshot();
        world.write("a", "two");
        world.write("large", data(8));
        let objects = world.engine.store.ids().unwrap().len();
        // The limit counts blocks of 512 or 1024 bytes. A write above it fails when the signal
        // is ignored.
        let script = "trap '' XFSZ; ulimit -f 1024; exec \"$@\"";
        let output = std::process::Command::new("sh")
            .args(["-c", script, "sh"])
            .arg(std::env::current_exe().unwrap())
            .arg("engine::tests::failures::unix::child_on_a_full_disk")
            .args(["--exact", "--nocapture"])
            .env("PI_REWIND_TEST_FULL_DISK", world.temp.path())
            .env("PI_REWIND_TEST_TARGET", snapshot.to_string())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("the full disk was tested"), "{text}");
        assert!(world.engine.store.ids().unwrap().len() >= objects);
        let temps = fs::read_dir(world.engine.store.objects_dir()).unwrap();
        let mut temps = temps.map(|entry| entry.unwrap().file_name());
        assert!(temps.all(|name| !name.to_string_lossy().starts_with('.')));
        let mut packs = fs::read_dir(world.engine.store.root().join("packs")).unwrap();
        assert!(packs.all(|p| !p.unwrap().file_name().to_string_lossy().starts_with('.')));
        world.restore(snapshot);
        assert_eq!(fs::read(world.path("large")).unwrap(), data(7));
        assert_eq!(world.read("a"), "one");
    }
}

/// A restore that changes, deletes, and creates files.
fn busy_world() -> (World, ObjectId) {
    let world = World::new();
    world.write("dir/a", "one");
    world.write("gone/file", "gone");
    world.write("other", "one");
    let snapshot = world.snapshot();
    world.write("dir/a", "two");
    world.write("other", "two");
    world.write("new", "new");
    world.remove("gone");
    (world, snapshot)
}

const EDIT: &str = "by another program";

/// Writes [`EDIT`] to `path` at one step. With `is_crash`, no later step happens. Returns
/// whether the restore got that far.
fn edit_at(world: &mut World, path: &str, step: usize, is_crash: bool) -> Arc<AtomicBool> {
    let (count, file) = (AtomicUsize::new(0), world.path(path));
    let is_reached = Arc::new(AtomicBool::new(false));
    let reached = is_reached.clone();
    world.engine.hook = Some(Box::new(move || {
        let now = count.fetch_add(1, Ordering::SeqCst);
        if now == step {
            reached.store(true, Ordering::SeqCst);
            fs::create_dir_all(file.parent().unwrap())?;
            fs::write(&file, EDIT)?;
        }
        match is_crash && now > step {
            true => Err(std::io::Error::other("killed")),
            false => Ok(()),
        }
    }));
    is_reached
}

/// A program writes to a file of the plan before each step in turn. Its text must survive.
#[test]
fn a_file_that_changes_during_a_restore_keeps_the_change() {
    for path in ["dir/a", "new", "gone/file"] {
        let mut rolled_back = 0;
        for step in 0.. {
            let (mut world, snapshot) = busy_world();
            let is_reached = edit_at(&mut world, path, step, false);
            let result = try_restore(&world, snapshot);
            if !is_reached.load(Ordering::SeqCst) {
                assert_eq!(result.unwrap().counts.total(), 4);
                break;
            }
            assert_eq!(world.read(path), EDIT, "{path} at step {step}");
            match result {
                Ok(_) => assert_eq!(world.read("other"), "one"),
                Err(RestoreError::RolledBack { .. } | RestoreError::Refused(_)) => {
                    rolled_back += 1;
                    assert_eq!(world.read("other"), "two", "{path} at step {step}");
                }
                Err(error) => panic!("{path} at step {step}: {error}"),
            }
            assert!(world.engine.unfinished().unwrap().is_none());
        }
        assert!(rolled_back > 0, "{path}");
    }
}

/// The same, and pi dies right after the write. The text can then be under a temporary name,
/// so the recovery gives it a visible one and reports it.
#[test]
fn a_change_right_before_a_crash_is_not_lost() {
    use super::super::apply::Goal;
    let mut under_temporary_name = 0;
    for path in ["dir/a", "new", "gone/file"] {
        for step in 0.. {
            let (mut world, snapshot) = busy_world();
            let is_reached = edit_at(&mut world, path, step, true);
            let result = try_restore(&world, snapshot);
            world.engine.hook = None;
            if !is_reached.load(Ordering::SeqCst) {
                break;
            }
            let context = format!("{path} at step {step}");
            let kept = match result {
                Err(RestoreError::Unfinished { .. }) => {
                    let goal = if step % 2 == 0 {
                        Goal::Undo
                    } else {
                        Goal::Target
                    };
                    world.engine.recover(&world.session, goal).unwrap()
                }
                _ => Vec::new(),
            };
            let files = world.files();
            let has_edit =
                |thing: &Thing| matches!(thing, Thing::File(text, _) if text == EDIT.as_bytes());
            let place = files.iter().find(|(_, thing)| has_edit(thing));
            let (place, _) = place.unwrap_or_else(|| panic!("lost: {context}"));
            if place.to_string() != path {
                under_temporary_name += 1;
                let name = place.to_string();
                assert!(name.ends_with(".kept-1"), "{context}: {name}");
                assert!(kept.contains(place), "{context}: {kept:?}");
            }
        }
    }
    let can_happen = cfg!(all(unix, not(feature = "portable-dir")));
    assert_eq!(under_temporary_name > 0, can_happen);
}

#[test]
fn a_restore_waits_for_its_turn_and_reports_what_it_does() {
    let (world, snapshot) = changed_world();
    let preview = world.engine.preview(&Target::from(snapshot)).unwrap();
    let expected = Counts {
        changed: 1,
        created: 0,
        deleted: 1,
    };
    assert_eq!(preview.counts, expected);
    assert_eq!(world.read("dir/a"), "two");
    let handle = world.engine.journal.share();
    std::thread::scope(|scope| {
        let restore = scope.spawn(|| world.restore(snapshot));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert_eq!(world.read("dir/a"), "two");
        drop(handle);
        assert_eq!(restore.join().unwrap().counts, expected);
    });
    assert_eq!(world.read("dir/a"), "one");
}

/// The scan took a file for unchanged that is not. No snapshot has its content.
#[test]
fn a_change_that_the_scan_missed_is_not_overwritten() {
    let world = World::new();
    world.write("a", "one");
    let snapshot = world.snapshot();
    world.write("a", "two");
    world.snapshot();
    world.write("a", "six");
    let dir = super::super::dir::Dir::open(world.engine.workspace()).unwrap();
    let stat = dir.meta(b"a").unwrap().unwrap().stat;
    world.edit_last_scan(|record| (record.stat, record.settled) = (stat, true));
    assert_refused(&world, snapshot, "a: it changed during the restore");
    world.restore(snapshot);
    assert_eq!(world.read("a"), "one");
    world.restore(world.undo());
    assert_eq!(world.read("a"), "six");
}

#[test]
fn a_restore_insists_on_the_plan_that_the_user_saw() {
    let (world, snapshot) = changed_world();
    let target = Target::from(snapshot);
    let preview = world.engine.preview(&target).unwrap();
    world.write("another", "x");
    let restore = |plan| world.engine.restore(&world.session, &target, plan);
    let error = restore(preview.plan).unwrap_err().to_string();
    assert!(
        error.starts_with("The files changed after the question"),
        "{error}"
    );
    assert_eq!(world.read("another"), "x");
    let preview = world.engine.preview(&target).unwrap();
    assert_eq!(restore(preview.plan).unwrap(), preview);
}

#[test]
fn a_restore_that_failed_is_not_the_last_one() {
    let (mut world, snapshot) = changed_world();
    world.restore(snapshot);
    let undo = world.undo();
    world.write("dir/a", "three");
    let steps = AtomicUsize::new(0);
    world.engine.hook = Some(Box::new(move || {
        match steps.fetch_add(1, Ordering::SeqCst) == 3 {
            true => Err(std::io::Error::other("failed")),
            false => Ok(()),
        }
    }));
    try_restore(&world, snapshot).unwrap_err();
    world.engine.hook = None;
    assert_eq!((world.undo(), world.read("dir/a")), (undo, "three".into()));
}

/// The undo needs the directory nodes too.
#[test]
fn a_damaged_node_of_the_current_files_is_made_again() {
    let (world, snapshot) = changed_world();
    let before = world.files();
    let now = world.snapshot().to_string();
    let objects = world.engine.store.objects_dir();
    fs::write(objects.join(&now[..2]).join(&now[2..]), "damaged").unwrap();
    world.restore(snapshot);
    world.restore(world.undo());
    assert_eq!(world.files(), before);
}
