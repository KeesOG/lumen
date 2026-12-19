//! A client of the vendor's composer service: the calls SurfaceFlinger makes, over Lumen's binder. Which service
//! is read from the vendor's manifests: AIDL composer3 when `/dev/binder`'s manager declares it (crate::composer3),
//! else HIDL composer 2.x (here). Both run the same [`Batch`]es (one binder call each) behind [`Backend`].
//!
//! HIDL: commands go through a shared-memory queue ([`binder::fmq`]) as words.
use crate::commands::{Batch, Reply, replies};
use binder::fmq::Queue;
use binder::hidl::{self, Handle, ServiceManager};
use binder::parcel::{BadParcel, Object as Obj};
use binder::{Caller, Object, Parcel, Reader, Remote};
use std::os::fd::IntoRawFd;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::Duration;

/// Every 2.x composer serves its 2.1 methods, asked with the 2.1 descriptors.
const COMPOSER: &str = "android.hardware.graphics.composer@2.1::IComposer";
const CLIENT: &str = "android.hardware.graphics.composer@2.1::IComposerClient";
const CALLBACK: &str = "android.hardware.graphics.composer@2.1::IComposerCallback";

const CREATE_CLIENT: u32 = 3;
mod method {
    pub const REGISTER_CALLBACK: u32 = 1;
    pub const CREATE_LAYER: u32 = 5;
    pub const GET_ACTIVE_CONFIG: u32 = 7;
    pub const GET_DISPLAY_ATTRIBUTE: u32 = 10;
    pub const SET_CLIENT_TARGET_SLOT_COUNT: u32 = 16;
    pub const SET_POWER_MODE: u32 = 19;
    pub const SET_VSYNC_ENABLED: u32 = 20;
    pub const SET_INPUT_COMMAND_QUEUE: u32 = 21;
    pub const GET_OUTPUT_COMMAND_QUEUE: u32 = 22;
    pub const EXECUTE_COMMANDS: u32 = 23;
}
mod callback {
    pub const HOTPLUG: u32 = 1;
    pub const REFRESH: u32 = 2;
    pub const VSYNC: u32 = 3;
}
/// `IComposerClient::Attribute`.
mod attribute {
    pub const WIDTH: i32 = 1;
    pub const HEIGHT: i32 = 2;
    pub const VSYNC_PERIOD: i32 = 3;
    pub const DPI_X: i32 = 4;
    pub const DPI_Y: i32 = 5;
}
const POWER_OFF: u32 = 0;
const POWER_ON: u32 = 2;
const VSYNC_ON: u32 = 1;
const VSYNC_OFF: u32 = 2;
/// Bytes of command queue (grown never: a frame's batch is under 100 words).
const QUEUE: u64 = 16 * 1024;

/// What the composer told through its callbacks.
struct Events {
    /// The first connected display (the built-in one).
    display: Mutex<Option<u64>>,
    plugged: Condvar,
    vsyncs: AtomicU64,
    last_vsync: AtomicI64,
    refreshes: AtomicU64,
}

static EVENTS: Events = Events {
    display: Mutex::new(None),
    plugged: Condvar::new(),
    vsyncs: AtomicU64::new(0),
    last_vsync: AtomicI64::new(0),
    refreshes: AtomicU64::new(0),
};

/// A display came or went (the first one to come is the built-in one).
pub(crate) fn hotplug(display: u64, connected: bool) {
    let mut g = EVENTS.display.lock().unwrap_or_else(|p| p.into_inner());
    if connected && g.is_none() {
        *g = Some(display);
        EVENTS.plugged.notify_all();
    }
}

