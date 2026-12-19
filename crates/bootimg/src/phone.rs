//! One phone's Lumen image, built from the phone's own boot image (D102): the kernel, the device tree and every
//! header value stay the phone's, only the ramdisk becomes Lumen's. The one routine `cargo xtask image`, the
//! firmware check and the installer share, for every header version.
//!
//! The stock image is another party's file (a maker's download, a user's backup): every read is checked, nothing
//! here can panic, and an image that does not fit its partition is an error, never a truncated write.
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use crate::gki::{self, Packing};
use crate::{BootImage, kernel};

/// What the phone ships, as far as the image needs it.
#[derive(Debug, Clone, Copy)]
pub struct Stock<'a> {
    /// The image that carries the generic ramdisk on this phone: `init_boot` where the phone has one, else `boot`
    /// (or `recovery`, which has the same layout).
    pub image: &'a [u8],
    /// The ramdisk of the phone's `vendor_boot`, when it has one ([`vendor_ramdisk`]): the bootloader puts Lumen's
    /// right behind it, so its packing decides ours.
    pub vendor_ramdisk: Option<&'a [u8]>,
    /// The bytes the image may take: the partition's size. None for an image that is only started from memory.
    pub room: Option<usize>,
    /// This phone's bootloader tells the kernel to skip the ramdisk (two slots, launched before Android 10): the
    /// word is renamed in the kernel so that it starts Lumen's.
    pub skips_ramdisk: bool,
}

/// What was done to the kernel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kernel {
    Kept,
    /// The bootloader's skip word was renamed; the kernel's packed size before and after.
    Renamed {
        before: usize,
        after: usize,
    },
    /// The phone was said to skip the ramdisk, but its kernel does not know the word: kept as it is.
    NoWord,
}

#[derive(Debug, Clone)]
pub struct Image {
    pub bytes: Vec<u8>,
    pub header_version: u32,
    /// How Lumen's ramdisk is packed in it, and its size as packed.
    pub packing: Packing,
    pub ramdisk_len: usize,
    pub kernel: Kernel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The stock image is not a boot image Lumen reads.
    Format(String),
    /// The kernel has to be changed for this phone and could not be (AUDIT U9).
    Kernel(String),
    /// The image is larger than the partition (AUDIT U10).
    TooLarge { image: usize, room: usize, packing: Packing, ramdisk: usize },
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Format(e) => write!(f, "{e}"),
            Error::Kernel(e) => {
                write!(f, "this phone's bootloader tells the kernel to skip the ramdisk, and {e}")
            }
            Error::TooLarge { image, room, packing, ramdisk } => write!(
                f,
                "the image with Lumen's ramdisk ({}K as {packing:?}) is {}K: more than the partition's {}K",
                ramdisk >> 10,
                image >> 10,
                room >> 10
            ),
        }
    }
}

/// Lumen's ramdisk for one try (D102): a small archive with the installer's settings for this start
/// (`lumen/install.conf`), then `archive` as it was signed. The kernel unpacks one after the other; Lumen's init
/// reads from that file only what makes a start more careful (try mode and its time limit).
///
/// The settings come first on purpose: whatever cuts the ramdisk short (a bootloader, a kernel that stops at the
/// first archive) then leaves no `/init`, so Lumen cannot start at all. It can never start without try mode.
pub fn try_archive(archive: &[u8], limit_secs: u64) -> Vec<u8> {
    with_settings(
        archive,
        &format!("# written by the installer for one start from memory\ntry=1\nlimit={limit_secs}\n"),
    )
}

/// Lumen's ramdisk for one phone (D104): the dm-verity values the installer read from that phone's verified-boot
/// images (`pin_lines`: one line per partition, as `avb::Hashtree::pin_line` writes them), in front of `archive`
/// as it was signed. Plain values only; init takes nothing else from this file.
pub fn phone_archive(archive: &[u8], pin_lines: &[String]) -> Vec<u8> {
    let mut conf = String::from("# written by the installer: values read from this phone (D104)\n");
    for l in pin_lines.iter().filter(|l| !l.contains('\n')) {
        conf.push_str("verity=");
        conf.push_str(l);
        conf.push('\n');
    }
    with_settings(archive, &conf)
}

/// A small archive holding the installer's settings file, then `archive` as it was signed.
fn with_settings(archive: &[u8], conf: &str) -> Vec<u8> {
    let mut extra = crate::cpio::Archive::new();
    extra.dir("lumen");
    extra.file("lumen/install.conf", 0o644, conf.as_bytes());
    let mut out = extra.finish();
    // The kernel wants the next archive on a 4-byte boundary.
    out.resize(out.len().div_ceil(4).saturating_mul(4), 0);
    out.extend_from_slice(archive);
    out
}

