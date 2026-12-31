//! The second step of a scan: copies new and changed files to the store.

use std::io;

use super::{Scan, Visit, store_failed, uncovered};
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
    files: Vec<usize>,
}

impl Scan<'_> {
    pub(super) fn copy_files(&self, visits: &mut [Visit<'_>]) -> io::Result<()> {
        let mut batches = Vec::new();
        for (at, visit) in visits.iter().enumerate() {
            if let Ok(entries) = &visit.result {
                batches.extend(entries.copies.chunks(BATCH).map(|files| Batch {
                    visit: at,
                    files: files.to_vec(),
                }));
            }
        }
        let copied = pool::map(&batches, |batch| {
            self.copy_batch(&visits[batch.visit], batch)
        });
        for (batch, records) in batches.iter().zip(copied) {
            if let Ok(entries) = &mut visits[batch.visit].result {
                for (at, record) in batch.files.iter().zip(records?) {
                    entries.set_record(*at, record);
                }
            }
        }
        Ok(())
    }

    fn copy_batch(&self, visit: &Visit<'_>, batch: &Batch) -> io::Result<Vec<Record>> {
        let Ok(entries) = &visit.result else {
            return Ok(Vec::new());
        };
        let dir = self.root.open_below(&visit.job.path);
        let mut buffer = Vec::new();
        let records = batch.files.iter().map(|at| {
            let record = &entries.records[*at];
            match &dir {
                Ok(dir) => self.copy_file(dir, record, &mut buffer),
                Err(_) => Ok(uncovered(record.name.clone(), Reason::Unreadable)),
            }
        });
        records.collect()
    }

    fn copy_file(&self, dir: &Dir, record: &Record, buffer: &mut Vec<u8>) -> io::Result<Record> {
        let name = &record.name;
        for _ in 0..ATTEMPTS {
            let (before, mut file) = match open_regular(dir, name) {
                Ok(opened) => opened,
                Err(_) => break,
            };
            if self.is_too_large(&before) {
                return Ok(uncovered(name.clone(), Reason::TooLarge));
            }
            // An unsettled file still needs a full hash. Its old id can avoid a duplicate write.
            let previous = match record.item {
                Item::File { id, .. } if record.stat == before.stat => Some(id),
                _ => None,
            };
            let id =
                match self
                    .store
                    .put_scanned_file(&mut file, before.stat.size, buffer, previous)
                {
                    Ok(id) => id,
                    Err(CopyError::Source(_)) => continue,
                    Err(CopyError::Store(err)) => return Err(store_failed(err)),
                };
            let is_same = Dir::meta_of_file(&file).is_ok_and(|after| after == before)
                && dir.meta(name).is_ok_and(|now| now == Some(before));
            if is_same {
                return Ok(Record {
                    name: name.clone(),
                    item: Item::File {
                        id,
                        mode: Mode::of(before.stat.mode),
                    },
                    stat: before.stat,
                    settled: before.stat.is_settled(self.started),
                });
            }
        }
        Ok(uncovered(name.clone(), Reason::Unreadable))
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
