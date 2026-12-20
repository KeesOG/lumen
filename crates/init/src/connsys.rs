//! The connectivity chip's driver (Wi-Fi, Bluetooth, GPS, FM in one) started by Lumen itself (D116).
//!
//! On MediaTek phones whose connectivity chip is part of the processor, the kernel's driver is brought up
//! through a small detect device ([`DETECT`]): ask it which chip the processor carries, tell it that this is
//! the chip to use, and have it start the driver for it. On Android a program of the maker's does these calls
//! and then reports "ready"; they were read from that program and from the kernel's own log on the reference
//! phone (the kernel side, `drivers/misc/mediatek/connectivity/common/common_detect`, is open). A phone with a
//! separate combo chip (one that must be powered and found first) is not done here: [`start`] says so and the
//! maker's program runs as before. A kernel without the detect device has no such driver.

use std::io;
use std::os::fd::AsRawFd;

use crate::standin::{Done, Job, Kind, StandIn};

/// The jobs of the maker's programs for this chip that Lumen does itself, each told by the device it serves.
pub const STAND_INS: &[StandIn] = &[
    StandIn {
        what: "connectivity chip's driver start",
        node: DETECT,
        kind: Kind::OneShot,
        after: None,
        run: run_start,
    },
    // Its device is made by the driver's start.
    StandIn { what: "connectivity chip's firmware", node: CONTROL, kind: Kind::Daemon, after: Some(0), run: run_feed },
    StandIn {
        what: "Wi-Fi driver's calibration",
        node: WIFI_CONTROL,
        kind: Kind::Daemon,
        after: None,
        run: run_calibrate,
    },
];

fn run_start(_: &Job) -> Result<Done, String> {
    let chip = start().ok_or("the kernel names no chip in the processor")?.map_err(|e| e.to_string())?;
    let value = chip_value(chip);
    let reports =
        vec![(CHIP_PROPERTY.to_string(), value.clone()), (READY_PROPERTY.0.to_string(), READY_PROPERTY.1.to_string())];
    Ok(Done { said: format!("chip {value}"), reports })
}

fn run_feed(job: &Job) -> Result<Done, String> {
    let files = feed(&crate::vendor::firmware_folders(), power_request(&job.argv), &job.listening)?;
    Ok(Done { said: files.join(", "), reports: vec![] })
}

fn run_calibrate(_: &Job) -> Result<Done, String> {
    let bytes = calibrate()?;
    Ok(Done {
        said: format!("{bytes} bytes"),
        reports: vec![(CALIBRATED_PROPERTY.0.to_string(), CALIBRATED_PROPERTY.1.to_string())],
    })
}

/// The kernel's detect device.
pub const DETECT: &str = "/dev/wmtdetect";
/// The property the maker's own programs keep the chip in, and the one that says the driver is up.
pub const CHIP_PROPERTY: &str = "persist.vendor.connsys.chipid";
pub const READY_PROPERTY: (&str, &str) = ("vendor.connsys.driver.ready", "yes");

// The detect device's calls: _IOR('w', n, int), and _IOW('w', 1, int) for the chip to use.
const SET_CHIP: u64 = 0x4004_7701;
const CHIP_IN_PROCESSOR: u64 = 0x8004_7703;
const START_DRIVER: u64 = 0x8004_7704;
const CLEAN_UP_DETECT: u64 = 0x8004_7705;

/// Starts the driver for the chip the processor carries; the chip's number as the kernel names it.
/// None: this kernel has no detect device, or names no chip in the processor (a separate combo chip).
pub fn start() -> Option<io::Result<u32>> {
    let dev = std::fs::OpenOptions::new().read(true).write(true).open(DETECT).ok()?;
    let call = |req: u64, arg: u64| lsys::ioctl_value(dev.as_raw_fd(), req, arg);
    let chip = match call(CHIP_IN_PROCESSOR, 0) {
        Ok(c) => u32::try_from(c).ok().filter(|c| (1..=0xffff).contains(c))?,
        Err(_) => return None,
    };
    let arg = u64::from(chip);
    Some(
        call(SET_CHIP, arg)
            .and_then(|_| call(CLEAN_UP_DETECT, arg))
            .and_then(|_| call(START_DRIVER, arg))
            .map(|_| chip),
    )
}

/// The chip's control device: where its firmware is handed over.
pub const CONTROL: &str = "/dev/stpwmt";

