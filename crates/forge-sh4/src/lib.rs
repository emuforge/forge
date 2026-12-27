//! Hitachi SH-4 (SH7091 / SH7750) 32-bit RISC CPU core with FPU, MMU, store
//! queues, operand cache RAM, and on-chip peripherals.
//!
//! Written from scratch from Hitachi's public *SH-4 CPU Core Architecture*
//! programming manual and *SH7750 Series Hardware Manual* so it can be shared
//! across Sega Dreamcast (`dcemu`) and future NAOMI / Atomiswave cores.
#![forbid(unsafe_code)]

pub mod cache;
pub mod exc;
pub mod mmu;
pub mod onchip;
mod state;

pub use cache::{CacheState, OCRAM_LEN, StoreQueues};
pub use mmu::{ITLB_ENTRIES, ItlbEntry, MmuState, UTLB_ENTRIES, UtlbEntry};
pub use onchip::{DmacChannel, OnChip, ScifState, TmuChannel};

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
    /// Reference SH-4 interpreter.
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
/// and Operand Cache RAM (`0x7C00_0000..=0x7FFF_FFFF` when `CCR.ORA == 1`)
/// are handled inside [`Sh4`] before calling out to the bus.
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

    /// Delivers a 32-byte Store Queue burst flushed by `PREF @Rn` to resolved
    /// physical address `addr` (bits 28:26 come from `QACR0`/`QACR1`).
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

    /// Optional cycle up to which polling reads to `addr` return unchanged data
    /// (enables exact spin-loop skipping). Returning `0` or `<= at` disables skip.
    fn stable_until(&self, _addr: u32, _at: u64) -> u64 {
        0
    }

    /// Optional HLE hook invoked before fetching an instruction at virtual `pc`.
    /// Return `true` if the board handled the call (and updated `cpu` registers
    /// and `pc`, e.g., for built-in BIOS syscall vectors).
    fn on_pc_hook(&mut self, _pc: u32, _cpu: &mut Sh4) -> bool {
        false
    }

    /// Optional hook invoked on a `TRAPA #imm` instruction before taking the
    /// architectural exception. Return `true` if handled directly by the board.
    fn on_trap(&mut self, _imm: u8, _cpu: &mut Sh4) -> bool {
        false
    }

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

    /// Executes a single SH-4 instruction and returns the cycles consumed.
    ///
    /// Milestone 1 scaffold: checks `on_pc_hook`, advances `cycles` by 1, and
    /// awaits the full SH-4 decoder and execution loop implementation.
    pub fn step(&mut self, bus: &mut impl Bus) -> u64 {
        if self.halted {
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }
        if bus.on_pc_hook(self.pc, self) {
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }
        // Scaffold placeholder: advance by 1 cycle until Milestone 2 ISA decoder lands.
        let _opcode = bus.read_u16(self.pc & 0x1FFF_FFFF, self.cycles);
        self.pc = self.pc.wrapping_add(2);
        self.cycles = self.cycles.wrapping_add(1);
        1
    }

    /// Runs the SH-4 for at least `budget` cycles, returning the actual cycles run.
    pub fn run(&mut self, bus: &mut impl Bus, budget: u64) -> u64 {
        let start = self.cycles;
        let target = start.wrapping_add(budget);
        while self.cycles < target {
            self.step(bus);
        }
        self.cycles.wrapping_sub(start)
    }

    /// Captures a [`TraceLine`] for the current instruction boundary.
    #[must_use]
    pub fn trace_line(&self) -> TraceLine {
        TraceLine { pc: self.pc, sr: self.sr, r: self.r, pr: self.pr, cycles: self.cycles }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    #[test]
    fn reset_and_bank_swap() {
        let mut cpu = Sh4::new();
        assert_eq!(cpu.pc, 0xA000_0000);
        assert_eq!(cpu.sr, sr::RESET_VALUE);
        assert_eq!(cpu.fpscr, fpscr::RESET_VALUE);

        cpu.r[0] = 0x1111_2222;
        cpu.r_bank[0] = 0xAAAA_BBBB;
        // Clear RB while staying in MD=1 -> banks swap.
        cpu.set_sr(cpu.sr & !sr::RB);
        assert_eq!(cpu.r[0], 0xAAAA_BBBB);
        assert_eq!(cpu.r_bank[0], 0x1111_2222);

        // Toggle FPSCR.FR -> FR and XF swap.
        cpu.fr[0] = 0x3F80_0000;
        cpu.xf[0] = 0x4000_0000;
        cpu.set_fpscr(cpu.fpscr | fpscr::FR);
        assert_eq!(cpu.fr[0], 0x4000_0000);
        assert_eq!(cpu.xf[0], 0x3F80_0000);
    }

    #[test]
    fn savestate_roundtrip() {
        let mut cpu = Sh4::new();
        cpu.pc = 0x8C01_0000;
        cpu.r[15] = 0x8CFF_FF00;
        cpu.cycles = 42_000;

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Sh4::new();
        let mut load = StateIo::load(bytes);
        restored.state(&mut load);
        assert!(load.failed().is_none());
        assert_eq!(restored.pc, 0x8C01_0000);
        assert_eq!(restored.r[15], 0x8CFF_FF00);
        assert_eq!(restored.cycles, 42_000);
    }
}
