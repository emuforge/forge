//! Native `x86_64` (+ SSE2) and `aarch64` (+ NEON) dynamic recompiler for the
//! Hitachi SH-4 (SH7091) CPU.
//!
//! Built on [`forge_sh4`] and [`forge_jit_memory::CodeMemory`]:
//! - W^X 16 MiB executable code cache (dual-mapped `memfd` on Linux/Android,
//!   `MAP_JIT` on macOS Apple Silicon) split into 8 x 2 MiB ring partitions with
//!   incoming-edge unlinking on eviction.
//! - Tagged direct-mapped dispatch table (`262,144` entries) keyed by `(pc, mode)`
//!   where `mode` encodes `(FPSCR.PR, FPSCR.SZ, FPSCR.DN, SR.FD, SR.MD, fast_ram,
//!   MMUCR.AT, MMUCR.SV, PTEH.ASID, CCR.ORA)`.
//! - Static 2-way direct block chaining (`jmp rel32` on `x86_64`, `b imm26` on
//!   `aarch64`), tight inline self-loop back-edges with cycle-limit checks,
//!   exact pure read-only idle spin-skip, and delay-slot hoisting.
//! - Fast inline Main RAM loads/stores (both unmapped `MMUCR.AT == 0` and P1/P2
//!   kernel space plus inline 4 KiB soft-TLB for P0/P3 under `MMUCR.AT == 1`)
//!   with 2-level inline Self-Modifying Code (SMC) tracking (`4 KiB` L1 page
//!   table + inline L2 16-bit halfword bitmap) and [`Sh4Jit::invalidate_range`]
//!   for external DMA writes.
//! - Inline 8 KiB OCRAM scratchpad, inline Store Queue (`SQ0`/`SQ1`) writes,
//!   and out-of-line `PREF` burst helper.
//! - Inline SSE2 (`x86_64`) and 128-bit NEON (`aarch64`) scalar and vector FPU
//!   (single & double precision, little-endian 64-bit `FMOV`, `FRCHG`, `FSCHG`,
//!   `LDS FPSCR`, 4-wide `f64x2` `FTRV`, `FIPR`, and 65,536-entry `FSCA` lookup
//!   table).
//! - Native MMU-aware compilation when `MMUCR.AT == 1` (P1/P2 fast path, 1 KiB
//!   page-bounded P0/P3 virtual blocks with selective epoch-based TLB eviction,
//!   and exact interpreter fallback on ITLB misses and rare privileged ops).

#![deny(unsafe_op_in_unsafe_fn)]
#![warn(missing_docs)]

#[cfg(any(target_arch = "aarch64", test))]
mod a64;
#[cfg(any(target_arch = "aarch64", test))]
mod backend_a64;
#[cfg(target_arch = "x86_64")]
mod backend_x64;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod code_parts;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", test))]
mod common;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", test))]
mod context;
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod smc;
#[cfg(target_arch = "x86_64")]
mod x64;

#[cfg(test)]
mod tests;

use std::fmt;

use forge_sh4::{Bus, Sh4};

/// Returns `true` if the native SH-4 JIT backend is available on this host target.
#[inline]
#[must_use]
pub const fn is_available() -> bool {
    cfg!(any(target_arch = "x86_64", target_arch = "aarch64"))
}

/// Runtime telemetry counters for [`Sh4Jit`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct JitStats {
    /// Total SH-4 basic blocks compiled to native code.
    pub blocks_compiled: u64,
    /// Block entries served from the compiled cache.
    pub cache_hits: u64,
    /// Block entries that triggered a new compilation.
    pub cache_misses: u64,
    /// Instructions delegated to the [`Sh4`] interpreter fallback.
    pub interp_fallbacks: u64,
    /// Code-page invalidations triggered by compiled self-modifying RAM stores.
    pub smc_invalidations: u64,
    /// Code-page invalidations triggered by external DMA [`Sh4Jit::invalidate_range`].
    pub dma_invalidations: u64,
    /// Ring-partition evictions in the 16 MiB executable code cache.
    pub part_evictions: u64,
    /// Slow-path I/O or `PREF` exits back to Rust.
    pub io_exits: u64,
    /// Currently live compiled blocks in the cache.
    pub blocks_live: usize,
}

/// First architectural state mismatch detected by [`Sh4Jit::run_checked`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitDiff {
    /// Name of the differing architectural field.
    pub field: &'static str,
    /// Guest PC at the time of the mismatch.
    pub pc: u32,
    /// Value produced by [`Sh4Jit`].
    pub jit_val: u64,
    /// Value produced by the [`Sh4`] reference interpreter.
    pub interp_val: u64,
}

impl fmt::Display for JitDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "SH-4 JIT mismatch at PC={:#010X} on {}: jit={:#010X} interp={:#010X}",
            self.pc, self.field, self.jit_val, self.interp_val
        )
    }
}

impl std::error::Error for JitDiff {}

/// Compares full architectural SH-4 state and Main RAM between `jit` and `interp`.
fn compare_state<B: Bus>(
    jit_cpu: &Sh4,
    jit_bus: &B,
    ref_cpu: &Sh4,
    ref_bus: &B,
) -> Result<(), JitDiff> {
    macro_rules! check_eq {
        ($name:expr, $a:expr, $b:expr) => {
            if $a != $b {
                return Err(JitDiff {
                    field: $name,
                    pc: ref_cpu.pc,
                    jit_val: u64::from($a),
                    interp_val: u64::from($b),
                });
            }
        };
    }

    check_eq!("pc", jit_cpu.pc, ref_cpu.pc);
    check_eq!("sr", jit_cpu.sr, ref_cpu.sr);
    check_eq!("ssr", jit_cpu.ssr, ref_cpu.ssr);
    check_eq!("spc", jit_cpu.spc, ref_cpu.spc);
    check_eq!("sgr", jit_cpu.sgr, ref_cpu.sgr);
    check_eq!("dbr", jit_cpu.dbr, ref_cpu.dbr);
    check_eq!("gbr", jit_cpu.gbr, ref_cpu.gbr);
    check_eq!("vbr", jit_cpu.vbr, ref_cpu.vbr);
    check_eq!("mach", jit_cpu.mach, ref_cpu.mach);
    check_eq!("macl", jit_cpu.macl, ref_cpu.macl);
    check_eq!("pr", jit_cpu.pr, ref_cpu.pr);
    check_eq!("fpscr", jit_cpu.fpscr, ref_cpu.fpscr);
    check_eq!("fpul", jit_cpu.fpul, ref_cpu.fpul);
    check_eq!("cycles", jit_cpu.cycles, ref_cpu.cycles);
    check_eq!("halted", u8::from(jit_cpu.halted), u8::from(ref_cpu.halted));
    check_eq!("in_delay_slot", u8::from(jit_cpu.in_delay_slot), u8::from(ref_cpu.in_delay_slot));

    for i in 0..16 {
        if jit_cpu.r[i] != ref_cpu.r[i] {
            return Err(JitDiff {
                field: R_NAMES[i],
                pc: ref_cpu.pc,
                jit_val: u64::from(jit_cpu.r[i]),
                interp_val: u64::from(ref_cpu.r[i]),
            });
        }
    }
    for i in 0..8 {
        if jit_cpu.r_bank[i] != ref_cpu.r_bank[i] {
            return Err(JitDiff {
                field: RBANK_NAMES[i],
                pc: ref_cpu.pc,
                jit_val: u64::from(jit_cpu.r_bank[i]),
                interp_val: u64::from(ref_cpu.r_bank[i]),
            });
        }
    }
    for i in 0..16 {
        if jit_cpu.fr[i] != ref_cpu.fr[i] {
            return Err(JitDiff {
                field: FR_NAMES[i],
                pc: ref_cpu.pc,
                jit_val: u64::from(jit_cpu.fr[i]),
                interp_val: u64::from(ref_cpu.fr[i]),
            });
        }
        if jit_cpu.xf[i] != ref_cpu.xf[i] {
            return Err(JitDiff {
                field: XF_NAMES[i],
                pc: ref_cpu.pc,
                jit_val: u64::from(jit_cpu.xf[i]),
                interp_val: u64::from(ref_cpu.xf[i]),
            });
        }
    }
    if jit_cpu.cache.sq.sq0 != ref_cpu.cache.sq.sq0 {
        return Err(JitDiff { field: "sq0", pc: ref_cpu.pc, jit_val: 0, interp_val: 1 });
    }
    if jit_cpu.cache.sq.sq1 != ref_cpu.cache.sq.sq1 {
        return Err(JitDiff { field: "sq1", pc: ref_cpu.pc, jit_val: 0, interp_val: 1 });
    }
    let jram = jit_bus.ram();
    let rram = ref_bus.ram();
    if jram != rram {
        for (idx, (&a, &b)) in jram.iter().zip(rram.iter()).enumerate() {
            if a != b {
                return Err(JitDiff {
                    field: "ram",
                    pc: ref_cpu.pc,
                    jit_val: ((idx as u64) << 8) | u64::from(a),
                    interp_val: ((idx as u64) << 8) | u64::from(b),
                });
            }
        }
    }
    Ok(())
}

