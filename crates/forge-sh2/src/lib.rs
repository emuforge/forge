//! Hitachi SH-2 (SH7604) 32-bit RISC CPU core with on-chip peripherals.
//!
//! Written clean-room from public Hitachi *SH-1/SH-2 Programming Manual* and
//! *SH7604 Hardware Manual* specifications.
//!
//! # Implemented features
//! - Complete SH-2 16-bit big-endian fixed-length ISA: ALU, shifts/rotates, `MULU.W`/`MULS.W`/
//!   `MUL.L`/`DMULU.L`/`DMULS.L`/`MAC.W`/`MAC.L` (64-bit and saturating modes), `DIV0U`/`DIV0S`/
//!   `DIV1`, all addressing modes (`@Rn`, `@Rn+`, `@-Rn`, `@(disp,Rn)`, `@(R0,Rn)`, `@(disp,GBR)`,
//!   `@(disp,PC)`), exact delay-slot semantics (`BRA`/`BSR`/`BRAF`/`BSRF`/`JMP`/`JSR`/`RTS`/`RTE`/
//!   `BT/S`/`BF/S`), `TAS.B`, `TRAPA`, `SLEEP`, and `LDC`/`STC`/`LDS`/`STS`.
//! - On-chip 4 KiB internal cache/RAM area (`0xC000_0000..=0xC000_0FFF`) and SH7604 peripherals
//!   (`0xFFFF_FE00..=0xFFFF_FFFF`): INTC, FRT (with deferred O(1) cycle accumulation and `SLEEP`
//!   fast-forward), WDT, DIVU (32/32 and 64/32 signed divider), 2-channel DMAC (auto-request and
//!   external DREQ), `CCR`, and BSC/SCI/UBC register state.
//! - An exact idle-loop skip in [`Sh2::run`] for boards that name their plain memory
//!   ([`Bus::plain`]): whole periods of a loop that waits for an interrupt, with the same result
//!   as running them.
//! - Instruction text for developer tools ([`disasm`]).
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-step heap allocations, optional `dyn-bus`
//!   development feature, and versioned `forge-state` serialization (`SH2\0` v1).

#![forbid(unsafe_code)]

pub mod disasm;
mod execute;
pub mod peripherals;
mod spin;
mod state;

pub use peripherals::{DmaChannel, Peripherals};

/// Status Register (`SR`) bit definitions.
pub mod sr {
    /// True/False condition and carry/borrow bit (bit 0).
    pub const T: u32 = 1 << 0;
    /// Saturation mode bit for `MAC.W` and `MAC.L` (bit 1).
    pub const S: u32 = 1 << 1;
    /// Interrupt mask shift (`I3..I0` occupy bits 7..=4).
    pub const I_SHIFT: u32 = 4;
    /// Interrupt mask field (`I3..I0`, bits 7..=4).
    pub const I_MASK: u32 = 0x0000_00F0;
    /// Division step state bit `Q` (bit 8).
    pub const Q: u32 = 1 << 8;
    /// Division step state bit `M` (bit 9).
    pub const M: u32 = 1 << 9;
    /// Mask of all implemented `SR` bits on SH-2 (`M | Q | I3..I0 | S | T`).
    pub const VALID_MASK: u32 = M | Q | I_MASK | S | T;
}

/// SH7604 exception vector numbers.
pub mod vector {
    /// Power-on reset initial PC (vector 0, `0x0000_0000`).
    pub const POWER_ON_RESET_PC: u8 = 0;
    /// Power-on reset initial SP (vector 1, `0x0000_0004`).
    pub const POWER_ON_RESET_SP: u8 = 1;
    /// Manual reset initial PC (vector 2, `0x0000_0008`).
    pub const MANUAL_RESET_PC: u8 = 2;
    /// Manual reset initial SP (vector 3, `0x0000_000C`).
    pub const MANUAL_RESET_SP: u8 = 3;
    /// General illegal instruction (vector 4).
    pub const GENERAL_ILLEGAL: u8 = 4;
    /// Slot illegal instruction (vector 6).
    pub const SLOT_ILLEGAL: u8 = 6;
    /// CPU address error (vector 9).
    pub const CPU_ADDRESS_ERROR: u8 = 9;
    /// DMA address error (vector 10).
    pub const DMA_ADDRESS_ERROR: u8 = 10;
    /// Non-maskable interrupt (vector 11).
    pub const NMI: u8 = 11;
    /// User break interrupt (vector 12).
    pub const USER_BREAK: u8 = 12;
    /// Base vector for external autovectored IRL interrupts (`64..=71`).
    pub const AUTOVECTOR_BASE: u8 = 64;
}

/// External 32-bit big-endian memory and interrupt bus connected to an [`Sh2`] CPU.
///
/// On-chip SH7604 peripherals (`0xFFFF_FE00..=0xFFFF_FFFF`) and internal 4 KiB cache/RAM
/// (`0xC000_0000..=0xC000_0FFF`) are intercepted by [`Sh2`] before invoking the external bus.
pub trait Bus {
    /// Reads one byte from `addr` at CPU cycle `at`.
    fn read_u8(&mut self, addr: u32, at: u64) -> u8;

