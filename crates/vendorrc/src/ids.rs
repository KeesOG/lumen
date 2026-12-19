//! The names vendor files use for users, groups and capabilities, as numbers.
//!
//! Users and groups: Android's fixed ids (AOSP `android_filesystem_config.h`, through Android 16 (AOSP main, 2026-12); any vendor may
//! name any of them), then the `name:x:id:…` lines of the passwd and group files the partitions ship (vendor ids,
//! 2900–2999 and 5000–5999, live only there), then a plain number.

/// The fixed ids from 1000 up, in order; "" marks an id Android leaves unassigned.
#[rustfmt::skip]
const FROM_1000: [&str; 96] = [
    "system", "radio", "bluetooth", "graphics", "input", "audio", "camera", "log", "compass", "mount",
    "wifi", "adb", "install", "media", "dhcp", "sdcard_rw", "vpn", "keystore", "usb", "drm",
    "mdnsr", "gps", "", "media_rw", "mtp", "", "drmrpc", "nfc", "sdcard_r", "clat",
    "loop_radio", "mediadrm", "package_info", "sdcard_pics", "sdcard_av", "sdcard_all", "logd", "shared_relro", "dbus", "tlsdate",
    "mediaex", "audioserver", "metrics_coll", "metricsd", "webserv", "debuggerd", "mediacodec", "cameraserver", "firewall", "trunks",
    "nvram", "dns", "dns_tether", "webview_zygote", "vehicle_network", "media_audio", "media_video", "media_image", "tombstoned", "media_obb",
    "ese", "ota_update", "automotive_evs", "lowpan", "hsm", "reserved_disk", "statsd", "incidentd", "secure_element", "lmkd",
    "llkd", "iorapd", "gpu_service", "network_stack", "gsid", "fsverity_cert", "credstore", "external_storage", "ext_data_rw", "ext_obb_rw",
    "context_hub", "virtualizationservice", "artd", "uwb", "thread_network", "diced", "dmesgd", "jc_weaver", "jc_strongbox", "jc_identitycred",
    "sdk_sandbox", "security_log_writer", "prng_seeder", "uprobestats", "cros_ec", "mmd",
];

/// The fixed ids outside that run.
const OTHERS: [(&str, u32); 19] = [
    ("root", 0),
    ("shell", 2000),
    ("cache", 2001),
    ("diag", 2002),
    ("net_bt_admin", 3001),
    ("net_bt", 3002),
    ("inet", 3003),
    ("net_raw", 3004),
    ("net_admin", 3005),
    ("net_bw_stats", 3006),
    ("net_bw_acct", 3007),
    // Android 10 and older (the Bluetooth stack's group); vendors of that age still name it.
    ("net_bt_stack", 3008),
    ("readproc", 3009),
    ("wakelock", 3010),
    ("uhid", 3011),
    ("readtracefs", 3012),
    ("virtualmachine", 3013),
    ("everybody", 9997),
    ("misc", 9998),
];

/// `oem_<id>`: Android's own name for a vendor id that no passwd file names (bionic), in the vendor ranges only.
fn oem(name: &str) -> Option<u32> {
    let id: u32 = name.strip_prefix("oem_")?.parse().ok()?;
    ((2900..=2999).contains(&id) || (5000..=5999).contains(&id)).then_some(id)
}

/// The ids for names no file states (D100): between Android's network groups (3000s) and the vendor block that
/// starts at 5000, where Android defines nothing.
const PRIVATE: std::ops::RangeInclusive<u32> = 4000..=4999;

fn fixed(name: &str) -> Option<u32> {
    if name.is_empty() {
        return None;
    }
    if name == "nobody" {
        return Some(9999);
    }
    FROM_1000
        .iter()
        .position(|n| *n == name)
        .map(|i| 1000u32.saturating_add(i as u32))
        .or_else(|| OTHERS.iter().find(|(n, _)| *n == name).map(|&(_, id)| id))
}

/// User and group names → ids.
#[derive(Clone, Debug, Default)]
pub struct Names {
    shipped: Vec<(String, u32)>,
}

impl Names {
    /// The fixed ids plus the passwd and group files of the system partitions, vendor and odm.
    pub fn android() -> Names {
        Names::under(std::path::Path::new("/"))
    }

