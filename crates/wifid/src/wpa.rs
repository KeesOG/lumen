//! hostap's control protocol (D76): text commands on a Unix datagram socket, one reply each; events (`<N>…`) to the
//! sockets that sent `ATTACH`. On the supplicant's global socket a command for an interface is `IFNAME=<if> <cmd>`
//! and every interface's events arrive with that prefix.
//!
//! Replies and events are the supplicant's (foreign): read with checked parsing only, every size bounded.
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

/// hostap's largest reply (wpa_ctrl's buffer is 4096; scan results may be longer and are cut by it too).
const MAX_REPLY: usize = 16 * 1024;
/// A command's reply comes within this; a scan's results take longer and come as an event.
const REPLY_TIME: Duration = Duration::from_secs(10);
/// Our end's sockets: a directory of their own, reachable only by the supplicant's group (the service's directory
/// above it is open to readers of its status).
const DIR: &str = "/dev/lumen/wifid/supplicant";

/// One connection to a supplicant control socket.
pub struct Ctrl {
    sock: UnixDatagram,
    local: PathBuf,
}

impl Drop for Ctrl {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.local);
    }
}

impl Ctrl {
    /// Our end is reachable by the group of the supplicant's socket (who may serve it), so its replies get to us
    /// after it gave up root.
    pub fn open(control: &Path) -> Result<Ctrl, String> {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        static N: AtomicU32 = AtomicU32::new(0);
        let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
        let gid = std::fs::metadata(control).map_err(|e| at(control, e))?.gid();
        let dir = Path::new(DIR);
        std::fs::DirBuilder::new().recursive(true).mode(0o710).create(dir).map_err(|e| at(dir, e))?;
        std::os::unix::fs::chown(dir, None, Some(gid)).map_err(|e| at(dir, e))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o710)).map_err(|e| at(dir, e))?;
        let local = dir.join(format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_file(&local);
        let sock = UnixDatagram::bind(&local).map_err(|e| at(&local, e))?;
        let c = Ctrl { sock, local };
        std::os::unix::fs::chown(&c.local, None, Some(gid)).map_err(|e| at(&c.local, e))?;
        std::fs::set_permissions(&c.local, std::fs::Permissions::from_mode(0o660)).map_err(|e| at(&c.local, e))?;
        c.sock.connect(control).map_err(|e| format!("{}: {e}", control.display()))?;
        Ok(c)
    }

    /// Sends `cmd`, returns the reply. Events that arrive meanwhile (an attached socket) are skipped.
    pub fn request(&self, cmd: &str) -> Result<String, String> {
        self.sock.send(cmd.as_bytes()).map_err(|e| format!("{}: {e}", verb(cmd)))?;
        let end = Instant::now() + REPLY_TIME;
        loop {
            let msg = self.recv(end).map_err(|e| format!("{}: {e}", verb(cmd)))?;
            if !is_event(&msg) {
                return Ok(msg);
            }
        }
    }

    /// `request`, expecting `OK`.
    pub fn ok(&self, cmd: &str) -> Result<(), String> {
        match self.request(cmd)?.trim_end() {
            "OK" => Ok(()),
            r => Err(format!("{}: {r}", verb(cmd))),
        }
    }

    /// The socket, for a poll loop.
    pub fn fd(&self) -> std::os::fd::RawFd {
        std::os::fd::AsRawFd::as_raw_fd(&self.sock)
    }

    /// The events that arrived and were not read yet, without waiting.
    pub fn pending_events(&self) -> Vec<Event> {
        let mut out = vec![];
        let mut buf = vec![0u8; MAX_REPLY];
        if self.sock.set_nonblocking(true).is_err() {
            return out;
        }
        while let Ok(n) = self.sock.recv(&mut buf) {
            if let Some(e) = Event::parse(&String::from_utf8_lossy(buf.get(..n).unwrap_or_default())) {
                out.push(e);
            }
        }
        let _ = self.sock.set_nonblocking(false);
        out
    }

    /// Becomes an event socket: every later event is sent to it.
    pub fn attach(&self) -> Result<(), String> {
        self.ok("ATTACH")
    }

    fn recv(&self, end: Instant) -> Result<String, String> {
        let left = end.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()).ok_or("timed out")?;
        self.sock.set_read_timeout(Some(left)).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; MAX_REPLY];
        let n = self.sock.recv(&mut buf).map_err(|e| match e.kind() {
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => "timed out".to_string(),
            _ => e.to_string(),
        })?;
        Ok(String::from_utf8_lossy(buf.get(..n).unwrap_or_default()).into_owned())
    }
}

/// A command's first word, for messages (never a password).
fn verb(cmd: &str) -> &str {
    let cmd = cmd.strip_prefix("IFNAME=").and_then(|r| r.split_once(' ')).map_or(cmd, |(_, c)| c);
    cmd.split(' ').next().unwrap_or(cmd)
}

