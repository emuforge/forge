//! Console overscan cropping and border masking for packed RGBA8 frame buffers.
//!
//! Zero external dependencies, `wasm32-unknown-unknown` compatible, and a strict zero-cost no-op
//! whenever the crop is empty (`Crop::ZERO` / `OverscanPreset::Off`).

#![forbid(unsafe_code)]

/// UI choice labels for standard 8-pixel overscan cropping.
pub const STANDARD_CHOICES: &[&str] = &["Off", "Vertical", "Horizontal", "Both"];

/// UI choice labels for hiding the Sega Master System 8-pixel left scroll bar.
pub const SMS_LEFT_BAR_CHOICES: &[&str] = &["Off", "Hide 8px Left Bar"];

/// UI choice labels for Neo Geo horizontal side cropping (320x224 to 304x224).
pub const NEOGEO_CHOICES: &[&str] = &["Off (320x224)", "Crop Sides (304x224)"];

/// UI choice labels for SNES vertical overscan cropping.
pub const SNES_CHOICES: &[&str] = &["Off", "8 px", "12 px", "16 px"];

/// UI choice labels for Genesis / Mega Drive style overscan border options.
pub const GENESIS_CHOICES: &[&str] = &["Off", "Top/Bottom", "Full (284)", "Full (320)"];

/// Pixel margins to crop or mask from the four edges of a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Crop {
    /// Pixels to remove from the top edge.
    pub top: usize,
    /// Pixels to remove from the bottom edge.
    pub bottom: usize,
    /// Pixels to remove from the left edge.
    pub left: usize,
    /// Pixels to remove from the right edge.
    pub right: usize,
}

impl Crop {
    /// Empty crop (zero pixels on all four sides).
    pub const ZERO: Self = Self { top: 0, bottom: 0, left: 0, right: 0 };

    /// Creates a new [`Crop`] with explicit margins on all four sides.
    #[inline]
    #[must_use]
    pub const fn new(top: usize, bottom: usize, left: usize, right: usize) -> Self {
        Self { top, bottom, left, right }
    }

    /// Creates a symmetric [`Crop`] with matching top/bottom and left/right margins.
    #[inline]
    #[must_use]
    pub const fn symmetric(vertical: usize, horizontal: usize) -> Self {
        Self { top: vertical, bottom: vertical, left: horizontal, right: horizontal }
    }

    /// Returns `true` if all four margins are zero.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.top == 0 && self.bottom == 0 && self.left == 0 && self.right == 0
    }
}

/// Named overscan crop presets for common home consoles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum OverscanPreset {
    /// No cropping or masking.
    #[default]
    Off,
    /// Crop 8 pixels from both top and bottom.
    Vertical8,
    /// Crop 8 pixels from both left and right.
    Horizontal8,
    /// Crop 8 pixels from all four sides.
    Both8,
    /// Crop or mask 8 pixels from the left edge (e.g., Sega Master System left bar).
    LeftBar8,
    /// Crop 8 pixels from left and right (320x224 Neo Geo to 304x224).
    Crop304,
    /// Crop 8 pixels from top and bottom.
    TopBottom,
    /// Center-crop horizontal overscan down to 284 pixels when wider than 284.
    Full284,
    /// Center-crop horizontal overscan down to 320 pixels when wider than 320.
    Full320,
    /// Crop 12 pixels from both top and bottom (e.g., SNES overscan).
    Vertical12,
    /// Crop 16 pixels from both top and bottom (e.g., SNES overscan).
    Vertical16,
}

impl OverscanPreset {
    /// Maps a [`STANDARD_CHOICES`] index to an [`OverscanPreset`].
    #[inline]
    #[must_use]
    pub const fn from_standard_index(index: usize) -> Self {
        match index {
            1 => Self::Vertical8,
            2 => Self::Horizontal8,
            3 => Self::Both8,
            _ => Self::Off,
        }
    }

