//! Pure-Rust x86-64 basic-block JIT for ARMv3 (ARM7DI, 32-bit ARM mode only).
//!
//! Designed for flat RAM + MMIO machines such as the Dreamcast Yamaha AICA
//! sound CPU (2 MiB Wave RAM at `0x0000_0000..0x001F_FFFF`, registers at
//! `0x0080_0000..0x0080_7FFF`). Any unsupported opcode, MMIO access, SPSR
//! restore, or self-modifying write cleanly exits at the exact instruction PC
//! so [`Arm7Tdmi::arm_step`] executes it with 100% interpreter semantics.

#![allow(unsafe_code)]

use std::fmt;

use forge_jit_memory::CodeMemory;

use crate::{ARM_PC, Arm7Tdmi, ArmArch, ArmBus, CONDITION_LUT, ExecutionMode, WORD_SIZE_ARM};

/// Size of the JIT code buffer (2 MiB handles any ARM7 sound driver with room to spare).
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

/// Shared execution context passed in `RBP` to compiled ARMv3 native blocks.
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
    /// Base pointer to 4 KiB SMC code-page bitmap (offset `112`).
    code_pages_ptr: *const u8,
}

const OFF_CPSR: i32 = 64;
const OFF_CYCLES: i32 = 68;
const OFF_NEXT_EVENT: i32 = 72;
const OFF_IO_BASE: i32 = 80;
const OFF_EXIT_PC: i32 = 84;
const OFF_EXIT_REASON: i32 = 88;
const OFF_RAM_PTR: i32 = 96;
const OFF_DISPATCH_PTR: i32 = 104;
const OFF_CODE_PAGES_PTR: i32 = 112;

/// Native x86-64 ARMv3 JIT state (non-persistent cache; safe to drop/recreate).
pub struct Arm7Jit {
    mem: Option<CodeMemory>,
    enter_fn: *const u8,
    exit_stub: *const u8,
    dispatch_stub: *const u8,
    dispatch: Vec<DispatchEntry>,
    code_bitmap: Box<[u8; SMC_BITMAP_BYTES]>,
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
    /// Creates a new x86-64 ARMv3 JIT instance, falling back gracefully to interpreter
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

