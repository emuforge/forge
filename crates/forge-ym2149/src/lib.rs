//! General Instrument AY-3-8910 / AY-3-8914 / AY-3-8917 PSG and Yamaha YM2149F SSG:
//! three square-wave tone channels, a 17-bit LFSR noise generator, a hardware envelope generator,
//! and two 8-bit I/O ports, mixed into one linear output level.
//!
//! Three chip variants are supported via [`Chip`]:
//!
//! - [`Chip::Ym2149`]: Yamaha YM2149F with SEL low (16 input clocks per step), 32-step envelope,
//!   5-bit 1.5 dB/step logarithmic DAC, standard AY/YM register layout (`R0`–`R15`), period 0 = 1.
//! - [`Chip::Ay38910`]: General Instrument AY-3-8910 / AY-3-8912 / AY-3-8917 (8 input clocks per
//!   half-step: tone `clk / (16 * TP)`, noise `clk / (16 * NP)`, envelope `clk / (256 * EP)` with
//!   16-step ramp), 4-bit 3 dB/step logarithmic DAC, standard AY register layout, period 0 = 1,
//!   and direction-gated I/O ports A and B.
//! - [`Chip::Ay38914`]: General Instrument AY-3-8914 (used in the Mattel Intellivision): same
//!   clocks and 16-step envelope / 4-bit DAC as the AY-3-8910, with the AY-3-8914 register order
//!   (`R0`–`R15`), 6-bit volume/envelope shift registers (`R11`–`R13`), period 0 acting as the
//!   maximum period (`4096` for tone, `32` for noise, `65536` for envelope), and direction-gated
//!   I/O ports A and B.
//!
//! Sources (facts only):
//! - NESdev Wiki, "Sunsoft 5B audio" (YM2149F with SEL low).
//! - General Instrument, *AY-3-8910 / AY-3-8912 Programmable Sound Generator Data Manual* (clock
//!   dividers, 16-step envelope, 3 dB/step DAC, I/O port direction).
//! - Intellivision Wiki PSG documentation (AY-3-8914 register map, 6-bit volume/envelope scaling,
//!   period-0 maximum count).
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Input clocks per step on the YM2149F with its SEL pin low.
pub const CLOCKS_PER_STEP: u8 = 16;

/// Input clocks per half-step on the General Instrument AY-3-8910 / AY-3-8914 / AY-3-8917.
pub const AY_CLOCKS_PER_STEP: u8 = 8;

/// Which chip variant of the AY-3-891x / YM2149F family is emulated.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    /// Yamaha YM2149F with SEL low: 16 clocks/step, 32-step envelope, 5-bit DAC, standard map.
    Ym2149,
    /// General Instrument AY-3-8910 / 8912 / 8917: 8 clocks/step, 16-step envelope, 4-bit DAC,
    /// standard register map, and direction-gated I/O ports.
    Ay38910,
    /// General Instrument AY-3-8914 (Intellivision): 8 clocks/step, 16-step envelope, 4-bit DAC,
    /// shuffled register map, 6-bit volume/envelope shift registers, period 0 = max, and I/O ports.
    Ay38914,
}

/// The AY-3-8910's 16 levels. The data manual draws 3 dB a step; the chip's output into a board's load is
/// not that even. Measured on the AY-3-8910 of MAME 0.289 as it runs, one steady tone at each level.
const AY38910_LEVELS: [f32; 16] = [
    0.0000, 0.0136, 0.0178, 0.0231, 0.0315, 0.0436, 0.0585, 0.0952, 0.1177, 0.1923, 0.2663, 0.3537,
    0.4726, 0.5989, 0.7928, 1.0000,
];

/// The YM2149F / AY-3-891x sound generators, registers, and I/O ports.
#[derive(Clone, Debug)]
pub struct Ym2149 {
    /// Selected chip variant (fixed at construction).
    chip: Chip,
    /// R0 to R15 in the selected chip's register order, masked to each register's active bits.
    regs: [u8; 16],
    /// Input clocks since the last step.
    prescale: u8,
    /// The three tone counters, and each square wave's current polarity.
    tone_count: [u16; 3],
    tone_high: [bool; 3],
    /// The noise counter, half-period toggle, and 17-bit LFSR.
    noise_count: u8,
    noise_half: bool,
    lfsr: u32,
    /// The envelope counter (`u32` so AY-3-8914 period 0 = 65536 fits), half-step toggle (for GI
    /// chips where envelope steps at `16 * EP` instead of `8 * EP`), step in the present ramp,
    /// direction, and hold flag.
    env_count: u32,
    env_half: bool,
    env_step: u8,
    env_rising: bool,
    env_holding: bool,
    /// External input levels presented on I/O ports A and B (pulled high = `0xFF` by default).
    port_a_in: u8,
    port_b_in: u8,
    /// The level of each 5-bit output (0..31), from the DAC curve. Rebuilt in [`Ym2149::with_chip`].
    levels: [f32; 32],
    /// Cached mixed output, updated on every write, generator step, and state load.
    level: f32,
}

