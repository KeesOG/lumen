//! Commands lumd answers itself, so a native Lumen (no shell, no coreutils) is inspectable from day one.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};

pub fn run(argv: &[&str]) -> Option<io::Result<String>> {
    let (name, a) = argv.split_first()?;
    Some(match *name {
        "ls" => ls(a.first().copied().unwrap_or("/")),
        "ps" => ps(),
        "dmesg" => dmesg(),
        "mount" => fs::read_to_string("/proc/mounts"),
        "uname" => fs::read_to_string("/proc/version"),
        "info" => info(),
        #[cfg(feature = "dev")]
        "awake" if matches!(a, ["on" | "off"]) => Ok(format!("{}\n", crate::listening_awake(a == ["on"]))),
        "rm" => a.iter().try_for_each(fs::remove_file).map(|()| String::new()),
        "mkdir" => a.iter().try_for_each(fs::create_dir_all).map(|()| String::new()),
        "mv" if a.len() == 2 => match a {
            [from, to] => fs::rename(from, to).map(|()| String::new()),
            _ => Ok(String::new()),
        },
        "kill" if !a.is_empty() => a
            .iter()
            .map(|p| p.parse().map_err(|_| io::Error::other(format!("bad pid {p}"))))
            .try_for_each(|p: io::Result<i32>| lsys::signal(p?, lsys::SIGTERM))
            .map(|()| String::new()),
        "fingerprint" if !a.is_empty() => a.iter().map(|p| fingerprint(p)).collect(),
        _ => return None,
    })
}

/// One line for a file or block device: its size and a fingerprint of every byte (the SHA-256 of the SHA-256s
/// of its 16 MiB pieces, read on four threads). For proving that a partition is byte for byte what it was.
fn fingerprint(path: &str) -> io::Result<String> {
    use std::io::{Seek, SeekFrom};
    use std::os::unix::fs::FileExt;
    const PIECE: u64 = 16 << 20;
    const THREADS: u64 = 4;
    let size = fs::File::open(path)?.seek(SeekFrom::End(0))?;
    let pieces = size.div_ceil(PIECE);
    let hash = |from: u64, to: u64| -> io::Result<Vec<u8>> {
        let f = fs::File::open(path)?;
        let mut buf = vec![0u8; PIECE as usize];
        let mut out = Vec::new();
        for i in from..to {
            let len = PIECE.min(size.saturating_sub(i.saturating_mul(PIECE))) as usize;
            let piece = buf.get_mut(..len).ok_or_else(|| io::Error::other("piece"))?;
            f.read_exact_at(piece, i.saturating_mul(PIECE))?;
            out.extend_from_slice(&crypto::sha256(piece));
        }
        Ok(out)
    };
    let per = pieces.div_ceil(THREADS).max(1);
    let parts: Vec<io::Result<Vec<u8>>> = std::thread::scope(|s| {
        let hash = &hash;
        let running: Vec<_> =
            (0..THREADS).map(|t| s.spawn(move || hash((t * per).min(pieces), ((t + 1) * per).min(pieces)))).collect();
        running.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(io::Error::other("hash thread")))).collect()
    });
    let mut all = Vec::new();
    for p in parts {
        all.extend_from_slice(&p?);
    }
    let sum: String = crypto::sha256(&all).iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{sum} {size:>12} {path}\n"))
}

fn ls(path: &str) -> io::Result<String> {
    let mut names: Vec<_> = fs::read_dir(path)?.flatten().collect();
    names.sort_by_key(|e| e.file_name());
    let mut s = String::new();
    for e in names {
        let Ok(m) = e.path().symlink_metadata() else { continue };
        let t = m.file_type();
        let kind = match () {
            _ if t.is_dir() => 'd',
            _ if t.is_symlink() => 'l',
            _ if t.is_char_device() => 'c',
            _ if t.is_block_device() => 'b',
            _ if t.is_fifo() => 'p',
            _ if t.is_socket() => 's',
            _ => '-',
        };
        let name = e.file_name().to_string_lossy().into_owned();
        let extra = if t.is_symlink() {
            format!(" -> {}", fs::read_link(e.path()).map(|p| p.display().to_string()).unwrap_or_default())
        } else if t.is_char_device() || t.is_block_device() {
            format!("  ({}, {})", (m.rdev() >> 8) & 0xfff, (m.rdev() & 0xff) | ((m.rdev() >> 12) & 0xfff00))
        } else {
            String::new()
        };
        let _ = writeln!(
            s,
            "{kind}{:04o} {:>5}:{:<5} {:>10}  {name}{extra}",
            m.permissions().mode() & 0o7777,
            m.uid(),
            m.gid(),
            m.len()
        );
    }
    Ok(s)
}

