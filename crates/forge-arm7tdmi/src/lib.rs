//! The ARM7TDMI (ARMv4T) processor, ported from mGBA (MPL-2.0).
//!
//! Derived from mGBA (`src/arm/arm.c`, `src/arm/isa-arm.c`, `src/arm/isa-thumb.c`, and
//! `include/mgba/internal/arm/*`) at commit `c0cc8c24d12c43e1a5b36ff1aee52de10ba0dcc0`.
//!
//! Copyright (c) 2013-2024 Jeffrey Pfau
//! This Source Code Form is subject to the terms of the Mozilla Public
//! License, v. 2.0. If a copy of the MPL was not distributed with this
//! file, You can obtain one at http://mozilla.org/MPL/2.0/.
#![cfg_attr(not(feature = "jit"), forbid(unsafe_code))]

mod arm;
#[cfg(all(feature = "jit", target_arch = "aarch64"))]
mod jit_a64;
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
mod jit_x64;
mod state;
mod thumb;

#[cfg(all(feature = "jit", target_arch = "aarch64"))]
pub use jit_a64::Arm7Jit;
#[cfg(all(feature = "jit", target_arch = "x86_64"))]
pub use jit_x64::Arm7Jit;

/// Fallback ARMv3 JIT handle on non-x86-64/non-AArch64 hosts (delegates to the interpreter).
#[cfg(all(feature = "jit", not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
#[derive(Clone, Debug, Default)]
pub struct Arm7Jit {
    /// Total compiled blocks (always 0 on fallback targets).
    pub blocks_compiled: u64,
    /// Total interpreter fallbacks.
    pub interp_fallbacks: u64,
    /// Total SMC invalidations.
    pub smc_invalidations: u64,
}

#[cfg(all(feature = "jit", not(any(target_arch = "x86_64", target_arch = "aarch64"))))]
impl Arm7Jit {
    /// Creates a fallback interpreter handle.
    #[must_use]
    pub const fn new() -> Self {
        Self { blocks_compiled: 0, interp_fallbacks: 0, smc_invalidations: 0 }
    }

    /// Always returns `false` on non-JIT hosts.
    #[must_use]
    pub const fn is_active(&self) -> bool {
        false
    }

    /// No-op on fallback targets.
    pub fn invalidate_all(&mut self) {}

    /// No-op on fallback targets.
    pub fn invalidate_range(&mut self, _addr: u32, _len: u32, _ram_mask: u32) {}

    /// Delegates ARMv3 execution to [`Arm7Tdmi::run_loop`].
    pub fn run_armv3<B: ArmBus + ?Sized>(
        &mut self,
        cpu: &mut Arm7Tdmi,
        bus: &mut B,
        _io_base: u32,
        target_cycles: i32,
    ) {
        while cpu.cycles < target_cycles && cpu.next_event > cpu.cycles {
            cpu.run_loop(bus);
        }
    }
}

/// Stack pointer register index (`R13`).
pub const ARM_SP: usize = 13;
/// Link register index (`R14`).
pub const ARM_LR: usize = 14;
/// Program counter register index (`R15`).
pub const ARM_PC: usize = 15;

/// ARM instruction width in bytes.
pub const WORD_SIZE_ARM: u32 = 4;
/// Thumb instruction width in bytes.
pub const WORD_SIZE_THUMB: u32 = 2;

/// Exception vector: Reset.
pub const BASE_RESET: u32 = 0x0000_0000;
/// Exception vector: Undefined instruction.
pub const BASE_UNDEF: u32 = 0x0000_0004;
/// Exception vector: Software interrupt (SWI).
pub const BASE_SWI: u32 = 0x0000_0008;
/// Exception vector: Prefetch abort.
pub const BASE_PABT: u32 = 0x0000_000C;
/// Exception vector: Data abort.
pub const BASE_DABT: u32 = 0x0000_0010;
/// Exception vector: IRQ.
pub const BASE_IRQ: u32 = 0x0000_0018;
/// Exception vector: FIQ.
pub const BASE_FIQ: u32 = 0x0000_001C;

/// ARM architecture variant implemented by [`Arm7Tdmi`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ArmArch {
    /// ARMv4T (ARM7TDMI, e.g. GBA): ARM + Thumb, System mode, 64-bit mul, halfword/signed loads.
    #[default]
    Armv4T = 0,
    /// ARMv3 (ARM7DI, e.g. Dreamcast AICA): 32-bit ARM only, no Thumb, resets to Supervisor (`0xD3`).
    Armv3 = 1,
}

/// Instruction execution state (ARM 32-bit vs Thumb 16-bit).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExecutionMode {
    /// 32-bit ARM state (`CPSR.T == 0`).
    Arm = 0,
    /// 16-bit Thumb state (`CPSR.T == 1`).
    Thumb = 1,
}

/// ARM7TDMI privilege modes (`CPSR[4:0]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PrivilegeMode {
    /// User mode (`0x10`).
    User = 0x10,
    /// Fast interrupt mode (`0x11`).
    Fiq = 0x11,
    /// Normal interrupt mode (`0x12`).
    Irq = 0x12,
    /// Supervisor mode (`0x13`).
    Supervisor = 0x13,
    /// Abort mode (`0x17`).
    Abort = 0x17,
    /// Undefined instruction mode (`0x1B`).
    Undefined = 0x1B,
    /// System mode (`0x1F`).
    System = 0x1F,
}

impl PrivilegeMode {
    /// Decode a 5-bit CPSR mode field into a privilege mode, falling back to `User` for
    /// undocumented bit patterns (matching mGBA's bank selection).
    #[inline(always)]
    pub const fn from_bits(bits: u32) -> Self {
        match bits & 0x1F {
            0x10 => Self::User,
            0x11 => Self::Fiq,
            0x12 => Self::Irq,
            0x13 => Self::Supervisor,
            0x17 => Self::Abort,
            0x1B => Self::Undefined,
            0x1F => Self::System,
            _ => Self::User,
        }
    }

    /// Whether this privilege mode has an SPSR register.
    #[inline(always)]
    pub const fn has_spsr(self) -> bool {
        !matches!(self, Self::User | Self::System)
    }

    /// Register bank index (0..6) for this mode.
    #[inline(always)]
    pub const fn bank(self) -> usize {
        match self {
            Self::User | Self::System => 0,
            Self::Fiq => 1,
            Self::Irq => 2,
            Self::Supervisor => 3,
            Self::Abort => 4,
            Self::Undefined => 5,
        }
    }
}

/// Direction and pre/post indexing for Load/Store Multiple instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LsmDirection {
    /// Increment After (`IA`).
    Ia = 0,
    /// Increment Before (`IB`).
    Ib = 1,
    /// Decrement After (`DA`).
    Da = 2,
    /// Decrement Before (`DB`).
    Db = 3,
}

impl LsmDirection {
    /// Whether this direction increments/decrements *before* each transfer (`IB` or `DB`).
    #[inline(always)]
    pub const fn is_before(self) -> bool {
        (self as u8) & 1 != 0
    }

    /// Whether this direction decrements (`DA` or `DB`).
    #[inline(always)]
    pub const fn is_decrement(self) -> bool {
        (self as u8) & 2 != 0
    }
}

/// Program Status Register (`CPSR` / `SPSR`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Psr(pub u32);

impl Psr {
    /// Negative flag (bit 31).
    #[inline(always)]
    pub const fn n(self) -> bool {
        (self.0 & 0x8000_0000) != 0
    }

    /// Zero flag (bit 30).
    #[inline(always)]
    pub const fn z(self) -> bool {
        (self.0 & 0x4000_0000) != 0
    }

    /// Carry flag (bit 29).
    #[inline(always)]
    pub const fn c(self) -> bool {
        (self.0 & 0x2000_0000) != 0
    }

    /// Overflow flag (bit 28).
    #[inline(always)]
    pub const fn v(self) -> bool {
        (self.0 & 0x1000_0000) != 0
    }

    /// IRQ disable bit (bit 7).
    #[inline(always)]
    pub const fn irq_disable(self) -> bool {
        (self.0 & 0x80) != 0
    }

    /// FIQ disable bit (bit 6).
    #[inline(always)]
    pub const fn fiq_disable(self) -> bool {
        (self.0 & 0x40) != 0
    }

    /// Thumb state bit (bit 5).
    #[inline(always)]
    pub const fn thumb(self) -> bool {
        (self.0 & 0x20) != 0
    }

    /// Raw 5-bit privilege mode field (bits 4..0).
    #[inline(always)]
    pub const fn priv_bits(self) -> u32 {
        self.0 & 0x1F
    }

    /// Decoded privilege mode.
    #[inline(always)]
    pub const fn priv_mode(self) -> PrivilegeMode {
        PrivilegeMode::from_bits(self.0)
    }

    /// Set the N flag.
    #[inline(always)]
    pub fn set_n(&mut self, val: bool) {
        self.0 = (self.0 & !0x8000_0000) | ((val as u32) << 31);
    }

