//! Self-contained `x86_64` + SSE2 machine-code emitter for `forge-sh4-jit`.
//!
//! Handles REX prefixes, ModR/M, SIB (`rsp`/`r12`), zero-displacement `rbp`/`r13`
//! encodings, indexed `[base + index*scale + disp]` addressing, SSE2 scalar and
//! packed instructions, forward/backward label fixups, and 5-byte `jmp rel32`
//! direct-branch patching.

/// 64-bit / 32-bit `x86_64` general-purpose register (`0..=15`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    /// Callee-saved: pinned `&mut Sh4::fr[0]`.
    Rbx = 3,
    Rsp = 4,
    /// Callee-saved: pinned `&mut Sh4JitContext`.
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    /// Callee-saved: pinned `&mut Sh4::r[0]`.
    R12 = 12,
    /// Callee-saved: pinned Main RAM base pointer.
    R13 = 13,
    /// Callee-saved: live `cycles: u64`.
    R14 = 14,
    /// Callee-saved: live `limit: u64`.
    R15 = 15,
}

impl Reg {
    #[inline(always)]
    const fn lo(self) -> u8 {
        (self as u8) & 7
    }

    #[inline(always)]
    const fn hi(self) -> u8 {
        ((self as u8) >> 3) & 1
    }
}

/// 128-bit SSE2 XMM register (`0..=7`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Xmm {
    Xmm0 = 0,
    Xmm1 = 1,
    Xmm2 = 2,
    Xmm3 = 3,
    Xmm4 = 4,
    Xmm5 = 5,
    Xmm6 = 6,
    Xmm7 = 7,
}

/// `x86_64` condition codes for `jcc`, `setcc`, and `cmovcc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Cc {
    O = 0x0,
    No = 0x1,
    B = 0x2,
    Ae = 0x3,
    E = 0x4,
    Ne = 0x5,
    Be = 0x6,
    A = 0x7,
    S = 0x8,
    Ns = 0x9,
    P = 0xA,
    Np = 0xB,
    L = 0xC,
    Ge = 0xD,
    Le = 0xE,
    G = 0xF,
}

/// Forward or backward branch label inside [`Asm`].
#[derive(Clone, Copy, Debug)]
pub struct Label(usize);

/// Patchable 5-byte `jmp rel32` site emitted at a block's static branch exit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JmpPatch {
    /// Offset of the `0xE9` opcode byte relative to block start.
    pub patch_off: usize,
    /// Offset of the fallback stub (immediately after `jmp` or out-of-line).
    pub fallback_off: usize,
    /// Guest target PC for direct chaining.
    pub target_pc: u32,
}

/// Builds a 5-byte `jmp rel32` instruction from `from` to `to`, returning `None`
/// if the relative displacement exceeds `i32`.
#[inline]
#[must_use]
pub fn encode_jmp_rel32(from: *const u8, to: *const u8) -> Option<[u8; 5]> {
    let next_rip = (from as isize).wrapping_add(5);
    let delta = (to as isize).wrapping_sub(next_rip);
    let disp = i32::try_from(delta).ok()?;
    let b = disp.to_le_bytes();
    Some([0xE9, b[0], b[1], b[2], b[3]])
}

/// Self-contained `x86_64` + SSE2 machine-code byte emitter.
#[derive(Default)]
pub struct Asm {
    code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<(usize, usize)>,
}

