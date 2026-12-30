//! Hitachi SH-4 (SH7091 / SH7750) 32-bit RISC CPU core with FPU, MMU, store
//! queues, operand cache RAM, decoded block cache, and on-chip peripherals.
//!
//! Written from scratch from Hitachi's public *SH-4 CPU Core Architecture*
//! programming manual and *SH7750 Series Hardware Manual* so it can be shared
//! across Sega Dreamcast (`dcemu`) and future NAOMI / Atomiswave cores.
#![forbid(unsafe_code)]

pub mod cache;
pub mod code;
pub mod exc;
pub mod exec;
pub mod fpu;
pub mod mmu;
pub mod onchip;
pub mod spin;
mod state;

#[cfg(test)]
mod tests;

pub use cache::{CacheState, OCRAM_LEN, StoreQueues};
pub use mmu::{ITLB_ENTRIES, ItlbEntry, MmuState, UTLB_ENTRIES, UtlbEntry};
pub use onchip::{DmacChannel, OnChip, ScifState, TmuChannel};

use code::{Code, block_mode};
use spin::Spin;

/// Status register (`SR`) bit definitions (Hitachi SH-4 Programming Manual,
/// section 2.2).
pub mod sr {
    /// Condition / carry flag.
    pub const T: u32 = 1 << 0;
    /// `MAC` saturation flag.
    pub const S: u32 = 1 << 1;
    /// Interrupt mask level (`I3..I0`, bits 7:4).
    pub const IMASK: u32 = 0xF << 4;
    /// Divide step state `Q`.
    pub const Q: u32 = 1 << 8;
    /// Divide step state `M`.
    pub const M: u32 = 1 << 9;
    /// FPU disable bit (1 = FPU instructions raise FPU disabled exception).
    pub const FD: u32 = 1 << 15;
    /// Exception/interrupt block bit.
    pub const BL: u32 = 1 << 28;
    /// General register bank selector (privileged mode only).
    pub const RB: u32 = 1 << 29;
    /// Privileged mode (1 = privileged, 0 = user).
    pub const MD: u32 = 1 << 30;
    /// Mask of writable architectural bits in `SR`.
    pub const VALID: u32 = MD | RB | BL | FD | M | Q | IMASK | S | T;
    /// Reset value of `SR` (`MD=1, RB=1, BL=1, IMASK=15`).
    pub const RESET_VALUE: u32 = MD | RB | BL | IMASK;
}

/// FPU status and control register (`FPSCR`) bit definitions (Hitachi SH-4
/// Programming Manual, section 2.4).
pub mod fpscr {
    /// Rounding mode (`00` = round to nearest, `01` = round to zero).
    pub const RM_MASK: u32 = 0b11;
    /// IEEE 754 exception flag bits (`I, U, O, Z, V`).
    pub const FLAG_MASK: u32 = 0x1F << 2;
    /// IEEE 754 exception enable bits (`I, U, O, Z, V`).
    pub const ENABLE_MASK: u32 = 0x1F << 7;
    /// IEEE 754 exception cause bits (`I, U, O, Z, V, E`).
    pub const CAUSE_MASK: u32 = 0x3F << 12;
    /// Denormalization mode (1 = treat denormals as zero).
    pub const DN: u32 = 1 << 18;
    /// Precision mode (0 = single precision, 1 = double precision).
    pub const PR: u32 = 1 << 19;
    /// Transfer size mode (0 = 32-bit `FMOV`, 1 = 64-bit pair `FMOV`).
    pub const SZ: u32 = 1 << 20;
    /// Floating-point register bank select (swaps `FR` and `XF`).
    pub const FR: u32 = 1 << 21;
    /// Mask of architectural bits in `FPSCR`.
    pub const VALID: u32 = FR | SZ | PR | DN | CAUSE_MASK | ENABLE_MASK | FLAG_MASK | RM_MASK;
    /// Power-on reset value of `FPSCR` (`DN=1, RM=01` = `0x0004_0001`).
    pub const RESET_VALUE: u32 = DN | 1;
}

/// CPU execution mode selector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExecMode {
    /// Reference SH-4 interpreter with decoded block cache.
    #[default]
    Interpreter,
    /// Dynamic recompiler backed by `forge-jit-memory`.
    Jit,
}

