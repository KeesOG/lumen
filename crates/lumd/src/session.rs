//! One bridge connection: HELLO, then streams, each in its own thread.

use crate::builtins;
use lumproto::{Frame, Kind, exit_payload, read_frame, read_frame_packets, write_frame};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex};
use std::thread;

use lumproto::CHUNK;
use lumproto::auth;

/// The connection's writer and the current session (bumped by every host HELLO).
struct Link {
    session: u64,
    w: Box<dyn Write + Send>,
}

/// A stream's way out: the link plus the session the stream was opened in. Once a new host program says HELLO,
/// sends of older streams fail (BrokenPipe), so their threads end instead of writing into the new session under
/// stream ids the new host reuses.
#[derive(Clone)]
pub struct Out {
    link: Arc<Mutex<Link>>,
    session: u64,
    /// The session the link is in now, readable without the link's lock: a stream of an earlier session that is
    /// in the middle of a long send stops at its next frame, instead of holding the link until all is written.
    current: Arc<AtomicU64>,
}

pub fn send(out: &Out, kind: Kind, stream: u32, payload: &[u8]) -> io::Result<()> {
    let mut link = out.link.lock().unwrap_or_else(|p| p.into_inner());
    if link.session != out.session {
        return Err(io::Error::new(io::ErrorKind::BrokenPipe, "stream of an earlier session"));
    }
    let w = &mut link.w;
    if payload.is_empty() {
        return write_frame(&mut *w, kind, stream, payload);
    }
    for c in payload.chunks(CHUNK) {
        if out.current.load(Ordering::Acquire) != out.session {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "a new session began"));
        }
        write_frame(&mut *w, kind, stream, c)?;
    }
    Ok(())
}

pub fn exit(out: &Out, stream: u32, status: i32, msg: &str) {
    let _ = send(out, Kind::Exit, stream, &exit_payload(status, msg));
}

/// The phone's serial: the bootloader's, else the host name.
pub fn serial() -> String {
    props::Boot::read().serial.unwrap_or_else(|| {
        fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default()
    })
}

fn hello(challenge: &[u8; auth::CHALLENGE], open: bool, nonce: Option<&str>) -> Vec<u8> {
    let read = |p: &str| fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
    let serial = serial();
    let kernel = read("/proc/sys/kernel/osrelease");
    let native = std::path::Path::new("/lumen/boot.conf").exists(); // lumen-init's ramdisk
    format!(
        "proto={}\nos=lumen\nnative={native}\nserial={serial}\nkernel={kernel}\nlumd={}\nauth={}\nchallenge={}\n{}",
        lumproto::PROTO,
        env!("CARGO_PKG_VERSION"),
        if open { "open" } else { "required" },
        auth::hex(challenge),
        // The host's nonce back (checked hex): its proof that this HELLO answers its own.
        nonce.map(|n| format!("nonce={n}\n")).unwrap_or_default()
    )
    .into_bytes()
}

/// Frames (each ≤ CHUNK) queued for one stream before the reader stops taking more from the host: 1 MiB. A full
/// queue blocks the connection's reader, so the host's writes wait for the stream (a push to a slow disk) instead of
/// growing memory. The connection is one ordered pipe: while one stream is full, frames for the others wait too.
const STREAM_QUEUE: usize = 64;
/// Streams open at once per connection; an OPEN past this is refused.
const MAX_STREAMS: usize = 32;

/// A stream as the reader sees it: where its frames go, and whether its thread has ended.
struct Stream {
    tx: SyncSender<Frame>,
    done: Arc<AtomicBool>,
}

/// Serves until the pipe breaks; returns why. The host speaks first (HELLO).
/// `open`: streams need no AUTH (the dev bridge, D42).
/// An encrypted session on a network: what its sign-in is tied to, and where to say that it signed in (until
/// then the listener gives it little time).
pub struct Net {
    pub bind: [u8; 32],
    pub signed_in: Arc<std::sync::atomic::AtomicBool>,
}

