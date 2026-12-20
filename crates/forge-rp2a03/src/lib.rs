//! The sound generators of the Ricoh RP2A03: two pulses, a triangle, noise and the delta
//! modulation channel, with their frame counter and the chip's uneven mixing.
//!
//! The chip's processor is `forge-6502`'s `Variant::Ricoh2A03`. A machine counts its cycles, calls
//! [`Apu::run`] for those that have passed before each access to $4000-$4017, and gets the
//! output as levels held for a number of cycles. Nothing is computed between two changes of the
//! output, so quiet channels cost almost nothing.
//!
//! Written from the public documentation of the NESdev wiki ("APU" and its pages on each
//! channel, the frame counter and the mixer), facts only.
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Length counter values by the five bits written.
const LENGTHS: [u8; 32] = [
    10, 254, 20, 2, 40, 4, 80, 6, 160, 8, 60, 10, 14, 12, 26, 14, 12, 16, 24, 18, 48, 20, 96, 22,
    192, 24, 72, 26, 16, 28, 32, 30,
];
/// The pulses' four duty cycles, a bit for each of eight steps.
const DUTY: [u8; 4] = [0b0000_0010, 0b0000_0110, 0b0001_1110, 0b1111_1001];
/// The noise's periods in CPU cycles (NTSC).
const NOISE_PERIODS: [u16; 16] =
    [4, 8, 16, 32, 64, 96, 128, 160, 202, 254, 380, 508, 762, 1016, 2034, 4068];
/// The delta modulation channel's periods in CPU cycles (NTSC).
const DMC_PERIODS: [u16; 16] =
    [428, 380, 340, 320, 286, 254, 226, 214, 190, 160, 142, 128, 106, 84, 72, 54];
/// The frame counter's steps: CPU cycles from its reset, and whether lengths and sweeps step too.
const FOUR_STEPS: [(u32, bool); 4] =
    [(7_457, false), (14_913, true), (22_371, false), (29_829, true)];
const FIVE_STEPS: [(u32, bool); 4] =
    [(7_457, false), (14_913, true), (22_371, false), (37_281, true)];

/// A volume envelope.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Envelope {
    /// The register: bit 5 loops, bit 4 makes the low four bits the volume itself.
    control: u8,
    start: bool,
    divider: u8,
    decay: u8,
}

impl Envelope {
    fn step(&mut self) {
        if self.start {
            self.start = false;
            self.decay = 15;
            self.divider = self.control & 15;
        } else if self.divider > 0 {
            self.divider -= 1;
        } else {
            self.divider = self.control & 15;
            if self.decay > 0 {
                self.decay -= 1;
            } else if self.control & 0x20 != 0 {
                self.decay = 15;
            }
        }
    }

    fn volume(&self) -> u8 {
        if self.control & 0x10 != 0 { self.control & 15 } else { self.decay }
    }
}

