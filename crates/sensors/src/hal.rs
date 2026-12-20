//! Vendor edge (D78): the vendor's own sensor module (`sensors.<board>.so`, libhardware's `sensors.h`), loaded in
//! this process and called through its C interface, the way Android's sensor HAL 1.0 and many vendors' 2.0
//! services wrap it. Fewer maker programs (D116): no sensor service runs.
//!
//! Found the way `hw_get_module("sensors")` finds it: `sensors.<value>.so` for the first of the properties
//! `ro.hardware.sensors`, `ro.hardware`, `ro.product.board`, `ro.board.platform`, `ro.arch` that has a file in
//! /odm, /vendor, /system `lib64/hw`, else `sensors.default.so`.
//!
//! The C layout on AArch64 (LP64, `hardware.h` + `sensors.h`): `hw_module_t` 248 bytes (tag, two u16 versions, id,
//! name, author, methods, dso, 25 reserved u64); `sensors_module_t` adds get_sensors_list and set_operation_mode;
//! `hw_device_t` (tag, version, module, 12 reserved u64, close); the poll device adds activate, setDelay, poll, and
//! from device API 1.0 batch and flush; `sensor_t` 104 bytes; `sensors_event_t` 104 bytes. What the module hands
//! back (counts, the list, events) is checked before use.

use crate::{Gravity, Motion, checked};
use std::ffi::{CStr, c_char, c_int, c_void};

const TAG_MODULE: u32 = u32::from_be_bytes(*b"HWMT");
const TAG_DEVICE: u32 = u32::from_be_bytes(*b"HWDT");
/// `SENSOR_TYPE_ACCELEROMETER`.
const ACCELEROMETER: c_int = 1;
/// `SENSOR_FLAG_WAKE_UP`.
const WAKE_UP: u64 = 1;
/// Device API 1.0 and later have `batch`.
const API_1_0: u32 = 1 << 24;
/// More sensors than any phone has: a list longer than this is no list.
const MOST_SENSORS: c_int = 512;
const EVENTS: usize = 16;

#[repr(C)]
struct HwModule {
    tag: u32,
    module_api: u16,
    hal_api: u16,
    id: *const c_char,
    name: *const c_char,
    author: *const c_char,
    methods: *const Methods,
    dso: *mut c_void,
    reserved: [u64; 25],
}

#[repr(C)]
struct Methods {
    open: Option<unsafe extern "C" fn(*const HwModule, *const c_char, *mut *mut PollDevice) -> c_int>,
}

#[repr(C)]
struct SensorsModule {
    common: HwModule,
    get_sensors_list: Option<unsafe extern "C" fn(*const SensorsModule, *mut *const Sensor) -> c_int>,
}

#[repr(C)]
struct HwDevice {
    tag: u32,
    version: u32,
    module: *const HwModule,
    reserved: [u64; 12],
    close: Option<unsafe extern "C" fn(*mut HwDevice) -> c_int>,
}

#[repr(C)]
struct PollDevice {
    common: HwDevice,
    activate: Option<unsafe extern "C" fn(*mut PollDevice, c_int, c_int) -> c_int>,
    set_delay: Option<unsafe extern "C" fn(*mut PollDevice, c_int, i64) -> c_int>,
    poll: Option<unsafe extern "C" fn(*mut PollDevice, *mut Event, c_int) -> c_int>,
    // From device API 1.0 on.
    batch: Option<unsafe extern "C" fn(*mut PollDevice, c_int, c_int, i64, i64) -> c_int>,
}

