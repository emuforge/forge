//! Texas Instruments' TMS320C31 (1991): a 32-bit signal processor with floating-point
//! arithmetic, 24-bit word addresses, 2K words of RAM of its own and a boot loader.
//!
//! Written from what TI's *TMS320C3x User's Guide* says of the instructions. A cycle here is the
//! chip's instruction cycle, two of its clocks; conflicts on its buses and in its pipeline are
//! not counted.
//!
//! The chip's timers, DMA and serial port are the board's to answer: they are at `$808000` on
//! the [`Bus`].

#![forbid(unsafe_code)]

mod execute;
mod float;

pub use float::{Float, Range};

use forge_state::{StateIo, Stateful};

/// What is connected to the chip. Addresses count words and have 24 bits.
pub trait Bus {
    /// Reads word `a`.
    fn read(&mut self, a: u32) -> u32;
    /// Writes word `a`.
    fn write(&mut self, a: u32, v: u32);
    /// Reads word `a` as an instruction.
    #[inline(always)]
    fn fetch(&mut self, a: u32) -> u32 {
        self.read(a)
    }
}

/// Registers by their number in an instruction. 0 to 7 are the extended-precision ones.
pub mod reg {
    /// The first auxiliary register.
    pub const AR0: usize = 8;
    /// The data page.
    pub const DP: usize = 16;
    /// The first index register.
    pub const IR0: usize = 17;
    /// The second index register.
    pub const IR1: usize = 18;
    /// The length of a circular buffer.
    pub const BK: usize = 19;
    /// The stack pointer.
    pub const SP: usize = 20;
    /// The status.
    pub const ST: usize = 21;
    /// Which interrupts are wanted.
    pub const IE: usize = 22;
    /// Which interrupts wait.
    pub const IF: usize = 23;
    /// The two external flags.
    pub const IOF: usize = 24;
    /// Where a repeated block starts.
    pub const RS: usize = 25;
    /// Where it ends.
    pub const RE: usize = 26;
    /// How often it is repeated.
    pub const RC: usize = 27;
}
use reg::{AR0, BK, IE, IF, IR0, IR1, RC, RE, RS, SP, ST};

/// The status register's bits.
mod st {
    pub const C: u32 = 1;
    pub const V: u32 = 1 << 1;
    pub const Z: u32 = 1 << 2;
    pub const N: u32 = 1 << 3;
    pub const UF: u32 = 1 << 4;
    pub const LV: u32 = 1 << 5;
    pub const LUF: u32 = 1 << 6;
    pub const OVM: u32 = 1 << 7;
    pub const RM: u32 = 1 << 8;
    pub const GIE: u32 = 1 << 13;
}

/// Interrupts by their bit in IE and IF.
pub mod line {
    /// The first of four pins.
    pub const INT0: u32 = 0;
    /// The serial port has sent a word.
    pub const XINT0: u32 = 4;
    /// The serial port has received a word.
    pub const RINT0: u32 = 5;
    /// The first timer.
    pub const TINT0: u32 = 8;
    /// The second timer.
    pub const TINT1: u32 = 9;
    /// The DMA is done.
    pub const DINT: u32 = 10;
}

/// Where the chip's own RAM is.
const INSIDE: u32 = 0x80_9800;
/// In boot loader mode, an interrupt runs the branch at this address and its number.
const VECTORS: u32 = 0x80_9FC1;
const ADDRESS: u32 = 0xFF_FFFF;

/// The processor with its RAM, in boot loader mode.
#[derive(Clone)]
pub struct Tms320c31 {
    /// The registers; the first eight hold the mantissas.
    r: [u32; 32],
    /// The exponents of the first eight.
    exp: [i32; 8],
    pc: u32,
    ram: Box<[u32; 0x800]>,
    /// One instruction is repeated, and no interrupt comes between.
    single: bool,
    /// `IDLE` waits for an interrupt.
    idle: bool,
    cycles: u64,
}

impl Default for Tms320c31 {
    fn default() -> Self {
        Self::new()
    }
}

