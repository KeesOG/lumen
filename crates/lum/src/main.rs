//! lum: the host side of the Lumen bridge (D22, docs/LUMBRIDGE.md).

mod mcp;
mod usb;

use lumproto::{Frame, Kind, parse_exit, read_frame, read_frame_packets, request, write_frame};
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::thread;

const USAGE: &str = "usage: lum [--tcp HOST:PORT] [--auth] <command>
  --auth                  sign in with this computer's key even on an open dev bridge (D62; a release phone's
                          bridge always asks for it)
  key                     show this computer's key fingerprint (the phone's developer screen shows the same)
  devices                 list Lumen phones on USB
  info                    connect and show the phone's HELLO + system info
  run <cmd> [args..]      run a built-in (ls cat ps dmesg mount uname info rm mkdir mv kill) or a binary
                          (-i forwards stdin). `lum sh \"cmd args\"` splits one string on spaces
  detach <log> <cmd> [args..]
                          start a binary that keeps running when the cable is pulled; its output goes to <log>
  wifi status|scan        the phone's Wi-Fi (W1): its state, the networks it sees
  wifi join <name> [--open]
                          join a network and save it (asks for the password, not shown; piped: its first line)
  wifi forget <name>      forget a saved network
  push <local> <remote>   copy a file to the phone
  write <remote> <text>   write text into an existing file in place (a sysfs knob, e.g. the backlight)
  install <app.lum>       install or update an app through the phone's appd (A3, D54)
  pull [--len N] <remote> <local>
                          copy a file from the phone (only its first N bytes with --len: partition headers)
  logs                    kernel log, live (Ctrl-C stops)
  tap <x> <y> [ms]        touch the screen at display pixel x,y (held ms, default 60)
  swipe <x1> <y1> <x2> <y2> [ms]
                          drag a finger in a straight line (default 300 ms)
  key <name> [down|up]    press a key: power volumeup volumedown back home menu enter backspace escape tab
                          space camera (or a Linux key code)
  pin [digits]            type a PIN on the boot PIN screen, then OK (default: the test PIN in .private/test-pin)
  input [seconds] [--recent S]
                          decoded touch and key events from every input device: those of the last S seconds,
                          then live ones for the given seconds (default: until Ctrl-C; with --recent alone: none)
  shot [file.png]         screenshot (default shot.png)
  flash <partition> <img> [--backup FILE] [--reboot recovery|bootloader]
                          write a partition (boot, recovery, super, system, userdata), verified by read-back
  reboot [bootloader|recovery]
                          restart cleanly through the phone's init (D71: processes stopped, /data released)
  poweroff                turn the phone off cleanly (the power key starts it again)
  mcp                     MCP server on stdio: lets an AI agent drive the phone (info, run, screenshot,
                          logs, tap, swipe, key, input, push, pull, reboot). Add to Claude Code: claude mcp add lumen -- lum mcp
  udev                    print the udev rule that lets your user open Lumen phones
Env: LUM_TCP=HOST:PORT instead of USB (e.g. 127.0.0.1:5038 for lumd on this machine); LUM_KEY=FILE another key
than ~/.config/lumen/host-key (made on first use).";

/// `--auth`: sign in even when the bridge is open.
static AUTH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This computer's bridge key (D62): 64 random bytes, made on first use, readable only by the user.
fn key_path() -> std::path::PathBuf {
    match std::env::var_os("LUM_KEY") {
        Some(p) => p.into(),
        None => std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config/lumen/host-key"),
    }
}

fn host_key() -> Result<lumproto::auth::HostKey, String> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = key_path();
    let shown = path.display();
    match std::fs::read(&path) {
        Ok(seed) => lumproto::auth::HostKey::from_seed(&seed).ok_or(format!("{shown}: not a lum key (64 bytes)")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut seed = [0u8; 64];
            lsys::random(&mut seed).map_err(|e| format!("random: {e}"))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .map_err(|e| format!("{shown}: {e}"))?;
            f.write_all(&seed).map_err(|e| format!("{shown}: {e}"))?;
            eprintln!("lum: made a key for this computer in {shown}");
            Ok(lumproto::auth::HostKey::new(seed))
        }
        Err(e) => Err(format!("{shown}: {e}")),
    }
}