    /// Maps an [`SMS_LEFT_BAR_CHOICES`] index to an [`OverscanPreset`].
    #[inline]
    #[must_use]
    pub const fn from_sms_left_bar_index(index: usize) -> Self {
        match index {
            1 => Self::LeftBar8,
            _ => Self::Off,
        }
    }

    /// Maps a [`NEOGEO_CHOICES`] index to an [`OverscanPreset`].
    #[inline]
    #[must_use]
    pub const fn from_neogeo_index(index: usize) -> Self {
        match index {
            1 => Self::Crop304,
            _ => Self::Off,
        }
    }

    /// Maps an [`SNES_CHOICES`] index to an [`OverscanPreset`].
    #[inline]
    #[must_use]
    pub const fn from_snes_index(index: usize) -> Self {
        match index {
            1 => Self::Vertical8,
            2 => Self::Vertical12,
            3 => Self::Vertical16,
            _ => Self::Off,
        }
    }

    /// Maps a [`GENESIS_CHOICES`] index to an [`OverscanPreset`].
    #[inline]
    #[must_use]
    pub const fn from_genesis_index(index: usize) -> Self {
        match index {
            1 => Self::TopBottom,
            2 => Self::Full284,
            3 => Self::Full320,
            _ => Self::Off,
        }
    }

    /// Returns `true` if this preset is [`Self::Off`].
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Returns the fixed pixel [`Crop`] associated with this preset.
    ///
    /// Width-relative presets ([`Self::Full284`], [`Self::Full320`]) return [`Crop::ZERO`] here;
    /// use [`Self::crop_for_dimensions`] when framing a known output resolution.
    #[inline]
    #[must_use]
    pub const fn crop(self) -> Crop {
        match self {
            Self::Off | Self::Full284 | Self::Full320 => Crop::ZERO,
            Self::Vertical8 | Self::TopBottom => Crop::new(8, 8, 0, 0),
            Self::Horizontal8 | Self::Crop304 => Crop::new(0, 0, 8, 8),
            Self::Both8 => Crop::new(8, 8, 8, 8),
            Self::LeftBar8 => Crop::new(0, 0, 8, 0),
            Self::Vertical12 => Crop::new(12, 12, 0, 0),
            Self::Vertical16 => Crop::new(16, 16, 0, 0),
        }
    }

    /// Computes the [`Crop`] for a concrete frame resolution `(width, height)`.
    ///
    /// Width-targeted presets ([`Self::Crop304`], [`Self::Full284`], [`Self::Full320`]) center-crop
    /// horizontally whenever `width` exceeds the target width.
    #[inline]
    #[must_use]
    pub const fn crop_for_dimensions(self, width: usize, _height: usize) -> Crop {
        match self {
            Self::Crop304 => center_horizontal_crop(width, 304),
            Self::Full284 => center_horizontal_crop(width, 284),
            Self::Full320 => center_horizontal_crop(width, 320),
            _ => self.crop(),
        }
    }
}

/// Computes a centered horizontal crop from `width` down to `target_width`.
#[inline]
const fn center_horizontal_crop(width: usize, target_width: usize) -> Crop {
    if width <= target_width {
        return Crop::ZERO;
    }
    let excess = width - target_width;
    let left = excess / 2;
    let right = excess - left;
    Crop::new(0, 0, left, right)
}

