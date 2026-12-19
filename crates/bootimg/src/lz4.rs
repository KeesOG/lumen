//! LZ4 blocks and the "legacy" frame (magic 0x184C2102), written from the format description (D14). It is the
//! packing of the ramdisks on GKI phones, and the one the kernel's own unpacker reads (`lib/decompress_unlz4.c`):
//! chunks of at most 8 MiB, each a `u32` size and one LZ4 block.
//!
//! The reader takes a vendor's ramdisk (foreign bytes): total, nothing in it can panic or allocate past `max`.

/// The frame's first four bytes.
pub const LEGACY_MAGIC: [u8; 4] = [0x02, 0x21, 0x4c, 0x18];
/// The most a chunk unpacks to (the kernel's buffer: `LZ4_DEFAULT_UNCOMPRESSED_CHUNK_SIZE`).
pub const CHUNK: usize = 8 << 20;

/// An LZ4 frame's first four bytes.
pub const FRAME_MAGIC: [u8; 4] = [0x04, 0x22, 0x4d, 0x18];

/// How a frame was made (what [`frame`] needs to make one the same way).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// The largest block: 4 = 64 KiB, 5 = 256 KiB, 6 = 1 MiB, 7 = 4 MiB.
    pub block_size: u8,
    pub content_checksum: bool,
}

pub use read::{decompress_block, unframe, unlegacy};
pub use write::{compress_block, frame, legacy};

/// xxHash32 with seed 0, the checksum of LZ4 frames (from its specification). Total: any bytes.
pub fn xxh32(data: &[u8]) -> u32 {
    const P: [u32; 5] = [2_654_435_761, 2_246_822_519, 3_266_489_917, 668_265_263, 374_761_393];
    let round = |acc: u32, word: u32| acc.wrapping_add(word.wrapping_mul(P[1])).rotate_left(13).wrapping_mul(P[0]);
    let word = |b: &[u8]| b.first_chunk::<4>().map_or(0, |c| u32::from_le_bytes(*c));
    let (stripes, mut rest) = data.as_chunks::<16>();
    let mut h = if stripes.is_empty() {
        P[4]
    } else {
        let mut v = [P[0].wrapping_add(P[1]), P[1], 0, 0u32.wrapping_sub(P[0])];
        for stripe in stripes {
            for (acc, w) in v.iter_mut().zip(stripe.chunks(4)) {
                *acc = round(*acc, word(w));
            }
        }
        v[0].rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18))
    };
    h = h.wrapping_add(data.len() as u32);
    while let Some((w, tail)) = rest.split_first_chunk::<4>() {
        h = h.wrapping_add(u32::from_le_bytes(*w).wrapping_mul(P[2])).rotate_left(17).wrapping_mul(P[3]);
        rest = tail;
    }
    for &b in rest {
        h = h.wrapping_add(u32::from(b).wrapping_mul(P[4])).rotate_left(11).wrapping_mul(P[0]);
    }
    h ^= h >> 15;
    h = h.wrapping_mul(P[1]);
    h ^= h >> 13;
    h = h.wrapping_mul(P[2]);
    h ^ (h >> 16)
}

#[cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
mod read {
    use super::{CHUNK, FRAME_MAGIC, Frame, LEGACY_MAGIC};

    /// A length with its extension bytes (each 255 means "more").
    fn length(src: &[u8], at: &mut usize, nibble: u8) -> Result<usize, String> {
        let mut n = usize::from(nibble);
        if nibble == 15 {
            loop {
                let b = *src.get(*at).ok_or("LZ4: a length runs past the block")?;
                *at = at.checked_add(1).ok_or("LZ4: offset overflow")?;
                n = n.checked_add(usize::from(b)).ok_or("LZ4: length overflow")?;
                if b != 255 {
                    break;
                }
            }
        }
        Ok(n)
    }

    /// Unpacks one LZ4 block to at most `max` bytes.
    pub fn decompress_block(src: &[u8], max: usize) -> Result<Vec<u8>, String> {
        let mut out: Vec<u8> = Vec::new();
        decode(src, &mut out, max)?;
        Ok(out)
    }