/// Board and memory interface attached to an [`Sh4`] processor.
///
/// Physical addresses passed to bus methods are 29-bit (`addr & 0x1FFF_FFFF`);
/// on-chip peripheral registers (`0xFF00_0000..=0xFFFF_FFFF` / Area 7
/// `0x1F00_0000..=0x1FFF_FFFF`), store queues (`0xE000_0000..=0xE3FF_FFFF`),
/// cache/TLB arrays (`0xF000_0000..=0xF7FF_FFFF`), and Operand Cache RAM
/// (`0x7C00_0000..=0x7FFF_FFFF` when `CCR.ORA == 1`) are handled inside [`Sh4`]
/// before calling out to the bus.
pub trait Bus {
    /// Reads 1 byte from physical address `addr` at CPU cycle `at`.
    fn read_u8(&mut self, addr: u32, at: u64) -> u8;

    /// Reads 2 little-endian bytes from physical address `addr` at CPU cycle `at`.
    fn read_u16(&mut self, addr: u32, at: u64) -> u16;

    /// Reads 4 little-endian bytes from physical address `addr` at CPU cycle `at`.
    fn read_u32(&mut self, addr: u32, at: u64) -> u32;

    /// Reads 8 little-endian bytes from physical address `addr` at CPU cycle `at`.
    fn read_u64(&mut self, addr: u32, at: u64) -> u64 {
        let lo = u64::from(self.read_u32(addr, at));
        let hi = u64::from(self.read_u32(addr.wrapping_add(4), at));
        lo | (hi << 32)
    }

    /// Writes 1 byte to physical address `addr` at CPU cycle `at`.
    fn write_u8(&mut self, addr: u32, val: u8, at: u64);

    /// Writes 2 little-endian bytes to physical address `addr` at CPU cycle `at`.
    fn write_u16(&mut self, addr: u32, val: u16, at: u64);

    /// Writes 4 little-endian bytes to physical address `addr` at CPU cycle `at`.
    fn write_u32(&mut self, addr: u32, val: u32, at: u64);

    /// Writes 8 little-endian bytes to physical address `addr` at CPU cycle `at`.
    fn write_u64(&mut self, addr: u32, val: u64, at: u64) {
        self.write_u32(addr, val as u32, at);
        self.write_u32(addr.wrapping_add(4), (val >> 32) as u32, at);
    }

    /// Optional physical base address of main RAM for direct slice fast-path.
    ///
    /// Leave at the default (`0` with empty [`Bus::ram`]) to route every access
    /// through `read_u*` / `write_u*`.
    fn ram_base(&self) -> u32 {
        0
    }

    /// Optional read-only slice of main RAM (little-endian) starting at [`Bus::ram_base`].
    fn ram(&self) -> &[u8] {
        &[]
    }

    /// Optional mutable slice of main RAM (little-endian) starting at [`Bus::ram_base`].
    fn ram_mut(&mut self) -> &mut [u8] {
        &mut []
    }

    /// Physical address span mapped to [`Bus::ram`] starting at [`Bus::ram_base`].
    ///
    /// Defaults to `self.ram().len()`. Boards with power-of-two mirrored RAM areas
    /// (such as Dreamcast's 64 MiB Area 3 mirroring 16 MiB SDRAM 4x) may return the
    /// full mirror span so aliased RAM accesses stay on the inline fast path.
    #[inline]
    fn ram_area_size(&self) -> u32 {
        self.ram().len() as u32
    }

    /// Delivers a 32-byte Store Queue burst flushed by `PREF @Rn` to resolved
    /// physical address `addr` (bits 28:26 come from `QACR0`/`QACR1`, or UTLB
    /// when `MMUCR.AT == 1`).
    ///
    /// The default writes 8 consecutive `u32` words; boards with a PowerVR2 TA
    /// or burst DMA target override this for zero-overhead 32-byte submission.
    fn store_queue_burst(&mut self, addr: u32, data: &[u8; 32], at: u64) {
        for (idx, chunk) in data.as_chunks::<4>().0.iter().enumerate() {
            let word = u32::from_le_bytes(*chunk);
            self.write_u32(addr.wrapping_add((idx as u32) * 4), word, at);
        }
    }

    /// External `IRL[3:0]` encoded interrupt level (`0..=15`, where `15` means
    /// no external interrupt is asserted; levels `0..=14` encode priority
    /// `15 - irl` with `INTEVT = 0x200 + (irl << 5)`).
    fn irl_level(&self) -> u8 {
        15
    }

