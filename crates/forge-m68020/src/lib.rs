//! Motorola MC68020 / MC68EC020 32-bit CISC CPU core.
//!
//! Written clean-room from public Motorola documentation:
//!
//! - Motorola, *M68000 Family Programmer's Reference Manual* (M68000PM/AD).
//! - Motorola, *MC68020 32-Bit Microprocessor User's Manual* (MC68020UM/AD).
//!
//! # Features
//!
//! - Configurable [`Model`]: full 32-bit [`Model::Mc68020`] (`0xFFFF_FFFF` address mask)
//!   and 24-bit [`Model::Mc68ec020`] (`0x00FF_FFFF` address mask), cached as `addr_mask`
//!   so hot paths never branch on the model enum.
//! - Complete M68000 base ISA plus all MC68020/MC68EC020 additions: scaled brief and
//!   full-format extension words (memory-indirect pre-indexed and post-indexed, base/index
//!   suppression, base and outer displacements), transparent unaligned word/long data
//!   accesses, 32-bit/64-bit `MULS.L`/`MULU.L`/`DIVS.L`/`DIVSL.L`/`DIVU.L`/`DIVUL.L`,
//!   all 8 bitfield instructions (`BFTST`, `BFEXTU`, `BFCHG`, `BFEXTS`, `BFCLR`, `BFFFO`,
//!   `BFSET`, `BFINS`), `EXTB.L`, `LINK.L`, `Bcc.L`/`BRA.L`/`BSR.L`, `CHK.L`, `CHK2`,
//!   `CMP2`, `CAS`, `CAS2`, `PACK`, `UNPK`, `TRAPcc`, `RTD`, `MOVEC`, `MOVES`,
//!   `MOVE from CCR`, `BKPT`, `VBR`-relocated exception vectors, and MC68020 stack frames
//!   (Formats `$0`, `$1`, `$2`, `$9`, `$A`, `$B`).
//! - Zero-cost monomorphized [`Bus`] trait by default, plus optional `dyn-bus` feature
//!   for faster development builds.
//! - Plain-data savestate serialization via [`forge_state::Stateful`] (`M020` v1) with
//!   `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

mod alu;
mod bitfield;
mod ea;
mod execute;
mod spin;
mod state;

/// Status register bit: Carry (bit 0).
pub const SR_C: u16 = 1 << 0;
/// Status register bit: Overflow (bit 1).
pub const SR_V: u16 = 1 << 1;
/// Status register bit: Zero (bit 2).
pub const SR_Z: u16 = 1 << 2;
/// Status register bit: Negative (bit 3).
pub const SR_N: u16 = 1 << 3;
/// Status register bit: Extend (bit 4).
pub const SR_X: u16 = 1 << 4;
/// Status register mask: Condition Code Register (bits 4..=0).
pub const SR_CCR_MASK: u16 = 0x001F;
/// Status register mask: Interrupt Priority Mask (bits 10..=8).
pub const SR_IPM_MASK: u16 = 0x0700;
/// Status register bit: Master / Interrupt state (bit 12).
pub const SR_M: u16 = 1 << 12;
/// Status register bit: Supervisor mode (bit 13).
pub const SR_S: u16 = 1 << 13;
/// Status register bit: Trace enable 0, trace on change of flow (bit 14).
pub const SR_T0: u16 = 1 << 14;
/// Status register bit: Trace enable 1, trace on any instruction (bit 15).
pub const SR_T1: u16 = 1 << 15;
/// Status register mask: Trace mode bits (`T1 | T0`).
pub const SR_TRACE_MASK: u16 = SR_T1 | SR_T0;
/// Status register mask of implemented bits on MC68020 (`T1, T0, S, M, I2..I0, X, N, Z, V, C`).
pub const SR_VALID_MASK: u16 = 0xF71F;

/// Mask of readable/writable bits in the MC68020 Cache Control Register (`CACR`: `F` bit 1, `E` bit 0).
/// Bits 2 (`CE`) and 3 (`C`) are self-clearing write-only strobes that always read as 0.
pub const CACR_VALID_MASK: u32 = 0x0000_0003;

/// Exception vector numbers (MC68020 User's Manual, Table 6-1).
pub mod vector {
    /// Address Error (odd PC on instruction fetch).
    pub const ADDRESS_ERROR: u8 = 3;
    /// Illegal Instruction (including `BKPT` without hardware acknowledge).
    pub const ILLEGAL_INSTRUCTION: u8 = 4;
    /// Integer Divide by Zero (`DIVU`, `DIVS`, `DIVU.L`, `DIVS.L`).
    pub const ZERO_DIVIDE: u8 = 5;
    /// `CHK` or `CHK2` out of bounds.
    pub const CHK: u8 = 6;
    /// `TRAPV`, `TRAPcc`, or `cpTRAPcc` condition true.
    pub const TRAPV: u8 = 7;
    /// Privilege Violation.
    pub const PRIVILEGE_VIOLATION: u8 = 8;
    /// Trace exception.
    pub const TRACE: u8 = 9;
    /// Line 1010 (A-line) Emulator.
    pub const LINE_1010: u8 = 10;
    /// Line 1111 (F-line) Emulator.
    pub const LINE_1111: u8 = 11;
    /// Coprocessor Protocol Violation.
    pub const COPROCESSOR_PROTOCOL_VIOLATION: u8 = 13;
    /// Format Error (invalid stack frame format on `RTE`).
    pub const FORMAT_ERROR: u8 = 14;
    /// Uninitialized Interrupt.
    pub const UNINITIALIZED_INTERRUPT: u8 = 15;
    /// Spurious Interrupt.
    pub const SPURIOUS_INTERRUPT: u8 = 24;
    /// Base vector for autovectored interrupts (add IPL `1..=7`).
    pub const AUTOVECTOR_BASE: u8 = 24;
    /// Base vector for `TRAP #0..=#15` (add trap number `0..=15`).
    pub const TRAP_BASE: u8 = 32;
}

