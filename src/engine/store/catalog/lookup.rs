//! Direct lookup for recent small batches; filtered binary search in bulk packs.

use super::*;

impl Catalog {
    pub(super) fn remove(&mut self, path: &Path) {
        if let Some(pack) = self.packs.remove(path) {
            self.filters -= pack.index.map_or(0, |i| i.filter.len());
            if !self.larger.remove(path)
                && let Some(entries) = &pack.entries
            {
                for entry in entries.iter() {
                    self.direct.remove(&entry.id);
                }
            }
            self.resident -= pack.entries.map_or(0, |entries| entries.len());
            self.revision += 1;
        }
    }

    pub(super) fn insert(
        &mut self,
        path: Arc<Path>,
        stamp: Stamp,
        mut index: Option<Index>,
        mut entries: Option<Vec<Entry>>,
        suspect: bool,
    ) {
        if !suspect && let Some(entries) = &mut entries {
            entries.iter_mut().for_each(|e| e.checked = true);
        }
        if let Some(index) = &mut index {
            if self.filters + index.filter.len() > FILTER_BUDGET {
                index.filter = Vec::new();
            }
            self.filters += index.filter.len();
        }
        // A long history of small changes should cost one lookup per ID,
        // not a binary search in every turn's index.
        if let Some(entries) = &entries
            && entries.len() < 64
            && self.direct.len() + entries.len() <= DIRECT_LIMIT
            && entries.iter().all(|e| !self.direct.contains_key(&e.id))
        {
            self.direct
                .extend(entries.iter().map(|entry| (entry.id, path.clone())));
        } else {
            self.larger.insert(path.clone());
        }
        self.resident += entries.as_ref().map_or(0, Vec::len);
        self.clock += 1;
        self.packs.insert(
            path,
            Pack {
                stamp,
                index,
                entries: entries.map(Arc::new),
                suspect,
                last_used: self.clock,
            },
        );
        self.evict();
    }

    pub(super) fn evict(&mut self) {
        while self.resident * size_of::<Entry>() > INDEX_BUDGET {
            let oldest = self
                .packs
                .iter_mut()
                .filter(|(path, p)| p.entries.is_some() && self.larger.contains(*path))
                .min_by_key(|(_, p)| p.last_used)
                .map(|(_, p)| p);
            let Some(pack) = oldest else { break };
            self.resident -= pack.entries.take().unwrap().len();
        }
    }

    pub(super) fn find(&mut self, id: &ObjectId, before: Option<&Path>) -> io::Result<Option<Hit>> {
        self.clock += 1;
        if before.is_none()
            && let Some(path) = self.direct.get(id)
        {
            let pack = &self.packs[path];
            let entries = pack.entries.as_ref().unwrap();
            let at = entries.binary_search_by_key(id, |e| e.id).unwrap();
            return Ok(Some(Hit {
                path: path.clone(),
                entry: entries[at],
                len: pack.stamp.len,
            }));
        }
        let before = before.filter(|path| self.larger.contains(*path));
        for path in self.larger.iter().rev() {
            if before.is_some_and(|prev| &**path >= prev) {
                continue;
            }
            let pack = self.packs.get_mut(path).unwrap();
            let Some(index) = &pack.index else { continue };
            if !index.might_contain(id) {
                continue;
            }
            if pack.entries.is_none() {
                let load = File::open(path).and_then(|mut file| index.entries(&mut file));
                match load {
                    Ok(mut entries) => {
                        if self.resident * size_of::<Entry>() >= INDEX_BUDGET
                            && entries.binary_search_by_key(id, |e| e.id).is_err()
                        {
                            continue;
                        }
                        self.resident += entries.len();
                        if !pack.suspect {
                            entries.iter_mut().for_each(|e| e.checked = true);
                        }
                        pack.entries = Some(Arc::new(entries));
                    }
                    Err(err) if unavailable(&err) => {
                        self.filters -= index.filter.len();
                        pack.index = None;
                        self.revision += 1;
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }
            let entries = pack.entries.as_ref().unwrap();
            if let Ok(at) = entries.binary_search_by_key(id, |entry| entry.id) {
                pack.last_used = self.clock;
                return Ok(Some(Hit {
                    path: path.clone(),
                    entry: entries[at],
                    len: pack.stamp.len,
                }));
            }
        }
        Ok(None)
    }
}
