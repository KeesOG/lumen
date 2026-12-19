//! How the bridge (`lumd`, `lum shot`) asks the shell for the frame on screen.
//!
//! The shell hands its frames to the vendor's composer without a copy, so the old framebuffer device does not hold
//! what is shown; a composer 2.1 has no read-back. The shell, which drew the frame, answers instead. Only root may
//! ask (the bridge, D83): a screenshot is never given to apps.
//!
//! One connection, one frame: the asker connects and reads. The reply is a status byte, then
//! - `0` (shown): width and height (u32, little endian), then width × height RGBA pixels, rows top to bottom;
//! - `1` (not shown, e.g. the screen is off): why, as text, at most [`MAX_WHY`] bytes.
//!
//! The asker reads the reply as foreign bytes: sizes are checked before anything is allocated.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// The shell's own directory (its sockets).
pub const DIR: &str = "/dev/lumen/shell";
pub const SOCKET: &str = "/dev/lumen/shell/shot";
/// No screen this side is larger (a frame of 8192 × 8192 is 256 MiB).
pub const MAX_SIDE: u32 = 8192;
pub const MAX_WHY: u64 = 256;
/// The shell draws the frame afresh before it answers: one frame's time and the PNG-free copy fit with room.
pub const ANSWER_TIME: Duration = Duration::from_secs(5);

/// Why no frame came.
#[derive(Debug, PartialEq, Eq)]
pub enum NoShot {
    /// No shell answers (none running, or one without the socket): the caller may look elsewhere.
    NoShell(String),
    /// The shell answered without a frame, or the reply was broken.
    Said(String),
}

/// Asks the running shell for the frame it shows: (width, height, RGBA).
pub fn ask() -> Result<(u32, u32, Vec<u8>), NoShot> {
    let mut s = UnixStream::connect(SOCKET).map_err(|e| NoShot::NoShell(format!("shell ({SOCKET}): {e}")))?;
    s.set_read_timeout(Some(ANSWER_TIME)).map_err(|e| NoShot::Said(e.to_string()))?;
    read_reply(&mut s).map_err(NoShot::Said)
}

/// Reads one reply (foreign bytes: every size checked first).
pub fn read_reply(r: &mut impl Read) -> Result<(u32, u32, Vec<u8>), String> {
    let mut status = [0u8; 1];
    r.read_exact(&mut status).map_err(|e| format!("shell: no answer ({e})"))?;
    match status {
        [0] => {
            let mut head = [0u8; 8];
            r.read_exact(&mut head).map_err(|e| format!("shell: short answer ({e})"))?;
            let [a, b, c, d, e, f, g, h] = head;
            let (w, hgt) = (u32::from_le_bytes([a, b, c, d]), u32::from_le_bytes([e, f, g, h]));
            if w == 0 || hgt == 0 || w > MAX_SIDE || hgt > MAX_SIDE {
                return Err(format!("shell: frame size {w}x{hgt} out of range"));
            }
            let len = (w as usize)
                .checked_mul(hgt as usize)
                .and_then(|n| n.checked_mul(4))
                .ok_or("shell: frame too large")?;
            let mut px = vec![0u8; len];
            r.read_exact(&mut px).map_err(|e| format!("shell: frame cut short ({e})"))?;
            Ok((w, hgt, px))
        }
        [1] => {
            let mut why = Vec::new();
            r.take(MAX_WHY).read_to_end(&mut why).map_err(|e| format!("shell: {e}"))?;
            Err(format!("shell: {}", String::from_utf8_lossy(&why)))
        }
        [s] => Err(format!("shell: unknown answer {s}")),
    }
}

/// Writes the frame shown (the shell's side). `rgba` must hold width × height pixels.
pub fn write_frame(w: &mut impl Write, width: u32, height: u32, rgba: &[u8]) -> io::Result<()> {
    let want = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4));
    if want != Some(rgba.len()) {
        return write_none(w, "frame of the wrong size");
    }
    w.write_all(&[0])?;
    w.write_all(&width.to_le_bytes())?;
    w.write_all(&height.to_le_bytes())?;
    w.write_all(rgba)
}

/// Writes why no frame is given (the shell's side).
pub fn write_none(w: &mut impl Write, why: &str) -> io::Result<()> {
    let why = why.as_bytes();
    w.write_all(&[1])?;
    w.write_all(why.get(..why.len().min(MAX_WHY as usize)).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_and_a_refusal_round_trip() {
        let px: Vec<u8> = (0..2 * 3 * 4).map(|i| i as u8).collect();
        let mut b = vec![];
        write_frame(&mut b, 2, 3, &px).unwrap();
        assert_eq!(read_reply(&mut b.as_slice()), Ok((2, 3, px)));
        let mut b = vec![];
        write_none(&mut b, "the screen is off").unwrap();
        assert_eq!(read_reply(&mut b.as_slice()), Err("shell: the screen is off".into()));
        // A frame whose pixels do not match its size is sent as a refusal, never as a frame.
        let mut b = vec![];
        write_frame(&mut b, 2, 3, &[0; 5]).unwrap();
        assert!(read_reply(&mut b.as_slice()).is_err());
    }

    #[test]
    fn broken_replies_are_errors() {
        let head = |w: u32, h: u32| [&[0u8][..], &w.to_le_bytes(), &h.to_le_bytes()].concat();
        for bad in [
            vec![],
            vec![0, 1, 0],
            head(0, 10),
            head(10, 0),
            head(MAX_SIDE + 1, 1),
            head(u32::MAX, u32::MAX),
            [head(2, 2), vec![0; 15]].concat(),
            vec![7],
        ] {
            assert!(read_reply(&mut bad.as_slice()).is_err(), "{bad:?}");
        }
    }
}
