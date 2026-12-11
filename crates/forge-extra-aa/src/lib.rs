//! Shared anti-aliasing modes and pure-Rust RGBA8 FXAA post-processing.
//!
//! Designed for 3D emuforge cores (`xbemu`, `dsemu`, `n64emu`):
//!
//! - [`AaMode`] provides consistent menu options across GPU-accelerated MSAA
//!   cores and software/readback cores that offer FXAA post-processing.
//! - [`apply_fxaa_rgba`] runs a fast, pure-Rust luminance-edge FXAA filter
//!   in-place on an RGBA8 framebuffer while leaving flat areas untouched and
//!   preserving the alpha channel.
//! - [`apply_rgba`] dispatches on [`AaMode`] and returns immediately with zero
//!   work when disabled (`AaMode::Off`) or when a hardware-side MSAA mode is
//!   selected.
//! - [`FxaaScratch`] lets 60 fps cores reuse scratch buffers across frames with
//!   zero per-frame heap allocations.

#![forbid(unsafe_code)]

/// Default setting key for anti-aliasing in `settings.txt`, CLI, and libretro options.
pub const SETTING_NAME: &str = "anti_aliasing";

/// Default human-readable menu label for anti-aliasing.
pub const SETTING_LABEL: &str = "Anti-Aliasing";

/// Full menu choices for cores supporting both FXAA and hardware MSAA.
pub const ALL_CHOICES: [&str; 4] = ["Off", "FXAA", "MSAA 2x", "MSAA 4x"];

/// Post-process-only menu choices for software/readback cores.
pub const POST_CHOICES: [&str; 2] = ["Off", "FXAA"];

/// Minimum absolute local contrast required to trigger FXAA (FXAA 3.11 standard).
const EDGE_THRESHOLD_MIN: f32 = 0.0312;

/// Minimum contrast relative to local maximum luminance required to trigger FXAA.
const EDGE_THRESHOLD: f32 = 0.125;

/// Subpixel aliasing blend cap (0.75 balances smoothing and sharpness).
const SUBPIX_QUALITY: f32 = 0.75;

/// Maximum perpendicular blend factor applied to any single edge pixel.
const MAX_BLEND: f32 = 0.75;

/// Maximum number of pixels searched in each tangent direction along an edge.
const SEARCH_STEPS: isize = 4;

/// Anti-aliasing mode shared by 3D emuforge cores.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AaMode {
    /// Anti-aliasing disabled (exact stock output, default).
    #[default]
    Off,
    /// Fast Approximate Anti-Aliasing post-process pass.
    Fxaa,
    /// 2x Multisample Anti-Aliasing (GPU/rasterizer-side).
    Msaa2x,
    /// 4x Multisample Anti-Aliasing (GPU/rasterizer-side).
    Msaa4x,
}

impl AaMode {
    /// Full menu choices (`Off`, `FXAA`, `MSAA 2x`, `MSAA 4x`).
    pub const ALL_CHOICES: [&str; 4] = ALL_CHOICES;

    /// Post-process-only menu choices (`Off`, `FXAA`).
    pub const POST_CHOICES: [&str; 2] = POST_CHOICES;

    /// Converts a menu index into an [`AaMode`] (unknown values default to [`Self::Off`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Fxaa,
            2 => Self::Msaa2x,
            3 => Self::Msaa4x,
            _ => Self::Off,
        }
    }

    /// Converts a post-process-only menu index (`0` = Off, `1` = FXAA) into an [`AaMode`].
    #[inline]
    #[must_use]
    pub const fn from_post_index(index: usize) -> Self {
        match index {
            1 => Self::Fxaa,
            _ => Self::Off,
        }
    }

    /// Returns the menu index in [`ALL_CHOICES`] (`0..=3`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Fxaa => 1,
            Self::Msaa2x => 2,
            Self::Msaa4x => 3,
        }
    }

    /// Returns `true` when anti-aliasing is completely disabled.
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Returns `true` when the FXAA post-process pass is selected.
    #[inline]
    #[must_use]
    pub const fn is_fxaa(self) -> bool {
        matches!(self, Self::Fxaa)
    }

    /// Returns the hardware MSAA sample count (`1` for `Off` and `Fxaa`, `2` or `4` for MSAA).
    #[inline]
    #[must_use]
    pub const fn msaa_samples(self) -> u32 {
        match self {
            Self::Off | Self::Fxaa => 1,
            Self::Msaa2x => 2,
            Self::Msaa4x => 4,
        }
    }
}