    /// Set the Z flag.
    #[inline(always)]
    pub fn set_z(&mut self, val: bool) {
        self.0 = (self.0 & !0x4000_0000) | ((val as u32) << 30);
    }

    /// Set the C flag.
    #[inline(always)]
    pub fn set_c(&mut self, val: bool) {
        self.0 = (self.0 & !0x2000_0000) | ((val as u32) << 29);
    }

    /// Set the V flag.
    #[inline(always)]
    pub fn set_v(&mut self, val: bool) {
        self.0 = (self.0 & !0x1000_0000) | ((val as u32) << 28);
    }

    /// Set N and Z flags from a 32-bit result (preserving C and V).
    #[inline(always)]
    pub fn set_nz(&mut self, d: u32) {
        let n = d & 0x8000_0000;
        let z = ((d == 0) as u32) << 30;
        self.0 = (self.0 & 0x3FFF_FFFF) | n | z;
    }

    /// Set N, Z, and C flags (preserving V).
    #[inline(always)]
    pub fn set_nzc(&mut self, d: u32, carry: bool) {
        let n = d & 0x8000_0000;
        let z = ((d == 0) as u32) << 30;
        let c = (carry as u32) << 29;
        self.0 = (self.0 & 0x1FFF_FFFF) | n | z | c;
    }

    /// Set N, Z, C, and V flags (clearing the reserved top nibble bits 27..24 as mGBA does).
    #[inline(always)]
    pub fn set_nzcv(&mut self, d: u32, carry: bool, overflow: bool) {
        let n = d & 0x8000_0000;
        let z = ((d == 0) as u32) << 30;
        let c = (carry as u32) << 29;
        let v = (overflow as u32) << 28;
        self.0 = (self.0 & 0x00FF_FFFF) | n | z | c | v;
    }

    /// Set N, Z, C, and V flags preserving bits 27..24 (used by SBC/RSC as in mGBA).
    #[inline(always)]
    pub fn set_nzcv_preserve_q(&mut self, d: u32, carry: bool, overflow: bool) {
        let n = d & 0x8000_0000;
        let z = ((d == 0) as u32) << 30;
        let c = (carry as u32) << 29;
        let v = (overflow as u32) << 28;
        self.0 = (self.0 & 0x0FFF_FFFF) | n | z | c | v;
    }

    /// Set the IRQ disable bit (bit 7).
    #[inline(always)]
    pub fn set_irq_disable(&mut self, val: bool) {
        self.0 = (self.0 & !0x80) | ((val as u32) << 7);
    }

    /// Set the FIQ disable bit (bit 6).
    #[inline(always)]
    pub fn set_fiq_disable(&mut self, val: bool) {
        self.0 = (self.0 & !0x40) | ((val as u32) << 6);
    }

    /// Set the Thumb state bit (bit 5).
    #[inline(always)]
    pub fn set_thumb(&mut self, val: bool) {
        self.0 = (self.0 & !0x20) | ((val as u32) << 5);
    }

    /// Set the 5-bit privilege mode field (bits 4..0).
    #[inline(always)]
    pub fn set_priv_mode(&mut self, mode: PrivilegeMode) {
        self.0 = (self.0 & !0x1F) | (mode as u32);
    }
}

/// Bus, waitstate, and exception interface implemented by the host machine.
pub trait ArmBus {
    /// Load a 32-bit word from `address`, adding access wait cycles to `cycles`.
    fn load32(&mut self, cpu: &mut Arm7Tdmi, address: u32, cycles: &mut i32) -> u32;
    /// Load a 16-bit halfword from `address`, adding access wait cycles to `cycles`.
    fn load16(&mut self, cpu: &mut Arm7Tdmi, address: u32, cycles: &mut i32) -> u32;
    /// Load an 8-bit byte from `address`, adding access wait cycles to `cycles`.
    fn load8(&mut self, cpu: &mut Arm7Tdmi, address: u32, cycles: &mut i32) -> u32;

    /// Store a 32-bit word to `address`, adding access wait cycles to `cycles`.
    fn store32(&mut self, cpu: &mut Arm7Tdmi, address: u32, value: u32, cycles: &mut i32);
    /// Store a 16-bit halfword to `address`, adding access wait cycles to `cycles`.
    fn store16(&mut self, cpu: &mut Arm7Tdmi, address: u32, value: u16, cycles: &mut i32);
    /// Store an 8-bit byte to `address`, adding access wait cycles to `cycles`.
    fn store8(&mut self, cpu: &mut Arm7Tdmi, address: u32, value: u8, cycles: &mut i32);

    /// Fetch a 32-bit ARM instruction word from the active code region at `masked_offset`.
    fn fetch32(&self, masked_offset: u32) -> u32;
    /// Fetch a 16-bit Thumb instruction halfword from the active code region at `masked_offset`.
    fn fetch16(&self, masked_offset: u32) -> u16;

    /// Notify the bus that PC moved to `address` so it can update active region and waitstates
    /// on `cpu` (`active_mask`, `active_seq_cycles*`, `active_nonseq_cycles*`).
    fn set_active_region(&mut self, cpu: &mut Arm7Tdmi, address: u32);

    /// Load multiple registers (`LDM`). Machines with bus-specific sequential waitstate timing
    /// or empty-register-list quirks (such as the GBA) override this.
    fn load_multiple(
        &mut self,
        cpu: &mut Arm7Tdmi,
        mut address: u32,
        mask: u16,
        direction: LsmDirection,
        cycles: &mut i32,
    ) -> u32 {
        let count = mask.count_ones();
        if count == 0 {
            let val = self.load32(cpu, address & !3, cycles);
            cpu.gprs[ARM_PC] = val;
            return if direction.is_decrement() {
                address.wrapping_sub(0x40)
            } else {
                address.wrapping_add(0x40)
            };
        }
        let mut cur = if direction.is_decrement() {
            let start = address.wrapping_sub(count * 4);
            if direction.is_before() { start } else { start.wrapping_add(4) }
        } else if direction.is_before() {
            address.wrapping_add(4)
        } else {
            address
        };
        for i in 0..16 {
            if (mask & (1 << i)) != 0 {
                cpu.gprs[i] = self.load32(cpu, cur & !3, cycles);
                cur = cur.wrapping_add(4);
            }
        }
        if direction.is_decrement() {
            address = address.wrapping_sub(count * 4);
        } else {
            address = address.wrapping_add(count * 4);
        }
        address
    }

    /// Store multiple registers (`STM`). Machines with bus-specific timing override this.
    fn store_multiple(
        &mut self,
        cpu: &mut Arm7Tdmi,
        mut address: u32,
        mask: u16,
        direction: LsmDirection,
        cycles: &mut i32,
    ) -> u32 {
        let count = mask.count_ones();
        if count == 0 {
            let pc_val = cpu.gprs[ARM_PC].wrapping_add(WORD_SIZE_ARM);
            let addr = if direction.is_decrement() {
                let start = address.wrapping_sub(0x40);
                if direction.is_before() { start } else { start.wrapping_add(4) }
            } else if direction.is_before() {
                address.wrapping_add(4)
            } else {
                address
            };
            self.store32(cpu, addr & !3, pc_val, cycles);
            return if direction.is_decrement() {
                address.wrapping_sub(0x40)
            } else {
                address.wrapping_add(0x40)
            };
        }
        let mut cur = if direction.is_decrement() {
            let start = address.wrapping_sub(count * 4);
            if direction.is_before() { start } else { start.wrapping_add(4) }
        } else if direction.is_before() {
            address.wrapping_add(4)
        } else {
            address
        };
        for i in 0..16 {
            if (mask & (1 << i)) != 0 {
                let val = if i == ARM_PC {
                    cpu.gprs[ARM_PC].wrapping_add(WORD_SIZE_ARM)
                } else {
                    cpu.gprs[i]
                };
                self.store32(cpu, cur & !3, val, cycles);
                cur = cur.wrapping_add(4);
            }
        }
        if direction.is_decrement() {
            address = address.wrapping_sub(count * 4);
        } else {
            address = address.wrapping_add(count * 4);
        }
        address
    }

    /// Adjust internal wait cycles (for example, GBA cartridge prefetch buffer).
    #[inline(always)]
    fn stall(&mut self, _cpu: &mut Arm7Tdmi, wait: i32) -> i32 {
        wait
    }

    /// Run scheduled hardware events once `cpu.cycles >= cpu.next_event`.
    fn process_events(&mut self, cpu: &mut Arm7Tdmi);

    /// Called on Thumb `SWI imm8`. Default enters the hardware SWI exception.
    fn swi16(&mut self, cpu: &mut Arm7Tdmi, _immediate: u8) {
        cpu.raise_swi(self);
    }

    /// Called on ARM `SWI imm24`. Default enters the hardware SWI exception.
    fn swi32(&mut self, cpu: &mut Arm7Tdmi, _immediate: u32) {
        cpu.raise_swi(self);
    }

