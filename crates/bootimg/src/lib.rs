//! Android boot images, cpio "newc" archives and gzip, written from the specifications (D14).
//!
//! The universal way onto a phone's boot chain: start from the phone's own boot/recovery image, keep its kernel,
//! DTB, DTBO and every header value (addresses, page size, OS version, command line), and swap only the ramdisk.
//! Header versions 0-2 (Android 9-11 launch devices) here; 3/4, `init_boot` and `vendor_boot` (GKI) are in [`gki`]; [`lz4`] is their ramdisks' packing.

pub mod cpio;
pub mod gki;
pub mod gzip;
pub mod kernel;
mod lz;
pub mod lz4;
pub mod phone;

const MAGIC: &[u8; 8] = b"ANDROID!";

#[derive(Debug, Clone)]
pub struct BootImage {
    pub header_version: u32,
    pub page_size: u32,
    /// The raw header page(s), patched on write.
    header: Vec<u8>,
    pub kernel: Vec<u8>,
    pub ramdisk: Vec<u8>,
    pub second: Vec<u8>,
    pub recovery_dtbo: Vec<u8>,
    pub dtb: Vec<u8>,
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

fn pages(len: usize, page: usize) -> usize {
    len.div_ceil(page)
}

impl BootImage {
    pub fn parse(img: &[u8]) -> Result<Self, String> {
        if img.len() < 1660 || &img[..8] != MAGIC {
            return Err("not an Android boot image (no ANDROID! magic)".into());
        }
        let (ks, rs, ss) = (u32_at(img, 8) as usize, u32_at(img, 16) as usize, u32_at(img, 24) as usize);
        let page = u32_at(img, 36) as usize;
        let ver = u32_at(img, 40);
        if ver > 2 {
            return Err(format!("boot image header v{ver} not supported yet (v0-v2)"));
        }
        if !page.is_power_of_two() || page < 2048 {
            return Err(format!("odd page size {page}"));
        }
        let take = |off: usize, len: usize| -> Result<Vec<u8>, String> {
            off.checked_add(len)
                .and_then(|end| img.get(off..end))
                .map(<[u8]>::to_vec)
                .ok_or_else(|| "image truncated".to_string())
        };
        let mut off = page;
        let kernel = take(off, ks)?;
        off += pages(ks, page) * page;
        let ramdisk = take(off, rs)?;
        off += pages(rs, page) * page;
        let second = take(off, ss)?;
        off += pages(ss, page) * page;
        let mut recovery_dtbo = Vec::new();
        let mut dtb = Vec::new();
        if ver >= 1 {
            let n = u32_at(img, 1632) as usize;
            recovery_dtbo = take(off, n)?;
            off += pages(n, page) * page;
        }
        if ver >= 2 {
            let n = u32_at(img, 1648) as usize;
            dtb = take(off, n)?;
        }
        Ok(Self {
            header_version: ver,
            page_size: page as u32,
            header: img[..page].to_vec(),
            kernel,
            ramdisk,
            second,
            recovery_dtbo,
            dtb,
        })
    }

    /// The image with `archive` (a plain "newc" archive) as its ramdisk, to go into `room` bytes: plain when that
    /// fits (every kernel unpacks it, and nothing has to be unpacked at boot), else packed the way the phone's own
    /// ramdisk was (so its kernel reads that packing). Returns the image and the packing used; the image may still
    /// be larger than `room`: the caller checks.
    pub fn with_ramdisk(&self, archive: &[u8], room: usize) -> (Vec<u8>, gki::Packing) {
        let mut new = self.clone();
        new.ramdisk = archive.to_vec();
        let plain = new.write();
        let packing = gki::Packing::for_phone(&self.ramdisk, None);
        if plain.len() <= room || packing == gki::Packing::Plain {
            return (plain, gki::Packing::Plain);
        }
        new.ramdisk = packing.pack(archive);
        (new.write(), packing)
    }

