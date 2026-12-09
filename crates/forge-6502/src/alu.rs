//! The arithmetic and logic: what each operation does to its result and to the flags.
//!
//! The flags of the official instructions are those of the wiki's "Status flags"; the unofficial
//! ones name their page or document.

use crate::flag::{C, D, N, V, Z};
use crate::{Cpu, Variant};

impl Cpu {
    /// Sets N and Z from a result (wiki, "Status flags": N is its bit 7, Z is set when it is 0).
    #[inline(always)]
    pub(crate) fn set_nz(&mut self, value: u8) {
        self.p = (self.p & !(N | Z)) | (value & N) | if value == 0 { Z } else { 0 };
    }

    /// Sets or clears one flag.
    #[inline(always)]
    pub(crate) fn set_flag(&mut self, flag: u8, on: bool) {
        if on {
            self.p |= flag;
        } else {
            self.p &= !flag;
        }
    }

    /// Whether `ADC` and `SBC` work in decimal: D is set on an NMOS 6502 or CMOS 65SC02.
    /// The 2A03 has no decimal mode (wiki, "Status flags", D).
    #[inline(always)]
    fn decimal(&self) -> bool {
        self.p & D != 0 && matches!(self.variant, Variant::Nmos | Variant::Cmos65sc02)
    }

    /// `LDA`.
    #[inline(always)]
    pub(crate) fn lda(&mut self, value: u8) {
        self.a = value;
        self.set_nz(value);
    }

    /// `LDX`.
    #[inline(always)]
    pub(crate) fn ldx(&mut self, value: u8) {
        self.x = value;
        self.set_nz(value);
    }

    /// `LDY`.
    #[inline(always)]
    pub(crate) fn ldy(&mut self, value: u8) {
        self.y = value;
        self.set_nz(value);
    }

    /// `LAX`: `LDA` and `TAX` in one ("Programming with unofficial opcodes").
    #[inline(always)]
    pub(crate) fn lax(&mut self, value: u8) {
        self.a = value;
        self.x = value;
        self.set_nz(value);
    }

    /// `ORA`.
    #[inline(always)]
    pub(crate) fn ora(&mut self, value: u8) {
        self.a |= value;
        self.set_nz(self.a);
    }

    /// `AND`.
    #[inline(always)]
    pub(crate) fn and(&mut self, value: u8) {
        self.a &= value;
        self.set_nz(self.a);
    }

    /// `EOR`.
    #[inline(always)]
    pub(crate) fn eor(&mut self, value: u8) {
        self.a ^= value;
        self.set_nz(self.a);
    }

    /// `BIT`: Z from A AND the value, N and V from its bits 7 and 6 (wiki, "Status flags").
    #[inline(always)]
    pub(crate) fn bit(&mut self, value: u8) {
        self.p =
            (self.p & !(N | V | Z)) | (value & (N | V)) | if self.a & value == 0 { Z } else { 0 };
    }

    /// `BIT #imm` on CMOS 65SC02: only modifies Z; N and V are unchanged (G65SC02 datasheet).
    #[inline(always)]
    pub(crate) fn bit_imm(&mut self, value: u8) {
        self.set_flag(Z, self.a & value == 0);
    }

    /// `TSB` on CMOS 65SC02: sets Z from A AND value, returns value OR A (G65SC02 datasheet).
    #[inline(always)]
    pub(crate) fn tsb(&mut self, value: u8) -> u8 {
        self.set_flag(Z, self.a & value == 0);
        value | self.a
    }

    /// `TRB` on CMOS 65SC02: sets Z from A AND value, returns value AND NOT A (G65SC02 datasheet).
    #[inline(always)]
    pub(crate) fn trb(&mut self, value: u8) -> u8 {
        self.set_flag(Z, self.a & value == 0);
        value & !self.a
    }

    /// `CMP`, `CPX` and `CPY`: `register` - `value`, which sets N, Z and C as a subtraction
    /// without borrow, C set when there is no borrow (wiki, "Status flags", C).
    #[inline(always)]
    pub(crate) fn compare(&mut self, register: u8, value: u8) {
        let result = register.wrapping_sub(value);
        self.set_nz(result);
        self.set_flag(C, register >= value);
    }

