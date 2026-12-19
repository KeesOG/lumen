//! Device node owners and modes from ueventd rules. Vendor daemons drop root before they open their nodes (the
//! composer runs as `system` and opens `/dev/hwbinder`), so the nodes need the owners Android's ueventd gives them:
//! `/dev/<pattern> <mode> <user> <group>` lines, the last matching line winning, no match meaning 0600 root:root.
//! A pattern ending in `*` matches by prefix (across `/`); a `*` elsewhere makes it a shell pattern in which
//! wildcards stop at `/`; without `*` it is matched exactly (`?` and `[` alone are literal), as AOSP's ueventd does.
//!
//! Rules load as [`PLATFORM`] (the nodes every vendor expects the platform to have set: Lumen ships no Android
//! system partition), then each of [`FILES`] that exists, so the vendor's own lines win.
use crate::Names;
use std::os::unix::fs::FileTypeExt;

/// The vendor's and ODM's rule files, in load order.
pub const FILES: [&str; 4] = ["/vendor/ueventd.rc", "/vendor/etc/ueventd.rc", "/odm/ueventd.rc", "/odm/etc/ueventd.rc"];

/// The platform's `subsystem` blocks as AOSP's ueventd.rc has them (Android 8–15): a node of one of these
/// subsystems is made in its directory under the last part of its sysfs path (`devname uevent_devpath`), whatever
/// name the kernel gives. Vendor daemons open these paths: the composer blanks the panel through
/// `/dev/graphics/fb0`. For drm, input, sound and dma_heap the kernel's DEVNAME already gives the same path.
pub const SUBSYSTEMS: &[(&str, &str)] =
    &[("graphics", "graphics"), ("drm", "dri"), ("input", "input"), ("sound", "snd"), ("dma_heap", "dma_heap")];

/// Where under /dev a node goes: `devname` (the kernel's DEVNAME), unless its subsystem has a platform directory,
/// then that directory and the device's own name (the last part of its sysfs path, else of DEVNAME).
pub fn node_name(subsystem: Option<&str>, devname: &str, devpath: Option<&str>) -> String {
    let dir = subsystem.and_then(|s| SUBSYSTEMS.iter().find(|(n, _)| *n == s)).map(|(_, d)| *d);
    let own = devpath.and_then(|p| p.rsplit('/').next()).filter(|b| !b.is_empty());
    match (dir, own.or_else(|| devname.rsplit('/').next())) {
        (Some(dir), Some(base)) if !base.is_empty() => format!("{dir}/{base}"),
        _ => devname.to_string(),
    }
}

/// The platform's nodes as AOSP's own ueventd.rc sets them (Android 8–15; `/dev/ion` from the releases with it).
pub const PLATFORM: &[(&str, u32, &str, &str)] = &[
    ("/dev/null", 0o666, "root", "root"),
    ("/dev/zero", 0o666, "root", "root"),
    ("/dev/full", 0o666, "root", "root"),
    ("/dev/ptmx", 0o666, "root", "root"),
    ("/dev/tty", 0o666, "root", "root"),
    ("/dev/random", 0o666, "root", "root"),
    ("/dev/urandom", 0o666, "root", "root"),
    ("/dev/ashmem*", 0o666, "root", "root"),
    ("/dev/binder", 0o666, "root", "root"),
    ("/dev/hwbinder", 0o666, "root", "root"),
    ("/dev/vndbinder", 0o666, "root", "root"),
    ("/dev/pmsg0", 0o222, "root", "log"),
    ("/dev/dma_heap/system", 0o444, "system", "system"),
    ("/dev/dma_heap/system-uncached", 0o444, "system", "system"),
    ("/dev/dma_heap/system-secure", 0o444, "system", "system"),
    ("/dev/ion", 0o664, "system", "system"),
    ("/dev/sw_sync", 0o660, "system", "system"),
    ("/dev/uhid", 0o660, "uhid", "uhid"),
    ("/dev/uinput", 0o660, "uhid", "uhid"),
    ("/dev/rtc0", 0o640, "system", "system"),
    ("/dev/tty0", 0o660, "root", "system"),
    ("/dev/graphics/*", 0o660, "root", "graphics"),
    ("/dev/dri/*", 0o666, "root", "graphics"),
    ("/dev/input/*", 0o660, "root", "input"),
    ("/dev/v4l-touch*", 0o660, "root", "input"),
    ("/dev/snd/*", 0o660, "system", "audio"),
    ("/dev/bus/usb/*", 0o660, "root", "usb"),
    ("/dev/mtp_usb", 0o660, "root", "mtp"),
    ("/dev/usb_accessory", 0o660, "root", "usb"),
    ("/dev/tun", 0o660, "system", "vpn"),
    ("/dev/ppp", 0o660, "radio", "vpn"),
    ("/dev/hw_random", 0o440, "root", "system"),
    ("/dev/device-mapper", 0o660, "root", "system"),
];