    /// As [`Names::android`] with the phone's partitions under `root`.
    pub fn under(root: &std::path::Path) -> Names {
        let mut n = Names::default();
        for part in ["system", "system_ext", "product", "vendor", "odm"] {
            for f in ["passwd", "group"] {
                if let Ok(t) = std::fs::read_to_string(root.join(part).join("etc").join(f)) {
                    n.add_file(&t);
                }
            }
        }
        n
    }

    /// `name:password:id:…` lines.
    pub fn add_file(&mut self, text: &str) {
        for line in text.lines() {
            let f: Vec<&str> = line.split(':').collect();
            if let [name, _, id, ..] = f.as_slice()
                && let Ok(id) = id.trim().parse()
            {
                self.shipped.push((name.trim().to_string(), id));
            }
        }
    }

    /// The names and ids the partitions' passwd and group files define.
    pub fn shipped(&self) -> impl Iterator<Item = (&str, u32)> {
        self.shipped.iter().map(|(n, id)| (n.as_str(), *id))
    }

    /// Whether `id` is one of Android's fixed ids.
    pub fn is_fixed(id: u32) -> bool {
        id == 9999
            || id.checked_sub(1000).and_then(|i| FROM_1000.get(i as usize)).is_some_and(|n| !n.is_empty())
            || OTHERS.iter().any(|&(_, o)| o == id)
    }

    /// The id of `name` as the phone states it: Android's fixed list, the partitions' files, `oem_<id>`, a number.
    pub fn stated(&self, name: &str) -> Option<u32> {
        fixed(name)
            .or_else(|| self.shipped.iter().find(|(n, _)| n == name).map(|&(_, id)| id))
            .or_else(|| oem(name))
            .or_else(|| name.parse().ok())
    }

    /// The id of a user or group name. A name the phone states no id for (a maker compiled it into that phone's
    /// own Android: corpus, `aoad` on Pixels, `bridge_rw` on a Samsung) gets a private one (D100): from a block
    /// Android leaves unused, worked out from the name alone (the same in every process and on every boot), never
    /// an id the phone's files give to another name. So a service that names the group and a device rule that
    /// names it still meet, and nobody else holds it.
    pub fn id(&self, name: &str) -> Option<u32> {
        self.stated(name).or_else(|| self.private(name))
    }

    /// The private id [`Names::id`] gives `name`; None for a text that is not a name.
    pub fn private(&self, name: &str) -> Option<u32> {
        let mut bytes = name.bytes();
        let first = bytes.next().is_some_and(|b| b.is_ascii_lowercase() || b == b'_');
        let rest = bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if !first || !rest || name.len() > 32 || name.starts_with("oem_") {
            return None;
        }
        // FNV-1a over the name picks the place in the block; a place a file of the phone took is stepped over.
        let hash = name.bytes().fold(0x811c_9dc5u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193));
        let size = PRIVATE.end().saturating_sub(*PRIVATE.start()).saturating_add(1);
        let first = hash.checked_rem(size)?;
        (0..size)
            .filter_map(|step| first.saturating_add(step).checked_rem(size))
            .map(|place| PRIVATE.start().saturating_add(place))
            .find(|id| !self.shipped.iter().any(|(_, taken)| taken == id))
    }

    /// Whether `name` has no stated id and so gets a private one.
    pub fn is_private(&self, name: &str) -> bool {
        self.stated(name).is_none() && self.private(name).is_some()
    }
}

/// Linux's capability numbers, in order.
#[rustfmt::skip]
const CAPS: [&str; 41] = [
    "CHOWN", "DAC_OVERRIDE", "DAC_READ_SEARCH", "FOWNER", "FSETID", "KILL", "SETGID", "SETUID", "SETPCAP",
    "LINUX_IMMUTABLE", "NET_BIND_SERVICE", "NET_BROADCAST", "NET_ADMIN", "NET_RAW", "IPC_LOCK", "IPC_OWNER",
    "SYS_MODULE", "SYS_RAWIO", "SYS_CHROOT", "SYS_PTRACE", "SYS_PACCT", "SYS_ADMIN", "SYS_BOOT", "SYS_NICE",
    "SYS_RESOURCE", "SYS_TIME", "SYS_TTY_CONFIG", "MKNOD", "LEASE", "AUDIT_WRITE", "AUDIT_CONTROL", "SETFCAP",
    "MAC_OVERRIDE", "MAC_ADMIN", "SYSLOG", "WAKE_ALARM", "BLOCK_SUSPEND", "AUDIT_READ", "PERFMON", "BPF",
    "CHECKPOINT_RESTORE",
];

