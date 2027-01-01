//! Directory handles on Unix: every call is relative to an open descriptor (`openat`,
//! `renameat`), so a directory that becomes a symlink cannot redirect it.

use std::fs::File;
use std::io;
use std::os::fd::OwnedFd;
use std::path::Path;

use rustix::fs::{AtFlags, CWD, FileType, Mode, OFlags};
use rustix::io::Errno;

use super::{Kind, Listing, Meta};
use crate::engine::path::Name;
use crate::engine::stat::{Stat, Time};

pub struct Dir(OwnedFd);

const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::CLOEXEC);

fn no_follow(err: Errno) -> io::Error {
    match err {
        Errno::LOOP => io::ErrorKind::NotADirectory.into(),
        err => err.into(),
    }
}

impl Dir {
    pub fn open(path: &Path) -> io::Result<Dir> {
        Ok(Dir(rustix::fs::openat(
            CWD,
            path,
            DIRECTORY,
            Mode::empty(),
        )?))
    }

    pub fn try_clone(&self) -> io::Result<Dir> {
        self.0.try_clone().map(Dir)
    }

    pub fn open_dir(&self, name: &[u8]) -> io::Result<Dir> {
        let flags = DIRECTORY | OFlags::NOFOLLOW;
        rustix::fs::openat(&self.0, name, flags, Mode::empty())
            .map(Dir)
            .map_err(no_follow)
    }

    pub fn list(&self) -> io::Result<Listing> {
        let mut names: Vec<Name> = Vec::new();
        for entry in rustix::fs::Dir::read_from(&self.0)? {
            let entry = entry?;
            let name = entry.file_name().to_bytes();
            if name != b"." && name != b".." {
                names.push(name.to_vec());
            }
        }
        Ok(Listing {
            names,
            unusable: Vec::new(),
        })
    }

    /// Keep the NUL terminators so a scan can sort slices without allocating per name.
    #[cfg(target_os = "linux")]
    pub(in crate::engine) fn list_packed(&self) -> io::Result<Vec<u8>> {
        // A cloned descriptor would share its directory offset with later listings.
        let dir = self.open_dir(b".")?;
        let mut buffer = [std::mem::MaybeUninit::uninit(); 8192];
        let mut entries = rustix::fs::RawDir::new(&dir.0, &mut buffer);
        let mut names = Vec::with_capacity(1024);
        while let Some(entry) = entries.next() {
            let entry = entry?;
            let name = entry.file_name();
            if name != c"." && name != c".." {
                names.extend_from_slice(name.to_bytes_with_nul());
            }
        }
        Ok(names)
    }