    /// `ADC`. In binary, C is the carry out of bit 7 and V the signed overflow (wiki, "Status
    /// flags"). In decimal (NMOS only), Clark's appendix A: the result and C as in his sequence 1,
    /// N and V as in sequence 2 (after the low digit is adjusted and before the high one is),
    /// and Z as in binary.
    pub(crate) fn adc(&mut self, value: u8) {
        if !self.decimal() {
            self.a = self.add_binary(value);
            return;
        }
        let carry = self.p & C;
        let binary = self.a.wrapping_add(value).wrapping_add(carry);
        // The low digit, adjusted by 6 when it is above 9, carries into the high one.
        let mut low = (self.a & 0x0F) + (value & 0x0F) + carry;
        if low >= 0x0A {
            low = ((low + 0x06) & 0x0F) + 0x10;
        }
        let sum = u16::from(self.a & 0xF0) + u16::from(value & 0xF0) + u16::from(low);
        // Sequence 2 adds the high digits as signed numbers: V is set when that leaves -128 to
        // 127, and N is its bit 7.
        let signed =
            i16::from((self.a & 0xF0) as i8) + i16::from((value & 0xF0) as i8) + i16::from(low);
        let adjusted = if sum >= 0xA0 { sum + 0x60 } else { sum };
        self.a = adjusted as u8;
        if self.is_cmos() {
            // Clark's appendix A (65C02): N and Z come from the adjusted BCD result; V from
            // sequence 2 before high-digit adjustment; C from carry out of bit 7.
            self.p = (self.p & !(N | V | Z | C))
                | (self.a & N)
                | if !(-128..=127).contains(&signed) { V } else { 0 }
                | if self.a == 0 { Z } else { 0 }
                | if adjusted > 0xFF { C } else { 0 };
        } else {
            self.p = (self.p & !(N | V | Z | C))
                | (signed as u8 & N)
                | if !(-128..=127).contains(&signed) { V } else { 0 }
                | if binary == 0 { Z } else { 0 }
                | if adjusted > 0xFF { C } else { 0 };
        }
    }

    /// A + `value` + C in binary, which sets N, Z, C (the carry out of bit 7) and V (the signed
    /// overflow) (wiki, "Status flags"). It returns the sum and does not store it.
    #[inline(always)]
    fn add_binary(&mut self, value: u8) -> u8 {
        let sum = u16::from(self.a) + u16::from(value) + u16::from(self.p & C);
        let result = sum as u8;
        let overflow = (self.a ^ result) & (value ^ result) & 0x80 != 0;
        self.set_flag(V, overflow);
        self.set_flag(C, sum > 0xFF);
        self.set_nz(result);
        result
    }

    /// `SBC`: in binary, `ADC` of the value's complement (wiki, "Programming with unofficial
    /// opcodes", "Duplicated instructions": $E9 adds 255 - the value). In decimal (NMOS only),
    /// the flags are those of binary, and the result is that of Clark's sequence 3: a borrow from
    /// either digit takes 6 more from it.
    pub(crate) fn sbc(&mut self, value: u8) {
        let borrow = i16::from(self.p & C == 0);
        let binary = self.add_binary(!value);
        if !self.decimal() {
            self.a = binary;
            return;
        }
        if self.is_cmos() {
            // Clark's appendix A, sequence 4 (65C02): low-nibble borrow subtracts 6 and overall
            // borrow subtracts $60; N and Z come from the final adjusted BCD result.
            let low = i16::from(self.a & 0x0F) - i16::from(value & 0x0F) - borrow;
            let mut difference = i16::from(self.a) - i16::from(value) - borrow;
            if difference < 0 {
                difference -= 0x60;
            }
            if low < 0 {
                difference -= 0x06;
            }
            self.a = difference as u8;
            self.set_nz(self.a);
        } else {
            let mut low = i16::from(self.a & 0x0F) - i16::from(value & 0x0F) - borrow;
            if low < 0 {
                low = ((low - 0x06) & 0x0F) - 0x10;
            }
            let mut difference = i16::from(self.a & 0xF0) - i16::from(value & 0xF0) + low;
            if difference < 0 {
                difference -= 0x60;
            }
            self.a = difference as u8;
        }
    }

