//! The Intel 8080, our own implementation from public Intel documentation, exact to each bus
//! cycle.
//!
//! **What it rests on** is listed in the crate's `README.md`. Comments cite the *Intel 8080
//! Microcomputer Systems User's Manual* (September 1975) as "the manual" and the *Intel 8080
//! Assembly Language Programming Manual* (1975) as "the programming manual".
//!
//! # The contract with a machine
//!
//! - **Time** is counted in the CPU's own clock cycles (T-states) since power on: [`Cpu::cycles`].
//!   The machine converts it to its own clock. The CPU only ever moves it forward.
//! - **Every access names its cycle** (`at`): T2 of each machine cycle (opcode fetch, memory read
//!   or write, I/O read or write, or interrupt acknowledge). Within one instruction, `at` never
//!   goes backward, so a machine can catch its other chips up lazily.
//! - **Interrupts:** a machine can either drive the level-sensitive `INT` line via [`Bus::int`]
//!   and supply the bus opcode via [`Bus::acknowledge`], or latch an interrupt opcode directly via
//!   [`Cpu::interrupt`] or [`Cpu::rst`] (for example `cpu.rst(1)` and `cpu.rst(2)` on Midway 8080
//!   arcade hardware).
//! - **Doing nothing:** while halted (`HLT`), [`Cpu::run`] asks [`Bus::next_interrupt`] and skips
//!   ahead in 4-cycle increments up to `until` or the next possible interrupt.
//! - It allocates nothing, has no threads and no `unsafe`, and its state is plain data
//!   ([`forge_state::Stateful`]).
//!
//! ```
//! use forge_i8080::{Bus, Cpu};
//!
//! struct Machine {
//!     memory: Vec<u8>,
//! }
//!
//! impl Bus for Machine {
//!     fn read(&mut self, address: u16, _at: u64) -> u8 {
//!         self.memory[usize::from(address)]
//!     }
//!     fn write(&mut self, address: u16, value: u8, _at: u64) {
//!         self.memory[usize::from(address)] = value;
//!     }
//! }
//!
//! let mut machine = Machine { memory: vec![0; 0x10000] };
//! machine.memory[..3].copy_from_slice(&[0x3E, 0x42, 0x76]); // MVI A,$42; HLT
//! let mut cpu = Cpu::new();
//! cpu.run(&mut machine, 100);
//! assert_eq!((cpu.a, cpu.pc, cpu.halted), (0x42, 3, true));
//! assert!(cpu.cycles() >= 100);
//! ```
#![forbid(unsafe_code)]

mod alu;
mod execute;
mod state;

/// What the CPU is connected to. Every method receives the T-state `at` of the access.
///
/// `at` is T2 of the machine cycle in which the access occurs (opcode fetch, memory read/write,
/// I/O read/write, or interrupt acknowledge), so a cycle starting at `t` names `t + 1`.
pub trait Bus {
    /// An opcode fetch (M1 cycle). By default the same as [`Bus::read`].
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.read(address, at)
    }

    /// A memory read.
    fn read(&mut self, address: u16, at: u64) -> u8;

    /// A memory write.
    fn write(&mut self, address: u16, value: u8, at: u64);

    /// An I/O port read (`IN port`). Defaults to `0xFF` (open bus).
    fn input(&mut self, port: u8, at: u64) -> u8 {
        let _ = (port, at);
        0xFF
    }

    /// An I/O port write (`OUT port`). Defaults to a no-op.
    fn output(&mut self, port: u8, value: u8, at: u64) {
        let _ = (port, value, at);
    }

    /// The `INT` pin at cycle `at`: true while an interrupt request is active.
    fn int(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// The first cycle at or after `at` where [`Bus::int`] could return true, without any further
    /// memory write, I/O access or interrupt acknowledge (memory reads and fetches must not change
    /// it). `u64::MAX` for never.
    ///
    /// [`Cpu::run`] asks this after seeing `INT` low, and avoids polling [`Bus::int`] until that
    /// cycle unless a write, I/O access or acknowledge occurs first. A halted CPU also skips to it.
    /// The default returns `at` (no skipping).
    fn next_interrupt(&mut self, at: u64) -> u64 {
        at
    }

    /// The opcode driven onto the data bus during an interrupt acknowledge (`INTA`) cycle.
    /// Typically an `RST n` instruction (`0xC7 | (n << 3)`). Defaults to `0xFF` (`RST 7`).
    fn acknowledge(&mut self, at: u64) -> u8 {
        let _ = at;
        0xFF
    }
}

