//! Handheld LCD color correction, dark filter, and frame blending or ghosting.
//!
//! All processors in this crate operate in-place on packed 8-bit RGBA (`[R, G, B, A]`) frame
//! buffers with zero external dependencies and full `wasm32-unknown-unknown` compatibility.
//! When configured to `Off`, every transform returns immediately without allocating.

#![forbid(unsafe_code)]

/// Number of entries in a 15-bit RGB555 lookup table (`32 * 32 * 32`).
const LUT_LEN: usize = 32 * 32 * 32;

/// Maximum supported dark filter dimming percentage.
pub const MAX_DARK_FILTER_PERCENT: u8 = 50;

/// UI choice labels for the dark filter setting (0% to 50% in 10% steps).
pub const DARK_FILTER_CHOICES: &[&str] = &["Off", "10%", "20%", "30%", "40%", "50%"];

/// UI choice labels for standard handheld frame blending.
pub const BLEND_CHOICES: &[&str] = &["Off", "Simple (50:50)", "Smart", "LCD Ghosting"];

/// UI choice labels for Atari Lynx multi-frame LCD ghosting.
pub const LYNX_GHOSTING_CHOICES: &[&str] = &["Off", "2 Frames", "3 Frames", "4 Frames"];

/// UI choice labels for Game Boy Advance color correction profiles.
pub const GBA_COLOR_CHOICES: &[&str] = &["Off", "GBA (AGB-001)", "GBA SP (AGS-101)"];

/// UI choice labels for Game Boy Color correction profiles.
pub const GBC_COLOR_CHOICES: &[&str] =
    &["Off", "Balanced", "Boost Contrast", "Accurate", "Curves", "Reduce Contrast", "Low Contrast"];

/// UI choice labels for Nintendo DS color correction profiles.
pub const DS_COLOR_CHOICES: &[&str] = &["Off", "Nintendo DS"];

/// UI choice labels for WonderSwan color correction profiles.
pub const WONDERSWAN_COLOR_CHOICES: &[&str] = &["Off", "WonderSwan Color", "SwanCrystal"];

/// UI choice labels for Neo Geo Pocket Color correction profiles.
pub const NGPC_COLOR_CHOICES: &[&str] = &["Off", "Neo Geo Pocket Color"];

/// UI choice labels for Atari Lynx color correction profiles.
pub const LYNX_COLOR_CHOICES: &[&str] = &["Off", "Atari Lynx"];

/// UI choice labels for Sega Game Gear color correction profiles.
pub const GAME_GEAR_COLOR_CHOICES: &[&str] = &["Off", "Game Gear"];

/// Converts a [`DARK_FILTER_CHOICES`] index into a percentage in `0..=50`.
///
/// Out-of-range indices map to `0` (Off).
#[inline]
#[must_use]
pub const fn dark_filter_from_index(index: usize) -> u8 {
    match index {
        1 => 10,
        2 => 20,
        3 => 30,
        4 => 40,
        5 => 50,
        _ => 0,
    }
}

/// Handheld LCD color correction profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ColorProfile {
    /// Disabled: colors pass through untouched.
    #[default]
    Off,
    /// Original reflective Game Boy Advance (AGB-001) TFT LCD.
    GbaAgb,
    /// Backlit Game Boy Advance SP (AGS-101) LCD.
    GbaSp,
    /// Game Boy Color balanced correction profile.
    GbcBalanced,
    /// Game Boy Color correction with boosted contrast.
    GbcBoostContrast,
    /// Game Boy Color accurate reflective TFT LCD profile.
    GbcAccurate,
    /// Game Boy Color correction with gentler highlight/shadow curves.
    GbcCurves,
    /// Game Boy Color correction with reduced contrast.
    GbcReduceContrast,
    /// Game Boy Color correction with low contrast for dim viewing.
    GbcLowContrast,
    /// Nintendo DS LCD profile.
    Ds,
    /// Bandai WonderSwan Color reflective TFT LCD profile.
    WonderSwanColor,
    /// Bandai SwanCrystal TFT LCD profile.
    SwanCrystal,
    /// SNK Neo Geo Pocket Color reflective TFT LCD profile.
    NeoGeoPocketColor,
    /// Atari Lynx passive-matrix color LCD profile.
    Lynx,
    /// Sega Game Gear backlit color LCD profile.
    GameGear,
}

impl ColorProfile {
    /// All profile choice labels in [`Self::from_index`] order.
    pub const ALL_CHOICES: &[&str] = &[
        "Off",
        "GBA (AGB-001)",
        "GBA SP (AGS-101)",
        "GBC Balanced",
        "GBC Boost Contrast",
        "GBC Accurate",
        "GBC Curves",
        "GBC Reduce Contrast",
        "GBC Low Contrast",
        "Nintendo DS",
        "WonderSwan Color",
        "SwanCrystal",
        "Neo Geo Pocket Color",
        "Atari Lynx",
        "Game Gear",
    ];

    /// GBA family choice labels.
    pub const GBA_CHOICES: &[&str] = GBA_COLOR_CHOICES;

