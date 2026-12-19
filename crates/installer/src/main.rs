//! `lumen-install` (D102): puts Lumen on a phone through the phone's own bootloader (fastboot mode).
//! Built so far: `check`, which reads what the bootloader says and writes nothing, and `reboot`.

mod known;

use fastboot::{Client, Link};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const HELP: &str = "\
lumen-install: Lumen on a phone, through the phone's own bootloader

  check     read the phone's model, slot and partition sizes and say what is known about it (writes nothing)
  reboot    restart the phone into its normal system
  help      this text

Put the phone in fastboot mode first (on most phones: power off, then hold Volume Down + Power; some use
Volume Up) and connect it with a data cable.

Not built yet: try (start Lumen once from memory), install, restore. See docs/INSTALL.md.";

/// The interface class every fastboot bootloader shows on USB.
const FASTBOOT: (u8, u8, u8) = (0xff, 0x42, 0x03);
/// A bootloader answers at once; one that is silent this long is stuck.
const TIMEOUT_MS: u32 = 5000;

struct Usb(usbhost::Pipe, usbhost::Pipe);

impl Link for Usb {
    fn send(&mut self, data: &[u8]) -> io::Result<()> {
        self.1.write_all(data)
    }
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
}

fn connect() -> Result<Client<Usb>, String> {
    let found = usbhost::find(FASTBOOT);
    let phone = match found.as_slice() {
        [] => return Err("no phone in fastboot mode on USB (`lumen-install help` says how to get there)".into()),
        [one] => one,
        many => return Err(format!("{} phones in fastboot mode: connect one at a time", many.len())),
    };
    let (mut read, mut write) = usbhost::open(phone).map_err(|e| {
        format!(
            "{e}\nYour user may not use this USB device yet. Allow it once (then replug the phone):\n  \
             echo 'SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{}\", MODE=\"0660\", TAG+=\"uaccess\"' | \
             sudo tee /etc/udev/rules.d/71-lumen-install.rules && sudo udevadm control --reload",
            phone.vendor_id
        )
    })?;
    read.timeout_ms = TIMEOUT_MS;
    write.timeout_ms = TIMEOUT_MS;
    Ok(Client::new(Usb(read, write)))
}

/// What `check` found, in the phone's own words.
#[derive(Debug, Default, PartialEq, Eq)]
struct Facts {
    product: String,
    unlocked: Option<bool>,
    slot: Option<String>,
    /// Sizes in bytes of the partitions Lumen may write, as far as the bootloader tells.
    sizes: Vec<(String, u64)>,
    /// The bootloader's own name for its kind (`is-userspace: yes` is the recovery's fastboot, not the bootloader).
    userspace: bool,
}

fn yes(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "yes" | "true" | "1" => Some(true),
        "no" | "false" | "0" => Some(false),
        _ => None,
    }
}

/// Reads the facts out of the bootloader's variables. Makers name the lock state differently; all known names
/// are read, and a phone that states none is reported as unknown, not guessed.
fn facts(vars: &[(String, String)]) -> Facts {
    let get = |name: &str| vars.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str());
    let mut f = Facts { product: get("product").unwrap_or_default().to_string(), ..Default::default() };
    f.unlocked = get("unlocked").and_then(yes).or_else(|| get("secure").and_then(yes).map(|secure| !secure));
    f.slot = get("current-slot").filter(|s| !s.is_empty()).map(|s| s.trim_start_matches('_').to_string());
    f.userspace = get("is-userspace").and_then(yes).unwrap_or(false);
    for (name, value) in vars {
        if let Some(part) = name.strip_prefix("partition-size:")
            && let Some(base) = ["boot", "init_boot", "recovery"]
                .iter()
                .find(|b| part == **b || part.strip_prefix(**b).is_some_and(|s| matches!(s, "_a" | "_b")))
            && let Some(size) = fastboot::number(value)
        {
            let _ = base;
            f.sizes.push((part.to_string(), size));
        }
    }
    f.sizes.sort();
    f
}

