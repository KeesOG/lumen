//! What Lumen knows about a phone model, from the profiles in `devices/` (ours, built into the program).

include!(concat!(env!("OUT_DIR"), "/profiles.rs"));

/// How far Lumen is on a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    /// Lumen runs on it as the installed system; `install` is allowed.
    Proven,
    /// Its firmware passes the firmware check; no phone of this model has run Lumen.
    FirmwareChecked,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Model {
    pub id: String,
    pub name: String,
    pub support: Support,
}

/// The value of `key = "value"` under `[section]` in a profile.
fn value<'a>(profile: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut here = false;
    for line in profile.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            here = name == section;
        } else if here
            && let Some((k, v)) = line.split_once('=')
            && k.trim() == key
        {
            let v = v.split('#').next().unwrap_or(v).trim();
            return Some(v.trim_matches('"'));
        }
    }
    None
}

/// The model whose bootloader calls itself `product`, from `profiles`.
pub fn find_in(profiles: &[(&str, &str)], product: &str) -> Option<Model> {
    profiles.iter().find_map(|(id, profile)| {
        let names = value(profile, "install", "fastboot_product")?;
        if !names.split(',').any(|n| n.trim() == product) {
            return None;
        }
        let support = match value(profile, "install", "support") {
            Some("proven") => Support::Proven,
            _ => Support::FirmwareChecked,
        };
        Some(Model { id: id.to_string(), name: value(profile, "device", "name").unwrap_or(id).to_string(), support })
    })
}

pub fn find(product: &str) -> Option<Model> {
    find_in(PROFILES, product)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_is_found_by_what_its_bootloader_says() {
        let profiles = [
            (
                "one",
                "[device]\nname = \"Phone One\"\n[install]\nfastboot_product = \"p1, p1_eea\"  # two names\nsupport = \"proven\"\n",
            ),
            ("two", "[device]\nname = \"Phone Two\"\n[install]\nfastboot_product = \"p2\"\n"),
            ("three", "[device]\nname = \"No bootloader name\"\n"),
        ];
        let one = find_in(&profiles, "p1_eea").unwrap();
        assert_eq!((one.id.as_str(), one.name.as_str(), one.support), ("one", "Phone One", Support::Proven));
        assert_eq!(find_in(&profiles, "p2").unwrap().support, Support::FirmwareChecked);
        assert_eq!(find_in(&profiles, "p3"), None);
        assert_eq!(find_in(&profiles, ""), None);
    }

    #[test]
    fn the_shipped_profiles_read() {
        assert!(!PROFILES.is_empty());
        for (id, profile) in PROFILES {
            assert!(value(profile, "device", "id") == Some(id), "{id}");
        }
    }
}
