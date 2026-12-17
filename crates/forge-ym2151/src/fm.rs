//! Yamaha YM2151 (OPM) 4-operator FM synthesis engine.
//!
//! Sources (facts only): Yamaha *YM2151 FM Operator Type-M (OPM) Application Manual*.

use std::f64::consts::PI;

/// Envelope generator phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvState {
    /// Silent / inactive.
    Off = 0,
    /// Attack ramp toward zero attenuation.
    Attack = 1,
    /// Primary decay (`D1R`) toward sustain level (`D1L`).
    Decay1 = 2,
    /// Secondary decay (`D2R`) after reaching sustain level.
    Decay2 = 3,
    /// Release ramp (`RR`) after key-off.
    Release = 4,
}

impl EnvState {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Attack),
            2 => Some(Self::Decay1),
            3 => Some(Self::Decay2),
            4 => Some(Self::Release),
            _ => None,
        }
    }
}

/// Single OPM FM operator state.
#[derive(Debug, Clone)]
pub struct FmOperator {
    /// Fine detune (`0..=7`, `$40..$5F` bits 6..4).
    pub dt1: u8,
    /// Frequency multiplier (`0..=15`, `$40..$5F` bits 3..0; `0` = 0.5x).
    pub mul: u8,
    /// Total Level (`0..=127`, `$60..$7F` bits 6..0; 0.75 dB steps).
    pub tl: u8,
    /// Key Scale (`0..=3`, `$80..$9F` bits 7..6).
    pub ks: u8,
    /// Attack Rate (`0..=31`, `$80..$9F` bits 4..0).
    pub ar: u8,
    /// Amplitude Modulation enable (`$A0..$BF` bit 7).
    pub ams_en: bool,
    /// Primary Decay Rate (`0..=31`, `$A0..$BF` bits 4..0).
    pub d1r: u8,
    /// Coarse detune (`0..=3`, `$C0..$DF` bits 7..6).
    pub dt2: u8,
    /// Secondary Decay Rate (`0..=31`, `$C0..$DF` bits 4..0).
    pub d2r: u8,
    /// Primary Decay / Sustain Level (`0..=15`, `$E0..$FF` bits 7..4).
    pub d1l: u8,
    /// Release Rate (`0..=15`, `$E0..$FF` bits 3..0).
    pub rr: u8,
    /// 20-bit phase accumulator.
    pub phase: u32,
    /// 10-bit envelope attenuation (`0` = loudest, `1023` = silent).
    pub env_level: u16,
    /// Current envelope phase.
    pub env_state: EnvState,
    /// Key-on latch from register `$08`.
    pub key_on: bool,
    /// Previous two outputs (used for M1 self-feedback).
    pub out_prev: [i32; 2],
    /// Cached unmodulated 20-bit phase increment per FM sample.
    pub(crate) phase_inc: u32,
}

impl Default for FmOperator {
    fn default() -> Self {
        Self::new()
    }
}

impl FmOperator {
    /// Creates a silent, keyed-off OPM operator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            dt1: 0,
            mul: 0,
            tl: 127,
            ks: 0,
            ar: 0,
            ams_en: false,
            d1r: 0,
            dt2: 0,
            d2r: 0,
            d1l: 0,
            rr: 15,
            phase: 0,
            env_level: 1023,
            env_state: EnvState::Off,
            key_on: false,
            out_prev: [0; 2],
            phase_inc: 0,
        }
    }

    /// Triggers key-on or key-off transition.
    pub fn set_key(&mut self, on: bool) {
        if on && !self.key_on {
            self.key_on = true;
            self.trigger_attack();
        } else if !on && self.key_on {
            self.key_on = false;
            if self.env_state != EnvState::Off {
                self.env_state = EnvState::Release;
            }
        }
    }

    /// Starts an attack phase immediately (used by key-on and CSM).
    pub(crate) fn trigger_attack(&mut self) {
        self.phase = 0;
        if self.ar >= 31 {
            self.env_level = 0;
            self.env_state = EnvState::Decay1;
        } else {
            self.env_state = EnvState::Attack;
        }
    }
}

