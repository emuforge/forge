//! CRT phosphor persistence and bright-flash decay for packed RGBA8 frame buffers.
//!
//! Designed for flicker-heavy 30 Hz games (such as Atari 2600 / Stella) and vector CRT displays.
//! Zero external dependencies, `wasm32-unknown-unknown` compatible, and a strict zero-cost no-op
//! when blend percentage is `0` (`Off`).

#![forbid(unsafe_code)]

/// Maximum allowed phosphor persistence percentage (`99%`).
pub const MAX_BLEND_PERCENT: u8 = 99;

/// UI choice labels for standard CRT phosphor persistence presets.
pub const CHOICES: &[&str] = &["Off", "Simple (50%)", "60% (Stella)", "65%", "75%", "85%", "95%"];

/// Named CRT phosphor persistence presets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PhosphorMode {
    /// Disabled: frames pass through untouched with zero allocations.
    #[default]
    Off,
    /// 50% persistence blend.
    Simple50,
    /// 60% persistence blend (classic Stella default for Atari 2600).
    Stella60,
    /// 65% persistence blend.
    Percent65,
    /// 75% persistence blend.
    Percent75,
    /// 85% persistence blend.
    Percent85,
    /// 95% long-tail phosphor persistence (vector / long-persistence CRT).
    Percent95,
    /// Custom persistence percentage in `0..=99`.
    Custom(u8),
}

impl PhosphorMode {
    /// UI choice labels matching [`Self::from_index`].
    pub const CHOICES: &[&str] = CHOICES;

    /// Maps a [`CHOICES`] index (`0..=6`) to a [`PhosphorMode`].
    ///
    /// Out-of-range indices map to [`Self::Off`].
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Simple50,
            2 => Self::Stella60,
            3 => Self::Percent65,
            4 => Self::Percent75,
            5 => Self::Percent85,
            6 => Self::Percent95,
            _ => Self::Off,
        }
    }

    /// Returns the persistence percentage (`0..=99`) for this mode.
    #[inline]
    #[must_use]
    pub const fn blend_percent(self) -> u8 {
        match self {
            Self::Off => 0,
            Self::Simple50 => 50,
            Self::Stella60 => 60,
            Self::Percent65 => 65,
            Self::Percent75 => 75,
            Self::Percent85 => 85,
            Self::Percent95 => 95,
            Self::Custom(p) => {
                if p > MAX_BLEND_PERCENT {
                    MAX_BLEND_PERCENT
                } else {
                    p
                }
            }
        }
    }

    /// Converts this mode into a [`PhosphorBlend`].
    #[inline]
    #[must_use]
    pub const fn to_blend(self) -> PhosphorBlend {
        PhosphorBlend::new(self.blend_percent())
    }

    /// Returns `true` if phosphor persistence is disabled (`0%`).
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        self.blend_percent() == 0
    }
}

/// Direct phosphor persistence percentage value in `0..=99` (`0` = Off).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct PhosphorBlend {
    percent: u8,
}

impl PhosphorBlend {
    /// Disabled phosphor persistence (`0%`).
    pub const OFF: Self = Self { percent: 0 };

    /// UI choice labels matching [`Self::from_index`].
    pub const CHOICES: &[&str] = CHOICES;

    /// Creates a new [`PhosphorBlend`], clamping `percent` to `0..=99`.
    #[inline]
    #[must_use]
    pub const fn new(percent: u8) -> Self {
        Self { percent: if percent > MAX_BLEND_PERCENT { MAX_BLEND_PERCENT } else { percent } }
    }

    /// Maps a [`CHOICES`] index (`0..=6`) to a [`PhosphorBlend`].
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        PhosphorMode::from_index(index).to_blend()
    }

    /// Returns the persistence percentage in `0..=99`.
    #[inline]
    #[must_use]
    pub const fn percent(self) -> u8 {
        self.percent
    }

    /// Returns `true` when `percent == 0`.
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        self.percent == 0
    }
}

impl From<PhosphorMode> for PhosphorBlend {
    #[inline]
    fn from(mode: PhosphorMode) -> Self {
        mode.to_blend()
    }
}

/// Stateful CRT phosphor persistence filter for RGBA8 frame buffers.
///
/// Holds no heap allocation while `blend_percent == 0`.
#[derive(Debug, Clone, Default)]
pub struct PhosphorFilter {
    prev: Vec<u8>,
}

