//! Which paths a snapshot records.

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use ignore::Match;
use ignore::gitignore::Gitignore;

use super::apply::TEMP_PREFIX;
use super::dir::Dir;
use super::ignore_files::{Chain, IGNORE_FILES, compile, outer_rules, read_rules};
use super::path::{Name, RelPath, is_dot_git};
use super::stat::{Stat, Time};
use super::tree::DirRecord;

const CACHE_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";

/// What decides about coverage besides the ignore files below the workspace.
#[derive(Clone, Debug, Default)]
pub struct Coverage {
    /// gitignore patterns of `checkpoint.exclude`.
    pub exclude: Vec<String>,
    /// gitignore patterns of `checkpoint.include`.
    pub include: Vec<String>,
    pub max_file_bytes: u64,
    /// git's `core.excludesFile`.
    pub global_excludes: Option<PathBuf>,
    /// Absolute paths that a snapshot never records, such as the store.
    pub never: Vec<PathBuf>,
    /// Where pi writes the running session. A restore of its files would lose messages.
    pub session_dir: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Covered,
    Excluded,
    /// An excluded directory, but an include pattern names something below it.
    ExcludedExceptIncluded,
}

pub struct Rules {
    workspace: PathBuf,
    include: Gitignore,
    /// The directories that lead to included paths.
    include_roots: Vec<RelPath>,
    exclude: Gitignore,
    outer: Arc<Chain>,
    never: HashSet<RelPath>,
    session_dir: Option<RelPath>,
    pub max_file_bytes: u64,
    compiled: Mutex<HashMap<RelPath, Compiled>>,
    pub(super) applied: Mutex<HashMap<RelPath, Applied>>,
}

/// Proof that this process checked the covered entries against these rules. A tree from a
/// previous session may have been scanned with different settings or different outer rules.
pub(super) struct Applied {
    pub chain: Arc<Chain>,
    pub only_included: bool,
    pub dir: Weak<DirRecord>,
}

impl Applied {
    pub fn matches(&self, dir: &Arc<DirRecord>, chain: &Chain, only_included: bool) -> bool {
        self.dir.as_ptr() == Arc::as_ptr(dir)
            && self.only_included == only_included
            && self.chain.same_as(chain)
    }
}

struct Compiled {
    stats: [Option<Stat>; 2],
    settled: bool,
    rules: Arc<Gitignore>,
}

impl Rules {
    /// `workspace` is canonical. Patterns that do not parse are skipped.
    pub fn new(workspace: &Path, coverage: &Coverage) -> Rules {
        let never = coverage.never.iter();
        Rules {
            workspace: workspace.to_path_buf(),
            include: compile(workspace, coverage.include.iter().map(String::as_str)),
            include_roots: include_roots(&coverage.include),
            exclude: compile(workspace, coverage.exclude.iter().map(String::as_str)),
            outer: outer_rules(workspace, coverage.global_excludes.as_deref()),
            never: never
                .filter_map(|path| RelPath::below(workspace, path))
                .collect(),
            session_dir: coverage.session_dir.as_ref().and_then(|dir| {
                let is_top = dir == workspace;
                is_top
                    .then(RelPath::default)
                    .or_else(|| RelPath::below(workspace, dir))
            }),
            max_file_bytes: coverage.max_file_bytes,
            compiled: Mutex::default(),
            applied: Mutex::default(),
        }
    }

    /// The rules above the workspace: those of the repository, of the user, and built in.
    pub fn outer(&self) -> Arc<Chain> {
        self.outer.clone()
    }

