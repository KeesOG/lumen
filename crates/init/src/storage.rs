//! Logical partitions (Android 10+ dynamic partitions): read the LP metadata of `super`, map each partition
//! read-only with device-mapper, mount it read-only at /<name>. A phone without `super` (Android 8 and 9 layouts):
//! its plain `system`, `vendor`, `odm`, `product` partitions by name, the same way from there on. Everything comes from the phone: the metadata slot
//! from the kernel's boot slot, block devices by their partition names, each filesystem from its superblock,
//! system-as-root from the system image's own layout. A partition with dm-verity values pinned in the ramdisk
//! (`/lumen/verity`, D47) is mounted through a verity map on top of its linear one; one without is mounted as it
//! is and logged as unverified (D47 (3)).

use std::fs::{self, File};
use std::io::{self, Read, Seek};
use std::path::Path;

const MS_RDONLY: u64 = 1;
const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_BIND: u64 = 4096;

/// The filesystem type from a superblock (first 2 KiB of a partition).
pub fn fs_type(head: &[u8]) -> Option<&'static str> {
    let at = |o: usize, n: usize| head.get(o..o + n);
    if at(1024, 4) == Some(&0xe0f5_e1e2u32.to_le_bytes()) {
        return Some("erofs");
    }
    if at(1024 + 56, 2) == Some(&0xef53u16.to_le_bytes()) {
        return Some("ext4");
    }
    if at(1024, 4) == Some(&0xf2f5_2010u32.to_le_bytes()) {
        return Some("f2fs");
    }
    None
}

/// The first `n` bytes of a block device; `n` may come from the device's own bytes, so it is checked against the
/// device's size before anything is allocated.
fn read_head(path: &str, n: usize) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let size = f.seek(io::SeekFrom::End(0))?;
    if u64::try_from(n).map_or(true, |n| n > size) {
        return Err(other(format!("{path}: {n} bytes asked, the device has {size}")));
    }
    f.seek(io::SeekFrom::Start(0))?;
    let mut b = vec![0u8; n];
    f.read_exact(&mut b)?;
    Ok(b)
}

fn read_at(path: &str, at: u64, n: usize) -> io::Result<Vec<u8>> {
    let mut f = File::open(path)?;
    let size = f.seek(io::SeekFrom::End(0))?;
    let end = u64::try_from(n).ok().and_then(|n| at.checked_add(n));
    if end.is_none_or(|e| e > size) {
        return Err(other(format!("{path}: {n} bytes at {at} asked, the device has {size}")));
    }
    f.seek(io::SeekFrom::Start(at))?;
    let mut b = vec![0u8; n];
    f.read_exact(&mut b)?;
    Ok(b)
}

fn other(m: String) -> io::Error {
    io::Error::other(m)
}

/// The pinned values (D47) by partition name. A line that does not read leaves its partition (first word) with
/// an error instead of a pin, so it is not mounted: a broken pin never turns into an unverified mount.
type PinMap = std::collections::HashMap<String, Result<avb::Hashtree, String>>;

/// The line of the installer's settings file (D104) that carries one partition's values: `verity=<pin line>`.
const PHONE_PIN: &str = "verity=";

/// Both sources of dm-verity values. `signed` is the image's own file (`/lumen/verity`, inside the signed
/// archive: the image was built for this phone). `phone` is what the installer read for this phone and put in
/// front of the signed archive (D104): plain values, not signed, so they are foreign bytes and only ever choose
/// between "checked against this root" and what a phone without values gets anyway (D47 (3)).
pub struct Pins {
    signed: PinMap,
    phone: PinMap,
}

/// What a partition is opened with.
#[derive(Debug, PartialEq)]
pub enum Pin<'a> {
    /// No values: mounted as it is and logged as unverified (D47 (3)).
    None,
    /// The installer's values describe another image than this partition holds (it was replaced since the
    /// factory): as `None`, and said so. The image builder makes the same call for the signed file.
    Replaced,
    Values(&'a avb::Hashtree),
    /// A line that does not read: the partition is not mounted.
    Broken(&'a str),
}

impl Pins {
    pub fn new(signed: &str, installer_conf: &str) -> Pins {
        let phone: String =
            installer_conf.lines().filter_map(|l| l.trim().strip_prefix(PHONE_PIN)).flat_map(|l| [l, "\n"]).collect();
        Pins { signed: read_pins(signed), phone: read_pins(&phone) }
    }

    /// The values for the partition mounted at `at`, which is `size` bytes. The signed file wins.
    pub fn choose(&self, at: &str, size: u64) -> Pin<'_> {
        fn pick(r: &Result<avb::Hashtree, String>) -> Pin<'_> {
            match r {
                Ok(t) => Pin::Values(t),
                Err(e) => Pin::Broken(e),
            }
        }
        match (self.signed.get(at), self.phone.get(at)) {
            (Some(r), _) => pick(r),
            // Lumen's own programs: never on the installer's word (D103, D104 (2)).
            (None, _) if at == PROGRAMS => Pin::None,
            (None, Some(Ok(t))) if !t.fits(size) => Pin::Replaced,
            (None, Some(r)) => pick(r),
            (None, None) => Pin::None,
        }
    }
}

