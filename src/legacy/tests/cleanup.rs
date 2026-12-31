//! When old repositories go away. Every test plays the days after now.

use std::fs::{File, FileTimes};
use std::sync::atomic::AtomicBool;
use std::time::SystemTime;

use super::*;
use crate::engine::cleanup::Cleanup;
use crate::engine::restore::now_millis;

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

impl Old {
    /// Cleans up `days` from now and looks for sessions in `dirs`.
    fn clean_in(&self, days: u32, dirs: io::Result<Vec<PathBuf>>) -> io::Result<usize> {
        let cleanup = Cleanup {
            store: &self.engine.store,
            now: now_millis() + (DAY * days).as_millis() as u64,
            stop: &AtomicBool::new(false),
        };
        clean_repositories(&cleanup, &self.agent(), dirs)
    }

    fn sessions(&self) -> PathBuf {
        self.agent().join("sessions")
    }

    fn clean(&self, days: u32) -> io::Result<usize> {
        self.clean_in(days, Ok(vec![self.sessions()]))
    }

    fn repository(&self, key: &str) -> PathBuf {
        repositories_dir(&self.agent()).join(key).join(".git")
    }

    /// A look that fails keeps the repository `key`, and the 90 days start again after it.
    fn assert_failed_look_starts_again(
        &self,
        key: &str,
        fail: impl FnOnce(),
        repair: impl FnOnce(),
    ) {
        assert_eq!(self.clean(0).unwrap(), 0);
        fail();
        assert!(self.clean(95).is_err());
        assert!(self.repository(key).exists());
        repair();
        assert_eq!((self.clean(96).unwrap(), self.clean(185).unwrap()), (0, 0));
        assert_eq!(self.clean(187).unwrap(), 1);
        assert!(!self.repository(key).exists());
    }
}

#[test]
fn a_repository_goes_90_days_after_its_session_and_its_forks() {
    let old = Old::new();
    old.write("a", "one");
    let parent = old.session("parent", None);
    let fork = old.session("fork", Some("parent"));
    for key in ["parent", "fork", "unknown"] {
        old.commit(key, "");
    }
    let clean = |days: u32| old.clean(days).unwrap();
    assert_eq!((clean(0), clean(8), clean(89)), (0, 0, 0));
    assert_eq!(clean(91), 1);
    assert!(!old.repository("unknown").exists() && old.repository("fork").exists());

    fs::remove_file(&parent).unwrap();
    assert_eq!((clean(92), clean(300)), (0, 0));
    assert!(old.repository("parent").exists(), "the fork still needs it");
    fs::remove_file(&fork).unwrap();
    assert_eq!((clean(301), clean(390), clean(392)), (0, 0, 2));
}

/// As with `pi --session-dir`, which no other process knows about.
#[test]
fn a_session_outside_the_known_directories_is_kept_past_7_days() {
    let old = Old::new();
    old.write("a", "one");
    let outside = old.temp.path().join("elsewhere");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("one.jsonl"), "{}\n").unwrap();
    let commit = old.commit("one", "");
    for days in [0, 6, 8, 30, 89] {
        assert_eq!(old.clean(days).unwrap(), 0, "day {days}");
    }
    let file = outside.join("one.jsonl");
    let target = old.repositories(file.to_str().unwrap());
    assert!(target.read(&old.engine, &commit).is_ok());

    // One look that finds it starts the 90 days again.
    let dirs = Ok(vec![old.sessions(), outside]);
    assert_eq!(old.clean_in(89, dirs).unwrap(), 0);
    assert_eq!((old.clean(91).unwrap(), old.clean(180).unwrap()), (0, 0));
    assert_eq!(old.clean(182).unwrap(), 1);
}

/// The list of a session has its exact path, whatever the name of the file is.
#[test]
fn a_session_that_a_list_names_is_found() {
    let old = Old::new();
    old.write("a", "one");
    let file = old.temp.path().join("elsewhere/named by me");
    fs::create_dir(file.parent().unwrap()).unwrap();
    fs::write(&file, "{}\n").unwrap();
    old.commit("named_by_me", "");
    let key = SessionKey::new(file.to_str(), "");
    old.engine.snapshot(&key).unwrap();
    assert_eq!((old.clean(0).unwrap(), old.clean(200).unwrap()), (0, 0));
    fs::remove_file(&file).unwrap();
    assert_eq!((old.clean(201).unwrap(), old.clean(292).unwrap()), (0, 1));
}

