//! What both chips share: the frame's parameters, their interpolation, the excitation and the
//! lattice filter.

use forge_state::{StateIo, Stateful};

use crate::tables::{K_BITS, STEP_SHIFT, STOP, Tables};

/// Samples in one interpolation step.
const STEP_SAMPLES: u8 = 25;
/// Interpolation steps in a frame.
const STEPS: u8 = 8;
/// The number of parameters: energy, pitch and ten coefficients.
const PARAMS: usize = 12;

/// One frame of speech as the chip reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Frame {
    energy: u8,
    /// `None`: a silent or stop frame, which has no more than its energy.
    rest: Option<Voice>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Voice {
    pitch: u8,
    /// `None`: the frame repeats the coefficients of the one before.
    k: Option<[u8; 10]>,
}

impl Frame {
    /// Reads one frame's bits; `bits(n)` gives the next `n` bits, the first one highest.
    pub fn read(pitch_bits: u8, mut bits: impl FnMut(u8) -> u8) -> Self {
        let energy = bits(4);
        if energy == 0 || energy == STOP {
            return Self { energy, rest: None };
        }
        let repeat = bits(1) != 0;
        let pitch = bits(pitch_bits);
        let k = (!repeat).then(|| {
            // An unvoiced frame has only K1 to K4.
            let n = if pitch == 0 { 4 } else { 10 };
            let mut k = [0; 10];
            for (v, &w) in k.iter_mut().zip(&K_BITS).take(n) {
                *v = bits(w);
            }
            k
        });
        Self { energy, rest: Some(Voice { pitch, k }) }
    }

    /// Whether the frame ends speech.
    pub const fn is_stop(&self) -> bool {
        self.energy == STOP
    }
}

/// What [`Synth::sample`] met.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    /// Nothing but a sample.
    None,
    /// The place in the frame where the chip reads the next one.
    Read,
    /// The frame is over.
    End,
}

/// The synthesizer behind both chips' control logic.
#[derive(Clone, Debug)]
pub struct Synth {
    tables: &'static Tables,
    /// The values the filter uses now and those they move towards.
    now: [i16; PARAMS],
    target: [i16; PARAMS],
    /// The last frame read was silent or unvoiced.
    silent: bool,
    unvoiced: bool,
    /// The frame being spoken is excited by noise. Its coded pitch says so (US 4,209,836, the P=0
    /// latches), and not the pitch in use, which is loaded a moment after the energy.
    pub(crate) noisy: bool,
    /// The values stay as they are until the frame's end.
    hold: bool,
    step: u8,
    at: u8,
    pitch_count: i16,
    noise: u16,
    /// The lattice's delay line.
    x: [i16; 10],
}

impl Synth {
    /// A synthesizer at rest, for a chip with these tables.
    pub const fn new(tables: &'static Tables) -> Self {
        Self {
            tables,
            now: [0; PARAMS],
            target: [0; PARAMS],
            silent: true,
            unvoiced: true,
            noisy: true,
            hold: true,
            step: 0,
            at: 0,
            pitch_count: 0,
            noise: 0x1FFF,
            x: [0; 10],
        }
    }

