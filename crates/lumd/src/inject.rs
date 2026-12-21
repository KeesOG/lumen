//! Input injection for developers and AI agents (D27): a virtual touchscreen the size of the display and a
//! virtual key device, made through uinput when lumd starts (so readers have them open before the first tap)
//! and gone when lumd ends (Ultra secure: no lumd, no injection).

use input::codes::key_code;
use input::uinput::{VirtualKeys, VirtualTouch};
use std::sync::Mutex;
use std::time::Duration;

struct Devices {
    touch: Result<VirtualTouch, String>,
    keys: Result<VirtualKeys, String>,
}

static DEVICES: Mutex<Option<Devices>> = Mutex::new(None);

/// Creates the virtual devices; failures are kept and reported to whoever asks for injection.
pub fn init() {
    let touch = display::size()
        .map_err(|e| format!("display size: {e}"))
        .and_then(|size| VirtualTouch::create("lumen virtual touch", size).map_err(|e| e.to_string()));
    let keys = VirtualKeys::create("lumen virtual keys").map_err(|e| e.to_string());
    match &touch {
        Ok(t) => crate::log(&format!("input: virtual touch {}x{}", t.size.0, t.size.1)),
        Err(e) => crate::log(&format!("input: no virtual touch: {e}")),
    }
    if let Err(e) = &keys {
        crate::log(&format!("input: no virtual keys: {e}"));
    }
    *DEVICES.lock().unwrap_or_else(|p| p.into_inner()) = Some(Devices { touch, keys });
}

fn num(s: &str) -> Result<f32, String> {
    s.parse::<f32>().ok().filter(|v| v.is_finite()).ok_or_else(|| format!("not a number: {s}"))
}

/// Runs one injection request (`tap x y [ms]`, `swipe x1 y1 x2 y2 [ms] [fits]`, `key name [down|up]`): Ok(summary).
/// Coordinates are display pixels. Requests are serialised: one gesture at a time, as with one finger.
pub fn run(words: &[&str]) -> Result<String, String> {
    let mut guard = DEVICES.lock().unwrap_or_else(|p| p.into_inner());
    let d = guard.as_mut().ok_or("input injection not started")?;
    let ms = |s: Option<&&str>, default: u64| -> Result<Duration, String> {
        s.map_or(Ok(default), |v| v.parse::<u64>().map_err(|_| format!("bad duration: {v}")))
            .map(|v| Duration::from_millis(v.clamp(1, 60_000)))
    };
    let io = |e: std::io::Error| e.to_string();
    match words {
        ["tap", x, y, rest @ ..] => {
            let t = d.touch.as_mut().map_err(|e| e.clone())?;
            let (x, y) = (num(x)?, num(y)?);
            t.tap(x, y, ms(rest.first(), 60)?).map_err(io)?;
            Ok(format!("tap {x},{y}"))
        }
        ["swipe", x1, y1, x2, y2, rest @ ..] => {
            let t = d.touch.as_mut().map_err(|e| e.clone())?;
            let (from, to) = ((num(x1)?, num(y1)?), (num(x2)?, num(y2)?));
            let fits = rest.last() == Some(&"fits");
            let dur = ms(rest.first().filter(|w| **w != "fits"), 300)?;
            // 120 Hz samples: the report rate of common phone panels.
            t.swipe(from, to, dur, Duration::from_micros(8333), fits).map_err(io)?;
            Ok(format!("swipe {},{} → {},{} in {} ms", from.0, from.1, to.0, to.1, dur.as_millis()))
        }
        ["key", name, rest @ ..] => {
            let k = d.keys.as_mut().map_err(|e| e.clone())?;
            let code = key_code(name).ok_or_else(|| format!("unknown key: {name}"))?;
            if !VirtualKeys::supports(code) {
                return Err(format!("key {name} ({code}) is not on the virtual key device"));
            }
            match rest.first().copied() {
                Some("down") => k.key(code, true).map_err(io)?,
                Some("up") => k.key(code, false).map_err(io)?,
                None => {
                    k.key(code, true).map_err(io)?;
                    std::thread::sleep(Duration::from_millis(50));
                    k.key(code, false).map_err(io)?;
                }
                Some(o) => return Err(format!("key: down or up, not {o}")),
            }
            Ok(format!("key {name}"))
        }
        _ => Err("usage: tap x y [ms] | swipe x1 y1 x2 y2 [ms] [fits] | key name [down|up]".into()),
    }
}
