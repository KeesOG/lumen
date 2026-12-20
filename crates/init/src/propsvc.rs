//! Vendor edge (D78).
//!
//! Android's property service, for the vendor's processes (D76, D77). bionic's `__system_property_set` connects to
//! [`SOCKET`] and sends one `SETPROP2` request (u32 command, u32 length + name, u32 length + value, little-endian);
//! init answers with one u32 (0 = set). A set value is written into the area every process maps, and the vendor's
//! `on property:` blocks it satisfies run (services.rs).
//!
//! Who may set what: the kernel's word on who connected (`SO_PEERCRED`); app ids never set anything; `ctl.*` only
//! from root or system; `ro.*` once; names and values as bionic allows them. Then, for the vendor's processes, what
//! Android's SELinux would answer, read from the policy the partitions ship without running SELinux (D82,
//! [`vendorrc::sepolicy`]): the domain init recorded when it started the process's service (or the one a forked
//! process ran into), may it set the property's type, and is the value of the property's kind. Lumen's own services
//! are not in the vendor's policy: for them the uid rule is all.
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};

pub const SOCKET: &str = "/dev/socket/property_service";
const AREA: &str = "/dev/__properties__";
const SETPROP2: u32 = 0x0002_0001;
/// Longest name or value read off the socket (bionic's longest values are `ro.*` ones of a few hundred bytes).
const MAX_STR: usize = 4096;
/// Android's first app id: apps never set properties.
const FIRST_APP_ID: u32 = 10000;
const SYSTEM: u32 = 1000;

/// bionic's answer codes (`system_properties/include/property_info …`, `PROP_ERROR_*`).
pub mod code {
    pub const SUCCESS: u32 = 0;
    pub const READ_CMD: u32 = 0x0004;
    pub const READ_DATA: u32 = 0x0008;
    pub const READ_ONLY: u32 = 0x000B;
    pub const INVALID_NAME: u32 = 0x0010;
    pub const INVALID_VALUE: u32 = 0x0014;
    pub const PERMISSION_DENIED: u32 = 0x0018;
    pub const INVALID_CMD: u32 = 0x001B;
    pub const HANDLE_CONTROL_MESSAGE: u32 = 0x0020;
    pub const SET_FAILED: u32 = 0x0024;
}

/// Who asked, as init knows its processes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Who {
    /// A Lumen service (or a process it started).
    Lumen,
    /// A process of a vendor service, in this SELinux domain (None: the policy gives its program none).
    Vendor(Option<String>),
    /// No process of a service init started.
    Stranger,
}

/// Whether the vendor's policy lets `who` set `name` to `value` (after [`may_set`]): Err has the code and why.
pub fn by_policy(
    rules: Option<&vendorrc::sepolicy::Rules>,
    who: &Who,
    name: &str,
    value: &str,
) -> Result<(), (u32, String)> {
    let denied = |why: String| Err((code::PERMISSION_DENIED, why));
    match who {
        Who::Lumen => Ok(()),
        Who::Stranger => denied("not a process of a service init started".into()),
        Who::Vendor(None) => denied("its program has no domain in the vendor's policy".into()),
        Who::Vendor(Some(domain)) => match rules.filter(|r| r.complete()) {
            None => denied("the vendor's policy files were not read".into()),
            Some(r) => r.may_set(domain, name, value).map_err(|e| match e {
                vendorrc::sepolicy::Refused::Value(why) => (code::INVALID_VALUE, why),
                vendorrc::sepolicy::Refused::Permission(why) => (code::PERMISSION_DENIED, why),
            }),
        },
    }
}

