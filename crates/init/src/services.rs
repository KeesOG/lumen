//! Every long-lived program init runs, supervised on init's event loop (D39). Lumen's own services are the table
//! below (D44: code, not a file; `/lumen/boot.conf` only says which ones an image has and may change a command
//! line). The vendor's HALs come from the vendor's rc scripts: a service manager prints `start <interface>` and the
//! vendor service that serves it is started, as its user, groups and capabilities.
//!
//! A service that ends is logged with its status and started again: Lumen's always, a vendor service unless its
//! script says `oneshot` (read from what the vendor ships, as Android's init does). One that ends `CRASH_LOOP.0`
//! times within `CRASH_LOOP.1` is reported and from then on started after a wait that doubles each time, up
//! to [`WAIT_MOST`] (D119: never a busy loop, never a phone left without its shell or bridge until the next
//! start), until a run lasts a whole window again. A service manager that ends takes
//! the vendor services it started with it: they registered with the old one. They are not started again at once
//! (they would come up before the new manager is ready); the new manager asks for them as clients want them.
//!
//! A vendor driver's userspace half (D68: a battery driver that reports no charge until the vendor's gauge daemon
//! runs) is started by init itself once the vendor's scripts are read, when the kernel says it waits for one
//! ([`battery::driver_half`]); it belongs to no manager.
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use lsys::event::{Poller, Timer};

/// When a service may start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// With init's first steps: before storage.
    Early,
    /// Once storage, the vendor's setup and device permissions are done.
    Vendor,
    /// Once the vendor's boot has settled: every service manager of this image has said `ready` (whichever the
    /// phone's HALs use, HIDL or AIDL) and no one-shot the vendor's boot started still runs (a driver loader, a
    /// calibration writer: the vendor's drivers expect their clients after these, as Android turns Wi-Fi on only
    /// after its boot). For clients of the vendor's HALs.
    Settled,
    /// Once every service manager of this image has said `ready`: for what uses only HALs that are started when
    /// asked for (the shell: the composer and the allocator) and is no client of a driver the vendor's boot is
    /// still bringing up. It does not wait for Wi-Fi's loader and helper (D80, D112): on the reference phone
    /// that held the first screen back by a second.
    Managers,
    /// When the owner turns developer mode on at the PIN screen (D62), only for this boot.
    Developer,
}

/// What a service tells init on its stdout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Talk {
    /// Nothing: stdout goes to the kernel log (the bridge, appd).
    Nothing,
    /// A service manager: `ready` (told to the vendor edge, which tells the vendor's libraries),
    /// `start <interface>` (HIDL `fq/instance`, AIDL `aidl/name`) and `owner <id> <pid> <uid> <name>`, answered
    /// `owner <id> yes|no` on its stdin (D37, D46).
    Manager,
}

/// The limits a Lumen service runs under (D38, D45): its own uid (gid the same, from [`UID_BLOCK`]), the
/// capabilities it keeps, and the syscalls it may make beyond [`lsys::sandbox::RUNTIME`].
pub struct Limits {
    pub uid: u32,
    pub caps: u64,
    pub syscalls: &'static [u32],
    /// Its job is starting other programs (appd): `clone` may make processes. Every other service makes only
    /// threads; none may make a namespace through `clone` (AUDIT S17).
    pub starts_programs: bool,
    /// What of the vendor's it may use: the groups the vendor gives that (read from what it ships, D15).
    pub access: &'static [Access],
    /// Directories init makes for it before it starts, owned by its uid: (path, mode).
    pub dirs: &'static [(&'static str, u32)],
}

/// Vendor things a Lumen service may use, in Lumen's terms; the vendor edge says which group stands for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// The vendor's Wi-Fi supplicant: its control socket's group.
    WifiControl,
    /// The GPU and buffer allocator nodes (`/dev/dri`, `/dev/dma_heap`, `/dev/ion`): the groups that own them, as
    /// the vendor's rules set them (D15: read from the nodes, never named).
    Graphics,
    /// The input event nodes: the groups that own them.
    Input,
    /// The display light's brightness file, given to the service's uid.
    Light,
    /// The kernel's suspend files (`wakeup_count`, `state`), given to the service's uid.
    Sleep,
    /// The CPU frequency floor files (cpufreq's, or the vendor's performance manager's), given to the service's uid.
    CpuFloor,
    /// The vibrator's files where the kernel has it in a class (`power::vibrator`), given to the service's uid; a
    /// force-feedback motor is an input node and comes with [`Access::Input`].
    Vibrate,
    /// The motion sensors: the groups the vendor's sensor service runs with (its legacy module, loaded in-process,
    /// opens the same nodes, D130), and the groups owning the kernel's IIO nodes.
    Sensors,
}

/// Lumen's own uids and gids: a block no Android id or range uses (AOSP fixed ids 0–3012 and 9997–9999, vendor
/// ranges 2900–2999 and 5000–5999, partition ranges 6000–7999, apps from 10000). Checked at boot against the ids
/// the partitions ship ([`Supervisor::vendor_ready`]); a test checks it against the fixed ids.
/// 8000..8100: Lumen's daemons; 8100..8900: apps, one id each (D49, `appd::launch::APP_IDS`).
pub const UID_BLOCK: std::ops::Range<u32> = 8000..8900;

/// What the service managers do beyond the runtime: open their binder node and the VINTF manifests, list manifest
/// directories, ioctl the binder node, poll. Measured with `systrace` on the phone (2026-12-13, hwsm and both `sm`
/// through boot, HAL registration and lookups, a HAL's death).
const MANAGER_CALLS: &[u32] = {
    use lsys::sandbox::nr::*;
    &[OPENAT, FSTAT, NEWFSTATAT, FCNTL, GETDENTS64, IOCTL, PPOLL]
};

/// appd (D50 (2)): its own work (the app list and files on /data, loop + dm-verity + mount, its socket, an event
/// loop) and what it does between fork and exec for an app (descriptors, a private mount namespace, chroot into the
/// app's image, becoming the app's uid, the app's filter, `execveat`). The app's own filter sits under this one.
const APPD_CALLS: &[u32] = {
    use lsys::sandbox::nr::*;
    &[
        OPENAT,
        FSTAT,
        NEWFSTATAT,
        STATX,
        FCNTL,
        GETDENTS64,
        IOCTL,
        PPOLL,
        LSEEK,
        PREAD64,
        FSYNC,
        MKDIRAT,
        UNLINKAT,
        RENAMEAT,
        RENAMEAT2,
        FCHMODAT,
        FCHOWNAT,
        // An app's own calls (filters stack: what an app may do, appd's filter must allow too).
        PWRITE64,
        FTRUNCATE,
        MKNODAT,
        MOUNT,
        UMOUNT2,
        SOCKET,
        SOCKETPAIR,
        BIND,
        LISTEN,
        ACCEPT4,
        GETSOCKOPT,
        SENDMSG,
        RECVMSG,
        EPOLL_CREATE1,
        EPOLL_CTL,
        EPOLL_PWAIT,
        EVENTFD2,
        WAIT4,
        KILL,
        PRLIMIT64,
        DUP3,
        UNSHARE,
        CHDIR,
        CHROOT,
        PRCTL,
        CAPGET,
        CAPSET,
        SETGROUPS,
        SETRESUID,
        SETRESGID,
        EXECVEAT,
    ]
};

/// Capabilities appd keeps (bit numbers from linux/capability.h): give each app its data folder (CHOWN), reach the
/// loop, device-mapper and /dev nodes and the apps' folders (DAC_OVERRIDE, MKNOD), map and mount images (SYS_ADMIN), start each app as its own uid in a chroot (SETUID,
/// SETGID, SYS_CHROOT; SETPCAP to empty the app's bounding set), end apps it started (KILL).
const APPD_CAPS: u64 = 1 | 1 << 1 | 1 << 5 | 1 << 6 | 1 << 7 | 1 << 8 | 1 << 18 | 1 << 21 | 1 << 27;

/// Capabilities wifid keeps: its address, route and interface (NET_ADMIN), DHCP's port 68 (NET_BIND_SERVICE) on the
/// Wi-Fi interface only (SO_BINDTODEVICE: NET_RAW); waking the phone when its address lease is due for renewal
/// (WAKE_ALARM, bit 35: once per half lease, W2).
const WIFID_CAPS: u64 = 1 << 10 | 1 << 12 | 1 << 13 | 1 << 35;

/// wifid: hwbinder (the HAL, the supplicant's start), the supplicant's datagram sockets, its own socket and poll loop,
/// UDP for DHCP and DNS, routing netlink, its files. Measured with `systrace` on the phone (2026-12-17: start, the
/// supplicant's start, scans, requests); the join's calls (DHCP and route sockets, the saved list's `fsync`) read
/// from its code, all of the same kinds (socket, bind, setsockopt, sendto, recvfrom/recvmsg).
const WIFID_CALLS: &[u32] = {
    use lsys::sandbox::nr::*;
    &[
        OPENAT,
        FSTAT,
        NEWFSTATAT,
        FCNTL,
        GETDENTS64,
        IOCTL,
        PPOLL,
        LSEEK,
        FSYNC,
        MKDIRAT,
        UNLINKAT,
        RENAMEAT,
        FCHMODAT,
        FCHOWNAT,
        FCHOWN,
        SOCKET,
        BIND,
        LISTEN,
        CONNECT,
        ACCEPT4,
        SETSOCKOPT,
        GETSOCKOPT,
        SENDTO,
        RECVFROM,
        SENDMSG,
        RECVMSG,
        TIMERFD_CREATE,
        TIMERFD_SETTIME,
    ]
};

