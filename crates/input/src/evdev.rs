//! The generic backend: every /dev/input/event* device, classified by what it reports (capability bits, axis
//! ranges), never by name. New devices (uinput, hotplug) are picked up from inotify on /dev/input.

use crate::codes::*;
use crate::decode::{Axis, Decoder, Held, Output, Protocol, Touch};
use crate::{Class, Event, Input};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

const DIR: &str = "/dev/input";
const O_NONBLOCK: i32 = 0o4000;
const CLOCK_MONOTONIC: i32 = 1;

fn bit(bits: &[u8], n: u16) -> bool {
    bits.get(n as usize / 8).is_some_and(|b| b & (1 << (n % 8)) != 0)
}

fn get_bits(fd: i32, req: u64, buf: &mut [u8]) -> io::Result<()> {
    // SAFETY: the request encodes buf's length.
    unsafe { lsys::ioctl_ptr(fd, req, buf.as_mut_ptr()) }.map(|_| ())
}

/// An axis's (value now, range).
fn absinfo_now(fd: i32, code: u16) -> io::Result<(i32, Axis)> {
    let mut a = [0i32; 6]; // value, min, max, fuzz, flat, resolution
    // SAFETY: struct input_absinfo is six i32.
    unsafe { lsys::ioctl_ptr(fd, eviocgabs(code), a.as_mut_ptr()) }?;
    Ok((a[0], Axis { min: a[1], max: a[2] }))
}

fn absinfo(fd: i32, code: u16) -> io::Result<Axis> {
    absinfo_now(fd, code).map(|(_, a)| a)
}

/// What a device is, from its capability bits.
pub fn classify(props: &[u8], evs: &[u8], keys: &[u8], abs: &[u8]) -> Class {
    const INPUT_PROP_POINTER: u16 = 0;
    let has_abs = |c| bit(evs, EV_ABS) && bit(abs, c);
    // Touchpads report the same axes but move a pointer; a touchscreen is direct (or at least not a pointer, for
    // older drivers that set no properties).
    let screen = bit(props, INPUT_PROP_DIRECT) || !bit(props, INPUT_PROP_POINTER);
    if screen && has_abs(ABS_MT_POSITION_X) && has_abs(ABS_MT_POSITION_Y) {
        return Class::Touch(if has_abs(ABS_MT_SLOT) { Protocol::B } else { Protocol::A });
    }
    if screen && has_abs(ABS_X) && has_abs(ABS_Y) && bit(keys, BTN_TOUCH) {
        return Class::Touch(Protocol::Single);
    }
    // Keys below BTN_MISC (0x100) are real keys; buttons above belong to mice, pads and joysticks.
    if bit(evs, EV_KEY) && (1..0x100).any(|k| bit(keys, k)) {
        return Class::Keys;
    }
    if bit(evs, EV_SW) {
        return Class::Switches;
    }
    Class::Other
}

pub struct Device {
    pub id: u16,
    pub path: String,
    pub name: String,
    pub class: Class,
    /// Touch axes as the kernel reports them (None for other classes).
    pub touch: Option<Touch>,
    slots: usize,
    file: File,
    decoder: Decoder,
}

impl Device {
    pub fn open(path: &str, id: u16, display: (u32, u32)) -> io::Result<Self> {
        let file = OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open(path)?;
        let fd = file.as_raw_fd();
        let mut name = [0u8; 128];
        let _ = get_bits(fd, eviocgname(name.len()), &mut name);
        let name = String::from_utf8_lossy(name.split(|&b| b == 0).next().unwrap_or(&[])).into_owned();
        let (mut props, mut evs, mut keys, mut abs) = ([0u8; 4], [0u8; 4], [0u8; KEY_CNT / 8], [0u8; ABS_CNT / 8]);
        let _ = get_bits(fd, eviocgprop(props.len()), &mut props); // kernels before 2.6.38 lack it: no props
        get_bits(fd, eviocgbit(0, evs.len()), &mut evs)?;
        let _ = get_bits(fd, eviocgbit(EV_KEY, keys.len()), &mut keys);
        let _ = get_bits(fd, eviocgbit(EV_ABS, abs.len()), &mut abs);
        let class = classify(&props, &evs, &keys, &abs);
        let (touch, slots) = match class {
            Class::Touch(protocol) => {
                let (xc, yc, pc) = match protocol {
                    Protocol::Single => (ABS_X, ABS_Y, ABS_PRESSURE),
                    _ => (ABS_MT_POSITION_X, ABS_MT_POSITION_Y, ABS_MT_PRESSURE),
                };
                let pressure = if bit(&abs, pc) { absinfo(fd, pc).ok() } else { None };
                let t = Touch { protocol, x: absinfo(fd, xc)?, y: absinfo(fd, yc)?, pressure };
                let slots = if protocol == Protocol::B {
                    let max = absinfo(fd, ABS_MT_SLOT)?.max;
                    usize::try_from(max).map_or(1, |m| m.saturating_add(1).min(crate::decode::MAX_SLOTS))
                } else {
                    1
                };
                (Some(t), slots)
            }
            _ => (None, 1),
        };
        // Timestamps on CLOCK_MONOTONIC, the clock frames are timed with (the default is wall time, which jumps).
        let clock = CLOCK_MONOTONIC;
        // SAFETY: EVIOCSCLOCKID takes a pointer to an int.
        let _ = unsafe { lsys::ioctl_ptr(fd, EVIOCSCLOCKID, (&raw const clock).cast_mut()) };
        let mut d = Self {
            id,
            path: path.into(),
            name,
            class,
            touch,
            slots,
            file,
            decoder: Decoder::new(touch, display, slots),
        };
        // Read after the clock is set: events from here on are read, what came before is in this state.
        let held = d.held();
        d.decoder.seed(&held);
        Ok(d)
    }