fn report(f: &Facts) -> String {
    let mut out = String::new();
    let mut line = |s: String| {
        out.push_str(&s);
        out.push('\n');
    };
    line(format!("Bootloader name   {}", if f.product.is_empty() { "(not told)" } else { &f.product }));
    line(format!(
        "Bootloader lock   {}",
        match f.unlocked {
            Some(true) => "unlocked",
            Some(false) => "locked: Lumen cannot be started or installed until you unlock it (this erases the phone)",
            None => "not told by this bootloader",
        }
    ));
    line(format!("Slots             {}", f.slot.as_ref().map_or("one".to_string(), |s| format!("two, now on {s}"))));
    for (part, size) in &f.sizes {
        line(format!("  {part:<15} {} MiB", size / (1024 * 1024)));
    }
    if f.userspace {
        line("This is the recovery's fastboot, not the bootloader's: restart into the bootloader for install.".into());
    }
    line(String::new());
    match known::find(&f.product) {
        Some(m) if m.support == known::Support::Proven => {
            line(format!("Known model: {} ({}). Lumen runs on this model as the installed system.", m.name, m.id))
        }
        Some(m) => line(format!(
            "Known model: {} ({}). Its firmware passes Lumen's firmware check; no phone of this model has run \
             Lumen yet.",
            m.name, m.id
        )),
        None => line(
            "Unknown model: Lumen has no record of it. You can help without risk by adding its firmware to the \
             firmware check (docs/INSTALL.md)."
                .into(),
        ),
    }
    line("Nothing was written to the phone.".into());
    out
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("check") => {
            let mut phone = connect()?;
            let vars = match phone.getvar_all() {
                Ok(vars) if !vars.is_empty() => vars,
                // A bootloader without `getvar all`: ask for the few values one by one.
                _ => ["product", "unlocked", "secure", "current-slot", "is-userspace"]
                    .iter()
                    .filter_map(|n| Some((n.to_string(), phone.getvar(n).ok().filter(|v| !v.is_empty())?)))
                    .collect(),
            };
            if vars.is_empty() {
                return Err("the bootloader answers no question about itself".into());
            }
            print!("{}", report(&facts(&vars)));
            Ok(())
        }
        Some("reboot") => {
            connect()?.reboot().map_err(|e| e.to_string())?;
            println!("The phone restarts into its normal system.");
            Ok(())
        }
        Some("help") | None => {
            println!("{HELP}");
            Ok(())
        }
        Some(other) => Err(format!("unknown command {other:?}\n\n{HELP}")),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lumen-install: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn facts_from_two_kinds_of_bootloader() {
        // A two-slot phone with `init_boot`.
        let f = facts(&vars(&[
            ("product", "tokay"),
            ("unlocked", "yes"),
            ("current-slot", "a"),
            ("partition-size:boot_a", "0x4000000"),
            ("partition-size:init_boot_a", "0x800000"),
            ("partition-size:vendor_boot_a", "0x4000000"),
            ("partition-size:bootloader_a", "0x1000000"),
        ]));
        assert_eq!((f.unlocked, f.slot.as_deref()), (Some(true), Some("a")));
        assert_eq!(f.sizes, [("boot_a".to_string(), 0x400_0000), ("init_boot_a".to_string(), 0x80_0000)]);
        let text = report(&f);
        assert!(
            text.contains("two, now on a")
                && text.contains("init_boot_a     8 MiB")
                && text.contains("Nothing was written")
        );

        // A one-slot phone that tells its lock as `secure`, sizes in decimal, and nothing else.
        let f = facts(&vars(&[("product", "x"), ("secure", "yes"), ("partition-size:recovery", "2000000")]));
        assert_eq!((f.unlocked, f.slot.as_deref(), f.sizes.len()), (Some(false), None, 1));
        assert!(report(&f).contains("locked"));

        // Nothing told: nothing guessed.
        let f = facts(&vars(&[("version", "0.5")]));
        assert_eq!(f, Facts::default());
        assert!(report(&f).contains("not told") && report(&f).contains("Unknown model"));
    }
}
