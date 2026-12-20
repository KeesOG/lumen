//! One event loop instead of a thread per thing (D39): epoll over fds, with children, timers and wake-ups as fds
//! too. Kernel interfaces every arm64 phone has (epoll, signalfd, timerfd, eventfd: Linux 2.6.27+). pidfd would
//! be nicer for children but needs 5.3; the reference phone runs 4.9 (D15: the generic path first), so children
//! come as SIGCHLD (a handler writes to an eventfd) and are reaped with `waitpid(WNOHANG)` until none is left.
use std::ffi::c_void;
use std::io;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

use crate::owned;

const EPOLL_CLOEXEC: i32 = 0o2_000_000;
const EPOLL_CTL_ADD: i32 = 1;
const EPOLL_CTL_DEL: i32 = 2;
const EPOLLIN: u32 = 1;
const EPOLLERR: u32 = 8;
const EPOLLHUP: u32 = 16;
/// While the fd is ready and until the next `epoll_wait` of this set, the phone does not suspend (needs
/// CAP_BLOCK_SUSPEND; without it the kernel ignores the flag). Linux 3.5+.
const EPOLLWAKEUP: u32 = 1 << 29;
const TFD_NONBLOCK: i32 = 0o4000;
const TFD_CLOEXEC: i32 = 0o2_000_000;
const CLOCK_MONOTONIC: i32 = 1;
const EFD_NONBLOCK: i32 = 0o4000;
const EFD_CLOEXEC: i32 = 0o2_000_000;
const SIGCHLD: i32 = 17;
const WNOHANG: i32 = 1;
const SIG_ERR: usize = usize::MAX;

/// The kernel's `struct epoll_event`: packed on x86_64 only (an ABI accident kept for compatibility).
#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

#[repr(C)]
struct ITimerSpec {
    interval: [i64; 2],
    value: [i64; 2],
}

unsafe extern "C" {
    fn epoll_create1(flags: i32) -> i32;
    fn epoll_ctl(ep: i32, op: i32, fd: i32, ev: *mut EpollEvent) -> i32;
    fn epoll_wait(ep: i32, evs: *mut EpollEvent, n: i32, timeout_ms: i32) -> i32;
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
    fn timerfd_create(clock: i32, flags: i32) -> i32;
    fn timerfd_settime(fd: i32, flags: i32, new: *const ITimerSpec, old: *mut ITimerSpec) -> i32;
    fn eventfd(init: u32, flags: i32) -> i32;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn waitid(idtype: i32, id: u32, info: *mut u8, options: i32) -> i32;
    fn read(fd: i32, buf: *mut c_void, n: usize) -> isize;
    fn write(fd: i32, buf: *const c_void, n: usize) -> isize;
}

