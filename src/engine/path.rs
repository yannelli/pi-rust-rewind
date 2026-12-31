//! Names and paths below the workspace, as bytes. On Unix a name is any bytes; on Windows only
//! names that are valid Unicode are used.

use std::borrow::Cow;
use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub type Name = Vec<u8>;

/// Names joined by `/`. The workspace itself is the empty path.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(Vec<u8>);

/// Whether `name` is one path component that stays in its directory on every system.
pub fn is_valid_name(name: &[u8]) -> bool {
    let separator = |byte: &u8| *byte == b'/' || *byte == 0 || (cfg!(windows) && *byte == b'\\');
    !name.is_empty() && name != b"." && name != b".." && !name.iter().any(separator)
}

/// `.git` in any case, because Windows and macOS usually open `.GIT` as `.git`.
pub fn is_dot_git(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".git")
}

#[cfg(unix)]
pub fn name_from_os(name: &OsStr) -> Option<Name> {
    use std::os::unix::ffi::OsStrExt;
    Some(name.as_bytes().to_vec())
}

#[cfg(not(unix))]
pub fn name_from_os(name: &OsStr) -> Option<Name> {
    name.to_str().map(|name| name.as_bytes().to_vec())
}

#[cfg(unix)]
pub fn name_to_os(name: &[u8]) -> Cow<'_, OsStr> {
    use std::os::unix::ffi::OsStrExt;
    Cow::Borrowed(OsStr::from_bytes(name))
}

#[cfg(not(unix))]
pub fn name_to_os(name: &[u8]) -> Cow<'_, OsStr> {
    match String::from_utf8_lossy(name) {
        Cow::Borrowed(name) => Cow::Borrowed(OsStr::new(name)),
        Cow::Owned(name) => Cow::Owned(name.into()),
    }
}

impl RelPath {
    /// `None` when a component could leave the workspace.
    pub fn parse(path: &[u8]) -> Option<RelPath> {
        let valid = path.is_empty() || path.split(|byte| *byte == b'/').all(is_valid_name);
        valid.then(|| RelPath(path.to_vec()))
    }

    /// The part of `path` below `base`; `None` when it is not below it.
    pub fn below(base: &Path, path: &Path) -> Option<RelPath> {
        let mut rel = RelPath::default();
        for part in path.strip_prefix(base).ok()?.components() {
            rel = rel.join(&name_from_os(part.as_os_str())?);
        }
        (!rel.is_root()).then_some(rel)
    }

    pub fn is_root(&self) -> bool {
        self.0.is_empty()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    pub fn join(&self, name: &[u8]) -> RelPath {
        let mut path = Vec::with_capacity(self.0.len() + name.len() + 1);
        path.extend_from_slice(&self.0);
        if !path.is_empty() {
            path.push(b'/');
        }
        path.extend_from_slice(name);
        RelPath(path)
    }

    pub fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.0
            .split(|byte| *byte == b'/')
            .filter(|name| !name.is_empty())
    }

    pub fn depth(&self) -> usize {
        self.names().count()
    }

    /// The parent directory and the last name; the root has none.
    pub fn split(&self) -> Option<(RelPath, &[u8])> {
        let (parent, name) = self.split_bytes()?;
        Some((RelPath(parent.to_vec()), name))
    }

    pub(super) fn split_bytes(&self) -> Option<(&[u8], &[u8])> {
        if self.is_root() {
            return None;
        }
        match self.0.iter().rposition(|byte| *byte == b'/') {
            Some(at) => Some((&self.0[..at], &self.0[at + 1..])),
            None => Some((&[], &self.0)),
        }
    }

    /// This path and each directory above it, up to and without the root.
    pub fn with_parents(&self) -> impl Iterator<Item = RelPath> + '_ {
        let ends = self.0.iter().enumerate().filter(|(_, byte)| **byte == b'/');
        let ends = ends.map(|(at, _)| at).chain([self.0.len()]);
        ends.filter(|end| *end > 0)
            .map(|end| RelPath(self.0[..end].to_vec()))
    }

    pub fn to_os(&self) -> PathBuf {
        self.names().map(name_to_os).collect()
    }
}

/// For people: bytes that are not UTF-8 show as `�`.
impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&String::from_utf8_lossy(&self.0))
    }
}

/// For files: `%XX` for `%` and for each byte that is not UTF-8, so every path survives JSON.
impl Serialize for RelPath {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut text = String::with_capacity(self.0.len());
        for chunk in self.0.utf8_chunks() {
            text.push_str(&chunk.valid().replace('%', "%25"));
            for byte in chunk.invalid() {
                text.push_str(&format!("%{byte:02X}"));
            }
        }
        serializer.serialize_str(&text)
    }
}

impl<'de> Deserialize<'de> for RelPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<RelPath, D::Error> {
        let text = String::deserialize(deserializer)?;
        unescape(text.as_bytes())
            .and_then(|path| RelPath::parse(&path))
            .ok_or_else(|| serde::de::Error::custom("not a path below the workspace"))
    }
}

fn unescape(text: &[u8]) -> Option<Vec<u8>> {
    let mut path = Vec::with_capacity(text.len());
    let mut rest = text;
    while let Some((byte, after)) = rest.split_first() {
        rest = after;
        if *byte != b'%' {
            path.push(*byte);
            continue;
        }
        let (code, after) = rest.split_at_checked(2)?;
        path.push(u8::from_str_radix(std::str::from_utf8(code).ok()?, 16).ok()?);
        rest = after;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_with_any_bytes_survive_json() {
        for bytes in [
            &b"a/b.txt"[..],
            b"100%/x\ny",
            b"caf\xe9/\xff\xfe",
            "ü/日本".as_bytes(),
            b"",
        ] {
            let path = RelPath::parse(bytes).unwrap();
            let json = serde_json::to_string(&path).unwrap();
            assert_eq!(
                serde_json::from_str::<RelPath>(&json).unwrap(),
                path,
                "{json}"
            );
        }
    }

    #[test]
    fn paths_that_leave_the_workspace_do_not_parse() {
        for bad in [
            &b"../x"[..],
            b"a/../b",
            b"/etc",
            b"a//b",
            b"a/.",
            b"a\0b",
            b"a/",
        ] {
            assert_eq!(RelPath::parse(bad), None, "{bad:?}");
        }
        assert!(serde_json::from_str::<RelPath>("\"a%2F..%2Fb\"").is_err());
        assert!(serde_json::from_str::<RelPath>("\"a%2\"").is_err());
    }

    #[test]
    fn splits_joins_and_walks_up() {
        let path = RelPath::parse(b"a/b/c").unwrap();
        let (parent, name) = path.split().unwrap();
        assert_eq!((parent.to_string().as_str(), name), ("a/b", &b"c"[..]));
        assert_eq!(parent.join(name), path);
        let up: Vec<String> = path.with_parents().map(|p| p.to_string()).collect();
        assert_eq!(up, ["a", "a/b", "a/b/c"]);
        assert_eq!(RelPath::default().with_parents().count(), 0);
        assert_eq!((path.depth(), RelPath::default().depth()), (3, 0));
    }

    #[test]
    fn finds_the_part_below_a_directory() {
        let base = Path::new("/work/app");
        let below = RelPath::below(base, Path::new("/work/app/.pi/agent"));
        assert_eq!(below, RelPath::parse(b".pi/agent"));
        assert_eq!(RelPath::below(base, base), None);
        assert_eq!(RelPath::below(base, Path::new("/work/apple")), None);
    }
}
