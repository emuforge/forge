//! Pure fixed-point NTSC composite, S-Video, color bleed, RGB, and monochrome video filters.
//!
//! Operates in-place on packed 8-bit RGBA (`[R, G, B, A]`) frame buffers using integer math only,
//! with zero external dependencies and full `wasm32-unknown-unknown` compatibility. When set to
//! [`NtscMode::Off`], returns immediately with zero allocations and zero pixel touches.

#![forbid(unsafe_code)]

/// UI choice labels for all NTSC / analog signal modes.
pub const CHOICES: &[&str] = &["Off", "Color Bleed", "Composite", "S-Video", "RGB", "Monochrome"];

/// UI choice labels emphasizing dither-blending color bleed alongside analog video modes.
pub const BLEED_CHOICES: &[&str] =
    &["Off", "Color Bleed (Dither Blend)", "Composite", "S-Video", "RGB"];

/// Analog video / NTSC signal processing mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum NtscMode {
    /// Disabled: frames pass through untouched with zero allocations.
    #[default]
    Off,
    /// Horizontal adjacent-pixel tent blend that turns vertical dither columns into solid colors.
    ColorBleed,
    /// Composite NTSC signal: YIQ chroma low-pass with alternating scanline/frame phase crosstalk.
    Composite,
    /// S-Video (Y/C separated): sharp luma with clean YIQ chroma low-pass and no dot crawl.
    SVideo,
    /// RGB CRT: gentle horizontal beam softening without chroma smearing.
    Rgb,
    /// Rec.601 luma monochrome grayscale.
    Monochrome,
}

impl NtscMode {
    /// UI choice labels matching [`Self::from_index`].
    pub const CHOICES: &[&str] = CHOICES;

    /// UI choice labels matching [`Self::from_bleed_index`].
    pub const BLEED_CHOICES: &[&str] = BLEED_CHOICES;

    /// Maps a [`CHOICES`] index (`0..=5`) to an [`NtscMode`].
    ///
    /// Out-of-range indices map to [`Self::Off`].
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::ColorBleed,
            2 => Self::Composite,
            3 => Self::SVideo,
            4 => Self::Rgb,
            5 => Self::Monochrome,
            _ => Self::Off,
        }
    }

    /// Maps a [`BLEED_CHOICES`] index (`0..=4`) to an [`NtscMode`].
    ///
    /// Out-of-range indices map to [`Self::Off`].
    #[inline]
    #[must_use]
    pub const fn from_bleed_index(index: usize) -> Self {
        match index {
            1 => Self::ColorBleed,
            2 => Self::Composite,
            3 => Self::SVideo,
            4 => Self::Rgb,
            _ => Self::Off,
        }
    }

    /// Returns `true` if signal processing is disabled.
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }
}

/// Pure fixed-point NTSC / analog video signal processor for RGBA8 frames.
///
/// Allocates internal scanline scratch buffers lazily only when a mode that needs them runs.
/// Calling [`Self::apply_rgba`] with [`NtscMode::Off`] allocates nothing and returns immediately.
#[derive(Debug, Clone, Default)]
pub struct NtscFilter {
    row_buf: Vec<u8>,
    y_buf: Vec<i32>,
    i_buf: Vec<i32>,
    q_buf: Vec<i32>,
    y_out: Vec<i32>,
    i_out: Vec<i32>,
    q_out: Vec<i32>,
    frame_count: u32,
}

