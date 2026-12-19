//! Our own ext4 formatter (D51 (1)). It runs on the phone when `userdata` holds no Lumen filesystem: at install and
//! at every factory reset, with no PC.
//!
//! The filesystem it makes:
//! - 4 KiB blocks, 32768 blocks per group, 256-byte inodes, one inode per 16 KiB.
//! - Features: sparse_super, flex_bg (16 groups), extents, a journal, and metadata_csum (crc32c on the superblock,
//!   group descriptors, bitmaps, inodes and directory blocks). `encrypt` lets fscrypt keys be set on directories
//!   (D51 (2)).
//! - Kernel support: every feature is in Linux since 4.1, so it mounts on the oldest vendor kernels (D15).
//! - Limit: block numbers are 32-bit, so the largest filesystem is 16 TiB.
//!
//! How it writes:
//! - Inode tables are left for the kernel's lazy init to zero, as mke2fs does by default.
//! - The journal is zeroed.
//! - Nothing is read back, so this module parses no foreign bytes. The layout is computed by [`plan`] and written by
//!   [`format`] through a [`Disk`].
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

pub const BLOCK: u64 = 4096;
const BS: usize = BLOCK as usize;
/// Blocks (and so block-bitmap bits) per group: one bitmap block.
const BPG: u32 = 32768;
const INODE_SIZE: usize = 256;
const INODES_PER_BLOCK: u32 = (BS / INODE_SIZE) as u32;
/// Bytes of disk per inode.
const INODE_RATIO: u64 = 16384;
const FLEX: u32 = 16;
const FLEX_LOG: u8 = 4;
const DESC: usize = 32;
const FIRST_INO: u32 = 11;
const ROOT_INO: u32 = 2;
const JOURNAL_INO: u32 = 8;
const LPF_INO: u32 = 11;
/// The smallest filesystem: 8 MiB.
const MIN_BLOCKS: u64 = 2048;
/// The smallest read-only image (no journal): 256 KiB.
const MIN_IMAGE_BLOCKS: u64 = 64;
/// Longest extent the kernel accepts as initialized.
const MAX_EXTENT: u32 = 32768;

const COMPAT_HAS_JOURNAL: u32 = 0x4;
const COMPAT_EXT_ATTR: u32 = 0x8;
const COMPAT_DIR_INDEX: u32 = 0x20;
const INCOMPAT_FILETYPE: u32 = 0x2;
const INCOMPAT_EXTENTS: u32 = 0x40;
const INCOMPAT_FLEX_BG: u32 = 0x200;
const INCOMPAT_ENCRYPT: u32 = 0x10000;
const RO_SPARSE_SUPER: u32 = 0x1;
const RO_LARGE_FILE: u32 = 0x2;
const RO_HUGE_FILE: u32 = 0x8;
const RO_DIR_NLINK: u32 = 0x20;
const RO_EXTRA_ISIZE: u32 = 0x40;
const RO_METADATA_CSUM: u32 = 0x400;

const BG_INODE_UNINIT: u16 = 0x1;
const BG_ITABLE_ZEROED: u16 = 0x4;
const INODE_FLAG_EXTENTS: u32 = 0x80000;
const EXTRA_ISIZE: u16 = 32;

/// Where bytes go. Offsets and lengths are in bytes.
pub trait Disk {
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;
    /// Writes zeros. A block device may do this faster (BLKZEROOUT).
    fn zero(&mut self, offset: u64, len: u64) -> io::Result<()> {
        let buf = vec![0u8; 1 << 20];
        let mut done = 0u64;
        while done < len {
            let part = buf.get(..usize::try_from(len.saturating_sub(done)).unwrap_or(usize::MAX)).unwrap_or(&buf);
            self.write_at(offset.saturating_add(done), part)?;
            done = done.saturating_add(part.len() as u64);
        }
        Ok(())
    }
}

impl Disk for File {
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.write_all_at(data, offset)
    }
}

