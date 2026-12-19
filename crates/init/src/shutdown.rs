//! Clean power-off and restart (D71). The event loop stops every process first (services, the vendor's, apps);
//! then `finish` shows the notice, releases /data and everything built on files in it (app images: loop, dm-verity
//! and mount), removes the data key's dm-crypt mapping, and turns the phone off or restarts it. What is still
//! writable then is frozen and synced by `lsys::reboot`/`power_off`.

use power::ctl::{Request, Target};
use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

/// How long processes get to end after SIGTERM before SIGKILL, and how long after SIGKILL before init goes on
/// anyway (a process stuck in the kernel cannot hold the phone on).
pub const GRACE: Duration = Duration::from_secs(3);
pub const KILLED: Duration = Duration::from_secs(2);

/// At an empty battery the notice stays at least this long (the owner's "about 2 seconds", D71).
const EMPTY_NOTICE: Duration = Duration::from_secs(2);

/// Init's power socket ([`power::ctl::SOCKET`]): root's alone; the kernel names each sender.
pub fn bind() -> std::io::Result<std::os::unix::net::UnixDatagram> {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::create_dir_all("/dev/socket");
    let _ = fs::remove_file(power::ctl::SOCKET);
    let sock = std::os::unix::net::UnixDatagram::bind(power::ctl::SOCKET)?;
    // Root's and the shell's group's (D83): the shell's power menu asks here; `may_ask` says what each may.
    std::os::unix::fs::chown(power::ctl::SOCKET, Some(0), Some(lsys::ids::SHELL))?;
    fs::set_permissions(power::ctl::SOCKET, fs::Permissions::from_mode(0o660))?;
    lsys::pass_credentials(std::os::fd::AsRawFd::as_raw_fd(&sock))?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

/// The requests waiting on the socket that root sent; others are logged and dropped.
pub fn requests(sock: &std::os::unix::net::UnixDatagram, log: fn(&str)) -> Vec<Request> {
    let fd = std::os::fd::AsRawFd::as_raw_fd(sock);
    let mut out = vec![];
    let mut buf = [0u8; power::ctl::MAX + 1];
    while let Ok((n, cred)) = lsys::recv_with_cred(fd, &mut buf) {
        let req = buf.get(..n).and_then(Request::parse);
        match (cred, req) {
            (Some(c), Some(r)) if may_ask(c.uid, &r) => {
                log(&format!("shutdown: {} asked by pid {}", describe(&r), c.pid));
                out.push(r);
            }
            (Some(c), _) if c.uid != 0 => log(&format!("power socket: uid {} (pid {}) may not ask", c.uid, c.pid)),
            (None, _) => log("power socket: a request without credentials, ignored"),
            _ => log(&format!("power socket: not a request ({n} bytes)")),
        }
    }
    out
}

/// Root may ask anything; the shell (D83) what its power menu offers: off and a normal restart.
fn may_ask(uid: u32, r: &Request) -> bool {
    uid == 0 || (uid == lsys::ids::SHELL && matches!(r, Request::Off | Request::Restart(power::ctl::Target::Normal)))
}

/// The notice's lines.
pub fn notice(r: &Request) -> (&'static str, &'static str) {
    match r {
        Request::Empty => ("Battery empty", "Turning off"),
        Request::Off => ("Turning off", ""),
        Request::Restart(_) => ("Restarting", ""),
    }
}

/// One line of /proc/self/mountinfo: where, and which device (major, minor).
#[derive(Debug, PartialEq)]
pub struct Mount {
    pub point: String,
    pub dev: (u32, u32),
}

/// The mounts in mount order. Lines that do not fit are skipped.
pub fn parse_mountinfo(text: &str) -> Vec<Mount> {
    text.lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split(' ').collect();
            let (ma, mi) = f.get(2)?.split_once(':')?;
            let point = unescape(f.get(4)?);
            Some(Mount { point, dev: (ma.parse().ok()?, mi.parse().ok()?) })
        })
        .collect()
}

