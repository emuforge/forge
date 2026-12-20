//! Yamaha YM2151 (OPM) 8-channel, 4-operator stereo FM synthesizer.
//!
//! Combines:
//! - 8 channels of 4-operator FM synthesis (`fm.rs`) with stereo L/R panning;
//! - LFO with 4 waveforms (sawtooth, square, triangle, noise), AMD/PMD depth, and AMS/PMS;
//! - 17-bit LFSR noise generator replacing Channel 7 Operator 4 (`C2`) when enabled;
//! - Timer A (10-bit) and Timer B (8-bit) with IRQ status flags and CSM mode;
//! - External output pins `CT1` and `CT2` (`$1B` bits 6..7).
//!
//! Clocking: 1 native stereo sample every 64 master clocks (`phiM / 64`, e.g.
//! `3,579,545 / 64 = 55,930.39 Hz` on CPS-1 and standard NTSC arcade boards).
//!
//! Sources (facts only): Yamaha *YM2151 FM Operator Type-M (OPM) Application Manual*.

#![forbid(unsafe_code)]

pub mod fm;
mod state;

use std::fmt;
use std::sync::Arc;

use fm::{EnvState, FmChannel, FmTables, step_fm_channel};

/// Master input clocks per native stereo FM sample (`phiM / 64`).
pub const CLOCKS_PER_SAMPLE: u32 = 64;

/// Common arcade NTSC colorburst input clock in Hz (`3.579545 MHz`).
pub const DEFAULT_CLOCK_HZ: u32 = 3_579_545;

/// Native stereo sample rate in Hz at [`DEFAULT_CLOCK_HZ`] (`3,579,545 / 64`).
pub const DEFAULT_SAMPLE_RATE: f64 = DEFAULT_CLOCK_HZ as f64 / CLOCKS_PER_SAMPLE as f64;

/// Yamaha YM2151 (OPM) synthesizer state.
#[derive(Clone)]
pub struct Ym2151 {
    /// Latched register address (written with `A0 = 0`).
    pub addr: u8,
    /// Status register: bit 1 = Timer B flag, bit 0 = Timer A flag (bit 7 BUSY is 0).
    pub status: u8,
    /// Test register (`$01`); bit 1 resets/holds the LFO.
    pub test_reg: u8,
    /// Noise generator enable (`$0F` bit 7).
    pub noise_en: bool,
    /// Noise frequency (`$0F` bits 4..0, `0..=31`).
    pub noise_freq: u8,
    /// Noise divider counter.
    pub noise_cnt: u8,
    /// 17-bit noise LFSR (initialized to 1).
    pub noise_lfsr: u32,
    /// Timer A 10-bit reload value (`$10` high 8 bits, `$11` low 2 bits).
    pub timer_a_reload: u16,
    /// Timer A countdown in FM samples (`1..=1024`).
    pub timer_a_counter: u16,
    /// Timer B 8-bit reload value (`$12`).
    pub timer_b_reload: u8,
    /// Timer B countdown in 16-sample ticks (`1..=256`).
    pub timer_b_counter: u16,
    /// Timer B sub-sample prescaler (`0..16` FM samples).
    pub timer_b_sub: u8,
    /// Timer & CSM control register (`$14`).
    pub timer_ctrl: u8,
    /// True if CSM triggered a temporary key-on pulse on the previous sample.
    pub csm_active: bool,
    /// LFO frequency register (`$18`).
    pub lfo_freq: u8,
    /// LFO phase accumulator (wraps at `2^27`; top 8 bits give `lfo_step`).
    pub lfo_acc: u32,
    /// Current LFO step (`0..=255`).
    pub lfo_step: u8,
    /// LFO waveform select (`$1B` bits 1..0: 0=saw, 1=square, 2=triangle, 3=noise).
    pub lfo_wave: u8,
    /// 17-bit LFSR for LFO noise waveform.
    pub lfo_lfsr: u32,
    /// Amplitude Modulation Depth (`$19` with bit 7 = 0, 7 bits `0..=127`).
    pub amd: u8,
    /// Phase Modulation Depth (`$19` with bit 7 = 1, 7 bits `0..=127`).
    pub pmd: u8,
    /// External control pins `CT1` (bit 0) and `CT2` (bit 1) from `$1B` bits 6..7.
    pub ct: u8,
    /// Envelope generator prescaler (ticks every 3 FM samples).
    pub eg_prescale: u8,
    /// Global envelope generator tick counter.
    pub eg_clock: u32,
    /// Eight 4-operator FM channels.
    pub channels: [FmChannel; 8],
    /// Precomputed sine, exp, and octave-7 pitch lookup tables.
    tables: Arc<FmTables>,
    /// [`Self::set_free_prescaler`]: wiring, not state.
    free_prescaler: bool,
}

