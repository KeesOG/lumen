//! The Wi-Fi service (1d): runs for as long as the phone does, started by init as its own user (D38).
//!
//! At start: the chip on, the vendor's supplicant on its interface, the saved networks given to it. The supplicant
//! picks and joins one of them on its own and tells us (D76: hostap's events); we then take an address (DHCP),
//! the route and the DNS servers, renew the lease at half its time, and take the address away when the network is
//! gone. The state goes into [`wifiproto::STATUS`] at each change, for the shell's icon. Requests come on
//! [`wifiproto::CONTROL`] (root only: the bridge's `lum wifi`).
//!
//! One thread, one poll loop: a scan or a join that takes seconds waits as a pending answer, it does not block
//! the loop. Only DHCP runs inline (seconds at most, bounded by its own timeouts).
use std::io::{Read, Write};
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::{Duration, Instant};

use wifiproto::{Net, State, Status, unhex};

use crate::saved::Saved;
use crate::{dhcp, net, wireless, wpa};

/// The saved networks: on encrypted /data, in the directory init makes for the service (its own, 0700).
const SAVED: &str = "/data/lumen/wifid/networks";
/// Present while the owner has Wi-Fi turned off (D131): kept across restarts, as the owner left it.
const TURNED_OFF: &str = "/data/lumen/wifid/off";
/// A scan of every channel takes a few seconds; the supplicant tells when it is done.
const SCAN_TIME: Duration = Duration::from_secs(15);
/// Association, the WPA handshake (with the supplicant's own retries) and DHCP.
const JOIN_TIME: Duration = Duration::from_secs(45);
/// A client has this long to send its request line once connected.
const REQUEST_TIME: Duration = Duration::from_secs(1);
/// RFC 2131: a renewal that got no answer is tried again at half the time left, but not more often than this.
const MIN_RETRY: Duration = Duration::from_secs(60);
/// How many link and sleep events `wifid events` keeps (W2: what happened while the phone slept, read after it
/// woke: the kernel log holds only seconds of an idle phone).
const JOURNAL: usize = 64;

pub fn run() -> Result<(), String> {
    let listener = listen()?;
    let me = std::fs::metadata("/proc/self").map_err(|e| e.to_string())?.uid();
    let mut s = Service {
        listener,
        me,
        status: Status::default(),
        radio: None,
        saved: Saved::load(SAVED),
        pending: vec![],
        held: None,
        bssid: String::new(),
        asleep: false,
        journal: std::collections::VecDeque::new(),
        lease_timer: match lsys::event::Timer::across_sleep() {
            Ok((t, wakes)) => {
                let how = if wakes { "wakes the phone when due" } else { "kept at the next wake (no wake alarm here)" };
                println!("wifid: lease renewal across sleep: {how}");
                Some(t)
            }
            Err(e) => return Err(format!("lease timer: {e}")),
        },
    };
    s.publish();
    if Path::new(TURNED_OFF).exists() {
        println!("wifid: turned off by the owner");
        s.status.state = State::Disabled;
    } else {
        s.start();
    }
    s.publish();
    loop {
        s.turn()?;
    }
}

struct Service {
    listener: UnixListener,
    /// Our own uid: a client running as us may ask too.
    me: u32,
    status: Status,
    radio: Option<Radio>,
    saved: Saved,
    pending: Vec<Pending>,
    held: Option<Held>,
    /// The access point we are on (to read its signal from scans).
    bssid: String,
    /// The shell said the phone is going to sleep (W2): the radio passes on only what is for this phone.
    asleep: bool,
    /// Fires when the lease is due for renewal, sleep counted.
    lease_timer: Option<lsys::event::Timer>,
    /// The last link and sleep events, oldest first, each with its time since start, sleep counted. Never a
    /// network's name or an address in them.
    journal: std::collections::VecDeque<String>,
}

/// A request answered when something happens.
struct Pending {
    stream: UnixStream,
    wait: Wait,
    until: Instant,
}

enum Wait {
    Scan,
    Join(Vec<u8>),
}