/// `net`: the session came over a network; such a session is never open.
pub fn run(
    mut input: Box<dyn Read + Send>,
    output: Box<dyn Write + Send>,
    packets: bool,
    open: bool,
    net: Option<Net>,
) -> String {
    let open = open && net.is_none();
    let mut out = Out {
        link: Arc::new(Mutex::new(Link { session: 0, w: output })),
        session: 0,
        current: Arc::new(AtomicU64::new(0)),
    };
    let mut streams: HashMap<u32, Stream> = HashMap::new();
    // D62: each session gets a fresh challenge; OPEN waits for a signed one unless this is the open dev bridge.
    let mut challenge: Option<[u8; auth::CHALLENGE]> = None;
    let mut authed = false;
    let serial = serial();
    loop {
        let f = match if packets { read_frame_packets(&mut input) } else { read_frame(&mut input) } {
            Ok(f) => f,
            Err(e) => return e.to_string(), // dropping `streams` tells every stream the host is gone
        };
        match f.kind {
            // The host's HELLO starts a (new) session: streams of an earlier host program end here.
            Kind::Hello => {
                streams.clear();
                out.session += 1;
                // Told before the lock is asked for: whoever holds it for an earlier session lets go.
                out.current.store(out.session, Ordering::Release);
                out.link.lock().unwrap_or_else(|p| p.into_inner()).session = out.session;
                authed = false;
                let mut c = [0u8; auth::CHALLENGE];
                if let Err(e) = lsys::random(&mut c) {
                    return format!("challenge: {e}");
                }
                challenge = Some(c);
                if let Err(e) = send(&out, Kind::Hello, 0, &hello(&c, open, lumproto::hello_nonce(&f.payload))) {
                    return format!("hello: {e}");
                }
            }
            Kind::Exit => {}
            Kind::Auth => {
                // A challenge is answered once: another AUTH needs a new HELLO.
                let answer = match challenge.take().map(|c| {
                    crate::gate::check(
                        &f.payload,
                        &auth::bound(&c, net.as_ref().map(|n| &n.bind)),
                        &serial,
                        net.is_some(),
                    )
                }) {
                    None => "no say HELLO first: a challenge is answered once".to_string(),
                    Some(Ok(fp)) => {
                        authed = true;
                        if let Some(n) = &net {
                            n.signed_in.store(true, Ordering::SeqCst);
                        }
                        crate::log(&format!("host {} authenticated", auth::show(&fp)));
                        "ok".to_string()
                    }
                    Some(Err(why)) => {
                        crate::log(&format!("host refused: {why}"));
                        format!("no {why}")
                    }
                };
                if let Err(e) = send(&out, Kind::Auth, 0, answer.as_bytes()) {
                    return format!("auth: {e}");
                }
            }
            // Set-up mode (D105): one service, for any computer; the image proves itself.
            Kind::Open if crate::setup::active() && !crate::setup::is_request(&f.payload) => {
                exit(&out, f.stream, 1, "set-up mode: this phone takes only Lumen's programs image now (D105)");
            }
            // Set-up mode lets any computer in at the USB port only: a session from the network signs in always.
            Kind::Open if !authed && !open && (net.is_some() || !crate::setup::active()) => {
                exit(&out, f.stream, 1, "not authenticated: the bridge needs an approved computer (D62)");
            }
            Kind::Open => {
                streams.retain(|_, s| !s.done.load(Ordering::Acquire));
                if streams.len() >= MAX_STREAMS {
                    exit(&out, f.stream, 1, &format!("too many open streams ({MAX_STREAMS})"));
                    continue;
                }
                let (tx, rx) = sync_channel(STREAM_QUEUE);
                let done = Arc::new(AtomicBool::new(false));
                streams.insert(f.stream, Stream { tx, done: done.clone() });
                let out = out.clone();
                let words = lumproto::parse_request(&f.payload);
                thread::spawn(move || {
                    serve(words, f.stream, rx, out);
                    done.store(true, Ordering::Release);
                });
            }
            Kind::Data | Kind::Err | Kind::Eof | Kind::Kill => {
                // Blocks while the stream's queue is full (back-pressure); fails once its thread dropped the queue.
                let id = f.stream;
                if let Some(s) = streams.get(&id)
                    && s.tx.send(f).is_err()
                {
                    streams.remove(&id);
                }
            }
        }
    }
}

fn serve(words: Vec<String>, id: u32, rx: Receiver<Frame>, out: Out) {
    let args: Vec<&str> = words.iter().skip(1).map(String::as_str).collect();
    let service = words.first().map_or("", String::as_str);
    // Services that take no input drop their queue at once: frames the host sends them are refused, never queued.
    if crate::setup::active() || service == crate::setup::SERVICE {
        // Nothing else is reachable in set-up mode, whatever the session loop let through.
        return crate::setup::serve(service, id, rx, &out);
    }
    let input = matches!(service, "run" | "push" | "write" | "flash" | "logs" | "input");
    if !input {
        drop(rx);
        return serve_no_input(service, &args, id, &out);
    }
    match (service, args.as_slice()) {
        ("run", [_, ..]) => run_cmd(&args, id, rx, &out),
        ("push", [path, mode]) => push(path, mode, id, rx, &out),
        ("write", [path]) => write_in_place(path, id, rx, &out),
        ("flash", [path, len, hash]) => write_staged(path, len, hash, id, rx, &out),
        ("logs", _) => logs(id, rx, &out),
        ("input", []) => input_events(None, id, rx, &out),
        ("input", [recent]) => input_events(Some(recent), id, rx, &out),
        (s, _) => exit(&out, id, 127, &format!("unknown service or arguments: {s}")),
    }
}

