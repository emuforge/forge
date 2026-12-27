//! Native `x86_64` (+ SSE2) SH-4 basic-block compiler and ABI trampolines.
//!
//! Compiles SH-4 straight-line blocks into native `x86_64` machine code using
//! `extern "sysv64"` conventions (works identically on Linux and Windows `x86_64`):
//! - Pinned callee-saved registers:
//!   - `RBP`: `&mut Sh4JitContext`
//!   - `R12`: `&mut Sh4::r[0]` (`R0..R15`)
//!   - `RBX`: `&mut Sh4::fr[0]` (`FR0..FR15`)
//!   - `R13`: Main RAM slice pointer (`ram_base`, e.g., `0x0C00_0000`)
//!   - `R14`: live `cycles: u64`
//!   - `R15`: live `limit: u64`
//! - 2-way static `jmp rel32` direct block chaining and inline self-loop back-edges
//! - Direct-mapped tagged indirect dispatch stub (`RTS`/`JMP`/`JSR`/`BRAF`/`BSRF`)
//! - Inline Main RAM loads/stores with L1 4 KiB SMC check, inline Store Queue
//!   writes (`SQ0`/`SQ1`), and out-of-line `extern "sysv64"` I/O + `PREF` helpers
//! - Inline SSE2 FPU (single & double precision, native LE `FMOV` `SZ=0/1`,
//!   4-wide `f64x2` `FTRV`, `f64x2` `FIPR`, and 65,536-entry `FSCA` table lookup)

use core::mem::offset_of;

use forge_sh4::{fpscr, fpu::QNAN_F32, fpu::QNAN_F64, sr};

use crate::context::{
    DISPATCH_MASK, DispatchEntry, SOFT_TLB_MASK, Sh4JitContext, SoftTlbEntry, exit_reason,
};
use crate::x64::{Asm, Cc, JmpPatch, Label, Reg, Xmm};

/// Maximum SH-4 instructions compiled into a single native basic block.
pub const MAX_BLOCK_INSNS: usize = 64;

/// Offsets into [`Sh4JitContext`].
const OFF_XF_PTR: i32 = offset_of!(Sh4JitContext, xf_ptr) as i32;
const OFF_CODE_PAGES_PTR: i32 = offset_of!(Sh4JitContext, code_pages_ptr) as i32;
const OFF_DISPATCH_PTR: i32 = offset_of!(Sh4JitContext, dispatch_ptr) as i32;
const OFF_EXIT_TRAMPOLINE: i32 = offset_of!(Sh4JitContext, exit_trampoline) as i32;
const OFF_DISPATCH_STUB: i32 = offset_of!(Sh4JitContext, dispatch_stub) as i32;
const OFF_SQ0_PTR: i32 = offset_of!(Sh4JitContext, sq0_ptr) as i32;
const OFF_SQ1_PTR: i32 = offset_of!(Sh4JitContext, sq1_ptr) as i32;
const OFF_SR: i32 = offset_of!(Sh4JitContext, sr) as i32;
const OFF_PR: i32 = offset_of!(Sh4JitContext, pr) as i32;
const OFF_GBR: i32 = offset_of!(Sh4JitContext, gbr) as i32;
const OFF_MACH: i32 = offset_of!(Sh4JitContext, mach) as i32;
const OFF_MACL: i32 = offset_of!(Sh4JitContext, macl) as i32;
const OFF_FPUL: i32 = offset_of!(Sh4JitContext, fpul) as i32;
const OFF_FPSCR: i32 = offset_of!(Sh4JitContext, fpscr) as i32;
const OFF_LATCH: i32 = offset_of!(Sh4JitContext, latch) as i32;
const OFF_PC: i32 = offset_of!(Sh4JitContext, pc) as i32;
const OFF_MODE: i32 = offset_of!(Sh4JitContext, mode) as i32;
const OFF_EXIT_REASON: i32 = offset_of!(Sh4JitContext, exit_reason) as i32;
const OFF_SMC_OFF: i32 = offset_of!(Sh4JitContext, smc_off) as i32;
const OFF_CYCLES: i32 = offset_of!(Sh4JitContext, cycles) as i32;
const OFF_LIMIT: i32 = offset_of!(Sh4JitContext, limit) as i32;
const OFF_IO_EXIT_FLAG: i32 = offset_of!(Sh4JitContext, io_exit_flag) as i32;
const OFF_SMC_SIZE: i32 = offset_of!(Sh4JitContext, smc_size) as i32;
const OFF_FSCA_TABLE_PTR: i32 = offset_of!(Sh4JitContext, fsca_table_ptr) as i32;
const OFF_READ8_FN: i32 = offset_of!(Sh4JitContext, read8_fn) as i32;
const OFF_READ16_FN: i32 = offset_of!(Sh4JitContext, read16_fn) as i32;
const OFF_READ32_FN: i32 = offset_of!(Sh4JitContext, read32_fn) as i32;
const OFF_READ64_FN: i32 = offset_of!(Sh4JitContext, read64_fn) as i32;
const OFF_WRITE8_FN: i32 = offset_of!(Sh4JitContext, write8_fn) as i32;
const OFF_WRITE16_FN: i32 = offset_of!(Sh4JitContext, write16_fn) as i32;
const OFF_WRITE32_FN: i32 = offset_of!(Sh4JitContext, write32_fn) as i32;
const OFF_WRITE64_FN: i32 = offset_of!(Sh4JitContext, write64_fn) as i32;
const OFF_PREF_FN: i32 = offset_of!(Sh4JitContext, pref_fn) as i32;
const OFF_IO_VAL64: i32 = offset_of!(Sh4JitContext, io_val64) as i32;
const OFF_R_BANK_PTR: i32 = offset_of!(Sh4JitContext, r_bank_ptr) as i32;
const OFF_HALFWORD_BITMAP_PTR: i32 = offset_of!(Sh4JitContext, halfword_bitmap_ptr) as i32;
const OFF_IRQ_PENDING: i32 = offset_of!(Sh4JitContext, irq_pending) as i32;
const OFF_SAVED_VA: i32 = offset_of!(Sh4JitContext, saved_va) as i32;
const OFF_SOFT_TLB_PTR: i32 = offset_of!(Sh4JitContext, soft_tlb_ptr) as i32;
const OFF_OCRAM_PTR: i32 = offset_of!(Sh4JitContext, ocram_ptr) as i32;
const OFF_TLB_KEY: i32 = offset_of!(Sh4JitContext, tlb_key) as i32;
const OFF_SPIN_IO_FLAG: i32 = offset_of!(Sh4JitContext, spin_io_flag) as i32;
const OFF_VBR: i32 = offset_of!(Sh4JitContext, vbr) as i32;
const OFF_SSR: i32 = offset_of!(Sh4JitContext, ssr) as i32;
const OFF_SPC: i32 = offset_of!(Sh4JitContext, spc) as i32;
const OFF_TLB_READ_TAG: i32 = offset_of!(SoftTlbEntry, read_tag) as i32;
const OFF_TLB_WRITE_TAG: i32 = offset_of!(SoftTlbEntry, write_tag) as i32;
const OFF_TLB_RAM_OFF: i32 = offset_of!(SoftTlbEntry, ram_off_page) as i32;
const OFF_XMM_EXP_MASK: i32 = offset_of!(Sh4JitContext, xmm_exp_mask) as i32;
const OFF_XMM_SIGN_MASK: i32 = offset_of!(Sh4JitContext, xmm_sign_mask) as i32;
const OFF_XMM_ABS_MASK: i32 = offset_of!(Sh4JitContext, xmm_abs_mask) as i32;
const OFF_XMM_QNAN_F32: i32 = offset_of!(Sh4JitContext, xmm_qnan_f32) as i32;

/// Compilation configuration derived from active SH-4 architectural mode bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompileConfig {
    /// `FPSCR.PR` (0 = single, 1 = double).
    pub pr: bool,
    /// `FPSCR.SZ` (0 = 32-bit `FMOV`, 1 = 64-bit `FMOV`).
    pub sz: bool,
    /// `FPSCR.DN` (1 = flush subnormals to signed zero).
    pub dn: bool,
    /// `SR.FD` (1 = FPU disabled).
    pub fd: bool,
    /// `SR.MD` (1 = privileged).
    pub priv_mode: bool,
    /// `MMUCR.AT` (1 = MMU translation enabled; P1/P2 stay fast-RAM, P0/P3 use soft-TLB/helpers).
    pub mmu_at: bool,
    /// `CCR.ORA` (1 = 8 KiB OCRAM scratchpad enabled at `0x7C00_0000..=0x7FFF_FFFF`).
    pub ocram_en: bool,
    /// Fast direct Main RAM access enabled (`ram_len > 0`).
    pub fast_ram: bool,
    /// Physical base of Main RAM (`0x0C00_0000`).
    pub ram_base: u32,
    /// Byte length of Main RAM (`16 MiB` on Dreamcast).
    pub ram_len: u32,
    /// Maximum instructions to emit in this block (`1` for single-step tests).
    pub max_insns: usize,
}

/// Output of compiling one SH-4 basic block to `x86_64` machine code.
pub struct CompiledBlock {
    /// Emitted native machine-code bytes.
    pub code: Vec<u8>,
    /// Total byte span of SH-4 instructions covered by this block (for SMC).
    pub byte_len: u32,
    /// Patchable static 5-byte `jmp rel32` sites for direct block chaining.
    pub patches: Vec<JmpPatch>,
}

/// Emits permanent `extern "sysv64"` ABI trampolines (`enter`, `exit`,
/// `dispatch`, `uncompiled`).
///
/// Returns `(bytes, exit_off, dispatch_off, uncompiled_off)`.
pub fn emit_x64_trampolines() -> (Vec<u8>, usize, usize, usize) {
    let mut a = Asm::new();

    // --- enter(ctx: rdi, block_ptr: rsi) using extern "sysv64" ---
    // 6 pushes (48 bytes) + return addr (8 bytes) = 56 bytes -> sub rsp, 8 -> 16B aligned.
    a.push_r(Reg::Rbx);
    a.push_r(Reg::Rbp);
    a.push_r(Reg::R12);
    a.push_r(Reg::R13);
    a.push_r(Reg::R14);
    a.push_r(Reg::R15);
    a.sub64_ri(Reg::Rsp, 8);

    a.mov64_rr(Reg::Rbp, Reg::Rdi);
    a.mov64_rr(Reg::Rax, Reg::Rsi);

    a.mov64_rm(Reg::R12, Reg::Rbp, offset_of!(Sh4JitContext, r_ptr) as i32);
    a.mov64_rm(Reg::Rbx, Reg::Rbp, offset_of!(Sh4JitContext, fr_ptr) as i32);
    a.mov64_rm(Reg::R13, Reg::Rbp, offset_of!(Sh4JitContext, ram_ptr) as i32);
    a.mov64_rm(Reg::R14, Reg::Rbp, OFF_CYCLES);
    a.mov64_rm(Reg::R15, Reg::Rbp, OFF_LIMIT);
    a.jmp_r(Reg::Rax);

    // --- exit trampoline ---
    let exit_off = a.len();
    a.mov64_mr(Reg::Rbp, OFF_CYCLES, Reg::R14);
    a.add64_ri(Reg::Rsp, 8);
    a.pop_r(Reg::R15);
    a.pop_r(Reg::R14);
    a.pop_r(Reg::R13);
    a.pop_r(Reg::R12);
    a.pop_r(Reg::Rbp);
    a.pop_r(Reg::Rbx);
    a.ret();

    // --- dispatch stub (expects target PC in eax) ---
    let dispatch_off = a.len();
    let exit_limit_lbl = a.label();
    let uncompiled_lbl = a.label();

    a.cmp64_rr(Reg::R14, Reg::R15);
    a.jcc(Cc::Ae, exit_limit_lbl);

    // idx = ((eax >> 1) ^ (mode << 16)) & DISPATCH_MASK; entry = dispatch_ptr + idx * 16.
    a.mov32_rr(Reg::Rcx, Reg::Rax);
    a.shr32_ri(Reg::Rcx, 1);
    a.mov32_rm(Reg::R8, Reg::Rbp, OFF_MODE);
    a.mov32_rr(Reg::R9, Reg::R8);
    a.shl32_ri(Reg::R9, 16);
    a.xor32_rr(Reg::Rcx, Reg::R9);
    a.and32_ri(Reg::Rcx, DISPATCH_MASK);
    a.shl64_ri(Reg::Rcx, 4);
    a.mov64_rm(Reg::Rdx, Reg::Rbp, OFF_DISPATCH_PTR);
    a.add64_rr(Reg::Rdx, Reg::Rcx);

    a.cmp32_mr(Reg::Rdx, offset_of!(DispatchEntry, pc) as i32, Reg::Rax);
    a.jcc(Cc::Ne, uncompiled_lbl);
    a.cmp32_mr(Reg::Rdx, offset_of!(DispatchEntry, mode) as i32, Reg::R8);
    a.jcc(Cc::Ne, uncompiled_lbl);
    a.jmp_m(Reg::Rdx, offset_of!(DispatchEntry, code) as i32);

    a.bind(exit_limit_lbl);
    a.mov32_mr(Reg::Rbp, OFF_PC, Reg::Rax);
    a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::LIMIT);
    a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);

    // --- uncompiled trampoline ---
    let uncompiled_off = a.len();
    a.bind(uncompiled_lbl);
    a.mov32_mr(Reg::Rbp, OFF_PC, Reg::Rax);
    a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::UNCOMPILED);
    a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);

    (a.finish().to_vec(), exit_off, dispatch_off, uncompiled_off)
}

/// Out-of-line exit stub appended after the hot block body.
struct ExitStub {
    label: Label,
    pc: u32,
    reason: u32,
    cycles_delta: u32,
    use_eax_pc: bool,
}

/// Out-of-line static branch stub (holds the patchable `jmp rel32` site).
struct StaticExitStub {
    label: Label,
    target_pc: u32,
    cycles_delta: u32,
}

/// Out-of-line slow-path memory / `PREF` helper stub.
#[derive(Clone, Copy)]
enum DelayExit {
    /// Normal non-delay-slot instruction: exit to `next_pc` after `cycles_after`.
    Normal { next_pc: u32, cycles_after: u32 },
    /// Static unconditional delayed branch (`BRA`, `BSR`).
    Static { target: u32, cycles_after: u32 },
    /// Indirect delayed branch (`JMP`, `JSR`, `BRAF`, `BSRF`, `RTS`): PC in `OFF_LATCH`.
    Latched { cycles_after: u32 },
    /// Conditional delayed branch (`BT/S`, `BF/S`): `T` latched in `OFF_LATCH`.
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
    /// For stores: whether the store had a pre-decrement `R[n] = addr` to commit after success.
    post_update_reg: Option<(u8, i32)>,
}

/// Out-of-line SMC hit stub (performs inline L2 halfword-bitmap check before
/// exiting to Rust, eliminating false-positive exits for data writes on code pages).
struct SmcStub {
    label: Label,
    resume: Label,
    exit: DelayExit,
    size: u32,
}

struct Compiler {
    a: Asm,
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
    /// True while every instruction emitted since `start_pc` is a pure read-only op
    /// eligible for exact JIT idle-loop fast-forwarding on a self-loop back-edge.
    spin_eligible: bool,
    /// Bitmask of GPRs read before being written in this block (loop-carried check).
    spin_read_before_write: u16,
    /// Bitmask of GPRs written so far in this block.
    spin_written: u16,
    /// True if `SR.T` was written so far in this block.
    spin_t_written: bool,
    /// True if `SR.T` was read by a non-branch op before being written.
    spin_t_read_before_write: bool,
}

