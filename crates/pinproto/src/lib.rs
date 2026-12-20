//! How the shell asks lumen-init about the PIN after boot (D84 lock screen, D87 Settings).
//!
//! The shell draws the PIN pad; init alone checks the PIN, with the boot guard and its wrong-PIN count (D61), and
//! changes it (D69). Only the shell's uid may connect. One request line, one reply, then the connection ends.
//!
//! Requests: `check <digits>`, `change <digits> <digits>` (current, new), `developer <digits>` (turn developer mode
//! on for this boot, D62), `state` (whether the phone has a PIN, developer mode's state and the computers asking or
//! allowed), `allow <hex>` (a computer's key fingerprint), `forget` (every allowed computer), `lock` (the screen
//! went off: the phone is locked until a right `check`; answered like `state`), `health` (the phone's health
//! report, D111: which protections it has, the system's numbers; lines of the `health` crate).
//! Whether the phone is locked is init's to know, not the shell's (a shell that ends and starts again asks; while
//! locked init answers only `check`, `state` and `lock`).
//! Replies: `ok` (and for `state` lines `pin on|off`, `locked on|off`, `developer on|off`, `asking <hex>`,
//! `allowed <hex>`),
//! `wrong <wrong PINs since the last right one> <the count that erases> <seconds to wait>`, `wait <seconds>`,
//! `erased` (the last allowed wrong PIN erased the key: the phone restarts and starts over), `error <why>`.
//! Both sides read what the other wrote as foreign bytes: checked parsing, never a panic.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

pub const SOCKET: &str = "/dev/socket/lumen-pin";
/// The longest request line (two PINs of [`MAX_PIN`] digits and the word fit).
pub const MAX_REQUEST: usize = 128;
pub const MAX_REPLY: u64 = 16 * 1024;
/// Longest PIN taken (as the boot screen's).
pub const MAX_PIN: usize = 32;
/// Shortest PIN taken for a new one.
pub const MIN_PIN: usize = 4;
/// A check runs the chip chain (about 1.7 s on the reference phone) and writes the header twice; a change twice that.
pub const ANSWER_TIME: Duration = Duration::from_secs(30);

/// A request. PINs are digits as ASCII; the request wipes them when dropped.
#[derive(PartialEq, Eq)]
pub enum Request {
    Check(Vec<u8>),
    Change(Vec<u8>, Vec<u8>),
    Developer(Vec<u8>),
    State,
    Allow(String),
    Forget,
    Lock,
    /// The first-start screens were shown to the end (D106): they are not shown again.
    Welcomed,
    /// The phone's health report (D111): answered with the `health` crate's lines, never while locked.
    Health,
}

impl Drop for Request {
    fn drop(&mut self) {
        match self {
            Request::Check(p) | Request::Developer(p) => lsys::wipe(p),
            Request::Change(a, b) => {
                lsys::wipe(a);
                lsys::wipe(b);
            }
            _ => {}
        }
    }
}

/// Never shows a PIN.
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Request::Check(_) => write!(f, "Check(…)"),
            Request::Change(..) => write!(f, "Change(…)"),
            Request::Developer(_) => write!(f, "Developer(…)"),
            Request::State => write!(f, "State"),
            Request::Allow(h) => write!(f, "Allow({h})"),
            Request::Forget => write!(f, "Forget"),
            Request::Lock => write!(f, "Lock"),
            Request::Welcomed => write!(f, "Welcomed"),
            Request::Health => write!(f, "Health"),
        }
    }
}

fn pin(s: &str) -> Option<Vec<u8>> {
    (!s.is_empty() && s.len() <= MAX_PIN && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.as_bytes().to_vec())
}

/// A computer's key fingerprint: 64 lower-case hex digits (as `lum key` derives it).
pub fn is_fingerprint(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Request {
    /// The request in one line (with its newline).
    pub fn line(&self) -> Vec<u8> {
        let mut v = Vec::with_capacity(MAX_REQUEST);
        let mut put = |parts: &[&[u8]]| {
            for (i, p) in parts.iter().enumerate() {
                if i > 0 {
                    v.push(b' ');
                }
                v.extend_from_slice(p);
            }
            v.push(b'\n');
        };
        match self {
            Request::Check(p) => put(&[b"check", p]),
            Request::Change(a, b) => put(&[b"change", a, b]),
            Request::Developer(p) => put(&[b"developer", p]),
            Request::State => put(&[b"state"]),
            Request::Allow(h) => put(&[b"allow", h.as_bytes()]),
            Request::Forget => put(&[b"forget"]),
            Request::Lock => put(&[b"lock"]),
            Request::Welcomed => put(&[b"welcomed"]),
            Request::Health => put(&[b"health"]),
        }
        v
    }

    /// A request line as read (foreign bytes, its newline optional): None when it is not one.
    pub fn parse(line: &[u8]) -> Option<Request> {
        let line = std::str::from_utf8(line).ok()?;
        let line = line.strip_suffix('\n').unwrap_or(line);
        let mut w = line.split(' ');
        let r = match (w.next()?, w.next(), w.next()) {
            ("check", Some(p), None) => Request::Check(pin(p)?),
            ("change", Some(a), Some(b)) if b.len() >= MIN_PIN => Request::Change(pin(a)?, pin(b)?),
            ("developer", Some(p), None) => Request::Developer(pin(p)?),
            ("state", None, None) => Request::State,
            ("health", None, None) => Request::Health,
            ("allow", Some(h), None) if is_fingerprint(h) => Request::Allow(h.to_string()),
            ("forget", None, None) => Request::Forget,
            ("lock", None, None) => Request::Lock,
            ("welcomed", None, None) => Request::Welcomed,
            _ => return None,
        };
        w.next().is_none().then_some(r)
    }
}

/// What init answered.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply {
    Ok(Vec<String>),
    Wrong { wrong: u16, erase_at: u16, wait: u64 },
    Wait(u64),
    Erased,
    Error(String),
}

