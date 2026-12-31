//! Runs git to read one repository, with a time limit.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::Unavailable;

const POLL: Duration = Duration::from_millis(5);
/// Variables that point git to another repository.
const OTHER_REPOSITORY: [&str; 7] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
];

pub struct Git {
    pub repository: PathBuf,
    pub deadline: Instant,
}

impl Git {
    fn command(&self) -> Command {
        let mut command = Command::new("git");
        for name in OTHER_REPOSITORY {
            command.env_remove(name);
        }
        command
            .arg("--git-dir")
            .arg(&self.repository)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("LC_ALL", "C")
            .stderr(Stdio::null());
        command
    }

    pub fn has_commit(&self, commit: &str) -> Result<bool, Unavailable> {
        let name = format!("{commit}^{{commit}}");
        let (status, ()) = self.run(&["cat-file", "-e", &name], &[], |_| Ok(()))?;
        Ok(status.success())
    }

    /// Runs git with `input` on stdin and hands its output to `read`. git ends at the deadline.
    pub fn run<T>(
        &self,
        args: &[&str],
        input: &[u8],
        read: impl FnOnce(&mut ChildStdout) -> io::Result<T>,
    ) -> Result<(ExitStatus, T), Unavailable> {
        if Instant::now() >= self.deadline {
            return Err(Unavailable::TimedOut);
        }
        let mut command = self.command();
        let command = command.args(args);
        let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn();
        let mut child = child.map_err(|err| match err.kind() {
            io::ErrorKind::NotFound => Unavailable::NoGit,
            _ => Unavailable::Failed(format!("git does not start: {err}")),
        })?;
        let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
        let child = &Mutex::new(child);
        let deadline = self.deadline;
        let (done, is_done) = channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                // git can end before it reads everything, so a closed pipe is no error here.
                let _ = stdin.map(|mut stdin| stdin.write_all(input));
            });
            let watch = scope.spawn(move || {
                let limit = deadline.saturating_duration_since(Instant::now());
                let is_late = is_done.recv_timeout(limit) == Err(RecvTimeoutError::Timeout);
                if is_late {
                    kill(&mut lock(child));
                }
                is_late
            });
            let output = match stdout {
                Some(mut stdout) => read(&mut stdout),
                None => Err(io::ErrorKind::BrokenPipe.into()),
            };
            let status = wait(child);
            drop(done);
            if watch.join().unwrap_or(true) {
                return Err(Unavailable::TimedOut);
            }
            let failed = |err| Unavailable::Failed(format!("git cannot read it: {err}"));
            Ok((status.map_err(failed)?, output.map_err(failed)?))
        })
    }

    /// The whole output of a command that must succeed.
    pub fn output(&self, args: &[&str]) -> Result<Vec<u8>, Unavailable> {
        let (status, output) = self.run(args, &[], |stdout| {
            let mut output = Vec::new();
            stdout.read_to_end(&mut output).map(|_| output)
        })?;
        match status.success() {
            true => Ok(output),
            false => Err(Unavailable::Failed(format!("git failed: {status}"))),
        }
    }
}

fn lock(child: &Mutex<Child>) -> std::sync::MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Does not hold the lock while it waits, so the watcher can end git.
fn wait(child: &Mutex<Child>) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = lock(child).try_wait()? {
            return Ok(status);
        }
        std::thread::sleep(POLL);
    }
}

/// On Windows `git.exe` only starts the real git, so the whole process tree has to end.
fn kill(child: &mut Child) {
    if cfg!(windows) {
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}