    /// Unpacks one block onto the end of `out` (a block of a frame may repeat bytes of the blocks before it);
    /// `out` never grows past `max`.
    fn decode(src: &[u8], out: &mut Vec<u8>, max: usize) -> Result<(), String> {
        let mut at = 0usize;
        while let Some(&token) = src.get(at) {
            at = at.checked_add(1).ok_or("LZ4: offset overflow")?;
            let lit = length(src, &mut at, token >> 4)?;
            let end = at.checked_add(lit).ok_or("LZ4: offset overflow")?;
            let bytes = src.get(at..end).ok_or("LZ4: literals run past the block")?;
            if out.len().checked_add(lit).is_none_or(|n| n > max) {
                return Err(format!("LZ4: the block unpacks to more than {max} bytes"));
            }
            out.extend_from_slice(bytes);
            at = end;
            if at == src.len() {
                return Ok(()); // the last sequence has literals only
            }
            let off = src.get(at..).and_then(|s| s.first_chunk::<2>()).ok_or("LZ4: the block ends in a match")?;
            let off = usize::from(u16::from_le_bytes(*off));
            at = at.checked_add(2).ok_or("LZ4: offset overflow")?;
            let len = length(src, &mut at, token & 15)?.checked_add(4).ok_or("LZ4: length overflow")?;
            let from = out.len().checked_sub(off).filter(|_| off != 0).ok_or("LZ4: a match points before the start")?;
            if out.len().checked_add(len).is_none_or(|n| n > max) {
                return Err(format!("LZ4: the block unpacks to more than {max} bytes"));
            }
            // A match may overlap what it writes (a run): byte by byte.
            for i in 0..len {
                let b = from.checked_add(i).and_then(|p| out.get(p).copied()).ok_or("LZ4: match out of range")?;
                out.push(b);
            }
        }
        Ok(())
    }

    /// Unpacks an LZ4 frame (magic 0x184D2204; some makers pack their kernel so) that starts `src`, to at most
    /// `max` bytes. Also returns how many bytes of `src` the frame took (a kernel has its device trees right
    /// behind it) and how it was made. The content checksum is checked when the frame has one.
    pub fn unframe(src: &[u8], max: usize) -> Result<(Vec<u8>, usize, Frame), String> {
        if src.get(..4) != Some(FRAME_MAGIC.as_slice()) {
            return Err("not an LZ4 frame".into());
        }
        let (flg, bd) = (*src.get(4).ok_or("LZ4 frame: cut short")?, *src.get(5).ok_or("LZ4 frame: cut short")?);
        if flg >> 6 != 1 {
            return Err("LZ4 frame: unknown version".into());
        }
        let frame = Frame { block_size: (bd >> 4) & 7, content_checksum: flg & 4 != 0 };
        // The descriptor: FLG, BD, the content size (8 bytes) and dictionary id (4) when flagged, its checksum.
        let mut at = 7usize;
        if flg & 8 != 0 {
            at = at.checked_add(8).ok_or("LZ4 frame: offset overflow")?;
        }
        if flg & 1 != 0 {
            at = at.checked_add(4).ok_or("LZ4 frame: offset overflow")?;
        }
        let mut out = Vec::new();
        loop {
            let word = src.get(at..).and_then(|s| s.first_chunk::<4>()).ok_or("LZ4 frame: no end mark")?;
            let word = u32::from_le_bytes(*word);
            at = at.checked_add(4).ok_or("LZ4 frame: offset overflow")?;
            if word == 0 {
                break;
            }
            let size = usize::try_from(word & 0x7fff_ffff).map_err(|_| "LZ4 frame: block size")?;
            let end = at.checked_add(size).ok_or("LZ4 frame: offset overflow")?;
            let block = src.get(at..end).ok_or("LZ4 frame: a block runs past the end")?;
            if word >> 31 == 1 {
                if out.len().checked_add(size).is_none_or(|n| n > max) {
                    return Err(format!("LZ4 frame: unpacks to more than {max} bytes"));
                }
                out.extend_from_slice(block); // stored as it is
            } else {
                decode(block, &mut out, max)?;
            }
            at = end;
            if flg & 16 != 0 {
                at = at.checked_add(4).ok_or("LZ4 frame: offset overflow")?; // the block's checksum
            }
        }
        if frame.content_checksum {
            let sum = src.get(at..).and_then(|s| s.first_chunk::<4>()).ok_or("LZ4 frame: no content checksum")?;
            if u32::from_le_bytes(*sum) != super::xxh32(&out) {
                return Err("LZ4 frame: the content checksum does not match".into());
            }
            at = at.checked_add(4).ok_or("LZ4 frame: offset overflow")?;
        }
        Ok((out, at, frame))
    }