/// The shell (D83): GPU and composer (ioctl, mmap'd buffers, a memfd for the composer's commands, sync files on
/// epoll), input (inotify for new devices), Lumen's sockets (wifid, appd, power), its threads. Measured with
/// `systrace` on the phone (2026-12-18: boot to home, Wi-Fi list and keyboard, an app, the power menu, screen off
/// and on).
/// The shell holds the phone awake from an input event until it has handled it (EPOLLWAKEUP on its input
/// devices, which the kernel ignores without CAP_BLOCK_SUSPEND, bit 36): a power key pressed as the phone goes to
/// sleep is never lost to the suspend (D70, AUDIT FL3). The shell decides when the phone sleeps as it is, so the
/// capability lets it do nothing it could not do already.
const SHELL_CAPS: u64 = 1 << 36;

/// The sensor service (D130): the vendor's module loaded in its process and its light socket. Measured with
/// `systrace` on the reference phone (the module's loading, its log socket, its pipe and threads), plus the
/// socket's own calls and the IIO backend's sleep.
const SENSORS_CALLS: &[u32] = {
    use lsys::sandbox::nr::*;
    &[
        FCNTL,
        MKDIRAT,
        FSTATFS,
        FACCESSAT,
        OPENAT,
        CLOSE,
        PIPE2,
        GETDENTS64,
        WRITEV,
        PREAD64,
        PPOLL,
        READLINKAT,
        NEWFSTATAT,
        FSTAT,
        SCHED_GETSCHEDULER,
        SCHED_GETAFFINITY,
        PRCTL,
        GETUID,
        SOCKET,
        CONNECT,
        IOCTL,
        // Its socket: replaced at start, opened to the shell's uid alone (checked by peer credentials).
        UNLINKAT,
        BIND,
        LISTEN,
        ACCEPT4,
        GETSOCKOPT,
        FCHMODAT,
        RECVFROM,
        SENDTO,
        // The IIO backend reads once a period.
        NANOSLEEP,
        CLOCK_NANOSLEEP,
    ]
};

const SHELL_CALLS: &[u32] = {
    use lsys::sandbox::nr::*;
    &[
        // Its one event loop (FL3): epoll, and an eventfd its few helper threads wake it with.
        EVENTFD2,
        EPOLL_CREATE1,
        EPOLL_CTL,
        EPOLL_PWAIT,
        DUP,
        FCNTL,
        INOTIFY_INIT1,
        INOTIFY_ADD_WATCH,
        IOCTL,
        FSTATFS,
        FTRUNCATE,
        FACCESSAT,
        OPENAT,
        GETDENTS64,
        WRITEV,
        PREAD64,
        PPOLL,
        READLINKAT,
        NEWFSTATAT,
        FSTAT,
        SCHED_GETSCHEDULER,
        SCHED_GETAFFINITY,
        PRCTL,
        GETUID,
        SOCKET,
        BIND,
        CONNECT,
        SENDTO,
        RECVFROM,
        SETSOCKOPT,
        SHUTDOWN,
        SENDMSG,
        RECVMSG,
        MEMFD_CREATE,
        // Its `lum shot` socket (shotproto): replaced at start, root's connections accepted.
        UNLINKAT,
        LISTEN,
        ACCEPT4,
        GETSOCKOPT,
    ]
};

pub struct Spec {
    pub name: &'static str,
    /// Its `/lumen/boot.conf` key: absent → `argv`; empty → not in this image; else the command line to use.
    pub conf: &'static str,
    pub argv: &'static [&'static str],
    pub stage: Stage,
    pub talk: Talk,
    /// None: root with every capability, only `lumd` (the bridge runs commands as root; D45 (3)): open from the start
    /// in a dev build (D42), for approved computers only in developer mode otherwise (D62).
    pub limits: Option<Limits>,
}

/// Whether the kernel has the device whose node is `node`: the node is there, or the kernel announces the device
/// under one of its classes (the node is then made when the loop reaches that event).
fn node_known(node: &str) -> bool {
    let path = std::path::Path::new(node);
    let Some(name) = path.file_name() else { return false };
    path.exists()
        || std::fs::read_dir("/sys/class").is_ok_and(|classes| classes.flatten().any(|c| c.path().join(name).exists()))
}

/// Lumen's services (D44) with their limits (D38).
pub const TABLE: &[Spec] = &[
    #[cfg(feature = "dev")]
    Spec {
        name: "lumd",
        conf: "bridge",
        argv: &["/lumen/lumd", "--usb", "--net"],
        stage: Stage::Early,
        talk: Talk::Nothing,
        limits: None,
    },
    #[cfg(not(feature = "dev"))]
    Spec {
        name: "lumd",
        conf: "bridge",
        argv: &["/lumen/lumd", "--usb", "--net", "--allow-reboot"],
        stage: Stage::Developer,
        talk: Talk::Nothing,
        limits: None,
    },
    Spec {
        name: "hwservicemanager",
        conf: "hwservicemanager",
        argv: &["/lumen/bin/hwsm"],
        stage: Stage::Vendor,
        talk: Talk::Manager,
        limits: Some(Limits {
            uid: 8000,
            caps: 0,
            syscalls: MANAGER_CALLS,
            starts_programs: false,
            access: &[],
            dirs: &[],
        }),
    },
    Spec {
        name: "servicemanager",
        conf: "servicemanager",
        argv: &["/lumen/bin/sm"],
        stage: Stage::Vendor,
        talk: Talk::Manager,
        limits: Some(Limits {
            uid: 8001,
            caps: 0,
            syscalls: MANAGER_CALLS,
            starts_programs: false,
            access: &[],
            dirs: &[],
        }),
    },
    Spec {
        name: "vndservicemanager",
        conf: "vndservicemanager",
        argv: &["/lumen/bin/sm", "--dev", "/dev/vndbinder"],
        stage: Stage::Vendor,
        talk: Talk::Manager,
        limits: Some(Limits {
            uid: 8002,
            caps: 0,
            syscalls: MANAGER_CALLS,
            starts_programs: false,
            access: &[],
            dirs: &[],
        }),
    },
    Spec {
        name: "appd",
        conf: "appd",
        argv: &["/lumen/bin/appd"],
        stage: Stage::Vendor,
        talk: Talk::Nothing,
        limits: Some(Limits {
            uid: 8003,
            caps: APPD_CAPS,
            syscalls: APPD_CALLS,
            starts_programs: true,
            access: &[],
            dirs: &[],
        }),
    },
    Spec {
        name: "wifid",
        conf: "wifid",
        argv: &["/lumen/bin/wifid", "serve"],
        stage: Stage::Settled,
        talk: Talk::Nothing,
        limits: Some(Limits {
            uid: 8004,
            caps: WIFID_CAPS,
            syscalls: WIFID_CALLS,
            starts_programs: false,
            access: &[Access::WifiControl],
            // Its sockets and status, readable by all (the shell watches the directory for a new status, D83; the
            // supplicant's files in it keep their own modes); its saved networks on encrypted /data, its alone.
            dirs: &[("/dev/lumen/wifid", 0o755), ("/data/lumen/wifid", 0o700)],
        }),
    },
    // D130: the light on glass from the motion sensor, given to the shell alone.
    Spec {
        name: "sensors",
        conf: "sensors",
        argv: &["/lumen/bin/sensors", "serve"],
        stage: Stage::Settled,
        talk: Talk::Nothing,
        limits: Some(Limits {
            uid: 8006,
            caps: 0,
            syscalls: SENSORS_CALLS,
            starts_programs: false,
            access: &[Access::Sensors],
            // Its light socket: the directory open to all, the socket checks who connects.
            dirs: &[("/dev/lumen/sensors", 0o755)],
        }),
    },
    // After the vendor's managers (the composer and allocator it draws with are started when it asks) and /data
    // (the apps it lists).
    Spec {
        name: "shell",
        conf: "shell",
        argv: &["/lumen/bin/shell"],
        stage: Stage::Managers,
        talk: Talk::Nothing,
        limits: Some(Limits {
            uid: lsys::ids::SHELL,
            caps: SHELL_CAPS,
            syscalls: SHELL_CALLS,
            starts_programs: false,
            access: &[Access::Graphics, Access::Input, Access::Light, Access::Sleep, Access::CpuFloor, Access::Vibrate],
            // Its `lum shot` socket, for root alone (shotproto); the owner's choices it keeps (D138: the city) on
            // encrypted /data, its alone.
            dirs: &[("/dev/lumen/shell", 0o700), ("/data/lumen/shell", 0o700)],
        }),
    },
];

/// The groups owning the kernel's IIO device nodes (`/dev/iio:deviceN`) beside the rest of `/dev`.
fn iio_groups() -> Vec<u32> {
    let iio: Vec<String> = std::fs::read_dir("/dev")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().filter(|n| n.starts_with("iio:device")).map(|n| format!("/dev/{n}")))
        .collect();
    let files: Vec<&str> = iio.iter().map(String::as_str).collect();
    node_groups(&[], &files)
}

/// The groups that own the device nodes in `dirs` and the nodes `files` (root's group and nodes that are not
/// group-writable give nothing).
fn node_groups(dirs: &[&str], files: &[&str]) -> Vec<u32> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let listed = dirs.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()));
    let nodes = listed.chain(files.iter().map(std::path::PathBuf::from));
    let mut out: Vec<u32> = nodes
        .filter_map(|p| std::fs::metadata(p).ok())
        .filter(|m| (m.file_type().is_char_device() || m.file_type().is_block_device()) && m.gid() != 0)
        .filter(|m| m.mode() & 0o060 != 0)
        .map(|m| m.gid())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The files a service is given (its uid becomes their owner) for what it may use.
