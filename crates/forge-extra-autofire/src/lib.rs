//! Deterministic frame-counted rapid-fire (autofire) and button combo macros.
//!
//! Designed for emuforge cores, apps, and WASM builds:
//!
//! - Uses only an integer frame counter (no wall-clock timers), so playback and
//!   movie sync remain deterministic and savestates round-trip losslessly via
//!   [`Autofire::save_state`] and [`Autofire::load_state`].
//! - Zero-cost no-op when disabled (`TurboRate::Off`, empty turbo mask, or
//!   empty macro slice).
//! - Supports both a single shared turbo rate ([`Autofire::apply`]) and
//!   independent per-button rates ([`Autofire::apply_per_button`], for consoles
//!   such as PC Engine TurboPad I & II).
//! - Provides [`MacroConfig`] and [`apply_macros`] to expand virtual/spare
//!   buttons (such as `L1`/`R1`/`L2`/`R2`) into simultaneous multi-button
//!   arcade combos (such as Neo Geo `A+B`, `C+D`, `A+B+C`, `A+B+C+D`).

#![forbid(unsafe_code)]

/// Default menu choices for [`TurboRate`].
pub const CHOICES: [&str; 4] = ["Off", "Slow", "Medium", "Fast"];

/// Frame-counted rapid-fire cadence.
///
/// Each active rate alternates between pressed and released states every
/// [`Self::toggle_frames`] frames (50% duty cycle).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum TurboRate {
    /// Autofire disabled (exact pass-through, default).
    #[default]
    Off,
    /// Toggles every 6 frames (6 frames on, 6 frames off; 5 Hz at 60 fps).
    Slow,
    /// Toggles every 4 frames (4 frames on, 4 frames off; 7.5 Hz at 60 fps).
    Medium,
    /// Toggles every 2 frames (2 frames on, 2 frames off; 15 Hz at 60 fps).
    Fast,
}

impl TurboRate {
    /// Menu choices matching [`Self::from_index`] and [`Self::to_index`].
    pub const CHOICES: [&str; 4] = CHOICES;

    /// Converts a menu index into a [`TurboRate`] (unknown values default to [`Self::Off`]).
    #[inline]
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        match index {
            1 => Self::Slow,
            2 => Self::Medium,
            3 => Self::Fast,
            _ => Self::Off,
        }
    }

    /// Returns the menu index for this rate (`0..=3`).
    #[inline]
    #[must_use]
    pub const fn to_index(self) -> usize {
        match self {
            Self::Off => 0,
            Self::Slow => 1,
            Self::Medium => 2,
            Self::Fast => 3,
        }
    }

    /// Returns `true` when autofire is disabled.
    #[inline]
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Returns the number of frames per half-cycle toggle (`0` when [`Self::Off`]).
    #[inline]
    #[must_use]
    pub const fn toggle_frames(self) -> u32 {
        match self {
            Self::Off => 0,
            Self::Slow => 6,
            Self::Medium => 4,
            Self::Fast => 2,
        }
    }

    /// Returns `true` if a held turbo button should be pressed on `frame`.
    ///
    /// Always returns `true` for [`Self::Off`].
    #[inline]
    #[must_use]
    pub const fn is_pressed_on_frame(self, frame: u32) -> bool {
        let period = self.toggle_frames();
        if period == 0 {
            return true;
        }
        ((frame / period) & 1) == 0
    }
}

/// Deterministic, savestate-friendly rapid-fire controller.
///
/// One instance may drive a single player or be shared across players that run
/// in lockstep on the same frame counter.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Autofire {
    frame: u32,
}