/// One request read off the wire: Ok(None) while it is incomplete. The bytes are foreign (another process).
pub fn parse(buf: &[u8]) -> Result<Option<(String, String)>, u32> {
    let u32_at = |at: usize| -> Option<u32> {
        let b = buf.get(at..at.checked_add(4)?)?;
        Some(u32::from_le_bytes(b.try_into().ok()?))
    };
    let Some(cmd) = u32_at(0) else { return Ok(None) };
    if cmd != SETPROP2 {
        return Err(code::INVALID_CMD);
    }
    let mut at = 4usize;
    let mut strings = Vec::with_capacity(2);
    for err in [code::READ_DATA, code::READ_DATA] {
        let Some(len) = u32_at(at) else { return Ok(None) };
        let len = len as usize;
        if len > MAX_STR {
            return Err(err);
        }
        let (Some(start), Some(end)) = (at.checked_add(4), at.checked_add(4).and_then(|s| s.checked_add(len))) else {
            return Err(err);
        };
        let Some(b) = buf.get(start..end) else { return Ok(None) };
        let s = std::str::from_utf8(b).map_err(|_| err)?;
        strings.push(s.to_string());
        at = end;
    }
    let value = strings.pop().unwrap_or_default();
    let name = strings.pop().unwrap_or_default();
    Ok(Some((name, value)))
}

/// Whether `uid` may set `name` to `value` (see the module text). Read-only-ness is the store's.
pub fn may_set(uid: u32, name: &str, value: &str) -> Result<(), u32> {
    if !props::valid_name(name) {
        return Err(code::INVALID_NAME);
    }
    if value.contains('\0') || (value.len() >= props::PROP_VALUE_MAX && !name.starts_with("ro.")) {
        return Err(code::INVALID_VALUE);
    }
    if uid >= FIRST_APP_ID {
        return Err(code::PERMISSION_DENIED);
    }
    if name.starts_with("ctl.") && uid != 0 && uid != SYSTEM {
        return Err(code::PERMISSION_DENIED);
    }
    // Power is asked of init on its own socket (power::ctl), never through a property.
    if name == "sys.powerctl" {
        return Err(code::PERMISSION_DENIED);
    }
    Ok(())
}

/// The area as init changes it, and the properties set since the loop last looked.
pub struct Props {
    live: Option<props::Live>,
    pub changed: VecDeque<(String, String)>,
}

impl Default for Props {
    fn default() -> Self {
        Self::new()
    }
}

impl Props {
    pub fn new() -> Props {
        Props { live: None, changed: VecDeque::new() }
    }

    /// Maps the area if it is not yet (it exists once the vendor's setup wrote it).
    pub fn open(&mut self) -> Option<&mut props::Live> {
        if self.live.is_none() {
            self.live = props::Live::open(AREA).ok();
        }
        self.live.as_mut()
    }

    pub fn get(&self, name: &str) -> Option<String> {
        self.live.as_ref()?.get(name)
    }

    /// Sets `name` (ro.* once), noted in [`Props::changed`]. Err: bionic's code and the reason.
    pub fn set(&mut self, name: &str, value: &str) -> Result<(), (u32, String)> {
        let live = self.open().ok_or((code::SET_FAILED, "no property area yet".to_string()))?;
        if name.starts_with("ro.") && live.get(name).is_some() {
            return Err((code::READ_ONLY, format!("{name} is read-only")));
        }
        live.set(name, value).map_err(|e| (code::SET_FAILED, e.to_string()))?;
        self.changed.push_back((name.to_string(), value.to_string()));
        Ok(())
    }
}

/// The socket, made by init (mode 0666 as Android's: who may set what is checked per request).
pub fn bind() -> std::io::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::create_dir_all("/dev/socket");
    let _ = std::fs::remove_file(SOCKET);
    let l = UnixListener::bind(SOCKET)?;
    std::fs::set_permissions(SOCKET, std::fs::Permissions::from_mode(0o666))?;
    l.set_nonblocking(true)?;
    Ok(l)
}

/// A request from a process, answered once handled.
pub struct Request {
    pub pid: i32,
    pub uid: u32,
    pub name: String,
    pub value: String,
    stream: UnixStream,
}

impl Request {
    pub fn answer(mut self, code: u32) {
        let _ = self.stream.write_all(&code.to_le_bytes());
    }
}

/// A connection whose request has not arrived whole yet.
struct Conn {
    stream: UnixStream,
    pid: i32,
    uid: u32,
    buf: Vec<u8>,
    since: std::time::Instant,
}

enum Step {
    More,
    Done(String, String),
    Bad(u32),
}