    /// Called on an illegal/undefined instruction. Default enters the Undefined exception.
    fn hit_illegal(&mut self, cpu: &mut Arm7Tdmi, _opcode: u32) {
        cpu.raise_undefined(self);
    }

    /// Called on an unimplemented stub instruction (`LDC`/`STC`).
    fn hit_stub(&mut self, _cpu: &mut Arm7Tdmi, _opcode: u32) {}

    /// Called on Thumb `BKPT imm8`.
    fn bkpt16(&mut self, _cpu: &mut Arm7Tdmi, _immediate: u8) {}

    /// Called on ARM `BKPT imm16`.
    fn bkpt32(&mut self, _cpu: &mut Arm7Tdmi, _immediate: u16) {}

    /// Called after CPSR is written (e.g. to check for newly unmasked IRQs).
    fn read_cpsr(&mut self, _cpu: &mut Arm7Tdmi) {}

    /// Optional flat RAM slice starting at address 0 for fast-path / ARMv3 JIT execution.
    #[inline(always)]
    fn flat_ram_mut(&mut self) -> Option<&mut [u8]> {
        None
    }

    /// Called at the end of [`Arm7Tdmi::reset`].
    fn on_reset(&mut self, _cpu: &mut Arm7Tdmi) {}

    /// Optional coprocessor `MRC` read. Returning `None` triggers `hit_illegal`.
    #[allow(clippy::too_many_arguments)]
    fn cp_mrc(
        &mut self,
        _cpu: &mut Arm7Tdmi,
        _cp: u8,
        _crn: u8,
        _crm: u8,
        _op1: u8,
        _op2: u8,
    ) -> Option<u32> {
        None
    }

    /// Optional coprocessor `MCR` write. Returning `false` triggers `hit_illegal`.
    #[allow(clippy::too_many_arguments)]
    fn cp_mcr(
        &mut self,
        _cpu: &mut Arm7Tdmi,
        _cp: u8,
        _crn: u8,
        _crm: u8,
        _op1: u8,
        _op2: u8,
        _value: u32,
    ) -> bool {
        false
    }

    /// Optional coprocessor `CDP` operation. Returning `false` triggers `hit_illegal`.
    #[allow(clippy::too_many_arguments)]
    fn cp_cdp(
        &mut self,
        _cpu: &mut Arm7Tdmi,
        _cp: u8,
        _crn: u8,
        _crm: u8,
        _crd: u8,
        _op1: u8,
        _op2: u8,
    ) -> bool {
        false
    }
}

/// Condition code lookup table indexed by `cond` (0..16), bit-tested by `cpsr >> 28`.
pub(crate) const CONDITION_LUT: [u16; 16] = [
    0xF0F0, // EQ [-Z--]
    0x0F0F, // NE [-z--]
    0xCCCC, // CS [--C-]
    0x3333, // CC [--c-]
    0xFF00, // MI [N---]
    0x00FF, // PL [n---]
    0xAAAA, // VS [---V]
    0x5555, // VC [---v]
    0x0C0C, // HI [-zC-]
    0xF3F3, // LS [-Z--] || [--c-]
    0xAA55, // GE [N--V] || [n--v]
    0x55AA, // LT [N--v] || [n--V]
    0x0A05, // GT [Nz-V] || [nz-v]
    0xF5FA, // LE [-Z--] || [Nz-v] || [nz-V]
    0xFFFF, // AL [----]
    0x0000, // NV
];

/// An ARM7TDMI CPU core.
#[derive(Debug, Clone)]
pub struct Arm7Tdmi {
    /// General-purpose registers `R0..=R15` (with `R13=SP`, `R14=LR`, `R15=PC`).
    pub gprs: [u32; 16],
    /// Current Program Status Register.
    pub cpsr: Psr,
    /// Saved Program Status Register for the current privilege mode.
    pub spsr: Psr,

    /// Cycles elapsed since the last event-time rebase.
    pub cycles: i32,
    /// Cycle count at which [`ArmBus::process_events`] must next run.
    pub next_event: i32,
    /// Whether the CPU is halted (waiting for an interrupt).
    pub halted: bool,

    /// Banked registers per bank (`[bank][0]=SP, [1]=LR, [2..7]=R8..R12`).
    pub banked_registers: [[u32; 7]; 6],
    /// Banked SPSR per bank.
    pub banked_spsrs: [u32; 6],

    /// Barrel shifter output from the most recent ARM addressing mode 1 evaluation.
    pub shifter_operand: u32,
    /// Barrel shifter carry output (`0` or `1`, preserved across instructions like mGBA).
    pub shifter_carry_out: bool,

    /// Two-entry instruction prefetch pipeline (`prefetch[0]` is next to execute).
    pub prefetch: [u32; 2],
    /// Current instruction set (ARM or Thumb).
    pub execution_mode: ExecutionMode,
    /// Current privilege mode.
    pub privilege_mode: PrivilegeMode,
    /// Architecture variant (`Armv4T` by default; `Armv3` for ARM7DI).
    pub arch: ArmArch,

    /// Address mask for the active code region (maintained by [`ArmBus::set_active_region`]).
    pub active_mask: u32,
    /// Active region 32-bit sequential waitstates.
    pub active_seq_cycles32: i32,
    /// Active region 16-bit sequential waitstates.
    pub active_seq_cycles16: i32,
    /// Active region 32-bit non-sequential waitstates.
    pub active_nonseq_cycles32: i32,
    /// Active region 16-bit non-sequential waitstates.
    pub active_nonseq_cycles16: i32,
}

impl Default for Arm7Tdmi {
    fn default() -> Self {
        Self::new()
    }
}

