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

    /// An 8085's `SID` pin, which `RIM` reads. Defaults to low.
    fn serial_in(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// `SIM` drives an 8085's `SOD` pin. Defaults to a no-op.
    fn serial_out(&mut self, high: bool, at: u64) {
        let _ = (high, at);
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

    fn serial_in(&mut self, at: u64) -> bool {
        self.bus.serial_in(at)
    }

    fn serial_out(&mut self, high: bool, at: u64) {
        self.touched = true;
        self.bus.serial_out(high, at);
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
    /// An 8085A: its states and its two more instructions.
    i8085: bool,
    /// The 8085's interrupt masks (bits 0 to 2 for `RST 5.5` to `RST 7.5`).
    masks: u8,
    /// `RST 7.5` rose and was not taken.
    rst75: bool,
    /// What `INTE` was before a `TRAP`, for the first `RIM` after it.
    before_trap: Option<bool>,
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
            i8085: false,
            masks: 7,
            rst75: false,
            before_trap: None,
        }
    }

    /// An Intel 8085A at power on: the same instructions in its own number of T-states, and `RIM`
    /// and `SIM`, with its serial pins, [`Cpu::rst75`] and [`Cpu::trap`], but without `RST 5.5` and
    /// `RST 6.5`. Its undocumented instructions and flags are the 8080's.
    #[must_use]
    pub const fn new_8085() -> Self {
        let mut cpu = Self::new();
        cpu.i8085 = true;
        cpu
    }

    /// The 8085's `RST 7.5` pin rises, which the chip remembers until it takes the interrupt or
    /// `SIM` forgets it.
    pub const fn rst75(&mut self) {
        self.rst75 = true;
    }

    /// The 8085's `TRAP` pin rises: the interrupt that nothing holds back, after the instruction
    /// that has just run.
    pub fn trap(&mut self, bus: &mut impl Bus) {
        let before = self.inte;
        self.take_int(bus, 0xFF);
        self.cycles += 1;
        self.pc = 0x24;
        self.before_trap = Some(before);
    }

    const fn rst75_taken(&self) -> bool {
        self.rst75 && self.masks & 4 == 0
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
        self.masks = 7;
        self.rst75 = false;
        self.before_trap = None;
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
            if self.i8085 && self.rst75_taken() {
                self.rst75 = false;
                // As RST 7, a state longer and to another address.
                self.take_int(bus, 0xFF);
                self.cycles += 1;
                self.pc = 0x3C;
                return;
            }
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
        if self.i8085 {
            self.execute_8085(bus, op);
        } else {
            self.execute(bus, op);
        }
    }

    /// An 8085A's instruction: the 8080's, and then the T-states that it has more or fewer
    /// (Intel, *MCS-80/85 Family User's Manual*, "8085A instruction set").
    fn execute_8085(&mut self, bus: &mut impl Bus, op: u8) {
        let taken = self.condition(op >> 3);
        self.execute(bus, op);
        let more: i8 = match op {
            0x76 => -2,
            0x40..=0x7F if op & 7 != 6 && op & 0x38 != 0x30 => -1,
            // INR and DCR of a register.
            0x00..=0x3F if matches!(op & 7, 4 | 5) && op & 0x38 != 0x30 => -1,
            // INX, DCX, PCHL, SPHL, PUSH, CALL, RST and the conditional returns.
            0x00..=0x3F if op & 7 == 3 => 1,
            0xE9 | 0xF9 | 0xC5 | 0xD5 | 0xE5 | 0xF5 | 0xCD => 1,
            0xC0..=0xFF if matches!(op & 7, 0 | 7) => 1,
            0xE3 => -2,
            // The conditional calls and jumps leave their address unread when they are not taken.
            0xC0..=0xFF if op & 7 == 4 => {
                if taken {
                    1
                } else {
                    -2
                }
            }
            0xC0..=0xFF if op & 7 == 2 && !taken => -3,
            _ => 0,
        };
        self.cycles = self.cycles.wrapping_add_signed(i64::from(more));
        match op {
            0x20 => {
                let enabled = self.before_trap.take().unwrap_or(self.inte);
                self.a = self.masks
                    | u8::from(enabled) << 3
                    | u8::from(self.rst75) << 6
                    | u8::from(bus.serial_in(self.cycles)) << 7;
            }
            0x30 => {
                if self.a & 0x08 != 0 {
                    self.masks = self.a & 7;
                }
                self.rst75 &= self.a & 0x10 == 0;
                if self.a & 0x40 != 0 {
                    bus.serial_out(self.a & 0x80 != 0, self.cycles);
                }
            }
            // ANA and ANI set the auxiliary carry.
            0xA0..=0xA7 | 0xE6 => self.f |= flag::AC,
            _ => {}
        }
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
            if self.int_pending || self.rst75_taken() {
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

#[cfg(test)]
mod tests_8085 {
    use super::{Bus, Cpu};

    struct Memory([u8; 0x100]);

    impl Bus for Memory {
        fn read(&mut self, address: u16, _at: u64) -> u8 {
            self.0[usize::from(address & 0xFF)]
        }
        fn write(&mut self, address: u16, value: u8, _at: u64) {
            self.0[usize::from(address & 0xFF)] = value;
        }
    }

    #[test]
    fn an_8085_has_the_manuals_states() {
        // Each with the zero flag clear: MOV B,C; INR B; INX B; PUSH B; JZ; JNZ; CZ; RNZ taken.
        let cases: [(&[u8], u32, u32); 9] = [
            (&[0x41], 5, 4),
            (&[0x04], 5, 4),
            (&[0x03], 5, 6),
            (&[0xC5], 11, 12),
            (&[0xCA, 9, 0], 10, 7),
            (&[0xC2, 9, 0], 10, 10),
            (&[0xCC, 9, 0], 11, 9),
            (&[0xC0], 11, 12),
            (&[0xE3], 18, 16),
        ];
        for (code, old, new) in cases {
            for (mut cpu, states) in [(Cpu::new(), old), (Cpu::new_8085(), new)] {
                let mut m = Memory([0; 0x100]);
                m.0[..code.len()].copy_from_slice(code);
                cpu.sp = 0x80;
                assert_eq!(cpu.step(&mut m), states, "{code:02X?}");
            }
        }
    }

    #[test]
    fn rst_7_5_waits_until_it_is_let_in_and_sod_follows_sim() {
        struct Pins(Memory, bool);
        impl Bus for Pins {
            fn read(&mut self, address: u16, at: u64) -> u8 {
                self.0.read(address, at)
            }
            fn write(&mut self, address: u16, value: u8, at: u64) {
                self.0.write(address, value, at);
            }
            fn serial_in(&mut self, _at: u64) -> bool {
                true
            }
            fn serial_out(&mut self, high: bool, _at: u64) {
                self.1 = high;
            }
        }
        let mut m = Pins(Memory([0; 0x100]), false);
        // EI; MVI A,0C8h; SIM: nothing is masked, and SOD is high. RIM is at 3Ch.
        m.0.0[..4].copy_from_slice(&[0xFB, 0x3E, 0xC8, 0x30]);
        m.0.0[0x3C] = 0x20;
        let mut cpu = Cpu::new_8085();
        cpu.sp = 0x80;
        cpu.rst75();
        for _ in 0..3 {
            cpu.step(&mut m);
        }
        assert_eq!((cpu.pc, m.1), (4, true));
        assert_eq!(cpu.step(&mut m), 12);
        assert_eq!((cpu.pc, m.0.0[0x7E]), (0x3C, 4));
        cpu.step(&mut m);
        assert_eq!(cpu.a, 0x80, "SID is high, and nothing is masked, pending or let in");
    }

    #[test]
    fn trap_comes_through_a_di_and_the_next_rim_says_what_was_let_in() {
        for before in [false, true] {
            let mut m = Memory([0; 0x100]);
            // RIM twice.
            m.0[0x24..0x26].copy_from_slice(&[0x20, 0x20]);
            let mut cpu = Cpu::new_8085();
            (cpu.sp, cpu.pc, cpu.inte, cpu.halted) = (0x80, 0x50, before, true);
            cpu.trap(&mut m);
            assert_eq!((cpu.pc, m.0[0x7E], cpu.inte, cpu.cycles()), (0x24, 0x50, false, 12));
            cpu.step(&mut m);
            assert_eq!(cpu.a & 8 != 0, before);
            cpu.step(&mut m);
            assert_eq!(cpu.a & 8, 0);
        }
    }
}
