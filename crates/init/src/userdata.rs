//! Lumen's userdata (D50, D51, D52): a header in the first MiB, ext4 over the rest, mounted at /data.
//!
//! The encryption layer (D52), chosen once at the first format:
//! - dm-crypt (AES-256-XTS) over the whole payload, when a self-test proves the kernel's dm-crypt writes standard
//!   ciphertext under Lumen's key at the right place.
//! - Otherwise fscrypt: system state under the device key in /data/system, after the same kind of self-test.
//!
//! The header and its copy:
//! - Two copies, at bytes 0 and 4096, so one torn write leaves the other.
//! - Each holds the data key, wrapped by a [`KeyGuard`]: under the PIN and the chip's key where the phone has one
//!   (D58), under the PIN alone where it has none (D56); never as it is once a PIN is chosen. (The TEE keystore
//!   guards, D51 (3), come with a phone to prove them on.)
//! - The header is read as foreign bytes: another boot, or anyone with the chip, may have written them.
//!
//! What a boot does:
//! - No header (a fresh install, or a factory reset that erased it): a new random key, a new header, a new
//!   filesystem.
//! - A header that is present but broken, or that asks for a guard this phone does not have: nothing is mounted
//!   and it is logged. Lost data is never re-formatted silently.
//! - A header whose format never finished (the FORMATTED flag is clear): the format is redone.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;

use crate::diskcrypt;

pub const HEADER: usize = 512;
const MAGIC: &[u8; 8] = b"LUMENUD\0";
const VERSION: u16 = 1;
const COPIES: [u64; 2] = [0, 4096];
/// Where the encrypted part starts: the first MiB is the header's.
pub const PAYLOAD_START: u64 = 1 << 20;
/// AES-256-XTS: two 256-bit keys.
pub const KEY: usize = 64;
const MAX_BLOB: usize = 384;
const CIPHER_AES_XTS: u16 = 1;
const FLAG_FORMATTED: u16 = 1;
pub const PART: &str = "/dev/block/by-name/userdata";
const MAP: &str = "userdata";
/// The node the maps are built on (D53).
const BACKING: &str = "/dev/block/vold/userdata";
const MOUNT: &str = "/data";

/// Who keeps the data key.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Guard {
    /// No hardware keystore: the key is stored as it is (a wipe of the header still erases everything).
    None = 0,
    /// Wrapped by a key that never leaves the TEE (Keymaster/KeyMint).
    Keymaster = 1,
    /// Wrapped under the PIN, stretched through the SoC's own key engine (no TEE, D58; `pinkey`).
    Chip = 2,
    /// Wrapped under the PIN alone (Argon2id): the floor on a phone with no hardware key Lumen can use yet (D56).
    Pin = 3,
}

/// Which kernel layer encrypts (D52), chosen by a self-test at the first format.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layer {
    /// Whole partition through dm-crypt (AES-256-XTS).
    DmCrypt = 1,
    /// ext4 over a plain linear map, fscrypt on its directories.
    Fscrypt = 2,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Header {
    pub guard: Guard,
    pub layer: Layer,
    pub formatted: bool,
    pub payload_len: u64,
    pub blob: Vec<u8>,
    /// Wrong PINs since the last right one (D61), counted before each check so a power cut does not skip one.
    pub wrong: u16,
}