/// The lease we hold and when to renew it. Times are since boot with sleep counted ([`lsys::boottime`]): the
/// server counts real seconds, asleep or not (W2).
struct Held {
    lease: dhcp::Lease,
    got: Duration,
    renew_at: Option<Duration>,
}

impl Held {
    fn new(lease: dhcp::Lease, now: Duration) -> Held {
        // 0 or all ones: no end (RFC 2132: 0xffffffff is "infinity").
        let renew_at = (lease.seconds != 0 && lease.seconds != u32::MAX)
            // Never sooner than a retry would be: a server that hands out a lease of seconds cannot keep this
            // daemon asking without pause.
            .then(|| now.saturating_add(Duration::from_secs(u64::from(lease.seconds / 2)).max(MIN_RETRY)));
        Held { lease, got: now, renew_at }
    }

    fn expires(&self) -> Option<Duration> {
        self.renew_at.map(|_| self.got.saturating_add(Duration::from_secs(u64::from(self.lease.seconds))))
    }
}

/// The chip on and the supplicant running on its interface.
struct Radio {
    ctrl: wpa::Ctrl,
    events: wpa::Ctrl,
    iface: String,
    index: u32,
    mac: [u8; 6],
}

impl Radio {
    fn start(saved: &mut Saved) -> Result<Radio, String> {
        let chip = wifihal::Chip::open()?.ok_or("this phone has no Wi-Fi HAL")?;
        if !chip.is_on()? {
            chip.power_on()?.map_err(|e| e.to_string())?;
        }
        let iface = wireless().into_iter().next().ok_or("the chip made no wireless interface")?;
        let sup = wifihal::Supplicant::start(Path::new(wifiproto::DIR))?.ok_or("this phone has no supplicant")?;
        let ctrl = wpa::Ctrl::open(&sup.control)?;
        let events = wpa::Ctrl::open(&sup.control)?;
        events.attach()?;
        // INTERFACES: the ones it runs on (INTERFACE_LIST is what the driver could offer).
        if !ctrl.request("INTERFACES")?.lines().any(|l| l == iface) {
            // ifname, configuration, driver, control socket, driver parameters, bridge.
            let add = format!("INTERFACE_ADD {iface}\t{}\tnl80211\t{}\t\t", sup.config.display(), sup.iface_control);
            ctrl.ok(&add)?;
        }
        let r = Radio { index: net::index(&iface)?, mac: net::mac(&iface)?, ctrl, events, iface };
        // The networks are ours to give: none but the saved ones.
        r.ok("REMOVE_NETWORK all")?;
        for e in &mut saved.list {
            match r.add(&e.name, e.password.as_deref()) {
                Ok(id) => e.id = Some(id),
                Err(err) => println!("wifid: saved network {}: {err}", String::from_utf8_lossy(&e.name)),
            }
        }
        Ok(r)
    }

    fn on(&self, cmd: &str) -> String {
        format!("IFNAME={} {cmd}", self.iface)
    }

    fn request(&self, cmd: &str) -> Result<String, String> {
        self.ctrl.request(&self.on(cmd))
    }

    fn ok(&self, cmd: &str) -> Result<(), String> {
        self.ctrl.ok(&self.on(cmd))
    }

    /// Gives the supplicant a network, enabled (it joins it when it sees it); its id.
    fn add(&self, name: &[u8], password: Option<&str>) -> Result<u32, String> {
        let settings = wpa::network(name, password)?;
        let id: u32 = self.request("ADD_NETWORK")?.trim().parse().map_err(|_| "ADD_NETWORK: no network id")?;
        for (k, v) in &settings {
            self.ok(&format!("SET_NETWORK {id} {k} {v}"))?;
        }
        self.ok(&format!("ENABLE_NETWORK {id}"))?;
        Ok(id)
    }

    /// `key=value` lines of a supplicant reply (STATUS, SIGNAL_POLL).
    fn values(&self, cmd: &str) -> Vec<(String, String)> {
        self.request(cmd)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }
}

fn value<'a>(v: &'a [(String, String)], key: &str) -> Option<&'a str> {
    v.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