/// Single 4-operator OPM FM channel.
#[derive(Debug, Clone)]
pub struct FmChannel {
    /// Four operators in logical chain order `[M1, C1, M2, C2]`.
    pub ops: [FmOperator; 4],
    /// 7-bit Key Code (`$28..$2F`, bits 6..4 = octave, bits 3..0 = note).
    pub kc: u8,
    /// 6-bit Key Fraction (`$30..$37` bits 7..2, `0..=63`).
    pub kf: u8,
    /// 3-bit connection algorithm (`0..=7`, `$20..$27` bits 2..0).
    pub algo: u8,
    /// 3-bit M1 feedback level (`0..=7`, `$20..$27` bits 5..3).
    pub feedback: u8,
    /// Right channel output enable (`$20..$27` bit 7).
    pub pan_r: bool,
    /// Left channel output enable (`$20..$27` bit 6).
    pub pan_l: bool,
    /// Phase Modulation Sensitivity (`0..=7`, `$38..$3F` bits 6..4).
    pub pms: u8,
    /// Amplitude Modulation Sensitivity (`0..=3`, `$38..$3F` bits 1..0).
    pub ams: u8,
}

impl Default for FmChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl FmChannel {
    /// Creates a silent OPM channel with both outputs disabled (reset state).
    #[must_use]
    pub fn new() -> Self {
        Self {
            ops: std::array::from_fn(|_| FmOperator::new()),
            kc: 0,
            kf: 0,
            algo: 0,
            feedback: 0,
            pan_r: false,
            pan_l: false,
            pms: 0,
            ams: 0,
        }
    }
}

/// Maps 4-bit YM2151 KC note nibble (`0..=15`) to chromatic semitone index (`0..=11`, C#..C).
///
/// Unused codes `3, 7, 11, 15` fold to the immediately preceding semitone on hardware.
const KC_NOTE_TO_SEMI: [u8; 16] = [0, 1, 2, 2, 3, 4, 5, 5, 6, 7, 8, 8, 9, 10, 11, 11];

/// Coarse detune (`DT2`) offsets in 1/64-semitone (KF) units (Yamaha YM2151 Application Manual:
/// ratios `1.00, 1.41, 1.57, 1.73`, i.e., `0, +600, +781, +950` cents).
const DT2_KF_OFFSET: [i32; 4] = [0, 384, 500, 608];

/// Phase modulation sensitivity (`PMS`) depth scale in KF units at `PMD = 127`.
const PMS_KF_SCALE: [i32; 8] = [0, 3, 6, 13, 26, 51, 205, 410];

/// Yamaha OPM/OPN fine detune table: `DT1_TABLE[dt1 & 3][keycode]`.
const DT1_TABLE: [[u8; 32]; 4] = [
    [
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0,
    ],
    [
        0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8,
        8, 8,
    ],
    [
        1, 1, 1, 1, 2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8, 9, 10, 11, 12, 13, 14,
        16, 16, 16, 16,
    ],
    [
        2, 2, 2, 2, 2, 3, 3, 3, 4, 4, 4, 5, 5, 6, 6, 7, 8, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19,
        20, 22, 22, 22, 22,
    ],
];

