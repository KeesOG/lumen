//! Boot image header versions 3 and 4 and the `vendor_boot` image (Android 11+, every GKI phone), read from the
//! format AOSP defines (`bootimg.h`). Readers, and [`with_ramdisk`]: the phone's own image with Lumen's ramdisk in place of the generic one (AUDIT U3).
//!
//! - `boot` (v3/v4): one 4096-byte header page, then kernel, ramdisk and (v4) a signature, each padded to 4096.
//!   `init_boot` (Android 13+) is the same image with no kernel: it carries the generic ramdisk.
//! - `vendor_boot` (v3/v4): header, then the vendor ramdisk(s), the DTB and (v4) a table naming each ramdisk and
//!   the bootconfig text, each padded to the page size the header gives.
//!
//! The images are another party's bytes (foreign): every read is checked, nothing here can panic.
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::ops::Range;

const BOOT_MAGIC: &[u8; 8] = b"ANDROID!";
const VENDOR_MAGIC: &[u8; 8] = b"VNDRBOOT";
/// The page size of a v3/v4 `boot` image (fixed by the format).
pub const BOOT_PAGE: usize = 4096;

fn u32_at(b: &[u8], at: usize) -> Result<u32, String> {
    let end = at.checked_add(4).ok_or("offset overflow")?;
    b.get(at..end)
        .and_then(|s| s.first_chunk::<4>())
        .map(|c| u32::from_le_bytes(*c))
        .ok_or_else(|| format!("image ends before the header field at {at}"))
}

fn len_at(b: &[u8], at: usize) -> Result<usize, String> {
    usize::try_from(u32_at(b, at)?).map_err(|_| "size too large".to_string())
}

fn text_at(b: &[u8], at: usize, n: usize) -> Result<String, String> {
    let end = at.checked_add(n).ok_or("offset overflow")?;
    let s = b.get(at..end).ok_or_else(|| format!("image ends before the text at {at}"))?;
    let s = s.split(|&c| c == 0).next().unwrap_or_default();
    Ok(String::from_utf8_lossy(s).into_owned())
}

/// Walks the sections after a header: each starts on a page boundary.
struct Sections<'a> {
    img: &'a [u8],
    page: usize,
    at: usize,
}

impl Sections<'_> {
    /// The next section of `len` bytes; an error when the image is shorter.
    fn take(&mut self, len: usize, what: &str) -> Result<Range<usize>, String> {
        let end = self.at.checked_add(len).filter(|&e| e <= self.img.len());
        let end = end.ok_or_else(|| format!("{what}: {len} bytes at {} are past the image's end", self.at))?;
        let range = self.at..end;
        let padded = len.div_ceil(self.page).checked_mul(self.page).ok_or("size overflow")?;
        self.at = self.at.checked_add(padded).ok_or("offset overflow")?;
        Ok(range)
    }
}

/// A `boot` or `init_boot` image with header version 3 or 4. Ranges are byte ranges of the image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Boot {
    pub header_version: u32,
    /// Empty in an `init_boot` image.
    pub kernel: Range<usize>,
    pub ramdisk: Range<usize>,
    /// v4: the boot signature block (may be empty).
    pub signature: Range<usize>,
    pub os_version: u32,
    pub cmdline: String,
}

/// The header version of an image that starts with the boot magic.
pub fn boot_version(img: &[u8]) -> Option<u32> {
    (img.get(..8)? == BOOT_MAGIC).then(|| u32_at(img, 40).ok()).flatten()
}

impl Boot {
    pub fn parse(img: &[u8]) -> Result<Boot, String> {
        if img.get(..8) != Some(BOOT_MAGIC.as_slice()) {
            return Err("not an Android boot image (no ANDROID! magic)".into());
        }
        let header_version = u32_at(img, 40)?;
        if !(3..=4).contains(&header_version) {
            return Err(format!("boot image header v{header_version}: not v3 or v4"));
        }
        let (kernel, ramdisk) = (len_at(img, 8)?, len_at(img, 12)?);
        let signature = if header_version == 4 { len_at(img, 1580)? } else { 0 };
        let mut s = Sections { img, page: BOOT_PAGE, at: BOOT_PAGE };
        Ok(Boot {
            header_version,
            kernel: s.take(kernel, "kernel")?,
            ramdisk: s.take(ramdisk, "ramdisk")?,
            signature: s.take(signature, "signature")?,
            os_version: u32_at(img, 16)?,
            cmdline: text_at(img, 44, 1536)?,
        })
    }
}

