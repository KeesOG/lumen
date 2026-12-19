//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! Vendor APEXes (Android 13+ vendors may ship HALs this way): `/vendor/apex/*.apex` and `/odm/apex/*.apex`.
//!
//! An `.apex` is a zip whose `apex_payload.img` (stored, not compressed, so it can be used in place) is a
//! filesystem image holding the APEX: `apex_manifest.pb` (its name and version), `bin/`, `lib64/`, `etc/` (init
//! scripts, `etc/vintf` manifest fragments). Activation as Android does it: the image is attached to a loop device
//! at its offset in the file, mounted read-only at `/apex/<name>@<version>`, and the newest version of each name is
//! bound at `/apex/<name>`. Flattened APEXes (a directory with `apex_manifest.pb`) are bound as they are.
//!
//! Not done: compressed APEXes (`.capex`, system-side), and the payload's own dm-verity / signature (the APEX is
//! trusted as far as the partition it lies on: D29).
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};

/// Where vendors put APEXes.
pub const VENDOR_DIRS: [&str; 2] = ["/vendor/apex", "/odm/apex"];

const MS_RDONLY: u64 = 1;
const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_BIND: u64 = 4096;
const MS_MOVE: u64 = 8192;

// ---- zip ----

/// A zip entry stored without compression: where its bytes are in the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stored {
    pub offset: u64,
    pub len: u64,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.saturating_add(2))?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.saturating_add(4))?.try_into().ok()?))
}

/// The entry `name` of the zip `f` (`size` bytes) if it is stored uncompressed. Zip64 archives are refused (APEX
/// payloads are far below 4 GiB).
pub fn stored_entry(f: &impl FileExt, size: u64, name: &str) -> io::Result<Option<Stored>> {
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, format!("zip: {what}"));
    // The end record is the last 22 bytes plus a comment of up to 64 KiB.
    let tail_len = size.min(22 + 65535) as usize;
    let mut tail = vec![0; tail_len];
    f.read_exact_at(&mut tail, size.saturating_sub(tail_len as u64))?;
    let end = (0..=tail_len.saturating_sub(22))
        .rev()
        .find(|&i| u32_at(&tail, i) == Some(0x0605_4b50))
        .ok_or_else(|| bad("no end record"))?;
    let entries = u16_at(&tail, end.saturating_add(10)).ok_or_else(|| bad("end record"))?;
    let (cd_size, cd_offset) =
        (u32_at(&tail, end.saturating_add(12)).unwrap_or(0), u32_at(&tail, end.saturating_add(16)).unwrap_or(0));
    if cd_size == u32::MAX || cd_offset == u32::MAX || u64::from(cd_offset).saturating_add(u64::from(cd_size)) > size {
        return Err(bad("central directory out of range (zip64?)"));
    }
    let mut cd = vec![0; cd_size as usize];
    f.read_exact_at(&mut cd, cd_offset.into())?;
    let mut at = 0;
    for _ in 0..entries {
        if u32_at(&cd, at) != Some(0x0201_4b50) {
            return Err(bad("central directory entry"));
        }
        let field = |o: usize| u16_at(&cd, at.saturating_add(o)).map(usize::from).ok_or_else(|| bad("entry"));
        let (method, name_len, extra_len, comment_len) = (field(10)?, field(28)?, field(30)?, field(32)?);
        let len = u32_at(&cd, at.saturating_add(20)).ok_or_else(|| bad("entry"))?;
        let local = u32_at(&cd, at.saturating_add(42)).ok_or_else(|| bad("entry"))?;
        let entry_name = cd
            .get(at.saturating_add(46)..at.saturating_add(46).saturating_add(name_len))
            .ok_or_else(|| bad("entry name"))?;
        if entry_name == name.as_bytes() {
            if method != 0 {
                return Ok(None);
            }
            if len == u32::MAX || local == u32::MAX {
                return Err(bad("zip64 entry"));
            }
            let mut head = [0u8; 30];
            f.read_exact_at(&mut head, local.into())?;
            if u32_at(&head, 0) != Some(0x0403_4b50) {
                return Err(bad("local header"));
            }
            let skip = 30u64
                .saturating_add(u64::from(u16_at(&head, 26).unwrap_or(0)))
                .saturating_add(u64::from(u16_at(&head, 28).unwrap_or(0)));
            let offset = u64::from(local).saturating_add(skip);
            if offset.saturating_add(u64::from(len)) > size {
                return Err(bad("entry beyond the file"));
            }
            return Ok(Some(Stored { offset, len: len.into() }));
        }
        at = at.saturating_add(46).saturating_add(name_len).saturating_add(extra_len).saturating_add(comment_len);
    }
    Ok(None)
}

