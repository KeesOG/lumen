//! Android init's script language, the parts a vendor's HAL services need: `service` blocks and their options,
//! `on` blocks (their triggers and steps: `action.rs`; init runs them, D77), `import` with `${prop}`.
//! Lines continue with a trailing `\`; `#` starts a comment where a word would start.
use crate::{Names, elf, props};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

/// Where the vendor's scripts are: every `*.rc` of each, by name, as init reads them.
pub const DIRS: [&str; 2] = ["/vendor/etc/init", "/odm/etc/init"];

/// Every directory of vendor init scripts: [`DIRS`], then `/apex/<name>/etc` of each active vendor APEX (as
/// Android's init reads them once apexd has activated them).
pub fn dirs() -> Vec<PathBuf> {
    DIRS.iter().map(PathBuf::from).chain(apex::vendor_active().into_iter().map(|n| apex_etc(&n))).collect()
}

fn apex_etc(name: &str) -> PathBuf {
    PathBuf::from(format!("/apex/{name}/etc"))
}

/// The boot events Android's init raises in a normal boot, in order (`late-init` raises the ones after it); Lumen
/// raises them too (D77). A charging boot raises `early-init`, `init`, then [`CHARGER`].
pub const BOOT_EVENTS: [&str; 10] =
    ["early-init", "init", "late-init", "early-fs", "fs", "post-fs", "late-fs", "post-fs-data", "early-boot", "boot"];
/// What Android's own init makes on `/data` for the vendor at `post-fs-data`, before the vendor's blocks for that
/// event run (they make their directories inside these). Lumen does it too (D77), as script lines.
pub const PLATFORM_DATA: [&str; 6] = [
    "mkdir /data/vendor 0771 root root",
    "mkdir /data/vendor_ce 0771 root root",
    "mkdir /data/vendor_de 0771 root root",
    "mkdir /data/vendor/hardware 0771 root root",
    "mkdir /data/vendor/tombstones 0771 root root",
    "mkdir /data/vendor/tombstones/wifi 0771 wifi wifi",
];
/// The event Android's init raises once `/data` is mounted.
pub const POST_FS_DATA: &str = "post-fs-data";
/// The event of a boot for charging (Android's charger mode), after `early-init` and `init`.
pub const CHARGER: &str = "charger";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Service {
    pub name: String,
    pub argv: Vec<String>,
    pub user: Option<String>,
    /// The first is the primary group, the rest supplementary.
    pub groups: Vec<String>,
    /// As the script writes them (`SYS_NICE`).
    pub capabilities: Vec<String>,
    pub classes: Vec<String>,
    pub oneshot: bool,
    pub disabled: bool,
    /// From `interface` lines: HIDL `pkg@M.m::IFoo/instance`, AIDL `pkg.IFoo/instance`.
    pub interfaces: Vec<String>,
    /// For HAL binaries without `interface` lines: the HIDL interfaces the binary registers (`pkg@M.m::IFoo`),
    /// from its imports ([`elf::registrations`]).
    pub registers: Vec<String>,
    /// From `socket` lines: Unix sockets init makes for it under [`SOCKET_DIR`] before each start.
    pub sockets: Vec<Socket>,
    /// From a `seclabel` line: the SELinux context it runs in, instead of the policy's transition for its program.
    pub seclabel: Option<String>,
    /// From `priority`: its nice value.
    pub priority: Option<i32>,
    /// From `ioprio <rt|be|idle> <0-7>`: the kernel's I/O class (1, 2, 3) and level.
    pub ioprio: Option<(u8, u8)>,
    /// From `writepid`: files (a control group's `tasks`) init writes the service's pid to at each start.
    pub writepid: Vec<String>,
    /// From `rlimit <resource> <soft> <hard>`: the kernel's resource number and the two limits.
    pub rlimits: Vec<(u32, u64, u64)>,
    pub file: String,
}

/// An `rlimit` line's resource: Android's names (with or without `RLIMIT_`, any case) or the kernel's number.
fn rlimit_resource(w: &str) -> Option<u32> {
    const NAMES: [&str; 16] = [
        "cpu",
        "fsize",
        "data",
        "stack",
        "core",
        "rss",
        "nproc",
        "nofile",
        "memlock",
        "as",
        "locks",
        "sigpending",
        "msgqueue",
        "nice",
        "rtprio",
        "rttime",
    ];
    let w = w.to_ascii_lowercase();
    let w = w.strip_prefix("rlimit_").unwrap_or(&w);
    w.parse()
        .ok()
        .filter(|n| *n < 16)
        .or_else(|| NAMES.iter().position(|n| *n == w).and_then(|i| u32::try_from(i).ok()))
}

/// An `rlimit` line's value: a number, or `unlimited` (also written -1).
fn rlimit_value(w: &str) -> Option<u64> {
    if matches!(w, "unlimited" | "-1") { Some(u64::MAX) } else { w.parse().ok() }
}

