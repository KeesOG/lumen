//! What a vendor HAL binary serves, from its own import names: a HIDL server calls each interface's
//! `registerAsService`, so its dynamic string table holds
//! `_ZN7android8hardware5power4V1_36IPower17registerAsService…` for `android.hardware.power@1.3::IPower`
//! (clients import `getService` instead). Older vendors' scripts have no `interface` lines; this is how Lumen
//! still knows which binary to start for a HAL.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

const PT_LOAD: u32 = 1;
const PT_DYNAMIC: u32 = 2;
const DT_NULL: u64 = 0;
const DT_STRTAB: u64 = 5;
const DT_STRSZ: u64 = 10;

/// A little-endian ELF file read in pieces.
struct Elf {
    file: File,
    wide: bool,
}

/// One program header: (type, file offset, virtual address, size in the file).
#[derive(Clone, Copy)]
struct Segment {
    kind: u32,
    offset: u64,
    vaddr: u64,
    filesz: u64,
}

impl Elf {
    fn read(&mut self, at: u64, len: usize) -> Option<Vec<u8>> {
        let mut b = vec![0; len];
        self.file.seek(SeekFrom::Start(at)).ok()?;
        self.file.read_exact(&mut b).ok()?;
        Some(b)
    }

    /// A word (4 or 8 bytes by class) at `o` of `b`.
    fn word(&self, b: &[u8], o: usize) -> u64 {
        if self.wide { le(b, o, 8) } else { le(b, o, 4) }
    }

    fn segments(&mut self) -> Option<Vec<Segment>> {
        let head = self.read(0, 64)?;
        let (phoff, size, count) = if self.wide {
            (le(&head, 0x20, 8), le(&head, 0x36, 2), le(&head, 0x38, 2))
        } else {
            (le(&head, 0x1c, 4), le(&head, 0x2a, 2), le(&head, 0x2c, 2))
        };
        let min = if self.wide { 56 } else { 32 };
        if count == 0 || count > 256 || size < min {
            return None;
        }
        let table = self.read(phoff, (size.saturating_mul(count)) as usize)?;
        let segs = table
            .chunks_exact(size as usize)
            .map(|e| {
                let kind = le(e, 0, 4) as u32;
                if self.wide {
                    Segment { kind, offset: le(e, 8, 8), vaddr: le(e, 16, 8), filesz: le(e, 32, 8) }
                } else {
                    Segment { kind, offset: le(e, 4, 4), vaddr: le(e, 8, 4), filesz: le(e, 16, 4) }
                }
            })
            .collect();
        Some(segs)
    }
}

/// An unsigned little-endian number of `n` bytes at `o`.
fn le(b: &[u8], o: usize, n: usize) -> u64 {
    b.get(o..o.saturating_add(n)).unwrap_or_default().iter().rev().fold(0, |v, &x| (v << 8) | x as u64)
}

/// Whether the file at `path` is a program the kernel runs itself (an ELF file), not a script that needs an
/// interpreter (D63: Android's shell is not run).
pub fn is_program(path: &Path) -> bool {
    let mut id = [0u8; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut id)).is_ok() && id == *b"\x7fELF"
}

/// The dynamic string table of an ELF file (32- or 64-bit, little-endian), read alone: the header, the program
/// headers, the dynamic section, then the table through the load segment that holds it. Tens of KB, not the
/// whole binary.
pub fn dynamic_strings(path: &Path) -> Option<Vec<u8>> {
    let mut file = File::open(path).ok()?;
    let mut id = [0u8; 6];
    file.read_exact(&mut id).ok()?;
    if &id[..4] != b"\x7fELF" || id[5] != 1 {
        return None;
    }
    let wide = match id[4] {
        1 => false,
        2 => true,
        _ => return None,
    };
    let mut elf = Elf { file, wide };
    let segs = elf.segments()?;
    let dynamic = segs.iter().find(|s| s.kind == PT_DYNAMIC)?;
    let entries = elf.read(dynamic.offset, dynamic.filesz.min(1 << 16) as usize)?;
    let step = if wide { 16 } else { 8 };
    let (mut addr, mut size) = (None, None);
    for e in entries.chunks_exact(step) {
        match elf.word(e, 0) {
            DT_NULL => break,
            DT_STRTAB => addr = Some(elf.word(e, step / 2)),
            DT_STRSZ => size = Some(elf.word(e, step / 2)),
            _ => {}
        }
    }
    let (addr, size) = (addr?, size?);
    if size > 16 << 20 {
        return None;
    }
    let end = addr.checked_add(size)?;
    let load = segs
        .iter()
        .find(|s| s.kind == PT_LOAD && s.vaddr <= addr && s.vaddr.checked_add(s.filesz).is_some_and(|e| end <= e))?;
    elf.read(addr.checked_sub(load.vaddr)?.checked_add(load.offset)?, size as usize)
}

