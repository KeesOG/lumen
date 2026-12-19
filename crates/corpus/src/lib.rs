//! The vendor corpus (D91, AUDIT U1): the public firmware of many phones, unpacked outside the repo, read by the
//! same vendor-edge readers the phone runs. One phone is one folder:
//!
//! - `phone.txt`: `key=value` lines. `name`, `soc`, `android`, `source`; `hardware` is what that phone's
//!   bootloader passes as hardware names (comma separated), for phones whose boot image does not carry it.
//!   `boot_size` is the boot partition's size in bytes, for a `boot.img` that is not the whole partition.
//! - `images/`: `super.img` (or `super_empty.img`), `vbmeta*.img`, `boot.img`, as flashed.
//! - `root/`: the partitions' files as the phone mounts them (`vendor/`, `odm/`, `system/`, `system_ext/`,
//!   `product/`).
//!
//! A reader's line is `ok` (read, with what it found), `gap` (Lumen cannot handle this phone here yet: the text
//! names the audit item) or `absent` (the phone does not ship it).
//!
//! Dev tool: it reads files this PC unpacked and may panic on a broken corpus folder; the readers it calls may not.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Ok,
    Gap,
    Absent,
}

#[derive(Debug, Clone)]
pub struct Line {
    pub reader: &'static str,
    pub state: State,
    pub text: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub phone: String,
    pub about: BTreeMap<String, String>,
    pub lines: Vec<Line>,
}

impl Report {
    fn put(&mut self, reader: &'static str, state: State, text: String) {
        self.lines.push(Line { reader, state, text });
    }

    pub fn gaps(&self) -> usize {
        self.lines.iter().filter(|l| l.state == State::Gap).count()
    }

    pub fn text(&self) -> String {
        let about = ["name", "soc", "android"].iter().filter_map(|k| self.about.get(*k)).cloned().collect::<Vec<_>>();
        let mut s = format!("== {} ({})\n", self.phone, about.join(", "));
        for l in &self.lines {
            let mark = match l.state {
                State::Ok => "ok    ",
                State::Gap => "GAP   ",
                State::Absent => "absent",
            };
            s.push_str(&format!("{mark} {:<9} {}\n", l.reader, l.text));
        }
        s
    }
}

/// The phone folders of a corpus, by name.
pub fn phones(corpus: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(corpus)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.join("root").is_dir() || p.join("images").is_dir())
        .collect();
    v.sort();
    v
}

fn size(bytes: u64) -> String {
    match bytes {
        b if b >= 1 << 30 => format!("{:.1}G", b as f64 / (1u64 << 30) as f64),
        b => format!("{}M", b >> 20),
    }
}

fn head(path: &Path, n: usize) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut buf = vec![];
    std::fs::File::open(path).ok()?.take(n as u64).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// A boot argument (`key=value`) in the text of a boot image's header.
fn boot_arg(header: &[u8], key: &str) -> Option<String> {
    let text = String::from_utf8_lossy(header);
    let at = text.find(&format!("{key}="))?;
    let rest = text.get(at.checked_add(key.len())?.checked_add(1)?..)?;
    let v: String = rest.chars().take_while(|c| !c.is_whitespace() && *c != '\0').collect();
    (!v.is_empty()).then_some(v)
}

/// Lumen's ramdisk as `cargo xtask image` last built it (a plain archive), for the images built here.
fn lumen_ramdisk() -> Option<Vec<u8>> {
    let path = std::env::var_os("LUMEN_RAMDISK").map(PathBuf::from);
    std::fs::read(path.unwrap_or_else(|| PathBuf::from(".private/boot/lumen-ramdisk.cpio"))).ok()
}

