//! Harris HC55516 / HC55532 and Motorola MC3417 / MC3418 CVSD 1-bit delta speech decoders.
//!
//! Features:
//! - Configurable 3-bit (`HC55516`, `HC55532`, `MC3417`) and 4-bit (`MC3418`) slope-overload
//!   coincidence shift register;
//! - Deterministic fixed-point leaky syllabic filter and leaky principal integrator with
//!   datasheet-derived decay and charge coefficients (plus custom [`CvsdParams`] support);
//! - Direct bit-clock step input (`clock_bit(bool)`), byte helpers (`clock_byte_msb`,
//!   `clock_byte_lsb`), and hardware pin interface (`set_digit` + rising-edge `set_clock`);
//! - Active `RESET` and `FZ` (force-zero / silence) handling;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`CVSD` v1).
//!
//! Sources (facts only): Harris Semiconductor *HC-55516 / HC-55532 All-Digital CVSD Modulator
//! Datasheet* and Motorola *MC3417 / MC3418 Continuously Variable Slope Delta Modulator
//! Datasheet*.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful, state_enum};

/// Internal Q8 fixed-point scale (`256 = 1 LSB` of `i16` output).
const INT_SCALE_SHIFT: u32 = 8;

/// Maximum positive Q8 integrator value (`+32767 << 8`).
const INTEGRATOR_MAX: i32 = 32_767 << INT_SCALE_SHIFT;

/// Minimum negative Q8 integrator value (`-32768 << 8`).
const INTEGRATOR_MIN: i32 = -32_768 << INT_SCALE_SHIFT;

/// Default alternating idle pattern loaded into the shift register on reset so silence starts
/// without triggering a spurious slope-overload coincidence.
const IDLE_SHIFT_PATTERN: u8 = 0b1010;

/// Hardware chip preset selecting shift-register width and filter decay/charge constants.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CvsdVariant {
    /// Harris HC-55516: 3-bit coincidence detector, digital filters tuned for 16 kbps
    /// (~4 ms syllabic decay `63/64`, ~1 ms integrator decay `15/16`).
    #[default]
    Hc55516,
    /// Harris HC-55532: 3-bit coincidence detector, digital filters tuned for 32 kbps
    /// (~4 ms syllabic decay `127/128`, ~1 ms integrator decay `31/32`).
    Hc55532,
    /// Motorola MC3417: 3-bit coincidence detector with general-purpose CVSD RC constants.
    Mc3417,
    /// Motorola MC3418: 4-bit coincidence detector for higher-fidelity toll-grade CVSD.
    Mc3418,
}

state_enum!(CvsdVariant { Hc55516, Hc55532, Mc3417, Mc3418 });

/// Fixed-point filter and companding parameters for a CVSD decoder.
///
/// Decay multipliers are expressed in Q16 (`65536 = 1.0`). Step quantities (`syl_charge`,
/// `syl_max`, `min_step`) are expressed in Q8 relative to full-scale `i16` output (`256 = 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CvsdParams {
    /// Number of consecutive identical bits required to trigger slope overload (`3` or `4`).
    pub shift_bits: u8,
    /// Syllabic filter per-bit leak multiplier in Q16 (`0..=65535`).
    pub syl_decay_q16: u16,
    /// Principal integrator per-bit leak multiplier in Q16 (`0..=65535`).
    pub int_decay_q16: u16,
    /// Syllabic filter charge increment (Q8) added on each overload bit.
    pub syl_charge: u32,
    /// Maximum syllabic filter level (Q8).
    pub syl_max: u32,
    /// Minimum baseline integrator step size (Q8) when syllabic filter has fully decayed.
    pub min_step: u32,
}

impl CvsdParams {
    /// Harris HC-55516 datasheet preset (3-bit shift register, 16 kbps time constants).
    pub const HC55516: Self = Self {
        shift_bits: 3,
        syl_decay_q16: 64_512, // 63 / 64 = 0.984375 (~4 ms at 16 kHz)
        int_decay_q16: 61_440, // 15 / 16 = 0.9375   (~1 ms at 16 kHz)
        syl_charge: 64 << INT_SCALE_SHIFT,
        syl_max: 4_096 << INT_SCALE_SHIFT,
        min_step: 16 << INT_SCALE_SHIFT,
    };

