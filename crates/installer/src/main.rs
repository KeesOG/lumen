//! `lumen-install` (D102): puts Lumen on a phone through the phone's own bootloader (fastboot mode).
//! Built so far: `check`, which reads what the bootloader says and writes nothing; `try`, which starts Lumen once
//! from memory in try mode (the phone's storage held read-only, a time limit that returns to the old system);
//! and `reboot`.

mod known;

use fastboot::{Client, Link};
use std::io::{self, Read, Write};
use std::process::ExitCode;

const HELP: &str = "\
lumen-install: Lumen on a phone, through the phone's own bootloader

  check     read the phone's model, slot and partition sizes and say what is known about it (writes nothing)
  try       start Lumen once from the phone's memory (writes nothing; the phone's own system and data stay)
              --boot FILE         the phone's own boot image, from its maker's factory download or your backup
              --ramdisk FILE      Lumen's ramdisk; its signature is FILE.sig
              --key FILE          the public key the ramdisk must be signed with
              --vendor-boot FILE  the phone's vendor_boot image, when it has one
              --limit SECONDS     how long Lumen runs before the phone restarts into its own system
                                  (default 300, at least 30, at most 3600)
  programs  send Lumen's programs to a phone that started Lumen and waits in set-up mode (its start-up light
            stays on): the phone keeps them only if they are the ones its signed start-up names
              --image FILE        Lumen's programs image (`lumen-system.img`)
  reboot    restart the phone into its normal system
  help      this text

Put the phone in fastboot mode first (on most phones: power off, then hold Volume Down + Power; some use
Volume Up) and connect it with a data cable.

Not built yet: install (writing the start-up image itself), restore. No release has been made yet, so there is no project key built in: `try`
takes the key of your own build (`cargo xtask image` writes the ramdisk, its signature and the key).
See docs/INSTALL.md.";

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
    match known::find(&f.product).and_then(|m| m.boots_from_memory) {
        Some(true) => line("`try` works on this model: its bootloader starts an image from memory.".into()),
        Some(false) => line(
            "`try` does not work on this model: after the request its bootloader starts the installed system, \
             not the image sent."
                .into(),
        ),
        None => {}
    }
    line("Nothing was written to the phone.".into());
    out
}

/// What `try` was asked to do.
#[derive(Debug, PartialEq, Eq)]
struct Try {
    boot: String,
    ramdisk: String,
    key: String,
    vendor_boot: Option<String>,
    limit: u64,
}

const LIMITS: std::ops::RangeInclusive<u64> = 30..=3600;

fn try_args(args: &[String]) -> Result<Try, String> {
    let mut t = Try { boot: String::new(), ramdisk: String::new(), key: String::new(), vendor_boot: None, limit: 300 };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--boot" => t.boot = value()?,
            "--ramdisk" => t.ramdisk = value()?,
            "--key" => t.key = value()?,
            "--vendor-boot" => t.vendor_boot = Some(value()?),
            "--limit" => {
                let v = value()?;
                t.limit = v.parse().ok().filter(|s| LIMITS.contains(s)).ok_or(format!(
                    "--limit {v}: a number of seconds from {} to {} (a try always ends by itself)",
                    LIMITS.start(),
                    LIMITS.end()
                ))?;
            }
            other => return Err(format!("try: unknown option {other:?}")),
        }
    }
    for (name, v) in [("--boot", &t.boot), ("--ramdisk", &t.ramdisk), ("--key", &t.key)] {
        if v.is_empty() {
            return Err(format!("try needs {name} (see `lumen-install help`)"));
        }
    }
    Ok(t)
}

/// The image `try` starts: the phone's own kernel with Lumen's ramdisk in try mode. Everything is checked on the
/// PC before the phone is asked anything: the ramdisk's signature first (D102: never an unsigned one).
fn try_image(t: &Try) -> Result<(Vec<u8>, String), String> {
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    let text = |p: &str| std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"));
    let key = imgsig::Public::parse(&text(&t.key)?).map_err(|e| format!("{}: {e}", t.key))?;
    let ramdisk = read(&t.ramdisk)?;
    let sig =
        text(&format!("{}.sig", t.ramdisk)).map_err(|e| format!("{e}\nA ramdisk without its signature is refused."))?;
    key.verify_for(imgsig::RAMDISK_CONTEXT, &ramdisk, &sig)
        .map_err(|e| format!("{}: {e}: refused, this is not the ramdisk that key signed", t.ramdisk))?;
    let boot = read(&t.boot)?;
    let vendor_boot = t.vendor_boot.as_deref().map(read).transpose()?;
    let vendor_ramdisk = vendor_boot.as_deref().map(bootimg::phone::vendor_ramdisk).transpose()?;
    // Started from memory: no partition to fit, and no change to the kernel (a phone whose bootloader skips the
    // ramdisk cannot be tried this way; `check` and the firmware check say so).
    let stock = bootimg::phone::Stock { image: &boot, vendor_ramdisk, room: None, skips_ramdisk: false };
    let archive = bootimg::phone::try_archive(&ramdisk, t.limit);
    let built = bootimg::phone::image(&stock, &archive).map_err(|e| format!("{}: {e}", t.boot))?;
    let about = format!(
        "ramdisk signed by key {} (ml-dsa-87 + ed25519); image {} KiB from {} (header v{}), ramdisk as {:?}",
        key.id(),
        built.bytes.len() / 1024,
        t.boot,
        built.header_version,
        built.packing
    );
    Ok((built.bytes, about))
}

