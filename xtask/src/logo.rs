//! D73: the phone's boot logo. MediaTek backend: the `logo` partition is a mkimg block ("logo") holding a picture
//! table (count, total size, offsets) and zlib streams of full-screen BGRA pictures, followed by the vendor's
//! other mkimg blocks (signatures). Lumen's light replaces the boot picture (the table's first) and every picture
//! that is byte-identical to it (the kernel's copy) in the vendor's own file (the stock backup when there is one, as
//! an earlier tool may have changed only the first); everything else the vendor ships is kept byte for byte.

use crate::{R, root, stock_partition};
use std::fs;
use std::path::Path;
use std::process::Command;

const MKIMG_MAGIC: u32 = 0x5888_1688;
const MKIMG_HEADER: usize = 512;
const ALIGN: usize = 16;

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    let s = b.get(at..at.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn align(n: usize) -> Option<usize> {
    n.checked_add(ALIGN - 1).map(|v| v / ALIGN * ALIGN)
}

/// The partition, read apart.
#[derive(Debug, PartialEq)]
pub struct Logo<'a> {
    header: &'a [u8],
    /// The pictures' zlib streams, in table order.
    pictures: Vec<&'a [u8]>,
    /// The vendor's blocks after the logo block (from its 16-aligned end to the last non-zero byte).
    tail: &'a [u8],
}

impl<'a> Logo<'a> {
    pub fn parse(img: &'a [u8]) -> R<Self> {
        let header = img.get(..MKIMG_HEADER).ok_or("shorter than a mkimg header")?;
        if u32_at(header, 0) != Some(MKIMG_MAGIC) {
            return Err("not a MediaTek mkimg block (magic)".into());
        }
        let size = u32_at(header, 4).ok_or("header")? as usize;
        let end = MKIMG_HEADER.checked_add(size).ok_or("size overflows")?;
        let data = img.get(MKIMG_HEADER..end).ok_or("logo block runs past the partition")?;
        let count = u32_at(data, 0).ok_or("no picture count")? as usize;
        if u32_at(data, 4) != Some(size as u32) {
            return Err("picture table's total size differs from the block's".into());
        }
        let table_end = count.checked_mul(4).and_then(|n| n.checked_add(8)).ok_or("count overflows")?;
        if count == 0 || table_end > data.len() {
            return Err(format!("{count} pictures do not fit in {} bytes", data.len()));
        }
        let mut offsets = Vec::with_capacity(count);
        for i in 0..count {
            let o = u32_at(data, 8 + i * 4).ok_or("table")? as usize;
            if o < table_end || offsets.last().is_some_and(|&p| o <= p) {
                return Err(format!("picture {i} at {o}: offsets must rise after the table"));
            }
            offsets.push(o);
        }
        offsets.push(data.len());
        let mut pictures = Vec::with_capacity(count);
        for w in offsets.windows(2) {
            pictures.push(data.get(w[0]..w[1]).ok_or("picture past the block")?);
        }
        let from = align(end).ok_or("size")?.min(img.len());
        let rest = img.get(from..).unwrap_or(&[]);
        let used = rest.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
        Ok(Self { header, pictures, tail: rest.get(..used).unwrap_or(&[]) })
    }

    /// The decompressed boot picture.
    pub fn boot_picture(&self) -> R<Vec<u8>> {
        let z = self.pictures.first().ok_or("no pictures")?;
        miniz_oxide::inflate::decompress_to_vec_zlib(z).map_err(|e| format!("boot picture: {e:?}"))
    }

    /// Which pictures show the boot picture: the first and every byte-identical copy.
    pub fn boot_roles(&self) -> Vec<bool> {
        let boot = self.pictures.first().copied();
        self.pictures.iter().map(|&p| Some(p) == boot).collect()
    }