/// One ramdisk of a v4 `vendor_boot` image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ramdisk {
    pub name: String,
    /// 1 platform, 2 recovery, 3 kernel modules (AOSP `VENDOR_RAMDISK_TYPE_*`).
    pub kind: u32,
    pub data: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VendorBoot {
    pub header_version: u32,
    pub page_size: u32,
    /// All vendor ramdisks together, as the bootloader hands them over.
    pub ramdisk: Range<usize>,
    pub dtb: Range<usize>,
    /// v4: the named parts of `ramdisk`.
    pub ramdisks: Vec<Ramdisk>,
    /// v4: the bootconfig text (`key = value` lines), empty before.
    pub bootconfig: Range<usize>,
    pub cmdline: String,
    pub name: String,
}

/// The size of one ramdisk table entry as this code reads it (AOSP `vendor_ramdisk_table_entry_v4`).
const ENTRY: usize = 108;
/// More ramdisks than any image has; a larger count is a broken header.
const MAX_RAMDISKS: usize = 64;

impl VendorBoot {
    pub fn parse(img: &[u8]) -> Result<VendorBoot, String> {
        if img.get(..8) != Some(VENDOR_MAGIC.as_slice()) {
            return Err("not a vendor_boot image (no VNDRBOOT magic)".into());
        }
        let header_version = u32_at(img, 8)?;
        if !(3..=4).contains(&header_version) {
            return Err(format!("vendor_boot header v{header_version}: not v3 or v4"));
        }
        let page_size = u32_at(img, 12)?;
        let page = usize::try_from(page_size).map_err(|_| "page size too large")?;
        if !page.is_power_of_two() || !(2048..=65536).contains(&page) {
            return Err(format!("odd page size {page}"));
        }
        let (ramdisk_len, header_len, dtb_len) = (len_at(img, 24)?, len_at(img, 2096)?, len_at(img, 2100)?);
        let (table_len, count, entry_len, config_len) = if header_version == 4 {
            (len_at(img, 2112)?, len_at(img, 2116)?, len_at(img, 2120)?, len_at(img, 2124)?)
        } else {
            (0, 0, 0, 0)
        };
        let mut s = Sections { img, page, at: 0 };
        s.take(header_len, "header")?;
        let ramdisk = s.take(ramdisk_len, "vendor ramdisk")?;
        let dtb = s.take(dtb_len, "dtb")?;
        let table = s.take(table_len, "ramdisk table")?;
        let bootconfig = s.take(config_len, "bootconfig")?;

        let mut ramdisks = vec![];
        if count > MAX_RAMDISKS || (count > 0 && entry_len < ENTRY) {
            return Err(format!("ramdisk table: {count} entries of {entry_len} bytes"));
        }
        if count.checked_mul(entry_len).is_none_or(|n| n > table.len()) {
            return Err("ramdisk table: entries are past the table's end".into());
        }
        let table = img.get(table).unwrap_or_default();
        for e in table.chunks(entry_len.max(1)).take(count) {
            let (len, off) = (len_at(e, 0)?, len_at(e, 4)?);
            let start = ramdisk.start.checked_add(off).ok_or("offset overflow")?;
            let end = start.checked_add(len).filter(|&end| end <= ramdisk.end);
            let end =
                end.ok_or_else(|| format!("ramdisk table: {len} bytes at {off} are outside the vendor ramdisk"))?;
            ramdisks.push(Ramdisk { name: text_at(e, 12, 32)?, kind: u32_at(e, 8)?, data: start..end });
        }
        Ok(VendorBoot {
            header_version,
            page_size,
            ramdisk,
            dtb,
            ramdisks,
            bootconfig,
            cmdline: text_at(img, 28, 2048)?,
            name: text_at(img, 2080, 16)?,
        })
    }
}

/// The value of `key` in a bootconfig text (`key = value` or `key = "value"` lines), as the kernel passes it on.
pub fn bootconfig_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().trim_matches('"').to_string())
    })
}

/// The v3/v4 `boot` or `init_boot` image `img` with `ramdisk` in place of its own: the header (OS version, command
/// line), the kernel and the signature block's bytes are kept as they are; only the ramdisk and its size change.
/// (A v4 signature block certifies Google's kernel and ramdisk for the compliance tests; no bootloader reads it.)
pub fn with_ramdisk(img: &[u8], ramdisk: &[u8]) -> Result<Vec<u8>, String> {
    let b = Boot::parse(img)?;
    let size = u32::try_from(ramdisk.len()).map_err(|_| "ramdisk larger than the format allows")?;
    let mut out = img.get(..BOOT_PAGE).ok_or("image shorter than its header")?.to_vec();
    if let Some(field) = out.get_mut(12..16) {
        field.copy_from_slice(&size.to_le_bytes());
    }
    for part in [img.get(b.kernel).unwrap_or_default(), ramdisk, img.get(b.signature).unwrap_or_default()] {
        out.extend_from_slice(part);
        let padded = out.len().div_ceil(BOOT_PAGE).checked_mul(BOOT_PAGE).ok_or("size overflow")?;
        out.resize(padded, 0);
    }
    Ok(out)
}

