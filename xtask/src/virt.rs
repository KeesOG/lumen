//! `cargo xtask virt`: Lumen's start on a virtual phone with Google's generic kernel (D91, AUDIT U1 second half).
//!
//! What a GKI phone has is put together from real parts: Google's prebuilt generic arm64 kernel in a `boot` image
//! (header v4), the virtual device's module ramdisk (the one Google builds for its own virtual phone: the storage
//! driver is a module in it) in a `vendor_boot` image with a bootconfig, and an `init_boot` image with a stand-in
//! generic ramdisk. Then the steps of a real install and start:
//!
//! 1. Lumen's ramdisk goes into `init_boot` the way `xtask image` puts it there (`gki::with_ramdisk`).
//! 2. The bootloader's part, done here with Lumen's readers: the kernel out of `boot`, the vendor ramdisk with the
//!    generic one right after it, the bootconfig behind them.
//! 3. QEMU runs that kernel with a disk whose partition table names `system_a`, `vendor_a`, `vendor_b` and no
//!    `super` (the Android 8/9 layout).
//!
//! Passed when the kernel log shows Lumen's init loading the vendor's modules, the partition arriving after them,
//! and the booted slot's `vendor` and `system` mounted. The parts are downloads kept outside the repo
//! (`<corpus>/.virt/dl`, `<corpus>/.tools/qemu`); the command says what is missing.

use super::{R, build_as, root};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const KERNEL: &str = "kernel-6.6-lz4";
const VENDOR_RAMDISK: &str = "initramfs.img";
const SOURCE: &str = "https://android.googlesource.com/kernel/prebuilts";
/// The phone's own storage is on the PCI devices at 5 (virtio) and 6 (a USB controller); another USB controller
/// at 7 is the "card slot".
const BOOTCONFIG: &str = "androidboot.slot_suffix = \"_a\"\nandroidboot.hardware = \"virt\"\n\
                          androidboot.boot_devices = \"0000:00:05.0,0000:00:06.0\"\n";

#[derive(Clone, Copy, PartialEq)]
enum Disk {
    /// On the driver that is a module: there as soon as the module is.
    Virtio,
    /// On USB, plugged in after init has loaded the modules: init has to wait for it.
    LateUsb,
    /// As `Virtio`, with a second disk on the other USB controller whose partitions carry the same names.
    WithCard,
    /// The virtio disk, started the way the installer's `try` starts a phone.
    Try,
    /// The virtio disk after someone changed one byte of the hash tree of Lumen's programs partition (D103).
    Tampered,
    /// A phone with no partition for Lumen's programs: they lie at the end of its data partition (D107).
    InData,
    /// That phone before set-up: nothing at the end of its data partition yet.
    InDataEmpty,
}
/// How long the virtual phone gets (the CPU is emulated: a start takes about half a minute).
const LIMIT: Duration = Duration::from_secs(240);
/// How long the try run lasts before Lumen restarts by itself.
const TRY_SECS: u64 = 12;

fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn padded(out: &mut Vec<u8>, part: &[u8], page: usize) {
    out.extend_from_slice(part);
    out.resize(out.len().div_ceil(page) * page, 0);
}

/// A `boot` or `init_boot` image, header v4 (AOSP `boot_img_hdr_v4`).
fn boot_v4(kernel: &[u8], ramdisk: &[u8]) -> Vec<u8> {
    let mut img = vec![0u8; 4096];
    img[..8].copy_from_slice(b"ANDROID!");
    put(&mut img, 8, kernel.len() as u32);
    put(&mut img, 12, ramdisk.len() as u32);
    put(&mut img, 20, 1584);
    put(&mut img, 40, 4);
    padded(&mut img, kernel, 4096);
    padded(&mut img, ramdisk, 4096);
    img
}

/// A `vendor_boot` image, header v4, one ramdisk (AOSP `vendor_boot_img_hdr_v4`).
fn vendor_boot_v4(ramdisk: &[u8], bootconfig: &str) -> Vec<u8> {
    let page = 4096;
    let mut img = vec![0u8; 2128];
    img[..8].copy_from_slice(b"VNDRBOOT");
    put(&mut img, 8, 4);
    put(&mut img, 12, page as u32);
    put(&mut img, 24, ramdisk.len() as u32);
    put(&mut img, 2096, 2128);
    put(&mut img, 2112, 108);
    put(&mut img, 2116, 1);
    put(&mut img, 2120, 108);
    put(&mut img, 2124, bootconfig.len() as u32);
    img.resize(page, 0);
    padded(&mut img, ramdisk, page);
    let mut entry = vec![0u8; 108];
    put(&mut entry, 0, ramdisk.len() as u32);
    put(&mut entry, 8, 1); // platform
    padded(&mut img, &entry, page);
    padded(&mut img, bootconfig.as_bytes(), page);
    img
}