#[test]
fn a_repository_that_was_modified_stays_90_days_longer() {
    let old = Old::new();
    old.write("a", "one");
    old.commit("gone", "");
    assert_eq!(old.clean(0).unwrap(), 0);
    let file = old.repository("gone").join("objects/pack/deep");
    fs::write(&file, "x").unwrap();
    let file = File::options().write(true).open(&file).unwrap();
    let later = SystemTime::now() + DAY * 60;
    file.set_times(FileTimes::new().set_modified(later))
        .unwrap();
    drop(file);
    assert_eq!((old.clean(91).unwrap(), old.clean(149).unwrap()), (0, 0));
    assert!(old.repository("gone").join("objects/pack/deep").exists());
    assert_eq!(old.clean(151).unwrap(), 1);
}

#[cfg(unix)]
#[test]
fn an_unreadable_session_directory_keeps_every_repository() {
    use std::os::unix::fs::PermissionsExt;
    let old = Old::new();
    old.write("a", "one");
    old.commit("gone", "");
    let closed = old.sessions().join("closed");
    fs::create_dir(&closed).unwrap();
    let set = |mode| fs::set_permissions(&closed, fs::Permissions::from_mode(mode)).unwrap();
    set(0);
    let is_root = fs::read_dir(&closed).is_ok();
    set(0o700);
    if !is_root {
        old.assert_failed_look_starts_again("gone", || set(0), || set(0o700));
    }
}

#[test]
fn any_look_that_is_not_complete_keeps_every_repository() {
    let old = Old::new();
    old.write("a", "one");
    let sessions = old.sessions();
    let away = old.agent().join("away");
    let deep = sessions.join("p/a/b");
    let broken = sessions.join("p/broken.jsonl");
    type Step<'a> = Box<dyn Fn() + 'a>;
    let cases: [(&str, Step<'_>, Step<'_>); 3] = [
        (
            "missing",
            Box::new(|| fs::rename(&sessions, &away).unwrap()),
            Box::new(|| fs::rename(&away, &sessions).unwrap()),
        ),
        (
            "too deep",
            Box::new(|| fs::create_dir_all(&deep).unwrap()),
            Box::new(|| fs::remove_dir_all(sessions.join("p/a")).unwrap()),
        ),
        (
            "unknown parent",
            Box::new(|| fs::write(&broken, "{ \"parentSession\": \"/x").unwrap()),
            Box::new(|| fs::remove_file(&broken).unwrap()),
        ),
    ];
    for (key, fail, repair) in cases {
        let key = key.replace(' ', "-");
        old.commit(&key, "");
        old.assert_failed_look_starts_again(&key, fail, repair);
    }

    old.commit("gone", "");
    assert_eq!(old.clean(0).unwrap(), 0);
    let unknown = Err(io::Error::other("settings.json cannot be read"));
    assert!(old.clean_in(95, unknown).is_err());
    assert_eq!(old.clean(96).unwrap(), 0);
}

/// A directory of sessions can be a link, also to a drive that is not connected.
#[cfg(unix)]
#[test]
fn linked_session_directories_are_followed() {
    let old = Old::new();
    old.write("a", "one");
    old.commit("one", "");
    old.commit("gone", "");
    let drive = old.temp.path().join("drive");
    fs::create_dir(&drive).unwrap();
    fs::write(drive.join("one.jsonl"), "{}\n").unwrap();
    std::os::unix::fs::symlink(&drive, old.sessions().join("linked")).unwrap();
    let away = old.temp.path().join("away");
    old.assert_failed_look_starts_again(
        "gone",
        || fs::rename(&drive, &away).unwrap(),
        || fs::rename(&away, &drive).unwrap(),
    );
    assert!(old.repository("one").exists());
}
