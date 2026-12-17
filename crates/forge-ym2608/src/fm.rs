//! Yamaha YM2608 (OPNA) 6-channel, 4-operator FM synthesis engine.
//!
//! Supports all 8 OPN algorithms, Op1 feedback, hardware detune/multiple, key-scale rate,
//! ADSR + SSG-EG envelopes, global LFO amplitude and phase modulation, and Channel 3
//! 4-slot independent operator frequency / CSM mode.
//!
//! Sources (facts only): Yamaha *YM2608 (OPNA) Application Manual*.

use std::f64::consts::PI;

/// Envelope generator phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvState {
    /// Silent / inactive.
    Off = 0,
    /// Attack ramp toward zero attenuation.
    Attack = 1,
    /// Initial decay toward sustain level.
    Decay = 2,
    /// Secondary decay (sustain rate).
    Sustain = 3,
    /// Release ramp after key-off.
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

/// Single 4-operator FM operator state.
#[derive(Debug, Clone)]
pub struct FmOperator {
    /// Detune (`0..=7`, `$30..$3E` bits 6..4).
    pub dt: u8,
    /// Frequency multiple (`0..=15`, `$30..$3E` bits 3..0).
    pub mul: u8,
    /// Total Level (`0..=127`, `$40..$4E` bits 6..0; 0.75 dB steps).
    pub tl: u8,
    /// Key Scale (`0..=3`, `$50..$5E` bits 7..6).
    pub ks: u8,
    /// Attack Rate (`0..=31`, `$50..$5E` bits 4..0).
    pub ar: u8,
    /// AM enable (`$60..$6E` bit 7).
    pub am_on: bool,
    /// Decay Rate (`0..=31`, `$60..$6E` bits 4..0).
    pub dr: u8,
    /// Sustain Rate / D2R (`0..=31`, `$70..$7E` bits 4..0).
    pub sr: u8,
    /// Sustain Level (`0..=15`, `$80..$8E` bits 7..4).
    pub sl: u8,
    /// Release Rate (`0..=15`, `$80..$8E` bits 3..0).
    pub rr: u8,
    /// SSG-EG mode (`0..=15`, `$90..$9E` bits 3..0).
    pub ssg_eg: u8,
    /// SSG-EG output inversion latch.
    pub ssg_inv: bool,
    /// 20-bit phase accumulator.
    pub phase: u32,
    /// 10-bit envelope attenuation (`0` = loudest, `1023` = silent).
    pub env_level: u16,
    /// Current envelope phase.
    pub env_state: EnvState,
    /// Key-on latch.
    pub key_on: bool,
    /// Last two outputs (used for Op1 feedback).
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
    /// Creates a silent, keyed-off FM operator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            dt: 0,
            mul: 0,
            tl: 127,
            ks: 0,
            ar: 0,
            am_on: false,
            dr: 0,
            sr: 0,
            sl: 0,
            rr: 15,
            ssg_eg: 0,
            ssg_inv: false,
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
            self.phase = 0;
            self.ssg_inv = false;
            if self.ar >= 31 {
                self.env_level = 0;
                self.env_state = EnvState::Decay;
            } else {
                self.env_state = EnvState::Attack;
            }
        } else if !on && self.key_on {
            self.key_on = false;
            if self.ssg_inv && (self.ssg_eg & 0x08) != 0 {
                self.env_level = 512u16.saturating_sub(self.env_level);
                self.ssg_inv = false;
            }
            if self.env_state != EnvState::Off {
                self.env_state = EnvState::Release;
            }
        }
    }

    /// Triggers a single-sample CSM key-on pulse without overwriting the software `key_on` latch.
    pub fn trigger_csm_key_on(&mut self) {
        if !self.key_on {
            self.phase = 0;
            self.ssg_inv = false;
            if self.ar >= 31 {
                self.env_level = 0;
                self.env_state = EnvState::Decay;
            } else {
                self.env_state = EnvState::Attack;
            }
        }
    }

    /// Ends a CSM key-on pulse if the operator is not held by software key-on.
    pub fn release_csm_key_on(&mut self) {
        if !self.key_on && self.env_state != EnvState::Off {
            self.env_state = EnvState::Release;
        }
    }
}

/// Single 4-operator FM channel.
#[derive(Debug, Clone)]
pub struct FmChannel {
    /// Four operators in logical order `[Op1, Op2, Op3, Op4]`.
    pub ops: [FmOperator; 4],
    /// 11-bit F-Number (`0..=2047`).
    pub fnum: u16,
    /// 3-bit octave Block (`0..=7`).
    pub block: u8,
    /// Latched high byte written to `$A4/$A5/$A6` before `$A0/$A1/$A2`.
    pub freq_latch: u8,
    /// 3-bit algorithm (`0..=7`).
    pub algo: u8,
    /// 3-bit Op1 feedback level (`0..=7`).
    pub feedback: u8,
    /// Left channel output enable (`$B4..$B6` bit 7).
    pub pan_l: bool,
    /// Right channel output enable (`$B4..$B6` bit 6).
    pub pan_r: bool,
    /// LFO AM sensitivity (`$B4..$B6` bits 5..4).
    pub ams: u8,
    /// LFO PM sensitivity (`$B4..$B6` bits 2..0).
    pub pms: u8,
}

