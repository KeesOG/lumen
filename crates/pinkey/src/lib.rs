//! The disk key under the PIN (D51 (4), D56, D58). A PIN is short, so what makes guessing slow is not the PIN but
//! what every guess has to go through:
//!
//! 1. Argon2id (RFC 9106, the one pinned implementation D51 (4) allows) stretches PIN + salt with a memory size
//!    chosen from the phone's RAM when the PIN is set.
//! 2. A serial chain through the phone's own hardware key ([`Chip`]: a TEE key or MediaTek's HACC): each round
//!    sends a block derived from the state through the chip and takes the answer into the next state. Each round
//!    needs the previous one, and only this phone's chip can answer, so a copied disk cannot be guessed on other
//!    hardware, and each guess costs the chain's time (about a second) on the phone itself. Where the phone has
//!    no such key yet the chain has no rounds (D56) and the stretch alone is the cost.
//! 3. From the final state a wrapping key, and the disk key sealed under it with an AEAD.
//!
//! Version 2 (AUDIT S13) is made of standard parts only, each from verified libcrux (D16): the chain steps and
//! the wrapping key are HKDF-SHA-256 (RFC 5869: Expand for what goes to the chip, Extract for what comes back),
//! the seal is ChaCha20-Poly1305 (RFC 8439) over the key with the blob's header and salt as associated data, so
//! a changed cost, salt or wrapped byte fails like a wrong PIN and nothing unauthenticated is ever given out.
//! The wrapping key seals one message only (a new salt at every wrap), so the nonce is fixed. Version 1 (bare
//! SHA-256 labels, an XOR pad, a check value) is still read, and replaced at the next right PIN.
//!
//! The blob lives in the userdata header: read as foreign bytes, every size checked before use.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::fmt;
use std::io;

/// Salt bytes stored in the blob.
pub const SALT: usize = 32;
const CHECK: usize = 16;
const MAGIC: &[u8; 4] = b"LPIN";
const VERSION: u8 = 2;
/// The first format (see the module text): read, never written.
const V1: u8 = 1;
const FIXED: usize = 4 + 4 + 12 + SALT + CHECK;
/// The longest key a blob holds (two SHA-256 pads).
pub const MAX_KEY: usize = 64;
/// Bytes per chip round.
pub const BLOCK: usize = 256;
/// Limits on values read back from a blob, so a broken one cannot ask for unbounded memory or time.
/// The most memory a blob may ask for: the most [`memory_for`] ever writes. A header changed by someone who
/// can write the storage cannot make the boot take a gigabyte (init would be out of memory: a kernel panic).
const MAX_M_KIB: u32 = 128 << 10;
const MAX_T: u32 = 64;
const MAX_ROUNDS: u32 = 1 << 22;

/// The phone's hardware key: encrypts a block with a key that never leaves the chip.
pub trait Chip {
    fn run(&self, block: &mut [u8; BLOCK]) -> io::Result<()>;
}

/// The cost of one guess.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cost {
    /// Argon2id memory, KiB.
    pub m_kib: u32,
    /// Argon2id passes.
    pub t: u32,
    /// Chip rounds.
    pub rounds: u32,
}

#[derive(Debug)]
pub enum Error {
    /// The blob is whole but the PIN does not open it.
    WrongPin,
    /// The blob is not one this code wrote, or asks for more than the limits.
    Broken(String),
    /// The chip did not answer.
    Chip(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::WrongPin => write!(f, "wrong PIN"),
            Error::Broken(why) => write!(f, "PIN blob: {why}"),
            Error::Chip(e) => write!(f, "hardware key: {e}"),
        }
    }
}

impl std::error::Error for Error {}

fn broken(why: impl Into<String>) -> Error {
    Error::Broken(why.into())
}