fn check(r: i32) -> io::Result<()> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Reads one fixed-size record from a non-blocking fd; Ok(false) when there is nothing to read.
fn read_record(fd: &OwnedFd, buf: &mut [u8]) -> io::Result<bool> {
    // SAFETY: `buf` is valid for `buf.len()` bytes of writing.
    let n = unsafe { read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
    if n >= 0 {
        return Ok(n as usize == buf.len());
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::WouldBlock { Ok(false) } else { Err(e) }
}

/// An fd that became ready: the token it was added with, and whether the other end hung up or failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ready {
    pub token: u64,
    pub hangup: bool,
}

/// epoll: which of the added fds can be read.
pub struct Poller {
    ep: OwnedFd,
    buf: Vec<EpollEvent>,
}

impl Poller {
    pub fn new() -> io::Result<Poller> {
        // SAFETY: plain syscall.
        let ep = owned(unsafe { epoll_create1(EPOLL_CLOEXEC) })?;
        Ok(Poller { ep, buf: vec![EpollEvent { events: 0, data: 0 }; 64] })
    }

    /// Watches `fd` for input; `token` comes back in `Ready` (level-triggered: until it is read).
    pub fn add(&self, fd: &impl AsRawFd, token: u64) -> io::Result<()> {
        let mut ev = EpollEvent { events: EPOLLIN, data: token };
        // SAFETY: `ev` is a valid event for the call's duration.
        check(unsafe { epoll_ctl(self.ep.as_raw_fd(), EPOLL_CTL_ADD, fd.as_raw_fd(), &mut ev) })
    }

    /// As [`Poller::add`], and the phone stays awake from the moment `fd` is ready until the caller waits again
    /// (the kernel's EPOLLWAKEUP): an event that woke the phone is read before it may suspend again.
    pub fn add_wakeup(&self, fd: &impl AsRawFd, token: u64) -> io::Result<()> {
        let mut ev = EpollEvent { events: EPOLLIN | EPOLLWAKEUP, data: token };
        // SAFETY: `ev` is a valid event for the call's duration.
        check(unsafe { epoll_ctl(self.ep.as_raw_fd(), EPOLL_CTL_ADD, fd.as_raw_fd(), &mut ev) })
    }

    /// Stops watching `fd` (closing it does too).
    pub fn remove(&self, fd: &impl AsRawFd) -> io::Result<()> {
        let mut ev = EpollEvent { events: 0, data: 0 };
        // SAFETY: as in `add` (kernels before 2.6.9 wanted a non-null event).
        check(unsafe { epoll_ctl(self.ep.as_raw_fd(), EPOLL_CTL_DEL, fd.as_raw_fd(), &mut ev) })
    }

    /// Waits until an fd is ready or `timeout` passes (None: no limit); `out` gets the ready ones (empty on
    /// timeout). A signal arriving meanwhile returns an empty list too: the caller's loop just goes round.
    pub fn wait(&mut self, out: &mut Vec<Ready>, timeout: Option<Duration>) -> io::Result<()> {
        out.clear();
        let ms = timeout
            .map_or(-1, |t| i32::try_from(t.as_millis().max(u128::from(t > Duration::ZERO))).unwrap_or(i32::MAX));
        let cap = i32::try_from(self.buf.len()).unwrap_or(i32::MAX);
        // SAFETY: `buf` has room for `cap` events.
        let n = unsafe { epoll_wait(self.ep.as_raw_fd(), self.buf.as_mut_ptr(), cap, ms) };
        if n < 0 {
            let e = io::Error::last_os_error();
            return if e.kind() == io::ErrorKind::Interrupted { Ok(()) } else { Err(e) };
        }
        for ev in self.buf.iter().take(n as usize) {
            let (events, token) = (ev.events, ev.data);
            out.push(Ready { token, hangup: events & (EPOLLHUP | EPOLLERR) != 0 });
        }
        Ok(())
    }
}

/// A poller is itself an fd that is ready when one of its fds is: a loop can watch another part's poller.
impl AsRawFd for Poller {
    fn as_raw_fd(&self) -> i32 {
        self.ep.as_raw_fd()
    }
}

/// The eventfd the SIGCHLD handler writes to (-1: no `Children` yet).
static CHILD_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_child(_: i32) {
    let fd = CHILD_FD.load(Ordering::Relaxed);
    let one = 1u64.to_ne_bytes();
    // SAFETY: write(2) is async-signal-safe; 8 valid bytes. A failed write means the counter is already non-zero.
    let _ = unsafe { write(fd, one.as_ptr().cast(), one.len()) };
}

/// Ended children as an fd: a SIGCHLD handler writes to an eventfd. Not signalfd: that needs SIGCHLD blocked, and
/// a blocked mask is inherited by every program started (std does not reset it; measured), while a handler is
/// reset to the default by exec. One per process.
pub struct Children {
    fd: OwnedFd,
}

impl Children {
    pub fn new() -> io::Result<Children> {
        // SAFETY: plain syscall.
        let fd = owned(unsafe { eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC) })?;
        if CHILD_FD.compare_exchange(-1, fd.as_raw_fd(), Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, "one Children per process"));
        }
        // SAFETY: the handler only calls write(2). signal() installs it with SA_RESTART on bionic, musl and glibc,
        // so the syscalls it interrupts go on.
        if unsafe { signal(SIGCHLD, on_child) } == SIG_ERR {
            return Err(io::Error::last_os_error());
        }
        Ok(Children { fd })
    }

    /// Every child that ended since the last call: (pid, wait status). SIGCHLDs merge, so after the fd is cleared
    /// every ended child is collected with `waitpid` until none is left (also those that ended before `new`).
    pub fn reap(&self) -> Vec<(i32, i32)> {
        let mut n = [0u8; 8];
        let _ = read_record(&self.fd, &mut n);
        let mut out = Vec::new();
        loop {
            let mut st = 0;
            // SAFETY: `st` is a valid out pointer.
            let pid = unsafe { waitpid(-1, &mut st, WNOHANG) };
            if pid <= 0 {
                return out; // 0: children left, none ended; -1: no children (ECHILD)
            }
            out.push((pid, st));
        }
    }
}