impl Compiler {
    fn new(start_pc: u32, cfg: CompileConfig) -> Self {
        let mut a = Asm::new();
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

    /// Returns `true` if a self-loop back-edge to `self.start_pc` is a mathematically
    /// pure read-only idle wait loop (zero stores, zero loop-carried register mutations).
    #[inline]
    fn is_pure_spin_loop(&self) -> bool {
        self.spin_eligible
            && (self.spin_read_before_write & self.spin_written) == 0
            && !self.spin_t_read_before_write
    }

    #[inline]
    fn r_off(reg: u8) -> i32 {
        i32::from(reg & 15) * 4
    }

    #[inline]
    fn fr_off(reg: u8) -> i32 {
        i32::from(reg & 15) * 4
    }

    /// Loads `R[reg]` into `dst`.
    #[inline]
    fn load_r(&mut self, dst: Reg, reg: u8) {
        self.a.mov32_rm(dst, Reg::R12, Self::r_off(reg));
    }

    /// Stores `src` into `R[reg]`.
    #[inline]
    fn store_r(&mut self, reg: u8, src: Reg) {
        self.a.mov32_mr(Reg::R12, Self::r_off(reg), src);
    }

    /// Writes `SR.T` from `cc` (clobbers `eax`, `ecx`).
    fn set_t_cc(&mut self, cc: Cc) {
        self.a.setcc(cc, Reg::Rax);
        self.a.movzx8_rr(Reg::Rax, Reg::Rax);
        self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SR);
        self.a.and32_ri(Reg::Rcx, !sr::T);
        self.a.or32_rr(Reg::Rcx, Reg::Rax);
        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rcx);
    }

    /// Writes `SR.T` from low bit of `bit_reg` (must be `0` or `1`, clobbers `rcx`).
    fn set_t_reg(&mut self, bit_reg: Reg) {
        self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SR);
        self.a.and32_ri(Reg::Rcx, !sr::T);
        self.a.or32_rr(Reg::Rcx, bit_reg);
        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rcx);
    }

    /// Emits branchless `flush_f32` on 32-bit `reg` when `FPSCR.DN == 1` (clobbers `rcx`, `rdx`).
    fn emit_flush_f32(&mut self, reg: Reg) {
        if self.cfg.dn {
            self.a.mov32_rr(Reg::Rdx, reg);
            self.a.and32_ri(Reg::Rdx, 0x8000_0000);
            self.a.test32_ri(reg, 0x7F80_0000);
            self.a.cmov32(Cc::E, reg, Reg::Rdx);
        }
    }

    /// Emits branchless `finish_f32` on 32-bit `reg`: canonicalizes NaN to
    /// `QNAN_F32` and flushes subnormals to signed zero when `DN == 1`.
    /// Clobbers `rcx`, `rdx`.
    fn emit_finish_f32(&mut self, reg: Reg) {
        self.a.mov32_rr(Reg::Rcx, reg);
        self.a.and32_ri(Reg::Rcx, 0x7FFF_FFFF);
        self.a.cmp32_ri(Reg::Rcx, 0x7F80_0000);
        self.a.mov32_ri(Reg::Rdx, QNAN_F32);
        self.a.cmov32(Cc::A, reg, Reg::Rdx);
        if self.cfg.dn {
            self.a.mov32_rr(Reg::Rdx, reg);
            self.a.and32_ri(Reg::Rdx, 0x8000_0000);
            self.a.test32_ri(reg, 0x7F80_0000);
            self.a.cmov32(Cc::E, reg, Reg::Rdx);
        }
    }

    /// Emits branchless `flush_f64` on 64-bit `reg` when `FPSCR.DN == 1` (clobbers `rcx`, `rdx`, `r8`).
    fn emit_flush_f64(&mut self, reg: Reg) {
        if self.cfg.dn {
            self.a.mov64_ri(Reg::R8, 0x7FF0_0000_0000_0000);
            self.a.mov64_rr(Reg::Rcx, reg);
            self.a.alu_and64_rr(Reg::Rcx, Reg::R8);
            self.a.mov64_ri(Reg::R8, 0x8000_0000_0000_0000);
            self.a.mov64_rr(Reg::Rdx, reg);
            self.a.alu_and64_rr(Reg::Rdx, Reg::R8);
            self.a.test64_rr(Reg::Rcx, Reg::Rcx);
            self.a.cmov64(Cc::E, reg, Reg::Rdx);
        }
    }

    /// Emits branchless `finish_f64` on 64-bit `reg` (clobbers `rcx`, `rdx`, `r8`).
    fn emit_finish_f64(&mut self, reg: Reg) {
        self.a.mov64_ri(Reg::R8, 0x7FFF_FFFF_FFFF_FFFF);
        self.a.mov64_rr(Reg::Rcx, reg);
        self.a.alu_and64_rr(Reg::Rcx, Reg::R8);
        self.a.mov64_ri(Reg::R8, 0x7FF0_0000_0000_0000);
        self.a.cmp64_rr(Reg::Rcx, Reg::R8);
        self.a.mov64_ri(Reg::Rdx, QNAN_F64);
        self.a.cmov64(Cc::A, reg, Reg::Rdx);
        if self.cfg.dn {
            self.a.mov64_rr(Reg::Rdx, reg);
            self.a.mov64_ri(Reg::R8, 0x7FF0_0000_0000_0000);
            self.a.alu_and64_rr(Reg::Rcx, Reg::R8);
            self.a.mov64_ri(Reg::R8, 0x8000_0000_0000_0000);
            self.a.alu_and64_rr(Reg::Rdx, Reg::R8);
            self.a.test64_rr(Reg::Rcx, Reg::Rcx);
            self.a.cmov64(Cc::E, reg, Reg::Rdx);
        }
    }

    /// Loads `DR(even_n)` = `(FR[even] << 32) | FR[even + 1]` into 64-bit `dst`
    /// (clobbers `r9`).
    fn load_dr_bits(&mut self, dst: Reg, even_n: u8) {
        let idx = even_n & 14;
        self.a.mov32_rm(dst, Reg::Rbx, Self::fr_off(idx));
        self.a.shl64_ri(dst, 32);
        self.a.mov32_rm(Reg::R9, Reg::Rbx, Self::fr_off(idx + 1));
        self.a.or64_rr(dst, Reg::R9);
    }

    /// Stores 64-bit `src` into `DR(even_n)` (`FR[even] = hi`, `FR[even + 1] = lo`).
    /// Clobbers `r9`.
    fn store_dr_bits(&mut self, even_n: u8, src: Reg) {
        let idx = even_n & 14;
        self.a.mov32_mr(Reg::Rbx, Self::fr_off(idx + 1), src);
        self.a.mov64_rr(Reg::R9, src);
        self.a.shr64_ri(Reg::R9, 32);
        self.a.mov32_mr(Reg::Rbx, Self::fr_off(idx), Reg::R9);
    }

    /// Emits a static exit to `target_pc` after adding `cycles_delta` cycles.
    ///
    /// If `target_pc == self.start_pc`, emits a direct self-loop back-edge with
    /// an inline `cycles >= limit` check!
    fn emit_static_branch(&mut self, target_pc: u32, cycles_delta: u32) {
        if target_pc == self.start_pc {
            self.a.add64_ri(Reg::R14, cycles_delta as i32);
            let exit_lbl = self.a.label();
            self.a.cmp64_rr(Reg::R14, Reg::R15);
            self.a.jcc(Cc::Ae, exit_lbl);
            if self.is_pure_spin_loop() {
                let normal_loop = self.a.label();
                self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SPIN_IO_FLAG);
                self.a.test32_rr(Reg::Rcx, Reg::Rcx);
                self.a.jcc(Cc::Ne, normal_loop);
                self.a.mov64_rr(Reg::R14, Reg::R15);
                self.a.jmp(exit_lbl);
                self.a.bind(normal_loop);
                self.a.mov32_mi(Reg::Rbp, OFF_SPIN_IO_FLAG, 0);
            }
            self.a.jmp(self.loop_top);
            self.exit_stubs.push(ExitStub {
                label: exit_lbl,
                pc: target_pc,
                reason: exit_reason::LIMIT,
                cycles_delta: 0,
                use_eax_pc: false,
            });
        } else {
            let lbl = self.a.label();
            self.a.jmp(lbl);
            self.static_exits.push(StaticExitStub { label: lbl, target_pc, cycles_delta });
        }
    }

    /// Emits a conditional static branch to `target_pc` when `cc` holds.
    ///
    /// When `target_pc == self.start_pc`, emits a tight self-loop back-edge
    /// with inline `cycles >= limit` check so inner loops execute with zero
    /// dispatch overhead.
    fn emit_cond_static_branch(&mut self, cc: Cc, target_pc: u32, cycles_delta: u32) {
        if target_pc == self.start_pc {
            let skip_lbl = self.a.label();
            let exit_lbl = self.a.label();
            let inv = match cc {
                Cc::E => Cc::Ne,
                Cc::Ne => Cc::E,
                other => other,
            };
            self.a.jcc(inv, skip_lbl);
            if cycles_delta > 0 {
                self.a.add64_ri(Reg::R14, cycles_delta as i32);
            }
            self.a.cmp64_rr(Reg::R14, Reg::R15);
            self.a.jcc(Cc::Ae, exit_lbl);
            if self.is_pure_spin_loop() {
                let normal_loop = self.a.label();
                self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SPIN_IO_FLAG);
                self.a.test32_rr(Reg::Rcx, Reg::Rcx);
                self.a.jcc(Cc::Ne, normal_loop);
                self.a.mov64_rr(Reg::R14, Reg::R15);
                self.a.jmp(exit_lbl);
                self.a.bind(normal_loop);
                self.a.mov32_mi(Reg::Rbp, OFF_SPIN_IO_FLAG, 0);
            }
            self.a.jmp(self.loop_top);
            self.a.bind(skip_lbl);
            self.exit_stubs.push(ExitStub {
                label: exit_lbl,
                pc: target_pc,
                reason: exit_reason::LIMIT,
                cycles_delta: 0,
                use_eax_pc: false,
            });
        } else {
            let lbl = self.a.label();
            self.a.jcc(cc, lbl);
            self.static_exits.push(StaticExitStub { label: lbl, target_pc, cycles_delta });
        }
    }

    /// Computes the [`DelayExit`] for a memory/PREF stub given the instruction's
    /// local `next_pc` and `cycles_after`.
    fn make_delay_exit(&self, next_pc: u32, cycles_after: u32) -> DelayExit {
        let slot_cost = cycles_after.saturating_sub(self.cycles);
        match self.delay_exit {
            None => DelayExit::Normal { next_pc, cycles_after },
            Some(DelayExit::Normal { .. }) => DelayExit::Normal { next_pc, cycles_after },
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

    /// Emits `cycles` update + `OFF_PC` update + `OFF_EXIT_REASON` + jump to exit trampoline
    /// for a [`DelayExit`].
    fn emit_delay_exit_body(&mut self, exit: DelayExit, reason: u32, io_flag: Option<u32>) {
        match exit {
            DelayExit::Normal { next_pc, cycles_after }
            | DelayExit::Static { target: next_pc, cycles_after } => {
                if cycles_after > 0 {
                    self.a.add64_ri(Reg::R14, cycles_after as i32);
                }
                self.a.mov32_mi(Reg::Rbp, OFF_PC, next_pc);
            }
            DelayExit::Latched { cycles_after } => {
                if cycles_after > 0 {
                    self.a.add64_ri(Reg::R14, cycles_after as i32);
                }
                self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_LATCH);
                self.a.mov32_mr(Reg::Rbp, OFF_PC, Reg::Rax);
            }
            DelayExit::Cond { on_true, target, fallthrough, taken_cycles, fall_cycles } => {
                let taken_lbl = self.a.label();
                let done_lbl = self.a.label();
                self.a.test32_mi(Reg::Rbp, OFF_LATCH, sr::T);
                let cc = if on_true { Cc::Ne } else { Cc::E };
                self.a.jcc(cc, taken_lbl);
                if fall_cycles > 0 {
                    self.a.add64_ri(Reg::R14, fall_cycles as i32);
                }
                self.a.mov32_mi(Reg::Rbp, OFF_PC, fallthrough);
                self.a.jmp(done_lbl);
                self.a.bind(taken_lbl);
                if taken_cycles > 0 {
                    self.a.add64_ri(Reg::R14, taken_cycles as i32);
                }
                self.a.mov32_mi(Reg::Rbp, OFF_PC, target);
                self.a.bind(done_lbl);
            }
        }
        if let Some(flag) = io_flag {
            self.a.mov32_mi(Reg::Rbp, OFF_IO_EXIT_FLAG, flag);
        }
        self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, reason);
        self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
    }

    /// Emits an indirect branch to the guest PC currently in `eax`.
    fn emit_indirect_branch(&mut self, cycles_delta: u32) {
        if cycles_delta > 0 {
            self.a.add64_ri(Reg::R14, cycles_delta as i32);
        }
        self.a.jmp_m(Reg::Rbp, OFF_DISPATCH_STUB);
    }

    /// Emits an immediate exit to interpreter at `pc` after adding `self.cycles`.
    fn emit_interp_exit(&mut self, pc: u32) {
        if self.cycles > 0 {
            self.a.add64_ri(Reg::R14, self.cycles as i32);
        }
        self.a.mov32_mi(Reg::Rbp, OFF_PC, pc);
        self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::INTERP_STEP);
        self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
    }

    /// Emits a memory load of `size` (`1`, `2`, `4`, or `8`) bytes from virtual
    /// address in `esi`.
    ///
    /// Result is returned in `eax` (sign-extended for `size` 1 and 2!) or `rax`
    /// (for `size == 8`). Preserves `r10`, `r11`.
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
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, 0xFC00_0000);
                    self.a.cmp32_ri(Reg::Rcx, 0x7C00_0000);
                    self.a.jcc(Cc::E, ocram_lbl);
                }
                if self.cfg.priv_mode {
                    // Fast path 1: P1/P2 (0x8000_0000..0xC000_0000) bypasses TLB!
                    let try_tlb_lbl = self.a.label();
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.sub32_ri(Reg::Rcx, 0x8000_0000u32 as i32);
                    self.a.cmp32_ri(Reg::Rcx, 0x4000_0000);
                    self.a.jcc(Cc::Ae, try_tlb_lbl);
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, align_mask);
                    self.a.sub32_ri(Reg::Rcx, self.cfg.ram_base as i32);
                    self.a.cmp32_ri(Reg::Rcx, max_off);
                    self.a.jcc(Cc::B, do_load_lbl);
                    self.a.jmp(slow_lbl);
                    self.a.bind(try_tlb_lbl);
                }

                // Fast path 2: Inline 4 KiB Software TLB lookup for P0/P3 Main RAM!
                if size == 8 {
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, 0xFFF);
                    self.a.cmp32_ri(Reg::Rcx, 0xFF8);
                    self.a.jcc(Cc::A, slow_lbl);
                }
                self.a.mov32_rr(Reg::R8, Reg::Rsi);
                self.a.shr32_ri(Reg::R8, 12);
                self.a.and32_ri(Reg::R8, SOFT_TLB_MASK);
                self.a.shl64_ri(Reg::R8, 4);
                self.a.mov64_rm(Reg::R9, Reg::Rbp, OFF_SOFT_TLB_PTR);
                self.a.add64_rr(Reg::R8, Reg::R9);
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, 0xFFFF_F000);
                self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_TLB_KEY);
                self.a.or32_rr(Reg::Rcx, Reg::Rax);
                self.a.cmp32_mr(Reg::R8, OFF_TLB_READ_TAG, Reg::Rcx);
                self.a.jcc(Cc::Ne, slow_lbl);
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, 0xFFF & align_mask);
                self.a.mov32_rm(Reg::Rax, Reg::R8, OFF_TLB_RAM_OFF);
                self.a.or32_rr(Reg::Rcx, Reg::Rax);
                self.a.bind(do_load_lbl);
            } else {
                // Fast path (MMU off): va < 0xE000_0000 (plus inline 8 KiB OCRAM when CCR.ORA == 1)
                // && ((va & 0x1FFF_FFFF) & align) - ram_base < ram_len.
                self.a.cmp32_ri(Reg::Rsi, 0xE000_0000);
                self.a.jcc(Cc::Ae, slow_lbl);
                if self.cfg.ocram_en {
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, 0xFC00_0000);
                    self.a.cmp32_ri(Reg::Rcx, 0x7C00_0000);
                    self.a.jcc(Cc::E, ocram_lbl);
                }
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, align_mask);
                self.a.sub32_ri(Reg::Rcx, self.cfg.ram_base as i32);
                self.a.cmp32_ri(Reg::Rcx, max_off);
                self.a.jcc(Cc::Ae, slow_lbl);
            }

            match size {
                1 => self.a.movsx8_rm_sib(Reg::Rax, Reg::R13, Reg::Rcx, 1, 0),
                2 => self.a.movsx16_rm_sib(Reg::Rax, Reg::R13, Reg::Rcx, 1, 0),
                4 => self.a.mov32_rm_sib(Reg::Rax, Reg::R13, Reg::Rcx, 1, 0),
                _ => self.a.mov64_rm_sib(Reg::Rax, Reg::R13, Reg::Rcx, 1, 0),
            }
            if self.cfg.ocram_en {
                self.a.jmp(resume_lbl);
                self.a.bind(ocram_lbl);
                self.a.mov64_rm(Reg::R8, Reg::Rbp, OFF_OCRAM_PTR);
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, ocram_mask);
                match size {
                    1 => self.a.movsx8_rm_sib(Reg::Rax, Reg::R8, Reg::Rcx, 1, 0),
                    2 => self.a.movsx16_rm_sib(Reg::Rax, Reg::R8, Reg::Rcx, 1, 0),
                    4 => self.a.mov32_rm_sib(Reg::Rax, Reg::R8, Reg::Rcx, 1, 0),
                    _ => self.a.mov64_rm_sib(Reg::Rax, Reg::R8, Reg::Rcx, 1, 0),
                }
            }
            self.a.bind(resume_lbl);
        } else {
            self.a.jmp(slow_lbl);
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

    /// Emits a memory store of `size` (`1`, `2`, `4`, or `8`) bytes of `rdx` to
    /// virtual address in `esi`.
    ///
    /// Includes inline Main RAM store + L1/L2 SMC check (plus inline 4 KiB
    /// software TLB when `MMUCR.AT == 1`), inline Store Queue (`0xE000_0000..=0xE3FF_FFFF`)
    /// store, and out-of-line slow-path helper.
    /// If `post_update_reg` is `Some((reg, new_off))`, `R[reg]` is updated to
    /// `esi` AFTER the store succeeds (so a faulting store never mutates `R[reg]`).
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
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, 0xFC00_0000);
                    self.a.cmp32_ri(Reg::Rcx, 0x7C00_0000);
                    self.a.jcc(Cc::E, ocram_lbl);
                }
                if self.cfg.priv_mode {
                    self.a.cmp32_ri(Reg::Rsi, 0xE000_0000);
                    self.a.jcc(Cc::Ae, sq_check_lbl);

                    // Fast path 1: P1/P2 (0x8000_0000..0xC000_0000) bypasses TLB!
                    let try_tlb_lbl = self.a.label();
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.sub32_ri(Reg::Rcx, 0x8000_0000u32 as i32);
                    self.a.cmp32_ri(Reg::Rcx, 0x4000_0000);
                    self.a.jcc(Cc::Ae, try_tlb_lbl);
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, align_mask);
                    self.a.sub32_ri(Reg::Rcx, self.cfg.ram_base as i32);
                    self.a.cmp32_ri(Reg::Rcx, max_off);
                    self.a.jcc(Cc::B, do_store_lbl);
                    self.a.jmp(slow_lbl);
                    self.a.bind(try_tlb_lbl);
                }

                // Fast path 2: Inline 4 KiB Software TLB lookup for P0/P3 writable dirty RAM!
                if size == 8 {
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, 0xFFF);
                    self.a.cmp32_ri(Reg::Rcx, 0xFF8);
                    self.a.jcc(Cc::A, slow_lbl);
                }
                self.a.mov32_rr(Reg::R8, Reg::Rsi);
                self.a.shr32_ri(Reg::R8, 12);
                self.a.and32_ri(Reg::R8, SOFT_TLB_MASK);
                self.a.shl64_ri(Reg::R8, 4);
                self.a.mov64_rm(Reg::R9, Reg::Rbp, OFF_SOFT_TLB_PTR);
                self.a.add64_rr(Reg::R8, Reg::R9);
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, 0xFFFF_F000);
                self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_TLB_KEY);
                self.a.or32_rr(Reg::Rcx, Reg::Rax);
                self.a.cmp32_mr(Reg::R8, OFF_TLB_WRITE_TAG, Reg::Rcx);
                self.a.jcc(Cc::Ne, slow_lbl);
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, 0xFFF & align_mask);
                self.a.mov32_rm(Reg::Rax, Reg::R8, OFF_TLB_RAM_OFF);
                self.a.or32_rr(Reg::Rcx, Reg::Rax);
                self.a.bind(do_store_lbl);
            } else {
                self.a.cmp32_ri(Reg::Rsi, 0xE000_0000);
                self.a.jcc(Cc::Ae, sq_check_lbl);
                if self.cfg.ocram_en {
                    self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                    self.a.and32_ri(Reg::Rcx, 0xFC00_0000);
                    self.a.cmp32_ri(Reg::Rcx, 0x7C00_0000);
                    self.a.jcc(Cc::E, ocram_lbl);
                }
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, align_mask);
                self.a.sub32_ri(Reg::Rcx, self.cfg.ram_base as i32);
                self.a.cmp32_ri(Reg::Rcx, max_off);
                self.a.jcc(Cc::Ae, slow_lbl);
                self.a.bind(do_store_lbl);
            }

            // Fast RAM write! (`rcx` = physical RAM offset, `rdx` = value)
            match size {
                1 => self.a.mov8_mr_sib(Reg::R13, Reg::Rcx, 1, 0, Reg::Rdx),
                2 => self.a.mov16_mr_sib(Reg::R13, Reg::Rcx, 1, 0, Reg::Rdx),
                4 => self.a.mov32_mr_sib(Reg::R13, Reg::Rcx, 1, 0, Reg::Rdx),
                _ => self.a.mov64_mr_sib(Reg::R13, Reg::Rcx, 1, 0, Reg::Rdx),
            }
            if let Some((reg, _)) = post_update_reg {
                self.store_r(reg, Reg::Rsi);
            }

            // Inline L1 4 KiB SMC check (`code_pages[rcx >> 12] != 0`, plus next page for 8B crossing).
            let smc_lbl = self.a.label();
            self.a.mov32_rr(Reg::R8, Reg::Rcx);
            self.a.shr32_ri(Reg::R8, 12);
            self.a.mov64_rm(Reg::R9, Reg::Rbp, OFF_CODE_PAGES_PTR);
            self.a.cmp8_mi_sib(Reg::R9, Reg::R8, 1, 0, 0);
            self.a.jcc(Cc::Ne, smc_lbl);
            if size == 8 {
                self.a.mov32_rr(Reg::R8, Reg::Rcx);
                self.a.add32_ri(Reg::R8, 7);
                self.a.shr32_ri(Reg::R8, 12);
                self.a.cmp8_mi_sib(Reg::R9, Reg::R8, 1, 0, 0);
                self.a.jcc(Cc::Ne, smc_lbl);
            }
            self.a.jmp(resume_lbl);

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
                self.a.mov64_rm(Reg::R8, Reg::Rbp, OFF_OCRAM_PTR);
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, ocram_mask);
                match size {
                    1 => self.a.mov8_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                    2 => self.a.mov16_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                    4 => self.a.mov32_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                    _ => self.a.mov64_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                }
                if let Some((reg, _)) = post_update_reg {
                    self.store_r(reg, Reg::Rsi);
                }
                self.a.jmp(resume_lbl);
            }

            // Inline Store Queue write (`0xE000_0000..=0xE3FF_FFFF`, privileged or MMU off).
            self.a.bind(sq_check_lbl);
            if !self.cfg.mmu_at || self.cfg.priv_mode {
                self.a.cmp32_ri(Reg::Rsi, 0xE400_0000);
                self.a.jcc(Cc::Ae, slow_lbl);
                self.a.mov64_rm(Reg::R8, Reg::Rbp, OFF_SQ0_PTR);
                self.a.mov64_rm(Reg::R9, Reg::Rbp, OFF_SQ1_PTR);
                self.a.test32_ri(Reg::Rsi, 0x20);
                self.a.cmov64(Cc::Ne, Reg::R8, Reg::R9);
                let sq_mask = match size {
                    1 => 0x1F,
                    2 => 0x1E,
                    4 => 0x1C,
                    _ => 0x18,
                };
                self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
                self.a.and32_ri(Reg::Rcx, sq_mask);
                match size {
                    1 => self.a.mov8_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                    2 => self.a.mov16_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                    4 => self.a.mov32_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                    _ => self.a.mov64_mr_sib(Reg::R8, Reg::Rcx, 1, 0, Reg::Rdx),
                }
                if let Some((reg, _)) = post_update_reg {
                    self.store_r(reg, Reg::Rsi);
                }
            }
            self.a.bind(resume_lbl);
        } else {
            self.a.jmp(slow_lbl);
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

    /// Emits `PREF @Rn` (addr in `esi`): 0-cost fallthrough outside `0xE000_0000..0xE400_0000`,
    /// calls `pref_fn` helper inside Store Queue window.
    fn emit_pref(&mut self, fault_pc: u32, next_pc: u32, cycles_after: u32) {
        let pref_lbl = self.a.label();
        let resume_lbl = self.a.label();
        self.a.mov32_rr(Reg::Rcx, Reg::Rsi);
        self.a.and32_ri(Reg::Rcx, 0xFC00_0000);
        self.a.cmp32_ri(Reg::Rcx, 0xE000_0000);
        self.a.jcc(Cc::E, pref_lbl);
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

    /// Lowers one non-branch SH-4 instruction `op` at `pc` (with `fault_pc`
    /// equal to `pc` normally, or the branch PC when inside a delay slot).
    ///
    /// Returns `Some((cycles_cost, ends_block))`, or `None` if this instruction
    /// is unsupported natively and must fall back to the interpreter.
    #[allow(clippy::too_many_lines)]
    fn lower_non_branch(&mut self, op: u16, pc: u32, fault_pc: u32) -> Option<(u32, bool)> {
        let n = ((op >> 8) & 15) as u8;
        let m = ((op >> 4) & 15) as u8;
        let d4 = u32::from(op & 15);
        let i8s = i32::from(op as i8) as u32;
        let i8u = u32::from(op & 0xFF);
        let next_pc = pc.wrapping_add(2);

        match op >> 12 {
            0x0 => match op & 15 {
                0x2 => {
                    // STC ctl, Rn
                    match m {
                        0 if self.cfg.priv_mode => {
                            self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                            self.store_r(n, Reg::Rax);
                            Some((1, false))
                        }
                        1 => {
                            self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_GBR);
                            self.store_r(n, Reg::Rax);
                            Some((1, false))
                        }
                        2 if self.cfg.priv_mode => {
                            self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_VBR);
                            self.store_r(n, Reg::Rax);
                            Some((1, false))
                        }
                        3 if self.cfg.priv_mode => {
                            self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SSR);
                            self.store_r(n, Reg::Rax);
                            Some((1, false))
                        }
                        4 if self.cfg.priv_mode => {
                            self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SPC);
                            self.store_r(n, Reg::Rax);
                            Some((1, false))
                        }
                        8..=15 if self.cfg.priv_mode => {
                            self.a.mov64_rm(Reg::Rcx, Reg::Rbp, OFF_R_BANK_PTR);
                            self.a.mov32_rm(Reg::Rax, Reg::Rcx, i32::from(m & 7) * 4);
                            self.store_r(n, Reg::Rax);
                            Some((1, false))
                        }
                        _ => None,
                    }
                }
                0x3 => match m {
                    0x8 => {
                        // PREF @Rn
                        self.load_r(Reg::Rsi, n);
                        self.emit_pref(fault_pc, next_pc, self.cycles + 1);
                        Some((1, false))
                    }
                    0x9..=0xB => Some((1, false)), // OCBI / OCBP / OCBWB
                    0xC => {
                        // MOVCA.L R0, @Rn
                        self.load_r(Reg::Rsi, n);
                        self.load_r(Reg::Rdx, 0);
                        self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                        Some((1, false))
                    }
                    _ => None,
                },
                0x4 => {
                    // MOV.B Rm, @(R0, Rn)
                    self.load_r(Reg::Rsi, n);
                    self.load_r(Reg::Rax, 0);
                    self.a.add32_rr(Reg::Rsi, Reg::Rax);
                    self.load_r(Reg::Rdx, m);
                    self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x5 => {
                    // MOV.W Rm, @(R0, Rn)
                    self.load_r(Reg::Rsi, n);
                    self.load_r(Reg::Rax, 0);
                    self.a.add32_rr(Reg::Rsi, Reg::Rax);
                    self.load_r(Reg::Rdx, m);
                    self.emit_mem_write(2, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x6 => {
                    // MOV.L Rm, @(R0, Rn)
                    self.load_r(Reg::Rsi, n);
                    self.load_r(Reg::Rax, 0);
                    self.a.add32_rr(Reg::Rsi, Reg::Rax);
                    self.load_r(Reg::Rdx, m);
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x7 => {
                    // MUL.L Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.imul32_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACL, Reg::Rax);
                    Some((2, false))
                }
                0x8 => match (op >> 4) & 0xFF {
                    0x00 => {
                        // CLRT
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                        self.a.and32_ri(Reg::Rax, !sr::T);
                        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rax);
                        Some((1, false))
                    }
                    0x01 => {
                        // SETT
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                        self.a.or32_ri(Reg::Rax, sr::T);
                        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rax);
                        Some((1, false))
                    }
                    0x02 => {
                        // CLRMAC
                        self.a.mov32_mi(Reg::Rbp, OFF_MACH, 0);
                        self.a.mov32_mi(Reg::Rbp, OFF_MACL, 0);
                        Some((1, false))
                    }
                    0x04 => {
                        // CLRS
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                        self.a.and32_ri(Reg::Rax, !sr::S);
                        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rax);
                        Some((1, false))
                    }
                    0x05 => {
                        // SETS
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                        self.a.or32_ri(Reg::Rax, sr::S);
                        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rax);
                        Some((1, false))
                    }
                    _ => None, // LDTLB -> interpreter
                },
                0x9 => match (op >> 4) & 0xFF {
                    0x00 => Some((1, false)), // NOP
                    0x01 => {
                        // DIV0U
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                        self.a.and32_ri(Reg::Rax, !(sr::Q | sr::M | sr::T));
                        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rax);
                        Some((1, false))
                    }
                    _ if m == 2 => {
                        // MOVT Rn
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                        self.a.and32_ri(Reg::Rax, sr::T);
                        self.store_r(n, Reg::Rax);
                        Some((1, false))
                    }
                    _ => None,
                },
                0xA => match m {
                    0x0 => {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_MACH);
                        self.store_r(n, Reg::Rax);
                        Some((1, false))
                    }
                    0x1 => {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_MACL);
                        self.store_r(n, Reg::Rax);
                        Some((1, false))
                    }
                    0x2 => {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_PR);
                        self.store_r(n, Reg::Rax);
                        Some((1, false))
                    }
                    0x5 if !self.cfg.fd => {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPUL);
                        self.store_r(n, Reg::Rax);
                        Some((1, false))
                    }
                    0x6 if !self.cfg.fd => {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPSCR);
                        self.store_r(n, Reg::Rax);
                        Some((1, false))
                    }
                    _ => None,
                },
                0xC => {
                    // MOV.B @(R0, Rm), Rn
                    self.load_r(Reg::Rsi, m);
                    self.load_r(Reg::Rax, 0);
                    self.a.add32_rr(Reg::Rsi, Reg::Rax);
                    self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xD => {
                    // MOV.W @(R0, Rm), Rn
                    self.load_r(Reg::Rsi, m);
                    self.load_r(Reg::Rax, 0);
                    self.a.add32_rr(Reg::Rsi, Reg::Rax);
                    self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xE => {
                    // MOV.L @(R0, Rm), Rn
                    self.load_r(Reg::Rsi, m);
                    self.load_r(Reg::Rax, 0);
                    self.a.add32_rr(Reg::Rsi, Reg::Rax);
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                _ => None, // MAC.L -> interpreter
            },
            0x1 => {
                // MOV.L Rm, @(d4*4, Rn)
                self.load_r(Reg::Rsi, n);
                if d4 != 0 {
                    self.a.add32_ri(Reg::Rsi, (d4 << 2) as i32);
                }
                self.load_r(Reg::Rdx, m);
                self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                Some((1, false))
            }
            0x2 => match op & 15 {
                0x0 => {
                    self.load_r(Reg::Rsi, n);
                    self.load_r(Reg::Rdx, m);
                    self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x1 => {
                    self.load_r(Reg::Rsi, n);
                    self.load_r(Reg::Rdx, m);
                    self.emit_mem_write(2, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x2 => {
                    self.load_r(Reg::Rsi, n);
                    self.load_r(Reg::Rdx, m);
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x4 => {
                    // MOV.B Rm, @-Rn (writes original R[m] before decrement!)
                    self.load_r(Reg::Rdx, m);
                    self.load_r(Reg::Rsi, n);
                    self.a.sub32_ri(Reg::Rsi, 1);
                    self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 1, Some((n, -1)));
                    Some((1, false))
                }
                0x5 => {
                    // MOV.W Rm, @-Rn
                    self.load_r(Reg::Rdx, m);
                    self.load_r(Reg::Rsi, n);
                    self.a.sub32_ri(Reg::Rsi, 2);
                    self.emit_mem_write(2, fault_pc, next_pc, self.cycles + 1, Some((n, -2)));
                    Some((1, false))
                }
                0x6 => {
                    // MOV.L Rm, @-Rn
                    self.load_r(Reg::Rdx, m);
                    self.load_r(Reg::Rsi, n);
                    self.a.sub32_ri(Reg::Rsi, 4);
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, Some((n, -4)));
                    Some((1, false))
                }
                0x7 => {
                    // DIV0S Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.a.shr32_ri(Reg::Rax, 31); // a
                    self.load_r(Reg::Rdx, m);
                    self.a.shr32_ri(Reg::Rdx, 31); // b
                    self.a.mov32_rr(Reg::R8, Reg::Rax);
                    self.a.xor32_rr(Reg::R8, Reg::Rdx); // a ^ b -> T
                    self.a.shl32_ri(Reg::Rax, 8); // Q
                    self.a.shl32_ri(Reg::Rdx, 9); // M
                    self.a.or32_rr(Reg::Rax, Reg::Rdx);
                    self.a.or32_rr(Reg::Rax, Reg::R8);
                    self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SR);
                    self.a.and32_ri(Reg::Rcx, !(sr::Q | sr::M | sr::T));
                    self.a.or32_rr(Reg::Rcx, Reg::Rax);
                    self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rcx);
                    Some((1, false))
                }
                0x8 => {
                    // TST Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.test32_rr(Reg::Rax, Reg::Rcx);
                    self.set_t_cc(Cc::E);
                    Some((1, false))
                }
                0x9 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.and32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xA => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.xor32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xB => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.or32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xC => {
                    // CMP/STR Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.xor32_rr(Reg::Rax, Reg::Rcx);
                    let yes = self.a.label();
                    let done = self.a.label();
                    self.a.test32_ri(Reg::Rax, 0x0000_00FF);
                    self.a.jcc(Cc::E, yes);
                    self.a.test32_ri(Reg::Rax, 0x0000_FF00);
                    self.a.jcc(Cc::E, yes);
                    self.a.test32_ri(Reg::Rax, 0x00FF_0000);
                    self.a.jcc(Cc::E, yes);
                    self.a.test32_ri(Reg::Rax, 0xFF00_0000);
                    self.a.jcc(Cc::E, yes);
                    self.a.mov32_ri(Reg::Rax, 0);
                    self.a.jmp(done);
                    self.a.bind(yes);
                    self.a.mov32_ri(Reg::Rax, 1);
                    self.a.bind(done);
                    self.set_t_reg(Reg::Rax);
                    Some((1, false))
                }
                0xD => {
                    // XTRCT Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.a.shr32_ri(Reg::Rax, 16);
                    self.load_r(Reg::Rcx, m);
                    self.a.shl32_ri(Reg::Rcx, 16);
                    self.a.or32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xE => {
                    // MULU.W Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.a.movzx16_rr(Reg::Rax, Reg::Rax);
                    self.load_r(Reg::Rcx, m);
                    self.a.movzx16_rr(Reg::Rcx, Reg::Rcx);
                    self.a.imul32_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACL, Reg::Rax);
                    Some((1, false))
                }
                0xF => {
                    // MULS.W Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.a.movsx16_rr(Reg::Rax, Reg::Rax);
                    self.load_r(Reg::Rcx, m);
                    self.a.movsx16_rr(Reg::Rcx, Reg::Rcx);
                    self.a.imul32_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACL, Reg::Rax);
                    Some((1, false))
                }
                _ => None,
            },
            0x3 => match op & 15 {
                0x0 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.cmp32_rr(Reg::Rax, Reg::Rcx);
                    self.set_t_cc(Cc::E);
                    Some((1, false))
                }
                0x2 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.cmp32_rr(Reg::Rax, Reg::Rcx);
                    self.set_t_cc(Cc::Ae);
                    Some((1, false))
                }
                0x3 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.cmp32_rr(Reg::Rax, Reg::Rcx);
                    self.set_t_cc(Cc::Ge);
                    Some((1, false))
                }
                0x4 => {
                    // DIV1 Rm, Rn
                    self.a.mov32_rm(Reg::R8, Reg::Rbp, OFF_SR); // sr
                    self.load_r(Reg::Rax, n);
                    self.a.mov32_rr(Reg::R9, Reg::Rax);
                    self.a.shr32_ri(Reg::R9, 31); // new_q_bit
                    self.a.shl32_ri(Reg::Rax, 1);
                    self.a.mov32_rr(Reg::Rcx, Reg::R8);
                    self.a.and32_ri(Reg::Rcx, 1); // T
                    self.a.or32_rr(Reg::Rax, Reg::Rcx); // shifted
                    self.load_r(Reg::Rdx, m); // R[m]

                    // Check old_q == M: ((sr >> 8) ^ (sr >> 9)) & 1 == 0
                    self.a.mov32_rr(Reg::Rcx, Reg::R8);
                    self.a.shr32_ri(Reg::Rcx, 8);
                    self.a.mov32_rr(Reg::R10, Reg::R8);
                    self.a.shr32_ri(Reg::R10, 9);
                    self.a.and32_ri(Reg::R10, 1); // mm
                    self.a.xor32_rr(Reg::Rcx, Reg::R10);
                    self.a.test32_ri(Reg::Rcx, 1);

                    let do_add = self.a.label();
                    let after_op = self.a.label();
                    self.a.jcc(Cc::Ne, do_add);
                    self.a.sub32_rr(Reg::Rax, Reg::Rdx);
                    self.a.setcc(Cc::B, Reg::Rcx); // borrow
                    self.a.jmp(after_op);
                    self.a.bind(do_add);
                    self.a.add32_rr(Reg::Rax, Reg::Rdx);
                    self.a.setcc(Cc::B, Reg::Rcx); // carry
                    self.a.bind(after_op);

                    self.store_r(n, Reg::Rax);
                    self.a.movzx8_rr(Reg::Rcx, Reg::Rcx); // carry
                    // q = new_q_bit ^ mm ^ carry
                    self.a.xor32_rr(Reg::R9, Reg::R10);
                    self.a.xor32_rr(Reg::R9, Reg::Rcx); // q (0 or 1)
                    // t = (q == mm) = (q ^ mm ^ 1)
                    self.a.mov32_rr(Reg::Rcx, Reg::R9);
                    self.a.xor32_rr(Reg::Rcx, Reg::R10);
                    self.a.xor32_ri(Reg::Rcx, 1); // t
                    self.a.shl32_ri(Reg::R9, 8); // Q bit
                    self.a.and32_ri(Reg::R8, !(sr::Q | sr::T));
                    self.a.or32_rr(Reg::R8, Reg::R9);
                    self.a.or32_rr(Reg::R8, Reg::Rcx);
                    self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::R8);
                    Some((1, false))
                }
                0x5 => {
                    // DMULU.L Rm, Rn
                    self.load_r(Reg::Rax, n); // zero-extended to 64 bits
                    self.load_r(Reg::Rcx, m);
                    self.a.imul64_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACL, Reg::Rax);
                    self.a.shr64_ri(Reg::Rax, 32);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACH, Reg::Rax);
                    Some((2, false))
                }
                0x6 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.cmp32_rr(Reg::Rax, Reg::Rcx);
                    self.set_t_cc(Cc::A);
                    Some((1, false))
                }
                0x7 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.cmp32_rr(Reg::Rax, Reg::Rcx);
                    self.set_t_cc(Cc::G);
                    Some((1, false))
                }
                0x8 => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.sub32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xA => {
                    // SUBC Rm, Rn
                    self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_SR);
                    self.a.bt32_ri(Reg::Rdx, 0); // CF = T
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.sbb32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    self.set_t_cc(Cc::B);
                    Some((1, false))
                }
                0xB => {
                    // SUBV Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.sub32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    self.set_t_cc(Cc::O);
                    Some((1, false))
                }
                0xC => {
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.add32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xD => {
                    // DMULS.L Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.a.movsxd64_rr(Reg::Rax, Reg::Rax);
                    self.load_r(Reg::Rcx, m);
                    self.a.movsxd64_rr(Reg::Rcx, Reg::Rcx);
                    self.a.imul64_rr(Reg::Rax, Reg::Rcx);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACL, Reg::Rax);
                    self.a.shr64_ri(Reg::Rax, 32);
                    self.a.mov32_mr(Reg::Rbp, OFF_MACH, Reg::Rax);
                    Some((2, false))
                }
                0xE => {
                    // ADDC Rm, Rn
                    self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_SR);
                    self.a.bt32_ri(Reg::Rdx, 0); // CF = T
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.adc32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    self.set_t_cc(Cc::B);
                    Some((1, false))
                }
                0xF => {
                    // ADDV Rm, Rn
                    self.load_r(Reg::Rax, n);
                    self.load_r(Reg::Rcx, m);
                    self.a.add32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    self.set_t_cc(Cc::O);
                    Some((1, false))
                }
                _ => None,
            },
            0x4 => self.lower_4(op, n, m, fault_pc, next_pc),
            0x5 => {
                // MOV.L @(d4*4, Rm), Rn
                self.load_r(Reg::Rsi, m);
                if d4 != 0 {
                    self.a.add32_ri(Reg::Rsi, (d4 << 2) as i32);
                }
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.store_r(n, Reg::Rax);
                Some((1, false))
            }
            0x6 => match op & 15 {
                0x0 => {
                    self.load_r(Reg::Rsi, m);
                    self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x1 => {
                    self.load_r(Reg::Rsi, m);
                    self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x2 => {
                    self.load_r(Reg::Rsi, m);
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x3 => {
                    self.load_r(Reg::Rax, m);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x4 => {
                    // MOV.B @Rm+, Rn
                    self.load_r(Reg::Rsi, m);
                    self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 1);
                    if n != m {
                        self.load_r(Reg::Rcx, m);
                        self.a.add32_ri(Reg::Rcx, 1);
                        self.store_r(m, Reg::Rcx);
                    }
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x5 => {
                    // MOV.W @Rm+, Rn
                    self.load_r(Reg::Rsi, m);
                    self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                    if n != m {
                        self.load_r(Reg::Rcx, m);
                        self.a.add32_ri(Reg::Rcx, 2);
                        self.store_r(m, Reg::Rcx);
                    }
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x6 => {
                    // MOV.L @Rm+, Rn
                    self.load_r(Reg::Rsi, m);
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    if n != m {
                        self.load_r(Reg::Rcx, m);
                        self.a.add32_ri(Reg::Rcx, 4);
                        self.store_r(m, Reg::Rcx);
                    }
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x7 => {
                    self.load_r(Reg::Rax, m);
                    self.a.not32(Reg::Rax);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x8 => {
                    // SWAP.B Rm, Rn
                    self.load_r(Reg::Rax, m);
                    self.a.rol16_ri(Reg::Rax, 8);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0x9 => {
                    // SWAP.W Rm, Rn
                    self.load_r(Reg::Rax, m);
                    self.a.rol32_ri(Reg::Rax, 16);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xA => {
                    // NEGC Rm, Rn
                    self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_SR);
                    self.a.bt32_ri(Reg::Rdx, 0); // CF = T
                    self.a.mov32_ri(Reg::Rax, 0);
                    self.load_r(Reg::Rcx, m);
                    self.a.sbb32_rr(Reg::Rax, Reg::Rcx);
                    self.store_r(n, Reg::Rax);
                    self.set_t_cc(Cc::B);
                    Some((1, false))
                }
                0xB => {
                    self.load_r(Reg::Rax, m);
                    self.a.neg32(Reg::Rax);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xC => {
                    self.load_r(Reg::Rax, m);
                    self.a.movzx8_rr(Reg::Rax, Reg::Rax);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xD => {
                    self.load_r(Reg::Rax, m);
                    self.a.movzx16_rr(Reg::Rax, Reg::Rax);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                0xE => {
                    self.load_r(Reg::Rax, m);
                    self.a.movsx8_rr(Reg::Rax, Reg::Rax);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
                _ => {
                    self.load_r(Reg::Rax, m);
                    self.a.movsx16_rr(Reg::Rax, Reg::Rax);
                    self.store_r(n, Reg::Rax);
                    Some((1, false))
                }
            },
            0x7 => {
                // ADD #imm, Rn
                self.load_r(Reg::Rax, n);
                self.a.add32_ri(Reg::Rax, i8s as i32);
                self.store_r(n, Reg::Rax);
                Some((1, false))
            }
            0x8 => match n {
                0x0 => {
                    self.load_r(Reg::Rsi, m);
                    if d4 != 0 {
                        self.a.add32_ri(Reg::Rsi, d4 as i32);
                    }
                    self.load_r(Reg::Rdx, 0);
                    self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x1 => {
                    self.load_r(Reg::Rsi, m);
                    if d4 != 0 {
                        self.a.add32_ri(Reg::Rsi, (d4 << 1) as i32);
                    }
                    self.load_r(Reg::Rdx, 0);
                    self.emit_mem_write(2, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x4 => {
                    self.load_r(Reg::Rsi, m);
                    if d4 != 0 {
                        self.a.add32_ri(Reg::Rsi, d4 as i32);
                    }
                    self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0x5 => {
                    self.load_r(Reg::Rsi, m);
                    if d4 != 0 {
                        self.a.add32_ri(Reg::Rsi, (d4 << 1) as i32);
                    }
                    self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0x8 => {
                    // CMP/EQ #imm, R0
                    self.load_r(Reg::Rax, 0);
                    self.a.cmp32_ri(Reg::Rax, i8s);
                    self.set_t_cc(Cc::E);
                    Some((1, false))
                }
                _ => None,
            },
            0x9 => {
                // MOV.W @(disp, PC), Rn
                let addr = pc.wrapping_add(4).wrapping_add(i8u << 1);
                self.a.mov32_ri(Reg::Rsi, addr);
                self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                self.store_r(n, Reg::Rax);
                Some((1, false))
            }
            0xC => match n {
                0x0 => {
                    self.a.mov32_rm(Reg::Rsi, Reg::Rbp, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_ri(Reg::Rsi, i8u as i32);
                    }
                    self.load_r(Reg::Rdx, 0);
                    self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x1 => {
                    self.a.mov32_rm(Reg::Rsi, Reg::Rbp, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_ri(Reg::Rsi, (i8u << 1) as i32);
                    }
                    self.load_r(Reg::Rdx, 0);
                    self.emit_mem_write(2, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x2 => {
                    self.a.mov32_rm(Reg::Rsi, Reg::Rbp, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_ri(Reg::Rsi, (i8u << 2) as i32);
                    }
                    self.load_r(Reg::Rdx, 0);
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                    Some((1, false))
                }
                0x4 => {
                    self.a.mov32_rm(Reg::Rsi, Reg::Rbp, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_ri(Reg::Rsi, i8u as i32);
                    }
                    self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0x5 => {
                    self.a.mov32_rm(Reg::Rsi, Reg::Rbp, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_ri(Reg::Rsi, (i8u << 1) as i32);
                    }
                    self.emit_mem_read(2, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0x6 => {
                    self.a.mov32_rm(Reg::Rsi, Reg::Rbp, OFF_GBR);
                    if i8u != 0 {
                        self.a.add32_ri(Reg::Rsi, (i8u << 2) as i32);
                    }
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0x7 => {
                    // MOVA @(disp, PC), R0
                    let addr = (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2);
                    self.a.mov32_ri(Reg::Rax, addr);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0x8 => {
                    self.load_r(Reg::Rax, 0);
                    self.a.test32_ri(Reg::Rax, i8u);
                    self.set_t_cc(Cc::E);
                    Some((1, false))
                }
                0x9 => {
                    self.load_r(Reg::Rax, 0);
                    self.a.and32_ri(Reg::Rax, i8u);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0xA => {
                    self.load_r(Reg::Rax, 0);
                    self.a.xor32_ri(Reg::Rax, i8u);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                0xB => {
                    self.load_r(Reg::Rax, 0);
                    self.a.or32_ri(Reg::Rax, i8u);
                    self.store_r(0, Reg::Rax);
                    Some((1, false))
                }
                _ => None, // TRAPA, TST.B/AND.B/OR.B/XOR.B -> interpreter
            },
            0xD => {
                // MOV.L @(disp, PC), Rn
                let addr = (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2);
                self.a.mov32_ri(Reg::Rsi, addr);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.store_r(n, Reg::Rax);
                Some((1, false))
            }
            0xE => {
                // MOV #imm, Rn
                self.a.mov32_ri(Reg::Rax, i8s);
                self.store_r(n, Reg::Rax);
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
                self.load_r(Reg::Rax, n);
                self.load_r(Reg::Rcx, m);
                let neg_lbl = self.a.label();
                let neg_zero = self.a.label();
                let done = self.a.label();
                self.a.test32_rr(Reg::Rcx, Reg::Rcx);
                self.a.jcc(Cc::S, neg_lbl);
                self.a.shl32_cl(Reg::Rax);
                self.a.jmp(done);
                self.a.bind(neg_lbl);
                self.a.and32_ri(Reg::Rcx, 31);
                self.a.jcc(Cc::E, neg_zero);
                self.a.mov32_ri(Reg::Rdx, 32);
                self.a.sub32_rr(Reg::Rdx, Reg::Rcx);
                self.a.mov32_rr(Reg::Rcx, Reg::Rdx);
                self.a.sar32_cl(Reg::Rax);
                self.a.jmp(done);
                self.a.bind(neg_zero);
                self.a.sar32_ri(Reg::Rax, 31);
                self.a.bind(done);
                self.store_r(n, Reg::Rax);
                return Some((1, false));
            }
            0xD => {
                // SHLD Rm, Rn
                self.load_r(Reg::Rax, n);
                self.load_r(Reg::Rcx, m);
                let neg_lbl = self.a.label();
                let neg_zero = self.a.label();
                let done = self.a.label();
                self.a.test32_rr(Reg::Rcx, Reg::Rcx);
                self.a.jcc(Cc::S, neg_lbl);
                self.a.shl32_cl(Reg::Rax);
                self.a.jmp(done);
                self.a.bind(neg_lbl);
                self.a.and32_ri(Reg::Rcx, 31);
                self.a.jcc(Cc::E, neg_zero);
                self.a.mov32_ri(Reg::Rdx, 32);
                self.a.sub32_rr(Reg::Rdx, Reg::Rcx);
                self.a.mov32_rr(Reg::Rcx, Reg::Rdx);
                self.a.shr32_cl(Reg::Rax);
                self.a.jmp(done);
                self.a.bind(neg_zero);
                self.a.mov32_ri(Reg::Rax, 0);
                self.a.bind(done);
                self.store_r(n, Reg::Rax);
                return Some((1, false));
            }
            0xE => {
                // LDC Rm, SR / GBR / Rn_BANK (VBR/SSR/SPC -> interpreter)
                match m {
                    0 if self.cfg.priv_mode && self.delay_exit.is_none() => {
                        // LDC Rm, SR (4 cycles): fast-path when MD/RB/FD are unchanged
                        // (covers Katana IRQ mask/unmask critical sections inline!).
                        self.load_r(Reg::Rax, n);
                        self.a.and32_ri(Reg::Rax, sr::VALID);
                        self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SR);
                        self.a.mov32_rr(Reg::Rdx, Reg::Rax);
                        self.a.xor32_rr(Reg::Rdx, Reg::Rcx);
                        self.a.test32_ri(Reg::Rdx, sr::MD | sr::RB | sr::FD);
                        let interp_lbl = self.a.label();
                        self.exit_stubs.push(ExitStub {
                            label: interp_lbl,
                            pc: fault_pc,
                            reason: exit_reason::INTERP_STEP,
                            cycles_delta: self.cycles,
                            use_eax_pc: false,
                        });
                        self.a.jcc(Cc::Ne, interp_lbl);
                        self.a.mov32_mr(Reg::Rbp, OFF_SR, Reg::Rax);

                        // Only exit to check interrupts if an IRQ is pending AND BL == 0.
                        let cont = self.a.label();
                        self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_IRQ_PENDING);
                        self.a.test32_rr(Reg::Rcx, Reg::Rcx);
                        self.a.jcc(Cc::E, cont);
                        self.a.test32_ri(Reg::Rax, sr::BL);
                        self.a.jcc(Cc::Ne, cont);
                        let irq_exit_lbl = self.a.label();
                        self.exit_stubs.push(ExitStub {
                            label: irq_exit_lbl,
                            pc: next_pc,
                            reason: exit_reason::IO_EXIT,
                            cycles_delta: self.cycles + 4,
                            use_eax_pc: false,
                        });
                        self.a.jmp(irq_exit_lbl);
                        self.a.bind(cont);
                        return Some((4, false));
                    }
                    1 => {
                        self.load_r(Reg::Rax, n);
                        self.a.mov32_mr(Reg::Rbp, OFF_GBR, Reg::Rax);
                        return Some((1, false));
                    }
                    2 if self.cfg.priv_mode => {
                        self.load_r(Reg::Rax, n);
                        self.a.mov32_mr(Reg::Rbp, OFF_VBR, Reg::Rax);
                        return Some((1, false));
                    }
                    3 if self.cfg.priv_mode => {
                        self.load_r(Reg::Rax, n);
                        self.a.mov32_mr(Reg::Rbp, OFF_SSR, Reg::Rax);
                        return Some((1, false));
                    }
                    4 if self.cfg.priv_mode => {
                        self.load_r(Reg::Rax, n);
                        self.a.mov32_mr(Reg::Rbp, OFF_SPC, Reg::Rax);
                        return Some((1, false));
                    }
                    8..=15 if self.cfg.priv_mode => {
                        self.load_r(Reg::Rax, n);
                        self.a.mov64_rm(Reg::Rcx, Reg::Rbp, OFF_R_BANK_PTR);
                        self.a.mov32_mr(Reg::Rcx, i32::from(m & 7) * 4, Reg::Rax);
                        return Some((1, false));
                    }
                    _ => return None,
                }
            }
            0x3 => {
                // STC.L SR/GBR/VBR/SSR/SPC/Rn_BANK, @-Rn
                let cyc = match m {
                    0 if self.cfg.priv_mode => {
                        self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_SR);
                        1
                    }
                    1 => {
                        self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_GBR);
                        1
                    }
                    2 if self.cfg.priv_mode => {
                        self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_VBR);
                        1
                    }
                    3 if self.cfg.priv_mode => {
                        self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_SSR);
                        1
                    }
                    4 if self.cfg.priv_mode => {
                        self.a.mov32_rm(Reg::Rdx, Reg::Rbp, OFF_SPC);
                        1
                    }
                    8..=15 if self.cfg.priv_mode => {
                        self.a.mov64_rm(Reg::Rcx, Reg::Rbp, OFF_R_BANK_PTR);
                        self.a.mov32_rm(Reg::Rdx, Reg::Rcx, i32::from(m & 7) * 4);
                        2
                    }
                    _ => return None,
                };
                self.load_r(Reg::Rsi, n);
                self.a.sub32_ri(Reg::Rsi, 4);
                self.emit_mem_write(4, fault_pc, next_pc, self.cycles + cyc, Some((n, -4)));
                return Some((cyc, false));
            }
            0x7 => {
                // LDC.L @Rm+, GBR/VBR/SSR/SPC/Rn_BANK (LDC.L @Rm+, SR stays on interpreter)
                let dst = match m {
                    1 => Some(OFF_GBR),
                    2 if self.cfg.priv_mode => Some(OFF_VBR),
                    3 if self.cfg.priv_mode => Some(OFF_SSR),
                    4 if self.cfg.priv_mode => Some(OFF_SPC),
                    8..=15 if self.cfg.priv_mode => None,
                    _ => return None,
                };
                self.load_r(Reg::Rsi, n);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::Rcx, n);
                self.a.add32_ri(Reg::Rcx, 4);
                self.store_r(n, Reg::Rcx);
                if let Some(off) = dst {
                    self.a.mov32_mr(Reg::Rbp, off, Reg::Rax);
                } else {
                    self.a.mov64_rm(Reg::Rcx, Reg::Rbp, OFF_R_BANK_PTR);
                    self.a.mov32_mr(Reg::Rcx, i32::from(m & 7) * 4, Reg::Rax);
                }
                return Some((1, false));
            }
            0xF => return None, // MAC.W -> interpreter
            _ => {}
        }

        match op & 0xFF {
            0x00 | 0x20 => {
                // SHLL / SHAL Rn
                self.load_r(Reg::Rax, n);
                self.a.shl32_ri(Reg::Rax, 1);
                self.store_r(n, Reg::Rax);
                self.set_t_cc(Cc::B);
                Some((1, false))
            }
            0x01 => {
                // SHLR Rn
                self.load_r(Reg::Rax, n);
                self.a.shr32_ri(Reg::Rax, 1);
                self.store_r(n, Reg::Rax);
                self.set_t_cc(Cc::B);
                Some((1, false))
            }
            0x21 => {
                // SHAR Rn
                self.load_r(Reg::Rax, n);
                self.a.sar32_ri(Reg::Rax, 1);
                self.store_r(n, Reg::Rax);
                self.set_t_cc(Cc::B);
                Some((1, false))
            }
            0x04 => {
                // ROTL Rn
                self.load_r(Reg::Rax, n);
                self.a.rol32_ri(Reg::Rax, 1);
                self.store_r(n, Reg::Rax);
                self.a.and32_ri(Reg::Rax, 1);
                self.set_t_reg(Reg::Rax);
                Some((1, false))
            }
            0x05 => {
                // ROTR Rn
                self.load_r(Reg::Rax, n);
                self.a.mov32_rr(Reg::Rdx, Reg::Rax);
                self.a.and32_ri(Reg::Rdx, 1);
                self.a.ror32_ri(Reg::Rax, 1);
                self.store_r(n, Reg::Rax);
                self.set_t_reg(Reg::Rdx);
                Some((1, false))
            }
            0x24 => {
                // ROTCL Rn
                self.load_r(Reg::Rax, n);
                self.a.mov32_rr(Reg::Rdx, Reg::Rax);
                self.a.shr32_ri(Reg::Rdx, 31); // new T
                self.a.shl32_ri(Reg::Rax, 1);
                self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SR);
                self.a.and32_ri(Reg::Rcx, 1);
                self.a.or32_rr(Reg::Rax, Reg::Rcx);
                self.store_r(n, Reg::Rax);
                self.set_t_reg(Reg::Rdx);
                Some((1, false))
            }
            0x25 => {
                // ROTCR Rn
                self.load_r(Reg::Rax, n);
                self.a.mov32_rr(Reg::Rdx, Reg::Rax);
                self.a.and32_ri(Reg::Rdx, 1); // new T
                self.a.shr32_ri(Reg::Rax, 1);
                self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SR);
                self.a.shl32_ri(Reg::Rcx, 31);
                self.a.or32_rr(Reg::Rax, Reg::Rcx);
                self.store_r(n, Reg::Rax);
                self.set_t_reg(Reg::Rdx);
                Some((1, false))
            }
            0x08 | 0x18 | 0x28 => {
                let shift = match op & 0xFF {
                    0x08 => 2,
                    0x18 => 8,
                    _ => 16,
                };
                self.load_r(Reg::Rax, n);
                self.a.shl32_ri(Reg::Rax, shift);
                self.store_r(n, Reg::Rax);
                Some((1, false))
            }
            0x09 | 0x19 | 0x29 => {
                let shift = match op & 0xFF {
                    0x09 => 2,
                    0x19 => 8,
                    _ => 16,
                };
                self.load_r(Reg::Rax, n);
                self.a.shr32_ri(Reg::Rax, shift);
                self.store_r(n, Reg::Rax);
                Some((1, false))
            }
            0x10 => {
                // DT Rn
                self.load_r(Reg::Rax, n);
                self.a.sub32_ri(Reg::Rax, 1);
                self.store_r(n, Reg::Rax);
                self.set_t_cc(Cc::E);
                Some((1, false))
            }
            0x11 => {
                // CMP/PZ Rn
                self.load_r(Reg::Rax, n);
                self.a.test32_rr(Reg::Rax, Reg::Rax);
                self.set_t_cc(Cc::Ge);
                Some((1, false))
            }
            0x15 => {
                // CMP/PL Rn
                self.load_r(Reg::Rax, n);
                self.a.test32_rr(Reg::Rax, Reg::Rax);
                self.set_t_cc(Cc::G);
                Some((1, false))
            }
            0x02 | 0x12 | 0x22 | 0x52 | 0x62 => {
                // STS.L MACH/MACL/PR/FPUL/FPSCR, @-Rn
                let off = match op & 0xFF {
                    0x02 => OFF_MACH,
                    0x12 => OFF_MACL,
                    0x22 => OFF_PR,
                    0x52 if !self.cfg.fd => OFF_FPUL,
                    0x62 if !self.cfg.fd => OFF_FPSCR,
                    _ => return None,
                };
                self.a.mov32_rm(Reg::Rdx, Reg::Rbp, off);
                self.load_r(Reg::Rsi, n);
                self.a.sub32_ri(Reg::Rsi, 4);
                self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, Some((n, -4)));
                Some((1, false))
            }
            0x06 | 0x16 | 0x26 | 0x56 => {
                // LDS.L @Rm+, MACH/MACL/PR/FPUL
                let off = match op & 0xFF {
                    0x06 => OFF_MACH,
                    0x16 => OFF_MACL,
                    0x26 => OFF_PR,
                    0x56 if !self.cfg.fd => OFF_FPUL,
                    _ => return None,
                };
                self.load_r(Reg::Rsi, n);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::Rcx, n);
                self.a.add32_ri(Reg::Rcx, 4);
                self.store_r(n, Reg::Rcx);
                self.a.mov32_mr(Reg::Rbp, off, Reg::Rax);
                Some((1, false))
            }
            0x66 if !self.cfg.fd => {
                // LDS.L @Rm+, FPSCR (inline FR bank swap + mode update, ends block!)
                self.load_r(Reg::Rsi, n);
                self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::Rcx, n);
                self.a.add32_ri(Reg::Rcx, 4);
                self.store_r(n, Reg::Rcx);
                self.emit_set_fpscr_eax();
                Some((1, true))
            }
            0x0A | 0x1A | 0x2A | 0x5A => {
                // LDS Rm, MACH/MACL/PR/FPUL
                let off = match op & 0xFF {
                    0x0A => OFF_MACH,
                    0x1A => OFF_MACL,
                    0x2A => OFF_PR,
                    0x5A if !self.cfg.fd => OFF_FPUL,
                    _ => return None,
                };
                self.load_r(Reg::Rax, n);
                self.a.mov32_mr(Reg::Rbp, off, Reg::Rax);
                Some((1, false))
            }
            0x6A if !self.cfg.fd => {
                // LDS Rm, FPSCR (inline FR bank swap + mode update, ends block!)
                self.load_r(Reg::Rax, n);
                self.emit_set_fpscr_eax();
                Some((1, true))
            }
            0x1B if !self.cfg.mmu_at => {
                // TAS.B @Rn: read byte, set T = (byte == 0), write (byte | 0x80).
                // With MMU disabled, byte writes cannot fault, so setting T before the
                // write ensures T is committed even if the store exits via SMC/IO_EXIT.
                self.load_r(Reg::Rsi, n);
                self.emit_mem_read(1, fault_pc, next_pc, self.cycles + 4);
                self.a.mov32_rr(Reg::Rdx, Reg::Rax);
                self.a.or32_ri(Reg::Rdx, 0x80);
                self.a.test32_ri(Reg::Rax, 0xFF);
                self.set_t_cc(Cc::E);
                self.load_r(Reg::Rsi, n);
                self.emit_mem_write(1, fault_pc, next_pc, self.cycles + 4, None);
                Some((4, false))
            }
            _ => None,
        }
    }

    /// Lowers `0xFxxx` SH-4 FPU instructions using inline SSE2.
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
            return None; // FPU disabled exception -> interpreter
        }
        let pr = self.cfg.pr;
        let sz = self.cfg.sz;

        match op & 15 {
            0x0..=0x3 => {
                let kind = op & 15;
                if !pr {
                    // Single-precision FADD/FSUB/FMUL/FDIV
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                    self.emit_flush_f32(Reg::Rax);
                    self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(m));
                    self.emit_flush_f32(Reg::Rax);
                    self.a.movd_xr(Xmm::Xmm1, Reg::Rax);
                    match kind {
                        0 => self.a.addss(Xmm::Xmm0, Xmm::Xmm1),
                        1 => self.a.subss(Xmm::Xmm0, Xmm::Xmm1),
                        2 => self.a.mulss(Xmm::Xmm0, Xmm::Xmm1),
                        _ => self.a.divss(Xmm::Xmm0, Xmm::Xmm1),
                    }
                    self.a.movd_rx(Reg::Rax, Xmm::Xmm0);
                    self.emit_finish_f32(Reg::Rax);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                    Some((if kind == 3 { 10 } else { 1 }, false))
                } else {
                    // Double-precision FADD/FSUB/FMUL/FDIV
                    self.load_dr_bits(Reg::Rax, n);
                    self.emit_flush_f64(Reg::Rax);
                    self.a.movq_xr(Xmm::Xmm0, Reg::Rax);
                    self.load_dr_bits(Reg::Rax, m);
                    self.emit_flush_f64(Reg::Rax);
                    self.a.movq_xr(Xmm::Xmm1, Reg::Rax);
                    match kind {
                        0 => self.a.addsd(Xmm::Xmm0, Xmm::Xmm1),
                        1 => self.a.subsd(Xmm::Xmm0, Xmm::Xmm1),
                        2 => self.a.mulsd(Xmm::Xmm0, Xmm::Xmm1),
                        _ => self.a.divsd(Xmm::Xmm0, Xmm::Xmm1),
                    }
                    self.a.movq_rx(Reg::Rax, Xmm::Xmm0);
                    self.emit_finish_f64(Reg::Rax);
                    self.store_dr_bits(n, Reg::Rax);
                    Some((if kind == 3 { 23 } else { 1 }, false))
                }
            }
            0x4 | 0x5 => {
                // FCMP/EQ (4) or FCMP/GT (5)
                let is_gt = (op & 15) == 5;
                if !pr {
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                    self.emit_flush_f32(Reg::Rax);
                    self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(m));
                    self.emit_flush_f32(Reg::Rax);
                    self.a.movd_xr(Xmm::Xmm1, Reg::Rax);
                    self.a.ucomiss(Xmm::Xmm0, Xmm::Xmm1);
                } else {
                    self.load_dr_bits(Reg::Rax, n);
                    self.emit_flush_f64(Reg::Rax);
                    self.a.movq_xr(Xmm::Xmm0, Reg::Rax);
                    self.load_dr_bits(Reg::Rax, m);
                    self.emit_flush_f64(Reg::Rax);
                    self.a.movq_xr(Xmm::Xmm1, Reg::Rax);
                    self.a.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                }
                if is_gt {
                    // a > b (unordered sets CF=1, PF=1, ZF=1 -> Cc::A requires CF=0 && ZF=0!)
                    self.set_t_cc(Cc::A);
                } else {
                    // a == b (ordered && ZF=1 -> !PF && ZF)
                    self.a.setcc(Cc::E, Reg::Rax);
                    self.a.setcc(Cc::Np, Reg::Rdx);
                    self.a.and32_rr(Reg::Rax, Reg::Rdx);
                    self.a.movzx8_rr(Reg::Rax, Reg::Rax);
                    self.set_t_reg(Reg::Rax);
                }
                Some((1, false))
            }
            0x6 => {
                // FMOV @(R0, Rm), FRn / DRn / XDn
                self.load_r(Reg::Rsi, m);
                self.load_r(Reg::Rax, 0);
                self.a.add32_rr(Reg::Rsi, Reg::Rax);
                if !sz {
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                } else {
                    self.emit_mem_read(8, fault_pc, next_pc, self.cycles + 1);
                    self.store_pair_mem(n, Reg::Rax);
                }
                Some((1, false))
            }
            0x7 => {
                // FMOV FRm / DRm / XDm, @(R0, Rn)
                self.load_r(Reg::Rsi, n);
                self.load_r(Reg::Rax, 0);
                self.a.add32_rr(Reg::Rsi, Reg::Rax);
                if !sz {
                    self.a.mov32_rm(Reg::Rdx, Reg::Rbx, Self::fr_off(m));
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                } else {
                    self.load_pair_mem(Reg::Rdx, m);
                    self.emit_mem_write(8, fault_pc, next_pc, self.cycles + 1, None);
                }
                Some((1, false))
            }
            0x8 => {
                // FMOV @Rm, FRn / DRn / XDn
                self.load_r(Reg::Rsi, m);
                if !sz {
                    self.emit_mem_read(4, fault_pc, next_pc, self.cycles + 1);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                } else {
                    self.emit_mem_read(8, fault_pc, next_pc, self.cycles + 1);
                    self.store_pair_mem(n, Reg::Rax);
                }
                Some((1, false))
            }
            0x9 => {
                // FMOV @Rm+, FRn / DRn / XDn
                self.load_r(Reg::Rsi, m);
                let step = if sz { 8 } else { 4 };
                self.emit_mem_read(step, fault_pc, next_pc, self.cycles + 1);
                self.load_r(Reg::Rcx, m);
                self.a.add32_ri(Reg::Rcx, step as i32);
                self.store_r(m, Reg::Rcx);
                if !sz {
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                } else {
                    self.store_pair_mem(n, Reg::Rax);
                }
                Some((1, false))
            }
            0xA => {
                // FMOV FRm / DRm / XDm, @Rn
                self.load_r(Reg::Rsi, n);
                if !sz {
                    self.a.mov32_rm(Reg::Rdx, Reg::Rbx, Self::fr_off(m));
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, None);
                } else {
                    self.load_pair_mem(Reg::Rdx, m);
                    self.emit_mem_write(8, fault_pc, next_pc, self.cycles + 1, None);
                }
                Some((1, false))
            }
            0xB => {
                // FMOV FRm / DRm / XDm, @-Rn
                let step = if sz { 8 } else { 4 };
                self.load_r(Reg::Rsi, n);
                self.a.sub32_ri(Reg::Rsi, step);
                if !sz {
                    self.a.mov32_rm(Reg::Rdx, Reg::Rbx, Self::fr_off(m));
                    self.emit_mem_write(4, fault_pc, next_pc, self.cycles + 1, Some((n, -4)));
                } else {
                    self.load_pair_mem(Reg::Rdx, m);
                    self.emit_mem_write(8, fault_pc, next_pc, self.cycles + 1, Some((n, -8)));
                }
                Some((1, false))
            }
            0xC => {
                // FMOV reg, reg
                if !sz {
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(m));
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                } else {
                    self.load_pair_mem(Reg::Rax, m);
                    self.store_pair_mem(n, Reg::Rax);
                }
                Some((1, false))
            }
            0xD => match m {
                0x0 => {
                    // FSTS FPUL, FRn
                    self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPUL);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                    Some((1, false))
                }
                0x1 => {
                    // FLDS FRn, FPUL
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                    self.a.mov32_mr(Reg::Rbp, OFF_FPUL, Reg::Rax);
                    Some((1, false))
                }
                0x2 => {
                    // FLOAT FPUL, FRn / DRn
                    self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPUL);
                    if !pr {
                        self.a.cvtsi2ss(Xmm::Xmm0, Reg::Rax);
                        self.a.movss_mx(Reg::Rbx, Self::fr_off(n), Xmm::Xmm0);
                    } else {
                        self.a.cvtsi2sd(Xmm::Xmm0, Reg::Rax);
                        self.a.movq_rx(Reg::Rax, Xmm::Xmm0);
                        self.store_dr_bits(n, Reg::Rax);
                    }
                    Some((1, false))
                }
                0x3 => {
                    // FTRC FRn/DRn, FPUL (exact SH-4 NaN/overflow saturation)
                    if !pr {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                        self.emit_flush_f32(Reg::Rax);
                        self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                        // Check NaN or >= 2^31 (0x4F00_0000) or <= -2^31 (0xCF00_0000)
                        let sat_neg = self.a.label();
                        let sat_pos = self.a.label();
                        let done = self.a.label();
                        self.a.ucomiss(Xmm::Xmm0, Xmm::Xmm0);
                        self.a.jcc(Cc::P, sat_neg); // NaN -> 0x8000_0000
                        self.a.mov32_ri(Reg::Rcx, 0x4F00_0000); // 2^31 f32
                        self.a.movd_xr(Xmm::Xmm1, Reg::Rcx);
                        self.a.ucomiss(Xmm::Xmm0, Xmm::Xmm1);
                        self.a.jcc(Cc::Ae, sat_pos);
                        self.a.mov32_ri(Reg::Rcx, 0xCF00_0000); // -2^31 f32
                        self.a.movd_xr(Xmm::Xmm1, Reg::Rcx);
                        self.a.ucomiss(Xmm::Xmm0, Xmm::Xmm1);
                        self.a.jcc(Cc::Be, sat_neg);
                        self.a.cvttss2si(Reg::Rax, Xmm::Xmm0);
                        self.a.jmp(done);
                        self.a.bind(sat_pos);
                        self.a.mov32_ri(Reg::Rax, 0x7FFF_FFFF);
                        self.a.jmp(done);
                        self.a.bind(sat_neg);
                        self.a.mov32_ri(Reg::Rax, 0x8000_0000);
                        self.a.bind(done);
                        self.a.mov32_mr(Reg::Rbp, OFF_FPUL, Reg::Rax);
                    } else {
                        self.load_dr_bits(Reg::Rax, n);
                        self.emit_flush_f64(Reg::Rax);
                        self.a.movq_xr(Xmm::Xmm0, Reg::Rax);
                        let sat_neg = self.a.label();
                        let sat_pos = self.a.label();
                        let done = self.a.label();
                        self.a.ucomisd(Xmm::Xmm0, Xmm::Xmm0);
                        self.a.jcc(Cc::P, sat_neg);
                        self.a.mov64_ri(Reg::Rcx, 2_147_483_648.0f64.to_bits());
                        self.a.movq_xr(Xmm::Xmm1, Reg::Rcx);
                        self.a.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                        self.a.jcc(Cc::Ae, sat_pos);
                        self.a.mov64_ri(Reg::Rcx, (-2_147_483_648.0f64).to_bits());
                        self.a.movq_xr(Xmm::Xmm1, Reg::Rcx);
                        self.a.ucomisd(Xmm::Xmm0, Xmm::Xmm1);
                        self.a.jcc(Cc::Be, sat_neg);
                        self.a.cvttsd2si(Reg::Rax, Xmm::Xmm0);
                        self.a.jmp(done);
                        self.a.bind(sat_pos);
                        self.a.mov32_ri(Reg::Rax, 0x7FFF_FFFF);
                        self.a.jmp(done);
                        self.a.bind(sat_neg);
                        self.a.mov32_ri(Reg::Rax, 0x8000_0000);
                        self.a.bind(done);
                        self.a.mov32_mr(Reg::Rbp, OFF_FPUL, Reg::Rax);
                    }
                    Some((1, false))
                }
                0x4 => {
                    // FNEG FRn / DRn
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                    self.a.xor32_ri(Reg::Rax, 0x8000_0000);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                    Some((1, false))
                }
                0x5 => {
                    // FABS FRn / DRn
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                    self.a.and32_ri(Reg::Rax, 0x7FFF_FFFF);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                    Some((1, false))
                }
                0x6 => {
                    // FSQRT FRn / DRn
                    if !pr {
                        self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                        self.emit_flush_f32(Reg::Rax);
                        self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                        self.a.sqrtss(Xmm::Xmm0, Xmm::Xmm0);
                        self.a.movd_rx(Reg::Rax, Xmm::Xmm0);
                        self.emit_finish_f32(Reg::Rax);
                        self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                        Some((9, false))
                    } else {
                        self.load_dr_bits(Reg::Rax, n);
                        self.emit_flush_f64(Reg::Rax);
                        self.a.movq_xr(Xmm::Xmm0, Reg::Rax);
                        self.a.sqrtsd(Xmm::Xmm0, Xmm::Xmm0);
                        self.a.movq_rx(Reg::Rax, Xmm::Xmm0);
                        self.emit_finish_f64(Reg::Rax);
                        self.store_dr_bits(n, Reg::Rax);
                        Some((22, false))
                    }
                }
                0x7 if !pr => {
                    // FSRRA FRn: (1.0f64 / f64::from(a).sqrt()) as f32
                    self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                    self.emit_flush_f32(Reg::Rax);
                    self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                    self.a.cvtss2sd(Xmm::Xmm0, Xmm::Xmm0);
                    self.a.sqrtsd(Xmm::Xmm0, Xmm::Xmm0);
                    self.a.mov64_ri(Reg::Rcx, 1.0f64.to_bits());
                    self.a.movq_xr(Xmm::Xmm1, Reg::Rcx);
                    self.a.divsd(Xmm::Xmm1, Xmm::Xmm0);
                    self.a.cvtsd2ss(Xmm::Xmm1, Xmm::Xmm1);
                    self.a.movd_rx(Reg::Rax, Xmm::Xmm1);
                    self.emit_finish_f32(Reg::Rax);
                    self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                    Some((3, false))
                }
                0x8 if !pr => {
                    self.a.mov32_mi(Reg::Rbx, Self::fr_off(n), 0x0000_0000);
                    Some((1, false))
                }
                0x9 if !pr => {
                    self.a.mov32_mi(Reg::Rbx, Self::fr_off(n), 0x3F80_0000);
                    Some((1, false))
                }
                0xA if pr => {
                    // FCNVSD FPUL, DRn
                    self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPUL);
                    self.emit_flush_f32(Reg::Rax);
                    self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                    self.a.cvtss2sd(Xmm::Xmm0, Xmm::Xmm0);
                    self.a.movq_rx(Reg::Rax, Xmm::Xmm0);
                    self.emit_finish_f64(Reg::Rax);
                    self.store_dr_bits(n, Reg::Rax);
                    Some((1, false))
                }
                0xB if pr => {
                    // FCNVDS DRn, FPUL
                    self.load_dr_bits(Reg::Rax, n);
                    self.emit_flush_f64(Reg::Rax);
                    self.a.movq_xr(Xmm::Xmm0, Reg::Rax);
                    self.a.cvtsd2ss(Xmm::Xmm0, Xmm::Xmm0);
                    self.a.movd_rx(Reg::Rax, Xmm::Xmm0);
                    self.emit_finish_f32(Reg::Rax);
                    self.a.mov32_mr(Reg::Rbp, OFF_FPUL, Reg::Rax);
                    Some((1, false))
                }
                0xE if !pr => {
                    // FIPR FVm, FVn (SSE2 f64x2 accumulation: bit-identical to forge-sh4::fpu::fipr)
                    let vn_base = ((n >> 2) & 3) * 4;
                    let vm_base = (n & 3) * 4;
                    self.emit_fipr(vn_base, vm_base);
                    Some((4, false))
                }
                0xF => match n {
                    0x3 => {
                        // FSCHG: toggles FPSCR.SZ + OFF_MODE bit 1 and dispatches to new mode!
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPSCR);
                        self.a.xor32_ri(Reg::Rax, fpscr::SZ);
                        self.a.mov32_mr(Reg::Rbp, OFF_FPSCR, Reg::Rax);
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_MODE);
                        self.a.xor32_ri(Reg::Rax, 2);
                        self.a.mov32_mr(Reg::Rbp, OFF_MODE, Reg::Rax);
                        Some((1, true))
                    }
                    0xB => {
                        // FRCHG: swaps FR[0..16] <-> XF[0..16] in 16 SSE2 instructions!
                        // Does NOT alter mode bits (PR/SZ/DN/FD/MD), so stays in block!
                        self.emit_swap_fp_banks();
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPSCR);
                        self.a.xor32_ri(Reg::Rax, fpscr::FR);
                        self.a.mov32_mr(Reg::Rbp, OFF_FPSCR, Reg::Rax);
                        Some((1, false))
                    }
                    _ if (n & 1) == 0 && !pr => {
                        // FSCA FPUL, DRn: 4-instruction table lookup!
                        let idx = n & 14;
                        self.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_FPUL);
                        self.a.movzx16_rr(Reg::Rax, Reg::Rax);
                        self.a.mov64_rm(Reg::Rcx, Reg::Rbp, OFF_FSCA_TABLE_PTR);
                        self.a.mov64_rm_sib(Reg::Rax, Reg::Rcx, Reg::Rax, 8, 0);
                        self.a.mov64_mr(Reg::Rbx, Self::fr_off(idx), Reg::Rax);
                        Some((4, false))
                    }
                    _ if (n & 3) == 1 && !pr => {
                        // FTRV XMTRX, FVn (4-wide SSE2 f64x2!)
                        let vn_base = ((n >> 2) & 3) * 4;
                        self.emit_ftrv(vn_base);
                        Some((4, false))
                    }
                    _ => None,
                },
                _ => None,
            },
            0xE if !pr => {
                // FMAC FR0, FRm, FRn
                self.a.mov32_rm(Reg::Rax, Reg::Rbx, 0);
                self.emit_flush_f32(Reg::Rax);
                self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(m));
                self.emit_flush_f32(Reg::Rax);
                self.a.movd_xr(Xmm::Xmm1, Reg::Rax);
                self.a.mulss(Xmm::Xmm0, Xmm::Xmm1);
                self.a.movd_rx(Reg::Rax, Xmm::Xmm0);
                self.emit_flush_f32(Reg::Rax);
                self.a.movd_xr(Xmm::Xmm0, Reg::Rax);
                self.a.mov32_rm(Reg::Rax, Reg::Rbx, Self::fr_off(n));
                self.emit_flush_f32(Reg::Rax);
                self.a.movd_xr(Xmm::Xmm1, Reg::Rax);
                self.a.addss(Xmm::Xmm0, Xmm::Xmm1);
                self.a.movd_rx(Reg::Rax, Xmm::Xmm0);
                self.emit_finish_f32(Reg::Rax);
                self.a.mov32_mr(Reg::Rbx, Self::fr_off(n), Reg::Rax);
                Some((1, false))
            }
            _ => None,
        }
    }

    /// Swaps `FR[0..16]` and `XF[0..16]` in place using 4 packed 128-bit SSE2 pairs.
    /// Clobbers `r8`, `xmm0`, `xmm1`.
    fn emit_swap_fp_banks(&mut self) {
        self.a.mov64_rm(Reg::R8, Reg::Rbp, OFF_XF_PTR);
        for off in [0i32, 16, 32, 48] {
            self.a.movups_xm(Xmm::Xmm0, Reg::Rbx, off);
            self.a.movups_xm(Xmm::Xmm1, Reg::R8, off);
            self.a.movups_mx(Reg::Rbx, off, Xmm::Xmm1);
            self.a.movups_mx(Reg::R8, off, Xmm::Xmm0);
        }
    }

    /// Writes masked `eax` into `FPSCR`, swapping `FR`/`XF` if `FPSCR.FR` flips,
    /// and updates `OFF_MODE` bits `[2:0]` (`PR | SZ<<1 | DN<<2`) inline so
    /// `dispatch_stub` jumps straight into the new mode's compiled block.
    fn emit_set_fpscr_eax(&mut self) {
        self.a.and32_ri(Reg::Rax, fpscr::VALID);
        self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_FPSCR);
        self.a.xor32_rr(Reg::Rcx, Reg::Rax);
        let skip_swap = self.a.label();
        self.a.test32_ri(Reg::Rcx, fpscr::FR);
        self.a.jcc(Cc::E, skip_swap);
        self.emit_swap_fp_banks();
        self.a.bind(skip_swap);
        self.a.mov32_mr(Reg::Rbp, OFF_FPSCR, Reg::Rax);

        // Sync OFF_MODE bits 0=PR (bit 19), 1=SZ (bit 20), 2=DN (bit 18).
        self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_MODE);
        self.a.and32_ri(Reg::Rcx, !0x7);
        self.a.mov32_rr(Reg::Rdx, Reg::Rax);
        self.a.shr32_ri(Reg::Rdx, 19);
        self.a.and32_ri(Reg::Rdx, 1);
        self.a.or32_rr(Reg::Rcx, Reg::Rdx);
        self.a.mov32_rr(Reg::Rdx, Reg::Rax);
        self.a.shr32_ri(Reg::Rdx, 19);
        self.a.and32_ri(Reg::Rdx, 2);
        self.a.or32_rr(Reg::Rcx, Reg::Rdx);
        self.a.mov32_rr(Reg::Rdx, Reg::Rax);
        self.a.shr32_ri(Reg::Rdx, 16);
        self.a.and32_ri(Reg::Rdx, 4);
        self.a.or32_rr(Reg::Rcx, Reg::Rdx);
        self.a.mov32_mr(Reg::Rbp, OFF_MODE, Reg::Rcx);
    }

    /// Loads 64-bit `FMOV` (`SZ=1`) memory-order pair (`FR/XF[even]` low, `FR/XF[even+1]` high).
    fn load_pair_mem(&mut self, dst: Reg, reg: u8) {
        let off = i32::from(reg & 14) * 4;
        if (reg & 1) == 0 {
            self.a.mov64_rm(dst, Reg::Rbx, off);
        } else {
            self.a.mov64_rm(Reg::R8, Reg::Rbp, OFF_XF_PTR);
            self.a.mov64_rm(dst, Reg::R8, off);
        }
    }

    /// Stores 64-bit `FMOV` (`SZ=1`) memory-order pair (`FR/XF[even]` low, `FR/XF[even+1]` high).
    fn store_pair_mem(&mut self, reg: u8, src: Reg) {
        let off = i32::from(reg & 14) * 4;
        if (reg & 1) == 0 {
            self.a.mov64_mr(Reg::Rbx, off, src);
        } else {
            self.a.mov64_rm(Reg::R8, Reg::Rbp, OFF_XF_PTR);
            self.a.mov64_mr(Reg::R8, off, src);
        }
    }

    /// Flushes subnormals in all 4 `f32` lanes of `reg` to signed zero when
    /// `FPSCR.DN == 1`. Expects `exp_mask = [0x7F80_0000; 4]`,
    /// `sign_mask = [0x8000_0000; 4]`, and `zero = [0; 4]`; clobbers `scratch`.
    fn emit_flush_f32x4(
        &mut self,
        reg: Xmm,
        scratch: Xmm,
        exp_mask: Xmm,
        sign_mask: Xmm,
        zero: Xmm,
    ) {
        self.a.movaps(scratch, reg);
        self.a.pand(scratch, exp_mask);
        self.a.pcmpeqd(scratch, zero);
        self.a.pandn(scratch, reg);
        self.a.pand(reg, sign_mask);
        self.a.por(reg, scratch);
    }

    /// Emits `FIPR FVm, FVn` using packed SSE2 loads/flushes and exact sequential
    /// `f64` accumulation matching `forge-sh4::fpu::fipr` bit-for-bit.
    fn emit_fipr(&mut self, vn_base: u8, vm_base: u8) {
        self.a.movups_xm(Xmm::Xmm2, Reg::Rbx, Self::fr_off(vn_base));
        if vn_base == vm_base {
            if self.cfg.dn {
                self.a.movups_xm(Xmm::Xmm5, Reg::Rbp, OFF_XMM_EXP_MASK);
                self.a.movups_xm(Xmm::Xmm6, Reg::Rbp, OFF_XMM_SIGN_MASK);
                self.a.pxor(Xmm::Xmm7, Xmm::Xmm7);
                self.emit_flush_f32x4(Xmm::Xmm2, Xmm::Xmm0, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7);
            }
            self.a.movaps(Xmm::Xmm3, Xmm::Xmm2);
        } else {
            self.a.movups_xm(Xmm::Xmm3, Reg::Rbx, Self::fr_off(vm_base));
            if self.cfg.dn {
                self.a.movups_xm(Xmm::Xmm5, Reg::Rbp, OFF_XMM_EXP_MASK);
                self.a.movups_xm(Xmm::Xmm6, Reg::Rbp, OFF_XMM_SIGN_MASK);
                self.a.pxor(Xmm::Xmm7, Xmm::Xmm7);
                self.emit_flush_f32x4(Xmm::Xmm2, Xmm::Xmm0, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7);
                self.emit_flush_f32x4(Xmm::Xmm3, Xmm::Xmm0, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7);
            }
        }

        // p01 = [a0*b0, a1*b1] in xmm4; p23 = [a2*b2, a3*b3] in xmm2
        self.a.cvtps2pd(Xmm::Xmm4, Xmm::Xmm2);
        self.a.cvtps2pd(Xmm::Xmm1, Xmm::Xmm3);
        self.a.mulpd(Xmm::Xmm4, Xmm::Xmm1);

        self.a.movhlps(Xmm::Xmm2, Xmm::Xmm2);
        self.a.movhlps(Xmm::Xmm3, Xmm::Xmm3);
        self.a.cvtps2pd(Xmm::Xmm2, Xmm::Xmm2);
        self.a.cvtps2pd(Xmm::Xmm3, Xmm::Xmm3);
        self.a.mulpd(Xmm::Xmm2, Xmm::Xmm3);

        // Exact sequential sum: (((0.0 + p0) + p1) + p2) + p3
        self.a.pxor(Xmm::Xmm0, Xmm::Xmm0);
        self.a.addsd(Xmm::Xmm0, Xmm::Xmm4); // 0 + p0
        self.a.unpckhpd(Xmm::Xmm4, Xmm::Xmm4);
        self.a.addsd(Xmm::Xmm0, Xmm::Xmm4); // + p1
        self.a.addsd(Xmm::Xmm0, Xmm::Xmm2); // + p2
        self.a.unpckhpd(Xmm::Xmm2, Xmm::Xmm2);
        self.a.addsd(Xmm::Xmm0, Xmm::Xmm2); // + p3

        self.a.cvtsd2ss(Xmm::Xmm0, Xmm::Xmm0);
        self.a.movd_rx(Reg::Rax, Xmm::Xmm0);
        self.emit_finish_f32(Reg::Rax);
        self.a.mov32_mr(Reg::Rbx, Self::fr_off(vn_base + 3), Reg::Rax);
    }

    /// Emits 4-wide SSE2 `f64x2` `FTRV XMTRX, FVn` matching `forge-sh4::fpu::ftrv`
    /// bit-for-bit (`(((0 + m0*v0) + m1*v1) + m2*v2) + m3*v3` for rows `0..4`),
    /// using packed 4-lane SSE2 subnormal flush and NaN canonicalization.
    fn emit_ftrv(&mut self, vn_base: u8) {
        self.a.movups_xm(Xmm::Xmm4, Reg::Rbx, Self::fr_off(vn_base));
        if self.cfg.dn {
            self.a.movups_xm(Xmm::Xmm5, Reg::Rbp, OFF_XMM_EXP_MASK);
            self.a.movups_xm(Xmm::Xmm6, Reg::Rbp, OFF_XMM_SIGN_MASK);
            self.a.pxor(Xmm::Xmm7, Xmm::Xmm7);
            self.emit_flush_f32x4(Xmm::Xmm4, Xmm::Xmm2, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7);
        }

        self.a.mov64_rm(Reg::R10, Reg::Rbp, OFF_XF_PTR);
        self.a.pxor(Xmm::Xmm0, Xmm::Xmm0);
        self.a.pxor(Xmm::Xmm1, Xmm::Xmm1);

        for col in 0..4usize {
            let col_off = (col as i32) * 16;
            self.a.movups_xm(Xmm::Xmm3, Reg::R10, col_off);
            if self.cfg.dn {
                self.a.pxor(Xmm::Xmm7, Xmm::Xmm7);
                self.emit_flush_f32x4(Xmm::Xmm3, Xmm::Xmm2, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7);
            }

            let lane = col as u8;
            let shuf = lane | (lane << 2) | (lane << 4) | (lane << 6);
            self.a.pshufd(Xmm::Xmm2, Xmm::Xmm4, shuf);
            self.a.cvtps2pd(Xmm::Xmm2, Xmm::Xmm2);

            // Rows (0, 1): xmm0 += [m0, m1] * [v_col, v_col]
            self.a.cvtps2pd(Xmm::Xmm7, Xmm::Xmm3);
            self.a.mulpd(Xmm::Xmm7, Xmm::Xmm2);
            self.a.addpd(Xmm::Xmm0, Xmm::Xmm7);

            // Rows (2, 3): xmm1 += [m2, m3] * [v_col, v_col]
            self.a.movhlps(Xmm::Xmm3, Xmm::Xmm3);
            self.a.cvtps2pd(Xmm::Xmm3, Xmm::Xmm3);
            self.a.mulpd(Xmm::Xmm3, Xmm::Xmm2);
            self.a.addpd(Xmm::Xmm1, Xmm::Xmm3);
        }

        // Convert [r0, r1] + [r2, r3] to packed f32x4 in xmm0.
        self.a.cvtpd2ps(Xmm::Xmm0, Xmm::Xmm0);
        self.a.cvtpd2ps(Xmm::Xmm1, Xmm::Xmm1);
        self.a.movlhps(Xmm::Xmm0, Xmm::Xmm1);

        // Packed 4-wide NaN canonicalization (abs > 0x7F80_0000 -> QNAN_F32).
        let exp_reg = if self.cfg.dn {
            Xmm::Xmm5
        } else {
            self.a.movups_xm(Xmm::Xmm5, Reg::Rbp, OFF_XMM_EXP_MASK);
            Xmm::Xmm5
        };
        self.a.movups_xm(Xmm::Xmm2, Reg::Rbp, OFF_XMM_ABS_MASK);
        self.a.movups_xm(Xmm::Xmm4, Reg::Rbp, OFF_XMM_QNAN_F32);
        self.a.movaps(Xmm::Xmm7, Xmm::Xmm0);
        self.a.pand(Xmm::Xmm7, Xmm::Xmm2);
        self.a.pcmpgtd(Xmm::Xmm7, exp_reg); // 0xFFFF_FFFF on NaN lanes
        self.a.movaps(Xmm::Xmm1, Xmm::Xmm7);
        self.a.pand(Xmm::Xmm1, Xmm::Xmm4);
        self.a.pandn(Xmm::Xmm7, Xmm::Xmm0);
        self.a.movaps(Xmm::Xmm0, Xmm::Xmm1);
        self.a.por(Xmm::Xmm0, Xmm::Xmm7);

        // Packed 4-wide subnormal flush if DN == 1.
        if self.cfg.dn {
            self.a.pxor(Xmm::Xmm7, Xmm::Xmm7);
            self.emit_flush_f32x4(Xmm::Xmm0, Xmm::Xmm2, Xmm::Xmm5, Xmm::Xmm6, Xmm::Xmm7);
        }

        self.a.movups_mx(Reg::Rbx, Self::fr_off(vn_base), Xmm::Xmm0);
    }

    /// Appends all out-of-line stubs and returns the finalized [`CompiledBlock`].
    fn finish(mut self) -> CompiledBlock {
        // 1. Static direct-branch stubs (with patchable 5-byte `jmp rel32`).
        for st in core::mem::take(&mut self.static_exits) {
            self.a.bind(st.label);
            if st.cycles_delta > 0 {
                self.a.add64_ri(Reg::R14, st.cycles_delta as i32);
            }
            let limit_lbl = self.a.label();
            let fallback_lbl = self.a.label();
            self.a.cmp64_rr(Reg::R14, Reg::R15);
            self.a.jcc(Cc::Ae, limit_lbl);
            let patch_off = self.a.jmp_patchable(fallback_lbl);
            let fallback_off = self.a.len();
            self.a.bind(fallback_lbl);
            self.a.mov32_mi(Reg::Rbp, OFF_PC, st.target_pc);
            self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::UNCOMPILED);
            self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
            self.a.bind(limit_lbl);
            self.a.mov32_mi(Reg::Rbp, OFF_PC, st.target_pc);
            self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::LIMIT);
            self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
            self.patches.push(JmpPatch { patch_off, fallback_off, target_pc: st.target_pc });
        }

        // 2. Plain exit stubs (self-loop limit exits).
        for ex in core::mem::take(&mut self.exit_stubs) {
            self.a.bind(ex.label);
            if ex.cycles_delta > 0 {
                self.a.add64_ri(Reg::R14, ex.cycles_delta as i32);
            }
            if ex.use_eax_pc {
                self.a.mov32_mr(Reg::Rbp, OFF_PC, Reg::Rax);
            } else {
                self.a.mov32_mi(Reg::Rbp, OFF_PC, ex.pc);
            }
            self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, ex.reason);
            self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
        }

        // 3. SMC hit stubs (`rcx` holds RAM offset written).
        // Performs an exact inline Level-2 halfword-bitmap check first so data
        // writes sharing a 4 KiB page with code resume natively with ZERO Rust exit!
        for smc in core::mem::take(&mut self.smc_stubs) {
            self.a.bind(smc.label);
            let real_smc = self.a.label();
            self.a.mov32_rr(Reg::R10, Reg::Rcx); // preserve ram_off
            self.a.mov32_rr(Reg::R8, Reg::Rcx);
            self.a.shr32_ri(Reg::R8, 7); // word_idx = (ram_off >> 1) >> 6
            self.a.mov64_rm(Reg::R9, Reg::Rbp, OFF_HALFWORD_BITMAP_PTR);
            self.a.mov64_rm_sib(Reg::Rax, Reg::R9, Reg::R8, 8, 0);
            self.a.shr32_ri(Reg::Rcx, 1);
            self.a.and32_ri(Reg::Rcx, 63); // cl = bit_idx
            match smc.size {
                1 | 2 => {
                    self.a.shr64_cl(Reg::Rax);
                    self.a.test32_ri(Reg::Rax, 1);
                    self.a.jcc(Cc::E, smc.resume);
                }
                4 => {
                    // 4-byte aligned: bit_idx is even (0..=62), never crosses u64 word.
                    self.a.shr64_cl(Reg::Rax);
                    self.a.test32_ri(Reg::Rax, 3);
                    self.a.jcc(Cc::E, smc.resume);
                }
                _ => {
                    // 8-byte store (4-byte aligned): crosses u64 word only when bit_idx == 62.
                    self.a.cmp32_ri(Reg::Rcx, 62);
                    self.a.jcc(Cc::E, real_smc);
                    self.a.shr64_cl(Reg::Rax);
                    self.a.test32_ri(Reg::Rax, 0xF);
                    self.a.jcc(Cc::E, smc.resume);
                }
            }
            self.a.bind(real_smc);
            self.a.mov32_mr(Reg::Rbp, OFF_SMC_OFF, Reg::R10);
            self.a.mov32_mi(Reg::Rbp, OFF_SMC_SIZE, smc.size);
            self.emit_delay_exit_body(smc.exit, exit_reason::SMC, None);
        }

        // 4. Out-of-line slow-path I/O and PREF stubs (`extern "sysv64"`).
        for io in core::mem::take(&mut self.io_stubs) {
            self.a.bind(io.label);
            // Sync live cycles before helper call.
            self.a.mov64_rr(Reg::R8, Reg::R14);
            if io.cycles_before > 0 {
                self.a.add64_ri(Reg::R8, io.cycles_before as i32);
            }
            self.a.mov64_mr(Reg::Rbp, OFF_CYCLES, Reg::R8);

            if io.is_pref {
                // pref_fn(ctx: rdi, addr: esi, fault_pc: edx) -> eax (0=ok, 1=exit_after, 2=fault)
                self.a.mov64_rr(Reg::Rdi, Reg::Rbp);
                self.a.mov32_ri(Reg::Rdx, io.fault_pc);
                self.a.call_m(Reg::Rbp, OFF_PREF_FN);
            } else if io.is_write {
                // Save esi across call if post_update_reg needs it!
                if io.post_update_reg.is_some() {
                    self.a.mov32_mr(Reg::Rbp, OFF_SAVED_VA, Reg::Rsi);
                }
                // write*_fn(ctx: rdi, va: esi, val: rdx, fault_pc: ecx) -> eax
                self.a.mov64_rr(Reg::Rdi, Reg::Rbp);
                self.a.mov32_ri(Reg::Rcx, io.fault_pc);
                let fn_off = match io.size {
                    1 => OFF_WRITE8_FN,
                    2 => OFF_WRITE16_FN,
                    4 => OFF_WRITE32_FN,
                    _ => OFF_WRITE64_FN,
                };
                self.a.call_m(Reg::Rbp, fn_off);
                if let Some((reg, _)) = io.post_update_reg {
                    let skip_upd = self.a.label();
                    self.a.cmp32_ri(Reg::Rax, 2); // fault -> do not update Rn
                    self.a.jcc(Cc::E, skip_upd);
                    self.a.mov32_rm(Reg::Rcx, Reg::Rbp, OFF_SAVED_VA);
                    self.store_r(reg, Reg::Rcx);
                    self.a.bind(skip_upd);
                }
            } else {
                // read*_fn(ctx: rdi, va: esi, fault_pc: edx) -> rax (lo32=val, hi32=status)
                self.a.mov64_rr(Reg::Rdi, Reg::Rbp);
                self.a.mov32_ri(Reg::Rdx, io.fault_pc);
                let fn_off = match io.size {
                    1 => OFF_READ8_FN,
                    2 => OFF_READ16_FN,
                    4 => OFF_READ32_FN,
                    _ => OFF_READ64_FN,
                };
                self.a.call_m(Reg::Rbp, fn_off);
            }

            if io.is_write || io.is_pref {
                // eax == 0 -> continue; eax == 1 -> exit_after (next_pc); eax == 2 -> fault!
                let exit_after = self.a.label();
                let exit_fault = self.a.label();
                self.a.cmp32_ri(Reg::Rax, 1);
                self.a.jcc(Cc::E, exit_after);
                self.a.jcc(Cc::A, exit_fault);
                self.a.jmp(io.resume);

                self.a.bind(exit_after);
                self.emit_delay_exit_body(io.exit, exit_reason::IO_EXIT, Some(1));

                self.a.bind(exit_fault);
                // Fault handler already updated ctx.cycles and ctx.pc!
                self.a.mov64_rm(Reg::R14, Reg::Rbp, OFF_CYCLES);
                self.a.mov32_mi(Reg::Rbp, OFF_IO_EXIT_FLAG, 2);
                self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::IO_EXIT);
                self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
            } else {
                // Read helper: status is in hi32 (for size 1/2/4) or eax (for size 8).
                // Mark `spin_io_flag = 1` so JIT idle-loop skip never fast-forwards MMIO polls!
                let exit_fault = self.a.label();
                if io.size == 8 {
                    self.a.test32_rr(Reg::Rax, Reg::Rax);
                    self.a.jcc(Cc::Ne, exit_fault);
                    self.a.mov32_mi(Reg::Rbp, OFF_SPIN_IO_FLAG, 1);
                    self.a.mov64_rm(Reg::Rax, Reg::Rbp, OFF_IO_VAL64);
                    self.a.jmp(io.resume);
                } else {
                    self.a.mov64_rr(Reg::Rcx, Reg::Rax);
                    self.a.shr64_ri(Reg::Rcx, 32);
                    self.a.test32_rr(Reg::Rcx, Reg::Rcx);
                    self.a.jcc(Cc::Ne, exit_fault);
                    self.a.mov32_mi(Reg::Rbp, OFF_SPIN_IO_FLAG, 1);
                    self.a.jmp(io.resume);
                }

                self.a.bind(exit_fault);
                self.a.mov64_rm(Reg::R14, Reg::Rbp, OFF_CYCLES);
                self.a.mov32_mi(Reg::Rbp, OFF_IO_EXIT_FLAG, 2);
                self.a.mov32_mi(Reg::Rbp, OFF_EXIT_REASON, exit_reason::IO_EXIT);
                self.a.jmp_m(Reg::Rbp, OFF_EXIT_TRAMPOLINE);
            }
        }

        let code = self.a.finish().to_vec();
        CompiledBlock {
            code,
            byte_len: self.end_pc.wrapping_sub(self.start_pc),
            patches: self.patches,
        }
    }
}