impl PhosphorFilter {
    /// Creates a new phosphor filter with an empty persistence buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self { prev: Vec::new() }
    }

    /// Clears the internal persistence buffer (call on game reset or state load).
    pub fn reset(&mut self) {
        self.prev.clear();
    }

    /// Returns `true` if the internal persistence buffer currently holds frame data.
    #[inline]
    #[must_use]
    pub fn has_history(&self) -> bool {
        !self.prev.is_empty()
    }

    /// Applies weighted phosphor persistence blending to `rgba` in place.
    ///
    /// Computes `(cur * (100 - p) + prev * p) / 100` (with directional rounding so signals
    /// converge cleanly to steady targets and always decay completely to `0` on black frames),
    /// updating the internal persistence buffer with the blended output.
    ///
    /// When `blend_percent == 0`, returns immediately without allocating.
    pub fn apply_rgba(&mut self, rgba: &mut [u8], blend_percent: u8) {
        if blend_percent == 0 {
            if !self.prev.is_empty() {
                self.prev.clear();
            }
            return;
        }
        if rgba.is_empty() {
            return;
        }

        let p = u16::from(blend_percent.min(MAX_BLEND_PERCENT));
        let inv = 100 - p;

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
            for (cur_c, prev_c) in cur[..3].iter_mut().zip(&mut prev[..3]) {
                let cv = u16::from(*cur_c);
                let pv = u16::from(*prev_c);
                let bias = if cv > pv { 99 } else { 0 };
                let out = ((cv * inv + pv * p + bias) / 100) as u8;
                *cur_c = out;
                *prev_c = out;
            }
            cur[3] = 255;
            prev[3] = 255;
        }
    }

    /// Convenience wrapper around [`Self::apply_rgba`] taking a [`PhosphorMode`].
    #[inline]
    pub fn apply_mode_rgba(&mut self, rgba: &mut [u8], mode: PhosphorMode) {
        self.apply_rgba(rgba, mode.blend_percent());
    }

    /// Applies CRT bright-flash + smooth exponential decay persistence to `rgba` in place.
    ///
    /// Computes `out = max(cur, prev * p / 100)` per RGB channel, producing an immediate peak
    /// flash when lit followed by smooth exponential phosphor afterglow. Ideal for vector CRTs
    /// and Atari 2600 alternating sprite flicker.
    ///
    /// When `blend_percent == 0`, returns immediately without allocating.
    pub fn apply_crt_decay_rgba(&mut self, rgba: &mut [u8], blend_percent: u8) {
        if blend_percent == 0 {
            if !self.prev.is_empty() {
                self.prev.clear();
            }
            return;
        }
        if rgba.is_empty() {
            return;
        }

        let p = u16::from(blend_percent.min(MAX_BLEND_PERCENT));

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
            for (cur_c, prev_c) in cur[..3].iter_mut().zip(&mut prev[..3]) {
                let decayed = ((u16::from(*prev_c) * p) / 100) as u8;
                let out = (*cur_c).max(decayed);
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
    fn zero_percent_is_zero_cost_noop() {
        let mut filter = PhosphorFilter::new();
        let original = [10, 20, 30, 40, 255, 128, 0, 99];
        let mut buf = original;

        filter.apply_rgba(&mut buf, 0);
        assert_eq!(buf, original);
        assert!(!filter.has_history());

        filter.apply_crt_decay_rgba(&mut buf, 0);
        assert_eq!(buf, original);
        assert!(!filter.has_history());
    }

    #[test]
    fn weighted_persistence_decays_to_zero() {
        let mut filter = PhosphorFilter::new();
        let mut f1 = [200, 100, 50, 255];
        filter.apply_rgba(&mut f1, 50);
        assert_eq!(f1, [200, 100, 50, 255]);

        let mut f2 = [0, 0, 0, 255];
        filter.apply_rgba(&mut f2, 50);
        assert_eq!(f2, [100, 50, 25, 255]);

        let mut f3 = [0, 0, 0, 255];
        filter.apply_rgba(&mut f3, 50);
        assert_eq!(f3, [50, 25, 12, 255]);

        // Even at high persistence (95%), repeated black frames must reach pure 0.
        let mut long = PhosphorFilter::new();
        let mut white = [255, 255, 255, 255];
        long.apply_rgba(&mut white, 95);
        let mut px = [0, 0, 0, 255];
        for _ in 0..300 {
            px = [0, 0, 0, 255];
            long.apply_rgba(&mut px, 95);
        }
        assert_eq!(px, [0, 0, 0, 255]);
    }

    #[test]
    fn crt_decay_flashes_instantly_and_decays_smoothly() {
        let mut filter = PhosphorFilter::new();

        // Start black.
        let mut f1 = [0, 0, 0, 255];
        filter.apply_crt_decay_rgba(&mut f1, 75);
        assert_eq!(f1, [0, 0, 0, 255]);

        // Bright beam hits: rises immediately to full 200 without lag.
        let mut f2 = [200, 100, 0, 255];
        filter.apply_crt_decay_rgba(&mut f2, 75);
        assert_eq!(f2, [200, 100, 0, 255]);

        // Beam leaves: decays to 75% (150, 75, 0).
        let mut f3 = [0, 0, 0, 255];
        filter.apply_crt_decay_rgba(&mut f3, 75);
        assert_eq!(f3, [150, 75, 0, 255]);

        // Next frame decays again: 150 * 75 / 100 = 112, 75 * 75 / 100 = 56.
        let mut f4 = [0, 0, 0, 255];
        filter.apply_crt_decay_rgba(&mut f4, 75);
        assert_eq!(f4, [112, 56, 0, 255]);
    }

    #[test]
    fn reset_clears_persistence_history() {
        let mut filter = PhosphorFilter::new();
        let mut white = [255, 255, 255, 255];
        filter.apply_rgba(&mut white, 80);
        assert!(filter.has_history());

        filter.reset();
        assert!(!filter.has_history());

        let mut black = [0, 0, 0, 255];
        filter.apply_rgba(&mut black, 80);
        assert_eq!(black, [0, 0, 0, 255]);
    }

    #[test]
    fn modes_and_blend_choices_map_cleanly() {
        assert_eq!(PhosphorMode::from_index(0).blend_percent(), 0);
        assert_eq!(PhosphorMode::from_index(1).blend_percent(), 50);
        assert_eq!(PhosphorMode::from_index(2).blend_percent(), 60);
        assert_eq!(PhosphorMode::from_index(3).blend_percent(), 65);
        assert_eq!(PhosphorMode::from_index(4).blend_percent(), 75);
        assert_eq!(PhosphorMode::from_index(5).blend_percent(), 85);
        assert_eq!(PhosphorMode::from_index(6).blend_percent(), 95);
        assert_eq!(PhosphorMode::from_index(99), PhosphorMode::Off);

        assert_eq!(PhosphorBlend::new(150).percent(), 99);
        assert!(PhosphorBlend::OFF.is_off());
        assert_eq!(PhosphorBlend::from_index(2).percent(), 60);
    }
}
