//! NEC V60 (uPD70616) and V70 (uPD70632) 32-bit CISC CPU core.
//!
//! Written clean-room from the public *NEC V60/V70 Microprocessor User's Manual*.
//! Supports:
//! - [`Model::V60`] (`uPD70616`): 24-bit external address bus (`addr_mask = 0x00FF_FFFF`,
//!   reset PC = `0x00FF_FFF0`, 16-bit external data bus; Sega System 32, Seta SSV).
//! - [`Model::V70`] (`uPD70632`): 32-bit external address bus (`addr_mask = 0xFFFF_FFFF`,
//!   reset PC = `0xFFFF_FFF0`, 32-bit external data bus; Jaleco MS32, Battle Stars).
//! - All 32 general-purpose 32-bit registers (`r[0..32]` with `AP = r29`, `FP = r30`,
//!   `SP = r31` synchronized with `ISP` / `L0SP..L3SP`), `PC`, `PSW`, and privileged
//!   system registers (`ISP`, `L0SP..L3SP`, `SBR`, `TR`, `SYCW`, `TKCW`, `PIR`, `PSW2`,
//!   `ATBR0..3`, `ATLR0..3`, `TRMODE`, `ADTR0..1`, `ADTMR0..1`).
//! - All 21 NEC V60/V70 addressing modes (Formats I through VII), full integer ALU,
//!   signed/unsigned multiply/divide/remainder including 64-bit `MULX`/`MULUX`/`DIVX`/
//!   `DIVUX`, bidirectional shifts/rotates, packed/zoned BCD, bit/bitfield/bit-string
//!   and character-string operations, IEEE-754 single/double floating-point, branches,
//!   loops, stack frames, I/O port instructions, and maskable/NMI interrupts.
//! - Fast-by-default monomorphized [`Bus`] (plus optional `dyn-bus` feature for rapid
//!   development builds), `#![forbid(unsafe_code)]`, zero per-step heap allocations,
//!   and versioned [`forge_state::Stateful`] serialization (`V60C` v1).

#![forbid(unsafe_code)]

mod am;
mod bitstr;
mod execute;
mod fpu;
mod spin;
mod state;
#[cfg(test)]
mod tests;

/// General-purpose register aliases in [`V60::r`].
pub mod reg {
    /// Argument Pointer (`AP`, `r29`).
    pub const AP: usize = 29;
    /// Frame Pointer (`FP`, `r30`).
    pub const FP: usize = 30;
    /// Active Stack Pointer (`SP`, `r31`).
    pub const SP: usize = 31;
}

/// Privileged system register indices for `LDPR` / `STPR` and [`V60::preg`].
pub mod preg {
    /// Interrupt Stack Pointer (`ISP`).
    pub const ISP: usize = 0;
    /// Execution Level 0 Stack Pointer (`L0SP`).
    pub const L0SP: usize = 1;
    /// Execution Level 1 Stack Pointer (`L1SP`).
    pub const L1SP: usize = 2;
    /// Execution Level 2 Stack Pointer (`L2SP`).
    pub const L2SP: usize = 3;
    /// Execution Level 3 Stack Pointer (`L3SP`).
    pub const L3SP: usize = 4;
    /// System Base Register (`SBR`, base address of the exception/interrupt vector table).
    pub const SBR: usize = 5;
    /// Task Register (`TR`).
    pub const TR: usize = 6;
    /// System Control Word (`SYCW`).
    pub const SYCW: usize = 7;
    /// Task Control Word (`TKCW`, includes IEEE-754 rounding mode in bits 1..=0).
    pub const TKCW: usize = 8;
    /// Processor Identification Register (`PIR`, read-only).
    pub const PIR: usize = 9;
    /// Secondary PSW (`PSW2`).
    pub const PSW2: usize = 15;
    /// Area Table Base Register 0 (`ATBR0`).
    pub const ATBR0: usize = 16;
    /// Area Table Length Register 0 (`ATLR0`).
    pub const ATLR0: usize = 17;
    /// Area Table Base Register 1 (`ATBR1`).
    pub const ATBR1: usize = 18;
    /// Area Table Length Register 1 (`ATLR1`).
    pub const ATLR1: usize = 19;
    /// Area Table Base Register 2 (`ATBR2`).
    pub const ATBR2: usize = 20;
    /// Area Table Length Register 2 (`ATLR2`).
    pub const ATLR2: usize = 21;
    /// Area Table Base Register 3 (`ATBR3`).
    pub const ATBR3: usize = 22;
    /// Area Table Length Register 3 (`ATLR3`).
    pub const ATLR3: usize = 23;
    /// Address Translation Mode Register (`TRMODE`).
    pub const TRMODE: usize = 24;
    /// Address Trap Register 0 (`ADTR0`).
    pub const ADTR0: usize = 25;
    /// Address Trap Register 1 (`ADTR1`).
    pub const ADTR1: usize = 26;
    /// Address Trap Mask Register 0 (`ADTMR0`).
    pub const ADTMR0: usize = 27;
    /// Address Trap Mask Register 1 (`ADTMR1`).
    pub const ADTMR1: usize = 28;
    /// Total privileged register slots allocated.
    pub const COUNT: usize = 32;
}