/// The bootconfig as a bootloader puts it behind the ramdisks (kernel `Documentation/admin-guide/bootconfig`):
/// the text, padded so the whole ends on 4 bytes, its size, the sum of its bytes, the magic.
fn bootconfig_trailer(before: usize, text: &str) -> Vec<u8> {
    let mut data = text.as_bytes().to_vec();
    data.push(0);
    while !(before + data.len()).is_multiple_of(4) {
        data.push(0);
    }
    let sum: u32 = data.iter().fold(0u32, |s, &b| s.wrapping_add(b as u32));
    let size = data.len() as u32;
    data.extend_from_slice(&size.to_le_bytes());
    data.extend_from_slice(&sum.to_le_bytes());
    data.extend_from_slice(b"#BOOTCONFIG\n");
    data
}

fn sh(cmd: &mut Command) -> R<String> {
    let out = cmd.output().map_err(|e| format!("{cmd:?}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{cmd:?}: {}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// A disk with a GPT and ext4 partitions made from small trees; each tree's `build.prop` names its partition.
/// The bytes kept for Lumen's programs at the end of a data partition (D107; init's `storage::PROGRAMS_RESERVE`).
const RESERVE: u64 = 64 << 20;

/// `programs`: where Lumen's programs image goes. `Some(true)`: a partition of its own. `Some(false)`: the phone
/// has no such partition and the image lies at the end of its data partition. `None`: as that, nothing written.
fn disk(dir: &Path, programs: &[u8], own: Option<bool>) -> R<(PathBuf, u64)> {
    let own_partition = own == Some(true);
    let path = dir.join(match own {
        Some(true) => "disk.img",
        Some(false) => "disk-data.img",
        None => "disk-data-empty.img",
    });
    let _ = fs::remove_file(&path);
    sh(Command::new("truncate").arg("-s").arg(if own_partition { "160M" } else { "300M" }).arg(&path))?;
    let parts = ["misc", "system_a", "vendor_a", "vendor_b"];
    // `userdata` stands for another system's data: bytes Lumen does not know, which a try must leave as they are.
    let table: String = parts
        .iter()
        .map(|p| format!("name={p}, size=32M\n"))
        .chain(if own_partition {
            vec!["name=userdata, size=16M\n".to_string(), "name=lumen, size=8M\n".to_string()]
        } else {
            vec!["name=userdata, size=160M\n".to_string()]
        })
        .collect();
    let mut sfdisk = Command::new("sfdisk")
        .arg("-q")
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| format!("sfdisk: {e}"))?;
    let script = format!("label: gpt\n{table}");
    sfdisk.stdin.take().ok_or("sfdisk: no stdin")?.write_all(script.as_bytes()).map_err(|e| e.to_string())?;
    if !sfdisk.wait().map_err(|e| e.to_string())?.success() {
        return Err("sfdisk failed".into());
    }
    let dump = sh(Command::new("sfdisk").arg("-d").arg(&path))?;
    for (i, name) in parts.iter().enumerate().skip(1) {
        // "disk.img2 : start=       67584, size=       65536, type=…, name="system_a""
        let line = dump.lines().find(|l| l.contains(&format!("name=\"{name}\""))).ok_or("sfdisk -d: partition")?;
        let start: u64 = line
            .split("start=")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.trim().parse().ok())
            .ok_or("sfdisk -d: start")?;
        let tree = dir.join(format!("tree{i}"));
        let _ = fs::remove_dir_all(&tree);
        // A system image holds the root directory, its files under /system.
        let files = if name.starts_with("system") { tree.join("system") } else { tree.clone() };
        fs::create_dir_all(files.join("etc")).map_err(|e| e.to_string())?;
        fs::write(files.join("build.prop"), format!("ro.lumen.virt.partition={name}\n")).map_err(|e| e.to_string())?;
        sh(Command::new("mke2fs")
            .args(["-q", "-F", "-t", "ext4", "-d"])
            .arg(&tree)
            .arg("-E")
            .arg(format!("offset={}", start * 512))
            .arg(&path)
            .arg("30M"))?;
    }
    let line = dump.lines().find(|l| l.contains("name=\"userdata\"")).ok_or("sfdisk -d: userdata")?;
    let start: u64 = line
        .split("start=")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.trim().parse().ok())
        .ok_or("sfdisk -d: start of userdata")?;
    use std::io::{Seek, SeekFrom};
    let mut f = fs::OpenOptions::new().write(true).open(&path).map_err(|e| e.to_string())?;
    f.seek(SeekFrom::Start(start * 512)).map_err(|e| e.to_string())?;
    f.write_all(&b"another system's data ".repeat(190_000)).map_err(|e| e.to_string())?;
    if !own_partition {
        // D107: the image in the last 64 MiB of the data partition (160 MiB here, whole blocks).
        let at = start * 512 + (160 << 20) - RESERVE;
        if own.is_some() {
            f.seek(SeekFrom::Start(at)).map_err(|e| e.to_string())?;
            f.write_all(programs).map_err(|e| e.to_string())?;
        }
        return Ok((path, at));
    }
    // Lumen's programs partition (D103): the image with its hash tree, as set-up mode will write it.
    let line = dump.lines().find(|l| l.contains("name=\"lumen\"")).ok_or("sfdisk -d: lumen")?;
    let at: u64 = line
        .split("start=")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .and_then(|s| s.trim().parse().ok())
        .ok_or("sfdisk -d: start of lumen")?;
    f.seek(SeekFrom::Start(at * 512)).map_err(|e| e.to_string())?;
    f.write_all(programs).map_err(|e| e.to_string())?;
    Ok((path, at * 512))
}

