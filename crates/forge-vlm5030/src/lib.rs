//! Sanyo VLM5030 speech synthesizer: a ten-stage lattice filter fed with pulses or noise.
//!
//! Used by Konami (*Track & Field*, *Yie Ar Kung-Fu*, *Gradius*) and Nintendo (*Punch-Out!!*).
//!
//! A phrase is a string of frames in the speech ROM. The first byte's low two bits say what comes:
//!
//! - bit 0 clear: 48 bits, low first: that bit, 5 of pitch (0 is noise), 5 of energy, then the
//!   coefficients K10 to K1 in 3, 3, 3, 3, 3, 3, 4, 4, 5 and 6 bits;
//! - `01`: silence for 2 to 62 frames, two more for each count in bits 2 to 6 (all ones is none);
//! - `11`: the end.
//!
//! From each frame to the next the chip glides in up to four steps, all settings at once; silence and
//! the end are frames of zeros. A frame that starts from no energy is silent, and holds the settings
//! it starts from. The data pins as RST falls
//! choose how long a step is and how many there are, and shift the pitch; a pulse on ST starts the
//! phrase whose address is in the ROM's table at the byte on the pins.
//!
//! # What it rests on
//!
//! The pins, the frames and the lattice are in Sanyo's data sheet and in the theory of linear
//! prediction. The tables and times were measured here: speech data made for the purpose (one
//! frame held, one coefficient at a time, every setting of the pins) was played through
//! MAME's VLM5030 as a closed box, and its ten-bit output at the chip's own rate gives each table
//! entry to the last bit or two: the decay of a pulse through one lattice stage is a
//! geometric series. Over the phrases of Punch-Out!! and Super Punch-Out!! the samples are the same
//! until the first noise, whose order MAME draws at random. One thing is not taken over: there the
//! last fade sounds again in every further frame of silence. Nothing was taken from MAME's source.
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful, state_enum};

/// The usual clock, the NTSC colour carrier's, in Hz.
pub const DEFAULT_CLOCK_HZ: u32 = 3_579_545;
/// Clocks in one sample.
pub const CLOCKS_PER_SAMPLE: u32 = 440;
/// Stages of the lattice.
pub const NUM_POLES: usize = 10;

/// Pulse heights by the energy bits; noise has the same.
pub const ENERGY_TABLE: [i32; 32] = [
    0, 1, 2, 3, 5, 6, 7, 9, 11, 13, 15, 17, 19, 22, 24, 27, 31, 34, 38, 42, 47, 51, 57, 62, 68, 75,
    82, 89, 98, 107, 116, 127,
];

/// Samples from pulse to pulse by the pitch bits; 0 is noise.
pub const PITCH_TABLE: [i32; 32] = [
    0, 21, 22, 23, 24, 25, 26, 27, 28, 29, 31, 33, 35, 37, 39, 41, 43, 45, 49, 53, 57, 61, 65, 69,
    73, 77, 85, 93, 101, 109, 117, 125,
];

/// K1 in 512ths, the magnitudes of its indices 32 to 48; 49 to 63 are the same, negative.
const K1_LOW: [i32; 17] =
    [390, 376, 360, 344, 325, 305, 284, 261, 237, 211, 183, 155, 125, 95, 64, 32, 0];
/// K1's indices 0 to 31, all negative.
const K1_HIGH: [i32; 32] = [
    390, 403, 414, 425, 434, 443, 450, 457, 463, 469, 474, 478, 482, 485, 488, 491, 494, 496, 498,
    499, 501, 502, 503, 504, 505, 506, 507, 507, 508, 508, 509, 509,
];
/// K2's magnitudes for 0 to 15 and, from the other end, 31 to 17: 512 times the sine of their
/// 32nds of a half turn.
const K2: [i32; 16] = [0, 50, 100, 149, 196, 241, 284, 325, 362, 396, 426, 452, 473, 490, 502, 510];

/// Coefficient `stage` (0 to 9) for its index, in 512ths.
#[must_use]
pub fn coefficient(stage: usize, index: u8) -> i32 {
    let i = usize::from(index);
    match stage {
        0 => match i & 63 {
            i @ 0..32 => -K1_HIGH[i],
            i @ 32..=48 => K1_LOW[i - 32],
            i => -K1_LOW[64 - i],
        },
        1 => match i & 31 {
            16 => 0,
            i @ 0..16 => -K2[i],
            i => K2[32 - i],
        },
        // The others count in even steps, two's complement.
        2 | 3 => -64 * (((i as i32 & 15) ^ 8) - 8),
        _ => -128 * (((i as i32 & 7) ^ 4) - 4),
    }
}

