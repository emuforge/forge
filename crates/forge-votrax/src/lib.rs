//! Votrax SC-01 and SC-01-A phoneme speech synthesizer.
//!
//! A phoneme is a 6-bit code; two more pins choose one of four pitches. The chip speaks a phoneme
//! for its own time and raises A/R when it wants the next one, and everything in it follows its
//! master clock, so a game that turns the clock changes pitch, formants and speed together.
//!
//! # How it is modelled
//!
//! The structure is the one that Votrax's data sheet and patents (US 3,908,085 and 4,433,210,
//! Richard Gagnon, Carl Ostrowski and Alan White) describe: a stepped glottal pulse and a noise
//! generator excite a chain of resonators (F1, F2, F3 and a fixed F4), four-bit amplitudes and
//! formant settings glide from each phoneme's values to the next one's, and delays hold back the
//! voice, the hiss and the closure of stop consonants.
//!
//! The numbers for the 64 phonemes are in no public document. They were measured here from the
//! sound alone, with programs that speak each phoneme alone, held, before and after others, at the
//! four pitches, through MAME's emulation of the SC-01-A as a closed box: the harmonics of the held
//! vowels give the glottal pulse and the resonances to within half a decibel, their period
//! gives the F1 setting, and the glides and bursts give the delays. No chip's ROM was read, none is
//! needed, and none of MAME's source was used. `phonemes.rs` has the table.
#![forbid(unsafe_code)]

mod phonemes;

use forge_state::{StateIo, Stateful};
use phonemes::{Hiss, PHONEMES, Phoneme};

/// Master clocks in one output sample (40 kHz at the nominal 720 kHz).
pub const CLOCKS_PER_SAMPLE: u32 = 18;
/// The data sheet's master clock in Hz.
pub const NOMINAL_CLOCK: u32 = 720_000;

/// Samples at the nominal clock, the filters' own unit of time.
const RATE: f32 = 40_000.0;
/// Samples in one unit of a phoneme's duration, and what its first steps add.
const DURATION_UNIT: u32 = 128;
const DURATION_EXTRA: u32 = 38;
/// Samples between two steps of the glides.
const GLIDE: u32 = 16;
/// What a step takes of the way left: time constants of 576 samples for the formants and of
/// 306 for the amplitudes.
const FORMANT_STEP: f32 = 0.027_4;
const LEVEL_STEP: f32 = 0.050_9;
/// Resonance widths in Hz.
const F1_WIDTH: f32 = 65.5;
const F3_WIDTH: f32 = 135.0;
const F4: f32 = 3_985.0;
const F4_WIDTH: f32 = 143.0;
/// The glottal pulse, in sevenths, each step held for 16 samples; then silence to the period's end.
const PULSE: [f32; 8] = [-4.0, 7.0, 6.0, 5.0, 4.0, 3.0, 2.0, 1.0];
/// Output units of one voice level at the pulse's peak, and of the loudest hiss.
const VOICE: f32 = 415.0;
const HISS: f32 = 2_190.0;

/// A two-pole resonator with unity gain at 0 Hz.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Pole {
    b: f32,
    a1: f32,
    a2: f32,
    y1: f32,
    y2: f32,
}

impl Pole {
    /// Moves the resonance to `hz`, `width` wide at 3 dB.
    fn tune(&mut self, hz: f32, width: f32) {
        let r = (-std::f32::consts::PI * width / RATE).exp();
        self.a1 = -2.0 * r * (std::f32::consts::TAU * hz / RATE).cos();
        self.a2 = r * r;
        self.b = 1.0 + self.a1 + self.a2;
    }