impl fmt::Debug for Ym2151 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ym2151")
            .field("addr", &self.addr)
            .field("status", &self.status)
            .field("timer_ctrl", &self.timer_ctrl)
            .field("lfo_freq", &self.lfo_freq)
            .field("noise_en", &self.noise_en)
            .field("ct", &self.ct)
            .finish_non_exhaustive()
    }
}

impl Default for Ym2151 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2151 {
    /// Creates a freshly reset Yamaha YM2151.
    #[must_use]
    pub fn new() -> Self {
        let mut ym = Self {
            addr: 0,
            status: 0,
            test_reg: 0,
            noise_en: false,
            noise_freq: 0,
            noise_cnt: 0,
            noise_lfsr: 1,
            timer_a_reload: 0,
            timer_a_counter: 0,
            timer_b_reload: 0,
            timer_b_counter: 0,
            timer_b_sub: 0,
            timer_ctrl: 0,
            csm_active: false,
            lfo_freq: 0,
            lfo_acc: 0,
            lfo_step: 0,
            lfo_wave: 0,
            lfo_lfsr: 1,
            amd: 0,
            pmd: 0,
            ct: 0,
            eg_prescale: 0,
            eg_clock: 0,
            channels: std::array::from_fn(|_| FmChannel::new()),
            tables: Arc::new(FmTables::build()),
            free_prescaler: false,
        };
        ym.recompute_all_phase_incs();
        ym
    }

    /// Whether Timer B's divider by 16 runs all the time, rather than from 0 at each load. With it, a
    /// program that loads the timer again in each of its interrupts keeps the programmed period:
    /// the time it takes to answer does not add up. MAME's chip does so. Off by default: boards
    /// made before it keep their timing.
    pub fn set_free_prescaler(&mut self, on: bool) {
        self.free_prescaler = on;
    }

    /// Resets all registers, timers, LFO, noise, and channel states to power-on defaults.
    pub fn reset(&mut self) {
        self.addr = 0;
        self.status = 0;
        self.test_reg = 0;
        self.noise_en = false;
        self.noise_freq = 0;
        self.noise_cnt = 0;
        self.noise_lfsr = 1;
        self.timer_a_reload = 0;
        self.timer_a_counter = 0;
        self.timer_b_reload = 0;
        self.timer_b_counter = 0;
        self.timer_b_sub = 0;
        self.timer_ctrl = 0;
        self.csm_active = false;
        self.lfo_freq = 0;
        self.lfo_acc = 0;
        self.lfo_step = 0;
        self.lfo_wave = 0;
        self.lfo_lfsr = 1;
        self.amd = 0;
        self.pmd = 0;
        self.ct = 0;
        self.eg_prescale = 0;
        self.eg_clock = 0;
        self.channels = std::array::from_fn(|_| FmChannel::new());
        self.recompute_all_phase_incs();
    }

    /// Returns `true` if Timer A or Timer B has raised `/IRQ`.
    #[must_use]
    #[inline(always)]
    pub const fn irq(&self) -> bool {
        (self.status & 0x03) != 0
    }

    /// Returns the YM2151 status byte (`bit 7 = BUSY (0)`, `bit 1 = Timer B`, `bit 0 = Timer A`).
    #[must_use]
    #[inline(always)]
    pub const fn read_status(&self) -> u8 {
        self.status & 0x03
    }

    /// Reads the 2-port CPU interface (`port & 1 == 1` returns status; `0` returns `0xFF`).
    #[must_use]
    pub const fn read_port(&self, port: u8) -> u8 {
        if port & 1 != 0 { self.read_status() } else { 0xFF }
    }

    /// Returns external pin `CT1` (`$1B` bit 6).
    #[must_use]
    #[inline(always)]
    pub const fn ct1(&self) -> bool {
        (self.ct & 0x01) != 0
    }

    /// Returns external pin `CT2` (`$1B` bit 7).
    #[must_use]
    #[inline(always)]
    pub const fn ct2(&self) -> bool {
        (self.ct & 0x02) != 0
    }

    /// Writes the register address latch (`A0 = 0`).
    pub fn write_address(&mut self, addr: u8) {
        self.addr = addr;
    }

    /// Writes data to the currently latched register address (`A0 = 1`).
    pub fn write_data(&mut self, val: u8) {
        self.write_reg(self.addr, val);
    }

    /// Writes the 2-port CPU interface (`port & 1 == 0` address, `port & 1 == 1` data).
    pub fn write_port(&mut self, port: u8, val: u8) {
        if port & 1 == 0 {
            self.write_address(val);
        } else {
            self.write_data(val);
        }
    }