    /// The chip's tables.
    pub const fn tables(&self) -> &'static Tables {
        self.tables
    }

    /// Clears the parameters and the filter, as a speak command does.
    pub fn clear(&mut self) {
        self.now = [0; PARAMS];
        self.target = [0; PARAMS];
        self.silent = true;
        self.unvoiced = true;
        self.noisy = true;
        self.hold = true;
        self.pitch_count = 0;
        self.x = [0; 10];
    }

    /// Goes to the start of interpolation step `step`.
    pub fn start_at(&mut self, step: u8) {
        self.step = step & 7;
        self.at = 0;
    }

    /// Goes to a frame's last sample.
    pub fn end_frame_next(&mut self) {
        (self.step, self.at) = (STEPS - 1, STEP_SAMPLES - 1);
    }

    /// Takes `frame` as the one to move towards.
    pub fn load(&mut self, frame: &Frame) {
        let (was_silent, was_unvoiced) = (self.silent, self.unvoiced);
        self.target[0] = self.tables.energy[usize::from(frame.energy & 15)];
        self.silent = frame.energy == 0;
        if let Some(v) = frame.rest {
            self.target[1] = self.tables.pitch[usize::from(v.pitch)];
            self.unvoiced = v.pitch == 0;
            if let Some(k) = v.k {
                let n = if self.unvoiced { 4 } else { 10 };
                for (i, t) in self.target[2..].iter_mut().enumerate() {
                    *t = if i < n { self.tables.k[i][usize::from(k[i])] } else { 0 };
                }
            } else if self.unvoiced {
                self.target[6..].fill(0);
            }
        }
        // Between voiced and unvoiced speech, and out of silence, the values of one do not lead
        // to the other's: they change at once at the frame's end.
        self.hold = if self.silent { false } else { was_silent || was_unvoiced != self.unvoiced };
    }

    /// Moves on one sample and gives the filter's output, 14 bits signed. With `talking` off the
    /// output rests at 0.
    pub fn sample(&mut self, talking: bool) -> (i16, Edge) {
        // Two samples are one parameter's time: each changes once a step, in the frame's order.
        let slot = usize::from(self.at / 2);
        if self.at & 1 == 1 && slot < PARAMS {
            if self.step == 0 {
                self.now[slot] = self.target[slot];
            } else if !self.hold {
                let d = self.target[slot] - self.now[slot];
                self.now[slot] += d >> STEP_SHIFT[usize::from(self.step)];
            }
        }
        let out = if talking { self.filter() } else { 0 };
        self.at += 1;
        let mut edge = Edge::None;
        if self.at == STEP_SAMPLES {
            self.at = 0;
            if self.step == 0 {
                edge = Edge::Read;
            }
            self.step += 1;
            if self.step == STEPS {
                self.step = 0;
                self.noisy = self.unvoiced;
                edge = Edge::End;
            }
        }
        (out, edge)
    }

    /// The excitation through the ten stages.
    fn filter(&mut self) -> i16 {
        // The 13-bit shift register steps once a clock phase, 20 times a sample.
        for _ in 0..20 {
            let n = self.noise;
            let bit = (n >> 12) ^ (n >> 3) ^ (n >> 2) ^ n;
            self.noise = ((n << 1) | (bit & 1)) & 0x1FFF;
        }
        let pitch = self.now[1];
        let excite = if self.noisy {
            if self.noise & 1 != 0 { -64 } else { 64 }
        } else {
            self.tables.chirp.get(self.pitch_count as usize).copied().map_or(0, i16::from)
        };
        self.pitch_count += 1;
        if self.pitch_count >= pitch {
            self.pitch_count = 0;
        }
        let k = &self.now[2..];
        let mut u = mul(self.now[0], excite << 6);
        for i in (0..10).rev() {
            u = wrap14(u - mul(k[i], self.x[i]));
            if i < 9 {
                self.x[i + 1] = wrap14(self.x[i] + mul(k[i], u));
            }
        }
        self.x[0] = u;
        u
    }
}

/// The chip's multiplier: 10 bits by 14, the product's lowest 9 bits dropped.
const fn mul(a: i16, b: i16) -> i16 {
    ((a as i32 * b as i32) >> 9) as i16
}

/// The filter's registers are 14 bits wide and wrap.
const fn wrap14(v: i16) -> i16 {
    (v << 2) >> 2
}

/// What the analog output makes of the filter's 14 bits: the top bits clip, and an 8-bit
/// converter takes the 8 above the lowest 4. Full scale is the 16-bit range.
pub fn dac(v: i16) -> i16 {
    (v.clamp(-2048, 2047) & !15) << 4
}

impl Synth {
    /// What a state from before [`Self::noisy`] was saved had.
    pub(crate) fn noisy_from_pitch(&mut self) {
        self.noisy = self.now[1] == 0;
    }
}

impl Stateful for Synth {
    fn state(&mut self, io: &mut StateIo) {
        self.now.state(io);
        self.target.state(io);
        self.silent.state(io);
        self.unvoiced.state(io);
        self.hold.state(io);
        self.step.state(io);
        self.at.state(io);
        self.pitch_count.state(io);
        self.noise.state(io);
        self.x.state(io);
        if io.loading() {
            // A damaged state must not reach past the tables.
            self.step &= 7;
            self.at %= STEP_SAMPLES;
            self.pitch_count = self.pitch_count.max(0);
        }
    }
}
