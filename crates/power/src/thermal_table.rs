//! The maker's table of temperature limits, loaded into the kernel by Lumen itself (D116).
//!
//! MediaTek's kernels measure temperature but take their limits (which cooler acts at which temperature, the
//! charging and processor ceilings) from a table the maker ships at [`TABLE`]; on Android a closed one-shot
//! program of the maker's, run as root, reads it and writes it to the kernel. The table is plain text behind a
//! fixed letter shift: lines in pairs, a file under one of the kernel's thermal directories ([`PLACES`]) and
//! the words to write to it. The kernel side is open (its `drivers/misc/mediatek/thermal`); what the maker's
//! program writes was read from the reference phone's kernel log and matches the decoded table line by line.
//!
//! Picked from what the phone has: the table and the kernel's directories; a phone without them has no such
//! table to load. The table is a file of another partition: foreign bytes, checked before anything is written.
#![deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)]

use std::path::Path;

/// Where the maker ships the table.
pub const TABLE: &str = "/vendor/etc/.tp/thermal.conf";
/// The kernel's directories a table line may name, and nothing else.
const PLACES: [&str; 3] = ["/proc/driver/thermal/", "/proc/mtkcooler/", "/proc/mtktz/"];
/// The longest table taken, and the longest value written to one file.
const MAX_TABLE: u64 = 256 << 10;
const MAX_VALUE: usize = 1024;
/// The shift: characters from space to `z`, moved up by their place in the line, the place counted in tens.
const FIRST: u8 = b' ';
const LAST: u8 = b'z';
const PERIOD: usize = 10;

/// One line of the table as the maker wrote it.
fn decode(line: &[u8]) -> String {
    let span = u32::from(LAST.saturating_sub(FIRST)).saturating_add(1);
    line.iter()
        .enumerate()
        .map(|(i, &c)| {
            if !(FIRST..=LAST).contains(&c) {
                return char::from(c);
            }
            let shift = u32::try_from(i.checked_rem(PERIOD).unwrap_or(0)).unwrap_or(0);
            let at = u32::from(c.saturating_sub(FIRST)).saturating_add(span).saturating_sub(shift);
            let back = at.checked_rem(span).unwrap_or(0).saturating_add(u32::from(FIRST));
            char::from_u32(back).unwrap_or('?')
        })
        .collect()
}

/// Whether `path` is one file directly in one of the kernel's thermal directories.
fn allowed(path: &str) -> bool {
    PLACES.iter().any(|p| {
        path.strip_prefix(p).is_some_and(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
    })
}

/// The table's writes in its order: (file, words). A file line with no words after it is only a name the
/// maker lists; lines that are neither (section marks) are passed over.
pub fn entries(table: &[u8]) -> Vec<(String, String)> {
    let mut out = vec![];
    let mut lines = table.split(|&b| b == b'\n').map(|l| decode(l.strip_suffix(b"\r").unwrap_or(l))).peekable();
    while let Some(line) = lines.next() {
        if !line.starts_with('/') {
            continue;
        }
        let Some(value) = lines.next_if(|v| !v.starts_with('/')) else { continue };
        let value = value.trim();
        if !value.is_empty() {
            out.push((line.trim().to_string(), value.to_string()));
        }
    }
    out
}

/// What loading the table did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Loaded {
    pub written: usize,
    /// Lines that name a file outside the kernel's thermal directories, or carry words that are not plain text.
    pub refused: usize,
    /// Files the kernel does not have or that did not take the words.
    pub failed: Vec<String>,
}