#[repr(C)]
struct Sensor {
    name: *const c_char,
    vendor: *const c_char,
    version: c_int,
    handle: c_int,
    kind: c_int,
    max_range: f32,
    resolution: f32,
    power: f32,
    min_delay: i32,
    fifo_reserved: u32,
    fifo_max: u32,
    string_type: *const c_char,
    permission: *const c_char,
    max_delay: i64,
    flags: u64,
    reserved: [*mut c_void; 2],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Event {
    version: i32,
    sensor: i32,
    kind: i32,
    reserved0: i32,
    timestamp: i64,
    data: [f32; 16],
    flags: u32,
    reserved1: [u32; 3],
}

const NO_EVENT: Event =
    Event { version: 0, sensor: 0, kind: 0, reserved0: 0, timestamp: 0, data: [0.0; 16], flags: 0, reserved1: [0; 3] };

pub struct Module {
    dev: *mut PollDevice,
    handle: c_int,
    what: String,
    /// The reading period asked for (ns): asked again before each turning on.
    period: i64,
    events: [Event; EVENTS],
}

// SAFETY: the poll device is made to be driven from one thread at a time (Android's HAL wrapper polls on its own
// thread); `Module` is moved to such a thread, never shared (`&mut self` everywhere).
unsafe impl Send for Module {}

/// The module's file, as `hw_get_module` picks it: the first property value with a file, else `default`.
pub fn pick(values: &[Option<String>], exists: &dyn Fn(&str) -> bool) -> Option<String> {
    let names = values.iter().flatten().map(String::as_str).filter(|v| !v.is_empty() && !v.contains('/'));
    for v in names.chain(["default"]) {
        for dir in ["/odm/lib64/hw", "/vendor/lib64/hw", "/system/lib64/hw"] {
            let path = format!("{dir}/sensors.{v}.so");
            if exists(&path) {
                return Some(path);
            }
        }
    }
    None
}

fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: a C string the module keeps for its life (sensor names, module id), non-null.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

impl Module {
    pub fn open(rate: u32) -> Result<Module, String> {
        let area = std::fs::read("/dev/__properties__").unwrap_or_default();
        let keys = ["ro.hardware.sensors", "ro.hardware", "ro.product.board", "ro.board.platform", "ro.arch"];
        let values: Vec<Option<String>> = keys.iter().map(|k| props::get(&area, k)).collect();
        let path = pick(&values, &|p| std::path::Path::new(p).exists()).ok_or("no sensors.*.so")?;
        let lib = lsys::Library::open(&path)?;
        let hmi = lib.sym(c"HMI").cast::<SensorsModule>().cast_const();
        if hmi.is_null() {
            return Err(format!("{path}: no HMI"));
        }
        // SAFETY: HMI is the module's `sensors_module_t`, alive while the library is (never unloaded).
        let m = unsafe { &*hmi };
        if m.common.tag != TAG_MODULE || text(m.common.id) != "sensors" || m.common.methods.is_null() {
            return Err(format!("{path}: not a sensors module"));
        }
        let what = format!("{path} ({}, {})", text(m.common.name), text(m.common.author));
        // The device first, then the list, as Android's sensor HAL does: a module may make its list when the
        // device opens (MediaTek's does: asked before, it reads through a null pointer).
        // SAFETY: `methods` checked non-null; it points into the module.
        let open = unsafe { &*m.common.methods }.open.ok_or("no open")?;
        let mut dev: *mut PollDevice = std::ptr::null_mut();
        // SAFETY: the module's open with its module pointer, the poll device's name and a place for the device.
        let r = unsafe { open(hmi.cast(), c"poll".as_ptr(), &mut dev) };
        if r != 0 || dev.is_null() {
            return Err(format!("{what}: open gave {r}"));
        }
        // SAFETY: a device the module just opened for us.
        let d = unsafe { &*dev };
        if d.common.tag != TAG_DEVICE {
            return Err(format!("{what}: not a device"));
        }
        // Which sensor: the first accelerometer, one that does not wake the phone if there are both.
        let list_fn = m.get_sensors_list.ok_or("no get_sensors_list")?;
        let mut list: *const Sensor = std::ptr::null();
        // SAFETY: the module's own function with its own module pointer and a place for the list pointer.
        let n = unsafe { list_fn(hmi, &mut list) };
        if list.is_null() || !(1..=MOST_SENSORS).contains(&n) {
            return Err(format!("{what}: a list of {n} sensors"));
        }
        // SAFETY: the module says `list` holds `n` sensors (checked above: non-null, a sane count), kept for its life.
        let sensors = unsafe { std::slice::from_raw_parts(list, n as usize) };
        let accel = |wake: bool| sensors.iter().find(|s| s.kind == ACCELEROMETER && (s.flags & WAKE_UP != 0) == wake);
        let s = accel(false).or_else(|| accel(true)).ok_or_else(|| format!("{what}: no accelerometer"))?;
        let (handle, what) = (s.handle, format!("{what}: {} ({})", text(s.name), text(s.vendor)));

        d.activate.ok_or("no activate")?;
        d.poll.ok_or("no poll")?;
        if d.common.version >= API_1_0 {
            d.batch.ok_or("no batch")?;
        } else {
            d.set_delay.ok_or("no setDelay")?;
        }
        let period = 1_000_000_000 / i64::from(rate.max(1));
        let mut m = Module { dev, handle, what, period, events: [NO_EVENT; EVENTS] };
        m.activate(true)?;
        Ok(m)
    }
}

impl Motion for Module {
    fn name(&self) -> String {
        format!("vendor module {}", self.what)
    }
    fn next(&mut self) -> Result<Gravity, String> {
        // SAFETY: `dev` is the open device (checked at open); `poll` was there then and the table does not change.
        let poll = unsafe { &*self.dev }.poll.ok_or("no poll")?;
        loop {
            // SAFETY: room for EVENTS events, as said.
            let n = unsafe { poll(self.dev, self.events.as_mut_ptr(), EVENTS as c_int) };
            if n < 0 {
                return Err(format!("poll gave {n}"));
            }
            let got = self.events.get(..usize::try_from(n).unwrap_or(0).min(EVENTS)).unwrap_or_default();
            let last = got.iter().rev().find(|e| e.sensor == self.handle && e.kind == ACCELEROMETER);
            if let Some(g) = last.and_then(|e| checked([e.data[0], e.data[1], e.data[2]])) {
                return Ok(g);
            }
        }
    }
    fn set_active(&mut self, on: bool) -> Result<(), String> {
        self.activate(on)
    }
}

impl Module {
    /// Turns the sensor on (its rate asked first, each time, as Android's sensor service does: a module may forget
    /// it when turned off, and MediaTek's refuses to turn on without) or off.
    fn activate(&mut self, on: bool) -> Result<(), String> {
        // SAFETY: the open device (checked at open, as were the functions used here); its table does not change.
        let d = unsafe { &*self.dev };
        if on {
            let set = match (d.common.version >= API_1_0, d.batch, d.set_delay) {
                // SAFETY: the device's own function; no batching (timeout 0).
                (true, Some(batch), _) => unsafe { batch(self.dev, self.handle, 0, self.period, 0) },
                // SAFETY: the device's own function.
                (false, _, Some(delay)) => unsafe { delay(self.dev, self.handle, self.period) },
                _ => return Err(format!("{}: no way to set its rate", self.what)),
            };
            if set != 0 {
                return Err(format!("{}: its rate refused ({set})", self.what));
            }
        }
        // SAFETY: the device's own function.
        let r = d.activate.map(|f| unsafe { f(self.dev, self.handle, c_int::from(on)) });
        match r {
            Some(0) => Ok(()),
            other => Err(format!("{}: activate({on}) gave {other:?}", self.what)),
        }
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // SAFETY: the open device; turning the sensor off is all that is done (the device is never closed:
        // modules do not survive being reopened well).
        unsafe {
            if let Some(off) = (*self.dev).activate {
                off(self.dev, self.handle, 0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_c_layout_is_androids() {
        assert_eq!(std::mem::size_of::<HwModule>(), 248);
        assert_eq!(std::mem::offset_of!(SensorsModule, get_sensors_list), 248);
        assert_eq!(std::mem::size_of::<Sensor>(), 104);
        assert_eq!(std::mem::size_of::<Event>(), 104);
        assert_eq!(std::mem::offset_of!(Event, data), 24);
        assert_eq!(std::mem::offset_of!(HwDevice, close), 112);
        assert_eq!(std::mem::offset_of!(PollDevice, batch), 144);
        assert_eq!(std::mem::offset_of!(Sensor, max_delay), 72);
    }

    #[test]
    fn the_module_file_is_picked_as_libhardware_does() {
        let have = |files: &'static [&'static str]| move |p: &str| files.contains(&p);
        let v = |s: &[Option<&str>]| s.iter().map(|o| o.map(String::from)).collect::<Vec<_>>();
        let files = &["/vendor/lib64/hw/sensors.mt6765.so", "/system/lib64/hw/sensors.default.so"];
        assert_eq!(
            pick(&v(&[None, Some("mt6765"), None, Some("mt6765"), None]), &have(files)).as_deref(),
            Some("/vendor/lib64/hw/sensors.mt6765.so")
        );
        // A property with no file is skipped; a name with a slash is never a file name.
        assert_eq!(
            pick(&v(&[Some("x"), Some("../../evil"), None, None, None]), &have(files)).as_deref(),
            Some("/system/lib64/hw/sensors.default.so")
        );
        assert_eq!(pick(&v(&[None; 5]), &have(&[])), None);
    }
}
