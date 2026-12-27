//! Pure-Rust AArch64 basic-block JIT for ARMv3 (ARM7DI, 32-bit ARM mode only).
//!
//! Designed for flat RAM + MMIO machines such as the Dreamcast Yamaha AICA
//! sound CPU (2 MiB Wave RAM at `0x0000_0000..0x001F_FFFF`, registers at
//! `0x0080_0000..0x0080_7FFF`). Exploits AArch64's native ARM heritage:
//! - 1:1 native `NZCV` flags (`ADDS`/`SUBS`/`ANDS`/`BICS` + `MRS`/`MSR NZCV`
//!   + native `B.<cond>` across all 14 ARM condition codes)
//! - 1:1 native shifted-register operands (`LSL`/`LSR`/`ASR`/`ROR` folded
//!   directly into AArch64 ALU and address-generation instructions)
//! - Direct `B imm26` static block chaining with hot-patching via
//!   `forge_jit_memory::CodeMemory` (`MAP_JIT` on Apple Silicon macOS,
//!   dual-mapped `memfd_create` + `CTR_EL0` cache sync on Linux/Android ARM64)
//! - Exact 1-bit-per-word SMC bitmap check (`UBFX` + `LDRB` + `LSRV` + `TBNZ`)
//!   and atomic `EXIT_FALLBACK` before any mutation on MMIO/SPSR/system opcodes.

#![allow(unsafe_code)]

use std::collections::HashMap;
use std::fmt;

use forge_jit_memory::CodeMemory;

use crate::{ARM_PC, Arm7Tdmi, ArmArch, ArmBus, ExecutionMode, WORD_SIZE_ARM};

/// Size of the JIT code buffer (2 MiB fits well within AArch64 `B imm26` +/-128 MiB range).
const CODE_BUF_SIZE: usize = 2 * 1024 * 1024;
/// Direct-mapped block dispatch table entries (power of two; 65536 * 16B = 1 MiB).
const DISPATCH_LEN: usize = 65_536;
const DISPATCH_MASK: u32 = (DISPATCH_LEN as u32) - 1;
/// Maximum ARM instructions compiled into one basic block.
const MAX_BLOCK_INSTRS: usize = 64;
/// Exact 1-bit-per-ARM-word SMC bitmap covering up to 2 MiB (`2 MiB / 4 / 8 = 64 KiB`).
const SMC_BITMAP_BYTES: usize = 65_536;
const SMC_BITMAP_WORDS_MASK: u32 = (SMC_BITMAP_BYTES as u32) * 8 - 1;

const EXIT_BUDGET: u32 = 0;
const EXIT_UNCOMPILED: u32 = 1;
const EXIT_FALLBACK: u32 = 2;
const EXIT_SMC: u32 = 3;

/// Direct-mapped dispatch table slot (16 bytes, tag-checked on exact PC).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchEntry {
    pc: u32,
    _pad: u32,
    code: *const u8,
}

impl Default for DispatchEntry {
    fn default() -> Self {
        Self { pc: u32::MAX, _pad: 0, code: std::ptr::null() }
    }
}

/// Shared execution context passed in `X19` to compiled ARMv3 native blocks.
#[repr(C)]
struct ArmJitCtx {
    /// ARM general-purpose registers `R0..=R15` (offsets `0..64`).
    gprs: [u32; 16],
    /// CPSR raw value (offset `64`).
    cpsr: u32,
    /// Cycle counter (offset `68`).
    cycles: i32,
    /// Target cycle budget (offset `72`).
    next_event: i32,
    /// RAM size mask (`ram.len() - 1`, e.g. `0x001F_FFFF`, offset `76`).
    ram_mask: u32,
    /// Start of MMIO / non-RAM address space (e.g. `0x0080_0000`, offset `80`).
    io_base: u32,
    /// Exit instruction PC (offset `84`).
    exit_pc: u32,
    /// Exit reason code (offset `88`).
    exit_reason: u32,
    /// Padding to align pointers to 8 bytes (offset `92`).
    _pad: u32,
    /// Base pointer to flat ARM RAM (offset `96`).
    ram_ptr: *mut u8,
    /// Base pointer to `DispatchEntry` array (offset `104`).
    dispatch_ptr: *const DispatchEntry,
    /// Base pointer to 64 KiB exact 1-bit-per-word SMC bitmap (offset `112`).
    code_pages_ptr: *const u8,
}

const OFF_CPSR: u32 = 64;
const OFF_CYCLES: u32 = 68;
const OFF_NEXT_EVENT: u32 = 72;
const OFF_IO_BASE: u32 = 80;
const OFF_EXIT_PC: u32 = 84;
const OFF_EXIT_REASON: u32 = 88;
const OFF_RAM_PTR: u32 = 96;
const OFF_DISPATCH_PTR: u32 = 104;
const OFF_CODE_PAGES_PTR: u32 = 112;

/// Native AArch64 ARMv3 JIT state (non-persistent cache; safe to drop/recreate).
pub struct Arm7Jit {
    mem: Option<CodeMemory>,
    enter_fn: *const u8,
    exit_stub: *const u8,
    dispatch_stub: *const u8,
    dispatch: Vec<DispatchEntry>,
    code_bitmap: Box<[u8; SMC_BITMAP_BYTES]>,
    pending_links: HashMap<u32, Vec<*const u8>>,
    ctx: ArmJitCtx,
    /// Total compiled ARMv3 blocks since last reset/invalidation.
    pub blocks_compiled: u64,
    /// Total interpreter fallbacks executed.
    pub interp_fallbacks: u64,
    /// Total self-modifying code invalidations.
    pub smc_invalidations: u64,
}

// SAFETY: `CodeMemory` is `Send`, and the raw pointers inside `Arm7Jit` point exclusively
// into `self.mem` or are refreshed on every `run_armv3` call before entering JIT code.
unsafe impl Send for Arm7Jit {}

impl fmt::Debug for Arm7Jit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Arm7Jit")
            .field("active", &self.mem.is_some())
            .field("blocks_compiled", &self.blocks_compiled)
            .field("interp_fallbacks", &self.interp_fallbacks)
            .field("smc_invalidations", &self.smc_invalidations)
            .finish()
    }
}

impl Clone for Arm7Jit {
    fn clone(&self) -> Self {
        Self::new()
    }
}

impl Default for Arm7Jit {
    fn default() -> Self {
        Self::new()
    }
}

impl Arm7Jit {
    /// Creates a new AArch64 ARMv3 JIT instance, falling back gracefully to interpreter
    /// mode if W^X JIT memory allocation fails.
    #[must_use]
    pub fn new() -> Self {
        let mut jit = Self {
            mem: CodeMemory::new(CODE_BUF_SIZE).ok(),
            enter_fn: std::ptr::null(),
            exit_stub: std::ptr::null(),
            dispatch_stub: std::ptr::null(),
            dispatch: vec![DispatchEntry::default(); DISPATCH_LEN],
            code_bitmap: Box::new([0u8; SMC_BITMAP_BYTES]),
            pending_links: HashMap::new(),
            ctx: ArmJitCtx {
                gprs: [0; 16],
                cpsr: 0,
                cycles: 0,
                next_event: 0,
                ram_mask: 0,
                io_base: 0,
                exit_pc: 0,
                exit_reason: 0,
                _pad: 0,
                ram_ptr: std::ptr::null_mut(),
                dispatch_ptr: std::ptr::null(),
                code_pages_ptr: std::ptr::null(),
            },
            blocks_compiled: 0,
            interp_fallbacks: 0,
            smc_invalidations: 0,
        };
        jit.emit_trampolines();
        jit
    }

