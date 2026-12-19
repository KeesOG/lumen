//! When the screen sleeps (D70): with no touch it dims, then turns off after the timeout (1 minute); the power key
//! turns it off and on; held for half a second it opens the power menu (D71). Pure state: the main loop applies the changes (backlight, panel, suspend).

/// Nanoseconds per second.
const S: u64 = 1_000_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Light {
    On,
    Dim,
    Off,
}

/// What the main loop does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Nothing,
    /// Lower the backlight (the screen turns off soon).
    Dim,
    /// Full light again (it was dimmed).
    Bright,
    /// Backlight and panel off; the phone may suspend.
    Off,
    /// Panel on, a fresh frame, then the backlight.
    On,
    /// The power key is held: open the power menu (D71).
    Menu,
}

/// How long the power key is held to open the power menu.
pub const HOLD: u64 = S / 2;

pub struct Sleep {
    pub light: Light,
    /// Monotonic ns of the last touch or key.
    last: u64,
    timeout: u64,
    /// When the power key went down with the screen on (it acts on release, or opens the menu when held).
    held: Option<u64>,
}

/// The power key's code (the kernel's KEY_POWER).
pub const KEY_POWER: u16 = 116;

impl Sleep {
    pub fn new(now: u64, timeout_s: u64) -> Sleep {
        Sleep { light: Light::On, last: now, timeout: timeout_s.max(1) * S, held: None }
    }

    /// How long before turning off the screen dims: 10 s, or a quarter of a short timeout.
    fn dim_before(&self) -> u64 {
        (10 * S).min(self.timeout / 4)
    }

    /// A touch or a key other than power: whether to hand it on (not while the screen is off), and the change.
    pub fn activity(&mut self, now: u64) -> (bool, Change) {
        match self.light {
            Light::Off => (false, Change::Nothing),
            Light::Dim => {
                self.last = now;
                self.light = Light::On;
                (true, Change::Bright)
            }
            Light::On => {
                self.last = now;
                (true, Change::Nothing)
            }
        }
    }

    /// The power key went down. Off: the screen comes on at once. On: wait for the release (off) or the hold
    /// (menu); a dim screen brightens meanwhile.
    pub fn power_down(&mut self, now: u64) -> Change {
        if self.light == Light::Off {
            return self.power_key(now);
        }
        self.held = Some(now);
        self.activity(now).1
    }

    /// The power key came up: a short press turns the screen off; after a hold (the menu is open) nothing.
    pub fn power_up(&mut self, now: u64) -> Change {
        match self.held.take() {
            Some(t) if now.saturating_sub(t) < HOLD && self.light != Light::Off => self.power_key(now),
            _ => Change::Nothing,
        }
    }

    /// Toggles at once: off when on (or dim), on when off (a short press, or a wake that is not a key).
    pub fn power_key(&mut self, now: u64) -> Change {
        self.held = None;
        self.last = now;
        if self.light == Light::Off {
            self.light = Light::On;
            Change::On
        } else {
            self.light = Light::Off;
            Change::Off
        }
    }

    /// Time passed: dims, then turns off.
    pub fn tick(&mut self, now: u64) -> Change {
        if let Some(t) = self.held
            && now.saturating_sub(t) >= HOLD
        {
            self.held = None;
            self.last = now;
            return Change::Menu;
        }
        let idle = now.saturating_sub(self.last);
        match self.light {
            Light::On | Light::Dim if idle >= self.timeout => {
                self.light = Light::Off;
                Change::Off
            }
            Light::On if idle >= self.timeout - self.dim_before() => {
                self.light = Light::Dim;
                Change::Dim
            }
            _ => Change::Nothing,
        }
    }

    /// Nanoseconds until the next `tick` change (None while off: only the power key changes it).
    pub fn next_in(&self, now: u64) -> Option<u64> {
        let at = match self.light {
            Light::On => self.last + self.timeout - self.dim_before(),
            Light::Dim => self.last + self.timeout,
            Light::Off => return None,
        };
        let at = self.held.map_or(at, |t| at.min(t + HOLD));
        Some(at.saturating_sub(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dims_then_turns_off_after_the_timeout() {
        let mut s = Sleep::new(0, 60);
        assert_eq!(s.next_in(0), Some(50 * S));
        assert_eq!(s.tick(49 * S), Change::Nothing);
        assert_eq!(s.tick(50 * S), Change::Dim);
        assert_eq!(s.next_in(50 * S), Some(10 * S));
        assert_eq!(s.activity(55 * S), (true, Change::Bright), "a touch while dim brightens and is handed on");
        assert_eq!(s.tick(104 * S), Change::Nothing, "the minute starts again at the touch");
        assert_eq!(s.tick(115 * S), Change::Off, "straight to off when the loop slept through the dim");
        assert_eq!(s.next_in(116 * S), None);
    }

    #[test]
    fn the_power_key_toggles_and_touches_do_not_wake() {
        let mut s = Sleep::new(0, 60);
        assert_eq!(s.power_key(S), Change::Off);
        assert_eq!(s.activity(2 * S), (false, Change::Nothing), "touches while off are dropped");
        assert_eq!(s.tick(500 * S), Change::Nothing);
        assert_eq!(s.power_key(600 * S), Change::On);
        assert_eq!(s.tick(649 * S), Change::Nothing, "a full minute from the key");
        assert_eq!(s.tick(650 * S), Change::Dim);
        assert_eq!(s.power_key(651 * S), Change::Off, "off from dim");
    }

    #[test]
    fn a_short_press_turns_off_on_release_and_a_hold_opens_the_menu() {
        let mut s = Sleep::new(0, 60);
        assert_eq!(s.power_down(S), Change::Nothing, "nothing until it is let go or held");
        assert_eq!(s.next_in(S), Some(HOLD), "the loop wakes when the hold is reached");
        assert_eq!(s.power_up(S + HOLD - 1), Change::Off, "short press: off");
        assert_eq!(s.power_down(2 * S), Change::On, "off: on at once, on the press");
        assert_eq!(s.power_up(2 * S + S / 10), Change::Nothing, "and its release does nothing");
        assert_eq!(s.power_down(10 * S), Change::Nothing);
        assert_eq!(s.tick(10 * S + HOLD - 1), Change::Nothing);
        assert_eq!(s.tick(10 * S + HOLD), Change::Menu);
        assert_eq!(s.tick(10 * S + HOLD + 1), Change::Nothing, "once");
        assert_eq!(s.power_up(12 * S), Change::Nothing, "the release after a hold leaves the screen on");
        assert_eq!(s.light, Light::On);
        assert_eq!(s.tick(70 * S + HOLD - 1), Change::Dim, "the minute counts from the menu opening");
        assert_eq!(s.tick(70 * S + HOLD), Change::Off);
    }

    #[test]
    fn a_held_key_brightens_a_dim_screen() {
        let mut s = Sleep::new(0, 60);
        assert_eq!(s.tick(50 * S), Change::Dim);
        assert_eq!(s.power_down(51 * S), Change::Bright);
        assert_eq!(s.tick(51 * S + HOLD), Change::Menu);
    }

    #[test]
    fn short_timeouts_dim_for_a_quarter() {
        let mut s = Sleep::new(0, 0);
        assert_eq!(s.next_in(0), Some(S - S / 4), "at least 1 s");
        assert_eq!(s.tick(S), Change::Off);
    }
}
