//! Yamaha YM2203 (OPN) 3-channel FM + 3-channel SSG audio synthesizer.
//!
//! Combines:
//! - 3-channel, 4-operator FM synthesis (`fm.rs`) with Channel 3 3-slot mode and CSM mode;
//! - 3-channel SSG via `forge-ym2149` (`Ym2149`) with direction-gated I/O ports A and B;
//! - Timer A (10-bit) and Timer B (8-bit) with IRQ status flags (`$24..$27`);
//! - Master clock prescaler control registers (`$2D`, `$2E`, `$2F`).
//!
//! Sources (facts only): Yamaha *YM2203 FM Operator Type-N (OPN) Application Manual*.

#![forbid(unsafe_code)]

pub mod fm;
mod state;

use std::fmt;
use std::sync::Arc;

use fm::{EnvState, FmChannel, FmTables, step_fm_channel};
use forge_ym2149::Ym2149;

/// Internal master clock prescaler mode configured via registers `$2D`, `$2E`, and `$2F`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Prescaler {
    /// Reset / `$2D`: FM divided by 6 (`72` master clocks/FM sample), SSG divided by 4.
    Div6 = 0,
    /// `$2E`: FM divided by 3 (`36` master clocks/FM sample), SSG divided by 2.
    Div3 = 1,
    /// `$2F`: FM divided by 2 (`24` master clocks/FM sample), SSG divided by 1.
    Div2 = 2,
}

impl Prescaler {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Div6),
            1 => Some(Self::Div3),
            2 => Some(Self::Div2),
            _ => None,
        }
    }

    /// Returns the FM prescaler divisor (`6`, `3`, or `2`).
    #[must_use]
    pub const fn fm_divider(self) -> u8 {
        match self {
            Self::Div6 => 6,
            Self::Div3 => 3,
            Self::Div2 => 2,
        }
    }

    /// Returns the SSG prescaler divisor (`4`, `2`, or `1`).
    #[must_use]
    pub const fn ssg_divider(self) -> u8 {
        match self {
            Self::Div6 => 4,
            Self::Div3 => 2,
            Self::Div2 => 1,
        }
    }

    /// Returns master input clocks per native FM sample (`12 * fm_divider`: `72`, `36`, or `24`).
    #[must_use]
    pub const fn clocks_per_sample(self) -> u32 {
        match self {
            Self::Div6 => 72,
            Self::Div3 => 36,
            Self::Div2 => 24,
        }
    }

    /// Returns `Ym2149` input clocks per native FM sample.
    ///
    /// An SSG tone is `fM / (8 * ssg_divider * TP)`, `fM / (32 * TP)` after a reset: a PC-8801 plays
    /// the same programs on a YM2203 at 3.9936 MHz and on a YM2608 at 7.9872 MHz, `124800 / TP` Hz. `Ym2149` (`Chip::Ym2149`, SEL low)
    /// takes 32 input clocks for `TP` = 1.
    #[must_use]
    pub const fn ssg_clocks_per_sample(self) -> u32 {
        match self {
            Self::Div6 | Self::Div3 => 72,
            Self::Div2 => 96,
        }
    }
}

