//! The limits a Lumen daemon runs under (D38, D45): its own uid and gid, only the capabilities it needs,
//! no-new-privileges and a seccomp allow-list of syscalls. Built once here and reused for apps (D10).
//!
//! The filter is installed between fork and exec ([`Sandbox::enter`]), so it holds from the program's first
//! instruction. A syscall not on the list stops with SIGSYS (`SECCOMP_RET_TRAP`: kernels before 4.14 have no
//! process-wide kill, and one killed thread would leave a daemon half alive). [`report_violations`], called first
//! thing in the daemon, logs which syscall it was and lets SIGSYS end the whole process; init then logs
//! "signal 31" and applies its restart rules (D39).
//!
//! Syscall numbers are arm64's (Lumen ships one arm64 image, D15). On other architectures [`Sandbox::enter`]
//! refuses, so a host build never runs a daemon with a filter made of the wrong numbers.

use std::io;

/// arm64 syscall numbers (asm-generic table), by name, for allow-lists.
pub mod nr {
    pub const FCNTL: u32 = 25;
    pub const IOCTL: u32 = 29;
    pub const OPENAT: u32 = 56;
    pub const CLOSE: u32 = 57;
    pub const GETDENTS64: u32 = 61;
    pub const READ: u32 = 63;
    pub const WRITE: u32 = 64;
    pub const PPOLL: u32 = 73;
    pub const NEWFSTATAT: u32 = 79;
    pub const FSTAT: u32 = 80;
    pub const EXIT: u32 = 93;
    pub const EXIT_GROUP: u32 = 94;
    pub const SET_TID_ADDRESS: u32 = 96;
    pub const FUTEX: u32 = 98;
    pub const TIMERFD_CREATE: u32 = 85;
    pub const TIMERFD_SETTIME: u32 = 86;
    pub const CLOCK_GETTIME: u32 = 113;
    pub const TGKILL: u32 = 131;
    pub const SIGALTSTACK: u32 = 132;
    pub const RT_SIGACTION: u32 = 134;
    pub const RT_SIGPROCMASK: u32 = 135;
    pub const RT_SIGRETURN: u32 = 139;
    pub const GETPID: u32 = 172;
    pub const GETTID: u32 = 178;
    pub const BRK: u32 = 214;
    pub const MUNMAP: u32 = 215;
    pub const MREMAP: u32 = 216;
    pub const CLONE: u32 = 220;
    pub const EXECVE: u32 = 221;
    pub const MMAP: u32 = 222;
    pub const MPROTECT: u32 = 226;
    pub const MADVISE: u32 = 233;
    pub const SENDMSG: u32 = 211;
    pub const RECVMSG: u32 = 212;
    pub const EXECVEAT: u32 = 281;
    pub const GETRANDOM: u32 = 278;
    // appd (mounts, sockets, starting apps), arm64 numbers.
    pub const EVENTFD2: u32 = 19;
    pub const EPOLL_CREATE1: u32 = 20;
    pub const EPOLL_CTL: u32 = 21;
    pub const EPOLL_PWAIT: u32 = 22;
    pub const DUP3: u32 = 24;
    pub const MKNODAT: u32 = 33;
    pub const MKDIRAT: u32 = 34;
    pub const UNLINKAT: u32 = 35;
    pub const RENAMEAT: u32 = 38;
    pub const UMOUNT2: u32 = 39;
    pub const MOUNT: u32 = 40;
    pub const CHDIR: u32 = 49;
    pub const CHROOT: u32 = 51;
    pub const FCHMODAT: u32 = 53;
    pub const LSEEK: u32 = 62;
    pub const PREAD64: u32 = 67;
    pub const PWRITE64: u32 = 68;
    pub const FTRUNCATE: u32 = 46;
    pub const FCHOWNAT: u32 = 54;
    pub const FCHOWN: u32 = 55;
    pub const FSYNC: u32 = 82;
    pub const CAPGET: u32 = 90;
    pub const CAPSET: u32 = 91;
    pub const UNSHARE: u32 = 97;
    pub const KILL: u32 = 129;
    pub const SETRESUID: u32 = 147;
    pub const SETRESGID: u32 = 149;
    pub const SETGROUPS: u32 = 159;
    pub const PRCTL: u32 = 167;
    pub const SOCKET: u32 = 198;
    pub const SOCKETPAIR: u32 = 199;
    pub const BIND: u32 = 200;
    pub const LISTEN: u32 = 201;
    pub const CONNECT: u32 = 203;
    pub const SENDTO: u32 = 206;
    pub const RECVFROM: u32 = 207;
    pub const SETSOCKOPT: u32 = 208;
    pub const GETSOCKOPT: u32 = 209;
    pub const ACCEPT4: u32 = 242;
    pub const WAIT4: u32 = 260;
    pub const PRLIMIT64: u32 = 261;
    pub const RENAMEAT2: u32 = 276;
    pub const STATX: u32 = 291;
    pub const DUP: u32 = 23;
    pub const INOTIFY_INIT1: u32 = 26;
    pub const INOTIFY_ADD_WATCH: u32 = 27;
    pub const FSTATFS: u32 = 44;
    pub const FACCESSAT: u32 = 48;
    pub const WRITEV: u32 = 66;
    pub const READLINKAT: u32 = 78;
    pub const SCHED_GETSCHEDULER: u32 = 120;
    pub const SCHED_GETAFFINITY: u32 = 123;
    pub const GETUID: u32 = 174;
    pub const SHUTDOWN: u32 = 210;
    pub const MEMFD_CREATE: u32 = 279;
    pub const PIPE2: u32 = 59;
    pub const NANOSLEEP: u32 = 101;
    pub const CLOCK_NANOSLEEP: u32 = 115;
}