/// Where init makes services' sockets (Android's `/dev/socket`).
pub const SOCKET_DIR: &str = "/dev/socket";

/// `socket <name> <stream|dgram|seqpacket> <mode> [<user> [<group> [<label>]]]`: made at `/dev/socket/<name>`,
/// handed to the program open, its number in the environment as `ANDROID_SOCKET_<name>` (bionic's contract).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Socket {
    pub name: String,
    /// The kernel's socket type: 1 stream, 2 dgram, 5 seqpacket.
    pub kind: i32,
    pub mode: u32,
    pub user: Option<String>,
    pub group: Option<String>,
}

impl Socket {
    /// From a `socket` line's words after `socket`; None for a malformed line (vendor bytes: never a panic).
    fn parse(w: &[String]) -> Option<Socket> {
        let (name, rest) = w.split_first()?;
        let (kind, rest) = rest.split_first()?;
        let (mode, rest) = rest.split_first()?;
        let kind = match kind.split('+').next()? {
            "stream" => 1,
            "dgram" => 2,
            "seqpacket" => 5,
            _ => return None,
        };
        // A name is one path component.
        if name.is_empty() || name.contains('/') || name == "." || name == ".." {
            return None;
        }
        Some(Socket {
            name: name.clone(),
            kind,
            mode: u32::from_str_radix(mode, 8).ok().filter(|m| *m <= 0o777)?,
            user: rest.first().cloned(),
            group: rest.get(1).cloned(),
        })
    }

    /// Makes it (replacing an old one): bound, owned and moded as the script says.
    pub fn make(&self, names: &Names) -> Result<std::os::fd::OwnedFd, String> {
        let id = |n: &Option<String>| match n {
            None => Ok(None),
            Some(n) => names.id(n).map(Some).ok_or_else(|| format!("socket {}: unknown user or group {n}", self.name)),
        };
        let (uid, gid) = (id(&self.user)?, id(&self.group)?);
        let path = Path::new(SOCKET_DIR).join(&self.name);
        let _ = std::fs::remove_file(&path);
        let fd = lsys::unix_socket(self.kind, &path).map_err(|e| format!("socket {}: {e}", path.display()))?;
        lsys::set_owner_mode(&path.to_string_lossy(), uid, gid, Some(self.mode), &[lsys::S_IFSOCK])
            .map_err(|e| format!("socket {}: {e}", path.display()))?;
        Ok(fd)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Action {
    pub triggers: Vec<String>,
    pub commands: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scripts {
    pub services: Vec<Service>,
    pub actions: Vec<Action>,
    /// `import` arguments seen, unexpanded.
    pub imports: Vec<String>,
}

/// A line's words as init splits them: whitespace between words, `"…"` keeps spaces (quotes dropped), `\x`
/// escapes (`\n`, `\t`, `\r` are control characters), `#` at a word start ends the line.
pub fn words(line: &str) -> Vec<String> {
    let mut out = vec![];
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                word.get_or_insert_default();
            }
            '\\' => {
                let Some(n) = chars.next() else { break };
                let n = match n {
                    'n' => '\n',
                    't' => '\t',
                    'r' => '\r',
                    o => o,
                };
                word.get_or_insert_default().push(n);
            }
            '#' if word.is_none() && !quoted => break,
            c if c.is_whitespace() && !quoted => out.extend(word.take()),
            c => word.get_or_insert_default().push(c),
        }
    }
    out.extend(word);
    out
}

/// Whether `line` ends inside a `"…"` (by the rules of [`words`]): the text goes on in the next line.
fn quote_open(line: &str) -> bool {
    let (mut quoted, mut in_word) = (false, false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => (quoted, in_word) = (!quoted, true),
            '\\' => {
                if chars.next().is_none() {
                    break;
                }
                in_word = true;
            }
            '#' if !in_word && !quoted => break,
            c if c.is_whitespace() && !quoted => in_word = false,
            _ => in_word = true,
        }
    }
    quoted
}

/// A script's lines as init reads them: a line ending in `\` goes on in the next (joined by a space), and so
/// does one that ends inside quotes (the line break stays in the word). An unclosed quote takes the rest of the
/// file, as it does for Android's init.
fn logical_lines(text: &str) -> Vec<String> {
    let mut out = vec![];
    let mut pending = String::new();
    for raw in text.lines() {
        if let Some(head) = raw.trim_end().strip_suffix('\\').filter(|h| !quote_open(&format!("{pending}{h}"))) {
            pending.push_str(head);
            pending.push(' ');
            continue;
        }
        pending.push_str(raw);
        if quote_open(&pending) {
            pending.push('\n');
            continue;
        }
        out.push(std::mem::take(&mut pending));
    }
    if !pending.is_empty() {
        out.push(pending);
    }
    out
}

