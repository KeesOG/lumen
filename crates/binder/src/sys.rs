//! The kernel's binder interface (include/uapi/linux/android/binder.h), 64-bit layout. Command and return codes
//! are built with the header's own `_IO*` macros, so each value can be checked against it by eye.

const fn ioc(dir: u32, ty: u8, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((ty as u32) << 8) | nr
}
const fn io(ty: u8, nr: u32) -> u32 {
    ioc(0, ty, nr, 0)
}
const fn iow(ty: u8, nr: u32, size: usize) -> u32 {
    ioc(1, ty, nr, size)
}
const fn ior(ty: u8, nr: u32, size: usize) -> u32 {
    ioc(2, ty, nr, size)
}
const fn iowr(ty: u8, nr: u32, size: usize) -> u32 {
    ioc(3, ty, nr, size)
}

/// `struct binder_write_read`.
#[repr(C)]
#[derive(Default)]
pub struct WriteRead {
    pub write_size: u64,
    pub write_consumed: u64,
    pub write_buffer: u64,
    pub read_size: u64,
    pub read_consumed: u64,
    pub read_buffer: u64,
}

/// `struct binder_transaction_data`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Txn {
    /// Handle (outgoing) or the local object's pointer (incoming).
    pub target: u64,
    pub cookie: u64,
    pub code: u32,
    pub flags: u32,
    pub sender_pid: i32,
    pub sender_euid: u32,
    pub data_size: u64,
    pub offsets_size: u64,
    pub data: u64,
    pub offsets: u64,
}

/// `struct binder_transaction_data_sg`.
#[repr(C)]
pub struct TxnSg {
    pub txn: Txn,
    pub buffers_size: u64,
}

/// `struct flat_binder_object` / `binder_fd_object`: header type, flags, the binder/handle/fd, cookie.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Flat {
    pub kind: u32,
    pub flags: u32,
    pub value: u64,
    pub cookie: u64,
}

/// `struct binder_buffer_object`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct BufferObj {
    pub kind: u32,
    pub flags: u32,
    pub buffer: u64,
    pub length: u64,
    pub parent: u64,
    pub parent_offset: u64,
}

/// `struct binder_fd_array_object`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct FdArray {
    pub kind: u32,
    pub pad: u32,
    pub num_fds: u64,
    pub parent: u64,
    pub parent_offset: u64,
}

const fn pack(c: [u8; 3]) -> u32 {
    (c[0] as u32) << 24 | (c[1] as u32) << 16 | (c[2] as u32) << 8 | 0x85 // B_TYPE_LARGE
}
pub const TYPE_BINDER: u32 = pack(*b"sb*");
pub const TYPE_WEAK_BINDER: u32 = pack(*b"wb*");
pub const TYPE_HANDLE: u32 = pack(*b"sh*");
pub const TYPE_WEAK_HANDLE: u32 = pack(*b"wh*");
pub const TYPE_FD: u32 = pack(*b"fd*");
pub const TYPE_FDA: u32 = pack(*b"fda");
pub const TYPE_PTR: u32 = pack(*b"pt*");

pub const FLAT_ACCEPTS_FDS: u32 = 0x100;
pub const BUFFER_HAS_PARENT: u32 = 1;
pub const TF_ONE_WAY: u32 = 0x01;
pub const TF_STATUS_CODE: u32 = 0x08;
pub const TF_ACCEPT_FDS: u32 = 0x10;

pub const WRITE_READ: u32 = iowr(b'b', 1, size_of::<WriteRead>());
pub const SET_MAX_THREADS: u32 = iow(b'b', 5, 4);
pub const SET_CONTEXT_MGR: u32 = iow(b'b', 7, 4);
pub const VERSION: u32 = iowr(b'b', 9, 4);
pub const SET_CONTEXT_MGR_EXT: u32 = iow(b'b', 13, size_of::<Flat>());
/// The protocol version this code speaks (the 64-bit one).
pub const PROTOCOL: i32 = 8;

