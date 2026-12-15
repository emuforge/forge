//! OKI MSM5205 and MSM6585 single-channel ADPCM speech synthesizers.
//!
//! Features:
//! - 3-bit (`4B/3B` low) and 4-bit (`4B/3B` high) OKI/Dialogic ADPCM decoding;
//! - 49-step quantizer table (`16..=1552`) with 12-bit signed predictor clamping (`-2048..=2047`);
//! - `S1`/`S2` master clock prescaler selection:
//!   - `MSM5205`: `/96`, `/64`, `/48`, and external/slave VCK mode;
//!   - `MSM6585`: `/160`, `/80`, `/40`, `/20`;
//! - `RESET` pin handling (resets predictor, step index, prescaler, and output while asserted);
//! - `VCK` square-wave level and latched strobe edge indicator (`take_vck_edge`) so host drivers
//!   can trigger CPU NMI/IRQ cleanly;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`5205` v1).
//!
//! Sources (facts only): OKI Semiconductor *MSM5205 ADPCM Solid State Speech Synthesis LSI
//! Datasheet* and *MSM6585 ADPCM Voice Synthesis LSI Datasheet*.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful, state_enum};

/// 49-entry OKI/Dialogic ADPCM step-size table (datasheet values `16..=1552`).
pub const STEP_SIZE: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552,
];

/// Step-index adjustment table for 4-bit ADPCM, indexed by 3-bit magnitude `D2..D0`.
pub const INDEX_SHIFT_4BIT: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];

/// Step-index adjustment table for 3-bit ADPCM, indexed by 2-bit magnitude `D2..D1`.
///
/// Mirrors the physical shared 8-entry LUT with `D0` grounded (`indices 0, 2, 4, 6`).
pub const INDEX_SHIFT_3BIT: [i32; 4] = [-1, -1, 2, 6];

/// Hardware variant selecting the `S1`/`S2` prescaler divider table.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChipVariant {
    /// OKI MSM5205 (`/96`, `/64`, `/48`, external VCK; nominal 384 kHz clock).
    #[default]
    Msm5205,
    /// OKI MSM6585 (`/160`, `/80`, `/40`, `/20`; nominal 640 kHz clock).
    Msm6585,
}

state_enum!(ChipVariant { Msm5205, Msm6585 });

/// ADPCM data bus width selected by the `4B/3B` control pin.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BitWidth {
    /// 3-bit ADPCM mode (`4B/3B` low): `D3` = sign, `D2..D1` = magnitude, `D0` ignored.
    Bit3,
    /// 4-bit ADPCM mode (`4B/3B` high): `D3` = sign, `D2..D0` = magnitude.
    #[default]
    Bit4,
}

state_enum!(BitWidth { Bit3, Bit4 });

/// Decodes a single 4-bit OKI ADPCM nibble (`D3..D0`), updating `signal` (`-2048..=2047`) and
/// `step_idx` (`0..=48`) in place, and returns the updated 12-bit signed sample.
#[inline]
pub fn decode_4bit(nibble: u8, signal: &mut i32, step_idx: &mut i32) -> i32 {
    let idx = (*step_idx).clamp(0, 48) as usize;
    let step = STEP_SIZE[idx];
    let mut diff = step >> 3;
    if nibble & 1 != 0 {
        diff += step >> 2;
    }
    if nibble & 2 != 0 {
        diff += step >> 1;
    }
    if nibble & 4 != 0 {
        diff += step;
    }
    if nibble & 8 != 0 {
        diff = -diff;
    }
    *signal = (*signal + diff).clamp(-2048, 2047);
    *step_idx = (*step_idx + INDEX_SHIFT_4BIT[usize::from(nibble & 7)]).clamp(0, 48);
    *signal
}

/// Decodes a single 3-bit OKI ADPCM code where bit 2 is sign (`D3`) and bits `1..0` are
/// magnitude (`D2..D1`), updating `signal` (`-2048..=2047`) and `step_idx` (`0..=48`) in place.
#[inline]
pub fn decode_3bit(code: u8, signal: &mut i32, step_idx: &mut i32) -> i32 {
    let idx = (*step_idx).clamp(0, 48) as usize;
    let step = STEP_SIZE[idx];
    let mut diff = step >> 2;
    if code & 1 != 0 {
        diff += step >> 1;
    }
    if code & 2 != 0 {
        diff += step;
    }
    if code & 4 != 0 {
        diff = -diff;
    }
    *signal = (*signal + diff).clamp(-2048, 2047);
    *step_idx = (*step_idx + INDEX_SHIFT_3BIT[usize::from(code & 3)]).clamp(0, 48);
    *signal
}