    /// Directly writes register `reg` with `val` (convenience wrapper).
    pub fn write_reg(&mut self, reg: u8, val: u8) {
        match reg {
            0x01 => {
                self.test_reg = val;
                if val & 0x02 != 0 {
                    self.lfo_acc = 0;
                    self.lfo_step = 0;
                }
            }
            0x08 => {
                // Key On / Off: bits 2..0 = channel, bits 6..3 = C2, M2, C1, M1.
                let ch = &mut self.channels[usize::from(val & 7)];
                ch.ops[0].set_key((val & 0x08) != 0); // M1
                ch.ops[1].set_key((val & 0x10) != 0); // C1
                ch.ops[2].set_key((val & 0x20) != 0); // M2
                ch.ops[3].set_key((val & 0x40) != 0); // C2
            }
            0x0F => {
                self.noise_en = (val & 0x80) != 0;
                self.noise_freq = val & 0x1F;
            }
            0x10 => {
                self.timer_a_reload = (self.timer_a_reload & 0x003) | (u16::from(val) << 2);
            }
            0x11 => {
                self.timer_a_reload = (self.timer_a_reload & 0x3FC) | u16::from(val & 3);
            }
            0x12 => {
                self.timer_b_reload = val;
            }
            0x14 => {
                let prev = self.timer_ctrl;
                self.timer_ctrl = val;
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
                    if !self.free_prescaler {
                        self.timer_b_sub = 0;
                    }
                }
            }
            0x18 => {
                self.lfo_freq = val;
            }
            0x19 => {
                if val & 0x80 != 0 {
                    self.pmd = val & 0x7F;
                } else {
                    self.amd = val & 0x7F;
                }
            }
            0x1B => {
                self.ct = (val >> 6) & 3;
                self.lfo_wave = val & 3;
            }
            0x20..=0x27 => {
                let ch = &mut self.channels[usize::from(reg & 7)];
                ch.pan_r = (val & 0x80) != 0;
                ch.pan_l = (val & 0x40) != 0;
                ch.feedback = (val >> 3) & 7;
                ch.algo = val & 7;
            }
            0x28..=0x2F => {
                let ch_idx = usize::from(reg & 7);
                self.channels[ch_idx].kc = val & 0x7F;
                self.recompute_ch_phase_incs(ch_idx);
            }
            0x30..=0x37 => {
                let ch_idx = usize::from(reg & 7);
                self.channels[ch_idx].kf = (val >> 2) & 0x3F;
                self.recompute_ch_phase_incs(ch_idx);
            }
            0x38..=0x3F => {
                let ch = &mut self.channels[usize::from(reg & 7)];
                ch.pms = (val >> 4) & 7;
                ch.ams = val & 3;
            }
            0x40..=0xFF => {
                let ch_idx = usize::from(reg & 7);
                // Register bank order: +$00=M1(0), +$08=M2(2), +$10=C1(1), +$18=C2(3).
                let op_idx = match (reg >> 3) & 3 {
                    0 => 0,
                    1 => 2,
                    2 => 1,
                    3 => 3,
                    _ => unreachable!(),
                };
                let kc = self.channels[ch_idx].kc;
                let kf = self.channels[ch_idx].kf;
                let op = &mut self.channels[ch_idx].ops[op_idx];
                match reg & 0xE0 {
                    0x40 => {
                        op.dt1 = (val >> 4) & 7;
                        op.mul = val & 0x0F;
                        op.phase_inc =
                            self.tables.calc_phase_inc(kc, kf, op.dt1, op.dt2, op.mul, 0);
                    }
                    0x60 => op.tl = val & 0x7F,
                    0x80 => {
                        op.ks = (val >> 6) & 3;
                        op.ar = val & 0x1F;
                    }
                    0xA0 => {
                        op.ams_en = (val & 0x80) != 0;
                        op.d1r = val & 0x1F;
                    }
                    0xC0 => {
                        op.dt2 = (val >> 6) & 3;
                        op.d2r = val & 0x1F;
                        op.phase_inc =
                            self.tables.calc_phase_inc(kc, kf, op.dt1, op.dt2, op.mul, 0);
                    }
                    0xE0 => {
                        op.d1l = (val >> 4) & 0x0F;
                        op.rr = val & 0x0F;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn recompute_ch_phase_incs(&mut self, ch_idx: usize) {
        let ch = &mut self.channels[ch_idx];
        let kc = ch.kc;
        let kf = ch.kf;
        for op in &mut ch.ops {
            op.phase_inc = self.tables.calc_phase_inc(kc, kf, op.dt1, op.dt2, op.mul, 0);
        }
    }

    pub(crate) fn recompute_all_phase_incs(&mut self) {
        for ch_idx in 0..8 {
            self.recompute_ch_phase_incs(ch_idx);
        }
    }

    /// Advances the YM2151 by one native FM sample (64 master clocks), returning stereo
    /// `(left, right)` PCM samples in `i16`.
    pub fn step_sample(&mut self) -> (i16, i16) {
        // Release any previous-sample CSM pulse on operators that are not keyed on via $08.
        if self.csm_active {
            self.csm_active = false;
            for ch in &mut self.channels {
                for op in &mut ch.ops {
                    if !op.key_on && op.env_state != EnvState::Off {
                        op.env_state = EnvState::Release;
                    }
                }
            }
        }

        // 1. Timers (Timer A ticks every FM sample; Timer B ticks every 16 FM samples).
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
        if self.timer_ctrl & 0x02 != 0 || self.free_prescaler {
            self.timer_b_sub += 1;
            if self.timer_b_sub >= 16 {
                self.timer_b_sub = 0;
                if self.timer_ctrl & 0x02 == 0 {
                    // Stopped: only the prescaler runs.
                } else if self.timer_b_counter <= 1 {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    if self.timer_ctrl & 0x08 != 0 {
                        self.status |= 0x02;
                    }
                } else {
                    self.timer_b_counter -= 1;
                }
            }
        }

        // CSM mode: Timer A overflow triggers key-on across all channels.
        if timer_a_overflow && (self.timer_ctrl & 0x80 != 0) {
            self.csm_active = true;
            for ch in &mut self.channels {
                for op in &mut ch.ops {
                    if !op.key_on {
                        op.trigger_attack();
                    }
                }
            }
        }

        // 2. LFO (held at 0 while test register bit 1 is set).
        if self.test_reg & 0x02 != 0 {
            self.lfo_acc = 0;
            self.lfo_step = 0;
        } else {
            let inc = (16 + u32::from(self.lfo_freq & 0x0F)) << u32::from(self.lfo_freq >> 4);
            let prev_step = self.lfo_step;
            self.lfo_acc = (self.lfo_acc.wrapping_add(inc)) & 0x3FFF_FFFF;
            self.lfo_step = (self.lfo_acc >> 22) as u8;
            if self.lfo_step != prev_step {
                let bit = (self.lfo_lfsr ^ (self.lfo_lfsr >> 3)) & 1;
                self.lfo_lfsr = (self.lfo_lfsr >> 1) | (bit << 16);
            }
        }
        let (am_wave, pm_wave): (u8, i8) = match self.lfo_wave & 3 {
            0 => {
                // Sawtooth
                let am = self.lfo_step;
                let pm = if self.lfo_step < 128 {
                    self.lfo_step as i8
                } else {
                    (self.lfo_step as i16 - 256) as i8
                };
                (am, pm)
            }
            1 => {
                // Square
                if self.lfo_step < 128 { (0, 127) } else { (255, -128) }
            }
            2 => {
                // Triangle
                let am = if self.lfo_step < 128 {
                    self.lfo_step << 1
                } else {
                    (255 - self.lfo_step) << 1
                };
                let pm: i8 = match self.lfo_step {
                    0..=63 => (self.lfo_step << 1) as i8,
                    64..=191 => {
                        (127i16 - (i16::from(self.lfo_step - 64) << 1)).clamp(-128, 127) as i8
                    }
                    _ => (-128i16 + (i16::from(self.lfo_step - 192) << 1)) as i8,
                };
                (am, pm)
            }
            _ => {
                // Noise
                let n = (self.lfo_lfsr & 0xFF) as u8;
                (n, n as i8)
            }
        };
        let lfo_am = ((u32::from(am_wave) * u32::from(self.amd & 0x7F)) >> 7) as u16;

        // 3. Noise generator (clocked twice per 64-clock FM sample, i.e., every 32 master clocks).
        let noise_period = 32 - (self.noise_freq & 0x1F);
        for _ in 0..2 {
            self.noise_cnt = self.noise_cnt.wrapping_add(1);
            if self.noise_cnt >= noise_period {
                self.noise_cnt = 0;
                let bit = (self.noise_lfsr ^ (self.noise_lfsr >> 3)) & 1;
                self.noise_lfsr = (self.noise_lfsr >> 1) | (bit << 16);
            }
        }
        let noise_high = (self.noise_lfsr & 1) != 0;

        // 4. FM envelope prescaler (ticks every 3 FM samples).
        self.eg_prescale += 1;
        let tick_eg = if self.eg_prescale >= 3 {
            self.eg_prescale = 0;
            self.eg_clock = self.eg_clock.wrapping_add(1);
            true
        } else {
            false
        };

        // 5. Step all 8 channels and mix stereo output.
        let mut left: i32 = 0;
        let mut right: i32 = 0;
        let tables = &self.tables;
        for (i, ch) in self.channels.iter_mut().enumerate() {
            let noise_op4 = if i == 7 && self.noise_en { Some(noise_high) } else { None };
            let (fl, fr) = step_fm_channel(
                ch,
                self.eg_clock,
                tick_eg,
                lfo_am,
                pm_wave,
                self.pmd,
                noise_op4,
                tables,
            );
            left += fl >> 2;
            right += fr >> 2;
        }

        (left.clamp(-32768, 32767) as i16, right.clamp(-32768, 32767) as i16)
    }

    /// How many samples from now a timer can first raise the IRQ output, if no register is written:
    /// at least 1, and `u32::MAX` when no running timer may raise it. A board that runs its CPU
    /// ahead of the chip stops it there.
    #[must_use]
    pub fn samples_to_irq(&self) -> u32 {
        let mut n = u32::MAX;
        if self.timer_ctrl & 0x05 == 0x05 {
            n = u32::from(self.timer_a_counter).max(1);
        }
        if self.timer_ctrl & 0x0A == 0x0A {
            let turns = u32::from(self.timer_b_counter).max(1) - 1;
            n = n.min(turns * 16 + (16 - u32::from(self.timer_b_sub).min(15)));
        }
        n
    }

    /// Advances timers only (no FM synthesis) for muted/fast-forward stepping.
    pub fn step_timers_only(&mut self, samples: u32) {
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
            if self.timer_ctrl & 0x02 != 0 || self.free_prescaler {
                self.timer_b_sub += 1;
                if self.timer_b_sub >= 16 {
                    self.timer_b_sub = 0;
                    if self.timer_ctrl & 0x02 == 0 {
                        // Stopped: only the prescaler runs.
                    } else if self.timer_b_counter <= 1 {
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

    fn setup_simple_tone(ym: &mut Ym2151, ch: u8, rl_mask: u8) {
        // Algo 7 (all 4 ops carriers), M1/C1/M2 muted (TL=127), C2 loud (TL=0), AR=31, A4 (0x4A).
        ym.write_reg(0x20 + ch, rl_mask | 0x07);
        ym.write_reg(0x28 + ch, 0x4A); // A4 = 440 Hz
        ym.write_reg(0x30 + ch, 0x00);
        // C2 is bank +$18
        ym.write_reg(0x40 + 0x18 + ch, 0x01); // DT1=0, MUL=1
        ym.write_reg(0x60 + 0x18 + ch, 0x00); // TL=0
        ym.write_reg(0x80 + 0x18 + ch, 0x1F); // AR=31
        ym.write_reg(0xA0 + 0x18 + ch, 0x00); // D1R=0
        ym.write_reg(0xC0 + 0x18 + ch, 0x00); // D2R=0
        ym.write_reg(0xE0 + 0x18 + ch, 0x0F); // D1L=0, RR=15
        // Key on C2 (bit 6 = 0x40)
        ym.write_reg(0x08, 0x40 | ch);
    }

    #[test]
    fn register_write_and_status_read_via_ports() {
        let mut ym = Ym2151::new();
        assert_eq!(ym.read_status(), 0);
        assert_eq!(ym.read_port(1), 0);
        assert_eq!(ym.read_port(0), 0xFF);
        assert!(!ym.irq());

        // Write CT1/CT2 via 2-port interface ($1B).
        ym.write_port(0, 0x1B);
        ym.write_port(1, 0xC2);
        assert!(ym.ct1());
        assert!(ym.ct2());
        assert_eq!(ym.lfo_wave, 2);
    }

    #[test]
    fn timer_a_and_timer_b_overflow_set_irq_and_reset_flags() {
        let mut ym = Ym2151::new();
        // Timer A reload = 1020 -> overflows after 4 samples.
        ym.write_reg(0x10, 0xFF); // 1020 >> 2 = 255
        ym.write_reg(0x11, 0x00);
        // Load A (bit 0) + IRQ Enable A (bit 2).
        ym.write_reg(0x14, 0x05);
        assert!(!ym.irq());

        for _ in 0..3 {
            ym.step_sample();
        }
        assert!(!ym.irq());
        ym.step_sample();
        assert!(ym.irq());
        assert_eq!(ym.read_status(), 0x01);

        // Clear Timer A flag (bit 4).
        ym.write_reg(0x14, 0x15);
        assert!(!ym.irq());
        assert_eq!(ym.read_status(), 0x00);

        // Timer B reload = 254 -> 2 * 16 = 32 samples.
        ym.write_reg(0x12, 254);
        // Load B (bit 1) + IRQ Enable B (bit 3), stop A.
        ym.write_reg(0x14, 0x0A);
        for _ in 0..31 {
            ym.step_sample();
        }
        assert!(!ym.irq());
        ym.step_sample();
        assert!(ym.irq());
        assert_eq!(ym.read_status(), 0x02);

        // Clear Timer B flag (bit 5).
        ym.write_reg(0x14, 0x2A);
        assert!(!ym.irq());
    }

    #[test]
    fn a_free_prescaler_keeps_timer_b_s_period_when_each_interrupt_loads_it_again_late() {
        for (free, last) in [(true, 7 * 16 * 10), (false, 7 * 16 + 9 * (7 * 16 + 3))] {
            let mut ym = Ym2151::new();
            ym.set_free_prescaler(free);
            for (reg, val) in [(0x12, 249), (0x14, 0x0A)] {
                ym.write_reg(reg, val);
            }
            let (mut now, mut at) = (0, 0);
            for _ in 0..10 {
                while !ym.irq() {
                    if now % 2 == 0 {
                        ym.step_timers_only(1)
                    } else {
                        _ = ym.step_sample()
                    }
                    now += 1;
                }
                at = now;
                ym.write_reg(0x14, 0x20);
                ym.step_timers_only(3);
                now += 3;
                ym.write_reg(0x14, 0x0A);
            }
            assert_eq!(at, last, "free {free}");
        }
    }

    #[test]
    fn samples_to_irq_counts_down_to_the_sample_that_raises_it() {
        let mut ym = Ym2151::new();
        assert_eq!(ym.samples_to_irq(), u32::MAX);
        for (reg, val) in [(0x10, 0xF0), (0x11, 1), (0x12, 250), (0x14, 0x0F)] {
            ym.write_reg(reg, val);
        }
        for _ in 0..40 {
            let n = ym.samples_to_irq();
            for _ in 1..n {
                ym.step_sample();
                assert!(!ym.irq());
            }
            ym.step_sample();
            assert!(ym.irq());
            ym.write_reg(0x14, 0x3F);
            assert!(!ym.irq());
        }
    }

    #[test]
    fn key_on_produces_non_silent_bounded_audio_and_correct_pitch() {
        let mut ym = Ym2151::new();
        setup_simple_tone(&mut ym, 0, 0xC0); // Both L and R

        let mut peak = 0i32;
        let mut zero_crossings = 0u32;
        let mut prev = 0i16;
        // 55,930 samples ~ 1 second; run 5,593 samples (~0.1 s -> ~44 cycles -> ~88 crossings).
        for _ in 0..5593 {
            let (l, r) = ym.step_sample();
            assert_eq!(l, r);
            peak = peak.max(i32::from(l).abs());
            if (prev < 0 && l >= 0) || (prev >= 0 && l < 0) {
                zero_crossings += 1;
            }
            prev = l;
        }
        assert!(peak > 1500 && peak <= 32767, "unexpected peak {peak}");
        // 440 Hz * 0.1 s = 44 full waves = ~88 zero crossings.
        assert!(
            (84..=92).contains(&zero_crossings),
            "expected ~88 crossings for A440 in 0.1s, got {zero_crossings}"
        );
    }

    #[test]
    fn stereo_panning_routes_left_and_right_independently() {
        // Left only: bit 6 = 0x40.
        let mut ym_l = Ym2151::new();
        setup_simple_tone(&mut ym_l, 2, 0x40);
        let mut peak_l = 0i32;
        let mut peak_r = 0i32;
        for _ in 0..200 {
            let (l, r) = ym_l.step_sample();
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l > 1000 && peak_r == 0, "left-only pan failed: L={peak_l}, R={peak_r}");

        // Right only: bit 7 = 0x80.
        let mut ym_r = Ym2151::new();
        setup_simple_tone(&mut ym_r, 2, 0x80);
        peak_l = 0;
        peak_r = 0;
        for _ in 0..200 {
            let (l, r) = ym_r.step_sample();
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l == 0 && peak_r > 1000, "right-only pan failed: L={peak_l}, R={peak_r}");
    }

    #[test]
    fn lfo_am_and_pm_modulate_channel_output() {
        let mut base = Ym2151::new();
        setup_simple_tone(&mut base, 0, 0xC0);

        let mut modded = Ym2151::new();
        setup_simple_tone(&mut modded, 0, 0xC0);
        // Fast LFO (0xF0), triangle wave, high AMD and PMD, AMS=3, PMS=6, AMS-EN on C2.
        modded.write_reg(0x18, 0xF0);
        modded.write_reg(0x19, 0x7F); // AMD = 127
        modded.write_reg(0x19, 0xFF); // PMD = 127
        modded.write_reg(0x1B, 0x02); // Triangle
        modded.write_reg(0x38, 0x63); // PMS = 6, AMS = 3
        modded.write_reg(0xA0 + 0x18, 0x80); // AMS-EN on ch0 C2

        let mut diff_count = 0u32;
        for _ in 0..2000 {
            let (bl, _) = base.step_sample();
            let (ml, _) = modded.step_sample();
            if bl != ml {
                diff_count += 1;
            }
        }
        assert!(diff_count > 500, "LFO did not modulate output: diff_count={diff_count}");
    }

    #[test]
    fn channel_7_op4_noise_replaces_sine_with_lfsr_noise() {
        let mut sine_ch7 = Ym2151::new();
        setup_simple_tone(&mut sine_ch7, 7, 0xC0);

        let mut noise_ch7 = Ym2151::new();
        setup_simple_tone(&mut noise_ch7, 7, 0xC0);
        noise_ch7.write_reg(0x0F, 0x9F); // NE=1, NFRQ=31 (fastest)

        let mut diffs = 0u32;
        let mut pos_seen = false;
        let mut neg_seen = false;
        for _ in 0..500 {
            let (sl, _) = sine_ch7.step_sample();
            let (nl, _) = noise_ch7.step_sample();
            if sl != nl {
                diffs += 1;
            }
            if nl > 0 {
                pos_seen = true;
            }
            if nl < 0 {
                neg_seen = true;
            }
        }
        assert!(diffs > 200, "noise output matched sine output");
        assert!(pos_seen && neg_seen, "noise should swing both positive and negative");
        // Verify linear noise peak is ~1/4 of full sine amplitude (2046 >> 2 = 511).
        let mut max_noise = 0i32;
        for _ in 0..200 {
            let (nl, _) = noise_ch7.step_sample();
            max_noise = max_noise.max(i32::from(nl).abs());
        }
        assert!(
            (400..=600).contains(&max_noise),
            "expected linear OPM noise peak ~511, got {max_noise}"
        );
    }

    #[test]
    fn lfo_max_frequency_matches_opm_spec() {
        // At 3.579545 MHz (55,930.39 Hz FM rate), LFRQ=0xFF yields ~52.91 Hz LFO cycle.
        let mut ym = Ym2151::new();
        ym.write_reg(0x18, 0xFF);
        let mut wraps = 0u32;
        let mut prev = 0u8;
        for _ in 0..55930 {
            ym.step_sample();
            if ym.lfo_step < prev {
                wraps += 1;
            }
            prev = ym.lfo_step;
        }
        assert!((51..=55).contains(&wraps), "expected ~53 LFO wraps/sec at LFRQ=0xFF, got {wraps}");
    }

    #[test]
    fn state_save_load_is_bit_exact_deterministic() {
        let mut ym = Ym2151::new();
        setup_simple_tone(&mut ym, 0, 0xC0);
        setup_simple_tone(&mut ym, 7, 0x80);
        ym.write_reg(0x0F, 0x90);
        ym.write_reg(0x10, 0xF0);
        ym.write_reg(0x14, 0x05);
        ym.write_reg(0x18, 0xD4);
        ym.write_reg(0x19, 0x55);
        ym.write_reg(0x19, 0xAA);
        ym.write_reg(0x38, 0x42);
        ym.write_reg(0xA0 + 0x18, 0x80);

        for _ in 0..300 {
            ym.step_sample();
        }

        let mut io = StateIo::save();
        ym.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ym2151::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());

        for i in 0..500 {
            assert_eq!(ym.step_sample(), restored.step_sample(), "diverged at sample {i}");
            assert_eq!(ym.read_status(), restored.read_status());
        }
    }

    #[test]
    fn all_eight_algorithms_and_dt2_produce_bounded_audio() {
        for algo in 0..8u8 {
            let mut ym = Ym2151::new();
            ym.write_reg(0x20, 0xC0 | (5 << 3) | algo); // L+R, feedback=5, algo
            ym.write_reg(0x28, 0x4A); // A4
            for slot in 0..4u8 {
                let bank = slot * 8;
                ym.write_reg(0x40 + bank, 0x01); // MUL=1
                ym.write_reg(0x60 + bank, 0x08); // TL=8
                ym.write_reg(0x80 + bank, 0x1F); // AR=31
                ym.write_reg(0xC0 + bank, (slot & 3) << 6); // exercise DT2 0..3
                ym.write_reg(0xE0 + bank, 0x0F);
            }
            ym.write_reg(0x08, 0x78); // key on all 4 ops on ch 0
            let mut peak = 0i32;
            for _ in 0..300 {
                let (l, r) = ym.step_sample();
                assert_eq!(l, r);
                peak = peak.max(i32::from(l).abs());
            }
            assert!(peak > 500 && peak <= 32767, "algo {algo} unexpected peak {peak}");
        }
    }

    #[test]
    fn csm_mode_triggers_audio_on_timer_a_overflow() {
        let mut ym = Ym2151::new();
        ym.write_reg(0x20, 0xC7); // ch0 L+R, algo 7
        ym.write_reg(0x28, 0x4A);
        ym.write_reg(0x40 + 0x18, 0x01);
        ym.write_reg(0x60 + 0x18, 0x00);
        ym.write_reg(0x80 + 0x18, 0x1F);
        ym.write_reg(0xE0 + 0x18, 0x02); // slow release so pulse is clearly audible
        // Timer A reload = 980 -> 44 samples (~1/3 of an A440 cycle), enable CSM + Load A.
        ym.write_reg(0x10, (980 >> 2) as u8);
        ym.write_reg(0x11, (980 & 3) as u8);
        ym.write_reg(0x14, 0x81);

        let mut peak = 0i32;
        for _ in 0..120 {
            let (l, _) = ym.step_sample();
            peak = peak.max(i32::from(l).abs());
        }
        assert!(peak > 1000, "CSM mode did not trigger sound: peak={peak}");
    }

    #[test]
    fn new_and_reset_save_load_state_bytes_stay_bit_exact_on_untouched_channels() {
        let save_bytes = |ym: &mut Ym2151| {
            let mut io = StateIo::save();
            ym.state(&mut io);
            io.into_bytes()
        };

        for do_reset in [false, true] {
            let mut continuous = Ym2151::new();
            if do_reset {
                setup_simple_tone(&mut continuous, 0, 0xC0);
                continuous.step_sample();
                continuous.reset();
            }
            // Touch only channel 0, leaving channels 1..=7 at power-on kc=0/kf=0.
            setup_simple_tone(&mut continuous, 0, 0xC0);
            for _ in 0..32 {
                continuous.step_sample();
            }

            let snap = save_bytes(&mut continuous);
            let mut reloaded = Ym2151::new();
            let mut load = StateIo::load(snap);
            reloaded.state(&mut load);
            assert!(load.failed().is_none());

            for i in 0..64 {
                assert_eq!(
                    continuous.step_sample(),
                    reloaded.step_sample(),
                    "sample {i} diverged (reset={do_reset})"
                );
            }
            assert_eq!(
                save_bytes(&mut continuous),
                save_bytes(&mut reloaded),
                "serialized state diverged on untouched channels (reset={do_reset})"
            );
        }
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
    fn ym2151_pitch_and_high_rate_eg_match_datasheet() {
        // KC = 0x4A (A4 = 440.0 Hz) and KC = 0x3E (C4 = 261.63 Hz) at 3,579,545 / 64 Hz.
        for &(kc, expected_hz) in &[(0x4Au8, 440.0f64), (0x3E, 261.6256), (0x5A, 880.0)] {
            let mut ym = Ym2151::new();
            setup_simple_tone(&mut ym, 0, 0xC0);
            ym.write_reg(0x28, kc);
            let samples: Vec<i16> = (0..4096).map(|_| ym.step_sample().0).collect();
            let measured = measure_zero_crossing_hz(&samples[64..], DEFAULT_SAMPLE_RATE);
            assert!(
                (measured - expected_hz).abs() / expected_hz < 0.005,
                "YM2151 KC=0x{kc:02X}: measured {measured:.2} Hz, expected {expected_hz:.2} Hz"
            );
        }

        // High-rate EG decay: D1R=24 (eff_rate=48 -> 3072 samples) through D1R=30 (384 samples).
        for &(d1r, expected_samples) in &[(24u8, 3072u32), (26, 1536), (28, 768), (30, 384)] {
            let mut ym = Ym2151::new();
            ym.write_reg(0x20, 0xC7);
            ym.write_reg(0x28, 0x00); // KC=0 (ksr=0)
            ym.write_reg(0x40 + 0x18, 0x01);
            ym.write_reg(0x60 + 0x18, 0x00);
            ym.write_reg(0x80 + 0x18, 0x1F); // AR=31 (instant)
            ym.write_reg(0xA0 + 0x18, d1r);
            ym.write_reg(0xE0 + 0x18, 0xF0); // D1L=15 (992), RR=0
            ym.write_reg(0x08, 0x40); // key on C2 ch 0

            let mut n = 0u32;
            while ym.channels[0].ops[3].env_level < 992 && n < 20_000 {
                ym.step_sample();
                n += 1;
            }
            assert!(
                ym.channels[0].ops[3].env_level >= 992,
                "YM2151 D1R={d1r} stuck at env={}",
                ym.channels[0].ops[3].env_level
            );
            let rel =
                (f64::from(n) - f64::from(expected_samples)).abs() / f64::from(expected_samples);
            assert!(rel < 0.05, "YM2151 D1R={d1r}: took {n} samples, expected ~{expected_samples}");
        }
    }
}
