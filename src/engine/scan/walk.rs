//! The first step of a scan: directories, stat data, and the exclude rules.

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use super::{Entries, Job, Scan, Visit, context, store_failed, uncovered};
use crate::engine::dir::{Dir, Kind, Meta};
use crate::engine::ignore_files::IGNORE_FILES;
use crate::engine::node::{Item, Mode, Reason};
use crate::engine::path::{Name, RelPath, is_dot_git};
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
            Ok((dir, mut entries)) => {
                let ignore_files: Vec<Name> = entries
                    .names()
                    .filter(|name| IGNORE_FILES.contains(name))
                    .map(Name::from)
                    .collect();
                job.rules =
                    self.rules
                        .enter(job.rules, &dir, &job.path, &ignore_files, self.started);
                self.inspect(&job, &dir, &mut entries, added, applied.get(&job.path))?;
                Ok(entries)
            }
            Err(ListError::Io(err)) if job.path.is_root() => {
                return Err(context("cannot read the workspace", err));
            }
            Err(ListError::Io(_)) => Err(Reason::Unreadable),
            Err(ListError::Uncovered(reason)) => Err(reason),
        };
        Ok(Visit { job, result })
    }

    fn list(&self, job: &Job) -> Result<(Dir, Entries<'_>), ListError> {
        let dir = self.root.open_below(&job.path)?;
        let known = self.known.dirs.get(&job.path).map(Arc::as_ref);
        let entries = Entries::list(&dir, known)?;
        if !job.path.is_root() {
            if entries.names().any(is_dot_git) {
                return Err(ListError::Uncovered(Reason::NestedRepository));
            }
            if entries.names().any(|name| name == b"CACHEDIR.TAG") && is_tagged_cache(&dir) {
                return Err(ListError::Uncovered(Reason::Excluded));
            }
        }
        Ok((dir, entries))
    }

    fn inspect(
        &self,
        job: &Job,
        dir: &Dir,
        entries: &mut Entries<'_>,
        added: &mut Vec<Job>,
        applied: Option<&Applied>,
    ) -> io::Result<()> {
        let known = self.known.dirs.get(&job.path);
        let checked = applied
            .zip(known)
            .is_some_and(|(previous, dir)| previous.matches(dir, &job.rules, job.only_included));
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
        Ok(())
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
    fn names(&self) -> impl Iterator<Item = &[u8]> {
        self.records.iter().map(|record| record.name.as_slice())
    }

    fn list(dir: &Dir, known: Option<&'a DirRecord>) -> io::Result<Self> {
        #[cfg(all(target_os = "linux", not(feature = "portable-dir")))]
        if let Some(previous) = known {
            let bytes = list_settled(dir, Dir::list_packed)?;
            let mut names = Vec::with_capacity(previous.records.len());
            names.extend(
                bytes
                    .split(|&byte| byte == 0)
                    .filter(|name| !name.is_empty()),
            );
            return Ok(Self::new(names, Vec::new(), known));
        }
        let listing = list_settled(dir, Dir::list)?;
        Ok(Self::new(listing.names, listing.unusable, known))
    }

    fn new<N: AsRef<[u8]> + Into<Name> + Ord>(
        mut names: Vec<N>,
        unusable: Vec<Name>,
        known: Option<&'a DirRecord>,
    ) -> Self {
        names.sort_unstable();
        let unchanged = known.filter(|dir| {
            dir.records.len() == names.len()
                && dir
                    .records
                    .iter()
                    .zip(&names)
                    .all(|(record, name)| record.name == name.as_ref())
        });
        // Start from the old records, but still stat every name in the listing.
        let records = if let Some(dir) = unchanged {
            Cow::Borrowed(dir.records.as_slice())
        } else {
            names.dedup();
            let records = names.into_iter().map(Into::into).map(|name| {
                match known.and_then(|dir| dir.get(&name)) {
                    Some(previous) => Record { name, ..*previous },
                    None => uncovered(name, Reason::Unreadable),
                }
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
fn list_settled<T>(dir: &Dir, mut list: impl FnMut(&Dir) -> io::Result<T>) -> io::Result<T> {
    let mut before = dir.own_meta()?;
    let mut listing = list(dir)?;
    for _ in 1..ATTEMPTS {
        let after = dir.own_meta()?;
        if before == after {
            break;
        }
        before = after;
        listing = list(dir)?;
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
