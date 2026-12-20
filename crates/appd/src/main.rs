//! `appd`: with no arguments the daemon (init starts it once /data is up); otherwise a client of it, for tools
//! over the bridge (D62) and tests:
//! `appd list` · `appd install <file.lum>` · `appd uninstall <id>` ·
//! `appd start <id> [--seconds N]`: a minimal viewer (no drawing): welcomes the app, prints what it says for N
//! seconds (default 3), then stops it.

// Apps are not trusted and talk to this daemon: no index, no unwrap.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use appd::{APP_DATA, DATA, GRANTS, MAX_FILES, MOUNTS, SOCKET, USER_FILES, image, launch, store};
use appproto::appd::{self as p, Msg};
use appproto::{Conn, Got, Listener};
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::OwnedFd;
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::process::ExitCode;
use std::time::{Duration, Instant};

fn log(s: &str) {
    println!("appd: {s}");
}

fn main() -> ExitCode {
    lsys::sandbox::report_violations();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = if args.is_empty() { daemon() } else { client(&args) };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("appd: {e}");
            ExitCode::FAILURE
        }
    }
}

// ---- the daemon ----

/// A mounted installed app.
struct App {
    uid: u32,
    name: String,
    version: u64,
    /// Its `icon` file (D86), passed on as it is (the shell reads it): empty when it has none.
    icon: Vec<u8>,
    mounted: image::Mounted,
}

struct Daemon {
    list: Vec<store::Entry>,
    apps: HashMap<String, App>,
    /// Apps appd started, by pid: their id.
    running: HashMap<i32, String>,
    /// Makes each verity map's name unique (started from the clock: a restarted appd never meets an old name).
    serial: u64,
}

fn list_path() -> std::path::PathBuf {
    std::path::Path::new(DATA).join("list")
}

/// The app's own data folder for `uid`: made by appd (0700), then given to the app. One that is there already must be
/// a real directory of the app's, 0700 (appd keeps no right to change another's files: no CAP_FOWNER).
fn own_data(id: &str, uid: u32) -> Result<String, String> {
    use std::os::unix::fs::MetadataExt;
    let dir = format!("{APP_DATA}/{id}");
    let err = |e: std::io::Error| format!("{dir}: {e}");
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(APP_DATA).map_err(err)?;
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() && m.uid() == uid && m.gid() == uid && m.mode() & 0o7777 == 0o700 => Ok(dir),
        Ok(_) => Err(format!("{dir} is not a 0700 directory of uid {uid}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // mkdir's mode passes the umask: 0700 is under any umask, so it is exact.
            std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(err)?;
            std::os::unix::fs::lchown(&dir, Some(uid), Some(uid)).map_err(err)?;
            Ok(dir)
        }
        Err(e) => Err(err(e)),
    }
}

fn key_pin(k: &imgsig::Public) -> [u8; 32] {
    crypto::sha256(k.text().as_bytes())
}

impl Daemon {
    fn dm_name(&mut self, uid: u32) -> String {
        self.serial += 1;
        format!("app-{uid}-{:x}", self.serial)
    }

    /// Opens an installed app's file, checks its signature and its pin again, and mounts it at `dir`.
    fn mount_file(&mut self, path: &str, e: &store::Entry, dir: &str) -> Result<App, String> {
        let file = File::open(path).map_err(|err| format!("{path}: {err}"))?;
        let len = file.metadata().map_err(|err| err.to_string())?.len();
        let f = lumfile::read(&file, len).map_err(|err| format!("{path}: {err}"))?;
        if f.id != e.id {
            return Err(format!("{path} holds {}, not {}", f.id, e.id));
        }
        if f.version < e.version {
            // The file on the data partition was put back to an older one (S30).
            return Err(format!("{path} is v{}, older than v{} that was installed: not mounted", f.version, e.version));
        }
        if key_pin(&f.key) != e.key {
            return Err(format!("{} is signed by key {}, not the key pinned at its first install", e.id, f.key.id()));
        }
        let name = self.dm_name(e.uid);
        let _ = lsys::unmount(dir); // left by an earlier appd that ended
        let m = image::mount(&file, &f, &name, dir).map_err(|err| format!("{}: mount: {err}", e.id))?;
        match image::manifest(&m, &f) {
            Ok(man) => Ok(App { uid: e.uid, name: man.name, version: f.version, icon: image::icon(&m), mounted: m }),
            Err(err) => {
                image::unmount(&m);
                Err(format!("{}: manifest: {err}", e.id))
            }
        }
    }