/// Answers the phone's challenge (D62): `Ok` once the phone took this computer's key.
fn sign_in(c: &mut Conn) -> Result<(), String> {
    use lumproto::auth;
    let challenge = auth::field(&c.hello, "challenge")
        .and_then(auth::parse_challenge)
        .ok_or("the phone sent no challenge (an older lumd?)")?;
    let serial = auth::field(&c.hello, "serial").unwrap_or_default().to_string();
    let key = host_key()?;
    let mut r = [0u8; 32];
    lsys::random(&mut r).map_err(|e| format!("random: {e}"))?;
    let payload = key.sign(&challenge, &serial, r).ok_or("signing failed")?;
    send(&c.w, Kind::Auth, 0, &payload).map_err(|e| format!("auth: {e}"))?;
    loop {
        let f = c.read().map_err(|e| format!("auth: {e}"))?;
        if f.kind == Kind::Auth {
            let answer = String::from_utf8_lossy(&f.payload).into_owned();
            return match answer.strip_prefix("no ") {
                Some(why) => Err(format!("the phone refused: {why}")),
                None if answer == "ok" => Ok(()),
                None => Err(format!("auth: unexpected answer {answer:?}")),
            };
        }
    }
}

type Out = Arc<Mutex<Box<dyn Write + Send>>>;

fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("lum: {msg}");
    std::process::exit(1);
}

pub struct Conn {
    r: Box<dyn Read + Send>,
    packets: bool,
    next_id: u32,
    w: Out,
    pub hello: String,
}

fn connect(tcp: Option<String>) -> Conn {
    try_connect(tcp.as_deref()).unwrap_or_else(|e| die(e))
}

pub fn try_connect(tcp: Option<&str>) -> Result<Conn, String> {
    let packets = tcp.is_none();
    let (r, w): (Box<dyn Read + Send>, Box<dyn Write + Send>) = match tcp {
        Some(addr) => {
            let s = TcpStream::connect(addr).map_err(|e| format!("{addr}: {e}"))?;
            let _ = s.set_nodelay(true);
            (Box::new(s.try_clone().map_err(|e| e.to_string())?), Box::new(s))
        }
        None => {
            let dev = usb::find().into_iter().next().ok_or("no Lumen phone on USB (lum devices)")?;
            let (r, w) =
                usb::open(&dev).map_err(|e| format!("{e}. Allow your user once with the rule from `lum udev`"))?;
            (Box::new(r), Box::new(w))
        }
    };
    let mut c = Conn { r, packets, next_id: 1, w: Arc::new(Mutex::new(w)), hello: String::new() };
    send(&c.w, Kind::Hello, 0, format!("proto={}\nclient=lum\n", lumproto::PROTO).as_bytes())
        .map_err(|e| format!("hello: {e}"))?;
    // Frames left over from an earlier program come first: skip to lumd's HELLO.
    loop {
        let f = c.read().map_err(|e| format!("hello: {e}"))?;
        if f.kind == Kind::Hello {
            c.hello = String::from_utf8_lossy(&f.payload).into_owned();
            let required = lumproto::auth::field(&c.hello, "auth") == Some("required");
            if required || AUTH.load(std::sync::atomic::Ordering::Relaxed) {
                sign_in(&mut c)?;
            }
            return Ok(c);
        }
    }
}

impl Conn {
    fn read(&mut self) -> io::Result<Frame> {
        if self.packets { read_frame_packets(&mut self.r) } else { read_frame(&mut self.r) }
    }
}

fn send(w: &Out, kind: Kind, stream: u32, payload: &[u8]) -> io::Result<()> {
    write_frame(&mut *w.lock().unwrap_or_else(|p| p.into_inner()), kind, stream, payload)
}

/// The phone's Wi-Fi service binary; its client commands ask the running service.
const WIFID: &str = "/lumen/wifid";

