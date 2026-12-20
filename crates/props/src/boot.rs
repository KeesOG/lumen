//! Vendor edge (D78): what the bootloader hands over, as `androidboot.X=V` words on the kernel command line and in
//! bootconfig (`/proc/bootconfig`, `X = "V"` lines). This module is the one reader of them; the rest of Lumen asks
//! [`Boot`] in its own terms. The text is the bootloader's (foreign): every word is checked, nothing indexes it.

use std::fs;

const PREFIX: &str = "androidboot.";

/// The bootloader's handover, in Lumen's terms.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Boot {
    /// The phone's serial number.
    pub serial: Option<String>,
    /// Booted from the second slot (`_b`) of an A/B phone. A-only phones: false.
    pub second_slot: bool,
    /// The phone was turned on by a charger (cable or wireless), not by the power key.
    pub by_charger: bool,
    /// The slot suffix (`_a`, `_b`) of an A/B phone; None on an A-only phone.
    pub slot_suffix: Option<String>,
    /// The partition that holds the logical partitions' table when it is not one named `super` (phones that got
    /// dynamic partitions by an update: the table sits at the start of an old partition, `system`).
    pub super_partition: Option<String>,
    /// The controllers the phone's own storage sits on, as pieces of a device path (`soc/1d84000.ufshc`); empty
    /// when the bootloader names none. Only partitions on these are the phone's `vendor`, `super`, `userdata`…
    pub boot_devices: Vec<String>,
    /// What the bootloader says it checked before starting this system; None when it says nothing.
    pub start_check: Option<StartCheck>,
}

/// The bootloader's check of the system it started (Android's verified-boot state, read here only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartCheck {
    /// Locked; the start was checked against the maker's key.
    MakerKey,
    /// Locked; the start was checked against a key set on this phone, not the maker's.
    OwnKey,
    /// Unlocked: the bootloader starts whatever is written to the phone.
    Open,
    /// The check failed and the bootloader started the system anyway.
    Failed,
}

impl Boot {
    /// Read the kernel command line and bootconfig. Missing files read as empty.
    pub fn read() -> Boot {
        Boot::parse(&handover())
    }

    /// From the text of the command line and bootconfig together.
    pub fn parse(text: &str) -> Boot {
        let mut b = Boot::default();
        let (mut state, mut lock) = (None, None);
        for (k, v) in pairs(text) {
            match k {
                "serialno" if !v.is_empty() => b.serial = Some(v.to_string()),
                "slot_suffix" | "slot" => {
                    let slot = v.trim_start_matches('_');
                    b.second_slot = slot == "b";
                    b.slot_suffix = matches!(slot, "a" | "b").then(|| format!("_{slot}"));
                }
                "super_partition" if !v.is_empty() => b.super_partition = Some(v.to_string()),
                "boot_devices" => {
                    let piece =
                        |d: &&str| !d.is_empty() && d.split('/').all(|c| !c.is_empty() && c != "." && c != "..");
                    b.boot_devices = v.split(',').map(str::trim).filter(piece).map(str::to_string).collect();
                }
                "verifiedbootstate" => state = Some(v),
                "vbmeta.device_state" => lock = Some(v),
                "mode" => b.by_charger |= v == "charger",
                // The first part of the boot reason names what turned the phone on.
                "bootreason" => {
                    b.by_charger |= matches!(v.split(',').next(), Some("usb" | "charger" | "wireless"));
                }
                _ => {}
            }
        }
        b.start_check = start_check(state, lock);
        b
    }
}

/// The verified-boot state says the most; bootloaders that name only the lock (AVB's device state) say less:
/// locked means the start is checked (whose key is not said). An open lock wins over any state: never hidden.
fn start_check(state: Option<&str>, lock: Option<&str>) -> Option<StartCheck> {
    let by_state = match state {
        Some("green") => Some(StartCheck::MakerKey),
        Some("yellow") => Some(StartCheck::OwnKey),
        Some("orange") => Some(StartCheck::Open),
        Some("red") => Some(StartCheck::Failed),
        _ => None,
    };
    match lock {
        Some("unlocked") => Some(StartCheck::Open),
        Some("locked") => by_state.or(Some(StartCheck::MakerKey)),
        _ => by_state,
    }
}

/// The kernel command line and bootconfig, joined.
pub fn handover() -> String {
    fs::read_to_string("/proc/cmdline").unwrap_or_default()
        + "\n"
        + &fs::read_to_string("/proc/bootconfig").unwrap_or_default()
}

