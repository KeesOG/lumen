//! Lumen's thin layer over the kernel and the C runtime (bionic on phones, glibc/musl on hosts): the few calls
//! std does not offer, declared by hand (D14: no crates). Safe wrappers where the contract is simple.

// init links this crate: a panic here is a kernel panic (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

pub mod event;

/// Lumen's own ids that more than one program needs to know (init's service table gives each service its uid; a
/// test there checks these match).
pub mod ids {
    /// The shell (D83): the sockets of Lumen's services it talks to accept it by this uid.
    pub const SHELL: u32 = 8005;
}
pub mod initlink;
pub mod kcrypt;
pub mod question;
pub mod sandbox;

use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::os::fd::RawFd;
use std::time::Duration;

unsafe extern "C" {
    pub fn ioctl(fd: i32, req: u64, ...) -> i32;
    pub fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64) -> *mut c_void;
    pub fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn dlopen(name: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(h: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlerror() -> *const c_char;
}

pub const PROT_READ: i32 = 1;
pub const MAP_PRIVATE: i32 = 2;
pub const PROT_WRITE: i32 = 2;
pub const MAP_SHARED: i32 = 1;
const RTLD_NOW: i32 = 2;

/// `ioctl` returning the kernel's error as `io::Error`.
///
/// # Safety
/// `arg` must point to memory of the size and layout `req` encodes, valid for the call.
pub unsafe fn ioctl_ptr<T>(fd: RawFd, req: u64, arg: *mut T) -> io::Result<i32> {
    // SAFETY: forwarded contract.
    let r = unsafe { ioctl(fd, req, arg) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

/// Opens `path` for reading only if it is a plain file: a link in its last part is refused, a pipe or device
/// is neither waited for nor read. For files that a less trusted program could have put there.
pub fn open_plain(path: &std::path::Path) -> io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;
    const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") { 0o100_000 } else { 0o400_000 };
    let f = std::fs::OpenOptions::new().read(true).custom_flags(O_NOFOLLOW | O_NONBLOCK).open(path)?;
    if f.metadata()?.is_file() { Ok(f) } else { Err(io::Error::new(io::ErrorKind::InvalidInput, "not a plain file")) }
}

/// A plain file below `root`, reached without following a link at any step: every folder on the way is opened
/// as a folder that is no link, the file as [`open_plain`] opens one. `root` is a place only Lumen makes (a
/// mount point); `parts` are the names below it, where another program may write and could have put a link
/// in a folder's place to lead the reader elsewhere.
pub fn open_plain_under(root: &std::path::Path, parts: &[&str]) -> io::Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    const O_DIRECTORY: i32 = if cfg!(target_arch = "aarch64") { 0o40_000 } else { 0o200_000 };
    const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") { 0o100_000 } else { 0o400_000 };
    unsafe extern "C" {
        fn openat(dir: i32, path: *const c_char, flags: i32, ...) -> i32;
    }
    let bad = |why: &str| io::Error::new(io::ErrorKind::InvalidInput, why.to_string());
    let (name, folders) = parts.split_last().ok_or_else(|| bad("no file named"))?;
    let c = CString::new(root.as_os_str().as_bytes()).map_err(|_| bad("a NUL byte in a path"))?;
    // SAFETY: a valid C string; flags that need no mode argument.
    let mut at = owned(unsafe { c_open(c.as_ptr(), O_DIRECTORY | O_CLOEXEC) })?;
    let step = |at: &std::os::fd::OwnedFd, part: &str, flags: i32| -> io::Result<std::os::fd::OwnedFd> {
        if part.is_empty() || part == "." || part == ".." || part.contains('/') {
            return Err(bad("not one name"));
        }
        let c = cstr(part)?;
        // SAFETY: a descriptor this function holds open, a valid C string, flags that need no mode argument.
        owned(unsafe { openat(at.as_raw_fd(), c.as_ptr(), flags | O_NOFOLLOW | O_CLOEXEC) })
    };
    for part in folders {
        at = step(&at, part, O_DIRECTORY)?;
    }
    let f = std::fs::File::from(step(&at, name, O_NONBLOCK)?);
    if f.metadata()?.is_file() { Ok(f) } else { Err(bad("not a plain file")) }
}

/// [`open_plain_under`], then the whole file when it is at most `most` bytes (an error past that).
pub fn read_plain_under(root: &std::path::Path, parts: &[&str], most: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    open_plain_under(root, parts)?.take(most.saturating_add(1)).read_to_end(&mut out)?;
    if out.len() as u64 > most {
        Err(io::Error::new(io::ErrorKind::InvalidData, "longer than such a file is"))
    } else {
        Ok(out)
    }
}

/// Has the kernel ask a silent peer of this TCP connection whether it is still there: after `idle` seconds
/// without traffic, every `every` seconds, and ends the connection after `tries` unanswered questions (reads
/// and writes then fail). Without it a connection whose other end vanished (a computer that went to sleep)
/// stays open for ever.
pub fn tcp_keepalive(fd: &impl std::os::fd::AsRawFd, idle: u32, every: u32, tries: u32) -> io::Result<()> {
    const SOL_SOCKET: i32 = 1;
    const SO_KEEPALIVE: i32 = 9;
    const IPPROTO_TCP: i32 = 6;
    const TCP_KEEPIDLE: i32 = 4;
    const TCP_KEEPINTVL: i32 = 5;
    const TCP_KEEPCNT: i32 = 6;
    for (level, name, value) in [
        (IPPROTO_TCP, TCP_KEEPIDLE, idle),
        (IPPROTO_TCP, TCP_KEEPINTVL, every),
        (IPPROTO_TCP, TCP_KEEPCNT, tries),
        (SOL_SOCKET, SO_KEEPALIVE, 1),
    ] {
        let value = value as i32;
        // SAFETY: a descriptor the caller holds open; the value is 4 valid bytes for the call.
        if unsafe { setsockopt(fd.as_raw_fd(), level, name, (&raw const value).cast(), 4) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// [`open_plain`], then the whole file when it is at most `most` bytes (an error past that).
pub fn read_plain(path: &std::path::Path, most: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut out = Vec::new();
    open_plain(path)?.take(most.saturating_add(1)).read_to_end(&mut out)?;
    if out.len() as u64 > most {
        Err(io::Error::new(io::ErrorKind::InvalidData, "longer than such a file is"))
    } else {
        Ok(out)
    }
}

/// `ioctl` whose argument is a number, not a pointer; the kernel's answer or its error.
pub fn ioctl_value(fd: RawFd, req: u64, arg: u64) -> io::Result<i32> {
    // SAFETY: the kernel reads `arg` as a value for the requests this is used with; no memory is passed.
    let r = unsafe { ioctl(fd, req, arg) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

/// A shared, writable mapping of a device or file; unmapped on drop.
pub struct Mapping {
    ptr: *mut u8,
    len: usize,
}

// SAFETY: a mapping is plain memory; who writes it when is the user's protocol (binder: only the kernel).
unsafe impl Send for Mapping {}
// SAFETY: as above.
unsafe impl Sync for Mapping {}

impl Mapping {
    pub fn shared(fd: RawFd, len: usize) -> io::Result<Self> {
        // SAFETY: a fresh mapping chosen by the kernel; checked for MAP_FAILED below.
        let p = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, 0) };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr: p.cast(), len })
    }
    /// A private read-only mapping (the binder driver's receive area: the kernel writes, we read).
    pub fn read_only(fd: RawFd, len: usize) -> io::Result<Self> {
        // SAFETY: as in shared().
        let p = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ, MAP_PRIVATE, fd, 0) };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr: p.cast(), len })
    }
    pub fn len(&self) -> usize {
        self.len
    }
    /// The mapped addresses (start, end).
    pub fn range(&self) -> (usize, usize) {
        (self.ptr as usize, self.ptr as usize + self.len)
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// A shared, writable mapping of `len` bytes of `fd` from `offset` (a multiple of the page size).
    pub fn shared_at(fd: RawFd, offset: u64, len: usize) -> io::Result<Self> {
        // SAFETY: as in shared().
        let p = unsafe { mmap(std::ptr::null_mut(), len, PROT_READ | PROT_WRITE, MAP_SHARED, fd, offset as i64) };
        if p as isize == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr: p.cast(), len })
    }
    pub fn as_ptr(&self) -> *mut u8 {
        self.ptr
    }
    /// The bytes, read-only. For a shared mapping another process may change them at any time: what is read is
    /// foreign (checked, read once), unless this process is the only writer (init and the property area).
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: the mapping is `len` bytes, readable, and lives as long as self; u8 has no invalid values.
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: the mapping is `len` bytes, writable, and lives as long as self.
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: ptr/len came from mmap.
        unsafe { munmap(self.ptr.cast(), self.len) };
    }
}