/// What the start of the partition holds.
#[derive(Debug, PartialEq)]
pub enum Found {
    Empty,
    Lumen(Header),
    Broken(String),
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// One header copy. `device_len` is the partition's size from the kernel.
pub fn parse(b: &[u8], device_len: u64) -> Result<Header, String> {
    if b.get(..8) != Some(MAGIC.as_slice()) {
        return Err("no magic".into());
    }
    let sum = b.get(HEADER - 4..HEADER).ok_or("short")?;
    let body = b.get(..HEADER - 4).ok_or("short")?;
    if ext4fmt::crc32c(!0, body).to_le_bytes() != sum {
        return Err("checksum".into());
    }
    let field = |at| u16_at(b, at).ok_or("short");
    if field(8)? != VERSION {
        return Err(format!("version {}", field(8)?));
    }
    if field(10)? != CIPHER_AES_XTS {
        return Err(format!("cipher {}", field(10)?));
    }
    let guard = match field(12)? {
        0 => Guard::None,
        1 => Guard::Keymaster,
        2 => Guard::Chip,
        3 => Guard::Pin,
        g => return Err(format!("key guard {g}")),
    };
    let flags = field(14)?;
    let layer = match field(18)? {
        1 => Layer::DmCrypt,
        2 => Layer::Fscrypt,
        l => return Err(format!("layer {l}")),
    };
    let blob_len = usize::from(field(16)?);
    if blob_len > MAX_BLOB {
        return Err(format!("key blob {blob_len} bytes"));
    }
    let start = u64_at(b, 24).ok_or("short")?;
    let payload_len = u64_at(b, 32).ok_or("short")?;
    if start != PAYLOAD_START
        || payload_len == 0
        || !payload_len.is_multiple_of(ext4fmt::BLOCK)
        || start.checked_add(payload_len).is_none_or(|end| end > device_len)
    {
        return Err(format!("payload {start}+{payload_len} on a {device_len}-byte partition"));
    }
    let blob = b.get(64..64 + blob_len).ok_or("short")?.to_vec();
    let wrong = field(20)?;
    Ok(Header { guard, layer, formatted: flags & FLAG_FORMATTED != 0, payload_len, blob, wrong })
}

pub fn encode(h: &Header) -> [u8; HEADER] {
    let mut b = [0u8; HEADER];
    b[..8].copy_from_slice(MAGIC);
    let flags = if h.formatted { FLAG_FORMATTED } else { 0 };
    let blob_len = h.blob.len().min(MAX_BLOB);
    for (at, v) in [
        (8, VERSION),
        (10, CIPHER_AES_XTS),
        (12, h.guard as u16),
        (14, flags),
        (16, blob_len as u16),
        (18, h.layer as u16),
        (20, h.wrong),
    ] {
        // Places inside the 512 bytes by construction; a place that were not is left out, never a panic.
        if let Some(to) = b.get_mut(at..at + 2) {
            to.copy_from_slice(&v.to_le_bytes());
        }
    }
    b[24..32].copy_from_slice(&PAYLOAD_START.to_le_bytes());
    b[32..40].copy_from_slice(&h.payload_len.to_le_bytes());
    if let (Some(to), Some(from)) = (b.get_mut(64..64 + blob_len), h.blob.get(..blob_len)) {
        to.copy_from_slice(from);
    }
    let sum = ext4fmt::crc32c(!0, &b[..HEADER - 4]);
    b[HEADER - 4..].copy_from_slice(&sum.to_le_bytes());
    b
}

/// The header's two copies in what was read of the partition's start.
fn copies_of(head: &[u8]) -> io::Result<[&[u8]; 2]> {
    let second = usize::try_from(COPIES[1]).ok().and_then(|at| head.get(at..));
    match (head.get(..HEADER), second) {
        (Some(a), Some(b)) => Ok([a, b]),
        _ => Err(io::Error::other("the partition's start was not read whole")),
    }
}

/// Reads both copies: a valid one wins; magic without a valid copy is broken; no magic at all is empty.
pub fn find(copies: [&[u8]; 2], device_len: u64) -> Found {
    let mut why = Vec::new();
    for c in copies {
        match parse(c, device_len) {
            Ok(h) => return Found::Lumen(h),
            Err(e) if e != "no magic" => why.push(e),
            Err(_) => {}
        }
    }
    if why.is_empty() { Found::Empty } else { Found::Broken(why.join(", ")) }
}

/// Keeps the data key: wraps it for the header, unwraps it at boot.
pub trait KeyGuard {
    fn kind(&self) -> Guard;
    fn wrap(&self, key: &[u8; KEY]) -> io::Result<Vec<u8>>;
    fn unwrap(&self, blob: &[u8]) -> io::Result<[u8; KEY]>;
    /// True when the guard's own hardware limits PIN guesses (a TEE's Gatekeeper, a secure chip's Weaver): the
    /// header's count (D61) is then not used. Software and chip-key guards leave it to the header.
    fn limits_guesses(&self) -> bool {
        false
    }
}

/// D61: after [`WAIT_AFTER`] wrong PINs each try waits, doubling from 30 s; the [`WIPE_AT`]th wrong PIN erases the
/// key. Only for guards without a hardware limit. A reboot restarts a wait from its full length, never shortens it.
pub const WAIT_AFTER: u16 = 5;
pub const WIPE_AT: u16 = 20;

/// Seconds to wait before the next try after `wrong` wrong PINs.
pub fn wait_secs(wrong: u16) -> u64 {
    if wrong < WAIT_AFTER { 0 } else { 30u64 << u32::from(wrong - WAIT_AFTER).min(20) }
}

/// The error a check returns when the wrong PIN reached [`WIPE_AT`] and the key was erased.
#[derive(Debug)]
pub struct Erased;

impl std::fmt::Display for Erased {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{WIPE_AT} wrong PINs: the data key was erased")
    }
}

impl std::error::Error for Erased {}

pub fn is_erased(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|r| r.is::<Erased>())
}

/// No guard: the key as it is. Only for the moment between a new disk and the owner choosing a PIN (the boot asks
/// before /data is used, D60), and for reading a header from before D60.
pub struct NoGuard;

impl KeyGuard for NoGuard {
    fn kind(&self) -> Guard {
        Guard::None
    }
    fn wrap(&self, key: &[u8; KEY]) -> io::Result<Vec<u8>> {
        Ok(key.to_vec())
    }
    fn unwrap(&self, blob: &[u8]) -> io::Result<[u8; KEY]> {
        blob.try_into().map_err(|_| io::Error::other(format!("key of {} bytes", blob.len())))
    }
}

/// No TEE, but a chip key (D58): the key is wrapped under the PIN, each guess paying Argon2id on 1/16 of RAM and
/// about a second of serial rounds through this phone's own key engine.
pub struct ChipGuard<'a> {
    pub pin: &'a [u8],
    pub chip: &'a dyn pinkey::Chip,
    /// RAM, for the Argon2id memory size chosen at wrap time (stored in the blob, so unwrap needs none).
    pub ram_kib: u64,
    /// Wall time each guess spends in the chip chain, measured at wrap time ([`CHAIN_MS`] on a phone).
    pub chain_ms: u32,
}

/// No hardware key (D56): the key is wrapped under the PIN alone, each guess paying Argon2id (3 passes over 1/16
/// of RAM). A copied disk can be guessed on other computers: the PIN's length is the whole defence, and the PIN
/// screen says so.
pub struct PinGuard<'a> {
    pub pin: &'a [u8],
    pub ram_kib: u64,
}

impl KeyGuard for PinGuard<'_> {
    fn kind(&self) -> Guard {
        Guard::Pin
    }
    fn wrap(&self, key: &[u8; KEY]) -> io::Result<Vec<u8>> {
        let mut salt = [0u8; pinkey::SALT];
        lsys::random(&mut salt)?;
        pinkey::wrap(self.pin, key, salt, pinkey::soft_cost(self.ram_kib), &pinkey::NoChip)
            .map_err(|e| other(e.to_string()))
    }
    fn unwrap(&self, blob: &[u8]) -> io::Result<[u8; KEY]> {
        unwrapped(pinkey::unwrap(self.pin, blob, &pinkey::NoChip))
    }
}

/// `key` wrapped by `guard`, and proven to open again before any header gives up the wrap it had: a wrap that
/// does not open would be the data lost.
fn wrap_proven(guard: &dyn KeyGuard, key: &[u8; KEY]) -> io::Result<Vec<u8>> {
    let blob = guard.wrap(key)?;
    let mut again = guard.unwrap(&blob)?;
    let same = again == *key;
    lsys::wipe(&mut again);
    if !same {
        return Err(other("the new key wrap does not open to the key".into()));
    }
    Ok(blob)
}