    /// Unpacks a legacy frame that starts `src`, to at most `max` bytes; also returns how many bytes of `src` the
    /// frame took (a ramdisk may be several frames, or be followed by padding or another archive).
    pub fn unlegacy(src: &[u8], max: usize) -> Result<(Vec<u8>, usize), String> {
        if src.get(..4) != Some(LEGACY_MAGIC.as_slice()) {
            return Err("not an LZ4 legacy frame".into());
        }
        let mut out = Vec::new();
        let mut at = 4usize;
        while let Some(word) = src.get(at..).and_then(|s| s.first_chunk::<4>()) {
            let start = at.checked_add(4).ok_or("LZ4: offset overflow")?;
            if *word == LEGACY_MAGIC {
                at = start; // the next frame of the same stream
                continue;
            }
            let size = usize::try_from(u32::from_le_bytes(*word)).map_err(|_| "LZ4: chunk size")?;
            let Some(chunk) = start.checked_add(size).and_then(|end| src.get(start..end)).filter(|_| size != 0) else {
                break; // not a chunk: the frame ended before this word
            };
            let left = max.checked_sub(out.len()).ok_or("LZ4: size overflow")?;
            out.extend_from_slice(&decompress_block(chunk, left.min(CHUNK))?);
            at = start.checked_add(size).ok_or("LZ4: offset overflow")?;
        }
        Ok((out, at))
    }
}

/// The packer works on our own bytes (the ramdisk Lumen builds); its indexes are bounded by the loops' limits.
mod write {
    use super::{CHUNK, LEGACY_MAGIC};

    fn put_length(out: &mut Vec<u8>, mut rest: usize) {
        while rest >= 255 {
            out.push(255);
            rest -= 255;
        }
        out.push(rest as u8);
    }

    /// One sequence: literals, then a match of `len` bytes `off` back (none for the last sequence).
    fn emit(out: &mut Vec<u8>, lits: &[u8], m: Option<(usize, usize)>) {
        let ml = m.map_or(0, |(len, _)| len - 4);
        out.push(((lits.len().min(15) as u8) << 4) | ml.min(15) as u8);
        if lits.len() >= 15 {
            put_length(out, lits.len() - 15);
        }
        out.extend_from_slice(lits);
        if let Some((_, off)) = m {
            out.extend_from_slice(&(off as u16).to_le_bytes());
            if ml >= 15 {
                put_length(out, ml - 15);
            }
        }
    }

    /// Packs `src` (at most [`CHUNK`] bytes for the kernel to take it) into one LZ4 block.
    pub fn compress_block(src: &[u8]) -> Vec<u8> {
        let n = src.len();
        let mut out = Vec::with_capacity(n / 2 + 16);
        // The format's ends: no match starts in the last 12 bytes, the last 5 bytes are literals.
        let ends = (n.saturating_sub(12), n.saturating_sub(5));
        let mut anchor = 0;
        crate::lz::matches(src, 4, usize::MAX, 65535, ends, |at, len, distance| {
            emit(&mut out, &src[anchor..at], Some((len, distance)));
            anchor = at + len;
        });
        emit(&mut out, &src[anchor..], None);
        out
    }

    /// `data` as an LZ4 frame made the way `how` says: blocks that stand alone, no block checksums, no content
    /// size. A block that does not get smaller is stored as it is.
    pub fn frame(data: &[u8], how: super::Frame) -> Vec<u8> {
        let size_code = how.block_size.clamp(4, 7);
        let (flg, bd) = (0x60 | (u8::from(how.content_checksum) << 2), size_code << 4);
        let mut out = super::FRAME_MAGIC.to_vec();
        out.extend_from_slice(&[flg, bd, (super::xxh32(&[flg, bd]) >> 8) as u8]);
        for chunk in data.chunks(1 << (8 + 2 * usize::from(size_code))) {
            let block = compress_block(chunk);
            if block.len() < chunk.len() {
                out.extend_from_slice(&(block.len() as u32).to_le_bytes());
                out.extend_from_slice(&block);
            } else {
                out.extend_from_slice(&(chunk.len() as u32 | 1 << 31).to_le_bytes());
                out.extend_from_slice(chunk);
            }
        }
        out.extend_from_slice(&[0; 4]);
        if how.content_checksum {
            out.extend_from_slice(&super::xxh32(data).to_le_bytes());
        }
        out
    }

