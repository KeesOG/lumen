//! Broken input (docs/AUDIT.md N2): the readers of foreign bytes return, whatever the bytes. Release builds abort
//! on a panic, so a panic here would be a way for any caller to end a service manager.
use crate::aidl::Wire;
use crate::hidl::Handle;
use crate::parcel::{ANY, Parcel, Reader};
use broken::Rng;

/// Every flat (object-free) reader, in turn, until the parcel ends or one refuses.
fn read_all(data: &[u8], wire: Wire) {
    for first in 0..8 {
        let mut r = Reader::new(data, &[], ANY);
        for step in first..first + 16 {
            let ok = match step % 8 {
                0 => r.aidl_token(wire).is_ok(),
                1 => r.string16().is_ok(),
                2 => r.aidl_strings().is_ok(),
                3 => r.aidl_status().is_ok(),
                4 => r.aidl_parcelable(|p| p.string16()).is_ok(),
                5 => r.cstr().is_ok(),
                6 => r.binder().is_ok(),
                _ => r.i64().is_ok() && r.bool().is_ok(),
            };
            if !ok || r.remaining() == 0 {
                break;
            }
        }
        r.close_unread_fds();
    }
}

#[test]
fn flat_readers_return_on_any_bytes() {
    let mut rng = Rng(0x4c75_6d65_6e21);
    for sdk in [28, 29, 30, 34] {
        let wire = Wire { sdk, vendor: sdk % 2 == 0 };
        let mut p = Parcel::aidl(wire, crate::aidl::MANAGER);
        p.string16(Some("android.hardware.graphics.allocator.IAllocator/default"));
        p.aidl_strings(Some(&["a", "bc"]));
        p.i32(0);
        p.aidl_parcelable(|q| q.string16(Some("x")));
        p.cstr("android.hidl.base@1.0::IBase");
        p.null_binder();
        p.i64(-1);
        for _ in 0..20_000 {
            read_all(&rng.mutate(&p.data), wire);
        }
    }
}

#[test]
fn native_handles_return_on_any_bytes() {
    let mut rng = Rng(0x6861_6e64_6c65);
    // Header (12, 2 fds, 3 ints), then the fds and ints. `fds_installed` false: no number in it is duplicated.
    let valid: Vec<u8> = [12i32, 0, 3, 7, 8, 9].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert!(Handle::parse_bytes(&valid, false).unwrap().is_some());
    for _ in 0..50_000 {
        let _ = Handle::parse_bytes(&rng.mutate(&valid), false);
    }
    // Fds named without the kernel's fd array are refused, never duplicated.
    let with_fds: Vec<u8> = [12i32, 1, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
    assert!(Handle::parse_bytes(&with_fds, false).is_err());
    // Counts that are no counts.
    for bad in [[12i32, -1, 0], [12, i32::MAX, 0], [12, 0, i32::MAX], [8, 0, 0], [12, i32::MAX, i32::MAX]] {
        let b: Vec<u8> = bad.iter().flat_map(|v| v.to_le_bytes()).collect();
        assert!(Handle::parse_bytes(&b, true).is_err(), "{bad:?}");
    }
}
