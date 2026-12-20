//! The DEC T-11 (DCT11-AA), a PDP-11 on one chip. It knows no machine.
//!
//! [`Cpu::step`] runs one instruction, or enters an interrupt. Its accesses go to a [`Bus`] in the
//! order of the instruction's operands. Time is counted in clocks of the crystal.
//!
//! # What it rests on
//!
//! It is written from no emulator's code:
//!
//! - the instructions, their condition codes and the addressing modes are the PDP-11's, as DEC's
//!   *PDP-11 Processor Handbook* describes them; what only the T-11 does (the mode register's
//!   start addresses, the vectors of the four coded interrupt lines, `HALT`, the traps of `JMP`
//!   and `JSR` to a register) is what DEC's *DCT11-AA User's Guide* gives. Neither book was at hand:
//!   this is what is known of them, checked by 2.4 million instructions of three arcade programs
//!   that leave the registers as MAME 0.289 does, run as a closed box;
//! - the times are a fixed part for the operation and one for each operand's mode, in steps of
//!   three clocks. They were measured in programs running on MAME 0.289, seen from outside
//!   ([`times`]); modes that no program used follow the same steps.
//!
//! # Limits
//!
//! - The time of a dynamic RAM refresh, of DMA and of slow memory is left to the machine:
//!   [`Cpu::stall`].
//! - Power failure and the bus error input have no lines here.
//! - The times of `WAIT`, `RESET`, `MFPT` and `HALT`, and that `CLR` and `SXT` read their
//!   operand before they write it, are guesses.
#![forbid(unsafe_code)]

mod execute;
#[cfg(test)]
mod tests;
pub mod times;

use forge_state::{StateIo, Stateful};

/// Carry, in the status word.
pub const C: u8 = 0x01;
/// Overflow.
pub const V: u8 = 0x02;
/// Zero.
pub const Z: u8 = 0x04;
/// Negative.
pub const N: u8 = 0x08;
/// Trace trap after the next instruction.
pub const T: u8 = 0x10;
/// The priority: interrupts of this level and below wait.
pub const PRIORITY: u8 = 0xE0;

/// What the processor is connected to. `at` is the clock of the access. A word's address is
/// even: the processor drops its lowest bit.
pub trait Bus {
    /// Reads a word.
    fn read_word(&mut self, address: u16, at: u64) -> u16;

    /// Writes a word.
    fn write_word(&mut self, address: u16, value: u16, at: u64);

    /// Writes a byte.
    fn write_byte(&mut self, address: u16, value: u8, at: u64);

    /// Reads a byte. The processor reads the whole word and takes its half.
    #[inline(always)]
    fn read_byte(&mut self, address: u16, at: u64) -> u8 {
        (self.read_word(address & !1, at) >> (8 * (address & 1))) as u8
    }

    /// Reads a word of the program.
    #[inline(always)]
    fn fetch(&mut self, address: u16, at: u64) -> u16 {
        self.read_word(address, at)
    }

    /// The interrupt lines `CP3` (bit 3) to `CP0` that are active at clock `at`.
    fn interrupts(&mut self, at: u64) -> u8;

    /// `RESET` pulses the bus's clear line.
    fn clear(&mut self, _at: u64) {}
}

impl<B: Bus + ?Sized> Bus for &mut B {
    #[inline(always)]
    fn read_word(&mut self, address: u16, at: u64) -> u16 {
        (**self).read_word(address, at)
    }

    #[inline(always)]
    fn write_word(&mut self, address: u16, value: u16, at: u64) {
        (**self).write_word(address, value, at);
    }

    #[inline(always)]
    fn write_byte(&mut self, address: u16, value: u8, at: u64) {
        (**self).write_byte(address, value, at);
    }

    #[inline(always)]
    fn read_byte(&mut self, address: u16, at: u64) -> u8 {
        (**self).read_byte(address, at)
    }

    #[inline(always)]
    fn fetch(&mut self, address: u16, at: u64) -> u16 {
        (**self).fetch(address, at)
    }

    #[inline(always)]
    fn interrupts(&mut self, at: u64) -> u8 {
        (**self).interrupts(at)
    }

    #[inline(always)]
    fn clear(&mut self, at: u64) {
        (**self).clear(at);
    }
}

/// The level and the vector for each set of active lines. `CP3` and `CP2` choose the level, the
/// other two one of its four vectors.
const VECTORS: [(u8, u16); 16] = [
    (0, 0),
    (4, 0o70),
    (4, 0o64),
    (4, 0o60),
    (5, 0o134),
    (5, 0o130),
    (5, 0o124),
    (5, 0o120),
    (6, 0o114),
    (6, 0o110),
    (6, 0o104),
    (6, 0o100),
    (7, 0o154),
    (7, 0o150),
    (7, 0o144),
    (7, 0o140),
];

