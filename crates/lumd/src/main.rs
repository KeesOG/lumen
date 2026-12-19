//! lumd: the phone side of the Lumen bridge (D22, docs/LUMBRIDGE.md).
//!
//! `lumd [--usb] [--tcp PORT] [--allow-reboot] [--setup NODE]`. USB: own configfs gadget + FunctionFS (any phone with a UDC).
//! TCP binds 127.0.0.1 only: network access waits for an encrypted session (D62 (3)).
//!
//! Two builds (D42, D62): the dev build (feature `dev`, dev images only) is the open bridge; the release build lets
//! in only hosts that sign the session's challenge with a key approved on the phone, and init starts it only when
//! developer mode is switched on at boot.
//!
//! `--setup NODE` is set-up mode (D105, [`setup`]): the only thing taken, from any computer, is Lumen's programs
//! image, written to NODE and kept only if it is the image the signed ramdisk names.

mod builtins;
mod events;
mod gate;
mod inject;
mod session;
mod setup;
mod usb;

use std::net::TcpListener;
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
    let mut want_usb = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--usb" => want_usb = true,
            "--allow-reboot" => ALLOW_REBOOT.store(true, Ordering::Relaxed),
            "--setup" => {
                i += 1;
                if let Err(e) = setup::begin(args.get(i).map(String::as_str).unwrap_or_default()) {
                    eprintln!("lumd: set-up: {e}");
                    std::process::exit(2);
                }
            }
            "--tcp" => {
                i += 1;
                tcp = Some(args.get(i).and_then(|p| p.parse().ok()).unwrap_or(lumproto::TCP_PORT));
            }
            a => {
                eprintln!(
                    "lumd: unknown argument {a}\nusage: lumd [--usb] [--tcp PORT] [--allow-reboot] [--setup NODE]"
                );
                std::process::exit(2);
            }
        }
        i += 1;
    }
    if tcp.is_none() && !want_usb {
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
            let end = session::run(Box::new(conn), Box::new(w), false, OPEN);
            log(&format!("session {peer} ended: {end}"));
        });
    }
}
