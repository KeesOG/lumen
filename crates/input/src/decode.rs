//! Turns one evdev device's raw events into touch frames and key presses. Pure (no I/O), so it is tested on
//! recorded event streams. Every device difference comes from its reported capabilities (D18): which multitouch
//! protocol, axis ranges, pressure; nothing is assumed per phone.

use crate::codes::*;

/// An axis range as the kernel reports it (EVIOCGABS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Axis {
    pub min: i32,
    pub max: i32,
}

impl Axis {
    /// `v` on this axis → 0..size (pixels of the display the panel covers). In i64: a uinput device's creator
    /// picks its ranges, so `max - min + 1` may not fit an i32.
    fn map(&self, v: i32, size: f32) -> f32 {
        (v as i64 - self.min as i64) as f32 * size / (self.max as i64 - self.min as i64 + 1).max(1) as f32
    }

    /// `v` on this axis → 0..1.
    fn unit(&self, v: i32) -> f32 {
        ((v as i64 - self.min as i64) as f32 / (self.max as i64 - self.min as i64).max(1) as f32).clamp(0.0, 1.0)
    }
}

/// How a touchscreen reports contacts (Documentation/input/multi-touch-protocol.rst).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protocol {
    /// Slots (ABS_MT_SLOT): the kernel tracks contacts; only changes are sent.
    B,
    /// Anonymous contacts, all of them every frame, each ended by SYN_MT_REPORT.
    A,
    /// One contact on ABS_X/Y while BTN_TOUCH is down (old single-touch panels).
    Single,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Touch {
    pub protocol: Protocol,
    pub x: Axis,
    pub y: Axis,
    pub pressure: Option<Axis>,
}

/// One finger on the screen, in display pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// Stable while the finger stays down (the kernel's tracking id where the device has one).
    pub id: u32,
    pub x: f32,
    pub y: f32,
    /// 0..1; 1 where the device reports no pressure.
    pub pressure: f32,
}

#[derive(Debug, PartialEq)]
pub enum Output {
    /// Every finger down after this report (empty: all lifted).
    Touch(Vec<Point>),
    Key {
        code: u16,
        down: bool,
    },
    /// The kernel dropped events (buffer overrun): the reader must call `resync` with the device's current state.
    Resync,
}

/// What the kernel holds for a touch device. It sends a value only when it differs from the one it holds, so a
/// reader that opens the device later (or lost events) starts from these: else a finger landing where the last one
/// lifted (the same point tapped twice, by a hand or by injection) arrives with no position.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Held {
    /// Protocol B: the current slot (EVIOCGABS ABS_MT_SLOT) and per slot (tracking id, x, y) (EVIOCGMTSLOTS).
    pub slot: i32,
    pub slots: Vec<(i32, i32, i32)>,
    /// Single touch: x, y, pressure (EVIOCGABS) and BTN_TOUCH down (EVIOCGKEY).
    pub single: (i32, i32, i32),
    pub touching: bool,
}

#[derive(Clone, Copy, Default)]
struct Contact {
    id: i32, // -1: free
    x: i32,
    y: i32,
    p: i32,
    has_pos: bool,
}

const FREE: Contact = Contact { id: -1, x: 0, y: 0, p: 0, has_pos: false };

/// Slots kept per device at most. The count comes from the device (a uinput device's creator picks it), so it is
/// bounded before anything is sized by it; slots past this share the last one (no hand has more fingers).
pub const MAX_SLOTS: usize = 64;

pub struct Decoder {
    touch: Option<Touch>,
    size: (f32, f32),
    slots: Vec<Contact>, // protocol B
    slot: usize,
    pending: Vec<Contact>, // protocol A: contacts of the report being read
    cur: Contact,          // protocol A: the contact being read; Single: the one contact
    btn_touch: bool,
    dropped: bool,
    touched: bool, // something touch-related changed since the last report
}

impl Decoder {
    /// `touch`: None for key-only devices. `display`: width, height in pixels the panel maps onto.
    pub fn new(touch: Option<Touch>, display: (u32, u32), slots: usize) -> Self {
        Self {
            touch,
            size: (display.0 as f32, display.1 as f32),
            slots: vec![FREE; slots.clamp(1, MAX_SLOTS)],
            slot: 0,
            pending: Vec::new(),
            cur: FREE,
            btn_touch: false,
            dropped: false,
            touched: false,
        }
    }