fn corpus() -> PathBuf {
    std::env::var_os("LUMEN_CORPUS").map(PathBuf::from).unwrap_or_else(|| root().join(".private/corpus"))
}

/// Whether the kernel and the vendor ramdisk the virtual phone starts from are on this PC.
pub fn parts_present() -> bool {
    let parts = corpus().join(".virt/dl");
    parts.join(KERNEL).is_file() && parts.join(VENDOR_RAMDISK).is_file()
}

pub fn run(device: &str) -> R<()> {
    let corpus = corpus();
    let parts = corpus.join(".virt/dl");
    let read = |name: &str| {
        fs::read(parts.join(name)).map_err(|e| {
            format!(
                "{}: {e}\nThe virtual phone needs Google's prebuilt kernel `{KERNEL}` ({SOURCE}/6.6/arm64) and the \
                 virtual device's `{VENDOR_RAMDISK}` ({SOURCE}/common-modules/virtual-device/6.6/arm64) in {}",
                name,
                parts.display()
            )
        })
    };
    let (kernel_lz4, vendor_ramdisk) = (read(KERNEL)?, read(VENDOR_RAMDISK)?);
    // The vendor ramdisk as a phone maker builds it: the generic kernel's own modules are the copies signed by
    // that kernel's build (it lets no other copy export its protected symbols); the virtual device's ramdisk
    // carries copies signed by another build, so each is swapped for the signed one of the same name.
    let (archive, _) = bootimg::lz4::unlegacy(&vendor_ramdisk, 1 << 30)?;
    let mut repacked = bootimg::cpio::Archive::new();
    let mut swapped = 0;
    for e in bootimg::cpio::entries(&archive)? {
        let file = e.name.rsplit('/').next().unwrap_or_default();
        match fs::read(parts.join("gki").join(file)) {
            Ok(signed) if e.is_file() && file.ends_with(".ko") => {
                swapped += 1;
                repacked.raw(&e.name, e.mode, &signed);
            }
            _ => repacked.raw(&e.name, e.mode, e.data),
        }
    }
    if swapped == 0 {
        return Err(format!("no signed generic modules in {}/gki (crates/corpus/virt-fetch.sh)", parts.display()));
    }
    // LZ4 as most GKI phones pack it; `LUMEN_VIRT_VENDOR=gzip` for a phone whose ramdisks are gzip (corpus:
    // Fairphone 5).
    let gzip = std::env::var("LUMEN_VIRT_VENDOR").as_deref() == Ok("gzip");
    let pack = |archive: &[u8]| if gzip { bootimg::gzip::store(archive) } else { bootimg::lz4::legacy(archive) };
    let vendor_ramdisk = pack(&repacked.finish());
    let local = corpus.join(".tools/qemu/root/usr");
    let qemu = if local.join("bin/qemu-system-aarch64").is_file() {
        local.join("bin/qemu-system-aarch64")
    } else {
        PathBuf::from("qemu-system-aarch64")
    };
    let dir = root().join("target/virt");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    // The phone as it comes: three images in the GKI formats.
    let mut stock = bootimg::cpio::Archive::new();
    stock.file("init", 0o755, b"the stand-in for Android's first-stage init: never run\n");
    let stock = pack(&stock.finish());
    let boot = boot_v4(&kernel_lz4, &[]);
    let init_boot = boot_v4(&[], &stock);
    let vendor_boot = vendor_boot_v4(&vendor_ramdisk, BOOTCONFIG);

    // Step 1, the install: Lumen's ramdisk into init_boot.
    let mut a = bootimg::cpio::Archive::new();
    for d in ["dev", "proc", "sys", "tmp", "lumen"] {
        a.dir(d);
    }
    a.char_dev("dev/console", 0o600, 5, 1);
    let init = build_as(device, "lumen-init", true)?;
    a.file("init", 0o755, &fs::read(&init).map_err(|e| format!("{}: {e}", init.display()))?);
    a.file("lumen/boot.conf", 0o644, b"# written by `cargo xtask virt`\nbuild=dev\n");
    // D103: a programs partition with one file in it, its root in the signed pin file.
    let hello = ("lumen/bin/hello".to_string(), b"a program of Lumen's, read through dm-verity\n".to_vec());
    let (programs, values) = crate::programs_image(&[hello])?;
    a.dir("lumen/bin");
    a.file("lumen/verity", 0o644, format!("{}\n", values.pin_line()).as_bytes());
    let archive = a.finish();
    let vendor = bootimg::gki::VendorBoot::parse(&vendor_boot)?;
    let old = bootimg::gki::Boot::parse(&init_boot)?;
    let mut packing =
        bootimg::gki::Packing::for_phone(&init_boot[old.ramdisk.clone()], vendor_boot.get(vendor.ramdisk.clone()));
    // To see what the kernel does with another packing behind the vendor's (the reason for `for_phone`).
    match std::env::var("LUMEN_VIRT_PACKING").as_deref() {
        Ok("plain") => packing = bootimg::gki::Packing::Plain,
        Ok("gzip") => packing = bootimg::gki::Packing::Gzip,
        _ => {}
    }
    let init_boot = bootimg::gki::with_ramdisk(&init_boot, &packing.pack(&archive))?;
    for (name, img) in [("boot.img", &boot), ("init_boot.img", &init_boot), ("vendor_boot.img", &vendor_boot)] {
        fs::write(dir.join(name), img).map_err(|e| e.to_string())?;
    }

    // Step 2, the bootloader: the kernel out of `boot`, the ramdisks one after the other, the bootconfig.
    let b = bootimg::gki::Boot::parse(&boot)?;
    let (kernel, _) = bootimg::lz4::unlegacy(&boot[b.kernel], 256 << 20)?;
    let generic = bootimg::gki::Boot::parse(&init_boot)?;
    let mut initrd = vendor_boot[vendor.ramdisk.clone()].to_vec();
    initrd.extend_from_slice(&init_boot[generic.ramdisk]);
    let config = String::from_utf8_lossy(&vendor_boot[vendor.bootconfig.clone()]).into_owned();
    let trailer = bootconfig_trailer(initrd.len(), &config);
    initrd.extend_from_slice(&trailer);
    fs::write(dir.join("kernel"), &kernel).map_err(|e| e.to_string())?;
    fs::write(dir.join("initrd"), &initrd).map_err(|e| e.to_string())?;
    // The same phone started once by the installer's `try`: the signed archive plus the installer's settings.
    let tried =
        bootimg::gki::with_ramdisk(&init_boot, &packing.pack(&bootimg::phone::try_archive(&archive, TRY_SECS)))?;
    let mut initrd = vendor_boot[vendor.ramdisk.clone()].to_vec();
    initrd.extend_from_slice(&tried[bootimg::gki::Boot::parse(&tried)?.ramdisk]);
    initrd.extend_from_slice(&bootconfig_trailer(initrd.len(), &config));
    fs::write(dir.join("initrd-try"), &initrd).map_err(|e| e.to_string())?;
    let (disk, programs_at) = disk(&dir, &programs, Some(true))?;
    let (disk_data, _) = self::disk(&dir, &programs, Some(false))?;
    let (disk_empty, _) = self::disk(&dir, &programs, None)?;
    println!(
        "virt: kernel {} MiB (from boot v4), vendor ramdisk {} KiB + Lumen's {} KiB as {packing:?} (init_boot v4), \
         bootconfig {} bytes",
        kernel.len() >> 20,
        vendor.ramdisk.len() >> 10,
        generic_len(&init_boot)? >> 10,
        config.len()
    );

    // Step 3: the phone, once per case.
    let runs = [
        ("virtio disk", Disk::Virtio),
        ("USB disk, plugged in late", Disk::LateUsb),
        ("a card with the same partition names", Disk::WithCard),
        ("try mode: started once from memory on a phone with another system's data", Disk::Try),
        ("one byte of the programs partition's hash tree changed", Disk::Tampered),
        ("no partition for Lumen's programs: they lie at the end of the data partition", Disk::InData),
        ("that phone before set-up: nothing at the end of the data partition yet", Disk::InDataEmpty),
    ];
    for (name, kind) in runs {
        let start = Instant::now();
        if kind == Disk::Tampered {
            use std::io::{Read, Seek, SeekFrom, Write};
            let at = programs_at + values.tree_offset + 100;
            let mut f = fs::OpenOptions::new().read(true).write(true).open(&disk).map_err(|e| e.to_string())?;
            let mut b = [0u8; 1];
            f.seek(SeekFrom::Start(at)).and_then(|_| f.read_exact(&mut b)).map_err(|e| e.to_string())?;
            b[0] ^= 1;
            f.seek(SeekFrom::Start(at)).and_then(|_| f.write_all(&b)).map_err(|e| e.to_string())?;
        }
        let disk = match kind {
            Disk::InData => &disk_data,
            Disk::InDataEmpty => &disk_empty,
            _ => &disk,
        };
        let before = crate::sha256_file(disk)?;
        let mut proof = phone(&dir, &qemu, &local, disk, kind)?;
        if kind == Disk::InDataEmpty {
            // Getting ready for set-up writes nothing: the data partition holds another system's data until the
            // image arrives.
            if crate::sha256_file(disk)? != before {
                return Err("virt: waiting in set-up mode changed the phone's storage".into());
            }
            proof.push("the disk is byte for byte as before (nothing is written until an image arrives)".into());
        }
        // The whole disk, byte for byte: a try may not change one of them.
        if kind == Disk::Try {
            let after = crate::sha256_file(disk)?;
            if after != before {
                return Err(format!(
                    "virt: the try changed the phone's storage (sha256 {before} before, {after} after)"
                ));
            }
            proof.push(format!(
                "the disk is byte for byte as before the try (sha256 {})",
                before.get(..16).unwrap_or("")
            ));
        }
        println!("virt: {name}");
        for p in &proof {
            println!("virt:   {p}");
        }
        println!("virt: {name}: ok ({} s)", start.elapsed().as_secs());
    }
    Ok(())
}