/// OKI MSM5205 / MSM6585 ADPCM speech synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Msm5205 {
    /// Hardware variant (`Msm5205` or `Msm6585`).
    pub variant: ChipVariant,
    /// ADPCM bit width (`Bit3` or `Bit4`).
    pub bit_width: BitWidth,
    /// `S1` prescaler select pin.
    pub s1: bool,
    /// `S2` prescaler select pin.
    pub s2: bool,
    /// `RESET` pin state (`true` = held in reset).
    pub reset_pin: bool,
    /// Latched 4-bit ADPCM data pins (`D3..D0`).
    pub data: u8,
    /// 12-bit signed ADPCM predictor (`-2048..=2047`).
    pub signal: i32,
    /// Quantizer step-size index (`0..=48`).
    pub step_idx: i32,
    /// Master clock prescaler counter within the active divider period.
    pub prescaler_count: u32,
    /// Current `VCK` square-wave pin level.
    pub vck_level: bool,
    /// Latched strobe edge indicator set on each `VCK` trigger; cleared by [`Self::take_vck_edge`].
    pub vck_edge: bool,
    /// Most recent 16-bit scaled PCM output sample.
    pub last_sample: i16,
}

impl Default for Msm5205 {
    fn default() -> Self {
        Self::new()
    }
}

impl Msm5205 {
    /// Creates a freshly reset MSM5205 in 4-bit mode with `S1=0, S2=0` (`/96` prescaler).
    #[must_use]
    pub const fn new() -> Self {
        Self::with_variant(ChipVariant::Msm5205)
    }

    /// Creates a freshly reset chip of the given [`ChipVariant`] in 4-bit mode (`S1=0, S2=0`).
    #[must_use]
    pub const fn with_variant(variant: ChipVariant) -> Self {
        Self {
            variant,
            bit_width: BitWidth::Bit4,
            s1: false,
            s2: false,
            reset_pin: false,
            data: 0,
            signal: 0,
            step_idx: 0,
            prescaler_count: 0,
            vck_level: false,
            vck_edge: false,
            last_sample: 0,
        }
    }

    /// Resets the internal predictor, step index, prescaler, and output while preserving
    /// hardware configuration (`variant`, `bit_width`, `s1`, `s2`).
    pub fn reset(&mut self) {
        self.signal = 0;
        self.step_idx = 0;
        self.prescaler_count = 0;
        self.vck_level = false;
        self.vck_edge = false;
        self.last_sample = 0;
    }

    /// Sets the `RESET` pin state. While `active` is `true`, the predictor, step index,
    /// prescaler, and output are held cleared and no `VCK` edges are produced.
    pub fn set_reset(&mut self, active: bool) {
        self.reset_pin = active;
        if active {
            self.reset();
        }
    }

    /// Returns whether the `RESET` pin is currently asserted.
    #[must_use]
    pub const fn is_reset(&self) -> bool {
        self.reset_pin
    }

    /// Selects 3-bit or 4-bit ADPCM decoding (`4B/3B` pin).
    pub fn set_bit_width(&mut self, width: BitWidth) {
        self.bit_width = width;
    }

    /// Sets the `S1` and `S2` prescaler select pins.
    pub fn set_s1_s2(&mut self, s1: bool, s2: bool) {
        self.s1 = s1;
        self.s2 = s2;
        if let Some(div) = self.clocks_per_sample()
            && self.prescaler_count >= div
        {
            self.prescaler_count %= div;
        }
    }

    /// Sets `S1` and `S2` from a 2-bit selector where bit 0 is `S1` and bit 1 is `S2`.
    pub fn set_prescaler_code(&mut self, code: u8) {
        self.set_s1_s2((code & 1) != 0, (code & 2) != 0);
    }

    /// Returns the master clock divider per `VCK` sample period, or `None` when configured for
    /// external/slave `VCK` mode (`MSM5205` with `S1=1, S2=1`).
    #[must_use]
    pub const fn clocks_per_sample(&self) -> Option<u32> {
        match (self.variant, self.s1, self.s2) {
            (ChipVariant::Msm5205, false, false) => Some(96),
            (ChipVariant::Msm5205, false, true) => Some(64),
            (ChipVariant::Msm5205, true, false) => Some(48),
            (ChipVariant::Msm5205, true, true) => None,
            (ChipVariant::Msm6585, false, false) => Some(160),
            (ChipVariant::Msm6585, false, true) => Some(80),
            (ChipVariant::Msm6585, true, false) => Some(40),
            (ChipVariant::Msm6585, true, true) => Some(20),
        }
    }

