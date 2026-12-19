//! cpio "newc" archives: the initramfs format every Linux kernel unpacks.

#[derive(Default)]
pub struct Archive {
    out: Vec<u8>,
    ino: u32,
}

impl Archive {
    pub fn new() -> Self {
        Self { out: Vec::new(), ino: 300_000 }
    }

    fn entry(&mut self, name: &str, mode: u32, data: &[u8]) {
        self.entry_dev(name, mode, data, (0, 0));
    }

    fn entry_dev(&mut self, name: &str, mode: u32, data: &[u8], rdev: (u32, u32)) {
        self.ino += 1;
        let name_z = name.len() + 1;
        let fields = [self.ino, mode, 0, 0, 1, 0, data.len() as u32, 0, 0, rdev.0, rdev.1, name_z as u32, 0];
        self.out.extend_from_slice(b"070701");
        for f in fields {
            self.out.extend_from_slice(format!("{f:08X}").as_bytes());
        }
        self.out.extend_from_slice(name.as_bytes());
        self.out.push(0);
        self.pad();
        self.out.extend_from_slice(data);
        self.pad();
    }

    fn pad(&mut self) {
        while !self.out.len().is_multiple_of(4) {
            self.out.push(0);
        }
    }

    /// An entry as another archive had it (its mode says what it is).
    pub fn raw(&mut self, path: &str, mode: u32, data: &[u8]) {
        self.entry(path, mode, data);
    }

    pub fn dir(&mut self, path: &str) {
        self.entry(path, 0o040_755, &[]);
    }
    pub fn file(&mut self, path: &str, perm: u32, data: &[u8]) {
        self.entry(path, 0o100_000 | perm, data);
    }
    pub fn symlink(&mut self, path: &str, target: &str) {
        self.entry(path, 0o120_777, target.as_bytes());
    }

    /// Character device node (e.g. dev/console 5:1, which the kernel opens for PID 1's stdio).
    pub fn char_dev(&mut self, path: &str, perm: u32, major: u32, minor: u32) {
        self.entry_dev(path, 0o020_000 | perm, &[], (major, minor));
    }

    pub fn finish(mut self) -> Vec<u8> {
        self.ino = 0;
        self.entry("TRAILER!!!", 0, &[]);
        self.out
    }
}

/// One entry of an archive that is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: String,
    pub mode: u32,
    pub data: &'a [u8],
}

impl Entry<'_> {
    pub fn is_file(&self) -> bool {
        self.mode & 0o170_000 == 0o100_000
    }
}

/// Reads "newc" archives (a vendor's ramdisk, unpacked: foreign bytes). Several archives one after another read as
/// one, as the kernel takes them. Total: a broken archive is an error, never a panic.
#[cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
pub fn entries(archive: &[u8]) -> Result<Vec<Entry<'_>>, String> {
    let hex = |at: usize| -> Result<usize, String> {
        let end = at.checked_add(8).ok_or("cpio: offset overflow")?;
        let s = archive.get(at..end).and_then(|b| std::str::from_utf8(b).ok()).ok_or("cpio: header cut short")?;
        usize::from_str_radix(s, 16).map_err(|_| format!("cpio: not a number at {at}"))
    };
    let pad = |n: usize| n.checked_add(3).map(|n| n & !3).ok_or("cpio: offset overflow");
    let mut out = Vec::new();
    let mut at = 0usize;
    loop {
        // Between archives: zero padding.
        while archive.get(at) == Some(&0) {
            at = at.checked_add(1).ok_or("cpio: offset overflow")?;
        }
        if at >= archive.len() {
            return Ok(out);
        }
        let magic = at.checked_add(6).and_then(|end| archive.get(at..end));
        if magic != Some(b"070701".as_slice()) && magic != Some(b"070702".as_slice()) {
            return Err(format!("cpio: no entry header at {at}"));
        }
        let field = |i: usize| at.checked_add(6).and_then(|a| a.checked_add(i.checked_mul(8)?)).ok_or("cpio: offset");
        let (mode, size, name_len) = (hex(field(1)?)?, hex(field(6)?)?, hex(field(11)?)?);
        let name_at = at.checked_add(110).ok_or("cpio: offset overflow")?;
        let name_end = name_at.checked_add(name_len).ok_or("cpio: offset overflow")?;
        let name = archive.get(name_at..name_end).ok_or("cpio: a name runs past the archive")?;
        let name = String::from_utf8_lossy(name.split(|&c| c == 0).next().unwrap_or_default()).into_owned();
        let data_at = pad(name_end)?;
        let data_end = data_at.checked_add(size).ok_or("cpio: offset overflow")?;
        let data = archive.get(data_at..data_end).ok_or_else(|| format!("cpio: {name}: data runs past the archive"))?;
        at = pad(data_end)?;
        if name != "TRAILER!!!" {
            out.push(Entry { name, mode: u32::try_from(mode).map_err(|_| "cpio: mode")?, data });
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn what_is_written_reads_back_and_broken_archives_are_refused() {
        let mut a = super::Archive::new();
        a.dir("lib");
        a.file("lib/modules.load", 0o644, b"a.ko\nb.ko\n");
        a.symlink("init", "/system/bin/init");
        let mut bytes = a.finish();
        let first = bytes.len();
        bytes.extend([0u8; 512]); // padding, then a second archive, as a vendor ramdisk has them
        let mut b = super::Archive::new();
        b.file("x", 0o600, &[9; 5]);
        bytes.extend(b.finish());
        let all = super::entries(&bytes).unwrap();
        let names: Vec<&str> = all.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["lib", "lib/modules.load", "init", "x"]);
        assert_eq!(all[1].data, b"a.ko\nb.ko\n");
        assert!(all[1].is_file() && !all[0].is_file() && !all[2].is_file());
        assert_eq!(all[3].data, [9; 5]);
        for cut in 1..first {
            let _ = super::entries(&bytes[..cut]);
        }
        for at in (0..first).step_by(3) {
            let mut bad = bytes.clone();
            bad[at] = b'F';
            let _ = super::entries(&bad);
            bad[at] = b'x';
            let _ = super::entries(&bad);
        }
        assert!(super::entries(b"garbage").is_err());
    }

    #[test]
    fn layout() {
        let mut a = super::Archive::new();
        a.file("init", 0o755, b"#!x");
        let out = a.finish();
        assert_eq!(&out[..6], b"070701");
        assert!(out.len().is_multiple_of(4));
        // header (110) + "init\0" padded to 116, then 3 bytes data padded to 4.
        assert_eq!(&out[116..119], b"#!x");
        assert!(out.windows(10).any(|w| w == b"TRAILER!!!"));
    }
}
