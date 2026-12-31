//! What changed between two snapshots.

use super::id::ObjectId;
use super::node::{Item, Node};
use super::path::RelPath;
use super::store::{ObjectError, Store};

/// Files and symlinks that differ, sorted by path. A path that one of the snapshots does not
/// cover is not in any list.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Changes {
    pub changed: Vec<RelPath>,
    pub created: Vec<RelPath>,
    pub deleted: Vec<RelPath>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn len(&self) -> usize {
        self.changed.len() + self.created.len() + self.deleted.len()
    }

    /// All paths, sorted.
    pub fn paths(&self) -> Vec<&RelPath> {
        let lists = [&self.changed, &self.created, &self.deleted];
        let mut paths: Vec<&RelPath> = lists.into_iter().flatten().collect();
        paths.sort_unstable();
        paths
    }
}

pub fn compare(store: &Store, before: &ObjectId, after: &ObjectId) -> Result<Changes, ObjectError> {
    let mut comparison = Comparison {
        store,
        is_strict: false,
        changes: Changes::default(),
    };
    comparison.dir(&RelPath::default(), Some(before), Some(after))?;
    let Changes {
        changed,
        created,
        deleted,
    } = &mut comparison.changes;
    for list in [changed, created, deleted] {
        list.sort_unstable();
    }
    Ok(comparison.changes)
}

/// Whether `target` has everything that `files` cover, and nothing else in its place. A path
/// that only `target` leaves uncovered counts as a difference: a restore does not bring it back.
pub fn leads_to(store: &Store, target: &ObjectId, files: &ObjectId) -> Result<bool, ObjectError> {
    let mut comparison = Comparison {
        store,
        is_strict: true,
        changes: Changes::default(),
    };
    comparison.dir(&RelPath::default(), Some(target), Some(files))?;
    Ok(comparison.changes.is_empty())
}

struct Comparison<'a> {
    store: &'a Store,
    /// An uncovered path of the first snapshot counts as if nothing was there.
    is_strict: bool,
    changes: Changes,
}

impl Comparison<'_> {
    fn dir(
        &mut self,
        path: &RelPath,
        before: Option<&ObjectId>,
        after: Option<&ObjectId>,
    ) -> Result<(), ObjectError> {
        if before == after {
            return Ok(());
        }
        let load =
            |id: Option<&ObjectId>| id.map_or(Ok(Node::default()), |id| self.store.read_node(id));
        let (old, new) = (load(before)?, load(after)?);
        for (name, old, new) in merge(old.entries(), new.entries(), |e| &e.0, |e| &e.0) {
            let path = path.join(name);
            self.entry(path, old.map(|e| &e.1), new.map(|e| &e.1))?;
        }
        Ok(())
    }

    fn entry(
        &mut self,
        path: RelPath,
        old: Option<&Item>,
        new: Option<&Item>,
    ) -> Result<(), ObjectError> {
        let is_uncovered = |item: Option<&Item>| matches!(item, Some(Item::Uncovered(_)));
        if is_uncovered(new) || (is_uncovered(old) && !self.is_strict) {
            return Ok(());
        }
        let old = old.filter(|_| !is_uncovered(old));
        let dir = |item: Option<&Item>| match item {
            Some(Item::Dir { id, .. }) => Some(*id),
            _ => None,
        };
        let (old_dir, new_dir) = (dir(old), dir(new));
        self.dir(&path, old_dir.as_ref(), new_dir.as_ref())?;
        match (
            old.filter(|_| old_dir.is_none()),
            new.filter(|_| new_dir.is_none()),
        ) {
            (Some(old), Some(new)) if !old.agrees_with(new) => self.changes.changed.push(path),
            (None, Some(_)) => self.changes.created.push(path),
            (Some(_), None) => self.changes.deleted.push(path),
            _ => {}
        }
        Ok(())
    }
}

/// One step through two lists that are sorted by name: the name, and the entry of each list.
type Pair<'a, A, B> = (&'a [u8], Option<&'a A>, Option<&'a B>);

pub fn merge<'a, A, B>(
    mut left: &'a [A],
    mut right: &'a [B],
    left_name: impl Fn(&'a A) -> &'a [u8],
    right_name: impl Fn(&'a B) -> &'a [u8],
) -> Vec<Pair<'a, A, B>> {
    let mut pairs = Vec::with_capacity(left.len().max(right.len()));
    loop {
        let (a, b) = (left.first(), right.first());
        let name = match (a.map(&left_name), b.map(&right_name)) {
            (None, None) => return pairs,
            (Some(name), None) | (None, Some(name)) => name,
            (Some(a), Some(b)) => a.min(b),
        };
        let a = a.filter(|a| left_name(a) == name);
        let b = b.filter(|b| right_name(b) == name);
        left = &left[usize::from(a.is_some())..];
        right = &right[usize::from(b.is_some())..];
        pairs.push((name, a, b));
    }
}
