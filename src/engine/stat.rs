//! The stat data that tells whether a file changed.

use std::time::{SystemTime, UNIX_EPOCH};

/// A write this close to a scan can leave the same stat data, so the scan's hash is not reused.
const UNSETTLED_SECONDS: i64 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Time {
    pub seconds: i64,
    pub nanos: u32,
}

impl Time {
    pub fn now() -> Time {
        Time::from(SystemTime::now())
    }
}

impl From<SystemTime> for Time {
    fn from(time: SystemTime) -> Time {
        match time.duration_since(UNIX_EPOCH) {
            Ok(after) => Time {
                seconds: after.as_secs() as i64,
                nanos: after.subsec_nanos(),
            },
            Err(before) => Time {
                seconds: -(before.duration().as_secs() as i64) - 1,
                nanos: 0,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stat {
    pub size: u64,
    pub modified: Time,
    /// `ctime` on Unix, the creation time on Windows.
    pub changed: Time,
    /// 0 on Windows.
    pub inode: u64,
    /// `st_mode` on Unix, the read-only attribute on Windows.
    pub mode: u32,
}

impl Stat {
    /// False when a write just after a scan that began at `scan` could keep this stat data. A
    /// time in the future counts as unsettled too: the clock of a file server can run ahead.
    pub fn is_settled(&self, scan: Time) -> bool {
        self.modified.max(self.changed).seconds < scan.seconds - UNSETTLED_SECONDS
    }

    /// Whether both describe the same unchanged file. Unlike `==` it holds across a rename,
    /// which updates `ctime`.
    pub fn is_same_file(&self, other: &Stat) -> bool {
        (self.size, self.modified, self.inode, self.mode)
            == (other.size, other.modified, other.inode, other.mode)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(modified: i64, changed: i64) -> Stat {
        let time = |seconds| Time { seconds, nanos: 5 };
        Stat {
            modified: time(modified),
            changed: time(changed),
            ..Stat::default()
        }
    }

    #[test]
    fn recent_and_future_times_are_unsettled() {
        let scan = Time {
            seconds: 100,
            nanos: 0,
        };
        assert!(at(97, 97).is_settled(scan));
        for (modified, changed) in [(98, 98), (99, 1), (1, 99), (100, 100), (500, 1)] {
            assert!(
                !at(modified, changed).is_settled(scan),
                "{modified} {changed}"
            );
        }
    }

    #[test]
    fn times_before_1970_keep_their_order() {
        let old = Time::from(UNIX_EPOCH - std::time::Duration::from_millis(1500));
        assert!(old < Time::from(UNIX_EPOCH));
        assert_eq!(old.seconds, -2);
    }
}
