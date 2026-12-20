//! Vendor edge (D78).
//!
//! The property area bionic maps read-only (`/dev/__properties__` as one file: bionic's "pre-split" layout, still
//! read by every bionic since Android 8). Vendor drivers read their settings through `__system_property_get`
//! (`ro.hardware` picks the gralloc module, for one). init writes the area at boot and changes it when its property
//! service is asked to (D76, D77).
//!
//! Layout (bionic `system_properties/prop_area.h`, `prop_info.h`), all offsets relative to the data start:
//! - header 128 bytes: bytes_used u32, serial u32, magic "PROP" 0x504f5250, version 0xfc6ed0ab, 28 reserved u32;
//! - node (`prop_bt`): namelen, prop, left, right, children (u32 each), name + NUL, 4-byte aligned. Names split on
//!   '.'; each level is a binary tree ordered by (length, bytes); the root node (namelen 0) sits at offset 0;
//! - `prop_info`: serial u32 (value length << 24), value[92], full name + NUL. Values ≥ 92 bytes ("long", ro.*
//!   only) keep an error text in `value`, flag 1<<16 in serial, and at value+56 the offset (from the prop_info) of
//!   the value string.

// init links this crate (a panic there is a kernel panic) and the area is a file other processes map.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

pub mod boot;
pub use boot::{Boot, StartCheck};

pub const PROP_VALUE_MAX: usize = 92;
const HEADER: usize = 128;
const MAGIC: u32 = 0x504f_5250;
const VERSION: u32 = 0xfc6e_d0ab;
const BT: usize = 20;
const INFO: usize = 4 + PROP_VALUE_MAX;
const LONG_FLAG: u32 = 1 << 16;
const LONG_ERROR: &[u8] = b"Must use __system_property_read_callback() to read\0";
/// bionic's area size (128 KiB).
pub const AREA_SIZE: usize = 128 * 1024;

pub struct Area {
    data: Vec<u8>,
    used: usize,
}

impl Default for Area {
    fn default() -> Self {
        Self::new()
    }
}

fn cmp(a: &[u8], b: &[u8]) -> std::cmp::Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

/// Valid property names: non-empty dot-separated parts of [A-Za-z0-9_.:@-], no empty part.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|p| !p.is_empty())
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.:@-".contains(&c))
}

/// The first data bytes: the root node (namelen 0), then bionic's dirty backup area (a value's old bytes while it
/// is rewritten in place: bionic 9+ readers read there when a serial's dirty bit is set).
const RESERVED: usize = BT + PROP_VALUE_MAX.next_multiple_of(4);

// The writer below works on init's own copy of the area. That copy was once read from a file, so it is
// checked like foreign bytes all the same: no indexing, no unchecked sums, no walk without an end.

fn wr(d: &mut [u8], at: usize, v: u32) -> Option<()> {
    put(d, at, &v.to_le_bytes())
}

fn put(d: &mut [u8], at: usize, bytes: &[u8]) -> Option<()> {
    d.get_mut(at..at.checked_add(bytes.len())?)?.copy_from_slice(bytes);
    Some(())
}

fn alloc(len: usize, used: &mut usize, size: usize) -> Option<usize> {
    let end = used.checked_add(size.checked_next_multiple_of(4)?)?;
    if end > len {
        return None;
    }
    Some(std::mem::replace(used, end))
}

fn new_node(d: &mut [u8], used: &mut usize, name: &[u8]) -> Option<usize> {
    let at = alloc(d.len(), used, BT.checked_add(name.len())?.checked_add(1)?)?;
    wr(d, at, u32::try_from(name.len()).ok()?)?;
    put(d, at.checked_add(BT)?, name)?;
    Some(at)
}

/// The links (place, value) an add made, in the order made. A reader in another process must see a link only
/// after what it points to is written (bionic's writer stores them with release order), so whoever copies an
/// add into the shared file writes the new bytes first and these links last.
type Links = Vec<(usize, u32)>;