    /// Cycle-aware external `IRL[3:0]` query at CPU cycle `at`. Defaults to
    /// [`Bus::irl_level`].
    fn irl_level_at(&self, _at: u64) -> u8 {
        self.irl_level()
    }

    /// Next scheduled board-side interrupt/event cycle (`u64::MAX` when none is
    /// pending). Clamps interpreter and JIT run slices so deferred DMA IRQs
    /// fire on their target cycle even while the CPU runs in Main RAM.
    fn next_event_cycle(&self) -> u64 {
        u64::MAX
    }

    /// Optional cycle up to which polling reads to `addr` return unchanged data
    /// (enables exact spin-loop skipping). Returning `0` or `<= at` disables skip.
    fn stable_until(&self, _addr: u32, _at: u64) -> u64 {
        0
    }

    /// Whether [`Bus::on_pc_hook`] may intercept PCs. Returning `false` lets
    /// the fast block loop skip the hook check on block entry.
    fn has_pc_hooks(&self) -> bool {
        true
    }

    /// Fast inline predicate indicating whether [`Bus::on_pc_hook`] may intercept `pc`.
    /// Defaults to [`Bus::has_pc_hooks`]; boards with fixed BIOS hook ranges can filter
    /// out normal guest code PCs without entering `on_pc_hook`.
    #[inline]
    fn pc_may_hook(&self, _pc: u32) -> bool {
        self.has_pc_hooks()
    }

    /// Optional HLE hook invoked before fetching an instruction at virtual `pc`.
    /// Return `true` if the board handled the call (and updated `cpu` registers
    /// and `pc`, e.g., for built-in BIOS syscall vectors).
    fn on_pc_hook(&mut self, _pc: u32, _cpu: &mut Sh4) -> bool {
        false
    }

    /// Returns `true` when board-side writes (such as HLE BIOS reads inside
    /// [`Bus::on_pc_hook`] or immediate DMA transfers) dirtied guest RAM that
    /// may contain cached interpreter or JIT code. When `true`, [`Sh4::run`]
    /// and `Sh4Jit::run` exit the current slice immediately so the host can
    /// invalidate stale code before executing another guest instruction.
    #[inline]
    fn needs_jit_invalidation(&self) -> bool {
        false
    }

    /// Optional hook invoked on a `TRAPA #imm` instruction before taking the
    /// architectural exception. Return `true` if handled directly by the board.
    fn on_trap(&mut self, _imm: u8, _cpu: &mut Sh4) -> bool {
        false
    }

    /// Optional hook invoked right before guest reads or writes to SH-4 DMAC
    /// channel `ch` registers (`SAR`/`DAR`/`DMATCR`/`CHCR`). Boards with
    /// deferred DMA completion state (such as Dreamcast CH2 TA DMA) can flush
    /// completed `SAR`/`DMATCR`/`CHCR.TE` updates before the guest reads or
    /// reprograms the channel.
    fn sync_dmac(&mut self, _ch: usize, _dmac: &mut onchip::DmacChannel) {}

    /// Optional notification after a guest write to SH-4 DMAC channel `ch`
    /// register (`reg`: `0 = SAR`, `1 = DAR`, `2 = DMATCR`, `3 = CHCR`).
    fn on_dmac_write(&mut self, _ch: usize, _reg: u32, _val: u32) {}

    /// Optional notification when SH-4 DMAC channel `ch` is triggered for a
    /// DDT / external burst transfer (such as Dreamcast Ch2 PVR2 TA DMA).
    fn on_dmac_trigger(&mut self, _ch: usize, _cpu: &mut Sh4, _at: u64) {}

    /// Optional notification when SCIF transmits a byte over the serial port.
    fn scif_tx(&mut self, _byte: u8) {}
}

/// Snapshot of CPU state before one instruction, for instruction tracing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceLine {
    /// Virtual program counter.
    pub pc: u32,
    /// Status register.
    pub sr: u32,
    /// General-purpose registers `R0..R15`.
    pub r: [u32; 16],
    /// Procedure register (`PR`).
    pub pr: u32,
    /// Cycle counter before executing this instruction.
    pub cycles: u64,
}

