//! The instructions: the bus cycles of each, in the processor's order, and what they do.
//!
//! The cycles of every addressing mode, dummy reads and writes included, are 64doc's ("6510
//! Instruction Timing"); the unofficial instructions use the addressing modes that the wiki's
//! "CPU unofficial opcodes" table gives them, with the same cycles as the official instructions
//! of their kind (64doc, and "Programming with unofficial opcodes": read-modify-write ones
//! always take the cycle of the page crossing).
//!
//! Each instruction polls for interrupts in its last cycle ([`Cpu::poll`]), except the branches,
//! which poll elsewhere, `BRK`, and the JAM opcodes. The names in the comments of the opcodes
//! are those of the wiki's "CPU unofficial opcodes" table, with 64doc's `ANE` and `LXA` for
//! its `XAA` and `LAX #i`, `SHA` for its `AHX`, and `JAM` for its `STP`.

use crate::flag::{B, C, D, I, N, U, V, Z};
use crate::{Bus, Cpu};

/// Where an instruction's operand is in memory.
#[derive(Clone, Copy)]
pub(crate) enum Mode {
    /// `d`: a zero-page address.
    Zp,
    /// `d,X`: a zero-page address plus X, in page zero.
    ZpX,
    /// `d,Y`: a zero-page address plus Y, in page zero.
    ZpY,
    /// `a`: an absolute address.
    Abs,
    /// `a,X`: an absolute address plus X.
    AbsX,
    /// `a,Y`: an absolute address plus Y.
    AbsY,
    /// `(d,X)`: the address at zero-page address plus X.
    IndX,
    /// `(d),Y`: the address at a zero-page address, plus Y.
    IndY,
    /// `(d)`: the address at a zero-page address (CMOS 65SC02).
    IndZp,
}

