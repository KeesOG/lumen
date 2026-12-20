//! The kernel's own Wi-Fi interface (generic netlink family `nl80211`), the same on every phone whose driver
//! is a cfg80211 one (W2, D120): here, what a radio says it can be woken by while the phone sleeps.
//!
//! Replies are the kernel's, built from what a maker's driver registered: read with checked parsing only.
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use std::io::{self, Read, Write};

const NLMSG_ERROR: u16 = 2;
const NLMSG_DONE: u16 = 3;
const NLM_F_REQUEST: u16 = 1;
const NLM_F_DUMP: u16 = 0x300;
/// The controller family, which names the others.
const GENL_ID_CTRL: u16 = 0x10;
const CTRL_CMD_GETFAMILY: u8 = 3;
const CTRL_ATTR_FAMILY_ID: u16 = 1;
const CTRL_ATTR_FAMILY_NAME: u16 = 2;

const CMD_GET_WIPHY: u8 = 1;
const ATTR_WIPHY: u16 = 1;
const ATTR_WIPHY_NAME: u16 = 2;
const ATTR_WOWLAN_TRIGGERS_SUPPORTED: u16 = 118;
const ATTR_SPLIT_WIPHY_DUMP: u16 = 174;

/// What may wake the phone, as `enum nl80211_wowlan_triggers` numbers them.
pub const TRIGGERS: [(u16, &str); 9] = [
    (1, "any packet"),
    (2, "the link ending"),
    (3, "a magic packet"),
    (4, "packets matching a pattern"),
    (5, "group key renewal while asleep"),
    (6, "a failed group key renewal"),
    (7, "an identity request"),
    (8, "a four-way handshake"),
    (9, "the radio switch released"),
];
const TRIG_PKT_PATTERN: u16 = 4;

/// One radio and what its driver says may wake the phone.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Radio {
    pub index: u32,
    pub name: String,
    /// None: the driver offers no wake-on-wireless at all.
    pub wake: Option<Wake>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wake {
    /// Trigger numbers the driver supports ([`TRIGGERS`]).
    pub triggers: Vec<u16>,
    /// For patterns: how many, and their shortest and longest length.
    pub patterns: Option<(u32, u32, u32)>,
}

/// The attributes in `b`: (type without its flag bits, payload). Stops at the first one that does not fit.
pub fn attrs(mut b: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let len = usize::from(u16::from_ne_bytes(b.get(..2)?.try_into().ok()?));
        let kind = u16::from_ne_bytes(b.get(2..4)?.try_into().ok()?) & 0x3fff;
        let payload = b.get(4..len)?;
        b = b.get(len.checked_next_multiple_of(4)?..).unwrap_or_default();
        Some((kind, payload))
    })
}

fn attr(out: &mut Vec<u8>, kind: u16, payload: &[u8]) {
    let len = u16::try_from(payload.len().saturating_add(4)).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_ne_bytes());
    out.extend_from_slice(&kind.to_ne_bytes());
    out.extend_from_slice(payload);
    out.resize(out.len().next_multiple_of(4), 0);
}

/// A request: the netlink header, the generic header (command, version 1), the attributes.
fn request(family: u16, flags: u16, cmd: u8, attributes: &[u8]) -> Vec<u8> {
    let len = u32::try_from(attributes.len().saturating_add(20)).unwrap_or(u32::MAX);
    let mut m = Vec::with_capacity(len as usize);
    m.extend_from_slice(&len.to_ne_bytes());
    m.extend_from_slice(&family.to_ne_bytes());
    m.extend_from_slice(&(flags | NLM_F_REQUEST).to_ne_bytes());
    m.extend_from_slice(&1u32.to_ne_bytes()); // sequence
    m.extend_from_slice(&0u32.to_ne_bytes()); // port: the kernel's to give
    m.extend_from_slice(&[cmd, 1, 0, 0]);
    m.extend_from_slice(attributes);
    m
}

/// One step through a datagram of replies.
#[derive(Debug, PartialEq, Eq)]
enum Reply<'a> {
    /// A message of `kind` with the bytes after the generic header.
    Message(u16, &'a [u8]),
    Done,
    /// The kernel's errno (0: an acknowledgement).
    Error(i32),
}

/// The messages in one datagram. Stops at the first that does not fit.
fn replies(mut b: &[u8]) -> impl Iterator<Item = Reply<'_>> {
    std::iter::from_fn(move || {
        let len = usize::try_from(u32::from_ne_bytes(b.get(..4)?.try_into().ok()?)).ok()?;
        let kind = u16::from_ne_bytes(b.get(4..6)?.try_into().ok()?);
        let body = b.get(16..len)?;
        b = b.get(len.checked_next_multiple_of(4)?..).unwrap_or_default();
        Some(match kind {
            NLMSG_DONE => Reply::Done,
            NLMSG_ERROR => Reply::Error(i32::from_ne_bytes(body.get(..4)?.try_into().ok()?)),
            k => Reply::Message(k, body.get(4..)?),
        })
    })
}

