//! The panel's light (D70), from the kernel's own classes (D15): `/sys/class/backlight` where the kernel has a
//! backlight device (mainline; the kernel's ABI document says to prefer `firmware`, then `platform`, then `raw`),
//! else the LED-class panel light that phone kernels register for the Treble lights HAL under its fixed name
//! `lcd-backlight` (an AOSP interface name, the same on every maker's phone, not a device name).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// The AOSP lights HAL's name for the panel light in the LED class.
pub const LED_NAME: &str = "lcd-backlight";

#[derive(Clone, Debug, PartialEq)]
pub struct Backlight {
    pub dir: PathBuf,
    /// The kernel's top level (`max_brightness`), at least 1.
    pub max: u32,
}

fn number(p: &Path) -> Option<u32> {
    fs::read_to_string(p).ok()?.trim().parse().ok()
}

impl Backlight {
    /// The panel light under `class` (normally `/sys/class`), or None.
    pub fn find(class: &Path) -> Option<Backlight> {
        let rank = |t: &str| match t {
            "firmware" => 0,
            "platform" => 1,
            "raw" => 2,
            _ => 3,
        };
        let mut found: Vec<(u8, PathBuf)> = fs::read_dir(class.join("backlight"))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .map(|p| (rank(fs::read_to_string(p.join("type")).unwrap_or_default().trim()), p))
            .collect();
        found.sort();
        let dirs = found.into_iter().map(|(_, p)| p).chain(std::iter::once(class.join("leds").join(LED_NAME)));
        dirs.filter_map(|dir| Some(Backlight { max: number(&dir.join("max_brightness")).filter(|m| *m > 0)?, dir }))
            .find(|b| b.dir.join("brightness").exists())
    }

    pub fn get(&self) -> io::Result<u32> {
        number(&self.dir.join("brightness")).ok_or_else(|| io::Error::other("brightness unreadable"))
    }

    /// Sets the level (clamped to `max`).
    pub fn set(&self, level: u32) -> io::Result<()> {
        fs::write(self.dir.join("brightness"), level.min(self.max).to_string())
    }

    /// The dimmed level for `level`: a fifth of it, at least 1 (a dim screen still shows).
    pub fn dimmed(&self, level: u32) -> u32 {
        (level / 5).max(1).min(level.max(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lumen-bl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn light(at: &Path, max: &str, kind: Option<&str>) {
        fs::create_dir_all(at).unwrap();
        fs::write(at.join("max_brightness"), max).unwrap();
        fs::write(at.join("brightness"), "10").unwrap();
        if let Some(k) = kind {
            fs::write(at.join("type"), k).unwrap();
        }
    }

    #[test]
    fn the_backlight_class_wins_by_type_then_the_led_light() {
        let c = dir("class");
        light(&c.join("leds").join(LED_NAME), "255", None);
        assert_eq!(Backlight::find(&c).map(|b| b.max), Some(255), "LED class only");
        light(&c.join("backlight/acpi_video0"), "15", Some("firmware\n"));
        light(&c.join("backlight/panel0"), "4095", Some("raw\n"));
        let b = Backlight::find(&c).unwrap();
        assert!(b.dir.ends_with("acpi_video0"), "firmware before raw");
        b.set(99).unwrap();
        assert_eq!(b.get().unwrap(), 15, "clamped to max");
        fs::remove_dir_all(&c).unwrap();
    }

    #[test]
    fn broken_lights_are_skipped() {
        let c = dir("broken");
        light(&c.join("backlight/zero"), "0", Some("raw"));
        light(&c.join("backlight/junk"), "lots", Some("raw"));
        assert_eq!(Backlight::find(&c), None);
        assert_eq!(Backlight::find(Path::new("/nonexistent")), None);
        light(&c.join("leds").join(LED_NAME), "1023", None);
        let b = Backlight::find(&c).unwrap();
        assert_eq!((b.dimmed(1023), b.dimmed(3), b.dimmed(0)), (204, 1, 1));
        fs::remove_dir_all(&c).unwrap();
    }
}
