//! Lumen's shell (M1): the home screen as a UI-toolkit app (D32) on the G2 renderer (D30), with touch read by the
//! input stack on its own thread (D27). Draws only when something changed or moves; idle, it sleeps on input.
//!
//! `shell [--target auto|composer|dmabuf|readback | --host] [--minimal] [--seconds N] [--shot-at SECS:FILE]... [--script]
//!  [--app NAME=PROGRAM]... [--play NAME] [--demo]`
//! Installed apps (A3) come from appd: each has a tile, and a tap asks appd to start it in its sandbox.
//! `--demo`: the dev demo's built-in tiles too (Mail's long list; the G3 script without `--play` uses them).
//! `--app`: an icon NAME whose window is that program's (with `--demo`, in place of the built-in tile of that name), started sandboxed by the shell itself when the tile is tapped (D49).
//! `--play NAME`: the script opens tile NAME and plays the counter app's taps in it (installed or `--app`); with
//! `--keep` it leaves the count (no Reset), to see an app keep its data (D64); with `--pick` it taps the app's
//! node 5 (the reader's "Open a file") and then the picker's first file; with `--watch` it taps node 3 (Bounce's
//! own surface, D65) three times and watches it run.
//! `--host`: an in-memory 720x1560 screen and no input device (PC runs, shots). `--script` plays taps and a fling through a uinput touchscreen of its own (the same kernel path as a finger).

use gles::Context;
use render::gl::Gles;
use render::{Mode, Renderer};
use screen::{Screen, Want};
use shell::UNITS_PER_INCH;
use shell::home::{self, Home};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use ui::Ui;

struct Args {
    want: Want,
    /// The dev demo's built-in tiles on the home (`--demo`; the G3 script without an app plays on them).
    demo: bool,
    /// Dev (shots): start on a system screen (`lock`, `lock-pad`, `settings`, `change-pin`, `developer`, `about`,
    /// `health`, `health-item`).
    show: Option<String>,
    minimal: bool,
    seconds: Option<f64>,
    shots: Vec<(f64, String)>,
    /// Dev (measuring): a tap at (x, y) pixels this many seconds after the first frame (`--tap-at SECS:X,Y`).
    taps: Vec<(f64, f32, f32)>,
    script: bool,
    host: bool,
    /// Wait for the GPU after each frame, so "draw" is GPU time (measurements only).
    finish: bool,
    /// Start on the simpler glass (D121), to see and measure it.
    glass_lite: bool,
    /// `--tilt X,Y`: the light's direction as the phone's tilt would set it (host shots, D121).
    tilt: Option<[f32; 2]>,
    /// `--place LAT,LON`: where the phone is, for the sky's sun (D128; dev, until the owner can give it in
    /// Settings).
    place: Option<shell::sun::Place>,
    /// `--city NAME`: the owner's city as if picked in Settings (shots).
    city: Option<place::City>,
    /// `--sun DEGREES[,rising]`: the sun at that height whatever the time (shots).
    sun: Option<shell::sun::Light>,
    apps: Vec<(String, String)>,
    /// `--icon NAME=FILE`: an icon file for an `--app` tile (dev, D86).
    icons: Vec<(String, std::rc::Rc<lumicon::Icon>)>,
    play: Option<String>,
    keep: bool,
    pick: bool,
    watch: bool,
    /// Dev (shots): the system style under these choices (`--light`, `--high-contrast`, `--accent HUE`,
    /// `--text SCALE`) in place of Lumen's own. The user's choices are not kept yet (K1 step 7).
    look: Option<style::Choices>,
    /// A discharging battery at this charge in place of the kernel's (UI shots on the PC, which has none).
    battery: Option<u8>,
    /// Wi-Fi online with this many bars (0-3) in place of the service's status (UI shots on the PC).
    wifi: Option<u8>,
    /// The network list open from the start (UI shots).
    wifi_list: bool,
    quick: bool,
    /// Host shots: the password sheet open over the list, this typed.
    wifi_join: Option<String>,
    /// Seconds without a touch before the screen turns off (D70; default 60).
    screen_off: u64,
    /// Never dim, turn off or suspend (measurements).
    awake: bool,
    /// Dev: an RTC alarm wakes the phone this many seconds into each suspend and turns the screen on, as the
    /// power key would (tests without a finger).
    wake_after: Option<u64>,
    /// Dev: sleep with the screen off as a phone in use does (D135: a phone being debugged stays awake).
    sleeps: bool,
    /// Dev: while the screen is off, log the kernel wakeup sources that hold off suspend (debugfs mounted).
    wakeups: bool,
}

/// Screen sleep and suspend (D70): the state, and the kernel interfaces it drives.
/// A sleep line stamped with the wall-clock time (UTC), which runs on through a suspend: a test log read after the
/// cable was pulled shows when each step happened.
macro_rules! slog {
    ($($t:tt)*) => {{
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        println!("sleep    {:02}:{:02}:{:02} {}", t / 3600 % 24, t / 60 % 60, t % 60, format!($($t)*));
    }};
}

struct Power {
    sleep: shell::sleep::Sleep,
    light: Option<power::backlight::Backlight>,
    /// The full backlight level (what it was at start, or the top where it read 0).
    level: u32,
    suspend: Option<power::suspend::Suspend>,
    wake_after: Option<u64>,
    /// The backlight goes on after the next frame is presented (no flash of an old frame).
    light_after_frame: bool,
    /// Shared with the suspend thread: whether the screen is off (it may suspend), and input counts.
    asleep: Arc<Asleep>,
    /// The power key was held: the menu opens on the next frame (D71).
    menu: bool,
    /// The phone is being debugged (D135): a development build not told to sleep, or developer mode on. Its
    /// screen turns off as always, but it does not suspend and its radio is not set to sleep, so the computer
    /// debugging it keeps reaching it.
    debugged: bool,
    /// A development build told to sleep as a phone in use does (`--sleeps`, or a wake alarm asked for).
    sleeps: bool,
}

/// What the main loop and the suspend thread share (D70). The suspend handshake runs on its own thread, the one
/// wait the loop cannot take as an fd (FL3): reading `wakeup_count` waits as long as a wakeup source is active,
/// and the main loop (the power key) never waits on it. An input event that is not handled yet is such a source
/// (the loop's input devices hold the phone awake until it waits again), so the count cannot be read with a key
/// press on its way: no guessing here.
#[derive(Default)]
struct Asleep {
    /// Whether the screen is off (the phone may suspend), and a number that changes whenever that is set.
    state: Mutex<(bool, u64)>,
    changed: Condvar,
    /// Whether the Wi-Fi service has been told that the phone sleeps (W2): the first sleep waits for it.
    told: Mutex<bool>,
    told_changed: Condvar,
}

impl Asleep {
    fn want(&self, off: bool) {
        if let Ok(mut g) = self.state.lock() {
            *g = (off, g.1.wrapping_add(1));
        }
        self.changed.notify_all();
    }
}

/// Tells the Wi-Fi service each time the screen goes off or comes on (W2, D120): in between its radio passes on
/// only packets for this phone. Its own thread: the suspend thread can sit in the kernel's count read for as long
/// as anything holds the phone awake, and "awake" must not wait for that.
fn radio_teller(a: Arc<Asleep>) {
    let mut last = false;
    loop {
        let Ok(g) = a.state.lock() else { return };
        let Ok(g) = a.changed.wait_while(g, |g| g.0 == last) else { return };
        let want = g.0;
        drop(g);
        let set = |v: bool| {
            if let Ok(mut t) = a.told.lock() {
                *t = v;
            }
            a.told_changed.notify_all();
        };
        set(false);
        match wifiproto::ask(if want { "asleep" } else { "awake" }) {
            Ok(how) => slog!("wifi: {}: {}", if want { "asleep" } else { "awake" }, how.trim()),
            Err(e) => slog!("wifi: not told ({e})"),
        }
        last = want;
        // Told or not (no Wi-Fi service on this phone): the phone may sleep.
        set(want);
    }
}

/// The suspend thread: while the screen is off, suspends whenever nothing is pending; reports each try.
fn suspender(s: power::suspend::Suspend, a: Arc<Asleep>, wake_after: Option<u64>, tx: Tx) {
    loop {
        let Ok(mut g) = a.state.lock() else { return };
        while !g.0 {
            let Ok(next) = a.changed.wait(g) else { return };
            g = next;
        }
        let seen = g.1;
        drop(g);
        // Not before the radio knows (or the screen is on again: the sleep below then sees that itself).
        if let Ok(t) = a.told.lock() {
            drop(a.told_changed.wait_while(t, |t| !*t && a.state.lock().is_ok_and(|g| g.0)));
        }
        if let Some(secs) = wake_after
            && let Err(e) = power::suspend::wake_in(std::path::Path::new("/sys/class/rtc/rtc0"), secs)
        {
            slog!("alarm: {e}");
        }
        let t = std::time::SystemTime::now();
        let out = s.sleep(|| a.state.lock().map_or(true, |g| !g.0 || g.1 != seen));
        let secs = t.elapsed().map_or(0.0, |d| d.as_secs_f64());
        use power::suspend::Outcome;
        // Slept or woken: the next try follows at once (its count read waits while a wakeup source is active).
        // Pending (the screen changed meanwhile): the top of the loop reads the new state. Refused by a driver:
        // once the screen changes; no timer tries again.
        let wait_change = matches!(out, Ok(Outcome::Refused(_)));
        let broken = out.is_err();
        if tx.send(Wake::Slept(out.map_err(|e| e.to_string()), secs, s.state)).is_err() || broken {
            return;
        }
        if wait_change && let Ok(g) = a.state.lock() {
            drop(a.changed.wait_while(g, |g| g.1 == seen));
        }
    }
}

impl Power {
    fn new(a: &Args) -> Option<Power> {
        if a.host || a.awake {
            return None;
        }
        let light = power::backlight::Backlight::find(std::path::Path::new("/sys/class"));
        let level = light.as_ref().map_or(0, |l| l.get().ok().filter(|v| *v > 0).unwrap_or(l.max));
        let suspend = power::suspend::Suspend::find(std::path::Path::new(power::suspend::SYS_POWER));
        println!(
            "sleep    screen off after {} s; light {}; suspend {}",
            a.screen_off,
            light.as_ref().map_or("none".into(), |l| format!("{} ({level} of {})", l.dir.display(), l.max)),
            suspend.as_ref().map_or("none", |s| s.state)
        );
        // Full light at start (a run that ended with the screen off left it dark).
        if let Some(l) = &light {
            let _ = l.set(level);
        }
        let sleep = shell::sleep::Sleep::new(lsys::monotonic_ns(), a.screen_off);
        Some(Power {
            sleep,
            light,
            level,
            suspend,
            wake_after: a.wake_after,
            light_after_frame: false,
            menu: false,
            debugged: false,
            sleeps: a.sleeps || a.wake_after.is_some(),
            asleep: Arc::default(),
        })
    }

    fn off(&self) -> bool {
        self.sleep.light == shell::sleep::Light::Off
    }

    /// Applies a change; true when a fresh frame must be drawn.
    fn apply(&mut self, c: shell::sleep::Change, screen: &mut Screen) -> bool {
        use shell::sleep::Change;
        let set = |v: u32| {
            if let Some(l) = &self.light
                && let Err(e) = l.set(v)
            {
                slog!("backlight: {e}");
            }
        };
        match c {
            Change::Nothing => return false,
            Change::Menu => {
                self.menu = true;
                return true;
            }
            Change::Dim => set(self.light.as_ref().map_or(0, |l| l.dimmed(self.level))),
            Change::Bright => set(self.level),
            Change::Off => {
                set(0);
                if let Err(e) = screen.set_power(false) {
                    slog!("panel off: {e}");
                }
                if self.debugged {
                    slog!("screen off; the phone stays awake: it is being debugged (D135)");
                } else {
                    self.asleep.want(true);
                    slog!("screen off");
                }
            }
            Change::On => {
                self.asleep.want(false);
                if let Err(e) = screen.set_power(true) {
                    slog!("panel on: {e}");
                }
                self.light_after_frame = true;
                slog!("screen on");
                return true;
            }
        }
        false
    }
}

/// The power menu (D71): opened by a held power key, closed when the screen goes off; a choice is init's to carry
/// out (it stops everything, this shell too).
fn power_menu(ui: &mut Ui<Home>, power: Option<&mut Power>, off: bool) {
    if let Some(p) = power
        && std::mem::take(&mut p.menu)
    {
        slog!("power menu");
        ui.with(|h| h.power_menu = true);
    }
    if off && ui.app.power_menu {
        ui.with(|h| h.power_menu = false);
    }
    let Some(choice) = ui.app.power_choice else { return };
    ui.with(|h| h.power_choice = None);
    let req = match choice {
        shell::home::PowerChoice::Off => power::ctl::Request::Off,
        shell::home::PowerChoice::Restart => power::ctl::Request::Restart(power::ctl::Target::Normal),
    };
    match power::ctl::ask(&req) {
        Ok(()) => slog!("power: asked init: {choice:?}"),
        Err(e) => slog!("power: {choice:?}: init did not take it ({e})"),
    }
}

/// Whether the phone stays awake with its screen off (D135): it is being debugged. A development build has the
/// bridge open from its start; any other build only once the owner turned developer mode on with the PIN.
fn stays_awake(dev_build: bool, sleeps: bool, state: Option<&pinproto::State>) -> bool {
    (dev_build && !sleeps) || state.is_some_and(|s| s.developer)
}