    /// GBC family choice labels.
    pub const GBC_CHOICES: &[&str] = GBC_COLOR_CHOICES;

    /// Nintendo DS choice labels.
    pub const DS_CHOICES: &[&str] = DS_COLOR_CHOICES;

    /// WonderSwan family choice labels.
    pub const WONDERSWAN_CHOICES: &[&str] = WONDERSWAN_COLOR_CHOICES;

    /// Neo Geo Pocket Color choice labels.
    pub const NGPC_CHOICES: &[&str] = NGPC_COLOR_CHOICES;

    /// Atari Lynx choice labels.
    pub const LYNX_CHOICES: &[&str] = LYNX_COLOR_CHOICES;

    /// Sega Game Gear choice labels.
    pub const GAME_GEAR_CHOICES: &[&str] = GAME_GEAR_COLOR_CHOICES;

    /// Maps a global profile index (matching [`Self::ALL_CHOICES`]) to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::GbaAgb,
            2 => Self::GbaSp,
            3 => Self::GbcBalanced,
            4 => Self::GbcBoostContrast,
            5 => Self::GbcAccurate,
            6 => Self::GbcCurves,
            7 => Self::GbcReduceContrast,
            8 => Self::GbcLowContrast,
            9 => Self::Ds,
            10 => Self::WonderSwanColor,
            11 => Self::SwanCrystal,
            12 => Self::NeoGeoPocketColor,
            13 => Self::Lynx,
            14 => Self::GameGear,
            _ => Self::Off,
        }
    }

    /// Maps a [`GBA_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_gba_index(index: usize) -> Self {
        match index {
            1 => Self::GbaAgb,
            2 => Self::GbaSp,
            _ => Self::Off,
        }
    }

    /// Maps a [`GBC_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_gbc_index(index: usize) -> Self {
        match index {
            1 => Self::GbcBalanced,
            2 => Self::GbcBoostContrast,
            3 => Self::GbcAccurate,
            4 => Self::GbcCurves,
            5 => Self::GbcReduceContrast,
            6 => Self::GbcLowContrast,
            _ => Self::Off,
        }
    }

    /// Maps a [`DS_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_ds_index(index: usize) -> Self {
        match index {
            1 => Self::Ds,
            _ => Self::Off,
        }
    }

    /// Maps a [`WONDERSWAN_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_wonderswan_index(index: usize) -> Self {
        match index {
            1 => Self::WonderSwanColor,
            2 => Self::SwanCrystal,
            _ => Self::Off,
        }
    }

    /// Maps a [`NGPC_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_ngpc_index(index: usize) -> Self {
        match index {
            1 => Self::NeoGeoPocketColor,
            _ => Self::Off,
        }
    }

    /// Maps a [`LYNX_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_lynx_index(index: usize) -> Self {
        match index {
            1 => Self::Lynx,
            _ => Self::Off,
        }
    }

    /// Maps a [`GAME_GEAR_COLOR_CHOICES`] index to a [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn from_game_gear_index(index: usize) -> Self {
        match index {
            1 => Self::GameGear,
            _ => Self::Off,
        }
    }

    /// Returns `true` if this profile performs no color correction.
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }
}

/// Parameters defining a monotonic LCD color response transform.
#[derive(Clone, Copy)]
struct ProfileParams {
    /// Input gamma exponent modeling the native handheld panel response.
    input_gamma: f64,
    /// Output display gamma exponent (typically standard sRGB 2.2).
    output_gamma: f64,
    /// 3x3 non-negative RGB mixing matrix (rows sum to <= 1.0).
    matrix: [[f64; 3]; 3],
    /// Output luminance scale in `(0.0, 1.0]`.
    luminance: f64,
    /// Mild monotonic contrast curve blend (0.0 = linear, >0 = S-curve boost, <0 = gentle compression).
    curve: f64,
}

