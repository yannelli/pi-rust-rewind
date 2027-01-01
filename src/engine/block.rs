//! A block is a sequence of literal runs and backward copies. The store supplies
//! the decoded size and checks the content id.

use std::cell::Cell;

const LIMIT: usize = 1024 * 1024;
const NEAR: usize = 15 * 256;
const WINDOW: usize = NEAR + 65536;
const KEEP_OUTPUT: usize = 4096;

thread_local! {
    static SCRATCH: Cell<(Vec<u32>, Vec<u8>)> = const { Cell::new((Vec::new(), Vec::new())) };
}

#[cfg(test)]
pub(crate) fn compress(data: &[u8]) -> Option<Vec<u8>> {
    with_compressed(data, |bytes| bytes.map(<[u8]>::to_vec))
}

/// Borrows the compressed bytes for one call, or passes `None` to store the block raw.
pub(crate) fn with_compressed<R>(data: &[u8], use_block: impl FnOnce(Option<&[u8]>) -> R) -> R {
    if !(5..=LIMIT).contains(&data.len()) {
        return use_block(None);
    }
    // Take both buffers so a nested compression gets its own scratch space.
    let (mut last, mut out) = SCRATCH.take();
    // Unused slots point at the first four bytes, also a valid candidate.
    last.clear();
    last.resize(data.len().next_power_of_two().min(16384), 0);
    out.clear();
    let result = use_block(encode(data, &mut last, &mut out));
    if out.capacity() > KEEP_OUTPUT {
        out = Vec::new();
    }
    SCRATCH.set((last, out));
    result
}

fn encode<'a>(data: &[u8], last: &mut [u32], out: &'a mut Vec<u8>) -> Option<&'a [u8]> {
    let shift = u32::BITS - last.len().ilog2();
    let mut literal = 0;
    let mut pos = 1;
    while pos + 4 <= data.len() {
        let key = data[pos..].first_chunk::<4>()?;
        let hash = u32::from_le_bytes(*key).wrapping_mul(0x9e37_79b1);
        let slot = &mut last[(hash >> shift) as usize];
        let prev = std::mem::replace(slot, pos as u32) as usize;
        let distance = pos - prev;
        if distance > WINDOW || data[prev..].first_chunk::<4>() != Some(key) {
            // Probe less often in long stretches of incompressible data.
            pos += 1 + ((pos - literal) / 64).min(15);
            continue;
        }
        let end = pos + 4 + common_prefix(&data[pos + 4..], &data[prev + 4..]);
        while pos > literal && pos > distance && data[pos - 1] == data[pos - distance - 1] {
            pos -= 1;
        }
        if out.is_empty() {
            out.reserve(data.len().min(KEEP_OUTPUT));
        }
        literals(out, &data[literal..pos]);
        reference(out, distance, end - pos);
        literal = end;
        pos = end;
    }
    let tail = &data[literal..];
    let encoded_len = out.len() + tail.len() + tail.len().div_ceil(128);
    if encoded_len >= data.len() {
        return None;
    }
    literals(out, tail);
    Some(out)
}