    /// Harris HC-55532 datasheet preset (3-bit shift register, 32 kbps time constants).
    pub const HC55532: Self = Self {
        shift_bits: 3,
        syl_decay_q16: 65_024, // 127 / 128 = 0.9921875 (~4 ms at 32 kHz)
        int_decay_q16: 63_488, //  31 /  32 = 0.96875   (~1 ms at 32 kHz)
        syl_charge: 32 << INT_SCALE_SHIFT,
        syl_max: 4_096 << INT_SCALE_SHIFT,
        min_step: 12 << INT_SCALE_SHIFT,
    };

    /// Motorola MC3417 datasheet preset (3-bit shift register, general-purpose CVSD).
    pub const MC3417: Self = Self {
        shift_bits: 3,
        syl_decay_q16: 64_768, // 0.98828125 (~5 ms)
        int_decay_q16: 61_952, // 0.9453125
        syl_charge: 56 << INT_SCALE_SHIFT,
        syl_max: 4_096 << INT_SCALE_SHIFT,
        min_step: 16 << INT_SCALE_SHIFT,
    };

    /// Motorola MC3418 datasheet preset (4-bit shift register, toll-grade CVSD).
    pub const MC3418: Self = Self {
        shift_bits: 4,
        syl_decay_q16: 65_024, // 127 / 128 = 0.9921875
        int_decay_q16: 63_488, //  31 /  32 = 0.96875
        syl_charge: 48 << INT_SCALE_SHIFT,
        syl_max: 4_096 << INT_SCALE_SHIFT,
        min_step: 12 << INT_SCALE_SHIFT,
    };

    /// Returns the preset [`CvsdParams`] for a [`CvsdVariant`].
    #[must_use]
    pub const fn for_variant(variant: CvsdVariant) -> Self {
        match variant {
            CvsdVariant::Hc55516 => Self::HC55516,
            CvsdVariant::Hc55532 => Self::HC55532,
            CvsdVariant::Mc3417 => Self::MC3417,
            CvsdVariant::Mc3418 => Self::MC3418,
        }
    }

    /// Returns the shift-register bitmask (`0x07` for 3-bit, `0x0F` for 4-bit).
    #[must_use]
    pub const fn shift_mask(&self) -> u8 {
        if self.shift_bits >= 4 { 0x0F } else { 0x07 }
    }
}

/// Harris HC55516 / HC55532 / Motorola MC3417 / MC3418 CVSD 1-bit delta speech decoder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hc55516 {
    /// Hardware variant tag.
    pub variant: CvsdVariant,
    /// Active filter and companding parameters.
    pub params: CvsdParams,
    /// Slope-overload shift register holding the last 3 or 4 clocked bits.
    pub shift_reg: u8,
    /// Leaky syllabic filter state (Q8 fixed-point, `0..=params.syl_max`).
    pub syllabic: u32,
    /// Leaky principal integrator accumulator (Q8 fixed-point, `INTEGRATOR_MIN..=INTEGRATOR_MAX`).
    pub integrator: i32,
    /// Latched serial data input pin (`DIGIT`) for edge-triggered [`Self::set_clock`].
    pub digit_pin: bool,
    /// Previous serial clock pin (`CLK`) level for rising-edge detection.
    pub clock_pin: bool,
    /// `RESET` pin state (`true` = held in reset, output silenced).
    pub reset_pin: bool,
    /// `FZ` (Force Zero / silence) pin state (`true` = forced silent output).
    pub silence_pin: bool,
    /// Most recently produced 16-bit signed mono output sample.
    pub last_sample: i16,
}

impl Default for Hc55516 {
    fn default() -> Self {
        Self::new()
    }
}