pub(crate) fn refreshed() {
    EVENTS.refreshes.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn vsynced(at_ns: i64) {
    EVENTS.last_vsync.store(at_ns, Ordering::Relaxed);
    EVENTS.vsyncs.fetch_add(1, Ordering::Relaxed);
}

/// The built-in display, as the composer reports it once a callback is registered.
fn built_in() -> Result<u64, String> {
    let g = EVENTS.display.lock().unwrap_or_else(|p| p.into_inner());
    let (g, _) = EVENTS
        .plugged
        .wait_timeout_while(g, Duration::from_secs(2), |d| d.is_none())
        .unwrap_or_else(|p| p.into_inner());
    (*g).ok_or_else(|| "composer: no display reported within 2 s".into())
}

/// Vsyncs seen and the last one's time (CLOCK_MONOTONIC ns), while vsync callbacks are on.
pub fn vsync() -> (u64, i64) {
    (EVENTS.vsyncs.load(Ordering::Relaxed), EVENTS.last_vsync.load(Ordering::Relaxed))
}

/// Our `IComposerCallback`.
struct Callback;

impl Object for Callback {
    fn call(&self, code: u32, d: &mut Reader, reply: Option<&mut Parcel>, _: Caller) -> Result<(), i32> {
        let bad = |_: BadParcel| hidl::EX_ILLEGAL_ARGUMENT;
        match code {
            callback::HOTPLUG | callback::REFRESH | callback::VSYNC => {
                d.hidl_check(&[CALLBACK]).map_err(bad)?;
                let display = d.u64().map_err(bad)?;
                match code {
                    callback::HOTPLUG => hotplug(display, d.i32().map_err(bad)? == 1),
                    callback::REFRESH => refreshed(),
                    _ => vsynced(d.i64().map_err(bad)?),
                }
            }
            hidl::INTERFACE_CHAIN => {
                if let Some(r) = reply {
                    r.i32(hidl::EX_NONE);
                    r.hidl_strings(&[CALLBACK, hidl::BASE]);
                }
                return Ok(());
            }
            hidl::PING => {}
            _ => return Err(binder::UNKNOWN_TRANSACTION),
        }
        if let Some(r) = reply {
            r.i32(hidl::EX_NONE);
        }
        Ok(())
    }
}

/// The display's active mode.
#[derive(Debug, Clone, Copy)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub vsync_ns: i32,
    pub dpi_x: f32,
    pub dpi_y: f32,
}

/// A batch's result: the composer's replies and the handles they name (fds ours until taken).
pub struct Output {
    pub replies: Vec<Reply>,
    pub(crate) handles: Vec<Option<Handle>>,
}

impl Output {
    /// The fence at handle `index` as an fd we own (-1: none).
    pub fn fence(&mut self, index: u32) -> i32 {
        let h = self.handles.get_mut(index as usize).and_then(Option::take);
        h.and_then(|h| h.fds.into_iter().next()).map_or(-1, IntoRawFd::into_raw_fd)
    }
}

/// One generation of the composer HAL, on one display.
pub(crate) trait Backend: Send + Sync {
    /// The service's interface, for logs.
    fn interface(&self) -> &'static str;
    fn mode(&self, display: u64) -> Result<Mode, String>;
    fn set_power(&self, display: u64, on: bool) -> Result<(), String>;
    fn set_vsync(&self, display: u64, on: bool) -> Result<(), String>;
    fn set_client_target_slots(&self, display: u64, n: u32) -> Result<(), String>;
    fn create_layer(&self, display: u64, buffer_slots: u32) -> Result<u64, String>;
    fn execute(&self, display: u64, b: &Batch) -> Result<Output, String>;
}

/// A client of the composer, on the built-in display.
pub struct Composer {
    hal: Box<dyn Backend>,
    pub display: u64,
}

pub(crate) fn text(e: impl std::fmt::Display) -> String {
    format!("composer: {e}")
}

impl Composer {
    /// Find the service the vendor declares (init starts it on demand), make a client, take its callbacks, learn
    /// the display.
    pub fn open() -> Result<Composer, String> {
        let hal: Box<dyn Backend> = match crate::composer3::Aidl::open()? {
            Some(a) => Box::new(a),
            None => Box::new(Hidl::open()?),
        };
        Ok(Composer { hal, display: built_in()? })
    }