/// The state after the stretch and the chip chain, as blob version `version` chains it.
fn derive(pin: &[u8], salt: &[u8; SALT], cost: Cost, chip: &dyn Chip, version: u8) -> Result<[u8; 32], Error> {
    let params = argon2::Params::new(cost.m_kib, cost.t, 1, Some(32)).map_err(|e| broken(format!("argon2: {e}")))?;
    let a = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let blocks = usize::try_from(cost.m_kib).map_err(|_| broken("memory size"))?;
    // Asked for, not assumed: a phone short of memory answers with an error here, not with init's end.
    let mut memory = Vec::new();
    memory.try_reserve_exact(blocks).map_err(|_| broken("no memory for the stretch"))?;
    memory.resize(blocks, argon2::Block::default());
    let mut s = [0u8; 32];
    let stretched = a.hash_password_into_with_memory(pin, salt, &mut s, &mut memory);
    // The stretch's memory is made from the PIN: not left in freed memory.
    memory.fill(argon2::Block::default());
    drop(memory);
    stretched.map_err(|e| broken(format!("argon2: {e}")))?;
    if version != V1 {
        let chained = chain(&mut s, cost.rounds, chip);
        if chained.is_err() {
            wipe(&mut s);
        }
        return chained.map(|()| s);
    }
    let mut buf = [0u8; BLOCK];
    let mut input = Vec::with_capacity(32 + 14 + 8);
    for round in 0..cost.rounds {
        for (j, part) in buf.as_chunks_mut::<32>().0.iter_mut().enumerate() {
            input.clear();
            input.extend_from_slice(b"lumen-pin-chip");
            input.extend_from_slice(&s);
            input.extend_from_slice(&round.to_le_bytes());
            input.extend_from_slice(&(j as u32).to_le_bytes());
            part.copy_from_slice(&crypto::sha256(&input));
        }
        if let Err(e) = chip.run(&mut buf) {
            wipe(&mut s);
            wipe(&mut input);
            return Err(Error::Chip(e));
        }
        input.clear();
        input.extend_from_slice(&s);
        input.extend_from_slice(&buf);
        s = crypto::sha256(&input);
    }
    wipe(&mut buf);
    wipe(&mut input);
    Ok(s)
}

/// Version 2's chain: per round, HKDF-Expand of the state (and the round's number) is what the chip is asked,
/// HKDF-Extract of its whole answer under the state is the next state.
fn chain(s: &mut [u8; 32], rounds: u32, chip: &dyn Chip) -> Result<(), Error> {
    let mut buf = [0u8; BLOCK];
    let mut info = *b"lumen pin v2 chip\0\0\0\0";
    for round in 0..rounds {
        if let Some(n) = info.last_chunk_mut::<4>() {
            *n = round.to_le_bytes();
        }
        buf.fill(0);
        let ask = buf.first_chunk_mut::<32>().ok_or_else(|| broken("block size"))?;
        crypto::hkdf_expand(s, &info, ask).ok_or_else(|| broken("hkdf"))?;
        chip.run(&mut buf).map_err(Error::Chip)?;
        let mut next = crypto::hkdf_extract(s, &buf).ok_or_else(|| broken("hkdf"))?;
        *s = next;
        wipe(&mut next);
    }
    wipe(&mut buf);
    Ok(())
}

/// Version 2's wrapping key, from the final state.
fn wrapping_key(s: &[u8; 32]) -> Result<[u8; 32], Error> {
    let mut k = [0u8; 32];
    crypto::hkdf_expand(s, b"lumen pin v2 wrap", &mut k).ok_or_else(|| broken("hkdf"))?;
    Ok(k)
}

/// One message per wrapping key, so one nonce.
const NONCE: [u8; 12] = [0; 12];
/// The bytes before the sealed key: magic, version, key length, cost, salt. Sealed with it as associated data.
const HEAD: usize = FIXED - CHECK;

fn labelled(label: &[u8], s: &[u8; 32]) -> [u8; 32] {
    let mut m = label.to_vec();
    m.extend_from_slice(s);
    let out = crypto::sha256(&m);
    wipe(&mut m);
    out
}

