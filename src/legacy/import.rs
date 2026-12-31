//! Turns a commit into a snapshot of the store.

use std::collections::{BTreeMap, HashMap};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ignore::Match;
use ignore::gitignore::Gitignore;

use super::Unavailable;
use super::git::Git;
use crate::engine::Engine;
use crate::engine::id::ObjectId;
use crate::engine::ignore_files::{IGNORE_FILES, compile};
use crate::engine::node::{Item, Mode, Node, Reason};
use crate::engine::path::{Name, RelPath, is_dot_git};
use crate::engine::plan::Target;
use crate::engine::store::Store;

/// One line of `git ls-tree`.
struct TreeEntry {
    path: RelPath,
    mode: Vec<u8>,
    blob: String,
}

pub fn import(engine: &Engine, git: &Git, commit: &str) -> Result<Target, Unavailable> {
    let listing = git.output(&["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let lines = listing.split(|byte| *byte == 0).filter(|l| !l.is_empty());
    let mut entries = Vec::new();
    for line in lines {
        let entry = parse_line(line);
        entries.push(entry.ok_or_else(|| Unavailable::Failed("git lists an odd path".into()))?);
    }
    // `.git` cannot be in a commit that git wrote. No restore may write to it.
    entries.retain(|entry| !entry.path.names().any(is_dot_git));
    let blobs = copy_blobs(&engine.store, git, &entries)?;
    let failed = |err: &dyn std::fmt::Display| Unavailable::Failed(err.to_string());
    let snapshot = write_nodes(&engine.store, &entries, &blobs).map_err(|err| failed(&err))?;
    let rules = OldRules::read(engine, git, &entries, &blobs).map_err(|err| failed(&err))?;
    Ok(Target {
        snapshot,
        protect: Some(Arc::new(move |path, is_dir| rules.exclude(path, is_dir))),
    })
}

/// `<mode> SP <type> SP <id> TAB <path>`
fn parse_line(line: &[u8]) -> Option<TreeEntry> {
    let tab = line.iter().position(|byte| *byte == b'\t')?;
    let (head, path) = (&line[..tab], &line[tab + 1..]);
    let mut fields = head.split(|byte| *byte == b' ');
    let (mode, _, blob) = (fields.next()?, fields.next()?, fields.next()?);
    Some(TreeEntry {
        path: RelPath::parse(path)?,
        mode: mode.to_vec(),
        blob: std::str::from_utf8(blob).ok()?.to_owned(),
    })
}

fn is_submodule(entry: &TreeEntry) -> bool {
    entry.mode == b"160000"
}

/// Copies the content of all files to the store and returns the object of each blob.
fn copy_blobs(
    store: &Store,
    git: &Git,
    entries: &[TreeEntry],
) -> Result<HashMap<String, ObjectId>, Unavailable> {
    let files = entries.iter().filter(|entry| !is_submodule(entry));
    let mut names: Vec<&str> = files.map(|entry| entry.blob.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let input = names.iter().map(|name| format!("{name}\n"));
    let input: String = input.collect();
    let (_, blobs) = git.run(&["cat-file", "--batch"], input.as_bytes(), |stdout| {
        let mut output = BufReader::new(stdout);
        let mut buffer = Vec::new();
        let mut blobs = HashMap::with_capacity(names.len());
        for name in &names {
            let id = copy_blob(store, &mut output, name, &mut buffer)?;
            blobs.insert((*name).to_owned(), id);
        }
        Ok(blobs)
    })?;
    Ok(blobs)
}

/// Reads `<id> SP blob SP <size> LF <content> LF`.
fn copy_blob(
    store: &Store,
    output: &mut impl BufRead,
    name: &str,
    buffer: &mut Vec<u8>,
) -> io::Result<ObjectId> {
    let broken = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("blob {name} is missing"),
        )
    };
    let mut header = String::new();
    output.read_line(&mut header)?;
    let size = header.trim_end().strip_prefix(name);
    let size = size.and_then(|rest| rest.strip_prefix(" blob "));
    let size: u64 = size.and_then(|size| size.parse().ok()).ok_or_else(broken)?;
    let id = store.put_file(output.take(size), size, buffer);
    let id = id.map_err(|err| io::Error::other(err.to_string()))?;
    let mut end = [0];
    output.read_exact(&mut end)?;
    match &end {
        b"\n" => Ok(id),
        _ => Err(broken()),
    }
}

/// Writes a node for each directory, the deepest first.
fn write_nodes(
    store: &Store,
    entries: &[TreeEntry],
    blobs: &HashMap<String, ObjectId>,
) -> io::Result<ObjectId> {
    let odd = || io::Error::new(io::ErrorKind::InvalidData, "the checkpoint has an odd path");
    let mut dirs: BTreeMap<RelPath, Vec<(Name, Item)>> = BTreeMap::new();
    dirs.insert(RelPath::default(), Vec::new());
    for entry in entries {
        let item = item_of(entry, blobs).ok_or_else(odd)?;
        let (parent, name) = entry.path.split().ok_or_else(odd)?;
        for dir in parent.with_parents() {
            dirs.entry(dir).or_default();
        }
        dirs.entry(parent).or_default().push((name.to_vec(), item));
    }
    // A child sorts after its parent, so the last one has no children left.
    while let Some((path, entries)) = dirs.pop_last() {
        let node = Node::new(entries).ok_or_else(odd)?;
        let id = store.put(&node.encode())?;
        let Some((parent, name)) = path.split() else {
            return Ok(id);
        };
        let mode = Mode::Executable;
        let parent = dirs.entry(parent).or_default();
        parent.push((name.to_vec(), Item::Dir { id, mode }));
    }
    Err(odd())
}

fn item_of(entry: &TreeEntry, blobs: &HashMap<String, ObjectId>) -> Option<Item> {
    if is_submodule(entry) {
        return Some(Item::Uncovered(Reason::NestedRepository));
    }
    let id = *blobs.get(&entry.blob)?;
    Some(match &entry.mode[..] {
        b"120000" => Item::Link {
            id,
            directory: false,
        },
        b"100755" => Item::File {
            id,
            mode: Mode::Executable,
        },
        _ => Item::File {
            id,
            mode: Mode::Plain,
        },
    })
}

/// What the old release left out of the commit: its exclude file and the ignore files of that
/// time. A commit does not record these paths, so a restore must not delete them.
struct OldRules {
    workspace: PathBuf,
    base: Gitignore,
    dirs: HashMap<RelPath, Gitignore>,
}

impl OldRules {
    fn read(
        engine: &Engine,
        git: &Git,
        entries: &[TreeEntry],
        blobs: &HashMap<String, ObjectId>,
    ) -> io::Result<OldRules> {
        let workspace = engine.workspace().to_path_buf();
        let exclude = std::fs::read(git.repository.join("info/exclude")).unwrap_or_default();
        let mut texts: BTreeMap<RelPath, String> = BTreeMap::new();
        for file in IGNORE_FILES {
            for entry in entries.iter().filter(|entry| !is_submodule(entry)) {
                if let (Some((dir, name)), Some(id)) = (entry.path.split(), blobs.get(&entry.blob))
                    && name == file
                {
                    let text = engine.store.read(id);
                    let text = text.map_err(|err| io::Error::other(err.to_string()))?;
                    let rules = texts.entry(dir).or_default();
                    rules.push_str(&String::from_utf8_lossy(&text));
                    rules.push('\n');
                }
            }
        }
        let dirs = texts.into_iter().map(|(dir, text)| {
            let rules = compile(&workspace.join(dir.to_os()), text.lines());
            (dir, rules)
        });
        Ok(OldRules {
            dirs: dirs.collect(),
            base: compile(&workspace, String::from_utf8_lossy(&exclude).lines()),
            workspace,
        })
    }

    /// Whether the path or a directory above it was excluded.
    fn exclude(&self, path: &RelPath, is_dir: bool) -> bool {
        path.with_parents().any(|part| {
            let is_dir = is_dir || part != *path;
            let absolute = self.workspace.join(part.to_os());
            self.decide(&part, &absolute, is_dir)
        })
    }

    /// The closest rule that matches decides.
    fn decide(&self, path: &RelPath, absolute: &Path, is_dir: bool) -> bool {
        let mut dir = path.split().map(|(dir, _)| dir);
        while let Some(current) = dir {
            if let Some(rules) = self.dirs.get(&current) {
                match rules.matched(absolute, is_dir) {
                    Match::None => {}
                    matched => return matched.is_ignore(),
                }
            }
            dir = current.split().map(|(dir, _)| dir);
        }
        self.base.matched(absolute, is_dir).is_ignore()
    }
}
