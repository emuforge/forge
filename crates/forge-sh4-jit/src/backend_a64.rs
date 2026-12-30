//! Native AArch64 (+ 128-bit NEON) SH-4 basic-block compiler and AAPCS64 trampolines.
//!
//! Targets macOS Apple Silicon (`MAP_JIT`), Android ARM64, Linux AArch64, and Windows ARM64:
//! - Pinned callee-saved registers (`X19..=X28`; `X18` is NEVER touched for Darwin/Windows):
//!   - `X19`: `&mut Sh4JitContext`
//!   - `X20`: `&mut Sh4::r[0]` (`R0..R15`)
//!   - `X21`: `&mut Sh4::fr[0]` (`FR0..FR15`)
//!   - `X22`: Main RAM slice pointer (`ram_base`, e.g., `0x0C00_0000`)
//!   - `X23`: live `cycles: u64`
//!   - `X24`: live `limit: u64`
//!   - `X25`: `SmcBitmap::code_pages` pointer (inline L1 4 KiB SMC filter)
//!   - `X26`: `SoftTlbEntry` base pointer (inline 4 KiB software TLB for `MMUCR.AT == 1`)
//!   - `X27`: `DispatchEntry` table base pointer (fast indirect dispatch)
//!   - `X28`: `&mut Sh4::xf[0]` (`XF0..XF15`, zero-load `FRCHG`/`FTRV`)
//! - Only caller-saved NEON registers `V0..=V7` and `V16..=V23` are used (`V8..=V15` untouched).
//! - Full feature parity with `backend_x64.rs` including direct `B imm26` chaining,
//!   inline L1+L2 SMC, inline 4 KiB soft-TLB, inline 8 KiB OCRAM, exact JIT idle-loop
//!   fast-forwarding, 8-instruction `LDP Q`/`STP Q` `FRCHG`, native NEON `f64x2` `FTRV`/`FIPR`,
//!   and inline ISR system registers.

#![forbid(unsafe_code)]

use core::mem::offset_of;

use forge_sh4::{fpscr, fpu::QNAN_F32, fpu::QNAN_F64, sr};

use crate::a64::{AsmA64, Cond, Label, Reg, VReg};
use crate::common::{
    BranchKind, CompileConfig, CompiledBlock, JmpPatch, MAX_BLOCK_INSNS, classify_branch,
    classify_spin_op, is_slot_prohibited,
};
use crate::context::{
    DISPATCH_MASK, DispatchEntry, SOFT_TLB_MASK, Sh4JitContext, SoftTlbEntry, exit_reason,
};

/// Pinned callee-saved host registers (AAPCS64).
const CTX: Reg = Reg::X19;
const R_PTR: Reg = Reg::X20;
const FR_PTR: Reg = Reg::X21;
const RAM_PTR: Reg = Reg::X22;
const CYC: Reg = Reg::X23;
const LIM: Reg = Reg::X24;
const CODE_PAGES: Reg = Reg::X25;
const SOFT_TLB: Reg = Reg::X26;
const DISP_PTR: Reg = Reg::X27;
const XF_PTR: Reg = Reg::X28;

/// Byte offsets into [`Sh4JitContext`].
const OFF_R_PTR: u32 = offset_of!(Sh4JitContext, r_ptr) as u32;
const OFF_FR_PTR: u32 = offset_of!(Sh4JitContext, fr_ptr) as u32;
const OFF_XF_PTR: u32 = offset_of!(Sh4JitContext, xf_ptr) as u32;
const OFF_RAM_PTR: u32 = offset_of!(Sh4JitContext, ram_ptr) as u32;
const OFF_CODE_PAGES_PTR: u32 = offset_of!(Sh4JitContext, code_pages_ptr) as u32;
const OFF_DISPATCH_PTR: u32 = offset_of!(Sh4JitContext, dispatch_ptr) as u32;
const OFF_EXIT_TRAMPOLINE: u32 = offset_of!(Sh4JitContext, exit_trampoline) as u32;
const OFF_DISPATCH_STUB: u32 = offset_of!(Sh4JitContext, dispatch_stub) as u32;
const OFF_SQ0_PTR: u32 = offset_of!(Sh4JitContext, sq0_ptr) as u32;
const OFF_SQ1_PTR: u32 = offset_of!(Sh4JitContext, sq1_ptr) as u32;
const OFF_SR: u32 = offset_of!(Sh4JitContext, sr) as u32;
const OFF_PR: u32 = offset_of!(Sh4JitContext, pr) as u32;
const OFF_GBR: u32 = offset_of!(Sh4JitContext, gbr) as u32;
const OFF_MACH: u32 = offset_of!(Sh4JitContext, mach) as u32;
const OFF_MACL: u32 = offset_of!(Sh4JitContext, macl) as u32;
const OFF_FPUL: u32 = offset_of!(Sh4JitContext, fpul) as u32;
const OFF_FPSCR: u32 = offset_of!(Sh4JitContext, fpscr) as u32;
const OFF_LATCH: u32 = offset_of!(Sh4JitContext, latch) as u32;
const OFF_PC: u32 = offset_of!(Sh4JitContext, pc) as u32;
const OFF_MODE: u32 = offset_of!(Sh4JitContext, mode) as u32;
const OFF_EXIT_REASON: u32 = offset_of!(Sh4JitContext, exit_reason) as u32;
const OFF_SMC_OFF: u32 = offset_of!(Sh4JitContext, smc_off) as u32;
const OFF_CYCLES: u32 = offset_of!(Sh4JitContext, cycles) as u32;
const OFF_LIMIT: u32 = offset_of!(Sh4JitContext, limit) as u32;
const OFF_IO_EXIT_FLAG: u32 = offset_of!(Sh4JitContext, io_exit_flag) as u32;
const OFF_SMC_SIZE: u32 = offset_of!(Sh4JitContext, smc_size) as u32;
const OFF_FSCA_TABLE_PTR: u32 = offset_of!(Sh4JitContext, fsca_table_ptr) as u32;
const OFF_READ8_FN: u32 = offset_of!(Sh4JitContext, read8_fn) as u32;
const OFF_READ16_FN: u32 = offset_of!(Sh4JitContext, read16_fn) as u32;
const OFF_READ32_FN: u32 = offset_of!(Sh4JitContext, read32_fn) as u32;
const OFF_READ64_FN: u32 = offset_of!(Sh4JitContext, read64_fn) as u32;
const OFF_WRITE8_FN: u32 = offset_of!(Sh4JitContext, write8_fn) as u32;
const OFF_WRITE16_FN: u32 = offset_of!(Sh4JitContext, write16_fn) as u32;
const OFF_WRITE32_FN: u32 = offset_of!(Sh4JitContext, write32_fn) as u32;
const OFF_WRITE64_FN: u32 = offset_of!(Sh4JitContext, write64_fn) as u32;
const OFF_PREF_FN: u32 = offset_of!(Sh4JitContext, pref_fn) as u32;
const OFF_IO_VAL64: u32 = offset_of!(Sh4JitContext, io_val64) as u32;
const OFF_R_BANK_PTR: u32 = offset_of!(Sh4JitContext, r_bank_ptr) as u32;
const OFF_HALFWORD_BITMAP_PTR: u32 = offset_of!(Sh4JitContext, halfword_bitmap_ptr) as u32;
const OFF_IRQ_PENDING: u32 = offset_of!(Sh4JitContext, irq_pending) as u32;
const OFF_SAVED_VA: u32 = offset_of!(Sh4JitContext, saved_va) as u32;
const OFF_SOFT_TLB_PTR: u32 = offset_of!(Sh4JitContext, soft_tlb_ptr) as u32;
const OFF_OCRAM_PTR: u32 = offset_of!(Sh4JitContext, ocram_ptr) as u32;
const OFF_TLB_KEY: u32 = offset_of!(Sh4JitContext, tlb_key) as u32;
const OFF_SPIN_IO_FLAG: u32 = offset_of!(Sh4JitContext, spin_io_flag) as u32;
const OFF_VBR: u32 = offset_of!(Sh4JitContext, vbr) as u32;
const OFF_SSR: u32 = offset_of!(Sh4JitContext, ssr) as u32;
const OFF_SPC: u32 = offset_of!(Sh4JitContext, spc) as u32;
const OFF_XMM_EXP_MASK: u32 = offset_of!(Sh4JitContext, xmm_exp_mask) as u32;
const OFF_XMM_SIGN_MASK: u32 = offset_of!(Sh4JitContext, xmm_sign_mask) as u32;
const OFF_XMM_ABS_MASK: u32 = offset_of!(Sh4JitContext, xmm_abs_mask) as u32;
const OFF_XMM_QNAN_F32: u32 = offset_of!(Sh4JitContext, xmm_qnan_f32) as u32;

const OFF_TLB_READ_TAG: u32 = offset_of!(SoftTlbEntry, read_tag) as u32;
const OFF_TLB_WRITE_TAG: u32 = offset_of!(SoftTlbEntry, write_tag) as u32;
const OFF_TLB_RAM_OFF: u32 = offset_of!(SoftTlbEntry, ram_off_page) as u32;

/// Emits the permanent AAPCS64 prologue, epilogue, direct-mapped indirect
/// dispatch stub, and uncompiled-block exit trampoline.
///
/// Returns `(bytes, exit_off, dispatch_off, uncompiled_off)`.
pub fn emit_a64_trampolines() -> (Vec<u8>, usize, usize, usize) {
    let mut a = AsmA64::new();

    // --- enter(ctx: X0, block_ptr: X1) ---
    a.push_pair(Reg::FP, Reg::LR);
    a.push_pair(Reg::X19, Reg::X20);
    a.push_pair(Reg::X21, Reg::X22);
    a.push_pair(Reg::X23, Reg::X24);
    a.push_pair(Reg::X25, Reg::X26);
    a.push_pair(Reg::X27, Reg::X28);

    a.mov64(CTX, Reg::X0);
    a.ldr64(R_PTR, CTX, OFF_R_PTR);
    a.ldr64(FR_PTR, CTX, OFF_FR_PTR);
    a.ldr64(RAM_PTR, CTX, OFF_RAM_PTR);
    a.ldr64(CYC, CTX, OFF_CYCLES);
    a.ldr64(LIM, CTX, OFF_LIMIT);
    a.ldr64(CODE_PAGES, CTX, OFF_CODE_PAGES_PTR);
    a.ldr64(SOFT_TLB, CTX, OFF_SOFT_TLB_PTR);
    a.ldr64(DISP_PTR, CTX, OFF_DISPATCH_PTR);
    a.ldr64(XF_PTR, CTX, OFF_XF_PTR);
    a.br(Reg::X1);

    // --- exit trampoline ---
    let exit_off = a.byte_len();
    a.str64(CYC, CTX, OFF_CYCLES);
    a.pop_pair(Reg::X27, Reg::X28);
    a.pop_pair(Reg::X25, Reg::X26);
    a.pop_pair(Reg::X23, Reg::X24);
    a.pop_pair(Reg::X21, Reg::X22);
    a.pop_pair(Reg::X19, Reg::X20);
    a.pop_pair(Reg::FP, Reg::LR);
    a.ret();

    // --- dispatch_stub (expects target guest PC in W0) ---
    let dispatch_off = a.byte_len();
    let exit_limit_lbl = a.label();
    let uncompiled_lbl = a.label();

    a.cmp64(CYC, LIM);
    a.b_cond(Cond::Cs, exit_limit_lbl);

    // idx = ((w0 >> 1) ^ (mode << 16)) & DISPATCH_MASK; entry = DISP_PTR + idx * 16.
    a.lsr32_imm(Reg::X1, Reg::X0, 1);
    a.ldr32(Reg::X2, CTX, OFF_MODE);
    a.lsl32_imm(Reg::X3, Reg::X2, 16);
    a.eor32(Reg::X1, Reg::X1, Reg::X3);
    a.mov_imm32(Reg::X3, DISPATCH_MASK);
    a.and32(Reg::X1, Reg::X1, Reg::X3);
    a.add64_lsl(Reg::X3, DISP_PTR, Reg::X1, 4);

    a.ldr32(Reg::X4, Reg::X3, offset_of!(DispatchEntry, pc) as u32);
    a.cmp32(Reg::X4, Reg::X0);
    a.b_cond(Cond::Ne, uncompiled_lbl);
    a.ldr32(Reg::X4, Reg::X3, offset_of!(DispatchEntry, mode) as u32);
    a.cmp32(Reg::X4, Reg::X2);
    a.b_cond(Cond::Ne, uncompiled_lbl);
    a.ldr64(Reg::X16, Reg::X3, offset_of!(DispatchEntry, code) as u32);
    a.br(Reg::X16);

    a.bind(exit_limit_lbl);
    a.str32(Reg::X0, CTX, OFF_PC);
    a.mov_imm32(Reg::X1, exit_reason::LIMIT);
    a.str32(Reg::X1, CTX, OFF_EXIT_REASON);
    a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
    a.br(Reg::X16);

    // --- uncompiled trampoline ---
    let uncompiled_off = a.byte_len();
    a.bind(uncompiled_lbl);
    a.str32(Reg::X0, CTX, OFF_PC);
    a.mov_imm32(Reg::X1, exit_reason::UNCOMPILED);
    a.str32(Reg::X1, CTX, OFF_EXIT_REASON);
    a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
    a.br(Reg::X16);

    (a.finish(), exit_off, dispatch_off, uncompiled_off)
}

struct ExitStub {
    label: Label,
    pc: u32,
    reason: u32,
    cycles_delta: u32,
    use_w0_pc: bool,
}

struct StaticExitStub {
    label: Label,
    target_pc: u32,
    cycles_delta: u32,
}

#[derive(Clone, Copy)]
enum DelayExit {
    Normal { next_pc: u32, cycles_after: u32 },
    Static { target: u32, cycles_after: u32 },
    Latched { cycles_after: u32 },
    Cond { on_true: bool, target: u32, fallthrough: u32, taken_cycles: u32, fall_cycles: u32 },
}

struct IoStub {
    label: Label,
    resume: Label,
    is_write: bool,
    is_pref: bool,
    size: u32,
    fault_pc: u32,
    cycles_before: u32,
    exit: DelayExit,
    post_update_reg: Option<(u8, i32)>,
}

struct SmcStub {
    label: Label,
    resume: Label,
    exit: DelayExit,
    size: u32,
}

struct CompilerA64 {
    a: AsmA64,
    cfg: CompileConfig,
    start_pc: u32,
    loop_top: Label,
    exit_stubs: Vec<ExitStub>,
    static_exits: Vec<StaticExitStub>,
    io_stubs: Vec<IoStub>,
    smc_stubs: Vec<SmcStub>,
    patches: Vec<JmpPatch>,
    delay_exit: Option<DelayExit>,
    cycles: u32,
    insn_count: u32,
    end_pc: u32,
    spin_eligible: bool,
    spin_read_before_write: u16,
    spin_written: u16,
    spin_t_written: bool,
    spin_t_read_before_write: bool,
}