fn try_it(args: &[String]) -> Result<(), String> {
    let t = try_args(args)?;
    let (image, about) = try_image(&t)?;
    println!("{about}");
    let mut phone = connect()?;
    let var = |phone: &mut Client<Usb>, n: &str| phone.getvar(n).ok().filter(|v| !v.is_empty());
    let vars: Vec<(String, String)> = ["product", "unlocked", "secure", "is-userspace", "max-download-size"]
        .iter()
        .filter_map(|n| Some((n.to_string(), var(&mut phone, n)?)))
        .collect();
    let f = facts(&vars);
    if f.unlocked == Some(false) {
        return Err("the bootloader is locked: it starts only its maker's system. Nothing was sent.".into());
    }
    if f.userspace {
        return Err("this is the recovery's fastboot: restart into the bootloader first. Nothing was sent.".into());
    }
    if let Some(m) = known::find(&f.product).filter(|m| m.boots_from_memory == Some(false)) {
        return Err(format!(
            "{} ({}): this model's bootloader does not start an image from memory: after the request the \
             installed system starts, not the image sent (seen on a phone of this model). Nothing was sent.",
            m.name, m.id
        ));
    }
    let most = vars.iter().find(|(k, _)| k == "max-download-size").and_then(|(_, v)| fastboot::number(v));
    if let Some(most) = most.filter(|m| (image.len() as u64) > *m) {
        return Err(format!(
            "the image is {} KiB, this bootloader takes {} KiB at most. Nothing was sent.",
            image.len() / 1024,
            most / 1024
        ));
    }
    println!(
        "Phone: {}. Sending {} KiB to its memory…",
        if f.product.is_empty() { "(no name told)" } else { &f.product },
        image.len() / 1024
    );
    phone.download(&image).map_err(|e| format!("sending the image: {e}. Nothing was written to the phone."))?;
    // The bootloader may leave USB the moment it starts the kernel: no answer to `boot` is not a failure.
    let answer = match phone.boot() {
        Ok(_) => "accepted the request",
        Err(fastboot::Error::Io(_)) => "left USB without an answer (many do when they start a kernel)",
        Err(e) => {
            return Err(format!(
                "this bootloader does not start an image from memory ({e}).\nNothing was written; \
                 `lumen-install reboot` restarts the phone into its own system."
            ));
        }
    };
    println!(
        "The bootloader {answer}. Nothing was written to the phone.\n\n\
         Look at the phone now:\n\
         - A light that grows on a dark sky, then Lumen's home screen: Lumen runs from memory in try mode. The \
         phone's storage is held read-only and nothing you do is kept. After {} s, or when you restart it sooner \
         (hold Power), the phone starts its own system again.\n\
         - Its usual system: this bootloader does not start an image from memory. Some say yes and start the \
         installed system all the same. Nothing was changed; please report the model (docs/INSTALL.md).",
        t.limit
    );
    Ok(())
}

