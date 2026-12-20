//! /dev from sysfs, for kernels without devtmpfs: every device the kernel registered has
//! /sys/dev/{char,block}/MAJ:MIN/uevent with MAJOR, MINOR, DEVNAME (+ DEVMODE, PARTNAME). Devices that appear
//! later (uinput, USB, hotplugged hardware) arrive as kernel uevents; `hotplug` applies them the same way.

use std::fs;
use std::io;
use std::os::unix::fs::symlink;

/// A node name the kernel could give, relative to /dev: no empty, `.` or `..` component, not absolute. Checked even
/// for the kernel's own events (sysfs and uevents are both read here), so a bad name can never leave /dev.
fn node_name(n: &str) -> bool {
    !n.is_empty() && n.split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Where under /dev a device's node goes: the kernel's DEVNAME, placed by the platform's subsystem directories
/// ([`vendorrc::ueventd::SUBSYSTEMS`]: framebuffers in /dev/graphics, where the vendor's composer opens them).
fn dev_name(get: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let name = get("DEVNAME")?;
    Some(vendorrc::ueventd::node_name(get("SUBSYSTEM").as_deref(), &name, get("DEVPATH").as_deref()))
}

/// One device node from a uevent's KEY=VALUE pairs; returns (node made, by-name link made).
fn add(get: &dyn Fn(&str) -> Option<String>, kind: u32) -> io::Result<(bool, bool)> {
    let (Some(ma), Some(mi), Some(name)) = (get("MAJOR"), get("MINOR"), dev_name(get)) else {
        return Ok((false, false));
    };
    if !node_name(&name) {
        return Err(io::Error::other(format!("bad device name {name:?}")));
    }
    // Try mode (D108): the storage's raw-command devices that ask for no capability (`bsg`: UFS and SCSI
    // transport commands) get no node at all, so nothing can open them.
    if crate::try_mode() && get("SUBSYSTEM").as_deref() == Some("bsg") {
        return Ok((false, false));
    }
    // Installed (D115): a whole disk of the phone's own storage gets no node. Partitions are opened by name;
    // the disk as a whole would be a way around their read-only hold (and cannot be held read-only itself:
    // newer kernels then refuse writes to every partition on it, Lumen's data too). Only where the bootloader
    // names the phone's storage, so a card or USB disk is never taken for it.
    if kind == lsys::S_IFBLK
        && !crate::try_mode()
        && get("DEVTYPE").as_deref() == Some("disk")
        && get("DEVPATH").is_some_and(|p| whole_disk_hidden(&p, boot_devices()))
    {
        return Ok((false, false));
    }
    let (Ok(ma), Ok(mi)) = (ma.parse(), mi.parse()) else { return Ok((false, false)) };
    let perm = get("DEVMODE").and_then(|m| u32::from_str_radix(&m, 8).ok()).unwrap_or(0o600);
    let path = format!("/dev/{name}");
    if let Some((parent, _)) = path.rsplit_once('/') {
        fs::create_dir_all(parent)?;
    }
    let node = lsys::make_node(&path, kind, perm, ma, mi).is_ok();
    // Try mode: the phone's storage is held read-only from the moment its node exists, before anyone can open it.
    if node && kind == lsys::S_IFBLK && crate::try_mode() && get("DEVPATH").is_some_and(|p| hardware(&p)) {
        lock(&path);
    }
    // Installed: every partition of the phone's storage but the ones Lumen keeps its own data on is held
    // read-only from the moment its node exists (D115). The vendor's daemons run as root and some are made to
    // write the maker's calibration partitions; Lumen's own writers lift the hold for their one write.
    if node
        && kind == lsys::S_IFBLK
        && !crate::try_mode()
        && get("DEVPATH").is_some_and(|p| hardware(&p))
        && get("PARTNAME").is_some_and(|p| !keeps_writable(&p, &props::Boot::read()))
    {
        lock(&path);
    }
    if node {
        changed();
    }
    // Once storage is up the ueventd rules are known: a node made after that gets its owner and mode at once.
    if node && let Some(r) = crate::hal::RULES.get() {
        let _ = r.apply("/dev", &name);
    }
    let mut link = false;
    // A partition gets its by-name link only on the phone's own storage (where the bootloader names it): a card
    // or USB disk with a partition called `vendor` or `userdata` must never stand in for the phone's (S: an
    // attacker with a card would hand init its own system files).
    let own = get("DEVPATH").is_some_and(|path| on_boot_device(&path, boot_devices()));
    if let Some(part) = get("PARTNAME").filter(|p| own && node_name(p) && !p.contains('/')) {
        fs::create_dir_all("/dev/block/by-name")?;
        link = symlink(&path, format!("/dev/block/by-name/{part}")).is_ok();
        if link {
            changed();
        }
    }
    Ok((node, link))
}

/// `../../devices/platform/soc/x` (a link in /sys/dev/block) as the kernel's device path `/devices/platform/soc/x`.
fn sysfs_devpath(link: &str) -> Option<String> {
    let rest = link.trim_start_matches("../");
    (rest.starts_with("devices/") && !rest.split('/').any(|c| c == "..")).then(|| format!("/{rest}"))
}

/// The bootloader's storage controllers, read once.
fn boot_devices() -> &'static [String] {
    static DEVICES: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    DEVICES.get_or_init(|| props::Boot::read().boot_devices)
}