/// Hitachi SH-4 (SH7091 / SH7750) processor state.
#[derive(Clone, Debug)]
pub struct Sh4 {
    /// Active general-purpose registers `R0..R15`.
    pub r: [u32; 16],
    /// Inactive bank general-purpose registers `R0_BANK..R7_BANK`.
    pub r_bank: [u32; 8],
    /// Program counter (`PC`).
    pub pc: u32,
    /// Target PC pending after the current branch delay slot.
    pub delayed_pc: u32,
    /// Whether the next instruction is executing inside a branch delay slot.
    pub in_delay_slot: bool,
    /// Whether the active single-step delay slot belongs to `RTE` (fetched/decoded
    /// in pre-`RTE` privileged mode even if `SSR.MD == 0` dropped to user mode).
    pub(crate) rte_delay_slot: bool,
    /// Status register (`SR`).
    pub sr: u32,
    /// Saved status register (`SSR`).
    pub ssr: u32,
    /// Saved program counter (`SPC`).
    pub spc: u32,
    /// Saved general register 15 (`SGR`).
    pub sgr: u32,
    /// Debug base register (`DBR`).
    pub dbr: u32,
    /// Global base register (`GBR`).
    pub gbr: u32,
    /// Vector base register (`VBR`).
    pub vbr: u32,
    /// Multiply-and-accumulate high register (`MACH`).
    pub mach: u32,
    /// Multiply-and-accumulate low register (`MACL`).
    pub macl: u32,
    /// Procedure register (`PR`).
    pub pr: u32,
    /// Active floating-point register bank `FR0..FR15` (raw IEEE-754 bits).
    pub fr: [u32; 16],
    /// Background floating-point register bank `XF0..XF15` (raw IEEE-754 bits).
    pub xf: [u32; 16],
    /// Floating-point status and control register (`FPSCR`).
    pub fpscr: u32,
    /// Floating-point communication register (`FPUL`).
    pub fpul: u32,
    /// MMU translation buffers and control registers.
    pub mmu: MmuState,
    /// Cache control, Store Queues, and 8 KiB Operand Cache RAM.
    pub cache: CacheState,
    /// On-chip peripheral modules (CCN, UBC, BSC, DMAC, CPG, RTC, INTC, TMU, SCIF).
    pub onchip: OnChip,
    /// Total elapsed SH-4 CPU cycles (at 200 MHz on Dreamcast).
    pub cycles: u64,
    /// True while halted by `SLEEP` awaiting an unmasked interrupt.
    pub halted: bool,

    // Derived execution caches (never serialized)
    pub(crate) latch: u32,
    pub(crate) irq_check: bool,
    pub(crate) code_stale: bool,
    pub(crate) attention: bool,
    pub(crate) code: Code,
    pub(crate) spin: Spin,
    #[cfg(test)]
    pub(crate) flat_mem: bool,
}

impl Default for Sh4 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sh4 {
    /// Creates a new SH-4 processor in its power-on reset state.
    #[must_use]
    pub fn new() -> Self {
        let mut cpu = Self {
            r: [0; 16],
            r_bank: [0; 8],
            pc: 0xA000_0000,
            delayed_pc: 0,
            in_delay_slot: false,
            rte_delay_slot: false,
            sr: sr::RESET_VALUE,
            ssr: 0,
            spc: 0,
            sgr: 0,
            dbr: 0,
            gbr: 0,
            vbr: 0,
            mach: 0,
            macl: 0,
            pr: 0,
            fr: [0; 16],
            xf: [0; 16],
            fpscr: fpscr::RESET_VALUE,
            fpul: 0,
            mmu: MmuState::new(),
            cache: CacheState::new(),
            onchip: OnChip::new(),
            cycles: 0,
            halted: false,
            latch: 0,
            irq_check: true,
            code_stale: false,
            attention: true,
            code: Code::new(),
            spin: Spin::new(),
            #[cfg(test)]
            flat_mem: false,
        };
        cpu.reset();
        cpu
    }