fn granted_files(l: &Limits) -> Vec<std::path::PathBuf> {
    let mut out = vec![];
    for a in l.access {
        match a {
            Access::Light => out.extend(
                power::backlight::Backlight::find(std::path::Path::new("/sys/class")).map(|b| b.dir.join("brightness")),
            ),
            Access::Sleep => out.extend(
                power::suspend::Suspend::find(std::path::Path::new(power::suspend::SYS_POWER))
                    .map(|s| s.files())
                    .into_iter()
                    .flatten(),
            ),
            Access::CpuFloor => out.extend(power::floor_files()),
            Access::Vibrate => out.extend(power::vibrator::Vibrator::files(std::path::Path::new("/sys/class"))),
            Access::WifiControl | Access::Graphics | Access::Input | Access::Sensors => {}
        }
    }
    out
}

/// Gives the service's uid the files for what it may use; one that cannot be given is logged (that use fails then).
fn grant(l: &Limits) {
    for f in granted_files(l) {
        if let Err(e) = std::os::unix::fs::chown(&f, Some(l.uid), None) {
            log(&format!("{}: not given to uid {}: {e}", f.display(), l.uid));
        }
    }
}

/// The directories a service gets (parents made as root's, 0755), owned by its uid with their mode.
fn make_dirs(l: &Limits) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    for (path, mode) in l.dirs {
        let at = |e: std::io::Error| format!("{path}: {e}");
        std::fs::create_dir_all(path).map_err(at)?;
        std::os::unix::fs::chown(path, Some(l.uid), Some(l.uid)).map_err(at)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(*mode)).map_err(at)?;
    }
    Ok(())
}

/// A service that ends this many times within this long is started after a growing wait from then on (D119).
pub const CRASH_LOOP: (usize, Duration) = (5, Duration::from_secs(60));
/// The longest such wait.
pub const WAIT_MOST: Duration = Duration::from_secs(60);

/// The wait before the start that follows `waits` delayed starts in a row: 1 s, 2 s, 4 s … [`WAIT_MOST`].
fn wait_before(waits: u32) -> Duration {
    let secs = 1u64.checked_shl(waits).unwrap_or(u64::MAX);
    Duration::from_secs(secs).min(WAIT_MOST)
}

/// Longest line a manager may print; a longer one is dropped.
const MAX_LINE: usize = 4096;

enum Origin {
    Own {
        argv: Vec<String>,
        stage: Stage,
        talk: Talk,
        limits: Option<&'static Limits>,
    },
    /// Started for the manager at this index of `svcs`.
    Vendor {
        by: usize,
    },
    /// Started by init on its own: the vendor's half of a kernel driver the kernel waits for (D68), or the
    /// vendor's early hardware class (D77).
    Driver,
}

struct Svc {
    name: String,
    origin: Origin,
    /// Started again when it ends (unless init ended it).
    restart: bool,
    pid: Option<i32>,
    started: Instant,
    /// False once init ended it on purpose: its end is not a crash and does not start it again.
    wanted: bool,
    /// Ends within the crash-loop window, with their statuses.
    ends: VecDeque<(Instant, i32)>,
    /// In a crash loop: not started before this time (D119).
    due: Option<Instant>,
    /// Delayed starts in a row (zero again once a run lasted a whole crash-loop window).
    waits: u32,
    out: Option<(ChildStdout, Vec<u8>)>,
    /// A manager's stdin, for answers (non-blocking: init never waits on a service).
    inp: Option<ChildStdin>,
    /// A vendor service's program as the kernel names it (`/proc/<pid>/exe`) and the SELinux domain the vendor's
    /// policy starts it in (D82), from its last start.
    exe: Option<String>,
    domain: Option<String>,
}

pub struct Supervisor {
    svcs: Vec<Svc>,
    vendor: Option<(vendorrc::Scripts, vendorrc::Names)>,
    /// Why services with limits cannot start this boot: a uid the partitions ship lies in [`UID_BLOCK`].
    clash: Option<String>,
    /// Poller token of `svcs[i]`'s stdout: `token_base + i`.
    token_base: u64,
    /// Fires at the earliest delayed start of a service in a crash loop (D119).
    again: Option<Timer>,
    /// The vendor's boot and its properties (the vendor edge, D78).
    boot: crate::vendorboot::VendorBoot,
    /// Indexes of the service managers that have said `ready` this boot.
    ready: Vec<usize>,
    /// The system is starting ([`Supervisor::full`]; not a charging boot).
    up: bool,
    /// The wait for a driver's helper is logged (once).
    helper_waited: bool,
    /// Vendor daemons started beside the vendor's boot chain, as halves of kernel drivers (D113).
    beside: Vec<String>,
    /// Where each job that Lumen does in place of a maker's program is ([`crate::connsys::STAND_INS`], D116).
    stand_ins: Vec<crate::standin::State>,
    /// The vendor's SELinux policy, read (not run) for who may set which property (D82).
    rules: Option<vendorrc::sepolicy::Rules>,
}

/// Most parents followed from a caller to the service it belongs to.
const MAX_ANCESTRY: usize = 16;

/// Who process `pid` is (D82): a service's own process, or one a service started (its parents followed through
/// `/proc`, each program it ran moving it to the policy's domain for that program). While the caller waits for its
/// answer the pid is its own: the kernel gave it with the connection.
fn who(svcs: &[Svc], rules: Option<&vendorrc::sepolicy::Rules>, pid: i32) -> crate::propsvc::Who {
    use crate::propsvc::Who;
    let mut chain = vec![pid];
    let mut p = pid;
    for _ in 0..MAX_ANCESTRY {
        if let Some(s) = svcs.iter().find(|s| s.pid == Some(p)) {
            if matches!(s.origin, Origin::Own { .. }) {
                return Who::Lumen;
            }
            let (Some(mut domain), Some(mut exe)) = (s.domain.clone(), s.exe.clone()) else {
                return Who::Vendor(None);
            };
            chain.pop(); // the service itself
            // Down from the service to the caller: a program run moves the domain (or keeps it, without a rule).
            for &c in chain.iter().rev() {
                let Some(e) = exe_of(c) else { return Who::Stranger };
                if e != exe {
                    let Some(r) = rules else { return Who::Vendor(None) };
                    domain = r.domain_after_exec(&domain, &e);
                    exe = e;
                }
            }
            return Who::Vendor(Some(domain));
        }
        match parent(p) {
            Some(pp) if pp > 1 => {
                chain.push(pp);
                p = pp;
            }
            _ => return Who::Stranger,
        }
    }
    Who::Stranger
}

fn exe_of(pid: i32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/exe")).ok().map(|p| p.to_string_lossy().into_owned())
}

/// A process's parent, from `/proc/<pid>/stat` (its name may hold anything: read after the last `)`).
fn parent(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parent_in_stat(&stat)
}

fn parent_in_stat(stat: &str) -> Option<i32> {
    let (_, rest) = stat.rsplit_once(')')?;
    let mut f = rest.split_whitespace();
    let _state = f.next()?;
    f.next()?.parse().ok()
}

/// A wait status in words.
pub fn status_text(st: i32) -> String {
    match (st & 0x7f, (st >> 8) & 0xff) {
        (0, code) => format!("exit {code}"),
        (sig, _) => format!("signal {sig}{}", if st & 0x80 != 0 { ", core dumped" } else { "" }),
    }
}

fn log(m: &str) {
    crate::log(m);
}

/// The kernel-standard device classes whose drivers may have a half in the vendor's userspace.
const KERNEL_CLASSES: [(&str, &str); 2] = [("thermal", "/sys/class/thermal"), ("battery", "/sys/class/power_supply")];

/// The vendor policy's own labels of the devices in kernel class directory `class` (the real device paths its
/// links lead to).
fn class_labels(rules: &vendorrc::sepolicy::Rules, class: &std::path::Path) -> Vec<String> {
    let mut out = vec![];
    for e in std::fs::read_dir(class).into_iter().flatten().flatten() {
        let Ok(real) = std::fs::canonicalize(e.path()) else { continue };
        let Some(path) = real.to_str().and_then(|p| p.strip_prefix("/sys")) else { continue };
        if let Some(t) = rules.policy.label_of("sysfs", path)
            && !out.iter().any(|o| o == t)
        {
            out.push(t.to_string());
        }
    }
    out
}
impl Supervisor {
    /// The table as this image has it (`conf` = /lumen/boot.conf).
    pub fn new(conf: &HashMap<String, String>, token_base: u64) -> Supervisor {
        let mut svcs = Vec::new();
        for s in TABLE {
            let argv: Vec<String> = match conf.get(s.conf) {
                None => s.argv.iter().map(|a| a.to_string()).collect(),
                Some(v) => v.split_whitespace().map(str::to_string).collect(),
            };
            if argv.is_empty() {
                continue; // `key=` with nothing: not in this image
            }
            svcs.push(Svc {
                name: s.name.into(),
                origin: Origin::Own { argv, stage: s.stage, talk: s.talk, limits: s.limits.as_ref() },
                restart: true,
                pid: None,
                started: Instant::now(),
                wanted: false,
                ends: VecDeque::new(),
                due: None,
                waits: 0,
                out: None,
                inp: None,
                exe: None,
                domain: None,
            });
        }
        Supervisor {
            svcs,
            vendor: None,
            clash: None,
            token_base,
            again: Timer::new().map_err(|e| log(&format!("restart timer: {e}"))).ok(),
            boot: crate::vendorboot::VendorBoot::new(),
            ready: Vec::new(),
            up: false,
            helper_waited: false,
            beside: Vec::new(),
            stand_ins: crate::connsys::STAND_INS.iter().map(|_| crate::standin::State::default()).collect(),
            rules: None,
        }
    }

