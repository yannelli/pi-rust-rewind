//! The session that this process serves: its settings, its engine, and what it told the user.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pi_ext_sdk::{Host, Result, Snapshot, paths};
use tokio::sync::oneshot;

use crate::config::{self, Config};
use crate::engine::Engine;
use crate::engine::id::ObjectId;
use crate::engine::plan::Target;
use crate::engine::rules::Coverage;
use crate::engine::sessions::SessionKey;
use crate::engine::workspace::{self, Unsupported};
use crate::events::Navigation;
use crate::history::Source;
use crate::legacy::{self, OldRepositories, Unavailable};
use crate::turns::Turns;

const SCAN_SAVE_INTERVAL: Duration = Duration::from_secs(60);

pub struct Session {
    pub host: Host,
    pub config: Config,
    /// The text tells why this directory has no checkpoints.
    pub engine: std::result::Result<Arc<Engine>, String>,
    pub key: SessionKey,
    pub file: Option<String>,
    id: String,
    pub turns: Turns,
    pub navigation: Mutex<Navigation>,
    /// Stops a cleanup when a snapshot needs the store.
    pub stop_cleanup: Arc<AtomicBool>,
    last_scan_save: Arc<Mutex<Option<Instant>>>,
    told: Mutex<HashSet<Notice>>,
}

/// Notices that a session gives once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Notice {
    NoWorkspace,
    TooSlow,
    SnapshotFailed,
}

/// The directory of the store below the agent directory.
pub fn store_dir(agent_dir: &Path) -> PathBuf {
    agent_dir.join("ext").join(crate::NAME).join("store")
}

impl Session {
    pub async fn open(host: &Host, snapshot: &Snapshot) -> Arc<Session> {
        let cwd = Some(snapshot.cwd_path()).filter(|cwd| !cwd.as_os_str().is_empty());
        let cwd = cwd.unwrap_or_else(|| host.cwd());
        let trusted = is_trusted(host, snapshot).await;
        let (config, warnings) = config::load(host, &cwd, trusted).await;
        let agent_dir = host.agent_dir();
        let file = snapshot
            .session_file
            .clone()
            .filter(|file| !file.is_empty());
        let coverage = coverage(&config, &agent_dir, file.as_deref());
        let engine = {
            let agent_dir = agent_dir.clone();
            blocking(move || open_engine(&agent_dir, &cwd, &coverage)).await
        };
        let id = snapshot.session_id.clone().unwrap_or_default();
        let session = Arc::new(Session {
            engine: engine.unwrap_or_else(|err| Err(err.to_string())),
            key: SessionKey::new(file.as_deref(), &id),
            turns: Turns::default(),
            navigation: Mutex::default(),
            stop_cleanup: Arc::default(),
            last_scan_save: Arc::default(),
            told: Mutex::default(),
            host: host.clone(),
            config,
            file,
            id,
        });
        for warning in warnings {
            session
                .warn(&format!("Settings of /rewind: {warning}."))
                .await;
        }
        session
    }

    /// Whether turns make checkpoints.
    pub fn takes_snapshots(&self) -> bool {
        self.config.enabled && self.config.auto_checkpoint
    }

    pub async fn warn(&self, text: &str) {
        if !self.host.has_ui() || self.host.notify_warning(text).await.is_err() {
            pi_ext_sdk::warn!("{text}");
        }
    }

    pub async fn warn_once(&self, notice: Notice, text: &str) {
        let is_new = self
            .told
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(notice);
        if is_new {
            self.warn(text).await;
        }
    }

    /// Runs file work outside the async runtime.
    pub async fn with_engine<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Engine) -> T + Send + 'static,
    ) -> Result<T> {
        let engine = match &self.engine {
            Ok(engine) => engine.clone(),
            Err(why) => return Err(pi_ext_sdk::Error::msg(why)),
        };
        blocking(move || work(&engine)).await
    }

    /// Starts a snapshot. It goes on when nobody waits for it any more: it fills the store, so a
    /// later snapshot is quick.
    pub fn start_snapshot(&self, engine: Arc<Engine>) -> oneshot::Receiver<io::Result<ObjectId>> {
        let (done, snapshot) = oneshot::channel();
        let (key, stop_cleanup) = (self.key.clone(), self.stop_cleanup.clone());
        let last_save = self.last_scan_save.clone();
        tokio::task::spawn_blocking(move || {
            stop_cleanup.store(true, std::sync::atomic::Ordering::Relaxed);
            let result = engine.snapshot(&key);
            let scanned = result.is_ok();
            let _ = done.send(result);
            if scanned {
                save_snapshot_scan(&engine, &last_save, Instant::now());
            }
        });
        snapshot
    }

    fn old_repositories(&self) -> OldRepositories {
        let previous = self.navigation().parent.clone();
        let file = self.file.as_deref();
        OldRepositories::new(
            &self.host.agent_dir(),
            file,
            &self.id,
            self.config.git_timeout,
        )
        .with_parent(previous)
    }

    /// The snapshot of an earlier moment. Reads it from the old repository when needed.
    pub async fn target(&self, source: &Source) -> std::result::Result<Target, Unavailable> {
        let commit = match source {
            Source::Snapshot(id) => return Ok(Target::from(*id)),
            Source::Commit(commit) => commit.clone(),
        };
        let repositories = self.old_repositories();
        let read = self.with_engine(move |engine| repositories.read(engine, &commit));
        let failed = |err: pi_ext_sdk::Error| Unavailable::Failed(err.message().to_owned());
        read.await.map_err(failed)?
    }

    pub fn navigation(&self) -> std::sync::MutexGuard<'_, Navigation> {
        self.navigation
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Cleans the store in the background when a day has passed.
    pub fn start_cleanup(self: &Arc<Session>) {
        let Ok(engine) = self.engine.clone() else {
            return;
        };
        let (agent_dir, stop) = (self.host.agent_dir(), self.stop_cleanup.clone());
        let dirs = config::session_dirs(&agent_dir, engine.workspace());
        tokio::task::spawn_blocking(move || {
            let cleanup = engine.cleanup(&stop);
            match cleanup.run() {
                Ok(None) => return,
                Ok(Some(_)) => {}
                Err(err) => pi_ext_sdk::info!("cleanup of the store failed: {err}"),
            }
            if let Err(err) = legacy::clean_repositories(&cleanup, &agent_dir, dirs) {
                pi_ext_sdk::info!("all old repositories stay: {err}");
            }
        });
    }
}

