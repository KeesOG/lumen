//! Linux DRM/KMS backend (D17, AUDIT U4): any kernel with a mode-setting display driver, which is every phone on
//! Google's generic kernel (those ship no fbdev). CPU drawing into "dumb" buffers, the kernel-standard interface
//! every KMS driver offers: two buffers, shown in turn.
//!
//! Everything is read from the driver: which connector has a panel, its preferred mode, which CRTC drives it,
//! the row length of the buffer it allocates (D18).

use crate::{Display, Mode, PixelFormat};
use lsys::{Mapping, ioctl_ptr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, RawFd};

/// `_IOWR('d', nr, size)`.
const fn iowr(nr: u64, size: u64) -> u64 {
    (3 << 30) | (size << 16) | (0x64 << 8) | nr
}
const GET_RESOURCES: u64 = iowr(0xA0, 64);
const SET_CRTC: u64 = iowr(0xA2, 104);
const GET_ENCODER: u64 = iowr(0xA6, 20);
const GET_CONNECTOR: u64 = iowr(0xA7, 80);
const ADD_FB: u64 = iowr(0xAE, 28);
const CREATE_DUMB: u64 = iowr(0xB2, 32);
const MAP_DUMB: u64 = iowr(0xB3, 16);

/// `DRM_MODE_CONNECTED`.
const CONNECTED: u32 = 1;
/// `DRM_MODE_TYPE_PREFERRED`: the panel's own mode.
const PREFERRED: u32 = 1 << 3;
/// More objects of one kind than any display driver has: a count above it is a broken answer.
const MAX_OBJECTS: u32 = 64;
const MAX_MODES: u32 = 512;

/// `struct drm_mode_card_res` (64 bytes).
#[repr(C)]
#[derive(Default)]
struct Resources {
    fb_ids: u64,
    crtc_ids: u64,
    connector_ids: u64,
    encoder_ids: u64,
    count_fbs: u32,
    count_crtcs: u32,
    count_connectors: u32,
    count_encoders: u32,
    min_width: u32,
    max_width: u32,
    min_height: u32,
    max_height: u32,
}

/// `struct drm_mode_modeinfo` (68 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ModeInfo {
    clock: u32,
    hdisplay: u16,
    hsync_start: u16,
    hsync_end: u16,
    htotal: u16,
    hskew: u16,
    vdisplay: u16,
    vsync_start: u16,
    vsync_end: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    flags: u32,
    kind: u32,
    name: [u8; 32],
}

/// `struct drm_mode_get_connector` (80 bytes).
#[repr(C)]
#[derive(Default)]
struct Connector {
    encoders: u64,
    modes: u64,
    props: u64,
    prop_values: u64,
    count_modes: u32,
    count_props: u32,
    count_encoders: u32,
    encoder_id: u32,
    connector_id: u32,
    connector_type: u32,
    connector_type_id: u32,
    connection: u32,
    mm_width: u32,
    mm_height: u32,
    subpixel: u32,
    pad: u32,
}

/// `struct drm_mode_get_encoder` (20 bytes).
#[repr(C)]
#[derive(Default)]
struct Encoder {
    encoder_id: u32,
    encoder_type: u32,
    crtc_id: u32,
    possible_crtcs: u32,
    possible_clones: u32,
}

/// `struct drm_mode_crtc` (104 bytes).
#[repr(C)]
struct Crtc {
    connectors: u64,
    count_connectors: u32,
    crtc_id: u32,
    fb_id: u32,
    x: u32,
    y: u32,
    gamma_size: u32,
    mode_valid: u32,
    mode: ModeInfo,
}

/// `struct drm_mode_create_dumb` (32 bytes).
#[repr(C)]
#[derive(Default)]
struct CreateDumb {
    height: u32,
    width: u32,
    bpp: u32,
    flags: u32,
    handle: u32,
    pitch: u32,
    size: u64,
}

/// `struct drm_mode_map_dumb` (16 bytes).
#[repr(C)]
#[derive(Default)]
struct MapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

