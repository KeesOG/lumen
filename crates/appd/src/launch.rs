//! Starting an app (D10, D49 (1)): a child process that holds nothing of the shell's but its connection. Between
//! fork and exec, with only syscalls (nothing allocates there):
//! - descriptors: the connection becomes 3, stdin and stdout /dev/null, stderr stays (logs); an installed app's own
//!   data folder is 4 (D64); every other one closes;
//! - files: its own mount namespace, private, with a read-only tmpfs as its root (chroot). For an installed app it
//!   holds `/app`, the app's verified image (read-only, nosuid, nodev, as appd mounted it), and `/data`, its own
//!   folder (nosuid, nodev, noexec). Descriptor 4 is opened from `/data` after the chroot, so `..` from it stops at
//!   the app's root (no openat2 on 4.9 kernels: a folder opened outside could walk out). The program is run through
//!   a descriptor opened before (`execveat`), so its file need not be inside that root;
//! - other namespaces (network, IPC, hostname) when the kernel has them (the reference phone's 4.9 has none);
//! - [`lsys::sandbox::Sandbox`]: its own uid and gid, no capabilities, no-new-privileges, a seccomp allow-list;
//! - it dies with the process that started it (`PR_SET_PDEATHSIG`): appd, or the shell for `--app` dev runs.
//!
//! On a PC (`--host`) the namespaces and the sandbox are skipped: the simulator runs apps as the user.

use appproto::Conn;
use lsys::sandbox::{Sandbox, nr};
use std::ffi::{CString, c_char};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// App uids and gids: one each, from this block (above Lumen's daemons' 8000..8100; Android defines nothing in
/// 8000–9996). init refuses limits when the partitions ship ids here (D45). The first is the shell's for `--app`
/// dev runs; appd gives installed apps the others ([`INSTALLED_IDS`]).
pub const APP_IDS: std::ops::Range<u32> = 8100..8900;
pub const INSTALLED_IDS: std::ops::Range<u32> = 8101..8900;

/// The descriptor an installed app finds its own data folder at (D64), like stdin is 0.
pub const DATA_FD: i32 = 4;

/// Syscalls an app may make beyond [`lsys::sandbox::RUNTIME`]: its connection (`sendmsg`, `recvmsg`), the start of a
/// Rust program (`ppoll` on descriptors 0-2, `fstat`), its own exec (`execveat`) and files under its handles
/// (`openat` and friends: within its own root, which holds nothing but its image and its folder).
pub const APP_SYSCALLS: &[u32] = &[
    nr::SENDMSG,
    nr::RECVMSG,
    nr::PPOLL,
    nr::FSTAT,
    nr::EXECVEAT,
    nr::OPENAT,
    nr::NEWFSTATAT,
    nr::GETDENTS64,
    nr::LSEEK,
    nr::PREAD64,
    nr::PWRITE64,
    nr::FTRUNCATE,
    nr::FSYNC,
    nr::MKDIRAT,
    nr::UNLINKAT,
    nr::RENAMEAT,
    nr::FCNTL,
];

pub struct Running {
    pub pid: i32,
    pub conn: Conn,
}