    /// Returns `true` when native AArch64 JIT execution is active.
    #[inline]
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.mem.is_some() && !self.enter_fn.is_null()
    }

    /// Drops all compiled blocks, clears pending chain links, and resets the SMC word bitmap.
    pub fn invalidate_all(&mut self) {
        self.dispatch.fill(DispatchEntry::default());
        self.code_bitmap.fill(0);
        self.pending_links.clear();
        if let Some(mem) = self.mem.as_mut() {
            mem.reset();
        }
        self.enter_fn = std::ptr::null();
        self.exit_stub = std::ptr::null();
        self.dispatch_stub = std::ptr::null();
        self.emit_trampolines();
    }

    /// Checks whether a host write to `[addr, addr + len)` overlaps any compiled ARM7
    /// instruction word, invalidating the cache only when necessary.
    #[inline]
    pub fn invalidate_range(&mut self, addr: u32, len: u32, ram_mask: u32) {
        if len == 0 || !self.is_active() {
            return;
        }
        let start = addr & ram_mask;
        let end = start.saturating_add(len.saturating_sub(1)).min(ram_mask);
        let w0 = (start >> 2) & SMC_BITMAP_WORDS_MASK;
        let w1 = (end >> 2) & SMC_BITMAP_WORDS_MASK;
        for w in w0..=w1 {
            if (self.code_bitmap[(w >> 3) as usize] & (1u8 << (w & 7))) != 0 {
                self.smc_invalidations += 1;
                self.invalidate_all();
                return;
            }
        }
    }

    /// Emits `exit_stub`, `enter_fn`, and `dispatch_stub` at the base of `CodeMemory`.
    ///
    /// Callee-saved register assignment (AAPCS64; `X18` is never touched):
    /// - `X19`: `ctx: *mut ArmJitCtx`
    /// - `X20`: `ram_ptr: *mut u8`
    /// - `X21`: `dispatch_ptr: *const DispatchEntry`
    /// - `X22`: `code_bitmap_ptr: *const u8`
    /// - `W23`: live `cycles: i32`
    /// - `W24`: live `next_event: i32`
    /// - `W25`: live `cpsr: u32`
    /// - `W26`: live `io_base: u32`
    fn emit_trampolines(&mut self) {
        let Some(mem) = self.mem.as_mut() else {
            return;
        };

        // 1. exit_stub: W0 = exit_pc, W1 = exit_reason
        let mut a = A64Asm::new(mem.next());
        a.str_w_imm(REG_CPSR, REG_CTX, OFF_CPSR);
        a.str_w_imm(REG_CYCLES, REG_CTX, OFF_CYCLES);
        a.str_w_imm(0, REG_CTX, OFF_EXIT_PC);
        a.str_w_imm(1, REG_CTX, OFF_EXIT_REASON);
        a.ldp_x_off(25, 26, SP, 64);
        a.ldp_x_off(23, 24, SP, 48);
        a.ldp_x_off(21, 22, SP, 32);
        a.ldp_x_off(19, 20, SP, 16);
        a.ldp_x_post(29, 30, SP, 80);
        a.ret();
        let Some(exit_ptr) = mem.push_words(&a.buf) else {
            self.mem = None;
            return;
        };
        self.exit_stub = exit_ptr;

        // 2. enter_fn(x0 = ctx, x1 = block_ptr)
        let mut a = A64Asm::new(mem.next());
        a.stp_x_pre(29, 30, SP, -80);
        a.add_x_imm12(29, SP, 0);
        a.stp_x_off(19, 20, SP, 16);
        a.stp_x_off(21, 22, SP, 32);
        a.stp_x_off(23, 24, SP, 48);
        a.stp_x_off(25, 26, SP, 64);
        a.mov_x(REG_CTX, 0);
        a.ldr_x_imm(REG_RAM, REG_CTX, OFF_RAM_PTR);
        a.ldr_x_imm(REG_DISP, REG_CTX, OFF_DISPATCH_PTR);
        a.ldr_x_imm(REG_SMC, REG_CTX, OFF_CODE_PAGES_PTR);
        a.ldr_w_imm(REG_CYCLES, REG_CTX, OFF_CYCLES);
        a.ldr_w_imm(REG_LIMIT, REG_CTX, OFF_NEXT_EVENT);
        a.ldr_w_imm(REG_CPSR, REG_CTX, OFF_CPSR);
        a.ldr_w_imm(REG_IO_BASE, REG_CTX, OFF_IO_BASE);
        a.br(1);
        let Some(enter_ptr) = mem.push_words(&a.buf) else {
            self.mem = None;
            return;
        };
        self.enter_fn = enter_ptr;

        // 3. dispatch_stub: W0 = target_pc (4-byte aligned)
        let mut a = A64Asm::new(mem.next());
        a.cmp_w_reg(REG_CYCLES, REG_LIMIT);
        let jge_budget = a.b_cond_placeholder(CC_GE);
        // slot = (w0 >> 2) & 0xFFFF; entry = X21 + (X2 << 4)
        a.ubfx_w(2, 0, 2, 16);
        a.add_x_lsl(3, REG_DISP, 2, 4);
        a.ldr_w_imm(4, 3, 0);
        a.cmp_w_reg(4, 0);
        let jne_uncompiled = a.b_cond_placeholder(CC_NE);
        a.ldr_x_imm(5, 3, 8);
        a.br(5);

        let budget_pos = a.pos();
        a.patch_b_cond(jge_budget, budget_pos);
        a.mov_w_imm(1, EXIT_BUDGET);
        a.b_abs(exit_ptr);

        let uncomp_pos = a.pos();
        a.patch_b_cond(jne_uncompiled, uncomp_pos);
        a.mov_w_imm(1, EXIT_UNCOMPILED);
        a.b_abs(exit_ptr);

        let Some(disp_ptr) = mem.push_words(&a.buf) else {
            self.mem = None;
            return;
        };
        self.dispatch_stub = disp_ptr;
    }

    /// Runs ARMv3 (`ArmArch::Armv3`) instructions natively on AArch64 until
    /// `cpu.cycles >= target_cycles` or `bus` shortens `cpu.next_event` (e.g. ARM reset).
    pub fn run_armv3<B: ArmBus + ?Sized>(
        &mut self,
        cpu: &mut Arm7Tdmi,
        bus: &mut B,
        io_base: u32,
        target_cycles: i32,
    ) {
        let ram_len = match bus.flat_ram_mut() {
            Some(ram) => ram.len(),
            None => 0,
        };
        if !self.is_active()
            || cpu.arch != ArmArch::Armv3
            || cpu.execution_mode != ExecutionMode::Arm
            || !ram_len.is_power_of_two()
            || ram_len < 4096
        {
            while cpu.cycles < target_cycles && cpu.next_event > cpu.cycles {
                cpu.run_loop(bus);
            }
            return;
        }

        let ram_mask = (ram_len as u32) - 1;
        let fetch_mask = ram_mask & !3;

        // Current instruction PC at head of ARM pipeline (`gprs[15] - 4`).
        let mut pc = cpu.gprs[ARM_PC].wrapping_sub(WORD_SIZE_ARM) & !3;

        while cpu.cycles < target_cycles && cpu.next_event > cpu.cycles {
            let exit_reason = {
                let Some(wave_ram) = bus.flat_ram_mut() else {
                    break;
                };
                // Ensure target block is compiled.
                let slot = ((pc >> 2) & DISPATCH_MASK) as usize;
                let entry_ptr =
                    if self.dispatch[slot].pc == pc && !self.dispatch[slot].code.is_null() {
                        self.dispatch[slot].code
                    } else {
                        match self.compile_block(pc, wave_ram, fetch_mask, ram_mask, io_base) {
                            Some(ptr) => ptr,
                            None => {
                                self.invalidate_all();
                                let Some(ptr) =
                                    self.compile_block(pc, wave_ram, fetch_mask, ram_mask, io_base)
                                else {
                                    break;
                                };
                                ptr
                            }
                        }
                    };

                let slice_limit = cpu.next_event.min(target_cycles);
                self.ctx.gprs = cpu.gprs;
                self.ctx.cpsr = cpu.cpsr.0;
                self.ctx.cycles = cpu.cycles;
                self.ctx.next_event = slice_limit;
                self.ctx.ram_mask = ram_mask;
                self.ctx.io_base = io_base;
                self.ctx.exit_pc = pc;
                self.ctx.exit_reason = EXIT_BUDGET;
                self.ctx.ram_ptr = wave_ram.as_mut_ptr();
                self.ctx.dispatch_ptr = self.dispatch.as_ptr();
                self.ctx.code_pages_ptr = self.code_bitmap.as_ptr();

                // SAFETY: `enter_fn` and `entry_ptr` were emitted by this `Arm7Jit` into live
                // executable `CodeMemory`, follow the AAPCS64 `extern "C"` calling convention,
                // never touch platform register `X18`, and only access `self.ctx`, `wave_ram`
                // (masked by `ram_mask`), `self.dispatch`, and `self.code_bitmap`.
                unsafe {
                    let func: extern "C" fn(*mut ArmJitCtx, *const u8) =
                        std::mem::transmute(self.enter_fn);
                    func(&mut self.ctx, entry_ptr);
                }

                cpu.gprs = self.ctx.gprs;
                cpu.cpsr.0 = self.ctx.cpsr;
                cpu.cycles = self.ctx.cycles;
                pc = self.ctx.exit_pc & !3;
                let reason = self.ctx.exit_reason;
                if reason != EXIT_UNCOMPILED {
                    sync_arm_pipeline(cpu, wave_ram, pc, fetch_mask);
                }
                reason
            };

            match exit_reason {
                EXIT_UNCOMPILED => {
                    // Loop around and compile `pc`.
                }
                EXIT_BUDGET => {
                    bus.process_events(cpu);
                    pc = cpu.gprs[ARM_PC].wrapping_sub(WORD_SIZE_ARM) & !3;
                }
                EXIT_SMC => {
                    self.smc_invalidations += 1;
                    self.invalidate_all();
                    self.interp_fallbacks += 1;
                    cpu.arm_step(bus);
                    if cpu.cycles >= cpu.next_event {
                        bus.process_events(cpu);
                    }
                    pc = cpu.gprs[ARM_PC].wrapping_sub(WORD_SIZE_ARM) & !3;
                }
                _ => {
                    // EXIT_FALLBACK: execute 1 exact instruction via interpreter.
                    self.interp_fallbacks += 1;
                    cpu.arm_step(bus);
                    if cpu.cycles >= cpu.next_event {
                        bus.process_events(cpu);
                    }
                    pc = cpu.gprs[ARM_PC].wrapping_sub(WORD_SIZE_ARM) & !3;
                }
            }
        }

        // Keep `Arm7Tdmi` prefetch pipeline coherent upon leaving `run_armv3`.
        if let Some(wave_ram) = bus.flat_ram_mut() {
            sync_arm_pipeline(cpu, wave_ram, pc, fetch_mask);
        }
    }

    /// Compiles one ARMv3 basic block starting at `start_pc`.
    fn compile_block(
        &mut self,
        start_pc: u32,
        wave_ram: &[u8],
        fetch_mask: u32,
        ram_mask: u32,
        io_base: u32,
    ) -> Option<*const u8> {
        let block_base = self.mem.as_ref()?.next();
        let exit_stub = self.exit_stub;
        let dispatch_stub = self.dispatch_stub;
        let mut a = A64Asm::new(block_base);
        let mut cold_stubs: Vec<ColdStub> = Vec::new();
        let mut new_pending_links: Vec<(usize, u32)> = Vec::new();

        let mut pc = start_pc;
        let mut pending_cycles: i32 = 0;
        let mut nzcv_live = false;

        for step_idx in 0..MAX_BLOCK_INSTRS {
            if step_idx > 0 && (pc & 0xFFC) == 0 {
                // Stop cleanly at 4 KiB page boundary.
                if pending_cycles > 0 {
                    a.add_w_imm12(REG_CYCLES, REG_CYCLES, pending_cycles as u32);
                }
                a.mov_w_imm(0, pc);
                a.b_abs(dispatch_stub);
                break;
            }

            // Mark this exact ARM instruction word in the 1-bit-per-word SMC bitmap.
            let word_idx = ((pc & ram_mask) >> 2) & SMC_BITMAP_WORDS_MASK;
            self.code_bitmap[(word_idx >> 3) as usize] |= 1u8 << (word_idx & 7);

            let idx = (pc & fetch_mask) as usize;
            let opcode = u32::from_le_bytes([
                wave_ram[idx],
                wave_ram[idx + 1],
                wave_ram[idx + 2],
                wave_ram[idx + 3],
            ]);
            let cond = opcode >> 28;
            let next_pc = pc.wrapping_add(WORD_SIZE_ARM);

            // Never-executed condition (`NV = 0xF`): 1 cycle NOP.
            if cond == 0xF {
                pending_cycles += 1;
                pc = next_pc;
                continue;
            }

            let kind = decode_jit_op(opcode, pc);

            // Fast unconditional self-loop (`B .`, `0xEAFF_FFFE`): skip straight to `next_event`!
            if cond == 0xE
                && let JitOp::Branch { link: false, target } = kind
                && target == pc
            {
                a.mov_w(REG_CYCLES, REG_LIMIT);
                a.mov_w_imm(0, pc);
                a.mov_w_imm(1, EXIT_BUDGET);
                a.b_abs(exit_stub);
                break;
            }

            if matches!(kind, JitOp::Fallback) {
                if pending_cycles > 0 {
                    a.add_w_imm12(REG_CYCLES, REG_CYCLES, pending_cycles as u32);
                }
                a.mov_w_imm(0, pc);
                a.mov_w_imm(1, EXIT_FALLBACK);
                a.b_abs(exit_stub);
                break;
            }

            let can_exit =
                matches!(kind, JitOp::LdrStr { .. } | JitOp::LdmStm { .. } | JitOp::Branch { .. })
                    || (cond != 0xE);
            if can_exit && pending_cycles > 0 {
                a.add_w_imm12(REG_CYCLES, REG_CYCLES, pending_cycles as u32);
                pending_cycles = 0;
            }

            // Emit native AArch64 `B.<inv_cond>` condition check (`cond != 0xE`).
            let skip_jcc = if cond != 0xE {
                if !nzcv_live {
                    a.msr_nzcv(REG_CPSR);
                    nzcv_live = true;
                }
                Some(a.b_cond_placeholder((cond ^ 1) & 0xF))
            } else {
                None
            };

            let mut ended_block = false;
            let mut body_always_branches = false;
            let mut body_touched_pstate = false;

            match kind {
                JitOp::Branch { link, target } => {
                    if link {
                        a.mov_w_imm(0, next_pc);
                        a.str_w_imm(0, REG_CTX, 14 * 4);
                    }
                    a.add_w_imm12(REG_CYCLES, REG_CYCLES, 3);
                    a.cmp_w_reg(REG_CYCLES, REG_LIMIT);
                    let budget_br = a.b_cond_placeholder(CC_GE);
                    cold_stubs.push(ColdStub::BudgetExit { site: budget_br, target_pc: target });

                    // Direct `B imm26` static block chaining!
                    let direct_target = if target == start_pc {
                        Some(block_base)
                    } else {
                        let tslot = ((target >> 2) & DISPATCH_MASK) as usize;
                        if self.dispatch[tslot].pc == target && !self.dispatch[tslot].code.is_null()
                        {
                            Some(self.dispatch[tslot].code)
                        } else {
                            None
                        }
                    };
                    if let Some(target_code) = direct_target {
                        a.b_abs(target_code);
                    } else {
                        let patch_site = a.b_placeholder();
                        cold_stubs
                            .push(ColdStub::ColdDispatch { site: patch_site, target_pc: target });
                        new_pending_links.push((patch_site, target));
                    }

                    body_always_branches = true;
                    body_touched_pstate = true;
                    if cond == 0xE {
                        ended_block = true;
                    }
                }
                JitOp::Alu { alu_op, set_flags, rn, rd, op2 } => {
                    let exact_nzcv = emit_alu(&mut a, pc, alu_op, set_flags, rn, rd, op2);
                    if set_flags {
                        body_touched_pstate = true;
                        nzcv_live = exact_nzcv;
                    }
                    if rd == 15 && !matches!(alu_op, 8..=11) {
                        a.and_w_imm_or_tmp(0, 0, !3u32, 1);
                        a.add_w_imm12(REG_CYCLES, REG_CYCLES, 3);
                        a.b_abs(dispatch_stub);
                        body_always_branches = true;
                        if cond == 0xE {
                            ended_block = true;
                        }
                    } else if cond != 0xE {
                        a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
                    } else {
                        pending_cycles += 1;
                    }
                }
                JitOp::LdrStr { is_store, is_byte, pre, up, wb, rn, rd, off } => {
                    let touched = emit_ldr_str(
                        &mut a,
                        pc,
                        is_store,
                        is_byte,
                        pre,
                        up,
                        wb,
                        rn,
                        rd,
                        off,
                        ram_mask,
                        io_base,
                        dispatch_stub,
                        &mut cold_stubs,
                    );
                    if touched {
                        body_touched_pstate = true;
                    }
                    if !is_store && rd == 15 {
                        body_always_branches = true;
                        if cond == 0xE {
                            ended_block = true;
                        }
                    } else {
                        a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
                    }
                }
                JitOp::LdmStm { is_load, pre, up, wb, rn, mask } => {
                    emit_ldm_stm(
                        &mut a,
                        pc,
                        is_load,
                        pre,
                        up,
                        wb,
                        rn,
                        mask,
                        ram_mask,
                        io_base,
                        dispatch_stub,
                        &mut cold_stubs,
                    );
                    body_touched_pstate = true;
                    if is_load && (mask & 0x8000) != 0 {
                        body_always_branches = true;
                        if cond == 0xE {
                            ended_block = true;
                        }
                    } else {
                        a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
                    }
                }
                JitOp::Mul { accumulate, rd, rn, rs, rm } => {
                    a.ldr_w_imm(0, REG_CTX, u32::from(rm) * 4);
                    a.ldr_w_imm(1, REG_CTX, u32::from(rs) * 4);
                    if accumulate {
                        a.ldr_w_imm(2, REG_CTX, u32::from(rn) * 4);
                        a.madd_w(0, 0, 1, 2);
                    } else {
                        a.madd_w(0, 0, 1, WZR);
                    }
                    a.str_w_imm(0, REG_CTX, u32::from(rd) * 4);
                    emit_smul_cycles(&mut a, 1, if accumulate { 2 } else { 1 });
                    body_touched_pstate = true;
                }
                JitOp::Fallback => unreachable!(),
            }

            if let Some(jcc_pos) = skip_jcc {
                if body_always_branches {
                    // Taken path never falls through: `not_taken` lands right here.
                    let not_taken_pos = a.pos();
                    a.patch_b_cond(jcc_pos, not_taken_pos);
                    a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
                    // On the not-taken path, PSTATE was never modified!
                } else {
                    let jmp_done = a.b_placeholder();
                    let not_taken_pos = a.pos();
                    a.patch_b_cond(jcc_pos, not_taken_pos);
                    a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
                    let after_pos = a.pos();
                    a.patch_b(jmp_done, after_pos);
                    if body_touched_pstate {
                        nzcv_live = false;
                    }
                }
            } else if body_touched_pstate && !matches!(kind, JitOp::Alu { set_flags: true, .. }) {
                nzcv_live = false;
            }

            if ended_block {
                break;
            }

            pc = next_pc;
            if step_idx + 1 == MAX_BLOCK_INSTRS {
                if pending_cycles > 0 {
                    a.add_w_imm12(REG_CYCLES, REG_CYCLES, pending_cycles as u32);
                }
                a.mov_w_imm(0, pc);
                a.b_abs(dispatch_stub);
            }
        }

        // Emit out-of-line cold stubs at the tail of the block so hot paths stay straight-line.
        for stub in cold_stubs {
            let stub_pos = a.pos();
            match stub {
                ColdStub::BudgetExit { site, target_pc } => {
                    a.patch_b_cond(site, stub_pos);
                    a.mov_w_imm(0, target_pc);
                    a.mov_w_imm(1, EXIT_BUDGET);
                    a.b_abs(exit_stub);
                }
                ColdStub::ColdDispatch { site, target_pc } => {
                    a.patch_b(site, stub_pos);
                    a.mov_w_imm(0, target_pc);
                    a.b_abs(dispatch_stub);
                }
                ColdStub::MmioExit { site, pc: instr_pc } => {
                    a.patch_b_cond(site, stub_pos);
                    a.mov_w_imm(0, instr_pc);
                    a.mov_w_imm(1, EXIT_FALLBACK);
                    a.b_abs(exit_stub);
                }
                ColdStub::SmcExit { sites, pc: instr_pc } => {
                    for s in sites {
                        a.patch_tbnz(s, stub_pos);
                    }
                    a.mov_w_imm(0, instr_pc);
                    a.mov_w_imm(1, EXIT_SMC);
                    a.b_abs(exit_stub);
                }
            }
        }

        let mem = self.mem.as_mut()?;
        let code_ptr = mem.push_words(&a.buf)?;
        debug_assert_eq!(code_ptr, block_base);

        // Register pending outgoing direct-branch sites to patch when their target compiles.
        for (word_idx, target_pc) in new_pending_links {
            // SAFETY: `word_idx * 4` is strictly inside the block we just pushed into `mem`.
            let site_ptr = unsafe { code_ptr.add(word_idx * 4) };
            self.pending_links.entry(target_pc).or_default().push(site_ptr);
        }

        // Hot-patch any earlier blocks waiting for `start_pc` to become live!
        if let Some(sites) = self.pending_links.remove(&start_pc) {
            for site_ptr in sites {
                if let Some(word) = encode_b_abs(site_ptr, code_ptr) {
                    // SAFETY: `site_ptr` is an earlier `B cold_miss` inside live `CodeMemory`,
                    // and no JIT code is executing on any thread during `compile_block`.
                    unsafe {
                        mem.patch_words(site_ptr, &[word]);
                    }
                }
            }
        }

        let slot = ((start_pc >> 2) & DISPATCH_MASK) as usize;
        self.dispatch[slot] = DispatchEntry { pc: start_pc, _pad: 0, code: code_ptr };
        self.blocks_compiled += 1;
        Some(code_ptr)
    }
}