/// A capability's number from its script name (`SYS_NICE`, `CAP_` optional, any case).
pub fn capability(name: &str) -> Option<u32> {
    let up = name.to_ascii_uppercase();
    let bare = up.strip_prefix("CAP_").unwrap_or(&up);
    CAPS.iter().position(|c| *c == bare).map(|i| i as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        let mut n = Names::default();
        n.add_file("vendor_thing::2901:\nbroken\nvendor_x:x:5003:5003::/:/bin/sh\n");
        let id = |s| n.id(s);
        assert_eq!(id("root"), Some(0));
        // From the corpus (Pixel 1): a name Android itself gives vendor ids, and a group of Android 10 and older.
        assert_eq!(id("oem_2901"), Some(2901));
        assert_eq!(id("oem_5999"), Some(5999));
        // Outside the vendor ranges `oem_` names nothing, and no private id either (the form is Android's own).
        assert_eq!((id("oem_0"), id("oem_1000"), id("oem_3000"), id("oem_x")), (None, None, None, None));
        assert_eq!(id("net_bt_stack"), Some(3008));
        assert_eq!((id("mmd"), id("virtualmachine")), (Some(1095), Some(3013)));
        assert_eq!(id("system"), Some(1000));
        assert_eq!(id("graphics"), Some(1003));
        assert_eq!(id("wifi"), Some(1010));
        assert_eq!(id("media_rw"), Some(1023));
        assert_eq!(id("drmrpc"), Some(1026));
        assert_eq!(id("gpu_service"), Some(1072));
        assert_eq!(id("uprobestats"), Some(1093));
        assert_eq!(id("uhid"), Some(3011));
        assert_eq!(id("nobody"), Some(9999));
        assert_eq!(id("vendor_thing"), Some(2901));
        assert_eq!(id("vendor_x"), Some(5003));
        assert_eq!(id("1234"), Some(1234));
        assert_eq!(id(""), None);
    }

    #[test]
    fn a_name_no_file_states_gets_a_private_id() {
        let mut n = Names::default();
        // From the corpus: `aoad` (Pixel 6 and 9), `bridge_rw` (Samsung A21s).
        let (a, b) = (n.id("aoad").unwrap(), n.id("bridge_rw").unwrap());
        assert!(PRIVATE.contains(&a) && PRIVATE.contains(&b) && a != b);
        assert_eq!(n.id("aoad"), Some(a), "the same every time");
        assert!(n.is_private("aoad") && !n.is_private("system") && !n.is_private("1234"));
        assert!(!Names::is_fixed(a));
        // An id a file of the phone gives to another name is not handed out twice.
        n.add_file(&format!("vendor_odd:x:{a}:\n"));
        let moved = n.id("aoad").unwrap();
        assert!(moved != a && PRIVATE.contains(&moved));
        assert_eq!(n.id("vendor_odd"), Some(a));
        // Texts that are no names get nothing.
        let long = "a".repeat(33);
        for bad in ["", "Root", "a b", "../x", "a\0", "9lives", "-x", long.as_str(), "naïve"] {
            assert_eq!(n.id(bad), None, "{bad:?}");
        }
        // Every place taken: no id, no endless search.
        let mut full = Names::default();
        for id in PRIVATE {
            full.add_file(&format!("v{id}:x:{id}:\n"));
        }
        assert_eq!(full.id("aoad"), None);
    }

    #[test]
    fn capabilities() {
        assert_eq!(capability("CHOWN"), Some(0));
        assert_eq!(capability("SYS_NICE"), Some(23));
        assert_eq!(capability("cap_net_admin"), Some(12));
        assert_eq!(capability("BLOCK_SUSPEND"), Some(36));
        assert_eq!(capability("CHECKPOINT_RESTORE"), Some(40));
        assert_eq!(capability("FLY"), None);
    }
}