    pub fn feed(&mut self, e: RawEvent) -> Option<Output> {
        if self.dropped {
            // Everything up to the next report is incomplete.
            if e.ty == EV_SYN && e.code == SYN_REPORT {
                self.dropped = false;
                return Some(Output::Resync);
            }
            return None;
        }
        match (e.ty, e.code) {
            (EV_SYN, SYN_DROPPED) => {
                self.dropped = true;
                None
            }
            (EV_SYN, SYN_MT_REPORT) => {
                if self.cur.has_pos {
                    self.pending.push(self.cur);
                }
                self.cur = FREE;
                self.touched = true;
                None
            }
            (EV_SYN, SYN_REPORT) => self.report(),
            (EV_KEY, BTN_TOUCH) if self.touch.is_some() => {
                self.btn_touch = e.value != 0;
                self.touched = true;
                None
            }
            // Tool and digitizer buttons of a touchscreen describe the contact, not a key.
            (EV_KEY, 0x140..=0x14f) if self.touch.is_some() => None,
            (EV_KEY, code) => (e.value != 2).then_some(Output::Key { code, down: e.value != 0 }),
            (EV_ABS, code) if self.touch.is_some() => {
                self.abs(code, e.value);
                None
            }
            _ => None,
        }
    }

    fn abs(&mut self, code: u16, v: i32) {
        let Some(t) = self.touch else { return };
        self.touched = true;
        match t.protocol {
            Protocol::B => {
                if code == ABS_MT_SLOT {
                    self.slot = (v.max(0) as usize).min(self.slots.len().saturating_sub(1));
                    return;
                }
                let Some(c) = self.slots.get_mut(self.slot) else { return };
                match code {
                    // Lifted: only the contact ends. The kernel keeps the slot's other values and sends a new contact
                    // in this slot only those that differ, so a finger landing where (or level with where) the last
                    // one lifted arrives with no position of its own: it is the one kept here.
                    ABS_MT_TRACKING_ID if v < 0 => c.id = -1,
                    ABS_MT_TRACKING_ID => c.id = v,
                    ABS_MT_POSITION_X => (c.x, c.has_pos) = (v, true),
                    ABS_MT_POSITION_Y => (c.y, c.has_pos) = (v, true),
                    ABS_MT_PRESSURE => c.p = v,
                    _ => {}
                }
            }
            Protocol::A => match code {
                ABS_MT_TRACKING_ID => self.cur.id = v,
                ABS_MT_POSITION_X => (self.cur.x, self.cur.has_pos) = (v, true),
                ABS_MT_POSITION_Y => (self.cur.y, self.cur.has_pos) = (v, true),
                ABS_MT_PRESSURE => self.cur.p = v,
                _ => {}
            },
            Protocol::Single => match code {
                ABS_X => (self.cur.x, self.cur.has_pos) = (v, true),
                ABS_Y => (self.cur.y, self.cur.has_pos) = (v, true),
                ABS_PRESSURE => self.cur.p = v,
                _ => {}
            },
        }
    }

    fn report(&mut self) -> Option<Output> {
        let t = self.touch?;
        if !std::mem::take(&mut self.touched) {
            return None;
        }
        let contacts: Vec<(u32, Contact)> = match t.protocol {
            Protocol::B => self.slots.iter().filter(|c| c.id >= 0 && c.has_pos).map(|c| (c.id as u32, *c)).collect(),
            Protocol::A => {
                // A contact not closed by SYN_MT_REPORT still counts (some drivers omit it for one finger).
                if self.cur.has_pos {
                    self.pending.push(self.cur);
                }
                self.cur = FREE;
                // An empty report means every finger lifted. Without tracking ids, contacts are numbered in order.
                let all = std::mem::take(&mut self.pending);
                all.into_iter().enumerate().map(|(i, c)| (if c.id >= 0 { c.id as u32 } else { i as u32 }, c)).collect()
            }
            Protocol::Single => {
                if self.btn_touch && self.cur.has_pos {
                    vec![(0, self.cur)]
                } else {
                    Vec::new()
                }
            }
        };
        let points = contacts
            .into_iter()
            .map(|(id, c)| Point {
                id,
                x: t.x.map(c.x, self.size.0),
                y: t.y.map(c.y, self.size.1),
                pressure: t.pressure.map_or(1.0, |p| p.unit(c.p)),
            })
            .collect();
        Some(Output::Touch(points))
    }