impl Service {
    fn turn(&mut self) -> Result<(), String> {
        let next = self.pending.iter().map(|p| p.until).min();
        // The lease has its own timer, which counts sleep (and wakes the phone where it may).
        let renew_in = self.held.as_ref().and_then(|h| h.renew_at).map(|t| t.saturating_sub(lsys::boottime()));
        if let Some(t) = &self.lease_timer
            && let Err(e) = t.set(renew_in)
        {
            return Err(format!("lease timer: {e}"));
        }
        let timeout = next.map_or(-1, |t| {
            let ms = t.saturating_duration_since(Instant::now()).as_millis().saturating_add(1);
            i32::try_from(ms).unwrap_or(i32::MAX)
        });
        let mut fds = vec![lsys::PollFd { fd: self.listener.as_raw_fd(), events: lsys::POLLIN, revents: 0 }];
        if let Some(r) = &self.radio {
            fds.push(lsys::PollFd { fd: r.events.fd(), events: lsys::POLLIN, revents: 0 });
        }
        // Last, so the two above keep their places.
        if let Some(t) = &self.lease_timer {
            fds.push(lsys::PollFd { fd: t.as_raw_fd(), events: lsys::POLLIN, revents: 0 });
        }
        match lsys::poll(&mut fds, timeout) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => return Ok(()),
            Err(e) => return Err(format!("poll: {e}")),
        }
        if fds.first().is_some_and(|f| f.revents != 0) {
            self.accept();
        }
        if fds.get(1).is_some_and(|f| f.revents != 0) {
            let events = self.radio.as_ref().map(|r| r.events.pending_events()).unwrap_or_default();
            for e in events {
                self.event(&e);
            }
        }
        if let Some(t) = &self.lease_timer {
            t.fired();
        }
        self.expire(Instant::now());
        Ok(())
    }

    /// Writes the status file whole (a new file renamed over the old one: a reader sees one or the other).
    fn publish(&self) {
        let tmp = format!("{}.new", wifiproto::STATUS);
        let r = std::fs::write(&tmp, self.status.text())
            .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)))
            .and_then(|()| std::fs::rename(&tmp, wifiproto::STATUS));
        if let Err(e) = r {
            println!("wifid: {}: {e}", wifiproto::STATUS);
        }
    }

    fn set(&mut self, f: impl FnOnce(&mut Status)) {
        let before = self.status.clone();
        f(&mut self.status);
        if self.status.state != before.state {
            self.note(format!("{} → {}", before.state.word(), self.status.state.word()));
        }
        if self.status != before {
            self.publish();
        }
    }

    /// One event for the journal (and the kernel log): text without a name or an address.
    fn note(&mut self, what: String) {
        println!("wifid: {what}");
        if self.journal.len() >= JOURNAL {
            self.journal.pop_front();
        }
        let t = lsys::boottime();
        self.journal.push_back(format!("{}.{:01} {what}", t.as_secs(), t.subsec_millis() / 100));
    }

    // ---- requests ----

    fn accept(&mut self) {
        while let Ok((stream, _)) = self.listener.accept() {
            let who = lsys::peer_cred(stream.as_raw_fd()).map(|c| c.uid);
            if !matches!(who, Ok(uid) if uid == 0 || uid == self.me || uid == lsys::ids::SHELL) {
                continue;
            }
            match read_request(&stream) {
                Some(line) => self.request(stream, &line),
                None => answer(stream, Err("no request".into())),
            }
        }
    }

    fn request(&mut self, stream: UnixStream, line: &str) {
        let w: Vec<&str> = line.split(' ').collect();
        match w.as_slice() {
            ["status"] => answer(stream, Ok(self.status.text())),
            ["events"] => answer(stream, Ok(self.journal.iter().map(|l| format!("{l}\n")).collect())),
            // The shell, before the phone sleeps and after it woke for good (W2, D120).
            ["asleep"] => answer(stream, self.sleep_filter(true)),
            ["awake"] => {
                let r = self.sleep_filter(false);
                answer(stream, r)
            }
            // The owner's switch (D131).
            ["off"] => {
                let r = self.turn_off();
                answer(stream, r.map(|()| String::new()));
            }
            ["on"] => {
                let r = self.turn_on();
                answer(stream, r.map(|()| String::new()));
            }
            ["scan"] => self.scan(stream),
            ["join", name, rest @ ..] if rest.len() <= 1 => {
                let name = unhex(name);
                let pass = rest.first().map(|p| unhex(p).and_then(|p| String::from_utf8(p).ok()));
                match (name, pass) {
                    (Some(n), None) => self.join(stream, &n, None),
                    (Some(n), Some(Some(p))) => self.join(stream, &n, Some(&p)),
                    _ => answer(stream, Err("join: name and password in hex".into())),
                }
            }
            // A saved network, joined again now (a tap in the shell's list).
            ["connect", name] => match unhex(name).and_then(|n| self.saved.get(&n).cloned()) {
                Some(e) => self.join(stream, &e.name, e.password.as_deref()),
                None => answer(stream, Err("not a saved network".into())),
            },
            ["forget", name] => match unhex(name) {
                Some(n) => {
                    let r = self.forget(&n);
                    answer(stream, r.map(|()| String::new()));
                }
                None => answer(stream, Err("forget: name in hex".into())),
            },
            _ => answer(stream, Err("unknown request".into())),
        }
    }

    /// Powers the chip, starts the supplicant on it and gives it the saved networks; the status says how it went.
    fn start(&mut self) {
        match Radio::start(&mut self.saved) {
            Ok(r) => {
                println!("wifid: on {}, {} saved networks", r.iface, self.saved.list.len());
                self.radio = Some(r);
                self.set(|s| s.state = State::Searching);
            }
            Err(e) => {
                println!("wifid: no Wi-Fi: {e}");
                self.set(|s| s.state = State::Off);
            }
        }
    }

    /// The owner turns Wi-Fi off (D131), as Android does: off the network, the supplicant ended, the chip stopped
    /// through the HAL. Kept so across restarts. Every step is tried; the first failure is the answer.
    fn turn_off(&mut self) -> Result<(), String> {
        std::fs::write(TURNED_OFF, b"").map_err(|e| format!("{TURNED_OFF}: {e}"))?;
        self.answer_all(|_| true, &Err("Wi-Fi was turned off".into()));
        self.drop_address();
        self.bssid.clear();
        let mut first: Result<(), String> = Ok(());
        let mut keep = |r: Result<(), String>| {
            if let Err(e) = r {
                println!("wifid: turning off: {e}");
                if first.is_ok() {
                    first = Err(e);
                }
            }
        };
        if let Some(r) = self.radio.take() {
            keep(r.ok("DISCONNECT"));
            keep(r.ctrl.ok(&format!("INTERFACE_REMOVE {}", r.iface)));
            // The supplicant ends on it; it may close the socket before its "OK", so no answer is no failure.
            let _ = r.ctrl.request("TERMINATE");
        }
        for e in &mut self.saved.list {
            e.id = None;
        }
        match wifihal::Chip::open() {
            Ok(Some(chip)) => keep(chip.power_off().and_then(|r| r.map_err(|e| e.to_string()))),
            Ok(None) => {}
            Err(e) => keep(Err(e)),
        }
        self.set(|s| *s = Status { state: State::Disabled, ..Status::default() });
        first
    }

    /// The owner turns Wi-Fi on again (D131).
    fn turn_on(&mut self) -> Result<(), String> {
        match std::fs::remove_file(TURNED_OFF) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{TURNED_OFF}: {e}")),
        }
        if self.radio.is_none() {
            self.start();
        }
        if self.radio.is_some() { Ok(()) } else { Err("the Wi-Fi chip did not start".into()) }
    }

    /// Tells the radio that the phone sleeps or is awake; the reply says what the radio made of it.
    fn sleep_filter(&mut self, asleep: bool) -> Result<String, String> {
        let changed = self.asleep != asleep;
        self.asleep = asleep;
        let Some(r) = &self.radio else { return Ok("Wi-Fi is off\n".into()) };
        let said = r.request(wifihal::sleep_filter(asleep))?;
        let said = said.trim_end();
        // The driver's answer in a word, for the log and the caller (it holds no name or address, but is the
        // maker's text: only its first word is kept).
        let word: String = said
            .split([' ', '\n'])
            .next()
            .unwrap_or_default()
            .chars()
            .filter(char::is_ascii_graphic)
            .take(24)
            .collect();
        let how = match word.as_str() {
            "OK" | "" => "taken",
            "FAIL" | "UNKNOWN" => "not known to this radio",
            _ => "answered",
        };
        if changed {
            self.note(format!("sleep filter {}: {how} ({word})", if asleep { "on" } else { "off" }));
        }
        Ok(format!("{how}\n"))
    }

    fn scan(&mut self, stream: UnixStream) {
        let Some(r) = &self.radio else { return answer(stream, Err("Wi-Fi is off".into())) };
        // FAIL-BUSY: a scan is running already (the supplicant looking for a saved network); its results come.
        match r.request("SCAN").map(|s| s.trim_end().to_string()).as_deref() {
            Ok("OK" | "FAIL-BUSY") => {
                self.pending.push(Pending { stream, wait: Wait::Scan, until: Instant::now() + SCAN_TIME });
            }
            Ok(other) => answer(stream, Err(format!("scan: {other}"))),
            Err(e) => answer(stream, Err(e.clone())),
        }
    }

    fn join(&mut self, stream: UnixStream, name: &[u8], password: Option<&str>) {
        let r = (|| {
            wpa::network(name, password)?; // checked before anything changes
            let radio = self.radio.as_ref().ok_or("Wi-Fi is off")?;
            if let Some(id) = self.saved.put(name, password).and_then(|old| old.id) {
                radio.ok(&format!("REMOVE_NETWORK {id}"))?;
            }
            let id = radio.add(name, password)?;
            if let Some(e) = self.saved.list.last_mut() {
                e.id = Some(id);
            }
            self.saved.store()?;
            // Only this one until it is joined (or fails); the others are enabled again then.
            radio.ok(&format!("SELECT_NETWORK {id}"))
        })();
        match r {
            Ok(()) => {
                self.set(|s| {
                    s.state = State::Joining;
                    s.network = name.to_vec();
                });
                let until = Instant::now() + JOIN_TIME;
                self.pending.push(Pending { stream, wait: Wait::Join(name.to_vec()), until });
            }
            Err(e) => answer(stream, Err(e)),
        }
    }

    fn forget(&mut self, name: &[u8]) -> Result<(), String> {
        let e = self.saved.remove(name).ok_or("not a saved network")?;
        self.saved.store()?;
        if let (Some(id), Some(r)) = (e.id, &self.radio) {
            r.ok(&format!("REMOVE_NETWORK {id}"))?; // the supplicant leaves it if it was on it
        }
        Ok(())
    }

    // ---- the supplicant's events ----

    fn event(&mut self, e: &wpa::Event) {
        let Some(iface) = self.radio.as_ref().map(|r| r.iface.clone()) else { return };
        if e.iface.as_deref() != Some(iface.as_str()) {
            return;
        }
        let t = e.text.as_str();
        if t.starts_with("CTRL-EVENT-SCAN-RESULTS") {
            self.scanned();
        } else if t.starts_with("CTRL-EVENT-SCAN-FAILED") {
            self.answer_all(|w| matches!(w, Wait::Scan), &Err(format!("scan: {t}")));
        } else if t.starts_with("CTRL-EVENT-CONNECTED") {
            // Said again for the link whose lease we hold (a re-authentication, or an answer to our own
            // commands): nothing changed, and asking the supplicant anything here would bring it again.
            if !still_on(self.held.is_some(), &self.bssid, wpa::connected_to(t).unwrap_or_default()) {
                self.connected();
            }
        } else if t.starts_with("CTRL-EVENT-DISCONNECTED") {
            // Why, for the log (W2: what ends a link around a sleep), without a name or an address.
            self.note(format!("link lost: {}", wpa::left_why(t)));
            self.disconnected();
        } else if t.starts_with("CTRL-EVENT-SSID-TEMP-DISABLED") && t.contains("reason=WRONG_KEY") {
            self.wrong_key(t);
        }
    }

    fn scanned(&mut self) {
        let Some(r) = &self.radio else { return };
        let seen = wpa::scan_results(&r.request("SCAN_RESULTS").unwrap_or_default());
        let here = seen.iter().find(|s| s.bssid == self.bssid).map(|s| s.dbm);
        let mut nets: Vec<Net> = vec![];
        for s in seen.iter().filter(|s| !s.ssid.is_empty()) {
            let secure = ["WPA", "RSN", "WEP", "SAE", "PSK", "EAP"].iter().any(|k| s.flags.contains(k));
            match nets.iter_mut().find(|n| n.name == s.ssid) {
                Some(n) if n.dbm >= s.dbm => {}
                Some(n) => (n.dbm, n.mhz) = (s.dbm, s.mhz),
                None => nets.push(Net {
                    dbm: s.dbm,
                    mhz: s.mhz,
                    secure,
                    saved: self.saved.get(&s.ssid).is_some(),
                    name: s.ssid.clone(),
                }),
            }
        }
        nets.sort_by_key(|n| std::cmp::Reverse(n.dbm));
        let body: String = nets.iter().map(|n| n.line() + "\n").collect();
        self.answer_all(|w| matches!(w, Wait::Scan), &Ok(body));
        if self.status.state == State::Online && here.is_some() {
            self.set(|s| s.dbm = here);
        }
    }

    fn connected(&mut self) {
        let Some(r) = &self.radio else { return };
        let st = r.values("STATUS");
        let name = value(&st, "ssid").map(wpa::unescape).unwrap_or_default();
        let bssid = value(&st, "bssid").unwrap_or_default().to_string();
        let dbm = value(&r.values("SIGNAL_POLL"), "RSSI").and_then(|v| v.parse().ok());
        let (iface, index, mac) = (r.iface.clone(), r.index, r.mac);
        if self.pending.iter().any(|p| matches!(&p.wait, Wait::Join(n) if *n == name)) {
            // SELECT_NETWORK disabled the others: they may be joined again later. (On a link that is up the
            // supplicant answers this with another CONNECTED: only after a join.)
            let _ = r.ok("ENABLE_NETWORK all");
        }
        self.bssid = bssid;
        self.set(|s| {
            s.state = State::Joining;
            s.network = name.clone();
            s.dbm = dbm;
        });
        let got = dhcp::lease(&iface, mac).and_then(|l| self.take(index, l));
        let result = match got {
            Ok(a) => {
                println!("wifid: on {} ({a})", String::from_utf8_lossy(&name));
                Ok(format!("{a}\n"))
            }
            Err(e) => {
                println!("wifid: joined {}, no address: {e}", String::from_utf8_lossy(&name));
                Err(format!("joined, but no address: {e}"))
            }
        };
        self.answer_all(|w| matches!(w, Wait::Join(n) if *n == name), &result);
    }

    /// Puts a lease on the interface (address, route, DNS servers); `address/prefix`.
    fn take(&mut self, index: u32, lease: dhcp::Lease) -> Result<String, String> {
        if let Some(old) =
            self.held.take().filter(|h| h.lease.address != lease.address || h.lease.prefix != lease.prefix)
        {
            let _ = net::remove_address(index, old.lease.address, old.lease.prefix);
        }
        net::add_address(index, lease.address, lease.prefix)?;
        if let Some(gw) = lease.router {
            net::default_route(index, gw)?;
        }
        write_dns(&lease.dns);
        let a = format!("{}/{}", lease.address, lease.prefix);
        let at = a.clone();
        self.held = Some(Held::new(lease, lsys::boottime()));
        self.set(|s| {
            s.state = State::Online;
            s.address = Some(at);
        });
        Ok(a)
    }

    fn drop_address(&mut self) {
        if let (Some(h), Some(r)) = (self.held.take(), &self.radio)
            && let Err(e) = net::remove_address(r.index, h.lease.address, h.lease.prefix)
        {
            println!("wifid: {e}");
        }
        let _ = std::fs::remove_file(wifiproto::DNS);
    }

    fn disconnected(&mut self) {
        self.drop_address();
        self.bssid.clear();
        let joining = self.pending.iter().any(|p| matches!(p.wait, Wait::Join(_)));
        self.set(|s| {
            s.state = if joining { State::Joining } else { State::Searching };
            if !joining {
                s.network.clear();
            }
            s.dbm = None;
            s.address = None;
        });
    }

    /// `CTRL-EVENT-SSID-TEMP-DISABLED id=0 ssid="…" auth_failures=1 duration=10 reason=WRONG_KEY`: a network being
    /// joined now is forgotten (a typo); a saved one is kept (the supplicant tries again later).
    fn wrong_key(&mut self, t: &str) {
        let id = t.split(' ').find_map(|w| w.strip_prefix("id=")).and_then(|v| v.parse::<u32>().ok());
        let Some(name) = id.and_then(|id| self.saved.by_id(id)).map(|e| e.name.clone()) else { return };
        if !self.pending.iter().any(|p| matches!(&p.wait, Wait::Join(n) if *n == name)) {
            println!("wifid: {}: the password was refused", String::from_utf8_lossy(&name));
            return;
        }
        if let Err(e) = self.forget(&name) {
            println!("wifid: {e}");
        }
        if let Some(r) = &self.radio {
            let _ = r.ok("ENABLE_NETWORK all");
        }
        self.answer_all(|w| matches!(w, Wait::Join(n) if *n == name), &Err("wrong password".into()));
        self.set(|s| {
            s.state = State::Searching;
            s.network.clear();
        });
    }

    // ---- time ----

    fn expire(&mut self, now: Instant) {
        let (done, keep): (Vec<Pending>, Vec<Pending>) =
            std::mem::take(&mut self.pending).into_iter().partition(|p| p.until <= now);
        self.pending = keep;
        for p in done {
            let why = match p.wait {
                Wait::Scan => "the scan did not finish",
                Wait::Join(_) => {
                    if let Some(r) = &self.radio {
                        let _ = r.ok("ENABLE_NETWORK all");
                    }
                    "the network was not found or did not answer"
                }
            };
            answer(p.stream, Err(why.into()));
        }
        let now = lsys::boottime();
        if self.held.as_ref().and_then(|h| h.renew_at).is_some_and(|t| t <= now) {
            self.renew(now);
        }
    }

    /// RFC 2131 renewal: an answer extends the lease; a refusal or the end of the lease takes the address away and
    /// asks for a new one; no answer tries again at half the time left.
    fn renew(&mut self, now: Duration) {
        let (Some(h), Some(r)) = (&self.held, &self.radio) else { return };
        let (iface, index, mac, address, expires) = (r.iface.clone(), r.index, r.mac, h.lease.address, h.expires());
        let fresh = match dhcp::renew(&iface, mac, address) {
            Ok(Some(l)) => return self.renewed(index, l),
            Ok(None) => true,
            Err(_) if expires.is_some_and(|e| e <= now) => true,
            Err(e) => {
                let left = expires.map_or(MIN_RETRY, |x| x.saturating_sub(now) / 2).max(MIN_RETRY);
                self.note(format!("lease renewal: {e}; again in {} s", left.as_secs()));
                if let Some(h) = &mut self.held {
                    h.renew_at = Some(now.saturating_add(left));
                }
                false
            }
        };
        if fresh {
            self.drop_address();
            self.set(|s| {
                s.state = State::Joining;
                s.address = None;
            });
            if let Err(e) = dhcp::lease(&iface, mac).and_then(|l| self.take(index, l)) {
                self.note(format!("no address: {e}"));
            }
        }
    }

    fn renewed(&mut self, index: u32, lease: dhcp::Lease) {
        match self.take(index, lease) {
            Ok(_) => self.note("lease renewed".into()),
            Err(e) => self.note(format!("renewed lease: {e}")),
        }
    }

    fn answer_all(&mut self, which: impl Fn(&Wait) -> bool, r: &Result<String, String>) {
        let (now, keep): (Vec<Pending>, Vec<Pending>) =
            std::mem::take(&mut self.pending).into_iter().partition(|p| which(&p.wait));
        self.pending = keep;
        for p in now {
            answer(p.stream, r.clone());
        }
    }
}