// ---- apex_manifest.pb ----

/// `ApexManifest { string name = 1; int64 version = 2; … }`: the name and version (other fields skipped).
pub fn manifest(pb: &[u8]) -> Option<(String, i64)> {
    fn varint(b: &[u8], at: &mut usize) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = *b.get(*at)?;
            *at = at.checked_add(1)?;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let (mut name, mut version, mut at) = (None, 0, 0);
    while at < pb.len() {
        let key = varint(pb, &mut at)?;
        match (key >> 3, key & 7) {
            (1, 2) => {
                let n = varint(pb, &mut at)? as usize;
                name = Some(String::from_utf8(pb.get(at..at.checked_add(n)?)?.to_vec()).ok()?);
                at = at.checked_add(n)?;
            }
            (2, 0) => version = varint(pb, &mut at)? as i64,
            (_, 0) => {
                varint(pb, &mut at)?;
            }
            (_, 1) => at = at.checked_add(8)?,
            (_, 2) => {
                let n = varint(pb, &mut at)? as usize;
                at = at.checked_add(n)?;
            }
            (_, 5) => at = at.checked_add(4)?,
            _ => return None,
        }
    }
    let name = name?;
    valid_name(&name).then_some((name, version))
}

/// An APEX name becomes a directory under /apex: a plain name only.
fn valid_name(n: &str) -> bool {
    !n.is_empty() && n != "." && n != ".." && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

/// The filesystem in an image, from its superblock: ext4 (magic 0xEF53 at 1080) or erofs (0xE0F5E1E2 at 1024).
pub fn fs_type(sb: &[u8]) -> Option<&'static str> {
    if u32_at(sb, 1024) == Some(0xE0F5_E1E2) {
        Some("erofs")
    } else if u16_at(sb, 1080) == Some(0xEF53) {
        Some("ext4")
    } else {
        None
    }
}

// ---- loop devices ----

const LOOP_SET_FD: u64 = 0x4C00;
const LOOP_CLR_FD: u64 = 0x4C01;
const LOOP_SET_STATUS64: u64 = 0x4C04;
const LOOP_CTL_GET_FREE: u64 = 0x4C82;
const LO_FLAGS_READ_ONLY: u32 = 1;
const LO_FLAGS_AUTOCLEAR: u32 = 4;

/// `struct loop_info64`.
#[repr(C)]
struct LoopInfo64 {
    device: u64,
    inode: u64,
    rdevice: u64,
    offset: u64,
    sizelimit: u64,
    number: u32,
    encrypt_type: u32,
    encrypt_key_size: u32,
    flags: u32,
    file_name: [u8; 64],
    crypt_name: [u8; 64],
    encrypt_key: [u8; 32],
    init: [u64; 2],
}

/// The node of loop device `n`: `/dev/loopN` or `/dev/block/loopN`, made from the kernel's numbers if neither is
/// there yet (a device the kernel just added).
fn loop_node(n: i32) -> io::Result<String> {
    for p in [format!("/dev/block/loop{n}"), format!("/dev/loop{n}")] {
        if Path::new(&p).exists() {
            return Ok(p);
        }
    }
    let dev = std::fs::read_to_string(format!("/sys/block/loop{n}/dev"))?;
    let (ma, mi) = dev.trim().split_once(':').ok_or_else(|| io::Error::other(format!("loop{n}: dev {dev:?}")))?;
    let num = |s: &str| s.parse::<u32>().map_err(io::Error::other);
    let p = format!("/dev/block/loop{n}");
    std::fs::create_dir_all("/dev/block")?;
    lsys::make_node(&p, lsys::S_IFBLK, 0o600, num(ma)?, num(mi)?)?;
    Ok(p)
}