/// Input through the sleep state first (D70): the power key is the screen's; touches while it is off are dropped.
fn route(power: &mut Option<Power>, screen: &mut Screen, e: Wake, redraw: &mut bool) -> Option<Wake> {
    use shell::sleep::KEY_POWER;
    let Some(p) = power else { return Some(e) };
    let now = lsys::monotonic_ns();
    match &e {
        Wake::Input(input::Event::Key { code: KEY_POWER, down, .. }) => {
            let c = if *down { p.sleep.power_down(now) } else { p.sleep.power_up(now) };
            *redraw |= p.apply(c, screen);
            None
        }
        Wake::Input(input::Event::Touch { .. } | input::Event::Key { .. }) => {
            let (pass, c) = p.sleep.activity(now);
            *redraw |= p.apply(c, screen);
            pass.then_some(e)
        }
        Wake::Slept(out, secs, state) => {
            match out {
                Ok(power::suspend::Outcome::Slept) => {
                    slog!("suspended ({state}), awake after {secs:.1} s");
                    if p.wake_after.is_some() && p.off() {
                        let c = p.sleep.power_key(now);
                        *redraw |= p.apply(c, screen);
                    }
                }
                Ok(power::suspend::Outcome::Woken) => slog!("not suspended: a wakeup event ({secs:.1} s)"),
                Ok(power::suspend::Outcome::Pending) => {}
                Ok(power::suspend::Outcome::Refused(e)) => {
                    slog!("not suspended: refused ({e}); tried again once the screen changes")
                }
                Err(e) => slog!("suspend: {e}"),
            }
            None
        }
        _ => Some(e),
    }
}

/// The socket `lum shot` connects to (shotproto): root only, the bridge (D83); a screenshot is never given to apps.
/// Each connection becomes a [`Wake::Shot`] the main loop answers after its next frame.
fn listen_for_shots() -> Option<std::os::unix::net::UnixListener> {
    let _ = std::fs::remove_file(shotproto::SOCKET);
    let l = std::os::unix::net::UnixListener::bind(shotproto::SOCKET).and_then(|l| l.set_nonblocking(true).map(|()| l));
    match l {
        Ok(l) => Some(l),
        Err(e) => {
            println!("shot     {}: {e}: `lum shot` reads the framebuffer", shotproto::SOCKET);
            None
        }
    }
}

/// How the shell's few other threads hand the frame loop an event (FL3): into its queue, and its eventfd is
/// written, so the loop's one wait ends.
#[derive(Clone)]
struct Tx {
    queue: Sender<Wake>,
    waker: Arc<lsys::event::Waker>,
}

impl Tx {
    fn send(&self, w: Wake) -> Result<(), ()> {
        let sent = self.queue.send(w).map_err(|_| ());
        self.waker.wake();
        sent
    }
}

const WAKER: u64 = 0;
const INPUT: u64 = 1;
const POWER: u64 = 2;
const WIFI: u64 = 3;
const SHOTS: u64 = 4;
const APP: u64 = 5;
const APPD: u64 = 6;
/// The sensor service's light (D130), and its directory (the socket appearing: the service started again).
const LIGHT: u64 = 7;
const LIGHT_DIR: u64 = 8;
/// Questions to init and the Wi-Fi service: this and up.
const ASKS: u64 = 16;

/// Who a question's answer is for.
enum Asked {
    Pin(shell::system::PinFor),
    Wifi(home::WifiAsk),
}

impl Asked {
    /// The event for a whole reply, or for why there is none.
    fn answer(self, reply: Result<Vec<u8>, String>) -> Wake {
        match self {
            Asked::Pin(f) => Wake::PinAnswer(
                f,
                match reply {
                    Ok(b) => pinproto::Reply::parse(&b),
                    Err(e) => pinproto::Reply::Error(format!("PIN service: {e}")),
                },
            ),
            Asked::Wifi(ask) => Wake::WifiAnswer(ask, reply.and_then(|b| wifiproto::answer(&b))),
        }
    }
}

/// A question under way: its token, its socket, who asked, and when it counts as unanswered (monotonic ns).
struct Asking {
    token: u64,
    question: lsys::question::Question,
    asked: Asked,
    until: u64,
}

/// Everything the frame loop waits for, in one wait (D97, AUDIT FL3): the fds it reads itself, and the eventfd
/// the remaining threads wake it with (the suspend handshake, questions to init, the Wi-Fi service and appd; on
/// the PC the made-up input).
struct Sources {
    poller: lsys::event::Poller,
    ready: Vec<lsys::event::Ready>,
    waker: Arc<lsys::event::Waker>,
    /// The phone's input devices.
    input: Option<Box<dyn input::Input>>,
    /// Kernel events (D67: a power supply changed).
    power: Option<std::os::fd::OwnedFd>,
    /// The Wi-Fi service replaced its status file (W1).
    wifi: Option<std::fs::File>,
    shots: Option<std::os::unix::net::UnixListener>,
    /// The light on glass from the sensor service (D130): connected while the screen is on (the sensor is on only
    /// then), with what of a record has come so far.
    light: Option<std::os::unix::net::UnixStream>,
    light_part: Vec<u8>,
    light_dir: Option<std::fs::File>,
    /// Questions to init and the Wi-Fi service, answered as their replies come.
    asks: Vec<Asking>,
    next_ask: u64,
    /// Events made outside a wait (a question that could not be asked), handed out by the next one.
    made: Vec<Wake>,
    buf: Vec<u8>,
}

impl Sources {
    fn new(waker: Arc<lsys::event::Waker>) -> Result<Sources, String> {
        let poller = lsys::event::Poller::new().map_err(|e| format!("epoll: {e}"))?;
        poller.add(waker.as_ref(), WAKER).map_err(|e| format!("epoll: {e}"))?;
        Ok(Sources {
            poller,
            ready: vec![],
            waker,
            input: None,
            power: None,
            wifi: None,
            shots: None,
            light: None,
            light_part: vec![],
            light_dir: None,
            asks: vec![],
            next_ask: ASKS,
            made: vec![],
            buf: vec![0; 8192],
        })
    }

    /// Watches `fd` under `token`; false (and a line) when the kernel refuses.
    fn watch(&self, fd: &impl std::os::fd::AsRawFd, token: u64, what: &str) -> bool {
        self.poller.add(fd, token).map_err(|e| println!("shell    {what}: not watched: {e}")).is_ok()
    }

    /// Connects to the sensor service's light (screen on), or lets go of it (off: the service turns the sensor off).
    /// Not there (the service not started yet, or this phone has no motion sensor): its directory says when it is.
    fn light_on(&mut self, on: bool) {
        if !on {
            if let Some(l) = self.light.take() {
                self.unwatch(&l);
            }
            return;
        }
        if self.light.is_some() {
            return;
        }
        let Ok(l) = std::os::unix::net::UnixStream::connect(LIGHT_SOCKET) else { return };
        if l.set_nonblocking(true).is_ok() && self.watch(&l, LIGHT, "light") {
            self.light_part.clear();
            self.light = Some(l);
        }
    }

    /// The light's socket is readable: the newest whole light, if one came; its end closing lets it go.
    fn light(&mut self, out: &mut VecDeque<Wake>) {
        use std::io::Read;
        let Some(l) = &mut self.light else { return };
        let mut newest = None;
        let mut b = [0u8; 64];
        let gone = loop {
            match l.read(&mut b) {
                Ok(0) => break true,
                Ok(n) => {
                    self.light_part.extend(b.get(..n).unwrap_or_default());
                    let (records, rest) = self.light_part.as_chunks::<8>();
                    newest = records.iter().rev().find_map(|r| sensors::light::decode(*r)).or(newest);
                    let whole = self.light_part.len() - rest.len();
                    self.light_part.drain(..whole);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break false,
                Err(_) => break true,
            }
        };
        if let Some(l) = newest {
            out.push_back(Wake::Light(l));
        }
        if gone {
            println!("light    the sensor service went away");
            self.light_on(false);
        }
    }

    /// Stops watching `fd` (one that stays open).
    fn unwatch(&self, fd: &impl std::os::fd::AsRawFd) {
        let _ = self.poller.remove(fd);
    }

    /// Takes a question that was sent (or why it could not be): its answer comes as an event, at the latest after
    /// `time` (then as "no answer").
    fn ask(&mut self, question: Result<lsys::question::Question, String>, asked: Asked, time: Duration) {
        let question = match question {
            Ok(q) => q,
            Err(e) => return self.made.push(asked.answer(Err(e))),
        };
        let token = self.next_ask;
        self.next_ask = self.next_ask.wrapping_add(1).max(ASKS);
        if let Err(e) = self.poller.add(&question, token) {
            return self.made.push(asked.answer(Err(e.to_string())));
        }
        let until = lsys::monotonic_ns().saturating_add(u64::try_from(time.as_nanos()).unwrap_or(u64::MAX));
        self.asks.push(Asking { token, question, asked, until });
    }

    /// The question with `token` is readable: its answer if it is whole (or broken).
    fn asked(&mut self, token: u64, out: &mut VecDeque<Wake>) {
        let Some(i) = self.asks.iter().position(|a| a.token == token) else { return };
        let reply = match self.asks.get_mut(i).map(|a| a.question.read()) {
            Some(Ok(None)) | None => return,
            Some(Ok(Some(b))) => Ok(b),
            Some(Err(e)) => Err(e.to_string()),
        };
        // Dropping the question closes its socket, which ends the watch.
        out.push_back(self.asks.swap_remove(i).asked.answer(reply));
    }

    /// Waits up to `timeout` for anything, then reads what is ready into `out`.
    fn wait(&mut self, timeout: Duration, out: &mut VecDeque<Wake>) -> Result<(), String> {
        out.extend(self.made.drain(..));
        // Input before the wait: this call also lets go of the hold the last events had on the phone's sleep,
        // now that they are handled ([`input::Input::fd`]).
        self.input(out)?;
        // No longer than until the first question counts as unanswered.
        let now = lsys::monotonic_ns();
        let first = self.asks.iter().map(|a| a.until).min();
        let timeout = match first {
            _ if !out.is_empty() => Duration::ZERO,
            Some(t) => timeout.min(Duration::from_nanos(t.saturating_sub(now))),
            None => timeout,
        };
        self.poller.wait(&mut self.ready, Some(timeout)).map_err(|e| format!("epoll: {e}"))?;
        let now = lsys::monotonic_ns();
        while let Some(i) = self.asks.iter().position(|a| a.until <= now) {
            out.push_back(self.asks.swap_remove(i).asked.answer(Err("no answer".into())));
        }
        let ready = std::mem::take(&mut self.ready);
        for r in &ready {
            match r.token {
                WAKER => self.waker.clear(),
                INPUT => self.input(out)?,
                POWER => self.power(out),
                WIFI => {
                    use std::io::Read;
                    // Drained whole (the descriptor is non-blocking); which file it was matters not: the status is
                    // read again.
                    if let Some(f) = &mut self.wifi {
                        while f.read(&mut self.buf).is_ok_and(|n| n > 0) {}
                        out.push_back(Wake::Wifi);
                    }
                }
                SHOTS => {
                    let Some(Ok((mut s, _))) = self.shots.as_ref().map(|l| l.accept()) else { continue };
                    match lsys::peer_cred(std::os::fd::AsRawFd::as_raw_fd(&s)) {
                        Ok(c) if c.uid == 0 => out.push_back(Wake::Shot(s)),
                        _ => {
                            let _ = shotproto::write_none(&mut s, "only root may take a screenshot");
                        }
                    }
                }
                APP => out.push_back(Wake::AppSocket),
                LIGHT => self.light(out),
                LIGHT_DIR => {
                    use std::io::Read;
                    if let Some(f) = &mut self.light_dir {
                        while f.read(&mut self.buf).is_ok_and(|n| n > 0) {}
                        out.push_back(Wake::LightSocket);
                    }
                }
                APPD => out.push_back(Wake::Appd),
                t => self.asked(t, out),
            }
        }
        self.ready = ready;
        Ok(())
    }

    fn input(&mut self, out: &mut VecDeque<Wake>) -> Result<(), String> {
        if let Some(i) = &mut self.input {
            out.extend(i.wait(0).map_err(|e| format!("input: {e}"))?.into_iter().map(Wake::Input));
        }
        Ok(())
    }

    fn power(&mut self, out: &mut VecDeque<Wake>) {
        let Some(sock) = &self.power else { return };
        match lsys::uevent_recv(sock, &mut self.buf) {
            Ok(Some(n)) if self.buf.get(..n).is_some_and(battery::is_power_event) => out.push_back(Wake::Power),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                eprintln!("shell: power events: {e}");
                let _ = self.poller.remove(sock);
                self.power = None;
            }
        }
    }
}

/// Writes the frame (or why there is none) on its own thread: a slow reader never holds up a frame.
fn answer_shot(mut s: std::os::unix::net::UnixStream, frame: Result<(u32, u32, std::sync::Arc<Vec<u8>>), String>) {
    std::thread::spawn(move || {
        let _ = s.set_write_timeout(Some(shotproto::ANSWER_TIME));
        let _ = match frame {
            Ok((w, h, px)) => shotproto::write_frame(&mut s, w, h, &px),
            Err(e) => shotproto::write_none(&mut s, &e),
        };
    });
}