/// AUDIT S13: a key still wrapped in an older `pinkey` format is wrapped again in the current one, by the same
/// guard, now that the PIN has opened it. True when the header was written.
fn renew(part: &File, h: &mut Header, key: &[u8; KEY], guard: &dyn KeyGuard) -> io::Result<bool> {
    if !matches!(h.guard, Guard::Chip | Guard::Pin) || h.guard != guard.kind() || !pinkey::outdated(&h.blob) {
        return Ok(false);
    }
    let old = std::mem::replace(&mut h.blob, wrap_proven(guard, key)?);
    if let Err(e) = write_header(part, h) {
        h.blob = old;
        return Err(e);
    }
    Ok(true)
}

/// A `pinkey` answer as a guard's: a wrong PIN is `PermissionDenied`.
fn unwrapped(r: Result<Vec<u8>, pinkey::Error>) -> io::Result<[u8; KEY]> {
    match r {
        Ok(mut k) => {
            let key = <[u8; KEY]>::try_from(k.as_slice()).map_err(|_| other(format!("key of {} bytes", k.len())));
            lsys::wipe(&mut k);
            key
        }
        Err(pinkey::Error::WrongPin) => Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong PIN")),
        Err(e) => Err(other(e.to_string())),
    }
}

/// What each guess spends in the chip chain on a phone.
pub const CHAIN_MS: u32 = 1000;

impl KeyGuard for ChipGuard<'_> {
    fn kind(&self) -> Guard {
        Guard::Chip
    }
    fn wrap(&self, key: &[u8; KEY]) -> io::Result<Vec<u8>> {
        let mut salt = [0u8; pinkey::SALT];
        lsys::random(&mut salt)?;
        let cost = pinkey::calibrate(self.chip, self.ram_kib, self.chain_ms).map_err(|e| other(e.to_string()))?;
        pinkey::wrap(self.pin, key, salt, cost, self.chip).map_err(|e| other(e.to_string()))
    }
    fn unwrap(&self, blob: &[u8]) -> io::Result<[u8; KEY]> {
        unwrapped(pinkey::unwrap(self.pin, blob, self.chip))
    }
}

/// The dm-crypt table line for the payload of `dev` (a path or major:minor) under `key_hex`, the first sector's IV
/// being `iv_offset`.
pub fn crypt_line(key_hex: &str, iv_offset: u64, dev: &str) -> String {
    format!("aes-xts-plain64 {key_hex} {iv_offset} {dev} {} 1 allow_discards", PAYLOAD_START / 512)
}

/// The table line under Lumen's key. Holds the key: wipe it after use.
pub fn crypt_params(key: &[u8; KEY], dev: &str) -> String {
    let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
    crypt_line(&hex, 0, dev)
}

fn other(m: String) -> io::Error {
    io::Error::other(m)
}

fn write_header(part: &File, h: &Header) -> io::Result<()> {
    let b = encode(h);
    // The copy first: a torn write of the main one then leaves a whole copy.
    for at in COPIES.iter().rev() {
        part.write_all_at(&b, *at)?;
        part.sync_all()?;
    }
    Ok(())
}

/// A PIN check under D61's count: counted before the check, reset by the right PIN, the key erased at the
/// [`WIPE_AT`]th wrong one.
fn counted_unwrap(part: &File, h: &mut Header, guard: &dyn KeyGuard, size: u64) -> io::Result<[u8; KEY]> {
    h.wrong = h.wrong.saturating_add(1);
    write_header(part, h)?;
    match guard.unwrap(&h.blob) {
        Ok(key) => {
            h.wrong = 0;
            write_header(part, h)?;
            Ok(key)
        }
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            if h.wrong >= WIPE_AT {
                erase(part, size)?;
                return Err(io::Error::other(Erased));
            }
            Err(e)
        }
        Err(e) => {
            // Not a wrong PIN (the chip did not answer): not counted.
            h.wrong = h.wrong.saturating_sub(1);
            write_header(part, h)?;
            Err(e)
        }
    }
}

/// Erases the header copies (the wrapped key) and discards the payload: nothing on the partition can be read again,
/// and the next boot finds an empty partition (a new key, a new PIN).
pub fn erase(part: &File, size: u64) -> io::Result<()> {
    let zeros = vec![0u8; COPIES[1] as usize + HEADER];
    part.write_all_at(&zeros, 0)?;
    part.sync_all()?;
    // Lumen's programs, where they lie behind the data (D107), are not data: they stay.
    let _ = discard(part, crate::storage::data_end(size).saturating_sub(PAYLOAD_START));
    Ok(())
}

/// Tells the flash every payload block is free (old data unreadable from the chip's view, faster writes).
fn discard(part: &File, len: u64) -> io::Result<()> {
    const BLKDISCARD: u64 = 0x1277;
    let mut range = [PAYLOAD_START, len];
    // SAFETY: BLKDISCARD reads a u64[2] (start, length) from the pointer.
    unsafe { lsys::ioctl_ptr(part.as_raw_fd(), BLKDISCARD, range.as_mut_ptr()) }.map(|_| ())
}

const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_NOATIME: u64 = 1024;
/// System state's directory: under the device key when fscrypt is the layer (D52).
const SYSTEM_DIR: &str = "/data/system";

fn new_params(bytes: u64) -> io::Result<ext4fmt::Params<'static>> {
    let mut seed = [0u8; 32];
    lsys::random(&mut seed)?;
    let (mut uuid, mut hash_seed) = ([0u8; 16], [0u8; 16]);
    uuid.copy_from_slice(&seed[..16]);
    hash_seed.copy_from_slice(&seed[16..]);
    uuid[6] = (uuid[6] & 0x0F) | 0x40;
    uuid[8] = (uuid[8] & 0x3F) | 0x80;
    let time = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
    Ok(ext4fmt::Params { bytes, uuid, hash_seed, time, label: "userdata", reserved_gid: 0, zero_inode_tables: false })
}

