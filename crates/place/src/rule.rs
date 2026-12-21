//! A time zone's rule in the POSIX `TZ` form the tz database ends each zone with: `CET-1CEST,M3.5.0,M10.5.0/3`,
//! `<+0545>-5:45`, `EST5EDT,M3.2.0,M11.1.0`. Read with care (every step is checked: the test feeds it broken
//! rules), though the only rules it meets are the built-in list's.

/// A day of the year a change falls on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Day {
    /// `Mm.w.d`: weekday `d` (0 Sunday) of week `w` (5: the last) of month `m`.
    Month(u8, u8, u8),
    /// `Jn`: day 1 to 365, 29 February never counted.
    Julian(u16),
    /// `n`: day 0 to 365, 29 February counted.
    Zero(u16),
}

/// A change: its day and the seconds after that day's midnight (local time; may be negative or past a day).
#[derive(Clone, Copy, Debug, PartialEq)]
struct Change {
    day: Day,
    secs: i32,
}

/// A rule: standard time, and summer time with its two changes where the zone has one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rule {
    /// Seconds east of UTC.
    std: i32,
    summer: Option<(i32, Change, Change)>,
}

/// Days from 1970-01-01 to a civil date (H. Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil year of a day count since 1970-01-01.
fn year_of(days: i64) -> i64 {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    // The algorithm's year starts in March.
    yoe + era * 400 + i64::from(doy >= 306)
}

fn leap(y: i64) -> bool {
    y % 4 == 0 && (y % 100 != 0 || y % 400 == 0)
}

impl Change {
    /// The change in `year`, in seconds since 1970 as local clocks (before the change) count them.
    fn at(&self, year: i64) -> i64 {
        let day = match self.day {
            Day::Zero(n) => days_from_civil(year, 1, 1) + i64::from(n),
            Day::Julian(n) => days_from_civil(year, 1, 1) + i64::from(n) - 1 + i64::from(leap(year) && n > 59),
            Day::Month(m, w, d) => {
                let first = days_from_civil(year, i64::from(m), 1);
                // 1970-01-01 was a Thursday (4).
                let to = (i64::from(d) - (first + 4)).rem_euclid(7);
                let (ny, nm) = if m == 12 { (year + 1, 1) } else { (year, i64::from(m) + 1) };
                let len = days_from_civil(ny, nm, 1) - first;
                let mut day = to + 7 * (i64::from(w) - 1);
                if day >= len {
                    day -= 7;
                }
                first + day
            }
        };
        day * 86_400 + i64::from(self.secs)
    }
}

/// Reads a rule's text piece by piece; every step fails (None) on what does not belong.
struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn peek(&self) -> Option<u8> {
        self.0.first().copied()
    }

    fn take(&mut self, b: u8) -> bool {
        let hit = self.peek() == Some(b);
        if hit {
            self.0 = self.0.get(1..).unwrap_or(&[]);
        }
        hit
    }

    /// A zone's short name: three or more letters, or anything but `>` between `<` and `>`.
    fn name(&mut self) -> Option<()> {
        let quoted = self.take(b'<');
        let n = self.0.iter().take_while(|b| if quoted { **b != b'>' } else { b.is_ascii_alphabetic() }).count();
        self.0 = self.0.get(n..)?;
        (n >= 3 && (!quoted || self.take(b'>'))).then_some(())
    }

    /// A number of at most `digits` digits and at most `max`.
    fn number(&mut self, digits: usize, max: u32) -> Option<u32> {
        let n = self.0.iter().take(digits).take_while(|b| b.is_ascii_digit()).count();
        let (text, rest) = (self.0.get(..n)?, self.0.get(n..)?);
        let v = text.iter().try_fold(0u32, |v, b| v.checked_mul(10)?.checked_add(u32::from(b - b'0')))?;
        self.0 = rest;
        (n > 0 && v <= max).then_some(v)
    }

    /// `[+-]h[:mm[:ss]]` in seconds, at most `hours` hours.
    fn time(&mut self, hours: u32) -> Option<i32> {
        let minus = self.take(b'-');
        if !minus {
            self.take(b'+');
        }
        let mut secs = self.number(3, hours)? * 3600;
        if self.take(b':') {
            secs += self.number(2, 59)? * 60;
            if self.take(b':') {
                secs += self.number(2, 59)?;
            }
        }
        let secs = i32::try_from(secs).ok()?;
        Some(if minus { -secs } else { secs })
    }

    /// `,day[/time]`: a change, at 02:00 when no time is given.
    fn change(&mut self) -> Option<Change> {
        if !self.take(b',') {
            return None;
        }
        let day = if self.take(b'M') {
            let m = self.number(2, 12).filter(|m| *m >= 1)?;
            let w = self.take(b'.').then(|| self.number(1, 5)).flatten().filter(|w| *w >= 1)?;
            let d = self.take(b'.').then(|| self.number(1, 6)).flatten()?;
            Day::Month(m as u8, w as u8, d as u8)
        } else if self.take(b'J') {
            Day::Julian(self.number(3, 365).filter(|n| *n >= 1)? as u16)
        } else {
            Day::Zero(self.number(3, 365)? as u16)
        };
        let secs = if self.take(b'/') { self.time(167)? } else { 2 * 3600 };
        Some(Change { day, secs })
    }
}

