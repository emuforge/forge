//! Minimal, readable Motorola 68000 assembler used to build our built-in
//! MVS/AES and Neo Geo CD BIOS ROMs from source (no opaque byte blobs).

#![allow(dead_code)]

use std::collections::HashMap;

/// Relocation target for a 16-bit PC-relative branch or 32-bit absolute jump.
enum Fixup {
    Branch16 { pos: usize, base: u32, label: &'static str },
    Abs32 { pos: usize, label: &'static str },
}

/// Small 68000 code emitter targeting a ROM mapped at `origin` (typically `$C00000`).
pub struct Asm68k {
    origin: u32,
    buf: Vec<u8>,
    labels: HashMap<&'static str, u32>,
    fixups: Vec<Fixup>,
}

impl Asm68k {
    /// Create a new assembler targeting `origin` with preallocated `capacity`.
    pub fn new(origin: u32, capacity: usize) -> Self {
        Self {
            origin,
            buf: Vec::with_capacity(capacity),
            labels: HashMap::new(),
            fixups: Vec::new(),
        }
    }

    /// Current 68000 PC address.
    pub fn pc(&self) -> u32 {
        self.origin + self.buf.len() as u32
    }

    /// Emit raw byte.
    pub fn byte(&mut self, b: u8) {
        self.buf.push(b);
    }

    /// Emit big-endian 16-bit word.
    pub fn word(&mut self, w: u16) {
        self.buf.extend_from_slice(&w.to_be_bytes());
    }

    /// Emit big-endian 32-bit long.
    pub fn long(&mut self, l: u32) {
        self.buf.extend_from_slice(&l.to_be_bytes());
    }

    /// Pad with `fill` bytes until `self.pc() == addr`.
    pub fn pad_to(&mut self, addr: u32, fill: u8) {
        assert!(addr >= self.pc(), "pad_to({addr:#08X}) is behind current PC ({:#08X})", self.pc());
        let count = (addr - self.pc()) as usize;
        self.buf.resize(self.buf.len() + count, fill);
    }

    /// Define a label at the current PC.
    pub fn label(&mut self, name: &'static str) {
        let prev = self.labels.insert(name, self.pc());
        assert!(prev.is_none(), "duplicate label {name}");
    }

    /// Emit a 32-bit absolute vector pointing to `label`.
    pub fn vec_label(&mut self, label: &'static str) {
        let pos = self.buf.len();
        self.long(0);
        self.fixups.push(Fixup::Abs32 { pos, label });
    }

    /// `NOP`
    pub fn nop(&mut self) {
        self.word(0x4E71);
    }

    /// `RTS`
    pub fn rts(&mut self) {
        self.word(0x4E75);
    }

    /// `RTE`
    pub fn rte(&mut self) {
        self.word(0x4E73);
    }

    /// `JMP (label).L` (6 bytes, used in the fixed `$C004xx` jump table).
    pub fn jmp_label(&mut self, label: &'static str) {
        self.word(0x4EF9);
        let pos = self.buf.len();
        self.long(0);
        self.fixups.push(Fixup::Abs32 { pos, label });
    }

    /// `JMP (abs).L`
    pub fn jmp_abs(&mut self, addr: u32) {
        self.word(0x4EF9);
        self.long(addr);
    }

    /// `JSR (abs).L`
    pub fn jsr_abs(&mut self, addr: u32) {
        self.word(0x4EB9);
        self.long(addr);
    }

    /// `JSR (label).L`
    pub fn jsr_label(&mut self, label: &'static str) {
        self.word(0x4EB9);
        let pos = self.buf.len();
        self.long(0);
        self.fixups.push(Fixup::Abs32 { pos, label });
    }

    /// `BRA.W label`
    pub fn bra(&mut self, label: &'static str) {
        self.bcc(0x0, label);
    }

    /// `BSR.W label`
    pub fn bsr(&mut self, label: &'static str) {
        self.bcc(0x1, label);
    }

    /// `BEQ.W label`
    pub fn beq(&mut self, label: &'static str) {
        self.bcc(0x7, label);
    }

    /// `BNE.W label`
    pub fn bne(&mut self, label: &'static str) {
        self.bcc(0x6, label);
    }

    /// `BMI.W label`
    pub fn bmi(&mut self, label: &'static str) {
        self.bcc(0xB, label);
    }

    /// `BPL.W label`
    pub fn bpl(&mut self, label: &'static str) {
        self.bcc(0xA, label);
    }

    /// `BCS.W label`
    pub fn bcs(&mut self, label: &'static str) {
        self.bcc(0x5, label);
    }

    /// `BCC.W label`
    pub fn bcc_cc(&mut self, label: &'static str) {
        self.bcc(0x4, label);
    }

    fn bcc(&mut self, cc: u16, label: &'static str) {
        self.word(0x6000 | (cc << 8));
        let base = self.pc();
        let pos = self.buf.len();
        self.word(0);
        self.fixups.push(Fixup::Branch16 { pos, base, label });
    }

    /// `DBRA Dn, label`
    pub fn dbra(&mut self, dn: u16, label: &'static str) {
        self.word(0x51C8 | (dn & 7));
        let base = self.pc();
        let pos = self.buf.len();
        self.word(0);
        self.fixups.push(Fixup::Branch16 { pos, base, label });
    }

    /// `MOVE.W #imm, SR`
    pub fn move_imm_sr(&mut self, imm: u16) {
        self.word(0x46FC);
        self.word(imm);
    }

    /// `MOVEQ #imm8, Dn`
    pub fn moveq(&mut self, imm: i8, dn: u16) {
        self.word(0x7000 | ((dn & 7) << 9) | u16::from(imm as u8));
    }

    /// `MOVE.W #imm, Dn`
    pub fn move_w_imm_d(&mut self, imm: u16, dn: u16) {
        self.word(0x303C | ((dn & 7) << 9));
        self.word(imm);
    }

    /// `MOVE.L #imm, Dn`
    pub fn move_l_imm_d(&mut self, imm: u32, dn: u16) {
        self.word(0x203C | ((dn & 7) << 9));
        self.long(imm);
    }

    /// `LEA (abs).L, An`
    pub fn lea_abs(&mut self, addr: u32, an: u16) {
        self.word(0x41F9 | ((an & 7) << 9));
        self.long(addr);
    }

    /// `MOVE.B #imm, (abs).L`
    pub fn move_b_imm_abs(&mut self, imm: u8, addr: u32) {
        self.word(0x13FC);
        self.word(u16::from(imm));
        self.long(addr);
    }

    /// `MOVE.W #imm, (abs).L`
    pub fn move_w_imm_abs(&mut self, imm: u16, addr: u32) {
        self.word(0x33FC);
        self.word(imm);
        self.long(addr);
    }

    /// `MOVE.L #imm, (abs).L`
    pub fn move_l_imm_abs(&mut self, imm: u32, addr: u32) {
        self.word(0x23FC);
        self.long(imm);
        self.long(addr);
    }

    /// `MOVE.B (abs).L, Dn`
    pub fn move_b_abs_d(&mut self, addr: u32, dn: u16) {
        self.word(0x1039 | ((dn & 7) << 9));
        self.long(addr);
    }

    /// `MOVE.W (abs).L, Dn`
    pub fn move_w_abs_d(&mut self, addr: u32, dn: u16) {
        self.word(0x3039 | ((dn & 7) << 9));
        self.long(addr);
    }

    /// `MOVE.L (abs).L, Dn`
    pub fn move_l_abs_d(&mut self, addr: u32, dn: u16) {
        self.word(0x2039 | ((dn & 7) << 9));
        self.long(addr);
    }

    /// `MOVE.L (abs).L, An`
    pub fn move_l_abs_a(&mut self, addr: u32, an: u16) {
        self.word(0x2079 | ((an & 7) << 9));
        self.long(addr);
    }

    /// `MOVE.B Dn, (abs).L`
    pub fn move_b_d_abs(&mut self, dn: u16, addr: u32) {
        self.word(0x13C0 | (dn & 7));
        self.long(addr);
    }

    /// `MOVE.W Dn, (abs).L`
    pub fn move_w_d_abs(&mut self, dn: u16, addr: u32) {
        self.word(0x33C0 | (dn & 7));
        self.long(addr);
    }

    /// `MOVE.L Dn, (abs).L`
    pub fn move_l_d_abs(&mut self, dn: u16, addr: u32) {
        self.word(0x23C0 | (dn & 7));
        self.long(addr);
    }

    /// `MOVE.B Dn, Dm`
    pub fn move_b_d_d(&mut self, src: u16, dst: u16) {
        self.word(0x1000 | ((dst & 7) << 9) | (src & 7));
    }

    /// `MOVE.W Dn, Dm`
    pub fn move_w_d_d(&mut self, src: u16, dst: u16) {
        self.word(0x3000 | ((dst & 7) << 9) | (src & 7));
    }

    /// `MOVE.W Dn, (An)`
    pub fn move_w_d_ind(&mut self, dn: u16, an: u16) {
        self.word(0x3080 | ((an & 7) << 9) | (dn & 7));
    }

    /// `MOVE.B (An)+, (Am)+`
    pub fn move_b_post_post(&mut self, src_a: u16, dst_a: u16) {
        self.word(0x10D8 | ((dst_a & 7) << 9) | (src_a & 7));
    }

    /// `MOVE.L Dn, (An)+`
    pub fn move_l_d_post(&mut self, dn: u16, an: u16) {
        self.word(0x20C0 | ((an & 7) << 9) | (dn & 7));
    }

    /// `MOVE.W (An)+, Dn`
    pub fn move_w_post_d(&mut self, an: u16, dn: u16) {
        self.word(0x3018 | ((dn & 7) << 9) | (an & 7));
    }

    /// `MOVE.B (An)+, Dn`
    pub fn move_b_post_d(&mut self, an: u16, dn: u16) {
        self.word(0x1018 | ((dn & 7) << 9) | (an & 7));
    }

    /// `MOVE.B Dn, (An)+`
    pub fn move_b_d_post(&mut self, dn: u16, an: u16) {
        self.word(0x10C0 | ((an & 7) << 9) | (dn & 7));
    }

    /// `LSR.B #count, Dn` (`count` in `1..=8`; `8` encodes as `0`).
    pub fn lsr_b_imm_d(&mut self, count: u16, dn: u16) {
        let c = count & 7;
        self.word(0xE008 | (c << 9) | (dn & 7));
    }

    /// `MOVE.B (An), Dn`
    pub fn move_b_ind_d(&mut self, an: u16, dn: u16) {
        self.word(0x1010 | ((dn & 7) << 9) | (an & 7));
    }

    /// `MOVE.B Dn, (An)`
    pub fn move_b_d_ind(&mut self, dn: u16, an: u16) {
        self.word(0x1080 | ((an & 7) << 9) | (dn & 7));
    }

    /// `MOVE.B Dn, d16(An)`
    pub fn move_b_d_disp(&mut self, dn: u16, disp: i16, an: u16) {
        self.word(0x1140 | ((an & 7) << 9) | (dn & 7));
        self.word(disp as u16);
    }

    /// `MOVE.B d16(An), Dn`
    pub fn move_b_disp_d(&mut self, disp: i16, an: u16, dn: u16) {
        self.word(0x1028 | ((dn & 7) << 9) | (an & 7));
        self.word(disp as u16);
    }

    /// `CLR.B (abs).L`
    pub fn clr_b_abs(&mut self, addr: u32) {
        self.word(0x4239);
        self.long(addr);
    }

    /// `CLR.W (abs).L`
    pub fn clr_w_abs(&mut self, addr: u32) {
        self.word(0x4279);
        self.long(addr);
    }

    /// `CLR.L (An)+`
    pub fn clr_l_post(&mut self, an: u16) {
        self.word(0x4298 | (an & 7));
    }

    /// `TST.B (abs).L`
    pub fn tst_b_abs(&mut self, addr: u32) {
        self.word(0x4A39);
        self.long(addr);
    }

    /// `TST.B Dn`
    pub fn tst_b_d(&mut self, dn: u16) {
        self.word(0x4A00 | (dn & 7));
    }

    /// `NOT.B Dn`
    pub fn not_b_d(&mut self, dn: u16) {
        self.word(0x4600 | (dn & 7));
    }

    /// `ANDI.B #imm, Dn`
    pub fn andi_b_d(&mut self, imm: u8, dn: u16) {
        self.word(0x0200 | (dn & 7));
        self.word(u16::from(imm));
    }

    /// `AND.B Ds, Dd`
    pub fn and_b_d_d(&mut self, src: u16, dst: u16) {
        self.word(0xC000 | ((dst & 7) << 9) | (src & 7));
    }

    /// `EOR.B Ds, Dd`
    pub fn eor_b_d_d(&mut self, src: u16, dst: u16) {
        self.word(0xB100 | ((src & 7) << 9) | (dst & 7));
    }

    /// `OR.B Ds, Dd`
    pub fn or_b_d_d(&mut self, src: u16, dst: u16) {
        self.word(0x8000 | ((dst & 7) << 9) | (src & 7));
    }

    /// `ORI.B #imm, Dn`
    pub fn ori_b_d(&mut self, imm: u8, dn: u16) {
        self.word(dn & 7);
        self.word(u16::from(imm));
    }

    /// `ADDQ.W #q, Dn`
    pub fn addq_w_d(&mut self, q: u16, dn: u16) {
        self.word(0x5040 | ((q & 7) << 9) | (dn & 7));
    }

    /// `ADDQ.L #q, An`
    pub fn addq_l_a(&mut self, q: u16, an: u16) {
        self.word(0x5088 | ((q & 7) << 9) | (an & 7));
    }

    /// `ADDQ.B #q, (abs).L`
    pub fn addq_b_abs(&mut self, q: u16, addr: u32) {
        self.word(0x5039 | ((q & 7) << 9));
        self.long(addr);
    }

    /// `SUBQ.B #q, (abs).L`
    pub fn subq_b_abs(&mut self, q: u16, addr: u32) {
        self.word(0x5139 | ((q & 7) << 9));
        self.long(addr);
    }

    /// `CMP.B Ds, Dd` (computes `Dd - Ds` and updates flags)
    pub fn cmp_b_d_d(&mut self, src: u16, dst: u16) {
        self.word(0xB000 | ((dst & 7) << 9) | (src & 7));
    }

    /// `CMPI.B #imm, Dn`
    pub fn cmpi_b_d(&mut self, imm: u8, dn: u16) {
        self.word(0x0C00 | (dn & 7));
        self.word(u16::from(imm));
    }

    /// `CMPI.B #imm, (abs).L`
    pub fn cmpi_b_abs(&mut self, imm: u8, addr: u32) {
        self.word(0x0C39);
        self.word(u16::from(imm));
        self.long(addr);
    }

    /// `ABCD Dn, Dm` (BCD add `Dm = Dm + Dn + X`)
    pub fn abcd_d_d(&mut self, src: u16, dst: u16) {
        self.word(0xC100 | ((dst & 7) << 9) | (src & 7));
    }

    /// `SBCD Dn, Dm` (BCD subtract `Dm = Dm - Dn - X`)
    pub fn sbcd_d_d(&mut self, src: u16, dst: u16) {
        self.word(0x8100 | ((dst & 7) << 9) | (src & 7));
    }

    /// `ANDI.B #imm, CCR`
    pub fn andi_ccr(&mut self, imm: u8) {
        self.word(0x023C);
        self.word(u16::from(imm));
    }

    /// `CMPI.W #imm, Dn`
    pub fn cmpi_w_d(&mut self, imm: u16, dn: u16) {
        self.word(0x0C40 | (dn & 7));
        self.word(imm);
    }

    /// `CMP.W Ds, Dd`
    pub fn cmp_w_d_d(&mut self, src: u16, dst: u16) {
        self.word(0xB040 | ((dst & 7) << 9) | (src & 7));
    }

    /// `BTST #bit, Dn`
    pub fn btst_imm_d(&mut self, bit: u8, dn: u16) {
        self.word(0x0800 | (dn & 7));
        self.word(u16::from(bit));
    }

    /// `BTST #bit, (abs).L`
    pub fn btst_imm_abs(&mut self, bit: u8, addr: u32) {
        self.word(0x0839);
        self.word(u16::from(bit));
        self.long(addr);
    }

    /// `BSET #bit, Dn`
    pub fn bset_imm_d(&mut self, bit: u8, dn: u16) {
        self.word(0x08C0 | (dn & 7));
        self.word(u16::from(bit));
    }

    /// `BCLR #bit, (abs).L`
    pub fn bclr_imm_abs(&mut self, bit: u8, addr: u32) {
        self.word(0x08B9);
        self.word(u16::from(bit));
        self.long(addr);
    }

    /// `MOVEM.L D0-D7/A0-A6, -(A7)`
    pub fn push_all(&mut self) {
        self.word(0x48E7);
        self.word(0xFFFE);
    }

    /// `MOVEM.L (A7)+, D0-D7/A0-A6`
    pub fn pop_all(&mut self) {
        self.word(0x4CDF);
        self.word(0x7FFF);
    }

    /// `MOVEM.L mask, -(A7)` (pre-decrement mask: bit 15=D0..bit 8=D7, bit 7=A0..bit 0=A7)
    pub fn push_regs(&mut self, predec_mask: u16) {
        self.word(0x48E7);
        self.word(predec_mask);
    }

    /// `MOVEM.L (A7)+, mask` (post-inc mask: bit 0=D0..bit 7=D7, bit 8=A0..bit 15=A7)
    pub fn pop_regs(&mut self, postinc_mask: u16) {
        self.word(0x4CDF);
        self.word(postinc_mask);
    }

    /// `TRAP #v`
    pub fn trap(&mut self, v: u16) {
        self.word(0x4E40 | (v & 0xF));
    }

    /// `STOP #imm`
    pub fn stop(&mut self, imm: u16) {
        self.word(0x4E72);
        self.word(imm);
    }

    /// Resolve all branch/jump fixups and pad the ROM to `total_len` bytes.
    pub fn finish(mut self, total_len: usize) -> Vec<u8> {
        for fix in self.fixups {
            match fix {
                Fixup::Branch16 { pos, base, label } => {
                    let target = *self
                        .labels
                        .get(label)
                        .unwrap_or_else(|| panic!("undefined label: {label}"));
                    let diff = (target as i64) - (base as i64);
                    assert!(
                        (-32768..=32767).contains(&diff),
                        "branch to {label} out of 16-bit range ({diff})"
                    );
                    let w = (diff as i16).to_be_bytes();
                    self.buf[pos] = w[0];
                    self.buf[pos + 1] = w[1];
                }
                Fixup::Abs32 { pos, label } => {
                    let target = *self
                        .labels
                        .get(label)
                        .unwrap_or_else(|| panic!("undefined label: {label}"));
                    let l = target.to_be_bytes();
                    self.buf[pos..pos + 4].copy_from_slice(&l);
                }
            }
        }
        assert!(
            self.buf.len() <= total_len,
            "assembled ROM ({} bytes) exceeds target size ({total_len} bytes)",
            self.buf.len()
        );
        // Fill unused ROM tail with deterministic xorshift32 bytes rather than
        // constant $FF: some Neo Geo titles (e.g. KOF '98 at $C04200) index
        // into the System ROM as a PRNG entropy table and loop if every byte
        // is identical.
        let mut x: u32 = 0x6D2B_79F5;
        self.buf.reserve(total_len - self.buf.len());
        while self.buf.len() < total_len {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            self.buf.push((x >> 16) as u8);
        }
        self.buf
    }
}