/// Yamaha YM2203 (OPN) synthesizer state.
#[derive(Clone)]
pub struct Ym2203 {
    /// Integrated 3-channel SSG (`forge-ym2149`).
    pub ssg: Ym2149,
    /// Latched register address (written with `A0 = 0`).
    pub addr: u8,
    /// Status byte: bit 1 = Timer B overflow, bit 0 = Timer A overflow (bit 7 BUSY = 0).
    pub status: u8,
    /// External input pin levels for SSG Port A (`$0E`, pulled high = `0xFF`).
    pub port_a_in: u8,
    /// External input pin levels for SSG Port B (`$0F`, pulled high = `0xFF`).
    pub port_b_in: u8,
    /// Active master clock prescaler mode (`$2D`, `$2E`, `$2F`).
    pub prescaler: Prescaler,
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
    /// Timer & Channel 3 mode control register (`$27`).
    pub timer_ctrl: u8,
    /// True if CSM triggered a temporary key-on pulse on Channel 3 on the previous sample.
    pub csm_active: bool,
    /// Channel 3 (index 2) 3-slot mode per-operator F-Numbers for `[Op1, Op2, Op3]`.
    pub ch2_slot_fnums: [u16; 3],
    /// Channel 3 (index 2) 3-slot mode per-operator Blocks for `[Op1, Op2, Op3]`.
    pub ch2_slot_blocks: [u8; 3],
    /// Channel 3 (index 2) 3-slot mode high-byte latches (`$AD -> Op1, $AE -> Op2, $AC -> Op3`).
    pub ch2_slot_latches: [u8; 3],
    /// Envelope generator prescaler (ticks every 3 FM samples).
    pub eg_prescale: u8,
    /// Global envelope generator tick counter.
    pub eg_clock: u32,
    /// Three 4-operator FM channels.
    pub fm: [FmChannel; 3],
    /// Precomputed FM log-sine and exponential lookup tables.
    fm_tables: Arc<FmTables>,
}

impl fmt::Debug for Ym2203 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ym2203")
            .field("addr", &self.addr)
            .field("status", &self.status)
            .field("prescaler", &self.prescaler)
            .field("timer_ctrl", &self.timer_ctrl)
            .finish_non_exhaustive()
    }
}

impl Default for Ym2203 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ym2203 {
    /// Creates a freshly reset Yamaha YM2203 (default `1/6` FM and `1/4` SSG prescaler).
    #[must_use]
    pub fn new() -> Self {
        Self {
            ssg: Ym2149::new(),
            addr: 0,
            status: 0,
            port_a_in: 0xFF,
            port_b_in: 0xFF,
            prescaler: Prescaler::Div6,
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
            eg_prescale: 0,
            eg_clock: 0,
            fm: std::array::from_fn(|_| FmChannel::new()),
            fm_tables: Arc::new(FmTables::build()),
        }
    }

    /// Resets all registers, SSG, timers, prescaler, and FM channels to power-on defaults.
    pub fn reset(&mut self) {
        self.ssg = Ym2149::new();
        self.ssg.set_port_a(self.port_a_in);
        self.ssg.set_port_b(self.port_b_in);
        self.addr = 0;
        self.status = 0;
        self.prescaler = Prescaler::Div6;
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
        self.eg_prescale = 0;
        self.eg_clock = 0;
        self.fm = std::array::from_fn(|_| FmChannel::new());
    }

    /// Returns `true` if Timer A or Timer B has asserted `/IRQ`.
    #[must_use]
    #[inline(always)]
    pub const fn irq(&self) -> bool {
        (self.status & 0x03) != 0
    }

    /// Returns the active [`Prescaler`] setting.
    #[must_use]
    #[inline(always)]
    pub const fn prescaler(&self) -> Prescaler {
        self.prescaler
    }

    /// Returns master clocks per native FM sample (`72`, `36`, or `24`).
    #[must_use]
    #[inline(always)]
    pub const fn clocks_per_sample(&self) -> u32 {
        self.prescaler.clocks_per_sample()
    }

    /// Sets external input pin levels for SSG I/O Port A (`$0E`).
    pub fn set_port_a(&mut self, value: u8) {
        self.port_a_in = value;
        self.ssg.set_port_a(value);
    }

    /// Sets external input pin levels for SSG I/O Port B (`$0F`).
    pub fn set_port_b(&mut self, value: u8) {
        self.port_b_in = value;
        self.ssg.set_port_b(value);
    }

    /// Returns the latched output value written to SSG Port A (`$0E`).
    #[must_use]
    pub fn port_a_out(&self) -> u8 {
        self.ssg.port_a_out()
    }