/// The HIDL interfaces whose `registerAsService` a string table names, as `pkg@M.m::IFoo`, each once.
pub fn registrations(strings: &[u8]) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for s in strings.split(|&b| b == 0) {
        if let Some(fq) = s.strip_prefix(b"_ZN").and_then(registered_name)
            && !out.contains(&fq)
        {
            out.push(fq);
        }
    }
    out
}

/// A mangled nested name (after `_ZN`) that ends in `registerAsService`: its interface name.
fn registered_name(mut rest: &[u8]) -> Option<String> {
    let mut parts: Vec<&str> = vec![];
    loop {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let (number, tail) = rest.split_at_checked(digits)?;
        let len: usize = std::str::from_utf8(number).ok()?.parse().ok()?;
        let (part, tail) = tail.split_at_checked(len)?;
        let part = std::str::from_utf8(part).ok()?;
        rest = tail;
        if part == "registerAsService" {
            break;
        }
        parts.push(part);
    }
    let [pkg @ .., version, iface] = parts.as_slice() else { return None };
    let (major, minor) = version.strip_prefix('V')?.split_once('_')?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let ident = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if pkg.len() < 2 || !number(major) || !number(minor) || !iface.starts_with('I') || !pkg.iter().all(|p| ident(p)) {
        return None;
    }
    Some(format!("{}@{major}.{minor}::{iface}", pkg.join(".")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mangled(parts: &[&str], tail: &str) -> String {
        let mut s = "_ZN".to_string();
        for p in parts {
            s += &format!("{}{p}", p.len());
        }
        s + tail
    }

    #[test]
    fn names_from_imports() {
        let power = mangled(
            &["android", "hardware", "power", "V1_3", "IPower", "registerAsService"],
            "ERKNSt3__112basic_stringE",
        );
        let light = mangled(&["vendor", "x", "light", "V2_0", "ILight", "registerAsService"], "Ev");
        let client = mangled(&["android", "hardware", "power", "V1_0", "IPower", "getService"], "Ev");
        let odd = mangled(&["a", "V1_0", "IFoo", "registerAsService"], "Ev");
        let table = [power.as_str(), client.as_str(), light.as_str(), power.as_str(), odd.as_str(), "_ZN99x", "puts"]
            .join("\0");
        assert_eq!(
            registrations(table.as_bytes()),
            ["android.hardware.power@1.3::IPower", "vendor.x.light@2.0::ILight"]
        );
    }

    /// A 64-bit ELF with one load segment holding a dynamic section and a string table.
    fn tiny_elf(strings: &[u8]) -> Vec<u8> {
        let (ph, dynamic, strtab) = (64u64, 64 + 2 * 56u64, 64 + 2 * 56 + 3 * 16u64);
        let vbase = 0x10000u64;
        let total = strtab + strings.len() as u64;
        let mut f = vec![0u8; 64];
        f[..6].copy_from_slice(b"\x7fELF\x02\x01");
        f[0x20..0x28].copy_from_slice(&ph.to_le_bytes());
        f[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        f[0x38..0x3a].copy_from_slice(&2u16.to_le_bytes());
        let mut seg = |kind: u32, off: u64, va: u64, size: u64| {
            let mut e = vec![0u8; 56];
            e[..4].copy_from_slice(&kind.to_le_bytes());
            e[8..16].copy_from_slice(&off.to_le_bytes());
            e[16..24].copy_from_slice(&va.to_le_bytes());
            e[32..40].copy_from_slice(&size.to_le_bytes());
            f.extend(e);
        };
        seg(PT_LOAD, 0, vbase, total);
        seg(PT_DYNAMIC, dynamic, vbase + dynamic, 48);
        for (tag, val) in [(DT_STRTAB, vbase + strtab), (DT_STRSZ, strings.len() as u64), (DT_NULL, 0)] {
            f.extend(tag.to_le_bytes());
            f.extend(val.to_le_bytes());
        }
        f.extend(strings);
        f
    }

    #[test]
    fn reads_the_string_table_alone() {
        let strings = b"\0libc.so\0_ZN7android8hardware5light4V2_06ILight17registerAsServiceEv\0";
        let path = std::env::temp_dir().join(format!("lumen-elf-{}", std::process::id()));
        std::fs::write(&path, tiny_elf(strings)).unwrap();
        let got = dynamic_strings(&path).unwrap();
        assert_eq!(got, strings);
        assert_eq!(registrations(&got), ["android.hardware.light@2.0::ILight"]);
        std::fs::write(&path, b"#!/bin/sh\n").unwrap();
        assert_eq!(dynamic_strings(&path), None);
        assert!(!is_program(&path), "a script");
        std::fs::write(&path, b"\x7fEL").unwrap();
        assert!(!is_program(&path), "cut short");
        std::fs::write(&path, tiny_elf(strings)).unwrap();
        assert!(is_program(&path));
        std::fs::remove_file(path).unwrap();
    }
}