// The control device's calls (magic 0xa0; the kernel side, `connectivity/common/common_main/linux/wmt_dev.c`
// and `core/wmt_ctrl.c`, is open): the transport to the chip, power, what the kernel knows of the chip, "the
// feeder is here", and the firmware files to load (how many patches, one patch, one ROM patch).
const SET_TRANSPORT: u64 = 0x4004_a005;
const POWER: u64 = 0x4004_a007;
const CHIP_INFO: u64 = 0x8004_a00c;
const FEEDER_GONE: u64 = 0x4004_a00d;
const PATCH_COUNT: u64 = 0x4004_a00e;
const PATCH: u64 = 0x4008_a00f;
const ROM_PATCH: u64 = 0x4008_a01f;
/// [`CHIP_INFO`]'s question for the chip's firmware version.
const FIRMWARE_VERSION: u64 = 2;
/// The transport of a chip in the processor: the kernel's own serial link (3), FM radio over the same (2 << 4).
const IN_PROCESSOR: u64 = 0x23;
/// [`POWER`]: on always, or on only where the kernel keeps this chip powered.
const ON: u64 = 2;
const ON_WHERE_KEPT: u64 = 1;

/// The head of one firmware file of the chip: the version it is for and where it goes. Firmware files are
/// foreign bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Head {
    /// The chip firmware version this file is for.
    version: u16,
    /// Of a patch: which of how many (low and high half).
    order: u8,
    /// Where the chip wants it (the three upper bytes; the lowest is 0).
    address: [u8; 3],
    /// Of a ROM patch: which part of the chip it is for.
    part: u8,
}

/// Reads a firmware file's head: 16 bytes of build time (digits), 4 of platform, 2 + 2 of version, then
/// order, address and part. None: not such a file.
pub fn head(bytes: &[u8]) -> Option<Head> {
    if !bytes.get(..12)?.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let at = |i: usize| bytes.get(i).copied();
    Some(Head {
        version: u16::from_be_bytes([at(0x16)?, at(0x17)?]),
        order: at(0x18)?,
        address: [at(0x19)?, at(0x1a)?, at(0x1b)?],
        part: at(0x1f)?,
    })
}

/// One file as the kernel takes it: a number (a patch's place in the order, a ROM patch's part), the address
/// and the file's name.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    number: u32,
    address: [u8; 3],
    pub name: String,
}

impl Entry {
    /// The kernel's record: number, 4 address bytes, 256 of name (ended by a 0).
    fn record(&self) -> Option<[u8; 264]> {
        let mut r = [0u8; 264];
        r.get_mut(..4)?.copy_from_slice(&self.number.to_le_bytes());
        r.get_mut(5..8)?.copy_from_slice(&self.address);
        let name = self.name.as_bytes();
        r.get_mut(8..8usize.checked_add(name.len())?).filter(|_| name.len() < 256)?.copy_from_slice(name);
        Some(r)
    }
}

/// The ROM patches among `files` for firmware `version`: one for each part of the chip. Which file is which
/// is read from its head; an error when two files claim one part (firmware of several chips in one folder:
/// which is meant is not Lumen's to guess, the maker's program runs).
pub fn roms(files: &[(String, Head)], version: u16) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = Vec::new();
    for (name, h) in files.iter().filter(|(n, h)| n.contains("_ram_") && h.version == version) {
        if let Some(other) = out.iter().find(|e| e.number == u32::from(h.part)) {
            return Err(format!("{name} and {} are both for part {} of the chip", other.name, h.part));
        }
        out.push(Entry { number: u32::from(h.part), address: h.address, name: name.clone() });
    }
    if out.is_empty() { Err(format!("no ROM patch for firmware version {version:#06x}")) } else { Ok(out) }
}

/// The patches among `files` for firmware `version`, in their order: every file says "n of m", and all m must
/// be there once.
pub fn patches(files: &[(String, Head)], version: u16) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = Vec::new();
    let mut count = None;
    for (name, h) in files.iter().filter(|(n, h)| n.contains("_patch_") && h.version == version) {
        let (n, of) = (u32::from(h.order & 0xf), u32::from(h.order >> 4));
        if *count.get_or_insert(of) != of || n == 0 || n > of {
            return Err(format!("{name} says patch {n} of {of}, another says of {}", count.unwrap_or(of)));
        }
        if let Some(other) = out.iter().find(|e| e.number == n) {
            return Err(format!("{name} and {} are both patch {n}", other.name));
        }
        out.push(Entry { number: n, address: h.address, name: name.clone() });
    }
    if out.is_empty() || Some(out.len()) != count.map(|c| c as usize) {
        return Err(format!("{} of {} patches for firmware version {version:#06x}", out.len(), count.unwrap_or(0)));
    }
    out.sort_by_key(|e| e.number);
    Ok(out)
}