    /// Serializes with the sizes, offsets and the SHA-1 id field recomputed; every other header field is kept.
    pub fn write(&self) -> Vec<u8> {
        let page = self.page_size as usize;
        let mut h = self.header.clone();
        let put = |h: &mut Vec<u8>, o: usize, v: u32| h[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut h, 8, self.kernel.len() as u32);
        put(&mut h, 16, self.ramdisk.len() as u32);
        put(&mut h, 24, self.second.len() as u32);
        let mut out = vec![0u8; page];
        let push = |out: &mut Vec<u8>, part: &[u8]| {
            out.extend_from_slice(part);
            out.resize(pages(out.len(), page) * page, 0);
        };
        push(&mut out, &self.kernel);
        push(&mut out, &self.ramdisk);
        push(&mut out, &self.second);
        if self.header_version >= 1 {
            put(&mut h, 1632, self.recovery_dtbo.len() as u32);
            let dtbo_off = if self.recovery_dtbo.is_empty() { 0 } else { out.len() as u64 };
            h[1636..1644].copy_from_slice(&dtbo_off.to_le_bytes());
            push(&mut out, &self.recovery_dtbo);
        }
        if self.header_version >= 2 {
            put(&mut h, 1648, self.dtb.len() as u32);
            push(&mut out, &self.dtb);
        }
        // id = SHA-1 over each part followed by its size (mkbootimg's definition). Not a security feature:
        // bootloaders that check it only compare it.
        let mut s = sha1::Sha1::new();
        let mut part = |d: &[u8]| {
            s.update(d);
            s.update(&(d.len() as u32).to_le_bytes());
        };
        part(&self.kernel);
        part(&self.ramdisk);
        part(&self.second);
        if self.header_version >= 1 {
            part(&self.recovery_dtbo);
        }
        if self.header_version >= 2 {
            part(&self.dtb);
        }
        let id = s.finish();
        h[576..608].fill(0);
        h[576..596].copy_from_slice(&id);
        out[..page].copy_from_slice(&h[..page]);
        out
    }
}

/// SHA-1 for the boot image id field only (an identifier, not a signature: D16's crypto is for security).
mod sha1 {
    pub struct Sha1 {
        h: [u32; 5],
        buf: Vec<u8>,
        len: u64,
    }
    impl Sha1 {
        pub fn new() -> Self {
            Self { h: [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0], buf: Vec::new(), len: 0 }
        }
        pub fn update(&mut self, d: &[u8]) {
            self.len += d.len() as u64;
            self.buf.extend_from_slice(d);
            let full = self.buf.len() / 64 * 64;
            let blocks: Vec<u8> = self.buf.drain(..full).collect();
            for b in blocks.as_chunks::<64>().0 {
                self.block(b);
            }
        }
        fn block(&mut self, b: &[u8]) {
            let mut w = [0u32; 80];
            for i in 0..16 {
                w[i] = u32::from_be_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
            }
            for i in 16..80 {
                w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
            }
            let [mut a, mut bb, mut c, mut d, mut e] = self.h;
            for (i, wi) in w.iter().enumerate() {
                let (f, k) = match i {
                    0..=19 => ((bb & c) | (!bb & d), 0x5A827999),
                    20..=39 => (bb ^ c ^ d, 0x6ED9EBA1),
                    40..=59 => ((bb & c) | (bb & d) | (c & d), 0x8F1BBCDC),
                    _ => (bb ^ c ^ d, 0xCA62C1D6),
                };
                let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(*wi);
                (e, d, c, bb, a) = (d, c, bb.rotate_left(30), a, t);
            }
            for (h, v) in self.h.iter_mut().zip([a, bb, c, d, e]) {
                *h = h.wrapping_add(v);
            }
        }
        pub fn finish(mut self) -> [u8; 20] {
            let bits = self.len * 8;
            let mut pad = vec![0x80u8];
            pad.resize((55usize.wrapping_sub(self.buf.len())) % 64 + 1, 0);
            pad.extend_from_slice(&bits.to_be_bytes());
            let len = self.len;
            self.update(&pad);
            self.len = len;
            let mut out = [0u8; 20];
            for (i, h) in self.h.iter().enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&h.to_be_bytes());
            }
            out
        }
    }

    #[cfg(test)]
    #[test]
    fn known_vectors() {
        let hex = |d: [u8; 20]| d.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mut s = Sha1::new();
        s.update(b"abc");
        assert_eq!(hex(s.finish()), "a9993e364706816aba3e25717850c26c9cd0d89d");
        let mut s = Sha1::new();
        s.update(&[b'a'; 1000]);
        assert_eq!(hex(s.finish()), "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let page = 2048;
        let mut h = vec![0u8; page];
        h[..8].copy_from_slice(MAGIC);
        let put = |h: &mut Vec<u8>, o: usize, v: u32| h[o..o + 4].copy_from_slice(&v.to_le_bytes());
        put(&mut h, 8, 3000); // kernel
        put(&mut h, 12, 0x4008_0000);
        put(&mut h, 16, 100); // ramdisk
        put(&mut h, 36, page as u32);
        put(&mut h, 40, 2);
        h[64..72].copy_from_slice(b"bootopt=");
        put(&mut h, 1632, 10); // recovery dtbo
        put(&mut h, 1648, 20); // dtb
        let mut img = h;
        for (len, fill) in [(3000, 1u8), (100, 2), (10, 3), (20, 4)] {
            img.extend(std::iter::repeat_n(fill, len));
            img.resize(img.len().div_ceil(page) * page, 0);
        }
        img
    }

    #[test]
    fn roundtrip_keeps_everything_but_the_swapped_part() {
        let img = BootImage::parse(&sample()).unwrap();
        assert_eq!((img.kernel.len(), img.ramdisk.len(), img.recovery_dtbo.len(), img.dtb.len()), (3000, 100, 10, 20));
        assert!(img.dtb.iter().all(|&b| b == 4));
        let mut new = img.clone();
        new.ramdisk = vec![9; 5000];
        let back = BootImage::parse(&new.write()).unwrap();
        assert_eq!(back.ramdisk, vec![9; 5000]);
        assert_eq!(back.kernel, img.kernel);
        assert_eq!(back.dtb, img.dtb);
        assert_eq!(back.recovery_dtbo, img.recovery_dtbo);
        assert_eq!(&back.header[64..72], b"bootopt=");
        assert_eq!(u32_at(&back.header, 12), 0x4008_0000);
    }

    #[test]
    fn lumens_ramdisk_is_plain_when_it_fits_else_packed_as_the_phones_own() {
        let mut img = BootImage::parse(&sample()).unwrap();
        let archive = vec![b'0'; 300_000];
        let (out, packing) = img.with_ramdisk(&archive, 1 << 20);
        assert_eq!(packing, gki::Packing::Plain);
        assert_eq!(BootImage::parse(&out).unwrap().ramdisk, archive);
        // No room, and the phone's own ramdisk is gzip (corpus: Samsung A21s): packed, and it fits.
        img.ramdisk = gzip::store(b"0707");
        let (out, packing) = img.with_ramdisk(&archive, 100_000);
        assert_eq!(packing, gki::Packing::Gzip);
        assert!(out.len() <= 100_000);
        assert_eq!(gki::Packing::of(&BootImage::parse(&out).unwrap().ramdisk), Some(gki::Packing::Gzip));
        // A phone whose own ramdisk is plain gets a plain one, whatever the room: the caller sees it does not fit.
        img.ramdisk = b"0707".to_vec();
        assert_eq!(img.with_ramdisk(&archive, 100_000).1, gki::Packing::Plain);
    }
}
