//! CMOS 65SC02 (GTE/WDC G65SC02, as in Atari Lynx's Mikey) instruction execution.
//!
//! Written from public G65SC02 / WDC 65C02 data sheets and Bruce Clark's *Decimal Mode*
//! (6502.org tutorials, Appendix A, 65C02 sequences):
//! - Adds `BRA`, `PHX`/`PLX`, `PHY`/`PLY`, `STZ`, `TRB`/`TSB`, `INC A`/`DEC A`, `(zp)`
//!   indirect, `JMP (abs,X)`, `BIT #imm`/`zp,X`/`abs,X`.
//! - Fixes `JMP (abs)` page crossing (6 cycles), CMOS RMW dummy reads (no spurious write),
//!   6-cycle `ASL`/`LSR`/`ROL`/`ROR abs,X` when no page is crossed, and CMOS decimal `ADC`/`SBC`
//!   (+1 cycle, N and Z from the adjusted BCD result).
//! - Clears `D` on reset, IRQ, NMI and BRK (handled in [`Cpu::run_interrupt`] / `run_reset`).
//! - Omits Rockwell `RMB`/`SMB`/`BBR`/`BBS` and WDC `WAI`/`STP`; all undefined opcodes are
//!   NOPs with their documented 65SC02 byte lengths and cycle counts (no JAM opcodes).

use crate::execute::Mode;
use crate::flag::{B, C, D, I, N, U, V, Z};
use crate::{Bus, Cpu};

