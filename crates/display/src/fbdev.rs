//! Linux fbdev backend: any kernel with a framebuffer device. Multi-buffering by panning inside the virtual
//! area, when the driver offers more than one buffer's worth of rows.

use crate::{Display, Mode, PixelFormat};
use lsys::{Mapping, ioctl_ptr};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;

const FBIOGET_VSCREENINFO: u64 = 0x4600;
const FBIOGET_FSCREENINFO: u64 = 0x4602;
const FBIOPAN_DISPLAY: u64 = 0x4606;
const FBIOBLANK: u64 = 0x4611;
const FB_BLANK_UNBLANK: u64 = 0;
const FB_BLANK_POWERDOWN: u64 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Bitfield {
    pub offset: u32,
    pub length: u32,
    pub msb_right: u32,
}

/// `struct fb_var_screeninfo` (160 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct VarInfo {
    pub xres: u32,
    pub yres: u32,
    pub xres_virtual: u32,
    pub yres_virtual: u32,
    pub xoffset: u32,
    pub yoffset: u32,
    pub bits_per_pixel: u32,
    pub grayscale: u32,
    pub red: Bitfield,
    pub green: Bitfield,
    pub blue: Bitfield,
    pub transp: Bitfield,
    pub nonstd: u32,
    pub activate: u32,
    pub height_mm: u32,
    pub width_mm: u32,
    pub accel_flags: u32,
    pub pixclock: u32,
    pub left_margin: u32,
    pub right_margin: u32,
    pub upper_margin: u32,
    pub lower_margin: u32,
    pub hsync_len: u32,
    pub vsync_len: u32,
    pub sync: u32,
    pub vmode: u32,
    pub rotate: u32,
    pub colorspace: u32,
    pub reserved: [u32; 4],
}

/// `struct fb_fix_screeninfo` (80 bytes on 64-bit).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct FixInfo {
    pub id: [u8; 16],
    pub smem_start: usize,
    pub smem_len: u32,
    pub kind: u32,
    pub type_aux: u32,
    pub visual: u32,
    pub xpanstep: u16,
    pub ypanstep: u16,
    pub ywrapstep: u16,
    pub line_length: u32,
    pub mmio_start: usize,
    pub mmio_len: u32,
    pub accel: u32,
    pub capabilities: u16,
    pub reserved: [u16; 2],
}

/// Buffer layout from what the driver reports: how many whole frames fit in the virtual area, and how many rows
/// apart they start (drivers pad each buffer, e.g. to an alignment, so this is the virtual height divided by the
/// count, not the visible height). Every buffer counted lies whole inside the memory the driver maps, whatever
/// the driver claims of its virtual area: 0 buffers when not even the visible frame fits.
pub fn layout(var: &VarInfo, fix: &FixInfo) -> (u32, u32) {
    let by_rows = (var.yres_virtual / var.yres.max(1)).max(1);
    let slot = if by_rows > 1 { var.yres_virtual / by_rows } else { var.yres };
    let (line, mem) = (u64::from(fix.line_length), u64::from(fix.smem_len));
    let frame = line * u64::from(var.yres);
    // Buffers start `slot` rows apart: the last one counted still ends inside the memory.
    let by_mem = match mem.checked_sub(frame) {
        None => 0,
        Some(rest) => 1 + rest.checked_div(line * u64::from(slot)).unwrap_or(0),
    };
    let buffers = u64::from(by_rows).min(by_mem) as u32;
    // A driver that can't pan vertically can't flip: single buffer.
    let buffers = if fix.ypanstep == 0 && fix.ywrapstep == 0 { buffers.min(1) } else { buffers };
    (buffers, if buffers > 1 { slot } else { var.yres })
}

pub fn format(var: &VarInfo) -> io::Result<PixelFormat> {
    let ok = |b: &Bitfield| b.length == 8 && b.offset.is_multiple_of(8) && b.msb_right == 0;
    if var.bits_per_pixel != 32 || !ok(&var.red) || !ok(&var.green) || !ok(&var.blue) {
        return Err(io::Error::new(io::ErrorKind::Unsupported, format!("pixel layout not 8-bit x4: {var:?}")));
    }
    let a = (var.transp.length == 8).then_some(var.transp.offset);
    Ok(PixelFormat { r: var.red.offset, g: var.green.offset, b: var.blue.offset, a })
}

pub struct Fbdev {
    file: File,
    var: VarInfo,
    map: Mapping,
    mode: Mode,
    rows: u32,
    shown: u32,
    name: String,
}

