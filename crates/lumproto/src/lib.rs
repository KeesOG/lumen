//! Lumen bridge protocol v1 (docs/LUMBRIDGE.md): framing shared by `lum` (host) and `lumd` (phone).
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

pub mod auth;
pub mod secure;

use std::io::{self, Read, Write};

pub const PROTO: u32 = 1;
pub const TCP_PORT: u16 = 5038;
/// The largest image the `flash` service takes (it holds the image in memory until it is whole and checked;
/// boot, recovery and logo images are far below this). Larger ones go through `write`.
pub const STAGED_MOST: u64 = 96 << 20;

/// How the `flash` service names an image: its SHA-256, in hex.
pub fn image_hash(image: &[u8]) -> String {
    auth::hex(&crypto::sha256(image))
}

/// lumd's port for the encrypted session on a network (D62 (3)).
pub const NET_PORT: u16 = 5039;
pub const MAX_PAYLOAD: usize = 1 << 20;
/// Largest payload a sender puts in one frame. USB device controllers differ in the longest transfer they
/// handle (musb stalls above 16 KiB; adbd uses the same bound), so 16 KiB works on every phone.
pub const CHUNK: usize = 16 * 1024;
/// USB interface class/subclass/protocol that marks a Lumen bridge (vendor class, 'L', v1).
pub const USB_CLASS: (u8, u8, u8) = (0xff, 0x4c, 0x01);
/// What the set-up receiver tells init's set-up screen (D105), one byte each over a pipe on the phone. Init shows
/// it and believes none of it: what is mounted is decided by dm-verity alone.
pub mod setup_said {
    /// 0..=100: that many percent of the image arrived.
    pub const FULL: u8 = 100;
    /// Everything arrived; what the storage holds is being read back and checked.
    pub const CHECKING: u8 = 101;
    /// It was not the image this phone's signed start-up names.
    pub const REFUSED: u8 = 102;
    /// Written and proven: init may open the partition now.
    pub const DONE: u8 = 103;
}

/// What a phone answers to the set-up service (D105) when it is not waiting for Lumen's programs: it has them.
pub const NOT_IN_SETUP: &str = "this phone is not in set-up mode";
const MAGIC: [u8; 2] = *b"LM";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    Hello = 1,
    Open = 2,
    Data = 3,
    Err = 4,
    Eof = 5,
    Exit = 6,
    Kill = 7,
    /// Host → phone: the signed challenge ([`auth`]); phone → host: `ok` or `no <reason>` (D62).
    Auth = 8,
}

