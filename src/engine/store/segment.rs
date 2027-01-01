//! A private, bounded stream until both data and index are durable. Renaming
//! publishes them as a unit; a failed or interrupted scan cannot publish a prefix.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use super::catalog::Packs;
use super::format::{Entry, Index, Kind, MAGIC, MAX_ENTRIES, MAX_PAYLOAD};
use super::{ObjectId, files, random_id};

pub(super) struct Segment {
    temp: PathBuf,
    file: Option<BufWriter<File>>,
    entries: Vec<Entry>,
    ids: HashSet<ObjectId>,
    offset: u32,
}

impl Segment {
    fn new(dir: &Path) -> io::Result<Self> {
        if !dir.try_exists()? {
            files::create_private_dir(dir)?;
            if let Some(root) = dir.parent() {
                sync_dir(root)?;
            }
        }
        let (temp, file) = files::create_temp(dir)?;
        let mut segment = Self {
            temp,
            file: Some(BufWriter::with_capacity(256 * 1024, file)),
            entries: Vec::new(),
            ids: HashSet::new(),
            offset: MAGIC.len() as u32,
        };
        segment.file.as_mut().unwrap().write_all(MAGIC)?;
        Ok(segment)
    }

    pub fn contains(&self, id: &ObjectId) -> bool {
        self.ids.contains(id)
    }

    pub fn append(
        current: &mut Option<Self>,
        packs: &Packs,
        id: ObjectId,
        size: u64,
        kind: Kind,
        payload: &[u8],
    ) -> io::Result<()> {
        if payload.len() > MAX_PAYLOAD as usize {
            return Err(io::Error::other("object recipe too large"));
        }
        let stored = payload.len() as u32;
        if current.as_ref().is_some_and(|s| {
            s.entries.len() >= MAX_ENTRIES || s.offset + stored > MAX_PAYLOAD + MAGIC.len() as u32
        }) {
            current.take().unwrap().publish(packs)?;
        }
        if current.is_none() {
            *current = Some(Self::new(&packs.dir)?);
        }
        let segment = current.as_mut().unwrap();
        if segment.ids.insert(id) {
            if let Err(err) = segment.file.as_mut().unwrap().write_all(payload) {
                *current = None;
                return Err(err);
            }
            segment.entries.push(Entry {
                id,
                offset: segment.offset,
                stored,
                size,
                kind,
                checked: true,
                damaged: false,
            });
            segment.offset += stored;
        }
        Ok(())
    }

    pub fn publish(mut self, packs: &Packs) -> io::Result<()> {
        let mut file = self.file.take().unwrap();
        self.entries.sort_unstable_by_key(|entry| entry.id);
        let index = Index::write(&mut file, &self.entries, self.offset)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        drop(file);
        let time = fs::metadata(&self.temp)?
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default();
        let path = packs
            .dir
            .join(format!("{:032x}-{}.pack", time.as_nanos(), random_id()));
        fs::rename(&self.temp, &path)?;
        self.temp.clear();
        sync_dir(&packs.dir)?;
        packs.published(path, index, std::mem::take(&mut self.entries))
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        if !self.temp.as_os_str().is_empty() {
            self.file.take();
            let _ = fs::remove_file(&self.temp);
        }
    }
}

pub(super) fn sync_dir(dir: &Path) -> io::Result<()> {
    if cfg!(unix) {
        File::open(dir)?.sync_all()?;
    }
    Ok(())
}