/// Whether the device at sysfs `path` (`/devices/platform/soc/1d84000.ufshc/host0/…/sda/sda7`) sits on one of
/// `boot`'s controllers. A bootloader that names none (older phones) leaves every disk in.
fn on_boot_device(path: &str, boot: &[String]) -> bool {
    boot.is_empty() || boot.iter().any(|b| path.contains(&format!("/{b}/")))
}

/// Whether the disk at sysfs `path` is the phone's own storage by the bootloader's word.
fn whole_disk_hidden(path: &str, boot: &[String]) -> bool {
    hardware(path) && !boot.is_empty() && on_boot_device(path, boot)
}

/// Whether the device at sysfs `path` is hardware (a disk, a partition, a card) and not one the kernel makes up
/// in memory (zram, loop, device-mapper: `/devices/virtual/…`).
fn hardware(path: &str) -> bool {
    !path.starts_with("/devices/virtual/")
}

/// Lumen's own data.
const DATA_PARTITION: &str = "userdata";
/// Where a phone with dynamic partitions keeps their table, when the bootloader names no other.
const SUPER: &str = "super";

/// Whether partition `name` stays writable when installed: Lumen's data, and the partition the logical
/// partitions are mapped from (the kernel refuses a writable mapping over a read-only device, and Lumen's
/// programs are written through one).
fn keeps_writable(name: &str, boot: &props::Boot) -> bool {
    let slot = boot.slot_suffix.as_deref().unwrap_or_default();
    let is = |base: &str| name == base || (!slot.is_empty() && name.strip_prefix(base) == Some(slot));
    is(DATA_PARTITION) || is(boot.super_partition.as_deref().unwrap_or(SUPER))
}

/// The storage devices try mode holds read-only: (locked and confirmed by the kernel, those that failed).
static LOCKED: std::sync::Mutex<(usize, Vec<String>)> = std::sync::Mutex::new((0, Vec::new()));

/// Makes the block device read-only in the kernel and reads the state back.
fn lock(path: &str) {
    let done = lsys::block_read_only(path).and_then(|()| lsys::block_is_read_only(path));
    let mut l = LOCKED.lock().unwrap_or_else(|p| p.into_inner());
    match done {
        Ok(true) => l.0 += 1,
        Ok(false) => l.1.push(format!("{path}: the kernel did not keep it")),
        Err(e) => l.1.push(format!("{path}: {e}")),
    }
}

/// What try mode locked so far, for the log.
pub fn locked_report() -> String {
    let l = LOCKED.lock().unwrap_or_else(|p| p.into_inner());
    let failed = if l.1.is_empty() { String::new() } else { format!("; NOT locked: {}", l.1.join(", ")) };
    format!("{} storage devices held read-only by the kernel{failed}", l.0)
}