impl ProfileParams {
    const fn for_profile(profile: ColorProfile) -> Self {
        match profile {
            ColorProfile::Off => Self {
                input_gamma: 2.2,
                output_gamma: 2.2,
                matrix: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                luminance: 1.0,
                curve: 0.0,
            },
            // Original AGB-001 reflective TFT: high panel gamma and strong green/blue crosstalk.
            ColorProfile::GbaAgb => Self {
                input_gamma: 3.6,
                output_gamma: 2.2,
                matrix: [[0.82, 0.125, 0.055], [0.09, 0.72, 0.19], [0.08, 0.18, 0.74]],
                luminance: 0.94,
                curve: 0.0,
            },
            // AGS-101 backlit TFT: punchier than AGB-001, slightly warmer and less extreme gamma.
            ColorProfile::GbaSp => Self {
                input_gamma: 2.7,
                output_gamma: 2.2,
                matrix: [[0.89, 0.08, 0.03], [0.05, 0.84, 0.11], [0.04, 0.10, 0.86]],
                luminance: 0.97,
                curve: 0.0,
            },
            // GBC Balanced: comfortable sRGB rendition of reflective GBC primaries.
            ColorProfile::GbcBalanced => Self {
                input_gamma: 2.8,
                output_gamma: 2.2,
                matrix: [[0.83, 0.12, 0.05], [0.08, 0.76, 0.16], [0.06, 0.15, 0.79]],
                luminance: 0.96,
                curve: 0.0,
            },
            // GBC Boost Contrast: preserves bright highlights and deepens shadows.
            ColorProfile::GbcBoostContrast => Self {
                input_gamma: 2.6,
                output_gamma: 2.2,
                matrix: [[0.85, 0.10, 0.05], [0.07, 0.78, 0.15], [0.05, 0.13, 0.82]],
                luminance: 0.98,
                curve: 0.25,
            },
            // GBC Accurate: faithful high-gamma reflective TFT gamut.
            ColorProfile::GbcAccurate => Self {
                input_gamma: 3.2,
                output_gamma: 2.2,
                matrix: [[0.79, 0.14, 0.07], [0.10, 0.71, 0.19], [0.08, 0.18, 0.74]],
                luminance: 0.93,
                curve: 0.0,
            },
            // GBC Curves: lifted midtones with gentle S-curve roll-off.
            ColorProfile::GbcCurves => Self {
                input_gamma: 2.5,
                output_gamma: 2.2,
                matrix: [[0.82, 0.13, 0.05], [0.09, 0.75, 0.16], [0.07, 0.16, 0.77]],
                luminance: 0.97,
                curve: 0.15,
            },
            // GBC Reduce Contrast: softened highlights and raised shadow floor feel.
            ColorProfile::GbcReduceContrast => Self {
                input_gamma: 2.35,
                output_gamma: 2.2,
                matrix: [[0.80, 0.13, 0.07], [0.09, 0.74, 0.17], [0.08, 0.17, 0.75]],
                luminance: 0.92,
                curve: -0.15,
            },
            // GBC Low Contrast: muted contrast profile.
            ColorProfile::GbcLowContrast => Self {
                input_gamma: 2.25,
                output_gamma: 2.2,
                matrix: [[0.78, 0.14, 0.08], [0.10, 0.72, 0.18], [0.09, 0.18, 0.73]],
                luminance: 0.88,
                curve: -0.25,
            },
            // Nintendo DS: moderately warm TFT primaries.
            ColorProfile::Ds => Self {
                input_gamma: 2.65,
                output_gamma: 2.2,
                matrix: [[0.88, 0.09, 0.03], [0.05, 0.83, 0.12], [0.04, 0.11, 0.85]],
                luminance: 0.96,
                curve: 0.0,
            },
            // WonderSwan Color: passive/reflective FSTN-like desaturated gamut.
            ColorProfile::WonderSwanColor => Self {
                input_gamma: 3.1,
                output_gamma: 2.2,
                matrix: [[0.77, 0.15, 0.08], [0.11, 0.70, 0.19], [0.09, 0.19, 0.72]],
                luminance: 0.92,
                curve: 0.0,
            },
            // SwanCrystal: sharper active-matrix TFT, higher saturation than WSC.
            ColorProfile::SwanCrystal => Self {
                input_gamma: 2.6,
                output_gamma: 2.2,
                matrix: [[0.86, 0.10, 0.04], [0.06, 0.81, 0.13], [0.05, 0.12, 0.83]],
                luminance: 0.96,
                curve: 0.0,
            },
            // Neo Geo Pocket Color: reflective TFT with crisp primary separation.
            ColorProfile::NeoGeoPocketColor => Self {
                input_gamma: 2.9,
                output_gamma: 2.2,
                matrix: [[0.81, 0.13, 0.06], [0.09, 0.74, 0.17], [0.07, 0.16, 0.77]],
                luminance: 0.94,
                curve: 0.0,
            },
            // Atari Lynx: backlit passive-matrix LCD with warm/soft contrast.
            ColorProfile::Lynx => Self {
                input_gamma: 2.75,
                output_gamma: 2.2,
                matrix: [[0.84, 0.11, 0.05], [0.09, 0.77, 0.14], [0.06, 0.16, 0.78]],
                luminance: 0.93,
                curve: 0.0,
            },
            // Sega Game Gear: wide-gamut backlit LCD with slight green/red warmth.
            ColorProfile::GameGear => Self {
                input_gamma: 2.6,
                output_gamma: 2.2,
                matrix: [[0.86, 0.10, 0.04], [0.07, 0.80, 0.13], [0.05, 0.14, 0.81]],
                luminance: 0.96,
                curve: 0.0,
            },
        }
    }
}

/// Monotonic curve adjustment on `[0.0, 1.0]`.
///
/// For `amount` in `[-0.3, 0.3]`, the smoothstep blend `x + amount * (3x^2 - 2x^3 - x)` has
/// derivative `1 + amount * (6x - 6x^2 - 1)` which stays strictly positive on `[0.0, 1.0]`.
#[inline]
fn apply_monotonic_curve(x: f64, amount: f64) -> f64 {
    if amount == 0.0 {
        return x;
    }
    let smooth = x * x * (3.0 - 2.0 * x);
    (x + amount * (smooth - x)).clamp(0.0, 1.0)
}

