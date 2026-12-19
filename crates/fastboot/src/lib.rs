//! Lumen's own client for the fastboot protocol (D102): how a computer talks to a phone's bootloader.
//!
//! The computer sends one command as text (`getvar:product`, `download:0000a000`, `flash:boot`, `boot`,
//! `reboot`). The phone answers with packets of at most 256 bytes, each starting with four letters:
//!
//! - `INFO` + text: a line of information; more packets follow.
//! - `TEXT` + text: part of a longer text; more packets follow.
//! - `DATA` + 8 hex digits: the phone is ready for that many bytes of payload; after them more packets follow.
//! - `OKAY` + text: done.
//! - `FAIL` + text: refused, with the reason.
//!
//! What the phone sends is foreign: a bootloader is another maker's program, and a broken or hostile one must
//! get an error from this code, never a panic or an endless loop.
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::fmt;
use std::io;

/// The longest command a bootloader has to accept (the protocol's limit for USB).
pub const MAX_COMMAND: usize = 4096;
/// The longest reply packet.
pub const MAX_REPLY: usize = 256;
/// How many `INFO`/`TEXT` packets one command may bring before it counts as a bootloader that never ends.
/// (`getvar all` on a phone with many partitions brings a few hundred.)
pub const MAX_LINES: usize = 8192;
/// The size of one transfer while sending a payload.
const CHUNK: usize = 1 << 20;

/// The pipe to the phone: one call = one USB transfer.
pub trait Link {
    fn send(&mut self, data: &[u8]) -> io::Result<()>;
    /// Reads one packet into `buf`; returns its length.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize>;
}

#[derive(Debug)]
pub enum Error {
    /// The pipe failed (unplugged, timed out).
    Io(io::Error),
    /// The bootloader said no; its own words.
    Refused(String),
    /// The bootloader's answer does not follow the protocol.
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "USB: {e}"),
            Error::Refused(why) => write!(f, "the phone's bootloader refused: {why}"),
            Error::Protocol(what) => write!(f, "the phone's bootloader answered oddly: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// One packet from the phone.
#[derive(Debug, PartialEq, Eq)]
enum Packet {
    Info(String),
    Text(String),
    Data(u32),
    Okay(String),
    Fail(String),
}

/// Text a bootloader sent, made safe to print: no control characters, never longer than a packet.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).chars().filter(|c| !c.is_control()).take(MAX_REPLY).collect()
}

fn parse(packet: &[u8]) -> Result<Packet> {
    let (Some(kind), Some(rest)) = (packet.get(..4), packet.get(4..)) else {
        return Err(Error::Protocol(format!("a reply of {} bytes", packet.len())));
    };
    Ok(match kind {
        b"INFO" => Packet::Info(text(rest)),
        b"TEXT" => Packet::Text(text(rest)),
        b"OKAY" => Packet::Okay(text(rest)),
        b"FAIL" => Packet::Fail(text(rest)),
        b"DATA" => {
            let hex = |d: &&str| d.len() == 8 && d.bytes().all(|b| b.is_ascii_hexdigit());
            let digits = std::str::from_utf8(rest).ok().filter(hex);
            let size = digits.and_then(|d| u32::from_str_radix(d, 16).ok());
            Packet::Data(size.ok_or_else(|| Error::Protocol(format!("DATA with size {:?}", text(rest))))?)
        }
        _ => return Err(Error::Protocol(format!("a reply starting with {:?}", text(kind)))),
    })
}

/// What a finished command brought.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reply {
    /// The `INFO` lines, in order (a run of `TEXT` packets is one line).
    pub lines: Vec<String>,
    /// The text after `OKAY`.
    pub okay: String,
}

pub struct Client<L: Link> {
    link: L,
}

impl<L: Link> Client<L> {
    pub fn new(link: L) -> Self {
        Client { link }
    }

    fn packet(&mut self) -> Result<Packet> {
        let mut buf = [0u8; MAX_REPLY];
        let n = self.link.recv(&mut buf)?;
        parse(buf.get(..n).ok_or_else(|| Error::Protocol("a reply longer than a packet".into()))?)
    }

    fn send_command(&mut self, command: &str) -> Result<()> {
        if command.len() > MAX_COMMAND || !command.bytes().all(|b| (0x20..0x7f).contains(&b)) {
            return Err(Error::Protocol(format!("not a command a bootloader takes: {:?}", text(command.as_bytes()))));
        }
        Ok(self.link.send(command.as_bytes())?)
    }