/// One frame of speech data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// The end of the phrase.
    Stop,
    /// Silence.
    Silence {
        /// For how many frames.
        frames: u8,
    },
    /// Speech.
    Speech {
        /// Index into [`PITCH_TABLE`].
        pitch: u8,
        /// Index into [`ENERGY_TABLE`].
        energy: u8,
        /// Indices of K1 to K10 ([`coefficient`]).
        k: [u8; NUM_POLES],
    },
}

/// Bits from which each of K1 to K10 starts in a frame, and how many it has.
const FIELDS: [(u32, u32); NUM_POLES] =
    [(42, 6), (37, 5), (33, 4), (29, 4), (26, 3), (23, 3), (20, 3), (17, 3), (14, 3), (11, 3)];

impl Frame {
    /// The frame that starts `bytes`, and its length in bytes.
    #[must_use]
    pub fn decode(bytes: [u8; 6]) -> (Self, u16) {
        match bytes[0] & 3 {
            3 => (Self::Stop, 1),
            1 => (Self::Silence { frames: ((bytes[0] >> 2 & 31) * 2 + 2) & 63 }, 1),
            _ => {
                let mut w = [0; 8];
                w[..6].copy_from_slice(&bytes);
                let w = u64::from_le_bytes(w);
                let field = |at: u32, n: u32| (w >> at) as u8 & ((1 << n) - 1);
                let k = FIELDS.map(|(at, n)| field(at, n));
                (Self::Speech { pitch: field(1, 5), energy: field(6, 5), k }, 6)
            }
        }
    }

    /// The frame as speech data; a speech frame's six bytes, or one byte and its length.
    #[must_use]
    pub fn encode(&self) -> ([u8; 6], usize) {
        match *self {
            Self::Stop => ([3, 0, 0, 0, 0, 0], 1),
            Self::Silence { frames } => {
                ([((frames / 2).wrapping_sub(1) & 31) << 2 | 1, 0, 0, 0, 0, 0], 1)
            }
            Self::Speech { pitch, energy, k } => {
                let mut w = u64::from(pitch) << 1 | u64::from(energy) << 6;
                for (v, (at, _)) in k.into_iter().zip(FIELDS) {
                    w |= u64::from(v) << at;
                }
                let b = w.to_le_bytes();
                ([b[0], b[1], b[2], b[3], b[4], b[5]], 6)
            }
        }
    }
}

/// What the chip is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    /// Nothing; its output is at rest.
    #[default]
    Idle,
    /// ST is high.
    Starting,
    /// ST fell: it gets ready, which takes a step and a frame.
    Preparing,
    /// Speaking.
    Speaking,
    /// Gliding from the last frame to silence. BSY falls after the first step.
    Ending,
}

state_enum!(Phase { Idle, Starting, Preparing, Speaking, Ending });

/// The settings of one frame, or of a step between two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Voice {
    energy: i32,
    pitch: i32,
    k: [i32; NUM_POLES],
}

/// The chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vlm5030 {
    clock_hz: u32,
    phase: Phase,
    rst: bool,
    st: bool,
    vcu: bool,
    data: u8,
    /// The high byte of a direct address, given with VCU.
    high: Option<u8>,
    /// The byte latched as RST fell: bits 0 and 1 the number of steps, 3 to 5 their length, 6 and
    /// 7 the pitch shift.
    setting: u8,
    address: u16,
    /// Silent frames still to come.
    silence: u8,
    /// The frame that the glide leaves, the one it goes to, and the step it is at.
    old: Voice,
    new: Voice,
    now: Voice,
    /// The step within the frame and the sample within the step.
    step: u8,
    sample: u8,
    pitch_count: i32,
    noise: u16,
    delay: [i32; NUM_POLES],
    ticks: u64,
    last: i16,
}

impl Default for Vlm5030 {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK_HZ)
    }
}

impl Vlm5030 {
    /// The chip on a clock of `clock_hz`.
    #[must_use]
    pub const fn new(clock_hz: u32) -> Self {
        const QUIET: Voice = Voice { energy: 0, pitch: 0, k: [0; NUM_POLES] };
        Self {
            clock_hz,
            phase: Phase::Idle,
            rst: false,
            st: false,
            vcu: false,
            data: 0,
            high: None,
            setting: 0,
            address: 0,
            silence: 0,
            old: QUIET,
            new: QUIET,
            now: QUIET,
            step: 0,
            sample: 0,
            pitch_count: 0,
            noise: 0x7FFF,
            delay: [0; NUM_POLES],
            ticks: 0,
            last: 0,
        }
    }

    /// Back to power on, but for the levels on the pins.
    pub fn reset(&mut self) {
        *self = Self {
            rst: self.rst,
            st: self.st,
            vcu: self.vcu,
            data: self.data,
            setting: self.setting,
            ..Self::new(self.clock_hz)
        };
    }