impl Tms320c31 {
    /// The chip after power on. It does nothing useful before [`Self::boot`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            r: [0; 32],
            exp: [-128; 8],
            pc: 0,
            ram: Box::new([0; 0x800]),
            single: false,
            idle: false,
            cycles: 0,
        }
    }

    /// Resets the chip and does its boot loader's work for a boot table in memory from word
    /// `from` on: the width of the table's memory, the bus control's value, then blocks of a
    /// length, a place and their words, and a length of 0. The program starts at the first
    /// block.
    pub fn boot(&mut self, bus: &mut impl Bus, from: u32) {
        self.r[ST] = 0;
        self.r[IE] = 0;
        self.r[IF] = 0;
        self.r[reg::IOF] = 0;
        self.single = false;
        self.idle = false;
        // The loader's own stack is in the chip's RAM.
        self.r[SP] = 0x80_9F00;
        let width = bus.read(from) & 0xFF;
        let pieces = match width {
            8 => 4,
            16 => 2,
            _ => 1,
        };
        let mut at = from + pieces;
        let mut word = |bus: &mut dyn FnMut(u32) -> u32| {
            let mask = if pieces == 1 { u32::MAX } else { (1 << width) - 1 };
            let v = (0..pieces).fold(0, |v, n| v | (bus(at + n) & mask) << (n * (32 / pieces)));
            at += pieces;
            v
        };
        let control = word(&mut |a| bus.read(a));
        let mut first = None;
        loop {
            let length = word(&mut |a| bus.read(a)) & ADDRESS;
            if length == 0 {
                break;
            }
            let to = word(&mut |a| bus.read(a)) & ADDRESS;
            first.get_or_insert(to);
            for n in 0..length {
                let v = word(&mut |a| bus.read(a));
                self.store(bus, to + n, v);
            }
        }
        self.store(bus, 0x80_8064, control);
        self.pc = first.unwrap_or(0);
    }

    /// The next instruction's address.
    #[must_use]
    pub const fn pc(&self) -> u32 {
        self.pc
    }

    /// Register `n`; the mantissa of one of the first eight.
    #[must_use]
    pub const fn register(&self, n: usize) -> u32 {
        self.r[n & 31]
    }

    /// Sets register `n`.
    pub fn set_register(&mut self, n: usize, v: u32) {
        self.r[n & 31] = v;
    }

    /// One of the first eight registers as a number.
    #[must_use]
    pub const fn float(&self, n: usize) -> Float {
        Float { exp: self.exp[n & 7], man: self.r[n & 7] }
    }

    /// The chip's own RAM, whose first word is at `$809800`.
    #[must_use]
    pub fn inside(&self) -> &[u32; 0x800] {
        &self.ram
    }

    /// Cycles since power on.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Sets the cycles, for time that the chip stood still.
    pub const fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// Interrupt `n` comes; see [`line`].
    pub const fn interrupt(&mut self, n: u32) {
        self.r[IF] |= 1 << n;
    }

    /// Interrupt `n` is taken back.
    pub const fn clear_interrupt(&mut self, n: u32) {
        self.r[IF] &= !(1 << n);
    }

    /// Whether `IDLE` waits, and nothing that could end it is there.
    #[must_use]
    pub const fn waits(&self) -> bool {
        self.idle && self.r[IE] & self.r[IF] & 0x7FF == 0
    }

    /// Runs whole instructions until cycle `until` is reached.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            if self.waits() {
                self.cycles = until;
                return;
            }
            self.step(bus);
        }
    }

    /// Runs one instruction (a delayed branch with the three after it), or takes an interrupt.
    #[inline(always)]
    pub fn step(&mut self, bus: &mut impl Bus) {
        let waiting = self.r[IE] & self.r[IF] & 0x7FF;
        if waiting != 0 && self.r[ST] & st::GIE != 0 && !self.single {
            self.take(bus, waiting.trailing_zeros());
        }
        self.one(bus);
    }

    #[cold]
    fn take(&mut self, bus: &mut impl Bus, n: u32) {
        self.idle = false;
        self.r[IF] &= !(1 << n);
        self.r[ST] &= !st::GIE;
        self.push(bus, self.pc);
        self.pc = VECTORS + n;
        self.cycles += 4;
    }

    /// The instruction at the program counter, which a repeated block may set back.
    #[inline(always)]
    fn one(&mut self, bus: &mut impl Bus) {
        let at = self.pc;
        let op = if at.wrapping_sub(INSIDE) < 0x800 {
            self.ram[(at - INSIDE) as usize]
        } else {
            bus.fetch(at)
        };
        self.pc = (at + 1) & ADDRESS;
        if self.r[ST] & st::RM != 0 && at == self.r[RE] {
            self.r[RC] = self.r[RC].wrapping_sub(1);
            if (self.r[RC] as i32) < 0 {
                self.r[ST] &= !st::RM;
                self.single = false;
            } else {
                self.pc = self.r[RS];
            }
        }
        self.cycles += 1;
        self.execute(bus, op);
    }

    #[inline(always)]
    fn load(&mut self, bus: &mut impl Bus, a: u32) -> u32 {
        let inside = (a & ADDRESS).wrapping_sub(INSIDE);
        if inside < 0x800 { self.ram[inside as usize] } else { bus.read(a & ADDRESS) }
    }

    #[inline(always)]
    fn store(&mut self, bus: &mut impl Bus, a: u32, v: u32) {
        let inside = (a & ADDRESS).wrapping_sub(INSIDE);
        if inside < 0x800 {
            self.ram[inside as usize] = v;
        } else {
            bus.write(a & ADDRESS, v);
        }
    }

    #[inline(always)]
    fn push(&mut self, bus: &mut impl Bus, v: u32) {
        self.r[SP] = self.r[SP].wrapping_add(1);
        self.store(bus, self.r[SP], v);
    }

    #[inline(always)]
    fn pop(&mut self, bus: &mut impl Bus) -> u32 {
        let v = self.load(bus, self.r[SP]);
        self.r[SP] = self.r[SP].wrapping_sub(1);
        v
    }

    /// The address of an indirect operand: five bits of mode, three of auxiliary register, and
    /// the displacement `by` of the modes that have one. The register changes.
    #[inline(always)]
    fn indirect(&mut self, mode: u32, by: u32) -> u32 {
        let ar = AR0 + (mode & 7) as usize;
        let old = self.r[ar];
        let by = match mode >> 6 {
            0 => by,
            1 => self.r[IR0],
            2 => self.r[IR1],
            _ => {
                if mode >> 3 == 0x19 {
                    self.r[ar] = reversed(old, self.r[IR0]);
                }
                return old;
            }
        };
        match mode >> 3 & 7 {
            0 => old.wrapping_add(by),
            1 => old.wrapping_sub(by),
            2 => {
                self.r[ar] = old.wrapping_add(by);
                self.r[ar]
            }
            3 => {
                self.r[ar] = old.wrapping_sub(by);
                self.r[ar]
            }
            4 => {
                self.r[ar] = old.wrapping_add(by);
                old
            }
            5 => {
                self.r[ar] = old.wrapping_sub(by);
                old
            }
            n => {
                let by = if n == 6 { by as i32 } else { (by as i32).wrapping_neg() };
                self.r[ar] = self.around(old, by);
                old
            }
        }
    }

    /// `a` moved by `by` in its circular buffer: one of BK words, which starts where enough of
    /// the address's low bits are 0.
    fn around(&self, a: u32, by: i32) -> u32 {
        let length = self.r[BK] as i32;
        if length == 0 {
            return a;
        }
        let mask = (length as u32).checked_next_power_of_two().map_or(0, |p| p - 1);
        // A length that is a power of two needs one bit more than it counts.
        let mask = if (length as u32).is_power_of_two() { mask << 1 | 1 } else { mask };
        let mut at = (a & mask) as i32 + by;
        if at >= length {
            at -= length;
        } else if at < 0 {
            at += length;
        }
        a & !mask | at as u32 & mask
    }
}

/// `a` plus `by` with the carry running from the top down, over the low 24 bits.
fn reversed(a: u32, by: u32) -> u32 {
    let sum = (a << 8).reverse_bits().wrapping_add((by << 8).reverse_bits());
    a & !ADDRESS | (sum & ADDRESS).reverse_bits() >> 8
}

impl Stateful for Tms320c31 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"T3C1", 1, |io, _| {
            self.r.state(io);
            self.exp.state(io);
            self.pc.state(io);
            for v in self.ram.iter_mut() {
                v.state(io);
            }
            self.single.state(io);
            self.idle.state(io);
            self.cycles.state(io);
            if io.loading() {
                self.pc &= ADDRESS;
                for e in &mut self.exp {
                    *e = (*e).clamp(-128, 127);
                }
            }
        });
    }
}

#[cfg(test)]
mod tests;