impl Children {
    /// Whether any child is left (ended or running), without reaping one. Every process of the system descends
    /// from init, so for PID 1 "none" means no process is left at all.
    pub fn any_left(&self) -> bool {
        const P_ALL: i32 = 0;
        const WEXITED: i32 = 4;
        const WNOHANG: i32 = 1;
        const WNOWAIT: i32 = 0x0100_0000;
        let mut info = [0u8; 128]; // siginfo_t
        // SAFETY: `info` is a siginfo_t-sized out buffer.
        let r = unsafe { waitid(P_ALL, 0, info.as_mut_ptr(), WEXITED | WNOHANG | WNOWAIT) };
        !(r < 0 && io::Error::last_os_error().raw_os_error() == Some(10)) // ECHILD
    }
}

impl AsRawFd for Children {
    fn as_raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }
}

/// A one-shot timer as an fd (monotonic clock).
pub struct Timer {
    fd: OwnedFd,
}

impl Timer {
    pub fn new() -> io::Result<Timer> {
        // SAFETY: plain syscall.
        Ok(Timer { fd: owned(unsafe { timerfd_create(CLOCK_MONOTONIC, TFD_NONBLOCK | TFD_CLOEXEC) })? })
    }

    /// A timer that counts the time the phone sleeps too, and wakes it when due where this program may do that
    /// (CLOCK_BOOTTIME_ALARM: needs CAP_WAKE_ALARM and a clock chip that can wake the phone). The bool says
    /// whether it wakes the phone; if not it fires at the first moment the phone is awake after its time.
    pub fn across_sleep() -> io::Result<(Timer, bool)> {
        const CLOCK_BOOTTIME: i32 = 7;
        const CLOCK_BOOTTIME_ALARM: i32 = 9;
        // SAFETY: plain syscall.
        if let Ok(fd) = owned(unsafe { timerfd_create(CLOCK_BOOTTIME_ALARM, TFD_NONBLOCK | TFD_CLOEXEC) }) {
            return Ok((Timer { fd }, true));
        }
        // SAFETY: plain syscall.
        Ok((Timer { fd: owned(unsafe { timerfd_create(CLOCK_BOOTTIME, TFD_NONBLOCK | TFD_CLOEXEC) })? }, false))
    }

    /// Fires once after `after` (None: disarmed). Setting it again replaces the earlier time.
    pub fn set(&self, after: Option<Duration>) -> io::Result<()> {
        // A zero time disarms a timerfd, so "now" is one nanosecond.
        let value = after.map_or([0, 0], |d| {
            let d = d.max(Duration::from_nanos(1));
            [i64::try_from(d.as_secs()).unwrap_or(i64::MAX), i64::from(d.subsec_nanos())]
        });
        let spec = ITimerSpec { interval: [0, 0], value };
        // SAFETY: `spec` is valid for the call; no old value asked for.
        check(unsafe { timerfd_settime(self.fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) })
    }

    /// True once after it fired (reading clears it).
    pub fn fired(&self) -> bool {
        let mut n = [0u8; 8];
        matches!(read_record(&self.fd, &mut n), Ok(true))
    }
}

