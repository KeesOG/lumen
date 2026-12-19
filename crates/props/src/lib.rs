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

pub mod boot;
pub use boot::Boot;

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

fn rd(d: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap())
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

fn wr(d: &mut [u8], at: usize, v: u32) {
    d[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

/// A link (child/left/right/prop offset) published after what it points to is written, as bionic's writer stores
/// them with release order: a reader in another process never follows a link to half-written bytes.
fn publish(d: &mut [u8], at: usize, v: u32) {
    std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
    wr(d, at, v);
}

fn alloc(d: &[u8], used: &mut usize, size: usize) -> Option<usize> {
    let size = size.next_multiple_of(4);
    if *used + size > d.len() {
        return None;
    }
    let at = *used;
    *used += size;
    Some(at)
}

fn new_node(d: &mut [u8], used: &mut usize, name: &[u8]) -> Option<usize> {
    let at = alloc(d, used, BT + name.len() + 1)?;
    wr(d, at, name.len() as u32);
    d[at + BT..at + BT + name.len()].copy_from_slice(name);
    Some(at)
}

/// The node for `part` in the tree hanging off `parent`'s children; made if missing and `used` is given.
fn child(d: &mut [u8], used: Option<&mut usize>, parent: usize, part: &[u8]) -> Option<usize> {
    let mut link = parent + 16; // children
    loop {
        let cur = rd(d, link) as usize;
        if cur == 0 {
            let n = new_node(d, used?, part)?;
            publish(d, link, n as u32);
            return Some(n);
        }
        let len = rd(d, cur) as usize;
        match cmp(part, &d[cur + BT..cur + BT + len]) {
            std::cmp::Ordering::Less => link = cur + 8,
            std::cmp::Ordering::Greater => link = cur + 12,
            std::cmp::Ordering::Equal => return Some(cur),
        }
    }
}

/// Adds `name` = `value` to the data part `d` (`used` bytes taken). False if it exists already, the name is
/// invalid, a non-ro value is too long, or the area is full.
fn add_in(d: &mut [u8], used: &mut usize, name: &str, value: &str) -> bool {
    if !valid_name(name) || (value.len() >= PROP_VALUE_MAX && !name.starts_with("ro.")) || value.contains('\0') {
        return false;
    }
    let mut node = 0;
    for part in name.split('.') {
        match child(d, Some(used), node, part.as_bytes()) {
            Some(n) => node = n,
            None => return false,
        }
    }
    if rd(d, node + 4) != 0 {
        return false;
    }
    let Some(info) = alloc(d, used, INFO + name.len() + 1) else { return false };
    d[info + INFO..info + INFO + name.len()].copy_from_slice(name.as_bytes());
    if value.len() < PROP_VALUE_MAX {
        wr(d, info, (value.len() as u32) << 24);
        d[info + 4..info + 4 + value.len()].copy_from_slice(value.as_bytes());
    } else {
        let Some(long) = alloc(d, used, value.len() + 1) else { return false };
        d[long..long + value.len()].copy_from_slice(value.as_bytes());
        wr(d, info, ((LONG_ERROR.len() as u32 - 1) << 24) | LONG_FLAG);
        d[info + 4..info + 4 + LONG_ERROR.len()].copy_from_slice(LONG_ERROR);
        wr(d, info + 4 + 56, (long - info) as u32);
    }
    publish(d, node + 4, info as u32);
    true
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
        add_in(&mut self.data, &mut self.used, name, value)
    }

    /// The file: header + data (bionic maps the whole file; the size is free).
    pub fn bytes(&self) -> Vec<u8> {
        let mut out = vec![0u8; HEADER];
        out[0..4].copy_from_slice(&(self.used as u32).to_le_bytes());
        out[8..12].copy_from_slice(&MAGIC.to_le_bytes());
        out[12..16].copy_from_slice(&VERSION.to_le_bytes());
        out.extend_from_slice(&self.data);
        out
    }
}

/// The area as processes map it, changed in place (init only: its property service and its own settings). Writes follow bionic's writer
/// (`SystemProperties::Update`/`Add`): a value is rewritten with the dirty bit set and its old bytes in the backup
/// area, then the serial bumped; new properties are linked in after they are written; the property's serial and
/// the area's serial are futex-woken so `__system_property_wait` (libbase `WaitForProperty`) returns at once.
pub struct Live {
    map: lsys::Mapping,
}

impl Live {
    /// Maps `path` (`/dev/__properties__`) shared and writable.
    pub fn open(path: &str) -> std::io::Result<Live> {
        use std::os::fd::AsRawFd;
        let f = std::fs::OpenOptions::new().read(true).write(true).open(path)?;
        let len = f.metadata()?.len() as usize;
        let mut map = lsys::Mapping::shared(f.as_raw_fd(), len)?;
        let d = map.as_mut_slice();
        if len < HEADER + RESERVED || rd(d, 8) != MAGIC || rd(d, 12) != VERSION {
            return Err(std::io::Error::other(format!("{path}: not a property area")));
        }
        Ok(Live { map })
    }

    fn serial(&mut self, at: usize) -> &std::sync::atomic::AtomicU32 {
        let p = self.map.as_mut_slice()[at..at + 4].as_mut_ptr().cast::<u32>();
        // SAFETY: 4-byte aligned (offsets are multiples of 4 in a page-aligned mapping), inside the mapping, which
        // lives as long as self; other processes touch it only atomically (bionic's readers and futex waiters).
        unsafe { std::sync::atomic::AtomicU32::from_ptr(p) }
    }

    /// The value of `name` as readers see it now.
    pub fn get(&self, name: &str) -> Option<String> {
        get(self.map.as_slice(), name)
    }

    /// Sets `name` to `value`: in place if it exists (not `ro.*`), else added. Waiters are woken either way.
    /// Writers in this process take turns: the trie has one writer, as Android's property service is (two adds
    /// at once both claim the same free bytes and one property is lost).
    pub fn set(&mut self, name: &str, value: &str) -> std::io::Result<()> {
        use std::sync::atomic::Ordering::{Relaxed, Release};
        static WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _turn = WRITER.lock().unwrap_or_else(|p| p.into_inner());
        if value.len() >= PROP_VALUE_MAX || value.contains('\0') {
            return Err(std::io::Error::other(format!("{name}: value too long")));
        }
        let found = find(&self.map.as_mut_slice()[HEADER..], name);
        match found {
            Some(_) if name.starts_with("ro.") => {
                return Err(std::io::Error::other(format!("{name}: read-only")));
            }
            Some(info) => {
                // Allocation is sequential, so the root's first child is the lowest node: below RESERVED means an
                // area written without the backup slot (an older Lumen init), where the backup bytes are a node.
                let first = rd(self.map.as_mut_slice(), HEADER + 16) as usize;
                if first != 0 && first < RESERVED {
                    return Err(std::io::Error::other(format!("{name}: area has no dirty backup slot")));
                }
                let at = HEADER + info;
                let s = self.serial(at).load(Relaxed);
                let old_len = (s >> 24) as usize;
                let d = self.map.as_mut_slice();
                let backup = HEADER + BT;
                d.copy_within(at + 4..at + 4 + old_len + 1, backup);
                let s = s | 1;
                self.serial(at).store(s, Relaxed);
                std::sync::atomic::fence(Release);
                let d = self.map.as_mut_slice();
                d[at + 4..at + 4 + PROP_VALUE_MAX].fill(0);
                d[at + 4..at + 4 + value.len()].copy_from_slice(value.as_bytes());
                self.serial(at).store(((value.len() as u32) << 24) | (s.wrapping_add(1) & 0xff_ffff), Release);
                lsys::futex_wake(self.serial(at));
            }
            None => {
                let d = &mut self.map.as_mut_slice();
                let mut used = rd(d, 0) as usize;
                if !add_in(&mut d[HEADER..], &mut used, name, value) {
                    return Err(std::io::Error::other(format!("{name}: cannot add (name or full area)")));
                }
                publish(d, 0, used as u32);
            }
        }
        let area = self.serial(4);
        area.fetch_add(1, Release);
        lsys::futex_wake(area);
        Ok(())
    }
}

/// Reads `name` from an area file, the way bionic walks it. The file is foreign to the reader (init wrote it, or a
/// damaged one): every offset is checked against it.
pub fn get(file: &[u8], name: &str) -> Option<String> {
    if rd_at(file, 8)? != MAGIC || rd_at(file, 12)? != VERSION {
        return None;
    }
    let d = file.get(HEADER..)?;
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
