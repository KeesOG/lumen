//! lumen-init: PID 1 of a native Lumen boot (M2, D20).
//!
//! Order: kernel filesystems → /dev from sysfs → log to /dev/kmsg → clear the "boot recovery" flag (so every
//! reboot leaves recovery) → splash → the early services (the bridge, lumd, in dev builds only: D42) → on a worker thread: storage, vendor
//! setup, device permissions; then the service managers (hwsm; sm on binder and vndbinder) with the vendor HALs
//! they ask for (G1.2 B3). The main thread is one event loop (D39): ended children, the log socket, the managers' output, the test-image time limit (which reboots back into the phone's normal boot).
//! The kernel's device events and firmware requests have a thread of their own (D117).
//! Services: `services.rs` (D44). Image settings: /lumen/boot.conf (`key=value`, from xtask image).

// A panic in init is a kernel panic: nothing in it may index, slice or unwrap without a check (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

mod charger;
mod connsys;
mod devmode;
mod devnodes;
mod diskcrypt;
mod hal;
mod harden;
mod health;
mod keyguard;
mod kmods;
mod logsink;
mod pinscreen;
mod propsvc;
mod services;
mod setup;
mod shutdown;
mod splash;
mod standin;
mod storage;
mod userdata;
mod vendor;
mod vendorboot;

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::process::Stdio;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

use lsys::event::{Children, Poller, Ready, Timer, Waker};

static KMSG: Mutex<Option<File>> = Mutex::new(None);

// Event loop tokens; services' outputs are SERVICES + their index.
const CHILDREN: u64 = 0;
const WORKER: u64 = 1;
const LOGSINK: u64 = 3;
const LIMIT: u64 = 4;
const POWER: u64 = 5;
const STOP: u64 = 6;
const PROPS: u64 = 7;
/// The supervisor's timer: a service in a crash loop is due to start (D119).
const AGAIN: u64 = 8;
const SERVICES: u64 = 16;
/// Property connections still sending their request (FL10): far above any service's token.
const PROP_CONNS: u64 = 1 << 40;

pub fn log(msg: &str) {
    let line = format!("lumen-init: {msg}\n");
    match KMSG.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        Some(k) => {
            let _ = k.write_all(line.as_bytes());
        }
        None => eprint!("{line}"),
    }
}

/// The kernel log as a child's stdout/stderr (null before /dev/kmsg is open).
pub fn kmsg_stdio() -> Stdio {
    KMSG.lock().ok().and_then(|k| k.as_ref()?.try_clone().ok()).map_or(Stdio::null(), Stdio::from)
}

fn step(what: &str, r: std::io::Result<()>) {
    if let Err(e) = r {
        log(&format!("{what}: {e}"));
    }
}

const MS_NOSUID: u64 = 2;
const MS_NODEV: u64 = 4;
const MS_NOEXEC: u64 = 8;