    /// Reads packets up to `OKAY` or `FAIL`. `payload` is what the phone may ask for with `DATA`.
    fn finish(&mut self, mut payload: Option<&[u8]>) -> Result<Reply> {
        let mut reply = Reply::default();
        let mut open_text = false;
        for _ in 0..MAX_LINES {
            match self.packet()? {
                Packet::Info(line) => {
                    reply.lines.push(line);
                    open_text = false;
                }
                Packet::Text(part) => {
                    match reply.lines.last_mut().filter(|_| open_text) {
                        Some(last) => last.push_str(&part),
                        None => reply.lines.push(part),
                    }
                    open_text = true;
                }
                Packet::Okay(okay) => {
                    reply.okay = okay;
                    return Ok(reply);
                }
                Packet::Fail(why) => return Err(Error::Refused(why)),
                Packet::Data(size) => {
                    // The phone names the size it is ready for: it must be the size it was told, once.
                    let data = payload.take().filter(|d| u32::try_from(d.len()) == Ok(size));
                    let data = data.ok_or_else(|| Error::Protocol(format!("it asks for {size} bytes of payload")))?;
                    for chunk in data.chunks(CHUNK) {
                        self.link.send(chunk)?;
                    }
                }
            }
        }
        Err(Error::Protocol(format!("more than {MAX_LINES} lines without an end")))
    }

    /// Sends `command` and reads its answer.
    pub fn command(&mut self, command: &str) -> Result<Reply> {
        self.send_command(command)?;
        self.finish(None)
    }

    /// One value the bootloader knows (`product`, `unlocked`, `current-slot`, `partition-size:boot`, …).
    pub fn getvar(&mut self, name: &str) -> Result<String> {
        Ok(self.command(&format!("getvar:{name}"))?.okay)
    }

    /// Everything the bootloader tells about itself, as `(name, value)` in its order. Bootloaders write the
    /// lines as `name: value`, some with `(bootloader) ` in front; lines of another shape are left out.
    pub fn getvar_all(&mut self) -> Result<Vec<(String, String)>> {
        let reply = self.command("getvar:all")?;
        Ok(reply.lines.iter().filter_map(|l| variable(l)).collect())
    }

    /// Puts `data` into the phone's memory, for a `flash` or `boot` that follows. Nothing is written yet.
    pub fn download(&mut self, data: &[u8]) -> Result<()> {
        let size = u32::try_from(data.len()).map_err(|_| Error::Protocol("a payload over 4 GiB".into()))?;
        self.send_command(&format!("download:{size:08x}"))?;
        self.finish(Some(data)).map(|_| ())
    }

    /// Writes the downloaded data to `partition`.
    pub fn flash(&mut self, partition: &str) -> Result<Reply> {
        self.command(&format!("flash:{partition}"))
    }

    /// Starts the downloaded boot image from memory; nothing is written.
    pub fn boot(&mut self) -> Result<Reply> {
        self.command("boot")
    }

    /// Makes `slot` (`a` or `b`) the one the bootloader starts, on a phone with two.
    pub fn set_active(&mut self, slot: &str) -> Result<Reply> {
        self.command(&format!("set_active:{slot}"))
    }

    /// Restarts the phone into its normal system.
    pub fn reboot(&mut self) -> Result<Reply> {
        self.command("reboot")
    }
}

/// `name: value` from one line of `getvar all`.
fn variable(line: &str) -> Option<(String, String)> {
    let line = line.strip_prefix("(bootloader)").unwrap_or(line).trim();
    // A name may itself hold colons (`partition-size:boot: 0x4000000`): the value follows the last `: `.
    let (name, value) = line.rsplit_once(": ").or_else(|| line.strip_suffix(':').map(|n| (n, "")))?;
    let name = name.trim();
    (!name.is_empty() && !name.contains(' ')).then(|| (name.to_string(), value.trim().to_string()))
}

