//! Device-mapper client: the kernel's dm_ioctl interface on /dev/mapper/control (uapi `linux/dm-ioctl.h`, interface
//! 4.x, in every Android and mainline kernel). Lumen uses it to turn byte ranges of `super` into block devices
//! (system, vendor, …): create a device, load a read-only `linear` table, resume it. dm-verity tables come later
//! (D19, from vbmeta).
//!
//! Wire format: one buffer = `struct dm_ioctl` (312 bytes) followed by payload at `data_start`; for TABLE_LOAD the
//! payload is a list of `struct dm_target_spec` (40 bytes) each followed by its NUL-terminated parameter string,
//! padded to 8 bytes (`next` = offset to the following spec).

// init links this crate: a panic here is a kernel panic (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

pub const CONTROL: &str = "/dev/mapper/control";
const IOCTL_SIZE: usize = 312;
const SPEC_SIZE: usize = 40;
const NAME_LEN: usize = 128;
const VERSION: [u32; 3] = [4, 0, 0];

const READONLY: u32 = 1 << 0;
const SUSPEND: u32 = 1 << 1;
const DEFERRED_REMOVE: u32 = 1 << 17;

const CMD_VERSION: u64 = 0;
const CMD_DEV_CREATE: u64 = 3;
const CMD_DEV_REMOVE: u64 = 4;
const CMD_DEV_SUSPEND: u64 = 6;
const CMD_DEV_STATUS: u64 = 7;
const CMD_TABLE_LOAD: u64 = 9;

/// `_IOWR(0xfd, cmd, struct dm_ioctl)`.
const fn req(cmd: u64) -> u64 {
    (3 << 30) | ((IOCTL_SIZE as u64) << 16) | (0xfd << 8) | cmd
}

/// One range of the new device: `sectors` (512 bytes) read from `device` (major, minor) starting at `start`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Linear {
    pub sectors: u64,
    pub device: (u32, u32),
    pub start: u64,
}

/// A table row: `sectors` of target `kind` ("linear", "zero", "verity") with its parameter string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub sectors: u64,
    pub kind: &'static str,
    pub params: String,
}

impl From<Linear> for Target {
    fn from(l: Linear) -> Self {
        Target { sectors: l.sectors, kind: "linear", params: format!("{}:{} {}", l.device.0, l.device.1, l.start) }
    }
}

fn too_big() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "dm request: does not fit its buffer")
}

/// `bytes` into `b` at `at`; an error when they do not fit (init links this: never a panic).
fn put(b: &mut [u8], at: usize, bytes: &[u8]) -> io::Result<()> {
    let to = at.checked_add(bytes.len()).and_then(|end| b.get_mut(at..end)).ok_or_else(too_big)?;
    to.copy_from_slice(bytes);
    Ok(())
}

/// The ioctl buffer: header for `name` (+ flags) and an optional payload.
fn buffer(name: &str, flags: u32, payload: &[u8]) -> io::Result<Vec<u8>> {
    if name.len() >= NAME_LEN || name.contains('/') || name == "." || name == ".." {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("dm name {name:?}")));
    }
    // Room after the payload for the kernel's answer (status strings, version); 16 KiB is what libdm starts with.
    let mut b = vec![0u8; IOCTL_SIZE + payload.len().max(16 << 10)];
    for (i, v) in VERSION.iter().enumerate() {
        put(&mut b, i * 4, &v.to_ne_bytes())?;
    }
    let size = u32::try_from(b.len()).map_err(|_| too_big())?;
    put(&mut b, 12, &size.to_ne_bytes())?;
    put(&mut b, 16, &(IOCTL_SIZE as u32).to_ne_bytes())?;
    put(&mut b, 28, &flags.to_ne_bytes())?;
    put(&mut b, 48, name.as_bytes())?;
    put(&mut b, IOCTL_SIZE, payload)?;
    Ok(b)
}

/// TABLE_LOAD payload: the target specs, each with its parameters, 8-byte aligned.
fn table(targets: &[Target]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut sector = 0u64;
    for t in targets {
        let start = out.len();
        let len = (SPEC_SIZE + t.params.len() + 1).next_multiple_of(8);
        out.resize(start + len, 0);
        // The kind's name has 16 bytes with its NUL in the kernel's record.
        if t.kind.len() >= 16 {
            return Err(too_big());
        }
        let s = out.get_mut(start..).ok_or_else(too_big)?;
        put(s, 0, &sector.to_ne_bytes())?;
        put(s, 8, &t.sectors.to_ne_bytes())?;
        put(s, 20, &u32::try_from(len).map_err(|_| too_big())?.to_ne_bytes())?;
        put(s, 24, t.kind.as_bytes())?;
        put(s, SPEC_SIZE, t.params.as_bytes())?;
        sector = sector.checked_add(t.sectors).ok_or_else(too_big)?;
    }
    Ok(out)
}

fn u32_at(b: &[u8], at: usize) -> io::Result<u32> {
    let four = b.get(at..).and_then(|r| r.first_chunk::<4>()).ok_or_else(too_big)?;
    Ok(u32::from_ne_bytes(*four))
}

/// The device number in the kernel's answer (bytes 40..48 of the header).
fn dev_of(b: &[u8]) -> io::Result<(u32, u32)> {
    let eight = b.get(40..).and_then(|r| r.first_chunk::<8>()).ok_or_else(too_big)?;
    Ok(decode_dev(u64::from_ne_bytes(*eight)))
}

/// The kernel's 64-bit dev encoding (`huge_encode_dev`) back to (major, minor).
fn decode_dev(dev: u64) -> (u32, u32) {
    (((dev >> 8) & 0xfff) as u32 | ((dev >> 32) as u32 & !0xfff), (dev & 0xff) as u32 | ((dev >> 12) as u32 & !0xff))
}

