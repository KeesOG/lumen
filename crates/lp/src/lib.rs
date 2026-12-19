//! Android dynamic partitions ("logical partitions", Android 10+): the `super` partition starts with LP metadata
//! that says which byte ranges of `super` make up system, vendor, product… Lumen reads it itself (D14) to map those
//! ranges with device-mapper. Layout as the format defines it (AOSP liblp `metadata_format.h`):
//!
//! - 4096 reserved bytes, then the geometry (4096 bytes) and its backup copy (4096 bytes).
//! - From 12288: `metadata_slot_count` primary metadata slots of `metadata_max_size` bytes, then as many backups.
//! - A metadata slot = header + tables (partitions, extents, groups, block devices); sizes come from the header.
//!
//! Every structure carries a SHA-256 checksum; all are verified (through `crypto`, D16) before anything is used,
//! and a damaged primary falls back to its backup, as the format intends.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::fmt;

pub const SECTOR: u64 = 512;
const RESERVED: usize = 4096;
const GEOMETRY_SIZE: usize = 4096;
const GEOMETRY_MAGIC: u32 = 0x616c_4467;
const HEADER_MAGIC: u32 = 0x414c_5030;
const HEADER_MAJOR: u16 = 10;

#[derive(Debug, PartialEq, Eq)]
pub struct Error(pub String);

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

fn err<T>(m: impl Into<String>) -> Result<T, Error> {
    Err(Error(m.into()))
}

/// Little-endian reader over a byte range; reads past the end are errors, never panics.
struct R<'a>(&'a [u8]);

impl<'a> R<'a> {
    fn bytes(&self, at: usize, n: usize) -> Result<&'a [u8], Error> {
        self.0
            .get(at..at.checked_add(n).ok_or(Error("offset overflow".into()))?)
            .ok_or(Error(format!("truncated at {at}+{n}")))
    }
    fn u16(&self, at: usize) -> Result<u16, Error> {
        self.bytes(at, 2)?.first_chunk().map(|b| u16::from_le_bytes(*b)).ok_or(Error("truncated".into()))
    }
    fn u32(&self, at: usize) -> Result<u32, Error> {
        self.bytes(at, 4)?.first_chunk().map(|b| u32::from_le_bytes(*b)).ok_or(Error("truncated".into()))
    }
    fn u64(&self, at: usize) -> Result<u64, Error> {
        self.bytes(at, 8)?.first_chunk().map(|b| u64::from_le_bytes(*b)).ok_or(Error("truncated".into()))
    }
    fn name(&self, at: usize) -> Result<String, Error> {
        let b = self.bytes(at, 36)?;
        let name = b.split(|&c| c == 0).next().unwrap_or_default();
        Ok(String::from_utf8_lossy(name).into_owned())
    }
}

/// SHA-256 over `data` with the 32 checksum bytes at `at` taken as zero: how every LP checksum is defined.
fn checksum_ok(data: &[u8], at: usize) -> bool {
    let mut copy = data.to_vec();
    let Some(sum) = copy.get_mut(at..).and_then(|b| b.first_chunk_mut::<32>()) else { return false };
    let want = *sum;
    sum.fill(0);
    crypto::sha256(&copy) == want
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub metadata_max_size: u32,
    pub metadata_slot_count: u32,
    pub logical_block_size: u32,
}

