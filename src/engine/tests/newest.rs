//! The newest files: the workspace right before the first restore since the last run that
//! changed files.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::super::apply::Goal;
use super::super::plan::Target;
use super::*;

/// A world with three snapshots: `one`, `two`, and the files now, which the user edited.
fn world() -> (World, [ObjectId; 3]) {
    let world = World::new();
    world.write("a", "one");
    world.write("gone", "one");
    let one = world.snapshot();
    world.write("a", "two");
    world.write("dir/b", "two");
    let two = world.snapshot();
    world.write("a", "by hand");
    world.remove("gone");
    let now = world.snapshot();
    (world, [one, two, now])
}

/// Plays a run whose tool does `work`. `is_killed`: nobody notes its end.
fn run(world: &World, is_killed: bool, work: impl FnOnce(&World)) {
    let World {
        engine, session, ..
    } = world;
    let before = world.snapshot();
    engine.run_begins(session, Some(before)).unwrap();
    work(world);
    if is_killed {
        return;
    }
    let after = world.snapshot();
    if !engine.compare(&before, &after).unwrap().is_empty() {
        engine.run_changed_files(session).unwrap();
    }
    engine.run_ends(session, &after).unwrap();
}

#[test]
fn the_first_restore_sets_them_and_later_ones_keep_them() {
    let (world, [one, two, now]) = world();
    assert_eq!(world.newest(), None);
    world.restore(two);
    assert_eq!(world.newest(), Some(now));
    world.write("a", "a later edit");
    world.restore(one);
    world.restore(world.undo());
    world.restore(one);
    let world = world.reopen(&coverage());
    assert_eq!(world.newest(), Some(now));
    world.restore(now);
    assert_eq!(
        (world.read("a").as_str(), world.exists("gone")),
        ("by hand", false)
    );
    assert_eq!(world.newest(), Some(now));
}

#[test]
fn a_run_ends_them_only_when_it_changes_files() {
    for is_killed in [false, true] {
        let (world, [one, two, now]) = world();
        world.restore(two);
        run(&world, is_killed, |_| {});
        assert_eq!(world.newest(), Some(now), "killed: {is_killed}");
        run(&world, is_killed, |world| world.write("c", "by the run"));
        assert_eq!(world.newest(), None, "killed: {is_killed}");
        world.write("d", "by hand");
        let now = world.snapshot();
        world.restore(one);
        world.restore(two);
        assert_eq!(world.newest(), Some(now), "killed: {is_killed}");
    }
}

/// The run changes a file back before its end. It still has checkpoints, which are newer.
#[test]
fn a_run_with_a_checkpoint_ends_them() {
    let (world, [_, two, _]) = world();
    world.restore(two);
    let World {
        engine, session, ..
    } = &world;
    let before = world.snapshot();
    engine.run_begins(session, Some(before)).unwrap();
    engine.run_changed_files(session).unwrap();
    engine.run_ends(session, &before).unwrap();
    assert_eq!(world.newest(), None);
}

/// A run that was too slow for a snapshot, or ran with checkpoints off.
#[test]
fn a_run_without_a_snapshot_counts_by_what_it_left() {
    let (world, [one, two, now]) = world();
    world.restore(two);
    let begin = || world.engine.run_begins(&world.session, None).unwrap();
    begin();
    begin();
    assert_eq!(world.newest(), Some(now));
    world.write("a", "by the run");
    assert_eq!(world.newest(), None);
    let after_the_run = world.snapshot();
    world.restore(one);
    assert_eq!(world.newest(), Some(after_the_run));
}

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

fn steps_of_a_restore() -> usize {
    let (mut world, [one, ..]) = world();
    let count = stop_at(&mut world, usize::MAX, false);
    assert!(try_restore(&world, one));
    count.load(Ordering::SeqCst)
}

/// From here on, the rule must hold for the next restore: it keeps newest files that exist, and
/// sets them to the files right before it otherwise.
fn assert_next_restore(world: &World, target: ObjectId, context: &str) {
    let known = world.newest();
    world.write("next", "by hand");
    let now = world.snapshot();
    world.restore(target);
    assert_eq!(world.newest(), Some(known.unwrap_or(now)), "{context}");
}