fn pad(s: &[u8; 32]) -> [u8; MAX_KEY] {
    let mut p = [0u8; MAX_KEY];
    p[..32].copy_from_slice(&labelled(b"lumen-pin-pad0", s));
    p[32..].copy_from_slice(&labelled(b"lumen-pin-pad1", s));
    p
}

/// `key` wrapped under `pin`: fresh `salt` from the caller's random source.
pub fn wrap(pin: &[u8], key: &[u8], salt: [u8; SALT], cost: Cost, chip: &dyn Chip) -> Result<Vec<u8>, Error> {
    if key.is_empty() || key.len() > MAX_KEY {
        return Err(broken("key size"));
    }
    if cost.m_kib > MAX_M_KIB || cost.t > MAX_T || cost.rounds > MAX_ROUNDS {
        return Err(broken("cost above the limits"));
    }
    let mut s = derive(pin, &salt, cost, chip, VERSION)?;
    let mut kek = wrapping_key(&s)?;
    wipe(&mut s);
    let mut b = Vec::new();
    b.extend_from_slice(MAGIC);
    b.extend_from_slice(&[VERSION, key.len() as u8, 0, 0]); // key.len() <= MAX_KEY (checked above)
    b.extend_from_slice(&cost.m_kib.to_le_bytes());
    b.extend_from_slice(&cost.t.to_le_bytes());
    b.extend_from_slice(&cost.rounds.to_le_bytes());
    b.extend_from_slice(&salt);
    let sealed = crypto::aead_seal(&kek, &NONCE, &b, key);
    wipe(&mut kek);
    b.extend_from_slice(&sealed.ok_or_else(|| broken("seal"))?);
    Ok(b)
}

/// Whether a blob is of an older format than [`wrap`] writes: its owner wraps the key again at the next right PIN.
pub fn outdated(blob: &[u8]) -> bool {
    blob.get(4).is_some_and(|&v| v != VERSION)
}

/// What a blob asks for, read without the PIN.
pub fn cost(blob: &[u8]) -> Result<Cost, Error> {
    if blob.get(..4) != Some(MAGIC) {
        return Err(broken("not a PIN blob"));
    }
    if !matches!(blob.get(4), Some(&VERSION | &V1)) {
        return Err(broken("unknown version"));
    }
    let key_len = usize::from(*blob.get(5).ok_or_else(|| broken("short"))?);
    if key_len == 0 || key_len > MAX_KEY || blob.len() != FIXED + key_len {
        return Err(broken(format!("{} bytes for a {key_len}-byte key", blob.len())));
    }
    let u32_at = |at: usize| blob.get(at..).and_then(|b| b.first_chunk::<4>()).map(|b| u32::from_le_bytes(*b));
    let c = Cost {
        m_kib: u32_at(8).ok_or_else(|| broken("short"))?,
        t: u32_at(12).ok_or_else(|| broken("short"))?,
        rounds: u32_at(16).ok_or_else(|| broken("short"))?,
    };
    if c.m_kib > MAX_M_KIB || c.t > MAX_T || c.rounds > MAX_ROUNDS {
        return Err(broken("cost above the limits"));
    }
    Ok(c)
}