impl CompilerA64 {
    fn new(start_pc: u32, cfg: CompileConfig) -> Self {
        let mut a = AsmA64::new();
        let loop_top = a.label();
        a.bind(loop_top);
        Self {
            a,
            cfg,
            start_pc,
            loop_top,
            exit_stubs: Vec::new(),
            static_exits: Vec::new(),
            io_stubs: Vec::new(),
            smc_stubs: Vec::new(),
            patches: Vec::new(),
            delay_exit: None,
            cycles: 0,
            insn_count: 0,
            end_pc: start_pc,
            spin_eligible: true,
            spin_read_before_write: 0,
            spin_written: 0,
            spin_t_written: false,
            spin_t_read_before_write: false,
        }
    }

    #[inline]
    fn r_off(reg: u8) -> u32 {
        u32::from(reg & 15) * 4
    }

    #[inline]
    fn fr_off(reg: u8) -> u32 {
        u32::from(reg & 15) * 4
    }

    #[inline]
    fn load_r(&mut self, dst: Reg, reg: u8) {
        self.a.ldr32(dst, R_PTR, Self::r_off(reg));
    }

    #[inline]
    fn store_r(&mut self, reg: u8, src: Reg) {
        self.a.str32(src, R_PTR, Self::r_off(reg));
    }

    /// Writes `SR.T` from `cond` (`CSET` + `BFI`, 2 instructions, clobbers `W9`, `W10`).
    fn set_t_cond(&mut self, cond: Cond) {
        self.a.cset32(Reg::X9, cond);
        self.a.ldr32(Reg::X10, CTX, OFF_SR);
        self.a.bfi32(Reg::X10, Reg::X9, 0, 1);
        self.a.str32(Reg::X10, CTX, OFF_SR);
    }

    /// Writes `SR.T` from low bit of `bit_reg` (clobbers `W10`).
    fn set_t_reg(&mut self, bit_reg: Reg) {
        self.a.ldr32(Reg::X10, CTX, OFF_SR);
        self.a.bfi32(Reg::X10, bit_reg, 0, 1);
        self.a.str32(Reg::X10, CTX, OFF_SR);
    }

    /// Updates exact pure-spin-loop tracking for one non-branch SH-4 instruction.
    fn note_spin_op(&mut self, op: u16) {
        if !self.spin_eligible {
            return;
        }
        let Some((reads, writes, reads_t, writes_t)) = classify_spin_op(op) else {
            self.spin_eligible = false;
            return;
        };
        if reads_t && !self.spin_t_written {
            self.spin_t_read_before_write = true;
        }
        self.spin_read_before_write |= reads & !self.spin_written;
        self.spin_written |= writes;
        if writes_t {
            self.spin_t_written = true;
        }
    }

    #[inline]
    fn is_pure_spin_loop(&self) -> bool {
        self.spin_eligible
            && (self.spin_read_before_write & self.spin_written) == 0
            && !self.spin_t_read_before_write
    }

    /// Branchless `flush_f32` on 32-bit `reg` when `FPSCR.DN == 1` (clobbers `W10`, `W11`).
    fn emit_flush_f32(&mut self, reg: Reg) {
        if self.cfg.dn {
            self.a.mov_imm32(Reg::X10, 0x8000_0000);
            self.a.and32(Reg::X10, reg, Reg::X10);
            self.a.mov_imm32(Reg::X11, 0x7F80_0000);
            self.a.tst32(reg, Reg::X11);
            self.a.csel32(reg, Reg::X10, reg, Cond::Eq);
        }
    }

    /// Branchless `finish_f32`: canonicalizes NaN to `QNAN_F32` and flushes subnormals if `DN == 1`.
    fn emit_finish_f32(&mut self, reg: Reg) {
        self.a.mov_imm32(Reg::X10, 0x7FFF_FFFF);
        self.a.and32(Reg::X10, reg, Reg::X10);
        self.a.mov_imm32(Reg::X11, 0x7F80_0000);
        self.a.cmp32(Reg::X10, Reg::X11);
        self.a.mov_imm32(Reg::X11, QNAN_F32);
        self.a.csel32(reg, Reg::X11, reg, Cond::Hi);
        self.emit_flush_f32(reg);
    }

    /// Branchless `flush_f64` on 64-bit `reg` when `FPSCR.DN == 1` (clobbers `X10`, `X11`).
    fn emit_flush_f64(&mut self, reg: Reg) {
        if self.cfg.dn {
            self.a.mov_imm64(Reg::X10, 0x8000_0000_0000_0000);
            self.a.and64(Reg::X10, reg, Reg::X10);
            self.a.mov_imm64(Reg::X11, 0x7FF0_0000_0000_0000);
            self.a.tst64(reg, Reg::X11);
            self.a.csel64(reg, Reg::X10, reg, Cond::Eq);
        }
    }

    /// Branchless `finish_f64`: canonicalizes NaN to `QNAN_F64` and flushes subnormals if `DN == 1`.
    fn emit_finish_f64(&mut self, reg: Reg) {
        self.a.mov_imm64(Reg::X10, 0x7FFF_FFFF_FFFF_FFFF);
        self.a.and64(Reg::X10, reg, Reg::X10);
        self.a.mov_imm64(Reg::X11, 0x7FF0_0000_0000_0000);
        self.a.cmp64(Reg::X10, Reg::X11);
        self.a.mov_imm64(Reg::X11, QNAN_F64);
        self.a.csel64(reg, Reg::X11, reg, Cond::Hi);
        self.emit_flush_f64(reg);
    }

    /// Loads `DR(even_n)` as IEEE-754 `f64` bits (`(FR[even] << 32) | FR[even + 1]`)
    /// in 2 instructions using `LDR X` + `ROR X, #32`.
    fn load_dr_bits(&mut self, dst: Reg, even_n: u8) {
        let off = u32::from(even_n & 14) * 4;
        self.a.ldr64(dst, FR_PTR, off);
        self.a.ror64_imm(dst, dst, 32);
    }

    /// Stores IEEE-754 `f64` bits `src` into `DR(even_n)` in 2 instructions (`ROR #32` + `STR X`).
    fn store_dr_bits(&mut self, even_n: u8, src: Reg) {
        let off = u32::from(even_n & 14) * 4;
        self.a.ror64_imm(Reg::X10, src, 32);
        self.a.str64(Reg::X10, FR_PTR, off);
    }

    /// Loads 64-bit `FMOV` (`SZ=1`) memory-order pair (`FR/XF[even]` low, `FR/XF[even+1]` high).
    fn load_pair_mem(&mut self, dst: Reg, reg: u8) {
        let off = u32::from(reg & 14) * 4;
        let base = if (reg & 1) == 0 { FR_PTR } else { XF_PTR };
        self.a.ldr64(dst, base, off);
    }

    /// Stores 64-bit `FMOV` (`SZ=1`) memory-order pair.
    fn store_pair_mem(&mut self, reg: u8, src: Reg) {
        let off = u32::from(reg & 14) * 4;
        let base = if (reg & 1) == 0 { FR_PTR } else { XF_PTR };
        self.a.str64(src, base, off);
    }

    fn emit_static_branch(&mut self, target_pc: u32, cycles_delta: u32) {
        if target_pc == self.start_pc {
            self.a.add64_u32(CYC, CYC, cycles_delta, Reg::X9);
            let exit_lbl = self.a.label();
            self.a.cmp64(CYC, LIM);
            self.a.b_cond(Cond::Cs, exit_lbl);
            if self.is_pure_spin_loop() {
                let normal_loop = self.a.label();
                self.a.ldr32(Reg::X9, CTX, OFF_SPIN_IO_FLAG);
                self.a.cbnz32(Reg::X9, normal_loop);
                self.a.mov64(CYC, LIM);
                self.a.b(exit_lbl);
                self.a.bind(normal_loop);
                self.a.str32(Reg::ZR, CTX, OFF_SPIN_IO_FLAG);
            }
            self.a.b(self.loop_top);
            self.exit_stubs.push(ExitStub {
                label: exit_lbl,
                pc: target_pc,
                reason: exit_reason::LIMIT,
                cycles_delta: 0,
                use_w0_pc: false,
            });
        } else {
            let lbl = self.a.label();
            self.a.b(lbl);
            self.static_exits.push(StaticExitStub { label: lbl, target_pc, cycles_delta });
        }
    }

    fn emit_cond_static_branch(&mut self, cond: Cond, target_pc: u32, cycles_delta: u32) {
        if target_pc == self.start_pc {
            let skip_lbl = self.a.label();
            let exit_lbl = self.a.label();
            self.a.b_cond(cond.invert(), skip_lbl);
            self.a.add64_u32(CYC, CYC, cycles_delta, Reg::X9);
            self.a.cmp64(CYC, LIM);
            self.a.b_cond(Cond::Cs, exit_lbl);
            if self.is_pure_spin_loop() {
                let normal_loop = self.a.label();
                self.a.ldr32(Reg::X9, CTX, OFF_SPIN_IO_FLAG);
                self.a.cbnz32(Reg::X9, normal_loop);
                self.a.mov64(CYC, LIM);
                self.a.b(exit_lbl);
                self.a.bind(normal_loop);
                self.a.str32(Reg::ZR, CTX, OFF_SPIN_IO_FLAG);
            }
            self.a.b(self.loop_top);
            self.a.bind(skip_lbl);
            self.exit_stubs.push(ExitStub {
                label: exit_lbl,
                pc: target_pc,
                reason: exit_reason::LIMIT,
                cycles_delta: 0,
                use_w0_pc: false,
            });
        } else {
            let lbl = self.a.label();
            self.a.b_cond(cond, lbl);
            self.static_exits.push(StaticExitStub { label: lbl, target_pc, cycles_delta });
        }
    }

    fn make_delay_exit(&self, next_pc: u32, cycles_after: u32) -> DelayExit {
        let slot_cost = cycles_after.saturating_sub(self.cycles);
        match self.delay_exit {
            None | Some(DelayExit::Normal { .. }) => DelayExit::Normal { next_pc, cycles_after },
            Some(DelayExit::Static { target, cycles_after: base }) => {
                DelayExit::Static { target, cycles_after: base + slot_cost }
            }
            Some(DelayExit::Latched { cycles_after: base }) => {
                DelayExit::Latched { cycles_after: base + slot_cost }
            }
            Some(DelayExit::Cond { on_true, target, fallthrough, taken_cycles, fall_cycles }) => {
                DelayExit::Cond {
                    on_true,
                    target,
                    fallthrough,
                    taken_cycles: taken_cycles + slot_cost,
                    fall_cycles: fall_cycles + slot_cost,
                }
            }
        }
    }

    fn emit_delay_exit_body(&mut self, exit: DelayExit, reason: u32, io_flag: Option<u32>) {
        match exit {
            DelayExit::Normal { next_pc, cycles_after }
            | DelayExit::Static { target: next_pc, cycles_after } => {
                self.a.add64_u32(CYC, CYC, cycles_after, Reg::X9);
                self.a.mov_imm32(Reg::X9, next_pc);
                self.a.str32(Reg::X9, CTX, OFF_PC);
            }
            DelayExit::Latched { cycles_after } => {
                self.a.add64_u32(CYC, CYC, cycles_after, Reg::X9);
                self.a.ldr32(Reg::X9, CTX, OFF_LATCH);
                self.a.str32(Reg::X9, CTX, OFF_PC);
            }
            DelayExit::Cond { on_true, target, fallthrough, taken_cycles, fall_cycles } => {
                let taken_lbl = self.a.label();
                let done_lbl = self.a.label();
                self.a.ldr32(Reg::X9, CTX, OFF_LATCH);
                if on_true {
                    self.a.tbnz(Reg::X9, 0, taken_lbl);
                } else {
                    self.a.tbz(Reg::X9, 0, taken_lbl);
                }
                self.a.add64_u32(CYC, CYC, fall_cycles, Reg::X9);
                self.a.mov_imm32(Reg::X9, fallthrough);
                self.a.str32(Reg::X9, CTX, OFF_PC);
                self.a.b(done_lbl);
                self.a.bind(taken_lbl);
                self.a.add64_u32(CYC, CYC, taken_cycles, Reg::X9);
                self.a.mov_imm32(Reg::X9, target);
                self.a.str32(Reg::X9, CTX, OFF_PC);
                self.a.bind(done_lbl);
            }
        }
        if let Some(flag) = io_flag {
            self.a.mov_imm32(Reg::X9, flag);
            self.a.str32(Reg::X9, CTX, OFF_IO_EXIT_FLAG);
        }
        self.a.mov_imm32(Reg::X9, reason);
        self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
        self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
        self.a.br(Reg::X16);
    }

    /// Indirect branch to guest PC in `W0`.
    fn emit_indirect_branch(&mut self, cycles_delta: u32) {
        self.a.add64_u32(CYC, CYC, cycles_delta, Reg::X9);
        self.a.ldr64(Reg::X16, CTX, OFF_DISPATCH_STUB);
        self.a.br(Reg::X16);
    }

    fn emit_interp_exit(&mut self, pc: u32) {
        self.a.add64_u32(CYC, CYC, self.cycles, Reg::X9);
        self.a.mov_imm32(Reg::X9, pc);
        self.a.str32(Reg::X9, CTX, OFF_PC);
        self.a.mov_imm32(Reg::X9, exit_reason::INTERP_STEP);
        self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
        self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
        self.a.br(Reg::X16);
    }

