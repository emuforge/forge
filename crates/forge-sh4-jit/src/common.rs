//! Shared target-independent compiler configuration, branch classification,
//! and exact idle-loop analysis used by both the `x86_64` and `aarch64` SH-4
//! JIT backends.

#![forbid(unsafe_code)]

/// Maximum SH-4 instructions compiled into a single native basic block.
pub const MAX_BLOCK_INSNS: usize = 64;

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
    /// Maximum instructions to compile in this block (`<= MAX_BLOCK_INSNS`).
    pub max_insns: usize,
}

/// Patchable direct-branch site emitted inside a compiled block.
#[derive(Clone, Copy, Debug)]
pub struct JmpPatch {
    /// Byte offset of the patchable branch (`jmp rel32` on x86-64, `b imm26` on AArch64).
    pub patch_off: usize,
    /// Byte offset of the uncompiled fallback stub inside the same block.
    pub fallback_off: usize,
    /// Guest virtual PC targeted by this static branch.
    pub target_pc: u32,
}

/// Finalized machine code and metadata for one compiled SH-4 basic block.
pub struct CompiledBlock {
    /// Emitted host machine code bytes.
    pub code: Vec<u8>,
    /// Guest byte span covered by this block (`end_pc - start_pc`, for SMC tracking).
    pub byte_len: u32,
    /// Outgoing patchable static branch sites for direct block chaining.
    pub patches: Vec<JmpPatch>,
}

/// Classified SH-4 branch instruction kinds.
#[derive(Clone, Copy)]
pub enum BranchKind {
    /// `BT` / `BF` (no delay slot).
    CondNoSlot { on_true: bool, target: u32 },
    /// `BT/S` / `BF/S` (delayed conditional branch).
    CondSlot { on_true: bool, target: u32 },
    /// `BRA` / `BSR` (delayed static unconditional branch).
    StaticSlot { target: u32, sets_pr: bool },
    /// `JMP` / `JSR` / `BRAF` / `BSRF` (delayed register-indirect branch).
    RegSlot { rn: u8, base: u32, sets_pr: bool },
    /// `RTS` (delayed return to `PR`).
    Rts,
}

/// Classifies an SH-4 instruction word as a branch if applicable.
#[must_use]
pub fn classify_branch(op: u16, pc: u32) -> Option<BranchKind> {
    let hi = op >> 12;
    let n = ((op >> 8) & 15) as u8;
    let m = ((op >> 4) & 15) as u8;
    let i8s = i32::from(op as i8) as u32;
    let d12 = ((i32::from(op) << 20) >> 19) as u32;
    let b8 = pc.wrapping_add(4).wrapping_add(i8s << 1);
    let b12 = pc.wrapping_add(4).wrapping_add(d12);

    match hi {
        0x0 => match op & 15 {
            0x3 => match m {
                0x0 => Some(BranchKind::RegSlot { rn: n, base: pc.wrapping_add(4), sets_pr: true }),
                0x2 => {
                    Some(BranchKind::RegSlot { rn: n, base: pc.wrapping_add(4), sets_pr: false })
                }
                _ => None,
            },
            0xB if ((op >> 4) & 0xFF) == 0 => Some(BranchKind::Rts),
            _ => None,
        },
        0x4 => match op & 0xFF {
            0x0B => Some(BranchKind::RegSlot { rn: n, base: 0, sets_pr: true }),
            0x2B => Some(BranchKind::RegSlot { rn: n, base: 0, sets_pr: false }),
            _ => None,
        },
        0x8 => match n {
            0x9 => Some(BranchKind::CondNoSlot { on_true: true, target: b8 }),
            0xB => Some(BranchKind::CondNoSlot { on_true: false, target: b8 }),
            0xD => Some(BranchKind::CondSlot { on_true: true, target: b8 }),
            0xF => Some(BranchKind::CondSlot { on_true: false, target: b8 }),
            _ => None,
        },
        0xA => Some(BranchKind::StaticSlot { target: b12, sets_pr: false }),
        0xB => Some(BranchKind::StaticSlot { target: b12, sets_pr: true }),
        _ => None,
    }
}

/// Returns `true` if `op` is illegal inside an SH-4 branch delay slot.
#[must_use]
pub fn is_slot_prohibited(op: u16) -> bool {
    let hi = op >> 12;
    let n = (op >> 8) & 15;
    if matches!(hi, 0x9 | 0xA | 0xB | 0xD) {
        return true;
    }
    if hi == 0x8 && matches!(n, 0x9 | 0xB | 0xD | 0xF) {
        return true;
    }
    if hi == 0xC && matches!(n, 0x3 | 0x7) {
        return true; // TRAPA / MOVA
    }
    if hi == 0x0 {
        let low = op & 15;
        if low == 0x3 && matches!((op >> 4) & 15, 0x0 | 0x2) {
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
#[must_use]
pub fn classify_spin_op(op: u16) -> Option<(u16, u16, bool, bool)> {
    let n = (op >> 8) & 15;
    let m = (op >> 4) & 15;
    let rn = 1u16 << n;
    let rm = 1u16 << m;
    match op >> 12 {
        0x0 => match op & 15 {
            0x0 if op == 0x0000 => Some((0, 0, false, false)), // SH7091 0x0000 no-op
            0x8 if ((op >> 4) & 0xFF) <= 1 => Some((0, 0, false, true)), // CLRT / SETT
            0x9 if ((op >> 4) & 0xFF) == 0 => Some((0, 0, false, false)), // NOP
            0xC..=0xE => Some((1 | rm, rn, false, false)),     // MOV.{B,W,L} @(R0,Rm), Rn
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
