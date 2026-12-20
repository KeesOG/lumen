//! The vendor's fstab (Android's `fstab.<hardware>`): which partitions the vendor mounts where. Lumen reads it for
//! the vendor's own data partitions under [`VENDOR_DATA`] (calibration, the phone's MAC addresses: MediaTek
//! nvdata/nvcfg/protect, Qualcomm persist), which it mounts read-only for the vendor's drivers and helpers (D79).
//!
//! The file is the vendor's (foreign): malformed lines are skipped, never a panic.
use std::path::{Path, PathBuf};

/// Where Treble vendors mount their own data partitions.
pub const VENDOR_DATA: &str = "/mnt/vendor/";
/// Where Android looks for the fstab, by hardware name.
const DIRS: [&str; 2] = ["/odm/etc", "/vendor/etc"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The partition's name (`nvdata`), from a `…/by-name/<name>` device.
    pub partition: String,
    pub mount_point: String,
    pub fs_type: String,
}

/// The vendor's fstab, found by the hardware names (`ro.hardware`, `ro.boot.hardware.platform`, as Android's
/// init tries them).
pub fn find(hardware: &[&str]) -> Option<PathBuf> {
    find_in(Path::new("/"), hardware)
}

/// As [`find`] with the phone's partitions under `root`.
pub fn find_in(root: &Path, hardware: &[&str]) -> Option<PathBuf> {
    DIRS.iter()
        .flat_map(|d| hardware.iter().map(move |h| root.join(d.trim_start_matches('/')).join(format!("fstab.{h}"))))
        .find(|p| p.is_file())
}

/// The data partitions the vendor mounts under [`VENDOR_DATA`], with a filesystem (not raw `emmc` areas).
pub fn vendor_data(text: &str) -> Vec<Entry> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let (dev, mp, fs) = (w.next()?, w.next()?, w.next()?);
            let partition = dev.rsplit_once("/by-name/")?.1;
            let name_ok = !partition.is_empty() && !partition.contains('/') && partition != "." && partition != "..";
            // The place ends up in a mount's option text (the writable copy's layers): none of its separators.
            let plain = |s: &str| !s.contains([',', ':', '\\', '=']);
            let under = mp.strip_prefix(VENDOR_DATA).is_some_and(|r| !r.is_empty() && !r.split('/').any(|c| c == ".."));
            let under = under && plain(mp) && plain(partition);
            (name_ok && under && fs != "emmc" && fs != "swap").then(|| Entry {
                partition: partition.to_string(),
                mount_point: mp.to_string(),
                fs_type: fs.to_string(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_data_partitions() {
        let t = "# c\n\
            system /system ext4 ro wait,avb\n\
            /dev/block/platform/bootdevice/by-name/userdata /data ext4 noatime wait\n\
            /dev/block/platform/bootdevice/by-name/nvdata /mnt/vendor/nvdata ext4 noatime wait,check\n\
            /dev/block/platform/bootdevice/by-name/persist /mnt/vendor/persist ext4 noatime wait\n\
            /dev/block/platform/bootdevice/by-name/nvram /nvram emmc defaults defaults\n\
            /dev/block/by-name/x /mnt/vendor/raw emmc defaults defaults\n";
        let v = vendor_data(t);
        assert_eq!(v.iter().map(|e| e.partition.as_str()).collect::<Vec<_>>(), ["nvdata", "persist"]);
        assert_eq!(v[0].mount_point, "/mnt/vendor/nvdata");
    }

    #[test]
    fn broken_lines() {
        for l in [
            "/dev/block/by-name/a",
            "/dev/block/by-name/a /mnt/vendor/a",
            "/dev/block/by-name/ /mnt/vendor/a ext4",
            "/dev/block/by-name/.. /mnt/vendor/a ext4",
            "/dev/block/by-name/a /mnt/vendor/ ext4",
            "/dev/block/by-name/a /mnt/vendor/../data ext4",
            "/dev/block/sda1 /mnt/vendor/a ext4",
            "/dev/block/by-name/a /mnt/vendorx ext4",
            "/dev/block/by-name/a /mnt/vendor/a,upperdir=/x ext4",
            "/dev/block/by-name/a /mnt/vendor/a:/data ext4",
            "/dev/block/by-name/a,b /mnt/vendor/a ext4",
        ] {
            assert!(vendor_data(l).is_empty(), "{l}");
        }
    }
}
