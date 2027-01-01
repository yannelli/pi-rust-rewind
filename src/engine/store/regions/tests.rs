use super::{MAX, MIN, next_len};

fn split(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut parts = Vec::new();
    while !bytes.is_empty() {
        let end = bytes.len().min(MAX);
        let len = next_len(&bytes[..end]);
        assert_eq!(len, next_len(bytes));
        assert!((bytes.len().min(MIN)..=end).contains(&len));
        let (part, rest) = bytes.split_at(len);
        parts.push(part);
        bytes = rest;
    }
    parts
}

#[test]
fn only_the_tail_can_be_short() {
    assert_eq!(next_len(&[]), 0);
    let zeros = vec![0; MAX * 2 + 7];
    for len in [1, MIN - 1, MIN, MIN + 1, MAX - 1, MAX, MAX + 1, zeros.len()] {
        assert_eq!(split(&zeros[..len]).concat(), &zeros[..len]);
    }
    assert_eq!(split(&zeros).last().unwrap().len(), 7);
}

fn check_insertions(bytes: &[u8]) {
    let before = split(bytes);
    for at in [0, bytes.len() / 2, bytes.len()] {
        let changed = [&bytes[..at], b"\0\xffshifted\0\xf0", &bytes[at..]].concat();
        let after = split(&changed);
        assert_eq!(after.concat(), changed);
        let shared: usize = after
            .iter()
            .filter(|part| before.contains(part))
            .map(|part| part.len())
            .sum();
        assert!(shared + 2 * MAX >= bytes.len(), "{shared} reused at {at}");
    }
}

#[test]
fn shifted_binary_data_finds_the_same_cuts() {
    let mut seed = 42u64;
    let bytes: Vec<u8> = (0..4 * 1024 * 1024)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed as u8
        })
        .collect();
    check_insertions(&bytes);
}

#[test]
fn shifted_patterns_realign_without_a_strong_match() {
    check_insertions(&b"\0\xffhello\n".repeat(MAX));
    let pattern: Vec<u8> = (0..=255).collect();
    check_insertions(&pattern.repeat(MAX / 32));
}