/// A ramdisk unpacked to its archive: LZ4 by Lumen's own reader, gzip by the PC's tool (Lumen never reads gzip).
fn unpacked(ramdisk: &[u8]) -> Result<Vec<u8>, String> {
    use bootimg::gki::Packing;
    match Packing::of(ramdisk) {
        Some(Packing::Plain) => Ok(ramdisk.to_vec()),
        Some(Packing::Lz4) => bootimg::lz4::unlegacy(ramdisk, 1 << 30).map(|(d, _)| d),
        Some(Packing::Gzip) => {
            let tmp = std::env::temp_dir().join(format!("lumen-corpus-{}.gz", std::process::id()));
            std::fs::write(&tmp, ramdisk).map_err(|e| e.to_string())?;
            let out = std::process::Command::new("gzip").arg("-dcq").arg(&tmp).output().map_err(|e| e.to_string());
            let _ = std::fs::remove_file(&tmp);
            // gzip's exit code 2 is a warning (bytes after the end, the partition's padding).
            out.map(|o| o.stdout).and_then(|d| if d.is_empty() { Err("gzip gave nothing".into()) } else { Ok(d) })
        }
        Some(Packing::Other) => Err("a packing Lumen does not read".into()),
        None => Err("empty".into()),
    }
}

/// The phone's `boot` or `init_boot` image (v3/v4) with Lumen's ramdisk in place of the generic one, built the way
/// `cargo xtask image` builds it, checked the way the phone's bootloader would find it: it fits the partition
/// (the corpus file is the whole partition), the kernel and header are the phone's own, the ramdisk reads back.
fn lumen_image(img: &[u8], vendor_ramdisk: Option<&[u8]>) -> (State, String) {
    use bootimg::gki::Boot;
    let Some(archive) = lumen_ramdisk() else {
        return (State::Gap, "no Lumen ramdisk to build with: run `cargo xtask image` first".into());
    };
    let built = (|| -> Result<String, String> {
        let old = Boot::parse(img)?;
        // The corpus file is the whole partition.
        let stock = bootimg::phone::Stock { image: img, vendor_ramdisk, room: Some(img.len()), skips_ramdisk: false };
        let built = bootimg::phone::image(&stock, &archive).map_err(|e| e.to_string())?;
        let (out, packing) = (built.bytes, built.packing);
        let new = Boot::parse(&out)?;
        let same = out.get(new.kernel.clone()) == img.get(old.kernel.clone())
            && out.get(new.signature.clone()) == img.get(old.signature.clone())
            && (new.cmdline == old.cmdline && new.os_version == old.os_version);
        if !same || unpacked(out.get(new.ramdisk.clone()).unwrap_or_default())? != archive {
            return Err("the built image does not read back as it was built".into());
        }
        Ok(format!(
            "header v{}: built with Lumen's ramdisk ({} as {packing:?}: {}K) in place of the phone's ({}K); kernel \
             {} and header kept; {}K of the partition's {}K; reads back",
            old.header_version,
            size(archive.len() as u64),
            new.ramdisk.len() >> 10,
            old.ramdisk.len() >> 10,
            size(old.kernel.len() as u64),
            out.len() >> 10,
            img.len() >> 10
        ))
    })();
    match built {
        Ok(text) => (State::Ok, text),
        Err(e) => (State::Gap, e),
    }
}

