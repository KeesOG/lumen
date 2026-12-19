use super::*;

const MAX: u32 = 4096;

fn put(d: &mut [u8], at: usize, b: &[u8]) {
    d[at..at + b.len()].copy_from_slice(b);
}
fn name36(s: &str) -> [u8; 36] {
    let mut n = [0u8; 36];
    n[..s.len()].copy_from_slice(s.as_bytes());
    n
}

/// A `super` image with one block device ("super", metadata in the first 1 MiB), group "main" and partitions
/// system (2 extents) and vendor; checksums computed as the format defines them.
fn image() -> Vec<u8> {
    let slots = 2u32;
    let mut d = vec![0u8; RESERVED + 2 * GEOMETRY_SIZE + 2 * slots as usize * MAX as usize];
    for at in [RESERVED, RESERVED + GEOMETRY_SIZE] {
        let mut g = vec![0u8; 52];
        put(&mut g, 0, &GEOMETRY_MAGIC.to_le_bytes());
        put(&mut g, 4, &52u32.to_le_bytes());
        put(&mut g, 40, &MAX.to_le_bytes());
        put(&mut g, 44, &slots.to_le_bytes());
        put(&mut g, 48, &4096u32.to_le_bytes());
        let sum = crypto::sha256(&g);
        put(&mut g, 8, &sum);
        put(&mut d, at, &g);
    }
    // Tables: 2 partitions (52), 3 extents (24), 1 group (48), 1 block device (64).
    let mut t = Vec::new();
    for (name, attr, first, n) in [("system", ATTR_READONLY, 0u32, 2u32), ("vendor", ATTR_READONLY, 2, 1)] {
        t.extend_from_slice(&name36(name));
        for v in [attr, first, n, 0] {
            t.extend_from_slice(&v.to_le_bytes());
        }
    }
    for (sectors, start) in [(100u64, 2048u64), (50, 4096), (80, 8192)] {
        t.extend_from_slice(&sectors.to_le_bytes());
        t.extend_from_slice(&0u32.to_le_bytes());
        t.extend_from_slice(&start.to_le_bytes());
        t.extend_from_slice(&0u32.to_le_bytes());
    }
    t.extend_from_slice(&name36("main"));
    t.extend_from_slice(&0u32.to_le_bytes());
    t.extend_from_slice(&0u64.to_le_bytes());
    t.extend_from_slice(&2048u64.to_le_bytes()); // first logical sector
    t.extend_from_slice(&[0u8; 8]); // alignment, alignment offset
    t.extend_from_slice(&(16u64 << 20).to_le_bytes()); // 16 MiB
    t.extend_from_slice(&name36("super"));
    t.extend_from_slice(&0u32.to_le_bytes());
    let mut h = vec![0u8; 128];
    put(&mut h, 0, &HEADER_MAGIC.to_le_bytes());
    put(&mut h, 4, &10u16.to_le_bytes());
    put(&mut h, 8, &128u32.to_le_bytes());
    put(&mut h, 44, &(t.len() as u32).to_le_bytes());
    put(&mut h, 48, &crypto::sha256(&t));
    for (i, (off, n, size)) in [(0u32, 2u32, 52u32), (104, 3, 24), (176, 1, 48), (224, 1, 64)].into_iter().enumerate() {
        put(&mut h, 80 + i * 12, &off.to_le_bytes());
        put(&mut h, 84 + i * 12, &n.to_le_bytes());
        put(&mut h, 88 + i * 12, &size.to_le_bytes());
    }
    let sum = crypto::sha256(&h);
    put(&mut h, 12, &sum);
    for s in 0..2 * slots as usize {
        let at = RESERVED + 2 * GEOMETRY_SIZE + s * MAX as usize;
        put(&mut d, at, &h);
        put(&mut d, at + 128, &t);
    }
    d
}

#[test]
fn parses_partitions_and_extents() {
    let d = image();
    assert_eq!(needed_bytes(&geometry(&d).unwrap()), Some(d.len()));
    let m = parse(&d, 0).unwrap();
    assert_eq!(m.version, (10, 0));
    let sys = m.partition("system").unwrap();
    assert_eq!(sys.group, "main");
    assert_eq!(sys.sectors(), 150);
    assert_eq!(sys.extents[1], Extent { sectors: 50, target: Target::Linear { device: 0, start: 4096 } });
    assert_eq!(m.partition("vendor").unwrap().extents.len(), 1);
    assert_eq!(m.block_devices[0].partition, "super");
}