impl Fbdev {
    /// The first framebuffer device found (`/dev/fb0` on standard Linux, `/dev/graphics/fb0` on Android).
    pub fn open() -> io::Result<Self> {
        let path = ["/dev/fb0", "/dev/graphics/fb0"]
            .into_iter()
            .find(|p| std::path::Path::new(p).exists())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no framebuffer device"))?;
        let file = OpenOptions::new().read(true).write(true).open(path)?;
        let fd = file.as_raw_fd();
        let mut var = VarInfo::default();
        // SAFETY: zeroed POD of the kernel's size; filled by the ioctl.
        let mut fix: FixInfo = unsafe { std::mem::zeroed() };
        // SAFETY: structs match <linux/fb.h> (sizes asserted in tests).
        unsafe {
            ioctl_ptr(fd, FBIOGET_VSCREENINFO, &mut var)?;
            ioctl_ptr(fd, FBIOGET_FSCREENINFO, &mut fix)?;
        }
        let format = format(&var)?;
        let (buffers, rows) = layout(&var, &fix);
        if buffers == 0 || var.yres == 0 || fix.line_length == 0 {
            return Err(io::Error::other("the visible frame does not fit the framebuffer memory"));
        }
        let map = Mapping::shared(fd, fix.smem_len as usize)?;
        // Screen on: harmless when it already is; a driver without blanking support refuses (EINVAL), which is fine.
        // SAFETY: FBIOBLANK takes its argument by value.
        unsafe { lsys::ioctl(fd, FBIOBLANK, FB_BLANK_UNBLANK) };
        let id = String::from_utf8_lossy(&fix.id).trim_end_matches('\0').to_string();
        let mode = Mode { width: var.xres, height: var.yres, stride: fix.line_length as usize, format, buffers };
        let shown = var.yoffset.checked_div(rows).unwrap_or(0);
        Ok(Self { file, var, map, mode, rows, shown, name: format!("fbdev {path} ({id})") })
    }
}

