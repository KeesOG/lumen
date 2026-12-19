//! AIDL composer3 (`android.hardware.graphics.composer3`, Android 13+ vendors), on `/dev/binder`: asked for when
//! the manager declares it. A [`Batch`] becomes one `DisplayCommand` (its layers' `LayerCommand`s, the display's
//! flags), sent in one `executeCommands`; the `CommandResultPayload`s come back as the same [`Reply`]s the HIDL
//! stream gives. Fields are written in the frozen version 1 layout: newer services read older parcelables (the
//! size says where they end), so version 1 is enough for what Lumen asks.
use crate::client::{Backend, Mode, Output, hotplug, refreshed, text, vsynced};
use crate::commands::{Batch, Cmd, Reply};
use binder::aidl::{self, Level, ServiceManager, Wire};
use binder::hidl::{Handle, Native};
use binder::parcel::{BadParcel, Object as Obj};
use binder::{Caller, Object, Parcel, Reader, Remote};
use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

const COMPOSER: &str = "android.hardware.graphics.composer3.IComposer";
const CLIENT: &str = "android.hardware.graphics.composer3.IComposerClient";
const CALLBACK: &str = "android.hardware.graphics.composer3.IComposerCallback";

/// `IComposer::createClient`.
const CREATE_CLIENT: u32 = 1;
/// `IComposerClient` methods (declaration order of version 1, from 1).
mod method {
    pub const CREATE_LAYER: u32 = 1;
    pub const EXECUTE_COMMANDS: u32 = 5;
    pub const GET_ACTIVE_CONFIG: u32 = 6;
    pub const GET_DISPLAY_ATTRIBUTE: u32 = 9;
    pub const REGISTER_CALLBACK: u32 = 27;
    pub const SET_CLIENT_TARGET_SLOT_COUNT: u32 = 34;
    pub const SET_POWER_MODE: u32 = 38;
    pub const SET_VSYNC_ENABLED: u32 = 40;
}
/// `IComposerCallback` methods.
mod callback {
    pub const HOTPLUG: u32 = 1;
    pub const REFRESH: u32 = 2;
    pub const VSYNC: u32 = 4;
    /// Version 3: `onHotplugEvent(long display, DisplayHotplugEvent event)`, CONNECTED = 0.
    pub const HOTPLUG_EVENT: u32 = 8;
    pub const LAST: u32 = 9;
}
/// The callback version we implement (the composer calls only what it has).
const CALLBACK_VERSION: i32 = 1;
/// `DisplayAttribute`, `PowerMode`.
mod attribute {
    pub const WIDTH: i32 = 1;
    pub const HEIGHT: i32 = 2;
    pub const VSYNC_PERIOD: i32 = 3;
    pub const DPI_X: i32 = 4;
    pub const DPI_Y: i32 = 5;
}
const POWER_OFF: i32 = 0;
const POWER_ON: i32 = 2;
/// `CommandResultPayload` members.
mod result {
    pub const ERROR: i32 = 0;
    pub const CHANGED_COMPOSITION_TYPES: i32 = 1;
    pub const PRESENT_FENCE: i32 = 3;
    pub const RELEASE_FENCES: i32 = 4;
    pub const PRESENT_OR_VALIDATE: i32 = 5;
}

/// A client of composer3.
pub(crate) struct Aidl {
    sm: ServiceManager,
    client: Remote,
}

impl Aidl {
    /// The client, if the vendor declares composer3 (`None`: it does not, or `/dev/binder` has no manager).
    pub(crate) fn open() -> Result<Option<Aidl>, String> {
        let Ok(sm) = ServiceManager::for_device("/dev/binder", &vendorrc::prop) else { return Ok(None) };
        let name = format!("{COMPOSER}/default");
        if !sm.is_declared(&name).unwrap_or(false) {
            return Ok(None);
        }
        let (service, _) = sm
            .wait_for(&name, Duration::from_secs(5))
            .map_err(text)?
            .ok_or(format!("composer: {name}: declared, not running after 5 s"))?;
        let r = service.call(CREATE_CLIENT, &Parcel::aidl(sm.wire, COMPOSER), false).map_err(text)?.expect("two-way");
        let mut d = r.reader();
        d.aidl_status().map_err(|e| format!("composer: createClient: {e}"))?;
        let client = match d.aidl_binder(sm.wire).map_err(text)?.0 {
            Obj::Handle(h) => sm.binder.remote(h),
            o => return Err(format!("composer: createClient gave {o:?}")),
        };
        drop(r);
        sm.serve();
        let cb = sm.binder.add(Arc::new(Callback(sm.wire)));
        let a = Aidl { sm, client };
        let mut p = a.request();
        // Called by vendor code: marked as stable as the interface (VINTF).
        p.aidl_local(a.sm.wire, cb, Level::Vintf);
        a.ask(method::REGISTER_CALLBACK, &p, |_| Ok(()))?;
        Ok(Some(a))
    }

