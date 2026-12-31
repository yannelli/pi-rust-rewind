use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use pi_ext_e2e::TempDir;

use super::*;
use crate::engine::cleanup::Cleanup;
use crate::engine::plan::Left;
use crate::engine::restore::now_millis;
use crate::engine::rules::Coverage;
use crate::engine::sessions::SessionKey;

struct Old {
    temp: TempDir,
    engine: Engine,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "core.autocrlf=false"])
        .args(args)
        .output()
        .expect("git runs");
    let text = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "git {args:?}: {text}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

impl Old {
    fn new() -> Old {
        let temp = TempDir::new().unwrap();
        for dir in ["work", "agent/sessions/p"] {
            fs::create_dir_all(temp.path().join(dir)).unwrap();
        }
        let work = temp.path().join("work").canonicalize().unwrap();
        let coverage = Coverage {
            max_file_bytes: 1024 * 1024,
            ..Coverage::default()
        };
        let store = temp.path().join("agent/ext/rewind/store");
        let engine = Engine::open(&store, &work, &coverage).unwrap();
        Old { temp, engine }
    }

    fn agent(&self) -> PathBuf {
        self.temp.path().join("agent")
    }

    fn write(&self, path: &str, content: &str) {
        let path = self.temp.path().join("work").join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn read(&self, path: &str) -> Option<String> {
        fs::read_to_string(self.temp.path().join("work").join(path)).ok()
    }

    /// Writes a session file, with a header that names its parent.
    fn session(&self, name: &str, parent: Option<&str>) -> String {
        let path = |name: &str| self.agent().join(format!("sessions/p/{name}.jsonl"));
        let mut header = serde_json::json!({ "type": "session" });
        if let Some(parent) = parent {
            header["parentSession"] = path(parent).to_str().unwrap().into();
        }
        fs::write(path(name), format!("{header}\n{{}}\n")).unwrap();
        path(name).to_str().unwrap().to_owned()
    }

    /// Commits the workspace to the bare repository of the session `key`.
    fn commit(&self, key: &str, exclude: &str) -> String {
        let repository = repositories_dir(&self.agent()).join(key).join(".git");
        let work = self.temp.path().join("work");
        if !repository.exists() {
            fs::create_dir_all(&repository).unwrap();
            git(&repository, &["init", "-q", "--bare", "."]);
        }
        fs::write(repository.join("info/exclude"), exclude).unwrap();
        let (dir, tree) = (repository.to_str().unwrap(), work.to_str().unwrap());
        let run = |args: &[&str]| {
            let all = [&["--git-dir", dir, "--work-tree", tree], args].concat();
            git(&work, &all)
        };
        run(&["add", "-A"]);
        run(&["commit", "-q", "--allow-empty", "-m", "x"]);
        run(&["rev-parse", "HEAD"])
    }

    fn repositories(&self, session_file: &str) -> OldRepositories {
        let timeout = Duration::from_secs(60);
        OldRepositories::new(&self.agent(), Some(session_file), "id", timeout)
    }

    fn restore(&self, target: &Target) -> crate::engine::restore::Report {
        let key = SessionKey::new(None, "s");
        self.engine.restore(&key, target, None).unwrap()
    }
}

#[test]
fn an_old_commit_is_restored_without_deleting_what_it_does_not_record() {
    let old = Old::new();
    old.write("a.txt", "one");
    old.write("dir/sub/b.txt", "b");
    old.write("empty", "");
    old.write(".gitignore", "*.env\n");
    old.write("sub/.gitignore", "only-here\n");
    old.write("my.env", "secret");
    old.write("sub/only-here", "ignored then");
    old.write("cache/x", "excluded by the old release");
    let session = old.session("one", None);
    let commit = old.commit("one", "cache/\n");

    old.write("a.txt", "two");
    old.write("new/file", "new");
    old.write("sub/.gitignore", "");
    old.write(".gitignore", "");
    fs::remove_dir_all(old.temp.path().join("work/dir")).unwrap();
    fs::create_dir(old.temp.path().join("work/empty-dir")).unwrap();

    let target = old
        .repositories(&session)
        .read(&old.engine, &commit)
        .unwrap();
    let preview = old.engine.preview(&target).unwrap();
    assert_eq!(preview.counts.deleted, 1);
    let report = old.restore(&target);
    let left: Vec<(String, Left)> = report
        .left
        .iter()
        .map(|(path, why)| (path.to_string(), *why))
        .collect();
    let expected = ["cache", "my.env", "sub/only-here"];
    assert_eq!(left, expected.map(|p| (p.to_owned(), Left::UncoveredThen)));
    assert_eq!(old.read("a.txt").as_deref(), Some("one"));
    assert_eq!(old.read("dir/sub/b.txt").as_deref(), Some("b"));
    assert_eq!(old.read("my.env").as_deref(), Some("secret"));
    assert_eq!(old.read(".gitignore").as_deref(), Some("*.env\n"));
    assert_eq!(old.read("new/file"), None);
    assert!(old.temp.path().join("work/empty-dir").exists());
}

#[cfg(unix)]
#[test]
fn modes_and_links_of_an_old_commit() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let old = Old::new();
    let work = old.temp.path().join("work");
    let mode = |path: &str| {
        let meta = fs::metadata(work.join(path)).unwrap();
        meta.permissions().mode() & 0o777
    };
    let set = |path: &str, mode: u32| {
        fs::set_permissions(work.join(path), fs::Permissions::from_mode(mode)).unwrap();
    };
    old.write("run.sh", "x");
    set("run.sh", 0o755);
    old.write("private", "one");
    set("private", 0o600);
    symlink("run.sh", work.join("link")).unwrap();
    let session = old.session("one", None);
    let commit = old.commit("one", "");
    let target = old
        .repositories(&session)
        .read(&old.engine, &commit)
        .unwrap();
    assert_eq!(old.engine.preview(&target).unwrap().counts.total(), 0);