/// A bus wrapper that notices accesses capable of altering when `INT` asserts: memory writes,
/// I/O reads/writes, and interrupt acknowledges.
struct Watched<'a, B: Bus> {
    bus: &'a mut B,
    touched: bool,
}

impl<B: Bus> Bus for Watched<'_, B> {
    #[inline(always)]
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.bus.fetch(address, at)
    }

    #[inline(always)]
    fn read(&mut self, address: u16, at: u64) -> u8 {
        self.bus.read(address, at)
    }

    #[inline(always)]
    fn write(&mut self, address: u16, value: u8, at: u64) {
        self.touched = true;
        self.bus.write(address, value, at);
    }

    #[inline(always)]
    fn input(&mut self, port: u8, at: u64) -> u8 {
        self.touched = true;
        self.bus.input(port, at)
    }

    #[inline(always)]
    fn output(&mut self, port: u8, value: u8, at: u64) {
        self.touched = true;
        self.bus.output(port, value, at);
    }

    #[inline(always)]
    fn int(&mut self, at: u64) -> bool {
        self.bus.int(at)
    }

    #[inline(always)]
    fn next_interrupt(&mut self, at: u64) -> u64 {
        self.bus.next_interrupt(at)
    }

    #[inline(always)]
    fn acknowledge(&mut self, at: u64) -> u8 {
        self.touched = true;
        self.bus.acknowledge(at)
    }
}

/// The bits of [`Cpu::f`], the Intel 8080 condition flags (the manual, "Condition Bits").
///
/// Bit 1 is always 1, and bits 3 and 5 are always 0.
pub mod flag {
    /// Carry (bit 0).
    pub const CY: u8 = 0x01;
    /// Fixed 1 bit (bit 1): always 1 in the 8080 status word.
    pub const ONE: u8 = 0x02;
    /// Parity (bit 2): 1 when the 8-bit result has an even number of 1 bits.
    pub const P: u8 = 0x04;
    /// Auxiliary carry (bit 4): carry out of bit 3.
    pub const AC: u8 = 0x10;
    /// Zero (bit 6): 1 when the 8-bit result is zero.
    pub const Z: u8 = 0x40;
    /// Sign (bit 7): bit 7 of the 8-bit result.
    pub const S: u8 = 0x80;
    /// Mask of the five writable condition flags (`S | Z | AC | P | CY`).
    pub const MASK: u8 = S | Z | AC | P | CY;

    /// Normalizes a raw flag byte to Intel 8080 fixed bits (bit 1 = 1, bits 3 and 5 = 0).
    #[inline(always)]
    #[must_use]
    pub const fn normalize(value: u8) -> u8 {
        (value & MASK) | ONE
    }
}

