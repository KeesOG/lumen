//! What the phone's input devices reported, decoded by the D27 stack: lumd reads all of them from the start and
//! keeps the recent events, like the kernel log. So a tap and the question "what did the phone receive?" can be
//! two separate requests (the USB bridge serves one host program at a time; MCP tool calls come one by one).

use std::collections::VecDeque;
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;

const KEEP: usize = 4096;

struct Ring {
    seq: u64,                            // number of the next event
    lines: VecDeque<(u64, u64, String)>, // (seq, CLOCK_MONOTONIC ns, line)
}

static RING: Mutex<Ring> = Mutex::new(Ring { seq: 0, lines: VecDeque::new() });
static NEW: Condvar = Condvar::new();

fn push(time_ns: u64, line: String) {
    let mut r = RING.lock().unwrap_or_else(|p| p.into_inner());
    let seq = r.seq;
    r.seq += 1;
    if r.lines.len() == KEEP {
        r.lines.pop_front();
    }
    r.lines.push_back((seq, time_ns, line));
    NEW.notify_all();
}

/// Starts the reader thread (after inject::init, though later devices are found anyway).
pub fn start() {
    let size = match display::size() {
        Ok(s) => s,
        Err(e) => return crate::log(&format!("input events: display size: {e}")),
    };
    let mut inp = match input::open(size) {
        Ok(i) => i,
        Err(e) => return crate::log(&format!("input events: {e}")),
    };
    push(lsys::monotonic_ns(), format!("display {}x{}", size.0, size.1));
    thread::spawn(move || {
        loop {
            match inp.wait(-1) {
                Ok(evs) => {
                    for e in evs {
                        let t = match &e {
                            input::Event::Touch { time_ns, .. } | input::Event::Key { time_ns, .. } => *time_ns,
                            _ => lsys::monotonic_ns(),
                        };
                        push(t, input::describe(&e));
                    }
                }
                Err(e) => return crate::log(&format!("input events: {e}")),
            }
        }
    });
}

/// Events of the last `recent` ns (devices are always included, so lines can be read), then — while `live()` —
/// new ones as they come. `emit` returns false to stop.
pub fn follow(recent: u64, live: &dyn Fn() -> bool, emit: &mut dyn FnMut(&str) -> bool) {
    let since = lsys::monotonic_ns().saturating_sub(recent);
    let (mut next, text) = {
        let r = RING.lock().unwrap_or_else(|p| p.into_inner());
        let mut text = String::new();
        for (_, t, line) in &r.lines {
            if *t >= since || line.starts_with("device ") || line.starts_with("display ") {
                text.push_str(line);
                text.push('\n');
            }
        }
        (r.seq, text)
    };
    // Sent outside the lock: a slow host must not hold up the reader.
    if !text.is_empty() && !emit(&text) {
        return;
    }
    while live() {
        let r = RING.lock().unwrap_or_else(|p| p.into_inner());
        let (r, _) =
            NEW.wait_timeout_while(r, Duration::from_millis(200), |r| r.seq == next).unwrap_or_else(|p| p.into_inner());
        let text: String = r.lines.iter().filter(|(s, ..)| *s >= next).map(|(_, _, l)| format!("{l}\n")).collect();
        next = r.seq;
        drop(r);
        if !text.is_empty() && !emit(&text) {
            return;
        }
    }
}
