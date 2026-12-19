//! The disk-encryption layer's self-tests (D52) and fscrypt's key and policy calls.
//!
//! What the self-tests check:
//! - The kernel's layer must really write standard AES-256-XTS ciphertext under Lumen's key, at the right place.
//!   A vendor kernel may route the layer to an engine of its own (MediaTek's dm-crypt does).
//! - The expected ciphertext comes from the kernel crypto API (`lsys::kcrypt`), not from our code (D16).
//!
//! Where the bytes come from:
//! - The fscrypt check reads the test file's inode and its first block straight from the disk.
//! - Those bytes are foreign: they come from a partition anyone with the chip can write. So the readers below take
//!   checked offsets only.

use std::fs::{self, File};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::Path;

use crate::userdata::{KEY, PAYLOAD_START, crypt_line};

const BLOCK: usize = 4096;
const O_DIRECT: i32 = if cfg!(target_arch = "aarch64") { 0o200000 } else { 0o40000 };
const FIFREEZE: u64 = 0xC004_5877;
const FITHAW: u64 = 0xC004_5878;
const FS_IOC_SET_ENCRYPTION_POLICY: u64 = 0x800C_6613;
const FS_IOC_GET_ENCRYPTION_POLICY: u64 = 0x400C_6615;
/// fscrypt v1 policy: version 0, contents AES-256-XTS (1), names AES-256-CTS (4), names padded to 32 bytes (3).
const POLICY_HEAD: [u8; 4] = [0, 1, 4, 3];

/// 4096-byte-aligned buffer for O_DIRECT, which reads around the page cache: what is on the disk.
fn read_direct(path: &str, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let f = File::options().read(true).custom_flags(O_DIRECT).open(path)?;
    let mut raw = vec![0u8; len + BLOCK];
    let at = raw.as_ptr().align_offset(BLOCK);
    let buf = raw.get_mut(at..at + len).ok_or_else(|| io::Error::other("alignment"))?;
    f.read_exact_at(buf, offset)?;
    Ok(buf.to_vec())
}

fn write_direct(path: &str, offset: u64, data: &[u8]) -> io::Result<()> {
    let f = File::options().write(true).custom_flags(O_DIRECT).open(path)?;
    let mut raw = vec![0u8; data.len() + BLOCK];
    let at = raw.as_ptr().align_offset(BLOCK);
    let buf = raw.get_mut(at..at + data.len()).ok_or_else(|| io::Error::other("alignment"))?;
    buf.copy_from_slice(data);
    f.write_all_at(buf, offset)?;
    f.sync_all()
}