/// Owner and mode of a node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Owner {
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

/// What a node gets with no rule.
pub const DEFAULT: Owner = Owner { mode: 0o600, uid: 0, gid: 0 };

#[derive(Clone, Debug)]
enum Pattern {
    Exact(String),
    Prefix(String),
    Shell(String),
}

impl Pattern {
    fn new(p: &str) -> Pattern {
        match p.split_once('*') {
            None => Pattern::Exact(p.into()),
            Some((head, "")) => Pattern::Prefix(head.into()),
            Some(_) => Pattern::Shell(p.into()),
        }
    }

    fn matches(&self, path: &str) -> bool {
        match self {
            Pattern::Exact(p) => p == path,
            Pattern::Prefix(p) => path.starts_with(p.as_str()),
            Pattern::Shell(p) => shell_match(p.as_bytes(), path.as_bytes()),
        }
    }
}

/// A `[...]` class at the start of `p` (just after its `[`): (matches `c`, length of the class body with its
/// `]`), or `None` when it is not closed.
fn class(p: &[u8], c: u8) -> Option<(bool, usize)> {
    let negate = matches!(p.first(), Some(b'!' | b'^'));
    let mut i = negate as usize;
    let mut hit = false;
    let mut first = true;
    loop {
        let &x = p.get(i)?;
        if x == b']' && !first {
            return Some((hit != negate, i.saturating_add(1)));
        }
        first = false;
        let to = p.get(i.saturating_add(2)).filter(|&&y| y != b']');
        if p.get(i.saturating_add(1)) == Some(&b'-')
            && let Some(&y) = to
        {
            hit |= (x..=y).contains(&c);
            i = i.saturating_add(3);
        } else {
            hit |= x == c;
            i = i.saturating_add(1);
        }
    }
}

/// Shell-pattern match where `*`, `?` and classes never match `/` (fnmatch with FNM_PATHNAME). Backtracks only to
/// the last `*` (enough: a later `*` supersedes an earlier one within a path component).
fn shell_match(p: &[u8], s: &[u8]) -> bool {
    let (mut pi, mut si) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while let Some(&c) = s.get(si) {
        let step = match p.get(pi) {
            Some(b'*') => {
                star = Some((pi.saturating_add(1), si));
                pi = pi.saturating_add(1);
                continue;
            }
            Some(b'?') if c != b'/' => Some(1),
            Some(b'[') if c != b'/' => match class(p.get(pi.saturating_add(1)..).unwrap_or_default(), c) {
                Some((true, n)) => Some(1usize.saturating_add(n)),
                Some((false, _)) => None,
                None => (c == b'[').then_some(1),
            },
            Some(&x) if x == c && x != b'?' && x != b'[' => Some(1),
            _ => None,
        };
        match step {
            Some(n) => {
                pi = pi.saturating_add(n);
                si = si.saturating_add(1);
            }
            None => match star {
                // The last `*` takes one more character, unless that would cross a `/`.
                Some((sp, ss)) if s.get(ss).is_some_and(|&x| x != b'/') => {
                    star = Some((sp, ss.saturating_add(1)));
                    pi = sp;
                    si = ss.saturating_add(1);
                }
                _ => return false,
            },
        }
    }
    p.get(pi..).unwrap_or_default().iter().all(|&b| b == b'*')
}

/// Loaded `/dev` rules, in load order.
#[derive(Clone, Debug, Default)]
pub struct Rules(Vec<(Pattern, Owner)>);

impl Rules {
    pub fn push(&mut self, pattern: &str, owner: Owner) {
        self.0.push((Pattern::new(pattern), owner));
    }

    /// The `/dev/…` lines of a ueventd.rc text (sysfs lines, `subsystem` blocks and options are not ours). A line
    /// with a bad mode or an unknown name is skipped and reported in `warn` by line number.
    pub fn add(&mut self, text: &str, names: &Names, warn: &mut Vec<String>) {
        for (n, line) in text.lines().enumerate() {
            let w: Vec<&str> = line.split_whitespace().collect();
            let [path, mode, user, group, ..] = w.as_slice() else { continue };
            if !path.starts_with("/dev/") {
                continue;
            }
            let Ok(mode) = u32::from_str_radix(mode, 8) else {
                warn.push(format!("line {}: bad mode {mode}", n.saturating_add(1)));
                continue;
            };
            match (names.id(user), names.id(group)) {
                (Some(uid), Some(gid)) => self.push(path, Owner { mode: mode & 0o7777, uid, gid }),
                _ => warn.push(format!("line {}: unknown user or group {user} {group}", n.saturating_add(1))),
            }
        }
    }

