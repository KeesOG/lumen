//! gzip writer (RFC 1952, deflate RFC 1951): [`pack`] (matches found by [`crate::lz`], written with the format's
//! fixed codes) and [`store`] (no packing). No reader: Lumen only ever writes ramdisks. Every kernel with
//! CONFIG_RD_GZIP reads both (a phone whose own ramdisk is gzip has it).

pub fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

pub fn store(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3]; // deflate, no flags, mtime 0, OS = Unix
    let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(65535).collect() };
    for (i, c) in chunks.iter().enumerate() {
        out.push((i + 1 == chunks.len()) as u8);
        let n = c.len() as u16;
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&(!n).to_le_bytes());
        out.extend_from_slice(c);
    }
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// Bits written lowest first, as deflate packs them.
struct Bits {
    out: Vec<u8>,
    hold: u64,
    count: u32,
}

impl Bits {
    fn put(&mut self, value: u32, bits: u32) {
        self.hold |= u64::from(value) << self.count;
        self.count += bits;
        while self.count >= 8 {
            self.out.push(self.hold as u8);
            self.hold >>= 8;
            self.count -= 8;
        }
    }

    /// A code of the fixed tables: its bits go highest first.
    fn code(&mut self, code: u32, bits: u32) {
        self.put(code.reverse_bits() >> (32 - bits), bits);
    }

    /// A literal byte or a length symbol (257..=285), end of block (256): RFC 1951 section 3.2.6.
    fn symbol(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + (s - 144), 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xc0 + (s - 280), 8),
        }
    }
}

/// (first value, extra bits) of each length symbol from 257, and of each distance code.
const LENGTHS: [(u32, u32); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];
const DISTANCES: [(u32, u32); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

/// The last table entry whose first value is not above `v`: (its index, what is left for the extra bits, how many).
fn entry(table: &[(u32, u32)], v: u32) -> (u32, u32, u32) {
    let i = table.iter().rposition(|&(first, _)| first <= v).unwrap_or(0);
    (i as u32, v - table[i].0, table[i].1)
}

/// `data` as a gzip file, packed: one deflate block with the fixed codes.
pub fn pack(data: &[u8]) -> Vec<u8> {
    let mut b = Bits { out: vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3], hold: 0, count: 0 };
    b.put(1, 1); // the last block
    b.put(1, 2); // fixed codes
    let mut anchor = 0;
    crate::lz::matches(data, 3, 258, 32768, (data.len(), data.len()), |at, len, distance| {
        for &byte in &data[anchor..at] {
            b.symbol(u32::from(byte));
        }
        let (i, rest, extra) = entry(&LENGTHS, len as u32);
        b.symbol(257 + i);
        b.put(rest, extra);
        let (i, rest, extra) = entry(&DISTANCES, distance as u32);
        b.code(i, 5);
        b.put(rest, extra);
        anchor = at + len;
    });
    for &byte in &data[anchor..] {
        b.symbol(u32::from(byte));
    }
    b.symbol(256);
    b.put(0, 7); // to the next whole byte
    let mut out = b.out;
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn crc_reference() {
        assert_eq!(super::crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn gunzip_accepts_it() {
        // Cross-check with the host's gzip when it exists (dev machines and CI have it).
        let data: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let gz = super::store(&data);
        let dir = std::env::temp_dir().join(format!("lumen-gz-{}", std::process::id()));
        std::fs::write(&dir, &gz).unwrap();
        if let Ok(out) = std::process::Command::new("gzip").arg("-dc").arg(&dir).output() {
            assert!(out.status.success());
            assert_eq!(out.stdout, data);
        }
        let _ = std::fs::remove_file(&dir);
    }

    /// Each packed form is checked with the host's gzip (dev machines and CI have it): the format's own reader.
    #[test]
    fn what_is_packed_unpacks_with_gzip() {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut big = Vec::new();
        while big.len() < 400_000 {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            match s % 5 {
                0 => big.extend(std::iter::repeat_n((s >> 8) as u8, (s >> 16) as usize % 700)),
                1 if big.len() > 40_000 => {
                    let from = big.len() - 1 - (s >> 16) as usize % 40_000;
                    let len = ((s >> 40) as usize % 400).min(big.len() - from);
                    big.extend_from_within(from..from + len);
                }
                2 => big.extend_from_slice(b"lumen/bin/shell\0"),
                _ => big.extend_from_slice(&s.to_le_bytes()),
            }
        }
        let all: Vec<u8> = (0..=255u8).cycle().take(3000).collect();
        for data in [
            &b""[..],
            b"a",
            b"abc",
            b"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            &all,
            &big,
        ] {
            let gz = super::pack(data);
            let file = std::env::temp_dir().join(format!("lumen-gzp-{}-{}", std::process::id(), data.len()));
            std::fs::write(&file, &gz).unwrap();
            if let Ok(out) = std::process::Command::new("gzip").arg("-dc").arg(&file).output() {
                assert!(out.status.success(), "{} bytes: {}", data.len(), String::from_utf8_lossy(&out.stderr));
                assert_eq!(out.stdout, data, "{} bytes", data.len());
            }
            let _ = std::fs::remove_file(&file);
        }
        assert!(super::pack(&big).len() < big.len() * 7 / 10, "repeats are found");
        assert!(super::pack(&[7u8; 100_000]).len() < 1000);
    }
}
