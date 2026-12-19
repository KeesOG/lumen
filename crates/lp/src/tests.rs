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

/// `d` after the writes of an [`Added`], as the phone's storage would hold them.
fn written(d: &[u8], writes: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let mut d = d.to_vec();
    for (at, bytes) in writes {
        put(&mut d, *at as usize, bytes);
    }
    d
}

/// Every linear extent of every slot's table: none may share a sector with another partition's.
fn no_overlap(d: &[u8]) {
    let g = geometry(d).unwrap();
    for slot in 0..g.metadata_slot_count {
        let m = parse(d, slot).unwrap();
        let mut runs: Vec<(u32, u64, u64)> = m
            .partitions
            .iter()
            .flat_map(|p| &p.extents)
            .filter_map(|e| match e.target {
                Target::Linear { device, start } => Some((device, start, start + e.sectors)),
                Target::Zero => None,
            })
            .collect();
        runs.sort_unstable();
        for w in runs.windows(2) {
            assert!(w[0].0 != w[1].0 || w[0].2 <= w[1].1, "slot {slot}: {:?} and {:?} overlap", w[0], w[1]);
        }
    }
}

#[test]
fn a_partition_is_added_in_every_slot_on_free_sectors() {
    let d = image();
    let a = add_partition(&d, "lumen", 1 << 20).unwrap();
    // Extents in use: 2048..2148, 4096..4146, 8192..8272. The first gap of 2048 sectors starts at 4146.
    assert_eq!((a.device, a.start, a.sectors), (0, 4146, 2048));
    // Two slots, primary then backup each.
    let base = (RESERVED + 2 * GEOMETRY_SIZE) as u64;
    let at: Vec<u64> = a.writes.iter().map(|w| w.0).collect();
    assert_eq!(at, [base, base + 2 * MAX as u64, base + MAX as u64, base + 3 * MAX as u64]);
    assert!(a.writes.iter().all(|w| w.1.len() == MAX as usize));
    let new = written(&d, &a.writes);
    for slot in 0..2 {
        let (old, m) = (parse(&d, slot).unwrap(), parse(&new, slot).unwrap());
        assert_eq!(m.partitions[..2], old.partitions[..]);
        let p = m.partition("lumen").unwrap();
        assert_eq!((p.attributes, p.group.as_str(), p.sectors()), (ATTR_READONLY, "main", 2048));
        assert_eq!(m.block_devices, old.block_devices);
    }
    no_overlap(&new);
    // Asked again: it is there, nothing to write. A larger one under the same name is refused.
    let again = add_partition(&new, "lumen", 1 << 20).unwrap();
    assert_eq!((again.start, again.sectors, again.writes.len()), (4146, 2048, 0));
    // A second partition goes behind the last extent in use.
    let b = add_partition(&new, "more", 1 << 20).unwrap();
    assert_eq!(b.start, 8272);
    let two = written(&new, &b.writes);
    no_overlap(&two);
    // The first must hold more now: it moves to a run that fits (its old sectors count as free, but 4146..8192
    // is too short for 3 MiB), in every slot; nothing else changes.
    let grown = add_partition(&two, "lumen", 3 << 20).unwrap();
    assert_eq!((grown.start, grown.sectors, grown.writes.len()), (8272 + 2048, 6144, 4));
    let three = written(&two, &grown.writes);
    no_overlap(&three);
    for slot in 0..2 {
        let (old, m) = (parse(&two, slot).unwrap(), parse(&three, slot).unwrap());
        assert_eq!(m.partitions.len(), old.partitions.len());
        for (n, o) in m.partitions.iter().zip(&old.partitions) {
            assert_eq!(n.name, o.name);
            assert_eq!(n == o, o.name != "lumen");
        }
        assert_eq!(m.partition("lumen").unwrap().sectors(), 6144);
    }
    // Growing where it lies when the room behind it is free: 1.5 MiB fits from 4146 (to 7218, before 8192).
    let stay = add_partition(&new, "lumen", 3 << 19).unwrap();
    assert_eq!((stay.start, stay.sectors), (4146, 3072));
    // A partition in pieces is not this code's to resize.
    assert!(add_partition(&d, "system", 64 << 20).is_err());
}

