//! Yamaha YM2203 (OPN) 3-channel, 4-operator FM synthesis engine.
//!
//! Sources (facts only): Yamaha *YM2203 FM Operator Type-N (OPN) Application Manual*.

use std::f64::consts::PI;

/// Envelope generator phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvState {
    /// Silent / inactive.
    Off = 0,
    /// Attack ramp toward zero attenuation.
    Attack = 1,
    /// Primary decay (`DR`) toward sustain level (`SL`).
    Decay = 2,
    /// Secondary decay (`SR`) after sustain level.
    Sustain = 3,
    /// Release ramp (`RR`) after key-off.
    Release = 4,
}

impl EnvState {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Attack),
            2 => Some(Self::Decay),
            3 => Some(Self::Sustain),
            4 => Some(Self::Release),
            _ => None,
        }
    }
}

/// Single OPN FM operator state.
#[derive(Debug, Clone)]
pub struct FmOperator {
    /// Detune (`0..=7`, `$30..$3E` bits 6..4).
    pub dt: u8,
    /// Frequency multiplier (`0..=15`, `$30..$3E` bits 3..0; `0` = 0.5x).
    pub mul: u8,
    /// Total Level (`0..=127`, `$40..$4E` bits 6..0; 0.75 dB steps).
    pub tl: u8,
    /// Key Scale (`0..=3`, `$50..$5E` bits 7..6).
    pub ks: u8,
    /// Attack Rate (`0..=31`, `$50..$5E` bits 4..0).
    pub ar: u8,
    /// Decay Rate (`0..=31`, `$60..$6E` bits 4..0).
    pub dr: u8,
    /// Sustain Rate / D2R (`0..=31`, `$70..$7E` bits 4..0).
    pub sr: u8,
    /// Sustain Level (`0..=15`, `$80..$8E` bits 7..4).
    pub sl: u8,
    /// Release Rate (`0..=15`, `$80..$8E` bits 3..0).
    pub rr: u8,
    /// SSG-EG mode (`0..=15`, `$90..$9E` bits 3..0; bit 3 = enable).
    pub ssg_eg: u8,
    /// SSG-EG current output inversion flag.
    pub ssg_invert: bool,
    /// 20-bit phase accumulator.
    pub phase: u32,
    /// 10-bit envelope attenuation (`0` = loudest, `1023` = silent).
    pub env_level: u16,
    /// Current envelope phase.
    pub env_state: EnvState,
    /// Key-on latch from register `$28`.
    pub key_on: bool,
    /// Last two outputs (used for Op1 self-feedback).
    pub out_prev: [i32; 2],
    /// Cached 20-bit phase increment per FM sample.
    pub(crate) phase_inc: u32,
}

impl Default for FmOperator {
    fn default() -> Self {
        Self::new()
    }
}

impl FmOperator {
    /// Creates a silent, keyed-off OPN operator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            dt: 0,
            mul: 0,
            tl: 127,
            ks: 0,
            ar: 0,
            dr: 0,
            sr: 0,
            sl: 0,
            rr: 15,
            ssg_eg: 0,
            ssg_invert: false,
            phase: 0,
            env_level: 1023,
            env_state: EnvState::Off,
            key_on: false,
            out_prev: [0; 2],
            phase_inc: 0,
        }
    }

    /// Triggers a key-on or key-off transition.
    pub fn set_key(&mut self, on: bool) {
        if on && !self.key_on {
            self.key_on = true;
            self.trigger_attack();
        } else if !on && self.key_on {
            self.key_on = false;
            if self.env_state != EnvState::Off {
                if self.ssg_eg & 0x08 != 0 && self.ssg_invert {
                    self.env_level = 512u16.saturating_sub(self.env_level);
                }
                self.ssg_invert = false;
                self.env_state = EnvState::Release;
            }
        }
    }

    /// Starts an attack phase immediately (used by key-on and CSM).
    pub(crate) fn trigger_attack(&mut self) {
        self.phase = 0;
        self.ssg_invert = false;
        if self.ar >= 31 {
            self.env_level = 0;
            self.env_state = EnvState::Decay;
        } else {
            self.env_state = EnvState::Attack;
        }
    }
}

/// Single 4-operator OPN FM channel.
#[derive(Debug, Clone)]
pub struct FmChannel {
    /// Four operators in logical order `[Op1, Op2, Op3, Op4]`.
    pub ops: [FmOperator; 4],
    /// 11-bit F-Number (`0..=2047`).
    pub fnum: u16,
    /// 3-bit octave Block (`0..=7`).
    pub block: u8,
    /// Latched high byte written to `$A4..$A6` before `$A0..$A2`.
    pub freq_latch: u8,
    /// 3-bit connection algorithm (`0..=7`).
    pub algo: u8,
    /// 3-bit Op1 self-feedback level (`0..=7`).
    pub feedback: u8,
}