    fn request(&self) -> Parcel {
        Parcel::aidl(self.sm.wire, CLIENT)
    }

    fn ask<T>(
        &self,
        code: u32,
        p: &Parcel,
        read: impl FnOnce(&mut Reader) -> Result<T, BadParcel>,
    ) -> Result<T, String> {
        let r =
            self.client.call(code, p, false).map_err(|e| format!("composer: method {code}: {e}"))?.expect("two-way");
        let mut d = r.reader();
        d.aidl_status().map_err(|e| format!("composer: method {code}: {e}"))?;
        read(&mut d).map_err(text)
    }

    /// A display call with int arguments and no result.
    fn on_display(&self, display: u64, code: u32, args: &[i32]) -> Result<(), String> {
        let mut p = self.request();
        p.i64(display as i64);
        args.iter().for_each(|&a| p.i32(a));
        self.ask(code, &p, |_| Ok(()))
    }
}

impl Backend for Aidl {
    fn interface(&self) -> &'static str {
        COMPOSER
    }

    fn mode(&self, display: u64) -> Result<Mode, String> {
        let mut p = self.request();
        p.i64(display as i64);
        let config = self.ask(method::GET_ACTIVE_CONFIG, &p, |r| r.i32())?;
        let get = |a: i32| {
            let mut p = self.request();
            p.i64(display as i64);
            p.i32(config);
            p.i32(a);
            self.ask(method::GET_DISPLAY_ATTRIBUTE, &p, |r| r.i32())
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
        self.on_display(display, method::SET_VSYNC_ENABLED, &[on as i32])
    }

    fn set_client_target_slots(&self, display: u64, n: u32) -> Result<(), String> {
        self.on_display(display, method::SET_CLIENT_TARGET_SLOT_COUNT, &[n as i32])
    }

    fn create_layer(&self, display: u64, buffer_slots: u32) -> Result<u64, String> {
        let mut p = self.request();
        p.i64(display as i64);
        p.i32(buffer_slots as i32);
        self.ask(method::CREATE_LAYER, &p, |r| Ok(r.i64()? as u64))
    }

    fn execute(&self, display: u64, b: &Batch) -> Result<Output, String> {
        let mut p = self.request();
        display_commands(&mut p, display, b);
        self.ask(method::EXECUTE_COMMANDS, &p, results)
    }
}

/// One layer's settings in a batch.
#[derive(Default)]
struct LayerCmd {
    layer: u64,
    buffer: Option<(u32, u32, u32)>,
    damage: Option<Vec<[i32; 4]>>,
    blend: Option<u32>,
    composition: Option<u32>,
    dataspace: Option<u32>,
    frame: Option<[i32; 4]>,
    alpha: Option<f32>,
    crop: Option<[f32; 4]>,
    transform: Option<u32>,
    visible: Option<Vec<[i32; 4]>>,
    z: Option<u32>,
}