/// Clamps `crop` against `(width, height)` so the remaining region is always at least `1x1`
/// whenever `width >= 1 && height >= 1`.
///
/// Returns [`Crop::ZERO`] when either dimension is zero.
#[must_use]
pub const fn clamp_crop(width: usize, height: usize, crop: Crop) -> Crop {
    if width == 0 || height == 0 {
        return Crop::ZERO;
    }

    let max_h = width - 1;
    let (left, right) = if crop.left.saturating_add(crop.right) > max_h {
        if crop.left == crop.right {
            let half = max_h / 2;
            (half, max_h - half)
        } else {
            let left = if crop.left > max_h { max_h } else { crop.left };
            let rem = max_h - left;
            let right = if crop.right > rem { rem } else { crop.right };
            (left, right)
        }
    } else {
        (crop.left, crop.right)
    };

    let max_v = height - 1;
    let (top, bottom) = if crop.top.saturating_add(crop.bottom) > max_v {
        if crop.top == crop.bottom {
            let half = max_v / 2;
            (half, max_v - half)
        } else {
            let top = if crop.top > max_v { max_v } else { crop.top };
            let rem = max_v - top;
            let bottom = if crop.bottom > rem { rem } else { crop.bottom };
            (top, bottom)
        }
    } else {
        (crop.top, crop.bottom)
    };

    Crop { top, bottom, left, right }
}

/// Copies the cropped sub-rectangle of an RGBA8 frame `src` into `dst` and returns `(new_w, new_h)`.
///
/// - When `crop.is_empty()`, returns `(width, height)` immediately with zero work and does not
///   touch `dst` (callers should read directly from `src`).
/// - Safely clamps `crop` so output dimensions are always at least `1x1` for non-empty frames.
/// - Returns `(0, 0)` safely without panicking if `width == 0`, `height == 0`, or `src` is shorter
///   than `width * height * 4`.
pub fn crop_rgba(
    src: &[u8],
    width: usize,
    height: usize,
    crop: Crop,
    dst: &mut Vec<u8>,
) -> (usize, usize) {
    if width == 0 || height == 0 {
        return (0, 0);
    }
    if crop.is_empty() {
        return (width, height);
    }

    let Some(required) = width.checked_mul(height).and_then(|n| n.checked_mul(4)) else {
        return (0, 0);
    };
    if src.len() < required {
        return (0, 0);
    }

    let clamped = clamp_crop(width, height, crop);
    let new_w = width - clamped.left - clamped.right;
    let new_h = height - clamped.top - clamped.bottom;
    let src_stride = width * 4;
    let copy_bytes = new_w * 4;
    let x_offset = clamped.left * 4;

    dst.clear();
    dst.reserve(copy_bytes * new_h);
    for y in clamped.top..(clamped.top + new_h) {
        let row_start = y * src_stride + x_offset;
        dst.extend_from_slice(&src[row_start..(row_start + copy_bytes)]);
    }

    (new_w, new_h)
}