/// Fast 15-bit RGB555 LUT-backed handheld LCD color corrector with optional dark filter.
///
/// The 96 KiB lookup table is allocated lazily only when `profile != ColorProfile::Off`.
/// When `profile == ColorProfile::Off` and `dark_filter == 0`, [`Self::apply_rgba`] returns
/// immediately with zero allocations and zero pixel touches.
#[derive(Debug, Clone)]
pub struct LcdColorCorrector {
    profile: ColorProfile,
    dark_filter: u8,
    lut: Vec<[u8; 3]>,
    lut_profile: ColorProfile,
    lut_dark_filter: u8,
}

impl Default for LcdColorCorrector {
    fn default() -> Self {
        Self::new()
    }
}

impl LcdColorCorrector {
    /// Creates a new color corrector initialized to [`ColorProfile::Off`] and `0%` dark filter.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            profile: ColorProfile::Off,
            dark_filter: 0,
            lut: Vec::new(),
            lut_profile: ColorProfile::Off,
            lut_dark_filter: 0,
        }
    }

    /// Creates a new color corrector configured with a profile and dark filter percentage (`0..=50`).
    ///
    /// The LUT is still built lazily on the first [`Self::apply_rgba`] call when needed.
    #[must_use]
    pub const fn with_settings(profile: ColorProfile, dark_filter_percent: u8) -> Self {
        let clamped = if dark_filter_percent > MAX_DARK_FILTER_PERCENT {
            MAX_DARK_FILTER_PERCENT
        } else {
            dark_filter_percent
        };
        Self {
            profile,
            dark_filter: clamped,
            lut: Vec::new(),
            lut_profile: ColorProfile::Off,
            lut_dark_filter: 0,
        }
    }

    /// Returns the active [`ColorProfile`].
    #[inline]
    #[must_use]
    pub const fn profile(&self) -> ColorProfile {
        self.profile
    }

    /// Returns the active dark filter percentage (`0..=50`).
    #[inline]
    #[must_use]
    pub const fn dark_filter(&self) -> u8 {
        self.dark_filter
    }

    /// Sets the active [`ColorProfile`].
    #[inline]
    pub fn set_profile(&mut self, profile: ColorProfile) {
        self.profile = profile;
    }

    /// Sets the dark filter dimming percentage (clamped to `0..=50`).
    #[inline]
    pub fn set_dark_filter(&mut self, percent: u8) {
        self.dark_filter = percent.min(MAX_DARK_FILTER_PERCENT);
    }

    /// Configures both the color profile and dark filter percentage (`0..=50`).
    #[inline]
    pub fn configure(&mut self, profile: ColorProfile, dark_filter_percent: u8) {
        self.profile = profile;
        self.dark_filter = dark_filter_percent.min(MAX_DARK_FILTER_PERCENT);
    }

    /// Returns `true` if neither color correction nor dark filter is active.
    #[inline]
    #[must_use]
    pub const fn is_off(&self) -> bool {
        self.profile.is_off() && self.dark_filter == 0
    }

    /// Returns `true` if the internal 96 KiB LUT is currently allocated.
    #[inline]
    #[must_use]
    pub fn has_lut(&self) -> bool {
        self.lut.len() == LUT_LEN
    }

    /// Ensures the 32x32x32 RGB555 LUT matches the current profile and dark filter.
    fn ensure_lut(&mut self) {
        if self.lut.len() == LUT_LEN
            && self.lut_profile == self.profile
            && self.lut_dark_filter == self.dark_filter
        {
            return;
        }

        let params = ProfileParams::for_profile(self.profile);
        let inv_out_gamma = 1.0 / params.output_gamma;
        let dark_scale = f64::from(100 - self.dark_filter) / 100.0;

        // Precompute input gamma curve for all 32 5-bit channel levels.
        let mut linear_in = [0.0f64; 32];
        for (i, slot) in linear_in.iter_mut().enumerate() {
            let n = (i as f64) / 31.0;
            *slot = n.powf(params.input_gamma);
        }

        if self.lut.len() != LUT_LEN {
            self.lut.resize(LUT_LEN, [0; 3]);
        }

        let m = params.matrix;
        for (r5, &rl) in linear_in.iter().enumerate() {
            let r_base = r5 << 10;
            for (g5, &gl) in linear_in.iter().enumerate() {
                let rg_base = r_base | (g5 << 5);
                for (b5, &bl) in linear_in.iter().enumerate() {
                    let lr = (m[0][0] * rl + m[0][1] * gl + m[0][2] * bl).clamp(0.0, 1.0);
                    let lg = (m[1][0] * rl + m[1][1] * gl + m[1][2] * bl).clamp(0.0, 1.0);
                    let lb = (m[2][0] * rl + m[2][1] * gl + m[2][2] * bl).clamp(0.0, 1.0);

                    let sr = apply_monotonic_curve(lr.powf(inv_out_gamma), params.curve)
                        * params.luminance
                        * dark_scale;
                    let sg = apply_monotonic_curve(lg.powf(inv_out_gamma), params.curve)
                        * params.luminance
                        * dark_scale;
                    let sb = apply_monotonic_curve(lb.powf(inv_out_gamma), params.curve)
                        * params.luminance
                        * dark_scale;

                    self.lut[rg_base | b5] = [
                        (sr.clamp(0.0, 1.0) * 255.0).round() as u8,
                        (sg.clamp(0.0, 1.0) * 255.0).round() as u8,
                        (sb.clamp(0.0, 1.0) * 255.0).round() as u8,
                    ];
                }
            }
        }

        self.lut_profile = self.profile;
        self.lut_dark_filter = self.dark_filter;
    }

    /// Applies LCD color correction and/or dark filter to an RGBA8 frame buffer in place.
    ///
    /// When `profile == ColorProfile::Off` and `dark_filter == 0`, returns immediately without
    /// allocating or touching `rgba`. Alpha is preserved as `255` when active.
    pub fn apply_rgba(&mut self, rgba: &mut [u8]) {
        if self.profile == ColorProfile::Off && self.dark_filter == 0 {
            return;
        }

        // Dark filter only: exact 8-bit integer scaling with zero LUT allocation.
        if self.profile == ColorProfile::Off {
            let scale = u16::from(100 - self.dark_filter);
            for px in rgba.as_chunks_mut::<4>().0 {
                px[0] = ((u16::from(px[0]) * scale + 50) / 100) as u8;
                px[1] = ((u16::from(px[1]) * scale + 50) / 100) as u8;
                px[2] = ((u16::from(px[2]) * scale + 50) / 100) as u8;
                px[3] = 255;
            }
            return;
        }

        self.ensure_lut();
        let lut = &self.lut;
        for px in rgba.as_chunks_mut::<4>().0 {
            let idx = (usize::from(px[0] >> 3) << 10)
                | (usize::from(px[1] >> 3) << 5)
                | usize::from(px[2] >> 3);
            let mapped = lut[idx];
            px[0] = mapped[0];
            px[1] = mapped[1];
            px[2] = mapped[2];
            px[3] = 255;
        }
    }
}

