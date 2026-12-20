//! The Philips SAA1099 stereo sound generator: six tones, two noises and two envelopes.
//!
//! What it rests on is listed in the crate's `README.md`. A machine writes the register address
//! ([`Saa1099::write_address`]) and the data ([`Saa1099::write_data`]), and takes one stereo
//! sample every [`CLOCKS_PER_SAMPLE`] clocks with [`Saa1099::step`].
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Input clocks between two samples.
pub const CLOCKS_PER_SAMPLE: u32 = 128;

/// One channel at full amplitude, in a sample's units; six of them stay within `i16`.
const FULL: i32 = 5_400;

/// One tone generator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tone {
    /// Progress through the half period, in steps of `2^octave` a sample.
    count: u32,
    /// Whether the square wave is high.
    high: bool,
}

/// One envelope generator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Envelope {
    /// Place in the shape, 0 to 31: two ramps of 16 steps.
    place: u8,
    /// The shape has ended.
    ended: bool,
}

/// The chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saa1099 {
    /// The registers as written.
    regs: [u8; 32],
    address: u8,
    tones: [Tone; 6],
    /// Each noise generator's shift register.
    noise: [u32; 2],
    envelopes: [Envelope; 2],
    /// Samples made, for the noise generators' clocks.
    samples: u32,
}

impl Default for Saa1099 {
    fn default() -> Self {
        Self::new()
    }
}

impl Saa1099 {
    /// A silent chip.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            regs: [0; 32],
            address: 0,
            tones: [Tone { count: 0, high: false }; 6],
            noise: [0x3_FFFF; 2],
            envelopes: [Envelope { place: 0, ended: false }; 2],
            samples: 0,
        }
    }

    /// Selects a register. An envelope set to the external clock steps when its register is
    /// selected.
    pub fn write_address(&mut self, address: u8) {
        self.address = address & 0x1F;
        if let Some(n @ 0..=1) = self.address.checked_sub(0x18).map(usize::from)
            && self.regs[0x18 + n] & 0x20 != 0
        {
            self.step_envelope(n);
        }
    }

    /// Writes the selected register.
    pub fn write_data(&mut self, value: u8) {
        let address = usize::from(self.address);
        self.regs[address] = value;
        match address {
            0x18 | 0x19 => self.envelopes[address - 0x18] = Envelope::default(),
            // Bit 1 holds every generator at its start.
            0x1C if value & 2 != 0 => self.tones = Default::default(),
            _ => {}
        }
    }

    /// One step of envelope `n`: two at the coarse resolution.
    fn step_envelope(&mut self, n: usize) {
        let control = self.regs[0x18 + n];
        let envelope = &mut self.envelopes[n];
        if control & 0x80 == 0 || envelope.ended {
            return;
        }
        envelope.place += if control & 0x10 != 0 { 2 } else { 1 };
        let triangle = matches!(control >> 1 & 7, 4 | 5);
        if envelope.place >= if triangle { 32 } else { 16 } {
            envelope.place = 0;
            // The shapes with an even number play once.
            envelope.ended = control & 2 == 0;
        }
    }

    /// The level of envelope `n`, 0 to 15, for the left and the right output.
    fn envelope(&self, n: usize) -> (i32, i32) {
        let control = self.regs[0x18 + n];
        let Envelope { place, ended } = self.envelopes[n];
        let place = i32::from(place);
        let level = match control >> 1 & 7 {
            0 => 0,
            1 => 15,
            _ if ended => 0,
            2 | 3 => 15 - place,
            4 | 5 => {
                if place < 16 {
                    place
                } else {
                    31 - place
                }
            }
            _ => place,
        };
        let level = if control & 0x10 != 0 { level & !1 } else { level };
        (level, if control & 1 != 0 { 15 - level } else { level })
    }

    /// Moves every tone on by a sample, and what hangs on them: the noises and envelopes.
    fn step_tones(&mut self) {
        for ch in 0..6 {
            let octave = self.regs[0x10 + ch / 2] >> (ch % 2 * 4) & 7;
            let half = 2 * (511 - u32::from(self.regs[8 + ch]));
            let tone = &mut self.tones[ch];
            tone.count += 1 << octave;
            if tone.count < half {
                continue;
            }
            tone.count -= half;
            tone.high = !tone.high;
            let n = ch / 3;
            if ch % 3 == 0 && self.regs[0x16] >> (n * 4) & 3 == 3 {
                self.step_noise(n);
            }
            if ch % 3 == 1 && self.regs[0x18 + n] & 0x20 == 0 {
                self.step_envelope(n);
            }
        }
    }

    fn step_noise(&mut self, n: usize) {
        let r = self.noise[n];
        let bit = (r >> 17 ^ r >> 10) & 1;
        self.noise[n] = (r << 1 | bit) & 0x3_FFFF;
    }

    /// Makes one stereo sample.
    pub fn step(&mut self) -> (i16, i16) {
        if self.regs[0x1C] & 2 == 0 {
            self.step_tones();
        }
        self.samples = self.samples.wrapping_add(1);
        for n in 0..2 {
            // 31.25, 15.6 or 7.8 kHz.
            let rate = self.regs[0x16] >> (n * 4) & 3;
            if rate != 3 && self.samples & ((2 << rate) - 1) == 0 {
                self.step_noise(n);
            }
        }
        if self.regs[0x1C] & 1 == 0 {
            return (0, 0);
        }
        let (mut left, mut right) = (0, 0);
        for ch in 0..6 {
            let (tone_on, noise_on) =
                (self.regs[0x14] >> ch & 1 != 0, self.regs[0x15] >> ch & 1 != 0);
            let (tone, noise) = (self.tones[ch].high, self.noise[ch / 3] & 1 != 0);
            // Halves of the amplitude.
            let wave = match (tone_on, noise_on) {
                (true, false) => 2 * i32::from(tone),
                (false, true) => 2 * i32::from(noise),
                (true, true) => {
                    if tone {
                        2 - i32::from(noise)
                    } else {
                        0
                    }
                }
                (false, false) => continue,
            };
            let amplitude = self.regs[ch];
            let (mut l, mut r) = (i32::from(amplitude & 0xF) * 16, i32::from(amplitude >> 4) * 16);
            if ch % 3 == 2 && self.regs[0x18 + ch / 3] & 0x80 != 0 {
                let (by_l, by_r) = self.envelope(ch / 3);
                l = i32::from(amplitude & 0xE) * by_l;
                r = i32::from(amplitude >> 4 & 0xE) * by_r;
            }
            left += l * wave;
            right += r * wave;
        }
        ((left * FULL / 480) as i16, (right * FULL / 480) as i16)
    }
}