    #[inline(always)]
    fn run(&mut self, x: f32) -> f32 {
        let y = self.b * x - self.a1 * self.y1 - self.a2 * self.y2;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// The settings that glide. F1 is in its four-bit steps; F2 and F3 are squares of a frequency, as
/// the capacitors that set them make the square go in even steps.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Shape {
    f1: f32,
    f2: f32,
    f2_width: f32,
    f3: f32,
    hiss: Hiss,
}

/// The chip.
#[derive(Clone, Debug, PartialEq)]
pub struct Sc01 {
    phone: u8,
    inflection: u8,
    /// Samples spoken of the phoneme, and how many it has.
    age: u32,
    length: u32,
    request: bool,
    shape: Shape,
    voice: f32,
    hiss: f32,
    closed: bool,
    /// The closure's switch, 1 when open.
    gate: f32,
    /// The pitch counter in quarter samples and whole steps of four, and the noise register.
    quarter: u8,
    pitch: u16,
    noise: u16,
    f1: Pole,
    f2: Pole,
    f3: Pole,
    f4: Pole,
    hiss_f2: Pole,
    hiss_f3: Pole,
    /// The hiss's low pass, and its last three samples.
    low: f32,
    past: [f32; 3],
    /// Samples since the chip last made a sound that can be heard.
    quiet: u32,
}

impl Default for Sc01 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sc01 {
    /// The chip at power on: silent, and asking for a phoneme.
    #[must_use]
    pub fn new() -> Self {
        let mut chip = Self {
            phone: 0x3F,
            inflection: 0,
            age: 0,
            length: 0,
            request: true,
            shape: Shape::of(&PHONEMES[0]),
            voice: 0.0,
            hiss: 0.0,
            closed: false,
            gate: 1.0,
            quarter: 0,
            pitch: 0,
            noise: 1,
            f1: Pole::default(),
            f2: Pole::default(),
            f3: Pole::default(),
            f4: Pole::default(),
            hiss_f2: Pole::default(),
            hiss_f3: Pole::default(),
            low: 0.0,
            past: [0.0; 3],
            quiet: 0,
        };
        chip.f4.tune(F4, F4_WIDTH);
        chip.retune();
        chip
    }

    /// Latches the 6-bit code of the next phoneme (STB), which the chip starts at once. A/R falls.
    pub fn write(&mut self, phone: u8) {
        self.phone = phone & 0x3F;
        self.age = 0;
        self.length = u32::from(self.phoneme().duration) * DURATION_UNIT + DURATION_EXTRA;
        self.request = false;
    }

    /// The two inflection pins: 0 is the lowest pitch, 3 the highest.
    pub fn set_inflection(&mut self, inflection: u8) {
        self.inflection = inflection & 3;
    }

    /// The A/R pin: the chip asks for a phoneme. Without one it goes on with the last.
    #[must_use]
    pub fn request(&self) -> bool {
        self.request
    }

    /// Samples until [`Self::request`] turns true, if it is false.
    #[must_use]
    pub fn samples_to_request(&self) -> Option<u32> {
        (!self.request).then(|| self.length - self.age)
    }

    fn phoneme(&self) -> &'static Phoneme {
        &PHONEMES[usize::from(self.phone)]
    }

    fn retune(&mut self) {
        // The square of F1 goes in even steps too.
        self.f1.tune((31_250.0 + 34_180.0 * self.shape.f1).sqrt(), F1_WIDTH);
        self.f2.tune(self.shape.f2.max(0.0).sqrt(), self.shape.f2_width);
        let f3 = self.shape.f3.max(0.0).sqrt();
        self.f3.tune(f3, F3_WIDTH);
        self.hiss_f2.tune(self.shape.hiss.f2, self.shape.hiss.width);
        self.hiss_f3.tune(f3, F3_WIDTH);
    }

    /// One step of every glide.
    fn glide(&mut self) {
        let p = self.phoneme();
        // The phoneme's delays are in sixteenths of its duration.
        let tick = self.age as f32 / f32::from(u16::from(p.duration) * (DURATION_UNIT / 16) as u16);
        if !p.holds {
            let to = Shape::of(p);
            if self.shape.toward(&to) {
                self.retune();
            }
        }
        if tick >= p.voice_delay {
            self.voice += (p.voice - self.voice) * LEVEL_STEP;
        }
        if tick >= p.hiss_delay {
            self.hiss += (p.hiss.level - self.hiss) * LEVEL_STEP;
        }
        if tick >= p.gate_delay {
            self.closed = p.closed;
        }
    }

