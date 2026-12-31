//! The second step of a scan: copies new and changed files to the store.

use std::io;

use super::{Scan, State, Visit, store_failed, uncovered};
use crate::engine::dir::{Dir, Kind, Meta};
use crate::engine::node::{Item, Mode, Reason};
use crate::engine::pool;
use crate::engine::store::CopyError;
use crate::engine::tree::Record;

/// Files that change during a copy are copied again this often.
const ATTEMPTS: usize = 3;
/// Files per job, so that one thread opens each directory only a few times.
const BATCH: usize = 16;

struct Batch {
    visit: usize,
    drafts: Vec<usize>,
}

impl Scan<'_> {
    pub(super) fn copy_files(&self, visits: &mut [Visit]) -> io::Result<()> {
        let mut batches = Vec::new();
        for (at, visit) in visits.iter().enumerate() {
            let drafts = visit.result.iter().flatten().enumerate();
            let new = drafts.filter(|(_, draft)| matches!(draft.state, State::Copy));
            let new: Vec<usize> = new.map(|(at, _)| at).collect();
            batches.extend(new.chunks(BATCH).map(|drafts| Batch {
                visit: at,
                drafts: drafts.to_vec(),
            }));
        }
        let copied = pool::map(&batches, |batch| {
            self.copy_batch(&visits[batch.visit], batch)
        });
        for (batch, states) in batches.iter().zip(copied) {
            if let Ok(drafts) = &mut visits[batch.visit].result {
                for (at, state) in batch.drafts.iter().zip(states?) {
                    drafts[*at].state = state;
                }
            }
        }
        Ok(())
    }

    fn copy_batch(&self, visit: &Visit, batch: &Batch) -> io::Result<Vec<State>> {
        let Ok(drafts) = &visit.result else {
            return Ok(Vec::new());
        };
        let dir = self.root.open_below(&visit.path);
        let mut buffer = Vec::new();
        let states = batch.drafts.iter().map(|at| match &dir {
            Ok(dir) => self.copy_file(dir, &drafts[*at].name, &mut buffer),
            Err(_) => Ok(uncovered(&drafts[*at].name, Reason::Unreadable)),
        });
        states.collect()
    }

    fn copy_file(&self, dir: &Dir, name: &[u8], buffer: &mut Vec<u8>) -> io::Result<State> {
        for _ in 0..ATTEMPTS {
            let (before, mut file) = match open_regular(dir, name) {
                Ok(opened) => opened,
                Err(_) => break,
            };
            if self.is_too_large(&before) {
                return Ok(uncovered(name, Reason::TooLarge));
            }
            let id = match self.store.put_file(&mut file, before.stat.size, buffer) {
                Ok(id) => id,
                Err(CopyError::Source(_)) => continue,
                Err(CopyError::Store(err)) => return Err(store_failed(err)),
            };
            let is_same = Dir::meta_of_file(&file).is_ok_and(|after| after == before)
                && dir.meta(name).is_ok_and(|now| now == Some(before));
            if is_same {
                return Ok(State::Done(Record {
                    name: name.to_vec(),
                    item: Item::File {
                        id,
                        mode: Mode::of(before.stat.mode),
                    },
                    stat: before.stat,
                    settled: before.stat.is_settled(self.started),
                }));
            }
        }
        Ok(uncovered(name, Reason::Unreadable))
    }
}

fn open_regular(dir: &Dir, name: &[u8]) -> io::Result<(Meta, std::fs::File)> {
    let file = dir.open_file(name)?;
    let meta = Dir::meta_of_file(&file)?;
    match meta.kind {
        Kind::File => Ok((meta, file)),
        _ => Err(io::ErrorKind::InvalidInput.into()),
    }
}