/// What wakes the main loop: input, or a message from the running app (by its start number).
enum Wake {
    Input(input::Event),
    App(u64, appproto::Got),
    /// The suspend thread tried (D70): how it went, seconds it took, the state written.
    Slept(Result<power::suspend::Outcome, String>, f64, &'static str),
    /// The kernel says a power supply changed (D67): read the battery again.
    Power,
    /// The Wi-Fi service wrote a new status (W1).
    Wifi,
    /// The Wi-Fi service answered what the network list asked.
    WifiAnswer(home::WifiAsk, Result<String, String>),
    /// init answered a PIN request (D84, D87).
    PinAnswer(shell::system::PinFor, pinproto::Reply),
    /// The bridge (root) asks for the frame on screen (`lum shot`): answered on this connection after the next frame.
    Shot(std::os::unix::net::UnixStream),
    /// appd's socket is readable (FL2 (c)).
    Appd,
    /// The light on glass turned (D130).
    Light([f32; 2]),
    /// The sensor service made its socket (it started).
    LightSocket,
    /// The running app's socket is readable.
    AppSocket,
}

/// A running app: one the shell started itself (`--app`, dev), or one appd started for it (installed, A3).
enum Proc {
    Own(shell::launch::Running),
    Appd { pid: i32, conn: appproto::Conn },
}

impl Proc {
    fn pid(&self) -> i32 {
        match self {
            Proc::Own(r) => r.pid,
            Proc::Appd { pid, .. } => *pid,
        }
    }

    fn conn(&self) -> &appproto::Conn {
        match self {
            Proc::Own(r) => &r.conn,
            Proc::Appd { conn, .. } => conn,
        }
    }

    /// Closes the app's window: an own child is ended and collected (its status); appd is asked to end its app.
    fn stop(self, appd: Option<&Appd>) -> Option<i32> {
        match self {
            Proc::Own(r) => shell::launch::stop(r),
            Proc::Appd { pid, conn } => {
                let _ = conn.send_now(&appproto::Msg::Close(appproto::Close {}));
                drop(conn);
                if let Some(d) = appd {
                    d.ask(Ask::Stop { pid });
                }
                None
            }
        }
    }
}

use shell::appdlink::{Answer, Ask};

/// The shell's line to appd and what is under way on it. Nothing here waits for appd (FL2): questions go to the
/// link without a wait, its socket is one of the fds the loop watches ([`Wake::Appd`]), and the answers are
/// kept here until the frame's end.
struct Appd {
    link: std::cell::RefCell<shell::appdlink::Link>,
    /// The tile whose app appd is starting, and when it was asked.
    starting: std::cell::Cell<Option<(usize, u64)>>,
    /// Answers not handled yet.
    inbox: std::cell::RefCell<Vec<Answer>>,
    /// The installed apps, until the home screen can take them (no window open).
    listed: std::cell::RefCell<Option<Result<Vec<appproto::appd::App>, String>>>,
}

impl Appd {
    fn new(link: shell::appdlink::Link) -> Appd {
        Appd {
            link: std::cell::RefCell::new(link),
            starting: Default::default(),
            inbox: Default::default(),
            listed: Default::default(),
        }
    }

    /// Asks appd, never waiting; a question that cannot be sent is answered (as failed) like any other.
    fn ask(&self, a: Ask) {
        let failed = self.link.borrow_mut().ask(a);
        if let Some(a) = failed {
            self.keep(a);
        }
    }

    /// appd's socket is readable: the answers that are complete. False when appd is gone.
    fn read(&self) -> bool {
        let answers = self.link.borrow_mut().ready();
        for a in answers {
            self.keep(a);
        }
        self.link.borrow().alive()
    }

    fn keep(&self, a: Answer) {
        match a {
            Answer::Listed(l) => *self.listed.borrow_mut() = Some(l),
            a => self.inbox.borrow_mut().push(a),
        }
    }
}

/// Messages of one app handled per frame (FL2 (b)): what it sends beyond that waits in its own socket.
const APP_BUDGET: usize = 32;

/// The installed apps as the home screen shows them (each icon read as foreign bytes, D86).
fn owned(apps: Vec<appproto::appd::App>) -> Vec<home::Own> {
    apps.into_iter().map(|a| home::Own { icon: home::read_icon(&a.icon), id: a.id, name: a.name }).collect()
}

/// The app whose window is open.
struct Running {
    proc: Proc,
    tree: shell::remote::Tree,
    tile: usize,
    name: String,
    /// An ask (D64) not shown yet: its number and why.
    asked: Option<(u32, String)>,
    /// The ask the picker is open for, with the files it offers.
    picking: Option<(u32, Vec<(String, u64)>)>,
    started: u64,
    hello: bool,
    /// Its own surfaces (D65) and the newest frame of each.
    surfaces: shell::surface::Surfaces,
    frames: std::collections::HashMap<u32, render::Pixels>,
    /// Surface frames presented.
    presents: u64,
    /// Something the shell told it could not be sent: it has stopped reading (or is gone). Its window closes at
    /// the next frame's check (FL2).
    deaf: std::cell::Cell<bool>,
    /// Its messages the loop may still read in this frame (FL2 (b)).
    budget: shell::budget::Budget,
    /// Its socket is closed or broken: nothing more is read from it.
    ended: bool,
    /// appd is asked something for it, or its picker is open: one ask at a time.
    waiting: bool,
}

impl Running {
    /// Tells the app something without ever waiting for it: an app that lets its queue fill is closed, the
    /// shell's one thread goes on (FL2).
    fn tell(&self, m: &impl appproto::Message) -> Result<(), String> {
        self.proc.conn().send_now(m).map_err(|e| {
            self.deaf.set(true);
            if e.kind() == std::io::ErrorKind::WouldBlock {
                "it does not read what it is sent".into()
            } else {
                e.to_string()
            }
        })
    }
}

fn args() -> Result<Args, String> {
    let mut a = Args {
        look: None,
        want: Want::Auto,
        demo: false,
        show: None,
        minimal: false,
        seconds: None,
        shots: vec![],
        taps: vec![],
        script: false,
        host: false,
        finish: false,
        glass_lite: false,
        tilt: None,
        place: None,
        city: None,
        sun: None,
        apps: vec![],
        icons: vec![],
        play: None,
        keep: false,
        pick: false,
        watch: false,
        battery: None,
        wifi: None,
        wifi_list: false,
        quick: false,
        wifi_join: None,
        screen_off: 60,
        awake: false,
        wake_after: None,
        sleeps: false,
        wakeups: false,
    };
    let v: Vec<String> = std::env::args().skip(1).collect();
    // S29: every option is a development one (scripted input, a program run as an app, made-up answers). The
    // shell that ships is started by init without any, and refuses them.
    if !cfg!(feature = "dev") && !v.is_empty() {
        return Err("this build takes no options (they are in development builds only)".into());
    }
    let mut i = 0;
    while i < v.len() {
        let next = || v.get(i + 1).cloned().ok_or(format!("{} needs a value", v[i]));
        match v[i].as_str() {
            "--minimal" => a.minimal = true,
            "--keep" => a.keep = true,
            "--pick" => a.pick = true,
            "--watch" => a.watch = true,
            "--wifi-list" => a.wifi_list = true,
            "--quick" => a.quick = true,
            "--wifi-join" => {
                a.wifi_join = Some(next()?);
                i += 1;
            }
            "--script" => a.script = true,
            "--demo" => a.demo = true,
            "--show" => {
                a.show = Some(next()?);
                i += 1;
            }
            "--finish" => a.finish = true,
            "--glass-lite" => a.glass_lite = true,
            "--tilt" => {
                let v = next()?;
                let (x, y) = v.split_once(',').ok_or("--tilt X,Y")?;
                let p = |s: &str| s.trim().parse::<f32>().map_err(|_| "--tilt X,Y");
                let (x, y) = (p(x)?, p(y)?);
                let n = (x * x + y * y).sqrt();
                a.tilt = Some(if n > 0.0 { [x / n, y / n] } else { [0.0, 0.0] });
                i += 1;
            }
            "--place" => {
                a.place = Some(shell::sun::Place::parse(&next()?).ok_or("--place LAT,LON")?);
                i += 1;
            }
            "--city" => {
                a.city = Some(*place::search(&next()?, 1).first().ok_or("--city: no such city")?);
                i += 1;
            }
            "--sun" => {
                let v = next()?;
                let (deg, rising) = v.split_once(',').map_or((v.as_str(), false), |(d, r)| (d, r == "rising"));
                a.sun = Some(shell::sun::light_of(deg.parse().map_err(|_| "--sun DEGREES[,rising]")?, rising));
                i += 1;
            }
            "--host" => {
                a.host = true;
                a.want = Want::Memory(720, 1560);
            }
            "--target" => {
                a.want = Want::parse(&next()?).ok_or("--target auto|composer|dmabuf|readback")?;
                i += 1;
            }
            "--awake" => a.awake = true,
            "--sleeps" => a.sleeps = true,
            "--wakeups" => a.wakeups = true,
            "--screen-off" => {
                a.screen_off = next()?.parse().map_err(|_| "--screen-off SECONDS")?;
                i += 1;
            }
            "--wake-after" => {
                a.wake_after = Some(next()?.parse().map_err(|_| "--wake-after SECONDS")?);
                i += 1;
            }
            "--light" => a.look.get_or_insert_default().dark = false,
            "--high-contrast" => a.look.get_or_insert_default().high_contrast = true,
            "--accent" => {
                a.look.get_or_insert_default().accent = Some(next()?.parse().map_err(|_| "--accent HUE")?);
                i += 1;
            }
            "--text" => {
                a.look.get_or_insert_default().text_scale = next()?.parse().map_err(|_| "--text SCALE")?;
                i += 1;
            }
            "--battery" => {
                a.battery = Some(next()?.parse().ok().filter(|p| *p <= 100).ok_or("--battery 0-100")?);
                i += 1;
            }
            "--wifi" => {
                a.wifi = Some(next()?.parse().ok().filter(|b| *b <= 3).ok_or("--wifi 0-3")?);
                i += 1;
            }
            "--seconds" => {
                a.seconds = Some(next()?.parse().map_err(|_| "--seconds N")?);
                i += 1;
            }
            "--app" => {
                let s = next()?;
                let (tile, program) = s.split_once('=').ok_or("--app NAME=PROGRAM")?;
                a.apps.push((tile.to_string(), program.to_string()));
                i += 1;
            }
            "--icon" => {
                let s = next()?;
                let (tile, file) = s.split_once('=').ok_or("--icon NAME=FILE")?;
                let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
                let icon = lumicon::Icon::parse(&bytes).map_err(|e| format!("{file}: {e}"))?;
                a.icons.push((tile.to_string(), std::rc::Rc::new(icon)));
                i += 1;
            }
            "--play" => {
                a.play = Some(next()?);
                a.script = true;
                i += 1;
            }
            "--shot-at" => {
                let s = next()?;
                let (t, f) = s.split_once(':').ok_or("--shot-at SECS:FILE")?;
                a.shots.push((t.parse().map_err(|_| "--shot-at SECS:FILE")?, f.to_string()));
                i += 1;
            }
            "--tap-at" => {
                let bad = "--tap-at SECS:X,Y";
                let s = next()?;
                let (t, at) = s.split_once(':').ok_or(bad)?;
                let (x, y) = at.split_once(',').ok_or(bad)?;
                let n = |v: &str| v.parse::<f32>().map_err(|_| bad);
                a.taps.push((t.parse().map_err(|_| bad)?, n(x)?, n(y)?));
                i += 1;
            }
            o => return Err(format!("unknown argument {o}")),
        }
        i += 1;
    }
    Ok(a)
}

fn main() {
    // Said by the development build only: also how `xtask image` tells it from the one that ships (D42, S29).
    #[cfg(feature = "dev")]
    eprintln!("shell: development build (takes options)");
    if let Err(e) = args().and_then(run) {
        eprintln!("shell: {e}");
        std::process::exit(1);
    }
}

fn run(a: Args) -> Result<(), String> {
    let ctx = Context::headless()?;
    let mut screen = Screen::open(&ctx, a.want)?;
    let mode = screen.mode;
    let (w, h) = (mode.width as f32, mode.height as f32);
    // Density from the display's own report (composer DPI, fbdev physical size); without one, a 360-unit-wide screen.
    let unit = screen.dpi.map_or(w / 360.0, |d| d / UNITS_PER_INCH);
    println!(
        "screen   {} ({}x{}, {:.2} px per unit, dpi {:?})",
        screen.what, mode.width, mode.height, unit, screen.dpi
    );
    let mut r = Gles::new(&ctx)?;
    let mut glass_tier = render::GlassTier::default();
    r.set_glass_lite(a.glass_lite);
    let look = if a.minimal { Mode::Minimal } else { Mode::Beautiful };
    let mut ui = shell::new_ui(w, h, unit, look)?;
    let (queue, rx) = channel::<Wake>();
    let waker = Arc::new(lsys::event::Waker::new().map_err(|e| format!("eventfd: {e}"))?);
    let tx = Tx { queue, waker: waker.clone() };
    let mut sources = Sources::new(waker)?;
    // Installed apps come from appd (none on the PC, or while appd is not running). The list is asked for here and
    // arrives as an event, like everything asked of appd (FL2): the first frame, the lock screen, waits for nobody.
    // A scripted run (dev) lists before it starts: its first taps are for tiles that must be there.
    let conn = if a.host { None } else { appproto::Conn::connect(appd::SOCKET).ok() };
    let scripted = a.script || a.play.is_some();
    let mut own = vec![];
    let appd = conn.map(shell::appdlink::Link::new).map(Appd::new);
    match &appd {
        Some(d) => {
            d.ask(Ask::List);
            if scripted {
                let answers = d.link.borrow_mut().finish();
                for a in answers {
                    d.keep(a);
                }
                own = owned(d.listed.take().unwrap_or_else(|| Err("no list".into()))?);
                println!("appd     {} apps installed", own.len());
            }
            sources.watch(&*d.link.borrow(), APPD, "appd");
        }
        None => println!("appd     not running"),
    }
    let demo_tile = a.demo || (a.script && a.play.is_none());
    let tiles = home::tiles(&own, &a.apps, &a.icons, demo_tile);
    if let Some(p) = &a.play
        && !tiles.iter().any(|t| &t.name == p && t.is_app())
    {
        return Err(format!("--play: no app tile {p}"));
    }
    ui.with(|h| h.tiles = tiles);
    if let Some(what) = &a.show {
        show(&mut ui, what)?;
    }

    // Input in kernel time order (D27).
    let ask_tx = tx.clone();
    let (host_input, host_tx) = input::Host::new();
    let input: Box<dyn input::Input> = if a.host {
        Box::new(host_input)
    } else {
        input::open((mode.width, mode.height)).map_err(|e| format!("input: {e}"))?
    };
    println!("input    {}", input.name());
    let wall = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64());
    println!("clock    {wall:.3} s since 1970 (UTC), {}", shell::clock(None).0);
    // The battery (D67): read now, again whenever the kernel reports a power supply change, and each minute.
    if let Some(choices) = a.look {
        ui.with(|h| h.set_look(&choices));
    }
    if let Some(p) = a.battery {
        let fake = format!("POWER_SUPPLY_STATUS=Discharging\nPOWER_SUPPLY_CAPACITY={p}\n");
        ui.with(|h| h.set_battery(Some(battery::parse(&fake, false))));
    } else if !a.host {
        ui.with(|h| h.set_battery(battery::read(std::path::Path::new(battery::CLASS))));
        match lsys::uevent_socket() {
            Ok(sock) => sources.power = Some(sock).filter(|s| sources.watch(s, POWER, "power events")),
            Err(e) => println!("battery  no kernel events ({e}): read each minute"),
        }
    }
    // Dev (shots): quick settings open (D131).
    if a.quick {
        ui.with(|h| h.quick = Some(shell::quick::Quick { open: true, ..Default::default() }));
    }
    // Wi-Fi (W1): the service's status, read now and whenever it replaces it (inotify on its directory).
    if let Some(bars) = a.wifi {
        let dbm = [-90, -75, -65, -50][usize::from(bars)];
        let fake = wifiproto::Status { state: wifiproto::State::Online, dbm: Some(dbm), ..Default::default() };
        ui.with(|h| h.wifi = Some(fake));
        if a.wifi_list {
            ui.with(|h| {
                if let Some(w) = &mut h.wifi {
                    w.network = b"Home".to_vec();
                }
                ui::App::update(h, home::Msg::WifiOpen);
            });
        }
        if let Some(typed) = a.wifi_join.clone() {
            ui.with(|h| {
                let name = b"Neighbours 5G".to_vec();
                // A typed text starting with '!' shows the symbols page and the password in the clear.
                let symbols = typed.starts_with('!');
                let mut j = home::JoinSheet { name, text: typed, show: symbols, ..Default::default() };
                if symbols {
                    j.keyboard.page = shell::keyboard::Page::Symbols;
                }
                h.join = Some(j);
            });
        }
    } else if !a.host {
        ui.with(|h| h.wifi = wifiproto::Status::read());
        match lsys::inotify_watch(wifiproto::DIR, IN_MOVED_TO) {
            Ok(fd) => sources.wifi = Some(std::fs::File::from(fd)).filter(|f| sources.watch(f, WIFI, "Wi-Fi status")),
            Err(e) => println!("wifi     {}: {e}: read each minute", wifiproto::DIR),
        }
    }
    if !a.host {
        sources.shots = listen_for_shots().filter(|l| sources.watch(l, SHOTS, "screenshot socket"));
        match lsys::inotify_watch(LIGHT_DIR_PATH, IN_CREATE) {
            Ok(fd) => {
                sources.light_dir = Some(std::fs::File::from(fd)).filter(|f| sources.watch(f, LIGHT_DIR, "light"))
            }
            Err(e) => println!("light    {LIGHT_DIR_PATH}: {e}: the light stays the design's"),
        }
    }
    let mut sleep = Power::new(&a);
    // What is touched is felt (D124): the phone's motor, where the kernel has one, on its own thread.
    let motor = if a.host {
        None
    } else {
        power::vibrator::Vibrator::find(std::path::Path::new("/sys/class"), std::path::Path::new("/dev/input"))
    };
    println!("feel     motor {}", motor.as_ref().map_or("none", |m| m.kind()));
    let motor = motor.map(|m| m.player());
    // The quick panel's slider starts where the backlight is (D131).
    if let Some(p) = &sleep
        && let Some(l) = &p.light
    {
        let share = (l.get().unwrap_or(p.level) as f32 / l.max.max(1) as f32).clamp(0.0, 1.0);
        ui.with(|h| h.brightness = share);
    }
    if let Some(p) = &mut sleep
        && let Some(s) = p.suspend.take()
    {
        let (asleep, tx, wake_after) = (p.asleep.clone(), tx.clone(), p.wake_after);
        let for_radio = asleep.clone();
        std::thread::spawn(move || radio_teller(for_radio));
        std::thread::spawn(move || suspender(s, asleep, wake_after, tx));
    }
    match input.fd() {
        // The phone's devices: read by the loop itself.
        Some(fd) => {
            sources.poller.add(&fd, INPUT).map_err(|e| format!("input: {e}"))?;
            sources.input = Some(input);
        }
        // Made-up input (the PC): it has no fd, so a thread waits for it.
        None => {
            let mut input = input;
            std::thread::spawn(move || {
                while let Ok(events) = input.wait(-1) {
                    if events.into_iter().any(|e| tx.send(Wake::Input(e)).is_err()) {
                        break;
                    }
                }
            });
        }
    }