/// Envelope generator increment pattern (indexed by `(row, eg_cycle_mod_8)`).
///
/// - Rows `0..=3`: `eff_rate < 48` (`hi <= 11`, `lo = 0..=3`), averages `0.50, 0.625, 0.75, 0.875`.
/// - Rows `4..=7`: `eff_rate = 48..=51` (`hi = 12`, `lo = 0..=3`), averages `1.00, 1.25, 1.50, 1.75`.
/// - Rows `8..=11`: `eff_rate = 52..=55` (`hi = 13`, `lo = 0..=3`), averages `2.00, 2.50, 3.00, 3.50`.
/// - Rows `12..=15`: `eff_rate = 56..=59` (`hi = 14`, `lo = 0..=3`), averages `4.00, 5.00, 6.00, 7.00`.
/// - Row `16`: `eff_rate = 60..=63` (`hi = 15`), constant `8` steps/EG tick.
const EG_INC: [[u8; 8]; 17] = [
    [0, 1, 0, 1, 0, 1, 0, 1],
    [0, 1, 0, 1, 1, 1, 0, 1],
    [0, 1, 1, 1, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 2, 1, 1, 1, 2],
    [1, 2, 1, 2, 1, 2, 1, 2],
    [1, 2, 2, 2, 1, 2, 2, 2],
    [2, 2, 2, 2, 2, 2, 2, 2],
    [2, 2, 2, 4, 2, 2, 2, 4],
    [2, 4, 2, 4, 2, 4, 2, 4],
    [2, 4, 4, 4, 2, 4, 4, 4],
    [4, 4, 4, 4, 4, 4, 4, 4],
    [4, 4, 4, 8, 4, 4, 4, 8],
    [4, 8, 4, 8, 4, 8, 4, 8],
    [4, 8, 8, 8, 4, 8, 8, 8],
    [8, 8, 8, 8, 8, 8, 8, 8],
];

/// Precomputed sine, exponential, and pitch lookup tables for YM2151 synthesis.
pub(crate) struct FmTables {
    /// 1024-entry full-wave log-sine table (12-bit 4.8 fixed-point attenuation).
    sin_att: [u16; 1024],
    /// Pre-shifted linear magnitude for every non-zero `total_att` (`0..3328`).
    exp_full: [i16; 3328],
    /// Top-octave (`OCT = 7`) 20-bit phase increments for 12 semitones * 64 KF steps.
    ///
    /// Calibrated so `KC = 0x4A` (`OCT = 4, NOTE = A, KF = 0`) yields 440.0 Hz at
    /// `3,579,545 / 64 = 55,930.390625 Hz`.
    phase_inc_oct7: [u32; 768],
}

impl FmTables {
    pub(crate) fn build() -> Self {
        let mut sin_att = [0u16; 1024];
        for (i, slot) in sin_att.iter_mut().enumerate() {
            let phase = (i as f64 + 0.5) * (2.0 * PI) / 1024.0;
            let s = phase.sin().abs();
            let att = if s > 1e-9 { (-s.log2() * 256.0).round() as u16 } else { 0x1FFF };
            *slot = att.min(0x1FFF);
        }
        let mut exp_lut = [0u16; 256];
        for (i, slot) in exp_lut.iter_mut().enumerate() {
            let v = 2.0f64.powf(-(i as f64) / 256.0) * 2048.0;
            *slot = v.round() as u16;
        }
        let mut exp_full = [0i16; 3328];
        for (total_att, slot) in exp_full.iter_mut().enumerate() {
            let shift = total_att >> 8;
            let mag = i32::from(exp_lut[total_att & 0xFF]) << 2;
            *slot = (mag >> shift) as i16;
        }
        // Index 512 (semitone 8 = A, KF = 0) at octave 7 is A7 = 3520.0 Hz at phiM = 3.579545 MHz.
        let sample_rate = 3_579_545.0 / 64.0;
        let a7_hz = 440.0 * 8.0;
        let mut phase_inc_oct7 = [0u32; 768];
        for (i, slot) in phase_inc_oct7.iter_mut().enumerate() {
            let freq = a7_hz * 2.0f64.powf((i as f64 - 512.0) / 768.0);
            *slot = ((freq / sample_rate) * 1_048_576.0).round() as u32;
        }
        Self { sin_att, exp_full, phase_inc_oct7 }
    }

