//! Yamaha YM2608 (OPNA) FM, SSG, Delta-T ADPCM-B, and procedural Rhythm audio synthesizer.
//!
//! Combines:
//! - 3-channel SSG (`$00..=$0F` on Port A) via [`forge_ym2149::Ym2149`];
//! - 6-channel, 4-operator FM synthesis (`Port A` ch 0..2, `Port B` ch 3..5) with LFO AM/PM,
//!   SSG-EG, Channel 3 4-slot extended frequency mode, and CSM auto key-on ([`fm`]);
//! - Timer A (10-bit) and Timer B (8-bit) with status/IRQ enable/reset (`$24..=$27`, `$29`);
//! - 1-channel variable-rate Delta-T ADPCM-B (`$00..=$10` on Port B) reading and writing external
//!   ADPCM RAM (`256 KiB` or caller-provided slice) with `EOS` and `BRDY` flags ([`adpcm`]);
//! - 6-channel Rhythm section (`$10..=$1D` on Port A: Bass Drum, Snare Drum, Top Cymbal, Hi-Hat,
//!   Tom-Tom, Rim Shot) powered by clean-room procedurally synthesized PCM drum tables with zero
//!   external ROM required ([`rhythm`]);
//! - Native `55,555.56 Hz` (`8 MHz / 144`) stereo output (`step_sample`), safe Rust
//!   (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`2608` v1).
//!
//! Sources (facts only): Yamaha *YM2608 (OPNA) Application Manual*.

#![forbid(unsafe_code)]

pub mod adpcm;
pub mod fm;
pub mod rhythm;
mod state;

use std::sync::Arc;

use adpcm::AdpcmB;
use fm::{FmChannel, FmTables, step_fm_channel};
use forge_ym2149::Ym2149;
use rhythm::{NUM_RHYTHM, RhythmChannel, rhythm_tables};

/// Standard YM2608 input clock in Hz (`8 MHz`).
pub const YM2608_CLOCK_HZ: u32 = 8_000_000;

/// Master clocks per native stereo output sample (`8 MHz / 144 = 55,555.56 Hz`).
pub const CLOCKS_PER_SAMPLE: u32 = 144;

/// Native stereo output sample rate in Hz (`8_000_000.0 / 144.0`).
pub const NATIVE_SAMPLE_RATE: f64 = 8_000_000.0 / 144.0;

/// Hardware ID byte returned when reading Port 1 with `addr_a == 0xFF`.
pub const YM2608_ID: u8 = 0x01;

/// Status 1 flag bits (`read(2)`).
pub mod status1_bits {
    /// Bit 0: Timer A overflow flag.
    pub const TIMER_A: u8 = 0x01;
    /// Bit 1: Timer B overflow flag.
    pub const TIMER_B: u8 = 0x02;
    /// Bit 2: ADPCM-B End of Sample (`EOS`) flag.
    pub const EOS: u8 = 0x04;
    /// Bit 3: ADPCM-B Buffer Ready (`BRDY`) flag.
    pub const BRDY: u8 = 0x08;
    /// Bit 4: ADPCM-B Zero-level detect (`ZERO`) flag.
    pub const ZERO: u8 = 0x10;
    /// Bit 5: ADPCM-B playback busy (`PCM_BSY`).
    pub const PCM_BSY: u8 = 0x20;
}

/// LFO divider steps (FM samples per 1/128 LFO step) for LFO frequency `0..=7`.
const LFO_DIVIDERS: [u8; 8] = [108, 77, 71, 67, 62, 44, 8, 5];