/// What the next option line belongs to.
enum Section {
    None,
    Service(usize),
    Action(usize),
}

impl Scripts {
    /// Add one script.
    pub fn parse(&mut self, file: &str, text: &str) {
        let mut section = Section::None;
        for line in logical_lines(text) {
            let w = words(&line);
            match w.as_slice() {
                [] => continue,
                [first, name, argv @ ..] if first == "service" && !argv.is_empty() => {
                    section = Section::Service(self.services.len());
                    self.services.push(Service {
                        name: name.clone(),
                        argv: argv.to_vec(),
                        file: file.to_string(),
                        ..Service::default()
                    });
                }
                [first, triggers @ ..] if first == "on" && !triggers.is_empty() => {
                    let triggers = triggers.iter().filter(|t| *t != "&&").cloned().collect();
                    section = Section::Action(self.actions.len());
                    self.actions.push(Action { triggers, commands: vec![] });
                }
                [first, path] if first == "import" => {
                    self.imports.push(path.clone());
                    section = Section::None;
                }
                _ => match section {
                    Section::Action(a) => {
                        if let Some(action) = self.actions.get_mut(a) {
                            action.commands.push(w);
                        }
                    }
                    Section::Service(s) => {
                        if let Some(service) = self.services.get_mut(s) {
                            option(service, &w);
                        }
                    }
                    Section::None => {}
                },
            }
        }
    }

    /// The scripts init reads for the vendor: each of `dirs` (files by name), then
    /// `<dirs[0]>/hw/init.<hardware>.rc`; a file's imports are read right after it, each file once. `prop` expands
    /// `${…}`.
    pub fn load(dirs: &[&Path], hardware: Option<&str>, prop: &dyn Fn(&str) -> Option<String>) -> Scripts {
        Scripts::load_in(Path::new("/"), dirs, hardware, prop)
    }

    /// As [`Scripts::load`] with the phone's partitions under `root` (`/` on the phone): `dirs` are already
    /// there, an `import` names a path on the phone and is read under `root`.
    pub fn load_in(
        root: &Path,
        dirs: &[&Path],
        hardware: Option<&str>,
        prop: &dyn Fn(&str) -> Option<String>,
    ) -> Scripts {
        let mut queue: VecDeque<PathBuf> = VecDeque::new();
        for d in dirs {
            let mut v: Vec<PathBuf> = std::fs::read_dir(d)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "rc"))
                .collect();
            v.sort();
            queue.extend(v);
        }
        if let (Some(h), Some(d)) = (hardware, dirs.first()) {
            queue.push_back(d.join("hw").join(format!("init.{h}.rc")));
        }
        let mut s = Scripts::default();
        let mut read: Vec<PathBuf> = vec![];
        while let Some(f) = queue.pop_front() {
            if read.contains(&f) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&f) else { continue };
            read.push(f.clone());
            let seen = s.imports.len();
            s.parse(&f.to_string_lossy(), &text);
            let imports: Vec<PathBuf> = s
                .imports
                .get(seen..)
                .unwrap_or_default()
                .iter()
                .filter_map(|i| props::expand(i, prop))
                .map(|i| root.join(i.trim_start_matches('/')))
                .collect();
            for p in imports.into_iter().rev() {
                queue.push_front(p);
            }
        }
        s
    }

    /// This phone's vendor scripts, with the registrations of their HAL binaries noted.
    pub fn vendor() -> Scripts {
        let dirs = dirs();
        let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
        let mut s = Scripts::load(&dirs, props::prop("ro.hardware").as_deref(), &props::prop);
        s.note_registrations(Path::new("/"));
        s
    }

    /// Fill [`Service::registers`] for HAL binaries (`/bin/hw/`) that have no `interface` lines, reading each
    /// binary's import names under `root` (in parallel: at boot each costs a cold open, not its bytes).
    pub fn note_registrations(&mut self, root: &Path) {
        let found: Vec<(usize, Vec<String>)> = std::thread::scope(|sc| {
            let jobs: Vec<_> = self
                .services
                .iter()
                .enumerate()
                .filter(|(_, s)| s.interfaces.is_empty())
                .filter_map(|(i, s)| {
                    let bin = s.argv.first().filter(|a| a.contains("/bin/hw/"))?;
                    let path = root.join(bin.trim_start_matches('/'));
                    Some(sc.spawn(move || (i, elf::dynamic_strings(&path).map(|d| elf::registrations(&d)))))
                })
                .collect();
            jobs.into_iter().filter_map(|j| j.join().ok()).filter_map(|(i, r)| Some((i, r?))).collect()
        });
        for (i, r) in found {
            if let Some(service) = self.services.get_mut(i) {
                service.registers = r;
            }
        }
    }

    /// The `chown <user> [<group>] <path>` and `chmod <mode> <path>` lines of the boot-event blocks, in the order
    /// init runs them (event, then script order): the probe tool's view (init runs whole blocks, D77).
    pub fn ownership(&self) -> Vec<Vec<String>> {
        BOOT_EVENTS
            .iter()
            .flat_map(|ev| self.actions.iter().filter(move |a| a.triggers == [*ev]))
            .flat_map(|a| &a.commands)
            .filter(|c| match c.first().map(String::as_str) {
                Some("chown") => matches!(c.len(), 3 | 4),
                Some("chmod") => c.len() == 3,
                _ => false,
            })
            .cloned()
            .collect()
    }

    pub fn service(&self, name: &str) -> Option<&Service> {
        self.services.iter().find(|s| s.name == name)
    }

    /// The service whose program has file name `program` (`/vendor/bin/<program>`), not disabled: the vendor's own
    /// half of a kernel driver that waits for it (D68).
    pub fn running_program(&self, program: &str) -> Option<&Service> {
        self.services.iter().find(|s| {
            !s.disabled && s.argv.first().and_then(|p| std::path::Path::new(p).file_name()) == Some(program.as_ref())
        })
    }

    /// The service that serves `wanted` as a service manager names it when a client asks for a HAL that is not
    /// running: HIDL `pkg@M.m::IFoo/instance`, AIDL `aidl/pkg.IFoo/instance`.
    pub fn serving(&self, wanted: &str) -> Option<&Service> {
        self.services.iter().find(|s| s.serves(wanted))
    }
}