impl Default for Ym2149 {
    fn default() -> Self {
        Self::new()
    }
}

/// Active bits for each register on YM2149F and AY-3-8910 (standard register order).
const STANDARD_MASKS: [u8; 16] = [
    0xFF, 0x0F, 0xFF, 0x0F, 0xFF, 0x0F, 0x1F, 0xFF, 0x1F, 0x1F, 0x1F, 0xFF, 0xFF, 0x0F, 0xFF, 0xFF,
];

/// Active bits for each register on the AY-3-8914 (Intellivision register order).
/// R0–R2: tone low; R3: env low; R4–R6: tone high (4-bit); R7: env high; R8: mixer/IO dir;
/// R9: noise period (5-bit); R10: env shape (4-bit); R11–R13: volume/env (6-bit); R14–R15: I/O.
const AY38914_MASKS: [u8; 16] = [
    0xFF, 0xFF, 0xFF, 0xFF, 0x0F, 0x0F, 0x0F, 0xFF, 0xFF, 0x1F, 0x0F, 0x3F, 0x3F, 0x3F, 0xFF, 0xFF,
];

impl Ym2149 {
    /// Creates a Yamaha YM2149F (SEL low) at power-on: registers 0, squares low, envelope held at
    /// 0, noise LFSR = 1.
    #[must_use]
    pub fn new() -> Self {
        Self::with_chip(Chip::Ym2149)
    }

    /// Creates a General Instrument AY-3-8910 / AY-3-8912 / AY-3-8917 at power-on.
    #[must_use]
    pub fn ay38910() -> Self {
        Self::with_chip(Chip::Ay38910)
    }

    /// Creates a General Instrument AY-3-8914 (Intellivision PSG) at power-on.
    #[must_use]
    pub fn ay38914() -> Self {
        Self::with_chip(Chip::Ay38914)
    }

    /// Creates a chip of the specified [`Chip`] variant at power-on.
    #[must_use]
    pub fn with_chip(chip: Chip) -> Self {
        // YM2149F: 32-level logarithmic DAC at 1.5 dB/step; levels 0 and 1 are silent, 31 is 1.0.
        // AY-3-8910: `AY38910_LEVELS`.
        // AY-3-8914: 16-level logarithmic DAC at 3.0 dB/step (GI data manual); level 0 is
        // silent and level 15 is 1.0. We store the 4-bit GI levels at indices 0..16 so both
        // variants index `levels` directly.
        let levels = match chip {
            Chip::Ym2149 => std::array::from_fn(|n| {
                if n < 2 { 0.0 } else { 10f32.powf(1.5 * (n as f32 - 31.0) / 20.0) }
            }),
            Chip::Ay38910 => std::array::from_fn(|n| AY38910_LEVELS.get(n).copied().unwrap_or(0.0)),
            Chip::Ay38914 => std::array::from_fn(|n| {
                if n == 0 || n > 15 { 0.0 } else { 10f32.powf(3.0 * (n as f32 - 15.0) / 20.0) }
            }),
        };
        let env_max = match chip {
            Chip::Ym2149 => 31,
            Chip::Ay38910 | Chip::Ay38914 => 15,
        };
        Self {
            chip,
            regs: [0; 16],
            prescale: 0,
            tone_count: [0; 3],
            tone_high: [false; 3],
            noise_count: 0,
            noise_half: false,
            lfsr: 1,
            env_count: 0,
            env_half: false,
            env_step: env_max,
            env_rising: false,
            env_holding: true,
            port_a_in: 0xFF,
            port_b_in: 0xFF,
            levels,
            level: 0.0,
        }
        .mixed()
    }

    /// Returns the selected chip variant.
    #[must_use]
    pub fn chip(&self) -> Chip {
        self.chip
    }

    /// The same, with its output worked out.
    fn mixed(mut self) -> Self {
        self.level = self.mix();
        self
    }

    /// Sets the external input pins on I/O Port A (active-low controllers default to `0xFF`).
    pub fn set_port_a(&mut self, value: u8) {
        self.port_a_in = value;
    }

    /// Sets the external input pins on I/O Port B (active-low controllers default to `0xFF`).
    pub fn set_port_b(&mut self, value: u8) {
        self.port_b_in = value;
    }

    /// Returns the latched output value written to I/O Port A (`R14`).
    #[must_use]
    pub fn port_a_out(&self) -> u8 {
        self.regs[14]
    }

    /// Returns the latched output value written to I/O Port B (`R15`).
    #[must_use]
    pub fn port_b_out(&self) -> u8 {
        self.regs[15]
    }