    /// Reads a big-endian 16-bit word from `addr` at CPU cycle `at`.
    #[inline]
    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        let hi = self.read_u8(addr, at);
        let lo = self.read_u8(addr.wrapping_add(1), at);
        u16::from_be_bytes([hi, lo])
    }

    /// Reads a big-endian 32-bit longword from `addr` at CPU cycle `at`.
    #[inline]
    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        let hi = self.read_u16(addr, at);
        let lo = self.read_u16(addr.wrapping_add(2), at);
        (u32::from(hi) << 16) | u32::from(lo)
    }

    /// Writes one byte to `addr` at CPU cycle `at`.
    fn write_u8(&mut self, addr: u32, val: u8, at: u64);

    /// Writes a big-endian 16-bit word to `addr` at CPU cycle `at`.
    #[inline]
    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        let [hi, lo] = val.to_be_bytes();
        self.write_u8(addr, hi, at);
        self.write_u8(addr.wrapping_add(1), lo, at);
    }

    /// Writes a big-endian 32-bit longword to `addr` at CPU cycle `at`.
    #[inline]
    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        self.write_u16(addr, (val >> 16) as u16, at);
        self.write_u16(addr.wrapping_add(2), val as u16, at);
    }

    /// Fetches a big-endian 16-bit instruction word from `addr` at CPU cycle `at`.
    /// Defaults to [`Bus::read_u16`].
    #[inline]
    fn fetch_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.read_u16(addr, at)
    }

    /// Optional override for fetching a 16-bit instruction from the 4 KiB internal cache/RAM
    /// (`0xC000_0000..=0xC000_0FFF`), allowing boards with encrypted cache-RAM execution (such as
    /// CPS-3) to transform opcodes without duplicating internal RAM storage.
    /// Returns `None` (default) to read directly from `internal_ram`.
    #[inline(always)]
    fn fetch_internal_ram(
        &mut self,
        _addr: u32,
        _internal_ram: &[u8; 4096],
        _at: u64,
    ) -> Option<u16> {
        None
    }

    /// Reads one byte for an on-chip DMAC transfer from external address `addr`.
    /// Defaults to [`Bus::read_u8`].
    #[inline]
    fn dma_read_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.read_u8(addr, at)
    }

    /// Reads a big-endian 16-bit word for an on-chip DMAC transfer from external address `addr`.
    /// Defaults to [`Bus::read_u16`].
    #[inline]
    fn dma_read_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.read_u16(addr, at)
    }

    /// Reads a big-endian 32-bit longword for an on-chip DMAC transfer from external address `addr`.
    /// Defaults to [`Bus::read_u32`].
    #[inline]
    fn dma_read_u32(&mut self, addr: u32, at: u64) -> u32 {
        self.read_u32(addr, at)
    }

    /// Returns the currently asserted external IRL interrupt priority level (`0..=15`, `0` = none).
    ///
    /// It may change in a data read or write, in `ack_irq`, or between calls of [`Sh2::run`], and
    /// not otherwise (not in `fetch_u16`): the CPU looks again only after those.
    #[inline(always)]
    fn irq_level(&self) -> u8 {
        0
    }

    /// Returns the vector number for an accepted external IRL interrupt at `level` (`1..=15`).
    /// Defaults to SH7604 autovector mapping (`64 + (level >> 1)`):
    /// level 1 -> 64, 2..=3 -> 65, 4..=5 -> 66, ..., 14..=15 -> 71.
    #[inline]
    fn irq_vector(&mut self, level: u8) -> u8 {
        vector::AUTOVECTOR_BASE + (level >> 1)
    }

    /// Optional acknowledge callback invoked when the CPU accepts an external IRL interrupt.
    #[inline]
    fn ack_irq(&mut self, _level: u8, _vector: u8, _at: u64) {}

    /// What the idle-loop skip ([`Sh2::run`]) may assume of the byte at `addr` while one run
    /// lasts. The default, [`Plain::No`], keeps every loop that touches it running instruction by
    /// instruction. A board declares its RAM and ROM here, and only those.
    #[inline(always)]
    fn plain(&self, _addr: u32) -> Plain {
        Plain::No
    }
}

/// What the idle-loop skip may assume of a byte of memory while one [`Sh2::run`] lasts
/// ([`Bus::plain`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plain {
    /// Anything: a read or a write may have an effect, or the value may change by itself.
    No,
    /// Fetching or reading it, at any width, has no effect and gives the same value until this
    /// CPU writes it (ROM, or code that nothing writes during a run).
    Read,
    /// As [`Plain::Read`], and writing it only stores the value (RAM that only this CPU writes
    /// during a run).
    ReadWrite,
}

/// Blanket bus forwarding for mutable references, enabling `&mut dyn Bus` under `dyn-bus`.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        (**self).read_u8(addr, at)
    }

    #[inline(always)]
    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        (**self).read_u16(addr, at)
    }

    #[inline(always)]
    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        (**self).read_u32(addr, at)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8, at: u64) {
        (**self).write_u8(addr, val, at)
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        (**self).write_u16(addr, val, at)
    }

    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        (**self).write_u32(addr, val, at)
    }

    #[inline(always)]
    fn fetch_u16(&mut self, addr: u32, at: u64) -> u16 {
        (**self).fetch_u16(addr, at)
    }

    #[inline(always)]
    fn fetch_internal_ram(&mut self, addr: u32, internal_ram: &[u8; 4096], at: u64) -> Option<u16> {
        (**self).fetch_internal_ram(addr, internal_ram, at)
    }

    #[inline(always)]
    fn dma_read_u8(&mut self, addr: u32, at: u64) -> u8 {
        (**self).dma_read_u8(addr, at)
    }

    #[inline(always)]
    fn dma_read_u16(&mut self, addr: u32, at: u64) -> u16 {
        (**self).dma_read_u16(addr, at)
    }

    #[inline(always)]
    fn dma_read_u32(&mut self, addr: u32, at: u64) -> u32 {
        (**self).dma_read_u32(addr, at)
    }

    #[inline(always)]
    fn irq_level(&self) -> u8 {
        (**self).irq_level()
    }

    #[inline(always)]
    fn irq_vector(&mut self, level: u8) -> u8 {
        (**self).irq_vector(level)
    }

    #[inline(always)]
    fn ack_irq(&mut self, level: u8, vector: u8, at: u64) {
        (**self).ack_irq(level, vector, at)
    }

    #[inline(always)]
    fn plain(&self, addr: u32) -> Plain {
        (**self).plain(addr)
    }
}

/// Hitachi SH-2 (SH7604) 32-bit RISC processor state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sh2 {
    /// General-purpose 32-bit registers `R0..=R15` (`R15` is the hardware stack pointer).
    pub r: [u32; 16],
    /// Program Counter (`PC`).
    pub pc: u32,
    /// Latched target address of an in-flight delayed branch.
    pub delay_pc: u32,
    /// True while the next instruction to fetch executes inside a branch delay slot.
    pub in_delay_slot: bool,
    /// Procedure Register (`PR`, link register).
    pub pr: u32,
    /// Global Base Register (`GBR`).
    pub gbr: u32,
    /// Vector Base Register (`VBR`).
    pub vbr: u32,
    /// Status Register (`SR`: `M`, `Q`, `I3..I0`, `S`, `T`).
    pub sr: u32,
    /// Multiply-and-Accumulate High register (`MACH`).
    pub mach: u32,
    /// Multiply-and-Accumulate Low register (`MACL`).
    pub macl: u32,
    /// True while halted by the `SLEEP` instruction awaiting an interrupt or reset.
    pub sleeping: bool,
    /// Latched edge-triggered NMI request.
    pub nmi_pending: bool,
    /// Externally latched IRL level (`0..=15`) set via [`Sh2::set_irq_line`].
    pub ext_irl: u8,
    /// Total elapsed CPU cycles since creation or reset.
    cycles: u64,
    /// On-chip 4 KiB cache/RAM area mapped at `0xC000_0000..=0xC000_0FFF`.
    pub internal_ram: [u8; 4096],
    /// On-chip SH7604 peripherals mapped at `0xFFFF_FE00..=0xFFFF_FFFF`.
    pub periph: Peripherals,
    /// Cached highest priority among pending on-chip peripheral interrupts (`0..=15`).
    pub(crate) internal_irq_level: u8,
    /// Cached earliest cycle when deferred FRT/WDT counters can raise a new interrupt.
    pub(crate) next_event_cycle: u64,
    /// Whether an interrupt could have become pending since the last check: set by every
    /// bus access, `SR` write, peripheral or IRL change and run entry (derived, not saved).
    pub(crate) irq_check: bool,
    /// Idle loops seen and proved (derived, not saved).
    pub(crate) spin: spin::SpinState,
}

