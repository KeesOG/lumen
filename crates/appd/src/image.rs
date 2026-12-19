//! An installed `.lum` as a read-only tree (D50 (3), D54 (1)): the file through a loop device, the kernel's
//! dm-verity on top with the signed root, the image proven plain by Lumen's own strict reader (D95), then ext4
//! mounted read-only, nosuid, nodev. Every page the app reads is checked
//! by the kernel against the root; a changed page reads as an I/O error.

use lumfile::{BLOCK, Footer, MAX_MANIFEST, Manifest};
use std::fs::File;
use std::io::{self, Read};

const MS_RDONLY: u64 = 1;
const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;

/// A mapped and mounted app image.
#[derive(Debug)]
pub struct Mounted {
    pub dir: String,
    /// The verity device's name (`/dev/block/mapper/<dm>`).
    pub dm: String,
}

fn other(e: impl Into<String>) -> io::Error {
    io::Error::other(e.into())
}

/// Maps `file` (whose signed footer is `f`) as dm-verity device `name` and mounts it at `dir`.
pub fn mount(file: &File, f: &Footer, name: &str, dir: &str) -> io::Result<Mounted> {
    let len = f
        .data_blocks
        .checked_add(f.hash_blocks)
        .and_then(|b| b.checked_mul(BLOCK))
        .ok_or_else(|| other("image size"))?;
    // The loop device frees itself when its last user (the verity map) closes it.
    let (_dev, loop_path) = apex::attach(file, 0, len)?;
    let (major, minor) = dm::device_of(&loop_path)?;
    let table =
        [dm::Target { sectors: f.sectors(), kind: "verity", params: f.verity_params(&format!("{major}:{minor}")) }];
    let ctl = dm::Control::open()?;
    let (vmaj, vmin) = ctl.create(name, &table, true).map_err(|e| other(format!("verity map {name}: {e}")))?;
    let node = format!("/dev/block/mapper/{name}");
    std::fs::create_dir_all("/dev/block/mapper")?;
    let _ = std::fs::remove_file(&node);
    let mounted = (|| {
        lsys::make_node(&node, lsys::S_IFBLK, 0o600, vmaj, vmin)?;
        // D95: before the kernel's ext4 code sees it, the image is proven to be exactly what Lumen's writer makes.
        // Read through the verity map: the bytes proven are the bytes mounted, and a changed page fails the read.
        let bytes = f.data_blocks.checked_mul(BLOCK).ok_or_else(|| other("image size"))?;
        ext4fmt::image::check(&File::open(&node)?, bytes).map_err(other)?;
        std::fs::create_dir_all(dir)?;
        lsys::mount_fs(&node, dir, "ext4", MS_RDONLY | MS_NOSUID | MS_NODEV, "")
    })();
    if let Err(e) = mounted {
        let _ = ctl.remove(name);
        let _ = std::fs::remove_file(&node);
        return Err(e);
    }
    Ok(Mounted { dir: dir.to_string(), dm: name.to_string() })
}

/// Unmounts (now, for new users; running apps keep their view) and lets the map go when its last user does.
pub fn unmount(m: &Mounted) {
    let _ = lsys::unmount(&m.dir);
    let _ = std::fs::remove_dir(&m.dir);
    if let Ok(ctl) = dm::Control::open() {
        let _ = ctl.remove_deferred(&m.dm);
    }
    let _ = std::fs::remove_file(format!("/dev/block/mapper/{}", m.dm));
}

/// The image's manifest (foreign bytes) checked against the footer that signed the image.
pub fn manifest(m: &Mounted, f: &Footer) -> io::Result<Manifest> {
    let mut buf = Vec::new();
    File::open(format!("{}/manifest", m.dir))?.take(MAX_MANIFEST as u64 + 1).read_to_end(&mut buf)?;
    let man = Manifest::parse(&buf).map_err(other)?;
    if !man.matches(f) {
        return Err(other(format!(
            "the manifest says {} v{}, the signed footer {} v{}",
            man.id, man.version, f.id, f.version
        )));
    }
    Ok(man)
}

/// The image's `icon` file (D86), at most [`ICON_MAX`] bytes: empty when it has none or it is longer (an icon that
/// does not read is the shell's to leave out; appd only bounds what it passes on).
pub fn icon(m: &Mounted) -> Vec<u8> {
    let mut buf = Vec::new();
    let read = File::open(format!("{}/icon", m.dir)).and_then(|f| f.take(ICON_MAX as u64 + 1).read_to_end(&mut buf));
    if read.is_err() || buf.len() > ICON_MAX {
        return vec![];
    }
    buf
}

/// The longest icon passed on (lumicon's limit; kept here so appd needs no drawing code).
pub const ICON_MAX: usize = 8 * 1024;

/// Reads every page through the verity map once (at install): a page that does not match is an error now, not
/// when the app first touches it. Streams; memory stays at one buffer.
pub fn check_all(m: &Mounted) -> io::Result<()> {
    let mut dev = File::open(format!("/dev/block/mapper/{}", m.dm))?;
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0u64;
    loop {
        match dev.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => at += n as u64,
            Err(e) => return Err(other(format!("page {} does not match the signed tree: {e}", at / BLOCK))),
        }
    }
}
