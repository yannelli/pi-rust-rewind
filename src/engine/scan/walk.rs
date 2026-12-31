//! The first step of a scan: directories, stat data, and the exclude rules.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use super::{Entries, Job, Scan, Visit, context, store_failed, uncovered};
use crate::engine::dir::{Dir, Kind, Listing, Meta};
use crate::engine::node::{Item, Mode, Reason};
use crate::engine::path::{RelPath, is_dot_git};
use crate::engine::rules::{Applied, Verdict, is_tagged_cache};
use crate::engine::tree::{DirRecord, Record};

/// Directories that change while they are read are read again this often.
const ATTEMPTS: usize = 3;

impl Scan<'_> {
    /// Fails only when the store or the workspace itself cannot be used.
    pub(super) fn visit(
        &self,
        mut job: Job,
        added: &mut Vec<Job>,
        applied: &HashMap<RelPath, Applied>,
    ) -> io::Result<Visit<'_>> {
        let result = match self.list(&job) {
            Ok((dir, listing)) => {
                job.rules =
                    self.rules
                        .enter(job.rules, &dir, &job.path, &listing.names, self.started);
                Ok(self.entries(&job, &dir, listing, added, applied.get(&job.path))?)
            }
            Err(ListError::Io(err)) if job.path.is_root() => {
                return Err(context("cannot read the workspace", err));
            }
            Err(ListError::Io(_)) => Err(Reason::Unreadable),
            Err(ListError::Uncovered(reason)) => Err(reason),
        };
        Ok(Visit { job, result })
    }

    fn list(&self, job: &Job) -> Result<(Dir, Listing), ListError> {
        let dir = self.root.open_below(&job.path)?;
        let mut listing = list_settled(&dir)?;
        if !job.path.is_root() {
            if listing.names.iter().any(|name| is_dot_git(name)) {
                return Err(ListError::Uncovered(Reason::NestedRepository));
            }
            if listing.names.iter().any(|name| name == b"CACHEDIR.TAG") && is_tagged_cache(&dir) {
                return Err(ListError::Uncovered(Reason::Excluded));
            }
        }
        listing.names.sort_unstable();
        Ok((dir, listing))
    }

    fn entries(
        &self,
        job: &Job,
        dir: &Dir,
        listing: Listing,
        added: &mut Vec<Job>,
        applied: Option<&Applied>,
    ) -> io::Result<Entries<'_>> {
        let known = self.known.dirs.get(&job.path);
        let checked = applied
            .zip(known)
            .is_some_and(|(previous, dir)| previous.matches(dir, &job.rules, job.only_included));
        let mut entries = Entries::new(listing, known.map(Arc::as_ref));
        for at in 0..entries.records.len() {
            let record = &entries.records[at];
            let name = &record.name;
            let Ok(Some(meta)) = dir.meta(name) else {
                entries.set_item(at, Item::Uncovered(Reason::Unreadable));
                continue;
            };
            let same = reusable(record, &meta);
            let too_large = meta.kind == Kind::File && self.is_too_large(&meta);
            if checked && same && !too_large {
                continue;
            }
            let path = job.path.join(name);
            let is_dir = meta.kind == Kind::Directory;
            let verdict = self
                .rules
                .verdict(&job.rules, &path, is_dir, job.only_included);
            if verdict == Verdict::Excluded {
                entries.set_item(at, Item::Uncovered(Reason::Excluded));
                continue;
            }
            match meta.kind {
                Kind::Special => entries.set_item(at, Item::Uncovered(Reason::Special)),
                Kind::Directory => {
                    added.push(Job {
                        path,
                        rules: job.rules.clone(),
                        only_included: verdict == Verdict::ExcludedExceptIncluded,
                    });
                    entries.children.push((at, Mode::of(meta.stat.mode)));
                }
                Kind::File if too_large => {
                    entries.set_item(at, Item::Uncovered(Reason::TooLarge));
                }
                _ if same => {}
                Kind::File => entries.copies.push(at),
                Kind::Link { directory } => {
                    let link = self.link(dir, name, &meta, directory)?;
                    entries.set_record(at, link);
                }
            }
        }
        Ok(entries)
    }

    pub(super) fn is_too_large(&self, meta: &Meta) -> bool {
        meta.stat.size > self.rules.max_file_bytes
    }

    fn link(&self, dir: &Dir, name: &[u8], meta: &Meta, directory: bool) -> io::Result<Record> {
        let target = match dir.read_link(name) {
            Ok(target) => target,
            Err(_) => return Ok(uncovered(name.to_vec(), Reason::Unreadable)),
        };
        let id = self.store.put(&target).map_err(store_failed)?;
        // A link that was replaced between the two calls gets a wrong cache entry otherwise.
        let unchanged = dir.meta(name).ok().flatten() == Some(*meta);
        Ok(Record {
            name: name.to_vec(),
            item: Item::Link { id, directory },
            stat: meta.stat,
            settled: unchanged && meta.stat.is_settled(self.started),
        })
    }
}

fn reusable(record: &Record, meta: &Meta) -> bool {
    record.settled
        && record.stat == meta.stat
        && match (record.item, meta.kind) {
            (Item::File { .. }, Kind::File) => true,
            (Item::Link { directory, .. }, Kind::Link { directory: now }) => directory == now,
            _ => false,
        }
}

impl<'a> Entries<'a> {
    fn new(listing: Listing, known: Option<&'a DirRecord>) -> Self {
        let Listing {
            mut names,
            unusable,
        } = listing;
        let unchanged = known.filter(|dir| {
            dir.records.len() == names.len()
                && dir
                    .records
                    .iter()
                    .zip(&names)
                    .all(|(record, name)| record.name == *name)
        });
        // Start from the old records, but still stat every name in the listing.
        let records = if let Some(dir) = unchanged {
            Cow::Borrowed(dir.records.as_slice())
        } else {
            names.dedup();
            let records =
                names
                    .into_iter()
                    .map(|name| match known.and_then(|dir| dir.get(&name)) {
                        Some(previous) => Record { name, ..*previous },
                        None => uncovered(name, Reason::Unreadable),
                    });
            Cow::Owned(records.collect())
        };
        Self {
            records,
            copies: Vec::new(),
            children: Vec::new(),
            unusable,
        }
    }
}

/// Lists a directory again when it changed meanwhile: a file that is replaced during the listing
/// can be missing from it.
fn list_settled(dir: &Dir) -> io::Result<Listing> {
    let mut before = dir.own_meta()?;
    let mut listing = dir.list()?;
    for _ in 1..ATTEMPTS {
        let after = dir.own_meta()?;
        if before == after {
            break;
        }
        before = after;
        listing = dir.list()?;
    }
    Ok(listing)
}

enum ListError {
    Io(io::Error),
    Uncovered(Reason),
}

impl From<io::Error> for ListError {
    fn from(err: io::Error) -> ListError {
        ListError::Io(err)
    }
}