fn geometry_at(d: &[u8], at: usize) -> Result<Geometry, Error> {
    let r = R(d);
    if r.u32(at)? != GEOMETRY_MAGIC {
        return err(format!("no LP geometry at {at}"));
    }
    let size = r.u32(at.saturating_add(4))? as usize;
    if !(52..=GEOMETRY_SIZE).contains(&size) || !checksum_ok(r.bytes(at, size)?, 8) {
        return err(format!("LP geometry at {at}: bad size or checksum"));
    }
    let g = Geometry {
        metadata_max_size: r.u32(at.saturating_add(40))?,
        metadata_slot_count: r.u32(at.saturating_add(44))?,
        logical_block_size: r.u32(at.saturating_add(48))?,
    };
    if g.metadata_max_size == 0
        || !g.metadata_max_size.is_multiple_of(SECTOR as u32)
        || g.metadata_slot_count == 0
        || needed_bytes(&g).is_none()
    {
        return err(format!("LP geometry at {at}: unusable sizes {g:?}"));
    }
    Ok(g)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// `sectors` of block device `device` starting at its sector `start`.
    Linear { device: u32, start: u64 },
    /// Reads as zeros.
    Zero,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Extent {
    pub sectors: u64,
    pub target: Target,
}

pub const ATTR_READONLY: u32 = 1;
/// Block device flag (AOSP `LP_BLOCK_DEVICE_SLOT_SUFFIXED`).
const BLOCK_DEVICE_SLOT_SUFFIXED: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub attributes: u32,
    pub group: String,
    pub extents: Vec<Extent>,
}

