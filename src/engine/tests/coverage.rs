//! What snapshots cover.

use std::fs;

use super::super::node::Reason;
use super::super::rules::Coverage;
use super::*;

/// The paths of the last snapshot with the reason of the uncovered ones.
fn covered(world: &World) -> BTreeMap<String, Option<Reason>> {
    use super::super::node::Item;
    let root = world.snapshot();
    let mut paths = BTreeMap::new();
    let mut dirs = vec![(RelPath::default(), root)];
    while let Some((dir, id)) = dirs.pop() {
        for (name, item) in world.engine.store.read_node(&id).unwrap().entries() {
            let path = dir.join(name);
            match item {
                Item::Dir { id, .. } => dirs.push((path, *id)),
                Item::Uncovered(reason) => {
                    paths.insert(path.to_string(), Some(*reason));
                }
                _ => {
                    paths.insert(path.to_string(), None);
                }
            }
        }
    }
    paths
}

fn assert_covered(world: &World, yes: &[&str], no: &[(&str, Reason)]) {
    let paths = covered(world);
    let mut expected: BTreeMap<String, Option<Reason>> = BTreeMap::new();
    expected.extend(yes.iter().map(|path| ((*path).to_owned(), None)));
    expected.extend(
        no.iter()
            .map(|(path, why)| ((*path).to_owned(), Some(*why))),
    );
    assert_eq!(paths, expected);
}

#[test]
fn ignore_files_apply_without_a_repository() {
    let world = World::new();
    world.write(".gitignore", "*.log\n/only-top\n!keep.log\n");
    world.write(".ignore", "secret\n");
    world.write("sub/.gitignore", "!again.log\nlocal\n");
    for path in ["a.log", "keep.log", "only-top", "secret", "sub/again.log"] {
        world.write(path, "x");
    }
    for path in ["sub/b.log", "sub/local", "sub/only-top", "local"] {
        world.write(path, "x");
    }
    let yes = [
        ".gitignore",
        ".ignore",
        "keep.log",
        "local",
        "sub/.gitignore",
        "sub/again.log",
        "sub/only-top",
    ];
    let no = ["a.log", "only-top", "secret", "sub/b.log", "sub/local"];
    assert_covered(&world, &yes, &no.map(|path| (path, Reason::Excluded)));
}

#[test]
fn rules_of_the_repository_and_of_the_user_apply() {
    let temp = TempDir::new().unwrap();
    let top = temp.path();
    fs::create_dir_all(top.join(".git/info")).unwrap();
    fs::write(top.join(".git/info/exclude"), "from-exclude\n").unwrap();
    fs::write(top.join(".gitignore"), "from-parent\n/work/anchored\n").unwrap();
    fs::write(top.join("global"), "from-global\n").unwrap();
    fs::create_dir(top.join("work")).unwrap();
    let coverage = Coverage {
        global_excludes: Some(top.join("global")),
        ..coverage()
    };
    let world = World::on(temp, &coverage);
    let ignored = ["from-exclude", "from-parent", "anchored", "from-global"];
    for path in ignored {
        world.write(path, "x");
        world.write(&format!("sub/{path}"), "x");
    }
    let mut no: Vec<(&str, Reason)> = ignored.map(|path| (path, Reason::Excluded)).to_vec();
    no.extend(
        ["sub/from-exclude", "sub/from-parent", "sub/from-global"]
            .map(|path| (path, Reason::Excluded)),
    );
    assert_covered(&world, &["sub/anchored"], &no);
}

#[test]
fn built_in_rules_lose_against_ignore_files() {
    let world = World::new();
    world.write("node_modules/a", "x");
    world.write("sub/node_modules/a", "x");
    world.write("sub/.gitignore", "!node_modules/\n");
    world.write("__pycache__/a.pyc", "x");
    world.write("build/keep.js", "x");
    world.write(".DS_Store", "x");
    assert_covered(
        &world,
        &["build/keep.js", "sub/.gitignore", "sub/node_modules/a"],
        &[".DS_Store", "__pycache__", "node_modules"].map(|path| (path, Reason::Excluded)),
    );
}

#[test]
fn nested_repositories_tagged_caches_and_the_store_are_never_covered() {
    let temp = TempDir::new().unwrap();
    let work = temp.path().join("work");
    fs::create_dir(&work).unwrap();
    let work = work.canonicalize().unwrap();
    let coverage = Coverage {
        include: ["repo/", "cache/", "worktree/", ".git/", "store/"]
            .map(str::to_owned)
            .to_vec(),
        ..coverage()
    };
    let engine = Engine::open(&work.join("store"), &work, &coverage).unwrap();
    let session = SessionKey::new(None, "s");
    let world = World {
        temp,
        engine,
        session,
    };
    world.write(".git/HEAD", "x");
    world.write("repo/.git/HEAD", "x");
    world.write("repo/file", "x");
    world.write("worktree/.git", "gitdir: x");
    world.write("worktree/file", "x");
    world.write(
        "cache/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55\n",
    );
    world.write("cache/file", "x");
    world.write("not-a-cache/CACHEDIR.TAG", "hello");
    assert_covered(
        &world,
        &["not-a-cache/CACHEDIR.TAG"],
        &[
            (".git", Reason::Excluded),
            ("cache", Reason::Excluded),
            ("repo", Reason::NestedRepository),
            ("store", Reason::Excluded),
            ("worktree", Reason::NestedRepository),
        ],
    );
}

#[test]
fn include_overrides_and_exclude_adds() {
    let world = World::with(&Coverage {
        exclude: ["*.csv", "/data/"].map(str::to_owned).to_vec(),
        include: [".env", "dist/keep.txt", "node_modules/mine/", "data/*.csv"]
            .map(str::to_owned)
            .to_vec(),
        ..coverage()
    });
    world.write(".gitignore", ".env\ndist/\n");
    for path in [
        ".env",
        "sub/.env",
        "dist/keep.txt",
        "dist/other.txt",
        "dist/deep/x",
    ] {
        world.write(path, "x");
    }
    for path in [
        "node_modules/mine/lib/a.js",
        "node_modules/mine/x.log",
        "node_modules/b/.env",
    ] {
        world.write(path, "x");
    }
    for path in ["data/a.csv", "data/b.txt", "top.csv", "top.txt"] {
        world.write(path, "x");
    }
    assert_covered(
        &world,
        &[
            ".env",
            ".gitignore",
            "data/a.csv",
            "dist/keep.txt",
            "node_modules/mine/lib/a.js",
            "node_modules/mine/x.log",
            "sub/.env",
            "top.txt",
        ],
        &[
            "data/b.txt",
            "dist/deep",
            "dist/other.txt",
            "node_modules/b",
            "top.csv",
        ]
        .map(|path| (path, Reason::Excluded)),
    );
}

#[test]
fn an_excluded_directory_without_included_files_is_one_path() {
    let world = World::with(&Coverage {
        include: vec!["dist/keep.txt".to_owned()],
        ..coverage()
    });
    world.write(".gitignore", "dist/\n");
    world.write("dist/a/b", "x");
    assert_covered(&world, &[".gitignore"], &[("dist", Reason::Excluded)]);
}