    /// Resets the SH-4 to its architectural power-on state (`PC = 0xA000_0000`,
    /// `SR = 0x7000_00F0`, `VBR = 0`, `FPSCR = 0x0004_0001`).
    pub fn reset(&mut self) {
        self.r = [0; 16];
        self.r_bank = [0; 8];
        self.pc = 0xA000_0000;
        self.delayed_pc = 0;
        self.in_delay_slot = false;
        self.rte_delay_slot = false;
        self.sr = sr::RESET_VALUE;
        self.ssr = 0;
        self.spc = 0;
        self.sgr = 0;
        self.dbr = 0;
        self.gbr = 0;
        self.vbr = 0;
        self.mach = 0;
        self.macl = 0;
        self.pr = 0;
        self.fr = [0; 16];
        self.xf = [0; 16];
        self.fpscr = fpscr::RESET_VALUE;
        self.fpul = 0;
        self.mmu.reset();
        self.cache.reset();
        self.onchip.reset();
        self.cycles = 0;
        self.halted = false;
        self.latch = 0;
        self.code.clear();
        self.spin.reset();
        self.code_stale = false;
        self.irq_check = true;
        self.attention = true;
    }

    /// Enables or disables exact idle-loop skipping (enabled by default).
    pub fn set_idle_skip(&mut self, enabled: bool) {
        self.spin.enabled = enabled;
    }

    /// Enables or disables `apart` mode in the decoded block cache (keeps every
    /// instruction separate without NOP elision or comparison-branch fusion).
    pub fn set_apart(&mut self, apart: bool) {
        if self.code.apart != apart {
            self.code.apart = apart;
            self.drop_code();
        }
    }

    /// Forces the decoded block cache to be flushed before the next block
    /// (e.g., after external DMA loads new code into RAM).
    #[inline]
    pub fn drop_code(&mut self) {
        self.code_stale = true;
        self.attention = true;
    }

    /// Invalidates the decoded block cache only if external writes to physical
    /// range `[phys, phys + size)` overlap any decoded RAM instruction line.
    ///
    /// Uses the same 4 KiB page + 32-byte line dirty map as self-modifying
    /// stores so data-RAM DMA (such as Maple controller polling) never flushes
    /// cached code blocks.
    #[inline]
    pub fn invalidate_code_range(&mut self, ram_base: u32, ram_len: u32, phys: u32, size: u32) {
        if size == 0 || self.code_stale || self.cache.code_pages.is_empty() {
            return;
        }
        let off = phys.wrapping_sub(ram_base);
        if off >= ram_len {
            return;
        }
        let clamped_end = off.saturating_add(size.saturating_sub(1)).min(ram_len - 1);
        let start_page = (off >> 12) as usize;
        let end_page = (clamped_end >> 12) as usize;
        let mut any_page = false;
        for p in start_page..=end_page {
            if self.cache.code_pages.get(p).copied().unwrap_or(0) != 0 {
                any_page = true;
                break;
            }
        }
        if !any_page {
            return;
        }
        let start_line = (off >> 5) as usize;
        let end_line = (clamped_end >> 5) as usize;
        for l in start_line..=end_line {
            if self.cache.code_lines.get(l).copied().unwrap_or(0) != 0 {
                self.drop_code();
                return;
            }
        }
    }

    /// Requests an interrupt priority check before the next block.
    #[inline]
    pub fn check_interrupts(&mut self) {
        self.irq_check = true;
        self.attention = true;
    }

    /// Writes `SR`, swapping `R0..R7` with `R0_BANK..R7_BANK` whenever the
    /// effective bank (`MD && RB`) changes.
    pub fn set_sr(&mut self, value: u32) {
        let old_bank = (self.sr & sr::MD != 0) && (self.sr & sr::RB != 0);
        self.sr = value & sr::VALID;
        let new_bank = (self.sr & sr::MD != 0) && (self.sr & sr::RB != 0);
        if old_bank != new_bank {
            for i in 0..8 {
                core::mem::swap(&mut self.r[i], &mut self.r_bank[i]);
            }
        }
        self.check_interrupts();
    }

    /// Writes `FPSCR`, swapping `FR0..FR15` with `XF0..XF15` whenever `FPSCR.FR` toggles.
    pub fn set_fpscr(&mut self, value: u32) {
        let old_fr = self.fpscr & fpscr::FR != 0;
        self.fpscr = value & fpscr::VALID;
        let new_fr = self.fpscr & fpscr::FR != 0;
        if old_fr != new_fr {
            core::mem::swap(&mut self.fr, &mut self.xf);
        }
    }

    /// Returns the active floating-point register `n` (`0..16`) as `f32`.
    #[inline]
    #[must_use]
    pub fn fr_f32(&self, n: usize) -> f32 {
        f32::from_bits(self.fr[n & 15])
    }

