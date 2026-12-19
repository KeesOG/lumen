//! `cargo xtask kmod <name>`: builds `kmod/<name>` (a `no_std` Rust crate) into a module for the phone's own
//! kernel (D58). Nothing about that kernel is written in code: `struct module`'s size, alignment and where the
//! name, init and exit go, the vermagic and every symbol's CRC are read from the modules the vendor built for it
//! (`.private/kabi/<device>/*.ko`, pulled from `/vendor/lib/modules`), and the user address limit from its config
//! (`config.gz`, from `/proc/config.gz`).
//!
//! Two passes: the first build shows which kernel symbols the object calls, the second carries their CRCs. The
//! result is refused when it calls anything that is neither a vendor-versioned export nor listed in
//! `kmod/<name>/symbols` (exports no vendor module uses, each with its reason): this also refuses every path into
//! `core`'s panic machinery, so the module cannot panic.

use super::{R, root};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const TARGET: &str = "aarch64-unknown-none-softfloat";
/// LLVM marks `#[used]` sections SHF_GNU_RETAIN; kernel 4.9 reads the same bit as SHF_RO_AFTER_INIT and makes
/// such sections read-only after init (its loader then faults writing `struct module`, seen on the device).
const SHF_GNU_RETAIN: u64 = 0x20_0000;

pub fn build(device: &str, name: &str) -> R<PathBuf> {
    let src = root().join("kmod").join(name);
    let kabi_dir = root().join(".private/kabi").join(device);
    let abi = Abi::read(&kabi_dir)?;
    let extra = allowed(&src.join("symbols"))?;
    let out = root().join("target/kmod");
    fs::create_dir_all(&out).map_err(|e| e.to_string())?;
    let kabi = out.join(format!("{name}-kabi.rs"));
    let obj = out.join(format!("{name}.o"));

    fs::write(&kabi, abi.rust(name, &[])?).map_err(|e| e.to_string())?;
    compile(&src, &kabi, &obj)?;
    let used = undefined(&fs::read(&obj).map_err(|e| e.to_string())?)?;
    let mut versioned = Vec::new();
    let mut refused = Vec::new();
    for s in &used {
        match abi.crcs.get(s) {
            Some(&crc) => versioned.push((s.clone(), crc)),
            None if extra.contains(s) => {}
            None => refused.push(s.clone()),
        }
    }
    if !refused.is_empty() {
        return Err(format!(
            "kmod {name}: calls {} (not a vendor-versioned export, not in kmod/{name}/symbols; a core:: name is a \
             panic path)",
            refused.join(", ")
        ));
    }
    versioned.insert(0, ("module_layout".into(), *abi.crcs.get("module_layout").ok_or("no module_layout CRC")?));
    fs::write(&kabi, abi.rust(name, &versioned)?).map_err(|e| e.to_string())?;
    compile(&src, &kabi, &obj)?;
    let mut ko = fs::read(&obj).map_err(|e| e.to_string())?;
    clear_flag(&mut ko, SHF_GNU_RETAIN)?;
    let path = out.join(format!("lumen_{name}.ko"));
    fs::write(&path, ko).map_err(|e| e.to_string())?;
    Ok(path)
}

fn compile(src: &Path, kabi: &Path, obj: &Path) -> R<()> {
    let out = Command::new("cargo")
        .current_dir(src)
        .env("LUMEN_KABI", kabi)
        .env("CARGO_TARGET_DIR", root().join("target/kmod-build"))
        .args(["rustc", "-q", "--release", "--target", TARGET, "--"])
        .arg(format!("--emit=obj={}", obj.display()))
        .args(["-C", "code-model=large", "-C", "relocation-model=static", "-C", "force-unwind-tables=no"])
        .output()
        .map_err(|e| format!("cargo: {e}"))?;
    if !out.status.success() {
        return Err(format!("kmod build failed:\n{}", String::from_utf8_lossy(&out.stderr)));
    }
    Ok(())
}