impl Reply {
    pub fn text(&self) -> String {
        match self {
            Reply::Ok(lines) => lines.iter().fold("ok\n".to_string(), |s, l| s + l + "\n"),
            Reply::Wrong { wrong, erase_at, wait } => format!("wrong {wrong} {erase_at} {wait}\n"),
            Reply::Wait(s) => format!("wait {s}\n"),
            Reply::Erased => "erased\n".into(),
            Reply::Error(e) => format!("error {}\n", e.replace('\n', " ")),
        }
    }

    /// A reply as read (foreign bytes).
    pub fn parse(b: &[u8]) -> Reply {
        let t = String::from_utf8_lossy(b);
        let mut lines = t.lines();
        let first = lines.next().unwrap_or_default();
        let mut w = first.split(' ');
        match (w.next(), w.next(), w.next(), w.next()) {
            (Some("ok"), None, ..) => Reply::Ok(lines.map(str::to_string).collect()),
            (Some("wrong"), Some(a), Some(b), Some(c)) => match (a.parse(), b.parse(), c.parse()) {
                (Ok(wrong), Ok(erase_at), Ok(wait)) => Reply::Wrong { wrong, erase_at, wait },
                _ => Reply::Error("a broken answer".into()),
            },
            (Some("wait"), Some(s), None, _) => s.parse().map_or(Reply::Error("a broken answer".into()), Reply::Wait),
            (Some("erased"), None, ..) => Reply::Erased,
            _ => match first.strip_prefix("error ") {
                Some(e) => Reply::Error(e.to_string()),
                None => Reply::Error("no answer".into()),
            },
        }
    }
}

/// Asks init without waiting for the answer (the shell's frame loop, AUDIT FL3): the question's fd is watched, and
/// what [`lsys::question::Question::read`] gives in the end goes to [`Reply::parse`].
pub fn begin(r: &Request) -> std::io::Result<lsys::question::Question> {
    let mut line = r.line();
    let q = lsys::question::Question::ask(SOCKET, &line, MAX_REPLY as usize);
    lsys::wipe(&mut line);
    q
}

/// Asks init and waits for the answer (the shell's side, before its first frame; tools).
pub fn ask(r: &Request) -> Reply {
    let go = || -> std::io::Result<Vec<u8>> {
        let mut s = UnixStream::connect(SOCKET)?;
        s.set_read_timeout(Some(ANSWER_TIME))?;
        let mut line = r.line();
        let sent = s.write_all(&line);
        lsys::wipe(&mut line);
        sent?;
        s.shutdown(std::net::Shutdown::Write)?;
        let mut reply = Vec::new();
        s.take(MAX_REPLY).read_to_end(&mut reply)?;
        Ok(reply)
    };
    match go() {
        Ok(b) => Reply::parse(&b),
        Err(e) => Reply::Error(format!("PIN service: {e}")),
    }
}

/// What a `state` reply says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// The phone's data is under a PIN (with none, the lock screen has nothing to check).
    pub pin: bool,
    /// The phone is locked: nothing but the lock screen shows until a right `check`. A reply without the line
    /// reads as locked.
    pub locked: bool,
    /// Developer mode is on (until the next restart, D87).
    pub developer: bool,
    /// Computers asking to be allowed, and those allowed: key fingerprints.
    pub asking: Vec<String>,
    pub allowed: Vec<String>,
    /// The owner chose this phone's first PIN and has not seen the first-start screens to their end (D106).
    pub first_start: bool,
    /// A try (D102): the seconds until the phone restarts into its own system. None: not a try.
    pub try_left: Option<u64>,
}

/// The longest a try can last (the installer's limit, D102), with room: a larger number is a broken line.
const MAX_TRY: u64 = 24 * 3600;