pub struct Control(File);

impl Control {
    pub fn open() -> io::Result<Self> {
        Ok(Control(OpenOptions::new().read(true).write(true).open(CONTROL)?))
    }

    fn call(&self, cmd: u64, b: &mut [u8]) -> io::Result<()> {
        // SAFETY: `b` starts with a dm_ioctl header whose data_size is b.len(); the kernel reads/writes within it.
        unsafe { lsys::ioctl_ptr(self.0.as_raw_fd(), req(cmd), b.as_mut_ptr()) }.map(|_| ())
    }

    /// The kernel's dm interface version.
    pub fn version(&self) -> io::Result<[u32; 3]> {
        let mut b = buffer("", 0, &[])?; // VERSION takes no name
        self.call(CMD_VERSION, &mut b)?;
        Ok([u32_at(&b, 0)?, u32_at(&b, 4)?, u32_at(&b, 8)?])
    }

    /// The (major, minor) of device `name`, if it exists.
    pub fn status(&self, name: &str) -> io::Result<Option<(u32, u32)>> {
        let mut b = buffer(name, 0, &[])?;
        match self.call(CMD_DEV_STATUS, &mut b) {
            Ok(()) => Ok(Some(dev_of(&b)?)),
            Err(e) if e.raw_os_error() == Some(6) => Ok(None), // ENXIO: no such device
            Err(e) => Err(e),
        }
    }

    /// Creates device `name` (non-empty) with `targets` (read-only when asked) and makes it live; returns (major, minor).
    /// On any failure the half-made device is removed again.
    pub fn create(&self, name: &str, targets: &[Target], read_only: bool) -> io::Result<(u32, u32)> {
        if name.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "dm name is empty"));
        }
        let mut b = buffer(name, 0, &[])?;
        self.call(CMD_DEV_CREATE, &mut b)?;
        let dev = dev_of(&b)?;
        let r = (|| {
            let mut b = buffer(name, if read_only { READONLY } else { 0 }, &table(targets)?)?;
            put(&mut b, 20, &u32::try_from(targets.len()).map_err(|_| too_big())?.to_ne_bytes())?;
            self.call(CMD_TABLE_LOAD, &mut b)?;
            let mut b = buffer(name, 0, &[])?; // DEV_SUSPEND without SUSPEND = resume: the loaded table goes live
            self.call(CMD_DEV_SUSPEND, &mut b)
        })();
        match r {
            Ok(()) => Ok(dev),
            Err(e) => {
                let _ = self.remove(name);
                Err(e)
            }
        }
    }

    /// Removes device `name` (it must be unused).
    pub fn remove(&self, name: &str) -> io::Result<()> {
        let mut b = buffer(name, 0, &[])?;
        self.call(CMD_DEV_REMOVE, &mut b)
    }

    /// Removes device `name` now, or (still open: a mount some process keeps) when its last user closes it.
    pub fn remove_deferred(&self, name: &str) -> io::Result<()> {
        let mut b = buffer(name, DEFERRED_REMOVE, &[])?;
        self.call(CMD_DEV_REMOVE, &mut b)
    }

    /// Suspends device `name` (I/O queues until resume).
    pub fn suspend(&self, name: &str) -> io::Result<()> {
        let mut b = buffer(name, SUSPEND, &[])?;
        self.call(CMD_DEV_SUSPEND, &mut b)
    }
}

/// (major, minor) of a block device node, followed through symlinks (/dev/block/by-name/super).
pub fn device_of(path: impl AsRef<Path>) -> io::Result<(u32, u32)> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let m = std::fs::metadata(path.as_ref())?;
    if !m.file_type().is_block_device() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{}: not a block device", path.as_ref().display()),
        ));
    }
    let r = m.rdev();
    Ok((((r >> 8) & 0xfff) as u32 | ((r >> 32) as u32 & !0xfff), (r & 0xff) as u32 | ((r >> 12) as u32 & !0xff)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel() {
        // From linux/dm-ioctl.h on x86_64/arm64 (_IOWR(0xfd, n, struct dm_ioctl), sizeof = 312).
        assert_eq!(req(CMD_VERSION), 0xc138_fd00);
        assert_eq!(req(CMD_DEV_CREATE), 0xc138_fd03);
        assert_eq!(req(CMD_TABLE_LOAD), 0xc138_fd09);
    }

    #[test]
    fn table_layout() {
        let t = table(&[
            Linear { sectors: 100, device: (259, 3), start: 2048 }.into(),
            Linear { sectors: 50, device: (259, 3), start: 4096 }.into(),
        ])
        .unwrap();
        // "259:3 2048" = 10 bytes + NUL → 40 + 11 = 51 → 56.
        assert_eq!(t.len(), 112);
        assert_eq!(u64::from_ne_bytes(t[56..64].try_into().unwrap()), 100); // second starts at sector 100
        assert_eq!(&t[24..30], b"linear");
        assert_eq!(&t[40..51], b"259:3 2048\0");
        assert_eq!(u32_at(&t, 20).unwrap(), 56);
    }

    #[test]
    fn names_are_checked_and_devs_decode() {
        assert!(buffer("a/b", 0, &[]).is_err());
        assert!(Control::open().is_err() || Control::open().unwrap().create("", &[], true).is_err());
        assert!(buffer(&"x".repeat(128), 0, &[]).is_err());
        assert_eq!(decode_dev((253 << 8) | 5), (253, 5));
        assert_eq!(decode_dev((259 << 8) | 0x12 | (0x3 << 20)), (259, 0x312));
    }
}