fn main() {
    if std::process::id() != 1 {
        eprintln!("lumen-init: runs only as PID 1 (the ramdisk's /init)");
        std::process::exit(2);
    }
    let t0 = lsys::now_ns();
    // PID 1 ending is a kernel panic with no line saying why. A panic on any of init's threads is logged first,
    // then the phone restarts (release builds abort when this hook returns; the restart comes before that).
    std::panic::set_hook(Box::new(|info| {
        log(&format!("PANIC: {info}; restarting"));
        // A dev image lets PID 1 end here: the kernel's own panic follows, and its crash record (pstore) keeps
        // the kernel log with the line above across the restart. A clean restart would keep nothing.
        if cfg!(feature = "dev") {
            return;
        }
        let e = lsys::reboot("");
        log(&format!("reboot: {e}"));
    }));
    for d in ["/proc", "/sys", "/dev", "/tmp"] {
        let _ = fs::create_dir_all(d);
    }
    step("mount /proc", lsys::mount_fs("proc", "/proc", "proc", MS_NOSUID | MS_NODEV | MS_NOEXEC, ""));
    // init is the system's log writer: the kernel's default burst limit for /dev/kmsg writers (10 lines per 5 s)
    // silently dropped boot lines (splash, storage). Errors are logged once /dev/kmsg is open.
    let devkmsg = fs::write("/proc/sys/kernel/printk_devkmsg", "on\n"); // the kernel insists on the newline
    step("mount /sys", lsys::mount_fs("sysfs", "/sys", "sysfs", MS_NOSUID | MS_NODEV | MS_NOEXEC, ""));
    step("mount /dev", lsys::mount_fs("tmpfs", "/dev", "tmpfs", MS_NOSUID, "mode=0755"));
    step("mount /tmp", lsys::mount_fs("tmpfs", "/tmp", "tmpfs", MS_NOSUID | MS_NODEV, "mode=1777"));
    if cfg!(feature = "dev") {
        // The kernel's record of its last crash (where it keeps one), for the developer to read: a missing
        // filesystem is no fault.
        let _ = lsys::mount_fs("pstore", "/sys/fs/pstore", "pstore", MS_NOSUID | MS_NODEV | MS_NOEXEC, "");
        // Where the bridge puts pushed programs (vendor::PROGRAM_DIRS, dev builds only, D42): made by init on the
        // fresh /tmp before anyone else runs, root's and 0755, so only root can place a program there.
        use std::os::unix::fs::DirBuilderExt;
        step("/tmp/lumen", fs::DirBuilder::new().mode(0o755).create("/tmp/lumen"));
    }
    step("/dev/kmsg", lsys::make_node("/dev/kmsg", lsys::S_IFCHR, 0o600, 1, 11));
    *KMSG.lock().unwrap_or_else(|p| p.into_inner()) = OpenOptions::new().write(true).open("/dev/kmsg").ok();
    log(&format!("Lumen {} starting", env!("CARGO_PKG_VERSION")));
    // The standard library's random numbers (every HashMap takes one) come from this node on kernels older than
    // 5.6 while the kernel's pool is still filling, and it panics without it: there before any other code runs.
    // It first waits on /dev/random for the pool, so that node is needed as much (seen on the reference phone:
    // "failed to generate random data: NotFound" 1.35 s after power-on, a kernel panic, in a start whose pool
    // was not ready yet).
    step("/dev/random", lsys::make_node("/dev/random", lsys::S_IFCHR, 0o666, 1, 8));
    step("/dev/urandom", lsys::make_node("/dev/urandom", lsys::S_IFCHR, 0o666, 1, 9));
    step("printk_devkmsg=on", devkmsg);
    // S16: the kernel's hardening switches, before any other program runs.
    let (line, refused) = harden::apply(std::path::Path::new("/proc/sys"), cfg!(feature = "dev"));
    log(&line);
    for r in refused {
        log(&r);
    }

    // Ended children reach the loop through a SIGCHLD handler; installed before the first child starts.
    let children = Children::new();
    if let Err(e) = &children {
        log(&format!("children: {e}"));
    }
    // Listen before scanning, so a device that appears during the scan still gets its node.
    let uevents =
        devnodes::listener().map_err(|e| log(&format!("uevent listener: {e} (hotplugged devices get no /dev node)")));
    match devnodes::populate() {
        Ok((n, links)) => {
            log(&format!("/dev: {n} nodes, {links} by-name links ({:.1} ms)", lsys::ms(lsys::now_ns() - t0)))
        }
        Err(e) => log(&format!("/dev: {e}")),
    }
    let logsink = logsink::bind().map_err(|e| log(&format!("log socket: {e}")));
    let power_sock = shutdown::bind().map_err(|e| log(&format!("power socket: {e}"))).ok();
    let prop_sock = propsvc::bind().map_err(|e| log(&format!("property service: {e}"))).ok();
    let _ = fs::create_dir_all("/dev/pts");
    step("mount /dev/pts", lsys::mount_fs("devpts", "/dev/pts", "devpts", MS_NOSUID | MS_NOEXEC, "mode=0620"));

    let conf = config();
    if try_mode() {
        log(&format!("try mode: {}", devnodes::locked_report()));
        // The read-only flag stops writes and mounts. Raw commands to the storage chip (its protected area
        // included) are a different door, and the kernel opens it only to CAP_SYS_RAWIO: no program started from
        // here on can ever hold it (D108). Before the first thread, so every thread and child inherits it.
        const CAP_SYS_RAWIO: u64 = 17;
        match lsys::drop_bounding(!(1 << CAP_SYS_RAWIO)) {
            Ok(()) => log("try mode: raw storage commands closed to every program (no CAP_SYS_RAWIO)"),
            Err(e) => log(&format!("try mode: RAW STORAGE COMMANDS NOT CLOSED: {e}")),
        }
    } else if let Some(p) = conf.get("bcb") {
        clear_bcb(p);
    }
    // D42: xtask writes which build the image is; a dev init in an image built as release would bring the bridge.
    let build = if cfg!(feature = "dev") { "dev" } else { "release" };
    if conf.get("pin").map(String::as_str) == Some("off") {
        userdata::set_no_pin(true);
        if cfg!(feature = "dev") {
            log("DEBUG PHONE: set to run without a PIN (pin=off): its data is not protected");
        }
    }
    match conf.get("build").map(String::as_str) {
        Some(b) if b == build => log(&format!("{build} build")),
        other => log(&format!("{build} build in an image written as {:?}", other.unwrap_or("(unsaid)"))),
    }
    let limit = conf.get("limit").and_then(|s| s.parse::<u64>().ok());
    if let Some(secs) = limit {
        let what = if try_mode() { "try mode" } else { "test image" };
        log(&format!("{what}: reboot to the normal boot after {secs} s"));
    }
    // D72: turned on by a charger, the phone shows the charge and starts only what charging needs.
    let early = if props::Boot::read().by_charger {
        log("charging: turned on by a charger: the charging screen");
        Early::Charging(charger::start())
    } else {
        Early::Splash(splash::start(true))
    };

    let (mut poller, children) = match (Poller::new(), children) {
        (Ok(p), Ok(c)) => (p, c),
        (p, _) => {
            // Without the loop nothing can be supervised: reap forever so PID 1 never ends.
            if let Err(e) = p {
                log(&format!("event loop: {e}"));
            }
            reap_forever();
        }
    };
    let mut services = services::Supervisor::new(&conf, SERVICES);
    services.start_stage(services::Stage::Early, &poller);
    log(&format!("up in {:.1} ms", lsys::ms(lsys::now_ns() - t0)));

    // Storage → vendor setup → permissions: a sequence, not a service, so one worker thread that hands the
    // vendor's services to the loop when done (after the early services, so `lum` answers even when it fails).
    let waker = Waker::new().map(Arc::new);
    let (done_tx, done_rx) = mpsc::channel();
    // Every thread hands its work to the loop through `post`.
    let _ = POST.set((Mutex::new(done_tx), waker.as_ref().ok().cloned()));
    // The PIN after boot (D84, D87): the shell's lock screen and Settings ask here.
    let pin_service = keyguard::start(move |t| {
        post(match t {
            keyguard::Tell::Developer => Work::Developer,
            keyguard::Tell::Erased => Work::Power(power::ctl::Request::Restart(power::ctl::Target::Normal)),
        });
    });
    if let Err(e) = pin_service {
        log(&format!("pin socket: {e}"));
    }
    thread::spawn(move || {
        let tell = post;
        match early {
            Early::Splash(splash) => {
                let v = boot_storage_and_vendor(splash);
                vendor::storage_ready();
                tell(Work::Vendor(v));
            }
            Early::Charging(screen) => {
                // The vendor's drivers come first: the charger, the fuel gauge and its driver half live there.
                // The screen is the charging screen's: set-up, if it comes to that, has none.
                let stored = storage_and_modules(&mut None);
                vendor::storage_ready();
                let v = if stored { vendor_and_services(None) } else { None };
                tell(Work::Charging(v));
                screen.ready();
                match screen.wait() {
                    charger::Outcome::Off => tell(Work::Power(power::ctl::Request::Off)),
                    charger::Outcome::Start => {
                        let splash = pin_and_data(Some(splash::start(true)));
                        drop(splash);
                        tell(Work::Full);
                    }
                }
            }
        }
    });

    let watch = |what: &str, r: std::io::Result<()>| {
        if let Err(e) = r {
            log(&format!("event loop: {what}: {e}"));
        }
    };
    watch("children", poller.add(&children, CHILDREN));
    let waker = waker.map_err(|e| log(&format!("event loop: waker: {e}"))).ok();
    if let Some(w) = &waker {
        watch("waker", poller.add(&**w, WORKER));
    }
    if let Ok(sock) = uevents {
        watch("device events", devnodes::serve(sock, log, || post(Work::Devices)));
    }
    let logsink = logsink.ok();
    if let Some(l) = &logsink {
        watch("log socket", poller.add(l, LOGSINK));
    }
    if let Some(p) = &power_sock {
        watch("power socket", poller.add(p, POWER));
    }
    if let Some(p) = &prop_sock {
        watch("property socket", poller.add(p, PROPS));
    }
    let mut prop_conns = propsvc::Pending::new(PROP_CONNS);
    if let Some(t) = services.restart_timer() {
        watch("restart timer", poller.add(t, AGAIN));
    }
    let stop_timer = Timer::new().map_err(|e| log(&format!("shutdown timer: {e}"))).ok();
    if let Some(t) = &stop_timer {
        watch("shutdown timer", poller.add(t, STOP));
    }
    let mut stop: Option<Stop> = None;
    let timer = Timer::new();
    match (&timer, limit) {
        (Ok(t), Some(secs)) => {
            // The shell shows a try's countdown (D102, task I8): its end on the timer's own clock.
            if try_mode() {
                let _ = TRY_END.set(lsys::monotonic_ns().saturating_add(secs.saturating_mul(1_000_000_000)));
            }
            watch("limit", t.set(Some(Duration::from_secs(secs))));
            watch("limit", poller.add(t, LIMIT));
        }
        (Err(e), Some(_)) => log(&format!("test image limit: {e}")),
        _ => {}
    }

    let mut ready: Vec<Ready> = Vec::new();
    loop {
        if let Err(e) = poller.wait(&mut ready, None) {
            // epoll fails only on a broken fd or argument (EINTR is not an error there): it would fail again.
            log(&format!("event loop: {e}"));
            reap_forever();
        }
        for r in &ready {
            match r.token {
                CHILDREN => {
                    for (pid, st) in children.reap() {
                        services.ended(pid, st, &poller);
                    }
                    if let Some(s) = &stop
                        && !children.any_left()
                    {
                        log(&format!(
                            "shutdown: every process ended ({:.0} ms)",
                            s.since.elapsed().as_secs_f64() * 1e3
                        ));
                        finish(s);
                    }
                }
                POWER => {
                    let asked = power_sock.as_ref().map(|p| shutdown::requests(p, log)).unwrap_or_default();
                    if let Some(r) = asked.into_iter().next() {
                        begin(&mut stop, r, &mut services, &children, stop_timer.as_ref());
                    }
                }
                STOP => {
                    if let Some(t) = &stop_timer {
                        let _ = t.fired();
                    }
                    match &mut stop {
                        Some(s) if !s.killed => {
                            s.killed = true;
                            log("shutdown: processes still running after the grace time: killed");
                            let _ = lsys::signal(-1, lsys::SIGKILL);
                            if let Some(t) = &stop_timer {
                                watch("shutdown timer", t.set(Some(shutdown::KILLED)));
                            }
                        }
                        Some(s) => {
                            log("shutdown: processes stuck in the kernel; going on without them");
                            finish(s);
                        }
                        None => {}
                    }
                }
                WORKER => {
                    if let Some(w) = &waker {
                        w.clear();
                    }
                    while let Ok(w) = done_rx.try_recv() {
                        match w {
                            Work::Developer => services.start_stage(services::Stage::Developer, &poller),
                            Work::Vendor(Some(v)) => services.vendor_ready(v, &poller),
                            Work::Vendor(None) | Work::Charging(None) => {}
                            Work::Charging(Some(v)) => services.adopt_vendor(v, true, &poller),
                            Work::Full => services.full(&poller),
                            Work::Devices => services.devices_changed(&poller),
                            Work::StandIn(i, r, ms) => services.stand_in_done(i, r, ms, &poller),
                            Work::StandInListening(i) => services.stand_in_listening(i, &poller),
                            Work::Thermal(table, ms) => services.thermal_loaded(table, ms, &poller),
                            Work::Power(r) => begin(&mut stop, r, &mut services, &children, stop_timer.as_ref()),
                        }
                    }
                }
                PROPS => {
                    if let Some(p) = &prop_sock {
                        let got = prop_conns.accept(p, &|s, t| poller.add(s, t), log);
                        if !got.is_empty() {
                            services.property_requests(got, &poller);
                        }
                    }
                }
                t if prop_conns.slot(t).is_some() => {
                    if let Some(r) = prop_conns.slot(t).and_then(|s| prop_conns.ready(s, log)) {
                        services.property_requests(vec![r], &poller);
                    }
                }
                LOGSINK => {
                    if let Some(l) = &logsink {
                        logsink::ready(l, log);
                    }
                }
                AGAIN => services.start_due(&poller),
                LIMIT => {
                    if let Ok(t) = &timer {
                        let _ = t.fired();
                    }
                    log("time limit reached: restarting");
                    let normal = power::ctl::Request::Restart(power::ctl::Target::Normal);
                    begin(&mut stop, normal, &mut services, &children, stop_timer.as_ref());
                }
                t => services.output(t, &poller),
            }
        }
    }
}