impl Hc55516 {
    /// Creates a freshly reset Harris HC-55516 decoder (3-bit shift register, 16 kbps tuning).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_variant(CvsdVariant::Hc55516)
    }

    /// Creates a freshly reset decoder using the datasheet preset for `variant`.
    #[must_use]
    pub const fn with_variant(variant: CvsdVariant) -> Self {
        let params = CvsdParams::for_variant(variant);
        Self::with_params(variant, params)
    }

    /// Creates a freshly reset decoder with explicit [`CvsdParams`].
    #[must_use]
    pub const fn with_params(variant: CvsdVariant, params: CvsdParams) -> Self {
        Self {
            variant,
            params,
            shift_reg: IDLE_SHIFT_PATTERN & params.shift_mask(),
            syllabic: 0,
            integrator: 0,
            digit_pin: false,
            clock_pin: false,
            reset_pin: false,
            silence_pin: false,
            last_sample: 0,
        }
    }

    /// Resets the shift register, syllabic filter, integrator, and output to idle silence while
    /// preserving chip variant and filter parameters.
    pub fn reset(&mut self) {
        self.shift_reg = IDLE_SHIFT_PATTERN & self.params.shift_mask();
        self.syllabic = 0;
        self.integrator = 0;
        self.last_sample = 0;
    }

    /// Sets the `RESET` pin. While asserted (`true`), internal filters and output stay cleared.
    pub fn set_reset(&mut self, active: bool) {
        self.reset_pin = active;
        if active {
            self.reset();
        }
    }

    /// Returns `true` when the `RESET` pin is asserted.
    #[must_use]
    pub const fn is_reset(&self) -> bool {
        self.reset_pin
    }

    /// Sets the `FZ` (Force Zero / silence) pin. While asserted (`true`), incoming bits decay
    /// the filters to silence and [`Self::output`] is forced to `0`.
    pub fn set_silence(&mut self, active: bool) {
        self.silence_pin = active;
        if active {
            self.reset();
        }
    }

    /// Returns `true` when force-zero silence mode is active.
    #[must_use]
    pub const fn is_silence(&self) -> bool {
        self.silence_pin
    }

    /// Sets the serial data input pin (`DIGIT`) used on the next rising edge of [`Self::set_clock`].
    pub fn set_digit(&mut self, bit: bool) {
        self.digit_pin = bit;
    }

    /// Drives the serial clock pin (`CLK`). On a rising edge (`false -> true`), clocks the
    /// latched `digit_pin` via [`Self::clock_bit`] and returns `Some(sample)`.
    pub fn set_clock(&mut self, high: bool) -> Option<i16> {
        let rising = high && !self.clock_pin;
        self.clock_pin = high;
        if rising { Some(self.clock_bit(self.digit_pin)) } else { None }
    }

    /// Returns `true` if the current shift register state indicates slope overload (all 3 or all
    /// 4 recent bits equal).
    #[must_use]
    pub const fn is_overload(&self) -> bool {
        let mask = self.params.shift_mask();
        let masked = self.shift_reg & mask;
        masked == 0 || masked == mask
    }

    /// Returns the most recently generated 16-bit signed mono sample.
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last_sample
    }

    /// Returns the most recently generated sample as dual-mono `(sample, sample)`.
    #[must_use]
    pub const fn output_stereo(&self) -> (i16, i16) {
        (self.last_sample, self.last_sample)
    }

    /// Clocks a single CVSD bit into the decoder and returns the updated 16-bit PCM sample.
    ///
    /// When `RESET` or `FZ` silence is asserted, resets/holds filters at zero and returns `0`.
    pub fn clock_bit(&mut self, bit: bool) -> i16 {
        if self.reset_pin || self.silence_pin {
            self.reset();
            return 0;
        }

        let mask = self.params.shift_mask();
        self.shift_reg = ((self.shift_reg << 1) | u8::from(bit)) & mask;
        let overload = self.shift_reg == 0 || self.shift_reg == mask;

        // Leaky syllabic filter update.
        let mut syl =
            ((u64::from(self.syllabic) * u64::from(self.params.syl_decay_q16)) >> 16) as u32;
        if overload {
            syl = syl.saturating_add(self.params.syl_charge).min(self.params.syl_max);
        }
        self.syllabic = syl;

        // Effective integrator step size = syllabic envelope + minimum floor.
        let step = syl.saturating_add(self.params.min_step).min(self.params.syl_max) as i32;

        // Leaky principal integrator update.
        let decayed =
            ((i64::from(self.integrator) * i64::from(self.params.int_decay_q16)) >> 16) as i32;
        let delta = if bit { step } else { -step };
        self.integrator = decayed.saturating_add(delta).clamp(INTEGRATOR_MIN, INTEGRATOR_MAX);

        let sample = (self.integrator >> INT_SCALE_SHIFT).clamp(-32768, 32767) as i16;
        self.last_sample = sample;
        sample
    }

    /// Clocks 8 bits from `byte` MSB-first (`bit 7` down to `bit 0`) into `out` without
    /// heap allocation.
    pub fn clock_byte_msb(&mut self, byte: u8, out: &mut [i16; 8]) {
        for (i, slot) in out.iter_mut().enumerate() {
            let bit = (byte & (0x80 >> i)) != 0;
            *slot = self.clock_bit(bit);
        }
    }

    /// Clocks 8 bits from `byte` LSB-first (`bit 0` up to `bit 7`) into `out` without
    /// heap allocation.
    pub fn clock_byte_lsb(&mut self, byte: u8, out: &mut [i16; 8]) {
        for (i, slot) in out.iter_mut().enumerate() {
            let bit = (byte & (1 << i)) != 0;
            *slot = self.clock_bit(bit);
        }
    }
}

