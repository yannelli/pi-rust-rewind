//! The newest files after restores that fail or that a crash cuts off.

use std::fs;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::engine::apply::Goal;
use crate::engine::pool;

/// Lets `steps` steps pass and stops at the next one. After a crash, no later step happens.
fn stop_at(world: &mut World, step: usize, is_crash: bool) -> Arc<AtomicUsize> {
    let count = Arc::new(AtomicUsize::new(0));
    let counter = count.clone();
    world.engine.hook = Some(Box::new(move || {
        let now = counter.fetch_add(1, Ordering::SeqCst);
        match now == step || (is_crash && now > step) {
            true => Err(io::Error::other("stopped")),
            false => Ok(()),
        }
    }));
    count
}

fn try_restore(world: &World, target: ObjectId) -> bool {
    let target = Target::from(target);
    let result = world.engine.restore(&world.session, &target, None);
    result.is_ok()
}

/// Every restore waits for the disk several times, so the cases of a test share the time.
fn in_parallel<T: Copy + Sync>(cases: impl IntoIterator<Item = T>, check: impl Fn(T) + Sync) {
    let cases: Vec<T> = cases.into_iter().collect();
    pool::map(&cases, |case| check(*case));
}

/// How many steps a restore to the oldest snapshot has.
fn steps_of_a_restore(start: Scene) -> usize {
    let (mut world, [one, ..], _) = scene(start);
    let count = stop_at(&mut world, usize::MAX, false);
    assert!(try_restore(&world, one));
    count.load(Ordering::SeqCst)
}

/// Every step of a restore in every scene.
fn all_steps() -> Vec<(Scene, usize)> {
    let steps = |start| (0..steps_of_a_restore(start)).map(move |step| (start, step));
    SCENES.into_iter().flat_map(steps).collect()
}

#[test]
fn a_restore_that_fails_does_not_set_them() {
    in_parallel(all_steps(), |(start, step)| {
        let (mut world, [one, two, _], fixed) = scene(start);
        let known = world.newest();
        stop_at(&mut world, step, false);
        let is_done = try_restore(&world, one);
        world.engine.hook = None;
        let context = format!("step {step}, {start:?}");
        assert!(!is_done || world.engine.unfinished().unwrap().is_some());
        if world.engine.unfinished().unwrap().is_none() {
            assert_eq!(world.newest(), known, "{context}");
            assert_next_restores(&world, [one, two], fixed, &context);
        }
    });
}