/// Masks the cropped border regions of an RGBA8 frame in place to opaque black (`[0, 0, 0, 255]`).
///
/// Useful when display geometry must stay fixed (for example, hiding the Sega Master System 8-pixel
/// left scroll bar without changing the output width). Returns immediately when `crop.is_empty()`.
pub fn mask_rgba_in_place(rgba: &mut [u8], width: usize, height: usize, crop: Crop) {
    if crop.is_empty() || width == 0 || height == 0 {
        return;
    }

    let Some(row_bytes) = width.checked_mul(4) else {
        return;
    };
    let avail_rows = (rgba.len() / row_bytes).min(height);
    if avail_rows == 0 {
        return;
    }

    let top = crop.top.min(avail_rows);
    let bottom = crop.bottom.min(avail_rows);
    let bottom_start = avail_rows - bottom;
    let left = crop.left.min(width);
    let right = crop.right.min(width);
    let right_start = width - right;

    for y in 0..avail_rows {
        let row = &mut rgba[(y * row_bytes)..((y + 1) * row_bytes)];
        if y < top || y >= bottom_start {
            for px in row.as_chunks_mut::<4>().0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
            continue;
        }
        if left > 0 {
            for px in row[..(left * 4)].as_chunks_mut::<4>().0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
        }
        if right > 0 {
            for px in row[(right_start * 4)..].as_chunks_mut::<4>().0 {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
                px[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_coord_frame(w: usize, h: usize) -> Vec<u8> {
        let mut buf = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                buf.extend_from_slice(&[x as u8, y as u8, ((x + y) & 0xFF) as u8, 255]);
            }
        }
        buf
    }

    #[test]
    fn zero_crop_is_noop() {
        let src = make_coord_frame(8, 6);
        let mut dst = Vec::new();

        let (w, h) = crop_rgba(&src, 8, 6, Crop::ZERO, &mut dst);
        assert_eq!((w, h), (8, 6));
        assert!(dst.is_empty());
        assert_eq!(dst.capacity(), 0);

        let mut in_place = src.clone();
        mask_rgba_in_place(&mut in_place, 8, 6, Crop::ZERO);
        assert_eq!(in_place, src);
    }

    #[test]
    fn crop_rgba_extracts_exact_subrectangle() {
        let src = make_coord_frame(10, 8);
        let mut dst = Vec::new();
        let crop = Crop::new(1, 2, 3, 2);

        let (w, h) = crop_rgba(&src, 10, 8, crop, &mut dst);
        assert_eq!((w, h), (5, 5));
        assert_eq!(dst.len(), 5 * 5 * 4);

        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                assert_eq!(dst[i], (x + 3) as u8);
                assert_eq!(dst[i + 1], (y + 1) as u8);
                assert_eq!(dst[i + 3], 255);
            }
        }
    }

    #[test]
    fn oversized_crop_clamps_to_at_least_1x1() {
        let src = make_coord_frame(6, 5);
        let mut dst = Vec::new();
        let huge = Crop::new(100, 100, 100, 100);

        let (w, h) = crop_rgba(&src, 6, 5, huge, &mut dst);
        assert_eq!((w, h), (1, 1));
        assert_eq!(dst.len(), 4);
        // Symmetric clamp centers on (2, 2).
        assert_eq!(dst[0], 2);
        assert_eq!(dst[1], 2);
        assert_eq!(dst[3], 255);
    }

    #[test]
    fn asymmetric_oversized_crop_never_panics() {
        let src = make_coord_frame(4, 4);
        let mut dst = Vec::new();
        let crop = Crop::new(usize::MAX, 10, 10, usize::MAX);

        let (w, h) = crop_rgba(&src, 4, 4, crop, &mut dst);
        assert_eq!((w, h), (1, 1));
        assert_eq!(dst.len(), 4);
    }

    #[test]
    fn mask_rgba_in_place_blacks_out_exact_border_only() {
        let mut buf = make_coord_frame(6, 5);
        let crop = Crop::new(1, 1, 2, 1);

        mask_rgba_in_place(&mut buf, 6, 5, crop);

        for y in 0..5 {
            for x in 0..6 {
                let i = (y * 6 + x) * 4;
                let masked = !(1..4).contains(&y) || !(2..5).contains(&x);
                if masked {
                    assert_eq!(&buf[i..i + 4], &[0, 0, 0, 255]);
                } else {
                    assert_eq!(buf[i], x as u8);
                    assert_eq!(buf[i + 1], y as u8);
                    assert_eq!(buf[i + 3], 255);
                }
            }
        }
    }

    #[test]
    fn presets_and_choice_helpers_match_expected_margins() {
        assert_eq!(OverscanPreset::from_standard_index(3).crop(), Crop::new(8, 8, 8, 8));
        assert_eq!(OverscanPreset::from_sms_left_bar_index(1).crop(), Crop::new(0, 0, 8, 0));
        assert_eq!(
            OverscanPreset::from_neogeo_index(1).crop_for_dimensions(320, 224),
            Crop::new(0, 0, 8, 8)
        );
        assert_eq!(OverscanPreset::from_snes_index(2).crop(), Crop::new(12, 12, 0, 0));
        assert_eq!(OverscanPreset::from_snes_index(3).crop(), Crop::new(16, 16, 0, 0));
        assert_eq!(OverscanPreset::Full284.crop_for_dimensions(320, 224), Crop::new(0, 0, 18, 18));
        assert_eq!(OverscanPreset::Full320.crop_for_dimensions(352, 224), Crop::new(0, 0, 16, 16));
    }
}