pub fn read_pins(text: &str) -> PinMap {
    let mut pins = std::collections::HashMap::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let name = line.split_whitespace().next().unwrap_or_default().to_string();
        pins.insert(name, avb::Hashtree::from_pin_line(line));
    }
    pins
}

/// Where a logical partition is mounted (without the leading `/`), or None for one of the slot that is not booted.
/// A phone with two slots names its partitions `<name>_a` and `<name>_b`; the vendor's scripts, linker
/// configuration and manifests all say `/<name>`. A name is slotted when the bootloader says the phone has slots
/// (`slotted`), or when its twin of the other slot is in `super` too: a one-slot phone's `foo_a` stays `foo_a`.
/// (The bootloader's word is needed for phones that got dynamic partitions by an update: each slot has its own
/// table there, holding only that slot's names.)
fn mount_name<'a>(name: &'a str, all: &[&str], second_slot: bool, slotted: bool) -> Option<&'a str> {
    let (booted, other) = if second_slot { ("_b", "_a") } else { ("_a", "_b") };
    let twin = |base: &str, suffix: &str| slotted || all.iter().any(|n| n.strip_suffix(suffix) == Some(base));
    if let Some(base) = name.strip_suffix(booted).filter(|b| twin(b, other)) {
        return Some(base);
    }
    if name.strip_suffix(other).is_some_and(|b| twin(b, booted)) {
        return None;
    }
    Some(name)
}

/// The node of the partition `name` (a name from the bootloader or from the table in `super`: foreign), with the
/// booted slot's suffix when `suffixed`. None for a name that is not a plain partition name.
fn partition_node(name: &str, suffixed: bool, slot_suffix: Option<&str>) -> Option<String> {
    let plain = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    let suffix = if suffixed { slot_suffix.unwrap_or_default() } else { "" };
    plain.then(|| format!("/dev/block/by-name/{name}{suffix}"))
}

/// Where the table of logical partitions is: the partition the bootloader names (of the booted slot, on a phone
/// that got dynamic partitions by an update), else `super`.
fn super_node(boot: &props::Boot) -> Option<String> {
    match boot.super_partition.as_deref() {
        Some(name) => partition_node(name, true, boot.slot_suffix.as_deref()),
        None => partition_node("super", false, None),
    }
}

