//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! G1.2 B3: what the vendor's HAL services need before they run, done the way Android's init and ueventd would:
//! device node owners from the ueventd rules (Lumen's base + the vendor's/ODM's; kept for nodes that appear later).
//! The vendor's boot-event blocks run in the supervisor (D77). Running the services themselves is
//! `services.rs` (D39).
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;

/// The node rules, once storage is up (devnodes applies them to nodes made after that).
pub static RULES: OnceLock<vendorrc::ueventd::Rules> = OnceLock::new();

/// Node owners and modes from the ueventd rules: one summary line. (The vendor scripts' own `chown`/`chmod` lines
/// run with their boot events, D77.)
pub fn permissions() -> String {
    let (rules, warn) = vendorrc::ueventd::Rules::load();
    for w in warn.iter().take(10) {
        crate::log(&format!("ueventd: {w}"));
    }
    let (n, errs) = rules.apply_tree("/dev");
    for e in errs.iter().take(10) {
        crate::log(&format!("ueventd: {e}"));
    }
    let lines = rules.len();
    let _ = RULES.set(rules);
    format!("{lines} ueventd lines, {n} nodes set")
}

/// The vendor's services and the names of its users and groups.
pub fn vendor_services() -> (vendorrc::Scripts, vendorrc::Names) {
    let (scripts, names) = (vendorrc::Scripts::vendor(), vendorrc::Names::android());
    // D100: a name the phone states no id for runs under a private one; said once, by name.
    let mut private: Vec<String> = scripts
        .services
        .iter()
        .flat_map(|s| s.user.iter().chain(&s.groups))
        .filter(|n| names.is_private(n))
        .filter_map(|n| Some(format!("{n}={}", names.id(n)?)))
        .collect();
    private.sort();
    private.dedup();
    if !private.is_empty() {
        crate::log(&format!("vendor services: names without a stated id, given private ones: {}", private.join(" ")));
    }
    (scripts, names)
}

/// The vendor's policy being read (D82), started once the partitions are mounted: it is done while the PIN waits.
static POLICY: Mutex<Option<JoinHandle<vendorrc::sepolicy::Rules>>> = Mutex::new(None);

/// Starts reading the vendor's policy files on a thread of their own.
pub fn read_policy_early() {
    let handle = std::thread::Builder::new().name("policy".into()).spawn(read_policy);
    match (handle, POLICY.lock()) {
        (Ok(h), Ok(mut slot)) => *slot = Some(h),
        (Err(e), _) => crate::log(&format!("vendor policy: no thread to read it ({e}); read when needed")),
        (Ok(_), Err(_)) => crate::log("vendor policy: its slot is poisoned; read when needed"),
    }
}

/// The vendor's policy: the early read's, else read now.
pub fn policy() -> vendorrc::sepolicy::Rules {
    let early = POLICY.lock().ok().and_then(|mut s| s.take());
    early.and_then(|h| h.join().ok()).unwrap_or_else(read_policy)
}

/// Reads the vendor's policy files; a summary line logged.
fn read_policy() -> vendorrc::sepolicy::Rules {
    let t = lsys::now_ns();
    let r = vendorrc::sepolicy::Rules::load(std::path::Path::new("/"));
    let bad = r.policy.bad + r.files.bad + r.props.bad;
    crate::log(&format!(
        "vendor policy: {} property-set rules, {} file labels, {} property contexts ({bad} lines not read) in {:.1} ms",
        r.policy.rules(),
        r.files.len(),
        r.props.len(),
        lsys::ms(lsys::now_ns() - t)
    ));
    if !r.complete() {
        crate::log(&format!(
            "vendor policy incomplete (missing {:?}): the vendor's property sets are refused",
            r.missing
        ));
    }
    r
}
