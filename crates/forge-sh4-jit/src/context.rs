//! Shared `#[repr(C, align(16))]` runtime context pinned in a callee-saved
//! register (`RBP` on `x86_64`, `X19` on `aarch64`) while executing compiled
//! native SH-4 blocks.

use forge_sh4::Sh4;

/// Size of the tagged direct-mapped dispatch table (`1 << 18` = 262,144 slots = 4 MiB).
pub const DISPATCH_LEN: usize = 1 << 18;
/// Index mask for dispatch lookup.
pub const DISPATCH_MASK: u32 = (DISPATCH_LEN as u32) - 1;
/// Size of the direct-mapped 4 KiB inline software TLB (`4,096` slots = 16 MiB VA coverage).
pub const SOFT_TLB_LEN: usize = 4096;
/// Slot index mask for inline software TLB lookup.
pub const SOFT_TLB_MASK: u32 = (SOFT_TLB_LEN as u32) - 1;

/// Direct-mapped 16-byte inline software TLB entry for 4K/64K/1M P0/P3 Main RAM pages.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SoftTlbEntry {
    /// Read hit tag: `(va & 0xFFFF_F000) | tlb_key`, or `0` if empty.
    pub read_tag: u32,
    /// Write hit tag: `(va & 0xFFFF_F000) | tlb_key` (only when writable & dirty), or `0`.
    pub write_tag: u32,
    /// Physical Main RAM page offset (`(phys & !0xFFF) - ram_base`, 4 KiB aligned).
    pub ram_off_page: u32,
    /// Padding to keep entry size 16 bytes (shift `<< 4`).
    pub _pad: u32,
}

/// Exit reasons written to [`Sh4JitContext::exit_reason`] before returning to Rust.
pub mod exit_reason {
    /// Cycle counter reached or passed `limit`.
    pub const LIMIT: u32 = 0;
    /// Branch/dispatch landed on a PC with no compiled block yet.
    pub const UNCOMPILED: u32 = 1;
    /// Instruction requires the interpreter (MMU enabled, `LDC SR`, `RTE`, `SLEEP`, `TRAPA`, etc.).
    pub const INTERP_STEP: u32 = 2;
    /// Compiled RAM store hit a 4 KiB page marked in L1 `code_pages`.
    pub const SMC: u32 = 3;
    /// An out-of-line I/O or `PREF` helper signaled a fault, interrupt, or code invalidation.
    pub const IO_EXIT: u32 = 4;
}

/// Tagged direct-mapped dispatch table entry (`16` bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct DispatchEntry {
    /// Guest virtual PC tag (`u32::MAX` = empty).
    pub pc: u32,
    /// Active compilation mode tag (`PR | SZ | FD | MD | AT | ASID`).
    pub mode: u32,
    /// Executable host code entry pointer.
    pub code: *const u8,
}

impl DispatchEntry {
    /// Sentinel empty entry redirecting straight to the uncompiled-block trampoline.
    #[inline]
    #[must_use]
    pub const fn empty(uncompiled_trampoline: *const u8) -> Self {
        Self { pc: u32::MAX, mode: u32::MAX, code: uncompiled_trampoline }
    }
}

/// Runtime execution context pinned in `RBP` (`x86_64`) or `X19` (`aarch64`)
/// across compiled native SH-4 blocks.
///
/// Hot fields sit within the first 128 bytes so `x86_64` uses compact `disp8`
/// encodings (`[rbp + off]`), and 16-byte alignment guarantees AArch64 `LDR Q`
/// unsigned-immediate loads of `xmm_*` constants never misalign.
#[repr(C, align(16))]
pub struct Sh4JitContext {
    // --- Hot pointers (0..80) ---
    /// Pointer to `Sh4::r[0]` (pinned in `R12`, 16 x `u32`).
    pub r_ptr: *mut u32,
    /// Pointer to `Sh4::fr[0]` (pinned in `RBX`, 16 x `u32`).
    pub fr_ptr: *mut u32,
    /// Pointer to `Sh4::xf[0]` (16 x `u32`).
    pub xf_ptr: *mut u32,
    /// Pointer to Main RAM slice base (pinned in `R13`, or null if empty).
    pub ram_ptr: *mut u8,
    /// Pointer to `SmcBitmap::code_pages` (1 byte per 4 KiB RAM page).
    pub code_pages_ptr: *const u8,
    /// Pointer to direct-mapped [`DispatchEntry`] table.
    pub dispatch_ptr: *const DispatchEntry,
    /// Host pointer to shared epilogue trampoline returning to Rust.
    pub exit_trampoline: *const u8,
    /// Host pointer to fast direct-mapped indirect PC dispatch stub.
    pub dispatch_stub: *const u8,
    /// Pointer to `Sh4::cache.sq.sq0[0]` (32 bytes).
    pub sq0_ptr: *mut u8,
    /// Pointer to `Sh4::cache.sq.sq1[0]` (32 bytes).
    pub sq1_ptr: *mut u8,

