//! What a path holds right now.

use std::collections::{HashMap, HashSet};
use std::io;

use super::Apply;
use crate::engine::dir::{self, Dir, Kind, Meta};
use crate::engine::id::{Hasher, ObjectId};
use crate::engine::node::Mode;
use crate::engine::path::{Name, RelPath};
use crate::engine::plan::{Content, Plan};
use crate::engine::stat::Stat;

pub(super) struct Current {
    /// `None` for a directory and for a special file.
    pub content: Option<Content>,
    pub stat: Option<Stat>,
}

const ABSENT: Current = Current {
    content: Some(Content::Absent),
    stat: None,
};

/// Looks at the paths of a plan before anything changes.
pub(super) struct Look<'a> {
    root: &'a Dir,
    /// The directories that the plan creates or removes.
    dirs: HashSet<&'a RelPath>,
    listed: HashMap<RelPath, HashSet<Name>>,
}

impl<'a> Apply<'a> {
    pub(super) fn looks(&'a self, plan: &'a Plan) -> Look<'a> {
        let dirs = plan.create_dirs.iter().chain(&plan.remove_dirs);
        Look {
            root: &self.root,
            dirs: dirs.map(|dir| &dir.path).collect(),
            listed: HashMap::new(),
        }
    }
}

impl Look<'_> {
    /// Reads the content also when the scan knows the file. The scan can trust old stat data, but
    /// here a wrong answer would overwrite the only copy of a file.
    pub fn at(&mut self, path: &RelPath) -> io::Result<Current> {
        let Some((parent, name)) = path.split() else {
            return Ok(ABSENT);
        };
        let dir = match self.root.open_below(&parent) {
            Err(err) if dir::is_absent(&err) => return Ok(ABSENT),
            opened => opened?,
        };
        let Some(meta) = dir.meta(name)? else {
            return Ok(ABSENT);
        };
        // A directory of the plan in the place of a file is no surprise: it goes before the file
        // comes.
        let is_planned = meta.kind == Kind::Directory && self.dirs.contains(path);
        if is_planned || !self.is_listed(path)? {
            return Ok(ABSENT);
        }
        Ok(Current {
            content: content_of(&dir, name, &meta)?,
            stat: Some(meta.stat),
        })
    }

    /// Whether the directories list exactly these names. A file system that ignores case also
    /// opens `readme` when there is only `README`. A plan that deletes one and writes the other
    /// must not take them for two files that both exist.
    fn is_listed(&mut self, path: &RelPath) -> io::Result<bool> {
        for part in path.with_parents() {
            let Some((parent, name)) = part.split() else {
                continue;
            };
            if !self.listed.contains_key(&parent) {
                let names = self.root.open_below(&parent)?.list()?.names;
                self.listed
                    .insert(parent.clone(), names.into_iter().collect());
            }
            if !self.listed[&parent].contains(name) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Reads the file or link and hashes it.
pub(super) fn content_of(dir: &Dir, name: &[u8], meta: &Meta) -> io::Result<Option<Content>> {
    Ok(match meta.kind {
        Kind::File => {
            let mut hasher = Hasher::default();
            io::copy(&mut dir.open_file(name)?, &mut HashWriter(&mut hasher))?;
            Some(Content::File {
                id: hasher.finish(),
                mode: Mode::of(meta.stat.mode),
            })
        }
        Kind::Link { directory } => Some(Content::Link {
            id: ObjectId::of(&dir.read_link(name)?),
            directory,
        }),
        Kind::Directory | Kind::Special => None,
    })
}

struct HashWriter<'a>(&'a mut Hasher);

impl io::Write for HashWriter<'_> {
    fn write(&mut self, piece: &[u8]) -> io::Result<usize> {
        self.0.update(piece);
        Ok(piece.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
