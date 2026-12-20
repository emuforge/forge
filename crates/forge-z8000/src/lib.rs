//! The Zilog Z8002, the Z8000 without segments, our own implementation from public
//! documentation. It knows no machine.
//!
//! [`Cpu::step`] runs one instruction, or enters an interrupt; [`Cpu::run`] runs up to a cycle and
//! passes loops that only wait by whole turns ([`spin`]). Its accesses go to a [`Bus`].
//!
//! # What it rests on
//!
//! - The registers, addressing modes, instruction formats, flags, the program status area and the
//!   cycle counts are those of Zilog's *Z8000 CPU Technical Manual* and *Z8000 CPU Programmer's
//!   Pocket Guide*. Comments call them "the manual". Neither was at hand while it was written: it is
//!   what is known of them, checked as a closed box against MAME 0.289 running two arcade programs
//!   (registers and cycles, instruction by instruction).
//! - No emulator's code was read.
//! - Where MAME and the manual part, the manual was followed: shifts take 3 cycles a bit more than
//!   13, `LDM` 3 for each register, a return that is not taken 7, an indexed address one more than a
//!   direct one, and `DAB` gives decimal digits (MAME 0.289 makes `C6` of `29` and `37`).
//!
//! # Limits
//!
//! - The Z8001's segments are not here.
//! - Refresh cycles, `/WAIT` and `/BUSREQ` are left to the machine ([`Cpu::stall`]).
//! - An extended (coprocessor) instruction with the EPA bit set does nothing but take its time.
#![forbid(unsafe_code)]

mod alu;
mod block;
mod execute;
mod spin;
mod state;

use spin::SpinState;

/// Segmentation, bit 15 of the flag and control word. Always 0 on a Z8002.
pub const SEG: u16 = 0x8000;
/// System mode.
pub const SYSTEM: u16 = 0x4000;
/// Extended processor architecture: coprocessor instructions do not trap.
pub const EPA: u16 = 0x2000;
/// Vectored interrupts are enabled.
pub const VIE: u16 = 0x1000;
/// Non-vectored interrupts are enabled.
pub const NVIE: u16 = 0x0800;
/// Carry.
pub const C: u16 = 0x0080;
/// Zero.
pub const Z: u16 = 0x0040;
/// Sign.
pub const S: u16 = 0x0020;
/// Parity or overflow.
pub const PV: u16 = 0x0010;
/// Decimal adjust: the last byte operation was a subtraction.
pub const DA: u16 = 0x0008;
/// Half carry.
pub const H: u16 = 0x0004;
/// The bits of the flag and control word that exist.
const FCW_BITS: u16 = SYSTEM | EPA | VIE | NVIE | 0xFC;

/// Which interrupt the processor acknowledges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    /// `/NMI`.
    NonMaskable,
    /// `/NVI`.
    NonVectored,
    /// `/VI`.
    Vectored,
}

/// What the processor is connected to. `at` is the cycle the instruction started at. Words are at
/// even addresses, their high byte first; the processor drops a word address's lowest bit.
pub trait Bus {
    /// Reads a word of the program (instructions, and what `LDR` reads).
    fn fetch(&mut self, address: u16, at: u64) -> u16;

    /// Reads a word of data.
    fn read_word(&mut self, address: u16, at: u64) -> u16;

    /// Writes a word of data.
    fn write_word(&mut self, address: u16, value: u16, at: u64);

    /// Reads a byte of data. By default half of the word.
    #[inline(always)]
    fn read_byte(&mut self, address: u16, at: u64) -> u8 {
        let word = self.read_word(address & !1, at);
        if address & 1 == 0 { (word >> 8) as u8 } else { word as u8 }
    }

    /// Writes a byte of data.
    fn write_byte(&mut self, address: u16, value: u8, at: u64);

    /// Reads a word from a port (`special`: the special I/O space).
    fn input(&mut self, _port: u16, _special: bool, _at: u64) -> u16 {
        0xFFFF
    }

    /// Writes a word to a port.
    fn output(&mut self, _port: u16, _value: u16, _special: bool, _at: u64) {}

    /// Reads a byte from a port: by default the half of the word that an odd or even port is on.
    fn input_byte(&mut self, port: u16, special: bool, at: u64) -> u8 {
        let word = self.input(port, special, at);
        if port & 1 == 0 { (word >> 8) as u8 } else { word as u8 }
    }