/// Writes `in DisplayCommand[] commands`: `b` as one command on `display`.
fn display_commands(p: &mut Parcel, display: u64, b: &Batch) {
    let mut layers: Vec<LayerCmd> = vec![];
    let (mut target, mut accept, mut present, mut present_or_validate) = (None, false, false, false);
    for c in &b.cmds {
        let l = layers.last_mut();
        match (c, l) {
            (Cmd::Display(_), _) => {}
            (Cmd::Layer(id), _) => layers.push(LayerCmd { layer: *id, ..LayerCmd::default() }),
            (Cmd::ClientTarget { slot, buffer, fence, dataspace }, _) => {
                target = Some((*slot, *buffer, *fence, *dataspace))
            }
            (Cmd::Accept, _) => accept = true,
            (Cmd::Present, _) => present = true,
            (Cmd::PresentOrValidate, _) => present_or_validate = true,
            (_, None) => {}
            (Cmd::LayerBuffer { slot, buffer, fence }, Some(l)) => l.buffer = Some((*slot, *buffer, *fence)),
            (Cmd::Damage(r), Some(l)) => l.damage = Some(r.clone()),
            (Cmd::Composition(k), Some(l)) => l.composition = Some(*k),
            (Cmd::Blend(m), Some(l)) => l.blend = Some(*m),
            (Cmd::Frame(r), Some(l)) => l.frame = Some(*r),
            (Cmd::Crop(r), Some(l)) => l.crop = Some(*r),
            (Cmd::Visible(r), Some(l)) => l.visible = Some(r.clone()),
            (Cmd::Alpha(a), Some(l)) => l.alpha = Some(*a),
            (Cmd::Z(z), Some(l)) => l.z = Some(*z),
            (Cmd::Transform(t), Some(l)) => l.transform = Some(*t),
            (Cmd::Dataspace(d), Some(l)) => l.dataspace = Some(*d),
        }
    }
    p.i32(1);
    p.i32(1);
    p.aidl_parcelable(|p| {
        p.i64(display as i64);
        p.i32(layers.len() as i32);
        for l in &layers {
            p.i32(1);
            layer_command(p, b, l);
        }
        p.i32(-1); // colorTransformMatrix
        p.i32(0); // brightness
        match target {
            None => p.i32(0),
            Some((slot, buffer, fence, dataspace)) => {
                p.i32(1);
                p.aidl_parcelable(|p| {
                    p.i32(1);
                    buffer_parcelable(p, b, slot, buffer, fence);
                    p.i32(dataspace as i32);
                    p.i32(0); // damage: none given, all of it
                });
            }
        }
        p.i32(0); // virtualDisplayOutputBuffer
        p.i32(0); // expectedPresentTime
        for flag in [false, accept, present, present_or_validate] {
            p.i32(flag as i32);
        }
    });
}

/// `LayerCommand`: every setting but the layer is nullable; unset ones are null.
fn layer_command(p: &mut Parcel, b: &Batch, l: &LayerCmd) {
    fn some<T>(p: &mut Parcel, v: &Option<T>, write: impl FnOnce(&mut Parcel, &T)) {
        match v {
            None => p.i32(0),
            Some(v) => {
                p.i32(1);
                p.aidl_parcelable(|p| write(p, v));
            }
        }
    }
    let int = |p: &mut Parcel, v: &u32| p.i32(*v as i32);
    let rect = |p: &mut Parcel, r: &[i32; 4]| r.iter().for_each(|&v| p.i32(v));
    let rects = |p: &mut Parcel, v: &Option<Vec<[i32; 4]>>| match v {
        None => p.i32(-1),
        Some(v) => {
            p.i32(v.len() as i32);
            for r in v {
                p.i32(1);
                p.aidl_parcelable(|p| rect(p, r));
            }
        }
    };
    p.aidl_parcelable(|p| {
        p.i64(l.layer as i64);
        p.i32(0); // cursorPosition
        match l.buffer {
            None => p.i32(0),
            Some((slot, buffer, fence)) => {
                p.i32(1);
                buffer_parcelable(p, b, slot, buffer, fence);
            }
        }
        rects(p, &l.damage);
        some(p, &l.blend, int);
        p.i32(0); // color
        some(p, &l.composition, int);
        some(p, &l.dataspace, int);
        some(p, &l.frame, rect);
        some(p, &l.alpha, |p, a| p.f32(*a));
        p.i32(0); // sidebandStream
        some(p, &l.crop, |p, r| r.iter().for_each(|&v| p.f32(v)));
        some(p, &l.transform, int);
        rects(p, &l.visible);
        some(p, &l.z, int);
        p.i32(-1); // colorTransform
        p.i32(0); // brightness
        p.i32(-1); // perFrameMetadata
        p.i32(-1); // perFrameMetadataBlob
        p.i32(-1); // blockingRegion
    });
}

