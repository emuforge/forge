//! HuC6260 Video Color Encoder (VCE).
//!
//! Manages the 512-entry 9-bit GRB333 palette (`256` background entries + `256` sprite entries),
//! dot clock selection (`5.37` / `7.16` / `10.74` MHz), scanline count (`262` / `263`), and
//! monochrome (colorburst-strip) mode.

use forge_state::{StateIo, Stateful};

/// Master clock cycles per scanline (`21.47727 MHz / 15.734 kHz = 1365`).
pub const MASTER_PER_SCANLINE: u32 = 1365;

/// VCE dot clock divider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotClock {
    /// 5.369 MHz (4 master cycles per pixel; standard 256px width).
    Clock5MHz,
    /// 7.159 MHz (3 master cycles per pixel; 341px width).
    Clock7MHz,
    /// 10.739 MHz (2 master cycles per pixel; 512px width).
    Clock10MHz,
}

impl DotClock {
    /// Master cycles per pixel at this dot clock.
    #[inline(always)]
    #[must_use]
    pub const fn master_per_dot(self) -> u32 {
        match self {
            Self::Clock5MHz => 4,
            Self::Clock7MHz => 3,
            Self::Clock10MHz => 2,
        }
    }

    /// Standard visible pixel width for this dot clock.
    #[inline(always)]
    #[must_use]
    pub const fn visible_width(self) -> usize {
        match self {
            Self::Clock5MHz => 256,
            Self::Clock7MHz => 341,
            Self::Clock10MHz => 512,
        }
    }
}

/// Complete state of the HuC6260 Video Color Encoder.
#[derive(Clone, Debug)]
pub struct Vce {
    /// Control register (`$0400`): bits 1..0 = dot clock, bit 2 = 263 lines, bit 7 = B&W.
    pub control: u8,
    /// 9-bit Color Table Address (`0..=511`).
    pub cta: u16,
    /// 512 × 9-bit GRB333 palette entries (`bits 8..6 = G, 5..3 = R, 2..0 = B`).
    pub cram: [u16; 512],
    /// Precomputed RGBA8888 lookup table synced with `cram` and `control` bit 7.
    pub rgba_lut: [[u8; 4]; 512],
    /// Whether to use NTSC composite video color matrix instead of linear RGB (not serialized).
    pub composite_palette: bool,
}

impl Default for Vce {
    fn default() -> Self {
        Self::new()
    }
}

impl Vce {
    /// Creates a reset VCE with black palette and 5.37 MHz / 262-line mode.
    #[must_use]
    pub fn new() -> Self {
        let mut vce = Self {
            control: 0,
            cta: 0,
            cram: [0; 512],
            rgba_lut: [[0, 0, 0, 255]; 512],
            composite_palette: false,
        };
        vce.rebuild_lut();
        vce
    }

    /// Selects Composite NTSC (`true`) or linear RGB (`false`) color output and rebuilds the LUT.
    pub fn set_composite_palette(&mut self, composite: bool) {
        if self.composite_palette != composite {
            self.composite_palette = composite;
            self.rebuild_lut();
        }
    }

    /// Resets control and palette address (VRAM/CRAM contents are cleared).
    pub fn reset(&mut self) {
        self.control = 0;
        self.cta = 0;
        self.cram.fill(0);
        self.rebuild_lut();
    }

    /// Active dot clock divider.
    #[inline(always)]
    #[must_use]
    pub const fn dot_clock(&self) -> DotClock {
        match self.control & 0x03 {
            0 => DotClock::Clock5MHz,
            1 => DotClock::Clock7MHz,
            _ => DotClock::Clock10MHz,
        }
    }

    /// Number of scanlines per frame (`262` when bit 2 is 0, `263` when bit 2 is 1).
    #[inline(always)]
    #[must_use]
    pub const fn scanlines_per_frame(&self) -> u16 {
        if self.control & 0x04 != 0 { 263 } else { 262 }
    }

    /// Whether grayscale / colorburst strip mode (bit 7) is enabled.
    #[inline(always)]
    #[must_use]
    pub const fn grayscale(&self) -> bool {
        self.control & 0x80 != 0
    }

