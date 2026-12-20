//! lumd: the phone side of the Lumen bridge (D22, docs/LUMBRIDGE.md).
//!
//! `lumd [--usb] [--net [PORT]] [--tcp PORT] [--allow-reboot] [--setup NODE]`. USB: own configfs gadget + FunctionFS (any phone
//! with a UDC). `--tcp` binds 127.0.0.1 only and is plain. `--net` listens on the network: every session there is
//! encrypted and needs an approved key (D62 (3), `lumproto::secure`), in dev builds too.
//!
//! Two builds (D42, D62): the dev build (feature `dev`, dev images only) is the open bridge; the release build lets
//! in only hosts that sign the session's challenge with a key approved on the phone, and init starts it only when
//! developer mode is switched on at boot.
//!
//! `--setup NODE` is set-up mode (D105, [`setup`]): the only thing taken, from any computer, is Lumen's programs
//! image, written to NODE and kept only if it is the image the signed ramdisk names.

// The root bridge reads what a computer sends, over USB and the network: no index, no unwrap.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

mod builtins;
mod events;
mod gate;
mod inject;
mod session;
mod setup;
mod usb;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

/// The open dev bridge (D42): sessions need no AUTH. Its log names it, which is also how `xtask image` tells a dev
/// lumd from the release one.
pub const OPEN: bool = cfg!(feature = "dev");

pub static ALLOW_REBOOT: AtomicBool = AtomicBool::new(false);