impl Conn {
    /// Reads what is there, never waiting.
    fn advance(&mut self) -> Step {
        let mut chunk = [0u8; 512];
        loop {
            match parse(&self.buf) {
                Ok(None) => {}
                Ok(Some((name, value))) => return Step::Done(name, value),
                Err(c) => return Step::Bad(c),
            }
            match self.stream.read(&mut chunk) {
                Ok(0) => return Step::Bad(if self.buf.len() < 4 { code::READ_CMD } else { code::READ_DATA }),
                Ok(n) => self.buf.extend_from_slice(chunk.get(..n).unwrap_or_default()),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => return Step::More,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Step::Bad(code::READ_DATA),
            }
        }
    }

    /// One step: the request when whole; `Err(Some)` still waits; a broken one is answered and dropped (`Err(None)`).
    fn step(mut self, log: fn(&str)) -> Result<Request, Option<Conn>> {
        match self.advance() {
            Step::More => Err(Some(self)),
            Step::Done(name, value) => Ok(Request { pid: self.pid, uid: self.uid, name, value, stream: self.stream }),
            Step::Bad(c) => {
                log(&format!("property service: pid {} (uid {}): bad request ({c:#x})", self.pid, self.uid));
                let _ = self.stream.write_all(&c.to_le_bytes());
                Err(None)
            }
        }
    }
}

/// How many connections may be open with their request still on the way.
pub const SLOTS: usize = 32;

/// The connections init is still reading (FL10). Init never waits for a client: every read is non-blocking, each
/// connection is its own descriptor on the loop (token `base` + slot), and there are at most [`SLOTS`]. When all
/// are taken, the one waiting longest makes room: a process that connects and says nothing costs init one
/// descriptor until then, and no time.
pub struct Pending {
    slots: Vec<Option<Conn>>,
    base: u64,
}

impl Pending {
    pub fn new(base: u64) -> Pending {
        Pending { slots: (0..SLOTS).map(|_| None).collect(), base }
    }

    /// The slot of a loop token, if it is one of ours.
    pub fn slot(&self, token: u64) -> Option<usize> {
        token.checked_sub(self.base).and_then(|i| usize::try_from(i).ok()).filter(|i| *i < SLOTS)
    }

    /// New connections: requests that are whole already come back; the others wait on `watch` (the loop).
    pub fn accept(
        &mut self,
        l: &UnixListener,
        watch: &dyn Fn(&UnixStream, u64) -> std::io::Result<()>,
        log: fn(&str),
    ) -> Vec<Request> {
        let mut out = vec![];
        // At most this many a turn of the loop: a process that connects without pause gets its share of init's
        // time, not all of it (the socket stays ready, the rest are taken next turn).
        for _ in 0..SLOTS {
            let Ok((stream, _)) = l.accept() else { break };
            let cred = match lsys::peer_cred(stream.as_raw_fd()) {
                Ok(c) => c,
                Err(e) => {
                    log(&format!("property service: who connected: {e}"));
                    continue;
                }
            };
            if stream.set_nonblocking(true).is_err() {
                continue;
            }
            let conn = Conn {
                stream,
                pid: cred.pid,
                uid: cred.uid,
                buf: Vec::with_capacity(256),
                since: std::time::Instant::now(),
            };
            // bionic writes its request right after connecting: mostly it is here already.
            let conn = match conn.step(log) {
                Ok(r) => {
                    out.push(r);
                    continue;
                }
                Err(None) => continue,
                Err(Some(c)) => c,
            };
            let free = self.slots.iter().position(Option::is_none).or_else(|| {
                // Full: the one waiting longest goes, after a last look at what it sent.
                let (i, _) = self.slots.iter().enumerate().min_by_key(|(_, c)| c.as_ref().map(|c| c.since))?;
                let old = self.slots.get_mut(i)?.take()?;
                match old.step(log) {
                    Ok(r) => out.push(r),
                    Err(None) => {}
                    Err(Some(mut c)) => {
                        log(&format!("property service: pid {} (uid {}): no request; closed for room", c.pid, c.uid));
                        let _ = c.stream.write_all(&code::READ_CMD.to_le_bytes());
                    }
                }
                Some(i)
            });
            let Some(i) = free else { continue };
            if watch(&conn.stream, self.base.saturating_add(i as u64)).is_ok()
                && let Some(slot) = self.slots.get_mut(i)
            {
                *slot = Some(conn);
            }
        }
        out
    }