/// What Lumen's daemons need to start, allocate, run threads and end, measured on the phone with `systrace`
/// (2026-12-13: sm and hwsm, static musl). A program's own list adds the rest (files, ioctls, polling); other
/// programs may need more to start (a dynamically linked bionic program's loader also needs `openat`, `pread64`,
/// `prctl`…). Added by name, as a short run cannot show them: `execve` (the filter is in place before exec),
/// `exit`/`exit_group`, `rt_sigreturn`, `getpid`/`tgkill` ([`report_violations`]), `madvise`/`mremap` (the
/// allocator under memory pressure) and `clock_gettime` (when the vDSO is not used).
pub const RUNTIME: &[u32] = &[
    nr::EXECVE,
    nr::EXIT,
    nr::EXIT_GROUP,
    nr::SET_TID_ADDRESS,
    nr::BRK,
    nr::MMAP,
    nr::MUNMAP,
    nr::MPROTECT,
    nr::MADVISE,
    nr::MREMAP,
    nr::CLONE,
    nr::FUTEX,
    nr::GETTID,
    nr::GETPID,
    nr::TGKILL,
    nr::SIGALTSTACK,
    nr::RT_SIGACTION,
    nr::RT_SIGPROCMASK,
    nr::RT_SIGRETURN,
    nr::GETRANDOM,
    nr::CLOCK_GETTIME,
    nr::READ,
    nr::WRITE,
    nr::CLOSE,
];

/// The limits of one program.
#[derive(Clone, Debug)]
pub struct Sandbox {
    pub uid: u32,
    pub gid: u32,
    pub groups: Vec<u32>,
    /// Capabilities kept (bit n = capability n); 0 for none.
    pub caps: u64,
    /// The seccomp program, built before fork (nothing may allocate between fork and exec).
    filter: Vec<Insn>,
}

/// One classic BPF instruction (`struct sock_filter`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Insn {
    code: u16,
    jt: u8,
    jf: u8,
    k: u32,
}

const LD_W_ABS: u16 = 0x20; // BPF_LD | BPF_W | BPF_ABS
const JEQ_K: u16 = 0x15; // BPF_JMP | BPF_JEQ | BPF_K
const RET_K: u16 = 0x06; // BPF_RET | BPF_K
const RET_KILL: u32 = 0;
const RET_TRAP: u32 = 0x0003_0000;
const RET_ALLOW: u32 = 0x7fff_0000;
const AUDIT_ARCH_AARCH64: u32 = 0xc000_00b7;

const JSET_K: u16 = 0x45; // BPF_JMP | BPF_JSET | BPF_K
/// `seccomp_data.args[0]`, low half (arm64 is little-endian): `clone`'s flags.
const ARG0_LOW: u32 = 16;
const CLONE_THREAD: u32 = 0x0001_0000;
/// Every flag that makes a namespace (time, mount, cgroup, uts, ipc, user, pid, net). A new namespace hands a
/// program kernel code that is otherwise root's alone (a user namespace above all): none through `clone`.
const CLONE_NEW_ANY: u32 =
    0x80 | 0x0002_0000 | 0x0200_0000 | 0x0400_0000 | 0x0800_0000 | 0x1000_0000 | 0x2000_0000 | 0x4000_0000;