/// The battery reader's state: 0 idle, 1 reading, 2 reading and the battery changed again meanwhile.
static BATTERY: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// A power-supply event came: reads the battery off the loop (the read goes into the maker's gauge driver)
/// and asks for a clean power-off when it is empty. One reader at a time; an event during a read makes it
/// read once more, so the last state is never missed.
pub(crate) fn battery_changed() {
    use std::sync::atomic::Ordering::SeqCst;
    if BATTERY.swap(2, SeqCst) != 0 {
        return;
    }
    thread::spawn(|| {
        loop {
            BATTERY.store(1, SeqCst);
            if battery::read(std::path::Path::new(battery::CLASS)).is_some_and(|b| b.empty()) {
                log("battery empty (0%, nothing feeding it)");
                post(Work::Power(power::ctl::Request::Empty));
            }
            if BATTERY.compare_exchange(1, 0, SeqCst, SeqCst).is_ok() {
                break;
            }
        }
    });
}

/// A shutdown under way (D71).
struct Stop {
    req: power::ctl::Request,
    since: std::time::Instant,
    /// SIGKILL sent (the grace time passed).
    killed: bool,
}

/// Starts a shutdown (once): no service is started again, every process gets SIGTERM, SIGKILL after the grace
/// time; `finish` runs once none is left.
fn begin(
    stop: &mut Option<Stop>,
    req: power::ctl::Request,
    services: &mut services::Supervisor,
    children: &Children,
    timer: Option<&Timer>,
) {
    if stop.is_some() {
        return;
    }
    log(&format!("shutdown: {}: stopping every process", shutdown::describe(&req)));
    services.stop_all();
    let s = Stop { req, since: std::time::Instant::now(), killed: false };
    if let Err(e) = lsys::signal(-1, lsys::SIGTERM)
        && e.raw_os_error() != Some(3)
    {
        log(&format!("shutdown: SIGTERM: {e}")); // ESRCH: no process to signal
    }
    if !children.any_left() {
        finish(&s);
    }
    match timer.map(|t| t.set(Some(shutdown::GRACE))) {
        Some(Ok(())) => {}
        Some(Err(e)) => log(&format!("shutdown timer: {e}")),
        None => log("shutdown: no timer: waiting for every process to end"),
    }
    *stop = Some(s);
}