#[test]
fn a_restore_that_fails_does_not_set_them() {
    for step in 0..steps_of_a_restore() {
        for has_newest in [false, true] {
            let (mut world, [one, two, now]) = world();
            if has_newest {
                world.restore(two);
            }
            let known = world.newest();
            assert_eq!(known, has_newest.then_some(now));
            stop_at(&mut world, step, false);
            let is_done = try_restore(&world, one);
            world.engine.hook = None;
            let context = format!("step {step}, had newest files: {has_newest}");
            // The second scene needs fewer steps.
            if !is_done && world.engine.unfinished().unwrap().is_none() {
                assert_eq!(world.newest(), known, "{context}");
                assert_next_restore(&world, one, &context);
            }
        }
    }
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

/// A crash at every step, then each answer of the user, in the same and in another session.
#[test]
fn a_crash_at_any_step_keeps_the_rule() {
    let steps = steps_of_a_restore();
    // Without an atomic exchange there are fewer.
    assert!(steps > 8, "{steps}");
    for step in 0..steps {
        for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
            for (has_newest, is_elsewhere) in
                [(false, false), (true, false), (false, true), (true, true)]
            {
                let context = format!("step {step}, {choice:?}, {has_newest}, {is_elsewhere}");
                let (mut world, [one, two, now]) = world();
                if has_newest {
                    world.restore(two);
                }
                let before = world.snapshot();
                stop_at(&mut world, step, true);
                try_restore(&world, one);
                let world = world.reopen(&coverage());
                let changes = world.engine.compare(&before, &world.snapshot());
                let has_changed = !changes.unwrap().is_empty();
                let other = SessionKey::new(Some("/sessions/two.jsonl"), "two");
                let session = if is_elsewhere { &other } else { &world.session };
                if world.engine.unfinished().unwrap().is_none() {
                    if step > 0 {
                        // The second scene needs fewer steps, so the restore was done.
                        continue;
                    }
                    assert!(!has_changed, "{context}");
                } else {
                    assert!(settle(&world, session, choice), "{context}");
                }

                let temps = world.files().into_keys();
                let mut temps = temps.filter(|path| path.to_string().contains(".pi-rewind-"));
                assert_eq!(temps.next(), None, "{context}: a temporary file stays");
                let is_restored = step > 0
                    && match choice {
                        Choice::Finish => true,
                        Choice::Undo => false,
                        Choice::Keep => has_changed,
                    };
                let expected = has_newest.then_some(now).or(is_restored.then_some(before));
                assert_eq!(world.newest(), expected, "{context}");
                if is_elsewhere && step > 0 {
                    let newest = world.engine.newest(&other).unwrap();
                    let newest = newest.map(|newest| newest.files);
                    assert_eq!(newest, is_restored.then_some(before), "{context}");
                }
                let target = if choice == Choice::Undo { one } else { two };
                assert_next_restore(&world, target, &context);
            }
        }
    }
}

/// The user ignores the notice after a crash and works on. A run that changes files ends the
/// newest files, and finishing the restore is then the first restore after it.
#[test]
fn work_between_a_crash_and_its_recovery_counts() {
    let steps = steps_of_a_restore();
    for choice in [Choice::Finish, Choice::Undo, Choice::Keep] {
        for is_run in [true, false] {
            let (mut world, [one, _, now]) = world();
            stop_at(&mut world, steps - 3, true);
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
    let steps = steps_of_a_restore();
    for step in 0..steps + 4 {
        let (mut world, [one, ..]) = world();
        stop_at(&mut world, steps - 3, true);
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

/// A restore fails at one step, and pi dies at any step of the way back.
#[test]
fn a_crash_while_a_restore_rolls_back_keeps_the_rule() {
    let steps = steps_of_a_restore();
    for failed in [1, 2, steps / 2, steps - 2] {
        for crash in failed + 1.. {
            let (mut world, [one, ..]) = world();
            let before = world.files();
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
            let context = format!("failed at {failed}, crash at {crash}");
            assert_eq!((world.files(), world.newest()), (before, None), "{context}");
            assert_next_restore(&world, one, &context);
            if is_reached.load(Ordering::SeqCst) == 0 {
                break;
            }
        }
    }
}
