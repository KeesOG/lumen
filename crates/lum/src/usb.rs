//! Finds Lumen phones by interface class (lumproto::USB_CLASS) and talks bulk to them (`usbhost`).

pub use usbhost::{Device, open};

pub const UDEV_RULE: &str = "# /etc/udev/rules.d/70-lumen.rules  (then: sudo udevadm control --reload; replug)
SUBSYSTEM==\"usb\", ENV{DEVTYPE}==\"usb_device\", ATTR{idVendor}==\"1d6b\", ATTR{idProduct}==\"0104\", MODE=\"0660\", TAG+=\"uaccess\"";

pub fn find() -> Vec<Device> {
    usbhost::find(lumproto::USB_CLASS)
}
