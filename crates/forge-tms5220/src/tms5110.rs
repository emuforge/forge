//! The TMS5110A: the synthesizer told what to do over its `CTL` pins.

use forge_state::{StateIo, Stateful, state_enum};

use crate::synth::{Edge, Frame, Synth, dac};
use crate::tables::{TMS5110A, Tables};
use crate::{CLOCKS_PER_SAMPLE, Vsm};

/// What the next `PDC` pulse is for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Next {
    /// It brings a command.
    #[default]
    Command,
    /// It brings four bits of a speech ROM address.
    Address,
    /// It puts what was asked for on the `CTL` pins.
    Output,
    /// It puts the talk status on them.
    TalkStatus,
}

state_enum!(Next { Command, Address, Output, TalkStatus });

/// What the chip drives on its `CTL` pins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ctl {
    /// Nothing: the pins are inputs.
    #[default]
    Input,
    /// The last four bits that read-bit commands fetched.
    Data,
    /// Whether the chip talks, on `CTL1`.
    TalkStatus,
}

state_enum!(Ctl { Input, Data, TalkStatus });

/// A TMS5110A.
#[derive(Clone, Debug)]
pub struct Tms5110 {
    synth: Synth,
    ctl: u8,
    pdc: bool,
    next: Next,
    drives: Ctl,
    data: u8,
    speaking: bool,
    talking: bool,
    /// The speech ROM was given an address, which takes one more pulse.
    new_address: bool,
    clocks: u32,
    level: i16,
}

impl Default for Tms5110 {
    fn default() -> Self {
        Self::new()
    }
}

impl Tms5110 {
    /// The chip after power-on.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_tables(&TMS5110A)
    }

    /// A chip of the family with other tables, such as the TMS5100, after power-on.
    #[must_use]
    pub const fn with_tables(tables: &'static Tables) -> Self {
        Self {
            synth: Synth::new(tables),
            ctl: 0,
            pdc: false,
            next: Next::Command,
            drives: Ctl::Input,
            data: 0,
            speaking: false,
            talking: false,
            new_address: false,
            clocks: 0,
            level: 0,
        }
    }

    /// Puts the chip in its power-on state; the pins keep their levels.
    pub fn reset(&mut self) {
        *self = Self { ctl: self.ctl, pdc: self.pdc, ..Self::with_tables(self.synth.tables()) };
    }

    /// Sets the four `CTL` pins (`CTL1` lowest).
    pub fn set_ctl(&mut self, ctl: u8) {
        self.ctl = ctl & 15;
    }

    /// Sets the `PDC` pin. Its falling edge takes what is on the `CTL` pins: a command, or
    /// what the last command waits for.
    pub fn set_pdc(&mut self, pdc: bool, vsm: &mut impl Vsm) {
        let fell = self.pdc && !pdc;
        self.pdc = pdc;
        if !fell {
            return;
        }
        self.drives = Ctl::Input;
        match std::mem::take(&mut self.next) {
            Next::Command => self.command(vsm),
            Next::Address => {
                vsm.address(self.ctl);
                self.new_address = true;
            }
            Next::Output => self.drives = Ctl::Data,
            Next::TalkStatus => self.drives = Ctl::TalkStatus,
        }
    }

    /// `CTL1` is no part of a command.
    fn command(&mut self, vsm: &mut impl Vsm) {
        match self.ctl >> 1 {
            0 => self.reset(),
            1 => self.next = Next::Address,
            2 => self.next = Next::Output,
            4 => {
                self.after_address(vsm);
                self.data = (self.data << 1 | u8::from(vsm.bit())) & 15;
            }
            // Speak, and speak slowly, which differs on the TMS5100 only.
            3 | 5 => {
                self.after_address(vsm);
                self.synth.clear();
                self.speaking = true;
            }
            6 => {
                vsm.read_and_branch();
                self.new_address = false;
            }
            _ => self.next = Next::TalkStatus,
        }
    }

    fn after_address(&mut self, vsm: &mut impl Vsm) {
        if std::mem::take(&mut self.new_address) {
            vsm.bit();
        }
    }

    /// Whether the chip talks.
    #[must_use]
    pub const fn talking(&self) -> bool {
        self.speaking || self.talking
    }

    /// What the chip drives on its `CTL` pins, and the four levels (`CTL1` lowest).
    #[must_use]
    pub const fn ctl(&self) -> (Ctl, u8) {
        match self.drives {
            Ctl::Input => (Ctl::Input, 15),
            Ctl::Data => (Ctl::Data, self.data),
            Ctl::TalkStatus => (Ctl::TalkStatus, self.talking() as u8),
        }
    }

    /// The output now, 16 bits at full scale. It changes every [`CLOCKS_PER_SAMPLE`] clocks.
    #[must_use]
    pub const fn level(&self) -> i16 {
        self.level
    }

    /// Runs `clocks` oscillator clocks; `out` gets each sample as it is made.
    pub fn run(&mut self, mut clocks: u32, vsm: &mut impl Vsm, mut out: impl FnMut(i16)) {
        while clocks > 0 {
            let n = clocks.min(CLOCKS_PER_SAMPLE - self.clocks);
            self.clocks += n;
            clocks -= n;
            if self.clocks == CLOCKS_PER_SAMPLE {
                self.clocks = 0;
                self.sample(vsm);
                out(self.level);
            }
        }
    }

    fn sample(&mut self, vsm: &mut impl Vsm) {
        let (v, edge) = self.synth.sample(self.talking);
        self.level = dac(v);
        match edge {
            Edge::None => {}
            Edge::Read => {
                if self.talking && self.speaking {
                    let frame =
                        Frame::read(5, |n| (0..n).fold(0, |v, _| v << 1 | u8::from(vsm.bit())));
                    self.synth.load(&frame);
                    self.speaking = !frame.is_stop();
                }
            }
            Edge::End => self.talking = self.speaking,
        }
    }
}

impl Stateful for Tms5110 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"5110", 2, |io, version| {
            self.synth.state(io);
            if version >= 2 {
                self.synth.noisy.state(io);
            } else {
                self.synth.noisy_from_pitch();
            }
            self.ctl.state(io);
            self.pdc.state(io);
            self.next.state(io);
            self.drives.state(io);
            self.data.state(io);
            self.speaking.state(io);
            self.talking.state(io);
            self.new_address.state(io);
            self.clocks.state(io);
            self.level.state(io);
            if io.loading() {
                self.clocks %= CLOCKS_PER_SAMPLE;
            }
        });
    }
}
