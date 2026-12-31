//! The plan of a restore: what to write, what to delete, and what to leave alone.

use std::collections::BTreeSet;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::compare::merge;
use super::id::ObjectId;
use super::node::{Item, Mode, Node};
use super::path::RelPath;
use super::store::{ObjectError, Store};
use super::tree::{DirRecord, Record, Tree};

/// Tells whether a path must stay although the target does not have it.
pub type Protect = Arc<dyn Fn(&RelPath, bool) -> bool + Send + Sync>;

/// The snapshot that a restore goes to.
#[derive(Clone)]
pub struct Target {
    pub snapshot: ObjectId,
    /// Set for a snapshot that does not record its uncovered paths. It then decides about them.
    pub protect: Option<Protect>,
}

impl From<ObjectId> for Target {
    fn from(snapshot: ObjectId) -> Target {
        Target {
            snapshot,
            protect: None,
        }
    }
}

/// What a path holds before or after the restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Content {
    Absent,
    File { id: ObjectId, mode: Mode },
    Link { id: ObjectId, directory: bool },
}

impl Content {
    fn of(item: &Item) -> Content {
        match *item {
            Item::File { id, mode } => Content::File { id, mode },
            Item::Link { id, directory } => Content::Link { id, directory },
            Item::Dir { .. } | Item::Uncovered(_) => Content::Absent,
        }
    }

    pub fn id(&self) -> Option<ObjectId> {
        match self {
            Content::Absent => None,
            Content::File { id, .. } | Content::Link { id, .. } => Some(*id),
        }
    }

    pub fn agrees_with(&self, other: &Content) -> bool {
        match (self, other) {
            (Content::File { id: a, mode: x }, Content::File { id: b, mode: y }) => {
                a == b && x.agrees_with(*y)
            }
            _ => self == other,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub path: RelPath,
    pub from: Content,
    pub to: Content,
    /// The closest directory that exists before and after the restore. Temporary files go there.
    pub stage: RelPath,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirChange {
    pub path: RelPath,
    pub mode: Mode,
}

/// Why a path that differs from the target stays as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// The workspace has it, but the current rules do not cover it, so no snapshot has its
    /// content.
    UncoveredNow,
    /// The target did not cover it, so nobody knows whether it existed then.
    UncoveredThen,
    /// The target has a file here. Now it is a directory with uncovered paths.
    HoldsUncovered,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub changes: Vec<Change>,
    /// Parents come first.
    pub create_dirs: Vec<DirChange>,
    /// Children come first.
    pub remove_dirs: Vec<DirChange>,
    #[serde(skip)]
    pub left: Vec<(RelPath, Left)>,
}

/// The files that a plan touches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub changed: usize,
    pub created: usize,
    pub deleted: usize,
}

impl Counts {
    pub fn total(&self) -> usize {
        self.changed + self.created + self.deleted
    }
}

impl Plan {
    pub fn new(
        store: &Store,
        now: &Tree,
        root: &ObjectId,
        target: &Target,
    ) -> Result<Plan, ObjectError> {
        let mut planner = Planner {
            store,
            now,
            protect: target.protect.as_ref(),
            plan: Plan::default(),
        };
        if *root != target.snapshot {
            let node = store.read_node(&target.snapshot)?;
            planner.dir(&RelPath::default(), &node)?;
        }
        Ok(planner.plan)
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty() && self.create_dirs.is_empty() && self.remove_dirs.is_empty()
    }

    /// Equal for plans that change the same files in the same way.
    pub fn digest(&self) -> ObjectId {
        ObjectId::of(&serde_json::to_vec(self).unwrap_or_default())
    }

    pub fn counts(&self) -> Counts {
        let mut counts = Counts::default();
        for change in &self.changes {
            match (&change.from, &change.to) {
                (Content::Absent, _) => counts.created += 1,
                (_, Content::Absent) => counts.deleted += 1,
                _ => counts.changed += 1,
            }
        }
        counts
    }

    /// The directories that hold the changed paths.
    pub fn parents(&self) -> BTreeSet<RelPath> {
        let paths = self.changes.iter().flat_map(|c| c.path.with_parents());
        paths.filter_map(|path| Some(path.split()?.0)).collect()
    }
}

struct Planner<'a> {
    store: &'a Store,
    now: &'a Tree,
    protect: Option<&'a Protect>,
    plan: Plan,
}