    /// The clock in Hz.
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Samples in a second, at the present clock.
    #[must_use]
    pub fn native_sample_rate_hz(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Changes the clock.
    pub fn set_clock_hz(&mut self, clock_hz: u32) {
        self.clock_hz = clock_hz;
    }

    /// The pins D0 to D7.
    pub fn write_data(&mut self, data: u8) {
        self.data = data;
    }

    /// The VCU pin: a pulse on ST while it is high gives the high byte of an address, and the next
    /// one the low byte, in place of a phrase's number.
    pub fn set_vcu(&mut self, high: bool) {
        self.vcu = high;
    }

    /// The RST pin. High stops the chip; as it falls the data pins set speed, glide and pitch.
    pub fn set_rst(&mut self, high: bool) {
        if high && !self.rst {
            self.phase = Phase::Idle;
            self.last = 0;
        } else if !high && self.rst {
            self.setting = self.data;
        }
        self.rst = high;
    }

    /// The ST pin, with the speech ROM: the chip stops and is busy as it rises, and takes the data
    /// pins and starts as it falls.
    pub fn set_st(&mut self, high: bool, rom: &[u8]) {
        if high == self.st {
            return;
        }
        self.st = high;
        if self.rst {
            return;
        }
        if high || self.vcu {
            self.phase = Phase::Starting;
            if !high {
                self.high = Some(self.data);
            }
            return;
        }
        self.address = match self.high.take() {
            Some(h) => u16::from_be_bytes([h, self.data]),
            None => {
                // The table's words are big-endian; D0 is the address's ninth bit.
                let at = u16::from(self.data & 0xFE) | u16::from(self.data & 1) << 8;
                u16::from_be_bytes([fetch(rom, at), fetch(rom, at + 1)])
            }
        };
        self.phase = Phase::Preparing;
        (self.step, self.sample) = (0, 0);
        self.silence = 0;
        (self.old, self.new, self.now) = Default::default();
        self.delay = [0; NUM_POLES];
        self.pitch_count = 0;
    }

    /// The BSY pin.
    #[must_use]
    pub const fn bsy(&self) -> bool {
        match self.phase {
            Phase::Idle => false,
            Phase::Starting | Phase::Preparing | Phase::Speaking => true,
            Phase::Ending => self.step == 0,
        }
    }

    /// The last sample.
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last
    }

    /// Steps in a frame.
    const fn steps(&self) -> u8 {
        match self.setting & 3 {
            0 => 4,
            1 => 2,
            _ => 1,
        }
    }

    /// Samples in a step.
    const fn step_length(&self) -> u8 {
        [40, 30, 20, 20, 40, 60, 50, 50][(self.setting >> 3 & 7) as usize]
    }

    /// The next frame becomes the one to glide to.
    fn next_frame(&mut self, rom: &[u8]) {
        self.old = self.new;
        if self.silence > 0 {
            self.silence -= 1;
            self.new = Voice::default();
            return;
        }
        let mut frame = Frame::Silence { frames: 0 };
        // A silence of no frames takes no time. Data of nothing else must still end.
        for _ in 0..16 {
            let bytes = std::array::from_fn(|i| fetch(rom, self.address.wrapping_add(i as u16)));
            let length;
            (frame, length) = Frame::decode(bytes);
            self.address = self.address.wrapping_add(length);
            if frame != (Frame::Silence { frames: 0 }) {
                break;
            }
        }
        self.new = match frame {
            Frame::Stop => {
                self.phase = Phase::Ending;
                Voice::default()
            }
            Frame::Silence { frames } => {
                self.silence = frames.saturating_sub(1);
                Voice::default()
            }
            Frame::Speech { pitch, energy, k } => {
                let shift = match self.setting >> 6 {
                    0 => 0,
                    1 => 8,
                    _ => -8,
                };
                let period = PITCH_TABLE[usize::from(pitch & 31)];
                Voice {
                    energy: ENERGY_TABLE[usize::from(energy & 31)],
                    pitch: if period == 0 { 0 } else { period + shift },
                    k: std::array::from_fn(|i| coefficient(i, k[i])),
                }
            }
        };
    }

    /// The settings for the step that starts.
    fn glide(&mut self) {
        if self.old.energy == 0 {
            // Speech starts at once after a frame without it, not faded in.
            self.now = self.old;
            return;
        }
        let n = i32::from(self.steps());
        let at = i32::from(self.step) + 1;
        let mix = |a: i32, b: i32| a + (b - a) * at / n;
        let (old, new) = (&self.old, &self.new);
        self.now = Voice {
            energy: mix(old.energy, new.energy),
            pitch: if old.pitch == 0 { 0 } else { mix(old.pitch, new.pitch) },
            k: std::array::from_fn(|i| mix(old.k[i], new.k[i])),
        };
    }