fn ps() -> io::Result<String> {
    let mut pids: Vec<u32> =
        fs::read_dir("/proc")?.flatten().filter_map(|e| e.file_name().to_str()?.parse().ok()).collect();
    pids.sort_unstable();
    let mut s = String::from("  PID  PPID   RSS_KB  CMD\n");
    for pid in pids {
        let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        // comm is in parentheses and may contain spaces: fields after the last ')'.
        // The name is the process's own choice (any bytes): every cut is a checked one.
        let Some((head, rest)) = stat.rsplit_once(')') else { continue };
        let f: Vec<&str> = rest.trim_start().split(' ').collect();
        let ppid = f.get(1).copied().unwrap_or("?");
        let rss_pages: u64 = f.get(21).and_then(|v| v.parse().ok()).unwrap_or(0);
        let cmd = fs::read(format!("/proc/{pid}/cmdline"))
            .ok()
            .filter(|c| !c.is_empty())
            .map(|c| String::from_utf8_lossy(&c).replace('\0', " ").trim().to_string())
            .unwrap_or_else(|| format!("[{}]", head.split_once('(').map_or(head, |(_, name)| name)));
        let _ = writeln!(s, "{pid:>5} {ppid:>5} {:>8}  {cmd}", rss_pages * 4);
    }
    Ok(s)
}

fn info() -> io::Result<String> {
    let mem = fs::read_to_string("/proc/meminfo")?;
    let kb =
        |k: &str| mem.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)?.parse::<u64>().ok());
    let up = fs::read_to_string("/proc/uptime")?;
    Ok(format!(
        "kernel  {}uptime  {} s\nmemory  {} MiB total, {} MiB available\ncpus    {}\n",
        fs::read_to_string("/proc/version")?,
        up.split_whitespace().next().unwrap_or("?"),
        kb("MemTotal:").unwrap_or(0) / 1024,
        kb("MemAvailable:").unwrap_or(0) / 1024,
        fs::read_to_string("/sys/devices/system/cpu/online").unwrap_or_default().trim()
    ))
}

/// The ring buffer so far (non-blocking /dev/kmsg read until EAGAIN), formatted like dmesg.
fn dmesg() -> io::Result<String> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    const O_NONBLOCK: i32 = 0o4000;
    let mut f = fs::OpenOptions::new().read(true).custom_flags(O_NONBLOCK).open("/dev/kmsg")?;
    let mut s = String::new();
    let mut buf = vec![0u8; 8192];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => s.push_str(&kmsg_line(buf.get(..n).unwrap_or_default())),
            Err(e) if e.raw_os_error() == Some(32) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) => return Err(e),
        }
    }
    Ok(s)
}

/// "pri,seq,usec,flags[,..];text\n[ KEY=value\n]" → "[ sec.usec] text\n".
pub fn kmsg_line(rec: &[u8]) -> String {
    let rec = String::from_utf8_lossy(rec);
    let Some((meta, rest)) = rec.split_once(';') else { return rec.into_owned() };
    let text = rest.lines().next().unwrap_or("");
    let us: u64 = meta.split(',').nth(2).and_then(|v| v.parse().ok()).unwrap_or(0);
    format!("[{:>5}.{:06}] {text}\n", us / 1_000_000, us % 1_000_000)
}

#[cfg(test)]
mod tests {
    #[test]
    fn kmsg_format() {
        assert_eq!(
            super::kmsg_line(b"6,339,5140900,-;NET: Registered\n SUBSYSTEM=net\n"),
            "[    5.140900] NET: Registered\n"
        );
    }
}