/// Frame blending / LCD ghosting mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum BlendMode {
    /// Disabled: frames pass through untouched with zero allocations.
    #[default]
    Off,
    /// Exact 50:50 average of the current and previous raw frames.
    Simple,
    /// Smart flicker blender: blends alternating frame-to-frame flashes while keeping moving
    /// edges and static pixels sharp.
    Smart,
    /// Exponential LCD persistence ghosting (50% previous + 50% current).
    LcdGhosting,
    /// 2-frame equivalent exponential LCD ghosting (50% previous + 50% current).
    LcdGhosting2,
    /// 3-frame equivalent exponential LCD ghosting (67% previous + 33% current).
    LcdGhosting3,
    /// 4-frame equivalent exponential LCD ghosting (75% previous + 25% current).
    LcdGhosting4,
}

impl BlendMode {
    /// Maps a global mode index (`0..=6`) to a [`BlendMode`].
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Simple,
            2 => Self::Smart,
            3 => Self::LcdGhosting,
            4 => Self::LcdGhosting2,
            5 => Self::LcdGhosting3,
            6 => Self::LcdGhosting4,
            _ => Self::Off,
        }
    }

    /// Maps a [`BLEND_CHOICES`] index to a [`BlendMode`].
    #[inline]
    #[must_use]
    pub const fn from_blend_index(index: usize) -> Self {
        match index {
            1 => Self::Simple,
            2 => Self::Smart,
            3 => Self::LcdGhosting,
            _ => Self::Off,
        }
    }

    /// Maps a [`LYNX_GHOSTING_CHOICES`] index to a [`BlendMode`].
    #[inline]
    #[must_use]
    pub const fn from_lynx_index(index: usize) -> Self {
        match index {
            1 => Self::LcdGhosting2,
            2 => Self::LcdGhosting3,
            3 => Self::LcdGhosting4,
            _ => Self::Off,
        }
    }

    /// Returns `true` if blending is disabled.
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Returns `(prev_weight, denominator)` for exponential ghosting modes, or `None` otherwise.
    #[inline]
    #[must_use]
    pub const fn ghosting_weight(self) -> Option<(u16, u16)> {
        match self {
            Self::LcdGhosting | Self::LcdGhosting2 => Some((1, 2)),
            Self::LcdGhosting3 => Some((2, 3)),
            Self::LcdGhosting4 => Some((3, 4)),
            Self::Off | Self::Simple | Self::Smart => None,
        }
    }
}

/// Pixel channel difference threshold used by [`BlendMode::Smart`] to distinguish alternating
/// flicker from steady pixels and moving sprites.
const SMART_FLICKER_THRESHOLD: u8 = 16;

/// Stateful frame blender and LCD ghosting processor for RGBA8 frames.
///
/// Allocates no memory while [`BlendMode::Off`] is used.
#[derive(Debug, Clone, Default)]
pub struct FrameBlender {
    prev: Vec<u8>,
    prev2: Vec<u8>,
    last_mode: BlendMode,
}