    /// Computes a 20-bit phase increment for an operator given `(kc, kf, dt1, dt2, mul)` and an
    /// optional LFO pitch modulation delta in 1/64-semitone (KF) units.
    #[inline(always)]
    pub(crate) fn calc_phase_inc(
        &self,
        kc: u8,
        kf: u8,
        dt1: u8,
        dt2: u8,
        mul: u8,
        pm_kf_delta: i32,
    ) -> u32 {
        let oct = i32::from((kc >> 4) & 7);
        let semi = i32::from(KC_NOTE_TO_SEMI[usize::from(kc & 0x0F)]);
        let total_kf = ((oct * 12 + semi) * 64
            + i32::from(kf & 0x3F)
            + DT2_KF_OFFSET[usize::from(dt2 & 3)]
            + pm_kf_delta)
            .clamp(0, 768 * 8 - 1);
        let eff_oct = (total_kf / 768) as u32;
        let rem = (total_kf % 768) as usize;
        let base_inc = self.phase_inc_oct7[rem] >> (7 - eff_oct);
        let keycode = usize::from((kc >> 2) & 31);
        let dt_mag = u32::from(DT1_TABLE[usize::from(dt1 & 3)][keycode]);
        let detuned = if dt1 & 4 != 0 {
            base_inc.wrapping_sub(dt_mag)
        } else {
            base_inc.wrapping_add(dt_mag)
        } & 0x1FFFF;
        if mul == 0 { detuned >> 1 } else { detuned.wrapping_mul(u32::from(mul)) }
    }

    /// Evaluates one sine operator given 10-bit phase and 10-bit attenuation (`0..=1023`).
    /// Returns a signed 14-bit sample (`-8192..=8191`).
    #[inline(always)]
    pub(crate) fn eval_op(&self, phase10: u32, att10: u16) -> i32 {
        if att10 >= 832 {
            return 0;
        }
        let idx = (phase10 & 0x3FF) as usize;
        let total_att = usize::from(self.sin_att[idx]) + (usize::from(att10) << 2);
        if total_att >= 3328 {
            return 0;
        }
        let out = i32::from(self.exp_full[total_att]);
        let sign = -((idx >> 9) as i32);
        (out ^ sign).wrapping_sub(sign)
    }

    /// Evaluates Channel 7 Operator 4 noise output given 1-bit LFSR state and 10-bit attenuation.
    ///
    /// On YM2151 (OPM) silicon, noise amplitude is linear in the inverted 10-bit attenuation
    /// (`(att10 ^ 0x3FF) << 1`), peaking at `2046` (1/4 of full sine scale).
    #[inline(always)]
    pub(crate) fn eval_noise(&self, noise_high: bool, att10: u16) -> i32 {
        if att10 >= 0x3FF {
            return 0;
        }
        let mag = i32::from((att10 & 0x3FF) ^ 0x3FF) << 1;
        if noise_high { mag } else { -mag }
    }
}

/// Computes the LFO pitch modulation delta in KF units for a channel.
#[inline(always)]
pub(crate) fn calc_pm_kf_delta(pms: u8, pmd: u8, pm_wave: i8) -> i32 {
    if pms == 0 || pmd == 0 || pm_wave == 0 {
        return 0;
    }
    (i32::from(pm_wave) * i32::from(pmd & 0x7F) * PMS_KF_SCALE[usize::from(pms & 7)]) >> 14
}