/// Reusable scratch buffers for allocation-free per-frame FXAA post-processing.
#[derive(Debug, Clone, Default)]
pub struct FxaaScratch {
    src: Vec<u8>,
    luma: Vec<f32>,
}

impl FxaaScratch {
    /// Creates an empty [`FxaaScratch`]; buffers grow on first use.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { src: Vec::new(), luma: Vec::new() }
    }

    /// Applies post-process anti-aliasing for `mode` using reusable scratch buffers.
    ///
    /// Returns immediately with zero work unless `mode == AaMode::Fxaa`.
    #[inline]
    pub fn apply_mode(&mut self, mode: AaMode, rgba: &mut [u8], width: usize, height: usize) {
        if mode == AaMode::Fxaa {
            self.apply_fxaa_rgba(rgba, width, height);
        }
    }

    /// Runs the luminance-edge FXAA pass in-place on an RGBA8 framebuffer.
    ///
    /// Leaves flat regions untouched, preserves alpha channel bytes, and
    /// safely ignores undersized or tiny (`< 3x3`) framebuffers.
    pub fn apply_fxaa_rgba(&mut self, rgba: &mut [u8], width: usize, height: usize) {
        let Some(pixel_count) = width.checked_mul(height) else {
            return;
        };
        let Some(byte_len) = pixel_count.checked_mul(4) else {
            return;
        };
        if width < 3 || height < 3 || rgba.len() < byte_len {
            return;
        }

        self.src.clear();
        self.src.extend_from_slice(&rgba[..byte_len]);

        self.luma.resize(pixel_count, 0.0);
        for (i, px) in self.src.as_chunks::<4>().0.iter().enumerate() {
            self.luma[i] = rgb_luma(px[0], px[1], px[2]);
        }

        let w = width as isize;
        let h = height as isize;
        let src = &self.src;
        let luma = &self.luma;

        for y in 1..(height - 1) {
            let row = y * width;
            let row_n = row - width;
            let row_s = row + width;

            for x in 1..(width - 1) {
                let idx = row + x;
                let l_m = luma[idx];
                let l_n = luma[row_n + x];
                let l_s = luma[row_s + x];
                let l_w = luma[idx - 1];
                let l_e = luma[idx + 1];

                let l_min = l_m.min(l_n).min(l_s).min(l_w).min(l_e);
                let l_max = l_m.max(l_n).max(l_s).max(l_w).max(l_e);
                let range = l_max - l_min;

                if range < EDGE_THRESHOLD_MIN.max(l_max * EDGE_THRESHOLD) {
                    continue;
                }

                let l_nw = luma[row_n + x - 1];
                let l_ne = luma[row_n + x + 1];
                let l_sw = luma[row_s + x - 1];
                let l_se = luma[row_s + x + 1];

                // Subpixel aliasing factor from 3x3 weighted average.
                let l_avg =
                    (2.0 * (l_n + l_s + l_w + l_e) + (l_nw + l_ne + l_sw + l_se)) * (1.0 / 12.0);
                let subpix = ((l_avg - l_m).abs() / range).clamp(0.0, 1.0);
                let subpix_smooth = (-2.0 * subpix + 3.0) * subpix * subpix;
                let subpix_blend = subpix_smooth * subpix_smooth * SUBPIX_QUALITY;

                // Estimate whether the dominant edge is horizontal or vertical.
                let edge_h = (l_nw + l_ne - 2.0 * l_n).abs()
                    + 2.0 * (l_w + l_e - 2.0 * l_m).abs()
                    + (l_sw + l_se - 2.0 * l_s).abs();
                let edge_v = (l_nw + l_sw - 2.0 * l_w).abs()
                    + 2.0 * (l_n + l_s - 2.0 * l_m).abs()
                    + (l_ne + l_se - 2.0 * l_e).abs();
                let is_horizontal = edge_h >= edge_v;

                let (l_neg, l_pos) = if is_horizontal { (l_n, l_s) } else { (l_w, l_e) };
                let grad_neg = (l_neg - l_m).abs();
                let grad_pos = (l_pos - l_m).abs();

                let (perp_dx, perp_dy, l_perp, grad_max) = if grad_neg >= grad_pos {
                    if is_horizontal {
                        (0isize, -1isize, l_neg, grad_neg)
                    } else {
                        (-1isize, 0isize, l_neg, grad_neg)
                    }
                } else if is_horizontal {
                    (0isize, 1isize, l_pos, grad_pos)
                } else {
                    (1isize, 0isize, l_pos, grad_pos)
                };

                let (tan_dx, tan_dy) = if is_horizontal { (1isize, 0) } else { (0, 1isize) };

                // Short walk along both sides of the edge to detect edge endpoints.
                let l_edge = 0.5 * (l_m + l_perp);
                let grad_scaled = 0.25 * grad_max;

                let (dist_neg, delta_neg) = search_edge_endpoint(
                    luma,
                    w,
                    h,
                    x as isize,
                    y as isize,
                    -tan_dx,
                    -tan_dy,
                    perp_dx,
                    perp_dy,
                    l_edge,
                    grad_scaled,
                );
                let (dist_pos, delta_pos) = search_edge_endpoint(
                    luma,
                    w,
                    h,
                    x as isize,
                    y as isize,
                    tan_dx,
                    tan_dy,
                    perp_dx,
                    perp_dy,
                    l_edge,
                    grad_scaled,
                );

                let center_smaller = l_m < l_edge;
                let near_delta = if dist_neg <= dist_pos { delta_neg } else { delta_pos };
                let correct_variation = (near_delta < 0.0) != center_smaller;
                let span = dist_neg + dist_pos;
                let edge_blend = if correct_variation && span > 0.0 {
                    (0.5 - dist_neg.min(dist_pos) / span).max(0.0)
                } else {
                    0.0
                };

                let blend = edge_blend.max(subpix_blend).clamp(0.0, MAX_BLEND);
                if blend <= 0.0 {
                    continue;
                }

                let perp_x = (x as isize + perp_dx) as usize;
                let perp_y = (y as isize + perp_dy) as usize;
                let off = idx * 4;
                let perp_off = (perp_y * width + perp_x) * 4;
                let inv = 1.0 - blend;

                for ch in 0..3 {
                    let c0 = f32::from(src[off + ch]);
                    let c1 = f32::from(src[perp_off + ch]);
                    rgba[off + ch] = (c0 * inv + c1 * blend).round().clamp(0.0, 255.0) as u8;
                }
                // Alpha is preserved verbatim from src[off + 3].
            }
        }
    }
}