fn random_block() -> io::Result<Vec<u8>> {
    let mut b = vec![0u8; BLOCK];
    lsys::random(&mut b)?;
    Ok(b)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// IEEE 1619-2007 XTS-AES-256 test vector 10: keys (key 1 then key 2), data unit number, ciphertext of the 512
/// bytes 00 01 .. ff 00 01 .. ff.
const KAT_KEY: &str = "27182818284590452353602874713526624977572470936999595749669676273141592653589793238462643383279502884197169399375105820974944592";
const KAT_UNIT: u64 = 0xff;
const KAT_CIPHER: [&str; 11] = [
    "1c3b3a102f770386e4836c99e370cf9bea00803f5e482357a4ae12d414a3e63b5d31e276f8fe4a8d66b317f9ac683f44",
    "680a86ac35adfc3345befecb4bb188fd5776926c49a3095eb108fd1098baec70aaa66999a72a82f27d848b21d4a741b0",
    "c5cd4d5fff9dac89aeba122961d03a757123e9870f8acf1000020887891429ca2a3e7a7d7df7b10355165c8b9a6d0a7d",
    "e8b062c4500dc4cd120c0f7418dae3d0b5781c34803fa75421c790dfe1de1834f280d7667b327f6c8cd7557e12ac3a0f",
    "93ec05c52e0493ef31a12d3d9260f79a289d6a379bc70c50841473d1a8cc81ec583e9645e07b8d9670655ba5bbcfecc6",
    "dc3966380ad8fecb17b6ba02469a020a84e18e8f84252070c13e9f1f289be54fbc481457778f616015e1327a02b140f1",
    "505eb309326d68378f8374595c849d84f4c333ec4423885143cb47bd71c5edae9be69a2ffeceb1bec9de244fbe15992b",
    "11b77c040f12bd8f6a975a44a0f90c29a9abc3d4d893927284c58754cce294529f8614dcd2aba991925fedc4ae74ffac",
    "6e333b93eb4aff0479da9a410e4450e0dd7ae4c6e2910900575da401fc07059f645e8b7e9bfdef33943054ff84011493",
    "c27b3429eaedb4ed5376441a77ed43851ad77f16f541dfd269d50d6a5f14fb0aab1cbb4c1550be97f7ab4066193c4caa",
    "773dad38014bd2092fa755c824bb5e54c4f36ffda9fcea70b9c6e693e148c151",
];

fn kat_cipher() -> Vec<u8> {
    let hex: String = KAT_CIPHER.concat();
    (0..hex.len()).step_by(2).filter_map(|i| hex.get(i..i + 2)).filter_map(|h| u8::from_str_radix(h, 16).ok()).collect()
}

/// A known-answer test of the kernel's dm-crypt, needing no cipher of ours: one block of the payload of `dev` is
/// mapped with the test vector's key and data unit number (dm-crypt's IV offset), the vector's plaintext written
/// through it, and the partition `part` must then hold the vector's ciphertext at the payload's start. An engine that
/// ignores the key it is given, writes elsewhere or writes plaintext fails. The test map is removed again. Called
/// before any header is written: a layer that writes elsewhere hits nothing of value.
pub fn dm_crypt_check(dev: &str, part: &str) -> Result<(), String> {
    let control = dm::Control::open().map_err(|e| format!("dm: {e}"))?;
    let name = "userdata-check";
    let params = crypt_line(KAT_KEY, KAT_UNIT, dev);
    let table = [dm::Target { sectors: (BLOCK / 512) as u64, kind: "crypt", params }];
    let (major, minor) =
        control.create(name, &table, false).map_err(|e| format!("the kernel refused the map ({e})"))?;
    let node = "/dev/block/mapper/userdata-check";
    let result = (|| {
        let _ = fs::remove_file(node);
        lsys::make_node(node, lsys::S_IFBLK, 0o600, major, minor).map_err(|e| e.to_string())?;
        let plain: Vec<u8> = (0..BLOCK).map(|i| i as u8).collect();
        write_direct(node, 0, &plain).map_err(|e| format!("write: {e}"))?;
        let on_disk = read_direct(part, PAYLOAD_START, BLOCK).map_err(|e| format!("read: {e}"))?;
        if on_disk.get(..512) == Some(&kat_cipher()[..]) {
            Ok(())
        } else if on_disk == plain {
            Err("it wrote the block unencrypted".to_string())
        } else {
            Err("it did not write the IEEE 1619 test vector's ciphertext at the payload's start".to_string())
        }
    })();
    let _ = fs::remove_file(node);
    let removed = control.remove(name).map_err(|e| format!("removing the test map: {e}"));
    result.and(removed)
}

/// fscrypt's name for a master key: the first 8 bytes of SHA-256(SHA-256(key)), never the key itself.
pub fn descriptor(key: &[u8; KEY]) -> [u8; 8] {
    let d = crypto::sha256(&crypto::sha256(key));
    let mut out = [0u8; 8];
    out.copy_from_slice(&d[..8]);
    out
}

/// Puts the master key into this process's session keyring, which every process init starts inherits.
pub fn add_key(key: &[u8; KEY]) -> io::Result<()> {
    // struct fscrypt_key { u32 mode; u8 raw[64]; u32 size; }
    let mut payload = [0u8; 72];
    payload[..4].copy_from_slice(&1u32.to_ne_bytes());
    payload[4..68].copy_from_slice(key);
    payload[68..].copy_from_slice(&(KEY as u32).to_ne_bytes());
    let desc = format!("fscrypt:{}", hex(&descriptor(key)));
    let r = lsys::kcrypt::add_key("logon", &desc, &payload, lsys::kcrypt::KEY_SPEC_SESSION_KEYRING);
    lsys::wipe(&mut payload);
    r.map(|_| ())
}

fn policy_of(desc: &[u8; 8]) -> [u8; 12] {
    let mut p = [0u8; 12];
    p[..4].copy_from_slice(&POLICY_HEAD);
    p[4..].copy_from_slice(desc);
    p
}

/// Sets the policy on an empty directory: everything created below it is encrypted under the key.
pub fn set_policy(dir: &Path, desc: &[u8; 8]) -> io::Result<()> {
    let f = File::open(dir)?;
    let mut p = policy_of(desc);
    // SAFETY: the ioctl reads a 12-byte struct fscrypt_policy.
    unsafe { lsys::ioctl_ptr(f.as_raw_fd(), FS_IOC_SET_ENCRYPTION_POLICY, p.as_mut_ptr()) }.map(|_| ())
}

/// True when `dir` carries exactly Lumen's policy for `desc`.
pub fn has_policy(dir: &Path, desc: &[u8; 8]) -> io::Result<bool> {
    let f = File::open(dir)?;
    let mut p = [0u8; 12];
    // SAFETY: the ioctl writes a 12-byte struct fscrypt_policy.
    unsafe { lsys::ioctl_ptr(f.as_raw_fd(), FS_IOC_GET_ENCRYPTION_POLICY, p.as_mut_ptr()) }?;
    Ok(p == policy_of(desc))
}

/// The geometry needed to find an inode, from block 0 of an ext4 filesystem.
#[derive(Debug, PartialEq)]
pub struct Geometry {
    pub block: u64,
    pub inodes_per_group: u32,
    pub inode_size: usize,
    pub desc_size: usize,
    pub gdt: u64,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

pub fn geometry(block0: &[u8]) -> Option<Geometry> {
    let sb = block0.get(1024..2048)?;
    if u16_at(sb, 56)? != 0xEF53 {
        return None;
    }
    let log = u32_at(sb, 24)?;
    if log > 6 {
        return None;
    }
    let block = 1024u64 << log;
    let ipg = u32_at(sb, 40)?;
    let inode_size = usize::from(u16_at(sb, 88)?);
    let desc_size = if u32_at(sb, 96)? & 0x80 != 0 { usize::from(u16_at(sb, 254)?) } else { 32 };
    if ipg == 0 || !(128..=4096).contains(&inode_size) || !(32..=1024).contains(&desc_size) {
        return None;
    }
    let gdt = u64::from(u32_at(sb, 20)?).checked_add(1)?.checked_mul(block)?;
    Some(Geometry { block, inodes_per_group: ipg, inode_size, desc_size, gdt })
}

/// Where inode `ino` starts, given its group's descriptor.
pub fn inode_offset(g: &Geometry, desc: &[u8], ino: u32) -> Option<u64> {
    let idx = ino.checked_sub(1)? % g.inodes_per_group;
    let lo = u64::from(u32_at(desc, 8)?);
    let hi = if g.desc_size >= 64 { u64::from(u32_at(desc, 0x28)?) } else { 0 };
    let table = (hi << 32) | lo;
    table.checked_mul(g.block)?.checked_add(u64::from(idx).checked_mul(g.inode_size as u64)?)
}

/// The fscrypt context (28 bytes for v1, index 9, name "c") among the xattr entries starting at `entries` in
/// `buf`, values at `values` plus their offset.
fn find_context(buf: &[u8], entries: usize, values: usize) -> Option<[u8; 28]> {
    let mut at = entries;
    loop {
        if u32_at(buf, at)? == 0 {
            return None;
        }
        let name_len = usize::from(*buf.get(at)?);
        let index = *buf.get(at.checked_add(1)?)?;
        let value_offs = usize::from(u16_at(buf, at.checked_add(2)?)?);
        let value_inum = u32_at(buf, at.checked_add(4)?)?;
        let value_size = u32_at(buf, at.checked_add(8)?)?;
        let name_at = at.checked_add(16)?;
        let name = buf.get(name_at..name_at.checked_add(name_len)?)?;
        if index == 9 && name == b"c" && value_inum == 0 && value_size == 28 {
            let v = values.checked_add(value_offs)?;
            return buf.get(v..v.checked_add(28)?)?.try_into().ok();
        }
        at = at.checked_add((16 + name_len).next_multiple_of(4))?;
    }
}

/// The context from the inode's in-inode extended attributes.
pub fn context(inode: &[u8]) -> Option<[u8; 28]> {
    let start = 128usize.checked_add(usize::from(u16_at(inode, 128)?))?;
    if u32_at(inode, start)? != 0xEA02_0000 {
        return None;
    }
    let base = start.checked_add(4)?;
    find_context(inode, base, base)
}

/// The xattr block an inode points at (i_file_acl), 0 for none.
pub fn xattr_block(inode: &[u8]) -> Option<u64> {
    Some((u64::from(u16_at(inode, 0x76)?) << 32) | u64::from(u32_at(inode, 0x68)?))
}

/// The context from an external xattr block: header of 32 bytes, value offsets from the block's start.
pub fn block_context(block: &[u8]) -> Option<[u8; 28]> {
    if u32_at(block, 0)? != 0xEA02_0000 {
        return None;
    }
    find_context(block, 32, 0)
}

/// The first extent of an inode with a depth-0 extent tree: (logical block, physical block, length).
pub fn first_extent(inode: &[u8]) -> Option<(u32, u64, u16)> {
    let tree = inode.get(0x28..0x28 + 60)?;
    if u16_at(tree, 0)? != 0xF30A || u16_at(tree, 2)? == 0 || u16_at(tree, 6)? != 0 {
        return None;
    }
    let len = u16_at(tree, 16)?;
    let phys = (u64::from(u16_at(tree, 18)?) << 32) | u64::from(u32_at(tree, 20)?);
    Some((u32_at(tree, 12)?, phys, len))
}

/// The ciphertext fscrypt v1 must write for block 0 of a file with `nonce`: the per-file key is the master key
/// encrypted with AES-128-ECB under the nonce (fs/crypto/keysetup_v1.c), contents are AES-256-XTS with the logical block number as tweak.
pub fn fscrypt_expected(key: &[u8; KEY], nonce: &[u8], plain: &[u8]) -> io::Result<Vec<u8>> {
    // `ecb(aes)` is what fscrypt v1 itself allocates for this, so a kernel with fscrypt v1 has it.
    let mut file_key = lsys::kcrypt::encrypt("ecb(aes)", nonce, &[], key)?;
    let c = lsys::kcrypt::encrypt("xts(aes)", &file_key, &[0u8; 16], plain);
    lsys::wipe(&mut file_key);
    c
}

/// Writes a random block to a file in `dir` (under the policy for `key`), makes ext4 write everything in place
/// (freeze, thaw) and checks the disk below `mount` (the block device `dev`) holds the standard ciphertext.
pub fn fscrypt_check(dir: &Path, mount: &str, dev: &str, key: &[u8; KEY]) -> Result<(), String> {
    let path = dir.join(".lumen-check");
    let result = (|| {
        let plain = random_block().map_err(|e| e.to_string())?;
        fs::write(&path, &plain).map_err(|e| format!("write: {e}"))?;
        File::open(&path).and_then(|f| f.sync_all()).map_err(|e| format!("sync: {e}"))?;
        let ino = u32::try_from(fs::metadata(&path).map_err(|e| e.to_string())?.ino()).map_err(|_| "inode number")?;
        let m = File::open(mount).map_err(|e| e.to_string())?;
        // SAFETY: FIFREEZE/FITHAW take no argument; the thaw always follows the freeze.
        unsafe {
            if lsys::ioctl(m.as_raw_fd(), FIFREEZE, 0) < 0 {
                return Err(format!("freeze: {}", io::Error::last_os_error()));
            }
            lsys::ioctl(m.as_raw_fd(), FITHAW, 0);
        }
        let read = |at: u64, n: usize| read_direct(dev, at, n).map_err(|e| format!("read: {e}"));
        let g = geometry(&read(0, BLOCK)?).ok_or("no ext4 superblock")?;
        let group = u64::from((ino - 1) / g.inodes_per_group);
        let desc_at = g.gdt + group * g.desc_size as u64;
        let desc_block = desc_at / g.block * g.block;
        let descs = read(desc_block, g.block as usize)?;
        let desc = descs.get((desc_at - desc_block) as usize..).ok_or("descriptor")?;
        let inode_at = inode_offset(&g, desc, ino).ok_or("inode offset")?;
        let inode_block = inode_at / g.block * g.block;
        let inodes = read(inode_block, g.block as usize)?;
        let inode = inodes.get((inode_at - inode_block) as usize..).ok_or("inode")?;
        let ctx = match context(inode) {
            Some(c) => Some(c),
            None => match xattr_block(inode).ok_or("inode")? {
                0 => None,
                b => block_context(&read(b.checked_mul(g.block).ok_or("block")?, g.block as usize)?),
            },
        };
        let ctx = ctx.ok_or("the test file has no fscrypt context on disk")?;
        if ctx[..4] != [1, 1, 4, 3] || ctx[4..12] != descriptor(key) {
            return Err(format!("context {} is not Lumen's policy", hex(&ctx[..12])));
        }
        let (logical, phys, _) = first_extent(inode).ok_or("no extent")?;
        if logical != 0 {
            return Err("extent".into());
        }
        let on_disk = read(phys.checked_mul(g.block).ok_or("block")?, BLOCK)?;
        let want = fscrypt_expected(key, &ctx[12..28], &plain).map_err(|e| format!("kernel crypto API: {e}"))?;
        if on_disk == want {
            Ok(())
        } else if on_disk == plain {
            Err("the file's block is on the disk unencrypted".to_string())
        } else {
            Err("the file's block is not AES-256-XTS under Lumen's key".to_string())
        }
    })();
    let _ = fs::remove_file(&path);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Mem(Vec<u8>);
    impl ext4fmt::Disk for Mem {
        fn write_at(&mut self, at: u64, d: &[u8]) -> io::Result<()> {
            let at = at as usize;
            self.0[at..at + d.len()].copy_from_slice(d);
            Ok(())
        }
    }

    fn image() -> Vec<u8> {
        let bytes = 16 << 20;
        let mut m = Mem(vec![0; bytes]);
        let p = ext4fmt::Params {
            bytes: bytes as u64,
            uuid: [1; 16],
            hash_seed: [2; 16],
            time: 0,
            label: "",
            reserved_gid: 0,
            zero_inode_tables: false,
        };
        ext4fmt::format(&mut m, &p).unwrap();
        m.0
    }

    #[test]
    fn the_root_inode_is_found_on_a_formatted_image() {
        let img = image();
        let g = geometry(&img[..BLOCK]).unwrap();
        assert_eq!((g.block, g.inode_size, g.desc_size, g.gdt), (4096, 256, 32, 4096));
        let at = inode_offset(&g, &img[g.gdt as usize..], 2).unwrap() as usize;
        let (logical, phys, len) = first_extent(&img[at..at + 256]).unwrap();
        assert_eq!((logical, len), (0, 1));
        // The root directory block starts with "." pointing at inode 2.
        assert_eq!(&img[phys as usize * 4096..][..4], &2u32.to_le_bytes());
        assert_eq!(context(&img[at..at + 256]), None);
    }

    fn inode_with_context() -> Vec<u8> {
        let mut i = vec![0u8; 256];
        i[128..130].copy_from_slice(&32u16.to_le_bytes());
        i[160..164].copy_from_slice(&0xEA02_0000u32.to_le_bytes());
        let e = 164; // entry: name_len 1, index 9, value at 64 from the first entry, size 28, name "c"
        i[e] = 1;
        i[e + 1] = 9;
        i[e + 2..e + 4].copy_from_slice(&64u16.to_le_bytes());
        i[e + 8..e + 12].copy_from_slice(&28u32.to_le_bytes());
        i[e + 16] = b'c';
        for (n, b) in i[164 + 64..164 + 92].iter_mut().enumerate() {
            *b = n as u8;
        }
        i
    }

    #[test]
    fn contexts_are_read_and_broken_inodes_return_none() {
        let i = inode_with_context();
        let c = context(&i).unwrap();
        assert_eq!(c[0], 0);
        assert_eq!(c[27], 27);
        for n in 0..i.len() {
            let _ = context(&i[..n]);
            let _ = first_extent(&i[..n]);
        }
        broken::Rng(0x6374_7874).run(&i, 20_000, |b| {
            let _ = context(b);
            let _ = first_extent(b);
            let _ = xattr_block(b);
        });
        // The same entry in an external block.
        let mut blk = vec![0u8; 4096];
        blk[..4].copy_from_slice(&0xEA02_0000u32.to_le_bytes());
        blk[32..32 + 20].copy_from_slice(&i[164..184]);
        blk[32 + 2..32 + 4].copy_from_slice(&4000u16.to_le_bytes());
        blk[4000..4028].copy_from_slice(&c);
        assert_eq!(block_context(&blk), Some(c));
        broken::Rng(0x786174).run(&blk[..256], 5_000, |b| {
            let _ = block_context(b);
        });
        let img = image();
        broken::Rng(0x6765_6f6d).run(&img[..BLOCK], 5_000, |b| {
            if let Some(g) = geometry(b) {
                let _ = inode_offset(&g, &img[4096..8192], u32::MAX);
            }
        });
        assert_eq!(geometry(&[0u8; 100]), None);
    }

    #[test]
    fn expected_ciphertexts_follow_the_kernel_formats() {
        let key = [3u8; KEY];
        // The test vector as written down: published first and last 16 bytes, and the kernel's own result.
        let c = kat_cipher();
        assert_eq!(c.len(), 512);
        assert_eq!(hex(&c[..16]), "1c3b3a102f770386e4836c99e370cf9b");
        assert_eq!(hex(&c[496..]), "c4f36ffda9fcea70b9c6e693e148c151");
        let plain: Vec<u8> = (0..512).map(|i| i as u8).collect();
        let k: Vec<u8> = (0..128).step_by(2).map(|i| u8::from_str_radix(&KAT_KEY[i..i + 2], 16).unwrap()).collect();
        let mut iv = [0u8; 16];
        iv[0] = KAT_UNIT as u8;
        match lsys::kcrypt::encrypt("xts(aes)", &k, &iv, &plain) {
            Ok(kernel) => assert_eq!(kernel, c),
            Err(e) => eprintln!("no AF_ALG on this host ({e}): skipped"),
        }
        match fscrypt_expected(&key, &[9u8; 16], &[0u8; BLOCK]) {
            Ok(f) => assert_ne!(f[..512], c[..]),
            Err(e) => eprintln!("no ecb(aes) for AF_ALG on this host ({e}): skipped"),
        }
        assert_eq!(descriptor(&key), descriptor(&[3u8; KEY]));
        assert_ne!(descriptor(&key), descriptor(&[4u8; KEY]));
    }
}