/// How long storage may take to appear (Android's first stage gives the same).
const STORAGE_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The partitions a phone without `super` keeps its system and vendor files on (Treble's names), in mount order.
const PLAIN: [&str; 6] = ["system", "vendor", "odm", "product", "system_ext", PROGRAMS];

/// The partition that holds Lumen's programs (D103), a logical one in `super` or a plain one by that name. It
/// is opened only through dm-verity with the root from the signed ramdisk, and mounted where the ramdisk would
/// otherwise carry the programs itself.
pub const PROGRAMS: &str = "lumen";
const PROGRAMS_AT: &str = "/lumen/bin";

/// D107: on a phone with no table of logical partitions and no partition named [`PROGRAMS`], Lumen's programs
/// lie in the last bytes of the data partition, behind the encrypted part and readable before the PIN. This
/// many bytes: room for the image to grow, under one percent of the smallest data partitions in use.
pub const PROGRAMS_RESERVE: u64 = 64 << 20;

/// Where that reserve starts on a data partition of `size` bytes (a whole 4 KiB block). None on a partition
/// that could not give it up and still hold data of at least the same size.
pub fn reserve_start(size: u64) -> Option<u64> {
    let start = size.checked_sub(PROGRAMS_RESERVE)? & !4095;
    (start >= PROGRAMS_RESERVE).then_some(start)
}

/// Whether this phone keeps Lumen's programs on the data partition (D107): read from what the phone has.
fn programs_in_data() -> bool {
    let boot = props::Boot::read();
    let has_super = super_node(&boot).is_some_and(|p| Path::new(&p).exists());
    let named = plain_nodes(PROGRAMS, boot.slot_suffix.as_deref()).iter().any(|n| Path::new(n).exists());
    !has_super && !named
}

/// Where the data on a data partition of `size` bytes may end on this phone: before the reserve where the
/// programs lie on it (D107), else at the partition's end.
pub fn data_end(size: u64) -> u64 {
    if programs_in_data() { reserve_start(size).unwrap_or(size) } else { size }
}

/// The reserve at the end of the data partition as a block device of its own (D107): read-only for mounting, or
/// writable for set-up mode. Refused when data lies there: a data partition set up before the reserve existed,
/// or (for writing) one whose header does not read, so nobody can say where its data ends.
fn data_reserve(control: &dm::Control, writable: bool) -> io::Result<(String, (u32, u32))> {
    use crate::userdata::{Found, PAYLOAD_START};
    let (found, size) = crate::userdata::look()?;
    let start = reserve_start(size)
        .ok_or_else(|| other(format!("the data partition ({} MiB) is too small for Lumen's programs", size >> 20)))?;
    match found {
        Found::Lumen(h) if PAYLOAD_START.saturating_add(h.payload_len) > start => {
            return Err(other(
                "this phone's data was set up without room for Lumen's programs (D107): erase the data to make it"
                    .into(),
            ));
        }
        Found::Broken(why) if writable => {
            return Err(other(format!("the data partition's header does not read ({why}): nothing is written to it")));
        }
        _ => {}
    }
    let device = dm::device_of(crate::userdata::PART)?;
    let (name, node) = if writable { (SETUP_MAP, SETUP_NODE.to_string()) } else { (PROGRAMS, mapper_node(PROGRAMS)) };
    fs::create_dir_all("/dev/block/mapper")?;
    if writable && control.status(name)?.is_some() {
        control.remove(name)?;
    }
    let dev = match control.status(name)? {
        Some(dev) => dev,
        None => {
            let target = dm::Linear { sectors: PROGRAMS_RESERVE / 512, device, start: start / 512 }.into();
            control.create(name, &[target], !writable)?
        }
    };
    let _ = fs::remove_file(&node);
    lsys::make_node(&node, lsys::S_IFBLK, 0o600, dev.0, dev.1)?;
    Ok((node, dev))
}

fn mapper_node(name: &str) -> String {
    format!("/dev/block/mapper/{name}")
}

/// The nodes to try for the plain partition `name`: the booted slot's first, then the unslotted one (a phone with
/// slots may keep `odm` in one copy).
fn plain_nodes(name: &str, slot_suffix: Option<&str>) -> Vec<String> {
    let slotted = slot_suffix.and_then(|_| partition_node(name, true, slot_suffix));
    slotted.into_iter().chain(partition_node(name, false, None)).collect()
}

/// Mounts the system and vendor partitions of the booted slot, read-only, each verified where it is pinned:
/// the logical partitions in `super`, or on a phone without one (Android 8 and 9 layouts) the plain partitions.
/// Returns one summary line per partition.
pub fn mount_logical() -> io::Result<Vec<String>> {
    mount_some(None)
}

/// Lumen's programs partition alone: after set-up mode wrote its image (D105).
pub fn mount_programs() -> io::Result<Vec<String>> {
    mount_some(Some(PROGRAMS))
}

/// Whether Lumen's programs partition is mounted (a filesystem of its own where the ramdisk has a folder).
pub fn programs_mounted() -> bool {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &str| fs::metadata(p).map(|m| m.dev()).ok();
    dev(PROGRAMS_AT).is_some_and(|d| Some(d) != dev("/lumen"))
}

/// The values of Lumen's programs image from the signed pin file: None for an image that carries its programs
/// in the ramdisk (no line), or whose line does not read.
pub fn programs_pin() -> Option<avb::Hashtree> {
    let text = fs::read_to_string("/lumen/verity").unwrap_or_default();
    read_pins(&text).remove(PROGRAMS)?.ok()
}

/// The name of the writable mapping set-up mode gets, and its node.
const SETUP_MAP: &str = "lumen-setup";
pub const SETUP_NODE: &str = "/dev/block/mapper/lumen-setup";

/// A writable block device of exactly the sectors of Lumen's programs partition, `bytes` large at least, for
/// set-up mode (D105). The partition is added to the table of logical partitions when it is not there: this is
/// the one place Lumen writes to `super`'s table, with copies `lp::add_partition` read back before handing
/// them out, each copy on storage before the next is written. On a phone without that table: the plain
/// partition of that name, if the phone has one. Returns the node and what was done, for the log.
pub fn setup_node(bytes: u64) -> io::Result<(String, Vec<String>)> {
    use std::io::Write;
    if crate::try_mode() {
        // D108: a try changes nothing on the phone. The programs are kept in memory for this start.
        memory_node(bytes)?;
        return Ok((
            SETUP_NODE.to_string(),
            vec![format!("try mode: {} KiB of memory for Lumen's programs", bytes >> 10)],
        ));
    }
    let boot = props::Boot::read();
    let super_path =
        super_node(&boot).ok_or_else(|| other("the bootloader's super partition name is not a name".into()))?;
    let suffix = boot.slot_suffix.as_deref();
    if !Path::new(&super_path).exists() {
        if let Some(node) = plain_nodes(PROGRAMS, suffix).into_iter().find(|n| Path::new(n).exists()) {
            return Ok((node.clone(), vec![format!("the plain partition {node}")]));
        }
        // D107: no table and no partition of that name: the end of the data partition.
        if bytes > PROGRAMS_RESERVE {
            return Err(other(format!(
                "the image ({} MiB) is larger than the room kept on the data partition ({} MiB)",
                bytes >> 20,
                PROGRAMS_RESERVE >> 20
            )));
        }
        let (node, _) = data_reserve(&dm::Control::open()?, true)?;
        return Ok((node, vec![format!("the last {} MiB of the data partition (D107)", PROGRAMS_RESERVE >> 20)]));
    }
    let g = lp::geometry(&read_head(&super_path, 12288)?).map_err(|e| other(e.0))?;
    let need = lp::needed_bytes(&g).ok_or_else(|| other("LP metadata slots larger than memory".into()))?;
    let head = read_head(&super_path, need)?;
    let added = lp::add_partition(&head, PROGRAMS, bytes).map_err(|e| other(e.0))?;
    let mut lines = Vec::new();
    if added.writes.is_empty() {
        lines.push(format!("partition {PROGRAMS} is in the table: {} sectors at {}", added.sectors, added.start));
    } else {
        let _held = lsys::block_writable(&super_path)?;
        let mut f = fs::OpenOptions::new().write(true).open(&super_path)?;
        for (at, copy) in &added.writes {
            f.seek(io::SeekFrom::Start(*at))?;
            f.write_all(copy)?;
            f.sync_data()?;
        }
        lines.push(format!(
            "partition {PROGRAMS} written to the table of logical partitions ({} copies): {} sectors at {}",
            added.writes.len(),
            added.sectors,
            added.start
        ));
    }
    let slot = u32::from(boot.second_slot).min(g.metadata_slot_count.saturating_sub(1));
    let meta = lp::parse(&head, slot).map_err(|e| other(e.0))?;
    let bd = meta
        .block_devices
        .get(added.device as usize)
        .ok_or_else(|| other(format!("no block device {}", added.device)))?;
    let on = partition_node(&bd.partition, bd.slot_suffixed, suffix)
        .ok_or_else(|| other(format!("super names a block device that is not a partition name: {:?}", bd.partition)))?;
    let device = dm::device_of(on)?;
    let control = dm::Control::open()?;
    fs::create_dir_all("/dev/block/mapper")?;
    if control.status(SETUP_MAP)?.is_some() {
        control.remove(SETUP_MAP)?;
    }
    let target = dm::Linear { sectors: added.sectors, device, start: added.start }.into();
    let (major, minor) = control.create(SETUP_MAP, &[target], false)?;
    let _ = fs::remove_file(SETUP_NODE);
    lsys::make_node(SETUP_NODE, lsys::S_IFBLK, 0o600, major, minor)?;
    Ok((SETUP_NODE.to_string(), lines))
}

/// The node of the block device in memory that holds Lumen's programs in try mode (D108).
const MEMORY_NODE: &str = "/dev/block/lumen-programs";
const MEMORY_FILE: &str = "/dev/lumen-programs.img";

/// A block device of `bytes` in memory (a file in /dev's tmpfs behind a loop device), with a node for set-up
/// to write through ([`SETUP_NODE`]) and one that stays ([`MEMORY_NODE`]). Made once per start.
fn memory_node(bytes: u64) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const LOOP_CTL_GET_FREE: u64 = 0x4C82;
    const LOOP_SET_FD: u64 = 0x4C00;
    fs::create_dir_all("/dev/block/mapper")?;
    let dev = match fs::metadata(MEMORY_NODE) {
        Ok(m) => {
            use std::os::unix::fs::MetadataExt;
            let rdev = m.rdev();
            // The kernel's dev_t: 12 bits of major above 20 bits of minor (low 8 minor bits first).
            (((rdev >> 8) & 0xfff) as u32, ((rdev & 0xff) | ((rdev >> 12) & 0xfff00)) as u32)
        }
        Err(_) => {
            let file = fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(MEMORY_FILE)?;
            file.set_len(bytes.div_ceil(4096) * 4096)?;
            // The loop driver's control device is misc 10:237 in every kernel that has the driver.
            let control = "/dev/lumen-loop-control";
            let _ = fs::remove_file(control);
            lsys::make_node(control, lsys::S_IFCHR, 0o600, 10, 237)?;
            let ctl = File::open(control).map_err(|e| {
                other(format!("this kernel has no loop devices ({e}): a try cannot hold Lumen's programs"))
            })?;
            // SAFETY: LOOP_CTL_GET_FREE takes no argument and returns a free loop device's number.
            let n = unsafe { lsys::ioctl_ptr::<u8>(ctl.as_raw_fd(), LOOP_CTL_GET_FREE, std::ptr::null_mut()) }?;
            let _ = fs::remove_file(control);
            // Its device numbers from the kernel (the minor depends on a boot parameter).
            let numbers = fs::read_to_string(format!("/sys/block/loop{n}/dev"))?;
            let dev = numbers
                .trim()
                .split_once(':')
                .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
                .ok_or_else(|| other(format!("loop{n}: device numbers {numbers:?}")))?;
            let _ = fs::remove_file(MEMORY_NODE);
            lsys::make_node(MEMORY_NODE, lsys::S_IFBLK, 0o600, dev.0, dev.1)?;
            let lo = fs::OpenOptions::new().read(true).write(true).open(MEMORY_NODE)?;
            // SAFETY: LOOP_SET_FD takes a file descriptor as its argument (an integer, passed as the pointer value).
            unsafe { lsys::ioctl_ptr::<u8>(lo.as_raw_fd(), LOOP_SET_FD, file.as_raw_fd() as usize as *mut u8) }?;
            dev
        }
    };
    let _ = fs::remove_file(SETUP_NODE);
    lsys::make_node(SETUP_NODE, lsys::S_IFBLK, 0o600, dev.0, dev.1)
}