/// Yamaha YM2608 (OPNA) synthesizer state.
#[derive(Clone)]
pub struct Ym2608 {
    /// Integrated 3-channel SSG (`$00..=$0F` on Port A).
    pub ssg: Ym2149,
    /// Latched Port A register address (Port 0).
    pub addr_a: u8,
    /// Latched Port B register address (Port 2).
    pub addr_b: u8,
    /// Status 0 (Port 0 read): bit 1 = Timer B flag, bit 0 = Timer A flag.
    pub status0: u8,
    /// Status 1 (Port 2 read): bits 4..0 = ZERO, BRDY, EOS, Timer B, Timer A.
    pub status1: u8,
    /// Interrupt enable mask (`$29` bits 4..0; defaults to `0x03` for Timer A/B).
    pub irq_mask: u8,
    /// ADPCM flag control mask (`$10` on Port B, bits 4..0 suppress setting status1 bits).
    pub flag_mask: u8,
    /// OPNA 6-channel mode enable (`$29` bit 7; `false` = 3-ch YM2203 mode, `true` = 6-ch OPNA).
    pub sch_mode: bool,
    /// Timer A 10-bit reload value (`$24`, `$25`).
    pub timer_a_reload: u16,
    /// Timer A countdown in FM samples (`1..=1024`).
    pub timer_a_counter: u16,
    /// Timer B 8-bit reload value (`$26`).
    pub timer_b_reload: u8,
    /// Timer B countdown in 16-sample ticks (`1..=256`).
    pub timer_b_counter: u16,
    /// Timer B sub-sample prescaler (`0..16`).
    pub timer_b_sub: u8,
    /// Timer & Channel 3 mode register (`$27`).
    pub timer_ctrl: u8,
    /// True when CSM triggered a 1-sample key-on pulse on Channel 3 on the previous sample.
    pub csm_active: bool,
    /// Channel 3 (index 2) 4-slot mode per-operator F-numbers (`$A8..=$AA`).
    pub ch2_slot_fnums: [u16; 3],
    /// Channel 3 (index 2) 4-slot mode per-operator blocks (`$AC..=$AE`).
    pub ch2_slot_blocks: [u8; 3],
    /// Channel 3 (index 2) 4-slot mode high-byte latches.
    pub ch2_slot_latches: [u8; 3],
    /// LFO enable (`$22` bit 3).
    pub lfo_enable: bool,
    /// LFO frequency (`$22` bits 2..0).
    pub lfo_freq: u8,
    /// LFO divider counter.
    pub lfo_cnt: u8,
    /// LFO phase step (`0..=127`).
    pub lfo_step: u8,
    /// FM envelope prescaler (ticks every 3 FM samples).
    pub eg_prescale: u8,
    /// FM envelope tick counter.
    pub eg_clock: u32,
    /// Rhythm divider (ticks every 3 FM samples = 18.518 kHz).
    pub rhythm_div: u8,
    /// Rhythm master total level (`$11` bits 5..0; `63` = loudest).
    pub rhythm_tl: u8,
    /// Six 4-operator FM channels (`0..=2` on Port A, `3..=5` on Port B).
    pub fm: [FmChannel; 6],
    /// Six procedural PCM rhythm channels (`BD, SD, TOP, HH, TOM, RIM`).
    pub rhythm: [RhythmChannel; NUM_RHYTHM],
    /// Delta-T ADPCM-B channel (`$00..=$10` on Port B).
    pub adpcm_b: AdpcmB,
    /// Precomputed FM log-sine and exp lookup tables.
    fm_tables: Arc<FmTables>,
}

impl core::fmt::Debug for Ym2608 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Ym2608")
            .field("addr_a", &self.addr_a)
            .field("addr_b", &self.addr_b)
            .field("status0", &self.status0)
            .field("status1", &self.status1)
            .field("irq_mask", &self.irq_mask)
            .field("sch_mode", &self.sch_mode)
            .finish_non_exhaustive()
    }
}

impl Default for Ym2608 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2608 {
    /// Creates a freshly reset Yamaha YM2608 (OPNA).
    #[must_use]
    pub fn new() -> Self {
        // Ensure procedural rhythm tables are ready before audio stepping.
        let _ = rhythm_tables();
        Self {
            ssg: Ym2149::new(),
            addr_a: 0,
            addr_b: 0,
            status0: 0,
            status1: 0,
            irq_mask: 0x03,
            flag_mask: 0,
            sch_mode: false,
            timer_a_reload: 0,
            timer_a_counter: 0,
            timer_b_reload: 0,
            timer_b_counter: 0,
            timer_b_sub: 0,
            timer_ctrl: 0,
            csm_active: false,
            ch2_slot_fnums: [0; 3],
            ch2_slot_blocks: [0; 3],
            ch2_slot_latches: [0; 3],
            lfo_enable: false,
            lfo_freq: 0,
            lfo_cnt: 0,
            lfo_step: 0,
            eg_prescale: 0,
            eg_clock: 0,
            rhythm_div: 0,
            rhythm_tl: 63,
            fm: core::array::from_fn(|_| FmChannel::new()),
            rhythm: core::array::from_fn(|_| RhythmChannel::new()),
            adpcm_b: AdpcmB::new(),
            fm_tables: Arc::new(FmTables::build()),
        }
    }

    /// Resets all YM2608 registers, timers, FM, SSG, ADPCM-B, and rhythm channels.
    pub fn reset(&mut self) {
        self.ssg = Ym2149::new();
        self.addr_a = 0;
        self.addr_b = 0;
        self.status0 = 0;
        self.status1 = 0;
        self.irq_mask = 0x03;
        self.flag_mask = 0;
        self.sch_mode = false;
        self.timer_a_reload = 0;
        self.timer_a_counter = 0;
        self.timer_b_reload = 0;
        self.timer_b_counter = 0;
        self.timer_b_sub = 0;
        self.timer_ctrl = 0;
        self.csm_active = false;
        self.ch2_slot_fnums = [0; 3];
        self.ch2_slot_blocks = [0; 3];
        self.ch2_slot_latches = [0; 3];
        self.lfo_enable = false;
        self.lfo_freq = 0;
        self.lfo_cnt = 0;
        self.lfo_step = 0;
        self.eg_prescale = 0;
        self.eg_clock = 0;
        self.rhythm_div = 0;
        self.rhythm_tl = 63;
        self.fm = core::array::from_fn(|_| FmChannel::new());
        self.rhythm = core::array::from_fn(|_| RhythmChannel::new());
        self.adpcm_b = AdpcmB::new();
    }