    pub fn interface(&self) -> &'static str {
        self.hal.interface()
    }

    pub fn mode(&self) -> Result<Mode, String> {
        self.hal.mode(self.display)
    }

    pub fn set_power(&self, on: bool) -> Result<(), String> {
        self.hal.set_power(self.display, on)
    }

    pub fn set_vsync(&self, on: bool) -> Result<(), String> {
        self.hal.set_vsync(self.display, on)
    }

    pub fn set_client_target_slots(&self, n: u32) -> Result<(), String> {
        self.hal.set_client_target_slots(self.display, n)
    }

    pub fn create_layer(&self, buffer_slots: u32) -> Result<u64, String> {
        self.hal.create_layer(self.display, buffer_slots)
    }

    /// Run `b` on this display. Errors the composer reports per command are logged and returned among the replies.
    pub fn execute(&self, b: &Batch) -> Result<Output, String> {
        let out = self.hal.execute(self.display, b)?;
        for r in &out.replies {
            if let Reply::Error { at, code } = r {
                eprintln!("composer: command {at}: error {code}");
            }
        }
        Ok(out)
    }
}

struct Queues {
    input: Queue,
    /// The composer's; asked for once it has written to one.
    output: Option<Queue>,
}

/// HIDL composer 2.x.
struct Hidl {
    _sm: ServiceManager,
    client: Remote,
    queues: Mutex<Queues>,
}

impl Hidl {
    fn open() -> Result<Hidl, String> {
        let sm = ServiceManager::open().map_err(text)?;
        let service = sm
            .wait_for(COMPOSER, "default", Duration::from_secs(5))
            .map_err(text)?
            .ok_or(format!("{COMPOSER}/default: not running after 5 s"))?;
        let client = {
            let r = service.call(CREATE_CLIENT, &Parcel::hidl(COMPOSER), false).map_err(text)?.expect("two-way");
            let mut p = r.reader();
            p.hidl_status().map_err(text)?;
            match p.i32().map_err(text)? {
                0 => {}
                e => return Err(format!("composer: createClient: error {e}")),
            }
            match p.binder().map_err(text)? {
                Obj::Handle(h) => sm.binder.remote(h),
                o => return Err(format!("composer: createClient gave {o:?}")),
            }
        };
        sm.serve();
        let cb = sm.binder.add(std::sync::Arc::new(Callback));
        let input = Queue::create("lumen-composer-commands", QUEUE, 4).map_err(text)?;
        let h = Hidl { _sm: sm, client, queues: Mutex::new(Queues { input, output: None }) };
        let mut p = Parcel::hidl(CLIENT);
        p.local(cb);
        h.ask(method::REGISTER_CALLBACK, &p, false, |_| Ok(()))?;
        let mut p = Parcel::hidl(CLIENT);
        p.fmq(h.queues.lock().unwrap_or_else(|p| p.into_inner()).input.descriptor.as_ref().expect("ours"));
        h.ask(method::SET_INPUT_COMMAND_QUEUE, &p, true, |_| Ok(()))?;
        Ok(h)
    }

    /// One call on the client. `hal_error`: the reply's first value is the HAL's `Error`.
    fn ask<T>(
        &self,
        code: u32,
        p: &Parcel,
        hal_error: bool,
        read: impl FnOnce(&mut Reader) -> Result<T, BadParcel>,
    ) -> Result<T, String> {
        let r =
            self.client.call(code, p, false).map_err(|e| format!("composer: method {code}: {e}"))?.expect("two-way");
        let mut d = r.reader();
        d.hidl_status().map_err(text)?;
        if hal_error {
            match d.i32().map_err(text)? {
                0 => {}
                e => return Err(format!("composer: method {code}: error {e}")),
            }
        }
        read(&mut d).map_err(text)
    }