    /// Writes register `reg` (0 to 15) in the selected chip's register order.
    pub fn write(&mut self, reg: u8, value: u8) {
        let reg = usize::from(reg & 0x0F);
        let mask = match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => STANDARD_MASKS[reg],
            Chip::Ay38914 => AY38914_MASKS[reg],
        };
        self.regs[reg] = value & mask;
        let env_shape_reg = match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => 13,
            Chip::Ay38914 => 10,
        };
        if reg == env_shape_reg {
            self.env_count = 0;
            self.env_half = false;
            self.env_step = 0;
            self.env_rising = value & 4 != 0;
            self.env_holding = false;
        }
        self.level = self.mix();
    }

    /// Reads register `reg` (0 to 15) in the selected chip's register order.
    ///
    /// On GI AY-3-8910 and AY-3-8914, `R14` (Port A) and `R15` (Port B) return the external input
    /// pins when configured as inputs (mixer bit 6/7 = 0), or the open-collector wired-AND of the
    /// output latch and external pins when configured as outputs (bit 6/7 = 1).
    #[must_use]
    pub fn read(&self, reg: u8) -> u8 {
        let reg = usize::from(reg & 0x0F);
        if matches!(self.chip, Chip::Ay38910 | Chip::Ay38914) {
            let mixer = self.mixer_reg();
            if reg == 14 {
                return if mixer & 0x40 != 0 {
                    self.regs[14] & self.port_a_in
                } else {
                    self.port_a_in
                };
            }
            if reg == 15 {
                return if mixer & 0x80 != 0 {
                    self.regs[15] & self.port_b_in
                } else {
                    self.port_b_in
                };
            }
        }
        self.regs[reg]
    }

    /// Number of input clocks per internal generator step.
    #[inline]
    fn clocks_per_step(&self) -> u8 {
        match self.chip {
            Chip::Ym2149 => CLOCKS_PER_STEP,
            Chip::Ay38910 | Chip::Ay38914 => AY_CLOCKS_PER_STEP,
        }
    }

    /// One input clock.
    pub fn clock(&mut self) {
        self.prescale += 1;
        if self.prescale < self.clocks_per_step() {
            return;
        }
        self.prescale = 0;
        self.step_generators();
    }

    /// Advances the chip by `clocks` input clocks. Produces the exact same state as calling
    /// [`Ym2149::clock`] `clocks` times, advancing tone, noise, and envelope counters in O(1)
    /// and re-mixing output only when a generator state actually changes.
    pub fn clock_many(&mut self, clocks: u32) {
        if clocks == 0 {
            return;
        }
        let shift: u32 = match self.chip {
            Chip::Ym2149 => 4,                  // 16 clocks per step
            Chip::Ay38910 | Chip::Ay38914 => 3, // 8 clocks per step
        };
        let mask = (1u64 << shift) - 1;
        let total_clocks = u64::from(self.prescale) + u64::from(clocks);
        let steps = (total_clocks >> shift) as u32;
        self.prescale = (total_clocks & mask) as u8;
        if steps == 0 {
            return;
        }

        let mut changed = false;

        for ch in 0..3 {
            let period = u32::from(self.tone_period(ch));
            let (next_c, flips) = advance_counter(u32::from(self.tone_count[ch]), period, steps);
            self.tone_count[ch] = next_c as u16;
            if (flips & 1) != 0 {
                self.tone_high[ch] = !self.tone_high[ch];
                changed = true;
            }
        }

        let noise_period = u32::from(self.noise_period());
        let (next_n, noise_flips) =
            advance_counter(u32::from(self.noise_count), noise_period, steps);
        self.noise_count = next_n as u8;
        if noise_flips > 0 {
            let lfsr_ticks = (noise_flips + u32::from(self.noise_half)) >> 1;
            if (noise_flips & 1) != 0 {
                self.noise_half = !self.noise_half;
            }
            if lfsr_ticks > 0 {
                let prev_out = self.lfsr & 1;
                for _ in 0..lfsr_ticks {
                    let bit = (self.lfsr ^ (self.lfsr >> 3)) & 1;
                    self.lfsr = (self.lfsr >> 1) | (bit << 16);
                }
                if (self.lfsr & 1) != prev_out {
                    changed = true;
                }
            }
        }

        let env_ticks = match self.chip {
            Chip::Ym2149 => steps,
            Chip::Ay38910 | Chip::Ay38914 => {
                let ticks = (steps + u32::from(self.env_half)) >> 1;
                if (steps & 1) != 0 {
                    self.env_half = !self.env_half;
                }
                ticks
            }
        };
        if env_ticks > 0 {
            let env_period = self.env_period();
            let (next_e, wraps) = advance_counter(self.env_count, env_period, env_ticks);
            self.env_count = next_e;
            if !self.env_holding && wraps > 0 {
                let prev_env = self.envelope();
                for _ in 0..wraps {
                    self.envelope_step();
                    if self.env_holding {
                        break;
                    }
                }
                if self.envelope() != prev_env {
                    changed = true;
                }
            }
        }

        if changed {
            self.level = self.mix();
        }
    }

    /// Advances tone, noise, and envelope counters by one prescaled step.
    fn step_generators(&mut self) {
        for ch in 0..3 {
            let period = self.tone_period(ch);
            self.tone_count[ch] = self.tone_count[ch].wrapping_add(1);
            if self.tone_count[ch] >= period {
                self.tone_count[ch] = 0;
                self.tone_high[ch] = !self.tone_high[ch];
            }
        }
        let noise_period = self.noise_period();
        self.noise_count = self.noise_count.wrapping_add(1);
        if self.noise_count >= noise_period {
            self.noise_count = 0;
            self.noise_half = !self.noise_half;
            if !self.noise_half {
                let bit = (self.lfsr ^ (self.lfsr >> 3)) & 1;
                self.lfsr = (self.lfsr >> 1) | (bit << 16);
            }
        }
        // On YM2149F (SEL low), each 16-clock step advances the envelope counter directly (32-step
        // ramp = 512 * EP clocks). On GI AY-3-8910 / AY-3-8914, each 8-clock step toggles
        // `env_half` so the envelope counter advances every 16 input clocks (16-step ramp =
        // 256 * EP clocks, matching GI's f_E = clk / (256 * EP)).
        let advance_env = match self.chip {
            Chip::Ym2149 => true,
            Chip::Ay38910 | Chip::Ay38914 => {
                self.env_half = !self.env_half;
                !self.env_half
            }
        };
        if advance_env {
            let period = self.env_period();
            self.env_count = self.env_count.wrapping_add(1);
            if self.env_count >= period {
                self.env_count = 0;
                self.envelope_step();
            }
        }
        self.level = self.mix();
    }
}