#[test]
fn a_write_cut_short_leaves_a_table_that_reads() {
    let d = image();
    let a = add_partition(&d, "lumen", 1 << 20).unwrap();
    // Power lost anywhere in the sequence, in the middle of a copy too: every slot still reads, as the old
    // table or as the new one, never as something else.
    for done in 0..=a.writes.len() {
        for part in [0usize, 100, 2000] {
            let mut cut = written(&d, &a.writes[..done]);
            if let Some((at, bytes)) = a.writes.get(done) {
                put(&mut cut, *at as usize, &bytes[..part]);
            }
            for slot in 0..2 {
                let m = parse(&cut, slot).unwrap();
                assert!(m.partitions.len() == 2 || m.partition("lumen").is_some(), "after {done} writes + {part}");
                assert_eq!(m.partitions[..2], parse(&d, slot).unwrap().partitions[..]);
            }
        }
    }
}

#[test]
fn what_cannot_be_added_is_refused() {
    let d = image();
    // No room: the device is 16 MiB.
    assert!(add_partition(&d, "lumen", 16 << 20).is_err());
    assert!(add_partition(&d, "lumen", 0).is_err());
    assert!(add_partition(&d, "lumen", u64::MAX).is_err());
    // Names: plain ones only, at most 35 bytes.
    for name in ["", "a/b", "lu men", &"x".repeat(36), "..", "lumen\0"] {
        assert!(add_partition(&d, name, 4096).is_err(), "{name:?}");
    }
    // A table with no room for another entry (the slot is full).
    let mut full = d.clone();
    let mut n = 0;
    while let Ok(a) = add_partition(&full, &format!("p{n}"), 4096) {
        full = written(&full, &a.writes);
        n += 1;
    }
    assert!(n > 10, "{n}");
    assert_eq!(parse(&full, 0).unwrap().partitions.len(), 2 + n);
    no_overlap(&full);
    // Broken input returns.
    for at in (0..d.len()).step_by(7) {
        let mut b = d.clone();
        b[at] ^= 0x55;
        let _ = add_partition(&b, "lumen", 1 << 20);
    }
    for cut in [0, 100, 12288, 13000] {
        assert!(add_partition(&d[..cut], "lumen", 1 << 20).is_err());
    }
}

/// Real tables: the reference phone's (a head of `super` kept by the maintainer) and the corpus phones that ship
/// one (`super_empty.img`: the geometry, then one slot, which fastboot writes to every slot).
#[test]
fn real_tables_if_present() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../.private");
    let mut heads: Vec<(String, Vec<u8>)> = Vec::new();
    if let Ok(d) = std::fs::read(format!("{root}/super/head.bin")) {
        heads.push(("reference phone".into(), d));
    }
    for e in std::fs::read_dir(format!("{root}/corpus")).into_iter().flatten().flatten() {
        let Ok(file) = std::fs::read(e.path().join("images/super_empty.img")) else { continue };
        let (geo, meta) = file.split_at(4096);
        let mut d = vec![0u8; 4096];
        d.extend_from_slice(geo);
        d.extend_from_slice(geo);
        let g = geometry(&d).unwrap();
        for _ in 0..2 * g.metadata_slot_count {
            let mut slot = meta.to_vec();
            slot.resize(g.metadata_max_size as usize, 0);
            d.extend_from_slice(&slot);
        }
        heads.push((e.file_name().to_string_lossy().into_owned(), d));
    }
    for (name, d) in heads {
        let g = geometry(&d).unwrap();
        let old = parse(&d, 0).unwrap();
        let a = add_partition(&d, "lumen_test", 64 << 20).unwrap_or_else(|e| panic!("{name}: {e}"));
        let new = written(&d, &a.writes);
        for slot in 0..g.metadata_slot_count {
            let m = parse(&new, slot).unwrap();
            assert_eq!(m.partitions[..m.partitions.len() - 1], parse(&d, slot).unwrap().partitions[..], "{name}");
            assert_eq!(m.partition("lumen_test").unwrap().sectors(), 64 << 11, "{name}");
        }
        no_overlap(&new);
        println!(
            "{name}: v{}.{}, {} slots, {} partitions; a new one at sector {} of device {}",
            old.version.0,
            old.version.1,
            g.metadata_slot_count,
            old.partitions.len(),
            a.start,
            a.device
        );
    }
}