/// Counts the nodes and by-name links made, so a thread can sleep until the next one.
static LINKS: (std::sync::Mutex<u64>, std::sync::Condvar) = (std::sync::Mutex::new(0), std::sync::Condvar::new());

/// Wakes the threads that wait for a device: something in /dev changed, or a waiter was asked to give up.
pub fn changed() {
    *LINKS.0.lock().unwrap_or_else(|p| p.into_inner()) += 1;
    LINKS.1.notify_all();
}

/// How long init waits for a screen whose driver is a module or is probed in the background.
const DISPLAY_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// The nodes a screen shows up as: fbdev (old kernels; Android's place for it too) or a mode-setting card.
fn display_nodes() -> Vec<String> {
    ["/dev/fb0", "/dev/graphics/fb0", "/dev/dri/card0"].map(String::from).to_vec()
}

/// Opens the screen, waiting for its device first (AUDIT U4): on Google's generic kernel the display driver is a
/// module, loaded after init's first screens want to draw. `give_up` ends the wait early (the splash is told to
/// stop); the caller wakes the wait with [`changed`].
pub fn open_display(give_up: &dyn Fn() -> bool) -> io::Result<Box<dyn display::Display>> {
    let start = std::time::Instant::now();
    let node = wait_until(&display_nodes(), DISPLAY_LIMIT, give_up);
    // A card may be there before its panel is: a driver that learns of its screen after registering (virtual
    // and external screens) reports it with a hotplug event. Each such event (and each new node) is one more
    // try, within the same limit; the count is read before the try, so an event during it is not missed.
    let d = loop {
        let seen = *LINKS.0.lock().unwrap_or_else(|p| p.into_inner());
        let err = match display::open() {
            Ok(d) => break d,
            Err(e) => e,
        };
        let mut now = LINKS.0.lock().unwrap_or_else(|p| p.into_inner());
        while *now == seen {
            let left = DISPLAY_LIMIT.checked_sub(start.elapsed());
            let (Some(left), false) = (left, give_up()) else { return Err(err) };
            now = LINKS.1.wait_timeout(now, left).unwrap_or_else(|p| p.into_inner()).0;
        }
    };
    if let Some(node) = node.filter(|_| start.elapsed() >= std::time::Duration::from_millis(1)) {
        crate::log(&format!("display: {node} appeared after {} ms", start.elapsed().as_millis()));
    }
    Ok(d)
}

/// Waits until one of `paths` exists and returns it; None when none came within `limit`. Storage whose driver is
/// a module, or is probed in the background, registers its partitions some time after init starts; each arrives as
/// a uevent the main loop turns into a node and link (this is called on the worker thread). The wait is for that
/// event; `limit` only bounds it for a phone where the partition never comes.
pub fn wait_for_any(paths: &[String], limit: std::time::Duration) -> Option<String> {
    wait_until(paths, limit, &|| false)
}

/// As [`wait_for_any`]; `give_up` is asked at every change and ends the wait when it says so.
fn wait_until(paths: &[String], limit: std::time::Duration, give_up: &dyn Fn() -> bool) -> Option<String> {
    let start = std::time::Instant::now();
    let mut made = LINKS.0.lock().unwrap_or_else(|p| p.into_inner());
    loop {
        if let Some(p) = paths.iter().find(|p| std::path::Path::new(p).exists()) {
            return Some(p.clone());
        }
        if give_up() {
            return None;
        }
        let left = limit.checked_sub(start.elapsed())?;
        made = LINKS.1.wait_timeout(made, left).unwrap_or_else(|p| p.into_inner()).0;
    }
}

