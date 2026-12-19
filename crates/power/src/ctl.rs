//! Asking init to turn the phone off or restart it (D71). One datagram to init's socket; init reads the sender's
//! uid from the kernel, never from the message, and only root may ask (the socket is root's alone, too).

use std::io;
use std::os::unix::net::UnixDatagram;

/// Init's power socket.
pub const SOCKET: &str = "/dev/socket/lumen-power";

/// The longest request: anything longer is not one.
pub const MAX: usize = 32;

/// What can be asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Turn off.
    Off,
    /// Turn off as at an empty battery (the notice the owner chose, D71): what init does itself at 0%; asked for in
    /// tests of that path.
    Empty,
    /// Restart into the normal boot, `recovery` or `bootloader`.
    Restart(Target),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Normal,
    Recovery,
    Bootloader,
}

impl Target {
    /// The kernel's RESTART2 argument.
    pub fn arg(self) -> &'static str {
        match self {
            Target::Normal => "",
            Target::Recovery => "recovery",
            Target::Bootloader => "bootloader",
        }
    }
}

impl Request {
    /// A request's bytes: `off`, `empty`, `restart`, `restart recovery`, `restart bootloader`; anything else None.
    pub fn parse(b: &[u8]) -> Option<Request> {
        if b.len() > MAX {
            return None;
        }
        let s = std::str::from_utf8(b).ok()?;
        Some(match s.split(' ').collect::<Vec<_>>().as_slice() {
            ["off"] => Request::Off,
            ["empty"] => Request::Empty,
            ["restart"] => Request::Restart(Target::Normal),
            ["restart", "recovery"] => Request::Restart(Target::Recovery),
            ["restart", "bootloader"] => Request::Restart(Target::Bootloader),
            _ => return None,
        })
    }

    pub fn encode(&self) -> String {
        match self {
            Request::Off => "off".into(),
            Request::Empty => "empty".into(),
            Request::Restart(Target::Normal) => "restart".into(),
            Request::Restart(t) => format!("restart {}", t.arg()),
        }
    }
}

/// Sends `r` to init. Ok means init has it; init then stops everything, this process included.
pub fn ask(r: &Request) -> io::Result<()> {
    UnixDatagram::unbound()?.send_to(r.encode().as_bytes(), SOCKET).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip_and_nothing_else_parses() {
        for r in [
            Request::Off,
            Request::Empty,
            Request::Restart(Target::Normal),
            Request::Restart(Target::Recovery),
            Request::Restart(Target::Bootloader),
        ] {
            assert_eq!(Request::parse(r.encode().as_bytes()), Some(r));
        }
        for bad in [
            &b""[..],
            b"off ",
            b"OFF",
            b"restart fastboot",
            b"restart  recovery",
            b"restart recovery x",
            b"\xff\xfe",
            b"off\0",
            &[b'o'; 64][..],
        ] {
            assert_eq!(Request::parse(bad), None, "{bad:?}");
        }
    }
}
