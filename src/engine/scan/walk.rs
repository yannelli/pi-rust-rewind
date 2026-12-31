//! The first step of a scan: directories, stat data, and the exclude rules.

use std::io;
use std::sync::Arc;

use super::{Draft, Job, Scan, State, Visit, context, store_failed, uncovered};
use crate::engine::dir::{Dir, Kind, Listing, Meta};
use crate::engine::ignore_files::Chain;
use crate::engine::node::{Item, Mode, Reason};
use crate::engine::path::is_dot_git;
use crate::engine::rules::{Verdict, is_tagged_cache};
use crate::engine::tree::Record;

/// Directories that change while they are read are read again this often.
const ATTEMPTS: usize = 3;

impl Scan<'_> {
    /// Fails only when the store or the workspace itself cannot be used.
    pub(super) fn visit(&self, job: Job, added: &mut Vec<Job>) -> io::Result<Visit> {
        let result = match self.list(&job) {
            Ok((dir, names)) => Ok(self.drafts(&job, &dir, names, added)?),
            Err(ListError::Io(err)) if job.path.is_root() => {
                return Err(context("cannot read the workspace", err));
            }
            Err(ListError::Io(_)) => Err(Reason::Unreadable),
            Err(ListError::Uncovered(reason)) => Err(reason),
        };
        Ok(Visit {
            path: job.path,
            only_included: job.only_included,
            result,
        })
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

    fn drafts(
        &self,
        job: &Job,
        dir: &Dir,
        listing: Listing,
        added: &mut Vec<Job>,
    ) -> io::Result<Vec<Draft>> {
        let above = job.rules.clone();
        let rules = self
            .rules
            .enter(above, dir, &job.path, &listing.names, self.started);
        let known = self.known.dirs.get(&job.path);
        let mut drafts = Vec::with_capacity(listing.names.len());
        for name in listing.names {
            let known = known.and_then(|dir| dir.get(&name));
            let state = self.draft(job, dir, &rules, &name, known, added)?;
            drafts.push(Draft { name, state });
        }
        let unusable = listing.unusable.into_iter().map(|name| Draft {
            state: uncovered(&name, Reason::Unreadable),
            name,
        });
        drafts.extend(unusable);
        Ok(drafts)
    }

    fn draft(
        &self,
        job: &Job,
        dir: &Dir,
        rules: &Arc<Chain>,
        name: &[u8],
        known: Option<&Record>,
        added: &mut Vec<Job>,
    ) -> io::Result<State> {
        let meta = match dir.meta(name) {
            Ok(Some(meta)) => meta,
            Ok(None) | Err(_) => return Ok(uncovered(name, Reason::Unreadable)),
        };
        let path = job.path.join(name);
        let is_dir = meta.kind == Kind::Directory;
        let verdict = self.rules.verdict(rules, &path, is_dir, job.only_included);
        if verdict == Verdict::Excluded {
            return Ok(uncovered(name, Reason::Excluded));
        }
        let known = known.filter(|known| known.settled && known.stat == meta.stat);
        Ok(match (meta.kind, known) {
            (Kind::Special, _) => uncovered(name, Reason::Special),
            (Kind::Directory, _) => {
                added.push(Job {
                    path,
                    rules: rules.clone(),
                    only_included: verdict == Verdict::ExcludedExceptIncluded,
                });
                State::Dir(Mode::of(meta.stat.mode))
            }
            (Kind::File, _) if self.is_too_large(&meta) => uncovered(name, Reason::TooLarge),
            (_, Some(known)) if known.item.id().is_some() => State::Done(known.clone()),
            (Kind::File, _) => State::Copy,
            (Kind::Link { directory }, _) => self.link(dir, name, &meta, directory)?,
        })
    }

    pub(super) fn is_too_large(&self, meta: &Meta) -> bool {
        meta.stat.size > self.rules.max_file_bytes
    }

    fn link(&self, dir: &Dir, name: &[u8], meta: &Meta, directory: bool) -> io::Result<State> {
        let target = match dir.read_link(name) {
            Ok(target) => target,
            Err(_) => return Ok(uncovered(name, Reason::Unreadable)),
        };
        let id = self.store.put(&target).map_err(store_failed)?;
        // A link that was replaced between the two calls gets a wrong cache entry otherwise.
        let unchanged = dir.meta(name).ok().flatten() == Some(*meta);
        Ok(State::Done(Record {
            name: name.to_vec(),
            item: Item::Link { id, directory },
            stat: meta.stat,
            settled: unchanged && meta.stat.is_settled(self.started),
        }))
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
