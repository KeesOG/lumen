//! Vendor edge (D78): the vendor's boot, run the way its scripts expect (D77). [`VendorBoot`] raises the boot events
//! in Android's order with their `on` blocks, runs `on property:` blocks as properties change (its own property
//! service, propsvc.rs), and translates Lumen's moments into the vendor's names: the system is up
//! (`sys.boot_completed`), a service manager is ready (`<name>.ready`). The supervisor asks it in those terms and
//! starts the services it hands back (the early hardware class); it never sees a property or an event name.
//!
//! The steps themselves ([`run`]): files written, folders made, owners and modes, links, modules loaded. What
//! Lumen owns itself is left alone: USB device mode (Lumen's bridge and, later, its own functions) and anything
//! Android-only ([`vendorrc::Step::NotOurs`]).
use std::io;
use std::path::Path;
use std::time::Instant;

use vendorrc::{Names, Scripts, Step, Verb};

use crate::propsvc::{self, Props, code};

/// The vendor's early hardware class (firmware loaders, keymaster), started at `late-fs` as Android does (D77).
const EARLY_HAL: &str = "early_hal";
/// Sets by processes that are logged one by one; later ones only when refused.
const LOGGED_SETS: usize = 200;
/// Property sets that may follow each other through the vendor's blocks before init calls it a loop.
const MAX_CHAIN: usize = 1000;
/// `trigger` chains deeper than this are a loop in the scripts.
const MAX_DEPTH: usize = 8;

fn log(m: &str) {
    crate::log(m);
}

/// Vendor services the supervisor is to start as init's own (not a manager's).
pub type Starts = Vec<String>;

/// Processes whose property sets are remembered as reports (D80): the vendor's few boot daemons.
const MAX_REPORTERS: usize = 256;

/// The vendor's boot and its properties.
#[derive(Default)]
pub struct VendorBoot {
    /// The property area and the sets the vendor's `on property:` blocks have not seen yet.
    props: Props,
    /// Property blocks run on sets from now (Android's `queue_property_triggers`, after the `init` event).
    live: bool,
    /// Sets by processes logged so far (the first [`LOGGED_SETS`]).
    sets_logged: usize,
    starts: Starts,
    /// The sets being settled came from the vendor's own processes: their blocks may start the vendor's helpers
    /// (D79), as the vendor's chain expects (a driver reports ready, its helper starts).
    by_vendor: bool,
    /// Driver helpers (D80): services started by the vendor's chain in a block that loads a kernel module.
    helpers: Vec<String>,
    /// Processes that have set a property (a helper's report, D80).
    reported: Vec<i32>,
}

/// What a run of `on` blocks did, for one log line.
#[derive(Default)]
struct Tally {
    applied: usize,
    missing: usize,
    failed: Vec<String>,
    /// What was left to Lumen or to demand, by kind.
    left: std::collections::BTreeMap<String, usize>,
    events: Vec<String>,
}

impl std::fmt::Display for Tally {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{} done", self.applied)?;
        if self.missing > 0 {
            write!(f, ", {} not on this phone", self.missing)?;
        }
        if !self.left.is_empty() {
            let left: Vec<String> = self.left.iter().map(|(k, n)| format!("{k} x{n}")).collect();
            write!(f, ", left: {}", left.join(", "))?;
        }
        if !self.failed.is_empty() {
            let shown: Vec<String> = self.failed.iter().take(6).cloned().collect();
            write!(f, ", {} failed: {}", self.failed.len(), shown.join("; "))?;
        }
        Ok(())
    }
}

impl VendorBoot {
    pub fn new() -> VendorBoot {
        VendorBoot::default()
    }

    /// The hardware setup a charging boot needs too: `early-init`, `init` (then the property blocks that hold),
    /// and `charger`'s blocks when `charging`.
    pub fn first_setup(&mut self, v: &Scripts, n: &Names, charging: bool) -> Starts {
        self.raise(v, n, &vendorrc::BOOT_EVENTS[..2]);
        if charging {
            self.raise(v, n, &[vendorrc::script::CHARGER]);
        }
        std::mem::take(&mut self.starts)
    }