/// Loads the maker's table at `table` into the kernel under `root` ("/" on a phone). None when the phone has
/// no such table (or one too large to be one): then there is nothing of this kind to load.
pub fn load(table: &Path, root: &Path) -> Option<Loaded> {
    use std::io::Read;
    let mut bytes = vec![];
    std::fs::File::open(table).ok()?.take(MAX_TABLE.saturating_add(1)).read_to_end(&mut bytes).ok()?;
    if u64::try_from(bytes.len()).is_ok_and(|n| n > MAX_TABLE) {
        return None;
    }
    let mut done = Loaded::default();
    for (path, value) in entries(&bytes) {
        let plain = value.len() <= MAX_VALUE && value.bytes().all(|b| b == b' ' || b.is_ascii_graphic());
        if !allowed(&path) || !plain {
            done.refused = done.refused.saturating_add(1);
            continue;
        }
        // Only a file the kernel has: nothing is ever made.
        let file = std::fs::OpenOptions::new().write(true).open(root.join(path.trim_start_matches('/')));
        match file.and_then(|mut f| std::io::Write::write_all(&mut f, value.as_bytes())) {
            Ok(()) => done.written = done.written.saturating_add(1),
            Err(e) => done.failed.push(format!("{path}: {e}")),
        }
    }
    Some(done)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    /// The maker's shift, forwards (test only).
    fn encode(line: &str) -> Vec<u8> {
        line.bytes()
            .enumerate()
            .map(
                |(i, c)| {
                    if (FIRST..=LAST).contains(&c) { FIRST + ((c - FIRST) as usize + i % PERIOD) as u8 % 91 } else { c }
                },
            )
            .collect()
    }

    #[test]
    fn the_makers_lines_as_seen_on_the_reference_phone() {
        // Two lines copied from the phone's table.
        assert_eq!(decode(b"/qtrg4s slopnhv4giklt"), "/proc/mtkcooler/abcct");
        assert_eq!(decode(b"EYKW$<678"), "EXIT 7000");
    }

    #[test]
    fn a_table_is_written_file_by_file_and_nothing_outside_the_thermal_directories() {
        let dir = std::env::temp_dir().join(format!("lumen-thermal-{}", std::process::id()));
        for d in ["proc/driver/thermal", "proc/mtkcooler", "proc/mtktz", "etc"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("proc/driver/thermal/clatm_setting"), "").unwrap();
        std::fs::write(dir.join("proc/mtkcooler/abcct"), "").unwrap();
        let text = [
            "Sec_Chip_Name",
            "X",
            "Sec_End",
            "/proc/mtkcooler/mtktscpu-sysrst",
            "",
            "/proc/mtkcooler/abcct",
            "EXIT 6000",
            "/proc/driver/thermal/clatm_setting",
            "0 2000 10 15 1 685 0 280 0",
            "/proc/driver/thermal/../../../etc/passwd",
            "x",
            "/etc/passwd",
            "x",
            "/proc/driver/thermal/sub/dir",
            "x",
            "/proc/mtktz/absent",
            "ma_len 1",
            "/proc/mtktz/odd",
            "a\u{1}b",
            "/proc/mtktz/last",
        ];
        let table: Vec<u8> = text.iter().flat_map(|l| [encode(l), b"\r\n".to_vec()].concat()).collect();
        std::fs::write(dir.join("etc/table"), &table).unwrap();
        let done = load(&dir.join("etc/table"), &dir).unwrap();
        assert_eq!((done.written, done.refused, done.failed.len()), (2, 4, 1), "{done:?}");
        assert_eq!(std::fs::read_to_string(dir.join("proc/mtkcooler/abcct")).unwrap(), "EXIT 6000");
        assert_eq!(
            std::fs::read_to_string(dir.join("proc/driver/thermal/clatm_setting")).unwrap(),
            "0 2000 10 15 1 685 0 280 0"
        );
        assert!(!dir.join("etc/passwd").exists());
        assert!(load(&dir.join("etc/none"), &dir).is_none());
        // Bytes that are no table at all: nothing written, no panic.
        for junk in [&b""[..], b"/", b"\xff\xfe/\n\n\n", b"/proc/mtktz/x\n/proc/mtktz/y\n/proc/mtktz/z"] {
            std::fs::write(dir.join("etc/table"), junk).unwrap();
            assert_eq!(load(&dir.join("etc/table"), &dir).unwrap().written, 0);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