/// Set-up mode's other end (D105): the programs image goes to the phone's bridge over USB. The phone decides:
/// it writes the image, reads it back and keeps it only when its hash tree ends in the root its signed ramdisk
/// carries. Nothing here is trusted by the phone, so nothing here needs a key.
fn programs(args: &[String]) -> Result<(), String> {
    let image = match args {
        [flag, file] if flag == "--image" => file,
        _ => return Err("programs --image FILE".into()),
    };
    let file = std::fs::File::open(image).map_err(|e| format!("{image}: {e}"))?;
    let size = file.metadata().map_err(|e| format!("{image}: {e}"))?.len();
    let mut phone = lumlink::open(None).map_err(|e| {
        format!("{e}\nThe phone must have started Lumen and be waiting in set-up mode, connected with a data cable.")
    })?;
    println!("Sending Lumen's programs ({} KiB); the phone checks them.", size >> 10);
    let mut said = Vec::new();
    let status = lumlink::try_call(&mut phone, &["system-image"], Some(Box::new(file)), &mut io::sink(), &mut said)?;
    let said = String::from_utf8_lossy(&said).replace("lum: ", "");
    let said = said.trim();
    if status != 0 {
        return Err(format!("the phone did not keep the programs: {said}"));
    }
    println!("The phone says: {said}");
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("try") => try_it(args.get(1..).unwrap_or_default()),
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
        Some("programs") => programs(args.get(1..).unwrap_or_default()),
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
    fn try_options() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let t =
            try_args(&args(&["--boot", "b.img", "--ramdisk", "r.cpio", "--key", "k.pub", "--limit", "60"])).unwrap();
        assert_eq!((t.boot.as_str(), t.ramdisk.as_str(), t.key.as_str(), t.limit), ("b.img", "r.cpio", "k.pub", 60));
        assert_eq!(try_args(&args(&["--boot", "b", "--ramdisk", "r", "--key", "k"])).unwrap().limit, 300);
        // A try always ends by itself, and never without the phone's image, the ramdisk and a key.
        for bad in [
            &["--boot", "b", "--ramdisk", "r", "--key", "k", "--limit", "0"][..],
            &["--boot", "b", "--ramdisk", "r", "--key", "k", "--limit", "999999"],
            &["--boot", "b", "--ramdisk", "r", "--key", "k", "--limit", "soon"],
            &["--boot", "b", "--ramdisk", "r"],
            &["--ramdisk", "r", "--key", "k"],
            &["--boot", "b", "--ramdisk", "r", "--key"],
            &["--boot", "b", "--ramdisk", "r", "--key", "k", "--flash"],
        ] {
            assert!(try_args(&args(bad)).is_err(), "{bad:?}");
        }
    }

    /// A v2 boot image with a kernel and a small ramdisk, as a maker ships it.
    fn stock_boot() -> Vec<u8> {
        let mut h = vec![0u8; 2048];
        h[..8].copy_from_slice(b"ANDROID!");
        h[8..12].copy_from_slice(&6u32.to_le_bytes());
        h[36..40].copy_from_slice(&2048u32.to_le_bytes());
        h[40..44].copy_from_slice(&2u32.to_le_bytes());
        h.extend_from_slice(b"kernel");
        h.resize(4096, 0);
        h
    }

    #[test]
    fn only_a_ramdisk_with_its_signature_is_built_into_an_image() {
        let dir = std::env::temp_dir().join(format!("lumen-install-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| dir.join(n).to_string_lossy().into_owned();
        let (secret, public) = imgsig::new_key([7; 64]);
        let (_, other) = imgsig::new_key([8; 64]);
        let mut a = bootimg::cpio::Archive::new();
        a.dir("lumen");
        a.file("init", 0o755, b"Lumen's init");
        let ramdisk = a.finish();
        std::fs::write(path("boot.img"), stock_boot()).unwrap();
        std::fs::write(path("r.cpio"), &ramdisk).unwrap();
        std::fs::write(path("k.pub"), public.text()).unwrap();
        std::fs::write(path("other.pub"), other.text()).unwrap();
        let t =
            Try { boot: path("boot.img"), ramdisk: path("r.cpio"), key: path("k.pub"), vendor_boot: None, limit: 60 };

        // No signature file: refused.
        assert!(try_image(&t).unwrap_err().contains("without its signature"));
        // A signature made for a whole image (another purpose) does not pass for the ramdisk.
        std::fs::write(path("r.cpio.sig"), secret.sign(&ramdisk, [1; 32]).unwrap()).unwrap();
        assert!(try_image(&t).unwrap_err().contains("refused"));
        // The right signature: the image holds the phone's kernel, the signed ramdisk and the try settings.
        std::fs::write(path("r.cpio.sig"), secret.sign_for(imgsig::RAMDISK_CONTEXT, &ramdisk, [1; 32]).unwrap())
            .unwrap();
        let (image, about) = try_image(&t).unwrap();
        let built = bootimg::BootImage::parse(&image).unwrap();
        assert_eq!(built.kernel, b"kernel");
        assert!(built.ramdisk.ends_with(&ramdisk) && about.contains(&public.id()));
        let settings = &built.ramdisk[..built.ramdisk.len() - ramdisk.len()];
        let entries = bootimg::cpio::entries(settings).unwrap();
        assert!(entries.iter().any(|e| e.name == "lumen/install.conf" && e.data.ends_with(b"try=1\nlimit=60\n")));
        // Another key, or one changed byte in the ramdisk: refused.
        assert!(
            try_image(&Try {
                key: path("other.pub"),
                ..try_args(&[
                    "--boot".into(),
                    path("boot.img"),
                    "--ramdisk".into(),
                    path("r.cpio"),
                    "--key".into(),
                    path("k.pub"),
                ])
                .unwrap()
            })
            .unwrap_err()
            .contains("refused")
        );
        let mut changed = ramdisk.clone();
        changed[200] ^= 1;
        std::fs::write(path("r.cpio"), &changed).unwrap();
        assert!(try_image(&t).unwrap_err().contains("refused"));
        // A phone image that is no boot image: an error, not a panic.
        std::fs::write(path("r.cpio"), &ramdisk).unwrap();
        std::fs::write(path("boot.img"), b"not a boot image").unwrap();
        assert!(try_image(&t).is_err());
        let _ = std::fs::remove_dir_all(&dir);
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