/// A size as a bootloader states it. The protocol gives sizes in hex; some bootloaders write the `0x` mark and
/// some do not (seen: MediaTek's writes `2000000` for 32 MiB), so both are read as hex, as Android's own tool does.
pub fn number(value: &str) -> Option<u64> {
    let value = value.trim();
    let hex = value.strip_prefix("0x").or_else(|| value.strip_prefix("0X")).unwrap_or(value);
    (!hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u64::from_str_radix(hex, 16).ok())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A bootloader played from a script: what it answers, and a record of what it was sent.
    struct Fake {
        answers: VecDeque<Vec<u8>>,
        sent: Vec<Vec<u8>>,
    }

    impl Fake {
        fn new(answers: &[&[u8]]) -> Client<Fake> {
            Client::new(Fake { answers: answers.iter().map(|a| a.to_vec()).collect(), sent: Vec::new() })
        }
    }

    impl Link for Fake {
        fn send(&mut self, data: &[u8]) -> io::Result<()> {
            self.sent.push(data.to_vec());
            Ok(())
        }
        fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let a = self.answers.pop_front().ok_or_else(|| io::Error::other("no more answers"))?;
            let n = a.len().min(buf.len());
            buf[..n].copy_from_slice(&a[..n]);
            Ok(n)
        }
    }

    #[test]
    fn getvar_and_all() {
        let mut c = Fake::new(&[b"OKAYk62v1_64_bsp"]);
        assert_eq!(c.getvar("product").unwrap(), "k62v1_64_bsp");
        assert_eq!(c.link.sent, [b"getvar:product".to_vec()]);

        let mut c = Fake::new(&[
            b"INFOproduct: tokay",
            b"INFO(bootloader) unlocked: yes",
            b"INFOpartition-size:init_boot_a: 0x800000",
            b"INFOhas-slot:boot:yes",
            b"INFOa line without a value",
            b"INFOserialno:",
            b"OKAY",
        ]);
        let all = c.getvar_all().unwrap();
        let get = |n: &str| all.iter().find(|(k, _)| k == n).map(|(_, v)| v.as_str());
        assert_eq!(get("product"), Some("tokay"));
        assert_eq!(get("unlocked"), Some("yes"));
        assert_eq!(get("partition-size:init_boot_a").and_then(number), Some(0x80_0000));
        assert_eq!(get("serialno"), Some(""));
        assert_eq!(all.len(), 4);
        assert_eq!(
            (number("2000000"), number("0x"), number("12 MB"), number("+10")),
            (Some(32 << 20), None, None, None)
        );
    }

    #[test]
    fn download_then_flash() {
        let image = vec![7u8; 3 * 1024 * 1024 / 2];
        let mut c = Fake::new(&[b"DATA00180000", b"OKAY", b"INFOerasing", b"TEXTwri", b"TEXTting", b"OKAYdone"]);
        c.download(&image).unwrap();
        let reply = c.flash("boot").unwrap();
        assert_eq!((reply.lines, reply.okay.as_str()), (vec!["erasing".to_string(), "writing".to_string()], "done"));
        let sent = &c.link.sent;
        assert_eq!(sent[0], b"download:00180000");
        assert_eq!(sent[1].len() + sent[2].len(), image.len());
        assert_eq!(sent[3], b"flash:boot");
    }

    #[test]
    fn a_bootloader_that_misbehaves_gets_an_error() {
        let refused = |r: Result<Reply>| matches!(r, Err(Error::Refused(_)));
        let odd = |r: Result<Reply>| matches!(r, Err(Error::Protocol(_)));
        assert!(refused(Fake::new(&[b"FAILnot allowed in locked state"]).flash("boot")));
        // Too short, an unknown kind, bytes that are no text.
        assert!(odd(Fake::new(&[b"OK"]).reboot()));
        assert!(odd(Fake::new(&[b"WHAT is this"]).reboot()));
        assert_eq!(Fake::new(&[b"OKAY\xff\x00\x1b[2Jhi"]).reboot().unwrap().okay, "\u{fffd}[2Jhi");
        // DATA nobody asked for, with a wrong size, with a size that is no number, or asked for twice.
        assert!(odd(Fake::new(&[b"DATA00000010"]).reboot()));
        assert!(matches!(Fake::new(&[b"DATA00000011", b"OKAY"]).download(&[0; 16]), Err(Error::Protocol(_))));
        assert!(matches!(Fake::new(&[b"DATA0000001g"]).download(&[0; 16]), Err(Error::Protocol(_))));
        assert!(matches!(Fake::new(&[b"DATA+0000010"]).download(&[0; 16]), Err(Error::Protocol(_))));
        assert!(matches!(
            Fake::new(&[b"DATA00000010", b"DATA00000010", b"OKAY"]).download(&[0; 16]),
            Err(Error::Protocol(_))
        ));
        // Lines without end.
        let endless: Vec<&[u8]> = vec![b"INFOagain"; MAX_LINES + 1];
        assert!(odd(Fake::new(&endless).reboot()));
        // The pipe ends in the middle.
        assert!(matches!(Fake::new(&[b"INFOone"]).reboot(), Err(Error::Io(_))));
        // A command with a line break or of absurd length is never sent.
        let mut c = Fake::new(&[b"OKAY"]);
        assert!(matches!(c.getvar("a\nflash:boot"), Err(Error::Protocol(_))));
        assert!(matches!(c.getvar(&"x".repeat(MAX_COMMAND)), Err(Error::Protocol(_))));
        assert!(c.link.sent.is_empty());
    }
}