/// The visible size (pixels) the driver reports, without mapping or touching the screen.
pub fn size() -> io::Result<(u32, u32)> {
    let path = ["/dev/fb0", "/dev/graphics/fb0"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no framebuffer device"))?;
    let file = File::open(path)?;
    let mut var = VarInfo::default();
    // SAFETY: struct matches <linux/fb.h> (size asserted in tests).
    unsafe { ioctl_ptr(file.as_raw_fd(), FBIOGET_VSCREENINFO, &mut var)? };
    Ok((var.xres, var.yres))
}

/// What the screen shows now, as RGBA rows (width × height × 4): the buffer the panel currently scans out
/// (the driver's live y/x offset), converted from the framebuffer's pixel layout.
pub fn snapshot() -> io::Result<(u32, u32, Vec<u8>)> {
    let path = ["/dev/fb0", "/dev/graphics/fb0"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no framebuffer device"))?;
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    let fd = file.as_raw_fd();
    let mut var = VarInfo::default();
    // SAFETY: zeroed POD of the kernel's size; filled by the ioctl.
    let mut fix: FixInfo = unsafe { std::mem::zeroed() };
    // SAFETY: structs match <linux/fb.h> (sizes asserted in tests).
    unsafe {
        ioctl_ptr(fd, FBIOGET_VSCREENINFO, &mut var)?;
        ioctl_ptr(fd, FBIOGET_FSCREENINFO, &mut fix)?;
    }
    let f = format(&var)?;
    let mut map = Mapping::shared(fd, fix.smem_len as usize)?;
    let mem = map.as_mut_slice();
    let outside = || io::Error::other("visible area outside the framebuffer memory");
    let line = fix.line_length as usize;
    let (w, h) = (var.xres as usize, var.yres as usize);
    // The driver's numbers, checked as sums before any byte is touched or any room is taken for the picture.
    let start = (var.yoffset as usize).checked_mul(line).zip((var.xoffset as usize).checked_mul(4));
    let start = start.and_then(|(y, x)| y.checked_add(x)).ok_or_else(outside)?;
    let wide = w.checked_mul(4).filter(|wide| *wide <= line).ok_or_else(outside)?;
    let end = h.checked_mul(line).and_then(|all| start.checked_add(all)).ok_or_else(outside)?;
    if h == 0 || end.saturating_sub(line.saturating_sub(wide)) > mem.len() {
        return Err(outside());
    }
    let mut out = Vec::with_capacity(wide.saturating_mul(h));
    for y in 0..h {
        let at = start.saturating_add(y.saturating_mul(line));
        let row = mem.get(at..at.saturating_add(wide)).ok_or_else(outside)?;
        for px in row.as_chunks::<4>().0 {
            let v = u32::from_le_bytes(*px);
            out.extend_from_slice(&[(v >> f.r) as u8, (v >> f.g) as u8, (v >> f.b) as u8, 255]);
        }
    }
    Ok((var.xres, var.yres, out))
}

impl Display for Fbdev {
    fn name(&self) -> &str {
        &self.name
    }
    fn set_power(&mut self, on: bool) -> io::Result<()> {
        let how = if on { FB_BLANK_UNBLANK } else { FB_BLANK_POWERDOWN };
        // SAFETY: FBIOBLANK takes its argument by value.
        if unsafe { lsys::ioctl(self.file.as_raw_fd(), FBIOBLANK, how) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    fn mode(&self) -> Mode {
        self.mode
    }
    fn dpi(&self) -> Option<f32> {
        (self.var.width_mm > 0).then(|| self.var.xres as f32 * 25.4 / self.var.width_mm as f32)
    }
    fn back(&mut self) -> &mut [u8] {
        let idx = if self.mode.buffers > 1 { (self.shown + 1) % self.mode.buffers } else { 0 };
        let start = (idx as usize).saturating_mul(self.rows as usize).saturating_mul(self.mode.stride);
        let len = (self.mode.height as usize).saturating_mul(self.mode.stride);
        // Inside the mapping by `layout`; were it not, nothing is drawn, never a panic (init draws here).
        self.map.as_mut_slice().get_mut(start..start.saturating_add(len)).unwrap_or_default()
    }
    fn present(&mut self) -> io::Result<()> {
        if self.mode.buffers < 2 {
            return Ok(());
        }
        let idx = (self.shown + 1) % self.mode.buffers;
        self.var.yoffset = idx * self.rows;
        self.var.xoffset = 0;
        // SAFETY: var is the struct the kernel filled, with the new offset.
        unsafe { ioctl_ptr(self.file.as_raw_fd(), FBIOPAN_DISPLAY, &mut self.var)? };
        self.shown = idx;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_struct_sizes() {
        assert_eq!(std::mem::size_of::<VarInfo>(), 160);
        assert_eq!(std::mem::size_of::<FixInfo>(), 80);
    }

    fn fixture(yres: u32, yres_virtual: u32, line: u32, smem: u32, ypan: u16) -> (VarInfo, FixInfo) {
        let var = VarInfo { xres: 720, yres, xres_virtual: 736, yres_virtual, ..Default::default() };
        // SAFETY: POD.
        let mut fix: FixInfo = unsafe { std::mem::zeroed() };
        fix.line_length = line;
        fix.smem_len = smem;
        fix.ypanstep = ypan;
        (var, fix)
    }

    #[test]
    fn layout_from_driver_values() {
        // Padded buffers (1560 visible rows in 1568-row slots): rows follow the virtual height.
        let (v, f) = fixture(1560, 4704, 2944, 2944 * 4704, 1);
        assert_eq!(layout(&v, &f), (3, 1568));
        // No panning support: one buffer whatever the virtual size.
        let (v, f) = fixture(1560, 4704, 2944, 2944 * 4704, 0);
        assert_eq!(layout(&v, &f), (1, 1560));
        // Memory smaller than the virtual area claims: memory wins.
        let (v, f) = fixture(1080, 2160, 4352, 4352 * 1080, 1);
        assert_eq!(layout(&v, &f), (1, 1080));
        // Padded slots, memory one row short of the third buffer's end: two buffers, still a slot apart (the
        // second must not start half-way the virtual area, where it would run past the memory).
        let (v, f) = fixture(1560, 4704, 2944, 2944 * (2 * 1568 + 1559), 1);
        assert_eq!(layout(&v, &f), (2, 1568));
        let (b, rows) = layout(&v, &f);
        assert!(u64::from((b - 1) * rows + 1560) * 2944 <= u64::from(f.smem_len));
        // A driver's broken report: less memory than one frame, no rows, no line length: no buffer, no panic.
        let (v, f) = fixture(1560, 4704, 2944, 2944 * 1559, 1);
        assert_eq!(layout(&v, &f).0, 0);
        for (yres, virt, line, smem) in [(0, 0, 0, 0), (0, 4704, 2944, 100), (1560, 0, 0, 0), (1560, 4704, 0, 9)] {
            let (v, f) = fixture(yres, virt, line, smem, 1);
            let (b, rows) = layout(&v, &f);
            assert!(b <= 1 || u64::from((b - 1) * rows + yres) * u64::from(line) <= u64::from(smem));
        }
    }
}
