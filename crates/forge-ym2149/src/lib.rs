//! Yamaha's YM2149F SSG (a relative of General Instrument's AY-3-8910 PSG): three square
//! channels, a noise generator and an envelope generator, mixed into one level. It knows no
//! console: it is clocked by whatever drives it, with its SEL pin low, and gives a level where one
//! channel at its loudest is 1.0.
//!
//! **What it has is what the Sunsoft 5B, a cartridge chip of the Famicom, has** (the source below
//! describes that chip): no I/O ports (R14 and R15 are kept and read back, and drive nothing), and
//! the YM2149's 32-step envelope and 5-bit levels. The AY-3-8910's 16-step envelope, its other
//! DAC curve, SEL high and the I/O ports are not here yet.
//!
//! Every rule is from "Sunsoft 5B audio" on the NESdev Wiki, which rests on the YM2149 and
//! AY-3-8910 data sheets and on the forum's measurements of a 5B that it cites.

use forge_state::{StateIo, Stateful};

/// Input clocks per step of the generators. "Sunsoft 5B audio", "Tone": "the high/low state of
/// the square wave is toggled every 16 clocks" for a period of 1, with SEL low.
pub const CLOCKS_PER_STEP: u8 = 16;

/// The YM2149F's sound generators and registers.
#[derive(Clone, Debug)]
pub struct Ym2149 {
    /// R0 to R15, with the bits that each has.
    regs: [u8; 16],
    /// Input clocks since the last step, 0 to 15.
    prescale: u8,
    /// The three tone counters, and each square's level.
    tone_count: [u16; 3],
    tone_high: [bool; 3],
    /// The noise counter, the half of its period, and the 17-bit shift register.
    noise_count: u8,
    noise_half: bool,
    lfsr: u32,
    /// The envelope counter, its step (0 to 31) in the present ramp, whether it rises, and
    /// whether it holds.
    env_count: u16,
    env_step: u8,
    env_rising: bool,
    env_holding: bool,
    /// The level of each 5-bit output, from the DAC's curve. Not saved: made in [`Ym2149::new`].
    levels: [f32; 32],
    /// The mixed output, worked out when it can change: at a write, a step of the generators
    /// (every 16 clocks) and a state loaded. Between those, nothing that it depends on changes.
    level: f32,
}

impl Default for Ym2149 {
    fn default() -> Self {
        Self::new()
    }
}

/// The bits that each register has ("Internal audio registers").
const MASKS: [u8; 16] = [
    0xFF, 0x0F, 0xFF, 0x0F, 0xFF, 0x0F, 0x1F, 0xFF, 0x1F, 0x1F, 0x1F, 0xFF, 0xFF, 0x0F, 0xFF, 0xFF,
];

impl Ym2149 {
    /// The chip at power-on: registers 0, squares low, the envelope held at 0. The noise register
    /// starts as 1, as a shift register of 0 would never change. Both are our choices: the page
    /// does not say.
    #[must_use]
    pub fn new() -> Self {
        // "Output": a logarithmic DAC, 1.5 dB a step of the 5-bit level; 31 is the loudest.
        // "Envelope": levels 0 and 1 are both silent. Made from that formula, not copied.
        let levels = std::array::from_fn(|n| {
            if n < 2 { 0.0 } else { 10f32.powf(1.5 * (n as f32 - 31.0) / 20.0) }
        });
        Self {
            regs: [0; 16],
            prescale: 0,
            tone_count: [0; 3],
            tone_high: [false; 3],
            noise_count: 0,
            noise_half: false,
            lfsr: 1,
            env_count: 0,
            env_step: 31,
            env_rising: false,
            env_holding: true,
            levels,
            level: 0.0,
        }
        .mixed()
    }

    /// The same, with its output worked out.
    fn mixed(mut self) -> Self {
        self.level = self.mix();
        self
    }

    /// Writes register `reg` (0 to 15).
    pub fn write(&mut self, reg: u8, value: u8) {
        let reg = usize::from(reg & 0x0F);
        self.regs[reg] = value & MASKS[reg];
        if reg == 13 {
            // "Shape": "Writing register $0D resets the envelope". That its counter restarts too
            // is a guess.
            self.env_count = 0;
            self.env_step = 0;
            self.env_rising = value & 4 != 0;
            self.env_holding = false;
        }
        self.level = self.mix();
    }

