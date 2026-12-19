//! Set-up mode (D105): this image keeps Lumen's programs on a partition of their own (D103), and the phone does
//! not hold the image the signed ramdisk names (a first start, or the partition was changed). Init makes the
//! partition if it is missing, hands the bridge a writable device of exactly its sectors, and waits until the
//! bridge says an image was written and proven. Init believes nothing of that: it then opens the partition the
//! only way it ever does, through dm-verity with the signed root, and goes back to waiting if that fails.
//!
//! The image comes from `lumen-install` (or `lum setup`) over USB. Attacker stopped: one at the USB port can send
//! what they like; only the named image is ever mounted.
//!
//! The phone's screen says what is happening the whole time ([`Shown`]): what the receiver reports is shown,
//! never acted on.

use std::fs;
use std::io::Read;
use std::process::Command;

use lumproto::setup_said as said;

use crate::{log, pinscreen::Painter, splash, storage};

/// Where the bridge reports to init (a pipe only init reads; made here).
pub const DONE: &str = "/dev/lumen-setup-done";
const BRIDGE: &str = "/lumen/lumd";

/// What the set-up screen shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shown {
    /// No computer has sent anything yet.
    Waiting,
    /// That many percent of the image arrived.
    Receiving(u8),
    /// All of it arrived; the storage is read back and checked.
    Checking,
    /// What came was not Lumen's programs image; waiting again.
    Refused,
    /// The image is on the phone and opens through dm-verity.
    Starting,
    /// Set-up cannot be done on this phone as it is.
    Failed,
}

impl Shown {
    /// The screen after the receiver said `byte`. Anything it should not say changes nothing.
    pub fn after(self, byte: u8) -> Shown {
        match byte {
            p if p <= said::FULL => Shown::Receiving(p),
            said::CHECKING => Shown::Checking,
            said::REFUSED => Shown::Refused,
            // "Done" is the moment init looks for itself; until it has, the check is still what goes on.
            said::DONE => Shown::Checking,
            _ => self,
        }
    }
}

/// The steps on the screen, top to bottom, and which of them is going on.
const STEPS: [&str; 4] =
    ["Room for Lumen's programs", "Programs from your computer", "Every block checked", "Lumen starts"];

impl Painter {
    /// The set-up screen (D105): what Lumen is doing, step by step, and what the person has to do (nothing but
    /// keep the cable in). `why`: the reason shown with [`Shown::Failed`].
    pub fn draw_setup(&mut self, buf: &mut [u8], shown: Shown, why: &str) {
        self.draw_setup_as(buf, shown, why, crate::try_mode())
    }

    /// `trial`: this start is a try (D108): the programs go to memory and nothing on the phone changes.
    pub fn draw_setup_as(&mut self, buf: &mut [u8], shown: Shown, why: &str, trial: bool) {
        self.clear(buf);
        let lay = self.layout();
        let (u, cx, top, w) = (lay.u, lay.w * 0.5, lay.pad_top, lay.w);
        let white = [1.0, 1.0, 1.0];
        let soft = [0.75, 0.80, 0.92];
        let warm = [1.0, 0.78, 0.55];
        let title = if trial { "Trying Lumen" } else { "Setting up Lumen" };
        self.text(buf, title, 28.0 * u, cx, top - 160.0 * u, white, 1.0);
        let sub = match shown {
            Shown::Failed if trial => ["Lumen cannot be tried", "on this phone as it is."],
            Shown::Failed => ["Lumen cannot be set up", "on this phone as it is."],
            _ if trial => ["Nothing on this phone is changed.", "Keep the cable to your computer connected."],
            _ => ["This is done once.", "Keep the cable to your computer connected."],
        };
        for (i, line) in sub.iter().enumerate() {
            self.text(buf, line, 14.0 * u, cx, top + (i as f32 * 22.0 - 122.0) * u, soft, 1.0);
        }
        // Which step is going on: the ones before it are done, the ones after it wait.
        let now = match shown {
            Shown::Waiting | Shown::Receiving(_) | Shown::Refused | Shown::Failed => 1,
            Shown::Checking => 2,
            Shown::Starting => 3,
        };
        for (i, step) in STEPS.iter().enumerate() {
            let y = top + (i as f32 * 64.0 - 40.0) * u;
            let (alpha, mark) = match i.cmp(&now) {
                std::cmp::Ordering::Less => (0.60, "done"),
                std::cmp::Ordering::Equal => (1.0, ""),
                std::cmp::Ordering::Greater => (0.35, ""),
            };
            if shown == Shown::Failed {
                // Nothing is claimed as done on a phone set-up could not start on.
                self.text(buf, step, 16.0 * u, cx, y, white, 0.35);
                continue;
            }
            self.text(buf, step, 16.0 * u, cx, y, white, alpha);
            let detail = match (i == now, shown) {
                (false, _) => mark.to_string(),
                (true, Shown::Waiting) => "waiting: run lumen-install on your computer".to_string(),
                (true, Shown::Receiving(p)) => format!("receiving, {p} %"),
                (true, Shown::Refused) => "that was not Lumen's programs: waiting again".to_string(),
                (true, Shown::Checking) => "against Lumen's signature".to_string(),
                (true, Shown::Starting) => "now".to_string(),
                (true, Shown::Failed) => String::new(),
            };
            let colour = if shown == Shown::Refused && i == now { warm } else { soft };
            self.text(buf, &detail, 13.0 * u, cx, y + 24.0 * u, colour, alpha.min(0.9));
            if let (true, Shown::Receiving(p)) = (i == now, shown) {
                // How far, as a bar: the whole width dim, the part that arrived bright.
                let (bw, bh, by) = ((w * 0.6).min(420.0 * u), 6.0 * u, y + 44.0 * u);
                self.pill(buf, (cx, by, bw, bh), white, 0.16);
                let part = (bw * f32::from(p.min(100)) / 100.0).max(bh);
                self.pill(buf, (cx - (bw - part) * 0.5, by, part, bh), white, 0.9);
            }
        }
        if shown == Shown::Failed {
            let y = top + (STEPS.len() as f32 * 64.0 - 20.0) * u;
            for (i, line) in wrap(why, 40).iter().take(4).enumerate() {
                self.text(buf, line, 14.0 * u, cx, y + i as f32 * 22.0 * u, warm, 1.0);
            }
        }
    }
}

