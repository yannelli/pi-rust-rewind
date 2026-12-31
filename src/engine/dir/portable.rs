//! Directory handles with std only, for Windows. A handle is a path that is checked for symlinks
//! on every step, so a program that swaps a directory for a link in the same microseconds as a
//! restore step can still redirect that step. The feature `portable-dir` runs the tests of the
//! other systems on this code.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use super::{Kind, Listing, Meta};
use crate::engine::path::{name_from_os, name_to_os};
use crate::engine::stat::{Stat, Time};

pub struct Dir(PathBuf);

impl Dir {
    pub fn open(path: &Path) -> io::Result<Dir> {
        if fs::metadata(path)?.is_dir() {
            return Ok(Dir(path.to_path_buf()));
        }
        Err(io::ErrorKind::NotADirectory.into())
    }

    pub fn try_clone(&self) -> io::Result<Dir> {
        Ok(Dir(self.0.clone()))
    }

    fn path(&self, name: &[u8]) -> PathBuf {
        let path = self.0.join(name_to_os(name));
        #[cfg(test)]
        if let Some(entry) = entry_in_other_case(&self.0, name) {
            return entry;
        }
        path
    }

    /// Fails when a directory of this handle became a link or went away since it was opened.
    fn checked(&self, name: &[u8]) -> io::Result<PathBuf> {
        if fs::symlink_metadata(&self.0)?.is_dir() {
            return Ok(self.path(name));
        }
        Err(io::ErrorKind::NotADirectory.into())
    }

    pub fn open_dir(&self, name: &[u8]) -> io::Result<Dir> {
        let path = self.path(name);
        if fs::symlink_metadata(&path)?.is_dir() {
            return Ok(Dir(path));
        }
        Err(io::ErrorKind::NotADirectory.into())
    }

    pub fn list(&self) -> io::Result<Listing> {
        let mut listing = Listing::default();
        for entry in fs::read_dir(&self.0)? {
            let name = entry?.file_name();
            match name_from_os(&name) {
                Some(name) => listing.names.push(name),
                None => listing
                    .unusable
                    .push(name.to_string_lossy().into_owned().into_bytes()),
            }
        }
        Ok(listing)
    }