/// MC68020 processor variant selecting the physical address bus width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Model {
    /// Full Motorola MC68020 with a 32-bit external address bus (`0xFFFF_FFFF`).
    Mc68020 = 0,
    /// Embedded Motorola MC68EC020 with a 24-bit external address bus (`0x00FF_FFFF`).
    Mc68ec020 = 1,
}

impl Model {
    /// Physical address bus mask for this processor model.
    #[inline(always)]
    pub const fn addr_mask(self) -> u32 {
        match self {
            Self::Mc68020 => 0xFFFF_FFFF,
            Self::Mc68ec020 => 0x00FF_FFFF,
        }
    }
}

/// External memory and interrupt bus connected to the MC68020 / MC68EC020.
///
/// All addresses passed to bus methods are already masked by [`Cpu::addr_mask`].
/// Time is counted in CPU clock cycles (`at: u64`).
pub trait Bus {
    /// Read an 8-bit byte from `addr` at CPU cycle `at`.
    fn read_u8(&mut self, addr: u32, at: u64) -> u8;

    /// Read a big-endian 16-bit word from `addr` at CPU cycle `at`.
    /// May be called with odd addresses (MC68020 supports unaligned data accesses).
    #[inline(always)]
    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        let hi = self.read_u8(addr, at);
        let lo = self.read_u8(addr.wrapping_add(1), at);
        u16::from_be_bytes([hi, lo])
    }

    /// Read a big-endian 32-bit long from `addr` at CPU cycle `at`.
    /// May be called with unaligned addresses.
    #[inline(always)]
    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        let hi = self.read_u16(addr, at);
        let lo = self.read_u16(addr.wrapping_add(2), at);
        (u32::from(hi) << 16) | u32::from(lo)
    }

    /// Write an 8-bit byte to `addr` at CPU cycle `at`.
    fn write_u8(&mut self, addr: u32, val: u8, at: u64);

    /// Write a big-endian 16-bit word to `addr` at CPU cycle `at`.
    /// May be called with odd addresses.
    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        self.write_u8(addr, (val >> 8) as u8, at);
        self.write_u8(addr.wrapping_add(1), val as u8, at);
    }

    /// Write a big-endian 32-bit long to `addr` at CPU cycle `at`.
    /// May be called with unaligned addresses.
    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        self.write_u16(addr, (val >> 16) as u16, at);
        self.write_u16(addr.wrapping_add(2), val as u16, at);
    }

    /// Fetch an 8-bit byte from program space (used by PC-relative byte reads).
    /// Defaults to [`Bus::read_u8`].
    #[inline(always)]
    fn fetch_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.read_u8(addr, at)
    }

    /// Fetch a big-endian 16-bit instruction or extension word from program space.
    /// Defaults to [`Bus::read_u16`].
    #[inline(always)]
    fn fetch_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.read_u16(addr, at)
    }

    /// Fetch a big-endian 32-bit extension long or reset vector from program space.
    /// Defaults to two [`Bus::fetch_u16`] calls.
    #[inline(always)]
    fn fetch_u32(&mut self, addr: u32, at: u64) -> u32 {
        let hi = self.fetch_u16(addr, at);
        let lo = self.fetch_u16(addr.wrapping_add(2), at);
        (u32::from(hi) << 16) | u32::from(lo)
    }

    /// Read an 8-bit byte using explicit function code `fc` (used by `MOVES`).
    /// Defaults to [`Bus::read_u8`].
    #[inline(always)]
    fn read_space_u8(&mut self, _fc: u8, addr: u32, at: u64) -> u8 {
        self.read_u8(addr, at)
    }

    /// Read a big-endian 16-bit word using explicit function code `fc` (used by `MOVES`).
    /// Defaults to [`Bus::read_u16`].
    #[inline(always)]
    fn read_space_u16(&mut self, _fc: u8, addr: u32, at: u64) -> u16 {
        self.read_u16(addr, at)
    }

    /// Read a big-endian 32-bit long using explicit function code `fc` (used by `MOVES`).
    /// Defaults to [`Bus::read_u32`].
    #[inline(always)]
    fn read_space_u32(&mut self, _fc: u8, addr: u32, at: u64) -> u32 {
        self.read_u32(addr, at)
    }

    /// Write an 8-bit byte using explicit function code `fc` (used by `MOVES`).
    /// Defaults to [`Bus::write_u8`].
    #[inline(always)]
    fn write_space_u8(&mut self, _fc: u8, addr: u32, val: u8, at: u64) {
        self.write_u8(addr, val, at);
    }

    /// Write a big-endian 16-bit word using explicit function code `fc` (used by `MOVES`).
    /// Defaults to [`Bus::write_u16`].
    #[inline(always)]
    fn write_space_u16(&mut self, _fc: u8, addr: u32, val: u16, at: u64) {
        self.write_u16(addr, val, at);
    }

    /// Write a big-endian 32-bit long using explicit function code `fc` (used by `MOVES`).
    /// Defaults to [`Bus::write_u32`].
    #[inline(always)]
    fn write_space_u32(&mut self, _fc: u8, addr: u32, val: u32, at: u64) {
        self.write_u32(addr, val, at);
    }

    /// Current interrupt priority level driven on `IPL2..IPL0` (`0..=7`).
    fn ipl(&mut self, _at: u64) -> u8 {
        0
    }

    /// Earliest CPU cycle at or after `at` when [`Bus::ipl`] could change
    /// without a bus write. Return `u64::MAX` if no timed interrupt is pending.
    fn next_interrupt(&mut self, at: u64) -> u64 {
        at
    }

    /// Acknowledge an interrupt at `level` (`1..=7`). Return `None` for
    /// autovectoring (`vector = 24 + level`), or `Some(vec)` for an external vector.
    fn acknowledge_irq(&mut self, _level: u8, _at: u64) -> Option<u8> {
        None
    }

    /// Called when the supervisor `RESET` instruction asserts `/RESET` to
    /// external peripherals.
    fn reset_peripherals(&mut self, _at: u64) {}

    /// Extra wait-state cycles added to a memory access (0 by default).
    fn wait_cycles(&mut self, _addr: u32, _at: u64) -> u64 {
        0
    }

    /// True if a write to `addr` could change [`Bus::ipl`].
    /// Returning `false` for plain RAM lets the CPU keep its cached `next_irq_check`.
    #[inline(always)]
    fn write_may_affect_ipl(&self, _addr: u32) -> bool {
        true
    }

    /// True if reading or fetching `addr` has no side effect, takes wait cycles that do not depend
    /// on the time, and gives the same value until this CPU writes it, the run ends or
    /// [`Bus::next_interrupt`] comes: plain ROM, and RAM that nothing else writes while this CPU
    /// runs. A board that answers `true` for any address also promises that [`Bus::ipl`] changes
    /// only at [`Bus::next_interrupt`] or after a write that [`Bus::write_may_affect_ipl`] flags.
    /// It lets [`Cpu::run`] pass wait loops at once; `false` (the default) keeps every
    /// instruction stepped.
    #[inline(always)]
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }

    /// True if writing `addr` only stores the value, so that writing the value it holds changes
    /// nothing (plain RAM). A wait loop may then write it, as long as each write stores what is
    /// already there. `false` by default.
    #[inline(always)]
    fn write_is_plain(&self, _addr: u32) -> bool {
        false
    }
}