    // The processor's floor (docs/SPEED.md): said once, so a phone where it cannot be held is seen in the log.
    let mut floor = match power::Floor::detect() {
        Ok(f) => {
            println!(
                "cpu      {}; the top from a touch until {} ms after",
                f.describe(),
                power::Floor::LIFT.as_millis()
            );
            Some(f)
        }
        Err(e) => {
            if !a.host {
                println!("cpu      no floor ({e}): the kernel's governor alone sets the frequency");
            }
            None
        }
    };
    let mut redraw = false;
    let mut held_by: Vec<String> = vec![];
    let mut history = render::History::default();
    let start = lsys::monotonic_ns();
    let mut shots = a.shots.clone();
    shots.sort_by(|x, y| x.0.total_cmp(&y.0));
    // Connections asking for the frame on screen (`lum shot`), answered after the next frame.
    let mut asks: Vec<std::os::unix::net::UnixStream> = vec![];
    let mut furthest = 0.0f32;
    let mut script = None;
    let (mut drawn, mut idle_waits) = (0u64, 0u64);
    let mut intervals: Vec<f64> = vec![];
    let mut draws: Vec<(f64, u32, u32, bool)> = vec![];
    let mut last_drawn: Option<u64> = None;
    let mut run = shell::frames::Run::default();
    let mut touch_at: Option<u64> = None;
    // Touch at the frame's time (D27), and each frame started as late as its measured cost allows (X1).
    let mut resample = input::resample::Resampler::default();
    resample.set_unit(unit);
    let mut pacer = screen::pace::Pacer::default();
    pacer.reset();
    // A frame held back by the pacer starts at this time (monotonic ns).
    let mut hold_until: Option<u64> = None;
    let mut was_following = false;
    // When the frame before the last reached the glass, inside a stream of frames.
    let mut glass_before: Option<u64> = None;
    // Frames drawn one after another, this one included.
    let mut stream = 0u32;
    // What handling the last round's events took (ns): a slow frame says so.
    let mut fed_ns = 0u64;
    // How long the pacer held the frame back (ns).
    let mut held_ns = 0u64;
    let mut minute = String::new();
    // The owner's city (D138): the one kept from an earlier pick; kept again whenever Settings changes it.
    let mut city = match a.host {
        true => a.city,
        false => a.city.or_else(|| place::City::from_saved(&std::fs::read_to_string(shell::PLACE_FILE).ok()?)),
    };
    ui.with(|h| h.city = city);
    match &city {
        Some(c) => println!("place    {} (clock {:+} s from UTC)", c.name, c.offset(wall as i64)),
        None => println!("place    not set: the clock shows UTC, the sky night"),
    }
    // The input stack says when it has opened the script's touchscreen; the script starts touching after that.
    let (seen_tx, seen_rx) = channel::<()>();
    let mut seen_rx = Some(seen_rx);
    let mut app: Option<Running> = None;
    let mut gpu = Surfacer { ctx: &ctx, alloc: None, graveyard: Default::default() };
    // Centres of the running app's first nodes (pixels), for the app script.
    let nodes: NodeCentres = std::sync::Arc::new(std::sync::Mutex::new(HashMap::new()));
    let mut starts = 0u64;
    let mut sky = shell::sky::Background::find(&ui.scene);
    let mut sun_light: Option<shell::sun::Light> = None;
    // Shown for the first time: it moves as if just woken.
    let mut was_off = true;
    let mut light_to: Option<[f32; 2]> = a.tilt;
    // A PC run's developer mode (its fake PIN answers).
    let mut fake_dev = false;
    // What init says about the PIN and the lock, before the first frame (D84): init holds the lock, so a shell
    // started again after it ended comes up at the lock screen. No answer reads as locked. (A PC run has no init:
    // its made-up answers come through the loop.)
    if a.show.is_none() {
        if a.host {
            ui.with(|h| h.pin_ask = Some((shell::system::PinFor::State, pinproto::Request::State)));
        } else {
            let state = match pinproto::ask(&pinproto::Request::State) {
                pinproto::Reply::Ok(lines) => pinproto::State::parse(&lines),
                other => {
                    println!("pin      init did not say whether the phone is locked ({other:?}): locked");
                    pinproto::State { pin: true, locked: true, ..Default::default() }
                }
            };
            println!("pin      {}", if state.locked { "locked: the lock screen first" } else { "open" });
            ui.with(|h| {
                if state.locked {
                    h.lock_now();
                    h.pin_ask = None; // init already has it locked
                }
                h.take_state(state);
            });
        }
    }
    let mut ui_moved = 0u64;
    let mut idle = Duration::ZERO;
    let mut woke: VecDeque<Wake> = VecDeque::new();
    loop {
        let now = lsys::monotonic_ns();
        let secs = (now - start) as f64 / 1e9;
        if a.seconds.is_some_and(|s| secs >= s) {
            // A run that ends while the screen is off wakes it as the power key does and shows one more frame: the
            // screen is never left dark, nor lit with nothing on it.
            match sleep.as_mut().filter(|p| p.off()) {
                Some(p) => {
                    let c = p.sleep.power_key(now);
                    redraw |= p.apply(c, &mut screen);
                }
                None => break,
            }
        }
        // The wall clock: rebuilt when the minute changes.
        // A new minute: the battery is read again too (a driver that changes it without an event still shows).
        let ticked = shell::tick_clock(&mut ui, &mut minute);
        let moved = ui.app.city != city;
        if moved {
            city = ui.app.city;
            // One short write in place (the shell may not rename files): a torn one reads as no city.
            if let (Some(c), false) = (&city, a.host)
                && let Err(e) = std::fs::write(shell::PLACE_FILE, c.saved())
            {
                println!("place    not kept: {e}");
            }
            if let Some(c) = &city {
                println!("place    {}", c.name);
            }
        }
        // The sky's sun (D128), once a minute: where it stands at the owner's place; with no place, night.
        if (ticked || moved || sun_light.is_none())
            && let Some(b) = &mut sky
        {
            let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let at = a.place.or(city.map(|c| shell::sun::Place { lat: c.lat, lon: c.lon }));
            let l = a.sun.or(at.map(|p| shell::sun::light(unix as i64, p))).unwrap_or(shell::sun::NIGHT);
            if sun_light != Some(l) {
                sun_light = Some(l);
                b.live.set_light(l);
                // The accent follows the sky (D128), unless the user pinned one.
                let hue = Home::sky_hue_under(l);
                if ui.app.sky_hue != hue {
                    ui.with(|h| h.set_sky_hue(hue));
                }
                println!("sky      day {:.2}, low sun {:.2}{}", l.day, l.low, if l.rising { ", rising" } else { "" });
            }
        }
        if ticked && !a.host && a.battery.is_none() {
            feed(&mut ui, Wake::Power, &seen_tx, &mut app, &mut gpu);
            if a.wifi.is_none() {
                feed(&mut ui, Wake::Wifi, &seen_tx, &mut app, &mut gpu);
            }
        }
        // A try's countdown (task I8): the notice changes once a second, nothing else is drawn for it.
        let try_next = shell::tick_try(&mut ui, now);
        if let Some(p) = &mut sleep {
            p.debugged = stays_awake(cfg!(feature = "dev"), p.sleeps, ui.app().pin_state.as_ref());
            let c = p.sleep.tick(now);
            redraw |= p.apply(c, &mut screen);
        }
        let off = sleep.as_ref().is_some_and(Power::off);
        power_menu(&mut ui, sleep.as_mut(), off);
        // The quick panel's slider (D131): the backlight's level, kept as the level it comes back to after a dim.
        if let Some(share) = ui.app.brightness_ask {
            ui.with(|h| h.brightness_ask = None);
            if let Some(p) = sleep.as_mut()
                && let Some(l) = &p.light
            {
                let level = ((l.max as f32 * share).round() as u32).clamp(1, l.max.max(1));
                p.level = level;
                if !off && let Err(e) = l.set(level) {
                    slog!("backlight: {e}");
                }
            }
        }
        if let Some(ask) = ui.app.wifi_ask.clone() {
            ui.with(|h| h.wifi_ask = None);
            ask_wifi(ask, a.wifi.is_some(), &ask_tx, &mut sources);
        }
        // The screen went off: locked until the PIN (D84).
        if off && !was_off {
            ui.with(Home::lock_now);
        }
        if ui.app.pin_ask.is_some() {
            let mut ask = None;
            ui.with(|h| ask = h.pin_ask.take());
            if let Some((f, r)) = ask {
                ask_pin(f, r, a.host, &mut fake_dev, (&ask_tx, &mut sources));
            }
        }
        // The fingers where they are at this frame's time, between or a little past the panel's own samples.
        if let Some((t, points)) = resample.frame(now) {
            ui.touch(t, &points);
        }
        let mut changed = ui.frame(now);
        if let Some(m) = ui.take_feel()
            && let Some(p) = ui.app().style.pulse(m)
        {
            println!("feel     {} ({} ms, {:.2})", m.name(), p.ms, p.strength);
            if let Some(motor) = &motor {
                motor.play(power::vibrator::Pulse { ms: p.ms, strength: p.strength });
            }
        }
        // The live sky (D74): moves while the phone is used and it is seen, and only once the UI has been still for
        // two frames with nothing left to paint ahead: its step recomposes the whole screen, and on top of the UI's
        // own motion (or its last frames still on the GPU) it costs frames on the GE8320.
        if changed {
            ui_moved = now;
        }
        if let Some(b) = &mut sky {
            if off {
                b.live.stop();
            } else {
                if was_off {
                    b.live.touch(now);
                }
                // (A new light, once a minute, is drawn in a still moment whatever waits: nothing moves then.)
                if now.saturating_sub(ui_moved) > QUIET && (r.waiting().is_empty() || b.live.due()) {
                    changed = b.step(&mut ui.scene, now, ui.app.sky_seen());
                }
            }
        }
        // The light on glass (D121, D130): the sensor is on while the screen is; a turn redraws the lit panes.
        if off != was_off && !a.host {
            sources.light_on(!off);
        }
        if let Some(l) = light_to.take()
            && !off
            && ui.scene.light != l
        {
            ui.set_light(l);
            changed = true;
        }
        was_off = off;
        furthest = ui.scrolled(home::LIST).map_or(furthest, |y| furthest.max(y / ui.unit));
        // Nothing is shown while the screen is off: a shot due then is skipped.
        if off && shots.first().is_some_and(|s| secs >= s.0) {
            println!("shot     {} skipped: the screen is off", shots.remove(0).1);
        }
        if off {
            for s in asks.drain(..) {
                answer_shot(s, Err("the screen is off".into()));
            }
        }
        let file_due = shots.first().is_some_and(|s| secs >= s.0);
        let shoot = file_due || !asks.is_empty();
        // A buffer that never held a frame (age 0) is drawn at once: every later change then redraws only what it
        // damaged, never the whole screen because an old buffer is still blank.
        if !off && (changed || shoot || redraw || screen.age() == 0) {
            'draw: {
                if let Some(f) = &mut floor {
                    let _ = f.busy(std::time::Instant::now());
                }
                let full = render::Rect::new(0.0, 0.0, w, h);
                let clip = if shoot || redraw { None } else { history.clip(&ui.scene, full, screen.age()) };
                // Changed, but not on screen (a spring settling under a pixel): the picture shown stays and no frame is
                // drawn or sent; the loop waits for the next vsync in its place (where the screen tells when that is).
                if clip.is_some()
                    && history.unchanged()
                    && r.waiting().is_empty()
                    && let Some(ns) = screen.to_next_vsync()
                {
                    idle = Duration::from_nanos(ns);
                    // The next frame's gap is not a frame late: none was due.
                    last_drawn = None;
                    run.still();
                    break 'draw;
                }
                redraw = false;
                let fbo = screen.target(&ctx);
                let t0 = lsys::monotonic_ns();
                r.used(t0.saturating_sub(now) as f32 / 1e6);
                let st = r.frame(&ui.scene, fbo, [mode.width, mode.height], screen.bgr(), clip.as_deref())?;
                ui.waiting(r.waiting());
                if a.finish {
                    // SAFETY: plain GL call on the current context.
                    unsafe { (ctx.gl.glFinish)() };
                }
                let t1 = lsys::monotonic_ns();
                if a.finish {
                    draws.push(((t1 - t0) as f64 / 1e6, st.painted, st.composed, ui.app.open.is_some()));
                }
                screen.present(&ctx)?;
                // D121: the glass the GPU has room for, from the GPU time of frames that drew glass.
                let frame_gpu = screen.gpu_ns();
                if let (Some(gpu), Some(period)) = (frame_gpu, screen.period_ns())
                    && st.glass > 0
                    && let Some(lite) = glass_tier.frame(gpu, period)
                {
                    r.set_glass_lite(lite);
                    redraw = true;
                    println!(
                        "shell: glass {} (GPU {:.1} ms a frame)",
                        if lite { "simpler" } else { "full" },
                        gpu as f64 / 1e6
                    );
                }
                if let Some(p) = sleep.as_mut().filter(|p| p.light_after_frame) {
                    p.light_after_frame = false;
                    p.apply(shell::sleep::Change::Bright, &mut screen);
                }
                let t = lsys::monotonic_ns();
                let frame_glass = screen.glass_ns();
                run.frame(
                    shell::frames::Frame {
                        shown: t,
                        toolkit: t0.saturating_sub(now),
                        draw: t1.saturating_sub(t0),
                        present: t.saturating_sub(t1),
                        gpu: frame_gpu,
                        touch: touch_at.take(),
                        painted: st.painted,
                        glass: frame_glass,
                        held: held_ns,
                    },
                    screen.period_ns().unwrap_or(0),
                );
                // The next frame starts as late as this one's kind allows; not while layers wait to be painted
                // ahead (that work takes the frame's spare time).
                let period = screen.period_ns().unwrap_or(0);
                let following = ui.following();
                if following && !was_following {
                    pacer.gesture();
                }
                was_following = following;
                pacer.frame(t1.saturating_sub(now), frame_gpu);
                // Late or on time is judged only inside a stream of frames: this frame's news is of the frame
                // before it, which counts when it had a frame before it too (a lone frame, a sky step or the
                // first after a pause, is sent at any moment of a period and says nothing about the pace).
                // Late is: the glass showed the frame before it for more than a period (not: long from sent to
                // shown, which a frame sent early in a period is without being late).
                stream = if last_drawn.is_some() { stream + 1 } else { 1 };
                if stream < 2 {
                    glass_before = None;
                }
                if let Some((_, on)) = frame_glass.filter(|_| stream >= 2) {
                    if let Some(b) = glass_before.filter(|_| stream >= 3) {
                        pacer.shown(on.saturating_sub(b) > period + period / 2, period);
                    }
                    glass_before = Some(on);
                }
                // The vsync the next frame is sent on: a period after the frame before this one reached the glass
                // (the kernel's time of its present fence, just waited for). The composer's own vsync times
                // are a second choice: they need not be in step with the glass.
                let next_vsync = frame_glass
                    .map(|(_, on)| (on + period).saturating_sub(t))
                    .filter(|to| *to > 0 && *to <= period)
                    .or_else(|| screen.to_next_vsync());
                // Only a frame that follows a moving finger starts late: it is the one that gains (the finger
                // shown nearer to where it is), and its cost is known from the frames before it. A finger that
                // only presses may lift in the next frame, and that frame may build a page (X1: opening
                // Settings by a tap was a frame late, held 12 ms for a frame of 7 ms where 2 were expected).
                let held_frame = following && r.waiting().is_empty() && !a.finish;
                if let Some(to_vsync) = next_vsync.filter(|_| held_frame) {
                    let wait = pacer.wait_ns(to_vsync, period);
                    hold_until = (wait >= 1_000_000).then(|| t + wait);
                }
                if let Some(l) = last_drawn {
                    let gap = (t - l) as f64 / 1e6;
                    // The last ten minutes of moving frames at most: the shell runs for weeks.
                    if intervals.len() >= 36_000 {
                        intervals.clear();
                    }
                    intervals.push(gap);
                    if gap > 20.0 {
                        // With the processor's state: a slow frame at a low frequency is the floor's to fix.
                        let cpu = floor.as_ref().map_or(String::new(), |f| {
                            format!("; cpu {} MHz, {:?}", f.running_khz().unwrap_or(0) / 1000, f.level())
                        });
                        println!(
                            "slow     {secs:.2} s: {gap:.1} ms since the last frame (events {:.1}, toolkit {:.1}, draw {:.1} [sort {:.1}, \
                         paint {:.1}, glass {:.1}, compose {:.1}], present {:.1} ms; {} painted, {} composed, {} backdrops{cpu})",
                            fed_ns as f64 / 1e6,
                            (t0 - now) as f64 / 1e6,
                            (t1 - t0) as f64 / 1e6,
                            st.cpu_us[0] as f64 / 1e3,
                            st.cpu_us[1] as f64 / 1e3,
                            st.cpu_us[2] as f64 / 1e3,
                            st.cpu_us[3] as f64 / 1e3,
                            (t - t1) as f64 / 1e6,
                            st.painted,
                            st.composed,
                            st.backdrops
                        );
                    }
                }
                last_drawn = Some(t);
                drawn += 1;
                // Surface frames shown in this one are on screen: the app may draw its next (D65). A buffer the GPU read
                // as it is goes back with a fence that signals once this frame no longer reads it (D66).
                if let Some(r) = app.as_mut() {
                    let released = r.surfaces.drawn(|id| ui.at_rest(shell::remote::KEY_BASE | u64::from(id)));
                    let fence = released.iter().any(|x| x.gpu).then(|| gpu.done_fence());
                    for x in released {
                        let fence = fence.as_ref().filter(|_| x.gpu).and_then(|f| f.as_ref()?.try_clone().ok());
                        let m = appproto::Released { id: x.id, buffer: x.buffer, fence };
                        let _ = r.tell(&appproto::Msg::Released(m));
                    }
                }
                // Images of buffers gone before this frame: no frame from now on reads them.
                for i in gpu.graveyard.take() {
                    ctx.drop_image(i);
                }
                if shoot {
                    let rgba = screen.shot().map(|mut rgba| {
                        if screen.bgr() {
                            rgba.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
                        }
                        std::sync::Arc::new(rgba)
                    });
                    for s in asks.drain(..) {
                        answer_shot(s, rgba.clone().map(|px| (mode.width, mode.height, px)));
                    }
                    if file_due {
                        let (_, path) = shots.remove(0);
                        let rgba = rgba?;
                        std::fs::write(&path, pngw::encode(mode.width, mode.height, &rgba))
                            .map_err(|e| e.to_string())?;
                        println!("shot     {path} at {secs:.2} s");
                    }
                }
                if drawn == 1 && !a.taps.is_empty() {
                    let mut finger =
                        if a.host { Finger::Host(host_tx.clone()) } else { Finger::uinput((mode.width, mode.height))? };
                    let mut taps = a.taps.clone();
                    taps.sort_by(|x, y| x.0.total_cmp(&y.0));
                    std::thread::spawn(move || {
                        let from = std::time::Instant::now();
                        for (at, x, y) in taps {
                            std::thread::sleep(Duration::from_secs_f64(at).saturating_sub(from.elapsed()));
                            if let Err(e) = finger.tap((x, y)) {
                                println!("tap      {e}");
                            }
                        }
                    });
                }
                if drawn == 1 && a.script {
                    let (finger, seen) = if a.host {
                        (Finger::Host(host_tx.clone()), None)
                    } else {
                        (Finger::uinput((mode.width, mode.height))?, seen_rx.take())
                    };
                    script = Some(match a.play.as_ref().or(a.apps.first().map(|p| &p.0)) {
                        None => play(&ui, finger, seen, (mode.width, mode.height))?,
                        Some(tile) => {
                            let flags = (a.keep, a.pick, a.watch);
                            play_app(&ui, finger, seen, tile, nodes.clone(), flags, (mode.width, mode.height))?
                        }
                    });
                }
            }
        } else {
            // Nothing moves: sleep until input, the next minute, a shot or the end.
            last_drawn = None;
            if let Some(line) = run.end() {
                let phase = screen.phase_ns().map_or("?".into(), |p| format!("{:.1}", p as f64 / 1e6));
                println!(
                    "{line}; pace: {}; glass {phase} ms behind the composer's vsync; caches {:.1} MiB",
                    pacer.describe(),
                    r.cache_bytes() as f64 / (1024.0 * 1024.0)
                );
            }
            let mut wait = 1.0f64;
            if let Some(f) = &mut floor {
                let t = std::time::Instant::now();
                let _ = f.tick(t);
                // Woken when the floor has to come down: it never stays raised while the phone rests.
                if let Some(d) = f.next_in(t) {
                    wait = wait.min(d.as_secs_f64() + 0.001);
                }
            }
            if let Some(s) = shots.first() {
                wait = wait.min(s.0 - secs);
            }
            // A try's next second, while the screen is on (off, the notice is not seen).
            if let Some(n) = try_next.filter(|_| !off) {
                wait = wait.min(n as f64 / 1e9);
            }
            if let Some(s) = a.seconds {
                wait = wait.min(s - secs);
            }
            if let Some(n) = sleep.as_ref().and_then(|p| p.sleep.next_in(now)) {
                wait = wait.min(n as f64 / 1e9);
            }
            // The sky's next step, once the UI has been still long enough.
            // (Not while layers wait to be painted ahead: it does not step then, and waking for it would spin.)
            let steps = |b: &shell::sky::Background| r.waiting().is_empty() || b.live.due();
            if let Some(n) = sky.as_ref().filter(|b| steps(b)).and_then(|b| b.live.next_in(now)) {
                let quiet = (ui_moved + QUIET + 1).saturating_sub(now);
                wait = wait.min(n.max(quiet) as f64 / 1e9);
            }
            idle_waits += 1;
            if a.wakeups && sleep.as_ref().is_some_and(Power::off) {
                let now: Vec<String> = power::suspend::active_sources()
                    .map(|v| v.into_iter().map(|s| s.name).collect())
                    .unwrap_or_else(|e| vec![format!("({e})")]);
                if now != held_by {
                    println!(
                        "sleep    held awake by: {}",
                        if now.is_empty() { "nothing".into() } else { now.join(", ") }
                    );
                    held_by = now;
                }
            }
            idle = Duration::from_secs_f64(wait.max(0.0));
        }
        // The loop's one wait (FL3): for as long as nothing moves, not at all while frames are drawn.
        let held_from = lsys::monotonic_ns();
        if let Some(at) = hold_until {
            idle = Duration::from_nanos(at.saturating_sub(held_from));
        }
        sources.wait(std::mem::take(&mut idle), &mut woke)?;
        // A frame held back: what comes meanwhile waits with it (touches: it takes the fingers at its own
        // time). Only a socket the loop itself has yet to read starts it now: it stays readable, and waiting
        // on would spin. Under a millisecond left: it starts (the wait counts in milliseconds).
        while let Some(at) = hold_until.take() {
            let left = at.saturating_sub(lsys::monotonic_ns());
            if left < 1_000_000 || woke.iter().any(|w| matches!(w, Wake::AppSocket | Wake::Appd)) {
                break;
            }
            hold_until = Some(at);
            let mut more = VecDeque::new();
            sources.wait(Duration::from_nanos(left), &mut more)?;
            woke.extend(more);
        }
        held_ns = if last_drawn.is_some() { lsys::monotonic_ns().saturating_sub(held_from) } else { 0 };
        woke.extend(rx.try_iter());
        let fed_from = lsys::monotonic_ns();
        while let Some(e) = woke.pop_front() {
            let e = match e {
                Wake::Shot(s) => {
                    asks.push(s);
                    continue;
                }
                Wake::Light(l) => {
                    light_to = Some(l);
                    continue;
                }
                Wake::LightSocket => {
                    sources.light_on(!was_off);
                    continue;
                }
                Wake::Appd => {
                    if let Some(d) = &appd
                        && !d.read()
                    {
                        println!("appd     gone: installed apps cannot be started");
                        sources.unwatch(&*d.link.borrow());
                    }
                    continue;
                }
                Wake::AppSocket => {
                    // Its messages, as far as this frame's budget goes (FL2 (b)); handled next, in order.
                    if let Some(r) = app.as_mut().filter(|r| !r.ended) {
                        let mut got = vec![];
                        while !r.budget.spent() && !r.ended {
                            match r.proc.conn().recv(false) {
                                Ok(appproto::Got::Nothing) => break,
                                g => {
                                    r.budget.take();
                                    r.ended = !matches!(g, Ok(appproto::Got::Msg(_)));
                                    got.push(Wake::App(r.started, g.unwrap_or(appproto::Got::Closed)));
                                }
                            }
                        }
                        if r.budget.spent() || r.ended {
                            sources.unwatch(r.proc.conn());
                        }
                        for e in got.into_iter().rev() {
                            woke.push_front(e);
                        }
                    }
                    continue;
                }
                e => e,
            };
            if let Some(b) = &mut sky {
                b.live.touch(lsys::monotonic_ns());
            }
            // A finger on the screen: the cores to the top now, before the work it starts.
            if let Wake::Input(input::Event::Touch { time_ns, .. }) = &e {
                touch_at = Some(*time_ns);
                if let Some(f) = &mut floor {
                    let _ = f.touch(std::time::Instant::now());
                }
            }
            match route(&mut sleep, &mut screen, e, &mut redraw) {
                // A move of the fingers that are down waits for the frame, which takes them at its own time
                // (D27); a finger going down or lifting is given as it is, after the last move.
                Some(Wake::Input(input::Event::Touch { time_ns, points, .. })) => {
                    if resample.same_fingers(&points) {
                        resample.push(time_ns, points);
                    } else {
                        if let Some((t, last)) = resample.flush() {
                            ui.touch(t, &last);
                        }
                        ui.touch(time_ns, &points);
                        if !points.is_empty() {
                            resample.start(time_ns, points);
                        }
                    }
                }
                Some(e) => feed(&mut ui, e, &seen_tx, &mut app, &mut gpu),
                None => {}
            }
        }
        fed_ns = lsys::monotonic_ns().saturating_sub(fed_from);
        if a.script
            && (a.play.is_some() || !a.apps.is_empty())
            && let Ok(mut m) = nodes.lock()
        {
            m.clear();
            for id in 1..=SCRIPT_NODES {
                if let Some(r) = ui.rect(shell::remote::KEY_BASE | u64::from(id)) {
                    m.insert(id, (r.x + r.w * 0.5, r.y + r.h * 0.5));
                }
            }
            if let Some(r) = ui.rect(home::PICK_ROW).filter(|_| ui.app.picker.is_some()) {
                m.insert(PICKER_FIRST, (r.x + r.w * 0.5, r.y + r.h * 0.5));
            }
        }
        if let Some(r) = &app {
            show_frames(&mut ui, r);
        }
        // The installed apps, once no window is open (tiles are known by their place).
        if let Some(d) = &appd
            && ui.app.open.is_none()
            && app.is_none()
            && let Some(listed) = d.listed.take()
        {
            match listed {
                Ok(apps) => {
                    let own = owned(apps);
                    println!("appd     {} apps installed", own.len());
                    let tiles = home::tiles(&own, &a.apps, &a.icons, demo_tile);
                    ui.with(|h| h.tiles = tiles);
                }
                Err(e) => println!("appd     no list of installed apps: {e}"),
            }
        }
        tend_app(&mut ui, &mut app, &mut starts, &sources, a.host, ([w / unit, h / unit], unit), appd.as_ref());
    }
    if let Some(r) = app.take() {
        r.proc.stop(appd.as_ref());
    }
    // The last stop reaches appd before the shell ends.
    if let Some(d) = appd {
        d.link.borrow_mut().finish();
    }
    // The screen is left on and lit (a run that ends while it is off or dim).
    if let Some(p) = &mut sleep {
        p.asleep.want(false);
        if p.off() {
            let _ = screen.set_power(true);
        }
        p.apply(shell::sleep::Change::Bright, &mut screen);
    }
    if let Some(s) = script {
        s.join().map_err(|_| "script thread panicked")??;
    }
    if a.finish {
        // GPU time per frame, in runs of the same kind (painting, composing only), for the window transitions.
        let line: Vec<String> = draws
            .iter()
            .map(|(ms, p, c, o)| {
                format!(
                    "{ms:.1}{}{}/{c}",
                    if *o { "w" } else { "" },
                    if *p > 0 { format!("p{p}") } else { String::new() }
                )
            })
            .collect();
        println!("gpu      {}", line.join(" "));
    }
    intervals.sort_by(f64::total_cmp);
    let pick = |q: f64| intervals.get(((intervals.len() as f64 - 1.0) * q) as usize).copied().unwrap_or(0.0);
    let late = intervals.iter().filter(|&&i| i > 20.0).count();
    println!(
        "frames   {drawn} drawn, {idle_waits} idle waits; while moving: p50 {:.2} p95 {:.2} max {:.2} ms, {late} over 20 ms",
        pick(0.5),
        pick(0.95),
        pick(1.0)
    );
    println!("caches   {:.1} MiB of GPU memory", r.cache_bytes() as f64 / (1024.0 * 1024.0));
    println!(
        "app      {} taps; open {:?}; list scrolled to {furthest:.0} units",
        ui.app.taps,
        ui.app.open.and_then(|i| ui.app.tiles.get(i)).map(|t| t.name.as_str())
    );
    Ok(())
}