/// Set-up is over: the writable mapping goes (the partition is opened read-only, through dm-verity).
pub fn setup_done() {
    let _ = fs::remove_file(SETUP_NODE);
    if let Ok(control) = dm::Control::open() {
        let _ = control.remove(SETUP_MAP);
        // A read-only mapping left by the mount that failed before set-up would still show what it read then.
        let _ = control.remove(PROGRAMS);
    }
}

fn mount_some(only: Option<&str>) -> io::Result<Vec<String>> {
    let boot = props::Boot::read();
    let super_path =
        super_node(&boot).ok_or_else(|| other("the bootloader's super partition name is not a name".into()))?;
    let super_path = super_path.as_str();
    let suffix = boot.slot_suffix.as_deref();
    // Storage is there when the table's partition is, or (no `super`) the vendor's. Then every partition of that
    // disk is in sysfs (the kernel registers them all before it announces the first): their nodes are made here
    // from sysfs, so what follows sees the whole disk and not only the events the main loop got to so far.
    let mut firsts = vec![super_path.to_string()];
    firsts.extend(plain_nodes("vendor", suffix));
    let t = std::time::Instant::now();
    let mut lines = Vec::new();
    match crate::devnodes::wait_for_any(&firsts, STORAGE_LIMIT) {
        Some(_) if t.elapsed().as_millis() == 0 => {}
        Some(p) => {
            lines.push(format!("{p} appeared after {} ms", t.elapsed().as_millis()));
            crate::devnodes::populate()?;
        }
        None => return Err(other(format!("no storage after {} s: none of {firsts:?}", STORAGE_LIMIT.as_secs()))),
    }
    let control = dm::Control::open()?;
    fs::create_dir_all("/dev/block/mapper")?;
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    let pins = Pins::new(&read("/lumen/verity"), &read(crate::INSTALL_CONF));
    // D108: in a try Lumen's programs are in memory, opened as everywhere: through dm-verity, signed root.
    if only == Some(PROGRAMS) && crate::try_mode() && Path::new(MEMORY_NODE).exists() {
        let r = dm::device_of(MEMORY_NODE)
            .and_then(|dev| mount_at(&control, PROGRAMS, PROGRAMS, MEMORY_NODE.to_string(), dev, &pins))
            .map(|l| format!("{PROGRAMS} (in memory: try mode) {l}"));
        lines.push(r.unwrap_or_else(|e| format!("{PROGRAMS}: {e}")));
        return Ok(lines);
    }
    if !Path::new(super_path).exists() {
        lines.push("no super partition: the plain partitions by name".into());
        for name in PLAIN.into_iter().filter(|n| only.is_none_or(|o| o == *n)) {
            let Some(node) = plain_nodes(name, suffix).into_iter().find(|n| Path::new(n).exists()) else {
                // D107: Lumen's programs, when this image keeps them outside the ramdisk and the phone has no
                // partition for them: the end of the data partition.
                if name == PROGRAMS && programs_pin().is_some() {
                    let r = data_reserve(&control, false).and_then(|(node, dev)| {
                        mount_at(&control, PROGRAMS, PROGRAMS, node, dev, &pins)
                            .map(|l| format!("{PROGRAMS} (the end of the data partition, D107) {l}"))
                    });
                    lines.push(r.unwrap_or_else(|e| format!("{PROGRAMS}: {e}")));
                }
                continue;
            };
            let r = dm::device_of(&node).and_then(|dev| {
                let label = node.rsplit('/').next().unwrap_or(name).to_string();
                mount_at(&control, &label, name, node.clone(), dev, &pins).map(|l| format!("{label} {l}"))
            });
            lines.push(r.unwrap_or_else(|e| format!("{name}: {e}")));
        }
        return Ok(lines);
    }
    let g = lp::geometry(&read_head(super_path, 12288)?).map_err(|e| other(e.0))?;
    let second_slot = boot.second_slot;
    let slot = u32::from(second_slot).min(g.metadata_slot_count.saturating_sub(1));
    let need = lp::needed_bytes(&g).ok_or_else(|| other("LP metadata slots larger than memory".into()))?;
    let meta = lp::parse(&read_head(super_path, need)?, slot).map_err(|e| other(e.0))?;
    let devices = meta
        .block_devices
        .iter()
        .map(|b| {
            let node = partition_node(&b.partition, b.slot_suffixed, boot.slot_suffix.as_deref()).ok_or_else(|| {
                other(format!("super names a block device that is not a partition name: {:?}", b.partition))
            })?;
            dm::device_of(node)
        })
        .collect::<io::Result<Vec<_>>>()?;
    let names: Vec<&str> = meta.partitions.iter().map(|p| p.name.as_str()).collect();
    for p in meta.partitions.iter().filter(|p| !p.extents.is_empty()) {
        let Some(at) = mount_name(&p.name, &names, second_slot, boot.slot_suffix.is_some()) else {
            lines.push(format!("{}: the other slot's, left alone", p.name));
            continue;
        };
        if only.is_some_and(|o| o != at) {
            continue;
        }
        let r = (|| -> io::Result<String> {
            let targets = p
                .extents
                .iter()
                .map(|e| match e.target {
                    lp::Target::Linear { device, start } => {
                        let device = *devices
                            .get(device as usize)
                            .ok_or_else(|| other(format!("{}: no block device {device}", p.name)))?;
                        Ok(dm::Linear { sectors: e.sectors, device, start }.into())
                    }
                    lp::Target::Zero => Ok(dm::Target { sectors: e.sectors, kind: "zero", params: String::new() }),
                })
                .collect::<io::Result<Vec<_>>>()?;
            let (major, minor) = match control.status(&p.name)? {
                Some(dev) => dev, // mapped by an earlier run (lumd restarted init's work): reuse
                None => control.create(&p.name, &targets, true)?,
            };
            let node = format!("/dev/block/mapper/{}", p.name);
            let _ = fs::remove_file(&node);
            lsys::make_node(&node, lsys::S_IFBLK, 0o600, major, minor)?;
            let line = mount_at(&control, &p.name, at, node, (major, minor), &pins)?;
            Ok(format!("{} {} MiB {line}", p.name, p.sectors() >> 11))
        })();
        lines.push(r.unwrap_or_else(|e| format!("{}: {e}", p.name)));
    }
    Ok(lines)
}