    /// The partition (`size` bytes) with `new` (zlib) in place of the pictures marked in `roles`; how many pictures
    /// were replaced.
    pub fn with_boot_picture(&self, new: &[u8], roles: &[bool], size: usize) -> R<(Vec<u8>, usize)> {
        if roles.len() != self.pictures.len() {
            return Err(format!("{} roles for {} pictures", roles.len(), self.pictures.len()));
        }
        let pics: Vec<&[u8]> = self.pictures.iter().zip(roles).map(|(&p, &r)| if r { new } else { p }).collect();
        let replaced = roles.iter().filter(|&&r| r).count();
        let table = 8 + pics.len() * 4;
        let total = table + pics.iter().map(|p| p.len()).sum::<usize>();
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(self.header);
        out[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(pics.len() as u32).to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        let mut at = table;
        for p in &pics {
            out.extend_from_slice(&(at as u32).to_le_bytes());
            at += p.len();
        }
        for p in &pics {
            out.extend_from_slice(p);
        }
        out.resize(align(out.len()).ok_or("size")?, 0);
        out.extend_from_slice(self.tail);
        if out.len() > size {
            return Err(format!("new logo is {} bytes, the partition {size}", out.len()));
        }
        out.resize(size, 0);
        Ok((out, replaced))
    }
}

/// The phone's screen size (kernel-standard: a DRM connector's modes, else the fbdev mode).
fn phone_screen(lum: &Path) -> R<(u32, u32)> {
    let cat = |p: &str| -> Option<String> {
        let o = Command::new(lum).args(["run", "cat", p]).output().ok()?;
        o.status.success().then(|| String::from_utf8_lossy(&o.stdout).into_owned())
    };
    let mut tried = Vec::new();
    if let Ok(o) = Command::new(lum).args(["run", "ls", "/sys/class/drm"]).output() {
        for c in String::from_utf8_lossy(&o.stdout).split_whitespace().filter(|c| c.contains('-')) {
            tried.push(format!("/sys/class/drm/{c}/modes"));
        }
    }
    tried.push("/sys/class/graphics/fb0/modes".into());
    for p in &tried {
        // "720x1560" (DRM) or "U:720x1560p-0" (fbdev).
        let Some(s) = cat(p) else { continue };
        let Some(line) = s.lines().next() else { continue };
        let m = line.rsplit(':').next().unwrap_or(line);
        let (w, h) = m.split_once('x').ok_or_else(|| format!("{p}: {line}"))?;
        let h: String = h.chars().take_while(char::is_ascii_digit).collect();
        if let (Ok(w), Ok(h)) = (w.parse(), h.parse()) {
            return Ok((w, h));
        }
    }
    Err(format!("no screen mode in {tried:?}"))
}

/// `cargo xtask logo`: back up the phone's `logo` partition, put Lumen's light in, write it, read it back.
pub fn install(device: &str, dry: bool) -> R<()> {
    let lum = root().join("target/debug/lum");
    let bdir = root().join(".private/backup");
    fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let bak = bdir.join(format!("logo-lum-{secs}.img"));
    let st = Command::new(&lum)
        .args(["pull", "/dev/block/by-name/logo", bak.to_str().ok_or("path")?])
        .status()
        .map_err(|e| format!("lum: {e}"))?;
    if !st.success() {
        return Err("reading the logo partition failed: nothing written".into());
    }
    let old = fs::read(&bak).map_err(|e| e.to_string())?;
    println!("backup  {} ({} KiB)", bak.display(), old.len() / 1024);
    let logo = Logo::parse(&old)?;
    let (w, h) = phone_screen(&lum)?;
    let boot = logo.boot_picture()?;
    if boot.len() != w as usize * h as usize * 4 {
        return Err(format!("boot picture is {} bytes, not {w}x{h} BGRA: unknown layout, nothing written", boot.len()));
    }
    let fmt = display::PixelFormat { r: 16, g: 8, b: 0, a: Some(24) };
    let m = display::Mode { width: w, height: h, stride: w as usize * 4, format: fmt, buffers: 1 };
    let z = miniz_oxide::deflate::compress_to_vec_zlib(&glow::logo(&m), 9);
    let stock = stock_partition(device, "logo").ok();
    let roles = match stock.as_deref().map(Logo::parse) {
        Some(Ok(s)) if s.pictures.len() == logo.pictures.len() => s.boot_roles(),
        _ => logo.boot_roles(),
    };
    let (new, n) = logo.with_boot_picture(&z, &roles, old.len())?;
    Logo::parse(&new)?.boot_picture().map(|p| p.len() == boot.len()).ok().filter(|&ok| ok).ok_or("self-check")?;
    let img = root().join(".private/boot/logo-lumen.img");
    fs::write(&img, &new).map_err(|e| e.to_string())?;
    println!("logo    {} ({n} of {} pictures replaced, {w}x{h})", img.display(), logo.pictures.len());
    if dry {
        return Ok(());
    }
    let st = Command::new(&lum).args(["flash", "logo", img.to_str().ok_or("path")?]).status();
    match st {
        Ok(s) if s.success() => Ok(()),
        _ => Err(format!("lum flash logo failed; the old partition: {}", bak.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn z(b: &[u8]) -> Vec<u8> {
        miniz_oxide::deflate::compress_to_vec_zlib(b, 6)
    }

    /// A partition like the vendor's: 3 pictures (the third a copy of the first), then a signature block.
    fn sample() -> Vec<u8> {
        let pics = [z(&[1; 64]), z(&[2; 64]), z(&[1; 64])];
        let table = 8 + 4 * pics.len();
        let total = table + pics.iter().map(Vec::len).sum::<usize>();
        let mut img = vec![0u8; MKIMG_HEADER];
        img[..4].copy_from_slice(&MKIMG_MAGIC.to_le_bytes());
        img[4..8].copy_from_slice(&(total as u32).to_le_bytes());
        img[8..12].copy_from_slice(b"logo");
        img.extend_from_slice(&3u32.to_le_bytes());
        img.extend_from_slice(&(total as u32).to_le_bytes());
        let mut at = table;
        for p in &pics {
            img.extend_from_slice(&(at as u32).to_le_bytes());
            at += p.len();
        }
        for p in &pics {
            img.extend_from_slice(p);
        }
        img.resize(align(img.len()).unwrap(), 0);
        img.extend_from_slice(&MKIMG_MAGIC.to_le_bytes());
        img.extend_from_slice(b"\x03\0\0\0cert");
        img.resize(4096, 0);
        img
    }

    #[test]
    fn the_boot_picture_and_its_copies_are_replaced_and_the_rest_kept() {
        let img = sample();
        let old = Logo::parse(&img).unwrap();
        assert_eq!(old.pictures.len(), 3);
        assert_eq!(old.boot_picture().unwrap(), vec![1; 64]);
        let new_pic = z(&[7; 100]);
        let (new, n) = old.with_boot_picture(&new_pic, &old.boot_roles(), img.len()).unwrap();
        assert_eq!((n, new.len()), (2, img.len()));
        let got = Logo::parse(&new).unwrap();
        assert_eq!(got.pictures, vec![&new_pic[..], old.pictures[1], &new_pic[..]]);
        assert_eq!(got.tail, old.tail);
        assert_eq!(&got.header[8..], &old.header[8..], "only the size changes in the header");
        // Unchanged picture: the same partition.
        let (same, _) = old.with_boot_picture(old.pictures[0], &old.boot_roles(), img.len()).unwrap();
        assert_eq!(same, img);
    }

    #[test]
    fn broken_partitions_are_refused_not_read() {
        let img = sample();
        assert!(Logo::parse(&img[..100]).is_err());
        assert!(Logo::parse(&[0u8; 600]).is_err());
        for (at, v) in [(4, u32::MAX), (MKIMG_HEADER, u32::MAX), (MKIMG_HEADER, 0), (MKIMG_HEADER + 8, 0)] {
            let mut b = img.clone();
            b[at..at + 4].copy_from_slice(&v.to_le_bytes());
            assert!(Logo::parse(&b).is_err(), "field at {at} = {v:#x}");
        }
        // Offsets out of order.
        let mut b = img.clone();
        b.copy_within(MKIMG_HEADER + 12..MKIMG_HEADER + 16, MKIMG_HEADER + 8);
        b[MKIMG_HEADER + 12..MKIMG_HEADER + 16].copy_from_slice(&20u32.to_le_bytes());
        assert!(Logo::parse(&b).is_err());
        // Every cut is refused or parsed, never a panic.
        for cut in 0..img.len() {
            let _ = Logo::parse(&img[..cut]);
        }
        // Too big for the partition.
        let old = Logo::parse(&img).unwrap();
        assert!(old.with_boot_picture(&vec![0; 8000], &old.boot_roles(), img.len()).is_err());
        assert!(old.with_boot_picture(&[], &[true], img.len()).is_err(), "roles must match the pictures");
    }

    /// LUMEN_LOGO_IMG=<a dumped logo partition>: it reads apart and goes back together byte for byte.
    #[test]
    fn a_real_partition_round_trips() {
        let Ok(path) = std::env::var("LUMEN_LOGO_IMG") else { return };
        let img = fs::read(path).unwrap();
        let l = Logo::parse(&img).unwrap();
        let roles = l.boot_roles();
        let (back, _) = l.with_boot_picture(l.pictures[0], &roles, img.len()).unwrap();
        assert!(back == img, "round trip differs");
        let copies: Vec<usize> = (0..l.pictures.len()).filter(|&i| l.pictures[i] == l.pictures[0]).collect();
        eprintln!(
            "{} pictures, boot picture {} bytes, copies at {copies:?}, tail {} bytes",
            l.pictures.len(),
            l.boot_picture().unwrap().len(),
            l.tail.len()
        );
    }
}