// Warm-up can yield to a waiting snapshot without scanning. It must not delay the first save.
fn save_snapshot_scan(engine: &Engine, last_save: &Mutex<Option<Instant>>, now: Instant) {
    let mut last = last_save.lock().unwrap_or_else(PoisonError::into_inner);
    if last.is_none_or(|at| now.duration_since(at) >= SCAN_SAVE_INTERVAL) && save_scan(engine) {
        *last = Some(now);
    }
}

pub fn save_scan(engine: &Engine) -> bool {
    if let Err(err) = engine.save_scan() {
        pi_ext_sdk::info!("cannot save the scan: {err}");
        return false;
    }
    true
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> Result<T> {
    Ok(tokio::task::spawn_blocking(work).await?)
}

fn open_engine(
    agent_dir: &Path,
    cwd: &Path,
    coverage: &Coverage,
) -> std::result::Result<Arc<Engine>, String> {
    let home = Some(paths::home_dir()).filter(|home| !home.as_os_str().is_empty());
    let home = home.or_else(std::env::home_dir).unwrap_or_default();
    let workspace = workspace::locate(cwd, &home, agent_dir);
    let workspace = workspace.map_err(|why: Unsupported| why.to_string())?;
    let engine = Engine::open(&store_dir(agent_dir), &workspace, coverage);
    let engine = engine.map_err(|err| format!("the store cannot be opened: {err}"))?;
    Ok(Arc::new(engine))
}

fn coverage(config: &Config, agent_dir: &Path, session_file: Option<&str>) -> Coverage {
    Coverage {
        exclude: config.exclude.clone(),
        include: config.include.clone(),
        max_file_bytes: config.max_file_bytes,
        global_excludes: ignore::gitignore::gitconfig_excludes_path(),
        never: vec![agent_dir.to_path_buf()],
        session_dir: session_file.and_then(|file| {
            let dir = Path::new(file).parent()?;
            Some(dir.to_path_buf())
        }),
    }
}

/// Older hosts do not send the trust with the snapshot.
async fn is_trusted(host: &Host, snapshot: &Snapshot) -> bool {
    if snapshot.extra.contains_key("isProjectTrusted") {
        return snapshot.is_project_trusted;
    }
    let answer = host.pi_call("ctx", "isProjectTrusted", Vec::new()).await;
    answer.is_ok_and(|trusted| trusted == true)
}

/// Names the file that tells a forked session where it comes from.
pub fn fork_file(agent_dir: &Path, session_file: &str) -> PathBuf {
    let key = SessionKey::new(Some(session_file), "");
    let forks = store_dir(agent_dir).join("forks");
    forks.join(format!("{}.json", key.name()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::scans_dir;
    use pi_ext_e2e::TempDir;
    use std::fs;

    #[test]
    fn snapshots_outlast_a_stale_scan_cache() {
        let temp = TempDir::new().unwrap();
        let work = temp.path().join("work");
        fs::create_dir(&work).unwrap();
        let work = work.canonicalize().unwrap();
        let store = temp.path().join("store");
        let cache = scans_dir(&store).join(workspace::key(&work));
        let coverage = Coverage {
            max_file_bytes: 1024,
            ..Coverage::default()
        };
        let open = || Engine::open(&store, &work, &coverage).unwrap();
        let engine = open();
        let key = SessionKey::new(None, "test");
        let last = Mutex::default();
        let now = Instant::now();

        fs::write(work.join("a"), "one").unwrap();
        let first = engine.snapshot(&key).unwrap();
        save_snapshot_scan(&engine, &last, now);
        let saved = fs::read(&cache).unwrap();
        fs::write(work.join("a"), "two").unwrap();
        let next = engine.snapshot(&key).unwrap();
        save_snapshot_scan(&engine, &last, now + Duration::from_secs(1));
        assert_ne!(first, next);
        assert_eq!(fs::read(&cache).unwrap(), saved);
        assert_eq!(open().snapshot(&key).unwrap(), next);

        save_snapshot_scan(&engine, &last, now + SCAN_SAVE_INTERVAL);
        assert_ne!(fs::read(&cache).unwrap(), saved);
    }
}
