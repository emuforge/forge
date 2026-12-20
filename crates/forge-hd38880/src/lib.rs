//! Hitachi HD38880 speech synthesizer.
//!
//! A PARCOR synthesizer: a pulse train or noise goes through a lattice filter of ten stages, whose
//! coefficients change 50 times a second. A processor tells it over four data lines, `SYBS1` to
//! `SYBS4`, and two strobes where in a speech ROM a phrase starts; the chip then reads the ROM
//! by itself until the phrase's end.
//!
//! No data sheet was at hand. What the code rests on, and what is an estimate, is in the crate's
//! README. In short: the ROM's format was found in two machines' ROMs and fits all of their
//! phrases; the coefficient tables, the pitch's scale and the last filter are fitted to
//! known words, and a person who listened to the result understood the speech.
#![forbid(unsafe_code)]

mod tables;

use forge_state::{StateIo, Stateful};

/// Samples a second.
pub const RATE: u32 = 8_000;

const STAGES: usize = 10;
/// Samples from one step towards a frame's values to the next, and steps in a frame, at normal
/// speed.
const STEP: u16 = 20;
const STEPS: u16 = 8;
/// The amplitude that ends a phrase.
const STOP: u8 = 63;
/// Samples of a pitch period above the frame's value.
const SHORTEST: i32 = 20;
/// What is left of a sample in the next one behind the lattice, in 1 / 32768: the pre-emphasis
/// that the speech was analysed with, undone.
const DARKEN: i64 = 27_716;
/// The output for one step of the amplitude, in 1 / 256 of a 16-bit step.
const LEVEL: i64 = 47 * 256;
/// Samples that the filter rings on for after a phrase.
const TAIL: u16 = 400;

/// What the next four bits are.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Next {
    #[default]
    Command,
    /// A command's value that is only taken.
    Value,
    /// The speed.
    Speed,
    /// The address, with this many of its five parts in.
    Address(u8),
}

impl Stateful for Next {
    fn state(&mut self, io: &mut StateIo) {
        let mut n = match *self {
            Self::Command => 0u8,
            Self::Value => 1,
            Self::Speed => 2,
            Self::Address(i) => 3 + i,
        };
        n.state(io);
        *self = match n {
            0 => Self::Command,
            1 => Self::Value,
            2 => Self::Speed,
            _ => Self::Address((n - 3).min(4)),
        };
    }
}

/// The values of a moment: where a frame leads to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Values {
    amplitude: i32,
    /// 0 is noise.
    pitch: i32,
    k: [i32; STAGES],
}

forge_state::state_struct!(Values { amplitude, pitch, k });

/// A chip.
#[derive(Clone, Debug)]
pub struct Hd38880 {
    next: Next,
    strobe: bool,
    address: u32,
    /// Tenths of the normal speed.
    speed: u8,
    talking: bool,
    /// The next bit in the ROM.
    at: u32,
    from: Values,
    to: Values,
    /// The values in use, and the source's strength for them.
    now: Values,
    gain: i64,
    /// Samples and steps of the frame gone by.
    sample: u16,
    step: u16,
    /// Samples since the last pulse.
    pulse: i32,
    noise: u32,
    x: [i32; STAGES],
    out: i32,
    /// Samples left of a phrase's end.
    tail: u16,
}

forge_state::state_struct!(Hd38880 {
    next,
    strobe,
    address,
    speed,
    talking,
    at,
    from,
    to,
    now,
    gain,
    sample,
    step,
    pulse,
    noise,
    x,
    out,
    tail
});

impl Default for Hd38880 {
    fn default() -> Self {
        Self::new()
    }
}