impl Partition {
    pub fn sectors(&self) -> u64 {
        self.extents.iter().map(|e| e.sectors).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockDevice {
    /// The partition name it lives on ("super"), as the bootloader names partitions.
    pub partition: String,
    pub first_logical_sector: u64,
    pub size: u64,
    /// The name is the partition's without its slot suffix (`system` for `system_a`): phones that got dynamic
    /// partitions by an update, where the table spans the old partitions of the booted slot.
    pub slot_suffixed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Metadata {
    pub geometry: Geometry,
    pub version: (u16, u16),
    pub partitions: Vec<Partition>,
    pub block_devices: Vec<BlockDevice>,
}

impl Metadata {
    pub fn partition(&self, name: &str) -> Option<&Partition> {
        self.partitions.iter().find(|p| p.name == name)
    }
}

/// Bytes of `super` needed to read every metadata slot (primary and backup): read this much, then `parse`. The
/// sizes come from the partition: None when they don't fit in an address; the caller still checks the result
/// against the partition's size before reading that much.
pub fn needed_bytes(g: &Geometry) -> Option<usize> {
    slot_at(g, g.metadata_slot_count.checked_mul(2)?)
}

/// Where metadata copy `n` starts (primary slots first, then the backups).
fn slot_at(g: &Geometry, n: u32) -> Option<usize> {
    usize::try_from(n).ok()?.checked_mul(g.metadata_max_size as usize)?.checked_add(RESERVED + 2 * GEOMETRY_SIZE)
}

/// The geometry, from the primary copy or else the backup. `d` = at least the first 12288 bytes of `super`.
pub fn geometry(d: &[u8]) -> Result<Geometry, Error> {
    geometry_at(d, RESERVED)
        .or_else(|e| geometry_at(d, RESERVED + GEOMETRY_SIZE).map_err(|b| Error(format!("{e}; backup: {b}"))))
}

fn metadata_at(d: &[u8], at: usize, g: Geometry) -> Result<Metadata, Error> {
    let r = R(d);
    if r.u32(at)? != HEADER_MAGIC {
        return err(format!("no LP header at {at}"));
    }
    let version = (r.u16(at.saturating_add(4))?, r.u16(at.saturating_add(6))?);
    if version.0 != HEADER_MAJOR {
        return err(format!("LP metadata version {}.{} (understood: {HEADER_MAJOR}.x)", version.0, version.1));
    }
    let header_size = r.u32(at.saturating_add(8))? as usize;
    if header_size < 128 || !checksum_ok(r.bytes(at, header_size)?, 12) {
        return err(format!("LP header at {at}: bad size or checksum"));
    }
    let tables_size = r.u32(at.saturating_add(44))? as usize;
    if header_size.checked_add(tables_size).is_none_or(|n| n > g.metadata_max_size as usize) {
        return err("LP tables larger than a metadata slot");
    }
    // `at` is inside `d` (its magic was read), so these sums of u32-sized values cannot wrap.
    let tables = r.bytes(at.saturating_add(header_size), tables_size)?;
    if crypto::sha256(tables) != r.bytes(at.saturating_add(48), 32)? {
        return err(format!("LP tables at {at}: bad checksum"));
    }
    let t = R(tables);
    // Table descriptors: offset, entry count, entry size (within the tables area), checked before use.
    let desc = |i: usize, min_entry: usize| -> Result<(usize, usize, usize), Error> {
        let o = at.saturating_add(80).saturating_add(i.saturating_mul(12));
        let (off, n, size) =
            (r.u32(o)? as usize, r.u32(o.saturating_add(4))? as usize, r.u32(o.saturating_add(8))? as usize);
        if size < min_entry
            || off
                .checked_add(n.checked_mul(size).ok_or(Error("table overflow".into()))?)
                .is_none_or(|end| end > tables_size)
        {
            return err(format!("LP table {i} out of bounds"));
        }
        Ok((off, n, size))
    };
    let (po, pn, ps) = desc(0, 52)?;
    let (eo, en, es) = desc(1, 24)?;
    let (go, gn, gs) = desc(2, 48)?;
    let (bo, bn, bs) = desc(3, 64)?;
    let groups: Vec<String> =
        (0..gn).map(|i| t.name(go.saturating_add(i.saturating_mul(gs)))).collect::<Result<_, _>>()?;
    let extents: Vec<Extent> = (0..en)
        .map(|i| {
            let o = eo.saturating_add(i.saturating_mul(es));
            let sectors = t.u64(o)?;
            let target = match t.u32(o.saturating_add(8))? {
                0 => Target::Linear { device: t.u32(o.saturating_add(20))?, start: t.u64(o.saturating_add(12))? },
                1 => Target::Zero,
                k => return err(format!("extent {i}: unknown target type {k}")),
            };
            Ok(Extent { sectors, target })
        })
        .collect::<Result<_, _>>()?;
    let block_devices: Vec<BlockDevice> = (0..bn)
        .map(|i| {
            let o = bo.saturating_add(i.saturating_mul(bs));
            Ok(BlockDevice {
                first_logical_sector: t.u64(o)?,
                size: t.u64(o.saturating_add(16))?,
                partition: t.name(o.saturating_add(24))?,
                slot_suffixed: t.u32(o.saturating_add(60))? & BLOCK_DEVICE_SLOT_SUFFIXED != 0,
            })
        })
        .collect::<Result<_, Error>>()?;
    let partitions = (0..pn)
        .map(|i| {
            let o = po.saturating_add(i.saturating_mul(ps));
            let (first, n, group) = (
                t.u32(o.saturating_add(40))? as usize,
                t.u32(o.saturating_add(44))? as usize,
                t.u32(o.saturating_add(48))? as usize,
            );
            let ext = extents
                .get(first..first.saturating_add(n))
                .ok_or(Error(format!("partition {i}: extents out of range")))?;
            for e in ext {
                if let Target::Linear { device, start } = e.target {
                    let bd = block_devices
                        .get(device as usize)
                        .ok_or(Error(format!("partition {i}: no block device {device}")))?;
                    // Extents must stay inside their device and past the metadata (first_logical_sector).
                    let end = start.checked_add(e.sectors).and_then(|s| s.checked_mul(SECTOR));
                    if start < bd.first_logical_sector || end.is_none_or(|end| end > bd.size) {
                        return err(format!("partition {i}: extent outside its block device"));
                    }
                }
            }
            Ok(Partition {
                name: t.name(o)?,
                attributes: t.u32(o.saturating_add(36))?,
                group: groups.get(group).cloned().ok_or(Error(format!("partition {i}: no group {group}")))?,
                extents: ext.to_vec(),
            })
        })
        .collect::<Result<_, Error>>()?;
    Ok(Metadata { geometry: g, version, partitions, block_devices })
}

/// The metadata of `slot` (0 on A-only phones, 0/1 for _a/_b): primary copy, or its backup when damaged.
pub fn parse(d: &[u8], slot: u32) -> Result<Metadata, Error> {
    let g = geometry(d)?;
    if slot >= g.metadata_slot_count {
        return err(format!("slot {slot}: only {} metadata slots", g.metadata_slot_count));
    }
    // Both fit: the geometry was refused unless every slot's offset does (`needed_bytes`).
    let at = |n: Option<u32>| n.and_then(|n| slot_at(&g, n)).ok_or(Error("slot offset overflow".into()));
    let (primary, backup) = (at(Some(slot))?, at(g.metadata_slot_count.checked_add(slot))?);
    metadata_at(d, primary, g).or_else(|e| metadata_at(d, backup, g).map_err(|b| Error(format!("{e}; backup: {b}"))))
}

/// What [`add_partition`] found or made.
#[derive(Debug, PartialEq, Eq)]
pub struct Added {
    /// The block device (index into `Metadata::block_devices`) and the sectors on it.
    pub device: u32,
    pub start: u64,
    pub sectors: u64,
    /// What to write to the table's partition, in this order (each slot's primary copy, then its backup: a
    /// write cut short leaves the other copy whole, and a reader takes the one whose checksum holds). Byte
    /// offset, bytes. Empty when the partition was already there.
    pub writes: Vec<(u64, Vec<u8>)>,
}

/// One metadata copy as bytes: where its tables are, by the header's own descriptors.
struct Raw<'a> {
    header: &'a [u8],
    tables: &'a [u8],
    /// (offset, count, entry size) of partitions, extents, groups, block devices.
    desc: [(usize, usize, usize); 4],
}

fn raw_at(d: &[u8], at: usize, g: Geometry) -> Result<Raw<'_>, Error> {
    metadata_at(d, at, g)?; // every size and checksum below was checked by this
    let r = R(d);
    let header_size = r.u32(at.saturating_add(8))? as usize;
    let tables_size = r.u32(at.saturating_add(44))? as usize;
    let header = r.bytes(at, header_size)?;
    let tables = r.bytes(at.saturating_add(header_size), tables_size)?;
    let mut desc = [(0, 0, 0); 4];
    for (i, slot) in desc.iter_mut().enumerate() {
        let o = at.saturating_add(80).saturating_add(i.saturating_mul(12));
        *slot = (r.u32(o)? as usize, r.u32(o.saturating_add(4))? as usize, r.u32(o.saturating_add(8))? as usize);
    }
    Ok(Raw { header, tables, desc })
}

/// A new copy of `raw` with one partition of one linear extent added. Entries keep their sizes and every byte
/// this code does not know (flags of newer versions, group limits); only the two tables grow.
fn with_partition(
    raw: &Raw,
    name: &str,
    group: u32,
    device: u32,
    start: u64,
    sectors: u64,
    max: usize,
) -> Result<Vec<u8>, Error> {
    let [(po, pn, ps), (eo, en, es), (go, gn, gs), (bo, bn, bs)] = raw.desc;
    let table = |off: usize, n: usize, size: usize| -> Result<&[u8], Error> {
        R(raw.tables).bytes(off, n.checked_mul(size).ok_or(Error("table overflow".into()))?)
    };
    let small = |n: usize| u32::try_from(n).map_err(|_| Error("table too large".into()));
    let mut partition = vec![0u8; ps];
    let mut extent = vec![0u8; es];
    let put = |to: &mut [u8], at: usize, b: &[u8]| -> Result<(), Error> {
        let end = at.checked_add(b.len()).ok_or(Error("offset overflow".into()))?;
        to.get_mut(at..end).ok_or(Error("entry too small".into()))?.copy_from_slice(b);
        Ok(())
    };
    put(&mut partition, 0, name.as_bytes())?;
    put(&mut partition, 36, &ATTR_READONLY.to_le_bytes())?;
    put(&mut partition, 40, &small(en)?.to_le_bytes())?; // its extent is the new last one
    put(&mut partition, 44, &1u32.to_le_bytes())?;
    put(&mut partition, 48, &group.to_le_bytes())?;
    put(&mut extent, 0, &sectors.to_le_bytes())?;
    put(&mut extent, 8, &0u32.to_le_bytes())?; // linear
    put(&mut extent, 12, &start.to_le_bytes())?;
    put(&mut extent, 20, &device.to_le_bytes())?;
    let mut tables = Vec::new();
    let mut desc = [(0u32, 0u32, 0u32); 4];
    let parts: [(&[u8], &[u8], usize, usize); 4] = [
        (table(po, pn, ps)?, &partition, pn.saturating_add(1), ps),
        (table(eo, en, es)?, &extent, en.saturating_add(1), es),
        (table(go, gn, gs)?, &[], gn, gs),
        (table(bo, bn, bs)?, &[], bn, bs),
    ];
    for (slot, (old, new, n, size)) in desc.iter_mut().zip(parts) {
        *slot = (small(tables.len())?, small(n)?, small(size)?);
        tables.extend_from_slice(old);
        tables.extend_from_slice(new);
    }
    let mut out = raw.header.to_vec();
    put(&mut out, 12, &[0u8; 32])?;
    put(&mut out, 44, &small(tables.len())?.to_le_bytes())?;
    put(&mut out, 48, &crypto::sha256(&tables))?;
    for (i, (off, n, size)) in desc.into_iter().enumerate() {
        let o = 80usize.saturating_add(i.saturating_mul(12));
        put(&mut out, o, &off.to_le_bytes())?;
        put(&mut out, o.saturating_add(4), &n.to_le_bytes())?;
        put(&mut out, o.saturating_add(8), &size.to_le_bytes())?;
    }
    let sum = crypto::sha256(&out);
    put(&mut out, 12, &sum)?;
    out.extend_from_slice(&tables);
    if out.len() > max {
        return err(format!("no room in the metadata slot for one more partition ({} of {max} bytes)", out.len()));
    }
    out.resize(max, 0);
    Ok(out)
}

/// The first free run of `sectors` on a block device of `meta`, by the device's own alignment, that no extent
/// of any table in `all` uses. Device index and start sector.
fn free_run(all: &[Metadata], raw: &Raw, sectors: u64) -> Option<(u32, u64)> {
    let meta = all.first()?;
    let (bo, _, bs) = raw.desc.get(3).copied()?;
    for (i, bd) in meta.block_devices.iter().enumerate() {
        let device = u32::try_from(i).ok()?;
        // Alignment and its offset in bytes (0 = none), from the device's entry.
        let entry = bo.checked_add(i.checked_mul(bs)?)?;
        let align = u64::from(R(raw.tables).u32(entry.checked_add(8)?).ok()?).max(SECTOR);
        let align_off = u64::from(R(raw.tables).u32(entry.checked_add(12)?).ok()?);
        if !align.is_multiple_of(SECTOR) || !align_off.is_multiple_of(SECTOR) {
            return None;
        }
        let (align, align_off) = (align.checked_div(SECTOR)?, align_off.checked_div(SECTOR)?);
        let aligned = |s: u64| -> Option<u64> {
            // The next sector at or after `s` that is `align_off` past a multiple of `align`.
            let rem = s.checked_add(align)?.checked_sub(align_off.checked_rem(align)?)?.checked_rem(align)?;
            if rem == 0 { Some(s) } else { s.checked_add(align.checked_sub(rem)?) }
        };
        let end = bd.size.checked_div(SECTOR)?;
        let mut used: Vec<(u64, u64)> = all
            .iter()
            .flat_map(|m| &m.partitions)
            .flat_map(|p| &p.extents)
            .filter_map(|e| match e.target {
                Target::Linear { device: d, start } if d == device => Some((start, start.checked_add(e.sectors)?)),
                _ => None,
            })
            .collect();
        used.sort_unstable();
        let mut at = aligned(bd.first_logical_sector)?;
        for (start, stop) in used {
            if at.checked_add(sectors)? <= start {
                break;
            }
            at = aligned(at.max(stop))?;
        }
        if at.checked_add(sectors)? <= end {
            return Some((device, at));
        }
    }
    None
}

/// Adds the read-only partition `name` of at least `bytes` to the table of logical partitions: in every
/// metadata slot (a phone with two system slots has a table per slot; the partition is Lumen's own and the same
/// in each), on sectors that no table uses. `d` is the head of the table's partition ([`needed_bytes`]).
/// Nothing is written here: the result says what to write where. A partition of that name that is already
/// large enough, in every slot and on the same sectors, is returned as it is (`writes` empty).
///
/// Every new copy is read back with this crate's own reader before it is handed out, and must show every old
/// partition unchanged and the new one where it was put.
pub fn add_partition(d: &[u8], name: &str, bytes: u64) -> Result<Added, Error> {
    if name.is_empty() || name.len() > 35 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return err(format!("not a partition name: {name:?}"));
    }
    let g = geometry(d)?;
    let block = u64::from(g.logical_block_size).max(SECTOR);
    let sectors = bytes
        .checked_next_multiple_of(block)
        .and_then(|b| b.checked_div(SECTOR))
        .filter(|s| *s > 0)
        .ok_or(Error("partition size".into()))?;
    let slot_offset = |n: Option<u32>| n.and_then(|n| slot_at(&g, n)).ok_or(Error("slot offset overflow".into()));
    // Each slot's table as a reader takes it: the primary copy, or its backup.
    let mut raws = Vec::new();
    let mut metas = Vec::new();
    for slot in 0..g.metadata_slot_count {
        let (primary, backup) = (slot_offset(Some(slot))?, slot_offset(g.metadata_slot_count.checked_add(slot))?);
        let at = if metadata_at(d, primary, g).is_ok() { primary } else { backup };
        raws.push((raw_at(d, at, g)?, primary, backup));
        metas.push(metadata_at(d, at, g)?);
    }
    let first = metas.first().ok_or(Error("no metadata slot".into()))?;
    if metas.iter().any(|m| m.block_devices != first.block_devices) {
        return err("the slots' tables name different block devices");
    }
    let there: Vec<Option<&Partition>> = metas.iter().map(|m| m.partition(name)).collect();
    if let Some(Some(p)) = there.first() {
        let same = there.iter().all(|o| *o == Some(*p));
        return match p.extents.as_slice() {
            [Extent { sectors: have, target: Target::Linear { device, start } }] if same && *have >= sectors => {
                Ok(Added { device: *device, start: *start, sectors: *have, writes: Vec::new() })
            }
            // Too small for what it must hold now: it gets a larger run (what it held is given up; the caller
            // is about to write it anew).
            [Extent { target: Target::Linear { .. }, .. }] if same => resize(&g, &raws, &metas, name, sectors),
            _ => err(format!("a partition {name} is there already, in pieces or not the same in every slot")),
        };
    }
    if there.iter().any(Option::is_some) {
        return err(format!("a partition {name} is in some slots only"));
    }
    let (raw0, _, _) = raws.first().ok_or(Error("no metadata slot".into()))?;
    let (device, start) = free_run(&metas, raw0, sectors)
        .ok_or(Error(format!("no free run of {sectors} sectors in the table's block devices")))?;
    let mut writes = Vec::new();
    for ((raw, primary, backup), old) in raws.iter().zip(&metas) {
        // The first group is the format's "default" (no size limit of its own).
        let copy = with_partition(raw, name, 0, device, start, sectors, g.metadata_max_size as usize)?;
        // Read it back as it will lie on the partition.
        let mut check = vec![0u8; RESERVED + 2 * GEOMETRY_SIZE];
        check.extend_from_slice(&copy);
        let new = metadata_at(&check, RESERVED + 2 * GEOMETRY_SIZE, g)?;
        let added = Partition {
            name: name.to_string(),
            attributes: ATTR_READONLY,
            group: new.partitions.last().map(|p| p.group.clone()).unwrap_or_default(),
            extents: vec![Extent { sectors, target: Target::Linear { device, start } }],
        };
        let kept = new.partitions.split_last().is_some_and(|(last, rest)| *last == added && rest == old.partitions);
        if !kept || new.block_devices != old.block_devices || new.version != old.version {
            return err("the new table does not read back as the old one plus the new partition");
        }
        for at in [*primary, *backup] {
            writes.push((u64::try_from(at).map_err(|_| Error("offset".into()))?, copy.clone()));
        }
    }
    Ok(Added { device, start, sectors, writes })
}

