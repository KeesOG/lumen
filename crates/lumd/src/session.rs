//! One bridge connection: HELLO, then streams, each in its own thread.

use crate::builtins;
use lumproto::{Frame, Kind, exit_payload, read_frame, read_frame_packets, write_frame};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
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
        write_frame(&mut *w, kind, stream, c)?;
    }
    Ok(())
}

fn exit(out: &Out, stream: u32, status: i32, msg: &str) {
    let _ = send(out, Kind::Exit, stream, &exit_payload(status, msg));
}

/// The phone's serial: the bootloader's, else the host name.
pub fn serial() -> String {
    props::Boot::read().serial.unwrap_or_else(|| {
        fs::read_to_string("/proc/sys/kernel/hostname").map(|s| s.trim().to_string()).unwrap_or_default()
    })
}

fn hello(challenge: &[u8; auth::CHALLENGE], open: bool) -> Vec<u8> {
    let read = |p: &str| fs::read_to_string(p).map(|s| s.trim().to_string()).unwrap_or_default();
    let serial = serial();
    let kernel = read("/proc/sys/kernel/osrelease");
    let native = std::path::Path::new("/lumen/boot.conf").exists(); // lumen-init's ramdisk
    format!(
        "proto={}\nos=lumen\nnative={native}\nserial={serial}\nkernel={kernel}\nlumd={}\nauth={}\nchallenge={}\n",
        lumproto::PROTO,
        env!("CARGO_PKG_VERSION"),
        if open { "open" } else { "required" },
        auth::hex(challenge)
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
pub fn run(mut input: Box<dyn Read + Send>, output: Box<dyn Write + Send>, packets: bool, open: bool) -> String {
    let mut out = Out { link: Arc::new(Mutex::new(Link { session: 0, w: output })), session: 0 };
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
                out.link.lock().unwrap_or_else(|p| p.into_inner()).session = out.session;
                authed = false;
                let mut c = [0u8; auth::CHALLENGE];
                if let Err(e) = lsys::random(&mut c) {
                    return format!("challenge: {e}");
                }
                challenge = Some(c);
                if let Err(e) = send(&out, Kind::Hello, 0, &hello(&c, open)) {
                    return format!("hello: {e}");
                }
            }
            Kind::Exit => {}
            Kind::Auth => {
                // A challenge is answered once: another AUTH needs a new HELLO.
                let answer = match challenge.take().map(|c| crate::gate::check(&f.payload, &c, &serial)) {
                    None => "no say HELLO first: a challenge is answered once".to_string(),
                    Some(Ok(fp)) => {
                        authed = true;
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
            Kind::Open if !authed && !open => {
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
    let input = matches!(service, "run" | "push" | "write" | "logs" | "input");
    if !input {
        drop(rx);
        return serve_no_input(service, &args, id, &out);
    }
    match (service, args.as_slice()) {
        ("run", [_, ..]) => run_cmd(&args, id, rx, &out),
        ("push", [path, mode]) => push(path, mode, id, rx, &out),
        ("write", [path]) => write_in_place(path, id, rx, &out),
        ("logs", _) => logs(id, rx, &out),
        ("input", []) => input_events(None, id, rx, &out),
        ("input", [recent]) => input_events(Some(recent), id, rx, &out),
        (s, _) => exit(&out, id, 127, &format!("unknown service or arguments: {s}")),
    }
}

fn serve_no_input(service: &str, args: &[&str], id: u32, out: &Out) {
    match service {
        "pull" if args.len() == 1 => pull(args[0], None, id, out),
        "pull" if args.len() == 2 => match args[1].parse() {
            Ok(n) => pull(args[0], Some(n), id, out),
            Err(_) => exit(out, id, 2, "pull: bad length"),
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

fn run_cmd(argv: &[&str], id: u32, rx: Receiver<Frame>, out: &Out) {
    if let Some(r) = builtins::run(argv) {
        let (status, stdout, stderr) = match r {
            Ok(text) => (0, text, String::new()),
            Err(e) => (1, String::new(), format!("{}: {e}\n", argv[0])),
        };
        let _ = send(out, Kind::Data, id, stdout.as_bytes());
        let _ = send(out, Kind::Err, id, stderr.as_bytes());
        return exit(out, id, status, "");
    }
    let mut child = match Command::new(argv[0])
        .args(&argv[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return exit(out, id, 127, &format!("{}: {e}", argv[0])),
    };
    let pid = child.id() as i32;
    let pump = |mut r: Box<dyn Read + Send>, kind: Kind| {
        let out = out.clone();
        thread::spawn(move || {
            let mut buf = vec![0u8; CHUNK];
            while let Ok(n @ 1..) = r.read(&mut buf) {
                if send(&out, kind, id, &buf[..n]).is_err() {
                    break;
                }
            }
        })
    };
    let pumps = [
        pump(Box::new(child.stdout.take().expect("piped")), Kind::Data),
        pump(Box::new(child.stderr.take().expect("piped")), Kind::Err),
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
            send(out, Kind::Data, id, &buf[..n])?;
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

/// Writes DATA into an existing file or block device in place (no temp file, no truncation), then syncs.
fn write_in_place(path: &str, id: u32, rx: Receiver<Frame>, out: &Out) {
    let is_block = fs::metadata(path).map(|m| std::os::unix::fs::FileTypeExt::is_block_device(&m.file_type()));
    if let Ok(true) = is_block {
        match partition_of(path) {
            Some(p) if WRITABLE_PARTITIONS.contains(&p.as_str()) => {}
            p => return exit(out, id, 1, &format!("write: {path} ({p:?}) is not a writable partition")),
        }
    }
    let r = (|| -> io::Result<u64> {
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
                        let line = builtins::kmsg_line(&buf[..n]);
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

/// Box filter by an integer factor (screenshots for agents need fewer pixels than the panel has).
fn downscale(w: u32, h: u32, rgba: &[u8], k: u32) -> (u32, u32, Vec<u8>) {
    if k == 1 {
        return (w, h, rgba.to_vec());
    }
    let (nw, nh, k) = (w / k, h / k, k as usize);
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    for y in 0..nh as usize {
        for x in 0..nw as usize {
            let mut acc = [0u32; 4];
            for dy in 0..k {
                let row = (y * k + dy) * w as usize;
                for dx in 0..k {
                    let p = (row + x * k + dx) * 4;
                    for c in 0..4 {
                        acc[c] += rgba[p + c] as u32;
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
        run(Box::new(io::Cursor::new(input)), Box::new(buf.clone()), false, open);
        let all = buf.0.lock().unwrap().clone();
        let mut r = &all[..];
        std::iter::from_fn(|| read_frame(&mut r).ok()).collect()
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
    fn old_streams_go_quiet_after_hello() {
        let buf = Shared::default();
        let old = Out { link: Arc::new(Mutex::new(Link { session: 1, w: Box::new(buf.clone()) })), session: 1 };
        send(&old, Kind::Data, 1, b"before").unwrap();
        let new = Out { link: old.link.clone(), session: 2 };
        old.link.lock().unwrap().session = 2; // a new host program said HELLO
        assert_eq!(send(&old, Kind::Data, 1, b"stale").unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        send(&new, Kind::Data, 1, b"fresh").unwrap();
        let mut r = &buf.0.lock().unwrap()[..];
        assert_eq!(read_frame(&mut r).unwrap().payload, b"before");
        assert_eq!(read_frame(&mut r).unwrap().payload, b"fresh");
        assert!(r.is_empty());
    }
}