/// One write per line: stderr is /dev/kmsg under lumen-init, where every write() becomes its own record.
fn log(msg: &str) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(format!("lumd: {msg}\n").as_bytes());
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut tcp = None;
    let mut net = None;
    let mut want_usb = false;
    let mut i = 0;
    while let Some(arg) = args.get(i) {
        match arg.as_str() {
            "--usb" => want_usb = true,
            "--allow-reboot" => ALLOW_REBOOT.store(true, Ordering::Relaxed),
            "--setup" => {
                i += 1;
                if let Err(e) = setup::begin(args.get(i).map(String::as_str).unwrap_or_default()) {
                    eprintln!("lumd: set-up: {e}");
                    std::process::exit(2);
                }
            }
            "--net" => {
                // An optional port of its own (a second bridge beside the image's, to try a new build).
                let port = args.get(i.saturating_add(1)).and_then(|p| p.parse().ok());
                if port.is_some() {
                    i += 1;
                }
                net = Some(port.unwrap_or(lumproto::NET_PORT));
            }
            "--tcp" => {
                i += 1;
                tcp = Some(args.get(i).and_then(|p| p.parse().ok()).unwrap_or(lumproto::TCP_PORT));
            }
            a => {
                eprintln!(
                    "lumd: unknown argument {a}\nusage: lumd [--usb] [--net [PORT]] [--tcp PORT] [--allow-reboot] [--setup NODE]"
                );
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if tcp.is_none() && !want_usb && net.is_none() {
        tcp = Some(lumproto::TCP_PORT);
    }
    #[cfg(feature = "dev")]
    log("open bridge (D42): no authentication");
    // The set-up receiver of a release image takes one image and nothing else (D105, D90 least privilege): it
    // makes no input devices and reads none.
    if OPEN || !setup::active() {
        inject::init();
        events::start();
    }
    let mut workers = Vec::new();
    if let Some(port) = tcp {
        workers.push(thread::spawn(move || serve_tcp(port)));
    }
    if let Some(port) = net {
        workers.push(thread::spawn(move || serve_net(port)));
    }
    if want_usb {
        workers.push(thread::spawn(|| {
            if let Err(e) = usb::serve() {
                log(&format!("usb: {e}"));
            }
        }));
    }
    for w in workers {
        let _ = w.join();
    }
}

fn serve_tcp(port: u16) {
    let l = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => return log(&format!("tcp {port}: {e}")),
    };
    log(&format!("listening on 127.0.0.1:{port}"));
    for conn in l.incoming().flatten() {
        let _ = conn.set_nodelay(true);
        thread::spawn(move || {
            let peer = conn.peer_addr().map(|a| a.to_string()).unwrap_or_default();
            let w = match conn.try_clone() {
                Ok(w) => w,
                Err(e) => return log(&format!("tcp: {e}")),
            };
            log(&format!("session from {peer}"));
            let end = session::run(Box::new(conn), Box::new(w), false, OPEN, None);
            log(&format!("session {peer} ended: {end}"));
        });
    }
}

/// Sessions that have not signed in yet are few at once: a stranger on the network cannot take many threads.
const NET_WAITING: usize = 4;
/// How long a computer gets for the key exchange.
const NET_WAIT: std::time::Duration = std::time::Duration::from_secs(8);

/// A debug image's hold while its network port listens, and the switch for it (`lum run awake off|on`): work on
/// what the phone does asleep (W2) needs a debug phone that sleeps. The hold of a running session stays.
#[cfg(feature = "dev")]
pub fn listening_awake(on: bool) -> String {
    static HOLD: std::sync::Mutex<Option<lsys::event::Awake>> = std::sync::Mutex::new(None);
    let Ok(mut h) = HOLD.lock() else { return "the hold is broken".into() };
    if !on {
        *h = None;
        return "it may sleep when no computer is talking to it".into();
    }
    match lsys::event::Awake::hold() {
        Ok(a) => {
            *h = Some(a);
            "it stays awake while this port listens, as with a cable in".into()
        }
        Err(e) => format!("staying awake: {e}"),
    }
}

/// The network listener (D62 (3)): an encrypted session, then the usual one inside it, never open.
fn serve_net(port: u16) {
    use lumproto::secure;
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicUsize;
    static WAITING: AtomicUsize = AtomicUsize::new(0);
    let approved = || std::fs::read_to_string(lumproto::auth::KEYS).is_ok_and(|k| !k.trim().is_empty());
    let l = match TcpListener::bind(("0.0.0.0", port)) {
        Ok(l) => l,
        Err(e) => return log(&format!("network port {port}: {e}")),
    };
    log(&format!("network: listening on port {port} (encrypted, approved keys only)"));
    // A debug image is worked on over this port as over a cable, and a cable holds a phone awake. Asleep, this
    // phone is woken by every broadcast on the network and loses its Wi-Fi link over and over (AUDIT O8: the
    // Wi-Fi driver is not yet told what may wake the phone), so a computer often cannot reach it.
    #[cfg(feature = "dev")]
    log(&format!("network: DEBUG PHONE: {}", listening_awake(true)));
    for mut conn in l.incoming().flatten() {
        // While the owner approved no computer nobody can sign in: closed at once, not a byte read.
        if !approved() {
            continue;
        }
        if WAITING.fetch_add(1, Ordering::SeqCst) >= NET_WAITING {
            WAITING.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        thread::spawn(move || {
            let peer = conn.peer_addr().map(|a| a.ip().to_string()).unwrap_or_default();
            // A computer is talking to the phone: it stays awake for as long as the session lasts, as it does
            // with a cable in. Asleep, the phone is woken by a packet that arrives, but not to send an answer
            // it owes: a long answer (a partition read back) stopped half-way and the computer waited for ever.
            let awake = lsys::event::Awake::hold().map_err(|e| log(&format!("network: staying awake: {e}"))).ok();
            // The other half: a computer that vanished must not hold the phone awake. The kernel asks a silent
            // one and ends the session within a minute.
            if let Err(e) = lsys::tcp_keepalive(&conn, 30, 10, 3) {
                log(&format!("network: {peer}: no dead-peer check: {e}"));
            }
            let _ = conn.set_nodelay(true);
            let _ = conn.set_read_timeout(Some(NET_WAIT));
            let _ = conn.set_write_timeout(Some(NET_WAIT));
            let exchanged = (|| {
                let mut hello = [0u8; secure::HELLO];
                conn.read_exact(&mut hello).ok()?;
                let mut random = [0u8; 64];
                lsys::random(&mut random).ok()?;
                let (reply, keys) = secure::answer(&hello, random)?;
                conn.write_all(&reply).ok()?;
                Some(keys)
            })();
            let Some(keys) = exchanged else {
                WAITING.fetch_sub(1, Ordering::SeqCst);
                return log(&format!("network: {peer}: no key exchange"));
            };
            let _ = conn.set_write_timeout(None);
            let Ok(w) = conn.try_clone() else {
                WAITING.fetch_sub(1, Ordering::SeqCst);
                return;
            };
            let (read_key, write_key) = keys.for_phone();
            let signed_in = Arc::new(AtomicBool::new(false));
            // Until it signs in the session keeps its place among the waiting and its short time to speak.
            let reader = UntilSignedIn { conn, signed_in: signed_in.clone(), waiting: Some(&WAITING) };
            let end = session::run(
                Box::new(secure::Opener::new(reader, read_key)),
                Box::new(secure::Sealer::new(w, write_key)),
                false,
                OPEN,
                Some(session::Net { bind: keys.bind, signed_in }),
            );
            log(&format!("network: session {peer} ended: {end}"));
            drop(awake);
        });
    }
}

/// A network session's reader: a computer that has not signed in must speak within [`NET_WAIT`] and counts as
/// waiting; once it signed in it may sit idle like a session on USB.
struct UntilSignedIn {
    conn: std::net::TcpStream,
    signed_in: Arc<AtomicBool>,
    waiting: Option<&'static std::sync::atomic::AtomicUsize>,
}

impl UntilSignedIn {
    fn leave_waiting(&mut self) {
        if let Some(w) = self.waiting.take() {
            w.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl std::io::Read for UntilSignedIn {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.waiting.is_some() && self.signed_in.load(Ordering::SeqCst) {
            self.leave_waiting();
            self.conn.set_read_timeout(None)?;
        }
        self.conn.read(buf)
    }
}

impl Drop for UntilSignedIn {
    fn drop(&mut self) {
        self.leave_waiting();
    }
}