    /// Starts the services of [`Stage::Settled`] once the vendor's boot has settled (each once: a manager that comes
    /// back says `ready` again; its clients see its death and find the new one themselves).
    fn settled(&mut self, poller: &Poller) {
        let mut managers =
            self.svcs.iter().enumerate().filter(|(_, s)| matches!(s.origin, Origin::Own { talk: Talk::Manager, .. }));
        let managers_ready = managers.all(|(i, _)| self.ready.contains(&i));
        // Not the daemons started beside the boot (D113): they are no step of the vendor's chain, and a script
        // may say `oneshot` of a daemon that stays (measured: the gauge's data keeper), which would hold the
        // boot for good.
        let one_shot = self.svcs.iter().any(|s| {
            !matches!(s.origin, Origin::Own { .. }) && !s.restart && s.pid.is_some() && !self.beside.contains(&s.name)
        });
        // A job Lumen does in place of a maker's program is a step of the boot like the program it stands in
        // for: its driver's clients wait until it is done or serves the kernel.
        let one_shot = one_shot || self.stand_ins.iter().any(crate::standin::State::holds_boot);
        // A driver's helper that has not reported yet (D80: the driver is not ready for its clients).
        let helper = self.svcs.iter().find(|s| s.pid.is_some_and(|p| self.boot.helper_pending(&s.name, p)));
        if let Some(h) = helper.filter(|_| self.up && managers_ready && !one_shot && !self.helper_waited) {
            log(&format!("{}: a driver's helper; its driver's clients wait until it reports", h.name));
            self.helper_waited = true;
        }
        if !self.up || !managers_ready {
            return;
        }
        let settled = !one_shot && helper.is_none();
        for i in 0..self.svcs.len() {
            let Some(s) = self.svcs.get(i) else { continue };
            // Not started yet; and not shutting down (that clears `restart`).
            let due = match s.origin {
                Origin::Own { stage: Stage::Managers, .. } => true,
                Origin::Own { stage: Stage::Settled, .. } => settled,
                _ => false,
            };
            let waiting = due && s.pid.is_none() && !s.wanted;
            if waiting && s.restart && s.due.is_none() {
                self.start(i, poller);
            }
        }
    }

    /// Starts Lumen's services of `stage`.
    pub fn start_stage(&mut self, stage: Stage, poller: &Poller) {
        for i in 0..self.svcs.len() {
            if matches!(self.svcs.get(i).map(|s| &s.origin), Some(Origin::Own { stage: s, .. }) if *s == stage) {
                self.start(i, poller);
            }
        }
    }

    /// Storage, the vendor's setup and device permissions are done: the vendor's scripts are known. The hardware
    /// setup a charging boot needs too runs, then the drivers' halves start (all that charging needs, D72).
    pub fn adopt_vendor(&mut self, vendor: (vendorrc::Scripts, vendorrc::Names), charging: bool, poller: &Poller) {
        let taken: Vec<String> = vendor
            .1
            .shipped()
            .filter(|(_, id)| UID_BLOCK.contains(id))
            .map(|(name, id)| format!("{name}={id}"))
            .collect();
        if !taken.is_empty() {
            // Not worked around (D18): the block must move, which is a change to this table.
            let why = format!("the partitions ship ids in Lumen's block {UID_BLOCK:?}: {}", taken.join(", "));
            log(&format!("{why}; services with limits are not started"));
            self.clash = Some(why);
        }
        self.rules = Some(crate::hal::policy());
        // Before any of the vendor's scripts, as Android's init does (D113).
        log(&crate::vendor::control_groups(&vendor.0, &vendor.1));
        let starts = self.boot.first_setup(&vendor.0, &vendor.1, charging);
        self.vendor = Some(vendor);
        self.start_own(starts, poller);
        self.start_driver_halves(poller);
    }

    /// The vendor's scripts are known: the whole system starts.
    pub fn vendor_ready(&mut self, vendor: (vendorrc::Scripts, vendorrc::Names), poller: &Poller) {
        self.adopt_vendor(vendor, false, poller);
        self.full(poller);
    }

    /// The rest of the vendor's hardware setup (D77), then Lumen's services of the vendor stage; then the system is
    /// up.
    pub fn full(&mut self, poller: &Poller) {
        let Some((v, n)) = &self.vendor else { return };
        let starts = self.boot.rest_of_setup(v, n);
        self.start_own(starts, poller);
        self.start_stage(Stage::Vendor, poller);
        // Every service's directories exist before the later stages start, whatever their order: one service
        // watches another's (the shell waits for wifid's status there, D83) and may start first (D112).
        for s in &self.svcs {
            if let Origin::Own { limits: Some(l), .. } = &s.origin
                && let Err(e) = make_dirs(l)
            {
                log(&format!("{}: {e}", s.name));
            }
        }
        self.up = true;
        self.settled(poller);
        let Some((v, n)) = &self.vendor else { return };
        let starts = self.boot.system_up(v, n);
        self.start_own(starts, poller);
    }

    /// The kernel's devices changed (a node was made): a stand-in that waited for its device may run now.
    pub fn devices_changed(&mut self, poller: &Poller) {
        self.stand_ins_go(poller);
    }

    /// Starts vendor services the vendor's boot asked for, as init's own; those whose job Lumen does itself
    /// ([`crate::standin`]) are held instead.
    fn start_own(&mut self, names: crate::vendorboot::Starts, poller: &Poller) {
        let names = self.hold_for_stand_ins(names);
        self.stand_ins_go(poller);
        for n in names {
            self.start_vendor_own(&n, poller);
        }
    }

    /// Takes out of `names` the maker's programs whose job a stand-in does: the service of the stand-in's kind
    /// that the vendor's own policy lets write the stand-in's device. Not when the stand-in could not be done
    /// this boot, nor when the kernel has no such device (a stand-in that comes after another is judged when
    /// that one is done: its device exists only then).
    fn hold_for_stand_ins(&mut self, names: crate::vendorboot::Starts) -> crate::vendorboot::Starts {
        let (Some((scripts, _)), Some(rules)) = (&self.vendor, &self.rules) else { return names };
        // Which stand-in each name belongs to; those that come after another are judged last, so the order
        // the vendor's script names its programs in does not matter.
        let place = |n: &String| {
            scripts.service(n).and_then(|s| {
                crate::connsys::STAND_INS.iter().position(|j| {
                    let kind = match j.kind {
                        crate::standin::Kind::OneShot => s.oneshot,
                        crate::standin::Kind::Daemon => !s.oneshot && rules.own_daemon(s).is_some(),
                    };
                    kind && rules.writes_node(s, j.node)
                })
            })
        };
        let places: Vec<Option<usize>> = names.iter().map(place).collect();
        let mut held = vec![false; names.len()];
        for later in [false, true] {
            for ((n, at), is_held) in names.iter().zip(&places).zip(&mut held) {
                let Some((i, j)) = at.and_then(|i| Some((i, crate::connsys::STAND_INS.get(i)?))) else { continue };
                if j.after.is_some() != later {
                    continue;
                }
                let Some(st) = self.stand_ins.get(i) else { continue };
                let before = j.after.and_then(|b| self.stand_ins.get(b));
                let take = st.stage != crate::standin::Step::Failed
                    && match before {
                        Some(b) => {
                            b.stage != crate::standin::Step::Failed
                                && (!b.held.is_empty() || b.stage != crate::standin::Step::Waiting)
                        }
                        None => st.stage != crate::standin::Step::Waiting || node_known(j.node),
                    };
                if let Some(st) = self.stand_ins.get_mut(i).filter(|_| take) {
                    st.held.push(n.clone());
                    *is_held = true;
                }
            }
        }
        names.into_iter().zip(held).filter(|(_, h)| !h).map(|(n, _)| n).collect()
    }

    /// Runs every stand-in that can run now, each on a thread of its own, and gives up those that cannot be
    /// done (their maker's programs start).
    fn stand_ins_go(&mut self, poller: &Poller) {
        for (i, j) in crate::connsys::STAND_INS.iter().enumerate() {
            let Some(st) = self.stand_ins.get(i) else { continue };
            if st.held.is_empty() || st.stage != crate::standin::Step::Waiting {
                continue;
            }
            let before = j.after.and_then(|b| self.stand_ins.get(b)).map(|b| b.stage);
            match crate::standin::next(before, std::path::Path::new(j.node).exists(), node_known(j.node)) {
                crate::standin::Next::Wait => {}
                crate::standin::Next::GiveUp(why) => self.stand_in_done(i, Err(why), 0.0, poller),
                crate::standin::Next::Run => {
                    let argv = self.vendor.as_ref().and_then(|(scripts, _)| {
                        st.held.iter().find_map(|n| scripts.service(n)).map(|s| s.argv.clone())
                    });
                    if let Some(st) = self.stand_ins.get_mut(i) {
                        st.stage = crate::standin::Step::Running;
                    }
                    let run = j.run;
                    std::thread::spawn(move || {
                        let t = Instant::now();
                        let listening = Box::new(move || crate::post(crate::Work::StandInListening(i)));
                        let r = run(&crate::standin::Job { argv: argv.unwrap_or_default(), listening });
                        crate::post(crate::Work::StandIn(i, r, t.elapsed().as_secs_f64() * 1e3));
                    });
                }
            }
        }
    }