// Commands to the driver (`enum binder_driver_command_protocol`).
pub const BC_TRANSACTION: u32 = iow(b'c', 0, size_of::<Txn>());
pub const BC_REPLY: u32 = iow(b'c', 1, size_of::<Txn>());
pub const BC_FREE_BUFFER: u32 = iow(b'c', 3, 8);
pub const BC_INCREFS: u32 = iow(b'c', 4, 4);
pub const BC_ACQUIRE: u32 = iow(b'c', 5, 4);
pub const BC_RELEASE: u32 = iow(b'c', 6, 4);
pub const BC_DECREFS: u32 = iow(b'c', 7, 4);
pub const BC_INCREFS_DONE: u32 = iow(b'c', 8, 16);
pub const BC_ACQUIRE_DONE: u32 = iow(b'c', 9, 16);
pub const BC_REGISTER_LOOPER: u32 = io(b'c', 11);
pub const BC_ENTER_LOOPER: u32 = io(b'c', 12);
/// `struct binder_handle_cookie` is packed: 4 + 8 bytes.
pub const BC_REQUEST_DEATH_NOTIFICATION: u32 = iow(b'c', 14, 12);
pub const BC_CLEAR_DEATH_NOTIFICATION: u32 = iow(b'c', 15, 12);
pub const BC_DEAD_BINDER_DONE: u32 = iow(b'c', 16, 8);
pub const BC_TRANSACTION_SG: u32 = iow(b'c', 17, size_of::<TxnSg>());
pub const BC_REPLY_SG: u32 = iow(b'c', 18, size_of::<TxnSg>());

// Returns from the driver (`enum binder_driver_return_protocol`).
pub const BR_ERROR: u32 = ior(b'r', 0, 4);
pub const BR_OK: u32 = io(b'r', 1);
pub const BR_TRANSACTION_SEC_CTX: u32 = ior(b'r', 2, size_of::<Txn>() + 8);
pub const BR_TRANSACTION: u32 = ior(b'r', 2, size_of::<Txn>());
pub const BR_REPLY: u32 = ior(b'r', 3, size_of::<Txn>());
pub const BR_ACQUIRE_RESULT: u32 = ior(b'r', 4, 4);
pub const BR_DEAD_REPLY: u32 = io(b'r', 5);
pub const BR_TRANSACTION_COMPLETE: u32 = io(b'r', 6);
pub const BR_INCREFS: u32 = ior(b'r', 7, 16);
pub const BR_ACQUIRE: u32 = ior(b'r', 8, 16);
pub const BR_RELEASE: u32 = ior(b'r', 9, 16);
pub const BR_DECREFS: u32 = ior(b'r', 10, 16);
pub const BR_ATTEMPT_ACQUIRE: u32 = ior(b'r', 11, 24);
pub const BR_NOOP: u32 = io(b'r', 12);
pub const BR_SPAWN_LOOPER: u32 = io(b'r', 13);
pub const BR_FINISHED: u32 = io(b'r', 14);
pub const BR_DEAD_BINDER: u32 = ior(b'r', 15, 8);
pub const BR_CLEAR_DEATH_NOTIFICATION_DONE: u32 = ior(b'r', 16, 8);
pub const BR_FAILED_REPLY: u32 = io(b'r', 17);
pub const BR_FROZEN_REPLY: u32 = io(b'r', 18);
pub const BR_ONEWAY_SPAM_SUSPECT: u32 = io(b'r', 19);
pub const BR_TRANSACTION_PENDING_FROZEN: u32 = io(b'r', 20);

/// Bytes of payload after a return code (the code's size field), for skipping ones this code does not handle.
pub const fn payload(code: u32) -> usize {
    ((code >> 16) & 0x3fff) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn codes_match_the_header() {
        // The values the uapi macros give on 64-bit kernels, worked out by hand from the header.
        assert_eq!(WRITE_READ, 0xc030_6201);
        assert_eq!(VERSION, 0xc004_6209);
        assert_eq!(BC_TRANSACTION, 0x4040_6300);
        assert_eq!(BC_TRANSACTION_SG, 0x4048_6311);
        assert_eq!(BC_REQUEST_DEATH_NOTIFICATION, 0x400c_630e);
        assert_eq!(BR_REPLY, 0x8040_7203);
        assert_eq!(BR_TRANSACTION_SEC_CTX, 0x8048_7202);
        assert_eq!(BR_DEAD_BINDER, 0x8008_720f);
        assert_eq!(TYPE_BINDER, 0x7362_2a85);
        assert_eq!(TYPE_PTR, 0x7074_2a85);
        assert_eq!(TYPE_FDA, 0x6664_6185);
        assert_eq!(size_of::<Txn>(), 64);
        assert_eq!(size_of::<BufferObj>(), 40);
        assert_eq!(size_of::<FdArray>(), 32);
        assert_eq!(payload(BR_INCREFS), 16);
    }
}