/// A loaded shared library (never unloaded: drivers don't survive dlclose well).
#[derive(Clone, Copy)]
pub struct Library(*mut c_void);

impl Library {
    pub fn open(path: &str) -> Result<Self, String> {
        let c = CString::new(path).map_err(|e| e.to_string())?;
        // SAFETY: c is a valid C string.
        let h = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
        if h.is_null() { Err(format!("dlopen {path}: {}", last_dl_error())) } else { Ok(Self(h)) }
    }
    /// The address of `name`, or null.
    pub fn sym(&self, name: &CStr) -> *mut c_void {
        // SAFETY: handle from dlopen, valid C string.
        unsafe { dlsym(self.0, name.as_ptr()) }
    }
}

fn last_dl_error() -> String {
    // SAFETY: dlerror returns null or a valid C string owned by the runtime.
    let e = unsafe { dlerror() };
    if e.is_null() {
        return "unknown".into();
    }
    // SAFETY: non-null, so a NUL-terminated string the runtime keeps until the next dl* call on this thread.
    unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
}

/// Monotonic clock in nanoseconds (for frame timing).
pub fn now_ns() -> u64 {
    use std::sync::OnceLock;
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_nanos() as u64
}

pub fn ms(d: u64) -> f64 {
    Duration::from_nanos(d).as_secs_f64() * 1000.0
}