/// What the caller chooses. `uuid` and `hash_seed` must be random on a real format.
pub struct Params<'a> {
    pub bytes: u64,
    pub uuid: [u8; 16],
    pub hash_seed: [u8; 16],
    /// Seconds since 1970, for the inode and superblock times.
    pub time: u32,
    pub label: &'a str,
    /// The group allowed into the reserved blocks (besides root), so system daemons keep working on a full disk.
    pub reserved_gid: u16,
    /// Zero every inode table now instead of leaving it to the kernel's lazy init.
    pub zero_inode_tables: bool,
}

/// The computed layout. Block numbers are filesystem blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub blocks: u32,
    pub groups: u32,
    pub inodes_per_group: u32,
    /// Inode-table blocks per group.
    pub itable_blocks: u32,
    pub gdt_blocks: u32,
    pub block_bitmap: Vec<u32>,
    pub inode_bitmap: Vec<u32>,
    pub inode_table: Vec<u32>,
    pub root_block: u32,
    pub lpf_block: u32,
    pub journal: (u32, u32),
    pub reserved_blocks: u32,
    /// Used block ranges (start, length), sorted and not overlapping.
    used: Vec<(u32, u32)>,
}

fn bad(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, why.to_string())
}

/// Groups 0 and 1 and the powers of 3, 5 and 7 hold a copy of the superblock and descriptors (sparse_super).
pub fn has_super(g: u32) -> bool {
    fn power_of(mut n: u32, b: u32) -> bool {
        while n > 1 && n.is_multiple_of(b) {
            n = n.checked_div(b).unwrap_or(0);
        }
        n == 1
    }
    g == 0 || power_of(g, 3) || power_of(g, 5) || power_of(g, 7)
}

/// The journal size mke2fs picks, capped at one extent.
fn journal_blocks(blocks: u32) -> u32 {
    let n = match blocks {
        0..32768 => 1024,
        32768..262144 => 4096,
        262144..524288 => 8192,
        524288..4194304 => 16384,
        _ => 32768,
    };
    n.min(MAX_EXTENT)
}

struct Alloc {
    blocks: u32,
    used: Vec<(u32, u32)>,
}

impl Alloc {
    fn mark(&mut self, start: u32, len: u32) {
        let at = self.used.partition_point(|r| r.0 < start);
        self.used.insert(at, (start, len));
    }
    /// The first free run of `len` blocks at or after `goal`, then from block 0.
    fn take(&mut self, len: u32, goal: u32) -> Option<u32> {
        let found = self.find(len, goal).or_else(|| self.find(len, 0))?;
        self.mark(found, len);
        Some(found)
    }
    fn find(&self, len: u32, goal: u32) -> Option<u32> {
        let mut at = u64::from(goal);
        for &(s, l) in &self.used {
            let (s, e) = (u64::from(s), u64::from(s).saturating_add(u64::from(l)));
            if e <= at {
                continue;
            }
            if s >= at.saturating_add(u64::from(len)) {
                break;
            }
            at = e;
        }
        (at.saturating_add(u64::from(len)) <= u64::from(self.blocks)).then_some(at as u32)
    }
}

/// Computes where everything goes on a device of `bytes` bytes.
pub fn plan(bytes: u64) -> io::Result<Layout> {
    plan_with(bytes, true, 0)
}