    /// `data` as one legacy frame.
    pub fn legacy(data: &[u8]) -> Vec<u8> {
        let mut out = LEGACY_MAGIC.to_vec();
        for chunk in data.chunks(CHUNK) {
            let block = compress_block(chunk);
            out.extend_from_slice(&(block.len() as u32).to_le_bytes());
            out.extend_from_slice(&block);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes with repeats at many distances, runs and noise (a fixed generator: the same on every run).
    fn sample(n: usize) -> Vec<u8> {
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            match s % 4 {
                0 => out.extend(std::iter::repeat_n((s >> 8) as u8, (s >> 16) as usize % 600)),
                1 if out.len() > 70_000 => {
                    let from = out.len() - 1 - (s >> 16) as usize % 70_000;
                    let len = ((s >> 40) as usize % 300).min(out.len() - from);
                    out.extend_from_within(from..from + len);
                }
                _ => out.extend_from_slice(&s.to_le_bytes()),
            }
        }
        out.truncate(n);
        out
    }

    #[test]
    fn what_is_packed_unpacks_to_the_same_bytes() {
        for n in [0, 1, 4, 5, 11, 12, 13, 17, 64, 1000, 300_000] {
            let data = sample(n);
            let block = compress_block(&data);
            assert_eq!(decompress_block(&block, n).unwrap(), data, "{n} bytes");
            let frame = legacy(&data);
            assert_eq!(unlegacy(&frame, n).unwrap(), (data, frame.len()), "{n} bytes framed");
        }
        let data = sample(300_000);
        assert!(compress_block(&data).len() < data.len() / 2, "repeats are found");
        // A run packs to a few bytes (an overlapping match).
        assert!(compress_block(&[7u8; 100_000]).len() < 500);
    }

    #[test]
    fn frames_read_back_and_the_lz4_tool_reads_them() {
        // The checksum's published values.
        assert_eq!(xxh32(b""), 0x02CC_5D05);
        assert_eq!(xxh32(b"a"), 0x550D_7456);
        assert_eq!(xxh32(b"Nobody inspects the spammish repetition"), 0xE229_3B2F);
        let mut noise = sample(200_000);
        noise.iter_mut().enumerate().for_each(|(i, b)| *b ^= (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[3]);
        for (data, how) in [
            (sample(0), Frame { block_size: 7, content_checksum: true }),
            (sample(70_000), Frame { block_size: 4, content_checksum: true }),
            (sample(300_000), Frame { block_size: 5, content_checksum: false }),
            (noise, Frame { block_size: 4, content_checksum: true }),
        ] {
            let mut bytes = frame(&data, how);
            let len = bytes.len();
            bytes.extend_from_slice(b"\xd0\x0d\xfe\xedwhat follows a kernel");
            assert_eq!(unframe(&bytes, 1 << 20).unwrap(), (data.clone(), len, how));
            // The format's own tool (dev machines have it) reads the same bytes.
            let file = std::env::temp_dir().join(format!("lumen-lz4-{}-{}", std::process::id(), data.len()));
            std::fs::write(&file, &bytes[..len]).unwrap();
            if let Ok(out) = std::process::Command::new("lz4").arg("-dcq").arg(&file).output() {
                assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
                assert_eq!(out.stdout, data);
            }
            let _ = std::fs::remove_file(&file);
            // Broken: every cut, a changed content byte (the checksum says so), no panic.
            for cut in (0..len).step_by(len / 200 + 1) {
                assert!(unframe(&bytes[..cut], 1 << 20).is_err(), "cut at {cut}");
            }
            assert!(unframe(&bytes, data.len().saturating_sub(1)).is_err() || data.is_empty());
        }
        let data = sample(50_000);
        let mut bad = frame(&data, Frame { block_size: 7, content_checksum: true });
        let last = bad.len() - 9;
        bad[last] ^= 1;
        assert!(unframe(&bad, 1 << 20).is_err());
    }

    #[test]
    fn frames_one_after_another_and_padding_after_them() {
        let (a, b) = (sample(5000), sample(9000));
        let mut both = legacy(&a);
        both.extend(legacy(&b));
        let len = both.len();
        both.extend([0u8; 37]);
        let (out, used) = unlegacy(&both, 1 << 20).unwrap();
        assert_eq!(out, [a, b].concat());
        assert_eq!(used, len);
    }

    #[test]
    fn broken_blocks_are_refused_not_a_panic() {
        let data = sample(20_000);
        let frame = legacy(&data);
        for cut in 0..frame.len().min(3000) {
            let _ = unlegacy(&frame[..cut], 1 << 20);
        }
        let block = compress_block(&data);
        for cut in 0..block.len().min(3000) {
            let _ = decompress_block(&block[..cut], 1 << 20);
        }
        // Every byte of the start changed: an error or other bytes, never a panic or more than `max`.
        for at in 0..block.len().min(600) {
            for v in [0u8, 0x0f, 0xf0, 0xff] {
                let mut bad = block.clone();
                bad[at] = v;
                if let Ok(out) = decompress_block(&bad, 30_000) {
                    assert!(out.len() <= 30_000);
                }
            }
        }
        assert!(decompress_block(&block, 100).is_err(), "more than max");
        assert!(decompress_block(&[0x00, 1, 0], 100).is_err(), "a match before the start");
        assert!(decompress_block(&[0x10, b'a', 0, 0], 100).is_err(), "offset 0");
        assert!(unlegacy(b"nope", 10).is_err());
    }
}
