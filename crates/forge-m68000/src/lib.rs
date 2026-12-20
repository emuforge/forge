//! Motorola 68000 and 68010 CPU core ([`Cpu::new`], [`Cpu::new_68010`]), written from public Motorola documentation and
//! verified against `SingleStepTests/m68000` (MIT).
//!
//! # Sources
//!
//! - Motorola, *M68000 Family Programmer's Reference Manual* (M68000PM/AD).
//! - Motorola, *MC68000 8-/16-/32-Bit Microprocessors User's Manual* (MC68000UM/AD),
//!   section 8 for instruction execution times and exception frames.
//! - SingleStepTests `m68000` (MIT), for edge-case flag behavior on `ABCD`,
//!   `SBCD`, `NBCD`, `DIVU`/`DIVS` overflow, and `CHK`.
//!
//! # Contract with a machine
//!
//! - Time is counted in CPU clock cycles ([`Cpu::cycles`]). Every bus access
//!   passes the current cycle `at` so peripheral devices can catch up lazily.
//! - [`Bus::next_interrupt`] lets [`Cpu::run`] avoid polling [`Bus::ipl`] on
//!   every instruction until an interrupt can actually become pending or a
//!   write/status change invalidates the cached next-check cycle.
//! - State is plain data ([`forge_state::Stateful`]), with no heap allocations
//!   during execution and `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

mod alu;
mod ea;
mod execute;
mod m68010;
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
/// Status register bit: Supervisor mode (bit 13).
pub const SR_S: u16 = 1 << 13;
/// Status register bit: Trace mode (bit 15).
pub const SR_T: u16 = 1 << 15;
/// Status register mask of implemented bits on MC68000 (T, S, I2..I0, X, N, Z, V, C).
pub const SR_VALID_MASK: u16 = 0xA71F;

/// Exception vector numbers (MC68000 User's Manual, Table 6-2).
pub mod vector {
    /// Address Error (odd word/long access or odd PC).
    pub const ADDRESS_ERROR: u8 = 3;
    /// Illegal Instruction.
    pub const ILLEGAL_INSTRUCTION: u8 = 4;
    /// Integer Divide by Zero.
    pub const ZERO_DIVIDE: u8 = 5;
    /// CHK Instruction out of bounds.
    pub const CHK: u8 = 6;
    /// TRAPV Instruction with V set.
    pub const TRAPV: u8 = 7;
    /// Privilege Violation.
    pub const PRIVILEGE_VIOLATION: u8 = 8;
    /// Trace exception.
    pub const TRACE: u8 = 9;
    /// Line 1010 (A-line) Emulator.
    pub const LINE_1010: u8 = 10;
    /// Line 1111 (F-line) Emulator.
    pub const LINE_1111: u8 = 11;
    /// Format Error (an MC68010's RTE met a frame it does not know).
    pub const FORMAT_ERROR: u8 = 14;
    /// Base vector for autovectored interrupts (add IPL 1..=7).
    pub const AUTOVECTOR_BASE: u8 = 24;
    /// Base vector for TRAP #0..=#15 (add trap number 0..=15).
    pub const TRAP_BASE: u8 = 32;
}

/// External 24-bit bus connected to the Motorola 68000.
pub trait Bus {
    /// Read a byte from a 24-bit address at CPU cycle `at`.
    fn read_byte(&mut self, addr: u32, at: u64) -> u8;

    /// Fetch a byte from program space (`FC=010/110`, used by PC-relative byte addressing modes)
    /// at CPU cycle `at`. Defaults to [`Bus::read_byte`]; machines with split program/data buses
    /// (such as encrypted program ROMs) may override it.
    fn fetch_byte(&mut self, addr: u32, at: u64) -> u8 {
        self.read_byte(addr, at)
    }

    /// Read a big-endian 16-bit word from an even 24-bit address at CPU cycle `at`.
    fn read_word(&mut self, addr: u32, at: u64) -> u16;

    /// Fetch an instruction/extension word from program space at CPU cycle `at`.
    /// Defaults to [`Bus::read_word`]; machines that distinguish program fetches
    /// from data reads (e.g. `forge-firmware` boundary watching) may override it.
    fn fetch_word(&mut self, addr: u32, at: u64) -> u16 {
        self.read_word(addr, at)
    }

    /// Write a byte to a 24-bit address at CPU cycle `at`.
    fn write_byte(&mut self, addr: u32, val: u8, at: u64);

    /// Write a big-endian 16-bit word to an even 24-bit address at CPU cycle `at`.
    fn write_word(&mut self, addr: u32, val: u16, at: u64);

    /// Read a big-endian 32-bit long from an even 24-bit address (default: two `read_word`s).
    #[inline(always)]
    fn read_long(&mut self, addr: u32, at: u64) -> u32 {
        let hi = self.read_word(addr, at);
        let lo = self.read_word(addr.wrapping_add(2), at);
        (u32::from(hi) << 16) | u32::from(lo)
    }

    /// Fetch a big-endian 32-bit extension long at `PC` (default: two `fetch_word`s).
    #[inline(always)]
    fn fetch_long(&mut self, addr: u32, at: u64) -> u32 {
        let hi = self.fetch_word(addr, at);
        let lo = self.fetch_word(addr.wrapping_add(2), at);
        (u32::from(hi) << 16) | u32::from(lo)
    }

