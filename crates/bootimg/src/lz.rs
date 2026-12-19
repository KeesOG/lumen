//! The search both packers share (LZ4 and deflate): where does `src` repeat bytes it had before? Hash chains over
//! every position's first bytes, the longest of up to [`DEPTH`] earlier places, one step of looking ahead.
//! It works on our own bytes (the ramdisk Lumen builds); its indexes are bounded by the loops' limits.

/// How many earlier places with the same first bytes are tried for the longest match.
const DEPTH: usize = 256;
const NONE: u32 = u32::MAX;

/// Calls `found(at, len, distance)` for each match, in order, never overlapping: `len` bytes at `at` equal the
/// bytes `distance` before them. Matches are at least `min` (3 or 4) and at most `max` long, at most `window`
/// back, start before `ends.0` and end at or before `ends.1`.
pub fn matches(
    src: &[u8],
    min: usize,
    max: usize,
    window: usize,
    ends: (usize, usize),
    mut found: impl FnMut(usize, usize, usize),
) {
    let n = src.len();
    // A place is hashed by its first `min` bytes, so it needs that many (and 4 for the read).
    let start_limit = ends.0.min(n.saturating_sub(4));
    let match_end = ends.1.min(n);
    let mask = if min >= 4 { u32::MAX } else { 0x00ff_ffff };
    let mut head = vec![NONE; 1 << 16];
    let mut prev = vec![NONE; n];
    let key = |i: usize| {
        let v = u32::from_le_bytes([src[i], src[i + 1], src[i + 2], src[i + 3]]) & mask;
        (v.wrapping_mul(2_654_435_761) >> 16) as usize
    };
    let find = |i: usize, head: &[u32], prev: &[u32]| -> (usize, usize) {
        let (mut best, mut cand) = ((0, 0), head[key(i)]);
        let end = match_end.min(i.saturating_add(max));
        for _ in 0..DEPTH {
            let c = cand as usize;
            if cand == NONE || i - c > window {
                break;
            }
            if i + best.0 < end && src[c + best.0] == src[i + best.0] {
                let len = src[c..].iter().zip(&src[i..end]).take_while(|(a, b)| a == b).count();
                if len > best.0 {
                    best = (len, i - c);
                }
            }
            cand = prev[c];
        }
        best
    };
    let mut i = 0;
    while i < start_limit {
        let m = find(i, &head, &prev);
        let h = key(i);
        prev[i] = head[h];
        head[h] = i as u32;
        if m.0 < min || (i + 1 < start_limit && find(i + 1, &head, &prev).0 > m.0) {
            i += 1;
            continue;
        }
        found(i, m.0, m.1);
        let mut j = i + 1;
        while j < (i + m.0).min(start_limit) {
            let h = key(j);
            prev[j] = head[h];
            head[h] = j as u32;
            j += 1;
        }
        i += m.0;
    }
}