/// A Wi-Fi password: typed at the terminal without echo, or the first line of piped input.
fn wifi_password() -> Result<String, String> {
    use std::io::{BufRead, IsTerminal};
    let tty = io::stdin().is_terminal();
    let stty = |arg: &str| {
        let tty = File::open("/dev/tty").map_err(|e| format!("/dev/tty: {e}"))?;
        std::process::Command::new("stty").arg(arg).stdin(tty).status().map_err(|e| format!("stty: {e}")).map(|_| ())
    };
    if tty {
        eprint!("password: ");
        stty("-echo")?;
    }
    let mut line = String::new();
    let r = io::stdin().lock().read_line(&mut line);
    if tty {
        stty("echo")?;
        eprintln!();
    }
    r.map_err(|e| format!("password: {e}"))?;
    let p = line.trim_end_matches(['\r', '\n']).to_string();
    if p.is_empty() { Err("no password (an open network: --open)".into()) } else { Ok(p) }
}

fn call(c: &mut Conn, words: &[&str], input: Option<Box<dyn Read + Send>>, sink: &mut dyn Write) -> i32 {
    try_call(c, words, input, sink, &mut io::stderr()).unwrap_or_else(|e| die(e))
}

/// Opens a stream, feeds `input` (then EOF) from a thread, routes DATA to `sink`, ERR and the exit message to
/// `err`; returns the exit status.
pub fn try_call(
    c: &mut Conn,
    words: &[&str],
    input: Option<Box<dyn Read + Send>>,
    sink: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    // A fresh stream id per call: a late EOF of an earlier call can't reach this one.
    let id = c.next_id;
    c.next_id += 1;
    send(&c.w, Kind::Open, id, &request(words)).map_err(|e| e.to_string())?;
    let w = c.w.clone();
    thread::spawn(move || {
        if let Some(mut input) = input {
            let mut buf = vec![0u8; lumproto::CHUNK];
            loop {
                match input.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if send(&w, Kind::Data, id, &buf[..n]).is_err() {
                            return;
                        }
                    }
                }
            }
        }
        let _ = send(&w, Kind::Eof, id, &[]);
    });
    loop {
        let f = c.read().map_err(|e| format!("connection lost: {e}"))?;
        if f.stream != id {
            continue;
        }
        match f.kind {
            Kind::Data => sink.write_all(&f.payload).map_err(|e| e.to_string())?,
            Kind::Err => {
                let _ = err.write_all(&f.payload);
            }
            Kind::Exit => {
                let _ = sink.flush();
                let (status, msg) = parse_exit(&f.payload);
                if !msg.is_empty() {
                    let _ = writeln!(err, "lum: {msg}");
                }
                return Ok(status);
            }
            _ => {}
        }
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut tcp = std::env::var("LUM_TCP").ok();
    if args.first().map(String::as_str) == Some("--tcp") {
        args.remove(0);
        tcp = Some(if args.is_empty() { die(USAGE) } else { args.remove(0) });
    }
    if args.first().map(String::as_str) == Some("--auth") {
        args.remove(0);
        AUTH.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let status = match a.as_slice() {
        ["devices"] => {
            for d in usb::find() {
                println!("{}\t{}\tbus {} dev {}", d.serial, d.product, d.bus, d.dev);
            }
            0
        }
        ["mcp"] => mcp::serve(tcp),
        ["key"] => {
            let k = host_key().unwrap_or_else(|e| die(e));
            println!("{}\t{}", lumproto::auth::show(&k.fingerprint()), key_path().display());
            0
        }
        ["udev"] => {
            println!("{}", usb::UDEV_RULE);
            0
        }
        ["info"] => {
            let mut c = connect(tcp);
            print!("{}", c.hello);
            call(&mut c, &["run", "info"], None, &mut io::stdout())
        }
        ["run", "-i", cmd @ ..] if !cmd.is_empty() => {
            let mut words = vec!["run"];
            words.extend_from_slice(cmd);
            call(&mut connect(tcp), &words, Some(Box::new(io::stdin())), &mut io::stdout())
        }
        ["run", cmd @ ..] if !cmd.is_empty() => {
            let mut words = vec!["run"];
            words.extend_from_slice(cmd);
            call(&mut connect(tcp), &words, None, &mut io::stdout())
        }
        ["detach", log, cmd @ ..] if !cmd.is_empty() => {
            let mut words = vec!["detach", log];
            words.extend_from_slice(cmd);
            call(&mut connect(tcp), &words, None, &mut io::stdout())
        }
        ["wifi", "join", name] => {
            let mut password = wifi_password().unwrap_or_else(|e| die(e));
            password.push('\n');
            let words = ["run", WIFID, "join", name, "-"];
            call(&mut connect(tcp), &words, Some(Box::new(io::Cursor::new(password.into_bytes()))), &mut io::stdout())
        }
        ["wifi", "join", name, "--open"] => {
            call(&mut connect(tcp), &["run", WIFID, "join", name], None, &mut io::stdout())
        }
        ["wifi", what @ ("status" | "scan")] => call(&mut connect(tcp), &["run", WIFID, what], None, &mut io::stdout()),
        ["wifi", "forget", name] => call(&mut connect(tcp), &["run", WIFID, "forget", name], None, &mut io::stdout()),
        ["sh", line] => {
            let mut words = vec!["run"];
            words.extend(line.split_whitespace());
            call(&mut connect(tcp), &words, None, &mut io::stdout())
        }
        ["push", local, remote] => {
            let f = File::open(local).unwrap_or_else(|e| die(format!("{local}: {e}")));
            let meta = f.metadata().unwrap_or_else(|e| die(e));
            let mode = format!("{:o}", meta.permissions().mode() & 0o7777);
            let t = lsys::now_ns();
            let s = call(&mut connect(tcp), &["push", remote, &mode], Some(Box::new(f)), &mut io::sink());
            if s == 0 {
                let secs = (lsys::now_ns() - t) as f64 / 1e9;
                eprintln!("{local}: {} bytes in {secs:.2} s ({:.1} MB/s)", meta.len(), meta.len() as f64 / secs / 1e6);
            }
            s
        }
        ["install", local] => {
            // A3: the file goes to the phone's /tmp, appd installs from it (checking it on its own copy), then it goes.
            let f = File::open(local).unwrap_or_else(|e| die(format!("{local}: {e}")));
            let tmp = "/tmp/lum-install.lum";
            let mut s = call(&mut connect(tcp.clone()), &["push", tmp, "600"], Some(Box::new(f)), &mut io::sink());
            if s == 0 {
                s = call(&mut connect(tcp.clone()), &["run", "/lumen/appd", "install", tmp], None, &mut io::stdout());
                let _ = call(&mut connect(tcp), &["run", "rm", tmp], None, &mut io::sink());
            }
            s
        }
        ["write", remote, text] => {
            let data = text.as_bytes().to_vec();
            call(&mut connect(tcp), &["write", remote], Some(Box::new(std::io::Cursor::new(data))), &mut io::stdout())
        }
        ["pull", remote, local] | ["pull", "--len", _, remote, local] => {
            let mut words = vec!["pull", *remote];
            if a[1] == "--len" {
                a[2].parse::<u64>().unwrap_or_else(|_| die(format!("--len: not a byte count: {}", a[2])));
                words.push(a[2]);
            }
            let tmp = format!("{local}.lum-tmp");
            let mut f = File::create(&tmp).unwrap_or_else(|e| die(format!("{tmp}: {e}")));
            let s = call(&mut connect(tcp), &words, None, &mut f);
            if s == 0 {
                std::fs::rename(&tmp, local).unwrap_or_else(|e| die(e));
            } else {
                let _ = std::fs::remove_file(&tmp);
            }
            s
        }
        ["shot"] | ["shot", _] => {
            let path = a.get(1).copied().unwrap_or("shot.png");
            let mut png = Vec::new();
            let s = call(&mut connect(tcp), &["shot"], None, &mut png);
            if s == 0 {
                std::fs::write(path, &png).unwrap_or_else(|e| die(format!("{path}: {e}")));
                eprintln!("{path} ({} KiB)", png.len() / 1024);
            }
            s
        }
        ["flash", part, img, opts @ ..] => flash(tcp, part, img, opts),
        ["logs"] => call(&mut connect(tcp), &["logs"], Some(Box::new(io::empty())), &mut io::stdout()),
        ["tap", ..] | ["swipe", ..] | ["key", ..] => call(&mut connect(tcp), &a, None, &mut io::stdout()),
        ["pin", rest @ ..] => {
            let pin = match rest.first() {
                Some(p) => p.to_string(),
                None => std::fs::read_to_string(".private/test-pin")
                    .unwrap_or_else(|e| die(format!(".private/test-pin: {e}")))
                    .trim()
                    .to_string(),
            };
            if pin.is_empty() || !pin.bytes().all(|b| b.is_ascii_digit()) {
                die("a PIN is digits");
            }
            let mut c = connect(tcp);
            let mut sink = io::sink();
            let mut s = 0;
            for d in pin.chars().map(String::from).chain(["enter".to_string()]) {
                // Quiet: the reply names the key, and a PIN is not for the terminal or its logs.
                s = try_call(&mut c, &["key", &d], None, &mut sink, &mut io::sink()).unwrap_or_else(|e| die(e));
                if s != 0 {
                    break;
                }
            }
            if s == 0 {
                eprintln!("pin: {} digits typed", pin.len());
            }
            s
        }
        ["input", rest @ ..] => {
            let secs = |s: &str| -> f64 { s.parse().unwrap_or_else(|_| die(format!("not seconds: {s}"))) };
            let (mut live, mut recent) = (None, None);
            let mut it = rest.iter();
            while let Some(w) = it.next() {
                match *w {
                    "--recent" => recent = Some(secs(it.next().unwrap_or_else(|| die(USAGE)))),
                    s => live = Some(secs(s)),
                }
            }
            let hold = match (live, recent) {
                (Some(l), _) => Hold(Some(std::time::Duration::from_secs_f64(l.clamp(0.0, 3600.0)))),
                (None, Some(_)) => Hold(Some(std::time::Duration::ZERO)),
                (None, None) => Hold(None),
            };
            let ms = ((recent.unwrap_or(0.0).clamp(0.0, 3600.0)) * 1000.0) as u64;
            call(&mut connect(tcp), &["input", &ms.to_string()], Some(Box::new(hold)), &mut io::stdout())
        }
        ["reboot"] => call(&mut connect(tcp), &["reboot"], None, &mut io::stdout()),
        ["reboot", target @ ("bootloader" | "recovery")] => {
            call(&mut connect(tcp), &["reboot", target], None, &mut io::stdout())
        }
        ["poweroff"] => call(&mut connect(tcp), &["reboot", "off"], None, &mut io::stdout()),
        _ => die(USAGE),
    };
    std::process::exit(status);
}

/// A stream input that sends nothing and ends (EOF) after the duration, or never: how a live service such as
/// `input` is told to stop.
pub struct Hold(pub Option<std::time::Duration>);

impl Read for Hold {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        match self.0.take() {
            Some(d) => thread::sleep(d),
            None => loop {
                thread::park();
            },
        }
        Ok(0)
    }
}