/// Bit definitions in the 32-bit Processor Status Word (`PSW`).
pub mod psw {
    /// Zero flag (bit 0).
    pub const Z: u32 = 1 << 0;
    /// Sign flag (bit 1).
    pub const S: u32 = 1 << 1;
    /// Overflow flag (bit 2).
    pub const OV: u32 = 1 << 2;
    /// Carry / borrow flag (bit 3).
    pub const CY: u32 = 1 << 3;
    /// Saturation flag (bit 8).
    pub const SAT: u32 = 1 << 8;
    /// Trace Enable flag (bit 16).
    pub const TE: u32 = 1 << 16;
    /// Address Trap Enable flag (bit 17).
    pub const AE: u32 = 1 << 17;
    /// Interrupt Enable flag (bit 18; `1` = maskable external IRQs enabled, `0` = disabled).
    pub const IE: u32 = 1 << 18;
    /// Execution Level field mask (`EL`, bits 25..=24; `0` = kernel, `3` = user).
    pub const EL_MASK: u32 = 0x03 << 24;
    /// Execution Level field bit shift.
    pub const EL_SHIFT: u32 = 24;
    /// Instruction Pending flag (`IP`, bit 26).
    pub const IP: u32 = 1 << 26;
    /// Trace Pending flag (`TP`, bit 27).
    pub const TP: u32 = 1 << 27;
    /// Interrupt Stack select (`IS`, bit 28; `1` = `ISP`, `0` = `L0SP..L3SP`).
    pub const IS: u32 = 1 << 28;
    /// V20/V30 Emulation Mode flag (`EM`, bit 29; `0` = native mode).
    pub const EM: u32 = 1 << 29;
    /// Asynchronous Task Trap Active (`ATA`, bit 30).
    pub const ATA: u32 = 1 << 30;
    /// Asynchronous System Trap Active (`ASA`, bit 31).
    pub const ASA: u32 = 1 << 31;
    /// Mask of condition-code bits (`Z | S | OV | CY`).
    pub const CC_MASK: u32 = Z | S | OV | CY;
    /// Reset value of `PSW` (`0x1000_0000`: `IS = 1`, `IE = 0`, `EL = 0`, native physical mode).
    pub const RESET: u32 = IS;
}