unsafe extern "C" {
    fn statfs(path: *const std::ffi::c_char, buf: *mut [u64; 16]) -> i32;
    fn mount(src: *const c_char, target: *const c_char, fstype: *const c_char, flags: u64, data: *const c_void) -> i32;
    fn umount2(target: *const c_char, flags: i32) -> i32;
    fn syscall(n: i64, ...) -> i64;
    fn sync();
    fn kill(pid: i32, sig: i32) -> i32;
    fn mknod(path: *const c_char, mode: u32, dev: u64) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

/// A path or option text for a system call. Such text may come from a maker's file: one with a NUL byte in
/// it names nothing and is an error, never a panic (init links this).
fn cstr(s: &str) -> io::Result<CString> {
    CString::new(s).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a NUL byte in a path"))
}

/// getrandom(2) with no flags: waits until the kernel's pool is seeded, then fills `buf`. Keys come from here.
pub fn random(buf: &mut [u8]) -> io::Result<()> {
    const SYS_GETRANDOM: i64 = if cfg!(target_arch = "aarch64") { 278 } else { 318 };
    let mut done = 0;
    while let Some(rest) = buf.get_mut(done..).filter(|r| !r.is_empty()) {
        // SAFETY: the kernel writes at most `rest.len()` bytes into `rest`.
        let n = unsafe { syscall(SYS_GETRANDOM, rest.as_mut_ptr(), rest.len(), 0u64) };
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        done += n as usize;
    }
    Ok(())
}

/// Overwrites secret bytes so the compiler cannot drop the writes as dead.
pub fn wipe(secret: &mut [u8]) {
    for b in secret.iter_mut() {
        // SAFETY: `b` is a valid, aligned, exclusive reference.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// The size of the filesystem mounted at `path` and what of it is free for use, in KiB (statfs(2)).
pub fn fs_space_kib(path: &str) -> io::Result<(u64, u64)> {
    let p = cstr(path)?;
    // The kernel's `struct statfs` on 64-bit Linux is 15 words (120 bytes): type, block size, blocks, free,
    // available, files, free files, id (one word), name length, fragment size, flags, 4 spare.
    let mut buf = [0u64; 16];
    // SAFETY: a valid C string, and a buffer larger than the structure the call fills.
    if unsafe { statfs(p.as_ptr(), &raw mut buf) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let [_, bsize, blocks, _, avail, ..] = buf;
    let kib = |n: u64| n.checked_mul(bsize).map(|b| b / 1024);
    match (kib(blocks), kib(avail)) {
        (Some(t), Some(a)) if a <= t => Ok((t, a)),
        _ => Err(io::Error::other("statfs: sizes that cannot be")),
    }
}

/// mount(2). `data` is the filesystem's option string ("" for none).
pub fn mount_fs(src: &str, target: &str, fstype: &str, flags: u64, data: &str) -> io::Result<()> {
    let (s, t, f, d) = (cstr(src)?, cstr(target)?, cstr(fstype)?, cstr(data)?);
    // SAFETY: valid C strings for the call.
    let r = unsafe { mount(s.as_ptr(), t.as_ptr(), f.as_ptr(), flags, d.as_ptr().cast()) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Makes block device `path` read-only in the kernel (BLKROSET) until reboot: no write reaches it after this,
/// whatever later opens or mounts it.
pub fn block_read_only(path: &str) -> io::Result<()> {
    block_set_read_only(path, true)
}

fn block_set_read_only(path: &str, read_only: bool) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const BLKROSET: u64 = 0x125d;
    let f = std::fs::File::open(path)?;
    let on: i32 = read_only.into();
    // SAFETY: valid descriptor; BLKROSET reads one int.
    if unsafe { ioctl(f.as_raw_fd(), BLKROSET, &raw const on) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// A block device opened for one write of Lumen's own: writable while this lives, read-only in the kernel again
/// when it is dropped (if it was before). Anything else (a file, a device that was writable) is left as it is.
pub struct Writable {
    relock: Option<String>,
}

/// Lifts the kernel's read-only hold on block device `path` for as long as the result lives.
pub fn block_writable(path: &str) -> io::Result<Writable> {
    use std::os::unix::fs::FileTypeExt;
    if !std::fs::metadata(path)?.file_type().is_block_device() || !block_is_read_only(path)? {
        return Ok(Writable { relock: None });
    }
    block_set_read_only(path, false)?;
    Ok(Writable { relock: Some(path.to_string()) })
}

impl Drop for Writable {
    fn drop(&mut self) {
        if let Some(path) = self.relock.take() {
            // Nothing to do about a failure here but leave it writable, as it was held for the write.
            let _ = block_set_read_only(&path, true);
        }
    }
}

/// Whether the kernel holds block device `path` read-only (BLKROGET).
pub fn block_is_read_only(path: &str) -> io::Result<bool> {
    use std::os::fd::AsRawFd;
    const BLKROGET: u64 = 0x125e;
    let f = std::fs::File::open(path)?;
    let mut on: i32 = 0;
    // SAFETY: valid descriptor; BLKROGET writes one int.
    if unsafe { ioctl(f.as_raw_fd(), BLKROGET, &raw mut on) } < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(on != 0)
    }
}

/// umount2(2) without flags: the filesystem is written out and released now, or an error (EBUSY while in use).
pub fn unmount_now(target: &str) -> io::Result<()> {
    let t = cstr(target)?;
    // SAFETY: valid C string.
    if unsafe { umount2(t.as_ptr(), 0) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// umount2(2) with MNT_DETACH: the mount goes now, its filesystem when its last user does.
pub fn unmount(target: &str) -> io::Result<()> {
    let t = cstr(target)?;
    // SAFETY: valid C string.
    if unsafe { umount2(t.as_ptr(), 2) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub const SIGKILL: i32 = 9;
pub const SIGTERM: i32 = 15;

/// kill(2).
pub fn signal(pid: i32, sig: i32) -> io::Result<()> {
    // SAFETY: plain integer arguments.
    if unsafe { kill(pid, sig) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

unsafe extern "C" {
    fn setgroups(n: usize, list: *const u32) -> i32;
    fn setresgid(r: u32, e: u32, s: u32) -> i32;
    fn setresuid(r: u32, e: u32, s: u32) -> i32;
    fn prctl(op: i32, a: u64, b: u64, c: u64, d: u64) -> i32;
}

/// In a child between fork and exec: become `uid`/`gid` with supplementary `groups`, limited to the capabilities in
/// `caps` (bit n = capability n), as Android's init does for a `service` block's `user`, `group` and
/// `capabilities` lines:
/// - with a `capabilities` line (`caps != 0`) the bounding set is cut to exactly those, for root services too, so
///   neither root's exec rule nor a file capability can give more; non-root keeps them as ambient capabilities
///   across the uid switch;
/// - without one, a non-root service keeps nothing (inheritable cleared too) and a root service stays full root.
///
/// How a process is run, set on itself before it becomes its user (an init script's `priority`, `ioprio` and
/// `rlimit` lines): its nice value, its I/O class (1 real-time, 2 best effort, 3 idle) and level (0–7), and
/// resource limits (resource number, soft, hard). Only syscalls: safe to call after fork.
pub fn run_as_tuned(nice: Option<i32>, ioprio: Option<(u8, u8)>, rlimits: &[(u32, u64, u64)]) -> io::Result<()> {
    const SYS_SETPRIORITY: i64 = if cfg!(target_arch = "aarch64") { 140 } else { 141 };
    const SYS_IOPRIO_SET: i64 = if cfg!(target_arch = "aarch64") { 30 } else { 251 };
    const SYS_PRLIMIT64: i64 = if cfg!(target_arch = "aarch64") { 261 } else { 302 };
    let ok = |r: i64| if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
    // SAFETY: integers, and a pointer to a live pair for the call; 0 means this process.
    unsafe {
        if let Some(n) = nice {
            ok(syscall(SYS_SETPRIORITY, 0i64, 0i64, i64::from(n)))?;
        }
        if let Some((class, level)) = ioprio {
            ok(syscall(SYS_IOPRIO_SET, 1i64, 0i64, (i64::from(class) << 13) | i64::from(level)))?;
        }
        for (resource, soft, hard) in rlimits {
            let pair = [*soft, *hard];
            ok(syscall(SYS_PRLIMIT64, 0i64, i64::from(*resource), pair.as_ptr(), std::ptr::null::<u64>()))?;
        }
    }
    Ok(())
}

/// `PR_SET_NO_NEW_PRIVS` is not set, as AOSP does not for init services: vendor binaries may carry file
/// capabilities from the vendor's fs_config (D38 sets it with seccomp for Lumen's own daemons).
/// Only syscalls: safe to call after fork (nothing allocates).
pub fn become_user(uid: u32, gid: u32, groups: &[u32], caps: u64) -> io::Result<()> {
    become_user_within(uid, gid, groups, caps, None)
}

/// As [`become_user`]; a service that is not root and has no `capabilities` line can besides never hold more
/// than `within` (the capabilities its own program file carries, [`file_capabilities`]): its bounding set is
/// cut to them (D116). Stops a taken-over maker daemon from running another program whose file grants
/// capabilities this one was never given.
pub fn become_user_within(uid: u32, gid: u32, groups: &[u32], caps: u64, within: Option<u64>) -> io::Result<()> {
    const PR_SET_KEEPCAPS: i32 = 8;
    const PR_CAP_AMBIENT: i32 = 47;
    const PR_CAP_AMBIENT_RAISE: u64 = 2;
    const SYS_CAPSET: i64 = if cfg!(target_arch = "aarch64") { 91 } else { 185 };
    let ok = |r: i64| if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) };
    // _LINUX_CAPABILITY_VERSION_3: (effective, permitted, inheritable) for bits 0–31, then 32–63.
    let capset = |set: u64| {
        let hdr = [0x2008_0522u32, 0];
        let (lo, hi) = (set as u32, (set >> 32) as u32);
        let data = [lo, lo, lo, hi, hi, hi];
        // SAFETY: header and data arrays live for the call, in the layout capset(2) defines for version 3.
        ok(unsafe { syscall(SYS_CAPSET, hdr.as_ptr(), data.as_ptr()) })
    };
    // SAFETY: plain integers and pointers to live slices for the duration of each call.
    unsafe {
        ok(setgroups(groups.len(), groups.as_ptr()) as i64)?;
        ok(setresgid(gid, gid, gid) as i64)?;
        if caps != 0 {
            // Still root with CAP_SETPCAP here.
            drop_bounding(caps)?;
            if uid != 0 {
                ok(prctl(PR_SET_KEEPCAPS, 1, 0, 0, 0) as i64)?;
            }
        } else if let Some(keep) = within.filter(|_| uid != 0) {
            drop_bounding(keep)?;
        }
        ok(setresuid(uid, uid, uid) as i64)?;
    }
    if caps != 0 {
        capset(caps)?;
        for b in (0..64).filter(|b| caps >> b & 1 == 1) {
            // SAFETY: plain integers.
            ok(unsafe { prctl(PR_CAP_AMBIENT, PR_CAP_AMBIENT_RAISE, b, 0, 0) } as i64)?;
        }
    } else if uid != 0 {
        capset(0)?;
    }
    Ok(())
}

/// Makes a file descriptor non-blocking (`O_NONBLOCK` added to its status flags).
pub fn set_nonblocking(fd: &impl std::os::fd::AsRawFd) -> io::Result<()> {
    status_flags(fd, |f| f | O_NONBLOCK as i64)
}

/// Makes a file descriptor blocking again (`O_NONBLOCK` taken off): for one opened without waiting, so the
/// open itself could not hang, whose reads and writes are then to work as usual.
pub fn set_blocking(fd: &impl std::os::fd::AsRawFd) -> io::Result<()> {
    status_flags(fd, |f| f & !(O_NONBLOCK as i64))
}

fn status_flags(fd: &impl std::os::fd::AsRawFd, change: impl Fn(i64) -> i64) -> io::Result<()> {
    const F_GETFL: i64 = 3;
    const F_SETFL: i64 = 4;
    const SYS_FCNTL: i64 = if cfg!(target_arch = "aarch64") { 25 } else { 72 };
    let fd = fd.as_raw_fd() as i64;
    // SAFETY: fcntl with integer arguments on a descriptor the caller holds open.
    let flags = unsafe { syscall(SYS_FCNTL, fd, F_GETFL) };
    // SAFETY: as above.
    if flags < 0 || unsafe { syscall(SYS_FCNTL, fd, F_SETFL, change(flags)) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The capabilities the program file at `path` grants whoever runs it (its `security.capability` attribute);
/// none when it has no such attribute or one that cannot be read.
pub fn file_capabilities(path: &str) -> u64 {
    const SYS_GETXATTR: i64 = if cfg!(target_arch = "aarch64") { 8 } else { 191 };
    // The path is a vendor script's word: one with a NUL in it names no file.
    let Ok(p) = std::ffi::CString::new(path) else { return 0 };
    let name = c"security.capability";
    let mut buf = [0u8; 64];
    // SAFETY: valid C strings and a live buffer of the length given.
    let n = unsafe { syscall(SYS_GETXATTR, p.as_ptr(), name.as_ptr(), buf.as_mut_ptr(), buf.len()) };
    usize::try_from(n).ok().and_then(|n| buf.get(..n)).and_then(permitted_of).unwrap_or(0)
}

/// The permitted set in a `security.capability` attribute (the kernel's `vfs_cap_data`, little-endian: a word
/// of version and flags, then pairs of permitted and inheritable words; one pair in version 1, two after).
/// The bytes come from the vendor's partition: None for anything that is not that layout.
fn permitted_of(attr: &[u8]) -> Option<u64> {
    let word = |i: usize| -> Option<u32> {
        let at = i.checked_mul(4)?;
        Some(u32::from_le_bytes(attr.get(at..at.checked_add(4)?)?.try_into().ok()?))
    };
    match word(0)? & 0xff00_0000 {
        0x0100_0000 if attr.len() == 12 => Some(u64::from(word(1)?)),
        0x0200_0000 if attr.len() == 20 => Some(u64::from(word(1)?) | u64::from(word(3)?) << 32),
        0x0300_0000 if attr.len() == 24 => Some(u64::from(word(1)?) | u64::from(word(3)?) << 32),
        _ => None,
    }
}

/// Cut the capability bounding set to the capabilities in `keep` (needs CAP_SETPCAP). The kernel answers EINVAL
/// past its last capability: that is where its list ends (read from the kernel, not a constant). Only syscalls.
pub fn drop_bounding(keep: u64) -> io::Result<()> {
    const PR_CAPBSET_DROP: i32 = 24;
    const EINVAL: i32 = 22;
    for b in (0..64u64).filter(|b| keep >> b & 1 == 0) {
        // SAFETY: plain integers.
        if unsafe { prctl(PR_CAPBSET_DROP, b, 0, 0, 0) } != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() == Some(EINVAL) {
                break;
            }
            return Err(e);
        }
    }
    Ok(())
}

/// Wakes every waiter on the futex word at `addr` (shared: a word in a shared mapping wakes other processes).
pub fn futex_wake(word: &std::sync::atomic::AtomicU32) {
    const SYS_FUTEX: i64 = if cfg!(target_arch = "aarch64") { 98 } else { 240 };
    const FUTEX_WAKE: i64 = 1;
    // SAFETY: FUTEX_WAKE uses the (live, aligned) word's address only as a key.
    unsafe { syscall(SYS_FUTEX, word.as_ptr(), FUTEX_WAKE, i32::MAX as i64, 0i64, 0i64, 0i64) };
}

/// Loads the kernel module in `path` (finit_module). Ok(false) when a module of that name is already loaded.
pub fn load_module(path: &str) -> io::Result<bool> {
    load_module_with(path, "", false)
}

/// [`load_module`] with module parameters (`name=value ...`); `force` ignores version magic and symbol versions
/// (`insmod -f`, MODULE_INIT_IGNORE_MODVERSIONS | MODULE_INIT_IGNORE_VERMAGIC).
pub fn load_module_with(path: &str, params: &str, force: bool) -> io::Result<bool> {
    const SYS_FINIT_MODULE: i64 = if cfg!(target_arch = "aarch64") { 273 } else { 313 };
    let f = std::fs::File::open(path)?;
    let params = CString::new(params).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in parameters"))?;
    let flags: i64 = if force { 3 } else { 0 };
    // SAFETY: an open fd, a valid C string for the parameters, known flags.
    let r = unsafe { syscall(SYS_FINIT_MODULE, std::os::fd::AsRawFd::as_raw_fd(&f) as i64, params.as_ptr(), flags) };
    if r == 0 {
        return Ok(true);
    }
    let e = io::Error::last_os_error();
    if e.raw_os_error() == Some(17) { Ok(false) } else { Err(e) }
}

/// Flushes filesystems and restarts the machine; `target` ("", "bootloader", "recovery") goes to the kernel's
/// RESTART2 handler, which every Android kernel maps to its boot-mode mechanism. Returns only on failure.
pub fn reboot(target: &str) -> io::Error {
    reboot_with(0xA1B2_C3D4, target)
}

/// Flushes filesystems the same way and turns the machine off (LINUX_REBOOT_CMD_POWER_OFF). Returns only on failure.
pub fn power_off() -> io::Error {
    reboot_with(0x4321_FEDC, "")
}

fn reboot_with(cmd: u32, target: &str) -> io::Error {
    const SYS_REBOOT: i64 = if cfg!(target_arch = "aarch64") { 142 } else { 169 };
    const FIFREEZE: u64 = 0xC004_5877;
    const FITHAW: u64 = 0xC004_5878;
    let arg = match cstr(target) {
        Ok(a) => a,
        Err(e) => return e,
    };
    // Every writable filesystem on a block device is frozen first: the filesystem writes out its journal and marks
    // itself clean, whatever files are still open, so the next mount needs no recovery.
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let frozen: Vec<std::fs::File> = writable_block_mounts(&mounts)
        .iter()
        .rev()
        .filter_map(|m| std::fs::File::open(m).ok())
        // SAFETY: FIFREEZE takes no argument.
        .filter(|f| unsafe { ioctl(std::os::fd::AsRawFd::as_raw_fd(f), FIFREEZE, 0u64) } == 0)
        .collect();
    // SAFETY: sync takes nothing; reboot(2) with the documented magic numbers and a valid C string.
    let e = unsafe {
        sync();
        syscall(SYS_REBOOT, 0xfee1_deadu32 as i64, 672_274_793i64, cmd as i64, arg.as_ptr());
        io::Error::last_os_error()
    };
    for f in frozen.iter().rev() {
        // SAFETY: FITHAW takes no argument.
        unsafe { ioctl(std::os::fd::AsRawFd::as_raw_fd(f), FITHAW, 0u64) };
    }
    e
}

/// Mount points of /proc/mounts lines whose source is a block device and whose options start with rw, in order.
pub fn writable_block_mounts(mounts: &str) -> Vec<String> {
    mounts
        .lines()
        .filter_map(|l| {
            let mut f = l.split(' ');
            let (src, at, _fs, opts) = (f.next()?, f.next()?, f.next()?, f.next()?);
            (src.starts_with("/dev/") && (opts == "rw" || opts.starts_with("rw,"))).then(|| unescape_mount(at))
        })
        .collect()
}

/// /proc/mounts writes space, tab, newline and backslash in paths as \ooo octal.
fn unescape_mount(p: &str) -> String {
    let b = p.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let Some(&here) = b.get(i) else { break };
        let oct = b.get(i + 1..i + 4).filter(|o| here == b'\\' && o.iter().all(|c| (b'0'..=b'7').contains(c)));
        match oct {
            Some(o) => {
                out.push(o.iter().fold(0u8, |a, c| a.wrapping_mul(8).wrapping_add(c - b'0')));
                i += 4;
            }
            None => {
                out.push(here);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub const S_IFDIR: u32 = 0o040_000;
pub const S_IFCHR: u32 = 0o020_000;
pub const S_IFBLK: u32 = 0o060_000;
pub const S_IFIFO: u32 = 0o010_000;
pub const S_IFMT: u32 = 0o170_000;
pub const S_IFLNK: u32 = 0o120_000;
pub const S_IFSOCK: u32 = 0o140_000;

/// Sets the owner (`None` keeps that id) and/or mode of `path` without ever following a symlink as its last
/// component, as Android's init does with `lchown`/`fchmodat(AT_SYMLINK_NOFOLLOW)`: the path is opened with
/// `O_PATH|O_NOFOLLOW` (a symlink is opened as itself; a device is not opened), its type checked on that handle,
/// and the change made through `/proc/self/fd/N`, which names the opened inode whatever the path names by then.
/// `kinds` lists the allowed file types (`S_IFCHR`, …); empty allows any but a symlink, which is always refused.
pub fn set_owner_mode(
    path: &str,
    uid: Option<u32>,
    gid: Option<u32>,
    mode: Option<u32>,
    kinds: &[u32],
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    const O_PATH: i32 = 0o10_000_000;
    const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") { 0o100_000 } else { 0o400_000 };
    // open(2) itself, not `OpenOptions::custom_flags`: std masks custom flags with `!O_ACCMODE`, and musl's
    // O_ACCMODE includes O_PATH, so on musl (init) the flag was dropped and the device really opened (a driver's
    // open blocked boot for two minutes).
    let c = CString::new(path).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    // SAFETY: a valid C string; O_PATH opens no device and needs no mode argument.
    let f = std::fs::File::from(owned(unsafe { c_open(c.as_ptr(), O_PATH | O_NOFOLLOW | O_CLOEXEC) })?);
    let kind = f.metadata()?.mode() & S_IFMT;
    if kind == S_IFLNK || !(kinds.is_empty() || kinds.contains(&kind)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{path}: not a file of the expected type")));
    }
    let at = format!("/proc/self/fd/{}", f.as_raw_fd());
    if uid.is_some() || gid.is_some() {
        std::os::unix::fs::chown(&at, uid, gid)?;
    }
    if let Some(m) = mode {
        std::fs::set_permissions(&at, std::fs::Permissions::from_mode(m & 0o7777))?;
    }
    Ok(())
}

/// mknod(2) for a character or block device node (`kind` = S_IFCHR / S_IFBLK).
pub fn make_node(path: &str, kind: u32, perm: u32, major: u32, minor: u32) -> io::Result<()> {
    let (ma, mi) = (major as u64, minor as u64);
    let dev = (ma & 0xfff) << 8 | (ma & !0xfff) << 32 | (mi & 0xff) | (mi & !0xff) << 12;
    let p = cstr(path)?;
    // SAFETY: valid C string.
    if unsafe { mknod(p.as_ptr(), kind | perm, dev) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// Waits for any child; returns (pid, raw status). For PID 1 this also reaps orphans.
pub fn wait_any() -> io::Result<(i32, i32)> {
    let mut st = 0;
    // SAFETY: `st` is a valid out pointer.
    let pid = unsafe { waitpid(-1, &mut st, 0) };
    if pid < 0 { Err(io::Error::last_os_error()) } else { Ok((pid, st)) }
}

#[repr(C)]
pub struct PollFd {
    pub fd: i32,
    pub events: i16,
    pub revents: i16,
}

pub const POLLIN: i16 = 1;
pub const POLLERR: i16 = 8;
pub const POLLHUP: i16 = 16;

unsafe extern "C" {
    #[link_name = "poll"]
    fn c_poll(fds: *mut PollFd, n: u64, timeout_ms: i32) -> i32;
    fn inotify_init1(flags: i32) -> i32;
    fn inotify_add_watch(fd: i32, path: *const c_char, mask: u32) -> i32;
    fn socket(domain: i32, ty: i32, proto: i32) -> i32;
    fn bind(fd: i32, addr: *const c_void, len: u32) -> i32;
    fn setsockopt(fd: i32, level: i32, name: i32, val: *const c_void, len: u32) -> i32;
    fn getsockopt(fd: i32, level: i32, name: i32, val: *mut c_void, len: *mut u32) -> i32;
    #[link_name = "open"]
    fn c_open(path: *const c_char, flags: i32, ...) -> i32;
    fn recvfrom(fd: i32, buf: *mut c_void, len: usize, flags: i32, from: *mut c_void, fromlen: *mut u32) -> isize;
}

/// poll(2): waits until one of `fds` is ready or `timeout_ms` passes (-1 = forever). Returns the ready count.
pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
    // SAFETY: the slice is valid for its length.
    let r = unsafe { c_poll(fds.as_mut_ptr(), fds.len() as u64, timeout_ms) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r as usize) }
}

fn owned(fd: i32) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // SAFETY: a fresh descriptor we own, checked for failure.
    if fd < 0 { Err(io::Error::last_os_error()) } else { Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) }) }
}

pub const IN_CREATE: u32 = 0x100;
pub const IN_DELETE: u32 = 0x200;
pub const IN_ATTRIB: u32 = 0x4;
const O_NONBLOCK: i32 = 0o4000;
const O_CLOEXEC: i32 = 0o2_000_000;

/// An inotify descriptor (non-blocking) watching `path` for `mask`. Read it to drain events; poll it to wait.
pub fn inotify_watch(path: &str, mask: u32) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::AsRawFd;
    // SAFETY: plain flags.
    let fd = owned(unsafe { inotify_init1(O_NONBLOCK | O_CLOEXEC) })?;
    let p = cstr(path)?;
    // SAFETY: valid descriptor and C string.
    if unsafe { inotify_add_watch(fd.as_raw_fd(), p.as_ptr(), mask) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

#[repr(C)]
#[derive(Default)]
struct SockaddrNl {
    family: u16,
    pad: u16,
    pid: u32,
    groups: u32,
}

const AF_NETLINK: i32 = 16;

/// A netlink socket receiving the kernel's device events (NETLINK_KOBJECT_UEVENT, group 1): what udev reads.
/// Read it with [`uevent_recv`], never plainly: other processes may send on this group too.
pub fn uevent_socket() -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::AsRawFd;
    const SOCK_DGRAM: i32 = 2;
    const NETLINK_KOBJECT_UEVENT: i32 = 15;
    const SOL_SOCKET: i32 = 1;
    const SO_RCVBUFFORCE: i32 = 33;
    // SAFETY: plain arguments.
    let fd = owned(unsafe { socket(AF_NETLINK, SOCK_DGRAM | O_CLOEXEC, NETLINK_KOBJECT_UEVENT) })?;
    // A big receive buffer so a burst of events (many devices at once) is not dropped; root may force it.
    let size: i32 = 4 << 20;
    // SAFETY: valid descriptor and option value.
    unsafe { setsockopt(fd.as_raw_fd(), SOL_SOCKET, SO_RCVBUFFORCE, (&raw const size).cast(), 4) };
    let addr = SockaddrNl { family: AF_NETLINK as u16, pad: 0, pid: 0, groups: 1 };
    // SAFETY: valid descriptor and address of the declared size.
    if unsafe { bind(fd.as_raw_fd(), (&raw const addr).cast(), size_of::<SockaddrNl>() as u32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// A Unix socket of `kind` (`SOCK_STREAM` 1, `SOCK_DGRAM` 2, `SOCK_SEQPACKET` 5) bound at `path`, close-on-exec.
/// Not listening: the program that gets it decides (as Android's init hands sockets to services).
pub fn unix_socket(kind: i32, path: &std::path::Path) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    const AF_UNIX: i32 = 1;
    #[repr(C)]
    struct SockaddrUn {
        family: u16,
        path: [u8; 108],
    }
    let p = path.as_os_str().as_bytes();
    let mut addr = SockaddrUn { family: AF_UNIX as u16, path: [0; 108] };
    // Room for the path and its terminating NUL.
    let room =
        addr.path.get_mut(..p.len()).filter(|_| p.len() < 108).ok_or_else(|| io::Error::other("path too long"))?;
    room.copy_from_slice(p);
    // SAFETY: plain arguments.
    let fd = owned(unsafe { socket(AF_UNIX, kind | O_CLOEXEC, 0) })?;
    // SAFETY: valid descriptor and an address of the declared size.
    if unsafe { bind(fd.as_raw_fd(), (&raw const addr).cast(), size_of::<SockaddrUn>() as u32) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// Lets `fd` stay open across exec (clears close-on-exec). For between fork and exec: one system call.
pub fn keep_on_exec(fd: RawFd) -> io::Result<()> {
    const F_SETFD: i32 = 2;
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    // SAFETY: F_SETFD takes an int; an invalid fd only makes it fail.
    if unsafe { fcntl(fd, F_SETFD, 0u64) } < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// A netlink socket to the kernel's routing (NETLINK_ROUTE): addresses, routes, links. Requests are written to it,
/// replies read from it (plain `write`/`read` reach the kernel).
pub fn route_socket() -> io::Result<std::os::fd::OwnedFd> {
    const SOCK_RAW: i32 = 3;
    const NETLINK_ROUTE: i32 = 0;
    // SAFETY: plain arguments.
    owned(unsafe { socket(AF_NETLINK, SOCK_RAW | O_CLOEXEC, NETLINK_ROUTE) })
}

/// A netlink socket to the kernel's generic families (NETLINK_GENERIC: nl80211 and others), used as
/// [`route_socket`] is.
pub fn generic_netlink_socket() -> io::Result<std::os::fd::OwnedFd> {
    const SOCK_RAW: i32 = 3;
    const NETLINK_GENERIC: i32 = 16;
    // SAFETY: plain arguments.
    owned(unsafe { socket(AF_NETLINK, SOCK_RAW | O_CLOEXEC, NETLINK_GENERIC) })
}

/// SO_BINDTODEVICE: the socket sends and receives through network interface `name` only.
pub fn bind_to_device(fd: &impl std::os::fd::AsRawFd, name: &str) -> io::Result<()> {
    const SOL_SOCKET: i32 = 1;
    const SO_BINDTODEVICE: i32 = 25;
    // SAFETY: valid descriptor; the name's bytes for their length.
    let r = unsafe { setsockopt(fd.as_raw_fd(), SOL_SOCKET, SO_BINDTODEVICE, name.as_ptr().cast(), name.len() as u32) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// One event from a [`uevent_socket`] into `buf`: `Some(len)` of "ACTION@DEVPATH\0KEY=VALUE\0..." when the kernel
/// sent it, `None` for a message from a process (any holder of CAP_NET_ADMIN may send on the group). As Android's
/// ueventd: only the kernel has netlink port 0, a process's socket never does.
pub fn uevent_recv(fd: &impl std::os::fd::AsRawFd, buf: &mut [u8]) -> io::Result<Option<usize>> {
    let mut from = SockaddrNl::default();
    let mut len = size_of::<SockaddrNl>() as u32;
    // SAFETY: `buf` and `from` are valid for the lengths given; `len` is a valid in/out pointer.
    let n =
        unsafe { recvfrom(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0, (&raw mut from).cast(), &mut len) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let kernel = len as usize >= size_of::<SockaddrNl>() && from.family == AF_NETLINK as u16 && from.pid == 0;
    Ok(kernel.then_some(n as usize))
}

unsafe extern "C" {
    fn clock_gettime(clock: i32, ts: *mut [i64; 2]) -> i32;
}

/// Time since boot that also counts the time the phone slept (CLOCK_BOOTTIME): for anything agreed with another
/// machine in real seconds, like a network lease. `Instant` stops while the phone sleeps.
pub fn boottime() -> std::time::Duration {
    let mut ts = [0i64; 2];
    // SAFETY: valid out pointer; CLOCK_BOOTTIME (7) exists since Linux 2.6.39.
    unsafe { clock_gettime(7, &mut ts) };
    let [secs, nanos] = ts;
    std::time::Duration::new(u64::try_from(secs).unwrap_or(0), u32::try_from(nanos).unwrap_or(0))
}

/// CLOCK_MONOTONIC in nanoseconds since boot: the clock evdev stamps events with after EVIOCSCLOCKID, and the one
/// frame times are compared against.
pub fn monotonic_ns() -> u64 {
    let mut ts = [0i64; 2];
    // SAFETY: valid out pointer; CLOCK_MONOTONIC (1) always exists.
    unsafe { clock_gettime(1, &mut ts) };
    ts[0] as u64 * 1_000_000_000 + ts[1] as u64
}

unsafe extern "C" {
    fn dup(fd: i32) -> i32;
    fn close(fd: i32) -> i32;
}

/// A copy of `fd` (-1 stays -1): fences cross binder and the GPU by copies, each closed by its taker.
pub fn dup_fd(fd: i32) -> i32 {
    // SAFETY: dup on any value is safe; a bad one fails with -1.
    if fd < 0 { -1 } else { unsafe { dup(fd) } }
}

/// Close `fd` (-1 is no fd).
pub fn close_fd(fd: i32) {
    if fd >= 0 {
        // SAFETY: the caller owns `fd`.
        unsafe { close(fd) };
    }
}

/// Wait for a sync-file fence to signal (it polls readable then): true when signalled (or no fence), false after
/// `timeout_ms`. The fd stays the caller's.
pub fn fence_wait(fd: i32, timeout_ms: i32) -> bool {
    if fd < 0 {
        return true;
    }
    let mut p = [PollFd { fd, events: POLLIN, revents: 0 }];
    matches!(poll(&mut p, timeout_ms), Ok(n) if n > 0)
}

/// When a fence signalled (monotonic ns), read from the kernel's sync interface; None while it has not, or where
/// the kernel cannot say. Sync files (Linux 4.7 on) first, then the Android sync driver older kernels carry. The
/// answer is the kernel's, filled by the fence's driver: read as foreign bytes, every length checked.
pub fn fence_signalled_ns(fd: i32) -> Option<u64> {
    if fd < 0 {
        return None;
    }
    sync_file_signalled(fd).or_else(|| android_sync_signalled(fd))
}

/// `struct sync_file_info` and `struct sync_fence_info` (linux/sync_file.h).
#[repr(C)]
struct SyncFileInfo {
    name: [u8; 32],
    status: i32,
    flags: u32,
    num_fences: u32,
    pad: u32,
    sync_fence_info: u64,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct SyncFenceInfo {
    obj_name: [u8; 32],
    driver_name: [u8; 32],
    status: i32,
    flags: u32,
    timestamp_ns: u64,
}

/// The latest signal time of a sync file's fences: the time the whole file signalled.
fn sync_file_signalled(fd: i32) -> Option<u64> {
    const SYNC_IOC_FILE_INFO: u64 = 0xC038_3E04; // _IOWR('>', 4, struct sync_file_info), 56 bytes
    const MAX: usize = 8;
    let mut info = SyncFileInfo { name: [0; 32], status: 0, flags: 0, num_fences: 0, pad: 0, sync_fence_info: 0 };
    // SAFETY: a valid struct of the size the request names; with no fences asked, the kernel only writes into it.
    unsafe { ioctl_ptr(fd, SYNC_IOC_FILE_INFO, &mut info) }.ok()?;
    let n = info.num_fences as usize;
    if info.status != 1 || n == 0 || n > MAX {
        return None;
    }
    let blank = SyncFenceInfo { obj_name: [0; 32], driver_name: [0; 32], status: 0, flags: 0, timestamp_ns: 0 };
    let mut fences = [blank; MAX];
    info.num_fences = n as u32;
    info.sync_fence_info = fences.as_mut_ptr() as u64;
    // SAFETY: `fences` holds `n` entries (n <= MAX), the count the kernel is told; it writes no more.
    unsafe { ioctl_ptr(fd, SYNC_IOC_FILE_INFO, &mut info) }.ok()?;
    let fences = fences.get(..n.min(info.num_fences as usize))?;
    fences.iter().all(|f| f.status == 1).then(|| fences.iter().map(|f| f.timestamp_ns).max()).flatten()
}

/// The same from the Android sync driver (`SYNC_IOC_FENCE_INFO`): a header, then one record per point, each
/// starting with its own length.
fn android_sync_signalled(fd: i32) -> Option<u64> {
    const SYNC_IOC_FENCE_INFO: u64 = 0xC028_3E02; // _IOWR('>', 2, struct sync_fence_info_data), 40 bytes
    let mut buf = [0u64; 512]; // 4 KiB, 8-aligned
    let len = std::mem::size_of_val(&buf);
    // The first field is the buffer's length, in and out.
    buf[0] = len as u64; // the u32 `len` is the low half on a little-endian phone
    // SAFETY: the kernel writes at most `len` bytes, the buffer's size, as told in its first field.
    unsafe { ioctl_ptr(fd, SYNC_IOC_FENCE_INFO, buf.as_mut_ptr()) }.ok()?;
    // SAFETY: plain bytes of the buffer just filled.
    let b: &[u8] = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast(), len) };
    parse_android_sync(b)
}

/// `sync_fence_info_data` { u32 len; char name[32]; s32 status; sync_pt_info pts[] }, each `sync_pt_info`
/// { u32 len; char obj_name[32]; char driver_name[32]; s32 status; u64 timestamp_ns; ... }.
fn parse_android_sync(b: &[u8]) -> Option<u64> {
    let u32_at = |o: usize| b.get(o..o.checked_add(4)?).and_then(|s| s.try_into().ok()).map(u32::from_le_bytes);
    let total = (u32_at(0)? as usize).min(b.len());
    if u32_at(36)? as i32 != 1 {
        return None;
    }
    let (mut at, mut latest) = (40usize, None);
    while at < total {
        let len = u32_at(at)? as usize;
        if len < 80 || at.checked_add(len)? > total {
            return None;
        }
        if u32_at(at.checked_add(68)?)? as i32 != 1 {
            return None;
        }
        let t = b.get(at.checked_add(72)?..at.checked_add(80)?)?.try_into().ok().map(u64::from_le_bytes)?;
        latest = latest.max(Some(t));
        at = at.checked_add(len)?;
    }
    latest
}

unsafe extern "C" {
    fn ftruncate(fd: i32, len: i64) -> i32;
}

/// Anonymous shared memory of `size` bytes (memfd, close-on-exec), to hand to another process by fd.
pub fn shared_memory(name: &str, size: u64) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    // The system call itself: bionic's wrapper exists only from API 30, the kernel's call from Linux 3.17 (every
    // Treble kernel has it).
    const SYS_MEMFD_CREATE: i64 = if cfg!(target_arch = "aarch64") { 279 } else { 319 };
    const MFD_CLOEXEC: i64 = 1;
    let c = CString::new(name).map_err(io::Error::other)?;
    // SAFETY: valid C string.
    let fd = unsafe { syscall(SYS_MEMFD_CREATE, c.as_ptr(), MFD_CLOEXEC) } as i32;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh fd that we own.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    // SAFETY: valid fd.
    if unsafe { ftruncate(std::os::fd::AsRawFd::as_raw_fd(&fd), size as i64) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// Shared memory of `size` bytes like [`shared_memory`], sealed so that no holder of the fd can shrink or grow it or
/// change the seals: a process that maps it can read all `size` bytes for as long as it holds the mapping (a peer
/// cannot make it fault, D65).
pub fn sealed_memory(name: &str, size: u64) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    const SYS_MEMFD_CREATE: i64 = if cfg!(target_arch = "aarch64") { 279 } else { 319 };
    const MFD_CLOEXEC_ALLOW_SEALING: i64 = 1 | 2;
    const F_ADD_SEALS: i32 = 1033;
    // A whole machine word, as the C library reads a variable argument (the kernel refuses seals above 32 bits).
    const SEAL_SEAL_SHRINK_GROW: u64 = 1 | 2 | 4;
    unsafe extern "C" {
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    let c = CString::new(name).map_err(io::Error::other)?;
    let size = i64::try_from(size).map_err(io::Error::other)?;
    // SAFETY: valid C string.
    let fd = unsafe { syscall(SYS_MEMFD_CREATE, c.as_ptr(), MFD_CLOEXEC_ALLOW_SEALING) } as i32;
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a fresh fd that we own.
    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    // SAFETY: valid fd.
    if unsafe { ftruncate(fd.as_raw_fd(), size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: valid fd; F_ADD_SEALS takes an int.
    if unsafe { fcntl(fd.as_raw_fd(), F_ADD_SEALS, SEAL_SEAL_SHRINK_GROW) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_silent_peer_is_asked_and_only_a_tcp_socket_can_be() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let c = std::net::TcpStream::connect(l.local_addr().unwrap()).unwrap();
        super::tcp_keepalive(&c, 30, 10, 3).unwrap();
        let u = std::net::UdpSocket::bind(("127.0.0.1", 0)).unwrap();
        assert!(super::tcp_keepalive(&u, 30, 10, 3).is_err());
    }

    #[test]
    fn a_link_in_a_folders_place_is_not_followed() {
        let dir = std::env::temp_dir().join(format!("lsys-under-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("root/a/b")).unwrap();
        std::fs::create_dir_all(dir.join("else/b")).unwrap();
        std::fs::write(dir.join("root/a/b/file"), b"ours").unwrap();
        std::fs::write(dir.join("else/b/file"), b"theirs").unwrap();
        let root = dir.join("root");
        assert_eq!(super::read_plain_under(&root, &["a", "b", "file"], 16).unwrap(), b"ours");
        assert!(super::read_plain_under(&root, &["a", "b", "file"], 3).is_err(), "too long");
        // A link where a folder was, a link where the file was, names that step out, a folder as the file.
        std::os::unix::fs::symlink(dir.join("else"), root.join("link")).unwrap();
        assert!(super::open_plain_under(&root, &["link", "b", "file"]).is_err());
        std::os::unix::fs::symlink(dir.join("else/b/file"), root.join("a/b/alias")).unwrap();
        assert!(super::open_plain_under(&root, &["a", "b", "alias"]).is_err());
        for bad in
            [&["..", "else", "b", "file"][..], &["a/b", "file"], &["a", "", "file"], &["a", "b"], &["a", "."], &[]]
        {
            assert!(super::open_plain_under(&root, bad).is_err(), "{bad:?}");
        }
        assert!(super::open_plain_under(&root, &["a", "b", "absent"]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_plain_takes_only_plain_files() {
        let dir = std::env::temp_dir().join(format!("lsys-plain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("file");
        std::fs::write(&file, b"twelve bytes").unwrap();
        assert_eq!(super::read_plain(&file, 12).unwrap(), b"twelve bytes");
        assert!(super::read_plain(&file, 11).is_err());
        let link = dir.join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert!(super::open_plain(&link).is_err());
        assert!(super::open_plain(&dir).is_err());
        let pipe = dir.join("pipe");
        let c = std::ffi::CString::new(pipe.to_str().unwrap()).unwrap();
        // SAFETY: a valid C string; mknod with the pipe type makes a pipe file in our own directory.
        assert_eq!(unsafe { super::mknod(c.as_ptr(), 0o010_600, 0) }, 0);
        // A pipe with no writer: opened without waiting, then refused.
        assert!(super::open_plain(&pipe).is_err());
        assert!(super::open_plain(&dir.join("absent")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    use super::*;

    /// A FIFO blocks a real open for reading until a writer comes; an O_PATH open returns at once. So this hangs
    /// (and fails on the timeout) if the libc or std ever drops O_PATH again.
    #[test]
    fn sealed_memory_cannot_shrink_or_grow() {
        use std::os::fd::AsRawFd;
        let fd = sealed_memory("lsys-test", 8192).unwrap();
        // SAFETY: valid fd.
        assert!(unsafe { ftruncate(fd.as_raw_fd(), 0) } < 0, "shrink refused");
        // SAFETY: valid fd.
        assert!(unsafe { ftruncate(fd.as_raw_fd(), 16384) } < 0, "grow refused");
        let mut m = Mapping::shared(fd.as_raw_fd(), 8192).unwrap();
        m.as_mut_slice()[8191] = 7;
        assert_eq!(m.as_mut_slice()[8191], 7);
    }

    #[test]
    fn owner_mode_opens_nothing_and_never_follows_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("lsys-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fifo = dir.join("fifo").to_string_lossy().into_owned();
        make_node(&fifo, 0o010_000, 0o600, 0, 0).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let f = fifo.clone();
        std::thread::spawn(move || tx.send(set_owner_mode(&f, None, None, Some(0o640), &[])).unwrap());
        rx.recv_timeout(Duration::from_secs(5)).expect("O_PATH open returned").unwrap();
        assert_eq!(std::fs::metadata(&fifo).unwrap().permissions().mode() & 0o7777, 0o640);

        let link = dir.join("link").to_string_lossy().into_owned();
        std::os::unix::fs::symlink(&fifo, &link).unwrap();
        assert!(set_owner_mode(&link, None, None, Some(0o666), &[]).is_err());
        assert!(set_owner_mode(&fifo, None, None, Some(0o666), &[S_IFCHR]).is_err(), "kind checked");
        assert_eq!(std::fs::metadata(&fifo).unwrap().permissions().mode() & 0o7777, 0o640);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(test)]
mod mount_tests {
    use super::*;

    #[test]
    fn only_writable_block_mounts_are_frozen() {
        let m = "rootfs / rootfs rw 0 0\n/dev/block/dm-2 /system ext4 ro,seclabel 0 0\n\
                 /dev/block/mapper/userdata /data ext4 rw,nosuid,nodev,noatime 0 0\n\
                 tmpfs /tmp tmpfs rw 0 0\n/dev/block/x /my\\040dir vfat rw 0 0\n/dev/y /z ext4 rwx 0 0\nbroken\n";
        assert_eq!(writable_block_mounts(m), ["/data", "/my dir"]);
        assert_eq!(unescape_mount("a\\134b\\0"), "a\\b\\0");
    }
}

/// Who sent a datagram, as the kernel says (`SCM_CREDENTIALS`): never what the sender wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// Who is at the other end of a connected Unix socket, as the kernel recorded it at connect (`SO_PEERCRED`).
pub fn peer_cred(fd: RawFd) -> io::Result<Cred> {
    const SOL_SOCKET: i32 = 1;
    const SO_PEERCRED: i32 = 17;
    let mut c = [0u32; 3];
    let mut len: u32 = 12;
    // SAFETY: a valid pointer to 12 writable bytes (struct ucred: pid, uid, gid) and its length.
    let r = unsafe { getsockopt(fd, SOL_SOCKET, SO_PEERCRED, c.as_mut_ptr().cast::<c_void>(), &mut len) };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    if len != 12 {
        return Err(io::Error::other("SO_PEERCRED: short answer"));
    }
    Ok(Cred { pid: c[0] as i32, uid: c[1], gid: c[2] })
}

/// Asks the kernel to attach each sender's credentials to the datagrams `fd` receives (SO_PASSCRED).
pub fn pass_credentials(fd: RawFd) -> io::Result<()> {
    const SOL_SOCKET: i32 = 1;
    const SO_PASSCRED: i32 = 16;
    let one: i32 = 1;
    // SAFETY: a valid pointer to an int of the size given.
    let r = unsafe { setsockopt(fd, SOL_SOCKET, SO_PASSCRED, (&one as *const i32).cast::<c_void>(), 4) };
    if r == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// One datagram into `buf` with its sender's credentials (None if the kernel attached none: SO_PASSCRED not set).
/// Returns the datagram's length, at most `buf.len()` (a longer one is cut, as recv does).
pub fn recv_with_cred(fd: RawFd, buf: &mut [u8]) -> io::Result<(usize, Option<Cred>)> {
    const SOL_SOCKET: i32 = 1;
    const SCM_CREDENTIALS: i32 = 2;
    const MSG_DONTWAIT: i32 = 0x40;
    #[repr(C)]
    struct Iovec {
        base: *mut u8,
        len: usize,
    }
    // The kernel's layout on 64-bit (the C libraries' is the same, or equal for values this small).
    #[repr(C)]
    struct Msghdr {
        name: *mut u8,
        namelen: u32,
        iov: *mut Iovec,
        iovlen: usize,
        control: *mut u8,
        controllen: usize,
        flags: i32,
    }
    let mut iov = Iovec { base: buf.as_mut_ptr(), len: buf.len() };
    // cmsghdr (len usize, level i32, type i32) + ucred (pid, uid, gid), 8-aligned.
    let mut control = [0u64; 6];
    let mut msg = Msghdr {
        name: std::ptr::null_mut(),
        namelen: 0,
        iov: &mut iov,
        iovlen: 1,
        control: control.as_mut_ptr().cast(),
        controllen: std::mem::size_of_val(&control),
        flags: 0,
    };
    // SAFETY: `msg` points at live buffers of the lengths it states for the whole call.
    let n = unsafe { recvmsg(fd, (&mut msg as *mut Msghdr).cast(), MSG_DONTWAIT) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    let len = (n as usize).min(buf.len());
    // The kernel wrote the control area; read its words as numbers, never trusting a length past the buffer.
    let bytes: Vec<u8> = control.iter().flat_map(|w| w.to_ne_bytes()).collect();
    let word = |at: usize| bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map(u32::from_ne_bytes);
    let clen = bytes.get(..8).and_then(|b| b.try_into().ok()).map(usize::from_ne_bytes).unwrap_or(0);
    let cred = (msg.controllen >= 16 + 12
        && clen >= 16 + 12
        && word(8) == Some(SOL_SOCKET as u32)
        && word(12) == Some(SCM_CREDENTIALS as u32))
    .then(|| Some(Cred { pid: word(16)? as i32, uid: word(20)?, gid: word(24)? }))
    .flatten();
    Ok((len, cred))
}

unsafe extern "C" {
    fn recvmsg(fd: i32, msg: *mut u8, flags: i32) -> isize;
}

#[cfg(test)]
mod cred_tests {
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixDatagram;

    #[test]
    fn a_files_capabilities_are_read_from_the_kernels_layout_or_not_at_all() {
        let words = |w: &[u32]| w.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        // Version 2, effective flag set: permitted bit 12 (net_admin) and bit 37 (audit_read).
        assert_eq!(crate::permitted_of(&words(&[0x0200_0001, 1 << 12, 0, 1 << 5, 0])), Some(1 << 12 | 1 << 37));
        assert_eq!(crate::permitted_of(&words(&[0x0100_0000, 3, 0])), Some(3));
        assert_eq!(crate::permitted_of(&words(&[0x0300_0000, 1, 0, 0, 0, 1000])), Some(1));
        for broken in [
            vec![],
            vec![1, 2, 3],
            words(&[0x0200_0000, 1]),
            words(&[0x0900_0000, 1, 0, 0, 0]),
            words(&[0x0200_0000, 1, 0, 0, 0, 0, 0]),
        ] {
            assert_eq!(crate::permitted_of(&broken), None, "{broken:?}");
        }
        assert_eq!(crate::file_capabilities("/nonexistent-lumen-test"), 0);
        assert_eq!(crate::file_capabilities("/a\0b"), 0, "no panic on a NUL");
    }

    #[test]
    fn the_kernel_names_the_sender() {
        let (a, b) = UnixDatagram::pair().unwrap();
        super::pass_credentials(b.as_raw_fd()).unwrap();
        a.send(b"restart recovery").unwrap();
        let mut buf = [0u8; 8];
        let (n, cred) = super::recv_with_cred(b.as_raw_fd(), &mut buf).unwrap();
        assert_eq!(&buf[..n], b"restart ", "cut to the buffer");
        let c = cred.expect("credentials");
        assert_eq!(c.pid, std::process::id() as i32);
        assert!(super::recv_with_cred(b.as_raw_fd(), &mut buf).is_err(), "nothing waiting: EAGAIN, no block");
    }
}

#[cfg(test)]
mod sync_info_tests {
    use super::parse_android_sync;

    fn info(status: i32, pts: &[(u32, i32, u64)]) -> Vec<u8> {
        let mut b = vec![0u8; 40];
        b[36..40].copy_from_slice(&status.to_le_bytes());
        for &(len, st, t) in pts {
            let mut p = vec![0u8; len.max(80) as usize];
            p[0..4].copy_from_slice(&len.to_le_bytes());
            p[68..72].copy_from_slice(&st.to_le_bytes());
            p[72..80].copy_from_slice(&t.to_le_bytes());
            b.extend(p);
        }
        let total = b.len() as u32;
        b[0..4].copy_from_slice(&total.to_le_bytes());
        b
    }

    #[test]
    fn a_signalled_fence_gives_its_latest_point_and_broken_answers_give_nothing() {
        assert_eq!(parse_android_sync(&info(1, &[(80, 1, 500), (88, 1, 900)])), Some(900));
        assert_eq!(parse_android_sync(&info(0, &[(80, 1, 500)])), None, "not signalled yet");
        assert_eq!(parse_android_sync(&info(1, &[(80, 0, 500)])), None, "a point still waiting");
        assert_eq!(parse_android_sync(&info(1, &[(12, 1, 500)])), None, "a record shorter than its fields");
        let mut long = info(1, &[(80, 1, 500)]);
        long[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(parse_android_sync(&long), None, "a record past the end");
        let mut cut = info(1, &[(80, 1, 500)]);
        cut.truncate(100);
        assert_eq!(parse_android_sync(&cut), None, "cut short");
        assert_eq!(parse_android_sync(&[1, 2, 3]), None);
        assert_eq!(parse_android_sync(&info(1, &[])), None, "no points");
    }
}