    /// `inside_excluded`: the parent directory is [`Verdict::ExcludedExceptIncluded`].
    pub fn verdict(
        &self,
        chain: &Chain,
        path: &RelPath,
        is_dir: bool,
        inside_excluded: bool,
    ) -> Verdict {
        if self.is_never_covered(path) {
            return Verdict::Excluded;
        }
        #[cfg(unix)]
        let absolute = self
            .workspace
            .join(super::path::name_to_os(path.as_bytes()));
        #[cfg(not(unix))]
        let absolute = self.workspace.join(path.to_os());
        if !self.include.is_empty()
            && self
                .include
                .matched_path_or_any_parents(&absolute, is_dir)
                .is_ignore()
        {
            return Verdict::Covered;
        }
        let excluded = || match self.exclude.matched(&absolute, is_dir) {
            Match::None => chain.excludes(&absolute, is_dir),
            matched => matched.is_ignore(),
        };
        if !inside_excluded && !excluded() {
            Verdict::Covered
        } else if is_dir && self.leads_to_included(path) {
            Verdict::ExcludedExceptIncluded
        } else {
            Verdict::Excluded
        }
    }

    fn is_never_covered(&self, path: &RelPath) -> bool {
        let Some((parent, name)) = path.split_bytes() else {
            return false;
        };
        is_dot_git(name)
            || name.starts_with(TEMP_PREFIX)
            || self.never.contains(path)
            || (name.ends_with(b".jsonl")
                && self.session_dir.as_ref().map(RelPath::as_bytes) == Some(parent))
    }

    fn leads_to_included(&self, path: &RelPath) -> bool {
        let is_above = |below: &RelPath, above: &RelPath| below.with_parents().any(|p| p == *above);
        self.include_roots
            .iter()
            .any(|root| is_above(root, path) || is_above(path, root))
    }

    /// The rules for the entries of `path`, which has the entries `names`.
    pub fn enter(
        &self,
        above: Arc<Chain>,
        dir: &Dir,
        path: &RelPath,
        names: &[Name],
        now: Time,
    ) -> Arc<Chain> {
        let has_rules = IGNORE_FILES.map(|file| names.iter().any(|name| name == file));
        if has_rules == [false, false] {
            return above;
        }
        let stats = IGNORE_FILES.map(|file| {
            let meta = dir.meta(file).ok().flatten();
            meta.map(|meta| meta.stat)
        });
        let known = self.lock().get(path).and_then(|known| {
            let current = known.settled && known.stats == stats;
            current.then(|| known.rules.clone())
        });
        let rules = known.unwrap_or_else(|| self.compile_files(dir, path, stats, now));
        Arc::new(Chain::new(rules, Some(above)))
    }

    fn compile_files(
        &self,
        dir: &Dir,
        path: &RelPath,
        stats: [Option<Stat>; 2],
        now: Time,
    ) -> Arc<Gitignore> {
        let text = IGNORE_FILES.map(|file| read_rules(dir, file)).concat();
        let root = self.workspace.join(path.to_os());
        let rules = Arc::new(compile(&root, text.lines()));
        let compiled = Compiled {
            stats,
            settled: stats.iter().flatten().all(|stat| stat.is_settled(now)),
            rules: rules.clone(),
        };
        self.lock().insert(path.clone(), compiled);
        rules
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RelPath, Compiled>> {
        self.compiled.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether `dir` has a `CACHEDIR.TAG` file with the standard signature.
pub fn is_tagged_cache(dir: &Dir) -> bool {
    let mut start = Vec::new();
    let read = dir
        .open_file(b"CACHEDIR.TAG")
        .and_then(|file| file.take(CACHE_TAG.len() as u64).read_to_end(&mut start));
    read.is_ok() && start == CACHE_TAG
}

/// For each include pattern with a slash in it, the directories before its first wildcard.
/// A pattern without one applies only where the walk goes anyway: finding every `.env` in
/// `node_modules` would cost more than all other files.
fn include_roots(patterns: &[String]) -> Vec<RelPath> {
    let has_wildcard = |part: &&str| part.contains(['*', '?', '[', '\\']);
    let roots = patterns.iter().filter_map(|pattern| {
        let path = pattern.trim_end().trim_end_matches('/');
        if path.starts_with(['!', '#']) || !path.contains('/') {
            return None;
        }
        let parts = path.trim_start_matches('/').split('/');
        let fixed: Vec<&str> = parts.take_while(|part| !has_wildcard(part)).collect();
        RelPath::parse(fixed.join("/").as_bytes()).filter(|root| !root.is_root())
    });
    roots.collect()
}