impl FrameBlender {
    /// Creates a new frame blender with empty history buffers.
    #[must_use]
    pub const fn new() -> Self {
        Self { prev: Vec::new(), prev2: Vec::new(), last_mode: BlendMode::Off }
    }

    /// Clears stored frame history (call on game reset or state load).
    pub fn reset(&mut self) {
        self.prev.clear();
        self.prev2.clear();
        self.last_mode = BlendMode::Off;
    }

    /// Returns `true` if any internal frame history is currently stored.
    #[inline]
    #[must_use]
    pub fn has_history(&self) -> bool {
        !self.prev.is_empty() || !self.prev2.is_empty()
    }

    /// Applies the requested [`BlendMode`] to `rgba` in place.
    ///
    /// When `mode == BlendMode::Off`, returns immediately without allocating (and clears any
    /// previously cached history).
    pub fn apply_rgba(&mut self, rgba: &mut [u8], mode: BlendMode) {
        if mode == BlendMode::Off {
            if !self.prev.is_empty() {
                self.prev.clear();
            }
            if !self.prev2.is_empty() {
                self.prev2.clear();
            }
            self.last_mode = BlendMode::Off;
            return;
        }

        if rgba.is_empty() {
            return;
        }

        // Switching between raw-frame history and exponential persistence resets history cleanly.
        let mode_family_changed = self.last_mode != mode
            && !(self.last_mode.ghosting_weight().is_some() && mode.ghosting_weight().is_some());
        if mode_family_changed {
            self.prev.clear();
            self.prev2.clear();
        }
        self.last_mode = mode;

        match mode {
            BlendMode::Off => {}
            BlendMode::Simple => self.apply_simple(rgba),
            BlendMode::Smart => self.apply_smart(rgba),
            BlendMode::LcdGhosting
            | BlendMode::LcdGhosting2
            | BlendMode::LcdGhosting3
            | BlendMode::LcdGhosting4 => {
                if let Some((prev_w, denom)) = mode.ghosting_weight() {
                    self.apply_ghosting(rgba, prev_w, denom);
                }
            }
        }
    }

    fn apply_simple(&mut self, rgba: &mut [u8]) {
        if self.prev.len() != rgba.len() {
            self.prev.clear();
            self.prev.extend_from_slice(rgba);
            for px in self.prev.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            return;
        }

        for (cur, prev) in
            rgba.as_chunks_mut::<4>().0.iter_mut().zip(self.prev.as_chunks_mut::<4>().0.iter_mut())
        {
            let (r, g, b) = (cur[0], cur[1], cur[2]);
            cur[0] = ((u16::from(r) + u16::from(prev[0]) + 1) >> 1) as u8;
            cur[1] = ((u16::from(g) + u16::from(prev[1]) + 1) >> 1) as u8;
            cur[2] = ((u16::from(b) + u16::from(prev[2]) + 1) >> 1) as u8;
            cur[3] = 255;

            prev[0] = r;
            prev[1] = g;
            prev[2] = b;
            prev[3] = 255;
        }
    }

    fn apply_smart(&mut self, rgba: &mut [u8]) {
        if self.prev.len() != rgba.len() {
            self.prev.clear();
            self.prev.extend_from_slice(rgba);
            self.prev2.clear();
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            return;
        }

        if self.prev2.len() != rgba.len() {
            // Second frame: record prev2 <- prev and prev <- cur without guessing alternation yet.
            self.prev2.clear();
            self.prev2.extend_from_slice(&self.prev);
            self.prev.copy_from_slice(rgba);
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            return;
        }

        for ((cur, prev), prev2) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(self.prev.as_chunks_mut::<4>().0.iter_mut())
            .zip(self.prev2.as_chunks_mut::<4>().0.iter_mut())
        {
            let (cr, cg, cb) = (cur[0], cur[1], cur[2]);
            let (pr, pg, pb) = (prev[0], prev[1], prev[2]);
            let (p2r, p2g, p2b) = (prev2[0], prev2[1], prev2[2]);

            let diff_prev = cr.abs_diff(pr).max(cg.abs_diff(pg)).max(cb.abs_diff(pb));
            let diff_prev2 = cr.abs_diff(p2r).max(cg.abs_diff(p2g)).max(cb.abs_diff(p2b));

            // Alternating A -> B -> A flicker: current matches two frames ago, differs from last.
            if diff_prev > SMART_FLICKER_THRESHOLD && diff_prev2 <= SMART_FLICKER_THRESHOLD {
                cur[0] = ((u16::from(cr) + u16::from(pr) + 1) >> 1) as u8;
                cur[1] = ((u16::from(cg) + u16::from(pg) + 1) >> 1) as u8;
                cur[2] = ((u16::from(cb) + u16::from(pb) + 1) >> 1) as u8;
            }
            cur[3] = 255;

            prev2[0] = pr;
            prev2[1] = pg;
            prev2[2] = pb;
            prev2[3] = 255;

            prev[0] = cr;
            prev[1] = cg;
            prev[2] = cb;
            prev[3] = 255;
        }
    }