/// [`plan`] with or without a journal (a read-only image has none) and with room for at least `min_inodes`.
fn plan_with(bytes: u64, with_journal: bool, min_inodes: u64) -> io::Result<Layout> {
    let mut blocks = bytes / BLOCK;
    if blocks < if with_journal { MIN_BLOCKS } else { MIN_IMAGE_BLOCKS } {
        return Err(bad("ext4: smaller than 8 MiB"));
    }
    if blocks > u64::from(u32::MAX) {
        return Err(bad("ext4: larger than 16 TiB needs 64-bit block numbers"));
    }
    loop {
        let b = blocks as u32;
        let groups = b.div_ceil(BPG);
        let inodes =
            (blocks.saturating_mul(BLOCK) / INODE_RATIO).max(u64::from(FIRST_INO).saturating_mul(2)).max(min_inodes);
        let ipg =
            (inodes.div_ceil(u64::from(groups)) as u32).next_multiple_of(INODES_PER_BLOCK).clamp(INODES_PER_BLOCK, BPG);
        let itb = ipg / INODES_PER_BLOCK;
        let gdt = (groups as usize * DESC).div_ceil(BS) as u32;
        let rem = b % BPG;
        if groups > 1 && rem != 0 && rem < itb.saturating_add(gdt).saturating_add(53) {
            blocks = blocks.saturating_sub(u64::from(rem));
            continue;
        }
        let mut a = Alloc { blocks: b, used: Vec::new() };
        for g in 0..groups {
            if has_super(g) {
                a.mark(g.saturating_mul(BPG), gdt.saturating_add(1));
            }
        }
        let (mut bb, mut ib, mut it) = (Vec::new(), Vec::new(), Vec::new());
        let mut fits = true;
        for f in 0..groups.div_ceil(FLEX) {
            let g0 = f.saturating_mul(FLEX);
            let n = FLEX.min(groups.saturating_sub(g0));
            let goal = g0.saturating_mul(BPG);
            let mut take = |len, out: &mut Vec<u32>| match a.take(len, goal) {
                Some(x) => out.push(x),
                None => fits = false,
            };
            (0..n).for_each(|_| take(1, &mut bb));
            (0..n).for_each(|_| take(1, &mut ib));
            (0..n).for_each(|_| take(itb, &mut it));
        }
        let root = a.take(1, 0);
        let lpf = a.take(1, 0);
        let jlen = if with_journal { journal_blocks(b) } else { 0 };
        let journal = if with_journal { a.take(jlen, (groups / 2).saturating_mul(BPG)) } else { Some(0) };
        let (Some(root), Some(lpf), Some(journal), true) = (root, lpf, journal, fits) else {
            if groups > 1 {
                blocks = u64::from(groups.saturating_sub(1).saturating_mul(BPG));
                continue;
            }
            return Err(bad("ext4: the metadata does not fit"));
        };
        return Ok(Layout {
            blocks: b,
            groups,
            inodes_per_group: ipg,
            itable_blocks: itb,
            gdt_blocks: gdt,
            block_bitmap: bb,
            inode_bitmap: ib,
            inode_table: it,
            root_block: root,
            lpf_block: lpf,
            journal: (journal, jlen),
            reserved_blocks: (b / 100).min(32768),
            used: a.used,
        });
    }
}

/// crc32c as ext4 uses it: the given seed in, no final inversion.
pub fn crc32c(mut crc: u32, data: &[u8]) -> u32 {
    // Built by the compiler: an index out of range here cannot build.
    #[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
    const TABLE: [u32; 256] = {
        let mut t = [0u32; 256];
        let mut i = 0;
        while i < 256 {
            let mut c = i as u32;
            let mut k = 0;
            while k < 8 {
                c = if c & 1 != 0 { (c >> 1) ^ 0x82F6_3B78 } else { c >> 1 };
                k += 1;
            }
            t[i] = c;
            i += 1;
        }
        t
    };
    for &b in data {
        crc = TABLE.get(usize::from(crc as u8 ^ b)).copied().unwrap_or(0) ^ (crc >> 8);
    }
    crc
}

/// `bytes` into `b` at `at`. The callers write into buffers they sized for it; what would not fit is left out
/// (no panic: release builds abort on one).
fn put(b: &mut [u8], at: usize, bytes: &[u8]) {
    if let Some(d) = at.checked_add(bytes.len()).and_then(|end| b.get_mut(at..end)) {
        d.copy_from_slice(bytes);
    }
}
fn put8(b: &mut [u8], at: usize, v: u8) {
    put(b, at, &[v]);
}
fn put16(b: &mut [u8], at: usize, v: u16) {
    put(b, at, &v.to_le_bytes());
}
fn put32(b: &mut [u8], at: usize, v: u32) {
    put(b, at, &v.to_le_bytes());
}