    /// What the kernel holds for this touch device (defaults where it does not say).
    fn held(&self) -> Held {
        let fd = self.file.as_raw_fd();
        let Some(t) = self.touch else { return Held::default() };
        match t.protocol {
            Protocol::B => Held {
                slot: absinfo_now(fd, ABS_MT_SLOT).map_or(0, |(v, _)| v),
                slots: self.slots_state().unwrap_or_default(),
                ..Held::default()
            },
            Protocol::A => Held::default(), // the kernel keeps no state for protocol A: everything is resent
            Protocol::Single => {
                let now = |c| absinfo_now(fd, c).map_or(0, |(v, _)| v);
                let mut keys = [0u8; KEY_CNT / 8];
                let touching = get_bits(fd, eviocgkey(keys.len()), &mut keys).is_ok() && bit(&keys, BTN_TOUCH);
                Held { single: (now(ABS_X), now(ABS_Y), now(ABS_PRESSURE)), touching, ..Held::default() }
            }
        }
    }

    /// Per slot (tracking id, x, y), read from the kernel.
    fn slots_state(&self) -> io::Result<Vec<(i32, i32, i32)>> {
        let fd = self.file.as_raw_fd();
        let read = |code: u16| -> io::Result<Vec<i32>> {
            let mut buf = vec![0i32; 1 + self.slots];
            if let Some(first) = buf.first_mut() {
                *first = i32::from(code);
            }
            // SAFETY: struct input_mt_request_layout { u32 code; s32 values[slots] }, size encoded in the request.
            unsafe { lsys::ioctl_ptr(fd, eviocgmtslots(buf.len() * 4), buf.as_mut_ptr()) }?;
            Ok(buf.split_off(1))
        };
        let (ids, xs, ys) = (read(ABS_MT_TRACKING_ID)?, read(ABS_MT_POSITION_X)?, read(ABS_MT_POSITION_Y)?);
        Ok(ids.into_iter().zip(xs).zip(ys).map(|((i, x), y)| (i, x, y)).collect())
    }

    /// Reads what is pending; Err(ENODEV) when the device went away.
    fn drain(&mut self, out: &mut Vec<Event>) -> io::Result<()> {
        let mut buf = [0u8; EVENT_SIZE * 64];
        loop {
            let n = match self.file.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                Err(e) => return Err(e),
            };
            if n == 0 {
                return Ok(());
            }
            for chunk in buf.get(..n).unwrap_or_default().as_chunks::<EVENT_SIZE>().0 {
                let e = RawEvent::parse(chunk);
                let time_ns = e.time_ns();
                let r = match self.decoder.feed(e) {
                    Some(Output::Resync) => {
                        let held = self.held();
                        self.decoder.resync(&held)
                    }
                    r => r,
                };
                match r {
                    Some(Output::Touch(points)) => out.push(Event::Touch { device: self.id, time_ns, points }),
                    Some(Output::Key { code, down }) => out.push(Event::Key { device: self.id, time_ns, code, down }),
                    _ => {}
                }
            }
        }
    }
}

/// The inotify watch's token in the poller (devices use their id).
const WATCH: u64 = u64::MAX;

pub struct Evdev {
    display: (u32, u32),
    devices: Vec<Device>,
    watch: Option<File>,
    next_id: u16,
    pending: Vec<Event>,
    /// Device fds with EPOLLWAKEUP (D70): a key that woke the phone is read before it may suspend again.
    poller: lsys::event::Poller,
    ready: Vec<lsys::event::Ready>,
}