impl Default for Sh2 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sh2 {
    /// Creates a newly powered-on SH-2 CPU (`SR = 0x0000_00F0`, `VBR = 0`).
    /// Call [`Sh2::reset`] once the bus is ready to load initial `PC` and `R15` from vectors 0 and 1.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            r: [0; 16],
            pc: 0,
            delay_pc: 0,
            in_delay_slot: false,
            pr: 0,
            gbr: 0,
            vbr: 0,
            sr: sr::I_MASK,
            mach: 0,
            macl: 0,
            sleeping: false,
            nmi_pending: false,
            ext_irl: 0,
            cycles: 0,
            internal_ram: [0; 4096],
            periph: Peripherals::new(),
            internal_irq_level: 0,
            next_event_cycle: u64::MAX,
            irq_check: true,
            spin: spin::SpinState::new(),
        }
    }

    /// Performs a hardware power-on reset: sets `VBR = 0`, `SR = 0xF0`, resets on-chip peripherals,
    /// and loads `PC` from `0x0000_0000` (vector 0) and `R15` from `0x0000_0004` (vector 1).
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus, false);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus, false);
    }

    /// Performs a manual reset: loads `PC` from `0x0000_0008` (vector 2) and `R15` from
    /// `0x0000_000C` (vector 3).
    pub fn manual_reset<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus, true);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus, true);
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn reset_body<B: Bus>(&mut self, bus: &mut B, manual: bool) {
        self.spin.clear();
        self.vbr = 0;
        self.sr = sr::I_MASK;
        self.delay_pc = 0;
        self.in_delay_slot = false;
        self.sleeping = false;
        self.nmi_pending = false;
        self.periph = Peripherals::new();
        self.periph.frt_last_cycle = self.cycles;
        self.periph.wdt_last_cycle = self.cycles;
        self.internal_irq_level = 0;
        self.next_event_cycle = u64::MAX;

        let pc_vec = if manual { 0x0000_0008 } else { 0x0000_0000 };
        let sp_vec = if manual { 0x0000_000C } else { 0x0000_0004 };
        self.pc = self.read_u32_internal(bus, pc_vec);
        self.r[15] = self.read_u32_internal(bus, sp_vec);
    }

    /// Returns total elapsed CPU clock cycles.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Sets the elapsed CPU cycle counter (also rebasing deferred timer timestamps).
    #[inline]
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
        self.periph.frt_last_cycle = cycles;
        self.periph.wdt_last_cycle = cycles;
        self.refresh_periph_caches();
    }

    /// Returns the current interrupt mask level (`SR.I3..I0`, `0..=15`).
    #[inline(always)]
    #[must_use]
    pub const fn imask(&self) -> u8 {
        ((self.sr & sr::I_MASK) >> sr::I_SHIFT) as u8
    }

    /// Sets the `T` flag in `SR`.
    #[inline(always)]
    pub fn set_t(&mut self, val: bool) {
        if val {
            self.sr |= sr::T;
        } else {
            self.sr &= !sr::T;
        }
    }

    /// Returns the `T` flag from `SR`.
    #[inline(always)]
    #[must_use]
    pub const fn t_flag(&self) -> bool {
        (self.sr & sr::T) != 0
    }

    /// Sets the `Q` flag in `SR`.
    #[inline(always)]
    pub(crate) fn set_q(&mut self, val: bool) {
        if val {
            self.sr |= sr::Q;
        } else {
            self.sr &= !sr::Q;
        }
    }

    /// Sets the `M` flag in `SR`.
    #[inline(always)]
    pub(crate) fn set_m(&mut self, val: bool) {
        if val {
            self.sr |= sr::M;
        } else {
            self.sr &= !sr::M;
        }
    }

    /// Latches an edge-triggered Non-Maskable Interrupt (`NMI`, vector 11, priority 16).
    #[inline(always)]
    pub fn raise_nmi(&mut self) {
        self.nmi_pending = true;
        self.irq_check = true;
    }

    /// Sets an externally latched IRL priority level (`0..=15`; combined with [`Bus::irq_level`]).
    #[inline(always)]
    pub fn set_irq_line(&mut self, level: u8) {
        self.ext_irl = level.min(15);
        self.irq_check = true;
    }

    /// Executes instructions until `self.cycles() >= until`.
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
        // The bus may have raised or dropped its IRL since the last run.
        self.irq_check = true;
        while self.cycles < until {
            if self.cycles >= self.next_event_cycle {
                self.event_cold(bus, until);
            }
            // Whether an interrupt is pending can change only where `irq_check` is set, or
            // when a delay slot ends: in between, the answer is the one before.
            if self.irq_check {
                if self.has_pending_interrupt(bus) {
                    self.take_pending_interrupt(bus);
                    continue;
                }
                if !self.in_delay_slot {
                    self.irq_check = false;
                }
            }
            if self.sleeping {
                self.advance_sleep(until);
                continue;
            }
            self.exec_one(bus);
        }
    }

    #[cold]
    #[inline(never)]
    fn advance_sleep(&mut self, until: u64) {
        let target = until.min(self.next_event_cycle);
        if target > self.cycles {
            self.cycles = target;
        } else {
            self.cycles = self.cycles.wrapping_add(1);
        }
    }

    /// Executes instructions until `self.cycles() >= until` or `keep_running(self)` returns `false`.
    pub fn run_while<B: Bus, F: Fn(&Self) -> bool>(
        &mut self,
        bus: &mut B,
        until: u64,
        keep_running: F,
    ) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_while_body(&mut bus, until, keep_running);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_while_body(bus, until, keep_running);
    }

    #[inline(never)]
    fn run_while_body<B: Bus, F: Fn(&Self) -> bool>(
        &mut self,
        bus: &mut B,
        until: u64,
        keep_running: F,
    ) {
        while self.cycles < until && keep_running(self) {
            if self.cycles >= self.next_event_cycle {
                self.sync_timers_cold();
            }
            if self.has_pending_interrupt(bus) {
                self.take_pending_interrupt(bus);
                continue;
            }
            if self.sleeping {
                let target = until.min(self.next_event_cycle);
                if target > self.cycles {
                    self.cycles = target;
                } else {
                    self.cycles = self.cycles.wrapping_add(1);
                }
                continue;
            }
            self.exec_one(bus);
        }
    }

    /// Executes one instruction (or takes one pending interrupt, or idles one cycle if sleeping).
    /// Returns the number of cycles consumed.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u64 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    #[inline(never)]
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u64 {
        let start = self.cycles;
        if self.cycles >= self.next_event_cycle {
            self.sync_timers_cold();
        }
        if self.has_pending_interrupt(bus) {
            self.take_pending_interrupt(bus);
            return self.cycles - start;
        }
        if self.sleeping {
            self.cycles = self.cycles.wrapping_add(1);
            return self.cycles - start;
        }
        self.exec_one(bus);
        self.cycles - start
    }

    /// Tiny hot-path interrupt guard checked at each instruction boundary.
    #[inline(always)]
    fn has_pending_interrupt<B: Bus>(&self, bus: &B) -> bool {
        if self.in_delay_slot {
            return false;
        }
        let ext = bus.irq_level();
        if (ext | self.ext_irl | self.internal_irq_level | u8::from(self.nmi_pending)) == 0 {
            return false;
        }
        self.nmi_pending
            || ext.min(15).max(self.ext_irl).max(self.internal_irq_level) > self.imask()
    }

    /// Arbitrates and dispatches the highest-priority pending interrupt (NMI, external IRL, or
    /// on-chip peripheral).
    #[cold]
    #[inline(never)]
    fn take_pending_interrupt<B: Bus>(&mut self, bus: &mut B) {
        if self.nmi_pending {
            self.nmi_pending = false;
            self.sleeping = false;
            self.take_exception_raw(bus, vector::NMI, self.pc, Some(15));
            self.cycles = self.cycles.wrapping_add(5);
            return;
        }

        let imask = self.imask();
        let ext_level = bus.irq_level().min(15).max(self.ext_irl);
        let (int_level, int_vec) = self.periph.highest_internal_irq();

        // External IRL wins ties or higher priority; internal wins strictly higher priority.
        if ext_level >= int_level && ext_level > imask {
            let vec = bus.irq_vector(ext_level);
            self.sleeping = false;
            let at = self.cycles;
            bus.ack_irq(ext_level, vec, at);
            self.take_exception_raw(bus, vec, self.pc, Some(ext_level));
            self.cycles = self.cycles.wrapping_add(5);
        } else if int_level > imask {
            self.sleeping = false;
            self.take_exception_raw(bus, int_vec, self.pc, Some(int_level));
            self.cycles = self.cycles.wrapping_add(5);
        }
    }

    /// Pushes `SR` and `saved_pc`, optionally updates `SR.I3..I0`, and loads `PC` from `VBR + vec*4`.
    #[cold]
    #[inline(never)]
    pub(crate) fn take_exception_raw<B: Bus>(
        &mut self,
        bus: &mut B,
        vector_num: u8,
        saved_pc: u32,
        new_imask: Option<u8>,
    ) {
        let old_sr = self.sr;
        self.r[15] = self.r[15].wrapping_sub(4);
        self.write_u32_internal(bus, self.r[15], old_sr);
        self.r[15] = self.r[15].wrapping_sub(4);
        self.write_u32_internal(bus, self.r[15], saved_pc);
        if let Some(level) = new_imask {
            self.sr = (self.sr & !sr::I_MASK) | ((u32::from(level & 0x0F)) << sr::I_SHIFT);
        }
        self.in_delay_slot = false;
        let vec_addr = self.vbr.wrapping_add(u32::from(vector_num) << 2);
        self.pc = self.read_u32_internal(bus, vec_addr);
    }

    /// Fetches and executes a single SH-2 instruction, handling delay-slot commit.
    #[inline(always)]
    fn exec_one<B: Bus>(&mut self, bus: &mut B) {
        let was_delay = self.in_delay_slot;
        let target = self.delay_pc;
        let instr_pc = self.pc;
        let op = self.fetch_u16_internal(bus, instr_pc);
        self.pc = instr_pc.wrapping_add(2);

        let cycles = self.execute_opcode(bus, op);
        if was_delay && self.in_delay_slot {
            self.pc = target;
            self.in_delay_slot = false;
        }
        self.cycles = self.cycles.wrapping_add(cycles);
    }

    #[inline(always)]
    fn fetch_u16_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        if (addr & 0xFFFF_F000) != 0xC000_0000 {
            return bus.fetch_u16(addr, self.cycles);
        }
        self.fetch_u16_internal_ram(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn fetch_u16_internal_ram<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        if let Some(op) = bus.fetch_internal_ram(addr, &self.internal_ram, self.cycles) {
            return op;
        }
        let off = (addr & 0x0FFE) as usize;
        u16::from_be_bytes([self.internal_ram[off], self.internal_ram[off + 1]])
    }

    #[inline(always)]
    pub(crate) fn dma_read_u8_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            return bus.dma_read_u8(addr, self.cycles);
        }
        self.dma_read_u8_high(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn dma_read_u8_high<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        if addr >= 0xFFFF_FE00 {
            return self.periph_read_u8(addr);
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            return self.internal_ram[(addr & 0x0FFF) as usize];
        }
        bus.dma_read_u8(addr, self.cycles)
    }

    #[inline(always)]
    pub(crate) fn dma_read_u16_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            return bus.dma_read_u16(addr, self.cycles);
        }
        self.dma_read_u16_high(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn dma_read_u16_high<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        if addr >= 0xFFFF_FE00 {
            return self.periph_read_u16(addr);
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            let off = (addr & 0x0FFE) as usize;
            return u16::from_be_bytes([self.internal_ram[off], self.internal_ram[off + 1]]);
        }
        bus.dma_read_u16(addr, self.cycles)
    }

    #[inline(always)]
    pub(crate) fn dma_read_u32_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            return bus.dma_read_u32(addr, self.cycles);
        }
        self.dma_read_u32_high(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn dma_read_u32_high<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        if addr >= 0xFFFF_FE00 {
            return self.periph_read_u32(addr);
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            let off = (addr & 0x0FFC) as usize;
            return u32::from_be_bytes([
                self.internal_ram[off],
                self.internal_ram[off + 1],
                self.internal_ram[off + 2],
                self.internal_ram[off + 3],
            ]);
        }
        bus.dma_read_u32(addr, self.cycles)
    }

    #[inline(always)]
    pub(crate) fn read_u8_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            return bus.read_u8(addr, self.cycles);
        }
        self.read_u8_high(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn read_u8_high<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        if addr >= 0xFFFF_FE00 {
            return self.periph_read_u8(addr);
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            return self.internal_ram[(addr & 0x0FFF) as usize];
        }
        bus.read_u8(addr, self.cycles)
    }

    #[inline(always)]
    pub(crate) fn read_u16_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            return bus.read_u16(addr, self.cycles);
        }
        self.read_u16_high(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn read_u16_high<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        if addr >= 0xFFFF_FE00 {
            return self.periph_read_u16(addr);
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            let off = (addr & 0x0FFE) as usize;
            return u16::from_be_bytes([self.internal_ram[off], self.internal_ram[off + 1]]);
        }
        bus.read_u16(addr, self.cycles)
    }

    #[inline(always)]
    pub(crate) fn read_u32_internal<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            return bus.read_u32(addr, self.cycles);
        }
        self.read_u32_high(bus, addr)
    }

    #[cold]
    #[inline(never)]
    fn read_u32_high<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        if addr >= 0xFFFF_FE00 {
            return self.periph_read_u32(addr);
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            let off = (addr & 0x0FFC) as usize;
            return u32::from_be_bytes([
                self.internal_ram[off],
                self.internal_ram[off + 1],
                self.internal_ram[off + 2],
                self.internal_ram[off + 3],
            ]);
        }
        bus.read_u32(addr, self.cycles)
    }

    #[inline(always)]
    pub(crate) fn write_u8_internal<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            bus.write_u8(addr, val, self.cycles);
            return;
        }
        self.write_u8_high(bus, addr, val);
    }

    #[cold]
    #[inline(never)]
    fn write_u8_high<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        if addr >= 0xFFFF_FE00 {
            self.periph_write_u8(bus, addr, val);
            return;
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            self.internal_ram[(addr & 0x0FFF) as usize] = val;
            return;
        }
        bus.write_u8(addr, val, self.cycles);
    }

    #[inline(always)]
    pub(crate) fn write_u16_internal<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            bus.write_u16(addr, val, self.cycles);
            return;
        }
        self.write_u16_high(bus, addr, val);
    }

    #[cold]
    #[inline(never)]
    fn write_u16_high<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        if addr >= 0xFFFF_FE00 {
            self.periph_write_u16(bus, addr, val);
            return;
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            let off = (addr & 0x0FFE) as usize;
            let [hi, lo] = val.to_be_bytes();
            self.internal_ram[off] = hi;
            self.internal_ram[off + 1] = lo;
            return;
        }
        bus.write_u16(addr, val, self.cycles);
    }

    #[inline(always)]
    pub(crate) fn write_u32_internal<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u32) {
        self.irq_check = true;
        if addr < 0xC000_0000 {
            bus.write_u32(addr, val, self.cycles);
            return;
        }
        self.write_u32_high(bus, addr, val);
    }

    #[cold]
    #[inline(never)]
    fn write_u32_high<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u32) {
        if addr >= 0xFFFF_FE00 {
            self.periph_write_u32(bus, addr, val);
            return;
        }
        if (addr & 0xFFFF_F000) == 0xC000_0000 {
            let off = (addr & 0x0FFC) as usize;
            let bytes = val.to_be_bytes();
            self.internal_ram[off..off + 4].copy_from_slice(&bytes);
            return;
        }
        bus.write_u32(addr, val, self.cycles);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    struct TestBus {
        ram: Vec<u8>,
        irl: u8,
        custom_vec: Option<u8>,
        acked: Vec<(u8, u8)>,
    }

    impl TestBus {
        fn new(size: usize) -> Self {
            Self { ram: vec![0; size], irl: 0, custom_vec: None, acked: Vec::new() }
        }

        fn put_u16(&mut self, addr: u32, val: u16) {
            let [hi, lo] = val.to_be_bytes();
            self.ram[addr as usize] = hi;
            self.ram[addr as usize + 1] = lo;
        }

        fn put_u32(&mut self, addr: u32, val: u32) {
            let b = val.to_be_bytes();
            self.ram[addr as usize..addr as usize + 4].copy_from_slice(&b);
        }

        fn get_u32(&self, addr: u32) -> u32 {
            let a = addr as usize;
            u32::from_be_bytes([self.ram[a], self.ram[a + 1], self.ram[a + 2], self.ram[a + 3]])
        }

        fn load_ops(&mut self, base: u32, ops: &[u16]) {
            for (i, &op) in ops.iter().enumerate() {
                self.put_u16(base + (i as u32) * 2, op);
            }
        }
    }

    impl Bus for TestBus {
        fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
            let a = (addr as usize) % self.ram.len();
            self.ram[a]
        }

        fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
            let a = (addr as usize) % self.ram.len();
            self.ram[a] = val;
        }

        fn irq_level(&self) -> u8 {
            self.irl
        }

        fn irq_vector(&mut self, level: u8) -> u8 {
            self.custom_vec.unwrap_or_else(|| vector::AUTOVECTOR_BASE + (level >> 1))
        }

        fn ack_irq(&mut self, level: u8, vec: u8, _at: u64) {
            self.acked.push((level, vec));
            self.irl = 0;
        }
    }

    #[test]
    fn reset_loads_pc_and_sp_vectors() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0000_0200);
        bus.put_u32(0x0004, 0x0000_F000);
        bus.put_u32(0x0008, 0x0000_0400);
        bus.put_u32(0x000C, 0x0000_E000);

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        assert_eq!(cpu.pc, 0x0200);
        assert_eq!(cpu.r[15], 0xF000);
        assert_eq!(cpu.sr, sr::I_MASK);
        assert_eq!(cpu.vbr, 0);

        cpu.manual_reset(&mut bus);
        assert_eq!(cpu.pc, 0x0400);
        assert_eq!(cpu.r[15], 0xE000);
    }

    #[test]
    fn alu_shifts_rotates_and_compares() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.load_ops(
            0x0100,
            &[
                0xE07F, // MOV #127, R0
                0xE180, // MOV #-128, R1
                0x301C, // ADD R1, R0 -> -1 (0xFFFF_FFFF)
                0x620C, // EXTU.B R0, R2 -> 0xFF
                0x630D, // EXTU.W R0, R3 -> 0xFFFF
                0x4208, // SHLL2 R2 -> 0x3FC
                0x4218, // SHLL8 R2 -> 0x3FC00
                0x6429, // SWAP.W R2, R4 -> 0xFC00_0003
                0x243D, // XTRCT R3, R4 -> (R3 << 16) | (R4 >> 16) = 0xFFFF_FC00
                0x4210, // DT R2 -> R2 = 0x3FBFF, T = 0
                0x0018, // SETT
                0x301E, // ADDC R1, R0 -> 0xFFFF_FFFF + 0xFFFF_FF80 + 1 = 0xFFFF_FF80, T=1
                0x0529, // MOVT R5 -> 1
                0x3107, // CMP/GT R0, R1 -> (-128 > -128) = false
                0x3103, // CMP/GE R0, R1 -> (-128 >= -128) = true
                0x260C, // CMP/STR R0, R6 (R6=0, R0=0xFFFF_FF80 -> no matching byte) -> false
            ],
        );
        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        for _ in 0..16 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[0], 0xFFFF_FF80);
        assert_eq!(cpu.r[1], 0xFFFF_FF80);
        assert_eq!(cpu.r[2], 0x0003_FBFF);
        assert_eq!(cpu.r[3], 0x0000_FFFF);
        assert_eq!(cpu.r[4], 0xFFFF_FC00);
        assert_eq!(cpu.r[5], 1);
        assert!(!cpu.t_flag());

        // Test TAS.B on zero byte and non-zero byte.
        bus.write_u8(0x2000, 0x00, 0);
        cpu.r[7] = 0x2000;
        bus.load_ops(cpu.pc, &[0x471B, 0x471B]); // TAS.B @R7 twice
        cpu.step(&mut bus);
        assert!(cpu.t_flag());
        assert_eq!(bus.read_u8(0x2000, 0), 0x80);
        cpu.step(&mut bus);
        assert!(!cpu.t_flag());
        assert_eq!(bus.read_u8(0x2000, 0), 0x80);
    }

    #[test]
    fn delay_slot_branches_and_slot_illegal_exception() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x1000);
        bus.put_u32(0x0004, 0xF000);
        // Slot illegal vector 6 -> 0x0800
        bus.put_u32(u32::from(vector::SLOT_ILLEGAL) * 4, 0x0800);

        // 0x1000: BSR +4 (target = 0x1000 + 4 + 8 = 0x100C), PR = 0x1004
        // 0x1002: ADD #5, R0 (delay slot executes before jumping to 0x100C)
        // 0x1004: MOV #99, R1 (after RTS)
        // 0x100C: RTS
        // 0x100E: LDS R2, PR (delay slot overwrites PR, must NOT affect RTS target!)
        bus.load_ops(
            0x1000,
            &[
                0xB004, // BSR +4 -> 0x100C
                0x7005, // ADD #5, R0 (delay slot)
                0xE163, // MOV #99, R1
                0x0009, // NOP
                0x0009, // NOP
                0x0009, // NOP
                0x000B, // RTS (at 0x100C)
                0x422A, // LDS R2, PR (delay slot at 0x100E)
            ],
        );

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.r[2] = 0xDEAD_BEEF;

        cpu.step(&mut bus); // BSR
        assert!(cpu.in_delay_slot);
        assert_eq!(cpu.pr, 0x1004);
        assert_eq!(cpu.pc, 0x1002);

        // Even if an IRQ is raised during the delay slot, it must wait until after delay slot!
        cpu.sr = 0; // unmask all IRQs
        bus.irl = 4;
        bus.put_u32(66 * 4, 0x0900); // IRL 4 -> vector 66
        cpu.step(&mut bus); // Delay slot ADD #5, R0
        assert!(!cpu.in_delay_slot);
        assert_eq!(cpu.r[0], 5);
        assert_eq!(cpu.pc, 0x100C); // Jumped to BSR target, did not take IRQ inside delay slot

        // Clear IRL before RTS test.
        bus.irl = 0;
        cpu.step(&mut bus); // RTS
        cpu.step(&mut bus); // LDS R2, PR (delay slot)
        assert_eq!(cpu.pr, 0xDEAD_BEEF);
        assert_eq!(cpu.pc, 0x1004); // Still returned to original PR!
        cpu.step(&mut bus); // MOV #99, R1
        assert_eq!(cpu.r[1], 99);

        // Test BT/S taken vs untaken and slot-illegal instruction in delay slot.
        bus.load_ops(
            0x1200,
            &[
                0x0008, // CLRT
                0x8D04, // BT/S +4 (untaken -> no delay slot!)
                0xA000, // BRA +0 (legal because BT/S was NOT taken!)
                0xA000, // BRA +0 INSIDE BRA delay slot -> Slot Illegal (vector 6)!
            ],
        );
        cpu.pc = 0x1200;
        cpu.step(&mut bus); // CLRT
        cpu.step(&mut bus); // BT/S untaken
        assert!(!cpu.in_delay_slot);
        assert_eq!(cpu.pc, 0x1204);
        cpu.step(&mut bus); // BRA +0 at 0x1204
        assert!(cpu.in_delay_slot);
        cpu.step(&mut bus); // BRA +0 in delay slot at 0x1206 -> vector 6!
        assert_eq!(cpu.pc, 0x0800);
        assert!(!cpu.in_delay_slot);
        assert_eq!(bus.get_u32(cpu.r[15]), 0x1204); // Saved PC is branch address
    }

    #[test]
    fn multiply_mac_and_div1_step_division() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);

        // Prepare data for MAC.W and MAC.L.
        bus.put_u16(0x2000, 0x7FFF); // +32767
        bus.put_u16(0x2002, 0x7FFF); // +32767
        bus.put_u32(0x2010, 0x4000_0000);
        bus.put_u32(0x2014, 0x4000_0000);

        bus.load_ops(
            0x0100,
            &[
                0x201E, // MULU.W R1, R0 -> MACL = 0xFFFF * 0xFFFF
                0x301D, // DMULS.L R1, R0 -> -2 * 3 = -6
                0x0028, // CLRMAC
                0x423F, // MAC.W @R3+, @R2+ (S=0 -> 64-bit)
                0x045F, // MAC.L @R5+, @R4+ (S=1 -> 48-bit saturate)
            ],
        );

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.r[0] = 0xFFFF_FFFE; // -2 (u16: 0xFFFE)
        cpu.r[1] = 0x0000_0003; // +3
        cpu.step(&mut bus); // MULU.W
        assert_eq!(cpu.macl, 0xFFFE * 3);

        cpu.step(&mut bus); // DMULS.L (-2 * 3 = -6)
        assert_eq!(cpu.mach, 0xFFFF_FFFF);
        assert_eq!(cpu.macl, (-6i32) as u32);

        cpu.step(&mut bus); // CLRMAC
        cpu.r[2] = 0x2000;
        cpu.r[3] = 0x2002;
        cpu.step(&mut bus); // MAC.W
        assert_eq!(cpu.mach, 0);
        assert_eq!(cpu.macl, (32767u32) * (32767u32));

        // Test MAC.L with S=1 saturation: 0x4000_0000 * 0x4000_0000 = 2^60 > 2^47-1!
        cpu.sr |= sr::S;
        cpu.mach = 0;
        cpu.macl = 0;
        cpu.r[4] = 0x2010;
        cpu.r[5] = 0x2014;
        cpu.step(&mut bus); // MAC.L saturating
        assert_eq!(cpu.mach, 0x0000_7FFF);
        assert_eq!(cpu.macl, 0xFFFF_FFFF);

        // Full 16-step unsigned division via DIV0U + 16x DIV1 + ROTCL: 1000 / 7 = 142 rem 6.
        let mut ops = vec![0x0019]; // DIV0U
        ops.extend(core::iter::repeat_n(0x3104, 16)); // 16x DIV1 R0, R1
        ops.push(0x4124); // ROTCL R1
        bus.load_ops(0x0300, &ops);
        cpu.pc = 0x0300;
        cpu.r[0] = 7 << 16; // Divisor in upper 16 bits
        cpu.r[1] = 1000; // 32-bit dividend
        for _ in 0..ops.len() {
            cpu.step(&mut bus);
        }
        let quotient = cpu.r[1] & 0xFFFF;
        assert_eq!(quotient, 1000 / 7);
    }

    #[test]
    fn divu_32_and_64_bit_and_overflow_irq() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.put_u32(80 * 4, 0x0500); // DIVU vector 80 -> 0x0500

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.sr = 0; // Unmask IRQs

        // 32/32 signed division: -100 / 7 = -14 rem -2.
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF00, 7); // DVSR
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF04, (-100i32) as u32); // DVDNT
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF14) as i32, -14);
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF10) as i32, -2);
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF08) & 1, 0);

        // 64/32 signed division: (0x0000_0001_0000_0005) / 4 = 0x4000_0001 rem 1.
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF00, 4); // DVSR
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF10, 1); // DVDNTH
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF14, 5); // DVDNTL (triggers 64/32)
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF14), 0x4000_0001);
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF10), 1);

        // Trigger divide-by-zero overflow with OVFIE enabled and priority 6.
        cpu.periph_write_u16(&mut bus, 0xFFFF_FEE2, 0x6000); // IPRA DIVU pri = 6
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF0C, 80); // VCRDIV = 80
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF08, 0x02); // DVCR.OVFIE = 1
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF00, 0); // DVSR = 0
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF04, 42); // DVDNT -> OVF!
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF14), 0x7FFF_FFFF);
        assert_eq!(cpu.periph_read_u32(0xFFFF_FF08) & 1, 1);

        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x0500);
        assert_eq!(cpu.imask(), 6);
    }

    #[test]
    fn frt_deferred_compare_match_sleep_wakeup_and_wdt_irq() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.put_u32(90 * 4, 0x0600); // FRT OCI vector 90
        bus.put_u32(91 * 4, 0x0700); // WDT ITI vector 91

        // Program at 0x0100: SLEEP; NOP
        bus.load_ops(0x0100, &[0x001B, 0x0009]);

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.sr = 0;

        // Configure FRT: phi/8, OCRA = 100 (800 cycles), OCIAE = 1, CCLRA = 1, pri = 5, vec = 90.
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE60, 0x0500); // IPRB FRT pri = 5
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE66, 90); // VCRC OCI = 90
        cpu.periph_write_u8(&mut bus, 0xFFFF_FE16, 0x00); // TCR = phi/8
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE14, 100); // OCRA = 100
        cpu.periph_write_u8(&mut bus, 0xFFFF_FE11, 0x01); // FTCSR.CCLRA = 1
        cpu.periph_write_u8(&mut bus, 0xFFFF_FE10, 0x08); // TIER.OCIAE = 1

        // Execute SLEEP and run for 1000 cycles: SLEEP should fast-forward directly to cycle 800
        // and immediately take the FRT compare-match interrupt!
        cpu.step(&mut bus); // SLEEP (3 cycles)
        assert!(cpu.sleeping);
        cpu.run_while(&mut bus, 1000, |c| c.pc != 0x0600);
        assert_eq!(cpu.pc, 0x0600);
        assert!(!cpu.sleeping);
        assert_eq!(cpu.imask(), 5);
        assert!(cpu.cycles() >= 800 && cpu.cycles() <= 810);
        assert_eq!(bus.get_u32(cpu.r[15]), 0x0102); // Return PC after SLEEP

        // Now test WDT interval timer interrupt with higher priority 8.
        cpu.periph_write_u16(&mut bus, 0xFFFF_FEE2, 0x0080); // IPRA WDT pri = 8
        cpu.periph_write_u16(&mut bus, 0xFFFF_FEE4, 91 << 8); // VCRWDT ITI = 91
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE80, 0x5AF0); // WTCNT = 0xF0 (16 ticks to overflow)
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE80, 0xA520); // WTCSR: TME=1, WT/IT=0, CKS=0 (/2 -> 32 cycles)
        bus.load_ops(0x0600, &[0x0009; 64]); // NOP sled
        cpu.run_while(&mut bus, cpu.cycles() + 100, |c| c.pc != 0x0700);
        assert_eq!(cpu.pc, 0x0700);
        assert_eq!(cpu.imask(), 8);
    }

    #[test]
    fn dmac_auto_request_burst_and_dreq_transfers() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.put_u32(96 * 4, 0x0A00); // DMAC ch0 vector 96

        // Fill source buffer at 0x2000 with 16 bytes.
        for i in 0..4u32 {
            bus.put_u32(0x2000 + i * 4, 0x1122_3344 + i);
        }

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.sr = 0;

        // Configure DMAC ch0: 16-byte burst auto-request, SM=inc, DM=inc, IE=1, DE=1, pri=7, vec=96.
        cpu.periph_write_u16(&mut bus, 0xFFFF_FEE2, 0x0700); // IPRA DMAC pri = 7
        cpu.periph_write_u32(&mut bus, 0xFFFF_FFA0, 96); // VCRDMA0 = 96
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF80, 0x2000); // SAR0
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF84, 0x3000); // DAR0
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF88, 4); // TCR0 = 4 longwords
        cpu.periph_write_u32(&mut bus, 0xFFFF_FFB0, 0x0001); // DMAOR.DME = 1
        // DM=01 (1<<14), SM=01 (1<<12), TS=11 (3<<10), AR=1 (1<<9), IE=1 (1<<2), DE=1 (1<<0)
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF8C, 0x5E05);

        for i in 0..4u32 {
            assert_eq!(bus.get_u32(0x3000 + i * 4), 0x1122_3344 + i);
        }
        assert_eq!(cpu.periph.dma[0].tcr, 0);
        assert_ne!(cpu.periph.dma[0].chcr & 0x02, 0); // TE set

        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x0A00);
        assert_eq!(cpu.imask(), 7);

        // External DREQ transfer on ch1 (word transfer, AR=0).
        bus.put_u16(0x4000, 0xABCD);
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF90, 0x4000); // SAR1
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF94, 0xC000_0010); // DAR1 -> internal 4 KiB RAM!
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF98, 1); // TCR1 = 1
        // DM=01, SM=01, TS=01 (word), AR=0, DE=1
        cpu.periph_write_u32(&mut bus, 0xFFFF_FF9C, 0x5401);
        assert!(cpu.dma_step_channel(&mut bus, 1));
        assert_eq!(cpu.read_u16_internal(&mut bus, 0xC000_0010), 0xABCD);
    }

    #[test]
    fn trapa_rte_internal_ram_and_bus_control_regs() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.put_u32(0x1000 + 35 * 4, 0x0300); // VBR=0x1000, TRAPA #35 -> 0x0300

        bus.load_ops(0x0100, &[0xC323, 0xE042]); // TRAPA #35; MOV #0x42, R0
        bus.load_ops(0x0300, &[0x002B, 0xE177]); // RTE; MOV #0x77, R1 (delay slot)

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.vbr = 0x1000;

        cpu.step(&mut bus); // TRAPA #35
        assert_eq!(cpu.pc, 0x0300);
        cpu.step(&mut bus); // RTE
        cpu.step(&mut bus); // delay slot MOV #0x77, R1
        assert_eq!(cpu.r[1], 0x77);
        assert_eq!(cpu.pc, 0x0102);
        cpu.step(&mut bus); // MOV #0x42, R0
        assert_eq!(cpu.r[0], 0x42);

        // CCR & BSC read/write state.
        cpu.periph_write_u8(&mut bus, 0xFFFF_FE92, 0x11); // CCR CE=1, CP=1 (self-clearing)
        assert_eq!(cpu.periph_read_u8(0xFFFF_FE92), 0x01);
        cpu.periph_write_u32(&mut bus, 0xFFFF_FFE0, 0x1234); // BCR1
        assert_eq!(cpu.periph_read_u32(0xFFFF_FFE0), 0x1234);
    }

    #[test]
    fn gbr_pc_relative_indirect_branches_and_nmi() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.put_u32(u32::from(vector::NMI) * 4, 0x0900);

        // Literal pool at 0x0110 (32-bit aligned) and 0x0114 (16-bit).
        bus.put_u32(0x0110, 0x1234_5678);
        bus.put_u16(0x0114, 0xFF80); // -128 signed

        // 0x0100: MOV.L @(disp=3,PC), R1 -> ((0x0104)&!3)+12 = 0x0110
        // 0x0102: MOV.W @(disp=7,PC), R2 -> 0x0106 + 14 = 0x0114
        // 0x0104: MOVA @(disp=2,PC), R0  -> ((0x0108)&!3)+8 = 0x0110
        // 0x0106: BRAF R3 (R3 = 0x20 -> target 0x010A + 0x20 = 0x012A)
        // 0x0108: OR.B #0x05, @(R0, GBR) (delay slot: GBR=0x2000, R0=0x0110 -> 0x2110)
        bus.load_ops(
            0x0100,
            &[
                0xD103, // MOV.L @(12,PC), R1
                0x9207, // MOV.W @(14,PC), R2
                0xC702, // MOVA @(8,PC), R0
                0x0323, // BRAF R3
                0xCF05, // OR.B #5, @(R0, GBR) (delay slot)
            ],
        );
        bus.write_u8(0x2110, 0xA0, 0);

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.gbr = 0x2000;
        cpu.r[3] = 0x0020;

        for _ in 0..5 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.r[1], 0x1234_5678);
        assert_eq!(cpu.r[2], 0xFFFF_FF80);
        assert_eq!(cpu.r[0], 0x0110);
        assert_eq!(bus.read_u8(0x2110, 0), 0xA5);
        assert_eq!(cpu.pc, 0x012A);

        // NMI must fire even when SR.I3..I0 == 15!
        assert_eq!(cpu.imask(), 15);
        cpu.raise_nmi();
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x0900);
        assert_eq!(bus.get_u32(cpu.r[15]), 0x012A);
    }

    #[test]
    fn frt_input_capture_irq() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.put_u32(88 * 4, 0x0B00); // FRT ICI vector 88

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.sr = 0;
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE60, 0x0400); // IPRB FRT pri = 4
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE66, 88 << 8); // VCRC ICI = 88
        cpu.periph_write_u8(&mut bus, 0xFFFF_FE10, 0x80); // TIER.ICIE = 1
        cpu.periph_write_u16(&mut bus, 0xFFFF_FE12, 0x1234); // FRC = 0x1234
        cpu.trigger_frt_input_capture();
        assert_eq!(cpu.periph_read_u16(0xFFFF_FE18), 0x1234);

        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x0B00);
        assert_eq!(cpu.imask(), 4);
    }

    #[test]
    fn savestate_roundtrip_and_corruption_rejection() {
        let mut bus = TestBus::new(0x10000);
        bus.put_u32(0x0000, 0x0100);
        bus.put_u32(0x0004, 0xF000);
        bus.load_ops(0x0100, &[0xE02A, 0x7005, 0xA002, 0xE111]);

        let mut cpu = Sh2::new();
        cpu.reset(&mut bus);
        cpu.internal_ram[42] = 0x5A;
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus); // BRA -> now inside delay slot

        let mut save_io = StateIo::save();
        cpu.state(&mut save_io);
        assert!(save_io.failed().is_none());
        let saved = save_io.into_bytes();

        let mut restored = Sh2::new();
        let mut load_io = StateIo::load(saved.clone());
        restored.state(&mut load_io);
        assert!(load_io.failed().is_none());
        assert_eq!(cpu, restored);

        // Corrupt SR with unimplemented bits and verify rejection.
        let mut bad_cpu = cpu.clone();
        bad_cpu.sr = 0xDEAD_BEEF;
        let mut bad_save = StateIo::save();
        bad_cpu.state(&mut bad_save);
        let bad_bytes = bad_save.into_bytes();
        let mut check = Sh2::new();
        let mut bad_load = StateIo::load(bad_bytes);
        check.state(&mut bad_load);
        assert!(bad_load.failed().is_some());

        // Truncated payload rejection.
        let mut trunc = Sh2::new();
        let mut trunc_load = StateIo::load(saved[..12].to_vec());
        trunc.state(&mut trunc_load);
        assert!(trunc_load.failed().is_some());
    }

    #[test]
    fn sh7604_irl_autovector_table() {
        // SH7604 Hardware Manual Table 5.1: IRL level -> autovector 64 + (level >> 1).
        let expected: [(u8, u8); 15] = [
            (1, 64),
            (2, 65),
            (3, 65),
            (4, 66),
            (5, 66),
            (6, 67),
            (7, 67),
            (8, 68),
            (9, 68),
            (10, 69),
            (11, 69),
            (12, 70),
            (13, 70),
            (14, 71),
            (15, 71),
        ];
        let mut bus = TestBus::new(0x10000);
        for (level, vec) in expected {
            assert_eq!(bus.irq_vector(level), vec, "IRL level {level} autovector");
        }
    }
}