    /// What a program of the vendor's would have reported, reported by Lumen's own code that did its work
    /// (D116): the properties are set and the vendor's blocks that wait for them run as for the vendor's own
    /// process (D79).
    pub fn own_reports(&mut self, v: &Scripts, n: &Names, sets: &[(&str, &str)]) -> Starts {
        for (name, value) in sets {
            self.set(name, value);
            self.by_vendor = true;
            self.settle(v, n);
            self.by_vendor = false;
        }
        std::mem::take(&mut self.starts)
    }

    /// The rest of the hardware setup, from `late-init` to `boot` (the early hardware class at `late-fs`).
    pub fn rest_of_setup(&mut self, v: &Scripts, n: &Names) -> Starts {
        self.raise(v, n, &vendorrc::BOOT_EVENTS[2..]);
        std::mem::take(&mut self.starts)
    }

    /// Lumen is up. Vendors undo their boot-time boosts (CPU, memory bus) and switch to their run-time tuning on
    /// what Android's framework sets once its home screen is up.
    pub fn system_up(&mut self, v: &Scripts, n: &Names) -> Starts {
        for p in ["sys.boot_completed", "dev.bootcomplete"] {
            self.set(p, "1");
        }
        self.settle(v, n);
        std::mem::take(&mut self.starts)
    }

    /// Service manager `name` is ready or gone: the vendor's libraries wait for `<name>.ready` (libhidl).
    pub fn manager_ready(&mut self, v: Option<(&Scripts, &Names)>, name: &str, ready: bool) -> Starts {
        self.set(&format!("{name}.ready"), if ready { "true" } else { "false" });
        match v {
            Some((v, n)) => self.settle(v, n),
            None => self.props.changed.clear(),
        }
        std::mem::take(&mut self.starts)
    }

    /// Property sets asked by processes on init's socket (D76): checked (the uid, then the vendor's policy for the
    /// domain `who_is` gives the caller, D82), written, answered; then the blocks they satisfy run.
    pub fn requests(
        &mut self,
        requests: Vec<propsvc::Request>,
        v: Option<(&Scripts, &Names)>,
        rules: Option<&vendorrc::sepolicy::Rules>,
        who_is: &dyn Fn(i32) -> propsvc::Who,
    ) -> Starts {
        for r in requests {
            let caller = who_is(r.pid);
            let who = match &caller {
                propsvc::Who::Vendor(Some(d)) => format!("pid {} (uid {}, {d})", r.pid, r.uid),
                _ => format!("pid {} (uid {})", r.pid, r.uid),
            };
            let checked = propsvc::may_set(r.uid, &r.name, &r.value)
                .map_err(|c| (c, "not allowed".to_string()))
                .and_then(|()| propsvc::by_policy(rules, &caller, &r.name, &r.value));
            let answer = match checked {
                Err(e) => Err(e),
                // Services start when asked for through a service manager (D77), not by name.
                Ok(()) if r.name.starts_with("ctl.") => {
                    Err((code::HANDLE_CONTROL_MESSAGE, "services start on demand".into()))
                }
                Ok(()) => self.props.set(&r.name, &r.value),
            };
            match &answer {
                Ok(()) if self.sets_logged < LOGGED_SETS => {
                    self.sets_logged += 1;
                    let more = if self.sets_logged == LOGGED_SETS { " (later sets are not logged)" } else { "" };
                    log(&format!("property {}={} by {who}{more}", r.name, r.value));
                }
                Ok(()) => {}
                Err((c, why)) => log(&format!("property {}={} by {who} refused ({c:#x}): {why}", r.name, r.value)),
            }
            if answer.is_ok() && !self.reported.contains(&r.pid) && self.reported.len() < MAX_REPORTERS {
                self.reported.push(r.pid);
            }
            r.answer(answer.map_or_else(|(c, _)| c, |()| code::SUCCESS));
            match v {
                Some((v, n)) => {
                    self.by_vendor = true;
                    self.settle(v, n);
                    self.by_vendor = false;
                }
                None => self.props.changed.clear(),
            }
        }
        std::mem::take(&mut self.starts)
    }