/// One option line of a service.
fn option(s: &mut Service, w: &[String]) {
    let Some((name, args)) = w.split_first() else { return };
    match (name.as_str(), args) {
        ("user", [u]) => s.user = Some(u.clone()),
        ("group", g) => s.groups = g.to_vec(),
        ("capabilities", c) => s.capabilities = c.to_vec(),
        ("class", c) => s.classes = c.to_vec(),
        ("oneshot", []) => s.oneshot = true,
        ("disabled", []) => s.disabled = true,
        ("interface", [kind, name]) if kind == "aidl" => s.interfaces.push(name.clone()),
        ("interface", [fq, instance]) => s.interfaces.push(format!("{fq}/{instance}")),
        ("socket", w) => s.sockets.extend(Socket::parse(w)),
        ("seclabel", [l]) => s.seclabel = Some(l.clone()),
        // As Android's init reads them; a line it would refuse is left out.
        ("priority", [n]) => s.priority = n.parse().ok().filter(|n| (-20..=19).contains(n)),
        ("ioprio", [class, level]) => {
            let class = match class.as_str() {
                "rt" => Some(1),
                "be" => Some(2),
                "idle" => Some(3),
                _ => None,
            };
            s.ioprio = class.zip(level.parse().ok().filter(|l| *l <= 7));
        }
        ("writepid", files) => s.writepid.extend(files.iter().cloned()),
        ("rlimit", [r, soft, hard]) => {
            if let (Some(r), Some(soft), Some(hard)) = (rlimit_resource(r), rlimit_value(soft), rlimit_value(hard)) {
                s.rlimits.push((r, soft, hard));
            }
        }
        _ => {}
    }
}

/// `pkg@M.m::IFoo` → (package, M, m, IFoo).
fn hidl_parts(fq: &str) -> Option<(&str, u32, u32, &str)> {
    let (pkg, rest) = fq.split_once('@')?;
    let (v, iface) = rest.split_once("::")?;
    let (a, b) = v.split_once('.')?;
    Some((pkg, a.parse().ok()?, b.parse().ok()?, iface))
}

impl Service {
    /// Whether it serves `wanted` (see [`Scripts::serving`]). A binary that registers `@M.n` serves clients of
    /// `@M.k`, k ≤ n (it registers its whole chain); which instance it registers its imports do not say.
    pub fn serves(&self, wanted: &str) -> bool {
        let want = wanted.strip_prefix("aidl/").unwrap_or(wanted);
        if self.interfaces.iter().any(|i| i == want) {
            return true;
        }
        let fq = want.split('/').next().unwrap_or(want);
        let Some((pkg, major, minor, iface)) = hidl_parts(fq) else { return false };
        self.registers
            .iter()
            .filter_map(|r| hidl_parts(r))
            .any(|(p, a, b, i)| p == pkg && i == iface && a == major && b >= minor)
    }

    /// Whether it serves anything of HAL package `pkg`: by `interface` lines or registrations, else by the
    /// naming of HAL binaries (`<pkg>@<version>-service…`).
    pub fn serves_package(&self, pkg: &str) -> bool {
        let of = |s: &str| {
            let head = s.split('/').next().unwrap_or(s);
            match head.split_once('@') {
                Some((p, _)) => p == pkg,
                None => head.rsplit_once('.').is_some_and(|(p, _)| p == pkg),
            }
        };
        if !self.interfaces.is_empty() || !self.registers.is_empty() {
            return self.interfaces.iter().chain(&self.registers).any(|s| of(s));
        }
        let bin = self.argv.first().and_then(|a| a.rsplit('/').next()).unwrap_or("");
        bin.contains("-service") && bin.contains('@') && of(bin)
    }

