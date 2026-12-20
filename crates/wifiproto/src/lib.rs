//! What Lumen's Wi-Fi service (`wifid`, W1, D76) tells the rest of Lumen.
//!
//! - Its **status file** ([`STATUS`]): the shell's Wi-Fi icon reads it whenever it changes (the service replaces it
//!   whole, so a reader never sees half of one). Lines `key value`; unknown keys are skipped, so it can grow.
//! - Its **control socket** ([`CONTROL`]): one request line, one reply, then the connection ends. Root and the
//!   shell's uid only (D83): the bridge's `lum wifi` and the shell's network list.
//!
//! Requests: `status`, `scan`, `join <name> [<password>]`, `connect <name>` (a saved one), `forget <name>`, names
//! and passwords in hex (any bytes, no spaces to quote); `asleep` and `awake` (W2, D120): the shell says so before
//! the phone sleeps and after it woke for good, and the radio passes on only this phone's packets in between;
//! `off` and `on` (D131): the owner turns Wi-Fi off (the chip powered down, kept so across restarts) or on. A reply's first line is `ok` or `error <why>`; a scan adds one `net` line per network.
//! Both sides read what the other wrote as foreign bytes: checked parsing, never a panic.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// The service's own directory (its sockets, its status).
pub const DIR: &str = "/dev/lumen/wifid";
pub const CONTROL: &str = "/dev/lumen/wifid/control";
pub const STATUS: &str = "/dev/lumen/wifid/status";
/// The DNS servers of the network Lumen is on, one per line, for Lumen's resolver; absent when on none.
pub const DNS: &str = "/dev/lumen/wifid/dns";
/// The longest request line (a 32-byte name and a 63-character password in hex fit with room to spare).
pub const MAX_REQUEST: usize = 512;
/// The longest reply read (a scan of a crowded place).
pub const MAX_REPLY: u64 = 64 * 1024;
/// A join waits for the access point, the handshake and DHCP; a scan for every channel.
pub const ANSWER_TIME: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum State {
    /// No Wi-Fi: no chip, or it failed to start.
    #[default]
    Off,
    /// Turned off by the owner (D131): the chip is powered down until they turn it on.
    Disabled,
    /// On, looking for a saved network.
    Searching,
    /// Joining a network or asking it for an address.
    Joining,
    /// On a network with an address.
    Online,
}

impl State {
    pub fn word(self) -> &'static str {
        match self {
            State::Off => "off",
            State::Disabled => "disabled",
            State::Searching => "searching",
            State::Joining => "joining",
            State::Online => "online",
        }
    }

    fn parse(w: &str) -> Option<State> {
        [State::Off, State::Disabled, State::Searching, State::Joining, State::Online]
            .into_iter()
            .find(|s| s.word() == w)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Status {
    pub state: State,
    /// The network's name (bytes: a name need not be UTF-8); empty when on none.
    pub network: Vec<u8>,
    /// Signal strength, when on a network.
    pub dbm: Option<i32>,
    /// `address/prefix`, when it has one.
    pub address: Option<String>,
}

impl Status {
    pub fn text(&self) -> String {
        let mut t = format!("state {}\n", self.state.word());
        if !self.network.is_empty() {
            t += &format!("network {}\n", hex(&self.network));
        }
        if let Some(d) = self.dbm {
            t += &format!("dbm {d}\n");
        }
        if let Some(a) = &self.address {
            t += &format!("address {a}\n");
        }
        t
    }

    /// None when there is no `state` line: not a status file.
    pub fn parse(text: &str) -> Option<Status> {
        let mut s = Status::default();
        let mut state = None;
        for l in text.lines() {
            let Some((k, v)) = l.split_once(' ') else { continue };
            match k {
                "state" => state = State::parse(v),
                "network" => s.network = unhex(v).unwrap_or_default(),
                "dbm" => s.dbm = v.parse().ok(),
                "address" if v.len() <= 18 && v.bytes().all(|b| b.is_ascii_digit() || b == b'.' || b == b'/') => {
                    s.address = Some(v.to_string());
                }
                _ => {}
            }
        }
        s.state = state?;
        Some(s)
    }

    /// The service's status now; None while it has written none (not started, or no Wi-Fi in this image).
    pub fn read() -> Option<Status> {
        Status::parse(&std::fs::read_to_string(STATUS).ok()?)
    }

    /// Signal bars, 0 to 3, for an icon.
    pub fn bars(&self) -> u8 {
        match self.dbm {
            _ if self.state != State::Online => 0,
            Some(d) if d >= -60 => 3,
            Some(d) if d >= -70 => 2,
            _ => 1,
        }
    }
}

/// A network one scan saw, as the service reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Net {
    pub dbm: i32,
    pub mhz: u32,
    /// Asks for a password.
    pub secure: bool,
    /// A saved network (joined before, joined again on its own).
    pub saved: bool,
    pub name: Vec<u8>,
}