    /// The connection in `slot` has bytes (or ended): its request when whole. A closed connection leaves the loop
    /// by itself.
    pub fn ready(&mut self, slot: usize, log: fn(&str)) -> Option<Request> {
        let conn = self.slots.get_mut(slot)?.take()?;
        match conn.step(log) {
            Ok(r) => Some(r),
            Err(rest) => {
                if let Some(s) = self.slots.get_mut(slot) {
                    *s = rest;
                }
                None
            }
        }
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.slots.iter().flatten().count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(name: &[u8], value: &[u8]) -> Vec<u8> {
        let mut m = SETPROP2.to_le_bytes().to_vec();
        m.extend((name.len() as u32).to_le_bytes());
        m.extend(name);
        m.extend((value.len() as u32).to_le_bytes());
        m.extend(value);
        m
    }

    #[test]
    fn a_request_whole_and_in_pieces() {
        let m = msg(b"vendor.connsys.driver.ready", b"yes");
        assert_eq!(parse(&m), Ok(Some(("vendor.connsys.driver.ready".into(), "yes".into()))));
        for cut in 0..m.len() {
            assert_eq!(parse(&m[..cut]), Ok(None), "cut at {cut}");
        }
        assert_eq!(parse(&msg(b"a", b"")), Ok(Some(("a".into(), "".into()))));
    }

    #[test]
    fn broken_requests() {
        assert_eq!(parse(&1u32.to_le_bytes()), Err(code::INVALID_CMD), "the old fixed-size request");
        let mut huge = SETPROP2.to_le_bytes().to_vec();
        huge.extend(u32::MAX.to_le_bytes());
        assert_eq!(parse(&huge), Err(code::READ_DATA));
        let mut big = SETPROP2.to_le_bytes().to_vec();
        big.extend(((MAX_STR + 1) as u32).to_le_bytes());
        assert_eq!(parse(&big), Err(code::READ_DATA));
        assert_eq!(parse(&msg(b"a", &[0xff, 0xfe])), Err(code::READ_DATA), "not UTF-8");
        let mut extra = msg(b"a", b"b");
        extra.extend(b"trailing");
        assert_eq!(parse(&extra), Ok(Some(("a".into(), "b".into()))), "bytes after a request are not read");
    }

    #[test]
    fn who_may_set_what() {
        assert_eq!(may_set(1010, "vendor.connsys.driver.ready", "yes"), Ok(()));
        assert_eq!(may_set(0, "ctl.start", "x"), Ok(()));
        assert_eq!(may_set(1000, "ctl.start", "x"), Ok(()));
        assert_eq!(may_set(1010, "ctl.start", "x"), Err(code::PERMISSION_DENIED));
        assert_eq!(may_set(10057, "debug.x", "1"), Err(code::PERMISSION_DENIED), "apps never");
        assert_eq!(may_set(0, "sys.powerctl", "reboot"), Err(code::PERMISSION_DENIED));
        assert_eq!(may_set(0, "a..b", "1"), Err(code::INVALID_NAME));
        assert_eq!(may_set(0, "", "1"), Err(code::INVALID_NAME));
        assert_eq!(may_set(0, "a b", "1"), Err(code::INVALID_NAME));
        assert_eq!(may_set(0, "a", "x\0y"), Err(code::INVALID_VALUE));
        let long = "v".repeat(props::PROP_VALUE_MAX);
        assert_eq!(may_set(0, "vendor.x", &long), Err(code::INVALID_VALUE));
        assert_eq!(may_set(0, "ro.vendor.x", &long), Ok(()), "long values are ro.* ones");
    }

    #[test]
    fn by_the_vendors_policy() {
        let mut r = vendorrc::sepolicy::Rules::default();
        r.policy.read("(type init) (type d) (type d_exec) (type p) (typetransition init d_exec process d) (allow d p (property_service (set)))");
        r.files.read("/vendor/bin/d u:object_r:d_exec:s0\n");
        r.props.read("vendor.d. u:object_r:p:s0\nvendor.b u:object_r:p:s0 exact bool\n");
        let d = Who::Vendor(Some("d".into()));
        assert_eq!(by_policy(Some(&r), &d, "vendor.d.ready", "1"), Ok(()));
        assert_eq!(by_policy(Some(&r), &d, "vendor.other", "1").map_err(|e| e.0), Err(code::PERMISSION_DENIED));
        assert_eq!(by_policy(Some(&r), &d, "vendor.b", "maybe").map_err(|e| e.0), Err(code::INVALID_VALUE));
        assert_eq!(by_policy(Some(&r), &Who::Lumen, "anything", "1"), Ok(()));
        assert!(by_policy(Some(&r), &Who::Stranger, "vendor.d.ready", "1").is_err());
        assert!(by_policy(Some(&r), &Who::Vendor(None), "vendor.d.ready", "1").is_err());
        assert!(by_policy(None, &d, "vendor.d.ready", "1").is_err(), "no policy read: refused");
    }

    #[test]
    fn a_silent_or_slow_client_never_makes_init_wait() {
        use std::io::Read;
        use std::time::{Duration, Instant};
        let dir = std::env::temp_dir().join(format!("lumen-propsvc-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("sock");
        let _ = std::fs::remove_file(&path);
        let l = UnixListener::bind(&path).unwrap();
        l.set_nonblocking(true).unwrap();
        let watched = std::cell::RefCell::new(Vec::new());
        let watch = |_: &UnixStream, t: u64| {
            watched.borrow_mut().push(t);
            Ok(())
        };
        let mut p = Pending::new(1000);
        assert_eq!((p.slot(999), p.slot(1000), p.slot(1000 + SLOTS as u64)), (None, Some(0), None));
        let t0 = Instant::now();
        // Silent clients, more than there are slots; then one honest client; then one in two pieces.
        let silent: Vec<UnixStream> = (0..SLOTS + 5).map(|_| UnixStream::connect(&path).unwrap()).collect();
        assert!(p.accept(&l, &watch, |_| {}).is_empty());
        assert_eq!(p.waiting(), SLOTS, "never more than the slots");
        let mut honest = UnixStream::connect(&path).unwrap();
        honest.write_all(&msg(b"vendor.a", b"1")).unwrap();
        let got = p.accept(&l, &watch, |_| {});
        assert_eq!(got.len(), 1, "whole at accept: answered without a slot");
        assert_eq!((got[0].name.as_str(), got[0].value.as_str()), ("vendor.a", "1"));
        let m = msg(b"vendor.b", b"two");
        let mut slow = UnixStream::connect(&path).unwrap();
        slow.write_all(&m[..5]).unwrap();
        assert!(p.accept(&l, &watch, |_| {}).is_empty());
        let slot = p.slot(*watched.borrow().last().unwrap()).unwrap();
        assert!(p.ready(slot, |_| {}).is_none(), "half a request: still waiting");
        slow.write_all(&m[5..]).unwrap();
        let r = p.ready(slot, |_| {}).expect("whole now");
        assert_eq!((r.name.as_str(), r.value.as_str()), ("vendor.b", "two"));
        r.answer(code::SUCCESS);
        let mut four = [0u8; 4];
        slow.read_exact(&mut four).unwrap();
        assert_eq!(u32::from_le_bytes(four), code::SUCCESS);
        // The silent ones pushed out were told so and closed; a client that hangs up frees its slot.
        let mut first = &silent[0];
        first.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        first.read_exact(&mut four).unwrap();
        assert_eq!(u32::from_le_bytes(four), code::READ_CMD);
        let before = p.waiting();
        // Hung up by `shutdown`, not by closing: another test's child process, forked meanwhile, may hold a copy
        // of these descriptors for a moment, and then closing ours would not end the connection yet.
        for c in &silent {
            let _ = c.shutdown(std::net::Shutdown::Both);
        }
        for s in 0..SLOTS {
            assert!(p.ready(s, |_| {}).is_none());
        }
        assert!(p.waiting() < before && p.waiting() == 0, "before {before}, now {}", p.waiting());
        assert!(t0.elapsed() < Duration::from_millis(200), "nothing waited: {:?}", t0.elapsed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