/// Classification of an SH-4 branch instruction for block compilation.
enum BranchKind {
    CondNoSlot { on_true: bool, target: u32 },
    CondSlot { on_true: bool, target: u32 },
    StaticSlot { target: u32, sets_pr: bool },
    RegSlot { rn: u8, base: u32, sets_pr: bool },
    Rts,
}

/// Checks if `op` is a branch instruction supported natively by the JIT.
fn classify_branch(op: u16, pc: u32) -> Option<BranchKind> {
    let n = ((op >> 8) & 15) as u8;
    let m = ((op >> 4) & 15) as u8;
    let i8s = i32::from(op as i8) as u32;
    let d12 = ((i32::from(op) << 20) >> 19) as u32;
    let branch8 = pc.wrapping_add(4).wrapping_add(i8s << 1);
    let branch12 = pc.wrapping_add(4).wrapping_add(d12);

    match op >> 12 {
        0x0 => match op & 15 {
            0x3 if m == 0x0 => {
                Some(BranchKind::RegSlot { rn: n, base: pc.wrapping_add(4), sets_pr: true })
            }
            0x3 if m == 0x2 => {
                Some(BranchKind::RegSlot { rn: n, base: pc.wrapping_add(4), sets_pr: false })
            }
            0xB if ((op >> 4) & 0xFF) == 0x00 => Some(BranchKind::Rts),
            _ => None,
        },
        0x4 => match op & 0xFF {
            0x0B => Some(BranchKind::RegSlot { rn: n, base: 0, sets_pr: true }),
            0x2B => Some(BranchKind::RegSlot { rn: n, base: 0, sets_pr: false }),
            _ => None,
        },
        0x8 => match n {
            0x9 => Some(BranchKind::CondNoSlot { on_true: true, target: branch8 }),
            0xB => Some(BranchKind::CondNoSlot { on_true: false, target: branch8 }),
            0xD => Some(BranchKind::CondSlot { on_true: true, target: branch8 }),
            0xF => Some(BranchKind::CondSlot { on_true: false, target: branch8 }),
            _ => None,
        },
        0xA => Some(BranchKind::StaticSlot { target: branch12, sets_pr: false }),
        0xB => Some(BranchKind::StaticSlot { target: branch12, sets_pr: true }),
        _ => None,
    }
}

