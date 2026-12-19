//! The kernel's own hardening switches, set once at boot (AUDIT S16, D90).
//!
//! Each line names the attacker it stops. Every phone gets every switch its kernel has: a switch the kernel lacks
//! is counted and said, never assumed; one the kernel refuses is an error in the log. Nothing here is per phone.
use std::fs;
use std::path::Path;

/// One switch under /proc/sys: the values to try, strongest first (an older kernel may take only a weaker one).
struct Switch {
    path: &'static str,
    values: &'static [&'static str],
}

const fn one(path: &'static str, value: &'static [&'static str]) -> Switch {
    Switch { path, values: value }
}

/// For every build.
const ALWAYS: &[Switch] = &[
    // Kernel addresses in /proc and logs defeat KASLR for a process hunting a kernel bug: hidden from everyone.
    one("kernel/kptr_restrict", &["2"]),
    // The kernel log (addresses, driver state) only for a process holding CAP_SYSLOG.
    one("kernel/dmesg_restrict", &["1"]),
    // perf_event_open is a large kernel surface with a long bug record: no use without privilege (3 where the
    // kernel has that level, else 2).
    one("kernel/perf_event_paranoid", &["3", "2"]),
    // eBPF's verifier is the most attacked kernel code of the last years: no loading without privilege, and the
    // JIT blinds constants so a loaded program cannot smuggle chosen machine code.
    one("kernel/unprivileged_bpf_disabled", &["1"]),
    one("net/core/bpf_jit_harden", &["2"]),
    // A user namespace hands an unprivileged process "root" over kernel code never meant to face it: none.
    one("user/max_user_namespaces", &["0"]),
    one("kernel/unprivileged_userns_clone", &["0"]),
    // A second kernel loaded at run time would step around the boot chain (D93).
    one("kernel/kexec_load_disabled", &["1"]),
    // Link and file tricks in shared, sticky directories (a privileged process led to open an attacker's file).
    one("fs/protected_symlinks", &["1"]),
    one("fs/protected_hardlinks", &["1"]),
    one("fs/protected_fifos", &["2"]),
    one("fs/protected_regular", &["2"]),
    // No memory dump of a process that changed its ids (it may hold keys).
    one("fs/suid_dumpable", &["0"]),
    // Address-space layout: on, with the most random bits the kernel's page size and address width give.
    one("kernel/randomize_va_space", &["2"]),
    one("vm/mmap_rnd_bits", &["33", "32", "30", "28", "24", "18"]),
    one("vm/mmap_rnd_compat_bits", &["16", "11"]),
    // Nothing maps the first pages: a kernel null-pointer bug stays a crash, not code execution.
    one("vm/mmap_min_addr", &["65536", "32768"]),
    // The magic keys reach kernel functions (memory dumps, remount, kill) from any keyboard plugged in.
    one("kernel/sysrq", &["0"]),
];

/// A process may trace only its own children in a dev build (tests under a debugger); in a release nobody but a
/// process holding CAP_SYS_PTRACE: one compromised program cannot read another's memory of the same uid.
const PTRACE_DEV: Switch = one("kernel/yama/ptrace_scope", &["1"]);
const PTRACE_RELEASE: Switch = one("kernel/yama/ptrace_scope", &["2"]);

/// What happened to one switch.
#[derive(Debug, PartialEq)]
enum Set {
    To(&'static str),
    NotInKernel,
    Refused(String),
}

fn set(root: &Path, s: &Switch) -> Set {
    let path = root.join(s.path);
    if !path.exists() {
        return Set::NotInKernel;
    }
    let mut why = String::new();
    for v in s.values {
        match fs::write(&path, format!("{v}\n")) {
            // Read back: what counts is what the kernel holds.
            Ok(()) => match fs::read_to_string(&path) {
                Ok(now) if now.trim() == *v => return Set::To(v),
                Ok(now) => why = format!("holds {:?} after {v} was written", now.trim()),
                Err(e) => why = format!("read back: {e}"),
            },
            Err(e) => why = format!("{v}: {e}"),
        }
    }
    Set::Refused(why)
}

/// Sets every switch under `root` (/proc/sys). Returns the line for the log and the refusals, each its own line.
pub fn apply(root: &Path, dev: bool) -> (String, Vec<String>) {
    let ptrace = if dev { PTRACE_DEV } else { PTRACE_RELEASE };
    let (mut done, mut absent, mut refused) = (0usize, Vec::new(), Vec::new());
    for s in ALWAYS.iter().chain([&ptrace]) {
        match set(root, s) {
            Set::To(_) => done = done.saturating_add(1),
            Set::NotInKernel => absent.push(s.path),
            Set::Refused(why) => refused.push(format!("harden: {} refused ({why})", s.path)),
        }
    }
    let mut line = format!("harden: {done} kernel switches set");
    if !absent.is_empty() {
        line.push_str(&format!(", not in this kernel: {}", absent.join(" ")));
    }
    let _ = APPLIED.set((done, absent.len(), refused.len()));
    (line, refused)
}

/// What the boot's [`apply`] did: switches set, not in this kernel, refused (the health report, D111).
static APPLIED: std::sync::OnceLock<(usize, usize, usize)> = std::sync::OnceLock::new();

pub fn applied() -> Option<(usize, usize, usize)> {
    APPLIED.get().copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("lumen-harden-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (p, v) in files {
            let path = root.join(p);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, v).unwrap();
        }
        root
    }

    #[test]
    fn sets_what_the_kernel_has_and_names_what_it_lacks() {
        let root = tree("some", &[("kernel/kptr_restrict", "0\n"), ("kernel/yama/ptrace_scope", "0\n")]);
        let (line, refused) = apply(&root, false);
        assert!(line.starts_with("harden: 2 kernel switches set, not in this kernel: kernel/dmesg_restrict"), "{line}");
        assert!(refused.is_empty());
        assert_eq!(fs::read_to_string(root.join("kernel/kptr_restrict")).unwrap(), "2\n");
        assert_eq!(fs::read_to_string(root.join("kernel/yama/ptrace_scope")).unwrap(), "2\n");
        apply(&root, true);
        assert_eq!(fs::read_to_string(root.join("kernel/yama/ptrace_scope")).unwrap(), "1\n");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_refusal_is_said() {
        // A directory where the switch should be: the write fails, as a kernel's EINVAL would.
        let root = tree("refuse", &[("kernel/sysrq/x", "")]);
        let (line, refused) = apply(&root, false);
        assert!(line.starts_with("harden: 0 kernel switches set"), "{line}");
        assert_eq!(refused.len(), 1);
        assert!(refused[0].starts_with("harden: kernel/sysrq refused"), "{refused:?}");
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn every_switch_is_listed_once_with_a_value() {
        let mut seen = std::collections::BTreeSet::new();
        for s in ALWAYS {
            assert!(!s.values.is_empty() && seen.insert(s.path), "{}", s.path);
        }
    }
}