    set("run.sh", 0o644);
    old.write("private", "two");
    fs::remove_file(work.join("link")).unwrap();
    old.restore(&target);
    assert_eq!(
        (mode("run.sh") & 0o111 != 0, mode("private")),
        (true, 0o600)
    );
    assert_eq!(
        fs::read_link(work.join("link")).unwrap(),
        Path::new("run.sh")
    );
}

#[test]
fn a_fork_finds_the_commit_of_its_parent() {
    let old = Old::new();
    old.write("a", "one");
    old.session("first", None);
    let commit = old.commit("first", "");
    old.write("a", "two");
    old.session("second", Some("first"));
    let own = old.commit("second", "");
    let third = old.session("third", Some("second"));
    let repositories = old.repositories(&third);
    old.restore(&repositories.read(&old.engine, &commit).unwrap());
    assert_eq!(old.read("a").as_deref(), Some("one"));
    old.restore(&repositories.read(&old.engine, &own).unwrap());
    assert_eq!(old.read("a").as_deref(), Some("two"));
}

#[test]
fn what_is_missing_has_a_reason() {
    let old = Old::new();
    old.write("a", "one");
    let session = old.session("one", None);
    let read = |commit: &str| {
        let target = old.repositories(&session).read(&old.engine, commit);
        target.map(|target| target.snapshot).unwrap_err()
    };
    let unknown = "0123456789012345678901234567890123456789";
    assert_eq!(read(unknown), Unavailable::NoRepository);
    old.commit("one", "");
    assert_eq!(read(unknown), Unavailable::NoCommit);
    assert_eq!(read("--help"), Unavailable::NoCommit);
    let late = OldRepositories {
        timeout: Duration::ZERO,
        ..old.repositories(&session)
    };
    let error = late.read(&old.engine, unknown).map(|t| t.snapshot);
    assert_eq!(error, Err(Unavailable::TimedOut));
}

#[test]
fn a_repository_goes_a_week_after_its_session_and_its_forks() {
    let old = Old::new();
    old.write("a", "one");
    let parent = old.session("parent", None);
    let fork = old.session("fork", Some("parent"));
    for key in ["parent", "fork", "unknown"] {
        old.commit(key, "");
    }
    let clean = |days: u64| {
        let cleanup = Cleanup {
            store: &old.engine.store,
            now: now_millis() + days * 24 * 60 * 60 * 1000,
            stop: &AtomicBool::new(false),
        };
        let dirs = [old.agent().join("sessions")];
        clean_repositories(&cleanup, &old.agent(), &dirs).unwrap()
    };
    let exists = |key: &str| repositories_dir(&old.agent()).join(key).exists();
    assert_eq!((clean(0), clean(6)), (0, 0));
    assert_eq!(clean(8), 1);
    assert!(!exists("unknown") && exists("fork"));

    fs::remove_file(&parent).unwrap();
    assert_eq!((clean(9), clean(30)), (0, 0));
    assert!(exists("parent"), "the fork still needs it");
    fs::remove_file(&fork).unwrap();
    assert_eq!((clean(31), clean(40)), (0, 2));
}
