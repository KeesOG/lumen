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
              --write             for a phone whose bootloader starts nothing from memory, and for any phone
                                  Lumen was never tested on: the try is written to the start-up partition
                                  (the phone's own image is kept first). Lumen runs with all of the phone's
                                  storage read-only; the phone's system and data stay as they are. Then
                                  `restore` puts the phone back, or `install` keeps Lumen.
                                  Also takes --programs FILE and --keep DIR, as `install` does.
  install   write Lumen to the phone's start-up partition (`init_boot` where the phone has one, else `boot`),
            only on models Lumen is proven on. The phone's own image is kept on this computer first, as the
            way back. Installing erases the phone's data: Lumen cannot read another system's data and makes
            the data partition new when you choose a PIN.
              --boot FILE         the phone's own image of that partition (maker's factory download or backup)
              --ramdisk FILE, --key FILE, --vendor-boot FILE   as for `try`
              --vbmeta FILE       a `vbmeta*` image of the phone's factory download (may be given more than
                                  once): Lumen then checks the maker's partitions block by block
              --programs FILE     Lumen's programs image, sent once the phone waits for it (as `programs`)
              --keep DIR          where the phone's own image is kept (default: your data folder)
              --erase-my-data     do not ask before writing
              --untested-model    install on a model Lumen is not marked proven on, after a try that worked
  restore   write the phone's own image back, from where `install` kept it
              --image FILE        another copy of the phone's own image
              --keep DIR          where `install` kept it
  programs  send Lumen's programs to a phone that started Lumen and waits in set-up mode (its start-up light
            stays on): the phone keeps them only if they are the ones its signed start-up names
              --image FILE        Lumen's programs image (`lumen-system.img`)
  reboot    restart the phone into its normal system
  help      this text

Put the phone in fastboot mode first (on most phones: power off, then hold Volume Down + Power; some use
Volume Up) and connect it with a data cable.

No release has been made yet, so there is no project key built in: `try` and `install`
take the key of your own build (`cargo xtask image` writes the ramdisk, its signature and the key).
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
    /// For the folder the phone's own image is kept in; stays on this computer.
    serial: String,
    max_download: Option<u64>,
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

