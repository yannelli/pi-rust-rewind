//! Random edits, snapshots, and restores, compared with full copies of the tree.

use std::fs;

use super::*;

/// xorshift, so that every run does the same.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

const NAMES: [&str; 7] = ["a", "b", "c", "d d", "é", "x.txt", "y.log"];

fn random_path(random: &mut Random) -> String {
    let names: Vec<&str> = (0..=random.below(3))
        .map(|_| *random.pick(&NAMES))
        .collect();
    names.join("/")
}

/// One random edit. It never touches files with ignored names, so they must never change.
fn edit(world: &World, random: &mut Random) {
    let path = random_path(random);
    if path.contains(".log") {
        return;
    }
    let file = world.path(&path);
    let blocked = |path: &Path| {
        path.ancestors()
            .skip(1)
            .take_while(|dir| *dir != world.engine.workspace())
            .any(|dir| dir.symlink_metadata().is_ok_and(|meta| !meta.is_dir()))
    };
    let exists = file.symlink_metadata().is_ok();
    match random.below(8) {
        0 | 1 if exists => remove_covered(&file),
        2 => {
            if !blocked(&file) {
                fs::create_dir_all(&file).ok();
            }
        }
        #[cfg(unix)]
        3 if !exists && !blocked(&file) => {
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            let target = random_path(random);
            std::os::unix::fs::symlink(target, &file).unwrap();
        }
        #[cfg(unix)]
        4 if exists && file.symlink_metadata().unwrap().is_file() => {
            set_mode(&file, *random.pick(&[0o644, 0o755, 0o600]));
        }
        _ if blocked(&file) || file.is_dir() || file.is_symlink() => {}
        _ => world.write(&path, format!("{}", random.below(40))),
    }
}

/// Removes a path, but keeps ignored files and the directories that hold them.
fn remove_covered(path: &Path) {
    let meta = path.symlink_metadata().unwrap();
    if !meta.is_dir() {
        fs::remove_file(path).unwrap();
        return;
    }
    for entry in fs::read_dir(path).unwrap() {
        let entry = entry.unwrap();
        if !entry.file_name().to_string_lossy().ends_with(".log") {
            remove_covered(&entry.path());
        }
    }
    let _ = fs::remove_dir(path);
}

fn is_ignored(path: &RelPath) -> bool {
    path.names().any(|name| name.ends_with(b".log"))
}

/// The files without the ignored ones, and without directories that hold only ignored files.
fn split(files: Files) -> (Files, Files) {
    files.into_iter().partition(|(path, _)| !is_ignored(path))
}

fn run(seed: u64, steps: usize) {
    let mut random = Random(seed);
    let mut world = World::new();
    world.write(".gitignore", "*.log\n");
    for dir in ["", "a/", "a/b/", "c/"] {
        world.write(&format!("{dir}y.log"), format!("ignored in {dir}"));
    }
    let mut history: Vec<(ObjectId, Files)> = Vec::new();
    for step in 0..steps {
        for _ in 0..random.below(12) {
            edit(&world, &mut random);
        }
        let context = format!("seed {seed}, step {step}");
        if history.is_empty() || random.below(3) > 0 {
            let snapshot = world.snapshot();
            history.push((snapshot, world.files()));
            continue;
        }
        let before = world.files();
        let (snapshot, files) = random.pick(&history).clone();
        let report = world.restore(snapshot);
        let (now, ignored_now) = split(world.files());
        let (expected, _) = split(files);
        let (_, ignored_before) = split(before.clone());
        assert_eq!(ignored_now, ignored_before, "{context}");
        let missing_or_wrong = expected.iter().find(|(path, thing)| {
            now.get(*path) != Some(*thing) && !report.left.iter().any(|(left, _)| left == *path)
        });
        assert_eq!(missing_or_wrong, None, "{context}");
        for (path, thing) in &now {
            let holds_ignored = ignored_now
                .keys()
                .any(|p| p.with_parents().any(|p| p == *path));
            let is_expected =
                expected.contains_key(path) || (*thing == Thing::Dir && holds_ignored);
            assert!(is_expected, "{context}: {path} should not exist");
        }
        assert_eq!(
            world
                .engine
                .compare(&snapshot, &world.snapshot())
                .unwrap()
                .len(),
            0
        );

        if report.counts.total() > 0 && random.below(2) == 0 {
            world.restore(world.undo());
            assert_eq!(world.files(), before, "{context}: undo");
        }
        if random.below(4) == 0 {
            world.engine.save_scan().unwrap();
            world = world.reopen(&coverage());
        }
    }
}

/// `PI_REWIND_TEST_SEEDS=500` runs more of them.
#[test]
fn restores_match_full_copies() {
    let seeds = std::env::var("PI_REWIND_TEST_SEEDS").ok();
    let seeds: u64 = seeds.and_then(|seeds| seeds.parse().ok()).unwrap_or(8);
    for seed in 1..=seeds {
        run(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15), 40);
    }
}
