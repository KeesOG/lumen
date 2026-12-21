//! Virtual input devices through /dev/uinput (D27): injected touches and keys enter the kernel and come back
//! through evdev exactly like a finger or a button, so every reader (compositor, `lum input`) sees them.
//! Uses the original uinput setup (write `uinput_user_dev`), which every kernel since 2.6 accepts.

use crate::codes::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::thread;
use std::time::Duration;

const BUS_VIRTUAL: u16 = 0x06;
const SLOTS: usize = 10;

fn set(f: &File, req: u64, v: u16) -> io::Result<()> {
    // SAFETY: uinput's UI_SET_* take the bit number by value.
    let r = unsafe { lsys::ioctl(f.as_raw_fd(), req, v as u64) };
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// `struct uinput_user_dev`: name[80], input_id, ff_effects_max, absmax/absmin/absfuzz/absflat[64].
fn user_dev(name: &str, product: u16, abs: &[(u16, i32, i32)]) -> Vec<u8> {
    let mut d = vec![0u8; 80 + 8 + 4 + 4 * 64 * 4];
    let mut put = |at: usize, bytes: &[u8]| {
        if let Some(to) = d.get_mut(at..at + bytes.len()) {
            to.copy_from_slice(bytes);
        }
    };
    put(0, name.as_bytes().get(..name.len().min(79)).unwrap_or_default());
    for (i, v) in [BUS_VIRTUAL, 0x4c4d /* "LM" */, product, 1].iter().enumerate() {
        put(80 + 2 * i, &v.to_ne_bytes());
    }
    let (max_at, min_at) = (92, 92 + 256);
    // The record has 64 axes: a code past them has no place in it.
    for &(code, min, max) in abs.iter().filter(|(code, ..)| *code < 64) {
        let c = code as usize * 4;
        put(max_at + c, &max.to_ne_bytes());
        put(min_at + c, &min.to_ne_bytes());
    }
    d
}

fn open_uinput() -> io::Result<File> {
    OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| io::Error::new(e.kind(), format!("/dev/uinput: {e} (kernel without CONFIG_INPUT_UINPUT?)")))
}

/// A touchscreen covering the display one-to-one: axis range = display pixels, so coordinates need no mapping.
pub struct VirtualTouch {
    f: File,
    pub size: (u32, u32),
    next_id: i32,
}

impl VirtualTouch {
    pub fn create(name: &str, size: (u32, u32)) -> io::Result<Self> {
        let f = open_uinput()?;
        set(&f, UI_SET_EVBIT, EV_SYN)?;
        set(&f, UI_SET_EVBIT, EV_KEY)?;
        set(&f, UI_SET_EVBIT, EV_ABS)?;
        set(&f, UI_SET_KEYBIT, BTN_TOUCH)?;
        set(&f, UI_SET_PROPBIT, INPUT_PROP_DIRECT)?;
        let abs = [
            (ABS_MT_SLOT, 0, SLOTS as i32 - 1),
            (ABS_MT_TRACKING_ID, 0, 65535),
            (ABS_MT_POSITION_X, 0, size.0 as i32 - 1),
            (ABS_MT_POSITION_Y, 0, size.1 as i32 - 1),
        ];
        for &(code, ..) in &abs {
            set(&f, UI_SET_ABSBIT, code)?;
        }
        (&f).write_all(&user_dev(name, 1, &abs))?;
        set(&f, UI_DEV_CREATE, 0)?;
        Ok(Self { f, size, next_id: 1 })
    }

    fn emit(&mut self, evs: &[(u16, u16, i32)]) -> io::Result<()> {
        let mut b = Vec::with_capacity((evs.len() + 1) * EVENT_SIZE);
        for &(t, c, v) in evs.iter().chain([&(EV_SYN, SYN_REPORT, 0)]) {
            b.extend_from_slice(&RawEvent::new(t, c, v).bytes());
        }
        self.f.write_all(&b)
    }

    fn clamp(&self, x: f32, y: f32) -> (i32, i32) {
        ((x.round() as i32).clamp(0, self.size.0 as i32 - 1), (y.round() as i32).clamp(0, self.size.1 as i32 - 1))
    }

    /// Finger `slot` goes down at (x, y).
    pub fn down(&mut self, slot: u8, x: f32, y: f32) -> io::Result<()> {
        let (x, y) = self.clamp(x, y);
        let id = self.next_id;
        self.next_id = self.next_id % 65535 + 1;
        self.emit(&[
            (EV_ABS, ABS_MT_SLOT, slot as i32),
            (EV_ABS, ABS_MT_TRACKING_ID, id),
            (EV_ABS, ABS_MT_POSITION_X, x),
            (EV_ABS, ABS_MT_POSITION_Y, y),
            (EV_KEY, BTN_TOUCH, 1),
        ])
    }