impl State {
    /// From a `state` reply's lines (foreign: unknown or broken lines are left out).
    pub fn parse(lines: &[String]) -> State {
        let mut s = State { locked: true, ..State::default() };
        for l in lines {
            match l.split_once(' ') {
                Some(("pin", v)) => s.pin = v == "on",
                Some(("locked", v)) => s.locked = v != "off",
                Some(("developer", v)) => s.developer = v == "on",
                Some(("first-start", v)) => s.first_start = v == "on",
                Some(("try", v)) if v.bytes().all(|b| b.is_ascii_digit()) => {
                    s.try_left = v.parse().ok().filter(|n| *n <= MAX_TRY)
                }
                Some(("asking", h)) if is_fingerprint(h) => s.asking.push(h.to_string()),
                Some(("allowed", h)) if is_fingerprint(h) => s.allowed.push(h.to_string()),
                _ => {}
            }
        }
        s
    }

    /// The reply's lines (init's side).
    pub fn lines(&self) -> Vec<String> {
        let on = |b: bool| if b { "on" } else { "off" };
        let mut v = vec![
            format!("pin {}", on(self.pin)),
            format!("locked {}", on(self.locked)),
            format!("developer {}", on(self.developer)),
        ];
        if self.first_start {
            v.push("first-start on".into());
        }
        if let Some(left) = self.try_left {
            v.push(format!("try {left}"));
        }
        v.extend(self.asking.iter().map(|h| format!("asking {h}")));
        v.extend(self.allowed.iter().map(|h| format!("allowed {h}")));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_first_start_is_said_only_when_it_is_one() {
        let s = State { pin: true, first_start: true, ..Default::default() };
        assert!(s.lines().contains(&"first-start on".to_string()));
        assert!(State::parse(&s.lines()).first_start);
        let plain = State { pin: true, ..Default::default() };
        assert!(!plain.lines().iter().any(|l| l.starts_with("first-start")));
        // An older init says nothing about it; a broken line is not a first start.
        assert!(!State::parse(&["pin on".into(), "first-start".into(), "first-start maybe".into()]).first_start);
    }

    #[test]
    fn a_try_says_its_seconds_left_and_nothing_else_reads_as_one() {
        let s = State { try_left: Some(252), ..Default::default() };
        assert_eq!(State::parse(&s.lines()).try_left, Some(252));
        assert!(!State::default().lines().iter().any(|l| l.starts_with("try")));
        for bad in ["try", "try -1", "try 4:12", "try 999999999", "try 1e3", "try  5", "try 18446744073709551616"] {
            assert_eq!(State::parse(&[bad.to_string()]).try_left, None, "{bad:?}");
        }
    }

    #[test]
    fn requests_round_trip_and_hide_pins() {
        let fp = "ab".repeat(32);
        for r in [
            Request::Check(b"1234".to_vec()),
            Request::Change(b"1234".to_vec(), b"98765".to_vec()),
            Request::Developer(b"0000".to_vec()),
            Request::State,
            Request::Allow(fp.clone()),
            Request::Forget,
            Request::Welcomed,
        ] {
            assert_eq!(Request::parse(&r.line()), Some(r));
        }
        assert!(!format!("{:?}", Request::Change(b"1234".to_vec(), b"9876".to_vec())).contains("1234"));
    }

    #[test]
    fn broken_requests_are_none() {
        let long = format!("check {}", "1".repeat(MAX_PIN + 1));
        for bad in [
            &b""[..],
            b"check",
            b"check 12a4",
            b"check  1234",
            b"check 1234 5678",
            b"change 1234 12",
            b"change 1234",
            b"allow abc",
            b"state now",
            b"\xff\xfe",
            long.as_bytes(),
        ] {
            assert_eq!(Request::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn replies_round_trip_and_broken_ones_are_errors() {
        for r in [
            Reply::Ok(vec![]),
            Reply::Ok(vec!["developer on".into(), format!("asking {}", "0".repeat(64))]),
            Reply::Wrong { wrong: 3, erase_at: 20, wait: 0 },
            Reply::Wait(60),
            Reply::Erased,
            Reply::Error("no".into()),
        ] {
            assert_eq!(Reply::parse(r.text().as_bytes()), r);
        }
        for bad in [&b""[..], b"wrong 1 x 0", b"wait", b"wait -1", b"okay", b"\xff"] {
            assert!(matches!(Reply::parse(bad), Reply::Error(_)), "{bad:?}");
        }
        let s = State::parse(&["developer on".into(), format!("asking {}", "a".repeat(64)), "allowed short".into()]);
        assert!(s.developer && !s.pin && s.asking.len() == 1 && s.allowed.is_empty());
        assert!(s.locked, "a reply that does not say is read as locked");
        for locked in [true, false] {
            let full = State {
                pin: true,
                locked,
                developer: false,
                asking: vec!["b".repeat(64)],
                allowed: vec!["c".repeat(64)],
                first_start: locked,
                try_left: (!locked).then_some(90),
            };
            assert_eq!(State::parse(&full.lines()), full);
        }
        assert_eq!(Request::parse(b"lock\n"), Some(Request::Lock));
        assert_eq!(Request::parse(&Request::Lock.line()), Some(Request::Lock));
    }
}
