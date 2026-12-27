//! Pure-Rust, zero-unsafe AArch64 + AdvSIMD (NEON) machine-code assembler for `forge-sh4-jit`.
//!
//! Emits little-endian 32-bit ARMv8-A instructions with single-pass forward/backward
//! label fixups and patchable 4-byte `B imm26` (`+/-128 MiB`) direct block chaining.
//! Targets macOS Apple Silicon (`MAP_JIT`), Android ARM64, Linux AArch64, and Windows ARM64.
//!
//! Note: `X18` is intentionally excluded from scratch allocation because it is a
//! reserved platform register on Apple Darwin (macOS/iOS) and Windows ARM64.

#![forbid(unsafe_code)]
#![allow(dead_code)]

/// ARMv8-A `NOP` instruction (`HINT #0`).
pub const NOP: u32 = 0xD503_201F;

/// AArch64 general-purpose register (`0..=31`).
///
/// Encoding `31` represents `SP` in base/stack/add-imm instructions and `XZR`/`WZR`
/// in register ALU, `MOVZ`/`MOVK`, and compare instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reg {
    X0 = 0,
    X1 = 1,
    X2 = 2,
    X3 = 3,
    X4 = 4,
    X5 = 5,
    X6 = 6,
    X7 = 7,
    X8 = 8,
    X9 = 9,
    X10 = 10,
    X11 = 11,
    X12 = 12,
    X13 = 13,
    X14 = 14,
    X15 = 15,
    X16 = 16,
    X17 = 17,
    X19 = 19,
    X20 = 20,
    X21 = 21,
    X22 = 22,
    X23 = 23,
    X24 = 24,
    X25 = 25,
    X26 = 26,
    X27 = 27,
    X28 = 28,
    X29 = 29,
    X30 = 30,
    SpZr = 31,
}

impl Reg {
    /// Frame pointer (`X29`).
    pub const FP: Self = Self::X29;
    /// Link register (`X30`).
    pub const LR: Self = Self::X30;
    /// Stack pointer (`SP`, encoding `31`).
    pub const SP: Self = Self::SpZr;
    /// Zero register (`XZR`/`WZR`, encoding `31`).
    pub const ZR: Self = Self::SpZr;

    #[inline]
    pub const fn enc(self) -> u32 {
        self as u32
    }
}

/// AArch64 128-bit NEON / scalar FP register (`V0..=V31`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum VReg {
    V0 = 0,
    V1 = 1,
    V2 = 2,
    V3 = 3,
    V4 = 4,
    V5 = 5,
    V6 = 6,
    V7 = 7,
    V8 = 8,
    V9 = 9,
    V10 = 10,
    V11 = 11,
    V12 = 12,
    V13 = 13,
    V14 = 14,
    V15 = 15,
    V16 = 16,
    V17 = 17,
    V18 = 18,
    V19 = 19,
    V20 = 20,
    V21 = 21,
    V22 = 22,
    V23 = 23,
    V24 = 24,
    V25 = 25,
    V26 = 26,
    V27 = 27,
    V28 = 28,
    V29 = 29,
    V30 = 30,
    V31 = 31,
}

impl VReg {
    #[inline]
    pub const fn enc(self) -> u32 {
        self as u32
    }
}

/// AArch64 condition codes (`0x0..=0xD`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cond {
    /// Equal (`Z == 1`).
    Eq = 0x0,
    /// Not equal (`Z == 0`).
    Ne = 0x1,
    /// Carry set / unsigned `>=` (`C == 1`).
    Cs = 0x2,
    /// Carry clear / unsigned `<` (`C == 0`).
    Cc = 0x3,
    /// Minus / negative (`N == 1`).
    Mi = 0x4,
    /// Plus / non-negative (`N == 0`).
    Pl = 0x5,
    /// Overflow set / FP unordered (`V == 1`).
    Vs = 0x6,
    /// Overflow clear / FP ordered (`V == 0`).
    Vc = 0x7,
    /// Unsigned `>` (`C == 1 && Z == 0`).
    Hi = 0x8,
    /// Unsigned `<=` (`!(C == 1 && Z == 0)`).
    Ls = 0x9,
    /// Signed `>=` (`N == V`).
    Ge = 0xA,
    /// Signed `<` (`N != V`).
    Lt = 0xB,
    /// Signed `>` (`Z == 0 && N == V`).
    Gt = 0xC,
    /// Signed `<=` (`!(Z == 0 && N == V)`).
    Le = 0xD,
}

impl Cond {
    /// Unsigned `>=` alias.
    pub const HS: Self = Self::Cs;
    /// Unsigned `<` alias.
    pub const LO: Self = Self::Cc;

    /// Returns the logical inverse of this condition code.
    #[inline]
    #[must_use]
    pub const fn invert(self) -> Self {
        match self {
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
            Self::Cs => Self::Cc,
            Self::Cc => Self::Cs,
            Self::Mi => Self::Pl,
            Self::Pl => Self::Mi,
            Self::Vs => Self::Vc,
            Self::Vc => Self::Vs,
            Self::Hi => Self::Ls,
            Self::Ls => Self::Hi,
            Self::Ge => Self::Lt,
            Self::Lt => Self::Ge,
            Self::Gt => Self::Le,
            Self::Le => Self::Gt,
        }
    }

