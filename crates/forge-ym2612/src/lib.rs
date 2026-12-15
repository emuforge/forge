//! Yamaha YM2612 / YM3438 (OPN2) 6-channel stereo FM + DAC audio synthesizer.
//!
//! Features:
//! - 6 channels of 4-operator FM synthesis across 2 register banks (Ch 0..2 and Ch 3..5);
//! - Channel 3 4-slot independent operator frequency mode and CSM auto key-on mode (`$27`);
//! - Channel 6 8-bit unsigned PCM DAC override (`$2A` data, `$2B` enable) with stereo panning;
//! - Hardware SSG-EG envelope looping/inversion (`$90..$9E`);
//! - Global LFO with per-channel AM and PM sensitivity (`$22`, `$B4..$B6`);
//! - Stereo L/R output panning (`$B4..$B6`);
//! - Timer A (10-bit) and Timer B (8-bit) with overflow status flags and register write BUSY flag;
//! - Selectable discrete YM2612 9-bit ladder DAC mode vs clean CMOS YM3438 output;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`2612` v1).
//!
//! Sources (facts only): Yamaha *YM2608/YM2612 OPN/OPN2 Application Manuals*.

#![forbid(unsafe_code)]

pub mod fm;
mod state;

use std::fmt;
use std::sync::Arc;

use fm::{EnvState, FmChannel, FmTables, apply_dac_quantization, step_fm_channel};

/// Standard NTSC Mega Drive YM2612 input clock in Hz (`53.693175 MHz / 7`).
pub const YM2612_CLOCK_NTSC_HZ: u32 = 7_670_454;

/// Standard PAL Mega Drive YM2612 input clock in Hz (`53.203424 MHz / 7`).
pub const YM2612_CLOCK_PAL_HZ: u32 = 7_600_489;

/// Master input clocks per native FM stereo sample (`24 * 6 = 144`).
pub const CLOCKS_PER_SAMPLE: u32 = 144;

/// Master clocks that the BUSY status flag (bit 7) remains set after a register data write
/// (`32` internal FM clocks * `6` = `192` master clocks).
pub const BUSY_CLOCKS: u16 = 192;

/// Native NTSC YM2612 stereo sample rate in Hz (`7,670,454 / 144 ≈ 53,267.04 Hz`).
pub const NATIVE_SAMPLE_RATE_NTSC: f64 = 7_670_454.0 / 144.0;

/// LFO period steps (FM samples per 1/128 LFO step) for LFO frequency `0..=7`.
const LFO_DIVIDERS: [u8; 8] = [108, 77, 71, 67, 62, 44, 8, 5];

/// OPN2 silicon variant controlling DAC ladder quantization behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ChipVariant {
    /// Discrete Yamaha YM2612 with 9-bit DAC truncation and zero-crossing ladder step.
    Ym2612 = 0,
    /// CMOS Yamaha YM3438 with clean linear DAC output (no ladder distortion).
    Ym3438 = 1,
}

impl ChipVariant {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Ym2612),
            1 => Some(Self::Ym3438),
            _ => None,
        }
    }
}

/// Yamaha YM2612 / YM3438 (OPN2) synthesizer state.
#[derive(Clone)]
pub struct Ym2612 {
    /// Active silicon variant (YM2612 ladder DAC vs clean YM3438).
    pub variant: ChipVariant,
    /// Latched register address for Bank 0 (Port 0).
    pub addr0: u8,
    /// Latched register address for Bank 1 (Port 2).
    pub addr1: u8,
    /// Timer overflow status bits: bit 1 = Timer B, bit 0 = Timer A.
    pub status: u8,
    /// Remaining master clocks while the BUSY status flag (bit 7) is asserted.
    pub busy_clocks: u16,
    /// Global LFO enable (`$22` bit 3).
    pub lfo_enable: bool,
    /// Global LFO frequency index (`$22` bits 2..0).
    pub lfo_freq: u8,
    /// LFO sample divider counter.
    pub lfo_cnt: u8,
    /// LFO phase step (`0..=127`).
    pub lfo_step: u8,
    /// Timer A 10-bit reload value (`$24` high 8 bits, `$25` low 2 bits).
    pub timer_a_reload: u16,
    /// Timer A countdown in FM samples (`1..=1024`).
    pub timer_a_counter: u16,
    /// Timer B 8-bit reload value (`$26`).
    pub timer_b_reload: u8,
    /// Timer B countdown in 16-sample ticks (`1..=256`).
    pub timer_b_counter: u16,
    /// Timer B sub-sample prescaler (`0..16` FM samples).
    pub timer_b_sub: u8,
    /// Timer and Channel 3 mode control register (`$27`).
    pub timer_ctrl: u8,
    /// True if CSM triggered a temporary key-on pulse on Channel 3 on the previous sample.
    pub csm_active: bool,
    /// Channel 6 8-bit unsigned DAC data register (`$2A`; `0x80` = center silence).
    pub dac_data: u8,
    /// Channel 6 DAC override enable (`$2B` bit 7).
    pub dac_enable: bool,
    /// Channel 3 (index 2) 4-slot mode per-operator F-Numbers for `[Op1, Op2, Op3]`.
    pub ch2_slot_fnums: [u16; 3],
    /// Channel 3 (index 2) 4-slot mode per-operator Blocks for `[Op1, Op2, Op3]`.
    pub ch2_slot_blocks: [u8; 3],
    /// Channel 3 (index 2) 4-slot mode high-byte latches (`$AD -> Op1, $AE -> Op2, $AC -> Op3`).
    pub ch2_slot_latches: [u8; 3],
    /// Envelope generator prescaler (ticks every 3 FM samples).
    pub eg_prescale: u8,
    /// Global envelope generator tick counter.
    pub eg_clock: u32,
    /// Six 4-operator FM channels (`0..=2` on Bank 0, `3..=5` on Bank 1).
    pub fm: [FmChannel; 6],
    /// Precomputed FM log-sine and exponential lookup tables.
    fm_tables: Arc<FmTables>,
}