    /// [`PLATFORM`], then the vendor's files; warnings name the file.
    pub fn load() -> (Rules, Vec<String>) {
        Rules::load_in(std::path::Path::new("/"))
    }

    /// As [`Rules::load`] with the phone's partitions under `root`.
    pub fn load_in(root: &std::path::Path) -> (Rules, Vec<String>) {
        let names = Names::under(root);
        let mut rules = Rules::default();
        let mut warn = vec![];
        for &(p, mode, u, g) in PLATFORM {
            match (names.id(u), names.id(g)) {
                (Some(uid), Some(gid)) => rules.push(p, Owner { mode, uid, gid }),
                _ => warn.push(format!("platform rule {p}: unknown user or group")),
            }
        }
        for f in FILES {
            if let Ok(t) = std::fs::read_to_string(root.join(f.trim_start_matches('/'))) {
                let mut w = vec![];
                rules.add(&t, &names, &mut w);
                warn.extend(w.into_iter().map(|m| format!("{f}: {m}")));
            }
        }
        (rules, warn)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The owner of an absolute `/dev/…` path.
    pub fn lookup(&self, path: &str) -> Owner {
        self.0.iter().rev().find(|(p, _)| p.matches(path)).map_or(DEFAULT, |&(_, o)| o)
    }

    /// Give the node `<dev>/<rel>` the owner of `/dev/<rel>`. Only a device node is changed, never what a symlink
    /// put in its place points to ([`lsys::set_owner_mode`]): `apply` also runs on hotplug, when daemons that own
    /// directories under /dev are already running.
    pub fn apply(&self, dev: &str, rel: &str) -> Result<(), String> {
        let o = self.lookup(&format!("/dev/{rel}"));
        let path = format!("{dev}/{rel}");
        let nodes = [lsys::S_IFCHR, lsys::S_IFBLK];
        lsys::set_owner_mode(&path, Some(o.uid), Some(o.gid), Some(o.mode), &nodes).map_err(|e| format!("{path}: {e}"))
    }

    /// Apply the rules to every device node under `dev` that has one (symlinks are not followed; `pts`, `socket`
    /// and the property area belong to others). Returns (nodes set, errors).
    pub fn apply_tree(&self, dev: &str) -> (usize, Vec<String>) {
        let mut set = 0usize;
        let mut errors = vec![];
        let mut dirs = vec![String::new()];
        while let Some(rel) = dirs.pop() {
            let dir = if rel.is_empty() { dev.to_string() } else { format!("{dev}/{rel}") };
            for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                let r = if rel.is_empty() { name } else { format!("{rel}/{name}") };
                let Ok(t) = entry.file_type() else { continue };
                if t.is_dir() {
                    if !matches!(r.as_str(), "pts" | "socket" | "__properties__") {
                        dirs.push(r);
                    }
                } else if (t.is_char_device() || t.is_block_device()) && self.lookup(&format!("/dev/{r}")) != DEFAULT {
                    match self.apply(dev, &r) {
                        Ok(()) => set = set.saturating_add(1),
                        Err(e) => errors.push(e),
                    }
                }
            }
        }
        (set, errors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RC: &str = "\
# comment
firmware_directories /etc/firmware/ /vendor/firmware/
subsystem graphics
    devname uevent_devpath
    dirname /dev/graphics
/dev/hwbinder             0666   root       root
/dev/ashmem*              0666   root       root
/dev/snd/*                0660   system     audio
/dev/block/*p[0-9]x       0640   root       system
/dev/wmtWifi              0660   wifi       wifi
/dev/nope                 0660   Not/A-Name root
/dev/umts_ciq*            0660   system     bridge_rw
/dev/bad                  09     root       root
/sys/devices/virtual/input/input*   enable      0660  root   input
/dev/ttyC?                0660   radio      vendor_thing
";

    fn o(mode: u32, uid: u32, gid: u32) -> Owner {
        Owner { mode, uid, gid }
    }

    #[test]
    fn platform_subsystems_place_nodes_like_ueventd() {
        let dp = Some("/devices/platform/mtkfb/graphics/fb0");
        assert_eq!(node_name(Some("graphics"), "fb0", dp), "graphics/fb0");
        assert_eq!(node_name(Some("graphics"), "fb1", None), "graphics/fb1");
        assert_eq!(
            node_name(Some("input"), "input/event3", Some("/devices/virtual/input/input3/event3")),
            "input/event3"
        );
        assert_eq!(node_name(Some("drm"), "dri/card0", Some("/devices/x/drm/card0")), "dri/card0");
        assert_eq!(node_name(Some("misc"), "uinput", Some("/devices/virtual/misc/uinput")), "uinput");
        assert_eq!(node_name(None, "block/sda", None), "block/sda");
        assert_eq!(node_name(Some("graphics"), "fb0", Some("/devices/x/")), "graphics/fb0", "empty last part: DEVNAME");
        assert_eq!(node_name(Some("graphics"), "", Some("")), "", "nothing to place: unchanged (refused later)");
    }

    #[test]
    fn rules_like_ueventd() {
        let mut names = Names::default();
        names.add_file("vendor_thing::2901:\n");
        let (mut r, mut warn) = (Rules::default(), vec![]);
        r.add(RC, &names, &mut warn);
        assert_eq!(warn.len(), 2, "{warn:?}");
        assert_eq!(r.len(), 7);
        // From the corpus (Samsung A21s): a group the phone states no id for gets its private one (D100).
        assert_eq!(r.lookup("/dev/umts_ciq0"), o(0o660, 1000, names.id("bridge_rw").unwrap()));
        assert_eq!(r.lookup("/dev/hwbinder"), o(0o666, 0, 0));
        assert_eq!(r.lookup("/dev/wmtWifi"), o(0o660, 1010, 1010));
        assert_eq!(r.lookup("/dev/ashmem1"), o(0o666, 0, 0));
        assert_eq!(r.lookup("/dev/snd/pcmC0D0p"), o(0o660, 1000, 1005));
        assert_eq!(r.lookup("/dev/snd/x/y"), o(0o660, 1000, 1005), "a trailing * crosses /");
        assert_eq!(r.lookup("/dev/block/mmcblk0p7x"), o(0o640, 0, 1000));
        assert_eq!(r.lookup("/dev/block/mmcblk0p77x"), DEFAULT, "a class is one character");
        assert_eq!(r.lookup("/dev/block/a/b0p1x"), DEFAULT, "an inner * stops at /");
        assert_eq!(r.lookup("/dev/ttyC?"), o(0o660, 1001, 2901), "no * : literal");
        assert_eq!(r.lookup("/dev/ttyC0"), DEFAULT);
        assert_eq!(r.lookup("/dev/kmsg"), DEFAULT);
        r.add("/dev/hwbinder 0600 system system\n", &names, &mut warn);
        assert_eq!(r.lookup("/dev/hwbinder"), o(0o600, 1000, 1000), "later lines win");
    }

    /// docs/AUDIT.md N2: ueventd.rc is vendor text parsed inside PID 1, and its patterns match every node name.
    #[test]
    fn broken_rules_return() {
        let names = Names::default();
        broken::Rng(0x7565_7665_6e74).run(RC.as_bytes(), 20_000, |b| {
            let (mut r, mut warn) = (Rules::default(), vec![]);
            r.add(&String::from_utf8_lossy(b), &names, &mut warn);
            for p in ["/dev/hwbinder", "/dev/snd/pcmC0D0p", "/dev/block/mmcblk0p7x", "/dev/[", "/dev/*", ""] {
                let _ = r.lookup(p);
            }
        });
    }

    #[test]
    fn apply_changes_device_nodes_only() {
        use std::os::unix::fs::PermissionsExt;
        let dev = std::env::temp_dir().join(format!("lumen-ueventd-{}", std::process::id()));
        std::fs::create_dir_all(&dev).unwrap();
        let target = dev.join("target");
        std::fs::write(&target, "").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&target, dev.join("ttyX")).unwrap();
        let mut r = Rules::default();
        r.push("/dev/*", Owner { mode: 0o666, uid: 0, gid: 0 });
        let d = dev.to_string_lossy();
        assert!(r.apply(&d, "ttyX").is_err(), "a symlink is not a node");
        assert!(r.apply(&d, "target").is_err(), "a regular file is not a node");
        assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o7777, 0o600);
        std::fs::remove_dir_all(&dev).unwrap();
    }

    #[test]
    fn platform_names_resolve() {
        let names = Names::default();
        for &(p, _, u, g) in PLATFORM {
            assert!(names.id(u).is_some() && names.id(g).is_some(), "{p}");
        }
    }

    #[test]
    fn shell_patterns() {
        let m = |p: &str, s: &str| shell_match(p.as_bytes(), s.as_bytes());
        assert!(m("/dev/a*/b", "/dev/abc/b"));
        assert!(!m("/dev/a*/b", "/dev/a/c/b"));
        assert!(m("/dev/*x*y", "/dev/axxy"));
        assert!(m("/dev/[!x]y", "/dev/zy"));
        assert!(!m("/dev/[!x]y", "/dev/xy"));
        assert!(m("/dev/[]a]", "/dev/]"));
        assert!(m("/dev/[a", "/dev/[a"), "an unclosed [ is literal");
        assert!(m("/dev/?*", "/dev/q"));
        assert!(!m("/dev/?", "/dev//"));
    }
}
