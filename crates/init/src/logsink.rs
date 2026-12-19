//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! The log socket bionic's liblog writes to (`/dev/socket/logdw`, datagrams): vendor drivers report their errors
//! there and nowhere else. Lumen keeps no Android logd; each record goes to the kernel log as one line, where
//! `lum logs` / `lum run dmesg` show it.
//!
//! Record (liblog's logd writer): id (u8), tid (u16), realtime (u32 s, u32 ns), then for text logs priority (u8),
//! tag, NUL, message (NUL-terminated). Binary/event logs (ids 2, 4, 5) are counted, not shown.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixDatagram;

/// One text record as "<prio>/<tag> [tid]: <message>", or None for binary/short records.
pub fn decode(b: &[u8]) -> Option<String> {
    // id, tid (2), realtime (8), then the text body: priority, tag, NUL, message.
    let [id, t0, t1, _, _, _, _, _, _, _, _, p, rest @ ..] = b else { return None };
    if matches!(id, 2 | 4 | 5) || rest.is_empty() {
        return None;
    }
    let tid = u16::from_le_bytes([*t0, *t1]);
    let prio = match p {
        2 => 'V',
        3 => 'D',
        4 => 'I',
        5 => 'W',
        6 => 'E',
        7 => 'F',
        _ => '?',
    };
    let mut parts = rest.splitn(2, |&c| c == 0);
    let tag = parts.next().unwrap_or_default();
    let msg = parts.next().unwrap_or_default();
    let msg = msg.strip_suffix(&[0]).unwrap_or(msg);
    let text = String::from_utf8_lossy(msg);
    Some(format!("{prio}/{} [{tid}]: {}", String::from_utf8_lossy(tag), text.trim_end()))
}

/// The socket Android's liblog writes to (`/dev/socket/logdw`), write-only for everyone.
pub fn bind() -> std::io::Result<UnixDatagram> {
    let path = "/dev/socket/logdw";
    let _ = std::fs::create_dir_all("/dev/socket");
    let _ = std::fs::remove_file(path);
    let sock = UnixDatagram::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o222))?;
    Ok(sock)
}

/// One record, when the loop sees the socket readable (one `recv`: it never blocks then).
pub fn ready(sock: &UnixDatagram, log: fn(&str)) {
    let mut buf = [0u8; 5 * 1024];
    if let Ok(n) = sock.recv(&mut buf)
        && let Some(line) = buf.get(..n).and_then(decode)
    {
        for l in line.lines() {
            log(&format!("log {l}"));
        }
    }
}

#[cfg(test)]
mod tests {
    /// docs/AUDIT.md N2: any process may write to the log socket.
    #[test]
    fn broken_records_return() {
        let mut r = vec![0u8, 0x34, 0x12, 1, 0, 0, 0, 2, 0, 0, 0, 6];
        r.extend_from_slice(b"PVR\0eglInitialize: no device\n\0");
        broken::Rng(0x6c6f_6764).run(&r, 20_000, |b| {
            let _ = super::decode(b);
        });
    }

    #[test]
    fn decodes_text_records() {
        let mut r = vec![0u8, 0x34, 0x12, 1, 0, 0, 0, 2, 0, 0, 0];
        r.push(6);
        r.extend_from_slice(b"PVR\0eglInitialize: no device\n\0");
        assert_eq!(super::decode(&r).as_deref(), Some("E/PVR [4660]: eglInitialize: no device"));
        r[0] = 2; // events: binary
        assert_eq!(super::decode(&r), None);
        assert_eq!(super::decode(&[0; 5]), None);
    }
}