/// Reads QEMU's picture of the screen (binary PPM) and says whether the splash is on it: not all one colour, and
/// brightest near the place the light sits (the upper middle).
fn screen_proof(shot: &Path) -> R<String> {
    let data = fs::read(shot).map_err(|e| format!("virt: no picture of the screen ({}): {e}", shot.display()))?;
    let mut fields = data.splitn(4, |b| b.is_ascii_whitespace());
    let (magic, w, h) = (fields.next(), fields.next(), fields.next());
    let num = |f: Option<&[u8]>| f.and_then(|f| std::str::from_utf8(f).ok()?.parse::<usize>().ok());
    let (Some(b"P6"), Some(w), Some(h), Some(rest)) = (magic, num(w), num(h), fields.next()) else {
        return Err("virt: the screen picture is not a PPM".into());
    };
    let pixels = rest.split_at(rest.iter().position(|b| b.is_ascii_whitespace()).map_or(0, |i| i + 1)).1;
    if pixels.len() < w * h * 3 || w == 0 || h == 0 {
        return Err(format!("virt: the screen picture is cut short ({w}x{h}, {} bytes)", pixels.len()));
    }
    let light = |x: usize, y: usize| pixels[(y * w + x) * 3..][..3].iter().map(|c| *c as u32).sum::<u32>();
    let (mut best, mut at) = (0, (0, 0));
    for y in (0..h).step_by(4) {
        for x in (0..w).step_by(4) {
            if light(x, y) > best {
                (best, at) = (light(x, y), (x, y));
            }
        }
    }
    let corner = light(2, 2);
    // QEMU's own "not active" notice is grey letters on black: the splash's sky has colour.
    let colour = |x: usize, y: usize| {
        let p = &pixels[(y * w + x) * 3..][..3];
        p.iter().max().map_or(0, |m| *m as u32) - p.iter().min().map_or(0, |m| *m as u32)
    };
    let coloured =
        (0..h).step_by(8).flat_map(|y| (0..w).step_by(8).map(move |x| (x, y))).filter(|(x, y)| colour(*x, *y) > 12);
    if coloured.count() < 200 {
        let _ = Command::new("magick").arg(shot).arg(shot.with_extension("png")).status();
        return Err(format!(
            "virt: the screen shows no picture of Lumen's ({w}x{h}; see .private/logs/virt-screen.png)"
        ));
    }
    let _ = Command::new("magick").arg(shot).arg(shot.with_extension("png")).status();
    if best <= corner + 60 {
        return Err(format!("virt: the screen is one colour ({w}x{h}): nothing was drawn"));
    }
    Ok(format!("screen {w}x{h}: the light is at {},{} (picture: .private/logs/virt-screen.png)", at.0, at.1))
}

