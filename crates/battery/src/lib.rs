//! The battery (D67), from the kernel's standard `power_supply` class (`/sys/class/power_supply/*`), which every
//! phone's kernel has: one supply of type `Battery`, and the supplies that feed it (`Mains`, `USB`, `Wireless`,
//! ...), online or not. Changes come as kernel uevents of subsystem `power_supply`: read again then.
//!
//! Some vendors split their battery driver in two: the kernel half reports no charge until the vendor's userspace
//! half runs (D68: Lumen starts it, from the vendor's own script). Which one is read from the kernel's own
//! answers, never from a phone name ([`driver_half`]).
//!
//! sysfs text comes from the kernel, but is parsed as if it were foreign: every value is optional and checked.

// init links this crate: a panic here is a kernel panic (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use std::fs;
use std::path::{Path, PathBuf};

/// Where the kernel lists power supplies.
pub const CLASS: &str = "/sys/class/power_supply";

/// What the battery is doing, as the kernel says (`POWER_SUPPLY_STATUS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Charging,
    Discharging,
    /// Plugged in, but not charging (a full battery held, or charging paused, e.g. too hot).
    NotCharging,
    Full,
    Unknown,
}

/// The battery as the kernel reports it now.
#[derive(Clone, Debug, PartialEq)]
pub struct Battery {
    /// Charge, 0–100; None while the kernel knows none (e.g. a driver half not running yet).
    pub percent: Option<u8>,
    pub status: Status,
    /// A supply that feeds the battery (mains, USB, wireless...) is online.
    pub plugged: bool,
    /// `POWER_SUPPLY_HEALTH` as the kernel writes it ("Good", "Overheat", "Cold", "Dead", ...).
    pub health: Option<String>,
    /// Degrees Celsius.
    pub temp_c: Option<f32>,
}

impl Battery {
    /// Charge at or under which the user is warned.
    pub const LOW: u8 = 15;
    /// Charge at or under which the warning is urgent.
    pub const CRITICAL: u8 = 5;

    /// Charging or full on power: the charge is not going down.
    pub fn on_power(&self) -> bool {
        self.plugged || matches!(self.status, Status::Charging | Status::Full)
    }

    /// Low and not on power: the user should plug in.
    pub fn low(&self) -> bool {
        !self.on_power() && self.percent.is_some_and(|p| p <= Self::LOW)
    }

    /// Empty: the kernel says 0% and nothing feeds the battery (Android's rule for turning off, D71). An unknown
    /// charge (a gauge not ready) is never empty.
    pub fn empty(&self) -> bool {
        !self.on_power() && self.percent == Some(0)
    }

    /// Health that is not good (None for "Good", "Unknown" or none reported).
    pub fn bad_health(&self) -> Option<&str> {
        self.health.as_deref().filter(|h| !matches!(*h, "Good" | "Unknown" | ""))
    }
}

/// `KEY=VALUE` lines of a sysfs `uevent` file: the value of `POWER_SUPPLY_<key>`.
pub fn field<'a>(uevent: &'a str, key: &str) -> Option<&'a str> {
    uevent.lines().find_map(|l| l.strip_prefix("POWER_SUPPLY_")?.strip_prefix(key)?.strip_prefix('=')).map(str::trim)
}

fn number(uevent: &str, key: &str) -> Option<i64> {
    field(uevent, key)?.parse().ok()
}

/// The battery from one battery supply's uevent text and whether any feeding supply is online.
pub fn parse(uevent: &str, plugged: bool) -> Battery {
    let status = match field(uevent, "STATUS") {
        Some("Charging") => Status::Charging,
        Some("Discharging") => Status::Discharging,
        Some("Not charging") => Status::NotCharging,
        Some("Full") => Status::Full,
        _ => Status::Unknown,
    };
    // -1 (or anything out of range) means the kernel does not know.
    let percent = number(uevent, "CAPACITY").filter(|p| (0..=100).contains(p)).map(|p| p as u8);
    // Tenths of a degree; out of a battery's physical range: no reading.
    let temp_c = number(uevent, "TEMP").filter(|t| (-400..=1500).contains(t)).map(|t| t as f32 / 10.0);
    let health = field(uevent, "HEALTH").filter(|h| !h.is_empty() && h.len() <= 32).map(str::to_string);
    Battery { percent, status, plugged, health, temp_c }
}

/// The power supplies under `root` ([`CLASS`] on a phone): (directory, type).
fn supplies(root: &Path) -> Vec<(PathBuf, String)> {
    let Ok(dir) = fs::read_dir(root) else { return vec![] };
    let mut out: Vec<(PathBuf, String)> = dir
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            let ty = fs::read_to_string(p.join("type")).ok()?;
            Some((p, ty.trim().to_string()))
        })
        .collect();
    out.sort();
    out
}

/// The battery under `root` ([`CLASS`] on a phone), or None when the phone reports none.
pub fn read(root: &Path) -> Option<Battery> {
    let all = supplies(root);
    let (dir, _) = all.iter().find(|(_, ty)| ty == "Battery")?;
    let text = fs::read_to_string(dir.join("uevent")).ok()?;
    let plugged = all
        .iter()
        .filter(|(_, ty)| ty != "Battery")
        .any(|(d, _)| fs::read_to_string(d.join("online")).is_ok_and(|o| o.trim() == "1"));
    Some(parse(&text, plugged))
}

/// Whether a kernel uevent ("ACTION@DEVPATH\0KEY=VALUE\0...") is about a power supply.
pub fn is_power_event(msg: &[u8]) -> bool {
    msg.split(|b| *b == 0).any(|f| f == b"SUBSYSTEM=power_supply")
}

