//! The Signetics 2650 / 2650A microprocessor, our own implementation from public Signetics
//! documentation.
//!
//! **What it rests on** is listed in the crate's `README.md`. Comments cite the *Signetics 2650
//! Microprocessor Manual* and *Signetics 2650A Datasheet* as "the manual".
//!
//! # The contract with a machine
//!
//! - **Time** is counted in Signetics 2650 **processor cycles** since power on: [`Cpu::cycles`].
//!   On the 2650 / 2650A, 1 processor cycle equals [`CLOCKS_PER_CYCLE`] (3) external clock
//!   periods. The CPU only ever moves time forward.
//! - **Every access names its processor cycle** (`at`): opcode fetch, operand read, indirect
//!   pointer fetch, memory read/write, I/O port access, `Sense`/`Flag` pin access, and interrupt
//!   vector read. Within one instruction, `at` never goes backward, so a machine can catch its
//!   other chips up lazily.
//! - **15-bit paged addressing:** memory spans `0x0000..=0x7FFF` (four 8 KB pages, selected by
//!   bits 14..13). Normal sequential fetches, relative addressing, and indexing wrap strictly
//!   within the current 8 KB page (`0x1FFF`); only absolute branches, indirect targets, zero-page
//!   branches, and returns change the 2-bit page field.
//! - **Interrupts:** when `PSU.II == 0`, [`Cpu::step`] and [`Cpu::run`] sample [`Bus::int`]. When
//!   asserted, the CPU exits `HALT`, sets `PSU.II = 1`, pushes `PC` onto the 8-level Return
//!   Address Stack, reads the 8-bit vector byte via [`Bus::int_vector`], and branches via
//!   zero-page relative (direct or indirect) addressing.
//! - **Doing nothing:** while halted (`HALT`), [`Cpu::run`] asks [`Bus::next_interrupt`] and skips
//!   ahead in 1-cycle increments up to `until` or the next possible interrupt.
//! - It allocates nothing, has no threads and no `unsafe`, and its state is plain data
//!   ([`forge_state::Stateful`]).
//!
//! ```
//! use forge_s2650::{Bus, Cpu};
//!
//! struct Machine {
//!     memory: Vec<u8>,
//! }
//!
//! impl Bus for Machine {
//!     fn read(&mut self, address: u16, _at: u64) -> u8 {
//!         self.memory[usize::from(address & 0x7FFF)]
//!     }
//!     fn write(&mut self, address: u16, value: u8, _at: u64) {
//!         self.memory[usize::from(address & 0x7FFF)] = value;
//!     }
//! }
//!
//! let mut machine = Machine { memory: vec![0; 0x8000] };
//! // LODI,r0 $42; HALT
//! machine.memory[..3].copy_from_slice(&[0x04, 0x42, 0x40]);
//! let mut cpu = Cpu::new();
//! cpu.run(&mut machine, 10);
//! assert_eq!((cpu.r0, cpu.pc, cpu.halted), (0x42, 3, true));
//! assert!(cpu.cycles() >= 10);
//! ```
#![forbid(unsafe_code)]

mod alu;
mod execute;
mod state;

/// Number of external clock periods per Signetics 2650 / 2650A processor cycle.
pub const CLOCKS_PER_CYCLE: u64 = 3;