impl Cpu {
    /// Executes one fetched opcode on the CMOS 65SC02.
    pub(crate) fn execute_cmos(&mut self, bus: &mut impl Bus, op: u8) {
        // The flags before the instruction, for the poll of CLI, SEI and PLP.
        let p = self.p;
        match op {
            // BRK
            0x00 => {
                self.brk(bus);
                return;
            }
            // ORA (d,X)
            0x01 => {
                let value = self.load(bus, Mode::IndX);
                self.ora(value);
            }
            // TSB d
            0x04 => self.modify_cmos(bus, Mode::Zp, true, Self::tsb),
            // ORA d
            0x05 => {
                let value = self.load(bus, Mode::Zp);
                self.ora(value);
            }
            // ASL d
            0x06 => self.modify_cmos(bus, Mode::Zp, true, Self::asl),
            // PHP
            0x08 => {
                self.idle(bus);
                self.push(bus, self.p | B | U);
            }
            // ORA #i
            0x09 => {
                let value = self.fetch(bus);
                self.ora(value);
            }
            // ASL A
            0x0A => {
                self.idle(bus);
                self.a = self.asl(self.a);
            }
            // TSB a
            0x0C => self.modify_cmos(bus, Mode::Abs, true, Self::tsb),
            // ORA a
            0x0D => {
                let value = self.load(bus, Mode::Abs);
                self.ora(value);
            }
            // ASL a
            0x0E => self.modify_cmos(bus, Mode::Abs, true, Self::asl),
            // BPL
            0x10 => {
                self.branch(bus, self.p & N == 0);
                return;
            }
            // ORA (d),Y
            0x11 => {
                let value = self.load(bus, Mode::IndY);
                self.ora(value);
            }
            // ORA (d)
            0x12 => {
                let value = self.load(bus, Mode::IndZp);
                self.ora(value);
            }
            // TRB d
            0x14 => self.modify_cmos(bus, Mode::Zp, true, Self::trb),
            // ORA d,X
            0x15 => {
                let value = self.load(bus, Mode::ZpX);
                self.ora(value);
            }
            // ASL d,X
            0x16 => self.modify_cmos(bus, Mode::ZpX, true, Self::asl),
            // CLC
            0x18 => {
                self.idle(bus);
                self.p &= !C;
            }
            // ORA a,Y
            0x19 => {
                let value = self.load(bus, Mode::AbsY);
                self.ora(value);
            }
            // INC A
            0x1A => {
                self.idle(bus);
                self.a = self.inc(self.a);
            }
            // TRB a
            0x1C => self.modify_cmos(bus, Mode::Abs, true, Self::trb),
            // ORA a,X
            0x1D => {
                let value = self.load(bus, Mode::AbsX);
                self.ora(value);
            }
            // ASL a,X (6 cycles on CMOS when no page is crossed, 7 when crossed)
            0x1E => self.modify_cmos(bus, Mode::AbsX, false, Self::asl),
            // JSR a
            0x20 => self.jsr(bus),
            // AND (d,X)
            0x21 => {
                let value = self.load(bus, Mode::IndX);
                self.and(value);
            }
            // BIT d
            0x24 => {
                let value = self.load(bus, Mode::Zp);
                self.bit(value);
            }
            // AND d
            0x25 => {
                let value = self.load(bus, Mode::Zp);
                self.and(value);
            }
            // ROL d
            0x26 => self.modify_cmos(bus, Mode::Zp, true, Self::rol),
            // PLP
            0x28 => {
                self.pull_p(bus);
                self.poll(p);
                return;
            }
            // AND #i
            0x29 => {
                let value = self.fetch(bus);
                self.and(value);
            }
            // ROL A
            0x2A => {
                self.idle(bus);
                self.a = self.rol(self.a);
            }
            // BIT a
            0x2C => {
                let value = self.load(bus, Mode::Abs);
                self.bit(value);
            }
            // AND a
            0x2D => {
                let value = self.load(bus, Mode::Abs);
                self.and(value);
            }
            // ROL a
            0x2E => self.modify_cmos(bus, Mode::Abs, true, Self::rol),
            // BMI
            0x30 => {
                self.branch(bus, self.p & N != 0);
                return;
            }
            // AND (d),Y
            0x31 => {
                let value = self.load(bus, Mode::IndY);
                self.and(value);
            }
            // AND (d)
            0x32 => {
                let value = self.load(bus, Mode::IndZp);
                self.and(value);
            }
            // BIT d,X
            0x34 => {
                let value = self.load(bus, Mode::ZpX);
                self.bit(value);
            }
            // AND d,X
            0x35 => {
                let value = self.load(bus, Mode::ZpX);
                self.and(value);
            }
            // ROL d,X
            0x36 => self.modify_cmos(bus, Mode::ZpX, true, Self::rol),
            // SEC
            0x38 => {
                self.idle(bus);
                self.p |= C;
            }
            // AND a,Y
            0x39 => {
                let value = self.load(bus, Mode::AbsY);
                self.and(value);
            }
            // DEC A
            0x3A => {
                self.idle(bus);
                self.a = self.dec(self.a);
            }
            // BIT a,X
            0x3C => {
                let value = self.load(bus, Mode::AbsX);
                self.bit(value);
            }
            // AND a,X
            0x3D => {
                let value = self.load(bus, Mode::AbsX);
                self.and(value);
            }
            // ROL a,X (6/7 cycles on CMOS)
            0x3E => self.modify_cmos(bus, Mode::AbsX, false, Self::rol),
            // RTI
            0x40 => self.rti(bus),
            // EOR (d,X)
            0x41 => {
                let value = self.load(bus, Mode::IndX);
                self.eor(value);
            }
            // EOR d
            0x45 => {
                let value = self.load(bus, Mode::Zp);
                self.eor(value);
            }
            // LSR d
            0x46 => self.modify_cmos(bus, Mode::Zp, true, Self::lsr),
            // PHA
            0x48 => {
                self.idle(bus);
                self.push(bus, self.a);
            }
            // EOR #i
            0x49 => {
                let value = self.fetch(bus);
                self.eor(value);
            }
            // LSR A
            0x4A => {
                self.idle(bus);
                self.a = self.lsr(self.a);
            }
            // JMP a
            0x4C => {
                self.pc = self.absolute(bus);
            }
            // EOR a
            0x4D => {
                let value = self.load(bus, Mode::Abs);
                self.eor(value);
            }
            // LSR a
            0x4E => self.modify_cmos(bus, Mode::Abs, true, Self::lsr),
            // BVC
            0x50 => {
                self.branch(bus, self.p & V == 0);
                return;
            }
            // EOR (d),Y
            0x51 => {
                let value = self.load(bus, Mode::IndY);
                self.eor(value);
            }
            // EOR (d)
            0x52 => {
                let value = self.load(bus, Mode::IndZp);
                self.eor(value);
            }
            // EOR d,X
            0x55 => {
                let value = self.load(bus, Mode::ZpX);
                self.eor(value);
            }
            // LSR d,X
            0x56 => self.modify_cmos(bus, Mode::ZpX, true, Self::lsr),
            // CLI
            0x58 => {
                self.idle(bus);
                self.p &= !I;
                self.poll(p);
                return;
            }
            // EOR a,Y
            0x59 => {
                let value = self.load(bus, Mode::AbsY);
                self.eor(value);
            }
            // PHY
            0x5A => {
                self.idle(bus);
                self.push(bus, self.y);
            }
            // EOR a,X
            0x5D => {
                let value = self.load(bus, Mode::AbsX);
                self.eor(value);
            }
            // LSR a,X (6/7 cycles on CMOS)
            0x5E => self.modify_cmos(bus, Mode::AbsX, false, Self::lsr),
            // RTS
            0x60 => self.rts(bus),
            // ADC (d,X)
            0x61 => {
                let value = self.load(bus, Mode::IndX);
                self.adc_cmos(bus, value);
            }
            // STZ d
            0x64 => self.store(bus, Mode::Zp, 0),
            // ADC d
            0x65 => {
                let value = self.load(bus, Mode::Zp);
                self.adc_cmos(bus, value);
            }
            // ROR d
            0x66 => self.modify_cmos(bus, Mode::Zp, true, Self::ror),
            // PLA
            0x68 => {
                let value = self.pull(bus);
                self.lda(value);
            }
            // ADC #i
            0x69 => {
                let value = self.fetch(bus);
                self.adc_cmos(bus, value);
            }
            // ROR A
            0x6A => {
                self.idle(bus);
                self.a = self.ror(self.a);
            }
            // JMP (a) (CMOS fixes page wrap bug; 6 cycles total)
            0x6C => self.jmp_indirect_cmos(bus),
            // ADC a
            0x6D => {
                let value = self.load(bus, Mode::Abs);
                self.adc_cmos(bus, value);
            }
            // ROR a
            0x6E => self.modify_cmos(bus, Mode::Abs, true, Self::ror),
            // BVS
            0x70 => {
                self.branch(bus, self.p & V != 0);
                return;
            }
            // ADC (d),Y
            0x71 => {
                let value = self.load(bus, Mode::IndY);
                self.adc_cmos(bus, value);
            }
            // ADC (d)
            0x72 => {
                let value = self.load(bus, Mode::IndZp);
                self.adc_cmos(bus, value);
            }
            // STZ d,X
            0x74 => self.store(bus, Mode::ZpX, 0),
            // ADC d,X
            0x75 => {
                let value = self.load(bus, Mode::ZpX);
                self.adc_cmos(bus, value);
            }
            // ROR d,X
            0x76 => self.modify_cmos(bus, Mode::ZpX, true, Self::ror),
            // SEI
            0x78 => {
                self.idle(bus);
                self.p |= I;
                self.poll(p);
                return;
            }
            // ADC a,Y
            0x79 => {
                let value = self.load(bus, Mode::AbsY);
                self.adc_cmos(bus, value);
            }
            // PLY
            0x7A => {
                let value = self.pull(bus);
                self.ldy(value);
            }
            // JMP (a,X) (6 cycles)
            0x7C => self.jmp_indirect_x_cmos(bus),
            // ADC a,X
            0x7D => {
                let value = self.load(bus, Mode::AbsX);
                self.adc_cmos(bus, value);
            }
            // ROR a,X (6/7 cycles on CMOS)
            0x7E => self.modify_cmos(bus, Mode::AbsX, false, Self::ror),
            // BRA
            0x80 => {
                self.branch(bus, true);
                return;
            }
            // STA (d,X)
            0x81 => self.store(bus, Mode::IndX, self.a),
            // STY d
            0x84 => self.store(bus, Mode::Zp, self.y),
            // STA d
            0x85 => self.store(bus, Mode::Zp, self.a),
            // STX d
            0x86 => self.store(bus, Mode::Zp, self.x),
            // DEY
            0x88 => {
                self.idle(bus);
                self.y = self.dec(self.y);
            }
            // BIT #i (only modifies Z on CMOS)
            0x89 => {
                let value = self.fetch(bus);
                self.bit_imm(value);
            }
            // TXA
            0x8A => {
                self.idle(bus);
                self.lda(self.x);
            }
            // STY a
            0x8C => self.store(bus, Mode::Abs, self.y),
            // STA a
            0x8D => self.store(bus, Mode::Abs, self.a),
            // STX a
            0x8E => self.store(bus, Mode::Abs, self.x),
            // BCC
            0x90 => {
                self.branch(bus, self.p & C == 0);
                return;
            }
            // STA (d),Y
            0x91 => self.store(bus, Mode::IndY, self.a),
            // STA (d)
            0x92 => self.store(bus, Mode::IndZp, self.a),
            // STY d,X
            0x94 => self.store(bus, Mode::ZpX, self.y),
            // STA d,X
            0x95 => self.store(bus, Mode::ZpX, self.a),
            // STX d,Y
            0x96 => self.store(bus, Mode::ZpY, self.x),
            // TYA
            0x98 => {
                self.idle(bus);
                self.lda(self.y);
            }
            // STA a,Y
            0x99 => self.store(bus, Mode::AbsY, self.a),
            // TXS
            0x9A => {
                self.idle(bus);
                self.s = self.x;
            }
            // STZ a
            0x9C => self.store(bus, Mode::Abs, 0),
            // STA a,X
            0x9D => self.store(bus, Mode::AbsX, self.a),
            // STZ a,X
            0x9E => self.store(bus, Mode::AbsX, 0),
            // LDY #i
            0xA0 => {
                let value = self.fetch(bus);
                self.ldy(value);
            }
            // LDA (d,X)
            0xA1 => {
                let value = self.load(bus, Mode::IndX);
                self.lda(value);
            }
            // LDX #i
            0xA2 => {
                let value = self.fetch(bus);
                self.ldx(value);
            }
            // LDY d
            0xA4 => {
                let value = self.load(bus, Mode::Zp);
                self.ldy(value);
            }
            // LDA d
            0xA5 => {
                let value = self.load(bus, Mode::Zp);
                self.lda(value);
            }
            // LDX d
            0xA6 => {
                let value = self.load(bus, Mode::Zp);
                self.ldx(value);
            }
            // TAY
            0xA8 => {
                self.idle(bus);
                self.ldy(self.a);
            }
            // LDA #i
            0xA9 => {
                let value = self.fetch(bus);
                self.lda(value);
            }
            // TAX
            0xAA => {
                self.idle(bus);
                self.ldx(self.a);
            }
            // LDY a
            0xAC => {
                let value = self.load(bus, Mode::Abs);
                self.ldy(value);
            }
            // LDA a
            0xAD => {
                let value = self.load(bus, Mode::Abs);
                self.lda(value);
            }
            // LDX a
            0xAE => {
                let value = self.load(bus, Mode::Abs);
                self.ldx(value);
            }
            // BCS
            0xB0 => {
                self.branch(bus, self.p & C != 0);
                return;
            }
            // LDA (d),Y
            0xB1 => {
                let value = self.load(bus, Mode::IndY);
                self.lda(value);
            }
            // LDA (d)
            0xB2 => {
                let value = self.load(bus, Mode::IndZp);
                self.lda(value);
            }
            // LDY d,X
            0xB4 => {
                let value = self.load(bus, Mode::ZpX);
                self.ldy(value);
            }
            // LDA d,X
            0xB5 => {
                let value = self.load(bus, Mode::ZpX);
                self.lda(value);
            }
            // LDX d,Y
            0xB6 => {
                let value = self.load(bus, Mode::ZpY);
                self.ldx(value);
            }
            // CLV
            0xB8 => {
                self.idle(bus);
                self.p &= !V;
            }
            // LDA a,Y
            0xB9 => {
                let value = self.load(bus, Mode::AbsY);
                self.lda(value);
            }
            // TSX
            0xBA => {
                self.idle(bus);
                self.ldx(self.s);
            }
            // LDY a,X
            0xBC => {
                let value = self.load(bus, Mode::AbsX);
                self.ldy(value);
            }
            // LDA a,X
            0xBD => {
                let value = self.load(bus, Mode::AbsX);
                self.lda(value);
            }
            // LDX a,Y
            0xBE => {
                let value = self.load(bus, Mode::AbsY);
                self.ldx(value);
            }
            // CPY #i
            0xC0 => {
                let value = self.fetch(bus);
                self.compare(self.y, value);
            }
            // CMP (d,X)
            0xC1 => {
                let value = self.load(bus, Mode::IndX);
                self.compare(self.a, value);
            }
            // CPY d
            0xC4 => {
                let value = self.load(bus, Mode::Zp);
                self.compare(self.y, value);
            }
            // CMP d
            0xC5 => {
                let value = self.load(bus, Mode::Zp);
                self.compare(self.a, value);
            }
            // DEC d
            0xC6 => self.modify_cmos(bus, Mode::Zp, true, Self::dec),
            // INY
            0xC8 => {
                self.idle(bus);
                self.y = self.inc(self.y);
            }
            // CMP #i
            0xC9 => {
                let value = self.fetch(bus);
                self.compare(self.a, value);
            }
            // DEX
            0xCA => {
                self.idle(bus);
                self.x = self.dec(self.x);
            }
            // CPY a
            0xCC => {
                let value = self.load(bus, Mode::Abs);
                self.compare(self.y, value);
            }
            // CMP a
            0xCD => {
                let value = self.load(bus, Mode::Abs);
                self.compare(self.a, value);
            }
            // DEC a
            0xCE => self.modify_cmos(bus, Mode::Abs, true, Self::dec),
            // BNE
            0xD0 => {
                self.branch(bus, self.p & Z == 0);
                return;
            }
            // CMP (d),Y
            0xD1 => {
                let value = self.load(bus, Mode::IndY);
                self.compare(self.a, value);
            }
            // CMP (d)
            0xD2 => {
                let value = self.load(bus, Mode::IndZp);
                self.compare(self.a, value);
            }
            // CMP d,X
            0xD5 => {
                let value = self.load(bus, Mode::ZpX);
                self.compare(self.a, value);
            }
            // DEC d,X
            0xD6 => self.modify_cmos(bus, Mode::ZpX, true, Self::dec),
            // CLD
            0xD8 => {
                self.idle(bus);
                self.p &= !D;
            }
            // CMP a,Y
            0xD9 => {
                let value = self.load(bus, Mode::AbsY);
                self.compare(self.a, value);
            }
            // PHX
            0xDA => {
                self.idle(bus);
                self.push(bus, self.x);
            }
            // CMP a,X
            0xDD => {
                let value = self.load(bus, Mode::AbsX);
                self.compare(self.a, value);
            }
            // DEC a,X (always 7 cycles on CMOS)
            0xDE => self.modify_cmos(bus, Mode::AbsX, true, Self::dec),
            // CPX #i
            0xE0 => {
                let value = self.fetch(bus);
                self.compare(self.x, value);
            }
            // SBC (d,X)
            0xE1 => {
                let value = self.load(bus, Mode::IndX);
                self.sbc_cmos(bus, value);
            }
            // CPX d
            0xE4 => {
                let value = self.load(bus, Mode::Zp);
                self.compare(self.x, value);
            }
            // SBC d
            0xE5 => {
                let value = self.load(bus, Mode::Zp);
                self.sbc_cmos(bus, value);
            }
            // INC d
            0xE6 => self.modify_cmos(bus, Mode::Zp, true, Self::inc),
            // INX
            0xE8 => {
                self.idle(bus);
                self.x = self.inc(self.x);
            }
            // SBC #i
            0xE9 => {
                let value = self.fetch(bus);
                self.sbc_cmos(bus, value);
            }
            // NOP
            0xEA => self.idle(bus),
            // CPX a
            0xEC => {
                let value = self.load(bus, Mode::Abs);
                self.compare(self.x, value);
            }
            // SBC a
            0xED => {
                let value = self.load(bus, Mode::Abs);
                self.sbc_cmos(bus, value);
            }
            // INC a
            0xEE => self.modify_cmos(bus, Mode::Abs, true, Self::inc),
            // BEQ
            0xF0 => {
                self.branch(bus, self.p & Z != 0);
                return;
            }
            // SBC (d),Y
            0xF1 => {
                let value = self.load(bus, Mode::IndY);
                self.sbc_cmos(bus, value);
            }
            // SBC (d)
            0xF2 => {
                let value = self.load(bus, Mode::IndZp);
                self.sbc_cmos(bus, value);
            }
            // SBC d,X
            0xF5 => {
                let value = self.load(bus, Mode::ZpX);
                self.sbc_cmos(bus, value);
            }
            // INC d,X
            0xF6 => self.modify_cmos(bus, Mode::ZpX, true, Self::inc),
            // SED
            0xF8 => {
                self.idle(bus);
                self.p |= D;
            }
            // SBC a,Y
            0xF9 => {
                let value = self.load(bus, Mode::AbsY);
                self.sbc_cmos(bus, value);
            }
            // PLX
            0xFA => {
                let value = self.pull(bus);
                self.ldx(value);
            }
            // SBC a,X
            0xFD => {
                let value = self.load(bus, Mode::AbsX);
                self.sbc_cmos(bus, value);
            }
            // INC a,X (always 7 cycles on CMOS)
            0xFE => self.modify_cmos(bus, Mode::AbsX, true, Self::inc),

            // --- Undefined 65SC02 opcodes (all NOPs, documented byte/cycle lengths) ---
            // 2-byte, 2-cycle NOPs
            0x02 | 0x22 | 0x42 | 0x62 | 0x82 | 0xC2 | 0xE2 => {
                let _ = self.fetch(bus);
            }
            // 2-byte, 3-cycle NOP
            0x44 => {
                let _ = self.load(bus, Mode::Zp);
            }
            // 2-byte, 4-cycle NOPs
            0x54 | 0xD4 | 0xF4 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // 3-byte, 8-cycle NOP
            0x5C => {
                let _ = self.absolute(bus);
                for _ in 0..5 {
                    self.idle(bus);
                }
            }
            // 3-byte, 4-cycle NOPs
            0xDC | 0xFC => {
                let _ = self.absolute(bus);
                self.idle(bus);
            }
            // 1-byte, 1-cycle NOPs ($x3, $x7, $xB, $xF on G65SC02 without Rockwell/WDC extensions)
            _ => {}
        }
        self.poll(self.p);
    }