    /// Returns the latched output value written to SSG Port B (`$0F`).
    #[must_use]
    pub fn port_b_out(&self) -> u8 {
        self.ssg.port_b_out()
    }

    /// Reads the YM2203 status register (`A0 = 0`): bit 1 = Timer B, bit 0 = Timer A.
    #[must_use]
    #[inline(always)]
    pub const fn read_status(&self) -> u8 {
        self.status & 0x03
    }

    /// Reads the data port (`A0 = 1`): SSG registers `$00..$0F` (with direction-gated I/O ports
    /// `$0E` and `$0F`), or `0xFF` for non-readable FM registers.
    #[must_use]
    pub fn read_data(&self) -> u8 {
        match self.addr {
            0x00..=0x0D => self.ssg.read(self.addr),
            0x0E => {
                if self.ssg.read(0x07) & 0x40 != 0 {
                    self.ssg.port_a_out() & self.port_a_in
                } else {
                    self.port_a_in
                }
            }
            0x0F => {
                if self.ssg.read(0x07) & 0x80 != 0 {
                    self.ssg.port_b_out() & self.port_b_in
                } else {
                    self.port_b_in
                }
            }
            _ => 0xFF,
        }
    }

    /// Reads the 2-port CPU interface (`port & 1 == 0` status, `port & 1 == 1` data).
    #[must_use]
    pub fn read_port(&self, port: u8) -> u8 {
        if port & 1 == 0 { self.read_status() } else { self.read_data() }
    }