fn serve_no_input(service: &str, args: &[&str], id: u32, out: &Out) {
    match service {
        "pull" if matches!(args.len(), 1 | 2) => match args {
            [path] => pull(path, None, id, out),
            [path, n] => match n.parse() {
                Ok(n) => pull(path, Some(n), id, out),
                Err(_) => exit(out, id, 2, "pull: bad length"),
            },
            _ => {}
        },
        // The shell's own frame first (it hands frames to the composer without a copy, so the framebuffer shows
        // something older); the framebuffer when no shell answers (the PIN screen, a test run without one).
        "shot" => match shotproto::ask().or_else(|e| match e {
            shotproto::NoShot::NoShell(_) => display::fbdev::snapshot().map_err(|e| e.to_string()),
            shotproto::NoShot::Said(e) => Err(e),
        }) {
            Ok((w, h, rgba)) => {
                let k = args.first().and_then(|a| a.parse::<u32>().ok()).unwrap_or(1).clamp(1, 8);
                let (w, h, rgba) = downscale(w, h, &rgba, k);
                let _ = send(out, Kind::Data, id, &pngw::encode(w, h, &rgba));
                exit(out, id, 0, "")
            }
            Err(e) => exit(out, id, 1, &format!("shot: {e}")),
        },
        "tap" | "swipe" | "key" => {
            let w: Vec<&str> = std::iter::once(service).chain(args.iter().copied()).collect();
            match crate::inject::run(&w) {
                Ok(m) => exit(out, id, 0, &m),
                Err(e) => exit(out, id, 1, &e),
            }
        }
        "detach" if args.len() > 1 => detach(args, id, out),
        "reboot" => {
            if !crate::ALLOW_REBOOT.load(Ordering::Relaxed) {
                return exit(out, id, 1, "reboot not allowed (lumd without --allow-reboot)");
            }
            // Init turns the phone off or restarts it cleanly (D71): every process stopped, /data released.
            use power::ctl::{Request, Target};
            let req = match args.first().copied() {
                None | Some("") => Request::Restart(Target::Normal),
                Some("recovery") => Request::Restart(Target::Recovery),
                Some("bootloader") => Request::Restart(Target::Bootloader),
                Some("off") => Request::Off,
                Some(t) => return exit(out, id, 2, &format!("reboot: unknown target {t}")),
            };
            if !std::path::Path::new(power::ctl::SOCKET).exists() {
                return exit(out, id, 1, "reboot: init has no power socket (not Lumen's init)");
            }
            exit(out, id, 0, "");
            if let Err(e) = power::ctl::ask(&req) {
                crate::log(&format!("reboot: asking init: {e}"));
            }
        }
        s => exit(out, id, 127, &format!("unknown service or arguments: {s}")),
    }
}

/// `detach <log> <cmd> [args..]`: starts a program that outlives the session (a test that runs with the cable
/// pulled), its output in `log`; replies with its pid. A thread reaps it, so it never stays a zombie.
fn detach(args: &[&str], id: u32, out: &Out) {
    let [log, cmd, rest @ ..] = args else { return exit(out, id, 2, "detach <log> <cmd> [args..]") };
    let started = File::create(log)
        .and_then(|f| Command::new(cmd).args(rest).stdin(Stdio::null()).stdout(f.try_clone()?).stderr(f).spawn());
    match started {
        Ok(mut child) => {
            let pid = child.id();
            thread::spawn(move || child.wait());
            exit(out, id, 0, &format!("{cmd} started (pid {pid}), output in {log}"))
        }
        Err(e) => exit(out, id, 127, &format!("{cmd}: {e}")),
    }
}

/// `cat`: each file sent as it is read, one frame at a time. A file without an end (`/dev/zero`) or larger than
/// memory costs one frame of memory, and the reading stops when the host program is gone. (Read whole into
/// memory first, one `cat /dev/zero` took the phone's memory in seconds: AUDIT F54.)
fn cat(paths: &[&str], id: u32, out: &Out) {
    let mut buf = vec![0u8; CHUNK];
    for p in paths {
        let fail = |e: io::Error| {
            let _ = send(out, Kind::Err, id, format!("cat: {p}: {e}\n").as_bytes());
            exit(out, id, 1, "");
        };
        let mut f = match fs::File::open(p) {
            Ok(f) => f,
            Err(e) => return fail(e),
        };
        loop {
            match f.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if send(out, Kind::Data, id, buf.get(..n).unwrap_or_default()).is_err() {
                        return; // the host is gone, or a new session began
                    }
                }
                Err(e) => return fail(e),
            }
        }
    }
    exit(out, id, 0, "");
}

fn run_cmd(argv: &[&str], id: u32, rx: Receiver<Frame>, out: &Out) {
    let Some((program, its_args)) = argv.split_first() else { return exit(out, id, 2, "run: no command") };
    if let ["cat", paths @ ..] = argv
        && !paths.is_empty()
    {
        return cat(paths, id, out);
    }
    if let Some(r) = builtins::run(argv) {
        let (status, stdout, stderr) = match r {
            Ok(text) => (0, text, String::new()),
            Err(e) => (1, String::new(), format!("{program}: {e}\n")),
        };
        let _ = send(out, Kind::Data, id, stdout.as_bytes());
        let _ = send(out, Kind::Err, id, stderr.as_bytes());
        return exit(out, id, status, "");
    }
    let mut child = match Command::new(program)
        .args(its_args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return exit(out, id, 127, &format!("{program}: {e}")),
    };
    let pid = child.id() as i32;
    let pump = |r: Option<Box<dyn Read + Send>>, kind: Kind| {
        let out = out.clone();
        thread::spawn(move || {
            let Some(mut r) = r else { return };
            let mut buf = vec![0u8; CHUNK];
            while let Ok(n @ 1..) = r.read(&mut buf) {
                if send(&out, kind, id, buf.get(..n).unwrap_or_default()).is_err() {
                    break;
                }
            }
        })
    };
    let pumps = [
        pump(child.stdout.take().map(|o| Box::new(o) as Box<dyn Read + Send>), Kind::Data),
        pump(child.stderr.take().map(|e| Box::new(e) as Box<dyn Read + Send>), Kind::Err),
    ];
    let mut stdin = child.stdin.take();
    let done = Arc::new(AtomicBool::new(false));
    let feeder = {
        let done = done.clone();
        thread::spawn(move || {
            for f in rx {
                match f.kind {
                    Kind::Data => {
                        if let Some(s) = stdin.as_mut()
                            && s.write_all(&f.payload).is_err()
                        {
                            stdin = None;
                        }
                    }
                    Kind::Eof => stdin = None,
                    Kind::Kill => break,
                    _ => {}
                }
            }
            // Host cancelled or disconnected: end the child unless it already ended.
            if !done.load(Ordering::Acquire) {
                let _ = lsys::signal(pid, lsys::SIGKILL);
            }
        })
    };
    let status = child.wait();
    done.store(true, Ordering::Release);
    for p in pumps {
        let _ = p.join();
    }
    drop(feeder); // detached: ends when the host sends KILL or the session drops
    match status {
        Ok(s) => exit(out, id, s.code().unwrap_or_else(|| 128 + s.signal().unwrap_or(0)), ""),
        Err(e) => exit(out, id, 1, &e.to_string()),
    }
}