impl Default for FmChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl FmChannel {
    /// Creates a default initialized FM channel (both speakers enabled, silent).
    #[must_use]
    pub fn new() -> Self {
        Self {
            ops: core::array::from_fn(|_| FmOperator::new()),
            fnum: 0,
            block: 0,
            freq_latch: 0,
            algo: 0,
            feedback: 0,
            pan_l: true,
            pan_r: true,
            ams: 0,
            pms: 0,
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

/// Quarter-wave LFO phase modulation table indexed by `[pms][lfo_step_quarter]`.
const PM_TABLE: [[u8; 8]; 8] = [
    [0, 0, 0, 0, 0, 0, 0, 0],
    [0, 0, 0, 0, 1, 1, 1, 1],
    [0, 0, 0, 1, 1, 1, 2, 2],
    [0, 0, 1, 1, 2, 2, 3, 3],
    [0, 0, 1, 2, 2, 2, 3, 4],
    [0, 0, 2, 3, 4, 4, 5, 6],
    [0, 0, 4, 6, 8, 8, 10, 12],
    [0, 0, 8, 12, 16, 16, 20, 24],
];

/// Computes a single operator's 20-bit phase increment from `(fnum, block, dt, mul)`.
#[inline(always)]
pub(crate) fn calc_phase_inc(fnum: u16, block: u8, dt: u8, mul: u8) -> u32 {
    let keycode = ((block << 2) | ((fnum >> 9) as u8 & 3)) & 31;
    let base_inc = (u32::from(fnum) << block) >> 1;
    let dt_mag = u32::from(DT_TABLE[usize::from(dt & 3)][usize::from(keycode)]);
    let detuned =
        if dt & 4 != 0 { base_inc.wrapping_sub(dt_mag) } else { base_inc.wrapping_add(dt_mag) }
            & 0x1_FFFF;
    if mul == 0 { detuned >> 1 } else { detuned.wrapping_mul(u32::from(mul)) }
}

/// Computes LFO-modulated F-number delta for a channel with `pms > 0`.
#[inline]
fn lfo_pm_fnum(fnum: u16, pms: u8, lfo_step: u8) -> u16 {
    if pms == 0 {
        return fnum;
    }
    let step32 = (lfo_step >> 2) & 31;
    let quarter = if step32 < 8 {
        step32
    } else if step32 < 16 {
        15 - step32
    } else if step32 < 24 {
        step32 - 16
    } else {
        31 - step32
    };
    let mag = i32::from(PM_TABLE[usize::from(pms & 7)][usize::from(quarter)]);
    let delta = ((i32::from(fnum) * mag) >> 9) * if step32 >= 16 { -1 } else { 1 };
    (i32::from(fnum) + delta).clamp(0, 2047) as u16
}

/// Advances one FM channel by one 55.555 kHz sample, returning `(left, right)`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn step_fm_channel(
    ch: &mut FmChannel,
    ch_slot_fnums: Option<([u16; 3], [u8; 3])>,
    eg_clock: u32,
    tick_eg: bool,
    lfo_am: u16,
    lfo_step: u8,
    tables: &FmTables,
    emit: bool,
) -> (i32, i32) {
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
        return (0, 0);
    }

    if ch.pms == 0 {
        for op in &mut ch.ops {
            op.phase = op.phase.wrapping_add(op.phase_inc) & 0xF_FFFF;
        }
    } else {
        for (op_idx, op) in ch.ops.iter_mut().enumerate() {
            let (raw_fnum, block) = if let Some((fnums, blocks)) = ch_slot_fnums {
                if op_idx < 3 { (fnums[op_idx], blocks[op_idx]) } else { (ch.fnum, ch.block) }
            } else {
                (ch.fnum, ch.block)
            };
            let mod_fnum = lfo_pm_fnum(raw_fnum, ch.pms, lfo_step);
            let inc = calc_phase_inc(mod_fnum, block, op.dt, op.mul);
            op.phase = op.phase.wrapping_add(inc) & 0xF_FFFF;
        }
    }

    if tick_eg {
        step_fm_eg(ch, ch_slot_fnums, eg_clock);
    }

    let am_val = match ch.ams {
        1 => lfo_am >> 3,
        2 => lfo_am >> 1,
        3 => lfo_am,
        _ => 0,
    };
    let att_for = |op: &FmOperator| -> u16 {
        let env = if (op.ssg_eg & 0x08) != 0 && op.ssg_inv && op.env_state != EnvState::Release {
            512u16.saturating_sub(op.env_level)
        } else {
            op.env_level
        };
        let am = if op.am_on { am_val } else { 0 };
        env.saturating_add(u16::from(op.tl) << 3).saturating_add(am).min(1023)
    };

    // Op 1 with feedback.
    let fb_mod = if ch.feedback == 0 {
        0
    } else {
        (ch.ops[0].out_prev[0] + ch.ops[0].out_prev[1]) >> (10 - ch.feedback)
    };
    let p0 = ((ch.ops[0].phase >> 10) as i32).wrapping_add(fb_mod) as u32;
    let o0 = tables.eval_op(p0, att_for(&ch.ops[0]));
    ch.ops[0].out_prev[1] = ch.ops[0].out_prev[0];
    ch.ops[0].out_prev[0] = o0;

    if !emit || (!ch.pan_l && !ch.pan_r) {
        return (0, 0);
    }

    let p1 = (ch.ops[1].phase >> 10) as i32;
    let p2 = (ch.ops[2].phase >> 10) as i32;
    let p3 = (ch.ops[3].phase >> 10) as i32;
    let a1 = att_for(&ch.ops[1]);
    let a2 = att_for(&ch.ops[2]);
    let a3 = att_for(&ch.ops[3]);

    let mix = match ch.algo & 7 {
        0 => {
            let o1 = tables.eval_op((p1 + (o0 >> 1)) as u32, a1);
            let o2 = tables.eval_op((p2 + (o1 >> 1)) as u32, a2);
            tables.eval_op((p3 + (o2 >> 1)) as u32, a3)
        }
        1 => {
            let o1 = tables.eval_op(p1 as u32, a1);
            let o2 = tables.eval_op((p2 + ((o0 + o1) >> 1)) as u32, a2);
            tables.eval_op((p3 + (o2 >> 1)) as u32, a3)
        }
        2 => {
            let o1 = tables.eval_op(p1 as u32, a1);
            let o2 = tables.eval_op((p2 + (o1 >> 1)) as u32, a2);
            tables.eval_op((p3 + ((o0 + o2) >> 1)) as u32, a3)
        }
        3 => {
            let o1 = tables.eval_op((p1 + (o0 >> 1)) as u32, a1);
            let o2 = tables.eval_op(p2 as u32, a2);
            tables.eval_op((p3 + ((o1 + o2) >> 1)) as u32, a3)
        }
        4 => {
            let o1 = tables.eval_op((p1 + (o0 >> 1)) as u32, a1);
            let o2 = tables.eval_op(p2 as u32, a2);
            let o3 = tables.eval_op((p3 + (o2 >> 1)) as u32, a3);
            o1 + o3
        }
        5 => {
            let m = o0 >> 1;
            let o1 = tables.eval_op((p1 + m) as u32, a1);
            let o2 = tables.eval_op((p2 + m) as u32, a2);
            let o3 = tables.eval_op((p3 + m) as u32, a3);
            o1 + o2 + o3
        }
        6 => {
            let o1 = tables.eval_op((p1 + (o0 >> 1)) as u32, a1);
            let o2 = tables.eval_op(p2 as u32, a2);
            let o3 = tables.eval_op(p3 as u32, a3);
            o1 + o2 + o3
        }
        7 => {
            let o1 = tables.eval_op(p1 as u32, a1);
            let o2 = tables.eval_op(p2 as u32, a2);
            let o3 = tables.eval_op(p3 as u32, a3);
            o0 + o1 + o2 + o3
        }
        _ => unreachable!(),
    };

    let l = if ch.pan_l { mix } else { 0 };
    let r = if ch.pan_r { mix } else { 0 };
    (l, r)
}

fn step_fm_eg(ch: &mut FmChannel, ch_slot_fnums: Option<([u16; 3], [u8; 3])>, eg_clock: u32) {
    let ch_kc = ((ch.block << 2) | ((ch.fnum >> 9) as u8 & 3)) & 31;
    for op_idx in 0..4 {
        let op = &mut ch.ops[op_idx];
        if op.env_state == EnvState::Off {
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

        // SSG-EG boundary handling at attenuation >= 512.
        if (op.ssg_eg & 0x08) != 0 && op.env_level >= 512 && op.env_state != EnvState::Release {
            if (op.ssg_eg & 0x01) != 0 {
                // Hold mode
                if (op.ssg_eg & 0x02) != 0 {
                    op.ssg_inv = (op.ssg_eg & 0x04) == 0;
                }
                op.env_level = 512;
                continue;
            }
            if (op.ssg_eg & 0x02) != 0 {
                op.ssg_inv = !op.ssg_inv;
            }
            op.env_level = 0;
            op.env_state = if op.ar >= 31 { EnvState::Decay } else { EnvState::Attack };
        }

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
                if (op.ssg_eg & 0x08) != 0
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
                    EnvState::Sustain | EnvState::Release => {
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