impl fmt::Debug for Ym2612 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ym2612")
            .field("variant", &self.variant)
            .field("addr0", &self.addr0)
            .field("addr1", &self.addr1)
            .field("status", &self.status)
            .field("busy_clocks", &self.busy_clocks)
            .field("dac_enable", &self.dac_enable)
            .finish_non_exhaustive()
    }
}

impl Default for Ym2612 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2612 {
    /// Creates a freshly reset discrete Yamaha YM2612 (with ladder DAC mode enabled).
    #[must_use]
    pub fn new() -> Self {
        Self::with_variant(ChipVariant::Ym2612)
    }

    /// Creates a freshly reset CMOS Yamaha YM3438 (clean linear DAC output).
    #[must_use]
    pub fn new_ym3438() -> Self {
        Self::with_variant(ChipVariant::Ym3438)
    }

    /// Creates a freshly reset OPN2 chip with the selected [`ChipVariant`].
    #[must_use]
    pub fn with_variant(variant: ChipVariant) -> Self {
        Self {
            variant,
            addr0: 0,
            addr1: 0,
            status: 0,
            busy_clocks: 0,
            lfo_enable: false,
            lfo_freq: 0,
            lfo_cnt: 0,
            lfo_step: 0,
            timer_a_reload: 0,
            timer_a_counter: 0,
            timer_b_reload: 0,
            timer_b_counter: 0,
            timer_b_sub: 0,
            timer_ctrl: 0,
            csm_active: false,
            dac_data: 0x80,
            dac_enable: false,
            ch2_slot_fnums: [0; 3],
            ch2_slot_blocks: [0; 3],
            ch2_slot_latches: [0; 3],
            eg_prescale: 0,
            eg_clock: 0,
            fm: std::array::from_fn(|_| FmChannel::new()),
            fm_tables: Arc::new(FmTables::build()),
        }
    }

    /// Resets all registers, timers, DAC, LFO, and FM channels while preserving [`ChipVariant`].
    pub fn reset(&mut self) {
        self.addr0 = 0;
        self.addr1 = 0;
        self.status = 0;
        self.busy_clocks = 0;
        self.lfo_enable = false;
        self.lfo_freq = 0;
        self.lfo_cnt = 0;
        self.lfo_step = 0;
        self.timer_a_reload = 0;
        self.timer_a_counter = 0;
        self.timer_b_reload = 0;
        self.timer_b_counter = 0;
        self.timer_b_sub = 0;
        self.timer_ctrl = 0;
        self.csm_active = false;
        self.dac_data = 0x80;
        self.dac_enable = false;
        self.ch2_slot_fnums = [0; 3];
        self.ch2_slot_blocks = [0; 3];
        self.ch2_slot_latches = [0; 3];
        self.eg_prescale = 0;
        self.eg_clock = 0;
        self.fm = std::array::from_fn(|_| FmChannel::new());
    }

    /// Returns the active [`ChipVariant`].
    #[must_use]
    #[inline(always)]
    pub const fn variant(&self) -> ChipVariant {
        self.variant
    }

    /// Switches between [`ChipVariant::Ym2612`] (ladder DAC) and [`ChipVariant::Ym3438`] (clean).
    pub fn set_variant(&mut self, variant: ChipVariant) {
        self.variant = variant;
    }

    /// Returns `true` if the internal BUSY flag (status bit 7) is currently asserted.
    #[must_use]
    #[inline(always)]
    pub const fn busy(&self) -> bool {
        self.busy_clocks > 0
    }

    /// Advances the register-write BUSY countdown by `master_clocks` without stepping audio.
    pub fn advance_busy(&mut self, master_clocks: u16) {
        self.busy_clocks = self.busy_clocks.saturating_sub(master_clocks);
    }

    /// Returns `true` if Timer A or Timer B overflow flag is set in status.
    #[must_use]
    #[inline(always)]
    pub const fn timer_flag(&self) -> bool {
        (self.status & 0x03) != 0
    }

