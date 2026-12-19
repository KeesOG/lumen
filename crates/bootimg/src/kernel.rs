//! The one change Lumen makes to a phone's kernel image, and only on phones that need it (AUDIT U9).
//!
//! Phones with two slots that launched before Android 10 keep recovery's ramdisk in `boot`. For a normal start
//! their bootloader puts the word `skip_initramfs` on the kernel command line, and Google's kernels of that time
//! then leave the ramdisk unread and mount Android's system partition as the root: a ramdisk of Lumen's would
//! never run. The bootloader cannot be told otherwise, so the kernel's copy in Lumen's image gets the word it
//! listens for renamed (same length), and never hears it. Nothing else in the kernel changes.
//!
//! The kernel is the maker's (foreign bytes): total, an image that does not read is an error.
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]

use crate::lz4;

/// The word the bootloader says, and what the kernel is left listening for.
const SKIP: &[u8] = b"skip_initramfs";
const WANT: &[u8] = b"want_initramfs";
/// More than any phone's kernel unpacks to.
const MAX_KERNEL: usize = 512 << 20;

/// Packs unpacked kernel bytes the way the kernel came.
type Pack = Box<dyn Fn(&[u8]) -> Vec<u8>>;

/// Renames the word in unpacked kernel bytes; how many places had it.
fn rename(kernel: &mut [u8]) -> usize {
    let mut found = 0usize;
    let mut at = 0usize;
    while let Some(window) = at.checked_add(SKIP.len()).and_then(|end| kernel.get_mut(at..end)) {
        if window == SKIP {
            window.copy_from_slice(WANT);
            found = found.saturating_add(1);
        }
        at = at.saturating_add(1);
    }
    found
}

/// The `kernel` section of a boot image with the skip word renamed: None when this kernel does not know the word
/// (nothing to do). A packed kernel is unpacked, changed and packed the way it was; what follows the packed
/// kernel in the section (the device trees) is kept. gzip-packed kernels are an error: Lumen has no gzip reader yet.
pub fn without_skip_initramfs(kernel: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let (mut raw, used, pack): (Vec<u8>, usize, Pack) = match kernel.get(..4) {
        Some(m) if m == lz4::FRAME_MAGIC => {
            let (raw, used, how) = lz4::unframe(kernel, MAX_KERNEL)?;
            (raw, used, Box::new(move |d| lz4::frame(d, how)))
        }
        Some(m) if m == lz4::LEGACY_MAGIC => {
            let (raw, used) = lz4::unlegacy(kernel, MAX_KERNEL)?;
            (raw, used, Box::new(lz4::legacy))
        }
        Some([0x1f, 0x8b, ..]) => {
            return Err("the kernel is gzip-packed: Lumen cannot unpack it to rename `skip_initramfs` yet".into());
        }
        _ => (kernel.to_vec(), kernel.len(), Box::new(<[u8]>::to_vec)),
    };
    if rename(&mut raw) == 0 {
        return Ok(None);
    }
    let mut out = pack(&raw);
    out.extend_from_slice(kernel.get(used..).unwrap_or_default());
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel() -> Vec<u8> {
        let mut k: Vec<u8> = (0..300_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        k[1000..1014].copy_from_slice(SKIP);
        k[200_000..200_014].copy_from_slice(SKIP);
        k
    }

    #[test]
    fn the_word_is_renamed_in_a_raw_and_in_a_packed_kernel_and_the_rest_is_kept() {
        let raw = kernel();
        let mut want = raw.clone();
        want[1000..1014].copy_from_slice(WANT);
        want[200_000..200_014].copy_from_slice(WANT);
        assert_eq!(without_skip_initramfs(&raw).unwrap().unwrap(), want);
        let trees = b"\xd0\x0d\xfe\xedthe device trees behind the kernel";
        // From the corpus (Pixel 1): an LZ4 frame, blocks of 4 MiB, a content checksum, the trees right behind.
        let how = lz4::Frame { block_size: 7, content_checksum: true };
        let packed = [lz4::frame(&raw, how), trees.to_vec()].concat();
        let out = without_skip_initramfs(&packed).unwrap().unwrap();
        let (back, used, made) = lz4::unframe(&out, 1 << 20).unwrap();
        assert_eq!((back, &out[used..], made), (want.clone(), &trees[..], how));
        let packed = [lz4::legacy(&raw), trees.to_vec()].concat();
        let out = without_skip_initramfs(&packed).unwrap().unwrap();
        let (back, used) = lz4::unlegacy(&out, 1 << 20).unwrap();
        assert_eq!(back, want);
        assert!(out[used..].ends_with(&trees[4..]));
    }

    #[test]
    fn nothing_to_do_and_what_does_not_read() {
        assert_eq!(without_skip_initramfs(b"a kernel without the word"), Ok(None));
        assert_eq!(without_skip_initramfs(b""), Ok(None));
        assert_eq!(without_skip_initramfs(b"skip_initramf"), Ok(None));
        assert!(without_skip_initramfs(&crate::gzip::store(&kernel())).unwrap_err().contains("gzip"));
        let packed = lz4::frame(&kernel(), lz4::Frame { block_size: 4, content_checksum: true });
        for cut in (4..packed.len()).step_by(997) {
            assert!(without_skip_initramfs(&packed[..cut]).is_err(), "cut at {cut}");
        }
    }
}