    /// Write a big-endian 32-bit long to an even 24-bit address (default: two `write_word`s).
    #[inline(always)]
    fn write_long(&mut self, addr: u32, val: u32, at: u64) {
        self.write_word(addr, (val >> 16) as u16, at);
        self.write_word(addr.wrapping_add(2), val as u16, at);
    }

    /// As [`Bus::write_long`], for a long that the CPU writes low word first: the result of an
    /// instruction that reads its destination (`ADD.L D0,(A0)`, `CLR.L`, `ADDQ.L`...), and `MOVE.L`
    /// and `MOVEM.L` to `-(An)`. For a device that takes the order of two writes to mean something.
    #[inline(always)]
    fn write_long_low_first(&mut self, addr: u32, val: u32, at: u64) {
        self.write_long(addr, val, at);
    }

    /// Current interrupt priority level driven on IPL2..IPL0 (`0..=7`).
    fn ipl(&mut self, _at: u64) -> u8 {
        0
    }

    /// The level on IPL2..IPL0 as the CPU latched it for instruction boundary `at`: at `sample`,
    /// the start of the instruction's last bus cycle (4 cycles before `at`), or for MULU, MULS,
    /// DIVU and DIVS the end of their last bus cycle, before the long internal work. A level
    /// raised after `sample` is seen one instruction later. The default asks [`Bus::ipl`] at `at`.
    fn ipl_sampled(&mut self, _sample: u64, at: u64) -> u8 {
        self.ipl(at)
    }

    /// Earliest CPU cycle at or after `at` when [`Bus::ipl`] could change
    /// without a bus write. Return `u64::MAX` if no timed interrupt is pending.
    /// Returning a cycle earlier than needed is always safe; never return late.
    fn next_interrupt(&mut self, at: u64) -> u64 {
        at
    }

    /// Acknowledge an interrupt at `level` (`1..=7`). Return `None` for
    /// autovectoring (`vector = 24 + level`), or `Some(vec)` for a vectored IRQ.
    fn acknowledge_interrupt(&mut self, _level: u8, _at: u64) -> Option<u8> {
        None
    }

    /// Called when the supervisor `RESET` instruction asserts `/RESET` to
    /// external peripherals.
    fn reset_peripherals(&mut self, _at: u64) {}

    /// Extra wait-state cycles added to a memory access (0 by default).
    fn wait_cycles(&mut self, _addr: u32, _at: u64) -> u64 {
        0
    }

    /// True if a write to 24-bit `addr` could change [`Bus::ipl`].
    /// Returning `false` lets the CPU keep its cached `next_irq_check` across
    /// plain RAM writes instead of polling [`Bus::ipl`] after every store.
    #[inline(always)]
    fn write_may_affect_ipl(&self, _addr: u32) -> bool {
        true
    }

    /// True if reads from 24-bit `addr` are side-effect-free and cannot change
    /// value without a CPU write or an interrupt/scanline event (plain ROM/RAM).
    /// Returning `true` lets [`Cpu::run_while`] fast-forward provably invariant
    /// read-only wait loops in O(1) while preserving exact cycle counts and state.
    #[inline(always)]
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }

    /// True if writing `val` to 24-bit `addr` is already a no-op with respect to
    /// all observable machine state (e.g. re-kicking an already-reset watchdog
    /// within the same scanline), so an otherwise invariant wait loop remains pure.
    #[inline(always)]
    fn write_byte_is_nop(&self, _addr: u32, _val: u8) -> bool {
        false
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_byte(&mut self, addr: u32, at: u64) -> u8 {
        (**self).read_byte(addr, at)
    }

    #[inline(always)]
    fn fetch_byte(&mut self, addr: u32, at: u64) -> u8 {
        (**self).fetch_byte(addr, at)
    }

    #[inline(always)]
    fn read_word(&mut self, addr: u32, at: u64) -> u16 {
        (**self).read_word(addr, at)
    }

    #[inline(always)]
    fn fetch_word(&mut self, addr: u32, at: u64) -> u16 {
        (**self).fetch_word(addr, at)
    }

    #[inline(always)]
    fn write_byte(&mut self, addr: u32, val: u8, at: u64) {
        (**self).write_byte(addr, val, at)
    }

    #[inline(always)]
    fn write_word(&mut self, addr: u32, val: u16, at: u64) {
        (**self).write_word(addr, val, at)
    }

    #[inline(always)]
    fn read_long(&mut self, addr: u32, at: u64) -> u32 {
        (**self).read_long(addr, at)
    }

    #[inline(always)]
    fn fetch_long(&mut self, addr: u32, at: u64) -> u32 {
        (**self).fetch_long(addr, at)
    }

    #[inline(always)]
    fn write_long(&mut self, addr: u32, val: u32, at: u64) {
        (**self).write_long(addr, val, at)
    }

    #[inline(always)]
    fn write_long_low_first(&mut self, addr: u32, val: u32, at: u64) {
        (**self).write_long_low_first(addr, val, at)
    }

    #[inline(always)]
    fn ipl(&mut self, at: u64) -> u8 {
        (**self).ipl(at)
    }

    #[inline(always)]
    fn ipl_sampled(&mut self, sample: u64, at: u64) -> u8 {
        (**self).ipl_sampled(sample, at)
    }

    #[inline(always)]
    fn next_interrupt(&mut self, at: u64) -> u64 {
        (**self).next_interrupt(at)
    }

    #[inline(always)]
    fn acknowledge_interrupt(&mut self, level: u8, at: u64) -> Option<u8> {
        (**self).acknowledge_interrupt(level, at)
    }

    #[inline(always)]
    fn reset_peripherals(&mut self, at: u64) {
        (**self).reset_peripherals(at)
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
    fn write_byte_is_nop(&self, addr: u32, val: u8) -> bool {
        (**self).write_byte_is_nop(addr, val)
    }
}

/// Operand size for 68000 instructions.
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
            Size::Byte => 1,
            Size::Word => 2,
            Size::Long => 4,
        }
    }

    #[inline(always)]
    pub(crate) const fn mask(self) -> u32 {
        match self {
            Size::Byte => 0x0000_00FF,
            Size::Word => 0x0000_FFFF,
            Size::Long => 0xFFFF_FFFF,
        }
    }

    #[inline(always)]
    pub(crate) const fn sign_bit(self) -> u32 {
        match self {
            Size::Byte => 0x0000_0080,
            Size::Word => 0x0000_8000,
            Size::Long => 0x8000_0000,
        }
    }
}

