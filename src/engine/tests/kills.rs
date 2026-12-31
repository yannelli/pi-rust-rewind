//! A restore that ends at any step, as by a crash, can be finished and undone.

use std::io;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::apply::Goal;
use super::super::restore::RestoreError;
use super::*;

const KILL_AT: &str = "PI_REWIND_TEST_KILL_AT";
const KILL_IN: &str = "PI_REWIND_TEST_KILL_IN";

/// A workspace and a snapshot whose restore needs every kind of step.
struct Scene {
    world: World,
    target: ObjectId,
    target_files: Files,
    files: Files,
}

fn scene() -> Scene {
    let world = World::new();
    world.write(".gitignore", "*.log\n");
    world.write("changed", "old");
    world.write("deleted/deep/file", "deleted");
    world.write("was-file", "file");
    world.write("was-dir/a", "a");
    world.write("was-dir/b/c", "c");
    world.write("holds/covered", "covered");
    #[cfg(unix)]
    std::os::unix::fs::symlink("changed", world.path("link")).unwrap();
    let target = world.snapshot();
    let target_files = world.files();
    world.write("changed", "new");
    world.remove("deleted");
    world.remove("was-file");
    world.write("was-file/x/y", "y");
    world.remove("was-dir");
    world.write("was-dir", "file now");
    world.write("created/deep/file", "created");
    #[cfg(unix)]
    {
        world.remove("link");
        world.write("link", "a file now");
    }
    let files = world.files();
    Scene {
        world,
        target,
        target_files,
        files,
    }
}

/// Lets `steps` steps pass and fails every later one, so nothing changes after that point.
fn stop_after(world: &mut World, steps: usize) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    world.engine.hook = Some(Box::new(move || {
        match counter.fetch_add(1, Ordering::SeqCst) < steps {
            true => Ok(()),
            false => Err(io::Error::other("killed")),
        }
    }));
    count
}

fn try_restore(scene: &Scene) -> Result<Report, RestoreError> {
    let target = Target::from(scene.target);
    scene
        .world
        .engine
        .restore(&scene.world.session, &target, None)
}

fn steps_of_a_restore() -> usize {
    let mut scene = scene();
    let count = stop_after(&mut scene.world, usize::MAX);
    try_restore(&scene).unwrap();
    assert_eq!(scene.world.files(), scene.target_files);
    count.load(Ordering::SeqCst)
}

fn expected(scene: &Scene, goal: Goal) -> &Files {
    match goal {
        Goal::Target => &scene.target_files,
        Goal::Undo => &scene.files,
    }
}

#[test]
fn a_restore_that_stops_at_any_step_can_be_finished_or_undone() {
    let steps = steps_of_a_restore();
    assert!(steps > 25, "the scene needs more steps: {steps}");
    for step in 0..steps {
        for goal in [Goal::Target, Goal::Undo] {
            let mut scene = scene();
            stop_after(&mut scene.world, step);
            let _ = try_restore(&scene);
            scene.world = scene.world.reopen(&coverage());
            let World {
                engine, session, ..
            } = &scene.world;
            if step == 0 {
                assert!(engine.unfinished().unwrap().is_none());
                assert_eq!(scene.world.files(), scene.files);
                continue;
            }
            assert!(engine.unfinished().unwrap().is_some(), "step {step}");
            engine.preview(&Target::from(scene.target)).unwrap();
            let refused = try_restore(&scene).unwrap_err();
            assert!(matches!(refused, RestoreError::Refused(_)), "{refused}");
            let kept = engine.recover(session, goal).unwrap();
            assert_eq!(kept, [], "step {step}, {goal:?}");
            assert_eq!(
                &scene.world.files(),
                expected(&scene, goal),
                "step {step}, {goal:?}"
            );
            assert!(engine.unfinished().unwrap().is_none());
        }
    }
}

#[test]
fn a_recovery_that_stops_at_any_step_can_be_repeated() {
    let steps = steps_of_a_restore();
    for first in [steps / 2, steps - 4] {
        for second in 0..steps {
            for goal in [Goal::Target, Goal::Undo] {
                let mut scene = scene();
                stop_after(&mut scene.world, first);
                try_restore(&scene).unwrap_err();
                stop_after(&mut scene.world, second);
                let _ = scene.world.engine.recover(&scene.world.session, goal);
                scene.world = scene.world.reopen(&coverage());
                if scene.world.engine.unfinished().unwrap().is_some() {
                    let other = scene.world.engine.recover(&scene.world.session, goal);
                    assert_eq!(other.unwrap(), []);
                }
                let context = format!("steps {first} and {second}, {goal:?}");
                assert_eq!(&scene.world.files(), expected(&scene, goal), "{context}");
            }
        }
    }
}