    /// `ASL`: bit 7 goes to C.
    #[inline(always)]
    pub(crate) fn asl(&mut self, value: u8) -> u8 {
        let result = value << 1;
        self.set_flag(C, value & 0x80 != 0);
        self.set_nz(result);
        result
    }

    /// `LSR`: bit 0 goes to C.
    #[inline(always)]
    pub(crate) fn lsr(&mut self, value: u8) -> u8 {
        let result = value >> 1;
        self.set_flag(C, value & 0x01 != 0);
        self.set_nz(result);
        result
    }

    /// `ROL`: C goes in at bit 0, bit 7 goes to C.
    #[inline(always)]
    pub(crate) fn rol(&mut self, value: u8) -> u8 {
        let result = (value << 1) | (self.p & C);
        self.set_flag(C, value & 0x80 != 0);
        self.set_nz(result);
        result
    }

    /// `ROR`: C goes in at bit 7, bit 0 goes to C.
    #[inline(always)]
    pub(crate) fn ror(&mut self, value: u8) -> u8 {
        let result = (value >> 1) | ((self.p & C) << 7);
        self.set_flag(C, value & 0x01 != 0);
        self.set_nz(result);
        result
    }

    /// `INC`.
    #[inline(always)]
    pub(crate) fn inc(&mut self, value: u8) -> u8 {
        let result = value.wrapping_add(1);
        self.set_nz(result);
        result
    }

    /// `DEC`.
    #[inline(always)]
    pub(crate) fn dec(&mut self, value: u8) -> u8 {
        let result = value.wrapping_sub(1);
        self.set_nz(result);
        result
    }

    /// `SLO`: `ASL` on memory, then `ORA` with the result ("Programming with unofficial opcodes",
    /// "RMW instructions", as are the five below). It returns what is written back.
    #[inline(always)]
    pub(crate) fn slo(&mut self, value: u8) -> u8 {
        let result = self.asl(value);
        self.ora(result);
        result
    }

    /// `RLA`: `ROL` on memory, then `AND`.
    #[inline(always)]
    pub(crate) fn rla(&mut self, value: u8) -> u8 {
        let result = self.rol(value);
        self.and(result);
        result
    }

    /// `SRE`: `LSR` on memory, then `EOR`.
    #[inline(always)]
    pub(crate) fn sre(&mut self, value: u8) -> u8 {
        let result = self.lsr(value);
        self.eor(result);
        result
    }

    /// `RRA`: `ROR` on memory, then `ADC` with the carry that `ROR` left, in decimal too on the
    /// NMOS 6502 (64doc, "Decimal mode in NMOS 6500 series").
    #[inline(always)]
    pub(crate) fn rra(&mut self, value: u8) -> u8 {
        let result = self.ror(value);
        self.adc(result);
        result
    }

    /// `DCP`: `DEC` on memory, then `CMP`.
    #[inline(always)]
    pub(crate) fn dcp(&mut self, value: u8) -> u8 {
        let result = value.wrapping_sub(1);
        self.compare(self.a, result);
        result
    }

    /// `ISC`: `INC` on memory, then `SBC`, in decimal too on the NMOS 6502 (64doc, "Decimal mode
    /// in NMOS 6500 series").
    #[inline(always)]
    pub(crate) fn isc(&mut self, value: u8) -> u8 {
        let result = value.wrapping_add(1);
        self.sbc(result);
        result
    }

    /// `ANC`: `AND`, then C is a copy of N ("Programming with unofficial opcodes").
    #[inline(always)]
    pub(crate) fn anc(&mut self, value: u8) {
        self.and(value);
        self.set_flag(C, self.a & 0x80 != 0);
    }

    /// `ALR`: `AND`, then `LSR A` ("Programming with unofficial opcodes").
    #[inline(always)]
    pub(crate) fn alr(&mut self, value: u8) {
        let and = self.a & value;
        self.a = self.lsr(and);
    }