/// What a program may make with `clone` (when `clone` is on its list at all).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spawn {
    /// Threads of itself only (`CLONE_THREAD` set).
    Threads,
    /// Threads and child processes (a program whose job is starting others: appd).
    Processes,
}

/// The filter: a syscall from another ABI ends the thread; one on `allowed` runs; any other traps (SIGSYS).
/// `clone` runs only without namespace flags, and for [`Spawn::Threads`] only to make a thread.
/// `None` when the list is longer than one jump can skip (255).
pub fn filter(allowed: &[u32], spawn: Spawn) -> Option<Vec<Insn>> {
    let mut list = allowed.to_vec();
    list.sort_unstable();
    list.dedup();
    let clone = list.contains(&nr::CLONE);
    list.retain(|&n| n != nr::CLONE);
    let n = u8::try_from(list.len()).ok()?;
    let mut f = vec![
        Insn { code: LD_W_ABS, jt: 0, jf: 0, k: 4 }, // seccomp_data.arch
        Insn { code: JEQ_K, jt: 1, jf: 0, k: AUDIT_ARCH_AARCH64 },
        Insn { code: RET_K, jt: 0, jf: 0, k: RET_KILL },
        Insn { code: LD_W_ABS, jt: 0, jf: 0, k: 0 }, // seccomp_data.nr
    ];
    if clone {
        // Not clone: over this block to the list. Clone: its flags decide, here.
        let threads = spawn == Spawn::Threads;
        let block = if threads { 6 } else { 5 };
        f.push(Insn { code: JEQ_K, jt: 0, jf: block, k: nr::CLONE });
        f.push(Insn { code: LD_W_ABS, jt: 0, jf: 0, k: ARG0_LOW });
        // A namespace flag: to the block's trap (over the thread check when there is one, and the allow).
        f.push(Insn { code: JSET_K, jt: if threads { 2 } else { 1 }, jf: 0, k: CLONE_NEW_ANY });
        if threads {
            f.push(Insn { code: JSET_K, jt: 0, jf: 1, k: CLONE_THREAD });
        }
        f.push(Insn { code: RET_K, jt: 0, jf: 0, k: RET_ALLOW });
        f.push(Insn { code: RET_K, jt: 0, jf: 0, k: RET_TRAP });
        f.push(Insn { code: LD_W_ABS, jt: 0, jf: 0, k: 0 }); // the number again, for the list
    }
    // The i-th compare jumps over the n-1-i compares after it and the trap, to the allow.
    for (i, &k) in (0..n).zip(&list) {
        f.push(Insn { code: JEQ_K, jt: n - i, jf: 0, k });
    }
    f.push(Insn { code: RET_K, jt: 0, jf: 0, k: RET_TRAP });
    f.push(Insn { code: RET_K, jt: 0, jf: 0, k: RET_ALLOW });
    Some(f)
}
impl Sandbox {
    /// Limits for a program that may make only the syscalls in `RUNTIME` and `extra`, and only threads with
    /// `clone` ([`Sandbox::may_start_processes`] for the one that starts others).
    pub fn new(uid: u32, gid: u32, groups: Vec<u32>, caps: u64, extra: &[u32]) -> io::Result<Sandbox> {
        Sandbox::with(uid, gid, groups, caps, extra, Spawn::Threads)
    }

    /// As [`Sandbox::new`], for a program whose job is starting other programs.
    pub fn may_start_processes(uid: u32, gid: u32, groups: Vec<u32>, caps: u64, extra: &[u32]) -> io::Result<Sandbox> {
        Sandbox::with(uid, gid, groups, caps, extra, Spawn::Processes)
    }

    fn with(uid: u32, gid: u32, groups: Vec<u32>, caps: u64, extra: &[u32], spawn: Spawn) -> io::Result<Sandbox> {
        let all: Vec<u32> = RUNTIME.iter().chain(extra).copied().collect();
        let filter = filter(&all, spawn).ok_or_else(|| io::Error::other("seccomp list longer than 255 syscalls"))?;
        Ok(Sandbox { uid, gid, groups, caps, filter })
    }