    /// A register's value.
    #[must_use]
    pub fn read(&self, reg: u8) -> u8 {
        self.regs[usize::from(reg & 0x0F)]
    }

    /// One input clock.
    pub fn clock(&mut self) {
        self.prescale += 1;
        if self.prescale < CLOCKS_PER_STEP {
            return;
        }
        self.prescale = 0;
        // "Sound": each counter counts up until it is equal to or greater than its period, then
        // flips and restarts at 0, so a period of 0 is as 1. None of them ever stops.
        for ch in 0..3 {
            let period =
                (u16::from(self.regs[ch * 2 + 1]) << 8 | u16::from(self.regs[ch * 2])).max(1);
            self.tone_count[ch] += 1;
            if self.tone_count[ch] >= period {
                self.tone_count[ch] = 0;
                self.tone_high[ch] = !self.tone_high[ch];
            }
        }
        // "Noise": "a new random bit every 32 clocks" for a period of 1, from a 17-bit LFSR with
        // taps at bits 16 and 13.
        self.noise_count += 1;
        if self.noise_count >= self.regs[6].max(1) {
            self.noise_count = 0;
            self.noise_half = !self.noise_half;
            if !self.noise_half {
                let bit = (self.lfsr ^ self.lfsr >> 3) & 1;
                self.lfsr = self.lfsr >> 1 | bit << 16;
            }
        }
        // "Envelope", "Period": one step of the ramp every 16 × period clocks.
        let period = (u16::from(self.regs[12]) << 8 | u16::from(self.regs[11])).max(1);
        self.env_count += 1;
        if self.env_count >= period {
            self.env_count = 0;
            self.envelope_step();
        }
        self.level = self.mix();
    }

    /// One step of the envelope, as "Shape" has it: 32 steps a ramp; without "continue" it ends
    /// at 0; with "hold" it stays at the end of the ramp, flipped with "alternate"; else it starts
    /// a new ramp, in the other direction with "alternate".
    fn envelope_step(&mut self) {
        if self.env_holding {
            return;
        }
        if self.env_step < 31 {
            self.env_step += 1;
            return;
        }
        let shape = self.regs[13];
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

    /// The envelope's 5-bit level.
    #[must_use]
    pub fn envelope(&self) -> u8 {
        if self.env_rising { self.env_step } else { 31 - self.env_step }
    }

    /// The 5-bit level of channel `ch` (0 to 2) now.
    ///
    /// "Tone": with its tone and noise bits in R7 both 1, a channel is at its volume; with both 0
    /// the square AND the noise. R8 to R10: bit 4 takes the envelope, else bits 3-0, where 4-bit
    /// volume v is 5-bit level 2v + 1 and 0 is silent ("Envelope", the table).
    #[must_use]
    pub fn channel(&self, ch: usize) -> u8 {
        let mixer = self.regs[7];
        let tone = self.tone_high[ch] || mixer & (1 << ch) != 0;
        let noise = self.lfsr & 1 != 0 || mixer & (8 << ch) != 0;
        if !(tone && noise) {
            return 0;
        }
        let volume = self.regs[8 + ch];
        match (volume & 0x10 != 0, volume & 0x0F) {
            (true, _) => self.envelope(),
            (false, 0) => 0,
            (false, v) => v * 2 + 1,
        }
    }

    /// The three channels mixed: "The three output channels are mixed together linearly".
    /// One channel at level 31 is 1.0.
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
        self.env_step.state(io);
        self.env_rising.state(io);
        self.env_holding.state(io);
        if io.loading() {
            self.level = self.mix();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Clocks the chip `n` steps of 16 clocks.
    fn steps(ym: &mut Ym2149, n: usize) {
        for _ in 0..n * usize::from(CLOCKS_PER_STEP) {
            ym.clock();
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
            let bit = (lfsr ^ lfsr >> 3) & 1;
            lfsr = lfsr >> 1 | bit << 16;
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
}