fn push(path: &str, mode: &str, id: u32, rx: Receiver<Frame>, out: &Out) {
    let tmp = format!("{path}.lum-tmp");
    let result = (|| -> io::Result<bool> {
        let mode = u32::from_str_radix(mode, 8).map_err(|e| io::Error::other(format!("mode: {e}")))?;
        let mut f = File::create(&tmp)?;
        for fr in &rx {
            match fr.kind {
                Kind::Data => f.write_all(&fr.payload)?,
                Kind::Eof => {
                    f.sync_all()?;
                    fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
                    fs::rename(&tmp, path)?;
                    return Ok(true);
                }
                Kind::Kill => break,
                _ => {}
            }
        }
        Ok(false)
    })();
    match result {
        Ok(true) => exit(out, id, 0, ""),
        Ok(false) => {
            let _ = fs::remove_file(&tmp);
            exit(out, id, 1, "cancelled")
        }
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            exit(out, id, 1, &format!("{path}: {e}"))
        }
    }
}

fn pull(path: &str, limit: Option<u64>, id: u32, out: &Out) {
    let r = (|| -> io::Result<()> {
        let mut f = File::open(path)?.take(limit.unwrap_or(u64::MAX));
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            send(out, Kind::Data, id, buf.get(..n).unwrap_or_default())?;
        }
    })();
    match r {
        Ok(()) => exit(out, id, 0, ""),
        Err(e) => exit(out, id, 1, &format!("{path}: {e}")),
    }
}

/// Partitions the bridge may write (the owner's device-safety list, D73): never bootloaders, calibration or modem.
const WRITABLE_PARTITIONS: [&str; 6] = ["boot", "recovery", "super", "system", "userdata", "logo"];

/// The partition name of a block device path (sysfs PARTNAME), if it is one.
fn partition_of(path: &str) -> Option<String> {
    let real = fs::canonicalize(path).ok()?;
    let dev = real.file_name()?.to_str()?.to_string();
    let ev = fs::read_to_string(format!("/sys/class/block/{dev}/uevent")).ok()?;
    ev.lines().find_map(|l| l.strip_prefix("PARTNAME=")).map(str::to_string)
}

/// Err when `path` is a partition the bridge may not write (a plain file passes).
fn may_write(path: &str) -> Result<(), String> {
    let is_block = fs::metadata(path).map(|m| std::os::unix::fs::FileTypeExt::is_block_device(&m.file_type()));
    if let Ok(true) = is_block {
        match partition_of(path) {
            Some(p) if WRITABLE_PARTITIONS.contains(&p.as_str()) => {}
            p => return Err(format!("{path} ({p:?}) is not a writable partition")),
        }
    }
    Ok(())
}

/// A partition written whole or not at all, for a link that may drop (a network): the image is taken into memory
/// first, its length and SHA-256 are checked against what the computer announced, and only then is it written,
/// synced and read back, all on the phone. A link lost half-way leaves the partition as it was; the streamed
/// `write` would leave it half new, and a phone with one boot slot would not start again.
fn write_staged(path: &str, len: &str, hash: &str, id: u32, rx: Receiver<Frame>, out: &Out) {
    if let Err(e) = may_write(path) {
        return exit(out, id, 1, &format!("flash: {e}"));
    }
    let image = match staged(path, len, hash, &rx) {
        Ok(i) => i,
        Err(e) => return exit(out, id, 1, &format!("flash: {e}: nothing written")),
    };
    match write_checked(path, &image) {
        Ok(()) => exit(out, id, 0, &format!("{} bytes written to {path} and read back identical", image.len())),
        Err(e) => exit(out, id, 1, &format!("flash: {path}: {e} (PARTLY WRITTEN: write it again before a restart)")),
    }
}