/// The access point a `CTRL-EVENT-CONNECTED - Connection to <bssid> completed …` event names (either case of
/// "connection"); None when the text has no well-formed address there.
pub fn connected_to(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("CTRL-EVENT-CONNECTED - ")?;
    let rest = rest.strip_prefix("Connection to ").or_else(|| rest.strip_prefix("connection to "))?;
    let bssid = rest.split(' ').next()?;
    let ok = bssid.len() == 17
        && bssid.split(':').count() == 6
        && bssid.split(':').all(|h| h.len() == 2 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    ok.then_some(bssid)
}

/// Why a link ended, from `CTRL-EVENT-DISCONNECTED bssid=… reason=3 locally_generated=1`: the 802.11 reason
/// number and which side ended it. For the log: no address, and nothing of the text but its numbers.
pub fn left_why(text: &str) -> String {
    let field = |name: &str| {
        text.split(' ')
            .find_map(|w| w.strip_prefix(name))
            .filter(|v| (1..=5).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
    };
    let reason = field("reason=").map_or("no reason given".to_string(), |r| format!("reason {r}"));
    let side = if field("locally_generated=") == Some("1") { "ended by this phone" } else { "ended by the other side" };
    format!("{reason}, {side}")
}

fn is_event(msg: &str) -> bool {
    Event::parse(msg).is_some()
}

#[derive(Debug, PartialEq, Eq)]
pub struct Event {
    pub iface: Option<String>,
    pub level: u8,
    pub text: String,
}

impl Event {
    /// `[IFNAME=<if> ]<N>text`; None for anything else (a reply).
    fn parse(msg: &str) -> Option<Event> {
        let (iface, rest) = match msg.strip_prefix("IFNAME=") {
            Some(r) => {
                let (i, rest) = r.split_once(' ')?;
                (Some(i.to_string()), rest)
            }
            None => (None, msg),
        };
        let (level, text) = rest.strip_prefix('<')?.split_once('>')?;
        Some(Event { iface, level: level.parse().ok()?, text: text.trim_end().to_string() })
    }
}

/// One network a scan saw.
#[derive(Debug, PartialEq, Eq)]
pub struct Seen {
    pub bssid: String,
    pub mhz: u32,
    pub dbm: i32,
    /// `[WPA2-PSK-CCMP][ESS]…` as the supplicant writes them.
    pub flags: String,
    /// The network name, unescaped (bytes; a name need not be UTF-8).
    pub ssid: Vec<u8>,
}

/// `SCAN_RESULTS`: a header line, then `bssid\tfrequency\tsignal\tflags\tssid` rows. Malformed rows are skipped.
pub fn scan_results(text: &str) -> Vec<Seen> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let mut f = l.splitn(5, '\t');
            Some(Seen {
                bssid: f.next()?.to_string(),
                mhz: f.next()?.parse().ok()?,
                dbm: f.next()?.parse().ok()?,
                flags: f.next()?.to_string(),
                ssid: unescape(f.next().unwrap_or("")),
            })
        })
        .collect()
}