/// The last step; if the kernel refuses to turn off, init goes on reaping (it never ends).
fn finish(s: &Stop) -> ! {
    let e = shutdown::finish(&s.req, s.since, log);
    log(&format!("shutdown: the kernel refused: {e}"));
    reap_forever();
}

/// What the worker hands the loop.
enum Work {
    /// The kernel reported a device event (the device thread made its node): what waits for a device looks.
    Devices,
    /// The owner turned developer mode on (D62): the bridge's developer stage starts.
    Developer,
    /// Storage and the vendor's setup are done: the vendor's services (None when a step failed).
    Vendor(Option<(vendorrc::Scripts, vendorrc::Names)>),
    /// Charging (D72): the vendor's services, of which only the drivers' halves start.
    Charging(Option<(vendorrc::Scripts, vendorrc::Names)>),
    /// The charging screen gave way to the phone: the vendor's services start (with the data mounted).
    Full,
    /// Turn off or restart (the charger was taken away).
    Power(power::ctl::Request),
    /// A job Lumen does in place of a maker's program ended (D116, `standin`): which, its result, and how long
    /// it took, ms.
    StandIn(usize, Result<standin::Done, String>, f64),
    /// That job serves the kernel from now on.
    StandInListening(usize),
    /// The maker's thermal table was loaded by Lumen (None: the phone has none), and how long it took, ms.
    Thermal(Option<power::thermal_table::Loaded>, f64),
}