    /// A running stand-in serves the kernel from now on: the boot goes on.
    pub fn stand_in_listening(&mut self, i: usize, poller: &Poller) {
        if let Some(st) = self.stand_ins.get_mut(i).filter(|st| st.stage == crate::standin::Step::Running) {
            st.stage = crate::standin::Step::Listening;
        }
        self.settled(poller);
    }

    /// A stand-in ended. Done: what the maker's program would have reported is reported, and the program is not
    /// run. Not done: the maker's programs held for it run after all.
    pub fn stand_in_done(&mut self, i: usize, r: Result<crate::standin::Done, String>, ms: f64, poller: &Poller) {
        let (Some(j), Some(st)) = (crate::connsys::STAND_INS.get(i), self.stand_ins.get_mut(i)) else { return };
        let held = std::mem::take(&mut st.held);
        match r {
            Ok(done) => {
                st.stage = crate::standin::Step::Done;
                log(&format!("{}: by Lumen ({ms:.1} ms): {}; not run: {}", j.what, done.said, held.join(", ")));
                if let Some((scripts, ids)) = &self.vendor {
                    let sets: Vec<(&str, &str)> = done.reports.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                    let more = self.boot.own_reports(scripts, ids, &sets);
                    self.start_own(more, poller);
                }
            }
            Err(why) => {
                st.stage = crate::standin::Step::Failed;
                log(&format!("{}: not by Lumen ({why}); the maker's program runs: {}", j.what, held.join(", ")));
                held.iter().for_each(|n| self.start_vendor_own(n, poller));
            }
        }
        // The stand-ins that come after this one may run now, or are given up with it.
        self.stand_ins_go(poller);
        self.settled(poller);
    }

    /// Requests on the vendor's property socket (D76), answered by the vendor edge.
    pub fn property_requests(&mut self, requests: Vec<crate::propsvc::Request>, poller: &Poller) {
        let v = self.vendor.as_ref().map(|(v, n)| (v, n));
        let (svcs, rules) = (&self.svcs, self.rules.as_ref());
        let starts = self.boot.requests(requests, v, rules, &|pid| who(svcs, rules, pid));
        self.start_own(starts, poller);
        // A helper's report may be the boot settling (D80).
        self.settled(poller);
    }

    /// Starts the vendor's userspace half of a kernel driver that waits for it (D68), from the vendor's own script.
    fn start_driver_halves(&mut self, poller: &Poller) {
        self.start_policy_halves(poller);
        let Some(program) = battery::driver_half(std::path::Path::new(battery::CLASS)) else { return };
        let Some((scripts, _)) = &self.vendor else { return };
        let Some(sv) = scripts.running_program(program) else {
            return log(&format!("battery: the kernel waits for {program}, which no vendor script starts"));
        };
        let name = sv.name.clone();
        log(&format!("battery: the kernel waits for its driver half: {name}"));
        self.start_vendor_own(&name, poller);
    }

    /// Starts the vendor's halves of the kernel's thermal and battery drivers (D113): the drivers of many
    /// makers only measure, and the limits (charging, processor, backlight) or what the gauge learned about
    /// the battery are kept by a daemon of the vendor's. Which service that is, is read from the vendor's own
    /// policy: the one allowed to write what the kernel shows of that driver, by its own label.
    fn start_policy_halves(&mut self, _poller: &Poller) {
        // The maker's table of temperature limits is loaded by Lumen itself where the phone has one (D116):
        // then the maker's one-shot loader for it is not run. On a thread (its writes go into the maker's
        // driver, and no such call is made on the loop); the halves are started when it is done.
        std::thread::spawn(|| {
            let t = Instant::now();
            let table = power::thermal_table::load(
                std::path::Path::new(power::thermal_table::TABLE),
                std::path::Path::new("/"),
            );
            crate::post(crate::Work::Thermal(table, t.elapsed().as_secs_f64() * 1e3));
        });
    }

    /// The maker's thermal table was loaded (or the phone has none): starts the vendor's halves of the kernel's
    /// drivers, without the loader Lumen stood in for.
    pub fn thermal_loaded(&mut self, table: Option<power::thermal_table::Loaded>, ms: f64, poller: &Poller) {
        let (Some((scripts, _)), Some(rules)) = (&self.vendor, &self.rules) else { return };
        if let Some(t) = &table {
            let failed =
                if t.failed.is_empty() { String::new() } else { format!("; not taken: {}", t.failed.join(", ")) };
            log(&format!(
                "thermal: the maker's table loaded by Lumen ({ms:.1} ms): {} settings written, {} lines refused{failed}",
                t.written, t.refused
            ));
        }
        let own_table = table.is_some_and(|t| t.written > 0);
        let mut names = vec![];
        for (what, class) in KERNEL_CLASSES {
            let types = class_labels(rules, std::path::Path::new(class));
            let types: Vec<&str> = types.iter().map(String::as_str).collect();
            let replaced = |s: &vendorrc::Service| own_table && what == "thermal" && s.oneshot;
            let found =
                scripts.services.iter().filter(|s| rules.driver_half_of(s, &types) && !replaced(s)).filter(|s| {
                    s.argv.first().is_some_and(|a| {
                        crate::vendorboot::vendors_program(a) && vendorrc::elf::is_program(std::path::Path::new(a))
                    })
                });
            for s in found {
                if !names.contains(&s.name) {
                    log(&format!("{what}: the vendor's half of the driver, by its own policy: {}", s.name));
                    names.push(s.name.clone());
                }
            }
        }
        // What the vendor starts by name when the phone only charges is not started for that alone (D116): on
        // the reference phone it named one program, which waits for a calibration keeper Lumen does not run
        // and so did nothing (docs/DRIVERS.md section 9).
        for name in names {
            self.beside.push(name.clone());
            self.start_vendor_own(&name, poller);
        }
    }

    /// Starts vendor service `name` as init's own (not a manager's), once.
    fn start_vendor_own(&mut self, name: &str, poller: &Poller) {
        let Some((scripts, _)) = &self.vendor else { return };
        let Some(sv) = scripts.service(name) else { return };
        // Among the maker's services (one may carry the name of one of Lumen's own).
        if self.svcs.iter().any(|s| !matches!(s.origin, Origin::Own { .. }) && s.name == name) {
            return;
        }
        self.svcs.push(Svc {
            name: name.to_string(),
            origin: Origin::Driver,
            restart: !sv.oneshot,
            pid: None,
            started: Instant::now(),
            wanted: false,
            ends: VecDeque::new(),
            due: None,
            waits: 0,
            out: None,
            inp: None,
            exe: None,
            domain: None,
        });
        self.start(self.svcs.len() - 1, poller);
    }

    fn command(&self, svc: &Svc) -> Result<Command, String> {
        let mut c = match &svc.origin {
            Origin::Own { argv, talk, limits, .. } => {
                let (path, args) = argv.split_first().ok_or("empty command line")?;
                let mut c = Command::new(path);
                c.args(args);
                // Host builds (init's tests) run without: the filter's syscall numbers are arm64's.
                if let Some(l) = limits
                    && cfg!(target_arch = "aarch64")
                {
                    if let Some(why) = &self.clash {
                        return Err(why.clone());
                    }
                    let groups = self.groups(l)?;
                    make_dirs(l)?;
                    grant(l);
                    let limits = if l.starts_programs {
                        lsys::sandbox::Sandbox::may_start_processes
                    } else {
                        lsys::sandbox::Sandbox::new
                    };
                    let sb = limits(l.uid, l.uid, groups, l.caps, l.syscalls).map_err(|e| e.to_string())?;
                    // SAFETY: `enter` makes only syscalls; the filter was built here, before fork.
                    unsafe { c.pre_exec(move || sb.enter()) };
                }
                let manager = *talk == Talk::Manager;
                c.stdout(if manager { Stdio::piped() } else { crate::kmsg_stdio() });
                c.stdin(if manager { Stdio::piped() } else { Stdio::null() });
                c
            }
            Origin::Vendor { .. } | Origin::Driver => {
                let (scripts, names) = self.vendor.as_ref().ok_or("vendor services not read yet")?;
                let sv = scripts.service(&svc.name).ok_or("no such vendor service")?;
                crate::vendorboot::real_program(sv.argv.first().ok_or("no program")?)?;
                let policy = self.rules.as_ref().and_then(|r| r.capabilities_of(sv));
                let mut c = sv.command_within(names, policy)?;
                c.stdout(crate::kmsg_stdio()).stdin(Stdio::null());
                c
            }
        };
        c.stderr(crate::kmsg_stdio());
        Ok(c)
    }

    /// For a vendor service: its program as the kernel will name it, and the domain the vendor's policy starts it
    /// in (its script's `seclabel`, else init's transition for its program's type; D82).
    fn vendor_domain(&self, svc: &Svc) -> (Option<String>, Option<String>) {
        if matches!(svc.origin, Origin::Own { .. }) {
            return (None, None);
        }
        let (Some((scripts, _)), Some(rules)) = (&self.vendor, &self.rules) else { return (None, None) };
        let Some(sv) = scripts.service(&svc.name) else { return (None, None) };
        let Some(program) = sv.argv.first() else { return (None, None) };
        let exe = std::fs::canonicalize(program).map_or_else(|_| program.clone(), |p| p.to_string_lossy().into_owned());
        let domain = rules.domain_of_start(&exe, sv.seclabel.as_deref());
        if domain.is_none() {
            log(&format!("{}: {exe} has no domain in the vendor's policy: its property sets are refused", svc.name));
        }
        (Some(exe), domain)
    }