    /// Returns the native stereo sample rate (`55,555.56 Hz`).
    #[must_use]
    pub const fn sample_rate(&self) -> f64 {
        NATIVE_SAMPLE_RATE
    }

    /// Returns `true` if any unmasked interrupt source (Timer A, Timer B, EOS, BRDY, ZERO) is active.
    #[must_use]
    #[inline(always)]
    pub const fn irq(&self) -> bool {
        let active = (self.status0 & 0x03) | (self.status1 & 0x1F);
        (active & self.irq_mask) != 0
    }

    /// Reads one of the 4 host CPU I/O ports (`port & 3`) without external ADPCM RAM access:
    /// - `0`: Status 0 (`bit 1` = Timer B, `bit 0` = Timer A)
    /// - `1`: Data A (`$00..=$0F` = SSG register, `$FF` = `0x01` YM2608 hardware ID)
    /// - `2`: Status 1 (`bit 5` = PCM_BSY, `bit 4` = ZERO, `bit 3` = BRDY, `bit 2` = EOS, `bits 1..0` = Timers)
    /// - `3`: Data B (latched ADPCM data byte)
    #[must_use]
    pub fn read(&self, port: u8) -> u8 {
        match port & 3 {
            0 => self.status0 & 0x03,
            1 => match self.addr_a {
                0x00..=0x0F => self.ssg.read(self.addr_a),
                0xFF => YM2608_ID,
                _ => 0xFF,
            },
            2 => {
                let bsy = if self.adpcm_b.playing { status1_bits::PCM_BSY } else { 0 };
                bsy | (self.status1 & 0x1C) | (self.status0 & 0x03)
            }
            3 => self.adpcm_b.data_latch,
            _ => unreachable!(),
        }
    }

    /// Reads one of the 4 host CPU I/O ports (`port & 3`), supporting CPU ADPCM RAM reads on
    /// Port 3 when `addr_b == 0x08`.
    pub fn read_with_ram(&mut self, port: u8, adpcm_ram: &[u8]) -> u8 {
        if (port & 3) == 3 && self.addr_b == 0x08 {
            let (byte, brdy, eos) = self.adpcm_b.read_data(adpcm_ram);
            if brdy && (self.flag_mask & status1_bits::BRDY) == 0 {
                self.status1 |= status1_bits::BRDY;
            }
            if eos && (self.flag_mask & status1_bits::EOS) == 0 {
                self.status1 |= status1_bits::EOS;
            }
            return byte;
        }
        self.read(port)
    }

    /// Writes one of the 4 host CPU I/O ports (`port & 3`):
    /// - `0`: Port A register address
    /// - `1`: Port A register data (`SSG`, `Rhythm`, `Timers`, `LFO`, `FM ch 0..2`)
    /// - `2`: Port B register address
    /// - `3`: Port B register data (`ADPCM-B`, `FM ch 3..5`)
    ///
    /// CPU writes to Port B `$08` (ADPCM-B RAM write) are queued and flushed on the next
    /// [`Self::step_sample`] call; use [`Self::write_with_ram`] for immediate writes.
    pub fn write(&mut self, port: u8, val: u8) {
        self.write_internal(port, val, None);
    }

    /// Writes one of the 4 host CPU I/O ports (`port & 3`) with immediate access to `adpcm_ram`
    /// for CPU ADPCM memory writes on Port B `$08`.
    pub fn write_with_ram(&mut self, port: u8, val: u8, adpcm_ram: &mut [u8]) {
        self.write_internal(port, val, Some(adpcm_ram));
    }

    fn write_internal(&mut self, port: u8, val: u8, adpcm_ram: Option<&mut [u8]>) {
        match port & 3 {
            0 => self.addr_a = val,
            1 => self.write_reg_a(self.addr_a, val),
            2 => self.addr_b = val,
            3 => self.write_reg_b(self.addr_b, val, adpcm_ram),
            _ => unreachable!(),
        }
    }