/// The ramdisk inside a `vendor_boot` image, for [`Stock::vendor_ramdisk`].
pub fn vendor_ramdisk(vendor_boot: &[u8]) -> Result<&[u8], String> {
    let v = gki::VendorBoot::parse(vendor_boot)?;
    vendor_boot.get(v.ramdisk).ok_or_else(|| "vendor_boot: its ramdisk lies outside the image".to_string())
}

/// The phone's image with `archive` (Lumen's ramdisk, a plain "newc" archive) in place of its own ramdisk.
pub fn image(stock: &Stock, archive: &[u8]) -> Result<Image, Error> {
    let fits = |image: usize, packing: Packing, ramdisk: usize| match stock.room {
        Some(room) if image > room => Err(Error::TooLarge { image, room, packing, ramdisk }),
        _ => Ok(()),
    };
    match gki::boot_version(stock.image) {
        // Header v3/v4: packed as the phone's own ramdisks are, since the bootloader hands the kernel the vendor's
        // ramdisk with this one right after it.
        Some(3 | 4) => {
            let old = gki::Boot::parse(stock.image).map_err(Error::Format)?;
            let own = stock.image.get(old.ramdisk).unwrap_or_default();
            let packing = Packing::for_phone(own, stock.vendor_ramdisk);
            let packed = packing.pack(archive);
            let bytes = gki::with_ramdisk(stock.image, &packed).map_err(Error::Format)?;
            fits(bytes.len(), packing, packed.len())?;
            Ok(Image {
                bytes,
                header_version: old.header_version,
                packing,
                ramdisk_len: packed.len(),
                kernel: Kernel::Kept,
            })
        }
        // v0-v2: a plain archive when it fits (every kernel unpacks it), else packed as the phone's own is.
        _ => {
            let mut img = BootImage::parse(stock.image).map_err(Error::Format)?;
            let mut done = Kernel::Kept;
            if stock.skips_ramdisk {
                done = match kernel::without_skip_initramfs(&img.kernel).map_err(Error::Kernel)? {
                    Some(k) => {
                        let before = img.kernel.len();
                        img.kernel = k;
                        Kernel::Renamed { before, after: img.kernel.len() }
                    }
                    None => Kernel::NoWord,
                };
            }
            let (bytes, packing) = img.with_ramdisk(archive, stock.room.unwrap_or(usize::MAX));
            let ramdisk_len = BootImage::parse(&bytes).map_err(Error::Format)?.ramdisk.len();
            fits(bytes.len(), packing, ramdisk_len)?;
            Ok(Image { bytes, header_version: img.header_version, packing, ramdisk_len, kernel: done })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put(b: &mut [u8], at: usize, v: u32) {
        b[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }

    /// A v2 image as a maker's tool writes it: page 2048, a kernel, a gzip ramdisk and a device tree.
    fn old_image(kernel: &[u8]) -> Vec<u8> {
        let mut h = vec![0u8; 2048];
        h[..8].copy_from_slice(b"ANDROID!");
        put(&mut h, 36, 2048);
        put(&mut h, 40, 2);
        let mut img = BootImage::parse(&h).map(|mut b| {
            b.kernel = kernel.to_vec();
            b.ramdisk = crate::gzip::pack(b"the phone's own ramdisk");
            b.dtb = b"device tree".to_vec();
            b
        });
        img.as_mut().unwrap().write()
    }

    /// A v4 `init_boot` image: no kernel, an LZ4 ramdisk.
    fn new_image() -> Vec<u8> {
        let ramdisk = crate::lz4::legacy(b"the generic ramdisk");
        let mut img = vec![0u8; 4096];
        img[..8].copy_from_slice(b"ANDROID!");
        put(&mut img, 12, ramdisk.len() as u32);
        put(&mut img, 20, 4096);
        put(&mut img, 40, 4);
        img.extend_from_slice(&ramdisk);
        img.resize(8192, 0);
        img
    }

    #[test]
    fn the_phones_values_go_in_front_one_line_each() {
        let mut signed = crate::cpio::Archive::new();
        signed.file("init", 0o755, b"lumen");
        let signed = signed.finish();
        let lines = vec!["vendor 1 2 3".to_string(), "bad\ntry=1".to_string(), "product 4 5 6".to_string()];
        let both = phone_archive(&signed, &lines);
        assert!(both.ends_with(&signed));
        let front = both.len() - signed.len();
        assert_eq!(front % 4, 0);
        let text = String::from_utf8_lossy(&both[..front]).into_owned();
        assert!(text.contains("verity=vendor 1 2 3\nverity=product 4 5 6\n"));
        // A value with a line break could add a setting of its own: left out.
        assert!(!text.contains("try=1"));
    }

    #[test]
    fn a_try_keeps_the_signed_archive_and_adds_its_settings() {
        let mut a = crate::cpio::Archive::new();
        a.dir("lumen");
        a.file("init", 0o755, b"x"); // an odd length before the trailer
        let signed = a.finish();
        let out = try_archive(&signed, 120);
        // The signed bytes are the end, untouched and on a 4-byte boundary; the settings are all that comes first.
        assert!(out.ends_with(&signed) && (out.len() - signed.len()).is_multiple_of(4));
        let first = &out[..out.len() - signed.len()];
        let entries = crate::cpio::entries(first).unwrap();
        let conf = entries.iter().find(|e| e.name == "lumen/install.conf").unwrap();
        assert_eq!(conf.data, b"# written by the installer for one start from memory\ntry=1\nlimit=120\n");
        // Cut short anywhere before the signed archive, there is no init to start.
        assert!(!entries.iter().any(|e| e.name == "init"));
    }

    #[test]
    fn both_generations_get_lumens_ramdisk() {
        let archive = b"Lumen's ramdisk".repeat(40);
        let old = old_image(b"kernel");
        let stock = Stock { image: &old, vendor_ramdisk: None, room: Some(1 << 20), skips_ramdisk: false };
        let built = image(&stock, &archive).unwrap();
        let back = BootImage::parse(&built.bytes).unwrap();
        assert_eq!((back.ramdisk.as_slice(), back.kernel.as_slice()), (archive.as_slice(), &b"kernel"[..]));
        assert_eq!(
            (back.dtb.as_slice(), built.packing, built.kernel),
            (&b"device tree"[..], Packing::Plain, Kernel::Kept)
        );

        let new = new_image();
        let stock = Stock { image: &new, vendor_ramdisk: None, room: Some(new.len()), skips_ramdisk: false };
        let built = image(&stock, &archive).unwrap();
        let back = gki::Boot::parse(&built.bytes).unwrap();
        assert_eq!((built.header_version, built.packing), (4, Packing::Lz4));
        let ramdisk = &built.bytes[back.ramdisk];
        assert_eq!(crate::lz4::unlegacy(ramdisk, 1 << 20).unwrap().0, archive);
    }

    #[test]
    fn an_image_too_large_for_its_partition_is_refused() {
        // Bytes that do not pack: the image cannot be made to fit.
        let mut x = 1u32;
        let archive: Vec<u8> = (0..6000)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                (x >> 24) as u8
            })
            .collect();
        for img in [old_image(b"kernel"), new_image()] {
            let stock = Stock { image: &img, vendor_ramdisk: None, room: Some(8192), skips_ramdisk: false };
            assert!(matches!(image(&stock, &archive), Err(Error::TooLarge { room: 8192, .. })), "{}", img.len());
            // Started from memory there is no partition to fit.
            assert!(image(&Stock { room: None, ..stock }, &archive).is_ok());
        }
    }

    #[test]
    fn the_skip_word_is_renamed_only_where_the_phone_says_so() {
        let kernel = b"....skip_initramfs....".to_vec();
        let old = old_image(&kernel);
        let stock = Stock { image: &old, vendor_ramdisk: None, room: None, skips_ramdisk: true };
        let built = image(&stock, b"archive").unwrap();
        assert_eq!(built.kernel, Kernel::Renamed { before: kernel.len(), after: kernel.len() });
        assert_ne!(BootImage::parse(&built.bytes).unwrap().kernel, kernel);
        let kept = image(&Stock { skips_ramdisk: false, ..stock }, b"archive").unwrap();
        assert_eq!(BootImage::parse(&kept.bytes).unwrap().kernel, kernel);
        let plain = old_image(b"a kernel without the word");
        assert_eq!(image(&Stock { image: &plain, ..stock }, b"archive").unwrap().kernel, Kernel::NoWord);
        // A gzip kernel cannot be changed yet: an error that says so, not a phone that starts the wrong system.
        let packed = old_image(&crate::gzip::store(&kernel));
        assert!(matches!(image(&Stock { image: &packed, ..stock }, b"archive"), Err(Error::Kernel(_))));
    }

    #[test]
    fn broken_stock_images_are_errors() {
        for img in [old_image(b"kernel"), new_image()] {
            for cut in (0..img.len()).step_by(97) {
                let stock = Stock { image: &img[..cut], vendor_ramdisk: None, room: None, skips_ramdisk: true };
                let _ = image(&stock, b"archive"); // must not panic
            }
            let mut wild = img.clone();
            for at in [8, 12, 16, 20, 24, 36, 40] {
                put(&mut wild, at, 0xffff_fff0);
                let stock = Stock { image: &wild, vendor_ramdisk: None, room: None, skips_ramdisk: true };
                let _ = image(&stock, b"archive");
            }
        }
        assert!(matches!(
            image(&Stock { image: b"", vendor_ramdisk: None, room: None, skips_ramdisk: false }, b""),
            Err(Error::Format(_))
        ));
        assert!(vendor_ramdisk(b"not a vendor_boot image").is_err());
    }
}