/// The heads of the firmware files in `dirs` (the folders the kernel's firmware requests are answered from).
fn firmware(dirs: &[String]) -> Vec<(String, Head)> {
    use std::io::Read;
    let mut out = Vec::new();
    for entry in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten() {
        let mut bytes = [0u8; 32];
        let read = lsys::open_plain(&entry.path()).and_then(|mut f| f.read(&mut bytes));
        let h = read.ok().and_then(|n| bytes.get(..n)).and_then(head);
        if let (Some(h), Ok(name)) = (h, entry.file_name().into_string())
            && !out.iter().any(|(n, _)| *n == name)
        {
            out.push((name, h));
        }
    }
    out
}

/// The power request the maker's feeder would make, read from its command line in the vendor's script
/// (`-o` above 0: on always).
pub fn power_request(argv: &[String]) -> u64 {
    let always = argv.windows(2).any(|w| matches!(w, [o, v] if o == "-o" && v.parse::<u32>().is_ok_and(|v| v > 0)));
    if always { ON } else { ON_WHERE_KEPT }
}

/// Hands the chip its firmware (D116), which a program of the maker's does on Android: sets the transport,
/// powers the chip on once, and answers the two questions the kernel asks during that first power-on (which
/// ROM patches, which patches) with the files in `dirs` whose heads fit the chip's firmware version. The
/// kernel keeps the answers (it asks only while it has none), so nothing stays running. The files handed
/// over, or why not (then the maker's program runs).
///
/// `listening` is called once the kernel's questions will be answered: from then on the chip's clients may
/// start (whoever powers the chip on first, the kernel's questions reach this hand-over).
pub fn feed(dirs: &[String], power: u64, listening: impl FnOnce()) -> Result<Vec<String>, String> {
    use std::io::{Read, Write};
    let text = |e: io::Error| e.to_string();
    let dev = std::fs::OpenOptions::new().read(true).write(true).open(CONTROL).map_err(text)?;
    let fd = dev.as_raw_fd();
    let call = |req: u64, arg: u64| lsys::ioctl_value(fd, req, arg).map_err(|e| format!("request {req:#x}: {e}"));
    call(SET_TRANSPORT, IN_PROCESSOR)?;
    call(FEEDER_GONE, 0)?;
    listening();
    // The power-on returns when the chip runs its firmware; the kernel's questions come while it waits.
    let (ended, end) = std::os::unix::net::UnixStream::pair().map_err(text)?;
    let powering = dev.try_clone().map_err(text)?;
    let power_on = std::thread::spawn(move || {
        let r = lsys::ioctl_value(powering.as_raw_fd(), POWER, power);
        drop(end);
        r
    });
    let send = |req: u64, e: &Entry| -> Result<(), String> {
        let mut record = e.record().ok_or_else(|| format!("{}: name too long", e.name))?;
        // SAFETY: the kernel copies 264 bytes for these two requests (its patch record); `record` is that long
        // and lives over the call.
        unsafe { lsys::ioctl_ptr(fd, req, record.as_mut_ptr()) }
            .map(|_| ())
            .map_err(|e| format!("request {req:#x}: {e}"))
    };
    let mut handed = Vec::new();
    let mut failed = None;
    loop {
        let mut fds = [
            lsys::PollFd { fd, events: lsys::POLLIN, revents: 0 },
            lsys::PollFd { fd: ended.as_raw_fd(), events: lsys::POLLIN, revents: 0 },
        ];
        match lsys::poll(&mut fds, -1) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => break failed = Some(text(e)),
            Ok(_) => {}
        }
        let [question, over] = fds;
        if question.revents & lsys::POLLIN == 0 {
            if over.revents != 0 {
                break;
            }
            // Ready but with nothing to read: the device is in error. Not waited on again.
            if question.revents != 0 {
                break failed = Some(format!("{CONTROL} reports an error"));
            }
            continue;
        }
        let mut asked = [0u8; 255];
        let n = (&dev).read(&mut asked).map_err(text)?;
        let asked = asked.get(..n).unwrap_or_default();
        let answer = (|| -> Result<Vec<Entry>, String> {
            let version = u16::try_from(call(CHIP_INFO, FIRMWARE_VERSION)?).map_err(|e| e.to_string())?;
            let files = firmware(dirs);
            match asked {
                b"srh_rom_patch" => {
                    let roms = roms(&files, version)?;
                    roms.iter().try_for_each(|e| send(ROM_PATCH, e))?;
                    Ok(roms)
                }
                b"srh_patch" => {
                    let patches = patches(&files, version)?;
                    call(PATCH_COUNT, patches.len() as u64)?;
                    patches.iter().try_for_each(|e| send(PATCH, e))?;
                    Ok(patches)
                }
                other => Err(format!("the kernel asked {:?}", String::from_utf8_lossy(other))),
            }
        })();
        let reply: &[u8] = if answer.is_ok() { b"ok" } else { b"fail" };
        (&dev).write_all(reply).map_err(text)?;
        match answer {
            Ok(entries) => handed.extend(entries.into_iter().map(|e| e.name)),
            Err(e) => failed = failed.or(Some(e)),
        }
    }
    let powered = power_on.join().map_err(|_| "the power-on thread ended badly".to_string())?;
    match (failed, powered) {
        (Some(e), _) => Err(e),
        (None, Err(e)) => Err(format!("power on: {e}")),
        (None, Ok(_)) => Ok(handed),
    }
}

