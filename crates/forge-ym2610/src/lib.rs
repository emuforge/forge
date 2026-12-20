//! Yamaha YM2610 (OPNB) audio synthesizer for SNK Neo Geo.
//!
//! Combines:
//! - 4-channel, 4-operator FM synthesis (`fm.rs`);
//! - 3-channel SSG via `forge-ym2149` (`Ym2149`);
//! - 6-channel fixed-rate (18.5 kHz) ADPCM-A (`adpcm.rs`);
//! - 1-channel variable-rate Delta-T ADPCM-B (`adpcm.rs`);
//! - Timer A (10-bit) and Timer B (8-bit) driving Z80 `/INT`.
//!
//! Clocking: 8 MHz input clock (`24 MHz / 3`), native FM sample rate
//! `8,000,000 / 144 ≈ 55,555.56 Hz`.

#![forbid(unsafe_code)]

pub mod adpcm;
pub mod fm;
mod state;

use adpcm::{AdpcmAChannel, AdpcmBChannel, build_adpcm_a_vol_lut};
use fm::{FmChannel, FmTables, step_fm_channel};
use forge_ym2149::Ym2149;

/// YM2610 input clock in Hz (Neo Geo 24 MHz / 3).
pub const YM2610_CLOCK_HZ: u32 = 8_000_000;
/// YM2610 master clocks per native stereo output sample (`8 MHz / 144 ≈ 55,555.56 Hz`).
pub const CLOCKS_PER_SAMPLE: u32 = 144;
/// Native YM2610 stereo sample rate in Hz (`8_000_000.0 / 144.0`).
pub const NATIVE_SAMPLE_RATE: f64 = 8_000_000.0 / 144.0;

/// LFO period steps (FM samples per 1/128 LFO step) for LFO frequency 0..=7.
const LFO_DIVIDERS: [u8; 8] = [108, 77, 71, 67, 62, 44, 8, 5];

/// Yamaha YM2610 (OPNB) state.
#[derive(Clone)]
pub struct Ym2610 {
    /// 3-channel SSG (YM2149F-compatible).
    pub ssg: Ym2149,
    /// Latched Port A register address (`$04`).
    pub addr_a: u8,
    /// Latched Port B register address (`$06`).
    pub addr_b: u8,
    /// Status 0 (`$04` read): bit 1 = Timer B flag, bit 0 = Timer A flag.
    pub status0: u8,
    /// Status 1 (`$06` read): bit 7 = ADPCM-B EOS, bits 5..0 = ADPCM-A EOS.
    pub status1: u8,
    /// Flag mask (`$1C`): bits set to 1 mask/suppress the corresponding status1 bits.
    pub flag_mask: u8,
    /// Timer A 10-bit reload value.
    pub timer_a_reload: u16,
    /// Timer A countdown (in FM samples).
    pub timer_a_counter: u16,
    /// Timer B 8-bit reload value.
    pub timer_b_reload: u8,
    /// Timer B countdown (in 16-sample ticks).
    pub timer_b_counter: u16,
    /// Timer B prescaler (0..16 FM samples).
    pub timer_b_sub: u8,
    /// Timer & Ch2 mode register (`$27`).
    pub timer_ctrl: u8,
    /// Channel 2 (index 1) 3-slot mode per-operator F-numbers (`$A8..$AA`).
    pub ch2_slot_fnums: [u16; 3],
    /// Channel 2 (index 1) 3-slot mode per-operator blocks (`$AC..$AE`).
    pub ch2_slot_blocks: [u8; 3],
    /// Channel 2 (index 1) 3-slot mode high-byte latches.
    pub ch2_slot_latches: [u8; 3],
    /// LFO enable (`$22` bit 3).
    pub lfo_enable: bool,
    /// LFO frequency (`$22` bits 2..0).
    pub lfo_freq: u8,
    /// LFO divider counter.
    pub lfo_cnt: u8,
    /// LFO phase step (0..=127).
    pub lfo_step: u8,
    /// FM envelope prescaler (ticks every 3 FM samples).
    pub eg_prescale: u8,
    /// FM envelope tick counter.
    pub eg_clock: u32,
    /// ADPCM-A sample divider (ticks every 3 FM samples = 18.518 kHz).
    pub adpcm_a_div: u8,
    /// ADPCM-A master total level (0..=63; 63 = loudest).
    pub adpcm_a_tl: u8,
    /// Four FM channels (YM2610 hardware channels 1, 2, 5, 6 -> indices 0, 1, 2, 3).
    pub fm: [FmChannel; 4],
    /// Six ADPCM-A channels.
    pub adpcm_a: [AdpcmAChannel; 6],
    /// One ADPCM-B (Delta-T) channel.
    pub adpcm_b: AdpcmBChannel,
    /// Precomputed FM log-sine and exp tables.
    fm_tables: std::sync::Arc<FmTables>,
    /// Precomputed ADPCM-A attenuation lookup table.
    adpcm_a_vol: [i32; 128],
    /// Bitmask of currently playing ADPCM-A channels (bits 0..5).
    adpcm_a_active: u8,
    /// How loud ADPCM-A is against the rest ([`Ym2610::set_adpcm_a_level`]).
    adpcm_a_level: i32,
    /// How loud the SSG is against the rest ([`Ym2610::set_ssg_level`]).
    ssg_level: i32,
}