/// Asks the Wi-Fi service off the UI thread (a scan takes seconds); the answer comes back as a [`Wake`]. With a
/// made-up Wi-Fi (`--wifi`, PC shots) a scan answers with made-up networks.
/// Dev (shots): opens a system screen as a user would reach it.
fn show(ui: &mut Ui<Home>, what: &str) -> Result<(), String> {
    use home::Msg;
    use shell::system::{PinKey, Settings};
    use ui::App;
    let mut state = pinproto::State { pin: true, ..Default::default() };
    state.first_start = what.starts_with("first-");
    // A try: four minutes and twelve seconds left, or the last minute's warning.
    state.try_left = match what {
        "try" | "try-settings" => Some(252),
        "try-end" => Some(48),
        _ => None,
    };
    if what == "developer" {
        state.developer = true;
        state.asking = vec!["3f9a".repeat(16)];
        state.allowed = vec!["0b".repeat(32)];
    }
    ui.with(|h| {
        h.take_state(state);
        match what {
            "first-wifi" | "try" | "try-end" => {}
            "first-ready" => h.update(Msg::FirstNext),
            "lock" => h.lock_now(),
            "lock-pad" => {
                h.lock_now();
                h.update(Msg::LockTap);
                h.update(Msg::Pin(PinKey::Digit(1)));
                h.update(Msg::Pin(PinKey::Digit(2)));
            }
            _ => {
                h.settings = Some(Settings::default());
                match what {
                    "change-pin" => h.update(Msg::SettingsRow(1)),
                    "developer" => h.update(Msg::SettingsRow(2)),
                    "about" => h.update(Msg::SettingsRow(3)),
                    "place" | "place-found" => {
                        h.update(Msg::SettingsRow(6));
                        if what == "place-found" {
                            "san".chars().for_each(|c| h.update(Msg::Key(shell::keyboard::Key::Char(c))));
                        }
                    }
                    "about-lit" => {
                        h.update(Msg::SettingsRow(3));
                        (0..8).for_each(|_| h.update(Msg::AboutTap));
                    }
                    "health" | "health-item" => {
                        h.update(Msg::SettingsRow(5));
                        let lines = shell::system::fake_health().lines();
                        h.pin_answer(shell::system::PinFor::Health, pinproto::Reply::Ok(lines));
                        if what == "health-item" {
                            h.update(Msg::HealthRow(7));
                        }
                    }
                    _ => {}
                }
            }
        }
        h.pin_ask = None;
    });
    match what {
        "lock" | "lock-pad" | "settings" | "change-pin" | "developer" | "about" | "about-lit" | "health" | "place"
        | "place-found" | "health-item" | "first-wifi" | "first-ready" | "try" | "try-end" | "try-settings" => Ok(()),
        w => Err(format!("--show: no screen {w}")),
    }
}