impl Cpu {
    /// Fetches the opcode and runs its instruction.
    pub(crate) fn execute(&mut self, bus: &mut impl Bus) {
        let op = self.fetch(bus);
        if self.is_cmos() {
            self.execute_cmos(bus, op);
            return;
        }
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
            // JAM
            0x02 => {
                self.jam(bus);
                return;
            }
            // SLO (d,X)
            0x03 => self.modify(bus, Mode::IndX, Self::slo),
            // NOP d
            0x04 => {
                let _ = self.load(bus, Mode::Zp);
            }
            // ORA d
            0x05 => {
                let value = self.load(bus, Mode::Zp);
                self.ora(value);
            }
            // ASL d
            0x06 => self.modify(bus, Mode::Zp, Self::asl),
            // SLO d
            0x07 => self.modify(bus, Mode::Zp, Self::slo),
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
            // ANC #i
            0x0B => {
                let value = self.fetch(bus);
                self.anc(value);
            }
            // NOP a
            0x0C => {
                let _ = self.load(bus, Mode::Abs);
            }
            // ORA a
            0x0D => {
                let value = self.load(bus, Mode::Abs);
                self.ora(value);
            }
            // ASL a
            0x0E => self.modify(bus, Mode::Abs, Self::asl),
            // SLO a
            0x0F => self.modify(bus, Mode::Abs, Self::slo),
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
            // JAM
            0x12 => {
                self.jam(bus);
                return;
            }
            // SLO (d),Y
            0x13 => self.modify(bus, Mode::IndY, Self::slo),
            // NOP d,X
            0x14 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // ORA d,X
            0x15 => {
                let value = self.load(bus, Mode::ZpX);
                self.ora(value);
            }
            // ASL d,X
            0x16 => self.modify(bus, Mode::ZpX, Self::asl),
            // SLO d,X
            0x17 => self.modify(bus, Mode::ZpX, Self::slo),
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
            // NOP
            0x1A => self.idle(bus),
            // SLO a,Y
            0x1B => self.modify(bus, Mode::AbsY, Self::slo),
            // NOP a,X
            0x1C => {
                let _ = self.load(bus, Mode::AbsX);
            }
            // ORA a,X
            0x1D => {
                let value = self.load(bus, Mode::AbsX);
                self.ora(value);
            }
            // ASL a,X
            0x1E => self.modify(bus, Mode::AbsX, Self::asl),
            // SLO a,X
            0x1F => self.modify(bus, Mode::AbsX, Self::slo),
            // JSR a
            0x20 => self.jsr(bus),
            // AND (d,X)
            0x21 => {
                let value = self.load(bus, Mode::IndX);
                self.and(value);
            }
            // JAM
            0x22 => {
                self.jam(bus);
                return;
            }
            // RLA (d,X)
            0x23 => self.modify(bus, Mode::IndX, Self::rla),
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
            0x26 => self.modify(bus, Mode::Zp, Self::rol),
            // RLA d
            0x27 => self.modify(bus, Mode::Zp, Self::rla),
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
            // ANC #i
            0x2B => {
                let value = self.fetch(bus);
                self.anc(value);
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
            0x2E => self.modify(bus, Mode::Abs, Self::rol),
            // RLA a
            0x2F => self.modify(bus, Mode::Abs, Self::rla),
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
            // JAM
            0x32 => {
                self.jam(bus);
                return;
            }
            // RLA (d),Y
            0x33 => self.modify(bus, Mode::IndY, Self::rla),
            // NOP d,X
            0x34 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // AND d,X
            0x35 => {
                let value = self.load(bus, Mode::ZpX);
                self.and(value);
            }
            // ROL d,X
            0x36 => self.modify(bus, Mode::ZpX, Self::rol),
            // RLA d,X
            0x37 => self.modify(bus, Mode::ZpX, Self::rla),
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
            // NOP
            0x3A => self.idle(bus),
            // RLA a,Y
            0x3B => self.modify(bus, Mode::AbsY, Self::rla),
            // NOP a,X
            0x3C => {
                let _ = self.load(bus, Mode::AbsX);
            }
            // AND a,X
            0x3D => {
                let value = self.load(bus, Mode::AbsX);
                self.and(value);
            }
            // ROL a,X
            0x3E => self.modify(bus, Mode::AbsX, Self::rol),
            // RLA a,X
            0x3F => self.modify(bus, Mode::AbsX, Self::rla),
            // RTI
            0x40 => self.rti(bus),
            // EOR (d,X)
            0x41 => {
                let value = self.load(bus, Mode::IndX);
                self.eor(value);
            }
            // JAM
            0x42 => {
                self.jam(bus);
                return;
            }
            // SRE (d,X)
            0x43 => self.modify(bus, Mode::IndX, Self::sre),
            // NOP d
            0x44 => {
                let _ = self.load(bus, Mode::Zp);
            }
            // EOR d
            0x45 => {
                let value = self.load(bus, Mode::Zp);
                self.eor(value);
            }
            // LSR d
            0x46 => self.modify(bus, Mode::Zp, Self::lsr),
            // SRE d
            0x47 => self.modify(bus, Mode::Zp, Self::sre),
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
            // ALR #i
            0x4B => {
                let value = self.fetch(bus);
                self.alr(value);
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
            0x4E => self.modify(bus, Mode::Abs, Self::lsr),
            // SRE a
            0x4F => self.modify(bus, Mode::Abs, Self::sre),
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
            // JAM
            0x52 => {
                self.jam(bus);
                return;
            }
            // SRE (d),Y
            0x53 => self.modify(bus, Mode::IndY, Self::sre),
            // NOP d,X
            0x54 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // EOR d,X
            0x55 => {
                let value = self.load(bus, Mode::ZpX);
                self.eor(value);
            }
            // LSR d,X
            0x56 => self.modify(bus, Mode::ZpX, Self::lsr),
            // SRE d,X
            0x57 => self.modify(bus, Mode::ZpX, Self::sre),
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
            // NOP
            0x5A => self.idle(bus),
            // SRE a,Y
            0x5B => self.modify(bus, Mode::AbsY, Self::sre),
            // NOP a,X
            0x5C => {
                let _ = self.load(bus, Mode::AbsX);
            }
            // EOR a,X
            0x5D => {
                let value = self.load(bus, Mode::AbsX);
                self.eor(value);
            }
            // LSR a,X
            0x5E => self.modify(bus, Mode::AbsX, Self::lsr),
            // SRE a,X
            0x5F => self.modify(bus, Mode::AbsX, Self::sre),
            // RTS
            0x60 => self.rts(bus),
            // ADC (d,X)
            0x61 => {
                let value = self.load(bus, Mode::IndX);
                self.adc(value);
            }
            // JAM
            0x62 => {
                self.jam(bus);
                return;
            }
            // RRA (d,X)
            0x63 => self.modify(bus, Mode::IndX, Self::rra),
            // NOP d
            0x64 => {
                let _ = self.load(bus, Mode::Zp);
            }
            // ADC d
            0x65 => {
                let value = self.load(bus, Mode::Zp);
                self.adc(value);
            }
            // ROR d
            0x66 => self.modify(bus, Mode::Zp, Self::ror),
            // RRA d
            0x67 => self.modify(bus, Mode::Zp, Self::rra),
            // PLA
            0x68 => {
                let value = self.pull(bus);
                self.lda(value);
            }
            // ADC #i
            0x69 => {
                let value = self.fetch(bus);
                self.adc(value);
            }
            // ROR A
            0x6A => {
                self.idle(bus);
                self.a = self.ror(self.a);
            }
            // ARR #i
            0x6B => {
                let value = self.fetch(bus);
                self.arr(value);
            }
            // JMP (a)
            0x6C => self.jmp_indirect(bus),
            // ADC a
            0x6D => {
                let value = self.load(bus, Mode::Abs);
                self.adc(value);
            }
            // ROR a
            0x6E => self.modify(bus, Mode::Abs, Self::ror),
            // RRA a
            0x6F => self.modify(bus, Mode::Abs, Self::rra),
            // BVS
            0x70 => {
                self.branch(bus, self.p & V != 0);
                return;
            }
            // ADC (d),Y
            0x71 => {
                let value = self.load(bus, Mode::IndY);
                self.adc(value);
            }
            // JAM
            0x72 => {
                self.jam(bus);
                return;
            }
            // RRA (d),Y
            0x73 => self.modify(bus, Mode::IndY, Self::rra),
            // NOP d,X
            0x74 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // ADC d,X
            0x75 => {
                let value = self.load(bus, Mode::ZpX);
                self.adc(value);
            }
            // ROR d,X
            0x76 => self.modify(bus, Mode::ZpX, Self::ror),
            // RRA d,X
            0x77 => self.modify(bus, Mode::ZpX, Self::rra),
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
                self.adc(value);
            }
            // NOP
            0x7A => self.idle(bus),
            // RRA a,Y
            0x7B => self.modify(bus, Mode::AbsY, Self::rra),
            // NOP a,X
            0x7C => {
                let _ = self.load(bus, Mode::AbsX);
            }
            // ADC a,X
            0x7D => {
                let value = self.load(bus, Mode::AbsX);
                self.adc(value);
            }
            // ROR a,X
            0x7E => self.modify(bus, Mode::AbsX, Self::ror),
            // RRA a,X
            0x7F => self.modify(bus, Mode::AbsX, Self::rra),
            // NOP #i
            0x80 => {
                let _ = self.fetch(bus);
            }
            // STA (d,X)
            0x81 => self.store(bus, Mode::IndX, self.a),
            // NOP #i
            0x82 => {
                let _ = self.fetch(bus);
            }
            // SAX (d,X)
            0x83 => self.store(bus, Mode::IndX, self.a & self.x),
            // STY d
            0x84 => self.store(bus, Mode::Zp, self.y),
            // STA d
            0x85 => self.store(bus, Mode::Zp, self.a),
            // STX d
            0x86 => self.store(bus, Mode::Zp, self.x),
            // SAX d
            0x87 => self.store(bus, Mode::Zp, self.a & self.x),
            // DEY
            0x88 => {
                self.idle(bus);
                self.y = self.dec(self.y);
            }
            // NOP #i
            0x89 => {
                let _ = self.fetch(bus);
            }
            // TXA
            0x8A => {
                self.idle(bus);
                self.lda(self.x);
            }
            // ANE #i
            0x8B => {
                let value = self.fetch(bus);
                self.ane(value);
            }
            // STY a
            0x8C => self.store(bus, Mode::Abs, self.y),
            // STA a
            0x8D => self.store(bus, Mode::Abs, self.a),
            // STX a
            0x8E => self.store(bus, Mode::Abs, self.x),
            // SAX a
            0x8F => self.store(bus, Mode::Abs, self.a & self.x),
            // BCC
            0x90 => {
                self.branch(bus, self.p & C == 0);
                return;
            }
            // STA (d),Y
            0x91 => self.store(bus, Mode::IndY, self.a),
            // JAM
            0x92 => {
                self.jam(bus);
                return;
            }
            // SHA (d),Y
            0x93 => {
                let base = self.pointer(bus);
                self.store_and_high(bus, base, self.y, self.a & self.x);
            }
            // STY d,X
            0x94 => self.store(bus, Mode::ZpX, self.y),
            // STA d,X
            0x95 => self.store(bus, Mode::ZpX, self.a),
            // STX d,Y
            0x96 => self.store(bus, Mode::ZpY, self.x),
            // SAX d,Y
            0x97 => self.store(bus, Mode::ZpY, self.a & self.x),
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
            // TAS a,Y
            0x9B => {
                self.s = self.a & self.x;
                let base = self.absolute(bus);
                self.store_and_high(bus, base, self.y, self.s);
            }
            // SHY a,X
            0x9C => {
                let base = self.absolute(bus);
                self.store_and_high(bus, base, self.x, self.y);
            }
            // STA a,X
            0x9D => self.store(bus, Mode::AbsX, self.a),
            // SHX a,Y
            0x9E => {
                let base = self.absolute(bus);
                self.store_and_high(bus, base, self.y, self.x);
            }
            // SHA a,Y
            0x9F => {
                let base = self.absolute(bus);
                self.store_and_high(bus, base, self.y, self.a & self.x);
            }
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
            // LAX (d,X)
            0xA3 => {
                let value = self.load(bus, Mode::IndX);
                self.lax(value);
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
            // LAX d
            0xA7 => {
                let value = self.load(bus, Mode::Zp);
                self.lax(value);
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
            // LXA #i
            0xAB => {
                let value = self.fetch(bus);
                self.lxa(value);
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
            // LAX a
            0xAF => {
                let value = self.load(bus, Mode::Abs);
                self.lax(value);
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
            // JAM
            0xB2 => {
                self.jam(bus);
                return;
            }
            // LAX (d),Y
            0xB3 => {
                let value = self.load(bus, Mode::IndY);
                self.lax(value);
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
            // LAX d,Y
            0xB7 => {
                let value = self.load(bus, Mode::ZpY);
                self.lax(value);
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
            // LAS a,Y
            0xBB => {
                let value = self.load(bus, Mode::AbsY);
                self.las(value);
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
            // LAX a,Y
            0xBF => {
                let value = self.load(bus, Mode::AbsY);
                self.lax(value);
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
            // NOP #i
            0xC2 => {
                let _ = self.fetch(bus);
            }
            // DCP (d,X)
            0xC3 => self.modify(bus, Mode::IndX, Self::dcp),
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
            0xC6 => self.modify(bus, Mode::Zp, Self::dec),
            // DCP d
            0xC7 => self.modify(bus, Mode::Zp, Self::dcp),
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
            // AXS #i
            0xCB => {
                let value = self.fetch(bus);
                self.axs(value);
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
            0xCE => self.modify(bus, Mode::Abs, Self::dec),
            // DCP a
            0xCF => self.modify(bus, Mode::Abs, Self::dcp),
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
            // JAM
            0xD2 => {
                self.jam(bus);
                return;
            }
            // DCP (d),Y
            0xD3 => self.modify(bus, Mode::IndY, Self::dcp),
            // NOP d,X
            0xD4 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // CMP d,X
            0xD5 => {
                let value = self.load(bus, Mode::ZpX);
                self.compare(self.a, value);
            }
            // DEC d,X
            0xD6 => self.modify(bus, Mode::ZpX, Self::dec),
            // DCP d,X
            0xD7 => self.modify(bus, Mode::ZpX, Self::dcp),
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
            // NOP
            0xDA => self.idle(bus),
            // DCP a,Y
            0xDB => self.modify(bus, Mode::AbsY, Self::dcp),
            // NOP a,X
            0xDC => {
                let _ = self.load(bus, Mode::AbsX);
            }
            // CMP a,X
            0xDD => {
                let value = self.load(bus, Mode::AbsX);
                self.compare(self.a, value);
            }
            // DEC a,X
            0xDE => self.modify(bus, Mode::AbsX, Self::dec),
            // DCP a,X
            0xDF => self.modify(bus, Mode::AbsX, Self::dcp),
            // CPX #i
            0xE0 => {
                let value = self.fetch(bus);
                self.compare(self.x, value);
            }
            // SBC (d,X)
            0xE1 => {
                let value = self.load(bus, Mode::IndX);
                self.sbc(value);
            }
            // NOP #i
            0xE2 => {
                let _ = self.fetch(bus);
            }
            // ISC (d,X)
            0xE3 => self.modify(bus, Mode::IndX, Self::isc),
            // CPX d
            0xE4 => {
                let value = self.load(bus, Mode::Zp);
                self.compare(self.x, value);
            }
            // SBC d
            0xE5 => {
                let value = self.load(bus, Mode::Zp);
                self.sbc(value);
            }
            // INC d
            0xE6 => self.modify(bus, Mode::Zp, Self::inc),
            // ISC d
            0xE7 => self.modify(bus, Mode::Zp, Self::isc),
            // INX
            0xE8 => {
                self.idle(bus);
                self.x = self.inc(self.x);
            }
            // SBC #i
            0xE9 => {
                let value = self.fetch(bus);
                self.sbc(value);
            }
            // NOP
            0xEA => self.idle(bus),
            // SBC #i
            0xEB => {
                let value = self.fetch(bus);
                self.sbc(value);
            }
            // CPX a
            0xEC => {
                let value = self.load(bus, Mode::Abs);
                self.compare(self.x, value);
            }
            // SBC a
            0xED => {
                let value = self.load(bus, Mode::Abs);
                self.sbc(value);
            }
            // INC a
            0xEE => self.modify(bus, Mode::Abs, Self::inc),
            // ISC a
            0xEF => self.modify(bus, Mode::Abs, Self::isc),
            // BEQ
            0xF0 => {
                self.branch(bus, self.p & Z != 0);
                return;
            }
            // SBC (d),Y
            0xF1 => {
                let value = self.load(bus, Mode::IndY);
                self.sbc(value);
            }
            // JAM
            0xF2 => {
                self.jam(bus);
                return;
            }
            // ISC (d),Y
            0xF3 => self.modify(bus, Mode::IndY, Self::isc),
            // NOP d,X
            0xF4 => {
                let _ = self.load(bus, Mode::ZpX);
            }
            // SBC d,X
            0xF5 => {
                let value = self.load(bus, Mode::ZpX);
                self.sbc(value);
            }
            // INC d,X
            0xF6 => self.modify(bus, Mode::ZpX, Self::inc),
            // ISC d,X
            0xF7 => self.modify(bus, Mode::ZpX, Self::isc),
            // SED
            0xF8 => {
                self.idle(bus);
                self.p |= D;
            }
            // SBC a,Y
            0xF9 => {
                let value = self.load(bus, Mode::AbsY);
                self.sbc(value);
            }
            // NOP
            0xFA => self.idle(bus),
            // ISC a,Y
            0xFB => self.modify(bus, Mode::AbsY, Self::isc),
            // NOP a,X
            0xFC => {
                let _ = self.load(bus, Mode::AbsX);
            }
            // SBC a,X
            0xFD => {
                let value = self.load(bus, Mode::AbsX);
                self.sbc(value);
            }
            // INC a,X
            0xFE => self.modify(bus, Mode::AbsX, Self::inc),
            // ISC a,X
            0xFF => self.modify(bus, Mode::AbsX, Self::isc),
        }
        self.poll(self.p);
    }

    /// Reads the byte at PC and moves PC on.
    #[inline(always)]
    pub(crate) fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let value = self.read(bus, self.pc);
        self.pc = self.pc.wrapping_add(1);
        value
    }

    /// The second cycle of a one-byte instruction: it reads the byte after the opcode, drops it,
    /// and does not move PC (64doc, "Accumulator or implied addressing").
    #[inline(always)]
    pub(crate) fn idle(&mut self, bus: &mut impl Bus) {
        let _ = self.read(bus, self.pc);
    }

    /// Two bytes at PC, low then high: an absolute address.
    #[inline(always)]
    pub(crate) fn absolute(&mut self, bus: &mut impl Bus) -> u16 {
        let low = self.fetch(bus);
        let high = self.fetch(bus);
        u16::from_le_bytes([low, high])
    }

    /// The pointer of `(d),Y`: a zero-page address at PC, then the two bytes there. The second is
    /// read from page zero too (64doc, "Indirect indexed addressing").
    #[inline(always)]
    pub(crate) fn pointer(&mut self, bus: &mut impl Bus) -> u16 {
        let at = self.fetch(bus);
        let low = self.read(bus, u16::from(at));
        let high = self.read(bus, u16::from(at.wrapping_add(1)));
        u16::from_le_bytes([low, high])
    }

    /// `base` plus `index`. The processor first adds the index to the low byte only, and when
    /// that crosses a page, it reads at the wrong address (in the page of `base`) in a cycle of
    /// its own, while it fixes the high byte (64doc, "Absolute indexed addressing"). A write or
    /// a read-modify-write always takes that cycle, as it cannot undo a write to the wrong
    /// address; then it reads the right one, if the page was not crossed.
    #[inline(always)]
    fn indexed(&mut self, bus: &mut impl Bus, base: u16, index: u8, always: bool) -> u16 {
        let address = base.wrapping_add(u16::from(index));
        if always || (address ^ base) & 0xFF00 != 0 {
            let _ = self.read(bus, (base & 0xFF00) | (address & 0x00FF));
        }
        address
    }

    /// The address of an operand, with all the cycles that find it (64doc, "6510 Instruction
    /// Timing"). `write` is true for stores and read-modify-write instructions, which always
    /// take the cycle of a page crossing.
    #[inline(always)]
    pub(crate) fn address(&mut self, bus: &mut impl Bus, mode: Mode, write: bool) -> u16 {
        match mode {
            Mode::Zp => u16::from(self.fetch(bus)),
            Mode::ZpX | Mode::ZpY => {
                // The processor reads the base address while it adds the index, and the sum
                // stays in page zero (64doc, "Zero page indexed addressing").
                let base = self.fetch(bus);
                let _ = self.read(bus, u16::from(base));
                let index = if matches!(mode, Mode::ZpX) { self.x } else { self.y };
                u16::from(base.wrapping_add(index))
            }
            Mode::Abs => self.absolute(bus),
            Mode::AbsX => {
                let base = self.absolute(bus);
                self.indexed(bus, base, self.x, write)
            }
            Mode::AbsY => {
                let base = self.absolute(bus);
                self.indexed(bus, base, self.y, write)
            }
            Mode::IndX => {
                // It reads the zero-page address while it adds X, and both bytes of the pointer
                // are in page zero (64doc, "Indexed indirect addressing").
                let at = self.fetch(bus);
                let _ = self.read(bus, u16::from(at));
                let at = at.wrapping_add(self.x);
                let low = self.read(bus, u16::from(at));
                let high = self.read(bus, u16::from(at.wrapping_add(1)));
                u16::from_le_bytes([low, high])
            }
            Mode::IndY => {
                let base = self.pointer(bus);
                self.indexed(bus, base, self.y, write)
            }
            Mode::IndZp => self.pointer(bus),
        }
    }

    /// A read instruction's operand.
    #[inline(always)]
    pub(crate) fn load(&mut self, bus: &mut impl Bus, mode: Mode) -> u8 {
        let address = self.address(bus, mode, false);
        self.read(bus, address)
    }

    /// A store.
    #[inline(always)]
    pub(crate) fn store(&mut self, bus: &mut impl Bus, mode: Mode, value: u8) {
        let address = self.address(bus, mode, true);
        self.write(bus, address, value);
    }

    /// A read-modify-write instruction: it reads the value, writes it back unchanged while it
    /// works, then writes the new value (64doc, "Read-Modify-Write instructions").
    #[inline(always)]
    pub(crate) fn modify(
        &mut self,
        bus: &mut impl Bus,
        mode: Mode,
        operation: impl FnOnce(&mut Self, u8) -> u8,
    ) {
        let address = self.address(bus, mode, true);
        let value = self.read(bus, address);
        self.write(bus, address, value);
        let result = operation(self, value);
        self.write(bus, address, result);
    }

    /// `SHA`, `SHX`, `SHY` and the store of `TAS`: a store to `base` plus `index`, with the cycles
    /// of an indexed store, of `value` AND the high byte of `base` plus one. When the index
    /// crosses a page, that value is also the high byte of the address ("Programming with
    /// unofficial opcodes", `SHX` and `SHY`; 64doc, "6510/8502 Undocumented Commands").
    #[inline(always)]
    pub(crate) fn store_and_high(&mut self, bus: &mut impl Bus, base: u16, index: u8, value: u8) {
        let address = self.indexed(bus, base, index, true);
        let value = value & ((base >> 8) as u8).wrapping_add(1);
        let address = if (address ^ base) & 0xFF00 != 0 {
            (u16::from(value) << 8) | (address & 0x00FF)
        } else {
            address
        };
        self.write(bus, address, value);
    }

    /// A pull, cycles 2 to 4 of `PLA` and `PLP` (64doc, "Instructions accessing the stack"):
    /// the byte after the opcode is read and dropped, then the stack at S, and S goes up before
    /// the pulled byte is read.
    #[inline(always)]
    pub(crate) fn pull(&mut self, bus: &mut impl Bus) -> u8 {
        self.idle(bus);
        let _ = self.stack_read(bus);
        self.s = self.s.wrapping_add(1);
        self.stack_read(bus)
    }

    /// `PLP`: bits 4 and 5 of the pulled byte are not registers (wiki, "Status flags").
    #[inline(always)]
    pub(crate) fn pull_p(&mut self, bus: &mut impl Bus) {
        let value = self.pull(bus);
        self.p = (value & !B) | U;
    }

    /// A branch (64doc, "Relative addressing"): the offset, then, if it is taken, a read of the
    /// next opcode while the offset is added to PCL, and if that crosses a page, a read at the
    /// address with the old PCH while it is fixed.
    ///
    /// It polls for interrupts in its second cycle, and again in the fourth when there is one,
    /// but not in the third (wiki, "CPU interrupts", "Branch instructions and interrupts"): an
    /// interrupt seen in either poll is taken.
    pub(crate) fn branch(&mut self, bus: &mut impl Bus, taken: bool) {
        let offset = self.fetch(bus);
        self.poll(self.p);
        if !taken {
            return;
        }
        let first = self.interrupt;
        let _ = self.read(bus, self.pc);
        let target = self.pc.wrapping_add(offset as i8 as u16);
        if (target ^ self.pc) & 0xFF00 != 0 {
            let _ = self.read(bus, (self.pc & 0xFF00) | (target & 0x00FF));
            self.poll(self.p);
            self.interrupt |= first;
        }
        self.pc = target;
    }

    /// `BRK`: the byte after it is read and PC moves past it, then the interrupt sequence pushes
    /// P with B set (wiki, "CPU interrupts", "Interrupt hijacking").
    pub(crate) fn brk(&mut self, bus: &mut impl Bus) {
        let _ = self.fetch(bus);
        self.run_interrupt(bus, true);
    }

    /// `JSR` (64doc): the low byte of the address, a read of the stack, the pushes of PC (which
    /// is then at the high byte of the address), and the high byte.
    pub(crate) fn jsr(&mut self, bus: &mut impl Bus) {
        let low = self.fetch(bus);
        let _ = self.stack_read(bus);
        let [pcl, pch] = self.pc.to_le_bytes();
        self.push(bus, pch);
        self.push(bus, pcl);
        let high = self.read(bus, self.pc);
        self.pc = u16::from_le_bytes([low, high]);
    }

    /// `RTI` (64doc): P and PC are pulled. Its poll uses the pulled I flag (wiki, "CPU
    /// interrupts": "RTI affects IRQ inhibition immediately").
    pub(crate) fn rti(&mut self, bus: &mut impl Bus) {
        self.pull_p(bus);
        self.s = self.s.wrapping_add(1);
        let low = self.stack_read(bus);
        self.s = self.s.wrapping_add(1);
        let high = self.stack_read(bus);
        self.pc = u16::from_le_bytes([low, high]);
    }

    /// `RTS` (64doc): PC is pulled, then the byte at it is read while PC moves on.
    pub(crate) fn rts(&mut self, bus: &mut impl Bus) {
        let low = self.pull(bus);
        self.s = self.s.wrapping_add(1);
        let high = self.stack_read(bus);
        self.pc = u16::from_le_bytes([low, high]);
        let _ = self.fetch(bus);
    }

    /// `JMP (a)` (64doc, "Absolute indirect addressing"): the high byte of the target is read
    /// from the same page as the low one, so a pointer at $xxFF wraps to $xx00.
    fn jmp_indirect(&mut self, bus: &mut impl Bus) {
        let pointer = self.absolute(bus);
        let low = self.read(bus, pointer);
        let high = self.read(bus, (pointer & 0xFF00) | (pointer.wrapping_add(1) & 0x00FF));
        self.pc = u16::from_le_bytes([low, high]);
    }

    /// A JAM opcode: after the opcode, the processor reads the byte after it without moving PC,
    /// then $FFFF, $FFFE and $FFFE, and stays jammed ([`Cpu::halted`]). The cycles are those of
    /// SingleStepTests' `nes6502` set; the wiki ("CPU unofficial opcodes") says only that these
    /// opcodes halt the processor until a reset.
    fn jam(&mut self, bus: &mut impl Bus) {
        self.idle(bus);
        let _ = self.read(bus, 0xFFFF);
        let _ = self.read(bus, 0xFFFE);
        let _ = self.read(bus, 0xFFFE);
        self.jammed = true;
    }
}
