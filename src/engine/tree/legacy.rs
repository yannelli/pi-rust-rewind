//! Version 1 stores each directory's entries in full, including names and object ids.

use std::sync::Arc;

use super::{DirRecord, Item, ObjectId, Record, RelPath, Stat, Tree};
use crate::engine::codec::{Reader, Writer};
use crate::engine::path::{is_dot_git, is_valid_name};
use crate::engine::stat::Time;

pub(super) const MAGIC: &[u8] = b"pi-rewind scan 1\n";

pub(super) fn encode(records: &[Record], out: &mut Writer) {
    for record in records {
        out.bytes(&record.name);
        record.item.encode(out);
        out.u8(u8::from(record.settled));
        out.u64(record.stat.size);
        out.u64(record.stat.inode);
        out.u32(record.stat.mode);
        for time in [record.stat.modified, record.stat.changed] {
            out.u64(time.seconds as u64);
            out.u32(time.nanos);
        }
    }
}

pub(super) fn decode(mut input: Reader<'_>) -> Option<Tree> {
    let mut tree = Tree::default();
    while !input.is_empty() {
        let path = RelPath::parse(input.bytes()?)?;
        let node = ObjectId::from_bytes(input.array()?);
        let count = input.u32()? as usize;
        // Even a one-byte uncovered name takes 53 bytes with its tag and stat data.
        if count > input.0.len() / 53 || tree.dirs.contains_key(&path) {
            return None;
        }
        let mut records = Vec::<Record>::new();
        for _ in 0..count {
            let name = input.bytes()?;
            let item = Item::decode(&mut input)?;
            if !is_valid_name(name)
                || (is_dot_git(name) && !matches!(item, Item::Uncovered(_)))
                || records.last().is_some_and(|r| r.name.as_slice() >= name)
            {
                return None;
            }
            let settled = match input.u8()? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let stat = Stat {
                size: input.u64()?,
                inode: input.u64()?,
                mode: input.u32()?,
                modified: time(&mut input)?,
                changed: time(&mut input)?,
            };
            records.push(Record {
                name: name.to_vec(),
                item,
                stat,
                settled,
            });
        }
        tree.dirs
            .insert(path, Arc::new(DirRecord { node, records }));
    }
    Some(tree)
}

fn time(input: &mut Reader<'_>) -> Option<Time> {
    let seconds = input.u64()? as i64;
    let nanos = input.u32()?;
    (nanos < 1_000_000_000).then_some(Time { seconds, nanos })
}