fn set_bits(map: &mut [u8], from: u32, to: u32) {
    for i in from..to {
        if let Some(m) = map.get_mut((i / 8) as usize) {
            *m |= 1 << (i % 8);
        }
    }
}

impl Layout {
    fn group_len(&self, g: u32) -> u32 {
        self.blocks.saturating_sub(g.saturating_mul(BPG)).min(BPG)
    }

    /// The block bitmap of group `g` and its count of free blocks.
    fn block_bitmap_of(&self, g: u32) -> (Vec<u8>, u32) {
        let mut map = vec![0u8; BS];
        let (start, len) = (g.saturating_mul(BPG), self.group_len(g));
        for &(s, l) in &self.used {
            let (a, b) = (s.max(start), s.saturating_add(l).min(start.saturating_add(len)));
            if a < b {
                set_bits(&mut map, a.saturating_sub(start), b.saturating_sub(start));
            }
        }
        let used: u32 = map.iter().map(|b| b.count_ones()).sum();
        set_bits(&mut map, len, BPG);
        (map, len.saturating_sub(used))
    }
}

/// One inode, checksummed.
struct Inode {
    mode: u16,
    links: u16,
    size: u64,
    blocks: u32,
    /// Runs (start, length) holding the file's blocks in order: at most [`IN_INODE_EXTENTS`].
    extents: Vec<(u32, u32)>,
}

/// Extents an inode holds itself (no extent tree): 4 runs of up to [`MAX_EXTENT`] blocks.
const IN_INODE_EXTENTS: usize = 4;

fn inode_bytes(ino: u32, i: &Inode, time: u32, seed: u32) -> [u8; INODE_SIZE] {
    let mut b = [0u8; INODE_SIZE];
    put16(&mut b, 0x00, i.mode);
    put32(&mut b, 0x04, i.size as u32);
    for at in [0x08, 0x0C, 0x10, 0x90] {
        put32(&mut b, at, time);
    }
    put16(&mut b, 0x1A, i.links);
    put32(&mut b, 0x1C, i.blocks.saturating_mul((BS / 512) as u32));
    if !i.extents.is_empty() || i.mode & 0o170000 != 0 {
        put32(&mut b, 0x20, INODE_FLAG_EXTENTS);
        // Extent header: magic, entries, max, depth 0; then the extents (logical block, length, start).
        put16(&mut b, 0x28, 0xF30A);
        put16(&mut b, 0x2A, i.extents.len() as u16);
        put16(&mut b, 0x2C, IN_INODE_EXTENTS as u16);
        let mut logical = 0u32;
        for (k, &(start, len)) in i.extents.iter().take(IN_INODE_EXTENTS).enumerate() {
            let at = k.saturating_mul(12).saturating_add(0x34);
            put32(&mut b, at, logical);
            put16(&mut b, at.saturating_add(4), len as u16);
            put32(&mut b, at.saturating_add(8), start);
            logical = logical.saturating_add(len);
        }
    }
    put32(&mut b, 0x6C, (i.size >> 32) as u32);
    put16(&mut b, 0x80, EXTRA_ISIZE);
    let mut c = crc32c(seed, &ino.to_le_bytes());
    c = crc32c(c, &0u32.to_le_bytes());
    c = crc32c(c, &b);
    put16(&mut b, 0x7C, c as u16);
    put16(&mut b, 0x82, (c >> 16) as u16);
    b
}

/// A directory block: entries (inode, name), the last stretched to the checksum tail. All directories.
fn dir_block(ino: u32, entries: &[(u32, &str)], seed: u32) -> Vec<u8> {
    let typed: Vec<(u32, &str, u8)> = entries.iter().map(|&(i, n)| (i, n, FT_DIR)).collect();
    dir_block_typed(ino, &typed, seed)
}