impl Stateful for Hc55516 {
    /// Section `CVSD`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"CVSD", 1, |io, _| {
            self.variant.state(io);
            self.params.shift_bits.state(io);
            self.params.syl_decay_q16.state(io);
            self.params.int_decay_q16.state(io);
            self.params.syl_charge.state(io);
            self.params.syl_max.state(io);
            self.params.min_step.state(io);
            self.shift_reg.state(io);
            self.syllabic.state(io);
            self.integrator.state(io);
            self.digit_pin.state(io);
            self.clock_pin.state(io);
            self.reset_pin.state(io);
            self.silence_pin.state(io);
            self.last_sample.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alternating_bitstream_stays_near_zero_without_overload() {
        let mut chip = Hc55516::new();
        for i in 0..64 {
            let s = chip.clock_bit((i & 1) == 0);
            assert!(!chip.is_overload(), "alternating bits must not trigger overload at {i}");
            assert_eq!(chip.syllabic, 0);
            assert!(s.abs() <= 20, "idle ripple should stay tiny, got {s}");
        }
    }

    #[test]
    fn three_bit_and_four_bit_overload_detectors_behave_accurately() {
        // 3-bit HC55516: 3 identical bits trigger overload.
        let mut chip3 = Hc55516::with_variant(CvsdVariant::Hc55516);
        chip3.clock_bit(true);
        assert!(!chip3.is_overload());
        chip3.clock_bit(true);
        assert!(!chip3.is_overload());
        chip3.clock_bit(true);
        assert!(chip3.is_overload());
        assert!(chip3.syllabic > 0);

        // 4-bit MC3418: requires 4 identical bits before triggering overload.
        let mut chip4 = Hc55516::with_variant(CvsdVariant::Mc3418);
        for step in 0..3 {
            chip4.clock_bit(true);
            assert!(!chip4.is_overload(), "3 bits must not overload 4-bit shift reg (step {step})");
            assert_eq!(chip4.syllabic, 0);
        }
        chip4.clock_bit(true);
        assert!(chip4.is_overload());
        assert!(chip4.syllabic > 0);
    }

    #[test]
    fn positive_and_negative_ramps_accelerate_clamp_and_decay() {
        let mut chip = Hc55516::new();

        // Continuous 1s accelerate and saturate at +32767.
        let mut prev = 0i16;
        for _ in 0..64 {
            prev = chip.clock_bit(true);
        }
        assert_eq!(prev, 32_767);
        assert!(chip.syllabic > 0);

        // Continuous 0s drive down to -32768.
        for _ in 0..64 {
            prev = chip.clock_bit(false);
        }
        assert_eq!(prev, -32_768);

        // Alternating 1/0 decays both syllabic filter and integrator smoothly toward 0.
        let peak_syl = chip.syllabic;
        for i in 0..256 {
            chip.clock_bit((i & 1) == 0);
        }
        assert!(chip.syllabic < peak_syl / 8);
        assert!(chip.output().abs() < 64);
    }