    /// `None` when nothing has this name.
    pub fn meta(&self, name: &[u8]) -> io::Result<Option<Meta>> {
        match fs::symlink_metadata(self.path(name)) {
            Ok(meta) => Ok(Some(meta_of(&meta))),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub fn own_meta(&self) -> io::Result<Meta> {
        Ok(meta_of(&fs::symlink_metadata(&self.0)?))
    }

    pub fn meta_of_file(file: &File) -> io::Result<Meta> {
        Ok(meta_of(&file.metadata()?))
    }

    pub fn open_file(&self, name: &[u8]) -> io::Result<File> {
        let path = self.path(name);
        if fs::symlink_metadata(&path)?.is_file() {
            return File::open(path);
        }
        Err(io::ErrorKind::NotADirectory.into())
    }

    pub fn read_link(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        let target = fs::read_link(self.path(name))?.into_os_string();
        name_from_os(&target).ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    /// Creates a new file. `bits` have a meaning only on Unix.
    pub fn create_file(&self, name: &[u8], bits: u16) -> io::Result<File> {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, bits.into());
        #[cfg(not(unix))]
        let _ = bits;
        options.open(self.checked(name)?)
    }

    #[cfg(windows)]
    pub fn create_link(&self, name: &[u8], target: &[u8], directory: bool) -> io::Result<()> {
        use std::os::windows::fs::{symlink_dir, symlink_file};
        let (target, link) = (name_to_os(target), self.checked(name)?);
        if directory {
            symlink_dir(target, link)
        } else {
            symlink_file(target, link)
        }
    }

    #[cfg(not(windows))]
    pub fn create_link(&self, name: &[u8], target: &[u8], _directory: bool) -> io::Result<()> {
        std::os::unix::fs::symlink(name_to_os(target), self.checked(name)?)
    }

    pub fn create_dir(&self, name: &[u8]) -> io::Result<()> {
        fs::create_dir(self.checked(name)?)
    }

    /// Removes a file or a link. Windows removes a directory link like a directory.
    pub fn remove_file(&self, name: &[u8]) -> io::Result<()> {
        let path = self.checked(name)?;
        match self.meta(name)?.map(|meta| meta.kind) {
            Some(Kind::Link { directory: true }) => fs::remove_dir(path),
            _ => fs::remove_file(path),
        }
    }

    pub fn remove_dir(&self, name: &[u8]) -> io::Result<()> {
        let path = self.checked(name)?;
        if fs::symlink_metadata(&path)?.is_dir() {
            return fs::remove_dir(path);
        }
        Err(io::ErrorKind::NotADirectory.into())
    }

    pub fn set_own_bits(&self, bits: u16) -> io::Result<()> {
        set_bits(bits, |permissions| {
            fs::set_permissions(&self.0, permissions)
        })
    }

    pub fn set_file_bits(file: &File, bits: u16) -> io::Result<()> {
        set_bits(bits, |permissions| file.set_permissions(permissions))
    }

    /// Exchanges two names atomically. std has no call for it.
    pub fn swap(&self, _name: &[u8], _to: &Dir, _other: &[u8]) -> io::Result<bool> {
        Ok(false)
    }

    pub fn rename_over(&self, name: &[u8], to: &Dir, other: &[u8]) -> io::Result<()> {
        fs::rename(self.checked(name)?, to.checked(other)?)
    }

    /// Renames to a name that must be free, else fails with `AlreadyExists`.
    pub fn move_to_free(&self, name: &[u8], to: &Dir, free: &[u8]) -> io::Result<()> {
        let (from, target) = (self.checked(name)?, to.checked(free)?);
        let is_file = fs::symlink_metadata(&from)?.is_file();
        match is_file.then(|| fs::hard_link(&from, &target)) {
            Some(Ok(())) => fs::remove_file(from),
            Some(Err(err)) if err.kind() == io::ErrorKind::AlreadyExists => Err(err),
            _ if to.meta(free)?.is_some() => Err(io::ErrorKind::AlreadyExists.into()),
            _ => fs::rename(from, target),
        }
    }
}

/// Plays a case-insensitive file system below a directory named `fold-case`: a name finds the
/// entry that differs only in case.
#[cfg(test)]
fn entry_in_other_case(dir: &Path, name: &[u8]) -> Option<PathBuf> {
    if !dir.components().any(|part| part.as_os_str() == "fold-case") {
        return None;
    }
    let mut entries = fs::read_dir(dir).ok()?.flatten();
    let entry = entries.find(|entry| {
        name_from_os(&entry.file_name()).is_some_and(|entry| entry.eq_ignore_ascii_case(name))
    });
    entry.map(|entry| entry.path())
}

#[cfg(unix)]
fn set_bits(bits: u16, set: impl FnOnce(fs::Permissions) -> io::Result<()>) -> io::Result<()> {
    set(std::os::unix::fs::PermissionsExt::from_mode(bits.into()))
}

#[cfg(not(unix))]
fn set_bits(_bits: u16, _set: impl FnOnce(fs::Permissions) -> io::Result<()>) -> io::Result<()> {
    Ok(())
}

fn meta_of(meta: &fs::Metadata) -> Meta {
    let file_type = meta.file_type();
    let kind = if file_type.is_symlink() {
        Kind::Link {
            directory: is_directory_link(&file_type),
        }
    } else if file_type.is_dir() {
        Kind::Directory
    } else if file_type.is_file() {
        Kind::File
    } else {
        Kind::Special
    };
    Meta {
        kind,
        stat: stat_of(meta),
    }
}

#[cfg(windows)]
fn is_directory_link(file_type: &fs::FileType) -> bool {
    std::os::windows::fs::FileTypeExt::is_symlink_dir(file_type)
}

#[cfg(not(windows))]
fn is_directory_link(_file_type: &fs::FileType) -> bool {
    false
}

#[cfg(windows)]
fn stat_of(meta: &fs::Metadata) -> Stat {
    use std::os::windows::fs::MetadataExt;
    // 100 nanosecond steps since 1601; only their order and equality matter with `Time::now`.
    const TO_1970_SECONDS: i64 = 11_644_473_600;
    const READ_ONLY: u32 = 1;
    let time = |ticks: u64| Time {
        seconds: (ticks / 10_000_000) as i64 - TO_1970_SECONDS,
        nanos: (ticks % 10_000_000) as u32 * 100,
    };
    Stat {
        size: meta.file_size(),
        modified: time(meta.last_write_time()),
        changed: time(meta.creation_time()),
        inode: 0,
        // The other attributes change without a change of the file.
        mode: meta.file_attributes() & READ_ONLY,
    }
}

#[cfg(not(windows))]
fn stat_of(meta: &fs::Metadata) -> Stat {
    use std::os::unix::fs::MetadataExt;
    let time = |seconds: i64, nanos: i64| Time {
        seconds,
        nanos: nanos as u32,
    };
    Stat {
        size: meta.size(),
        modified: time(meta.mtime(), meta.mtime_nsec()),
        changed: time(meta.ctime(), meta.ctime_nsec()),
        inode: meta.ino(),
        mode: meta.mode(),
    }
}