const FT_FILE: u8 = 1;
const FT_DIR: u8 = 2;
/// Bytes a directory block holds for entries (the rest is the checksum tail).
const DIR_ROOM: usize = BS - 12;

fn dir_entry_len(name: &str) -> usize {
    name.len().saturating_add(8).checked_next_multiple_of(4).unwrap_or(usize::MAX)
}

/// A directory block from entries (inode, name, file type) that fit in [`DIR_ROOM`].
fn dir_block_typed(ino: u32, entries: &[(u32, &str, u8)], seed: u32) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    let tail = DIR_ROOM;
    let mut at = 0;
    if entries.is_empty() {
        put16(&mut b, 4, tail as u16); // one empty entry spanning the block
    }
    for (n, &(child, name, kind)) in entries.iter().enumerate() {
        let last = n.saturating_add(1) == entries.len();
        let len = if last { tail.saturating_sub(at) } else { dir_entry_len(name) };
        put32(&mut b, at, child);
        put16(&mut b, at.saturating_add(4), len as u16);
        put8(&mut b, at.saturating_add(6), name.len() as u8);
        put8(&mut b, at.saturating_add(7), kind);
        put(&mut b, at.saturating_add(8), name.as_bytes());
        at = at.saturating_add(len);
    }
    put16(&mut b, tail + 4, 12);
    put8(&mut b, tail + 7, 0xDE);
    let mut c = crc32c(seed, &ino.to_le_bytes());
    c = crc32c(c, &0u32.to_le_bytes());
    c = crc32c(c, b.get(..tail).unwrap_or_default());
    put32(&mut b, tail + 8, c);
    b
}

/// The jbd2 superblock (big-endian): a clean, empty journal.
fn journal_super(len: u32, uuid: &[u8; 16]) -> Vec<u8> {
    let mut b = vec![0u8; BS];
    let mut be = |at: usize, v: u32| put(&mut b, at, &v.to_be_bytes());
    be(0x00, 0xC03B_3998);
    be(0x04, 4); // superblock v2
    be(0x0C, BLOCK as u32);
    be(0x10, len);
    be(0x14, 1); // first log block
    be(0x18, 1); // first sequence
    be(0x40, 1); // users
    put(&mut b, 0x30, uuid);
    b
}

/// Formats `disk` (of `p.bytes` bytes) as ext4. Returns the layout written.
pub fn format(disk: &mut impl Disk, p: &Params) -> io::Result<Layout> {
    let l = plan(p.bytes)?;
    if p.label.len() > 16 {
        return Err(bad("ext4: the label is longer than 16 bytes"));
    }
    let seed = crc32c(!0, &p.uuid);
    let block = |n: u32| u64::from(n) * BLOCK;

    // Inode tables: zeroed now, or only the first block of group 0 (inodes 1-16) written below.
    if p.zero_inode_tables {
        for &t in &l.inode_table {
            disk.zero(block(t), u64::from(l.itable_blocks) * BLOCK)?;
        }
    }
    let mut table = vec![0u8; BS];
    let time = p.time;
    let (jstart, jlen) = l.journal;
    for ino in 1..=FIRST_INO {
        let i = match ino {
            ROOT_INO => Inode { mode: 0o040755, links: 3, size: BLOCK, blocks: 1, extents: vec![(l.root_block, 1)] },
            LPF_INO => Inode { mode: 0o040700, links: 2, size: BLOCK, blocks: 1, extents: vec![(l.lpf_block, 1)] },
            JOURNAL_INO => {
                Inode { mode: 0o100600, links: 1, size: block(jlen), blocks: jlen, extents: vec![(jstart, jlen)] }
            }
            _ => Inode { mode: 0, links: 0, size: 0, blocks: 0, extents: Vec::new() },
        };
        let at = (ino.saturating_sub(1) as usize).saturating_mul(INODE_SIZE);
        put(&mut table, at, &inode_bytes(ino, &i, time, seed));
    }
    let first_table = *l.inode_table.first().ok_or(bad("ext4: no inode table"))?;
    disk.write_at(block(first_table), &table)?;

    // Directories.
    disk.write_at(block(l.root_block), &dir_block(ROOT_INO, &[(2, "."), (2, ".."), (LPF_INO, "lost+found")], seed))?;
    disk.write_at(block(l.lpf_block), &dir_block(LPF_INO, &[(LPF_INO, "."), (ROOT_INO, "..")], seed))?;

    // Journal.
    disk.zero(block(jstart), block(jlen))?;
    disk.write_at(block(jstart), &journal_super(jlen, &p.uuid))?;

    let meta = Meta {
        uuid: p.uuid,
        hash_seed: p.hash_seed,
        time,
        label: p.label,
        reserved_gid: p.reserved_gid,
        zeroed: p.zero_inode_tables,
        last_ino: FIRST_INO,
        dirs: &[2],
    };
    write_meta(disk, &l, &meta)?;
    Ok(l)
}