    /// The vendor groups for what a service may use (the vendor edge reads them from the vendor's scripts).
    fn groups(&self, l: &Limits) -> Result<Vec<u32>, String> {
        let mut out = vec![];
        for a in l.access {
            match a {
                Access::WifiControl => {
                    let (scripts, names) = self.vendor.as_ref().ok_or("vendor scripts not read yet")?;
                    match vendorrc::wifi::control_group(scripts, names) {
                        Some(g) => out.push(g),
                        None => log("this phone's supplicant names no control group: Wi-Fi control not reachable"),
                    }
                }
                Access::Graphics => out.extend(node_groups(&["/dev/dri", "/dev/dma_heap"], &["/dev/ion"])),
                Access::Input => out.extend(node_groups(&["/dev/input"], &[])),
                Access::Sensors => {
                    let (scripts, names) = self.vendor.as_ref().ok_or("vendor scripts not read yet")?;
                    let hal = vendorrc::sensors::groups(scripts, names);
                    if hal.is_empty() {
                        log("this phone ships no sensor service: the motion sensor only through IIO");
                    }
                    out.extend(hal);
                    out.extend(iio_groups());
                }
                Access::Light | Access::Sleep | Access::CpuFloor | Access::Vibrate => {}
            }
        }
        out.sort_unstable();
        out.dedup();
        Ok(out)
    }

    fn start(&mut self, i: usize, poller: &Poller) {
        let Some(svc) = self.svcs.get(i) else { return };
        let (mut start_exe, mut start_domain) = self.vendor_domain(svc);
        let r = self.command(svc).and_then(|mut c| c.spawn().map_err(|e| e.to_string()));
        let token = self.token_base + i as u64;
        let Some(svc) = self.svcs.get_mut(i) else { return };
        match r {
            Ok(mut child) => {
                svc.pid = i32::try_from(child.id()).ok();
                (svc.exe, svc.domain) = (start_exe.take(), start_domain.take());
                svc.started = Instant::now();
                svc.wanted = true;
                if let Some(out) = child.stdout.take() {
                    if let Err(e) = poller.add(&out, token) {
                        log(&format!("{}: its output cannot be watched: {e}", svc.name));
                    }
                    svc.out = Some((out, Vec::new()));
                }
                svc.inp = child.stdin.take().filter(|i| match lsys::set_nonblocking(i) {
                    Ok(()) => true,
                    Err(e) => {
                        log(&format!("{}: its stdin cannot be made non-blocking: {e}", svc.name));
                        false
                    }
                });
                log(&format!("{} started (pid {})", svc.name, child.id()));
                // `child` is dropped without waiting: init reaps every child through `Children`.
            }
            Err(e) => log(&format!("{}: {e}", svc.name)),
        }
    }

