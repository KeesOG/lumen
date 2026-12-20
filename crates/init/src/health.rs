//! The phone's health report (D111): init answers the shell's `health` request with the protections this phone
//! has and has not, from what init itself holds, and the system's numbers from the kernel.
//!
//! Every level comes from a fact read here, never from the phone's name. What init cannot read is not reported:
//! the screen shows it as "not known" (`health::Report::level`).
use health::{Fact, Item, Level, Numbers, Report};
use std::fs;

/// What init saw: the report is made from this alone ([`report`]), so each case is tested without a phone.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Seen {
    /// The data header's guard and layer; None in try mode (data in memory) or with no Lumen header.
    pub data: Option<(crate::userdata::Guard, crate::userdata::Layer)>,
    pub pin: bool,
    /// Kernel switches set, not in this kernel, refused ([`crate::harden::apply`]); None: not run.
    pub switches: Option<(usize, usize, usize)>,
    /// What one PIN guess costs an attacker in seconds, and whether guessing needs this phone
    /// ([`crate::userdata::guess_seconds`]).
    pub guess: Option<(f64, bool)>,
    /// The guard's own hardware counts wrong PINs (`KeyGuard::limits_guesses`): no guard Lumen has does yet.
    pub chip_counts: bool,
    /// A development system: the bridge is open (D42).
    pub dev_build: bool,
    /// Developer mode is on for this boot (D62).
    pub developer: bool,
    pub kernel: String,
    /// What the bootloader says it checked before starting this system ([`props::Boot::start_check`]).
    pub start: Option<props::StartCheck>,
    /// The maker's security patch level as its build properties state it (`YYYY-MM-DD`, foreign text).
    pub patch: Option<String>,
}

/// "December 2020" from a patch level `2020-12-05`; anything else is no date.
fn patch_month(v: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let mut parts = v.trim().split('-');
    let (year, month) = (parts.next()?, parts.next()?);
    let day = parts.next()?;
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if parts.next().is_some() || !digits(year, 4) || !digits(month, 2) || !digits(day, 2) {
        return None;
    }
    let name = MONTHS.get(month.parse::<usize>().ok()?.checked_sub(1)?)?;
    Some(format!("{name} {year}"))
}

