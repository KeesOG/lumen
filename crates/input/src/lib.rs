//! Lumen's input stack (D27). The compositor owns it: one `Input` backend read on its own thread. Backends:
//! `evdev` (every phone, Android vendor kernel or mainline: touch and keys always reach userspace through evdev)
//! and `host` (the simulator window, tests). `uinput` makes virtual devices for injection (`lum tap`), and
//! `resample` gives frame-time touch positions.

// init links this crate: a panic here is a kernel panic (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

pub mod codes;
pub mod decode;
pub mod evdev;
pub mod resample;
mod steady;
pub mod uinput;

pub use decode::{Point, Protocol, Touch};
use std::io;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    Touch(Protocol),
    Keys,
    Switches,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Added {
        device: u16,
        name: String,
        path: String,
        class: Class,
        touch: Option<Touch>,
    },
    Removed {
        device: u16,
    },
    /// Every finger down on `device` now (empty: all lifted). Times are CLOCK_MONOTONIC ns.
    Touch {
        device: u16,
        time_ns: u64,
        points: Vec<Point>,
    },
    Key {
        device: u16,
        time_ns: u64,
        code: u16,
        down: bool,
    },
}

pub trait Input: Send {
    fn name(&self) -> &str;
    /// Events since the last call, waiting up to `timeout_ms` (-1: until there are some) when none are pending.
    fn wait(&mut self, timeout_ms: i32) -> io::Result<Vec<Event>>;
    /// An fd that is ready when `wait` has events, for a caller with its own event loop (it then calls
    /// `wait(0)`). None: this input has none, and is waited for on a thread of its own.
    ///
    /// On a phone a device that can wake it holds it awake from an event until the next `wait` after the one
    /// that returned it (EPOLLWAKEUP, for a caller with CAP_BLOCK_SUSPEND): call `wait(0)` again once the events
    /// are handled, and the phone cannot suspend with one of them unhandled.
    fn fd(&self) -> Option<std::os::fd::RawFd> {
        None
    }
}

/// The input of this device: evdev, with touch mapped onto a `display`-sized screen.
pub fn open(display: (u32, u32)) -> io::Result<Box<dyn Input>> {
    Ok(Box::new(evdev::Evdev::open(display)?))
}

/// Synthetic input for the simulator and tests: whatever is sent arrives in order.
pub struct Host {
    rx: Receiver<Event>,
}

impl Host {
    pub fn new() -> (Self, Sender<Event>) {
        let (tx, rx) = channel();
        (Self { rx }, tx)
    }
}

impl Input for Host {
    fn name(&self) -> &str {
        "host"
    }
    fn wait(&mut self, timeout_ms: i32) -> io::Result<Vec<Event>> {
        let first = if timeout_ms < 0 {
            self.rx.recv().ok()
        } else {
            match self.rx.recv_timeout(Duration::from_millis(timeout_ms as u64)) {
                Ok(e) => Some(e),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        };
        Ok(first.into_iter().chain(self.rx.try_iter()).collect())
    }
}

/// One line per event, for `lum input` and logs.
pub fn describe(e: &Event) -> String {
    let t = |ns: u64| format!("{}.{:06}", ns / 1_000_000_000, ns / 1000 % 1_000_000);
    match e {
        Event::Added { device, name, path, class, touch } => {
            let axes = touch.map_or(String::new(), |t| {
                format!(
                    " x {}..{} y {}..{}{}",
                    t.x.min,
                    t.x.max,
                    t.y.min,
                    t.y.max,
                    if t.pressure.is_some() { " pressure" } else { "" }
                )
            });
            format!("device {device} added: {path} \"{name}\" {class:?}{axes}")
        }
        Event::Removed { device } => format!("device {device} removed"),
        Event::Touch { device, time_ns, points } if points.is_empty() => {
            format!("{} touch dev{device} up", t(*time_ns))
        }
        Event::Touch { device, time_ns, points } => {
            let p: Vec<String> =
                points.iter().map(|p| format!("#{} {:.1},{:.1} p{:.2}", p.id, p.x, p.y, p.pressure)).collect();
            format!("{} touch dev{device} {}", t(*time_ns), p.join(" "))
        }
        Event::Key { device, time_ns, code, down } => {
            format!("{} key dev{device} {} {}", t(*time_ns), codes::key_name(*code), if *down { "down" } else { "up" })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_backend_delivers_in_order() {
        let (mut h, tx) = Host::new();
        tx.send(Event::Key { device: 0, time_ns: 1, code: 116, down: true }).unwrap();
        tx.send(Event::Key { device: 0, time_ns: 2, code: 116, down: false }).unwrap();
        let got = h.wait(10).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(describe(&got[0]), "0.000000 key dev0 power down");
        assert!(h.wait(1).unwrap().is_empty());
    }
}