/// Where any thread hands work to the loop.
static POST: std::sync::OnceLock<Post> = std::sync::OnceLock::new();

/// The loop's work queue and what wakes it.
type Post = (Mutex<mpsc::Sender<Work>>, Option<Arc<Waker>>);

/// Hands `w` to the loop and wakes it.
fn post(w: Work) {
    if let Some((tx, waker)) = POST.get() {
        let _ = tx.lock().unwrap_or_else(|p| p.into_inner()).send(w);
        if let Some(k) = waker {
            k.wake();
        }
    }
}

/// What init shows first.
enum Early {
    Splash(splash::Splash),
    Charging(charger::Charger),
}

/// Without the event loop nothing can be supervised: PID 1 only reaps, so it never ends.
fn reap_forever() -> ! {
    log("no event loop: services are not supervised; reaping only");
    loop {
        if lsys::wait_any().is_err() {
            thread::park(); // no child left; nothing will start one now
        }
    }
}

/// The worker's sequence: logical partitions, the vendor's setup, device permissions; then the vendor's services
/// for the loop (None when a step failed: no service managers then, as before D39).
fn boot_storage_and_vendor(splash: splash::Splash) -> Option<(vendorrc::Scripts, vendorrc::Names)> {
    let mut splash = Some(splash);
    if !storage_and_modules(&mut splash) {
        return None;
    }
    let splash = pin_and_data(splash);
    // The light breathes on while the system starts (D75), until the vendor's display service takes the screen.
    vendor_and_services(splash.or_else(|| Some(splash::start(false))))
}