enum ColdStub {
    BudgetExit { site: usize, target_pc: u32 },
    ColdDispatch { site: usize, target_pc: u32 },
    MmioExit { site: usize, pc: u32 },
    SmcExit { sites: Vec<usize>, pc: u32 },
}

/// Synchronizes `Arm7Tdmi::prefetch` and `gprs[15] = pc + 4` without charging cycles.
#[inline]
fn sync_arm_pipeline(cpu: &mut Arm7Tdmi, wave_ram: &[u8], pc: u32, fetch_mask: u32) {
    let i0 = (pc & fetch_mask) as usize;
    let i1 = (pc.wrapping_add(WORD_SIZE_ARM) & fetch_mask) as usize;
    cpu.prefetch[0] =
        u32::from_le_bytes([wave_ram[i0], wave_ram[i0 + 1], wave_ram[i0 + 2], wave_ram[i0 + 3]]);
    cpu.prefetch[1] =
        u32::from_le_bytes([wave_ram[i1], wave_ram[i1 + 1], wave_ram[i1 + 2], wave_ram[i1 + 3]]);
    cpu.gprs[ARM_PC] = pc.wrapping_add(WORD_SIZE_ARM);
    cpu.active_mask = fetch_mask;
}

#[derive(Clone, Copy)]
enum AluOp2 {
    Imm { val: u32, carry: Option<bool> },
    RegImmShift { rm: u8, shift_type: u8, shift_imm: u8 },
}