/// RAM in KiB (MemTotal), 0 when unreadable (the smallest Argon2id size is then used).
fn ram_kib() -> u64 {
    fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            m.lines().find_map(|l| l.strip_prefix("MemTotal:")?.trim().strip_suffix("kB")?.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// What the boot must ask the owner before /data opens (D59, D60).
/// Wraps the open key again under `new` (D69); the header keeps the old blob when that fails.
fn rewrap(
    part: &File,
    header: &mut Header,
    key: &[u8; KEY],
    chip: Option<&pinkey::Hacc>,
    new: &[u8],
) -> io::Result<()> {
    if !matches!(header.guard, Guard::Chip | Guard::Pin) {
        return Err(other("the key is not kept under a PIN".into()));
    }
    // The strongest guard this phone has now (a phone that gained its chip key moves up with the change).
    let (chipped, soft);
    let g: &dyn KeyGuard = match chip {
        Some(chip) => {
            chipped = ChipGuard { pin: new, chip, ram_kib: ram_kib(), chain_ms: CHAIN_MS };
            &chipped
        }
        None => {
            soft = PinGuard { pin: new, ram_kib: ram_kib() };
            &soft
        }
    };
    let old = (std::mem::take(&mut header.blob), header.guard);
    match wrap_proven(g, key).and_then(|blob| {
        header.blob = blob;
        header.guard = g.kind();
        write_header(part, header)
    }) {
        Ok(()) => Ok(()),
        Err(e) => {
            (header.blob, header.guard) = old;
            Err(e)
        }
    }
}

/// What a PIN check after boot found (D84, D87).
#[derive(Debug, PartialEq)]
pub enum Checked {
    Right,
    /// Wrong: wrong PINs since the last right one.
    Wrong(u16),
}

/// Checks `pin` against the key on the partition with the boot guard and D61's count (the last allowed wrong PIN
/// erases the key: an [`Erased`] error); with `new`, keeps the key under it (D69). /data stays as it is.
pub fn check_pin(pin: &[u8], new: Option<&[u8]>) -> io::Result<Checked> {
    not_in_try_mode()?;
    let chip = pinkey::Hacc::open();
    let mut part = File::options().read(true).write(true).open(PART)?;
    let size = part.seek(SeekFrom::End(0))?;
    let mut head = vec![0u8; COPIES[1] as usize + HEADER];
    part.seek(SeekFrom::Start(0))?;
    part.read_exact(&mut head)?;
    let mut h = match find(copies_of(&head)?, size) {
        Found::Lumen(h) if matches!(h.guard, Guard::Chip | Guard::Pin) => h,
        _ => return Err(other("the key is not kept under a PIN".into())),
    };
    // The guard the header names: the chip's where the key is under it, the PIN alone otherwise.
    let (chipped, soft);
    let guard: &dyn KeyGuard = match (h.guard, &chip) {
        (Guard::Chip, Ok(chip)) => {
            chipped = ChipGuard { pin, chip, ram_kib: ram_kib(), chain_ms: CHAIN_MS };
            &chipped
        }
        (Guard::Chip, Err(e)) => return Err(other(format!("the chip key engine: {e}"))),
        _ => {
            soft = PinGuard { pin, ram_kib: ram_kib() };
            &soft
        }
    };
    let mut key = match counted_unwrap(&part, &mut h, guard, size) {
        Ok(k) => k,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Ok(Checked::Wrong(h.wrong)),
        Err(e) => return Err(e),
    };
    let r = new.map_or(Ok(()), |n| rewrap(&part, &mut h, &key, chip.as_ref().ok(), n));
    lsys::wipe(&mut key);
    r.map(|()| Checked::Right)
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ask {
    /// Nothing: the header is for [`mount_data`] to report (broken, or kept by a guard this phone lacks).
    Nothing,
    /// The key is under a PIN: ask for it; `wrong` PINs were given since the last right one.
    Pin { wrong: u16 },
    /// The phone can keep the key under a PIN and it is not yet (a new disk, or one from before D60): choose one.
    NewPin,
}

/// A debug phone that runs without a PIN: only a dev image can be told so (`pin=off` in its settings, which
/// `xtask` writes when the developer's private file `.private/no-pin` exists). Such an image has an open root
/// bridge on USB anyway, so its data was never protected from whoever holds the phone; without a PIN it starts
/// and joins its network by itself, for debugging with no cable. A release image never reads the switch. A
/// later image without the switch asks to choose a PIN again and moves the key under it.
static NO_PIN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_no_pin(asked: bool) {
    NO_PIN.store(asked && cfg!(feature = "dev"), std::sync::atomic::Ordering::SeqCst);
}

fn no_pin() -> bool {
    NO_PIN.load(std::sync::atomic::Ordering::SeqCst)
}

/// The gate in front of every path to the data partition: in try mode (D102) it holds another system's data and
/// is not opened, not even to read its header (a partition without Lumen's header is otherwise formatted).
fn not_in_try_mode() -> io::Result<()> {
    if crate::try_mode() { Err(other("try mode: the data partition is not touched".into())) } else { Ok(()) }
}

/// Try mode's /data: memory, a quarter of it at most, gone at the restart.
pub fn memory_data() -> io::Result<String> {
    fs::create_dir_all(MOUNT)?;
    lsys::mount_fs("tmpfs", MOUNT, "tmpfs", MS_NOSUID | MS_NODEV | MS_NOATIME, "mode=0771,size=25%")?;
    Ok(format!("try mode: {MOUNT} in memory (nothing is kept); the phone's data partition is not opened"))
}

/// Reads the header and what this phone has, and says what to ask.
/// The mark that this phone's owner chose its first PIN and has not finished the first-start screens (D106). On
/// the data partition (it goes with the data when that is erased), root's: the shell asks init about it.
const FIRST_START: &str = "/data/lumen/first-start";

/// The owner just chose the PIN of a new data partition.
pub fn mark_first_start() {
    let _ = std::fs::create_dir_all("/data/lumen");
    if let Err(e) = std::fs::write(FIRST_START, b"") {
        crate::log(&format!("first start: {FIRST_START}: {e}"));
    }
}

pub fn first_start() -> bool {
    std::path::Path::new(FIRST_START).exists()
}

pub fn welcomed() {
    let _ = std::fs::remove_file(FIRST_START);
}

/// What the data partition's start holds, and the partition's size. Reads only.
pub fn look() -> io::Result<(Found, u64)> {
    let mut part = File::open(PART)?;
    let size = part.seek(SeekFrom::End(0))?;
    let mut head = vec![0u8; COPIES[1] as usize + HEADER];
    part.seek(SeekFrom::Start(0))?;
    part.read_exact(&mut head)?;
    Ok((find(copies_of(&head)?, size), size))
}

pub fn ask() -> io::Result<Ask> {
    not_in_try_mode()?;
    let chip = pinkey::Hacc::open().is_ok();
    Ok(match look()?.0 {
        Found::Lumen(h) if h.guard == Guard::Chip && !chip => Ask::Nothing,
        Found::Lumen(h) if matches!(h.guard, Guard::Chip | Guard::Pin) => Ask::Pin { wrong: h.wrong },
        // A debug phone set to run without a PIN: none is asked for and none is chosen.
        Found::Lumen(h) if h.guard == Guard::None && no_pin() => Ask::Nothing,
        Found::Empty if no_pin() => Ask::Nothing,
        Found::Lumen(h) if h.guard == Guard::None => Ask::NewPin,
        Found::Empty => Ask::NewPin,
        _ => Ask::Nothing,
    })
}

/// What a PIN guess costs an attacker, and whether guessing needs this phone. With the chip key: the chain's
/// time, which only this phone can run. Without (D56): what a rack of graphics cards is assumed to manage against
/// the Argon2id stretch on a copy of the storage ([`pinkey::SOFT_ATTACK_PER_S`]).
pub fn guess_seconds() -> (f64, bool) {
    if pinkey::Hacc::open().is_ok() {
        (f64::from(CHAIN_MS) / 1000.0, true)
    } else {
        (1.0 / pinkey::SOFT_ATTACK_PER_S, false)
    }
}

/// Maps, formats when needed and mounts userdata at /data. Returns the line to log. `pin`: the PIN the owner
/// entered (S1 step 4); with it and a chip key the data key is kept by [`ChipGuard`]. A wrong PIN is an error of
/// kind PermissionDenied, before anything is mapped. `new_pin` (D69): once `pin` opened the key, the same key is
/// wrapped again under it (no data lost); if that fails the old PIN stays and the line says so.
pub fn mount_data(pin: Option<&[u8]>, new_pin: Option<&[u8]>) -> io::Result<String> {
    not_in_try_mode()?;
    let t0 = lsys::now_ns();
    // The Keymaster guard comes with the TEE client (A2 step 3); the chip guard where the SoC's key engine answers.
    let chip = pinkey::Hacc::open().ok();
    let chip_guard = match (pin, &chip) {
        (Some(pin), Some(chip)) => Some(ChipGuard { pin, chip, ram_kib: ram_kib(), chain_ms: CHAIN_MS }),
        _ => None,
    };
    // D56: with no chip key the PIN alone wraps the key; the key is kept as it is only until a PIN is chosen.
    let pin_guard = pin.map(|pin| PinGuard { pin, ram_kib: ram_kib() });
    let guard: &dyn KeyGuard = match (&chip_guard, &pin_guard) {
        (Some(g), _) => g,
        (None, Some(g)) => g,
        (None, None) => &NoGuard,
    };
    let mut part = File::options().read(true).write(true).open(PART)?;
    let size = part.seek(SeekFrom::End(0))?;
    let mut head = vec![0u8; COPIES[1] as usize + HEADER];
    part.seek(SeekFrom::Start(0))?;
    part.read_exact(&mut head)?;
    let copies = copies_of(&head)?;
    // D53: the device the maps sit on, by a node in vold's directory (AOSP's convention for volumes it maps; some
    // vendor kernels route dm-crypt by that path, and the self-test below proves what they do with it).
    let (major, minor) = dm::device_of(PART)?;
    if dm::device_of(BACKING).ok() != Some((major, minor)) {
        fs::create_dir_all("/dev/block/vold")?;
        let _ = fs::remove_file(BACKING);
        lsys::make_node(BACKING, lsys::S_IFBLK, 0o600, major, minor)?;
    }
    let dev = BACKING;
    let mut notes = Vec::new();
    let (mut header, mut key) = match find(copies, size) {
        Found::Broken(why) => return Err(other(format!("header broken ({why}): not mounted, not formatted"))),
        Found::Lumen(h) if h.guard == Guard::Chip && chip_guard.is_none() => {
            let why = if chip.is_none() { "the chip key engine is not here" } else { "no PIN entered yet" };
            return Err(other(format!("key kept under the PIN and the chip key, {why}: not mounted")));
        }
        // D60: a key kept by no guard, on a phone that can keep it under the PIN: the same key, rewrapped (no format,
        // no data lost). Anyone who copied the old header still holds the key; a fresh key needs a reset.
        Found::Lumen(h) if h.guard == Guard::Pin && pin_guard.is_none() => {
            return Err(other("key kept under the PIN, no PIN entered yet: not mounted".into()));
        }
        Found::Lumen(mut h) if h.guard == Guard::None && guard.kind() != Guard::None => {
            let key = NoGuard.unwrap(&h.blob)?;
            h.blob = wrap_proven(guard, &key)?;
            h.guard = guard.kind();
            write_header(&part, &h)?;
            notes.push("key moved under the PIN (D60)".into());
            (h, key)
        }
        // A key under the PIN alone on a phone whose chip key now answers: opened as it was kept (counted, D61),
        // then moved under the chip key too.
        Found::Lumen(mut h) if h.guard == Guard::Pin && guard.kind() == Guard::Chip => {
            let soft = pin_guard.as_ref().ok_or_else(|| other("no PIN entered".into()))?;
            let key = counted_unwrap(&part, &mut h, soft, size)?;
            h.blob = wrap_proven(guard, &key)?;
            h.guard = Guard::Chip;
            write_header(&part, &h)?;
            notes.push("key moved under the chip key (D58)".into());
            (h, key)
        }
        Found::Lumen(h) if h.guard != guard.kind() => {
            return Err(other(format!("key kept by {:?}, this phone has {:?}: not mounted", h.guard, guard.kind())));
        }
        Found::Lumen(h) if guard.kind() == Guard::None || guard.limits_guesses() => {
            let key = guard.unwrap(&h.blob)?;
            (h, key)
        }
        Found::Lumen(mut h) => {
            let key = counted_unwrap(&part, &mut h, guard, size)?;
            (h, key)
        }
        Found::Empty => {
            let mut key = [0u8; KEY];
            lsys::random(&mut key)?;
            // D107: on a phone with no other place for Lumen's programs the data ends before their reserve.
            let end = crate::storage::data_end(size);
            if end != size {
                notes.push(format!("the last {} MiB kept for Lumen's programs (D107)", (size - end) >> 20));
            }
            let payload_len = (end.saturating_sub(PAYLOAD_START)) / ext4fmt::BLOCK * ext4fmt::BLOCK;
            // D52: dm-crypt only when it provably writes standard ciphertext under our key at the right place.
            let layer = match diskcrypt::dm_crypt_check(dev, PART) {
                Ok(()) => Layer::DmCrypt,
                Err(why) => {
                    notes.push(format!("dm-crypt failed its self-test ({why})"));
                    Layer::Fscrypt
                }
            };
            let h =
                Header { guard: guard.kind(), layer, formatted: false, payload_len, blob: guard.wrap(&key)?, wrong: 0 };
            write_header(&part, &h)?;
            let t = lsys::now_ns();
            match discard(&part, payload_len) {
                Ok(()) => notes.push(format!("discarded in {:.0} ms", lsys::ms(lsys::now_ns() - t))),
                Err(e) => notes.push(format!("discard: {e}")),
            }
            notes.push("new key".into());
            (h, key)
        }
    };
    match renew(&part, &mut header, &key, guard) {
        Ok(true) => notes.push("key wrap renewed (pinkey v2)".into()),
        Ok(false) => {}
        Err(e) => notes.push(format!("key wrap not renewed: {e}")),
    }
    if let Some(new) = new_pin {
        match rewrap(&part, &mut header, &key, chip.as_ref(), new) {
            Ok(()) => notes.push("PIN changed (D69)".into()),
            Err(e) => notes.push(format!("PIN not changed: {e}")),
        }
    }
    // A debug phone set to run without a PIN ([`no_pin`]): the key, just opened with the right PIN, is kept as
    // it is from now on, so the phone starts by itself.
    if no_pin() && header.guard != Guard::None {
        let old = (std::mem::replace(&mut header.blob, key.to_vec()), header.guard, header.wrong);
        (header.guard, header.wrong) = (Guard::None, 0);
        match write_header(&part, &header) {
            Ok(()) => notes.push("DEBUG PHONE: the data key is now kept WITHOUT a PIN (pin=off)".into()),
            Err(e) => {
                (header.blob, header.guard, header.wrong) = old;
                notes.push(format!("pin=off: the key stays under the PIN: {e}"));
            }
        }
    }
    let result = map_and_mount(&part, &mut header, &key, dev, &mut notes);
    lsys::wipe(&mut key);
    result.map_err(|e| if notes.is_empty() { e } else { other(format!("{e} ({})", notes.join(", "))) })?;
    let bound = match guard.kind() {
        Guard::None => "KEY NOT WRAPPED: no PIN chosen yet",
        Guard::Keymaster => "key bound to the TEE",
        Guard::Chip => "key under the PIN and the chip key",
        Guard::Pin => "key under the PIN alone: no hardware key on this phone",
    };
    let layer = match header.layer {
        Layer::DmCrypt => "dm-crypt aes-xts-plain64".to_string(),
        Layer::Fscrypt => format!("fscrypt aes-256-xts on {SYSTEM_DIR}"),
    };
    Ok(format!(
        "userdata {} MiB {layer} ({bound}) ext4 -> {MOUNT}{}{} ({:.0} ms)",
        header.payload_len >> 20,
        if notes.is_empty() { "" } else { ", " },
        notes.join(", "),
        lsys::ms(lsys::now_ns() - t0)
    ))
}

fn map_and_mount(
    part: &File,
    header: &mut Header,
    key: &[u8; KEY],
    dev: &str,
    notes: &mut Vec<String>,
) -> io::Result<()> {
    let control = dm::Control::open()?;
    let (kind, params) = match header.layer {
        Layer::DmCrypt => ("crypt", crypt_params(key, dev)),
        Layer::Fscrypt => ("linear", format!("{dev} {}", PAYLOAD_START / 512)),
    };
    let mut table = [dm::Target { sectors: header.payload_len / 512, kind, params }];
    let mapped = match control.status(MAP)? {
        Some(d) => Ok(d),
        None => control.create(MAP, &table, false),
    };
    // SAFETY: zeros are valid UTF-8, and the string is not read again.
    lsys::wipe(unsafe { table[0].params.as_bytes_mut() });
    let (major, minor) = mapped.map_err(|e| other(format!("dm {kind}: {e}")))?;
    let node = "/dev/block/mapper/userdata";
    let _ = fs::remove_file(node);
    lsys::make_node(node, lsys::S_IFBLK, 0o600, major, minor)?;

    let fresh = !header.formatted;
    {
        let mut inner = File::options().read(true).write(true).open(node)?;
        if fresh {
            let t = lsys::now_ns();
            let l = ext4fmt::format(&mut inner, &new_params(header.payload_len)?)?;
            inner.sync_all()?;
            notes.push(format!(
                "formatted ext4 ({} groups, {} inodes) in {:.0} ms",
                l.groups,
                l.groups * l.inodes_per_group,
                lsys::ms(lsys::now_ns() - t)
            ));
        } else {
            let mut sb = [0u8; 2048];
            inner.read_exact(&mut sb)?;
            if crate::storage::fs_type(&sb) != Some("ext4") {
                return Err(other("formatted, but no ext4 inside (wrong key?): not mounted".into()));
            }
        }
    }
    fs::create_dir_all(MOUNT)?;
    lsys::mount_fs(node, MOUNT, "ext4", MS_NOSUID | MS_NODEV | MS_NOATIME, "")?;
    if header.layer == Layer::Fscrypt
        && let Err(e) = fscrypt_system(key, node, fresh)
    {
        let _ = lsys::unmount(MOUNT);
        return Err(e);
    }
    if fresh {
        header.formatted = true;
        write_header(part, header)?;
    }
    Ok(())
}

/// The device key into the keyring, and the system directory under it: made and self-tested on a fresh
/// filesystem, checked to carry exactly Lumen's policy on every later boot.
fn fscrypt_system(key: &[u8; KEY], node: &str, fresh: bool) -> io::Result<()> {
    diskcrypt::add_key(key).map_err(|e| other(format!("fscrypt key: {e}")))?;
    let desc = diskcrypt::descriptor(key);
    let dir = std::path::Path::new(SYSTEM_DIR);
    if fresh {
        fs::create_dir(dir)?;
        fs::set_permissions(dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
        diskcrypt::set_policy(dir, &desc).map_err(|e| other(format!("fscrypt policy: {e}")))?;
        diskcrypt::fscrypt_check(dir, MOUNT, node, key)
            .map_err(|why| other(format!("fscrypt failed its self-test ({why}): no working encryption, not used")))?;
    } else if !diskcrypt::has_policy(dir, &desc).map_err(|e| other(format!("{SYSTEM_DIR}: {e}")))? {
        return Err(other(format!("{SYSTEM_DIR} is not under Lumen's fscrypt policy: not used")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Header {
        Header {
            guard: Guard::None,
            layer: Layer::Fscrypt,
            formatted: true,
            payload_len: 64 << 20,
            blob: vec![0xAB; KEY],
            wrong: 3,
        }
    }

    #[test]
    fn headers_round_trip() {
        let h = sample();
        assert_eq!(parse(&encode(&h), 65 << 20), Ok(h.clone()));
        let k =
            Header { guard: Guard::Keymaster, layer: Layer::DmCrypt, formatted: false, blob: vec![1; MAX_BLOB], ..h };
        assert_eq!(parse(&encode(&k), 65 << 20), Ok(k));
    }

    #[test]
    fn broken_headers_are_refused_not_formatted() {
        let good = encode(&sample());
        let size = 65 << 20;
        // Every single flipped byte, every truncation: an error, never a panic.
        for i in 0..HEADER {
            let mut b = good;
            b[i] ^= 0x40;
            assert!(parse(&b, size).is_err(), "byte {i}");
            assert!(parse(&good[..i], size).is_err());
        }
        broken::Rng(0x7564_6174).run(&good, 20_000, |b| {
            let _ = parse(b, size);
        });
        // A payload past the partition's end, though checksummed.
        assert!(parse(&good, 64 << 20).is_err());
        let zeros = [0u8; HEADER];
        assert_eq!(find([&zeros, &zeros], size), Found::Empty);
        assert_eq!(find([&zeros, &good], size), Found::Lumen(sample()));
        let mut torn = good;
        torn[100] ^= 1;
        assert_eq!(find([&torn, &good], size), Found::Lumen(sample()));
        assert!(matches!(find([&torn, &torn], size), Found::Broken(_)));
        assert!(matches!(find([&torn, &zeros], size), Found::Broken(_)));
    }

    #[test]
    fn the_crypt_table_names_the_payload() {
        let p = crypt_params(&[0x11; KEY], "179:37");
        assert!(p.starts_with("aes-xts-plain64 1111"));
        assert!(p.ends_with(" 0 179:37 2048 1 allow_discards"));
        assert_eq!(p.split(' ').nth(1).map(str::len), Some(KEY * 2));
    }

    struct Fake;
    impl pinkey::Chip for Fake {
        fn run(&self, b: &mut [u8; pinkey::BLOCK]) -> io::Result<()> {
            b.iter_mut().for_each(|x| *x = x.wrapping_mul(31) ^ 0x5a);
            Ok(())
        }
    }

    #[test]
    fn the_chip_guard_needs_the_pin() {
        let k: [u8; KEY] = std::array::from_fn(|i| i as u8);
        let g = ChipGuard { pin: b"2580", chip: &Fake, ram_kib: 0, chain_ms: 1 };
        let blob = g.wrap(&k).unwrap();
        assert!(blob.len() <= MAX_BLOB);
        assert_eq!(g.unwrap(&blob).unwrap(), k);
        let wrong = ChipGuard { pin: b"2581", ..g };
        assert_eq!(wrong.unwrap(&blob).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(g.unwrap(&blob[..blob.len() - 1]).is_err());
        let h = Header { guard: Guard::Chip, blob, ..sample() };
        assert_eq!(parse(&encode(&h), 1 << 30), Ok(h));
    }

    /// A guard that knows one PIN: a stand-in for the chip guard, without Argon2id's time.
    struct OnePin(bool);
    impl KeyGuard for OnePin {
        fn kind(&self) -> Guard {
            Guard::Chip
        }
        fn wrap(&self, key: &[u8; KEY]) -> io::Result<Vec<u8>> {
            Ok(key.to_vec())
        }
        fn unwrap(&self, blob: &[u8]) -> io::Result<[u8; KEY]> {
            if !self.0 {
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, "wrong PIN"));
            }
            NoGuard.unwrap(blob)
        }
    }

    #[test]
    fn with_no_chip_the_pin_alone_keeps_the_key_and_the_header_says_so() {
        let k: [u8; KEY] = std::array::from_fn(|i| (i * 3) as u8);
        let g = PinGuard { pin: b"13572468", ram_kib: 0 };
        assert_eq!(g.kind(), Guard::Pin);
        let blob = g.wrap(&k).unwrap();
        assert!(blob.len() <= MAX_BLOB);
        assert!(!blob.windows(8).any(|w| k.windows(8).any(|x| x == w)), "the key is not in the header as it is");
        assert_eq!(g.unwrap(&blob).unwrap(), k);
        let wrong = PinGuard { pin: b"13572469", ..g };
        assert_eq!(wrong.unwrap(&blob).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        let h = Header { guard: Guard::Pin, blob, ..sample() };
        assert_eq!(parse(&encode(&h), 65 << 20), Ok(h));
    }

    #[test]
    fn an_old_key_wrap_is_renewed_once_the_pin_opened_it() {
        // A `pinkey` version 1 blob (PIN 13572468, no chip rounds), as a phone set up before version 2 holds one.
        let v1 = "4c50494e014000004000000001000000000000005a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a5a\
                  5a5a5a5a6ae4cb90a4f2c24f11c8e63101f205f10ffc91df503bb5965a59e3c0132182b4b65087660de3e8b71032efa3\
                  937d89e22ac356930bf5741cecaa5dd1893b6d4c5da6e5b6c0b83d12ccd6dd1c0488c2de";
        let v1: Vec<u8> = (0..v1.len() / 2).map(|i| u8::from_str_radix(&v1[2 * i..2 * i + 2], 16).unwrap()).collect();
        let key: [u8; KEY] = std::array::from_fn(|i| i as u8 * 3 + 1);
        let guard = PinGuard { pin: b"13572468", ram_kib: 0 };
        assert!(pinkey::outdated(&v1));
        assert_eq!(guard.unwrap(&v1).unwrap(), key, "version 1 still opens");

        let path = std::env::temp_dir().join(format!("lumen-renew-{}", std::process::id()));
        let part = File::options().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        part.set_len(2 << 20).unwrap();
        let mut h = Header { guard: Guard::Pin, blob: v1.clone(), payload_len: 1 << 20, ..sample() };
        write_header(&part, &h).unwrap();
        // A guard of another kind, or another PIN, leaves the header alone.
        assert!(!renew(&part, &mut h, &key, &NoGuard).unwrap());
        assert_eq!(h.blob, v1);
        assert!(renew(&part, &mut h, &key, &guard).unwrap());
        assert!(!pinkey::outdated(&h.blob));
        let mut b = vec![0u8; COPIES[1] as usize + HEADER];
        part.read_exact_at(&mut b, 0).unwrap();
        let Found::Lumen(on_disk) = find([&b[..HEADER], &b[COPIES[1] as usize..]], 2 << 20) else { panic!() };
        assert_eq!(on_disk.blob, h.blob);
        assert_eq!(guard.unwrap(&on_disk.blob).unwrap(), key);
        let wrong = PinGuard { pin: b"13572469", ram_kib: 0 };
        assert_eq!(wrong.unwrap(&on_disk.blob).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        // Once is enough.
        assert!(!renew(&part, &mut h, &key, &guard).unwrap());
        let _ = fs::remove_file(path);
    }

    #[test]
    fn waits_double_after_five() {
        assert_eq!((0..5).map(wait_secs).sum::<u64>(), 0);
        assert_eq!(wait_secs(5), 30);
        assert_eq!(wait_secs(6), 60);
        assert_eq!(wait_secs(19), 30 << 14);
        assert!(wait_secs(u16::MAX) > 0, "no overflow");
    }

    #[test]
    fn wrong_pins_are_counted_on_disk_and_the_last_erases() {
        let dir = std::env::temp_dir().join(format!("lumen-limit-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("part");
        let size = 2 << 20;
        let part = File::options().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        part.set_len(size).unwrap();
        let read = |part: &File| {
            let mut b = vec![0u8; COPIES[1] as usize + HEADER];
            part.read_exact_at(&mut b, 0).unwrap();
            find([&b[..HEADER], &b[COPIES[1] as usize..]], size)
        };
        let key = [9u8; KEY];
        let mut h = Header { guard: Guard::Chip, wrong: 0, payload_len: 1 << 20, ..sample() };
        h.blob = key.to_vec();
        write_header(&part, &h).unwrap();
        for n in 1..WIPE_AT {
            // Each try reads the header afresh, as each boot does.
            let Found::Lumen(mut h) = read(&part) else { panic!("header lost at {n}") };
            let e = counted_unwrap(&part, &mut h, &OnePin(false), size).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
            let Found::Lumen(h) = read(&part) else { panic!() };
            assert_eq!(h.wrong, n);
        }
        let Found::Lumen(mut h) = read(&part) else { panic!() };
        assert_eq!(counted_unwrap(&part, &mut h, &OnePin(true), size).unwrap(), key);
        let Found::Lumen(h) = read(&part) else { panic!() };
        assert_eq!(h.wrong, 0, "the right PIN resets the count");
        for _ in 0..WIPE_AT {
            let Found::Lumen(mut h) = read(&part) else { panic!() };
            if let Err(e) = counted_unwrap(&part, &mut h, &OnePin(false), size)
                && is_erased(&e)
            {
                break;
            }
        }
        assert_eq!(read(&part), Found::Empty, "the key is gone");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_guard_keeps_the_key_whole() {
        let k = [7u8; KEY];
        assert_eq!(NoGuard.unwrap(&NoGuard.wrap(&k).unwrap()).unwrap(), k);
        assert!(NoGuard.unwrap(&[1, 2, 3]).is_err());
    }
}