    /// In a child between fork and exec: become the user, keep the capabilities, set no-new-privileges, install
    /// the filter. Only syscalls (nothing allocates). After this the child may make only listed syscalls, so the
    /// filter goes last and `execve` is on [`RUNTIME`].
    pub fn enter(&self) -> io::Result<()> {
        if !cfg!(target_arch = "aarch64") {
            return Err(io::Error::from(io::ErrorKind::Unsupported));
        }
        crate::drop_bounding(self.caps)?;
        crate::become_user(self.uid, self.gid, &self.groups, self.caps)?;
        unsafe extern "C" {
            fn prctl(op: i32, a: u64, b: u64, c: u64, d: u64) -> i32;
        }
        const PR_SET_NO_NEW_PRIVS: i32 = 38;
        const PR_SET_SECCOMP: i32 = 22;
        const SECCOMP_MODE_FILTER: u64 = 2;
        // `struct sock_fprog`: length, then a pointer to the instructions.
        #[repr(C)]
        struct Prog {
            len: u16,
            filter: *const Insn,
        }
        let prog = Prog { len: self.filter.len() as u16, filter: self.filter.as_ptr() };
        // SAFETY: plain integers; `prog` and the instructions it points to live for the call (the kernel copies them).
        unsafe {
            if prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
            if prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &raw const prog as u64, 0, 0) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

/// Called first thing in a sandboxed program: a syscall the filter refuses is written to stderr as
/// `seccomp: syscall N not allowed` and the process ends by SIGSYS (default action). arm64 only (a no-op elsewhere).
pub fn report_violations() {
    #[cfg(target_arch = "aarch64")]
    {
        // The kernel's arm64 `struct sigaction`: handler, flags, restorer, mask. With no SA_RESTORER the kernel
        // returns from the handler through the vDSO's trampoline.
        #[repr(C)]
        struct KAction {
            handler: usize,
            flags: u64,
            restorer: usize,
            mask: u64,
        }
        const SA_SIGINFO: u64 = 4;
        let act = KAction { handler: on_sigsys as *const () as usize, flags: SA_SIGINFO, restorer: 0, mask: 0 };
        // SAFETY: rt_sigaction with a valid action of the kernel's layout and its 8-byte mask size.
        unsafe { crate::syscall(nr::RT_SIGACTION as i64, SIGSYS, &raw const act, 0usize, 8usize) };
    }
}

#[cfg(target_arch = "aarch64")]
const SIGSYS: i64 = 31;

/// SIGSYS handler: only syscalls on [`RUNTIME`], no allocation.
#[cfg(target_arch = "aarch64")]
extern "C" fn on_sigsys(_sig: i32, info: *const u8, _ctx: *const u8) {
    // siginfo on arm64: signo, errno, code (3 × i32), then at 16 the SIGSYS fields: call address (8), syscall (i32).
    // SAFETY: the kernel passes a full siginfo_t (128 bytes) to an SA_SIGINFO handler.
    let n = unsafe { info.add(24).cast::<i32>().read_unaligned() };
    let mut digits = [0u8; 10];
    let mut v = n.unsigned_abs();
    let mut k = digits.len();
    while k > 0 {
        k -= 1;
        if let Some(d) = digits.get_mut(k) {
            *d = b'0' + (v % 10) as u8;
        }
        v /= 10;
        if v == 0 {
            break;
        }
    }
    let mut msg = [0u8; 64];
    let mut len = 0;
    for &c in b"seccomp: syscall ".iter().chain(digits.get(k..).unwrap_or_default()).chain(b" not allowed\n") {
        if let Some(m) = msg.get_mut(len) {
            *m = c;
            len += 1;
        }
    }
    let msg = msg.get(..len).unwrap_or_default();
    // SAFETY: write of a live buffer; rt_sigaction to the default action (null action pointer fields = SIG_DFL);
    // tgkill to this thread. SIGSYS is blocked while this handler runs, so it ends the process when it returns.
    unsafe {
        crate::syscall(nr::WRITE as i64, 2i64, msg.as_ptr(), msg.len());
        let dfl = [0u64; 4];
        crate::syscall(nr::RT_SIGACTION as i64, SIGSYS, dfl.as_ptr(), 0usize, 8usize);
        let pid = crate::syscall(nr::GETPID as i64);
        let tid = crate::syscall(nr::GETTID as i64);
        crate::syscall(nr::TGKILL as i64, pid, tid, SIGSYS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs a filter as the kernel would (the instructions [`filter`] emits), on one syscall.
    fn run(f: &[Insn], arch: u32, nr: u32, arg0: u64) -> u32 {
        let word = |at: u32| match at {
            0 => nr,
            4 => arch,
            16 => arg0 as u32,
            20 => (arg0 >> 32) as u32,
            _ => panic!("load at {at}"),
        };
        let (mut pc, mut a) = (0usize, 0u32);
        loop {
            let i = f[pc];
            pc += 1;
            match i.code {
                LD_W_ABS => a = word(i.k),
                JEQ_K => pc += usize::from(if a == i.k { i.jt } else { i.jf }),
                JSET_K => pc += usize::from(if a & i.k != 0 { i.jt } else { i.jf }),
                RET_K => return i.k,
                c => panic!("instruction {c:#x}"),
            }
        }
    }

    #[test]
    fn filter_jumps_land_on_allow_and_lists_are_bounded() {
        let f = filter(&[nr::READ, nr::WRITE, nr::READ, nr::CLOSE], Spawn::Threads).unwrap();
        // header 4, 3 compares (duplicates dropped), trap, allow
        assert_eq!(f.len(), 9);
        let allow = f.len() - 1;
        for (i, insn) in f.iter().enumerate().skip(4).take(3) {
            assert_eq!(insn.code, JEQ_K);
            assert_eq!(i + 1 + insn.jt as usize, allow, "compare {i} jumps to the allow");
        }
        assert_eq!(f[allow - 1].k, RET_TRAP);
        assert_eq!(f[allow].k, RET_ALLOW);
        assert!(filter(&(0..255).collect::<Vec<_>>(), Spawn::Threads).is_some());
        // clone has its own block, so one more fits with it than without.
        assert!(filter(&(0..256).collect::<Vec<_>>(), Spawn::Threads).is_some());
        assert!(filter(&(0..257).collect::<Vec<_>>(), Spawn::Threads).is_none());
        assert!(filter(&(300..556).collect::<Vec<_>>(), Spawn::Threads).is_none());
    }

    #[test]
    fn the_filter_decides_as_the_kernel_would_run_it() {
        for spawn in [Spawn::Threads, Spawn::Processes] {
            let f = filter(RUNTIME, spawn).unwrap();
            for &n in RUNTIME.iter().filter(|&&n| n != nr::CLONE) {
                assert_eq!(run(&f, AUDIT_ARCH_AARCH64, n, 0), RET_ALLOW, "syscall {n}");
            }
            for n in [nr::MOUNT, nr::UNSHARE, nr::SOCKET, 435 /* clone3 */, 0, u32::MAX] {
                assert_eq!(run(&f, AUDIT_ARCH_AARCH64, n, 0), RET_TRAP, "syscall {n}");
            }
            // 32-bit arm's ABI: the same numbers mean other calls.
            assert_eq!(run(&f, 0x4000_0028, nr::READ, 0), RET_KILL);
        }
    }

    #[test]
    fn clone_makes_threads_and_never_a_namespace() {
        // What a C library passes for a thread, and what fork passes (SIGCHLD and the tid flags).
        let thread = 0x003d_0f00u64; // VM FS FILES SIGHAND THREAD SYSVSEM SETTLS PARENT_SETTID CHILD_CLEARTID
        let fork = 0x0120_0011u64; // CHILD_SETTID CHILD_CLEARTID SIGCHLD
        let c = |spawn, flags| run(&filter(RUNTIME, spawn).unwrap(), AUDIT_ARCH_AARCH64, nr::CLONE, flags);
        assert_eq!(c(Spawn::Threads, thread), RET_ALLOW);
        assert_eq!(c(Spawn::Threads, fork), RET_TRAP, "a program that only runs threads starts no process");
        assert_eq!(c(Spawn::Processes, thread), RET_ALLOW);
        assert_eq!(c(Spawn::Processes, fork), RET_ALLOW);
        for ns in [0x80u64, 0x0002_0000, 0x0200_0000, 0x0400_0000, 0x0800_0000, 0x1000_0000, 0x2000_0000, 0x4000_0000] {
            for spawn in [Spawn::Threads, Spawn::Processes] {
                assert_eq!(c(spawn, thread | ns), RET_TRAP, "namespace flag {ns:#x}");
                assert_eq!(c(spawn, fork | ns), RET_TRAP, "namespace flag {ns:#x}");
            }
        }
        // A list without clone has no clone at all.
        let none = filter(&[nr::READ], Spawn::Processes).unwrap();
        assert_eq!(run(&none, AUDIT_ARCH_AARCH64, nr::CLONE, thread), RET_TRAP);
    }
}
