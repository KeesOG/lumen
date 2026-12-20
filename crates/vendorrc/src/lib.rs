//! Vendor edge (D78): speaks Android's interfaces to the vendor's code; Lumen asks it in Lumen's terms.
//!
//! What the vendor's partitions say about running its hardware, read from the files it ships (D15: never
//! retyped per phone): its init scripts (`/vendor/etc/init`, `/odm/etc/init`: which binary serves which HAL, as
//! which user, groups and capabilities; the ownership lines of its boot blocks), its ueventd rules (device node
//! owners) and the ids its names stand for. Lumen runs only the HAL services it asks for (D14 owner rule).
// AUDIT S22: this crate reads foreign bytes, so the compiler holds the rule (tests are exempt).
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used, clippy::arithmetic_side_effects)
)]
pub mod action;
pub mod cgroups;
pub mod elf;
pub mod fstab;
pub mod ids;
pub mod pathre;
pub mod props;
pub mod script;
pub mod sensors;
pub mod sepolicy;
pub mod ueventd;
pub mod wifi;

pub use action::{Step, Verb, step};
pub use ids::{Names, capability};
pub use props::prop;
pub use script::{
    Action, BOOT_EVENTS, DIRS, PLATFORM_DATA, POST_FS_DATA, SOCKET_DIR, Scripts, Service, Socket, apply_ownership, dirs,
};