    /// Reads the OPN2 status byte: bit 7 = BUSY, bit 1 = Timer B overflow, bit 0 = Timer A overflow.
    #[must_use]
    #[inline(always)]
    pub const fn read_status(&self) -> u8 {
        let busy_bit = if self.busy_clocks > 0 { 0x80 } else { 0x00 };
        busy_bit | (self.status & 0x03)
    }

    /// Reads the 4-port CPU interface (`port & 3`). On YM2612, all 4 ports return status.
    #[must_use]
    #[inline(always)]
    pub const fn read_port(&self, _port: u8) -> u8 {
        self.read_status()
    }

    /// Writes the 4-port CPU interface:
    /// - `port & 3 == 0`: Bank 0 address latch;
    /// - `port & 3 == 1`: Bank 0 data write;
    /// - `port & 3 == 2`: Bank 1 address latch;
    /// - `port & 3 == 3`: Bank 1 data write.
    pub fn write_port(&mut self, port: u8, val: u8) {
        match port & 3 {
            0 => self.addr0 = val,
            1 => {
                self.busy_clocks = BUSY_CLOCKS;
                self.write_reg(0, self.addr0, val);
            }
            2 => self.addr1 = val,
            3 => {
                self.busy_clocks = BUSY_CLOCKS;
                self.write_reg(1, self.addr1, val);
            }
            _ => unreachable!(),
        }
    }

    /// Directly writes register `reg` on register bank `bank` (`0` = channels 0..2 + globals,
    /// `1` = channels 3..5).
    pub fn write_reg(&mut self, bank: u8, reg: u8, val: u8) {
        if bank & 1 == 0 {
            match reg {
                0x22 => {
                    self.lfo_enable = (val & 0x08) != 0;
                    self.lfo_freq = val & 0x07;
                    if !self.lfo_enable {
                        self.lfo_cnt = 0;
                        self.lfo_step = 0;
                    }
                }
                0x24 => {
                    self.timer_a_reload = (self.timer_a_reload & 0x003) | (u16::from(val) << 2);
                }
                0x25 => {
                    self.timer_a_reload = (self.timer_a_reload & 0x3FC) | u16::from(val & 3);
                }
                0x26 => {
                    self.timer_b_reload = val;
                }
                0x27 => {
                    let prev = self.timer_ctrl;
                    self.timer_ctrl = val;
                    if (prev ^ val) & 0xC0 != 0 {
                        self.recompute_fm_ch_phase_incs(2);
                    }
                    if val & 0x10 != 0 {
                        self.status &= !0x01;
                    }
                    if val & 0x20 != 0 {
                        self.status &= !0x02;
                    }
                    if (val & 0x01 != 0) && (prev & 0x01 == 0) {
                        self.timer_a_counter = 1024 - self.timer_a_reload;
                    }
                    if (val & 0x02 != 0) && (prev & 0x02 == 0) {
                        self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                        self.timer_b_sub = 0;
                    }
                }
                0x28 => {
                    let ch_idx = match val & 7 {
                        0 => Some(0),
                        1 => Some(1),
                        2 => Some(2),
                        4 => Some(3),
                        5 => Some(4),
                        6 => Some(5),
                        _ => None,
                    };
                    if let Some(ci) = ch_idx {
                        let ch = &mut self.fm[ci];
                        ch.ops[0].set_key((val & 0x10) != 0);
                        ch.ops[1].set_key((val & 0x20) != 0);
                        ch.ops[2].set_key((val & 0x40) != 0);
                        ch.ops[3].set_key((val & 0x80) != 0);
                    }
                }
                0x2A => {
                    self.dac_data = val;
                }
                0x2B => {
                    self.dac_enable = (val & 0x80) != 0;
                }
                0x30..=0xB6 => self.write_fm_reg(0, reg, val),
                _ => {}
            }
        } else if (0x30..=0xB6).contains(&reg) {
            self.write_fm_reg(3, reg, val);
        }
    }