fn common_prefix(a: &[u8], b: &[u8]) -> usize {
    let mut len = 0;
    for (x, y) in a.as_chunks::<8>().0.iter().zip(b.as_chunks::<8>().0) {
        let diff = u64::from_le_bytes(*x) ^ u64::from_le_bytes(*y);
        if diff != 0 {
            return len + (diff.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    len + a[len..]
        .iter()
        .zip(&b[len..])
        .take_while(|(x, y)| x == y)
        .count()
}

fn literals(out: &mut Vec<u8>, data: &[u8]) {
    for run in data.chunks(128) {
        out.push((run.len() - 1) as u8);
        out.extend_from_slice(run);
    }
}

// 1lll_dddd: length minus four, then the high bits of distance minus one.
// All ones in either field escapes to a longer form. Distance comes first.
fn reference(out: &mut Vec<u8>, distance: usize, len: usize) {
    let tag = 0x80 | (((len - 4).min(7) as u8) << 4);
    let offset = distance - 1;
    if offset < NEAR {
        out.push(tag | (offset >> 8) as u8);
        out.push(offset as u8);
    } else {
        out.push(tag | 15);
        out.extend_from_slice(&((offset - NEAR) as u16).to_le_bytes());
    }
    if len >= 11 {
        let extra = len - 11;
        out.push(extra.min(255) as u8);
        if extra >= 255 {
            out.extend_from_slice(&((extra - 255) as u32).to_le_bytes());
        }
    }
}

fn take<const N: usize>(input: &mut &[u8]) -> Option<[u8; N]> {
    let (bytes, tail) = input.split_first_chunk()?;
    *input = tail;
    Some(*bytes)
}

pub(crate) fn decompress(mut encoded: &[u8], expected: usize) -> Option<Vec<u8>> {
    if !(1..=LIMIT).contains(&expected) {
        return None;
    }
    let mut out = Vec::with_capacity(expected);
    while let Some((&tag, tail)) = encoded.split_first() {
        encoded = tail;
        let remaining = expected - out.len();
        if tag < 128 {
            let len = usize::from(tag) + 1;
            if len > remaining {
                return None;
            }
            let (run, tail) = encoded.split_at_checked(len)?;
            out.extend_from_slice(run);
            encoded = tail;
            continue;
        }
        let high = tag & 15;
        let distance = if high < 15 {
            let [low] = take(&mut encoded)?;
            1 + usize::from(u16::from_be_bytes([high, low]))
        } else {
            NEAR + 1 + usize::from(u16::from_le_bytes(take(&mut encoded)?))
        };
        let start = out.len().checked_sub(distance)?;
        let mut len = 4 + usize::from((tag >> 4) & 7);
        if len == 11 {
            let [extra] = take(&mut encoded)?;
            len += usize::from(extra);
            if extra == 255 {
                len = len.checked_add(u32::from_le_bytes(take(&mut encoded)?) as usize)?;
            }
        }
        if len > remaining {
            return None;
        }
        // Overlapping copies double the available prefix at each step.
        while len != 0 {
            let n = len.min(out.len() - start);
            out.extend_from_within(start..start + n);
            len -= n;
        }
    }
    (out.len() == expected).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(data: &[u8]) -> Vec<u8> {
        let encoded = compress(data).expect("compressible");
        assert!(encoded.len() < data.len());
        assert_eq!(decompress(&encoded, data.len()).as_deref(), Some(data));
        assert_eq!(compress(data).as_ref(), Some(&encoded));
        encoded
    }

    #[test]
    fn nested_compression_keeps_the_outer_bytes() {
        let data = b"abc".repeat(1024);
        let first = round_trip(&data);
        let result = with_compressed(&data, |encoded| {
            round_trip(&[42; 128]);
            assert_eq!(encoded, Some(first.as_slice()));
            decompress(encoded.unwrap(), data.len())
        });
        assert_eq!(result.as_deref(), Some(data.as_slice()));
        assert_eq!(compress(&(0..=255).collect::<Vec<_>>()), None);
        assert_eq!(compress(&data), Some(first));
    }

    #[test]
    fn overlapping_matches_and_length_boundaries() {
        assert_eq!(round_trip(b"abcabcabcabc"), [2, b'a', b'b', b'c', 0xd0, 2]);
        assert_eq!(round_trip(&[7; 5]), [0, 7, 0x80, 0]);
        assert_eq!(round_trip(&[7; 11]), [0, 7, 0xe0, 0]);
        assert_eq!(round_trip(&[7; 12]), [0, 7, 0xf0, 0, 0]);
        assert_eq!(round_trip(&[7; 266]), [0, 7, 0xf0, 0, 254]);
        assert_eq!(round_trip(&[7; 267]), [0, 7, 0xf0, 0, 255, 0, 0, 0, 0]);
        assert_eq!(round_trip(&vec![0xff; LIMIT]).len(), 9);
    }

    #[test]
    fn distance_boundaries() {
        for (distance, tag) in [
            (NEAR, &[0x8e, 255][..]),
            (NEAR + 1, &[0x8f, 0, 0]),
            (WINDOW, &[0x8f, 255, 255]),
        ] {
            let mut data = vec![1; distance];
            data[..4].copy_from_slice(b"abcd");
            data.extend_from_slice(b"abcd");
            assert!(round_trip(&data).ends_with(tag));
        }
    }

    #[test]
    fn repeated_binary_data_with_literal_tails() {
        let mut seed = 12345u32;
        let mut bytes = std::iter::from_fn(|| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            Some((seed >> 24) as u8)
        });
        for size in [63, 64, 127, 128, 129, 256, 4097, 65535] {
            let mut data: Vec<_> = bytes.by_ref().take(size).collect();
            data.extend_from_within(..);
            data.extend(bytes.by_ref().take(129));
            round_trip(&data);
        }
    }

    #[test]
    fn skips_short_incompressible_and_oversized_blocks() {
        for len in 0..=4 {
            assert_eq!(compress(&[1; 4][..len]), None);
        }
        assert_eq!(compress(&(0..=255).collect::<Vec<_>>()), None);
        assert_eq!(compress(&vec![0; LIMIT + 1]), None);
        for size in [0, LIMIT + 1, usize::MAX] {
            assert_eq!(decompress(&[], size), None);
        }
    }

    #[test]
    fn rejects_truncation_trailing_input_and_invalid_copies() {
        let data = b"abcdef".repeat(100);
        let encoded = round_trip(&data);
        for end in 0..encoded.len() {
            assert_eq!(decompress(&encoded[..end], data.len()), None);
        }
        for size in [1, data.len() - 1, data.len() + 1] {
            assert_eq!(decompress(&encoded, size), None);
        }
        for suffix in [&[0][..], &[0, 1], &[0x80, 0]] {
            assert_eq!(decompress(&[&encoded, suffix].concat(), data.len()), None);
        }
        for bad in [
            &[0x80, 0][..],
            &[0, 1, 0x80, 1],
            &[0, 1, 0x8f, 0],
            &[0, 1, 0x8f, 0, 0],
            &[0, 1, 0xf0, 0, 255, 255, 255, 255, 255],
        ] {
            assert_eq!(decompress(bad, 5), None);
        }
    }

    #[test]
    fn compresses_source_and_changing_records() {
        let source = &include_bytes!("block.rs")[..3072];
        assert!(round_trip(source).len() < 3 * source.len() / 4);
        let records: String = (0..100)
            .map(|n| format!("src/file-{n}.rs mode=100644 size={} bytes\n", n * 17))
            .collect();
        assert!(round_trip(records.as_bytes()).len() < records.len() / 3);
    }
}