impl Arm7Tdmi {
    /// Create a freshly zeroed ARM7TDMI instance. Call [`Arm7Tdmi::reset`] before running.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            gprs: [0; 16],
            cpsr: Psr(PrivilegeMode::System as u32),
            spsr: Psr(0),
            cycles: 0,
            next_event: 0,
            halted: false,
            banked_registers: [[0; 7]; 6],
            banked_spsrs: [0; 6],
            shifter_operand: 0,
            shifter_carry_out: false,
            prefetch: [0; 2],
            execution_mode: ExecutionMode::Arm,
            privilege_mode: PrivilegeMode::System,
            arch: ArmArch::Armv4T,
            active_mask: 0,
            active_seq_cycles32: 0,
            active_seq_cycles16: 0,
            active_nonseq_cycles32: 0,
            active_nonseq_cycles16: 0,
        }
    }

    /// Create an ARMv3 (ARM7DI) instance for 32-bit ARM-only hosts such as Dreamcast AICA.
    /// Call [`Arm7Tdmi::reset`] before running.
    #[must_use]
    pub const fn new_armv3() -> Self {
        let mut cpu = Self::new();
        cpu.arch = ArmArch::Armv3;
        cpu.privilege_mode = PrivilegeMode::Supervisor;
        cpu.cpsr = Psr((PrivilegeMode::Supervisor as u32) | 0xC0);
        cpu
    }

    /// Reset the CPU (`System` mode for ARMv4T; `Supervisor` with `I=1, F=1` for ARMv3)
    /// at address 0, fill the ARM prefetch pipeline, and call [`ArmBus::on_reset`].
    pub fn reset<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        self.gprs = [0; 16];
        self.banked_registers = [[0; 7]; 6];
        self.banked_spsrs = [0; 6];

        match self.arch {
            ArmArch::Armv4T => {
                self.privilege_mode = PrivilegeMode::System;
                self.cpsr = Psr(PrivilegeMode::System as u32);
            }
            ArmArch::Armv3 => {
                self.privilege_mode = PrivilegeMode::Supervisor;
                self.cpsr = Psr((PrivilegeMode::Supervisor as u32) | 0xC0);
            }
        }
        self.spsr = Psr(0);

        self.shifter_operand = 0;
        self.shifter_carry_out = false;

        self.execution_mode = ExecutionMode::Thumb;
        self.set_mode(ExecutionMode::Arm);
        self.write_pc_arm(bus);

        self.cycles = 0;
        self.next_event = 0;
        self.halted = false;

        bus.on_reset(self);
    }

    /// Test an ARM 4-bit condition code (`0..=15`) against current CPSR flags.
    #[inline(always)]
    pub const fn condition_met(&self, condition: u32) -> bool {
        let flags = self.cpsr.0 >> 28;
        (CONDITION_LUT[(condition & 0xF) as usize] & (1u16 << flags)) != 0
    }

    /// Current instruction length in bytes (`4` in ARM mode, `2` in Thumb mode).
    #[inline(always)]
    pub const fn instruction_length(&self) -> u32 {
        match self.execution_mode {
            ExecutionMode::Arm => WORD_SIZE_ARM,
            ExecutionMode::Thumb => WORD_SIZE_THUMB,
        }
    }

    /// Address of the instruction currently at the front of the pipeline.
    #[inline(always)]
    pub const fn pc_address(&self) -> u32 {
        self.gprs[ARM_PC].wrapping_sub(self.instruction_length() * 2)
    }

    /// Switch execution mode between ARM and Thumb, updating `CPSR.T`, `active_mask`, and
    /// breaking out of the current execution loop (`next_event = cycles`).
    #[inline(always)]
    pub fn set_mode(&mut self, mode: ExecutionMode) {
        let mode = if self.arch == ArmArch::Armv3 { ExecutionMode::Arm } else { mode };
        if mode == self.execution_mode {
            if self.arch == ArmArch::Armv3 {
                self.cpsr.set_thumb(false);
            }
            return;
        }
        self.execution_mode = mode;
        match mode {
            ExecutionMode::Arm => {
                self.cpsr.set_thumb(false);
                self.active_mask &= !2;
            }
            ExecutionMode::Thumb => {
                self.cpsr.set_thumb(true);
                self.active_mask |= 2;
            }
        }
        self.next_event = self.cycles;
    }

    /// Switch privilege mode, swapping banked registers (`SP`, `LR`, `SPSR`, and `R8..R12` for FIQ).
    #[inline]
    pub fn set_privilege_mode(&mut self, mode: PrivilegeMode) {
        if mode == self.privilege_mode {
            return;
        }
        let new_bank = mode.bank();
        let old_bank = self.privilege_mode.bank();
        if new_bank != old_bank {
            if mode == PrivilegeMode::Fiq || self.privilege_mode == PrivilegeMode::Fiq {
                let old_fiq = usize::from(old_bank == 1);
                let new_fiq = usize::from(new_bank == 1);
                self.banked_registers[old_fiq][2] = self.gprs[8];
                self.banked_registers[old_fiq][3] = self.gprs[9];
                self.banked_registers[old_fiq][4] = self.gprs[10];
                self.banked_registers[old_fiq][5] = self.gprs[11];
                self.banked_registers[old_fiq][6] = self.gprs[12];
                self.gprs[8] = self.banked_registers[new_fiq][2];
                self.gprs[9] = self.banked_registers[new_fiq][3];
                self.gprs[10] = self.banked_registers[new_fiq][4];
                self.gprs[11] = self.banked_registers[new_fiq][5];
                self.gprs[12] = self.banked_registers[new_fiq][6];
            }
            self.banked_registers[old_bank][0] = self.gprs[ARM_SP];
            self.banked_registers[old_bank][1] = self.gprs[ARM_LR];
            self.gprs[ARM_SP] = self.banked_registers[new_bank][0];
            self.gprs[ARM_LR] = self.banked_registers[new_bank][1];

            self.banked_spsrs[old_bank] = self.spsr.0;
            self.spsr.0 = self.banked_spsrs[new_bank];
        }
        self.privilege_mode = mode;
    }

    /// Synchronize execution mode and privilege mode after writing `cpsr`, then notify the bus.
    #[inline]
    pub fn read_cpsr<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        if self.arch == ArmArch::Armv3 {
            self.cpsr.set_thumb(false);
            self.set_mode(ExecutionMode::Arm);
        } else {
            let mode = if self.cpsr.thumb() { ExecutionMode::Thumb } else { ExecutionMode::Arm };
            self.set_mode(mode);
        }
        self.set_privilege_mode(self.cpsr.priv_mode());
        bus.read_cpsr(self);
    }

    /// Flush and refill the 32-bit ARM prefetch pipeline from `gprs[ARM_PC]`.
    #[inline(always)]
    pub fn write_pc_arm<B: ArmBus + ?Sized>(&mut self, bus: &mut B) -> i32 {
        let mut pc = self.gprs[ARM_PC] & !1;
        bus.set_active_region(self, pc);
        self.prefetch[0] = bus.fetch32(pc & self.active_mask);
        pc = pc.wrapping_add(WORD_SIZE_ARM);
        self.prefetch[1] = bus.fetch32(pc & self.active_mask);
        self.gprs[ARM_PC] = pc;
        2 + self.active_nonseq_cycles32 + self.active_seq_cycles32
    }

    /// Flush and refill the 16-bit Thumb prefetch pipeline from `gprs[ARM_PC]`.
    #[inline(always)]
    pub fn write_pc_thumb<B: ArmBus + ?Sized>(&mut self, bus: &mut B) -> i32 {
        let mut pc = self.gprs[ARM_PC] & !1;
        bus.set_active_region(self, pc);
        self.prefetch[0] = u32::from(bus.fetch16(pc & self.active_mask));
        pc = pc.wrapping_add(WORD_SIZE_THUMB);
        self.prefetch[1] = u32::from(bus.fetch16(pc & self.active_mask));
        self.gprs[ARM_PC] = pc;
        2 + self.active_nonseq_cycles16 + self.active_seq_cycles16
    }

    /// Raise an IRQ exception (if `CPSR.I == 0`).
    pub fn raise_irq<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        if self.cpsr.irq_disable() {
            return;
        }
        let cpsr = self.cpsr;
        let instr_width = self.instruction_length();
        self.set_privilege_mode(PrivilegeMode::Irq);
        self.cpsr.set_priv_mode(PrivilegeMode::Irq);
        self.gprs[ARM_LR] = self.gprs[ARM_PC].wrapping_sub(instr_width).wrapping_add(WORD_SIZE_ARM);
        self.gprs[ARM_PC] = BASE_IRQ;
        self.set_mode(ExecutionMode::Arm);
        self.cycles += self.write_pc_arm(bus);
        self.spsr = cpsr;
        self.cpsr.set_irq_disable(true);
        self.halted = false;
    }

    /// Raise a Fast Interrupt Request (FIQ) exception (if `CPSR.F == 0`).
    pub fn raise_fiq<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        if self.cpsr.fiq_disable() {
            return;
        }
        let cpsr = self.cpsr;
        let instr_width = self.instruction_length();
        self.set_privilege_mode(PrivilegeMode::Fiq);
        self.cpsr.set_priv_mode(PrivilegeMode::Fiq);
        self.gprs[ARM_LR] = self.gprs[ARM_PC].wrapping_sub(instr_width).wrapping_add(WORD_SIZE_ARM);
        self.gprs[ARM_PC] = BASE_FIQ;
        self.set_mode(ExecutionMode::Arm);
        self.cycles += self.write_pc_arm(bus);
        self.spsr = cpsr;
        self.cpsr.set_irq_disable(true);
        self.cpsr.set_fiq_disable(true);
        self.halted = false;
    }

    /// Raise a Software Interrupt (SWI) exception.
    pub fn raise_swi<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        let cpsr = self.cpsr;
        let instr_width = self.instruction_length();
        self.set_privilege_mode(PrivilegeMode::Supervisor);
        self.cpsr.set_priv_mode(PrivilegeMode::Supervisor);
        self.gprs[ARM_LR] = self.gprs[ARM_PC].wrapping_sub(instr_width);
        self.gprs[ARM_PC] = BASE_SWI;
        self.set_mode(ExecutionMode::Arm);
        self.cycles += self.write_pc_arm(bus);
        self.spsr = cpsr;
        self.cpsr.set_irq_disable(true);
    }

    /// Raise an Undefined Instruction exception.
    pub fn raise_undefined<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        let cpsr = self.cpsr;
        let instr_width = self.instruction_length();
        self.set_privilege_mode(PrivilegeMode::Undefined);
        self.cpsr.set_priv_mode(PrivilegeMode::Undefined);
        self.gprs[ARM_LR] = self.gprs[ARM_PC].wrapping_sub(instr_width);
        self.gprs[ARM_PC] = BASE_UNDEF;
        self.set_mode(ExecutionMode::Arm);
        self.cycles += self.write_pc_arm(bus);
        self.spsr = cpsr;
        self.cpsr.set_irq_disable(true);
    }

    /// Inject a synthetic opcode at the head of the prefetch pipeline (matches mGBA's `ARMRunFake`).
    pub fn run_fake(&mut self, opcode: u32) {
        let width = self.instruction_length();
        self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_sub(width);
        self.prefetch[1] = self.prefetch[0];
        self.prefetch[0] = opcode;
    }

    /// Execute a single instruction (processing pending events before and after).
    #[inline]
    pub fn step<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        while self.cycles >= self.next_event {
            bus.process_events(self);
        }
        match self.execution_mode {
            ExecutionMode::Thumb => self.thumb_step(bus),
            ExecutionMode::Arm => self.arm_step(bus),
        }
        while self.cycles >= self.next_event {
            bus.process_events(self);
        }
    }

    /// Run Thumb instructions until `cycles >= next_event`.
    #[inline(never)]
    fn run_loop_thumb<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        while self.cycles < self.next_event {
            self.thumb_step(bus);
        }
    }

    /// Run ARM instructions until `cycles >= next_event`.
    #[inline(never)]
    fn run_loop_arm<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        while self.cycles < self.next_event {
            self.arm_step(bus);
        }
    }

    /// Run instructions in a tight loop until `cycles >= next_event`, then process events once.
    #[inline]
    pub fn run_loop<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        match self.execution_mode {
            ExecutionMode::Thumb => self.run_loop_thumb(bus),
            ExecutionMode::Arm => self.run_loop_arm(bus),
        }
        bus.process_events(self);
    }
}