    fn write_fm_reg(&mut self, bank_base: usize, reg: u8, val: u8) {
        // Channel 3 (index 2, Bank 0) 4-slot special mode frequency registers:
        // $A9/$AD -> Op1 (idx 0), $AA/$AE -> Op2 (idx 1), $A8/$AC -> Op3 (idx 2).
        // Op4 (idx 3) uses the normal Channel 3 register pair $A2/$A6.
        if bank_base == 0 {
            match reg {
                0xA8..=0xAA => {
                    let s = match reg {
                        0xA9 => 0,
                        0xAA => 1,
                        0xA8 => 2,
                        _ => unreachable!(),
                    };
                    let hi = self.ch2_slot_latches[s];
                    self.ch2_slot_blocks[s] = (hi >> 3) & 7;
                    self.ch2_slot_fnums[s] = (u16::from(hi & 7) << 8) | u16::from(val);
                    if (self.timer_ctrl & 0xC0) != 0 {
                        let op = &mut self.fm[2].ops[s];
                        op.phase_inc = fm::calc_phase_inc(
                            self.ch2_slot_fnums[s],
                            self.ch2_slot_blocks[s],
                            op.dt,
                            op.mul,
                        );
                    }
                    return;
                }
                0xAC..=0xAE => {
                    let s = match reg {
                        0xAD => 0,
                        0xAE => 1,
                        0xAC => 2,
                        _ => unreachable!(),
                    };
                    self.ch2_slot_latches[s] = val;
                    return;
                }
                _ => {}
            }
        }

        let sub = usize::from(reg & 3);
        if sub >= 3 {
            return;
        }
        let ch_idx = bank_base + sub;
        let ch2_special = ch_idx == 2 && (self.timer_ctrl & 0xC0) != 0;

        if reg < 0xA0 {
            // Operator slot mapping: bits 3..2 -> 0=Op1, 1=Op3, 2=Op2, 3=Op4.
            let op_idx = match (reg >> 2) & 3 {
                0 => 0,
                1 => 2,
                2 => 1,
                3 => 3,
                _ => unreachable!(),
            };
            let ch = &mut self.fm[ch_idx];
            let op = &mut ch.ops[op_idx];
            match reg & 0xF0 {
                0x30 => {
                    op.dt = (val >> 4) & 7;
                    op.mul = val & 0x0F;
                    let (fnum, block) = if ch2_special && op_idx < 3 {
                        (self.ch2_slot_fnums[op_idx], self.ch2_slot_blocks[op_idx])
                    } else {
                        (ch.fnum, ch.block)
                    };
                    op.phase_inc = fm::calc_phase_inc(fnum, block, op.dt, op.mul);
                }
                0x40 => op.tl = val & 0x7F,
                0x50 => {
                    op.ks = (val >> 6) & 3;
                    op.ar = val & 0x1F;
                }
                0x60 => {
                    op.am_on = (val & 0x80) != 0;
                    op.dr = val & 0x1F;
                }
                0x70 => op.sr = val & 0x1F,
                0x80 => {
                    op.sl = (val >> 4) & 0x0F;
                    op.rr = val & 0x0F;
                }
                0x90 => op.ssg_eg = val & 0x0F,
                _ => {}
            }
        } else {
            let ch = &mut self.fm[ch_idx];
            match reg & 0xFC {
                0xA0 => {
                    let hi = ch.freq_latch;
                    ch.block = (hi >> 3) & 7;
                    ch.fnum = (u16::from(hi & 7) << 8) | u16::from(val);
                    self.recompute_fm_ch_phase_incs(ch_idx);
                }
                0xA4 => ch.freq_latch = val,
                0xB0 => {
                    ch.feedback = (val >> 3) & 7;
                    ch.algo = val & 7;
                }
                0xB4 => {
                    ch.pan_l = (val & 0x80) != 0;
                    ch.pan_r = (val & 0x40) != 0;
                    ch.ams = (val >> 4) & 3;
                    ch.pms = val & 7;
                }
                _ => {}
            }
        }
    }

    pub(crate) fn recompute_fm_ch_phase_incs(&mut self, ch_idx: usize) {
        let ch2_special = ch_idx == 2 && (self.timer_ctrl & 0xC0) != 0;
        let ch = &mut self.fm[ch_idx];
        for (op_idx, op) in ch.ops.iter_mut().enumerate() {
            let (fnum, block) = if ch2_special && op_idx < 3 {
                (self.ch2_slot_fnums[op_idx], self.ch2_slot_blocks[op_idx])
            } else {
                (ch.fnum, ch.block)
            };
            op.phase_inc = fm::calc_phase_inc(fnum, block, op.dt, op.mul);
        }
    }

    pub(crate) fn recompute_all_phase_incs(&mut self) {
        for ch_idx in 0..6 {
            self.recompute_fm_ch_phase_incs(ch_idx);
        }
    }