/// Mounts the partition behind `node` (device `major:minor`, mapped or plain; `name` names its verity map) at
/// `/<at>`, through a verity map when it is pinned. Returns the end of its summary line.
fn mount_at(
    control: &dm::Control,
    name: &str,
    at: &str,
    mut node: String,
    (major, minor): (u32, u32),
    pins: &Pins,
) -> io::Result<String> {
    let size = File::open(&node).and_then(|mut f| f.seek(io::SeekFrom::End(0)))?;
    let pin = pins.choose(at, size);
    if at == PROGRAMS && !matches!(pin, Pin::Values(_)) {
        return Err(other(
            "Lumen's programs are opened only with the root the signed ramdisk carries: not mounted".into(),
        ));
    }
    let (verity, major, minor) = match pin {
        Pin::None => ("unverified", major, minor),
        Pin::Replaced => ("unverified (not the image the phone's values describe: replaced)", major, minor),
        Pin::Broken(e) => return Err(other(format!("pinned values do not read ({e}): not mounted"))),
        Pin::Values(t) => {
            let top = usize::try_from(t.hash_block)
                .map_err(|_| other("hash block size".into()))
                .and_then(|n| read_at(&node, t.tree_offset, n))
                .map_err(|e| other(format!("hash tree top: {e}: not mounted")))?;
            match t.top_matches(&top, crypto::sha256) {
                Some(true) => {}
                Some(false) => {
                    return Err(other(
                        "the partition's hash tree does not match the pinned root (changed since install): \
                         not mounted"
                            .into(),
                    ));
                }
                None => return Err(other(format!("hash {} not supported: not mounted", t.algorithm))),
            }
            // The data part only; a pin larger than the partition is refused by the kernel.
            let name = format!("{name}-verity");
            let table = [dm::Target {
                sectors: t.sectors(),
                kind: "verity",
                params: t.table_params(&format!("{major}:{minor}")),
            }];
            let (vmaj, vmin) = match control.status(&name)? {
                Some(dev) => dev,
                None => {
                    control.create(&name, &table, true).map_err(|e| other(format!("verity map: {e}: not mounted")))?
                }
            };
            node = format!("/dev/block/mapper/{name}");
            let _ = fs::remove_file(&node);
            lsys::make_node(&node, lsys::S_IFBLK, 0o600, vmaj, vmin)?;
            ("verity", vmaj, vmin)
        }
    };
    let fs_type = fs_type(&read_head(&node, 2048)?).ok_or_else(|| other("unknown filesystem".into()))?;
    let target = match at {
        "system" => "/system_root".to_string(),
        PROGRAMS => PROGRAMS_AT.to_string(),
        _ => format!("/{at}"),
    };
    // The partition table names its partitions and is not verified yet (D19): one called "dev", "proc" or "lumen"
    // must not be mounted over ours. A mount point is a directory with nothing in it.
    fs::create_dir_all(&target)?;
    if fs::read_dir(&target)?.next().is_some() {
        return Err(other(format!("{target} is in use: not mounted")));
    }
    let opts = if fs_type == "ext4" { "noload" } else { "" }; // read-only image: never replay a journal
    lsys::mount_fs(&node, &target, fs_type, mount_flags(at), opts)?;
    let mut line = format!("{fs_type} dev {major}:{minor} {verity} -> {target}");
    if at == "system" {
        // System-as-root images keep the system tree in /system inside the image.
        let tree =
            if Path::new("/system_root/system/build.prop").exists() { "/system_root/system" } else { "/system_root" };
        fs::create_dir_all("/system")?;
        lsys::mount_fs(tree, "/system", "", MS_BIND, "")?;
        line += &format!(", {tree} -> /system");
    }
    Ok(line)
}