/// Standard NEC V60/V70 exception and interrupt vector numbers (`SBR + vector * 4`,
/// per uPD70616 Programmer's Reference Manual Figure 8-2).
pub mod vector {
    /// Non-Maskable Interrupt (`NMI`, vector 2).
    pub const NMI: u8 = 2;
    /// Instruction Breakpoint (`BRK`, vector 13).
    pub const BRK: u8 = 13;
    /// Reserved / Illegal Opcode (vector 16).
    pub const ILLEGAL: u8 = 16;
    /// Integer Arithmetic Exception (Zero Divide / `BRKV`, vector 21).
    pub const INTEGER_ARITH: u8 = 21;
    /// Integer Zero Divide (vector 21).
    pub const ZERO_DIVIDE: u8 = INTEGER_ARITH;
    /// Overflow Trap (`BRKV`, vector 21).
    pub const BRKV: u8 = INTEGER_ARITH;
    /// Floating-Point Arithmetic Exception (`TRAPFL`, vector 22).
    pub const TRAPFL: u8 = 22;
    /// Change Execution Level base vector (`CHLVL`, vectors 24..=27).
    pub const CHLVL_BASE: u8 = 24;
    /// Base vector for software `TRAP #0..#15` (vectors 48..=63 = `0x30 + n`).
    pub const TRAP_BASE: u8 = 48;
}

/// NEC V60 / V70 CPU variant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Model {
    /// NEC V60 (`uPD70616`): 24-bit address bus (`0x00FF_FFFF`), 16-bit external data bus,
    /// reset PC = `0x00FF_FFF0`.
    #[default]
    V60,
    /// NEC V70 (`uPD70632`): 32-bit address bus (`0xFFFF_FFFF`), 32-bit external data bus,
    /// reset PC = `0xFFFF_FFF0`.
    V70,
}

impl Model {
    /// Physical address mask (`0x00FF_FFFF` on V60, `0xFFFF_FFFF` on V70).
    #[inline]
    #[must_use]
    pub const fn addr_mask(self) -> u32 {
        match self {
            Self::V60 => 0x00FF_FFFF,
            Self::V70 => 0xFFFF_FFFF,
        }
    }

    /// Power-on reset program counter (`0x00FF_FFF0` on V60, `0xFFFF_FFF0` on V70).
    #[inline]
    #[must_use]
    pub const fn reset_pc(self) -> u32 {
        match self {
            Self::V60 => 0x00FF_FFF0,
            Self::V70 => 0xFFFF_FFF0,
        }
    }

    /// Processor Identification Register (`PIR`) value.
    #[inline]
    #[must_use]
    pub const fn pir(self) -> u32 {
        match self {
            Self::V60 => 0x0000_6000,
            Self::V70 => 0x0000_7000,
        }
    }
}

/// Memory, I/O, and interrupt bus interface driven by a [`V60`] CPU.
pub trait Bus {
    /// Read one byte from physical address `addr`.
    fn read_u8(&mut self, addr: u32) -> u8;

    /// Write one byte to physical address `addr`.
    fn write_u8(&mut self, addr: u32, val: u8);