/// One sample of each part of the chip, left and right.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Parts {
    /// The four or six FM channels.
    pub fm: [i32; 2],
    /// The three SSG channels.
    pub ssg: i32,
    /// The six ADPCM-A channels.
    pub adpcm_a: [i32; 2],
    /// The ADPCM-B channel.
    pub adpcm_b: [i32; 2],
}

impl Default for Ym2610 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2610 {
    /// Create a freshly reset Yamaha YM2610.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ssg: Ym2149::new(),
            addr_a: 0,
            addr_b: 0,
            status0: 0,
            status1: 0,
            flag_mask: 0,
            timer_a_reload: 0,
            timer_a_counter: 0,
            timer_b_reload: 0,
            timer_b_counter: 0,
            timer_b_sub: 0,
            timer_ctrl: 0,
            ch2_slot_fnums: [0; 3],
            ch2_slot_blocks: [0; 3],
            ch2_slot_latches: [0; 3],
            lfo_enable: false,
            lfo_freq: 0,
            lfo_cnt: 0,
            lfo_step: 0,
            eg_prescale: 0,
            eg_clock: 0,
            adpcm_a_div: 0,
            adpcm_a_tl: 63,
            fm: std::array::from_fn(|_| FmChannel::new()),
            adpcm_a: std::array::from_fn(|_| AdpcmAChannel::new()),
            adpcm_b: AdpcmBChannel::new(),
            fm_tables: std::sync::Arc::new(FmTables::build()),
            adpcm_a_vol: build_adpcm_a_vol_lut(),
            adpcm_a_active: 0,
            adpcm_a_level: 256,
            ssg_level: 256,
        }
    }

    /// Sets how loud the ADPCM-A channels are against the others, 256 being as they come. It is
    /// the board's and is not kept in savestates. Blazing Tornado's sound in MAME 0.289 (ymfm)
    /// has them at 1.91 times that, with FM and ADPCM-B at 0.99.
    pub const fn set_adpcm_a_level(&mut self, level: i32) {
        self.adpcm_a_level = level;
    }

    /// Sets how loud the SSG is against the others, 256 being as it comes. It is the board's, whose
    /// resistors mix the SSG's own pins in, and is not kept in savestates. With the SSG routed at
    /// 1.0, Taito F2's sound in MAME 0.289 (ymfm) has it at 3.12 times that.
    pub const fn set_ssg_level(&mut self, level: i32) {
        self.ssg_level = level;
    }

    /// Reset YM2610 registers and channels.
    pub fn reset(&mut self) {
        self.ssg = Ym2149::new();
        self.addr_a = 0;
        self.addr_b = 0;
        self.status0 = 0;
        self.status1 = 0;
        self.flag_mask = 0;
        self.timer_a_reload = 0;
        self.timer_a_counter = 0;
        self.timer_b_reload = 0;
        self.timer_b_counter = 0;
        self.timer_b_sub = 0;
        self.timer_ctrl = 0;
        self.ch2_slot_fnums = [0; 3];
        self.ch2_slot_blocks = [0; 3];
        self.ch2_slot_latches = [0; 3];
        self.lfo_enable = false;
        self.lfo_freq = 0;
        self.lfo_cnt = 0;
        self.lfo_step = 0;
        self.eg_prescale = 0;
        self.eg_clock = 0;
        self.adpcm_a_div = 0;
        self.adpcm_a_tl = 63;
        self.adpcm_a_active = 0;
        self.fm = std::array::from_fn(|_| FmChannel::new());
        self.adpcm_a = std::array::from_fn(|_| AdpcmAChannel::new());
        self.adpcm_b = AdpcmBChannel::new();
    }

    /// True if either Timer A or Timer B has raised `/IRQ`.
    #[inline(always)]
    pub const fn irq(&self) -> bool {
        (self.status0 & 0x03) != 0
    }

    /// Read Z80 port `$04..$07` (`port & 3`).
    pub fn read_port(&self, port: u8) -> u8 {
        match port & 3 {
            0 => self.status0,
            1 => {
                if self.addr_a <= 0x0F {
                    self.ssg.read(self.addr_a)
                } else {
                    0xFF
                }
            }
            2 => self.status1 & !self.flag_mask,
            _ => 0xFF,
        }
    }

    /// Write Z80 port `$04..$07` (`port & 3`).
    pub fn write_port(&mut self, port: u8, val: u8) {
        match port & 3 {
            0 => self.addr_a = val,
            1 => self.write_reg_a(self.addr_a, val),
            2 => self.addr_b = val,
            3 => self.write_reg_b(self.addr_b, val),
            _ => unreachable!(),
        }
    }

    fn write_reg_a(&mut self, reg: u8, val: u8) {
        match reg {
            0x00..=0x0F => self.ssg.write(reg, val),
            0x10 => self.adpcm_b.write_control(val),
            0x11 => {
                self.adpcm_b.pan_l = (val & 0x80) != 0;
                self.adpcm_b.pan_r = (val & 0x40) != 0;
            }
            0x12 => self.adpcm_b.start_reg = (self.adpcm_b.start_reg & 0xFF00) | u16::from(val),
            0x13 => {
                self.adpcm_b.start_reg = (self.adpcm_b.start_reg & 0x00FF) | (u16::from(val) << 8)
            }
            0x14 => self.adpcm_b.end_reg = (self.adpcm_b.end_reg & 0xFF00) | u16::from(val),
            0x15 => self.adpcm_b.end_reg = (self.adpcm_b.end_reg & 0x00FF) | (u16::from(val) << 8),
            0x19 => self.adpcm_b.delta_n = (self.adpcm_b.delta_n & 0xFF00) | u16::from(val),
            0x1A => self.adpcm_b.delta_n = (self.adpcm_b.delta_n & 0x00FF) | (u16::from(val) << 8),
            0x1B => self.adpcm_b.level = val,
            0x1C => {
                // Flag control: bits set to 1 clear and mask the corresponding EOS status bits.
                self.status1 &= !(val & 0xBF);
                self.flag_mask = val & 0xBF;
            }
            0x22 => {
                self.lfo_enable = (val & 0x08) != 0;
                self.lfo_freq = val & 0x07;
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
                    self.recompute_fm_ch_phase_incs(1);
                }
                if val & 0x10 != 0 {
                    self.status0 &= !0x01;
                }
                if val & 0x20 != 0 {
                    self.status0 &= !0x02;
                }
                // Rising edge on Load A (bit 0) or Load B (bit 1) loads the counter.
                if (val & 0x01 != 0) && (prev & 0x01 == 0) {
                    self.timer_a_counter = 1024 - self.timer_a_reload;
                }
                if (val & 0x02 != 0) && (prev & 0x02 == 0) {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    self.timer_b_sub = 0;
                }
            }
            0x28 => {
                // FM Key On/Off: channels 1, 2, 5, 6 map to indices 0, 1, 2, 3.
                let ch_idx = match val & 7 {
                    1 => Some(0),
                    2 => Some(1),
                    5 => Some(2),
                    6 => Some(3),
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
            0x30..=0xB6 => self.write_fm_reg(0, reg, val),
            _ => {}
        }
    }

    fn write_reg_b(&mut self, reg: u8, val: u8) {
        match reg {
            0x00 => {
                let key_off = (val & 0x80) != 0;
                for (ch, slot) in self.adpcm_a.iter_mut().enumerate() {
                    if val & (1 << ch) != 0 {
                        if key_off {
                            slot.key_off();
                            self.adpcm_a_active &= !(1 << ch);
                        } else {
                            slot.key_on();
                            self.adpcm_a_active |= 1 << ch;
                        }
                    }
                }
            }
            0x01 => self.adpcm_a_tl = val & 0x3F,
            0x08..=0x0D => {
                let ch = usize::from(reg - 0x08);
                self.adpcm_a[ch].pan_l = (val & 0x80) != 0;
                self.adpcm_a[ch].pan_r = (val & 0x40) != 0;
                self.adpcm_a[ch].level = val & 0x1F;
            }
            0x10..=0x15 => {
                let ch = usize::from(reg - 0x10);
                self.adpcm_a[ch].start_reg = (self.adpcm_a[ch].start_reg & 0xFF00) | u16::from(val);
            }
            0x18..=0x1D => {
                let ch = usize::from(reg - 0x18);
                self.adpcm_a[ch].start_reg =
                    (self.adpcm_a[ch].start_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x20..=0x25 => {
                let ch = usize::from(reg - 0x20);
                self.adpcm_a[ch].end_reg = (self.adpcm_a[ch].end_reg & 0xFF00) | u16::from(val);
            }
            0x28..=0x2D => {
                let ch = usize::from(reg - 0x28);
                self.adpcm_a[ch].end_reg =
                    (self.adpcm_a[ch].end_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x30..=0xB6 => self.write_fm_reg(2, reg, val),
            _ => {}
        }
    }

    fn write_fm_reg(&mut self, bank_base: usize, reg: u8, val: u8) {
        // Channel 2 (bank 0) 3-slot mode frequency registers:
        // $A9/$AD -> Op1 (idx 0), $AA/$AE -> Op2 (idx 1), $A8/$AC -> Op3 (idx 2).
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
                        let op = &mut self.fm[1].ops[s];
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

        // YM2610 only implements sub-channels 1 and 2 on each bank (channel 0 & 3 don't exist).
        let sub = match reg & 3 {
            1 => 0,
            2 => 1,
            _ => return,
        };
        let ch_idx = bank_base + sub;
        let ch2_3slot = ch_idx == 1 && (self.timer_ctrl & 0xC0) != 0;
        let ch = &mut self.fm[ch_idx];

        if reg < 0xA0 {
            // Operator slot mapping: bits 3..2 -> 0=Op1, 1=Op3, 2=Op2, 3=Op4.
            let op_idx = match (reg >> 2) & 3 {
                0 => 0,
                1 => 2,
                2 => 1,
                3 => 3,
                _ => unreachable!(),
            };
            let op = &mut ch.ops[op_idx];
            match reg & 0xF0 {
                0x30 => {
                    op.dt = (val >> 4) & 7;
                    op.mul = val & 0x0F;
                    let (fnum, block) = if ch2_3slot && op_idx < 3 {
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

    /// Recompute cached `phase_inc` for all 4 operators of FM channel `ch_idx`.
    pub(crate) fn recompute_fm_ch_phase_incs(&mut self, ch_idx: usize) {
        let ch2_3slot = ch_idx == 1 && (self.timer_ctrl & 0xC0) != 0;
        let ch = &mut self.fm[ch_idx];
        for (op_idx, op) in ch.ops.iter_mut().enumerate() {
            let (fnum, block) = if ch2_3slot && op_idx < 3 {
                (self.ch2_slot_fnums[op_idx], self.ch2_slot_blocks[op_idx])
            } else {
                (ch.fnum, ch.block)
            };
            op.phase_inc = fm::calc_phase_inc(fnum, block, op.dt, op.mul);
        }
    }

    /// Recompute cached `phase_inc` for all FM channels (e.g. after savestate load).
    pub(crate) fn recompute_all_phase_incs(&mut self) {
        for ch_idx in 0..4 {
            self.recompute_fm_ch_phase_incs(ch_idx);
        }
    }

    /// Clocks the integrated SSG by `ssg_clocks` ticks of the 2 MHz YM2610 SSG clock
    /// (`8 MHz / 4`, i.e., `36` ticks per 144-clock FM sample).
    ///
    /// Because `forge-ym2149` (`Chip::Ym2149`) divides its input clock by 16 per half-period
    /// (32 per full tone cycle) while the YM2610 SSG divides its 2 MHz clock by 8 per
    /// half-period (`f_tone = 8 MHz / (64 * TP) = 125,000 / TP Hz`), feeding `2x` yields exact
    /// datasheet tone, noise, and envelope frequencies.
    #[inline]
    pub fn clock_ssg(&mut self, ssg_clocks: u32) {
        if ssg_clocks > 0 {
            self.ssg.clock_many(ssg_clocks.saturating_mul(2));
        }
    }

    /// Advance the YM2610 by one native FM sample (`144` YM2610 clocks = `1/55555.56` s),
    /// returning stereo `(left, right)` PCM samples in `i16`.
    ///
    /// - `v_rom_a`: ADPCM-A sample ROM/RAM (V-ROM on carts, PCM RAM on CD).
    /// - `v_rom_b`: ADPCM-B sample ROM (second V-ROM on carts if separate, else same as `v_rom_a`;
    ///   empty on Neo Geo CD, which uses YM2610B-without-B or ignores ADPCM-B).
    pub fn step_sample(&mut self, v_rom_a: &[u8], v_rom_b: &[u8]) -> (i16, i16) {
        self.step_sample_opts(v_rom_a, v_rom_b, true, 36)
    }

    /// Advance the YM2610 by one native FM sample with optional output synthesis and
    /// caller-batched SSG clocking.
    ///
    /// When `emit` is `false`, timers, LFO, FM phase/EG/Op1 feedback, and ADPCM state
    /// still advance identically, while unused output synthesis and mixing are skipped.
    /// Passing `ssg_clocks = 0` lets a resampling loop batch SSG clocks across dropped
    /// samples and flush them before the next emitted sample or scanline boundary.
    pub fn step_sample_opts(
        &mut self,
        v_rom_a: &[u8],
        v_rom_b: &[u8],
        emit: bool,
        ssg_clocks: u32,
    ) -> (i16, i16) {
        let p = self.step_sample_parts(v_rom_a, v_rom_b, emit, ssg_clocks);
        let ssg = (p.ssg * self.ssg_level) >> 8;
        let side = |i: usize| {
            let a = (p.adpcm_a[i] * self.adpcm_a_level) >> 8;
            (p.fm[i] + ssg + a + p.adpcm_b[i]).clamp(-32_768, 32_767) as i16
        };
        (side(0), side(1))
    }

    /// The same step with each part of the chip by itself, for a board that mixes them its own way:
    /// the SSG leaves the chip at pins of its own. The levels
    /// that the board sets do not change them.
    pub fn step_sample_parts(
        &mut self,
        v_rom_a: &[u8],
        v_rom_b: &[u8],
        emit: bool,
        ssg_clocks: u32,
    ) -> Parts {
        // 1. Timers (Timer A ticks every FM sample; Timer B every 16 FM samples).
        if self.timer_ctrl & 0x01 != 0 {
            if self.timer_a_counter <= 1 {
                self.timer_a_counter = 1024 - self.timer_a_reload;
                if self.timer_ctrl & 0x04 != 0 {
                    self.status0 |= 0x01;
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
                        self.status0 |= 0x02;
                    }
                } else {
                    self.timer_b_counter -= 1;
                }
            }
        }

        // 2. LFO.
        if self.lfo_enable {
            self.lfo_cnt += 1;
            if self.lfo_cnt >= LFO_DIVIDERS[usize::from(self.lfo_freq & 7)] {
                self.lfo_cnt = 0;
                self.lfo_step = (self.lfo_step + 1) & 127;
            }
        } else {
            self.lfo_step = 0;
        }
        let lfo_am: u16 = if self.lfo_step < 64 {
            u16::from(self.lfo_step) << 1
        } else {
            u16::from(127 - self.lfo_step) << 1
        };

        // 3. FM channels (EG ticks every 3 FM samples).
        self.eg_prescale += 1;
        let tick_eg = if self.eg_prescale >= 3 {
            self.eg_prescale = 0;
            self.eg_clock = self.eg_clock.wrapping_add(1);
            true
        } else {
            false
        };

        let mut out = Parts::default();
        let ch2_3slot = (self.timer_ctrl & 0xC0) != 0;
        let tables = &self.fm_tables;

        for (i, ch) in self.fm.iter_mut().enumerate() {
            let slot_freqs = if i == 1 && ch2_3slot {
                Some((self.ch2_slot_fnums, self.ch2_slot_blocks))
            } else {
                None
            };
            let (fl, fr) =
                step_fm_channel(ch, slot_freqs, self.eg_clock, tick_eg, lfo_am, tables, emit);
            out.fm[0] += fl >> 1;
            out.fm[1] += fr >> 1;
        }

        // 4. SSG (`forge-ym2149` at 2 MHz = 36 SSG clocks per FM sample; doubled internally for
        // `Chip::Ym2149`'s 16-clock half-period divider so f_tone = 8 MHz / (64 * TP)).
        self.clock_ssg(ssg_clocks);
        if emit {
            out.ssg = (self.ssg.output() * 3500.0) as i32;
        }

        // 5. ADPCM-A (6 channels at 18.518 kHz = every 3 FM samples).
        self.adpcm_a_div += 1;
        let tick_a = if self.adpcm_a_div >= 3 {
            self.adpcm_a_div = 0;
            true
        } else {
            false
        };
        if self.adpcm_a_active != 0 {
            if emit {
                let master_att = usize::from(63 - (self.adpcm_a_tl & 63));
                let mut mask = self.adpcm_a_active;
                while mask != 0 {
                    let i = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let ch = &mut self.adpcm_a[i];
                    if tick_a {
                        if ch.step(v_rom_a) {
                            self.status1 |= (1 << i) & !self.flag_mask;
                        }
                        if !ch.playing && ch.sample == 0 {
                            self.adpcm_a_active &= !(1 << i);
                        }
                    }
                    if ch.playing {
                        let ch_att = usize::from(31 - (ch.level & 31));
                        let gain = self.adpcm_a_vol[(master_att + ch_att).min(127)];
                        let sample = (ch.sample * gain) >> 8;
                        if ch.pan_l {
                            out.adpcm_a[0] += sample;
                        }
                        if ch.pan_r {
                            out.adpcm_a[1] += sample;
                        }
                    }
                }
            } else if tick_a {
                let mut mask = self.adpcm_a_active;
                while mask != 0 {
                    let i = mask.trailing_zeros() as usize;
                    mask &= mask - 1;
                    let ch = &mut self.adpcm_a[i];
                    if ch.step(v_rom_a) {
                        self.status1 |= (1 << i) & !self.flag_mask;
                    }
                    if !ch.playing && ch.sample == 0 {
                        self.adpcm_a_active &= !(1 << i);
                    }
                }
            }
        }

        // 6. ADPCM-B (Delta-T).
        let (bl, br, b_eos) = self.adpcm_b.step(v_rom_b);
        if b_eos {
            self.status1 |= 0x80 & !self.flag_mask;
        }
        if !emit {
            return Parts::default();
        }
        out.adpcm_b = [bl >> 1, br >> 1];
        out
    }

    /// Advance timers only (no sample synthesis) when running headless/muted frames.
    pub fn step_timers_only(&mut self, samples: u32) {
        for _ in 0..samples {
            if self.timer_ctrl & 0x01 != 0 {
                if self.timer_a_counter <= 1 {
                    self.timer_a_counter = 1024 - self.timer_a_reload;
                    if self.timer_ctrl & 0x04 != 0 {
                        self.status0 |= 0x01;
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
                            self.status0 |= 0x02;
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

    #[test]
    fn ym2610_timers_fire_irq_and_clear_on_reset_bits() {
        let mut ym = Ym2610::new();
        // Set Timer A reload to 1020 (fires after 4 FM samples).
        ym.write_port(0, 0x24);
        ym.write_port(1, 0xFF); // 1020 >> 2 = 255
        ym.write_port(0, 0x25);
        ym.write_port(1, 0x00);
        // Enable & load Timer A (bits 0 and 2).
        ym.write_port(0, 0x27);
        ym.write_port(1, 0x05);
        assert!(!ym.irq());

        for _ in 0..3 {
            ym.step_sample(&[], &[]);
        }
        assert!(!ym.irq());

        ym.step_sample(&[], &[]);
        assert!(ym.irq());
        assert_eq!(ym.read_port(0) & 1, 1);

        // Reset Timer A flag (bit 4).
        ym.write_port(0, 0x27);
        ym.write_port(1, 0x15);
        assert!(!ym.irq());
    }

    #[test]
    fn ym2610_fm_and_adpcm_a_produce_non_zero_audio_and_eos() {
        let mut ym = Ym2610::new();
        // Configure FM channel 0 (hardware ch 1), algo 7, Op1 AR=31, TL=0, Fnum=0x200, Block=4.
        for &(r, v) in &[
            (0x31, 0x01),
            (0x41, 0x00),
            (0x51, 0x1F),
            (0xB1, 0x07),
            (0xB5, 0xC0),
            (0xA5, 0x22),
            (0xA1, 0x00),
            (0x28, 0x11), // Key on Op1 of ch 1
        ] {
            ym.write_port(0, r);
            ym.write_port(1, v);
        }

        let mut peak = 0i32;
        for _ in 0..200 {
            let (l, r) = ym.step_sample(&[], &[]);
            peak = peak.max(i32::from(l).abs()).max(i32::from(r).abs());
        }
        assert!(peak > 500, "FM output peak too low: {peak}");

        // ADPCM-A channel 0 plays 256 bytes (0x0000..=0x00FF) and sets EOS bit 0.
        let vrom = vec![0x35u8; 512];
        ym.write_port(2, 0x01);
        ym.write_port(3, 0x3F); // master max
        ym.write_port(2, 0x08);
        ym.write_port(3, 0xDF); // L+R, vol 31
        ym.write_port(2, 0x10);
        ym.write_port(3, 0x00); // start lo
        ym.write_port(2, 0x18);
        ym.write_port(3, 0x00); // start hi
        ym.write_port(2, 0x20);
        ym.write_port(3, 0x00); // end lo -> 0x00FF
        ym.write_port(2, 0x28);
        ym.write_port(3, 0x00); // end hi
        ym.write_port(2, 0x00);
        ym.write_port(3, 0x01); // key on ch 0

        for _ in 0..2000 {
            ym.step_sample(&vrom, &[]);
        }
        assert_ne!(ym.read_port(2) & 0x01, 0, "ADPCM-A ch 0 EOS flag should be set");
    }

    #[test]
    fn ym2610_masked_eos_flags_do_not_latch_while_masked() {
        let mut ym = Ym2610::new();
        let vrom = vec![0x35u8; 512];
        // Mask ADPCM-A ch 0 (bit 0) and ADPCM-B (bit 7) via $1C.
        ym.write_port(0, 0x1C);
        ym.write_port(1, 0x81);

        // Run ADPCM-A ch 0 and ADPCM-B to EOS while masked.
        ym.write_port(2, 0x10);
        ym.write_port(3, 0x00);
        ym.write_port(2, 0x18);
        ym.write_port(3, 0x00);
        ym.write_port(2, 0x20);
        ym.write_port(3, 0x00);
        ym.write_port(2, 0x28);
        ym.write_port(3, 0x00);
        ym.write_port(2, 0x00);
        ym.write_port(3, 0x01);

        ym.write_port(0, 0x12);
        ym.write_port(1, 0x00);
        ym.write_port(0, 0x13);
        ym.write_port(1, 0x00);
        ym.write_port(0, 0x14);
        ym.write_port(1, 0x00);
        ym.write_port(0, 0x15);
        ym.write_port(1, 0x00);
        ym.write_port(0, 0x19);
        ym.write_port(1, 0xFF);
        ym.write_port(0, 0x1A);
        ym.write_port(1, 0xFF);
        ym.write_port(0, 0x1B);
        ym.write_port(1, 0xFF);
        ym.write_port(0, 0x10);
        ym.write_port(1, 0x80);

        for _ in 0..2000 {
            ym.step_sample(&vrom, &vrom);
        }
        // Unmask both flags; neither should have latched while masked.
        ym.write_port(0, 0x1C);
        ym.write_port(1, 0x00);
        assert_eq!(ym.read_port(2) & 0x81, 0);
    }

    #[test]
    fn ym2610_state_roundtrip_preserves_registers_and_timers() {
        let mut ym = Ym2610::new();
        ym.write_port(0, 0x24);
        ym.write_port(1, 0x80);
        ym.write_port(0, 0x27);
        ym.write_port(1, 0x05);
        ym.write_port(2, 0x01);
        ym.write_port(3, 0x2A);

        let mut io = StateIo::save();
        ym.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ym2610::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored.timer_a_reload, ym.timer_a_reload);
        assert_eq!(restored.timer_ctrl, ym.timer_ctrl);
        assert_eq!(restored.adpcm_a_tl, ym.adpcm_a_tl);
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
    fn ym2610_fm_pitch_ssg_pitch_and_high_rate_eg_match_datasheet() {
        // 1. FM pitch: f_out = (fnum * fs / 2^21) * 2^block * mul at fs = 8 MHz / 144 = 55,555.56 Hz.
        // block=4, fnum=1038, mul=1 -> 439.98 Hz.
        let mut ym = Ym2610::new();
        let fnum = 1038u16;
        let block = 4u8;
        let expected_fm = f64::from(fnum) * 16.0 * NATIVE_SAMPLE_RATE / 2_097_152.0;
        for &(r, v) in &[
            (0x31, 0x01),
            (0x41, 0x00),
            (0x51, 0x1F),
            (0xB1, 0x07),
            (0xB5, 0xC0),
            (0xA5, (block << 3) | ((fnum >> 8) as u8 & 7)),
            (0xA1, (fnum & 0xFF) as u8),
            (0x28, 0x11),
        ] {
            ym.write_port(0, r);
            ym.write_port(1, v);
        }
        let samples: Vec<i16> = (0..4096).map(|_| ym.step_sample(&[], &[]).0).collect();
        let measured_fm = measure_zero_crossing_hz(&samples[64..], NATIVE_SAMPLE_RATE);
        assert!(
            (measured_fm - expected_fm).abs() / expected_fm < 0.005,
            "YM2610 FM pitch: measured {measured_fm:.2} Hz, expected {expected_fm:.2} Hz"
        );

        // 2. SSG pitch: f_tone = 8,000,000 / (64 * TP) = 125,000 / TP Hz.
        // TP = 284 -> 440.14 Hz (not 220.07 Hz!).
        let mut ssg_ym = Ym2610::new();
        let tp = 284u16;
        for &(r, v) in &[
            (0x00, (tp & 0xFF) as u8),
            (0x01, (tp >> 8) as u8),
            (0x07, 0x3E), // tone A on
            (0x08, 0x0F), // vol 15
        ] {
            ssg_ym.write_port(0, r);
            ssg_ym.write_port(1, v);
        }
        let ssg_samples: Vec<i16> = (0..4096).map(|_| ssg_ym.step_sample(&[], &[]).0).collect();
        // SSG is unipolar (0..+3500); measure rising edges across midpoint 1000.
        let mut rises = Vec::new();
        for i in 1..ssg_samples.len() {
            if ssg_samples[i - 1] < 1000 && ssg_samples[i] >= 1000 {
                rises.push(i as f64);
            }
        }
        assert!(rises.len() >= 10, "too few SSG edges: {}", rises.len());
        let measured_ssg =
            ((rises.len() - 1) as f64) * NATIVE_SAMPLE_RATE / (rises.last().unwrap() - rises[0]);
        let expected_ssg = 125_000.0 / f64::from(tp);
        assert!(
            (measured_ssg - expected_ssg).abs() / expected_ssg < 0.01,
            "YM2610 SSG pitch: measured {measured_ssg:.2} Hz, expected {expected_ssg:.2} Hz"
        );

        // 3. High-rate EG decay: DR=24 (eff_rate=48 -> 1 step/EG tick = 3072 samples) and
        // DR=30 (eff_rate=60 -> 8 steps/EG tick = 384 samples) must not freeze or under-step.
        for &(dr, expected_samples) in &[(24u8, 3072u32), (26, 1536), (28, 768), (30, 384)] {
            let mut eg_ym = Ym2610::new();
            for &(r, v) in &[
                (0x31, 0x01),
                (0x41, 0x00),
                (0x51, 0x1F), // AR=31 (instant)
                (0x61, dr),   // DR=dr
                (0x81, 0xF0), // SL=15 (992), RR=0
                (0xB1, 0x07),
                (0xB5, 0xC0),
                (0x28, 0x11),
            ] {
                eg_ym.write_port(0, r);
                eg_ym.write_port(1, v);
            }
            let mut n = 0u32;
            while eg_ym.fm[0].ops[0].env_level < 992 && n < 20_000 {
                eg_ym.step_sample(&[], &[]);
                n += 1;
            }
            assert!(
                eg_ym.fm[0].ops[0].env_level >= 992,
                "YM2610 DR={dr} stuck at env={}",
                eg_ym.fm[0].ops[0].env_level
            );
            let rel =
                (f64::from(n) - f64::from(expected_samples)).abs() / f64::from(expected_samples);
            assert!(rel < 0.05, "YM2610 DR={dr}: took {n} samples, expected ~{expected_samples}");
        }
    }
}