    /// Returns `true` when native x86-64 JIT execution is active.
    #[inline]
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.mem.is_some() && !self.enter_fn.is_null()
    }

    /// Drops all compiled blocks and resets the SMC word bitmap.
    pub fn invalidate_all(&mut self) {
        self.dispatch.fill(DispatchEntry::default());
        self.code_bitmap.fill(0);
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

    /// Emits `enter_fn`, `exit_stub`, and `dispatch_stub` at the base of `CodeMemory`.
    fn emit_trampolines(&mut self) {
        let Some(mem) = self.mem.as_mut() else {
            return;
        };
        // 1. exit_stub: EAX = exit_pc, EDX = exit_reason, EBX = cycles, RBP = ctx
        let mut a = X64Asm::new();
        a.mov_m32_r32(RBP, OFF_CYCLES, RBX);
        a.mov_m32_r32(RBP, OFF_EXIT_PC, RAX);
        a.mov_m32_r32(RBP, OFF_EXIT_REASON, RDX);
        a.add_rsp_imm8(8);
        a.pop_r64(R15);
        a.pop_r64(R14);
        a.pop_r64(R13);
        a.pop_r64(R12);
        a.pop_r64(RBP);
        a.pop_r64(RBX);
        a.ret();
        let Some(exit_ptr) = mem.push(&a.buf) else {
            self.mem = None;
            return;
        };
        self.exit_stub = exit_ptr;

        // 2. enter_fn(rdi = ctx, rsi = block_ptr)
        let mut a = X64Asm::new();
        a.push_r64(RBX);
        a.push_r64(RBP);
        a.push_r64(R12);
        a.push_r64(R13);
        a.push_r64(R14);
        a.push_r64(R15);
        a.sub_rsp_imm8(8);
        a.mov_r64_r64(RBP, RDI);
        a.mov_r64_m64(R12, RBP, OFF_RAM_PTR);
        a.mov_r64_m64(R13, RBP, OFF_DISPATCH_PTR);
        a.mov_r64_m64(R14, RBP, OFF_CODE_PAGES_PTR);
        a.mov_r32_m32(RBX, RBP, OFF_CYCLES);
        a.mov_r32_m32(R15, RBP, OFF_NEXT_EVENT);
        a.jmp_r64(RSI);
        let Some(enter_ptr) = mem.push(&a.buf) else {
            self.mem = None;
            return;
        };
        self.enter_fn = enter_ptr;

        // 3. dispatch_stub: EAX = target_pc (4-byte aligned), EBX = cycles, R15D = next_event
        let mut a = X64Asm::new();
        // if cycles >= next_event -> EXIT_BUDGET
        a.cmp_r32_r32(RBX, R15);
        let jge_budget = a.jcc_rel32(CC_GE);
        // slot = (eax >> 2) & DISPATCH_MASK; offset = slot << 4
        a.mov_r32_r32(RCX, RAX);
        a.shr_r32_imm8(RCX, 2);
        a.and_r32_imm32(RCX, DISPATCH_MASK);
        a.shl_r64_imm8(RCX, 4);
        // compare dispatch[slot].pc == eax
        a.cmp_m32_idx_r32(R13, RCX, 0, RAX);
        let jne_uncompiled = a.jcc_rel32(CC_NE);
        // jump to dispatch[slot].code
        a.jmp_m64_idx(R13, RCX, 8);

        let budget_pos = a.pos();
        a.patch_rel32(jge_budget, budget_pos);
        a.mov_r32_imm32(RDX, EXIT_BUDGET);
        a.mov_r64_imm64(RCX, exit_ptr as u64);
        a.jmp_r64(RCX);

        let uncomp_pos = a.pos();
        a.patch_rel32(jne_uncompiled, uncomp_pos);
        a.mov_r32_imm32(RDX, EXIT_UNCOMPILED);
        a.mov_r64_imm64(RCX, exit_ptr as u64);
        a.jmp_r64(RCX);

        let Some(disp_ptr) = mem.push(&a.buf) else {
            self.mem = None;
            return;
        };
        self.dispatch_stub = disp_ptr;
    }

    /// Runs ARMv3 (`ArmArch::Armv3`) instructions natively on x86-64 until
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
                // executable `CodeMemory`, follow the `sysv64` calling convention, and only touch
                // `self.ctx`, `wave_ram` (masked by `ram_mask`), `self.dispatch`, and `self.code_pages`.
                unsafe {
                    let func: extern "sysv64" fn(*mut ArmJitCtx, *const u8) =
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
        let mut a = X64Asm::new();
        let exit_stub = self.exit_stub as u64;
        let dispatch_stub = self.dispatch_stub as u64;

        let mut pc = start_pc;
        let mut pending_cycles: i32 = 0;

        for step_idx in 0..MAX_BLOCK_INSTRS {
            if step_idx > 0 && (pc & 0xFFC) == 0 {
                // Stop cleanly at 4 KiB page boundary so SMC page tracking stays compact.
                if pending_cycles > 0 {
                    a.add_r32_imm32(RBX, pending_cycles as u32);
                }
                a.mov_r32_imm32(RAX, pc);
                a.mov_r64_imm64(RCX, dispatch_stub);
                a.jmp_r64(RCX);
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

            // Classify instruction before emitting condition guard so unsupported opcodes
            // exit cleanly without duplicating code.
            let kind = decode_jit_op(opcode, pc);

            // Fast unconditional self-loop (`B .`, `0xEAFF_FFFE`): skip straight to `next_event`!
            if cond == 0xE
                && let JitOp::Branch { link: false, target } = kind
                && target == pc
            {
                a.mov_r32_r32(RBX, R15);
                a.mov_r32_imm32(RAX, pc);
                a.mov_r32_imm32(RDX, EXIT_BUDGET);
                a.mov_r64_imm64(RCX, exit_stub);
                a.jmp_r64(RCX);
                break;
            }

            if matches!(kind, JitOp::Fallback) {
                if pending_cycles > 0 {
                    a.add_r32_imm32(RBX, pending_cycles as u32);
                }
                a.mov_r32_imm32(RAX, pc);
                a.mov_r32_imm32(RDX, EXIT_FALLBACK);
                a.mov_r64_imm64(RCX, exit_stub);
                a.jmp_r64(RCX);
                break;
            }

            // For conditional instructions or instructions that can exit mid-block, flush
            // accumulated `pending_cycles` so any exit sees exact cycle count.
            let can_exit =
                matches!(kind, JitOp::LdrStr { .. } | JitOp::LdmStm { .. } | JitOp::Branch { .. })
                    || (cond != 0xE);
            if can_exit && pending_cycles > 0 {
                a.add_r32_imm32(RBX, pending_cycles as u32);
                pending_cycles = 0;
            }

            // Emit optional condition check (`cond != 0xE`).
            let skip_jcc = if cond != 0xE { Some(emit_cond_skip(&mut a, cond)) } else { None };

            let mut ended_block = false;
            match kind {
                JitOp::Branch { link, target } => {
                    if link {
                        a.mov_m32_imm32(RBP, 14 * 4, next_pc);
                    }
                    a.add_r32_imm32(RBX, 3);
                    a.mov_r32_imm32(RAX, target);
                    a.mov_r64_imm64(RCX, dispatch_stub);
                    a.jmp_r64(RCX);
                    if cond == 0xE {
                        ended_block = true;
                    }
                }
                JitOp::Alu { alu_op, set_flags, rn, rd, op2 } => {
                    emit_alu(&mut a, pc, alu_op, set_flags, rn, rd, op2);
                    if rd == 15 && !matches!(alu_op, 8..=11) {
                        // `rd == PC` with `set_flags == false` (checked in `decode_jit_op`).
                        a.and_r32_imm32(RAX, !3u32);
                        a.add_r32_imm32(RBX, 3);
                        a.mov_r64_imm64(RCX, dispatch_stub);
                        a.jmp_r64(RCX);
                        if cond == 0xE {
                            ended_block = true;
                        }
                    } else if cond != 0xE {
                        a.add_r32_imm32(RBX, 1);
                    } else {
                        pending_cycles += 1;
                    }
                }
                JitOp::LdrStr { is_store, is_byte, pre, up, wb, rn, rd, off } => {
                    emit_ldr_str(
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
                        exit_stub,
                        dispatch_stub,
                    );
                    if !is_store && rd == 15 {
                        if cond == 0xE {
                            ended_block = true;
                        }
                    } else {
                        a.add_r32_imm32(RBX, 1);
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
                        exit_stub,
                        dispatch_stub,
                    );
                    if is_load && (mask & 0x8000) != 0 {
                        if cond == 0xE {
                            ended_block = true;
                        }
                    } else {
                        a.add_r32_imm32(RBX, 1);
                    }
                }
                JitOp::Mul { accumulate, rd, rn, rs, rm } => {
                    // Exact ARMv3 non-S MUL/MLA (`rd != 15`, `rm != rd` or handled via scratch).
                    a.mov_r32_m32(RAX, RBP, (rm as i32) * 4);
                    a.mov_r32_m32(RCX, RBP, (rs as i32) * 4);
                    a.imul_r32_r32(RAX, RCX);
                    if accumulate {
                        a.add_r32_m32(RAX, RBP, (rn as i32) * 4);
                    }
                    a.mov_m32_r32(RBP, (rd as i32) * 4, RAX);
                    // Exact `smul_wait_cycles(rs, extra)` would add 1..5 wait cycles;
                    // compute inline or approximate: wait, let's keep 100% exact cycle counts!
                    emit_smul_cycles(&mut a, RCX, if accumulate { 2 } else { 1 });
                }
                JitOp::Fallback => unreachable!(),
            }

            if let Some(jcc_pos) = skip_jcc {
                // Executed path jumps past the not-taken 1-cycle bump.
                let jmp_done = a.jmp_rel32();
                let not_taken_pos = a.pos();
                a.patch_rel32(jcc_pos, not_taken_pos);
                a.add_r32_imm32(RBX, 1);
                let after_pos = a.pos();
                a.patch_rel32(jmp_done, after_pos);
            }

            if ended_block {
                break;
            }

            pc = next_pc;
            if step_idx + 1 == MAX_BLOCK_INSTRS {
                if pending_cycles > 0 {
                    a.add_r32_imm32(RBX, pending_cycles as u32);
                }
                a.mov_r32_imm32(RAX, pc);
                a.mov_r64_imm64(RCX, dispatch_stub);
                a.jmp_r64(RCX);
            }
        }

        let mem = self.mem.as_mut()?;
        let code_ptr = mem.push(&a.buf)?;
        let slot = ((start_pc >> 2) & DISPATCH_MASK) as usize;
        self.dispatch[slot] = DispatchEntry { pc: start_pc, _pad: 0, code: code_ptr };
        self.blocks_compiled += 1;
        Some(code_ptr)
    }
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
                // Exclude multiply, SWP, MRS/MSR, BX, halfword transfers, reg-shift ALU.
                let bit4 = (opcode >> 4) & 1;
                let bit7 = (opcode >> 7) & 1;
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
                let _ = bit7;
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
            // Post-indexed with W=1 is user-mode translated (`LDRT`/`STRT`) -> fallback.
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

/// Emits condition-not-met skip jump for `cond in 0..=13`. Returns patch offset.
fn emit_cond_skip(a: &mut X64Asm, cond: u32) -> usize {
    match cond {
        0 => {
            // EQ (Z == 1): skip if Z == 0
            a.test_m32_imm32(RBP, OFF_CPSR, 0x4000_0000);
            a.jcc_rel32(CC_E)
        }
        1 => {
            // NE (Z == 0): skip if Z == 1
            a.test_m32_imm32(RBP, OFF_CPSR, 0x4000_0000);
            a.jcc_rel32(CC_NE)
        }
        2 => {
            // CS (C == 1): skip if C == 0
            a.test_m32_imm32(RBP, OFF_CPSR, 0x2000_0000);
            a.jcc_rel32(CC_E)
        }
        3 => {
            // CC (C == 0): skip if C == 1
            a.test_m32_imm32(RBP, OFF_CPSR, 0x2000_0000);
            a.jcc_rel32(CC_NE)
        }
        4 => {
            // MI (N == 1): skip if N == 0
            a.test_m32_imm32(RBP, OFF_CPSR, 0x8000_0000);
            a.jcc_rel32(CC_E)
        }
        5 => {
            // PL (N == 0): skip if N == 1
            a.test_m32_imm32(RBP, OFF_CPSR, 0x8000_0000);
            a.jcc_rel32(CC_NE)
        }
        _ => {
            // General exact LUT check: `CONDITION_LUT[cond] & (1 << (cpsr >> 28))`.
            a.mov_r32_m32(RCX, RBP, OFF_CPSR);
            a.shr_r32_imm8(RCX, 28);
            a.mov_r32_imm32(RAX, u32::from(CONDITION_LUT[(cond & 0xF) as usize]));
            a.bt_r32_r32(RAX, RCX);
            a.jcc_rel32(CC_AE) // JNC (CF == 0 -> condition not met -> skip)
        }
    }
}

/// Loads shifted `op2` into `EDX`; if `want_carry` is true and shifter updates carry,
/// stores carry bit (0 or 1) in `R8D` and returns `true`; returns `false` if CPSR.C is preserved.
fn emit_op2(a: &mut X64Asm, pc: u32, op2: AluOp2, want_carry: bool) -> bool {
    match op2 {
        AluOp2::Imm { val, carry } => {
            a.mov_r32_imm32(RDX, val);
            if want_carry && let Some(c) = carry {
                a.mov_r32_imm32(R8, u32::from(c));
                return true;
            }
            false
        }
        AluOp2::RegImmShift { rm, shift_type, shift_imm } => {
            if rm == 15 {
                a.mov_r32_imm32(RDX, pc.wrapping_add(8));
            } else {
                a.mov_r32_m32(RDX, RBP, (rm as i32) * 4);
            }
            match shift_type {
                0 => {
                    // LSL
                    if shift_imm == 0 {
                        false
                    } else {
                        if want_carry {
                            a.mov_r32_r32(R8, RDX);
                            a.shr_r32_imm8(R8, 32 - shift_imm);
                            a.and_r32_imm32(R8, 1);
                        }
                        a.shl_r32_imm8(RDX, shift_imm);
                        want_carry
                    }
                }
                1 => {
                    // LSR
                    if shift_imm == 0 {
                        if want_carry {
                            a.mov_r32_r32(R8, RDX);
                            a.shr_r32_imm8(R8, 31);
                        }
                        a.xor_r32_r32(RDX, RDX);
                        want_carry
                    } else {
                        if want_carry {
                            a.mov_r32_r32(R8, RDX);
                            if shift_imm > 1 {
                                a.shr_r32_imm8(R8, shift_imm - 1);
                            }
                            a.and_r32_imm32(R8, 1);
                        }
                        a.shr_r32_imm8(RDX, shift_imm);
                        want_carry
                    }
                }
                2 => {
                    // ASR
                    if shift_imm == 0 {
                        if want_carry {
                            a.mov_r32_r32(R8, RDX);
                            a.shr_r32_imm8(R8, 31);
                        }
                        a.sar_r32_imm8(RDX, 31);
                        want_carry
                    } else {
                        if want_carry {
                            a.mov_r32_r32(R8, RDX);
                            if shift_imm > 1 {
                                a.shr_r32_imm8(R8, shift_imm - 1);
                            }
                            a.and_r32_imm32(R8, 1);
                        }
                        a.sar_r32_imm8(RDX, shift_imm);
                        want_carry
                    }
                }
                _ => {
                    // ROR (`shift_imm != 0` guaranteed by `decode_jit_op`)
                    if want_carry {
                        a.mov_r32_r32(R8, RDX);
                        if shift_imm > 1 {
                            a.shr_r32_imm8(R8, shift_imm - 1);
                        }
                        a.and_r32_imm32(R8, 1);
                    }
                    a.ror_r32_imm8(RDX, shift_imm);
                    want_carry
                }
            }
        }
    }
}

/// Emits ALU operation; if `rd == 15` (and writable), result is left in `EAX`.
fn emit_alu(a: &mut X64Asm, pc: u32, alu_op: u8, set_flags: bool, rn: u8, rd: u8, op2: AluOp2) {
    let is_logical = matches!(alu_op, 0 | 1 | 8 | 9 | 12 | 13 | 14 | 15);
    let has_shifter_c = emit_op2(a, pc, op2, set_flags && is_logical);

    let needs_rn = !matches!(alu_op, 13 | 15);
    if needs_rn {
        if rn == 15 {
            a.mov_r32_imm32(RAX, pc.wrapping_add(8));
        } else {
            a.mov_r32_m32(RAX, RBP, (rn as i32) * 4);
        }
    }

    let mut do_write = true;
    match alu_op {
        0 => a.and_r32_r32(RAX, RDX), // AND
        1 => a.xor_r32_r32(RAX, RDX), // EOR
        2 => a.sub_r32_r32(RAX, RDX), // SUB
        3 => {
            // RSB: op2 - rn
            a.sub_r32_r32(RDX, RAX);
            a.mov_r32_r32(RAX, RDX);
        }
        4 => a.add_r32_r32(RAX, RDX), // ADD
        8 => {
            // TST
            do_write = false;
            a.and_r32_r32(RAX, RDX);
        }
        9 => {
            // TEQ
            do_write = false;
            a.xor_r32_r32(RAX, RDX);
        }
        10 => {
            // CMP
            do_write = false;
            a.sub_r32_r32(RAX, RDX);
        }
        11 => {
            // CMN
            do_write = false;
            a.add_r32_r32(RAX, RDX);
        }
        12 => a.or_r32_r32(RAX, RDX),  // ORR
        13 => a.mov_r32_r32(RAX, RDX), // MOV
        14 => {
            // BIC: rn & !op2
            a.not_r32(RDX);
            a.and_r32_r32(RAX, RDX);
        }
        15 => {
            // MVN: !op2
            a.mov_r32_r32(RAX, RDX);
            a.not_r32(RAX);
        }
        _ => unreachable!(),
    }

    if set_flags {
        if is_logical {
            // Logical flags: update N, Z (and C if shifter produced carry), preserve V & bits 27:24.
            a.test_r32_r32(RAX, RAX);
            a.setcc_r8(CC_S, RCX); // N -> cl
            a.setcc_r8(CC_E, RSI); // Z -> sil
            a.movzx_r32_r8(RCX, RCX);
            a.movzx_r32_r8(RSI, RSI);
            a.shl_r32_imm8(RCX, 31);
            a.shl_r32_imm8(RSI, 30);
            a.or_r32_r32(RCX, RSI);
            if has_shifter_c {
                a.shl_r32_imm8(R8, 29);
                a.or_r32_r32(RCX, R8);
                a.mov_r32_m32(RSI, RBP, OFF_CPSR);
                a.and_r32_imm32(RSI, 0x1FFF_FFFF);
                a.or_r32_r32(RSI, RCX);
                a.mov_m32_r32(RBP, OFF_CPSR, RSI);
            } else {
                a.mov_r32_m32(RSI, RBP, OFF_CPSR);
                a.and_r32_imm32(RSI, 0x3FFF_FFFF);
                a.or_r32_r32(RSI, RCX);
                a.mov_m32_r32(RBP, OFF_CPSR, RSI);
            }
        } else {
            // Arithmetic flags (ADD/CMN: ARM C = x86 CF; SUB/CMP/RSB: ARM C = !x86 CF).
            // Matches `Psr::set_nzcv` (clears bits 27:24).
            let is_sub = matches!(alu_op, 2 | 3 | 10);
            a.setcc_r8(CC_S, RCX); // N
            a.setcc_r8(CC_E, RSI); // Z
            a.setcc_r8(if is_sub { CC_AE } else { CC_B }, R8); // ARM C
            a.setcc_r8(CC_O, R9); // V
            a.movzx_r32_r8(RCX, RCX);
            a.movzx_r32_r8(RSI, RSI);
            a.movzx_r32_r8(R8, R8);
            a.movzx_r32_r8(R9, R9);
            a.shl_r32_imm8(RCX, 31);
            a.shl_r32_imm8(RSI, 30);
            a.shl_r32_imm8(R8, 29);
            a.shl_r32_imm8(R9, 28);
            a.or_r32_r32(RCX, RSI);
            a.or_r32_r32(RCX, R8);
            a.or_r32_r32(RCX, R9);
            a.mov_r32_m32(RSI, RBP, OFF_CPSR);
            a.and_r32_imm32(RSI, 0x00FF_FFFF);
            a.or_r32_r32(RSI, RCX);
            a.mov_m32_r32(RBP, OFF_CPSR, RSI);
        }
    }

    if do_write && rd != 15 {
        a.mov_m32_r32(RBP, (rd as i32) * 4, RAX);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_ldr_str(
    a: &mut X64Asm,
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
    exit_stub: u64,
    dispatch_stub: u64,
) {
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
            let aligned = (addr & (ram_mask & !3)) as i32;
            a.mov_r32_m32(RAX, R12, aligned);
            let rot = (addr & 3) * 8;
            if rot != 0 {
                a.ror_r32_imm8(RAX, rot as u8);
            }
            if rd == 15 {
                a.and_r32_imm32(RAX, !3u32);
                a.add_r32_imm32(RBX, 3);
                a.mov_r64_imm64(RCX, dispatch_stub);
                a.jmp_r64(RCX);
            } else {
                a.mov_m32_r32(RBP, (rd as i32) * 4, RAX);
            }
            return;
        }
    }

    // Compute `base` in RAX, `indexed` in RDX, `addr` in R8.
    if rn == 15 {
        a.mov_r32_imm32(RAX, pc.wrapping_add(8));
    } else {
        a.mov_r32_m32(RAX, RBP, (rn as i32) * 4);
    }
    match off {
        LdrOffset::Imm(imm) => {
            a.mov_r32_r32(RDX, RAX);
            if imm != 0 {
                if up {
                    a.add_r32_imm32(RDX, imm);
                } else {
                    a.sub_r32_imm32(RDX, imm);
                }
            }
        }
        LdrOffset::RegShift { rm, shift_type, shift_imm } => {
            a.mov_r32_m32(RCX, RBP, (rm as i32) * 4);
            match shift_type {
                0 => {
                    if shift_imm != 0 {
                        a.shl_r32_imm8(RCX, shift_imm);
                    }
                }
                1 => {
                    if shift_imm == 0 {
                        a.xor_r32_r32(RCX, RCX);
                    } else {
                        a.shr_r32_imm8(RCX, shift_imm);
                    }
                }
                2 => {
                    if shift_imm == 0 {
                        a.sar_r32_imm8(RCX, 31);
                    } else {
                        a.sar_r32_imm8(RCX, shift_imm);
                    }
                }
                _ => a.ror_r32_imm8(RCX, shift_imm),
            }
            a.mov_r32_r32(RDX, RAX);
            if up {
                a.add_r32_r32(RDX, RCX);
            } else {
                a.sub_r32_r32(RDX, RCX);
            }
        }
    }

    // R8D = address
    a.mov_r32_r32(R8, if pre { RDX } else { RAX });

    // MMIO check: if addr >= io_base -> EXIT_FALLBACK (before any register/RAM mutation!).
    a.cmp_r32_m32(R8, RBP, OFF_IO_BASE);
    let jae_mmio = a.jcc_rel32(CC_AE);

    // Mask address into RAM in R9D.
    a.mov_r32_r32(R9, R8);
    a.and_r32_imm32(R9, if is_byte { ram_mask } else { ram_mask & !3 });

    if is_store {
        // Exact 1-bit-per-word SMC check: `bt [r14], (r9 >> 2); jc EXIT_SMC`.
        a.mov_r32_r32(RCX, R9);
        a.shr_r32_imm8(RCX, 2);
        a.bt_m_r64(R14, RCX);
        let jc_smc = a.jcc_rel32(CC_B);

        // Load value to store into EAX (`rd == 15` stores `pc + 12`).
        if rd == 15 {
            a.mov_r32_imm32(RAX, pc.wrapping_add(12));
        } else {
            a.mov_r32_m32(RAX, RBP, (rd as i32) * 4);
        }
        if is_byte {
            a.mov_m8_idx_r8(R12, R9, RAX);
        } else {
            a.mov_m32_idx_r32(R12, R9, 0, RAX);
        }
        if wb {
            a.mov_m32_r32(RBP, (rn as i32) * 4, RDX);
        }
        let jmp_ok = a.jmp_rel32();

        // SMC exit stub
        let smc_pos = a.pos();
        a.patch_rel32(jc_smc, smc_pos);
        a.mov_r32_imm32(RAX, pc);
        a.mov_r32_imm32(RDX, EXIT_SMC);
        a.mov_r64_imm64(RCX, exit_stub);
        a.jmp_r64(RCX);

        // MMIO fallback exit stub
        let mmio_pos = a.pos();
        a.patch_rel32(jae_mmio, mmio_pos);
        a.mov_r32_imm32(RAX, pc);
        a.mov_r32_imm32(RDX, EXIT_FALLBACK);
        a.mov_r64_imm64(RCX, exit_stub);
        a.jmp_r64(RCX);

        let done_pos = a.pos();
        a.patch_rel32(jmp_ok, done_pos);
    } else {
        if is_byte {
            a.movzx_r32_m8_idx(RAX, R12, R9);
        } else {
            a.mov_r32_m32_idx(RAX, R12, R9, 0);
            // ARMv3 unaligned LDR rotates right by `(addr & 3) * 8`.
            a.mov_r32_r32(RCX, R8);
            a.and_r32_imm32(RCX, 3);
            a.shl_r32_imm8(RCX, 3);
            a.ror_r32_cl(RAX);
        }
        if wb {
            a.mov_m32_r32(RBP, (rn as i32) * 4, RDX);
        }
        if rd == 15 {
            a.and_r32_imm32(RAX, !3u32);
            a.add_r32_imm32(RBX, 3);
            a.mov_r64_imm64(RCX, dispatch_stub);
            a.jmp_r64(RCX);
        } else {
            a.mov_m32_r32(RBP, (rd as i32) * 4, RAX);
        }
        let jmp_ok = a.jmp_rel32();

        let mmio_pos = a.pos();
        a.patch_rel32(jae_mmio, mmio_pos);
        a.mov_r32_imm32(RAX, pc);
        a.mov_r32_imm32(RDX, EXIT_FALLBACK);
        a.mov_r64_imm64(RCX, exit_stub);
        a.jmp_r64(RCX);

        let done_pos = a.pos();
        a.patch_rel32(jmp_ok, done_pos);
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_ldm_stm(
    a: &mut X64Asm,
    pc: u32,
    is_load: bool,
    pre: bool,
    up: bool,
    wb: bool,
    rn: u8,
    mask: u16,
    ram_mask: u32,
    io_base: u32,
    exit_stub: u64,
    dispatch_stub: u64,
) {
    let count = mask.count_ones();
    let span = count * 4;
    // Load base in EAX, compute `cur` (lowest transfer address) in R8D and `final_rn` in RDX.
    a.mov_r32_m32(RAX, RBP, (rn as i32) * 4);
    a.mov_r32_r32(R8, RAX);
    a.mov_r32_r32(RDX, RAX);
    if up {
        a.add_r32_imm32(RDX, span);
        if pre {
            a.add_r32_imm32(R8, 4);
        }
    } else {
        a.sub_r32_imm32(RDX, span);
        a.sub_r32_imm32(R8, span);
        if !pre {
            a.add_r32_imm32(R8, 4);
        }
    }

    // Ensure entire `[cur, cur + span)` stays strictly within RAM (`< io_base`) without wrap.
    a.cmp_r32_imm32(R8, io_base.saturating_sub(span));
    let jae_mmio = a.jcc_rel32(CC_AE);

    // For STM, test exact 1-bit-per-word SMC bitmap for every stored word before writing RAM.
    let mut smc_jumps = Vec::new();
    if !is_load {
        for idx in 0..count {
            a.mov_r32_r32(RCX, R8);
            if idx != 0 {
                a.add_r32_imm32(RCX, idx * 4);
            }
            a.and_r32_imm32(RCX, ram_mask);
            a.shr_r32_imm8(RCX, 2);
            a.bt_m_r64(R14, RCX);
            smc_jumps.push(a.jcc_rel32(CC_B));
        }
    }

    let word_mask = ram_mask & !3;
    let mut off = 0u32;
    for reg in 0..16u32 {
        if (mask & (1 << reg)) == 0 {
            continue;
        }
        a.mov_r32_r32(R9, R8);
        if off != 0 {
            a.add_r32_imm32(R9, off);
        }
        a.and_r32_imm32(R9, word_mask);
        if is_load {
            a.mov_r32_m32_idx(RAX, R12, R9, 0);
            if reg == 15 {
                // Save loaded PC in RSI until writeback completes.
                a.mov_r32_r32(RSI, RAX);
            } else {
                a.mov_m32_r32(RBP, (reg as i32) * 4, RAX);
            }
        } else {
            if reg == 15 {
                a.mov_r32_imm32(RAX, pc.wrapping_add(12));
            } else {
                a.mov_r32_m32(RAX, RBP, (reg as i32) * 4);
            }
            a.mov_m32_idx_r32(R12, R9, 0, RAX);
        }
        off += 4;
    }

    if wb && (!is_load || (mask & (1 << rn)) == 0) {
        a.mov_m32_r32(RBP, (rn as i32) * 4, RDX);
    }

    if is_load && (mask & 0x8000) != 0 {
        a.mov_r32_r32(RAX, RSI);
        a.and_r32_imm32(RAX, !3u32);
        a.add_r32_imm32(RBX, 3);
        a.mov_r64_imm64(RCX, dispatch_stub);
        a.jmp_r64(RCX);
    }

    let jmp_ok = a.jmp_rel32();

    if !smc_jumps.is_empty() {
        let smc_pos = a.pos();
        for j in smc_jumps {
            a.patch_rel32(j, smc_pos);
        }
        a.mov_r32_imm32(RAX, pc);
        a.mov_r32_imm32(RDX, EXIT_SMC);
        a.mov_r64_imm64(RCX, exit_stub);
        a.jmp_r64(RCX);
    }

    let mmio_pos = a.pos();
    a.patch_rel32(jae_mmio, mmio_pos);
    a.mov_r32_imm32(RAX, pc);
    a.mov_r32_imm32(RDX, EXIT_FALLBACK);
    a.mov_r64_imm64(RCX, exit_stub);
    a.jmp_r64(RCX);

    let done_pos = a.pos();
    a.patch_rel32(jmp_ok, done_pos);
}

/// Emits exact `1 + smul_wait_cycles(rs, base_extra - 1)` cycle update into `EBX`.
fn emit_smul_cycles(a: &mut X64Asm, rs_reg: u8, base_cycles: u32) {
    // base_cycles = 1 (MUL) or 2 (MLA), plus 1..4 Booth early-termination cycles.
    a.add_r32_imm32(RBX, base_cycles + 1);
    // Check if `(rs & 0xFFFF_FF00) == 0 || == 0xFFFF_FF00` -> done (+1).
    a.mov_r32_r32(RDX, rs_reg);
    a.and_r32_imm32(RDX, 0xFFFF_FF00);
    a.test_r32_r32(RDX, RDX);
    let je1 = a.jcc_rel32(CC_E);
    a.cmp_r32_imm32(RDX, 0xFFFF_FF00);
    let je2 = a.jcc_rel32(CC_E);

    a.add_r32_imm32(RBX, 1);
    a.mov_r32_r32(RDX, rs_reg);
    a.and_r32_imm32(RDX, 0xFFFF_0000);
    a.test_r32_r32(RDX, RDX);
    let je3 = a.jcc_rel32(CC_E);
    a.cmp_r32_imm32(RDX, 0xFFFF_0000);
    let je4 = a.jcc_rel32(CC_E);

    a.add_r32_imm32(RBX, 1);
    a.mov_r32_r32(RDX, rs_reg);
    a.and_r32_imm32(RDX, 0xFF00_0000);
    a.test_r32_r32(RDX, RDX);
    let je5 = a.jcc_rel32(CC_E);
    a.cmp_r32_imm32(RDX, 0xFF00_0000);
    let je6 = a.jcc_rel32(CC_E);

    a.add_r32_imm32(RBX, 1);
    let done = a.pos();
    for j in [je1, je2, je3, je4, je5, je6] {
        a.patch_rel32(j, done);
    }
}

// ---------------------------------------------------------------------------
// Minimal self-contained x86-64 assembler (zero external dependencies)
// ---------------------------------------------------------------------------

const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSP: u8 = 4;
const RBP: u8 = 5;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R8: u8 = 8;
const R9: u8 = 9;
const R12: u8 = 12;
const R13: u8 = 13;
const R14: u8 = 14;
const R15: u8 = 15;

const CC_O: u8 = 0x0;
const CC_B: u8 = 0x2;
const CC_AE: u8 = 0x3;
const CC_E: u8 = 0x4;
const CC_NE: u8 = 0x5;
const CC_S: u8 = 0x8;
const CC_GE: u8 = 0xD;

struct X64Asm {
    buf: Vec<u8>,
}

impl X64Asm {
    fn new() -> Self {
        Self { buf: Vec::with_capacity(512) }
    }

    #[inline]
    fn pos(&self) -> usize {
        self.buf.len()
    }

    #[inline]
    fn emit(&mut self, b: u8) {
        self.buf.push(b);
    }

    #[inline]
    fn emit_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn emit_i32(&mut self, v: i32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn emit_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8) {
        let bits = 0x40
            | (u8::from(w) << 3)
            | (u8::from(r >= 8) << 2)
            | (u8::from(x >= 8) << 1)
            | u8::from(b >= 8);
        if bits != 0x40 {
            self.emit(bits);
        }
    }

    #[inline]
    fn rex_byte(&mut self, r: u8, b: u8) {
        let bits = 0x40 | (u8::from(r >= 8) << 2) | u8::from(b >= 8);
        // Byte regs `SIL`/`DIL`/`SPL`/`BPL` (4..7) require a REX prefix.
        if bits != 0x40 || r >= 4 || b >= 4 {
            self.emit(bits);
        }
    }

    #[inline]
    fn modrm_reg(&mut self, reg: u8, rm: u8) {
        self.emit(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }

    /// Emits ModRM (+ SIB if base is RSP/R12) + disp8/disp32 for `[base + disp]`.
    fn modrm_disp(&mut self, reg: u8, base: u8, disp: i32) {
        let r = (reg & 7) << 3;
        let b = base & 7;
        if disp == 0 && b != 5 {
            self.emit(r | b);
            if b == 4 {
                self.emit(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.emit(0x40 | r | b);
            if b == 4 {
                self.emit(0x24);
            }
            self.emit(disp as i8 as u8);
        } else {
            self.emit(0x80 | r | b);
            if b == 4 {
                self.emit(0x24);
            }
            self.emit_i32(disp);
        }
    }

    /// Emits ModRM + SIB (+ disp) for `[base + idx*1 + disp]` (idx must not be RSP/4).
    fn modrm_sib(&mut self, reg: u8, base: u8, idx: u8, disp: i32) {
        debug_assert!(idx != RSP);
        let r = (reg & 7) << 3;
        let b = base & 7;
        let x = (idx & 7) << 3;
        if disp == 0 && b != 5 {
            self.emit(r | 4);
            self.emit(x | b);
        } else if (-128..=127).contains(&disp) {
            self.emit(0x40 | r | 4);
            self.emit(x | b);
            self.emit(disp as i8 as u8);
        } else {
            self.emit(0x80 | r | 4);
            self.emit(x | b);
            self.emit_i32(disp);
        }
    }

    fn push_r64(&mut self, r: u8) {
        if r >= 8 {
            self.emit(0x41);
        }
        self.emit(0x50 + (r & 7));
    }

    fn pop_r64(&mut self, r: u8) {
        if r >= 8 {
            self.emit(0x41);
        }
        self.emit(0x58 + (r & 7));
    }

    fn ret(&mut self) {
        self.emit(0xC3);
    }

    fn sub_rsp_imm8(&mut self, imm: u8) {
        self.emit(0x48);
        self.emit(0x83);
        self.emit(0xEC);
        self.emit(imm);
    }

    fn add_rsp_imm8(&mut self, imm: u8) {
        self.emit(0x48);
        self.emit(0x83);
        self.emit(0xC4);
        self.emit(imm);
    }

    fn mov_r64_r64(&mut self, dst: u8, src: u8) {
        self.rex(true, src, 0, dst);
        self.emit(0x89);
        self.modrm_reg(src, dst);
    }

    fn mov_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst);
        self.emit(0x89);
        self.modrm_reg(src, dst);
    }

    fn mov_r32_imm32(&mut self, dst: u8, imm: u32) {
        if imm == 0 {
            self.xor_r32_r32(dst, dst);
            return;
        }
        self.rex(false, 0, 0, dst);
        self.emit(0xB8 + (dst & 7));
        self.emit_u32(imm);
    }

    fn mov_r64_imm64(&mut self, dst: u8, imm: u64) {
        self.rex(true, 0, 0, dst);
        self.emit(0xB8 + (dst & 7));
        self.emit_u64(imm);
    }

    fn mov_r64_m64(&mut self, dst: u8, base: u8, disp: i32) {
        self.rex(true, dst, 0, base);
        self.emit(0x8B);
        self.modrm_disp(dst, base, disp);
    }

    fn mov_r32_m32(&mut self, dst: u8, base: u8, disp: i32) {
        self.rex(false, dst, 0, base);
        self.emit(0x8B);
        self.modrm_disp(dst, base, disp);
    }

    fn mov_m32_r32(&mut self, base: u8, disp: i32, src: u8) {
        self.rex(false, src, 0, base);
        self.emit(0x89);
        self.modrm_disp(src, base, disp);
    }

    fn mov_m32_imm32(&mut self, base: u8, disp: i32, imm: u32) {
        self.rex(false, 0, 0, base);
        self.emit(0xC7);
        self.modrm_disp(0, base, disp);
        self.emit_u32(imm);
    }

    fn mov_r32_m32_idx(&mut self, dst: u8, base: u8, idx: u8, disp: i32) {
        self.rex(false, dst, idx, base);
        self.emit(0x8B);
        self.modrm_sib(dst, base, idx, disp);
    }

    fn mov_m32_idx_r32(&mut self, base: u8, idx: u8, disp: i32, src: u8) {
        self.rex(false, src, idx, base);
        self.emit(0x89);
        self.modrm_sib(src, base, idx, disp);
    }

    fn movzx_r32_m8_idx(&mut self, dst: u8, base: u8, idx: u8) {
        self.rex(false, dst, idx, base);
        self.emit(0x0F);
        self.emit(0xB6);
        self.modrm_sib(dst, base, idx, 0);
    }

    fn mov_m8_idx_r8(&mut self, base: u8, idx: u8, src: u8) {
        let bits =
            0x40 | (u8::from(src >= 8) << 2) | (u8::from(idx >= 8) << 1) | u8::from(base >= 8);
        if bits != 0x40 || src >= 4 {
            self.emit(bits);
        }
        self.emit(0x88);
        self.modrm_sib(src, base, idx, 0);
    }

    fn movzx_r32_r8(&mut self, dst: u8, src: u8) {
        self.rex_byte(dst, src);
        self.emit(0x0F);
        self.emit(0xB6);
        self.modrm_reg(dst, src);
    }

    fn cmp_m32_idx_r32(&mut self, base: u8, idx: u8, disp: i32, src: u8) {
        self.rex(false, src, idx, base);
        self.emit(0x39);
        self.modrm_sib(src, base, idx, disp);
    }

    fn cmp_r32_r32(&mut self, a: u8, b: u8) {
        self.rex(false, b, 0, a);
        self.emit(0x39);
        self.modrm_reg(b, a);
    }

    fn cmp_r32_m32(&mut self, a: u8, base: u8, disp: i32) {
        self.rex(false, a, 0, base);
        self.emit(0x3B);
        self.modrm_disp(a, base, disp);
    }

    fn cmp_r32_imm32(&mut self, dst: u8, imm: u32) {
        self.rex(false, 0, 0, dst);
        self.emit(0x81);
        self.modrm_reg(7, dst);
        self.emit_u32(imm);
    }

    fn test_r32_r32(&mut self, a: u8, b: u8) {
        self.rex(false, b, 0, a);
        self.emit(0x85);
        self.modrm_reg(b, a);
    }

    fn test_m32_imm32(&mut self, base: u8, disp: i32, imm: u32) {
        self.rex(false, 0, 0, base);
        self.emit(0xF7);
        self.modrm_disp(0, base, disp);
        self.emit_u32(imm);
    }

    fn bt_r32_r32(&mut self, val: u8, bit: u8) {
        self.rex(false, bit, 0, val);
        self.emit(0x0F);
        self.emit(0xA3);
        self.modrm_reg(bit, val);
    }

    /// `bt qword ptr [base], bit_reg` (64-bit bit offset in `bit_reg`, sets CF to bit value).
    fn bt_m_r64(&mut self, base: u8, bit_reg: u8) {
        self.rex(true, bit_reg, 0, base);
        self.emit(0x0F);
        self.emit(0xA3);
        self.modrm_disp(bit_reg, base, 0);
    }

    fn add_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst);
        self.emit(0x01);
        self.modrm_reg(src, dst);
    }

    fn add_r32_m32(&mut self, dst: u8, base: u8, disp: i32) {
        self.rex(false, dst, 0, base);
        self.emit(0x03);
        self.modrm_disp(dst, base, disp);
    }

    fn add_r32_imm32(&mut self, dst: u8, imm: u32) {
        self.rex(false, 0, 0, dst);
        if (imm as i32) >= -128 && (imm as i32) <= 127 {
            self.emit(0x83);
            self.modrm_reg(0, dst);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_reg(0, dst);
            self.emit_u32(imm);
        }
    }

    fn sub_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst);
        self.emit(0x29);
        self.modrm_reg(src, dst);
    }

    fn sub_r32_imm32(&mut self, dst: u8, imm: u32) {
        self.rex(false, 0, 0, dst);
        if (imm as i32) >= -128 && (imm as i32) <= 127 {
            self.emit(0x83);
            self.modrm_reg(5, dst);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_reg(5, dst);
            self.emit_u32(imm);
        }
    }

    fn and_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst);
        self.emit(0x21);
        self.modrm_reg(src, dst);
    }

    fn and_r32_imm32(&mut self, dst: u8, imm: u32) {
        self.rex(false, 0, 0, dst);
        if (imm as i32) >= -128 && (imm as i32) <= 127 {
            self.emit(0x83);
            self.modrm_reg(4, dst);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_reg(4, dst);
            self.emit_u32(imm);
        }
    }

    fn or_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst);
        self.emit(0x09);
        self.modrm_reg(src, dst);
    }

    fn xor_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, src, 0, dst);
        self.emit(0x31);
        self.modrm_reg(src, dst);
    }

    fn not_r32(&mut self, dst: u8) {
        self.rex(false, 0, 0, dst);
        self.emit(0xF7);
        self.modrm_reg(2, dst);
    }

    fn imul_r32_r32(&mut self, dst: u8, src: u8) {
        self.rex(false, dst, 0, src);
        self.emit(0x0F);
        self.emit(0xAF);
        self.modrm_reg(dst, src);
    }

    fn shl_r32_imm8(&mut self, dst: u8, imm: u8) {
        self.rex(false, 0, 0, dst);
        self.emit(0xC1);
        self.modrm_reg(4, dst);
        self.emit(imm);
    }

    fn shl_r64_imm8(&mut self, dst: u8, imm: u8) {
        self.rex(true, 0, 0, dst);
        self.emit(0xC1);
        self.modrm_reg(4, dst);
        self.emit(imm);
    }

    fn shr_r32_imm8(&mut self, dst: u8, imm: u8) {
        self.rex(false, 0, 0, dst);
        self.emit(0xC1);
        self.modrm_reg(5, dst);
        self.emit(imm);
    }

    fn sar_r32_imm8(&mut self, dst: u8, imm: u8) {
        self.rex(false, 0, 0, dst);
        self.emit(0xC1);
        self.modrm_reg(7, dst);
        self.emit(imm);
    }

    fn ror_r32_imm8(&mut self, dst: u8, imm: u8) {
        self.rex(false, 0, 0, dst);
        self.emit(0xC1);
        self.modrm_reg(1, dst);
        self.emit(imm);
    }

    fn ror_r32_cl(&mut self, dst: u8) {
        self.rex(false, 0, 0, dst);
        self.emit(0xD3);
        self.modrm_reg(1, dst);
    }

    fn setcc_r8(&mut self, cc: u8, dst: u8) {
        self.rex_byte(0, dst);
        self.emit(0x0F);
        self.emit(0x90 + cc);
        self.modrm_reg(0, dst);
    }

    fn jmp_r64(&mut self, reg: u8) {
        self.rex(false, 0, 0, reg);
        self.emit(0xFF);
        self.modrm_reg(4, reg);
    }

    fn jmp_m64_idx(&mut self, base: u8, idx: u8, disp: i32) {
        self.rex(false, 0, idx, base);
        self.emit(0xFF);
        self.modrm_sib(4, base, idx, disp);
    }

    fn jmp_rel32(&mut self) -> usize {
        self.emit(0xE9);
        let at = self.buf.len();
        self.emit_i32(0);
        at
    }

    fn jcc_rel32(&mut self, cc: u8) -> usize {
        self.emit(0x0F);
        self.emit(0x80 + cc);
        let at = self.buf.len();
        self.emit_i32(0);
        at
    }

    fn patch_rel32(&mut self, at: usize, target: usize) {
        let rel = (target as isize - (at as isize + 4)) as i32;
        self.buf[at..at + 4].copy_from_slice(&rel.to_le_bytes());
    }
}