    pub fn move_to(&mut self, slot: u8, x: f32, y: f32) -> io::Result<()> {
        let (x, y) = self.clamp(x, y);
        self.emit(&[(EV_ABS, ABS_MT_SLOT, slot as i32), (EV_ABS, ABS_MT_POSITION_X, x), (EV_ABS, ABS_MT_POSITION_Y, y)])
    }

    /// Lifts `slot`; `last` also releases BTN_TOUCH (no finger left).
    pub fn up(&mut self, slot: u8, last: bool) -> io::Result<()> {
        let mut evs = vec![(EV_ABS, ABS_MT_SLOT, slot as i32), (EV_ABS, ABS_MT_TRACKING_ID, -1)];
        if last {
            evs.push((EV_KEY, BTN_TOUCH, 0));
        }
        self.emit(&evs)
    }

    /// A tap: down, held `hold` (a finger's tap lasts about 50-100 ms), up.
    pub fn tap(&mut self, x: f32, y: f32, hold: Duration) -> io::Result<()> {
        self.down(0, x, y)?;
        thread::sleep(hold);
        self.up(0, true)
    }

    /// A straight swipe over `dur`, one sample every `step` (the panel report rate it imitates). `fits`: reported
    /// as a cheap panel reports a slow finger ([`in_fits`]), to test what evens that out.
    pub fn swipe(
        &mut self,
        from: (f32, f32),
        to: (f32, f32),
        dur: Duration,
        step: Duration,
        fits: bool,
    ) -> io::Result<()> {
        let n = (dur.as_nanos() / step.as_nanos().max(1)).max(1) as u32;
        self.down(0, from.0, from.1)?;
        let len = (to.0 - from.0).hypot(to.1 - from.1);
        let (mut shown, mut catching) = (0.0, false);
        for i in 1..=n {
            thread::sleep(step);
            let mut t = i as f32 / n as f32;
            if fits && len > 0.0 && i < n {
                shown = in_fits(shown, t * len, &mut catching);
                t = shown / len;
            }
            self.move_to(0, from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t)?;
        }
        self.up(0, true)
    }
}

/// Where a cheap touch controller reports a slowly moving finger that is `truly` pixels along its path, after
/// reporting it at `shown` (seen on the reference phone's panel, 2026-12-21): a pixel further per report while
/// it is less than 14 behind, then (`catching`) 4 tenths of the way in one jump and the rest in the next.
pub fn in_fits(shown: f32, truly: f32, catching: &mut bool) -> f32 {
    let behind = truly - shown;
    if *catching {
        *catching = false;
        truly
    } else if behind >= 14.0 {
        *catching = true;
        shown + behind * 0.4
    } else {
        shown + behind.min(1.0)
    }
}

impl Drop for VirtualTouch {
    fn drop(&mut self) {
        let _ = set(&self.f, UI_DEV_DESTROY, 0);
    }
}

/// Buttons: the phone keys plus the few `lum key` names (codes::KEY_NAMES).
pub struct VirtualKeys {
    f: File,
}

impl VirtualKeys {
    pub fn create(name: &str) -> io::Result<Self> {
        let f = open_uinput()?;
        set(&f, UI_SET_EVBIT, EV_SYN)?;
        set(&f, UI_SET_EVBIT, EV_KEY)?;
        for &(_, code) in &KEY_NAMES {
            set(&f, UI_SET_KEYBIT, code)?;
        }
        (&f).write_all(&user_dev(name, 2, &[]))?;
        set(&f, UI_DEV_CREATE, 0)?;
        Ok(Self { f })
    }

    pub fn supports(code: u16) -> bool {
        KEY_NAMES.iter().any(|&(_, c)| c == code)
    }

    pub fn key(&mut self, code: u16, down: bool) -> io::Result<()> {
        let mut b = RawEvent::new(EV_KEY, code, down as i32).bytes().to_vec();
        b.extend_from_slice(&RawEvent::new(EV_SYN, SYN_REPORT, 0).bytes());
        self.f.write_all(&b)
    }
}

impl Drop for VirtualKeys {
    fn drop(&mut self) {
        let _ = set(&self.f, UI_DEV_DESTROY, 0);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn user_dev_layout() {
        let d = super::user_dev("lumen", 1, &[(0x35, 0, 719)]);
        assert_eq!(d.len(), 1116); // sizeof(struct uinput_user_dev)
        assert_eq!(&d[..5], b"lumen");
        assert_eq!(i32::from_ne_bytes(d[92 + 0x35 * 4..96 + 0x35 * 4].try_into().unwrap()), 719);
    }
}