/// `struct drm_mode_fb_cmd` (28 bytes).
#[repr(C)]
#[derive(Default)]
struct FbCmd {
    fb_id: u32,
    width: u32,
    height: u32,
    pitch: u32,
    bpp: u32,
    depth: u32,
    handle: u32,
}

const _: () = {
    assert!(size_of::<Resources>() == 64 && size_of::<ModeInfo>() == 68 && size_of::<Connector>() == 80);
    assert!(size_of::<Encoder>() == 20 && size_of::<Crtc>() == 104 && size_of::<CreateDumb>() == 32);
    assert!(size_of::<MapDumb>() == 16 && size_of::<FbCmd>() == 28);
};

fn call<T>(fd: RawFd, request: u64, arg: &mut T, what: &str) -> io::Result<()> {
    // SAFETY: every request here takes a pointer to its own struct, whose size is part of the request number
    // (checked above); pointers inside point at vectors that outlive the call and hold the count stated.
    unsafe { ioctl_ptr(fd, request, arg) }.map(|_| ()).map_err(|e| io::Error::new(e.kind(), format!("{what}: {e}")))
}

/// A panel and how to drive it, as the driver reports it.
struct Target {
    connector: u32,
    crtc: u32,
    mode: ModeInfo,
    mm_width: u32,
}

/// Which of `modes` to show: the panel's own (preferred) mode, else the driver's first.
fn pick_mode(modes: &[ModeInfo]) -> Option<ModeInfo> {
    let usable = |m: &&ModeInfo| m.hdisplay > 0 && m.vdisplay > 0;
    modes.iter().filter(usable).find(|m| m.kind & PREFERRED != 0).or_else(|| modes.iter().find(usable)).copied()
}

/// The CRTC for an encoder: the one it is on, else the first of `crtcs` it says it can use (a bit per index).
fn pick_crtc(current: u32, possible: u32, crtcs: &[u32]) -> Option<u32> {
    if current != 0 && crtcs.contains(&current) {
        return Some(current);
    }
    crtcs.iter().enumerate().find(|(i, _)| *i < 32 && possible & (1 << i) != 0).map(|(_, id)| *id)
}

fn ids(count: u32, what: &str) -> io::Result<Vec<u32>> {
    if count > MAX_OBJECTS {
        return Err(io::Error::other(format!("the driver states {count} {what}")));
    }
    Ok(vec![0u32; count as usize])
}

/// Finds the first connected panel with a mode and a CRTC that can drive it.
fn target(fd: RawFd) -> io::Result<Target> {
    let mut counts = Resources::default();
    call(fd, GET_RESOURCES, &mut counts, "resources")?;
    let (mut crtcs, mut connectors) = (ids(counts.count_crtcs, "CRTCs")?, ids(counts.count_connectors, "connectors")?);
    let mut res = Resources {
        crtc_ids: crtcs.as_mut_ptr() as u64,
        connector_ids: connectors.as_mut_ptr() as u64,
        count_crtcs: counts.count_crtcs,
        count_connectors: counts.count_connectors,
        ..Default::default()
    };
    call(fd, GET_RESOURCES, &mut res, "resources")?;
    // The kernel fills at most what was offered; fewer now means fewer exist.
    crtcs.truncate(res.count_crtcs as usize);
    connectors.truncate(res.count_connectors as usize);
    let mut why = Vec::new();
    for id in connectors {
        let mut probe = Connector { connector_id: id, ..Default::default() };
        if call(fd, GET_CONNECTOR, &mut probe, "connector").is_err() || probe.connection != CONNECTED {
            why.push(format!("connector {id}: nothing connected"));
            continue;
        }
        if probe.count_modes == 0 || probe.count_modes > MAX_MODES || probe.count_encoders > MAX_OBJECTS {
            why.push(format!("connector {id}: {} modes", probe.count_modes));
            continue;
        }
        let mut modes = vec![ModeInfo::default(); probe.count_modes as usize];
        let mut encoders = vec![0u32; probe.count_encoders as usize];
        let mut c = Connector {
            connector_id: id,
            modes: modes.as_mut_ptr() as u64,
            count_modes: probe.count_modes,
            encoders: encoders.as_mut_ptr() as u64,
            count_encoders: probe.count_encoders,
            ..Default::default()
        };
        if call(fd, GET_CONNECTOR, &mut c, "connector").is_err() {
            continue;
        }
        modes.truncate(c.count_modes as usize);
        encoders.truncate(c.count_encoders as usize);
        let Some(mode) = pick_mode(&modes) else { continue };
        // The encoder in use first, then the others the connector can take.
        let crtc = std::iter::once(c.encoder_id).chain(encoders).filter(|e| *e != 0).find_map(|e| {
            let mut enc = Encoder { encoder_id: e, ..Default::default() };
            call(fd, GET_ENCODER, &mut enc, "encoder").ok()?;
            pick_crtc(enc.crtc_id, enc.possible_crtcs, &crtcs)
        });
        match crtc {
            Some(crtc) => return Ok(Target { connector: id, crtc, mode, mm_width: c.mm_width }),
            None => why.push(format!("connector {id}: no CRTC can drive it")),
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, format!("no panel ({})", why.join("; "))))
}