/// Forwarding implementation so `&mut dyn Bus` can be passed under the `dyn-bus` feature.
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
        (**self).write_u8(addr, val, at);
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        (**self).write_u16(addr, val, at);
    }

    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        (**self).write_u32(addr, val, at);
    }

    #[inline(always)]
    fn fetch_u8(&mut self, addr: u32, at: u64) -> u8 {
        (**self).fetch_u8(addr, at)
    }

    #[inline(always)]
    fn fetch_u16(&mut self, addr: u32, at: u64) -> u16 {
        (**self).fetch_u16(addr, at)
    }

    #[inline(always)]
    fn fetch_u32(&mut self, addr: u32, at: u64) -> u32 {
        (**self).fetch_u32(addr, at)
    }

    #[inline(always)]
    fn read_space_u8(&mut self, fc: u8, addr: u32, at: u64) -> u8 {
        (**self).read_space_u8(fc, addr, at)
    }

    #[inline(always)]
    fn read_space_u16(&mut self, fc: u8, addr: u32, at: u64) -> u16 {
        (**self).read_space_u16(fc, addr, at)
    }

    #[inline(always)]
    fn read_space_u32(&mut self, fc: u8, addr: u32, at: u64) -> u32 {
        (**self).read_space_u32(fc, addr, at)
    }

    #[inline(always)]
    fn write_space_u8(&mut self, fc: u8, addr: u32, val: u8, at: u64) {
        (**self).write_space_u8(fc, addr, val, at);
    }

    #[inline(always)]
    fn write_space_u16(&mut self, fc: u8, addr: u32, val: u16, at: u64) {
        (**self).write_space_u16(fc, addr, val, at);
    }

    #[inline(always)]
    fn write_space_u32(&mut self, fc: u8, addr: u32, val: u32, at: u64) {
        (**self).write_space_u32(fc, addr, val, at);
    }

    #[inline(always)]
    fn ipl(&mut self, at: u64) -> u8 {
        (**self).ipl(at)
    }

    #[inline(always)]
    fn next_interrupt(&mut self, at: u64) -> u64 {
        (**self).next_interrupt(at)
    }

    #[inline(always)]
    fn acknowledge_irq(&mut self, level: u8, at: u64) -> Option<u8> {
        (**self).acknowledge_irq(level, at)
    }

    #[inline(always)]
    fn reset_peripherals(&mut self, at: u64) {
        (**self).reset_peripherals(at);
    }

    #[inline(always)]
    fn wait_cycles(&mut self, addr: u32, at: u64) -> u64 {
        (**self).wait_cycles(addr, at)
    }

    #[inline(always)]
    fn write_may_affect_ipl(&self, addr: u32) -> bool {
        (**self).write_may_affect_ipl(addr)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }

    #[inline(always)]
    fn write_is_plain(&self, addr: u32) -> bool {
        (**self).write_is_plain(addr)
    }
}

