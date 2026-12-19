//! `systrace [--calls] PROGRAM [ARGS..]`: run PROGRAM (stdin/stdout shared, so init still reads its `ready` line) under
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
    registers(pid).map(|r| r[8])
}

/// x0–x30, sp, pc, pstate of a stopped tracee.
fn registers(pid: i32) -> Option<[u64; 34]> {
    let mut regs = [0u64; 34];
    let mut iov = [regs.as_mut_ptr() as usize, size_of_val(&regs)];
    // SAFETY: iov describes the live `regs` buffer, as PTRACE_GETREGSET with NT_PRSTATUS expects.
    let r = unsafe { ptrace(GETREGSET, pid, NT_PRSTATUS as *mut u8, iov.as_mut_ptr().cast()) };
    (r == 0).then_some(regs)
}

/// Up to `len` bytes of a stopped tracee's memory at `addr`, shown as text where they are text.
fn peek(pid: i32, addr: u64, len: usize) -> String {
    use std::os::unix::fs::FileExt;
    let mut buf = vec![0u8; len.min(96)];
    let n = std::fs::File::open(format!("/proc/{pid}/mem")).and_then(|f| f.read_at(&mut buf, addr)).unwrap_or(0);
    buf.truncate(n);
    let text: Vec<u8> = buf.iter().copied().take_while(|b| *b != 0).collect();
    if !text.is_empty() && text.iter().all(|b| b.is_ascii_graphic() || *b == b' ') {
        format!("{:?}", String::from_utf8_lossy(&text))
    } else {
        buf.iter().map(|b| format!("{b:02x}")).collect()
    }
}

/// With `--calls` first: one line for each open, read, write and ioctl (its request, its value and what
/// the value points at), in `<file>.calls`. For reading what a maker's program asks of a driver (D116).
fn call_line(pid: i32, entry: &[u64; 34], exit: &[u64; 34]) -> Option<String> {
    let (a, ret) = (entry, exit[0] as i64);
    Some(match entry[8] {
        29 => format!("{pid} ioctl(fd {}, {:#x}, {:#x} -> {}) = {ret}", a[0], a[1], a[2], peek(pid, a[2], 48)),
        56 => format!("{pid} open({}, {:#x}) = {ret}", peek(pid, a[1], 96), a[2]),
        63 => format!("{pid} read(fd {}, {}) = {ret}: {}", a[0], a[2], peek(pid, a[1], ret.max(0) as usize)),
        64 => format!("{pid} write(fd {}, {}) = {ret}: {}", a[0], a[2], peek(pid, a[1], a[2] as usize)),
        _ => return None,
    })
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let calls = args.first().is_some_and(|a| a == "--calls");
    if calls {
        args.remove(0);
    }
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
    let mut entered: std::collections::HashMap<i32, [u64; 34]> = std::collections::HashMap::new();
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
            // Syscall stops come in pairs: on the way in (the values asked) and out (the answer).
            if calls && let Some(now) = registers(pid) {
                match entered.remove(&pid) {
                    Some(entry) => {
                        if let Some(line) = call_line(pid, &entry, &now) {
                            use std::io::Write;
                            let log =
                                std::fs::OpenOptions::new().create(true).append(true).open(format!("{file}.calls"));
                            let _ = log.and_then(|mut f| writeln!(f, "{line}"));
                        }
                    }
                    None => {
                        entered.insert(pid, now);
                    }
                }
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