/// How a ramdisk is packed, from its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Packing {
    /// A plain "newc" archive.
    Plain,
    Gzip,
    /// The LZ4 legacy frame.
    Lz4,
    /// Something else (the kernel may know it; Lumen does not write it).
    Other,
}

impl Packing {
    pub fn of(ramdisk: &[u8]) -> Option<Packing> {
        Some(match ramdisk.get(..4)? {
            [0x1f, 0x8b, ..] => Packing::Gzip,
            m if m == crate::lz4::LEGACY_MAGIC => Packing::Lz4,
            b"0707" => Packing::Plain,
            _ => Packing::Other,
        })
    }

    /// The packing for Lumen's ramdisk on a phone whose generic ramdisk is `stock` and whose vendor ramdisk (None
    /// before `vendor_boot`) is `vendor`. The bootloader hands the kernel the vendor ramdisk with the generic one
    /// right after it, and the kernel's LZ4 unpacker takes what follows an LZ4 frame as more of it: after an LZ4
    /// ramdisk only LZ4 can come. So: the stock ramdisk's own packing, else (an empty one) the vendor's.
    pub fn for_phone(stock: &[u8], vendor: Option<&[u8]>) -> Packing {
        match Packing::of(stock).or_else(|| vendor.and_then(Packing::of)) {
            Some(Packing::Lz4) => Packing::Lz4,
            Some(Packing::Gzip) => Packing::Gzip,
            // Plain is read by every kernel, whatever came before it but LZ4.
            _ => Packing::Plain,
        }
    }

