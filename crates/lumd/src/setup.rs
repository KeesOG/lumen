//! Set-up mode (D105): the phone has no programs image yet (or not the one its signed ramdisk names), so init
//! starts the bridge with `--setup NODE` instead of the system. NODE is a block device init made for exactly the
//! sectors of Lumen's partition; this module never sees the rest of the storage.
//!
//! One service, `system-image`, for any computer: the bytes are written to NODE, read back, and the hash tree
//! is built again from what was read. Only when its root is the one in the signed pin file (and the tree that
//! came with the image is that tree) does lumd say so and end, which is init's sign to open the partition. The
//! computer and the cable are not trusted: what they send is foreign, and a wrong image is merely not opened.
//! Attacker stopped: one at the USB port during set-up cannot plant programs, only waste the transfer.
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use std::fs;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::sync::OnceLock;
use std::sync::mpsc::Receiver;

use lumproto::{Frame, Kind};

use crate::session::{Out, exit};

/// The service's name on the wire.
pub const SERVICE: &str = "system-image";
/// The partition's name in the pin file (`init`'s `storage::PROGRAMS`).
const PARTITION: &str = "lumen";
const PINS: &str = "/lumen/verity";

struct Setup {
    node: String,
    values: avb::Hashtree,
}

static SETUP: OnceLock<Setup> = OnceLock::new();

/// The writable device init makes for set-up (`init`'s `storage::SETUP_NODE`), and the pipe init waits on.
const NODE: &str = "/dev/block/mapper/lumen-setup";
const DONE: &str = "/dev/lumen-setup-done";

/// Whether this lumd runs in set-up mode: it takes the image and nothing else.
pub fn active() -> bool {
    SETUP.get().is_some()
}

/// Where the image goes now: set-up mode's node, or (the open dev bridge, which init leaves running during
/// set-up) init's node while it exists.
fn target() -> Result<(String, avb::Hashtree), String> {
    if let Some(s) = SETUP.get() {
        return Ok((s.node.clone(), s.values.clone()));
    }
    if crate::OPEN && fs::metadata(NODE).is_ok() {
        return Ok((NODE.to_string(), values(&fs::read_to_string(PINS).map_err(|e| format!("{PINS}: {e}"))?)?));
    }
    Err(lumproto::NOT_IN_SETUP.into())
}

/// Whether an OPEN's payload asks for the one service of set-up mode.
pub fn is_request(payload: &[u8]) -> bool {
    lumproto::parse_request(payload).first().map(String::as_str) == Some(SERVICE)
}

/// The values of Lumen's partition from the signed pin file.
fn values(pins: &str) -> Result<avb::Hashtree, String> {
    let line = pins
        .lines()
        .map(str::trim)
        .find(|l| l.split_whitespace().next() == Some(PARTITION))
        .ok_or("the signed pin file names no programs image")?;
    let values = avb::Hashtree::from_pin_line(line)?;
    values.built_tree_len().ok_or("the pinned values are not of an image Lumen builds")?;
    Ok(values)
}

pub fn begin(node: &str) -> Result<(), String> {
    if node.is_empty() {
        return Err("--setup needs the partition's node".into());
    }
    let values = values(&fs::read_to_string(PINS).map_err(|e| format!("{PINS}: {e}"))?)?;
    crate::log(&format!(
        "set-up mode (D105): waiting for Lumen's programs image ({} KiB) for {node}",
        values.image_size >> 10
    ));
    SETUP.set(Setup { node: node.to_string(), values }).map_err(|_| "--setup given twice".to_string())
}

/// What the host sent, in order.
pub enum Chunk {
    Data(Vec<u8>),
    End,
    Cancelled,
}