impl Autofire {
    /// Creates a new [`Autofire`] starting at frame `0`.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { frame: 0 }
    }

    /// Resets the internal frame counter to `0`.
    #[inline]
    pub fn reset(&mut self) {
        self.frame = 0;
    }

    /// Returns the current deterministic frame counter.
    #[inline]
    #[must_use]
    pub const fn frame(&self) -> u32 {
        self.frame
    }

    /// Serializes the internal state into a single `u32` for savestates.
    #[inline]
    #[must_use]
    pub const fn save_state(&self) -> u32 {
        self.frame
    }

    /// Restores the internal state from a value previously returned by [`Self::save_state`].
    #[inline]
    pub fn load_state(&mut self, state: u32) {
        self.frame = state;
    }

    /// Applies rapid-fire to all held bits in `turbo_mask` at a single `rate`.
    ///
    /// Returns `buttons` immediately without advancing state when
    /// `rate == TurboRate::Off || turbo_mask == 0`.
    ///
    /// Non-turbo bits (`buttons & !turbo_mask`) are never modified, and unheld
    /// bits in `turbo_mask` are never asserted.
    #[inline]
    #[must_use]
    pub fn apply(&mut self, buttons: u32, turbo_mask: u32, rate: TurboRate) -> u32 {
        if rate == TurboRate::Off || turbo_mask == 0 {
            return buttons;
        }
        let f = self.frame;
        self.frame = f.wrapping_add(1);
        if rate.is_pressed_on_frame(f) { buttons } else { buttons & !turbo_mask }
    }

    /// Applies independent per-button rapid-fire rates in one frame step.
    ///
    /// Each entry in `rates` is `(button_mask, rate)`. Returns `buttons`
    /// immediately without advancing state when `rates` is empty or every entry
    /// is disabled (`TurboRate::Off` or mask `0`).
    #[inline]
    #[must_use]
    pub fn apply_per_button(&mut self, buttons: u32, rates: &[(u32, TurboRate)]) -> u32 {
        if rates.is_empty() {
            return buttons;
        }
        let mut any_active = false;
        let f = self.frame;
        let mut out = buttons;
        for &(mask, rate) in rates {
            if mask == 0 || rate == TurboRate::Off {
                continue;
            }
            any_active = true;
            if !rate.is_pressed_on_frame(f) {
                out &= !mask;
            }
        }
        if any_active {
            self.frame = f.wrapping_add(1);
        }
        out
    }
}

/// Expands multi-button combo macros from `buttons`.
///
/// Each `(trigger_mask, combo_mask)` pair in `macros` adds `combo_mask` to the
/// returned bitmask whenever all bits in `trigger_mask` are pressed in the
/// original `buttons` value. Returns `buttons` immediately when `macros` is
/// empty.
#[inline]
#[must_use]
pub fn apply_macros(buttons: u32, macros: &[(u32, u32)]) -> u32 {
    if macros.is_empty() {
        return buttons;
    }
    let mut out = buttons;
    for &(trigger, combo) in macros {
        if trigger != 0 && (buttons & trigger) == trigger {
            out |= combo;
        }
    }
    out
}

/// Expands multi-button combo macros and clears matched trigger bits.
///
/// Useful when a virtual/spare trigger bit should not also be visible in the
/// output bitmask. Any bit present in both `trigger` and `combo` remains set.
#[inline]
#[must_use]
pub fn apply_macros_consuming(buttons: u32, macros: &[(u32, u32)]) -> u32 {
    if macros.is_empty() {
        return buttons;
    }
    let mut clear_mask = 0u32;
    let mut set_mask = 0u32;
    for &(trigger, combo) in macros {
        if trigger != 0 && (buttons & trigger) == trigger {
            clear_mask |= trigger;
            set_mask |= combo;
        }
    }
    (buttons & !clear_mask) | set_mask
}

/// Configurable list of `(trigger_mask, combo_mask)` button macros.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacroConfig {
    bindings: Vec<(u32, u32)>,
}