/// Returns `true` if `op` is illegal inside a branch delay slot (branches,
/// `TRAPA`, PC-relative loads/`MOVA`).
fn is_slot_prohibited(op: u16) -> bool {
    let hi = op >> 12;
    if hi == 0x9 || hi == 0xA || hi == 0xB || hi == 0xD {
        return true;
    }
    if hi == 0x8 && matches!((op >> 8) & 15, 0x9 | 0xB | 0xD | 0xF) {
        return true;
    }
    if hi == 0xC && matches!((op >> 8) & 15, 0x3 | 0x7) {
        return true;
    }
    if hi == 0x0 {
        let low = op & 15;
        let m = (op >> 4) & 15;
        if low == 0x3 && (m == 0 || m == 2) {
            return true;
        }
        if low == 0xB && ((op >> 4) & 0xFF) <= 2 {
            return true;
        }
    }
    hi == 0x4 && matches!(op & 0xFF, 0x0B | 0x2B)
}

/// Classifies a non-branch SH-4 instruction for exact pure read-only spin-loop
/// detection. Returns `Some((gpr_reads, gpr_writes, reads_t, writes_t))` only for
/// side-effect-free read-only operations (no stores, no MMU/SR/FPU/PR/GBR mutations).
fn classify_spin_op(op: u16) -> Option<(u16, u16, bool, bool)> {
    let n = (op >> 8) & 15;
    let m = (op >> 4) & 15;
    let rn = 1u16 << n;
    let rm = 1u16 << m;
    match op >> 12 {
        0x0 => match op & 15 {
            0x8 if ((op >> 4) & 0xFF) <= 1 => Some((0, 0, false, true)), // CLRT / SETT
            0x9 if ((op >> 4) & 0xFF) == 0 => Some((0, 0, false, false)), // NOP
            0xC..=0xE => Some((1 | rm, rn, false, false)),               // MOV.{B,W,L} @(R0,Rm), Rn
            _ => None,
        },
        0x2 => match op & 15 {
            0x8 | 0xC => Some((rn | rm, 0, false, true)), // TST / CMP/STR
            0x9..=0xB => Some((rn | rm, rn, false, false)), // AND / XOR / OR
            _ => None,
        },
        0x3 => match op & 15 {
            0x0 | 0x2 | 0x3 | 0x6 | 0x7 => Some((rn | rm, 0, false, true)), // CMP/*
            0x8 | 0xC => Some((rn | rm, rn, false, false)),                 // SUB / ADD
            _ => None,
        },
        0x4 => match op & 0xFF {
            0x00 | 0x01 | 0x20 | 0x21 => Some((rn, rn, false, true)), // SHLL/SHLR/SHAL/SHAR
            0x08 | 0x09 | 0x18 | 0x19 | 0x28 | 0x29 => Some((rn, rn, false, false)), // SHLLn/SHLRn
            0x11 | 0x15 => Some((rn, 0, false, true)),                // CMP/PZ, CMP/PL
            _ => match op & 15 {
                0xC | 0xD => Some((rn | rm, rn, false, false)), // SHAD / SHLD
                _ => None,
            },
        },
        0x5 => Some((rm, rn, false, false)), // MOV.L @(disp,Rm), Rn
        0x6 => match op & 15 {
            0x0..=0x3 | 0x7..=0x9 | 0xB..=0xF => Some((rm, rn, false, false)), // MOV/loads/NOT/NEG/SWAP/EXT
            _ => None,
        },
        0x7 => Some((rn, rn, false, false)), // ADD #imm, Rn
        0x8 => match n {
            0x4 | 0x5 => Some((rm, 1, false, false)), // MOV.{B,W} @(disp,Rm), R0
            0x8 => Some((1, 0, false, true)),         // CMP/EQ #imm, R0
            _ => None,
        },
        0x9 | 0xD => Some((0, rn, false, false)), // MOV.{W,L} @(disp,PC), Rn
        0xC => match n {
            0x4..=0x6 => Some((0, 1, false, false)), // MOV.{B,W,L} @(disp,GBR), R0
            0x7 => Some((0, 1, false, false)),       // MOVA @(disp,PC), R0
            0x8 => Some((1, 0, false, true)),        // TST #imm, R0
            0x9..=0xB => Some((1, 1, false, false)), // AND/XOR/OR #imm, R0
            _ => None,
        },
        0xE => Some((0, rn, false, false)), // MOV #imm, Rn
        _ => None,
    }
}