    /// Read a little-endian 16-bit halfword from `addr`.
    fn read_u16(&mut self, addr: u32) -> u16 {
        let lo = self.read_u8(addr);
        let hi = self.read_u8(addr.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }

    /// Read a little-endian 32-bit word from `addr`.
    fn read_u32(&mut self, addr: u32) -> u32 {
        let lo = self.read_u16(addr);
        let hi = self.read_u16(addr.wrapping_add(2));
        u32::from(lo) | (u32::from(hi) << 16)
    }

    /// Write a little-endian 16-bit halfword to `addr`.
    fn write_u16(&mut self, addr: u32, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.write_u8(addr, lo);
        self.write_u8(addr.wrapping_add(1), hi);
    }

    /// Write a little-endian 32-bit word to `addr`.
    fn write_u32(&mut self, addr: u32, val: u32) {
        self.write_u16(addr, val as u16);
        self.write_u16(addr.wrapping_add(2), (val >> 16) as u16);
    }

    /// Read one byte from the V60/V70 I/O address space (`IN.B`). Defaults to `0xFF`.
    fn io_read_u8(&mut self, _addr: u32) -> u8 {
        0xFF
    }

    /// Read a little-endian 16-bit halfword from the I/O address space (`IN.H`).
    fn io_read_u16(&mut self, addr: u32) -> u16 {
        let lo = self.io_read_u8(addr);
        let hi = self.io_read_u8(addr.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }

    /// Read a little-endian 32-bit word from the I/O address space (`IN.W`).
    fn io_read_u32(&mut self, addr: u32) -> u32 {
        let lo = self.io_read_u16(addr);
        let hi = self.io_read_u16(addr.wrapping_add(2));
        u32::from(lo) | (u32::from(hi) << 16)
    }

    /// Write one byte to the V60/V70 I/O address space (`OUT.B`). Defaults to a no-op.
    fn io_write_u8(&mut self, _addr: u32, _val: u8) {}

    /// Write a little-endian 16-bit halfword to the I/O address space (`OUT.H`).
    fn io_write_u16(&mut self, addr: u32, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.io_write_u8(addr, lo);
        self.io_write_u8(addr.wrapping_add(1), hi);
    }

    /// Write a little-endian 32-bit word to the I/O address space (`OUT.W`).
    fn io_write_u32(&mut self, addr: u32, val: u32) {
        self.io_write_u16(addr, val as u16);
        self.io_write_u16(addr.wrapping_add(2), (val >> 16) as u16);
    }

    /// Query whether a maskable external interrupt (`INT`) is currently asserted.
    fn irq_pending(&mut self) -> bool {
        false
    }

    /// Interrupt-acknowledge callback invoked when the CPU accepts an external IRQ;
    /// returns the 8-bit interrupt vector number (`SBR + vector * 4`).
    fn acknowledge_irq(&mut self) -> u8 {
        0x10
    }

    /// Query whether a non-maskable interrupt (`NMI`) is currently asserted.
    fn nmi_pending(&mut self) -> bool {
        false
    }

    /// Acknowledge callback invoked when the CPU accepts an external `NMI`.
    fn acknowledge_nmi(&mut self) {}

    /// True if reading `addr` (data or an instruction) has no side effect and gives the same
    /// value until this CPU writes or its run ends: plain ROM, and RAM that nothing else writes
    /// while this CPU runs. A board that answers `true` for any address also promises that its
    /// interrupt inputs do not change within a run while the CPU only reads such addresses.
    /// It lets [`V60::run`] and [`V60::pass_wait`] pass wait loops at once; `false` (the
    /// default) keeps every instruction stepped.
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }
}

/// Blanket implementation allowing `&mut dyn Bus` when the `dyn-bus` feature is enabled.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_u8(&mut self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        (**self).write_u8(addr, val);
    }

    #[inline(always)]
    fn read_u16(&mut self, addr: u32) -> u16 {
        (**self).read_u16(addr)
    }

    #[inline(always)]
    fn read_u32(&mut self, addr: u32) -> u32 {
        (**self).read_u32(addr)
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16) {
        (**self).write_u16(addr, val);
    }

    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32) {
        (**self).write_u32(addr, val);
    }

    #[inline(always)]
    fn io_read_u8(&mut self, addr: u32) -> u8 {
        (**self).io_read_u8(addr)
    }

    #[inline(always)]
    fn io_read_u16(&mut self, addr: u32) -> u16 {
        (**self).io_read_u16(addr)
    }

    #[inline(always)]
    fn io_read_u32(&mut self, addr: u32) -> u32 {
        (**self).io_read_u32(addr)
    }

    #[inline(always)]
    fn io_write_u8(&mut self, addr: u32, val: u8) {
        (**self).io_write_u8(addr, val);
    }

    #[inline(always)]
    fn io_write_u16(&mut self, addr: u32, val: u16) {
        (**self).io_write_u16(addr, val);
    }

    #[inline(always)]
    fn io_write_u32(&mut self, addr: u32, val: u32) {
        (**self).io_write_u32(addr, val);
    }

    #[inline(always)]
    fn irq_pending(&mut self) -> bool {
        (**self).irq_pending()
    }

    #[inline(always)]
    fn acknowledge_irq(&mut self) -> u8 {
        (**self).acknowledge_irq()
    }

    #[inline(always)]
    fn nmi_pending(&mut self) -> bool {
        (**self).nmi_pending()
    }

    #[inline(always)]
    fn acknowledge_nmi(&mut self) {
        (**self).acknowledge_nmi();
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }
}