    // --- Hot cached SH-4 scalar registers (80..128) ---
    /// Cached `Sh4::sr`.
    pub sr: u32,
    /// Cached `Sh4::pr`.
    pub pr: u32,
    /// Cached `Sh4::gbr`.
    pub gbr: u32,
    /// Cached `Sh4::mach`.
    pub mach: u32,
    /// Cached `Sh4::macl`.
    pub macl: u32,
    /// Cached `Sh4::fpul`.
    pub fpul: u32,
    /// Cached `Sh4::fpscr`.
    pub fpscr: u32,
    /// Delay-slot branch latch (`T`, target PC, or `PR`).
    pub latch: u32,
    /// Current / exiting guest PC.
    pub pc: u32,
    /// Active compilation mode tag (`PR | SZ | FD | MD | AT | ASID`).
    pub mode: u32,
    /// Exit reason code (see [`exit_reason`]).
    pub exit_reason: u32,
    /// Physical RAM offset written when `exit_reason == SMC`.
    pub smc_off: u32,

    // --- Cycle & RAM metadata (128..168) ---
    /// Current 200 MHz SH-4 cycle counter (pinned in `R14`).
    pub cycles: u64,
    /// Execution slice deadline `min(until, onchip.next_event)` (pinned in `R15`).
    pub limit: u64,
    /// Physical base address of Main RAM (`0x0C00_0000` on Dreamcast).
    pub ram_base: u32,
    /// Length of Main RAM in bytes (`16 MiB` on Dreamcast; `0` disables fast RAM).
    pub ram_len: u32,
    /// Non-zero when out-of-line I/O or `PREF` requested immediate exit to Rust.
    pub io_exit_flag: u32,
    /// Store width (`1`, `2`, `4`, or `8`) for `exit_reason::SMC`.
    pub smc_size: u32,

    // --- Shared tables & out-of-line `extern "sysv64"` helper pointers ---
    /// Pointer to shared 65,536-entry `FSCA` `(sin_bits, cos_bits)` lookup table.
    pub fsca_table_ptr: *const (u32, u32),
    /// Pointer to `&mut Sh4` for out-of-line helpers.
    pub cpu_ptr: *mut Sh4,
    /// Type-erased `&mut B` pointer for out-of-line helpers.
    pub bus_ptr: *mut (),
    /// `extern "sysv64" fn(ctx, va, fault_pc) -> u64` (low 32 = val, high 32 != 0 on exit).
    pub read8_fn: *const u8,
    /// 16-bit read helper.
    pub read16_fn: *const u8,
    /// 32-bit read helper.
    pub read32_fn: *const u8,
    /// 64-bit read helper (writes result to `io_val64`, returns non-zero on exit).
    pub read64_fn: *const u8,
    /// `extern "sysv64" fn(ctx, va, val, fault_pc) -> u32` (non-zero on exit).
    pub write8_fn: *const u8,
    /// 16-bit write helper.
    pub write16_fn: *const u8,
    /// 32-bit write helper.
    pub write32_fn: *const u8,
    /// 64-bit write helper (`val` in `rdx`).
    pub write64_fn: *const u8,
    /// `extern "sysv64" fn(ctx, addr, fault_pc) -> u32` (`PREF` Store Queue burst helper).
    pub pref_fn: *const u8,
    /// Scratch slot for 64-bit read helper return value.
    pub io_val64: u64,
    /// Pointer to `Sh4::r_bank[0]` (8 x `u32`).
    pub r_bank_ptr: *mut u32,
    /// Pointer to `SmcBitmap::halfword_bitmap` (1 bit per 16-bit RAM halfword) for inline L2 SMC check.
    pub halfword_bitmap_ptr: *const u64,
    /// Non-zero when any external IRL or on-chip interrupt is currently pending.
    pub irq_pending: u32,
    /// Scratch slot preserving virtual address across slow-path pre-decrement stores.
    pub saved_va: u32,
    /// Pointer to direct-mapped 4,096-entry [`SoftTlbEntry`] array for inline MMU fast path.
    pub soft_tlb_ptr: *mut SoftTlbEntry,
    /// Pointer to `Sh4::cache.ocram[0]` (8 KiB Operand Cache RAM) for inline OCRAM fast path.
    pub ocram_ptr: *mut u8,
    /// Active soft-TLB tag key: `asid | (priv << 8) | (sv << 9) | (1 << 10)` (never 0).
    pub tlb_key: u32,
    /// Set to `1` by slow-path read helpers so JIT idle-loop skip only fires on pure RAM loops.
    pub spin_io_flag: u32,
    /// Cached `Sh4::vbr`.
    pub vbr: u32,
    /// Cached `Sh4::ssr`.
    pub ssr: u32,
    /// Cached `Sh4::spc`.
    pub spc: u32,
    /// Explicit padding to keep SIMD constant arrays 16-byte aligned (offset 336).
    pub _pad_sys: [u32; 3],
    /// Packed SIMD constant `[0x7F80_0000; 4]` (exponent mask).
    pub xmm_exp_mask: [u32; 4],
    /// Packed SIMD constant `[0x8000_0000; 4]` (sign mask).
    pub xmm_sign_mask: [u32; 4],
    /// Packed SIMD constant `[0x7FFF_FFFF; 4]` (abs mask).
    pub xmm_abs_mask: [u32; 4],
    /// Packed SIMD constant `[QNAN_F32; 4]`.
    pub xmm_qnan_f32: [u32; 4],
}

