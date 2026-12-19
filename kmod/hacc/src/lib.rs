//! `lumen_hacc`: MediaTek's HACC engine as `/dev/lumen-hacc` (D58). HACC is an AES block whose hardware key
//! (`BK2C`: bound to the chip's HUK) never leaves the chip; software only sees what it encrypts. Lumen tangles the
//! PIN with it, so a copied disk cannot be guessed anywhere but on this phone.
//!
//! One ioctl, `RUN`: 256 bytes in, the same 256 bytes encrypted block by block (AES-128-ECB, hardware key) out.
//! The register sequence is the vendor kernel's own (`drivers/misc/mediatek/masp/asfv2/mach/hacc_sk.c`,
//! `hacc_set_key(AES_HW_KEY)` + `hacc_do_aes`), under the vendor's lock (`osal_hacc_lock`), so the modem's use of
//! HACC never interleaves with ours. The block is found from the device tree (`mediatek,hacc`), never an address
//! in code.
//!
//! Kernel code: no panics. The build (`cargo xtask kmod`) refuses an object that calls anything outside the
//! kernel symbols listed in `kabi.rs`, which catches every `core::panicking` path.
#![no_std]

use core::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use core::ptr::{null, null_mut, read_volatile, write_volatile};

mod kabi {
    include!(env!("LUMEN_KABI"));
}

unsafe extern "C" {
    fn printk(fmt: *const c_char, ...) -> c_int;
    fn of_find_compatible_node(from: *mut c_void, kind: *const c_char, compat: *const c_char) -> *mut c_void;
    fn of_iomap(node: *mut c_void, index: c_int) -> *mut u8;
    fn __iounmap(addr: *mut u8);
    fn misc_register(misc: *mut MiscDevice) -> c_int;
    fn misc_deregister(misc: *mut MiscDevice);
    fn __arch_copy_from_user(to: *mut c_void, from: *const c_void, n: c_ulong) -> c_ulong;
    fn __arch_copy_to_user(to: *mut c_void, from: *const c_void, n: c_ulong) -> c_ulong;
    fn osal_hacc_lock() -> c_int;
    fn osal_hacc_unlock();
}

const ENODEV: c_long = 19;
const ENOMEM: c_long = 12;
const EFAULT: c_long = 14;
const EIO: c_long = 5;
const ENOTTY: c_long = 25;
const EINTR: c_long = 4;

/// Bytes per `RUN`.
pub const LEN: usize = 256;
/// `_IOWR('L', 1, [u8; 256])`.
pub const RUN: c_uint = (3 << 30) | ((LEN as c_uint) << 16) | ((b'L' as c_uint) << 8) | 1;

// HACC registers (vendor `hacc_mach.h`).
const ACON: usize = 0x04;
const ACON2: usize = 0x08;
const ACONK: usize = 0x0c;
const ASRC0: usize = 0x10;
const AKEY0: usize = 0x20;
const ACFG0: usize = 0x40;
const AOUT0: usize = 0x50;
const AES_ENC: u32 = 0x1; // with ECB (0), AES-128 (0), no byte-order change (0)
const AES_START: u32 = 0x1;
const AES_CLR: u32 = 0x2;
const AES_RDY: u32 = 0x8000;
const AES_BK2C: u32 = 0x10;
/// The engine finishes a block in well under a microsecond; this many polls without `RDY` means it is not
/// running (an error, not a wait).
const POLLS: u32 = 1_000_000;

/// User addresses end at `1 << VA_BITS` (arm64 `TASK_SIZE`, `CONFIG_ARM64_VA_BITS` from the kernel's config).
const USER_END: u64 = 1 << kabi::VA_BITS;

static mut BASE: *mut u8 = null_mut();

/// `struct miscdevice` (`include/linux/miscdevice.h`, 4.9).
#[repr(C)]
pub struct MiscDevice {
    minor: c_int,
    name: *const c_char,
    fops: *const FileOperations,
    list: [*mut c_void; 2],
    parent: *mut c_void,
    this_device: *mut c_void,
    groups: *const c_void,
    nodename: *const c_char,
    mode: u16,
}

type Ioctl = unsafe extern "C" fn(*mut c_void, c_uint, c_ulong) -> c_long;

/// `struct file_operations` (4.9): 30 pointers; `owner` at 0, `unlocked_ioctl` at 0x48 (checked against the
/// vendor's own modules for this kernel: `wmt_chrdev_wifi.ko` places `unlocked_ioctl` at 0x48, `open` at 0x60).
#[repr(C)]
pub struct FileOperations {
    owner: *const c_void,
    before_ioctl: [usize; 8],
    unlocked_ioctl: Option<Ioctl>,
    rest: [usize; 20],
}

// SAFETY: never written after load; the kernel only reads it.
unsafe impl Sync for FileOperations {}

static FOPS: FileOperations = FileOperations {
    owner: &raw const kabi::__this_module as *const c_void,
    before_ioctl: [0; 8],
    unlocked_ioctl: Some(ioctl),
    rest: [0; 20],
};

static mut MISC: MiscDevice = MiscDevice {
    minor: 255, // MISC_DYNAMIC_MINOR
    name: c"lumen-hacc".as_ptr(),
    fops: &raw const FOPS,
    list: [null_mut(); 2],
    parent: null_mut(),
    this_device: null_mut(),
    groups: null(),
    nodename: null(),
    mode: 0o600,
};