fn journal_file(world: &World) -> Option<PathBuf> {
    let files = fs::read_dir(world.engine.store.root().join("restores")).unwrap();
    let mut files = files.map(|file| file.unwrap().path());
    files.find(|file| {
        file.extension()
            .is_some_and(|extension| extension == "json")
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Choice {
    Finish,
    Undo,
    Keep,
}

fn settle(world: &World, session: &SessionKey, choice: Choice) -> bool {
    let engine = &world.engine;
    match choice {
        Choice::Finish => engine.recover(session, Goal::Target).is_ok(),
        Choice::Undo => engine.recover(session, Goal::Undo).is_ok(),
        Choice::Keep => engine.abandon(session).is_ok(),
    }
}

/// A crash at every step of a restore that leads away, then each answer of the user, in the same
/// and in another session. In the scene [`Scene::Back`] the restore replaces the newest files.
#[test]
fn a_crash_at_any_step_keeps_the_rule() {
    // Without an atomic exchange there are fewer.
    assert!(steps_of_a_restore(Scene::Fresh) > 8);
    in_parallel(all_steps(), |(start, step)| {
        for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
            for is_elsewhere in [false, true] {
                let context =
                    format!("step {step}, {choice:?}, {start:?}, elsewhere: {is_elsewhere}");
                let (mut world, [one, two, _], fixed) = scene(start);
                let before = world.snapshot();
                stop_at(&mut world, step, true);
                let is_done = try_restore(&world, one);
                let world = world.reopen(&coverage());
                let changes = world.engine.compare(&before, &world.snapshot());
                let has_changed = !changes.unwrap().is_empty();
                let other = SessionKey::new(Some("/sessions/two.jsonl"), "two");
                let session = if is_elsewhere { &other } else { &world.session };
                let is_unfinished = world.engine.unfinished().unwrap().is_some();
                if is_unfinished {
                    assert!(settle(&world, session, choice), "{context}");
                } else {
                    assert_eq!(is_done, has_changed, "{context}");
                }

                let temps = world.files().into_keys();
                let mut temps = temps.filter(|path| path.to_string().contains(".pi-rewind-"));
                assert_eq!(temps.next(), None, "{context}: a temporary file stays");
                let is_restored = match choice {
                    _ if !is_unfinished => is_done,
                    Choice::Finish => true,
                    Choice::Undo => false,
                    Choice::Keep => has_changed,
                };
                let fixed = fixed.or(is_restored.then_some(before));
                let expected = fixed.or((start == Scene::Back).then(|| world.snapshot()));
                assert_eq!(world.newest(), expected, "{context}");
                if is_elsewhere && is_unfinished {
                    let newest = world.engine.newest(&other).unwrap();
                    let newest = newest.map(|newest| newest.files);
                    assert_eq!(newest, is_restored.then_some(before), "{context}");
                }
                let targets = if is_restored { [two, one] } else { [one, two] };
                assert_next_restores(&world, targets, fixed, &context);
            }
        }
    });
}

/// A crash at every step of the way back. The newest files stay until the workspace has all of
/// them again. From then on, an edit by hand belongs to them.
#[test]
fn a_crash_on_the_way_back_does_not_lose_them() {
    let back = |step: usize| {
        let (mut world, targets, _) = scene(Scene::Away);
        let count = stop_at(&mut world, step, true);
        try_restore(&world, targets[2]);
        (
            world.reopen(&coverage()),
            targets,
            count.load(Ordering::SeqCst),
        )
    };
    let (.., steps) = back(usize::MAX);
    let mut kept_halfway = 0;
    for step in 0..steps {
        for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
            let context = format!("step {step}, {choice:?}");
            let (world, [one, two, now], _) = back(step);
            if world.engine.unfinished().unwrap().is_some() {
                assert!(settle(&world, &world.session, choice), "{context}");
            }
            let changes = world.engine.compare(&now, &world.snapshot());
            let is_back = changes.unwrap().is_empty();
            kept_halfway += usize::from(choice == Choice::Keep && !is_back);
            assert!(!is_back || choice != Choice::Undo, "{context}");
            assert_eq!(world.newest(), Some(now), "{context}");
            let targets = if is_back { [two, one] } else { [one, two] };
            assert_next_restores(&world, targets, (!is_back).then_some(now), &context);
        }
    }
    assert!(kept_halfway > 2, "{kept_halfway}");
}

/// After a crash before the first change, the user edits the same file and lets the restore go
/// on. It begins only then, so the newest files have that edit.
#[test]
fn an_edit_between_a_crash_and_its_recovery_is_one_of_them() {
    for start in [Scene::Fresh, Scene::Back] {
        for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
            for step in 1..5 {
                let context = format!("step {step}, {choice:?}, {start:?}");
                let (mut world, [one, two, _], _) = scene(start);
                stop_at(&mut world, step, true);
                try_restore(&world, one);
                let world = world.reopen(&coverage());
                world.write("a", "after the crash");
                let edited = world.snapshot();
                assert!(settle(&world, &world.session, choice), "{context}");
                assert_eq!(world.read("a"), "after the crash", "{context}");
                if choice != Choice::Finish {
                    world.restore(one);
                }
                world.restore(two);
                // The temporary files of the crash change the id of a snapshot.
                let changes = world.engine.compare(&edited, &world.newest().unwrap());
                assert!(changes.unwrap().is_empty(), "{context}");
            }
        }
    }
}

/// Nobody can tell what the restore changed, so the newest files stay as they were.
#[test]
fn an_unreadable_journal_does_not_replace_them() {
    let (mut world, [one, two, _], _) = scene(Scene::Back);
    let known = world
        .engine
        .sessions
        .read(&world.session)
        .unwrap()
        .unwrap()
        .newest
        .unwrap();
    // It dies between the journal and the list.
    stop_at(&mut world, 1, true);
    try_restore(&world, one);
    world.engine.hook = None;
    fs::write(journal_file(&world).unwrap(), "{").unwrap();
    assert!(settle(&world, &world.session, Choice::Keep));
    world.restore(two);
    assert_eq!(world.newest(), Some(known.files));
}

/// The user ignores the notice after a crash and works on. A run that changes files ends the
/// newest files, and finishing the restore is then the first restore after it.
#[test]
fn work_between_a_crash_and_its_recovery_counts() {
    let steps = steps_of_a_restore(Scene::Fresh);
    for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
        for is_run in [true, false] {
            let (mut world, [one, _, now]) = world();
            stop_at(&mut world, steps - 4, true);
            try_restore(&world, one);
            let world = world.reopen(&coverage());
            assert_eq!(world.newest(), Some(now));
            let work = |world: &World| world.write("later", "work");
            match is_run {
                true => run(&world, false, work),
                false => work(&world),
            }
            let then = world.snapshot();
            assert!(settle(&world, &world.session, choice));
            let expected = match (choice, is_run) {
                (Choice::Finish, true) => Some(then),
                (Choice::Undo, _) | (Choice::Keep, true) => None,
                (Choice::Finish | Choice::Keep, false) => Some(now),
            };
            assert_eq!(world.newest(), expected, "{choice:?}, run: {is_run}");
            assert_eq!(world.read("later"), "work");
        }
    }
}

