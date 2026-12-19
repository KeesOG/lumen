//! `.lum` app files (D13, D50 (3, 4), D54). One file, read by the kernel page by page through dm-verity:
//!
//! | part | size |
//! |------|------|
//! | read-only ext4 image (`manifest`, `bin/<arch>/main`, assets) | `data-blocks` x 4096 |
//! | dm-verity hash tree (sha256, salted, top level first, as the kernel reads it) | `hash-blocks` x 4096 |
//! | footer (text, below) | `footer_len` |
//! | the developer's public key (`lumen-key 1`, imgsig) | `key_len` |
//! | signature over the footer (`lumen-signature 1`, ML-DSA-87 + Ed25519, purpose [`CONTEXT`]) | `sig_len` |
//! | trailer: footer_len, key_len, sig_len (u32 LE), [`MAGIC`] | 20 |
//!
//! The footer names the app, its version, the sizes, the tree's salt and root, and the key's sha256, so one
//! signature covers the whole file: the root covers every page, the kernel checks each page against it as it reads.
//! Everything here arrives from outside (a download, another app): the reader checks every length against the file
//! and needs both signatures to hold before anything else is used.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::io;
use std::os::unix::fs::FileExt;

/// Where a `.lum` is read from: a file (appd) or bytes in memory (tools, tests).
pub trait Source {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()>;
}

impl Source for std::fs::File {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        FileExt::read_exact_at(self, buf, offset)
    }
}

impl Source for [u8] {
    fn read_exact_at(&self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        let at = usize::try_from(offset).map_err(|_| bad("offset"))?;
        let src =
            at.checked_add(buf.len()).and_then(|end| self.get(at..end)).ok_or_else(|| bad("read past the end"))?;
        buf.copy_from_slice(src);
        Ok(())
    }
}

pub const BLOCK: u64 = 4096;
/// The purpose an app signature is bound to (never valid as an image signature, `imgsig::CONTEXT`, or the reverse).
pub const CONTEXT: &[u8] = b"lumen-app-v1";
pub const MAGIC: &[u8; 8] = b"LUMAPP\x00\x01";
const TRAILER: u64 = 20;
/// Longest footer, key or signature section.
const MAX_SECTION: u32 = 64 * 1024;
/// Digests per hash block.
const PER_BLOCK: u64 = BLOCK / 32;

/// What the footer says, once the signature held.
#[derive(Debug, Clone, PartialEq)]
pub struct Footer {
    pub id: String,
    pub version: u64,
    pub data_blocks: u64,
    pub hash_blocks: u64,
    pub salt: [u8; 32],
    pub root: [u8; 32],
    /// The developer's key (D54 (2): pinned to `id` at the first install).
    pub key: imgsig::Public,
}

impl Footer {
    /// The dm-verity table parameters for the whole file on block device `dev` (a loop device over it).
    pub fn verity_params(&self, dev: &str) -> String {
        format!(
            "1 {dev} {dev} 4096 4096 {} {} sha256 {} {}",
            self.data_blocks,
            self.data_blocks,
            hex(&self.root),
            hex(&self.salt)
        )
    }

    /// The image's size in 512-byte sectors (the verity target's length).
    pub fn sectors(&self) -> u64 {
        self.data_blocks.saturating_mul(BLOCK / 512)
    }

    fn text(&self, key_sha: &[u8; 32]) -> String {
        format!(
            "lumen-app 1\nid {}\nversion {}\ndata-blocks {}\nhash-blocks {}\nhash sha256\nsalt {}\nroot {}\nkey {}\n",
            self.id,
            self.version,
            self.data_blocks,
            self.hash_blocks,
            hex(&self.salt),
            hex(&self.root),
            hex(key_sha)
        )
    }
}

/// An app id: reverse-domain style, `a-z 0-9 . _ -`, 3..=128 bytes, not starting or ending with a dot.
pub fn valid_id(id: &str) -> bool {
    (3..=128).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && !id.starts_with('.')
        && !id.ends_with('.')
        && !id.contains("..")
}

/// Hash blocks per level for `data_blocks`, bottom level first (the kernel's `levels` and level sizes).
pub fn levels(data_blocks: u64) -> Vec<u64> {
    let mut v = Vec::new();
    let mut n = data_blocks;
    while n > 1 {
        n = n.div_ceil(PER_BLOCK);
        v.push(n);
    }
    v
}

fn salted(salt: &[u8], block: &[u8]) -> [u8; 32] {
    crypto::sha256(&[salt, block].concat())
}

