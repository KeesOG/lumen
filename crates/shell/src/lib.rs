//! Lumen's shell (M1) as a library: the home screen app and its setup, shared by the shell on the phone and the
//! simulator window on the PC (D12: the same code in both).

pub mod appdlink;
pub mod budget;
pub mod frames;
pub mod home;
pub mod keyboard;
pub mod quick;
/// Starting an app in its sandbox: appd's (D50 (2)); the shell uses it itself only for `--app` dev runs and the PC.
pub use appd::launch;
pub mod remote;
pub mod sky;
pub mod sleep;
pub mod sun;
pub mod surface;
pub mod system;

use home::Home;
use render::{FontRef, Mode, Paint};
use ui::Ui;

/// Inter as a variable font (D127): one file for every weight and size.
const INTER: &[u8] = include_bytes!("../../../data/fonts/inter/InterVariable.ttf");

/// Units per inch: one unit is 1/160 inch, the density phone UIs are usually laid out in.
pub const UNITS_PER_INCH: f32 = 160.0;

/// The home screen on a `w` x `h` pixel screen at `unit` pixels per unit, with its backdrop behind every view.
pub fn new_ui(w: f32, h: f32, unit: f32, look: Mode) -> Result<Ui<Home>, String> {
    let regular = FontRef::new(text::Font::new(INTER.to_vec())?);
    let semibold = regular.with(&[(*b"wght", 600.0)]);
    let (time, date) = clock(None);
    // The user's choices are not kept yet (Settings gets Appearance in K1 step 7): Lumen's own, dark.
    let home = Home {
        choices: style::Choices::default(),
        style: style::Style::default(),
        night: style::Style::default(),
        first: None,
        city: None,
        sky_hue: None,
        regular,
        semibold,
        clock: time,
        date,
        open: None,
        push: None,
        feel: None,
        taps: 0,
        search: None,
        tiles: home::tiles(&[], &[], &[], true),
        remote: None,
        outbox: vec![],
        picker: None,
        picked: None,
        quick: None,
        brightness: 1.0,
        brightness_ask: None,
        width: w / unit.max(0.1),
        power_menu: false,
        power_choice: None,
        battery: None,
        wifi: None,
        wifi_sheet: None,
        join: None,
        wifi_ask: None,
        unit,
        wifi_icons: Default::default(),
        app_icons: Default::default(),
        warning: None,
        warned: None,
        lock: None,
        settings: None,
        pin_ask: None,
        pin_state: None,
        try_end: None,
        try_left: None,
    };
    let mut ui = Ui::new(home, [w, h], unit, look);
    // The live sky sits behind every view (the toolkit leaves layers it does not own at the back); D74.
    ui.scene.add([0.0, 0.0], [w, h], Paint::Sky(Box::new(sky::sky(0.0, 0.0, sun::NIGHT))));
    Ok(ui)
}

/// Puts the wall clock on the home screen when its minute changed since `shown` (which it updates): whether it did.
pub fn tick_clock(ui: &mut Ui<Home>, shown: &mut String) -> bool {
    let (time, date) = clock(ui.app.city.as_ref());
    if time == *shown {
        return false;
    }
    *shown = time.clone();
    ui.with(|h| (h.clock, h.date) = (time, date));
    true
}

/// A try's countdown (D102, task I8): the seconds shown change once a second, and only then is the notice drawn
/// again. Returns when the next second starts, in ns from `now` (for the loop's wait); None when no try.
pub fn tick_try(ui: &mut Ui<Home>, now: u64) -> Option<u64> {
    let end = ui.app.try_end?;
    let rest = end.saturating_sub(now);
    let left = rest.div_ceil(1_000_000_000);
    if ui.app.try_left != Some(left) {
        ui.with(|h| h.try_left = Some(left));
    }
    // The next change: when the remainder crosses the next whole second (at least 1 ms ahead).
    Some(
        match rest % 1_000_000_000 {
            0 => 1_000_000_000,
            r => r,
        }
        .max(1_000_000),
    )
}

/// Where the shell keeps the owner's city (D138): its own directory on the encrypted data partition.
pub const PLACE_FILE: &str = "/data/lumen/shell/place";

/// Wall-clock time as "HH:MM" and "Weekday, D Month" in the owner's city (D138); UTC until one is picked.
pub fn clock(city: Option<&place::City>) -> (String, String) {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs()) as i64;
    clock_at(secs, city)
}

/// [`clock`] at `unix` seconds since 1970.
pub fn clock_at(unix: i64, city: Option<&place::City>) -> (String, String) {
    let secs = unix.saturating_add(city.map_or(0, |c| i64::from(c.offset(unix))));
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Days since 1970-01-01 to a civil date (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    const WEEK: [&str; 7] = ["Thursday", "Friday", "Saturday", "Sunday", "Monday", "Tuesday", "Wednesday"];
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    (
        format!("{:02}:{:02}", rem / 3600, rem / 60 % 60),
        format!("{}, {} {}", WEEK[days.rem_euclid(7) as usize], day, MONTHS[month as usize - 1]),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_clock_is_the_citys_and_utc_without_one() {
        // 2027-01-15 23:30 UTC, a Friday.
        let t = 1_800_055_800;
        assert_eq!(super::clock_at(t, None), ("23:30".to_string(), "Friday, 15 January".to_string()));
        let city = |n: &str| place::search(n, 1)[0];
        // East of Greenwich it is already the next day; west of it still the afternoon.
        assert_eq!(super::clock_at(t, Some(&city("Amsterdam"))).0, "00:30");
        assert_eq!(super::clock_at(t, Some(&city("Amsterdam"))).1, "Saturday, 16 January");
        assert_eq!(super::clock_at(t, Some(&city("Kathmandu"))).0, "05:15");
        assert_eq!(
            super::clock_at(t, Some(&city("New York"))),
            ("18:30".to_string(), "Friday, 15 January".to_string())
        );
        // Summer time: 2027-07-15 12:00 UTC.
        assert_eq!(super::clock_at(1_815_652_800, Some(&city("Amsterdam"))).0, "14:00");
    }
}