    /// Sets the active floating-point register `n` (`0..16`) from `f32`.
    #[inline]
    pub fn set_fr_f32(&mut self, n: usize, val: f32) {
        self.fr[n & 15] = val.to_bits();
    }

    /// Delivers an architectural SH-4 exception or interrupt to `VBR + vector_offset`,
    /// saving `SPC = return_pc`, `SSR = SR`, `SGR = R15`, and setting `MD | RB | BL`.
    #[cold]
    #[inline(never)]
    pub(crate) fn enter_vector(&mut self, vector_offset: u32, return_pc: u32) {
        self.spc = return_pc;
        self.ssr = self.sr;
        self.sgr = self.r[15];
        self.set_sr(self.ssr | sr::MD | sr::RB | sr::BL);
        self.pc = self.vbr.wrapping_add(vector_offset);
        self.in_delay_slot = false;
        self.rte_delay_slot = false;
        self.halted = false;
        self.cycles = self.cycles.wrapping_add(7);
    }

    /// Raises an exception with event code `expevt` at `VBR + vector` (`0x100`
    /// for general exceptions, `0x400` for TLB misses).
    #[cold]
    #[inline(never)]
    pub(crate) fn raise_exception(&mut self, expevt: u32, vector: u32, return_pc: u32) {
        self.onchip.expevt = expevt;
        self.enter_vector(vector, return_pc);
    }

    /// Takes the highest-priority pending interrupt above `SR.IMASK` when
    /// `SR.BL == 0`. Returns `true` if an interrupt was accepted.
    #[cold]
    #[inline(never)]
    pub(crate) fn take_interrupt<B: Bus>(&mut self, bus: &B) -> bool {
        if (self.sr & sr::BL) != 0 {
            self.irq_check = false;
            return false;
        }
        let irl = bus.irl_level_at(self.cycles);
        let Some((prio, intevt)) = self.onchip.pending_interrupt(irl) else {
            self.irq_check = false;
            return false;
        };
        let imask = (self.sr & sr::IMASK) >> 4;
        if prio <= imask {
            self.irq_check = false;
            return false;
        }
        self.onchip.intevt = intevt;
        self.enter_vector(0x600, self.pc);
        true
    }

    /// Prepares the CPU before executing the next decoded block: syncs timers,
    /// checks pending interrupts, advances `SLEEP`, and flushes stale code.
    #[inline(never)]
    fn prepare<B: Bus>(&mut self, bus: &B, code: &mut Code, until: u64) -> bool {
        if self.cycles >= self.onchip.next_event {
            self.onchip.sync_tmu(self.cycles);
            self.irq_check = true;
        }
        if self.irq_check && self.take_interrupt(bus) {
            return false;
        }
        if self.halted {
            let mut next = until.min(self.onchip.next_event);
            let bus_ev = bus.next_event_cycle();
            if bus_ev > self.cycles {
                next = next.min(bus_ev);
            }
            self.cycles = next.max(self.cycles.wrapping_add(1));
            self.irq_check = true;
            return false;
        }
        if self.code_stale {
            self.code_stale = false;
            code.clear();
            self.cache.code_pages.fill(0);
            self.cache.code_lines.fill(0);
        }
        self.attention = false;
        true
    }

    /// Looks up or translates the block at `self.pc` and runs it under `Mode`.
    #[inline(always)]
    pub(crate) fn run_block<B: Bus, M: exec::Mode>(
        &mut self,
        bus: &mut B,
        code: &mut Code,
        rf: &mut exec::RamFast,
        limit: u64,
        line: &mut dyn FnMut(TraceLine),
    ) -> exec::Exit {
        let mode = block_mode(self.sr, self.fpscr);
        let asid = if self.mmu.enabled() { self.mmu.asid() } else { 0 };
        let block = match code.find(self.pc, mode, asid) {
            Some(b) => b,
            None => match self.translate(bus, code) {
                Some(b) => b,
                None => return exec::Exit::Other,
            },
        };
        if M::TRACE || M::TRIAL {
            self.exec_apart::<B, M>(bus, code, block, rf, limit, line)
        } else {
            self.exec::<B, M>(bus, code, block, rf, limit, line)
        }
    }

