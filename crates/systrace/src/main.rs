//! `systrace PROGRAM [ARGS..]`: run PROGRAM (stdin/stdout shared, so init still reads its `ready` line) under
//! ptrace, following every thread and child, and keep the sorted numbers of every syscall any of them made in
//! `/tmp/systrace-<name>-<pid>` (rewritten when one is new: the kernel rate-limits /dev/kmsg, so a log would lose
//! some). Ends with the program's status. Dev-only (D45 allow-list measurement); aarch64 only.

use std::collections::{BTreeSet, HashSet};
use std::os::unix::process::CommandExt;
use std::process::Command;

unsafe extern "C" {
    fn ptrace(req: i64, pid: i32, addr: *mut u8, data: *mut u8) -> i64;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
}

const TRACEME: i64 = 0;
const SYSCALL: i64 = 24;
const SETOPTIONS: i64 = 0x4200;
const GETREGSET: i64 = 0x4204;
// TRACESYSGOOD | TRACEFORK | TRACEVFORK | TRACECLONE | TRACEEXEC | EXITKILL
const OPTIONS: usize = 1 | 2 | 4 | 8 | 0x10 | 0x10_0000;
const WALL: i32 = 0x4000_0000;
const SIGTRAP: i32 = 5;
const SIGSTOP: i32 = 19;
const NT_PRSTATUS: usize = 1;

fn resume(pid: i32, sig: i32) {
    // SAFETY: PTRACE_SYSCALL takes the signal to deliver as data; addr is unused.
    unsafe { ptrace(SYSCALL, pid, std::ptr::null_mut(), sig as usize as *mut u8) };
}

/// x8 (the syscall number on arm64) of a tracee in a syscall stop.
fn syscall_number(pid: i32) -> Option<u64> {
    // user_pt_regs: x0–x30, sp, pc, pstate.
    let mut regs = [0u64; 34];
    let mut iov = [regs.as_mut_ptr() as usize, size_of_val(&regs)];
    // SAFETY: iov describes the live `regs` buffer, as PTRACE_GETREGSET with NT_PRSTATUS expects.
    let r = unsafe { ptrace(GETREGSET, pid, NT_PRSTATUS as *mut u8, iov.as_mut_ptr().cast()) };
    (r == 0).then_some(regs[8])
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(prog) = args.first() else { return eprintln!("usage: systrace PROGRAM [ARGS..]") };
    let name = prog.rsplit('/').next().unwrap_or(prog).to_string();
    let mut cmd = Command::new(prog);
    cmd.args(&args[1..]);
    // SAFETY: PTRACE_TRACEME is one syscall, safe between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            ptrace(TRACEME, 0, std::ptr::null_mut(), std::ptr::null_mut());
            Ok(())
        })
    };
    let child = match cmd.spawn() {
        Ok(c) => c.id() as i32,
        Err(e) => return eprintln!("systrace: {prog}: {e}"),
    };
    let mut seen = BTreeSet::new();
    let file = format!("/tmp/systrace-{name}-{child}");
    let mut known = HashSet::from([child]);
    let mut first = true;
    loop {
        let mut st = 0;
        // SAFETY: valid pointer to a local status word.
        let pid = unsafe { waitpid(-1, &mut st, WALL) };
        if pid < 0 {
            return;
        }
        let low = st & 0x7f;
        let (exited, signaled, stopped) = (low == 0, low != 0 && low != 0x7f, st & 0xff == 0x7f);
        if exited || signaled {
            known.remove(&pid);
            if pid == child {
                eprintln!("systrace {name}: ended ({} syscalls seen)", seen.len());
                std::process::exit(if exited { st >> 8 & 0xff } else { 128 + (st & 0x7f) });
            }
            continue;
        }
        if !stopped {
            continue;
        }
        let sig = st >> 8 & 0xff;
        if first && pid == child {
            // The stop at exec: from here on follow everything.
            first = false;
            // SAFETY: PTRACE_SETOPTIONS takes the option bits as data.
            unsafe { ptrace(SETOPTIONS, pid, std::ptr::null_mut(), OPTIONS as *mut u8) };
            resume(pid, 0);
        } else if sig == SIGTRAP | 0x80 {
            if let Some(n) = syscall_number(pid)
                && seen.insert(n)
            {
                let list: Vec<String> = seen.iter().map(u64::to_string).collect();
                let _ = std::fs::write(&file, list.join(" ") + "\n");
            }
            resume(pid, 0);
        } else if sig == SIGTRAP && st >> 16 != 0 {
            resume(pid, 0); // a clone/fork/exec event; the new tracee reports its own first stop
        } else if sig == SIGSTOP && known.insert(pid) {
            resume(pid, 0); // a new thread's or child's first stop
        } else {
            resume(pid, sig); // a real signal: deliver it
        }
    }
}