    /// Advances the YM2612/YM3438 by one native sample (`144` master clocks) and returns
    /// stereo `(left, right)` PCM samples in `i16`.
    pub fn step_sample_stereo(&mut self) -> (i16, i16) {
        self.busy_clocks = self.busy_clocks.saturating_sub(CLOCKS_PER_SAMPLE as u16);

        // Release previous-sample CSM pulse on Channel 3 if not keyed on via $28.
        if self.csm_active {
            self.csm_active = false;
            for op in &mut self.fm[2].ops {
                if !op.key_on && op.env_state != EnvState::Off {
                    op.env_state = EnvState::Release;
                }
            }
        }

        // 1. Timers (Timer A ticks every sample; Timer B every 16 samples).
        let mut timer_a_overflow = false;
        if self.timer_ctrl & 0x01 != 0 {
            if self.timer_a_counter <= 1 {
                self.timer_a_counter = 1024 - self.timer_a_reload;
                timer_a_overflow = true;
                if self.timer_ctrl & 0x04 != 0 {
                    self.status |= 0x01;
                }
            } else {
                self.timer_a_counter -= 1;
            }
        }
        if self.timer_ctrl & 0x02 != 0 {
            self.timer_b_sub += 1;
            if self.timer_b_sub >= 16 {
                self.timer_b_sub = 0;
                if self.timer_b_counter <= 1 {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    if self.timer_ctrl & 0x08 != 0 {
                        self.status |= 0x02;
                    }
                } else {
                    self.timer_b_counter -= 1;
                }
            }
        }

        // CSM mode ($27 bits 7..6 == 10 or 11): Timer A overflow keys on Channel 3.
        if timer_a_overflow && (self.timer_ctrl & 0x80 != 0) {
            self.csm_active = true;
            for op in &mut self.fm[2].ops {
                if !op.key_on {
                    op.trigger_attack();
                }
            }
        }

        // 2. Global LFO.
        if self.lfo_enable {
            self.lfo_cnt += 1;
            let div = LFO_DIVIDERS[usize::from(self.lfo_freq & 7)];
            if self.lfo_cnt >= div {
                self.lfo_cnt = 0;
                self.lfo_step = (self.lfo_step + 1) & 127;
            }
        }
        let lfo_am: u16 = if self.lfo_enable {
            let tri = if self.lfo_step < 64 { self.lfo_step } else { 127 - self.lfo_step };
            u16::from(tri) << 1
        } else {
            0
        };

        // 3. Envelope generator prescaler (ticks every 3 FM samples).
        self.eg_prescale += 1;
        let tick_eg = if self.eg_prescale >= 3 {
            self.eg_prescale = 0;
            self.eg_clock = self.eg_clock.wrapping_add(1);
            true
        } else {
            false
        };

        // 4. Mix 6 FM channels (with optional Channel 6 DAC override and YM2612 ladder DAC).
        let ch2_special = (self.timer_ctrl & 0xC0) != 0;
        let ladder = self.variant == ChipVariant::Ym2612;
        let tables = &self.fm_tables;
        let mut mix_l: i32 = 0;
        let mut mix_r: i32 = 0;

        let lfo = self.lfo_enable.then_some((self.lfo_step, lfo_am));
        for (i, ch) in self.fm.iter_mut().enumerate() {
            let slot_freqs = if i == 2 && ch2_special {
                Some((self.ch2_slot_fnums, self.ch2_slot_blocks))
            } else {
                None
            };
            let fm_out = step_fm_channel(ch, slot_freqs, self.eg_clock, tick_eg, lfo, tables);
            let ch_raw = if i == 5 && self.dac_enable {
                (i32::from(self.dac_data) - 128) << 6
            } else {
                fm_out
            };
            let ch_out = apply_dac_quantization(ch_raw, ladder) >> 1;
            if ch.pan_l {
                mix_l += ch_out;
            }
            if ch.pan_r {
                mix_r += ch_out;
            }
        }

        (mix_l.clamp(-32768, 32767) as i16, mix_r.clamp(-32768, 32767) as i16)
    }

    /// Advances the YM2612/YM3438 by one native sample and returns a mono downmix.
    pub fn step_sample(&mut self) -> i16 {
        let (l, r) = self.step_sample_stereo();
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }

    /// Advances timers and BUSY only (no FM synthesis) for fast-forward or muted stepping.
    pub fn step_timers_only(&mut self, samples: u32) {
        let busy_dec = samples.saturating_mul(CLOCKS_PER_SAMPLE).min(u32::from(u16::MAX)) as u16;
        self.busy_clocks = self.busy_clocks.saturating_sub(busy_dec);
        for _ in 0..samples {
            if self.timer_ctrl & 0x01 != 0 {
                if self.timer_a_counter <= 1 {
                    self.timer_a_counter = 1024 - self.timer_a_reload;
                    if self.timer_ctrl & 0x04 != 0 {
                        self.status |= 0x01;
                    }
                } else {
                    self.timer_a_counter -= 1;
                }
            }
            if self.timer_ctrl & 0x02 != 0 {
                self.timer_b_sub += 1;
                if self.timer_b_sub >= 16 {
                    self.timer_b_sub = 0;
                    if self.timer_b_counter <= 1 {
                        self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                        if self.timer_ctrl & 0x08 != 0 {
                            self.status |= 0x02;
                        }
                    } else {
                        self.timer_b_counter -= 1;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    fn setup_fm_channel(ym: &mut Ym2612, ch: u8, block: u8, fnum: u16) {
        let bank = ch / 3;
        let sub = ch % 3;
        let key_ch = if bank == 0 { sub } else { sub + 4 };
        ym.write_reg(bank, 0x30 + sub, 0x01); // Op1 DT=0, MUL=1
        ym.write_reg(bank, 0x40 + sub, 0x00); // Op1 TL=0
        ym.write_reg(bank, 0x50 + sub, 0x1F); // Op1 AR=31
        ym.write_reg(bank, 0xB0 + sub, 0x07); // Algo 7 (all carriers)
        ym.write_reg(bank, 0xB4 + sub, 0xC0); // L+R pan
        ym.write_reg(bank, 0xA4 + sub, ((block & 7) << 3) | ((fnum >> 8) as u8 & 7));
        ym.write_reg(bank, 0xA0 + sub, (fnum & 0xFF) as u8);
        ym.write_reg(0, 0x28, 0x10 | key_ch); // Key on Op1
    }

    #[test]
    fn fm_all_six_channels_across_both_banks_synthesize_bounded_audio() {
        for ch in 0..6u8 {
            let mut ym = Ym2612::new();
            setup_fm_channel(&mut ym, ch, 4, 0x269);
            let mut peak_l = 0i32;
            let mut peak_r = 0i32;
            for _ in 0..300 {
                let (l, r) = ym.step_sample_stereo();
                peak_l = peak_l.max(i32::from(l).abs());
                peak_r = peak_r.max(i32::from(r).abs());
            }
            assert!(peak_l > 1000 && peak_l <= 32767, "ch {ch} left peak out of range: {peak_l}");
            assert_eq!(peak_l, peak_r, "ch {ch} centered stereo mismatch");
        }
    }

    #[test]
    fn channel_6_dac_override_and_stereo_panning_work() {
        let mut ym = Ym2612::new_ym3438();
        assert_eq!(ym.step_sample_stereo(), (0, 0));

        // Enable DAC ($2B bit 7) and write positive peak ($FF) with left-only pan on Ch 6.
        ym.write_reg(0, 0x2B, 0x80);
        ym.write_reg(0, 0x2A, 0xFF);
        ym.write_reg(1, 0xB6, 0x80); // Left only
        let (l, r) = ym.step_sample_stereo();
        assert!(l > 3000, "DAC left output should be strongly positive, got {l}");
        assert_eq!(r, 0, "DAC right output should be muted when panned left");

        // Switch Ch 6 pan to right-only and write negative peak ($00).
        ym.write_reg(1, 0xB6, 0x40); // Right only
        ym.write_reg(0, 0x2A, 0x00);
        let (l, r) = ym.step_sample_stereo();
        assert_eq!(l, 0);
        assert!(r < -3000, "DAC right output should be strongly negative, got {r}");

        // Disable DAC: Channel 6 returns to silent FM.
        ym.write_reg(0, 0x2B, 0x00);
        assert_eq!(ym.step_sample_stereo(), (0, 0));
    }

    #[test]
    fn stereo_panning_routes_fm_left_right_and_mute() {
        let mut ym = Ym2612::new_ym3438();
        setup_fm_channel(&mut ym, 4, 4, 0x269); // Bank 1, sub-channel 1

        // Left only ($B5 = 0x80).
        ym.write_reg(1, 0xB5, 0x80);
        let mut peak_l = 0i32;
        let mut peak_r = 0i32;
        for _ in 0..100 {
            let (l, r) = ym.step_sample_stereo();
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l > 1000 && peak_r == 0);

        // Right only ($B5 = 0x40).
        ym.write_reg(1, 0xB5, 0x40);
        peak_l = 0;
        peak_r = 0;
        for _ in 0..100 {
            let (l, r) = ym.step_sample_stereo();
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l == 0 && peak_r > 1000);

        // Muted ($B5 = 0x00).
        ym.write_reg(1, 0xB5, 0x00);
        assert_eq!(ym.step_sample_stereo(), (0, 0));
    }

    #[test]
    fn channel_3_four_slot_special_mode_and_csm_work() {
        let mut ym = Ym2612::new();
        ym.write_reg(0, 0x27, 0x40); // Ch3 4-slot special mode
        // Op1 ($AD/$A9), Op2 ($AE/$AA), Op3 ($AC/$A8), Op4 ($A6/$A2).
        ym.write_reg(0, 0xAD, (4 << 3) | 2);
        ym.write_reg(0, 0xA9, 0x00);
        ym.write_reg(0, 0xAE, (5 << 3) | 3);
        ym.write_reg(0, 0xAA, 0x00);
        ym.write_reg(0, 0xAC, (3 << 3) | 1);
        ym.write_reg(0, 0xA8, 0x80);
        ym.write_reg(0, 0xA6, (2 << 3) | 1);
        ym.write_reg(0, 0xA2, 0x00);

        // Set MUL=1 on all 4 ops of Ch3 (sub=2).
        for off in [0x32, 0x3A, 0x36, 0x3E] {
            ym.write_reg(0, off, 0x01);
        }
        assert!(ym.fm[2].ops[1].phase_inc > ym.fm[2].ops[0].phase_inc);
        assert!(ym.fm[2].ops[0].phase_inc > ym.fm[2].ops[2].phase_inc);
        assert!(ym.fm[2].ops[2].phase_inc > ym.fm[2].ops[3].phase_inc);

        // CSM mode triggers Channel 3 audio on Timer A overflow without $28 key-on.
        let mut csm = Ym2612::new();
        csm.write_reg(0, 0x32, 0x01);
        csm.write_reg(0, 0x42, 0x00);
        csm.write_reg(0, 0x52, 0x1F);
        csm.write_reg(0, 0x82, 0x02);
        csm.write_reg(0, 0xB2, 0x07);
        csm.write_reg(0, 0xB6, 0xC0);
        csm.write_reg(0, 0xAD, (4 << 3) | 2);
        csm.write_reg(0, 0xA9, 0x69);
        csm.write_reg(0, 0x24, (980 >> 2) as u8);
        csm.write_reg(0, 0x25, (980 & 3) as u8);
        csm.write_reg(0, 0x27, 0x81); // CSM + Load A
        let mut peak = 0i32;
        for _ in 0..120 {
            let (l, _) = csm.step_sample_stereo();
            peak = peak.max(i32::from(l).abs());
        }
        assert!(peak > 1000, "CSM mode did not trigger Channel 3 audio: peak={peak}");
    }

    #[test]
    fn timers_and_busy_status_flags_work() {
        let mut ym = Ym2612::new();
        assert_eq!(ym.read_status(), 0x00);

        // Writing via CPU port sets BUSY (bit 7), which clears after 2 samples.
        ym.write_port(0, 0x24);
        ym.write_port(1, 0xFF);
        assert!(ym.busy());
        assert_eq!(ym.read_port(0) & 0x80, 0x80);
        assert_eq!(ym.read_port(3) & 0x80, 0x80);

        ym.write_port(0, 0x25);
        ym.write_port(1, 0x00); // reload = 1020 -> 4 samples
        ym.write_port(0, 0x27);
        ym.write_port(1, 0x05); // Load A + Enable A flag

        for _ in 0..3 {
            ym.step_sample_stereo();
        }
        assert!(!ym.busy());
        assert!(!ym.timer_flag());

        ym.step_sample_stereo();
        assert!(ym.timer_flag());
        assert_eq!(ym.read_status(), 0x01);

        // Reset A flag and start Timer B (reload = 255 -> 16 samples).
        ym.write_reg(0, 0x26, 255);
        ym.write_reg(0, 0x27, 0x1A); // Reset A, Load B, Enable B flag
        assert_eq!(ym.read_status(), 0x00);

        for _ in 0..15 {
            ym.step_sample_stereo();
        }
        assert!(!ym.timer_flag());
        ym.step_sample_stereo();
        assert_eq!(ym.read_status(), 0x02);

        // Clear Timer B flag.
        ym.write_reg(0, 0x27, 0x20);
        assert_eq!(ym.read_status(), 0x00);
    }

    #[test]
    fn ym2612_ladder_effect_differs_from_clean_ym3438_and_lfo_modulates() {
        let mut y2612 = Ym2612::new();
        let mut y3438 = Ym2612::new_ym3438();
        for ym in [&mut y2612, &mut y3438] {
            ym.write_reg(0, 0x30, 0x01);
            ym.write_reg(0, 0x40, 0x28); // Quiet signal to highlight 9-bit ladder step
            ym.write_reg(0, 0x50, 0x1F);
            ym.write_reg(0, 0xB0, 0x07);
            ym.write_reg(0, 0xB4, 0xC0);
            ym.write_reg(0, 0xA4, (4 << 3) | 2);
            ym.write_reg(0, 0xA0, 0x40);
            ym.write_reg(0, 0x28, 0x10);
        }
        let mut diffs = 0;
        for _ in 0..100 {
            if y2612.step_sample_stereo() != y3438.step_sample_stereo() {
                diffs += 1;
            }
        }
        assert!(diffs > 20, "YM2612 ladder mode should differ from clean YM3438");

        // Verify LFO AM and PM visibly modulate channel output.
        let mut dry = Ym2612::new_ym3438();
        let mut wet = Ym2612::new_ym3438();
        for ym in [&mut dry, &mut wet] {
            setup_fm_channel(ym, 0, 4, 0x269);
            ym.write_reg(0, 0x60, 0x80); // Op1 AM enable
            ym.write_reg(0, 0xB4, 0xF7); // L+R, AMS=3, PMS=7
        }
        wet.write_reg(0, 0x22, 0x0F); // LFO enable, fastest freq (7)
        let mut mod_diffs = 0;
        for _ in 0..400 {
            if dry.step_sample_stereo() != wet.step_sample_stereo() {
                mod_diffs += 1;
            }
        }
        assert!(mod_diffs > 50, "LFO AM/PM should modulate output");
    }

    #[test]
    fn ssg_eg_repeating_and_hold_modes_work() {
        let mut ym = Ym2612::new_ym3438();
        ym.write_reg(0, 0x30, 0x01);
        ym.write_reg(0, 0x40, 0x00);
        ym.write_reg(0, 0x50, 0x1F); // AR=31
        ym.write_reg(0, 0x60, 0x1F); // Fast DR=31
        ym.write_reg(0, 0x70, 0x1F); // Fast SR=31
        ym.write_reg(0, 0x80, 0x0F); // SL=0
        ym.write_reg(0, 0x90, 0x0A); // SSG-EG enable + alternate (repeating)
        ym.write_reg(0, 0xB0, 0x07);
        ym.write_reg(0, 0xA4, (4 << 3) | 2);
        ym.write_reg(0, 0xA0, 0x69);
        ym.write_reg(0, 0x28, 0x10);

        let mut saw_invert_true = false;
        let mut saw_invert_false = false;
        for _ in 0..600 {
            ym.step_sample_stereo();
            if ym.fm[0].ops[0].ssg_invert {
                saw_invert_true = true;
            } else {
                saw_invert_false = true;
            }
        }
        assert!(
            saw_invert_true && saw_invert_false,
            "SSG-EG alternate mode should toggle inversion across cycles"
        );
    }

    #[test]
    fn state_save_load_is_bit_exact_and_layout_is_pinned() {
        let mut ym = Ym2612::new();
        setup_fm_channel(&mut ym, 0, 4, 0x269);
        setup_fm_channel(&mut ym, 4, 3, 0x1B0);
        ym.write_reg(0, 0x22, 0x0B); // LFO enable
        ym.write_reg(0, 0x2B, 0x80); // DAC enable
        ym.write_reg(0, 0x2A, 0xA5);
        ym.write_reg(0, 0x24, 0xF0);
        ym.write_reg(0, 0x27, 0x05);

        for _ in 0..250 {
            ym.step_sample_stereo();
        }

        let mut io = StateIo::save();
        ym.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ym2612::new_ym3438();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored.variant(), ym.variant());

        for i in 0..500 {
            assert_eq!(ym.step_sample_stereo(), restored.step_sample_stereo(), "sample {i}");
            assert_eq!(ym.read_status(), restored.read_status(), "status {i}");
        }

        // Invalid enum value in state is rejected.
        let mut bad = Ym2612::new();
        let mut io = StateIo::save();
        bad.state(&mut io);
        let mut raw = io.into_bytes();
        // First byte inside section payload (after 4-byte tag + 2-byte version + 4-byte len = 10).
        raw[10] = 99;
        let mut target = Ym2612::new();
        let mut io = StateIo::load(raw);
        target.state(&mut io);
        assert!(io.failed().is_some());
    }

    #[test]
    fn state_layout_matches_v1() {
        let mut io = StateIo::probe();
        Ym2612::new().state(&mut io);
        assert_eq!(io.shape_hash(), 12_557_390_221_903_576_602, "{}", io.shape());
    }

    fn measure_zero_crossing_hz(samples: &[i16], sample_rate: f64) -> f64 {
        let mut crossings = Vec::new();
        for i in 1..samples.len() {
            if samples[i - 1] <= 0 && samples[i] > 0 {
                let frac = f64::from(-samples[i - 1])
                    / f64::from(i32::from(samples[i]) - i32::from(samples[i - 1]));
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(crossings.len() >= 4, "too few rising crossings: {}", crossings.len());
        let span = crossings.last().unwrap() - crossings.first().unwrap();
        ((crossings.len() - 1) as f64) * sample_rate / span
    }

    #[test]
    fn ym2612_pitch_and_high_rate_eg_match_datasheet() {
        // NTSC YM2612: fs = 7,670,454 / 144 = 53,267.04 Hz.
        // block=4, fnum=1083, mul=1 -> 440.14 Hz.
        let mut ym = Ym2612::new_ym3438();
        let fnum = 1083u16;
        let block = 4u8;
        setup_fm_channel(&mut ym, 0, block, fnum);
        let samples: Vec<i16> = (0..4096).map(|_| ym.step_sample_stereo().0).collect();
        let measured = measure_zero_crossing_hz(&samples[64..], NATIVE_SAMPLE_RATE_NTSC);
        let expected = f64::from(fnum) * 16.0 * NATIVE_SAMPLE_RATE_NTSC / 2_097_152.0;
        assert!(
            (measured - expected).abs() / expected < 0.005,
            "YM2612 FM pitch: measured {measured:.2} Hz, expected {expected:.2} Hz"
        );

        // High-rate EG decay: DR=24 (eff_rate=48 -> 3072 samples = 57.67 ms) through DR=30 (384 samples = 7.21 ms).
        for &(dr, expected_samples) in &[(24u8, 3072u32), (26, 1536), (28, 768), (30, 384)] {
            let mut eg_ym = Ym2612::new_ym3438();
            eg_ym.write_reg(0, 0x30, 0x01);
            eg_ym.write_reg(0, 0x40, 0x00);
            eg_ym.write_reg(0, 0x50, 0x1F); // AR=31 (instant)
            eg_ym.write_reg(0, 0x60, dr);
            eg_ym.write_reg(0, 0x80, 0xF0); // SL=15 (992), RR=0
            eg_ym.write_reg(0, 0xB0, 0x07);
            eg_ym.write_reg(0, 0x28, 0x10);
            let mut n = 0u32;
            while eg_ym.fm[0].ops[0].env_level < 992 && n < 20_000 {
                eg_ym.step_sample_stereo();
                n += 1;
            }
            assert!(
                eg_ym.fm[0].ops[0].env_level >= 992,
                "YM2612 DR={dr} stuck at env={}",
                eg_ym.fm[0].ops[0].env_level
            );
            let rel =
                (f64::from(n) - f64::from(expected_samples)).abs() / f64::from(expected_samples);
            assert!(rel < 0.05, "YM2612 DR={dr}: took {n} samples, expected ~{expected_samples}");
        }
    }
}