    #[inline]
    pub const fn enc(self) -> u32 {
        self as u32
    }
}

/// Symbolic branch label inside an [`AsmA64`] buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

#[derive(Clone, Copy)]
enum FixupKind {
    /// `B imm26` (bits 25:0)
    B26,
    /// `B.cond` / `CBZ` / `CBNZ` (imm19 in bits 23:5)
    Imm19,
    /// `TBZ` / `TBNZ` (imm14 in bits 18:5)
    Imm14,
}

#[derive(Clone, Copy)]
struct Fixup {
    word_idx: usize,
    label: Label,
    kind: FixupKind,
}

/// Patchable 4-byte `B imm26` direct-branch site emitted by the AArch64 backend.
#[derive(Clone, Copy, Debug)]
pub struct JmpPatchA64 {
    /// Byte offset of the 4-byte `B imm26` instruction within the compiled block.
    pub patch_off: usize,
    /// Byte offset of the uncompiled fallback stub inside the same block.
    pub fallback_off: usize,
    /// Guest virtual PC targeted by this static branch.
    pub target_pc: u32,
}

/// Encodes a 4-byte AArch64 `B imm26` from executable address `from` to `to`.
///
/// Returns `None` if either address is not 4-byte aligned or displacement exceeds `+/-128 MiB`.
#[must_use]
pub fn encode_b_rel26(from: *const u8, to: *const u8) -> Option<[u8; 4]> {
    let diff = (to as isize).checked_sub(from as isize)?;
    if (diff & 3) != 0 {
        return None;
    }
    let imm26 = diff >> 2;
    if !(-(1 << 25)..(1 << 25)).contains(&imm26) {
        return None;
    }
    let word = 0x1400_0000u32 | ((imm26 as u32) & 0x03FF_FFFF);
    Some(word.to_le_bytes())
}

/// Compact 1-pass AArch64 + NEON instruction assembler.
pub struct AsmA64 {
    words: Vec<u32>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
}

impl Default for AsmA64 {
    fn default() -> Self {
        Self::new()
    }
}

impl AsmA64 {
    /// Creates an empty AArch64 assembler buffer.
    #[must_use]
    pub fn new() -> Self {
        Self { words: Vec::with_capacity(256), labels: Vec::new(), fixups: Vec::new() }
    }

    /// Current byte length of emitted code.
    #[inline]
    #[must_use]
    pub fn byte_len(&self) -> usize {
        self.words.len() * 4
    }

    /// Current instruction word count.
    #[inline]
    #[must_use]
    pub fn word_len(&self) -> usize {
        self.words.len()
    }

    /// Truncates emitted code back to `word_len` (for rolling back failed delay slots).
    pub fn truncate_words(&mut self, word_len: usize) {
        self.words.truncate(word_len);
        self.fixups.retain(|f| f.word_idx < word_len);
    }

    /// Allocates an unbound label.
    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    /// Binds `label` to the current word position.
    pub fn bind(&mut self, label: Label) {
        debug_assert!(self.labels[label.0].is_none(), "label bound twice");
        self.labels[label.0] = Some(self.words.len());
    }

    /// Resolves all label fixups and returns the finalized little-endian machine code bytes.
    pub fn finish(mut self) -> Vec<u8> {
        for f in &self.fixups {
            let target = self.labels[f.label.0].expect("unbound AArch64 label");
            let rel = (target as isize) - (f.word_idx as isize);
            let word = &mut self.words[f.word_idx];
            match f.kind {
                FixupKind::B26 => {
                    assert!(
                        (-(1 << 25)..(1 << 25)).contains(&rel),
                        "AArch64 B26 out of range: {rel}"
                    );
                    *word = (*word & 0xFC00_0000) | ((rel as u32) & 0x03FF_FFFF);
                }
                FixupKind::Imm19 => {
                    assert!(
                        (-(1 << 18)..(1 << 18)).contains(&rel),
                        "AArch64 Imm19 out of range: {rel}"
                    );
                    *word = (*word & 0xFF00_001F) | (((rel as u32) & 0x0007_FFFF) << 5);
                }
                FixupKind::Imm14 => {
                    assert!(
                        (-(1 << 13)..(1 << 13)).contains(&rel),
                        "AArch64 Imm14 out of range: {rel}"
                    );
                    *word = (*word & 0xFFF8_001F) | (((rel as u32) & 0x3FFF) << 5);
                }
            }
        }
        let mut out = Vec::with_capacity(self.words.len() * 4);
        for &w in &self.words {
            out.extend_from_slice(&w.to_le_bytes());
        }
        out
    }

    #[inline]
    pub fn emit(&mut self, word: u32) {
        self.words.push(word);
    }

    // -------------------------------------------------------------------------
    // Control Flow & Branches
    // -------------------------------------------------------------------------

    pub fn nop(&mut self) {
        self.emit(NOP);
    }

    pub fn ret(&mut self) {
        self.emit(0xD65F_03C0);
    }

    pub fn br(&mut self, rn: Reg) {
        self.emit(0xD61F_0000 | (rn.enc() << 5));
    }

    pub fn blr(&mut self, rn: Reg) {
        self.emit(0xD63F_0000 | (rn.enc() << 5));
    }

