//! The cities the owner can pick one of (D138): where each is on the globe (for the sky's sun, D128) and the rule
//! of its time zone as it is today (for the clock). The list is built in (`data/place/cities.txt`, made from the
//! public-domain tz database by `data/place/gen.py`): no network, no location sensor, nothing asked of anyone.
//! Only today's rules: a time before the rule last changed is not what this is for.

mod rule;
pub use rule::Rule;

const LIST: &str = include_str!("../../../data/place/cities.txt");

/// A city of the list.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct City {
    pub name: &'static str,
    pub country: &'static str,
    /// Degrees north and east.
    pub lat: f64,
    pub lon: f64,
    rule: &'static str,
    /// A change already decided: this many seconds east of UTC until this second, the rule from then on.
    before: Option<(i32, i64)>,
}

impl City {
    /// One line of the list; None for a comment or a line that is not a city.
    fn parse(line: &'static str) -> Option<City> {
        if line.starts_with('#') {
            return None;
        }
        let mut f = line.split('|');
        let (name, country) = (f.next()?, f.next()?);
        let (lat, lon) = (f.next()?.parse::<f64>().ok()?, f.next()?.parse::<f64>().ok()?);
        let rule = f.next()?;
        let before = match (f.next(), f.next()) {
            (None, _) => None,
            (Some(east), Some(until)) => Some((east.parse().ok()?, until.parse().ok()?)),
            (Some(_), None) => return None,
        };
        let ok = !name.is_empty() && (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon);
        (ok && f.next().is_none() && Rule::parse(rule).is_some()).then_some(City {
            name,
            country,
            lat,
            lon,
            rule,
            before,
        })
    }

    /// Seconds east of UTC in this city at `unix` seconds since 1970.
    pub fn offset(&self, unix: i64) -> i32 {
        match self.before {
            Some((east, until)) if unix < until => east,
            // The rule parsed when the city was read.
            _ => Rule::parse(self.rule).map_or(0, |r| r.offset(unix)),
        }
    }

    /// How the city is kept in a file: its name and country, one line.
    pub fn saved(&self) -> String {
        format!("{}|{}\n", self.name, self.country)
    }

    /// The city a kept line names, if the list (still) has it.
    pub fn from_saved(text: &str) -> Option<City> {
        let (name, country) = text.strip_suffix('\n').unwrap_or(text).split_once('|')?;
        cities().find(|c| c.name == name && c.country == country)
    }
}

/// Every city, by name.
pub fn cities() -> impl Iterator<Item = City> {
    LIST.lines().filter_map(City::parse)
}

/// Lower case, for comparing what is typed with a name.
fn plain(s: &str) -> String {
    s.chars().flat_map(char::to_lowercase).collect()
}