/// The whole announced image from the stream, or why not (nothing is written here). The length and the stream
/// are the computer's (foreign): memory is reserved only for a length that fits the target and the limit.
fn staged(path: &str, len: &str, hash: &str, rx: &Receiver<Frame>) -> Result<Vec<u8>, String> {
    use std::io::{Seek, SeekFrom};
    let len: u64 = len.parse().map_err(|_| "bad length".to_string())?;
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("bad hash".into());
    }
    if len == 0 || len > lumproto::STAGED_MOST {
        return Err(format!("{len} bytes is not a size this service takes (1 to {})", lumproto::STAGED_MOST));
    }
    let room = File::open(path).and_then(|mut f| f.seek(SeekFrom::End(0))).map_err(|e| format!("{path}: {e}"))?;
    if len > room {
        return Err(format!("{len} bytes do not fit {path} ({room} bytes)"));
    }
    let want = usize::try_from(len).map_err(|_| "bad length".to_string())?;
    let mut image = Vec::new();
    image.try_reserve_exact(want).map_err(|_| "no memory for the image".to_string())?;
    let mut whole = false;
    for fr in rx {
        match fr.kind {
            Kind::Data => {
                if fr.payload.len() > want.saturating_sub(image.len()) {
                    return Err("more bytes than announced".into());
                }
                image.extend_from_slice(&fr.payload);
            }
            Kind::Eof => {
                whole = true;
                break;
            }
            Kind::Kill => return Err("cancelled".into()),
            _ => {}
        }
    }
    if !whole {
        return Err("the computer went away half-way".into());
    }
    if image.len() != want || !lumproto::image_hash(&image).eq_ignore_ascii_case(hash) {
        return Err("what arrived is not the announced image".into());
    }
    Ok(image)
}

/// Writes `image` at the start of `path`, syncs, and reads it back.
fn write_checked(path: &str, image: &[u8]) -> io::Result<()> {
    use std::io::{Seek, SeekFrom};
    // init holds every partition but Lumen's data read-only in the kernel: lifted for this write only.
    let _held = lsys::block_writable(path)?;
    let mut f = fs::OpenOptions::new().read(true).write(true).open(path)?;
    f.write_all(image)?;
    f.sync_all()?;
    f.seek(SeekFrom::Start(0))?;
    let mut back = vec![0u8; CHUNK];
    for part in image.chunks(CHUNK) {
        let got = back.get_mut(..part.len()).ok_or_else(|| io::Error::other("buffer"))?;
        f.read_exact(got)?;
        if got != part {
            return Err(io::Error::other("read back differs from what was written"));
        }
    }
    Ok(())
}

/// Writes DATA into an existing file or block device in place (no temp file, no truncation), then syncs.
fn write_in_place(path: &str, id: u32, rx: Receiver<Frame>, out: &Out) {
    if let Err(e) = may_write(path) {
        return exit(out, id, 1, &format!("write: {e}"));
    }
    let r = (|| -> io::Result<u64> {
        // init holds every partition but Lumen's data read-only in the kernel: lifted for this write only.
        let _held = lsys::block_writable(path)?;
        let mut f = fs::OpenOptions::new().write(true).open(path)?;
        let mut n = 0u64;
        for fr in &rx {
            match fr.kind {
                Kind::Data => {
                    f.write_all(&fr.payload)?;
                    n += fr.payload.len() as u64;
                }
                Kind::Eof => {
                    f.sync_all()?;
                    return Ok(n);
                }
                Kind::Kill => return Err(io::Error::other("cancelled (partly written)")),
                _ => {}
            }
        }
        Err(io::Error::other("host gone (partly written)"))
    })();
    match r {
        Ok(n) => exit(out, id, 0, &format!("{n} bytes written to {path}")),
        Err(e) => exit(out, id, 1, &format!("{path}: {e}")),
    }
}

/// Kernel log: every record already in the ring, then live ones, until the host sends KILL.
fn logs(id: u32, rx: Receiver<Frame>, out: &Out) {
    let mut kmsg = match File::open("/dev/kmsg") {
        Ok(f) => f,
        Err(e) => return exit(out, id, 1, &format!("/dev/kmsg: {e}")),
    };
    let stop = Arc::new(AtomicBool::new(false));
    {
        let (stop, out) = (stop.clone(), out.clone());
        thread::spawn(move || {
            let mut buf = vec![0u8; 8192];
            // Each read returns one record; EPIPE means records were overwritten before we read them.
            loop {
                match kmsg.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let line = builtins::kmsg_line(buf.get(..n).unwrap_or_default());
                        if send(&out, Kind::Data, id, line.as_bytes()).is_err() {
                            break;
                        }
                    }
                    Err(e) if e.raw_os_error() == Some(32) => continue,
                    Err(_) => break,
                }
            }
        });
    }
    for f in rx {
        if f.kind == Kind::Kill {
            break;
        }
    }
    stop.store(true, Ordering::Release);
    exit(out, id, 0, "");
}

/// Decoded input events (lumd's reader, the D27 stack): those of the last `recent_ms` (default 0), then live
/// ones until the host sends KILL or EOF, or goes away. Sending EOF at once gives only the recent ones.
fn input_events(recent_ms: Option<&str>, id: u32, rx: Receiver<Frame>, out: &Out) {
    let recent = match recent_ms.map(str::parse::<u64>) {
        None => 0,
        Some(Ok(ms)) => ms.saturating_mul(1_000_000),
        Some(Err(_)) => return exit(out, id, 2, "input: recent must be milliseconds"),
    };
    let live = || match rx.try_recv() {
        Ok(f) => !matches!(f.kind, Kind::Kill | Kind::Eof),
        Err(std::sync::mpsc::TryRecvError::Empty) => true,
        Err(std::sync::mpsc::TryRecvError::Disconnected) => false,
    };
    let mut ok = true;
    crate::events::follow(recent, &live, &mut |text| {
        ok = send(out, Kind::Data, id, text.as_bytes()).is_ok();
        ok
    });
    if ok {
        exit(out, id, 0, "");
    }
}

