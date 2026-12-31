//! The newest files: the workspace right before the restore that led away from the newest state.

mod crashes;

use super::super::plan::Target;
use super::super::rules::Coverage;
use super::*;

/// A world with three snapshots: `one`, `two`, and the files now, which the user edited.
pub fn world() -> (World, [ObjectId; 3]) {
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
pub fn run(world: &World, is_killed: bool, work: impl FnOnce(&World)) {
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

/// What came before the restore that a test looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// No restore.
    Fresh,
    /// A restore led away from the newest files.
    Away,
    /// Another one led back, and the user edited files since.
    Back,
}

pub const SCENES: [Scene; 3] = [Scene::Fresh, Scene::Away, Scene::Back];

/// The world of a scene, and its newest files as far as they are fixed: in a workspace that is
/// the newest state, the files right before the next restore become the newest files.
pub fn scene(scene: Scene) -> (World, [ObjectId; 3], Option<ObjectId>) {
    let (world, [one, two, now]) = world();
    match scene {
        Scene::Fresh => return (world, [one, two, now], None),
        Scene::Away => world.restore(two),
        Scene::Back => {
            world.restore(two);
            world.restore(now)
        }
    };
    if scene == Scene::Away {
        return (world, [one, two, now], Some(now));
    }
    world.write("a", "edited after the way back");
    world.write("dir/new", "edited after the way back");
    (world, [one, two, now], None)
}

/// From here on, the rule must hold for the next restores: `fixed` newest files stay, and
/// otherwise they become the files right before the first one, with an edit by hand.
pub fn assert_next_restores(
    world: &World,
    targets: [ObjectId; 2],
    fixed: Option<ObjectId>,
    context: &str,
) {
    world.write("next", "by hand");
    let now = world.snapshot();
    let expected = fixed.unwrap_or(now);
    for target in targets {
        world.restore(target);
        assert_eq!(world.newest(), Some(expected), "{context}");
    }
    world.restore(expected);
    world.write("next", "by hand again");
    let now = world.snapshot();
    world.restore(targets[0]);
    world.restore(targets[1]);
    assert_eq!(world.newest(), Some(now), "{context}: after the way back");
}

/// Two sessions work in one directory. When the other one restored last, the workspace is not
/// the newest state of this one any more.
#[test]
fn a_restore_of_another_session_ends_the_way_back() {
    let (world, [one, two, _], _) = scene(Scene::Back);
    world.restore(one);
    let edited = world.newest().unwrap();
    world.restore(edited);
    let fork = SessionKey::new(Some("/sessions/fork.jsonl"), "fork");
    world
        .engine
        .sessions
        .inherit(&fork, &world.session)
        .unwrap();
    world.write("a", "edited in the fork");
    let in_fork = world.snapshot();
    world
        .engine
        .restore(&fork, &Target::from(two), None)
        .unwrap();
    let newest_of = |session: &SessionKey| world.engine.newest(session).unwrap().unwrap().files;
    assert_eq!(
        (newest_of(&fork), newest_of(&world.session)),
        (in_fork, edited)
    );
    world.write("a", "an edit of older files");
    world.restore(one);
    assert_eq!(
        (newest_of(&fork), newest_of(&world.session)),
        (in_fork, edited)
    );
}

/// The rules changed meanwhile, so the way back leaves a path as it is.
#[test]
fn a_way_back_that_leaves_a_path_counts_by_what_is_there() {
    // `.gitignore` comes back too, and with it the file that was ignored in between.
    let world = World::new();
    world.write(".gitignore", "data\n");
    world.write("data", "one");
    let old = world.snapshot();
    world.write(".gitignore", "");
    let now = world.snapshot();
    world.restore(old);
    let report = world.restore(now);
    assert_eq!(report.left.len(), 1);
    world.write("data", "by hand");
    let edited = world.snapshot();
    world.restore(old);
    assert_eq!(world.newest(), Some(edited));

    // This rule stays, so the newest content of the file is only in the store.
    let world = World::new();
    world.write("data", "one");
    world.write("other", "one");
    let old = world.snapshot();
    world.write("data", "two");
    world.write("other", "two");
    let now = world.snapshot();
    world.restore(old);
    let exclude = Coverage {
        exclude: vec!["data".to_owned()],
        ..coverage()
    };
    let world = world.reopen(&exclude);
    let report = world.restore(now);
    assert_eq!((report.left.len(), world.read("data").as_str()), (1, "one"));
    world.write("other", "by hand");
    world.restore(old);
    assert_eq!(world.newest(), Some(now));
}