pub fn report(s: &Seen) -> Vec<Item> {
    use crate::userdata::{Guard, Layer};
    let item = |fact, level, detail: String| Item { fact, level, detail };
    let mut v = vec![];
    let layer = |l: Layer| match l {
        Layer::DmCrypt => "AES-256-XTS over the whole data partition (dm-crypt)",
        Layer::Fscrypt => "AES-256-XTS per file (fscrypt)",
    };
    match s.data {
        Some((Guard::None, l)) => {
            v.push(item(Fact::Encryption, Level::Weak, format!("{}; the key is stored as it is", layer(l))))
        }
        Some((_, l)) => v.push(item(Fact::Encryption, Level::Has, layer(l).into())),
        None => v.push(item(
            Fact::Encryption,
            Level::Missing,
            "data is kept in memory, or the partition has no Lumen header".into(),
        )),
    }
    v.push(item(Fact::Pin, if s.pin { Level::Has } else { Level::Missing }, String::new()));
    // What a PIN's length is worth here: the time to try them all at this phone's cost of a guess.
    let worth = s.guess.map(|(secs, here)| {
        let all = health::every_pin(secs);
        if here {
            format!("Trying every PIN, on this phone only: {all}.")
        } else {
            format!("Trying every PIN on other computers: {all}.")
        }
    });
    if let Some((g, _)) = s.data {
        let (level, detail) = match g {
            Guard::Keymaster => (Level::Has, "Wrapped by a key that never leaves the phone's secure world (TEE)."),
            Guard::Chip => (Level::Has, "Wrapped under the PIN through the chip's own key engine, with Argon2id."),
            Guard::Pin => (Level::Weak, "Wrapped under the PIN with Argon2id; no hardware key Lumen can use here."),
            Guard::None => (Level::Missing, "No hardware keystore and no PIN."),
        };
        let worth = worth.clone().filter(|_| matches!(g, Guard::Chip | Guard::Pin));
        let parts: Vec<String> = [Some(detail.to_string()), worth].into_iter().flatten().collect();
        v.push(item(Fact::KeyHardware, level, parts.join(" ")));
    }
    // The count of wrong PINs: a chip's own (nothing skips it), or the system's in the data header (D61), which
    // holds on the screen but not against someone who starts their own system on the phone.
    let erase = format!("The {}th wrong PIN in a row erases the key", crate::userdata::WIPE_AT);
    let limit = match (s.pin, s.chip_counts) {
        (false, _) => (Level::Missing, String::new()),
        (true, true) => (Level::Has, format!("{erase}; a secure chip keeps the count.")),
        (true, false) => {
            (Level::Weak, format!("{erase}; the system keeps the count, no chip does. {}", worth.unwrap_or_default()))
        }
    };
    v.push(item(Fact::GuessLimit, limit.0, limit.1.trim().to_string()));
    // The start: what the bootloader says it checked. Lumen checks its own programs and the maker's partitions
    // (dm-verity, from the signed ramdisk) at every start, but with the lock open the start itself can be
    // replaced by anyone holding the phone. A bootloader that says nothing: not reported (not known).
    if let Some(check) = s.start {
        use props::StartCheck;
        let (level, detail) = match check {
            StartCheck::MakerKey => {
                (Level::Has, "Bootloader locked: it starts only a system signed by the maker's key.")
            }
            StartCheck::OwnKey => {
                (Level::Has, "Bootloader locked: it starts only a system signed by a key set on this phone.")
            }
            StartCheck::Open => (
                Level::Weak,
                "Bootloader unlocked: it starts whatever is written to the phone. Lumen checks its programs at \
                 every start, but not the start itself.",
            ),
            StartCheck::Failed => (Level::Missing, "The bootloader's check failed, and it started the system anyway."),
        };
        v.push(item(Fact::VerifiedStart, level, detail.into()));
    }
    v.push(item(Fact::Sandbox, Level::Has, "own user, namespaces, a system-call filter and limits per app".into()));
    v.push(item(Fact::SignedApps, Level::Has, "signature checked at install, every block checked when read".into()));
    if let Some((set, absent, refused)) = s.switches {
        let level = match (set, absent, refused) {
            (0, _, _) => Level::Missing,
            (_, 0, 0) => Level::Has,
            _ => Level::Weak,
        };
        v.push(item(Fact::KernelSwitches, level, format!("{set} set, {absent} not in this kernel, {refused} refused")));
    }
    if !s.kernel.is_empty() {
        let patch = s.patch.as_deref().and_then(patch_month).map(|m| format!(" The maker's last security fixes: {m}."));
        v.push(item(Fact::Kernel, Level::Weak, format!("Linux {}.{}", s.kernel, patch.unwrap_or_default())));
    }
    let bridge = match (s.dev_build, s.developer) {
        (true, _) => (Level::Missing, "development system: the bridge answers any computer"),
        (false, true) => (Level::Weak, "computers you allowed can run programs until restart"),
        (false, false) => (Level::Has, ""),
    };
    v.push(item(Fact::Bridge, bridge.0, bridge.1.into()));
    v
}

/// A `Name:   123 kB` line of /proc/meminfo.
fn meminfo(text: &str, name: &str) -> Option<u64> {
    let l = text.lines().find(|l| l.strip_prefix(name).is_some_and(|r| r.starts_with(':')))?;
    l.split_whitespace().nth(1)?.parse().ok()
}

/// The warmest thermal zone, in thousandths of a degree. A zone's driver may say anything: only values a phone
/// can have (above freezing, under 150 degrees) count.
fn warmest(zones: impl Iterator<Item = String>) -> Option<u64> {
    zones.filter_map(|t| t.trim().parse::<u64>().ok()).filter(|t| (1_000..150_000).contains(t)).max()
}