    fn set(&mut self, name: &str, value: &str) {
        if let Err((_, e)) = self.props.set(name, value) {
            log(&format!("{name}: {e}"));
        }
    }

    /// Raises boot events in order with their `on` blocks: after `init` the property blocks that hold for the
    /// values found then, after `late-fs` the early hardware class.
    fn raise(&mut self, v: &Scripts, n: &Names, events: &[&str]) {
        self.props.open();
        for ev in events {
            if *ev == FS {
                self.vendor_data();
            }
            if *ev == vendorrc::POST_FS_DATA {
                self.platform_data(v, n);
            }
            self.event(v, n, ev, 0);
            match *ev {
                "init" => self.boot_properties(v, n),
                "late-fs" => self.class_start(v, EARLY_HAL),
                _ => {}
            }
        }
    }

    /// The vendor's own data partitions (calibration, MAC addresses) mounted read-only where its fstab puts them,
    /// for its drivers and helpers (D79). The block device is made read-only in the kernel first and the journal is
    /// never replayed (`noload`): nothing reaches these partitions (the never-write list stays absolute).
    fn vendor_data(&mut self) {
        // The names Android's init tries, in its order: the bootloader's own suffix for the fstab first (Samsung
        // and newer Qualcomm phones name it `fstab.default` that way), then the hardware names.
        let hw: Vec<String> = ["ro.boot.fstab_suffix", "ro.hardware", "ro.boot.hardware.platform"]
            .iter()
            .filter_map(|p| self.props.get(p))
            .collect();
        let hw: Vec<&str> = hw.iter().map(String::as_str).collect();
        let Some(path) = vendorrc::fstab::find(&hw) else { return log("vendor data: no vendor fstab") };
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let (mut done, mut copies) = (vec![], 0);
        for e in vendorrc::fstab::vendor_data(&text) {
            let dev = format!("/dev/block/by-name/{}", e.partition);
            let r = lsys::block_read_only(&dev)
                .and_then(|()| std::fs::create_dir_all(&e.mount_point))
                .and_then(|()| lsys::mount_fs(&dev, &e.mount_point, &e.fs_type, MS_RDONLY_DATA, "noload"));
            match r {
                Ok(()) => {
                    if let Err(err) = writable_copy(&e.partition, &e.mount_point) {
                        log(&format!("vendor data: {}: no writable copy over it: {err}", e.partition));
                    } else {
                        copies += 1;
                    }
                    done.push(e.partition)
                }
                Err(err) if missing(&err) => {}
                Err(err) => log(&format!("vendor data: {} at {}: {err}", e.partition, e.mount_point)),
            }
        }
        log(&format!(
            "vendor data, read-only: {}; {copies} with a writable copy on Lumen's data over it (D114)",
            if done.is_empty() { "none".into() } else { done.join(", ") }
        ));
    }

    /// The directories Android's own init makes on `/data` for the vendor, before the vendor's `post-fs-data`.
    fn platform_data(&mut self, v: &Scripts, n: &Names) {
        let lines: Vec<Vec<String>> =
            vendorrc::PLATFORM_DATA.iter().map(|l| l.split_whitespace().map(String::from).collect()).collect();
        let tally = self.run_blocks(v, n, &[lines]);
        log(&format!("vendor /data: {tally}"));
    }

    /// One event's blocks, then the events they raised (`trigger`), then the property blocks their sets satisfy.
    fn event(&mut self, v: &Scripts, n: &Names, ev: &str, depth: usize) {
        let t = Instant::now();
        let (blocks, lumens) = self.blocks(v, |a, get| a.on_event(ev, get));
        if blocks.is_empty() && lumens == 0 {
            return;
        }
        let tally = self.run_blocks(v, n, &blocks);
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let usb = if lumens > 0 { format!(" ({lumens} USB blocks are Lumen's)") } else { String::new() };
        log(&format!("vendor on {ev}: {} blocks{usb}, {tally} ({ms:.1} ms)", blocks.len()));
        self.follow(v, n, &tally.events, depth);
        self.settle(v, n);
    }