/// The vendor ramdisks unpacked as the kernel does it, and the kernel modules the first stage of boot loads from
/// them, planned by the phone's own reader (`modlist`).
fn vendor_ramdisks(img: &[u8], v: &bootimg::gki::VendorBoot) -> (State, String) {
    let whole = [bootimg::gki::Ramdisk { name: String::new(), kind: 1, data: v.ramdisk.clone() }];
    let parts = if v.ramdisks.is_empty() { &whole[..] } else { &v.ramdisks[..] };
    let mut texts = vec![];
    let mut state = State::Ok;
    for part in parts {
        let label = format!("ramdisk {:?} (kind {}, {}K)", part.name, part.kind, part.data.len() >> 10);
        let archive = match unpacked(img.get(part.data.clone()).unwrap_or_default()) {
            Ok(a) => a,
            Err(e) => {
                state = State::Gap;
                texts.push(format!("{label}: {e}"));
                continue;
            }
        };
        let entries = match bootimg::cpio::entries(&archive) {
            Ok(e) => e,
            Err(e) => {
                state = State::Gap;
                texts.push(format!("{label}: {e}"));
                continue;
            }
        };
        let fstabs =
            entries.iter().filter(|e| e.name.rsplit('/').next().is_some_and(|n| n.starts_with("fstab."))).count();
        let mut text = format!("{label}: {} files, {fstabs} fstab", entries.len());
        // Each folder with a load list, as the first stage finds it.
        for list in entries.iter().filter(|e| e.name.ends_with("/modules.load")) {
            let dir = list.name.trim_end_matches("modules.load");
            let file = |n: &str| {
                let found = entries.iter().find(|e| e.name == format!("{dir}{n}"));
                String::from_utf8_lossy(found.map(|e| e.data).unwrap_or_default()).into_owned()
            };
            let (load, dep, softdep, blocklist, options) = (
                file("modules.load"),
                file("modules.dep"),
                file("modules.softdep"),
                file("modules.blocklist"),
                file("modules.options"),
            );
            let lists = modlist::Lists {
                load: &load,
                dep: &dep,
                softdep: &softdep,
                blocklist: &blocklist,
                options: &options,
                cmdline: "",
            };
            let plan = modlist::plan(&format!("/{}", dir.trim_end_matches('/')), &lists);
            let absent = plan
                .steps
                .iter()
                .filter(|s| !entries.iter().any(|e| e.is_file() && format!("/{}", e.name) == s.path))
                .count();
            let unknown = plan.skipped.iter().filter(|s| !s.ends_with("blocklist")).count();
            if absent > 0 || unknown > 0 {
                state = State::Gap;
            }
            text += &format!(
                ", /{dir}: {} modules to load ({absent} not in the ramdisk, {unknown} not understood)",
                plan.steps.len()
            );
        }
        texts.push(text);
    }
    (state, texts.join("; "))
}