/// Symbols listed in `kmod/<name>/symbols`: one per line, `#` comments.
fn allowed(path: &Path) -> R<BTreeSet<String>> {
    let text = fs::read_to_string(path).unwrap_or_default();
    Ok(text
        .lines()
        .filter_map(|l| l.split('#').next())
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

/// The kernel's module ABI, as its vendor modules show it.
#[derive(Debug, PartialEq)]
pub struct Abi {
    pub module_size: usize,
    pub module_align: u64,
    pub name_at: usize,
    pub init_at: usize,
    pub exit_at: usize,
    pub vermagic: String,
    pub va_bits: u32,
    pub crcs: BTreeMap<String, u64>,
}

impl Abi {
    fn read(dir: &Path) -> R<Abi> {
        let mut kos: Vec<PathBuf> = fs::read_dir(dir)
            .map_err(|e| format!("{}: {e} (pull the vendor's modules and /proc/config.gz there)", dir.display()))?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "ko"))
            .collect();
        kos.sort();
        let mut abi: Option<Abi> = None;
        let mut crcs = BTreeMap::new();
        for ko in &kos {
            let bytes = fs::read(ko).map_err(|e| format!("{}: {e}", ko.display()))?;
            let stem = ko.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            let m = module_info(&bytes, stem).map_err(|e| format!("{}: {e}", ko.display()))?;
            for (s, c) in &m.crcs {
                if crcs.insert(s.clone(), *c).is_some_and(|old| old != *c) {
                    return Err(format!("{}: CRC of {s} differs between vendor modules", ko.display()));
                }
            }
            match &abi {
                None => abi = Some(m),
                Some(a)
                    if (a.module_size, a.name_at, a.init_at, a.exit_at, &a.vermagic)
                        != (m.module_size, m.name_at, m.init_at, m.exit_at, &m.vermagic) =>
                {
                    return Err(format!("{}: struct module differs from the other vendor modules", ko.display()));
                }
                Some(_) => {}
            }
        }
        let mut abi = abi.ok_or_else(|| format!("{}: no vendor .ko", dir.display()))?;
        abi.crcs = crcs;
        abi.va_bits = va_bits(&dir.join("config.gz"))?;
        Ok(abi)
    }

    /// `kabi.rs`: `struct module` with our name, init and exit at the kernel's offsets, the versions table and
    /// `.modinfo`.
    fn rust(&self, name: &str, versions: &[(String, u64)]) -> R<String> {
        if name.len() >= 50 || self.name_at + 56 > self.init_at || self.init_at + 8 > self.exit_at {
            return Err("unexpected struct module layout".into());
        }
        let modname = format!("lumen_{}", name.replace('-', "_"));
        let mut s = format!(
            "// Generated by `cargo xtask kmod` from the vendor's modules; do not edit.\n\
             pub const VA_BITS: u32 = {};\n\
             #[repr(C, align({}))]\npub struct Module {{\n    head: [u8; {}],\n    name: [u8; 56],\n    pad1: [u8; {}],\n    \
             init: Option<unsafe extern \"C\" fn() -> core::ffi::c_int>,\n    pad2: [u8; {}],\n    \
             exit: Option<unsafe extern \"C\" fn()>,\n    pad3: [u8; {}],\n}}\n",
            self.va_bits,
            self.module_align,
            self.name_at,
            self.init_at - self.name_at - 56,
            self.exit_at - self.init_at - 8,
            self.module_size - self.exit_at - 8,
        );
        s += &format!(
            "#[unsafe(no_mangle)]\n#[unsafe(link_section = \".gnu.linkonce.this_module\")]\n#[used]\n\
             pub static mut __this_module: Module = Module {{\n    head: [0; {}],\n    name: *b\"{}\",\n    pad1: [0; {}],\n    \
             init: Some(super::init_module),\n    pad2: [0; {}],\n    exit: Some(super::cleanup_module),\n    pad3: [0; {}],\n}};\n",
            self.name_at,
            padded(&modname, 56),
            self.init_at - self.name_at - 56,
            self.exit_at - self.init_at - 8,
            self.module_size - self.exit_at - 8,
        );
        s += "#[repr(C)]\npub struct Version {\n    crc: u64,\n    name: [u8; 56],\n}\n";
        s += &format!(
            "#[unsafe(link_section = \"__versions\")]\n#[used]\nstatic VERSIONS: [Version; {}] = [\n",
            versions.len()
        );
        for (sym, crc) in versions {
            if sym.len() >= 56 {
                return Err(format!("{sym}: name too long for __versions"));
            }
            s += &format!("    Version {{ crc: {crc:#x}, name: *b\"{}\" }},\n", padded(sym, 56));
        }
        s += "];\n";
        let info = format!("license=Dual MIT/GPL\0vermagic={}\0name={modname}\0depends=\0", self.vermagic);
        s += &format!(
            "#[unsafe(link_section = \".modinfo\")]\n#[used]\nstatic MODINFO: [u8; {}] = *b\"{}\";\n",
            info.len(),
            info.replace('\0', "\\0")
        );
        // The arm64 loader sizes these itself for branch veneers (CONFIG_ARM64_MODULE_PLTS); they must exist.
        s += "#[unsafe(link_section = \".plt\")]\n#[used]\nstatic PLT: [u8; 1] = [0];\n";
        s += "#[unsafe(link_section = \".init.plt\")]\n#[used]\nstatic INIT_PLT: [u8; 1] = [0];\n";
        Ok(s)
    }
}