/// An Intel 8080: all of its registers and internal state as plain data.
///
/// Registers are public for tests, debuggers, and machines that initialize state directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// The accumulator.
    pub a: u8,
    /// Condition flags ([`flag`]). Bit 1 is always 1; bits 3 and 5 are always 0.
    pub f: u8,
    /// Register pair B (high byte) and C (low byte).
    pub bc: u16,
    /// Register pair D (high byte) and E (low byte).
    pub de: u16,
    /// Register pair H (high byte) and L (low byte).
    pub hl: u16,
    /// The stack pointer.
    pub sp: u16,
    /// The program counter. While halted, it points to the byte after `HLT`.
    pub pc: u16,
    /// Interrupt Enable flip-flop (`INTE`).
    pub inte: bool,
    /// Set by `EI` so interrupts are inhibited until the instruction after `EI` finishes.
    pub ei_delay: bool,
    /// Set by `HLT` until an interrupt or reset arrives.
    pub halted: bool,
    /// Whether an interrupt opcode injected via [`Cpu::interrupt`] or [`Cpu::rst`] is pending.
    pub int_pending: bool,
    /// The opcode waiting to execute when [`Cpu::int_pending`] is true.
    pub int_opcode: u8,
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// A freshly powered-on 8080: PC and registers zeroed, fixed flag bit 1 set (`0x02`),
    /// interrupts disabled, not halted, 0 cycles elapsed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            a: 0,
            f: flag::ONE,
            bc: 0,
            de: 0,
            hl: 0,
            sp: 0,
            pc: 0,
            inte: false,
            ei_delay: false,
            halted: false,
            int_pending: false,
            int_opcode: 0xFF,
            cycles: 0,
        }
    }

    /// Total T-states executed since power on.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Sets the states counted, for a machine that ran the processor at another speed than its own.
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// Asserts `RESET` (the manual, "Reset"): clears `PC`, disables interrupts (`INTE = 0`),
    /// exits `HLT`, and clears any latched interrupt request. General registers, `SP`, `A`, and
    /// flags retain their values, matching Intel 8080A hardware.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.inte = false;
        self.ei_delay = false;
        self.halted = false;
        self.int_pending = false;
    }

    /// High byte of [`Cpu::bc`].
    #[inline(always)]
    #[must_use]
    pub const fn b(&self) -> u8 {
        (self.bc >> 8) as u8
    }

    /// Low byte of [`Cpu::bc`].
    #[inline(always)]
    #[must_use]
    pub const fn c(&self) -> u8 {
        self.bc as u8
    }

    /// High byte of [`Cpu::de`].
    #[inline(always)]
    #[must_use]
    pub const fn d(&self) -> u8 {
        (self.de >> 8) as u8
    }

    /// Low byte of [`Cpu::de`].
    #[inline(always)]
    #[must_use]
    pub const fn e(&self) -> u8 {
        self.de as u8
    }

    /// High byte of [`Cpu::hl`].
    #[inline(always)]
    #[must_use]
    pub const fn h(&self) -> u8 {
        (self.hl >> 8) as u8
    }

    /// Low byte of [`Cpu::hl`].
    #[inline(always)]
    #[must_use]
    pub const fn l(&self) -> u8 {
        self.hl as u8
    }

    /// Sets the high byte of [`Cpu::bc`].
    #[inline(always)]
    pub fn set_b(&mut self, value: u8) {
        self.bc = (u16::from(value) << 8) | (self.bc & 0x00FF);
    }

    /// Sets the low byte of [`Cpu::bc`].
    #[inline(always)]
    pub fn set_c(&mut self, value: u8) {
        self.bc = (self.bc & 0xFF00) | u16::from(value);
    }

    /// Sets the high byte of [`Cpu::de`].
    #[inline(always)]
    pub fn set_d(&mut self, value: u8) {
        self.de = (u16::from(value) << 8) | (self.de & 0x00FF);
    }

    /// Sets the low byte of [`Cpu::de`].
    #[inline(always)]
    pub fn set_e(&mut self, value: u8) {
        self.de = (self.de & 0xFF00) | u16::from(value);
    }

    /// Sets the high byte of [`Cpu::hl`].
    #[inline(always)]
    pub fn set_h(&mut self, value: u8) {
        self.hl = (u16::from(value) << 8) | (self.hl & 0x00FF);
    }

    /// Sets the low byte of [`Cpu::hl`].
    #[inline(always)]
    pub fn set_l(&mut self, value: u8) {
        self.hl = (self.hl & 0xFF00) | u16::from(value);
    }

    /// Program Status Word: `A` in the high byte, normalized `F` in the low byte.
    #[inline(always)]
    #[must_use]
    pub const fn psw(&self) -> u16 {
        ((self.a as u16) << 8) | (flag::normalize(self.f) as u16)
    }

    /// Sets `A` from the high byte and normalized `F` from the low byte.
    #[inline(always)]
    pub fn set_psw(&mut self, value: u16) {
        self.a = (value >> 8) as u8;
        self.f = flag::normalize(value as u8);
    }

    /// Latches an external interrupt with the opcode that the bus would supply during `INTA`.
    ///
    /// The interrupt is acknowledged as soon as `INTE` is enabled and not in the one-instruction
    /// `EI` delay. Calling this again before acknowledgement replaces the pending opcode.
    pub fn interrupt(&mut self, opcode: u8) {
        self.int_pending = true;
        self.int_opcode = opcode;
    }

    /// Convenience wrapper around [`Cpu::interrupt`] for `RST 0`..=`RST 7` (vectors `0x0000`
    /// through `0x0038` in steps of 8). For example, Midway 8080 / Space Invaders uses
    /// `cpu.rst(1)` (mid-screen, `0x0008`) and `cpu.rst(2)` (vblank, `0x0010`).
    pub fn rst(&mut self, vector: u8) {
        self.interrupt(0xC7 | ((vector & 7) << 3));
    }

    /// Clears any interrupt previously latched via [`Cpu::interrupt`] or [`Cpu::rst`].
    pub fn clear_interrupt(&mut self) {
        self.int_pending = false;
    }

    /// Runs whole instructions (and interrupts) until [`Cpu::cycles`] is at least `until`.
    ///
    /// Uses [`Bus::next_interrupt`] to avoid polling [`Bus::int`] on every instruction and to
    /// skip idle cycles while halted, producing the same observable behavior as calling
    /// [`Cpu::step`] in a loop.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        let mut bus = Watched { bus, touched: false };
        let mut quiet_int: u64 = 0;
        while self.cycles < until {
            if self.halted {
                self.skip_halted(bus.bus, until);
                if self.cycles >= until {
                    break;
                }
            }
            if bus.touched {
                bus.touched = false;
                quiet_int = 0;
            }
            self.step_ahead(&mut bus, Some(&mut quiet_int));
        }
    }

    /// Executes one instruction, one interrupt acknowledge sequence, or 4 idle T-states while
    /// halted. Returns the number of T-states elapsed in this step.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let before = self.cycles;
        self.step_ahead(bus, None);
        (self.cycles - before) as u32
    }

    /// Core single-step implementation shared by [`Cpu::step`] and [`Cpu::run`].
    #[inline(always)]
    fn step_ahead(&mut self, bus: &mut impl Bus, quiet_int: Option<&mut u64>) {
        // The 8080 samples INT during the last T-state of the preceding instruction or while
        // halted (the manual, "Interrupt Sequences").
        if self.inte && !self.ei_delay {
            if self.int_pending {
                self.int_pending = false;
                let opcode = self.int_opcode;
                self.take_int(bus, opcode);
                return;
            }
            let at = self.cycles.saturating_sub(1);
            let asserted = match quiet_int {
                None => bus.int(at),
                Some(quiet) if at >= *quiet => {
                    let asserted = bus.int(at);
                    *quiet = if asserted { 0 } else { bus.next_interrupt(at) };
                    asserted
                }
                Some(_) => false,
            };
            if asserted {
                let opcode = bus.acknowledge(self.cycles + 1);
                self.take_int(bus, opcode);
                return;
            }
        }

        // Entering the next instruction clears the one-instruction EI delay.
        self.ei_delay = false;

        if self.halted {
            // While halted, advance 4 T-states per step without issuing bus reads so skipping
            // halted cycles produces identical bus traffic.
            self.cycles += 4;
            return;
        }

        let op = self.fetch_opcode(bus);
        self.execute(bus, op);
    }

    /// Skips halted idle steps (4 T-states each) up to `until` or the earliest cycle where an
    /// interrupt could be asserted.
    fn skip_halted(&mut self, bus: &mut impl Bus, until: u64) {
        if self.ei_delay {
            return;
        }
        let start = self.cycles;
        let first_sample = start.saturating_sub(1);
        let mut count = (until - start).div_ceil(4);
        if self.inte {
            if self.int_pending {
                return;
            }
            let next = bus.next_interrupt(first_sample);
            count = count.min(next.saturating_sub(first_sample).div_ceil(4));
        }
        if count > 0 {
            self.cycles += count * 4;
        }
    }

    /// Executes an acknowledged interrupt opcode without incrementing `PC` for the M1 fetch.
    ///
    /// On the Intel 8080A, `INTA` replaces M1 without adding extra wait states, so an `RST n`
    /// interrupt takes 11 T-states (5 M1 + 3 push high + 3 push low), matching a normal `RST n`
    /// instruction (the manual, "Interrupt Sequences").
    fn take_int(&mut self, bus: &mut impl Bus, opcode: u8) {
        self.halted = false;
        self.inte = false;
        self.ei_delay = false;
        self.cycles += 4;
        self.execute(bus, opcode);
    }
}