struct Buffer {
    fb: u32,
    map: Mapping,
}

pub struct Kms {
    file: File,
    target: Target,
    mode: Mode,
    buffers: [Buffer; 2],
    /// The buffer on screen; the other is the back buffer.
    shown: usize,
    name: String,
}

/// The cards the kernel has (`/dev/dri/card0`, …), in order.
fn cards() -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir("/dev/dri")
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str().filter(|n| n.starts_with("card")).map(|n| format!("/dev/dri/{n}")))
        .collect();
    found.sort();
    found
}

/// Opens the first card that has a connected panel.
fn open_card() -> io::Result<(File, String, Target)> {
    let mut errs = Vec::new();
    for path in cards() {
        match OpenOptions::new().read(true).write(true).open(&path) {
            Ok(file) => match target(file.as_raw_fd()) {
                Ok(t) => return Ok((file, path, t)),
                Err(e) => errs.push(format!("{path}: {e}")),
            },
            Err(e) => errs.push(format!("{path}: {e}")),
        }
    }
    let why = if errs.is_empty() { "no /dev/dri/card*".to_string() } else { errs.join("; ") };
    Err(io::Error::new(io::ErrorKind::NotFound, why))
}

impl Kms {
    pub fn open() -> io::Result<Self> {
        let (file, path, target) = open_card()?;
        let fd = file.as_raw_fd();
        let (width, height) = (u32::from(target.mode.hdisplay), u32::from(target.mode.vdisplay));
        let mut stride = 0usize;
        let mut buffer = || -> io::Result<Buffer> {
            let mut dumb = CreateDumb { width, height, bpp: 32, ..Default::default() };
            call(fd, CREATE_DUMB, &mut dumb, "dumb buffer")?;
            // The driver chooses the row length and the size; both must hold the mode.
            let rows = (dumb.pitch as u64).checked_mul(u64::from(height));
            if dumb.pitch < width.saturating_mul(4)
                || rows.is_none_or(|r| r > dumb.size)
                || (stride != 0 && stride != dumb.pitch as usize)
            {
                return Err(io::Error::other(format!(
                    "dumb buffer of pitch {} and {} bytes for {width}x{height}",
                    dumb.pitch, dumb.size
                )));
            }
            stride = dumb.pitch as usize;
            // XRGB8888: 32 bits a pixel, 24 of colour.
            let mut fb = FbCmd {
                width,
                height,
                pitch: dumb.pitch,
                bpp: 32,
                depth: 24,
                handle: dumb.handle,
                ..Default::default()
            };
            call(fd, ADD_FB, &mut fb, "framebuffer")?;
            let mut map = MapDumb { handle: dumb.handle, ..Default::default() };
            call(fd, MAP_DUMB, &mut map, "map")?;
            let len = usize::try_from(dumb.size).map_err(|_| io::Error::other("buffer size"))?;
            Ok(Buffer { fb: fb.fb_id, map: Mapping::shared_at(fd, map.offset, len)? })
        };
        let buffers = [buffer()?, buffer()?];
        // In memory a little-endian XRGB8888 pixel is B, G, R, unused.
        let format = PixelFormat { r: 16, g: 8, b: 0, a: None };
        let mode = Mode { width, height, stride, format, buffers: 2 };
        let mut d = Self { file, target, mode, buffers, shown: 1, name: format!("kms {path} {width}x{height}") };
        // The first buffer goes on screen at once (black), which also takes the display for this process.
        d.present()?;
        Ok(d)
    }