fn boot_image(r: &mut Report, dir: &Path) -> Vec<String> {
    let path = dir.join("images/boot.img");
    let Ok(img) = std::fs::read(&path) else {
        r.put("boot", State::Absent, "no images/boot.img in the corpus folder".into());
        return vec![];
    };
    let header = img.get(..4096.min(img.len())).unwrap_or_default();
    let version = header.get(40..44).and_then(|b| b.first_chunk::<4>()).map(|b| u32::from_le_bytes(*b));
    let mut hardware: Vec<String> =
        ["androidboot.hardware", "androidboot.hardware.platform"].iter().filter_map(|k| boot_arg(header, k)).collect();
    // Pixels from the 7 on keep the kernel's own modules in a second image of the same format.
    if let Ok(img) = std::fs::read(dir.join("images/vendor_kernel_boot.img")) {
        match bootimg::gki::VendorBoot::parse(&img) {
            Ok(v) => {
                let (state, text) = vendor_ramdisks(&img, &v);
                r.put("vendor_kernel_boot", state, format!("v{}, left as it is; {text}", v.header_version));
            }
            Err(e) => r.put("vendor_kernel_boot", State::Gap, e),
        }
    }
    let vendor_img = std::fs::read(dir.join("images/vendor_boot.img")).ok();
    let vendor = vendor_img.as_deref().map(|img| (img, bootimg::gki::VendorBoot::parse(img)));
    let vendor_ramdisk = match &vendor {
        Some((img, Ok(v))) => img.get(v.ramdisk.clone()),
        _ => None,
    };
    let init_boot = std::fs::read(dir.join("images/init_boot.img")).ok();
    match version {
        Some(3 | 4) => match bootimg::gki::Boot::parse(&img) {
            // Android 13+: the generic ramdisk has its own partition and `boot` is the kernel alone.
            Ok(b) if init_boot.is_some() => r.put(
                "boot",
                State::Ok,
                format!(
                    "header v{}: kernel {}, left as it is (the generic ramdisk is in init_boot)",
                    b.header_version,
                    size(b.kernel.len() as u64)
                ),
            ),
            Ok(_) => {
                let (state, text) = lumen_image(&img, vendor_ramdisk);
                r.put("boot", state, text);
            }
            Err(e) => r.put("boot", State::Gap, format!("header v{}: {e}", version.unwrap_or(0))),
        },
        _ => match bootimg::BootImage::parse(&img) {
            Ok(b) => {
                // Built as `cargo xtask image` builds it (the ramdisk a plain archive); the corpus file is the
                // partition (a factory image's may be shorter than it: then this is the stricter check).
                let mut text = format!(
                    "header v{}, page {}, kernel {}, ramdisk {}",
                    b.header_version,
                    b.page_size,
                    size(b.kernel.len() as u64),
                    size(b.ramdisk.len() as u64)
                );
                let mut state = State::Ok;
                // The room is the partition: the corpus file when that is the whole partition (it ends on a full
                // MiB), else `boot_size` of phone.txt (set by hand from the maker's partition table).
                let stated = r.about.get("boot_size").and_then(|v| v.parse::<usize>().ok());
                let room = stated.or_else(|| img.len().is_multiple_of(1 << 20).then_some(img.len()));
                let stock = bootimg::phone::Stock {
                    image: &img,
                    vendor_ramdisk: None,
                    room,
                    // The bootloader says `skip_initramfs`: the kernel in Lumen's image has the word renamed.
                    skips_ramdisk: r.about.contains_key("skips_ramdisk"),
                };
                use bootimg::phone::{Error, Kernel};
                match lumen_ramdisk().map(|archive| (bootimg::phone::image(&stock, &archive), archive)) {
                    None => text += "; no Lumen ramdisk to build with (run `cargo xtask image`)",
                    Some((Ok(built), archive)) => {
                        match built.kernel {
                            Kernel::Kept => {}
                            Kernel::Renamed { before, after } => {
                                text += &format!(
                                    "; the bootloader's `skip_initramfs` renamed in the kernel (two slots, \
                                     system-as-root: {}K packed as it was, {}K before)",
                                    after >> 10,
                                    before >> 10
                                );
                            }
                            Kernel::NoWord => text += "; two slots and system-as-root, the kernel has no skip word",
                        }
                        let back = bootimg::BootImage::parse(&built.bytes);
                        let ramdisk_ok = back.as_ref().is_ok_and(|k| unpacked(&k.ramdisk).is_ok_and(|a| a == archive));
                        let kernel_ok = |k: &bootimg::BootImage| match built.kernel {
                            Kernel::Renamed { after, .. } => k.kernel.len() == after && k.kernel != b.kernel,
                            _ => k.kernel == b.kernel,
                        };
                        let rest_ok = back.as_ref().is_ok_and(|k| kernel_ok(k) && k.dtb == b.dtb);
                        let made = format!(
                            "Lumen's ramdisk ({} as {:?}: {}K)",
                            size(archive.len() as u64),
                            built.packing,
                            built.ramdisk_len >> 10
                        );
                        match room {
                            _ if !(ramdisk_ok && rest_ok) => {
                                state = State::Gap;
                                text += "; the image built with Lumen's ramdisk does not read back";
                            }
                            Some(room) => {
                                text += &format!(
                                    "; built with {made}: {}K of {}K, reads back",
                                    built.bytes.len() >> 10,
                                    room >> 10
                                )
                            }
                            None => text += "; the partition's size is not in the corpus: fit not checked",
                        }
                    }
                    Some((Err(Error::Kernel(e)), _)) => {
                        state = State::Gap;
                        text += &format!(
                            "; two slots and system-as-root: the bootloader tells the kernel to skip the ramdisk, \
                             and {e} (AUDIT U9)"
                        );
                    }
                    Some((Err(e @ Error::TooLarge { .. }), _)) => {
                        state = State::Gap;
                        text += &format!("; {e} (AUDIT U10)");
                    }
                    Some((Err(e), _)) => {
                        state = State::Gap;
                        text += &format!("; {e}");
                    }
                }
                r.put("boot", state, text)
            }
            Err(e) => r.put("boot", State::Gap, format!("header v{}: {e}", version.unwrap_or(0))),
        },
    }
    if let Some(img) = &init_boot {
        let (state, text) = lumen_image(img, vendor_ramdisk);
        r.put("init_boot", state, text);
    }
    if let Some((img, parsed)) = &vendor {
        match parsed {
            Ok(v) => {
                let config = String::from_utf8_lossy(img.get(v.bootconfig.clone()).unwrap_or_default()).into_owned();
                for k in ["androidboot.hardware", "androidboot.hardware.platform"] {
                    let found =
                        bootimg::gki::bootconfig_value(&config, k).or_else(|| boot_arg(v.cmdline.as_bytes(), k));
                    hardware.extend(found.filter(|h| !hardware.contains(h)));
                }
                let (state, text) = vendor_ramdisks(img, v);
                r.put(
                    "vendor_boot",
                    state,
                    format!(
                        "v{}, page {}, dtb {}K, bootconfig {} bytes, left as it is; {text}",
                        v.header_version,
                        v.page_size,
                        v.dtb.len() >> 10,
                        v.bootconfig.len()
                    ),
                );
            }
            Err(e) => r.put("vendor_boot", State::Gap, e.clone()),
        }
    }
    hardware
}

