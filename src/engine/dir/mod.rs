//! Handles to directories below the workspace. A handle never goes through a symlink, so nothing
//! done with one reaches outside the workspace.

use std::io;

use super::path::{Name, RelPath};
use super::stat::Stat;

#[cfg(any(not(unix), feature = "portable-dir"))]
mod portable;
#[cfg(all(unix, not(feature = "portable-dir")))]
mod unix;

#[cfg(any(not(unix), feature = "portable-dir"))]
pub use portable::Dir;
#[cfg(all(unix, not(feature = "portable-dir")))]
pub use unix::Dir;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    /// `directory` matters only on Windows, which has two kinds of symlinks.
    Link {
        directory: bool,
    },
    Directory,
    /// A pipe, socket, or device.
    Special,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Meta {
    pub kind: Kind,
    pub stat: Stat,
}

#[derive(Default)]
pub struct Listing {
    pub names: Vec<Name>,
    /// Names on Windows that are not valid Unicode, with lost characters.
    pub unusable: Vec<Name>,
}

impl Dir {
    /// The directory `path` below this one. A symlink on the way is [`io::ErrorKind::NotADirectory`].
    pub fn open_below(&self, path: &RelPath) -> io::Result<Dir> {
        let mut names = path.names();
        let Some(first) = names.next() else {
            return self.try_clone();
        };
        let mut dir = self.open_dir(first)?;
        for name in names {
            dir = dir.open_dir(name)?;
        }
        Ok(dir)
    }

    /// Fails with [`changed`] unless `expected` still describes the file.
    pub fn check_unchanged(&self, name: &[u8], expected: &Stat) -> io::Result<()> {
        match self.meta(name)? {
            Some(meta) if meta.stat.is_same_file(expected) => Ok(()),
            _ => Err(changed()),
        }
    }
}

/// The error for a path that is not what the restore expects.
pub fn changed() -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        "it changed during the restore",
    )
}

/// Whether the error says that no such path exists without following a link.
pub fn is_absent(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}