    /// Latches the 4-bit ADPCM data pins `D3..D0`.
    ///
    /// In 3-bit mode (`BitWidth::Bit3`), `D3..D1` carry `(sign, mag1, mag0)` and `D0` is ignored.
    pub fn write_data(&mut self, nibble: u8) {
        self.data = nibble & 0x0F;
    }

    /// Convenience helper for 3-bit mode: latches a 3-bit code in bits `2..0` onto `D3..D1`
    /// with `D0 = 0`.
    pub fn write_data_3bit(&mut self, code: u8) {
        self.data = (code & 0x07) << 1;
    }

    /// Returns the raw 12-bit signed ADPCM predictor (`-2048..=2047`).
    #[must_use]
    pub const fn signal(&self) -> i32 {
        self.signal
    }

    /// Returns the 10-bit signed DAC value (`signal >> 2`, `-512..=511`).
    #[must_use]
    pub const fn dac_10bit(&self) -> i16 {
        (self.signal >> 2) as i16
    }

    /// Returns the most recently generated 16-bit signed mono output sample.
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last_sample
    }

    /// Returns the most recently generated sample as dual-mono `(sample, sample)`.
    #[must_use]
    pub const fn output_stereo(&self) -> (i16, i16) {
        (self.last_sample, self.last_sample)
    }

    /// Returns the current `VCK` square-wave pin level.
    #[must_use]
    pub const fn vck_level(&self) -> bool {
        self.vck_level
    }

    /// Returns `true` if a `VCK` strobe edge has occurred since the last [`Self::take_vck_edge`].
    #[must_use]
    pub const fn vck_edge(&self) -> bool {
        self.vck_edge
    }

    /// Reads and clears the latched `VCK` strobe edge indicator.
    ///
    /// Host drivers typically poll this after [`Self::step_clocks`] to fire a CPU NMI/IRQ once
    /// per `VCK` pulse.
    pub fn take_vck_edge(&mut self) -> bool {
        let edge = self.vck_edge;
        self.vck_edge = false;
        edge
    }

    /// Clocks a single `VCK` edge directly, decoding the currently latched ADPCM data (unless
    /// `RESET` is asserted), setting `vck_edge`, and returning the updated `i16` output sample.
    ///
    /// Useful both in external/slave `VCK` mode (`MSM5205` `S1=1, S2=1`) and in host schedulers
    /// that already run at the exact sample rate.
    pub fn step_vck(&mut self) -> i16 {
        if self.reset_pin {
            self.signal = 0;
            self.step_idx = 0;
            self.last_sample = 0;
            return 0;
        }
        let s = match self.bit_width {
            BitWidth::Bit4 => decode_4bit(self.data, &mut self.signal, &mut self.step_idx),
            BitWidth::Bit3 => decode_3bit(self.data >> 1, &mut self.signal, &mut self.step_idx),
        };
        self.vck_edge = true;
        // 12-bit signed (-2048..=2047) -> full-scale i16 (-32768..=32752).
        let sample = (s << 4).clamp(-32768, 32767) as i16;
        self.last_sample = sample;
        sample
    }

    /// Advances the internal master clock prescaler by `master_clocks` ticks.
    ///
    /// Returns the number of `VCK` strobe edges triggered during this interval. On each edge,
    /// the latched ADPCM nibble is decoded and [`Self::vck_edge`] is latched to `true`.
    /// When `RESET` is asserted or the chip is in external `VCK` mode, returns `0`.
    pub fn step_clocks(&mut self, master_clocks: u32) -> u32 {
        if self.reset_pin {
            return 0;
        }
        let Some(div) = self.clocks_per_sample() else {
            return 0;
        };
        let total = u64::from(self.prescaler_count) + u64::from(master_clocks);
        let edges = (total / u64::from(div)) as u32;
        self.prescaler_count = (total % u64::from(div)) as u32;
        self.vck_level = self.prescaler_count < (div / 2);
        for _ in 0..edges {
            self.step_vck();
        }
        edges
    }
}

