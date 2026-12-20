//! The PIN after boot (D84 lock screen, D87 Settings): the shell draws the pad and asks here; init checks the PIN
//! with the boot guard and its wrong-PIN count (D61), changes it (D69), and turns developer mode on (D62). Only
//! the shell's uid may ask. A check runs the chip chain (seconds), so this is a thread of its own, one request at
//! a time: a second asker waits its turn, which also keeps guesses from running side by side.

use pinproto::{Reply, Request};
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::time::{Duration, Instant};

/// Whether the phone is locked (D84). init's to know: the shell only shows it, so a shell that ended and started
/// again cannot come up open. Locked from power-on until the boot PIN opened /data ([`unlock`]), again whenever the
/// shell says the screen went off or the shell itself ends ([`lock`]); opened only by a right PIN check.
static LOCKED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn lock() {
    LOCKED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// The boot's PIN screen opened /data (or the phone has no PIN to ask): the owner is at the phone.
pub fn unlock() {
    LOCKED.store(false, std::sync::atomic::Ordering::SeqCst);
}

/// Locked, and there is a PIN to open it with (a phone whose key is under no PIN has nothing to lock with).
fn locked() -> bool {
    LOCKED.load(std::sync::atomic::Ordering::SeqCst) && has_pin()
}

fn has_pin() -> bool {
    matches!(crate::userdata::ask(), Ok(crate::userdata::Ask::Pin { .. }))
}

/// What a request needs from init's main loop.
pub enum Tell {
    /// Developer mode is on: the bridge's developer stage starts.
    Developer,
    /// The last allowed wrong PIN erased the key: the phone restarts and starts over (D61).
    Erased,
}

/// Binds the socket and serves it on a thread; `tell` reaches the main loop.
pub fn start(tell: impl Fn(Tell) + Send + 'static) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::create_dir_all("/dev/socket");
    let _ = std::fs::remove_file(pinproto::SOCKET);
    let l = UnixListener::bind(pinproto::SOCKET)?;
    // Root's and the shell's group's; `serve` answers the shell's uid alone.
    std::os::unix::fs::chown(pinproto::SOCKET, Some(0), Some(lsys::ids::SHELL))?;
    std::fs::set_permissions(pinproto::SOCKET, std::fs::Permissions::from_mode(0o660))?;
    std::thread::spawn(move || {
        let mut gate = Gate::default();
        for s in l.incoming() {
            let Ok(s) = s else { continue };
            serve(s, &mut gate, &tell);
        }
    });
    Ok(())
}

/// The wait owed after wrong PINs (D61: from the 5th, 30 s doubling); a request during it is not checked.
#[derive(Default)]
struct Gate {
    until: Option<Instant>,
}

impl Gate {
    fn left(&self) -> u64 {
        self.until.and_then(|t| t.checked_duration_since(Instant::now())).map_or(0, |d| d.as_secs().max(1))
    }
}

fn serve(mut s: UnixStream, gate: &mut Gate, tell: &impl Fn(Tell)) {
    let uid = lsys::peer_cred(std::os::fd::AsRawFd::as_raw_fd(&s)).map(|c| c.uid);
    if uid.as_ref().ok() != Some(&lsys::ids::SHELL) {
        crate::log(&format!("pin socket: {uid:?} may not ask"));
        return;
    }
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let mut line = Vec::with_capacity(pinproto::MAX_REQUEST);
    let read = (&mut s).take(pinproto::MAX_REQUEST as u64).read_to_end(&mut line);
    let req = read.ok().and_then(|_| Request::parse(&line));
    lsys::wipe(&mut line);
    let reply = match req {
        Some(r) => answer(&r, gate, tell),
        None => Reply::Error("not a request".into()),
    };
    let _ = s.write_all(reply.text().as_bytes());
}

fn answer(r: &Request, gate: &mut Gate, tell: &impl Fn(Tell)) -> Reply {
    // Behind the lock only the lock screen's own questions are answered.
    if locked() && !matches!(r, Request::Check(_) | Request::State | Request::Lock) {
        return Reply::Error("the phone is locked".into());
    }
    let (pin, new) = match r {
        Request::Lock => {
            lock();
            return state();
        }
        Request::Check(p) | Request::Developer(p) => (p, None),
        Request::Change(p, n) => (p, Some(n.as_slice())),
        Request::State => return state(),
        Request::Health => return Reply::Ok(crate::health::lines()),
        Request::Welcomed => {
            crate::userdata::welcomed();
            return state();
        }
        Request::Allow(hex) => {
            return match crate::devmode::allow_key(hex) {
                Ok(()) => Reply::Ok(vec![]),
                Err(e) => Reply::Error(e.to_string()),
            };
        }
        Request::Forget => {
            return match crate::devmode::forget_all() {
                Ok(()) => Reply::Ok(vec![]),
                Err(e) => Reply::Error(e.to_string()),
            };
        }
    };
    let left = gate.left();
    if left > 0 {
        return Reply::Wait(left);
    }
    match crate::userdata::check_pin(pin, new) {
        Ok(crate::userdata::Checked::Right) => {
            gate.until = None;
            unlock();
            match r {
                Request::Change(..) => crate::log("pin: changed (D69, from Settings)"),
                Request::Developer(_) => {
                    if let Err(e) = crate::devmode::switch_on() {
                        return Reply::Error(format!("developer mode: {e}"));
                    }
                    crate::log("developer: on for this boot (from Settings)");
                    tell(Tell::Developer);
                }
                _ => {}
            }
            Reply::Ok(vec![])
        }
        Ok(crate::userdata::Checked::Wrong(wrong)) => {
            crate::log(&format!("pin: wrong PIN after boot ({wrong} since the last right one)"));
            let wait = crate::userdata::wait_secs(wrong);
            gate.until = (wait > 0).then(|| Instant::now() + Duration::from_secs(wait));
            Reply::Wrong { wrong, erase_at: crate::userdata::WIPE_AT, wait }
        }
        Err(e) if crate::userdata::is_erased(&e) => {
            crate::log(&format!("pin: {e}: restarting"));
            tell(Tell::Erased);
            Reply::Erased
        }
        Err(e) => Reply::Error(e.to_string()),
    }
}

fn state() -> Reply {
    let s = crate::devmode::State::read();
    Reply::Ok(
        pinproto::State {
            pin: has_pin(),
            locked: locked(),
            developer: std::path::Path::new(lumproto::auth::DEV_DIR).exists(),
            asking: s.asking,
            allowed: s.approved,
            first_start: crate::userdata::first_start(),
            try_left: crate::try_left(),
        }
        .lines(),
    )
}