/// The key, when `pin` is right.
pub fn unwrap(pin: &[u8], blob: &[u8], chip: &dyn Chip) -> Result<Vec<u8>, Error> {
    let cost = cost(blob)?;
    let salt: [u8; SALT] = blob.get(20..20 + SALT).and_then(|s| s.try_into().ok()).ok_or_else(|| broken("short"))?;
    let version = *blob.get(4).ok_or_else(|| broken("short"))?;
    let mut s = derive(pin, &salt, cost, chip, version)?;
    if version != V1 {
        let (head, sealed) = blob.split_at_checked(HEAD).ok_or_else(|| broken("short"))?;
        let mut kek = wrapping_key(&s)?;
        wipe(&mut s);
        let key = crypto::aead_open(&kek, &NONCE, head, sealed);
        wipe(&mut kek);
        // The seal does not open: the PIN is not the one, or the blob is not the one written (the same to us).
        return key.ok_or(Error::WrongPin);
    }
    let check = blob.get(20 + SALT..FIXED).ok_or_else(|| broken("short"))?;
    let wrapped = blob.get(FIXED..).ok_or_else(|| broken("short"))?;
    let want = labelled(b"lumen-pin-check", &s);
    // Constant time: every byte compared whatever the first difference.
    let diff = want.iter().zip(check).fold(0u8, |d, (a, b)| d | (a ^ b));
    if diff != 0 {
        wipe(&mut s);
        return Err(Error::WrongPin);
    }
    let mut p = pad(&s);
    let key = wrapped.iter().zip(p.iter()).map(|(w, p)| w ^ p).collect();
    wipe(&mut s);
    wipe(&mut p);
    Ok(key)
}
fn wipe(b: &mut [u8]) {
    for x in b.iter_mut() {
        // SAFETY: a valid, aligned `&mut u8`; volatile so the compiler keeps the store.
        unsafe { std::ptr::write_volatile(x, 0) };
    }
}

/// MediaTek's chip-key engine through the `lumen_hacc` kernel module (D58): AES under a key the SoC derives in
/// hardware and never shows to software.
pub struct Hacc(std::fs::File);

/// The module's node.
pub const HACC_NODE: &str = "/dev/lumen-hacc";

impl Hacc {
    pub fn open() -> io::Result<Hacc> {
        std::fs::File::open(HACC_NODE).map(Hacc)
    }
}

impl Chip for Hacc {
    fn run(&self, block: &mut [u8; BLOCK]) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        // _IOWR('L', 1, [u8; 256]), kmod/hacc.
        const RUN: u64 = (3 << 30) | ((BLOCK as u64) << 16) | ((b'L' as u64) << 8) | 1;
        // SAFETY: RUN reads and writes exactly BLOCK bytes at the pointer, which holds BLOCK bytes.
        unsafe { lsys::ioctl_ptr(self.0.as_raw_fd(), RUN, block.as_mut_ptr()) }.map(|_| ())
    }
}

/// No hardware key (D56): the chain has no rounds, so this is never asked; if a blob says otherwise the PIN does
/// not open it on this phone (the same answer as on any other phone).
pub struct NoChip;

impl Chip for NoChip {
    fn run(&self, _: &mut [u8; BLOCK]) -> io::Result<()> {
        Err(io::Error::other("this phone has no hardware key"))
    }
}

/// The cost of one guess where no hardware key answers (D56): Argon2id alone, RFC 9106's memory-constrained
/// shape widened to this phone's RAM (3 passes over 1/16 of it, 16 to 128 MiB).
pub fn soft_cost(ram_kib: u64) -> Cost {
    Cost { m_kib: memory_for(ram_kib), t: 3, rounds: 0 }
}

/// Guesses a second an attacker with a copy of the storage is assumed to reach against [`soft_cost`] (a rented
/// rack of graphics cards; memory-hard, so each guess holds its memory). What the PIN screen's advice is worked
/// out from on phones with no hardware key: stated, not measured.
pub const SOFT_ATTACK_PER_S: f64 = 10_000.0;

/// Argon2id memory for a phone with `ram_kib` of RAM: 1/16 of it, at most 128 MiB (0.5 s on the reference
/// phone), at least 16 MiB.
pub fn memory_for(ram_kib: u64) -> u32 {
    u32::try_from((ram_kib / 16).clamp(16 << 10, 128 << 10)).unwrap_or(128 << 10)
}