fn super_image(r: &mut Report, dir: &Path) {
    let found = ["super.img", "super_empty.img"].iter().map(|n| dir.join("images").join(n)).find(|p| p.is_file());
    let Some(path) = found else {
        // An entry from the dump archive has a file list and no partition images: nothing to say either way.
        if dir.join("files.txt").is_file() {
            return r.put("super", State::Absent, "no super image in this entry (file dump)".into());
        }
        // No `super`: the phone's system and vendor files are on plain partitions, mounted by name
        // (init's `storage::PLAIN`); the folders unpacked from the factory image say which it has.
        let plain: Vec<&str> = ["system", "vendor", "odm", "product", "system_ext"]
            .into_iter()
            .filter(|n| dir.join("root").join(n).is_dir())
            .collect();
        let state = if plain.contains(&"vendor") { State::Ok } else { State::Gap };
        return r.put(
            "super",
            state,
            format!("none (an Android 8/9 layout): the plain partitions by name: [{}]", plain.join(" ")),
        );
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // `super.img` is the partition as it is on the phone. `super_empty.img` is what fastboot makes it from:
    // the geometry, then one metadata slot. Laid out here as fastboot writes it (reserved bytes, the geometry
    // twice, the metadata in the first slot), so the phone's reader reads what it would find on that phone.
    let read = || -> Result<lp::Metadata, String> {
        if name == "super.img" {
            let first = head(&path, 16384).ok_or("unreadable")?;
            let g = lp::geometry(&first).map_err(|e| e.to_string())?;
            let need = lp::needed_bytes(&g).ok_or("geometry sizes too large")?;
            return lp::parse(&head(&path, need).ok_or("unreadable")?, 0).map_err(|e| e.to_string());
        }
        let file = head(&path, 8 << 20).ok_or("unreadable")?;
        let (geometry, metadata) = file.split_at_checked(4096).ok_or("shorter than a geometry block")?;
        let mut d = vec![0u8; 4096];
        d.extend_from_slice(geometry);
        d.extend_from_slice(geometry);
        d.extend_from_slice(metadata);
        let g = lp::geometry(&d).map_err(|e| e.to_string())?;
        d.resize(lp::needed_bytes(&g).ok_or("geometry sizes too large")?.max(d.len()), 0);
        lp::parse(&d, 0).map_err(|e| e.to_string())
    };
    match read() {
        Ok(m) => {
            let parts: Vec<String> = m
                .partitions
                .iter()
                .map(|p| format!("{} {}", p.name, size(p.sectors().saturating_mul(lp::SECTOR))))
                .collect();
            r.put(
                "super",
                State::Ok,
                format!(
                    "{name}: LP v{}.{}, {} slot(s), on [{}]: {}",
                    m.version.0,
                    m.version.1,
                    m.geometry.metadata_slot_count,
                    m.block_devices.iter().map(|b| b.partition.as_str()).collect::<Vec<_>>().join(" "),
                    parts.join(", ")
                ),
            );
        }
        Err(e) => r.put("super", State::Gap, format!("{name}: {e}")),
    }
}

fn vbmeta(r: &mut Report, dir: &Path) {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("images"))
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("vbmeta")))
        .collect();
    files.sort();
    if files.is_empty() && dir.join("files.txt").is_file() {
        return r.put("vbmeta", State::Absent, "no vbmeta image in this entry (file dump)".into());
    }
    if files.is_empty() {
        return r.put("vbmeta", State::Absent, "no vbmeta image: verified boot before AVB (Android 8)".into());
    }
    for f in files {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match head(&f, 1 << 20).ok_or("unreadable".to_string()).and_then(|d| avb::parse(&d)) {
            Ok(v) => {
                let trees: Vec<&str> = v.hashtrees.iter().map(|h| h.partition.as_str()).collect();
                r.put(
                    "vbmeta",
                    State::Ok,
                    format!(
                        "{name}: algorithm {}, flags {}, hashtrees [{}], chains [{}]",
                        v.algorithm,
                        v.flags,
                        trees.join(" "),
                        v.chains.join(" ")
                    ),
                );
            }
            Err(e) => r.put("vbmeta", State::Gap, format!("{name}: {e}")),
        }
    }
}