fn numbers() -> Numbers {
    let mem = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let space = lsys::fs_space_kib("/data").ok();
    let uptime = fs::read_to_string("/proc/uptime").ok();
    let zones = fs::read_dir("/sys/class/thermal").into_iter().flatten().flatten();
    let temps = zones.filter_map(|z| fs::read_to_string(z.path().join("temp")).ok());
    let procs = fs::read_dir("/proc").into_iter().flatten().flatten();
    // Programs: processes with a program file. The kernel's own threads are listed in /proc too and have none.
    let procs = procs
        .filter(|e| e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit())))
        .filter(|e| fs::read_link(e.path().join("exe")).is_ok())
        .count();
    Numbers {
        memory_kib: meminfo(&mem, "MemTotal"),
        memory_free_kib: meminfo(&mem, "MemAvailable"),
        storage_kib: space.map(|s| s.0),
        storage_free_kib: space.map(|s| s.1),
        uptime_s: uptime.and_then(|u| u.split('.').next()?.trim().parse().ok()),
        warmest_mc: warmest(temps),
        processes: Some(procs as u64),
    }
}

/// What this phone is like now.
fn see() -> Seen {
    let data = match crate::userdata::look() {
        Ok((crate::userdata::Found::Lumen(h), _)) if !crate::try_mode() => Some((h.guard, h.layer)),
        _ => None,
    };
    Seen {
        data,
        pin: matches!(crate::userdata::ask(), Ok(crate::userdata::Ask::Pin { .. })),
        guess: Some(crate::userdata::guess_seconds()),
        chip_counts: false,
        switches: crate::harden::applied(),
        dev_build: cfg!(feature = "dev"),
        developer: std::path::Path::new(lumproto::auth::DEV_DIR).exists(),
        kernel: fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim().to_string(),
        start: props::Boot::read().start_check,
        // Vendor edge (D78): the maker's own patch level, the vendor partition's first (Android 9 on), else
        // the one of the maker's system (older vendors state none of their own).
        patch: ["ro.vendor.build.security_patch", "ro.build.version.security_patch"]
            .into_iter()
            .find_map(vendorrc::props::prop),
    }
}

