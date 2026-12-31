//! Directory nodes: what a snapshot records of one directory.

use serde::{Deserialize, Serialize};

use super::codec::{Reader, Writer};
use super::id::ObjectId;
use super::path::{Name, is_dot_git, is_valid_name};

const MAGIC: &[u8] = b"pi-rewind node 1\n";

/// The permission bits of a file or directory. Git trees know only whether a file is executable,
/// and Windows has no such bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    Bits(u16),
    Plain,
    Executable,
}

impl Mode {
    const PLAIN: u16 = 0xfffe;
    const EXECUTABLE: u16 = 0xffff;

    pub fn of(stat_mode: u32) -> Mode {
        if cfg!(unix) {
            Mode::Bits((stat_mode & 0o777) as u16)
        } else {
            Mode::Plain
        }
    }

    pub fn is_executable(self) -> bool {
        match self {
            Mode::Bits(bits) => bits & 0o111 != 0,
            Mode::Plain => false,
            Mode::Executable => true,
        }
    }

    /// Whether a file with one mode needs no change to get the other.
    pub fn agrees_with(self, other: Mode) -> bool {
        match (self, other) {
            (Mode::Bits(a), Mode::Bits(b)) => a == b,
            _ => cfg!(not(unix)) || self.is_executable() == other.is_executable(),
        }
    }

    fn encode(self) -> u16 {
        match self {
            Mode::Bits(bits) => bits,
            Mode::Plain => Mode::PLAIN,
            Mode::Executable => Mode::EXECUTABLE,
        }
    }

    fn decode(code: u16) -> Option<Mode> {
        match code {
            Mode::PLAIN => Some(Mode::Plain),
            Mode::EXECUTABLE => Some(Mode::Executable),
            bits if bits <= 0o777 => Some(Mode::Bits(bits)),
            _ => None,
        }
    }
}

/// Why a snapshot does not record a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// An ignore rule, a setting, or a path that is never recorded.
    Excluded,
    NestedRepository,
    TooLarge,
    Unreadable,
    /// A pipe, socket, or device.
    Special,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    File { id: ObjectId, mode: Mode },
    Link { id: ObjectId, directory: bool },
    Dir { id: ObjectId, mode: Mode },
    Uncovered(Reason),
}

impl Item {
    pub fn id(&self) -> Option<ObjectId> {
        match self {
            Item::File { id, .. } | Item::Link { id, .. } | Item::Dir { id, .. } => Some(*id),
            Item::Uncovered(_) => None,
        }
    }

    /// Whether a restore has nothing to do to turn one into the other.
    pub fn agrees_with(&self, other: &Item) -> bool {
        match (self, other) {
            (Item::File { id: a, mode: x }, Item::File { id: b, mode: y }) => {
                a == b && x.agrees_with(*y)
            }
            _ => self == other,
        }
    }

    pub fn encode(&self, out: &mut Writer) {
        let (tag, mode) = match self {
            Item::File { mode, .. } => (b'f', mode.encode()),
            Item::Link { directory, .. } => (b'l', u16::from(*directory)),
            Item::Dir { mode, .. } => (b'd', mode.encode()),
            Item::Uncovered(reason) => (b'u', *reason as u16),
        };
        out.u8(tag);
        out.u16(mode);
        if let Some(id) = self.id() {
            out.raw(id.as_bytes());
        }
    }

    pub fn decode(input: &mut Reader<'_>) -> Option<Item> {
        let (tag, code) = (input.u8()?, input.u16()?);
        if tag == b'u' {
            return Reason::decode(code).map(Item::Uncovered);
        }
        let id = ObjectId::from_bytes(input.array()?);
        match tag {
            b'f' => Mode::decode(code).map(|mode| Item::File { id, mode }),
            b'd' => Mode::decode(code).map(|mode| Item::Dir { id, mode }),
            b'l' if code <= 1 => Some(Item::Link {
                id,
                directory: code == 1,
            }),
            _ => None,
        }
    }
}

impl Reason {
    fn decode(code: u16) -> Option<Reason> {
        let all = [
            Reason::Excluded,
            Reason::NestedRepository,
            Reason::TooLarge,
            Reason::Unreadable,
            Reason::Special,
        ];
        all.into_iter().find(|reason| *reason as u16 == code)
    }
}