unsafe extern "C" {
    fn fork() -> i32;
    fn dup2(old: i32, new: i32) -> i32;
    fn dup3(old: i32, new: i32, flags: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn unshare(flags: i32) -> i32;
    fn mount(src: *const c_char, target: *const c_char, fstype: *const c_char, flags: u64, data: *const c_char) -> i32;
    fn chdir(path: *const c_char) -> i32;
    fn chroot(path: *const c_char) -> i32;
    fn prctl(op: i32, a: u64, b: u64, c: u64, d: u64) -> i32;
    fn syscall(n: i64, ...) -> i64;
    fn write(fd: i32, buf: *const std::ffi::c_void, n: usize) -> isize;
    fn _exit(code: i32) -> !;
    fn kill(pid: i32, sig: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn getrlimit(res: i32, lim: *mut [u64; 2]) -> i32;
    fn setrlimit(res: i32, lim: *const [u64; 2]) -> i32;
    fn mkdir(path: *const c_char, mode: u32) -> i32;
    fn open(path: *const c_char, flags: i32, ...) -> i32;
}

const O_CLOEXEC: i32 = 0o2000000;
const F_SETFD: i32 = 2;
const F_DUPFD_CLOEXEC: i32 = 1030;
const CLONE_NEWNS: i32 = 0x0002_0000;
const OTHER_NAMESPACES: [i32; 3] =
    [0x4000_0000 /* NEWNET */, 0x0800_0000 /* NEWIPC */, 0x0400_0000 /* NEWUTS */];
const MS_RDONLY: u64 = 1;
const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_NOEXEC: u64 = 8;
const MS_REC: u64 = 0x4000;
const MS_REMOUNT: u64 = 32;
const MS_BIND: u64 = 4096;
const O_DIRECTORY: i32 = if cfg!(target_arch = "aarch64") { 0o40000 } else { 0o200000 };
const MS_PRIVATE: u64 = 1 << 18;
const AT_EMPTY_PATH: i64 = 0x1000;
const SYS_EXECVEAT: i64 = if cfg!(target_arch = "aarch64") { 281 } else { 322 };
const PR_SET_PDEATHSIG: i32 = 1;

/// What one app may hold of the phone (AUDIT S17 (3)), soft and hard the same so the app cannot raise them:
/// (resource, limit). Its uid is its own, so the thread count is the app's alone. Memory is not here: that is
/// the kernel's choice of who ends first ([`APP_OOM_SCORE`]) until the life cycle (D96) gives apps memory budgets.
const APP_LIMITS: [(i32, u64); 3] = [
    (4 /* RLIMIT_CORE */, 0),      // no memory dump of an app lands anywhere
    (6 /* RLIMIT_NPROC */, 256),   // threads: a loop that makes them ends at the app, not at the phone
    (7 /* RLIMIT_NOFILE */, 1024), // descriptors (kernel memory)
];
/// When memory runs out the kernel ends an app before any system service (theirs stay at 0).
const APP_OOM_SCORE: &[u8] = b"900";
const EINVAL: i32 = 22;

/// A descriptor moved to 10 or above (close-on-exec), so the child's renumbering to 0-4 cannot overwrite it.
fn high(fd: OwnedFd) -> io::Result<OwnedFd> {
    // SAFETY: fcntl on a descriptor we own; the new one is installed for us.
    let n = unsafe { fcntl(fd.as_raw_fd(), F_DUPFD_CLOEXEC, 10) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: just installed for us.
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

/// Starts the program at `path` as app number `slot` (its uid is `APP_IDS.start + slot`), in an empty root.
pub fn start(path: &str, slot: u32, host: bool) -> io::Result<Running> {
    let uid = APP_IDS.start.checked_add(slot).ok_or(io::Error::other("no app id"))?;
    start_in(path, None, uid, host)
}

/// An installed app's files: its mounted image and its own data folder (both paths in appd's view).
pub struct Files<'a> {
    pub image: &'a str,
    pub data: &'a str,
}

/// Starts the program at `path` as `uid` (in [`APP_IDS`]) with an installed app's `files` as its whole file tree,
/// or an empty one.
pub fn start_in(path: &str, files: Option<Files>, uid: u32, host: bool) -> io::Result<Running> {
    if !APP_IDS.contains(&uid) {
        return Err(io::Error::other("no app id"));
    }
    let (ours, theirs) = Conn::pair()?;
    let theirs = high(theirs.into_fd())?;
    let bin = high(std::fs::File::open(path)?.into())?;
    let null = high(std::fs::OpenOptions::new().read(true).write(true).open("/dev/null")?.into())?;
    let sandbox = if host { None } else { Some(Sandbox::new(uid, uid, vec![], 0, APP_SYSCALLS)?) };
    let mut lim = [0u64; 2];
    // SAFETY: RLIMIT_NOFILE (7) into a live two-word buffer.
    let top = if unsafe { getrlimit(7, &mut lim) } == 0 { lim[0].min(65_536) as i32 } else { 1024 };
    let c = |s: &str| CString::new(s).map_err(|_| io::Error::other("NUL"));
    let own = match &files {
        Some(f) => Some((c(f.image)?, c(f.data)?)),
        None => None,
    };
    let (empty, root, dot, tmpfs, opts, name) =
        (c("")?, c("/proc")?, c(".")?, c("tmpfs")?, c("size=16k,mode=555")?, c(path)?);
    let (app_at, data_at) = (c("/proc/app")?, c("/proc/data")?);
    let argv = [name.as_ptr(), std::ptr::null()];
    let envp: [*const c_char; 1] = [std::ptr::null()];
    let (sock, binfd, nullfd) = (theirs.as_raw_fd(), bin.as_raw_fd(), null.as_raw_fd());

    // SAFETY: fork; the child below makes only syscalls on values prepared above, then execs or exits.
    let pid = unsafe { fork() };
    if pid < 0 {
        return Err(io::Error::last_os_error());
    }
    if pid == 0 {
        // SAFETY: in the child; each call is a syscall on live, NUL-terminated buffers and descriptors made above.
        unsafe {
            let fail = |what: &[u8]| -> ! {
                let _ = write(2, b"app start: ".as_ptr().cast(), 11);
                let _ = write(2, what.as_ptr().cast(), what.len());
                _exit(127)
            };
            prctl(PR_SET_PDEATHSIG, 9, 0, 0, 0);
            if dup2(sock, 3) != 3 || dup3(binfd, 5, O_CLOEXEC) != 5 || dup2(nullfd, 0) != 0 || dup2(nullfd, 1) != 1 {
                fail(b"descriptors\n");
            }
            close(DATA_FD);
            for fd in 6..top {
                close(fd);
            }
            fcntl(3, F_SETFD, 0);
            if !host {
                // While /proc is still the kernel's and the ids are still appd's.
                let score = open(c"/proc/self/oom_score_adj".as_ptr(), 1 /* O_WRONLY */ | O_CLOEXEC);
                if score < 0 || write(score, APP_OOM_SCORE.as_ptr().cast(), APP_OOM_SCORE.len()) != 3 {
                    fail(b"oom score\n");
                }
                close(score);
                for (what, most) in APP_LIMITS {
                    if setrlimit(what, &[most, most]) != 0 {
                        fail(b"limits\n");
                    }
                }
                if unshare(CLONE_NEWNS) != 0
                    || mount(empty.as_ptr(), c"/".as_ptr(), empty.as_ptr(), MS_REC | MS_PRIVATE, std::ptr::null()) != 0
                {
                    fail(b"mount namespace\n");
                }
                for ns in OTHER_NAMESPACES {
                    // last_os_error reads errno only (no allocation).
                    if unshare(ns) != 0 && io::Error::last_os_error().raw_os_error() != Some(EINVAL) {
                        fail(b"namespace\n");
                    }
                }
                let flags = MS_RDONLY | MS_NOSUID | MS_NODEV | MS_NOEXEC;
                let null = std::ptr::null();
                let mounted = match &own {
                    None => mount(tmpfs.as_ptr(), root.as_ptr(), tmpfs.as_ptr(), flags, opts.as_ptr()) == 0,
                    // A tmpfs root with the image at /app and the folder at /data, then made read-only. The image's
                    // own mount carries read-only, nosuid, nodev (appd mounted it so); the bind keeps them.
                    Some((image, data)) => {
                        let rw = MS_NOSUID | MS_NODEV | MS_NOEXEC;
                        mount(tmpfs.as_ptr(), root.as_ptr(), tmpfs.as_ptr(), rw, opts.as_ptr()) == 0
                            && mkdir(app_at.as_ptr(), 0o555) == 0
                            && mkdir(data_at.as_ptr(), 0o555) == 0
                            && mount(image.as_ptr(), app_at.as_ptr(), null, MS_BIND, null) == 0
                            && mount(
                                null,
                                app_at.as_ptr(),
                                null,
                                MS_REMOUNT | MS_BIND | MS_RDONLY | MS_NOSUID | MS_NODEV,
                                null,
                            ) == 0
                            && mount(data.as_ptr(), data_at.as_ptr(), null, MS_BIND, null) == 0
                            && mount(null, data_at.as_ptr(), null, MS_REMOUNT | MS_BIND | rw, null) == 0
                            && mount(null, root.as_ptr(), null, MS_REMOUNT | flags, opts.as_ptr()) == 0
                    }
                };
                if !mounted || chdir(root.as_ptr()) != 0 || chroot(dot.as_ptr()) != 0 || chdir(c"/".as_ptr()) != 0 {
                    fail(b"root\n");
                }
                if own.is_some() {
                    // Opened inside the root, so it cannot lead out of it (D64 (3)).
                    // 4 is free, so open may return it itself: then it only loses close-on-exec.
                    let d = open(c"/data".as_ptr(), O_DIRECTORY | O_CLOEXEC);
                    let placed = if d == DATA_FD {
                        fcntl(d, F_SETFD, 0) == 0
                    } else {
                        d >= 0 && dup3(d, DATA_FD, 0) == DATA_FD && close(d) == 0
                    };
                    if !placed {
                        fail(b"data\n");
                    }
                }
                if let Some(s) = &sandbox
                    && s.enter().is_err()
                {
                    fail(b"sandbox\n");
                }
            }
            syscall(SYS_EXECVEAT, 5i64, empty.as_ptr(), argv.as_ptr(), envp.as_ptr(), AT_EMPTY_PATH);
            fail(b"exec\n");
        }
    }
    drop((theirs, bin, null));
    Ok(Running { pid, conn: ours })
}

/// Ends the app and collects it.
pub fn stop(r: Running) -> Option<i32> {
    let _ = r.conn.send(&appproto::Msg::Close(appproto::Close {}));
    drop(r.conn);
    let mut status = 0;
    // SAFETY: signal and wait on our own child.
    unsafe {
        kill(r.pid, 9);
        (waitpid(r.pid, &mut status, 0) == r.pid).then_some(status)
    }
}

/// Collects the app if it has ended by itself (exit status), without waiting.
pub fn ended(pid: i32) -> Option<i32> {
    let mut status = 0;
    // SAFETY: WNOHANG wait on our own child.
    (unsafe { waitpid(pid, &mut status, 1) } == pid).then_some(status)
}