/// Writes the image arriving as `chunks` to `target`, then proves what `target` now holds against `values`.
/// Returns the bytes kept. Nothing is believed until it was read back.
pub fn receive(
    target: &mut (impl Read + Write + Seek),
    values: &avb::Hashtree,
    chunks: impl Iterator<Item = Chunk>,
    said: &mut dyn FnMut(u8),
) -> Result<u64, String> {
    let io = |e: io::Error| e.to_string();
    let tree_len = values.built_tree_len().ok_or("the pinned values are not of an image Lumen builds")?;
    let total = values.image_size.checked_add(tree_len).ok_or("image size")?;
    let room = target.seek(SeekFrom::End(0)).map_err(io)?;
    if total > room {
        return Err(format!("the image is {total} bytes, the partition {room}"));
    }
    target.seek(SeekFrom::Start(0)).map_err(io)?;
    let mut got = 0u64;
    let mut ended = false;
    let mut percent = None;
    for c in chunks {
        match c {
            Chunk::Data(b) => {
                got = got
                    .checked_add(b.len() as u64)
                    .filter(|n| *n <= total)
                    .ok_or(format!("more than the image's {total} bytes sent"))?;
                target.write_all(&b).map_err(io)?;
                let now = got.checked_mul(100).and_then(|n| n.checked_div(total)).and_then(|p| u8::try_from(p).ok());
                if now != percent {
                    percent = now;
                    said(now.unwrap_or(0).min(lumproto::setup_said::FULL));
                }
            }
            Chunk::End => {
                ended = true;
                break;
            }
            Chunk::Cancelled => return Err("cancelled".into()),
        }
    }
    if !ended {
        return Err("the computer went away before the end".into());
    }
    if got != total {
        return Err(format!("{got} bytes sent, the image is {total}"));
    }
    target.flush().map_err(io)?;
    said(lumproto::setup_said::CHECKING);
    // Read back what the storage holds now; sizes are the signed values', checked against the partition above.
    let len = |n: u64| usize::try_from(n).map_err(|_| "image larger than memory".to_string());
    let mut data = vec![0u8; len(values.image_size)?];
    let mut tree = vec![0u8; len(tree_len)?];
    target.seek(SeekFrom::Start(0)).map_err(io)?;
    target.read_exact(&mut data).map_err(io)?;
    target.read_exact(&mut tree).map_err(io)?;
    let (built, built_tree) =
        avb::Hashtree::build(PARTITION, &data, &values.salt, crypto::sha256).ok_or("image size")?;
    if built.root != values.root {
        return Err("this is not the programs image this phone's signed start-up names (hash tree root differs)".into());
    }
    if built_tree != tree {
        return Err("the hash tree sent with the image is not the image's".into());
    }
    Ok(total)
}

