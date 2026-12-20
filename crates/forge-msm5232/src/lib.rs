//! OKI MSM5232: two groups of four voices, each a square wave at four octaves (the organ's 16, 8, 4
//! and 2 foot pipes) or noise, with an envelope that charges and discharges a capacitor.
//!
//! The registers are those of OKI's data sheet. The note table, the noise, the envelope's time
//! constants and the way its phases follow the registers were measured from outside, by writing
//! one register at a time to MAME's chip and looking at the sound: no emulator's source was read.
//! `README.md` has the measurements.
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Master clocks of one sample of [`Msm5232::step`].
pub const CLOCKS_PER_SAMPLE: u32 = 32;

/// The twelve notes' counts: the period of the counter's first bit, in clocks. The first note is the
/// last of the octave below.
const NOTES: [u32; 12] = [253, 478, 451, 426, 402, 379, 358, 338, 319, 301, 284, 268];
/// The first pitch code that plays noise.
const NOISE: u8 = 0x58;
/// A note's count runs at twice the master clock.
const TICKS: u32 = CLOCKS_PER_SAMPLE * 2;
/// Master clocks of one bit of the noise.
const NOISE_CLOCKS: u32 = 128;
/// The clock at which the envelopes were measured.
const MEASURED_CLOCK: f32 = 2_000_000.0;
/// The shortest attack's time constant, and those of the two rows of decays, in seconds for a farad
/// at that clock.
const ATTACK: f32 = 922.0;
const DECAY: [f32; 2] = [18_440.0, 107_050.0];
/// How many times each of eight codes doubles it.
const DOUBLINGS: [u32; 8] = [0, 1, 2, 3, 4, 5, 4, 5];
/// Where an attack turns into a decay when the envelope does not sustain.
const TURN: f32 = 0.8;
/// A level that is no longer heard.
const SILENCE: f32 = 1.0 / 65_536.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Phase {
    /// Charging; with sustain it stays there.
    Attack,
    /// Discharging while the key is held, without sustain.
    Decay,
    /// Discharging after it.
    #[default]
    Release,
}

#[derive(Clone, Copy, Debug, Default)]
struct Voice {
    /// The key and the pitch code as written.
    pitch: u8,
    /// Ticks left until the counter steps, and the counter whose bits are the outputs.
    left: u32,
    counter: u16,
    phase: Phase,
    level: f32,
}

/// How much of its way a capacitor goes in one sample, for each code.
#[derive(Clone, Copy, Debug, Default)]
struct Rates {
    attack: [f32; 8],
    decay: [f32; 16],
}

#[derive(Clone, Copy, Debug, Default)]
struct Group {
    attack: u8,
    decay: u8,
    control: u8,
}

impl Group {
    const fn sustains(self) -> bool {
        self.control & 0x10 != 0
    }
}

/// The chip.
#[derive(Clone, Debug)]
pub struct Msm5232 {
    voices: [Voice; 8],
    groups: [Group; 2],
    rates: [Rates; 8],
    noise: u32,
    noise_left: u32,
    /// The last sample of the solo pins.
    solo: [f32; 2],
}

/// `1 - exp(-x)` for a small `x`, the same on every platform.
fn share(x: f32) -> f32 {
    x * (1.0 - x * (0.5 - x * (1.0 / 6.0 - x / 24.0)))
}

/// The count of a pitch code's note, and the counter's bit that is its 16 foot output.
const fn note(code: u8) -> (u32, u32) {
    match code {
        0x57 => (13, 7),
        0x54..=0x56 => (NOTES[0], 1),
        _ => {
            let n = code as usize % 12;
            (NOTES[n], 7 + (n == 0) as u32 - code as u32 / 12)
        }
    }
}

