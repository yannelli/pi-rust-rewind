//! An unsettled file must be hashed again, but need not be written again.

use std::fs::File;
use std::io::{self, Read, Seek};

use super::read::Input;
use super::{
    CopyError, Hasher, ObjectId, PIECE, SMALL, Store, copy_and_hash, read_piece, size_changed,
};

impl Store {
    /// `previous` is a hint, never proof that the file or its stored copy is unchanged.
    pub fn put_scanned_file(
        &self,
        source: &mut File,
        size: u64,
        buffer: &mut Vec<u8>,
        previous: Option<ObjectId>,
    ) -> Result<ObjectId, CopyError> {
        if size > SMALL
            && let Some(id) = previous
        {
            let path = self.path(&id);
            if self.batch.is_some()
                && self
                    .member(&mut Input::default(), &id, true)
                    .map_err(CopyError::Store)?
                    .is_some_and(|hit| hit.entry.size == size)
            {
                buffer.resize(PIECE, 0);
                let mut bounded = source.take(size + 1);
                let (actual, count) = copy_and_hash(&mut bounded, &mut io::sink(), buffer)?;
                if count != size {
                    return Err(CopyError::Source(size_changed()));
                }
                if actual == id {
                    return Ok(id);
                }
                source.rewind().map_err(CopyError::Source)?;
            } else if self.has(&path, Some(size)).map_err(CopyError::Store)?
                && let Ok(mut stored) = File::open(path)
            {
                buffer.resize(PIECE, 0);
                if matches_copy(source, size, &mut stored, id, buffer).map_err(CopyError::Source)? {
                    return Ok(id);
                }
                // Hash the bytes we actually write, even if the file changes between passes.
                source.rewind().map_err(CopyError::Source)?;
            }
        }
        self.put_file(source, size, buffer)
    }
}

fn matches_copy(
    source: &mut File,
    size: u64,
    stored: &mut File,
    id: ObjectId,
    buffer: &mut [u8],
) -> io::Result<bool> {
    let (current, previous) = buffer.split_at_mut(PIECE / 2);
    let mut source = source.take(size + 1);
    let mut hasher = Hasher::default();
    loop {
        let len = read_piece(&mut source, current)?;
        if source.limit() == 0 || (len == 0 && source.limit() != 1) {
            return Err(size_changed());
        }
        if len == 0 {
            return Ok(
                hasher.finish() == id && matches!(read_piece(stored, &mut previous[..1]), Ok(0))
            );
        }
        if stored.read_exact(&mut previous[..len]).is_err() || current[..len] != previous[..len] {
            return Ok(false);
        }
        hasher.update(&current[..len]);
    }
}