/// Whether `install` would write to this phone, and why or why not: said by `check`, and by `install` before
/// it does anything. Each reason is one the person can act on.
fn verdict(f: &Facts) -> (bool, String) {
    let no = |why: &str| (false, format!("Can Lumen be installed on this phone?  No: {why}"));
    if f.unlocked == Some(false) {
        return no("its bootloader is locked. Unlocking is your own step, in the phone's developer settings and \
                   its bootloader; it erases the phone.");
    }
    if f.userspace {
        return no("this is the recovery's fastboot. Restart the phone into its bootloader and ask again.");
    }
    match known::find(&f.product) {
        None => no("not yet. Lumen has no record of this model. You can help without risk: add its firmware to \
                    the firmware check (docs/INSTALL.md). `try --write` tries Lumen on it: only the start-up \
                    partition is written, and the phone's system and data stay as they are."),
        Some(m) if m.support != known::Support::Proven => no(&format!(
            "not yet. Lumen has not been tested on a {} ({}): its firmware passes Lumen's firmware check, but no \
             phone of this model has run Lumen. `try` starts Lumen once without writing anything, where the \
             bootloader allows it; `try --write` writes only the start-up partition, keeps the phone's own \
             image first, and leaves the phone's system and data as they are.",
            m.name, m.id
        )),
        Some(m) => match target(f) {
            Err(e) => no(&e),
            Ok((partition, size)) => (
                true,
                format!(
                    "Can Lumen be installed on this phone?  Yes: Lumen runs on the {} ({}) as the installed \
                     system. It goes to `{partition}` ({} MiB); the phone's own image is kept for the way back; \
                     the phone's data is erased.",
                    m.name,
                    m.id,
                    size >> 20
                ),
            ),
        },
    }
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
    line(String::new());
    line(verdict(f).1);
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

/// Lumen's ramdisk, only when it carries the signature of `key` (D102: never an unsigned one).
fn signed_ramdisk(ramdisk: &str, key: &str) -> Result<(Vec<u8>, imgsig::Public), String> {
    let text = |p: &str| std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"));
    let public = imgsig::Public::parse(&text(key)?).map_err(|e| format!("{key}: {e}"))?;
    let bytes = std::fs::read(ramdisk).map_err(|e| format!("{ramdisk}: {e}"))?;
    let sig =
        text(&format!("{ramdisk}.sig")).map_err(|e| format!("{e}\nA ramdisk without its signature is refused."))?;
    public
        .verify_for(imgsig::RAMDISK_CONTEXT, &bytes, &sig)
        .map_err(|e| format!("{ramdisk}: {e}: refused, this is not the ramdisk that key signed"))?;
    Ok((bytes, public))
}

/// The image `try` starts: the phone's own kernel with Lumen's ramdisk in try mode. Everything is checked on the
/// PC before the phone is asked anything: the ramdisk's signature first (D102: never an unsigned one).
fn try_image(t: &Try) -> Result<(Vec<u8>, String), String> {
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    let (ramdisk, key) = signed_ramdisk(&t.ramdisk, &t.key)?;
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
    let phone = lumlink::open(None).map_err(|e| {
        format!("{e}\nThe phone must have started Lumen and be waiting in set-up mode, connected with a data cable.")
    })?;
    send_programs(phone, image)
}

fn send_programs(mut phone: lumlink::Conn, image: &str) -> Result<(), String> {
    let file = std::fs::File::open(image).map_err(|e| format!("{image}: {e}"))?;
    let size = file.metadata().map_err(|e| format!("{image}: {e}"))?.len();
    println!("Sending Lumen's programs ({} KiB); the phone checks them.", size >> 10);
    let mut said = Vec::new();
    let status = lumlink::try_call(&mut phone, &["system-image"], Some(Box::new(file)), &mut io::sink(), &mut said)?;
    let said = shown(&said);
    let said = said.trim();
    if status != 0 {
        return Err(format!("the phone did not keep the programs: {said}"));
    }
    println!("The phone says: {said}");
    Ok(())
}

/// What the phone said, as text that is safe on a terminal: whatever answers on USB may claim to be a phone, so
/// its words lose every control character (an escape sequence could rewrite what the person reads, or set the
/// terminal's title and clipboard) but line breaks.
fn shown(said: &[u8]) -> String {
    String::from_utf8_lossy(said).replace("lum: ", "").chars().filter(|c| *c == '\n' || !c.is_control()).collect()
}

/// The bootloader's facts, with the sizes of the start-up partitions asked one by one where `getvar all` did not
/// tell them.
fn read_facts(phone: &mut Client<Usb>) -> Facts {
    let mut vars = phone.getvar_all().unwrap_or_default();
    for n in ["product", "unlocked", "secure", "current-slot", "is-userspace", "serialno", "max-download-size"] {
        if !vars.iter().any(|(k, _)| k == n)
            && let Some(v) = phone.getvar(n).ok().filter(|v| !v.is_empty())
        {
            vars.push((n.to_string(), v));
        }
    }
    let slot = facts(&vars).slot;
    for base in ["init_boot", "boot"] {
        for name in slot.iter().map(|s| format!("{base}_{s}")).chain([base.to_string()]) {
            let var = format!("partition-size:{name}");
            if !vars.iter().any(|(k, _)| *k == var)
                && let Some(v) = phone.getvar(&var).ok().filter(|v| fastboot::number(v).is_some_and(|n| n > 0))
            {
                vars.push((var, v));
            }
        }
    }
    let mut f = facts(&vars);
    f.serial = vars.iter().find(|(k, _)| k == "serialno").map(|(_, v)| v.clone()).unwrap_or_default();
    f.max_download = vars.iter().find(|(k, _)| k == "max-download-size").and_then(|(_, v)| fastboot::number(v));
    f
}

/// The partition Lumen's ramdisk lives in on this phone, by the name its bootloader gave it, and its size:
/// `init_boot` where the phone has one (D101), else `boot`; the booted slot's on a phone with two.
fn target(f: &Facts) -> Result<(String, u64), String> {
    for base in ["init_boot", "boot"] {
        let slotted = f.slot.as_ref().map(|s| format!("{base}_{s}"));
        let found = slotted
            .and_then(|n| f.sizes.iter().find(|(name, _)| *name == n))
            .or_else(|| f.sizes.iter().find(|(name, _)| name == base));
        if let Some((name, size)) = found {
            return Ok((name.clone(), *size));
        }
    }
    Err("this bootloader does not tell the size of `boot` or `init_boot`: an image cannot be fitted safely".into())
}

/// Where the phone's own image is kept: `--keep`, or a folder per phone under the user's data folder.
fn keep_dir(given: Option<&str>, f: &Facts) -> std::path::PathBuf {
    if let Some(dir) = given {
        return dir.into();
    }
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".local/share"));
    let clean = |s: &str| s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')).collect::<String>();
    let mut name = clean(&f.product);
    if !clean(&f.serial).is_empty() {
        name = format!("{name}-{}", clean(&f.serial));
    }
    base.join("lumen-install").join(if name.is_empty() { "phone".to_string() } else { name })
}