/// Internal control-flow error raised when an odd word/long access causes an
/// MC68000 Address Error exception.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AddressError {
    pub(crate) addr: u32,
    pub(crate) write: bool,
    pub(crate) program: bool,
    pub(crate) ir: u16,
}

/// Motorola 68000 processor state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cpu {
    /// Data registers `D0..D7`.
    pub d: [u32; 8],
    /// Address registers `A0..A6` (`A7` is selected from `ssp` or `usp`).
    pub a: [u32; 7],
    /// User Stack Pointer (`A7` when `SR_S == 0`).
    pub usp: u32,
    /// Supervisor Stack Pointer (`A7` when `SR_S != 0`).
    pub ssp: u32,
    /// Program Counter.
    pub pc: u32,
    /// Status Register (valid MC68000 bits: `0xA71F`).
    pub sr: u16,
    /// True while halted by the `STOP` instruction, waiting for an interrupt.
    pub stopped: bool,
    /// Previous IPL level seen, for level-7 NMI edge detection.
    pub prev_ipl: u8,
    /// Pending edge-triggered level-7 interrupt latch.
    pub nmi_pending: bool,
    /// Total elapsed 68000 clock cycles since power-on/reset.
    cycles: u64,
    /// Cached cycle before which `Bus::ipl` does not need to be queried.
    next_irq_check: u64,
    /// Current instruction word (used for address-error stack frames).
    current_ir: u16,
    /// Transient flag set by writes, impure reads, or exceptions inside `run_while`.
    loop_dirty: bool,
    /// Where the last instruction latched the interrupt level, when not 4 cycles before its end
    /// ([`Bus::ipl_sampled`]).
    irq_sample: Option<u64>,
    /// Start cycle of `current_ir` when `irq_sample` evaluation via [`latch_point`] is deferred.
    irq_sample_begin: u64,
    /// When `true`, `irq_sample` is lazily computed from `(current_ir, irq_sample_begin, cycles)`
    /// on demand so buses using the default [`Bus::ipl_sampled`] pay zero cost.
    irq_sample_deferred: bool,
    /// An MC68010's differences in time by opcode; `None` on an MC68000.
    times: Option<&'static m68010::Times>,
    /// MC68010: Vector Base Register (0 on an MC68000).
    pub vbr: u32,
    /// MC68010: Source Function Code register.
    pub sfc: u8,
    /// MC68010: Destination Function Code register.
    pub dfc: u8,
    /// MC68010: the address of the `DBcc` that is in loop mode, and the last opcode run.
    loop_at: u32,
    last_op: u16,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// Create a powered-on MC68000 in supervisor mode (`SR = 0x2700`).
    /// Call [`Cpu::reset`] once the bus is ready to load SSP and PC from vectors 0 and 1.
    pub const fn new() -> Self {
        Self {
            d: [0; 8],
            a: [0; 7],
            usp: 0,
            ssp: 0,
            pc: 0,
            sr: SR_S | SR_IPM_MASK,
            stopped: false,
            prev_ipl: 0,
            nmi_pending: false,
            cycles: 0,
            next_irq_check: 0,
            current_ir: 0,
            loop_dirty: true,
            irq_sample: None,
            irq_sample_begin: 0,
            irq_sample_deferred: false,
            times: None,
            vbr: 0,
            sfc: 0,
            dfc: 0,
            loop_at: m68010::NO_LOOP,
            last_op: 0,
        }
    }

    /// Perform a hardware reset: enter supervisor mode with IPL mask 7, load
    /// `SSP` from `$000000` and `PC` from `$000004` (MC68000 User's Manual 6.3.9.1).
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn reset_body<B: Bus>(&mut self, bus: &mut B) {
        self.sr = SR_S | SR_IPM_MASK;
        self.stopped = false;
        self.prev_ipl = 0;
        self.nmi_pending = false;
        self.irq_sample = None;
        self.irq_sample_deferred = false;
        self.next_irq_check = self.cycles;
        self.vbr = 0;
        self.sfc = 0;
        self.dfc = 0;
        self.loop_at = m68010::NO_LOOP;
        self.ssp = self.bus_fetch_long_raw(bus, 0x000000);
        self.pc = self.bus_fetch_long_raw(bus, 0x000004);
        self.cycles = self.cycles.wrapping_add(132);
    }

    /// Total elapsed 68000 clock cycles.
    #[inline(always)]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Set elapsed cycles (primarily for testing).
    #[inline(always)]
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// Force an interrupt re-check on the next step (e.g. after external state change).
    #[inline(always)]
    pub fn invalidate_irq_cache(&mut self) {
        self.next_irq_check = self.cycles;
    }

    /// Read address register `0..=7` (`7` returns `SSP` in supervisor mode, `USP` in user mode).
    #[inline(always)]
    pub const fn a(&self, reg: usize) -> u32 {
        if reg < 7 {
            self.a[reg]
        } else if self.sr & SR_S != 0 {
            self.ssp
        } else {
            self.usp
        }
    }

    /// Write address register `0..=7` (`7` writes `SSP` in supervisor mode, `USP` in user mode).
    #[inline(always)]
    pub fn set_a(&mut self, reg: usize, val: u32) {
        if reg < 7 {
            self.a[reg] = val;
        } else if self.sr & SR_S != 0 {
            self.ssp = val;
        } else {
            self.usp = val;
        }
    }

    /// Read the active stack pointer (`A7`).
    #[inline(always)]
    pub const fn sp(&self) -> u32 {
        if self.sr & SR_S != 0 { self.ssp } else { self.usp }
    }

    /// Write the active stack pointer (`A7`).
    #[inline(always)]
    pub fn set_sp(&mut self, val: u32) {
        if self.sr & SR_S != 0 {
            self.ssp = val;
        } else {
            self.usp = val;
        }
    }

    /// True if the processor is in supervisor mode (`SR_S == 1`).
    #[inline(always)]
    pub const fn is_supervisor(&self) -> bool {
        self.sr & SR_S != 0
    }

    /// Current interrupt priority mask (`0..=7`).
    #[inline(always)]
    pub const fn ipl_mask(&self) -> u8 {
        ((self.sr & SR_IPM_MASK) >> 8) as u8
    }

    /// Set Status Register, masking unimplemented bits.
    #[inline(always)]
    pub fn set_sr(&mut self, val: u16) {
        self.sr = val & SR_VALID_MASK;
        // Changing the interrupt mask can expose an already-asserted IRQ.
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
            self.run_body(&mut bus, until)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.run_while(bus, until, |_| true);
    }

    /// Execute instructions until `self.cycles() >= until` or `keep_running(self)` returns false.
    #[inline]
    pub fn run_while<B: Bus, F: Fn(&Self) -> bool>(
        &mut self,
        bus: &mut B,
        until: u64,
        keep_running: F,
    ) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_while_body::<_, F>(&mut bus, until, keep_running)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_while_body::<_, F>(bus, until, keep_running)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn run_while_body<B: Bus, F: Fn(&Self) -> bool>(
        &mut self,
        bus: &mut B,
        until: u64,
        keep_running: F,
    ) {
        let mut watch_pc: u32 = u32::MAX;
        let mut snap_cycles: u64 = 0;
        let mut snap_d = [0u32; 8];
        let mut snap_a = [0u32; 7];
        let mut snap_sr: u16 = 0;
        let mut snap_ssp: u32 = 0;
        let mut snap_usp: u32 = 0;
        self.loop_dirty = true;

        while self.cycles < until && keep_running(self) {
            if self.cycles >= self.next_irq_check && self.check_interrupt(bus) {
                watch_pc = u32::MAX;
                self.loop_dirty = true;
                continue;
            }
            if self.stopped {
                self.irq_sample = None;
                self.irq_sample_deferred = false;
                let limit = until.min(self.next_irq_check);
                if limit > self.cycles {
                    let steps = (limit - self.cycles).div_ceil(4);
                    self.cycles = self.cycles.wrapping_add(steps * 4);
                } else {
                    self.cycles = self.cycles.wrapping_add(4);
                }
                continue;
            }
            let trace_before = (self.sr & SR_T) != 0;
            let prev_pc = self.pc;
            if prev_pc & 1 != 0 {
                self.take_address_error(
                    bus,
                    AddressError {
                        addr: prev_pc,
                        write: false,
                        program: true,
                        ir: self.current_ir,
                    },
                );
                watch_pc = u32::MAX;
                continue;
            }
            let a = prev_pc & 0x00FF_FFFE;
            if !bus.read_is_pure(a) {
                self.loop_dirty = true;
            }
            let wait = bus.wait_cycles(a, self.cycles);
            if wait != 0 {
                self.cycles = self.cycles.wrapping_add(wait);
            }
            let op = bus.fetch_word(a, self.cycles);
            self.current_ir = op;
            self.irq_sample = None;
            self.irq_sample_deferred = false;
            self.pc = prev_pc.wrapping_add(2);
            let begin = self.cycles;
            let took_exception = match self.execute_opcode(bus, op) {
                Ok(exc) => exc,
                Err(err) => {
                    self.take_address_error(bus, err);
                    true
                }
            };
            if !took_exception && let Some(times) = self.times {
                self.after_68010(times, op, prev_pc, begin);
            }
            if !took_exception && self.irq_sample.is_none() {
                self.irq_sample_begin = begin;
                self.irq_sample_deferred = true;
            }
            if trace_before && !took_exception {
                if self.irq_sample_deferred {
                    self.irq_sample = latch_point(op, begin, self.cycles);
                    self.irq_sample_deferred = false;
                }
                self.take_exception(bus, vector::TRACE, 34);
                watch_pc = u32::MAX;
                continue;
            }
            if self.pc <= prev_pc {
                if !took_exception
                    && !trace_before
                    && !self.stopped
                    && prev_pc - self.pc <= 64
                    && (self.pc & 1) == 0
                {
                    if self.pc == watch_pc
                        && !self.loop_dirty
                        && self.d == snap_d
                        && self.a == snap_a
                        && self.sr == snap_sr
                        && self.ssp == snap_ssp
                        && self.usp == snap_usp
                    {
                        let loop_cycles = self.cycles.saturating_sub(snap_cycles);
                        let limit = until.min(self.next_irq_check);
                        if loop_cycles > 0 && self.cycles < limit {
                            let skips = (limit - self.cycles) / loop_cycles;
                            if skips > 0 {
                                self.cycles = self.cycles.wrapping_add(skips * loop_cycles);
                                self.irq_sample = None;
                                self.irq_sample_deferred = false;
                            }
                        }
                        watch_pc = u32::MAX;
                    } else {
                        watch_pc = self.pc;
                        snap_cycles = self.cycles;
                        snap_d = self.d;
                        snap_a = self.a;
                        snap_sr = self.sr;
                        snap_ssp = self.ssp;
                        snap_usp = self.usp;
                        self.loop_dirty = false;
                    }
                } else {
                    watch_pc = u32::MAX;
                }
            }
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

        if self.cycles >= self.next_irq_check && self.check_interrupt(bus) {
            return self.cycles - start;
        }

        if self.stopped {
            self.irq_sample = None;
            self.irq_sample_deferred = false;
            self.cycles = self.cycles.wrapping_add(4);
            return self.cycles - start;
        }

        let trace_before = (self.sr & SR_T) != 0;

        // Fetch opcode word at PC (odd PC raises Address Error).
        if self.pc & 1 != 0 {
            self.take_address_error(
                bus,
                AddressError { addr: self.pc, write: false, program: true, ir: self.current_ir },
            );
            return self.cycles - start;
        }

        let a = self.pc & 0x00FF_FFFE;
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        let op = bus.fetch_word(a, self.cycles);
        self.current_ir = op;
        self.irq_sample = None;
        self.irq_sample_deferred = false;
        let op_pc = self.pc;
        self.pc = self.pc.wrapping_add(2);

        let begin = self.cycles;
        let took_exception = match self.execute_opcode(bus, op) {
            Ok(exc) => exc,
            Err(err) => {
                self.take_address_error(bus, err);
                true
            }
        };
        if !took_exception && let Some(times) = self.times {
            self.after_68010(times, op, op_pc, begin);
        }
        if !took_exception && self.irq_sample.is_none() {
            self.irq_sample_begin = begin;
            self.irq_sample_deferred = true;
        }

        // MC68000 User's Manual 6.3.9.5: if Trace was set at instruction start
        // and the instruction did not take a higher-priority exception, trap to vector 9.
        if trace_before && !took_exception {
            if self.irq_sample_deferred {
                self.irq_sample = latch_point(op, begin, self.cycles);
                self.irq_sample_deferred = false;
            }
            self.take_exception(bus, vector::TRACE, 34);
        }

        self.cycles - start
    }

    #[inline(always)]
    fn compute_irq_sample(&self) -> u64 {
        let sample = if self.irq_sample_deferred {
            latch_point(self.current_ir, self.irq_sample_begin, self.cycles)
        } else {
            self.irq_sample
        };
        sample.unwrap_or(self.cycles.saturating_sub(4))
    }

    /// Sample `Bus::ipl` and take an interrupt if unmasked (or NMI edge).
    #[inline(always)]
    fn check_interrupt<B: Bus>(&mut self, bus: &mut B) -> bool {
        let level = bus.ipl_sampled(self.compute_irq_sample(), self.cycles) & 7;
        if level == 0 && !self.nmi_pending {
            self.prev_ipl = 0;
            self.next_irq_check = bus.next_interrupt(self.cycles);
            return false;
        }
        self.check_interrupt_slow(bus, level)
    }

    #[cold]
    fn check_interrupt_slow<B: Bus>(&mut self, bus: &mut B, level: u8) -> bool {
        self.irq_sample = None;
        self.irq_sample_deferred = false;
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
            let ack = bus.acknowledge_interrupt(lvl, self.cycles);
            let vec = ack.unwrap_or(vector::AUTOVECTOR_BASE + lvl);
            self.sr = (self.sr & !(SR_T | SR_IPM_MASK)) | SR_S | (u16::from(lvl) << 8);
            let mut cycles = 44;
            if self.is_68010() {
                self.push_format(bus, vec);
                cycles = 46;
            }
            self.push_long_raw(bus, self.pc);
            self.push_word_raw(bus, old_sr);
            self.enter(bus, vec);
            // An autovector is fetched through /VPA, a 6800 cycle that waits for E.
            let wait = if ack.is_none() { vpa_wait(self.cycles + 10) } else { 0 };
            self.cycles = self.cycles.wrapping_add(cycles + wait);
            self.next_irq_check = self.cycles;
            return true;
        }

        self.next_irq_check = bus.next_interrupt(self.cycles);
        false
    }

    /// Take a standard group 1/2 exception (vector number, cycles from Table 8-14).
    pub(crate) fn take_exception<B: Bus>(&mut self, bus: &mut B, vec: u8, mut cycles: u64) {
        let old_sr = self.sr;
        self.stopped = false;
        self.sr = (self.sr & !SR_T) | SR_S;
        if self.is_68010() {
            self.push_format(bus, vec);
            // The format word's write; TRAPV takes 2 clocks more.
            cycles += if vec == vector::TRAPV { 6 } else { 4 };
        }
        self.push_long_raw(bus, self.pc);
        self.push_word_raw(bus, old_sr);
        self.enter(bus, vec);
        self.cycles = self.cycles.wrapping_add(cycles);
        self.next_irq_check = self.cycles;
    }

    /// Goes on at exception vector `vec`.
    #[inline(always)]
    fn enter<B: Bus>(&mut self, bus: &mut B, vec: u8) {
        self.pc = self.bus_read_long_raw(bus, self.vbr.wrapping_add(u32::from(vec) * 4));
    }

    /// Take a group 0 Address Error exception (7-word stack frame, 50 cycles).
    fn take_address_error<B: Bus>(&mut self, bus: &mut B, err: AddressError) {
        if self.is_68010() {
            self.address_error_68010(bus, err);
            return;
        }
        let old_sr = self.sr;
        let fc: u16 =
            if old_sr & SR_S != 0 { 0x04 } else { 0x00 } | if err.program { 0x02 } else { 0x01 };
        let status_word = (if err.write { 0x0000 } else { 0x0010 }) | fc;
        self.stopped = false;
        self.sr = (self.sr & !SR_T) | SR_S;
        self.push_long_raw(bus, self.pc);
        self.push_word_raw(bus, old_sr);
        self.push_word_raw(bus, err.ir);
        self.push_long_raw(bus, err.addr);
        self.push_word_raw(bus, status_word);
        self.pc = self.bus_read_long_raw(bus, u32::from(vector::ADDRESS_ERROR) * 4);
        self.cycles = self.cycles.wrapping_add(50);
        self.next_irq_check = self.cycles;
    }

    /// Read a byte on the 24-bit bus.
    #[inline(always)]
    pub(crate) fn read_byte<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        let a = addr & 0x00FF_FFFF;
        if !bus.read_is_pure(a) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.read_byte(a, self.cycles)
    }

    /// Read a big-endian word on the 24-bit bus without alignment check.
    #[inline(always)]
    pub(crate) fn bus_read_word_raw<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let a = addr & 0x00FF_FFFF;
        if !bus.read_is_pure(a) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.read_word(a, self.cycles)
    }

    /// Read a big-endian long on the 24-bit bus without alignment check.
    #[inline(always)]
    pub(crate) fn bus_read_long_raw<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let a = addr & 0x00FF_FFFF;
        let a2 = addr.wrapping_add(2) & 0x00FF_FFFF;
        if !bus.read_is_pure(a) || !bus.read_is_pure(a2) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles) + bus.wait_cycles(a2, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.read_long(a, self.cycles)
    }

    /// Read a big-endian word, raising Address Error on odd addresses.
    #[inline(always)]
    pub(crate) fn read_word<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
    ) -> Result<u16, AddressError> {
        if addr & 1 != 0 {
            return Err(AddressError { addr, write: false, program: false, ir: self.current_ir });
        }
        Ok(self.bus_read_word_raw(bus, addr))
    }

    /// Read a big-endian long, raising Address Error on odd addresses.
    #[inline(always)]
    pub(crate) fn read_long<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
    ) -> Result<u32, AddressError> {
        if addr & 1 != 0 {
            return Err(AddressError { addr, write: false, program: false, ir: self.current_ir });
        }
        Ok(self.bus_read_long_raw(bus, addr))
    }

    /// Read a byte from program space (`FC=010/110`, e.g. PC-relative byte operands).
    #[inline(always)]
    pub(crate) fn read_program_byte<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u8 {
        let a = addr & 0x00FF_FFFF;
        if !bus.read_is_pure(a) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_byte(a, self.cycles)
    }

    /// Read a big-endian word from program space without alignment check.
    #[inline(always)]
    pub(crate) fn bus_fetch_word_raw<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let a = addr & 0x00FF_FFFF;
        if !bus.read_is_pure(a) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_word(a, self.cycles)
    }

    /// Read a big-endian long from program space without alignment check (used for Reset SSP/PC).
    #[inline(always)]
    pub(crate) fn bus_fetch_long_raw<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let a = addr & 0x00FF_FFFF;
        let a2 = addr.wrapping_add(2) & 0x00FF_FFFF;
        if !bus.read_is_pure(a) || !bus.read_is_pure(a2) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles) + bus.wait_cycles(a2, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.fetch_long(a, self.cycles)
    }

    /// Read a big-endian word from program space (`FC=010/110`), raising Address Error on odd addresses.
    #[inline(always)]
    pub(crate) fn read_program_word<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
    ) -> Result<u16, AddressError> {
        if addr & 1 != 0 {
            return Err(AddressError { addr, write: false, program: true, ir: self.current_ir });
        }
        Ok(self.bus_fetch_word_raw(bus, addr))
    }

    /// Read a big-endian long from program space (`FC=010/110`), raising Address Error on odd addresses.
    #[inline(always)]
    pub(crate) fn read_program_long<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
    ) -> Result<u32, AddressError> {
        if addr & 1 != 0 {
            return Err(AddressError { addr, write: false, program: true, ir: self.current_ir });
        }
        Ok(self.bus_fetch_long_raw(bus, addr))
    }

    /// Write a byte on the 24-bit bus.
    #[inline(always)]
    pub(crate) fn write_byte<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        let a = addr & 0x00FF_FFFF;
        if !bus.write_byte_is_nop(a, val) {
            self.loop_dirty = true;
        }
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.write_byte(a, val, self.cycles);
        if bus.write_may_affect_ipl(a) {
            self.next_irq_check = self.cycles;
        }
    }

    /// Write a big-endian word on the 24-bit bus without alignment check.
    #[inline(always)]
    pub(crate) fn bus_write_word_raw<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        self.loop_dirty = true;
        let a = addr & 0x00FF_FFFF;
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        bus.write_word(a, val, self.cycles);
        if bus.write_may_affect_ipl(a) {
            self.next_irq_check = self.cycles;
        }
    }

    /// Write a big-endian word, raising Address Error on odd addresses.
    #[inline(always)]
    pub(crate) fn write_word<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        val: u16,
    ) -> Result<(), AddressError> {
        if addr & 1 != 0 {
            return Err(AddressError { addr, write: true, program: false, ir: self.current_ir });
        }
        self.bus_write_word_raw(bus, addr, val);
        Ok(())
    }

    /// Write a big-endian long, raising Address Error on odd addresses.
    #[inline(always)]
    pub(crate) fn write_long<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        val: u32,
    ) -> Result<(), AddressError> {
        self.write_long_ordered::<B, false>(bus, addr, val)
    }

    /// Write a big-endian long low word first ([`Bus::write_long_low_first`]).
    #[inline(always)]
    pub(crate) fn write_long_low_first<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        val: u32,
    ) -> Result<(), AddressError> {
        self.write_long_ordered::<B, true>(bus, addr, val)
    }

    #[inline(always)]
    fn write_long_ordered<B: Bus, const LOW_FIRST: bool>(
        &mut self,
        bus: &mut B,
        addr: u32,
        val: u32,
    ) -> Result<(), AddressError> {
        if addr & 1 != 0 {
            return Err(AddressError { addr, write: true, program: false, ir: self.current_ir });
        }
        self.loop_dirty = true;
        let a = addr & 0x00FF_FFFF;
        let a2 = addr.wrapping_add(2) & 0x00FF_FFFF;
        let wait = bus.wait_cycles(a, self.cycles) + bus.wait_cycles(a2, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        if LOW_FIRST {
            bus.write_long_low_first(a, val, self.cycles);
        } else {
            bus.write_long(a, val, self.cycles);
        }
        if bus.write_may_affect_ipl(a) || bus.write_may_affect_ipl(a2) {
            self.next_irq_check = self.cycles;
        }
        Ok(())
    }

    /// Fetch the next 16-bit extension word at `PC` and advance `PC` by 2.
    #[inline(always)]
    pub(crate) fn fetch_word<B: Bus>(&mut self, bus: &mut B) -> Result<u16, AddressError> {
        if self.pc & 1 != 0 {
            return Err(AddressError {
                addr: self.pc,
                write: false,
                program: true,
                ir: self.current_ir,
            });
        }
        let a = self.pc & 0x00FF_FFFE;
        if !bus.read_is_pure(a) {
            self.loop_dirty = true;
        }
        let w = bus.fetch_word(a, self.cycles);
        // Extension-word fetch cycles are already included in each instruction's
        // MC68000 Table 8-1..8-14 base/EA timing; only external bus wait states
        // are added here.
        let wait = bus.wait_cycles(a, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        self.pc = self.pc.wrapping_add(2);
        Ok(w)
    }

    /// Fetch a 32-bit extension long at `PC` and advance `PC` by 4.
    #[inline(always)]
    pub(crate) fn fetch_long<B: Bus>(&mut self, bus: &mut B) -> Result<u32, AddressError> {
        if self.pc & 1 != 0 {
            return Err(AddressError {
                addr: self.pc,
                write: false,
                program: true,
                ir: self.current_ir,
            });
        }
        let a = self.pc & 0x00FF_FFFE;
        let a2 = self.pc.wrapping_add(2) & 0x00FF_FFFE;
        if !bus.read_is_pure(a) || !bus.read_is_pure(a2) {
            self.loop_dirty = true;
        }
        let v = bus.fetch_long(a, self.cycles);
        let wait = bus.wait_cycles(a, self.cycles) + bus.wait_cycles(a2, self.cycles);
        if wait != 0 {
            self.cycles = self.cycles.wrapping_add(wait);
        }
        self.pc = self.pc.wrapping_add(4);
        Ok(v)
    }

    /// Push a 32-bit long onto the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn push_long<B: Bus>(&mut self, bus: &mut B, val: u32) -> Result<(), AddressError> {
        let sp = self.sp().wrapping_sub(4);
        self.set_sp(sp);
        self.write_long(bus, sp, val)
    }

    /// Push a 16-bit word onto SSP during exception processing (even-masked).
    #[inline(always)]
    fn push_word_raw<B: Bus>(&mut self, bus: &mut B, val: u16) {
        self.ssp = self.ssp.wrapping_sub(2);
        self.bus_write_word_raw(bus, self.ssp & !1, val);
    }

    /// Push a 32-bit long onto SSP during exception processing (even-masked).
    #[inline(always)]
    fn push_long_raw<B: Bus>(&mut self, bus: &mut B, val: u32) {
        self.ssp = self.ssp.wrapping_sub(4);
        let addr = self.ssp & !1;
        self.bus_write_word_raw(bus, addr, (val >> 16) as u16);
        self.bus_write_word_raw(bus, addr.wrapping_add(2), val as u16);
    }

    /// Pop a 16-bit word from the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn pop_word<B: Bus>(&mut self, bus: &mut B) -> Result<u16, AddressError> {
        let sp = self.sp();
        let val = self.read_word(bus, sp)?;
        self.set_sp(sp.wrapping_add(2));
        Ok(val)
    }

    /// Pop a 32-bit long from the active stack (`A7`).
    #[inline(always)]
    pub(crate) fn pop_long<B: Bus>(&mut self, bus: &mut B) -> Result<u32, AddressError> {
        let sp = self.sp();
        let val = self.read_long(bus, sp)?;
        self.set_sp(sp.wrapping_add(4));
        Ok(val)
    }

    /// Add `n` clock cycles to the cycle counter.
    #[inline(always)]
    pub(crate) fn add_cycles(&mut self, n: u64) {
        self.cycles = self.cycles.wrapping_add(n);
    }
}