/// Logical partitions and Lumen's own modules; false when storage failed (nothing of the vendor can start).
fn storage_and_modules(splash: &mut Option<splash::Splash>) -> bool {
    // The vendor's modules in the ramdisk first (GKI phones): the storage driver is one of them.
    let (lines, vendor_modules) = kmods::first_stage();
    for l in lines {
        log(&format!("kernel modules: {l}"));
    }
    // Devices a module registered while it loaded are in sysfs now; their nodes would come from uevents the main
    // loop applies later, and this thread uses them next: made here from sysfs, the same way.
    if vendor_modules > 0 {
        step("kernel modules: /dev nodes", devnodes::populate().map(|_| ()));
    }
    let t = lsys::now_ns();
    match storage::mount_logical() {
        Ok(lines) => {
            for l in lines {
                log(&format!("storage: {l}"));
            }
            log(&format!("storage: done in {:.1} ms", lsys::ms(lsys::now_ns() - t)));
            // The rest of the vendor's modules, from the partitions (only where the ramdisk had some: a phone whose
            // drivers are in its kernel loads the few it has from its scripts).
            if vendor_modules > 0 {
                for l in kmods::partitions() {
                    log(&format!("kernel modules: {l}"));
                }
            }
            // An image whose programs live on their own partition, and that partition is not (yet) the one the
            // signed ramdisk names: set-up mode (D105), until it is.
            setup::until_programs(splash);
            // The vendor's policy is read beside the rest (D82): it is needed when the vendor's services start.
            hal::read_policy_early();
        }
        Err(e) => {
            log(&format!("storage: {e}"));
            return false;
        }
    }
    // Lumen's own data (D50, D51); the system runs without it, so a failure is logged, not fatal.
    // Lumen's own kernel modules (D58): each checks the hardware it serves and declines where it is absent.
    let (lines, loaded) = own_modules();
    for l in lines {
        log(&format!("module: {l}"));
    }
    // A module's devices are registered when finit_module returns, but their /dev nodes would come from uevents the
    // main loop applies later: this thread uses them next, so it makes them now from sysfs, the same way.
    if loaded > 0 {
        let t = lsys::now_ns();
        match devnodes::populate() {
            Ok(_) => log(&format!("module: /dev nodes from sysfs ({:.1} ms)", lsys::ms(lsys::now_ns() - t))),
            Err(e) => log(&format!("module: /dev nodes: {e}")),
        }
    }
    true
}