impl MacroConfig {
    /// Creates an empty [`MacroConfig`].
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { bindings: Vec::new() }
    }

    /// Creates a [`MacroConfig`] from a slice of `(trigger_mask, combo_mask)` pairs.
    #[must_use]
    pub fn from_slice(bindings: &[(u32, u32)]) -> Self {
        Self { bindings: bindings.to_vec() }
    }

    /// Appends a `(trigger_mask, combo_mask)` binding.
    pub fn add(&mut self, trigger: u32, combo: u32) {
        if trigger != 0 && combo != 0 {
            self.bindings.push((trigger, combo));
        }
    }

    /// Removes all macro bindings.
    pub fn clear(&mut self) {
        self.bindings.clear();
    }

    /// Returns `true` if no macro bindings are configured.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bindings.is_empty()
    }

    /// Returns the number of configured macro bindings.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.bindings.len()
    }

    /// Returns the underlying `(trigger_mask, combo_mask)` slice.
    #[inline]
    #[must_use]
    pub fn bindings(&self) -> &[(u32, u32)] {
        &self.bindings
    }

    /// Applies all configured macros to `buttons` (zero work when empty).
    #[inline]
    #[must_use]
    pub fn apply(&self, buttons: u32) -> u32 {
        apply_macros(buttons, &self.bindings)
    }

    /// Applies all configured macros to `buttons` and clears matched trigger bits.
    #[inline]
    #[must_use]
    pub fn apply_consuming(&self, buttons: u32) -> u32 {
        apply_macros_consuming(buttons, &self.bindings)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turbo_rate_indices_and_periods() {
        assert_eq!(TurboRate::default(), TurboRate::Off);
        assert!(TurboRate::Off.is_off());
        assert_eq!(TurboRate::Off.toggle_frames(), 0);
        assert_eq!(TurboRate::Slow.toggle_frames(), 6);
        assert_eq!(TurboRate::Medium.toggle_frames(), 4);
        assert_eq!(TurboRate::Fast.toggle_frames(), 2);

        for i in 0..CHOICES.len() {
            assert_eq!(TurboRate::from_index(i).to_index(), i);
        }
        assert_eq!(TurboRate::from_index(99), TurboRate::Off);
    }

    #[test]
    fn off_and_empty_mask_are_exact_noops() {
        let mut af = Autofire::new();
        let buttons = 0b1010_0101;
        assert_eq!(af.apply(buttons, 0b1111, TurboRate::Off), buttons);
        assert_eq!(af.frame(), 0);
        assert_eq!(af.apply(buttons, 0, TurboRate::Fast), buttons);
        assert_eq!(af.frame(), 0);
        assert_eq!(af.apply_per_button(buttons, &[]), buttons);
        assert_eq!(af.frame(), 0);
        assert_eq!(
            af.apply_per_button(buttons, &[(0b0001, TurboRate::Off), (0, TurboRate::Fast)]),
            buttons
        );
        assert_eq!(af.frame(), 0);
    }

    #[test]
    fn exact_toggle_cadence_fast_medium_slow() {
        let cases =
            [(TurboRate::Fast, 2usize), (TurboRate::Medium, 4usize), (TurboRate::Slow, 6usize)];
        let turbo_bit = 1u32 << 4;
        let held_non_turbo = 1u32 << 0;
        let input = turbo_bit | held_non_turbo;

        for (rate, period) in cases {
            let mut af = Autofire::new();
            for f in 0..(period * 4) {
                let out = af.apply(input, turbo_bit, rate);
                let expected_on = (f / period).is_multiple_of(2);
                let expected = if expected_on { input } else { held_non_turbo };
                assert_eq!(out, expected, "rate={rate:?} frame={f}");
            }
        }
    }

    #[test]
    fn unheld_turbo_button_never_fires() {
        let mut af = Autofire::new();
        let turbo_bit = 1u32 << 5;
        for _ in 0..16 {
            assert_eq!(af.apply(0, turbo_bit, TurboRate::Fast), 0);
        }
    }

    #[test]
    fn per_button_independent_rates_like_pce_turbopad() {
        let btn_i = 1u32 << 4;
        let btn_ii = 1u32 << 5;
        let dpad_right = 1u32 << 3;
        let input = btn_i | btn_ii | dpad_right;
        let rates = [(btn_i, TurboRate::Fast), (btn_ii, TurboRate::Slow)];

        let mut af = Autofire::new();
        for f in 0..24u32 {
            let out = af.apply_per_button(input, &rates);
            let i_on = (f / 2).is_multiple_of(2);
            let ii_on = (f / 6).is_multiple_of(2);
            let mut expected = dpad_right;
            if i_on {
                expected |= btn_i;
            }
            if ii_on {
                expected |= btn_ii;
            }
            assert_eq!(out, expected, "frame={f}");
        }
    }

    #[test]
    fn savestate_round_trip_is_deterministic() {
        let mut af1 = Autofire::new();
        let mask = 1u32 << 4;
        for _ in 0..7 {
            let _ = af1.apply(mask, mask, TurboRate::Medium);
        }
        let saved = af1.save_state();

        let mut af2 = Autofire::new();
        af2.load_state(saved);

        for _ in 0..32 {
            assert_eq!(
                af1.apply(mask, mask, TurboRate::Medium),
                af2.apply(mask, mask, TurboRate::Medium)
            );
        }
        assert_eq!(af1.save_state(), af2.save_state());
    }

    #[test]
    fn arcade_macro_combo_expansion() {
        const A: u32 = 1 << 4;
        const B: u32 = 1 << 5;
        const C: u32 = 1 << 6;
        const D: u32 = 1 << 7;
        const L1: u32 = 1 << 10;
        const R1: u32 = 1 << 11;
        const L2: u32 = 1 << 12;
        const R2: u32 = 1 << 13;

        let mut cfg = MacroConfig::new();
        assert!(cfg.is_empty());
        assert_eq!(cfg.apply(A), A);

        cfg.add(L1, A | B);
        cfg.add(R1, C | D);
        cfg.add(L2, A | B | C);
        cfg.add(R2, A | B | C | D);
        assert_eq!(cfg.len(), 4);

        assert_eq!(cfg.apply(L1), L1 | A | B);
        assert_eq!(cfg.apply_consuming(L1), A | B);
        assert_eq!(cfg.apply_consuming(R1), C | D);
        assert_eq!(cfg.apply_consuming(L2), A | B | C);
        assert_eq!(cfg.apply_consuming(R2), A | B | C | D);
        assert_eq!(cfg.apply_consuming(A | R1), A | C | D);

        // Empty slice is an exact no-op.
        assert_eq!(apply_macros(A | B, &[]), A | B);
        assert_eq!(apply_macros_consuming(A | B, &[]), A | B);
    }
}