/// One step fails and the restore rolls back. The rollback is killed too.
#[test]
fn a_rollback_that_stops_at_any_step_can_be_finished_or_undone() {
    let steps = steps_of_a_restore();
    for failed in 0..steps {
        for after in [usize::MAX, 0, 2, 5, 9] {
            let mut scene = scene();
            let count = AtomicUsize::new(0);
            scene.world.engine.hook = Some(Box::new(move || {
                let step = count.fetch_add(1, Ordering::SeqCst);
                let is_dead = after != usize::MAX && step > failed + after;
                match step == failed || is_dead {
                    true => Err(io::Error::other("failed")),
                    false => Ok(()),
                }
            }));
            let result = try_restore(&scene);
            scene.world.engine.hook = None;
            let context = format!("failed at {failed}, killed after {after}: {result:?}");
            let goal = if failed % 2 == 0 {
                Goal::Undo
            } else {
                Goal::Target
            };
            if scene.world.engine.unfinished().unwrap().is_some() {
                let World {
                    engine, session, ..
                } = &scene.world;
                assert_eq!(engine.recover(session, goal).unwrap(), [], "{context}");
                assert_eq!(&scene.world.files(), expected(&scene, goal), "{context}");
            } else {
                assert!(result.is_err(), "{context}");
                assert_eq!(scene.world.files(), scene.files, "{context}");
                assert_eq!(scene.world.newest(), None, "{context}");
            }
        }
    }
}

/// Runs in a child process of the next test and dies in the middle of a restore.
#[test]
fn child_that_dies() {
    let (Ok(step), Some(dir)) = (std::env::var(KILL_AT), std::env::var_os(KILL_IN)) else {
        return;
    };
    let step: usize = step.parse().unwrap();
    let dir = PathBuf::from(dir);
    let work = dir.join("work").canonicalize().unwrap();
    let mut engine = Engine::open(&dir.join("store"), &work, &coverage()).unwrap();
    let count = AtomicUsize::new(0);
    engine.hook = Some(Box::new(move || {
        if count.fetch_add(1, Ordering::SeqCst) == step {
            // No destructor runs, as after a kill. An abort would write a core dump each time.
            std::process::exit(9);
        }
        Ok(())
    }));
    let target: Target = ObjectId::parse(&std::env::var("PI_REWIND_TEST_TARGET").unwrap())
        .unwrap()
        .into();
    let session = SessionKey::new(None, "child");
    let _ = engine.restore(&session, &target, None);
}

#[test]
fn a_killed_process_leaves_a_restore_that_can_be_finished_or_undone() {
    let steps = steps_of_a_restore();
    for step in 0..steps {
        let scene = scene();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["engine::tests::kills::child_that_dies", "--exact"])
            .env(KILL_AT, step.to_string())
            .env(KILL_IN, scene.world.temp.path())
            .env("PI_REWIND_TEST_TARGET", scene.target.to_string())
            .output()
            .unwrap();
        assert!(!output.status.success(), "step {step} was not reached");
        let World {
            engine, session, ..
        } = &scene.world;
        let child = SessionKey::new(None, "child");
        let newest = || Some(engine.newest(&child).unwrap()?.files);
        if step == 0 {
            assert!(engine.unfinished().unwrap().is_none());
            assert_eq!((scene.world.files(), newest()), (scene.files, None));
            continue;
        }
        assert!(engine.unfinished().unwrap().is_some(), "step {step}");
        let before = engine.unfinished().unwrap().unwrap().undo;
        let goal = if step % 2 == 0 {
            Goal::Undo
        } else {
            Goal::Target
        };
        assert_eq!(engine.recover(session, goal).unwrap(), []);
        assert_eq!(
            &scene.world.files(),
            expected(&scene, goal),
            "step {step}, {goal:?}"
        );
        // The user decided in another session than the one that died.
        let is_restored = goal == Goal::Target;
        assert_eq!(
            newest(),
            is_restored.then_some(before),
            "step {step}, {goal:?}"
        );
    }
}

/// The user worked on after the crash. Only the untouched files go on.
#[test]
fn a_recovery_keeps_what_changed_since() {
    for goal in [Goal::Target, Goal::Undo] {
        let mut scene = scene();
        stop_after(&mut scene.world, steps_of_a_restore() / 2);
        try_restore(&scene).unwrap_err();
        scene.world.engine.hook = None;
        scene.world.write("changed", "by the user");
        scene.world.write("unrelated", "by the user");
        let World {
            engine, session, ..
        } = &scene.world;
        let kept = engine.recover(session, goal).unwrap();
        assert_eq!(kept, [RelPath::parse(b"changed").unwrap()]);
        assert_eq!(scene.world.read("changed"), "by the user");
        assert_eq!(scene.world.read("unrelated"), "by the user");
        assert!(engine.unfinished().unwrap().is_none());
    }
}

/// A lock that ends soon is not a running restore. One that lasts is.
#[test]
fn an_unfinished_restore_is_found_behind_a_short_lock() {
    use std::time::Duration;
    let mut scene = scene();
    stop_after(&mut scene.world, 3);
    try_restore(&scene).unwrap_err();
    let engine = &scene.world.engine;
    std::thread::scope(|scope| {
        let lock = engine.journal.own().unwrap();
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            drop(lock);
        });
        assert!(engine.unfinished().unwrap().is_some());
    });
    let _lock = engine.journal.own().unwrap();
    assert!(engine.unfinished().unwrap().is_none());
}