/// The stream of one OPEN in set-up mode.
pub fn serve(service: &str, id: u32, rx: Receiver<Frame>, out: &Out) {
    let (node, values) = match target() {
        Ok(t) => t,
        Err(e) => return exit(out, id, 1, &e),
    };
    if service != SERVICE {
        return exit(out, id, 1, "set-up mode: this phone takes only Lumen's programs image now (D105)");
    }
    let chunks = rx.iter().filter_map(|f| match f.kind {
        Kind::Data => Some(Chunk::Data(f.payload)),
        Kind::Eof => Some(Chunk::End),
        Kind::Kill => Some(Chunk::Cancelled),
        _ => None,
    });
    // Init's set-up screen shows how far this is; init holds the pipe open, so this never waits.
    let mut pipe = fs::OpenOptions::new().write(true).open(DONE).ok();
    let mut said = |b: u8| {
        if let Some(p) = pipe.as_mut() {
            let _ = p.write_all(&[b]);
        }
    };
    let held = lsys::block_writable(&node);
    let r = fs::OpenOptions::new().read(true).write(true).open(&node).map_err(|e| format!("{node}: {e}")).and_then(
        |mut f| {
            let n = receive(&mut f, &values, chunks, &mut said)?;
            f.sync_all().map_err(|e| e.to_string())?;
            Ok(n)
        },
    );
    drop(held);
    match r {
        Ok(n) => {
            crate::log(&format!("set-up: programs image written and proven ({n} bytes); handing over to init"));
            exit(out, id, 0, &format!("{n} bytes written and proven against the signed root; Lumen starts now"));
            // Init waits on this pipe to open the partition (through dm-verity: it takes no one's word).
            said(lumproto::setup_said::DONE);
            if active() {
                std::process::exit(0); // the set-up bridge has nothing more to do
            }
        }
        Err(e) => {
            said(lumproto::setup_said::REFUSED);
            crate::log(&format!("set-up: image refused: {e}"));
            exit(out, id, 1, &format!("refused: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    /// An image as `xtask` builds one (data, then its tree) and its values.
    fn image(blocks: usize) -> (Vec<u8>, avb::Hashtree) {
        let data: Vec<u8> = (0..blocks * 4096).map(|i| ((i * 31) >> 3) as u8).collect();
        let (values, tree) = avb::Hashtree::build(PARTITION, &data, &[7; 32], crypto::sha256).unwrap();
        ([data, tree].concat(), values)
    }

    fn chunks(image: &[u8], size: usize) -> impl Iterator<Item = Chunk> + '_ {
        image.chunks(size).map(|c| Chunk::Data(c.to_vec())).chain([Chunk::End])
    }

    fn partition(len: usize) -> Cursor<Vec<u8>> {
        Cursor::new(vec![0xEEu8; len])
    }

    #[test]
    fn the_named_image_is_written_and_proven() {
        let (img, values) = image(300);
        let mut p = partition(img.len() + 8192);
        let mut said = Vec::new();
        assert_eq!(receive(&mut p, &values, chunks(&img, 1000), &mut |b| said.push(b)), Ok(img.len() as u64));
        // The screen hears every percent once, in order, then that the check began.
        assert_eq!(said.last(), Some(&lumproto::setup_said::CHECKING));
        assert!(said.windows(2).all(|w| w[0] < w[1]) && said.contains(&100) && said.len() > 50, "{said:?}");
        assert_eq!(&p.get_ref()[..img.len()], &img[..]);
        // The pin line as the ramdisk carries it reads back to values this module accepts.
        assert_eq!(super::values(&format!("# c\nvendor 1 2 3\n{}\n", values.pin_line())).unwrap().root, values.root);
        assert!(super::values("vendor 1 2 3\n").is_err());
    }

    #[test]
    fn anything_else_is_refused() {
        let (img, values) = image(300);
        let room = img.len() + 8192;
        let refused = |sent: Vec<Chunk>, why: &str| {
            let e = receive(&mut partition(room), &values, sent.into_iter(), &mut |_| {}).unwrap_err();
            assert!(e.contains(why), "{e}");
        };
        let all = |img: &[u8]| chunks(img, 4096).collect::<Vec<_>>();
        // One bit of a program changed; one bit of the tree changed.
        let mut bad = img.clone();
        bad[5000] ^= 1;
        refused(all(&bad), "root differs");
        let mut bad = img.clone();
        *bad.last_mut().unwrap() ^= 1;
        refused(all(&bad), "hash tree sent with the image");
        // Another image of the same size (an older or foreign build).
        let other: Vec<u8> = img.iter().map(|b| b.wrapping_add(1)).collect();
        refused(all(&other), "root differs");
        // Too short, too long, no end, cancelled, nothing.
        refused(all(&img[..img.len() - 1]), "bytes sent");
        refused(all(&[img.clone(), vec![0]].concat()), "more than");
        let mut no_end = all(&img);
        no_end.pop();
        refused(no_end, "went away");
        refused(vec![Chunk::Data(img[..10].to_vec()), Chunk::Cancelled], "cancelled");
        refused(vec![Chunk::End], "0 bytes sent");
        // A partition smaller than the image: nothing is written.
        let mut small = partition(img.len() - 1);
        assert!(receive(&mut small, &values, chunks(&img, 4096), &mut |_| {}).unwrap_err().contains("the partition"));
        assert!(small.get_ref().iter().all(|b| *b == 0xEE));
        // Sending more than the image never writes past the image's length.
        let mut p = partition(room);
        let flood = (0..2000).map(|_| Chunk::Data(vec![1; 4096]));
        assert!(receive(&mut p, &values, flood, &mut |_| {}).is_err());
        assert!(p.get_ref()[img.len()..].iter().all(|b| *b == 0xEE));
    }
}
