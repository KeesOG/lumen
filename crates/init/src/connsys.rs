//! The connectivity chip's driver (Wi-Fi, Bluetooth, GPS, FM in one) started by Lumen itself (D116).
//!
//! On MediaTek phones whose connectivity chip is part of the processor, the kernel's driver is brought up
//! through a small detect device ([`DETECT`]): ask it which chip the processor carries, tell it that this is
//! the chip to use, and have it start the driver for it. On Android a program of the maker's does these calls
//! and then reports "ready"; they were read from that program and from the kernel's own log on the reference
//! phone (the kernel side, `drivers/misc/mediatek/connectivity/common/common_detect`, is open). A phone with a
//! separate combo chip (one that must be powered and found first) is not done here: [`start`] says so and the
//! maker's program runs as before. A kernel without the detect device has no such driver.

use std::io;
use std::os::fd::AsRawFd;

/// The kernel's detect device.
pub const DETECT: &str = "/dev/wmtdetect";
/// The property the maker's own programs keep the chip in, and the one that says the driver is up.
pub const CHIP_PROPERTY: &str = "persist.vendor.connsys.chipid";
pub const READY_PROPERTY: (&str, &str) = ("vendor.connsys.driver.ready", "yes");

// The detect device's calls: _IOR('w', n, int), and _IOW('w', 1, int) for the chip to use.
const SET_CHIP: u64 = 0x4004_7701;
const CHIP_IN_PROCESSOR: u64 = 0x8004_7703;
const START_DRIVER: u64 = 0x8004_7704;
const CLEAN_UP_DETECT: u64 = 0x8004_7705;

/// Starts the driver for the chip the processor carries; the chip's number as the kernel names it.
/// None: this kernel has no detect device, or names no chip in the processor (a separate combo chip).
pub fn start() -> Option<io::Result<u32>> {
    let dev = std::fs::OpenOptions::new().read(true).write(true).open(DETECT).ok()?;
    let call = |req: u64, arg: u64| lsys::ioctl_value(dev.as_raw_fd(), req, arg);
    let chip = match call(CHIP_IN_PROCESSOR, 0) {
        Ok(c) => u32::try_from(c).ok().filter(|c| (1..=0xffff).contains(c))?,
        Err(_) => return None,
    };
    let arg = u64::from(chip);
    Some(
        call(SET_CHIP, arg)
            .and_then(|_| call(CLEAN_UP_DETECT, arg))
            .and_then(|_| call(START_DRIVER, arg))
            .map(|_| chip),
    )
}

/// The chip's number as the maker's programs read it from the property.
pub fn chip_value(chip: u32) -> String {
    format!("0x{chip:04x}")
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_chip_is_written_as_the_makers_programs_read_it() {
        assert_eq!(super::chip_value(0x6765), "0x6765");
        assert_eq!(super::chip_value(0x279), "0x0279");
    }
}