/// Operand size for MC68020 instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Size {
    Byte,
    Word,
    Long,
}

impl Size {
    #[inline(always)]
    pub(crate) const fn bytes(self) -> u32 {
        match self {
            Self::Byte => 1,
            Self::Word => 2,
            Self::Long => 4,
        }
    }

    #[inline(always)]
    pub(crate) const fn mask(self) -> u32 {
        match self {
            Self::Byte => 0x0000_00FF,
            Self::Word => 0x0000_FFFF,
            Self::Long => 0xFFFF_FFFF,
        }
    }

    #[inline(always)]
    pub(crate) const fn sign_bit(self) -> u32 {
        match self {
            Self::Byte => 0x0000_0080,
            Self::Word => 0x0000_8000,
            Self::Long => 0x8000_0000,
        }
    }
}

/// Outcome of executing a single opcode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExecOutcome {
    /// Normal sequential instruction completion.
    Normal,
    /// Instruction altered control flow (used by `T0` trace-on-change-of-flow).
    FlowChanged,
    /// Instruction itself raised an exception (suppresses simultaneous Trace).
    Exception,
}

/// Motorola MC68020 / MC68EC020 processor state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cpu {
    /// Processor variant ([`Model::Mc68020`] or [`Model::Mc68ec020`]).
    model: Model,
    /// Cached physical address mask (`0xFFFF_FFFF` or `0x00FF_FFFF`), avoiding enum branches.
    addr_mask: u32,
    /// Data registers `D0..D7`.
    pub d: [u32; 8],
    /// Address registers `A0..A7`. `a[7]` mirrors the currently active stack pointer
    /// (`usp`, `isp`, or `msp`); use [`Cpu::set_a`] or [`Cpu::set_sp`] to keep them in sync.
    pub a: [u32; 8],
    /// User Stack Pointer (`A7` when `SR_S == 0`).
    pub usp: u32,
    /// Interrupt Stack Pointer (`A7` when `SR_S == 1 && SR_M == 0`).
    pub isp: u32,
    /// Master Stack Pointer (`A7` when `SR_S == 1 && SR_M == 1`).
    pub msp: u32,
    /// Program Counter.
    pub pc: u32,
    /// Status Register (valid MC68020 bits: [`SR_VALID_MASK`] = `0xF71F`).
    pub sr: u16,
    /// Vector Base Register (`VBR`).
    pub vbr: u32,
    /// Source Function Code register (`SFC`, bits 2..0).
    pub sfc: u8,
    /// Destination Function Code register (`DFC`, bits 2..0).
    pub dfc: u8,
    /// Cache Control Register (`CACR`, readable bits `F` and `E`).
    pub cacr: u32,
    /// Cache Address Register (`CAAR`).
    pub caar: u32,
    /// True while halted by the `STOP` instruction, waiting for an interrupt.
    pub stopped: bool,
    /// Previous IPL level seen, for level-7 NMI edge detection.
    pub prev_ipl: u8,
    /// Pending edge-triggered level-7 interrupt latch.
    pub nmi_pending: bool,
    /// Total elapsed CPU clock cycles since power-on/reset.
    cycles: u64,
    /// Cached cycle before which `Bus::ipl` does not need to be queried.
    next_irq_check: u64,
    /// Current instruction opcode word.
    current_ir: u16,
    /// Address of the instruction currently being executed (for Format `$2` frames).
    instr_pc: u32,
    /// Loops found not to be waits (`spin.rs`).
    spin: spin::SpinCache,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new(Model::Mc68020)
    }
}

impl Cpu {
    /// Create a powered-on MC68020 or MC68EC020 in supervisor/interrupt mode (`SR = 0x2700`).
    /// Call [`Cpu::reset`] once the bus is ready to load `ISP` and `PC` from vectors 0 and 1.
    pub const fn new(model: Model) -> Self {
        Self {
            model,
            addr_mask: model.addr_mask(),
            d: [0; 8],
            a: [0; 8],
            usp: 0,
            isp: 0,
            msp: 0,
            pc: 0,
            sr: SR_S | SR_IPM_MASK,
            vbr: 0,
            sfc: 0,
            dfc: 0,
            cacr: 0,
            caar: 0,
            stopped: false,
            prev_ipl: 0,
            nmi_pending: false,
            cycles: 0,
            next_irq_check: 0,
            current_ir: 0,
            instr_pc: 0,
            spin: spin::SpinCache::NONE,
        }
    }

    /// Processor model configured for this CPU.
    #[inline(always)]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Physical address bus mask (`0xFFFF_FFFF` for MC68020, `0x00FF_FFFF` for MC68EC020).
    #[inline(always)]
    pub const fn addr_mask(&self) -> u32 {
        self.addr_mask
    }

    /// Perform a hardware reset: enter supervisor/interrupt mode (`S=1, M=0, IPM=7`),
    /// zero `VBR` and `CACR`, and load `ISP` from `$00000000` and `PC` from `$00000004`.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus);
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn reset_body<B: Bus>(&mut self, bus: &mut B) {
        self.sr = SR_S | SR_IPM_MASK;
        self.vbr = 0;
        self.cacr = 0;
        self.sfc = 0;
        self.dfc = 0;
        self.stopped = false;
        self.prev_ipl = 0;
        self.nmi_pending = false;
        self.next_irq_check = self.cycles;
        self.isp = self.read_program_u32(bus, 0x0000_0000);
        self.a[7] = self.isp;
        self.pc = self.read_program_u32(bus, 0x0000_0004);
        self.cycles = self.cycles.wrapping_add(40);
    }