    fn follow(&mut self, v: &Scripts, n: &Names, events: &[String], depth: usize) {
        for e in events {
            if depth < MAX_DEPTH {
                self.event(v, n, e, depth + 1);
            } else {
                log(&format!("vendor: trigger {e}: more than {MAX_DEPTH} events deep, not raised"));
            }
        }
    }

    /// Android's `queue_property_triggers`: blocks of property triggers that hold now run, and from now on each set.
    fn boot_properties(&mut self, v: &Scripts, n: &Names) {
        self.props.changed.clear(); // this pass sees every value set so far
        self.live = true;
        let (blocks, lumens) = self.blocks(v, |a, get| a.holds_at_boot(get));
        let tally = self.run_blocks(v, n, &blocks);
        log(&format!("vendor property blocks at boot: {} ({lumens} of USB, Lumen's), {tally}", blocks.len()));
        self.follow(v, n, &tally.events, 0);
        self.settle(v, n);
    }

    /// The commands of the blocks `pick` chooses, in script order, and how many were left because they belong to
    /// what Lumen does itself.
    fn blocks(
        &self,
        v: &Scripts,
        pick: impl Fn(&vendorrc::Action, &dyn Fn(&str) -> Option<String>) -> bool,
    ) -> (Vec<Vec<Vec<String>>>, usize) {
        let get = |n: &str| self.props.get(n);
        let mut lumens = 0;
        let mut out = vec![];
        for a in v.actions.iter().filter(|a| pick(a, &get)) {
            if not_ours(&a.triggers).is_some() {
                lumens += 1;
            } else {
                out.push(a.commands.clone());
            }
        }
        (out, lumens)
    }

    /// Runs block commands: setup steps ([`run`]), properties into the area, events returned. Services named by a
    /// block stay on demand (D77), but for a block the vendor's own processes triggered: there `start` and
    /// `restart` of a program on the vendor's partitions start it (D79; never one on /system, D63).
    fn run_blocks(&mut self, v: &Scripts, names: &Names, blocks: &[Vec<Vec<String>>]) -> Tally {
        let mut t = Tally::default();
        for block in blocks {
            // A daemon this block starts next to a kernel module it loads is that driver's helper (D80).
            let loads = block.iter().any(|l| l.first().is_some_and(|w| w == "insmod"));
            self.block(v, names, block, loads, &mut t);
        }
        t
    }

    fn block(&mut self, v: &Scripts, names: &Names, block: &[Vec<String>], loads: bool, t: &mut Tally) {
        for line in block {
            let step = {
                let get = |n: &str| self.props.get(n);
                vendorrc::step(line, &|s| vendorrc::props::expand(s, &get))
            };
            let mut leave = |k: String| *t.left.entry(k).or_default() += 1;
            match step {
                Err(e) => t.failed.push(e),
                Ok(Step::Setprop { name, value }) => match self.props.set(&name, &value) {
                    Ok(()) => t.applied += 1,
                    Err((_, e)) => t.failed.push(format!("setprop: {e}")),
                },
                Ok(Step::Trigger(e)) => t.events.push(e),
                Ok(Step::Service(verb @ (Verb::Start | Verb::Restart), name))
                    if self.by_vendor && v.service(&name).is_some_and(vendors) =>
                {
                    let helper = if loads { ", a driver's helper" } else { "" };
                    log(&format!("vendor: {verb:?} {name}, asked by the vendor's chain{helper}").to_lowercase());
                    if loads && !self.helpers.contains(&name) {
                        self.helpers.push(name.clone());
                    }
                    self.starts.push(name);
                    t.applied += 1;
                }
                Ok(Step::Service(verb, _)) => leave(format!("{verb:?}").to_lowercase()),
                Ok(Step::ClassStart(_)) => leave("class_start".into()),
                Ok(s) => match run(&s, names, Path::new("/")) {
                    Ok(Done::Applied) => t.applied += 1,
                    Ok(Done::Missing) => t.missing += 1,
                    Ok(Done::Left(k)) => leave(k),
                    Err(e) => t.failed.push(format!("{}: {e}", line.join(" "))),
                },
            }
        }
    }

    /// Service `name`, running as `pid`, is a driver helper that has not reported yet (D80).
    pub fn helper_pending(&self, name: &str, pid: i32) -> bool {
        self.helpers.iter().any(|h| h == name) && !self.reported.contains(&pid)
    }