/// Back up (optional), write, read back and compare; then optionally reboot.
fn flash(tcp: Option<String>, part: &str, img: &str, opts: &[&str]) -> i32 {
    let opt = |name: &str| opts.iter().position(|o| *o == name).and_then(|i| opts.get(i + 1)).copied();
    let data = std::fs::read(img).unwrap_or_else(|e| die(format!("{img}: {e}")));
    let dev = format!("/dev/block/by-name/{part}");
    let mut c = connect(tcp);
    if let Some(bak) = opt("--backup") {
        let mut f = File::create(bak).unwrap_or_else(|e| die(format!("{bak}: {e}")));
        if call(&mut c, &["pull", &dev], None, &mut f) != 0 {
            die("backup failed: nothing written");
        }
        eprintln!("backup  {bak} ({} MiB)", f.metadata().map(|m| m.len() >> 20).unwrap_or(0));
    }
    let t = lsys::now_ns();
    if call(&mut c, &["write", &dev], Some(Box::new(std::io::Cursor::new(data.clone()))), &mut io::sink()) != 0 {
        die("write failed");
    }
    let mut back = Vec::new();
    if call(&mut c, &["pull", &dev, &data.len().to_string()], None, &mut back) != 0 || back != data {
        die(format!("read-back of {part} differs from {img}: restore the backup"));
    }
    eprintln!(
        "flashed {part}: {} KiB, read back identical ({:.1} s)",
        data.len() / 1024,
        (lsys::now_ns() - t) as f64 / 1e9
    );
    match opt("--reboot") {
        Some(target) => call(&mut c, &["reboot", target], None, &mut io::stdout()),
        None => 0,
    }
}