    fn apply_ghosting(&mut self, rgba: &mut [u8], prev_weight: u16, denom: u16) {
        let cur_weight = denom - prev_weight;

        if self.prev.len() != rgba.len() {
            self.prev.clear();
            self.prev.extend_from_slice(rgba);
            for px in self.prev.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
            return;
        }

        let round_up = denom - 1;
        for (cur, prev) in
            rgba.as_chunks_mut::<4>().0.iter_mut().zip(self.prev.as_chunks_mut::<4>().0.iter_mut())
        {
            for (cur_c, prev_c) in cur[..3].iter_mut().zip(&mut prev[..3]) {
                let cv = u16::from(*cur_c);
                let pv = u16::from(*prev_c);
                let bias = if cv > pv { round_up } else { 0 };
                let out = ((cv * cur_weight + pv * prev_weight + bias) / denom) as u8;
                *cur_c = out;
                *prev_c = out;
            }
            cur[3] = 255;
            prev[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn color_corrector_off_is_zero_cost_noop() {
        let mut cc = LcdColorCorrector::new();
        let original = [12, 34, 56, 128, 250, 10, 99, 0];
        let mut buf = original;

        cc.apply_rgba(&mut buf);

        assert_eq!(buf, original);
        assert!(!cc.has_lut());
    }

    #[test]
    fn dark_filter_dims_proportionally_without_lut() {
        let mut cc = LcdColorCorrector::with_settings(ColorProfile::Off, 50);
        let mut buf = [200, 100, 50, 120, 255, 0, 20, 255];

        cc.apply_rgba(&mut buf);

        assert!(!cc.has_lut());
        assert_eq!(buf, [100, 50, 25, 255, 128, 0, 10, 255]);
    }

    #[test]
    fn all_profiles_are_monotonic_and_preserve_alpha() {
        let profiles = [
            ColorProfile::GbaAgb,
            ColorProfile::GbaSp,
            ColorProfile::GbcBalanced,
            ColorProfile::GbcBoostContrast,
            ColorProfile::GbcAccurate,
            ColorProfile::GbcCurves,
            ColorProfile::GbcReduceContrast,
            ColorProfile::GbcLowContrast,
            ColorProfile::Ds,
            ColorProfile::WonderSwanColor,
            ColorProfile::SwanCrystal,
            ColorProfile::NeoGeoPocketColor,
            ColorProfile::Lynx,
            ColorProfile::GameGear,
        ];

        for profile in profiles {
            let mut cc = LcdColorCorrector::with_settings(profile, 0);
            let mut prev = [0u8; 3];
            for step in 0..32u8 {
                let v = (step << 3) | (step >> 2);
                let mut px = [v, v, v, 42];
                cc.apply_rgba(&mut px);
                assert_eq!(px[3], 255, "alpha must be 255 for {profile:?}");
                assert!(
                    px[0] >= prev[0] && px[1] >= prev[1] && px[2] >= prev[2],
                    "non-monotonic output for {profile:?} at step {step}: prev={prev:?}, cur={px:?}"
                );
                prev = [px[0], px[1], px[2]];
            }
            assert!(cc.has_lut());
            // Pure black stays pure black.
            let mut black = [0, 0, 0, 255];
            cc.apply_rgba(&mut black);
            assert_eq!(black, [0, 0, 0, 255]);
            // Pure white stays bright and non-zero.
            let mut white = [255, 255, 255, 255];
            cc.apply_rgba(&mut white);
            assert!(white[0] >= 200 && white[1] >= 200 && white[2] >= 200);
        }
    }

    #[test]
    fn color_profile_plus_dark_filter_dims_output() {
        let mut bright = LcdColorCorrector::with_settings(ColorProfile::GbaAgb, 0);
        let mut dim = LcdColorCorrector::with_settings(ColorProfile::GbaAgb, 40);

        let mut p1 = [248, 128, 64, 255];
        let mut p2 = p1;
        bright.apply_rgba(&mut p1);
        dim.apply_rgba(&mut p2);

        assert!(p2[0] < p1[0] && p2[1] < p1[1] && p2[2] < p1[2]);
    }

    #[test]
    fn choice_index_helpers_round_trip() {
        assert_eq!(dark_filter_from_index(0), 0);
        assert_eq!(dark_filter_from_index(3), 30);
        assert_eq!(dark_filter_from_index(5), 50);
        assert_eq!(dark_filter_from_index(99), 0);

        assert_eq!(ColorProfile::from_gba_index(1), ColorProfile::GbaAgb);
        assert_eq!(ColorProfile::from_gba_index(2), ColorProfile::GbaSp);
        assert_eq!(ColorProfile::from_gbc_index(3), ColorProfile::GbcAccurate);
        assert_eq!(ColorProfile::from_ds_index(1), ColorProfile::Ds);
        assert_eq!(ColorProfile::from_wonderswan_index(2), ColorProfile::SwanCrystal);
        assert_eq!(ColorProfile::from_ngpc_index(1), ColorProfile::NeoGeoPocketColor);
        assert_eq!(ColorProfile::from_lynx_index(1), ColorProfile::Lynx);
        assert_eq!(ColorProfile::from_game_gear_index(1), ColorProfile::GameGear);

        assert_eq!(BlendMode::from_blend_index(2), BlendMode::Smart);
        assert_eq!(BlendMode::from_lynx_index(3), BlendMode::LcdGhosting4);
    }

    #[test]
    fn frame_blender_off_is_zero_cost_noop() {
        let mut blender = FrameBlender::new();
        let original = [10, 20, 30, 40];
        let mut buf = original;

        blender.apply_rgba(&mut buf, BlendMode::Off);

        assert_eq!(buf, original);
        assert!(!blender.has_history());
    }

    #[test]
    fn frame_blender_simple_averages_two_raw_frames() {
        let mut blender = FrameBlender::new();

        let mut f1 = [200, 0, 100, 255];
        blender.apply_rgba(&mut f1, BlendMode::Simple);
        assert_eq!(f1, [200, 0, 100, 255]);

        let mut f2 = [0, 200, 100, 255];
        blender.apply_rgba(&mut f2, BlendMode::Simple);
        assert_eq!(f2, [100, 100, 100, 255]);

        // Third frame identical to f2 should blend raw f2 + raw f3 -> pure f2 (no lingering f1).
        let mut f3 = [0, 200, 100, 255];
        blender.apply_rgba(&mut f3, BlendMode::Simple);
        assert_eq!(f3, [0, 200, 100, 255]);
    }

    #[test]
    fn frame_blender_smart_blends_flicker_but_keeps_moving_edges_sharp() {
        let mut blender = FrameBlender::new();

        // Pixel 0: alternating flicker (0 -> 200 -> 0 -> 200).
        // Pixel 1: steady pixel (80 -> 80 -> 80 -> 80).
        // Pixel 2: leading edge of a moving sprite (0 -> 0 -> 200 -> 200).
        let mut f1 = [0, 0, 0, 255, 80, 80, 80, 255, 0, 0, 0, 255];
        let mut f2 = [200, 200, 200, 255, 80, 80, 80, 255, 0, 0, 0, 255];
        let mut f3 = [0, 0, 0, 255, 80, 80, 80, 255, 200, 200, 200, 255];
        let mut f4 = [200, 200, 200, 255, 80, 80, 80, 255, 200, 200, 200, 255];

        blender.apply_rgba(&mut f1, BlendMode::Smart);
        blender.apply_rgba(&mut f2, BlendMode::Smart);
        blender.apply_rgba(&mut f3, BlendMode::Smart);

        // Pixel 0 alternated 0 -> 200 -> 0: blended to 100.
        assert_eq!(&f3[0..4], &[100, 100, 100, 255]);
        // Pixel 1 stayed steady at 80.
        assert_eq!(&f3[4..8], &[80, 80, 80, 255]);
        // Pixel 2 moved 0 -> 0 -> 200: stays sharp at 200.
        assert_eq!(&f3[8..12], &[200, 200, 200, 255]);

        blender.apply_rgba(&mut f4, BlendMode::Smart);
        // Pixel 0 continues alternating 200 -> 0 -> 200: stays smoothly blended at 100.
        assert_eq!(&f4[0..4], &[100, 100, 100, 255]);
        assert_eq!(&f4[8..12], &[200, 200, 200, 255]);
    }

    #[test]
    fn frame_blender_ghosting_decays_exponentially_by_weight() {
        let mut g2 = FrameBlender::new();
        let mut g3 = FrameBlender::new();
        let mut g4 = FrameBlender::new();

        let f1 = [240, 240, 240, 255];
        let mut s2 = f1;
        let mut s3 = f1;
        let mut s4 = f1;
        g2.apply_rgba(&mut s2, BlendMode::LcdGhosting2);
        g3.apply_rgba(&mut s3, BlendMode::LcdGhosting3);
        g4.apply_rgba(&mut s4, BlendMode::LcdGhosting4);

        let mut b2 = [0, 0, 0, 255];
        let mut b3 = [0, 0, 0, 255];
        let mut b4 = [0, 0, 0, 255];
        g2.apply_rgba(&mut b2, BlendMode::LcdGhosting2);
        g3.apply_rgba(&mut b3, BlendMode::LcdGhosting3);
        g4.apply_rgba(&mut b4, BlendMode::LcdGhosting4);

        // 240 * 1/2 = 120, 240 * 2/3 = 160, 240 * 3/4 = 180.
        assert_eq!(b2[0], 120);
        assert_eq!(b3[0], 160);
        assert_eq!(b4[0], 180);

        // Next black frame continues decaying exponentially.
        let mut b2_next = [0, 0, 0, 255];
        g2.apply_rgba(&mut b2_next, BlendMode::LcdGhosting2);
        assert_eq!(b2_next[0], 60);

        // Reset clears history so next frame is untouched.
        g2.reset();
        assert!(!g2.has_history());
        let mut after_reset = [0, 0, 0, 255];
        g2.apply_rgba(&mut after_reset, BlendMode::LcdGhosting2);
        assert_eq!(after_reset[0], 0);
    }
}