    /// Runs the property blocks each set since the last call satisfies, in order, until none is left.
    fn settle(&mut self, v: &Scripts, n: &Names) {
        if !self.live {
            self.props.changed.clear();
            return;
        }
        let mut chain = 0;
        while let Some((name, value)) = self.props.changed.pop_front() {
            chain += 1;
            if chain > MAX_CHAIN {
                log(&format!(
                    "vendor: more than {MAX_CHAIN} property sets in a chain (a loop in the scripts?); rest dropped"
                ));
                self.props.changed.clear();
                return;
            }
            let (blocks, _) = self.blocks(v, |a, get| a.on_set(&name, &value, get));
            if blocks.is_empty() {
                continue;
            }
            let t = Instant::now();
            let tally = self.run_blocks(v, n, &blocks);
            let ms = t.elapsed().as_secs_f64() * 1e3;
            log(&format!("vendor on {name}={value}: {} blocks, {tally} ({ms:.1} ms)", blocks.len()));
            self.follow(v, n, &tally.events, 0);
        }
    }

    /// The vendor services of `class` that are not disabled, for the supervisor to start.
    fn class_start(&mut self, v: &Scripts, class: &str) {
        let names: Vec<String> = v
            .services
            .iter()
            .filter(|s| !s.disabled && s.classes.iter().any(|c| c == class))
            .map(|s| s.name.clone())
            .collect();
        log(&format!("vendor class {class}: {}", if names.is_empty() { "none".into() } else { names.join(", ") }));
        self.starts.extend(names);
    }
}

/// The boot event at which Android mounts the vendor's partitions (`mount_all`).
const FS: &str = "fs";
/// Read-only, no set-uid, no devices, no programs.
const MS_RDONLY_DATA: u64 = 1 | 2 | 4 | 8;

/// A program on the vendor's own partitions (never Android's /system, D63).
/// Where the writable copies of the vendor's data partitions keep what is written (D114): root's alone.
const COPIES: &str = "/data/lumen/vendor-data";
/// Lumen's data, which must be open (mounted) for a copy to be kept.
const DATA: &str = "/data";

/// Lays a writable copy over the read-only partition mounted at `point` (D114): an overlay whose lower layer is
/// the partition and whose upper layer is a directory on Lumen's encrypted data. The vendor's daemons that save
/// state there (calibration, what the gauge learned about the battery) read the real files and write to the
/// copy; nothing reaches the partition, whose block device is read-only in the kernel besides.
fn writable_copy(partition: &str, point: &str) -> std::io::Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // Not while data is closed: what is written would land in memory and be gone at the next start.
    if std::fs::metadata(DATA)?.dev() == std::fs::metadata("/")?.dev() {
        return Err(std::io::Error::other("Lumen's data is not open"));
    }
    // The partition's name comes from the vendor's fstab: one path part, nothing else.
    if partition.is_empty() || partition.contains(['/', ',', ':', '\\']) || partition.starts_with('.') {
        return Err(std::io::Error::other("not a partition's name"));
    }
    let (upper, work) = (format!("{COPIES}/{partition}/upper"), format!("{COPIES}/{partition}/work"));
    std::fs::create_dir_all(&upper)?;
    std::fs::create_dir_all(&work)?;
    std::fs::set_permissions(COPIES, std::fs::Permissions::from_mode(0o700))?;
    // The top directory of the copy is the upper layer's: owner and mode as the partition's own.
    let top = std::fs::metadata(point)?;
    std::os::unix::fs::chown(&upper, Some(top.uid()), Some(top.gid()))?;
    std::fs::set_permissions(&upper, std::fs::Permissions::from_mode(top.mode() & 0o7777))?;
    let layers = format!("lowerdir={point},upperdir={upper},workdir={work}");
    lsys::mount_fs("overlay", point, "overlay", MS_COPY, &layers)
}

/// nosuid, nodev, noexec: a copy holds data only.
const MS_COPY: u64 = 2 | 4 | 8;