/// What the bitmaps, descriptors and superblock record beyond the layout.
struct Meta<'a> {
    uuid: [u8; 16],
    hash_seed: [u8; 16],
    time: u32,
    label: &'a str,
    reserved_gid: u16,
    /// Every inode table is zeroed.
    zeroed: bool,
    /// Inodes 1..=last_ino are in use (they are given out in order).
    last_ino: u32,
    /// Directories per group.
    dirs: &'a [u16],
}

/// Bitmaps, group descriptors, and the superblock with its copies.
fn write_meta(disk: &mut impl Disk, l: &Layout, meta: &Meta) -> io::Result<()> {
    let seed = crc32c(!0, &meta.uuid);
    let ipg = l.inodes_per_group;
    let block = |n: u32| u64::from(n) * BLOCK;
    // Bitmaps and descriptors.
    let mut gdt = vec![0u8; l.gdt_blocks as usize * BS];
    let mut free_blocks = 0u64;
    for g in 0..l.groups {
        let (bmap, free) = l.block_bitmap_of(g);
        free_blocks = free_blocks.saturating_add(u64::from(free));
        let mut imap = vec![0u8; BS];
        let used_inodes = meta.last_ino.saturating_sub(g.saturating_mul(ipg)).min(ipg);
        let free_inodes = ipg.saturating_sub(used_inodes);
        set_bits(&mut imap, 0, used_inodes);
        set_bits(&mut imap, ipg, BPG);
        let gi = g as usize;
        let (Some(&bb), Some(&ib), Some(&it)) = (l.block_bitmap.get(gi), l.inode_bitmap.get(gi), l.inode_table.get(gi))
        else {
            return Err(bad("ext4: a group without its tables"));
        };
        disk.write_at(block(bb), &bmap)?;
        disk.write_at(block(ib), &imap)?;

        let Some(d) = gdt.get_mut(gi.saturating_mul(DESC)..).and_then(|d| d.get_mut(..DESC)) else {
            return Err(bad("ext4: the descriptor table is too small"));
        };
        put32(d, 0x00, bb);
        put32(d, 0x04, ib);
        put32(d, 0x08, it);
        put16(d, 0x0C, free as u16);
        put16(d, 0x0E, free_inodes as u16);
        put16(d, 0x10, meta.dirs.get(g as usize).copied().unwrap_or(0));
        let mut flags = if used_inodes == 0 { BG_INODE_UNINIT } else { 0 };
        if meta.zeroed {
            flags |= BG_ITABLE_ZEROED;
        }
        put16(d, 0x12, flags);
        put16(d, 0x18, crc32c(seed, bmap.get(..BPG as usize / 8).unwrap_or(&bmap)) as u16);
        put16(d, 0x1A, crc32c(seed, imap.get(..ipg as usize / 8).unwrap_or(&imap)) as u16);
        put16(d, 0x1C, free_inodes as u16);
        let mut c = crc32c(seed, &g.to_le_bytes());
        c = crc32c(c, d); // the checksum field is still zero: hashed as zeros, as the kernel does
        put16(d, 0x1E, c as u16);
    }

    // Superblock, then a copy with its descriptors in every group that holds one.
    let inodes = ipg.saturating_mul(l.groups);
    let mut sb = [0u8; 1024];
    put32(&mut sb, 0x00, inodes);
    put32(&mut sb, 0x04, l.blocks);
    put32(&mut sb, 0x08, l.reserved_blocks);
    put32(&mut sb, 0x0C, free_blocks as u32);
    put32(&mut sb, 0x10, inodes.saturating_sub(meta.last_ino));
    put32(&mut sb, 0x18, 2); // 1024 << 2
    put32(&mut sb, 0x1C, 2);
    put32(&mut sb, 0x20, BPG);
    put32(&mut sb, 0x24, BPG);
    put32(&mut sb, 0x28, ipg);
    let time = meta.time;
    put32(&mut sb, 0x30, time);
    put16(&mut sb, 0x36, 0xFFFF);
    put16(&mut sb, 0x38, 0xEF53);
    put16(&mut sb, 0x3A, 1); // clean
    put16(&mut sb, 0x3C, 1); // errors: continue
    put32(&mut sb, 0x40, time);
    put32(&mut sb, 0x4C, 1); // dynamic revision
    put16(&mut sb, 0x52, meta.reserved_gid);
    put32(&mut sb, 0x54, FIRST_INO);
    put16(&mut sb, 0x58, INODE_SIZE as u16);
    let journal = if l.journal.1 > 0 { COMPAT_HAS_JOURNAL } else { 0 };
    put32(&mut sb, 0x5C, journal | COMPAT_EXT_ATTR | COMPAT_DIR_INDEX);
    put32(&mut sb, 0x60, INCOMPAT_FILETYPE | INCOMPAT_EXTENTS | INCOMPAT_FLEX_BG | INCOMPAT_ENCRYPT);
    put32(
        &mut sb,
        0x64,
        RO_SPARSE_SUPER | RO_LARGE_FILE | RO_HUGE_FILE | RO_DIR_NLINK | RO_EXTRA_ISIZE | RO_METADATA_CSUM,
    );
    sb[0x68..0x78].copy_from_slice(&meta.uuid);
    let label = meta.label.as_bytes();
    put(&mut sb, 0x78, label.get(..16).unwrap_or(label));
    sb[0xEC..0xFC].copy_from_slice(&meta.hash_seed);
    sb[0xFC] = 1; // half_md4
    put32(&mut sb, 0x100, 0x000C); // user_xattr, acl
    put32(&mut sb, 0x108, time);
    let (jstart, jlen) = l.journal;
    if jlen > 0 {
        put32(&mut sb, 0xE0, JOURNAL_INO);
        sb[0xFD] = 1; // s_jnl_blocks holds a copy of the journal inode's blocks
        // s_jnl_blocks: i_block[0..15], then size high, size low.
        let j = Inode { mode: 0, links: 0, size: 0, blocks: 0, extents: vec![(jstart, jlen)] };
        let jnode = inode_bytes(JOURNAL_INO, &j, 0, 0);
        sb[0x10C..0x10C + 60].copy_from_slice(&jnode[0x28..0x28 + 60]);
        put32(&mut sb, 0x10C + 60, (block(jlen) >> 32) as u32);
        put32(&mut sb, 0x10C + 64, block(jlen) as u32);
    }
    put16(&mut sb, 0x15C, EXTRA_ISIZE);
    put16(&mut sb, 0x15E, EXTRA_ISIZE);
    put32(&mut sb, 0x160, 0x1); // signed directory hash
    sb[0x174] = FLEX_LOG;
    sb[0x175] = 1; // crc32c
    for g in (0..l.groups).filter(|&g| has_super(g)) {
        put16(&mut sb, 0x5A, (g & 0xFFFF) as u16);
        let c = crc32c(!0, &sb[..0x3FC]);
        put32(&mut sb, 0x3FC, c);
        let mut first = vec![0u8; BS];
        let at = if g == 0 { 1024 } else { 0 };
        put(&mut first, at, &sb);
        let start = g.saturating_mul(BPG);
        disk.write_at(block(start), &first)?;
        disk.write_at(block(start.saturating_add(1)), &gdt)?;
    }
    Ok(())
}

