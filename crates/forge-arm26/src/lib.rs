//! ARM2 / ARM3 CPU core with the 26-bit program counter.
//!
//! Written from Acorn's and VLSI's public documents: the *VL86C010 (ARM2) RISC family data
//! manual*, the *ARM3 (VL86C020) data sheet* and the *ARM610/ARM60 data sheets*' description of
//! the 26-bit configuration. `R15` holds the word-aligned program counter in bits 25..2, the
//! flags `N Z C V` in bits 31..28, the interrupt masks `I F` in bits 27..26 and the processor
//! mode in bits 1..0.
//!
//! - The whole ARM2 instruction set, and the ARM3's `SWP`.
//! - User, FIQ, IRQ and supervisor modes with their banked registers.
//! - The data sheets' cycle counts by kind of cycle ([`Timing`]): sequential, non-sequential
//!   and internal.
//! - An exact skip of loops that only wait ([`Bus::read_is_pure`]): whole turns are counted as
//!   cycles, with the same result as running them.
//! - Optional `dyn-bus` development feature, and versioned `forge-state` savestates
//!   (`AR26`, version 1).
//!
//! Not emulated: the address exception of addresses beyond 26 bits (a data access carries all 32
//! bits to the bus, which decodes what it decodes). A coprocessor is the board's
//! ([`Bus::coprocessor`]); with none fitted its instructions take the undefined-instruction trap.
//! Its data transfers (`LDC`, `STC`) always do.
#![forbid(unsafe_code)]

mod exec;
mod spin;
mod state;

/// The bits of `R15` that are the program counter.
pub const PC_MASK: u32 = 0x03FF_FFFC;
/// The bits of `R15` that are the processor status: flags, interrupt masks and mode.
pub const PSR_MASK: u32 = !PC_MASK;
/// Negative flag.
pub const FLAG_N: u32 = 1 << 31;
/// Zero flag.
pub const FLAG_Z: u32 = 1 << 30;
/// Carry flag (not borrow, after a subtraction).
pub const FLAG_C: u32 = 1 << 29;
/// Overflow flag.
pub const FLAG_V: u32 = 1 << 28;
/// IRQ mask: set, IRQ is not taken.
pub const FLAG_I: u32 = 1 << 27;
/// FIQ mask: set, FIQ is not taken.
pub const FLAG_F: u32 = 1 << 26;
/// The four flags.
pub const FLAGS: u32 = 0xF000_0000;

/// Exception vectors.
pub mod vector {
    /// Reset.
    pub const RESET: u32 = 0x00;
    /// Undefined instruction.
    pub const UNDEFINED: u32 = 0x04;
    /// Software interrupt.
    pub const SWI: u32 = 0x08;
    /// IRQ.
    pub const IRQ: u32 = 0x18;
    /// FIQ.
    pub const FIQ: u32 = 0x1C;
}

/// The processor modes, as `R15` bits 1..0 hold them.
pub mod mode {
    /// User mode.
    pub const USER: u32 = 0;
    /// Fast interrupt mode (banks `R8..=R14`).
    pub const FIQ: u32 = 1;
    /// Interrupt mode (banks `R13` and `R14`).
    pub const IRQ: u32 = 2;
    /// Supervisor mode (banks `R13` and `R14`).
    pub const SVC: u32 = 3;
}

/// Clocks that each kind of bus cycle takes: 1 each when memory answers within a clock. With
/// Acorn's MEMC a non-sequential cycle takes 2.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timing {
    /// Sequential cycle.
    pub s: u8,
    /// Non-sequential cycle.
    pub n: u8,
    /// Internal cycle.
    pub i: u8,
    /// All of an IRQ's or FIQ's entry, which the data sheets give as 2S + 1N.
    pub interrupt: u8,
    /// The most internal cycles of a multiplication. The ARM2's Booth multiplier takes one for
    /// each two bits of its multiplier, up to 16; a chip with a faster one takes fewer.
    pub multiply: u8,
    /// `TEQP` and its like, which write the status bits but not the program counter: 1S in the data
    /// sheets.
    pub status: u8,
}

impl Default for Timing {
    fn default() -> Self {
        Self { s: 1, n: 1, i: 1, interrupt: 3, multiply: 16, status: 1 }
    }
}

/// The memory and interrupt lines of the machine around the processor. Word addresses are
/// aligned; `now` is the cycle count at the instruction's end (a block transfer's for all its words).
pub trait Bus {
    /// Reads the word at `addr`.
    fn read32(&mut self, addr: u32, now: u64) -> u32;
    /// Reads the byte at `addr` (little-endian lanes: address bits 1..0 = 0 is data bits 7..0).
    fn read8(&mut self, addr: u32, now: u64) -> u8;
    /// Writes the word at `addr`.
    fn write32(&mut self, addr: u32, val: u32, now: u64);
    /// Writes the byte at `addr`.
    fn write8(&mut self, addr: u32, val: u8, now: u64);