/// The node for `part` in the tree hanging off `parent`'s children; made if missing and `used` is given.
/// `steps` bounds the walk: damaged links could form a ring.
fn child(
    d: &mut [u8],
    used: Option<&mut usize>,
    links: &mut Links,
    steps: &mut usize,
    parent: usize,
    part: &[u8],
) -> Option<usize> {
    let mut link = parent.checked_add(16)?; // children
    loop {
        *steps = steps.checked_sub(1)?;
        let cur = rd_at(d, link)? as usize;
        if cur == 0 {
            let n = new_node(d, used?, part)?;
            let v = u32::try_from(n).ok()?;
            wr(d, link, v)?;
            links.push((link, v));
            return Some(n);
        }
        let len = rd_at(d, cur)? as usize;
        let start = cur.checked_add(BT)?;
        match cmp(part, d.get(start..start.checked_add(len)?)?) {
            std::cmp::Ordering::Less => link = cur.checked_add(8)?,
            std::cmp::Ordering::Greater => link = cur.checked_add(12)?,
            std::cmp::Ordering::Equal => return Some(cur),
        }
    }
}

/// Adds `name` = `value` to the data part `d` (`used` bytes taken): the links it made. None, and nothing
/// changed, if the property exists already, the name is invalid, a non-ro value is too long, or the area is
/// full (what a failed add had made so far is taken back: bytes left half-linked would be handed out again).
fn add_in(d: &mut [u8], used: &mut usize, name: &str, value: &str) -> Option<Links> {
    if !valid_name(name) || (value.len() >= PROP_VALUE_MAX && !name.starts_with("ro.")) || value.contains('\0') {
        return None;
    }
    let before = *used;
    let mut links = Links::new();
    if try_add(d, used, &mut links, name, value).is_some() {
        return Some(links);
    }
    for (at, _) in links.iter().filter(|(at, _)| *at < before) {
        let _ = wr(d, *at, 0);
    }
    if let Some(made) = d.get_mut(before..*used) {
        made.fill(0);
    }
    *used = before;
    None
}

fn try_add(d: &mut [u8], used: &mut usize, links: &mut Links, name: &str, value: &str) -> Option<()> {
    let mut steps = d.len() / BT;
    let mut node = 0usize;
    for part in name.split('.') {
        node = child(d, Some(used), links, &mut steps, node, part.as_bytes())?;
    }
    let prop = node.checked_add(4)?;
    if rd_at(d, prop)? != 0 {
        return None;
    }
    let info = alloc(d.len(), used, INFO.checked_add(name.len())?.checked_add(1)?)?;
    let value_at = info.checked_add(4)?;
    put(d, info.checked_add(INFO)?, name.as_bytes())?;
    if value.len() < PROP_VALUE_MAX {
        wr(d, info, u32::try_from(value.len()).ok()? << 24)?;
        put(d, value_at, value.as_bytes())?;
    } else {
        let long = alloc(d.len(), used, value.len().checked_add(1)?)?;
        put(d, long, value.as_bytes())?;
        wr(d, info, (u32::try_from(LONG_ERROR.len()).ok()?.checked_sub(1)? << 24) | LONG_FLAG)?;
        put(d, value_at, LONG_ERROR)?;
        wr(d, value_at.checked_add(56)?, u32::try_from(long.checked_sub(info)?).ok()?)?;
    }
    let v = u32::try_from(info).ok()?;
    wr(d, prop, v)?;
    links.push((prop, v));
    Some(())
}

/// A u32 of a file this process did not write (foreign bytes: no indexing, no unchecked sums).
fn rd_at(d: &[u8], at: usize) -> Option<u32> {
    d.get(at..at.checked_add(4)?)?.first_chunk::<4>().map(|b| u32::from_le_bytes(*b))
}

/// The `prop_info` offset of `name` in the data part `d`, if it is there. Every step reads a link the writer
/// published; a damaged file could link nodes in a ring, so the walk stops after as many steps as nodes fit.
fn find(d: &[u8], name: &str) -> Option<usize> {
    let mut steps = d.len() / BT;
    let mut node = 0usize;
    for part in name.split('.') {
        let mut cur = rd_at(d, node.checked_add(16)?)? as usize;
        loop {
            steps = steps.checked_sub(1)?;
            if cur == 0 {
                return None;
            }
            let len = rd_at(d, cur)? as usize;
            let start = cur.checked_add(BT)?;
            match cmp(part.as_bytes(), d.get(start..start.checked_add(len)?)?) {
                std::cmp::Ordering::Less => cur = rd_at(d, cur.checked_add(8)?)? as usize,
                std::cmp::Ordering::Greater => cur = rd_at(d, cur.checked_add(12)?)? as usize,
                std::cmp::Ordering::Equal => break,
            }
        }
        node = cur;
    }
    Some(rd_at(d, node.checked_add(4)?)? as usize).filter(|&i| i != 0)
}