pub mod image;

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn crc32c_matches_the_standard_check_value() {
        // CRC-32C("123456789") = 0xE3069283 with the usual inversions in and out.
        assert_eq!(!crc32c(!0, b"123456789"), 0xE306_9283);
    }

    #[test]
    fn sparse_super_groups() {
        let with: Vec<u32> = (0..100).filter(|&g| has_super(g)).collect();
        assert_eq!(with, [0, 1, 3, 5, 7, 9, 25, 27, 49, 81]);
    }

    #[test]
    fn layouts_fit_and_do_not_overlap() {
        for bytes in [8 << 20, (64 << 20) + 12345, 1 << 30, (33 << 30) + (7 << 20), 23_600_000_000] {
            let l = plan(bytes).unwrap();
            assert!(u64::from(l.blocks) * BLOCK <= bytes);
            for w in l.used.windows(2) {
                assert!(w[0].0 + w[0].1 <= w[1].0, "{bytes}: {w:?}");
            }
            let last = l.used.last().unwrap();
            assert!(last.0 + last.1 <= l.blocks);
            assert_eq!(l.block_bitmap.len(), l.groups as usize);
            assert!(l.inodes_per_group.is_multiple_of(INODES_PER_BLOCK));
        }
        assert!(plan(4 << 20).is_err());
        assert!(plan(17 << 40).is_err());
    }

    /// Formats an image and has the reference checker read it (a dev-only tool on the host).
    fn checked(bytes: u64, zero: bool) {
        let dir = std::env::temp_dir().join(format!("ext4fmt-{}-{bytes}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let mut f = File::options().create(true).truncate(true).read(true).write(true).open(&dir).unwrap();
        f.set_len(bytes).unwrap();
        let p = Params {
            bytes,
            uuid: *b"lumen-test-uuid!",
            hash_seed: [7; 16],
            time: 1_765_584_000,
            label: "userdata",
            reserved_gid: 8000,
            zero_inode_tables: zero,
        };
        format(&mut f, &p).unwrap();
        drop(f);
        let run = |args: &[&str]| Command::new(args[0]).args(&args[1..]).output();
        let path = dir.to_str().unwrap();
        // -fy: exit 0 only when nothing needed fixing (-n exits 0 even with IGNORED errors).
        let fsck = || run(&["e2fsck", "-fy", path]);
        let Ok(out) = fsck() else {
            let _ = std::fs::remove_file(&dir);
            eprintln!("e2fsck not installed: format checked by layout tests only");
            return;
        };
        // The kernel-like writes of another tool must check clean too: add a directory and a file, check again.
        let w = run(&["debugfs", "-w", "-R", "mkdir apps", path]).unwrap();
        let again = fsck().unwrap();
        let _ = std::fs::remove_file(&dir);
        let text = |o: &std::process::Output| String::from_utf8_lossy(&o.stdout).to_string();
        assert_eq!(out.status.code(), Some(0), "{bytes}: e2fsck:\n{}", text(&out));
        assert!(w.status.success());
        assert_eq!(again.status.code(), Some(0), "{bytes} after mkdir:\n{}", text(&again));
    }

    #[test]
    fn small_images_check_clean() {
        checked(8 << 20, false);
        checked((64 << 20) + 12345, true);
    }

    #[test]
    fn many_flex_groups_check_clean() {
        // 41 groups: three flex groups, the last short.
        checked(((41 * 128) << 20) - (100 << 20), false);
    }
}
