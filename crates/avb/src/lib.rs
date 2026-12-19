//! Android verified-boot metadata, as far as Lumen needs it (D41, D47): the dm-verity parameters a vbmeta image
//! carries for each partition (hashtree descriptors) and the partitions it chains to. Signatures are not checked:
//! `xtask install` reads these values once from the phone and pins them in Lumen's ramdisk (D47 (1)).
//!
//! Layout (AOSP `libavb/avb_vbmeta_image.h`, `avb_hashtree_descriptor.h`, `avb_chain_partition_descriptor.h`), all
//! numbers big-endian: a 256-byte header ("AVB0", sizes of the authentication and auxiliary blocks, algorithm,
//! offsets of the descriptors inside the auxiliary block, flags), then the authentication block, then the
//! auxiliary block. A descriptor is tag u64, length u64 (of what follows), then its body.
//!
//! Every byte read here is foreign (another partition, or a pin file): no indexing, checked sums, sizes checked
//! against the input before use.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::fmt::Write as _;

const MAGIC: &[u8; 4] = b"AVB0";
const HEADER: usize = 256;
const TAG_HASHTREE: u64 = 1;
const TAG_CHAIN: u64 = 4;
/// Name, salt and digest follow the fixed part of a hashtree descriptor body.
const HASHTREE_FIXED: usize = 164;
/// Name follows the fixed part of a chain descriptor body.
const CHAIN_FIXED: usize = 76;
/// vbmeta flags: hashtree checks off / verification off (what an unlock tool sets).
pub const FLAG_HASHTREE_DISABLED: u32 = 1;
pub const FLAG_VERIFICATION_DISABLED: u32 = 2;

/// dm-verity parameters of one partition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hashtree {
    pub partition: String,
    pub version: u32,
    pub image_size: u64,
    pub tree_offset: u64,
    pub data_block: u32,
    pub hash_block: u32,
    pub fec_roots: u32,
    pub fec_offset: u64,
    pub algorithm: String,
    pub salt: Vec<u8>,
    pub root: Vec<u8>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Vbmeta {
    pub algorithm: u32,
    pub flags: u32,
    pub hashtrees: Vec<Hashtree>,
    /// Partitions whose own vbmeta this one chains to.
    pub chains: Vec<String>,
}

struct At<'a>(&'a [u8]);

impl At<'_> {
    fn bytes(&self, at: usize, n: usize) -> Result<&[u8], String> {
        at.checked_add(n).and_then(|end| self.0.get(at..end)).ok_or_else(|| format!("{n} bytes at {at}: past the end"))
    }
    fn u32(&self, at: usize) -> Result<u32, String> {
        let b = self.bytes(at, 4)?;
        Ok(u32::from_be_bytes(b.first_chunk::<4>().copied().unwrap_or_default()))
    }
    fn u64(&self, at: usize) -> Result<u64, String> {
        let b = self.bytes(at, 8)?;
        Ok(u64::from_be_bytes(b.first_chunk::<8>().copied().unwrap_or_default()))
    }
    fn size(&self, at: usize) -> Result<usize, String> {
        usize::try_from(self.u64(at)?).map_err(|_| format!("size at {at} too large"))
    }
    fn text(&self, at: usize, n: usize) -> Result<String, String> {
        let b = self.bytes(at, n)?;
        let s = std::str::from_utf8(b).map_err(|_| format!("text at {at} is not UTF-8"))?;
        Ok(s.trim_end_matches('\0').to_string())
    }
}

fn len32(at: &At, off: usize) -> Result<usize, String> {
    usize::try_from(at.u32(off)?).map_err(|_| "length too large".to_string())
}