    fn mount_installed(&mut self, e: &store::Entry) -> Result<(), String> {
        let path = format!("{DATA}/{}/app.lum", e.id);
        let app = self.mount_file(&path, e, &format!("{MOUNTS}/{}", e.id))?;
        self.apps.insert(e.id.clone(), app);
        Ok(())
    }

    fn install(&mut self, src: File) -> Result<p::Installed, String> {
        let meta = src.metadata().map_err(|e| e.to_string())?;
        if !meta.is_file() {
            return Err("not a regular file".into());
        }
        let len = meta.len();
        // Read once from the sender's file to know the id; everything after is checked on appd's own copy (the
        // sender could change its file meanwhile).
        let id = lumfile::read(&src, len).map_err(|e| e.to_string())?.id;
        let dir = format!("{DATA}/{id}");
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| format!("{dir}: {e}"))?;
        let tmp = format!("{dir}/app.lum.new");
        let r = self.install_copy(&src, len, &id, &tmp);
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
            if !self.list.iter().any(|e| e.id == id) {
                let _ = std::fs::remove_dir(&dir);
            }
        }
        r
    }

    fn install_copy(&mut self, src: &File, len: u64, id: &str, tmp: &str) -> Result<p::Installed, String> {
        copy(src, len, tmp).map_err(|e| format!("copy: {e}"))?;
        let copy = File::open(tmp).map_err(|e| e.to_string())?;
        let f = lumfile::read(&copy, len).map_err(|e| e.to_string())?;
        if f.id != id {
            return Err("the file changed while it was copied".into());
        }
        let pin = key_pin(&f.key);
        let old = self.list.iter().find(|e| e.id == id).cloned();
        if let Some(o) = &old
            && o.key != pin
        {
            return Err(format!("{id} is pinned to another developer key; this file is signed by {}", f.key.id()));
        }
        // By the list, not by what is mounted: an app whose file failed to mount cannot be made older either.
        if let Some(have) = store::goes_back(&self.list, id, f.version) {
            return Err(format!("{id} v{have} is installed; v{} is older", f.version));
        }
        let uid = match &old {
            Some(o) => o.uid,
            None => store::free_uid(&self.list).ok_or("no app uid left")?,
        };
        let entry = store::Entry { id: id.to_string(), uid, key: pin, version: f.version };
        // Mounted aside first: the manifest must match and every page must check before anything changes.
        let check = self.mount_file(tmp, &entry, &format!("{MOUNTS}/.new-{uid}"))?;
        let checked = image::check_all(&check.mounted);
        image::unmount(&check.mounted);
        checked.map_err(|e| e.to_string())?;
        let name = check.name;

        if let Some(a) = self.apps.remove(id) {
            image::unmount(&a.mounted); // running copies keep their own view until they end
        }
        let dest = format!("{DATA}/{id}/app.lum");
        std::fs::rename(tmp, &dest).map_err(|e| e.to_string())?;
        File::open(format!("{DATA}/{id}")).and_then(|d| d.sync_all()).map_err(|e| e.to_string())?;
        match self.list.iter_mut().find(|e| e.id == id) {
            Some(e) => e.version = f.version,
            None => self.list.push(entry.clone()),
        }
        store::save(&list_path(), &self.list).map_err(|e| format!("app list: {e}"))?;
        self.mount_installed(&entry)?;
        own_data(id, uid)?;
        Ok(p::Installed { id: id.into(), name, version: f.version, uid, key: f.key.id(), updated: old.is_some() })
    }

    fn uninstall(&mut self, id: &str) -> Result<(), String> {
        let Some(i) = self.list.iter().position(|e| e.id == id) else { return Err(format!("{id} is not installed")) };
        if let Some(a) = self.apps.remove(id) {
            image::unmount(&a.mounted);
        }
        self.list.remove(i);
        store::save(&list_path(), &self.list).map_err(|e| format!("app list: {e}"))?;
        // Its data goes with it (D64): the uid may later be someone else's.
        let data = format!("{APP_DATA}/{id}");
        if let Err(e) = std::fs::remove_dir_all(&data)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log(&format!("{data}: {e}"));
        }
        std::fs::remove_dir_all(format!("{DATA}/{id}")).map_err(|e| e.to_string())
    }

    fn start(&mut self, id: &str) -> Result<p::Started, String> {
        let a = self.apps.get(id).ok_or_else(|| format!("{id} is not installed"))?;
        let program = format!("{}/bin/{}/main", a.mounted.dir, std::env::consts::ARCH);
        let t = lsys::now_ns();
        let data = own_data(id, a.uid)?;
        let files = launch::Files { image: &a.mounted.dir, data: &data };
        let r = launch::start_in(&program, Some(files), a.uid, false).map_err(|e| format!("{id}: {e}"))?;
        log(&format!("{id}: started (pid {}, uid {}) in {:.1} ms", r.pid, a.uid, lsys::ms(lsys::now_ns() - t)));
        self.running.insert(r.pid, id.to_string());
        Ok(p::Started { id: id.into(), pid: r.pid, conn: Some(r.conn.into_fd()) })
    }

    /// The user's files a picker may offer: plain names of regular files, sorted, at most [`MAX_FILES`].
    fn files(&self) -> Result<Vec<Msg>, String> {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(USER_FILES).map_err(|e| e.to_string())?;
        let mut out = vec![];
        for e in std::fs::read_dir(USER_FILES).map_err(|e| e.to_string())? {
            let e = e.map_err(|e| e.to_string())?;
            let (Ok(name), Ok(m)) = (e.file_name().into_string(), e.metadata()) else { continue };
            if m.is_file() && appd::plain_name(&name) {
                out.push(p::UserFile { name, size: m.len() });
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out.truncate(MAX_FILES);
        let count = out.len() as u32;
        let mut msgs: Vec<Msg> = out.into_iter().map(Msg::UserFile).collect();
        msgs.push(Msg::Listed(p::Listed { count }));
        Ok(msgs)
    }

    /// The user picked `name` for app `pid` (D64: the pick is the grant): opened read-only here, logged, handed back.
    fn pick(&self, pid: i32, name: &str) -> Result<p::Grant, String> {
        use std::os::unix::fs::OpenOptionsExt;
        let id = self.running.get(&pid).ok_or_else(|| format!("pid {pid} is not an app appd started"))?;
        if !appd::plain_name(name) {
            return Err(format!("{name:?} is not a plain file name"));
        }
        const O_NOFOLLOW: i32 = if cfg!(target_arch = "aarch64") { 0o100000 } else { 0o400000 };
        let path = format!("{USER_FILES}/{name}");
        let f = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(O_NOFOLLOW)
            .open(&path)
            .map_err(|e| format!("{path}: {e}"))?;
        if !f.metadata().map_err(|e| e.to_string())?.is_file() {
            return Err(format!("{path} is not a regular file"));
        }
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let line = appd::grant_line(secs, id, name);
        // The grant counts only once it is on record.
        let mut log_file = std::fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(GRANTS)
            .map_err(|e| format!("{GRANTS}: {e}"))?;
        std::io::Write::write_all(&mut log_file, line.as_bytes()).map_err(|e| format!("{GRANTS}: {e}"))?;
        log_file.sync_all().map_err(|e| format!("{GRANTS}: {e}"))?;
        log(&format!("grant: {}", line.trim_end()));
        Ok(p::Grant { file: Some(OwnedFd::from(f)), name: name.into() })
    }

    /// One request: its answers (List: one App each, then Listed).
    fn answer(&mut self, m: Msg) -> Vec<Msg> {
        let refused = |why: String| vec![Msg::Refused(p::Refused { why })];
        match m {
            Msg::List(_) => {
                let mut out: Vec<Msg> = self
                    .list
                    .iter()
                    .filter_map(|e| {
                        let a = self.apps.get(&e.id)?;
                        Some(Msg::App(p::App {
                            id: e.id.clone(),
                            name: a.name.clone(),
                            version: a.version,
                            uid: a.uid,
                            icon: a.icon.clone(),
                        }))
                    })
                    .collect();
                out.push(Msg::Listed(p::Listed { count: out.len() as u32 }));
                out
            }
            Msg::Install(i) => {
                match i.file.map(File::from).ok_or("no file sent".to_string()).and_then(|f| self.install(f)) {
                    Ok(done) => {
                        log(&format!(
                            "{} v{} {} (uid {}, key {})",
                            done.id,
                            done.version,
                            if done.updated { "updated" } else { "installed" },
                            done.uid,
                            done.key
                        ));
                        vec![Msg::Installed(done)]
                    }
                    Err(e) => {
                        log(&format!("install refused: {e}"));
                        refused(e)
                    }
                }
            }
            Msg::Uninstall(u) => match self.uninstall(&u.id) {
                Ok(()) => {
                    log(&format!("{}: uninstalled", u.id));
                    vec![Msg::Done(p::Done {})]
                }
                Err(e) => refused(e),
            },
            Msg::Start(s) => match self.start(&s.id) {
                Ok(st) => vec![Msg::Started(st)],
                Err(e) => {
                    log(&format!("start refused: {e}"));
                    refused(e)
                }
            },
            Msg::Stop(s) => {
                if self.running.contains_key(&s.pid) {
                    let _ = lsys::signal(s.pid, lsys::SIGKILL); // collected with the other ended children
                    vec![Msg::Done(p::Done {})]
                } else {
                    refused(format!("pid {} is not an app appd started", s.pid))
                }
            }
            Msg::Files(_) => self.files().unwrap_or_else(refused),
            Msg::Pick(k) => match self.pick(k.pid, &k.name) {
                Ok(g) => vec![Msg::Grant(g)],
                Err(e) => {
                    log(&format!("pick refused: {e}"));
                    refused(e)
                }
            },
            _ => refused("not a request".into()),
        }
    }
}

/// Copies `len` bytes of `src` (from its start, without moving its offset) to a new file at `dest`, synced.
fn copy(src: &File, len: u64, dest: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut out = std::fs::OpenOptions::new().write(true).create(true).truncate(true).open(dest)?;
    let mut buf = vec![0u8; 1 << 20];
    let mut at = 0u64;
    while at < len {
        let want = usize::try_from((len - at).min(buf.len() as u64)).unwrap_or(buf.len());
        let part = buf.get_mut(..want).ok_or_else(|| std::io::Error::other("buffer"))?;
        src.read_exact_at(part, at)?;
        out.write_all(part)?;
        at += want as u64;
    }
    out.sync_all()
}

fn daemon() -> Result<(), String> {
    let mut d = Daemon { list: Vec::new(), apps: HashMap::new(), running: HashMap::new(), serial: lsys::now_ns() };
    let made = std::fs::DirBuilder::new().recursive(true).mode(0o700).create(DATA);
    match made.map_err(|e| format!("{DATA}: {e}")).and_then(|()| store::load(&list_path())) {
        Ok(l) => d.list = l,
        // Without its list appd installs nothing (it could hand out a uid another app holds) but still runs.
        Err(e) => log(&format!("{e}: no apps this boot")),
    }
    for e in d.list.clone() {
        match d.mount_installed(&e) {
            Ok(()) => log(&format!("{}: mounted (uid {})", e.id, e.uid)),
            Err(err) => log(&err),
        }
    }
    // A list from before versions were kept, or a start that ended between the file's rename and the list's
    // save: the list takes the version of what is mounted (never a lower one).
    let mut raised = false;
    for e in &mut d.list {
        if let Some(a) = d.apps.get(&e.id)
            && a.version > e.version
        {
            e.version = a.version;
            raised = true;
        }
    }
    if raised && let Err(e) = store::save(&list_path(), &d.list) {
        log(&format!("app list: {e}"));
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o755).create("/dev/lumen").map_err(|e| e.to_string())?;
    // Anyone may connect; `appd::may` answers each request by the uid the kernel gives (root, the shell, D83).
    let listener = Listener::bind(SOCKET, 0o666).map_err(|e| format!("{SOCKET}: {e}"))?;
    let children = lsys::event::Children::new().map_err(|e| e.to_string())?;
    let mut poller = lsys::event::Poller::new().map_err(|e| e.to_string())?;
    poller.add(&listener, 0).map_err(|e| e.to_string())?;
    poller.add(&children, 1).map_err(|e| e.to_string())?;
    log(&format!("{} apps, listening on {SOCKET}", d.apps.len()));
    let mut clients: HashMap<u64, Conn> = HashMap::new();
    let mut next = 2u64;
    let mut ready = Vec::new();
    loop {
        poller.wait(&mut ready, None).map_err(|e| e.to_string())?;
        for r in ready.clone() {
            match r.token {
                0 => {
                    if let Ok(c) = listener.accept()
                        && poller.add(&c, next).is_ok()
                    {
                        clients.insert(next, c);
                        next += 1;
                    }
                }
                1 => {
                    for (pid, status) in children.reap() {
                        if let Some(id) = d.running.remove(&pid) {
                            log(&format!("{id}: ended (pid {pid}, status {status:#x})"));
                        }
                    }
                }
                t => {
                    let keep = clients.get(&t).is_some_and(|c| serve(&mut d, c));
                    if !keep && let Some(c) = clients.remove(&t) {
                        let _ = poller.remove(&c);
                    }
                }
            }
        }
    }
}

/// Answers what a client has sent; false when it is gone or broke the protocol.
fn serve(d: &mut Daemon, c: &Conn) -> bool {
    loop {
        let m = match c.recv_as::<Msg>(false) {
            Ok(Got::Msg(m)) => m,
            Ok(Got::Nothing) => return true,
            Ok(Got::Bad(e)) => {
                let _ = c.send(&Msg::Refused(p::Refused { why: format!("unreadable request: {e}") }));
                return false;
            }
            Ok(Got::Closed) | Err(_) => return false,
        };
        let Ok(peer) = c.peer() else { return false };
        let answers = if appd::may(peer.uid, Some(lsys::ids::SHELL), &m) {
            d.answer(m)
        } else {
            log(&format!("uid {} (pid {}) may not ask that", peer.uid, peer.pid));
            vec![Msg::Refused(p::Refused { why: "not allowed".into() })]
        };
        for a in &answers {
            if c.send(a).is_err() {
                return false;
            }
        }
    }
}

// ---- the client ----

fn ask(c: &Conn, m: &Msg) -> Result<Msg, String> {
    c.send(m).map_err(|e| format!("{SOCKET}: {e}"))?;
    match c.recv_as::<Msg>(true).map_err(|e| e.to_string())? {
        Got::Msg(Msg::Refused(r)) => Err(r.why),
        Got::Msg(m) => Ok(m),
        g => Err(format!("appd answered {g:?}")),
    }
}

fn client(args: &[String]) -> Result<(), String> {
    let c = Conn::connect(SOCKET).map_err(|e| format!("{SOCKET}: {e} (is appd running?)"))?;
    let arg = |i: usize| args.get(i).cloned().ok_or_else(|| "missing argument".to_string());
    match args.first().map(String::as_str) {
        Some("list") => {
            let mut m = ask(&c, &Msg::List(p::List {}))?;
            loop {
                match m {
                    Msg::App(a) => println!("{} {:?} v{} uid {}", a.id, a.name, a.version, a.uid),
                    Msg::Listed(l) => {
                        println!("{} apps", l.count);
                        return Ok(());
                    }
                    other => return Err(format!("unexpected {other:?}")),
                }
                m = match c.recv_as::<Msg>(true).map_err(|e| e.to_string())? {
                    Got::Msg(m) => m,
                    g => return Err(format!("{g:?}")),
                };
            }
        }
        Some("install") => {
            let path = arg(1)?;
            let f = File::open(&path).map_err(|e| format!("{path}: {e}"))?;
            match ask(&c, &Msg::Install(p::Install { file: Some(OwnedFd::from(f)) }))? {
                Msg::Installed(i) => {
                    let what = if i.updated { "updated" } else { "installed" };
                    println!("{what} {} {:?} v{} (uid {}, key {})", i.id, i.name, i.version, i.uid, i.key);
                    Ok(())
                }
                m => Err(format!("unexpected {m:?}")),
            }
        }
        Some("uninstall") => ask(&c, &Msg::Uninstall(p::Uninstall { id: arg(1)? })).map(|_| println!("uninstalled")),
        Some("start") => {
            let secs = args.iter().position(|a| a == "--seconds").and_then(|i| args.get(i + 1)?.parse().ok());
            view(&c, &arg(1)?, Duration::from_secs(secs.unwrap_or(3)))
        }
        _ => Err("usage: appd [list | install <file.lum> | uninstall <id> | start <id> [--seconds N]]".into()),
    }
}

/// Starts `id`, welcomes it as the shell would and prints what it sends until `time` is up; then stops it.
fn view(c: &Conn, id: &str, time: Duration) -> Result<(), String> {
    let Msg::Started(s) = ask(c, &Msg::Start(p::Start { id: id.into() }))? else { return Err("no app".into()) };
    let app = Conn::from_fd(s.conn.ok_or("no socket in the answer")?);
    println!("started {id} (pid {})", s.pid);
    let welcome = appproto::Welcome { protocol: appproto::PROTOCOL, width: 600.0, height: 1000.0, unit: 1.0 };
    app.send(&appproto::Msg::Welcome(welcome)).map_err(|e| e.to_string())?;
    let mut poller = lsys::event::Poller::new().map_err(|e| e.to_string())?;
    poller.add(&app, 0).map_err(|e| e.to_string())?;
    let end = Instant::now() + time;
    let (mut msgs, mut ready) = (0usize, Vec::new());
    let mut open = true;
    while open && let Some(left) = end.checked_duration_since(Instant::now()) {
        poller.wait(&mut ready, Some(left)).map_err(|e| e.to_string())?;
        while !ready.is_empty() {
            // A reset is the app ending, like a close.
            match app.recv(false).unwrap_or(Got::Closed) {
                Got::Msg(appproto::Msg::Hello(h)) => println!("app says hello: {:?} (protocol {})", h.name, h.protocol),
                Got::Msg(_) => msgs += 1,
                Got::Bad(e) => println!("app sent something unreadable: {e}"),
                Got::Nothing => break,
                Got::Closed => {
                    println!("the app closed its socket");
                    open = false;
                    break;
                }
            }
        }
    }
    println!("{msgs} UI messages from the app");
    if !open {
        return Err(format!("{id} ended by itself"));
    }
    ask(c, &Msg::Stop(p::Stop { pid: s.pid })).map(|_| println!("stopped"))
}