/// The PIN (D59, D60) and /data; the splash back when it still runs. Developer mode is turned on later, in
/// Settings (D87, [`keyguard`]).
fn pin_and_data(mut splash: Option<splash::Splash>) -> Option<splash::Splash> {
    if !try_mode() {
        log(&format!("storage: every partition but Lumen's own: {}", devnodes::locked_report()));
    }
    if try_mode() {
        // Storage that came with a driver module is locked by now too.
        log(&format!("try mode: {}", devnodes::locked_report()));
        // Nothing of the phone's is opened: the data lives in memory and is gone at the restart.
        match userdata::memory_data() {
            Ok(l) => {
                keyguard::unlock();
                log(&format!("data: {l}"));
            }
            Err(e) => log(&format!("data: {e}")),
        }
        return splash;
    }
    // D59, D60: where the key is (or will be) under the PIN, init asks for it on its own screen first.
    let mut note = None;
    let data = loop {
        let (choose, wrong) = match userdata::ask() {
            Ok(userdata::Ask::Nothing) => break userdata::mount_data(None, None),
            Ok(userdata::Ask::NewPin) => (true, 0),
            Ok(userdata::Ask::Pin { wrong }) => (false, wrong),
            Err(e) => break Err(e),
        };
        if let Some(s) = splash.take() {
            s.stop(); // the screen is the PIN screen's from here (the light at rest, where the PIN screen has it)
        }
        let what = if choose { "choosing a new PIN".to_string() } else { format!("asking ({wrong} wrong before)") };
        log(&format!("pin: {what}"));
        let limit = pinscreen::Limit { wrong, wipe_at: userdata::WIPE_AT, wait: userdata::wait_secs };
        match pinscreen::run(choose, note, limit, userdata::guess_seconds(), |pin| {
            let line = userdata::mount_data(Some(pin), None)?;
            if choose {
                userdata::mark_first_start(); // the shell shows the rest of the first start (D106)
            }
            Ok(line)
        }) {
            // D61: the last allowed wrong PIN erased the key; the disk starts over with a new PIN.
            Err(e) if userdata::is_erased(&e) => {
                log(&format!("pin: {e}"));
                note = Some("All data was erased after too many wrong PINs. Choose a new PIN");
            }
            r => break r,
        }
    };
    match &data {
        // The owner typed the PIN on init's own screen (or the phone has none to ask): the phone is open.
        Ok(l) => {
            keyguard::unlock();
            log(&format!("data: {l}"))
        }
        Err(e) => log(&format!("data: {e}")),
    }
    splash
}

/// The vendor's setup, device permissions and the vendor's services; the splash ends before the services.
fn vendor_and_services(splash: Option<splash::Splash>) -> Option<(vendorrc::Scripts, vendorrc::Names)> {
    match vendor::setup() {
        Ok(s) => log(&format!("vendor drivers: {s}")),
        Err(e) => {
            log(&format!("vendor drivers: {e}"));
            return None;
        }
    }
    drop(splash);
    let t = lsys::now_ns();
    log(&format!("permissions: {} ({:.1} ms)", hal::permissions(), lsys::ms(lsys::now_ns() - t)));
    let t = lsys::now_ns();
    let v = hal::vendor_services();
    log(&format!("vendor services: {} known ({:.1} ms)", v.0.services.len(), lsys::ms(lsys::now_ns() - t)));
    Some(v)
}

/// Loads every module the image carries in /lumen/modules: a log line each, and how many were loaded now.
fn own_modules() -> (Vec<String>, usize) {
    let Ok(dir) = fs::read_dir("/lumen/modules") else { return (Vec::new(), 0) };
    let mut paths: Vec<_> = dir.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    paths.sort();
    let mut loaded = 0;
    let lines = paths
        .iter()
        .map(|p| {
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let t = lsys::now_ns();
            match lsys::load_module(&p.to_string_lossy()) {
                Ok(true) => {
                    loaded += 1;
                    format!("{name} loaded ({:.1} ms)", lsys::ms(lsys::now_ns() - t))
                }
                Ok(false) => format!("{name} already loaded"),
                // ENODEV: the module found no hardware for it on this phone.
                Err(e) if e.raw_os_error() == Some(19) => format!("{name}: no such hardware here"),
                Err(e) => format!("{name}: {e}"),
            }
        })
        .collect();
    (lines, loaded)
}

fn conf_lines(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
}

/// The image's settings, then the installer's for this start (`/lumen/install.conf`, D102). The installer's file
/// is not part of the signed ramdisk, so it may only make a start more careful: `try` and `limit`, nothing else.
fn config() -> HashMap<String, String> {
    let read = |p: &str| fs::read_to_string(p).unwrap_or_default();
    settings(&read("/lumen/boot.conf"), &read(INSTALL_CONF))
}

pub const INSTALL_CONF: &str = "/lumen/install.conf";
/// The longest a try may run when the installer's number is missing or not a number.
const TRY_LIMIT: u64 = 300;

/// Whether the installer's file turns try mode on (the last `try` line counts, as in [`settings`]).
fn asks_try(installer: &str) -> bool {
    conf_lines(installer).filter(|(k, _)| k == "try").last().is_some_and(|(_, v)| v == "1")
}