/// `Buffer { int slot; @nullable NativeHandle handle; @nullable ParcelFileDescriptor fence; }`: the handle only when
/// sent (else the slot's cached one), the fence's fd copied by the kernel.
fn buffer_parcelable(p: &mut Parcel, b: &Batch, slot: u32, buffer: u32, fence: u32) {
    p.aidl_parcelable(|p| {
        p.i32(slot as i32);
        match b.named(buffer) {
            Some(h) => {
                p.i32(1);
                p.aidl_native_handle(h);
            }
            None => p.i32(0),
        }
        match b.named(fence).and_then(|h: &Native| h.fds.first()) {
            Some(&fd) => p.aidl_fd(fd),
            None => p.i32(0),
        }
    });
}

/// Reads `CommandResultPayload[]`. Fences are kept as handles the replies name by index.
fn results(r: &mut Reader) -> Result<Output, BadParcel> {
    let n = r.i32()?;
    if n < 0 || n as usize > r.remaining() / 8 {
        return Err(BadParcel(format!("{n} command results")));
    }
    let mut handles: Vec<Option<Handle>> = vec![];
    let mut keep = |fd: Option<OwnedFd>| {
        handles.push(fd.map(|fd| Handle { fds: vec![fd], ints: vec![] }));
        handles.len() as u32 - 1
    };
    let mut replies = Vec::with_capacity(n as usize);
    for _ in 0..n {
        present(r)?;
        let tag = r.i32()?;
        // Every member is a parcelable: its marker, then itself (sized, so unknown members are skipped).
        present(r)?;
        replies.push(r.aidl_parcelable(|r| {
            Ok(match tag {
                result::ERROR => Reply::Error { at: r.i32()? as u32, code: r.i32()? },
                result::CHANGED_COMPOSITION_TYPES => {
                    r.i64()?;
                    Reply::Changed(array(r, |r| Ok((r.i64()? as u64, r.i32()? as u32)))?)
                }
                result::PRESENT_FENCE => {
                    r.i64()?;
                    Reply::PresentFence(keep(r.aidl_fd()?))
                }
                result::RELEASE_FENCES => {
                    r.i64()?;
                    Reply::ReleaseFences(array(r, |r| Ok((r.i64()? as u64, keep(r.aidl_fd()?))))?)
                }
                result::PRESENT_OR_VALIDATE => {
                    r.i64()?;
                    Reply::PresentOrValidate(r.i32()? as u32)
                }
                t => Reply::Other(t as u32),
            })
        })?);
    }
    Ok(Output { replies, handles })
}

fn present(r: &mut Reader) -> Result<(), BadParcel> {
    match r.i32()? {
        1 => Ok(()),
        m => Err(BadParcel(format!("parcelable marker {m}"))),
    }
}

/// An array of parcelables, each element's fields read by `read`.
fn array<'a, T>(
    r: &mut Reader<'a>,
    mut read: impl FnMut(&mut Reader<'a>) -> Result<T, BadParcel>,
) -> Result<Vec<T>, BadParcel> {
    let n = r.i32()?;
    if n < 0 || n as usize > r.remaining() / 8 {
        return Err(BadParcel(format!("{n} elements")));
    }
    (0..n)
        .map(|_| {
            present(r)?;
            r.aidl_parcelable(&mut read)
        })
        .collect()
}

/// Our `IComposerCallback`.
struct Callback(Wire);