#[derive(Clone, Copy)]
enum LdrOffset {
    Imm(u32),
    RegShift { rm: u8, shift_type: u8, shift_imm: u8 },
}

#[derive(Clone, Copy)]
enum JitOp {
    Branch {
        link: bool,
        target: u32,
    },
    Alu {
        alu_op: u8,
        set_flags: bool,
        rn: u8,
        rd: u8,
        op2: AluOp2,
    },
    LdrStr {
        is_store: bool,
        is_byte: bool,
        pre: bool,
        up: bool,
        wb: bool,
        rn: u8,
        rd: u8,
        off: LdrOffset,
    },
    LdmStm {
        is_load: bool,
        pre: bool,
        up: bool,
        wb: bool,
        rn: u8,
        mask: u16,
    },
    Mul {
        accumulate: bool,
        rd: u8,
        rn: u8,
        rs: u8,
        rm: u8,
    },
    Fallback,
}

fn decode_jit_op(opcode: u32, pc: u32) -> JitOp {
    let bits27_25 = (opcode >> 25) & 7;
    match bits27_25 {
        // B / BL
        5 => {
            let link = (opcode & (1 << 24)) != 0;
            let off = (((opcode << 8) as i32) >> 6) as u32;
            let target = pc.wrapping_add(8).wrapping_add(off) & !3;
            JitOp::Branch { link, target }
        }
        // Data processing: immediate (bits 27:25 = 001) or register + imm shift (000)
        0 | 1 => {
            let is_imm = bits27_25 == 1;
            if !is_imm {
                let bit4 = (opcode >> 4) & 1;
                if bit4 != 0 {
                    // Multiply (`bits 27:22 == 0, bits 7:4 == 1001`)
                    if (opcode & 0x0FC0_00F0) == 0x0000_0090 {
                        let set_flags = (opcode & (1 << 20)) != 0;
                        let accumulate = (opcode & (1 << 21)) != 0;
                        let rd = ((opcode >> 16) & 0xF) as u8;
                        let rn = ((opcode >> 12) & 0xF) as u8;
                        let rs = ((opcode >> 8) & 0xF) as u8;
                        let rm = (opcode & 0xF) as u8;
                        if !set_flags && rd != 15 && rn != 15 && rs != 15 && rm != 15 {
                            return JitOp::Mul { accumulate, rd, rn, rs, rm };
                        }
                    }
                    return JitOp::Fallback;
                }
            }
            let alu_op = ((opcode >> 21) & 0xF) as u8;
            let set_flags = (opcode & (1 << 20)) != 0;
            // MRS / MSR occupy TST/TEQ/CMP/CMN encodings with S=0.
            if !set_flags && matches!(alu_op, 8..=11) {
                return JitOp::Fallback;
            }
            // Fallback ADC/SBC/RSC (rare) and S=1 with rd=PC (SPSR->CPSR exception return).
            if matches!(alu_op, 5..=7) {
                return JitOp::Fallback;
            }
            let rn = ((opcode >> 16) & 0xF) as u8;
            let rd = ((opcode >> 12) & 0xF) as u8;
            if set_flags && rd == 15 {
                return JitOp::Fallback;
            }
            let op2 = if is_imm {
                let rot = (opcode & 0x0000_0F00) >> 7;
                let imm = opcode & 0xFF;
                if rot == 0 {
                    AluOp2::Imm { val: imm, carry: None }
                } else {
                    let val = imm.rotate_right(rot);
                    AluOp2::Imm { val, carry: Some((val >> 31) != 0) }
                }
            } else {
                let rm = (opcode & 0xF) as u8;
                let shift_type = ((opcode >> 5) & 3) as u8;
                let shift_imm = ((opcode >> 7) & 0x1F) as u8;
                // Fallback RRX (`ROR #0`) - rare.
                if shift_type == 3 && shift_imm == 0 {
                    return JitOp::Fallback;
                }
                AluOp2::RegImmShift { rm, shift_type, shift_imm }
            };
            JitOp::Alu { alu_op, set_flags, rn, rd, op2 }
        }
        // Single Data Transfer (`LDR`/`STR`/`LDRB`/`STRB`)
        2 | 3 => {
            let is_imm = bits27_25 == 2;
            if !is_imm && (opcode & (1 << 4)) != 0 {
                return JitOp::Fallback;
            }
            let pre = (opcode & (1 << 24)) != 0;
            let up = (opcode & (1 << 23)) != 0;
            let is_byte = (opcode & (1 << 22)) != 0;
            let w_bit = (opcode & (1 << 21)) != 0;
            let is_load = (opcode & (1 << 20)) != 0;
            if !pre && w_bit {
                return JitOp::Fallback;
            }
            let wb = !pre || w_bit;
            let rn = ((opcode >> 16) & 0xF) as u8;
            let rd = ((opcode >> 12) & 0xF) as u8;
            if rn == 15 && wb {
                return JitOp::Fallback;
            }
            if is_byte && is_load && rd == 15 {
                return JitOp::Fallback;
            }
            let off = if is_imm {
                LdrOffset::Imm(opcode & 0xFFF)
            } else {
                let rm = (opcode & 0xF) as u8;
                let shift_type = ((opcode >> 5) & 3) as u8;
                let shift_imm = ((opcode >> 7) & 0x1F) as u8;
                if rm == 15 || (shift_type == 3 && shift_imm == 0) {
                    return JitOp::Fallback;
                }
                LdrOffset::RegShift { rm, shift_type, shift_imm }
            };
            JitOp::LdrStr { is_store: !is_load, is_byte, pre, up, wb, rn, rd, off }
        }
        // Block Data Transfer (`LDM`/`STM`)
        4 => {
            let pre = (opcode & (1 << 24)) != 0;
            let up = (opcode & (1 << 23)) != 0;
            let s_bit = (opcode & (1 << 22)) != 0;
            let wb = (opcode & (1 << 21)) != 0;
            let is_load = (opcode & (1 << 20)) != 0;
            let rn = ((opcode >> 16) & 0xF) as u8;
            let mask = (opcode & 0xFFFF) as u16;
            if s_bit || mask == 0 || rn == 15 {
                return JitOp::Fallback;
            }
            JitOp::LdmStm { is_load, pre, up, wb, rn, mask }
        }
        _ => JitOp::Fallback,
    }
}

/// Prepared second ALU operand on AArch64: either a folded shifted register (`W2, <shift> #imm`),
/// an unshifted register (`W2`), or a small 12-bit arithmetic immediate.
enum PreparedOp2 {
    ShiftedReg { shift_type: u8, shift_imm: u8 },
    Imm12(u32),
    Imm12Shifted(u32),
}

