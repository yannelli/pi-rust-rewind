//! A pack's sorted index and optional negative lookup filter. The footer points back
//! to the index, so a writer never needs to seek back over the payloads.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};

use super::{ObjectId, SMALL};

pub(super) const MAGIC: &[u8; 8] = b"RWPCK001";
pub(super) const MAX_ENTRIES: usize = 65_536;
pub(super) const MAX_PAYLOAD: u32 = 64 * 1024 * 1024;
const FOOTER: u64 = 36;
const WIDTH: usize = 49;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Raw,
    Compressed,
    Recipe,
}

#[derive(Clone, Copy)]
pub(super) struct Entry {
    pub id: ObjectId,
    pub offset: u32,
    pub stored: u32,
    pub size: u64,
    pub kind: Kind,
    pub checked: bool,
    pub damaged: bool,
}

impl Entry {
    fn encode(&self, output: &mut Vec<u8>) {
        output.extend(self.id.as_bytes());
        output.extend(self.offset.to_le_bytes());
        output.extend(self.stored.to_le_bytes());
        output.extend(self.size.to_le_bytes());
        output.push(self.kind as u8);
    }

    fn decode(bytes: &[u8; WIDTH], end: u64) -> io::Result<Self> {
        let id = ObjectId::from_bytes(bytes[..32].try_into().unwrap());
        let offset = u32::from_le_bytes(bytes[32..36].try_into().unwrap());
        let stored = u32::from_le_bytes(bytes[36..40].try_into().unwrap());
        let size = u64::from_le_bytes(bytes[40..48].try_into().unwrap());
        if offset < MAGIC.len() as u32 || u64::from(offset) + u64::from(stored) > end {
            return Err(damaged());
        }
        let kind = match bytes[48] {
            0 if size <= SMALL && size == u64::from(stored) => Kind::Raw,
            1 if size <= SMALL && size > u64::from(stored) => Kind::Compressed,
            2 if size > SMALL && (64..=MAX_PAYLOAD).contains(&stored) && stored % 32 == 0 => {
                Kind::Recipe
            }
            _ => return Err(damaged()),
        };
        Ok(Self {
            id,
            offset,
            stored,
            size,
            kind,
            checked: false,
            damaged: false,
        })
    }
}

pub(super) fn damaged() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "damaged object pack")
}

pub(super) fn unavailable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::UnexpectedEof | io::ErrorKind::InvalidData
    )
}

fn filter_size(count: usize) -> usize {
    if count < 64 { 0 } else { count * 2 }
}

// Content IDs already supply independent, uniformly distributed hash words.
fn bits(id: &ObjectId, len: usize) -> impl Iterator<Item = (usize, u8)> {
    id.as_bytes().as_chunks::<4>().0.iter().map(move |word| {
        let bit = u32::from_le_bytes(*word) as usize % (len * 8);
        (bit / 8, 1 << (bit % 8))
    })
}

pub(super) struct Index {
    pub count: usize,
    end: u64,
    hash: ObjectId,
    pub filter: Vec<u8>,
}

impl Index {
    pub fn write(out: &mut dyn Write, entries: &[Entry], end: u32) -> io::Result<Self> {
        let mut bytes = Vec::with_capacity(entries.len() * WIDTH);
        let mut filter = vec![0; filter_size(entries.len())];
        for entry in entries {
            entry.encode(&mut bytes);
            if !filter.is_empty() {
                for (at, mask) in bits(&entry.id, filter.len()) {
                    filter[at] |= mask;
                }
            }
        }
        if !filter.is_empty() {
            out.write_all(&filter)?;
            out.write_all(ObjectId::of(&filter).as_bytes())?;
        }
        let hash = ObjectId::of(&bytes);
        out.write_all(&bytes)?;
        out.write_all(&(entries.len() as u32).to_le_bytes())?;
        out.write_all(hash.as_bytes())?;
        Ok(Self {
            count: entries.len(),
            end: end.into(),
            hash,
            filter,
        })
    }

    /// Only the filter and footer on open. Don't read a large workspace's index
    /// just to look up an unrelated object.
    pub fn open(file: &mut File, len: u64, budget: usize) -> io::Result<Self> {
        let mut magic = [0; MAGIC.len()];
        file.read_exact(&mut magic)?;
        if &magic != MAGIC || len < FOOTER {
            return Err(damaged());
        }
        file.seek(SeekFrom::Start(len - FOOTER))?;
        let mut footer = [0; FOOTER as usize];
        file.read_exact(&mut footer)?;
        let count = u32::from_le_bytes(footer[..4].try_into().unwrap()) as usize;
        let hash = ObjectId::from_bytes(footer[4..].try_into().unwrap());
        if !(1..=MAX_ENTRIES).contains(&count) {
            return Err(damaged());
        }
        let filter_len = filter_size(count);
        let before = if filter_len == 0 { 0 } else { filter_len + 32 };
        let end = len
            .checked_sub(FOOTER + (count * WIDTH + before) as u64)
            .ok_or_else(damaged)?;
        if !(MAGIC.len() as u64..=u64::from(MAX_PAYLOAD) + MAGIC.len() as u64).contains(&end) {
            return Err(damaged());
        }
        let mut filter = Vec::new();
        if filter_len > 0 && filter_len <= budget {
            file.seek(SeekFrom::Start(end))?;
            filter.resize(filter_len, 0);
            file.read_exact(&mut filter)?;
            let mut checksum = [0; 32];
            file.read_exact(&mut checksum)?;
            if ObjectId::of(&filter).as_bytes() != &checksum {
                filter = Vec::new();
            }
        }
        Ok(Self {
            count,
            end,
            hash,
            filter,
        })
    }

    pub fn might_contain(&self, id: &ObjectId) -> bool {
        self.filter.is_empty()
            || bits(id, self.filter.len()).all(|(at, mask)| self.filter[at] & mask != 0)
    }

    pub fn read(file: &mut File) -> io::Result<Vec<Entry>> {
        Self::open(file, file.metadata()?.len(), 0)?.entries(file)
    }

    pub fn entries(&self, file: &mut File) -> io::Result<Vec<Entry>> {
        let mut bytes = vec![0; self.count * WIDTH];
        file.seek(SeekFrom::End(-((bytes.len() as i64) + FOOTER as i64)))?;
        file.read_exact(&mut bytes)?;
        if ObjectId::of(&bytes) != self.hash {
            return Err(damaged());
        }
        let mut entries: Vec<Entry> = Vec::with_capacity(self.count);
        for raw in bytes.as_chunks::<WIDTH>().0 {
            let entry = Entry::decode(raw, self.end)?;
            if entries.last().is_some_and(|prev| prev.id >= entry.id) {
                return Err(damaged());
            }
            entries.push(entry);
        }
        Ok(entries)
    }
}