impl Stateful for Saa1099 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"1099", 1, |io, _| {
            io.bytes(&mut self.regs);
            self.address.state(io);
            for tone in &mut self.tones {
                tone.count.state(io);
                tone.high.state(io);
            }
            self.noise.state(io);
            for envelope in &mut self.envelopes {
                envelope.place.state(io);
                envelope.ended.state(io);
            }
            self.samples.state(io);
            if io.loading() {
                self.address &= 0x1F;
                for envelope in &mut self.envelopes {
                    envelope.place &= 0x1F;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chip(writes: &[(u8, u8)]) -> Saa1099 {
        let mut chip = Saa1099::new();
        for &(address, value) in writes {
            chip.write_address(address);
            chip.write_data(value);
        }
        chip
    }

    /// Rises of the left output in a second at 8 MHz.
    fn rises(chip: &mut Saa1099) -> usize {
        let mut last = 0;
        (0..62_500)
            .filter(|_| {
                let now = chip.step().0;
                let rose = now > last;
                last = now;
                rose
            })
            .count()
    }

    #[test]
    fn a_tone_has_the_data_sheets_frequency() {
        for (n, octave, hertz) in [(0u8, 4u8, 489usize), (255, 0, 61), (132, 5, 1_319)] {
            let mut chip = chip(&[(0, 0x0F), (8, n), (0x10, octave), (0x14, 1), (0x1C, 1)]);
            assert!(rises(&mut chip).abs_diff(hertz) <= 1, "n {n} octave {octave}");
        }
    }

    #[test]
    fn each_side_has_its_own_amplitude_and_the_enable_bit_silences_both() {
        let mut chip = chip(&[(0, 0x5F), (8, 0), (0x10, 7), (0x14, 1), (0x1C, 1)]);
        let peak = (0..100).map(|_| chip.step()).max().unwrap_or_default();
        assert_eq!(peak, ((FULL * 15 / 15) as i16, (FULL * 5 / 15) as i16));
        chip.write_address(0x1C);
        chip.write_data(0);
        assert_eq!((0..100).map(|_| chip.step()).max(), Some((0, 0)));
    }

    #[test]
    fn a_single_decay_ends_in_silence() {
        let mut chip = chip(&[
            (2, 0xEE),
            (9, 0),
            (10, 0),
            (0x10, 0x70),
            (0x11, 7),
            (0x14, 4),
            (0x18, 0x84),
            (0x1C, 1),
        ]);
        let early = (0..16).map(|_| chip.step().0).max();
        let late = (0..400).map(|_| chip.step().0).skip(300).max();
        assert!(early > Some(4_000));
        assert_eq!(late, Some(0));
    }

    #[test]
    fn noise_takes_both_values_and_repeats_only_after_a_long_time() {
        let mut chip = chip(&[(0, 0x0F), (0x15, 1), (0x16, 0), (0x1C, 1)]);
        let bits: Vec<bool> = (0..4_096).map(|_| chip.step().0 != 0).collect();
        let ones = bits.iter().filter(|&&b| b).count();
        assert!((1_500..2_600).contains(&ones), "{ones}");
        assert_ne!(bits[..1_000], bits[1_000..2_000]);
    }

    #[test]
    fn a_state_round_trip_goes_on_alike() {
        let mut a = chip(&[(0, 0x77), (8, 40), (0x10, 5), (0x14, 1), (0x15, 1), (0x1C, 1)]);
        for _ in 0..1_234 {
            a.step();
        }
        let mut io = StateIo::save();
        a.state(&mut io);
        let mut b = Saa1099::new();
        b.state(&mut StateIo::load(io.into_bytes()));
        assert_eq!(a, b);
        assert!((0..500).all(|_| a.step() == b.step()));
    }

    /// When this fails, what is in a state changed: bump the section version and keep reading v1.
    #[test]
    fn the_layout_of_a_state_is_the_one_of_its_version() {
        let mut io = StateIo::probe();
        Saa1099::new().state(&mut io);
        assert_eq!(io.shape_hash(), 14_845_351_617_520_831_777, "{}", io.shape());
    }
}