/// Prepares `op2` into `W2` (or returns a folded `PreparedOp2`).
/// When `want_carry` is true and the shifter produces a carry bit, stores `0` or `1` in `W3`
/// and returns `(op2, true)`; otherwise returns `(op2, false)`.
fn prepare_op2(
    a: &mut A64Asm,
    pc: u32,
    op2: AluOp2,
    is_logical: bool,
    is_rsb: bool,
    want_carry: bool,
) -> (PreparedOp2, bool) {
    match op2 {
        AluOp2::Imm { val, carry } => {
            let has_c = if want_carry && let Some(c) = carry {
                a.mov_w_imm(3, u32::from(c));
                true
            } else {
                false
            };
            if !is_logical && !is_rsb {
                if val <= 0xFFF {
                    return (PreparedOp2::Imm12(val), has_c);
                }
                if (val & 0xFF00_0FFF) == 0 {
                    return (PreparedOp2::Imm12Shifted(val >> 12), has_c);
                }
            }
            a.mov_w_imm(2, val);
            (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, has_c)
        }
        AluOp2::RegImmShift { rm, shift_type, shift_imm } => {
            if rm == 15 {
                a.mov_w_imm(2, pc.wrapping_add(8));
            } else {
                a.ldr_w_imm(2, REG_CTX, u32::from(rm) * 4);
            }
            match shift_type {
                0 => {
                    // LSL
                    if shift_imm == 0 {
                        (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, false)
                    } else {
                        if want_carry {
                            a.ubfx_w(3, 2, 32 - shift_imm, 1);
                        }
                        if is_rsb {
                            a.lsl_w_imm(2, 2, shift_imm);
                            (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, want_carry)
                        } else {
                            (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm }, want_carry)
                        }
                    }
                }
                1 => {
                    // LSR
                    if shift_imm == 0 {
                        // ARMv3 `LSR #0` means `LSR #32`: result = 0, carry = Rm[31].
                        if want_carry {
                            a.ubfx_w(3, 2, 31, 1);
                        }
                        a.mov_w(2, WZR);
                        (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, want_carry)
                    } else {
                        if want_carry {
                            a.ubfx_w(3, 2, shift_imm - 1, 1);
                        }
                        if is_rsb {
                            a.lsr_w_imm(2, 2, shift_imm);
                            (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, want_carry)
                        } else {
                            (PreparedOp2::ShiftedReg { shift_type: 1, shift_imm }, want_carry)
                        }
                    }
                }
                2 => {
                    // ASR
                    if shift_imm == 0 {
                        // ARMv3 `ASR #0` means `ASR #32`: result = Rm >> 31 (sign), carry = Rm[31].
                        if want_carry {
                            a.ubfx_w(3, 2, 31, 1);
                        }
                        a.asr_w_imm(2, 2, 31);
                        (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, want_carry)
                    } else {
                        if want_carry {
                            a.ubfx_w(3, 2, shift_imm - 1, 1);
                        }
                        if is_rsb {
                            a.asr_w_imm(2, 2, shift_imm);
                            (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, want_carry)
                        } else {
                            (PreparedOp2::ShiftedReg { shift_type: 2, shift_imm }, want_carry)
                        }
                    }
                }
                _ => {
                    // ROR (`shift_imm != 0` guaranteed by `decode_jit_op`)
                    if want_carry {
                        a.ubfx_w(3, 2, shift_imm - 1, 1);
                    }
                    // AArch64 logical ops fold ROR natively; ADD/SUB do not allow shift=3.
                    if is_logical {
                        (PreparedOp2::ShiftedReg { shift_type: 3, shift_imm }, want_carry)
                    } else {
                        a.ror_w_imm(2, 2, shift_imm);
                        (PreparedOp2::ShiftedReg { shift_type: 0, shift_imm: 0 }, want_carry)
                    }
                }
            }
        }
    }
}

/// Emits ALU operation with native AArch64 shifted-register folding and native NZCV flags.
/// If `rd == 15` (and writable), result is left in `W0`.
/// Returns `true` if AArch64 `PSTATE.NZCV` now exactly matches `W25[31:28]`.
fn emit_alu(
    a: &mut A64Asm,
    pc: u32,
    alu_op: u8,
    set_flags: bool,
    rn: u8,
    rd: u8,
    op2: AluOp2,
) -> bool {
    let is_logical = matches!(alu_op, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15);
    let is_rsb = alu_op == 3;
    let want_carry = set_flags && is_logical;

    // Fast path for immediate `MOV` / `MVN` when `op2` is `Imm`.
    if matches!(alu_op, 13 | 15)
        && let AluOp2::Imm { val, carry } = op2
    {
        let res = if alu_op == 13 { val } else { !val };
        a.mov_w_imm(0, res);
        if set_flags {
            a.ands_w_shifted(WZR, 0, 0, 0, 0);
            let has_c = if let Some(c) = carry {
                a.mov_w_imm(3, u32::from(c));
                true
            } else {
                false
            };
            emit_logical_flag_merge(a, has_c);
        }
        if rd != 15 {
            a.str_w_imm(0, REG_CTX, u32::from(rd) * 4);
        }
        return false;
    }

    let (prep, has_shifter_c) = prepare_op2(a, pc, op2, is_logical, is_rsb, want_carry);

    let needs_rn = !matches!(alu_op, 13 | 15);
    if needs_rn {
        if rn == 15 {
            a.mov_w_imm(0, pc.wrapping_add(8));
        } else {
            a.ldr_w_imm(0, REG_CTX, u32::from(rn) * 4);
        }
    }

    let mut do_write = true;
    let mut nz_already_in_pstate = false;

    match alu_op {
        0 => {
            // AND / ANDS
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            if set_flags {
                a.ands_w_shifted(0, 0, 2, shift_type, shift_imm);
                nz_already_in_pstate = true;
            } else {
                a.and_w_shifted(0, 0, 2, shift_type, shift_imm);
            }
        }
        1 => {
            // EOR
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            a.eor_w_shifted(0, 0, 2, shift_type, shift_imm);
        }
        2 => {
            // SUB / SUBS
            match prep {
                PreparedOp2::Imm12(imm) => {
                    if set_flags {
                        a.subs_w_imm12(0, 0, imm);
                    } else {
                        a.sub_w_imm12(0, 0, imm);
                    }
                }
                PreparedOp2::Imm12Shifted(imm) => {
                    if set_flags {
                        a.subs_w_imm12_lsl12(0, 0, imm);
                    } else {
                        a.sub_w_imm12_lsl12(0, 0, imm);
                    }
                }
                PreparedOp2::ShiftedReg { shift_type, shift_imm } => {
                    if set_flags {
                        a.subs_w_shifted(0, 0, 2, shift_type, shift_imm);
                    } else {
                        a.sub_w_shifted(0, 0, 2, shift_type, shift_imm);
                    }
                }
            }
        }
        3 => {
            // RSB / RSBS: op2 - rn
            if set_flags {
                a.subs_w_shifted(0, 2, 0, 0, 0);
            } else {
                a.sub_w_shifted(0, 2, 0, 0, 0);
            }
        }
        4 => {
            // ADD / ADDS
            match prep {
                PreparedOp2::Imm12(imm) => {
                    if set_flags {
                        a.adds_w_imm12(0, 0, imm);
                    } else {
                        a.add_w_imm12(0, 0, imm);
                    }
                }
                PreparedOp2::Imm12Shifted(imm) => {
                    if set_flags {
                        a.adds_w_imm12_lsl12(0, 0, imm);
                    } else {
                        a.add_w_imm12_lsl12(0, 0, imm);
                    }
                }
                PreparedOp2::ShiftedReg { shift_type, shift_imm } => {
                    if set_flags {
                        a.adds_w_shifted(0, 0, 2, shift_type, shift_imm);
                    } else {
                        a.add_w_shifted(0, 0, 2, shift_type, shift_imm);
                    }
                }
            }
        }
        8 => {
            // TST (`ANDS WZR, W0, op2`)
            do_write = false;
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            a.ands_w_shifted(WZR, 0, 2, shift_type, shift_imm);
            nz_already_in_pstate = true;
        }
        9 => {
            // TEQ (`EOR W0, W0, op2`)
            do_write = false;
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            a.eor_w_shifted(0, 0, 2, shift_type, shift_imm);
        }
        10 => {
            // CMP (`SUBS WZR, W0, op2`)
            do_write = false;
            match prep {
                PreparedOp2::Imm12(imm) => a.subs_w_imm12(WZR, 0, imm),
                PreparedOp2::Imm12Shifted(imm) => a.subs_w_imm12_lsl12(WZR, 0, imm),
                PreparedOp2::ShiftedReg { shift_type, shift_imm } => {
                    a.subs_w_shifted(WZR, 0, 2, shift_type, shift_imm);
                }
            }
        }
        11 => {
            // CMN (`ADDS WZR, W0, op2`)
            do_write = false;
            match prep {
                PreparedOp2::Imm12(imm) => a.adds_w_imm12(WZR, 0, imm),
                PreparedOp2::Imm12Shifted(imm) => a.adds_w_imm12_lsl12(WZR, 0, imm),
                PreparedOp2::ShiftedReg { shift_type, shift_imm } => {
                    a.adds_w_shifted(WZR, 0, 2, shift_type, shift_imm);
                }
            }
        }
        12 => {
            // ORR
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            a.orr_w_shifted(0, 0, 2, shift_type, shift_imm);
        }
        13 => {
            // MOV (`ORR W0, WZR, W2, <shift>`)
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            a.orr_w_shifted(0, WZR, 2, shift_type, shift_imm);
        }
        14 => {
            // BIC / BICS
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            if set_flags {
                a.bics_w_shifted(0, 0, 2, shift_type, shift_imm);
                nz_already_in_pstate = true;
            } else {
                a.bic_w_shifted(0, 0, 2, shift_type, shift_imm);
            }
        }
        15 => {
            // MVN (`ORN W0, WZR, W2, <shift>`)
            let PreparedOp2::ShiftedReg { shift_type, shift_imm } = prep else { unreachable!() };
            a.orn_w_shifted(0, WZR, 2, shift_type, shift_imm);
        }
        _ => unreachable!(),
    }

    let mut exact_nzcv = false;
    if set_flags {
        if is_logical {
            if !nz_already_in_pstate {
                a.ands_w_shifted(WZR, 0, 0, 0, 0);
            }
            emit_logical_flag_merge(a, has_shifter_c);
        } else {
            // 1:1 native NZCV! `ADDS`/`SUBS` already set exact ARMv3 N, Z, C, V in PSTATE.
            // Matches `Psr::set_nzcv` (clears bits 27:24).
            a.mrs_nzcv(1);
            a.and_w_bitmask(REG_CPSR, REG_CPSR, 0x00FF_FFFF);
            a.orr_w_shifted(REG_CPSR, REG_CPSR, 1, 0, 0);
            exact_nzcv = true;
        }
    }

    if do_write && rd != 15 {
        a.str_w_imm(0, REG_CTX, u32::from(rd) * 4);
    }
    exact_nzcv
}