/// Asks init about the PIN off the UI thread (a check runs the chip chain, over a second); a PC run answers itself.
fn ask_pin(
    f: shell::system::PinFor,
    r: pinproto::Request,
    fake: bool,
    dev: &mut bool,
    (tx, sources): (&Tx, &mut Sources),
) {
    slog!("pin: asking {r:?}");
    if fake {
        let _ = tx.send(Wake::PinAnswer(f, shell::system::fake_answer(&r, dev)));
        return;
    }
    // Sent now, answered as an event (FL3): a check runs the chip chain in init, over a second.
    sources.ask(pinproto::begin(&r).map_err(|e| e.to_string()), Asked::Pin(f), pinproto::ANSWER_TIME);
}

fn ask_wifi(ask: home::WifiAsk, fake: bool, tx: &Tx, sources: &mut Sources) {
    use wifiproto::hex;
    let line = match &ask {
        home::WifiAsk::Scan => "scan".to_string(),
        home::WifiAsk::Connect(n) => format!("connect {}", hex(n)),
        home::WifiAsk::JoinOpen(n) => format!("join {}", hex(n)),
        home::WifiAsk::Join(n, p) => format!("join {} {}", hex(n), hex(p.as_bytes())),
        home::WifiAsk::Power(true) => "on".to_string(),
        home::WifiAsk::Power(false) => "off".to_string(),
    };
    if fake && let home::WifiAsk::Power(_) = ask {
        let _ = tx.send(Wake::WifiAnswer(ask, Ok(String::new())));
        return;
    }
    if !(fake && ask == home::WifiAsk::Scan) {
        // Sent now, answered as an event (FL3): a scan takes seconds.
        return sources.ask(wifiproto::begin(&line), Asked::Wifi(ask), wifiproto::ANSWER_TIME);
    }
    let tx = tx.clone();
    std::thread::spawn(move || {
        let r = {
            let net = |dbm, secure, saved, name: &str| wifiproto::Net {
                dbm,
                mhz: 2437,
                secure,
                saved,
                name: name.as_bytes().to_vec(),
            };
            let nets = [
                net(-48, true, true, "Home"),
                net(-63, true, false, "Neighbours 5G"),
                net(-71, false, false, "Café guest"),
                net(-84, true, false, "Printer-2F"),
            ];
            Ok(nets.iter().map(|n| n.line() + "\n").collect())
        };
        let _ = tx.send(Wake::WifiAnswer(ask, r));
    });
}

