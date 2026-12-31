//! The lock of a workspace between two running processes. A lock that does not work on some
//! system fails these tests; it never makes them wait forever.

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

use super::super::restore::RestoreError;
use super::*;

const LOCK: &str = "PI_REWIND_TEST_LOCK";
const LOCK_IN: &str = "PI_REWIND_TEST_LOCK_IN";
const HELD: &str = "the lock is held";

/// Runs in a child process of the other tests. Holds a lock until its stdin closes, which also
/// happens when the parent dies.
#[test]
fn child_that_holds_a_lock() {
    let (Ok(kind), Some(dir)) = (std::env::var(LOCK), std::env::var_os(LOCK_IN)) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let work = dir.join("work").canonicalize().unwrap();
    let engine = Engine::open(&dir.join("store"), &work, &coverage()).unwrap();
    let lock = match kind.as_str() {
        "snapshot" => engine.journal.share(),
        _ => engine.journal.own().unwrap().unwrap(),
    };
    assert!(lock.is_held(), "this file system has no locks");
    println!("{HELD}");
    std::io::stdin().read_to_end(&mut Vec::new()).unwrap();
    drop(lock);
}

/// Another process that is in the middle of a snapshot or a restore.
struct Other {
    child: Child,
    output: BufReader<ChildStdout>,
}

impl Other {
    fn start(world: &World, kind: &str) -> Other {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["engine::tests::locks::child_that_holds_a_lock", "--exact"])
            .arg("--nocapture")
            .env(LOCK, kind)
            .env(LOCK_IN, world.temp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        while !line.contains(HELD) {
            line.clear();
            let len = output.read_line(&mut line).unwrap();
            assert!(len > 0, "the other process ended without its lock");
        }
        Other { child, output }
    }

    fn finish(mut self) {
        drop(self.child.stdin.take());
        self.output.read_to_end(&mut Vec::new()).unwrap();
        assert!(self.child.wait().unwrap().success());
    }
}

/// The lock of the other process is the only reason to refuse: without it, the same restore works.
#[test]
fn a_restore_refuses_while_another_process_uses_the_files() {
    let check = |kind: &str| {
        let world = World::new();
        world.write("a", "one");
        let snapshot = world.snapshot();
        world.write("a", "two");
        let other = Other::start(&world, kind);
        let target = Target::from(snapshot);
        let result = world.engine.restore(&world.session, &target, None);
        assert_eq!(world.read("a"), "two", "it ran during the {kind}");
        let error = result.expect_err("it did not see the lock");
        assert!(matches!(error, RestoreError::Refused(_)), "{error}");
        let text = error.to_string();
        assert!(text.starts_with("Another pi process"), "{text}");
        other.finish();
        world.restore(snapshot);
        assert_eq!(world.read("a"), "one");
    };
    // Each one takes as long as a restore waits for a lock.
    std::thread::scope(|scope| {
        scope.spawn(|| check("snapshot"));
        scope.spawn(|| check("restore"));
    });
}

/// A snapshot in the middle of a restore would record half of it.
#[test]
fn a_snapshot_waits_for_the_restore_of_another_process() {
    let world = World::new();
    world.write("a", "one");
    let other = Other::start(&world, "restore");
    let is_seen = world.engine.journal.is_restoring();
    assert!(is_seen, "the lock of another process is not visible");
    std::thread::scope(|scope| {
        let (done, is_done) = channel();
        let world = &world;
        scope.spawn(move || {
            let _ = done.send(world.engine.snapshot(&world.session).is_ok());
        });
        // Without a working lock the snapshot takes a few milliseconds.
        let early = is_done.recv_timeout(Duration::from_secs(1));
        other.finish();
        assert_eq!(early, Err(RecvTimeoutError::Timeout), "it did not wait");
        assert_eq!(is_done.recv(), Ok(true));
    });
    assert!(!world.engine.journal.is_restoring());
}