pub fn populate() -> io::Result<(usize, usize)> {
    let (mut nodes, mut links) = (0, 0);
    for (dir, kind) in [("/sys/dev/char", lsys::S_IFCHR), ("/sys/dev/block", lsys::S_IFBLK)] {
        for e in fs::read_dir(dir)?.flatten() {
            let Ok(ev) = fs::read_to_string(e.path().join("uevent")) else { continue };
            // A sysfs uevent file has no SUBSYSTEM or DEVPATH: the device's `subsystem` link and its own path give
            // them, as the kernel puts them in a uevent.
            let link_name = |p: &std::path::Path| fs::read_link(p).ok()?.file_name()?.to_str().map(str::to_string);
            let subsystem = link_name(&e.path().join("subsystem"));
            // The whole path as a uevent gives it (`/devices/…/sda/sda7`): the entry is a link `../../devices/…`,
            // read once (no walk over every folder of the path: that cost 9 ms of start-up on the reference phone).
            let devpath = fs::read_link(e.path()).ok().and_then(|p| sysfs_devpath(p.to_str()?));
            let get = |k: &str| match k {
                "SUBSYSTEM" => subsystem.clone(),
                "DEVPATH" => devpath.clone(),
                _ => ev.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).map(str::to_string),
            };
            // One device that cannot be made (a bad name) does not stop the others.
            let Ok((n, l)) = add(&get, kind) else { continue };
            nodes += n as usize;
            links += l as usize;
        }
    }
    Ok((nodes, links))
}

/// What a kernel uevent asks of /dev.
#[derive(Debug, PartialEq, Eq)]
pub enum Change {
    Add,
    Remove(String),
    /// The kernel asks for firmware `name` through the user helper at /sys`devpath`.
    Firmware {
        name: String,
        devpath: String,
    },
    None,
}

/// Applies one uevent ("ACTION@DEVPATH\0KEY=VALUE\0..."): add → node, remove → unlink.
pub fn apply(msg: &[u8]) -> io::Result<Change> {
    let text = String::from_utf8_lossy(msg);
    let mut fields = text.split('\0');
    if !fields.next().is_some_and(|h| h.contains('@')) {
        return Ok(Change::None); // not a kernel event (libudev messages start with "libudev")
    }
    let pairs: Vec<(&str, &str)> = fields.filter_map(|f| f.split_once('=')).collect();
    let get = |k: &str| pairs.iter().find(|(key, _)| *key == k).map(|(_, v)| v.to_string());
    if get("SUBSYSTEM").as_deref() == Some("firmware")
        && get("ACTION").as_deref() == Some("add")
        && let (Some(name), Some(devpath)) = (get("FIRMWARE"), get("DEVPATH"))
    {
        if !devpath.starts_with('/') || devpath.split('/').any(|c| c == "..") {
            return Err(io::Error::other(format!("bad firmware device path {devpath:?}")));
        }
        return Ok(Change::Firmware { name, devpath });
    }
    let kind = if get("SUBSYSTEM").as_deref() == Some("block") { lsys::S_IFBLK } else { lsys::S_IFCHR };
    match get("ACTION").as_deref() {
        Some("add") => Ok(if add(&get, kind)?.0 { Change::Add } else { Change::None }),
        // A screen was plugged in or found (the kernel's hotplug event): whoever waits for a panel looks again.
        Some("change") if get("SUBSYSTEM").as_deref() == Some("drm") => {
            changed();
            Ok(Change::None)
        }
        Some("remove") => match dev_name(&get) {
            Some(name) if !node_name(&name) => Err(io::Error::other(format!("bad device name {name:?}"))),
            Some(name) => {
                let path = format!("/dev/{name}");
                let _ = fs::remove_file(&path);
                Ok(Change::Remove(path))
            }
            None => Ok(Change::None),
        },
        _ => Ok(Change::None),
    }
}

/// Opened before `populate`, so no device that appears in between is missed.
pub fn listener() -> io::Result<fs::File> {
    Ok(fs::File::from(lsys::uevent_socket()?))
}

/// The kernel's device events, served on a thread of their own (D117): nodes are made and firmware requests
/// answered whatever init's loop is busy with (a driver being loaded there may ask for its firmware and wait
/// for the answer). The loop is told of each event through `tell`.
pub fn serve(sock: fs::File, log: fn(&str), tell: impl Fn() + Send + 'static) -> io::Result<()> {
    std::thread::Builder::new().name("devices".into()).spawn(move || {
        let mut h = Hotplug::new(sock);
        while h.ready(log) {
            if std::mem::take(&mut h.power) {
                crate::battery_changed();
            }
            tell();
        }
    })?;
    Ok(())
}