/// Two crashes: in the restore, and in finishing it after a run.
#[test]
fn a_crash_while_a_restore_is_finished_keeps_them() {
    let steps = steps_of_a_restore(Scene::Fresh);
    for step in 0..steps + 8 {
        let (mut world, [one, ..]) = world();
        stop_at(&mut world, steps - 4, true);
        try_restore(&world, one);
        let mut world = world.reopen(&coverage());
        run(&world, false, |world| world.write("later", "work"));
        let then = world.snapshot();
        stop_at(&mut world, step, true);
        settle(&world, &world.session, Choice::Finish);
        let world = world.reopen(&coverage());
        if world.engine.unfinished().unwrap().is_some() {
            assert!(settle(&world, &world.session, Choice::Finish));
        }
        assert_eq!(world.newest(), Some(then), "step {step}");
    }
}

/// A restore fails at one step, and pi dies at any step of its rollback.
#[test]
fn a_crash_while_a_restore_rolls_back_keeps_the_rule() {
    let steps = steps_of_a_restore(Scene::Fresh);
    let cases = SCENES
        .into_iter()
        .flat_map(|start| [1, 2, steps / 2, steps - 4].map(|failed| (start, failed)));
    in_parallel(cases, |(start, failed)| {
        for crash in failed + 1.. {
            let (mut world, [one, two, _], fixed) = scene(start);
            let (before, known) = (world.files(), world.newest());
            let count = AtomicUsize::new(0);
            let is_reached = Arc::new(AtomicUsize::new(0));
            let reached = is_reached.clone();
            world.engine.hook = Some(Box::new(move || {
                let now = count.fetch_add(1, Ordering::SeqCst);
                if now >= crash {
                    reached.store(1, Ordering::SeqCst);
                }
                match now == failed || now >= crash {
                    true => Err(io::Error::other("stopped")),
                    false => Ok(()),
                }
            }));
            try_restore(&world, one);
            let world = world.reopen(&coverage());
            if world.engine.unfinished().unwrap().is_some() {
                assert!(settle(&world, &world.session, Choice::Undo));
            }
            let context = format!("{start:?}, failed at {failed}, crash at {crash}");
            assert_eq!(
                (world.files(), world.newest()),
                (before, known),
                "{context}"
            );
            assert_next_restores(&world, [one, two], fixed, &context);
            if is_reached.load(Ordering::SeqCst) == 0 {
                break;
            }
        }
    });
}

/// The user edited a file that the way back had not reached. It stays, so the workspace does not
/// have all of the newest files, and they stay too.
#[test]
fn a_way_back_that_keeps_an_edit_does_not_replace_them() {
    let (mut world, [one, two, now], _) = scene(Scene::Away);
    stop_at(&mut world, 1, true);
    try_restore(&world, now);
    let world = world.reopen(&coverage());
    world.write("a", "after the crash");
    let session = &world.session;
    let kept = world.engine.recover(session, Goal::Target).unwrap();
    assert_eq!(kept.len(), 1);
    assert_next_restores(&world, [one, two], Some(now), "kept an edit");
}

/// A journal can be gone, for example after a restore of the store from a backup. The way back
/// may be half done, so the newest files stay.
#[test]
fn a_way_back_without_its_journal_does_not_replace_them() {
    let steps = {
        let (mut world, [.., now], _) = scene(Scene::Away);
        let count = stop_at(&mut world, usize::MAX, false);
        assert!(try_restore(&world, now));
        count.load(Ordering::SeqCst)
    };
    in_parallel(0..steps - 3, |step| {
        let (mut world, [one, two, now], _) = scene(Scene::Away);
        stop_at(&mut world, step, true);
        try_restore(&world, now);
        world.engine.hook = None;
        if let Some(journal) = journal_file(&world) {
            fs::remove_file(journal).unwrap();
        }
        assert_next_restores(&world, [one, two], Some(now), &format!("step {step}"));
    });
}

/// pi dies in a restore and again in a run after it, whose end nobody noted. The recovery changes
/// files, so it decides about the run first.
#[test]
fn a_killed_run_before_a_recovery_counts_by_what_it_changed() {
    let steps = steps_of_a_restore(Scene::Away);
    for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
        for is_changing in [false, true] {
            let (mut world, [one, ..], fixed) = scene(Scene::Away);
            stop_at(&mut world, steps - 4, true);
            try_restore(&world, one);
            let world = world.reopen(&coverage());
            run(&world, true, |world| {
                if is_changing {
                    world.write("later", "by the run");
                }
            });
            let then = world.snapshot();
            assert!(settle(&world, &world.session, choice));
            let expected = match (choice, is_changing) {
                (_, false) => fixed,
                (Choice::Finish, true) => Some(then),
                (Choice::Undo | Choice::Keep, true) => None,
            };
            assert_eq!(
                world.newest(),
                expected,
                "{choice:?}, changes: {is_changing}"
            );
        }
    }
}