/// Reads a vbmeta image (the start of a `vbmeta*` partition).
pub fn parse(image: &[u8]) -> Result<Vbmeta, String> {
    let h = At(image);
    if h.bytes(0, 4)? != MAGIC {
        return Err("no AVB0 magic".into());
    }
    let auth = h.size(12)?;
    let aux = h.size(20)?;
    let aux_start = HEADER.checked_add(auth).ok_or("authentication block size overflows")?;
    let aux_block = At(h.bytes(aux_start, aux)?);
    let (off, size) = (h.size(96)?, h.size(104)?);
    let descriptors = aux_block.bytes(off, size).map_err(|e| format!("descriptors: {e}"))?;
    let mut out = Vbmeta { algorithm: h.u32(28)?, flags: h.u32(120)?, ..Vbmeta::default() };
    let d = At(descriptors);
    let mut pos = 0usize;
    while pos < descriptors.len() {
        let tag = d.u64(pos)?;
        let n = d.size(pos.checked_add(8).ok_or("overflow")?)?;
        let body_at = pos.checked_add(16).ok_or("overflow")?;
        let body = At(d.bytes(body_at, n).map_err(|e| format!("descriptor at {pos}: {e}"))?);
        match tag {
            TAG_HASHTREE => out.hashtrees.push(hashtree(&body)?),
            TAG_CHAIN => {
                let name_len = len32(&body, 4)?;
                out.chains.push(body.text(CHAIN_FIXED, name_len)?);
            }
            _ => {}
        }
        pos = body_at.checked_add(n).ok_or("overflow")?;
    }
    Ok(out)
}

fn hashtree(b: &At) -> Result<Hashtree, String> {
    let (name_len, salt_len, root_len) = (len32(b, 88)?, len32(b, 92)?, len32(b, 96)?);
    let salt_at = HASHTREE_FIXED.checked_add(name_len).ok_or("overflow")?;
    let root_at = salt_at.checked_add(salt_len).ok_or("overflow")?;
    let t = Hashtree {
        partition: b.text(HASHTREE_FIXED, name_len)?,
        version: b.u32(0)?,
        image_size: b.u64(4)?,
        tree_offset: b.u64(12)?,
        data_block: b.u32(28)?,
        hash_block: b.u32(32)?,
        fec_roots: b.u32(36)?,
        fec_offset: b.u64(40)?,
        algorithm: b.text(56, 32)?,
        salt: b.bytes(salt_at, salt_len)?.to_vec(),
        root: b.bytes(root_at, root_len)?.to_vec(),
    };
    t.check()?;
    Ok(t)
}

fn hex(b: &[u8]) -> String {
    b.iter().fold(String::new(), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s == "-" {
        return Some(Vec::new());
    }
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.as_bytes().chunks(2).map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok()).collect()
}