/// The hash tree of `image` (whole blocks) as the kernel lays it out (top level first) and the root digest.
pub fn hash_tree(image: &[u8], salt: &[u8; 32]) -> (Vec<u8>, [u8; 32]) {
    let mut below: Vec<u8> = image.to_vec();
    let mut stored: Vec<Vec<u8>> = Vec::new();
    for _ in levels(image.len() as u64 / BLOCK) {
        let mut level: Vec<u8> = below.chunks(BLOCK as usize).flat_map(|b| salted(salt, b)).collect();
        level.resize(level.len().next_multiple_of(BLOCK as usize), 0);
        stored.push(level.clone());
        below = level;
    }
    let root = salted(salt, below.get(..BLOCK as usize).unwrap_or(&below));
    let tree = stored.into_iter().rev().flatten().collect();
    (tree, root)
}

/// Builds a `.lum` from an ext4 image (a whole number of blocks): tree, footer, key, signature, trailer.
pub fn pack(
    image: &[u8],
    id: &str,
    version: u64,
    salt: [u8; 32],
    secret: &imgsig::Secret,
    key: &imgsig::Public,
    randomness: [u8; 32],
) -> Result<Vec<u8>, String> {
    if !valid_id(id) {
        return Err(format!("`{id}` is not an app id (a-z 0-9 . _ -, 3 to 128 bytes)"));
    }
    if image.is_empty() || !(image.len() as u64).is_multiple_of(BLOCK) {
        return Err("the image is not a whole number of 4096-byte blocks".into());
    }
    let (tree, root) = hash_tree(image, &salt);
    let key_text = key.text();
    let f = Footer {
        id: id.into(),
        version,
        data_blocks: image.len() as u64 / BLOCK,
        hash_blocks: tree.len() as u64 / BLOCK,
        salt,
        root,
        key: key.clone(),
    };
    let footer = f.text(&crypto::sha256(key_text.as_bytes()));
    let sig = secret.sign_for(CONTEXT, footer.as_bytes(), randomness)?;
    let mut out = Vec::new();
    for part in [image, &tree, footer.as_bytes(), key_text.as_bytes(), sig.as_bytes()] {
        out.extend_from_slice(part);
    }
    for n in [footer.len(), key_text.len(), sig.len()] {
        out.extend_from_slice(&(n as u32).to_le_bytes());
    }
    out.extend_from_slice(MAGIC);
    Ok(out)
}

fn bad(why: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why.into())
}

/// Reads and checks a `.lum`'s footer (foreign bytes): the sizes against the file, the key against the footer,
/// both signatures. The pages themselves are checked by the kernel as they are read (dm-verity), or by
/// [`check_pages`].
pub fn read(file: &(impl Source + ?Sized), len: u64) -> io::Result<Footer> {
    let tail_at = len.checked_sub(TRAILER).ok_or_else(|| bad("too short for a .lum"))?;
    let mut t = [0u8; TRAILER as usize];
    file.read_exact_at(&mut t, tail_at)?;
    let (lens, magic) = t.split_at(12);
    if magic != MAGIC {
        return Err(bad("not a .lum (no LUMAPP trailer)"));
    }
    let n = |i: usize| -> io::Result<u32> {
        let b = lens.as_chunks::<4>().0.get(i).copied().ok_or_else(|| bad("trailer"))?;
        let v = u32::from_le_bytes(b);
        if v == 0 || v > MAX_SECTION { Err(bad("a footer section has an impossible size")) } else { Ok(v) }
    };
    let (fl, kl, sl) = (u64::from(n(0)?), u64::from(n(1)?), u64::from(n(2)?));
    let sections = fl.saturating_add(kl).saturating_add(sl); // each ≤ 64 KiB
    let start = tail_at.checked_sub(sections).ok_or_else(|| bad("the footer is longer than the file"))?;
    let mut buf = vec![0u8; sections as usize];
    file.read_exact_at(&mut buf, start)?;
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).map_err(|_| bad("a footer section is not UTF-8"));
    let (footer, rest) = buf.split_at(fl as usize);
    let (key_text, sig) = rest.split_at(kl as usize);
    let (footer, key_text, sig) = (text(footer)?, text(key_text)?, text(sig)?);
    let key = imgsig::Public::parse(&key_text).map_err(bad)?;
    key.verify_for(CONTEXT, footer.as_bytes(), &sig).map_err(|e| bad(format!("signature: {e}")))?;

    // Signed from here on; still checked, since a developer's own tools can be wrong.
    let f = parse_footer(&footer, key)?;
    if parse_field(&footer, "key").and_then(|k| unhex32(&k)) != Some(crypto::sha256(key_text.as_bytes())) {
        return Err(bad("the footer names another key"));
    }
    let want_hash: u64 = levels(f.data_blocks).iter().sum();
    if f.hash_blocks != want_hash {
        return Err(bad("the hash tree's size does not match the image's"));
    }
    let body = f.data_blocks.checked_add(f.hash_blocks).and_then(|b| b.checked_mul(BLOCK));
    if body != Some(start) {
        return Err(bad("the image and tree sizes do not match the file"));
    }
    Ok(f)
}