/// A property from the partitions' `build.prop` files, as the phone's property service would have it.
fn prop(root: &Path, name: &str) -> Option<String> {
    ["vendor/build.prop", "odm/etc/build.prop", "vendor/default.prop", "system/build.prop", "system/system/build.prop"]
        .iter()
        .filter_map(|f| std::fs::read_to_string(root.join(f)).ok())
        .find_map(|t| vendorrc::props::build_prop(&t, name))
}

fn files_like(dir: &Path, prefix: &str, suffix: &str) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(prefix) && n.ends_with(suffix))
        .collect();
    v.sort();
    v
}

fn tree(r: &mut Report, root: &Path, hardware: &[String]) {
    if !root.join("vendor").is_dir() {
        return r.put("vendor", State::Absent, "no root/vendor in the corpus folder".into());
    }
    let hw: Vec<&str> = hardware.iter().map(String::as_str).collect();
    if hw.is_empty() {
        let seen = files_like(&root.join("vendor/etc"), "fstab.", "");
        r.put(
            "hardware",
            State::Gap,
            format!("no hardware name known (set `hardware=` in phone.txt); fstabs shipped: {}", seen.join(" ")),
        );
    }

    match vendorrc::fstab::find_in(root, &hw) {
        Some(p) => {
            let text = std::fs::read_to_string(&p).unwrap_or_default();
            let data: Vec<String> = vendorrc::fstab::vendor_data(&text)
                .into_iter()
                .map(|e| format!("{}→{}", e.partition, e.mount_point))
                .collect();
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            r.put("fstab", State::Ok, format!("{name}: vendor data [{}]", data.join(" ")));
        }
        None => r.put(
            "fstab",
            State::Gap,
            format!(
                "no fstab for [{}] under vendor/etc or odm/etc (first-stage ramdisk fstab: AUDIT U3)",
                hw.join(" ")
            ),
        ),
    }

    let names = vendorrc::Names::under(root);
    r.put("names", State::Ok, format!("{} user and group names shipped", names.shipped().count()));

    let dirs: Vec<PathBuf> = vendorrc::script::DIRS.iter().map(|d| root.join(d.trim_start_matches('/'))).collect();
    let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
    let lookup =
        |n: &str| prop(root, n).or_else(|| (n == "ro.hardware").then(|| hw.first().map(|h| h.to_string())).flatten());
    let mut scripts = vendorrc::Scripts::load_in(root, &dirs, hw.first().copied(), &lookup);
    scripts.note_registrations(root);
    let unknown: Vec<String> = scripts
        .services
        .iter()
        .flat_map(|s| s.user.iter().chain(&s.groups).map(move |n| (s, n)))
        .filter(|(_, n)| names.id(n).is_none())
        .map(|(s, n)| format!("{}:{n}", s.name))
        .collect();
    // Names the phone states no id for: each gets a private one (D100).
    let mut private: Vec<&str> = scripts
        .services
        .iter()
        .flat_map(|s| s.user.iter().chain(&s.groups))
        .filter(|n| names.is_private(n))
        .map(String::as_str)
        .collect();
    private.sort();
    private.dedup();
    let with_reg = scripts.services.iter().filter(|s| !s.registers.is_empty()).count();
    let with_if = scripts.services.iter().filter(|s| !s.interfaces.is_empty()).count();
    let state = if scripts.services.is_empty() || !unknown.is_empty() { State::Gap } else { State::Ok };
    r.put(
        "scripts",
        state,
        format!(
            "{} services ({with_if} declare interfaces, {with_reg} read from the binary), {} blocks, {} imports; users or groups not known: [{}]; given a private id: [{}]",
            scripts.services.len(),
            scripts.actions.len(),
            scripts.imports.len(),
            unknown.join(" "),
            private.join(" ")
        ),
    );
    let mut verbs: BTreeMap<&str, usize> = BTreeMap::new();
    for c in scripts.actions.iter().flat_map(|a| &a.commands) {
        if let Some(v) = c.first() {
            *verbs.entry(v.as_str()).or_default() += 1;
        }
    }
    let verbs: Vec<String> = verbs.iter().map(|(v, n)| format!("{v}×{n}")).collect();
    r.put("commands", State::Ok, verbs.join(" "));

    let (rules, warn) = vendorrc::ueventd::Rules::load_in(root);
    let state = if warn.is_empty() { State::Ok } else { State::Gap };
    r.put(
        "ueventd",
        state,
        format!(
            "{} rules; {} warnings{}",
            rules.len(),
            warn.len(),
            warn.first().map(|w| format!(" (first: {w})")).unwrap_or_default()
        ),
    );

    let m = vintf::Manifest::load(root);
    let count = |f: vintf::Format| m.entries.iter().filter(|e| e.format == f).count();
    let state = if m.entries.is_empty() { State::Gap } else { State::Ok };
    r.put(
        "vintf",
        state,
        format!(
            "{} files: {} HIDL, {} AIDL, {} native instances",
            m.files.len(),
            count(vintf::Format::Hidl),
            count(vintf::Format::Aidl),
            count(vintf::Format::Native)
        ),
    );

    let p = vendorrc::sepolicy::Rules::load(root);
    let missing: Vec<String> =
        p.missing.iter().map(|f| f.strip_prefix(&*root.to_string_lossy()).unwrap_or(f).to_string()).collect();
    let state = if p.complete() { State::Ok } else { State::Gap };
    r.put(
        "sepolicy",
        state,
        format!(
            "{} set rules, {} file contexts, {} property contexts; missing [{}]",
            p.policy.rules(),
            p.files.len(),
            p.props.len(),
            missing.join(" ")
        ),
    );

    // The vendor's halves of kernel drivers (D113), told by its own policy: who may write the thermal tree.
    if p.complete() {
        let mut feeds: Vec<String> = scripts
            .services
            .iter()
            .filter(|s| {
                s.argv.first().is_some_and(|a| {
                    a.starts_with("/vendor/") || a.starts_with("/odm/") || a.starts_with("/system/vendor/")
                })
            })
            .filter(|s| p.driver_half(s, THERMAL))
            .filter_map(|s| {
                // The corpus holds few program files: one that is absent cannot be told from a script here.
                let file = root.join(s.argv.first()?.trim_start_matches("/system").trim_start_matches('/'));
                match (file.exists(), vendorrc::elf::is_program(&file)) {
                    (true, true) => Some(s.name.clone()),
                    (true, false) => None,
                    (false, _) => Some(format!("{}(file absent)", s.name)),
                }
            })
            .collect();
        feeds.sort();
        r.put("helpers", State::Ok, format!("may write the kernel's thermal tree: [{}]", feeds.join(" ")));
        // What the vendor starts by name when the phone only charges, of its own daemons (the battery's halves).
        let mut charging: Vec<&str> = scripts
            .actions
            .iter()
            .flat_map(|a| a.starts_on(vendorrc::script::CHARGER))
            .filter(|n| scripts.service(n).is_some_and(|s| p.own_daemon(s).is_some()))
            .collect();
        charging.sort_unstable();
        charging.dedup();
        r.put("helpers", State::Ok, format!("started when the phone only charges: [{}]", charging.join(" ")));
    }

    let apexes = files_like(&root.join("vendor/apex"), "", ".apex");
    if apexes.is_empty() {
        r.put("apex", State::Absent, "no vendor APEX files".into());
    }
    for a in apexes {
        let path = root.join("vendor/apex").join(&a);
        let found = std::fs::File::open(&path).ok().and_then(|f| {
            let len = f.metadata().ok()?.len();
            let e = apex::stored_entry(&f, len, "apex_payload.img").ok()??;
            let mut sb = vec![0u8; 2048];
            std::os::unix::fs::FileExt::read_exact_at(&f, &mut sb, e.offset).ok()?;
            apex::fs_type(&sb)
        });
        match found {
            Some(fs) => r.put("apex", State::Ok, format!("{a}: payload {fs}")),
            None => r.put("apex", State::Gap, format!("{a}: no stored ext4 or erofs payload")),
        }
    }
}