    fn show(&mut self, index: usize) -> io::Result<()> {
        let Some(buffer) = self.buffers.get(index) else { return Err(io::Error::other("no such buffer")) };
        let mut connector = self.target.connector;
        let mut crtc = Crtc {
            connectors: (&raw mut connector) as u64,
            count_connectors: 1,
            crtc_id: self.target.crtc,
            fb_id: buffer.fb,
            x: 0,
            y: 0,
            gamma_size: 0,
            mode_valid: 1,
            mode: self.target.mode,
        };
        call(self.file.as_raw_fd(), SET_CRTC, &mut crtc, "set mode")?;
        self.shown = index;
        Ok(())
    }
}

impl Display for Kms {
    fn name(&self) -> &str {
        &self.name
    }
    fn mode(&self) -> Mode {
        self.mode
    }
    fn back(&mut self) -> &mut [u8] {
        let back = 1usize.saturating_sub(self.shown);
        let len = self.mode.stride.saturating_mul(self.mode.height as usize);
        match self.buffers.get_mut(back) {
            Some(b) => {
                let all = b.map.as_mut_slice();
                let len = len.min(all.len());
                all.get_mut(..len).unwrap_or(&mut [])
            }
            None => &mut [],
        }
    }
    fn present(&mut self) -> io::Result<()> {
        self.show(1usize.saturating_sub(self.shown))
    }
    fn dpi(&self) -> Option<f32> {
        (self.target.mm_width > 0).then(|| self.mode.width as f32 * 25.4 / self.target.mm_width as f32)
    }
}

/// The panel's size in pixels, without drawing.
pub fn size() -> io::Result<(u32, u32)> {
    let (_, _, t) = open_card()?;
    Ok((u32::from(t.mode.hdisplay), u32::from(t.mode.vdisplay)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: u16, h: u16, kind: u32) -> ModeInfo {
        ModeInfo { hdisplay: w, vdisplay: h, kind, ..Default::default() }
    }

    #[test]
    fn request_numbers_are_the_kernels() {
        // include/uapi/drm/drm.h
        assert_eq!(GET_RESOURCES, 0xC040_64A0);
        assert_eq!(SET_CRTC, 0xC068_64A2);
        assert_eq!(GET_ENCODER, 0xC014_64A6);
        assert_eq!(GET_CONNECTOR, 0xC050_64A7);
        assert_eq!(ADD_FB, 0xC01C_64AE);
        assert_eq!(CREATE_DUMB, 0xC020_64B2);
        assert_eq!(MAP_DUMB, 0xC010_64B3);
    }

    #[test]
    fn the_panels_own_mode_wins() {
        let modes = [mode(640, 480, 0), mode(1080, 2400, PREFERRED), mode(720, 1600, 0)];
        assert_eq!(pick_mode(&modes).map(|m| (m.hdisplay, m.vdisplay)), Some((1080, 2400)));
        assert_eq!(pick_mode(&modes[..1]).map(|m| m.hdisplay), Some(640));
        // A mode without a size is no mode.
        assert!(pick_mode(&[mode(0, 480, PREFERRED)]).is_none());
        assert!(pick_mode(&[]).is_none());
    }

    #[test]
    fn a_crtc_the_encoder_can_use() {
        let crtcs = [31, 44, 57];
        assert_eq!(pick_crtc(44, 0, &crtcs), Some(44));
        // Not on one yet: the first its mask allows.
        assert_eq!(pick_crtc(0, 0b110, &crtcs), Some(44));
        // One it names that does not exist, and a mask that allows none.
        assert_eq!(pick_crtc(99, 0b100, &crtcs), Some(57));
        assert_eq!(pick_crtc(0, 0, &crtcs), None);
        assert_eq!(pick_crtc(0, 1 << 5, &crtcs), None);
    }
}