    /// The stdout of the service behind `token` is readable (or closed).
    pub fn output(&mut self, token: u64, poller: &Poller) {
        let Some(i) = token.checked_sub(self.token_base).and_then(|i| usize::try_from(i).ok()) else { return };
        let Some(svc) = self.svcs.get_mut(i) else { return };
        let Some((out, buf)) = svc.out.as_mut() else { return };
        let mut chunk = [0u8; 1024];
        // One read per readiness (level-triggered: the loop comes back while more is there), so it never blocks.
        let n = match out.read(&mut chunk) {
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return,
            Err(_) => 0,
        };
        if n == 0 {
            let _ = poller.remove(out);
            svc.out = None;
            return;
        }
        buf.extend_from_slice(chunk.get(..n).unwrap_or_default());
        let mut lines = Vec::new();
        while let Some(at) = buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = buf.drain(..=at).collect();
            lines.push(String::from_utf8_lossy(line.strip_suffix(b"\n").unwrap_or(&line)).into_owned());
        }
        if buf.len() > MAX_LINE {
            log(&format!("{}: a line longer than {MAX_LINE} bytes dropped", svc.name));
            buf.clear();
        }
        for line in lines {
            self.line(i, &line, poller);
        }
    }

    fn line(&mut self, i: usize, line: &str, poller: &Poller) {
        let Some(svc) = self.svcs.get(i) else { return };
        if line == "ready" {
            log(&format!("{} ready ({:.1} ms)", svc.name, svc.started.elapsed().as_secs_f64() * 1000.0));
            let name = svc.name.clone();
            let v = self.vendor.as_ref().map(|(v, n)| (v, n));
            let starts = self.boot.manager_ready(v, &name, true);
            self.start_own(starts, poller);
            if !self.ready.contains(&i) {
                self.ready.push(i);
            }
            self.settled(poller);
        } else if let Some(iface) = line.strip_prefix("start ") {
            self.want(iface, i, poller);
        } else if let ["owner", id, pid, uid, name] = line.split_whitespace().collect::<Vec<_>>().as_slice() {
            let verdict = match (pid.parse(), uid.parse()) {
                (Ok(pid), Ok(uid)) => self.may_register(pid, uid, name),
                _ => Err("a malformed question".to_string()),
            };
            let Some(svc) = self.svcs.get_mut(i) else { return };
            if let Err(why) = &verdict {
                log(&format!("{}: {name} from pid {pid} refused: {why}", svc.name));
            }
            let answer = format!("owner {id} {}\n", if verdict.is_ok() { "yes" } else { "no" });
            match svc.inp.as_mut().map(|inp| inp.write_all(answer.as_bytes())) {
                Some(Ok(())) => {}
                // A manager that does not read its answers (pipe full) or has no stdin cannot serve: end it, and
                // D39's rules start it again.
                r => {
                    let why = match r {
                        Some(Err(e)) => e.to_string(),
                        _ => "no stdin".into(),
                    };
                    log(&format!("{}: cannot answer it ({why}); ending it", svc.name));
                    if let Some(pid) = svc.pid {
                        let _ = lsys::signal(pid, lsys::SIGKILL);
                    }
                }
            }
        }
    }

    /// D37, D46: `name` may be registered by `pid` running as `uid` only if `pid` is a vendor service init started,
    /// running as the user its script names (any user if that is root), and its script declares `name` (`interface` lines or its binary's
    /// registrations). Read once from init's own table: init records a pid before it reads the next line.
    fn may_register(&self, pid: i32, uid: u32, name: &str) -> Result<(), String> {
        let svc = self
            .svcs
            .iter()
            .find(|s| s.pid == Some(pid) && matches!(s.origin, Origin::Vendor { .. } | Origin::Driver))
            .ok_or_else(|| format!("pid {pid} is no vendor service init started"))?;
        let (scripts, names) = self.vendor.as_ref().ok_or("vendor services not read yet")?;
        let sv = scripts.service(&svc.name).ok_or_else(|| format!("{}: no such vendor service", svc.name))?;
        let user = sv.user.as_deref().unwrap_or("root");
        let want = names.id(user).ok_or_else(|| format!("{}: unknown user {user}", svc.name))?;
        // A service started as root may give that up for another user itself (hostap's supplicant becomes wifi):
        // it gains nothing it did not have.
        if uid != want && want != 0 {
            return Err(format!("{} runs as uid {uid}, its script names {user} ({want})", svc.name));
        }
        if !sv.serves(name) {
            return Err(format!("the script of {} does not declare it", svc.name));
        }
        Ok(())
    }

    /// A manager asks for the vendor service that serves `iface`.
    fn want(&mut self, iface: &str, by: usize, poller: &Poller) {
        let Some((scripts, _)) = &self.vendor else { return };
        let Some(sv) = scripts.serving(iface) else {
            return log(&format!("{iface}: no vendor service serves it"));
        };
        // Among the maker's services only: a script that names its service as one of Lumen's own does not get
        // Lumen's program started (or held back) in its place.
        let theirs = |s: &Svc| !matches!(s.origin, Origin::Own { .. }) && s.name == sv.name;
        let i = match self.svcs.iter().position(theirs) {
            Some(i) => i,
            None => {
                self.svcs.push(Svc {
                    name: sv.name.clone(),
                    origin: Origin::Vendor { by },
                    restart: !sv.oneshot,
                    pid: None,
                    started: Instant::now(),
                    wanted: false,
                    ends: VecDeque::new(),
                    due: None,
                    waits: 0,
                    out: None,
                    inp: None,
                    exe: None,
                    domain: None,
                });
                self.svcs.len() - 1
            }
        };
        let Some(svc) = self.svcs.get_mut(i) else { return };
        if svc.pid.is_some() || svc.due.is_some() {
            return; // running (not registered yet), or waiting after a crash loop (reported then)
        }
        if let Origin::Vendor { by: b } = &mut svc.origin {
            *b = by;
        }
        log(&format!("{iface}: {}", svc.name));
        self.start(i, poller);
    }

    /// A child ended (every child init reaps comes here; ones not in the table are orphans, nothing to do).
    pub fn ended(&mut self, pid: i32, st: i32, poller: &Poller) {
        self.ended_one(pid, st, poller);
        // A vendor one-shot's end may be the boot settling.
        self.settled(poller);
    }

    fn ended_one(&mut self, pid: i32, st: i32, poller: &Poller) {
        let Some(i) = self.svcs.iter().position(|s| s.pid == Some(pid)) else { return };
        let Some(svc) = self.svcs.get_mut(i) else { return };
        if matches!(&svc.origin, Origin::Own { limits: Some(l), .. } if l.uid == lsys::ids::SHELL) {
            // Whatever ended the shell, the next one starts at the lock screen (D84).
            crate::keyguard::lock();
        }
        svc.pid = None;
        svc.inp = None;
        if let Some((out, _)) = svc.out.take() {
            let _ = poller.remove(&out);
        }
        let ran = svc.started.elapsed().as_secs_f64();
        let why = status_text(st);
        if !svc.wanted {
            return log(&format!("{} (pid {pid}) ended as asked ({why})", svc.name));
        }
        let now = Instant::now();
        svc.ends.push_back((now, st));
        while svc.ends.front().is_some_and(|(t, _)| now.duration_since(*t) > CRASH_LOOP.1) {
            svc.ends.pop_front();
        }
        log(&format!("{} (pid {pid}) ended: {why} after {ran:.1} s", svc.name));
        let manager = matches!(svc.origin, Origin::Own { talk: Talk::Manager, .. });
        let name = svc.name.clone();
        if manager {
            let v = self.vendor.as_ref().map(|(v, n)| (v, n));
            let starts = self.boot.manager_ready(v, &name, false);
            self.start_own(starts, poller);
            self.drop_vendor_services_of(i);
        }
        let Some(svc) = self.svcs.get_mut(i) else { return };
        if svc.started.elapsed() >= CRASH_LOOP.1 {
            svc.waits = 0; // it stayed up a whole window: whatever made it end before is over
        }
        if svc.ends.len() >= CRASH_LOOP.0 || svc.waits > 0 {
            // A crash loop (D119): not at once again (a busy loop), and not never (a phone without its shell or
            // bridge until the next start). The same wait holds back a start a manager asks for.
            let wait = wait_before(svc.waits);
            svc.waits = svc.waits.saturating_add(1);
            svc.due = now.checked_add(wait);
            let all: Vec<String> = svc.ends.iter().map(|(_, s)| status_text(*s)).collect();
            log(&format!(
                "{name} CRASH LOOP: ended {} times within {} s ({}); {} in {} s",
                svc.ends.len(),
                CRASH_LOOP.1.as_secs(),
                all.join(", "),
                if svc.restart { "started again" } else { "may be started again" },
                wait.as_secs()
            ));
            return self.arm();
        }
        if svc.restart {
            log(&format!("{name}: starting again"));
            self.start(i, poller);
        }
    }

    /// The timer of the delayed starts, for the loop to watch; when it fires: [`Supervisor::start_due`].
    pub fn restart_timer(&self) -> Option<&Timer> {
        self.again.as_ref()
    }

    /// Starts what waited out its crash-loop wait, and sets the timer for the next one.
    pub fn start_due(&mut self, poller: &Poller) {
        if let Some(t) = &self.again {
            let _ = t.fired();
        }
        let now = Instant::now();
        for i in 0..self.svcs.len() {
            let Some(svc) = self.svcs.get_mut(i) else { continue };
            if !svc.due.is_some_and(|d| d <= now) {
                continue;
            }
            svc.due = None;
            if svc.restart && svc.wanted && svc.pid.is_none() {
                log(&format!("{}: starting again after its wait", svc.name));
                self.start(i, poller);
            }
        }
        self.arm();
    }

    /// Sets the timer to the earliest delayed start (off when there is none).
    fn arm(&self) {
        let now = Instant::now();
        let next = self.svcs.iter().filter_map(|s| s.due).min();
        // Not zero: that would turn the timer off with a start still waiting.
        let after = next.map(|d| d.saturating_duration_since(now).max(Duration::from_millis(1)));
        match &self.again {
            Some(t) => {
                if let Err(e) = t.set(after) {
                    log(&format!("restart timer: {e}: services in a crash loop stay stopped"));
                }
            }
            None if after.is_some() => log("no restart timer: services in a crash loop stay stopped"),
            None => {}
        }
    }

    /// Shutting down (D71): no service is wanted any more, so none is started again when it ends.
    pub fn stop_all(&mut self) {
        for s in &mut self.svcs {
            s.wanted = false;
            s.restart = false;
            s.due = None;
        }
        self.arm();
    }

    /// Ends the vendor services manager `by` started (they registered with it).
    fn drop_vendor_services_of(&mut self, by: usize) {
        for s in &mut self.svcs {
            if let (Origin::Vendor { by: b }, Some(pid)) = (&s.origin, s.pid)
                && *b == by
            {
                s.wanted = false;
                match lsys::signal(pid, lsys::SIGKILL) {
                    Ok(()) => log(&format!("{} (pid {pid}) ended: its manager is gone", s.name)),
                    Err(e) => log(&format!("{} (pid {pid}): {e}", s.name)),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_in_words() {
        assert_eq!(status_text(3 << 8), "exit 3");
        assert_eq!(status_text(0), "exit 0");
        assert_eq!(status_text(9), "signal 9");
        assert_eq!(status_text(11 | 0x80), "signal 11, core dumped");
    }

    #[test]
    fn the_wait_doubles_to_its_most() {
        let secs: Vec<u64> = (0..8).map(|n| wait_before(n).as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(wait_before(u32::MAX), WAIT_MOST);
    }

    /// A service that keeps ending is started again each time, then (D119) after a growing wait; one that
    /// init ended on purpose is not counted and not started again. Uses the bridge's place (Early stage): dev.
    #[cfg(feature = "dev")]
    #[test]
    fn restarts_until_a_crash_loop_then_waits() {
        let conf: HashMap<String, String> = [
            ("bridge", "true"),
            ("hwservicemanager", "true"),
            ("servicemanager", ""),
            ("vndservicemanager", ""),
            ("appd", ""),
            ("wifid", ""),
            ("sensors", ""),
            ("shell", ""),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let poller = Poller::new().unwrap();
        let mut s = Supervisor::new(&conf, 16);
        s.start_stage(Stage::Early, &poller);
        for n in 1..=CRASH_LOOP.0 {
            let pid = s.svcs[0].pid.expect("running");
            s.ended(pid, 1 << 8, &poller);
            assert_eq!(s.svcs[0].due.is_some(), n == CRASH_LOOP.0, "end {n}");
            assert_eq!(s.svcs[0].pid.is_some(), n < CRASH_LOOP.0, "end {n}");
        }
        // Before its time nothing starts; at its time it does, and the next end waits twice as long.
        s.start_due(&poller);
        assert!(s.svcs[0].pid.is_none() && s.svcs[0].due.is_some(), "still waiting");
        s.svcs[0].due = Some(Instant::now());
        s.start_due(&poller);
        let pid = s.svcs[0].pid.expect("started after its wait");
        assert!(s.svcs[0].due.is_none());
        s.ended(pid, 1 << 8, &poller);
        let left = s.svcs[0].due.expect("waits again").duration_since(Instant::now());
        assert!(left > Duration::from_millis(1500) && left <= Duration::from_secs(2), "{left:?}");

        s.ended(12345, 0, &poller); // an orphan: nothing happens
        // A vendor service of manager 1 is ended with it, without counting or starting it again.
        s.start_stage(Stage::Vendor, &poller);
        s.svcs.push(Svc {
            name: "vendor.x".into(),
            origin: Origin::Vendor { by: 1 },
            restart: true,
            pid: None,
            started: Instant::now(),
            wanted: false,
            ends: VecDeque::new(),
            due: None,
            waits: 0,
            out: None,
            inp: None,
            exe: None,
            domain: None,
        });
        // Started as the test's own child (a vendor command switches user, which needs root).
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        s.svcs[2].pid = Some(child.id() as i32);
        s.svcs[2].wanted = true;
        let (m, v) = (s.svcs[1].pid.unwrap(), s.svcs[2].pid.unwrap());
        s.ended(m, 9, &poller);
        assert!(s.svcs[1].pid.is_some(), "the manager runs again");
        assert!(!s.svcs[2].wanted);
        s.ended(v, 9, &poller);
        assert!(s.svcs[2].pid.is_none() && s.svcs[2].ends.is_empty(), "not counted, not started again");
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(child.wait().unwrap().signal(), Some(9), "killed with its manager");
        // Shutting down: nothing waits to be started.
        s.svcs[0].due = Some(Instant::now());
        s.stop_all();
        s.start_due(&poller);
        assert!(s.svcs[0].pid.is_none() && s.svcs[0].due.is_none());
    }

    #[test]
    fn a_parent_from_proc_stat() {
        assert_eq!(parent_in_stat("1234 (wmt_launcher) S 1 1234 0 0"), Some(1));
        assert_eq!(parent_in_stat("1234 (a) b) S 77 0"), Some(77), "a name with a `)` and a space");
        for broken in ["", "1234 (a", "1234 (a) S", "1234 (a) S x", "1234 (a) S 99999999999"] {
            assert_eq!(parent_in_stat(broken), None, "{broken:?}");
        }
    }

    /// A caller is the service whose process it is, or whose process started it: a program it runs moves it to
    /// the policy's domain for that program.
    #[test]
    fn who_a_caller_is() {
        use crate::propsvc::Who;
        let me = std::process::id() as i32;
        let svc = |origin: Origin, domain: Option<&str>| Svc {
            name: "s".into(),
            origin,
            restart: true,
            pid: Some(me),
            started: Instant::now(),
            wanted: true,
            ends: VecDeque::new(),
            due: None,
            waits: 0,
            out: None,
            inp: None,
            exe: exe_of(me),
            domain: domain.map(str::to_string),
        };
        let mut child = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        let kid = child.id() as i32;
        // `spawn` can return before the kernel names the child's new program in /proc: wait for it (bounded).
        let end = Instant::now() + Duration::from_secs(5);
        let sleep = loop {
            let now = exe_of(kid).unwrap();
            if now != exe_of(me).unwrap() || Instant::now() > end {
                break now;
            }
            std::thread::yield_now();
        };
        let mut r = vendorrc::sepolicy::Rules::default();
        r.policy.read("(type d) (type e) (type sleep_exec) (typetransition d sleep_exec process e)");
        let vendor = [svc(Origin::Driver, Some("d"))];
        assert_eq!(who(&vendor, Some(&r), me), Who::Vendor(Some("d".into())));
        assert_eq!(who(&vendor, Some(&r), kid), Who::Vendor(Some("d".into())), "no rule for its program: kept");
        r.files.read(&format!("{sleep} u:object_r:sleep_exec:s0\n"));
        assert_eq!(who(&vendor, Some(&r), kid), Who::Vendor(Some("e".into())), "the policy's transition");
        assert_eq!(who(&[svc(Origin::Driver, None)], Some(&r), kid), Who::Vendor(None));
        let own = [svc(Origin::Own { argv: vec![], stage: Stage::Vendor, talk: Talk::Nothing, limits: None }, None)];
        assert_eq!(who(&own, Some(&r), kid), Who::Lumen);
        assert_eq!(who(&[], Some(&r), kid), Who::Stranger);
        assert_eq!(who(&vendor, Some(&r), i32::MAX), Who::Stranger, "gone");
        child.kill().unwrap();
        child.wait().unwrap();
    }

    /// A client of the HALs (wifid) starts once every manager of the image has said `ready` and the vendor's
    /// one-shots have ended, once.
    #[test]
    fn hal_clients_start_when_the_vendor_boot_settled() {
        let conf: HashMap<String, String> = [
            ("bridge", ""),
            ("hwservicemanager", "sleep 30"),
            ("servicemanager", ""),
            ("vndservicemanager", "sleep 30"),
            ("appd", ""),
            ("wifid", "sleep 30"),
            ("shell", "sleep 30"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
        let poller = Poller::new().unwrap();
        let mut s = Supervisor::new(&conf, 16);
        let at = |s: &Supervisor, n: &str| s.svcs.iter().position(|x| x.name == n).unwrap();
        let (hw, vnd, wifi) = (at(&s, "hwservicemanager"), at(&s, "vndservicemanager"), at(&s, "wifid"));
        let shell = at(&s, "shell");
        s.start_stage(Stage::Vendor, &poller);
        s.up = true;
        // A vendor one-shot (a driver loader) still runs.
        let mut loader = std::process::Command::new("sleep").arg("30").spawn().unwrap();
        s.svcs.push(Svc {
            name: "loader".into(),
            origin: Origin::Driver,
            restart: false,
            pid: Some(loader.id() as i32),
            started: Instant::now(),
            wanted: true,
            ends: VecDeque::new(),
            due: None,
            waits: 0,
            out: None,
            inp: None,
            exe: None,
            domain: None,
        });
        s.settled(&poller);
        assert!(s.svcs[wifi].pid.is_none(), "no manager ready yet");
        s.line(hw, "ready", &poller);
        assert!(s.svcs[wifi].pid.is_none() && s.svcs[shell].pid.is_none(), "one manager of two");
        s.line(vnd, "ready", &poller);
        assert!(s.svcs[wifi].pid.is_none(), "the loader still runs");
        // The shell is no client of the driver being loaded: it starts with the managers (D112).
        let shown = s.svcs[shell].pid.expect("the shell does not wait for a driver's loader");
        loader.kill().unwrap();
        let _ = loader.wait();
        s.ended(loader.id() as i32, 9, &poller);
        let pid = s.svcs[wifi].pid.expect("settled");
        s.line(hw, "ready", &poller);
        assert_eq!(s.svcs[wifi].pid, Some(pid), "a manager back again does not start it twice");
        assert_eq!(s.svcs[shell].pid, Some(shown), "nor the shell");
        for i in [hw, vnd, wifi, shell] {
            lsys::signal(s.svcs[i].pid.unwrap(), lsys::SIGKILL).unwrap();
        }
    }

    #[test]
    fn every_service_but_the_bridge_has_its_own_uid_in_the_block() {
        let mut uids = vec![];
        for s in TABLE {
            match &s.limits {
                None => assert_eq!(s.name, "lumd", "only the dev bridge runs as root (D45 (3))"),
                Some(l) => {
                    assert!((8000..8100).contains(&l.uid), "{}: daemons below the apps' ids", s.name);
                    assert!(
                        lsys::sandbox::filter(
                            &[lsys::sandbox::RUNTIME, l.syscalls].concat(),
                            lsys::sandbox::Spawn::Threads
                        )
                        .is_some()
                    );
                    uids.push(l.uid);
                }
            }
        }
        let n = uids.len();
        uids.sort();
        uids.dedup();
        assert_eq!(uids.len(), n, "one uid per service");
        let shell = TABLE.iter().find(|s| s.name == "shell").and_then(|s| s.limits.as_ref()).map(|l| l.uid);
        assert_eq!(shell, Some(lsys::ids::SHELL), "the uid the other services accept the shell by");
        assert!(UID_BLOCK.clone().all(|id| !vendorrc::Names::is_fixed(id)), "no Android fixed id in the block");
        assert!(vendorrc::Names::is_fixed(1000) && vendorrc::Names::is_fixed(3012) && vendorrc::Names::is_fixed(9999));
    }

    #[test]
    fn a_shipped_id_in_the_block_stops_services_with_limits() {
        let poller = Poller::new().unwrap();
        // No services: only the recorded reason is checked (the host applies no limits, D45 numbers are arm64's).
        let mut s = Supervisor::new(&HashMap::new(), 16);
        s.svcs.clear();
        let mut names = vendorrc::Names::default();
        names.add_file("vendor_foo:x:8001:8001::/:/bin/false\nvendor_ok:x:2901:2901::/:/bin/false\n");
        s.vendor_ready((vendorrc::Scripts::default(), names), &poller);
        assert_eq!(s.clash.as_deref(), Some("the partitions ship ids in Lumen's block 8000..8900: vendor_foo=8001"));
        let mut ok = Supervisor::new(&HashMap::new(), 16);
        ok.svcs.clear();
        ok.vendor_ready((vendorrc::Scripts::default(), vendorrc::Names::default()), &poller);
        assert!(ok.clash.is_none());
    }

    #[test]
    fn a_name_belongs_to_the_service_whose_script_declares_it() {
        let mut scripts = vendorrc::Scripts::default();
        scripts.parse(
            "/vendor/etc/init/hal.rc",
            "service vendor.gralloc /vendor/bin/hw/alloc\n    user system\n    \
             interface android.hardware.graphics.allocator@2.0::IAllocator default\n\
             service vendor.light /vendor/bin/hw/light\n    user root\n    interface aidl android.hardware.light.ILights/default\n",
        );
        let mut s = Supervisor::new(&HashMap::new(), 16);
        s.vendor = Some((scripts, vendorrc::Names::default()));
        for (name, pid) in [("vendor.gralloc", 100), ("vendor.light", 200)] {
            s.svcs.push(Svc {
                name: name.into(),
                origin: Origin::Vendor { by: 1 },
                restart: true,
                pid: Some(pid),
                started: Instant::now(),
                wanted: true,
                ends: VecDeque::new(),
                due: None,
                waits: 0,
                out: None,
                inp: None,
                exe: None,
                domain: None,
            });
        }
        let alloc = "android.hardware.graphics.allocator@2.0::IAllocator/default";
        assert_eq!(s.may_register(100, 1000, alloc), Ok(()));
        assert_eq!(s.may_register(200, 0, "android.hardware.light.ILights/default"), Ok(()));
        // Started as root, it may have become another user itself.
        assert_eq!(s.may_register(200, 1010, "android.hardware.light.ILights/default"), Ok(()));
        let no = |r: Result<(), String>| r.unwrap_err();
        assert_eq!(no(s.may_register(100, 0, alloc)), "vendor.gralloc runs as uid 0, its script names system (1000)");
        assert_eq!(no(s.may_register(200, 0, alloc)), "the script of vendor.light does not declare it");
        assert_eq!(no(s.may_register(300, 1000, alloc)), "pid 300 is no vendor service init started");
        // Lumen's own services are no vendor services: they register nothing.
        s.svcs[0].pid = Some(400);
        assert_eq!(no(s.may_register(400, 0, alloc)), "pid 400 is no vendor service init started");
    }

    #[test]
    fn groups_of_device_nodes() {
        // Host: /dev/null is root's (nothing); a missing directory gives nothing.
        assert!(node_groups(&["/nonexistent"], &["/dev/null"]).is_empty());
    }

    #[test]
    fn only_a_dev_build_starts_the_bridge_by_itself() {
        let bridge: Vec<&Spec> = TABLE.iter().filter(|s| s.limits.is_none()).collect();
        assert_eq!(bridge.len(), 1);
        assert_eq!(bridge[0].name, "lumd");
        let stage = if cfg!(feature = "dev") { Stage::Early } else { Stage::Developer };
        assert_eq!(bridge[0].stage, stage, "D42, D62");
    }

    #[cfg(feature = "dev")]
    #[test]
    fn the_image_chooses_services_and_command_lines() {
        let conf: HashMap<String, String> = [("bridge", "/lumen/lumd --usb --allow-reboot"), ("servicemanager", "")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        let s = Supervisor::new(&conf, 16);
        let names: Vec<&str> = s.svcs.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["lumd", "hwservicemanager", "vndservicemanager", "appd", "wifid", "sensors", "shell"]);
        let Some(Origin::Own { argv, .. }) = s.svcs.first().map(|s| &s.origin) else { panic!() };
        assert_eq!(argv, &["/lumen/lumd", "--usb", "--allow-reboot"]);
    }
}