/// The reply's lines.
pub fn lines() -> Vec<String> {
    Report { items: report(&see()), numbers: numbers() }.lines()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::userdata::{Guard, Layer};

    fn level(s: &Seen, f: Fact) -> Level {
        Report { items: report(s), numbers: Numbers::default() }.level(f)
    }

    #[test]
    fn each_level_follows_what_was_seen() {
        let good = Seen {
            data: Some((Guard::Chip, Layer::DmCrypt)),
            pin: true,
            switches: Some((9, 0, 0)),
            kernel: "6.12.1".into(),
            ..Seen::default()
        };
        for f in [Fact::Encryption, Fact::Pin, Fact::KeyHardware, Fact::Sandbox, Fact::KernelSwitches, Fact::Bridge] {
            assert_eq!(level(&good, f), Level::Has, "{f:?}");
        }
        // The count of wrong PINs is "on" only where a chip keeps it; kept by the system it is weak, and the
        // page says what the PIN's length is worth.
        assert_eq!(level(&good, Fact::GuessLimit), Level::Weak);
        assert_eq!(level(&Seen { chip_counts: true, ..good.clone() }, Fact::GuessLimit), Level::Has);
        let timed = Seen { guess: Some((1.0, true)), ..good.clone() };
        let r = Report { items: report(&timed), numbers: Numbers::default() };
        let d = &r.item(Fact::GuessLimit).unwrap().detail;
        assert!(d.contains("no chip does") && d.contains("on this phone only: 4 digits 2 h, 6 digits 11 days"), "{d}");
        assert!(d.len() <= health::MAX_DETAIL && r.item(Fact::KeyHardware).unwrap().detail.len() <= health::MAX_DETAIL);
        assert_eq!(Report::parse(&r.lines()), r, "nothing is cut on the way to the shell");
        // Never claimed: a start the bootloader says nothing about, and a kernel that gets fixes from Lumen.
        assert_eq!((level(&good, Fact::VerifiedStart), level(&good, Fact::Kernel)), (Level::Unknown, Level::Weak));
        // The start, as the bootloader tells it: locked is on (either key), open is weak, a failed check missing.
        use props::StartCheck;
        let start = |c| level(&Seen { start: Some(c), ..good.clone() }, Fact::VerifiedStart);
        assert_eq!(
            [StartCheck::MakerKey, StartCheck::OwnKey, StartCheck::Open, StartCheck::Failed].map(start),
            [Level::Has, Level::Has, Level::Weak, Level::Missing]
        );
        // The maker's patch level, said as a month; a broken one is left out, never shown as it came.
        let patched = |p: &str| {
            let r =
                Report { items: report(&Seen { patch: Some(p.into()), ..good.clone() }), numbers: Numbers::default() };
            r.item(Fact::Kernel).unwrap().detail.clone()
        };
        assert_eq!(patched("2020-12-05"), "Linux 6.12.1. The maker's last security fixes: December 2020.");
        for broken in ["2020-13-05", "2020-00-01", "20-12-05", "2020-12", "2020-12-05-1", "\u{1b}[2J", ""] {
            assert_eq!(patched(broken), "Linux 6.12.1.", "{broken:?}");
        }
        let open = Report {
            items: report(&Seen { start: Some(StartCheck::Open), ..good.clone() }),
            numbers: Numbers::default(),
        };
        assert!(open.item(Fact::VerifiedStart).unwrap().detail.len() <= health::MAX_DETAIL);
        // A phone with no hardware key Lumen can use: said as weak, not hidden.
        let floor = Seen { data: Some((Guard::Pin, Layer::Fscrypt)), ..good.clone() };
        assert_eq!((level(&floor, Fact::KeyHardware), level(&floor, Fact::Encryption)), (Level::Weak, Level::Has));
        // No PIN and no keystore: the data is scrambled under a key anyone can read.
        let open = Seen { data: Some((Guard::None, Layer::DmCrypt)), pin: false, ..good.clone() };
        let l = |f| level(&open, f);
        assert_eq!(
            (l(Fact::Encryption), l(Fact::Pin), l(Fact::KeyHardware), l(Fact::GuessLimit)),
            (Level::Weak, Level::Missing, Level::Missing, Level::Missing)
        );
        // Try mode: nothing is stored scrambled, and the key's guard is not known.
        let tried = Seen { data: None, pin: false, ..good.clone() };
        assert_eq!(
            (level(&tried, Fact::Encryption), level(&tried, Fact::KeyHardware)),
            (Level::Missing, Level::Unknown)
        );
        // Switches: some absent is weak, none set is missing, not run is not known.
        let sw = |s| level(&Seen { switches: s, ..good.clone() }, Fact::KernelSwitches);
        assert_eq!(
            (sw(Some((7, 2, 0))), sw(Some((8, 0, 1))), sw(Some((0, 9, 0))), sw(None)),
            (Level::Weak, Level::Weak, Level::Missing, Level::Unknown)
        );
        // The bridge: a development system is open whatever the switch says.
        let b = |dev_build, developer| level(&Seen { dev_build, developer, ..good.clone() }, Fact::Bridge);
        assert_eq!((b(true, false), b(true, true), b(false, true)), (Level::Missing, Level::Missing, Level::Weak));
    }

    #[test]
    fn numbers_from_the_kernel_are_checked() {
        let mem = "MemTotal:        3958000 kB\nMemFree: 1 kB\nMemAvailable:    3700000 kB\nMemTotalX: 7 kB\nBroken\n";
        assert_eq!((meminfo(mem, "MemTotal"), meminfo(mem, "MemAvailable")), (Some(3_958_000), Some(3_700_000)));
        assert_eq!(
            (meminfo(mem, "Mem"), meminfo("MemTotal: many kB", "MemTotal"), meminfo("", "MemTotal")),
            (None, None, None)
        );
        // Zones that say nothing a phone can have are left out: negative, zero, whole degrees, a stuck 65535000.
        let z = |v: &[&str]| warmest(v.iter().map(|s| s.to_string()));
        assert_eq!(z(&["31500\n", "-274000", "0", "45", "65535000", "x", "38250"]), Some(38_250));
        assert_eq!(z(&["-1", ""]), None);
    }
}