    /// Total elapsed CPU clock cycles.
    #[inline(always)]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Set elapsed clock cycles (primarily for testing).
    #[inline(always)]
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
        self.next_irq_check = cycles;
    }

    /// Force an interrupt re-check on the next step.
    #[inline(always)]
    pub fn invalidate_irq_cache(&mut self) {
        self.next_irq_check = self.cycles;
    }

    /// Read address register `0..=7` (`7` reads the active stack pointer: `usp`, `isp`, or `msp`).
    #[inline(always)]
    pub const fn a(&self, reg: usize) -> u32 {
        if reg < 7 { self.a[reg] } else { self.sp() }
    }

    /// Write address register `0..=7` (`7` updates `a[7]` and the active stack pointer).
    #[inline(always)]
    pub fn set_a(&mut self, reg: usize, val: u32) {
        if reg < 7 {
            self.a[reg] = val;
        } else {
            self.set_sp(val);
        }
    }

    /// Read the active stack pointer (`usp` when `S=0`, `msp` when `S=1 && M=1`, else `isp`).
    #[inline(always)]
    pub const fn sp(&self) -> u32 {
        if self.sr & SR_S == 0 {
            self.usp
        } else if self.sr & SR_M != 0 {
            self.msp
        } else {
            self.isp
        }
    }

    /// Write the active stack pointer and mirror it into `a[7]`.
    #[inline(always)]
    pub fn set_sp(&mut self, val: u32) {
        self.a[7] = val;
        if self.sr & SR_S == 0 {
            self.usp = val;
        } else if self.sr & SR_M != 0 {
            self.msp = val;
        } else {
            self.isp = val;
        }
    }

    /// Synchronize `a[7]` from the currently active stack pointer (`usp`, `isp`, or `msp`).
    #[inline(always)]
    pub(crate) fn sync_a7(&mut self) {
        self.a[7] = self.sp();
    }

    /// True if the processor is in supervisor mode (`SR_S == 1`).
    #[inline(always)]
    pub const fn is_supervisor(&self) -> bool {
        self.sr & SR_S != 0
    }

    /// True if the processor is in master supervisor mode (`SR_S == 1 && SR_M == 1`).
    #[inline(always)]
    pub const fn is_master(&self) -> bool {
        self.sr & (SR_S | SR_M) == (SR_S | SR_M)
    }

    /// Current interrupt priority mask (`0..=7`).
    #[inline(always)]
    pub const fn ipl_mask(&self) -> u8 {
        ((self.sr & SR_IPM_MASK) >> 8) as u8
    }

    /// Set Status Register, masking unimplemented bits and syncing `a[7]`.
    #[inline(always)]
    pub fn set_sr(&mut self, val: u16) {
        self.sr = val & SR_VALID_MASK;
        self.sync_a7();
        self.next_irq_check = self.cycles;
    }

    /// Set Condition Code Register (low 5 bits of SR).
    #[inline(always)]
    pub fn set_ccr(&mut self, val: u8) {
        self.sr = (self.sr & !SR_CCR_MASK) | (u16::from(val) & SR_CCR_MASK);
    }

    /// Read Condition Code Register (low 5 bits of SR).
    #[inline(always)]
    pub const fn ccr(&self) -> u8 {
        (self.sr & SR_CCR_MASK) as u8
    }

    /// Execute instructions until `self.cycles() >= until`.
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
        while self.cycles < until {
            let pc = self.pc;
            self.step_inner(bus, Some(until));
            if self.cycles < until && self.branched_back(pc) {
                self.spin(bus, until);
            }
        }
    }

    /// Execute instructions until `self.cycles() >= until` or `keep_running(self)` returns false.
    pub fn run_while<B: Bus, F: Fn(&Self) -> bool>(
        &mut self,
        bus: &mut B,
        until: u64,
        keep_running: F,
    ) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_while_body::<_, F>(&mut bus, until, keep_running);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_while_body::<_, F>(bus, until, keep_running);
    }

    #[inline(never)]
    fn run_while_body<B: Bus, F: Fn(&Self) -> bool>(
        &mut self,
        bus: &mut B,
        until: u64,
        keep_running: F,
    ) {
        while self.cycles < until && keep_running(self) {
            self.step_inner(bus, Some(until));
        }
    }

    /// Execute one instruction (or take a pending interrupt if one is active).
    /// Returns the number of clock cycles consumed.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u64 {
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
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u64 {
        let start = self.cycles;
        self.step_inner(bus, None);
        self.cycles - start
    }

    #[inline(always)]
    fn step_inner<B: Bus>(&mut self, bus: &mut B, until: Option<u64>) {
        if self.cycles >= self.next_irq_check && self.check_interrupt(bus) {
            return;
        }

        if self.stopped {
            if let Some(limit_end) = until {
                let limit = limit_end.min(self.next_irq_check);
                if limit > self.cycles {
                    let steps = (limit - self.cycles).div_ceil(4);
                    self.cycles = self.cycles.wrapping_add(steps * 4);
                } else {
                    self.cycles = self.cycles.wrapping_add(4);
                }
            } else {
                self.cycles = self.cycles.wrapping_add(4);
            }
            return;
        }

        let trace_before = self.sr & SR_TRACE_MASK;
        let pc = self.pc;
        self.instr_pc = pc;

        // MC68020 allows unaligned data accesses, but instruction prefetch at an odd PC
        // raises an Address Error (vector 3).
        if pc & 1 != 0 {
            self.take_address_error(bus, pc);
            return;
        }

        let op = self.fetch_u16_at(bus, pc);
        self.current_ir = op;
        self.pc = pc.wrapping_add(2);

        let outcome = self.execute_opcode(bus, op);

        // MC68020 Trace modes (MC68020UM 6.3.6):
        // - T1=1: trace after every instruction (unless it took a higher-priority exception).
        // - T1=0, T0=1: trace after instructions that change program flow.
        if trace_before != 0 && outcome != ExecOutcome::Exception {
            let fire_trace = (trace_before & SR_T1 != 0)
                || (trace_before & SR_T0 != 0 && outcome == ExecOutcome::FlowChanged);
            if fire_trace {
                self.take_format2_exception(bus, vector::TRACE, self.instr_pc, 24);
            }
        }
    }

    /// Sample `Bus::ipl` and take an interrupt if unmasked (or NMI edge).
    #[inline(always)]
    fn check_interrupt<B: Bus>(&mut self, bus: &mut B) -> bool {
        let level = bus.ipl(self.cycles) & 7;
        if level == 0 && !self.nmi_pending {
            self.prev_ipl = 0;
            self.next_irq_check = bus.next_interrupt(self.cycles);
            return false;
        }
        self.check_interrupt_slow(bus, level)
    }

    #[cold]
    fn check_interrupt_slow<B: Bus>(&mut self, bus: &mut B, level: u8) -> bool {
        if level == 7 && self.prev_ipl < 7 {
            self.nmi_pending = true;
        }
        self.prev_ipl = level;

        let take = if self.nmi_pending {
            self.nmi_pending = false;
            Some(7)
        } else if level > 0 && level > self.ipl_mask() {
            Some(level)
        } else {
            None
        };

        if let Some(lvl) = take {
            self.stopped = false;
            let old_sr = self.sr;
            let ack = bus.acknowledge_irq(lvl, self.cycles);
            let vec = ack.unwrap_or(vector::AUTOVECTOR_BASE + lvl);
            let vec_offset = u16::from(vec) * 4;

            // Step 1: Enter supervisor mode (preserving M for the initial frame),
            // clear trace bits, and raise IPL mask to the acknowledged level.
            let sup_sr = (old_sr & !(SR_TRACE_MASK | SR_IPM_MASK)) | SR_S | (u16::from(lvl) << 8);
            self.sr = sup_sr;
            self.sync_a7();

            // Step 2: Push normal Format $0 frame onto the active supervisor stack
            // (MSP if M == 1, ISP if M == 0).
            self.push_u16(bus, vec_offset);
            self.push_u32(bus, self.pc);
            self.push_u16(bus, old_sr);

            // Step 3: If M == 1, clear M to switch to ISP and push a Format $1
            // throwaway frame carrying `sup_sr` (which has S=1, M=1 so RTE switches
            // back to MSP and pops the Format $0 frame).
            if sup_sr & SR_M != 0 {
                self.sr = sup_sr & !SR_M;
                self.sync_a7();
                self.push_u16(bus, 0x1000 | vec_offset);
                self.push_u32(bus, self.pc);
                self.push_u16(bus, sup_sr);
            }

            let vec_addr = self.vbr.wrapping_add(u32::from(vec_offset));
            self.pc = self.read_u32(bus, vec_addr);
            self.cycles = self.cycles.wrapping_add(30);
            self.next_irq_check = self.cycles;
            return true;
        }

        self.next_irq_check = bus.next_interrupt(self.cycles);
        false
    }

    /// Take a normal Format `$0` exception (4-word stack frame via `VBR + vec * 4`).
    #[cold]
    pub(crate) fn take_format0_exception<B: Bus>(&mut self, bus: &mut B, vec: u8, cycles: u64) {
        let old_sr = self.sr;
        let vec_offset = u16::from(vec) * 4;
        self.stopped = false;
        self.sr = (old_sr & !SR_TRACE_MASK) | SR_S;
        self.sync_a7();

        self.push_u16(bus, vec_offset);
        self.push_u32(bus, self.pc);
        self.push_u16(bus, old_sr);

        let vec_addr = self.vbr.wrapping_add(u32::from(vec_offset));
        self.pc = self.read_u32(bus, vec_addr);
        self.cycles = self.cycles.wrapping_add(cycles);
        self.next_irq_check = self.cycles;
    }

    /// Take a Format `$2` six-word exception (for `CHK`, `CHK2`, `TRAPcc`, `TRAPV`,
    /// `Zero Divide`, and `Trace`). `self.pc` holds the next instruction address and
    /// `instr_addr` holds the address of the trapping instruction.
    #[cold]
    pub(crate) fn take_format2_exception<B: Bus>(
        &mut self,
        bus: &mut B,
        vec: u8,
        instr_addr: u32,
        cycles: u64,
    ) {
        let old_sr = self.sr;
        let vec_offset = u16::from(vec) * 4;
        self.stopped = false;
        self.sr = (old_sr & !SR_TRACE_MASK) | SR_S;
        self.sync_a7();

        self.push_u32(bus, instr_addr);
        self.push_u16(bus, 0x2000 | vec_offset);
        self.push_u32(bus, self.pc);
        self.push_u16(bus, old_sr);

        let vec_addr = self.vbr.wrapping_add(u32::from(vec_offset));
        self.pc = self.read_u32(bus, vec_addr);
        self.cycles = self.cycles.wrapping_add(cycles);
        self.next_irq_check = self.cycles;
    }

    /// Take an Address Error exception (vector 3, Format `$A` short fault frame) for an odd PC.
    #[cold]
    fn take_address_error<B: Bus>(&mut self, bus: &mut B, fault_addr: u32) {
        let old_sr = self.sr;
        let vec_offset = u16::from(vector::ADDRESS_ERROR) * 4;
        self.stopped = false;
        self.sr = (old_sr & !SR_TRACE_MASK) | SR_S;
        self.sync_a7();

        // Format $A (16 words = 32 bytes):
        // SP+0: SR, SP+2: PC, SP+6: 0xA00C, SP+8..30: internal/fault info (SP+16 = fault addr).
        let sp = self.sp().wrapping_sub(32);
        self.set_sp(sp);
        for offset in (8u32..32).step_by(2) {
            self.write_u16(bus, sp.wrapping_add(offset), 0);
        }
        self.write_u16(bus, sp, old_sr);
        self.write_u32(bus, sp.wrapping_add(2), fault_addr);
        self.write_u16(bus, sp.wrapping_add(6), 0xA000 | vec_offset);
        self.write_u32(bus, sp.wrapping_add(16), fault_addr);

        let vec_addr = self.vbr.wrapping_add(u32::from(vec_offset));
        self.pc = self.read_u32(bus, vec_addr);
        self.cycles = self.cycles.wrapping_add(36);
        self.next_irq_check = self.cycles;
    }

    // -------------------------------------------------------------------------
    // Memory access helpers (transparent unaligned access + addr_mask)
    // -------------------------------------------------------------------------

    /// Read a byte from data space, applying `self.addr_mask`.
    #[inline(always)]
    pub(crate) fn read_u8<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        let a = addr & self.addr_mask;
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.read_u8(a, self.cycles)
    }

    /// Read a big-endian 16-bit word from data space (unaligned allowed).
    #[inline(always)]
    pub(crate) fn read_u16<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let a = addr & self.addr_mask;
        if a == self.addr_mask {
            let hi = self.read_u8(bus, a);
            let lo = self.read_u8(bus, 0);
            return u16::from_be_bytes([hi, lo]);
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.read_u16(a, self.cycles)
    }

    /// Read a big-endian 32-bit long from data space (unaligned allowed).
    #[inline(always)]
    pub(crate) fn read_u32<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let a = addr & self.addr_mask;
        if a > self.addr_mask - 3 {
            let b0 = self.read_u8(bus, addr);
            let b1 = self.read_u8(bus, addr.wrapping_add(1));
            let b2 = self.read_u8(bus, addr.wrapping_add(2));
            let b3 = self.read_u8(bus, addr.wrapping_add(3));
            return u32::from_be_bytes([b0, b1, b2, b3]);
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.read_u32(a, self.cycles)
    }

    /// Write a byte to data space, applying `self.addr_mask`.
    #[inline(always)]
    pub(crate) fn write_u8<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        let a = addr & self.addr_mask;
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.write_u8(a, val, self.cycles);
        if bus.write_may_affect_ipl(a) {
            self.next_irq_check = self.cycles;
        }
    }

    /// Write a big-endian 16-bit word to data space (unaligned allowed).
    #[inline(always)]
    pub(crate) fn write_u16<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        let a = addr & self.addr_mask;
        if a == self.addr_mask {
            self.write_u8(bus, a, (val >> 8) as u8);
            self.write_u8(bus, 0, val as u8);
            return;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.write_u16(a, val, self.cycles);
        if bus.write_may_affect_ipl(a) {
            self.next_irq_check = self.cycles;
        }
    }

    /// Write a big-endian 32-bit long to data space (unaligned allowed).
    #[inline(always)]
    pub(crate) fn write_u32<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u32) {
        let a = addr & self.addr_mask;
        if a > self.addr_mask - 3 {
            let [b0, b1, b2, b3] = val.to_be_bytes();
            self.write_u8(bus, addr, b0);
            self.write_u8(bus, addr.wrapping_add(1), b1);
            self.write_u8(bus, addr.wrapping_add(2), b2);
            self.write_u8(bus, addr.wrapping_add(3), b3);
            return;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.write_u32(a, val, self.cycles);
        if bus.write_may_affect_ipl(a) {
            self.next_irq_check = self.cycles;
        }
    }

    /// Read a byte from program space, applying `self.addr_mask`.
    #[inline(always)]
    pub(crate) fn read_program_u8<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        let a = addr & self.addr_mask;
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_u8(a, self.cycles)
    }

    /// Read a big-endian 16-bit word from program space, applying `self.addr_mask`.
    #[inline(always)]
    pub(crate) fn read_program_u16<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let a = addr & self.addr_mask;
        if a == self.addr_mask {
            let hi = self.read_program_u8(bus, a);
            let lo = self.read_program_u8(bus, 0);
            return u16::from_be_bytes([hi, lo]);
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_u16(a, self.cycles)
    }

    /// Read a big-endian 32-bit long from program space, applying `self.addr_mask`.
    #[inline(always)]
    pub(crate) fn read_program_u32<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let a = addr & self.addr_mask;
        if a > self.addr_mask - 3 {
            let b0 = self.read_program_u8(bus, addr);
            let b1 = self.read_program_u8(bus, addr.wrapping_add(1));
            let b2 = self.read_program_u8(bus, addr.wrapping_add(2));
            let b3 = self.read_program_u8(bus, addr.wrapping_add(3));
            return u32::from_be_bytes([b0, b1, b2, b3]);
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_u32(a, self.cycles)
    }

    /// Fetch a 16-bit instruction word at `addr` (already verified even).
    #[inline(always)]
    fn fetch_u16_at<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let a = addr & self.addr_mask;
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_u16(a, self.cycles)
    }

    /// Fetch the next 16-bit extension word at `PC` and advance `PC` by 2.
    #[inline(always)]
    pub(crate) fn fetch_word<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let w = self.read_program_u16(bus, self.pc);
        self.pc = self.pc.wrapping_add(2);
        w
    }

    /// Fetch the next 32-bit extension long at `PC` and advance `PC` by 4.
    #[inline(always)]
    pub(crate) fn fetch_long<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let l = self.read_program_u32(bus, self.pc);
        self.pc = self.pc.wrapping_add(4);
        l
    }

    /// Read from an explicit function-code address space (`MOVES`).
    pub(crate) fn read_space<B: Bus>(&mut self, bus: &mut B, fc: u8, addr: u32, size: Size) -> u32 {
        let a = addr & self.addr_mask;
        match size {
            Size::Byte => u32::from(bus.read_space_u8(fc, a, self.cycles)),
            Size::Word => {
                if a == self.addr_mask {
                    let hi = bus.read_space_u8(fc, a, self.cycles);
                    let lo = bus.read_space_u8(fc, 0, self.cycles);
                    u32::from(u16::from_be_bytes([hi, lo]))
                } else {
                    u32::from(bus.read_space_u16(fc, a, self.cycles))
                }
            }
            Size::Long => {
                if a > self.addr_mask - 3 {
                    let b0 = bus.read_space_u8(fc, addr & self.addr_mask, self.cycles);
                    let b1 =
                        bus.read_space_u8(fc, addr.wrapping_add(1) & self.addr_mask, self.cycles);
                    let b2 =
                        bus.read_space_u8(fc, addr.wrapping_add(2) & self.addr_mask, self.cycles);
                    let b3 =
                        bus.read_space_u8(fc, addr.wrapping_add(3) & self.addr_mask, self.cycles);
                    u32::from_be_bytes([b0, b1, b2, b3])
                } else {
                    bus.read_space_u32(fc, a, self.cycles)
                }
            }
        }
    }

    /// Write to an explicit function-code address space (`MOVES`).
    pub(crate) fn write_space<B: Bus>(
        &mut self,
        bus: &mut B,
        fc: u8,
        addr: u32,
        size: Size,
        val: u32,
    ) {
        let a = addr & self.addr_mask;
        match size {
            Size::Byte => bus.write_space_u8(fc, a, val as u8, self.cycles),
            Size::Word => {
                if a == self.addr_mask {
                    bus.write_space_u8(fc, a, (val >> 8) as u8, self.cycles);
                    bus.write_space_u8(fc, 0, val as u8, self.cycles);
                } else {
                    bus.write_space_u16(fc, a, val as u16, self.cycles);
                }
            }
            Size::Long => {
                if a > self.addr_mask - 3 {
                    let [b0, b1, b2, b3] = val.to_be_bytes();
                    bus.write_space_u8(fc, addr & self.addr_mask, b0, self.cycles);
                    bus.write_space_u8(fc, addr.wrapping_add(1) & self.addr_mask, b1, self.cycles);
                    bus.write_space_u8(fc, addr.wrapping_add(2) & self.addr_mask, b2, self.cycles);
                    bus.write_space_u8(fc, addr.wrapping_add(3) & self.addr_mask, b3, self.cycles);
                } else {
                    bus.write_space_u32(fc, a, val, self.cycles);
                }
            }
        }
        if bus.write_may_affect_ipl(a) {
            self.next_irq_check = self.cycles;
        }
    }

    /// Push a 16-bit word onto the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn push_u16<B: Bus>(&mut self, bus: &mut B, val: u16) {
        let sp = self.sp().wrapping_sub(2);
        self.set_sp(sp);
        self.write_u16(bus, sp, val);
    }

    /// Push a 32-bit long onto the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn push_u32<B: Bus>(&mut self, bus: &mut B, val: u32) {
        let sp = self.sp().wrapping_sub(4);
        self.set_sp(sp);
        self.write_u32(bus, sp, val);
    }

    /// Pop a 16-bit word from the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn pop_u16<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let sp = self.sp();
        let val = self.read_u16(bus, sp);
        self.set_sp(sp.wrapping_add(2));
        val
    }

    /// Pop a 32-bit long from the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn pop_u32<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let sp = self.sp();
        let val = self.read_u32(bus, sp);
        self.set_sp(sp.wrapping_add(4));
        val
    }

    /// Add `n` clock cycles to the cycle counter.
    #[inline(always)]
    pub(crate) fn add_cycles(&mut self, n: u64) {
        self.cycles = self.cycles.wrapping_add(n);
    }
}