impl Default for FmChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl FmChannel {
    /// Creates a silent OPN FM channel.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ops: std::array::from_fn(|_| FmOperator::new()),
            fnum: 0,
            block: 0,
            freq_latch: 0,
            algo: 0,
            feedback: 0,
        }
    }
}

/// Precomputed log-sine and exponential lookup tables for Yamaha OPN FM synthesis.
pub(crate) struct FmTables {
    sin_att: [u16; 1024],
    exp_full: [i16; 3328],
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
        Self { sin_att, exp_full }
    }

    /// Evaluates one operator given 10-bit phase and 10-bit attenuation (`0..=1023`).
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
}

/// Yamaha OPN detune table: `DT_TABLE[dt & 3][keycode]`.
const DT_TABLE: [[u8; 32]; 4] = [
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

/// Computes one operator's 20-bit phase increment from `(fnum, block, dt, mul)`.
#[inline(always)]
pub(crate) fn calc_phase_inc(fnum: u16, block: u8, dt: u8, mul: u8) -> u32 {
    let keycode = ((block << 2) | ((fnum >> 9) as u8 & 3)) & 31;
    let base_inc = (u32::from(fnum) << block) >> 1;
    let dt_mag = u32::from(DT_TABLE[usize::from(dt & 3)][usize::from(keycode)]);
    let detuned =
        if dt & 4 != 0 { base_inc.wrapping_sub(dt_mag) } else { base_inc.wrapping_add(dt_mag) }
            & 0x1FFFF;
    if mul == 0 { detuned >> 1 } else { detuned.wrapping_mul(u32::from(mul)) }
}

/// Advances one OPN FM channel by one native sample, returning its signed mono output.
pub(crate) fn step_fm_channel(
    ch: &mut FmChannel,
    ch_slot_fnums: Option<([u16; 3], [u8; 3])>,
    eg_clock: u32,
    tick_eg: bool,
    tables: &FmTables,
) -> i32 {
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
            op.phase = op.phase.wrapping_add(op.phase_inc) & 0xF_FFFF;
        }
        ch.ops[0].out_prev[1] = ch.ops[0].out_prev[0];
        ch.ops[0].out_prev[0] = 0;
        return 0;
    }

    for op in &mut ch.ops {
        op.phase = op.phase.wrapping_add(op.phase_inc) & 0xF_FFFF;
    }

    if tick_eg {
        step_fm_eg(ch, ch_slot_fnums, eg_clock);
    }

    let att_for = |op: &FmOperator| -> u16 {
        let env = if (op.ssg_eg & 0x08 != 0) && op.ssg_invert && op.env_state != EnvState::Off {
            512u16.saturating_sub(op.env_level)
        } else {
            op.env_level
        };
        env.saturating_add(u16::from(op.tl) << 3).min(1023)
    };

    let fb_mod = if ch.feedback == 0 {
        0
    } else {
        (ch.ops[0].out_prev[0] + ch.ops[0].out_prev[1]) >> (10 - ch.feedback)
    };
    let p0 = ((ch.ops[0].phase >> 10) as i32).wrapping_add(fb_mod) as u32;
    let out0 = tables.eval_op(p0, att_for(&ch.ops[0]));
    ch.ops[0].out_prev[1] = ch.ops[0].out_prev[0];
    ch.ops[0].out_prev[0] = out0;

    let p1_base = (ch.ops[1].phase >> 10) as i32;
    let p2_base = (ch.ops[2].phase >> 10) as i32;
    let p3_base = (ch.ops[3].phase >> 10) as i32;
    let att1 = att_for(&ch.ops[1]);
    let att2 = att_for(&ch.ops[2]);
    let att3 = att_for(&ch.ops[3]);

    match ch.algo & 7 {
        0 => {
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op((p2_base + (out1 >> 1)) as u32, att2);
            tables.eval_op((p3_base + (out2 >> 1)) as u32, att3)
        }
        1 => {
            let out1 = tables.eval_op(p1_base as u32, att1);
            let out2 = tables.eval_op((p2_base + ((out0 + out1) >> 1)) as u32, att2);
            tables.eval_op((p3_base + (out2 >> 1)) as u32, att3)
        }
        2 => {
            let out1 = tables.eval_op(p1_base as u32, att1);
            let out2 = tables.eval_op((p2_base + (out1 >> 1)) as u32, att2);
            tables.eval_op((p3_base + ((out0 + out2) >> 1)) as u32, att3)
        }
        3 => {
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            tables.eval_op((p3_base + ((out1 + out2) >> 1)) as u32, att3)
        }
        4 => {
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            let out3 = tables.eval_op((p3_base + (out2 >> 1)) as u32, att3);
            out1 + out3
        }
        5 => {
            let m = out0 >> 1;
            let out1 = tables.eval_op((p1_base + m) as u32, att1);
            let out2 = tables.eval_op((p2_base + m) as u32, att2);
            let out3 = tables.eval_op((p3_base + m) as u32, att3);
            out1 + out2 + out3
        }
        6 => {
            let out1 = tables.eval_op((p1_base + (out0 >> 1)) as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            let out3 = tables.eval_op(p3_base as u32, att3);
            out1 + out2 + out3
        }
        7 => {
            let out1 = tables.eval_op(p1_base as u32, att1);
            let out2 = tables.eval_op(p2_base as u32, att2);
            let out3 = tables.eval_op(p3_base as u32, att3);
            out0 + out1 + out2 + out3
        }
        _ => unreachable!(),
    }
}