/// What stops a write before anything is sent: a locked bootloader, the recovery's fastboot.
fn writable(f: &Facts) -> Result<(), String> {
    if f.unlocked == Some(false) {
        return Err("the bootloader is locked: it writes and starts only its maker's system. Nothing was sent.".into());
    }
    if f.userspace {
        return Err("this is the recovery's fastboot: restart into the bootloader first. Nothing was sent.".into());
    }
    Ok(())
}

/// Sends `image` and has the bootloader write it to `partition`.
fn write(phone: &mut Client<Usb>, f: &Facts, partition: &str, image: &[u8]) -> Result<(), String> {
    if let Some(most) = f.max_download.filter(|m| (image.len() as u64) > *m) {
        return Err(format!(
            "the image is {} KiB, this bootloader takes {} KiB at most. Nothing was written.",
            image.len() / 1024,
            most / 1024
        ));
    }
    phone.download(image).map_err(|e| format!("sending the image: {e}. Nothing was written to the phone."))?;
    phone.flash(partition).map_err(|e| {
        format!("the bootloader did not confirm writing `{partition}` ({e}): do not restart the phone, run the command again")
    })?;
    Ok(())
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Install {
    boot: String,
    ramdisk: String,
    key: String,
    vendor_boot: Option<String>,
    vbmeta: Vec<String>,
    programs: Option<String>,
    keep: Option<String>,
    image: Option<String>,
    erase: bool,
    /// `try --write`: a try written to the start-up partition, ending after this many seconds (D108).
    trial: Option<u64>,
    /// `install` on a model no phone of which is marked proven: the person tried it and says so.
    untested: bool,
}

fn install_args(args: &[String], restore: bool) -> Result<Install, String> {
    let mut i = Install::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{a} needs a value"));
        match (a.as_str(), restore) {
            ("--keep", _) => i.keep = Some(value()?),
            ("--image", true) => i.image = Some(value()?),
            ("--boot", false) => i.boot = value()?,
            ("--ramdisk", false) => i.ramdisk = value()?,
            ("--key", false) => i.key = value()?,
            ("--vendor-boot", false) => i.vendor_boot = Some(value()?),
            ("--vbmeta", false) => i.vbmeta.push(value()?),
            ("--programs", false) => i.programs = Some(value()?),
            ("--erase-my-data", false) => i.erase = true,
            ("--untested-model", false) => i.untested = true,
            ("--write", false) => i.trial = i.trial.or(Some(TRIAL_SECS)),
            ("--yes", false) if i.trial.is_some() || args.iter().any(|a| a == "--write") => i.erase = true,
            ("--limit", false) => {
                let v = value()?;
                i.trial = Some(v.parse().ok().filter(|s| LIMITS.contains(s)).ok_or(format!(
                    "--limit {v}: a number of seconds from {} to {} (a try always ends by itself)",
                    LIMITS.start(),
                    LIMITS.end()
                ))?);
            }
            (other, _) => return Err(format!("unknown option {other:?} (see `lumen-install help`)")),
        }
    }
    if i.trial.is_some() && !args.iter().any(|a| a == "--write") {
        return Err("--limit belongs to a try (`try`, or `try --write`)".into());
    }
    if !restore {
        for (name, v) in [("--boot", &i.boot), ("--ramdisk", &i.ramdisk), ("--key", &i.key)] {
            if v.is_empty() {
                return Err(format!("install needs {name} (see `lumen-install help`)"));
            }
        }
    }
    Ok(i)
}