    /// Executes a single SH-4 instruction and returns the cycles consumed.
    pub fn step(&mut self, bus: &mut impl Bus) -> u64 {
        self.step_one(bus)
    }

    /// Runs the SH-4 for at least `budget` cycles using the decoded block cache
    /// and exact idle-loop skipping, returning the actual cycles run.
    pub fn run(&mut self, bus: &mut impl Bus, budget: u64) -> u64 {
        let start = self.cycles;
        let until = start.wrapping_add(budget);
        let mut code = core::mem::take(&mut self.code);
        self.irq_check = true;
        self.attention = true;

        'outer: while self.cycles < until {
            if self.in_delay_slot {
                self.step_one(bus);
                continue;
            }
            if !self.prepare(bus, &mut code, until) {
                continue;
            }
            let mut limit = until.min(self.onchip.next_event);
            let bus_ev = bus.next_event_cycle();
            if bus_ev > self.cycles {
                limit = limit.min(bus_ev);
            }
            let mut rf = self.ram_fast(bus);
            while self.cycles < limit && !self.attention && !self.in_delay_slot {
                if bus.pc_may_hook(self.pc) && bus.on_pc_hook(self.pc, self) {
                    self.cycles = self.cycles.wrapping_add(1);
                    self.check_interrupts();
                    if bus.needs_jit_invalidation() {
                        break 'outer;
                    }
                    break;
                }
                let pc = self.pc;
                let exit =
                    self.run_block::<_, exec::Plain>(bus, &mut code, &mut rf, limit, &mut |_| {});
                if bus.needs_jit_invalidation() {
                    break 'outer;
                }
                if exit == exec::Exit::Loop && self.pc <= pc && self.spin.enabled {
                    self.try_spin(bus, &mut code, limit);
                }
            }
            if self.cycles >= bus.next_event_cycle() {
                self.irq_check = true;
                self.attention = true;
            }
        }