/// Compiles one SH-4 basic block starting at `start_pc` using `fetch_u16`.
///
/// Returns `None` if the very first instruction must be executed by the interpreter.
pub fn compile_block_x64(
    start_pc: u32,
    cfg: CompileConfig,
    mut fetch_u16: impl FnMut(u32) -> Option<u16>,
) -> Option<CompiledBlock> {
    let mut c = Compiler::new(start_pc, cfg);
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
                    c.a.test32_mi(Reg::Rbp, OFF_SR, sr::T);
                    let cc = if on_true { Cc::Ne } else { Cc::E };
                    c.emit_cond_static_branch(cc, target, c.cycles + 3);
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
                    let save_len = c.a.len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    // Always latch T before the delay slot so slot changes cannot affect branch.
                    c.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_SR);
                    c.a.and32_ri(Reg::Rax, sr::T);
                    c.a.mov32_mr(Reg::Rbp, OFF_LATCH, Reg::Rax);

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
                        c.a.truncate(save_len);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    c.note_spin_op(slot_op);

                    c.a.test32_mi(Reg::Rbp, OFF_LATCH, sr::T);
                    let cc = if on_true { Cc::Ne } else { Cc::E };
                    if sends {
                        // Mode changed in delay slot: dispatch dynamically via updated OFF_MODE!
                        let taken_lbl = c.a.label();
                        c.a.jcc(cc, taken_lbl);
                        c.a.mov32_ri(Reg::Rax, pc.wrapping_add(4));
                        c.emit_indirect_branch(c.cycles + 1);
                        c.a.bind(taken_lbl);
                        c.a.mov32_ri(Reg::Rax, target);
                        c.emit_indirect_branch(c.cycles + 2);
                        return Some(c.finish());
                    }
                    c.emit_cond_static_branch(cc, target, c.cycles + 2);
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
                    let save_len = c.a.len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    if sets_pr {
                        c.a.mov32_mi(Reg::Rbp, OFF_PR, pc.wrapping_add(4));
                    }
                    c.delay_exit = Some(DelayExit::Static { target, cycles_after: c.cycles + 2 });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, sends)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate(save_len);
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
                        c.a.mov32_ri(Reg::Rax, target);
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
                    let save_len = c.a.len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    // Latch target = R[rn] + base before delay slot!
                    c.load_r(Reg::Rax, rn);
                    if base != 0 {
                        c.a.add32_ri(Reg::Rax, base as i32);
                    }
                    c.a.mov32_mr(Reg::Rbp, OFF_LATCH, Reg::Rax);
                    if sets_pr {
                        c.a.mov32_mi(Reg::Rbp, OFF_PR, pc.wrapping_add(4));
                    }
                    c.delay_exit = Some(DelayExit::Latched { cycles_after: c.cycles + 2 });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, _)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate(save_len);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc + 2;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    c.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_LATCH);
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
                    let save_len = c.a.len();
                    let save_io = c.io_stubs.len();
                    let save_smc = c.smc_stubs.len();
                    c.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_PR);
                    c.a.mov32_mr(Reg::Rbp, OFF_LATCH, Reg::Rax);
                    c.delay_exit = Some(DelayExit::Latched { cycles_after: c.cycles + 2 });
                    let slot_res = c.lower_non_branch(slot_op, slot_pc, pc);
                    c.delay_exit = None;
                    let Some((scyc, _)) = slot_res else {
                        if c.insn_count == 0 {
                            return None;
                        }
                        c.a.truncate(save_len);
                        c.io_stubs.truncate(save_io);
                        c.smc_stubs.truncate(save_smc);
                        c.emit_interp_exit(pc);
                        return Some(c.finish());
                    };
                    c.cycles += scyc + 2;
                    c.insn_count += 2;
                    c.end_pc = slot_pc.wrapping_add(2);
                    c.a.mov32_rm(Reg::Rax, Reg::Rbp, OFF_LATCH);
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
            // Mode-changing op (FSCHG / LDS FPSCR): jump via dispatch_stub using updated OFF_MODE!
            c.a.mov32_ri(Reg::Rax, pc);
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