    /// Writes the register address latch (`A0 = 0`).
    ///
    /// On YM2203 hardware, prescaler registers `$2D`, `$2E`, and `$2F` take effect when
    /// addressed or written with dummy data; we apply them on both address selection and data
    /// write so both driver patterns work identically.
    pub fn write_address(&mut self, addr: u8) {
        self.addr = addr;
        match addr {
            0x2D => self.prescaler = Prescaler::Div6,
            0x2E => self.prescaler = Prescaler::Div3,
            0x2F => self.prescaler = Prescaler::Div2,
            _ => {}
        }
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
            0x00..=0x0F => self.ssg.write(reg, val),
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
                let ch_idx = usize::from(val & 3);
                if ch_idx < 3 {
                    let ch = &mut self.fm[ch_idx];
                    ch.ops[0].set_key((val & 0x10) != 0);
                    ch.ops[1].set_key((val & 0x20) != 0);
                    ch.ops[2].set_key((val & 0x40) != 0);
                    ch.ops[3].set_key((val & 0x80) != 0);
                }
            }
            0x2D => self.prescaler = Prescaler::Div6,
            0x2E => self.prescaler = Prescaler::Div3,
            0x2F => self.prescaler = Prescaler::Div2,
            0x30..=0xB2 => self.write_fm_reg(reg, val),
            _ => {}
        }
    }

    fn write_fm_reg(&mut self, reg: u8, val: u8) {
        // Channel 3 (index 2) 3-slot mode frequency registers:
        // $A9/$AD -> Op1 (idx 0), $AA/$AE -> Op2 (idx 1), $A8/$AC -> Op3 (idx 2).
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

        let ch_idx = usize::from(reg & 3);
        if ch_idx >= 3 {
            return;
        }
        let ch2_3slot = ch_idx == 2 && (self.timer_ctrl & 0xC0) != 0;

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
                0x60 => op.dr = val & 0x1F,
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
                _ => {}
            }
        }
    }

    pub(crate) fn recompute_fm_ch_phase_incs(&mut self, ch_idx: usize) {
        let ch2_3slot = ch_idx == 2 && (self.timer_ctrl & 0xC0) != 0;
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

    pub(crate) fn recompute_all_phase_incs(&mut self) {
        for ch_idx in 0..3 {
            self.recompute_fm_ch_phase_incs(ch_idx);
        }
    }

    /// Advances the YM2203 by one native FM sample (`72`, `36`, or `24` master clocks depending on
    /// [`Prescaler`]) and returns separate `(fm, ssg)` mono `i16` samples.
    pub fn step_sample_parts(&mut self) -> (i16, i16) {
        // Release previous-sample CSM pulse on Channel 3 if not keyed on via $28.
        if self.csm_active {
            self.csm_active = false;
            for op in &mut self.fm[2].ops {
                if !op.key_on && op.env_state != EnvState::Off {
                    op.env_state = EnvState::Release;
                }
            }
        }

        // 1. Timers (Timer A ticks every FM sample; Timer B every 16 FM samples).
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

        // 2. FM channels (EG ticks every 3 FM samples).
        self.eg_prescale += 1;
        let tick_eg = if self.eg_prescale >= 3 {
            self.eg_prescale = 0;
            self.eg_clock = self.eg_clock.wrapping_add(1);
            true
        } else {
            false
        };

        let mut fm_mix: i32 = 0;
        let ch2_3slot = (self.timer_ctrl & 0xC0) != 0;
        let tables = &self.fm_tables;
        for (i, ch) in self.fm.iter_mut().enumerate() {
            let slot_freqs = if i == 2 && ch2_3slot {
                Some((self.ch2_slot_fnums, self.ch2_slot_blocks))
            } else {
                None
            };
            fm_mix += step_fm_channel(ch, slot_freqs, self.eg_clock, tick_eg, tables) >> 1;
        }
        let fm_sample = fm_mix.clamp(-32768, 32767) as i16;

        // 3. SSG (`forge-ym2149` clocked according to active prescaler).
        self.ssg.clock_many(self.prescaler.ssg_clocks_per_sample());
        let ssg_sample = ((self.ssg.output() * 3500.0) as i32).clamp(-32768, 32767) as i16;

        (fm_sample, ssg_sample)
    }

    /// Advances the YM2203 by one native FM sample and returns the mixed mono `i16` sample.
    pub fn step_sample(&mut self) -> i16 {
        let (fm, ssg) = self.step_sample_parts();
        (i32::from(fm) + i32::from(ssg)).clamp(-32768, 32767) as i16
    }

    /// Advances the YM2203 by one native FM sample and returns its FM and SSG halves at the gains a board
    /// mixes them with (`256` = unity). The two leave the chip at separate pins, so there is no
    /// balance that all boards share.
    pub fn step_sample_mixed(&mut self, fm_q8: i32, ssg_q8: i32) -> i32 {
        let (fm, ssg) = self.step_sample_parts();
        (i32::from(fm) * fm_q8 + i32::from(ssg) * ssg_q8) >> 8
    }

    /// Advances the YM2203 by one native FM sample and returns dual-mono `(sample, sample)`.
    pub fn step_sample_stereo(&mut self) -> (i16, i16) {
        let s = self.step_sample();
        (s, s)
    }

    /// Advances timers only (no FM/SSG synthesis) for muted/fast-forward stepping.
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

    fn setup_fm_channel(ym: &mut Ym2203, ch: u8, block: u8, fnum: u16) {
        ym.write_reg(0x30 + ch, 0x01); // Op1 DT=0, MUL=1
        ym.write_reg(0x40 + ch, 0x00); // Op1 TL=0
        ym.write_reg(0x50 + ch, 0x1F); // Op1 AR=31
        ym.write_reg(0xB0 + ch, 0x07); // Algo 7 (all carriers)
        ym.write_reg(0xA4 + ch, ((block & 7) << 3) | ((fnum >> 8) as u8 & 7));
        ym.write_reg(0xA0 + ch, (fnum & 0xFF) as u8);
        ym.write_reg(0x28, 0x10 | ch); // Key on Op1 of channel
    }

    #[test]
    fn fm_three_channels_synthesize_bounded_audio() {
        for ch in 0..3u8 {
            let mut ym = Ym2203::new();
            setup_fm_channel(&mut ym, ch, 4, 0x269);
            let mut peak = 0i32;
            for _ in 0..300 {
                let (fm, ssg) = ym.step_sample_parts();
                assert_eq!(ssg, 0);
                peak = peak.max(i32::from(fm).abs());
            }
            assert!(peak > 1000 && peak <= 32767, "ch {ch} FM peak out of range: {peak}");
        }
    }

    #[test]
    fn ssg_integration_and_io_ports_work_via_ports() {
        let mut ym = Ym2203::new();
        // Configure SSG channel A tone period = 2, mixer = tone A on (bit 0 = 0), vol = 15.
        for &(r, v) in &[(0x00, 0x02), (0x01, 0x00), (0x07, 0x3E), (0x08, 0x0F)] {
            ym.write_port(0, r);
            ym.write_port(1, v);
        }
        // Read back SSG register $00.
        ym.write_port(0, 0x00);
        assert_eq!(ym.read_port(1), 0x02);

        // Verify SSG generates non-zero toggling tone output while FM is silent.
        let mut seen_high = false;
        let mut seen_low = false;
        for _ in 0..64 {
            let (fm, ssg) = ym.step_sample_parts();
            assert_eq!(fm, 0);
            if ssg > 1000 {
                seen_high = true;
            }
            if ssg == 0 {
                seen_low = true;
            }
        }
        assert!(seen_high && seen_low, "SSG tone should toggle between 0 and high");

        // Verify direction-gated I/O Port A ($0E) and Port B ($0F).
        ym.set_port_a(0x5A);
        ym.set_port_b(0xA5);
        ym.write_port(0, 0x0E);
        assert_eq!(ym.read_port(1), 0x5A);
        ym.write_port(0, 0x0F);
        assert_eq!(ym.read_port(1), 0xA5);
        // Switch Port A to output (mixer bit 6 = 1) and write latch 0xF0 -> wired-AND = 0x50.
        ym.write_reg(0x07, 0x7E);
        ym.write_reg(0x0E, 0xF0);
        ym.write_port(0, 0x0E);
        assert_eq!(ym.read_port(1), 0x50);
    }

    #[test]
    fn an_ssg_tone_is_the_master_clock_over_32_times_its_period() {
        for (select, divider) in [(0x2D, 32), (0x2E, 16), (0x2F, 8)] {
            let mut ym = Ym2203::new();
            ym.write_address(select);
            for (r, v) in [(0x00, 100), (0x01, 0x00), (0x07, 0x3E), (0x08, 0x0F)] {
                ym.write_reg(r, v);
            }
            // 1000 periods, counted by their rising edges.
            let samples = 1000 * 100 * divider / ym.clocks_per_sample();
            let (mut before, mut edges) = (0, 0u32);
            for _ in 0..samples {
                let (_, ssg) = ym.step_sample_parts();
                edges += u32::from(before == 0 && ssg > 0);
                before = ssg;
            }
            assert!(edges.abs_diff(1000) <= 1, "{select:02X}: {edges}");
        }
    }

    #[test]
    fn timer_a_and_timer_b_overflow_fire_irq_and_reset() {
        let mut ym = Ym2203::new();
        // Timer A reload = 1020 -> 4 samples.
        ym.write_reg(0x24, 0xFF);
        ym.write_reg(0x25, 0x00);
        ym.write_reg(0x27, 0x05); // Load A + IRQ enable A
        assert!(!ym.irq());

        for _ in 0..3 {
            ym.step_sample();
        }
        assert!(!ym.irq());
        ym.step_sample();
        assert!(ym.irq());
        assert_eq!(ym.read_port(0), 0x01);

        // Reset Timer A flag (bit 4) and start Timer B reload = 255 -> 16 samples.
        ym.write_reg(0x26, 255);
        ym.write_reg(0x27, 0x1A); // Reset A, Load B, IRQ enable B
        assert!(!ym.irq());

        for _ in 0..15 {
            ym.step_sample();
        }
        assert!(!ym.irq());
        ym.step_sample();
        assert!(ym.irq());
        assert_eq!(ym.read_status(), 0x02);

        // Clear Timer B flag (bit 5).
        ym.write_reg(0x27, 0x20);
        assert!(!ym.irq());
    }

    #[test]
    fn prescaler_registers_2d_2e_2f_update_dividers_and_ssg_rate() {
        let mut ym = Ym2203::new();
        assert_eq!(ym.prescaler(), Prescaler::Div6);
        assert_eq!(ym.clocks_per_sample(), 72);
        assert_eq!(ym.prescaler().fm_divider(), 6);
        assert_eq!(ym.prescaler().ssg_divider(), 4);
        assert_eq!(ym.prescaler().ssg_clocks_per_sample(), 72);

        // Write $2E -> 1/3 FM, 1/2 SSG (36 clocks/sample).
        ym.write_port(0, 0x2E);
        assert_eq!(ym.prescaler(), Prescaler::Div3);
        assert_eq!(ym.clocks_per_sample(), 36);
        assert_eq!(ym.prescaler().fm_divider(), 3);
        assert_eq!(ym.prescaler().ssg_divider(), 2);
        assert_eq!(ym.prescaler().ssg_clocks_per_sample(), 72);

        // Write $2F -> 1/2 FM, 1/1 SSG (24 clocks/sample, 48 SSG clocks/sample).
        ym.write_port(0, 0x2F);
        assert_eq!(ym.prescaler(), Prescaler::Div2);
        assert_eq!(ym.clocks_per_sample(), 24);
        assert_eq!(ym.prescaler().fm_divider(), 2);
        assert_eq!(ym.prescaler().ssg_divider(), 1);
        assert_eq!(ym.prescaler().ssg_clocks_per_sample(), 96);

        // Write $2D -> back to 1/6 FM, 1/4 SSG (72 clocks/sample).
        ym.write_reg(0x2D, 0x00);
        assert_eq!(ym.prescaler(), Prescaler::Div6);
        assert_eq!(ym.clocks_per_sample(), 72);

        // Verify SSG runs faster per FM sample in Div2 (96 SSG clocks/sample) than Div6 (72).
        let count_flips = |reg: u8| -> u32 {
            let mut chip = Ym2203::new();
            chip.write_reg(reg, 0x00);
            chip.write_reg(0x00, 0x40); // period 64
            chip.write_reg(0x07, 0x3E); // tone A on
            chip.write_reg(0x08, 0x0F); // vol 15
            let mut prev = 0i16;
            let mut flips = 0u32;
            for _ in 0..200 {
                let (_, ssg) = chip.step_sample_parts();
                if ssg != prev {
                    flips += 1;
                    prev = ssg;
                }
            }
            flips
        };
        let flips_div6 = count_flips(0x2D);
        let flips_div2 = count_flips(0x2F);
        assert!(
            flips_div2 > flips_div6,
            "Div2 ({flips_div2}) should advance SSG faster per FM sample than Div6 ({flips_div6})"
        );
    }

    #[test]
    fn channel_3_three_slot_mode_uses_independent_operator_frequencies() {
        let mut ym = Ym2203::new();
        ym.write_reg(0x27, 0x40); // Ch3 3-slot mode
        // Op1 ($AD/$A9) = block 4, fnum 0x200; Op2 ($AE/$AA) = block 5, fnum 0x300; Op3 ($AC/$A8) = block 3, fnum 0x180.
        ym.write_reg(0xAD, (4 << 3) | 2);
        ym.write_reg(0xA9, 0x00);
        ym.write_reg(0xAE, (5 << 3) | 3);
        ym.write_reg(0xAA, 0x00);
        ym.write_reg(0xAC, (3 << 3) | 1);
        ym.write_reg(0xA8, 0x80);
        // Set MUL=1 on Op1..Op3 of Ch2 (reg & 3 == 2).
        ym.write_reg(0x32, 0x01); // Op1
        ym.write_reg(0x3A, 0x01); // Op2
        ym.write_reg(0x36, 0x01); // Op3
        assert_ne!(ym.fm[2].ops[0].phase_inc, ym.fm[2].ops[1].phase_inc);
        assert_ne!(ym.fm[2].ops[1].phase_inc, ym.fm[2].ops[2].phase_inc);
        assert!(ym.fm[2].ops[1].phase_inc > ym.fm[2].ops[0].phase_inc);
        assert!(ym.fm[2].ops[0].phase_inc > ym.fm[2].ops[2].phase_inc);
    }

    #[test]
    fn state_save_load_is_bit_exact_deterministic() {
        let mut ym = Ym2203::new();
        ym.write_reg(0x2F, 0x00); // Div2 prescaler
        setup_fm_channel(&mut ym, 0, 4, 0x269);
        setup_fm_channel(&mut ym, 2, 3, 0x1B0);
        ym.write_reg(0x00, 0x10);
        ym.write_reg(0x07, 0x3E);
        ym.write_reg(0x08, 0x0C);
        ym.write_reg(0x24, 0xF0);
        ym.write_reg(0x27, 0x05);
        ym.set_port_a(0x33);

        for _ in 0..250 {
            ym.step_sample();
        }

        let mut io = StateIo::save();
        ym.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ym2203::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored.prescaler(), ym.prescaler());

        for i in 0..500 {
            assert_eq!(ym.step_sample_parts(), restored.step_sample_parts(), "sample {i}");
            assert_eq!(ym.read_status(), restored.read_status());
        }
    }

    #[test]
    fn all_eight_algorithms_and_csm_mode_produce_bounded_audio() {
        for algo in 0..8u8 {
            let mut ym = Ym2203::new();
            ym.write_reg(0xB0, (4 << 3) | algo);
            for slot in 0..4u8 {
                let off = slot * 4;
                ym.write_reg(0x30 + off, 0x01);
                ym.write_reg(0x40 + off, 0x08);
                ym.write_reg(0x50 + off, 0x1F);
                ym.write_reg(0x80 + off, 0x0F);
            }
            ym.write_reg(0xA4, (4 << 3) | 2);
            ym.write_reg(0xA0, 0x69);
            ym.write_reg(0x28, 0xF0); // key on all 4 ops ch 0
            let mut peak = 0i32;
            for _ in 0..300 {
                let (l, r) = ym.step_sample_stereo();
                assert_eq!(l, r);
                peak = peak.max(i32::from(l).abs());
            }
            assert!(peak > 500 && peak <= 32767, "algo {algo} unexpected peak {peak}");
        }

        // CSM mode ($27 bit 7) uses Channel 3's 3-slot frequency registers ($AD/$A9 for Op1)
        // and triggers key-on on Timer A overflow without $28 key-on.
        let mut csm = Ym2203::new();
        csm.write_reg(0x32, 0x01);
        csm.write_reg(0x42, 0x00);
        csm.write_reg(0x52, 0x1F);
        csm.write_reg(0x82, 0x02);
        csm.write_reg(0xB2, 0x07);
        csm.write_reg(0xAD, (4 << 3) | 2);
        csm.write_reg(0xA9, 0x69);
        csm.write_reg(0x24, (980 >> 2) as u8);
        csm.write_reg(0x25, (980 & 3) as u8);
        csm.write_reg(0x27, 0x81); // CSM + Load A
        let mut peak = 0i32;
        for _ in 0..120 {
            let (fm, _) = csm.step_sample_parts();
            peak = peak.max(i32::from(fm).abs());
        }
        assert!(peak > 1000, "CSM mode did not trigger Channel 3 audio: peak={peak}");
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
    fn ym2203_fm_pitch_ssg_pitch_and_high_rate_eg_match_datasheet() {
        // At 3.0 MHz, Div6 (72 clocks/sample -> fs = 41,666.67 Hz):
        // FM pitch: f_out = (fnum * fs / 2^21) * 2^block * mul.
        // block=4, fnum=1384, mul=1 -> 439.96 Hz.
        let fs = 3_000_000.0 / 72.0;
        let mut ym = Ym2203::new();
        let fnum = 1384u16;
        let block = 4u8;
        setup_fm_channel(&mut ym, 0, block, fnum);
        let samples: Vec<i16> = (0..4096).map(|_| ym.step_sample_parts().0).collect();
        let measured = measure_zero_crossing_hz(&samples[64..], fs);
        let expected = f64::from(fnum) * 16.0 * fs / 2_097_152.0;
        assert!(
            (measured - expected).abs() / expected < 0.005,
            "YM2203 FM pitch: measured {measured:.2} Hz, expected {expected:.2} Hz"
        );

        // SSG pitch at 3.0 MHz, Div6: f_tone = 3,000,000 / (32 * TP) = 93,750 / TP Hz.
        // TP = 106 -> 884.43 Hz.
        let mut ssg_ym = Ym2203::new();
        let tp = 106u16;
        ssg_ym.write_reg(0x00, (tp & 0xFF) as u8);
        ssg_ym.write_reg(0x01, (tp >> 8) as u8);
        ssg_ym.write_reg(0x07, 0x3E);
        ssg_ym.write_reg(0x08, 0x0F);
        let ssg_samples: Vec<i16> = (0..4096).map(|_| ssg_ym.step_sample_parts().1).collect();
        let mut rises = Vec::new();
        for i in 1..ssg_samples.len() {
            if ssg_samples[i - 1] < 1000 && ssg_samples[i] >= 1000 {
                rises.push(i as f64);
            }
        }
        assert!(rises.len() >= 10, "too few SSG edges: {}", rises.len());
        let measured_ssg = ((rises.len() - 1) as f64) * fs / (rises.last().unwrap() - rises[0]);
        let expected_ssg = 93_750.0 / f64::from(tp);
        assert!(
            (measured_ssg - expected_ssg).abs() / expected_ssg < 0.01,
            "YM2203 SSG pitch: measured {measured_ssg:.2} Hz, expected {expected_ssg:.2} Hz"
        );

        // High-rate EG decay: DR=24 (eff_rate=48 -> 1 step/EG tick = 3072 samples) through DR=30 (384 samples).
        for &(dr, expected_samples) in &[(24u8, 3072u32), (26, 1536), (28, 768), (30, 384)] {
            let mut eg_ym = Ym2203::new();
            eg_ym.write_reg(0x30, 0x01);
            eg_ym.write_reg(0x40, 0x00);
            eg_ym.write_reg(0x50, 0x1F); // AR=31 (instant)
            eg_ym.write_reg(0x60, dr);
            eg_ym.write_reg(0x80, 0xF0); // SL=15 (992), RR=0
            eg_ym.write_reg(0xB0, 0x07);
            eg_ym.write_reg(0x28, 0x10);
            let mut n = 0u32;
            while eg_ym.fm[0].ops[0].env_level < 992 && n < 20_000 {
                eg_ym.step_sample();
                n += 1;
            }
            assert!(
                eg_ym.fm[0].ops[0].env_level >= 992,
                "YM2203 DR={dr} stuck at env={}",
                eg_ym.fm[0].ops[0].env_level
            );
            let rel =
                (f64::from(n) - f64::from(expected_samples)).abs() / f64::from(expected_samples);
            assert!(rel < 0.05, "YM2203 DR={dr}: took {n} samples, expected ~{expected_samples}");
        }
    }
}