fn u32_of(b: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(..4)?.try_into().ok()?))
}

/// What one "this is a radio" message says, added to `r` (a split dump sends a radio in several messages).
fn radio_part(r: &mut Radio, body: &[u8]) {
    for (kind, v) in attrs(body) {
        match kind {
            ATTR_WIPHY => r.index = u32_of(v).unwrap_or(r.index),
            ATTR_WIPHY_NAME => {
                r.name = String::from_utf8_lossy(v.split(|b| *b == 0).next().unwrap_or_default()).into_owned();
            }
            ATTR_WOWLAN_TRIGGERS_SUPPORTED => {
                let mut wake = Wake::default();
                for (t, tv) in attrs(v) {
                    wake.triggers.push(t);
                    if t == TRIG_PKT_PATTERN {
                        // struct nl80211_pattern_support: max_patterns, min_pattern_len, max_pattern_len, …
                        let word = |at: usize| tv.get(at..).and_then(u32_of);
                        wake.patterns = word(0).zip(word(4)).zip(word(8)).map(|((n, min), max)| (n, min, max));
                    }
                }
                wake.triggers.sort_unstable();
                wake.triggers.dedup();
                r.wake = Some(wake);
            }
            _ => {}
        }
    }
}

/// The radio index a message is about, if it names one.
fn index_of(body: &[u8]) -> Option<u32> {
    attrs(body).find(|(k, _)| *k == ATTR_WIPHY).and_then(|(_, v)| u32_of(v))
}

/// A connection to the kernel's generic netlink.
pub struct Link(std::fs::File);

impl Link {
    pub fn open() -> io::Result<Link> {
        Ok(Link(std::fs::File::from(lsys::generic_netlink_socket()?)))
    }

    /// Sends `req` and hands every reply message to `each` until the kernel says it is done.
    fn ask(&mut self, req: &[u8], dump: bool, mut each: impl FnMut(u16, &[u8])) -> io::Result<()> {
        self.0.write_all(req)?;
        let mut buf = vec![0u8; 32 * 1024];
        loop {
            let n = self.0.read(&mut buf)?;
            let mut any = false;
            for r in replies(buf.get(..n).unwrap_or_default()) {
                any = true;
                match r {
                    Reply::Done | Reply::Error(0) => return Ok(()),
                    Reply::Error(e) => return Err(io::Error::from_raw_os_error(e.saturating_neg())),
                    Reply::Message(kind, body) => each(kind, body),
                }
            }
            if !any {
                return Err(io::Error::other("a reply that is no netlink message"));
            }
            if !dump {
                return Ok(());
            }
        }
    }

    /// The number the kernel gave family `name` (e.g. `nl80211`); an error when it has none (no such driver).
    pub fn family(&mut self, name: &str) -> io::Result<u16> {
        let mut a = Vec::new();
        attr(&mut a, CTRL_ATTR_FAMILY_NAME, &[name.as_bytes(), &[0]].concat());
        let mut id = None;
        self.ask(&request(GENL_ID_CTRL, 0, CTRL_CMD_GETFAMILY, &a), false, |_, body| {
            let found = attrs(body).find(|(k, _)| *k == CTRL_ATTR_FAMILY_ID);
            id = found.and_then(|(_, v)| Some(u16::from_ne_bytes(v.get(..2)?.try_into().ok()?))).or(id);
        })?;
        id.ok_or_else(|| io::Error::other(format!("the kernel named no family {name}")))
    }

    /// Every radio, with what may wake the phone through it.
    pub fn radios(&mut self) -> io::Result<Vec<Radio>> {
        let family = self.family("nl80211")?;
        let mut a = Vec::new();
        attr(&mut a, ATTR_SPLIT_WIPHY_DUMP, &[]);
        let mut out: Vec<Radio> = Vec::new();
        self.ask(&request(family, NLM_F_DUMP, CMD_GET_WIPHY, &a), true, |kind, body| {
            if kind != family {
                return;
            }
            let Some(index) = index_of(body) else { return };
            if out.last().is_none_or(|r| r.index != index) {
                out.push(Radio { index, ..Radio::default() });
            }
            if let Some(r) = out.last_mut() {
                radio_part(r, body);
            }
        })?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u16, body: &[u8]) -> Vec<u8> {
        let mut m = ((16 + body.len()) as u32).to_ne_bytes().to_vec();
        m.extend_from_slice(&kind.to_ne_bytes());
        m.extend_from_slice(&[0; 10]);
        m.extend_from_slice(body);
        m.resize(m.len().next_multiple_of(4), 0);
        m
    }

    fn radio_message(index: u32, with: &[u8]) -> Vec<u8> {
        let mut a = vec![1, 1, 0, 0]; // generic header
        attr(&mut a, ATTR_WIPHY, &index.to_ne_bytes());
        a.extend_from_slice(with);
        message(28, &a)
    }