/// Merges `PSTATE.{N, Z}` (with `C=0, V=0` from `ANDS`/`BICS`) and optional `W3` shifter carry
/// into `W25` (`CPSR`), preserving `V` and bits `27:0`.
fn emit_logical_flag_merge(a: &mut A64Asm, has_shifter_c: bool) {
    a.mrs_nzcv(1);
    if has_shifter_c {
        a.and_w_bitmask(REG_CPSR, REG_CPSR, 0x1FFF_FFFF);
        a.orr_w_shifted(1, 1, 3, 0, 29);
        a.orr_w_shifted(REG_CPSR, REG_CPSR, 1, 0, 0);
    } else {
        a.and_w_bitmask(REG_CPSR, REG_CPSR, 0x3FFF_FFFF);
        a.orr_w_shifted(REG_CPSR, REG_CPSR, 1, 0, 0);
    }
}

/// Emits exact 1-bit-per-word SMC check on masked RAM offset in `addr_reg`.
/// Appends the `TBNZ` patch site into `smc_sites`. Does not touch PSTATE.
fn emit_smc_check(a: &mut A64Asm, addr_reg: u8, smc_sites: &mut Vec<usize>) {
    // word_idx = (addr_reg >> 2) & 0x7_FFFF
    // byte_idx = (addr_reg >> 5) & 0xFFFF; bit_idx = (addr_reg >> 2) & 7
    a.ubfx_w(2, addr_reg, 5, 16);
    a.ldrb_w_reg(2, REG_SMC, 2);
    a.ubfx_w(3, addr_reg, 2, 3);
    a.lsrv_w(2, 2, 3);
    smc_sites.push(a.tbnz_placeholder(2, 0));
}

/// Emits single data transfer (`LDR`/`STR`/`LDRB`/`STRB`).
/// Returns `true` if PSTATE was modified.
#[allow(clippy::too_many_arguments)]
fn emit_ldr_str(
    a: &mut A64Asm,
    pc: u32,
    is_store: bool,
    is_byte: bool,
    pre: bool,
    up: bool,
    wb: bool,
    rn: u8,
    rd: u8,
    off: LdrOffset,
    ram_mask: u32,
    io_base: u32,
    dispatch_stub: *const u8,
    cold_stubs: &mut Vec<ColdStub>,
) -> bool {
    // Fast path for PC-relative constant literal pool loads (`LDR Rd, [PC, #imm]`).
    if !is_store
        && !is_byte
        && rn == 15
        && pre
        && !wb
        && let LdrOffset::Imm(imm) = off
    {
        let base = pc.wrapping_add(8);
        let addr = if up { base.wrapping_add(imm) } else { base.wrapping_sub(imm) };
        if addr < io_base {
            let aligned = addr & (ram_mask & !3);
            if aligned < 16_384 {
                a.ldr_w_imm(0, REG_RAM, aligned);
            } else {
                a.mov_w_imm(2, aligned);
                a.ldr_w_reg(0, REG_RAM, 2);
            }
            let rot = (addr & 3) * 8;
            if rot != 0 {
                a.ror_w_imm(0, 0, rot as u8);
            }
            if rd == 15 {
                a.and_w_imm_or_tmp(0, 0, !3u32, 1);
                a.add_w_imm12(REG_CYCLES, REG_CYCLES, 3);
                a.b_abs(dispatch_stub);
            } else {
                a.str_w_imm(0, REG_CTX, u32::from(rd) * 4);
            }
            return false;
        }
    }

    // Compute `base` in W4 and `indexed` in W5.
    if rn == 15 {
        a.mov_w_imm(4, pc.wrapping_add(8));
    } else {
        a.ldr_w_imm(4, REG_CTX, u32::from(rn) * 4);
    }
    match off {
        LdrOffset::Imm(imm) => {
            if imm == 0 {
                a.mov_w(5, 4);
            } else if up {
                a.add_w_imm12(5, 4, imm);
            } else {
                a.sub_w_imm12(5, 4, imm);
            }
        }
        LdrOffset::RegShift { rm, shift_type, shift_imm } => {
            a.ldr_w_imm(6, REG_CTX, u32::from(rm) * 4);
            let folded = match shift_type {
                0 => Some((0u8, shift_imm)),
                1 if shift_imm == 0 => {
                    a.mov_w(6, WZR);
                    Some((0, 0))
                }
                1 => Some((1, shift_imm)),
                2 if shift_imm == 0 => {
                    a.asr_w_imm(6, 6, 31);
                    Some((0, 0))
                }
                2 => Some((2, shift_imm)),
                _ => {
                    a.ror_w_imm(6, 6, shift_imm);
                    Some((0, 0))
                }
            };
            let (st, si) = folded.unwrap_or((0, 0));
            if up {
                a.add_w_shifted(5, 4, 6, st, si);
            } else {
                a.sub_w_shifted(5, 4, 6, st, si);
            }
        }
    }

    let addr_reg = if pre { 5 } else { 4 };

    // MMIO check: if addr >= io_base -> EXIT_FALLBACK (before any mutation).
    a.cmp_w_reg(addr_reg, REG_IO_BASE);
    let jhs_mmio = a.b_cond_placeholder(CC_HS);
    cold_stubs.push(ColdStub::MmioExit { site: jhs_mmio, pc });

    // Mask address into RAM in W9.
    let mask = if is_byte { ram_mask } else { ram_mask & !3 };
    a.and_w_imm_or_tmp(9, addr_reg, mask, 2);

    if is_store {
        let mut smc_sites = Vec::with_capacity(1);
        emit_smc_check(a, 9, &mut smc_sites);
        cold_stubs.push(ColdStub::SmcExit { sites: smc_sites, pc });

        if rd == 15 {
            a.mov_w_imm(0, pc.wrapping_add(12));
        } else {
            a.ldr_w_imm(0, REG_CTX, u32::from(rd) * 4);
        }
        if is_byte {
            a.strb_w_reg(0, REG_RAM, 9);
        } else {
            a.str_w_reg(0, REG_RAM, 9);
        }
        if wb {
            a.str_w_imm(5, REG_CTX, u32::from(rn) * 4);
        }
    } else {
        if is_byte {
            a.ldrb_w_reg(0, REG_RAM, 9);
        } else {
            a.ldr_w_reg(0, REG_RAM, 9);
            // ARMv3 unaligned LDR rotates right by `(addr & 3) * 8`.
            a.and_w_bitmask(2, addr_reg, 3);
            a.lsl_w_imm(2, 2, 3);
            a.rorv_w(0, 0, 2);
        }
        if wb {
            a.str_w_imm(5, REG_CTX, u32::from(rn) * 4);
        }
        if rd == 15 {
            a.and_w_imm_or_tmp(0, 0, !3u32, 1);
            a.add_w_imm12(REG_CYCLES, REG_CYCLES, 3);
            a.b_abs(dispatch_stub);
        } else {
            a.str_w_imm(0, REG_CTX, u32::from(rd) * 4);
        }
    }
    true
}

/// Emits block data transfer (`LDM`/`STM`).
#[allow(clippy::too_many_arguments)]
fn emit_ldm_stm(
    a: &mut A64Asm,
    pc: u32,
    is_load: bool,
    pre: bool,
    up: bool,
    wb: bool,
    rn: u8,
    mask: u16,
    ram_mask: u32,
    io_base: u32,
    dispatch_stub: *const u8,
    cold_stubs: &mut Vec<ColdStub>,
) {
    let count = mask.count_ones();
    let span = count * 4;
    // W4 = base, W8 = lowest transfer address (`cur`), W5 = final Rn.
    a.ldr_w_imm(4, REG_CTX, u32::from(rn) * 4);
    if up {
        a.add_w_imm12(5, 4, span);
        if pre {
            a.add_w_imm12(8, 4, 4);
        } else {
            a.mov_w(8, 4);
        }
    } else {
        a.sub_w_imm12(5, 4, span);
        if pre {
            a.mov_w(8, 5);
        } else {
            a.add_w_imm12(8, 5, 4);
        }
    }

    // Ensure entire `[cur, cur + span)` stays strictly within RAM (`< io_base`) without wrap.
    a.mov_w_imm(2, io_base.saturating_sub(span));
    a.cmp_w_reg(8, 2);
    let jhs_mmio = a.b_cond_placeholder(CC_HS);
    cold_stubs.push(ColdStub::MmioExit { site: jhs_mmio, pc });

    // For STM, test exact 1-bit-per-word SMC bitmap for every stored word before writing RAM.
    if !is_load {
        let mut smc_sites = Vec::with_capacity(count as usize);
        for idx in 0..count {
            if idx == 0 {
                a.and_w_imm_or_tmp(9, 8, ram_mask, 2);
            } else {
                a.add_w_imm12(9, 8, idx * 4);
                a.and_w_imm_or_tmp(9, 9, ram_mask, 2);
            }
            emit_smc_check(a, 9, &mut smc_sites);
        }
        cold_stubs.push(ColdStub::SmcExit { sites: smc_sites, pc });
    }

    let word_mask = ram_mask & !3;
    let mut off = 0u32;
    for reg in 0..16u32 {
        if (mask & (1 << reg)) == 0 {
            continue;
        }
        if off == 0 {
            a.and_w_imm_or_tmp(9, 8, word_mask, 2);
        } else {
            a.add_w_imm12(9, 8, off);
            a.and_w_imm_or_tmp(9, 9, word_mask, 2);
        }
        if is_load {
            a.ldr_w_reg(0, REG_RAM, 9);
            if reg == 15 {
                a.mov_w(6, 0);
            } else {
                a.str_w_imm(0, REG_CTX, reg * 4);
            }
        } else {
            if reg == 15 {
                a.mov_w_imm(0, pc.wrapping_add(12));
            } else {
                a.ldr_w_imm(0, REG_CTX, reg * 4);
            }
            a.str_w_reg(0, REG_RAM, 9);
        }
        off += 4;
    }

    if wb && (!is_load || (mask & (1 << rn)) == 0) {
        a.str_w_imm(5, REG_CTX, u32::from(rn) * 4);
    }

    if is_load && (mask & 0x8000) != 0 {
        a.and_w_imm_or_tmp(0, 6, !3u32, 1);
        a.add_w_imm12(REG_CYCLES, REG_CYCLES, 3);
        a.b_abs(dispatch_stub);
    }
}

