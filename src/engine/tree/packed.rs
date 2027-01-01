//! Each directory starts from a zero stat. A byte selects the fields that changed since
//! the preceding entry. XOR deltas keep every bit, including pre-epoch timestamps.

use super::{Record, Stat};
use crate::engine::codec::{Reader, Writer};
use crate::engine::stat::Time;

const SETTLED: u8 = 1;
const SIZE: u8 = 2;
const INODE: u8 = 4;
const MODE: u8 = 8;
const MODIFIED: u8 = 16;
const CHANGED: u8 = 32;
const SAME_TIME: u8 = 64;

fn next_inode(inode: u64) -> u64 {
    // Windows reports zero. A batch of new files often gets consecutive inodes on Unix.
    if inode == 0 { 0 } else { inode.wrapping_add(1) }
}

fn flags(previous: Stat, stat: Stat, settled: bool) -> u8 {
    let mut bits = if settled { SETTLED } else { 0 };
    if stat.size != previous.size {
        bits |= SIZE;
    }
    if stat.inode != next_inode(previous.inode) {
        bits |= INODE;
    }
    if stat.mode != previous.mode {
        bits |= MODE;
    }
    if stat.modified != previous.modified {
        bits |= MODIFIED;
    }
    if stat.changed != previous.changed {
        bits |= if stat.changed == stat.modified {
            SAME_TIME
        } else {
            CHANGED
        };
    }
    bits
}

pub(super) fn encode(records: &[Record], out: &mut Writer) {
    let mut previous = Stat::default();
    for record in records {
        let stat = record.stat;
        let bits = flags(previous, stat, record.settled);
        out.u8(bits);
        if bits & SIZE != 0 {
            put(out, stat.size ^ previous.size);
        }
        if bits & INODE != 0 {
            put(out, stat.inode ^ previous.inode);
        }
        if bits & MODE != 0 {
            put(out, u64::from(stat.mode ^ previous.mode));
        }
        if bits & MODIFIED != 0 {
            put_time(out, previous.modified, stat.modified);
        }
        if bits & CHANGED != 0 {
            put_time(out, previous.changed, stat.changed);
        }
        previous = stat;
    }
}

pub(super) fn decode(input: &mut Reader<'_>, previous: Stat) -> Option<(Stat, bool)> {
    let bits = input.u8()?;
    let settled = bits & SETTLED != 0;
    let mut stat = previous;
    if bits & SIZE != 0 {
        stat.size ^= get(input)?;
    }
    stat.inode = if bits & INODE != 0 {
        previous.inode ^ get(input)?
    } else {
        next_inode(previous.inode)
    };
    if bits & MODE != 0 {
        stat.mode ^= u32::try_from(get(input)?).ok()?;
    }
    if bits & MODIFIED != 0 {
        stat.modified = get_time(input, previous.modified)?;
    }
    if bits & CHANGED != 0 {
        stat.changed = get_time(input, previous.changed)?;
    } else if bits & SAME_TIME != 0 {
        stat.changed = stat.modified;
    }
    (flags(previous, stat, settled) == bits).then_some((stat, settled))
}

fn put_time(out: &mut Writer, previous: Time, time: Time) {
    let seconds = (time.seconds ^ previous.seconds) as u64;
    let nanos = time.nanos ^ previous.nanos;
    put(out, u64::from(nanos) << 1 | u64::from(seconds != 0));
    if seconds != 0 {
        put(out, seconds);
    }
}

fn get_time(input: &mut Reader<'_>, mut time: Time) -> Option<Time> {
    let delta = get(input)?;
    time.nanos ^= u32::try_from(delta >> 1).ok()?;
    if delta & 1 != 0 {
        let seconds = get(input)?;
        if seconds == 0 {
            return None;
        }
        time.seconds ^= seconds as i64;
    }
    (time.nanos < 1_000_000_000).then_some(time)
}

fn put(out: &mut Writer, mut value: u64) {
    while value >= 128 {
        out.u8(value as u8 | 0x80);
        value >>= 7;
    }
    out.u8(value as u8);
}

fn get(input: &mut Reader<'_>) -> Option<u64> {
    let mut value = 0;
    for shift in (0..64).step_by(7) {
        let byte = input.u8()?;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte < 128 {
            return (shift == 0 || byte != 0).then_some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::node::{Item, Reason};

    #[test]
    fn every_field_survives_extreme_deltas() {
        let extreme = Stat {
            size: u64::MAX,
            inode: u64::MAX,
            mode: u32::MAX,
            modified: Time {
                seconds: i64::MIN,
                nanos: 999_999_999,
            },
            changed: Time {
                seconds: i64::MAX,
                nanos: 1,
            },
        };
        let records: Vec<_> = [
            extreme,
            Stat {
                inode: 0,
                changed: extreme.modified,
                ..extreme
            },
            Stat {
                inode: 1,
                modified: extreme.changed,
                changed: extreme.modified,
                ..extreme
            },
            Stat {
                inode: 2,
                ..extreme
            },
            Stat {
                size: 127,
                inode: 1,
                ..Stat::default()
            },
            Stat {
                size: 128,
                inode: 1,
                ..Stat::default()
            },
            Stat::default(),
        ]
        .into_iter()
        .enumerate()
        .map(|(at, stat)| Record {
            name: vec![at as u8],
            item: Item::Uncovered(Reason::Excluded),
            stat,
            settled: at % 2 == 0,
        })
        .collect();
        let mut out = Writer::default();
        encode(&records, &mut out);
        let mut input = Reader(&out.0);
        let mut previous = Stat::default();
        for record in records {
            assert_eq!(
                decode(&mut input, previous),
                Some((record.stat, record.settled))
            );
            previous = record.stat;
        }
        assert!(input.is_empty());
    }

    #[test]
    fn rejects_unknown_flags_overflow_and_noncanonical_deltas() {
        let reject = |bytes: &[u8]| {
            assert_eq!(
                decode(&mut Reader(bytes), Stat::default()),
                None,
                "{bytes:?}"
            );
        };
        for bytes in [
            &[0x80][..],
            &[CHANGED | SAME_TIME, 2],
            &[SIZE, 0],
            &[SIZE, 0x80],
            &[SIZE, 0x81, 0],
            &[MODIFIED, 1, 0],
            &[MODIFIED, 1],
            &[SIZE, 255, 255, 255, 255, 255, 255, 255, 255, 255, 2],
        ] {
            reject(bytes);
        }
        for (bits, value) in [
            (MODE, 1 << 32),
            (CHANGED, 2_000_000_000),
            (MODIFIED, u64::MAX),
        ] {
            let mut out = Writer(vec![bits]);
            put(&mut out, value);
            reject(&out.0);
        }
    }
}