/// hostap's printf escaping of an SSID (`\\`, `\"`, `\e`, `\n`, `\r`, `\t`, `\xHH`) back to its bytes.
pub fn unescape(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0usize;
    while let Some(&c) = b.get(i) {
        i = i.saturating_add(1);
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let Some(&e) = b.get(i) else { break };
        i = i.saturating_add(1);
        match e {
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b't' => out.push(b'\t'),
            b'e' => out.push(0x1b),
            b'x' => {
                let hex = b.get(i..i.saturating_add(2)).and_then(|h| std::str::from_utf8(h).ok());
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(v) => {
                        out.push(v);
                        i = i.saturating_add(2);
                    }
                    None => out.push(b'x'),
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// A network to join, as `SET_NETWORK` lines: the name in hex (any bytes), WPA2/WPA3 personal with the passphrase
/// (the supplicant derives the keys: D16, crypto is never ours), or open. Err: a passphrase WPA cannot take.
pub fn network(ssid: &[u8], passphrase: Option<&str>) -> Result<Vec<(&'static str, String)>, String> {
    if ssid.is_empty() || ssid.len() > 32 {
        return Err(format!("a network name is 1 to 32 bytes, not {}", ssid.len()));
    }
    let hex: String = ssid.iter().map(|b| format!("{b:02x}")).collect();
    let mut v = vec![("ssid", hex), ("scan_ssid", "1".into())];
    match passphrase {
        None => v.push(("key_mgmt", "NONE".into())),
        Some(p) => {
            // WPA: 8 to 63 printable ASCII characters. The supplicant reads it between its first and last quote.
            if !(8..=63).contains(&p.len()) || !p.bytes().all(|b| (0x20..0x7f).contains(&b)) {
                return Err("a WPA password is 8 to 63 plain characters".into());
            }
            v.push(("key_mgmt", "WPA-PSK WPA-PSK-SHA256 SAE".into()));
            v.push(("psk", format!("\"{p}\"")));
            // Protected management frames when the access point offers them (WPA3 needs them).
            v.push(("ieee80211w", "1".into()));
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_and_replies() {
        let ap = "02:00:00:00:20:f6";
        assert_eq!(
            connected_to("CTRL-EVENT-CONNECTED - Connection to 02:00:00:00:20:f6 completed [id=0 id_str=]"),
            Some(ap)
        );
        assert_eq!(
            connected_to("CTRL-EVENT-CONNECTED - connection to 02:00:00:00:20:f6 completed (auth) [id=0]"),
            Some(ap)
        );
        for broken in [
            "CTRL-EVENT-CONNECTED",
            "CTRL-EVENT-CONNECTED - Connection to ",
            "CTRL-EVENT-CONNECTED - Connection to 02:00:00:00:20 x",
            "CTRL-EVENT-CONNECTED - Connection to zz:00:00:00:20:f6 completed",
            "CTRL-EVENT-CONNECTED - Connection to 02:00:00:00:20:f6:00",
        ] {
            assert_eq!(connected_to(broken), None, "{broken}");
        }
        let e = Event::parse("IFNAME=wlan0 <3>CTRL-EVENT-SCAN-RESULTS ").unwrap();
        assert_eq!((e.iface.as_deref(), e.level, e.text.as_str()), (Some("wlan0"), 3, "CTRL-EVENT-SCAN-RESULTS"));
        assert_eq!(Event::parse("<2>X").map(|e| e.iface), Some(None));
        for reply in ["OK\n", "FAIL", "", "IFNAME=", "IFNAME=wlan0", "<x>y", "<3", "IFNAME=a OK", "<999>x"] {
            assert_eq!(Event::parse(reply), None, "{reply}");
        }
        assert_eq!(verb("IFNAME=wlan0 SET_NETWORK 0 psk \"secret\""), "SET_NETWORK");
        assert_eq!(
            left_why("CTRL-EVENT-DISCONNECTED bssid=02:00:00:00:20:f6 reason=3 locally_generated=1"),
            "reason 3, ended by this phone"
        );
        assert_eq!(
            left_why("CTRL-EVENT-DISCONNECTED bssid=02:00:00:00:20:f6 reason=15"),
            "reason 15, ended by the other side"
        );
        // Broken: nothing of the text reaches the log but digits.
        for t in ["CTRL-EVENT-DISCONNECTED", "x reason=", "x reason=abc locally_generated=x", "x reason=99999999999"] {
            assert_eq!(left_why(t), "no reason given, ended by the other side", "{t}");
        }
        assert_eq!(verb("PING"), "PING");
    }

    #[test]
    fn scan_rows() {
        let t = "bssid / frequency / signal level / flags / ssid\n\
                 aa:bb:cc:dd:ee:ff\t2437\t-52\t[WPA2-PSK-CCMP][ESS]\tHome\\x20Net\\\\\n\
                 11:22:33:44:55:66\t5180\t-70\t[ESS]\t\n\
                 broken\tx\t-1\t[ESS]\tA\n\
                 short\t1\n";
        let r = scan_results(t);
        assert_eq!(r.len(), 2);
        assert_eq!((r[0].mhz, r[0].dbm, r[0].ssid.as_slice()), (2437, -52, b"Home Net\\".as_slice()));
        assert_eq!(r[1].ssid, b"");
        assert!(scan_results("").is_empty());
    }

    #[test]
    fn networks() {
        let n = network(b"Home", Some("password1")).unwrap();
        assert_eq!(n[0], ("ssid", "486f6d65".to_string()));
        assert!(n.contains(&("psk", "\"password1\"".to_string())));
        assert!(network(b"Home", None).unwrap().contains(&("key_mgmt", "NONE".to_string())));
        assert!(network(b"", None).is_err());
        assert!(network(&[0; 33], None).is_err());
        assert!(network(b"x", Some("short")).is_err());
        assert!(network(b"x", Some("new\nline!!")).is_err());
        assert!(network(b"x", Some(&"a".repeat(64))).is_err());
    }

    #[test]
    fn broken_escapes() {
        assert_eq!(unescape("a\\"), b"a");
        assert_eq!(unescape("\\x"), b"x");
        assert_eq!(unescape("\\xZZ"), b"xZZ");
        assert_eq!(unescape("\\x4"), b"x4");
        assert_eq!(unescape("\\x41\\n\\q"), b"A\nq");
    }
}
