//! Instruction decoder and cycle-accurate execution engine for the NMOS 6502, Rockwell
//! bit-manipulation extensions, and Data East DECO16 custom instructions.

use crate::decrypt::OpcodeDecryptor;
use crate::flag::{B, C, D, I, N, U, V, Z};
use crate::{Bus, Cpu, CustomOpAction, IllegalPolicy, TrapAction, TrapInfo};

/// Memory addressing modes for NMOS 6502 load, store, and read-modify-write instructions.
#[derive(Clone, Copy)]
enum Mode {
    /// Zero page: `$zp`.
    Zp,
    /// Zero page indexed by X: `$zp,X` (wraps within page 0).
    ZpX,
    /// Zero page indexed by Y: `$zp,Y` (wraps within page 0).
    ZpY,
    /// Absolute: `$abs`.
    Abs,
    /// Absolute indexed by X: `$abs,X`.
    AbsX,
    /// Absolute indexed by Y: `$abs,Y`.
    AbsY,
    /// Indexed indirect: `($zp,X)`.
    IndX,
    /// Indirect indexed: `($zp),Y`.
    IndY,
}

impl Cpu {
    /// Fetches, decrypts, and executes one instruction.
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, decryptor: &impl OpcodeDecryptor) {
        let opcode_pc = self.pc;
        let op = self.fetch_opcode(bus, decryptor);
        // Capture pre-instruction P for CLI, SEI, and PLP delayed IRQ polling.
        let prev_p = self.p;

        match op {
            // --- Control / Interrupts / Stack ---
            0x00 => {
                self.brk(bus);
                return;
            }
            0x08 => {
                // PHP
                self.dummy_operand(bus);
                self.push(bus, self.p | B | U);
            }
            0x20 => {
                // JSR abs
                self.jsr(bus);
            }
            0x28 => {
                // PLP
                self.dummy_operand(bus);
                let _ = self.stack_read(bus);
                self.s = self.s.wrapping_add(1);
                self.p = (self.stack_read(bus) & !B) | U;
                self.poll(prev_p);
                return;
            }
            0x40 => {
                // RTI
                self.dummy_operand(bus);
                let _ = self.stack_read(bus);
                self.s = self.s.wrapping_add(1);
                self.p = (self.stack_read(bus) & !B) | U;
                self.s = self.s.wrapping_add(1);
                let lo = self.stack_read(bus);
                self.s = self.s.wrapping_add(1);
                let hi = self.stack_read(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x48 => {
                // PHA
                self.dummy_operand(bus);
                self.push(bus, self.a);
            }
            0x4C => {
                // JMP abs
                let lo = self.fetch_operand(bus);
                let hi = self.fetch_operand(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
            }
            0x60 => {
                // RTS
                self.dummy_operand(bus);
                let _ = self.stack_read(bus);
                self.s = self.s.wrapping_add(1);
                let lo = self.stack_read(bus);
                self.s = self.s.wrapping_add(1);
                let hi = self.stack_read(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
                let _ = self.read(bus, self.pc);
                self.pc = self.pc.wrapping_add(1);
            }
            0x68 => {
                // PLA
                self.dummy_operand(bus);
                let _ = self.stack_read(bus);
                self.s = self.s.wrapping_add(1);
                let v = self.stack_read(bus);
                self.lda(v);
            }
            0x6C => {
                // JMP (abs) - NMOS 6502 page-wrap bug when pointer low byte is $FF.
                let lo = self.fetch_operand(bus);
                let hi = self.fetch_operand(bus);
                let ptr = u16::from_le_bytes([lo, hi]);
                let target_lo = self.read(bus, ptr);
                let ptr_hi = (ptr & 0xFF00) | u16::from(lo.wrapping_add(1));
                let target_hi = self.read(bus, ptr_hi);
                self.pc = u16::from_le_bytes([target_lo, target_hi]);
            }

            // --- Branches ---
            0x10 => {
                self.branch(bus, self.p & N == 0);
                return;
            }
            0x30 => {
                self.branch(bus, self.p & N != 0);
                return;
            }
            0x50 => {
                self.branch(bus, self.p & V == 0);
                return;
            }
            0x70 => {
                self.branch(bus, self.p & V != 0);
                return;
            }
            0x90 => {
                self.branch(bus, self.p & C == 0);
                return;
            }
            0xB0 => {
                self.branch(bus, self.p & C != 0);
                return;
            }
            0xD0 => {
                self.branch(bus, self.p & Z == 0);
                return;
            }
            0xF0 => {
                self.branch(bus, self.p & Z != 0);
                return;
            }

            // --- Flag operations ---
            0x18 => {
                // CLC
                self.dummy_operand(bus);
                self.set_flag(C, false);
            }
            0x38 => {
                // SEC
                self.dummy_operand(bus);
                self.set_flag(C, true);
            }
            0x58 => {
                // CLI (poll uses pre-instruction I flag)
                self.dummy_operand(bus);
                self.set_flag(I, false);
                self.poll(prev_p);
                return;
            }
            0x78 => {
                // SEI (poll uses pre-instruction I flag)
                self.dummy_operand(bus);
                self.set_flag(I, true);
                self.poll(prev_p);
                return;
            }
            0xB8 => {
                // CLV
                self.dummy_operand(bus);
                self.set_flag(V, false);
            }
            0xD8 => {
                // CLD
                self.dummy_operand(bus);
                self.set_flag(D, false);
            }
            0xF8 => {
                // SED
                self.dummy_operand(bus);
                self.set_flag(D, true);
            }

            // --- Register transfers & increments/decrements ---
            0x88 => {
                // DEY
                self.dummy_operand(bus);
                self.y = self.dec(self.y);
            }
            0x8A => {
                // TXA
                self.dummy_operand(bus);
                self.lda(self.x);
            }
            0x98 => {
                // TYA
                self.dummy_operand(bus);
                self.lda(self.y);
            }
            0x9A => {
                // TXS (does not affect flags)
                self.dummy_operand(bus);
                self.s = self.x;
            }
            0xA8 => {
                // TAY
                self.dummy_operand(bus);
                self.ldy(self.a);
            }
            0xAA => {
                // TAX
                self.dummy_operand(bus);
                self.ldx(self.a);
            }
            0xBA => {
                // TSX
                self.dummy_operand(bus);
                self.ldx(self.s);
            }
            0xC8 => {
                // INY
                self.dummy_operand(bus);
                self.y = self.inc(self.y);
            }
            0xCA => {
                // DEX
                self.dummy_operand(bus);
                self.x = self.dec(self.x);
            }
            0xE8 => {
                // INX
                self.dummy_operand(bus);
                self.x = self.inc(self.x);
            }
            0xEA => {
                // NOP
                self.dummy_operand(bus);
            }

            // --- ORA ---
            0x01 => {
                let v = self.load(bus, Mode::IndX);
                self.ora(v);
            }
            0x05 => {
                let v = self.load(bus, Mode::Zp);
                self.ora(v);
            }
            0x09 => {
                let v = self.fetch_operand(bus);
                self.ora(v);
            }
            0x0D => {
                let v = self.load(bus, Mode::Abs);
                self.ora(v);
            }
            0x11 => {
                let v = self.load(bus, Mode::IndY);
                self.ora(v);
            }
            0x15 => {
                let v = self.load(bus, Mode::ZpX);
                self.ora(v);
            }
            0x19 => {
                let v = self.load(bus, Mode::AbsY);
                self.ora(v);
            }
            0x1D => {
                let v = self.load(bus, Mode::AbsX);
                self.ora(v);
            }

            // --- AND ---
            0x21 => {
                let v = self.load(bus, Mode::IndX);
                self.and(v);
            }
            0x25 => {
                let v = self.load(bus, Mode::Zp);
                self.and(v);
            }
            0x29 => {
                let v = self.fetch_operand(bus);
                self.and(v);
            }
            0x2D => {
                let v = self.load(bus, Mode::Abs);
                self.and(v);
            }
            0x31 => {
                let v = self.load(bus, Mode::IndY);
                self.and(v);
            }
            0x35 => {
                let v = self.load(bus, Mode::ZpX);
                self.and(v);
            }
            0x39 => {
                let v = self.load(bus, Mode::AbsY);
                self.and(v);
            }
            0x3D => {
                let v = self.load(bus, Mode::AbsX);
                self.and(v);
            }

            // --- EOR ---
            0x41 => {
                let v = self.load(bus, Mode::IndX);
                self.eor(v);
            }
            0x45 => {
                let v = self.load(bus, Mode::Zp);
                self.eor(v);
            }
            0x49 => {
                let v = self.fetch_operand(bus);
                self.eor(v);
            }
            0x4D => {
                let v = self.load(bus, Mode::Abs);
                self.eor(v);
            }
            0x51 => {
                let v = self.load(bus, Mode::IndY);
                self.eor(v);
            }
            0x55 => {
                let v = self.load(bus, Mode::ZpX);
                self.eor(v);
            }
            0x59 => {
                let v = self.load(bus, Mode::AbsY);
                self.eor(v);
            }
            0x5D => {
                let v = self.load(bus, Mode::AbsX);
                self.eor(v);
            }

            // --- ADC ---
            0x61 => {
                let v = self.load(bus, Mode::IndX);
                self.adc(v);
            }
            0x65 => {
                let v = self.load(bus, Mode::Zp);
                self.adc(v);
            }
            0x69 => {
                let v = self.fetch_operand(bus);
                self.adc(v);
            }
            0x6D => {
                let v = self.load(bus, Mode::Abs);
                self.adc(v);
            }
            0x71 => {
                let v = self.load(bus, Mode::IndY);
                self.adc(v);
            }
            0x75 => {
                let v = self.load(bus, Mode::ZpX);
                self.adc(v);
            }
            0x79 => {
                let v = self.load(bus, Mode::AbsY);
                self.adc(v);
            }
            0x7D => {
                let v = self.load(bus, Mode::AbsX);
                self.adc(v);
            }

            // --- STA / STX / STY ---
            0x81 => self.store(bus, Mode::IndX, self.a),
            0x84 => self.store(bus, Mode::Zp, self.y),
            0x85 => self.store(bus, Mode::Zp, self.a),
            0x86 => self.store(bus, Mode::Zp, self.x),
            0x8C => self.store(bus, Mode::Abs, self.y),
            0x8D => self.store(bus, Mode::Abs, self.a),
            0x8E => self.store(bus, Mode::Abs, self.x),
            0x91 => self.store(bus, Mode::IndY, self.a),
            0x94 => self.store(bus, Mode::ZpX, self.y),
            0x95 => self.store(bus, Mode::ZpX, self.a),
            0x96 => self.store(bus, Mode::ZpY, self.x),
            0x99 => self.store(bus, Mode::AbsY, self.a),
            0x9D => self.store(bus, Mode::AbsX, self.a),

            // --- LDA / LDX / LDY ---
            0xA0 => {
                let v = self.fetch_operand(bus);
                self.ldy(v);
            }
            0xA1 => {
                let v = self.load(bus, Mode::IndX);
                self.lda(v);
            }
            0xA2 => {
                let v = self.fetch_operand(bus);
                self.ldx(v);
            }
            0xA4 => {
                let v = self.load(bus, Mode::Zp);
                self.ldy(v);
            }
            0xA5 => {
                let v = self.load(bus, Mode::Zp);
                self.lda(v);
            }
            0xA6 => {
                let v = self.load(bus, Mode::Zp);
                self.ldx(v);
            }
            0xA9 => {
                let v = self.fetch_operand(bus);
                self.lda(v);
            }
            0xAC => {
                let v = self.load(bus, Mode::Abs);
                self.ldy(v);
            }
            0xAD => {
                let v = self.load(bus, Mode::Abs);
                self.lda(v);
            }
            0xAE => {
                let v = self.load(bus, Mode::Abs);
                self.ldx(v);
            }
            0xB1 => {
                let v = self.load(bus, Mode::IndY);
                self.lda(v);
            }
            0xB4 => {
                let v = self.load(bus, Mode::ZpX);
                self.ldy(v);
            }
            0xB5 => {
                let v = self.load(bus, Mode::ZpX);
                self.lda(v);
            }
            0xB6 => {
                let v = self.load(bus, Mode::ZpY);
                self.ldx(v);
            }
            0xB9 => {
                let v = self.load(bus, Mode::AbsY);
                self.lda(v);
            }
            0xBC => {
                let v = self.load(bus, Mode::AbsX);
                self.ldy(v);
            }
            0xBD => {
                let v = self.load(bus, Mode::AbsX);
                self.lda(v);
            }
            0xBE => {
                let v = self.load(bus, Mode::AbsY);
                self.ldx(v);
            }

            // --- BIT ---
            0x24 => {
                let v = self.load(bus, Mode::Zp);
                self.bit(v);
            }
            0x2C => {
                let v = self.load(bus, Mode::Abs);
                self.bit(v);
            }

            // --- CMP / CPX / CPY ---
            0xC0 => {
                let v = self.fetch_operand(bus);
                self.compare(self.y, v);
            }
            0xC1 => {
                let v = self.load(bus, Mode::IndX);
                self.compare(self.a, v);
            }
            0xC4 => {
                let v = self.load(bus, Mode::Zp);
                self.compare(self.y, v);
            }
            0xC5 => {
                let v = self.load(bus, Mode::Zp);
                self.compare(self.a, v);
            }
            0xC9 => {
                let v = self.fetch_operand(bus);
                self.compare(self.a, v);
            }
            0xCC => {
                let v = self.load(bus, Mode::Abs);
                self.compare(self.y, v);
            }
            0xCD => {
                let v = self.load(bus, Mode::Abs);
                self.compare(self.a, v);
            }
            0xD1 => {
                let v = self.load(bus, Mode::IndY);
                self.compare(self.a, v);
            }
            0xD5 => {
                let v = self.load(bus, Mode::ZpX);
                self.compare(self.a, v);
            }
            0xD9 => {
                let v = self.load(bus, Mode::AbsY);
                self.compare(self.a, v);
            }
            0xDD => {
                let v = self.load(bus, Mode::AbsX);
                self.compare(self.a, v);
            }
            0xE0 => {
                let v = self.fetch_operand(bus);
                self.compare(self.x, v);
            }
            0xE4 => {
                let v = self.load(bus, Mode::Zp);
                self.compare(self.x, v);
            }
            0xEC => {
                let v = self.load(bus, Mode::Abs);
                self.compare(self.x, v);
            }

            // --- SBC ---
            0xE1 => {
                let v = self.load(bus, Mode::IndX);
                self.sbc(v);
            }
            0xE5 => {
                let v = self.load(bus, Mode::Zp);
                self.sbc(v);
            }
            0xE9 => {
                let v = self.fetch_operand(bus);
                self.sbc(v);
            }
            0xED => {
                let v = self.load(bus, Mode::Abs);
                self.sbc(v);
            }
            0xF1 => {
                let v = self.load(bus, Mode::IndY);
                self.sbc(v);
            }
            0xF5 => {
                let v = self.load(bus, Mode::ZpX);
                self.sbc(v);
            }
            0xF9 => {
                let v = self.load(bus, Mode::AbsY);
                self.sbc(v);
            }
            0xFD => {
                let v = self.load(bus, Mode::AbsX);
                self.sbc(v);
            }

            // --- Shifts / Rotates / INC / DEC ---
            0x06 => self.modify(bus, Mode::Zp, Self::asl),
            0x0A => {
                self.dummy_operand(bus);
                self.a = self.asl(self.a);
            }
            0x0E => self.modify(bus, Mode::Abs, Self::asl),
            0x16 => self.modify(bus, Mode::ZpX, Self::asl),
            0x1E => self.modify(bus, Mode::AbsX, Self::asl),

            0x26 => self.modify(bus, Mode::Zp, Self::rol),
            0x2A => {
                self.dummy_operand(bus);
                self.a = self.rol(self.a);
            }
            0x2E => self.modify(bus, Mode::Abs, Self::rol),
            0x36 => self.modify(bus, Mode::ZpX, Self::rol),
            0x3E => self.modify(bus, Mode::AbsX, Self::rol),

            0x46 => self.modify(bus, Mode::Zp, Self::lsr),
            0x4A => {
                self.dummy_operand(bus);
                self.a = self.lsr(self.a);
            }
            0x4E => self.modify(bus, Mode::Abs, Self::lsr),
            0x56 => self.modify(bus, Mode::ZpX, Self::lsr),
            0x5E => self.modify(bus, Mode::AbsX, Self::lsr),

            0x66 => self.modify(bus, Mode::Zp, Self::ror),
            0x6A => {
                self.dummy_operand(bus);
                self.a = self.ror(self.a);
            }
            0x6E => self.modify(bus, Mode::Abs, Self::ror),
            0x76 => self.modify(bus, Mode::ZpX, Self::ror),
            0x7E => self.modify(bus, Mode::AbsX, Self::ror),

            0xC6 => self.modify(bus, Mode::Zp, Self::dec),
            0xCE => self.modify(bus, Mode::Abs, Self::dec),
            0xD6 => self.modify(bus, Mode::ZpX, Self::dec),
            0xDE => self.modify(bus, Mode::AbsX, Self::dec),

            0xE6 => self.modify(bus, Mode::Zp, Self::inc),
            0xEE => self.modify(bus, Mode::Abs, Self::inc),
            0xF6 => self.modify(bus, Mode::ZpX, Self::inc),
            0xFE => self.modify(bus, Mode::AbsX, Self::inc),

            // --- DECO16 VBL ($8F) / Rockwell BBS0 ($8F) ---
            0x8F if self.config.vbl_opcode => {
                self.exec_vbl(bus);
                return;
            }

            // --- DECO16 custom opcodes ($0B, $2B, $3F, $4B, $67, $87, $BB) ---
            0x0B | 0x2B | 0x3F | 0x4B | 0x67 | 0x87 | 0xBB if self.config.deco16_custom_ops => {
                self.exec_deco_custom(bus, op, opcode_pc);
                return;
            }

            // --- Rockwell RMB0..RMB7 ($07..$77) ---
            0x07 | 0x17 | 0x27 | 0x37 | 0x47 | 0x57 | 0x67 | 0x77
                if self.config.rockwell_bit_ops =>
            {
                let bit = op >> 4;
                self.exec_rmb(bus, bit);
            }

            // --- Rockwell SMB0..SMB7 ($87..$F7) ---
            0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7
                if self.config.rockwell_bit_ops =>
            {
                let bit = (op - 0x87) >> 4;
                self.exec_smb(bus, bit);
            }

            // --- Rockwell BBR0..BBR7 ($0F..$7F) ---
            0x0F | 0x1F | 0x2F | 0x3F | 0x4F | 0x5F | 0x6F | 0x7F
                if self.config.rockwell_bit_ops =>
            {
                let bit = op >> 4;
                self.exec_bit_branch(bus, bit, false);
                return;
            }

            // --- Rockwell BBS0..BBS7 ($8F..$FF) ---
            0x8F | 0x9F | 0xAF | 0xBF | 0xCF | 0xDF | 0xEF | 0xFF
                if self.config.rockwell_bit_ops =>
            {
                let bit = (op - 0x8F) >> 4;
                self.exec_bit_branch(bus, bit, true);
                return;
            }

            // --- Unimplemented / illegal opcodes ---
            _ => {
                self.exec_illegal(bus, op, opcode_pc);
                return;
            }
        }

        self.poll(self.p);
    }

    /// `BRK`: 7-cycle software interrupt pushing `PC + 2` and `P | B | U`.
    fn brk(&mut self, bus: &mut impl Bus) {
        let _ = self.fetch_operand(bus);
        self.run_interrupt(bus, true);
    }

    /// `JSR abs`: 6-cycle subroutine call pushing return address minus 1.
    fn jsr(&mut self, bus: &mut impl Bus) {
        let lo = self.fetch_operand(bus);
        let _ = self.stack_read(bus);
        let [ret_lo, ret_hi] = self.pc.to_le_bytes();
        self.push(bus, ret_hi);
        self.push(bus, ret_lo);
        let hi = self.fetch_operand(bus);
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    /// Conditional relative branch (2 cycles not taken, 3 taken same page, 4 taken cross-page).
    fn branch(&mut self, bus: &mut impl Bus, take: bool) {
        let offset = self.fetch_operand(bus);
        if !take {
            self.poll(self.p);
            return;
        }
        let target = self.pc.wrapping_add(i16::from(offset as i8) as u16);
        let same_page = (target & 0xFF00) == (self.pc & 0xFF00);
        if same_page {
            // Taken same-page branch polls interrupts during cycle 2.
            self.poll(self.p);
            let _ = self.dummy_operand(bus);
            self.pc = target;
        } else {
            let _ = self.dummy_operand(bus);
            let fixed = (self.pc & 0xFF00) | (target & 0x00FF);
            let _ = self.read(bus, fixed);
            self.pc = target;
            self.poll(self.p);
        }
    }

    /// Resolves an effective address for read or write instructions.
    fn effective_address(&mut self, bus: &mut impl Bus, mode: Mode, always_fix: bool) -> u16 {
        match mode {
            Mode::Zp => u16::from(self.fetch_operand(bus)),
            Mode::ZpX => {
                let zp = self.fetch_operand(bus);
                let _ = self.read(bus, u16::from(zp));
                u16::from(zp.wrapping_add(self.x))
            }
            Mode::ZpY => {
                let zp = self.fetch_operand(bus);
                let _ = self.read(bus, u16::from(zp));
                u16::from(zp.wrapping_add(self.y))
            }
            Mode::Abs => {
                let lo = self.fetch_operand(bus);
                let hi = self.fetch_operand(bus);
                u16::from_le_bytes([lo, hi])
            }
            Mode::AbsX => self.indexed_abs(bus, self.x, always_fix),
            Mode::AbsY => self.indexed_abs(bus, self.y, always_fix),
            Mode::IndX => {
                let base = self.fetch_operand(bus);
                let _ = self.read(bus, u16::from(base));
                let ptr = base.wrapping_add(self.x);
                let lo = self.read(bus, u16::from(ptr));
                let hi = self.read(bus, u16::from(ptr.wrapping_add(1)));
                u16::from_le_bytes([lo, hi])
            }
            Mode::IndY => {
                let zp = self.fetch_operand(bus);
                let lo = self.read(bus, u16::from(zp));
                let hi = self.read(bus, u16::from(zp.wrapping_add(1)));
                let low_sum = u16::from(lo) + u16::from(self.y);
                let fixed = u16::from_le_bytes([low_sum as u8, hi]);
                let addr = u16::from_le_bytes([lo, hi]).wrapping_add(u16::from(self.y));
                if always_fix || low_sum > 0xFF {
                    let _ = self.read(bus, fixed);
                }
                addr
            }
        }
    }

    /// Computes `abs + index`, issuing the dummy page-fix read when crossing a page or when
    /// `always_fix` is true (stores and read-modify-write instructions).
    fn indexed_abs(&mut self, bus: &mut impl Bus, index: u8, always_fix: bool) -> u16 {
        let lo = self.fetch_operand(bus);
        let hi = self.fetch_operand(bus);
        let low_sum = u16::from(lo) + u16::from(index);
        let fixed = u16::from_le_bytes([low_sum as u8, hi]);
        let addr = u16::from_le_bytes([lo, hi]).wrapping_add(u16::from(index));
        if always_fix || low_sum > 0xFF {
            let _ = self.read(bus, fixed);
        }
        addr
    }

    /// Reads an operand byte using `mode`.
    fn load(&mut self, bus: &mut impl Bus, mode: Mode) -> u8 {
        let addr = self.effective_address(bus, mode, false);
        self.read(bus, addr)
    }

    /// Stores `value` using `mode`.
    fn store(&mut self, bus: &mut impl Bus, mode: Mode, value: u8) {
        let addr = self.effective_address(bus, mode, true);
        self.write(bus, addr, value);
    }

    /// Read-modify-write instruction using `mode` (with NMOS 6502 dummy write-back of the
    /// unmodified value before writing the modified value).
    fn modify(&mut self, bus: &mut impl Bus, mode: Mode, op: fn(&mut Self, u8) -> u8) {
        let addr = self.effective_address(bus, mode, true);
        let value = self.read(bus, addr);
        self.write(bus, addr, value);
        let result = op(self, value);
        self.write(bus, addr, result);
    }

    /// Rockwell `RMBn zp`: clears bit `bit` in zero-page memory without affecting flags (5 cycles).
    fn exec_rmb(&mut self, bus: &mut impl Bus, bit: u8) {
        let addr = u16::from(self.fetch_operand(bus));
        let value = self.read(bus, addr);
        let _ = self.read(bus, addr);
        self.write(bus, addr, value & !(1u8 << (bit & 7)));
    }

    /// Rockwell `SMBn zp`: sets bit `bit` in zero-page memory without affecting flags (5 cycles).
    fn exec_smb(&mut self, bus: &mut impl Bus, bit: u8) {
        let addr = u16::from(self.fetch_operand(bus));
        let value = self.read(bus, addr);
        let _ = self.read(bus, addr);
        self.write(bus, addr, value | (1u8 << (bit & 7)));
    }

    /// Rockwell `BBRn` (`branch_if_set == false`) / `BBSn` (`branch_if_set == true`):
    /// branches on zero-page bit without affecting flags (5/6/7 cycles).
    fn exec_bit_branch(&mut self, bus: &mut impl Bus, bit: u8, branch_if_set: bool) {
        let zp = u16::from(self.fetch_operand(bus));
        let value = self.read(bus, zp);
        let _ = self.read(bus, zp);
        let offset = self.fetch_operand(bus);
        let is_set = (value & (1u8 << (bit & 7))) != 0;
        if is_set == branch_if_set {
            let target = self.pc.wrapping_add(i16::from(offset as i8) as u16);
            let same_page = (target & 0xFF00) == (self.pc & 0xFF00);
            if same_page {
                self.poll(self.p);
                let _ = self.dummy_operand(bus);
                self.pc = target;
            } else {
                let _ = self.dummy_operand(bus);
                let fixed = (self.pc & 0xFF00) | (target & 0x00FF);
                let _ = self.read(bus, fixed);
                self.pc = target;
                self.poll(self.p);
            }
        } else {
            self.poll(self.p);
        }
    }

    /// DECO16 `VBL` (`$8F lo hi`): 3-byte vertical-blank / special I/O transfer instruction.
    fn exec_vbl(&mut self, bus: &mut impl Bus) {
        let lo = self.fetch_operand(bus);
        let hi = self.fetch_operand(bus);
        let addr = u16::from_le_bytes([lo, hi]);
        let wait = self.run_vbl_cycle(bus, addr);
        if wait {
            self.waiting_vbl = true;
        }
        self.poll(self.p);
    }

    /// DECO16 custom I/O and trap opcodes (`$0B`, `$2B`, `$3F`, `$4B`, `$67`, `$87`, `$BB`).
    fn exec_deco_custom(&mut self, bus: &mut impl Bus, opcode: u8, opcode_pc: u16) {
        let info = self.trap_info(opcode, opcode_pc);
        match bus.deco_custom_op(info) {
            CustomOpAction::Complete { set_a, extra_bytes, extra_cycles } => {
                for _ in 0..extra_bytes {
                    let _ = self.fetch_operand(bus);
                }
                if let Some(value) = set_a {
                    self.lda(value);
                }
                for _ in 0..extra_cycles {
                    self.idle_cycle(bus);
                }
                self.poll(self.p);
            }
            CustomOpAction::Vector(vec) => {
                self.run_trap_vector(bus, vec);
            }
            CustomOpAction::Illegal => {
                self.exec_illegal(bus, opcode, opcode_pc);
            }
            CustomOpAction::Default => match opcode {
                0x67 => {
                    // DECO16 I/O write: port = imm8, writes A to I/O space (3 cycles).
                    let port = self.fetch_operand(bus);
                    self.write_io(bus, u16::from(port), self.a);
                    self.poll(self.p);
                }
                0x87 => {
                    // DECO16 I/O read: port = imm8, reads I/O space into A and updates N/Z (3 cycles).
                    let port = self.fetch_operand(bus);
                    let value = self.read_io(bus, u16::from(port));
                    self.lda(value);
                    self.poll(self.p);
                }
                _ => {
                    self.exec_illegal(bus, opcode, opcode_pc);
                }
            },
        }
    }

    /// Handles an unimplemented or illegal opcode via [`Bus::illegal_opcode`] and
    /// [`crate::Config::illegal_policy`].
    fn exec_illegal(&mut self, bus: &mut impl Bus, opcode: u8, opcode_pc: u16) {
        let info = self.trap_info(opcode, opcode_pc);
        match bus.illegal_opcode(info) {
            TrapAction::Nop { cycles } => {
                let extra = cycles.saturating_sub(1).max(1);
                for _ in 0..extra {
                    self.idle_cycle(bus);
                }
                self.poll(self.p);
            }
            TrapAction::Handled { extra_bytes, extra_cycles } => {
                for _ in 0..extra_bytes {
                    let _ = self.fetch_operand(bus);
                }
                for _ in 0..extra_cycles {
                    self.idle_cycle(bus);
                }
                self.poll(self.p);
            }
            TrapAction::Vector(vec) => {
                self.run_trap_vector(bus, vec);
            }
            TrapAction::Halt => {
                self.halted = true;
            }
            TrapAction::Default => match self.config.illegal_policy {
                IllegalPolicy::Nop => {
                    self.dummy_operand(bus);
                    self.poll(self.p);
                }
                IllegalPolicy::TrapVector => {
                    self.run_trap_vector(bus, self.config.trap_vector);
                }
                IllegalPolicy::Halt => {
                    self.halted = true;
                }
            },
        }
    }

    /// Snapshot of architectural registers at the moment a custom or illegal opcode fires.
    #[inline]
    fn trap_info(&self, opcode: u8, pc: u16) -> TrapInfo {
        TrapInfo { opcode, pc, a: self.a, x: self.x, y: self.y, s: self.s, p: self.p }
    }
}