/// Emits exact `1 + smul_wait_cycles(rs, base_cycles - 1)` cycle update into `W23`.
fn emit_smul_cycles(a: &mut A64Asm, rs_reg: u8, base_cycles: u32) {
    a.add_w_imm12(REG_CYCLES, REG_CYCLES, base_cycles + 1);

    a.and_w_bitmask(2, rs_reg, 0xFFFF_FF00);
    let cbz1 = a.cbz_w_placeholder(2);
    a.mov_w_imm(3, 0xFFFF_FF00);
    a.cmp_w_reg(2, 3);
    let je2 = a.b_cond_placeholder(CC_EQ);

    a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
    a.and_w_bitmask(2, rs_reg, 0xFFFF_0000);
    let cbz3 = a.cbz_w_placeholder(2);
    a.mov_w_imm(3, 0xFFFF_0000);
    a.cmp_w_reg(2, 3);
    let je4 = a.b_cond_placeholder(CC_EQ);

    a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
    a.and_w_bitmask(2, rs_reg, 0xFF00_0000);
    let cbz5 = a.cbz_w_placeholder(2);
    a.mov_w_imm(3, 0xFF00_0000);
    a.cmp_w_reg(2, 3);
    let je6 = a.b_cond_placeholder(CC_EQ);

    a.add_w_imm12(REG_CYCLES, REG_CYCLES, 1);
    let done = a.pos();
    for j in [cbz1, cbz3, cbz5] {
        a.patch_cbz(j, done);
    }
    for j in [je2, je4, je6] {
        a.patch_b_cond(j, done);
    }
}

// ---------------------------------------------------------------------------
// Minimal self-contained AArch64 assembler (zero external dependencies)
// ---------------------------------------------------------------------------

const SP: u8 = 31;
const WZR: u8 = 31;

const REG_CTX: u8 = 19;
const REG_RAM: u8 = 20;
const REG_DISP: u8 = 21;
const REG_SMC: u8 = 22;
const REG_CYCLES: u8 = 23;
const REG_LIMIT: u8 = 24;
const REG_CPSR: u8 = 25;
const REG_IO_BASE: u8 = 26;

const CC_EQ: u32 = 0x0;
const CC_NE: u32 = 0x1;
const CC_HS: u32 = 0x2;
const CC_GE: u32 = 0xA;

/// Encodes a single 4-byte `B imm26` from `from_ptr` to `to_ptr`, if within `+/-128 MiB`.
fn encode_b_abs(from_ptr: *const u8, to_ptr: *const u8) -> Option<u32> {
    let diff = (to_ptr as isize).checked_sub(from_ptr as isize)?;
    debug_assert_eq!(diff & 3, 0);
    let words = diff >> 2;
    if !(-(1 << 25)..(1 << 25)).contains(&words) {
        return None;
    }
    Some(0x1400_0000 | ((words as u32) & 0x03FF_FFFF))
}

/// Encodes a 32-bit AArch64 logical bitmask immediate (single contiguous run of 1-bits
/// on the 32-bit ring) into `(immr, imms)` for `N=0, sf=0`.
fn try_encode_bitmask32(val: u32) -> Option<(u32, u32)> {
    if val == 0 || val == u32::MAX {
        return None;
    }
    if (val & 1) == 0 || (val & 0x8000_0000) == 0 {
        let tz = val.trailing_zeros();
        let shifted = val >> tz;
        if (shifted & shifted.wrapping_add(1)) != 0 {
            return None;
        }
        let ones = shifted.count_ones();
        let immr = (32 - tz) & 31;
        let imms = ones - 1;
        debug_assert_eq!(((1u32 << ones) - 1).rotate_right(immr), val);
        Some((immr, imms))
    } else {
        let inv = !val;
        let tz = inv.trailing_zeros();
        let shifted = inv >> tz;
        if (shifted & shifted.wrapping_add(1)) != 0 {
            return None;
        }
        let zeros = shifted.count_ones();
        let ones = 32 - zeros;
        let start = (tz + zeros) & 31;
        let immr = (32 - start) & 31;
        let imms = ones - 1;
        debug_assert_eq!(((1u32 << ones) - 1).rotate_right(immr), val);
        Some((immr, imms))
    }
}

struct A64Asm {
    base: *const u8,
    buf: Vec<u32>,
}

impl A64Asm {
    fn new(base: *const u8) -> Self {
        Self { base, buf: Vec::with_capacity(128) }
    }