    pub fn b(&mut self, label: Label) {
        let idx = self.words.len();
        self.emit(0x1400_0000);
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::B26 });
    }

    /// Emits a patchable 4-byte `B label`, returning its byte offset.
    pub fn b_patchable(&mut self, label: Label) -> usize {
        let off = self.byte_len();
        self.b(label);
        off
    }

    pub fn b_cond(&mut self, cond: Cond, label: Label) {
        let idx = self.words.len();
        self.emit(0x5400_0000 | cond.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm19 });
    }

    pub fn cbz32(&mut self, rt: Reg, label: Label) {
        let idx = self.words.len();
        self.emit(0x3400_0000 | rt.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm19 });
    }

    pub fn cbnz32(&mut self, rt: Reg, label: Label) {
        let idx = self.words.len();
        self.emit(0x3500_0000 | rt.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm19 });
    }

    pub fn cbz64(&mut self, rt: Reg, label: Label) {
        let idx = self.words.len();
        self.emit(0xB400_0000 | rt.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm19 });
    }

    pub fn cbnz64(&mut self, rt: Reg, label: Label) {
        let idx = self.words.len();
        self.emit(0xB500_0000 | rt.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm19 });
    }

    pub fn tbz(&mut self, rt: Reg, bit: u8, label: Label) {
        let idx = self.words.len();
        let b5 = u32::from((bit >> 5) & 1);
        let b40 = u32::from(bit & 31);
        self.emit(0x3600_0000 | (b5 << 31) | (b40 << 19) | rt.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm14 });
    }

    pub fn tbnz(&mut self, rt: Reg, bit: u8, label: Label) {
        let idx = self.words.len();
        let b5 = u32::from((bit >> 5) & 1);
        let b40 = u32::from(bit & 31);
        self.emit(0x3700_0000 | (b5 << 31) | (b40 << 19) | rt.enc());
        self.fixups.push(Fixup { word_idx: idx, label, kind: FixupKind::Imm14 });
    }

    // -------------------------------------------------------------------------
    // Move & Materialize Constants
    // -------------------------------------------------------------------------

    pub fn mov32(&mut self, rd: Reg, rm: Reg) {
        // ORR Wd, WZR, Wm
        self.orr32(rd, Reg::ZR, rm);
    }

    pub fn mov64(&mut self, rd: Reg, rm: Reg) {
        // ORR Xd, XZR, Xm (note: does not handle SP; use add64_imm for SP)
        self.orr64(rd, Reg::ZR, rm);
    }

    pub fn movz32(&mut self, rd: Reg, imm16: u16, shift16: u8) {
        debug_assert!(shift16 <= 1);
        self.emit(0x5280_0000 | (u32::from(shift16) << 21) | (u32::from(imm16) << 5) | rd.enc());
    }

    pub fn movk32(&mut self, rd: Reg, imm16: u16, shift16: u8) {
        debug_assert!(shift16 <= 1);
        self.emit(0x7280_0000 | (u32::from(shift16) << 21) | (u32::from(imm16) << 5) | rd.enc());
    }

    pub fn movn32(&mut self, rd: Reg, imm16: u16, shift16: u8) {
        debug_assert!(shift16 <= 1);
        self.emit(0x1280_0000 | (u32::from(shift16) << 21) | (u32::from(imm16) << 5) | rd.enc());
    }

    pub fn movz64(&mut self, rd: Reg, imm16: u16, shift16: u8) {
        debug_assert!(shift16 <= 3);
        self.emit(0xD280_0000 | (u32::from(shift16) << 21) | (u32::from(imm16) << 5) | rd.enc());
    }

    pub fn movk64(&mut self, rd: Reg, imm16: u16, shift16: u8) {
        debug_assert!(shift16 <= 3);
        self.emit(0xF280_0000 | (u32::from(shift16) << 21) | (u32::from(imm16) << 5) | rd.enc());
    }

    /// Materializes an arbitrary 32-bit immediate into `Wd` (zero-extending `Xd`).
    pub fn mov_imm32(&mut self, rd: Reg, val: u32) {
        let lo = (val & 0xFFFF) as u16;
        let hi = (val >> 16) as u16;
        if hi == 0 {
            self.movz32(rd, lo, 0);
        } else if lo == 0 {
            self.movz32(rd, hi, 1);
        } else if hi == 0xFFFF {
            self.movn32(rd, !lo, 0);
        } else if lo == 0xFFFF {
            self.movn32(rd, !hi, 1);
        } else {
            self.movz32(rd, lo, 0);
            self.movk32(rd, hi, 1);
        }
    }

    /// Materializes an arbitrary 64-bit immediate into `Xd`.
    pub fn mov_imm64(&mut self, rd: Reg, val: u64) {
        if val <= u64::from(u32::MAX) {
            self.mov_imm32(rd, val as u32);
            return;
        }
        let mut first = true;
        for i in 0..4u8 {
            let chunk = ((val >> (i * 16)) & 0xFFFF) as u16;
            if chunk != 0 || (first && i == 3) {
                if first {
                    self.movz64(rd, chunk, i);
                    first = false;
                } else {
                    self.movk64(rd, chunk, i);
                }
            }
        }
    }

    // -------------------------------------------------------------------------
    // 32-bit & 64-bit Integer ALU
    // -------------------------------------------------------------------------

    pub fn add32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x0B00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn adds32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x2B00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn sub32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x4B00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn subs32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x6B00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn adcs32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x3A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn sbcs32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x7A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn add64(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x8B00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn add64_lsl(&mut self, rd: Reg, rn: Reg, rm: Reg, shift: u8) {
        debug_assert!(shift < 64);
        self.emit(
            0x8B00_0000 | (rm.enc() << 16) | (u32::from(shift) << 10) | (rn.enc() << 5) | rd.enc(),
        );
    }

    pub fn subs64(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xEB00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn add32_imm(&mut self, rd: Reg, rn: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit(0x1100_0000 | (u32::from(imm12) << 10) | (rn.enc() << 5) | rd.enc());
    }

    pub fn adds32_imm(&mut self, rd: Reg, rn: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit(0x3100_0000 | (u32::from(imm12) << 10) | (rn.enc() << 5) | rd.enc());
    }

    pub fn sub32_imm(&mut self, rd: Reg, rn: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit(0x5100_0000 | (u32::from(imm12) << 10) | (rn.enc() << 5) | rd.enc());
    }

    pub fn subs32_imm(&mut self, rd: Reg, rn: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit(0x7100_0000 | (u32::from(imm12) << 10) | (rn.enc() << 5) | rd.enc());
    }

    pub fn add64_imm(&mut self, rd: Reg, rn: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit(0x9100_0000 | (u32::from(imm12) << 10) | (rn.enc() << 5) | rd.enc());
    }

    pub fn sub64_imm(&mut self, rd: Reg, rn: Reg, imm12: u16) {
        debug_assert!(imm12 < 4096);
        self.emit(0xD100_0000 | (u32::from(imm12) << 10) | (rn.enc() << 5) | rd.enc());
    }

    /// Adds a signed 32-bit immediate to `Wn` into `Wd` using `tmp` if out of 12-bit range.
    pub fn add32_simm(&mut self, rd: Reg, rn: Reg, imm: i32, tmp: Reg) {
        if imm == 0 {
            if rd != rn {
                self.mov32(rd, rn);
            }
        } else if (0..4096).contains(&imm) {
            self.add32_imm(rd, rn, imm as u16);
        } else if (-4095..0).contains(&imm) {
            self.sub32_imm(rd, rn, (-imm) as u16);
        } else {
            self.mov_imm32(tmp, imm as u32);
            self.add32(rd, rn, tmp);
        }
    }

    /// Adds an unsigned 32-bit delta to 64-bit `Xn` into `Xd` using `tmp` if >= 4096.
    pub fn add64_u32(&mut self, rd: Reg, rn: Reg, delta: u32, tmp: Reg) {
        if delta == 0 {
            if rd != rn {
                self.mov64(rd, rn);
            }
        } else if delta < 4096 {
            self.add64_imm(rd, rn, delta as u16);
        } else {
            self.mov_imm32(tmp, delta);
            self.add64(rd, rn, tmp);
        }
    }

    pub fn neg32(&mut self, rd: Reg, rm: Reg) {
        self.sub32(rd, Reg::ZR, rm);
    }

    pub fn cmp32(&mut self, rn: Reg, rm: Reg) {
        self.subs32(Reg::ZR, rn, rm);
    }

    pub fn cmp32_imm(&mut self, rn: Reg, imm12: u16) {
        self.subs32_imm(Reg::ZR, rn, imm12);
    }

    pub fn cmp64(&mut self, rn: Reg, rm: Reg) {
        self.subs64(Reg::ZR, rn, rm);
    }

    pub fn and32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x0A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn and64(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x8A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn ands32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x6A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn ands64(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xEA00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn tst32(&mut self, rn: Reg, rm: Reg) {
        self.ands32(Reg::ZR, rn, rm);
    }

    pub fn tst64(&mut self, rn: Reg, rm: Reg) {
        self.ands64(Reg::ZR, rn, rm);
    }

    pub fn bic32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x0A20_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn orr32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x2A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn orr64(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0xAA00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn eor32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x4A00_0000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn mvn32(&mut self, rd: Reg, rm: Reg) {
        // ORN Wd, WZR, Wm
        self.emit(0x2A20_0000 | (rm.enc() << 16) | (Reg::ZR.enc() << 5) | rd.enc());
    }

    // --- Multiply ---

    pub fn mul32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        // MADD Wd, Wn, Wm, WZR
        self.emit(0x1B00_7C00 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn smull(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        // SMADDL Xd, Wn, Wm, XZR
        self.emit(0x9B20_7C00 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn umull(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        // UMADDL Xd, Wn, Wm, XZR
        self.emit(0x9BA0_7C00 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    // --- Shifts, Rotates, Bitfields, Sign/Zero Extends, Byte Swaps ---

    pub fn lslv32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x1AC0_2000 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn lsrv32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x1AC0_2400 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn asrv32(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x1AC0_2800 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn lsrv64(&mut self, rd: Reg, rn: Reg, rm: Reg) {
        self.emit(0x9AC0_2400 | (rm.enc() << 16) | (rn.enc() << 5) | rd.enc());
    }

    pub fn ubfm32(&mut self, rd: Reg, rn: Reg, immr: u8, imms: u8) {
        self.emit(
            0x5300_0000
                | (u32::from(immr & 31) << 16)
                | (u32::from(imms & 31) << 10)
                | (rn.enc() << 5)
                | rd.enc(),
        );
    }

    pub fn sbfm32(&mut self, rd: Reg, rn: Reg, immr: u8, imms: u8) {
        self.emit(
            0x1300_0000
                | (u32::from(immr & 31) << 16)
                | (u32::from(imms & 31) << 10)
                | (rn.enc() << 5)
                | rd.enc(),
        );
    }

    pub fn bfm32(&mut self, rd: Reg, rn: Reg, immr: u8, imms: u8) {
        self.emit(
            0x3300_0000
                | (u32::from(immr & 31) << 16)
                | (u32::from(imms & 31) << 10)
                | (rn.enc() << 5)
                | rd.enc(),
        );
    }

    pub fn ubfm64(&mut self, rd: Reg, rn: Reg, immr: u8, imms: u8) {
        self.emit(
            0xD340_0000
                | (u32::from(immr & 63) << 16)
                | (u32::from(imms & 63) << 10)
                | (rn.enc() << 5)
                | rd.enc(),
        );
    }

    pub fn lsl32_imm(&mut self, rd: Reg, rn: Reg, shift: u8) {
        debug_assert!(shift < 32);
        if shift == 0 {
            if rd != rn {
                self.mov32(rd, rn);
            }
        } else {
            self.ubfm32(rd, rn, 32 - shift, 31 - shift);
        }
    }

    pub fn lsr32_imm(&mut self, rd: Reg, rn: Reg, shift: u8) {
        debug_assert!(shift < 32);
        if shift == 0 {
            if rd != rn {
                self.mov32(rd, rn);
            }
        } else {
            self.ubfm32(rd, rn, shift, 31);
        }
    }

    pub fn asr32_imm(&mut self, rd: Reg, rn: Reg, shift: u8) {
        debug_assert!(shift < 32);
        if shift == 0 {
            if rd != rn {
                self.mov32(rd, rn);
            }
        } else {
            self.sbfm32(rd, rn, shift, 31);
        }
    }

    pub fn lsl64_imm(&mut self, rd: Reg, rn: Reg, shift: u8) {
        debug_assert!(shift < 64);
        if shift == 0 {
            if rd != rn {
                self.mov64(rd, rn);
            }
        } else {
            self.ubfm64(rd, rn, 64 - shift, 63 - shift);
        }
    }

    pub fn lsr64_imm(&mut self, rd: Reg, rn: Reg, shift: u8) {
        debug_assert!(shift < 64);
        if shift == 0 {
            if rd != rn {
                self.mov64(rd, rn);
            }
        } else {
            self.ubfm64(rd, rn, shift, 63);
        }
    }

    /// `UBFX Wd, Wn, #lsb, #width`
    pub fn ubfx32(&mut self, rd: Reg, rn: Reg, lsb: u8, width: u8) {
        debug_assert!(width >= 1 && lsb + width <= 32);
        self.ubfm32(rd, rn, lsb, lsb + width - 1);
    }

    /// `BFI Wd, Wn, #lsb, #width`
    pub fn bfi32(&mut self, rd: Reg, rn: Reg, lsb: u8, width: u8) {
        debug_assert!(width >= 1 && lsb + width <= 32);
        let immr = (32 - lsb) & 31;
        self.bfm32(rd, rn, immr, width - 1);
    }

    /// `EXTR Wd, Wn, Wm, #lsb` (32-bit extract; `Wn == Wm` encodes `ROR`).
    pub fn extr32(&mut self, rd: Reg, rn: Reg, rm: Reg, lsb: u8) {
        debug_assert!(lsb < 32);
        self.emit(
            0x1380_0000 | (rm.enc() << 16) | (u32::from(lsb) << 10) | (rn.enc() << 5) | rd.enc(),
        );
    }

    /// `EXTR Xd, Xn, Xm, #lsb` (64-bit extract; `Xn == Xm` encodes `ROR`).
    pub fn extr64(&mut self, rd: Reg, rn: Reg, rm: Reg, lsb: u8) {
        debug_assert!(lsb < 64);
        self.emit(
            0x93C0_0000 | (rm.enc() << 16) | (u32::from(lsb) << 10) | (rn.enc() << 5) | rd.enc(),
        );
    }

    pub fn ror32_imm(&mut self, rd: Reg, rn: Reg, rot: u8) {
        self.extr32(rd, rn, rn, rot & 31);
    }

    pub fn ror64_imm(&mut self, rd: Reg, rn: Reg, rot: u8) {
        self.extr64(rd, rn, rn, rot & 63);
    }

    pub fn uxtb(&mut self, rd: Reg, rn: Reg) {
        self.ubfm32(rd, rn, 0, 7);
    }

    pub fn uxth(&mut self, rd: Reg, rn: Reg) {
        self.ubfm32(rd, rn, 0, 15);
    }

    pub fn sxtb(&mut self, rd: Reg, rn: Reg) {
        self.sbfm32(rd, rn, 0, 7);
    }

    pub fn sxth(&mut self, rd: Reg, rn: Reg) {
        self.sbfm32(rd, rn, 0, 15);
    }

    pub fn rev16_32(&mut self, rd: Reg, rn: Reg) {
        self.emit(0x5AC0_0400 | (rn.enc() << 5) | rd.enc());
    }

    // --- Conditional Select & Set ---

    pub fn csel32(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        self.emit(0x1A80_0000 | (rm.enc() << 16) | (cond.enc() << 12) | (rn.enc() << 5) | rd.enc());
    }

    pub fn csel64(&mut self, rd: Reg, rn: Reg, rm: Reg, cond: Cond) {
        self.emit(0x9A80_0000 | (rm.enc() << 16) | (cond.enc() << 12) | (rn.enc() << 5) | rd.enc());
    }

    pub fn cset32(&mut self, rd: Reg, cond: Cond) {
        // CSINC Wd, WZR, WZR, invert(cond)
        self.emit(0x1A9F_07E0 | (cond.invert().enc() << 12) | rd.enc());
    }

    // -------------------------------------------------------------------------
    // Memory Loads & Stores (Unsigned Offset, Register Indexed, Pair Push/Pop)
    // -------------------------------------------------------------------------

    pub fn ldr32(&mut self, rt: Reg, rn: Reg, byte_off: u32) {
        debug_assert!((byte_off & 3) == 0 && (byte_off >> 2) < 4096);
        self.emit(0xB940_0000 | ((byte_off >> 2) << 10) | (rn.enc() << 5) | rt.enc());
    }

    pub fn str32(&mut self, rt: Reg, rn: Reg, byte_off: u32) {
        debug_assert!((byte_off & 3) == 0 && (byte_off >> 2) < 4096);
        self.emit(0xB900_0000 | ((byte_off >> 2) << 10) | (rn.enc() << 5) | rt.enc());
    }

    pub fn ldr64(&mut self, rt: Reg, rn: Reg, byte_off: u32) {
        debug_assert!((byte_off & 7) == 0 && (byte_off >> 3) < 4096);
        self.emit(0xF940_0000 | ((byte_off >> 3) << 10) | (rn.enc() << 5) | rt.enc());
    }

    pub fn str64(&mut self, rt: Reg, rn: Reg, byte_off: u32) {
        debug_assert!((byte_off & 7) == 0 && (byte_off >> 3) < 4096);
        self.emit(0xF900_0000 | ((byte_off >> 3) << 10) | (rn.enc() << 5) | rt.enc());
    }

    /// `LDRB Wt, [Xn, Xm]` (unscaled 64-bit register index).
    pub fn ldrb_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0x3860_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `LDRSB Wt, [Xn, Xm]` (sign-extending byte load to 32-bit `Wt`).
    pub fn ldrsb32_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0x38E0_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `LDRSH Wt, [Xn, Xm]` (sign-extending halfword load to 32-bit `Wt`, unscaled index).
    pub fn ldrsh32_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0x78E0_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `LDR Wt, [Xn, Xm]` (32-bit load, unscaled byte index `Xm`).
    pub fn ldr32_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0xB860_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `LDR Xt, [Xn, Xm]` (64-bit load, unscaled byte index `Xm`).
    pub fn ldr64_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0xF860_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `LDR Xt, [Xn, Xm, LSL #3]` (64-bit load, scaled by 8).
    pub fn ldr64_reg_lsl3(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0xF860_7800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `STRB Wt, [Xn, Xm]` (unscaled byte index).
    pub fn strb_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0x3820_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `STRH Wt, [Xn, Xm]` (unscaled byte index).
    pub fn strh_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0x7820_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `STR Wt, [Xn, Xm]` (unscaled byte index).
    pub fn str32_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0xB820_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `STR Xt, [Xn, Xm]` (unscaled byte index).
    pub fn str64_reg(&mut self, rt: Reg, rn: Reg, rm: Reg) {
        self.emit(0xF820_6800 | (rm.enc() << 16) | (rn.enc() << 5) | rt.enc());
    }

    /// `STP Xt1, Xt2, [SP, #-16]!`
    pub fn push_pair(&mut self, rt1: Reg, rt2: Reg) {
        // imm7 = -2 = 0x7E
        self.emit(0xA9BF_0000 | (rt2.enc() << 10) | (Reg::SP.enc() << 5) | rt1.enc());
    }

    /// `LDP Xt1, Xt2, [SP], #16`
    pub fn pop_pair(&mut self, rt1: Reg, rt2: Reg) {
        // imm7 = +2 = 0x02
        self.emit(0xA8C1_0000 | (rt2.enc() << 10) | (Reg::SP.enc() << 5) | rt1.enc());
    }

    // -------------------------------------------------------------------------
    // Scalar Floating-Point & 128-bit NEON (AdvSIMD)
    // -------------------------------------------------------------------------

    /// `LDR Qt, [Xn, #byte_off]` (`byte_off` multiple of 16).
    pub fn ldr_q(&mut self, vt: VReg, rn: Reg, byte_off: u32) {
        debug_assert!((byte_off & 15) == 0 && (byte_off >> 4) < 4096);
        self.emit(0x3DC0_0000 | ((byte_off >> 4) << 10) | (rn.enc() << 5) | vt.enc());
    }

    /// `STR Qt, [Xn, #byte_off]` (`byte_off` multiple of 16).
    pub fn str_q(&mut self, vt: VReg, rn: Reg, byte_off: u32) {
        debug_assert!((byte_off & 15) == 0 && (byte_off >> 4) < 4096);
        self.emit(0x3D80_0000 | ((byte_off >> 4) << 10) | (rn.enc() << 5) | vt.enc());
    }

    /// `LDP Qt1, Qt2, [Xn, #byte_off]` (`byte_off` multiple of 16, `-1024..=1008`).
    pub fn ldp_q(&mut self, vt1: VReg, vt2: VReg, rn: Reg, byte_off: i32) {
        debug_assert!((byte_off & 15) == 0 && (-1024..=1008).contains(&byte_off));
        let imm7 = ((byte_off >> 4) as u32) & 0x7F;
        self.emit(0xAD40_0000 | (imm7 << 15) | (vt2.enc() << 10) | (rn.enc() << 5) | vt1.enc());
    }

    /// `STP Qt1, Qt2, [Xn, #byte_off]` (`byte_off` multiple of 16, `-1024..=1008`).
    pub fn stp_q(&mut self, vt1: VReg, vt2: VReg, rn: Reg, byte_off: i32) {
        debug_assert!((byte_off & 15) == 0 && (-1024..=1008).contains(&byte_off));
        let imm7 = ((byte_off >> 4) as u32) & 0x7F;
        self.emit(0xAD00_0000 | (imm7 << 15) | (vt2.enc() << 10) | (rn.enc() << 5) | vt1.enc());
    }

    /// `FMOV Sd, Wn`
    pub fn fmov_s_w(&mut self, vd: VReg, rn: Reg) {
        self.emit(0x1E27_0000 | (rn.enc() << 5) | vd.enc());
    }

    /// `FMOV Wd, Sn`
    pub fn fmov_w_s(&mut self, rd: Reg, vn: VReg) {
        self.emit(0x1E26_0000 | (vn.enc() << 5) | rd.enc());
    }

    /// `FMOV Dd, Xn`
    pub fn fmov_d_x(&mut self, vd: VReg, rn: Reg) {
        self.emit(0x9E67_0000 | (rn.enc() << 5) | vd.enc());
    }

    /// `FMOV Xd, Dn`
    pub fn fmov_x_d(&mut self, rd: Reg, vn: VReg) {
        self.emit(0x9E66_0000 | (vn.enc() << 5) | rd.enc());
    }

    /// Scalar single-precision arithmetic.
    pub fn fadd_s(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E20_2800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fsub_s(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E20_3800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fmul_s(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E20_0800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fdiv_s(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E20_1800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fsqrt_s(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x1E21_C000 | (vn.enc() << 5) | vd.enc());
    }
    pub fn fcmp_s(&mut self, vn: VReg, vm: VReg) {
        self.emit(0x1E20_2000 | (vm.enc() << 16) | (vn.enc() << 5));
    }

    /// Scalar double-precision arithmetic.
    pub fn fadd_d(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E60_2800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fsub_d(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E60_3800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fmul_d(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E60_0800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fdiv_d(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x1E60_1800 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
    pub fn fsqrt_d(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x1E61_C000 | (vn.enc() << 5) | vd.enc());
    }
    pub fn fcmp_d(&mut self, vn: VReg, vm: VReg) {
        self.emit(0x1E60_2000 | (vm.enc() << 16) | (vn.enc() << 5));
    }

    /// Scalar float <-> int and float <-> double conversions.
    pub fn scvtf_s_w(&mut self, vd: VReg, rn: Reg) {
        self.emit(0x1E22_0000 | (rn.enc() << 5) | vd.enc());
    }
    pub fn scvtf_d_w(&mut self, vd: VReg, rn: Reg) {
        self.emit(0x1E62_0000 | (rn.enc() << 5) | vd.enc());
    }
    pub fn fcvtzs_w_s(&mut self, rd: Reg, vn: VReg) {
        self.emit(0x1E38_0000 | (vn.enc() << 5) | rd.enc());
    }
    pub fn fcvtzs_w_d(&mut self, rd: Reg, vn: VReg) {
        self.emit(0x1E78_0000 | (vn.enc() << 5) | rd.enc());
    }
    pub fn fcvt_d_s(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x1E22_C000 | (vn.enc() << 5) | vd.enc());
    }
    pub fn fcvt_s_d(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x1E62_4000 | (vn.enc() << 5) | vd.enc());
    }

    /// 128-bit NEON vector ops for `FTRV` and `FIPR`.
    /// `MOVI Vd.16B, #0` (zeroes 128-bit vector register).
    pub fn movi_zero(&mut self, vd: VReg) {
        self.emit(0x4F00_E400 | vd.enc());
    }

    /// `ORR Vd.16B, Vn.16B, Vm.16B` (when `Vn == Vm`, encodes `MOV Vd.16B, Vn.16B`).
    pub fn orr_16b(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x4EA0_1C00 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }

    pub fn mov_16b(&mut self, vd: VReg, vn: VReg) {
        self.orr_16b(vd, vn, vn);
    }

    /// `AND Vd.16B, Vn.16B, Vm.16B`
    pub fn and_16b(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x4E20_1C00 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }

    /// `BIC Vd.16B, Vn.16B, Vm.16B` (`Vn & !Vm`)
    pub fn bic_16b(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x4E60_1C00 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }

    /// `BSL Vd.16B, Vn.16B, Vm.16B` (`Vd = (Vd & Vn) | (!Vd & Vm)`)
    pub fn bsl_16b(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x6E60_1C00 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }

    /// `CMEQ Vd.4S, Vn.4S, #0`
    pub fn cmeq_4s_zero(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x4EA0_9800 | (vn.enc() << 5) | vd.enc());
    }

    /// `CMGT Vd.4S, Vn.4S, Vm.4S` (signed 32-bit lane compare `>`).
    pub fn cmgt_4s(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x4EA0_3400 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }

    /// `DUP Vd.4S, Vn.S[lane]` (`lane` in `0..4`).
    pub fn dup_4s_lane(&mut self, vd: VReg, vn: VReg, lane: u8) {
        debug_assert!(lane < 4);
        let imm5 = (u32::from(lane) << 3) | 0b0100;
        self.emit(0x4E00_0400 | (imm5 << 16) | (vn.enc() << 5) | vd.enc());
    }

    /// `DUP Dd, Vn.D[1]` (extracts high `f64` lane into scalar `Dd`).
    pub fn dup_d_lane1(&mut self, vd: VReg, vn: VReg) {
        // imm5 = (1 << 4) | 0b1000 = 0b11000 = 24
        self.emit(0x5E18_0400 | (vn.enc() << 5) | vd.enc());
    }

    /// `FCVTL Vd.2D, Vn.2S` (widens low 2 `f32` lanes to 2 `f64` lanes).
    pub fn fcvtl_2d(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x0E61_7800 | (vn.enc() << 5) | vd.enc());
    }

    /// `FCVTL2 Vd.2D, Vn.4S` (widens high 2 `f32` lanes to 2 `f64` lanes).
    pub fn fcvtl2_2d(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x4E61_7800 | (vn.enc() << 5) | vd.enc());
    }

    /// `FCVTN Vd.2S, Vn.2D` (narrows 2 `f64` lanes to low 2 `f32` lanes).
    pub fn fcvtn_2s(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x0E61_6800 | (vn.enc() << 5) | vd.enc());
    }

    /// `FCVTN2 Vd.4S, Vn.2D` (narrows 2 `f64` lanes into high 2 `f32` lanes of `Vd`).
    pub fn fcvtn2_4s(&mut self, vd: VReg, vn: VReg) {
        self.emit(0x4E61_6800 | (vn.enc() << 5) | vd.enc());
    }

    /// `FMUL Vd.2D, Vn.2D, Vm.2D`
    pub fn fmul_2d(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x6E60_DC00 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }

    /// `FADD Vd.2D, Vn.2D, Vm.2D`
    pub fn fadd_2d(&mut self, vd: VReg, vn: VReg, vm: VReg) {
        self.emit(0x4E60_D400 | (vm.enc() << 16) | (vn.enc() << 5) | vd.enc());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_key_arm64_and_neon_encodings() {
        let mut a = AsmA64::new();
        a.nop();
        a.ret();
        a.push_pair(Reg::FP, Reg::LR);
        a.pop_pair(Reg::FP, Reg::LR);
        a.cset32(Reg::X0, Cond::Eq);
        a.extr32(Reg::X0, Reg::X1, Reg::X2, 16);
        a.fcvtl_2d(VReg::V0, VReg::V1);
        a.fcvtl2_2d(VReg::V2, VReg::V1);
        a.fmul_2d(VReg::V0, VReg::V1, VReg::V2);
        a.fadd_2d(VReg::V0, VReg::V0, VReg::V2);
        a.fcvtn_2s(VReg::V0, VReg::V0);
        a.fcvtn2_4s(VReg::V0, VReg::V1);
        a.dup_d_lane1(VReg::V4, VReg::V4);
        a.ldp_q(VReg::V0, VReg::V1, Reg::X21, 0);
        a.stp_q(VReg::V0, VReg::V1, Reg::X28, 32);

        let bytes = a.finish();
        let words: Vec<u32> =
            bytes.as_chunks::<4>().0.iter().map(|&c| u32::from_le_bytes(c)).collect();
        assert_eq!(words[0], 0xD503_201F); // NOP
        assert_eq!(words[1], 0xD65F_03C0); // RET
        assert_eq!(words[2], 0xA9BF_7BFD); // STP X29, X30, [SP, #-16]!
        assert_eq!(words[3], 0xA8C1_7BFD); // LDP X29, X30, [SP], #16
        assert_eq!(words[4], 0x1A9F_17E0); // CSET W0, EQ (CSINC W0, WZR, WZR, NE)
        assert_eq!(words[5], 0x1382_4020); // EXTR W0, W1, W2, #16
        assert_eq!(words[6], 0x0E61_7820); // FCVTL V0.2D, V1.2S
        assert_eq!(words[7], 0x4E61_7822); // FCVTL2 V2.2D, V1.4S
        assert_eq!(words[8], 0x6E62_DC20); // FMUL V0.2D, V1.2D, V2.2D
        assert_eq!(words[9], 0x4E62_D400); // FADD V0.2D, V0.2D, V2.2D
        assert_eq!(words[10], 0x0E61_6800); // FCVTN V0.2S, V0.2D
        assert_eq!(words[11], 0x4E61_6820); // FCVTN2 V0.4S, V1.2D
        assert_eq!(words[12], 0x5E18_0484); // DUP D4, V4.D[1]
        assert_eq!(words[13], 0xAD40_06A0); // LDP Q0, Q1, [X21, #0]
        assert_eq!(words[14], 0xAD01_0780); // STP Q0, Q1, [X28, #32]
    }
}