    /// `archive` (a plain "newc" archive) packed this way.
    pub fn pack(self, archive: &[u8]) -> Vec<u8> {
        match self {
            Packing::Lz4 => crate::lz4::legacy(archive),
            Packing::Gzip => crate::gzip::pack(archive),
            Packing::Plain | Packing::Other => archive.to_vec(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    fn boot(version: u32) -> Vec<u8> {
        let mut img = vec![0u8; BOOT_PAGE];
        img[..8].copy_from_slice(BOOT_MAGIC);
        put(&mut img, 8, 5000);
        put(&mut img, 12, 100);
        put(&mut img, 40, version);
        img[44..56].copy_from_slice(b"console=tty0");
        if version == 4 {
            put(&mut img, 1580, 16);
        }
        for (len, fill) in [(5000usize, 1u8), (100, 2), (if version == 4 { 16 } else { 0 }, 3)] {
            img.extend(std::iter::repeat_n(fill, len));
            img.resize(img.len().div_ceil(BOOT_PAGE) * BOOT_PAGE, 0);
        }
        img
    }

    #[test]
    fn boot_v3_and_v4_sections_are_found() {
        for v in [3, 4] {
            let img = boot(v);
            let b = Boot::parse(&img).unwrap();
            assert_eq!((b.header_version, b.kernel.len(), b.ramdisk.len()), (v, 5000, 100));
            assert!(img[b.kernel.clone()].iter().all(|&c| c == 1) && img[b.ramdisk.clone()].iter().all(|&c| c == 2));
            assert_eq!(b.signature.len(), if v == 4 { 16 } else { 0 });
            assert_eq!(b.cmdline, "console=tty0");
            assert_eq!(boot_version(&img), Some(v));
        }
    }

    fn vendor() -> Vec<u8> {
        let page = 4096usize;
        let mut img = vec![0u8; page];
        img[..8].copy_from_slice(VENDOR_MAGIC);
        put(&mut img, 8, 4);
        put(&mut img, 12, page as u32);
        put(&mut img, 24, 300); // two ramdisks: 100 + 200
        img[28..40].copy_from_slice(b"bootopt=64S3");
        img[2080..2084].copy_from_slice(b"k69v");
        put(&mut img, 2096, 2128);
        put(&mut img, 2100, 50);
        put(&mut img, 2112, 2 * ENTRY as u32);
        put(&mut img, 2116, 2);
        put(&mut img, 2120, ENTRY as u32);
        let config = b"androidboot.hardware = \"mt6789\"\nandroidboot.boot_devices = soc/11270000.ufshci\n";
        put(&mut img, 2124, config.len() as u32);
        let mut table = vec![0u8; 2 * ENTRY];
        for (i, (len, off, kind, name)) in [(100u32, 0u32, 1u32, &b""[..]), (200, 100, 3, b"dlkm")].iter().enumerate() {
            let e = &mut table[i * ENTRY..(i + 1) * ENTRY];
            put(e, 0, *len);
            put(e, 4, *off);
            put(e, 8, *kind);
            e[12..12 + name.len()].copy_from_slice(name);
        }
        for part in [vec![7u8; 300], vec![8u8; 50], table, config.to_vec()] {
            img.extend(part);
            img.resize(img.len().div_ceil(page) * page, 0);
        }
        img
    }

    #[test]
    fn vendor_boot_v4_ramdisks_and_bootconfig_are_found() {
        let img = vendor();
        let v = VendorBoot::parse(&img).unwrap();
        assert_eq!(
            (v.ramdisk.len(), v.dtb.len(), v.name.as_str(), v.cmdline.as_str()),
            (300, 50, "k69v", "bootopt=64S3")
        );
        assert_eq!(v.ramdisks.len(), 2);
        assert_eq!((v.ramdisks[1].name.as_str(), v.ramdisks[1].kind, v.ramdisks[1].data.len()), ("dlkm", 3, 200));
        assert_eq!(v.ramdisks[1].data.start, v.ramdisk.start + 100);
        let text = String::from_utf8_lossy(&img[v.bootconfig.clone()]).into_owned();
        assert_eq!(bootconfig_value(&text, "androidboot.hardware").as_deref(), Some("mt6789"));
        assert_eq!(bootconfig_value(&text, "androidboot.boot_devices").as_deref(), Some("soc/11270000.ufshci"));
    }

    #[test]
    fn a_new_ramdisk_changes_only_the_ramdisk() {
        for v in [3, 4] {
            let img = boot(v);
            let old = Boot::parse(&img).unwrap();
            for new in [vec![], vec![9u8; 4096], vec![9u8; 70_001]] {
                let out = with_ramdisk(&img, &new).unwrap();
                let b = Boot::parse(&out).unwrap();
                assert_eq!(&out[b.ramdisk.clone()], &new[..]);
                assert_eq!(&out[b.kernel.clone()], &img[old.kernel.clone()]);
                assert_eq!(&out[b.signature.clone()], &img[old.signature.clone()]);
                assert_eq!((b.cmdline.as_str(), b.os_version, b.header_version), ("console=tty0", old.os_version, v));
                assert_eq!(out.len() % BOOT_PAGE, 0);
                // Every header byte but the ramdisk size is the phone's own.
                assert_eq!((&out[..12], &out[16..BOOT_PAGE]), (&img[..12], &img[16..BOOT_PAGE]));
            }
            for cut in (0..img.len()).step_by(97) {
                let _ = with_ramdisk(&img[..cut], &[1, 2, 3]);
            }
        }
    }

    #[test]
    fn lumens_ramdisk_is_packed_as_the_phones_own() {
        let lz4 = crate::lz4::legacy(b"0707010000");
        let gz = crate::gzip::store(b"0707010000");
        assert_eq!(Packing::for_phone(&lz4, None), Packing::Lz4);
        assert_eq!(Packing::for_phone(&gz, Some(&lz4)), Packing::Gzip);
        // From the corpus (Pixel 6): `boot` has no ramdisk at all, the vendor's is LZ4.
        assert_eq!(Packing::for_phone(&[], Some(&lz4)), Packing::Lz4);
        assert_eq!(Packing::for_phone(&[], None), Packing::Plain);
        assert_eq!(Packing::for_phone(b"0707010000", Some(&gz)), Packing::Plain);
        assert_eq!(Packing::of(&Packing::Lz4.pack(b"0707")), Some(Packing::Lz4));
        assert_eq!(Packing::of(&Packing::Gzip.pack(b"0707")), Some(Packing::Gzip));
        assert_eq!(Packing::of(b"\xfd7zX"), Some(Packing::Other));
        assert_eq!(Packing::of(b"07"), None);
    }

    #[test]
    fn broken_images_are_refused_not_a_panic() {
        // Every cut of both images, and every header size field at its largest.
        for img in [boot(4), vendor()] {
            for cut in (0..img.len()).step_by(97) {
                let _ = Boot::parse(&img[..cut]);
                let _ = VendorBoot::parse(&img[..cut]);
            }
        }
        for at in [8, 12, 1580] {
            let mut img = boot(4);
            put(&mut img, at, u32::MAX);
            assert!(Boot::parse(&img).is_err(), "field at {at}");
        }
        for at in [12, 24, 2096, 2100, 2112, 2116, 2120, 2124] {
            let mut img = vendor();
            put(&mut img, at, u32::MAX);
            assert!(VendorBoot::parse(&img).is_err(), "field at {at}");
        }
        // A table entry that points outside the ramdisk.
        let mut img = vendor();
        let v = VendorBoot::parse(&img).unwrap();
        let table = v.dtb.start + 4096;
        put(&mut img, table + 4, 250);
        assert!(VendorBoot::parse(&img).unwrap_err().contains("outside the vendor ramdisk"));
    }
}