/// The Wi-Fi driver's control device, and what the maker's helper reports once the driver has its calibration.
pub const WIFI_CONTROL: &str = "/dev/wmtWifi";
pub const CALIBRATED_PROPERTY: (&str, &str) = ("vendor.mtk.nvram.ready", "1");
/// Where MediaTek's phones keep the radio's calibration, the file that may name another one than `WIFI` in
/// it, and the file that may give another hardware address (all as the open helper of LineageOS,
/// `android_hardware_mediatek/wlan/wlan_assistant`, and the maker's own on the reference phone read them).
/// Each as a place only Lumen makes (a mount point), then the names below it: the folders are walked without
/// following a link, so a maker's program that can write there cannot lead init to another file.
const CALIBRATION_DIR: (&str, [&str; 2]) = ("/mnt/vendor/nvdata", ["APCFG", "APRDEB"]);
const CALIBRATION_NAME: (&str, [&str; 2]) = ("/data", ["vendor", "nvramwifi"]);
const ADDRESS: (&str, [&str; 2]) = ("/data", ["vendor", "macwifi"]);
/// No calibration file is near this size (the reference phone's: 2050 bytes).
const CALIBRATION_MOST: u64 = 64 * 1024;

/// A hardware address written as `aa:bb:cc:dd:ee:ff`.
pub fn address(text: &str) -> Option<[u8; 6]> {
    let mut out = [0u8; 6];
    let mut parts = text.trim().split(':');
    for b in &mut out {
        *b = parts
            .next()
            .filter(|p| p.len() == 2 && p.bytes().all(|c| c.is_ascii_hexdigit()))
            .and_then(|p| u8::from_str_radix(p, 16).ok())?;
    }
    parts.next().is_none().then_some(out)
}

/// What the Wi-Fi driver is sent: its command, then the calibration file without its last 2 bytes (a
/// checksum), which must be whole blocks of 256; `address` replaces the 6 bytes at 4. The file is foreign
/// bytes.
pub fn calibration_message(file: &[u8], address: Option<[u8; 6]>) -> Option<Vec<u8>> {
    let data = file.get(..file.len().checked_sub(2)?)?;
    if data.is_empty() || data.len() % 256 != 0 {
        return None;
    }
    let mut data = data.to_vec();
    if let Some(a) = address {
        data.get_mut(4..10)?.copy_from_slice(&a);
    }
    let mut message = b"WR-BUF:NVRAM".to_vec();
    message.append(&mut data);
    Some(message)
}

