//! Linux input event codes (include/uapi/linux/input-event-codes.h) and evdev/uinput ioctls: the kernel-standard
//! interface every phone's touch and key drivers report through.

pub const EV_SYN: u16 = 0x00;
pub const EV_KEY: u16 = 0x01;
pub const EV_ABS: u16 = 0x03;
pub const EV_SW: u16 = 0x05;

pub const SYN_REPORT: u16 = 0;
pub const SYN_MT_REPORT: u16 = 2;
pub const SYN_DROPPED: u16 = 3;

pub const ABS_X: u16 = 0x00;
pub const ABS_Y: u16 = 0x01;
pub const ABS_PRESSURE: u16 = 0x18;
pub const ABS_MT_SLOT: u16 = 0x2f;
pub const ABS_MT_TOUCH_MAJOR: u16 = 0x30;
pub const ABS_MT_POSITION_X: u16 = 0x35;
pub const ABS_MT_POSITION_Y: u16 = 0x36;
pub const ABS_MT_TRACKING_ID: u16 = 0x39;
pub const ABS_MT_PRESSURE: u16 = 0x3a;
pub const ABS_CNT: usize = 0x40;

pub const BTN_TOUCH: u16 = 0x14a;
pub const KEY_CNT: usize = 0x300;

pub const INPUT_PROP_DIRECT: u16 = 0x01;

/// Key names `lum key` accepts (the codes every phone's buttons report, plus the digits for PIN entry).
pub const KEY_NAMES: [(&str, u16); 22] = [
    ("power", 116),
    ("volumeup", 115),
    ("volumedown", 114),
    ("back", 158),
    ("home", 102),
    ("menu", 139),
    ("enter", 28),
    ("backspace", 14),
    ("escape", 1),
    ("tab", 15),
    ("space", 57),
    ("camera", 212),
    ("1", 2),
    ("2", 3),
    ("3", 4),
    ("4", 5),
    ("5", 6),
    ("6", 7),
    ("7", 8),
    ("8", 9),
    ("9", 10),
    ("0", 11),
];

/// The digit a key code types (top row or keypad), for PIN entry.
pub fn digit(code: u16) -> Option<u8> {
    match code {
        2..=10 => Some(code as u8 - 1),
        11 | 82 => Some(0),
        79..=81 => Some(code as u8 - 78),
        75..=77 => Some(code as u8 - 71),
        71..=73 => Some(code as u8 - 64),
        _ => None,
    }
}

pub fn key_code(name: &str) -> Option<u16> {
    KEY_NAMES.iter().find(|(n, _)| *n == name).map(|&(_, c)| c).or_else(|| name.parse().ok())
}

pub fn key_name(code: u16) -> String {
    KEY_NAMES.iter().find(|&&(_, c)| c == code).map_or_else(|| format!("key{code}"), |(n, _)| n.to_string())
}

const IOC_WRITE: u64 = 1;
const IOC_READ: u64 = 2;
const fn ioc(dir: u64, ty: u8, nr: u64, size: usize) -> u64 {
    dir << 30 | (size as u64) << 16 | (ty as u64) << 8 | nr
}

pub const fn eviocgname(len: usize) -> u64 {
    ioc(IOC_READ, b'E', 0x06, len)
}
pub const fn eviocgprop(len: usize) -> u64 {
    ioc(IOC_READ, b'E', 0x09, len)
}
pub const fn eviocgmtslots(len: usize) -> u64 {
    ioc(IOC_READ, b'E', 0x0a, len)
}
pub const fn eviocgkey(len: usize) -> u64 {
    ioc(IOC_READ, b'E', 0x18, len)
}
pub const fn eviocgbit(ev: u16, len: usize) -> u64 {
    ioc(IOC_READ, b'E', 0x20 + ev as u64, len)
}
pub const fn eviocgabs(abs: u16) -> u64 {
    ioc(IOC_READ, b'E', 0x40 + abs as u64, 24)
}
pub const EVIOCSCLOCKID: u64 = ioc(IOC_WRITE, b'E', 0xa0, 4);

pub const UI_DEV_CREATE: u64 = ioc(0, b'U', 1, 0);
pub const UI_DEV_DESTROY: u64 = ioc(0, b'U', 2, 0);
pub const UI_SET_EVBIT: u64 = ioc(IOC_WRITE, b'U', 100, 4);
pub const UI_SET_KEYBIT: u64 = ioc(IOC_WRITE, b'U', 101, 4);
pub const UI_SET_ABSBIT: u64 = ioc(IOC_WRITE, b'U', 103, 4);
pub const UI_SET_PROPBIT: u64 = ioc(IOC_WRITE, b'U', 110, 4);

/// The kernel's `struct input_event` on 64-bit (timeval of two longs): 24 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RawEvent {
    pub sec: i64,
    pub usec: i64,
    pub ty: u16,
    pub code: u16,
    pub value: i32,
}

pub const EVENT_SIZE: usize = 24;

impl RawEvent {
    pub fn new(ty: u16, code: u16, value: i32) -> Self {
        Self { ty, code, value, ..Self::default() }
    }
    /// One event as the kernel writes it: exactly [`EVENT_SIZE`] bytes, so no place in it can be missing.
    pub fn parse(b: &[u8; EVENT_SIZE]) -> Self {
        let [s0, s1, s2, s3, s4, s5, s6, s7, u0, u1, u2, u3, u4, u5, u6, u7, t0, t1, c0, c1, v0, v1, v2, v3] = *b;
        Self {
            sec: i64::from_ne_bytes([s0, s1, s2, s3, s4, s5, s6, s7]),
            usec: i64::from_ne_bytes([u0, u1, u2, u3, u4, u5, u6, u7]),
            ty: u16::from_ne_bytes([t0, t1]),
            code: u16::from_ne_bytes([c0, c1]),
            value: i32::from_ne_bytes([v0, v1, v2, v3]),
        }
    }
    pub fn bytes(&self) -> [u8; EVENT_SIZE] {
        let mut b = [0u8; EVENT_SIZE];
        b[0..8].copy_from_slice(&self.sec.to_ne_bytes());
        b[8..16].copy_from_slice(&self.usec.to_ne_bytes());
        b[16..18].copy_from_slice(&self.ty.to_ne_bytes());
        b[18..20].copy_from_slice(&self.code.to_ne_bytes());
        b[20..24].copy_from_slice(&self.value.to_ne_bytes());
        b
    }
    pub fn time_ns(&self) -> u64 {
        (self.sec as u64).wrapping_mul(1_000_000_000).wrapping_add(self.usec as u64 * 1000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ioctl_numbers_match_the_kernel() {
        assert_eq!(eviocgabs(ABS_MT_POSITION_X), 0x8018_4575);
        assert_eq!(eviocgbit(EV_ABS, 8), 0x8008_4523);
        assert_eq!(EVIOCSCLOCKID, 0x4004_45a0);
        assert_eq!(UI_DEV_CREATE, 0x5501);
        assert_eq!(UI_SET_EVBIT, 0x4004_5564);
    }

    #[test]
    fn event_roundtrip() {
        let e = RawEvent { sec: 3, usec: 5, ty: EV_ABS, code: ABS_MT_SLOT, value: -1 };
        assert_eq!(RawEvent::parse(&e.bytes()), e);
        assert_eq!(e.time_ns(), 3_000_005_000);
        assert_eq!(key_code("power"), Some(116));
        assert_eq!(key_code("42"), Some(42));
        assert_eq!(key_name(114), "volumedown");
    }
}