impl Area {
    pub fn new() -> Self {
        Area { data: vec![0; AREA_SIZE - HEADER], used: RESERVED }
    }

    /// Adds `name` = `value`. False if it exists already (first value wins, as for Android's ro.*), the name is
    /// invalid, a non-ro value is too long, or the area is full.
    pub fn add(&mut self, name: &str, value: &str) -> bool {
        add_in(&mut self.data, &mut self.used, name, value).is_some()
    }

    /// The file: header + data (bionic maps the whole file; the size is free).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(AREA_SIZE);
        out.extend_from_slice(&(self.used as u32).to_le_bytes());
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&MAGIC.to_le_bytes());
        out.extend_from_slice(&VERSION.to_le_bytes());
        out.resize(HEADER, 0);
        out.extend_from_slice(&self.data);
        out
    }
}

/// The area as processes map it, changed in place by init (its property service and its own settings).
///
/// What init believes is its own private copy ([`Truth`]); the shared file is only written, never read back.
/// The file is read-only for everyone but root, yet a maker's program that runs as root with the right to
/// override file permissions could write it: it then misleads the readers it could mislead anyway, but not
/// init: no offset init follows and no value init acts on comes from bytes another process can change.
/// So there is one writing process (init); a second one's adds would be handed out again by the first.
///
/// Writes follow bionic's writer (`SystemProperties::Update`/`Add`): a value is rewritten with the dirty bit
/// set and its old bytes in the backup area, then the serial bumped; new properties are linked in after they
/// are written; the property's serial and the area's serial are futex-woken so `__system_property_wait`
/// (libbase `WaitForProperty`) returns at once.
pub struct Live {
    map: lsys::Mapping,
    key: (u64, u64),
}

/// This process's own copy of one area file's data part, shared by every [`Live`] of that file (two
/// mappings in one process once both claimed the same free bytes and a property was lost).
struct Truth {
    /// The file (device, inode).
    key: (u64, u64),
    data: Vec<u8>,
    used: usize,
    users: usize,
}

static TRUTHS: std::sync::Mutex<Vec<Truth>> = std::sync::Mutex::new(Vec::new());

/// The largest area file taken (bionic's is 128 KiB).
const AREA_MOST: u64 = 4 << 20;

fn damaged(what: &str) -> std::io::Error {
    std::io::Error::other(format!("property area: {what}"))
}

/// The 4 bytes at `at` of the shared file as the atomic bionic's readers and waiters use.
fn atomic(m: &mut [u8], at: usize) -> Option<&std::sync::atomic::AtomicU32> {
    let p = m.get_mut(at..at.checked_add(4)?)?.as_mut_ptr().cast::<u32>();
    if !p.is_aligned() {
        return None;
    }
    // SAFETY: 4 bytes inside the mapping (checked by `get_mut`), aligned (checked), alive as long as the
    // borrow of `m`; other processes touch them only atomically (bionic's readers and futex waiters).
    Some(unsafe { std::sync::atomic::AtomicU32::from_ptr(p) })
}