/// Gives the Wi-Fi driver the radio's calibration (D116), which a helper of the maker's does on Android: one
/// write to the driver's control device. The bytes sent, or why not (then the maker's helper runs).
/// The maker's helper stays to send the file again when it changes; nothing on Lumen changes it.
pub fn calibrate() -> Result<usize, String> {
    use std::io::Write;
    // These files lie where the maker's own programs may write: only plain files are read, links and pipes
    // refused, none past a small size.
    let shown = |(root, parts): (&str, [&str; 2])| format!("{root}/{}", parts.join("/"));
    let small = |(root, parts): (&str, [&str; 2])| {
        lsys::read_plain_under(std::path::Path::new(root), &parts, 256)
            .map(|b| String::from_utf8_lossy(&b).into_owned())
    };
    let name = match small(CALIBRATION_NAME) {
        Ok(n) if !n.trim().is_empty() => n.trim().to_string(),
        Ok(_) => "WIFI".to_string(),
        Err(e) if e.kind() == io::ErrorKind::NotFound => "WIFI".to_string(),
        Err(e) => return Err(format!("{}: {e}", shown(CALIBRATION_NAME))),
    };
    let (root, [first, second]) = CALIBRATION_DIR;
    let path = format!("{}/{name}", shown(CALIBRATION_DIR));
    // The name is one more step of the walk: a name with a `/` or `..` in it is refused there.
    let file = lsys::read_plain_under(std::path::Path::new(root), &[first, second, &name], CALIBRATION_MOST)
        .map_err(|e| format!("{path}: {e}"))?;
    let other = match small(ADDRESS) {
        Ok(text) => Some(address(&text).ok_or_else(|| format!("{} holds no hardware address", shown(ADDRESS)))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("{}: {e}", shown(ADDRESS))),
    };
    let message =
        calibration_message(&file, other).ok_or_else(|| format!("{path}: {} bytes is no calibration", file.len()))?;
    let mut dev =
        std::fs::OpenOptions::new().write(true).open(WIFI_CONTROL).map_err(|e| format!("{WIFI_CONTROL}: {e}"))?;
    // One write: the driver takes a command whole.
    match dev.write(&message) {
        Ok(n) if n == message.len() => Ok(n),
        Ok(n) => Err(format!("{WIFI_CONTROL} took {n} of {} bytes", message.len())),
        Err(e) => Err(format!("{WIFI_CONTROL}: {e}")),
    }
}