fn parse_field(text: &str, key: &str) -> Option<String> {
    let mut found = text.lines().filter_map(|l| l.strip_prefix(key)?.strip_prefix(' '));
    match (found.next(), found.next()) {
        (Some(v), None) => Some(v.to_string()),
        _ => None,
    }
}

fn parse_footer(text: &str, key: imgsig::Public) -> io::Result<Footer> {
    if text.lines().next() != Some("lumen-app 1") {
        return Err(bad("not a `lumen-app 1` footer"));
    }
    let get = |k: &str| parse_field(text, k).ok_or_else(|| bad(format!("footer: needs exactly one `{k}`")));
    let num = |k: &str| get(k)?.parse::<u64>().map_err(|_| bad(format!("footer: `{k}` is not a number")));
    let id = get("id")?;
    if !valid_id(&id) {
        return Err(bad("footer: not an app id"));
    }
    if get("hash")? != "sha256" {
        return Err(bad("footer: unknown hash"));
    }
    let data_blocks = num("data-blocks")?;
    if data_blocks == 0 || data_blocks > (1 << 40) / BLOCK {
        return Err(bad("footer: image size out of range"));
    }
    let h32 = |k: &str| get(k).and_then(|v| unhex32(&v).ok_or_else(|| bad(format!("footer: `{k}` is not 32 bytes"))));
    Ok(Footer {
        id,
        version: num("version")?,
        data_blocks,
        hash_blocks: num("hash-blocks")?,
        salt: h32("salt")?,
        root: h32("root")?,
        key,
    })
}

/// Checks every page against the root without the kernel (tools, tests): reads the image and recomputes the tree.
pub fn check_pages(file: &(impl Source + ?Sized), f: &Footer) -> io::Result<()> {
    let len = f.data_blocks.checked_mul(BLOCK).ok_or_else(|| bad("size"))?;
    let mut image = vec![0u8; usize::try_from(len).map_err(|_| bad("size"))?];
    file.read_exact_at(&mut image, 0)?;
    let (tree, root) = hash_tree(&image, &f.salt);
    let mut stored = vec![0u8; tree.len()];
    file.read_exact_at(&mut stored, len)?;
    if root != f.root || tree != stored { Err(bad("a page does not match the signed hash tree")) } else { Ok(()) }
}

/// The `manifest` file at the image's root: `key value` lines. `id` and `version` must match the signed footer
/// (appd checks after mounting); `name` is what the launcher shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: u64,
}

/// Longest manifest and app name.
pub const MAX_MANIFEST: usize = 16 * 1024;
const MAX_NAME: usize = 64;

impl Manifest {
    /// Parses a manifest (foreign bytes: from an app's image).
    pub fn parse(bytes: &[u8]) -> Result<Manifest, String> {
        if bytes.len() > MAX_MANIFEST {
            return Err("manifest: longer than 16 KiB".into());
        }
        let text = std::str::from_utf8(bytes).map_err(|_| "manifest: not UTF-8")?;
        let need = |k: &str| parse_field(text, k).ok_or_else(|| format!("manifest: needs exactly one `{k}`"));
        let id = need("id")?;
        if !valid_id(&id) {
            return Err(format!("manifest: `{id}` is not an app id (a-z 0-9 . _ -, 3 to 128 bytes)"));
        }
        let name = need("name")?;
        if name.is_empty() || name.len() > MAX_NAME || name.chars().any(char::is_control) {
            return Err("manifest: `name` is empty, longer than 64 bytes, or holds control characters".into());
        }
        let version = need("version")?.parse().map_err(|_| "manifest: `version` is not a number")?;
        Ok(Manifest { id, name, version })
    }