const R_NAMES: [&str; 16] = [
    "r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11", "r12", "r13", "r14",
    "r15",
];
const RBANK_NAMES: [&str; 8] =
    ["r0_bank", "r1_bank", "r2_bank", "r3_bank", "r4_bank", "r5_bank", "r6_bank", "r7_bank"];
const FR_NAMES: [&str; 16] = [
    "fr0", "fr1", "fr2", "fr3", "fr4", "fr5", "fr6", "fr7", "fr8", "fr9", "fr10", "fr11", "fr12",
    "fr13", "fr14", "fr15",
];
const XF_NAMES: [&str; 16] = [
    "xf0", "xf1", "xf2", "xf3", "xf4", "xf5", "xf6", "xf7", "xf8", "xf9", "xf10", "xf11", "xf12",
    "xf13", "xf14", "xf15",
];

// =============================================================================
// Native JIT Implementation (`x86_64` + SSE2 and `aarch64` + NEON)
// =============================================================================

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod imp {
    use std::collections::HashMap;
    use std::io;

    use forge_sh4::{Bus, Sh4, fpscr, sr};

    use crate::code_parts::{CodeParts, DEFAULT_PART_BYTES, DEFAULT_PART_COUNT, Dropped};
    use crate::common::{CompileConfig, CompiledBlock, MAX_BLOCK_INSNS};
    use crate::context::{
        DISPATCH_LEN, DISPATCH_MASK, DispatchEntry, SOFT_TLB_LEN, SOFT_TLB_MASK, Sh4JitContext,
        SoftTlbEntry, exit_reason,
    };
    use crate::smc::SmcBitmap;
    use crate::{JitDiff, JitStats, compare_state};

    #[cfg(target_arch = "x86_64")]
    type EnterFn = unsafe extern "sysv64" fn(*mut Sh4JitContext, *const u8);
    #[cfg(target_arch = "aarch64")]
    type EnterFn = unsafe extern "C" fn(*mut Sh4JitContext, *const u8);

    #[inline]
    fn emit_trampolines() -> (Vec<u8>, usize, usize, usize) {
        #[cfg(target_arch = "x86_64")]
        {
            crate::backend_x64::emit_x64_trampolines()
        }
        #[cfg(target_arch = "aarch64")]
        {
            crate::backend_a64::emit_a64_trampolines()
        }
    }

    #[inline]
    fn compile_block(
        pc: u32,
        cfg: CompileConfig,
        fetch_u16: impl FnMut(u32) -> Option<u16>,
    ) -> Option<CompiledBlock> {
        #[cfg(target_arch = "x86_64")]
        {
            crate::backend_x64::compile_block_x64(pc, cfg, fetch_u16)
        }
        #[cfg(target_arch = "aarch64")]
        {
            crate::backend_a64::compile_block_a64(pc, cfg, fetch_u16)
        }
    }

    /// Patches a direct-branch site (`jmp rel32` on `x86_64`, `b imm26` on `aarch64`).
    ///
    /// # Safety
    /// No compiled code may be executing, and `patch_addr` must point to a valid
    /// patchable branch site inside `parts`.
    #[inline]
    unsafe fn patch_direct_branch(parts: &mut CodeParts, patch_addr: *const u8, target: *const u8) {
        #[cfg(target_arch = "x86_64")]
        if let Some(jmp) = crate::x64::encode_jmp_rel32(patch_addr, target) {
            // SAFETY: Caller guarantees exclusive access and valid 5-byte `jmp rel32` site.
            unsafe {
                parts.patch(patch_addr, &jmp);
            }
        }
        #[cfg(target_arch = "aarch64")]
        if let Some(br) = crate::a64::encode_b_rel26(patch_addr, target) {
            // SAFETY: Caller guarantees exclusive access and valid 4-byte `b imm26` site.
            unsafe {
                parts.patch(patch_addr, &br);
            }
        }
    }

    /// Permanent ABI trampoline entry points installed at the base of partition 0.
    struct Trampolines {
        enter: EnterFn,
        uncompiled: *const u8,
    }

    /// Outgoing patchable static branch record inside a compiled block.
    #[derive(Clone, Copy)]
    struct OutgoingLink {
        patch_addr: *const u8,
        fallback_addr: *const u8,
        target_key: u64,
    }

    /// Incoming static branch patch site targeting a block key.
    #[derive(Clone, Copy)]
    struct IncomingLink {
        patch_addr: *const u8,
        fallback_addr: *const u8,
    }

    /// Metadata tracked for each live compiled block.
    struct BlockMeta {
        pc: u32,
        mode: u32,
        /// Translated physical 1 KiB page (`start_phys & !0x3FF`) for P0/P3 virtual blocks.
        phys_page: u32,
        code: *const u8,
        outgoing: Vec<OutgoingLink>,
    }

    /// Packs `(pc, mode)` into a unique 64-bit block key.
    #[inline]
    const fn block_key(pc: u32, mode: u32) -> u64 {
        ((mode as u64) << 32) | (pc as u64)
    }

    /// Computes the direct-mapped dispatch table index matching `dispatch_stub`.
    #[inline]
    const fn dispatch_index(pc: u32, mode: u32) -> usize {
        (((pc >> 1) ^ (mode << 16)) & DISPATCH_MASK) as usize
    }

    /// Encodes active SH-4 architectural mode bits relevant to compiled code.
    ///
    /// Layout:
    /// - bit 0: `FPSCR.PR`
    /// - bit 1: `FPSCR.SZ`
    /// - bit 2: `FPSCR.DN`
    /// - bit 3: `SR.FD`
    /// - bit 4: `SR.MD`
    /// - bit 5: `fast_ram`
    /// - bit 6: `MMUCR.AT`
    /// - bit 7: `MMUCR.SV`
    /// - bits 8..15: `PTEH.ASID` (when `MMUCR.AT == 1`)
    #[inline]
    fn jit_mode(cpu: &Sh4, fast_ram: bool) -> u32 {
        let pr = u32::from((cpu.fpscr & fpscr::PR) != 0);
        let sz = u32::from((cpu.fpscr & fpscr::SZ) != 0) << 1;
        let dn = u32::from((cpu.fpscr & fpscr::DN) != 0) << 2;
        let fd = u32::from((cpu.sr & sr::FD) != 0) << 3;
        let md = u32::from((cpu.sr & sr::MD) != 0) << 4;
        let fr = u32::from(fast_ram) << 5;
        let at = u32::from(cpu.mmu.enabled()) << 6;
        let sv = u32::from((cpu.mmu.mmucr & forge_sh4::mmu::mmucr::SV) != 0) << 7;
        let asid = if cpu.mmu.enabled() { u32::from(cpu.mmu.asid()) << 8 } else { 0 };
        let ocram = u32::from(cpu.cache.ocram_enabled()) << 16;
        pr | sz | dn | fd | md | fr | at | sv | asid | ocram
    }

    /// Native dynamic recompiler (`x86_64` + SSE2 / `aarch64` + NEON) for [`Sh4`].
    pub struct Sh4Jit {
        parts: CodeParts,
        trampolines: Trampolines,
        dispatch: Vec<DispatchEntry>,
        soft_tlb: Vec<SoftTlbEntry>,
        blocks: HashMap<u64, BlockMeta>,
        /// Compiled P0/P3 virtual blocks deactivated by `LDTLB` / `MMUCR.TI`
        /// whose physical RAM code is still intact in `parts` and tracked by `smc`.
        /// Reactivated lazily in O(1) when the same `(pc, mode) -> phys_page`
        /// mapping is reloaded into the TLB, eliminating WinCE recompilation thrash.
        dormant_mmu: HashMap<u64, BlockMeta>,
        incoming: HashMap<u64, Vec<IncomingLink>>,
        /// Active P0/P3 virtual block keys indexed by 4 KiB virtual page (`pc >> 12`)
        /// for O(1) `LDTLB` page deactivation.
        mmu_pages: HashMap<u32, Vec<u64>>,
        smc: SmcBitmap,
        ctx: Box<Sh4JitContext>,
        stats: JitStats,
        last_ram_base: u32,
        last_ram_len: u32,
        last_mmu_epoch: u64,
        last_mmu_full_epoch: u64,
        max_block_insns: usize,
        force_slow_ram: bool,
    }

    // SAFETY: `Sh4Jit` has exclusive ownership of its executable `CodeParts`,
    // dispatch table, SMC bitmap, and `Sh4JitContext`. All internal raw pointers
    // target either owned heap/code allocations or synchronous stack/borrow
    // operands valid only for the duration of `Sh4Jit::run`, never shared across
    // threads concurrently (`!Sync`).
    unsafe impl Send for Sh4Jit {}

    impl Sh4Jit {
        /// Allocates the 16 MiB W^X code cache, permanent native trampolines,
        /// dispatch table, and two-level SMC bitmap.
        ///
        /// # Errors
        /// Returns an I/O error if executable W^X memory allocation fails.
        pub fn new() -> io::Result<Self> {
            let mut parts = CodeParts::new(DEFAULT_PART_COUNT, DEFAULT_PART_BYTES)?;
            let (bytes, exit_off, dispatch_off, uncompiled_off) = emit_trampolines();
            let base = parts
                .memory
                .push(&bytes)
                .ok_or_else(|| io::Error::other("failed to emit SH-4 JIT trampolines"))?;
            parts.begin();

            // SAFETY: `base` points to the `enter` trampoline just pushed into W^X
            // executable memory with host calling convention matching `EnterFn`.
            let enter: EnterFn = unsafe { core::mem::transmute::<*const u8, EnterFn>(base) };
            let exit = base.wrapping_add(exit_off);
            let dispatch_stub = base.wrapping_add(dispatch_off);
            let uncompiled = base.wrapping_add(uncompiled_off);

            let trampolines = Trampolines { enter, uncompiled };
            let dispatch = vec![DispatchEntry::empty(uncompiled); DISPATCH_LEN];
            let mut soft_tlb = vec![SoftTlbEntry::default(); SOFT_TLB_LEN];
            let smc = SmcBitmap::new();
            let mut ctx = Box::new(Sh4JitContext::default());
            ctx.code_pages_ptr = smc.code_pages.as_ptr();
            ctx.halfword_bitmap_ptr = smc.halfword_bitmap.as_ptr();
            ctx.dispatch_ptr = dispatch.as_ptr();
            ctx.soft_tlb_ptr = soft_tlb.as_mut_ptr();
            ctx.exit_trampoline = exit;
            ctx.dispatch_stub = dispatch_stub;

            Ok(Self {
                parts,
                trampolines,
                dispatch,
                soft_tlb,
                blocks: HashMap::with_capacity(4096),
                dormant_mmu: HashMap::with_capacity(4096),
                incoming: HashMap::with_capacity(4096),
                mmu_pages: HashMap::with_capacity(512),
                smc,
                ctx,
                stats: JitStats::default(),
                last_ram_base: 0,
                last_ram_len: 0,
                last_mmu_epoch: 0,
                last_mmu_full_epoch: 0,
                max_block_insns: MAX_BLOCK_INSNS,
                force_slow_ram: false,
            })
        }

        /// Configures the maximum SH-4 instructions per compiled block (used by tests).
        #[cfg(test)]
        pub(crate) fn set_max_block_insns(&mut self, max: usize) {
            self.max_block_insns = max.clamp(1, MAX_BLOCK_INSNS);
            self.invalidate_all();
        }

        /// Forces all memory accesses through the bus helpers instead of fast RAM (used by tests).
        #[cfg(test)]
        pub(crate) fn set_force_slow_ram(&mut self, slow: bool) {
            self.force_slow_ram = slow;
            self.invalidate_all();
        }

        /// Fast O(live blocks) cache reset for per-vector test harnesses.
        #[cfg(test)]
        pub(crate) fn clear_live_blocks(&mut self) {
            for meta in self.blocks.values() {
                let slot = dispatch_index(meta.pc, meta.mode);
                self.dispatch[slot] = DispatchEntry::empty(self.trampolines.uncompiled);
            }
            self.parts.clear_blocks();
            self.blocks.clear();
            self.dormant_mmu.clear();
            self.incoming.clear();
            self.mmu_pages.clear();
            self.soft_tlb.fill(SoftTlbEntry::default());
        }

        /// Returns a snapshot of runtime JIT statistics.
        #[must_use]
        pub fn stats(&self) -> JitStats {
            let mut s = self.stats;
            s.blocks_live = self.blocks.len();
            s
        }

        /// Invalidates any compiled blocks overlapping physical address range
        /// `[phys, phys + len)` (called after external DMA writes into Main RAM).
        pub fn invalidate_range(&mut self, phys: u32, len: u32) {
            if len == 0 || self.last_ram_len == 0 {
                return;
            }
            let masked_phys = phys & 0x1FFF_FFFF;
            let ram_off = masked_phys.wrapping_sub(self.last_ram_base);
            if ram_off >= self.last_ram_len {
                return;
            }
            if !self.smc.range_has_code(ram_off, len) {
                return;
            }
            let mut doomed = Vec::new();
            self.smc.invalidate_range(ram_off, len, &mut doomed);
            if !doomed.is_empty() {
                self.stats.dma_invalidations += 1;
                self.evict_keys(&doomed);
            }
        }

        /// Drops all compiled native blocks and resets dispatch + SMC tracking.
        pub fn invalidate_all(&mut self) {
            self.parts.clear_blocks();
            self.blocks.clear();
            self.dormant_mmu.clear();
            self.incoming.clear();
            self.mmu_pages.clear();
            self.soft_tlb.fill(SoftTlbEntry::default());
            self.smc.clear();
            self.dispatch.fill(DispatchEntry::empty(self.trampolines.uncompiled));
        }

        /// Clears inline soft-TLB entries covered by `(vpn, mask)`.
        fn clear_soft_tlb_range(&mut self, range: (u32, u32)) {
            let (vpn, mask) = range;
            if mask == 0 {
                return;
            }
            let size_bytes = (!mask).wrapping_add(1);
            let pages_4k = (size_bytes >> 12).max(1) as usize;
            let start_slot = ((vpn >> 12) & SOFT_TLB_MASK) as usize;
            for i in 0..pages_4k {
                self.soft_tlb[(start_slot + i) & (SOFT_TLB_LEN - 1)] = SoftTlbEntry::default();
            }
        }

        /// Deactivates P0/P3 virtual blocks into `self.dormant_mmu` (unlinking
        /// dispatch slots and direct jumps while preserving their compiled code
        /// in `parts` for instant reactivation if the same `phys_page` returns).
        fn deactivate_mmu_keys(&mut self, keys: &[u64]) {
            for &key in keys {
                let Some(meta) = self.blocks.remove(&key) else {
                    continue;
                };
                let slot = dispatch_index(meta.pc, meta.mode);
                if self.dispatch[slot].code == meta.code {
                    self.dispatch[slot] = DispatchEntry::empty(self.trampolines.uncompiled);
                }
                if let Some(waiters) = self.incoming.get(&key) {
                    for link in waiters {
                        // SAFETY: No compiled code is running; `link.patch_addr` is a
                        // valid direct-branch site inside `self.parts`.
                        unsafe {
                            patch_direct_branch(
                                &mut self.parts,
                                link.patch_addr,
                                link.fallback_addr,
                            );
                        }
                    }
                }
                for out in &meta.outgoing {
                    // Reset this block's own outgoing branch back to its fallback stub
                    // so reactivation starts clean and cannot jump into stale targets.
                    // SAFETY: No compiled code is running; `out.patch_addr` belongs to `meta`.
                    unsafe {
                        patch_direct_branch(&mut self.parts, out.patch_addr, out.fallback_addr);
                    }
                    if let Some(waiters) = self.incoming.get_mut(&out.target_key) {
                        waiters.retain(|w| w.patch_addr != out.patch_addr);
                        if waiters.is_empty() {
                            self.incoming.remove(&out.target_key);
                        }
                    }
                }
                self.dormant_mmu.insert(key, meta);
            }
        }

        /// Reactivates one previously compiled P0/P3 virtual block from `dormant_mmu`
        /// into `self.blocks`, re-linking direct branches and dispatch slot in O(1).
        fn reactivate_mmu_block(&mut self, key: u64, meta: BlockMeta) -> *const u8 {
            let pc = meta.pc;
            let mode = meta.mode;
            let code_ptr = meta.code;
            for out in &meta.outgoing {
                self.incoming.entry(out.target_key).or_default().push(IncomingLink {
                    patch_addr: out.patch_addr,
                    fallback_addr: out.fallback_addr,
                });
                if let Some(target_meta) = self.blocks.get(&out.target_key) {
                    // SAFETY: No compiled code is running; `out.patch_addr` is a
                    // live direct-branch site inside `self.parts`.
                    unsafe {
                        patch_direct_branch(&mut self.parts, out.patch_addr, target_meta.code);
                    }
                }
            }
            if let Some(waiters) = self.incoming.get(&key) {
                for link in waiters {
                    // SAFETY: No compiled code is running; `link.patch_addr` is a
                    // live direct-branch site inside `self.parts`.
                    unsafe {
                        patch_direct_branch(&mut self.parts, link.patch_addr, code_ptr);
                    }
                }
            }
            self.mmu_pages.entry(pc >> 12).or_default().push(key);
            self.blocks.insert(key, meta);
            let slot = dispatch_index(pc, mode);
            self.dispatch[slot] = DispatchEntry { pc, mode, code: code_ptr };
            code_ptr
        }

        /// Deactivates all active P0/P3 virtual blocks when the SH-4 TLB is
        /// bulk-invalidated (`MMUCR.TI` / array write), leaving all unmapped
        /// P1/P2 blocks active and keeping P0/P3 code cached in `dormant_mmu`.
        fn evict_mmu_blocks(&mut self) {
            self.soft_tlb.fill(SoftTlbEntry::default());
            if self.mmu_pages.is_empty() {
                return;
            }
            let pages = core::mem::take(&mut self.mmu_pages);
            for (_, keys) in pages {
                self.deactivate_mmu_keys(&keys);
            }
        }

        /// Deactivates only active P0/P3 blocks overlapping the old or new virtual
        /// page replaced by a single `LDTLB` in O(1) for 4 KiB pages.
        fn evict_mmu_ranges(&mut self, old: (u32, u32), new: (u32, u32)) {
            self.clear_soft_tlb_range(old);
            self.clear_soft_tlb_range(new);
            if self.mmu_pages.is_empty() {
                return;
            }
            for &(vpn, mask) in &[old, new] {
                if mask == 0 {
                    continue;
                }
                if mask == 0xFFFF_F000 {
                    if let Some(keys) = self.mmu_pages.remove(&(vpn >> 12)) {
                        self.deactivate_mmu_keys(&keys);
                    }
                } else if mask == 0xFFFF_FC00 {
                    let page4k = vpn >> 12;
                    let mut doomed = Vec::new();
                    let mut empty = false;
                    if let Some(keys) = self.mmu_pages.get_mut(&page4k) {
                        keys.retain(|&k| {
                            if ((k as u32) & mask) == vpn {
                                doomed.push(k);
                                false
                            } else {
                                true
                            }
                        });
                        empty = keys.is_empty();
                    }
                    if empty {
                        self.mmu_pages.remove(&page4k);
                    }
                    if !doomed.is_empty() {
                        self.deactivate_mmu_keys(&doomed);
                    }
                } else {
                    let size_bytes = (!mask).wrapping_add(1);
                    let pages_4k = (size_bytes >> 12).max(1);
                    let start_page = vpn >> 12;
                    if pages_4k <= 64 {
                        for i in 0..pages_4k {
                            if let Some(keys) = self.mmu_pages.remove(&start_page.wrapping_add(i)) {
                                self.deactivate_mmu_keys(&keys);
                            }
                        }
                    } else {
                        let mut doomed_pages = Vec::new();
                        for &p4k in self.mmu_pages.keys() {
                            if ((p4k << 12) & mask) == vpn {
                                doomed_pages.push(p4k);
                            }
                        }
                        for p4k in doomed_pages {
                            if let Some(keys) = self.mmu_pages.remove(&p4k) {
                                self.deactivate_mmu_keys(&keys);
                            }
                        }
                    }
                }
            }
        }

        /// Runs `cpu` until `cpu.cycles >= until`, returning actual cycles executed.
        pub fn run<B: Bus>(&mut self, cpu: &mut Sh4, bus: &mut B, until: u64) -> u64 {
            let start = cpu.cycles;
            if cpu.cycles >= until {
                return 0;
            }

            let ram_base = bus.ram_base();
            let ram_len = bus.ram().len() as u32;
            if ram_base != self.last_ram_base || ram_len != self.last_ram_len {
                if self.last_ram_len != 0 && !self.blocks.is_empty() {
                    self.invalidate_all();
                }
                self.last_ram_base = ram_base;
                self.last_ram_len = ram_len;
            }

            while cpu.cycles < until {
                // Evict affected P0/P3 virtual blocks if any TLB/MMUCR mapping changed.
                if cpu.mmu.full_epoch != self.last_mmu_full_epoch
                    || cpu.mmu.epoch.wrapping_sub(self.last_mmu_epoch) > 1
                {
                    self.evict_mmu_blocks();
                    self.last_mmu_epoch = cpu.mmu.epoch;
                    self.last_mmu_full_epoch = cpu.mmu.full_epoch;
                } else if cpu.mmu.epoch != self.last_mmu_epoch {
                    self.evict_mmu_ranges(cpu.mmu.ldtlb_old, cpu.mmu.ldtlb_new);
                    self.last_mmu_epoch = cpu.mmu.epoch;
                }

                // Sync on-chip TMU timers if due.
                if cpu.cycles >= cpu.onchip_next_event() {
                    cpu.sync_tmu();
                }

                // Finish any pending delay slot in the exact single-stepper.
                if cpu.in_delay_slot {
                    self.stats.interp_fallbacks += 1;
                    cpu.step(bus);
                    continue;
                }

                // Deliver pending interrupts before starting or resuming a block.
                if cpu.poll_interrupt(bus) {
                    continue;
                }

                // Advance SLEEP halt cleanly to next timer/board/slice boundary.
                if cpu.halted {
                    let mut next = until.min(cpu.onchip_next_event());
                    let bus_ev = bus.next_event_cycle();
                    if bus_ev > cpu.cycles {
                        next = next.min(bus_ev);
                    }
                    cpu.cycles = next.max(cpu.cycles.wrapping_add(1));
                    continue;
                }

                // HLE BIOS / debugger PC hooks: intercept before compiling/entering.
                if bus.has_pc_hooks() && bus.on_pc_hook(cpu.pc, cpu) {
                    cpu.cycles = cpu.cycles.wrapping_add(1);
                    if bus.needs_jit_invalidation() {
                        break;
                    }
                    continue;
                }

                // Single-step fallback on misaligned PC, P4/on-chip fetch, or user-mode
                // access to privileged P1/P2/P3/P4 address space (raises ADDR_ERR_READ).
                if (cpu.pc & 1) != 0
                    || cpu.pc >= 0xE000_0000
                    || (cpu.mmu.enabled() && (cpu.sr & sr::MD) == 0 && cpu.pc >= 0x8000_0000)
                {
                    self.stats.interp_fallbacks += 1;
                    cpu.step(bus);
                    continue;
                }

                let fast_ram = !self.force_slow_ram && ram_len > 0;
                let mode = jit_mode(cpu, fast_ram);
                let pc = cpu.pc;
                let key = block_key(pc, mode);

                let code_ptr = if let Some(meta) = self.blocks.get(&key) {
                    self.stats.cache_hits += 1;
                    meta.code
                } else {
                    self.stats.cache_misses += 1;
                    match self.compile_and_install(cpu, bus, pc, mode, fast_ram) {
                        Some(ptr) => ptr,
                        None => {
                            self.stats.interp_fallbacks += 1;
                            cpu.step(bus);
                            continue;
                        }
                    }
                };

                // Re-populate direct-mapped dispatch slot in case of hash collision.
                let slot = dispatch_index(pc, mode);
                self.dispatch[slot] = DispatchEntry { pc, mode, code: code_ptr };

                let mut limit = until.min(cpu.onchip_next_event());
                let bus_ev = bus.next_event_cycle();
                if bus_ev > cpu.cycles {
                    limit = limit.min(bus_ev);
                }
                if cpu.cycles >= limit {
                    continue;
                }

                self.prepare_ctx(cpu, bus, mode, limit, fast_ram);

                // SAFETY: `code_ptr` is a valid compiled block inside `self.parts` whose
                // lifetime outlives this call, and `self.ctx` holds valid pointers into
                // `cpu`, `bus`, `self.dispatch`, `self.smc`, and `self.trampolines` for
                // the duration of this synchronous call.
                unsafe {
                    (self.trampolines.enter)(&mut *self.ctx, code_ptr);
                }

                self.commit_ctx(cpu);

                match self.ctx.exit_reason {
                    exit_reason::LIMIT | exit_reason::UNCOMPILED => {}
                    exit_reason::INTERP_STEP => {
                        if !cpu.in_delay_slot && cpu.poll_interrupt(bus) {
                            continue;
                        }
                        if bus.has_pc_hooks() && bus.on_pc_hook(cpu.pc, cpu) {
                            cpu.cycles = cpu.cycles.wrapping_add(1);
                            if bus.needs_jit_invalidation() {
                                break;
                            }
                            continue;
                        }
                        self.stats.interp_fallbacks += 1;
                        cpu.step(bus);
                    }
                    exit_reason::SMC => {
                        let off = self.ctx.smc_off;
                        let size = self.ctx.smc_size;
                        if self.smc.range_has_code(off, size) {
                            let mut doomed = Vec::new();
                            self.smc.invalidate_range(off, size, &mut doomed);
                            if !doomed.is_empty() {
                                self.stats.smc_invalidations += 1;
                                self.evict_keys(&doomed);
                            }
                        }
                    }
                    exit_reason::IO_EXIT => {
                        self.stats.io_exits += 1;
                        if self.ctx.smc_size != 0 {
                            let off = self.ctx.smc_off;
                            let size = self.ctx.smc_size;
                            self.ctx.smc_size = 0;
                            if self.smc.range_has_code(off, size) {
                                let mut doomed = Vec::new();
                                self.smc.invalidate_range(off, size, &mut doomed);
                                if !doomed.is_empty() {
                                    self.stats.smc_invalidations += 1;
                                    self.evict_keys(&doomed);
                                }
                            }
                        }
                        if bus.needs_jit_invalidation() {
                            break;
                        }
                    }
                    _ => {}
                }
            }

            if (cpu.onchip.tmu_tstr & 7) != 0 {
                cpu.sync_tmu();
            }
            cpu.cycles.wrapping_sub(start)
        }

        /// Runs `cpu` for at least `budget` cycles, returning actual cycles executed.
        #[inline]
        pub fn run_budget<B: Bus>(&mut self, cpu: &mut Sh4, bus: &mut B, budget: u64) -> u64 {
            let until = cpu.cycles.wrapping_add(budget);
            self.run(cpu, bus, until)
        }

        /// Executes `cpu` in lockstep against a cloned [`Sh4`] reference interpreter
        /// up to `until`, returning `Err(JitDiff)` on the first architectural mismatch.
        pub fn run_checked<B: Bus + Clone>(
            &mut self,
            cpu: &mut Sh4,
            bus: &mut B,
            until: u64,
        ) -> Result<u64, JitDiff> {
            let start = cpu.cycles;
            let mut ref_cpu = cpu.clone();
            let mut ref_bus = bus.clone();

            while cpu.cycles < until {
                let target = cpu.cycles.wrapping_add(1);
                self.run(cpu, bus, target);
                while ref_cpu.cycles < cpu.cycles {
                    ref_cpu.step(&mut ref_bus);
                }
                compare_state(cpu, bus, &ref_cpu, &ref_bus)?;
            }
            Ok(cpu.cycles.wrapping_sub(start))
        }

        /// Copies architectural fields and helper pointers into `self.ctx` before entry.
        fn prepare_ctx<B: Bus>(
            &mut self,
            cpu: &mut Sh4,
            bus: &mut B,
            mode: u32,
            limit: u64,
            fast_ram: bool,
        ) {
            let ram = bus.ram_mut();
            let ram_ptr = if fast_ram { ram.as_mut_ptr() } else { core::ptr::null_mut() };
            let ram_len = if fast_ram { ram.len() as u32 } else { 0 };
            let ram_base = bus.ram_base();

            let ctx = &mut *self.ctx;
            ctx.r_ptr = cpu.r.as_mut_ptr();
            ctx.r_bank_ptr = cpu.r_bank.as_mut_ptr();
            ctx.fr_ptr = cpu.fr.as_mut_ptr();
            ctx.xf_ptr = cpu.xf.as_mut_ptr();
            ctx.ram_ptr = ram_ptr;
            ctx.code_pages_ptr = self.smc.code_pages.as_ptr();
            ctx.halfword_bitmap_ptr = self.smc.halfword_bitmap.as_ptr();
            ctx.dispatch_ptr = self.dispatch.as_ptr();
            ctx.soft_tlb_ptr = self.soft_tlb.as_mut_ptr();
            ctx.ocram_ptr = cpu.cache.ocram.as_mut_ptr();
            ctx.sq0_ptr = cpu.cache.sq.sq0.as_mut_ptr();
            ctx.sq1_ptr = cpu.cache.sq.sq1.as_mut_ptr();

            let priv_bit = u32::from((cpu.sr & sr::MD) != 0) << 8;
            let sv_bit = u32::from((cpu.mmu.mmucr & forge_sh4::mmu::mmucr::SV) != 0) << 9;
            ctx.tlb_key = u32::from(cpu.mmu.asid()) | priv_bit | sv_bit | (1 << 10);
            ctx.spin_io_flag = 0;

            ctx.sr = cpu.sr;
            ctx.pr = cpu.pr;
            ctx.gbr = cpu.gbr;
            ctx.vbr = cpu.vbr;
            ctx.ssr = cpu.ssr;
            ctx.spc = cpu.spc;
            ctx.mach = cpu.mach;
            ctx.macl = cpu.macl;
            ctx.fpul = cpu.fpul;
            ctx.fpscr = cpu.fpscr;
            ctx.latch = 0;
            ctx.pc = cpu.pc;
            ctx.mode = mode;
            ctx.exit_reason = exit_reason::LIMIT;
            ctx.smc_off = 0;
            ctx.smc_size = 0;
            ctx.io_exit_flag = 0;
            ctx.irq_pending =
                u32::from(cpu.onchip.pending_interrupt(bus.irl_level_at(cpu.cycles)).is_some());

            ctx.cycles = cpu.cycles;
            ctx.limit = limit;
            ctx.ram_base = ram_base;
            ctx.ram_len = ram_len;

            ctx.cpu_ptr = core::ptr::from_mut(cpu);
            ctx.bus_ptr = core::ptr::from_mut(bus).cast::<()>();
            ctx.read8_fn = read8_helper::<B> as *const () as *const u8;
            ctx.read16_fn = read16_helper::<B> as *const () as *const u8;
            ctx.read32_fn = read32_helper::<B> as *const () as *const u8;
            ctx.read64_fn = read64_helper::<B> as *const () as *const u8;
            ctx.write8_fn = write8_helper::<B> as *const () as *const u8;
            ctx.write16_fn = write16_helper::<B> as *const () as *const u8;
            ctx.write32_fn = write32_helper::<B> as *const () as *const u8;
            ctx.write64_fn = write64_helper::<B> as *const () as *const u8;
            ctx.pref_fn = pref_helper::<B> as *const () as *const u8;
        }

        /// Writes updated scalar registers and cycle counter back from `self.ctx` into `cpu`.
        fn commit_ctx(&self, cpu: &mut Sh4) {
            let ctx = &*self.ctx;
            cpu.sr = ctx.sr;
            cpu.pr = ctx.pr;
            cpu.gbr = ctx.gbr;
            cpu.vbr = ctx.vbr;
            cpu.ssr = ctx.ssr;
            cpu.spc = ctx.spc;
            cpu.mach = ctx.mach;
            cpu.macl = ctx.macl;
            cpu.fpul = ctx.fpul;
            cpu.fpscr = ctx.fpscr;
            cpu.pc = ctx.pc;
            cpu.cycles = ctx.cycles;
        }

        /// Compiles one SH-4 basic block at `(pc, mode)`, installs it into the ring
        /// code cache, registers SMC coverage, and links static branches.
        fn compile_and_install<B: Bus>(
            &mut self,
            cpu: &mut Sh4,
            bus: &mut B,
            pc: u32,
            mode: u32,
            fast_ram: bool,
        ) -> Option<*const u8> {
            let ram_base = bus.ram_base();
            let ram_len = bus.ram().len() as u32;
            let mmu_at = cpu.mmu.enabled();
            let priv_mode = (cpu.sr & sr::MD) != 0;
            let translated_region = mmu_at && !(0x8000_0000..0xC000_0000).contains(&pc);

            // Translate the starting virtual page once; if it misses/faults, return None
            // so `cpu.step(bus)` delivers the exact architectural ITLB miss / fault!
            let start_phys = if translated_region {
                cpu.mmu.probe_fetch(pc, priv_mode)?
            } else {
                pc & 0x1FFF_FFFF
            };
            let phys_page_base = start_phys & !0x3FF;
            let va_page_base = pc & !0x3FF;
            let key = block_key(pc, mode);

            // Fast-path lazy reactivation: if this virtual block was previously
            // compiled for the exact same physical 1 KiB page and deactivated by
            // `LDTLB` / `MMUCR.TI` (with no intervening SMC/DMA invalidation),
            // reactivate it in O(1) without recompiling or allocating code cache.
            if translated_region
                && let Some(meta) = self.dormant_mmu.remove(&key)
                && meta.phys_page == phys_page_base
            {
                return Some(self.reactivate_mmu_block(key, meta));
            }

            let cfg = CompileConfig {
                pr: (cpu.fpscr & fpscr::PR) != 0,
                sz: (cpu.fpscr & fpscr::SZ) != 0,
                dn: (cpu.fpscr & fpscr::DN) != 0,
                fd: (cpu.sr & sr::FD) != 0,
                priv_mode,
                mmu_at,
                ocram_en: cpu.cache.ocram_enabled(),
                fast_ram,
                ram_base,
                ram_len,
                max_insns: self.max_block_insns,
            };

            let cycles = cpu.cycles;
            let compiled = compile_block(pc, cfg, |va| {
                if (va & 1) != 0 || va >= 0xE000_0000 {
                    return None;
                }
                let phys = if translated_region {
                    if (va & !0x3FF) != va_page_base {
                        return None;
                    }
                    phys_page_base | (va & 0x3FF)
                } else {
                    va & 0x1FFF_FFFF
                };
                let off = phys.wrapping_sub(ram_base) as usize;
                let ram = bus.ram();
                if let Some(s) = ram.get(off..off.wrapping_add(2)) {
                    Some(u16::from_le_bytes([s[0], s[1]]))
                } else if phys < 0x1F00_0000 {
                    Some(bus.read_u16(phys, cycles))
                } else {
                    None
                }
            })?;

            if let Some(dropped) = self.parts.make_room() {
                self.stats.part_evictions += 1;
                self.handle_dropped_part(dropped);
            }

            let code_ptr = self.parts.push(&compiled.code)?;

            // Track outgoing static branches and link any already-compiled targets.
            let mut outgoing = Vec::with_capacity(compiled.patches.len());
            for patch in &compiled.patches {
                let target_key = block_key(patch.target_pc, mode);
                let patch_addr = code_ptr.wrapping_add(patch.patch_off);
                let fallback_addr = code_ptr.wrapping_add(patch.fallback_off);
                outgoing.push(OutgoingLink { patch_addr, fallback_addr, target_key });

                self.incoming
                    .entry(target_key)
                    .or_default()
                    .push(IncomingLink { patch_addr, fallback_addr });

                if let Some(target_meta) = self.blocks.get(&target_key) {
                    // SAFETY: No compiled code is currently running; `patch_addr` is a
                    // live direct-branch site inside `self.parts`.
                    unsafe {
                        patch_direct_branch(&mut self.parts, patch_addr, target_meta.code);
                    }
                }
            }

            // Link existing blocks waiting on `key` to jump directly to `code_ptr`.
            if let Some(waiters) = self.incoming.get(&key) {
                for link in waiters {
                    // SAFETY: No compiled code is running; `link.patch_addr` is a
                    // live direct-branch site inside `self.parts`.
                    unsafe {
                        patch_direct_branch(&mut self.parts, link.patch_addr, code_ptr);
                    }
                }
            }

            // Mark RAM coverage in the 2-level SMC bitmap using translated physical start.
            let ram_off = start_phys.wrapping_sub(ram_base);
            if ram_len > 0 && ram_off < ram_len {
                self.smc.mark_block(ram_off, compiled.byte_len, key);
            }
            if translated_region {
                self.mmu_pages.entry(pc >> 12).or_default().push(key);
            }

            self.parts.note(key, code_ptr, outgoing.iter().map(|o| o.target_key));
            self.blocks.insert(
                key,
                BlockMeta { pc, mode, phys_page: phys_page_base, code: code_ptr, outgoing },
            );
            let slot = dispatch_index(pc, mode);
            self.dispatch[slot] = DispatchEntry { pc, mode, code: code_ptr };
            self.stats.blocks_compiled += 1;
            Some(code_ptr)
        }

        /// Unlinks and drops all blocks that belonged to an evicted ring partition.
        fn handle_dropped_part(&mut self, dropped: Dropped) {
            // Remove incoming-link records emitted from inside the evicted partition.
            for target_key in &dropped.targets {
                if let Some(waiters) = self.incoming.get_mut(target_key) {
                    waiters.retain(|w| !dropped.contains(w.patch_addr));
                    if waiters.is_empty() {
                        self.incoming.remove(target_key);
                    }
                }
            }

            // Unlink callers outside the evicted partition that targeted evicted blocks.
            for &(key, code_ptr) in &dropped.blocks {
                if let Some(meta) = self.blocks.get(&key)
                    && meta.code == code_ptr
                {
                    let pc = meta.pc;
                    let mode = meta.mode;
                    self.blocks.remove(&key);
                    let slot = dispatch_index(pc, mode);
                    if self.dispatch[slot].code == code_ptr {
                        self.dispatch[slot] = DispatchEntry::empty(self.trampolines.uncompiled);
                    }
                    if let Some(waiters) = self.incoming.get(&key) {
                        for link in waiters {
                            if !dropped.contains(link.patch_addr) {
                                // SAFETY: No compiled code is running; `link.patch_addr` is
                                // outside the evicted partition and points to a live branch site.
                                unsafe {
                                    patch_direct_branch(
                                        &mut self.parts,
                                        link.patch_addr,
                                        link.fallback_addr,
                                    );
                                }
                            }
                        }
                    }
                } else if let Some(meta) = self.dormant_mmu.get(&key)
                    && meta.code == code_ptr
                {
                    self.dormant_mmu.remove(&key);
                }
            }
            if !self.mmu_pages.is_empty() {
                let blocks = &self.blocks;
                self.mmu_pages.retain(|_, keys| {
                    keys.retain(|k| blocks.contains_key(k));
                    !keys.is_empty()
                });
            }
        }

        /// Evicts a specific set of block keys (after SMC or DMA invalidation)
        /// and unlinks all direct jumps targeting them.
        fn evict_keys(&mut self, keys: &[u64]) {
            for &key in keys {
                self.dormant_mmu.remove(&key);
                let Some(meta) = self.blocks.remove(&key) else {
                    continue;
                };
                let page4k = meta.pc >> 12;
                if let Some(pkeys) = self.mmu_pages.get_mut(&page4k) {
                    pkeys.retain(|&k| k != key);
                    if pkeys.is_empty() {
                        self.mmu_pages.remove(&page4k);
                    }
                }
                let slot = dispatch_index(meta.pc, meta.mode);
                if self.dispatch[slot].code == meta.code {
                    self.dispatch[slot] = DispatchEntry::empty(self.trampolines.uncompiled);
                }

                // Unlink every caller jumping directly to this evicted block.
                if let Some(waiters) = self.incoming.get(&key) {
                    for link in waiters {
                        // SAFETY: No compiled code is running; `link.patch_addr` is a
                        // valid direct-branch site inside `self.parts`.
                        unsafe {
                            patch_direct_branch(
                                &mut self.parts,
                                link.patch_addr,
                                link.fallback_addr,
                            );
                        }
                    }
                }

                // Remove this evicted block's outgoing entries from targets' incoming lists.
                for out in &meta.outgoing {
                    if let Some(waiters) = self.incoming.get_mut(&out.target_key) {
                        waiters.retain(|w| w.patch_addr != out.patch_addr);
                        if waiters.is_empty() {
                            self.incoming.remove(&out.target_key);
                        }
                    }
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // Out-of-line Native Memory & `PREF` Helpers (`sysv64` on x86_64, `C` on aarch64)
    // -------------------------------------------------------------------------

    /// Copies live scalar registers from `ctx` into `cpu` before a bus call.
    #[inline]
    fn sync_in(ctx: &Sh4JitContext, cpu: &mut Sh4) {
        cpu.sr = ctx.sr;
        cpu.pr = ctx.pr;
        cpu.gbr = ctx.gbr;
        cpu.vbr = ctx.vbr;
        cpu.ssr = ctx.ssr;
        cpu.spc = ctx.spc;
        cpu.mach = ctx.mach;
        cpu.macl = ctx.macl;
        cpu.fpul = ctx.fpul;
        cpu.fpscr = ctx.fpscr;
        cpu.cycles = ctx.cycles;
    }

    /// Populates one direct-mapped 4 KiB inline software TLB entry after a successful
    /// P0/P3 Main RAM translation so subsequent virtual accesses run natively inline.
    /// Returns `Some(phys)` when the 4 KiB page resolved to Main RAM.
    #[inline]
    fn populate_soft_tlb(ctx: &mut Sh4JitContext, cpu: &Sh4, va: u32) -> Option<u32> {
        if !cpu.mmu.enabled()
            || ctx.ram_len == 0
            || va >= 0xE000_0000
            || (0x8000_0000..0xC000_0000).contains(&va)
            || (va & 0xFC00_0000) == 0x7C00_0000
        {
            return None;
        }
        let priv_mode = (cpu.sr & sr::MD) != 0;
        let (phys_page, can_write) = cpu.mmu.lookup_ram_page_4k(va, priv_mode)?;
        let off = phys_page.wrapping_sub(ctx.ram_base);
        if off < ctx.ram_len && ctx.ram_len - off >= 0x1000 {
            let slot = ((va >> 12) & SOFT_TLB_MASK) as usize;
            let tag = (va & 0xFFFF_F000) | ctx.tlb_key;
            // SAFETY: `soft_tlb_ptr` points to `Sh4Jit::soft_tlb` (length `SOFT_TLB_LEN = 4096`),
            // and `slot < SOFT_TLB_LEN`.
            unsafe {
                *ctx.soft_tlb_ptr.add(slot) = SoftTlbEntry {
                    read_tag: tag,
                    write_tag: if can_write { tag } else { 0 },
                    ram_off_page: off,
                    _pad: 0,
                };
            }
            return Some(phys_page | (va & 0xFFF));
        }
        None
    }

    /// Fast external IRL / interrupt check for non-on-chip bus writes and `PREF`.
    /// Avoids scanning on-chip TMU/DMAC/SCIF state on every VRAM/TA/AICA store.
    #[inline]
    fn check_external_irq<B: Bus>(ctx: &mut Sh4JitContext, cpu: &Sh4, bus: &B) -> u32 {
        let bus_ev = bus.next_event_cycle();
        if bus_ev > ctx.cycles && bus_ev < ctx.limit {
            ctx.limit = bus_ev;
        }
        let irl = bus.irl_level_at(ctx.cycles);
        if irl < 15 {
            ctx.irq_pending = 1;
            if (cpu.sr & sr::BL) == 0 {
                if (cpu.onchip.icr & 0x0080) == 0 {
                    if (15 - u32::from(irl)) > ((cpu.sr & sr::IMASK) >> 4) {
                        return 1;
                    }
                } else if let Some((prio, _)) = cpu.onchip.pending_interrupt(irl)
                    && prio > ((cpu.sr & sr::IMASK) >> 4)
                {
                    return 1;
                }
            }
        }
        0
    }

    /// Handles an [`forge_sh4::mmu::MmuFault`] inside an out-of-line helper.
    #[cold]
    fn handle_fault(
        ctx: &mut Sh4JitContext,
        cpu: &mut Sh4,
        fault: forge_sh4::mmu::MmuFault,
        fault_pc: u32,
    ) {
        cpu.raise_mmu_fault(fault, fault_pc);
        ctx.sr = cpu.sr;
        ctx.ssr = cpu.ssr;
        ctx.spc = cpu.spc;
        ctx.pc = cpu.pc;
        ctx.cycles = cpu.cycles;
    }

    /// Checks whether a slow-path write should return `1` (exit to Rust after op)
    /// so timers, interrupts, MMU/OCRAM/TLB changes, or true RAM SMC take effect.
    ///
    /// VRAM (`0x0400_0000..0x07FF_FFFF`), AICA RAM (`0x0080_0000..0x00FF_FFFF`),
    /// TA FIFO (`0x1000_0000..0x13FF_FFFF`), OCRAM, and non-code MMU P0/P3 RAM
    /// writes return `0` and stay inside native JIT code without exiting to Rust.
    #[inline]
    fn write_needs_exit<B: Bus>(
        ctx: &mut Sh4JitContext,
        cpu: &mut Sh4,
        bus: &B,
        va: u32,
        size: u32,
        known_phys: Option<u32>,
    ) -> u32 {
        // P4 on-chip/TLB/cache writes (`0xE400_0000..`) generally return to Rust so
        // MMUCR/CCR/TMU/INTC/DMAC changes take effect immediately.
        // Fast path: pure-data CCN registers (`PTEL`, `TTB`, `TEA`, `PTEA`, `QACR0`,
        // `QACR1`, and `PTEH` when `ASID` did not change) cannot alter active TLB
        // mappings or interrupts until `LDTLB` / `PREF`, so stay in native JIT code!
        if va >= 0xE400_0000 {
            if va >= 0xFF00_0000 {
                let off = va & 0x00FF_FFFF;
                if matches!(
                    off,
                    0x0000_0004
                        | 0x0000_0008
                        | 0x0000_000C
                        | 0x0000_0034
                        | 0x0000_0038
                        | 0x0000_003C
                ) {
                    return 0;
                }
                if off == 0x0000_0000 && u32::from(cpu.mmu.asid()) == (ctx.tlb_key & 0xFF) {
                    return 0;
                }
            }
            return 1;
        }
        // OCRAM (`0x7C00_0000..0x8000_0000`) never contains Main RAM code or MMIO.
        if (va & 0xFC00_0000) == 0x7C00_0000 && cpu.cache.ocram_enabled() {
            return 0;
        }

        if va < 0xE000_0000 {
            let phys = if let Some(p) = known_phys {
                p
            } else if cpu.mmu.enabled() {
                // Write just succeeded in `bus_write_*`, so translation is in UTLB.
                match cpu.translate_va(va, true) {
                    Ok(p) => p,
                    Err(_) => return 1,
                }
            } else {
                va & 0x1FFF_FFFF
            };
            if phys >= 0x1F00_0000 {
                return 1;
            }
            if ctx.ram_len > 0 {
                let off = phys.wrapping_sub(ctx.ram_base);
                if off < ctx.ram_len {
                    // Check L1 4 KiB code page before triggering an SMC exit!
                    let page = (off >> 12) as usize;
                    // SAFETY: `code_pages_ptr` points to `SmcBitmap::code_pages` (4097 bytes)
                    // and `off < ctx.ram_len <= 16 MiB`, so `page < 4096`.
                    let has_page = unsafe { *ctx.code_pages_ptr.add(page) != 0 };
                    if has_page {
                        ctx.smc_off = off;
                        ctx.smc_size = size;
                        return 1;
                    }
                    return 0;
                }
            }
        }

        check_external_irq(ctx, cpu, bus)
    }

    macro_rules! define_io_helpers {
        ($abi:literal) => {
            unsafe extern $abi fn read8_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                fault_pc: u32,
            ) -> u64 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_read_u8(bus, va) {
                    Ok(v) => {
                        populate_soft_tlb(ctx, cpu, va);
                        u64::from(i32::from(v as i8) as u32)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        1u64 << 32
                    }
                }
            }

            unsafe extern $abi fn read16_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                fault_pc: u32,
            ) -> u64 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_read_u16(bus, va) {
                    Ok(v) => {
                        populate_soft_tlb(ctx, cpu, va);
                        u64::from(i32::from(v as i16) as u32)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        1u64 << 32
                    }
                }
            }

            unsafe extern $abi fn read32_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                fault_pc: u32,
            ) -> u64 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_read_u32(bus, va) {
                    Ok(v) => {
                        populate_soft_tlb(ctx, cpu, va);
                        u64::from(v)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        1u64 << 32
                    }
                }
            }

            unsafe extern $abi fn read64_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                fault_pc: u32,
            ) -> u32 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_read_u64(bus, va) {
                    Ok(v) => {
                        populate_soft_tlb(ctx, cpu, va);
                        ctx.io_val64 = v;
                        0
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        1
                    }
                }
            }

            unsafe extern $abi fn write8_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                val: u64,
                fault_pc: u32,
            ) -> u32 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_write_u8(bus, va, val as u8) {
                    Ok(()) => {
                        ctx.sr = cpu.sr;
                        let known_phys = populate_soft_tlb(ctx, cpu, va);
                        write_needs_exit(ctx, cpu, bus, va, 1, known_phys)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        2
                    }
                }
            }

            unsafe extern $abi fn write16_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                val: u64,
                fault_pc: u32,
            ) -> u32 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_write_u16(bus, va, val as u16) {
                    Ok(()) => {
                        ctx.sr = cpu.sr;
                        let known_phys = populate_soft_tlb(ctx, cpu, va);
                        write_needs_exit(ctx, cpu, bus, va, 2, known_phys)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        2
                    }
                }
            }

            unsafe extern $abi fn write32_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                val: u64,
                fault_pc: u32,
            ) -> u32 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_write_u32(bus, va, val as u32) {
                    Ok(()) => {
                        ctx.sr = cpu.sr;
                        let known_phys = populate_soft_tlb(ctx, cpu, va);
                        write_needs_exit(ctx, cpu, bus, va, 4, known_phys)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        2
                    }
                }
            }

            unsafe extern $abi fn write64_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                va: u32,
                val: u64,
                fault_pc: u32,
            ) -> u32 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_write_u64(bus, va, val) {
                    Ok(()) => {
                        ctx.sr = cpu.sr;
                        let known_phys = populate_soft_tlb(ctx, cpu, va);
                        write_needs_exit(ctx, cpu, bus, va, 8, known_phys)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        2
                    }
                }
            }

            unsafe extern $abi fn pref_helper<B: Bus>(
                ctx_ptr: *mut Sh4JitContext,
                addr: u32,
                fault_pc: u32,
            ) -> u32 {
                // SAFETY: Called synchronously from compiled code while `ctx`, `cpu`, and `bus`
                // are exclusively borrowed by `Sh4Jit::run`.
                let (ctx, cpu, bus) = unsafe {
                    let ctx = &mut *ctx_ptr;
                    let cpu = &mut *ctx.cpu_ptr;
                    let bus = &mut *ctx.bus_ptr.cast::<B>();
                    (ctx, cpu, bus)
                };
                sync_in(ctx, cpu);
                match cpu.bus_pref(bus, addr) {
                    Ok(()) => {
                        // Check if the Store Queue burst targeted a compiled Main RAM page.
                        let phys = if cpu.mmu.enabled() {
                            let priv_mode = (cpu.sr & sr::MD) != 0;
                            cpu.mmu.translate_sq(addr, priv_mode).ok()
                        } else {
                            let qacr = if (addr & 0x20) == 0 {
                                cpu.cache.sq.qacr0
                            } else {
                                cpu.cache.sq.qacr1
                            };
                            Some(((qacr & 0x1C) << 24) | (addr & 0x03FF_FFE0))
                        };
                        if let Some(phys) = phys
                            && ctx.ram_len > 0
                        {
                            let off = phys.wrapping_sub(ctx.ram_base);
                            if off < ctx.ram_len {
                                let page = (off >> 12) as usize;
                                // SAFETY: `code_pages_ptr` points to `SmcBitmap::code_pages` (4097 bytes)
                                // and `off < ctx.ram_len <= 16 MiB`, so `page < 4096`.
                                let has_page = unsafe { *ctx.code_pages_ptr.add(page) != 0 };
                                if has_page {
                                    ctx.smc_off = off;
                                    ctx.smc_size = 32;
                                    return 1;
                                }
                            }
                        }
                        check_external_irq(ctx, cpu, bus)
                    }
                    Err(fault) => {
                        handle_fault(ctx, cpu, fault, fault_pc);
                        2
                    }
                }
            }
        };
    }

    #[cfg(target_arch = "x86_64")]
    define_io_helpers!("sysv64");
    #[cfg(target_arch = "aarch64")]
    define_io_helpers!("C");
}

