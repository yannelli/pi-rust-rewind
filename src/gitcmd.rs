// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use pi_ext_sdk::{Error, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::process::{Child, Command};

pub const GIT_TIMEOUT: Duration = Duration::from_secs(120);
const SCRUBBED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_CEILING_DIRECTORIES",
    "GIT_COMMON_DIR",
];

/// `path` as a git argument. Git does not take the verbatim form of Windows drive paths.
pub fn path_str(path: &Path) -> Result<&str> {
    let text = path
        .to_str()
        .ok_or_else(|| Error::msg(format!("path is not UTF-8: {}", path.display())))?;
    let drive = text
        .strip_prefix(r"\\?\")
        .filter(|rest| rest.as_bytes().get(1) == Some(&b':'));
    Ok(drive.unwrap_or(text))
}

pub async fn run_git(cwd: Option<&Path>, args: &[&str]) -> Result<String> {
    let output = git_output(cwd, args).await?;
    if !output.status.success() {
        bail!("{}", failure(args, &output));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub fn failure(args: &[&str], output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    format!("git {} failed: {}", args.join(" "), stderr.trim())
}

/// Runs git and returns its output whatever the exit status.
pub async fn git_output(cwd: Option<&Path>, args: &[&str]) -> Result<Output> {
    git_output_within(cwd, args, None, GIT_TIMEOUT)
        .await?
        .ok_or_else(|| Error::msg(format!("git {} timed out", args.join(" "))))
}

/// Runs git with `input` on stdin; `None` when it runs longer than `limit`, which kills it.
pub async fn git_output_within(
    cwd: Option<&Path>,
    args: &[&str],
    input: Option<&[u8]>,
    limit: Duration,
) -> Result<Option<Output>> {
    let mut command = Command::new("git");
    command
        .args(args)
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    for key in SCRUBBED_ENV {
        command.env_remove(key);
    }
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn()?;
    let stdin = child.stdin.take();
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let run = async {
        let write = async move {
            if let (Some(input), Some(mut stdin)) = (input, stdin) {
                stdin.write_all(input).await?;
            }
            Ok::<_, std::io::Error>(())
        };
        let (_, stdout, stderr, status) =
            tokio::try_join!(write, read_all(stdout), read_all(stderr), child.wait())?;
        Ok::<_, std::io::Error>(Output {
            status,
            stdout,
            stderr,
        })
    };
    match tokio::time::timeout(limit, run).await {
        Ok(output) => Ok(Some(output?)),
        Err(_) => {
            stop(&mut child).await;
            Ok(None)
        }
    }
}

async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}

/// Ends git and waits for it, so that its lock files can be removed. On Windows, `git.exe` starts
/// the real git as a child that would keep them open.
async fn stop(child: &mut Child) {
    #[cfg(windows)]
    if let Some(id) = child.id() {
        let _ = Command::new("taskkill")
            .args(["/PID", &id.to_string(), "/T", "/F"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    let _ = child.kill().await;
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn drive_paths_lose_the_verbatim_prefix() {
        for (path, expected) in [
            (r"\\?\C:\work", r"C:\work"),
            (r"\\?\UNC\host\share", r"\\?\UNC\host\share"),
            ("/work", "/work"),
        ] {
            assert_eq!(path_str(Path::new(path)).unwrap(), expected);
        }
    }
}