impl Msm5232 {
    /// A chip at `clock` Hz with the voices' capacitors, in farads.
    #[must_use]
    pub fn new(clock: u32, capacitors: [f32; 8]) -> Self {
        let sample = CLOCKS_PER_SAMPLE as f32 / clock as f32;
        let scale = MEASURED_CLOCK / clock as f32;
        let rates = capacitors.map(|c| {
            let rate = |seconds: f32, code: usize| {
                share(sample / (seconds * c * scale * (1 << DOUBLINGS[code & 7]) as f32))
            };
            Rates {
                attack: std::array::from_fn(|i| rate(ATTACK, i)),
                decay: std::array::from_fn(|i| rate(DECAY[i >> 3], i)),
            }
        });
        let voice = Voice { left: 1, ..Voice::default() };
        Self {
            voices: [voice; 8],
            groups: [Group::default(); 2],
            rates,
            noise: 1,
            noise_left: NOISE_CLOCKS,
            solo: [0.0; 2],
        }
    }

    /// The reset pin: every key up, every envelope empty.
    pub fn reset(&mut self) {
        for v in &mut self.voices {
            *v = Voice { left: 1, ..Voice::default() };
        }
        self.groups = [Group::default(); 2];
        self.solo = [0.0; 2];
    }

    /// The solo pins in the last sample, from -1 to 1: the 16 and 8 foot outputs of the last voice
    /// while its key is down, without its envelope.
    #[must_use]
    pub const fn solo(&self) -> [f32; 2] {
        self.solo
    }

    /// The noise pin.
    #[must_use]
    pub const fn noise(&self) -> bool {
        self.noise & 1 != 0
    }

