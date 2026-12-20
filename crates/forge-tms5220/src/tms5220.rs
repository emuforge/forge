//! The TMS5220 and TMS5220C: the synthesizer on a processor's bus.

use forge_state::{StateIo, Stateful, state_enum};

use crate::synth::{Edge, Frame, Synth, dac};
use crate::tables::PITCH_5220;
use crate::{CLOCKS_PER_SAMPLE, Vsm};

/// Bytes the FIFO holds.
const FIFO: usize = 16;
/// Oscillator clocks READY stays off for after a strobe: the data manual's 25 us at 640 kHz.
const ACCESS_CLOCKS: u32 = 16;

/// Which chip it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    /// TMS5220: every frame is 200 samples.
    Tms5220,
    /// TMS5220C (TSP5220C): the no-operation commands set the frame rate.
    #[default]
    Tms5220C,
}

state_enum!(Variant { Tms5220, Tms5220C });

/// A TMS5220 or TMS5220C.
#[derive(Clone, Debug)]
pub struct Tms5220 {
    variant: Variant,
    synth: Synth,
    fifo: [u8; FIFO],
    /// Bits taken from the FIFO's first byte, the first byte's place, and the bytes held.
    taken: u8,
    head: u8,
    held: u8,
    buffer_low: bool,
    /// Writes go to the FIFO ("speak external").
    external: bool,
    /// Speech was started and has not met its stop code.
    speaking: bool,
    /// Frames are being played.
    talking: bool,
    irq: bool,
    /// A written byte the chip has not taken yet.
    pending: Option<u8>,
    /// Clocks until the last strobe is served.
    access: u32,
    /// The byte that a read-byte command fetched, for the next read.
    data: Option<u8>,
    /// TMS5220C: the frame rate (0 to 3: 8, 6, 4 or 2 steps a frame), or each frame gives its own.
    rate: u8,
    rate_in_frame: bool,
    /// The next read of the speech ROM comes after a new address, which takes one more pulse.
    new_address: bool,
    /// Clocks into the current sample.
    clocks: u32,
    level: i16,
}

impl Tms5220 {
    /// The chip after power-on.
    #[must_use]
    pub const fn new(variant: Variant) -> Self {
        Self {
            variant,
            synth: Synth::new(&PITCH_5220),
            fifo: [0; FIFO],
            taken: 0,
            head: 0,
            held: 0,
            buffer_low: true,
            external: false,
            speaking: false,
            talking: false,
            irq: false,
            pending: None,
            access: 0,
            data: None,
            rate: 0,
            rate_in_frame: false,
            new_address: true,
            clocks: 0,
            level: 0,
        }
    }

    /// Puts the chip in its power-on state.
    pub fn reset(&mut self) {
        *self = Self::new(self.variant);
    }

    /// `/WS`: gives the chip a byte. It is a command, or speech data after "speak external".
    /// READY is off until the chip has taken it.
    pub fn write(&mut self, data: u8) {
        self.pending = Some(data);
        self.access = ACCESS_CLOCKS;
    }

    /// `/RS`: the status (bit 7 talking, bit 6 FIFO low, bit 5 FIFO empty), which takes the
    /// interrupt back, or the byte a read-byte command fetched.
    pub fn read(&mut self) -> u8 {
        self.access = self.access.max(ACCESS_CLOCKS);
        if let Some(d) = self.data.take() {
            return d;
        }
        self.irq = false;
        self.status()
    }

    /// The status as [`Self::read`] gives it, with nothing changed.
    #[must_use]
    pub const fn status(&self) -> u8 {
        (self.talk_status() as u8) << 7
            | (self.buffer_low as u8) << 6
            | ((self.held == 0) as u8) << 5
    }

    const fn talk_status(&self) -> bool {
        self.speaking || self.talking
    }

    /// Whether READY is on (its pin is low): the chip takes a strobe.
    #[must_use]
    pub const fn ready(&self) -> bool {
        self.access == 0 && self.pending.is_none()
    }