/// `text` in lines of at most `width` characters, broken at spaces.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for word in text.split_whitespace() {
        match lines.last_mut() {
            Some(l) if l.chars().count() + 1 + word.chars().count() <= width => {
                l.push(' ');
                l.push_str(word);
            }
            _ => lines.push(word.to_string()),
        }
    }
    lines
}

/// The phone's screen during set-up, when init has it (not while the charging screen does).
struct Screen {
    display: Box<dyn display::Display>,
    paint: Painter,
}

impl Screen {
    fn open() -> Option<Screen> {
        let display =
            crate::devnodes::open_display(&|| false).map_err(|e| log(&format!("set-up: no screen: {e}"))).ok()?;
        let paint = Painter::new(display.mode()).map_err(|e| log(&format!("set-up: no screen: {e}"))).ok()?;
        Some(Screen { display, paint })
    }

    fn show(&mut self, shown: Shown, why: &str) {
        self.paint.draw_setup(self.display.back(), shown, why);
        let _ = self.display.present();
    }
}

/// Returns when Lumen's programs are mounted, or at once when this image carries them in the ramdisk, or when
/// set-up cannot be done here (said in the log and on the screen; the system then starts without its programs
/// and says so too). `splash`: the start-up light, when it runs; set-up takes the screen from it and gives it
/// back at the end.
pub fn until_programs(splash: &mut Option<splash::Splash>) {
    let Some(values) = storage::programs_pin() else { return };
    if storage::programs_mounted() {
        return;
    }
    // The screen is set-up's from here, where the start-up light had it.
    let mut screen = splash.take().and_then(|s| {
        s.stop();
        Screen::open()
    });
    let had_screen = screen.is_some();
    let mut show = |shown: Shown, why: &str| {
        if let Some(s) = screen.as_mut() {
            s.show(shown, why);
        }
    };
    let fail = |show: &mut dyn FnMut(Shown, &str), why: String| {
        log(&format!("set-up: {why}"));
        show(Shown::Failed, &why);
    };
    let Some(total) = values.built_tree_len().and_then(|t| t.checked_add(values.image_size)) else {
        return fail(&mut show, "the pinned values are not of an image Lumen builds".into());
    };
    let mut shown = Shown::Waiting;
    loop {
        let node = match storage::setup_node(total) {
            Ok((node, lines)) => {
                for l in lines {
                    log(&format!("set-up: {l}"));
                }
                node
            }
            Err(e) => return fail(&mut show, e.to_string()),
        };
        let _ = fs::remove_file(DONE);
        if let Err(e) = lsys::make_node(DONE, lsys::S_IFIFO, 0o600, 0, 0) {
            return fail(&mut show, format!("{DONE}: {e}"));
        }
        // Read and write: with a writer of our own the pipe never reads as ended while the bridge comes and goes.
        let mut pipe = match fs::OpenOptions::new().read(true).write(true).open(DONE) {
            Ok(p) => p,
            Err(e) => return fail(&mut show, format!("{DONE}: {e}")),
        };
        log(&format!("set-up mode (D105): waiting for Lumen's programs image ({} KiB) over USB", total >> 10));
        show(shown, "");
        // A dev image's open bridge is running already and takes the image while this node exists. Any other
        // image has no bridge now: one is started that takes nothing but the image.
        if !cfg!(feature = "dev")
            && let Err(e) = Command::new(BRIDGE).args(["--usb", "--setup", &node]).spawn()
        {
            return fail(&mut show, format!("{BRIDGE}: {e}"));
        }
        // What the bridge says is shown; its "done" is only the moment to look.
        loop {
            let mut byte = [0u8; 1];
            match pipe.read(&mut byte) {
                Ok(1) => {}
                Ok(_) => continue,
                Err(e) => {
                    let _ = fs::remove_file(DONE);
                    storage::setup_done();
                    return fail(&mut show, format!("{DONE}: {e}"));
                }
            }
            let [b] = byte;
            let next = shown.after(b);
            if next != shown {
                shown = next;
                show(shown, "");
            }
            if b == said::DONE {
                break;
            }
        }
        drop(pipe);
        let _ = fs::remove_file(DONE);
        storage::setup_done();
        match storage::mount_programs() {
            Ok(lines) => lines.iter().for_each(|l| log(&format!("storage: {l}"))),
            Err(e) => log(&format!("storage: {e}")),
        }
        if storage::programs_mounted() {
            show(Shown::Starting, "");
            log(if crate::try_mode() {
                "set-up: done: Lumen's programs are in memory (try mode) and open through dm-verity"
            } else {
                "set-up: done: Lumen's programs are on this phone and open through dm-verity"
            });
            break;
        }
        log("set-up: what was written is not the named image: waiting again");
        shown = Shown::Refused;
    }
    // The start-up light again, as it was before set-up (without its first bloom: the light is on screen).
    drop(screen);
    if had_screen {
        *splash = Some(splash::start(false));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use display::Display;

    #[test]
    fn the_screen_follows_what_the_receiver_says_and_ignores_the_rest() {
        let mut s = Shown::Waiting;
        for (byte, want) in [
            (0, Shown::Receiving(0)),
            (37, Shown::Receiving(37)),
            (100, Shown::Receiving(100)),
            (said::CHECKING, Shown::Checking),
            (200, Shown::Checking),
            (said::DONE, Shown::Checking),
            (said::REFUSED, Shown::Refused),
            (255, Shown::Refused),
            (5, Shown::Receiving(5)),
        ] {
            s = s.after(byte);
            assert_eq!(s, want, "after {byte}");
        }
        // The receiver cannot put "Lumen starts" on the screen: only init's own mount does.
        assert!(
            (0..=255u8).all(|b| Shown::Waiting.after(b) != Shown::Starting && Shown::Waiting.after(b) != Shown::Failed)
        );
    }

    #[test]
    fn the_set_up_screen_renders_in_every_state() {
        let why = "the data partition (96 MiB) is too small for Lumen's programs";
        let states = [
            ("waiting", Shown::Waiting),
            ("receiving", Shown::Receiving(43)),
            ("checking", Shown::Checking),
            ("refused", Shown::Refused),
            ("starting", Shown::Starting),
            ("failed", Shown::Failed),
        ];
        for (w, h) in [(720u32, 1560u32), (360, 640)] {
            let mut pictures = Vec::new();
            for (name, shown) in states {
                let mut mem = display::Memory::new(w, h);
                let mut paint = Painter::new(mem.mode()).unwrap();
                paint.draw_setup(mem.back(), shown, why);
                // A try says so, in every state.
                let mut trial = display::Memory::new(w, h);
                paint.draw_setup_as(trial.back(), shown, why, true);
                assert!(trial.pixels() != mem.pixels());
                if let (Ok(dir), "waiting") = (std::env::var("LUMEN_SHOT_DIR"), name) {
                    let png = pngw::encode(w, h, trial.pixels());
                    std::fs::write(format!("{dir}/trial-{name}-{w}x{h}.png"), png).unwrap();
                }
                if let Ok(dir) = std::env::var("LUMEN_SHOT_DIR") {
                    std::fs::write(format!("{dir}/setup-{name}-{w}x{h}.png"), pngw::encode(w, h, mem.pixels()))
                        .unwrap();
                }
                pictures.push(mem.pixels().to_vec());
            }
            // Every state looks different from every other.
            for a in 0..pictures.len() {
                for b in a + 1..pictures.len() {
                    assert!(pictures[a] != pictures[b], "{} and {} look the same", states[a].0, states[b].0);
                }
            }
        }
    }

    #[test]
    fn a_reason_is_broken_into_lines_at_spaces() {
        assert_eq!(wrap("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(wrap("", 9), Vec::<String>::new());
        assert_eq!(wrap("averyveryverylongword x", 5), ["averyveryverylongword", "x"]);
    }
}