/// The kernel modules each module directory would have loaded, in the order the vendor's lists give.
fn modules(r: &mut Report, root: &Path) {
    let dirs = ["vendor_dlkm/lib/modules", "vendor/lib/modules", "odm_dlkm/lib/modules", "system_dlkm/lib/modules"];
    // The module files on the partitions; for an entry from the dump archive, the names in its file list.
    let listed = std::fs::read_to_string(root.join("../files.txt")).unwrap_or_default();
    let shipped: std::collections::HashSet<String> = dirs
        .iter()
        .flat_map(|d| files_like(&root.join(d), "", ".ko"))
        .chain(listed.lines().filter(|l| l.ends_with(".ko")).map(String::from))
        .map(|f| modlist::name(&f))
        .collect();
    for d in dirs {
        let dir = root.join(d);
        let text = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap_or_default();
        let (load, dep, softdep, blocklist, options) = (
            text("modules.load"),
            text("modules.dep"),
            text("modules.softdep"),
            text("modules.blocklist"),
            text("modules.options"),
        );
        if load.is_empty() {
            continue;
        }
        let lists = modlist::Lists {
            load: &load,
            dep: &dep,
            softdep: &softdep,
            blocklist: &blocklist,
            options: &options,
            cmdline: "",
        };
        let plan = modlist::plan(&format!("/{d}"), &lists);
        let absent: Vec<String> =
            plan.steps.iter().map(|s| modlist::name(&s.path)).filter(|n| !shipped.contains(n)).collect();
        let state = if absent.is_empty() && plan.skipped.iter().all(|s| s.ends_with("blocklist")) {
            State::Ok
        } else {
            State::Gap
        };
        r.put(
            "modules",
            state,
            format!(
                "{d}: {} to load ({} with parameters), {} skipped{}; files not on the partitions: [{}]",
                plan.steps.len(),
                plan.steps.iter().filter(|s| !s.options.is_empty()).count(),
                plan.skipped.len(),
                plan.skipped.first().map(|s| format!(" (first: {s})")).unwrap_or_default(),
                absent.iter().take(6).cloned().collect::<Vec<_>>().join(" ")
            ),
        );
    }
}

