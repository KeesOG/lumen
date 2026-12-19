//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! Lumen's binder: talks to the kernel's binder driver directly (no libbinder). `sys`: the kernel's interface;
//! `parcel`: values and objects; `driver`: calls, served objects, references, deaths; `hidl`/`aidl`: the two
//! encodings Android HALs speak.
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
pub mod aidl;
#[cfg(test)]
mod broken;
pub mod driver;
pub mod fmq;
pub mod hidl;
pub mod inproc;
pub mod parcel;
pub mod sys;

pub use driver::{Binder, Caller, Error, Object, Remote, Reply, UNKNOWN_TRANSACTION};
pub use parcel::{Parcel, Reader};
