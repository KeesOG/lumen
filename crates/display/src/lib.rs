//! The `Display` trait and its CPU-buffer backends (D17): fbdev on older kernels, KMS on newer ones. Every value that differs between devices
//! (size, stride, pixel layout, buffer count) is read from the kernel, never assumed (D18).

// init links this crate: a panic here is a kernel panic (tests exempt).
#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::unwrap_used, clippy::expect_used))]

use std::io;

pub mod fbdev;
pub mod kms;

/// Where each 8-bit channel sits in a little-endian 32-bit pixel (bit shift), as the device reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelFormat {
    pub r: u32,
    pub g: u32,
    pub b: u32,
    /// None: the fourth byte is padding.
    pub a: Option<u32>,
}

impl PixelFormat {
    /// Byte order R, G, B, A in memory: what GLES `glReadPixels(GL_RGBA)` produces.
    pub const RGBA: Self = Self { r: 0, g: 8, b: 16, a: Some(24) };
    /// True when red and blue swap places compared with RGBA (B, G, R, A in memory): the renderer then writes its
    /// output channels in that order, so no per-pixel conversion is ever done on the CPU.
    pub fn is_bgr(&self) -> bool {
        self.r == 16 && self.g == 8 && self.b == 0
    }
    pub fn is_rgb(&self) -> bool {
        self.r == 0 && self.g == 8 && self.b == 16
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    /// Bytes from one row to the next in the scanout buffer (may be wider than `width * 4`).
    pub stride: usize,
    pub format: PixelFormat,
    /// Scanout buffers the backend rotates through.
    pub buffers: u32,
}

/// Pixels per inch from a width in pixels and the panel width a driver or HAL reported, if that width is a real
/// one. Drivers say "unknown" in their own ways: 0, or -1 read as an unsigned number (fbdev's `width` in
/// `fb_var_screeninfo`; seen on the MT6765's mtkfb), so a density outside what any screen has is no answer.
pub fn dpi_of(px: u32, mm: u32) -> Option<f32> {
    if mm == 0 {
        return None;
    }
    plausible_dpi(px as f32 * 25.4 / mm as f32)
}

/// A density only if a screen can have it (a wall display ≈ 20, the densest phone panels ≈ 800).
pub fn plausible_dpi(d: f32) -> Option<f32> {
    (20.0..=2000.0).contains(&d).then_some(d)
}

/// A screen. The CPU-buffer form used by fbdev and the host; GPU-buffer backends (composer, KMS) extend it.
pub trait Display {
    fn name(&self) -> &str;
    fn mode(&self) -> Mode;
    /// The buffer that is not being scanned out: write the next frame here (`stride * height` bytes).
    fn back(&mut self) -> &mut [u8];
    /// Shows the back buffer. Returns once the kernel accepted the flip.
    fn present(&mut self) -> io::Result<()>;
    /// Pixels per inch across, where the driver reports the panel's physical size.
    fn dpi(&self) -> Option<f32> {
        None
    }
    /// Turns the panel on or off (D70). A display without that does nothing.
    fn set_power(&mut self, on: bool) -> io::Result<()> {
        let _ = on;
        Ok(())
    }
}

/// In-memory display for the host and tests: same contract, no screen.
pub struct Memory {
    mode: Mode,
    buf: Vec<u8>,
}

impl Memory {
    pub fn new(width: u32, height: u32) -> Self {
        let mode = Mode { width, height, stride: width as usize * 4, format: PixelFormat::RGBA, buffers: 1 };
        Self { mode, buf: vec![0; width as usize * height as usize * 4] }
    }
    pub fn pixels(&self) -> &[u8] {
        &self.buf
    }
}

impl Display for Memory {
    fn name(&self) -> &str {
        "memory"
    }
    fn mode(&self) -> Mode {
        self.mode
    }
    fn back(&mut self) -> &mut [u8] {
        &mut self.buf
    }
    fn present(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Opens the best display this device offers. Order and fallbacks per D17; more backends join here.
pub fn open() -> io::Result<Box<dyn Display>> {
    let mut errs = Vec::new();
    match fbdev::Fbdev::open() {
        Ok(d) => return Ok(Box::new(d)),
        Err(e) => errs.push(format!("fbdev: {e}")),
    }
    // A kernel without fbdev (Google's generic kernel): the mode-setting interface.
    match kms::Kms::open() {
        Ok(d) => return Ok(Box::new(d)),
        Err(e) => errs.push(format!("kms: {e}")),
    }
    Err(io::Error::new(io::ErrorKind::NotFound, errs.join("; ")))
}

/// The screen size in pixels, from the same backends `open` tries, without taking the screen.
pub fn size() -> io::Result<(u32, u32)> {
    fbdev::size()
        .or_else(|fb| kms::size().map_err(|kms| io::Error::new(kms.kind(), format!("fbdev: {fb}; kms: {kms}"))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_panel_width_gives_no_density() {
        // 720 px across 68 mm: a phone.
        assert!(dpi_of(720, 68).is_some_and(|d| (d - 268.9).abs() < 0.1));
        assert_eq!(dpi_of(720, 0), None);
        // fbdev's -1, read as unsigned.
        assert_eq!(dpi_of(720, u32::MAX), None);
        assert_eq!(dpi_of(720, 1), None);
        assert_eq!(plausible_dpi(f32::NAN), None);
        assert_eq!(plausible_dpi(-1.0), None);
    }
}