/// The uevent socket and what its messages are turned into.
pub struct Hotplug {
    pub sock: fs::File,
    /// A power supply changed since the loop last looked (the battery is read then, D71).
    pub power: bool,
    buf: Vec<u8>,
    forged: u64,
}

impl Hotplug {
    pub fn new(sock: fs::File) -> Hotplug {
        Hotplug { sock, power: false, buf: vec![0u8; 8192], forged: 0 }
    }

    /// Waits for one message and handles it; false when the socket broke.
    pub fn ready(&mut self, log: fn(&str)) -> bool {
        match lsys::uevent_recv(&self.sock, &mut self.buf) {
            Ok(None) => {
                // Logged at 1, 2, 4, 8 … so a sender cannot flood the kernel log.
                self.forged += 1;
                if self.forged.is_power_of_two() {
                    log(&format!("uevent: {} messages not from the kernel ignored", self.forged));
                }
            }
            Ok(Some(n)) => {
                let msg = self.buf.get(..n).unwrap_or_default();
                self.power |= battery::is_power_event(msg);
                match apply(msg) {
                    Ok(Change::Add) => {
                        let text = String::from_utf8_lossy(msg);
                        if let Some(d) = text.split('\0').find_map(|f| f.strip_prefix("DEVNAME=")) {
                            log(&format!("/dev/{d} added"));
                        }
                    }
                    Ok(Change::Remove(p)) => log(&format!("{p} removed")),
                    Ok(Change::Firmware { name, devpath }) => {
                        // A one-off thread: it waits for storage, and loading must not hold up the loop.
                        std::thread::spawn(move || log(&crate::vendor::serve_firmware(&name, &devpath)));
                    }
                    Ok(Change::None) => {}
                    Err(e) => log(&format!("uevent: {e}")),
                }
            }
            Err(e) if e.raw_os_error() == Some(105) => log("uevent: buffer overrun, events lost"), // ENOBUFS
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                log(&format!("uevent socket: {e}"));
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_phones_own_whole_disks_are_hidden() {
        let boot = vec!["11230000.mmc".to_string()];
        let own = "/devices/platform/11230000.mmc/mmc_host/mmc0/mmc0:0001/block/mmcblk0";
        let card = "/devices/platform/11240000.mmc/mmc_host/mmc1/mmc1:aaaa/block/mmcblk1";
        assert!(whole_disk_hidden(own, &boot));
        assert!(!whole_disk_hidden(card, &boot), "a card");
        assert!(!whole_disk_hidden("/devices/virtual/block/dm-0", &boot), "made in memory");
        assert!(!whole_disk_hidden(own, &[]), "a bootloader that names no storage: nothing is hidden");
    }

    #[test]
    fn only_lumens_data_and_the_logical_partitions_home_stay_writable() {
        let plain = props::Boot::default();
        for (name, keeps) in [
            ("userdata", true),
            ("super", true),
            ("nvram", false),
            ("proinfo", false),
            ("userdata2", false),
            ("super_b", false),
            ("boot", false),
            ("", false),
        ] {
            assert_eq!(keeps_writable(name, &plain), keeps, "{name}");
        }
        let slotted = props::Boot {
            slot_suffix: Some("_b".into()),
            super_partition: Some("system".into()),
            ..Default::default()
        };
        assert!(keeps_writable("system_b", &slotted) && keeps_writable("userdata", &slotted));
        assert!(!keeps_writable("system_a", &slotted) && !keeps_writable("super", &slotted));
    }

    #[test]
    fn ignores_non_kernel_and_unknown() {
        assert_eq!(apply(b"libudev\0junk").unwrap(), Change::None);
        assert_eq!(apply(b"change@/devices/x\0ACTION=change\0DEVNAME=null").unwrap(), Change::None);
        assert_eq!(apply(b"add@/devices/x\0ACTION=add\0SUBSYSTEM=input").unwrap(), Change::None); // no node
    }

    #[test]
    fn names_stay_inside_dev() {
        assert!(node_name("input/event3") && node_name("null") && node_name("block/mmcblk0p7"));
        for bad in ["", "/etc/x", "../lumen/x", "input/../../x", "a//b", "a/", ".", "a/./b"] {
            assert!(!node_name(bad), "{bad:?}");
        }
        assert!(apply(b"remove@/x\0ACTION=remove\0DEVNAME=../lumen/lumd").is_err());
        assert!(apply(b"add@/x\0ACTION=add\0MAJOR=179\0MINOR=0\0DEVNAME=../x").is_err());
    }

    #[test]
    fn memory_devices_are_not_storage() {
        assert!(hardware("/devices/platform/soc/1d84000.ufshc/host0/target0:0:0/0:0:0:0/block/sda/sda7"));
        assert!(hardware("/devices/pci0000:00/0000:00:05.0/virtio1/block/vda"));
        for made_up in ["/devices/virtual/block/zram0", "/devices/virtual/block/dm-3", "/devices/virtual/block/loop0"] {
            assert!(!hardware(made_up), "{made_up}");
        }
    }

    #[test]
    fn only_the_phones_own_storage_gets_names() {
        let ufs = "/devices/platform/soc/1d84000.ufshc/host0/target0:0:0/0:0:0:0/block/sda/sda7";
        let card = "/devices/platform/soc/8804000.sdhci/mmc_host/mmc1/mmc1:aaaa/block/mmcblk1/mmcblk1p1";
        let boot = ["soc/1d84000.ufshc".to_string()];
        assert!(on_boot_device(ufs, &boot) && !on_boot_device(card, &boot));
        // The reference phone names two; one of them is in its path.
        let mmc = "/devices/platform/11230000.mmc/mmc_host/mmc0/mmc0:0001/block/mmcblk0/mmcblk0p30";
        assert!(on_boot_device(mmc, &["bootdevice".to_string(), "11230000.mmc".to_string()]));
        // A name that only starts or ends like the controller's is another device.
        assert!(!on_boot_device("/devices/platform/x11230000.mmc/block/a/a1", &["11230000.mmc".to_string()]));
        assert!(!on_boot_device("/devices/platform/11230000.mmc2/block/a/a1", &["11230000.mmc".to_string()]));
        // No word from the bootloader: as before.
        assert!(on_boot_device(card, &[]));
        assert_eq!(
            sysfs_devpath("../../devices/platform/a.mmc/block/b/b1").as_deref(),
            Some("/devices/platform/a.mmc/block/b/b1")
        );
        assert_eq!(sysfs_devpath("../../devices/../etc"), None);
        assert_eq!(sysfs_devpath("/etc/passwd"), None);
    }

    #[test]
    fn firmware_request() {
        let msg = b"add@/devices/virtual/firmware/rgx.fw\0ACTION=add\0DEVPATH=/devices/virtual/firmware/rgx.fw\0\
                    SUBSYSTEM=firmware\0FIRMWARE=rgx.fw\0SEQNUM=9";
        let want = Change::Firmware { name: "rgx.fw".into(), devpath: "/devices/virtual/firmware/rgx.fw".into() };
        assert_eq!(apply(msg).unwrap(), want);
        let up = b"add@/x\0ACTION=add\0DEVPATH=/devices/../../lumen\0SUBSYSTEM=firmware\0FIRMWARE=a.fw";
        assert!(apply(up).is_err());
    }

    #[test]
    fn remove_names_node() {
        let msg = b"remove@/devices/virtual/input/input9/event9\0ACTION=remove\0SUBSYSTEM=input\0\
                    MAJOR=13\0MINOR=73\0DEVNAME=input/event9-test-none\0SEQNUM=1";
        assert_eq!(apply(msg).unwrap(), Change::Remove("/dev/input/event9-test-none".into()));
    }
}
