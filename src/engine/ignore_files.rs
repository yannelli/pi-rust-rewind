//! Ignore files and the order in which their rules apply.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::gitignore::{Gitignore, GitignoreBuilder};

use super::dir::Dir;
use super::exclude;

/// Of two rules in one directory, the later one wins, so `.ignore` overrides `.gitignore`.
pub const IGNORE_FILES: [&[u8]; 2] = [b".gitignore", b".ignore"];
/// Longer ignore files are cut, so a wrong file cannot fill the memory.
const MAX_IGNORE_FILE: u64 = 4 * 1024 * 1024;

/// The ignore rules that apply in one directory: its own, then those of the directories above.
pub struct Chain {
    rules: Arc<Gitignore>,
    above: Option<Arc<Chain>>,
}

impl Chain {
    pub fn new(rules: Arc<Gitignore>, above: Option<Arc<Chain>>) -> Chain {
        Chain { rules, above }
    }

    /// A recompiled ignore file, even in an ancestor, invalidates earlier matches.
    pub fn same_as(&self, other: &Chain) -> bool {
        std::ptr::eq(self, other)
            || (Arc::ptr_eq(&self.rules, &other.rules)
                && match (&self.above, &other.above) {
                    (Some(a), Some(b)) => a.same_as(b),
                    (None, None) => true,
                    _ => false,
                })
    }

    /// The closest rule that matches decides.
    pub fn excludes(&self, path: &Path, is_dir: bool) -> bool {
        let mut chain = Some(self);
        while let Some(link) = chain {
            let matched = link.rules.matched(path, is_dir);
            if !matched.is_none() {
                return matched.is_ignore();
            }
            chain = link.above.as_deref();
        }
        false
    }
}

pub fn read_rules(dir: &Dir, name: &[u8]) -> String {
    let mut content = Vec::new();
    // git does not follow a symlinked ignore file either.
    if let Ok(file) = dir.open_file(name) {
        let _ = file.take(MAX_IGNORE_FILE).read_to_end(&mut content);
    }
    let text = String::from_utf8_lossy(&content);
    format!("{}\n", text.trim_start_matches('\u{feff}'))
}

/// gitignore patterns relative to `root`.
pub fn compile<'a>(root: &Path, patterns: impl Iterator<Item = &'a str>) -> Gitignore {
    let mut builder = GitignoreBuilder::new(root);
    // As git does with `core.ignoreCase`, which it sets on these systems.
    let _ = builder.case_insensitive(cfg!(any(windows, target_vendor = "apple")));
    for pattern in patterns {
        let _ = builder.add_line(None, pattern);
    }
    builder.build().unwrap_or_else(|_| Gitignore::empty())
}

/// The built-in list, the user's global excludes, and the rules of the repository that holds
/// the workspace, from the lowest precedence to the highest.
pub fn outer_rules(workspace: &Path, global_excludes: Option<&Path>) -> Arc<Chain> {
    let repository = workspace
        .ancestors()
        .find(|dir| dir.join(".git").symlink_metadata().is_ok());
    let base = repository.unwrap_or(workspace);
    let from_file = |root: &Path, file: &Path| {
        let content = std::fs::read(file).unwrap_or_default();
        compile(root, String::from_utf8_lossy(&content).lines())
    };
    let mut layers = vec![compile(workspace, exclude::patterns())];
    layers.extend(global_excludes.map(|file| from_file(base, file)));
    if let Some(repository) = repository {
        if let Some(git_dir) = common_git_dir(repository) {
            layers.push(from_file(repository, &git_dir.join("info/exclude")));
        }
        let between = workspace.ancestors().skip(1);
        let mut between: Vec<&Path> = between
            .take_while(|dir| dir.starts_with(repository))
            .collect();
        between.reverse();
        for dir in between {
            if let Ok(handle) = Dir::open(dir) {
                let text = IGNORE_FILES.map(|file| read_rules(&handle, file)).concat();
                layers.push(compile(dir, text.lines()));
            }
        }
    }
    let mut chain = Chain::new(Arc::new(Gitignore::empty()), None);
    for rules in layers.into_iter().filter(|rules| !rules.is_empty()) {
        chain = Chain::new(Arc::new(rules), Some(Arc::new(chain)));
    }
    Arc::new(chain)
}

/// The directory with `info/exclude`. In a linked worktree and in a submodule, `.git` is a file
/// that names another directory.
fn common_git_dir(repository: &Path) -> Option<PathBuf> {
    let dot_git = repository.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let link = std::fs::read_to_string(&dot_git).ok()?;
    let git_dir = repository.join(link.trim().strip_prefix("gitdir:")?.trim());
    match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(common) => Some(git_dir.join(common.trim())),
        Err(_) => Some(git_dir),
    }
}
