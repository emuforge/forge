//! Minimal, clean-room Motorola 68000 code emitter used to assemble the built-in
//! IGS PGM BIOS ROM directly from readable Rust source.

use std::collections::HashMap;

/// Relocation target for a 16-bit PC-relative branch or 32-bit absolute address.
enum Fixup {
    Branch16 { pos: usize, base: u32, label: &'static str },
    Abs32 { pos: usize, label: &'static str },
}

/// Small 68000 assembler targeting a ROM mapped at `origin` (`0x000000` for PGM BIOS).
pub(crate) struct Asm68k {
    origin: u32,
    buf: Vec<u8>,
    labels: HashMap<&'static str, u32>,
    fixups: Vec<Fixup>,
}

impl Asm68k {
    /// Creates a new assembler targeting `origin` with preallocated `capacity`.
    pub(crate) fn new(origin: u32, capacity: usize) -> Self {
        Self {
            origin,
            buf: Vec::with_capacity(capacity),
            labels: HashMap::new(),
            fixups: Vec::new(),
        }
    }

    /// Current 68000 program counter address.
    pub(crate) fn pc(&self) -> u32 {
        self.origin + self.buf.len() as u32
    }

    /// Emits a raw byte.
    pub(crate) fn byte(&mut self, b: u8) {
        self.buf.push(b);
    }

    /// Emits a slice of raw bytes.
    pub(crate) fn bytes(&mut self, data: &[u8]) {
        self.buf.extend_from_slice(data);
    }

    /// Emits a big-endian 16-bit word.
    pub(crate) fn word(&mut self, w: u16) {
        self.buf.extend_from_slice(&w.to_be_bytes());
    }

    /// Emits a big-endian 32-bit longword.
    pub(crate) fn long(&mut self, l: u32) {
        self.buf.extend_from_slice(&l.to_be_bytes());
    }

    /// Pads with `fill` bytes until `self.pc() == addr`.
    pub(crate) fn pad_to(&mut self, addr: u32, fill: u8) {
        assert!(addr >= self.pc(), "pad_to({addr:#08X}) is behind current PC ({:#08X})", self.pc());
        let count = (addr - self.pc()) as usize;
        self.buf.resize(self.buf.len() + count, fill);
    }

    /// Defines a label at the current PC.
    pub(crate) fn label(&mut self, name: &'static str) {
        let prev = self.labels.insert(name, self.pc());
        assert!(prev.is_none(), "duplicate label {name}");
    }

    /// Emits a 32-bit vector pointing to `label`.
    pub(crate) fn vec_label(&mut self, label: &'static str) {
        let pos = self.buf.len();
        self.long(0);
        self.fixups.push(Fixup::Abs32 { pos, label });
    }

    /// `RTS`
    pub(crate) fn rts(&mut self) {
        self.word(0x4E75);
    }

    /// `RTE`
    pub(crate) fn rte(&mut self) {
        self.word(0x4E73);
    }

    /// `STOP #imm16`
    pub(crate) fn stop(&mut self, sr: u16) {
        self.word(0x4E72);
        self.word(sr);
    }

    /// `MOVE #imm16, SR`
    pub(crate) fn move_imm_sr(&mut self, sr: u16) {
        self.word(0x46FC);
        self.word(sr);
    }

    /// `MOVE.B #imm8, (abs).L`
    pub(crate) fn move_b_imm_abs(&mut self, imm: u8, addr: u32) {
        self.word(0x13FC);
        self.word(u16::from(imm));
        self.long(addr);
    }

    /// `MOVE.W #imm16, (abs).L`
    pub(crate) fn move_w_imm_abs(&mut self, imm: u16, addr: u32) {
        self.word(0x33FC);
        self.word(imm);
        self.long(addr);
    }

    /// `CLR.W (abs).L`
    pub(crate) fn clr_w_abs(&mut self, addr: u32) {
        self.word(0x4279);
        self.long(addr);
    }

    /// `CLR.L (An)+`
    pub(crate) fn clr_l_post(&mut self, an: u16) {
        debug_assert!(an < 8);
        self.word(0x4298 | an);
    }

    /// `LEA (abs).L, An`
    pub(crate) fn lea_abs(&mut self, addr: u32, an: u16) {
        debug_assert!(an < 8);
        self.word(0x41F9 | (an << 9));
        self.long(addr);
    }

    /// `MOVE.L #imm32, Dn`
    pub(crate) fn move_l_imm_d(&mut self, imm: u32, dn: u16) {
        debug_assert!(dn < 8);
        self.word(0x203C | (dn << 9));
        self.long(imm);
    }

    /// `MOVEQ #imm8, Dn`
    pub(crate) fn moveq(&mut self, imm: i8, dn: u16) {
        debug_assert!(dn < 8);
        self.word(0x7000 | (dn << 9) | u16::from(imm as u8));
    }

    /// `MOVEA.L (abs).L, An`
    pub(crate) fn movea_l_abs(&mut self, addr: u32, an: u16) {
        debug_assert!(an < 8);
        self.word(0x2079 | (an << 9));
        self.long(addr);
    }

    /// `MOVE.L An, Dn`
    pub(crate) fn move_l_a_to_d(&mut self, an: u16, dn: u16) {
        debug_assert!(an < 8 && dn < 8);
        self.word(0x2008 | (dn << 9) | an);
    }

    /// `MOVEA.L Dn, An`
    pub(crate) fn movea_l_d_to_a(&mut self, dn: u16, an: u16) {
        debug_assert!(an < 8 && dn < 8);
        self.word(0x2040 | (an << 9) | dn);
    }

    /// `MOVE.L An, -(SP)`
    pub(crate) fn push_a(&mut self, an: u16) {
        debug_assert!(an < 8);
        self.word(0x2F08 | an);
    }

    /// `MOVEA.L (SP)+, An`
    pub(crate) fn pop_a(&mut self, an: u16) {
        debug_assert!(an < 8);
        self.word(0x205F | (an << 9));
    }

    /// `MOVE.L An, d16(SP)`
    pub(crate) fn move_l_a_disp_sp(&mut self, an: u16, disp: i16) {
        debug_assert!(an < 8);
        self.word(0x2F48 | an);
        self.word(disp as u16);
    }

    /// `SUBQ.L #imm, An` (`imm` in `1..=8`)
    pub(crate) fn subq_l_a(&mut self, imm: u16, an: u16) {
        debug_assert!((1..=8).contains(&imm) && an < 8);
        let q = (imm & 7) << 9;
        self.word(0x5188 | q | an);
    }

    /// `ADDQ.L #imm, An` (`imm` in `1..=8`)
    pub(crate) fn addq_l_a(&mut self, imm: u16, an: u16) {
        debug_assert!((1..=8).contains(&imm) && an < 8);
        let q = (imm & 7) << 9;
        self.word(0x5088 | q | an);
    }

    /// `SUBQ.L #1, Dn`
    pub(crate) fn subq_l_1_d(&mut self, dn: u16) {
        debug_assert!(dn < 8);
        self.word(0x5380 | dn);
    }

    /// `CMPA.L #imm32, An`
    pub(crate) fn cmpa_l_imm(&mut self, imm: u32, an: u16) {
        debug_assert!(an < 8);
        self.word(0xB1FC | (an << 9));
        self.long(imm);
    }

    /// `CMPI.L #imm32, Dn`
    pub(crate) fn cmpi_l_d(&mut self, imm: u32, dn: u16) {
        debug_assert!(dn < 8);
        self.word(0x0C80 | dn);
        self.long(imm);
    }

    /// `BTST #bit, Dn`
    pub(crate) fn btst_imm_d(&mut self, bit: u8, dn: u16) {
        debug_assert!(bit < 32 && dn < 8);
        self.word(0x0800 | dn);
        self.word(u16::from(bit));
    }

    /// `JMP (An)`
    pub(crate) fn jmp_ind(&mut self, an: u16) {
        debug_assert!(an < 8);
        self.word(0x4ED0 | an);
    }

    /// `BRA.W label`
    pub(crate) fn bra(&mut self, label: &'static str) {
        self.bcc(0x0, label);
    }

    /// `BEQ.W label`
    pub(crate) fn beq(&mut self, label: &'static str) {
        self.bcc(0x7, label);
    }

    /// `BNE.W label`
    pub(crate) fn bne(&mut self, label: &'static str) {
        self.bcc(0x6, label);
    }

    /// `BCS.W / BLO.W label` (unsigned `<`)
    pub(crate) fn blo(&mut self, label: &'static str) {
        self.bcc(0x5, label);
    }

    /// `BHI.W label` (unsigned `>`)
    pub(crate) fn bhi(&mut self, label: &'static str) {
        self.bcc(0x2, label);
    }

    fn bcc(&mut self, cond: u16, label: &'static str) {
        self.word(0x6000 | (cond << 8));
        let base = self.pc();
        let pos = self.buf.len();
        self.word(0);
        self.fixups.push(Fixup::Branch16 { pos, base, label });
    }

    /// Resolves all fixups and pads to `total_size` bytes with `pad_byte`.
    pub(crate) fn finish(mut self, total_size: usize, pad_byte: u8) -> Vec<u8> {
        for fixup in self.fixups {
            match fixup {
                Fixup::Branch16 { pos, base, label } => {
                    let target = *self
                        .labels
                        .get(label)
                        .unwrap_or_else(|| panic!("undefined label {label}"));
                    let delta = i64::from(target) - i64::from(base);
                    assert!(
                        (i64::from(i16::MIN)..=i64::from(i16::MAX)).contains(&delta),
                        "branch to {label} out of 16-bit range ({delta})"
                    );
                    let bytes = (delta as i16).to_be_bytes();
                    self.buf[pos] = bytes[0];
                    self.buf[pos + 1] = bytes[1];
                }
                Fixup::Abs32 { pos, label } => {
                    let target = *self
                        .labels
                        .get(label)
                        .unwrap_or_else(|| panic!("undefined label {label}"));
                    let bytes = target.to_be_bytes();
                    self.buf[pos..pos + 4].copy_from_slice(&bytes);
                }
            }
        }
        assert!(
            self.buf.len() <= total_size,
            "assembled ROM ({:#X}) exceeds target size ({:#X})",
            self.buf.len(),
            total_size
        );
        self.buf.resize(total_size, pad_byte);
        self.buf
    }
}