impl Object for Callback {
    fn call(&self, code: u32, d: &mut Reader, reply: Option<&mut Parcel>, _: Caller) -> Result<(), i32> {
        match code {
            aidl::INTERFACE => {
                if let Some(r) = reply {
                    r.string16(Some(CALLBACK));
                }
                return Ok(());
            }
            aidl::PING => return Ok(()),
            aidl::GET_INTERFACE_VERSION => {
                if let Some(r) = reply {
                    r.i32(aidl::EX_NONE);
                    r.i32(CALLBACK_VERSION);
                }
                return Ok(());
            }
            1..=callback::LAST => {}
            _ => return Err(binder::UNKNOWN_TRANSACTION),
        }
        let bad = |_: BadParcel| binder::UNKNOWN_TRANSACTION;
        if d.aidl_token(self.0).map_err(bad)? != CALLBACK {
            return Err(binder::UNKNOWN_TRANSACTION);
        }
        let display = d.i64().map_err(bad)? as u64;
        match code {
            callback::HOTPLUG => hotplug(display, d.i32().map_err(bad)? != 0),
            callback::HOTPLUG_EVENT => hotplug(display, d.i32().map_err(bad)? == 0),
            callback::REFRESH => refreshed(),
            callback::VSYNC => vsynced(d.i64().map_err(bad)?),
            _ => {}
        }
        // The two-way ones (hotplug) want a status.
        if let Some(r) = reply {
            r.i32(aidl::EX_NONE);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::SlotBuffer;
    use std::os::fd::IntoRawFd;

    fn words(p: &Parcel) -> Vec<i32> {
        let mut r = p.reader();
        std::iter::from_fn(|| r.i32().ok()).collect()
    }

    #[test]
    fn a_frame_as_a_display_command() {
        let mut b = Batch::default();
        b.layer(7);
        b.layer_buffer(1, SlotBuffer::Cached, -1);
        b.present_or_validate();
        let mut p = Parcel::new();
        display_commands(&mut p, 5, &b);
        #[rustfmt::skip]
        let want = [
            1, 1, 160, 5, 0, // one command, present, its size, display
            1, 1, 104, 7, 0, // one layer, present, its size, layer
            0, // cursorPosition
            1, 16, 1, 0, 0, // buffer: slot 1, cached (no handle), no fence
            -1, 0, 0, 0, 0, 0, 0, 0, 0, 0, -1, 0, -1, 0, -1, -1, -1, // the rest null
            -1, 0, 0, 0, 0, // colorTransformMatrix .. expectedPresentTime
            0, 0, 0, 1, // validate, accept, present, presentOrValidate
        ];
        assert_eq!(words(&p), want);
    }

    #[test]
    fn a_client_target_and_its_fence() {
        let buf = Native { fds: vec![], ints: vec![3] };
        let mut b = Batch::default();
        b.client_target(2, SlotBuffer::Send(&buf), -1, 0);
        b.accept();
        b.present();
        let mut p = Parcel::new();
        display_commands(&mut p, 1, &b);
        let w = words(&p);
        // No layers; clientTarget present: Buffer { 2, NativeHandle { [], [3] }, null }, dataspace 0, no damage.
        assert_eq!(&w[5..8], [0, -1, 0]);
        assert_eq!(&w[8..22], [1, 48, 1, 32, 2, 1, 16, 0, 1, 3, 0, 0, 0, 0]);
        assert_eq!(&w[w.len() - 4..], [0, 1, 1, 0]);
    }

    #[test]
    fn results_become_replies() {
        let null = || std::fs::File::open("/dev/null").unwrap().into_raw_fd();
        let (present_fd, release_fd) = (null(), null());
        let mut p = Parcel::aidl_ok();
        p.i32(6);
        let mut member = |tag: i32, fields: &dyn Fn(&mut Parcel)| {
            p.i32(1);
            p.i32(tag);
            p.i32(1);
            p.aidl_parcelable(fields);
        };
        member(5, &|p| {
            p.i64(1);
            p.i32(0);
        });
        member(2, &|p| {
            p.i64(1);
            p.i32(0);
            p.i32(0);
        });
        member(1, &|p| {
            p.i64(1);
            p.i32(1);
            p.i32(1);
            p.aidl_parcelable(|p| {
                p.i64(7);
                p.i32(1);
            });
        });
        member(3, &|p| {
            p.i64(1);
            p.aidl_fd(present_fd);
        });
        member(4, &|p| {
            p.i64(1);
            p.i32(1);
            p.i32(1);
            p.aidl_parcelable(|p| {
                p.i64(7);
                p.aidl_fd(release_fd);
            });
        });
        member(0, &|p| {
            p.i32(0);
            p.i32(4);
        });
        let mut r = p.reader();
        r.aidl_status().unwrap();
        let mut out = results(&mut r).unwrap();
        assert_eq!(r.remaining(), 0);
        assert_eq!(
            out.replies,
            [
                Reply::PresentOrValidate(0),
                Reply::Other(2),
                Reply::Changed(vec![(7, 1)]),
                Reply::PresentFence(0),
                Reply::ReleaseFences(vec![(7, 1)]),
                Reply::Error { at: 0, code: 4 },
            ]
        );
        // On the host no kernel copies fds: the numbers read are the ones sent (now the output's, closed by it).
        assert_eq!((out.fence(0), out.fence(1)), (present_fd, release_fd));
        unsafe extern "C" {
            fn close(fd: i32) -> i32;
        }
        // SAFETY: taken from the output above; ours.
        unsafe {
            close(present_fd);
            close(release_fd);
        }
    }
}