/// What the Signetics 2650 is connected to. Every method receives the processor cycle `at` of the
/// access.
pub trait Bus {
    /// An opcode fetch from the 15-bit address space (`0x0000..=0x7FFF`). By default the same as
    /// [`Bus::read`].
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.read(address, at)
    }

    /// A memory read from the 15-bit address space (`0x0000..=0x7FFF`).
    fn read(&mut self, address: u16, at: u64) -> u8;

    /// A memory write to the 15-bit address space (`0x0000..=0x7FFF`).
    fn write(&mut self, address: u16, value: u8, at: u64);

    /// A non-extended Data I/O read (`REDD`). Defaults to `0xFF` (open bus).
    fn read_data(&mut self, at: u64) -> u8 {
        let _ = at;
        0xFF
    }

    /// A non-extended Data I/O write (`WRTD`). Defaults to a no-op.
    fn write_data(&mut self, value: u8, at: u64) {
        let _ = (value, at);
    }

    /// A non-extended Control I/O read (`REDC`). Defaults to `0xFF` (open bus).
    fn read_ctrl(&mut self, at: u64) -> u8 {
        let _ = at;
        0xFF
    }

    /// A non-extended Control I/O write (`WRTC`). Defaults to a no-op.
    fn write_ctrl(&mut self, value: u8, at: u64) {
        let _ = (value, at);
    }

    /// An extended I/O port read (`REDE`). Defaults to `0xFF` (open bus).
    fn read_ext(&mut self, port: u8, at: u64) -> u8 {
        let _ = (port, at);
        0xFF
    }

    /// An extended I/O port write (`WRTE`). Defaults to a no-op.
    fn write_ext(&mut self, port: u8, value: u8, at: u64) {
        let _ = (port, value, at);
    }

    /// Samples the external `SENSE` input pin (reflected in `PSU` bit 7 on `SPSU` and `TPSU`).
    /// Defaults to `false`.
    fn sense(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// Drives the external `FLAG` output pin (`PSU` bit 6, updated by `LPSU`, `PPSU`, and `CPSU`).
    /// Defaults to a no-op.
    fn set_flag(&mut self, flag: bool, at: u64) {
        let _ = (flag, at);
    }

    /// The `INTREQ` pin at processor cycle `at`: true while an interrupt request is active.
    fn int(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// The first processor cycle at or after `at` where [`Bus::int`] could return true, without
    /// any further memory write, I/O access, flag output change, or interrupt vector read (memory
    /// reads, fetches, and `sense` samples must not change it). `u64::MAX` for never.
    ///
    /// [`Cpu::run`] asks this after seeing `INTREQ` low, and avoids polling [`Bus::int`] until
    /// that cycle unless a side-effecting access occurs first. A halted CPU also skips to it.
    /// The default returns `at` (no skipping).
    fn next_interrupt(&mut self, at: u64) -> u64 {
        at
    }

    /// The 8-bit zero-page relative vector byte driven onto the data bus during interrupt
    /// acknowledge (`INTACK`). Bit 7 selects indirect addressing; bits 6..0 are a signed 7-bit
    /// offset relative to `0x0000`. Defaults to `0x00`.
    fn int_vector(&mut self, at: u64) -> u8 {
        let _ = at;
        0x00
    }
}

/// Bus wrapper tracking side-effecting accesses that can alter when `INTREQ` asserts.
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
    fn read_data(&mut self, at: u64) -> u8 {
        self.touched = true;
        self.bus.read_data(at)
    }

    #[inline(always)]
    fn write_data(&mut self, value: u8, at: u64) {
        self.touched = true;
        self.bus.write_data(value, at);
    }

    #[inline(always)]
    fn read_ctrl(&mut self, at: u64) -> u8 {
        self.touched = true;
        self.bus.read_ctrl(at)
    }

    #[inline(always)]
    fn write_ctrl(&mut self, value: u8, at: u64) {
        self.touched = true;
        self.bus.write_ctrl(value, at);
    }

    #[inline(always)]
    fn read_ext(&mut self, port: u8, at: u64) -> u8 {
        self.touched = true;
        self.bus.read_ext(port, at)
    }

    #[inline(always)]
    fn write_ext(&mut self, port: u8, value: u8, at: u64) {
        self.touched = true;
        self.bus.write_ext(port, value, at);
    }

    #[inline(always)]
    fn sense(&mut self, at: u64) -> bool {
        self.bus.sense(at)
    }

    #[inline(always)]
    fn set_flag(&mut self, flag: bool, at: u64) {
        self.touched = true;
        self.bus.set_flag(flag, at);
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
    fn int_vector(&mut self, at: u64) -> u8 {
        self.touched = true;
        self.bus.int_vector(at)
    }
}

/// Bit definitions for [`Cpu::psu`] (Program Status Upper).
///
/// Bits 4..3 are unused (always 0). Bit 7 (`S`) is the read-only external `SENSE` pin, sampled
/// live from [`Bus::sense`] during `SPSU` and `TPSU`.
pub mod psu {
    /// Sense input pin (bit 7): read-only via `SPSU` and `TPSU`, sampled from [`crate::Bus::sense`].
    pub const S: u8 = 0x80;
    /// Flag output pin (bit 6): writable via `LPSU`, `PPSU`, and `CPSU`.
    pub const F: u8 = 0x40;
    /// Interrupt Inhibit (bit 5): `1` disables interrupts, `0` enables them.
    pub const II: u8 = 0x20;
    /// Unused bits (bits 4..3): always read as `0`.
    pub const UNUSED_MASK: u8 = 0x18;
    /// 3-bit Return Address Stack Pointer (`SP`, bits 2..0, range `0..=7`).
    pub const SP_MASK: u8 = 0x07;
    /// Mask of internal writable `PSU` bits (`F | II | SP_MASK`).
    pub const WRITABLE_MASK: u8 = F | II | SP_MASK;
}

/// Bit definitions for [`Cpu::psl`] (Program Status Lower).
pub mod psl {
    /// Condition Code field mask (bits 7..6).
    pub const CC_MASK: u8 = 0xC0;
    /// Bit shift of the Condition Code field.
    pub const CC_SHIFT: u8 = 6;
    /// Condition Code `00`: Zero / Equal / all tested mask bits are 1.
    pub const CC_EQ: u8 = 0x00;
    /// Condition Code `01`: Positive / Greater Than.
    pub const CC_GT: u8 = 0x40;
    /// Condition Code `10`: Negative / Less Than / not all tested mask bits are 1.
    pub const CC_LT: u8 = 0x80;
    /// Condition Code `11`: Unused / special (never generated by ALU ops; set only via `LPSL`/`PPSL`).
    pub const CC_UN: u8 = 0xC0;
    /// Interdigit Carry (bit 5): carry/inverted-borrow out of bit 3 (or result bit 5 on `WC=1` rotates).
    pub const IDC: u8 = 0x20;
    /// Register Bank Select (bit 4): `0` selects bank 0 (`R1..R3`), `1` selects bank 1 (`R1'..R3'`).
    pub const RS: u8 = 0x10;
    /// With Carry (bit 3): enables carry/borrow in `ADD`, `SUB`, `RRL`, and `RRR`.
    pub const WC: u8 = 0x08;
    /// Overflow (bit 2): signed two's-complement overflow.
    pub const OVF: u8 = 0x04;
    /// Compare Mode (bit 1): `0` = signed arithmetic compare, `1` = unsigned logical compare.
    pub const COM: u8 = 0x02;
    /// Carry / Inverted Borrow (bit 0): for `SUB`, `1` means no borrow and `0` means borrow.
    pub const C: u8 = 0x01;
}

/// A Signetics 2650 / 2650A CPU: all registers, 8-level return stack, and status words as plain
/// data.
///
/// Registers are public for tests, debuggers, and machines that initialize state directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// Register 0, shared across both register banks.
    pub r0: u8,
    /// Register 1 in bank 0 (`PSL.RS == 0`).
    pub r1_bank0: u8,
    /// Register 2 in bank 0 (`PSL.RS == 0`).
    pub r2_bank0: u8,
    /// Register 3 in bank 0 (`PSL.RS == 0`).
    pub r3_bank0: u8,
    /// Register 1 in bank 1 (`PSL.RS == 1`).
    pub r1_bank1: u8,
    /// Register 2 in bank 1 (`PSL.RS == 1`).
    pub r2_bank1: u8,
    /// Register 3 in bank 1 (`PSL.RS == 1`).
    pub r3_bank1: u8,
    /// 15-bit Program Counter / Instruction Address Register (`0x0000..=0x7FFF`).
    pub pc: u16,
    /// 8-level on-chip Return Address Stack (each entry is a 15-bit address `0x0000..=0x7FFF`).
    pub ras: [u16; 8],
    /// Program Status Upper ([`psu`]): writable bits (`F | II | SP_MASK`). Unused bits 4..3 and
    /// external `Sense` bit 7 are stored as `0`.
    pub psu: u8,
    /// Program Status Lower ([`psl`]).
    pub psl: u8,
    /// Set by `HALT` (`0x40`) until an interrupt is accepted or [`Cpu::reset`] is called.
    pub halted: bool,
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// A freshly powered-on Signetics 2650: `PC = 0`, `PSU = II` (interrupts inhibited, `SP = 0`,
    /// `F = 0`), `PSL = 0`, all general registers and `RAS` zeroed, not halted, 0 processor cycles
    /// elapsed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            r0: 0,
            r1_bank0: 0,
            r2_bank0: 0,
            r3_bank0: 0,
            r1_bank1: 0,
            r2_bank1: 0,
            r3_bank1: 0,
            pc: 0,
            ras: [0; 8],
            psu: psu::II,
            psl: 0,
            halted: false,
            cycles: 0,
        }
    }

    /// Total processor cycles executed since power on (1 processor cycle = 3 clock periods).
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Sets the cycle count, for a machine whose processor runs at another speed than its clock.
    pub const fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// Asserts `RESET`: clears `PC` to `0`, sets `PSU = II` (`F = 0`, `II = 1`, `SP = 0`), clears
    /// `PSL` to `0`, and exits `HALT`. General registers and `RAS` entries retain their contents,
    /// matching Signetics 2650 hardware.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.psu = psu::II;
        self.psl = 0;
        self.halted = false;
    }

    /// Returns the current 3-bit Return Address Stack Pointer (`PSU` bits 2..0, range `0..=7`).
    #[inline(always)]
    #[must_use]
    pub const fn sp(&self) -> u8 {
        self.psu & psu::SP_MASK
    }

    /// Returns the 2-bit Condition Code (`0..=3`, from `PSL` bits 7..6).
    #[inline(always)]
    #[must_use]
    pub const fn cc(&self) -> u8 {
        (self.psl & psl::CC_MASK) >> psl::CC_SHIFT
    }

    /// Returns `true` when register bank 1 (`PSL.RS == 1`) is active.
    #[inline(always)]
    #[must_use]
    pub const fn bank1(&self) -> bool {
        (self.psl & psl::RS) != 0
    }

    /// Reads general-purpose register `index & 3` from the currently selected register bank.
    #[inline(always)]
    #[must_use]
    pub const fn reg(&self, index: u8) -> u8 {
        match (index & 3, self.bank1()) {
            (0, _) => self.r0,
            (1, false) => self.r1_bank0,
            (2, false) => self.r2_bank0,
            (3, false) => self.r3_bank0,
            (1, true) => self.r1_bank1,
            (2, true) => self.r2_bank1,
            (3, true) => self.r3_bank1,
            _ => unreachable!(),
        }
    }

    /// Writes general-purpose register `index & 3` in the currently selected register bank.
    #[inline(always)]
    pub fn set_reg(&mut self, index: u8, value: u8) {
        match (index & 3, self.bank1()) {
            (0, _) => self.r0 = value,
            (1, false) => self.r1_bank0 = value,
            (2, false) => self.r2_bank0 = value,
            (3, false) => self.r3_bank0 = value,
            (1, true) => self.r1_bank1 = value,
            (2, true) => self.r2_bank1 = value,
            (3, true) => self.r3_bank1 = value,
            _ => unreachable!(),
        }
    }

    /// Reads `R1` in the currently active register bank.
    #[inline(always)]
    #[must_use]
    pub const fn r1(&self) -> u8 {
        self.reg(1)
    }

    /// Reads `R2` in the currently active register bank.
    #[inline(always)]
    #[must_use]
    pub const fn r2(&self) -> u8 {
        self.reg(2)
    }

    /// Reads `R3` in the currently active register bank.
    #[inline(always)]
    #[must_use]
    pub const fn r3(&self) -> u8 {
        self.reg(3)
    }

    /// Writes `R1` in the currently active register bank.
    #[inline(always)]
    pub fn set_r1(&mut self, value: u8) {
        self.set_reg(1, value);
    }

    /// Writes `R2` in the currently active register bank.
    #[inline(always)]
    pub fn set_r2(&mut self, value: u8) {
        self.set_reg(2, value);
    }

    /// Writes `R3` in the currently active register bank.
    #[inline(always)]
    pub fn set_r3(&mut self, value: u8) {
        self.set_reg(3, value);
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

    /// Executes one instruction, one interrupt acknowledge sequence, or 1 idle processor cycle
    /// while halted. Returns the number of processor cycles elapsed in this step.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let before = self.cycles;
        self.step_ahead(bus, None);
        (self.cycles - before) as u32
    }

    /// Core single-step implementation shared by [`Cpu::step`] and [`Cpu::run`].
    #[inline(always)]
    fn step_ahead(&mut self, bus: &mut impl Bus, quiet_int: Option<&mut u64>) {
        if (self.psu & psu::II) == 0 {
            let at = self.cycles;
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
                self.take_interrupt(bus);
                return;
            }
        }

        if self.halted {
            self.cycles += 1;
            return;
        }

        let start = self.cycles;
        let op = self.fetch_opcode(bus, start);
        let elapsed = self.execute(bus, op, start);
        self.cycles += elapsed;
    }

    /// Skips halted idle cycles (1 processor cycle each) up to `until` or the earliest cycle
    /// where an interrupt could be asserted.
    fn skip_halted(&mut self, bus: &mut impl Bus, until: u64) {
        let start = self.cycles;
        let mut count = until.saturating_sub(start);
        if (self.psu & psu::II) == 0 {
            let next = bus.next_interrupt(start);
            count = count.min(next.saturating_sub(start));
        }
        self.cycles += count;
    }
}