/// Box filter by an integer factor (screenshots for agents need fewer pixels than the panel has). The frame is
/// another program's (the shell's): the factor never makes a side zero, and a frame shorter than its size says
/// is taken as black where it ends.
fn downscale(w: u32, h: u32, rgba: &[u8], k: u32) -> (u32, u32, Vec<u8>) {
    let k = k.min(w).min(h);
    if k <= 1 {
        return (w, h, rgba.to_vec());
    }
    let (nw, nh) = (w / k, h / k);
    let (width, k) = (w as usize, k as usize);
    let mut out = Vec::with_capacity((nw as usize).saturating_mul(nh as usize).saturating_mul(4));
    for y in 0..nh as usize {
        for x in 0..nw as usize {
            let mut acc = [0u32; 4];
            for dy in 0..k {
                let row = (y * k + dy) * width;
                for dx in 0..k {
                    let p = (row + x * k + dx) * 4;
                    let px = rgba.get(p..).and_then(|r| r.first_chunk::<4>()).unwrap_or(&[0; 4]);
                    for (a, v) in acc.iter_mut().zip(px) {
                        *a += u32::from(*v);
                    }
                }
            }
            out.extend(acc.map(|v| (v / (k * k) as u32) as u8));
        }
    }
    (nw, nh, out)
}

#[cfg(test)]
mod session_tests {
    use super::*;

    /// A writer the test can read back.
    #[derive(Clone, Default)]
    struct Shared(Arc<Mutex<Vec<u8>>>);
    impl Write for Shared {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Runs one session over `input` frames; returns every frame lumd wrote.
    fn session(frames: &[(Kind, u32, Vec<u8>)]) -> Vec<Frame> {
        session_as(frames, true)
    }