/// Flags for a logical partition: read-only, no device nodes, and no setuid or file capabilities except on the
/// vendor side (`vendor*`, `odm*`, slot suffix included): AOSP's fs_config lets a vendor give its binaries file
/// capabilities, which `MS_NOSUID` would silently drop, while nothing Lumen or vendor code runs lives on the
/// system side (the stock images: no setuid file anywhere, file capabilities only on system's app-debug tools).
fn mount_flags(partition: &str) -> u64 {
    let vendor_side = partition.starts_with("vendor") || partition.starts_with("odm");
    MS_RDONLY | MS_NODEV | if vendor_side { 0 } else { MS_NOSUID }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_by_partition_and_a_broken_pin_is_an_error_not_a_gap() {
        let good = format!("vendor 1 409600 409600 4096 4096 2 417792 sha256 0102 {}", "ab".repeat(32));
        let text = format!("# comment\n\n{good}\nsystem 1 2 3\n");
        let pins = read_pins(&text);
        assert_eq!(pins.len(), 2);
        assert_eq!(pins["vendor"].as_ref().map(|t| t.sectors()), Ok(800));
        assert!(pins["system"].is_err());
    }

    #[test]
    fn the_installers_values_choose_only_between_checked_and_what_a_phone_without_values_gets() {
        let pin = |name: &str, root: &str| {
            format!("{name} 1 409600 409600 4096 4096 2 417792 sha256 0102 {}", root.repeat(32))
        };
        let signed = format!("{}\n", pin("vendor", "ab"));
        let conf = format!(
            "# written by the installer\ntry=1\nverity={}\nverity={}\nverity=odm 1 2 3\nverity=\nbridge=/x\n",
            pin("vendor", "cd"),
            pin("product", "ef")
        );
        let pins = Pins::new(&signed, &conf);
        let root = |p: Pin| match p {
            Pin::Values(t) => t.root.first().copied(),
            _ => None,
        };
        // The signed file wins over the installer's line for the same partition.
        assert_eq!(root(pins.choose("vendor", 1 << 20)), Some(0xab));
        // The installer's values are used where the image has none, when the partition can be that image.
        assert_eq!(root(pins.choose("product", 417792)), Some(0xef));
        // A partition smaller than the described image was replaced: unverified and said so, never an error.
        assert_eq!(pins.choose("product", 417792 - 1), Pin::Replaced);
        // A line that does not read: not mounted. No line: as a phone without values.
        assert!(matches!(pins.choose("odm", 1 << 20), Pin::Broken(_)));
        assert_eq!(pins.choose("system", 1 << 20), Pin::None);
        // The signed file's values are not second-guessed by size (the kernel refuses a wrong map).
        assert_eq!(root(pins.choose("vendor", 16)), Some(0xab));
        // Lumen's own programs are never opened on the installer's word.
        let conf = format!("verity={}\n", pin(PROGRAMS, "aa"));
        assert_eq!(Pins::new("", &conf).choose(PROGRAMS, 1 << 20), Pin::None);
        assert_eq!(root(Pins::new(&pin(PROGRAMS, "bb"), &conf).choose(PROGRAMS, 1 << 20)), Some(0xbb));
        // Nothing in the file: only the signed values.
        assert_eq!(Pins::new(&signed, "").choose("product", 417792), Pin::None);
    }

    #[test]
    fn two_slot_phones_mount_the_booted_slot_at_the_plain_name() {
        let ab = ["system_a", "system_b", "vendor_a", "vendor_b", "odm_a", "odm_b"];
        assert_eq!(mount_name("vendor_a", &ab, false, false), Some("vendor"));
        // The same phone's table of slot b holds only slot b's names: the bootloader's word decides.
        assert_eq!(mount_name("vendor_b", &["system_b", "vendor_b"], true, true), Some("vendor"));
        assert_eq!(mount_name("vendor_a", &["system_a", "vendor_a"], true, true), None);
        assert_eq!(mount_name("vendor", &["system", "vendor"], true, true), Some("vendor"));
        // From the corpus (Pixel 3): the table sits on `system_<slot>` and spans that slot's old partitions.
        let boot = props::Boot::parse("androidboot.slot_suffix=_b androidboot.super_partition=system");
        assert_eq!(super_node(&boot).as_deref(), Some("/dev/block/by-name/system_b"));
        assert_eq!(super_node(&props::Boot::default()).as_deref(), Some("/dev/block/by-name/super"));
        assert_eq!(partition_node("vendor", true, Some("_b")).as_deref(), Some("/dev/block/by-name/vendor_b"));
        assert_eq!(partition_node("super", false, Some("_b")).as_deref(), Some("/dev/block/by-name/super"));
        // No `super` (from the corpus, Pixel 1: two slots; Poco F1: one): the slot's partition first.
        assert_eq!(plain_nodes("vendor", Some("_a")), ["/dev/block/by-name/vendor_a", "/dev/block/by-name/vendor"]);
        assert_eq!(plain_nodes("vendor", None), ["/dev/block/by-name/vendor"]);
        for bad in ["", "../sda", "a/b", "x y", "nvram\0"] {
            assert_eq!(partition_node(bad, false, None), None, "{bad:?}");
        }
        let boot = props::Boot::parse("androidboot.super_partition=../../mem");
        assert_eq!(super_node(&boot), None);
        assert_eq!(mount_name("vendor_b", &ab, false, false), None);
        assert_eq!(mount_name("vendor_b", &ab, true, false), Some("vendor"));
        assert_eq!(mount_name("system_a", &ab, true, false), None);
        // One slot: names are what they are, even one that ends like a slot.
        let single = ["system", "vendor", "data_a"];
        assert_eq!(mount_name("vendor", &single, false, false), Some("vendor"));
        assert_eq!(mount_name("data_a", &single, false, false), Some("data_a"));
        assert_eq!(mount_name("data_a", &single, true, false), Some("data_a"));
    }

    #[test]
    fn nosuid_except_vendor_side() {
        for p in ["system", "system_ext", "product", "system_a"] {
            assert_eq!(mount_flags(p) & MS_NOSUID, MS_NOSUID, "{p}");
        }
        for p in ["vendor", "vendor_a", "odm", "vendor_dlkm", "odm_dlkm_b"] {
            assert_eq!(mount_flags(p) & MS_NOSUID, 0, "{p}");
        }
        assert_eq!(mount_flags("system") & (MS_RDONLY | MS_NODEV), MS_RDONLY | MS_NODEV);
    }

    #[test]
    fn superblocks() {
        let mut b = vec![0u8; 2048];
        assert_eq!(fs_type(&b), None);
        b[1024 + 56..1024 + 58].copy_from_slice(&0xef53u16.to_le_bytes());
        assert_eq!(fs_type(&b), Some("ext4"));
        b[1024..1028].copy_from_slice(&0xe0f5_e1e2u32.to_le_bytes());
        assert_eq!(fs_type(&b), Some("erofs"));
    }

    #[test]
    fn the_reserve_for_lumens_programs_ends_the_data_partition_on_a_block() {
        // 24 GiB: the last 64 MiB.
        assert_eq!(reserve_start(24 << 30), Some((24 << 30) - PROGRAMS_RESERVE));
        // A size that is not whole blocks: the start moves down to one, the reserve stays inside the partition.
        let odd = (1 << 30) + 512 * 3;
        let start = reserve_start(odd).unwrap();
        assert_eq!((start % 4096, start), (0, (1 << 30) - PROGRAMS_RESERVE));
        assert!(start + PROGRAMS_RESERVE <= odd);
        // Too small to share (128 MiB is the least), and sizes that would underflow.
        assert_eq!(reserve_start(2 * PROGRAMS_RESERVE), Some(PROGRAMS_RESERVE));
        for small in [0, 4096, PROGRAMS_RESERVE, 2 * PROGRAMS_RESERVE - 4096] {
            assert_eq!(reserve_start(small), None, "{small}");
        }
    }
}