impl Stateful for Msm5205 {
    /// Section `5205`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"5205", 1, |io, _| {
            self.variant.state(io);
            self.bit_width.state(io);
            self.s1.state(io);
            self.s2.state(io);
            self.reset_pin.state(io);
            self.data.state(io);
            self.signal.state(io);
            self.step_idx.state(io);
            self.prescaler_count.state(io);
            self.vck_level.state(io);
            self.vck_edge.state(io);
            self.last_sample.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prescaler_dividers_match_msm5205_and_msm6585_datasheets() {
        let mut chip = Msm5205::with_variant(ChipVariant::Msm5205);
        chip.set_s1_s2(false, false);
        assert_eq!(chip.clocks_per_sample(), Some(96));
        chip.set_s1_s2(false, true);
        assert_eq!(chip.clocks_per_sample(), Some(64));
        chip.set_s1_s2(true, false);
        assert_eq!(chip.clocks_per_sample(), Some(48));
        chip.set_s1_s2(true, true);
        assert_eq!(chip.clocks_per_sample(), None);

        let mut chip6585 = Msm5205::with_variant(ChipVariant::Msm6585);
        chip6585.set_prescaler_code(0b00);
        assert_eq!(chip6585.clocks_per_sample(), Some(160));
        chip6585.set_prescaler_code(0b10);
        assert_eq!(chip6585.clocks_per_sample(), Some(80));
        chip6585.set_prescaler_code(0b01);
        assert_eq!(chip6585.clocks_per_sample(), Some(40));
        chip6585.set_prescaler_code(0b11);
        assert_eq!(chip6585.clocks_per_sample(), Some(20));
    }

    #[test]
    fn four_bit_adpcm_quantizer_and_clamping() {
        let mut signal = 0i32;
        let mut step_idx = 0i32;

        // Nibble 0 at step=16: diff = 16 >> 3 = 2, step_idx clamps at 0.
        assert_eq!(decode_4bit(0x0, &mut signal, &mut step_idx), 2);
        assert_eq!(step_idx, 0);

        // Nibble 7 at step=16: diff = 2 + 4 + 8 + 16 = 30 -> signal = 32, step_idx = 8.
        assert_eq!(decode_4bit(0x7, &mut signal, &mut step_idx), 32);
        assert_eq!(step_idx, 8);

        // Saturate positive predictor and step index.
        for _ in 0..24 {
            decode_4bit(0x7, &mut signal, &mut step_idx);
        }
        assert_eq!(signal, 2047);
        assert_eq!(step_idx, 48);

        // Saturate negative predictor.
        for _ in 0..24 {
            decode_4bit(0xF, &mut signal, &mut step_idx);
        }
        assert_eq!(signal, -2048);
        assert_eq!(step_idx, 48);

        // Small nibbles relax step_idx back down to 0.
        for _ in 0..60 {
            decode_4bit(0x0, &mut signal, &mut step_idx);
        }
        assert_eq!(step_idx, 0);
    }

    #[test]
    fn three_bit_adpcm_decoding_ignores_d0_and_clamps() {
        let mut a = Msm5205::new();
        let mut b = Msm5205::new();
        a.set_bit_width(BitWidth::Bit3);
        b.set_bit_width(BitWidth::Bit3);

        // D0 = 0 vs D0 = 1 must produce identical outputs in 3-bit mode.
        for code in 0..8u8 {
            a.write_data(code << 1);
            b.write_data((code << 1) | 1);
            assert_eq!(a.step_vck(), b.step_vck());
            assert_eq!(a.signal(), b.signal());
            assert_eq!(a.step_idx, b.step_idx);
        }

        // Verify exact first step with code 0b011 (+7/4 * 16 = +28) and step_idx = 6.
        let mut c = Msm5205::new();
        c.set_bit_width(BitWidth::Bit3);
        c.write_data_3bit(0b011);
        c.step_vck();
        assert_eq!(c.signal(), 28);
        assert_eq!(c.step_idx, 6);
        assert_eq!(c.dac_10bit(), 7);
        assert_eq!(c.output(), 28 << 4);

        // Saturate positive and negative limits.
        c.write_data_3bit(0b011);
        for _ in 0..30 {
            c.step_vck();
        }
        assert_eq!(c.signal(), 2047);
        assert_eq!(c.step_idx, 48);

        c.write_data_3bit(0b111);
        for _ in 0..30 {
            c.step_vck();
        }
        assert_eq!(c.signal(), -2048);
        assert_eq!(c.step_idx, 48);
    }