impl Hd38880 {
    /// A chip after power on.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next: Next::Command,
            strobe: false,
            address: 0,
            speed: 10,
            talking: false,
            at: 0,
            from: Values::default(),
            to: Values::default(),
            now: Values::default(),
            gain: 0,
            sample: 0,
            step: 0,
            pulse: 0,
            noise: 1,
            x: [0; STAGES],
            out: 0,
            tail: 0,
        }
    }

    /// Sets the six pins: `SYBS1` to `SYBS4` in `data`'s low bits, and the strobes `CTP` and
    /// `CMV`. The chip takes the data as both strobes become high.
    pub fn write(&mut self, data: u8, ctp: bool, cmv: bool) {
        let was = std::mem::replace(&mut self.strobe, ctp && cmv);
        if self.strobe && !was {
            self.take(data & 15);
        }
    }

    fn take(&mut self, data: u8) {
        self.next = match (self.next, data) {
            (Next::Address(n), _) => {
                self.address |= u32::from(data) << (4 * n);
                if n == 4 { Next::Command } else { Next::Address(n + 1) }
            }
            (Next::Speed, _) => {
                self.speed = data + 1;
                Next::Command
            }
            (Next::Value, _) => Next::Command,
            // ADSET: five parts of an address follow, the lowest first.
            (Next::Command, 2) => {
                self.address = 0;
                Next::Address(0)
            }
            // INT1 (the source's wave) and INT2 (the frames' form).
            (Next::Command, 4 | 6) => Next::Value,
            // SYSPD.
            (Next::Command, 8) => Next::Speed,
            // STOP.
            (Next::Command, 10) => {
                self.end();
                Next::Command
            }
            // START, which a chip that talks does not take.
            (Next::Command, 12) => {
                if !self.talking {
                    self.talking = true;
                    self.at = self.address * 8;
                    (self.sample, self.step, self.pulse) = (0, 0, 0);
                    self.to = Values::default();
                    self.x = [0; STAGES];
                }
                Next::Command
            }
            _ => Next::Command,
        };
    }

    /// Whether a phrase is being spoken.
    #[must_use]
    pub const fn talking(&self) -> bool {
        self.talking
    }

    /// The last address set.
    #[must_use]
    pub const fn address(&self) -> u32 {
        self.address
    }

    /// Whether the output changes: a phrase or its end sounds.
    #[must_use]
    pub const fn sounds(&self) -> bool {
        self.talking || self.tail > 0
    }

    fn end(&mut self) {
        if self.talking {
            self.talking = false;
            self.tail = TAIL;
        }
    }

    fn bits(&mut self, rom: &[u8], n: u32) -> u8 {
        (0..n).fold(0, |v, i| {
            let byte = rom.get((self.at >> 3) as usize).copied().unwrap_or(0xFF);
            let bit = byte >> (self.at & 7) & 1;
            self.at += 1;
            v | bit << i
        })
    }

    /// Reads a frame: the amplitude alone when it is silent, or with the rest.
    fn frame(&mut self, rom: &[u8]) {
        self.from = self.to;
        let amplitude = self.bits(rom, 6);
        if amplitude == STOP {
            self.end();
            return;
        }
        if amplitude == 0 {
            self.to.amplitude = 0;
            return;
        }
        // The repeat bit, which no phrase at hand sets.
        self.bits(rom, 1);
        self.to.amplitude = i32::from(amplitude);
        self.to.pitch = i32::from(self.bits(rom, 6));
        for n in 0..STAGES {
            let wide = [7, 5].get(n).copied().unwrap_or(3);
            self.to.k[n] = tables::k(n, self.bits(rom, wide));
        }
        // Neither silence nor a change between voice and noise leads over.
        if self.from.amplitude == 0 || (self.from.pitch == 0) != (self.to.pitch == 0) {
            self.from = Values { amplitude: self.from.amplitude, ..self.to };
        }
    }

    /// Goes a step from the last frame's values to this one's.
    fn interpolate(&mut self) {
        let part = i32::from(self.step) + 1;
        let lead = |a: i32, b: i32| a + (b - a) * part / i32::from(STEPS);
        self.now.pitch = lead(self.from.pitch * 256, self.to.pitch * 256);
        // The amplitude is the filter's output, so the source is weaker the more it rings.
        let mut power = 1i64 << 30;
        for n in 0..STAGES {
            let k = lead(self.from.k[n], self.to.k[n]);
            self.now.k[n] = k;
            let k = i64::from(k);
            power = (power * ((1 << 30) - k * k)) >> 30;
        }
        let amplitude = i64::from(lead(self.from.amplitude * 256, self.to.amplitude * 256));
        self.gain = (amplitude * LEVEL * power.isqrt()) >> 23;
    }

    /// The next sample, at [`RATE`] a second. `rom` is the chip's address space.
    pub fn sample(&mut self, rom: &[u8]) -> i16 {
        if !self.sounds() {
            return 0;
        }
        let mut source = 0;
        if self.talking {
            if self.sample == 0 {
                if self.step == 0 {
                    self.frame(rom);
                }
                if self.talking {
                    self.interpolate();
                }
            }
            if self.talking {
                source = self.source();
                self.sample += 1;
                if self.sample * u16::from(self.speed) >= STEP * 10 {
                    self.sample = 0;
                    self.step = (self.step + 1) % STEPS;
                }
            }
        } else {
            self.tail -= 1;
            if self.tail == 0 {
                (self.x, self.out) = ([0; STAGES], 0);
                return 0;
            }
        }
        let mut u = source;
        for n in (0..STAGES).rev() {
            let k = i64::from(self.now.k[n]);
            let x = i64::from(self.x[n]);
            u += k * x / 32_768;
            if n + 1 < STAGES {
                self.x[n + 1] = limit(x - k * u / 32_768);
            }
        }
        self.x[0] = limit(u);
        self.out = limit(u + i64::from(self.out) * DARKEN / 32_768);
        (self.out / 256).clamp(-32_768, 32_767) as i16
    }

    /// A pulse in each pitch period, as strong as the noise that would fill it; or that noise.
    fn source(&mut self) -> i64 {
        if self.to.pitch == 0 {
            // 17 bits, fed back from the last and the fourth.
            let bit = (self.noise ^ self.noise >> 3) & 1;
            self.noise = self.noise >> 1 | bit << 16;
            return if bit != 0 { self.gain } else { -self.gain };
        }
        let period = SHORTEST * 256 + self.now.pitch;
        self.pulse += 256;
        if self.pulse < period {
            return 0;
        }
        self.pulse -= period;
        (self.gain * i64::from(period).isqrt()) >> 4
    }
}

/// Keeps a damaged state's values from growing without end.
fn limit(v: i64) -> i32 {
    v.clamp(-(1 << 30), 1 << 30) as i32
}

#[cfg(test)]
mod tests;