    /// CMOS `ADC`: takes one extra cycle in decimal mode (WDC/GTE 65SC02 datasheet).
    #[inline(always)]
    fn adc_cmos(&mut self, bus: &mut impl Bus, value: u8) {
        self.adc(value);
        if self.p & D != 0 {
            self.idle(bus);
        }
    }

    /// CMOS `SBC`: takes one extra cycle in decimal mode (WDC/GTE 65SC02 datasheet).
    #[inline(always)]
    fn sbc_cmos(&mut self, bus: &mut impl Bus, value: u8) {
        self.sbc(value);
        if self.p & D != 0 {
            self.idle(bus);
        }
    }

    /// CMOS read-modify-write: dummy READ of the effective address instead of dummy WRITE
    /// (G65SC02 datasheet). `always_extra` is true for `DEC`/`INC abs,X` (7 cycles) and false
    /// for shifts `ASL`/`LSR`/`ROL`/`ROR abs,X` (6 cycles unless a page is crossed).
    #[inline(always)]
    fn modify_cmos(
        &mut self,
        bus: &mut impl Bus,
        mode: Mode,
        always_extra: bool,
        operation: impl FnOnce(&mut Self, u8) -> u8,
    ) {
        let address = self.address(bus, mode, always_extra);
        let value = self.read(bus, address);
        let _ = self.read(bus, address);
        let result = operation(self, value);
        self.write(bus, address, result);
    }

    /// CMOS `JMP (a)`: 6 cycles, reads the high byte from `pointer.wrapping_add(1)` without
    /// wrapping inside the page (G65SC02 datasheet).
    fn jmp_indirect_cmos(&mut self, bus: &mut impl Bus) {
        let pointer = self.absolute(bus);
        self.idle(bus);
        let low = self.read(bus, pointer);
        let high = self.read(bus, pointer.wrapping_add(1));
        self.pc = u16::from_le_bytes([low, high]);
    }

    /// CMOS `JMP (a,X)`: 6 cycles, reads the jump target from `(base + X)` (G65SC02 datasheet).
    fn jmp_indirect_x_cmos(&mut self, bus: &mut impl Bus) {
        let base = self.absolute(bus);
        self.idle(bus);
        let pointer = base.wrapping_add(u16::from(self.x));
        let low = self.read(bus, pointer);
        let high = self.read(bus, pointer.wrapping_add(1));
        self.pc = u16::from_le_bytes([low, high]);
    }
}