/// NEC V60 / V70 32-bit CISC CPU state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V60 {
    model: Model,
    /// Cached physical address mask (`0x00FF_FFFF` for V60, `0xFFFF_FFFF` for V70).
    addr_mask: u32,
    /// 32 general-purpose 32-bit registers (`r[29] = AP`, `r[30] = FP`, `r[31] = SP`).
    pub r: [u32; 32],
    /// Program counter.
    pub pc: u32,
    /// 32-bit Processor Status Word (`PSW`).
    pub psw: u32,
    /// Privileged system registers indexed by [`preg`] constants.
    pub preg: [u32; preg::COUNT],
    /// `true` while halted by `HALT` waiting for an unmasked IRQ or NMI.
    pub halted: bool,
    /// Edge-latched internal NMI request set by [`V60::raise_nmi`].
    pub nmi_pending: bool,
    /// Total CPU cycles executed since creation or reset.
    cycles: u64,
    /// Loops found not to be waits (`spin.rs`).
    spin: spin::SpinCache,
}

impl Default for V60 {
    fn default() -> Self {
        Self::new()
    }
}

impl V60 {
    /// Create a new NEC V60 (`Model::V60`) in hardware reset state.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_model(Model::V60)
    }

    /// Create a new NEC V70 (`Model::V70`) in hardware reset state.
    #[must_use]
    pub const fn v70() -> Self {
        Self::with_model(Model::V70)
    }

    /// Create a new CPU of the specified [`Model`] in hardware reset state.
    #[must_use]
    pub const fn with_model(model: Model) -> Self {
        let mut pregs = [0u32; preg::COUNT];
        pregs[preg::SYCW] = 0x0000_0070;
        pregs[preg::TKCW] = 0x0000_E000;
        pregs[preg::PIR] = model.pir();
        pregs[preg::PSW2] = 0x0000_F002;
        Self {
            model,
            addr_mask: model.addr_mask(),
            r: [0; 32],
            pc: model.reset_pc(),
            psw: psw::RESET,
            preg: pregs,
            halted: false,
            nmi_pending: false,
            cycles: 0,
            spin: spin::SpinCache::NONE,
        }
    }

    /// Reset CPU registers to hardware power-on defaults (preserving [`Model`]).
    pub fn reset(&mut self) {
        *self = Self::with_model(self.model);
    }

    /// Selected CPU model (`V60` or `V70`).
    #[inline]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Physical address mask (`0x00FF_FFFF` for V60, `0xFFFF_FFFF` for V70).
    #[inline]
    #[must_use]
    pub const fn addr_mask(&self) -> u32 {
        self.addr_mask
    }

    /// Total CPU cycles elapsed since creation or reset.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Latch a pending non-maskable interrupt (`NMI`).
    #[inline]
    pub fn raise_nmi(&mut self) {
        self.nmi_pending = true;
    }

    /// Active stack pointer index in [`V60::preg`] (`ISP` when `PSW.IS == 1`,
    /// otherwise `L0SP..=L3SP` per `PSW.EL`).
    #[inline]
    #[must_use]
    pub const fn active_sp_slot(psw_val: u32) -> usize {
        if psw_val & psw::IS != 0 {
            preg::ISP
        } else {
            preg::L0SP + (((psw_val & psw::EL_MASK) >> psw::EL_SHIFT) as usize)
        }
    }

    /// Synchronize `r[31]` (`SP`) into the currently active `ISP`/`LxSP` slot.
    #[inline]
    pub fn flush_sp(&mut self) {
        let slot = Self::active_sp_slot(self.psw);
        self.preg[slot] = self.r[reg::SP];
    }

    /// Update `PSW`, banking `r[31]` (`SP`) automatically if `IS` or `EL` changes.
    #[inline]
    pub fn set_psw(&mut self, new_psw: u32) {
        let old_slot = Self::active_sp_slot(self.psw);
        let new_slot = Self::active_sp_slot(new_psw);
        if old_slot != new_slot {
            self.preg[old_slot] = self.r[reg::SP];
            self.r[reg::SP] = self.preg[new_slot];
        }
        self.psw = new_psw;
    }

    /// Read a privileged register (`0..32`).
    ///
    /// Per the NEC uPD70616 Programmer's Reference Manual Section 8 ("Interrupt/Exception Stacks"),
    /// the five privileged stack pointer registers (`ISP`, `L0SP..L3SP`) are independent of `R31`
    /// (`SP`) and are synchronized only when the active stack changes via `PSW.IS` / `PSW.EL`.
    #[inline]
    #[must_use]
    pub fn read_preg(&self, idx: usize) -> u32 {
        self.preg[idx & 0x1F]
    }

    /// Write a privileged register (`0..32`), ignoring writes to read-only `PIR`.
    ///
    /// Does not modify `R31` (`SP`): `ISP` and `L0SP..L3SP` form a separate cache switched into
    /// `R31` only when `PSW.IS` or `PSW.EL` changes.
    #[inline]
    pub fn write_preg(&mut self, idx: usize, val: u32) {
        let idx = idx & 0x1F;
        if idx == preg::PIR {
            return;
        }
        self.preg[idx] = val;
    }

    /// Test whether a `PSW` flag bit is set.
    #[inline]
    #[must_use]
    pub const fn flag(&self, bit: u32) -> bool {
        self.psw & bit != 0
    }

    /// Set or clear a single `PSW` flag bit.
    #[inline]
    pub fn set_flag(&mut self, bit: u32, set: bool) {
        if set {
            self.psw |= bit;
        } else {
            self.psw &= !bit;
        }
    }

    /// Mask an address to the physical address bus width of the active model.
    #[inline]
    #[must_use]
    pub const fn mask_addr(&self, addr: u32) -> u32 {
        addr & self.addr_mask
    }

    #[inline]
    pub(crate) fn mem_read_u8<B: Bus>(&self, bus: &mut B, addr: u32) -> u8 {
        bus.read_u8(addr & self.addr_mask)
    }

    #[inline]
    pub(crate) fn mem_read_u16<B: Bus>(&self, bus: &mut B, addr: u32) -> u16 {
        bus.read_u16(addr & self.addr_mask)
    }

    #[inline]
    pub(crate) fn mem_read_u32<B: Bus>(&self, bus: &mut B, addr: u32) -> u32 {
        bus.read_u32(addr & self.addr_mask)
    }

    #[inline]
    pub(crate) fn mem_read_u64<B: Bus>(&self, bus: &mut B, addr: u32) -> u64 {
        let lo = self.mem_read_u32(bus, addr);
        let hi = self.mem_read_u32(bus, addr.wrapping_add(4));
        u64::from(lo) | (u64::from(hi) << 32)
    }

    #[inline]
    pub(crate) fn mem_write_u8<B: Bus>(&self, bus: &mut B, addr: u32, val: u8) {
        bus.write_u8(addr & self.addr_mask, val);
    }

    #[inline]
    pub(crate) fn mem_write_u16<B: Bus>(&self, bus: &mut B, addr: u32, val: u16) {
        bus.write_u16(addr & self.addr_mask, val);
    }

    #[inline]
    pub(crate) fn mem_write_u32<B: Bus>(&self, bus: &mut B, addr: u32, val: u32) {
        bus.write_u32(addr & self.addr_mask, val);
    }

    #[inline]
    pub(crate) fn mem_write_u64<B: Bus>(&self, bus: &mut B, addr: u32, val: u64) {
        self.mem_write_u32(bus, addr, val as u32);
        self.mem_write_u32(bus, addr.wrapping_add(4), (val >> 32) as u32);
    }

    #[inline]
    pub(crate) fn fetch_u8<B: Bus>(&mut self, bus: &mut B) -> u8 {
        let b = self.mem_read_u8(bus, self.pc);
        self.pc = self.pc.wrapping_add(1) & self.addr_mask;
        b
    }

    #[inline]
    pub(crate) fn fetch_u16<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch_u8(bus);
        let hi = self.fetch_u8(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline]
    pub(crate) fn fetch_u32<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let lo = self.fetch_u16(bus);
        let hi = self.fetch_u16(bus);
        u32::from(lo) | (u32::from(hi) << 16)
    }

    #[inline]
    pub(crate) fn push_u32<B: Bus>(&mut self, bus: &mut B, val: u32) {
        self.r[reg::SP] = self.r[reg::SP].wrapping_sub(4);
        self.mem_write_u32(bus, self.r[reg::SP], val);
    }

    #[inline]
    pub(crate) fn pop_u32<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let val = self.mem_read_u32(bus, self.r[reg::SP]);
        self.r[reg::SP] = self.r[reg::SP].wrapping_add(4);
        val
    }

    /// Dispatch an exception or interrupt vector `vec` through `SBR + vec * 4`.
    ///
    /// Switches to `EL = 0`, `IS = 1`, `ID = 1`, pushes the old `PSW` and return `PC`
    /// onto `ISP`, and branches to the 32-bit handler address loaded from the vector table.
    pub fn interrupt<B: Bus>(&mut self, bus: &mut B, vec: u8) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.interrupt_body(&mut bus, vec)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.interrupt_body(bus, vec)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    pub(crate) fn interrupt_body<B: Bus>(&mut self, bus: &mut B, vec: u8) -> u32 {
        self.halted = false;
        let old_psw = self.psw;
        let ret_pc = self.pc;
        // Hardware interrupt: EL = 0, IS = 1, IE = 0 (disabled), TE/TP/AE/EM = 0.
        let new_psw =
            (old_psw & !(psw::EL_MASK | psw::IE | psw::TE | psw::TP | psw::AE | psw::EM)) | psw::IS;
        self.set_psw(new_psw);
        self.push_u32(bus, old_psw);
        self.push_u32(bus, ret_pc);
        let entry = self.preg[preg::SBR].wrapping_add(u32::from(vec) * 4);
        self.pc = self.mem_read_u32(bus, entry) & self.addr_mask;
        24
    }

    /// Dispatch a software trap or exception vector `vec` with exception code word pushed
    /// below `PSW` and `PC` (Figure 8-3 Exception stack format).
    pub(crate) fn exception_body<B: Bus>(&mut self, bus: &mut B, vec: u8, exc_code: u32) -> u32 {
        self.halted = false;
        let old_psw = self.psw;
        let ret_pc = self.pc;
        let new_psw = old_psw & !(psw::EL_MASK | psw::TE | psw::TP | psw::AE | psw::EM);
        self.set_psw(new_psw);
        self.push_u32(bus, exc_code);
        self.push_u32(bus, old_psw);
        self.push_u32(bus, ret_pc);
        let entry = self.preg[preg::SBR].wrapping_add(u32::from(vec) * 4);
        self.pc = self.mem_read_u32(bus, entry) & self.addr_mask;
        28
    }

    /// Execute one instruction (or service a pending NMI/IRQ or idle while halted)
    /// and return the number of CPU cycles elapsed.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let ran = self.step_inner(bus);
        self.cycles = self.cycles.wrapping_add(u64::from(ran));
        ran
    }

    /// Execute instructions until at least `budget` CPU cycles have elapsed,
    /// fast-forwarding idle cycles when halted without a pending wake-up interrupt.
    pub fn run<B: Bus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, budget)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, budget)
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, budget: u32) -> u32 {
        let mut spent = 0u32;
        while spent < budget {
            if self.halted && !self.can_wake(bus) {
                let rem = budget - spent;
                self.cycles = self.cycles.wrapping_add(u64::from(rem));
                return budget;
            }
            let pc = self.pc;
            let ran = self.step_inner(bus);
            self.cycles = self.cycles.wrapping_add(u64::from(ran));
            spent = spent.saturating_add(ran);
            if spent < budget && self.branched_back(pc) {
                spent += self.pass_wait(bus, budget - spent);
            }
        }
        spent
    }

    #[inline]
    fn can_wake<B: Bus>(&self, bus: &mut B) -> bool {
        self.nmi_pending || bus.nmi_pending() || ((self.psw & psw::IE) != 0 && bus.irq_pending())
    }
}