/// `len` bytes of `file` from `offset` as a read-only block device, freed when its last user (the mount) goes.
pub fn attach(file: &File, offset: u64, len: u64) -> io::Result<(File, String)> {
    let ctl = File::open("/dev/loop-control")?;
    // SAFETY: an argument-less request on the loop control device.
    let n = unsafe { lsys::ioctl(ctl.as_raw_fd(), LOOP_CTL_GET_FREE) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let path = loop_node(n)?;
    let dev = File::open(&path)?;
    // SAFETY: LOOP_SET_FD takes the backing file's fd.
    if unsafe { lsys::ioctl(dev.as_raw_fd(), LOOP_SET_FD, file.as_raw_fd()) } < 0 {
        return Err(io::Error::other(format!("{path}: LOOP_SET_FD: {}", io::Error::last_os_error())));
    }
    let mut info = LoopInfo64 {
        device: 0,
        inode: 0,
        rdevice: 0,
        offset,
        sizelimit: len,
        number: 0,
        encrypt_type: 0,
        encrypt_key_size: 0,
        flags: LO_FLAGS_READ_ONLY | LO_FLAGS_AUTOCLEAR,
        file_name: [0; 64],
        crypt_name: [0; 64],
        encrypt_key: [0; 32],
        init: [0; 2],
    };
    // SAFETY: a valid loop_info64 for the call.
    if unsafe { lsys::ioctl_ptr(dev.as_raw_fd(), LOOP_SET_STATUS64, &mut info) }.is_err() {
        let e = io::Error::last_os_error();
        // SAFETY: detach what was attached above.
        unsafe { lsys::ioctl(dev.as_raw_fd(), LOOP_CLR_FD, 0) };
        return Err(io::Error::other(format!("{path}: LOOP_SET_STATUS64: {e}")));
    }
    Ok((dev, path))
}

// ---- activation ----

/// One active APEX.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub name: String,
    pub version: i64,
    /// The `.apex` file or flattened directory it came from.
    pub source: PathBuf,
}

/// What activating a set of APEX directories did.
#[derive(Debug, Default)]
pub struct Report {
    /// Bound at `<root>/<name>`, one per name.
    pub active: Vec<Active>,
    /// Ones not used, and why.
    pub skipped: Vec<String>,
}

/// The record of the vendor APEXes activated this boot (one `name version source` line each), for the readers of
/// their init scripts and linker sections.
pub const RECORD: &str = "/apex/.vendor-apexes";

impl Report {
    /// The [`RECORD`] text.
    pub fn record(&self) -> String {
        self.active.iter().map(|a| format!("{} {} {}\n", a.name, a.version, a.source.display())).collect()
    }
}

/// The names in a [`RECORD`] text.
pub fn recorded(text: &str) -> Vec<String> {
    text.lines().filter_map(|l| l.split_whitespace().next()).filter(|n| valid_name(n)).map(String::from).collect()
}

/// The vendor APEXes active on this phone (from [`RECORD`]; none before activation).
pub fn vendor_active() -> Vec<String> {
    recorded(&std::fs::read_to_string(RECORD).unwrap_or_default())
}

/// Mounts the payload of the `.apex` file `path` read-only at `<root>/<name>@<version>`.
pub fn mount_file(path: &Path, root: &Path) -> io::Result<Active> {
    let what = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    let file = File::open(path).map_err(what)?;
    let size = file.metadata().map_err(what)?.len();
    let payload = stored_entry(&file, size, "apex_payload.img")
        .map_err(what)?
        .ok_or_else(|| what(io::Error::other("no stored apex_payload.img")))?;
    let mut sb = vec![0u8; 2048];
    file.read_exact_at(&mut sb, payload.offset).map_err(what)?;
    let fs = fs_type(&sb).ok_or_else(|| what(io::Error::other("payload is neither ext4 nor erofs")))?;
    let stage = root.join(".stage");
    std::fs::create_dir_all(&stage).map_err(what)?;
    let stage_s = stage.to_string_lossy().into_owned();
    let (dev, node) = attach(&file, payload.offset, payload.len).map_err(what)?;
    lsys::mount_fs(&node, &stage_s, fs, MS_RDONLY | MS_NOSUID | MS_NODEV, "")
        .map_err(|e| what(io::Error::new(e.kind(), format!("mount {fs} from {node}: {e}"))))?;
    // The mount holds the loop device now; with AUTOCLEAR it is freed at unmount.
    drop(dev);
    let unstage = || {
        let _ = lsys::unmount(&stage_s);
    };
    let read = std::fs::read(stage.join("apex_manifest.pb")).map_err(what);
    let Some((name, version)) = read.as_deref().ok().and_then(manifest) else {
        unstage();
        return Err(what(read.err().unwrap_or_else(|| io::Error::other("bad apex_manifest.pb"))));
    };
    let dst = root.join(format!("{name}@{version}"));
    if let Err(e) =
        std::fs::create_dir(&dst).and_then(|()| lsys::mount_fs(&stage_s, &dst.to_string_lossy(), "", MS_MOVE, ""))
    {
        unstage();
        return Err(what(io::Error::new(e.kind(), format!("{}: {e}", dst.display()))));
    }
    Ok(Active { name, version, source: path.into() })
}

