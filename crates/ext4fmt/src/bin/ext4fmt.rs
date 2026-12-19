//! `ext4fmt PATH [BYTES]`: formats a file or block device as Lumen's ext4 (dev tool and device proof for A2;
//! init will call the library itself). A file is sized to BYTES; a block device's size comes from the kernel.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::{SystemTime, UNIX_EPOCH};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(path), size) = (args.next(), args.next()) else {
        eprintln!("usage: ext4fmt PATH [BYTES]");
        std::process::exit(2);
    };
    let result = (|| -> std::io::Result<ext4fmt::Layout> {
        let mut f = File::options().read(true).write(true).create(size.is_some()).truncate(false).open(&path)?;
        let bytes = match size {
            Some(s) => {
                let n = s.parse().map_err(|_| std::io::Error::other("BYTES is not a number"))?;
                f.set_len(n)?;
                n
            }
            None => f.seek(SeekFrom::End(0))?,
        };
        let mut random = [0u8; 32];
        File::open("/dev/urandom")?.read_exact(&mut random)?;
        let (mut uuid, mut hash_seed) = ([0u8; 16], [0u8; 16]);
        uuid.copy_from_slice(&random[..16]);
        hash_seed.copy_from_slice(&random[16..]);
        uuid[6] = (uuid[6] & 0x0F) | 0x40; // version 4
        uuid[8] = (uuid[8] & 0x3F) | 0x80;
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let p = ext4fmt::Params {
            bytes,
            uuid,
            hash_seed,
            time,
            label: "userdata",
            reserved_gid: 0,
            zero_inode_tables: false,
        };
        let l = ext4fmt::format(&mut f, &p)?;
        f.sync_all()?;
        Ok(l)
    })();
    match result {
        Ok(l) => println!(
            "ext4fmt: {path}: {} blocks, {} groups, {} inodes, journal {} blocks",
            l.blocks,
            l.groups,
            l.groups * l.inodes_per_group,
            l.journal.1
        ),
        Err(e) => {
            eprintln!("ext4fmt: {path}: {e}");
            std::process::exit(1);
        }
    }
}