fn vendors(s: &vendorrc::Service) -> bool {
    s.argv.first().is_some_and(|p| vendors_program(p))
}

/// Whether the program at `path` is on the vendor's partitions (never one on /system, D63).
pub fn vendors_program(path: &str) -> bool {
    VENDOR_PROGRAMS.iter().any(|d| path.starts_with(d) && !path.contains("/../"))
}

const VENDOR_PROGRAMS: [&str; 2] = ["/vendor/", "/odm/"];

/// The check made right before a maker's program is started (D63): where its path really leads (links
/// followed) is a file on the maker's own partitions, and one the kernel runs itself, not a script that would
/// need a shell. Stops: a script entry or a link on the maker's partition that leads to an Android program.
pub fn real_program(path: &str) -> Result<(), String> {
    let roots: Vec<std::path::PathBuf> = VENDOR_PROGRAMS.iter().filter_map(|d| std::fs::canonicalize(d).ok()).collect();
    real_program_under(Path::new(path), &roots)
}

fn real_program_under(path: &Path, roots: &[std::path::PathBuf]) -> Result<(), String> {
    let real = std::fs::canonicalize(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !roots.iter().any(|r| real.starts_with(r)) {
        return Err(format!(
            "{} leads to {}, not on the maker's partitions: not started",
            path.display(),
            real.display()
        ));
    }
    if !vendorrc::elf::is_program(&real) {
        return Err(format!("{} is not a program the kernel runs itself (a script?): not started", real.display()));
    }
    Ok(())
}

/// Paths of the USB gadget: Lumen configures USB device mode itself.
const USB_GADGET: [&str; 2] = ["/config/usb_gadget", "/sys/class/android_usb"];

/// Why a block is not run at all: its triggers belong to something Lumen does itself.
pub fn not_ours(triggers: &[String]) -> Option<&'static str> {
    // `sys.usb.config` / `sys.usb.configfs` are how Android's framework drives USB device mode.
    triggers.iter().any(|t| t.starts_with("property:sys.usb.")).then_some("USB device mode is Lumen's")
}

/// How a step went.
#[derive(Debug, PartialEq, Eq)]
pub enum Done {
    Applied,
    /// The path is not there: scripts name the nodes of every board variant (quiet, as Android's init).
    Missing,
    /// Lumen's own, or Android-only: what it was.
    Left(String),
}

fn missing(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

fn gadget(path: &str) -> bool {
    USB_GADGET.iter().any(|g| path == *g || path.strip_prefix(g).is_some_and(|r| r.starts_with('/')))
}

/// Runs one filesystem or module step under `root` ("/" on the phone). Steps that are not of that kind are an
/// error here (the supervisor takes them first).
pub fn run(step: &Step, names: &Names, root: &Path) -> Result<Done, String> {
    let at = |p: &str| root.join(p.trim_start_matches('/'));
    let id = |n: &str| names.id(n).ok_or_else(|| format!("unknown user or group {n}"));
    let path_of = |s: &Step| -> Option<String> {
        match s {
            Step::Write { path, .. }
            | Step::Mkdir { path, .. }
            | Step::Chown { path, .. }
            | Step::Chmod { path, .. }
            | Step::Rm(path)
            | Step::Rmdir(path) => Some(path.clone()),
            Step::Symlink { link, .. } => Some(link.clone()),
            Step::Copy { to, .. } => Some(to.clone()),
            _ => None,
        }
    };
    if let Some(p) = path_of(step)
        && gadget(&p)
    {
        return Ok(Done::Left("USB gadget (Lumen's)".into()));
    }
    let r: io::Result<()> = match step {
        Step::Write { path, value } => write(&at(path), value.as_bytes()),
        Step::Mkdir { path, mode, user, group } => {
            let uid = user.as_deref().map(id).transpose()?;
            let gid = group.as_deref().map(id).transpose()?;
            let p = at(path);
            match std::fs::create_dir(&p) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
                Err(e) => Err(e),
            }
            // As Android's init: a folder that exists gets the mode and owner too.
            .and_then(|_| lsys::set_owner_mode(&p.to_string_lossy(), uid, gid, Some(*mode), &[lsys::S_IFDIR]))
        }
        Step::Chown { user, group, path } => {
            let uid = id(user)?;
            let gid = group.as_deref().map(id).transpose()?;
            lsys::set_owner_mode(&at(path).to_string_lossy(), Some(uid), gid, None, &[])
        }
        Step::Chmod { mode, path } => lsys::set_owner_mode(&at(path).to_string_lossy(), None, None, Some(*mode), &[]),
        Step::Symlink { target, link } => match std::os::unix::fs::symlink(target, at(link)) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            r => r,
        },
        Step::Rm(p) => std::fs::remove_file(at(p)),
        Step::Rmdir(p) => std::fs::remove_dir(at(p)),
        // The source: a plain file of a setting's size, never a link, a pipe or a device (it may sit where a
        // maker's program can write).
        Step::Copy { from, to } => lsys::read_plain(&at(from), COPY_MOST).and_then(|b| write(&at(to), &b)),
        Step::Insmod { force, path, params } => {
            lsys::load_module_with(&at(path).to_string_lossy(), params, *force).map(|_| ())
        }
        Step::NotOurs(what) => return Ok(Done::Left(what.clone())),
        other => return Err(format!("{other:?}: not a setup step")),
    };
    match r {
        Ok(()) => Ok(Done::Applied),
        Err(e) if missing(&e) => Ok(Done::Missing),
        Err(e) => Err(e.to_string()),
    }
}

