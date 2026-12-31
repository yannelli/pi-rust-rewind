//! The changes themselves, which only rename and remove. Deletes come first: they make room for
//! a directory in the place of a file, and for a file whose name differs only in case.

use std::io;

use super::{Apply, At, Failure, Foreign, Goal, Move};
use crate::engine::dir::{self, Dir, changed};
use crate::engine::node::Mode;
use crate::engine::path::RelPath;
use crate::engine::plan::{Content, DirChange};
use crate::engine::stat::Stat;

impl Apply<'_> {
    /// Returns the paths that someone else changed since [`Apply::run`] looked at them.
    pub(super) fn commit(
        &self,
        moves: &[Move<'_>],
        goal: Goal,
        foreign: Foreign,
    ) -> Result<Vec<RelPath>, Failure> {
        let plan = &self.journal.plan;
        let (mut removed, mut created): (Vec<&DirChange>, Vec<&DirChange>) = (
            plan.remove_dirs.iter().collect(),
            plan.create_dirs.iter().collect(),
        );
        if goal == Goal::Undo {
            (removed, created) = (created, removed);
            removed.reverse();
            created.reverse();
        }

        for dir in &removed {
            self.make_writable(&dir.path).at(&dir.path)?;
        }
        let mut kept = Vec::new();
        let (deletes, writes): (Vec<&Move<'_>>, Vec<&Move<'_>>) =
            moves.iter().partition(|step| *step.end == Content::Absent);
        for step in deletes {
            self.tolerate(self.delete(step), step, foreign, &mut kept)?;
        }
        for dir in removed {
            self.remove_dir(&dir.path).at(&dir.path)?;
        }
        for dir in &created {
            self.create_dir(&dir.path).at(&dir.path)?;
        }
        for step in writes {
            self.tolerate(self.write(step), step, foreign, &mut kept)?;
        }
        for dir in created.iter().rev() {
            if let Mode::Bits(bits) = dir.mode {
                self.step()?;
                let handle = self.root.open_below(&dir.path).at(&dir.path)?;
                handle.set_own_bits(bits).at(&dir.path)?;
            }
        }
        Ok(kept)
    }

    fn tolerate(
        &self,
        result: io::Result<()>,
        step: &Move<'_>,
        foreign: Foreign,
        kept: &mut Vec<RelPath>,
    ) -> Result<(), Failure> {
        let path = &step.change.path;
        match result {
            Err(err) if foreign == Foreign::Keep && is_foreign(&err) => {
                if *step.end != Content::Absent {
                    self.drop_staged(step).at(path)?;
                }
                kept.push(path.clone());
                Ok(())
            }
            result => result.at(path),
        }
    }

    fn delete(&self, step: &Move<'_>) -> io::Result<()> {
        let (Some((parent, name)), Some(seen)) = (step.change.path.split(), &step.seen) else {
            return Ok(());
        };
        self.step()?;
        let dir = self.root.open_below(&parent)?;
        let stage = self.root.open_below(&step.change.stage)?;
        let aside = self.temp_name(step.index);
        dir.check_unchanged(name, seen)?;
        self.last_moment()?;
        // Under the temporary name no program looks for the file, so a write at the last moment
        // is seen here and the file goes back.
        dir.move_to_free(name, &stage, &aside)?;
        self.step()?;
        if let Err(err) = stage.check_unchanged(&aside, seen) {
            stage.move_to_free(&aside, &dir, name)?;
            return Err(err);
        }
        stage.remove_file(&aside)
    }

    fn write(&self, step: &Move<'_>) -> io::Result<()> {
        let Some((parent, name)) = step.change.path.split() else {
            return Ok(());
        };
        self.step()?;
        let dir = self.root.open_below(&parent)?;
        let stage = self.root.open_below(&step.change.stage)?;
        let staged = self.temp_name(step.index);
        match &step.seen {
            Some(seen) => self.replace(&stage, &staged, &dir, name, seen),
            None => stage.move_to_free(&staged, &dir, name),
        }
    }

    /// Puts the prepared file in the place of `name` when `seen` still describes that file, and
    /// removes the old file. Otherwise both files stay.
    fn replace(
        &self,
        stage: &Dir,
        staged: &[u8],
        dir: &Dir,
        name: &[u8],
        seen: &Stat,
    ) -> io::Result<()> {
        dir.check_unchanged(name, seen)?;
        self.last_moment()?;
        if !stage.swap(staged, dir, name)? {
            return stage.rename_over(staged, dir, name);
        }
        self.step()?;
        // The temporary name now holds the file that was in the way. This look is the last word:
        // no program can write to it by its old name any more.
        if let Err(err) = stage.check_unchanged(staged, seen) {
            stage.swap(staged, dir, name)?;
            return Err(err);
        }
        stage.remove_file(staged)
    }

    /// Lets the files in a directory go that goes away itself. When the directory has to come
    /// back, it also gets its old bits back.
    fn make_writable(&self, path: &RelPath) -> io::Result<()> {
        const OWNER: u16 = 0o700;
        let dir = match self.root.open_below(path) {
            Err(err) if dir::is_absent(&err) => return Ok(()),
            opened => opened?,
        };
        match Mode::of(dir.own_meta()?.stat.mode) {
            Mode::Bits(bits) if bits & OWNER != OWNER => {
                self.step()?;
                dir.set_own_bits(bits | OWNER)
            }
            _ => Ok(()),
        }
    }

    /// Leaves a directory that is not empty: someone put a file there that no snapshot has.
    fn remove_dir(&self, path: &RelPath) -> io::Result<()> {
        let Some((parent, name)) = path.split() else {
            return Ok(());
        };
        self.step()?;
        let removed = self
            .root
            .open_below(&parent)
            .and_then(|dir| dir.remove_dir(name));
        match removed {
            Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
            Err(err) if dir::is_absent(&err) => Ok(()),
            result => result,
        }
    }

    fn create_dir(&self, path: &RelPath) -> io::Result<()> {
        let Some((parent, name)) = path.split() else {
            return Ok(());
        };
        self.step()?;
        let dir = self.root.open_below(&parent)?;
        match dir.create_dir(name) {
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                dir.open_dir(name).map(drop).map_err(|_| changed())
            }
            result => result,
        }
    }
}

/// Whether someone else changed the path or a directory above it.
fn is_foreign(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::AlreadyExists || dir::is_absent(err)
}