/// The userspace half of a battery driver the kernel waits for, as the vendor program's file name, or None when the
/// battery's kernel driver is whole. Read from the kernel's own interface to it, never from a phone name:
///
/// - MediaTek's gauge (`mtk_battery`): the battery device has `FG_daemon_disable` (the kernel's switch for the
///   vendor's `fuelgauged`, which runs the gauge algorithm and hands the kernel its charge); 0 = it waits for it.
pub fn driver_half(root: &Path) -> Option<&'static str> {
    supplies(root).into_iter().filter(|(_, ty)| ty == "Battery").find_map(|(dir, _)| {
        let off = fs::read_to_string(dir.join("device/FG_daemon_disable")).ok()?;
        (off.trim() == "0").then_some("fuelgauged")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MTK: &str = "POWER_SUPPLY_NAME=battery\nPOWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_HEALTH=Good\n\
        POWER_SUPPLY_PRESENT=1\nPOWER_SUPPLY_CAPACITY=-1\nPOWER_SUPPLY_TEMP=238\n";

    #[test]
    fn a_battery_without_a_charge_yet() {
        let b = parse(MTK, true);
        assert_eq!(b.percent, None, "-1: the kernel knows none");
        assert_eq!(b.status, Status::Charging);
        assert_eq!(b.health.as_deref(), Some("Good"));
        assert_eq!(b.bad_health(), None);
        assert_eq!(b.temp_c, Some(23.8));
        assert!(b.on_power() && !b.low());
    }

    #[test]
    fn empty_only_at_zero_and_off_power() {
        let t = "POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY=0\n";
        assert!(parse(t, false).empty());
        assert!(!parse(t, true).empty(), "plugged in");
        assert!(!parse("POWER_SUPPLY_STATUS=Charging\nPOWER_SUPPLY_CAPACITY=0\n", false).empty(), "charging");
        assert!(!parse("POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY=1\n", false).empty());
        assert!(!parse("POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY=-1\n", false).empty(), "unknown");
    }

    #[test]
    fn low_only_off_power() {
        let t = "POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY=12\n";
        assert!(parse(t, false).low());
        assert!(!parse(t, true).low(), "plugged in");
        assert!(!parse("POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY=16\n", false).low());
        let full = parse("POWER_SUPPLY_STATUS=Full\nPOWER_SUPPLY_CAPACITY=100\n", false);
        assert!(full.on_power() && full.percent == Some(100));
    }

    #[test]
    fn broken_text_gives_no_values() {
        for t in [
            "",
            "garbage",
            "POWER_SUPPLY_CAPACITY=101\nPOWER_SUPPLY_TEMP=99999",
            "POWER_SUPPLY_CAPACITY=x\nPOWER_SUPPLY_TEMP=",
            "POWER_SUPPLY_CAPACITY\nPOWER_SUPPLY_STATUS",
            "POWER_SUPPLY_CAPACITY=99999999999999999999999",
            "\0\0POWER_SUPPLY_HEALTH=\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}\u{fffd}",
        ] {
            let b = parse(t, false);
            assert_eq!((b.percent, b.temp_c, b.status), (None, None, Status::Unknown), "{t:?}");
            assert!(b.health.is_none(), "{t:?}");
        }
        // A key that only starts like another is not it.
        assert_eq!(field("POWER_SUPPLY_CAPACITY_LEVEL=Normal\n", "CAPACITY"), None);
    }

    #[test]
    fn power_events_are_told_apart() {
        assert!(is_power_event(
            b"change@/devices/platform/battery/power_supply/battery\0ACTION=change\0SUBSYSTEM=power_supply\0"
        ));
        assert!(!is_power_event(b"add@/devices/x\0SUBSYSTEM=input\0"));
        assert!(!is_power_event(b"SUBSYSTEM=power_supply_x"));
        assert!(!is_power_event(b""));
    }

    /// A fake sysfs: the MediaTek layout seen on the reference phone.
    fn tree(daemon_off: Option<&str>) -> PathBuf {
        let root = std::env::temp_dir().join(format!("battery-test-{}-{daemon_off:?}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let bat = root.join("battery");
        fs::create_dir_all(bat.join("device")).unwrap();
        fs::write(bat.join("type"), "Battery\n").unwrap();
        fs::write(bat.join("uevent"), MTK.replace("=-1", "=57").replace("Charging", "Discharging")).unwrap();
        if let Some(v) = daemon_off {
            fs::write(bat.join("device/FG_daemon_disable"), v).unwrap();
        }
        for (name, online) in [("ac", "0"), ("usb", "0")] {
            fs::create_dir_all(root.join(name)).unwrap();
            fs::write(root.join(name).join("type"), if name == "ac" { "Mains\n" } else { "USB\n" }).unwrap();
            fs::write(root.join(name).join("online"), format!("{online}\n")).unwrap();
        }
        root
    }

    #[test]
    fn reads_the_battery_and_its_feeds() {
        let root = tree(Some("0\n"));
        let b = read(&root).unwrap();
        assert_eq!((b.percent, b.status, b.plugged), (Some(57), Status::Discharging, false));
        fs::write(root.join("usb/online"), "1\n").unwrap();
        assert!(read(&root).unwrap().plugged);
        assert_eq!(driver_half(&root), Some("fuelgauged"));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(read(&root), None, "no supplies");
    }

    #[test]
    fn a_whole_driver_needs_no_half() {
        for off in [None, Some("1\n"), Some("junk")] {
            let root = tree(off);
            assert_eq!(driver_half(&root), None, "{off:?}");
            fs::remove_dir_all(&root).unwrap();
        }
    }
}