impl Live {
    /// Maps `path` (`/dev/__properties__`) shared and writable; the first mapping of a file in this process
    /// reads it once into the private copy, checked.
    pub fn open(path: &str) -> std::io::Result<Live> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let meta = f.metadata()?;
        let not_one = || std::io::Error::other(format!("{path}: not a property area"));
        if !meta.is_file() || meta.len() > AREA_MOST {
            return Err(not_one());
        }
        let map = lsys::Mapping::shared(f.as_raw_fd(), meta.len() as usize)?;
        let key = (meta.dev(), meta.ino());
        let mut all = TRUTHS.lock().unwrap_or_else(|p| p.into_inner());
        match all.iter_mut().find(|t| t.key == key) {
            Some(t) => t.users = t.users.saturating_add(1),
            None => {
                let file = map.as_slice().to_vec();
                let used = rd_at(&file, 0).ok_or_else(not_one)? as usize;
                let data = file.get(HEADER..).ok_or_else(not_one)?.to_vec();
                if rd_at(&file, 8) != Some(MAGIC)
                    || rd_at(&file, 12) != Some(VERSION)
                    || used < RESERVED
                    || used > data.len()
                {
                    return Err(not_one());
                }
                all.push(Truth { key, data, used, users: 1 });
            }
        }
        Ok(Live { map, key })
    }

    /// The value of `name` as init set it.
    pub fn get(&self, name: &str) -> Option<String> {
        let all = TRUTHS.lock().unwrap_or_else(|p| p.into_inner());
        value_in(&all.iter().find(|t| t.key == self.key)?.data, name)
    }

    /// Sets `name` to `value`: in place if it exists (not `ro.*`), else added. Waiters are woken either way.
    /// Writers in this process take turns (the lock on the private copy): the trie has one writer.
    pub fn set(&mut self, name: &str, value: &str) -> std::io::Result<()> {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        if value.len() >= PROP_VALUE_MAX || value.contains('\0') {
            return Err(std::io::Error::other(format!("{name}: value too long")));
        }
        let mut all = TRUTHS.lock().unwrap_or_else(|p| p.into_inner());
        let t = all.iter_mut().find(|t| t.key == self.key).ok_or_else(|| damaged("no copy of it"))?;
        let m = self.map.as_mut_slice();
        let in_file = |at: usize| at.checked_add(HEADER);
        match find(&t.data, name) {
            Some(_) if name.starts_with("ro.") => {
                return Err(std::io::Error::other(format!("{name}: read-only")));
            }
            Some(info) => {
                let bad = || damaged("a property's record does not fit");
                let serial = rd_at(&t.data, info).ok_or_else(bad)?;
                let old_len = (serial >> 24) as usize;
                let value_at = info.checked_add(4).ok_or_else(bad)?;
                let field_end = value_at.checked_add(PROP_VALUE_MAX).ok_or_else(bad)?;
                if old_len >= PROP_VALUE_MAX || field_end > t.data.len() {
                    return Err(bad());
                }
                // The old value with its NUL, for bionic's readers while the value is rewritten.
                let old = t.data.get(value_at..=value_at.saturating_add(old_len)).ok_or_else(bad)?.to_vec();
                let mut new = [0u8; PROP_VALUE_MAX];
                put(&mut new, 0, value.as_bytes()).ok_or_else(bad)?;
                let dirty = serial | 1;
                let after = ((value.len() as u32) << 24) | (dirty.wrapping_add(1) & 0xff_ffff);
                // The private copy first, whole.
                put(&mut t.data, BT, &old).ok_or_else(bad)?;
                put(&mut t.data, value_at, &new).ok_or_else(bad)?;
                wr(&mut t.data, info, after).ok_or_else(bad)?;
                // Then the shared file, in the order its readers rely on.
                let (m_backup, m_info, m_value) = (in_file(BT), in_file(info), in_file(value_at));
                let (Some(m_backup), Some(m_info), Some(m_value)) = (m_backup, m_info, m_value) else {
                    return Err(bad());
                };
                put(m, m_backup, &old).ok_or_else(bad)?;
                atomic(m, m_info).ok_or_else(bad)?.store(dirty, Relaxed);
                std::sync::atomic::fence(Release);
                put(m, m_value, &new).ok_or_else(bad)?;
                let s = atomic(m, m_info).ok_or_else(bad)?;
                s.store(after, Release);
                lsys::futex_wake(s);
            }
            None => {
                let before = t.used;
                let links = add_in(&mut t.data, &mut t.used, name, value)
                    .ok_or_else(|| std::io::Error::other(format!("{name}: cannot add (name or full area)")))?;
                let bad = || damaged("the file is shorter than init's copy");
                // The new bytes, then the one link from what readers already see, then the bytes used.
                let made = t.data.get(before..t.used).ok_or_else(bad)?;
                put(m, in_file(before).ok_or_else(bad)?, made).ok_or_else(bad)?;
                std::sync::atomic::fence(Release);
                for (at, v) in links.into_iter().filter(|(at, _)| *at < before) {
                    wr(m, in_file(at).ok_or_else(bad)?, v).ok_or_else(bad)?;
                    std::sync::atomic::fence(Release);
                }
                wr(m, 0, u32::try_from(t.used).map_err(|_| bad())?).ok_or_else(bad)?;
            }
        }
        if let Some(area) = atomic(m, 4) {
            area.fetch_add(1, Release);
            lsys::futex_wake(area);
        }
        Ok(())
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        let mut all = TRUTHS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(i) = all.iter().position(|t| t.key == self.key)
            && let Some(t) = all.get_mut(i)
        {
            t.users = t.users.saturating_sub(1);
            if t.users == 0 {
                all.swap_remove(i);
            }
        }
    }
}