    /// `None` when nothing has this name.
    pub fn meta(&self, name: &[u8]) -> io::Result<Option<Meta>> {
        match rustix::fs::statat(&self.0, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => Ok(Some(meta_of(&stat))),
            Err(Errno::NOENT) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub fn own_meta(&self) -> io::Result<Meta> {
        Ok(meta_of(&rustix::fs::fstat(&self.0)?))
    }

    pub fn meta_of_file(file: &File) -> io::Result<Meta> {
        Ok(meta_of(&rustix::fs::fstat(file)?))
    }

    /// Opens a file for reading. It never waits for the writer of a pipe.
    pub fn open_file(&self, name: &[u8]) -> io::Result<File> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        rustix::fs::openat(&self.0, name, flags, Mode::empty())
            .map(File::from)
            .map_err(no_follow)
    }

    pub fn read_link(&self, name: &[u8]) -> io::Result<Vec<u8>> {
        Ok(rustix::fs::readlinkat(&self.0, name, Vec::new())?.into_bytes())
    }

    /// Creates a new file. `bits` go through the umask.
    pub fn create_file(&self, name: &[u8], bits: u16) -> io::Result<File> {
        let flags =
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        Ok(rustix::fs::openat(&self.0, name, flags, mode(bits))?.into())
    }

    pub fn create_link(&self, name: &[u8], target: &[u8], _directory: bool) -> io::Result<()> {
        Ok(rustix::fs::symlinkat(target, &self.0, name)?)
    }

    pub fn create_dir(&self, name: &[u8]) -> io::Result<()> {
        Ok(rustix::fs::mkdirat(&self.0, name, mode(0o777))?)
    }

    pub fn remove_file(&self, name: &[u8]) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(&self.0, name, AtFlags::empty())?)
    }

    pub fn remove_dir(&self, name: &[u8]) -> io::Result<()> {
        Ok(rustix::fs::unlinkat(&self.0, name, AtFlags::REMOVEDIR)?)
    }

    /// Sets the permission bits of this directory and keeps its other mode bits.
    pub fn set_own_bits(&self, bits: u16) -> io::Result<()> {
        let old = rustix::fs::fstat(&self.0)?.st_mode;
        let special = Mode::from_raw_mode(old) - Mode::RWXU - Mode::RWXG - Mode::RWXO;
        Ok(rustix::fs::fchmod(&self.0, special | mode(bits))?)
    }

    pub fn set_file_bits(file: &File, bits: u16) -> io::Result<()> {
        Ok(rustix::fs::fchmod(file, mode(bits))?)
    }

    /// Exchanges two names atomically. False when the system or the file system cannot.
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    pub fn swap(&self, name: &[u8], to: &Dir, other: &[u8]) -> io::Result<bool> {
        use rustix::fs::{RenameFlags, renameat_with};
        match renameat_with(&self.0, name, &to.0, other, RenameFlags::EXCHANGE) {
            Ok(()) => Ok(true),
            Err(err) if is_unsupported(err) => Ok(false),
            Err(err) => Err(err.into()),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    pub fn swap(&self, _name: &[u8], _to: &Dir, _other: &[u8]) -> io::Result<bool> {
        Ok(false)
    }

    pub fn rename_over(&self, name: &[u8], to: &Dir, other: &[u8]) -> io::Result<()> {
        Ok(rustix::fs::renameat(&self.0, name, &to.0, other)?)
    }

    /// Renames to a name that must be free, else fails with `AlreadyExists`.
    #[cfg(any(target_os = "linux", target_os = "android", target_vendor = "apple"))]
    pub fn move_to_free(&self, name: &[u8], to: &Dir, free: &[u8]) -> io::Result<()> {
        use rustix::fs::{RenameFlags, renameat_with};
        match renameat_with(&self.0, name, &to.0, free, RenameFlags::NOREPLACE) {
            Err(err) if is_unsupported(err) => self.link_to_free(name, to, free),
            result => Ok(result?),
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android", target_vendor = "apple")))]
    pub fn move_to_free(&self, name: &[u8], to: &Dir, free: &[u8]) -> io::Result<()> {
        self.link_to_free(name, to, free)
    }

    /// A hard link fails when the name is taken. File systems without hard links get a check
    /// and a rename.
    fn link_to_free(&self, name: &[u8], to: &Dir, free: &[u8]) -> io::Result<()> {
        match rustix::fs::linkat(&self.0, name, &to.0, free, AtFlags::empty()) {
            Ok(()) => self.remove_file(name),
            Err(err @ (Errno::EXIST | Errno::NOENT | Errno::XDEV)) => Err(err.into()),
            Err(_) if to.meta(free)?.is_some() => Err(io::ErrorKind::AlreadyExists.into()),
            Err(_) => self.rename_over(name, to, free),
        }
    }
}

fn is_unsupported(err: Errno) -> bool {
    [Errno::INVAL, Errno::NOSYS, Errno::NOTSUP, Errno::OPNOTSUPP].contains(&err)
}

// The raw type differs between systems.
#[allow(clippy::useless_conversion)]
fn mode(bits: u16) -> Mode {
    Mode::from_bits_truncate(bits.into())
}

// The field types differ between systems.
#[allow(clippy::unnecessary_cast)]
fn meta_of(stat: &rustix::fs::Stat) -> Meta {
    let kind = match FileType::from_raw_mode(stat.st_mode) {
        FileType::RegularFile => Kind::File,
        FileType::Symlink => Kind::Link { directory: false },
        FileType::Directory => Kind::Directory,
        _ => Kind::Special,
    };
    let time = |seconds: i64, nanos: u32| Time { seconds, nanos };
    Meta {
        kind,
        stat: Stat {
            size: stat.st_size as u64,
            modified: time(stat.st_mtime as i64, stat.st_mtime_nsec as u32),
            changed: time(stat.st_ctime as i64, stat.st_ctime_nsec as u32),
            inode: stat.st_ino as u64,
            mode: stat.st_mode as u32,
        },
    }
}