    /// The next sample, after [`CLOCKS_PER_SAMPLE`] clocks.
    pub fn step_sample(&mut self, rom: &[u8]) -> i16 {
        self.last = match self.phase {
            _ if self.rst => 0,
            Phase::Idle | Phase::Starting => 0,
            Phase::Preparing => {
                // A step longer than a frame.
                self.sample += 1;
                if self.sample == self.step_length() {
                    self.sample = 0;
                    self.step += 1;
                    if self.step > self.steps() {
                        self.step = 0;
                        self.phase = Phase::Speaking;
                        self.next_frame(rom);
                        self.glide();
                    }
                }
                0
            }
            Phase::Speaking | Phase::Ending => self.speak(rom),
        };
        self.last
    }

    fn speak(&mut self, rom: &[u8]) -> i16 {
        let bit = (self.noise ^ self.noise >> 1) & 1;
        self.noise = self.noise >> 1 | bit << 14;
        let energy = self.now.energy;
        let mut y = if self.now.pitch <= 1 {
            self.pitch_count = 0;
            if bit != 0 { energy } else { -energy }
        } else {
            let pulse = if self.pitch_count == 0 { energy } else { 0 };
            self.pitch_count += 1;
            if self.pitch_count >= self.now.pitch {
                self.pitch_count = 0;
            }
            pulse
        };
        // The products are cut toward zero.
        for i in (0..NUM_POLES).rev() {
            let k = self.now.k[i];
            y -= k * self.delay[i] / 512;
            let back = self.delay[i] + k * y / 512;
            if let Some(next) = self.delay.get_mut(i + 1) {
                *next = back.clamp(-0x8000, 0x7FFF);
            }
        }
        self.delay[0] = y.clamp(-0x8000, 0x7FFF);
        self.sample += 1;
        if self.sample >= self.step_length() {
            self.sample = 0;
            self.step += 1;
            if self.step >= self.steps() {
                self.step = 0;
                if self.phase == Phase::Ending {
                    self.phase = Phase::Idle;
                } else {
                    self.next_frame(rom);
                }
            }
            self.glide();
        }
        // The converter has ten bits.
        (y.clamp(-512, 511) * 64) as i16
    }

    /// The sample for one tick of `output_rate_hz`: the chip's own, held.
    pub fn step_output_sample(&mut self, rom: &[u8], output_rate_hz: u32) -> i16 {
        if output_rate_hz == 0 || self.clock_hz == 0 {
            return self.last;
        }
        let sample = u64::from(output_rate_hz) * u64::from(CLOCKS_PER_SAMPLE);
        self.ticks += u64::from(self.clock_hz);
        for _ in 0..self.ticks / sample {
            self.step_sample(rom);
        }
        self.ticks %= sample;
        self.last
    }
}

/// A byte of the speech ROM, which repeats through the 64 KiB that the chip addresses.
fn fetch(rom: &[u8], address: u16) -> u8 {
    if rom.is_empty() { 0xFF } else { rom[usize::from(address) % rom.len()] }
}

impl Stateful for Voice {
    fn state(&mut self, io: &mut StateIo) {
        self.energy.state(io);
        self.pitch.state(io);
        self.k.state(io);
    }
}

impl Stateful for Vlm5030 {
    /// Section `VLM5`, version 2. From version 1 only the clock and the pins are taken.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"VLM5", 2, |io, version| {
            self.clock_hz.state(io);
            if version < 2 {
                let mut phase = 0u8;
                phase.state(io);
                self.rst.state(io);
                self.st.state(io);
                self.vcu.state(io);
                self.data.state(io);
                io.bytes(&mut [0; 2 + 2 + 3 + 12 + 6 + 60 + 4 + 44 + 8 + 2]);
                self.reset();
                return;
            }
            self.phase.state(io);
            self.rst.state(io);
            self.st.state(io);
            self.vcu.state(io);
            self.data.state(io);
            self.high.state(io);
            self.setting.state(io);
            self.address.state(io);
            self.silence.state(io);
            self.old.state(io);
            self.new.state(io);
            self.now.state(io);
            self.step.state(io);
            self.sample.state(io);
            self.pitch_count.state(io);
            self.noise.state(io);
            self.delay.state(io);
            self.ticks.state(io);
            self.last.state(io);
        });
        if io.loading() {
            self.noise = (self.noise & 0x7FFF).max(1);
        }
    }
}

#[cfg(test)]
mod tests;