/// Reads `name` from an area file, the way bionic walks it. The file is foreign to the reader (init wrote it, or a
/// damaged one): every offset is checked against it.
pub fn get(file: &[u8], name: &str) -> Option<String> {
    if rd_at(file, 8)? != MAGIC || rd_at(file, 12)? != VERSION {
        return None;
    }
    value_in(file.get(HEADER..)?, name)
}

/// The value of `name` in an area's data part.
fn value_in(d: &[u8], name: &str) -> Option<String> {
    let info = find(d, name)?;
    let serial = rd_at(d, info)?;
    let value = info.checked_add(4)?;
    let bytes = if serial & LONG_FLAG != 0 {
        let at = info.checked_add(rd_at(d, value.checked_add(56)?)? as usize)?;
        let rest = d.get(at..)?;
        rest.get(..rest.iter().position(|&c| c == 0)?)?
    } else {
        d.get(value..value.checked_add((serial >> 24) as usize)?)?
    };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// `key=value` lines of a build.prop-style file (comments, `import` and malformed lines skipped).
pub fn parse_prop_file(text: &str) -> Vec<(String, String)> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .filter(|(k, _)| valid_name(k))
        .collect()
}

/// `androidboot.X=V` from the kernel command line and bootconfig, as Android's init exports them: `ro.boot.X`
/// (and `ro.hardware` from `androidboot.hardware`).
pub fn boot_props(cmdline: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (k, v) in boot::pairs(cmdline) {
        // Android's init exports these under their own names too (`export_kernel_boot_props`); vendor scripts
        // use them (`${ro.serialno}`).
        let plain = match k {
            "hardware" => Some("ro.hardware"),
            "serialno" => Some("ro.serialno"),
            "mode" => Some("ro.bootmode"),
            "baseband" => Some("ro.baseband"),
            "bootloader" => Some("ro.bootloader"),
            "revision" => Some("ro.revision"),
            _ => None,
        };
        if let Some(p) = plain {
            out.push((p.to_string(), v.to_string()));
        }
        out.push((format!("ro.boot.{k}"), v.to_string()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rd(d: &[u8], at: usize) -> u32 {
        rd_at(d, at).unwrap()
    }

    #[test]
    fn write_then_read_back() {
        let mut a = Area::new();
        assert!(a.add("ro.hardware", "mt6765"));
        assert!(a.add("ro.hardware.egl", "mtk"));
        assert!(a.add("ro.board.platform", "mt6765"));
        assert!(a.add("ro.a", "1"));
        assert!(a.add("ro.zz.b", "2"));
        assert!(!a.add("ro.hardware", "other")); // first wins
        assert!(!a.add("bad..name", "x"));
        let long = "x".repeat(150);
        assert!(a.add("ro.build.fingerprint", &long));
        assert!(!a.add("persist.long", &long));
        let f = a.bytes();
        assert_eq!(get(&f, "ro.hardware").as_deref(), Some("mt6765"));
        assert_eq!(get(&f, "ro.hardware.egl").as_deref(), Some("mtk"));
        assert_eq!(get(&f, "ro.zz.b").as_deref(), Some("2"));
        assert_eq!(get(&f, "ro.build.fingerprint"), Some(long));
        assert_eq!(get(&f, "ro.board"), None); // a node, not a property
        assert_eq!(get(&f, "ro.nope"), None);
        assert_eq!(f.len(), AREA_SIZE);
        assert_eq!(rd(&f, 0) % 4, 0);
    }

    #[test]
    fn a_broken_area_reads_as_no_value() {
        let mut a = Area::new();
        for (k, v) in [("ro.hardware", "mt6765"), ("ro.vndk.version", "29"), ("ro.a.b.c", "1")] {
            assert!(a.add(k, v));
        }
        assert!(a.add("ro.build.fingerprint", &"x".repeat(150)));
        let valid = a.bytes();
        let valid = &valid[..HEADER + a.used + 64];
        broken::Rng(7).run(valid, 20_000, |b| {
            for name in ["ro.hardware", "ro.vndk.version", "ro.a.b.c", "ro.build.fingerprint", "ro.nope"] {
                let _ = get(b, name);
            }
        });
        // Nodes linked in a ring: the walk ends.
        let mut ring = a.bytes();
        let root_child = rd(&ring[HEADER..], 16);
        wr(&mut ring[HEADER..], root_child as usize + 12, root_child);
        wr(&mut ring[HEADER..], root_child as usize + 8, root_child);
        assert_eq!(get(&ring, "zz.top"), None);
        assert_eq!(get(&ring[..HEADER + 3], "ro.hardware"), None);
    }

    #[test]
    fn layout_matches_bionic() {
        let mut a = Area::new();
        a.add("a", "v");
        let f = a.bytes();
        let d = &f[HEADER..];
        let node = rd(d, 16) as usize; // root's children
        assert_eq!(node, BT + PROP_VALUE_MAX); // after the root and the dirty backup area (bionic: 20 + 92)
        assert_eq!((rd(d, node), &d[node + BT..node + BT + 2]), (1, &b"a\0"[..]));
        let info = rd(d, node + 4) as usize;
        assert_eq!(info, node + 24); // 20 + "a\0" → 24
        assert_eq!(rd(d, info), 1 << 24);
        assert_eq!(&d[info + INFO..info + INFO + 2], b"a\0");
    }

    /// The live writer as bionic's readers see it: a value set in place (dirty backup filled, serial bumped by 2
    /// with the new length, area serial bumped), a missing one added and found.
    #[test]
    fn live_set_and_add() {
        let mut a = Area::new();
        a.add("hwservicemanager.ready", "false");
        a.add("ro.x", "1");
        let path = std::env::temp_dir().join(format!("lumen-props-{}", std::process::id()));
        std::fs::write(&path, a.bytes()).unwrap();
        let mut live = Live::open(path.to_str().unwrap()).unwrap();
        live.set("hwservicemanager.ready", "true").unwrap();
        live.set("servicemanager.ready", "true").unwrap();
        assert!(live.set("ro.x", "2").is_err());
        drop(live);
        let f = std::fs::read(&path).unwrap();
        assert_eq!(get(&f, "hwservicemanager.ready").as_deref(), Some("true"));
        assert_eq!(get(&f, "servicemanager.ready").as_deref(), Some("true"));
        assert_eq!(get(&f, "ro.x").as_deref(), Some("1"));
        let d = &f[HEADER..];
        let info = find(d, "hwservicemanager.ready").unwrap();
        assert_eq!(rd(d, info), (4 << 24) | 2, "length 4, serial 0 → dirty 1 → 2");
        assert_eq!(&d[BT..BT + 6], b"false\0", "old value in the dirty backup area");
        assert_eq!(rd(&f, 4), 2, "area serial bumped once per set");
        let _ = std::fs::remove_file(&path);
    }

    /// Several writers of one process, each with its own mapping, adding at once (init's service manager
    /// threads did, 2026-12-13: `hwservicemanager.ready` was lost and the vendor allocator waited forever).
    #[test]
    fn writers_at_once_lose_nothing() {
        let path = std::env::temp_dir().join(format!("lumen-props-many-{}", std::process::id()));
        std::fs::write(&path, Area::new().bytes()).unwrap();
        let p = path.to_str().unwrap().to_string();
        let threads: Vec<_> = (0..8)
            .map(|t| {
                let p = p.clone();
                std::thread::spawn(move || {
                    let mut live = Live::open(&p).unwrap();
                    for i in 0..25 {
                        live.set(&format!("w{t}.p{i}.ready"), "true").unwrap();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        let f = std::fs::read(&path).unwrap();
        let lost = (0..8).flat_map(|t| (0..25).map(move |i| format!("w{t}.p{i}.ready")));
        let lost: Vec<String> = lost.filter(|n| get(&f, n).is_none()).collect();
        assert!(lost.is_empty(), "lost: {lost:?}");
        let _ = std::fs::remove_file(&path);
    }

    /// Another process scribbles over the shared file after init opened it: init still follows only its own
    /// copy (no panic, no walk without end), its values stand, and what it sets next is whole in the file.
    #[test]
    fn a_file_damaged_by_another_process_does_not_reach_the_writer() {
        let mut a = Area::new();
        a.add("vendor.a.ready", "0");
        a.add("ro.x", "1");
        let path = std::env::temp_dir().join(format!("lumen-props-hit-{}", std::process::id()));
        std::fs::write(&path, a.bytes()).unwrap();
        let mut live = Live::open(path.to_str().unwrap()).unwrap();
        for fill in [0xffu8, 0x00, 0x14] {
            // Every link, length and serial in the file: far outside, zero, or a ring (each points at 0x14141414
            // or at itself).
            let whole = std::fs::read(&path).unwrap();
            let mut hit = whole.clone();
            hit[..4].fill(fill);
            hit[HEADER..].fill(fill);
            std::fs::write(&path, &hit).unwrap();
            live.set("vendor.a.ready", "1").unwrap();
            live.set(&format!("vendor.new{fill}.ready"), "true").unwrap();
            assert!(live.set("ro.x", "2").is_err());
            assert_eq!(live.get("vendor.a.ready").as_deref(), Some("1"));
            assert_eq!(live.get("ro.x").as_deref(), Some("1"));
            assert_eq!(live.get(&format!("vendor.new{fill}.ready")).as_deref(), Some("true"));
            live.set("vendor.a.ready", "0").unwrap();
        }
        let _ = std::fs::remove_file(&path);
    }

    /// Files that are no area, or a damaged one: refused at open, or opened and then never a panic or a hang.
    #[test]
    fn damaged_files_at_open() {
        let path = std::env::temp_dir().join(format!("lumen-props-bad-{}", std::process::id()));
        let p = path.to_str().unwrap();
        let mut a = Area::new();
        a.add("a.b.c", "1");
        let good = a.bytes();
        let with = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut f = good.clone();
            change(&mut f);
            let _ = std::fs::remove_file(&path);
            std::fs::write(&path, f).unwrap();
        };
        // Refused: short, wrong magic, more bytes used than there are, fewer than the reserved start.
        for change in [
            (&|f: &mut Vec<u8>| f.truncate(100)) as &dyn Fn(&mut Vec<u8>),
            &|f| f.clear(),
            &|f| f[8] ^= 1,
            &|f| f[..4].copy_from_slice(&u32::MAX.to_le_bytes()),
            &|f| f[..4].copy_from_slice(&4u32.to_le_bytes()),
        ] {
            with(change);
            assert!(Live::open(p).is_err());
        }
        // Opened, links damaged: the root's children link points at itself (a ring), or far outside.
        for link in [0u32, 16, u32::MAX, (AREA_SIZE - HEADER - 2) as u32] {
            with(&|f| {
                // The first node under the root: its left and right links.
                let first = rd(&f[HEADER..], 16) as usize;
                f[HEADER + first + 8..HEADER + first + 12].copy_from_slice(&link.to_le_bytes());
                f[HEADER + first + 12..HEADER + first + 16].copy_from_slice(&link.to_le_bytes());
                if link == 16 {
                    f[HEADER + 16..HEADER + 20].copy_from_slice(&16u32.to_le_bytes());
                }
            });
            let mut live = Live::open(p).unwrap();
            for name in ["a.b.c", "b.x", "zz.y", "a"] {
                let _ = live.set(name, "2");
                let _ = live.get(name);
            }
        }
        let _ = std::fs::remove_file(&path);
    }

    /// An add that does not fit leaves nothing behind: the bytes it had taken are free again and unlinked.
    #[test]
    fn a_failed_add_takes_back_what_it_made() {
        let mut a = Area::new();
        let mut n = 0;
        while a.add(&format!("fill.p{n}"), "v") {
            n += 1;
        }
        assert!(n > 100);
        let (used, data) = (a.used, a.data.clone());
        // Too long to fit: its first parts would fit as nodes, the record would not.
        let long = format!("x.y.{}", "n".repeat(60));
        assert!(!a.add(&long, "v"));
        assert_eq!(a.used, used);
        assert!(a.data == data, "the area is as before the failed add");
        assert_eq!(get(&a.bytes(), &format!("fill.p{}", n - 1)).as_deref(), Some("v"));
    }

    #[test]
    fn sources() {
        let p = parse_prop_file("# c\nro.vndk.version=29\nimport /x\nbad key=1\nro.x=a=b\n");
        assert_eq!(p, [("ro.vndk.version".into(), "29".into()), ("ro.x".into(), "a=b".into())]);
        let b =
            boot_props("console=tty0 androidboot.hardware=mt6765 androidboot.serialno=0123\nandroidboot.slot = \"a\"");
        assert_eq!(b[0], ("ro.hardware".into(), "mt6765".into()));
        assert!(b.contains(&("ro.boot.serialno".into(), "0123".into())));
        assert!(b.contains(&("ro.boot.slot".into(), "a".into())));
        assert!(b.contains(&("ro.serialno".into(), "0123".into())), "Android's plain name too");
    }
}