/// The content of one directory, sorted by name: covered entries, and the uncovered paths
/// directly below it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Node {
    entries: Vec<(Name, Item)>,
}

impl Node {
    /// Sorts the entries. `None` when a name is invalid, comes twice, or is a covered `.git`.
    pub fn new(mut entries: Vec<(Name, Item)>) -> Option<Node> {
        entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let node = Node { entries };
        node.is_valid().then_some(node)
    }

    fn is_valid(&self) -> bool {
        self.entries.windows(2).all(|pair| pair[0].0 < pair[1].0)
            && self.entries.iter().all(|(name, item)| {
                is_valid_name(name) && (matches!(item, Item::Uncovered(_)) || !is_dot_git(name))
            })
    }

    pub fn entries(&self) -> &[(Name, Item)] {
        &self.entries
    }

    pub fn encode(&self) -> Vec<u8> {
        encode(self.entries.iter().map(|(name, item)| (&name[..], *item)))
    }

    pub fn decode(bytes: &[u8]) -> Option<Node> {
        let mut input = Reader(bytes.strip_prefix(MAGIC)?);
        let mut entries = Vec::new();
        while !input.is_empty() {
            let name = input.bytes()?.to_vec();
            entries.push((name, Item::decode(&mut input)?));
        }
        let node = Node { entries };
        node.is_valid().then_some(node)
    }
}

/// The content of the node object for entries that are sorted by name.
pub fn encode<'a>(entries: impl Iterator<Item = (&'a [u8], Item)>) -> Vec<u8> {
    let mut out = Writer(MAGIC.to_vec());
    for (name, item) in entries {
        out.bytes(name);
        item.encode(&mut out);
    }
    out.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(content: &[u8], mode: Mode) -> Item {
        Item::File {
            id: ObjectId::of(content),
            mode,
        }
    }

    #[test]
    fn round_trips_every_kind() {
        let id = ObjectId::of(b"x");
        let entries = vec![
            (b"z\xff".to_vec(), file(b"1", Mode::Bits(0o640))),
            (b"exec".to_vec(), file(b"2", Mode::Executable)),
            (b"plain".to_vec(), file(b"2", Mode::Plain)),
            (
                b"a\nb".to_vec(),
                Item::Link {
                    id,
                    directory: true,
                },
            ),
            (
                b"dir".to_vec(),
                Item::Dir {
                    id,
                    mode: Mode::Bits(0o700),
                },
            ),
            (b".git".to_vec(), Item::Uncovered(Reason::Excluded)),
            (b"big".to_vec(), Item::Uncovered(Reason::TooLarge)),
            (b"pipe".to_vec(), Item::Uncovered(Reason::Special)),
        ];
        let node = Node::new(entries).unwrap();
        assert_eq!(Node::decode(&node.encode()), Some(node.clone()));
        assert!(node.entries().is_sorted_by(|a, b| a.0 < b.0));
    }

    #[test]
    fn rejects_names_that_are_not_safe_to_restore() {
        let item = file(b"1", Mode::Plain);
        for name in [&b".."[..], b".", b"", b"a/b", b"a\0", b".git", b".GIT"] {
            assert_eq!(Node::new(vec![(name.to_vec(), item)]), None, "{name:?}");
            let bytes = encode([(name, item)].into_iter());
            assert_eq!(Node::decode(&bytes), None, "{name:?}");
        }
        let twice = vec![(b"a".to_vec(), item), (b"a".to_vec(), item)];
        assert_eq!(Node::new(twice), None);
    }

    #[test]
    fn rejects_truncated_and_foreign_bytes() {
        let node = Node::new(vec![(b"a".to_vec(), file(b"1", Mode::Plain))]).unwrap();
        let bytes = node.encode();
        for len in MAGIC.len() + 1..bytes.len() {
            assert_eq!(Node::decode(&bytes[..len]), None, "{len}");
        }
        assert_eq!(Node::decode(b"hello"), None);
    }

    #[cfg(unix)]
    #[test]
    fn unknown_bits_compare_only_the_executable_flag() {
        assert!(Mode::Bits(0o600).agrees_with(Mode::Plain));
        assert!(Mode::Executable.agrees_with(Mode::Bits(0o755)));
        assert!(!Mode::Bits(0o644).agrees_with(Mode::Executable));
        assert!(!Mode::Bits(0o600).agrees_with(Mode::Bits(0o644)));
    }
}