/// The dm-verity lines of the maker's vbmeta images (D104): plain values, judged by the phone.
fn pin_lines(files: &[String]) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    for p in files {
        let bytes = std::fs::read(p).map_err(|e| format!("{p}: {e}"))?;
        let v = avb::parse(&bytes).map_err(|e| format!("{p}: not a vbmeta image: {e}"))?;
        lines.extend(v.hashtrees.iter().map(avb::Hashtree::pin_line));
    }
    Ok(lines)
}

/// How long `install` waits for the phone to come up in set-up mode before it leaves the programs to
/// `lumen-install programs`.
const SETUP_WAIT: std::time::Duration = std::time::Duration::from_secs(180);
/// How long a try written to the start-up partition runs before the phone restarts (into the try again: it
/// then waits for its programs once more), unless `--limit` says otherwise.
const TRIAL_SECS: u64 = 1800;

fn install(args: &[String]) -> Result<(), String> {
    let i = install_args(args, false)?;
    let read = |p: &str| std::fs::read(p).map_err(|e| format!("{p}: {e}"));
    // Everything that can be checked on the PC comes before the phone is asked anything.
    let (ramdisk, key) = signed_ramdisk(&i.ramdisk, &i.key)?;
    let boot = read(&i.boot)?;
    let vendor_boot = i.vendor_boot.as_deref().map(read).transpose()?;
    let vendor_ramdisk = vendor_boot.as_deref().map(bootimg::phone::vendor_ramdisk).transpose()?;
    let pins = pin_lines(&i.vbmeta)?;
    if let Some(p) = &i.programs {
        std::fs::metadata(p).map_err(|e| format!("{p}: {e}"))?;
    }
    let mut phone = connect()?;
    let f = read_facts(&mut phone);
    // The answer first, before anything else is said or done.
    let (can, why) = verdict(&f);
    writable(&f)?;
    let (partition, room) = target(&f)?;
    let model = known::find(&f.product);
    match (can, i.trial.is_some(), i.untested) {
        (true, true, _) => println!("Lumen is proven on this model ({:?}).\n", f.product),
        (true, false, _) => println!("{why}\n"),
        // A try is what an untested phone is for: it can be undone exactly (D108).
        (false, true, _) => println!(
            "Lumen has not run on this model ({:?}) before: this try is how to find out. Only `{partition}` is \
             written; if Lumen does not start, put the phone in fastboot mode again (its key combination) and \
             run `lumen-install restore`.\n",
            f.product
        ),
        (false, false, true) => println!(
            "Lumen is not marked proven on this model ({:?}); you say it ran in a try on this phone.\n",
            f.product
        ),
        (false, false, false) => {
            return Err(format!(
                "{why}\nTo find out on this phone: `lumen-install try --write` (it can be undone). To install \
                 after a try that worked: add --untested-model. Nothing was sent to the phone."
            ));
        }
    }
    let skips_ramdisk = model.as_ref().is_some_and(|m| m.skips_ramdisk);
    let (name, id) = model.map_or((f.product.clone(), "no record".to_string()), |m| (m.name, m.id));
    let room = usize::try_from(room).map_err(|_| "partition size".to_string())?;
    let stock = bootimg::phone::Stock { image: &boot, vendor_ramdisk, room: Some(room), skips_ramdisk };
    let archive = match i.trial {
        // The try settings sit in front of the signed archive: cut short, there is no program to start.
        Some(secs) => bootimg::phone::try_archive(&ramdisk, secs),
        None if pins.is_empty() => ramdisk,
        None => bootimg::phone::phone_archive(&ramdisk, &pins),
    };
    let built = bootimg::phone::image(&stock, &archive).map_err(|e| format!("{}: {e}", i.boot))?;
    // The way back first: the phone's own image, kept before anything is written. An earlier copy is the
    // original and stays.
    let dir = keep_dir(i.keep.as_deref(), &f);
    let kept = dir.join(format!("{partition}.img"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    match std::fs::read(&kept) {
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::write(&kept, &boot).map_err(|e| format!("{}: {e}", kept.display()))?;
            if std::fs::read(&kept).ok().as_deref() != Some(boot.as_slice()) {
                return Err(format!("{}: the copy does not read back. Nothing was sent.", kept.display()));
            }
        }
        Err(e) => return Err(format!("{}: {e}. Nothing was sent.", kept.display())),
    }
    println!(
        "Phone: {} ({}). Lumen's ramdisk is signed by key {} (ml-dsa-87 + ed25519).\n\
         Image: {} KiB for `{partition}` ({} KiB), from {} (header v{}), ramdisk as {:?}; {} dm-verity values \
         of the maker's partitions.\n\
         The phone's own image is kept in {} (`lumen-install restore` writes it back).\n",
        name,
        id,
        key.id(),
        built.bytes.len() / 1024,
        room / 1024,
        i.boot,
        built.header_version,
        built.packing,
        pins.len(),
        kept.display()
    );
    let word = match i.trial {
        Some(secs) => {
            println!(
                "This is a try: only `{partition}` is written. Lumen then runs with every part of the phone's \
                 storage held read-only: the system that is on the phone and its data stay exactly as they \
                 are, and nothing you do in Lumen is kept. It restarts after {secs} s. While it is written, \
                 the phone starts Lumen, not its own system.\n\
                 Afterwards: `lumen-install restore` puts the phone back as it was; `lumen-install install` \
                 keeps Lumen (that erases the phone's data)."
            );
            "try"
        }
        None => {
            println!(
                "Installing erases this phone's data: Lumen cannot read another system's data and makes the \
                 data partition new when you choose a PIN. (Data of an earlier Lumen on this phone stays.)"
            );
            "erase"
        }
    };
    if !i.erase {
        println!("Type `{word}` and Enter to write, anything else to stop:");
        let mut line = String::new();
        io::stdin().read_line(&mut line).map_err(|e| e.to_string())?;
        if line.trim() != word {
            return Err("stopped. Nothing was written to the phone.".into());
        }
    }
    write(&mut phone, &f, &partition, &built.bytes)?;
    println!("Written to `{partition}`. The phone restarts into Lumen.");
    let _ = phone.reboot();
    let Some(programs) = &i.programs else {
        println!(
            "If the phone shows \"Setting up Lumen\" or \"Trying Lumen\", it waits for its programs: \
             `lumen-install programs --image FILE`."
        );
        return Ok(());
    };
    println!("Waiting for the phone to ask for Lumen's programs (up to {} s)…", SETUP_WAIT.as_secs());
    let start = std::time::Instant::now();
    let conn = loop {
        match lumlink::open(None) {
            Ok(c) => break c,
            Err(e) if start.elapsed() > SETUP_WAIT => {
                println!(
                    "Lumen is written. The phone did not ask for its programs in that time ({e}).\n\
                     - Lumen's welcome or PIN screen shows: it has them already, nothing more to do.\n\
                     - It shows \"Setting up Lumen\" or \"Trying Lumen\": `lumen-install programs --image {programs}`"
                );
                return Ok(());
            }
            Err(_) => std::thread::sleep(std::time::Duration::from_secs(2)),
        }
    };
    match send_programs(conn, programs) {
        // The phone started straight into Lumen: the programs it holds are the ones this ramdisk names.
        Err(e) if e.contains(lumproto::NOT_IN_SETUP) => {
            println!("The phone has Lumen's programs already and started with them.");
            Ok(())
        }
        other => other,
    }
}

/// The partition whose kept image `restore` writes back: the one of the slot now booted if it was kept, else
/// the same partition of the other slot (`names`: the files in the folder of kept images).
fn kept_partition(names: &[String], now: &str) -> Option<String> {
    let has = |p: &str| names.iter().any(|n| n.strip_suffix(".img") == Some(p));
    if has(now) {
        return Some(now.to_string());
    }
    let (base, slot) = now.rsplit_once('_')?;
    let other = format!("{base}_{}", if slot == "a" { "b" } else { "a" });
    (matches!(slot, "a" | "b") && has(&other)).then_some(other)
}

fn restore(args: &[String]) -> Result<(), String> {
    let i = install_args(args, true)?;
    let mut phone = connect()?;
    let f = read_facts(&mut phone);
    writable(&f)?;
    let (mut partition, mut room) = target(&f)?;
    let dir = keep_dir(i.keep.as_deref(), &f);
    let from = match &i.image {
        Some(p) => std::path::PathBuf::from(p),
        None => {
            // The partition the image was taken from, by the name it was kept under: a phone with two slots
            // may have changed slot by itself since (its bootloader does after starts nobody confirmed).
            let names: Vec<String> = std::fs::read_dir(&dir)
                .map(|d| d.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
                .unwrap_or_default();
            if let Some(kept) = kept_partition(&names, &partition).filter(|k| *k != partition) {
                let var = format!("partition-size:{kept}");
                room = phone.getvar(&var).ok().and_then(|v| fastboot::number(&v)).unwrap_or(room);
                partition = kept;
            }
            dir.join(format!("{partition}.img"))
        }
    };
    let image = std::fs::read(&from).map_err(|e| {
        format!("{}: {e}\nGive the phone's own image of `{partition}` with --image. Nothing was sent.", from.display())
    })?;
    if image.len() as u64 > room {
        return Err(format!(
            "{}: {} KiB, `{partition}` holds {} KiB: not this phone's image. Nothing was sent.",
            from.display(),
            image.len() / 1024,
            room / 1024
        ));
    }
    // An image of this kind at least: the bootloader would start whatever is written here.
    let stock = bootimg::phone::Stock { image: &image, vendor_ramdisk: None, room: None, skips_ramdisk: false };
    if let Err(e) = bootimg::phone::image(&stock, &[]) {
        return Err(format!("{}: not a boot image ({e}). Nothing was sent.", from.display()));
    }
    println!("Writing {} ({} KiB) back to `{partition}`…", from.display(), image.len() / 1024);
    write(&mut phone, &f, &partition, &image)?;
    // On a phone with two slots: the slot the image belongs to is the one to start.
    if let Some(slot) = partition.rsplit_once('_').map(|(_, s)| s).filter(|s| matches!(*s, "a" | "b")) {
        match phone.set_active(slot) {
            Ok(_) => println!("Slot {slot} is the one the phone starts."),
            Err(e) => {
                println!("The bootloader did not confirm starting slot {slot} ({e}): choose it in the bootloader.")
            }
        }
    }
    println!(
        "Written. The phone restarts into its own system. After a try, everything is as it was. After an \
         install, that system cannot read Lumen's data and will ask to erase the phone."
    );
    let _ = phone.reboot();
    Ok(())
}

fn run(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        // Written to the start-up partition where the bootloader starts nothing from memory (D108).
        Some("try") if args.iter().any(|a| a == "--write") => install(args.get(1..).unwrap_or_default()),
        Some("try") => try_it(args.get(1..).unwrap_or_default()),
        Some("keep") => install(args.get(1..).unwrap_or_default()),
        Some("check") => {
            let mut phone = connect()?;
            // `getvar all`, and where a bootloader has none, the few values asked one by one.
            let f = read_facts(&mut phone);
            if f == Facts::default() {
                return Err("the bootloader answers no question about itself".into());
            }
            print!("{}", report(&f));
            Ok(())
        }
        Some("programs") => programs(args.get(1..).unwrap_or_default()),
        Some("install") => install(args.get(1..).unwrap_or_default()),
        Some("restore") => restore(args.get(1..).unwrap_or_default()),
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

    fn sized(slot: Option<&str>, sizes: &[(&str, u64)]) -> Facts {
        Facts {
            slot: slot.map(str::to_string),
            sizes: sizes.iter().map(|(n, s)| (n.to_string(), *s)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn the_partition_written_is_init_boot_where_the_phone_has_one_in_the_booted_slot() {
        // One slot, no init_boot: boot.
        assert_eq!(target(&sized(None, &[("boot", 32 << 20), ("recovery", 32 << 20)])), Ok(("boot".into(), 32 << 20)));
        // Two slots with init_boot: the booted slot's init_boot, never boot, never the other slot.
        let two = [("boot_a", 64 << 20), ("boot_b", 64 << 20), ("init_boot_a", 8 << 20), ("init_boot_b", 8 << 20)];
        assert_eq!(target(&sized(Some("b"), &two)), Ok(("init_boot_b".into(), 8 << 20)));
        // A bootloader that lists the plain name on a phone with slots: as it names it.
        assert_eq!(target(&sized(Some("a"), &[("boot", 64 << 20)])), Ok(("boot".into(), 64 << 20)));
        // The other slot alone is not a place to write, and without a size nothing is fitted.
        assert!(target(&sized(Some("a"), &[("boot_b", 64 << 20)])).is_err());
        assert!(target(&sized(None, &[("recovery", 32 << 20)])).is_err());
    }

    #[test]
    fn install_needs_its_three_files_and_restore_takes_none_of_them() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let i = install_args(
            &args(&[
                "--boot",
                "b",
                "--ramdisk",
                "r",
                "--key",
                "k",
                "--vbmeta",
                "v1",
                "--vbmeta",
                "v2",
                "--erase-my-data",
            ]),
            false,
        )
        .unwrap();
        assert_eq!((i.vbmeta.len(), i.erase, i.programs.is_none()), (2, true, true));
        assert!(install_args(&args(&["--boot", "b", "--ramdisk", "r"]), false).unwrap_err().contains("--key"));
        assert!(install_args(&args(&["--image", "x"]), false).is_err());
        assert_eq!(install_args(&args(&["--image", "x"]), true).unwrap().image.as_deref(), Some("x"));
        assert!(install_args(&args(&["--boot", "b"]), true).is_err());
        // Asking is the default: nothing but the option itself skips the question.
        assert!(!install_args(&args(&["--boot", "b", "--ramdisk", "r", "--key", "k"]), false).unwrap().erase);
    }

    #[test]
    fn the_kept_image_has_a_folder_per_phone_made_of_safe_characters_only() {
        let f = Facts { product: "k62/../v1".into(), serial: "AB 12;rm".into(), ..Default::default() };
        let dir = keep_dir(None, &f);
        assert_eq!(dir.file_name().and_then(|n| n.to_str()), Some("k62v1-AB12rm"));
        assert_eq!(dir.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()), Some("lumen-install"));
        assert_eq!(keep_dir(Some("/x/y"), &f), std::path::PathBuf::from("/x/y"));
        assert_eq!(keep_dir(None, &Facts::default()).file_name().and_then(|n| n.to_str()), Some("phone"));
    }

    #[test]
    fn the_phones_words_reach_the_terminal_without_control_characters() {
        assert_eq!(shown(b"lum: kept\x1b]52;c;aGk=\x07, \x1b[2Jdone\r\n\xff"), "kept]52;c;aGk=, [2Jdone\n\u{fffd}");
    }

    #[test]
    fn a_locked_bootloader_or_the_recoverys_fastboot_is_never_written_to() {
        assert!(writable(&Facts { unlocked: Some(false), ..Default::default() }).is_err());
        assert!(writable(&Facts { unlocked: Some(true), userspace: true, ..Default::default() }).is_err());
        assert!(writable(&Facts { unlocked: Some(true), ..Default::default() }).is_ok());
    }

    #[test]
    fn the_answer_to_can_it_be_installed_names_the_reason() {
        let ask = |f: &Facts| verdict(f);
        // Locked, or the recovery's fastboot: no, whatever the model.
        let (can, why) = ask(&Facts { unlocked: Some(false), ..Default::default() });
        assert!(!can && why.contains("locked"), "{why}");
        let (can, why) = ask(&Facts { unlocked: Some(true), userspace: true, ..Default::default() });
        assert!(!can && why.contains("recovery"), "{why}");
        // A model Lumen has no record of: not yet, and nothing is written.
        let (can, why) = ask(&Facts { product: "never-heard-of".into(), unlocked: Some(true), ..Default::default() });
        assert!(!can && why.contains("no record") && why.contains("not yet"), "{why}");
        // The model marked proven in `devices/`: yes, when the partition's size is known.
        let proven = known::PROFILES.iter().find_map(|(_, p)| {
            let name = p.lines().find_map(|l| l.split_once('=').filter(|(k, _)| k.trim() == "fastboot_product"))?.1;
            let name = name.split('#').next()?.trim().trim_matches('"').split(',').next()?.trim().to_string();
            known::find(&name).filter(|m| m.support == known::Support::Proven).map(|_| name)
        });
        if let Some(product) = proven {
            let with = Facts {
                product: product.clone(),
                unlocked: Some(true),
                sizes: vec![("boot".into(), 32 << 20)],
                ..Default::default()
            };
            let (can, why) = ask(&with);
            assert!(can && why.contains("`boot` (32 MiB)") && why.contains("erased"), "{why}");
            // The same model with no size told: no.
            let (can, why) = ask(&Facts { product, unlocked: Some(true), ..Default::default() });
            assert!(!can && why.contains("size"), "{why}");
        }
    }

    #[test]
    fn restore_follows_the_slot_the_image_was_kept_from() {
        let names = |n: &[&str]| n.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // One slot, or the slot still booted: that partition.
        assert_eq!(kept_partition(&names(&["boot.img"]), "boot").as_deref(), Some("boot"));
        assert_eq!(kept_partition(&names(&["init_boot_a.img", "x"]), "init_boot_a").as_deref(), Some("init_boot_a"));
        // The bootloader moved to the other slot since: the image goes back where it came from.
        assert_eq!(kept_partition(&names(&["boot_a.img"]), "boot_b").as_deref(), Some("boot_a"));
        // Nothing kept, or another partition's image: none.
        assert_eq!(kept_partition(&names(&[]), "boot"), None);
        assert_eq!(kept_partition(&names(&["boot_a.img"]), "init_boot_b"), None);
        assert_eq!(kept_partition(&names(&["boot_b.img"]), "boot"), None);
    }

    #[test]
    fn a_written_try_always_has_a_time_limit_and_install_never_becomes_one() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let files = ["--boot", "b", "--ramdisk", "r", "--key", "k"];
        let with = |more: &[&str]| install_args(&args(&[&files[..], more].concat()), false);
        assert_eq!(with(&["--write"]).unwrap().trial, Some(TRIAL_SECS));
        assert_eq!(with(&["--write", "--limit", "60"]).unwrap().trial, Some(60));
        assert_eq!(with(&["--limit", "60", "--write"]).unwrap().trial, Some(60));
        assert!(with(&["--write", "--limit", "0"]).is_err());
        assert!(with(&["--write", "--limit", "999999"]).is_err());
        // Plain install: no try, no --limit, and `--yes` does not stand in for the word `erase`.
        assert_eq!(with(&[]).unwrap().trial, None);
        assert!(with(&["--limit", "60"]).is_err());
        assert!(with(&["--yes"]).is_err());
        assert!(with(&["--write", "--yes"]).unwrap().erase);
    }
}