    /// Fetches the instruction at `addr`. It has no side effects.
    #[inline(always)]
    fn fetch(&mut self, addr: u32) -> u32 {
        self.read32(addr, 0)
    }

    /// Whether the IRQ input is held. It may change in a data read or write, in
    /// [`Bus::irq_taken`], or between calls of [`Arm26::run`], and not otherwise.
    #[inline(always)]
    fn irq(&self) -> bool {
        false
    }

    /// Whether the FIQ input is held; it may change where [`Bus::irq`] may.
    #[inline(always)]
    fn fiq(&self) -> bool {
        false
    }

    /// The processor took an IRQ (for a line that the board drops then).
    #[inline(always)]
    fn irq_taken(&mut self) {}

    /// Runs the coprocessor instruction `op` (`CDP`, `MCR` or `MRC`): `val` is the register that an
    /// `MCR` sends. It returns what an `MRC` receives and the clocks that the instruction takes,
    /// or `None` when no coprocessor answers, as by default.
    #[inline]
    fn coprocessor(&mut self, _op: u32, _val: u32) -> Option<(u32, u8)> {
        None
    }

    /// Whether the board wants the processor back: [`Arm26::run`] then returns before its end. It
    /// is asked where [`Bus::irq`] is (a write may have moved the board's next event).
    #[inline(always)]
    fn wants_stop(&self) -> bool {
        false
    }

    /// Whether reading the word at `addr` has no effect and gives the same value until this
    /// processor writes something or its [`Arm26::run`] ends: ROM, RAM that only it writes in a
    /// run, or a port whose value stands for the run. `false`, the default, keeps a loop that
    /// reads it running instruction by instruction.
    #[inline(always)]
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }
}

impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read32(&mut self, addr: u32, now: u64) -> u32 {
        (**self).read32(addr, now)
    }
    #[inline(always)]
    fn read8(&mut self, addr: u32, now: u64) -> u8 {
        (**self).read8(addr, now)
    }
    #[inline(always)]
    fn write32(&mut self, addr: u32, val: u32, now: u64) {
        (**self).write32(addr, val, now);
    }
    #[inline(always)]
    fn write8(&mut self, addr: u32, val: u8, now: u64) {
        (**self).write8(addr, val, now);
    }
    #[inline(always)]
    fn fetch(&mut self, addr: u32) -> u32 {
        (**self).fetch(addr)
    }
    #[inline(always)]
    fn irq(&self) -> bool {
        (**self).irq()
    }
    #[inline(always)]
    fn fiq(&self) -> bool {
        (**self).fiq()
    }
    #[inline(always)]
    fn irq_taken(&mut self) {
        (**self).irq_taken();
    }
    #[inline(always)]
    fn coprocessor(&mut self, op: u32, val: u32) -> Option<(u32, u8)> {
        (**self).coprocessor(op, val)
    }
    #[inline(always)]
    fn wants_stop(&self) -> bool {
        (**self).wants_stop()
    }
    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }
}

/// Clocks of each instruction class, from [`Timing`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Costs {
    pub(crate) s: u64,
    pub(crate) n: u64,
    pub(crate) i: u64,
    /// The pipeline refill after a write of the program counter: 1N + 1S.
    pub(crate) refill: u64,
    /// `LDR`: 1S + 1N + 1I.
    pub(crate) ldr: u64,
    /// `STR`: 2N.
    pub(crate) str: u64,
    pub(crate) interrupt: u64,
    pub(crate) multiply: u32,
    /// What `status` takes beyond 1S.
    pub(crate) status: u64,
    /// Added to an address that `LDR` puts into `R15` ([`Arm26::set_round_up_jumps`]).
    pub(crate) jump_round: u32,
}

impl Costs {
    const fn new(t: Timing) -> Self {
        let (s, n, i) = (t.s as u64, t.n as u64, t.i as u64);
        Self {
            s,
            n,
            i,
            refill: s + n,
            ldr: s + n + i,
            str: 2 * n,
            interrupt: t.interrupt as u64,
            multiply: t.multiply as u32,
            status: (t.status as u64).saturating_sub(s),
            jump_round: 0,
        }
    }
}

/// An ARM2 / ARM3 processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Arm26 {
    /// `R0..=R14` of the current mode.
    pub r: [u32; 15],
    /// Address of the next instruction.
    pub pc: u32,
    /// The status bits of `R15`: flags, `I`, `F` and mode.
    pub psr: u32,
    /// `R13` and `R14` of the modes that are not current, by mode (user, FIQ, IRQ, supervisor).
    pub(crate) bank_hi: [[u32; 2]; 4],
    /// `R8..=R12`: the user bank's while in FIQ mode, else the FIQ bank's.
    pub(crate) bank_mid: [u32; 5],
    pub(crate) cycles: u64,
    pub(crate) costs: Costs,
    /// An interrupt could have become pending or unmasked since the last look.
    pub(crate) look: bool,
    pub(crate) spin: spin::SpinState,
}