    /// A display call with u32 arguments and no result.
    fn on_display(&self, display: u64, code: u32, args: &[u32]) -> Result<(), String> {
        let mut p = Parcel::hidl(CLIENT);
        p.u64(display);
        args.iter().for_each(|&a| p.u32(a));
        self.ask(code, &p, true, |_| Ok(()))
    }
}

impl Backend for Hidl {
    fn interface(&self) -> &'static str {
        COMPOSER
    }

    fn mode(&self, display: u64) -> Result<Mode, String> {
        let mut p = Parcel::hidl(CLIENT);
        p.u64(display);
        let config = self.ask(method::GET_ACTIVE_CONFIG, &p, true, |r| r.u32())?;
        let get = |a: i32| {
            let mut p = Parcel::hidl(CLIENT);
            p.u64(display);
            p.u32(config);
            p.i32(a);
            self.ask(method::GET_DISPLAY_ATTRIBUTE, &p, true, |r| r.i32())
        };
        Ok(Mode {
            width: get(attribute::WIDTH)? as u32,
            height: get(attribute::HEIGHT)? as u32,
            vsync_ns: get(attribute::VSYNC_PERIOD)?,
            // Dots per 1000 inches.
            dpi_x: get(attribute::DPI_X)? as f32 / 1000.0,
            dpi_y: get(attribute::DPI_Y)? as f32 / 1000.0,
        })
    }

    fn set_power(&self, display: u64, on: bool) -> Result<(), String> {
        self.on_display(display, method::SET_POWER_MODE, &[if on { POWER_ON } else { POWER_OFF }])
    }

    fn set_vsync(&self, display: u64, on: bool) -> Result<(), String> {
        self.on_display(display, method::SET_VSYNC_ENABLED, &[if on { VSYNC_ON } else { VSYNC_OFF }])
    }

    fn set_client_target_slots(&self, display: u64, n: u32) -> Result<(), String> {
        self.on_display(display, method::SET_CLIENT_TARGET_SLOT_COUNT, &[n])
    }

    fn create_layer(&self, display: u64, buffer_slots: u32) -> Result<u64, String> {
        let mut p = Parcel::hidl(CLIENT);
        p.u64(display);
        p.u32(buffer_slots);
        self.ask(method::CREATE_LAYER, &p, true, |r| r.u64())
    }

    /// A SELECT_DISPLAY goes first.
    fn execute(&self, display: u64, b: &Batch) -> Result<Output, String> {
        let mut q = self.queues.lock().unwrap_or_else(|p| p.into_inner());
        let mut select = Batch::default();
        select.display(display);
        let words: Vec<u8> = select.words().iter().chain(&b.words()).flat_map(|w| w.to_le_bytes()).collect();
        if !q.input.write(&words) {
            return Err("composer: command queue full".into());
        }
        let mut p = Parcel::hidl(CLIENT);
        p.u32(words.len() as u32 / 4);
        p.hidl_handles(&b.handles.iter().map(Some).collect::<Vec<_>>());
        let (changed, n, handles) =
            self.ask(method::EXECUTE_COMMANDS, &p, true, |r| Ok((r.bool()?, r.u32()?, r.hidl_handles()?)))?;
        if changed || (q.output.is_none() && n > 0) {
            let d = self.ask(method::GET_OUTPUT_COMMAND_QUEUE, &Parcel::hidl(CLIENT), true, |r| r.fmq())?;
            q.output = Some(Queue::open(&d).map_err(text)?);
        }
        let mut bytes = vec![0u8; n as usize * 4];
        if n > 0 && !q.output.as_ref().is_some_and(|o| o.read(&mut bytes)) {
            return Err(format!("composer: {n} reply words announced, not in the queue"));
        }
        let words: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
        Ok(Output { replies: replies(&words), handles })
    }
}