    /// Takes the kernel's state as its own: every slot keeps its position, free or not (the kernel keeps it too).
    fn take(&mut self, h: &Held) {
        let Some(t) = self.touch else { return };
        match t.protocol {
            Protocol::B => {
                for (c, &(id, x, y)) in self.slots.iter_mut().zip(&h.slots) {
                    *c = Contact { id: id.max(-1), x, y, p: c.p, has_pos: true };
                }
                self.slot = (h.slot.max(0) as usize).min(self.slots.len().saturating_sub(1));
            }
            Protocol::A => self.cur = FREE,
            Protocol::Single => {
                let (x, y, p) = h.single;
                self.cur = Contact { id: -1, x, y, p, has_pos: true };
                self.btn_touch = h.touching;
            }
        }
        self.pending.clear();
    }

    /// The device as it is when opened: nothing is reported (a finger already down shows with its next report).
    pub fn seed(&mut self, h: &Held) {
        self.take(h);
        self.touched = false;
    }

    /// The state after SYN_DROPPED, read from the device: reported at once.
    pub fn resync(&mut self, h: &Held) -> Option<Output> {
        self.take(h);
        self.touched = true;
        self.report()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(ty: u16, code: u16, value: i32) -> RawEvent {
        RawEvent::new(ty, code, value)
    }
    fn run(d: &mut Decoder, evs: &[(u16, u16, i32)]) -> Vec<Output> {
        evs.iter().filter_map(|&(t, c, v)| d.feed(ev(t, c, v))).collect()
    }
    const SYN: (u16, u16, i32) = (EV_SYN, SYN_REPORT, 0);

    fn panel(protocol: Protocol) -> Touch {
        // A panel with twice the display's resolution, as many phones have.
        Touch { protocol, x: Axis { min: 0, max: 1439 }, y: Axis { min: 0, max: 3119 }, pressure: None }
    }

    #[test]
    fn device_chosen_ranges_cannot_overflow_or_oversize() {
        let wide = Axis { min: i32::MIN, max: i32::MAX };
        assert!((wide.map(i32::MAX, 720.0) - 720.0).abs() < 1.0);
        assert_eq!(wide.unit(i32::MIN), 0.0);
        let d = Decoder::new(None, (720, 1560), usize::MAX);
        assert_eq!(d.slots.len(), MAX_SLOTS);
    }

    #[test]
    fn protocol_b_a_new_contact_keeps_the_slot_values_the_kernel_did_not_resend() {
        let mut d = Decoder::new(Some(panel(Protocol::B)), (720, 1560), 10);
        let out = run(
            &mut d,
            &[
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, 1),
                (EV_ABS, ABS_MT_POSITION_X, 200),
                (EV_ABS, ABS_MT_POSITION_Y, 400),
                SYN,
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                SYN,
                // The same place again: the kernel sends no position at all.
                (EV_ABS, ABS_MT_TRACKING_ID, 2),
                SYN,
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                SYN,
                // Straight below: only y.
                (EV_ABS, ABS_MT_TRACKING_ID, 3),
                (EV_ABS, ABS_MT_POSITION_Y, 600),
                SYN,
            ],
        );
        let p = |id, x, y| Point { id, x, y, pressure: 1.0 };
        assert_eq!(
            out,
            [
                Output::Touch(vec![p(1, 100.0, 200.0)]),
                Output::Touch(vec![]),
                Output::Touch(vec![p(2, 100.0, 200.0)]),
                Output::Touch(vec![]),
                Output::Touch(vec![p(3, 100.0, 300.0)]),
            ]
        );
    }

