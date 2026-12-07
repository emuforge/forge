//! The ARM7TDMI (ARMv4T) processor, ported from mGBA (MPL-2.0).
//!
//! Derived from mGBA (`src/arm/arm.c`, `src/arm/isa-arm.c`, `src/arm/isa-thumb.c`, and
//! `include/mgba/internal/arm/*`) at commit `c0cc8c24d12c43e1a5b36ff1aee52de10ba0dcc0`.
//!
//! Copyright (c) 2013-2024 Jeffrey Pfau
//! This Source Code Form is subject to the terms of the Mozilla Public
//! License, v. 2.0. If a copy of the MPL was not distributed with this
//! file, You can obtain one at http://mozilla.org/MPL/2.0/.
#![forbid(unsafe_code)]

mod arm;
mod state;
mod thumb;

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
            active_mask: 0,
            active_seq_cycles32: 0,
            active_seq_cycles16: 0,
            active_nonseq_cycles32: 0,
            active_nonseq_cycles16: 0,
        }
    }

    /// Reset the CPU to System mode at address 0, fill the ARM prefetch pipeline, and call
    /// [`ArmBus::on_reset`].
    pub fn reset<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        self.gprs = [0; 16];
        self.banked_registers = [[0; 7]; 6];
        self.banked_spsrs = [0; 6];

        self.privilege_mode = PrivilegeMode::System;
        self.cpsr = Psr(PrivilegeMode::System as u32);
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
        if mode == self.execution_mode {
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
        let mode = if self.cpsr.thumb() { ExecutionMode::Thumb } else { ExecutionMode::Arm };
        self.set_mode(mode);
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