    #[inline]
    fn pos(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    fn emit(&mut self, word: u32) {
        self.buf.push(word);
    }

    // -- Pair loads / stores & calls/returns --

    fn stp_x_pre(&mut self, rt1: u8, rt2: u8, rn: u8, imm: i32) {
        debug_assert!(imm % 8 == 0 && (-512..=504).contains(&imm));
        let imm7 = ((imm / 8) as u32) & 0x7F;
        self.emit(
            0xA980_0000
                | (imm7 << 15)
                | (u32::from(rt2 & 31) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt1 & 31),
        );
    }

    fn stp_x_off(&mut self, rt1: u8, rt2: u8, rn: u8, imm: i32) {
        debug_assert!(imm % 8 == 0 && (-512..=504).contains(&imm));
        let imm7 = ((imm / 8) as u32) & 0x7F;
        self.emit(
            0xA900_0000
                | (imm7 << 15)
                | (u32::from(rt2 & 31) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt1 & 31),
        );
    }

    fn ldp_x_off(&mut self, rt1: u8, rt2: u8, rn: u8, imm: i32) {
        debug_assert!(imm % 8 == 0 && (-512..=504).contains(&imm));
        let imm7 = ((imm / 8) as u32) & 0x7F;
        self.emit(
            0xA940_0000
                | (imm7 << 15)
                | (u32::from(rt2 & 31) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt1 & 31),
        );
    }

    fn ldp_x_post(&mut self, rt1: u8, rt2: u8, rn: u8, imm: i32) {
        debug_assert!(imm % 8 == 0 && (-512..=504).contains(&imm));
        let imm7 = ((imm / 8) as u32) & 0x7F;
        self.emit(
            0xA8C0_0000
                | (imm7 << 15)
                | (u32::from(rt2 & 31) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt1 & 31),
        );
    }

    fn ret(&mut self) {
        self.emit(0xD65F_03C0);
    }

    fn br(&mut self, rn: u8) {
        self.emit(0xD61F_0000 | (u32::from(rn & 31) << 5));
    }

    // -- Branches & patching --

    fn b_abs(&mut self, target: *const u8) {
        let cur = self.base.wrapping_add(self.buf.len() * 4);
        if let Some(word) = encode_b_abs(cur, target) {
            self.emit(word);
        } else {
            self.mov_x_imm64(16, target as u64);
            self.br(16);
        }
    }

    fn b_placeholder(&mut self) -> usize {
        let at = self.buf.len();
        self.emit(0x1400_0000);
        at
    }

    fn patch_b(&mut self, at: usize, target_pos: usize) {
        let delta = (target_pos as isize) - (at as isize);
        self.buf[at] = 0x1400_0000 | ((delta as u32) & 0x03FF_FFFF);
    }

    fn b_cond_placeholder(&mut self, cond: u32) -> usize {
        let at = self.buf.len();
        self.emit(0x5400_0000 | (cond & 0xF));
        at
    }

    fn patch_b_cond(&mut self, at: usize, target_pos: usize) {
        let delta = (target_pos as isize) - (at as isize);
        debug_assert!((-(1 << 18)..(1 << 18)).contains(&delta));
        let cond = self.buf[at] & 0xF;
        self.buf[at] = 0x5400_0000 | (((delta as u32) & 0x7_FFFF) << 5) | cond;
    }

    fn cbz_w_placeholder(&mut self, rt: u8) -> usize {
        let at = self.buf.len();
        self.emit(0x3400_0000 | u32::from(rt & 31));
        at
    }

    fn patch_cbz(&mut self, at: usize, target_pos: usize) {
        let delta = (target_pos as isize) - (at as isize);
        debug_assert!((-(1 << 18)..(1 << 18)).contains(&delta));
        let rt = self.buf[at] & 31;
        self.buf[at] = 0x3400_0000 | (((delta as u32) & 0x7_FFFF) << 5) | rt;
    }

    fn tbnz_placeholder(&mut self, rt: u8, bit: u8) -> usize {
        debug_assert!(bit < 32);
        let at = self.buf.len();
        self.emit(0x3700_0000 | (u32::from(bit & 31) << 19) | u32::from(rt & 31));
        at
    }

    fn patch_tbnz(&mut self, at: usize, target_pos: usize) {
        let delta = (target_pos as isize) - (at as isize);
        debug_assert!((-(1 << 13)..(1 << 13)).contains(&delta));
        let keep = self.buf[at] & 0xFFF8_001F;
        self.buf[at] = keep | (((delta as u32) & 0x3FFF) << 5);
    }

    // -- Moves & Immediates --

    fn mov_x(&mut self, rd: u8, rm: u8) {
        self.emit(0xAA00_03E0 | (u32::from(rm & 31) << 16) | u32::from(rd & 31));
    }

    fn mov_w(&mut self, rd: u8, rm: u8) {
        self.emit(0x2A00_03E0 | (u32::from(rm & 31) << 16) | u32::from(rd & 31));
    }

    fn movz_w(&mut self, rd: u8, imm16: u16, hw: u32) {
        self.emit(0x5280_0000 | ((hw & 1) << 21) | (u32::from(imm16) << 5) | u32::from(rd & 31));
    }

    fn movk_w(&mut self, rd: u8, imm16: u16, hw: u32) {
        self.emit(0x7280_0000 | ((hw & 1) << 21) | (u32::from(imm16) << 5) | u32::from(rd & 31));
    }

    fn movn_w(&mut self, rd: u8, imm16: u16, hw: u32) {
        self.emit(0x1280_0000 | ((hw & 1) << 21) | (u32::from(imm16) << 5) | u32::from(rd & 31));
    }

    fn mov_w_imm(&mut self, rd: u8, val: u32) {
        if val <= 0xFFFF {
            self.movz_w(rd, val as u16, 0);
        } else if (val & 0xFFFF) == 0 {
            self.movz_w(rd, (val >> 16) as u16, 1);
        } else if (!val) <= 0xFFFF {
            self.movn_w(rd, (!val) as u16, 0);
        } else if ((!val) & 0xFFFF) == 0 {
            self.movn_w(rd, ((!val) >> 16) as u16, 1);
        } else {
            self.movz_w(rd, (val & 0xFFFF) as u16, 0);
            self.movk_w(rd, (val >> 16) as u16, 1);
        }
    }

    fn mov_x_imm64(&mut self, rd: u8, val: u64) {
        self.emit(0xD280_0000 | (((val & 0xFFFF) as u32) << 5) | u32::from(rd & 31));
        for hw in 1..4u32 {
            let chunk = ((val >> (hw * 16)) & 0xFFFF) as u32;
            if chunk != 0 {
                self.emit(0xF280_0000 | (hw << 21) | (chunk << 5) | u32::from(rd & 31));
            }
        }
    }

    // -- Loads / Stores --

    fn ldr_x_imm(&mut self, rt: u8, rn: u8, byte_off: u32) {
        debug_assert!(byte_off.is_multiple_of(8) && (byte_off / 8) < 4096);
        self.emit(
            0xF940_0000 | ((byte_off / 8) << 10) | (u32::from(rn & 31) << 5) | u32::from(rt & 31),
        );
    }

    fn ldr_w_imm(&mut self, rt: u8, rn: u8, byte_off: u32) {
        debug_assert!(byte_off.is_multiple_of(4) && (byte_off / 4) < 4096);
        self.emit(
            0xB940_0000 | ((byte_off / 4) << 10) | (u32::from(rn & 31) << 5) | u32::from(rt & 31),
        );
    }

    fn str_w_imm(&mut self, rt: u8, rn: u8, byte_off: u32) {
        debug_assert!(byte_off.is_multiple_of(4) && (byte_off / 4) < 4096);
        self.emit(
            0xB900_0000 | ((byte_off / 4) << 10) | (u32::from(rn & 31) << 5) | u32::from(rt & 31),
        );
    }

    fn ldr_w_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.emit(
            0xB860_6800
                | (u32::from(rm & 31) << 16)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt & 31),
        );
    }

    fn str_w_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.emit(
            0xB820_6800
                | (u32::from(rm & 31) << 16)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt & 31),
        );
    }

    fn ldrb_w_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.emit(
            0x3860_6800
                | (u32::from(rm & 31) << 16)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt & 31),
        );
    }

    fn strb_w_reg(&mut self, rt: u8, rn: u8, rm: u8) {
        self.emit(
            0x3820_6800
                | (u32::from(rm & 31) << 16)
                | (u32::from(rn & 31) << 5)
                | u32::from(rt & 31),
        );
    }

    // -- Arithmetic --

    fn add_x_imm12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x9100_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn add_x_lsl(&mut self, rd: u8, rn: u8, rm: u8, shift: u8) {
        debug_assert!(shift < 64);
        self.emit(
            0x8B00_0000
                | (u32::from(rm & 31) << 16)
                | (u32::from(shift & 63) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn add_w_imm12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x1100_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn adds_w_imm12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x3100_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn add_w_imm12_lsl12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x1140_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn adds_w_imm12_lsl12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x3140_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn sub_w_imm12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x5100_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn subs_w_imm12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x7100_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn sub_w_imm12_lsl12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x5140_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn subs_w_imm12_lsl12(&mut self, rd: u8, rn: u8, imm12: u32) {
        debug_assert!(imm12 < 4096);
        self.emit(0x7140_0000 | (imm12 << 10) | (u32::from(rn & 31) << 5) | u32::from(rd & 31));
    }

    fn add_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        debug_assert!(shift_type < 3 && shift_imm < 32);
        self.emit(
            0x0B00_0000
                | (u32::from(shift_type) << 22)
                | (u32::from(rm & 31) << 16)
                | (u32::from(shift_imm) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn adds_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        debug_assert!(shift_type < 3 && shift_imm < 32);
        self.emit(
            0x2B00_0000
                | (u32::from(shift_type) << 22)
                | (u32::from(rm & 31) << 16)
                | (u32::from(shift_imm) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn sub_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        debug_assert!(shift_type < 3 && shift_imm < 32);
        self.emit(
            0x4B00_0000
                | (u32::from(shift_type) << 22)
                | (u32::from(rm & 31) << 16)
                | (u32::from(shift_imm) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn subs_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        debug_assert!(shift_type < 3 && shift_imm < 32);
        self.emit(
            0x6B00_0000
                | (u32::from(shift_type) << 22)
                | (u32::from(rm & 31) << 16)
                | (u32::from(shift_imm) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn cmp_w_reg(&mut self, rn: u8, rm: u8) {
        self.subs_w_shifted(WZR, rn, rm, 0, 0);
    }

    fn madd_w(&mut self, rd: u8, rn: u8, rm: u8, ra: u8) {
        self.emit(
            0x1B00_0000
                | (u32::from(rm & 31) << 16)
                | (u32::from(ra & 31) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    // -- Logical --

    fn logical_w_shifted(
        &mut self,
        base_op: u32,
        rd: u8,
        rn: u8,
        rm: u8,
        shift_type: u8,
        shift_imm: u8,
    ) {
        debug_assert!(shift_type < 4 && shift_imm < 32);
        self.emit(
            base_op
                | (u32::from(shift_type) << 22)
                | (u32::from(rm & 31) << 16)
                | (u32::from(shift_imm) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn and_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x0A00_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn bic_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x0A20_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn orr_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x2A00_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn orn_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x2A20_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn eor_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x4A00_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn ands_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x6A00_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn bics_w_shifted(&mut self, rd: u8, rn: u8, rm: u8, shift_type: u8, shift_imm: u8) {
        self.logical_w_shifted(0x6A20_0000, rd, rn, rm, shift_type, shift_imm);
    }

    fn and_w_bitmask(&mut self, rd: u8, rn: u8, mask: u32) {
        let (immr, imms) =
            try_encode_bitmask32(mask).expect("constant must be a valid 32-bit AArch64 bitmask");
        self.emit(
            0x1200_0000
                | (immr << 16)
                | (imms << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn and_w_imm_or_tmp(&mut self, rd: u8, rn: u8, mask: u32, tmp: u8) {
        if let Some((immr, imms)) = try_encode_bitmask32(mask) {
            self.emit(
                0x1200_0000
                    | (immr << 16)
                    | (imms << 10)
                    | (u32::from(rn & 31) << 5)
                    | u32::from(rd & 31),
            );
        } else {
            self.mov_w_imm(tmp, mask);
            self.and_w_shifted(rd, rn, tmp, 0, 0);
        }
    }

    // -- Bitfield / Shifts / Rotates --

    fn ubfx_w(&mut self, rd: u8, rn: u8, lsb: u8, width: u8) {
        debug_assert!(width >= 1 && u16::from(lsb) + u16::from(width) <= 32);
        let immr = u32::from(lsb);
        let imms = u32::from(lsb + width - 1);
        self.emit(
            0x5300_0000
                | (immr << 16)
                | (imms << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn lsl_w_imm(&mut self, rd: u8, rn: u8, shift: u8) {
        debug_assert!((1..32).contains(&shift));
        let immr = u32::from(32 - shift);
        let imms = u32::from(31 - shift);
        self.emit(
            0x5300_0000
                | (immr << 16)
                | (imms << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn lsr_w_imm(&mut self, rd: u8, rn: u8, shift: u8) {
        debug_assert!((1..32).contains(&shift));
        self.emit(
            0x5300_0000
                | (u32::from(shift) << 16)
                | (31 << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn asr_w_imm(&mut self, rd: u8, rn: u8, shift: u8) {
        debug_assert!((1..32).contains(&shift));
        self.emit(
            0x1300_0000
                | (u32::from(shift) << 16)
                | (31 << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn ror_w_imm(&mut self, rd: u8, rn: u8, shift: u8) {
        debug_assert!((1..32).contains(&shift));
        self.emit(
            0x1380_0000
                | (u32::from(rn & 31) << 16)
                | (u32::from(shift) << 10)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn lsrv_w(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            0x1AC0_2400
                | (u32::from(rm & 31) << 16)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    fn rorv_w(&mut self, rd: u8, rn: u8, rm: u8) {
        self.emit(
            0x1AC0_2C00
                | (u32::from(rm & 31) << 16)
                | (u32::from(rn & 31) << 5)
                | u32::from(rd & 31),
        );
    }

    // -- Native NZCV system register --

    fn mrs_nzcv(&mut self, rt: u8) {
        self.emit(0xD53B_4200 | u32::from(rt & 31));
    }

    fn msr_nzcv(&mut self, rt: u8) {
        self.emit(0xD51B_4200 | u32::from(rt & 31));
    }
}
