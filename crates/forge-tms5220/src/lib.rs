//! Texas Instruments TMS5110 / TMS5220 speech synthesizers.
//!
//! Both chips make speech the same way: every 25 ms frame gives an energy, a pitch and ten
//! reflection coefficients as indices into tables on the chip; the values move towards the next
//! frame's in eight steps; a ten-stage lattice filter, excited by a chirp once a pitch period or
//! by noise, makes one sample every 80 clocks of the oscillator (8 kHz at 640 kHz).
//! They differ in how the frames get in:
//!
//! - [`Tms5110`] (here the TMS5110A) is told what to do over its `CTL` pins, clocked by `PDC`,
//!   and reads its bits from a serial speech ROM with its `M0` clock.
//! - [`Tms5220`] (and the TMS5220C) sits on a processor's 8-bit bus, with a 16-byte FIFO
//!   that the processor keeps filled ("speak external"), a status byte, an interrupt and a
//!   READY line.
//!
//! A serial speech ROM (a "VSM", TMS6100 or a board's own counter and EPROM) is a [`Vsm`].
//!
//! Sources (facts only): TI's *TMS5220 Voice Synthesis Processor Data Manual*, *TMS5220C
//! Speech Synthesizer* data sheet, *TMS5110A* data sheet, and TI's patents US 4,209,836,
//! US 4,331,836 and US 4,335,277 (the lattice, the interpolation, the excitation and the
//! parameter ROM).
#![forbid(unsafe_code)]

mod synth;
pub mod tables;
#[cfg(test)]
mod tests;
mod tms5110;
mod tms5220;

pub use tms5110::{Ctl, Tms5110};
pub use tms5220::{Tms5220, Variant};

/// Oscillator clocks for one output sample.
pub const CLOCKS_PER_SAMPLE: u32 = 80;

/// Output samples in one frame of speech at the standard rate.
pub const SAMPLES_PER_FRAME: u32 = 200;

/// The serial speech ROM behind a chip's `M0`, `M1` and `ADD` pins.
pub trait Vsm {
    /// One `M0` pulse: the bit the ROM gives, after which it moves to the next one.
    fn bit(&mut self) -> bool;

    /// One `M1` pulse: four bits of an address, the lowest first.
    fn address(&mut self, _nibble: u8) {}

    /// `M0` and `M1` together: the address is replaced by the 14 bits it points at.
    fn read_and_branch(&mut self) {}
}

/// No speech ROM: the line reads 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoVsm;

impl Vsm for NoVsm {
    fn bit(&mut self) -> bool {
        false
    }
}