    /// The command that starts it as init would: its argv from `/`, stdin closed, as its user, groups and
    /// capabilities. An unknown name is an error (never silently root).
    pub fn command(&self, names: &Names) -> Result<std::process::Command, String> {
        self.command_within(names, None)
    }

    /// As [`Service::command`]; `policy` is the most capabilities the vendor's policy lets the service use
    /// (`Rules::capabilities_of`): a service that starts as root with no `capabilities` line keeps only those
    /// in its bounding set, so not even as root can it gain another (D116).
    pub fn command_within(&self, names: &Names, policy: Option<u64>) -> Result<std::process::Command, String> {
        use std::os::unix::process::CommandExt;
        let id = |n: &str| names.id(n).ok_or_else(|| format!("service {}: unknown user or group {n}", self.name));
        let uid = self.user.as_deref().map_or(Ok(0), id)?;
        let gid = self.groups.first().map_or(Ok(uid), |g| id(g))?;
        let extra = self.groups.iter().skip(1).map(|g| id(g)).collect::<Result<Vec<u32>, _>>()?;
        let mut caps = 0u64;
        for c in &self.capabilities {
            let n = crate::capability(c).ok_or_else(|| format!("service {}: unknown capability {c}", self.name))?;
            caps |= 1 << n;
        }
        let (bin, args) = self.argv.split_first().ok_or_else(|| format!("service {}: no program", self.name))?;
        let mut cmd = std::process::Command::new(bin);
        cmd.args(args).current_dir("/").stdin(std::process::Stdio::null());
        let mut socks = Vec::new();
        for s in &self.sockets {
            let fd = s.make(names)?;
            cmd.env(format!("ANDROID_SOCKET_{}", s.name), std::os::fd::AsRawFd::as_raw_fd(&fd).to_string());
            socks.push(fd);
        }
        // `writepid`: the files are opened here; the child writes its own pid into each before it is its
        // program, so every thread the program makes is in the group (as Android's init does it). A file that
        // is not there is left out, as init does: scripts name the groups of every board.
        // The paths are the script's and may lie where a maker's program can write: opened without waiting
        // (a pipe put there would hold init for ever at this open), and only a plain file is kept.
        let pidfiles: Vec<std::fs::File> = self.writepid.iter().filter_map(|f| pid_file(f)).collect();
        let (nice, ioprio, rlimits) = (self.priority, self.ioprio, self.rlimits.clone());
        // Read before the fork: what the program's own file grants is the most the service can ever hold.
        let within = self.argv.first().map(|p| lsys::file_capabilities(p));
        // SAFETY: only system calls between fork and exec (the pid is written from a buffer on the stack);
        // `extra`, `socks`, `pidfiles` and `rlimits` were built before. The sockets live in the closure, so as
        // long as the command: the parent's copies close when it is dropped after the start.
        unsafe {
            cmd.pre_exec(move || {
                for fd in &socks {
                    lsys::keep_on_exec(std::os::fd::AsRawFd::as_raw_fd(fd))?;
                }
                // Its pid in digits, on the stack (nothing allocates after fork).
                const TENS: [u32; 10] =
                    [1_000_000_000, 100_000_000, 10_000_000, 1_000_000, 100_000, 10_000, 1000, 100, 10, 1];
                let (pid, mut digits) = (std::process::id(), [b'0'; 10]);
                for (d, ten) in digits.iter_mut().zip(TENS) {
                    *d = b'0'.wrapping_add(pid.checked_div(ten).and_then(|q| q.checked_rem(10)).unwrap_or(0) as u8);
                }
                let first = digits.iter().position(|d| *d != b'0').unwrap_or(9);
                let digits = digits.get(first..).unwrap_or(&[]);
                for f in &pidfiles {
                    // A group that refuses the pid does not stop the service (init logs and goes on).
                    let _ = std::io::Write::write(&mut &*f, digits);
                }
                lsys::run_as_tuned(nice, ioprio, &rlimits)?;
                if let Some(most) = policy.filter(|_| uid == 0 && caps == 0) {
                    lsys::drop_bounding(most)?;
                }
                lsys::become_user_within(uid, gid, &extra, caps, within)
            })
        };
        Ok(cmd)
    }
}

/// A `writepid` file, open for writing: None when it is not there or is not a plain file (a control-group file
/// is one). Never waits: a pipe or a device at the path is opened without blocking and then left out.
fn pid_file(path: &str) -> Option<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;
    let f = std::fs::OpenOptions::new().write(true).custom_flags(O_NONBLOCK).open(path).ok()?;
    f.metadata().ok()?.is_file().then_some(f)
}