        if (self.onchip.tmu_tstr & 7) != 0 {
            self.onchip.sync_tmu(self.cycles);
        }
        self.code = code;
        self.cycles.wrapping_sub(start)
    }

    /// Runs for at least `budget` cycles in `apart` mode without idle-loop
    /// skipping, invoking `line` before every architectural instruction.
    pub fn run_traced(
        &mut self,
        bus: &mut impl Bus,
        budget: u64,
        line: &mut dyn FnMut(TraceLine),
    ) -> u64 {
        let start = self.cycles;
        let until = start.wrapping_add(budget);
        let mut code = Code::new();
        code.apart = true;
        self.irq_check = true;
        self.attention = true;

        while self.cycles < until {
            if self.in_delay_slot {
                line(self.trace_line());
                self.step_one(bus);
                continue;
            }
            if !self.prepare(bus, &mut code, until) {
                continue;
            }
            if bus.pc_may_hook(self.pc) && bus.on_pc_hook(self.pc, self) {
                self.cycles = self.cycles.wrapping_add(1);
                self.check_interrupts();
                continue;
            }
            let mut rf = self.ram_fast(bus);
            self.run_block::<_, exec::Trace>(bus, &mut code, &mut rf, until, line);
        }

        if (self.onchip.tmu_tstr & 7) != 0 {
            self.onchip.sync_tmu(self.cycles);
        }
        self.drop_code();
        self.cycles.wrapping_sub(start)
    }

    /// Captures a [`TraceLine`] for the current instruction boundary.
    #[must_use]
    pub fn trace_line(&self) -> TraceLine {
        TraceLine { pc: self.pc, sr: self.sr, r: self.r, pr: self.pr, cycles: self.cycles }
    }

    /// Next scheduled on-chip timer event cycle (`u64::MAX` when no timer is active).
    #[inline]
    #[must_use]
    pub const fn onchip_next_event(&self) -> u64 {
        self.onchip.next_event
    }

    /// Synchronizes active on-chip TMU channels to `self.cycles`.
    #[inline]
    pub fn sync_tmu(&mut self) {
        if (self.onchip.tmu_tstr & 7) != 0 {
            self.onchip.sync_tmu(self.cycles);
        }
    }

    /// Checks and accepts any pending unmasked external or on-chip interrupt.
    #[inline]
    pub fn poll_interrupt<B: Bus>(&mut self, bus: &B) -> bool {
        if self.cycles >= self.onchip.next_event {
            self.onchip.sync_tmu(self.cycles);
        }
        self.take_interrupt(bus)
    }

    /// Reads 1 byte from virtual address `va` through SH-4 address routing
    /// (OCRAM, Store Queues, MMU, on-chip peripherals, RAM, or `bus`).
    #[inline]
    pub fn bus_read_u8<B: Bus>(&mut self, bus: &mut B, va: u32) -> Result<u8, mmu::MmuFault> {
        self.mem_read_u8(bus, va, self.cycles)
    }

    /// Reads 2 little-endian bytes from virtual address `va`.
    #[inline]
    pub fn bus_read_u16<B: Bus>(&mut self, bus: &mut B, va: u32) -> Result<u16, mmu::MmuFault> {
        self.mem_read_u16(bus, va, self.cycles)
    }

    /// Reads 4 little-endian bytes from virtual address `va`.
    #[inline]
    pub fn bus_read_u32<B: Bus>(&mut self, bus: &mut B, va: u32) -> Result<u32, mmu::MmuFault> {
        self.mem_read_u32(bus, va, self.cycles)
    }

    /// Reads 8 little-endian bytes from virtual address `va`.
    #[inline]
    pub fn bus_read_u64<B: Bus>(&mut self, bus: &mut B, va: u32) -> Result<u64, mmu::MmuFault> {
        self.mem_read_u64(bus, va, self.cycles)
    }

    /// Writes 1 byte to virtual address `va` through SH-4 address routing.
    #[inline]
    pub fn bus_write_u8<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u8,
    ) -> Result<(), mmu::MmuFault> {
        self.mem_write_u8::<B, exec::Plain>(bus, va, val, self.cycles)
    }

    /// Writes 2 little-endian bytes to virtual address `va`.
    #[inline]
    pub fn bus_write_u16<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u16,
    ) -> Result<(), mmu::MmuFault> {
        self.mem_write_u16::<B, exec::Plain>(bus, va, val, self.cycles)
    }

    /// Writes 4 little-endian bytes to virtual address `va`.
    #[inline]
    pub fn bus_write_u32<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u32,
    ) -> Result<(), mmu::MmuFault> {
        self.mem_write_u32::<B, exec::Plain>(bus, va, val, self.cycles)
    }

    /// Writes 8 little-endian bytes to virtual address `va`.
    #[inline]
    pub fn bus_write_u64<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u64,
    ) -> Result<(), mmu::MmuFault> {
        self.mem_write_u64::<B, exec::Plain>(bus, va, val, self.cycles)
    }

    /// Executes `PREF @addr` (Store Queue 32-byte burst trigger when `addr` is
    /// in `0xE000_0000..=0xE3FF_FFFF`).
    #[inline]
    pub fn bus_pref<B: Bus>(&mut self, bus: &mut B, addr: u32) -> Result<(), mmu::MmuFault> {
        self.exec_pref(bus, addr, self.cycles)
    }

    /// Delivers an [`mmu::MmuFault`] as an architectural SH-4 exception at `fault_pc`.
    #[inline]
    pub fn raise_mmu_fault(&mut self, fault: mmu::MmuFault, fault_pc: u32) {
        self.raise_exception(fault.expevt, fault.vector, fault_pc);
    }

    /// Delivers a general exception (`VBR + 0x100`) with event code `expevt` at `fault_pc`.
    #[inline]
    pub fn raise_general_exception(&mut self, expevt: u32, fault_pc: u32) {
        self.raise_exception(expevt, 0x100, fault_pc);
    }

    /// Translates virtual data address `va` to a 29-bit physical address using
    /// the SH-4 MMU when `MMUCR.AT == 1` (or `va & 0x1FFF_FFFF` when disabled).
    ///
    /// Returns `Err(MmuFault)` on TLB miss or protection fault without modifying
    /// `PC`, allowing HLE BIOS syscall hooks to deliver an architectural DTLB
    /// miss via [`Self::raise_mmu_fault`] and retry the syscall on `RTE`.
    #[inline]
    pub fn translate_va(&mut self, va: u32, is_write: bool) -> Result<u32, mmu::MmuFault> {
        if !self.mmu.enabled() {
            return Ok(va & 0x1FFF_FFFF);
        }
        let priv_mode = (self.sr & sr::MD) != 0;
        self.mmu.translate_data(va, is_write, priv_mode)
    }
}