impl Kind {
    fn from(b: u8) -> io::Result<Self> {
        Ok(match b {
            1 => Self::Hello,
            2 => Self::Open,
            3 => Self::Data,
            4 => Self::Err,
            5 => Self::Eof,
            6 => Self::Exit,
            7 => Self::Kill,
            8 => Self::Auth,
            _ => return Err(bad(format!("unknown frame kind {b}"))),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: Kind,
    pub stream: u32,
    pub payload: Vec<u8>,
}

fn bad(m: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, m)
}

pub fn header(kind: Kind, stream: u32, len: usize) -> [u8; 12] {
    let mut h = [0u8; 12];
    h[..2].copy_from_slice(&MAGIC);
    h[2] = kind as u8;
    h[4..8].copy_from_slice(&stream.to_le_bytes());
    h[8..12].copy_from_slice(&(len as u32).to_le_bytes());
    h
}

/// Writes header and payload as two writes: on USB each becomes its own bulk transfer, which the reader expects.
pub fn write_frame(w: &mut impl Write, kind: Kind, stream: u32, payload: &[u8]) -> io::Result<()> {
    assert!(payload.len() <= MAX_PAYLOAD);
    w.write_all(&header(kind, stream, payload.len()))?;
    if !payload.is_empty() {
        w.write_all(payload)?;
    }
    w.flush()
}

pub fn read_frame(r: &mut impl Read) -> io::Result<Frame> {
    let mut h = [0u8; 12];
    r.read_exact(&mut h)?;
    let (kind, stream, len) = decode_header(&h)?;
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok(Frame { kind, stream, payload })
}

/// A 12-byte header: kind, stream and a payload length already checked against MAX_PAYLOAD.
fn decode_header(h: &[u8]) -> io::Result<(Kind, u32, usize)> {
    let &[m0, m1, kind, _, s0, s1, s2, s3, l0, l1, l2, l3] = h else {
        return Err(bad(format!("header of {} bytes", h.len())));
    };
    if [m0, m1] != MAGIC {
        return Err(bad(format!("bad magic {m0:02x}{m1:02x}")));
    }
    let kind = Kind::from(kind)?;
    let len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    if len > MAX_PAYLOAD {
        return Err(bad(format!("frame too large: {len}")));
    }
    Ok((kind, u32::from_le_bytes([s0, s1, s2, s3]), len))
}

fn parse_header(h: &[u8]) -> Option<(Kind, u32, usize)> {
    decode_header(h).ok()
}

/// Bytes in a greeting's nonce.
pub const NONCE: usize = 8;

/// A host program's HELLO. The phone sends `nonce` back in its own HELLO, so the host knows the answer is to this
/// greeting and not to one of a program that ran before it (or to its own earlier try).
pub fn host_hello(nonce: &[u8; NONCE]) -> Vec<u8> {
    format!("proto={PROTO}\nclient=lum\nnonce={}\n", auth::hex(nonce)).into_bytes()
}

/// The nonce of a host's HELLO as the phone may send it back: hex digits only, of the right length. Anything else
/// (the bytes are the host's) is not echoed.
pub fn hello_nonce(hello: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(hello).ok()?;
    let n = auth::field(text, "nonce")?;
    (n.len() == NONCE.saturating_mul(2) && n.bytes().all(|b| b.is_ascii_hexdigit())).then_some(n)
}

/// Reader for packet transports (USB bulk), where each `read` returns one transfer: a header is a 12-byte transfer,
/// its payload the next one. A program that died mid-frame leaves stray transfers; they are skipped until the
/// next header, so a new session always gets in sync.
pub fn read_frame_packets(r: &mut impl Read) -> io::Result<Frame> {
    let mut hbuf = vec![0u8; 512];
    let mut carried: Option<[u8; 12]> = None;
    loop {
        let h: [u8; 12] = match carried.take() {
            Some(h) => h,
            None => {
                let n = r.read(&mut hbuf)?;
                if n == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
                match hbuf.get(..n).and_then(|t| <[u8; 12]>::try_from(t).ok()) {
                    Some(h) => h,
                    None => continue, // stray transfer
                }
            }
        };
        let Some((kind, stream, len)) = parse_header(&h) else { continue };
        let mut payload = vec![0u8; len];
        if len > 0 {
            let m = r.read(&mut payload)?;
            if m != len {
                // The sender restarted between header and payload: what came may be the next header.
                carried =
                    payload.get(..m).and_then(|t| <[u8; 12]>::try_from(t).ok()).filter(|h| parse_header(h).is_some());
                continue;
            }
        }
        return Ok(Frame { kind, stream, payload });
    }
}

/// OPEN request: words joined by NUL.
pub fn request(words: &[&str]) -> Vec<u8> {
    words.join("\0").into_bytes()
}

pub fn parse_request(p: &[u8]) -> Vec<String> {
    p.split(|&b| b == 0).map(|w| String::from_utf8_lossy(w).into_owned()).collect()
}

pub fn exit_payload(status: i32, msg: &str) -> Vec<u8> {
    let mut v = status.to_le_bytes().to_vec();
    v.extend_from_slice(msg.as_bytes());
    v
}

pub fn parse_exit(p: &[u8]) -> (i32, String) {
    match p.split_first_chunk::<4>() {
        Some((status, msg)) => (i32::from_le_bytes(*status), String::from_utf8_lossy(msg).into_owned()),
        None => (-1, "short EXIT".into()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_greetings_nonce() {
        let h = super::host_hello(&[0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        assert_eq!(super::hello_nonce(&h), Some("0123456789abcdef"));
        for bad in [
            &b""[..],
            b"nonce=\n",
            b"nonce=0123\n",
            b"nonce=0123456789abcdeg\n",
            b"nonce=0123456789abcdef00\n",
            b"\xffnonce=0123456789abcdef\n",
        ] {
            assert_eq!(super::hello_nonce(bad), None, "{bad:?}");
        }
    }

    use super::*;

    /// docs/AUDIT.md N2: the bridge reads bytes from the wire: broken streams end in frames or an error, never a
    /// panic, and no payload is larger than MAX_PAYLOAD.
    #[test]
    fn broken_streams_return() {
        let mut valid = Vec::new();
        write_frame(&mut valid, Kind::Hello, 0, b"lum 1").unwrap();
        write_frame(&mut valid, Kind::Open, 3, &request(&["run", "ls"])).unwrap();
        write_frame(&mut valid, Kind::Exit, 3, &exit_payload(0, "ok")).unwrap();
        let mut rng = broken::Rng(0x6c75_6d64);
        rng.run(&valid, 20_000, |b| {
            let mut r = b;
            while let Ok(f) = read_frame(&mut r) {
                assert!(f.payload.len() <= MAX_PAYLOAD);
                let _ = (parse_request(&f.payload), parse_exit(&f.payload));
            }
            // The same bytes as transfers of random sizes.
            let mut cut = broken::Rng(b.len() as u64 | 1);
            let mut q = std::collections::VecDeque::new();
            let mut rest = b;
            while !rest.is_empty() {
                let (p, r) = rest.split_at((1 + cut.below(24)).min(rest.len()));
                q.push_back(p.to_vec());
                rest = r;
            }
            let mut p = Packets(q);
            while let Ok(f) = read_frame_packets(&mut p) {
                assert!(f.payload.len() <= MAX_PAYLOAD);
            }
        });
    }

    #[test]
    fn roundtrip() {
        let mut buf = Vec::new();
        write_frame(&mut buf, Kind::Open, 7, &request(&["run", "ls", "/"])).unwrap();
        write_frame(&mut buf, Kind::Eof, 7, &[]).unwrap();
        let mut r = &buf[..];
        let f = read_frame(&mut r).unwrap();
        assert_eq!((f.kind, f.stream), (Kind::Open, 7));
        assert_eq!(parse_request(&f.payload), ["run", "ls", "/"]);
        assert_eq!(read_frame(&mut r).unwrap().kind, Kind::Eof);
        assert_eq!(parse_exit(&exit_payload(-3, "x")), (-3, "x".into()));
    }

    /// Simulates USB: each Vec is one transfer.
    struct Packets(std::collections::VecDeque<Vec<u8>>);
    impl Read for Packets {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let Some(p) = self.0.pop_front() else { return Ok(0) };
            let n = p.len().min(buf.len());
            buf[..n].copy_from_slice(&p[..n]);
            Ok(n)
        }
    }

    #[test]
    fn packets_resync() {
        let hello = header(Kind::Hello, 0, 3).to_vec();
        let mut r = Packets(
            [
                vec![7; 512],                        // stray payload chunk of a dead program
                header(Kind::Data, 1, 100).to_vec(), // header whose payload never came...
                hello.clone(),                       // ...because a new program started
                b"p=1".to_vec(),
                header(Kind::Eof, 2, 0).to_vec(),
            ]
            .into(),
        );
        let f = read_frame_packets(&mut r).unwrap();
        assert_eq!((f.kind, f.payload.as_slice()), (Kind::Hello, &b"p=1"[..]));
        assert_eq!(read_frame_packets(&mut r).unwrap().kind, Kind::Eof);
    }
}