    /// Memory load of `size` (`1`, `2`, `4`, or `8`) bytes from virtual address in `W1`.
    /// Result returned in `W0` (sign-extended for 1/2) or `X0` (for 8). Preserves `W1` on slow path.
    fn emit_mem_read(&mut self, size: u32, fault_pc: u32, next_pc: u32, cycles_after: u32) {
        let slow_lbl = self.a.label();
        let resume_lbl = self.a.label();

        if self.cfg.fast_ram {
            let align_mask = match size {
                1 => 0x1FFF_FFFF,
                2 => 0x1FFF_FFFE,
                _ => 0x1FFF_FFFC,
            };
            let ocram_mask = match size {
                1 => 0x1FFF,
                2 => 0x1FFE,
                4 => 0x1FFC,
                _ => 0x1FF8,
            };
            let max_off = self.cfg.ram_len.saturating_sub(size - 1);
            let ocram_lbl = self.a.label();

            if self.cfg.mmu_at {
                let do_load_lbl = self.a.label();
                if self.cfg.ocram_en {
                    self.a.mov_imm32(Reg::X10, 0xFC00_0000);
                    self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, 0x7C00_0000);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Eq, ocram_lbl);
                }
                if self.cfg.priv_mode {
                    // Fast path 1: P1/P2 (0x8000_0000..0xC000_0000) bypasses TLB.
                    let try_tlb_lbl = self.a.label();
                    self.a.mov_imm32(Reg::X10, 0x8000_0000);
                    self.a.sub32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, 0x4000_0000);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Cs, try_tlb_lbl);
                    self.a.mov_imm32(Reg::X10, align_mask);
                    self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, self.cfg.ram_base);
                    self.a.sub32(Reg::X9, Reg::X9, Reg::X10);
                    self.a.mov_imm32(Reg::X10, max_off);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Cc, do_load_lbl);
                    self.a.b(slow_lbl);
                    self.a.bind(try_tlb_lbl);
                }

                // Fast path 2: Inline 4 KiB Software TLB lookup for P0/P3 Main RAM.
                if size == 8 {
                    self.a.ubfx32(Reg::X9, Reg::X1, 0, 12);
                    self.a.cmp32_imm(Reg::X9, 0xFF8);
                    self.a.b_cond(Cond::Hi, slow_lbl);
                }
                self.a.ubfx32(Reg::X9, Reg::X1, 12, 12); // (va >> 12) & 0xFFF
                debug_assert_eq!(SOFT_TLB_MASK, 0xFFF);
                self.a.add64_lsl(Reg::X10, SOFT_TLB, Reg::X9, 4);
                self.a.mov_imm32(Reg::X11, 0xFFFF_F000);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                self.a.ldr32(Reg::X11, CTX, OFF_TLB_KEY);
                self.a.orr32(Reg::X9, Reg::X9, Reg::X11);
                self.a.ldr32(Reg::X11, Reg::X10, OFF_TLB_READ_TAG);
                self.a.cmp32(Reg::X9, Reg::X11);
                self.a.b_cond(Cond::Ne, slow_lbl);
                self.a.mov_imm32(Reg::X11, 0xFFF & align_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                self.a.ldr32(Reg::X11, Reg::X10, OFF_TLB_RAM_OFF);
                self.a.orr32(Reg::X9, Reg::X9, Reg::X11);
                self.a.bind(do_load_lbl);
            } else {
                // Fast path (MMU off).
                self.a.mov_imm32(Reg::X10, 0xE000_0000);
                self.a.cmp32(Reg::X1, Reg::X10);
                self.a.b_cond(Cond::Cs, slow_lbl);
                if self.cfg.ocram_en {
                    self.a.mov_imm32(Reg::X10, 0xFC00_0000);
                    self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, 0x7C00_0000);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Eq, ocram_lbl);
                }
                self.a.mov_imm32(Reg::X10, align_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                self.a.mov_imm32(Reg::X10, self.cfg.ram_base);
                self.a.sub32(Reg::X9, Reg::X9, Reg::X10);
                self.a.mov_imm32(Reg::X10, max_off);
                self.a.cmp32(Reg::X9, Reg::X10);
                self.a.b_cond(Cond::Cs, slow_lbl);
            }

            // `X9` holds zero-extended 32-bit physical RAM offset!
            match size {
                1 => self.a.ldrsb32_reg(Reg::X0, RAM_PTR, Reg::X9),
                2 => self.a.ldrsh32_reg(Reg::X0, RAM_PTR, Reg::X9),
                4 => self.a.ldr32_reg(Reg::X0, RAM_PTR, Reg::X9),
                _ => self.a.ldr64_reg(Reg::X0, RAM_PTR, Reg::X9),
            }
            if self.cfg.ocram_en {
                self.a.b(resume_lbl);
                self.a.bind(ocram_lbl);
                self.a.ldr64(Reg::X10, CTX, OFF_OCRAM_PTR);
                self.a.mov_imm32(Reg::X11, ocram_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                match size {
                    1 => self.a.ldrsb32_reg(Reg::X0, Reg::X10, Reg::X9),
                    2 => self.a.ldrsh32_reg(Reg::X0, Reg::X10, Reg::X9),
                    4 => self.a.ldr32_reg(Reg::X0, Reg::X10, Reg::X9),
                    _ => self.a.ldr64_reg(Reg::X0, Reg::X10, Reg::X9),
                }
            }
            self.a.bind(resume_lbl);
        } else {
            self.a.b(slow_lbl);
            self.a.bind(resume_lbl);
        }

        let exit = self.make_delay_exit(next_pc, cycles_after);
        self.io_stubs.push(IoStub {
            label: slow_lbl,
            resume: resume_lbl,
            is_write: false,
            is_pref: false,
            size,
            fault_pc,
            cycles_before: self.cycles,
            exit,
            post_update_reg: None,
        });
    }

    /// Memory store of `size` (`1`, `2`, `4`, or `8`) bytes of `X2` to virtual address in `W1`.
    /// Preserves `W1` and `X2` on slow path.
    fn emit_mem_write(
        &mut self,
        size: u32,
        fault_pc: u32,
        next_pc: u32,
        cycles_after: u32,
        post_update_reg: Option<(u8, i32)>,
    ) {
        let slow_lbl = self.a.label();
        let sq_check_lbl = self.a.label();
        let resume_lbl = self.a.label();

        if self.cfg.fast_ram {
            let align_mask = match size {
                1 => 0x1FFF_FFFF,
                2 => 0x1FFF_FFFE,
                _ => 0x1FFF_FFFC,
            };
            let ocram_mask = match size {
                1 => 0x1FFF,
                2 => 0x1FFE,
                4 => 0x1FFC,
                _ => 0x1FF8,
            };
            let max_off = self.cfg.ram_len.saturating_sub(size - 1);
            let do_store_lbl = self.a.label();
            let ocram_lbl = self.a.label();

            if self.cfg.mmu_at {
                if self.cfg.ocram_en {
                    self.a.mov_imm32(Reg::X10, 0xFC00_0000);
                    self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, 0x7C00_0000);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Eq, ocram_lbl);
                }
                if self.cfg.priv_mode {
                    self.a.mov_imm32(Reg::X10, 0xE000_0000);
                    self.a.cmp32(Reg::X1, Reg::X10);
                    self.a.b_cond(Cond::Cs, sq_check_lbl);

                    // Fast path 1: P1/P2 bypasses TLB.
                    let try_tlb_lbl = self.a.label();
                    self.a.mov_imm32(Reg::X10, 0x8000_0000);
                    self.a.sub32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, 0x4000_0000);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Cs, try_tlb_lbl);
                    self.a.mov_imm32(Reg::X10, align_mask);
                    self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, self.cfg.ram_base);
                    self.a.sub32(Reg::X9, Reg::X9, Reg::X10);
                    self.a.mov_imm32(Reg::X10, max_off);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Cc, do_store_lbl);
                    self.a.b(slow_lbl);
                    self.a.bind(try_tlb_lbl);
                }

                // Fast path 2: Inline 4 KiB Software TLB lookup for writable dirty RAM.
                if size == 8 {
                    self.a.ubfx32(Reg::X9, Reg::X1, 0, 12);
                    self.a.cmp32_imm(Reg::X9, 0xFF8);
                    self.a.b_cond(Cond::Hi, slow_lbl);
                }
                self.a.ubfx32(Reg::X9, Reg::X1, 12, 12);
                self.a.add64_lsl(Reg::X10, SOFT_TLB, Reg::X9, 4);
                self.a.mov_imm32(Reg::X11, 0xFFFF_F000);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                self.a.ldr32(Reg::X11, CTX, OFF_TLB_KEY);
                self.a.orr32(Reg::X9, Reg::X9, Reg::X11);
                self.a.ldr32(Reg::X11, Reg::X10, OFF_TLB_WRITE_TAG);
                self.a.cmp32(Reg::X9, Reg::X11);
                self.a.b_cond(Cond::Ne, slow_lbl);
                self.a.mov_imm32(Reg::X11, 0xFFF & align_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                self.a.ldr32(Reg::X11, Reg::X10, OFF_TLB_RAM_OFF);
                self.a.orr32(Reg::X9, Reg::X9, Reg::X11);
                self.a.bind(do_store_lbl);
            } else {
                self.a.mov_imm32(Reg::X10, 0xE000_0000);
                self.a.cmp32(Reg::X1, Reg::X10);
                self.a.b_cond(Cond::Cs, sq_check_lbl);
                if self.cfg.ocram_en {
                    self.a.mov_imm32(Reg::X10, 0xFC00_0000);
                    self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                    self.a.mov_imm32(Reg::X10, 0x7C00_0000);
                    self.a.cmp32(Reg::X9, Reg::X10);
                    self.a.b_cond(Cond::Eq, ocram_lbl);
                }
                self.a.mov_imm32(Reg::X10, align_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X10);
                self.a.mov_imm32(Reg::X10, self.cfg.ram_base);
                self.a.sub32(Reg::X9, Reg::X9, Reg::X10);
                self.a.mov_imm32(Reg::X10, max_off);
                self.a.cmp32(Reg::X9, Reg::X10);
                self.a.b_cond(Cond::Cs, slow_lbl);
                self.a.bind(do_store_lbl);
            }

            // Fast RAM write! (`X9` = ram_off, `X2` = value)
            match size {
                1 => self.a.strb_reg(Reg::X2, RAM_PTR, Reg::X9),
                2 => self.a.strh_reg(Reg::X2, RAM_PTR, Reg::X9),
                4 => self.a.str32_reg(Reg::X2, RAM_PTR, Reg::X9),
                _ => self.a.str64_reg(Reg::X2, RAM_PTR, Reg::X9),
            }
            if let Some((reg, _)) = post_update_reg {
                self.store_r(reg, Reg::X1);
            }

            // Inline L1 4 KiB SMC check (`code_pages[X9 >> 12] != 0`) using pinned `CODE_PAGES`!
            let smc_lbl = self.a.label();
            self.a.lsr32_imm(Reg::X10, Reg::X9, 12);
            self.a.ldrb_reg(Reg::X11, CODE_PAGES, Reg::X10);
            self.a.cbnz32(Reg::X11, smc_lbl);
            if size == 8 {
                self.a.add32_imm(Reg::X10, Reg::X9, 7);
                self.a.lsr32_imm(Reg::X10, Reg::X10, 12);
                self.a.ldrb_reg(Reg::X11, CODE_PAGES, Reg::X10);
                self.a.cbnz32(Reg::X11, smc_lbl);
            }
            self.a.b(resume_lbl);

            let smc_exit = self.make_delay_exit(next_pc, cycles_after);
            self.smc_stubs.push(SmcStub {
                label: smc_lbl,
                resume: resume_lbl,
                exit: smc_exit,
                size,
            });

            // Inline 8 KiB OCRAM write (`0x7C00_0000..=0x7FFF_FFFF` when `CCR.ORA == 1`).
            if self.cfg.ocram_en {
                self.a.bind(ocram_lbl);
                self.a.ldr64(Reg::X10, CTX, OFF_OCRAM_PTR);
                self.a.mov_imm32(Reg::X11, ocram_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                match size {
                    1 => self.a.strb_reg(Reg::X2, Reg::X10, Reg::X9),
                    2 => self.a.strh_reg(Reg::X2, Reg::X10, Reg::X9),
                    4 => self.a.str32_reg(Reg::X2, Reg::X10, Reg::X9),
                    _ => self.a.str64_reg(Reg::X2, Reg::X10, Reg::X9),
                }
                if let Some((reg, _)) = post_update_reg {
                    self.store_r(reg, Reg::X1);
                }
                self.a.b(resume_lbl);
            }

            // Inline Store Queue write (`0xE000_0000..=0xE3FF_FFFF`, privileged or MMU off).
            self.a.bind(sq_check_lbl);
            if !self.cfg.mmu_at || self.cfg.priv_mode {
                self.a.mov_imm32(Reg::X10, 0xE400_0000);
                self.a.cmp32(Reg::X1, Reg::X10);
                self.a.b_cond(Cond::Cs, slow_lbl);
                self.a.ldr64(Reg::X10, CTX, OFF_SQ0_PTR);
                self.a.ldr64(Reg::X11, CTX, OFF_SQ1_PTR);
                self.a.mov_imm32(Reg::X12, 0x20);
                self.a.tst32(Reg::X1, Reg::X12);
                self.a.csel64(Reg::X10, Reg::X11, Reg::X10, Cond::Ne);
                let sq_mask = match size {
                    1 => 0x1F,
                    2 => 0x1E,
                    4 => 0x1C,
                    _ => 0x18,
                };
                self.a.mov_imm32(Reg::X11, sq_mask);
                self.a.and32(Reg::X9, Reg::X1, Reg::X11);
                match size {
                    1 => self.a.strb_reg(Reg::X2, Reg::X10, Reg::X9),
                    2 => self.a.strh_reg(Reg::X2, Reg::X10, Reg::X9),
                    4 => self.a.str32_reg(Reg::X2, Reg::X10, Reg::X9),
                    _ => self.a.str64_reg(Reg::X2, Reg::X10, Reg::X9),
                }
                if let Some((reg, _)) = post_update_reg {
                    self.store_r(reg, Reg::X1);
                }
            }
            self.a.bind(resume_lbl);
        } else {
            self.a.b(slow_lbl);
            self.a.bind(resume_lbl);
        }

        let exit = self.make_delay_exit(next_pc, cycles_after);
        self.io_stubs.push(IoStub {
            label: slow_lbl,
            resume: resume_lbl,
            is_write: true,
            is_pref: false,
            size,
            fault_pc,
            cycles_before: self.cycles,
            exit,
            post_update_reg,
        });
    }

    /// Emits `PREF @Rn` (addr in `W1`): 0-cost fallthrough outside `0xE000_0000..0xE400_0000`.
    fn emit_pref(&mut self, fault_pc: u32, next_pc: u32, cycles_after: u32) {
        let pref_lbl = self.a.label();
        let resume_lbl = self.a.label();
        self.a.mov_imm32(Reg::X10, 0xFC00_0000);
        self.a.and32(Reg::X9, Reg::X1, Reg::X10);
        self.a.mov_imm32(Reg::X10, 0xE000_0000);
        self.a.cmp32(Reg::X9, Reg::X10);
        self.a.b_cond(Cond::Eq, pref_lbl);
        self.a.bind(resume_lbl);

        let exit = self.make_delay_exit(next_pc, cycles_after);
        self.io_stubs.push(IoStub {
            label: pref_lbl,
            resume: resume_lbl,
            is_write: false,
            is_pref: true,
            size: 32,
            fault_pc,
            cycles_before: self.cycles,
            exit,
            post_update_reg: None,
        });
    }

    /// Lowers one non-branch SH-4 instruction. Returns `Some((cycles, ends_block))`
    /// or `None` if this instruction should be delegated to the interpreter.
    #[allow(clippy::too_many_lines)]
    fn lower_non_branch(&mut self, op: u16, pc: u32, fault_pc: u32) -> Option<(u32, bool)> {
        let n = ((op >> 8) & 15) as u8;
        let m = ((op >> 4) & 15) as u8;
        let d4 = u32::from(op & 15);
        let i8u = u32::from(op & 0xFF);
        let i8s = i32::from(op as i8) as u32;
        let next_pc = pc.wrapping_add(2);

        match op >> 12 {
            0x0 => match op & 15 {
                0x0 if op == 0x0000 => Some((1, false)), // SH7091 0x0000 no-op
                0x2 => match m {
                    0 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    1 => {
                        self.a.ldr32(Reg::X0, CTX, OFF_GBR);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    2 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X0, CTX, OFF_VBR);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    3 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X0, CTX, OFF_SSR);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    4 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X0, CTX, OFF_SPC);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    8..=15 if self.cfg.priv_mode => {
                        self.a.ldr64(Reg::X9, CTX, OFF_R_BANK_PTR);
                        self.a.ldr32(Reg::X0, Reg::X9, u32::from(m & 7) * 4);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    _ => None,
                },
                0x3 => match m {
                    0x8 => {
                        self.load_r(Reg::X1, n);
                        self.emit_pref(fault_pc, next_pc, self.cycles + 1);
                        Some((1, false))
                    }
                    0x9..=0xB => Some((1, false)), // OCBI / OCBP / OCBWB
                    0xC => {
                        // MOVCA.L R0, @Rn
                        self.load_r(Reg::X1, n);
                        self.load_r(Reg::X2, 0);
                        self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                        Some((1, false))
                    }
                    _ => None,
                },
                0x4..=0x6 => {
                    let size = 1u32 << ((op & 15) - 0x4);
                    self.load_r(Reg::X1, n);
                    self.load_r(Reg::X0, 0);
                    self.a.add32(Reg::X1, Reg::X1, Reg::X0);
                    self.load_r(Reg::X2, m);
                    self.emit_mem_write(size, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x7 => {
                    // MUL.L Rm, Rn
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.mul32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, CTX, OFF_MACL);
                    Some((2, false))
                }
                0x8 => match (op >> 4) & 0xFF {
                    0x00 => {
                        // CLRT
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.a.bfi32(Reg::X0, Reg::ZR, 0, 1);
                        self.a.str32(Reg::X0, CTX, OFF_SR);
                        Some((1, false))
                    }
                    0x01 => {
                        // SETT
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.a.mov_imm32(Reg::X1, 1);
                        self.a.bfi32(Reg::X0, Reg::X1, 0, 1);
                        self.a.str32(Reg::X0, CTX, OFF_SR);
                        Some((1, false))
                    }
                    0x02 => {
                        // CLRMAC
                        self.a.str32(Reg::ZR, CTX, OFF_MACH);
                        self.a.str32(Reg::ZR, CTX, OFF_MACL);
                        Some((1, false))
                    }
                    0x04 => {
                        // CLRS
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.a.bfi32(Reg::X0, Reg::ZR, 1, 1);
                        self.a.str32(Reg::X0, CTX, OFF_SR);
                        Some((1, false))
                    }
                    0x05 => {
                        // SETS
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.a.mov_imm32(Reg::X1, 1);
                        self.a.bfi32(Reg::X0, Reg::X1, 1, 1);
                        self.a.str32(Reg::X0, CTX, OFF_SR);
                        Some((1, false))
                    }
                    _ => None,
                },
                0x9 => match (op >> 4) & 0xFF {
                    0x00 => Some((1, false)), // NOP
                    0x01 => {
                        // DIV0U: clear Q, M, T
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.a.mov_imm32(Reg::X1, sr::Q | sr::M | sr::T);
                        self.a.bic32(Reg::X0, Reg::X0, Reg::X1);
                        self.a.str32(Reg::X0, CTX, OFF_SR);
                        Some((1, false))
                    }
                    _ if m == 2 => {
                        // MOVT Rn
                        self.a.ldr32(Reg::X0, CTX, OFF_SR);
                        self.a.ubfx32(Reg::X0, Reg::X0, 0, 1);
                        self.store_r(n, Reg::X0);
                        Some((1, false))
                    }
                    _ => None,
                },
                0xA => {
                    let off = match m {
                        0x0 => OFF_MACH,
                        0x1 => OFF_MACL,
                        0x2 => OFF_PR,
                        0x5 if !self.cfg.fd => OFF_FPUL,
                        0x6 if !self.cfg.fd => OFF_FPSCR,
                        _ => return None,
                    };
                    self.a.ldr32(Reg::X0, CTX, off);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xC..=0xE => {
                    let size = 1u32 << ((op & 15) - 0xC);
                    self.load_r(Reg::X1, m);
                    self.load_r(Reg::X0, 0);
                    self.a.add32(Reg::X1, Reg::X1, Reg::X0);
                    self.emit_mem_read(size, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                _ => None,
            },
            0x1 => {
                // MOV.L Rm, @(d4*4, Rn)
                self.load_r(Reg::X1, n);
                if d4 != 0 {
                    self.a.add32_imm(Reg::X1, Reg::X1, (d4 << 2) as u16);
                }
                self.load_r(Reg::X2, m);
                self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                Some((1, false))
            }
            0x2 => match op & 15 {
                0x0..=0x2 => {
                    let size = 1u32 << (op & 15);
                    self.load_r(Reg::X1, n);
                    self.load_r(Reg::X2, m);
                    self.emit_mem_write(size, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x4..=0x6 => {
                    let size = 1u32 << ((op & 15) - 0x4);
                    self.load_r(Reg::X2, m);
                    self.load_r(Reg::X1, n);
                    self.a.sub32_imm(Reg::X1, Reg::X1, size as u16);
                    self.emit_mem_write(
                        size,
                        fault_pc,
                        next_pc,
                        self.cycles + 1,
                        Some((n, -(size as i32))),
                    );
                    Some((1, false))
                }
                0x7 => {
                    // DIV0S Rm, Rn
                    self.load_r(Reg::X0, n);
                    self.a.lsr32_imm(Reg::X0, Reg::X0, 31); // q
                    self.load_r(Reg::X1, m);
                    self.a.lsr32_imm(Reg::X1, Reg::X1, 31); // mm
                    self.a.eor32(Reg::X2, Reg::X0, Reg::X1); // t = q ^ mm
                    self.a.ldr32(Reg::X3, CTX, OFF_SR);
                    self.a.bfi32(Reg::X3, Reg::X2, 0, 1);
                    self.a.bfi32(Reg::X3, Reg::X0, 8, 1);
                    self.a.bfi32(Reg::X3, Reg::X1, 9, 1);
                    self.a.str32(Reg::X3, CTX, OFF_SR);
                    Some((1, false))
                }
                0x8 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.tst32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Eq);
                    Some((1, false))
                }
                0x9 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.and32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xA => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xB => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.orr32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xC => {
                    // CMP/STR Rm, Rn: T = 1 if any corresponding byte is equal
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                    let yes = self.a.label();
                    let done = self.a.label();
                    for shift in [0u8, 8, 16, 24] {
                        self.a.ubfx32(Reg::X1, Reg::X0, shift, 8);
                        self.a.cbz32(Reg::X1, yes);
                    }
                    self.a.mov_imm32(Reg::X0, 0);
                    self.a.b(done);
                    self.a.bind(yes);
                    self.a.mov_imm32(Reg::X0, 1);
                    self.a.bind(done);
                    self.set_t_reg(Reg::X0);
                    Some((1, false))
                }
                0xD => {
                    // XTRCT Rm, Rn: 1 native AArch64 instruction `EXTR W0, Wm, Wn, #16`!
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.extr32(Reg::X0, Reg::X1, Reg::X0, 16);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xE => {
                    // MULU.W Rm, Rn
                    self.load_r(Reg::X0, n);
                    self.a.uxth(Reg::X0, Reg::X0);
                    self.load_r(Reg::X1, m);
                    self.a.uxth(Reg::X1, Reg::X1);
                    self.a.mul32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, CTX, OFF_MACL);
                    Some((1, false))
                }
                0xF => {
                    // MULS.W Rm, Rn
                    self.load_r(Reg::X0, n);
                    self.a.sxth(Reg::X0, Reg::X0);
                    self.load_r(Reg::X1, m);
                    self.a.sxth(Reg::X1, Reg::X1);
                    self.a.mul32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, CTX, OFF_MACL);
                    Some((1, false))
                }
                _ => None,
            },
            0x3 => match op & 15 {
                0x0 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.cmp32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Eq);
                    Some((1, false))
                }
                0x2 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.cmp32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Cs);
                    Some((1, false))
                }
                0x3 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.cmp32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Ge);
                    Some((1, false))
                }
                0x4 => {
                    // DIV1 Rm, Rn
                    self.a.ldr32(Reg::X3, CTX, OFF_SR); // sr
                    self.load_r(Reg::X0, n);
                    self.a.lsr32_imm(Reg::X4, Reg::X0, 31); // new_q_bit
                    self.a.lsl32_imm(Reg::X0, Reg::X0, 1);
                    self.a.ubfx32(Reg::X5, Reg::X3, 0, 1); // T
                    self.a.orr32(Reg::X0, Reg::X0, Reg::X5); // shifted
                    self.load_r(Reg::X1, m); // R[m]

                    self.a.ubfx32(Reg::X5, Reg::X3, 8, 1); // old_q
                    self.a.ubfx32(Reg::X6, Reg::X3, 9, 1); // mm
                    self.a.eor32(Reg::X7, Reg::X5, Reg::X6);

                    let do_add = self.a.label();
                    let after_op = self.a.label();
                    self.a.cbnz32(Reg::X7, do_add);
                    // old_q == mm -> subtract; borrow = !C (`Cond::Cc`)
                    self.a.subs32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.cset32(Reg::X5, Cond::Cc);
                    self.a.b(after_op);
                    self.a.bind(do_add);
                    // old_q != mm -> add; carry = C (`Cond::Cs`)
                    self.a.adds32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.cset32(Reg::X5, Cond::Cs);
                    self.a.bind(after_op);

                    self.store_r(n, Reg::X0);
                    // q = new_q_bit ^ mm ^ carry
                    self.a.eor32(Reg::X4, Reg::X4, Reg::X6);
                    self.a.eor32(Reg::X4, Reg::X4, Reg::X5);
                    // t = (q == mm) = (q ^ mm ^ 1)
                    self.a.eor32(Reg::X5, Reg::X4, Reg::X6);
                    self.a.mov_imm32(Reg::X7, 1);
                    self.a.eor32(Reg::X5, Reg::X5, Reg::X7);
                    self.a.bfi32(Reg::X3, Reg::X4, 8, 1);
                    self.a.bfi32(Reg::X3, Reg::X5, 0, 1);
                    self.a.str32(Reg::X3, CTX, OFF_SR);
                    Some((1, false))
                }
                0x5 => {
                    // DMULU.L Rm, Rn: 1 native `UMULL`!
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.umull(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, CTX, OFF_MACL);
                    self.a.lsr64_imm(Reg::X0, Reg::X0, 32);
                    self.a.str32(Reg::X0, CTX, OFF_MACH);
                    Some((2, false))
                }
                0x6 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.cmp32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Hi);
                    Some((1, false))
                }
                0x7 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.cmp32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Gt);
                    Some((1, false))
                }
                0x8 => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.sub32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xA => {
                    // SUBC Rm, Rn: `CMP WZR, T` sets C = !T; `SBCS` computes Rn - Rm - T & sets C = !borrow!
                    self.a.ldr32(Reg::X2, CTX, OFF_SR);
                    self.a.ubfx32(Reg::X2, Reg::X2, 0, 1);
                    self.a.cmp32(Reg::ZR, Reg::X2);
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.sbcs32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    self.set_t_cond(Cond::Cc);
                    Some((1, false))
                }
                0xB => {
                    // SUBV Rm, Rn
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.subs32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    self.set_t_cond(Cond::Vs);
                    Some((1, false))
                }
                0xC => {
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.add32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xD => {
                    // DMULS.L Rm, Rn: 1 native `SMULL`!
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.smull(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, CTX, OFF_MACL);
                    self.a.lsr64_imm(Reg::X0, Reg::X0, 32);
                    self.a.str32(Reg::X0, CTX, OFF_MACH);
                    Some((2, false))
                }
                0xE => {
                    // ADDC Rm, Rn: `CMP T, #1` sets C = T; `ADCS` computes Rn + Rm + T & sets C = carry!
                    self.a.ldr32(Reg::X2, CTX, OFF_SR);
                    self.a.ubfx32(Reg::X2, Reg::X2, 0, 1);
                    self.a.cmp32_imm(Reg::X2, 1);
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.adcs32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    self.set_t_cond(Cond::Cs);
                    Some((1, false))
                }
                0xF => {
                    // ADDV Rm, Rn
                    self.load_r(Reg::X0, n);
                    self.load_r(Reg::X1, m);
                    self.a.adds32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(n, Reg::X0);
                    self.set_t_cond(Cond::Vs);
                    Some((1, false))
                }
                _ => None,
            },
            0x4 => self.lower_4(op, n, m, fault_pc, next_pc),
            0x5 => {
                // MOV.L @(d4*4, Rm), Rn
                self.load_r(Reg::X1, m);
                if d4 != 0 {
                    self.a.add32_imm(Reg::X1, Reg::X1, (d4 << 2) as u16);
                }
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0x6 => match op & 15 {
                0x0..=0x2 => {
                    let size = 1u32 << (op & 15);
                    self.load_r(Reg::X1, m);
                    self.emit_mem_read(size, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0x3 => {
                    self.load_r(Reg::X0, m);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0x4..=0x6 => {
                    let size = 1u32 << ((op & 15) - 0x4);
                    self.load_r(Reg::X1, m);
                    self.emit_mem_read(size, fault_pc, next_pc, self.cycles + 1);
                    if n != m {
                        self.load_r(Reg::X9, m);
                        self.a.add32_imm(Reg::X9, Reg::X9, size as u16);
                        self.store_r(m, Reg::X9);
                    }
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0x7 => {
                    self.load_r(Reg::X0, m);
                    self.a.mvn32(Reg::X0, Reg::X0);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0x8 => {
                    // SWAP.B Rm, Rn: swap low 2 bytes, keep high 16 bits intact!
                    self.load_r(Reg::X0, m);
                    self.a.rev16_32(Reg::X1, Reg::X0);
                    self.a.bfi32(Reg::X0, Reg::X1, 0, 16);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0x9 => {
                    // SWAP.W Rm, Rn
                    self.load_r(Reg::X0, m);
                    self.a.ror32_imm(Reg::X0, Reg::X0, 16);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xA => {
                    // NEGC Rm, Rn: 0 - Rm - T
                    self.a.ldr32(Reg::X2, CTX, OFF_SR);
                    self.a.ubfx32(Reg::X2, Reg::X2, 0, 1);
                    self.a.cmp32(Reg::ZR, Reg::X2);
                    self.load_r(Reg::X1, m);
                    self.a.sbcs32(Reg::X0, Reg::ZR, Reg::X1);
                    self.store_r(n, Reg::X0);
                    self.set_t_cond(Cond::Cc);
                    Some((1, false))
                }
                0xB => {
                    self.load_r(Reg::X0, m);
                    self.a.neg32(Reg::X0, Reg::X0);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xC => {
                    self.load_r(Reg::X0, m);
                    self.a.uxtb(Reg::X0, Reg::X0);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xD => {
                    self.load_r(Reg::X0, m);
                    self.a.uxth(Reg::X0, Reg::X0);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                0xE => {
                    self.load_r(Reg::X0, m);
                    self.a.sxtb(Reg::X0, Reg::X0);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
                _ => {
                    self.load_r(Reg::X0, m);
                    self.a.sxth(Reg::X0, Reg::X0);
                    self.store_r(n, Reg::X0);
                    Some((1, false))
                }
            },
            0x7 => {
                // ADD #imm, Rn
                self.load_r(Reg::X0, n);
                self.a.add32_simm(Reg::X0, Reg::X0, i8s as i32, Reg::X9);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0x8 => match n {
                0x0 => {
                    self.load_r(Reg::X1, m);
                    if d4 != 0 {
                        self.a.add32_imm(Reg::X1, Reg::X1, d4 as u16);
                    }
                    self.load_r(Reg::X2, 0);
                    self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x1 => {
                    self.load_r(Reg::X1, m);
                    if d4 != 0 {
                        self.a.add32_imm(Reg::X1, Reg::X1, (d4 << 1) as u16);
                    }
                    self.load_r(Reg::X2, 0);
                    self.emit_mem_write(2, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x4 => {
                    self.load_r(Reg::X1, m);
                    if d4 != 0 {
                        self.a.add32_imm(Reg::X1, Reg::X1, d4 as u16);
                    }
                    self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                0x5 => {
                    self.load_r(Reg::X1, m);
                    if d4 != 0 {
                        self.a.add32_imm(Reg::X1, Reg::X1, (d4 << 1) as u16);
                    }
                    self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                0x8 => {
                    // CMP/EQ #imm, R0
                    self.load_r(Reg::X0, 0);
                    self.a.mov_imm32(Reg::X1, i8s);
                    self.a.cmp32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Eq);
                    Some((1, false))
                }
                _ => None,
            },
            0x9 => {
                // MOV.W @(disp, PC), Rn
                let addr = pc.wrapping_add(4).wrapping_add(i8u << 1);
                self.a.mov_imm32(Reg::X1, addr);
                self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0xC => match n {
                0x0..=0x2 => {
                    let shift = n;
                    let size = 1u32 << shift;
                    self.a.ldr32(Reg::X1, CTX, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_imm(Reg::X1, Reg::X1, (i8u << shift) as u16);
                    }
                    self.load_r(Reg::X2, 0);
                    self.emit_mem_write(size, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x4..=0x6 => {
                    let shift = n - 0x4;
                    let size = 1u32 << shift;
                    self.a.ldr32(Reg::X1, CTX, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_imm(Reg::X1, Reg::X1, (i8u << shift) as u16);
                    }
                    self.emit_mem_read(size, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                0x7 => {
                    // MOVA @(disp, PC), R0
                    let addr = (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2);
                    self.a.mov_imm32(Reg::X0, addr);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                0x8 => {
                    self.load_r(Reg::X0, 0);
                    self.a.mov_imm32(Reg::X1, i8u);
                    self.a.tst32(Reg::X0, Reg::X1);
                    self.set_t_cond(Cond::Eq);
                    Some((1, false))
                }
                0x9 => {
                    self.load_r(Reg::X0, 0);
                    self.a.mov_imm32(Reg::X1, i8u);
                    self.a.and32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                0xA => {
                    self.load_r(Reg::X0, 0);
                    self.a.mov_imm32(Reg::X1, i8u);
                    self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                0xB => {
                    self.load_r(Reg::X0, 0);
                    self.a.mov_imm32(Reg::X1, i8u);
                    self.a.orr32(Reg::X0, Reg::X0, Reg::X1);
                    self.store_r(0, Reg::X0);
                    Some((1, false))
                }
                _ => None,
            },
            0xD => {
                // MOV.L @(disp, PC), Rn
                let addr = (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2);
                self.a.mov_imm32(Reg::X1, addr);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0xE => {
                self.a.mov_imm32(Reg::X0, i8s);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0xF => self.lower_fpu(op, n, m, fault_pc, next_pc),
            _ => None,
        }
    }

    /// Lowers `0x4xxx` non-branch instructions.
    fn lower_4(
        &mut self,
        op: u16,
        n: u8,
        m: u8,
        fault_pc: u32,
        next_pc: u32,
    ) -> Option<(u32, bool)> {
        match op & 15 {
            0xC => {
                // SHAD Rm, Rn
                self.load_r(Reg::X0, n);
                self.load_r(Reg::X1, m);
                let neg_lbl = self.a.label();
                let neg_zero = self.a.label();
                let done = self.a.label();
                self.a.tbnz(Reg::X1, 31, neg_lbl);
                self.a.lslv32(Reg::X0, Reg::X0, Reg::X1);
                self.a.b(done);
                self.a.bind(neg_lbl);
                self.a.ubfx32(Reg::X1, Reg::X1, 0, 5);
                self.a.cbz32(Reg::X1, neg_zero);
                self.a.mov_imm32(Reg::X2, 32);
                self.a.sub32(Reg::X1, Reg::X2, Reg::X1);
                self.a.asrv32(Reg::X0, Reg::X0, Reg::X1);
                self.a.b(done);
                self.a.bind(neg_zero);
                self.a.asr32_imm(Reg::X0, Reg::X0, 31);
                self.a.bind(done);
                self.store_r(n, Reg::X0);
                return Some((1, false));
            }
            0xD => {
                // SHLD Rm, Rn
                self.load_r(Reg::X0, n);
                self.load_r(Reg::X1, m);
                let neg_lbl = self.a.label();
                let neg_zero = self.a.label();
                let done = self.a.label();
                self.a.tbnz(Reg::X1, 31, neg_lbl);
                self.a.lslv32(Reg::X0, Reg::X0, Reg::X1);
                self.a.b(done);
                self.a.bind(neg_lbl);
                self.a.ubfx32(Reg::X1, Reg::X1, 0, 5);
                self.a.cbz32(Reg::X1, neg_zero);
                self.a.mov_imm32(Reg::X2, 32);
                self.a.sub32(Reg::X1, Reg::X2, Reg::X1);
                self.a.lsrv32(Reg::X0, Reg::X0, Reg::X1);
                self.a.b(done);
                self.a.bind(neg_zero);
                self.a.mov_imm32(Reg::X0, 0);
                self.a.bind(done);
                self.store_r(n, Reg::X0);
                return Some((1, false));
            }
            0xE => match m {
                0 if self.cfg.priv_mode && self.delay_exit.is_none() => {
                    // LDC Rm, SR (4 cycles): inline when MD/RB/FD are unchanged!
                    self.load_r(Reg::X0, n);
                    self.a.mov_imm32(Reg::X1, sr::VALID);
                    self.a.and32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.ldr32(Reg::X1, CTX, OFF_SR);
                    self.a.eor32(Reg::X2, Reg::X0, Reg::X1);
                    self.a.mov_imm32(Reg::X3, sr::MD | sr::RB | sr::FD);
                    self.a.tst32(Reg::X2, Reg::X3);
                    let interp_lbl = self.a.label();
                    self.exit_stubs.push(ExitStub {
                        label: interp_lbl,
                        pc: fault_pc,
                        reason: exit_reason::INTERP_STEP,
                        cycles_delta: self.cycles,
                        use_w0_pc: false,
                    });
                    self.a.b_cond(Cond::Ne, interp_lbl);
                    self.a.str32(Reg::X0, CTX, OFF_SR);

                    // Exit only if an IRQ is pending AND BL == 0.
                    let cont = self.a.label();
                    self.a.ldr32(Reg::X1, CTX, OFF_IRQ_PENDING);
                    self.a.cbz32(Reg::X1, cont);
                    self.a.tbnz(Reg::X0, 28, cont); // SR.BL is bit 28
                    let irq_exit_lbl = self.a.label();
                    self.exit_stubs.push(ExitStub {
                        label: irq_exit_lbl,
                        pc: next_pc,
                        reason: exit_reason::IO_EXIT,
                        cycles_delta: self.cycles + 4,
                        use_w0_pc: false,
                    });
                    self.a.b(irq_exit_lbl);
                    self.a.bind(cont);
                    return Some((4, false));
                }
                1 => {
                    self.load_r(Reg::X0, n);
                    self.a.str32(Reg::X0, CTX, OFF_GBR);
                    return Some((1, false));
                }
                2 if self.cfg.priv_mode => {
                    self.load_r(Reg::X0, n);
                    self.a.str32(Reg::X0, CTX, OFF_VBR);
                    return Some((1, false));
                }
                3 if self.cfg.priv_mode => {
                    self.load_r(Reg::X0, n);
                    self.a.str32(Reg::X0, CTX, OFF_SSR);
                    return Some((1, false));
                }
                4 if self.cfg.priv_mode => {
                    self.load_r(Reg::X0, n);
                    self.a.str32(Reg::X0, CTX, OFF_SPC);
                    return Some((1, false));
                }
                8..=15 if self.cfg.priv_mode => {
                    self.load_r(Reg::X0, n);
                    self.a.ldr64(Reg::X9, CTX, OFF_R_BANK_PTR);
                    self.a.str32(Reg::X0, Reg::X9, u32::from(m & 7) * 4);
                    return Some((1, false));
                }
                _ => return None,
            },
            0x3 => {
                // STC.L SR/GBR/VBR/SSR/SPC/Rn_BANK, @-Rn
                let cyc = match m {
                    0 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X2, CTX, OFF_SR);
                        1
                    }
                    1 => {
                        self.a.ldr32(Reg::X2, CTX, OFF_GBR);
                        1
                    }
                    2 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X2, CTX, OFF_VBR);
                        1
                    }
                    3 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X2, CTX, OFF_SSR);
                        1
                    }
                    4 if self.cfg.priv_mode => {
                        self.a.ldr32(Reg::X2, CTX, OFF_SPC);
                        1
                    }
                    8..=15 if self.cfg.priv_mode => {
                        self.a.ldr64(Reg::X9, CTX, OFF_R_BANK_PTR);
                        self.a.ldr32(Reg::X2, Reg::X9, u32::from(m & 7) * 4);
                        2
                    }
                    _ => return None,
                };
                self.load_r(Reg::X1, n);
                self.a.sub32_imm(Reg::X1, Reg::X1, 4);
                self.emit_mem_write(4, fault_pc, next_pc, self.cycles + cyc, Some((n, -4)));
                return Some((cyc, false));
            }
            0x7 => {
                // LDC.L @Rm+, GBR/VBR/SSR/SPC/Rn_BANK
                let dst = match m {
                    1 => Some(OFF_GBR),
                    2 if self.cfg.priv_mode => Some(OFF_VBR),
                    3 if self.cfg.priv_mode => Some(OFF_SSR),
                    4 if self.cfg.priv_mode => Some(OFF_SPC),
                    8..=15 if self.cfg.priv_mode => None,
                    _ => return None,
                };
                self.load_r(Reg::X1, n);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::X9, n);
                self.a.add32_imm(Reg::X9, Reg::X9, 4);
                self.store_r(n, Reg::X9);
                if let Some(off) = dst {
                    self.a.str32(Reg::X0, CTX, off);
                } else {
                    self.a.ldr64(Reg::X9, CTX, OFF_R_BANK_PTR);
                    self.a.str32(Reg::X0, Reg::X9, u32::from(m & 7) * 4);
                }
                return Some((1, false));
            }
            0xF => return None, // MAC.W -> interpreter
            _ => {}
        }

        match op & 0xFF {
            0x00 | 0x20 => {
                // SHLL / SHAL Rn
                self.load_r(Reg::X0, n);
                self.a.lsr32_imm(Reg::X1, Reg::X0, 31);
                self.a.lsl32_imm(Reg::X0, Reg::X0, 1);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X1);
                Some((1, false))
            }
            0x01 => {
                // SHLR Rn
                self.load_r(Reg::X0, n);
                self.a.ubfx32(Reg::X1, Reg::X0, 0, 1);
                self.a.lsr32_imm(Reg::X0, Reg::X0, 1);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X1);
                Some((1, false))
            }
            0x21 => {
                // SHAR Rn
                self.load_r(Reg::X0, n);
                self.a.ubfx32(Reg::X1, Reg::X0, 0, 1);
                self.a.asr32_imm(Reg::X0, Reg::X0, 1);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X1);
                Some((1, false))
            }
            0x04 => {
                // ROTL Rn
                self.load_r(Reg::X0, n);
                self.a.ror32_imm(Reg::X0, Reg::X0, 31);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X0);
                Some((1, false))
            }
            0x05 => {
                // ROTR Rn
                self.load_r(Reg::X0, n);
                self.a.ubfx32(Reg::X1, Reg::X0, 0, 1);
                self.a.ror32_imm(Reg::X0, Reg::X0, 1);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X1);
                Some((1, false))
            }
            0x24 => {
                // ROTCL Rn
                self.load_r(Reg::X0, n);
                self.a.lsr32_imm(Reg::X1, Reg::X0, 31); // new T
                self.a.lsl32_imm(Reg::X0, Reg::X0, 1);
                self.a.ldr32(Reg::X2, CTX, OFF_SR);
                self.a.bfi32(Reg::X0, Reg::X2, 0, 1);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X1);
                Some((1, false))
            }
            0x25 => {
                // ROTCR Rn
                self.load_r(Reg::X0, n);
                self.a.ubfx32(Reg::X1, Reg::X0, 0, 1); // new T
                self.a.lsr32_imm(Reg::X0, Reg::X0, 1);
                self.a.ldr32(Reg::X2, CTX, OFF_SR);
                self.a.bfi32(Reg::X0, Reg::X2, 31, 1);
                self.store_r(n, Reg::X0);
                self.set_t_reg(Reg::X1);
                Some((1, false))
            }
            0x08 | 0x18 | 0x28 => {
                let shift = match op & 0xFF {
                    0x08 => 2,
                    0x18 => 8,
                    _ => 16,
                };
                self.load_r(Reg::X0, n);
                self.a.lsl32_imm(Reg::X0, Reg::X0, shift);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0x09 | 0x19 | 0x29 => {
                let shift = match op & 0xFF {
                    0x09 => 2,
                    0x19 => 8,
                    _ => 16,
                };
                self.load_r(Reg::X0, n);
                self.a.lsr32_imm(Reg::X0, Reg::X0, shift);
                self.store_r(n, Reg::X0);
                Some((1, false))
            }
            0x10 => {
                // DT Rn
                self.load_r(Reg::X0, n);
                self.a.subs32_imm(Reg::X0, Reg::X0, 1);
                self.store_r(n, Reg::X0);
                self.set_t_cond(Cond::Eq);
                Some((1, false))
            }
            0x11 => {
                // CMP/PZ Rn
                self.load_r(Reg::X0, n);
                self.a.cmp32_imm(Reg::X0, 0);
                self.set_t_cond(Cond::Ge);
                Some((1, false))
            }
            0x15 => {
                // CMP/PL Rn
                self.load_r(Reg::X0, n);
                self.a.cmp32_imm(Reg::X0, 0);
                self.set_t_cond(Cond::Gt);
                Some((1, false))
            }
            0x02 | 0x12 | 0x22 | 0x52 | 0x62 => {
                let off = match op & 0xFF {
                    0x02 => OFF_MACH,
                    0x12 => OFF_MACL,
                    0x22 => OFF_PR,
                    0x52 if !self.cfg.fd => OFF_FPUL,
                    0x62 if !self.cfg.fd => OFF_FPSCR,
                    _ => return None,
                };
                self.a.ldr32(Reg::X2, CTX, off);
                self.load_r(Reg::X1, n);
                self.a.sub32_imm(Reg::X1, Reg::X1, 4);
                self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, Some((n, -4)));
                Some((1, false))
            }
            0x06 | 0x16 | 0x26 | 0x56 => {
                let off = match op & 0xFF {
                    0x06 => OFF_MACH,
                    0x16 => OFF_MACL,
                    0x26 => OFF_PR,
                    0x56 if !self.cfg.fd => OFF_FPUL,
                    _ => return None,
                };
                self.load_r(Reg::X1, n);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::X9, n);
                self.a.add32_imm(Reg::X9, Reg::X9, 4);
                self.store_r(n, Reg::X9);
                self.a.str32(Reg::X0, CTX, off);
                Some((1, false))
            }
            0x66 if !self.cfg.fd => {
                // LDS.L @Rm+, FPSCR (inline FR swap + mode update, ends block!)
                self.load_r(Reg::X1, n);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::X9, n);
                self.a.add32_imm(Reg::X9, Reg::X9, 4);
                self.store_r(n, Reg::X9);
                self.emit_set_fpscr_w0();
                Some((1, true))
            }
            0x0A | 0x1A | 0x2A | 0x5A => {
                let off = match op & 0xFF {
                    0x0A => OFF_MACH,
                    0x1A => OFF_MACL,
                    0x2A => OFF_PR,
                    0x5A if !self.cfg.fd => OFF_FPUL,
                    _ => return None,
                };
                self.load_r(Reg::X0, n);
                self.a.str32(Reg::X0, CTX, off);
                Some((1, false))
            }
            0x6A if !self.cfg.fd => {
                // LDS Rm, FPSCR (inline FR swap + mode update, ends block!)
                self.load_r(Reg::X0, n);
                self.emit_set_fpscr_w0();
                Some((1, true))
            }
            0x1B if !self.cfg.mmu_at => {
                // TAS.B @Rn (non-MMU fast path)
                self.load_r(Reg::X1, n);
                self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 4);
                self.a.mov_imm32(Reg::X3, 0x80);
                self.a.orr32(Reg::X2, Reg::X0, Reg::X3);
                self.a.uxtb(Reg::X0, Reg::X0);
                self.a.cmp32_imm(Reg::X0, 0);
                self.set_t_cond(Cond::Eq);
                self.load_r(Reg::X1, n);
                self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 4, None);
                Some((4, false))
            }
            _ => None,
        }
    }

    /// Lowers `0xFxxx` SH-4 FPU instructions using native AArch64 scalar FP and 128-bit NEON.
    #[allow(clippy::too_many_lines)]
    fn lower_fpu(
        &mut self,
        op: u16,
        n: u8,
        m: u8,
        fault_pc: u32,
        next_pc: u32,
    ) -> Option<(u32, bool)> {
        if self.cfg.fd {
            return None;
        }
        let pr = self.cfg.pr;
        let sz = self.cfg.sz;

        match op & 15 {
            0x0..=0x3 => {
                let kind = op & 15;
                if !pr {
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                    self.emit_flush_f32(Reg::X0);
                    self.a.fmov_s_w(VReg::V0, Reg::X0);
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(m));
                    self.emit_flush_f32(Reg::X0);
                    self.a.fmov_s_w(VReg::V1, Reg::X0);
                    match kind {
                        0 => self.a.fadd_s(VReg::V0, VReg::V0, VReg::V1),
                        1 => self.a.fsub_s(VReg::V0, VReg::V0, VReg::V1),
                        2 => self.a.fmul_s(VReg::V0, VReg::V0, VReg::V1),
                        _ => self.a.fdiv_s(VReg::V0, VReg::V0, VReg::V1),
                    }
                    self.a.fmov_w_s(Reg::X0, VReg::V0);
                    self.emit_finish_f32(Reg::X0);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    Some((if kind == 3 { 10 } else { 1 }, false))
                } else {
                    self.load_dr_bits(Reg::X0, n);
                    self.emit_flush_f64(Reg::X0);
                    self.a.fmov_d_x(VReg::V0, Reg::X0);
                    self.load_dr_bits(Reg::X0, m);
                    self.emit_flush_f64(Reg::X0);
                    self.a.fmov_d_x(VReg::V1, Reg::X0);
                    match kind {
                        0 => self.a.fadd_d(VReg::V0, VReg::V0, VReg::V1),
                        1 => self.a.fsub_d(VReg::V0, VReg::V0, VReg::V1),
                        2 => self.a.fmul_d(VReg::V0, VReg::V0, VReg::V1),
                        _ => self.a.fdiv_d(VReg::V0, VReg::V0, VReg::V1),
                    }
                    self.a.fmov_x_d(Reg::X0, VReg::V0);
                    self.emit_finish_f64(Reg::X0);
                    self.store_dr_bits(n, Reg::X0);
                    Some((if kind == 3 { 23 } else { 1 }, false))
                }
            }
            0x4 | 0x5 => {
                // FCMP/EQ (4) or FCMP/GT (5): AArch64 `Cond::Eq` and `Cond::Gt` are
                // both natively FALSE on NaN (unordered sets NZCV = 0011)!
                let is_gt = (op & 15) == 5;
                if !pr {
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                    self.emit_flush_f32(Reg::X0);
                    self.a.fmov_s_w(VReg::V0, Reg::X0);
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(m));
                    self.emit_flush_f32(Reg::X0);
                    self.a.fmov_s_w(VReg::V1, Reg::X0);
                    self.a.fcmp_s(VReg::V0, VReg::V1);
                } else {
                    self.load_dr_bits(Reg::X0, n);
                    self.emit_flush_f64(Reg::X0);
                    self.a.fmov_d_x(VReg::V0, Reg::X0);
                    self.load_dr_bits(Reg::X0, m);
                    self.emit_flush_f64(Reg::X0);
                    self.a.fmov_d_x(VReg::V1, Reg::X0);
                    self.a.fcmp_d(VReg::V0, VReg::V1);
                }
                self.set_t_cond(if is_gt { Cond::Gt } else { Cond::Eq });
                Some((1, false))
            }
            0x6 => {
                self.load_r(Reg::X1, m);
                self.load_r(Reg::X0, 0);
                self.a.add32(Reg::X1, Reg::X1, Reg::X0);
                if !sz {
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                } else {
                    self.emit_mem_read(8, fault_pc, next_pc, self.cycles + 1);
                    self.store_pair_mem(n, Reg::X0);
                }
                Some((1, false))
            }
            0x7 => {
                self.load_r(Reg::X1, n);
                self.load_r(Reg::X0, 0);
                self.a.add32(Reg::X1, Reg::X1, Reg::X0);
                if !sz {
                    self.a.ldr32(Reg::X2, FR_PTR, Self::fr_off(m));
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                } else {
                    self.load_pair_mem(Reg::X2, m);
                    self.emit_mem_write(8, fault_pc, next_pc, self.cycles + 1, None);
                }
                Some((1, false))
            }
            0x8 => {
                self.load_r(Reg::X1, m);
                if !sz {
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                } else {
                    self.emit_mem_read(8, fault_pc, next_pc, self.cycles + 1);
                    self.store_pair_mem(n, Reg::X0);
                }
                Some((1, false))
            }
            0x9 => {
                let step = if sz { 8 } else { 4 };
                self.load_r(Reg::X1, m);
                self.emit_mem_read(step, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::X9, m);
                self.a.add32_imm(Reg::X9, Reg::X9, step as u16);
                self.store_r(m, Reg::X9);
                if !sz {
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                } else {
                    self.store_pair_mem(n, Reg::X0);
                }
                Some((1, false))
            }
            0xA => {
                self.load_r(Reg::X1, n);
                if !sz {
                    self.a.ldr32(Reg::X2, FR_PTR, Self::fr_off(m));
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                } else {
                    self.load_pair_mem(Reg::X2, m);
                    self.emit_mem_write(8, fault_pc, next_pc, self.cycles + 1, None);
                }
                Some((1, false))
            }
            0xB => {
                let step = if sz { 8 } else { 4 };
                self.load_r(Reg::X1, n);
                self.a.sub32_imm(Reg::X1, Reg::X1, step as u16);
                if !sz {
                    self.a.ldr32(Reg::X2, FR_PTR, Self::fr_off(m));
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, Some((n, -4)));
                } else {
                    self.load_pair_mem(Reg::X2, m);
                    self.emit_mem_write(8, fault_pc, next_pc, self.cycles + 1, Some((n, -8)));
                }
                Some((1, false))
            }
            0xC => {
                if !sz {
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(m));
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                } else {
                    self.load_pair_mem(Reg::X0, m);
                    self.store_pair_mem(n, Reg::X0);
                }
                Some((1, false))
            }
            0xD => match m {
                0x0 => {
                    self.a.ldr32(Reg::X0, CTX, OFF_FPUL);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    Some((1, false))
                }
                0x1 => {
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                    self.a.str32(Reg::X0, CTX, OFF_FPUL);
                    Some((1, false))
                }
                0x2 => {
                    // FLOAT FPUL, FRn / DRn
                    self.a.ldr32(Reg::X0, CTX, OFF_FPUL);
                    if !pr {
                        self.a.scvtf_s_w(VReg::V0, Reg::X0);
                        self.a.fmov_w_s(Reg::X0, VReg::V0);
                        self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    } else {
                        self.a.scvtf_d_w(VReg::V0, Reg::X0);
                        self.a.fmov_x_d(Reg::X0, VReg::V0);
                        self.store_dr_bits(n, Reg::X0);
                    }
                    Some((1, false))
                }
                0x3 => {
                    // FTRC FRn/DRn, FPUL: AArch64 `FCVTZS` saturates +/-overflow natively,
                    // needing only a 1-instruction branchless `CSEL` for NaN -> `0x8000_0000`!
                    if !pr {
                        self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                        self.emit_flush_f32(Reg::X0);
                        self.a.fmov_s_w(VReg::V0, Reg::X0);
                        self.a.fcvtzs_w_s(Reg::X0, VReg::V0);
                        self.a.fcmp_s(VReg::V0, VReg::V0);
                    } else {
                        self.load_dr_bits(Reg::X0, n);
                        self.emit_flush_f64(Reg::X0);
                        self.a.fmov_d_x(VReg::V0, Reg::X0);
                        self.a.fcvtzs_w_d(Reg::X0, VReg::V0);
                        self.a.fcmp_d(VReg::V0, VReg::V0);
                    }
                    self.a.mov_imm32(Reg::X1, 0x8000_0000);
                    self.a.csel32(Reg::X0, Reg::X1, Reg::X0, Cond::Vs);
                    self.a.str32(Reg::X0, CTX, OFF_FPUL);
                    Some((1, false))
                }
                0x4 => {
                    // FNEG FRn / DRn
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                    self.a.mov_imm32(Reg::X1, 0x8000_0000);
                    self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    Some((1, false))
                }
                0x5 => {
                    // FABS FRn / DRn
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                    self.a.mov_imm32(Reg::X1, 0x7FFF_FFFF);
                    self.a.and32(Reg::X0, Reg::X0, Reg::X1);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    Some((1, false))
                }
                0x6 => {
                    // FSQRT FRn / DRn
                    if !pr {
                        self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                        self.emit_flush_f32(Reg::X0);
                        self.a.fmov_s_w(VReg::V0, Reg::X0);
                        self.a.fsqrt_s(VReg::V0, VReg::V0);
                        self.a.fmov_w_s(Reg::X0, VReg::V0);
                        self.emit_finish_f32(Reg::X0);
                        self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                        Some((9, false))
                    } else {
                        self.load_dr_bits(Reg::X0, n);
                        self.emit_flush_f64(Reg::X0);
                        self.a.fmov_d_x(VReg::V0, Reg::X0);
                        self.a.fsqrt_d(VReg::V0, VReg::V0);
                        self.a.fmov_x_d(Reg::X0, VReg::V0);
                        self.emit_finish_f64(Reg::X0);
                        self.store_dr_bits(n, Reg::X0);
                        Some((22, false))
                    }
                }
                0x7 if !pr => {
                    // FSRRA FRn: `(1.0f64 / f64::from(a).sqrt()) as f32`
                    self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                    self.emit_flush_f32(Reg::X0);
                    self.a.fmov_s_w(VReg::V0, Reg::X0);
                    self.a.fcvt_d_s(VReg::V0, VReg::V0);
                    self.a.fsqrt_d(VReg::V0, VReg::V0);
                    self.a.mov_imm64(Reg::X1, 1.0f64.to_bits());
                    self.a.fmov_d_x(VReg::V1, Reg::X1);
                    self.a.fdiv_d(VReg::V1, VReg::V1, VReg::V0);
                    self.a.fcvt_s_d(VReg::V1, VReg::V1);
                    self.a.fmov_w_s(Reg::X0, VReg::V1);
                    self.emit_finish_f32(Reg::X0);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    Some((3, false))
                }
                0x8 if !pr => {
                    self.a.str32(Reg::ZR, FR_PTR, Self::fr_off(n));
                    Some((1, false))
                }
                0x9 if !pr => {
                    self.a.mov_imm32(Reg::X0, 0x3F80_0000);
                    self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                    Some((1, false))
                }
                0xA if pr => {
                    // FCNVSD FPUL, DRn
                    self.a.ldr32(Reg::X0, CTX, OFF_FPUL);
                    self.emit_flush_f32(Reg::X0);
                    self.a.fmov_s_w(VReg::V0, Reg::X0);
                    self.a.fcvt_d_s(VReg::V0, VReg::V0);
                    self.a.fmov_x_d(Reg::X0, VReg::V0);
                    self.emit_finish_f64(Reg::X0);
                    self.store_dr_bits(n, Reg::X0);
                    Some((1, false))
                }
                0xB if pr => {
                    // FCNVDS DRn, FPUL
                    self.load_dr_bits(Reg::X0, n);
                    self.emit_flush_f64(Reg::X0);
                    self.a.fmov_d_x(VReg::V0, Reg::X0);
                    self.a.fcvt_s_d(VReg::V0, VReg::V0);
                    self.a.fmov_w_s(Reg::X0, VReg::V0);
                    self.emit_finish_f32(Reg::X0);
                    self.a.str32(Reg::X0, CTX, OFF_FPUL);
                    Some((1, false))
                }
                0xE if !pr => {
                    let vn_base = ((n >> 2) & 3) * 4;
                    let vm_base = (n & 3) * 4;
                    self.emit_fipr(vn_base, vm_base);
                    Some((4, false))
                }
                0xF => match n {
                    0x3 => {
                        // FSCHG: toggles FPSCR.SZ + OFF_MODE bit 1 and dispatches via dispatch_stub!
                        self.a.ldr32(Reg::X0, CTX, OFF_FPSCR);
                        self.a.mov_imm32(Reg::X1, fpscr::SZ);
                        self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                        self.a.str32(Reg::X0, CTX, OFF_FPSCR);
                        self.a.ldr32(Reg::X0, CTX, OFF_MODE);
                        self.a.mov_imm32(Reg::X1, 2);
                        self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                        self.a.str32(Reg::X0, CTX, OFF_MODE);
                        Some((1, true))
                    }
                    0xB => {
                        // FRCHG: 8-instruction NEON `LDP Q`/`STP Q` swap between pinned FR_PTR & XF_PTR!
                        self.emit_swap_fp_banks();
                        self.a.ldr32(Reg::X0, CTX, OFF_FPSCR);
                        self.a.mov_imm32(Reg::X1, fpscr::FR);
                        self.a.eor32(Reg::X0, Reg::X0, Reg::X1);
                        self.a.str32(Reg::X0, CTX, OFF_FPSCR);
                        Some((1, false))
                    }
                    _ if (n & 1) == 0 && !pr => {
                        // FSCA FPUL, DRn: indexed 64-bit table load!
                        let idx = n & 14;
                        self.a.ldr32(Reg::X0, CTX, OFF_FPUL);
                        self.a.uxth(Reg::X0, Reg::X0);
                        self.a.ldr64(Reg::X9, CTX, OFF_FSCA_TABLE_PTR);
                        self.a.ldr64_reg_lsl3(Reg::X0, Reg::X9, Reg::X0);
                        self.a.str64(Reg::X0, FR_PTR, Self::fr_off(idx));
                        Some((4, false))
                    }
                    _ if (n & 3) == 1 && !pr => {
                        let vn_base = ((n >> 2) & 3) * 4;
                        self.emit_ftrv(vn_base);
                        Some((4, false))
                    }
                    _ => None,
                },
                _ => None,
            },
            0xE if !pr => {
                // FMAC FR0, FRm, FRn (non-fused single-precision matching SH-4 hardware)
                self.a.ldr32(Reg::X0, FR_PTR, 0);
                self.emit_flush_f32(Reg::X0);
                self.a.fmov_s_w(VReg::V0, Reg::X0);
                self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(m));
                self.emit_flush_f32(Reg::X0);
                self.a.fmov_s_w(VReg::V1, Reg::X0);
                self.a.fmul_s(VReg::V0, VReg::V0, VReg::V1);
                self.a.fmov_w_s(Reg::X0, VReg::V0);
                self.emit_flush_f32(Reg::X0);
                self.a.fmov_s_w(VReg::V0, Reg::X0);
                self.a.ldr32(Reg::X0, FR_PTR, Self::fr_off(n));
                self.emit_flush_f32(Reg::X0);
                self.a.fmov_s_w(VReg::V1, Reg::X0);
                self.a.fadd_s(VReg::V0, VReg::V0, VReg::V1);
                self.a.fmov_w_s(Reg::X0, VReg::V0);
                self.emit_finish_f32(Reg::X0);
                self.a.str32(Reg::X0, FR_PTR, Self::fr_off(n));
                Some((1, false))
            }
            _ => None,
        }
    }

    /// 8-instruction 128-bit NEON swap of `FR[0..16]` <-> `XF[0..16]` via pinned `FR_PTR` & `XF_PTR`!
    fn emit_swap_fp_banks(&mut self) {
        self.a.ldp_q(VReg::V0, VReg::V1, FR_PTR, 0);
        self.a.ldp_q(VReg::V2, VReg::V3, FR_PTR, 32);
        self.a.ldp_q(VReg::V4, VReg::V5, XF_PTR, 0);
        self.a.ldp_q(VReg::V6, VReg::V7, XF_PTR, 32);
        self.a.stp_q(VReg::V4, VReg::V5, FR_PTR, 0);
        self.a.stp_q(VReg::V6, VReg::V7, FR_PTR, 32);
        self.a.stp_q(VReg::V0, VReg::V1, XF_PTR, 0);
        self.a.stp_q(VReg::V2, VReg::V3, XF_PTR, 32);
    }

    /// Writes masked `W0` into `FPSCR`, swaps `FR`/`XF` if `FPSCR.FR` flips, and syncs `OFF_MODE[2:0]`.
    fn emit_set_fpscr_w0(&mut self) {
        self.a.mov_imm32(Reg::X1, fpscr::VALID);
        self.a.and32(Reg::X0, Reg::X0, Reg::X1);
        self.a.ldr32(Reg::X1, CTX, OFF_FPSCR);
        self.a.eor32(Reg::X1, Reg::X1, Reg::X0);
        let skip_swap = self.a.label();
        self.a.tbz(Reg::X1, 21, skip_swap); // FPSCR.FR is bit 21
        self.emit_swap_fp_banks();
        self.a.bind(skip_swap);
        self.a.str32(Reg::X0, CTX, OFF_FPSCR);

        // Sync OFF_MODE bits: bit 0 = PR (19), bit 1 = SZ (20), bit 2 = DN (18).
        self.a.ldr32(Reg::X1, CTX, OFF_MODE);
        self.a.ubfx32(Reg::X2, Reg::X0, 19, 2); // [SZ, PR] -> bits [1:0]
        self.a.bfi32(Reg::X1, Reg::X2, 0, 2);
        self.a.ubfx32(Reg::X2, Reg::X0, 18, 1); // DN -> bit 2
        self.a.bfi32(Reg::X1, Reg::X2, 2, 1);
        self.a.str32(Reg::X1, CTX, OFF_MODE);
    }

    /// Packed 4-lane NEON subnormal flush (`reg`, `scratch`, `exp_mask`, `sign_mask`).
    fn emit_flush_f32x4(&mut self, reg: VReg, scratch: VReg, exp_mask: VReg, sign_mask: VReg) {
        self.a.and_16b(scratch, reg, exp_mask);
        self.a.cmeq_4s_zero(scratch, scratch);
        self.a.bic_16b(scratch, reg, scratch);
        self.a.and_16b(reg, reg, sign_mask);
        self.a.orr_16b(reg, reg, scratch);
    }

    /// Native NEON `FIPR FVm, FVn` with exact sequential `f64` accumulation matching `forge-sh4`.
    fn emit_fipr(&mut self, vn_base: u8, vm_base: u8) {
        self.a.ldr_q(VReg::V2, FR_PTR, Self::fr_off(vn_base));
        if vn_base == vm_base {
            if self.cfg.dn {
                self.a.ldr_q(VReg::V16, CTX, OFF_XMM_EXP_MASK);
                self.a.ldr_q(VReg::V17, CTX, OFF_XMM_SIGN_MASK);
                self.emit_flush_f32x4(VReg::V2, VReg::V0, VReg::V16, VReg::V17);
            }
            self.a.mov_16b(VReg::V3, VReg::V2);
        } else {
            self.a.ldr_q(VReg::V3, FR_PTR, Self::fr_off(vm_base));
            if self.cfg.dn {
                self.a.ldr_q(VReg::V16, CTX, OFF_XMM_EXP_MASK);
                self.a.ldr_q(VReg::V17, CTX, OFF_XMM_SIGN_MASK);
                self.emit_flush_f32x4(VReg::V2, VReg::V0, VReg::V16, VReg::V17);
                self.emit_flush_f32x4(VReg::V3, VReg::V0, VReg::V16, VReg::V17);
            }
        }

        // p01 = [a0*b0, a1*b1] in V4.2D; p23 = [a2*b2, a3*b3] in V5.2D
        self.a.fcvtl_2d(VReg::V4, VReg::V2);
        self.a.fcvtl_2d(VReg::V1, VReg::V3);
        self.a.fmul_2d(VReg::V4, VReg::V4, VReg::V1);

        self.a.fcvtl2_2d(VReg::V5, VReg::V2);
        self.a.fcvtl2_2d(VReg::V1, VReg::V3);
        self.a.fmul_2d(VReg::V5, VReg::V5, VReg::V1);

        // Exact sequential sum: (((0.0 + p0) + p1) + p2) + p3
        self.a.movi_zero(VReg::V0);
        self.a.fadd_d(VReg::V0, VReg::V0, VReg::V4); // 0 + p0
        self.a.dup_d_lane1(VReg::V6, VReg::V4);
        self.a.fadd_d(VReg::V0, VReg::V0, VReg::V6); // + p1
        self.a.fadd_d(VReg::V0, VReg::V0, VReg::V5); // + p2
        self.a.dup_d_lane1(VReg::V6, VReg::V5);
        self.a.fadd_d(VReg::V0, VReg::V0, VReg::V6); // + p3

        self.a.fcvt_s_d(VReg::V0, VReg::V0);
        self.a.fmov_w_s(Reg::X0, VReg::V0);
        self.emit_finish_f32(Reg::X0);
        self.a.str32(Reg::X0, FR_PTR, Self::fr_off(vn_base + 3));
    }

    /// Native NEON 4-wide `f64x2` `FTRV XMTRX, FVn` using pinned `XF_PTR` and `LDP Q`.
    fn emit_ftrv(&mut self, vn_base: u8) {
        self.a.ldr_q(VReg::V4, FR_PTR, Self::fr_off(vn_base));
        if self.cfg.dn {
            self.a.ldr_q(VReg::V16, CTX, OFF_XMM_EXP_MASK);
            self.a.ldr_q(VReg::V17, CTX, OFF_XMM_SIGN_MASK);
            self.emit_flush_f32x4(VReg::V4, VReg::V2, VReg::V16, VReg::V17);
        }

        // Load entire 4x4 XMTRX into V20..=V23 in just 2 `LDP Q` instructions!
        self.a.ldp_q(VReg::V20, VReg::V21, XF_PTR, 0);
        self.a.ldp_q(VReg::V22, VReg::V23, XF_PTR, 32);

        self.a.movi_zero(VReg::V0); // rows 0, 1
        self.a.movi_zero(VReg::V1); // rows 2, 3

        let cols = [VReg::V20, VReg::V21, VReg::V22, VReg::V23];
        for (col, &col_reg) in cols.iter().enumerate() {
            if self.cfg.dn {
                self.emit_flush_f32x4(col_reg, VReg::V2, VReg::V16, VReg::V17);
            }
            self.a.dup_4s_lane(VReg::V2, VReg::V4, col as u8);
            self.a.fcvtl_2d(VReg::V2, VReg::V2); // [v_col, v_col] f64x2

            // Rows (0, 1): V0 += [m0, m1] * [v_col, v_col]
            self.a.fcvtl_2d(VReg::V3, col_reg);
            self.a.fmul_2d(VReg::V3, VReg::V3, VReg::V2);
            self.a.fadd_2d(VReg::V0, VReg::V0, VReg::V3);

            // Rows (2, 3): V1 += [m2, m3] * [v_col, v_col]
            self.a.fcvtl2_2d(VReg::V3, col_reg);
            self.a.fmul_2d(VReg::V3, VReg::V3, VReg::V2);
            self.a.fadd_2d(VReg::V1, VReg::V1, VReg::V3);
        }

        // Narrow [r0, r1] + [r2, r3] back to 4x f32 in V0.4S!
        self.a.fcvtn_2s(VReg::V0, VReg::V0);
        self.a.fcvtn2_4s(VReg::V0, VReg::V1);

        // Packed 4-wide NaN canonicalization using `CMGT` + `BSL`!
        if !self.cfg.dn {
            self.a.ldr_q(VReg::V16, CTX, OFF_XMM_EXP_MASK);
        }
        self.a.ldr_q(VReg::V18, CTX, OFF_XMM_ABS_MASK);
        self.a.ldr_q(VReg::V19, CTX, OFF_XMM_QNAN_F32);
        self.a.and_16b(VReg::V7, VReg::V0, VReg::V18);
        self.a.cmgt_4s(VReg::V7, VReg::V7, VReg::V16);
        self.a.bsl_16b(VReg::V7, VReg::V19, VReg::V0);
        self.a.mov_16b(VReg::V0, VReg::V7);

        if self.cfg.dn {
            self.emit_flush_f32x4(VReg::V0, VReg::V2, VReg::V16, VReg::V17);
        }

        self.a.str_q(VReg::V0, FR_PTR, Self::fr_off(vn_base));
    }

    fn finish(mut self) -> CompiledBlock {
        // 1. Static direct-branch stubs (4-byte patchable `B imm26`).
        for st in core::mem::take(&mut self.static_exits) {
            self.a.bind(st.label);
            self.a.add64_u32(CYC, CYC, st.cycles_delta, Reg::X9);
            let limit_lbl = self.a.label();
            let fallback_lbl = self.a.label();
            self.a.cmp64(CYC, LIM);
            self.a.b_cond(Cond::Cs, limit_lbl);
            let patch_off = self.a.b_patchable(fallback_lbl);
            let fallback_off = self.a.byte_len();
            self.a.bind(fallback_lbl);
            self.a.mov_imm32(Reg::X9, st.target_pc);
            self.a.str32(Reg::X9, CTX, OFF_PC);
            self.a.mov_imm32(Reg::X9, exit_reason::UNCOMPILED);
            self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
            self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
            self.a.br(Reg::X16);
            self.a.bind(limit_lbl);
            self.a.mov_imm32(Reg::X9, st.target_pc);
            self.a.str32(Reg::X9, CTX, OFF_PC);
            self.a.mov_imm32(Reg::X9, exit_reason::LIMIT);
            self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
            self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
            self.a.br(Reg::X16);
            self.patches.push(JmpPatch { patch_off, fallback_off, target_pc: st.target_pc });
        }

        // 2. Plain exit stubs.
        for ex in core::mem::take(&mut self.exit_stubs) {
            self.a.bind(ex.label);
            self.a.add64_u32(CYC, CYC, ex.cycles_delta, Reg::X9);
            if ex.use_w0_pc {
                self.a.str32(Reg::X0, CTX, OFF_PC);
            } else {
                self.a.mov_imm32(Reg::X9, ex.pc);
                self.a.str32(Reg::X9, CTX, OFF_PC);
            }
            self.a.mov_imm32(Reg::X9, ex.reason);
            self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
            self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
            self.a.br(Reg::X16);
        }

        // 3. Inline L2 halfword-bitmap SMC check stubs (`W9` = physical RAM offset written).
        for smc in core::mem::take(&mut self.smc_stubs) {
            self.a.bind(smc.label);
            let real_smc = self.a.label();
            self.a.lsr32_imm(Reg::X10, Reg::X9, 7); // word_idx = (ram_off >> 1) >> 6
            self.a.ldr64(Reg::X11, CTX, OFF_HALFWORD_BITMAP_PTR);
            self.a.ldr64_reg_lsl3(Reg::X11, Reg::X11, Reg::X10);
            self.a.ubfx32(Reg::X10, Reg::X9, 1, 6); // bit_idx = (ram_off >> 1) & 63
            match smc.size {
                1 | 2 => {
                    self.a.lsrv64(Reg::X11, Reg::X11, Reg::X10);
                    self.a.tbz(Reg::X11, 0, smc.resume);
                }
                4 => {
                    self.a.lsrv64(Reg::X11, Reg::X11, Reg::X10);
                    self.a.mov_imm32(Reg::X12, 3);
                    self.a.tst64(Reg::X11, Reg::X12);
                    self.a.b_cond(Cond::Eq, smc.resume);
                }
                _ => {
                    self.a.cmp32_imm(Reg::X10, 62);
                    self.a.b_cond(Cond::Eq, real_smc);
                    self.a.lsrv64(Reg::X11, Reg::X11, Reg::X10);
                    self.a.mov_imm32(Reg::X12, 0xF);
                    self.a.tst64(Reg::X11, Reg::X12);
                    self.a.b_cond(Cond::Eq, smc.resume);
                }
            }
            self.a.bind(real_smc);
            self.a.str32(Reg::X9, CTX, OFF_SMC_OFF);
            self.a.mov_imm32(Reg::X10, smc.size);
            self.a.str32(Reg::X10, CTX, OFF_SMC_SIZE);
            self.emit_delay_exit_body(smc.exit, exit_reason::SMC, None);
        }

        // 4. Out-of-line slow-path I/O and PREF stubs (`extern "C"` AAPCS64).
        for io in core::mem::take(&mut self.io_stubs) {
            self.a.bind(io.label);
            self.a.add64_u32(Reg::X9, CYC, io.cycles_before, Reg::X10);
            self.a.str64(Reg::X9, CTX, OFF_CYCLES);

            if io.is_pref {
                // pref_fn(ctx: X0, addr: W1, fault_pc: W2) -> W0
                self.a.mov64(Reg::X0, CTX);
                self.a.mov_imm32(Reg::X2, io.fault_pc);
                self.a.ldr64(Reg::X16, CTX, OFF_PREF_FN);
                self.a.blr(Reg::X16);
            } else if io.is_write {
                if io.post_update_reg.is_some() {
                    self.a.str32(Reg::X1, CTX, OFF_SAVED_VA);
                }
                // write*_fn(ctx: X0, va: W1, val: X2, fault_pc: W3) -> W0
                self.a.mov64(Reg::X0, CTX);
                self.a.mov_imm32(Reg::X3, io.fault_pc);
                let fn_off = match io.size {
                    1 => OFF_WRITE8_FN,
                    2 => OFF_WRITE16_FN,
                    4 => OFF_WRITE32_FN,
                    _ => OFF_WRITE64_FN,
                };
                self.a.ldr64(Reg::X16, CTX, fn_off);
                self.a.blr(Reg::X16);
                if let Some((reg, _)) = io.post_update_reg {
                    let skip_upd = self.a.label();
                    self.a.cmp32_imm(Reg::X0, 2);
                    self.a.b_cond(Cond::Eq, skip_upd);
                    self.a.ldr32(Reg::X9, CTX, OFF_SAVED_VA);
                    self.store_r(reg, Reg::X9);
                    self.a.bind(skip_upd);
                }
            } else {
                // read*_fn(ctx: X0, va: W1, fault_pc: W2) -> X0 (lo32=val, hi32=status)
                self.a.mov64(Reg::X0, CTX);
                self.a.mov_imm32(Reg::X2, io.fault_pc);
                let fn_off = match io.size {
                    1 => OFF_READ8_FN,
                    2 => OFF_READ16_FN,
                    4 => OFF_READ32_FN,
                    _ => OFF_READ64_FN,
                };
                self.a.ldr64(Reg::X16, CTX, fn_off);
                self.a.blr(Reg::X16);
            }

            if io.is_write || io.is_pref {
                let exit_after = self.a.label();
                let exit_fault = self.a.label();
                self.a.cmp32_imm(Reg::X0, 1);
                self.a.b_cond(Cond::Eq, exit_after);
                self.a.b_cond(Cond::Hi, exit_fault);
                // Reload cached cycle limit in case `check_external_irq` narrowed `ctx.limit`
                // to a newly scheduled `bus.next_event_cycle()` (e.g. deferred DMA IRQ).
                self.a.ldr64(LIM, CTX, OFF_LIMIT);
                self.a.b(io.resume);

                self.a.bind(exit_after);
                self.emit_delay_exit_body(io.exit, exit_reason::IO_EXIT, Some(1));

                self.a.bind(exit_fault);
                self.a.ldr64(CYC, CTX, OFF_CYCLES);
                self.a.mov_imm32(Reg::X9, 2);
                self.a.str32(Reg::X9, CTX, OFF_IO_EXIT_FLAG);
                self.a.mov_imm32(Reg::X9, exit_reason::IO_EXIT);
                self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
                self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
                self.a.br(Reg::X16);
            } else {
                let exit_fault = self.a.label();
                if io.size == 8 {
                    self.a.cbnz32(Reg::X0, exit_fault);
                    self.a.mov_imm32(Reg::X9, 1);
                    self.a.str32(Reg::X9, CTX, OFF_SPIN_IO_FLAG);
                    self.a.ldr64(Reg::X0, CTX, OFF_IO_VAL64);
                    self.a.b(io.resume);
                } else {
                    self.a.lsr64_imm(Reg::X9, Reg::X0, 32);
                    self.a.cbnz32(Reg::X9, exit_fault);
                    self.a.mov_imm32(Reg::X9, 1);
                    self.a.str32(Reg::X9, CTX, OFF_SPIN_IO_FLAG);
                    self.a.b(io.resume);
                }

                self.a.bind(exit_fault);
                self.a.ldr64(CYC, CTX, OFF_CYCLES);
                self.a.mov_imm32(Reg::X9, 2);
                self.a.str32(Reg::X9, CTX, OFF_IO_EXIT_FLAG);
                self.a.mov_imm32(Reg::X9, exit_reason::IO_EXIT);
                self.a.str32(Reg::X9, CTX, OFF_EXIT_REASON);
                self.a.ldr64(Reg::X16, CTX, OFF_EXIT_TRAMPOLINE);
                self.a.br(Reg::X16);
            }
        }

        let code = self.a.finish();
        CompiledBlock {
            code,
            byte_len: self.end_pc.wrapping_sub(self.start_pc),
            patches: self.patches,
        }
    }
}

/// Compiles one SH-4 basic block starting at `start_pc` into native AArch64 + NEON code.
///
/// Returns `None` if the very first instruction must be executed by the interpreter.
pub fn compile_block_a64(
    start_pc: u32,
    cfg: CompileConfig,
    mut fetch_u16: impl FnMut(u32) -> Option<u16>,
) -> Option<CompiledBlock> {
    let mut c = CompilerA64::new(start_pc, cfg);
    let mut pc = start_pc;
    let max_insns = cfg.max_insns.clamp(1, MAX_BLOCK_INSNS);
    let translated_region = cfg.mmu_at && !(0x8000_0000..0xC000_0000).contains(&start_pc);
    let start_page = start_pc & !0x3FF;

    while (c.insn_count as usize) < max_insns {
        if translated_region && (pc & !0x3FF) != start_page {
            break;
        }
        let Some(op) = fetch_u16(pc) else {
            break;
        };

        if let Some(br) = classify_branch(op, pc) {
            match br {
                BranchKind::CondNoSlot { on_true, target } => {
                    c.insn_count += 1;
                    c.end_pc = pc.wrapping_add(2);
                    c.a.ldr32(Reg::X9, CTX, OFF_SR);
                    c.a.mov_imm32(Reg::X10, sr::T);
                    c.a.tst32(Reg::X9, Reg::X10);
                    let cond = if on_true { Cond::Ne } else { Cond::Eq };
                    c.emit_cond_static_branch(cond, target, c.cycles + 3);
                    c.cycles += 1;
                    pc = pc.wrapping_add(2);
                    continue;
                }
                BranchKind::CondSlot { on_true, target } => {
                    let slot_pc = pc.wrapping_add(2);
                    if translated_region && (slot_pc & !0x3FF) != start_page {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let Some(slot_op) = fetch_u16(slot_pc) else {
                        break;
                    };
                    if is_slot_prohibited(slot_op) {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let save_words = c.a.word_len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    c.a.ldr32(Reg::X9, CTX, OFF_SR);
                    c.a.ubfx32(Reg::X9, Reg::X9, 0, 1);
                    c.a.str32(Reg::X9, CTX, OFF_LATCH);

                    c.delay_exit = Some(DelayExit::Cond {
                        on_true,
                        target,
                        fallthrough: pc.wrapping_add(4),
                        taken_cycles: c.cycles + 2,
                        fall_cycles: c.cycles + 1,
                    });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, sends)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate_words(save_words);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    c.note_spin_op(slot_op);

                    c.a.ldr32(Reg::X9, CTX, OFF_LATCH);
                    c.a.cmp32_imm(Reg::X9, 0);
                    let cond = if on_true { Cond::Ne } else { Cond::Eq };
                    if sends {
                        let taken_lbl = c.a.label();
                        c.a.b_cond(cond, taken_lbl);
                        c.a.mov_imm32(Reg::X0, pc.wrapping_add(4));
                        c.emit_indirect_branch(c.cycles + 1);
                        c.a.bind(taken_lbl);
                        c.a.mov_imm32(Reg::X0, target);
                        c.emit_indirect_branch(c.cycles + 2);
                        return Some(c.finish());
                    }
                    c.emit_cond_static_branch(cond, target, c.cycles + 2);
                    c.cycles += 1;
                    pc = pc.wrapping_add(4);
                    continue;
                }
                BranchKind::StaticSlot { target, sets_pr } => {
                    let slot_pc = pc.wrapping_add(2);
                    if translated_region && (slot_pc & !0x3FF) != start_page {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let Some(slot_op) = fetch_u16(slot_pc) else {
                        break;
                    };
                    if is_slot_prohibited(slot_op) {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let save_words = c.a.word_len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    if sets_pr {
                        c.a.mov_imm32(Reg::X9, pc.wrapping_add(4));
                        c.a.str32(Reg::X9, CTX, OFF_PR);
                    }
                    c.delay_exit = Some(DelayExit::Static { target, cycles_after: c.cycles + 2 });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, sends)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate_words(save_words);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc + 2;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    if sets_pr {
                        c.spin_eligible = false;
                    } else {
                        c.note_spin_op(slot_op);
                    }
                    if sends {
                        c.a.mov_imm32(Reg::X0, target);
                        c.emit_indirect_branch(c.cycles);
                    } else {
                        c.emit_static_branch(target, c.cycles);
                    }
                    return Some(c.finish());
                }
                BranchKind::RegSlot { rn, base, sets_pr } => {
                    let slot_pc = pc.wrapping_add(2);
                    if translated_region && (slot_pc & !0x3FF) != start_page {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let Some(slot_op) = fetch_u16(slot_pc) else {
                        break;
                    };
                    if is_slot_prohibited(slot_op) {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let save_words = c.a.word_len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    c.load_r(Reg::X0, rn);
                    if base != 0 {
                        c.a.mov_imm32(Reg::X9, base);
                        c.a.add32(Reg::X0, Reg::X0, Reg::X9);
                    }
                    c.a.str32(Reg::X0, CTX, OFF_LATCH);
                    if sets_pr {
                        c.a.mov_imm32(Reg::X9, pc.wrapping_add(4));
                        c.a.str32(Reg::X9, CTX, OFF_PR);
                    }
                    c.delay_exit = Some(DelayExit::Latched { cycles_after: c.cycles + 2 });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, _)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate_words(save_words);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc + 2;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    c.a.ldr32(Reg::X0, CTX, OFF_LATCH);
                    c.emit_indirect_branch(c.cycles);
                    return Some(c.finish());
                }
                BranchKind::Rts => {
                    let slot_pc = pc.wrapping_add(2);
                    if translated_region && (slot_pc & !0x3FF) != start_page {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let Some(slot_op) = fetch_u16(slot_pc) else {
                        break;
                    };
                    if is_slot_prohibited(slot_op) {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    }
                    let save_words = c.a.word_len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    c.a.ldr32(Reg::X0, CTX, OFF_PR);
                    c.a.str32(Reg::X0, CTX, OFF_LATCH);
                    c.delay_exit = Some(DelayExit::Latched { cycles_after: c.cycles + 2 });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, _)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate_words(save_words);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc + 2;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    c.a.ldr32(Reg::X0, CTX, OFF_LATCH);
                    c.emit_indirect_branch(c.cycles);
                    return Some(c.finish());
                }
            }
        }

        let Some((cyc, ends)) = c.lower_non_branch(op, pc, pc) else {
            if c.insn_count == 0 {
                return None;
            }
            c.emit_interp_exit(pc);
            return Some(c.finish());
        };
        c.note_spin_op(op);
        c.cycles += cyc;
        c.insn_count += 1;
        pc = pc.wrapping_add(2);
        c.end_pc = pc;
        if ends {
            c.a.mov_imm32(Reg::X0, pc);
            c.emit_indirect_branch(c.cycles);
            return Some(c.finish());
        }
    }

    if c.insn_count == 0 {
        return None;
    }
    c.emit_static_branch(pc, c.cycles);
    Some(c.finish())
}