/// Activates every APEX in `dirs` under `root` (`/apex`, already a writable mount): the newest version of each
/// name is bound at `<root>/<name>`. A name already there (a system APEX) is left alone.
pub fn activate(dirs: &[&str], root: &Path) -> Report {
    let mut r = Report::default();
    let mut found: Vec<(Active, PathBuf)> = vec![];
    for d in dirs {
        let mut entries: Vec<PathBuf> =
            std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            if p.is_dir() {
                match std::fs::read(p.join("apex_manifest.pb")).ok().as_deref().and_then(manifest) {
                    Some((name, version)) => found.push((Active { name, version, source: p.clone() }, p)),
                    None => r.skipped.push(format!("{}: no readable apex_manifest.pb", p.display())),
                }
            } else if name.ends_with(".apex") {
                match mount_file(&p, root) {
                    Ok(a) => {
                        let at = root.join(format!("{}@{}", a.name, a.version));
                        found.push((a, at));
                    }
                    Err(e) => r.skipped.push(e.to_string()),
                }
            } else if name.ends_with(".capex") {
                r.skipped.push(format!("{}: compressed APEX, not supported", p.display()));
            }
        }
    }
    found.sort_by(|a, b| a.0.name.cmp(&b.0.name).then(b.0.version.cmp(&a.0.version)));
    let mut chosen: Option<String> = None;
    for (a, at) in found {
        let mounted = at.starts_with(root);
        let dst = root.join(&a.name);
        let why = if chosen.as_deref() == Some(&a.name) {
            Some("a newer version is active".to_string())
        } else if dst.exists() {
            Some("the name is taken (a system APEX)".to_string())
        } else {
            let bound = std::fs::create_dir(&dst)
                .and_then(|()| lsys::mount_fs(&at.to_string_lossy(), &dst.to_string_lossy(), "", MS_BIND, ""));
            bound.err().map(|e| format!("bind {}: {e}", dst.display()))
        };
        match why {
            None => {
                chosen = Some(a.name.clone());
                r.active.push(a);
            }
            Some(why) => {
                // An unused payload is not kept mounted (its loop device goes with it).
                if mounted {
                    let _ = lsys::unmount(&at.to_string_lossy());
                    let _ = std::fs::remove_dir(&at);
                }
                r.skipped.push(format!("{} v{} ({}): {why}", a.name, a.version, a.source.display()));
            }
        }
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A zip with `entries` (name, data, method), written as zip tools do.
    fn zip(entries: &[(&str, &[u8], u16)]) -> Vec<u8> {
        let (mut out, mut cd) = (vec![], vec![]);
        for (name, data, method) in entries {
            let local = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0; 8]); // time, date, crc
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(4u16.to_le_bytes()); // extra (alignment padding, as apex tools add)
            out.extend(name.as_bytes());
            out.extend([0; 4]);
            out.extend(*data);
            cd.extend(0x0201_4b50u32.to_le_bytes());
            cd.extend([20, 0, 20, 0, 0, 0]);
            cd.extend(method.to_le_bytes());
            cd.extend([0; 8]);
            cd.extend((data.len() as u32).to_le_bytes());
            cd.extend((data.len() as u32).to_le_bytes());
            cd.extend((name.len() as u16).to_le_bytes());
            cd.extend([0; 12]); // extra, comment, disk, internal, external attributes
            cd.extend(local.to_le_bytes());
            cd.extend(name.as_bytes());
        }
        let cd_offset = out.len() as u32;
        out.extend(&cd);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0; 4]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((cd.len() as u32).to_le_bytes());
        out.extend(cd_offset.to_le_bytes());
        out.extend(3u16.to_le_bytes());
        out.extend(b"hi!");
        out
    }

    struct Mem(Vec<u8>);
    impl FileExt for Mem {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
            let s = self.0.get(offset as usize..).unwrap_or(&[]);
            let n = s.len().min(buf.len());
            buf[..n].copy_from_slice(&s[..n]);
            Ok(n)
        }
        fn write_at(&self, _: &[u8], _: u64) -> io::Result<usize> {
            unimplemented!()
        }
    }

    #[test]
    fn stored_entries_are_found_in_place() {
        let z = zip(&[("apex_manifest.pb", b"xx", 8), ("apex_payload.img", b"PAYLOAD", 0)]);
        let m = Mem(z.clone());
        let s = stored_entry(&m, z.len() as u64, "apex_payload.img").unwrap().unwrap();
        assert_eq!(&z[s.offset as usize..(s.offset + s.len) as usize], b"PAYLOAD");
        // Compressed: not usable in place.
        assert_eq!(stored_entry(&m, z.len() as u64, "apex_manifest.pb").unwrap(), None);
        assert_eq!(stored_entry(&m, z.len() as u64, "nothing").unwrap(), None);
        assert!(stored_entry(&Mem(b"not a zip at all, just text".to_vec()), 27, "x").is_err());
    }

    /// docs/AUDIT.md N2: an .apex is a file of the vendor partition, read by PID 1: broken zips and manifests
    /// give a result or an error, never a panic.
    #[test]
    fn broken_zips_and_manifests_return() {
        let z = zip(&[("apex_manifest.pb", b"xx", 8), ("apex_payload.img", b"PAYLOAD", 0)]);
        let mut rng = broken::Rng(0x6170_6578);
        rng.run(&z, 20_000, |b| {
            if let Ok(Some(s)) = stored_entry(&Mem(b.to_vec()), b.len() as u64, "apex_payload.img") {
                assert!(s.offset.checked_add(s.len).is_some_and(|e| e <= b.len() as u64), "{s:?}");
            }
        });
        let mut pb = vec![0x0a, 12];
        pb.extend(b"com.vendor.x");
        pb.extend([0x10, 0xd5, 0x02, 0x1a, 1, b'x', 0x2a, 1, b'a', 0x39]);
        pb.extend([0; 8]);
        rng.run(&pb, 20_000, |b| {
            if let Some((name, _)) = manifest(b) {
                assert!(valid_name(&name));
            }
        });
    }

    #[test]
    fn manifests_give_name_and_version() {
        // name, version 341, versionName "x", provideNativeLibs ["a"], a fixed64 of something newer.
        let mut pb = vec![0x0a, 12];
        pb.extend(b"com.vendor.x");
        pb.extend([0x10, 0xd5, 0x02, 0x1a, 1, b'x', 0x2a, 1, b'a', 0x39]);
        pb.extend([0; 8]);
        assert_eq!(manifest(&pb), Some(("com.vendor.x".into(), 341)));
        let mut evil = vec![0x0a, 5];
        evil.extend(b"../ab");
        assert_eq!(manifest(&evil), None);
        assert_eq!(manifest(&[0x0a, 50, b'a']), None);
    }

    #[test]
    fn filesystems_from_superblocks() {
        let mut sb = vec![0u8; 2048];
        assert_eq!(fs_type(&sb), None);
        sb[1080..1082].copy_from_slice(&0xEF53u16.to_le_bytes());
        assert_eq!(fs_type(&sb), Some("ext4"));
        sb[1024..1028].copy_from_slice(&0xE0F5_E1E2u32.to_le_bytes());
        assert_eq!(fs_type(&sb), Some("erofs"));
    }

    #[test]
    fn the_record_round_trips() {
        let r = Report {
            active: vec![Active { name: "com.vendor.gfx".into(), version: 3, source: "/vendor/apex/g.apex".into() }],
            skipped: vec![],
        };
        assert_eq!(r.record(), "com.vendor.gfx 3 /vendor/apex/g.apex\n");
        assert_eq!(recorded(&(r.record() + "../x 1 y\n\n")), ["com.vendor.gfx"]);
    }

    #[test]
    fn loop_info_is_the_kernel_size() {
        assert_eq!(size_of::<LoopInfo64>(), 232);
    }
}