/// A countdown that reloads: `left` cycles to its next step.
#[inline(always)]
fn pass(left: &mut u32, period: u32, cycles: u32) -> u32 {
    if cycles < *left {
        *left -= cycles;
        return 0;
    }
    let over = cycles - *left;
    *left = period - over % period;
    1 + over / period
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pulse {
    envelope: Envelope,
    sweep: u8,
    sweep_reload: bool,
    sweep_divider: u8,
    timer: u16,
    left: u32,
    step: u8,
    length: u8,
    /// The first pulse subtracts one more in a sweep down.
    first: bool,
}

impl Pulse {
    fn period(&self) -> u32 {
        (u32::from(self.timer) + 1) * 2
    }

    fn target(&self) -> u16 {
        let change = self.timer >> (self.sweep & 7);
        if self.sweep & 8 != 0 {
            self.timer.saturating_sub(change + u16::from(self.first))
        } else {
            self.timer + change
        }
    }

    /// Its volume while the duty cycle is high, 0 when it cannot be heard.
    fn volume(&self) -> u8 {
        if self.length == 0 || self.timer < 8 || self.target() > 0x7FF {
            0
        } else {
            self.envelope.volume()
        }
    }

    fn output(&self) -> u8 {
        if DUTY[usize::from(self.envelope.control >> 6)] >> self.step & 1 != 0 {
            self.volume()
        } else {
            0
        }
    }

    fn step_sweep(&mut self) {
        if self.sweep_divider == 0
            && self.sweep & 0x80 != 0
            && self.sweep & 7 != 0
            && self.timer >= 8
        {
            let to = self.target();
            if to <= 0x7FF {
                self.timer = to;
            }
        }
        if self.sweep_divider == 0 || self.sweep_reload {
            self.sweep_divider = self.sweep >> 4 & 7;
            self.sweep_reload = false;
        } else {
            self.sweep_divider -= 1;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Triangle {
    /// Bit 7 holds both counters; the rest reloads the linear one.
    control: u8,
    linear: u8,
    reload: bool,
    timer: u16,
    left: u32,
    step: u8,
    length: u8,
}

impl Triangle {
    /// Whether its sequence runs. Below a period of 2 it is far above hearing: it holds its middle.
    fn runs(&self) -> bool {
        self.length > 0 && self.linear > 0 && self.timer >= 2
    }

    fn output(&self) -> f32 {
        if self.length > 0 && self.linear > 0 && self.timer < 2 {
            return 7.5;
        }
        f32::from(if self.step < 16 { 15 - self.step } else { self.step - 16 })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Noise {
    envelope: Envelope,
    /// Bit 7 is the short sequence, the low four bits the period.
    control: u8,
    left: u32,
    shift: u16,
    length: u8,
}

impl Noise {
    fn period(&self) -> u32 {
        u32::from(NOISE_PERIODS[usize::from(self.control & 15)])
    }

    fn volume(&self) -> u8 {
        if self.length == 0 { 0 } else { self.envelope.volume() }
    }

    fn step(&mut self) {
        let tap = if self.control & 0x80 != 0 { 6 } else { 1 };
        let bit = (self.shift ^ self.shift >> tap) & 1;
        self.shift = self.shift >> 1 | bit << 14;
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Dmc {
    /// Bit 7 enables its interrupt, bit 6 loops, the low four bits are the rate.
    control: u8,
    level: u8,
    start: u8,
    count: u8,
    address: u16,
    bytes: u16,
    buffer: Option<u8>,
    shift: u8,
    bits: u8,
    silent: bool,
    left: u32,
    irq: bool,
}

impl Dmc {
    fn period(&self) -> u32 {
        u32::from(DMC_PERIODS[usize::from(self.control & 15)])
    }

    fn restart(&mut self) {
        self.address = 0xC000 | u16::from(self.start) << 6;
        self.bytes = u16::from(self.count) << 4 | 1;
    }

    fn fill(&mut self, read: &mut impl FnMut(u16) -> u8) {
        if self.buffer.is_none() && self.bytes > 0 {
            self.buffer = Some(read(self.address));
            self.address = self.address.checked_add(1).unwrap_or(0x8000);
            self.bytes -= 1;
            if self.bytes == 0 {
                if self.control & 0x40 != 0 {
                    self.restart();
                } else if self.control & 0x80 != 0 {
                    self.irq = true;
                }
            }
        }
    }

    fn step(&mut self, read: &mut impl FnMut(u16) -> u8) {
        if !self.silent {
            if self.shift & 1 != 0 {
                if self.level <= 125 {
                    self.level += 2;
                }
            } else if self.level >= 2 {
                self.level -= 2;
            }
        }
        self.shift >>= 1;
        self.bits = self.bits.saturating_sub(1);
        if self.bits == 0 {
            self.bits = 8;
            match self.buffer.take() {
                Some(b) => (self.shift, self.silent) = (b, false),
                None => self.silent = true,
            }
            self.fill(read);
        }
    }
}

/// The sound generators.
#[derive(Clone, Debug, PartialEq)]
pub struct Apu {
    pulses: [Pulse; 2],
    triangle: Triangle,
    noise: Noise,
    dmc: Dmc,
    /// $4015's low five bits.
    enabled: u8,
    /// $4017's top two bits.
    frame_mode: u8,
    /// Cycles since the frame counter's reset, and its next step.
    frame_at: u32,
    frame_step: u8,
    frame_irq: bool,
    level: f32,
}

impl Default for Apu {
    fn default() -> Self {
        Self::new()
    }
}

impl Apu {
    /// The generators after the chip's reset: silent.
    #[must_use]
    pub fn new() -> Self {
        let pulse = |first| Pulse { first, left: 2, ..Pulse::default() };
        let mut apu = Self {
            pulses: [pulse(true), pulse(false)],
            // Its sequence starts where it is 0, so that a chip that never uses it is silent.
            triangle: Triangle { left: 1, step: 15, ..Triangle::default() },
            noise: Noise { shift: 1, left: 4, ..Noise::default() },
            dmc: Dmc { bits: 8, silent: true, left: 428, ..Dmc::default() },
            enabled: 0,
            frame_mode: 0,
            frame_at: 0,
            frame_step: 0,
            frame_irq: false,
            level: 0.0,
        };
        apu.level = apu.mix();
        apu
    }

    /// The `/IRQ` line: true while the frame counter or the delta channel asks for an interrupt.
    #[must_use]
    pub fn irq(&self) -> bool {
        self.frame_irq || self.dmc.irq
    }

    /// Whether [`Self::irq`] may rise by itself. A machine that finds it false does not have to run
    /// the generators before it looks at the line.
    #[must_use]
    pub fn irq_enabled(&self) -> bool {
        self.frame_mode == 0 || self.dmc.control & 0x80 != 0
    }

    /// A read of $4015, which ends the frame counter's interrupt.
    pub fn read_status(&mut self) -> u8 {
        let mut v = 0;
        for (i, length) in
            [self.pulses[0].length, self.pulses[1].length, self.triangle.length, self.noise.length]
                .into_iter()
                .enumerate()
        {
            v |= u8::from(length > 0) << i;
        }
        v |= u8::from(self.dmc.bytes > 0) << 4;
        v |= u8::from(self.frame_irq) << 6 | u8::from(self.dmc.irq) << 7;
        self.frame_irq = false;
        v
    }

    /// A write to $4000-$4017, after [`Self::run`] for the cycles before it. Other addresses of
    /// the range are not the generators'.
    pub fn write(&mut self, address: u16, value: u8, read: &mut impl FnMut(u16) -> u8) {
        let length = LENGTHS[usize::from(value >> 3)];
        let on = |bit: u8, enabled: u8| enabled >> bit & 1 != 0;
        match address & 0x1F {
            r @ 0..=7 => {
                let n = usize::from(r >> 2);
                let p = &mut self.pulses[n];
                match r & 3 {
                    0 => p.envelope.control = value,
                    1 => {
                        p.sweep = value;
                        p.sweep_reload = true;
                    }
                    2 => p.timer = p.timer & 0x700 | u16::from(value),
                    _ => {
                        p.timer = p.timer & 0xFF | u16::from(value & 7) << 8;
                        p.step = 0;
                        p.envelope.start = true;
                        if on(n as u8, self.enabled) {
                            p.length = length;
                        }
                    }
                }
            }
            0x08 => self.triangle.control = value,
            0x0A => self.triangle.timer = self.triangle.timer & 0x700 | u16::from(value),
            0x0B => {
                self.triangle.timer = self.triangle.timer & 0xFF | u16::from(value & 7) << 8;
                self.triangle.reload = true;
                if on(2, self.enabled) {
                    self.triangle.length = length;
                }
            }
            0x0C => self.noise.envelope.control = value,
            0x0E => self.noise.control = value,
            0x0F => {
                self.noise.envelope.start = true;
                if on(3, self.enabled) {
                    self.noise.length = length;
                }
            }
            0x10 => {
                self.dmc.control = value;
                self.dmc.irq &= value & 0x80 != 0;
            }
            0x11 => self.dmc.level = value & 0x7F,
            0x12 => self.dmc.start = value,
            0x13 => self.dmc.count = value,
            0x15 => {
                self.enabled = value & 0x1F;
                let [a, b] = &mut self.pulses;
                let lengths = [
                    &mut a.length,
                    &mut b.length,
                    &mut self.triangle.length,
                    &mut self.noise.length,
                ];
                for (i, length) in lengths.into_iter().enumerate() {
                    if !on(i as u8, value) {
                        *length = 0;
                    }
                }
                self.dmc.irq = false;
                if !on(4, value) {
                    self.dmc.bytes = 0;
                } else if self.dmc.bytes == 0 {
                    self.dmc.restart();
                    self.dmc.fill(read);
                }
            }
            0x17 => {
                self.frame_mode = value & 0xC0;
                self.frame_at = 0;
                self.frame_step = 0;
                self.frame_irq &= value & 0x40 == 0;
                if value & 0x80 != 0 {
                    self.step_frame(true);
                }
            }
            _ => {}
        }
        self.level = self.mix();
    }

    /// The frame counter's next step.
    fn frame_end(&self) -> (u32, bool) {
        let steps = if self.frame_mode & 0x80 != 0 { &FIVE_STEPS } else { &FOUR_STEPS };
        steps[usize::from(self.frame_step & 3)]
    }

    fn step_frame(&mut self, half: bool) {
        for p in &mut self.pulses {
            p.envelope.step();
        }
        self.noise.envelope.step();
        let t = &mut self.triangle;
        if t.reload {
            t.linear = t.control & 0x7F;
        } else {
            t.linear = t.linear.saturating_sub(1);
        }
        t.reload &= t.control & 0x80 != 0;
        if half {
            for p in &mut self.pulses {
                if p.envelope.control & 0x20 == 0 {
                    p.length = p.length.saturating_sub(1);
                }
                p.step_sweep();
            }
            if t.control & 0x80 == 0 {
                t.length = t.length.saturating_sub(1);
            }
            if self.noise.envelope.control & 0x20 == 0 {
                self.noise.length = self.noise.length.saturating_sub(1);
            }
        }
    }

    /// The mixer's output, 0 to about 1: the pulses share one resistor network, the others
    /// another.
    fn mix(&self) -> f32 {
        let p = f32::from(self.pulses[0].output() + self.pulses[1].output());
        let pulse = if p > 0.0 { 95.88 / (8_128.0 / p + 100.0) } else { 0.0 };
        let noise = if self.noise.shift & 1 == 0 { self.noise.volume() } else { 0 };
        let t = self.triangle.output() / 8_227.0
            + f32::from(noise) / 12_241.0
            + f32::from(self.dmc.level) / 22_638.0;
        pulse + if t > 0.0 { 159.79 / (1.0 / t + 100.0) } else { 0.0 }
    }

    /// Passes `cycles` CPU cycles. `hold` gets each output level, 0 to about 1, and for how many
    /// cycles it lasts; `read` is the delta channel's memory.
    pub fn run(
        &mut self,
        mut cycles: u32,
        read: &mut impl FnMut(u16) -> u8,
        hold: &mut impl FnMut(f32, u32),
    ) {
        while cycles > 0 {
            let (frame_end, half) = self.frame_end();
            // To the next thing that could change the output.
            let mut n = cycles.min(frame_end - self.frame_at);
            for p in &self.pulses {
                if p.volume() > 0 {
                    n = n.min(p.left);
                }
            }
            if self.triangle.runs() {
                n = n.min(self.triangle.left);
            }
            if self.noise.volume() > 0 {
                n = n.min(self.noise.left);
            }
            if !self.dmc.silent || self.dmc.bytes > 0 || self.dmc.buffer.is_some() {
                n = n.min(self.dmc.left);
            }
            hold(self.level, n);
            cycles -= n;
            let mut changed = false;
            for p in &mut self.pulses {
                let period = p.period();
                let k = pass(&mut p.left, period, n);
                // The sequence runs down.
                p.step = (p.step as u32).wrapping_sub(k) as u8 & 7;
                changed |= k > 0;
            }
            let t = &mut self.triangle;
            let k = pass(&mut t.left, u32::from(t.timer) + 1, n);
            if k > 0 && t.runs() {
                t.step = (u32::from(t.step) + k) as u8 & 31;
                changed = true;
            }
            let period = self.noise.period();
            for _ in 0..pass(&mut self.noise.left, period, n) {
                self.noise.step();
                changed = true;
            }
            let period = self.dmc.period();
            for _ in 0..pass(&mut self.dmc.left, period, n) {
                self.dmc.step(read);
                changed = true;
            }
            self.frame_at += n;
            if self.frame_at == frame_end {
                self.step_frame(half);
                self.frame_step += 1;
                if self.frame_step == 4 {
                    self.frame_step = 0;
                    self.frame_at = 0;
                    self.frame_irq |= self.frame_mode == 0;
                }
                changed = true;
            }
            if changed {
                self.level = self.mix();
            }
        }
    }
}

impl Stateful for Envelope {
    fn state(&mut self, io: &mut StateIo) {
        self.control.state(io);
        self.start.state(io);
        self.divider.state(io);
        self.decay.state(io);
    }
}

impl Stateful for Apu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"2A03", 1, |io, _| {
            for p in &mut self.pulses {
                p.envelope.state(io);
                p.sweep.state(io);
                p.sweep_reload.state(io);
                p.sweep_divider.state(io);
                p.timer.state(io);
                p.left.state(io);
                p.step.state(io);
                p.length.state(io);
            }
            let t = &mut self.triangle;
            t.control.state(io);
            t.linear.state(io);
            t.reload.state(io);
            t.timer.state(io);
            t.left.state(io);
            t.step.state(io);
            t.length.state(io);
            let n = &mut self.noise;
            n.envelope.state(io);
            n.control.state(io);
            n.left.state(io);
            n.shift.state(io);
            n.length.state(io);
            let d = &mut self.dmc;
            d.control.state(io);
            d.level.state(io);
            d.start.state(io);
            d.count.state(io);
            d.address.state(io);
            d.bytes.state(io);
            d.buffer.state(io);
            d.shift.state(io);
            d.bits.state(io);
            d.silent.state(io);
            d.left.state(io);
            d.irq.state(io);
            self.enabled.state(io);
            self.frame_mode.state(io);
            self.frame_at.state(io);
            self.frame_step.state(io);
            self.frame_irq.state(io);
        });
        if io.loading() {
            for p in &mut self.pulses {
                p.timer &= 0x7FF;
                p.left = p.left.max(1);
            }
            self.triangle.timer &= 0x7FF;
            for left in [&mut self.triangle.left, &mut self.noise.left, &mut self.dmc.left] {
                *left = (*left).max(1);
            }
            self.frame_step &= 3;
            self.frame_at = self.frame_at.min(self.frame_end().0 - 1);
            self.level = self.mix();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes the registers given, then runs and returns the level of each cycle.
    fn play(writes: &[(u16, u8)], cycles: u32) -> Vec<f32> {
        let mut apu = Apu::new();
        for &(a, v) in writes {
            apu.write(a, v, &mut |_| 0x55);
        }
        let mut out = Vec::new();
        apu.run(cycles, &mut |_| 0x55, &mut |l, n| out.extend(std::iter::repeat_n(l, n as usize)));
        out
    }

    /// Cycles between rising edges after the first few.
    fn period(s: &[f32]) -> usize {
        let lo = s.iter().copied().fold(f32::MAX, f32::min);
        let hi = s.iter().copied().fold(f32::MIN, f32::max);
        let mid = (lo + hi) / 2.0;
        let edges: Vec<usize> = (1..s.len()).filter(|&i| s[i - 1] <= mid && s[i] > mid).collect();
        edges[3] - edges[2]
    }

    #[test]
    fn a_pulse_sounds_at_a_sixteenth_of_the_clock_over_its_timer() {
        let s = play(&[(0x4015, 1), (0x4000, 0xBF), (0x4002, 0xFD), (0x4003, 0x08)], 60_000);
        assert_eq!(period(&s), 16 * 254);
        let high = s[10_000..10_000 + 16 * 254].iter().filter(|&&v| v > 0.05).count();
        assert_eq!(high, 8 * 254);
    }

    #[test]
    fn a_triangle_is_an_octave_below_a_pulse() {
        let s = play(
            &[(0x4015, 4), (0x4008, 0xFF), (0x400A, 0xFD), (0x400B, 0x08), (0x4017, 0x80)],
            60_000,
        );
        assert_eq!(period(&s), 32 * 254);
    }

    #[test]
    fn the_noise_steps_at_the_listed_cycles_and_its_short_sequence_has_93_steps() {
        let s = play(&[(0x4015, 8), (0x400C, 0x3F), (0x400E, 0x84), (0x400F, 0x08)], 93 * 64 * 3);
        let s = &s[64..];
        let runs = (1..s.len()).filter(|&i| s[i] != s[i - 1]).map(|i| i % 64).collect::<Vec<_>>();
        assert!(runs.windows(2).all(|w| w[0] == w[1]));
        assert!(s[..93 * 64].iter().zip(&s[93 * 64..]).all(|(a, b)| a == b));
    }

    #[test]
    fn the_length_counter_silences_a_channel() {
        // Length 10 half frames, decay off.
        let s = play(&[(0x4015, 1), (0x4000, 0x9F), (0x4002, 0xFD), (0x4003, 0x00)], 200_000);
        assert!(s[100_000..120_000].iter().any(|&v| v > 0.05));
        let end = s[170_000];
        assert!(s[170_000..].iter().all(|&v| v == end));
    }

    #[test]
    fn the_delta_level_is_a_dac_and_its_samples_come_from_memory() {
        let mut apu = Apu::new();
        apu.write(0x4011, 0x40, &mut |_| 0);
        let low = apu.level;
        apu.write(0x4011, 0x7F, &mut |_| 0);
        assert!(apu.level > low);
        let mut asked = Vec::new();
        apu.write(0x4010, 0x0F, &mut |_| 0);
        apu.write(0x4012, 0x01, &mut |_| 0);
        apu.write(0x4013, 0x00, &mut |_| 0);
        apu.write(0x4015, 0x10, &mut |a| {
            asked.push(a);
            0
        });
        assert_eq!(asked, [0xC040]);
        apu.run(54 * 20, &mut |_| 0, &mut |_, _| {});
        assert!(apu.level < low * 2.0 && apu.dmc.level < 0x7F);
    }

    #[test]
    fn the_frame_counter_interrupts_only_in_its_four_step_mode() {
        for (mode, irq) in [(0x00, true), (0x40, false), (0x80, false)] {
            let mut apu = Apu::new();
            apu.write(0x4017, mode, &mut |_| 0);
            assert_eq!(apu.irq_enabled(), irq);
            apu.run(40_000, &mut |_| 0, &mut |_, _| {});
            assert_eq!(apu.irq(), irq);
            assert_eq!(apu.read_status() & 0x40 != 0, irq);
            assert!(!apu.irq());
        }
    }

    #[test]
    fn running_in_pieces_gives_the_same_sound() {
        let writes = [
            (0x4015, 0x0F),
            (0x4000, 0x8A),
            (0x4001, 0x9A),
            (0x4002, 0x40),
            (0x4003, 0x09),
            (0x4008, 0x90),
            (0x400A, 0x80),
            (0x400B, 0x08),
            (0x400C, 0x04),
            (0x400E, 0x03),
            (0x400F, 0x08),
        ];
        let whole = play(&writes, 90_000);
        let mut apu = Apu::new();
        for (a, v) in writes {
            apu.write(a, v, &mut |_| 0);
        }
        let mut out = Vec::new();
        let mut k = 1;
        while out.len() < 90_000 {
            let n = (k * 37 % 511 + 1).min(90_000 - out.len() as u32);
            apu.run(n, &mut |_| 0, &mut |l, n| out.extend(std::iter::repeat_n(l, n as usize)));
            k += 1;
            if k == 200 {
                let mut io = StateIo::save();
                apu.state(&mut io);
                apu = Apu::new();
                let mut io = StateIo::load(io.into_bytes());
                apu.state(&mut io);
                assert_eq!(io.failed(), None);
            }
        }
        assert!(whole == out);
    }
}