/// Cycles a bus cycle with `/VPA` starting at cycle `at` (counted from power on) waits for E, the
/// 6800 clock (a tenth of the CPU's, 6 cycles low and 4 high): it runs on to the next E period's
/// start when `at` is in the first 7 cycles of one and to the one after otherwise, then 1 more.
/// The interrupt acknowledge starts 10 cycles into the exception. Counted as MAME's m68000 does
/// (`vpa_sync`, BSD-3-Clause, Olivier Galibert).
#[must_use]
pub const fn vpa_wait(at: u64) -> u64 {
    let m = at % 10;
    (if m < 7 { 10 } else { 20 }) - m + 1
}

/// Where instruction `op`, run from cycle `begin` to `end`, latched the interrupt level, when
/// that is not the end of its last bus cycle but one (4 cycles before `end`); see
/// [`Bus::ipl_sampled`]. Some instructions make their last prefetch before internal cycles, so
/// the latch follows it: register shifts and rotates and bit changes on a data register
/// (after their opcode and extension words), `Scc Dn` when it sets, and 2 cycles before the end
/// for long operations with a memory operand into a register, `CMP.L`, `CMPA`, `CMPI.L #,Dn`,
/// `CLR`, `NEG`, `NEGX`, `NOT` `.L Dn`, `EXG`, `MOVE SR,Dn`, `NBCD Dn` and `ABCD`/`SBCD Dn`.
/// `MOVE`s to (xxx).W, to (xxx).L from a register, and to (d16,An) or (d8,An,Xn) from
/// memory, and `PEA` (xxx), latch before a write, 8 cycles before the end. A short branch that is
/// not taken latches as it begins, and `TRAP` 6 cycles before its end. `MULx` and `DIVx` set
/// their own. Measured from MAME 0.289's m68000 microcode (BSD-3-Clause, Olivier Galibert).
#[inline]
#[must_use]
pub(crate) fn latch_point(op: u16, begin: u64, end: u64) -> Option<u64> {
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    // A memory source: any mode but Dn, An and #imm.
    let memory = mode >= 2 && !(mode == 7 && reg == 4);
    let from_end = |k: u64| Some(end.saturating_sub(k));
    match op >> 12 {
        0xE if op & 0x00C0 != 0x00C0 => Some(begin + 4),
        0x0 if mode == 0 && matches!(op & 0x01C0, 0x0140 | 0x0180 | 0x01C0) && op & 0x0100 != 0 => {
            Some(begin + 4)
        }
        0x0 if mode == 0 && matches!(op & 0xFFC0, 0x0840 | 0x0880 | 0x08C0) => Some(begin + 8),
        0x0 if op & 0xFFF8 == 0x0C80 => from_end(2),
        0x5 if op & 0x00F8 == 0x00C0 && end - begin == 6 => from_end(2),
        0x4 if matches!(op & 0xFFF8, 0x4080 | 0x4280 | 0x4480 | 0x4680 | 0x40C0 | 0x4800) => {
            from_end(2)
        }
        0x4 if op & 0xFFC0 == 0x4840 && mode == 7 && reg <= 1 => from_end(8),
        0x8 | 0x9 | 0xC | 0xD => {
            let opmode = (op >> 6) & 7;
            let long_into_reg = opmode == 2 || (matches!(op >> 12, 0x9 | 0xD) && opmode == 7);
            let bcd_or_exg = (op & 0xF1F8 == 0xC100 || op & 0xF1F8 == 0x8100)
                || matches!(op & 0xF1F8, 0xC140 | 0xC148 | 0xC188);
            if (long_into_reg && memory) || bcd_or_exg { from_end(2) } else { None }
        }
        0x6 if end - begin == 8 => from_end(8),
        0xB if matches!((op >> 6) & 7, 2 | 3 | 7) => from_end(2),
        0x1..=0x3 => {
            let dmode = (op >> 6) & 7;
            let dreg = (op >> 9) & 7;
            let abs_w = dmode == 7 && dreg == 0;
            let abs_l = dmode == 7 && dreg == 1;
            if abs_w || (abs_l && mode < 2) || (matches!(dmode, 5 | 6) && memory) {
                from_end(8)
            } else {
                None
            }
        }
        _ => None,
    }
}
