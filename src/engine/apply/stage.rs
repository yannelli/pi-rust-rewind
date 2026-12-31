//! Prepares the new files under temporary names, so that a full disk or a directory without
//! write permission stops the restore before it changes anything.

use std::io;

use super::look::content_of;
use super::{Apply, At, Failure, Move};
use crate::engine::dir::{self, Dir};
use crate::engine::id::ObjectId;
use crate::engine::node::Mode;
use crate::engine::path::RelPath;
use crate::engine::plan::{Change, Content};
use crate::engine::pool;

impl Apply<'_> {
    pub(super) fn stage(&self, moves: &[Move<'_>]) -> Result<(), Failure> {
        let staged = pool::map(moves, |step| self.stage_one(step));
        staged.into_iter().collect()
    }

    fn stage_one(&self, step: &Move<'_>) -> Result<(), Failure> {
        let path = &step.change.path;
        let name = self.temp_name(step.index);
        match step.end {
            Content::Absent => Ok(()),
            Content::File { id, mode } => {
                self.step()?;
                let dir = self.root.open_below(&step.change.stage).at(path)?;
                let bits = Bits::choose(*mode, step.seen.map(|stat| stat.mode));
                let mut file = dir.create_file(&name, bits.create).at(path)?;
                self.store.copy_to(id, &mut file).at(path)?;
                match bits.set {
                    Some(bits) => Dir::set_file_bits(&file, bits).at(path),
                    None => Ok(()),
                }
            }
            Content::Link { id, directory } => {
                let target = self.store.read(id).at(path)?;
                self.step()?;
                let dir = self.root.open_below(&step.change.stage).at(path)?;
                dir.create_link(&name, &target, *directory).at(path)
            }
        }
    }

    /// Removes what an earlier run left under temporary names. A file that the store does not
    /// have is the user's: a crash hit between the last write to it and the look at it. It gets
    /// a name that people see. Returns the new paths of such files.
    pub(super) fn clear_temps(&self) -> Result<Vec<RelPath>, Failure> {
        let is_changing = self.files.is_changing();
        let mut kept = Vec::new();
        for (index, change) in self.journal.plan.changes.iter().enumerate() {
            let dir = match self.root.open_below(&change.stage) {
                Err(err) if dir::is_absent(&err) => continue,
                opened => opened.at(&change.stage)?,
            };
            let name = self.temp_name(index);
            let path = change.stage.join(&name);
            let Some(meta) = dir.meta(&name).at(&path)? else {
                continue;
            };
            let is_known = !is_changing || {
                let content = content_of(&dir, &name, &meta).at(&path)?;
                let id: Option<ObjectId> = content.and_then(|content| content.id());
                id.is_some() && [change.from.id(), change.to.id()].contains(&id)
            };
            if is_known {
                self.step()?;
                dir.remove_file(&name).at(&path)?;
            } else {
                self.step()?;
                kept.push(keep(&dir, &name, change).at(&path)?);
            }
        }
        Ok(kept)
    }

    /// Removes the prepared file of a path that stays as it is.
    pub(super) fn drop_staged(&self, step: &Move<'_>) -> io::Result<()> {
        let dir = self.root.open_below(&step.change.stage)?;
        dir.remove_file(&self.temp_name(step.index))
    }
}

/// Renames a temporary file to the name of its path with `.kept-1`, or the next free number.
fn keep(dir: &Dir, temp: &[u8], change: &Change) -> io::Result<RelPath> {
    let (_, original) = change.path.split().ok_or(io::ErrorKind::NotFound)?;
    let mut number = 1;
    loop {
        let name = [original, format!(".kept-{number}").as_bytes()].concat();
        match dir.move_to_free(temp, dir, &name) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => number += 1,
            result => return result.map(|()| change.stage.join(&name)),
        }
    }
}

/// The permission bits of a new file.
struct Bits {
    /// Given to the system at creation, which applies the umask.
    create: u16,
    /// Set after that. The file is private until it has its content.
    set: Option<u16>,
}

impl Bits {
    /// `current` is the mode of the file that the new one replaces.
    fn choose(mode: Mode, current: Option<u32>) -> Bits {
        let current = current.map(|mode| (mode & 0o777) as u16);
        let set = match (mode, current) {
            (Mode::Bits(bits), _) => Some(bits),
            (Mode::Plain, Some(bits)) => Some(bits & !0o111),
            (Mode::Executable, Some(bits)) => Some(bits | (bits & 0o444) >> 2),
            (Mode::Plain | Mode::Executable, None) => None,
        };
        let open = if mode.is_executable() { 0o777 } else { 0o666 };
        Bits {
            create: if set.is_some() { 0o600 } else { open },
            set,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_private_file_stays_private() {
        let bits = |mode, current| {
            let bits = Bits::choose(mode, current);
            (bits.create, bits.set)
        };
        assert_eq!(bits(Mode::Bits(0o640), Some(0o600)), (0o600, Some(0o640)));
        assert_eq!(bits(Mode::Plain, Some(0o100_700)), (0o600, Some(0o600)));
        assert_eq!(bits(Mode::Executable, Some(0o640)), (0o600, Some(0o750)));
        assert_eq!(bits(Mode::Plain, None), (0o666, None));
        assert_eq!(bits(Mode::Executable, None), (0o777, None));
    }
}