/// The control socket, ours alone (root reaches it anyway).
/// A CONNECTED for the access point whose lease we hold changes nothing; a new one, or none named, is a join.
fn still_on(held: bool, was: &str, now: &str) -> bool {
    held && !now.is_empty() && was == now
}

fn listen() -> Result<UnixListener, String> {
    let at = |e: std::io::Error| format!("{}: {e}", wifiproto::CONTROL);
    let _ = std::fs::remove_file(wifiproto::CONTROL);
    let l = UnixListener::bind(wifiproto::CONTROL).map_err(at)?;
    // Anyone may connect; `accept` answers only root, us and the shell (D83) by the uid the kernel gives.
    std::fs::set_permissions(wifiproto::CONTROL, std::fs::Permissions::from_mode(0o666)).map_err(at)?;
    l.set_nonblocking(true).map_err(at)?;
    Ok(l)
}

/// One request line (bounded, within [`REQUEST_TIME`]); None for anything else.
fn read_request(mut s: &UnixStream) -> Option<String> {
    s.set_nonblocking(false).ok()?;
    s.set_read_timeout(Some(REQUEST_TIME)).ok()?;
    let mut buf = vec![0u8; wifiproto::MAX_REQUEST];
    let mut n = 0usize;
    while !buf.get(..n)?.contains(&b'\n') {
        let got = s.read(buf.get_mut(n..)?).ok()?;
        if got == 0 {
            break;
        }
        n = n.checked_add(got)?;
    }
    let text = std::str::from_utf8(buf.get(..n)?).ok()?;
    text.lines().next().map(String::from)
}

