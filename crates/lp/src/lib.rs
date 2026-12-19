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

impl R<'_> {
    fn bytes(&self, at: usize, n: usize) -> Result<&[u8], Error> {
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

#[cfg(test)]
mod tests;