    /// Writes a byte to a port: by default a word with the byte on both halves.
    fn output_byte(&mut self, port: u16, value: u8, special: bool, at: u64) {
        self.output(port, u16::from(value) * 0x0101, special, at);
    }

    /// The word on the bus as `interrupt` is acknowledged. A vectored one's low byte is its vector.
    fn acknowledge(&mut self, _interrupt: Interrupt, _at: u64) -> u16 {
        0xFFFF
    }

    /// Whether reading `address` has no effect and gives the same until the current
    /// [`Cpu::run`] ends, unless the program writes. Loops that read only such addresses are
    /// passed as waits. The default passes none.
    #[inline(always)]
    fn plain(&self, _address: u16) -> bool {
        false
    }
}

impl<B: Bus + ?Sized> Bus for &mut B {
    #[inline(always)]
    fn fetch(&mut self, address: u16, at: u64) -> u16 {
        (**self).fetch(address, at)
    }
    #[inline(always)]
    fn read_word(&mut self, address: u16, at: u64) -> u16 {
        (**self).read_word(address, at)
    }
    #[inline(always)]
    fn write_word(&mut self, address: u16, value: u16, at: u64) {
        (**self).write_word(address, value, at);
    }
    #[inline(always)]
    fn read_byte(&mut self, address: u16, at: u64) -> u8 {
        (**self).read_byte(address, at)
    }
    #[inline(always)]
    fn write_byte(&mut self, address: u16, value: u8, at: u64) {
        (**self).write_byte(address, value, at);
    }
    fn input(&mut self, port: u16, special: bool, at: u64) -> u16 {
        (**self).input(port, special, at)
    }
    fn output(&mut self, port: u16, value: u16, special: bool, at: u64) {
        (**self).output(port, value, special, at);
    }
    fn input_byte(&mut self, port: u16, special: bool, at: u64) -> u8 {
        (**self).input_byte(port, special, at)
    }
    fn output_byte(&mut self, port: u16, value: u8, special: bool, at: u64) {
        (**self).output_byte(port, value, special, at);
    }
    fn acknowledge(&mut self, interrupt: Interrupt, at: u64) -> u16 {
        (**self).acknowledge(interrupt, at)
    }
    #[inline(always)]
    fn plain(&self, address: u16) -> bool {
        (**self).plain(address)
    }
}

/// Entering an interrupt: a system call's 33 cycles and the acknowledge. An estimate.
const INTERRUPT_CYCLES: u64 = 37;
/// `/NMI` fell and was not taken yet.
const NMI: u16 = 0x8000;