    #[test]
    fn pin_interface_byte_helpers_reset_and_silence() {
        let mut a = Hc55516::with_variant(CvsdVariant::Mc3417);
        let mut b = Hc55516::with_variant(CvsdVariant::Mc3417);

        // Rising-edge pin clocking matches direct clock_bit.
        let pattern = 0b1110_0010u8;
        let mut msb_out = [0i16; 8];
        a.clock_byte_msb(pattern, &mut msb_out);
        for (i, &expected) in msb_out.iter().enumerate() {
            let bit = (pattern & (0x80 >> i)) != 0;
            b.set_digit(bit);
            assert_eq!(b.set_clock(false), None);
            assert_eq!(b.set_clock(true), Some(expected));
            assert_eq!(b.set_clock(true), None);
        }
        assert_eq!(a.output_stereo(), (b.output(), b.output()));

        // LSB helper matches bit-0-first order.
        let mut lsb_a = Hc55516::new();
        let mut lsb_b = Hc55516::new();
        let mut lsb_out = [0i16; 8];
        lsb_a.clock_byte_lsb(0xE1, &mut lsb_out);
        for (i, &expected) in lsb_out.iter().enumerate() {
            assert_eq!(lsb_b.clock_bit((0xE1 & (1 << i)) != 0), expected);
        }

        // RESET and FZ silence pins zero state and suppress clocking.
        a.set_reset(true);
        assert!(a.is_reset());
        assert_eq!(a.output(), 0);
        assert_eq!(a.clock_bit(true), 0);
        a.set_reset(false);
        assert!(a.clock_bit(true) > 0);

        a.set_silence(true);
        assert!(a.is_silence());
        assert_eq!(a.clock_bit(true), 0);
        assert_eq!(a.output(), 0);
    }

    #[test]
    fn custom_params_allow_board_specific_rc_tuning() {
        let custom = CvsdParams {
            shift_bits: 3,
            syl_decay_q16: 60_000,
            int_decay_q16: 58_000,
            syl_charge: 128 << INT_SCALE_SHIFT,
            syl_max: 2_048 << INT_SCALE_SHIFT,
            min_step: 32 << INT_SCALE_SHIFT,
        };
        let mut chip = Hc55516::with_params(CvsdVariant::Mc3417, custom);
        let s1 = chip.clock_bit(true);
        assert_eq!(s1, 32);
        chip.clock_bit(true);
        chip.clock_bit(true);
        assert!(chip.is_overload());
        assert_eq!(chip.syllabic, 128 << INT_SCALE_SHIFT);
    }

    #[test]
    fn state_roundtrip_and_layout_pin() {
        let mut chip = Hc55516::with_variant(CvsdVariant::Hc55532);
        let mut buf = [0i16; 8];
        chip.clock_byte_msb(0xF3, &mut buf);
        chip.clock_byte_msb(0x1C, &mut buf);

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Hc55516::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        for byte in [0xAAu8, 0xFF, 0x00, 0x73] {
            let mut o1 = [0i16; 8];
            let mut o2 = [0i16; 8];
            chip.clock_byte_msb(byte, &mut o1);
            restored.clock_byte_msb(byte, &mut o2);
            assert_eq!(o1, o2);
        }

        let mut probe = StateIo::probe();
        Hc55516::new().state(&mut probe);
        assert_eq!(probe.shape(), "CVSDv1{1,1,2,2,4,4,4,1,4,4,1,1,1,1,2,}");
        assert_eq!(probe.shape_hash(), 3_657_440_991_938_304_543);
    }

    #[test]
    fn syllabic_and_integrator_decay_time_constants_match_datasheet() {
        // HC-55516 at 16 kbps: syllabic tau ~= 4 ms (64 bits -> 1/e ~= 36.8%),
        // integrator tau ~= 1 ms (16 bits -> 1/e ~= 36.8%).
        let mut chip = Hc55516::with_variant(CvsdVariant::Hc55516);
        for _ in 0..40 {
            chip.clock_bit(true);
        }
        let syl0 = chip.syllabic as f64;
        let int0 = chip.integrator as f64;
        assert!(syl0 > 0.0 && int0 > 0.0);

        // Alternate 1/0 for 16 bits (1.0 ms at 16 kbps): integrator decays to ~1/e.
        for i in 0..16 {
            chip.clock_bit((i & 1) == 0);
        }
        let int_1ms_ratio = (chip.integrator as f64) / int0;
        assert!(
            (int_1ms_ratio - (-1.0f64).exp()).abs() < 0.05,
            "HC55516 1 ms integrator ratio={int_1ms_ratio:.3}"
        );

        // Continue alternating to 64 total bits (4.0 ms at 16 kbps): syllabic decays to ~1/e.
        for i in 16..64 {
            chip.clock_bit((i & 1) == 0);
        }
        let syl_4ms_ratio = (chip.syllabic as f64) / syl0;
        assert!(
            (syl_4ms_ratio - (-1.0f64).exp()).abs() < 0.03,
            "HC55516 4 ms syllabic ratio={syl_4ms_ratio:.3}"
        );
    }
}