fn answer(mut s: UnixStream, r: Result<String, String>) {
    let _ = s.set_write_timeout(Some(REQUEST_TIME));
    let text = match r {
        Ok(body) => format!("ok\n{body}"),
        Err(e) => format!("error {}\n", e.replace('\n', " ")),
    };
    let _ = s.write_all(text.as_bytes());
}

fn write_dns(servers: &[Ipv4Addr]) {
    let text: String = servers.iter().map(|d| format!("{d}\n")).collect();
    let tmp = format!("{}.new", wifiproto::DNS);
    let r = std::fs::write(&tmp, text)
        .and_then(|()| std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644)))
        .and_then(|()| std::fs::rename(&tmp, wifiproto::DNS));
    if let Err(e) = r {
        println!("wifid: {}: {e}", wifiproto::DNS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connected_again() {
        let ap = "02:00:00:00:00:01";
        assert!(still_on(true, ap, ap), "the same access point with a lease: keep it");
        assert!(!still_on(false, ap, ap), "no lease yet: ask DHCP");
        assert!(!still_on(true, ap, "02:00:00:00:00:02"), "another access point: ask DHCP");
        assert!(!still_on(true, "", ""), "no access point named");
    }

    #[test]
    fn lease_times() {
        let l = |s| dhcp::Lease {
            address: Ipv4Addr::new(10, 0, 0, 2),
            prefix: 24,
            router: None,
            dns: vec![],
            server: Ipv4Addr::new(10, 0, 0, 1),
            seconds: s,
        };
        // A phone that slept: the clock is far past what `Instant` would say; times are plain sums on it.
        let now = Duration::from_secs(86_400);
        let h = Held::new(l(3600), now);
        assert_eq!(h.renew_at, Some(now + Duration::from_secs(1800)));
        assert_eq!(h.expires(), Some(now + Duration::from_secs(3600)));
        for forever in [0, u32::MAX] {
            let h = Held::new(l(forever), now);
            assert_eq!((h.renew_at, h.expires()), (None, None));
        }
    }

    #[test]
    fn supplicant_values() {
        let v = vec![("ssid".to_string(), "a=b".to_string()), ("RSSI".to_string(), "-60".to_string())];
        assert_eq!(value(&v, "ssid"), Some("a=b"));
        assert_eq!(value(&v, "x"), None);
    }
}