/// The cost of one guess on this phone: Argon2id on 1/16 of RAM, then as many chip rounds as take `chain_ms`,
/// measured on this chip now (the time is what the attacker pays per guess, so it is measured, not assumed).
pub fn calibrate(chip: &dyn Chip, ram_kib: u64, chain_ms: u32) -> Result<Cost, Error> {
    const SAMPLE: u32 = 256;
    let mut b = [0u8; BLOCK];
    let t = std::time::Instant::now();
    for _ in 0..SAMPLE {
        chip.run(&mut b).map_err(Error::Chip)?;
    }
    let per_round_ns = t.elapsed().as_nanos().checked_div(u128::from(SAMPLE)).unwrap_or(1).max(1);
    let rounds = u128::from(chain_ms).saturating_mul(1_000_000).checked_div(per_round_ns).unwrap_or(0);
    let rounds = rounds.clamp(1024, u128::from(MAX_ROUNDS));
    Ok(Cost { m_kib: memory_for(ram_kib), t: 1, rounds: u32::try_from(rounds).unwrap_or(MAX_ROUNDS) })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in chip: a keyed byte mix, different per `key`.
    struct Fake(u8);
    impl Chip for Fake {
        fn run(&self, block: &mut [u8; BLOCK]) -> io::Result<()> {
            for (i, b) in block.iter_mut().enumerate() {
                *b = b.rotate_left(3) ^ self.0 ^ (i as u8);
            }
            Ok(())
        }
    }
    struct Dead;
    impl Chip for Dead {
        fn run(&self, _: &mut [u8; BLOCK]) -> io::Result<()> {
            Err(io::Error::other("no engine"))
        }
    }

    const COST: Cost = Cost { m_kib: 64, t: 1, rounds: 8 };

    /// A version 1 blob, as phones set up before version 2 hold one.
    fn wrap_v1(pin: &[u8], key: &[u8], salt: [u8; SALT], cost: Cost, chip: &dyn Chip) -> Vec<u8> {
        let s = derive(pin, &salt, cost, chip, V1).unwrap();
        let check = labelled(b"lumen-pin-check", &s);
        let p = pad(&s);
        let mut b = MAGIC.to_vec();
        b.extend_from_slice(&[V1, key.len() as u8, 0, 0]);
        for v in [cost.m_kib, cost.t, cost.rounds] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&salt);
        b.extend_from_slice(&check[..CHECK]);
        b.extend(key.iter().zip(p.iter()).map(|(k, p)| k ^ p));
        b
    }

    #[test]
    fn version_1_blobs_still_open_and_are_marked_old() {
        let key: Vec<u8> = (0..64).collect();
        let old = wrap_v1(b"123456", &key, [7; SALT], COST, &Fake(1));
        assert!(outdated(&old));
        assert_eq!(unwrap(b"123456", &old, &Fake(1)).unwrap(), key);
        assert!(matches!(unwrap(b"123457", &old, &Fake(1)), Err(Error::WrongPin)));
        let new = wrap(b"123456", &key, [7; SALT], COST, &Fake(1)).unwrap();
        assert!(!outdated(&new));
        assert_eq!(new.len(), old.len(), "the header's room for it is the same");
        assert_ne!(new[HEAD..], old[HEAD..]);
    }

    #[test]
    fn every_byte_of_a_blob_is_bound() {
        // The cost, the salt, the wrapped key and the tag: change any bit and the right PIN no longer opens it,
        // and no key comes out (version 1 gave out a changed key when a wrapped byte changed).
        let blob = wrap(b"2580", &[5; 64], [3; SALT], COST, &Fake(1)).unwrap();
        for at in 6..blob.len() {
            let mut bad = blob.clone();
            bad[at] ^= 0x04;
            let cheaper = at < 20; // a cost field: keep the test quick by refusing sizes Argon2 would take long on
            if cheaper && cost(&bad).is_ok_and(|c| c.m_kib > 4096 || c.t > 4 || c.rounds > 4096) {
                continue;
            }
            assert!(unwrap(b"2580", &bad, &Fake(1)).is_err(), "byte {at}");
        }
    }

    #[test]
    fn the_right_pin_opens_it_and_only_on_that_chip() {
        let key: Vec<u8> = (0..64).collect();
        let blob = wrap(b"123456", &key, [7; SALT], COST, &Fake(1)).unwrap();
        assert_eq!(unwrap(b"123456", &blob, &Fake(1)).unwrap(), key);
        assert!(matches!(unwrap(b"123457", &blob, &Fake(1)), Err(Error::WrongPin)));
        assert!(matches!(unwrap(b"123456", &blob, &Fake(2)), Err(Error::WrongPin)));
        assert!(matches!(unwrap(b"123456", &blob, &Dead), Err(Error::Chip(_))));
        assert_eq!(cost(&blob).unwrap(), COST);
        assert!(!blob.windows(8).any(|w| key.windows(8).any(|k| k == w)), "key visible in the blob");
    }

    #[test]
    fn without_a_hardware_key_the_pin_alone_wraps_it() {
        let cost = Cost { m_kib: 64, ..soft_cost(0) };
        assert_eq!((soft_cost(4 << 20).m_kib, soft_cost(4 << 20).t, soft_cost(4 << 20).rounds), (128 << 10, 3, 0));
        let key: Vec<u8> = (100..164).collect();
        let blob = wrap(b"24680135", &key, [9; SALT], cost, &NoChip).unwrap();
        assert_eq!(unwrap(b"24680135", &blob, &NoChip).unwrap(), key);
        assert!(matches!(unwrap(b"24680136", &blob, &NoChip), Err(Error::WrongPin)));
        assert!(!blob.windows(8).any(|w| key.windows(8).any(|k| k == w)), "key visible in the blob");
        // A blob that asks for chip rounds is not opened where there is no chip.
        let chipped = wrap(b"1", &key, [9; SALT], COST, &Fake(1)).unwrap();
        assert!(matches!(unwrap(b"1", &chipped, &NoChip), Err(Error::Chip(_))));
    }

    #[test]
    fn cost_follows_the_phone() {
        assert_eq!(memory_for(4 << 20), 128 << 10);
        assert_eq!(memory_for(1 << 20), 64 << 10);
        assert_eq!(memory_for(0), 16 << 10);
        let c = calibrate(&Fake(1), 4 << 20, 50).unwrap();
        assert!(c.rounds >= 1024 && c.rounds <= MAX_ROUNDS);
        assert!(calibrate(&Dead, 4 << 20, 50).is_err());
    }

    #[test]
    fn broken_blobs_are_errors_not_panics() {
        let blob = wrap(b"1", &[1; 32], [0; SALT], COST, &Fake(1)).unwrap();
        for n in 0..blob.len() {
            assert!(unwrap(b"1", &blob[..n], &Fake(1)).is_err());
        }
        let mut huge = blob.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(matches!(unwrap(b"1", &huge, &Fake(1)), Err(Error::Broken(_))));
        let mut flipped = blob.clone();
        flipped[30] ^= 1; // salt
        assert!(matches!(unwrap(b"1", &flipped, &Fake(1)), Err(Error::WrongPin)));
        let mut unknown = wrap(b"1", &[1; 32], [0; SALT], COST, &Fake(1)).unwrap();
        unknown[4] = 3;
        assert!(matches!(unwrap(b"1", &unknown, &Fake(1)), Err(Error::Broken(_))));
        let mut long = blob;
        long.extend_from_slice(&[0; MAX_KEY]);
        assert!(unwrap(b"1", &long, &Fake(1)).is_err());
        assert!(wrap(b"1", &[], [0; SALT], COST, &Fake(1)).is_err());
        assert!(wrap(b"1", &[0; 65], [0; SALT], COST, &Fake(1)).is_err());
    }
}
