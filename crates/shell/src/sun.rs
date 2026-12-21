//! Where the sun is (D128): its height over the horizon at a place and time, computed on the phone (no network,
//! no location permission), and what that makes of the sky's light. The place is one the owner gives; until
//! there is one the sky keeps its night.

/// A place on Earth: degrees north and east.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub lat: f64,
    pub lon: f64,
}

impl Place {
    /// "LAT,LON" in degrees (north and east positive), inside the globe.
    pub fn parse(s: &str) -> Option<Place> {
        let (lat, lon) = s.split_once(',')?;
        let (lat, lon) = (lat.trim().parse::<f64>().ok()?, lon.trim().parse::<f64>().ok()?);
        ((-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon)).then_some(Place { lat, lon })
    }
}

/// The sun's height over the horizon (degrees; below it: negative) at `place`, `unix` seconds since 1970 (UTC).
/// The Astronomical Almanac's low-precision formulas: within a few hundredths of a degree for this century.
pub fn elevation(unix: i64, place: Place) -> f64 {
    // Days since 2000-01-01 12:00 UTC.
    let d = unix as f64 / 86_400.0 - 10_957.5;
    let g = (357.529 + 0.985_600_28 * d).to_radians();
    let q = 280.459 + 0.985_647_36 * d;
    // The sun's place on the ecliptic and the ecliptic's tilt.
    let l = (q + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()).to_radians();
    let e = (23.439 - 0.000_000_36 * d).to_radians();
    let dec = (e.sin() * l.sin()).asin();
    let ra = (e.cos() * l.sin()).atan2(l.cos());
    // The star time at the place (hours at Greenwich, then degrees east).
    let gmst = 18.697_374_558 + 24.065_709_824_419_08 * d;
    let hour = (gmst * 15.0 + place.lon).to_radians() - ra;
    let lat = place.lat.to_radians();
    (lat.sin() * dec.sin() + lat.cos() * dec.cos() * hour.cos()).clamp(-1.0, 1.0).asin().to_degrees()
}

/// The sky's light, from the sun.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Light {
    /// 0 night .. 1 full day.
    pub day: f32,
    /// 0 .. 1: how much of the low sun's colour is in the sky (most with the sun at the horizon).
    pub low: f32,
    /// The sun is rising (the low sun's colour is dawn's, else dusk's).
    pub rising: bool,
}

/// Night: the sky as it is with no place known.
pub const NIGHT: Light = Light { day: 0.0, low: 0.0, rising: false };

fn smooth(a: f64, b: f64, x: f64) -> f64 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// The light for a sun `deg` over the horizon. Day begins with nautical dawn (12 below) and is full with the
/// sun 12 up; the low sun colours the sky from 10 below to 14 up, most at the horizon.
pub fn light_of(deg: f64, rising: bool) -> Light {
    let low = smooth(-10.0, 0.0, deg) * (1.0 - smooth(0.0, 14.0, deg));
    Light { day: smooth(-12.0, 12.0, deg) as f32, low: low as f32, rising }
}

/// The light at `place` now (`unix` seconds).
pub fn light(unix: i64, place: Place) -> Light {
    let deg = elevation(unix, place);
    light_of(deg, elevation(unix + 600, place) > deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seconds since 1970 of a UTC date and time (days counted by hand in the tests below).
    fn at(days: i64, h: i64, m: i64) -> i64 {
        days * 86_400 + h * 3600 + m * 60
    }

    #[test]
    fn the_sun_is_where_the_almanac_says() {
        // 2026-06-21 (day 20625 since 1970) 12:00 UTC on the equator at Greenwich: the sun stands 23.44 north of
        // straight up, 66.6 over the horizon.
        let e = elevation(at(20_625, 12, 0), Place { lat: 0.0, lon: 0.0 });
        assert!((e - 66.56).abs() < 0.5, "{e}");
        // 2026-12-21 (day 20808), 52 north 5 east: at local noon (11:38 UTC) 90 - 52 - 23.44 = 14.6 up; at local
        // midnight as far under as it gets there, 61.4.
        let p = Place { lat: 52.0, lon: 5.0 };
        let noon = elevation(at(20_808, 11, 38), p);
        assert!((noon - 14.56).abs() < 0.5, "{noon}");
        let night = elevation(at(20_808, 23, 38), p);
        assert!((night + 61.44).abs() < 0.5, "{night}");
        // The equinox, 2026-03-20 (day 20532): the sun rises about 6:00 local sun time everywhere.
        let rise = elevation(at(20_532, 5, 47), p);
        assert!(rise.abs() < 2.0, "{rise}");
        // The pole's summer: up all day.
        assert!((0..24).all(|h| elevation(at(20_625, h, 0), Place { lat: 89.0, lon: 0.0 }) > 20.0));
    }

    #[test]
    fn the_light_goes_from_night_through_a_low_sun_to_day_without_a_step() {
        assert_eq!(light_of(-40.0, false), NIGHT);
        assert_eq!(light_of(50.0, true), Light { day: 1.0, low: 0.0, rising: true });
        let h = light_of(0.0, true);
        assert!(h.low > 0.99 && (h.day - 0.5).abs() < 0.01, "{h:?}");
        let mut last = light_of(-20.0, true);
        for i in -200..=300 {
            let l = light_of(f64::from(i) / 10.0, true);
            assert!((l.day - last.day).abs() < 0.01 && (l.low - last.low).abs() < 0.02, "{i}: {last:?} {l:?}");
            last = l;
        }
        // A day at 52 north in December: night at 3:00 UTC, a rising low sun at 8:00, day at noon, a setting
        // low sun at 15:30.
        let p = Place { lat: 52.0, lon: 5.0 };
        let l = |h, m| light(at(20_808, h, m), p);
        assert_eq!(l(3, 0), Light { rising: true, ..NIGHT });
        assert!(l(8, 0).low > 0.5 && l(8, 0).rising, "{:?}", l(8, 0));
        assert!(l(11, 38).day > 0.95, "{:?}", l(11, 38));
        assert!(l(15, 30).low > 0.5 && !l(15, 30).rising, "{:?}", l(15, 30));
    }

    #[test]
    fn a_place_is_two_numbers_on_the_globe() {
        assert_eq!(Place::parse("52.1, 5.2"), Some(Place { lat: 52.1, lon: 5.2 }));
        assert_eq!(Place::parse("-33.9,151.2"), Some(Place { lat: -33.9, lon: 151.2 }));
        for bad in ["", "52", "91,0", "0,181", "a,b", "nan,0", "1,2,3"] {
            assert_eq!(Place::parse(bad), None, "{bad}");
        }
    }
}