fn settings(image: &str, installer: &str) -> HashMap<String, String> {
    let mut conf: HashMap<String, String> = conf_lines(image).collect();
    let extra: HashMap<String, String> = conf_lines(installer).collect();
    if asks_try(installer) {
        // A try always ends by itself: the shorter of the image's and the installer's limit.
        let secs = |v: Option<&String>| v.and_then(|s| s.parse::<u64>().ok()).filter(|s| *s > 0);
        let limit = [secs(extra.get("limit")), secs(conf.get("limit"))].into_iter().flatten().min();
        conf.insert("limit".into(), limit.unwrap_or(TRY_LIMIT).to_string());
        conf.insert("try".into(), "1".into());
    } else {
        conf.remove("try"); // only the installer's file turns it on
    }
    conf
}

/// Try mode (D102): the installer started Lumen once from memory on a phone that holds another system and its
/// owner's data. Nothing on the phone's storage may change: every storage device is held read-only in the kernel
/// ([`devnodes`]), the data partition is not opened ([`userdata`]), /data lives in memory, and the time limit
/// restarts the phone into the system it had.
/// When a try ends (`lsys::monotonic_ns`), once its timer is set.
static TRY_END: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// A try's seconds until the restart, for the shell's notice; None when this start is no try.
pub fn try_left() -> Option<u64> {
    TRY_END.get().map(|end| end.saturating_sub(lsys::monotonic_ns()).div_ceil(1_000_000_000))
}

pub fn try_mode() -> bool {
    static TRY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *TRY.get_or_init(|| asks_try(&fs::read_to_string(INSTALL_CONF).unwrap_or_default()))
}

/// The bootloader control block (Android's `misc`; whatever the vendor fstab mounts at /misc) holds
/// "boot-recovery" after a reboot into recovery: left there, every later reboot comes back to recovery.
fn clear_bcb(part: &str) {
    let path = format!("/dev/block/by-name/{part}");
    let r = (|| -> std::io::Result<bool> {
        let mut f = OpenOptions::new().read(true).write(true).open(&path)?;
        let mut cmd = [0u8; 32];
        f.read_exact(&mut cmd)?;
        if !cmd.starts_with(b"boot-recovery") {
            return Ok(false);
        }
        drop(f);
        let _held = lsys::block_writable(&path)?;
        let mut f = OpenOptions::new().write(true).open(&path)?;
        f.write_all(&[0u8; 32])?;
        f.sync_all()?;
        Ok(true)
    })();
    match r {
        Ok(true) => log(&format!("bcb {part}: boot-recovery cleared")),
        Ok(false) => log(&format!("bcb {part}: no boot command")),
        Err(e) => log(&format!("bcb {path}: {e}")),
    }
}

#[cfg(test)]
mod settings_tests {
    use super::settings;

    #[test]
    fn the_installers_file_can_only_make_a_start_more_careful() {
        let image = "build=release\nbcb=/dev/block/by-name/misc\n";
        // No installer file: the image's settings, and `try` cannot come from the image.
        assert!(!settings("try=1\n", "").contains_key("try"));
        let c = settings(image, "try=1\nlimit=120\nbridge=/lumen/lumd --usb\nbuild=dev\n");
        assert_eq!(c.get("try").map(String::as_str), Some("1"));
        assert_eq!(c.get("limit").map(String::as_str), Some("120"));
        // Nothing else is taken from it: no bridge, no other build.
        assert_eq!((c.get("bridge"), c.get("build").map(String::as_str)), (None, Some("release")));
        // A try always ends: a missing, zero or garbled limit becomes the default, and the shorter one wins.
        for bad in ["try=1\n", "try=1\nlimit=0\n", "try=1\nlimit=soon\n"] {
            assert_eq!(settings(image, bad).get("limit").map(String::as_str), Some("300"), "{bad}");
        }
        assert_eq!(settings("limit=60\n", "try=1\nlimit=900\n").get("limit").map(String::as_str), Some("60"));
        // Without `try=1` the file changes nothing.
        assert_eq!(settings(image, "limit=5\ntry=yes\n").get("limit"), None);
        // The early answer (read before /dev exists, without a map) says the same as the full settings.
        for file in
            ["", "try=1\n", "try=yes\n", "limit=5\n", "# try=1\n", "try=0\ntry=1\n", "try=1\ntry=0\n", " try = 1 \n"]
        {
            assert_eq!(super::asks_try(file), settings(image, file).contains_key("try"), "{file:?}");
        }
    }
}