    /// Writes register `register`, 0 to 13: a voice's key (bit 7) and pitch, then for each group the
    /// attack, the decay, and the control, which has an output a bit and the sustain (bit 4).
    pub fn write(&mut self, register: u8, value: u8) {
        match register & 15 {
            r @ 0..=7 => {
                let v = &mut self.voices[usize::from(r)];
                v.pitch = value;
                v.phase = if value & 0x80 != 0 { Phase::Attack } else { Phase::Release };
            }
            r @ 8..=9 => self.groups[usize::from(r & 1)].attack = value & 7,
            r @ 10..=11 => self.groups[usize::from(r & 1)].decay = value & 15,
            r @ 12..=13 => {
                let g = usize::from(r & 1);
                self.groups[g].control = value;
                if self.groups[g].sustains() {
                    for v in &mut self.voices[g * 4..g * 4 + 4] {
                        if v.pitch & 0x80 != 0 {
                            v.phase = Phase::Attack;
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The next sample, [`CLOCKS_PER_SAMPLE`] clocks long: the 16, 8, 4 and 2 foot outputs of the
    /// first group, and of the second. A voice at full level swings from -1 to 1 on each.
    pub fn step(&mut self) -> [f32; 8] {
        let mut out = [0.0; 8];
        let mut edge = false;
        self.noise_left -= CLOCKS_PER_SAMPLE;
        if self.noise_left == 0 {
            self.noise_left = NOISE_CLOCKS;
            let before = self.noise & 1;
            let bit = (self.noise >> 13 ^ self.noise >> 16) & 1;
            self.noise = (self.noise << 1 | bit) & 0x1_FFFF;
            edge = before == 0 && bit == 1;
        }
        for (i, (v, rates)) in self.voices.iter_mut().zip(&self.rates).enumerate() {
            let group = self.groups[i / 4];
            v.charge(group, rates);
            let code = v.pitch & 0x7F;
            // How many of the sample's ticks each output is high.
            let mut high = [0u32; 4];
            if code >= NOISE {
                v.counter = v.counter.wrapping_add(u16::from(edge));
                let c = u32::from(v.counter);
                high = [c >> 2 & 1, c >> 1 & 1, c & 1, self.noise & 1].map(|b| b * TICKS);
            } else {
                let (count, bit) = note(code);
                let mut left = TICKS;
                loop {
                    let n = left.min(v.left);
                    for (foot, h) in high.iter_mut().enumerate() {
                        let bit = bit.saturating_sub(foot as u32);
                        *h += (u32::from(v.counter) >> bit & 1) * n;
                    }
                    v.left -= n;
                    left -= n;
                    if v.left == 0 {
                        v.left = count;
                        v.counter = v.counter.wrapping_add(1);
                    }
                    if left == 0 {
                        break;
                    }
                }
            }
            let square = |h: u32| h as f32 * (2.0 / TICKS as f32) - 1.0;
            if i == 7 {
                let sounds = v.pitch & 0x80 != 0;
                self.solo = [high[0], high[1]].map(|h| if sounds { square(h) } else { 0.0 });
            }
            if v.level == 0.0 {
                continue;
            }
            for (foot, h) in high.into_iter().enumerate() {
                if group.control >> foot & 1 != 0 {
                    out[i / 4 * 4 + foot] += v.level * square(h);
                }
            }
        }
        out
    }
}

impl Voice {
    #[inline]
    fn charge(&mut self, group: Group, rates: &Rates) {
        let decay = match self.phase {
            Phase::Attack => {
                self.level += (1.0 - self.level) * rates.attack[usize::from(group.attack)];
                if !group.sustains() && self.level >= TURN {
                    self.phase = Phase::Decay;
                }
                return;
            }
            Phase::Release if !group.sustains() => 0,
            Phase::Decay | Phase::Release => usize::from(group.decay),
        };
        self.level -= self.level * rates.decay[decay];
        if self.level < SILENCE {
            self.level = 0.0;
        }
    }
}

impl Stateful for Msm5232 {
    /// Section `5232`, version 1. The solo pins' sample is the next step's again.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"5232", 1, |io, _| {
            for v in &mut self.voices {
                v.pitch.state(io);
                v.left.state(io);
                v.counter.state(io);
                let mut phase = v.phase as u8;
                phase.state(io);
                v.phase = match phase {
                    0 => Phase::Attack,
                    1 => Phase::Decay,
                    _ => Phase::Release,
                };
                v.level.state(io);
            }
            for g in &mut self.groups {
                g.attack.state(io);
                g.decay.state(io);
                g.control.state(io);
            }
            self.noise.state(io);
            self.noise_left.state(io);
        });
        if io.loading() {
            for v in &mut self.voices {
                v.left = v.left.clamp(1, NOTES[1]);
                v.level = v.level.clamp(0.0, 1.0);
            }
            for g in &mut self.groups {
                g.attack &= 7;
                g.decay &= 15;
            }
            self.noise = (self.noise & 0x1_FFFF).max(1);
            let samples = NOISE_CLOCKS / CLOCKS_PER_SAMPLE;
            self.noise_left =
                (self.noise_left / CLOCKS_PER_SAMPLE).clamp(1, samples) * CLOCKS_PER_SAMPLE;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: u32 = 2_000_000;
    const RATE: f32 = CLOCK as f32 / CLOCKS_PER_SAMPLE as f32;

    fn chip() -> Msm5232 {
        Msm5232::new(CLOCK, [1e-6; 8])
    }

    /// The period of output `foot` in clocks, over many of them.
    fn period(code: u8, foot: usize) -> f32 {
        let mut m = chip();
        m.write(12, 0x1F);
        m.write(0, 0x80 | code);
        let (mut before, mut first, mut last, mut n) = (0.0, None, 0, 0u32);
        for i in 0..100_000u32 {
            let s = m.step()[foot];
            if before < 0.0 && s >= 0.0 {
                if first.is_none() {
                    first = Some(i);
                } else {
                    n += 1;
                }
                last = i;
            }
            before = s;
        }
        (last - first.unwrap()) as f32 * CLOCKS_PER_SAMPLE as f32 / n as f32
    }

    #[test]
    fn the_outputs_are_octaves_of_the_note_up_to_the_counters_first_bit() {
        // Measured: each code's periods on the 16, 8, 4 and 2 foot outputs.
        let measured = [
            (0x2F, [4288.0, 2144.0, 1072.0, 536.0]),
            (0x30, [4048.0, 2024.0, 1012.0, 506.0]),
            (0x47, [1072.0, 536.0, 268.0, 268.0]),
            (0x48, [1012.0, 506.0, 253.0, 253.0]),
            (0x49, [956.0, 478.0, 478.0, 478.0]),
            (0x54, [506.0, 253.0, 253.0, 253.0]),
            (0x57, [1664.0, 832.0, 416.0, 208.0]),
        ];
        for (code, periods) in measured {
            for (foot, want) in periods.into_iter().enumerate() {
                let got = period(code, foot);
                assert!((got - want).abs() < want * 4e-4, "{code:02X}/{foot}: {got} for {want}");
            }
        }
        assert!((period(0, 0) - 64_768.0).abs() < 60.0);
    }

    /// The level after `seconds`, read from a voice that plays.
    fn run(m: &mut Msm5232, seconds: f32) -> f32 {
        for _ in 0..(seconds * RATE) as u32 {
            m.step();
        }
        m.voices[0].level
    }

    #[test]
    fn a_key_charges_and_discharges_the_capacitor_in_the_measured_times() {
        // With sustain: 63% after one time constant, and it holds.
        for (code, ms) in [(0, 0.92), (3, 7.4), (5, 29.5), (6, 14.8), (7, 29.5)] {
            let mut m = chip();
            m.write(8, code);
            m.write(12, 0x11);
            m.write(0, 0xD0);
            let level = run(&mut m, ms / 1000.0);
            assert!((level - 0.632).abs() < 0.02, "{code}: {level}");
            assert!(run(&mut m, 0.5) > 0.999);
        }
        for (code, ms) in [(0, 18.44), (7, 590.1), (8, 107.05), (13, 3425.6)] {
            let mut m = chip();
            m.write(10, code);
            m.write(12, 0x11);
            m.write(0, 0xD0);
            run(&mut m, 0.1);
            m.write(0, 0x50);
            let level = run(&mut m, ms / 1000.0);
            assert!((level - 0.368).abs() < 0.005, "{code}: {level}");
        }
    }

    #[test]
    fn without_sustain_a_key_strikes_and_lets_go_at_once() {
        let mut m = chip();
        m.write(10, 5);
        m.write(12, 0x01);
        m.write(0, 0xD0);
        let mut top = 0f32;
        for _ in 0..1000 {
            m.step();
            top = top.max(m.voices[0].level);
        }
        assert!((0.8..0.81).contains(&top));
        // The same control again changes nothing, as a program that writes it all the time needs.
        m.write(12, 0x01);
        let held = run(&mut m, 0.1);
        assert!(held > 0.6 && held < top);
        m.write(0, 0x50);
        assert!(run(&mut m, 0.1) < 0.01);
    }

    #[test]
    fn a_control_written_during_an_attack_lets_it_go_on() {
        let mut m = chip();
        m.write(8, 5);
        m.write(10, 5);
        m.write(0, 0xD0);
        let mut top = 0f32;
        for _ in 0..40 {
            m.write(12, 0x01);
            top = top.max(run(&mut m, 0.002));
        }
        assert!(top > 0.79);
    }

    #[test]
    fn the_noise_is_a_17_bit_register_fed_by_bits_14_and_17() {
        let mut m = chip();
        m.write(12, 0x18);
        m.write(0, 0x80 | NOISE);
        let mut bits = Vec::new();
        for i in 0..40_000 {
            let s = m.step()[3];
            if i > 2000 && i % 4 == 0 {
                bits.push(s > 0.0);
            }
        }
        assert!((17..bits.len()).all(|i| bits[i] == (bits[i - 14] ^ bits[i - 17])));
    }

    #[test]
    fn a_saved_chip_goes_on_the_same() {
        let mut a = chip();
        a.write(12, 0x1F);
        a.write(13, 0x05);
        a.write(0, 0xA4);
        a.write(5, 0xD8);
        for _ in 0..777 {
            a.step();
        }
        let mut io = StateIo::save();
        a.state(&mut io);
        let mut b = chip();
        let mut io = StateIo::load(io.into_bytes());
        b.state(&mut io);
        assert_eq!(io.failed(), None);
        assert!((0..2000).all(|_| a.step() == b.step()));
    }
}