/// The largest file a `copy` step takes (the scripts copy settings and calibration files).
const COPY_MOST: u64 = 16 << 20;

/// As Android's `write`: never through a last symlink, created 0600 if absent, truncated. And never a pipe
/// or socket: the target may sit where a maker's program can write, and opening a pipe nobody reads would
/// hold init for good. So the open does not wait, the kind is checked, then writes work as usual.
fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    const O_NONBLOCK: i32 = 0o4000;
    const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") { 0o100_000 } else { 0o400_000 };
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)?;
    let kind = f.metadata()?.file_type();
    if kind.is_fifo() || kind.is_socket() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a pipe, not a file"));
    }
    lsys::set_blocking(&f)?;
    f.write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(line: &str) -> Step {
        vendorrc::step(&vendorrc::script::words(line), &|s| Some(s.to_string())).expect("a step")
    }

    #[test]
    fn only_real_programs_on_the_makers_partitions() {
        let dir = std::env::temp_dir().join(format!("lumen-realprog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let (vendor, system) = (dir.join("vendor/bin"), dir.join("system/bin"));
        std::fs::create_dir_all(&vendor).expect("tmp");
        std::fs::create_dir_all(&system).expect("tmp");
        std::fs::write(vendor.join("hal"), b"\x7fELF rest").expect("write");
        std::fs::write(vendor.join("script"), b"#!/vendor/bin/sh\n").expect("write");
        std::fs::write(system.join("sh"), b"\x7fELF rest").expect("write");
        std::os::unix::fs::symlink(system.join("sh"), vendor.join("link")).expect("link");
        std::os::unix::fs::symlink(vendor.join("hal"), vendor.join("alias")).expect("link");
        let roots = [std::fs::canonicalize(dir.join("vendor")).expect("root")];
        assert!(real_program_under(&vendor.join("hal"), &roots).is_ok());
        assert!(real_program_under(&vendor.join("alias"), &roots).is_ok());
        for bad in ["script", "link", "missing", "../../system/bin/sh"] {
            assert!(real_program_under(&vendor.join(bad), &roots).is_err(), "{bad}");
        }
        assert!(real_program_under(&vendor.join("hal"), &[]).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_pipe_in_a_steps_place_does_not_hold_init() {
        let dir = std::env::temp_dir().join(format!("lumen-pipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp");
        let pipe = dir.join("pipe");
        lsys::make_node(&pipe.to_string_lossy(), lsys::S_IFIFO, 0o600, 0, 0).expect("pipe");
        // Nobody reads it: an open that waited would never come back.
        assert!(write(&pipe, b"1").is_err());
        // Somebody reads it: still not a file.
        let reader = std::fs::OpenOptions::new().read(true).write(true).open(&pipe).expect("reader");
        assert!(write(&pipe, b"1").is_err());
        drop(reader);
        let names = Names::android();
        let copy = Step::Copy { from: "/pipe".into(), to: "/out".into() };
        assert!(run(&copy, &names, &dir).is_err());
        assert!(!dir.join("out").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn setup_steps_in_a_tree() {
        let dir = std::env::temp_dir().join(format!("lumen-vendorboot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sys")).expect("tmp");
        let names = Names::android();
        let me = |l: &str| run(&step(l), &names, &dir);
        assert_eq!(me("mkdir /data 0750"), Ok(Done::Applied));
        assert_eq!(me("mkdir /data 0700"), Ok(Done::Applied), "exists: mode set again");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(dir.join("data")).expect("dir").permissions().mode() & 0o7777, 0o700);
        assert_eq!(me("write /sys/x \"0 0 5 0\""), Ok(Done::Applied));
        assert_eq!(std::fs::read_to_string(dir.join("sys/x")).expect("x"), "0 0 5 0");
        assert_eq!(me("write /nope/x 1"), Ok(Done::Missing));
        assert_eq!(me("chmod 0640 /sys/x"), Ok(Done::Applied));
        assert_eq!(me("chmod 0640 /sys/none"), Ok(Done::Missing));
        assert_eq!(me("symlink /sys/x /l"), Ok(Done::Applied));
        assert_eq!(me("symlink /sys/x /l"), Ok(Done::Applied), "an existing link is fine");
        assert!(me("write /l 2").is_err(), "never written through a symlink");
        assert_eq!(me("copy /sys/x /data/y"), Ok(Done::Applied));
        assert_eq!(std::fs::read(dir.join("data/y")).expect("y"), b"0 0 5 0");
        assert_eq!(me("rm /data/y"), Ok(Done::Applied));
        assert!(me("chown nosuchuser /sys/x").is_err());
        assert_eq!(me("write /config/usb_gadget/g1/UDC \"\""), Ok(Done::Left("USB gadget (Lumen's)".into())));
        assert_eq!(me("write /config/usb_gadgetx 1"), Ok(Done::Missing), "only the gadget tree itself");
        assert_eq!(me("restorecon /data"), Ok(Done::Left("restorecon".into())));
        assert!(me("setprop a b").is_err(), "not a setup step");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D80: a daemon started next to a module load is its driver's helper until it sets a property.
    #[test]
    fn no_writable_copy_without_open_data_or_for_a_name_that_is_a_path() {
        // On the build machine Lumen's data is not a mount of its own (or absent): refused before anything is made.
        for name in ["nvdata", "../x", "a/b", "", ".hidden", "a,upperdir=/"] {
            assert!(writable_copy(name, "/nonexistent-lumen-test").is_err(), "{name}");
        }
        assert!(!std::path::Path::new(COPIES).exists());
    }

    #[test]
    fn driver_helpers_from_the_blocks() {
        let mut scripts = Scripts::default();
        scripts.parse(
            "/vendor/etc/init/x.rc",
            "service helper /vendor/bin/helper\n    class main\nservice other /vendor/bin/other\n    class main\n",
        );
        let w = |l: &str| vendorrc::script::words(l);
        let blocks = vec![vec![w("insmod /nonexistent/lumen-test.ko"), w("start helper")], vec![w("start other")]];
        let mut b = VendorBoot::new();
        b.by_vendor = true;
        b.run_blocks(&scripts, &Names::android(), &blocks);
        assert_eq!(b.starts, ["helper", "other"]);
        assert!(b.helper_pending("helper", 40));
        assert!(!b.helper_pending("other", 41), "no module loaded in its block");
        b.reported.push(40);
        assert!(!b.helper_pending("helper", 40), "reported");
        assert!(b.helper_pending("helper", 42), "a new run reports again");
    }

    #[test]
    fn usb_blocks_are_lumens() {
        let t = |v: &[&str]| not_ours(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert!(t(&["property:sys.usb.config=mtp", "property:sys.usb.configfs=1"]).is_some());
        assert!(t(&["boot"]).is_none() && t(&["property:vendor.usb.x=1"]).is_none());
    }
}