impl Default for Arm26 {
    fn default() -> Self {
        Self::new(Timing::default())
    }
}

impl Arm26 {
    /// A processor at reset, on a bus with `timing`.
    #[must_use]
    pub fn new(timing: Timing) -> Self {
        Self {
            r: [0; 15],
            pc: vector::RESET,
            psr: FLAG_I | FLAG_F | mode::SVC,
            bank_hi: [[0; 2]; 4],
            bank_mid: [0; 5],
            cycles: 0,
            costs: Costs::new(timing),
            look: true,
            spin: spin::SpinState::default(),
        }
    }

    /// Resets the processor: supervisor mode with both interrupts masked, from address 0. The
    /// cycle count goes on.
    pub fn reset(&mut self) {
        let (cycles, costs, off) = (self.cycles, self.costs, self.spin.off);
        *self = Self::default();
        self.cycles = cycles;
        self.costs = costs;
        self.spin.off = off;
    }

    /// Clocks run since creation.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Adds `n` clocks in which the processor is held off the bus.
    pub fn add_cycles(&mut self, n: u64) {
        self.cycles += n;
    }

    /// `R15` as the next instruction's address with the status bits.
    #[inline(always)]
    #[must_use]
    pub const fn r15(&self) -> u32 {
        (self.pc & PC_MASK) | self.psr
    }

    /// The current mode ([`mode`]).
    #[inline(always)]
    #[must_use]
    pub const fn mode(&self) -> u32 {
        self.psr & 3
    }

    /// Turns the idle-loop skip off or on (a developer's setting: both give the same result).
    pub fn set_idle_skip(&mut self, on: bool) {
        self.spin.off = !on;
    }

    /// Has `LDR R15` go to the next word boundary for an address off one, where the data sheets have it
    /// drop the two lowest bits. Data East's 156 needs it: the program of World Cup Volleyball '95
    /// has jump tables that were made with addresses two and three bytes before their routines.
    pub fn set_round_up_jumps(&mut self, on: bool) {
        self.costs.jump_round = if on { 3 } else { 0 };
    }

    /// Changes the mode, swapping the banked registers.
    pub(crate) fn set_mode(&mut self, new: u32) {
        let old = self.psr & 3;
        if new == old {
            return;
        }
        self.bank_hi[old as usize] = [self.r[13], self.r[14]];
        [self.r[13], self.r[14]] = self.bank_hi[new as usize];
        if old == mode::FIQ || new == mode::FIQ {
            for (r, b) in self.r[8..13].iter_mut().zip(&mut self.bank_mid) {
                core::mem::swap(r, b);
            }
        }
        self.psr = (self.psr & !3) | new;
    }

    /// Sets the status bits from an `R15` value, as far as the current mode may: user mode
    /// changes the flags only.
    #[inline]
    pub(crate) fn set_psr(&mut self, val: u32) {
        if self.psr & 3 == mode::USER {
            self.psr = (self.psr & !FLAGS) | (val & FLAGS);
            return;
        }
        self.set_mode(val & 3);
        self.psr = val & PSR_MASK;
        self.look = true;
    }

    /// Enters an exception: the new mode's `R14` gets `link` with the status bits, and `mask` is
    /// set, in `clocks`.
    pub(crate) fn enter(&mut self, link: u32, new_mode: u32, mask: u32, at: u32, clocks: u64) {
        let link = (link & PC_MASK) | self.psr;
        self.set_mode(new_mode);
        self.r[14] = link;
        self.psr |= mask;
        self.pc = at;
        self.cycles += clocks;
        self.look = true;
    }

    /// Takes a pending interrupt, if one is unmasked.
    #[inline]
    fn interrupt<B: Bus>(&mut self, bus: &mut B) -> bool {
        let clocks = self.costs.interrupt;
        if self.psr & FLAG_F == 0 && bus.fiq() {
            self.enter(self.pc.wrapping_add(4), mode::FIQ, FLAG_I | FLAG_F, vector::FIQ, clocks);
            return true;
        }
        if self.psr & FLAG_I == 0 && bus.irq() {
            self.enter(self.pc.wrapping_add(4), mode::IRQ, FLAG_I, vector::IRQ, clocks);
            bus.irq_taken();
            return true;
        }
        false
    }

    /// Runs instructions until [`Arm26::cycles`] is `until` or more, or [`Bus::wants_stop`].
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until);
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.look = true;
        while self.cycles < until {
            if self.look {
                self.look = false;
                if bus.wants_stop() {
                    break;
                }
                if self.interrupt(bus) {
                    continue;
                }
            }
            if self.spin.ask {
                self.pass_wait(bus, until);
                if self.cycles >= until {
                    break;
                }
            }
            self.exec(bus);
        }
    }

    /// Takes a pending interrupt or runs one instruction.
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus);
    }

    fn step_body<B: Bus>(&mut self, bus: &mut B) {
        self.look = false;
        if !self.interrupt(bus) {
            self.exec(bus);
        }
        self.spin.ask = false;
    }
}