impl NtscFilter {
    /// Creates a new [`NtscFilter`] with empty scratch buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            row_buf: Vec::new(),
            y_buf: Vec::new(),
            i_buf: Vec::new(),
            q_buf: Vec::new(),
            y_out: Vec::new(),
            i_out: Vec::new(),
            q_out: Vec::new(),
            frame_count: 0,
        }
    }

    /// Resets internal phase state and clears scratch buffers.
    pub fn reset(&mut self) {
        self.row_buf.clear();
        self.y_buf.clear();
        self.i_buf.clear();
        self.q_buf.clear();
        self.y_out.clear();
        self.i_out.clear();
        self.q_out.clear();
        self.frame_count = 0;
    }

    /// Returns `true` if any internal scratch buffer currently has non-zero capacity.
    #[inline]
    #[must_use]
    pub fn has_scratch_allocation(&self) -> bool {
        self.row_buf.capacity() > 0 || self.y_buf.capacity() > 0
    }

    /// Applies the selected [`NtscMode`] to an RGBA8 frame buffer in place.
    ///
    /// Returns immediately with zero allocations when `mode == NtscMode::Off`, `width == 0`,
    /// `height == 0`, or `rgba` is shorter than `width * height * 4`.
    pub fn apply_rgba(&mut self, rgba: &mut [u8], width: usize, height: usize, mode: NtscMode) {
        if mode == NtscMode::Off || width == 0 || height == 0 {
            return;
        }

        let Some(total_bytes) = width.checked_mul(height).and_then(|n| n.checked_mul(4)) else {
            return;
        };
        if rgba.len() < total_bytes {
            return;
        }

        match mode {
            NtscMode::Off => {}
            NtscMode::ColorBleed => self.apply_color_bleed(rgba, width, height),
            NtscMode::Rgb => self.apply_rgb_soft(rgba, width, height),
            NtscMode::Monochrome => apply_monochrome(&mut rgba[..total_bytes]),
            NtscMode::SVideo => self.apply_svideo(rgba, width, height),
            NtscMode::Composite => self.apply_composite(rgba, width, height),
        }
    }

    /// Horizontal 25/50/25 tent blend (50/50 on 1px edges) that turns alternating vertical dither
    /// columns into smooth solid colors without shifting the image horizontally.
    fn apply_color_bleed(&mut self, rgba: &mut [u8], width: usize, height: usize) {
        let row_bytes = width * 4;
        if width == 1 {
            for y in 0..height {
                rgba[y * row_bytes + 3] = 255;
            }
            return;
        }

        self.row_buf.resize(row_bytes, 0);
        for y in 0..height {
            let row = &mut rgba[(y * row_bytes)..((y + 1) * row_bytes)];
            self.row_buf.copy_from_slice(row);
            let src = &self.row_buf;

            // Left edge: 50/50 blend with right neighbor.
            for c in 0..3 {
                row[c] = ((u16::from(src[c]) + u16::from(src[4 + c]) + 1) >> 1) as u8;
            }
            row[3] = 255;

            // Interior pixels: symmetric 25/50/25 tent.
            for x in 1..(width - 1) {
                let i = x * 4;
                let l = i - 4;
                let r = i + 4;
                for c in 0..3 {
                    let sum = u16::from(src[l + c])
                        + (u16::from(src[i + c]) << 1)
                        + u16::from(src[r + c]);
                    row[i + c] = ((sum + 2) >> 2) as u8;
                }
                row[i + 3] = 255;
            }

            // Right edge: 50/50 blend with left neighbor.
            let last = (width - 1) * 4;
            let prev = last - 4;
            for c in 0..3 {
                row[last + c] =
                    ((u16::from(src[prev + c]) + u16::from(src[last + c]) + 1) >> 1) as u8;
            }
            row[last + 3] = 255;
        }
    }

    /// Gentle `[1, 6, 1] / 8` horizontal RGB beam softening.
    fn apply_rgb_soft(&mut self, rgba: &mut [u8], width: usize, height: usize) {
        let row_bytes = width * 4;
        if width == 1 {
            for y in 0..height {
                rgba[y * row_bytes + 3] = 255;
            }
            return;
        }

        self.row_buf.resize(row_bytes, 0);
        for y in 0..height {
            let row = &mut rgba[(y * row_bytes)..((y + 1) * row_bytes)];
            self.row_buf.copy_from_slice(row);
            let src = &self.row_buf;

            for x in 0..width {
                let i = x * 4;
                let l = if x > 0 { i - 4 } else { i };
                let r = if x + 1 < width { i + 4 } else { i };
                for c in 0..3 {
                    let sum =
                        u16::from(src[l + c]) + u16::from(src[i + c]) * 6 + u16::from(src[r + c]);
                    row[i + c] = ((sum + 4) >> 3) as u8;
                }
                row[i + 3] = 255;
            }
        }
    }

    fn ensure_yiq_buffers(&mut self, width: usize) {
        if self.y_buf.len() != width {
            self.y_buf.resize(width, 0);
            self.i_buf.resize(width, 0);
            self.q_buf.resize(width, 0);
            self.y_out.resize(width, 0);
            self.i_out.resize(width, 0);
            self.q_out.resize(width, 0);
        }
    }

    /// S-Video: full-bandwidth Y with clean low-pass filtering on I and Q.
    fn apply_svideo(&mut self, rgba: &mut [u8], width: usize, height: usize) {
        self.ensure_yiq_buffers(width);
        let row_bytes = width * 4;

        for y in 0..height {
            let row = &mut rgba[(y * row_bytes)..((y + 1) * row_bytes)];
            rgb_row_to_yiq(row, &mut self.y_buf, &mut self.i_buf, &mut self.q_buf);

            for x in 0..width {
                let l1 = x.saturating_sub(1);
                let r1 = (x + 1).min(width - 1);
                let l2 = x.saturating_sub(2);
                let r2 = (x + 2).min(width - 1);

                // I channel: 3-tap [1, 2, 1] / 4 low-pass.
                let i_filt = (self.i_buf[l1] + (self.i_buf[x] << 1) + self.i_buf[r1]) >> 2;
                // Q channel: narrower 5-tap [1, 2, 2, 2, 1] / 8 low-pass.
                let q_filt = (self.q_buf[l2]
                    + (self.q_buf[l1] << 1)
                    + (self.q_buf[x] << 1)
                    + (self.q_buf[r1] << 1)
                    + self.q_buf[r2])
                    >> 3;

                let (r, g, b) = yiq_to_rgb(self.y_buf[x], i_filt, q_filt);
                let idx = x * 4;
                row[idx] = r;
                row[idx + 1] = g;
                row[idx + 2] = b;
                row[idx + 3] = 255;
            }
        }
    }

    /// Composite NTSC: narrow I/Q chroma low-pass plus subtle alternating scanline/frame
    /// subcarrier luma-chroma crosstalk.
    fn apply_composite(&mut self, rgba: &mut [u8], width: usize, height: usize) {
        self.ensure_yiq_buffers(width);
        let row_bytes = width * 4;
        let frame_phase = self.frame_count as usize;

        for y in 0..height {
            let row = &mut rgba[(y * row_bytes)..((y + 1) * row_bytes)];
            rgb_row_to_yiq(row, &mut self.y_buf, &mut self.i_buf, &mut self.q_buf);

            // Stage 1: inject subtle subcarrier phase crosstalk on sharp horizontal edges.
            for x in 0..width {
                let l1 = x.saturating_sub(1);
                let r1 = (x + 1).min(width - 1);

                let y_avg = (self.y_buf[l1] + (self.y_buf[x] << 1) + self.y_buf[r1]) >> 2;
                let y_hf = self.y_buf[x] - y_avg;

                let i_avg = (self.i_buf[l1] + (self.i_buf[x] << 1) + self.i_buf[r1]) >> 2;
                let q_avg = (self.q_buf[l1] + (self.q_buf[x] << 1) + self.q_buf[r1]) >> 2;
                let i_hf = self.i_buf[x] - i_avg;
                let q_hf = self.q_buf[x] - q_avg;

                let (cos_p, sin_p) = match (x + y + frame_phase) & 3 {
                    0 => (1, 0),
                    1 => (0, 1),
                    2 => (-1, 0),
                    _ => (0, -1),
                };

                // Slight dot-crawl from sharp chroma transitions into luma, and rainbow
                // color fringing from sharp luma transitions into chroma.
                let dot_crawl = (i_hf * cos_p + q_hf * sin_p) >> 3;
                self.y_out[x] =
                    ((self.y_buf[l1] + self.y_buf[x] * 6 + self.y_buf[r1]) >> 3) + dot_crawl;
                self.i_out[x] = self.i_buf[x] + ((y_hf * cos_p) >> 2);
                self.q_out[x] = self.q_buf[x] + ((y_hf * sin_p) >> 2);
            }

            // Stage 2: narrow composite chroma low-pass and convert back to RGBA8.
            for x in 0..width {
                let l1 = x.saturating_sub(1);
                let r1 = (x + 1).min(width - 1);
                let l2 = x.saturating_sub(2);
                let r2 = (x + 2).min(width - 1);
                let l3 = x.saturating_sub(3);
                let r3 = (x + 3).min(width - 1);

                // I channel: 5-tap [1, 2, 2, 2, 1] / 8.
                let i_filt = (self.i_out[l2]
                    + (self.i_out[l1] << 1)
                    + (self.i_out[x] << 1)
                    + (self.i_out[r1] << 1)
                    + self.i_out[r2])
                    >> 3;

                // Q channel: 7-tap [1, 2, 3, 4, 3, 2, 1] / 16.
                let q_filt = (self.q_out[l3]
                    + (self.q_out[l2] << 1)
                    + self.q_out[l1] * 3
                    + (self.q_out[x] << 2)
                    + self.q_out[r1] * 3
                    + (self.q_out[r2] << 1)
                    + self.q_out[r3])
                    >> 4;

                let (r, g, b) = yiq_to_rgb(self.y_out[x], i_filt, q_filt);
                let idx = x * 4;
                row[idx] = r;
                row[idx + 1] = g;
                row[idx + 2] = b;
                row[idx + 3] = 255;
            }
        }

        self.frame_count = self.frame_count.wrapping_add(1);
    }
}