/// Where the program starts, by the mode register's top three bits. `HALT` goes 4 further.
const STARTS: [u16; 8] = [0xC000, 0x8000, 0x4000, 0x2000, 0x1000, 0x0000, 0xF600, 0xF400];

/// The processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// R0 to R5, the stack pointer and the program counter.
    pub r: [u16; 8],
    /// The status word.
    pub psw: u8,
    /// `WAIT` waits for an interrupt.
    pub waiting: bool,
    /// The trace trap comes before the next instruction.
    trace: bool,
    start: u16,
    cycles: u64,
}

impl Cpu {
    /// The processor after power on, with the mode register that its data lines give it.
    #[must_use]
    pub fn new(mode: u16) -> Self {
        let start = STARTS[usize::from(mode >> 13)];
        let mut cpu = Self { r: [0; 8], psw: 0, waiting: false, trace: false, start, cycles: 0 };
        cpu.reset();
        cpu
    }

    /// Starts the program again. The clock goes on.
    pub fn reset(&mut self) {
        self.r[6] = 0o376;
        self.r[7] = self.start;
        self.psw = PRIORITY;
        self.waiting = false;
        self.trace = false;
    }

    /// Clocks since power on.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Lets `clocks` pass without an instruction.
    pub fn stall(&mut self, clocks: u64) {
        self.cycles += clocks;
    }

    /// Runs whole instructions until clock `until`.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        while self.cycles < until {
            if self.waiting && !self.wanted(bus) {
                self.cycles = until;
                return;
            }
            self.step(bus);
        }
    }

    /// Whether an interrupt above the processor's priority is asked for.
    fn wanted<B: Bus>(&self, bus: &mut B) -> bool {
        let (level, _) = VECTORS[usize::from(bus.interrupts(self.cycles) & 15)];
        level > self.psw >> 5
    }

    /// Enters an interrupt or a trap, or runs one instruction. While it waits, three clocks pass.
    #[inline]
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        if self.trace {
            self.trace = false;
            self.trap(bus, 0o14);
            return;
        }
        let lines = bus.interrupts(self.cycles);
        if lines != 0 {
            let (level, vector) = VECTORS[usize::from(lines & 15)];
            if level > self.psw >> 5 {
                self.waiting = false;
                self.enter(bus, vector);
                self.cycles += times::INTERRUPT;
                return;
            }
        }
        if self.waiting {
            self.cycles += 3;
            return;
        }
        let traced = self.psw & T != 0;
        let opcode = self.fetch(bus);
        self.execute(bus, opcode);
        // An instruction that trapped has the status word of its vector.
        self.trace |= traced && self.psw & T != 0;
    }

    /// Stacks the status word and the program counter, and takes both from `vector`.
    fn enter<B: Bus>(&mut self, bus: &mut B, vector: u16) {
        self.push(bus, u16::from(self.psw));
        self.push(bus, self.r[7]);
        self.r[7] = bus.read_word(vector, self.cycles) & !1;
        self.psw = bus.read_word(vector + 2, self.cycles) as u8;
    }

    /// A trap that an instruction asks for.
    #[cold]
    fn trap<B: Bus>(&mut self, bus: &mut B, vector: u16) {
        self.enter(bus, vector);
        self.cycles += times::TRAP;
    }

    /// `HALT`: there is no halted state, the program goes on at the restart address.
    #[cold]
    fn halt<B: Bus>(&mut self, bus: &mut B) {
        self.push(bus, u16::from(self.psw));
        self.push(bus, self.r[7]);
        self.r[7] = self.start + 4;
        self.psw = PRIORITY;
        self.cycles += times::TRAP;
    }

    #[inline(always)]
    fn fetch<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let word = bus.fetch(self.r[7], self.cycles);
        self.r[7] = self.r[7].wrapping_add(2);
        word
    }

    #[inline(always)]
    fn push<B: Bus>(&mut self, bus: &mut B, value: u16) {
        self.r[6] = self.r[6].wrapping_sub(2);
        bus.write_word(self.r[6] & !1, value, self.cycles);
    }

    #[inline(always)]
    fn pop<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let value = bus.read_word(self.r[6] & !1, self.cycles);
        self.r[6] = self.r[6].wrapping_add(2);
        value
    }
}

impl Stateful for Cpu {
    /// It is a section of its own, `DT11`, version 1. After it has failed, another state has to
    /// be loaded.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"DT11", 1, |io, _| {
            let Self { r, psw, waiting, trace, start, cycles } = self;
            r.state(io);
            psw.state(io);
            waiting.state(io);
            trace.state(io);
            start.state(io);
            cycles.state(io);
            if io.loading() {
                r[7] &= !1;
            }
        });
    }
}