#[allow(dead_code)]
impl Asm {
    /// Creates an empty assembler buffer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Current byte offset.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.code.len()
    }

    /// Truncates the emitted buffer back to `len`, dropping any fixups past `len`.
    pub fn truncate(&mut self, len: usize) {
        self.code.truncate(len);
        self.fixups.retain(|&(pos, _)| pos < len);
    }

    /// Allocates an unbound label.
    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    /// Binds `label` to the current byte offset.
    pub fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.code.len());
    }

    /// Resolves all label fixups and returns the assembled machine code.
    pub fn finish(&mut self) -> &[u8] {
        for &(disp_pos, label_id) in &self.fixups {
            let target = self.labels[label_id].expect("unbound x64 label");
            let next_rip = disp_pos + 4;
            let rel = (target as isize - next_rip as isize) as i32;
            self.code[disp_pos..disp_pos + 4].copy_from_slice(&rel.to_le_bytes());
        }
        &self.code
    }

    #[inline(always)]
    fn emit(&mut self, b: u8) {
        self.code.push(b);
    }

    #[inline(always)]
    fn emit_i32(&mut self, v: i32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn emit_u32(&mut self, v: u32) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn emit_u64(&mut self, v: u64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn rex(&mut self, w: bool, r: u8, x: u8, b: u8, force: bool) {
        let byte = 0x40 | (u8::from(w) << 3) | ((r & 1) << 2) | ((x & 1) << 1) | (b & 1);
        if force || byte != 0x40 {
            self.emit(byte);
        }
    }

    #[inline(always)]
    fn modrm_rr(&mut self, reg: u8, rm: u8) {
        self.emit(0xC0 | ((reg & 7) << 3) | (rm & 7));
    }

    /// Encodes `[base + disp]` ModR/M (+ SIB when `base.lo() == 4`, `disp8` for `rbp`/`r13`).
    #[inline(always)]
    fn modrm_mem(&mut self, reg: u8, base: Reg, disp: i32) {
        let b_lo = base.lo();
        let r_lo = reg & 7;
        if disp == 0 && b_lo != 5 {
            self.emit((r_lo << 3) | b_lo);
            if b_lo == 4 {
                self.emit(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.emit(0x40 | (r_lo << 3) | b_lo);
            if b_lo == 4 {
                self.emit(0x24);
            }
            self.emit(disp as u8);
        } else {
            self.emit(0x80 | (r_lo << 3) | b_lo);
            if b_lo == 4 {
                self.emit(0x24);
            }
            self.emit_i32(disp);
        }
    }

    /// Encodes `[base + index*scale + disp]` (`scale` in `{1, 2, 4, 8}`, `index != Rsp`).
    #[inline(always)]
    fn modrm_sib(&mut self, reg: u8, base: Reg, index: Reg, scale: u8, disp: i32) {
        debug_assert!(index != Reg::Rsp);
        let ss = match scale {
            1 => 0,
            2 => 1,
            4 => 2,
            8 => 3,
            _ => panic!("invalid SIB scale"),
        };
        let b_lo = base.lo();
        let r_lo = reg & 7;
        let sib = (ss << 6) | (index.lo() << 3) | b_lo;
        if disp == 0 && b_lo != 5 {
            self.emit((r_lo << 3) | 4);
            self.emit(sib);
        } else if (-128..=127).contains(&disp) {
            self.emit(0x40 | (r_lo << 3) | 4);
            self.emit(sib);
            self.emit(disp as u8);
        } else {
            self.emit(0x80 | (r_lo << 3) | 4);
            self.emit(sib);
            self.emit_i32(disp);
        }
    }

    // --- Stack & Control Flow ---

    pub fn push_r(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0x50 + r.lo());
    }

    pub fn pop_r(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0x58 + r.lo());
    }

    pub fn ret(&mut self) {
        self.emit(0xC3);
    }

    pub fn jmp(&mut self, label: Label) {
        self.emit(0xE9);
        let pos = self.code.len();
        self.emit_i32(0);
        self.fixups.push((pos, label.0));
    }

    /// Emits a 5-byte `jmp rel32` initially jumping to `fallback`, returning
    /// the byte offset of `0xE9` for later patching.
    pub fn jmp_patchable(&mut self, fallback: Label) -> usize {
        let patch_off = self.code.len();
        self.jmp(fallback);
        patch_off
    }

    pub fn jcc(&mut self, cc: Cc, label: Label) {
        self.emit(0x0F);
        self.emit(0x80 | (cc as u8));
        let pos = self.code.len();
        self.emit_i32(0);
        self.fixups.push((pos, label.0));
    }

    pub fn jmp_r(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0xFF);
        self.modrm_rr(4, r.lo());
    }

    pub fn jmp_m(&mut self, base: Reg, disp: i32) {
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0xFF);
        self.modrm_mem(4, base, disp);
    }

    pub fn call_m(&mut self, base: Reg, disp: i32) {
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0xFF);
        self.modrm_mem(2, base, disp);
    }

    pub fn call_r(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0xFF);
        self.modrm_rr(2, r.lo());
    }

    // --- Moves (32-bit & 64-bit, Memory & Immediate) ---

    pub fn mov32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(false, src.hi(), 0, dst.hi(), false);
        self.emit(0x89);
        self.modrm_rr(src.lo(), dst.lo());
    }

    pub fn mov64_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), 0, dst.hi(), true);
        self.emit(0x89);
        self.modrm_rr(src.lo(), dst.lo());
    }

    pub fn mov32_ri(&mut self, dst: Reg, imm: u32) {
        self.rex(false, 0, 0, dst.hi(), false);
        self.emit(0xB8 + dst.lo());
        self.emit_u32(imm);
    }

    pub fn mov64_ri(&mut self, dst: Reg, imm: u64) {
        self.rex(true, 0, 0, dst.hi(), true);
        self.emit(0xB8 + dst.lo());
        self.emit_u64(imm);
    }

    pub fn mov32_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(false, dst.hi(), 0, base.hi(), false);
        self.emit(0x8B);
        self.modrm_mem(dst.lo(), base, disp);
    }

    pub fn mov64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(true, dst.hi(), 0, base.hi(), true);
        self.emit(0x8B);
        self.modrm_mem(dst.lo(), base, disp);
    }

    pub fn mov32_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(false, src.hi(), 0, base.hi(), false);
        self.emit(0x89);
        self.modrm_mem(src.lo(), base, disp);
    }

    pub fn mov64_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(true, src.hi(), 0, base.hi(), true);
        self.emit(0x89);
        self.modrm_mem(src.lo(), base, disp);
    }

    pub fn mov32_mi(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0xC7);
        self.modrm_mem(0, base, disp);
        self.emit_u32(imm);
    }

    // Indexed loads/stores `[base + index*scale + disp]`
    pub fn movzx8_rm_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xB6);
        self.modrm_sib(dst.lo(), base, index, scale, disp);
    }

    pub fn movsx8_rm_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xBE);
        self.modrm_sib(dst.lo(), base, index, scale, disp);
    }

    pub fn movzx16_rm_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xB7);
        self.modrm_sib(dst.lo(), base, index, scale, disp);
    }

    pub fn movsx16_rm_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xBF);
        self.modrm_sib(dst.lo(), base, index, scale, disp);
    }

    pub fn mov32_rm_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x8B);
        self.modrm_sib(dst.lo(), base, index, scale, disp);
    }

    pub fn mov64_rm_sib(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(true, dst.hi(), index.hi(), base.hi(), true);
        self.emit(0x8B);
        self.modrm_sib(dst.lo(), base, index, scale, disp);
    }

    pub fn mov8_mr_sib(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        let force = matches!(src, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, src.hi(), index.hi(), base.hi(), force);
        self.emit(0x88);
        self.modrm_sib(src.lo(), base, index, scale, disp);
    }

    pub fn mov16_mr_sib(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.emit(0x66);
        self.rex(false, src.hi(), index.hi(), base.hi(), false);
        self.emit(0x89);
        self.modrm_sib(src.lo(), base, index, scale, disp);
    }

    pub fn mov32_mr_sib(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.rex(false, src.hi(), index.hi(), base.hi(), false);
        self.emit(0x89);
        self.modrm_sib(src.lo(), base, index, scale, disp);
    }

    pub fn mov64_mr_sib(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.rex(true, src.hi(), index.hi(), base.hi(), true);
        self.emit(0x89);
        self.modrm_sib(src.lo(), base, index, scale, disp);
    }

    pub fn movsx8_rr(&mut self, dst: Reg, src: Reg) {
        let force = matches!(src, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, dst.hi(), 0, src.hi(), force);
        self.emit(0x0F);
        self.emit(0xBE);
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn movsx16_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(false, dst.hi(), 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0xBF);
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn movzx8_rr(&mut self, dst: Reg, src: Reg) {
        let force = matches!(src, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, dst.hi(), 0, src.hi(), force);
        self.emit(0x0F);
        self.emit(0xB6);
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn movzx16_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(false, dst.hi(), 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0xB7);
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn movsxd64_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), 0, src.hi(), true);
        self.emit(0x63);
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn cmov64(&mut self, cc: Cc, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), 0, src.hi(), true);
        self.emit(0x0F);
        self.emit(0x40 | (cc as u8));
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn cmov32(&mut self, cc: Cc, dst: Reg, src: Reg) {
        self.rex(false, dst.hi(), 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0x40 | (cc as u8));
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn setcc(&mut self, cc: Cc, dst: Reg) {
        let force = matches!(dst, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, 0, 0, dst.hi(), force);
        self.emit(0x0F);
        self.emit(0x90 | (cc as u8));
        self.modrm_rr(0, dst.lo());
    }

    // --- ALU (32-bit & 64-bit) ---

    fn alu_rr(&mut self, w: bool, op: u8, dst: Reg, src: Reg) {
        self.rex(w, src.hi(), 0, dst.hi(), w);
        self.emit(op);
        self.modrm_rr(src.lo(), dst.lo());
    }

    fn alu_ri(&mut self, w: bool, ext: u8, dst: Reg, imm: i32) {
        self.rex(w, 0, 0, dst.hi(), w);
        if (-128..=127).contains(&imm) {
            self.emit(0x83);
            self.modrm_rr(ext, dst.lo());
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_rr(ext, dst.lo());
            self.emit_i32(imm);
        }
    }

    pub fn add32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x01, d, s);
    }
    pub fn add64_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(true, 0x01, d, s);
    }
    pub fn add32_ri(&mut self, d: Reg, imm: i32) {
        self.alu_ri(false, 0, d, imm);
    }
    pub fn add64_ri(&mut self, d: Reg, imm: i32) {
        self.alu_ri(true, 0, d, imm);
    }
    pub fn adc32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x11, d, s);
    }
    pub fn sbb32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x19, d, s);
    }
    pub fn sub32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x29, d, s);
    }
    pub fn sub64_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(true, 0x29, d, s);
    }
    pub fn sub32_ri(&mut self, d: Reg, imm: i32) {
        self.alu_ri(false, 5, d, imm);
    }
    pub fn sub64_ri(&mut self, d: Reg, imm: i32) {
        self.alu_ri(true, 5, d, imm);
    }
    pub fn and32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x21, d, s);
    }
    pub fn alu_and64_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(true, 0x21, d, s);
    }
    pub fn and32_ri(&mut self, d: Reg, imm: u32) {
        self.alu_ri(false, 4, d, imm as i32);
    }
    pub fn and64_ri(&mut self, d: Reg, imm: i32) {
        self.alu_ri(true, 4, d, imm);
    }
    pub fn or32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x09, d, s);
    }
    pub fn or64_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(true, 0x09, d, s);
    }
    pub fn or32_ri(&mut self, d: Reg, imm: u32) {
        self.alu_ri(false, 1, d, imm as i32);
    }
    pub fn xor32_rr(&mut self, d: Reg, s: Reg) {
        self.alu_rr(false, 0x31, d, s);
    }
    pub fn xor32_ri(&mut self, d: Reg, imm: u32) {
        self.alu_ri(false, 6, d, imm as i32);
    }
    pub fn cmp32_rr(&mut self, a: Reg, b: Reg) {
        self.alu_rr(false, 0x39, a, b);
    }
    pub fn cmp64_rr(&mut self, a: Reg, b: Reg) {
        self.alu_rr(true, 0x39, a, b);
    }
    pub fn cmp32_ri(&mut self, a: Reg, imm: u32) {
        self.alu_ri(false, 7, a, imm as i32);
    }

    pub fn cmp32_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(false, src.hi(), 0, base.hi(), false);
        self.emit(0x39);
        self.modrm_mem(src.lo(), base, disp);
    }

    pub fn cmp8_mi_sib(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, imm: u8) {
        self.rex(false, 0, index.hi(), base.hi(), false);
        self.emit(0x80);
        self.modrm_sib(7, base, index, scale, disp);
        self.emit(imm);
    }

    pub fn test32_rr(&mut self, a: Reg, b: Reg) {
        self.alu_rr(false, 0x85, a, b);
    }

    pub fn test64_rr(&mut self, a: Reg, b: Reg) {
        self.alu_rr(true, 0x85, a, b);
    }

    pub fn test32_ri(&mut self, a: Reg, imm: u32) {
        self.rex(false, 0, 0, a.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(0, a.lo());
        self.emit_u32(imm);
    }

    pub fn test32_mi(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0xF7);
        self.modrm_mem(0, base, disp);
        self.emit_u32(imm);
    }

    pub fn not32(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(2, r.lo());
    }

    pub fn neg32(&mut self, r: Reg) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(3, r.lo());
    }

    pub fn imul32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(false, dst.hi(), 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0xAF);
        self.modrm_rr(dst.lo(), src.lo());
    }

    pub fn imul64_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), 0, src.hi(), true);
        self.emit(0x0F);
        self.emit(0xAF);
        self.modrm_rr(dst.lo(), src.lo());
    }

    /// `imul r64` (signed `rax * r` -> `rdx:rax`).
    pub fn mul64_r(&mut self, r: Reg) {
        self.rex(true, 0, 0, r.hi(), true);
        self.emit(0xF7);
        self.modrm_rr(4, r.lo());
    }

    // --- Shifts & Rotates ---

    fn shift_ri(&mut self, w: bool, ext: u8, r: Reg, imm: u8) {
        self.rex(w, 0, 0, r.hi(), w);
        if imm == 1 {
            self.emit(0xD1);
            self.modrm_rr(ext, r.lo());
        } else {
            self.emit(0xC1);
            self.modrm_rr(ext, r.lo());
            self.emit(imm);
        }
    }

    fn shift_cl(&mut self, w: bool, ext: u8, r: Reg) {
        self.rex(w, 0, 0, r.hi(), w);
        self.emit(0xD3);
        self.modrm_rr(ext, r.lo());
    }

    pub fn shl32_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(false, 4, r, imm);
    }
    pub fn shl64_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(true, 4, r, imm);
    }
    pub fn shr32_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(false, 5, r, imm);
    }
    pub fn shr64_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(true, 5, r, imm);
    }
    pub fn sar32_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(false, 7, r, imm);
    }
    pub fn rol32_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(false, 0, r, imm);
    }
    pub fn ror32_ri(&mut self, r: Reg, imm: u8) {
        self.shift_ri(false, 1, r, imm);
    }
    pub fn shl32_cl(&mut self, r: Reg) {
        self.shift_cl(false, 4, r);
    }
    pub fn shr32_cl(&mut self, r: Reg) {
        self.shift_cl(false, 5, r);
    }
    pub fn shr64_cl(&mut self, r: Reg) {
        self.shift_cl(true, 5, r);
    }
    pub fn sar32_cl(&mut self, r: Reg) {
        self.shift_cl(false, 7, r);
    }
    pub fn rol16_ri(&mut self, r: Reg, imm: u8) {
        self.emit(0x66);
        self.shift_ri(false, 0, r, imm);
    }

    /// `bt r32, imm` (copies bit `imm` into `CF`).
    pub fn bt32_ri(&mut self, r: Reg, imm: u8) {
        self.rex(false, 0, 0, r.hi(), false);
        self.emit(0x0F);
        self.emit(0xBA);
        self.modrm_rr(4, r.lo());
        self.emit(imm);
    }

    // --- SSE2 Scalar & Packed Floating Point ---

    pub fn movd_xr(&mut self, dst: Xmm, src: Reg) {
        self.emit(0x66);
        self.rex(false, 0, 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0x6E);
        self.modrm_rr(dst as u8, src.lo());
    }

    pub fn movd_rx(&mut self, dst: Reg, src: Xmm) {
        self.emit(0x66);
        self.rex(false, 0, 0, dst.hi(), false);
        self.emit(0x0F);
        self.emit(0x7E);
        self.modrm_rr(src as u8, dst.lo());
    }

    pub fn movq_xr(&mut self, dst: Xmm, src: Reg) {
        self.emit(0x66);
        self.rex(true, 0, 0, src.hi(), true);
        self.emit(0x0F);
        self.emit(0x6E);
        self.modrm_rr(dst as u8, src.lo());
    }

    pub fn movq_rx(&mut self, dst: Reg, src: Xmm) {
        self.emit(0x66);
        self.rex(true, 0, 0, dst.hi(), true);
        self.emit(0x0F);
        self.emit(0x7E);
        self.modrm_rr(src as u8, dst.lo());
    }

    pub fn movss_xm(&mut self, dst: Xmm, base: Reg, disp: i32) {
        self.emit(0xF3);
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x10);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn movss_mx(&mut self, base: Reg, disp: i32, src: Xmm) {
        self.emit(0xF3);
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x11);
        self.modrm_mem(src as u8, base, disp);
    }

    pub fn movq_xm(&mut self, dst: Xmm, base: Reg, disp: i32) {
        self.emit(0xF3);
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x7E);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn movq_mx(&mut self, base: Reg, disp: i32, src: Xmm) {
        self.emit(0x66);
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0x0F);
        self.emit(0xD6);
        self.modrm_mem(src as u8, base, disp);
    }

    pub fn movups_xm(&mut self, dst: Xmm, base: Reg, disp: i32) {
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x10);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn movups_mx(&mut self, base: Reg, disp: i32, src: Xmm) {
        self.rex(false, 0, 0, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x11);
        self.modrm_mem(src as u8, base, disp);
    }

    fn sse_xx(&mut self, prefix: Option<u8>, op: u8, dst: Xmm, src: Xmm) {
        if let Some(p) = prefix {
            self.emit(p);
        }
        self.emit(0x0F);
        self.emit(op);
        self.modrm_rr(dst as u8, src as u8);
    }

    pub fn addss(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF3), 0x58, d, s);
    }
    pub fn subss(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF3), 0x5C, d, s);
    }
    pub fn mulss(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF3), 0x59, d, s);
    }
    pub fn divss(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF3), 0x5E, d, s);
    }
    pub fn sqrtss(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF3), 0x51, d, s);
    }
    pub fn addsd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF2), 0x58, d, s);
    }
    pub fn subsd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF2), 0x5C, d, s);
    }
    pub fn mulsd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF2), 0x59, d, s);
    }
    pub fn divsd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF2), 0x5E, d, s);
    }
    pub fn sqrtsd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF2), 0x51, d, s);
    }
    pub fn addpd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x58, d, s);
    }
    pub fn mulpd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x59, d, s);
    }
    pub fn unpcklpd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x14, d, s);
    }
    pub fn unpckhpd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x15, d, s);
    }
    pub fn movhlps(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(None, 0x12, d, s);
    }
    pub fn movlhps(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(None, 0x16, d, s);
    }
    pub fn shufpd(&mut self, d: Xmm, s: Xmm, imm: u8) {
        self.sse_xx(Some(0x66), 0xC6, d, s);
        self.emit(imm);
    }
    pub fn ucomiss(&mut self, a: Xmm, b: Xmm) {
        self.sse_xx(None, 0x2E, a, b);
    }
    pub fn ucomisd(&mut self, a: Xmm, b: Xmm) {
        self.sse_xx(Some(0x66), 0x2E, a, b);
    }
    pub fn cvtps2pd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(None, 0x5A, d, s);
    }
    pub fn cvtpd2ps(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x5A, d, s);
    }
    pub fn cvtss2sd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF3), 0x5A, d, s);
    }
    pub fn cvtsd2ss(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0xF2), 0x5A, d, s);
    }
    pub fn cvtsi2ss(&mut self, dst: Xmm, src: Reg) {
        self.emit(0xF3);
        self.rex(false, 0, 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0x2A);
        self.modrm_rr(dst as u8, src.lo());
    }
    pub fn cvtsi2sd(&mut self, dst: Xmm, src: Reg) {
        self.emit(0xF2);
        self.rex(false, 0, 0, src.hi(), false);
        self.emit(0x0F);
        self.emit(0x2A);
        self.modrm_rr(dst as u8, src.lo());
    }
    pub fn cvttss2si(&mut self, dst: Reg, src: Xmm) {
        self.emit(0xF3);
        self.rex(false, dst.hi(), 0, 0, false);
        self.emit(0x0F);
        self.emit(0x2C);
        self.modrm_rr(dst.lo(), src as u8);
    }
    pub fn cvttsd2si(&mut self, dst: Reg, src: Xmm) {
        self.emit(0xF2);
        self.rex(false, dst.hi(), 0, 0, false);
        self.emit(0x0F);
        self.emit(0x2C);
        self.modrm_rr(dst.lo(), src as u8);
    }
    pub fn pxor(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0xEF, d, s);
    }
    pub fn movaps(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(None, 0x28, d, s);
    }
    pub fn pand(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0xDB, d, s);
    }
    pub fn pandn(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0xDF, d, s);
    }
    pub fn por(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0xEB, d, s);
    }
    pub fn pcmpeqd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x76, d, s);
    }
    pub fn pcmpgtd(&mut self, d: Xmm, s: Xmm) {
        self.sse_xx(Some(0x66), 0x66, d, s);
    }
    pub fn pshufd(&mut self, d: Xmm, s: Xmm, imm: u8) {
        self.sse_xx(Some(0x66), 0x70, d, s);
        self.emit(imm);
    }
}
