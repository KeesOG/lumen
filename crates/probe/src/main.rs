//! `cargo xtask run probe`: what the device offers, read straight from the kernel (no vendor code, no crates).

use std::fs::{self, File};
use std::os::fd::AsRawFd;

mod aidl;
mod hal;

unsafe extern "C" {
    fn ioctl(fd: i32, req: u64, ...) -> i32;
}

/// `struct fb_var_screeninfo` from <linux/fb.h>: the fields we read, then padding to its full 160 bytes.
#[repr(C)]
struct FbVar {
    xres: u32,
    yres: u32,
    xres_virtual: u32,
    yres_virtual: u32,
    xoffset: u32,
    yoffset: u32,
    bits_per_pixel: u32,
    rest: [u32; 33],
}
const FBIOGET_VSCREENINFO: u64 = 0x4600;
const fn eviocgname(len: u64) -> u64 {
    // _IOC(_IOC_READ, 'E', 0x06, len)
    (2 << 30) | (len << 16) | ((b'E' as u64) << 8) | 0x06
}

/// "MemTotal:  3959796 kB" -> 3959796.
fn meminfo_kb(text: &str, key: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with(key))?;
    line[key.len()..].trim_start_matches(':').split_whitespace().next()?.parse().ok()
}

/// The kernel's wakeup sources (D70): the ones active now (they hold off suspend) and the busiest.
fn wakeups() {
    if fs::read_dir("/sys/kernel/debug").map(|mut d| d.next().is_none()).unwrap_or(true) {
        let _ = lsys::mount_fs("debugfs", "/sys/kernel/debug", "debugfs", 0, "");
    }
    let mut rows = match fs::read_to_string("/sys/kernel/debug/wakeup_sources") {
        Ok(t) => power::suspend::parse_sources(&t),
        Err(e) => return println!("wakeup_sources: {e}"),
    };
    for r in rows.iter().filter(|r| r.active_ms > 0) {
        println!("active   {} (for {} ms)", r.name, r.active_ms);
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.total_ms));
    for r in rows.iter().take(8) {
        println!("total    {}: {} ms", r.name, r.total_ms);
    }
}

/// dma-buf allocators (G1.2 A): which interface, which heaps.
fn buffers() {
    if fs::read_dir("/sys/kernel/debug").map(|mut d| d.next().is_none()).unwrap_or(true) {
        let _ = lsys::mount_fs("debugfs", "/sys/kernel/debug", "debugfs", 0, "");
    }
    println!("dma-heap {}", if std::path::Path::new("/dev/dma_heap/system").exists() { "yes" } else { "no" });
    let Ok(dev) = File::open("/dev/ion") else { return println!("ion      no") };
    if dmabuf::ion_is_legacy(&dev) {
        println!("ion      legacy ABI; debugfs heaps: {:?}", dmabuf::legacy_heap_names());
        for n in dmabuf::legacy_heap_names() {
            let text = fs::read_to_string(format!("/sys/kernel/debug/ion/heaps/{n}")).unwrap_or_default();
            println!("  {n}: {}", text.lines().take(3).collect::<Vec<_>>().join(" | "));
        }
        // Which id bits allocate, and in which heap the kernel then lists our pid.
        let pid = std::process::id().to_string();
        for id in 0..32 {
            let Ok(a) = dmabuf::Allocator::open(Some(1 << id)) else { continue };
            match a.alloc(1 << 20) {
                Ok(b) => {
                    let heaps: Vec<String> = dmabuf::legacy_heap_names()
                        .into_iter()
                        .filter(|n| {
                            fs::read_to_string(format!("/sys/kernel/debug/ion/heaps/{n}"))
                                .unwrap_or_default()
                                .lines()
                                .any(|l| l.split_whitespace().any(|w| w == pid))
                        })
                        .collect();
                    println!("  id {id:2}: ok -> {heaps:?}");
                    drop(b);
                }
                Err(e) => println!("  id {id:2}: {e}"),
            }
        }
    } else {
        println!("ion      4.12+ ABI; heaps: {:?}", dmabuf::ion_heaps(&dev));
    }
}