impl Evdev {
    /// Opens every input device; `display` is the size (pixels) touch axes map onto.
    pub fn open(display: (u32, u32)) -> io::Result<Self> {
        let watch = lsys::inotify_watch(DIR, lsys::IN_CREATE | lsys::IN_ATTRIB).ok().map(File::from);
        let poller = lsys::event::Poller::new()?;
        if let Some(w) = &watch {
            poller.add(w, WATCH)?;
        }
        let mut s =
            Self { display, devices: Vec::new(), watch, next_id: 0, pending: Vec::new(), poller, ready: Vec::new() };
        s.scan()?;
        Ok(s)
    }

    pub fn devices(&self) -> &[Device] {
        &self.devices
    }

    /// Opens event* nodes not open yet.
    fn scan(&mut self) -> io::Result<()> {
        let mut paths: Vec<String> = fs::read_dir(DIR)?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("event"))
            .map(|n| format!("{DIR}/{n}"))
            .collect();
        paths.sort_by_key(|p| p[DIR.len() + 6..].parse::<u32>().unwrap_or(u32::MAX));
        for p in paths {
            if self.devices.iter().any(|d| d.path == p) {
                continue;
            }
            if let Ok(d) = Device::open(&p, self.next_id, self.display) {
                self.next_id += 1;
                if self.poller.add_wakeup(&d.file, u64::from(d.id)).is_err() {
                    continue;
                }
                self.pending.push(Event::Added {
                    device: d.id,
                    name: d.name.clone(),
                    path: d.path.clone(),
                    class: d.class,
                    touch: d.touch,
                });
                self.devices.push(d);
            }
        }
        Ok(())
    }
}

impl Input for Evdev {
    fn name(&self) -> &str {
        "evdev"
    }

    fn fd(&self) -> Option<std::os::fd::RawFd> {
        Some(std::os::fd::AsRawFd::as_raw_fd(&self.poller))
    }

    fn wait(&mut self, timeout_ms: i32) -> io::Result<Vec<Event>> {
        if !self.pending.is_empty() {
            return Ok(std::mem::take(&mut self.pending));
        }
        let timeout = u64::try_from(timeout_ms).ok().map(std::time::Duration::from_millis);
        self.poller.wait(&mut self.ready, timeout)?;
        let mut out = Vec::new();
        let mut gone = Vec::new();
        let mut watched = false;
        for r in &self.ready {
            if r.token == WATCH {
                watched = true;
                continue;
            }
            let Some(i) = self.devices.iter().position(|d| u64::from(d.id) == r.token) else { continue };
            let Some(device) = self.devices.get_mut(i) else { continue };
            match device.drain(&mut out) {
                Ok(()) if !r.hangup => {}
                // ENODEV, or any other failure: the device is gone.
                _ => gone.push(i),
            }
        }
        gone.sort_unstable();
        gone.dedup();
        for i in gone.into_iter().rev() {
            let d = self.devices.remove(i);
            let _ = self.poller.remove(&d.file);
            out.push(Event::Removed { device: d.id });
        }
        if let Some(w) = &mut self.watch
            && watched
        {
            let mut buf = [0u8; 4096];
            while matches!(w.read(&mut buf), Ok(n) if n > 0) {}
            self.scan()?;
            out.append(&mut self.pending);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(set: &[u16], len: usize) -> Vec<u8> {
        let mut b = vec![0u8; len];
        for &n in set {
            b[n as usize / 8] |= 1 << (n % 8);
        }
        b
    }

    #[test]
    fn classifies_the_reference_phone_devices() {
        // Bitmaps as /proc/bus/input/devices showed them on the s25clone (2026-12-13).
        let evs = bits(&[EV_SYN, EV_KEY, EV_ABS], 4);
        let fts_abs = bits(&[0x2f, 0x30, 0x35, 0x36, 0x39, 0x3a], 8);
        let tpd_abs = bits(&[0x00, 0x01, 0x18, 0x30, 0x31, 0x35, 0x36, 0x39], 8);
        let touch_keys = bits(&[BTN_TOUCH], KEY_CNT / 8);
        let direct = bits(&[INPUT_PROP_DIRECT], 4);
        assert_eq!(classify(&direct, &evs, &touch_keys, &fts_abs), Class::Touch(Protocol::B));
        assert_eq!(classify(&direct, &evs, &touch_keys, &tpd_abs), Class::Touch(Protocol::A));
        let kpd = bits(&[114, 115, 116], KEY_CNT / 8);
        assert_eq!(classify(&[0; 4], &bits(&[EV_SYN, EV_KEY], 4), &kpd, &[0; 8]), Class::Keys);
        let pointer = bits(&[0], 4);
        assert_eq!(classify(&pointer, &evs, &touch_keys, &fts_abs), Class::Other); // a touchpad
        assert_eq!(classify(&[0; 4], &bits(&[EV_SYN, EV_SW], 4), &[0; KEY_CNT / 8], &[0; 8]), Class::Switches);
    }
}