/// The chip's number as the maker's programs read it from the property.
pub fn chip_value(chip: u32) -> String {
    format!("0x{chip:04x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The heads of the reference phone's four files (their first 32 bytes).
    fn real(order_address_part: [u8; 8]) -> Vec<u8> {
        let mut b = b"2011131412010000ALPS\x8a\x00\x8a\x00".to_vec();
        b.extend(order_address_part);
        b
    }

    fn files() -> Vec<(String, Head)> {
        [
            ("soc1_0_patch_mcu_1_1_hdr.bin", [0x11, 0xc0, 0x01, 0x00, 0x1c, 0x06, 0xff, 0xff]),
            ("soc1_0_ram_bt_1_1_hdr.bin", [0x11, 0x00, 0x08, 0xf0, 0, 0, 0, 0]),
            ("soc1_0_ram_mcu_1_1_hdr.bin", [0x11, 0x00, 0x00, 0xf0, 0, 0, 0, 4]),
            ("soc1_0_ram_wifi_1_1_hdr.bin", [0x11, 0x00, 0x14, 0xf0, 0, 0, 0, 3]),
        ]
        .map(|(n, tail)| (n.to_string(), head(&real(tail)).unwrap()))
        .to_vec()
    }

    #[test]
    fn the_reference_phones_files_are_handed_over_as_the_kernel_logged_them() {
        let roms = roms(&files(), 0x8a00).unwrap();
        let seen: Vec<(u32, [u8; 3], &str)> = roms.iter().map(|e| (e.number, e.address, e.name.as_str())).collect();
        // The kernel's log of the maker's run: Bluetooth at 0x80000, Wi-Fi at 0x140000, the chip's own at 0.
        assert_eq!(
            seen,
            [
                (0, [0x00, 0x08, 0xf0], "soc1_0_ram_bt_1_1_hdr.bin"),
                (4, [0x00, 0x00, 0xf0], "soc1_0_ram_mcu_1_1_hdr.bin"),
                (3, [0x00, 0x14, 0xf0], "soc1_0_ram_wifi_1_1_hdr.bin"),
            ]
        );
        let patches = patches(&files(), 0x8a00).unwrap();
        assert_eq!(
            patches,
            [Entry { number: 1, address: [0xc0, 0x01, 0x00], name: "soc1_0_patch_mcu_1_1_hdr.bin".into() }]
        );
        let record = patches[0].record().unwrap();
        assert_eq!(&record[..8], [1, 0, 0, 0, 0, 0xc0, 0x01, 0x00]);
        assert_eq!(&record[8..36], b"soc1_0_patch_mcu_1_1_hdr.bin");
        assert!(record[36..].iter().all(|b| *b == 0));
    }

    #[test]
    fn broken_and_foreign_files_are_no_firmware() {
        assert_eq!(head(b""), None);
        assert_eq!(head(&real([0x11, 0, 0, 0xf0, 0, 0, 0, 0])[..31]), None);
        assert_eq!(head(&[0xff; 64]), None);
        assert_eq!(head(b"coex_wmt_ant_mode=1\n\nwmt_gps_lna_pin=0\n"), None);
        // Another chip version's files are not this chip's.
        assert!(roms(&files(), 0x8a10).is_err());
        assert!(patches(&files(), 0x8a10).is_err());
        assert!(roms(&[], 0x8a00).is_err());
    }

    #[test]
    fn firmware_of_two_chips_in_one_folder_is_not_guessed() {
        let mut two = files();
        two.push(("soc2_0_ram_bt_1_1_hdr.bin".into(), head(&real([0x11, 0, 0x08, 0xf0, 0, 0, 0, 0])).unwrap()));
        assert!(roms(&two, 0x8a00).unwrap_err().contains("both for part 0"));
        two.push(("soc2_0_patch_mcu_1_1_hdr.bin".into(), head(&real([0x11, 0xc0, 1, 0, 0, 0, 0, 0])).unwrap()));
        assert!(patches(&two, 0x8a00).unwrap_err().contains("both patch 1"));
        // Two of two patches are taken in their order; one of two is not enough.
        let pair = |tails: &[u8]| -> Vec<(String, Head)> {
            tails.iter().map(|t| (format!("x_patch_{t:x}"), head(&real([*t, 0, 0, 0, 0, 0, 0, 0])).unwrap())).collect()
        };
        let both = patches(&pair(&[0x22, 0x21]), 0x8a00).unwrap();
        assert_eq!(both.iter().map(|e| e.number).collect::<Vec<_>>(), [1, 2]);
        assert!(patches(&pair(&[0x21]), 0x8a00).is_err());
        assert!(patches(&pair(&[0x23]), 0x8a00).is_err());
        let long = Entry { number: 1, address: [0; 3], name: "n".repeat(256) };
        assert_eq!(long.record(), None);
    }

    #[test]
    fn the_calibration_is_sent_as_the_makers_helper_sends_it() {
        // 2048 bytes of calibration and 2 of checksum, as on the reference phone: 2060 bytes go to the driver.
        let file: Vec<u8> = (0..2050u32).map(|i| i as u8).collect();
        let message = calibration_message(&file, None).unwrap();
        assert_eq!(message.len(), 2060);
        assert_eq!(&message[..12], b"WR-BUF:NVRAM");
        assert_eq!(&message[12..], &file[..2048]);
        let other = calibration_message(&file, address("02:00:00:aa:bb:cc\n")).unwrap();
        assert_eq!(&other[16..22], [0x02, 0, 0, 0xaa, 0xbb, 0xcc]);
        assert_eq!((&other[12..16], &other[22..]), (&message[12..16], &message[22..]));
    }

    #[test]
    fn a_broken_calibration_or_address_is_not_sent() {
        for len in [0usize, 1, 2, 3, 257, 2049, 2051] {
            assert_eq!(calibration_message(&vec![0; len], None), None, "{len} bytes");
        }
        assert!(calibration_message(&[0; 258], None).is_some());
        for text in [
            "",
            "02:00:00:aa:bb",
            "02:00:00:aa:bb:cc:dd",
            "02-00-00-aa-bb-cc",
            "0g:00:00:aa:bb:cc",
            "+2:00:00:aa:bb:cc",
            "2:0:0:a:b:c",
        ] {
            assert_eq!(address(text), None, "{text:?}");
        }
    }

    #[test]
    fn the_power_request_is_read_from_the_makers_command_line() {
        let argv = |s: &str| s.split(' ').map(String::from).collect::<Vec<_>>();
        assert_eq!(power_request(&argv("/vendor/bin/wmt_launcher -p /vendor/firmware/ -o 1")), ON);
        assert_eq!(power_request(&argv("/vendor/bin/wmt_launcher -p /vendor/firmware/")), ON_WHERE_KEPT);
        assert_eq!(power_request(&argv("/vendor/bin/wmt_launcher -o 0")), ON_WHERE_KEPT);
        assert_eq!(power_request(&argv("/vendor/bin/wmt_launcher -o")), ON_WHERE_KEPT);
    }

    #[test]
    fn the_chip_is_written_as_the_makers_programs_read_it() {
        assert_eq!(chip_value(0x6765), "0x6765");
        assert_eq!(chip_value(0x279), "0x0279");
    }
}