impl<'a> Planner<'a> {
    /// A directory that exists now and in the target.
    fn dir(&mut self, path: &RelPath, target: &Node) -> Result<(), ObjectError> {
        let now: &'a [Record] = self.now.dirs.get(path).map_or(&[], |dir| &dir.records);
        for (name, now, then) in merge(now, target.entries(), |r| &r.name, |e| &e.0) {
            let path_below = path.join(name);
            match (now, then.map(|entry| &entry.1)) {
                (Some(now), Some(then)) => self.both(path_below, now, then, path)?,
                (None, Some(then)) => self.create(path_below, then, path)?,
                (Some(now), None) => {
                    self.remove(&path_below, now, path, false);
                }
                (None, None) => {}
            }
        }
        Ok(())
    }

    fn both(
        &mut self,
        path: RelPath,
        now: &Record,
        then: &Item,
        stage: &RelPath,
    ) -> Result<(), ObjectError> {
        match (&now.item, then) {
            (Item::Uncovered(_), Item::Uncovered(_)) => {}
            (Item::Uncovered(_), _) => self.plan.left.push((path, Left::UncoveredNow)),
            (_, Item::Uncovered(_)) => self.plan.left.push((path, Left::UncoveredThen)),
            (Item::Dir { id: now, .. }, Item::Dir { id: then, .. }) => {
                if now != then {
                    let node = self.store.read_node(then)?;
                    self.dir(&path, &node)?;
                }
            }
            (Item::Dir { .. }, _) => {
                if self.can_remove(&path, now) {
                    self.remove(&path, now, stage, true);
                    self.create(path, then, stage)?;
                } else {
                    self.plan.left.push((path, Left::HoldsUncovered));
                }
            }
            (_, Item::Dir { .. }) => {
                if self.remove(&path, now, stage, false) {
                    self.create(path, then, stage)?;
                }
            }
            (now_item, then) if now_item.agrees_with(then) => {}
            (_, then) => self.change(path, Some(now), Content::of(then), stage),
        }
        Ok(())
    }

    fn create(&mut self, path: RelPath, then: &Item, stage: &RelPath) -> Result<(), ObjectError> {
        match then {
            Item::Uncovered(_) => {}
            Item::Dir { id, mode } => {
                let node = self.store.read_node(id)?;
                self.plan.create_dirs.push(DirChange {
                    path: path.clone(),
                    mode: *mode,
                });
                for (name, item) in node.entries() {
                    self.create(path.join(name), item, stage)?;
                }
            }
            _ => self.change(path, None, Content::of(then), stage),
        }
        Ok(())
    }

    /// Plans the removal of a path that the target does not have. Returns whether nothing of it
    /// stays. `force` removes a directory also when a git tree would not have recorded it.
    fn remove(&mut self, path: &RelPath, now: &Record, stage: &RelPath, force: bool) -> bool {
        let is_dir = matches!(now.item, Item::Dir { .. });
        if matches!(now.item, Item::Uncovered(_)) {
            return false;
        }
        if self.is_protected(path, is_dir) {
            self.plan.left.push((path.clone(), Left::UncoveredThen));
            return false;
        }
        let Item::Dir { mode, .. } = now.item else {
            self.change(path.clone(), Some(now), Content::Absent, stage);
            return true;
        };
        let records = self.records(path);
        let mut all_gone = true;
        for record in records {
            all_gone &= self.remove(&path.join(&record.name), record, stage, force);
        }
        let known_then = self.protect.is_none() || force || !records.is_empty();
        let gone = all_gone && known_then;
        if gone {
            let path = path.clone();
            self.plan.remove_dirs.push(DirChange { path, mode });
        }
        gone
    }

    fn records(&self, path: &RelPath) -> &'a [Record] {
        let dir: Option<&'a Arc<DirRecord>> = self.now.dirs.get(path);
        dir.map_or(&[], |dir| &dir.records)
    }

    /// Whether nothing at or below the path has to stay.
    fn can_remove(&self, path: &RelPath, now: &Record) -> bool {
        let is_dir = matches!(now.item, Item::Dir { .. });
        let stays = matches!(now.item, Item::Uncovered(_)) || self.is_protected(path, is_dir);
        let below = || self.records(path).iter();
        !stays && (!is_dir || below().all(|r| self.can_remove(&path.join(&r.name), r)))
    }

    fn is_protected(&self, path: &RelPath, is_dir: bool) -> bool {
        self.protect.is_some_and(|protect| protect(path, is_dir))
    }

    fn change(&mut self, path: RelPath, now: Option<&Record>, to: Content, stage: &RelPath) {
        self.plan.changes.push(Change {
            path,
            from: now.map_or(Content::Absent, |now| Content::of(&now.item)),
            to,
            stage: stage.clone(),
        });
    }
}