    fn write_reg_a(&mut self, reg: u8, val: u8) {
        match reg {
            0x00..=0x0F => self.ssg.write(reg, val),
            0x10 => {
                // Rhythm key-on / dump: bit 7 = dump (1) vs key-on (0), bits 5..0 = RIM..BD.
                let dump = (val & 0x80) != 0;
                for (i, ch) in self.rhythm.iter_mut().enumerate() {
                    if (val & (1 << i)) != 0 {
                        if dump {
                            ch.dump();
                        } else {
                            ch.key_on();
                        }
                    }
                }
            }
            0x11 => {
                self.rhythm_tl = val & 0x3F;
            }
            0x18..=0x1D => {
                let idx = usize::from(reg - 0x18);
                self.rhythm[idx].pan_l = (val & 0x80) != 0;
                self.rhythm[idx].pan_r = (val & 0x40) != 0;
                self.rhythm[idx].level = val & 0x1F;
            }
            0x22 => {
                self.lfo_enable = (val & 0x08) != 0;
                self.lfo_freq = val & 0x07;
            }
            0x24 => {
                self.timer_a_reload = (self.timer_a_reload & 0x0003) | (u16::from(val) << 2);
            }
            0x25 => {
                self.timer_a_reload = (self.timer_a_reload & 0x03FC) | u16::from(val & 3);
            }
            0x26 => {
                self.timer_b_reload = val;
            }
            0x27 => {
                let prev = self.timer_ctrl;
                self.timer_ctrl = val;
                if ((prev ^ val) & 0xC0) != 0 {
                    self.recompute_fm_ch_phase_incs(2);
                }
                if (val & 0x10) != 0 {
                    self.status0 &= !status1_bits::TIMER_A;
                    self.status1 &= !status1_bits::TIMER_A;
                }
                if (val & 0x20) != 0 {
                    self.status0 &= !status1_bits::TIMER_B;
                    self.status1 &= !status1_bits::TIMER_B;
                }
                if (val & 0x01) != 0 && (prev & 0x01) == 0 {
                    self.timer_a_counter = 1024 - self.timer_a_reload;
                }
                if (val & 0x02) != 0 && (prev & 0x02) == 0 {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    self.timer_b_sub = 0;
                }
            }
            0x28 => {
                // FM Key On/Off: 0..2 -> ch 0..2, 4..6 -> ch 3..5 (gated on sch_mode for ch 3..5).
                let ch_idx = match val & 7 {
                    0 => Some(0),
                    1 => Some(1),
                    2 => Some(2),
                    4 if self.sch_mode => Some(3),
                    5 if self.sch_mode => Some(4),
                    6 if self.sch_mode => Some(5),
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
            0x29 => {
                self.sch_mode = (val & 0x80) != 0;
                self.irq_mask = val & 0x1F;
            }
            0x30..=0xB6 => self.write_fm_reg(0, reg, val),
            _ => {}
        }
    }

    fn write_reg_b(&mut self, reg: u8, val: u8, adpcm_ram: Option<&mut [u8]>) {
        match reg {
            0x00 => {
                let (brdy, eos) = self.adpcm_b.write_control1(val);
                if brdy && (self.flag_mask & status1_bits::BRDY) == 0 {
                    self.status1 |= status1_bits::BRDY;
                }
                if eos && (self.flag_mask & status1_bits::EOS) == 0 {
                    self.status1 |= status1_bits::EOS;
                }
            }
            0x01 => self.adpcm_b.write_control2(val),
            0x02 => self.adpcm_b.start_reg = (self.adpcm_b.start_reg & 0xFF00) | u16::from(val),
            0x03 => {
                self.adpcm_b.start_reg = (self.adpcm_b.start_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x04 => self.adpcm_b.end_reg = (self.adpcm_b.end_reg & 0xFF00) | u16::from(val),
            0x05 => {
                self.adpcm_b.end_reg = (self.adpcm_b.end_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x06 => self.adpcm_b.prescale = (self.adpcm_b.prescale & 0xFF00) | u16::from(val),
            0x07 => {
                self.adpcm_b.prescale = (self.adpcm_b.prescale & 0x00FF) | (u16::from(val) << 8);
            }
            0x08 => {
                let (brdy, eos) = self.adpcm_b.write_data(val, adpcm_ram);
                if brdy && (self.flag_mask & status1_bits::BRDY) == 0 {
                    self.status1 |= status1_bits::BRDY;
                }
                if eos && (self.flag_mask & status1_bits::EOS) == 0 {
                    self.status1 |= status1_bits::EOS;
                }
            }
            0x09 => self.adpcm_b.delta_n = (self.adpcm_b.delta_n & 0xFF00) | u16::from(val),
            0x0A => {
                self.adpcm_b.delta_n = (self.adpcm_b.delta_n & 0x00FF) | (u16::from(val) << 8);
            }
            0x0B => self.adpcm_b.level = val,
            0x0C => self.adpcm_b.limit_reg = (self.adpcm_b.limit_reg & 0xFF00) | u16::from(val),
            0x0D => {
                self.adpcm_b.limit_reg = (self.adpcm_b.limit_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x10 => {
                // Flag control: bit 7 resets status flags; bits 4..0 mask future flag sets.
                if (val & 0x80) != 0 {
                    self.status0 = 0;
                    self.status1 = 0;
                } else {
                    self.flag_mask = val & 0x1F;
                    self.status1 &= !self.flag_mask;
                }
            }
            0x30..=0xB6 => self.write_fm_reg(3, reg, val),
            _ => {}
        }
    }

    fn write_fm_reg(&mut self, bank_base: usize, reg: u8, val: u8) {
        // Channel 3 (index 2, Port A) 4-slot independent frequency registers:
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
        let ch2_4slot = ch_idx == 2 && (self.timer_ctrl & 0xC0) != 0;
        let ch = &mut self.fm[ch_idx];

        if reg < 0xA0 {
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
                    let (fnum, block) = if ch2_4slot && op_idx < 3 {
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

    pub(crate) fn recompute_fm_ch_phase_incs(&mut self, ch_idx: usize) {
        let ch2_4slot = ch_idx == 2 && (self.timer_ctrl & 0xC0) != 0;
        let ch = &mut self.fm[ch_idx];
        for (op_idx, op) in ch.ops.iter_mut().enumerate() {
            let (fnum, block) = if ch2_4slot && op_idx < 3 {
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

    /// Clocks the integrated SSG by `ssg_clocks` ticks of the 2 MHz YM2608 SSG clock
    /// (`36` ticks per 144-clock FM sample).
    #[inline]
    pub fn clock_ssg(&mut self, ssg_clocks: u32) {
        if ssg_clocks > 0 {
            self.ssg.clock_many(ssg_clocks.saturating_mul(2));
        }
    }

    /// Advances the YM2608 by one native `55,555.56 Hz` sample (`8 MHz / 144`) using `adpcm_ram`
    /// and returns stereo `(left, right)` PCM output.
    ///
    /// Performs zero heap allocations.
    pub fn step_sample(&mut self, adpcm_ram: &mut [u8]) -> (i16, i16) {
        // End any previous-sample CSM key-on pulse on Channel 3.
        if self.csm_active {
            self.csm_active = false;
            for op in &mut self.fm[2].ops {
                op.release_csm_key_on();
            }
        }

        // 1. Timers (Timer A ticks every FM sample; Timer B every 16 FM samples).
        if (self.timer_ctrl & 0x01) != 0 {
            if self.timer_a_counter <= 1 {
                self.timer_a_counter = 1024 - self.timer_a_reload;
                if (self.timer_ctrl & 0x04) != 0 {
                    self.status0 |= status1_bits::TIMER_A;
                    if (self.flag_mask & status1_bits::TIMER_A) == 0 {
                        self.status1 |= status1_bits::TIMER_A;
                    }
                }
                if (self.timer_ctrl & 0xC0) == 0x80 {
                    self.csm_active = true;
                    for op in &mut self.fm[2].ops {
                        op.trigger_csm_key_on();
                    }
                }
            } else {
                self.timer_a_counter -= 1;
            }
        }
        if (self.timer_ctrl & 0x02) != 0 {
            self.timer_b_sub += 1;
            if self.timer_b_sub >= 16 {
                self.timer_b_sub = 0;
                if self.timer_b_counter <= 1 {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    if (self.timer_ctrl & 0x08) != 0 {
                        self.status0 |= status1_bits::TIMER_B;
                        if (self.flag_mask & status1_bits::TIMER_B) == 0 {
                            self.status1 |= status1_bits::TIMER_B;
                        }
                    }
                } else {
                    self.timer_b_counter -= 1;
                }
            }
        }

        // 2. Global LFO.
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

        // 3. 6-channel FM (EG ticks every 3 FM samples).
        self.eg_prescale += 1;
        let tick_eg = if self.eg_prescale >= 3 {
            self.eg_prescale = 0;
            self.eg_clock = self.eg_clock.wrapping_add(1);
            true
        } else {
            false
        };

        let mut left: i32 = 0;
        let mut right: i32 = 0;
        let fm_count = if self.sch_mode { 6 } else { 3 };
        let ch2_slot = if (self.timer_ctrl & 0xC0) != 0 {
            Some((self.ch2_slot_fnums, self.ch2_slot_blocks))
        } else {
            None
        };
        let fm_tables = Arc::clone(&self.fm_tables);

        for (i, ch) in self.fm.iter_mut().enumerate() {
            let slot_override = if i == 2 { ch2_slot } else { None };
            let emit = i < fm_count;
            let (fl, fr) = step_fm_channel(
                ch,
                slot_override,
                self.eg_clock,
                tick_eg,
                lfo_am,
                self.lfo_step,
                &fm_tables,
                emit,
            );
            left += fl >> 1;
            right += fr >> 1;
        }

        // 4. 3-channel SSG (mono, summed equally into both stereo channels).
        self.clock_ssg(36);
        let ssg_out = (self.ssg.output() * 3500.0) as i32;
        left += ssg_out;
        right += ssg_out;

        // 5. 6-channel Rhythm (steps at 18,518.5 Hz = every 3 FM samples).
        let rtables = rhythm_tables();
        self.rhythm_div += 1;
        let step_rhythm = if self.rhythm_div >= 3 {
            self.rhythm_div = 0;
            true
        } else {
            false
        };
        let master_att = usize::from(63u8.saturating_sub(self.rhythm_tl & 0x3F));
        for (i, rch) in self.rhythm.iter_mut().enumerate() {
            if step_rhythm {
                rch.step(&rtables.samples[i]);
            }
            if rch.sample != 0 {
                let ch_att = usize::from(31u8.saturating_sub(rch.level & 0x1F));
                let gain = rtables.vol_lut[(master_att + ch_att).min(127)];
                let scaled = (i32::from(rch.sample) * gain) >> 9;
                if rch.pan_l {
                    left += scaled;
                }
                if rch.pan_r {
                    right += scaled;
                }
            }
        }

        // 6. Delta-T ADPCM-B.
        let (bl, br, eos) = self.adpcm_b.step(adpcm_ram);
        if eos && (self.flag_mask & status1_bits::EOS) == 0 {
            self.status1 |= status1_bits::EOS;
        }
        left += bl >> 2;
        right += br >> 2;

        (left.clamp(-32768, 32767) as i16, right.clamp(-32768, 32767) as i16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    fn write_a(chip: &mut Ym2608, reg: u8, val: u8) {
        chip.write(0, reg);
        chip.write(1, val);
    }

    fn write_b(chip: &mut Ym2608, reg: u8, val: u8) {
        chip.write(2, reg);
        chip.write(3, val);
    }

    #[test]
    fn ym2608_hardware_id_and_timers_with_irq_mask() {
        let mut chip = Ym2608::new();
        // Hardware ID check on addr_a = 0xFF.
        chip.write(0, 0xFF);
        assert_eq!(chip.read(1), YM2608_ID);

        // Configure Timer A = 1020 (4 samples) and Timer B = 255 (16 samples).
        write_a(&mut chip, 0x24, (1020 >> 2) as u8);
        write_a(&mut chip, 0x25, (1020 & 3) as u8);
        write_a(&mut chip, 0x26, 255);
        write_a(&mut chip, 0x29, 0x83); // Enable 6-ch mode + Timer A & B IRQ mask
        write_a(&mut chip, 0x27, 0x0F); // Load & Enable A and B

        let mut ram = vec![0u8; 256];
        for _ in 0..3 {
            chip.step_sample(&mut ram);
            assert!(!chip.irq());
        }
        chip.step_sample(&mut ram);
        assert!(chip.irq());
        assert_eq!(chip.read(0) & 0x03, 0x01);

        for _ in 0..12 {
            chip.step_sample(&mut ram);
        }
        assert_eq!(chip.read(0) & 0x03, 0x03);

        // Reset both timer flags.
        write_a(&mut chip, 0x27, 0x3F);
        assert!(!chip.irq());
        assert_eq!(chip.read(0) & 0x03, 0x00);
    }

    #[test]
    fn fm_six_channels_ssg_and_csm_mode_produce_audio() {
        let mut chip = Ym2608::new();
        let mut ram = vec![0u8; 256];

        // Enable 6-channel OPNA mode (`$29` bit 7).
        write_a(&mut chip, 0x29, 0x83);

        // Configure Port B FM Channel 4 (index 3): algo 7, pan Left only, Op1 sine at ~440 Hz.
        write_b(&mut chip, 0xB0, 0x07);
        write_b(&mut chip, 0xB4, 0x80); // Left only
        write_b(&mut chip, 0x30, 0x01); // DT=0, MUL=1
        write_b(&mut chip, 0x40, 0x00); // TL=0 (max)
        write_b(&mut chip, 0x50, 0x1F); // AR=31 (instant attack)
        write_b(&mut chip, 0xA4, 0x22); // Block=4, Fnum high=2
        write_b(&mut chip, 0xA0, 0x80); // Fnum low=0x80
        // Key On Op1 of Channel 4 (`$28`: 0x10 | 0x04).
        write_a(&mut chip, 0x28, 0x14);

        let mut peak_l = 0i16;
        let mut peak_r = 0i16;
        for _ in 0..256 {
            let (l, r) = chip.step_sample(&mut ram);
            peak_l = peak_l.max(l.abs());
            peak_r = peak_r.max(r.abs());
        }
        assert!(peak_l > 2000, "expected strong left FM ch4 output, got {peak_l}");
        assert_eq!(peak_r, 0, "expected muted right FM ch4 output, got {peak_r}");

        // SSG tone on channel A via Port A $00..$0F.
        chip.reset();
        write_a(&mut chip, 0x00, 0x40); // Tone A period low
        write_a(&mut chip, 0x01, 0x00);
        write_a(&mut chip, 0x07, 0x3E); // Enable Tone A only
        write_a(&mut chip, 0x08, 0x0F); // Volume A max
        let mut ssg_peak = 0i16;
        for _ in 0..128 {
            let (l, r) = chip.step_sample(&mut ram);
            assert_eq!(l, r);
            ssg_peak = ssg_peak.max(l.abs());
        }
        assert!(ssg_peak > 200, "expected audible SSG tone, got {ssg_peak}");
    }

    #[test]
    fn procedural_rhythm_drums_play_without_external_rom() {
        let mut chip = Ym2608::new();
        let mut ram = vec![0u8; 64];

        // Master rhythm TL = 63 (loudest).
        write_a(&mut chip, 0x11, 63);
        // Test all 6 procedural drum voices individually.
        for drum_idx in 0..NUM_RHYTHM {
            // Pan Right only on odd drums, Left only on even drums, max instrument level 31.
            let pan = if drum_idx % 2 == 0 { 0x80 } else { 0x40 };
            write_a(&mut chip, 0x18 + drum_idx as u8, pan | 31);
            write_a(&mut chip, 0x10, 1u8 << drum_idx); // Key On single drum

            let mut peak_l = 0i16;
            let mut peak_r = 0i16;
            for _ in 0..512 {
                let (l, r) = chip.step_sample(&mut ram);
                peak_l = peak_l.max(l.abs());
                peak_r = peak_r.max(r.abs());
            }
            if drum_idx % 2 == 0 {
                assert!(peak_l > 500, "drum {drum_idx} left silent: {peak_l}");
                assert_eq!(peak_r, 0, "drum {drum_idx} leaked right: {peak_r}");
            } else {
                assert!(peak_r > 500, "drum {drum_idx} right silent: {peak_r}");
                assert_eq!(peak_l, 0, "drum {drum_idx} leaked left: {peak_l}");
            }
            // Dump drum before testing the next one.
            write_a(&mut chip, 0x10, 0x80 | (1u8 << drum_idx));
        }
    }

    #[test]
    fn adpcm_b_cpu_ram_write_read_and_playback_with_brdy_eos() {
        let mut chip = Ym2608::new();
        let mut ram = vec![0u8; 256 * 1024];

        // Enable EOS and BRDY interrupts in `$29` (bit 2 = EOS, bit 3 = BRDY).
        write_a(&mut chip, 0x29, 0x8F);
        // Unmask flags in Port B `$10`.
        write_b(&mut chip, 0x10, 0x80); // Reset flags
        write_b(&mut chip, 0x10, 0x00); // Unmask all

        // Control 2: L+R pan, 1-bit DRAM mode (`shift = 2`, 4-byte blocks -> 256 KiB).
        write_b(&mut chip, 0x01, 0xC0);
        // Start = 0x0000 (byte 0), End = 0x0001 (bytes 0..=7, 8 bytes = 16 nibbles), Limit = 0xFFFF.
        write_b(&mut chip, 0x02, 0x00);
        write_b(&mut chip, 0x03, 0x00);
        write_b(&mut chip, 0x04, 0x01);
        write_b(&mut chip, 0x05, 0x00);
        write_b(&mut chip, 0x0C, 0xFF);
        write_b(&mut chip, 0x0D, 0xFF);

        // CPU memory write mode: REC=1, MEMDATA=1 (`0x60`).
        write_b(&mut chip, 0x00, 0x60);
        assert_ne!(chip.read(2) & status1_bits::BRDY, 0);
        for i in 0..8u8 {
            chip.write_with_ram(2, 0x08, &mut ram);
            chip.write_with_ram(3, 0x77u8.wrapping_sub(i), &mut ram);
        }
        assert_eq!(ram[0], 0x77);
        assert_eq!(ram[7], 0x70);
        assert_ne!(chip.read(2) & status1_bits::EOS, 0);

        // Verify CPU memory readback (2 dummy reads + data bytes).
        write_b(&mut chip, 0x10, 0x80);
        write_b(&mut chip, 0x00, 0x20); // MEMDATA=1, REC=0, START=0
        chip.write(2, 0x08);
        let _d0 = chip.read_with_ram(3, &ram);
        let _d1 = chip.read_with_ram(3, &ram);
        assert_eq!(chip.read_with_ram(3, &ram), 0x77);

        // Play back the uploaded ADPCM-B sample at full rate (`delta_n = 0xFFFF`, level = 255).
        write_b(&mut chip, 0x10, 0x80);
        write_b(&mut chip, 0x09, 0xFF);
        write_b(&mut chip, 0x0A, 0xFF);
        write_b(&mut chip, 0x0B, 0xFF);
        write_b(&mut chip, 0x00, 0xA0); // START=1, MEMDATA=1

        let mut peak = 0i16;
        for _ in 0..32 {
            let (l, r) = chip.step_sample(&mut ram);
            assert_eq!(l, r);
            peak = peak.max(l.abs());
        }
        assert!(peak > 500, "expected audible ADPCM-B output, got {peak}");
        assert_ne!(chip.read(2) & status1_bits::EOS, 0);
        assert!(chip.irq());
    }

    #[test]
    fn state_roundtrip_is_bit_exact() {
        let mut chip = Ym2608::new();
        let mut ram = vec![0x55u8; 4096];
        write_a(&mut chip, 0x29, 0x83);
        write_a(&mut chip, 0x11, 60);
        write_a(&mut chip, 0x18, 0xDF);
        write_a(&mut chip, 0x10, 0x01); // Trigger BD
        write_a(&mut chip, 0xB0, 0x07);
        write_a(&mut chip, 0xB4, 0xC0);
        write_a(&mut chip, 0x30, 0x02);
        write_a(&mut chip, 0x40, 0x10);
        write_a(&mut chip, 0x50, 0x1A);
        write_a(&mut chip, 0xA4, 0x24);
        write_a(&mut chip, 0xA0, 0x40);
        write_a(&mut chip, 0x28, 0xF0);

        for _ in 0..40 {
            chip.step_sample(&mut ram);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ym2608::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());

        let mut ram_b = ram.clone();
        for i in 0..48 {
            assert_eq!(chip.step_sample(&mut ram), restored.step_sample(&mut ram_b), "sample {i}");
        }
    }

    #[test]
    fn sch_gating_csm_mode_and_deferred_adpcm_write() {
        let mut chip = Ym2608::new();
        let mut ram = vec![0u8; 256];

        // With sch_mode = false (power-on default), Port B ch 4 key-on via $28 is ignored.
        write_b(&mut chip, 0xB0, 0x07);
        write_b(&mut chip, 0xB4, 0xC0);
        write_b(&mut chip, 0x30, 0x01);
        write_b(&mut chip, 0x40, 0x00);
        write_b(&mut chip, 0x50, 0x1F);
        write_b(&mut chip, 0xA4, 0x22);
        write_b(&mut chip, 0xA0, 0x80);
        write_a(&mut chip, 0x28, 0x14);
        assert!(!chip.fm[3].ops[0].key_on);

        // Channel 3 CSM mode (`$27` bits 7..6 = 0b10) also enables 4-slot frequencies
        // (`$AD`/`$A9` for Op1) and triggers key-on when Timer A overflows.
        write_a(&mut chip, 0xB2, 0x07);
        write_a(&mut chip, 0xB6, 0xC0);
        write_a(&mut chip, 0x32, 0x01);
        write_a(&mut chip, 0x42, 0x00);
        write_a(&mut chip, 0x52, 0x1F);
        write_a(&mut chip, 0x82, 0x02); // Slow release so CSM note stays audible
        write_a(&mut chip, 0xAD, 0x22); // Op1 4-slot Block=4, Fnum high=2
        write_a(&mut chip, 0xA9, 0x80); // Op1 4-slot Fnum low=0x80
        write_a(&mut chip, 0x24, (960 >> 2) as u8);
        write_a(&mut chip, 0x25, (960 & 3) as u8);
        write_a(&mut chip, 0x27, 0x85); // CSM mode + Timer A load & enable

        let mut csm_peak = 0i16;
        for _ in 0..128 {
            csm_peak = csm_peak.max(chip.step_sample(&mut ram).0.abs());
        }
        assert!(csm_peak > 1000, "expected CSM auto key-on audio, got {csm_peak}");

        // Deferred CPU write via `write(port, val)` without RAM flushes into `ram` on step_sample.
        write_b(&mut chip, 0x01, 0xC0);
        write_b(&mut chip, 0x02, 0x02); // start = 2 << 2 = byte 8
        write_b(&mut chip, 0x03, 0x00);
        write_b(&mut chip, 0x04, 0x04);
        write_b(&mut chip, 0x05, 0x00);
        write_b(&mut chip, 0x00, 0x60); // REC=1, MEMDATA=1
        write_b(&mut chip, 0x08, 0xA5);
        write_b(&mut chip, 0x08, 0x5A);
        chip.step_sample(&mut ram);
        assert_eq!(ram[8], 0xA5);
        assert_eq!(ram[9], 0x5A);
    }

    #[test]
    fn adpcm_b_x8_rom_mode_uses_256_byte_address_units() {
        let mut chip = Ym2608::new();
        let mut rom = vec![0u8; 128 * 1024];
        // Place a non-zero ADPCM-B nibble stream at 0x18900..0x18A00 (start = 0x0189 << 8).
        for b in &mut rom[0x18900..0x18A00] {
            *b = 0x77;
        }
        // Control 2 = 0xC1: L+R pan, x8 ROM/RAM addressing (bit 0 = 1 -> 256-byte units).
        write_b(&mut chip, 0x01, 0xC1);
        write_b(&mut chip, 0x02, 0x89); // start = 0x0189 -> 0x18900
        write_b(&mut chip, 0x03, 0x01);
        write_b(&mut chip, 0x04, 0x89); // end = 0x0189 -> 0x189FF
        write_b(&mut chip, 0x05, 0x01);
        write_b(&mut chip, 0x0C, 0xFF);
        write_b(&mut chip, 0x0D, 0xFF);
        write_b(&mut chip, 0x09, 0xFF);
        write_b(&mut chip, 0x0A, 0xFF);
        write_b(&mut chip, 0x0B, 0xFF);
        write_b(&mut chip, 0x00, 0xA0); // START=1, MEMDATA=1

        let mut peak = 0i16;
        for _ in 0..64 {
            let (l, r) = chip.step_sample(&mut rom);
            assert_eq!(l, r);
            peak = peak.max(l.abs());
        }
        assert!(peak > 500, "expected audible x8 ROM ADPCM-B output at 0x18900, got {peak}");
    }
}
