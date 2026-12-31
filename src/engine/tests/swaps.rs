//! Directories that become symlinks to a place outside the workspace.

use std::fs;
use std::os::unix::fs::symlink;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;

struct Scene {
    world: World,
    target: ObjectId,
    outside: PathBuf,
    outside_files: Files,
}

/// The restore changes, deletes, and creates files in `dir` and below it. `outside` has files
/// with the same names.
fn scene() -> Scene {
    let world = World::new();
    world.write("dir/changed", "one");
    world.write("dir/sub/deleted", "one");
    world.write("dir/gone/file", "one");
    world.write("top", "one");
    let target = world.snapshot();
    world.write("dir/changed", "two");
    world.remove("dir/gone");
    world.write("dir/sub/created", "two");
    world.write("dir/new/file", "two");
    world.write("top", "two");
    let outside = world.temp.path().join("outside");
    for path in [
        "changed",
        "sub/deleted",
        "sub/created",
        "new/file",
        "gone/other",
    ] {
        let path = outside.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "outside").unwrap();
    }
    let outside_files = files_of(&outside);
    Scene {
        world,
        target,
        outside,
        outside_files,
    }
}

impl Scene {
    fn restore(&self) -> bool {
        let target = Target::from(self.target);
        let restored = self
            .world
            .engine
            .restore(&self.world.session, &target, None);
        restored.is_ok()
    }

    fn assert_outside_is_unchanged(&self, context: &str) {
        assert_eq!(files_of(&self.outside), self.outside_files, "{context}");
    }
}

#[test]
fn a_directory_that_was_swapped_before_a_restore_is_replaced() {
    let scene = scene();
    let dir = scene.world.path("dir");
    fs::rename(&dir, scene.world.temp.path().join("moved")).unwrap();
    symlink(&scene.outside, &dir).unwrap();
    let before = scene.world.files();
    assert!(scene.restore());
    scene.assert_outside_is_unchanged("restore");
    assert!(!dir.is_symlink());
    assert_eq!(scene.world.read("dir/gone/file"), "one");
    scene.world.restore(scene.world.undo());
    assert_eq!(scene.world.files(), before);
    scene.assert_outside_is_unchanged("undo");
}

/// Swaps `dir` or `dir/sub` before each step in turn.
#[test]
fn a_directory_that_is_swapped_during_a_restore_leads_nowhere() {
    for swapped in ["dir", "dir/sub", "dir/new"] {
        for step in 0.. {
            let mut scene = scene();
            let dir = scene.world.path(swapped);
            let moved = scene.world.temp.path().join("moved");
            let (count, reached) = (AtomicUsize::new(0), Arc::new(AtomicBool::new(false)));
            let (outside, is_reached) = (scene.outside.clone(), reached.clone());
            scene.world.engine.hook = Some(Box::new(move || {
                if count.fetch_add(1, Ordering::SeqCst) == step {
                    is_reached.store(true, Ordering::SeqCst);
                    if fs::rename(&dir, &moved).is_ok() {
                        symlink(&outside, &dir)?;
                    }
                }
                Ok(())
            }));
            scene.restore();
            scene.assert_outside_is_unchanged(&format!("{swapped} at step {step}"));
            if !reached.load(Ordering::SeqCst) {
                break;
            }
            scene.world.engine.hook = None;
            for goal in [
                super::super::apply::Goal::Undo,
                super::super::apply::Goal::Target,
            ] {
                let _ = scene.world.engine.recover(&scene.world.session, goal);
                scene.assert_outside_is_unchanged(&format!("{swapped} at step {step}, {goal:?}"));
            }
        }
    }
}

/// Another program swaps the directory back and forth all the time.
#[cfg(not(feature = "portable-dir"))]
#[test]
fn a_race_for_a_directory_leads_nowhere() {
    let scene = scene();
    let other = scene.world.snapshot();
    let (dir, moved) = (
        scene.world.path("dir"),
        scene.world.temp.path().join("moved"),
    );
    let is_done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !is_done.load(Ordering::Relaxed) {
                if fs::rename(&dir, &moved).is_ok() {
                    let _ = symlink(&scene.outside, &dir);
                    std::thread::yield_now();
                    let _ = fs::remove_file(&dir);
                    let _ = fs::rename(&moved, &dir);
                }
            }
        });
        for round in 0..60 {
            let snapshot = [scene.target, other][round % 2];
            let target = Target::from(snapshot);
            let _ = scene
                .world
                .engine
                .restore(&scene.world.session, &target, None);
            if scene.world.engine.unfinished().unwrap().is_some() {
                let _ = scene.world.engine.abandon(&scene.world.session);
            }
        }
        is_done.store(true, Ordering::Relaxed);
    });
    scene.assert_outside_is_unchanged("race");
}