/// `probe apex <dir> <root>`: activates the APEXes in `dir` under `root` (a scratch tmpfs), lists each active
/// one's files, then unmounts everything again.
fn apex_check(dir: &str, root: &str) {
    let _ = fs::create_dir_all(root);
    if let Err(e) = lsys::mount_fs("tmpfs", root, "tmpfs", 0, "mode=0755") {
        return println!("tmpfs on {root}: {e}");
    }
    let t = lsys::now_ns();
    let r = apex::activate(&[dir], std::path::Path::new(root));
    println!("activated in {:.1} ms", lsys::ms(lsys::now_ns() - t));
    for s in &r.skipped {
        println!("skipped: {s}");
    }
    for a in &r.active {
        println!("active: {} v{} from {}", a.name, a.version, a.source.display());
        let mut stack = vec![std::path::PathBuf::from(root).join(&a.name)];
        while let Some(d) = stack.pop() {
            for e in fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    println!("  {} ({} bytes)", p.display(), e.metadata().map(|m| m.len()).unwrap_or(0));
                }
            }
        }
    }
    let mounts = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    let mut ours: Vec<&str> =
        mounts.lines().filter_map(|l| l.split(' ').nth(1)).filter(|m| m.starts_with(root)).collect();
    for m in &ours {
        println!("mount: {m}");
    }
    ours.reverse();
    for m in ours {
        if let Err(e) = lsys::unmount(m) {
            println!("unmount {m}: {e}");
        }
    }
}

/// `probe crypt <dev> <key hex> <block>`: maps `dev` through dm-crypt (aes-xts-plain64, offset 0) under the given
/// key, prints the first 32 bytes of 4 KiB block `block` as read through the map, removes the map. Shows whether a
/// vendor's dm-crypt uses the key it is given (A2).
/// Writes 8 zero blocks to `path`, forces them and the inode in place (fsync, freeze, thaw of `mount`) and prints
/// the inode number and each extent's physical byte offset (FIEMAP).
fn fsfile(path: &str, mount: &str, key: Option<&String>) {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    if let Some(k) = key {
        let raw: Vec<u8> =
            (0..k.len()).step_by(2).map(|i| u8::from_str_radix(&k[i..i + 2], 16).expect("hex")).collect();
        let d = crypto::sha256(&crypto::sha256(&raw));
        let desc: String = d[..8].iter().map(|b| format!("{b:02x}")).collect();
        let mut payload = 1u32.to_ne_bytes().to_vec();
        payload.extend_from_slice(&raw);
        payload.extend_from_slice(&64u32.to_ne_bytes());
        println!("add_key {desc}: {:?}", lsys::kcrypt::add_key("logon", &format!("fscrypt:{desc}"), &payload, -3));
    }
    std::fs::write(path, vec![0u8; 8 * 4096]).expect("write");
    let f = std::fs::File::open(path).expect("open");
    f.sync_all().expect("sync");
    let m = std::fs::File::open(mount).expect("mount");
    // SAFETY: FIFREEZE/FITHAW take no argument.
    unsafe {
        println!("freeze {}", lsys::ioctl(m.as_raw_fd(), 0xC004_5877, 0));
        println!("thaw {}", lsys::ioctl(m.as_raw_fd(), 0xC004_5878, 0));
    }
    println!("ino {}", f.metadata().expect("stat").ino());
    // struct fiemap (32 bytes) + 8 extents of 56 bytes.
    let mut buf = vec![0u64; (32 + 8 * 56) / 8];
    buf[1] = u64::MAX; // fm_length
    buf[2] = 1 | (8u64 << 32); // fm_flags = FIEMAP_FLAG_SYNC, fm_mapped_extents = 0
    buf[3] = 8; // fm_extent_count (u32) + reserved
    // SAFETY: FS_IOC_FIEMAP reads and writes the struct of the stated size.
    let r = unsafe { lsys::ioctl_ptr(f.as_raw_fd(), 0xC020_660B, buf.as_mut_ptr()) };
    println!("fiemap {r:?}");
    let mapped = (buf[2] >> 32) as usize;
    for e in 0..mapped.min(8) {
        let b = 4 + e * 7;
        println!(
            "extent logical {} physical {} length {} flags {:#x}",
            buf[b],
            buf[b + 1],
            buf[b + 2],
            buf[b + 5] & 0xffff_ffff
        );
    }
}