/// Applies anti-aliasing to an RGBA8 framebuffer according to `mode`.
///
/// Returns immediately with zero work when `mode` is [`AaMode::Off`] (or a
/// hardware MSAA mode handled during rasterization).
#[inline]
pub fn apply_rgba(mode: AaMode, rgba: &mut [u8], width: usize, height: usize) {
    if mode == AaMode::Fxaa {
        apply_fxaa_rgba(rgba, width, height);
    }
}

/// Applies luminance-edge FXAA in-place to an RGBA8 framebuffer (`width x height`).
///
/// For hot 60 fps loops that want to avoid per-frame allocations, reuse a
/// [`FxaaScratch`] across frames instead.
pub fn apply_fxaa_rgba(rgba: &mut [u8], width: usize, height: usize) {
    let mut scratch = FxaaScratch::new();
    scratch.apply_fxaa_rgba(rgba, width, height);
}

#[inline]
fn rgb_luma(r: u8, g: u8, b: u8) -> f32 {
    (0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b)) * (1.0 / 255.0)
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn search_edge_endpoint(
    luma: &[f32],
    w: isize,
    h: isize,
    x0: isize,
    y0: isize,
    tan_dx: isize,
    tan_dy: isize,
    perp_dx: isize,
    perp_dy: isize,
    l_edge: f32,
    grad_scaled: f32,
) -> (f32, f32) {
    let mut last_delta = 0.0f32;
    let mut dist = SEARCH_STEPS as f32;
    for step in 1..=SEARCH_STEPS {
        let sx = x0 + tan_dx * step;
        let sy = y0 + tan_dy * step;
        let px = sx + perp_dx;
        let py = sy + perp_dy;
        if sx < 0 || sx >= w || sy < 0 || sy >= h || px < 0 || px >= w || py < 0 || py >= h {
            dist = step as f32;
            break;
        }
        let l_pair = 0.5 * (luma[(sy * w + sx) as usize] + luma[(py * w + px) as usize]);
        let delta = l_pair - l_edge;
        last_delta = delta;
        if delta.abs() >= grad_scaled {
            dist = step as f32;
            break;
        }
    }
    (dist, last_delta)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aa_mode_indices_and_helpers() {
        assert_eq!(AaMode::default(), AaMode::Off);
        assert!(AaMode::Off.is_off());
        assert!(!AaMode::Fxaa.is_off());
        assert!(AaMode::Fxaa.is_fxaa());
        assert_eq!(AaMode::Off.msaa_samples(), 1);
        assert_eq!(AaMode::Fxaa.msaa_samples(), 1);
        assert_eq!(AaMode::Msaa2x.msaa_samples(), 2);
        assert_eq!(AaMode::Msaa4x.msaa_samples(), 4);

        for i in 0..ALL_CHOICES.len() {
            assert_eq!(AaMode::from_index(i).to_index(), i);
        }
        assert_eq!(AaMode::from_index(99), AaMode::Off);
        assert_eq!(AaMode::from_post_index(0), AaMode::Off);
        assert_eq!(AaMode::from_post_index(1), AaMode::Fxaa);
        assert_eq!(AaMode::from_post_index(2), AaMode::Off);
    }

    #[test]
    fn off_mode_is_exact_noop() {
        let mut buf = vec![0u8; 16 * 16 * 4];
        for (i, b) in buf.iter_mut().enumerate() {
            *b = (i.wrapping_mul(37)) as u8;
        }
        let before = buf.clone();
        apply_rgba(AaMode::Off, &mut buf, 16, 16);
        assert_eq!(buf, before);

        // Hardware MSAA modes also do not run CPU post-process.
        apply_rgba(AaMode::Msaa2x, &mut buf, 16, 16);
        assert_eq!(buf, before);
        apply_rgba(AaMode::Msaa4x, &mut buf, 16, 16);
        assert_eq!(buf, before);
    }

    #[test]
    fn flat_image_stays_completely_unchanged() {
        let w = 24;
        let h = 24;
        let mut buf = Vec::with_capacity(w * h * 4);
        for _ in 0..(w * h) {
            buf.extend_from_slice(&[84, 132, 210, 177]);
        }
        let before = buf.clone();
        apply_fxaa_rgba(&mut buf, w, h);
        assert_eq!(buf, before);
    }

    #[test]
    fn diagonal_high_contrast_edge_is_smoothed_and_alpha_preserved() {
        let w = 16;
        let h = 16;
        let mut buf = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let off = (y * w + x) * 4;
                let alpha = ((x * 13 + y * 7) & 0xFF) as u8;
                if x >= y {
                    buf[off] = 255;
                    buf[off + 1] = 255;
                    buf[off + 2] = 255;
                } else {
                    buf[off] = 0;
                    buf[off + 1] = 0;
                    buf[off + 2] = 0;
                }
                buf[off + 3] = alpha;
            }
        }
        let orig = buf.clone();

        apply_rgba(AaMode::Fxaa, &mut buf, w, h);

        // Every alpha byte must be preserved identically.
        for i in 0..(w * h) {
            assert_eq!(buf[i * 4 + 3], orig[i * 4 + 3], "alpha changed at pixel {i}");
        }

        // Interior diagonal pixels should now have intermediate grayscale values.
        let mut smoothed_pixels = 0usize;
        for d in 2..(w - 2) {
            let off = (d * w + d) * 4;
            let v = buf[off];
            assert!(v > 0 && v < 255, "expected smoothed value at ({d},{d}), got {v}");
            assert_eq!(buf[off + 1], v);
            assert_eq!(buf[off + 2], v);
            smoothed_pixels += 1;
        }
        assert!(smoothed_pixels > 0);

        // Deep flat corners far from the diagonal must remain untouched.
        let top_right = (2 * w + (w - 3)) * 4;
        assert_eq!(&buf[top_right..top_right + 3], &[255, 255, 255]);
        let bottom_left = ((h - 3) * w + 2) * 4;
        assert_eq!(&buf[bottom_left..bottom_left + 3], &[0, 0, 0]);
    }

    #[test]
    fn small_and_short_buffers_never_panic() {
        let mut empty: Vec<u8> = Vec::new();
        apply_fxaa_rgba(&mut empty, 0, 0);
        apply_fxaa_rgba(&mut empty, 10, 10);

        let mut tiny = vec![128u8; 2 * 2 * 4];
        let before = tiny.clone();
        apply_fxaa_rgba(&mut tiny, 2, 2);
        assert_eq!(tiny, before);

        let mut short = vec![0u8; 8];
        apply_fxaa_rgba(&mut short, 4, 4);
        assert_eq!(short, vec![0u8; 8]);
    }

    #[test]
    fn scratch_reuse_matches_stateless_output() {
        let w = 12;
        let h = 12;
        let mut base = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let off = (y * w + x) * 4;
                let val = if x + y > 11 { 240 } else { 15 };
                base[off] = val;
                base[off + 1] = val;
                base[off + 2] = val;
                base[off + 3] = 255;
            }
        }
        let mut a = base.clone();
        let mut b = base.clone();
        apply_fxaa_rgba(&mut a, w, h);

        let mut scratch = FxaaScratch::new();
        scratch.apply_mode(AaMode::Fxaa, &mut b, w, h);
        assert_eq!(a, b);
    }
}
