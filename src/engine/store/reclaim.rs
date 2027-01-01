//! Runs under the exclusive store lock. Check every index before sweeping:
//! a missing directory or unknown recipe can hide an arbitrary live subtree.

use std::collections::HashSet;
use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use super::format::{Index, Kind, unavailable};
use super::read::{chunks, decode, payload};
use super::segment::{Segment, sync_dir};
use super::{ObjectId, Store, files};
use crate::engine::cleanup::{DAY, age_of};

// A copied or renamed pack can still supply objects, but cleanup only owns
// the files this writer names.
fn published_name(path: &Path) -> bool {
    let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let hex = |part: &str| part.len() == 32 && part.bytes().all(|c| c.is_ascii_hexdigit());
    name.split_once('-')
        .is_some_and(|(time, random)| hex(time) && hex(random))
}

fn temporary_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    name.strip_prefix(files::TEMP_PREFIX)
        .and_then(|s| s.split_once('-'))
        .is_some_and(|(pid, number)| pid.parse::<u32>().is_ok() && number.parse::<u64>().is_ok())
}

struct Old {
    path: Arc<Path>,
    small: bool,
}

impl Store {
    pub(in crate::engine) fn reclaim(
        &self,
        used: &mut HashSet<ObjectId>,
        now: u64,
        stop: &AtomicBool,
    ) -> io::Result<Option<usize>> {
        self.remove_pack_temps(now)?;
        let result = self.compact(used, now, stop);
        match result {
            // Never sweep with a partial mark. A damaged segment might later
            // be recovered or repaired from the workspace.
            Err(err) if unavailable(&err) => Ok(None),
            other => other,
        }
    }

    fn compact(
        &self,
        used: &mut HashSet<ObjectId>,
        now: u64,
        stop: &AtomicBool,
    ) -> io::Result<Option<usize>> {
        let paths = self.packs.paths();
        if paths.is_empty() {
            return Ok(Some(0));
        }
        let mut old = Vec::new();
        for path in paths {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let mut file = File::open(&path)?;
            let meta = file.metadata()?;
            let recent = !published_name(&path) || age_of(&meta, now)? <= DAY;
            for entry in Index::read(&mut file)? {
                if entry.kind == Kind::Recipe && (recent || used.contains(&entry.id)) {
                    let recipe = decode(entry, payload(&mut file, entry)?)?;
                    used.extend(chunks(&recipe));
                }
            }
            if !recent {
                old.push(Old {
                    path,
                    small: meta.len() < 1024 * 1024,
                });
            }
        }
        // An entirely lost pack could have held a recipe for still-live chunks.
        if !self.missing(used.iter().map(|id| (*id, None)))?.is_empty() {
            return Ok(None);
        }
        let merge = old.iter().filter(|pack| pack.small).count() >= 16;
        let mut output = None;
        let mut replaced = Vec::new();
        let mut removed = 0;
        for pack in old {
            if stop.load(Ordering::Relaxed) {
                return Ok(None);
            }
            let mut file = File::open(&pack.path)?;
            let mut entries = Index::read(&mut file)?;
            let total = entries.len();
            entries.retain(|entry| used.contains(&entry.id));
            if entries.len() == total && !(merge && pack.small) {
                continue;
            }
            removed += total - entries.len();
            entries.sort_unstable_by_key(|entry| entry.offset);
            for entry in entries {
                if stop.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                let bytes = payload(&mut file, entry)?;
                decode(entry, bytes.clone())?;
                Segment::append(
                    &mut output,
                    &self.packs,
                    entry.id,
                    entry.size,
                    entry.kind,
                    &bytes,
                )?;
            }
            replaced.push(pack.path);
        }
        if let Some(output) = output {
            output.publish(&self.packs)?;
        }
        if !replaced.is_empty() {
            self.renew_generation()?;
            for path in replaced {
                fs::remove_file(path)?;
            }
            sync_dir(&self.packs.dir)?;
            self.packs.refresh()?;
        }
        Ok(Some(removed))
    }

    fn remove_pack_temps(&self, now: u64) -> io::Result<()> {
        let entries = match fs::read_dir(&self.packs.dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        for entry in entries {
            let entry = entry?;
            if temporary_name(&entry.path())
                && entry.file_type()?.is_file()
                && age_of(&entry.metadata()?, now)? > DAY
            {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}