    #[test]
    fn vck_strobe_edge_and_reset_pin_behavior() {
        let mut chip = Msm5205::new();
        chip.set_s1_s2(true, false); // /48 divider
        chip.write_data(0x05);

        // 47 clocks: no edge yet, second half of divider period has VCK low.
        assert_eq!(chip.step_clocks(10), 0);
        assert!(chip.vck_level());
        assert_eq!(chip.step_clocks(37), 0);
        assert!(!chip.vck_level());
        assert!(!chip.vck_edge());
        assert_eq!(chip.signal(), 0);

        // 1 more clock completes 48: 1 VCK edge fires and latches.
        assert_eq!(chip.step_clocks(1), 1);
        assert!(chip.vck_edge());
        assert!(chip.take_vck_edge());
        assert!(!chip.take_vck_edge());
        assert!(chip.signal() > 0);
        assert_eq!(chip.output_stereo(), (chip.output(), chip.output()));

        // Asserting RESET clears predictor/step/output and suppresses VCK edges.
        chip.set_reset(true);
        assert!(chip.is_reset());
        assert_eq!(chip.signal(), 0);
        assert_eq!(chip.step_idx, 0);
        assert_eq!(chip.output(), 0);
        assert_eq!(chip.step_clocks(200), 0);
        assert!(!chip.vck_edge());
        assert_eq!(chip.step_vck(), 0);

        // Releasing RESET resumes clocking from 0.
        chip.set_reset(false);
        assert_eq!(chip.step_clocks(96), 2);
        assert!(chip.take_vck_edge());
        assert!(chip.signal() > 0);
    }

    #[test]
    fn external_vck_mode_ignores_internal_clocks_but_accepts_step_vck() {
        let mut chip = Msm5205::with_variant(ChipVariant::Msm5205);
        chip.set_s1_s2(true, true);
        chip.write_data(0x06);

        assert_eq!(chip.step_clocks(1000), 0);
        assert!(!chip.vck_edge());

        let s = chip.step_vck();
        assert!(s > 0);
        assert!(chip.take_vck_edge());
    }

    #[test]
    fn state_roundtrip_and_layout_pin() {
        let mut chip = Msm5205::with_variant(ChipVariant::Msm6585);
        chip.set_bit_width(BitWidth::Bit3);
        chip.set_s1_s2(false, true);
        chip.write_data_3bit(0b010);
        chip.step_clocks(125);

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Msm5205::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        // Continue stepping both to verify bit-exact determinism.
        for code in [0b011u8, 0b101, 0b110, 0b001, 0b010] {
            chip.write_data_3bit(code);
            restored.write_data_3bit(code);
            assert_eq!(chip.step_clocks(90), restored.step_clocks(90));
            assert_eq!(chip.output(), restored.output());
            assert_eq!(chip.take_vck_edge(), restored.take_vck_edge());
        }

        let mut probe = StateIo::probe();
        Msm5205::new().state(&mut probe);
        assert_eq!(probe.shape(), "5205v1{1,1,1,1,1,1,4,4,4,1,1,2,}");
        assert_eq!(probe.shape_hash(), 12_431_454_335_706_450_134);
    }

    #[test]
    fn vck_sample_rates_match_384khz_and_640khz_datasheets() {
        // MSM5205 @ 384 kHz: S1=0,S2=0 -> 4 kHz; S1=0,S2=1 -> 6 kHz; S1=1,S2=0 -> 8 kHz.
        for &(s1, s2, expected_hz) in
            &[(false, false, 4_000u32), (false, true, 6_000), (true, false, 8_000)]
        {
            let mut chip = Msm5205::with_variant(ChipVariant::Msm5205);
            chip.set_s1_s2(s1, s2);
            assert_eq!(chip.step_clocks(384_000), expected_hz);
        }

        // MSM6585 @ 640 kHz: /160 -> 4 kHz, /80 -> 8 kHz, /40 -> 16 kHz, /20 -> 32 kHz.
        for &(code, expected_hz) in
            &[(0b00u8, 4_000u32), (0b10, 8_000), (0b01, 16_000), (0b11, 32_000)]
        {
            let mut chip = Msm5205::with_variant(ChipVariant::Msm6585);
            chip.set_prescaler_code(code);
            assert_eq!(chip.step_clocks(640_000), expected_hz);
        }
    }
}