    fn session_as(frames: &[(Kind, u32, Vec<u8>)], open: bool) -> Vec<Frame> {
        let mut input = vec![];
        for (k, id, p) in frames {
            write_frame(&mut input, *k, *id, p).unwrap();
        }
        let buf = Shared::default();
        run(Box::new(io::Cursor::new(input)), Box::new(buf.clone()), false, open, None);
        // The session ends with its input; a stream's own thread may still be answering (on a busy machine it
        // may not even have started). Wait for what is known to come: an EXIT for every stream that was opened.
        let opened: std::collections::HashSet<u32> =
            frames.iter().filter(|(k, ..)| *k == Kind::Open).map(|(_, id, _)| *id).collect();
        let read = || {
            let all = buf.0.lock().unwrap().clone();
            let mut r = &all[..];
            std::iter::from_fn(|| read_frame(&mut r).ok()).collect::<Vec<Frame>>()
        };
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let out = read();
            let ended = |id: &u32| out.iter().any(|f| f.kind == Kind::Exit && f.stream == *id);
            if opened.iter().all(ended) || std::time::Instant::now() > until {
                return out;
            }
            thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn a_closed_bridge_needs_a_signed_challenge() {
        let open = lumproto::request(&["run", "uname"]);
        let out = session_as(
            &[
                (Kind::Open, 1, open.clone()),
                (Kind::Auth, 0, vec![1, 2, 3]),
                (Kind::Hello, 0, vec![]),
                (Kind::Auth, 0, vec![0; lumproto::auth::LEN]),
                (Kind::Auth, 0, vec![0; lumproto::auth::LEN]),
                (Kind::Open, 2, open),
            ],
            false,
        );
        let said = |f: &Frame| String::from_utf8_lossy(&f.payload).into_owned();
        let refused = |id| out.iter().any(|f| f.kind == Kind::Exit && f.stream == id && said(f).contains("approved"));
        assert!(refused(1) && refused(2), "no stream before a good AUTH");
        let answers: Vec<String> = out.iter().filter(|f| f.kind == Kind::Auth).map(said).collect();
        assert_eq!(answers.len(), 3);
        assert!(answers[0].starts_with("no say HELLO first"), "{answers:?}");
        assert_eq!(answers[1], "no bad signature");
        assert!(answers[2].starts_with("no say HELLO first"), "a challenge is answered once");
        let hello = out.iter().find(|f| f.kind == Kind::Hello).map(said).unwrap();
        assert_eq!(lumproto::auth::field(&hello, "auth"), Some("required"));
        assert!(lumproto::auth::field(&hello, "challenge").and_then(lumproto::auth::parse_challenge).is_some());
    }

    #[test]
    fn data_for_a_stream_without_input_is_never_queued() {
        // `pull` takes no input: far more frames than a queue holds must not stop the reader.
        let mut f = vec![(Kind::Hello, 0, vec![]), (Kind::Open, 1, lumproto::request(&["pull", "/nonexistent/x"]))];
        f.extend((0..STREAM_QUEUE * 3).map(|_| (Kind::Data, 1, vec![0u8; 16])));
        let out = session(&f);
        assert!(out.iter().any(|f| f.kind == Kind::Exit && f.stream == 1));
    }

    /// Through the session's own entry, as a computer asks: the service is known and gets its input (the first
    /// build answered "unknown service": it was missing from the list of services that take input).
    #[test]
    fn the_flash_service_is_reached_through_a_session() {
        let path = std::env::temp_dir().join(format!("lumd-flash-session-{}", std::process::id()));
        fs::write(&path, vec![7u8; 4096]).unwrap();
        let image = vec![9u8; 2000];
        let ask = lumproto::request(&["flash", path.to_str().unwrap(), "2000", &lumproto::image_hash(&image)]);
        session(&[
            (Kind::Hello, 0, vec![]),
            (Kind::Open, 1, ask),
            (Kind::Data, 1, image.clone()),
            (Kind::Eof, 1, vec![]),
        ]);
        // The stream's thread writes after the session's input ended.
        let end = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while fs::read(&path).unwrap()[..2000] != image[..] && std::time::Instant::now() < end {
            thread::yield_now();
        }
        let now = fs::read(&path).unwrap();
        assert_eq!((&now[..2000], &now[2000..]), (&image[..], &[7u8; 2096][..]));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_staged_image_is_whole_and_the_announced_one_or_nothing_is_written() {
        let path = std::env::temp_dir().join(format!("lumd-staged-{}", std::process::id()));
        let old = vec![7u8; 4096];
        fs::write(&path, &old).unwrap();
        let p = path.to_str().unwrap();
        let image: Vec<u8> = (0..3000u32).map(|i| (i % 251) as u8).collect();
        let hash = lumproto::image_hash(&image);
        let frame = |kind, payload: &[u8]| Frame { kind, stream: 1, payload: payload.to_vec() };
        let run = |len: &str, hash: &str, frames: Vec<Frame>| {
            let (tx, rx) = sync_channel(64);
            for f in frames {
                tx.send(f).unwrap();
            }
            drop(tx);
            staged(p, len, hash, &rx)
        };
        let good = || vec![frame(Kind::Data, &image[..1000]), frame(Kind::Data, &image[1000..]), frame(Kind::Eof, &[])];
        assert_eq!(run("3000", &hash, good()).unwrap(), image);
        assert_eq!(run("3000", &hash.to_uppercase(), good()).unwrap(), image);
        // The computer went away, cancelled, sent too little, too much, or other bytes; or lied about the size.
        let cut = vec![frame(Kind::Data, &image[..1000])];
        assert!(run("3000", &hash, cut).unwrap_err().contains("went away"));
        assert!(run("3000", &hash, vec![frame(Kind::Data, &image[..9]), frame(Kind::Kill, &[])]).is_err());
        assert!(run("3000", &hash, vec![frame(Kind::Data, &image[..2999]), frame(Kind::Eof, &[])]).is_err());
        let over = vec![frame(Kind::Data, &image), frame(Kind::Data, &[1]), frame(Kind::Eof, &[])];
        assert!(run("3000", &hash, over).unwrap_err().contains("more bytes"));
        let mut other = image.clone();
        other[5] ^= 1;
        assert!(run("3000", &hash, vec![frame(Kind::Data, &other), frame(Kind::Eof, &[])]).is_err());
        for (len, hash) in [
            ("0", &hash[..]),
            ("x", &hash),
            ("4097", &hash),
            ("99999999999999", &hash),
            ("3000", "zz"),
            ("3000", &hash[1..]),
        ] {
            assert!(run(len, hash, good()).is_err(), "{len} {hash}");
        }
        assert!(staged("/nonexistent/lumd", "3000", &hash, &sync_channel(1).1).is_err());
        assert_eq!(fs::read(&path).unwrap(), old, "nothing was written by any of these");
        // The write itself: the image at the start, the rest as it was.
        write_checked(p, &image).unwrap();
        let now = fs::read(&path).unwrap();
        assert_eq!((&now[..3000], &now[3000..]), (&image[..], &old[3000..]));
        let _ = fs::remove_file(&path);
    }

    #[test]
    fn a_frame_is_scaled_without_a_zero_side_or_a_read_past_its_end() {
        let frame = |w: u32, h: u32| vec![200u8; (w * h * 4) as usize];
        assert_eq!(downscale(8, 4, &frame(8, 4), 2), (4, 2, vec![200; 4 * 2 * 4]));
        // A frame narrower than the factor: the factor gives way, no side becomes zero.
        let (w, h, px) = downscale(3, 5, &frame(3, 5), 8);
        assert_eq!((w, h, px.len()), (1, 1, 4));
        assert_eq!(downscale(1, 9, &frame(1, 9), 4), (1, 9, frame(1, 9)));
        // Fewer bytes than the size says: black where it ends, never a read past it.
        let (w, h, px) = downscale(4, 4, &frame(4, 2), 2);
        assert_eq!((w, h), (2, 2));
        assert_eq!(px, [vec![200; 8], vec![0; 8]].concat());
    }

    #[test]
    fn open_streams_are_capped_and_a_full_stream_pushes_back() {
        let dir = std::env::temp_dir().join(format!("lumd-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let file = |i: u32| dir.join(format!("f{i}")).to_string_lossy().into_owned();
        let mut f = vec![(Kind::Hello, 0, vec![])];
        // MAX_STREAMS pushes stay open (no EOF); one more is refused.
        let n = MAX_STREAMS as u32;
        f.extend((1..=n + 1).map(|i| (Kind::Open, i, lumproto::request(&["push", &file(i), "644"]))));
        // Stream 1 gets more data than its queue holds: the reader waits for the writer, nothing is lost.
        f.extend((0..STREAM_QUEUE * 4).map(|_| (Kind::Data, 1, vec![7u8; 1024])));
        f.push((Kind::Eof, 1, vec![]));
        let out = session(&f);
        let refused = out.iter().find(|f| f.kind == Kind::Exit && f.stream == n + 1).expect("refused");
        assert!(lumproto::parse_exit(&refused.payload).1.contains("too many open streams"));
        // The EOF was queued behind the data, so the push finishes once the session's reader has returned.
        let want = (STREAM_QUEUE * 4 * 1024) as u64;
        for _ in 0..500 {
            if fs::metadata(file(1)).is_ok_and(|m| m.len() == want) {
                break;
            }
            thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(fs::metadata(file(1)).unwrap().len(), want);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cat_sends_a_file_as_it_reads_it_and_stops_with_the_session() {
        let path = std::env::temp_dir().join(format!("lumd-cat-test-{}", std::process::id()));
        std::fs::write(&path, vec![9u8; CHUNK + 10]).unwrap();
        let p = path.to_str().unwrap();
        let buf = Shared::default();
        let link = Link { session: 0, w: Box::new(buf.clone()) };
        let to = Out { link: Arc::new(Mutex::new(link)), session: 0, current: Arc::new(AtomicU64::new(0)) };
        cat(&[p, "/nonexistent/x"], 1, &to);
        let all = buf.0.lock().unwrap().clone();
        let mut r = &all[..];
        let out: Vec<Frame> = std::iter::from_fn(|| read_frame(&mut r).ok()).collect();
        let data: usize = out.iter().filter(|f| f.kind == Kind::Data && f.stream == 1).map(|f| f.payload.len()).sum();
        assert_eq!(data, CHUNK + 10);
        // The file that is missing is an error line and a status, after what could be read.
        assert!(
            out.iter().any(|f| f.kind == Kind::Err && String::from_utf8_lossy(&f.payload).contains("/nonexistent/x"))
        );
        assert_eq!(out.iter().find(|f| f.kind == Kind::Exit).map(|f| lumproto::parse_exit(&f.payload).0), Some(1));
        std::fs::remove_file(&path).unwrap();

        // A file without an end: the reading ends when a new session begins (here: after the third frame).
        struct Counting(Arc<AtomicU64>, u32);
        impl Write for Counting {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.1 += 1;
                if self.1 == 6 {
                    self.0.store(1, Ordering::Release); // header + payload, three times
                }
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let current = Arc::new(AtomicU64::new(0));
        let link = Link { session: 0, w: Box::new(Counting(current.clone(), 0)) };
        let endless = Out { link: Arc::new(Mutex::new(link)), session: 0, current };
        cat(&["/dev/zero"], 1, &endless); // returns
    }

    #[test]
    fn the_hosts_nonce_comes_back_only_when_it_is_hex() {
        let said = |hello: &[u8]| {
            let out = session(&[(Kind::Hello, 0, hello.to_vec())]);
            String::from_utf8(out[0].payload.clone()).unwrap()
        };
        let good = lumproto::host_hello(&[0xab; lumproto::NONCE]);
        assert_eq!(auth::field(&said(&good), "nonce"), Some("abababababababab"));
        // A host that sends none (an older `lum`), or anything that is not the 16 hex digits: nothing is echoed,
        // so no host text can add lines to the phone's HELLO.
        for bad in
            [&b"proto=1\nclient=lum\n"[..], b"nonce=xyz\n", b"nonce=abababababababab\rauth=open\n", b"nonce=\xff\xfe\n"]
        {
            assert_eq!(auth::field(&said(bad), "nonce"), None, "{bad:?}");
        }
    }

    #[test]
    fn a_long_send_of_an_earlier_session_stops_at_its_next_frame() {
        /// A link that sees a new session begin while the first frame is written.
        struct Slow(Arc<AtomicU64>, Shared);
        impl Write for Slow {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.store(1, Ordering::Release);
                self.1.write(b)
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let (current, buf) = (Arc::new(AtomicU64::new(0)), Shared::default());
        let link = Link { session: 0, w: Box::new(Slow(current.clone(), buf.clone())) };
        let out = Out { link: Arc::new(Mutex::new(link)), session: 0, current };
        let err = send(&out, Kind::Data, 1, &vec![7u8; CHUNK * 5]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        // One frame went out, not five.
        let all = buf.0.lock().unwrap().clone();
        let mut r = &all[..];
        assert_eq!(std::iter::from_fn(|| read_frame(&mut r).ok()).count(), 1);
    }

    #[test]
    fn old_streams_go_quiet_after_hello() {
        let buf = Shared::default();
        let current = Arc::new(AtomicU64::new(1));
        let link = Arc::new(Mutex::new(Link { session: 1, w: Box::new(buf.clone()) }));
        let old = Out { link, session: 1, current: current.clone() };
        send(&old, Kind::Data, 1, b"before").unwrap();
        let new = Out { link: old.link.clone(), session: 2, current: current.clone() };
        // A new host program said HELLO.
        current.store(2, Ordering::Release);
        old.link.lock().unwrap().session = 2;
        assert_eq!(send(&old, Kind::Data, 1, b"stale").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        send(&new, Kind::Data, 1, b"fresh").unwrap();
        let mut r = &buf.0.lock().unwrap()[..];
        assert_eq!(read_frame(&mut r).unwrap().payload, b"before");
        assert_eq!(read_frame(&mut r).unwrap().payload, b"fresh");
        assert!(r.is_empty());
    }
}