/// Advances a wrap-on-`>= period` counter by `steps > 0` in O(1), returning `(next_count, wraps)`.
#[inline]
fn advance_counter(count: u32, period: u32, steps: u32) -> (u32, u32) {
    if count >= period {
        let rem = steps - 1;
        (rem % period, 1 + rem / period)
    } else {
        let total = u64::from(count) + u64::from(steps);
        let p = u64::from(period);
        if total < p { (total as u32, 0) } else { ((total % p) as u32, (total / p) as u32) }
    }
}

impl Ym2149 {
    /// Returns the 12-bit tone period for channel `ch` (0..2).
    #[inline]
    fn tone_period(&self, ch: usize) -> u16 {
        let raw = match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => {
                (u16::from(self.regs[ch * 2 + 1]) << 8) | u16::from(self.regs[ch * 2])
            }
            Chip::Ay38914 => (u16::from(self.regs[4 + ch]) << 8) | u16::from(self.regs[ch]),
        };
        match (self.chip, raw) {
            (Chip::Ay38914, 0) => 4096,
            (_, 0) => 1,
            (_, p) => p,
        }
    }

    /// Returns the 5-bit noise period.
    #[inline]
    fn noise_period(&self) -> u8 {
        let raw = match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => self.regs[6],
            Chip::Ay38914 => self.regs[9],
        };
        match (self.chip, raw) {
            (Chip::Ay38914, 0) => 32,
            (_, 0) => 1,
            (_, p) => p,
        }
    }

    /// Returns the 16-bit envelope period.
    #[inline]
    fn env_period(&self) -> u32 {
        let raw = match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => {
                (u32::from(self.regs[12]) << 8) | u32::from(self.regs[11])
            }
            Chip::Ay38914 => (u32::from(self.regs[7]) << 8) | u32::from(self.regs[3]),
        };
        match (self.chip, raw) {
            (Chip::Ay38914, 0) => 65536,
            (_, 0) => 1,
            (_, p) => p,
        }
    }

    /// Returns the mixer / I/O direction register value.
    #[inline]
    fn mixer_reg(&self) -> u8 {
        match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => self.regs[7],
            Chip::Ay38914 => self.regs[8],
        }
    }

    /// Returns the envelope shape register value.
    #[inline]
    fn env_shape_reg(&self) -> u8 {
        match self.chip {
            Chip::Ym2149 | Chip::Ay38910 => self.regs[13],
            Chip::Ay38914 => self.regs[10],
        }
    }

    /// Returns the maximum step index in one envelope ramp (`31` for YM2149, `15` for AY-3-891x).
    #[inline]
    fn env_max(&self) -> u8 {
        match self.chip {
            Chip::Ym2149 => 31,
            Chip::Ay38910 | Chip::Ay38914 => 15,
        }
    }

    /// One step of the envelope ramp.
    fn envelope_step(&mut self) {
        if self.env_holding {
            return;
        }
        let max_step = self.env_max();
        if self.env_step < max_step {
            self.env_step += 1;
            return;
        }
        let shape = self.env_shape_reg();
        let (cont, alternate, hold) = (shape & 8 != 0, shape & 2 != 0, shape & 1 != 0);
        if !cont {
            self.env_rising = false;
            self.env_holding = true;
        } else if hold {
            self.env_rising ^= alternate;
            self.env_holding = true;
        } else {
            self.env_rising ^= alternate;
            self.env_step = 0;
        }
    }

    /// The envelope's current level (`0..=31` on YM2149F, `0..=15` on AY-3-8910 / AY-3-8914).
    #[must_use]
    pub fn envelope(&self) -> u8 {
        let max_step = self.env_max();
        if self.env_rising { self.env_step } else { max_step - self.env_step }
    }

    /// The current DAC level index of channel `ch` (0 to 2): `0..=31` on YM2149F, `0..=15` on
    /// AY-3-8910 / AY-3-8914.
    #[must_use]
    pub fn channel(&self, ch: usize) -> u8 {
        let mixer = self.mixer_reg();
        let tone = self.tone_high[ch] || mixer & (1 << ch) != 0;
        let noise = self.lfsr & 1 != 0 || mixer & (8 << ch) != 0;
        if !(tone && noise) {
            return 0;
        }
        match self.chip {
            Chip::Ym2149 => {
                let volume = self.regs[8 + ch];
                match (volume & 0x10 != 0, volume & 0x0F) {
                    (true, _) => self.envelope(),
                    (false, 0) => 0,
                    (false, v) => v * 2 + 1,
                }
            }
            Chip::Ay38910 => {
                let volume = self.regs[8 + ch];
                if volume & 0x10 != 0 { self.envelope() } else { volume & 0x0F }
            }
            Chip::Ay38914 => {
                // AY-3-8914 6-bit volume/envelope register (R11–R13):
                // bits 5:4 = 00 -> fixed 4-bit volume
                // bits 5:4 = 01 -> envelope >> 2
                // bits 5:4 = 10 -> envelope >> 1
                // bits 5:4 = 11 -> full 4-bit envelope
                let volume = self.regs[11 + ch];
                match (volume >> 4) & 0x03 {
                    0 => volume & 0x0F,
                    1 => self.envelope() >> 2,
                    2 => self.envelope() >> 1,
                    _ => self.envelope(),
                }
            }
        }
    }

    /// The output of channel `ch` (0 to 2) by itself, for a board that filters or weighs the pins
    /// apart. Full volume is `1.0`.
    #[must_use]
    pub fn channel_output(&self, ch: usize) -> f32 {
        self.levels[usize::from(self.channel(ch))]
    }

    /// The three outputs tied together with no resistors between them, where each channel loads the
    /// others: in the unit of [`Ym2149::output`], an AY-3-8910's one channel at full volume is 0.44, two
    /// are 0.71 and three 0.89, and a YM2149F's 0.32, 0.50 and 0.61. Fitted to one, two and three
    /// channels at levels 8, 12 and 15 in MAME 0.289's Jungle King and Arkanoid.
    #[must_use]
    pub fn output_tied(&self) -> f32 {
        // What the channels are to the load, how far levels under the full one fall below their
        // voltage, and the whole.
        let (load, bend, scale) = match self.chip {
            Chip::Ym2149 => (0.416, 0.93, 0.455),
            Chip::Ay38910 | Chip::Ay38914 => (0.307, 0.307, 0.569),
        };
        let sum: f32 = (0..3)
            .map(|ch| self.channel_output(ch))
            .map(|level| level / (1.0 + bend * (1.0 - level)))
            .sum();
        scale * sum / (1.0 + load * sum)
    }

    /// The three channels mixed linearly. One channel at full volume is `1.0`.
    #[must_use]
    pub fn output(&self) -> f32 {
        self.level
    }

    /// The formula of [`Ym2149::output`].
    fn mix(&self) -> f32 {
        (0..3).map(|ch| self.levels[usize::from(self.channel(ch))]).sum()
    }
}

