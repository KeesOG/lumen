//! `sandbox::Sandbox` on the phone (run as root: arm64 only, it changes the child's uid): a sandboxed child starts
//! and ends with only the runtime list, runs as the given uid with no capabilities and seccomp on, and a syscall
//! off its list ends it by SIGSYS with the syscall named. Its own program (`harness = false`): children re-exec it.
use lsys::sandbox::{Sandbox, nr};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::Command;

const GETPPID: i64 = 173;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
        Some("--nothing") => return,
        Some("--forbidden") => {
            lsys::sandbox::report_violations();
            unsafe extern "C" {
                fn syscall(n: i64, ...) -> i64;
            }
            // SAFETY: getppid takes no arguments; the filter traps it before it runs.
            unsafe { syscall(GETPPID) };
            return println!("still running");
        }
        Some("--status") => {
            let st = std::fs::read_to_string("/proc/self/status").unwrap();
            let keep = ["Uid", "Gid", "Groups", "CapEff", "CapPrm", "CapBnd", "Seccomp", "NoNewPrivs"];
            st.lines().filter(|l| keep.iter().any(|k| l.starts_with(k))).for_each(|l| println!("{l}"));
            return;
        }
        _ => {}
    }
    if !cfg!(target_arch = "aarch64") {
        return println!("sandbox: skipped (arm64 only; run on the phone as root)");
    }
    let me = std::env::current_exe().unwrap();
    // What this test binary needs on top of RUNTIME to start, measured with `systrace` as bionic (a superset of
    // the musl build's): fcntl 25, fstatfs 44, faccessat 48, openat 56, pread64 67, ppoll 73, readlinkat 78,
    // newfstatat 79, fstat 80, sched_getscheduler 120, sched_getaffinity 123, prctl 167, getuid 174.
    let start = [25, 44, 48, 56, 67, 73, 78, 79, 80, 120, 123, 167, 174];
    let run = |arg: &str, extra: &[u32]| {
        let sb = Sandbox::new(8099, 8099, vec![], 0, &[&start[..], extra].concat()).unwrap();
        let mut c = Command::new(&me);
        c.arg(arg);
        // SAFETY: `enter` makes only syscalls (the filter was built before fork).
        unsafe { c.pre_exec(move || sb.enter()) };
        c.output().unwrap()
    };

    let o = run("--nothing", &[]);
    assert!(o.status.success(), "a child with only the runtime list starts and ends: {o:?}");

    let o = run("--status", &[nr::IOCTL]);
    let out = String::from_utf8_lossy(&o.stdout);
    print!("{out}");
    assert!(o.status.success(), "{o:?}");
    let field = |k: &str| out.lines().find(|l| l.starts_with(k)).map(|l| l.split_whitespace().nth(1).unwrap_or(""));
    assert_eq!(field("Uid:"), Some("8099"));
    assert_eq!(field("Gid:"), Some("8099"));
    assert_eq!(field("CapEff:"), Some("0000000000000000"));
    assert_eq!(field("CapPrm:"), Some("0000000000000000"));
    assert_eq!(field("CapBnd:"), Some("0000000000000000"), "nothing left to gain");
    assert_eq!(field("Seccomp:"), Some("2"), "filter mode");

    let o = run("--forbidden", &[]);
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.signal(), Some(31), "ended by SIGSYS: {o:?}");
    assert!(err.contains(&format!("seccomp: syscall {GETPPID} not allowed")), "{err}");
    assert!(o.stdout.is_empty(), "nothing ran after the forbidden call");
    println!("sandbox: ok (uid, no capabilities, filter on; a forbidden syscall ends the child, named)");
}