    /// Whether the interrupt pin asks: speech ended, or the FIFO became half or wholly empty.
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.irq
    }

    /// The output now, 16 bits at full scale. It changes every [`CLOCKS_PER_SAMPLE`] clocks.
    #[must_use]
    pub const fn level(&self) -> i16 {
        self.level
    }

    /// Runs `clocks` oscillator clocks; `out` gets each sample as it is made.
    pub fn run(&mut self, mut clocks: u32, vsm: &mut impl Vsm, mut out: impl FnMut(i16)) {
        while clocks > 0 {
            let mut n = clocks.min(CLOCKS_PER_SAMPLE - self.clocks);
            if self.access > 0 {
                n = n.min(self.access);
                self.access -= n;
            }
            self.clocks += n;
            clocks -= n;
            if self.access == 0
                && let Some(d) = self.pending
            {
                self.take(d, vsm);
            }
            if self.clocks == CLOCKS_PER_SAMPLE {
                self.clocks = 0;
                self.sample(vsm);
                out(self.level);
            }
        }
    }

    /// Takes a written byte, unless the FIFO has no room for it.
    fn take(&mut self, data: u8, vsm: &mut impl Vsm) {
        if self.external {
            if usize::from(self.held) == FIFO {
                return;
            }
            self.pending = None;
            let at = (usize::from(self.head) + usize::from(self.held)) % FIFO;
            self.fifo[at] = data;
            self.held += 1;
            self.buffer_low = self.held <= 8;
            // Speech starts once the FIFO is more than half full.
            if !self.speaking && !self.buffer_low {
                self.speaking = true;
            }
            return;
        }
        self.pending = None;
        match data & 0x70 {
            0x00 | 0x20 => {
                if self.variant == Variant::Tms5220C {
                    self.rate = data & 3;
                    self.rate_in_frame = data & 4 != 0;
                }
            }
            0x10 if !self.talk_status() => {
                self.after_address(vsm);
                let mut d = 0;
                for i in 0..8 {
                    d |= u8::from(vsm.bit()) << i;
                }
                self.data = Some(d);
            }
            0x30 if !self.talk_status() => {
                vsm.read_and_branch();
                self.new_address = false;
            }
            0x40 if !self.talk_status() => {
                vsm.address(data & 15);
                self.new_address = true;
            }
            0x50 => {
                self.after_address(vsm);
                self.synth.clear();
                self.speaking = true;
            }
            0x60 => {
                self.held = 0;
                self.head = 0;
                self.taken = 0;
                self.buffer_low = true;
                self.external = true;
                self.speaking = false;
                self.synth.clear();
            }
            0x70 => {
                let (access, irq) = (self.access, self.irq);
                *self = Self { access, irq, clocks: self.clocks, ..Self::new(self.variant) };
                // TI's documents do not say where the frame stands after this. Measured on MAME 0.289,
                // with Star Wars: the first frame starts at the second sample after it, not the next.
                self.synth.end_frame_next();
            }
            _ => {}
        }
    }

    /// The pulse with which a speech ROM takes the address it was given.
    fn after_address(&mut self, vsm: &mut impl Vsm) {
        if std::mem::take(&mut self.new_address) {
            vsm.bit();
        }
    }

    fn sample(&mut self, vsm: &mut impl Vsm) {
        let (v, edge) = self.synth.sample(self.talking);
        self.level = dac(v);
        match edge {
            Edge::None => {}
            Edge::Read => {
                if self.talking && self.speaking {
                    self.read_frame(vsm);
                }
                // A shorter frame leaves out the steps after the first.
                self.synth.start_at(1 + 2 * self.rate);
            }
            Edge::End => {
                let was = self.talk_status();
                self.talking = self.speaking;
                self.irq |= was && !self.talk_status();
            }
        }
    }

    fn read_frame(&mut self, vsm: &mut impl Vsm) {
        let external = self.external;
        let rate_in_frame = self.rate_in_frame;
        let mut dry = false;
        let mut bits = |n: u8| {
            (0..n).fold(0, |v, _| {
                let bit = if external {
                    self.fifo_bit().unwrap_or_else(|| {
                        dry = true;
                        false
                    })
                } else {
                    vsm.bit()
                };
                v << 1 | u8::from(bit)
            })
        };
        let rate = rate_in_frame.then(|| bits(2));
        let frame = Frame::read(6, &mut bits);
        if let Some(r) = rate {
            self.rate = r;
        }
        if dry {
            // The FIFO ran out in a frame: speech breaks off.
            self.speaking = false;
            self.talking = false;
            self.external = false;
            self.irq = true;
            self.level = 0;
            return;
        }
        self.synth.load(&frame);
        if frame.is_stop() {
            self.speaking = false;
            self.external = false;
        }
    }

    /// The FIFO's next bit, the lowest of each byte first.
    fn fifo_bit(&mut self) -> Option<bool> {
        if self.held == 0 {
            return None;
        }
        let bit = self.fifo[usize::from(self.head)] >> self.taken & 1 != 0;
        self.taken += 1;
        if self.taken == 8 {
            self.taken = 0;
            self.head = (self.head + 1) % FIFO as u8;
            self.held -= 1;
            let low = self.held <= 8;
            self.irq |= (low && !self.buffer_low) || self.held == 0;
            self.buffer_low = low;
        }
        Some(bit)
    }
}

impl Stateful for Tms5220 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"5220", 2, |io, version| {
            self.variant.state(io);
            self.synth.state(io);
            if version >= 2 {
                self.synth.noisy.state(io);
            } else {
                self.synth.noisy_from_pitch();
            }
            self.fifo.state(io);
            self.taken.state(io);
            self.head.state(io);
            self.held.state(io);
            self.buffer_low.state(io);
            self.external.state(io);
            self.speaking.state(io);
            self.talking.state(io);
            self.irq.state(io);
            self.pending.state(io);
            self.access.state(io);
            self.data.state(io);
            self.rate.state(io);
            self.rate_in_frame.state(io);
            self.new_address.state(io);
            self.clocks.state(io);
            self.level.state(io);
            if io.loading() {
                self.taken &= 7;
                self.head %= FIFO as u8;
                self.held = self.held.min(FIFO as u8);
                self.rate &= 3;
                self.clocks %= CLOCKS_PER_SAMPLE;
            }
        });
    }
}