fn crypt(dev: &str, key: &str, block: &str) {
    use std::os::unix::fs::FileExt;
    let block: u64 = block.parse().expect("block");
    let size =
        std::fs::File::open(dev).and_then(|mut f| std::io::Seek::seek(&mut f, std::io::SeekFrom::End(0))).expect("dev");
    let c = dm::Control::open().expect("dm");
    let name = "crypt-probe";
    let t = dm::Target { sectors: size / 512, kind: "crypt", params: format!("aes-xts-plain64 {key} 0 {dev} 0") };
    let (ma, mi) = c.create(name, &[t], true).expect("create");
    let node = "/dev/crypt-probe";
    let _ = std::fs::remove_file(node);
    lsys::make_node(node, lsys::S_IFBLK, 0o600, ma, mi).expect("node");
    let mut b = [0u8; 32];
    std::fs::File::open(node).and_then(|f| f.read_exact_at(&mut b, block * 4096)).expect("read");
    let _ = std::fs::remove_file(node);
    c.remove(name).expect("remove");
    println!("{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>());
}

/// `probe clocks <cmd> [args]`: runs the command and samples CPU and GPU clocks every 500 ms while it runs.
/// GPU: devfreq (the kernel standard) where present, else what the vendor driver reports under /proc/gpufreq.
fn clocks(cmd: &[String]) {
    let mut child = std::process::Command::new(&cmd[0]).args(&cmd[1..]).spawn().expect("spawn");
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    loop {
        std::thread::sleep(std::time::Duration::from_millis(500));
        let mut line = String::new();
        for cpu in 0..8 {
            let f = read(&format!("/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_cur_freq"));
            if !f.is_empty() {
                line += &format!("cpu{cpu} {} ", f.trim().parse::<u64>().unwrap_or(0) / 1000);
            }
        }
        for d in fs::read_dir("/sys/class/devfreq").into_iter().flatten().flatten() {
            let f = read(&format!("{}/cur_freq", d.path().display()));
            line += &format!("{} {} ", d.file_name().to_string_lossy(), f.trim());
        }
        let g = read("/proc/gpufreq/gpufreq_var_dump");
        if let Some(l) = g.lines().find(|l| l.starts_with("real freq")) {
            line += &format!("gpu {} ", l.split(',').next().unwrap_or(""));
        }
        if let Some(l) = g.lines().find(|l| l.starts_with("gpu_loading")) {
            line += l;
        }
        println!("clocks   {line}");
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
    }
}

/// `probe verity <device> "<pin line>" [block...]`: D47 (2) on this kernel without touching a partition. Copies
/// `device` into /tmp, overwrites the named 4 KiB blocks of the copy, maps it through dm-verity with the pin over a
/// loop device and reads every block: which reads fail, how FEC answered (dmesg) and that every read returns.
fn verity(device: &str, pin: &str, blocks: &[String]) {
    use std::os::unix::fs::FileExt;
    let r = (|| -> Result<(), String> {
        let t = avb::Hashtree::from_pin_line(pin)?;
        let copy = "/tmp/verity-probe.img";
        let mut src = File::open(device).map_err(|e| format!("{device}: {e}"))?;
        let mut dst = File::create(copy).map_err(|e| format!("{copy}: {e}"))?;
        let n = std::io::copy(&mut src, &mut dst).map_err(|e| format!("copy: {e}"))?;
        for b in blocks {
            let b: u64 = b.parse().map_err(|_| format!("block {b:?}"))?;
            let at =
                b.checked_mul(4096).filter(|a| a.saturating_add(4096) <= n).ok_or(format!("block {b} past the end"))?;
            dst.write_all_at(&[0x5a; 4096], at).map_err(|e| e.to_string())?;
            println!("damaged  block {b} (byte {at})");
        }
        drop(dst);
        let file = File::open(copy).map_err(|e| e.to_string())?;
        let (_loop_dev, path) = apex::attach(&file, 0, n).map_err(|e| e.to_string())?;
        let (maj, min) = dm::device_of(&path).map_err(|e| e.to_string())?;
        let control = dm::Control::open().map_err(|e| e.to_string())?;
        let name = "probe-verity";
        let table =
            [dm::Target { sectors: t.sectors(), kind: "verity", params: t.table_params(&format!("{maj}:{min}")) }];
        let (vmaj, vmin) = control.create(name, &table, true).map_err(|e| format!("create: {e}"))?;
        let node = "/dev/block/probe-verity";
        let _ = fs::remove_file(node);
        lsys::make_node(node, lsys::S_IFBLK, 0o600, vmaj, vmin).map_err(|e| e.to_string())?;
        let v = File::open(node).map_err(|e| e.to_string())?;
        let start = std::time::Instant::now();
        let mut buf = vec![0u8; 4096];
        let (mut good, mut failed) = (0u64, Vec::new());
        for b in 0..t.image_size / 4096 {
            match v.read_exact_at(&mut buf, b * 4096) {
                Ok(()) => good += 1,
                Err(e) => failed.push(format!("{b}: {e}")),
            }
        }
        println!(
            "read     {good} blocks good, {} failed in {:.2} s: {failed:?}",
            failed.len(),
            start.elapsed().as_secs_f64()
        );
        drop(v);
        let removed = control.remove(name);
        let _ = fs::remove_file(node);
        let _ = fs::remove_file(copy);
        println!("removed  {name}: {removed:?}");
        Ok(())
    })();
    if let Err(e) = r {
        println!("verity   {e}");
    }
}

/// `probe wowlan`: what each radio's driver says may wake the phone while it sleeps (W2, D120), asked of the
/// kernel's own Wi-Fi interface.
fn wowlan() {
    let radios = match nl80211::Link::open().and_then(|mut l| l.radios()) {
        Ok(r) => r,
        Err(e) => return println!("wowlan: {e}"),
    };
    if radios.is_empty() {
        println!("wowlan: the kernel knows no radio (no cfg80211 driver, or it is not up)");
    }
    for r in radios {
        match r.wake {
            None => println!("wowlan: {} (radio {}): the driver offers no wake-on-wireless", r.name, r.index),
            Some(w) => {
                let names: Vec<String> = w
                    .triggers
                    .iter()
                    .map(|t| {
                        nl80211::TRIGGERS
                            .iter()
                            .find(|(n, _)| n == t)
                            .map_or(format!("trigger {t}"), |(_, s)| s.to_string())
                    })
                    .collect();
                println!("wowlan: {} (radio {}): woken by {}", r.name, r.index, names.join("; "));
                if let Some((n, min, max)) = w.patterns {
                    println!("wowlan:   patterns: up to {n}, each {min} to {max} bytes");
                }
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("lastlog") => return lastlog(args.get(1).map(String::as_str)),
        Some("flip") if args.len() == 3 => return flip(&args[1], &args[2]),
        Some("buffers") => return buffers(),
        Some("wakeups") => return wakeups(),
        Some("wowlan") => return wowlan(),
        Some("aidl") if args.len() > 1 => {
            let peer = args.iter().position(|a| a == "--").map(|i| &args[i + 1..]).unwrap_or(&[]);
            let dev = args.get(2).filter(|a| *a != "--").map(String::as_str).unwrap_or("/dev/binder");
            return aidl::run(&args[1], dev, peer);
        }
        Some("aidl-serve") if args.len() > 2 => return aidl::serve(&args[1], &args[2..]),
        Some("km") => return hal::keymaster(),
        Some("pin") => {
            if let Err(e) = pin_cost() {
                println!("pin: {e}");
            }
            return;
        }
        Some("hacc") => {
            if let Err(e) = hacc() {
                println!("hacc: {e}");
            }
            return;
        }
        Some("hal") => return hal::run(args.get(1).and_then(|s| s.parse().ok()).unwrap_or(3)),
        // `probe ask off|empty|restart [recovery|bootloader]`: send init a power request (D71), as the shell does.
        Some("ask") => {
            let text = args.get(1..).unwrap_or_default().join(" ");
            match power::ctl::Request::parse(text.as_bytes()) {
                Some(r) => println!("ask {text}: {:?}", power::ctl::ask(&r)),
                None => println!("ask: not a request: {text:?}"),
            }
            return;
        }
        // `probe pstore`: mount pstore and print what the previous boot left (console, ram oops).
        Some("pstore") => {
            let r = lsys::mount_fs("pstore", "/sys/fs/pstore", "pstore", 0, "");
            println!("mount    pstore: {r:?}");
            for e in fs::read_dir("/sys/fs/pstore").into_iter().flatten().flatten() {
                let text = fs::read(e.path()).unwrap_or_default();
                let text = String::from_utf8_lossy(&text);
                println!("== {} ({} bytes)", e.path().display(), text.len());
                let lines: Vec<&str> = text.lines().collect();
                for l in &lines[lines.len().saturating_sub(60)..] {
                    println!("{l}");
                }
            }
            return;
        }
        Some("verity") if args.len() > 2 => return verity(&args[1], &args[2], &args[3..]),
        Some("clocks") if args.len() > 1 => return clocks(&args[1..]),
        Some("crypt") if args.len() > 3 => return crypt(&args[1], &args[2], &args[3]),
        Some("fsfile") if args.len() > 2 => return fsfile(&args[1], &args[2], args.get(3)),
        Some("apex") if args.len() > 2 => return apex_check(&args[1], &args[2]),
        // `probe write <path> <value>...`: a sysfs/procfs experiment (dev only; no shell on the phone).
        Some("write") if args.len() > 2 => {
            for pair in args[1..].chunks(2) {
                let r = fs::write(&pair[0], format!("{}\n", pair.get(1).map_or("", |s| s)));
                println!("write    {} = {}: {r:?}", pair[0], pair.get(1).map_or("", |s| s));
            }
            return;
        }
        _ => {}
    }
    let uname = fs::read_to_string("/proc/version").unwrap_or_default();
    println!("kernel   {}", uname.split_whitespace().nth(2).unwrap_or("?"));
    let cpus = fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default();
    println!("cpus     {}", cpus.trim());
    let mem = fs::read_to_string("/proc/meminfo").unwrap_or_default();
    if let (Some(t), Some(a)) = (meminfo_kb(&mem, "MemTotal"), meminfo_kb(&mem, "MemAvailable")) {
        println!("memory   {} MiB total, {} MiB available", t / 1024, a / 1024);
    }

    for path in ["/dev/graphics/fb0", "/dev/fb0"] {
        let Ok(f) = File::open(path) else { continue };
        // SAFETY: FbVar is plain integers, so all-zero is a valid value.
        let mut v: FbVar = unsafe { std::mem::zeroed() };
        // SAFETY: FbVar matches the kernel struct's size and layout; the fd is open for the call.
        let r = unsafe { ioctl(f.as_raw_fd(), FBIOGET_VSCREENINFO, &mut v as *mut FbVar) };
        let mut dmabuf = [0i32; 2]; // struct fb_dmabuf_export { __u32 fd; __u32 flags; }
        // SAFETY: 8-byte struct matching _IOR('F', 0x21, struct fb_dmabuf_export).
        let dma = unsafe { ioctl(f.as_raw_fd(), 0x8008_4621, dmabuf.as_mut_ptr()) };
        println!(
            "fbdev    {path}: FBIOGET_DMABUF {}",
            if dma == 0 {
                "yes (zero-copy GPU import possible)".into()
            } else {
                std::io::Error::last_os_error().to_string()
            }
        );
        if r == 0 {
            println!(
                "fbdev    {path}: {}x{} (virtual {}x{}), {} bpp",
                v.xres, v.yres, v.xres_virtual, v.yres_virtual, v.bits_per_pixel
            );
        }
    }
    for node in ["/dev/dri/card0", "/dev/mtk_disp_mgr"] {
        if fs::metadata(node).is_ok() {
            println!("display  {node} present");
        }
    }

    let mut inputs: Vec<_> = fs::read_dir("/dev/input").into_iter().flatten().flatten().map(|e| e.path()).collect();
    inputs.sort();
    for p in inputs {
        let Ok(f) = File::open(&p) else { continue };
        let mut name = [0u8; 128];
        // SAFETY: the buffer is 128 bytes, matching the length encoded in the request.
        let n = unsafe { ioctl(f.as_raw_fd(), eviocgname(128), name.as_mut_ptr()) };
        if n > 0 {
            let s = String::from_utf8_lossy(&name[..n as usize - 1]);
            println!("input    {}: {s}", p.display());
        }
    }

    let mut cards: Vec<_> = fs::read_dir("/dev/dri").into_iter().flatten().flatten().map(|e| e.path()).collect();
    cards.sort();
    for p in cards.iter().filter(|p| p.to_string_lossy().contains("card")) {
        let Ok(f) = fs::OpenOptions::new().read(true).write(true).open(p) else { continue };
        let fd = f.as_raw_fd();
        let mut name = [0u8; 64];
        let mut v = DrmVersion { name_len: name.len(), name: name.as_mut_ptr(), ..Default::default() };
        // SAFETY: DrmVersion matches the kernel struct; `name` outlives the call and its length is passed.
        let driver = if unsafe { ioctl(fd, DRM_IOCTL_VERSION, &mut v as *mut DrmVersion) } == 0 {
            String::from_utf8_lossy(&name[..v.name_len.min(name.len())]).into_owned()
        } else {
            "?".into()
        };
        let mut res = DrmCardRes::default();
        // SAFETY: all id-array pointers are null, so the kernel only fills in the counts.
        let kms = unsafe { ioctl(fd, DRM_IOCTL_MODE_GETRESOURCES, &mut res as *mut DrmCardRes) } == 0;
        if kms {
            println!(
                "drm      {}: driver {driver}, KMS: {} crtcs, {} connectors, {} encoders, max {}x{}",
                p.display(),
                res.count_crtcs,
                res.count_connectors,
                res.count_encoders,
                res.max_width,
                res.max_height
            );
        } else {
            println!("drm      {}: driver {driver}, no KMS (render-only)", p.display());
        }
    }
}

/// `struct drm_version` (64 bytes on 64-bit).
#[repr(C)]
struct DrmVersion {
    major: i32,
    minor: i32,
    patch: i32,
    name_len: usize,
    name: *mut u8,
    date_len: usize,
    date: *mut u8,
    desc_len: usize,
    desc: *mut u8,
}
impl Default for DrmVersion {
    fn default() -> Self {
        let null = std::ptr::null_mut();
        Self { major: 0, minor: 0, patch: 0, name_len: 0, name: null, date_len: 0, date: null, desc_len: 0, desc: null }
    }
}
/// `struct drm_mode_card_res` (64 bytes).
#[repr(C)]
#[derive(Default)]
struct DrmCardRes {
    ids: [u64; 4],
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}
const DRM_IOCTL_VERSION: u64 = 0xC040_6400; // _IOWR('d', 0x00, 64)
const DRM_IOCTL_MODE_GETRESOURCES: u64 = 0xC040_64A0; // _IOWR('d', 0xA0, 64)

/// D58: `/dev/lumen-hacc` (kmod/hacc): a known pattern through the chip-key engine twice (must agree), and once
/// changed in one byte (must differ in that block only, ECB). Prints the blocks for a host-side comparison with
/// plain AES under guessable keys.
fn hacc() -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    const RUN: u64 = (3 << 30) | (256 << 16) | ((b'L' as u64) << 8) | 1;
    let f = std::fs::File::open("/dev/lumen-hacc")?;
    let run = |input: &[u8; 256]| -> std::io::Result<[u8; 256]> {
        let mut b = *input;
        // SAFETY: RUN reads and writes exactly 256 bytes at the pointer.
        unsafe { lsys::ioctl_ptr(f.as_raw_fd(), RUN, b.as_mut_ptr()) }?;
        Ok(b)
    };
    let mut input = [0u8; 256];
    for (i, b) in input.iter_mut().enumerate() {
        *b = i as u8;
    }
    let t = std::time::Instant::now();
    let a = run(&input)?;
    let one = t.elapsed();
    let b = run(&input)?;
    let mut changed = input;
    changed[17] ^= 1;
    let c = run(&changed)?;
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    println!("block0 in  {}", hex(&input[..16]));
    println!("block0 out {}", hex(&a[..16]));
    println!("block1 out {}", hex(&a[16..32]));
    println!("zeros? {}  same input same output: {}  out == in: {}", a.iter().all(|&x| x == 0), a == b, a == input);
    let diff: Vec<usize> = (0..16).filter(|&k| a[k * 16..k * 16 + 16] != c[k * 16..k * 16 + 16]).collect();
    println!("one byte changed in block 1 -> blocks differing: {diff:?}");
    let t = std::time::Instant::now();
    for _ in 0..1000 {
        run(&input)?;
    }
    println!("one call {one:?}; 1000 calls (16 blocks each) {:?}", t.elapsed());
    Ok(())
}

fn fs_ram_kib() -> u64 {
    std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| {
            m.lines().find_map(|l| {
                l.strip_prefix("MemTotal:").and_then(|v| v.trim().strip_suffix("kB"))?.trim().parse().ok()
            })
        })
        .unwrap_or(0)
}

/// D58 calibration: Argon2id time by memory size, the chip chain's time per round, and a wrap/unwrap round trip.
fn pin_cost() -> Result<(), Box<dyn std::error::Error>> {
    use pinkey::Cost;
    use std::time::Instant;
    let chip = pinkey::Hacc::open()?;
    let ram = fs_ram_kib();
    let c = pinkey::calibrate(&chip, ram, 1000)?;
    println!("calibrated for {ram} KiB RAM, 1 s chain: {c:?}");
    let at = Instant::now();
    pinkey::wrap(b"0000", &[0; 64], [1; pinkey::SALT], c, &chip)?;
    println!("one guess at that cost: {:?}", at.elapsed());
    for m_mib in [64u32, 128, 256] {
        for t in [1u32, 3] {
            let c = Cost { m_kib: m_mib * 1024, t, rounds: 0 };
            let at = Instant::now();
            pinkey::wrap(b"0000", &[0; 64], [1; pinkey::SALT], c, &chip)?;
            println!("argon2id {m_mib} MiB t={t}: {:?}", at.elapsed());
        }
    }
    let c = Cost { m_kib: 8, t: 1, rounds: 10_000 };
    let at = Instant::now();
    pinkey::wrap(b"0000", &[0; 64], [1; pinkey::SALT], c, &chip)?;
    println!("chip chain 10000 rounds: {:?}", at.elapsed());
    let c = Cost { m_kib: 64 * 1024, t: 1, rounds: 2000 };
    let key: Vec<u8> = (0..64).collect();
    let blob = pinkey::wrap(b"246810", &key, [9; pinkey::SALT], c, &chip)?;
    let opened = pinkey::unwrap(b"246810", &blob, &chip)?;
    let wrong = pinkey::unwrap(b"246811", &blob, &chip);
    println!("round trip: {}  wrong PIN: {:?}", opened == key, wrong.err().map(|e| e.to_string()));
    Ok(())
}

/// Dev: flips one bit of the byte at `offset` of `path` (a block device or file), written through. For proving
/// on a phone that what checks storage (dm-verity, set-up mode) notices a change: never for anything else.
fn flip(path: &str, offset: &str) {
    use std::os::unix::fs::FileExt;
    let r = (|| -> std::io::Result<(u8, u8)> {
        let at: u64 = offset.parse().map_err(|_| std::io::Error::other("offset: a number of bytes"))?;
        let f = fs::OpenOptions::new().read(true).write(true).open(path)?;
        let mut b = [0u8; 1];
        f.read_exact_at(&mut b, at)?;
        let new = [b[0] ^ 1];
        f.write_all_at(&new, at)?;
        f.sync_all()?;
        Ok((b[0], new[0]))
    })();
    match r {
        Ok((old, new)) => println!("flip: {path} byte {offset}: {old:#04x} -> {new:#04x}"),
        Err(e) => println!("flip: {path}: {e}"),
    }
}

/// The boot before this one, as the kernel kept it (pstore: on phones whose kernel and bootloader set a ramoops
/// region aside; the reference phone's kernel writes it only when it crashes). Lines holding `filter` (default: all), the last 150. Says so when the phone keeps none.
fn lastlog(filter: Option<&str>) {
    let dir = "/sys/fs/pstore";
    let mounted = fs::read_to_string("/proc/mounts").is_ok_and(|m| m.lines().any(|l| l.contains(" pstore ")));
    if !mounted && let Err(e) = lsys::mount_fs("pstore", dir, "pstore", 0, "") {
        return println!("lastlog: pstore: {e}");
    }
    let mut names: Vec<_> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect();
    names.sort();
    if names.is_empty() {
        return println!("lastlog: the kernel kept nothing from the boot before (no ramoops region, or a cold start)");
    }
    for path in names {
        let Ok(bytes) = fs::read(&path) else { continue };
        let text = String::from_utf8_lossy(&bytes);
        let lines: Vec<&str> = text.lines().filter(|l| filter.is_none_or(|f| l.contains(f))).collect();
        println!("== {} ({} bytes, {} lines match)", path.display(), bytes.len(), lines.len());
        for l in lines.iter().skip(lines.len().saturating_sub(150)) {
            println!("{l}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo_parses() {
        let t = "MemTotal:        3959796 kB\nMemFree:         3281708 kB\nMemAvailable:    3000000 kB\n";
        assert_eq!(meminfo_kb(t, "MemTotal"), Some(3959796));
        assert_eq!(meminfo_kb(t, "MemAvailable"), Some(3000000));
        assert_eq!(meminfo_kb(t, "Nope"), None);
    }

    #[test]
    fn fb_var_is_kernel_sized() {
        assert_eq!(std::mem::size_of::<FbVar>(), 160);
        assert_eq!(eviocgname(128), 0x8080_4506);
        assert_eq!(std::mem::size_of::<DrmVersion>(), 64);
        assert_eq!(std::mem::size_of::<DrmCardRes>(), 64);
    }
}