    /// The next sample, after [`CLOCKS_PER_SAMPLE`] clocks.
    pub fn sample(&mut self) -> i16 {
        if self.age.is_multiple_of(GLIDE) {
            self.glide();
        }
        self.age = self.age.saturating_add(1);
        self.request |= self.age >= self.length;
        // The pitch counter steps every four samples; F1 shortens its period.
        self.quarter += 1;
        if self.quarter == 4 {
            self.quarter = 0;
            self.pitch += 1;
            let period = 113 + (self.shape.f1 + 0.5) as u16 - 16 * u16::from(self.inflection);
            if self.pitch >= period {
                self.pitch = 0;
            }
        }
        let bit = (self.noise >> 14 ^ self.noise >> 13) & 1;
        self.noise = (self.noise << 1 | bit) & 0x7FFF;
        // A level below one step of its four bits is none.
        let voice = if self.voice < 1.0 { 0.0 } else { self.voice };
        let silent = voice == 0.0 && self.hiss < 1.0 / 320.0;
        if silent {
            self.quiet = self.quiet.saturating_add(1);
            if self.quiet > 4_000 {
                return 0;
            }
        } else {
            self.quiet = 0;
        }
        let pulse = PULSE.get(usize::from(self.pitch >> 2)).copied().unwrap_or(0.0);
        let mut v = self.f1.run(pulse / 7.0 * voice * VOICE);
        v = self.f2.run(v);
        v = self.f3.run(v);
        // The hiss comes in the half of each 256 samples of the pitch period in which the
        // counter's sixth bit is low; in the other the generator rests at its low level.
        let rests = self.pitch & 32 != 0 || self.noise & 1 == 0;
        let n = if rests { -self.hiss } else { self.hiss } * HISS;
        let direct = self.shape.hiss.direct * n;
        let shaped = self.hiss_f2.run(n * self.shape.hiss.shaped);
        let n = self.hiss_f3.run(shaped) + direct;
        self.low += (n - self.low) * 0.478;
        let [a, b, c] = self.past;
        let n = (self.low + 3.0 * (a + b) + c) / 8.0;
        self.past = [self.low, a, b];
        let to = if self.closed { 0.0 } else { 1.0 };
        self.gate += (to - self.gate) * 0.159;
        let out = self.f4.run(v + n) * self.gate;
        out.clamp(-32_768.0, 32_767.0) as i16
    }
}

impl Shape {
    fn of(p: &Phoneme) -> Self {
        Self {
            f1: f32::from(p.f1),
            f2: p.f2 * 1_000.0,
            f2_width: p.f2_width,
            f3: p.f3 * 1_000.0,
            hiss: p.hiss,
        }
    }

    /// Takes a step toward `to`; false when already there.
    fn toward(&mut self, to: &Self) -> bool {
        let mut moved = false;
        for (v, t) in [
            (&mut self.f1, to.f1),
            (&mut self.f2, to.f2),
            (&mut self.f2_width, to.f2_width),
            (&mut self.f3, to.f3),
            (&mut self.hiss.f2, to.hiss.f2),
            (&mut self.hiss.width, to.hiss.width),
            (&mut self.hiss.direct, to.hiss.direct),
            (&mut self.hiss.shaped, to.hiss.shaped),
        ] {
            let d = t - *v;
            if d != 0.0 {
                moved = true;
                *v = if d.abs() < 1e-3 * t.abs().max(0.1) { t } else { *v + d * FORMANT_STEP };
            }
        }
        moved
    }
}

impl Stateful for Pole {
    fn state(&mut self, io: &mut StateIo) {
        self.y1.state(io);
        self.y2.state(io);
    }
}

impl Stateful for Sc01 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"SC01", 1, |io, _| {
            self.phone.state(io);
            self.inflection.state(io);
            self.age.state(io);
            self.request.state(io);
            for v in [
                &mut self.shape.f1,
                &mut self.shape.f2,
                &mut self.shape.f2_width,
                &mut self.shape.f3,
                &mut self.shape.hiss.f2,
                &mut self.shape.hiss.width,
                &mut self.shape.hiss.direct,
                &mut self.shape.hiss.shaped,
                &mut self.voice,
                &mut self.hiss,
                &mut self.gate,
                &mut self.low,
            ] {
                v.state(io);
            }
            self.past.state(io);
            self.closed.state(io);
            self.quarter.state(io);
            self.pitch.state(io);
            self.noise.state(io);
            for p in [
                &mut self.f1,
                &mut self.f2,
                &mut self.f3,
                &mut self.f4,
                &mut self.hiss_f2,
                &mut self.hiss_f3,
            ] {
                p.state(io);
            }
            self.quiet.state(io);
        });
        if io.loading() {
            self.phone &= 0x3F;
            self.inflection &= 3;
            self.quarter &= 3;
            self.noise = (self.noise & 0x7FFF).max(1);
            self.length = u32::from(self.phoneme().duration) * DURATION_UNIT + DURATION_EXTRA;
            self.age = if self.request { self.age } else { self.age.min(self.length - 1) };
            self.retune();
        }
    }
}

#[cfg(test)]
mod tests;