/// What Lumen's readers get from the phone folder `dir`.
/// Where the kernel's thermal framework shows itself in sysfs, as a policy's `genfscon` writes the paths.
const THERMAL: &[&str] = &["/devices/virtual/thermal", "/class/thermal"];

pub fn report(dir: &Path) -> Report {
    let mut r = Report {
        phone: dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        ..Report::default()
    };
    for l in std::fs::read_to_string(dir.join("phone.txt")).unwrap_or_default().lines() {
        if let Some((k, v)) = l.split_once('=') {
            r.about.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    let mut hardware: Vec<String> =
        r.about.get("hardware").map(|h| h.split(',').map(|s| s.trim().to_string()).collect()).unwrap_or_default();
    // Phones with two slots that launched before Android 10 keep recovery's ramdisk in `boot`, and their
    // bootloader tells the kernel to skip it on a normal start (`skip_initramfs`): Lumen's image carries the
    // kernel with that word renamed (bootimg::kernel).
    let root = dir.join("root");
    if prop(&root, "ro.build.system_root_image").as_deref() == Some("true")
        && prop(&root, "ro.build.ab_update").as_deref() == Some("true")
        && prop(&root, "ro.boot.dynamic_partitions").as_deref() != Some("true")
    {
        r.about.insert("skips_ramdisk".into(), "true".into());
    }
    for h in boot_image(&mut r, dir) {
        if !hardware.contains(&h) {
            hardware.push(h);
        }
    }
    super_image(&mut r, dir);
    vbmeta(&mut r, dir);
    tree(&mut r, &dir.join("root"), &hardware);
    modules(&mut r, &dir.join("root"));
    r
}