/// Signed multiply internal wait cycles (Booth early termination, matching mGBA's `ARM_WAIT_SMUL`).
#[inline(always)]
pub(crate) fn smul_wait_cycles(rs: u32, extra: i32) -> i32 {
    let hi = rs & 0xFFFF_FF00;
    if hi == 0xFFFF_FF00 || hi == 0 {
        extra + 1
    } else {
        let hi = rs & 0xFFFF_0000;
        if hi == 0xFFFF_0000 || hi == 0 {
            extra + 2
        } else {
            let hi = rs & 0xFF00_0000;
            if hi == 0xFF00_0000 || hi == 0 { extra + 3 } else { extra + 4 }
        }
    }
}

/// Unsigned multiply internal wait cycles (matching mGBA's `ARM_WAIT_UMUL`).
#[inline(always)]
pub(crate) fn umul_wait_cycles(rs: u32, extra: i32) -> i32 {
    if (rs & 0xFFFF_FF00) == 0 {
        extra + 1
    } else if (rs & 0xFFFF_0000) == 0 {
        extra + 2
    } else if (rs & 0xFF00_0000) == 0 {
        extra + 3
    } else {
        extra + 4
    }
}

/// Carry from `m + n (+ c)` yielding `d` (exact for both ADD and ADC, matching mGBA's `ARM_CARRY_FROM`).
#[inline(always)]
pub(crate) const fn carry_from_add(m: u32, n: u32, d: u32) -> bool {
    (m >> 31) + (n >> 31) > (d >> 31)
}

/// Not-borrow from `m - n` (matching mGBA's `ARM_BORROW_FROM`).
#[inline(always)]
pub(crate) const fn borrow_from_sub(m: u32, n: u32) -> bool {
    m >= n
}

/// Not-borrow from `m - n - borrow_in` (matching mGBA's `ARM_BORROW_FROM_CARRY`).
#[inline(always)]
pub(crate) const fn borrow_from_sub_carry(m: u32, n: u32, borrow_in: u32) -> bool {
    (m as u64) >= (n as u64) + (borrow_in as u64)
}

/// Signed overflow for `m + n` yielding `d`.
#[inline(always)]
pub(crate) const fn overflow_add(m: u32, n: u32, d: u32) -> bool {
    ((!(m ^ n)) & (m ^ d) & 0x8000_0000) != 0
}