/// The network list shows what the service answered.
fn wifi_answer(h: &mut Home, ask: &home::WifiAsk, r: Result<String, String>) {
    if let home::WifiAsk::Join(..) = ask {
        return h.joined(r);
    }
    // The switch (D131): shown at once; the service's status file says the truth right after.
    if let home::WifiAsk::Power(on) = ask {
        match r {
            Ok(_) => h.wifi_switched(*on),
            Err(e) => slog!("wifi: turning {}: {e}", if *on { "on" } else { "off" }),
        }
        return;
    }
    let Some(sheet) = &mut h.wifi_sheet else { return };
    match (ask, r) {
        (home::WifiAsk::Scan, r) => sheet.nets = Some(r.map(|t| t.lines().filter_map(wifiproto::Net::parse).collect())),
        (_, Ok(address)) => sheet.note = Some(format!("Connected: {}", address.trim())),
        (_, Err(e)) => sheet.note = Some(format!("Not joined: {e}")),
    }
}

/// inotify: a file was renamed into the watched directory (the service replaces its status that way).
const IN_MOVED_TO: u32 = 0x80;
/// inotify: a file was made in the watched directory (the sensor service's socket).
const IN_CREATE: u32 = 0x100;
/// The sensor service's light socket (D130, `sensors serve`) and its directory.
const LIGHT_DIR_PATH: &str = "/dev/lumen/sensors";
const LIGHT_SOCKET: &str = "/dev/lumen/sensors/light";

fn feed(ui: &mut Ui<Home>, e: Wake, script_seen: &Sender<()>, app: &mut Option<Running>, gpu: &mut Surfacer) {
    match e {
        Wake::Input(input::Event::Added { name, .. }) if name == SCRIPT_TOUCH => {
            let _ = script_seen.send(());
        }
        // Shots are taken by the main loop, which holds the screen.
        Wake::Input(_)
        | Wake::Slept(..)
        | Wake::Shot(_)
        | Wake::Appd
        | Wake::AppSocket
        | Wake::Light(_)
        | Wake::LightSocket => {}
        Wake::Power => {
            let b = battery::read(std::path::Path::new(battery::CLASS));
            if ui.app.battery != b {
                ui.with(|h| h.set_battery(b));
            }
        }
        Wake::Wifi => {
            let w = wifiproto::Status::read();
            if ui.app.wifi != w {
                ui.with(|h| h.wifi = w);
            }
        }
        Wake::WifiAnswer(ask, r) => ui.with(|h| wifi_answer(h, &ask, r)),
        Wake::PinAnswer(f, r) => ui.with(|h| h.pin_answer(f, r)),
        Wake::App(n, got) => {
            let Some(r) = app.as_mut().filter(|r| r.started == n) else { return };
            match from_app(r, got, gpu) {
                Ok(Some(shown)) => ui.with(|h| h.remote = Some(shown)),
                Ok(None) => {}
                Err(why) => {
                    // A broken rule or a gone app closes its window (D49); the next frame's check stops it.
                    println!("app      {}: {why}", r.name);
                    ui.with(|h| h.open = None);
                }
            }
        }
    }
}

/// Shows each surface's newest frame (D65), only while the surface is at rest: in motion (its window opening, closing
/// or settling) a new frame each screen frame would be drawn with everything around it, so the app waits (its next
/// cue comes after the frame that shows this one).
fn show_frames(ui: &mut Ui<Home>, r: &Running) {
    for (id, p) in &r.frames {
        let new = ui.app.remote.as_ref().is_some_and(|s| s.frames.get(id) != Some(p));
        if new && ui.at_rest(shell::remote::KEY_BASE | u64::from(*id)) {
            ui.with(|h| {
                if let Some(s) = &mut h.remote {
                    s.frames.insert(*id, p.clone());
                }
            });
        }
    }
}

/// One message from the running app: `Some` = a commit to show.
/// The GPU side of app surfaces (D66): the allocator whose buffers the GPU reads as they are, and the images of
/// buffers gone, let go after the next frame.
struct Surfacer<'a> {
    ctx: &'a Context,
    /// Chosen at the first surface: `Some(None)` when no allocator's buffers import (shared memory, D65).
    alloc: Option<Option<dmabuf::Allocator>>,
    graveyard: shell::surface::Graveyard,
}

/// DRM_FORMAT_ABGR8888: bytes R, G, B, A in memory, as apps draw.
const RGBA: u32 = u32::from_le_bytes(*b"AB24");

impl Surfacer<'_> {
    /// A dma-buf of `w` x `h` the GPU reads as it is, or None (then surfaces are shared memory).
    fn import(&mut self, w: u32, h: u32) -> Option<shell::surface::Imported> {
        // The screen's rule for rows (64-byte steps); the driver's import says whether it takes it.
        let pitch = (w * 4).next_multiple_of(64);
        let len = pitch as usize * h as usize;
        let one = |ctx: &Context, a: &dmabuf::Allocator| -> Result<shell::surface::Imported, String> {
            use std::os::fd::AsRawFd;
            let dma = a.alloc(len).map_err(|e| e.to_string())?;
            let image = ctx.dmabuf_image(dma.file.as_raw_fd(), w, h, pitch, RGBA)?;
            Ok(shell::surface::Imported { dma, image, pitch, graveyard: self.graveyard.clone() })
        };
        if self.alloc.is_none() {
            let mut why = vec![];
            for a in dmabuf::candidates() {
                match one(self.ctx, &a) {
                    Ok(i) => {
                        println!("surface  zero-copy buffers from {}", a.describe());
                        self.alloc = Some(Some(a));
                        return Some(i);
                    }
                    Err(e) => why.push(format!("{}: {e}", a.describe())),
                }
            }
            println!("surface  shared memory, copied per frame (no dma-buf the GPU takes: {why:?})");
            self.alloc = Some(None);
        }
        let a = self.alloc.as_ref()?.as_ref()?;
        one(self.ctx, a).map_err(|e| println!("surface  dma-buf: {e}")).ok()
    }

    /// A fence that signals when every frame issued so far is done, or None after waiting for that here (a driver
    /// without native fences).
    fn done_fence(&self) -> Option<std::os::fd::OwnedFd> {
        use std::os::fd::FromRawFd;
        let fd = self.ctx.fence_fd();
        if fd >= 0 {
            // SAFETY: `fence_fd` hands us a new fd of our own.
            return Some(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) });
        }
        let gl = &self.ctx.gl;
        // SAFETY: GL calls on the current context; the sync is deleted after the wait.
        unsafe {
            let f = (gl.glFenceSync)(gles::c::SYNC_GPU_COMMANDS_COMPLETE, 0);
            (gl.glClientWaitSync)(f, gles::c::SYNC_FLUSH_COMMANDS_BIT, u64::MAX);
            (gl.glDeleteSync)(f);
        }
        None
    }
}

fn from_app(r: &mut Running, got: appproto::Got, gpu: &mut Surfacer) -> Result<Option<shell::remote::Shown>, String> {
    use appproto::{Got, Msg};
    match got {
        Got::Msg(Msg::Hello(h)) if !r.hello => {
            if h.protocol != appproto::PROTOCOL {
                return Err(format!("speaks protocol {}, this system {}", h.protocol, appproto::PROTOCOL));
            }
            r.hello = true;
            println!("app      {}: hello from {:?} (pid {})", r.name, h.name, r.proc.pid());
            Ok(None)
        }
        Got::Msg(_) if !r.hello => Err("spoke before hello".into()),
        Got::Msg(Msg::Ask(a)) => {
            // One at a time, files only (D64 step 2); anything else is turned down at once.
            if a.kind == 1 && r.asked.is_none() && r.picking.is_none() {
                println!("app      {}: asks for a file ({:?})", r.name, a.why);
                r.asked = Some((a.ask, a.why));
            } else {
                let _ = r.tell(&Msg::Denied(appproto::Denied { ask: a.ask }));
            }
            Ok(None)
        }
        Got::Msg(Msg::Surface(f)) => {
            let (id, size) = (f.id, shell::surface::size(f.width, f.height)?);
            r.tree.apply(Msg::Surface(f))?;
            r.frames.remove(&id);
            if let Some(m) = r.surfaces.make(id, size, &mut |w, h| gpu.import(w, h))? {
                if let Some(p) = r.surfaces.blank(id) {
                    r.frames.insert(id, p);
                }
                let b = appproto::Buffers {
                    id,
                    width: m.width,
                    height: m.height,
                    pitch: m.pitch,
                    first: Some(m.first),
                    second: Some(m.second),
                };
                r.tell(&Msg::Buffers(b))?;
            }
            Ok(None)
        }
        Got::Msg(Msg::Present(p)) => {
            // Shown by `show_frames` once the surface is at rest.
            let px = r.surfaces.present(p.id, p.buffer)?;
            r.frames.insert(p.id, px);
            r.presents += 1;
            Ok(None)
        }
        Got::Msg(m) => {
            let removes = matches!(m, Msg::Remove(_));
            let commit = r.tree.apply(m)?;
            if removes {
                let tree = &r.tree;
                r.surfaces.keep(|id| tree.has(id));
                r.frames.retain(|id, _| tree.has(*id));
            }
            Ok(commit.then(|| {
                let mut s = r.tree.shown();
                s.frames = r.frames.clone();
                s
            }))
        }
        Got::Bad(e) => Err(format!("protocol error: {e}")),
        Got::Closed => Err("ended".into()),
        Got::Nothing => Ok(None),
    }
}

/// Starts the app of the open tile, stops one whose window closed, and hands taps to the running one.
fn tend_app(
    ui: &mut Ui<Home>,
    app: &mut Option<Running>,
    starts: &mut u64,
    sources: &Sources,
    host: bool,
    dims: ([f32; 2], f32),
    appd: Option<&Appd>,
) {
    // A new frame: an app whose budget was spent is read again.
    if let Some(r) = app.as_mut()
        && r.budget.refill()
        && !r.ended
    {
        sources.watch(r.proc.conn(), APP, "app socket");
    }
    if let Some(d) = appd {
        appd_answers(ui, app, starts, sources, dims, d);
    }
    if let Some(r) = app.as_ref().filter(|r| r.deaf.get()) {
        println!("app      {}: closed, it does not take what it is sent", r.name);
        ui.with(|h| h.open = None);
    }
    let open = ui.app.open;
    // Its window closed: the app is ended once the window has left the screen (D122: it shrinks back into its
    // tile, showing the app's last picture; and ending a process, the kernel freeing its graphics memory, held
    // a frame of that motion back on the reference phone). At once when another window takes its place.
    let gone = open.is_some() || !ui.leaving();
    if let Some(r) = app.take_if(|r| open != Some(r.tile) && gone) {
        let pid = r.proc.pid();
        if r.presents > 0 {
            println!("app      {}: {} surface frames presented", r.name, r.presents);
        }
        let status = r.proc.stop(appd);
        ui.with(|h| h.picker = None);
        println!("app      {}: stopped (pid {pid}, status {status:?})", r.name);
        ui.with(|h| h.remote = None);
    }
    if let Some(r) = app.as_ref()
        && !ui.app.outbox.is_empty()
    {
        let mut tags = vec![];
        ui.with(|h| tags = std::mem::take(&mut h.outbox));
        for tag in tags {
            let _ = r.tell(&appproto::Msg::Tapped(appproto::Tapped { tag }));
        }
    }
    if let Some(r) = app.as_mut() {
        answer_asks(ui, r, appd);
    }
    let Some(tile) = open.filter(|_| app.is_none()) else { return };
    let Some(t) = ui.app.tiles.get(tile).cloned() else { return };
    let t0 = lsys::monotonic_ns();
    let started = match &t.kind {
        home::Kind::Demo | home::Kind::Settings => return,
        home::Kind::Program(program) => shell::launch::start(program, 0, host)
            .map(|p| Started { proc: Proc::Own(p), uid: shell::launch::APP_IDS.start, tile, t0 })
            .map_err(|e| e.to_string()),
        home::Kind::Installed(id) => match appd {
            None => Err("appd is not running".into()),
            Some(d) => {
                // Asked once; the answer is an event (FL2 (c)): appd proves the app's image before it mounts it,
                // and the frames go on meanwhile. An app still starting for another tile is answered first.
                if d.starting.get().is_none() {
                    d.starting.set(Some((tile, t0)));
                    d.ask(Ask::Start { tile, id: id.clone() });
                }
                return;
            }
        },
    };
    match started {
        Ok(s) => adopt(ui, app, starts, sources, dims, s),
        Err(e) => {
            println!("app      {}: cannot start: {e}", t.name);
            ui.with(|h| h.open = None);
        }
    }
}

/// An app that has started, for the tile it was started for.
struct Started {
    proc: Proc,
    uid: u32,
    tile: usize,
    /// When its start was asked for.
    t0: u64,
}