    #[test]
    fn protocol_b_two_fingers() {
        let mut d = Decoder::new(Some(panel(Protocol::B)), (720, 1560), 10);
        let out = run(
            &mut d,
            &[
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_TRACKING_ID, 45),
                (EV_ABS, ABS_MT_POSITION_X, 200),
                (EV_ABS, ABS_MT_POSITION_Y, 400),
                (EV_KEY, BTN_TOUCH, 1),
                SYN,
                (EV_ABS, ABS_MT_SLOT, 1),
                (EV_ABS, ABS_MT_TRACKING_ID, 46),
                (EV_ABS, ABS_MT_POSITION_X, 1000),
                (EV_ABS, ABS_MT_POSITION_Y, 3000),
                SYN,
                (EV_ABS, ABS_MT_SLOT, 0),
                (EV_ABS, ABS_MT_POSITION_X, 220), // only the change is sent; y stays
                SYN,
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                SYN,
                (EV_ABS, ABS_MT_SLOT, 1),
                (EV_ABS, ABS_MT_TRACKING_ID, -1),
                (EV_KEY, BTN_TOUCH, 0),
                SYN,
            ],
        );
        let p = |id, x, y| Point { id, x, y, pressure: 1.0 };
        assert_eq!(
            out,
            [
                Output::Touch(vec![p(45, 100.0, 200.0)]),
                Output::Touch(vec![p(45, 100.0, 200.0), p(46, 500.0, 1500.0)]),
                Output::Touch(vec![p(45, 110.0, 200.0), p(46, 500.0, 1500.0)]),
                Output::Touch(vec![p(46, 500.0, 1500.0)]),
                Output::Touch(vec![]),
            ]
        );
    }

    #[test]
    fn protocol_a_contacts_and_lift() {
        let mut d = Decoder::new(Some(panel(Protocol::A)), (720, 1560), 1);
        let out = run(
            &mut d,
            &[
                (EV_KEY, BTN_TOUCH, 1),
                (EV_ABS, ABS_MT_POSITION_X, 200),
                (EV_ABS, ABS_MT_POSITION_Y, 400),
                (EV_SYN, SYN_MT_REPORT, 0),
                (EV_ABS, ABS_MT_POSITION_X, 600),
                (EV_ABS, ABS_MT_POSITION_Y, 800),
                (EV_SYN, SYN_MT_REPORT, 0),
                SYN,
                (EV_KEY, BTN_TOUCH, 0),
                (EV_SYN, SYN_MT_REPORT, 0),
                SYN,
            ],
        );
        let p = |id, x, y| Point { id, x, y, pressure: 1.0 };
        assert_eq!(out, [Output::Touch(vec![p(0, 100.0, 200.0), p(1, 300.0, 400.0)]), Output::Touch(vec![])]);
    }

    #[test]
    fn single_touch_and_keys() {
        let mut d = Decoder::new(Some(panel(Protocol::Single)), (720, 1560), 1);
        let out = run(&mut d, &[(EV_ABS, ABS_X, 2), (EV_ABS, ABS_Y, 2), (EV_KEY, BTN_TOUCH, 1), SYN]);
        assert_eq!(out, [Output::Touch(vec![Point { id: 0, x: 1.0, y: 1.0, pressure: 1.0 }])]);
        let mut k = Decoder::new(None, (720, 1560), 1);
        let out = run(&mut k, &[(EV_KEY, 116, 1), SYN, (EV_KEY, 116, 2), (EV_KEY, 116, 0), SYN]);
        assert_eq!(out, [Output::Key { code: 116, down: true }, Output::Key { code: 116, down: false }]);
    }

    #[test]
    fn dropped_events_ask_for_resync() {
        let mut d = Decoder::new(Some(panel(Protocol::B)), (720, 1560), 2);
        let out = run(
            &mut d,
            &[(EV_SYN, SYN_DROPPED, 0), (EV_ABS, ABS_MT_POSITION_X, 5), SYN, (EV_ABS, ABS_MT_POSITION_X, 6)],
        );
        assert_eq!(out, [Output::Resync]);
        let r = d.resync(&Held { slots: vec![(7, 400, 800), (-1, 0, 0)], ..Default::default() });
        assert_eq!(r, Some(Output::Touch(vec![Point { id: 7, x: 200.0, y: 400.0, pressure: 1.0 }])));
    }

    /// A reader opened after the last touch: the kernel will not resend the position it holds.
    #[test]
    fn a_reader_opened_later_starts_from_what_the_kernel_holds() {
        let mut d = Decoder::new(Some(panel(Protocol::B)), (720, 1560), 4);
        d.seed(&Held {
            slot: 2,
            slots: vec![(-1, 0, 0), (-1, 0, 0), (-1, 1032, 80), (-1, 0, 0)],
            ..Default::default()
        });
        // The same point as the last touch, in the same slot: only a new tracking id comes.
        let out = run(&mut d, &[(EV_ABS, ABS_MT_TRACKING_ID, 9), SYN, (EV_ABS, ABS_MT_TRACKING_ID, -1), SYN]);
        assert_eq!(
            out,
            [Output::Touch(vec![Point { id: 9, x: 516.0, y: 40.0, pressure: 1.0 }]), Output::Touch(vec![])]
        );
        // Single touch: the axes held, and a contact already down.
        let mut s = Decoder::new(Some(panel(Protocol::Single)), (720, 1560), 1);
        s.seed(&Held { single: (1032, 80, 0), touching: false, ..Default::default() });
        let out = run(&mut s, &[(EV_KEY, BTN_TOUCH, 1), SYN]);
        assert_eq!(out, [Output::Touch(vec![Point { id: 0, x: 516.0, y: 40.0, pressure: 1.0 }])]);
        assert_eq!(run(&mut Decoder::new(Some(panel(Protocol::B)), (720, 1560), 2), &[SYN]), []);
    }
}