    /// Converts one 9-bit GRB333 value into an RGBA8888 pixel.
    #[inline(always)]
    #[must_use]
    pub fn grb333_to_rgba(raw: u16, grayscale: bool) -> [u8; 4] {
        let g3 = ((raw >> 6) & 7) as u8;
        let r3 = ((raw >> 3) & 7) as u8;
        let b3 = (raw & 7) as u8;
        let r = (r3 << 5) | (r3 << 2) | (r3 >> 1);
        let g = (g3 << 5) | (g3 << 2) | (g3 >> 1);
        let b = (b3 << 5) | (b3 << 2) | (b3 >> 1);
        if grayscale {
            // NTSC luminance approximation: 0.299 R + 0.587 G + 0.114 B.
            let y = ((u32::from(r) * 77 + u32::from(g) * 150 + u32::from(b) * 29) >> 8) as u8;
            [y, y, y, 255]
        } else {
            [r, g, b, 255]
        }
    }

    /// Converts one 9-bit GRB333 value using NTSC composite YUV encoding/decoding response.
    #[inline(always)]
    #[must_use]
    pub fn grb333_to_composite_rgba(raw: u16, grayscale: bool) -> [u8; 4] {
        let [r8, g8, b8, _] = Self::grb333_to_rgba(raw, grayscale);
        if grayscale {
            return [r8, g8, b8, 255];
        }
        // Approximate HuC6260 NTSC composite video output: slightly warmer red/yellow phase and
        // gentle CRT contrast curve derived from NTSC YUV modulation.
        let r = f32::from(r8) / 255.0;
        let g = f32::from(g8) / 255.0;
        let b = f32::from(b8) / 255.0;
        let y = 0.299 * r + 0.587 * g + 0.114 * b;
        let u = (b - y) * 0.493;
        let v = (r - y) * 0.877;
        // Slight NTSC composite hue shift (-5 deg) and warm saturation scaling.
        let cos_h = 0.9962_f32;
        let sin_h = -0.0872_f32;
        let u2 = (u * cos_h - v * sin_h) * 0.94;
        let v2 = (u * sin_h + v * cos_h) * 0.96;
        let cr = (y + v2 / 0.877).clamp(0.0, 1.0);
        let cg = (y - 0.39465 * u2 - 0.58060 * v2).clamp(0.0, 1.0);
        let cb = (y + u2 / 0.493).clamp(0.0, 1.0);
        [(cr * 255.0).round() as u8, (cg * 255.0).round() as u8, (cb * 255.0).round() as u8, 255]
    }

    /// Rebuilds the 512-entry RGBA lookup table from `cram` and grayscale mode.
    pub fn rebuild_lut(&mut self) {
        let gray = self.grayscale();
        let composite = self.composite_palette;
        for (raw, out) in self.cram.iter().zip(self.rgba_lut.iter_mut()) {
            *out = if composite {
                Self::grb333_to_composite_rgba(*raw, gray)
            } else {
                Self::grb333_to_rgba(*raw, gray)
            };
        }
    }

    /// Reads a VCE register (`$0400`–`$07FF`, mirrored every 8 bytes).
    pub fn read(&mut self, addr: u16) -> u8 {
        match addr & 7 {
            4 => (self.cram[usize::from(self.cta)] & 0xFF) as u8,
            5 => {
                let hi = ((self.cram[usize::from(self.cta)] >> 8) as u8) | 0xFE;
                self.cta = (self.cta + 1) & 0x1FF;
                hi
            }
            _ => 0xFF,
        }
    }

    /// Writes a VCE register (`$0400`–`$07FF`, mirrored every 8 bytes).
    pub fn write(&mut self, addr: u16, val: u8) {
        match addr & 7 {
            0 => {
                let prev_gray = self.grayscale();
                self.control = val;
                if prev_gray != self.grayscale() {
                    self.rebuild_lut();
                }
            }
            2 => {
                self.cta = (self.cta & 0x100) | u16::from(val);
            }
            3 => {
                self.cta = (self.cta & 0x0FF) | (u16::from(val & 1) << 8);
            }
            4 => {
                let idx = usize::from(self.cta);
                self.cram[idx] = (self.cram[idx] & 0x100) | u16::from(val);
                self.rgba_lut[idx] = Self::grb333_to_rgba(self.cram[idx], self.grayscale());
            }
            5 => {
                let idx = usize::from(self.cta);
                self.cram[idx] = (self.cram[idx] & 0x0FF) | (u16::from(val & 1) << 8);
                self.rgba_lut[idx] = Self::grb333_to_rgba(self.cram[idx], self.grayscale());
                self.cta = (self.cta + 1) & 0x1FF;
            }
            _ => {}
        }
    }
}

impl Stateful for Vce {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"VCE0", 1, |io, _| {
            self.control.state(io);
            self.cta.state(io);
            for c in &mut self.cram {
                c.state(io);
            }
        });
        if io.loading() {
            self.cta &= 0x1FF;
            self.rebuild_lut();
        }
    }
}