/// # Safety
/// `base` maps the HACC registers; `off` is one of them.
unsafe fn w(base: *mut u8, off: usize, v: u32) {
    // SAFETY: the caller's mapping covers `off`; MMIO is 32-bit aligned.
    unsafe { write_volatile(base.add(off).cast::<u32>(), v) }
}

/// # Safety
/// As [`w`].
unsafe fn r(base: *mut u8, off: usize) -> u32 {
    // SAFETY: as in `w`.
    unsafe { read_volatile(base.add(off).cast::<u32>()) }
}

/// Encrypts `buf` in place with the hardware key. Caller holds the HACC lock.
///
/// # Safety
/// `base` maps the HACC registers.
unsafe fn run(base: *mut u8, buf: &mut [u8; LEN]) -> Result<(), c_long> {
    // SAFETY: register offsets from the vendor header, inside the mapped block.
    unsafe {
        w(base, ACON2, AES_CLR);
        w(base, ACON, AES_ENC);
        w(base, ACONK, AES_BK2C);
        for i in 0..4 {
            w(base, ACFG0 + 4 * i, 0);
        }
    }
    let mut result = Ok(());
    for block in buf.chunks_exact_mut(16) {
        for (i, word) in block.chunks_exact(4).enumerate() {
            let v = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
            // SAFETY: as above.
            unsafe { w(base, ASRC0 + 4 * i, v) };
        }
        // SAFETY: as above.
        unsafe { w(base, ACON2, AES_START) };
        let mut polls = 0;
        // SAFETY: as above.
        while unsafe { r(base, ACON2) } & AES_RDY == 0 {
            polls += 1;
            if polls == POLLS {
                result = Err(EIO);
                break;
            }
        }
        if result.is_err() {
            break;
        }
        for (i, word) in block.chunks_exact_mut(4).enumerate() {
            // SAFETY: as above.
            let v = unsafe { r(base, AOUT0 + 4 * i) }.to_le_bytes();
            word.copy_from_slice(&v);
        }
    }
    // Leave the engine as the vendor's code does after use: data cleared, no key selected.
    // SAFETY: as above.
    unsafe {
        w(base, ACON2, AES_CLR);
        w(base, ACONK, 0);
        for i in 0..8 {
            w(base, AKEY0 + 4 * i, 0);
        }
    }
    if result.is_err() {
        buf.fill(0);
    }
    result
}

unsafe extern "C" fn ioctl(_file: *mut c_void, cmd: c_uint, arg: c_ulong) -> c_long {
    if cmd != RUN {
        return -ENOTTY;
    }
    if arg.checked_add(LEN as c_ulong).is_none_or(|end| end > USER_END) {
        return -EFAULT;
    }
    let mut buf = [0u8; LEN];
    // SAFETY: `arg..arg+LEN` is a user range (checked above, as `access_ok` would); the copy faults safely.
    if unsafe { __arch_copy_from_user(buf.as_mut_ptr().cast(), arg as *const c_void, LEN as c_ulong) } != 0 {
        return -EFAULT;
    }
    // SAFETY: the vendor's semaphore around every HACC use; interruptible like theirs.
    if unsafe { osal_hacc_lock() } != 0 {
        return -EINTR;
    }
    // SAFETY: BASE was mapped at init and stays mapped until exit; the lock serializes the engine.
    let ran = unsafe { run(BASE, &mut buf) };
    // SAFETY: taken above.
    unsafe { osal_hacc_unlock() };
    let mut ret = match ran {
        Ok(()) => 0,
        Err(e) => -e,
    };
    // SAFETY: same checked user range.
    if ret == 0 && unsafe { __arch_copy_to_user(arg as *mut c_void, buf.as_ptr().cast(), LEN as c_ulong) } != 0 {
        ret = -EFAULT;
    }
    buf.fill(0);
    ret
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn init_module() -> c_int {
    // SAFETY: a NUL-terminated compatible string; NULL `from`/`type` search the whole tree.
    let node = unsafe { of_find_compatible_node(null_mut(), null(), c"mediatek,hacc".as_ptr()) };
    if node.is_null() {
        // SAFETY: printk with a literal format.
        unsafe { printk(c"\x013lumen_hacc: no mediatek,hacc in the device tree\n".as_ptr()) };
        return -ENODEV as c_int;
    }
    // SAFETY: `node` came from the lookup above; its first `reg` is the HACC block. (No reference to drop: this
    // kernel has no CONFIG_OF_DYNAMIC, where of_node_put is an inline no-op and not exported.)
    let base = unsafe { of_iomap(node, 0) };
    if base.is_null() {
        return -ENOMEM as c_int;
    }
    // SAFETY: init runs once, before any ioctl can reach BASE.
    unsafe { BASE = base };
    // SAFETY: MISC is a static the kernel links into its list until misc_deregister.
    let err = unsafe { misc_register(&raw mut MISC) };
    if err != 0 {
        // SAFETY: mapped above, not published.
        unsafe { __iounmap(base) };
        return err;
    }
    // SAFETY: literal format.
    unsafe { printk(c"\x016lumen_hacc: /dev/lumen-hacc ready\n".as_ptr()) };
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn cleanup_module() {
    // SAFETY: registered and mapped in init (exit runs only after a successful init).
    unsafe {
        misc_deregister(&raw mut MISC);
        __iounmap(BASE);
    }
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // Unreachable: the build refuses objects that reference core's panic paths.
    loop {}
}