/// Advances one OPM channel by one native FM sample, returning `(left, right)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn step_fm_channel(
    ch: &mut FmChannel,
    eg_clock: u32,
    tick_eg: bool,
    lfo_am: u16,
    pm_wave: i8,
    pmd: u8,
    noise_op4: Option<bool>,
    tables: &FmTables,
) -> (i32, i32) {
    let pm_delta = calc_pm_kf_delta(ch.pms, pmd, pm_wave);

    // Fast path when all 4 operators are completely silent and off.
    let all_off = ch.ops[0].env_state == EnvState::Off
        && ch.ops[1].env_state == EnvState::Off
        && ch.ops[2].env_state == EnvState::Off
        && ch.ops[3].env_state == EnvState::Off
        && ch.ops[0].env_level >= 832
        && ch.ops[1].env_level >= 832
        && ch.ops[2].env_level >= 832
        && ch.ops[3].env_level >= 832;
    if all_off {
        for op in &mut ch.ops {
            let inc = if pm_delta == 0 {
                op.phase_inc
            } else {
                tables.calc_phase_inc(ch.kc, ch.kf, op.dt1, op.dt2, op.mul, pm_delta)
            };
            op.phase = op.phase.wrapping_add(inc) & 0xF_FFFF;
        }
        ch.ops[0].out_prev[1] = ch.ops[0].out_prev[0];
        ch.ops[0].out_prev[0] = 0;
        return (0, 0);
    }

    if pm_delta == 0 {
        for op in &mut ch.ops {
            op.phase = op.phase.wrapping_add(op.phase_inc) & 0xF_FFFF;
        }
    } else {
        for op in &mut ch.ops {
            let inc = tables.calc_phase_inc(ch.kc, ch.kf, op.dt1, op.dt2, op.mul, pm_delta);
            op.phase = op.phase.wrapping_add(inc) & 0xF_FFFF;
        }
    }

    if tick_eg {
        step_fm_eg(ch, eg_clock);
    }

    // YM2151 AMS scaling: 0 = off, 1 = 23.9 dB, 2 = 47.8 dB, 3 = 95.6 dB.
    let am_val: u16 = match ch.ams & 3 {
        1 => lfo_am,
        2 => lfo_am << 1,
        3 => lfo_am << 2,
        _ => 0,
    };
    let att_for = |op: &FmOperator| -> u16 {
        let am = if op.ams_en { am_val } else { 0 };
        op.env_level.saturating_add(u16::from(op.tl) << 3).saturating_add(am).min(1023)
    };

    // Op 0 (M1) with feedback.
    let fb_mod = if ch.feedback == 0 {
        0
    } else {
        (ch.ops[0].out_prev[0] + ch.ops[0].out_prev[1]) >> (10 - ch.feedback)
    };
    let p0 = ((ch.ops[0].phase >> 10) as i32).wrapping_add(fb_mod) as u32;
    let out0 = tables.eval_op(p0, att_for(&ch.ops[0]));
    ch.ops[0].out_prev[1] = ch.ops[0].out_prev[0];
    ch.ops[0].out_prev[0] = out0;

    if !ch.pan_l && !ch.pan_r {
        return (0, 0);
    }

    let p1_base = (ch.ops[1].phase >> 10) as i32;
    let p2_base = (ch.ops[2].phase >> 10) as i32;
    let p3_base = (ch.ops[3].phase >> 10) as i32;
    let att1 = att_for(&ch.ops[1]);
    let att2 = att_for(&ch.ops[2]);
    let att3 = att_for(&ch.ops[3]);

    let eval_op3 = |phase_mod: i32| -> i32 {
        match noise_op4 {
            Some(noise_high) => tables.eval_noise(noise_high, att3),
            None => tables.eval_op((p3_base + phase_mod) as u32, att3),
        }
    };

    let mix = match ch.algo & 7 {
        0 => {
            // M1 -> C1 -> M2 -> C2
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op((p2_base + (out1 >> 1)) as u32, att2);
            eval_op3(out2 >> 1)
        }
        1 => {
            // (M1 + C1) -> M2 -> C2
            let out1 = tables.eval_op(p1_base as u32, att1);
            let out2 = tables.eval_op((p2_base + ((out0 + out1) >> 1)) as u32, att2);
            eval_op3(out2 >> 1)
        }
        2 => {
            // (M1 + (C1 -> M2)) -> C2
            let out1 = tables.eval_op(p1_base as u32, att1);
            let out2 = tables.eval_op((p2_base + (out1 >> 1)) as u32, att2);
            eval_op3((out0 + out2) >> 1)
        }
        3 => {
            // ((M1 -> C1) + M2) -> C2
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            eval_op3((out1 + out2) >> 1)
        }
        4 => {
            // (M1 -> C1) + (M2 -> C2)
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            let out3 = eval_op3(out2 >> 1);
            out1 + out3
        }
        5 => {
            // M1 -> (C1 + M2 + C2)
            let m = out0 >> 1;
            let out1 = tables.eval_op((p1_base + m) as u32, att1);
            let out2 = tables.eval_op((p2_base + m) as u32, att2);
            let out3 = eval_op3(m);
            out1 + out2 + out3
        }
        6 => {
            // (M1 -> C1) + M2 + C2
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            let out3 = eval_op3(0);
            out1 + out2 + out3
        }
        7 => {
            // M1 + C1 + M2 + C2
            let out1 = tables.eval_op(p1_base as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            let out3 = eval_op3(0);
            out0 + out1 + out2 + out3
        }
        _ => unreachable!(),
    };

    let l = if ch.pan_l { mix } else { 0 };
    let r = if ch.pan_r { mix } else { 0 };
    (l, r)
}

/// Advances the envelope generator for all 4 operators on `ch` (called every 3rd FM sample).
fn step_fm_eg(ch: &mut FmChannel, eg_clock: u32) {
    let keycode = (ch.kc >> 2) & 31;
    for op in &mut ch.ops {
        if matches!(op.env_state, EnvState::Off) {
            continue;
        }
        if op.env_state == EnvState::Decay1 {
            let sl_target = if op.d1l == 15 { 992 } else { u16::from(op.d1l) << 5 };
            if op.env_level >= sl_target {
                op.env_state = EnvState::Decay2;
            }
        }
        let ksr = keycode >> (3 - (op.ks & 3));
        let raw_rate = match op.env_state {
            EnvState::Attack => op.ar * 2,
            EnvState::Decay1 => op.d1r * 2,
            EnvState::Decay2 => op.d2r * 2,
            EnvState::Release => op.rr * 4 + 2,
            EnvState::Off => 0,
        };
        if raw_rate > 0 {
            let eff_rate = (raw_rate + ksr).min(63);
            let hi = eff_rate >> 2;
            let lo = eff_rate & 3;
            let shift = u32::from(11u8.saturating_sub(hi));
            if (eg_clock & ((1u32 << shift) - 1)) == 0 {
                let step_idx = ((eg_clock >> shift) & 7) as usize;
                let row = match hi {
                    0 => 0,
                    1..=11 => usize::from(lo),
                    12 => usize::from(4 + lo),
                    13 => usize::from(8 + lo),
                    14 => usize::from(12 + lo),
                    _ => 16,
                };
                let delta = u16::from(EG_INC[row][step_idx]);
                match op.env_state {
                    EnvState::Attack => {
                        if eff_rate >= 62 {
                            op.env_level = 0;
                        } else if delta > 0 {
                            let step = ((u32::from(op.env_level) * u32::from(delta)) >> 4) + 1;
                            op.env_level = op.env_level.saturating_sub(step as u16);
                        }
                        if op.env_level == 0 {
                            op.env_state = EnvState::Decay1;
                        }
                    }
                    EnvState::Decay1 => {
                        let sl_target = if op.d1l == 15 { 992 } else { u16::from(op.d1l) << 5 };
                        op.env_level = op.env_level.saturating_add(delta).min(1023);
                        if op.env_level >= sl_target {
                            op.env_state = EnvState::Decay2;
                        }
                    }
                    EnvState::Decay2 | EnvState::Release => {
                        op.env_level = op.env_level.saturating_add(delta).min(1023);
                        if op.env_level >= 1023 {
                            op.env_state = EnvState::Off;
                        }
                    }
                    EnvState::Off => {}
                }
            }
        }
    }
}