/// Rec.601 integer luma monochrome conversion in place.
#[inline]
fn apply_monochrome(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let luma = ((77 * u16::from(px[0]) + 150 * u16::from(px[1]) + 29 * u16::from(px[2]) + 128)
            >> 8) as u8;
        px[0] = luma;
        px[1] = luma;
        px[2] = luma;
        px[3] = 255;
    }
}

/// Converts a row of RGBA8 pixels to Q10 fixed-point YIQ (`scale = 1024`).
///
/// Exact neutral gray preservation: `306 + 601 + 117 = 1024`, `610 - 281 - 329 = 0`,
/// `217 - 535 + 318 = 0`.
#[inline]
fn rgb_row_to_yiq(row: &[u8], y_buf: &mut [i32], i_buf: &mut [i32], q_buf: &mut [i32]) {
    for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
        let r = i32::from(px[0]);
        let g = i32::from(px[1]);
        let b = i32::from(px[2]);

        y_buf[x] = 306 * r + 601 * g + 117 * b;
        i_buf[x] = 610 * r - 281 * g - 329 * b;
        q_buf[x] = 217 * r - 535 * g + 318 * b;
    }
}

/// Converts Q10 fixed-point YIQ back to clamped 8-bit RGB.
#[inline]
fn yiq_to_rgb(y: i32, i: i32, q: i32) -> (u8, u8, u8) {
    let r = (y + ((979 * i + 636 * q) >> 10) + 512) >> 10;
    let g = (y + ((-279 * i - 663 * q) >> 10) + 512) >> 10;
    let b = (y + ((-1133 * i + 1744 * q) >> 10) + 512) >> 10;
    (r.clamp(0, 255) as u8, g.clamp(0, 255) as u8, b.clamp(0, 255) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_mode_is_zero_cost_noop() {
        let mut filter = NtscFilter::new();
        let original = [10, 20, 30, 40, 200, 150, 100, 12];
        let mut buf = original;

        filter.apply_rgba(&mut buf, 2, 1, NtscMode::Off);

        assert_eq!(buf, original);
        assert!(!filter.has_scratch_allocation());
    }

    #[test]
    fn color_bleed_blends_black_white_columns_to_uniform_gray() {
        let mut filter = NtscFilter::new();
        let width = 8;
        let height = 2;
        let mut buf = Vec::with_capacity(width * height * 4);
        for _ in 0..height {
            for x in 0..width {
                let v = if (x & 1) == 0 { 0 } else { 255 };
                buf.extend_from_slice(&[v, v, v, 100]);
            }
        }

        filter.apply_rgba(&mut buf, width, height, NtscMode::ColorBleed);

        for px in buf.as_chunks::<4>().0.iter() {
            assert_eq!(px, &[128, 128, 128, 255]);
        }
    }

    #[test]
    fn monochrome_produces_equal_rgb_and_preserves_gray() {
        let mut filter = NtscFilter::new();
        let mut buf = [
            255, 0, 0, 10, // pure red
            0, 255, 0, 20, // pure green
            0, 0, 255, 30, // pure blue
            123, 123, 123, 40, // neutral gray
        ];

        filter.apply_rgba(&mut buf, 4, 1, NtscMode::Monochrome);

        for px in buf.as_chunks::<4>().0.iter() {
            assert_eq!(px[0], px[1]);
            assert_eq!(px[1], px[2]);
            assert_eq!(px[3], 255);
        }
        // Green is brightest, then red, then blue under Rec.601 luma.
        assert!(buf[4] > buf[0] && buf[0] > buf[8]);
        // Neutral gray stays exact.
        assert_eq!(&buf[12..16], &[123, 123, 123, 255]);
        // Monochrome allocates no scratch buffers.
        assert!(!filter.has_scratch_allocation());
    }

    #[test]
    fn composite_and_svideo_preserve_solid_colors_and_alpha() {
        let mut filter = NtscFilter::new();
        let colors = [
            [255, 0, 0, 50],
            [0, 255, 0, 60],
            [0, 0, 255, 70],
            [255, 255, 255, 80],
            [0, 0, 0, 90],
            [128, 128, 128, 100],
        ];

        for mode in [NtscMode::SVideo, NtscMode::Composite, NtscMode::Rgb] {
            for color in colors {
                let mut buf = Vec::with_capacity(8 * 2 * 4);
                for _ in 0..16 {
                    buf.extend_from_slice(&color);
                }
                filter.apply_rgba(&mut buf, 8, 2, mode);
                for px in buf.as_chunks::<4>().0.iter() {
                    assert_eq!(px[3], 255);
                    assert_eq!(px[0], color[0], "mode={mode:?} color={color:?}");
                    assert_eq!(px[1], color[1], "mode={mode:?} color={color:?}");
                    assert_eq!(px[2], color[2], "mode={mode:?} color={color:?}");
                }
            }
        }
    }

    #[test]
    fn composite_alternates_phase_across_frames_on_edges() {
        let mut filter = NtscFilter::new();
        let mut pattern = Vec::with_capacity(16 * 2 * 4);
        for _ in 0..2 {
            for x in 0..16 {
                let v = if (x & 1) == 0 { 0 } else { 255 };
                pattern.extend_from_slice(&[v, v, v, 255]);
            }
        }

        let mut f1 = pattern.clone();
        let mut f2 = pattern;
        filter.apply_rgba(&mut f1, 16, 2, NtscMode::Composite);
        filter.apply_rgba(&mut f2, 16, 2, NtscMode::Composite);

        // Phase advances on consecutive composite frames, producing distinct subcarrier crosstalk.
        assert_ne!(f1, f2);
        for px in f1.as_chunks::<4>().0.iter().chain(f2.as_chunks::<4>().0.iter()) {
            assert_eq!(px[3], 255);
        }
    }

    #[test]
    fn short_or_zero_buffers_never_panic() {
        let mut filter = NtscFilter::new();
        let mut short = [1, 2, 3];
        for mode in [
            NtscMode::Off,
            NtscMode::ColorBleed,
            NtscMode::Composite,
            NtscMode::SVideo,
            NtscMode::Rgb,
            NtscMode::Monochrome,
        ] {
            filter.apply_rgba(&mut short, 4, 4, mode);
            filter.apply_rgba(&mut short, 0, 4, mode);
            filter.apply_rgba(&mut short, 4, 0, mode);
        }
        assert_eq!(short, [1, 2, 3]);
    }

    #[test]
    fn mode_index_helpers_round_trip() {
        assert_eq!(NtscMode::from_index(0), NtscMode::Off);
        assert_eq!(NtscMode::from_index(1), NtscMode::ColorBleed);
        assert_eq!(NtscMode::from_index(2), NtscMode::Composite);
        assert_eq!(NtscMode::from_index(3), NtscMode::SVideo);
        assert_eq!(NtscMode::from_index(4), NtscMode::Rgb);
        assert_eq!(NtscMode::from_index(5), NtscMode::Monochrome);
        assert_eq!(NtscMode::from_index(99), NtscMode::Off);

        assert_eq!(NtscMode::from_bleed_index(1), NtscMode::ColorBleed);
        assert_eq!(NtscMode::from_bleed_index(4), NtscMode::Rgb);
        assert_eq!(NtscMode::from_bleed_index(5), NtscMode::Off);
    }
}