/// The processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// R0 to R15. R15 is the stack pointer of the mode the processor is in.
    pub r: [u16; 16],
    /// The program counter.
    pub pc: u16,
    /// The flag and control word, written through [`Cpu::set_fcw`].
    fcw: u16,
    /// The stack pointer of the mode the processor is not in.
    pub other_sp: u16,
    /// The program status area pointer.
    pub psap: u16,
    /// The refresh counter, kept and never counted.
    pub refresh: u16,
    /// `HALT` waits for an interrupt.
    pub halted: bool,
    /// A block instruction stopped between two turns: the next one's start-up time has passed.
    repeating: bool,
    /// Interrupts asked for: [`NMI`], and [`VIE`] and [`NVIE`] for the lines they enable.
    lines: u16,
    cycles: u64,
    /// The end of the current run, where block instructions stop between turns.
    until: u64,
    spin: SpinState,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// The processor before its reset.
    #[must_use]
    pub fn new() -> Self {
        Self {
            r: [0; 16],
            pc: 0,
            fcw: SYSTEM,
            other_sp: 0,
            psap: 0,
            refresh: 0,
            halted: false,
            repeating: false,
            lines: 0,
            cycles: 0,
            until: 0,
            spin: SpinState::default(),
        }
    }

    /// `/RESET`: loads the flag and control word from address 2 and the program counter from
    /// address 4. The clock goes on, the registers stay.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        self.halted = false;
        self.repeating = false;
        self.lines &= !NMI;
        self.refresh = 0;
        self.psap = 0;
        let fcw = bus.fetch(2, self.cycles);
        self.set_fcw(fcw);
        self.pc = bus.fetch(4, self.cycles) & !1;
        self.spin.clear();
    }

    /// Cycles since power on.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Lets `cycles` pass without an instruction.
    pub fn stall(&mut self, cycles: u64) {
        self.cycles += cycles;
    }

    /// Sets the clock, for a processor held in reset while its machine goes on.
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// The flag and control word.
    #[inline(always)]
    #[must_use]
    pub const fn fcw(&self) -> u16 {
        self.fcw
    }

    /// Writes the flag and control word, changing stacks with the mode.
    pub fn set_fcw(&mut self, value: u16) {
        if (self.fcw ^ value) & SYSTEM != 0 {
            std::mem::swap(&mut self.r[15], &mut self.other_sp);
        }
        self.fcw = value & FCW_BITS;
    }

    /// Holds `/NVI` (non-vectored) or lets it go.
    #[inline]
    pub fn set_nvi(&mut self, held: bool) {
        self.lines = self.lines & !NVIE | if held { NVIE } else { 0 };
    }

    /// Holds `/VI` (vectored) or lets it go.
    #[inline]
    pub fn set_vi(&mut self, held: bool) {
        self.lines = self.lines & !VIE | if held { VIE } else { 0 };
    }

    /// `/NMI` falls.
    pub fn nmi(&mut self) {
        self.lines |= NMI;
    }

    /// Runs every instruction of waiting loops instead of passing whole turns (for comparisons).
    pub fn set_plain(&mut self, plain: bool) {
        self.spin.off = plain;
    }

    /// Whether the next step enters an interrupt.
    #[must_use]
    pub const fn interrupts(&self) -> bool {
        self.wanted() != 0
    }

    /// The interrupts asked for that the processor would take.
    #[inline(always)]
    const fn wanted(&self) -> u16 {
        self.lines & (self.fcw | NMI)
    }

    /// Runs whole instructions until cycle `until`.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.run_while(bus, until, |_| true);
    }

    /// As [`Cpu::run`], but stops after an instruction that makes `go_on` false, so that a machine
    /// can let an interrupt line go as soon as the program asks for it.
    #[inline(never)]
    pub fn run_while<B: Bus>(&mut self, bus: &mut B, until: u64, go_on: impl Fn(&B) -> bool) {
        self.until = until;
        while self.cycles < until && go_on(bus) {
            if self.wanted() != 0 {
                self.interrupt(bus);
                continue;
            }
            if self.halted {
                // The manual: 8 cycles, then refresh cycles of 3 until an interrupt.
                self.cycles += (until - self.cycles).div_ceil(3) * 3;
                return;
            }
            self.exec(bus);
            if self.spin.ask {
                self.pass_wait(bus, until);
            }
        }
    }

    /// Runs one instruction, one turn of a block instruction, or enters an interrupt.
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        self.until = 0;
        if self.wanted() != 0 {
            self.interrupt(bus);
        } else if self.halted {
            self.cycles += 3;
        } else {
            self.exec(bus);
        }
        self.spin.ask = false;
    }

    /// Enters the interrupt of the highest priority: non-maskable, vectored, non-vectored.
    #[cold]
    fn interrupt<B: Bus>(&mut self, bus: &mut B) {
        self.halted = false;
        self.repeating = false;
        self.spin.clear();
        let wanted = self.wanted();
        let at = self.cycles;
        let (kind, entry) = if wanted & NMI != 0 {
            self.lines &= !NMI;
            (Interrupt::NonMaskable, 0x14)
        } else if wanted & VIE != 0 {
            (Interrupt::Vectored, 0x1C)
        } else {
            (Interrupt::NonVectored, 0x18)
        };
        let identifier = bus.acknowledge(kind, at);
        self.enter(bus, identifier, entry, self.pc);
        self.cycles += INTERRUPT_CYCLES;
    }

    /// Saves the program status and `identifier` on the system stack and loads the new status from
    /// `entry` of the program status area.
    fn enter<B: Bus>(&mut self, bus: &mut B, identifier: u16, entry: u16, pc: u16) {
        let at = self.cycles;
        let old = self.fcw;
        self.set_fcw(old | SYSTEM);
        for value in [pc, old, identifier] {
            self.r[15] = self.r[15].wrapping_sub(2);
            bus.write_word(self.r[15] & !1, value, at);
        }
        let area = self.psap.wrapping_add(entry);
        let fcw = bus.fetch(area, at);
        // Vectored: one status word for all, then a program counter for each vector.
        let vector = if entry == 0x1C { (identifier & 0xFF) * 2 } else { 0 };
        self.pc = bus.fetch(area.wrapping_add(2).wrapping_add(vector), at) & !1;
        self.set_fcw(fcw);
    }
}