impl Stateful for Ym2149 {
    fn state(&mut self, io: &mut StateIo) {
        self.regs.state(io);
        self.prescale.state(io);
        self.tone_count.state(io);
        self.tone_high.state(io);
        self.noise_count.state(io);
        self.noise_half.state(io);
        self.lfsr.state(io);
        self.env_count.state(io);
        self.env_half.state(io);
        self.env_step.state(io);
        self.env_rising.state(io);
        self.env_holding.state(io);
        self.port_a_in.state(io);
        self.port_b_in.state(io);
        if io.loading() {
            self.level = self.mix();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clocks the chip `n` steps of 16 clocks (for YM2149).
    fn steps(ym: &mut Ym2149, n: usize) {
        for _ in 0..n * usize::from(CLOCKS_PER_STEP) {
            ym.clock();
        }
    }

    /// Clocks an AY-3-891x chip `n` steps of 8 clocks.
    fn ay_steps(ay: &mut Ym2149, n: usize) {
        for _ in 0..n * usize::from(AY_CLOCKS_PER_STEP) {
            ay.clock();
        }
    }

    #[test]
    fn the_stored_output_is_the_formulas_after_every_clock_and_write() {
        let mut ym = Ym2149::new();
        let mut random = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..400_000 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            if random.is_multiple_of(300) {
                ym.write((random >> 8) as u8 & 0x0F, (random >> 16) as u8 & 0x1F);
            } else {
                ym.clock();
            }
            assert_eq!(ym.output().to_bits(), ym.mix().to_bits());
        }
    }

    #[test]
    fn a_tone_flips_every_16_times_its_period_clocks() {
        let mut ym = Ym2149::new();
        ym.write(0, 3);
        ym.write(7, 0x38);
        ym.write(8, 15);
        let mut seen = Vec::new();
        for _ in 0..8 {
            steps(&mut ym, 1);
            seen.push(ym.channel(0));
        }
        assert_eq!(seen, [0, 0, 31, 31, 31, 0, 0, 0]);
    }

    #[test]
    fn a_period_of_0_is_the_same_as_1() {
        let mut a = Ym2149::new();
        let mut b = Ym2149::new();
        b.write(0, 1);
        for ym in [&mut a, &mut b] {
            ym.write(7, 0x38);
            ym.write(8, 15);
        }
        for _ in 0..10 {
            steps(&mut a, 1);
            steps(&mut b, 1);
            assert_eq!(a.channel(0), b.channel(0));
        }
    }

    #[test]
    fn a_shorter_period_flips_at_once_when_the_counter_is_past_it() {
        let mut ym = Ym2149::new();
        ym.write(0, 10);
        ym.write(7, 0x38);
        ym.write(8, 15);
        steps(&mut ym, 5);
        assert_eq!(ym.channel(0), 0);
        ym.write(0, 2);
        steps(&mut ym, 1);
        assert_eq!(ym.channel(0), 31);
    }

    #[test]
    fn with_tone_and_noise_off_a_channel_holds_its_volume() {
        let mut ym = Ym2149::new();
        ym.write(7, 0x3F);
        ym.write(9, 7);
        steps(&mut ym, 3);
        assert_eq!(ym.channel(1), 15);
        ym.write(9, 0);
        assert_eq!(ym.channel(1), 0, "volume 0 is silent");
    }

    #[test]
    fn the_dac_steps_by_1_5_db_and_level_31_is_1() {
        let mut ym = Ym2149::new();
        ym.write(7, 0x3F);
        ym.write(8, 15);
        assert!((ym.output() - 1.0).abs() < 1e-6);
        ym.write(8, 14);
        let db = 20.0 * ym.output().log10();
        assert!((db + 3.0).abs() < 1e-4, "{db}");
    }

    #[test]
    fn the_three_channels_are_summed() {
        let mut ym = Ym2149::new();
        ym.write(7, 0x3F);
        for r in 8..11 {
            ym.write(r, 15);
        }
        assert!((ym.output() - 3.0).abs() < 1e-5);
    }

    #[test]
    fn the_noise_register_has_a_period_of_2_pow_17_minus_1() {
        let mut lfsr = 1u32;
        let mut n = 0u32;
        loop {
            let bit = (lfsr ^ (lfsr >> 3)) & 1;
            lfsr = (lfsr >> 1) | (bit << 16);
            n += 1;
            if lfsr == 1 {
                break;
            }
        }
        assert_eq!(n, (1 << 17) - 1);
    }

    #[test]
    fn noise_takes_a_new_bit_every_32_clocks_at_period_1() {
        let mut ym = Ym2149::new();
        ym.write(6, 1);
        let before = ym.lfsr;
        steps(&mut ym, 1);
        assert_eq!(ym.lfsr, before);
        steps(&mut ym, 1);
        assert_ne!(ym.lfsr, before);
    }

    /// The envelope's level after each of `n` steps, from a write of `shape`, at period 1.
    fn envelope(shape: u8, n: usize) -> Vec<u8> {
        let mut ym = Ym2149::new();
        ym.write(11, 1);
        ym.write(13, shape);
        let mut seen = vec![ym.envelope()];
        for _ in 0..n {
            steps(&mut ym, 1);
            seen.push(ym.envelope());
        }
        seen
    }

    #[test]
    fn envelope_shape_0_falls_once_and_stays_at_0() {
        let e = envelope(0x00, 70);
        assert_eq!(&e[..3], [31, 30, 29]);
        assert_eq!(e[31], 0);
        assert!(e[32..].iter().all(|&v| v == 0));
    }

    #[test]
    fn envelope_shape_4_rises_once_and_drops_to_0() {
        let e = envelope(0x04, 70);
        assert_eq!(e[31], 31);
        assert!(e[32..].iter().all(|&v| v == 0));
    }

    #[test]
    fn envelope_shape_8_is_a_falling_saw() {
        let e = envelope(0x08, 70);
        assert_eq!([e[0], e[31], e[32], e[63], e[64]], [31, 0, 31, 0, 31]);
    }

    #[test]
    fn envelope_shape_a_is_a_triangle() {
        let e = envelope(0x0A, 70);
        assert_eq!([e[0], e[31], e[32], e[63], e[64]], [31, 0, 0, 31, 31]);
    }

    #[test]
    fn envelope_shape_b_falls_then_holds_high() {
        let e = envelope(0x0B, 70);
        assert_eq!(e[31], 0);
        assert!(e[32..].iter().all(|&v| v == 31));
    }

    #[test]
    fn envelope_shape_d_rises_and_holds_high_and_f_rises_and_drops() {
        let d = envelope(0x0D, 70);
        assert!(d[31..].iter().all(|&v| v == 31));
        let f = envelope(0x0F, 70);
        assert_eq!(f[31], 31);
        assert!(f[32..].iter().all(|&v| v == 0));
    }

    #[test]
    fn envelope_shape_e_is_a_triangle_that_starts_rising() {
        let e = envelope(0x0E, 70);
        assert_eq!([e[0], e[31], e[32], e[63], e[64]], [0, 31, 31, 0, 0]);
    }

    #[test]
    fn an_envelope_steps_every_16_times_its_period_clocks() {
        let mut ym = Ym2149::new();
        ym.write(11, 3);
        ym.write(13, 0x0C);
        steps(&mut ym, 2);
        assert_eq!(ym.envelope(), 0);
        steps(&mut ym, 1);
        assert_eq!(ym.envelope(), 1);
    }

    #[test]
    fn a_channel_with_bit_4_follows_the_envelope() {
        let mut ym = Ym2149::new();
        ym.write(7, 0x3F);
        ym.write(10, 0x10);
        ym.write(13, 0x00);
        assert_eq!(ym.channel(2), 31);
    }

    #[test]
    fn ay38910_tone_flips_every_8_times_its_period_and_envelope_has_16_steps() {
        let mut ay = Ym2149::ay38910();
        ay.write(0, 2); // channel A period = 2 -> toggles every 16 clocks (full period 32 clocks)
        ay.write(7, 0x38); // tone A/B/C enabled, noise disabled
        ay.write(8, 15);
        let mut seen = Vec::new();
        for _ in 0..6 {
            ay_steps(&mut ay, 1);
            seen.push(ay.channel(0));
        }
        assert_eq!(seen, [0, 15, 15, 0, 0, 15]);

        // Envelope period 1: 1 step every 16 clocks (2 AY steps), 16 steps per ramp (256 clocks).
        ay.write(11, 1);
        ay.write(13, 0x00); // falling one-shot
        assert_eq!(ay.envelope(), 15);
        ay_steps(&mut ay, 1);
        assert_eq!(ay.envelope(), 15, "first 8 clocks does not step envelope");
        ay_steps(&mut ay, 1);
        assert_eq!(ay.envelope(), 14, "16 clocks steps envelope once");
        ay_steps(&mut ay, 28); // 14 more steps -> reaches 0
        assert_eq!(ay.envelope(), 0);
        ay_steps(&mut ay, 10);
        assert_eq!(ay.envelope(), 0);
    }

    #[test]
    fn ay38914_uses_intellivision_register_order_and_6bit_envelope_shift() {
        let mut psg = Ym2149::ay38914();
        // R8 = mixer (all tones & noises off -> DC output for easy level check)
        psg.write(8, 0x3F);
        // R3 = env low = 1, R7 = env high = 0, R10 = env shape 0x00 (starts at 15, falls)
        psg.write(3, 1);
        psg.write(7, 0);
        psg.write(10, 0x00);
        assert_eq!(psg.envelope(), 15);

        // R11 (Ch A): 0x30 -> full envelope (15)
        // R12 (Ch B): 0x20 -> envelope >> 1 (7)
        // R13 (Ch C): 0x10 -> envelope >> 2 (3)
        psg.write(11, 0x30);
        psg.write(12, 0x20);
        psg.write(13, 0x10);
        assert_eq!(psg.channel(0), 15);
        assert_eq!(psg.channel(1), 7);
        assert_eq!(psg.channel(2), 3);

        // Fixed volume when bits 5:4 == 00
        psg.write(11, 0x09);
        assert_eq!(psg.channel(0), 9);

        // Verify 3 dB per step on GI DAC
        psg.write(11, 15);
        psg.write(12, 0);
        psg.write(13, 0);
        assert!((psg.output() - 1.0).abs() < 1e-6);
        psg.write(11, 14);
        let db = 20.0 * psg.output().log10();
        assert!((db + 3.0).abs() < 1e-4, "{db}");
    }

    #[test]
    fn an_ay38910_steps_by_less_at_the_top_than_the_manual_draws() {
        let mut psg = Ym2149::ay38910();
        let mut level = |v: u8| {
            psg.write(8, v);
            psg.write(7, 0x3F);
            20.0 * psg.output().log10()
        };
        assert!(level(15).abs() < 1e-6);
        assert!((level(14) + 2.0).abs() < 0.05);
        assert!((level(8) + 18.6).abs() < 0.05);
        assert!((level(1) + 37.3).abs() < 0.05);
    }

    #[test]
    fn ay38914_period_zero_acts_as_maximum_period() {
        let mut psg = Ym2149::ay38914();
        psg.write(0, 0);
        psg.write(4, 0);
        psg.write(8, 0x38);
        psg.write(11, 15);
        ay_steps(&mut psg, 4095);
        assert_eq!(psg.channel(0), 0, "must not flip before 4096 steps");
        ay_steps(&mut psg, 1);
        assert_eq!(psg.channel(0), 15, "flips on step 4096");
    }

    #[test]
    fn ay38914_io_ports_respect_direction_and_external_inputs() {
        let mut psg = Ym2149::ay38914();
        psg.set_port_a(0xDF);
        psg.set_port_b(0x7E);
        // R8 bits 6 & 7 = 0 -> both ports input
        psg.write(8, 0x3F);
        psg.write(14, 0x12);
        psg.write(15, 0x34);
        assert_eq!(psg.read(14), 0xDF);
        assert_eq!(psg.read(15), 0x7E);
        assert_eq!(psg.port_a_out(), 0x12);
        assert_eq!(psg.port_b_out(), 0x34);

        // R8 bits 6 & 7 = 1 -> output mode (wired-AND with external pins)
        psg.write(8, 0xFF);
        assert_eq!(psg.read(14), 0x12 & 0xDF);
        assert_eq!(psg.read(15), 0x34 & 0x7E);
    }

    #[test]
    fn clock_many_matches_single_clock_exactly_for_all_chips() {
        for chip in [Chip::Ym2149, Chip::Ay38910, Chip::Ay38914] {
            let mut single = Ym2149::with_chip(chip);
            let mut batch = Ym2149::with_chip(chip);
            for (r, v) in [
                (0, 5),
                (1, 13),
                (2, 29),
                (3, 4),
                (6, 3),
                (7, 0x00),
                (8, 0x10),
                (9, 7),
                (10, 0x0A),
                (11, 0x3F),
                (12, 0x2F),
                (13, 0x0E),
            ] {
                single.write(r, v);
                batch.write(r, v);
            }
            for step in [1u32, 3, 7, 8, 15, 16, 17, 63, 257, 1000] {
                for _ in 0..step {
                    single.clock();
                }
                batch.clock_many(step);
                assert_eq!(single.output().to_bits(), batch.output().to_bits());
                assert_eq!(single.envelope(), batch.envelope());
                assert_eq!(single.lfsr, batch.lfsr);
            }

            // Randomized stress test including period-lowering edge cases (`count >= period`).
            let mut rng = 0x1234_5678_9ABC_DEF0u64 ^ (chip as u64);
            let mut next_u32 = || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                rng as u32
            };
            for _ in 0..300 {
                let r = (next_u32() & 0x0F) as u8;
                let v = (next_u32() & 0xFF) as u8;
                single.write(r, v);
                batch.write(r, v);
                let step = (next_u32() % 600) + 1;
                for _ in 0..step {
                    single.clock();
                }
                batch.clock_many(step);
                assert_eq!(single.prescale, batch.prescale);
                assert_eq!(single.tone_count, batch.tone_count);
                assert_eq!(single.tone_high, batch.tone_high);
                assert_eq!(single.noise_count, batch.noise_count);
                assert_eq!(single.noise_half, batch.noise_half);
                assert_eq!(single.lfsr, batch.lfsr);
                assert_eq!(single.env_count, batch.env_count);
                assert_eq!(single.env_half, batch.env_half);
                assert_eq!(single.env_step, batch.env_step);
                assert_eq!(single.env_rising, batch.env_rising);
                assert_eq!(single.env_holding, batch.env_holding);
                assert_eq!(single.output().to_bits(), batch.output().to_bits());
            }
        }
    }
}