    #[test]
    fn a_radio_is_read_from_its_messages() {
        let mut name = Vec::new();
        attr(&mut name, ATTR_WIPHY_NAME, b"phy0\0");
        let mut triggers = Vec::new();
        attr(&mut triggers, 2, &[]);
        attr(&mut triggers, 1, &[]);
        let support: Vec<u8> = [8u32, 1, 128, 0].iter().flat_map(|w| w.to_ne_bytes()).collect();
        attr(&mut triggers, TRIG_PKT_PATTERN, &support);
        let mut wake = Vec::new();
        attr(&mut wake, ATTR_WOWLAN_TRIGGERS_SUPPORTED | 0x8000, &triggers); // the nested flag is masked off
        let all =
            [radio_message(0, &name), radio_message(0, &wake), radio_message(1, &[]), message(NLMSG_DONE, &[0; 4])]
                .concat();
        let mut out: Vec<Radio> = Vec::new();
        let mut done = false;
        for r in replies(&all) {
            match r {
                Reply::Message(28, body) => {
                    let index = index_of(body).unwrap();
                    if out.last().is_none_or(|r| r.index != index) {
                        out.push(Radio { index, ..Radio::default() });
                    }
                    radio_part(out.last_mut().unwrap(), body);
                }
                Reply::Done => done = true,
                r => panic!("{r:?}"),
            }
        }
        assert!(done);
        let wake = Wake { triggers: vec![1, 2, 4], patterns: Some((8, 1, 128)) };
        assert_eq!(
            out,
            [
                Radio { index: 0, name: "phy0".into(), wake: Some(wake) },
                Radio { index: 1, name: String::new(), wake: None }
            ]
        );
    }

    #[test]
    fn requests_have_the_kernels_layout() {
        let mut a = Vec::new();
        attr(&mut a, CTRL_ATTR_FAMILY_NAME, b"nl80211\0");
        assert_eq!(a.len(), 12);
        let r = request(GENL_ID_CTRL, 0, CTRL_CMD_GETFAMILY, &a);
        assert_eq!(r.len(), 32);
        assert_eq!(r[..4], 32u32.to_ne_bytes());
        assert_eq!(r[4..6], GENL_ID_CTRL.to_ne_bytes());
        assert_eq!(r[6..8], NLM_F_REQUEST.to_ne_bytes());
        assert_eq!(r[16..20], [CTRL_CMD_GETFAMILY, 1, 0, 0]);
        assert_eq!(attrs(&r[20..]).collect::<Vec<_>>(), [(CTRL_ATTR_FAMILY_NAME, &b"nl80211\0"[..])]);
    }

    #[test]
    fn broken_replies_end_quietly() {
        let good = radio_message(3, &[]);
        for n in 0..good.len() {
            // Cut anywhere: no message, never a read past the end.
            assert_eq!(replies(&good[..n]).count(), 0, "cut at {n}");
        }
        // A length smaller than a header, larger than the datagram, an error without its number.
        let mut short = good.clone();
        short[..4].copy_from_slice(&8u32.to_ne_bytes());
        assert_eq!(replies(&short).count(), 0);
        let mut long = good.clone();
        long[..4].copy_from_slice(&u32::MAX.to_ne_bytes());
        assert_eq!(replies(&long).count(), 0);
        assert_eq!(replies(&message(NLMSG_ERROR, &[1, 2])).count(), 0);
        assert_eq!(replies(&message(NLMSG_ERROR, &(-19i32).to_ne_bytes())).collect::<Vec<_>>(), [Reply::Error(-19)]);
        // Attributes: a zero or short length, a length past the end, a pattern record cut short.
        assert_eq!(attrs(&[0, 0, 1, 0]).count(), 0);
        assert_eq!(attrs(&[3, 0, 1, 0]).count(), 0);
        assert_eq!(attrs(&[200, 0, 1, 0, 9]).count(), 0);
        let mut triggers = Vec::new();
        attr(&mut triggers, TRIG_PKT_PATTERN, &[1, 2, 3]);
        let mut wake = Vec::new();
        attr(&mut wake, ATTR_WOWLAN_TRIGGERS_SUPPORTED, &triggers);
        let mut r = Radio::default();
        radio_part(&mut r, &wake);
        assert_eq!(r.wake, Some(Wake { triggers: vec![4], patterns: None }));
        // Bytes of every value through both readers.
        for seed in 0..500u32 {
            let junk: Vec<u8> =
                (0..97).map(|i| (seed.wrapping_mul(2654435761).rotate_left(i % 31) >> (i % 7)) as u8).collect();
            for r in replies(&junk) {
                if let Reply::Message(_, body) = r {
                    radio_part(&mut Radio::default(), body);
                }
            }
            radio_part(&mut Radio::default(), &junk);
        }
    }
}