// =============================================================================
// Fallback Stub for Other Architectures (Delegates to `forge-sh4` Interpreter)
// =============================================================================

#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
mod imp {
    use std::io;

    use forge_sh4::{Bus, Sh4};

    use crate::{JitDiff, JitStats};

    /// Fallback stub on unsupported host architectures delegating directly to [`Sh4::run`].
    pub struct Sh4Jit {
        stats: JitStats,
    }

    impl Sh4Jit {
        /// Returns an [`io::ErrorKind::Unsupported`] error on targets without a native backend.
        pub fn new() -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "SH-4 native JIT is implemented for x86_64 and aarch64 hosts only",
            ))
        }

        /// Returns zeroed stats on fallback targets.
        #[must_use]
        pub fn stats(&self) -> JitStats {
            self.stats
        }

        /// No-op on fallback targets.
        pub fn invalidate_range(&mut self, _phys: u32, _len: u32) {}

        /// No-op on fallback targets.
        pub fn invalidate_all(&mut self) {}

        /// Delegates execution to [`Sh4::run`].
        pub fn run<B: Bus>(&mut self, cpu: &mut Sh4, bus: &mut B, until: u64) -> u64 {
            let budget = until.saturating_sub(cpu.cycles);
            if budget == 0 {
                return 0;
            }
            self.stats.interp_fallbacks += 1;
            cpu.run(bus, budget)
        }

        /// Delegates execution to [`Sh4::run`].
        pub fn run_budget<B: Bus>(&mut self, cpu: &mut Sh4, bus: &mut B, budget: u64) -> u64 {
            self.stats.interp_fallbacks += 1;
            cpu.run(bus, budget)
        }

        /// Delegates execution to [`Sh4::run`] (always matches itself).
        pub fn run_checked<B: Bus + Clone>(
            &mut self,
            cpu: &mut Sh4,
            bus: &mut B,
            until: u64,
        ) -> Result<u64, JitDiff> {
            Ok(self.run(cpu, bus, until))
        }
    }
}

pub use imp::Sh4Jit;