fn padded(s: &str, n: usize) -> String {
    let mut out = s.to_string();
    out.extend(std::iter::repeat_n("\\0", n - s.len()));
    out
}

fn va_bits(config: &Path) -> R<u32> {
    let out = Command::new("gzip").arg("-dc").arg(config).output().map_err(|e| format!("gzip: {e}"))?;
    if !out.status.success() {
        return Err(format!("{}: not a gzip'd kernel config", config.display()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .find_map(|l| l.strip_prefix("CONFIG_ARM64_VA_BITS="))
        .and_then(|v| v.trim().parse().ok())
        .ok_or_else(|| format!("{}: no CONFIG_ARM64_VA_BITS", config.display()))
}

struct Section<'a> {
    name: &'a str,
    kind: u32,
    flags_at: usize,
    align: u64,
    info: u32,
    link: u32,
    data: &'a [u8],
}

fn bytes(b: &[u8], at: usize, n: usize) -> R<&[u8]> {
    at.checked_add(n).and_then(|end| b.get(at..end)).ok_or_else(|| "ELF: past the end".into())
}
fn u16_at(b: &[u8], at: usize) -> R<u16> {
    bytes(b, at, 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32_at(b: &[u8], at: usize) -> R<u32> {
    bytes(b, at, 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn u64_at(b: &[u8], at: usize) -> R<u64> {
    bytes(b, at, 8).map(|s| u64::from_le_bytes(s.try_into().unwrap_or_default()))
}
fn us(v: u64) -> R<usize> {
    usize::try_from(v).map_err(|_| "ELF: offset too large".into())
}
fn cstr(b: &[u8], at: usize) -> R<&str> {
    let tail = b.get(at..).ok_or("ELF: string past the end")?;
    let end = tail.iter().position(|&c| c == 0).ok_or("ELF: unterminated string")?;
    std::str::from_utf8(&tail[..end]).map_err(|_| "ELF: string not UTF-8".into())
}

/// The section table of a little-endian ELF64 relocatable object.
fn sections(b: &[u8]) -> R<Vec<Section<'_>>> {
    if b.get(..6) != Some(b"\x7fELF\x02\x01") {
        return Err("not a little-endian ELF64 file".into());
    }
    let shoff = us(u64_at(b, 0x28)?)?;
    let (size, num, strndx) =
        (usize::from(u16_at(b, 0x3a)?), usize::from(u16_at(b, 0x3c)?), usize::from(u16_at(b, 0x3e)?));
    // One section header: (name, type, where its flags are, offset, size, link, info, alignment).
    struct Header {
        name: u32,
        kind: u32,
        flags_at: usize,
        off: u64,
        len: u64,
        link: u32,
        info: u32,
        align: u64,
    }
    let header = |i: usize| -> R<Header> {
        let h = i.checked_mul(size).and_then(|o| o.checked_add(shoff)).ok_or("ELF: section table past the end")?;
        // Each read below checks its own range; `h` itself was read first, so `h + k` cannot overflow.
        Ok(Header {
            name: u32_at(b, h)?,
            kind: u32_at(b, h + 4)?,
            flags_at: h + 8,
            off: u64_at(b, h + 0x18)?,
            len: u64_at(b, h + 0x20)?,
            link: u32_at(b, h + 0x28)?,
            info: u32_at(b, h + 0x2c)?,
            align: u64_at(b, h + 0x30)?,
        })
    };
    let names = header(strndx)?;
    let strtab = bytes(b, us(names.off)?, us(names.len)?)?;
    let mut out = Vec::new();
    for i in 0..num {
        let h = header(i)?;
        let data = if h.kind == 8 { &[][..] } else { bytes(b, us(h.off)?, us(h.len)?)? };
        out.push(Section {
            name: cstr(strtab, h.name as usize)?,
            kind: h.kind,
            flags_at: h.flags_at,
            align: h.align,
            info: h.info,
            link: h.link,
            data,
        });
    }
    Ok(out)
}

/// Symbol `i` of the symbol table `symtab` (with its string table): (name, section index).
fn symbol<'a>(secs: &'a [Section<'a>], symtab: &Section<'a>, i: usize) -> R<(&'a str, u16)> {
    let strtab = secs.get(symtab.link as usize).ok_or("ELF: no string table")?;
    let e = i.checked_mul(24).ok_or("ELF: symbol index too large")?;
    Ok((cstr(strtab.data, u32_at(symtab.data, e)? as usize)?, u16_at(symtab.data, e + 6)?))
}

/// Undefined global symbols of an object: what it needs from the kernel.
fn undefined(b: &[u8]) -> R<BTreeSet<String>> {
    let secs = sections(b)?;
    let symtab = secs.iter().find(|s| s.kind == 2).ok_or("ELF: no symbol table")?;
    let mut out = BTreeSet::new();
    for i in 1..symtab.data.len() / 24 {
        let (name, shndx) = symbol(&secs, symtab, i)?;
        if shndx == 0 && !name.is_empty() {
            out.insert(name.to_string());
        }
    }
    Ok(out)
}

fn clear_flag(b: &mut [u8], flag: u64) -> R<()> {
    let at: Vec<usize> = sections(b)?.iter().map(|s| s.flags_at).collect();
    for a in at {
        let f = u64_at(b, a)? & !flag;
        b.get_mut(a..a.saturating_add(8)).ok_or("ELF: past the end")?.copy_from_slice(&f.to_le_bytes());
    }
    Ok(())
}

/// What one vendor module tells about the kernel it was built for.
/// `stem`: the file name without `.ko`, the module's name when `.modinfo` has none (as modpost leaves it).
fn module_info(b: &[u8], stem: &str) -> R<Abi> {
    let secs = sections(b)?;
    let (mi, this) = secs
        .iter()
        .enumerate()
        .find(|(_, s)| s.name == ".gnu.linkonce.this_module")
        .ok_or("no .gnu.linkonce.this_module")?;
    let modinfo = secs.iter().find(|s| s.name == ".modinfo").ok_or("no .modinfo")?;
    let field = |k: &str| {
        modinfo.data.split(|&c| c == 0).find_map(|f| std::str::from_utf8(f).ok()?.strip_prefix(k).map(String::from))
    };
    let vermagic = field("vermagic=").ok_or("no vermagic")?;
    let name = field("name=").unwrap_or_else(|| stem.replace('-', "_"));
    let name_at = this
        .data
        .windows(name.len() + 1)
        .position(|w| w.get(..name.len()) == Some(name.as_bytes()) && w.last() == Some(&0))
        .ok_or("module name not found in struct module")?;
    let rela = secs.iter().find(|s| s.kind == 4 && s.info as usize == mi).ok_or("no relocations for struct module")?;
    let symtab = secs.get(rela.link as usize).ok_or("ELF: no symbol table")?;
    let (mut init_at, mut exit_at) = (None, None);
    for r in rela.data.as_chunks::<24>().0 {
        let off = us(u64_at(r, 0)?)?;
        let sym = (u64_at(r, 8)? >> 32) as usize;
        match symbol(&secs, symtab, sym)?.0 {
            "init_module" => init_at = Some(off),
            "cleanup_module" => exit_at = Some(off),
            _ => {}
        }
    }
    let mut crcs = BTreeMap::new();
    if let Some(v) = secs.iter().find(|s| s.name == "__versions") {
        for e in v.data.as_chunks::<64>().0 {
            crcs.insert(cstr(e, 8)?.to_string(), u64_at(e, 0)?);
        }
    }
    Ok(Abi {
        module_size: this.data.len(),
        module_align: this.align,
        name_at,
        init_at: init_at.ok_or("no init_module relocation in struct module")?,
        exit_at: exit_at.ok_or("no cleanup_module relocation in struct module")?,
        vermagic,
        va_bits: 0,
        crcs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_objects_return_errors() {
        assert!(sections(b"").is_err());
        assert!(sections(b"\x7fELF\x02\x01\0\0").is_err());
        let mut b = vec![0u8; 64];
        b[..6].copy_from_slice(b"\x7fELF\x02\x01");
        b[0x28..0x30].copy_from_slice(&u64::MAX.to_le_bytes());
        b[0x3c] = 1;
        assert!(sections(&b).is_err());
        assert!(module_info(&b, "x").is_err());
        assert!(undefined(&b).is_err());
    }
}