impl Hashtree {
    /// What dm-verity needs to hold: a plain name, power-of-two blocks the kernel takes, sizes in whole blocks.
    fn check(&self) -> Result<(), String> {
        let ok_block = |b: u32| b.is_power_of_two() && (512..=65536).contains(&b);
        if self.partition.is_empty() || !self.partition.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err(format!("partition name {:?}", self.partition));
        }
        if !ok_block(self.data_block) || !ok_block(self.hash_block) {
            return Err(format!("{}: block sizes {} / {}", self.partition, self.data_block, self.hash_block));
        }
        if !self.image_size.is_multiple_of(u64::from(self.data_block))
            || !self.tree_offset.is_multiple_of(u64::from(self.hash_block))
            || !self.fec_offset.is_multiple_of(u64::from(self.data_block))
        {
            return Err(format!("{}: sizes not in whole blocks", self.partition));
        }
        if !matches!(self.algorithm.as_str(), "sha1" | "sha256" | "sha512") || self.root.is_empty() {
            return Err(format!("{}: algorithm {:?}, root {} bytes", self.partition, self.algorithm, self.root.len()));
        }
        Ok(())
    }

    /// One line of Lumen's pin file (`/lumen/verity`, D47): every value dm-verity needs, as text.
    pub fn pin_line(&self) -> String {
        format!(
            "{} {} {} {} {} {} {} {} {} {} {}",
            self.partition,
            self.version,
            self.image_size,
            self.tree_offset,
            self.data_block,
            self.hash_block,
            self.fec_roots,
            self.fec_offset,
            self.algorithm,
            if self.salt.is_empty() { "-".into() } else { hex(&self.salt) },
            hex(&self.root)
        )
    }

    /// Reads a line [`Hashtree::pin_line`] wrote.
    pub fn from_pin_line(line: &str) -> Result<Hashtree, String> {
        let w: Vec<&str> = line.split_whitespace().collect();
        let [
            partition,
            version,
            image_size,
            tree_offset,
            data_block,
            hash_block,
            fec_roots,
            fec_offset,
            alg,
            salt,
            root,
        ] = w.as_slice()
        else {
            return Err(format!("pin line with {} words", w.len()));
        };
        let num = |s: &str| s.parse::<u64>().map_err(|_| format!("{partition}: number {s:?}"));
        let n32 = |s: &str| s.parse::<u32>().map_err(|_| format!("{partition}: number {s:?}"));
        let t = Hashtree {
            partition: partition.to_string(),
            version: n32(version)?,
            image_size: num(image_size)?,
            tree_offset: num(tree_offset)?,
            data_block: n32(data_block)?,
            hash_block: n32(hash_block)?,
            fec_roots: n32(fec_roots)?,
            fec_offset: num(fec_offset)?,
            algorithm: alg.to_string(),
            salt: unhex(salt).ok_or_else(|| format!("{partition}: salt"))?,
            root: unhex(root).ok_or_else(|| format!("{partition}: root digest"))?,
        };
        t.check()?;
        Ok(t)
    }

    /// The dm-verity table parameters (kernel `Documentation/device-mapper/verity.txt`) for this partition on
    /// `dev` (`major:minor`, data and hash tree on the same device, as AVB lays them out). No corruption mode
    /// argument: a block that fails its hash reads as an I/O error (D47 (2)). FEC, when the vendor ships it,
    /// corrects small damage first.
    pub fn table_params(&self, dev: &str) -> String {
        // Block sizes are powers of two from 4096 up ([`Verity::check`], which every reader of a descriptor
        // runs); a zero here still must not end init, so the divisions are checked.
        let data_blocks = self.image_size.checked_div(u64::from(self.data_block)).unwrap_or(0);
        let hash_start = self.tree_offset.checked_div(u64::from(self.hash_block)).unwrap_or(0);
        let salt = if self.salt.is_empty() { "-".into() } else { hex(&self.salt) };
        let mut p = format!(
            "{} {dev} {dev} {} {} {data_blocks} {hash_start} {} {} {salt}",
            self.version,
            self.data_block,
            self.hash_block,
            self.algorithm,
            hex(&self.root)
        );
        if self.fec_roots != 0 && self.fec_offset != 0 {
            let fec_blocks = self.fec_offset.checked_div(u64::from(self.data_block)).unwrap_or(0);
            p += &format!(
                " 8 use_fec_from_device {dev} fec_roots {} fec_blocks {fec_blocks} fec_start {fec_blocks}",
                self.fec_roots
            );
        }
        p
    }

    /// Whether `top`, the hash block at `tree_offset` (the tree's top level: AVB writes the levels top first),
    /// hashes to the pinned root digest (dm-verity v1: the salt, then the block). Checked before a verity map is
    /// made: with a root that matches nothing every block fails, and on kernel 4.9 FEC then recurses over its own
    /// verified reads and the read never returns (seen on the reference phone), where D47 (2) wants an error.
    /// `None` for an algorithm other than sha256 (not checked here).
    pub fn top_matches(&self, top: &[u8], sha256: impl Fn(&[u8]) -> [u8; 32]) -> Option<bool> {
        if self.algorithm != "sha256" {
            return None;
        }
        if usize::try_from(self.hash_block).ok() != Some(top.len()) {
            return Some(false);
        }
        let mut input = Vec::with_capacity(self.salt.len().saturating_add(top.len()));
        input.extend_from_slice(&self.salt);
        input.extend_from_slice(top);
        Some(sha256(&input).as_slice() == self.root.as_slice())
    }

    /// The sectors (512 bytes) dm-verity serves: the data part only.
    /// The hash tree over `data` (a whole number of 4096-byte blocks) as the kernel's dm-verity reads it
    /// (version 1, SHA-256, salt in front of every block): the values for `partition` and the tree's bytes, to
    /// be written right after the data. Levels top first, each level's last block filled with zeros. For
    /// Lumen's own images (D103); `sha256` is the caller's (D16: no hash of ours). None for data that is not whole
    /// blocks, or under two of them.
    pub fn build(
        partition: &str,
        data: &[u8],
        salt: &[u8],
        sha256: impl Fn(&[u8]) -> [u8; 32],
    ) -> Option<(Hashtree, Vec<u8>)> {
        const BLOCK: usize = 4096;
        if data.is_empty() || !data.len().is_multiple_of(BLOCK) {
            return None;
        }
        let hash_blocks = |blocks: &[u8]| -> Vec<u8> {
            let mut level = Vec::new();
            let mut salted = salt.to_vec();
            for b in blocks.chunks(BLOCK) {
                salted.truncate(salt.len());
                salted.extend_from_slice(b);
                level.extend_from_slice(&sha256(&salted));
            }
            level.resize(level.len().div_ceil(BLOCK).saturating_mul(BLOCK), 0);
            level
        };
        // As the kernel counts: a level per factor of 128 blocks, none for a single block (whose own hash would
        // be the root, with no tree to read: not built here).
        let mut levels: Vec<Vec<u8>> = Vec::new();
        while levels.last().map_or(data.len(), Vec::len) > BLOCK {
            let next = hash_blocks(levels.last().map_or(data, Vec::as_slice));
            levels.push(next);
        }
        let mut salted = salt.to_vec();
        salted.extend_from_slice(levels.last()?);
        let root = sha256(&salted).to_vec();
        let tree: Vec<u8> = levels.iter().rev().flatten().copied().collect();
        let size = u64::try_from(data.len()).ok()?;
        let values = Hashtree {
            partition: partition.to_string(),
            version: 1,
            image_size: size,
            tree_offset: size,
            data_block: 4096,
            hash_block: 4096,
            fec_roots: 0,
            fec_offset: 0,
            algorithm: "sha256".into(),
            salt: salt.to_vec(),
            root,
        };
        Some((values, tree))
    }

    /// The size of the hash tree [`Hashtree::build`] makes for these values: what follows the data of one of
    /// Lumen's own images. None for sizes that are not such an image's.
    pub fn built_tree_len(&self) -> Option<u64> {
        const BLOCK: u64 = 4096;
        if self.data_block != 4096 || self.hash_block != 4096 || !self.image_size.is_multiple_of(BLOCK) {
            return None;
        }
        let (mut blocks, mut total) = (self.image_size.checked_div(BLOCK)?, 0u64);
        if blocks < 2 {
            return None;
        }
        while blocks > 1 {
            blocks = blocks.div_ceil(128);
            total = total.checked_add(blocks)?;
        }
        total.checked_mul(BLOCK)
    }

    /// Whether a partition of `size` bytes can be the image these values describe: the data, its hash tree and
    /// its error-correction data all lie inside it. False for a partition that was replaced by a smaller image
    /// since the values were made (D47 (3)).
    pub fn fits(&self, size: u64) -> bool {
        let end = if self.fec_roots != 0 && self.fec_offset != 0 { self.fec_offset } else { self.tree_offset };
        self.image_size <= size && self.tree_offset >= self.image_size && end <= size
    }

    pub fn sectors(&self) -> u64 {
        self.image_size / 512
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be32(v: &mut Vec<u8>, x: u32) {
        v.extend_from_slice(&x.to_be_bytes());
    }
    fn be64(v: &mut Vec<u8>, x: u64) {
        v.extend_from_slice(&x.to_be_bytes());
    }

    fn descriptor(tag: u64, body: &[u8]) -> Vec<u8> {
        let mut b = body.to_vec();
        b.resize(body.len().next_multiple_of(8), 0);
        let mut d = Vec::new();
        be64(&mut d, tag);
        be64(&mut d, b.len() as u64);
        d.extend(b);
        d
    }

    fn hashtree_body(name: &str, salt: &[u8], root: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        be32(&mut b, 1);
        be64(&mut b, 4096 * 100); // image size
        be64(&mut b, 4096 * 100); // tree offset
        be64(&mut b, 4096 * 2); // tree size
        be32(&mut b, 4096);
        be32(&mut b, 4096);
        be32(&mut b, 2); // fec roots
        be64(&mut b, 4096 * 102); // fec offset
        be64(&mut b, 4096); // fec size
        let mut alg = b"sha256".to_vec();
        alg.resize(32, 0);
        b.extend(alg);
        for n in [name.len(), salt.len(), root.len(), 0] {
            be32(&mut b, n as u32);
        }
        b.resize(HASHTREE_FIXED, 0);
        b.extend_from_slice(name.as_bytes());
        b.extend_from_slice(salt);
        b.extend_from_slice(root);
        b
    }

    fn chain_body(name: &str) -> Vec<u8> {
        let mut b = Vec::new();
        be32(&mut b, 1);
        be32(&mut b, name.len() as u32);
        be32(&mut b, 0);
        b.resize(CHAIN_FIXED, 0);
        b.extend_from_slice(name.as_bytes());
        b
    }

    fn image(flags: u32) -> Vec<u8> {
        let mut desc = descriptor(0, b"property!");
        desc.extend(descriptor(TAG_HASHTREE, &hashtree_body("system", &[1, 2, 3, 4], &[0xab; 32])));
        desc.extend(descriptor(TAG_CHAIN, &chain_body("vbmeta_vendor")));
        let auth = 64usize;
        let mut h = MAGIC.to_vec();
        be32(&mut h, 1);
        be32(&mut h, 0);
        be64(&mut h, auth as u64);
        be64(&mut h, (desc.len() + 16) as u64);
        be32(&mut h, 1); // SHA256_RSA2048
        h.resize(96, 0);
        be64(&mut h, 16); // descriptors after 16 bytes of the aux block
        be64(&mut h, desc.len() as u64);
        h.resize(120, 0);
        be32(&mut h, flags);
        h.resize(HEADER + auth + 16, 0);
        h.extend(desc);
        h
    }

    /// Roots and trees made by `veritysetup format --hash sha256 --salt 0102aabb --data-block-size 4096
    /// --hash-block-size 4096 --no-superblock` (cryptsetup 2.x) over the same bytes: two and three levels.
    #[test]
    fn a_built_tree_is_the_one_the_standard_tool_makes() {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let data = |blocks: usize| (0..blocks * 4096).map(|i| ((i * 7) ^ (i >> 8)) as u8).collect::<Vec<u8>>();
        let salt = [0x01, 0x02, 0xaa, 0xbb];
        for (blocks, root, tree_sha, tree_len) in [
            (
                129,
                "e7b02ed76b7c3ed6c19220e6bb07e928c2e7ec2aa4a227da44d351c10a58c99e",
                "02840150e2a3dded6edb4f56f83903d08bfab857bb3ebe68f42fa37799bec540",
                12288,
            ),
            (
                128 * 128 + 1,
                "916566cd950113b13dfe7fa57047d1cd6c8b5bba23a222ece3818d0f88fc42be",
                "b93559036588da2c0b0570c6aa1669ec9fb5c37a9f1e7475abb614d1b23af624",
                540672,
            ),
        ] {
            let d = data(blocks);
            let (t, tree) = Hashtree::build("lumen", &d, &salt, crypto::sha256).unwrap();
            assert_eq!(hex(&t.root), root);
            assert_eq!((tree.len(), hex(&crypto::sha256(&tree)).as_str()), (tree_len, tree_sha));
            // What init checks before it maps the partition, and the line the ramdisk carries.
            assert_eq!(t.top_matches(&tree[..4096], crypto::sha256), Some(true));
            assert!(t.fits((d.len() + tree.len()) as u64) && !t.fits(d.len() as u64 - 1));
            assert_eq!(Hashtree::from_pin_line(&t.pin_line()).unwrap().root, t.root);
        }
        // Not whole blocks, nothing, one block: no tree.
        assert!(Hashtree::build("x", &[0; 4097], &salt, crypto::sha256).is_none());
        assert!(Hashtree::build("x", &[], &salt, crypto::sha256).is_none());
        assert!(Hashtree::build("x", &[0; 4096], &salt, crypto::sha256).is_none());
    }

    #[test]
    fn reads_hashtrees_and_chains() {
        let v = parse(&image(FLAG_VERIFICATION_DISABLED)).unwrap();
        assert_eq!((v.algorithm, v.flags), (1, FLAG_VERIFICATION_DISABLED));
        assert_eq!(v.chains, ["vbmeta_vendor"]);
        let [t] = v.hashtrees.as_slice() else { panic!("{v:?}") };
        assert_eq!((t.partition.as_str(), t.image_size, t.fec_roots), ("system", 409600, 2));
        assert_eq!(
            t.table_params("253:1"),
            format!(
                "1 253:1 253:1 4096 4096 100 100 sha256 {} 01020304 8 use_fec_from_device 253:1 fec_roots 2 \
                 fec_blocks 102 fec_start 102",
                "ab".repeat(32)
            )
        );
        assert_eq!(t.sectors(), 800);
        assert_eq!(Hashtree::from_pin_line(&t.pin_line()).as_ref(), Ok(t));
    }

    #[test]
    fn the_tree_top_must_hash_to_the_pinned_root() {
        let top = vec![7u8; 4096];
        let mut salted = vec![1, 2, 3, 4];
        salted.extend_from_slice(&top);
        let root = crypto::sha256(&salted);
        let line = format!("system 1 409600 409600 4096 4096 2 417792 sha256 01020304 {}", hex(&root));
        let t = Hashtree::from_pin_line(&line).unwrap();
        assert_eq!(t.top_matches(&top, crypto::sha256), Some(true));
        let mut changed = top.clone();
        changed[100] ^= 1;
        assert_eq!(t.top_matches(&changed, crypto::sha256), Some(false));
        assert_eq!(t.top_matches(&top[..4095], crypto::sha256), Some(false));
        let other = Hashtree { algorithm: "sha1".into(), ..t };
        assert_eq!(other.top_matches(&top, crypto::sha256), None);
    }

    #[test]
    fn broken_input_is_an_error() {
        let valid = image(0);
        broken::Rng(41).run(&valid, 20_000, |b| {
            if let Ok(v) = parse(b) {
                for t in &v.hashtrees {
                    let _ = t.table_params("1:2");
                    let _ = Hashtree::from_pin_line(&t.pin_line());
                }
            }
        });
        assert!(parse(b"AVB").is_err());
        assert!(parse(&valid[..300]).is_err());
        let line = parse(&valid).unwrap().hashtrees[0].pin_line();
        broken::Rng(42).run(line.as_bytes(), 20_000, |b| {
            let _ = Hashtree::from_pin_line(&String::from_utf8_lossy(b));
        });
        for bad in
            ["", "system 1 2", "sys/tem 1 409600 409600 4096 4096 0 0 sha256 - ab", &line.replace("4096", "4095")]
        {
            assert!(Hashtree::from_pin_line(bad).is_err(), "{bad}");
        }
    }

    /// The reference phone's stock vbmeta images, when the backup is on this machine (not in the repository).
    #[test]
    fn stock_vbmeta_when_present() {
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../Pulsar/.private/backup/stock-2026-11-13");
        let read = |p: &str| {
            let out = std::process::Command::new("zstd").args(["-dc", "-q"]).arg(dir.join(p)).output().ok()?;
            out.status.success().then_some(out.stdout)
        };
        let (Some(top), Some(sys), Some(vnd)) =
            (read("vbmeta.img.zst"), read("vbmeta_system.img.zst"), read("vbmeta_vendor.img.zst"))
        else {
            return;
        };
        let top = parse(&top).unwrap();
        assert_eq!(top.flags, FLAG_HASHTREE_DISABLED | FLAG_VERIFICATION_DISABLED);
        assert!(top.chains.iter().any(|c| c == "vbmeta_system") && top.chains.iter().any(|c| c == "vbmeta_vendor"));
        let names = |v: Vbmeta| v.hashtrees.into_iter().map(|t| t.partition).collect::<Vec<_>>();
        assert_eq!(names(parse(&sys).unwrap()), ["product", "system"]);
        let vendor = parse(&vnd).unwrap();
        assert_eq!((vendor.hashtrees[0].image_size, vendor.hashtrees[0].fec_roots), (305672192, 2));
    }
}