/// The cities that fit what is typed, the best first, `most` at the most: a name that starts with it, then a
/// word in a name that does, then a country that does. Nothing typed: nothing found.
pub fn search(typed: &str, most: usize) -> Vec<City> {
    let q = plain(typed.trim());
    if q.is_empty() {
        return Vec::new();
    }
    let rank = |c: &City| {
        let name = plain(c.name);
        if name.starts_with(&q) {
            Some(0)
        } else if name.split([' ', '-']).any(|w| w.starts_with(&q)) {
            Some(1)
        } else if plain(c.country).split(' ').any(|w| w.starts_with(&q)) {
            Some(2)
        } else {
            None
        }
    };
    let mut found: Vec<(u8, City)> = cities().filter_map(|c| rank(&c).map(|r| (r, c))).collect();
    // Stable: within a rank the list's order (by name) stays.
    found.sort_by_key(|(r, _)| *r);
    found.into_iter().take(most).map(|(_, c)| c).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_line_of_the_list_is_a_city() {
        let lines = LIST.lines().filter(|l| !l.starts_with('#')).count();
        assert_eq!(cities().count(), lines);
        assert!(lines > 350, "{lines}");
        // No two share a name and country (a kept choice names one city).
        let mut names: Vec<_> = cities().map(|c| (c.name, c.country)).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), lines);
    }

    #[test]
    fn broken_lines_are_no_city() {
        for line in [
            "",
            "Nowhere",
            "Nowhere|Land|1.0",
            "Nowhere|Land|1.0|2.0",
            "Nowhere|Land|91.0|2.0|UTC0",
            "Nowhere|Land|1.0|181.0|UTC0",
            "Nowhere|Land|x|2.0|UTC0",
            "Nowhere|Land|1.0|2.0|",
            "Nowhere|Land|1.0|2.0|UTC",
            "Nowhere|Land|1.0|2.0|UTC0|3600",
            "Nowhere|Land|1.0|2.0|UTC0|3600|x",
            "Nowhere|Land|1.0|2.0|UTC0|3600|5|more",
            "|Land|1.0|2.0|UTC0",
            "# Nowhere|Land|1.0|2.0|UTC0",
        ] {
            assert_eq!(City::parse(line), None, "{line:?}");
        }
        assert!(City::parse("Nowhere|Land|1.0|2.0|UTC0|3600|5").is_some());
    }

    #[test]
    fn a_city_has_its_place_and_its_time() {
        let a = search("amsterdam", 5);
        assert_eq!((a[0].name, a[0].country), ("Amsterdam", "Netherlands"));
        assert!((a[0].lat - 52.37).abs() < 0.1 && (a[0].lon - 4.9).abs() < 0.1);
        // 2027-01-15 and 2027-07-15, noon UTC: winter and summer time.
        assert_eq!((a[0].offset(1_800_014_400), a[0].offset(1_815_652_800)), (3600, 7200));
        let k = search("Kathmandu", 1)[0];
        assert_eq!(k.offset(1_800_014_400), 5 * 3600 + 45 * 60);
        // South of the equator summer is at the year's ends.
        let s = search("Sydney", 1)[0];
        assert_eq!((s.offset(1_800_014_400), s.offset(1_815_652_800)), (11 * 3600, 10 * 3600));
    }

    #[test]
    fn a_change_already_decided_holds_until_its_second() {
        let c = City::parse("Nowhere|Land|1.0|2.0|AAA5BBB,M3.2.0/0,M11.1.0/1|-14400|1805000400").unwrap();
        // January 2027 is winter by the rule, but the decided offset still holds (to the second the rule's own
        // summer starts); a year later the rule's winter is winter.
        assert_eq!((c.offset(1_800_014_400), c.offset(1_805_000_399)), (-14_400, -14_400));
        assert_eq!((c.offset(1_805_000_400), c.offset(1_831_550_400)), (-14_400, -18_000));
    }

    #[test]
    fn search_finds_by_name_then_word_then_country() {
        let names = |q: &str| search(q, 50).into_iter().map(|c| c.name).collect::<Vec<_>>();
        assert!(names("").is_empty() && names("   ").is_empty() && names("zzzz").is_empty());
        assert_eq!(names("new y")[0], "New York");
        // A word inside a name, after the names that start with it.
        let york = names("york");
        assert!(york.contains(&"New York"), "{york:?}");
        let port = names("port");
        let at = |n: &str| port.iter().position(|p| *p == n).unwrap_or_else(|| panic!("{n} in {port:?}"));
        // Names that start with it, then a country that does (Lisbon is in Portugal).
        assert!(at("Porto") < at("Lisbon") && at("Port of Spain") < at("Lisbon"));
        // A country brings its cities.
        let nl = names("netherl");
        assert!(nl.contains(&"Amsterdam") && nl.contains(&"Rotterdam"), "{nl:?}");
        assert_eq!(search("a", 7).len(), 7);
    }

    #[test]
    fn a_kept_city_comes_back_and_a_broken_one_does_not() {
        let c = search("Tokyo", 1)[0];
        assert_eq!(City::from_saved(&c.saved()), Some(c));
        for bad in ["", "\n", "Tokyo", "Tokyo|", "Tokyo|Mars\n", "|Japan", "Tokyo|Japan|more"] {
            assert_eq!(City::from_saved(bad), None, "{bad:?}");
        }
    }
}