/// Every `androidboot.X=V` as (X, V), quotes taken off. Bootconfig's `X = "V"` reads the same.
pub fn pairs(text: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut words = text.split_whitespace().peekable();
    std::iter::from_fn(move || {
        while let Some(w) = words.next() {
            let Some(rest) = w.strip_prefix(PREFIX) else { continue };
            let (k, v) = match rest.split_once('=') {
                Some((k, v)) => (k, v),
                // Bootconfig: `X = "V"` as three words.
                None if words.peek() == Some(&"=") => {
                    words.next();
                    (rest, words.next().unwrap_or(""))
                }
                None => continue,
            };
            if !k.is_empty() {
                return Some((k, v.trim_matches('"')));
            }
        }
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bootloaders_check_of_the_start() {
        let check = |t: &str| Boot::parse(t).start_check;
        assert_eq!(check("androidboot.verifiedbootstate=green"), Some(StartCheck::MakerKey));
        assert_eq!(check("androidboot.verifiedbootstate=yellow"), Some(StartCheck::OwnKey));
        assert_eq!(check("androidboot.verifiedbootstate=orange"), Some(StartCheck::Open));
        assert_eq!(check("androidboot.verifiedbootstate=red"), Some(StartCheck::Failed));
        assert_eq!(check("androidboot.verifiedbootstate=purple"), None);
        assert_eq!(check("console=ttyS0 quiet"), None);
        // Only the lock named: unlocked is open; locked is checked, the key not said.
        assert_eq!(check("androidboot.vbmeta.device_state=unlocked"), Some(StartCheck::Open));
        assert_eq!(check("androidboot.vbmeta.device_state=locked"), Some(StartCheck::MakerKey));
        // Both named, in either order: the verified-boot state wins, but an open lock is never hidden by it.
        assert_eq!(
            check("androidboot.vbmeta.device_state=locked androidboot.verifiedbootstate=yellow"),
            Some(StartCheck::OwnKey)
        );
        assert_eq!(
            check("androidboot.verifiedbootstate=yellow androidboot.vbmeta.device_state=locked"),
            Some(StartCheck::OwnKey)
        );
        assert_eq!(
            check("androidboot.verifiedbootstate=green androidboot.vbmeta.device_state=unlocked"),
            Some(StartCheck::Open)
        );
        assert_eq!(check("androidboot.verifiedbootstate = \"green\"\n"), Some(StartCheck::MakerKey), "bootconfig");
    }

    #[test]
    fn handover_from_cmdline_and_bootconfig() {
        let b = Boot::parse("console=ttyS0 androidboot.serialno=0123 androidboot.slot_suffix=_b quiet");
        assert_eq!(
            b,
            Boot {
                serial: Some("0123".into()),
                second_slot: true,
                by_charger: false,
                slot_suffix: Some("_b".into()),
                super_partition: None,
                boot_devices: vec![],
                start_check: None,
            }
        );
        let b = Boot::parse("androidboot.slot_suffix=_a androidboot.super_partition=system");
        assert_eq!(
            (b.slot_suffix.as_deref(), b.super_partition.as_deref(), b.second_slot),
            (Some("_a"), Some("system"), false)
        );
        let b = Boot::parse("androidboot.mode = \"charger\"\nandroidboot.slot = \"a\"\n");
        assert!(b.by_charger && !b.second_slot && b.serial.is_none());
        // From the reference phone and the corpus (Galaxy S24, a Qualcomm phone); odd pieces are dropped.
        let b = Boot::parse("androidboot.boot_devices=bootdevice,11230000.mmc");
        assert_eq!(b.boot_devices, ["bootdevice", "11230000.mmc"]);
        let b = Boot::parse("androidboot.boot_devices = \"soc/1d84000.ufshc\"");
        assert_eq!(b.boot_devices, ["soc/1d84000.ufshc"]);
        assert!(Boot::parse("androidboot.boot_devices=,../x,a//b,.").boot_devices.is_empty());
        assert!(Boot::parse("androidboot.bootreason=usb").by_charger);
        assert!(Boot::parse("androidboot.bootreason=charger,usb").by_charger);
        assert!(!Boot::parse("androidboot.bootreason=reboot androidboot.mode=normal").by_charger);
        assert!(!Boot::parse("androidboot.bootreason=kernel_panic,usbhub").by_charger);
    }

    #[test]
    fn broken_handover() {
        for bad in
            ["", "androidboot.", "androidboot.=x", "androidboot.mode", "androidboot.mode =", "= = =", "\u{0}\u{ff}"]
        {
            assert_eq!(Boot::parse(bad), Boot::default(), "{bad:?}");
        }
        assert_eq!(pairs("androidboot.serialno=").collect::<Vec<_>>(), [("serialno", "")]);
        assert_eq!(Boot::parse("androidboot.serialno=").serial, None);
    }
}