/// Makes a started app the one whose window is open: welcomes it and starts reading what it sends.
fn adopt(
    ui: &mut Ui<Home>,
    app: &mut Option<Running>,
    starts: &mut u64,
    sources: &Sources,
    (room, unit): ([f32; 2], f32),
    s: Started,
) {
    let Started { proc, uid, tile, t0 } = s;
    let Some(t) = ui.app.tiles.get(tile).cloned() else {
        proc.stop(None);
        return;
    };
    // The window's room for the app's UI (units): the window less its margins and title lines.
    let welcome =
        appproto::Welcome { protocol: appproto::PROTOCOL, width: room[0] - 48.0, height: room[1] - 96.0 - 70.0, unit };
    if let Err(e) = proc.conn().send_now(&appproto::Msg::Welcome(welcome)) {
        println!("app      {}: {e}", t.name);
    }
    *starts += 1;
    let n = *starts;
    // Its socket is read by the frame loop, as far as each frame's budget goes (FL2 (b), FL3).
    sources.watch(proc.conn(), APP, "app socket");
    let by = if uid == 0 { "by appd".to_string() } else { format!("uid {uid}") };
    println!(
        "app      {}: started {:?} (pid {}, {by}) in {:.1} ms",
        t.name,
        t.kind,
        proc.pid(),
        (lsys::monotonic_ns() - t0) as f64 / 1e6
    );
    let tree = shell::remote::Tree::new(unit);
    *app = Some(Running {
        proc,
        tree,
        tile,
        name: t.name,
        asked: None,
        picking: None,
        started: n,
        hello: false,
        surfaces: Default::default(),
        frames: Default::default(),
        presents: 0,
        deaf: std::cell::Cell::new(false),
        budget: shell::budget::Budget::new(APP_BUDGET),
        ended: false,
        waiting: false,
    });
}

fn deny(r: &Running, ask: u32) {
    let _ = r.tell(&appproto::Msg::Denied(appproto::Denied { ask }));
}

/// What appd answered since the last frame (FL2 (c)).
fn appd_answers(
    ui: &mut Ui<Home>,
    app: &mut Option<Running>,
    starts: &mut u64,
    sources: &Sources,
    dims: ([f32; 2], f32),
    d: &Appd,
) {
    for a in d.inbox.take() {
        match a {
            // Kept apart ([`Appd::keep`]): the home screen takes the list when no window is open.
            Answer::Listed(_) => {}
            Answer::Started { tile, result } => {
                let t0 = d.starting.take().map_or_else(lsys::monotonic_ns, |s| s.1);
                let wanted = ui.app.open == Some(tile) && app.is_none();
                match result {
                    Ok((pid, conn)) if wanted => {
                        adopt(
                            ui,
                            app,
                            starts,
                            sources,
                            dims,
                            Started { proc: Proc::Appd { pid, conn }, uid: 0, tile, t0 },
                        );
                    }
                    Ok((pid, conn)) => {
                        println!("app      pid {pid}: its window was closed while it started: stopped");
                        Proc::Appd { pid, conn }.stop(Some(d));
                    }
                    Err(e) => {
                        let name = ui.app.tiles.get(tile).map_or("?", |t| t.name.as_str());
                        println!("app      {name}: cannot start: {e}");
                        if ui.app.open == Some(tile) {
                            ui.with(|h| h.open = None);
                        }
                    }
                }
            }
            Answer::Stopped { pid, result } => {
                if let Err(e) = result {
                    println!("appd     stop {pid}: {e}");
                }
            }
            Answer::Files { app: n, ask, why, result } => {
                // An answer for an app that is gone is dropped.
                let Some(r) = app.as_mut().filter(|r| r.started == n) else { continue };
                match result {
                    Ok(files) => {
                        r.picking = Some((ask, files.clone()));
                        ui.with(|h| h.picker = Some(home::Picker { why, files }));
                    }
                    Err(e) => {
                        println!("app      {}: no picker: {e}", r.name);
                        r.waiting = false;
                        deny(r, ask);
                    }
                }
            }
            Answer::Picked { app: n, ask, result } => {
                // For an app that is gone the granted file is closed here, unused.
                let Some(r) = app.as_mut().filter(|r| r.started == n) else { continue };
                r.waiting = false;
                match result {
                    Ok(g) => {
                        println!("app      {}: granted {:?}", r.name, g.name);
                        let m = appproto::Msg::Granted(appproto::Granted { ask, file: g.file, name: g.name });
                        if let Err(e) = r.tell(&m) {
                            println!("app      {}: {e}", r.name);
                        }
                    }
                    Err(e) => {
                        println!("app      {}: not granted ({e})", r.name);
                        deny(r, ask);
                    }
                }
            }
        }
    }
}

/// Asks appd for the files of a new ask's picker, and for the file the user picked (D64: appd opens and logs it).
/// The answers come as events ([`appd_answers`]).
fn answer_asks(ui: &mut Ui<Home>, r: &mut Running, appd: Option<&Appd>) {
    // Only installed apps ask through appd; a dev `--app` program has nobody to grant it anything.
    let appd = appd.filter(|_| matches!(r.proc, Proc::Appd { .. }));
    if let Some((ask, why)) = r.asked.take() {
        match appd {
            // One ask at a time: an app that asks again while appd is asked or its picker is open is refused
            // (it cannot make the shell queue questions without bound).
            Some(d) if !r.waiting => {
                r.waiting = true;
                d.ask(Ask::Files { app: r.started, ask, why });
            }
            _ => deny(r, ask),
        }
    }
    let Some(choice) = ui.app.picked else { return };
    ui.with(|h| h.picked = None);
    let Some((ask, files)) = r.picking.take() else { return };
    let name = choice.and_then(|i| files.get(i)).map(|f| f.0.clone());
    match (name, appd) {
        (Some(name), Some(d)) => d.ask(Ask::Pick { app: r.started, ask, pid: r.proc.pid(), name }),
        _ => {
            println!("app      {}: not granted (cancelled)", r.name);
            r.waiting = false;
            deny(r, ask);
        }
    }
}

/// Name of the script's own uinput touchscreen (ours, so the input stack's `Added` event can be matched to it).
const SCRIPT_TOUCH: &str = "lumen-shell-script";

/// Where scripted touches go: a uinput touchscreen (the kernel path a real finger takes) or the host channel.
enum Finger {
    Uinput(input::uinput::VirtualTouch),
    Host(std::sync::mpsc::Sender<input::Event>),
}

impl Finger {
    fn uinput(size: (u32, u32)) -> Result<Finger, String> {
        let t = input::uinput::VirtualTouch::create(SCRIPT_TOUCH, size).map_err(|e| format!("uinput: {e}"))?;
        Ok(Finger::Uinput(t))
    }

    /// The finger at (x, y), or lifted (None).
    fn at(&mut self, p: Option<(f32, f32)>, first: bool) -> Result<(), String> {
        let err = |e: std::io::Error| format!("script: {e}");
        match self {
            Finger::Uinput(t) => match p {
                Some((x, y)) if first => t.down(0, x, y).map_err(err),
                Some((x, y)) => t.move_to(0, x, y).map_err(err),
                None => t.up(0, true).map_err(err),
            },
            Finger::Host(tx) => {
                let points = p.map(|(x, y)| input::Point { id: 1, x, y, pressure: 1.0 }).into_iter().collect();
                let e = input::Event::Touch { device: 0, time_ns: lsys::monotonic_ns(), points };
                tx.send(e).map_err(|_| "script: input gone".to_string())
            }
        }
    }

    fn tap(&mut self, p: (f32, f32)) -> Result<(), String> {
        self.at(Some(p), true)?;
        std::thread::sleep(Duration::from_millis(70));
        self.at(None, false)
    }

    /// A straight drag over `ms`, a sample every 8 ms (a 120 Hz panel), lifted at full speed.
    fn swipe(&mut self, from: (f32, f32), to: (f32, f32), ms: u32) -> Result<(), String> {
        self.at(Some(from), true)?;
        let n = (ms / 8).max(1);
        for i in 1..=n {
            std::thread::sleep(Duration::from_millis(8));
            let k = i as f32 / n as f32;
            self.at(Some((from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k)), false)?;
        }
        self.at(None, false)
    }
}

type NodeCentres = std::sync::Arc<std::sync::Mutex<HashMap<u32, (f32, f32)>>>;
/// How long the UI stays still before the sky moves again (ns): two frames, so the UI's last frames have left the
/// GPU (D74).
const QUIET: u64 = 33_000_000;

const SCRIPT_NODES: u32 = 32;
/// The script's name for the picker's first file in the node map.
const PICKER_FIRST: u32 = u32::MAX;

/// The middle of an open window's home bar (D122), in pixels: where a script taps to go home.
fn home_bar(size: (u32, u32), unit: f32) -> (f32, f32) {
    (size.0 as f32 * 0.5, size.1 as f32 - shell::home::HOME_BAR_HEIGHT * 0.5 * unit)
}

/// Plays the app script (with `hello`): open the app's tile, tap node 5 (Add one) three times, node 7 (Reset) once (not with `--keep`),
/// then close the window by tapping beside the app's UI.
fn play_app(
    ui: &Ui<Home>,
    mut finger: Finger,
    seen: Option<Receiver<()>>,
    tile: &str,
    nodes: NodeCentres,
    (keep, pick, watch): (bool, bool, bool),
    size: (u32, u32),
) -> Result<std::thread::JoinHandle<Result<(), String>>, String> {
    let home_bar = home_bar(size, ui.app.unit);
    let i = ui.app.tiles.iter().position(|t| t.name == tile).ok_or("no tile")?;
    let at = ui.rect(100 + i as u64).map(|r| (r.x + r.w * 0.5, r.y + r.h * 0.5)).ok_or("no tile view")?;
    let tile = tile.to_string();
    Ok(std::thread::spawn(move || -> Result<(), String> {
        if let Some(seen) = seen {
            seen.recv_timeout(Duration::from_secs(5))
                .map_err(|_| "script: input stack never opened its touchscreen")?;
        }
        let ms = Duration::from_millis;
        let node =
            |id: u32| nodes.lock().ok().and_then(|m| m.get(&id).copied()).ok_or(format!("script: no app node {id}"));
        println!("script   tap {tile}");
        finger.tap(at)?;
        std::thread::sleep(ms(2000));
        if watch {
            for _ in 0..3 {
                println!("script   tap the surface");
                finger.tap(node(3)?)?;
                std::thread::sleep(ms(800));
            }
            std::thread::sleep(ms(4000));
            println!("script   tap the home bar to close");
            finger.tap(home_bar)?;
            std::thread::sleep(ms(1500));
            return Ok(());
        }
        if pick {
            println!("script   tap Open a file");
            finger.tap(node(5)?)?;
            std::thread::sleep(ms(1500));
            println!("script   pick the first file");
            finger.tap(node(PICKER_FIRST)?)?;
            std::thread::sleep(ms(3000));
            println!("script   tap the home bar to close");
            finger.tap(home_bar)?;
            std::thread::sleep(ms(1500));
            return Ok(());
        }
        for _ in 0..3 {
            println!("script   tap Add one");
            finger.tap(node(5)?)?;
            std::thread::sleep(ms(600));
        }
        std::thread::sleep(ms(1500));
        if !keep {
            println!("script   tap Reset");
            finger.tap(node(7)?)?;
            std::thread::sleep(ms(1500));
        }
        println!("script   tap the home bar to close");
        finger.tap(home_bar)?;
        std::thread::sleep(ms(1500));
        Ok(())
    }))
}

/// Plays a script: open an app, close it, fling a tile.
fn play(
    ui: &Ui<Home>,
    mut finger: Finger,
    seen: Option<Receiver<()>>,
    size: (u32, u32),
) -> Result<std::thread::JoinHandle<Result<(), String>>, String> {
    let home_bar = home_bar(size, ui.app.unit);
    let centre = |key: u64| ui.rect(key).map(|r| (r.x + r.w * 0.5, r.y + r.h * 0.5)).ok_or(format!("no view {key}"));
    let mail = centre(100 + 6)?;
    let maps = centre(100 + 5)?;
    let unit = ui.unit;
    Ok(std::thread::spawn(move || -> Result<(), String> {
        // Touch only once the input stack has opened our touchscreen. The bound only turns a missing device into an
        // error instead of a hang; it is not a pacing delay.
        if let Some(seen) = seen {
            seen.recv_timeout(Duration::from_secs(5))
                .map_err(|_| "script: input stack never opened its touchscreen")?;
        }
        let ms = Duration::from_millis;
        println!("script   tap Mail");
        finger.tap(mail)?;
        std::thread::sleep(ms(1500));
        // Two flicks up the message list, the second while the first still glides; then let it come to rest.
        let (x, y0, y1) = (size.0 as f32 * 0.5, size.1 as f32 * 0.8, size.1 as f32 * 0.45);
        println!("script   fling list");
        finger.swipe((x, y0), (x, y1), 120)?;
        std::thread::sleep(ms(700));
        println!("script   fling list");
        finger.swipe((x, y0), (x, y1), 120)?;
        std::thread::sleep(ms(5000));
        println!("script   tap the home bar to close");
        finger.tap(home_bar)?;
        std::thread::sleep(ms(1500));
        println!("script   fling Maps");
        finger.swipe(maps, (maps.0 + 120.0 * unit, maps.1 + 40.0 * unit), 140)?;
        std::thread::sleep(ms(1500));
        Ok(())
    }))
}

#[cfg(test)]
mod tests {
    use super::stays_awake;

    #[test]
    fn a_phone_being_debugged_stays_awake_and_any_other_sleeps() {
        let state = |developer| pinproto::State { developer, ..Default::default() };
        // The phone that ships: asleep with its screen off, until its owner turns developer mode on.
        assert!(!stays_awake(false, false, None));
        assert!(!stays_awake(false, false, Some(&state(false))));
        assert!(stays_awake(false, false, Some(&state(true))));
        // A development build: awake, unless told to sleep as a phone in use does (sleep tests).
        assert!(stays_awake(true, false, None));
        assert!(!stays_awake(true, true, Some(&state(false))));
        assert!(stays_awake(true, true, Some(&state(true))));
    }
}
