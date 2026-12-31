//! File systems that take `readme` and `README` for the same file. The feature `portable-dir`
//! plays one on every system. On macOS and Windows these tests also run on the real one.

use std::fs;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::apply::Goal;
use super::super::restore::RestoreError;
use super::*;

/// A workspace whose name turns the play on.
fn world() -> World {
    let temp = TempDir::new().unwrap();
    let work = temp.path().join("fold-case");
    fs::create_dir(&work).unwrap();
    let work = work.canonicalize().unwrap();
    let engine = Engine::open(&temp.path().join("store"), &work, &coverage()).unwrap();
    World {
        temp,
        engine,
        session: SessionKey::new(None, "s"),
    }
}

/// Renames files and a directory so that only the case changes.
fn renamed() -> (World, ObjectId, Files, Files) {
    let world = world();
    world.write("README", "read me");
    world.write("Src/Deep/a.rs", "a");
    world.write("Src/b.rs", "b");
    let target = world.snapshot();
    let target_files = world.files();
    fs::rename(world.path("README"), world.path("readme")).unwrap();
    fs::rename(world.path("Src"), world.path("src")).unwrap();
    fs::rename(world.path("src/b.rs"), world.path("src/B.rs")).unwrap();
    let files = world.files();
    assert_ne!(files, target_files);
    (world, target, target_files, files)
}

#[test]
fn a_change_of_only_the_case_goes_back_and_forth() {
    let (world, target, target_files, files) = renamed();
    world.restore(target);
    assert_eq!(world.files(), target_files);
    world.restore(world.undo());
    assert_eq!(world.files(), files);
}

/// The restore fails at each step in turn, and rolls back or is recovered.
#[test]
fn a_change_of_only_the_case_survives_a_failure_at_any_step() {
    for step in 0.. {
        for is_crash in [false, true] {
            let (mut world, target, target_files, files) = renamed();
            let count = AtomicUsize::new(0);
            world.engine.hook = Some(Box::new(move || {
                let now = count.fetch_add(1, Ordering::SeqCst);
                match now == step || (is_crash && now > step) {
                    true => Err(std::io::Error::other("failed")),
                    false => Ok(()),
                }
            }));
            let World {
                engine, session, ..
            } = &world;
            let result = engine.restore(session, &target.into(), None);
            world.engine.hook = None;
            let context = format!("step {step}, crash {is_crash}");
            match result {
                Ok(_) => {
                    assert!(step > 15, "{context}");
                    assert_eq!(world.files(), target_files, "{context}");
                    return;
                }
                Err(RestoreError::Unfinished { .. }) => {
                    let goal = if step % 2 == 0 {
                        Goal::Undo
                    } else {
                        Goal::Target
                    };
                    let kept = world.engine.recover(&world.session, goal).unwrap();
                    let expected = if goal == Goal::Undo {
                        &files
                    } else {
                        &target_files
                    };
                    assert_eq!((kept, &world.files()), (Vec::new(), expected), "{context}");
                }
                Err(_) => assert_eq!(world.files(), files, "{context}"),
            }
        }
    }
}