/// mountinfo writes space, tab, newline and backslash as \ooo.
fn unescape(p: &str) -> String {
    let mut out = Vec::new();
    let b = p.as_bytes();
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        let oct = b.get(i + 1..i + 4).filter(|o| c == b'\\' && o.iter().all(|d| (b'0'..=b'7').contains(d)));
        match oct.and_then(|o| u8::from_str_radix(std::str::from_utf8(o).ok()?, 8).ok()) {
            Some(v) => {
                out.push(v);
                i += 4;
            }
            None => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The block device name (`dm-3`, `loop7`) of a device number, from `<sys>/dev/block/M:m`.
fn block_name(sys: &Path, dev: (u32, u32)) -> Option<String> {
    let link = fs::read_link(sys.join(format!("dev/block/{}:{}", dev.0, dev.1))).ok()?;
    link.file_name()?.to_str().map(str::to_string)
}

/// Whether block device `name` is, or is built on, the data device `data` or a file in /data: a loop device whose
/// backing file is under /data, or a dm device with such a device below it.
pub fn on_data(sys: &Path, name: &str, data: &str) -> bool {
    fn walk(sys: &Path, name: &str, data: &str, depth: u8) -> bool {
        if name == data {
            return true;
        }
        if depth == 0 {
            return false;
        }
        let dir = sys.join("block").join(name);
        if fs::read_to_string(dir.join("loop/backing_file")).is_ok_and(|f| f.trim_end().starts_with("/data/")) {
            return true;
        }
        let below = fs::read_dir(dir.join("slaves")).into_iter().flatten().flatten();
        below.filter_map(|e| e.file_name().into_string().ok()).any(|s| walk(sys, &s, data, depth - 1))
    }
    walk(sys, name, data, 8)
}

/// What releasing /data takes: the mount points to unmount (deepest first: reverse mount order) and the dm devices
/// built on it, the data device's own mapping included. None when nothing is mounted at /data.
pub fn plan(mounts: &[Mount], sys: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let data = block_name(sys, mounts.iter().rev().find(|m| m.point == "/data")?.dev)?;
    let points = mounts
        .iter()
        .rev()
        .filter(|m| {
            m.point == "/data"
                || m.point.starts_with("/data/")
                || block_name(sys, m.dev).is_some_and(|b| on_data(sys, &b, &data))
        })
        .map(|m| m.point.clone())
        .collect();
    let dms = fs::read_dir(sys.join("block"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.starts_with("dm-") && on_data(sys, n, &data))
        .collect();
    Some((points, dms))
}

/// Unmounts what is on /data and /data itself, then removes the dm devices built on it (each once nothing holds
/// it: the layers above go first; a removed app device frees its auto-clearing loop). Returns what it did.
pub fn release_data() -> Vec<String> {
    let sys = Path::new("/sys");
    let text = fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    let Some((points, mut dms)) = plan(&parse_mountinfo(&text), sys) else {
        return vec!["no /data mounted".into()];
    };
    let mut out = vec![];
    let mut failed = 0;
    for p in &points {
        if let Err(e) = lsys::unmount_now(p) {
            failed += 1;
            out.push(format!("unmount {p}: {e}"));
        }
    }
    out.push(format!("{} of {} mounts released", points.len() - failed, points.len()));
    let Ok(ctl) = dm::Control::open() else {
        out.push("device mapper not open: mappings left".into());
        return out;
    };
    let holders = |n: &str| fs::read_dir(sys.join("block").join(n).join("holders")).map_or(0, |d| d.count());
    let name = |n: &str| fs::read_to_string(sys.join("block").join(n).join("dm/name")).map(|s| s.trim().to_string());
    let mut removed = 0;
    // Each pass removes the devices nothing sits on; the next pass those that freed.
    while !dms.is_empty() {
        let (free, held): (Vec<String>, Vec<String>) = dms.into_iter().partition(|d| holders(d) == 0);
        if free.is_empty() {
            out.push(format!("still held: {}", held.join(", ")));
            break;
        }
        for d in &free {
            match name(d).and_then(|n| ctl.remove(&n).map(|_| n)) {
                Ok(_) => removed += 1,
                Err(e) => out.push(format!("remove {d}: {e}")),
            }
        }
        dms = held;
    }
    out.push(format!("{removed} mappings removed"));
    out
}

/// The last step, once no process is left: the notice, /data released, then off or a restart. Returns only if
/// the kernel refused.
pub fn finish(r: &Request, since: Instant, log: fn(&str)) -> std::io::Error {
    let (title, line) = notice(r);
    log(&format!("shutdown: {title}{}", if line.is_empty() { String::new() } else { format!(", {line}") }));
    if let Err(e) = show(title, line) {
        log(&format!("shutdown: notice: {e}"));
    }
    let t = Instant::now();
    for l in release_data() {
        log(&format!("shutdown: {l}"));
    }
    log(&format!("shutdown: /data released in {:.0} ms", t.elapsed().as_secs_f64() * 1e3));
    if *r == Request::Empty
        && let Some(left) = EMPTY_NOTICE.checked_sub(since.elapsed())
    {
        std::thread::sleep(left); // the owner's notice time (D71), not a wait for anything
    }
    match r {
        Request::Off | Request::Empty => lsys::power_off(),
        Request::Restart(t) => lsys::reboot(t.arg()),
    }
}

/// The notice on the display: the panel on, the light at half, the night background with the text.
fn show(title: &str, line: &str) -> std::io::Result<()> {
    let mut d = display::open()?;
    d.set_power(true)?;
    if let Some(b) = power::backlight::Backlight::find(Path::new("/sys/class")) {
        let _ = b.set(b.max.div_ceil(2));
    }
    let m = d.mode();
    let mut p = crate::pinscreen::Painter::with_light(m, m.height as f32 * 0.36)?;
    let (u, cx, cy) = (p.layout().u, m.width as f32 * 0.5, m.height as f32 * 0.5);
    let buf = d.back();
    p.clear(buf);
    p.text(buf, title, 24.0 * u, cx, cy, [1.0, 1.0, 1.0], 1.0);
    if !line.is_empty() {
        p.text(buf, line, 16.0 * u, cx, cy + 40.0 * u, [0.75, 0.80, 0.92], 1.0);
    }
    d.present()
}

/// What `Restart` needs from the target name the kernel gets, for logs.
pub fn describe(r: &Request) -> String {
    match r {
        Request::Off => "power off".into(),
        Request::Empty => "power off (battery empty)".into(),
        Request::Restart(Target::Normal) => "restart".into(),
        Request::Restart(t) => format!("restart to {}", t.arg()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const INFO: &str = "\
20 1 0:2 / / rw - rootfs rootfs rw
30 20 253:5 / /data rw,nosuid - ext4 /dev/block/dm-5 rw
31 20 253:9 / /apps/org.lumen.hello ro - ext4 /dev/block/dm-9 ro
32 20 253:1 / /vendor ro - ext4 /dev/block/dm-1 ro
33 30 0:40 / /data/media\\040x rw - tmpfs tmpfs rw
bad line
34 20 x:y / /broken rw - ext4 x rw
";

    #[test]
    fn the_shell_asks_only_what_its_menu_offers() {
        use power::ctl::Target;
        let shell = lsys::ids::SHELL;
        assert!(may_ask(shell, &Request::Off) && may_ask(shell, &Request::Restart(Target::Normal)));
        assert!(!may_ask(shell, &Request::Restart(Target::Bootloader)) && !may_ask(shell, &Request::Empty));
        assert!(may_ask(0, &Request::Restart(Target::Recovery)) && !may_ask(8004, &Request::Off));
    }

    #[test]
    fn mountinfo_parses_and_skips_broken_lines() {
        let m = parse_mountinfo(INFO);
        assert_eq!(m.len(), 5);
        assert_eq!(m[1], Mount { point: "/data".into(), dev: (253, 5) });
        assert_eq!(m[4].point, "/data/media x");
        assert!(parse_mountinfo("").is_empty());
    }

    /// dm-5: /data (crypt over a partition); loop3 backs onto a file in /data, dm-9 (an app image) sits on it;
    /// dm-1 (vendor) and loop4 (a file elsewhere) have nothing to do with /data.
    fn fake_sys() -> std::path::PathBuf {
        let s = std::env::temp_dir().join(format!("lumen-shutdown-{}", std::process::id()));
        let _ = fs::remove_dir_all(&s);
        for (dev, name) in [("253:5", "dm-5"), ("253:9", "dm-9"), ("253:1", "dm-1"), ("7:3", "loop3")] {
            fs::create_dir_all(s.join("dev/block")).unwrap();
            symlink(format!("../../devices/virtual/block/{name}"), s.join("dev/block").join(dev)).unwrap();
        }
        for n in ["dm-5", "dm-9", "dm-1", "loop3", "loop4", "sda7"] {
            fs::create_dir_all(s.join("block").join(n).join("slaves")).unwrap();
        }
        fs::create_dir_all(s.join("block/loop3/loop")).unwrap();
        fs::write(s.join("block/loop3/loop/backing_file"), "/data/apps/org.lumen.hello/app.lum\n").unwrap();
        fs::create_dir_all(s.join("block/loop4/loop")).unwrap();
        fs::write(s.join("block/loop4/loop/backing_file"), "/apex/x.img\n").unwrap();
        fs::create_dir_all(s.join("block/dm-9/slaves/loop3")).unwrap();
        fs::create_dir_all(s.join("block/dm-5/slaves/sda7")).unwrap();
        fs::create_dir_all(s.join("block/dm-1/slaves/loop4")).unwrap();
        s
    }

    #[test]
    fn the_plan_takes_what_is_built_on_data_and_nothing_else() {
        let s = fake_sys();
        assert!(on_data(&s, "dm-9", "dm-5"), "app image over a loop over a /data file");
        assert!(!on_data(&s, "dm-1", "dm-5"));
        assert!(!on_data(&s, "nonexistent", "dm-5"));
        let (points, mut dms) = plan(&parse_mountinfo(INFO), &s).unwrap();
        assert_eq!(points, ["/data/media x", "/apps/org.lumen.hello", "/data"], "deepest first");
        dms.sort();
        assert_eq!(dms, ["dm-5", "dm-9"]);
        assert!(plan(&parse_mountinfo("20 1 0:2 / / rw - rootfs rootfs rw\n"), &s).is_none(), "no /data");
        fs::remove_dir_all(&s).unwrap();
    }

    #[test]
    fn a_device_loop_does_not_hang() {
        let s = std::env::temp_dir().join(format!("lumen-shutdown-loop-{}", std::process::id()));
        let _ = fs::remove_dir_all(&s);
        fs::create_dir_all(s.join("block/dm-0/slaves/dm-0")).unwrap(); // a broken tree pointing at itself
        assert!(!on_data(&s, "dm-0", "dm-7"));
        fs::remove_dir_all(&s).unwrap();
    }
}