impl Net {
    pub fn line(&self) -> String {
        format!("net {} {} {} {} {}", self.dbm, self.mhz, u8::from(self.secure), u8::from(self.saved), hex(&self.name))
    }

    pub fn parse(l: &str) -> Option<Net> {
        let mut w = l.strip_prefix("net ")?.split(' ');
        let n = Net {
            dbm: w.next()?.parse().ok()?,
            mhz: w.next()?.parse().ok()?,
            secure: flag(w.next()?)?,
            saved: flag(w.next()?)?,
            name: unhex(w.next()?)?,
        };
        w.next().is_none().then_some(n)
    }
}

fn flag(w: &str) -> Option<bool> {
    match w {
        "0" => Some(false),
        "1" => Some(true),
        _ => None,
    }
}

/// Sends one request to the service and returns its reply after `ok` (Err: the `error` text, or why it could not
/// be asked).
pub fn ask(request: &str) -> Result<String, String> {
    if request.len() >= MAX_REQUEST || request.contains('\n') {
        return Err("request too long".into());
    }
    let mut s = UnixStream::connect(CONTROL).map_err(|e| format!("Wi-Fi service ({CONTROL}): {e}"))?;
    s.set_read_timeout(Some(ANSWER_TIME)).map_err(|e| e.to_string())?;
    s.write_all(format!("{request}\n").as_bytes()).map_err(|e| e.to_string())?;
    s.shutdown(std::net::Shutdown::Write).map_err(|e| e.to_string())?;
    let mut reply = Vec::new();
    s.take(MAX_REPLY).read_to_end(&mut reply).map_err(|e| format!("Wi-Fi service: {e}"))?;
    answer(&reply)
}

/// Sends one request without waiting for the answer (the shell's frame loop, AUDIT FL3): the question's fd is
/// watched, and what [`lsys::question::Question::read`] gives in the end goes to [`answer`].
pub fn begin(request: &str) -> Result<lsys::question::Question, String> {
    if request.len() >= MAX_REQUEST || request.contains('\n') {
        return Err("request too long".into());
    }
    lsys::question::Question::ask(CONTROL, format!("{request}\n").as_bytes(), MAX_REPLY as usize)
        .map_err(|e| format!("Wi-Fi service ({CONTROL}): {e}"))
}

/// What a whole reply says: the text after `ok`, or the `error` text.
pub fn answer(reply: &[u8]) -> Result<String, String> {
    let reply = String::from_utf8_lossy(reply);
    let (first, rest) = reply.split_once('\n').unwrap_or((&reply, ""));
    match first {
        "ok" => Ok(rest.to_string()),
        f => Err(f.strip_prefix("error ").unwrap_or("no answer from the Wi-Fi service").to_string()),
    }
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// Even-length lowercase or uppercase hex to bytes; None for anything else.
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    // Digits only: `from_str_radix` would take a sign too.
    if !s.len().is_multiple_of(2) || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i.checked_add(2)?)?, 16).ok()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trip() {
        let s = Status {
            state: State::Online,
            network: b"caf\xe9 \"x\"".to_vec(),
            dbm: Some(-61),
            address: Some("192.168.1.5/24".into()),
        };
        assert_eq!(Status::parse(&s.text()), Some(s.clone()));
        assert_eq!(s.bars(), 2);
        let off = Status::default();
        assert_eq!(Status::parse(&off.text()), Some(off));
        let disabled = Status { state: State::Disabled, ..Status::default() };
        assert_eq!(Status::parse(&disabled.text()), Some(disabled));
    }

    #[test]
    fn broken_status() {
        assert_eq!(Status::parse(""), None);
        assert_eq!(Status::parse("state maybe\n"), None);
        assert_eq!(Status::parse("network 41\n"), None, "no state");
        let s = Status::parse("state online\nnetwork 4\ndbm x\naddress ../../etc\nmore\nzzz 1\n").unwrap();
        assert_eq!((s.network.len(), s.dbm, s.address.clone()), (0, None, None));
        assert_eq!(s.bars(), 1);
    }

    #[test]
    fn net_lines() {
        let n = Net { dbm: -59, mhz: 2462, secure: true, saved: false, name: b"home".to_vec() };
        assert_eq!(Net::parse(&n.line()), Some(n));
        for l in [
            "",
            "net",
            "net -59 2462 1 0",
            "net -59 2462 2 0 41",
            "net x 1 1 1 41",
            "net 1 1 1 1 4g",
            "net 1 1 1 1 41 x",
        ] {
            assert_eq!(Net::parse(l), None, "{l}");
        }
    }

    #[test]
    fn hex_both_ways() {
        assert_eq!(unhex(&hex(&[0, 255, 16])), Some(vec![0, 255, 16]));
        assert_eq!(unhex("ABcd"), Some(vec![0xab, 0xcd]));
        for s in ["a", "zz", "é0", "+1"] {
            assert_eq!(unhex(s), None, "{s}");
        }
    }
}