    /// The image belongs to the footer that signed it.
    pub fn matches(&self, f: &Footer) -> bool {
        self.id == f.id && self.version == f.version
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        let at = i.checked_mul(2)?;
        *o = u8::from_str_radix(s.get(at..at.checked_add(2)?)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ext4fmt::image::{Entry, ImageParams, build};

    fn key(seed: u8) -> (imgsig::Secret, imgsig::Public) {
        imgsig::new_key([seed; 64])
    }

    fn image() -> Vec<u8> {
        let p = ImageParams { uuid: [1; 16], hash_seed: [2; 16], time: 0, label: "app" };
        let tree = vec![
            ("manifest".to_string(), Entry::File { data: b"id=org.lumen.test\n".to_vec(), exec: false }),
            ("main".to_string(), Entry::File { data: vec![9; 1 << 20], exec: true }),
        ];
        build(&tree, &p).unwrap()
    }

    fn packed() -> (Vec<u8>, imgsig::Public) {
        let (s, k) = key(4);
        (pack(&image(), "org.lumen.test", 3, [7; 32], &s, &k, [5; 32]).unwrap(), k)
    }

    #[test]
    fn a_packed_file_reads_back_and_its_pages_check() {
        let (lum, k) = packed();
        let f = read(lum.as_slice(), lum.len() as u64).unwrap();
        assert_eq!((f.id.as_str(), f.version, f.key.clone()), ("org.lumen.test", 3, k));
        assert_eq!(f.data_blocks * BLOCK, image().len() as u64);
        check_pages(lum.as_slice(), &f).unwrap();
        assert!(f.verity_params("/dev/block/loop3").starts_with("1 /dev/block/loop3 /dev/block/loop3 4096 4096 "));
        let mut flipped = lum.clone();
        flipped[4096 * 3 + 17] ^= 1;
        assert!(check_pages(flipped.as_slice(), &f).is_err(), "a changed page");
    }

    #[test]
    fn the_tree_is_the_kernels() {
        // veritysetup (dev-only host tool) builds the same tree and root for the same salt.
        let img = image();
        let dir = std::env::temp_dir().join(format!("lumfile-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (data, hash) = (dir.join("data"), dir.join("hash"));
        std::fs::write(&data, &img).unwrap();
        let out = std::process::Command::new("veritysetup")
            .args(["format", "--format=1", "--hash=sha256", "--data-block-size=4096", "--hash-block-size=4096"])
            .args(["--no-superblock", &format!("--salt={}", hex(&[7; 32]))])
            .arg(&data)
            .arg(&hash)
            .output();
        let Ok(out) = out else {
            eprintln!("veritysetup not installed: tree checked by its own tests only");
            return;
        };
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let root = text.lines().find_map(|l| l.strip_prefix("Root hash:")).map(|s| s.trim().to_string());
        let theirs = std::fs::read(&hash).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let (tree, mine) = hash_tree(&img, &[7; 32]);
        assert_eq!(root, Some(hex(&mine)), "{text}");
        assert_eq!(tree, theirs);
        assert_eq!(levels(1), Vec::<u64>::new());
        assert_eq!(levels(129), [2, 1]);
    }

    #[test]
    fn forged_or_broken_files_are_refused() {
        let (lum, _) = packed();
        let r = |b: &[u8]| read(b, b.len() as u64);
        // Another developer's key in place of the right one: the signature no longer holds.
        let (_, other) = key(9);
        let k = imgsig::Public::text(&other);
        let mut forged = lum.clone();
        let at = lum.windows(10).position(|w| w == b"lumen-key ").unwrap();
        forged.splice(at..at + k.len(), k.bytes());
        assert!(r(&forged).is_err());
        // A footer changed after signing.
        let mut v = lum.clone();
        let at = lum.windows(10).position(|w| w == b"version 3\n").unwrap();
        v[at + 8] = b'4';
        assert!(r(&v).unwrap_err().to_string().contains("signature"));
        // Cut, padded, too short.
        assert!(r(&lum[..lum.len() - 1]).is_err());
        assert!(r(&[lum.as_slice(), &[0]].concat()).is_err());
        assert!(r(b"short").is_err());
        assert!(r(&[0u8; 20]).is_err());
        // An app signature is no image signature and the reverse.
        assert_ne!(CONTEXT, imgsig::CONTEXT);
        let mut rng = broken::Rng(0x1a);
        let tail = lum.len() - 12_000;
        for _ in 0..300 {
            let b = [&lum[..tail], &rng.mutate(&lum[tail..])].concat();
            if b != lum {
                assert!(r(&b).is_err());
            }
        }
        for m in [
            &b"id org.x.y\nname A\n"[..],
            b"id org.x.y\nid org.x.z\nname A\nversion 1\n",
            b"\xff",
            b"id O\nname A\nversion 1",
        ] {
            assert!(Manifest::parse(m).is_err(), "{m:?}");
        }
        let m = Manifest::parse(b"id org.lumen.test\nname Test app\nversion 3\n").unwrap();
        assert!(m.matches(&read(lum.as_slice(), lum.len() as u64).unwrap()));
        let mut rng = broken::Rng(0x2b);
        for _ in 0..300 {
            let _ = Manifest::parse(&rng.mutate(b"id org.lumen.test\nname Test app\nversion 3\n"));
        }
        assert!(!valid_id("Org.x") && !valid_id("a..b") && !valid_id(".ab") && valid_id("org.lumen.hello"));
    }
}