    /// `ARR`: `AND`, then `ROR A`. In binary, N and Z are those of the result, C is its bit 6 and
    /// V is its bit 6 XOR bit 5 ("Programming with unofficial opcodes"; 64doc, "6510/8502
    /// Undocumented Commands", $6B). In decimal (NMOS only), 64doc: N is the old C, Z is that
    /// of the result before it is adjusted, V is set when bit 6 differs between the `AND` and
    /// the result, and each digit of the result is adjusted by 6 when the same digit of the
    /// `AND`, plus its own bit 0, is above 5; C is set when the high digit is.
    pub(crate) fn arr(&mut self, value: u8) {
        let and = self.a & value;
        let carry = self.p & C;
        let result = (and >> 1) | (carry << 7);
        if !self.decimal() {
            self.a = result;
            self.set_nz(result);
            self.set_flag(C, result & 0x40 != 0);
            self.set_flag(V, (result ^ (result << 1)) & 0x40 != 0);
            return;
        }
        self.p = (self.p & !(N | Z | V))
            | (carry << 7)
            | if result == 0 { Z } else { 0 }
            | if (and ^ result) & 0x40 != 0 { V } else { 0 };
        let mut adjusted = result;
        let (low, high) = (and & 0x0F, and >> 4);
        if low + (low & 1) > 5 {
            adjusted = (adjusted & 0xF0) | (adjusted.wrapping_add(6) & 0x0F);
        }
        let high_adjusted = high + (high & 1) > 5;
        if high_adjusted {
            adjusted = adjusted.wrapping_add(0x60);
        }
        self.set_flag(C, high_adjusted);
        self.a = adjusted;
    }

    /// `AXS` (also `SBX`): X = (A AND X) - the value, with N, Z and C as `CMP` sets them; neither C
    /// nor D is used ("Programming with unofficial opcodes"; 64doc, $CB).
    #[inline(always)]
    pub(crate) fn axs(&mut self, value: u8) {
        let and = self.a & self.x;
        self.compare(and, value);
        self.x = and.wrapping_sub(value);
    }

    /// `ANE` (also `XAA`): A = (A OR $EE) AND X AND the value (64doc, $8B; the `nes6502` set
    /// agrees on $EE). "CPU unofficial opcodes" says that the constant depends on analog effects,
    /// and AccuracyCoin (`AccuracyCoin.asm`, `TEST_ANE_8B`) finds it different from one run to
    /// the next on a 2A03G. No measurement pins it on the 2A03, so $EE is kept there too (guess).
    #[inline(always)]
    pub(crate) fn ane(&mut self, value: u8) {
        self.a = (self.a | 0xEE) & self.x & value;
        self.set_nz(self.a);
    }

    /// `LXA` (also `ATX`, `LAX #`): A = X = (A OR a constant) AND the value.
    ///
    /// - On the 2A03 the constant is $FF, so A and X get the value: blargg's `instr_test-v5`
    ///   (`03-immediate`, `$AB`), whose checksums come from running the code on an NES
    ///   (`source/readme.txt`), passes only with $FF, as its values of A and of the operand (0, 1, 2, $40, $7F, $80, $81 and $FF) give every bit
    ///   of the constant (A = 0 with the operand $FF reads it whole). AccuracyCoin
    ///   (`TEST_LXA_AB`) says that it can differ between runs, and accepts $FF.
    /// - On the NMOS 6502 it is $EE (64doc, $AB, the version that it calls ANE's without X).
    ///
    /// SingleStepTests' `nes6502` set has $EE, as it was made by an implementation and not on a
    /// 2A03; `tests/single_step.rs` checks $AB with the 2A03's rule instead.
    #[inline(always)]
    pub(crate) fn lxa(&mut self, value: u8) {
        let constant = match self.variant {
            Variant::Ricoh2A03 => 0xFF,
            Variant::Nmos | Variant::Cmos65sc02 => 0xEE,
        };
        let result = (self.a | constant) & value;
        self.lax(result);
    }

    /// `LAS` (also `LAE`): A, X and S become the value AND S (64doc lists it among the reads of
    /// absolute indexed addressing; what it does is the `nes6502` set's).
    #[inline(always)]
    pub(crate) fn las(&mut self, value: u8) {
        let result = value & self.s;
        self.s = result;
        self.lax(result);
    }
}