impl Rule {
    /// The rule a POSIX `TZ` text gives; None when it is not one.
    pub fn parse(text: &str) -> Option<Rule> {
        let mut r = Reader(text.as_bytes());
        r.name()?;
        // The text counts hours west of UTC.
        let std = -r.time(24)?;
        if r.0.is_empty() {
            return Some(Rule { std, summer: None });
        }
        r.name()?;
        // Summer time is an hour ahead unless the rule says how far.
        let ahead = if r.peek() == Some(b',') { std + 3600 } else { -r.time(24)? };
        let (start, end) = (r.change()?, r.change()?);
        r.0.is_empty().then_some(Rule { std, summer: Some((ahead, start, end)) })
    }

    /// Seconds east of UTC at `unix` seconds since 1970.
    pub fn offset(&self, unix: i64) -> i32 {
        let Some((ahead, start, end)) = self.summer else { return self.std };
        // The year local clocks show (in standard time; no zone changes within a day of new year's midnight
        // on the side that would matter).
        let year = year_of(unix.saturating_add(i64::from(self.std)).div_euclid(86_400));
        // Summer time starts by the standard clock and ends by the summer clock.
        let (from, to) = (start.at(year) - i64::from(self.std), end.at(year) - i64::from(ahead));
        let summer = if from <= to { (from..to).contains(&unix) } else { unix < to || unix >= from };
        if summer { ahead } else { self.std }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_of_today_read_right() {
        assert_eq!(Rule::parse("UTC0"), Some(Rule { std: 0, summer: None }));
        assert_eq!(Rule::parse("JST-9").unwrap().std, 9 * 3600);
        assert_eq!(Rule::parse("<+0545>-5:45").unwrap().std, 5 * 3600 + 45 * 60);
        assert_eq!(Rule::parse("<-03>3").unwrap().std, -3 * 3600);
        let cet = Rule::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        let (ahead, start, end) = cet.summer.unwrap();
        assert_eq!((cet.std, ahead), (3600, 7200));
        assert_eq!(start, Change { day: Day::Month(3, 5, 0), secs: 7200 });
        assert_eq!(end, Change { day: Day::Month(10, 5, 0), secs: 3 * 3600 });
        // Half an hour of summer time; a change before midnight; one a whole day later.
        assert_eq!(Rule::parse("<+1030>-10:30<+11>-11,M10.1.0,M4.1.0").unwrap().summer.unwrap().0, 11 * 3600);
        assert_eq!(Rule::parse("<-02>2<-01>,M3.5.0/-1,M10.5.0/0").unwrap().summer.unwrap().1.secs, -3600);
        assert_eq!(Rule::parse("<-04>4<-03>,M9.1.6/24,M4.1.6/24").unwrap().summer.unwrap().2.secs, 86_400);
        assert!(Rule::parse("AAA1BBB,J60,300/1:30:15").is_some());
    }

    #[test]
    fn broken_rules_are_no_rule() {
        for bad in [
            "",
            "U",
            "UT0",
            "UTC",
            "UTC+",
            "UTC25",
            "UTC1:60",
            "UTC1:00:60",
            "UTC1:",
            "UTC0 ",
            "<+05-5",
            "<>0",
            "CET-1CEST",
            "CET-1CEST,",
            "CET-1CEST,M3.5.0",
            "CET-1CEST,M3.5.0,",
            "CET-1CEST,M0.5.0,M10.5.0",
            "CET-1CEST,M13.5.0,M10.5.0",
            "CET-1CEST,M3.0.0,M10.5.0",
            "CET-1CEST,M3.6.0,M10.5.0",
            "CET-1CEST,M3.5.7,M10.5.0",
            "CET-1CEST,M3.5,M10.5.0",
            "CET-1CEST,M3,M10.5.0",
            "CET-1CEST,J0,J5",
            "CET-1CEST,J366,J5",
            "CET-1CEST,366,5",
            "CET-1CEST,M3.5.0/168,M10.5.0",
            "CET-1CEST,M3.5.0/,M10.5.0",
            "CET-1CEST,M3.5.0,M10.5.0x",
            "CET-1CEST,M3.5.0,M10.5.0,M1.1.1",
            "CET-99999999999999999999",
            "CET-1CE,M3.5.0,M10.5.0",
        ] {
            assert_eq!(Rule::parse(bad), None, "{bad:?}");
        }
        // No time is too far for the arithmetic.
        let r = Rule::parse("CET-1CEST,M3.5.0,M10.5.0/3").unwrap();
        for t in [i64::MIN, i64::MAX, 0, -1] {
            r.offset(t);
        }
    }

    #[test]
    fn days_of_the_year_fall_where_the_calendar_puts_them() {
        // 2027: 28 March is the last Sunday of March, 31 October of October; 2028 is a leap year.
        let day = |d: Day, y| Change { day: d, secs: 0 }.at(y) / 86_400;
        assert_eq!(day(Day::Month(3, 5, 0), 2027), days_from_civil(2027, 3, 28));
        assert_eq!(day(Day::Month(10, 5, 0), 2027), days_from_civil(2027, 10, 31));
        assert_eq!(day(Day::Month(11, 1, 0), 2027), days_from_civil(2027, 11, 7));
        assert_eq!(day(Day::Month(12, 5, 4), 2027), days_from_civil(2027, 12, 30));
        assert_eq!(day(Day::Julian(60), 2028), days_from_civil(2028, 3, 1));
        assert_eq!(day(Day::Zero(59), 2028), days_from_civil(2028, 2, 29));
        assert_eq!(day(Day::Julian(365), 2028), days_from_civil(2028, 12, 31));
        assert_eq!((year_of(days_from_civil(2028, 2, 29)), year_of(days_from_civil(2027, 12, 31))), (2028, 2027));
        assert_eq!((year_of(0), year_of(-1)), (1970, 1969));
    }

    /// What the tz database itself says, around every change of every rule of the list in the years ahead
    /// (`data/place/checks.txt`, written by the generator from the database, not from the rules).
    #[test]
    fn every_rule_of_the_list_agrees_with_the_tz_database() {
        let mut n = 0;
        for line in include_str!("../../../data/place/checks.txt").lines().filter(|l| !l.starts_with('#')) {
            let mut f = line.split('|');
            let (rule, unix, east) = (f.next().unwrap(), f.next().unwrap(), f.next().unwrap());
            let r = Rule::parse(rule).unwrap_or_else(|| panic!("{rule}"));
            assert_eq!(r.offset(unix.parse().unwrap()), east.parse::<i32>().unwrap(), "{rule} at {unix}");
            n += 1;
        }
        assert!(n > 500, "{n}");
    }
}