/// Signed overflow for `m - n` yielding `d`.
#[inline(always)]
pub(crate) const fn overflow_sub(m: u32, n: u32, d: u32) -> bool {
    ((m ^ n) & (m ^ d) & 0x8000_0000) != 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    struct TestBus {
        ram: Vec<u8>,
        illegal_count: u32,
        last_illegal: u32,
    }

    impl TestBus {
        fn new(size: usize) -> Self {
            Self { ram: vec![0; size], illegal_count: 0, last_illegal: 0 }
        }

        fn write_word(&mut self, addr: u32, val: u32) {
            let i = (addr as usize) & (self.ram.len() - 4);
            self.ram[i..i + 4].copy_from_slice(&val.to_le_bytes());
        }
    }

    impl ArmBus for TestBus {
        fn load32(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
            let aligned = ((address & !3) as usize) & (self.ram.len() - 4);
            let word = u32::from_le_bytes([
                self.ram[aligned],
                self.ram[aligned + 1],
                self.ram[aligned + 2],
                self.ram[aligned + 3],
            ]);
            word.rotate_right((address & 3) * 8)
        }

        fn load16(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
            let aligned = ((address & !1) as usize) & (self.ram.len() - 2);
            u32::from(u16::from_le_bytes([self.ram[aligned], self.ram[aligned + 1]]))
        }

        fn load8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
            let idx = (address as usize) & (self.ram.len() - 1);
            u32::from(self.ram[idx])
        }

        fn store32(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u32, _cycles: &mut i32) {
            let aligned = ((address & !3) as usize) & (self.ram.len() - 4);
            self.ram[aligned..aligned + 4].copy_from_slice(&value.to_le_bytes());
        }

        fn store16(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u16, _cycles: &mut i32) {
            let aligned = ((address & !1) as usize) & (self.ram.len() - 2);
            self.ram[aligned..aligned + 2].copy_from_slice(&value.to_le_bytes());
        }

        fn store8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u8, _cycles: &mut i32) {
            let idx = (address as usize) & (self.ram.len() - 1);
            self.ram[idx] = value;
        }

        fn fetch32(&self, masked_offset: u32) -> u32 {
            let i = (masked_offset as usize) & (self.ram.len() - 4);
            u32::from_le_bytes([self.ram[i], self.ram[i + 1], self.ram[i + 2], self.ram[i + 3]])
        }

        fn fetch16(&self, masked_offset: u32) -> u16 {
            let i = (masked_offset as usize) & (self.ram.len() - 2);
            u16::from_le_bytes([self.ram[i], self.ram[i + 1]])
        }

        fn set_active_region(&mut self, cpu: &mut Arm7Tdmi, _address: u32) {
            cpu.active_mask = (self.ram.len() as u32) - 4;
            cpu.active_seq_cycles32 = 0;
            cpu.active_nonseq_cycles32 = 0;
        }

        fn process_events(&mut self, cpu: &mut Arm7Tdmi) {
            cpu.next_event = cpu.cycles + 1000;
        }

        fn flat_ram_mut(&mut self) -> Option<&mut [u8]> {
            Some(&mut self.ram)
        }

        fn hit_illegal(&mut self, cpu: &mut Arm7Tdmi, opcode: u32) {
            self.illegal_count += 1;
            self.last_illegal = opcode;
            cpu.raise_undefined(self);
        }
    }

    fn next_pc(cpu: &Arm7Tdmi) -> u32 {
        cpu.gprs[ARM_PC].wrapping_sub(cpu.instruction_length())
    }

    #[test]
    fn armv3_reset_state_and_fiq_banking_return() {
        let mut bus = TestBus::new(4096);
        // 0x00: B 0x100
        bus.write_word(0x00, 0xEA00_003E);
        // 0x1C (FIQ vector):
        //   MOV R8, #0x77          (0xE3A0_8077)
        //   MOV R9, #0x88          (0xE3A0_9088)
        //   SUBS PC, LR, #4        (0xE25E_F004)
        bus.write_word(0x1C, 0xE3A0_8077);
        bus.write_word(0x20, 0xE3A0_9088);
        bus.write_word(0x24, 0xE25E_F004);

        // 0x100:
        //   MOV R8, #0x11          (0xE3A0_8011)
        //   MOV R9, #0x22          (0xE3A0_9022)
        //   ADD R0, R0, #1         (0xE280_0001)
        //   ADD R0, R0, #2         (0xE280_0002)
        bus.write_word(0x100, 0xE3A0_8011);
        bus.write_word(0x104, 0xE3A0_9022);
        bus.write_word(0x108, 0xE280_0001);
        bus.write_word(0x10C, 0xE280_0002);

        let mut cpu = Arm7Tdmi::new_armv3();
        cpu.reset(&mut bus);

        assert_eq!(cpu.privilege_mode, PrivilegeMode::Supervisor);
        assert_eq!(cpu.cpsr.0, 0xD3);
        assert!(cpu.cpsr.irq_disable());
        assert!(cpu.cpsr.fiq_disable());
        assert!(!cpu.cpsr.thumb());

        // Step B 0x100, MOV R8, MOV R9
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.gprs[8], 0x11);
        assert_eq!(cpu.gprs[9], 0x22);
        assert_eq!(next_pc(&cpu), 0x108);

        // While F=1, raise_fiq must be ignored.
        cpu.raise_fiq(&mut bus);
        assert_eq!(cpu.privilege_mode, PrivilegeMode::Supervisor);
        assert_eq!(next_pc(&cpu), 0x108);

        // Enable FIQ (clear F), mark halted, then raise FIQ.
        cpu.cpsr.set_fiq_disable(false);
        cpu.halted = true;
        cpu.raise_fiq(&mut bus);

        assert!(!cpu.halted);
        assert_eq!(cpu.privilege_mode, PrivilegeMode::Fiq);
        assert_eq!(next_pc(&cpu), BASE_FIQ);
        assert!(cpu.cpsr.irq_disable());
        assert!(cpu.cpsr.fiq_disable());
        assert_eq!(cpu.gprs[ARM_LR], 0x10C); // interrupted instr (0x108) + 4
        assert_eq!(cpu.spsr.0, 0x93); // Supervisor with I=1, F=0

        // Execute FIQ handler (writes FIQ-banked R8/R9 and returns via SUBS PC, LR, #4).
        cpu.step(&mut bus); // MOV R8, #0x77
        cpu.step(&mut bus); // MOV R9, #0x88
        assert_eq!(cpu.gprs[8], 0x77);
        assert_eq!(cpu.gprs[9], 0x88);
        cpu.step(&mut bus); // SUBS PC, LR, #4

        // Back in Supervisor with original R8/R9 and CPSR restored, ready at 0x108.
        assert_eq!(cpu.privilege_mode, PrivilegeMode::Supervisor);
        assert_eq!(cpu.cpsr.0, 0x93);
        assert_eq!(cpu.gprs[8], 0x11);
        assert_eq!(cpu.gprs[9], 0x22);
        assert_eq!(next_pc(&cpu), 0x108);

        // Verify FIQ-banked R8/R9 were preserved in bank 1.
        assert_eq!(cpu.banked_registers[1][2], 0x77);
        assert_eq!(cpu.banked_registers[1][3], 0x88);

        // Execute the interrupted instruction ADD R0, R0, #1.
        cpu.step(&mut bus);
        assert_eq!(cpu.gprs[0], 1);
    }

    #[test]
    fn armv3_gates_armv4t_opcodes_and_thumb_bit() {
        let mut bus = TestBus::new(4096);
        // Undefined vector at 0x04: MOVS PC, LR (0xE1B0_F00E)
        bus.write_word(0x04, 0xE1B0_F00E);
        // 0x100: BX R0             (0xE12F_FF10)
        // 0x104: UMULL R2,R3,R0,R1 (0xE083_2190)
        // 0x108: LDRH R0, [R1]     (0xE1D1_00B0)
        // 0x10C: MSR CPSR_c, #0x33 (0xE321_F033) - attempts to set Thumb bit
        bus.write_word(0x100, 0xE12F_FF10);
        bus.write_word(0x104, 0xE083_2190);
        bus.write_word(0x108, 0xE1D1_00B0);
        bus.write_word(0x10C, 0xE321_F033);

        let mut cpu = Arm7Tdmi::new_armv3();
        cpu.reset(&mut bus);
        cpu.gprs[ARM_PC] = 0x100;
        cpu.write_pc_arm(&mut bus);

        // BX -> illegal -> undef vector -> MOVS PC, LR returns to 0x104
        cpu.step(&mut bus);
        assert_eq!(bus.illegal_count, 1);
        assert_eq!(next_pc(&cpu), BASE_UNDEF);
        cpu.step(&mut bus);
        assert_eq!(next_pc(&cpu), 0x104);

        // UMULL -> illegal
        cpu.step(&mut bus);
        assert_eq!(bus.illegal_count, 2);
        cpu.step(&mut bus);
        assert_eq!(next_pc(&cpu), 0x108);

        // LDRH -> illegal
        cpu.step(&mut bus);
        assert_eq!(bus.illegal_count, 3);
        cpu.step(&mut bus);
        assert_eq!(next_pc(&cpu), 0x10C);

        // MSR attempting to set Thumb bit must keep ARM mode and T=0
        cpu.step(&mut bus);
        assert_eq!(cpu.execution_mode, ExecutionMode::Arm);
        assert!(!cpu.cpsr.thumb());
    }

    #[test]
    fn armv4t_default_compat_and_state_roundtrip() {
        let mut bus = TestBus::new(1024);
        let mut cpu = Arm7Tdmi::new();
        cpu.reset(&mut bus);
        assert_eq!(cpu.arch, ArmArch::Armv4T);
        assert_eq!(cpu.privilege_mode, PrivilegeMode::System);
        assert_eq!(cpu.cpsr.0, PrivilegeMode::System as u32);

        cpu.gprs[3] = 0x1234_5678;
        let mut writer = StateIo::save();
        cpu.state(&mut writer);
        assert!(writer.failed().is_none());
        let bytes = writer.into_bytes();

        let mut restored = Arm7Tdmi::new();
        let mut reader = StateIo::load(bytes);
        restored.state(&mut reader);
        assert!(reader.failed().is_none());
        assert_eq!(restored.gprs[3], 0x1234_5678);
        assert_eq!(restored.privilege_mode, PrivilegeMode::System);
    }

    #[test]
    fn armv3_ldm_stm_s_bit_uses_user_bank() {
        let mut bus = TestBus::new(4096);
        // 0x100: STMIA R0, {R13, R14}^  (0xE8C0_6000) - store User SP/LR from Supervisor mode
        // 0x104: LDMIA R1, {R13, R14}^  (0xE8D1_6000) - load User SP/LR from Supervisor mode
        bus.write_word(0x100, 0xE8C0_6000);
        bus.write_word(0x104, 0xE8D1_6000);
        bus.write_word(0x300, 0xAAAA_BBBB);
        bus.write_word(0x304, 0xCCCC_DDDD);

        let mut cpu = Arm7Tdmi::new_armv3();
        cpu.reset(&mut bus);
        // Set User bank SP/LR
        cpu.banked_registers[0][0] = 0x1111_2222;
        cpu.banked_registers[0][1] = 0x3333_4444;
        // Set Supervisor SP/LR
        cpu.gprs[ARM_SP] = 0x5555_6666;
        cpu.gprs[ARM_LR] = 0x7777_8888;
        cpu.gprs[0] = 0x200;
        cpu.gprs[1] = 0x300;
        cpu.gprs[ARM_PC] = 0x100;
        cpu.write_pc_arm(&mut bus);

        cpu.step(&mut bus); // STMIA R0, {R13, R14}^
        assert_eq!(bus.fetch32(0x200), 0x1111_2222);
        assert_eq!(bus.fetch32(0x204), 0x3333_4444);
        assert_eq!(cpu.privilege_mode, PrivilegeMode::Supervisor);
        assert_eq!(cpu.gprs[ARM_SP], 0x5555_6666);

        cpu.step(&mut bus); // LDMIA R1, {R13, R14}^
        assert_eq!(cpu.privilege_mode, PrivilegeMode::Supervisor);
        assert_eq!(cpu.gprs[ARM_SP], 0x5555_6666);
        assert_eq!(cpu.banked_registers[0][0], 0xAAAA_BBBB);
        assert_eq!(cpu.banked_registers[0][1], 0xCCCC_DDDD);
    }

    #[cfg(feature = "jit")]
    #[test]
    fn armv3_jit_lockstep_matches_interpreter_exactly() {
        let mut bus_interp = TestBus::new(8192);
        let mut bus_jit = TestBus::new(8192);

        // Comprehensive ARMv3 program exercising ALU, shifts, flags (N/Z/C/V),
        // LDR/STR (aligned, unaligned rotation, pre/post/writeback, byte),
        // LDM/STM stack frames, BL/MOV PC,LR, MUL/MLA, conditional execution, and loop.
        let prog: &[(u32, u32)] = &[
            (0x000, 0xEA00_003E), // B 0x100
            // 0x100: setup SP = 0x1800, data ptr R4 = 0x1400
            (0x100, 0xE3A0_DA06), // MOV SP, #0x1800 (6 ROR 20 = 0x6000? wait: 6 ROR 20 = 0x6000 -> 0x1800 = 0x18 ROR 24 = rot 12 = 0xC)
            (0x104, 0xE3A0_4C14), // MOV R4, #0x1400
            (0x108, 0xE3A0_000A), // MOV R0, #10
            (0x10C, 0xE3A0_1000), // MOV R1, #0
            (0x110, 0xE3A0_2003), // MOV R2, #3
            // 0x114: loop calling helper at 0x200
            (0x114, 0xEB00_0039), // BL 0x200
            (0x118, 0xE250_0001), // SUBS R0, R0, #1
            (0x11C, 0x1AFF_FFFC), // BNE 0x114
            // Test unaligned LDR, LDRB/STRB, LSL/LSR/ASR/ROR, CMP/RSB/BIC/MVN, MUL/MLA
            (0x120, 0xE59F_5040), // LDR R5, [PC, #0x40] -> 0x168
            (0x124, 0xE584_5000), // STR R5, [R4, #0]
            (0x128, 0xE594_6001), // LDR R6, [R4, #1] (unaligned rotate by 8!)
            (0x12C, 0xE5D4_7002), // LDRB R7, [R4, #2]
            (0x130, 0xE5C4_7008), // STRB R7, [R4, #8]
            (0x134, 0xE008_0295), // MUL R8, R5, R2
            (0x138, 0xE029_1298), // MLA R9, R8, R2, R1
            (0x13C, 0xE1B0_A1A5), // MOVS R10, R5, LSR #3
            (0x140, 0xE1B0_B245), // MOVS R11, R5, ASR #4
            (0x144, 0xE075_3006), // RSBS R3, R5, R6
            (0x148, 0xE1D5_C007), // BICS R12, R5, R7
            (0x14C, 0xEAFF_FFFE), // B . (self-loop!)
            (0x168, 0x89AB_CDEF), // literal pool word
            // 0x200: helper using STMDB/LDMIA stack frame
            (0x200, 0xE92D_4030), // STMDB SP!, {R4, R5, LR}
            (0x204, 0xE081_1080), // ADD R1, R1, R0, LSL #1
            (0x208, 0xE584_1004), // STR R1, [R4, #4]! (pre-indexed writeback)
            (0x20C, 0xE8BD_8030), // LDMIA SP!, {R4, R5, PC}
        ];
        for &(addr, word) in prog {
            let fixed = if addr == 0x100 { 0xE3A0_DC18 } else { word }; // SP = 0x1800
            bus_interp.write_word(addr, fixed);
            bus_jit.write_word(addr, fixed);
        }

        let mut cpu_i = Arm7Tdmi::new_armv3();
        let mut cpu_j = Arm7Tdmi::new_armv3();
        cpu_i.reset(&mut bus_interp);
        cpu_j.reset(&mut bus_jit);

        let budget = 400;
        cpu_i.cycles = 0;
        cpu_i.next_event = budget;
        while cpu_i.cycles < budget {
            cpu_i.run_loop(&mut bus_interp);
        }

        let mut jit = Arm7Jit::new();
        assert!(jit.is_active(), "native ARMv3 JIT should be active");
        cpu_j.cycles = 0;
        cpu_j.next_event = budget;
        jit.run_armv3(&mut cpu_j, &mut bus_jit, 0x0080_0000, budget);

        assert_eq!(cpu_j.gprs, cpu_i.gprs, "GPR mismatch between ARMv3 JIT and interpreter");
        assert_eq!(cpu_j.cpsr, cpu_i.cpsr, "CPSR mismatch between ARMv3 JIT and interpreter");
        assert_eq!(bus_jit.ram, bus_interp.ram, "RAM mismatch between ARMv3 JIT and interpreter");
        assert!(jit.blocks_compiled >= 2);
        assert_eq!(jit.interp_fallbacks, 0, "all instructions in test should run natively");
    }

    #[cfg(feature = "jit")]
    #[test]
    fn armv3_jit_lockstep_shifts_overflow_ldm_stm_and_mmio() {
        struct MmioBus {
            ram: Vec<u8>,
            mmio_writes: Vec<(u32, u32)>,
        }
        impl MmioBus {
            fn new(size: usize) -> Self {
                Self { ram: vec![0; size], mmio_writes: Vec::new() }
            }
            fn write_word(&mut self, addr: u32, val: u32) {
                let i = (addr as usize) & (self.ram.len() - 4);
                self.ram[i..i + 4].copy_from_slice(&val.to_le_bytes());
            }
        }
        impl ArmBus for MmioBus {
            fn load32(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
                if address >= 0x0080_0000 {
                    return 0x1357_2468 ^ (address & 0xFFFF);
                }
                let aligned = ((address & !3) as usize) & (self.ram.len() - 4);
                let word = u32::from_le_bytes([
                    self.ram[aligned],
                    self.ram[aligned + 1],
                    self.ram[aligned + 2],
                    self.ram[aligned + 3],
                ]);
                word.rotate_right((address & 3) * 8)
            }
            fn load16(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
                let aligned = ((address & !1) as usize) & (self.ram.len() - 2);
                u32::from(u16::from_le_bytes([self.ram[aligned], self.ram[aligned + 1]]))
            }
            fn load8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, _cycles: &mut i32) -> u32 {
                let idx = (address as usize) & (self.ram.len() - 1);
                u32::from(self.ram[idx])
            }
            fn store32(
                &mut self,
                _cpu: &mut Arm7Tdmi,
                address: u32,
                value: u32,
                _cycles: &mut i32,
            ) {
                if address >= 0x0080_0000 {
                    self.mmio_writes.push((address, value));
                    return;
                }
                let aligned = ((address & !3) as usize) & (self.ram.len() - 4);
                self.ram[aligned..aligned + 4].copy_from_slice(&value.to_le_bytes());
            }
            fn store16(
                &mut self,
                _cpu: &mut Arm7Tdmi,
                address: u32,
                value: u16,
                _cycles: &mut i32,
            ) {
                let aligned = ((address & !1) as usize) & (self.ram.len() - 2);
                self.ram[aligned..aligned + 2].copy_from_slice(&value.to_le_bytes());
            }
            fn store8(&mut self, _cpu: &mut Arm7Tdmi, address: u32, value: u8, _cycles: &mut i32) {
                let idx = (address as usize) & (self.ram.len() - 1);
                self.ram[idx] = value;
            }
            fn fetch32(&self, masked_offset: u32) -> u32 {
                let i = (masked_offset as usize) & (self.ram.len() - 4);
                u32::from_le_bytes([self.ram[i], self.ram[i + 1], self.ram[i + 2], self.ram[i + 3]])
            }
            fn fetch16(&self, masked_offset: u32) -> u16 {
                let i = (masked_offset as usize) & (self.ram.len() - 2);
                u16::from_le_bytes([self.ram[i], self.ram[i + 1]])
            }
            fn set_active_region(&mut self, cpu: &mut Arm7Tdmi, _address: u32) {
                cpu.active_mask = (self.ram.len() as u32) - 4;
                cpu.active_seq_cycles32 = 0;
                cpu.active_nonseq_cycles32 = 0;
            }
            fn process_events(&mut self, cpu: &mut Arm7Tdmi) {
                cpu.next_event = cpu.cycles + 1000;
            }
            fn flat_ram_mut(&mut self) -> Option<&mut [u8]> {
                Some(&mut self.ram)
            }
        }

        let mut bus_i = MmioBus::new(8192);
        let mut bus_j = MmioBus::new(8192);
        // Exercises signed overflow (VS/VC), negative (MI/PL), LSR #32, ASR #32, ROR #5,
        // TEQ/TST/CMN/MVN/ORR/EOR, post-indexed LDR/STR, LDMIB/STMDA, forward+backward
        // direct B/BL chaining, and atomic MMIO LDR/STR fallback.
        let prog: &[(u32, u32)] = &[
            (0x000, 0xEA00_003E), // B 0x100
            (0x100, 0xE3A0_0000), // MOV R0, #0 (accumulator of condition bits)
            (0x104, 0xE3A0_1102), // MOV R1, #0x8000_0000 (2 ROR 2)
            (0x108, 0xE251_2001), // SUBS R2, R1, #1 -> 0x7FFF_FFFF (V=1, N=0, C=1, Z=0)
            (0x10C, 0x6280_0001), // ADDVS R0, R0, #1
            (0x110, 0x7280_0002), // ADDVC R0, R0, #2 (not taken)
            (0x114, 0x5280_0004), // ADDPL R0, R0, #4
            (0x118, 0x4280_0008), // ADDMI R0, R0, #8 (not taken)
            (0x11C, 0xE1B0_3021), // MOVS R3, R1, LSR #32 -> 0, C=1, V preserved!
            (0x120, 0x6280_0010), // ADDVS R0, R0, #16 (V must still be 1!)
            (0x124, 0x2280_0020), // ADDCS R0, R0, #32 (C must be 1!)
            (0x128, 0x0280_0040), // ADDEQ R0, R0, #64 (Z must be 1!)
            (0x12C, 0xE1B0_4041), // MOVS R4, R1, ASR #32 -> 0xFFFF_FFFF, C=1, N=1
            (0x130, 0x4280_0080), // ADDMI R0, R0, #128
            (0x134, 0xE194_52E2), // ORRS R5, R4, R2, ROR #5
            (0x138, 0xE135_0004), // TEQ R5, R4
            (0x13C, 0xE115_0001), // TST R5, R1
            (0x140, 0xE171_0001), // CMN R1, R1 -> 0, C=1, V=1, Z=1
            (0x144, 0xE1F0_6002), // MVNS R6, R2 -> 0x8000_0000
            // Forward BL to 0x240 (triggers cold_miss -> hot-patch direct B imm26!)
            (0x148, 0xEB00_003C), // BL 0x240
            (0x14C, 0xEB00_003B), // BL 0x240 (second call hits hot-patched B imm26!)
            // Atomic MMIO load and store at 0x0080_0010 (triggers EXIT_FALLBACK cleanly)
            (0x150, 0xE3A0_7502), // MOV R7, #0x0080_0000 (2 ROR 10)
            (0x154, 0xE597_8010), // LDR R8, [R7, #0x10] (MMIO load)
            (0x158, 0xE587_8014), // STR R8, [R7, #0x14] (MMIO store)
            // STMDA / LDMIB test on RAM buffer at 0x1600
            (0x15C, 0xE3A0_9C16), // MOV R9, #0x1600
            (0x160, 0xE829_001F), // STMDA R9!, {R0-R4}
            (0x164, 0xE9B9_07C0), // LDMIB R9!, {R6-R10}
            // Post-indexed LDR/STR with shifted register offset
            (0x168, 0xE3A0_BC15), // MOV R11, #0x1500
            (0x16C, 0xE3A0_C002), // MOV R12, #2
            (0x170, 0xE68B_810C), // STR R8, [R11], R12, LSL #2 (stores at 0x1500, R11=0x1508)
            (0x174, 0xE61B_A10C), // LDR R10, [R11], -R12, LSL #2 (loads 0x1508, R11=0x1500)
            (0x178, 0xEAFF_FFFE), // B .
            // 0x240: helper called twice
            (0x240, 0xE280_0003), // ADD R0, R0, #3
            (0x244, 0xE1A0_F00E), // MOV PC, LR
        ];
        for &(addr, word) in prog {
            bus_i.write_word(addr, word);
            bus_j.write_word(addr, word);
        }

        let mut cpu_i = Arm7Tdmi::new_armv3();
        let mut cpu_j = Arm7Tdmi::new_armv3();
        cpu_i.reset(&mut bus_i);
        cpu_j.reset(&mut bus_j);

        let budget = 250;
        cpu_i.cycles = 0;
        cpu_i.next_event = budget;
        while cpu_i.cycles < budget {
            cpu_i.run_loop(&mut bus_i);
        }

        let mut jit = Arm7Jit::new();
        assert!(jit.is_active(), "native ARMv3 JIT should be active");
        cpu_j.cycles = 0;
        cpu_j.next_event = budget;
        jit.run_armv3(&mut cpu_j, &mut bus_j, 0x0080_0000, budget);

        assert_eq!(cpu_j.gprs, cpu_i.gprs, "extended lockstep GPR mismatch");
        assert_eq!(cpu_j.cpsr, cpu_i.cpsr, "extended lockstep CPSR mismatch");
        assert_eq!(bus_j.ram, bus_i.ram, "extended lockstep RAM mismatch");
        assert_eq!(bus_j.mmio_writes, bus_i.mmio_writes, "MMIO write mismatch");
        assert_eq!(jit.interp_fallbacks, 2, "exactly 2 MMIO ops should fall back");
    }

    #[cfg(feature = "jit")]
    #[test]
    fn armv3_jit_bench_vs_interpreter() {
        let mut bus_i = TestBus::new(16_384);
        let mut bus_j = TestBus::new(16_384);

        // Realistic AICA-style inner mixing/driver loop:
        // R4 = buffer pointer (0x1000..0x1800), R0 = outer counter, R1 = inner counter,
        // exercises shifted ALU, MUL/MLA, LDR/STR, LDM/STM, and BNE hot loop.
        let prog: &[(u32, u32)] = &[
            (0x000, 0xEA00_003E), // B 0x100
            (0x100, 0xE3A0_DC20), // MOV SP, #0x2000
            (0x104, 0xE3A0_0040), // MOV R0, #64 (outer)
            (0x108, 0xE3A0_5003), // MOV R5, #3
            (0x10C, 0xE3A0_6007), // MOV R6, #7
            // 0x110: outer loop
            (0x110, 0xE3A0_4C10), // MOV R4, #0x1000
            (0x114, 0xE3A0_1080), // MOV R1, #128 (inner)
            // 0x118: inner loop
            (0x118, 0xE594_2000), // LDR R2, [R4, #0]
            (0x11C, 0xE082_2101), // ADD R2, R2, R1, LSL #2
            (0x120, 0xE023_2596), // MLA R3, R6, R5, R2
            (0x124, 0xE023_31A2), // EOR R3, R3, R2, LSR #3
            (0x128, 0xE484_3004), // STR R3, [R4], #4
            (0x12C, 0xE251_1001), // SUBS R1, R1, #1
            (0x130, 0x1AFF_FFF8), // BNE 0x118
            (0x134, 0xE250_0001), // SUBS R0, R0, #1
            (0x138, 0x1AFF_FFF4), // BNE 0x110
            (0x13C, 0xEAFF_FFFE), // B .
        ];
        for &(addr, word) in prog {
            bus_i.write_word(addr, word);
            bus_j.write_word(addr, word);
        }

        let mut cpu_i = Arm7Tdmi::new_armv3();
        let mut cpu_j = Arm7Tdmi::new_armv3();
        cpu_i.reset(&mut bus_i);
        cpu_j.reset(&mut bus_j);

        let budget = 200_000;
        let t0 = std::time::Instant::now();
        cpu_i.cycles = 0;
        cpu_i.next_event = budget;
        while cpu_i.cycles < budget {
            cpu_i.run_loop(&mut bus_i);
        }
        let dt_interp = t0.elapsed();

        let mut jit = Arm7Jit::new();
        assert!(jit.is_active());
        let t1 = std::time::Instant::now();
        cpu_j.cycles = 0;
        cpu_j.next_event = budget;
        jit.run_armv3(&mut cpu_j, &mut bus_j, 0x0080_0000, budget);
        let dt_jit = t1.elapsed();

        assert_eq!(cpu_j.gprs, cpu_i.gprs, "bench GPR mismatch");
        assert_eq!(cpu_j.cpsr, cpu_i.cpsr, "bench CPSR mismatch");
        assert_eq!(bus_j.ram, bus_i.ram, "bench RAM mismatch");
        assert_eq!(jit.interp_fallbacks, 0);
        let speedup = dt_interp.as_secs_f64() / dt_jit.as_secs_f64().max(1e-9);
        eprintln!(
            "ARMv3 bench ({budget} cycles): interp={:.3}ms, jit={:.3}ms, speedup={:.2}x",
            dt_interp.as_secs_f64() * 1000.0,
            dt_jit.as_secs_f64() * 1000.0,
            speedup
        );
    }

    #[cfg(feature = "jit")]
    #[test]
    fn armv3_jit_lockstep_all_conditions_and_smc() {
        let mut bus_i = TestBus::new(8192);
        let mut bus_j = TestBus::new(8192);

        // Test all 14 condition codes (EQ..LE) against positive, zero, negative, and overflow flags,
        // plus self-modifying code patching a helper at 0x200.
        let prog_clean: &[(u32, u32)] = &[
            (0x000, 0xEA00_003E), // B 0x100
            (0x100, 0xE3A0_0000), // MOV R0, #0
            (0x104, 0xE3A0_1005), // MOV R1, #5
            (0x108, 0xE351_0003), // CMP R1, #3
            (0x10C, 0x0280_0001), // ADDEQ
            (0x110, 0x1280_0002), // ADDNE
            (0x114, 0x2280_0004), // ADDCS
            (0x118, 0x3280_0008), // ADDCC
            (0x11C, 0x8280_0010), // ADDHI
            (0x120, 0x9280_0020), // ADDLS
            (0x124, 0xA280_0040), // ADDGE
            (0x128, 0xB280_0080), // ADDLT
            (0x12C, 0xC280_0C01), // ADDGT
            (0x130, 0xD280_0C02), // ADDLE
            (0x134, 0xE3A0_2003), // MOV R2, #3
            (0x138, 0xE152_0001), // CMP R2, R1
            (0x13C, 0xB280_0C04), // ADDLT
            (0x140, 0xD280_0C08), // ADDLE
            (0x144, 0xC280_0C10), // ADDGT
            (0x148, 0x9280_0C20), // ADDLS
            (0x14C, 0xE3A0_3000), // MOV R3, #0
            (0x150, 0xE3A0_5C02), // MOV R5, #0x200
            (0x154, 0xEB00_0029), // BL 0x200
            (0x158, 0xE59F_4010), // LDR R4, [PC, #0x10] -> 0x170
            (0x15C, 0xE585_4000), // STR R4, [R5] -> patches 0x200!
            (0x160, 0xEB00_0026), // BL 0x200 -> runs patched instruction!
            (0x164, 0xEAFF_FFFE), // B .
            (0x170, 0xE283_3007), // ADD R3, R3, #7
            (0x200, 0xE283_3001), // ADD R3, R3, #1
            (0x204, 0xE1A0_F00E), // MOV PC, LR
        ];
        for &(addr, word) in prog_clean {
            bus_i.write_word(addr, word);
            bus_j.write_word(addr, word);
        }

        let mut cpu_i = Arm7Tdmi::new_armv3();
        let mut cpu_j = Arm7Tdmi::new_armv3();
        cpu_i.reset(&mut bus_i);
        cpu_j.reset(&mut bus_j);

        let budget = 200;
        cpu_i.cycles = 0;
        cpu_i.next_event = budget;
        while cpu_i.cycles < budget {
            cpu_i.run_loop(&mut bus_i);
        }

        let mut jit = Arm7Jit::new();
        cpu_j.cycles = 0;
        cpu_j.next_event = budget;
        jit.run_armv3(&mut cpu_j, &mut bus_j, 0x0080_0000, budget);

        assert_eq!(cpu_j.gprs, cpu_i.gprs, "condition/SMC GPR mismatch");
        assert_eq!(cpu_j.cpsr, cpu_i.cpsr, "condition/SMC CPSR mismatch");
        assert_eq!(cpu_j.gprs[3], 8, "SMC patch should yield 1 + 7 = 8");
        assert_eq!(jit.smc_invalidations, 1, "exact-word SMC must trigger once");
    }
}