/// One start of the virtual phone; the lines of Lumen's init that prove it, or what was not seen.
fn phone(dir: &Path, qemu: &Path, local: &Path, disk: &Path, kind: Disk) -> R<Vec<String>> {
    let late = kind == Disk::LateUsb;
    let mut cmd = Command::new(qemu);
    if qemu.starts_with(local) {
        cmd.env("LD_LIBRARY_PATH", local.join("lib"));
        cmd.arg("-L").arg(local.join("share/qemu"));
    }
    cmd.args(["-machine", "virt", "-cpu", "max", "-smp", "2", "-m", "2048", "-display", "none", "-no-reboot"])
        // The phone's screen: a mode-setting card whose driver is one of the vendor's modules (AUDIT U4).
        .args(["-device", "virtio-gpu-pci,xres=720,yres=1560"])
        .args(["-serial", "stdio"])
        .arg("-kernel")
        .arg(dir.join("kernel"))
        .arg("-initrd")
        .arg(dir.join(if kind == Disk::Try { "initrd-try" } else { "initrd" }))
        .args(["-append", "console=ttyAMA0 earlycon ignore_loglevel bootconfig panic=-1"])
        .arg("-drive")
        .arg(format!("if=none,file={},format=raw,id=d0", disk.display()));
    let monitor = dir.join("monitor.sock");
    let _ = fs::remove_file(&monitor);
    if late {
        // Only the USB controller at first: the disk is plugged in once init has loaded the modules and waits.
        cmd.args(["-device", "qemu-xhci,id=usb,addr=0x6"]);
    } else {
        cmd.args(["-device", "virtio-blk-pci,drive=d0,addr=0x5"]);
        if kind == Disk::WithCard {
            // The same image on a controller the bootloader does not name; USB is found before the module loads.
            let card = dir.join("card.img");
            fs::copy(disk, &card).map_err(|e| e.to_string())?;
            cmd.arg("-drive").arg(format!("if=none,file={},format=raw,id=d1", card.display()));
            cmd.args(["-device", "qemu-xhci,id=slot,addr=0x7", "-device", "usb-storage,drive=d1,bus=slot.0"]);
        }
    }
    cmd.arg("-monitor").arg(format!("unix:{},server=on,wait=off", monitor.display()));
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("{}: {e}", qemu.display()))?;
    let out = child.stdout.take().ok_or("qemu: no output")?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(out).split(b'\n').map_while(Result::ok) {
            if tx.send(String::from_utf8_lossy(&line).trim_end().to_string()).is_err() {
                break;
            }
        }
    });
    let logs = root().join(".private/logs");
    fs::create_dir_all(&logs).map_err(|e| e.to_string())?;
    let shot = logs.join("virt-screen.ppm");
    let _ = fs::remove_file(&shot);
    let start = Instant::now();
    let mut log = Vec::new();
    let mut plugged = None;
    // The storage step's last line, or the kernel giving up, ends the run.
    let ended = loop {
        match rx.recv_timeout(LIMIT.saturating_sub(start.elapsed())) {
            Ok(line) => {
                let end = (line.contains("lumen-init: storage: done")
                    && !matches!(kind, Disk::Try | Disk::InDataEmpty))
                    || line.contains("lumen-init: set-up mode (D105): waiting")
                    || line.contains("lumen-init: set-up: ") && !line.contains("(D107)")
                    || line.contains("lumen-init: time limit reached")
                    || line.contains("lumen-init: storage: no storage")
                    || line.contains("Kernel panic");
                if late && line.contains("lumen-init: kernel modules: /lib/modules") {
                    use std::os::unix::net::UnixStream;
                    let plug = UnixStream::connect(&monitor)
                        .and_then(|mut m| m.write_all(b"device_add usb-storage,drive=d0,bus=usb.0\n").map(|()| m));
                    // Kept open until the run ends: QEMU reads the command from it.
                    match plug {
                        Ok(m) => plugged = Some(m),
                        Err(e) => log.push(format!("virt: QEMU's monitor: {e}")),
                    }
                }
                // The splash's first frame is on screen: a picture of the virtual screen, while it still runs
                // (when the splash ends it lets go of the screen, and nothing else in this run takes it).
                if kind == Disk::Virtio && line.contains("lumen-init: splash: first frame shown") {
                    use std::os::unix::net::UnixStream;
                    if let Ok(mut m) = UnixStream::connect(&monitor) {
                        let _ = m.write_all(format!("screendump {}\n", shot.display()).as_bytes());
                        let wait = Instant::now();
                        while !shot.exists() && wait.elapsed() < Duration::from_secs(3) {
                            std::thread::sleep(Duration::from_millis(50));
                        }
                        std::thread::sleep(Duration::from_millis(200));
                    }
                }
                log.push(line);
                if end {
                    // A moment more for the lines right behind it (the kernel's panic text), and for the splash,
                    // which reports when it ends.
                    let until = Instant::now() + Duration::from_secs(8);
                    while let Ok(l) = rx.recv_timeout(Duration::from_millis(1500)) {
                        let splash = l.contains("lumen-init: splash:");
                        log.push(l);
                        if splash || Instant::now() > until {
                            break;
                        }
                    }
                    break true;
                }
            }
            Err(_) => break false,
        }
    };
    drop(plugged);
    let _ = child.kill(); // the QEMU this command started
    let _ = child.wait();
    let file = match kind {
        Disk::Virtio => "virt.log",
        Disk::LateUsb => "virt-usb.log",
        Disk::WithCard => "virt-card.log",
        Disk::Try => "virt-try.log",
        Disk::Tampered => "virt-tampered.log",
        Disk::InData => "virt-data.log",
        Disk::InDataEmpty => "virt-data-empty.log",
    };
    fs::write(logs.join(file), log.join("\n") + "\n").map_err(|e| e.to_string())?;

    let ours: Vec<&String> = log.iter().filter(|l| l.contains("lumen-init:")).collect();
    let line = |what: &str, needles: &[&str]| -> R<String> {
        let found = ours.iter().find(|l| needles.iter().all(|n| l.contains(n)));
        let text = found.map(|l| l.split("lumen-init: ").nth(1).unwrap_or(l).to_string());
        text.ok_or_else(|| {
            let tail: Vec<&str> = log.iter().rev().take(25).rev().map(String::as_str).collect();
            format!(
                "virt: not seen: {what} ({} s, {}); full log in .private/logs/{file}; its end:\n{}",
                start.elapsed().as_secs(),
                if ended { "the run ended" } else { "time limit" },
                tail.join("\n")
            )
        })
    };
    let mut proof = vec![
        line("Lumen's init as PID 1", &["Lumen", "starting"])?,
        line("the vendor's modules loaded from the ramdisk", &["kernel modules: /lib/modules", "loaded"])?,
    ];
    if late {
        proof.push(line(
            "the partition arriving after init went on",
            &["storage: /dev/block/by-name/", "appeared after"],
        )?);
    }
    // The screen's driver is a module: init's splash waits for the card and draws on it.
    proof.push(line("the screen's device arriving", &["display: /dev/dri/card0 appeared after"])?);
    proof.push(line("the splash drawn through the mode-setting interface", &["splash: ", "kms"])?);
    if kind == Disk::Virtio {
        proof.push(screen_proof(&shot)?);
    }
    proof.push(line("the plain layout", &["storage: no super partition"])?);
    proof.push(line("system of slot a", &["storage: system_a", "-> /system_root"])?);
    proof.push(line("vendor of slot a", &["storage: vendor_a", "-> /vendor"])?);
    if kind == Disk::Tampered {
        proof.push(line(
            "the changed programs partition refused",
            &["storage: lumen: the partition's hash tree does not match the pinned root", "not mounted"],
        )?);
        if ours.iter().any(|l| l.contains("-> /lumen/bin")) {
            return Err("virt: a changed programs partition was mounted".into());
        }
    } else if kind == Disk::InData {
        proof.push(line(
            "Lumen's programs from the end of the data partition, through dm-verity",
            &["storage: lumen (the end of the data partition, D107) ext4", "verity -> /lumen/bin"],
        )?);
    } else if kind == Disk::InDataEmpty {
        proof.push(line("nothing mounted from an empty reserve", &["storage: lumen: ", "not mounted"])?);
        proof.push(line("set-up given the reserve", &["set-up: the last 64 MiB of the data partition (D107)"])?);
        proof.push(line("set-up mode waiting", &["set-up mode (D105): waiting for Lumen's programs image"])?);
        if ours.iter().any(|l| l.contains("-> /lumen/bin")) {
            return Err("virt: programs were mounted from an empty reserve".into());
        }
    } else {
        proof.push(line("Lumen's programs through dm-verity", &["storage: lumen ext4", "verity -> /lumen/bin"])?);
    }
    let modules = proof.get(1).and_then(|l| l.split(": ").nth(2)?.split(' ').next()?.parse::<u32>().ok());
    if modules.is_none_or(|n| n == 0) {
        return Err(format!("virt: no module was loaded: {:?}", proof.get(1)));
    }
    if ours.iter().any(|l| l.contains("failed (first")) {
        return Err(format!("virt: modules failed to load: {:?}", proof.get(1)));
    }
    if kind == Disk::Try {
        // The report after the storage step (the disk's driver is a module: the first report comes before it).
        // The disk and its five partitions, each read back from the kernel as read-only.
        let locked = ours.iter().rev().find(|l| l.contains("storage devices held read-only by the kernel"));
        let count = locked.and_then(|l| l.split("try mode: ").nth(1)?.split(' ').next()?.parse::<u32>().ok());
        if count != Some(7) {
            return Err(format!(
                "virt: try mode held {count:?} storage devices read-only, not the disk and its 6 partitions"
            ));
        }
        proof.push(line("the storage held read-only", &["try mode: 7 storage devices held read-only by the kernel"])?);
        proof.push(line("data in memory, the data partition not opened", &["data: try mode: /data in memory"])?);
        proof.push(line("the try ending by itself", &["time limit reached"])?);
        if ours.iter().any(|l| l.contains("NOT locked")) {
            return Err("virt: try mode could not lock a storage device".into());
        }
        if ours.iter().any(|l| l.contains("pin: ")) {
            return Err("virt: try mode asked for a PIN (it went to the data partition)".into());
        }
    }
    if kind == Disk::WithCard {
        // The card was there first (its node is logged) and has the names; the phone's own disk (virtio: block
        // major 253 here, USB disks are 8) is the one mounted.
        // A card the kernel found before init's first look at /dev gets its node there, with no line of its own:
        // then the kernel's line of its partitions is the proof that it was in the phone.
        match log.iter().find(|l| l.contains(" sda: ") && l.contains("sda3")) {
            Some(kernel) => proof.push(kernel.split("] ").last().unwrap_or(kernel).trim().to_string()),
            None => proof.push(line("the card seen", &["/dev/sda3 added"])?),
        }
        if !proof.iter().any(|l| l.contains("vendor_a ext4 dev 253:")) {
            return Err("virt: vendor was not mounted from the phone's own disk".into());
        }
    }
    if ours.iter().any(|l| l.contains("vendor_b") && l.contains("->")) {
        return Err("virt: the other slot's vendor was mounted".into());
    }
    Ok(proof)
}

fn generic_len(init_boot: &[u8]) -> R<usize> {
    Ok(bootimg::gki::Boot::parse(init_boot)?.ramdisk.len())
}
