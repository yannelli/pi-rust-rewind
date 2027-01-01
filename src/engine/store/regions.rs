//! File regions align on content rather than offsets so an insertion need not move every cut.

#[cfg(test)]
mod tests;

const MIN: usize = 16 * 1024;
pub(super) const MAX: usize = 128 * 1024;

/// Pass at least `MAX` bytes unless at EOF. Only an empty slice returns zero.
pub(super) fn next_len(bytes: &[u8]) -> usize {
    let end = bytes.len().min(MAX);
    if end <= MIN {
        return end;
    }

    // Multiplication mixes each sliding word into the high bits. On random input the
    // first 15-bit match is about 32 KiB past MIN.
    let mut best = 0;
    let mut cut = end;
    for (i, word) in bytes[MIN - 8..end].windows(8).enumerate() {
        let value = u64::from_le_bytes(word.try_into().unwrap());
        let score = value.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        if score >= best {
            best = score;
            cut = MIN + i;
            if score.leading_ones() >= 15 {
                return cut;
            }
        }
    }
    // Periodic data may never match. The last highest score keeps regions long and
    // cuts at the same point in the pattern even after a shift.
    if end < MAX { end } else { cut }
}