const _: () = assert!(core::mem::offset_of!(Sh4JitContext, xmm_exp_mask) % 16 == 0);
const _: () = assert!(core::mem::offset_of!(Sh4JitContext, xmm_sign_mask) % 16 == 0);
const _: () = assert!(core::mem::offset_of!(Sh4JitContext, xmm_abs_mask) % 16 == 0);
const _: () = assert!(core::mem::offset_of!(Sh4JitContext, xmm_qnan_f32) % 16 == 0);

impl Default for Sh4JitContext {
    fn default() -> Self {
        Self {
            r_ptr: core::ptr::null_mut(),
            fr_ptr: core::ptr::null_mut(),
            xf_ptr: core::ptr::null_mut(),
            ram_ptr: core::ptr::null_mut(),
            code_pages_ptr: core::ptr::null(),
            dispatch_ptr: core::ptr::null(),
            exit_trampoline: core::ptr::null(),
            dispatch_stub: core::ptr::null(),
            sq0_ptr: core::ptr::null_mut(),
            sq1_ptr: core::ptr::null_mut(),
            sr: 0,
            pr: 0,
            gbr: 0,
            mach: 0,
            macl: 0,
            fpul: 0,
            fpscr: 0,
            latch: 0,
            pc: 0,
            mode: 0,
            exit_reason: 0,
            smc_off: 0,
            cycles: 0,
            limit: 0,
            ram_base: 0,
            ram_len: 0,
            io_exit_flag: 0,
            smc_size: 0,
            fsca_table_ptr: forge_sh4::fpu::fsca_table().as_ptr(),
            cpu_ptr: core::ptr::null_mut(),
            bus_ptr: core::ptr::null_mut(),
            read8_fn: core::ptr::null(),
            read16_fn: core::ptr::null(),
            read32_fn: core::ptr::null(),
            read64_fn: core::ptr::null(),
            write8_fn: core::ptr::null(),
            write16_fn: core::ptr::null(),
            write32_fn: core::ptr::null(),
            write64_fn: core::ptr::null(),
            pref_fn: core::ptr::null(),
            io_val64: 0,
            r_bank_ptr: core::ptr::null_mut(),
            halfword_bitmap_ptr: core::ptr::null(),
            irq_pending: 0,
            saved_va: 0,
            soft_tlb_ptr: core::ptr::null_mut(),
            ocram_ptr: core::ptr::null_mut(),
            tlb_key: 1 << 10,
            spin_io_flag: 0,
            vbr: 0,
            ssr: 0,
            spc: 0,
            _pad_sys: [0; 3],
            xmm_exp_mask: [0x7F80_0000; 4],
            xmm_sign_mask: [0x8000_0000; 4],
            xmm_abs_mask: [0x7FFF_FFFF; 4],
            xmm_qnan_f32: [forge_sh4::fpu::QNAN_F32; 4],
        }
    }
}