/// Run ownership lines ([`Scripts::ownership`]) under `root`: (applied, errors). Paths that do not exist are
/// skipped quietly, as init does (scripts name the nodes of every board variant). As Android's init (`lchown`,
/// `fchmodat(AT_SYMLINK_NOFOLLOW)`) a symlink as the last component is never followed; any other line is an error.
pub fn apply_ownership(lines: &[Vec<String>], names: &Names, root: &Path) -> (usize, Vec<String>) {
    let mut applied = 0usize;
    let mut errors = vec![];
    let id = |n: &String| names.id(n).ok_or_else(|| format!("unknown user or group {n}"));
    for l in lines {
        let (what, path) = match l.as_slice() {
            [k, u, p] if k == "chown" => (id(u).map(|u| (Some(u), None, None)), p),
            [k, u, g, p] if k == "chown" => (id(u).and_then(|u| Ok((Some(u), Some(id(g)?), None))), p),
            [k, m, p] if k == "chmod" => {
                (u32::from_str_radix(m, 8).map(|m| (None, None, Some(m))).map_err(|_| "bad mode".to_string()), p)
            }
            _ => {
                errors.push(format!("{}: not a chown or chmod line", l.join(" ")));
                continue;
            }
        };
        let path = root.join(path.trim_start_matches('/'));
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let r = what.and_then(|(u, g, m)| {
            lsys::set_owner_mode(&path.to_string_lossy(), u, g, m, &[]).map_err(|e| e.to_string())
        });
        match r {
            Ok(()) => applied = applied.saturating_add(1),
            Err(e) => errors.push(format!("{}: {e}", l.join(" "))),
        }
    }
    (applied, errors)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pid_file_is_a_plain_file_and_a_pipe_never_holds_the_start() {
        let dir = std::env::temp_dir().join(format!("vendorrc-pidfile-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (plain, pipe) = (dir.join("tasks"), dir.join("pipe"));
        std::fs::write(&plain, b"").unwrap();
        let made = std::process::Command::new("mkfifo").arg(&pipe).status().unwrap();
        assert!(made.success());
        assert!(pid_file(plain.to_str().unwrap()).is_some());
        // Nobody reads the pipe: a waiting open would never return.
        assert!(pid_file(pipe.to_str().unwrap()).is_none());
        assert!(pid_file(dir.to_str().unwrap()).is_none(), "a folder");
        assert!(pid_file(dir.join("absent").to_str().unwrap()).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn socket_lines() {
        let w = |l: &str| words(l).split_off(1);
        let s = Socket::parse(&w("socket wpa_wlan0 dgram 660 wifi wifi")).unwrap();
        assert_eq!((s.name.as_str(), s.kind, s.mode), ("wpa_wlan0", 2, 0o660));
        assert_eq!((s.user.as_deref(), s.group.as_deref()), (Some("wifi"), Some("wifi")));
        let s = Socket::parse(&w("socket x seqpacket+passcred 0600")).unwrap();
        assert_eq!((s.kind, s.user), (5, None));
        for broken in [
            "socket",
            "socket a",
            "socket a dgram",
            "socket a raw 660",
            "socket a dgram 999",
            "socket a dgram 7777",
            "socket ../a dgram 660",
            "socket a/b stream 660",
            "socket .. stream 660",
            "socket a stream x",
        ] {
            assert_eq!(Socket::parse(&w(broken)), None, "{broken}");
        }
        let mut sc = Scripts::default();
        sc.parse("t.rc", "service s /bin/s\n    socket a stream 660 system\n    socket b nope 1\n");
        assert_eq!(sc.service("s").map(|s| s.sockets.len()), Some(1));
    }

    #[test]
    fn seclabel_lines() {
        let mut sc = Scripts::default();
        sc.parse("t.rc", "service s /bin/s\n    seclabel u:r:hal_x:s0\nservice t /bin/t\n    seclabel\n");
        assert_eq!(sc.service("s").and_then(|s| s.seclabel.as_deref()), Some("u:r:hal_x:s0"));
        assert_eq!(sc.service("t").and_then(|s| s.seclabel.as_deref()), None, "no context given");
    }

    #[test]
    fn a_driver_half_is_found_by_its_program() {
        let mut s = Scripts::default();
        s.parse(
            "fuelgauged_init.rc",
            "service fuelgauged /vendor/bin/fuelgauged\n    class core\n    user system\n    group system\n\
             service fuelgauged_nvram /vendor/bin/fuelgauged_nvram\n    class main\n    oneshot\n\
             service off /vendor/bin/other\n    disabled\n",
        );
        let sv = s.running_program("fuelgauged").expect("found");
        assert_eq!((sv.name.as_str(), sv.user.as_deref()), ("fuelgauged", Some("system")));
        assert_eq!(s.running_program("fuelgauged_nvram").map(|s| s.name.as_str()), Some("fuelgauged_nvram"));
        assert!(s.running_program("other").is_none(), "disabled");
        assert!(s.running_program("fuel").is_none(), "whole file names only");
        assert!(s.running_program("").is_none());
    }

    /// From the corpus (Pixel 9, `init.zumapro.usb.rc`): a quoted value over several lines is one word.
    #[test]
    fn a_quoted_value_may_span_lines() {
        let mut s = Scripts::default();
        s.parse("t.rc", "on boot\n    write /cfg/dwFrameInterval \"166666\n333333\n416666\"\n    start usbd # \"a note\n    chmod 0660 \\\n /cfg/x\n");
        let c = &s.actions[0].commands;
        assert_eq!(c.len(), 3, "{c:?}");
        assert_eq!(c[0], ["write", "/cfg/dwFrameInterval", "166666\n333333\n416666"]);
        assert_eq!(c[1], ["start", "usbd"]);
        assert_eq!(c[2], ["chmod", "0660", "/cfg/x"]);
        // An unclosed quote takes the rest of the file as one word; nothing is lost silently, nothing panics.
        let mut s = Scripts::default();
        s.parse("t.rc", "on boot\n    setprop a \"b\n    start x\n");
        assert_eq!(s.actions[0].commands, [vec!["setprop".to_string(), "a".into(), "b\n    start x\n".into()]]);
    }

    #[test]
    fn words_like_init() {
        assert_eq!(words(r#"write /x "0 0 5 0" # tail"#), ["write", "/x", "0 0 5 0"]);
        assert_eq!(words(r"a\ b c\n"), ["a b", "c\n"]);
        assert_eq!(words("  # all comment"), Vec::<String>::new());
        assert_eq!(words(r#"x "" y"#), ["x", "", "y"]);
        assert_eq!(words("a#b"), ["a#b"]);
    }

    const RC: &str = r#"
service vendor.gralloc-2-0 /vendor/bin/hw/android.hardware.graphics.allocator@2.0-service \
        --flag
    interface android.hardware.graphics.allocator@2.0::IAllocator default
    class hal animation
    user system
    group graphics drmrpc
    capabilities SYS_NICE
    onrestart restart surfaceflinger

on boot && property:sys.x=1
    chown system system /dev/never

on boot
    chown system graphics /dev/mtk_disp_mgr
    chmod 0664 /dev/mtk_disp_mgr
    write /proc/x 1

on early-init
    chmod 0600 /dev/first

service vendor.once /vendor/bin/once
    oneshot
    disabled

service vendor.composer-hal /apex/com.v.gfx/bin/hw/composer
    interface aidl android.hardware.graphics.composer3.IComposer/default
"#;

    #[test]
    fn how_a_service_runs_is_read_as_init_reads_it_and_a_broken_line_is_left_out() {
        let mut s = Scripts::default();
        s.parse(
            "x.rc",
            "service fsd /vendor/bin/ccci_fsd 0\n    priority -20\n    ioprio rt 4\n    rlimit rtprio 10 10\n    \
             rlimit RLIMIT_NOFILE 4096 unlimited\n    rlimit 4 0 -1\n    writepid /dev/cpuset/foreground/tasks \
             /dev/stune/foreground/tasks\n\
             service bad /vendor/bin/bad\n    priority 40\n    priority\n    ioprio rt 9\n    ioprio fast 1\n    \
             ioprio be\n    rlimit bogus 1 1\n    rlimit 99 1 1\n    rlimit cpu x 1\n    rlimit cpu 1\n    writepid\n",
        );
        let f = s.service("fsd").unwrap();
        assert_eq!((f.priority, f.ioprio), (Some(-20), Some((1, 4))));
        assert_eq!(f.rlimits, [(14, 10, 10), (7, 4096, u64::MAX), (4, 0, u64::MAX)]);
        assert_eq!(f.writepid, ["/dev/cpuset/foreground/tasks", "/dev/stune/foreground/tasks"]);
        let b = s.service("bad").unwrap();
        assert_eq!((b.priority, b.ioprio, b.rlimits.len(), b.writepid.len()), (None, None, 0, 0));
    }

    #[test]
    fn services_actions_and_ownership() {
        let mut s = Scripts::default();
        s.parse("x.rc", RC);
        let g = s.service("vendor.gralloc-2-0").unwrap();
        assert_eq!(g.argv, ["/vendor/bin/hw/android.hardware.graphics.allocator@2.0-service", "--flag"]);
        assert_eq!(g.user.as_deref(), Some("system"));
        assert_eq!(g.groups, ["graphics", "drmrpc"]);
        assert_eq!(g.capabilities, ["SYS_NICE"]);
        assert_eq!(g.classes, ["hal", "animation"]);
        assert!(g.serves("android.hardware.graphics.allocator@2.0::IAllocator/default"));
        assert!(!g.serves("android.hardware.graphics.allocator@2.0::IAllocator/other"));
        assert!(g.serves_package("android.hardware.graphics.allocator"));
        let o = s.service("vendor.once").unwrap();
        assert!(o.oneshot && o.disabled);
        let aidl = s.serving("aidl/android.hardware.graphics.composer3.IComposer/default");
        assert_eq!(aidl.map(|s| s.name.as_str()), Some("vendor.composer-hal"));
        assert!(s.serving("aidl/android.hardware.graphics.composer3.IComposer/other").is_none());
        let own: Vec<String> = s.ownership().iter().map(|c| c.join(" ")).collect();
        assert_eq!(
            own,
            ["chmod 0600 /dev/first", "chown system graphics /dev/mtk_disp_mgr", "chmod 0664 /dev/mtk_disp_mgr"]
        );
    }

    /// docs/AUDIT.md N2: rc files are vendor text parsed inside PID 1: broken ones give services, actions or
    /// nothing, and every question asked of what was parsed returns.
    #[test]
    fn broken_scripts_return() {
        let names = Names::android();
        broken::Rng(0x7263_6669_6c65).run(RC.as_bytes(), 20_000, |b| {
            let mut s = Scripts::default();
            s.parse("x.rc", &String::from_utf8_lossy(b));
            let _ = s.ownership();
            let _ = s.serving("aidl/android.hardware.graphics.composer3.IComposer/default");
            let _ = s.serving("android.hardware.graphics.allocator@2.0::IAllocator/default");
            for v in &s.services {
                let _ = (v.command(&names), v.serves("a@1.0::I/default"), v.serves_package("a"));
            }
        });
    }

    #[test]
    fn registrations_cover_older_minors() {
        let s = Service { registers: vec!["android.hardware.power@1.3::IPower".into()], ..Service::default() };
        assert!(s.serves("android.hardware.power@1.0::IPower/default"));
        assert!(s.serves("android.hardware.power@1.3::IPower/default"));
        assert!(!s.serves("android.hardware.power@2.0::IPower/default"));
        assert!(!s.serves("android.hardware.power@1.3::IPowerStats/default"));
        assert!(s.serves_package("android.hardware.power") && !s.serves_package("android.hardware.light"));
        let argv = vec!["/vendor/bin/hw/android.hardware.light@2.0-service.mt6765".into()];
        assert!(Service { argv, ..Service::default() }.serves_package("android.hardware.light"));
    }

    #[test]
    fn imports_follow_their_file_and_ownership_applies() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("lumen-vendorrc-{}", std::process::id()));
        let init = root.join("vendor/etc/init");
        std::fs::create_dir_all(init.join("hw")).unwrap();
        std::fs::create_dir_all(root.join("x")).unwrap();
        std::fs::create_dir_all(root.join("dev")).unwrap();
        let w = |p: &Path, t: &str| std::fs::write(p, t).unwrap();
        w(&init.join("a.rc"), &format!("import {}/x/${{ro.v}}.rc\nservice a /a\n", root.display()));
        w(&init.join("b.rc"), "service b /b\n");
        w(&init.join("hw/init.mt.rc"), "service h /h\n");
        w(&root.join("x/one.rc"), "service o /o\n");
        let prop = |n: &str| (n == "ro.v").then(|| "one".to_string());
        let s = Scripts::load(&[init.as_path()], Some("mt"), &prop);
        let names: Vec<&str> = s.services.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["a", "o", "b", "h"]);

        w(&root.join("dev/node"), "");
        let line = |m: &str, p: &str| vec!["chmod".to_string(), m.to_string(), p.to_string()];
        let lines = [line("0640", "/dev/node"), line("0640", "/dev/missing"), line("x", "/dev/node")];
        let (n, errs) = apply_ownership(&lines, &Names::default(), &root);
        assert_eq!((n, errs.len()), (1, 1));
        assert_eq!(std::fs::metadata(root.join("dev/node")).unwrap().permissions().mode() & 0o7777, 0o640);

        // A symlink in the node's place is never followed; a line of another shape is an error, not a panic.
        std::os::unix::fs::symlink(root.join("dev/node"), root.join("dev/link")).unwrap();
        let lines = [line("0666", "/dev/link"), vec![], vec!["chown".into()]];
        let (n, errs) = apply_ownership(&lines, &Names::default(), &root);
        assert_eq!((n, errs.len()), (0, 3), "{errs:?}");
        assert_eq!(std::fs::metadata(root.join("dev/node")).unwrap().permissions().mode() & 0o7777, 0o640);
        std::fs::remove_dir_all(root).unwrap();
    }
}