impl AsRawFd for Timer {
    fn as_raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }
}

/// Wakes a loop from another thread (eventfd); `Sync`, so it can be shared.
pub struct Waker {
    fd: OwnedFd,
}

impl Waker {
    pub fn new() -> io::Result<Waker> {
        // SAFETY: plain syscall.
        Ok(Waker { fd: owned(unsafe { eventfd(0, EFD_NONBLOCK | EFD_CLOEXEC) })? })
    }

    pub fn wake(&self) {
        let one = 1u64.to_ne_bytes();
        // SAFETY: 8 valid bytes. It can only fail when the counter is near overflow: then it is ready anyway.
        let _ = unsafe { write(self.fd.as_raw_fd(), one.as_ptr().cast(), one.len()) };
    }

    /// Clears the wake-ups so far (the loop calls this when it sees the fd ready).
    pub fn clear(&self) {
        let mut n = [0u8; 8];
        let _ = read_record(&self.fd, &mut n);
    }
}

impl AsRawFd for Waker {
    fn as_raw_fd(&self) -> i32 {
        self.fd.as_raw_fd()
    }
}

/// Holds the phone awake while it lives, the kernel's own way (no maker's interface): an event that is ready
/// in an epoll set with EPOLLWAKEUP keeps the kernel from suspending until it is read, and this one is never
/// read. For work the kernel cannot see is going on (a computer waiting for an answer over the network).
/// Needs CAP_BLOCK_SUSPEND: without it the kernel ignores the flag and the phone may sleep as before.
pub struct Awake {
    // Dropped in this order: leaving the set lets go of the hold.
    _set: Poller,
    _ready: Waker,
}

impl Awake {
    pub fn hold() -> io::Result<Awake> {
        let (set, ready) = (Poller::new()?, Waker::new()?);
        ready.wake();
        set.add_wakeup(&ready, 0)?;
        Ok(Awake { _set: set, _ready: ready })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hold_can_be_taken_and_let_go() {
        // Without the capability the kernel ignores the flag: taking the hold still succeeds, twice over.
        let a = Awake::hold().unwrap();
        let b = Awake::hold().unwrap();
        drop(a);
        drop(b);
    }

    #[test]
    fn timers_wakers_and_pipes_come_back_with_their_tokens() {
        let mut p = Poller::new().unwrap();
        let (t, w) = (Timer::new().unwrap(), std::sync::Arc::new(Waker::new().unwrap()));
        p.add(&t, 1).unwrap();
        p.add(&*w, 2).unwrap();
        let mut out = vec![];
        p.wait(&mut out, Some(Duration::ZERO)).unwrap();
        assert!(out.is_empty());

        t.set(Some(Duration::from_millis(5))).unwrap();
        p.wait(&mut out, Some(Duration::from_secs(5))).unwrap();
        assert_eq!(out, [Ready { token: 1, hangup: false }]);
        assert!(t.fired() && !t.fired());

        let w2 = w.clone();
        std::thread::spawn(move || w2.wake());
        p.wait(&mut out, Some(Duration::from_secs(5))).unwrap();
        assert_eq!(out, [Ready { token: 2, hangup: false }]);
        w.clear();
        p.wait(&mut out, Some(Duration::ZERO)).unwrap();
        assert!(out.is_empty(), "cleared");

        let (r, wr) = std::io::pipe().unwrap();
        p.add(&r, 3).unwrap();
        drop(wr);
        p.wait(&mut out, Some(Duration::from_secs(5))).unwrap();
        assert_eq!(out, [Ready { token: 3, hangup: true }]);
        p.remove(&r).unwrap();
        p.wait(&mut out, Some(Duration::ZERO)).unwrap();
        assert!(out.is_empty(), "removed");

        t.set(Some(Duration::from_secs(60))).unwrap();
        t.set(None).unwrap();
        p.wait(&mut out, Some(Duration::from_millis(20))).unwrap();
        assert!(out.is_empty(), "disarmed");
    }
}