/// Advances the envelope generator for all 4 operators on `ch` (called every 3rd FM sample).
fn step_fm_eg(ch: &mut FmChannel, ch_slot_fnums: Option<([u16; 3], [u8; 3])>, eg_clock: u32) {
    let ch_kc = ((ch.block << 2) | ((ch.fnum >> 9) as u8 & 3)) & 31;
    for op_idx in 0..4 {
        let op = &mut ch.ops[op_idx];
        if matches!(op.env_state, EnvState::Off) {
            continue;
        }
        let keycode = if let Some((fnums, blocks)) = ch_slot_fnums {
            if op_idx < 3 {
                ((blocks[op_idx] << 2) | ((fnums[op_idx] >> 9) as u8 & 3)) & 31
            } else {
                ch_kc
            }
        } else {
            ch_kc
        };
        if op.env_state == EnvState::Decay {
            let sl_target = if op.sl == 15 { 992 } else { u16::from(op.sl) << 5 };
            if op.env_level >= sl_target {
                op.env_state = EnvState::Sustain;
            }
        }
        let ksr = keycode >> (3 - (op.ks & 3));
        let raw_rate = match op.env_state {
            EnvState::Attack => op.ar * 2,
            EnvState::Decay => op.dr * 2,
            EnvState::Sustain => op.sr * 2,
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
                let mut delta = u16::from(EG_INC[row][step_idx]);
                // SSG-EG scales decay/sustain attenuation rate by 4x on hardware.
                if (op.ssg_eg & 0x08 != 0)
                    && matches!(op.env_state, EnvState::Decay | EnvState::Sustain)
                {
                    delta <<= 2;
                }
                match op.env_state {
                    EnvState::Attack => {
                        if eff_rate >= 62 {
                            op.env_level = 0;
                        } else if delta > 0 {
                            let step = ((u32::from(op.env_level) * u32::from(delta)) >> 4) + 1;
                            op.env_level = op.env_level.saturating_sub(step as u16);
                        }
                        if op.env_level == 0 {
                            op.env_state = EnvState::Decay;
                        }
                    }
                    EnvState::Decay => {
                        let sl_target = if op.sl == 15 { 992 } else { u16::from(op.sl) << 5 };
                        op.env_level = op.env_level.saturating_add(delta).min(1023);
                        if op.env_level >= sl_target {
                            op.env_state = EnvState::Sustain;
                        }
                    }
                    EnvState::Sustain => {
                        op.env_level = op.env_level.saturating_add(delta).min(1023);
                        if (op.ssg_eg & 0x08 != 0) && op.env_level >= 512 {
                            // SSG-EG boundary reached: apply alternate/hold/repeat bits.
                            let alternate = (op.ssg_eg & 0x02) != 0;
                            let hold = (op.ssg_eg & 0x01) != 0;
                            if hold {
                                if alternate {
                                    op.ssg_invert = !op.ssg_invert;
                                }
                                op.env_level = 512;
                            } else {
                                if alternate {
                                    op.ssg_invert = !op.ssg_invert;
                                }
                                op.env_level = 0;
                                op.env_state =
                                    if op.ar >= 31 { EnvState::Decay } else { EnvState::Attack };
                            }
                        } else if op.env_level >= 1023 {
                            op.env_state = EnvState::Off;
                        }
                    }
                    EnvState::Release => {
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