/// One slot's raw copy and where its primary and backup lie.
type Slot<'a> = (Raw<'a>, usize, usize);

/// Gives the one-extent partition `name` a run of `sectors`, in every slot: its extent entry is rewritten,
/// nothing else. The run is chosen as for a new partition, with this partition's old sectors counted as free.
fn resize(g: &Geometry, raws: &[Slot], metas: &[Metadata], name: &str, sectors: u64) -> Result<Added, Error> {
    let without: Vec<Metadata> = metas
        .iter()
        .map(|m| Metadata {
            partitions: m.partitions.iter().filter(|p| p.name != name).cloned().collect(),
            ..m.clone()
        })
        .collect();
    let (raw0, _, _) = raws.first().ok_or(Error("no metadata slot".into()))?;
    let (device, start) = free_run(&without, raw0, sectors)
        .ok_or(Error(format!("no free run of {sectors} sectors in the table's block devices")))?;
    let max = g.metadata_max_size as usize;
    let mut writes = Vec::new();
    for ((raw, primary, backup), old) in raws.iter().zip(metas) {
        let [(po, pn, ps), (eo, _, es), ..] = raw.desc;
        // The partition's entry by name, then its (one) extent's entry.
        let mut entry = None;
        for i in 0..pn {
            let o = po
                .checked_add(i.checked_mul(ps).ok_or(Error("table overflow".into()))?)
                .ok_or(Error("offset".into()))?;
            if R(raw.tables).name(o)? == name {
                entry = Some(o);
            }
        }
        let entry = entry.ok_or(Error(format!("no partition {name}")))?;
        let first = R(raw.tables).u32(entry.saturating_add(40))? as usize;
        let at = eo
            .checked_add(first.checked_mul(es).ok_or(Error("table overflow".into()))?)
            .ok_or(Error("offset".into()))?;
        let mut tables = raw.tables.to_vec();
        let mut put = |at: usize, b: &[u8]| -> Result<(), Error> {
            let end = at.checked_add(b.len()).ok_or(Error("offset overflow".into()))?;
            tables.get_mut(at..end).ok_or(Error("extent entry out of the tables".into()))?.copy_from_slice(b);
            Ok(())
        };
        put(at, &sectors.to_le_bytes())?;
        put(at.saturating_add(8), &0u32.to_le_bytes())?;
        put(at.saturating_add(12), &start.to_le_bytes())?;
        put(at.saturating_add(20), &device.to_le_bytes())?;
        let mut copy = raw.header.to_vec();
        let mut head = |at: usize, b: &[u8]| -> Result<(), Error> {
            let end = at.checked_add(b.len()).ok_or(Error("offset overflow".into()))?;
            copy.get_mut(at..end).ok_or(Error("header too small".into()))?.copy_from_slice(b);
            Ok(())
        };
        head(12, &[0u8; 32])?;
        head(48, &crypto::sha256(&tables))?;
        let sum = crypto::sha256(&copy);
        copy.get_mut(12..44).ok_or(Error("header too small".into()))?.copy_from_slice(&sum);
        copy.extend_from_slice(&tables);
        if copy.len() > max {
            return err("metadata larger than its slot");
        }
        copy.resize(max, 0);
        // Read back: the old table, with only this partition's extent changed.
        let mut check = vec![0u8; RESERVED + 2 * GEOMETRY_SIZE];
        check.extend_from_slice(&copy);
        let new = metadata_at(&check, RESERVED + 2 * GEOMETRY_SIZE, *g)?;
        let want = Extent { sectors, target: Target::Linear { device, start } };
        let kept = new.partitions.len() == old.partitions.len()
            && new.partitions.iter().zip(&old.partitions).all(|(n, o)| {
                if o.name == name {
                    n.name == o.name
                        && n.group == o.group
                        && n.attributes == o.attributes
                        && n.extents == [want.clone()]
                } else {
                    n == o
                }
            });
        if !kept || new.block_devices != old.block_devices || new.version != old.version {
            return err("the new table does not read back as the old one with the partition's new place");
        }
        for at in [*primary, *backup] {
            writes.push((u64::try_from(at).map_err(|_| Error("offset".into()))?, copy.clone()));
        }
    }
    Ok(Added { device, start, sectors, writes })
}

#[cfg(test)]
mod tests;