#[test]
fn damaged_copies_fall_back_and_are_never_used() {
    let mut d = image();
    d[RESERVED + 50] ^= 1; // primary geometry
    let primary = RESERVED + 2 * GEOMETRY_SIZE;
    d[primary + 200] ^= 1; // primary tables of slot 0
    assert_eq!(parse(&d, 0).unwrap().partitions.len(), 2); // both backups used
    let backup = primary + 2 * MAX as usize;
    d[backup + 20] ^= 1; // and the backup header
    assert!(parse(&d, 0).unwrap_err().0.contains("checksum"));
    assert!(parse(&d, 2).is_err()); // no such slot
}

#[test]
fn extent_outside_device_is_refused() {
    let mut d = image();
    // Make vendor's extent start inside the metadata area (before first_logical_sector), then fix checksums.
    for s in 0..4 {
        let at = RESERVED + 2 * GEOMETRY_SIZE + s * MAX as usize;
        let t = at + 128;
        put(&mut d, t + 104 + 2 * 24 + 12, &8u64.to_le_bytes());
        let tables_size = u32::from_le_bytes(d[at + 44..at + 48].try_into().unwrap()) as usize;
        let sum = crypto::sha256(&d[t..t + tables_size]);
        put(&mut d, at + 48, &sum);
        d[at + 12..at + 44].fill(0);
        let hsum = crypto::sha256(&d[at..at + 128]);
        put(&mut d, at + 12, &hsum);
    }
    assert!(parse(&d, 0).unwrap_err().0.contains("outside"));
}

/// The reference phone's real metadata, when a copy was pulled (`lum pull --len 1048576 …/super`); not committed.
#[test]
fn reference_phone_super_if_present() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.private/super/head.bin");
    let Ok(d) = std::fs::read(path) else { return };
    let m = parse(&d, 0).unwrap();
    let names: Vec<&str> = m.partitions.iter().map(|p| p.name.as_str()).collect();
    assert!(names.contains(&"system") && names.contains(&"vendor"), "{names:?}");
}

/// Recomputes every checksum of `image()`'s layout after a change, so broken fields reach the table reader instead
/// of stopping at a sum.
fn fix_sums(d: &mut [u8]) {
    for at in [RESERVED, RESERVED + GEOMETRY_SIZE] {
        d[at + 8..at + 40].fill(0);
        let sum = crypto::sha256(&d[at..at + 52]);
        put(d, at + 8, &sum);
    }
    for s in 0..4 {
        let at = RESERVED + 2 * GEOMETRY_SIZE + s * MAX as usize;
        let t = at + 128;
        let size = (u32::from_le_bytes(d[at + 44..at + 48].try_into().unwrap()) as usize).min(MAX as usize - 128);
        let sum = crypto::sha256(&d[t..t + size]);
        put(d, at + 48, &sum);
        d[at + 12..at + 44].fill(0);
        let hsum = crypto::sha256(&d[at..at + 128]);
        put(d, at + 12, &hsum);
    }
}

/// docs/AUDIT.md N2: `super` comes from a partition, so any bytes: broken geometry, header or tables (checksums
/// correct, so the reader sees them) give a result or an error, never a panic or a huge allocation.
#[test]
fn broken_metadata_returns() {
    let valid = image();
    let first = RESERVED + 2 * GEOMETRY_SIZE;
    let mut rng = broken::Rng(0x0073_7570_6572);
    // Tables and header of the first copy, then the geometry.
    for (from, len) in [(first, 128 + 400), (RESERVED, 52)] {
        rng.run(&valid[from..from + len], 3000, |part| {
            let mut d = valid.clone();
            d[from..from + part.len()].copy_from_slice(part);
            fix_sums(&mut d);
            for slot in 0..3 {
                let _ = parse(&d, slot);
            }
        });
    }
    // Raw (sums broken too) and cut short.
    rng.run(&valid, 1000, |d| {
        let _ = parse(d, 0);
    });
}

/// Geometry sizes whose slots don't fit in an address are refused, so nothing sizes a read by them.
#[test]
fn slots_beyond_an_address_are_refused() {
    let mut d = image();
    for (count, max) in [(u32::MAX, 512u32), (u32::MAX / 2 + 1, 512), (u32::MAX, u32::MAX - 511)] {
        for at in [RESERVED, RESERVED + GEOMETRY_SIZE] {
            put(&mut d, at + 40, &max.to_le_bytes());
            put(&mut d, at + 44, &count.to_le_bytes());
        }
        fix_sums(&mut d);
        let g = geometry(&d);
        assert!(g.as_ref().map_or(true, |g| needed_bytes(g).is_some()), "{count} {max}: {g:?}");
        let _ = parse(&d, count - 1);
    }
}
