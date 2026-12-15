//! NMOS 6502 arithmetic, logical, shift, rotate, and BCD decimal-mode operations.
//!
//! Derived from the *MOS Technology MCS6500 Microcomputer Family Programming Manual* (1976)
//! and Bruce Clark's public *Decimal Mode* specification (Appendix A) for NMOS 6502 BCD
//! `ADC`/`SBC` results and flags.

use crate::Cpu;
use crate::flag::{C, D, N, V, Z};

impl Cpu {
    /// Updates `N` (bit 7) and `Z` (value == 0) flags from `value`.
    #[inline(always)]
    pub(crate) fn set_nz(&mut self, value: u8) {
        self.p = (self.p & !(N | Z)) | (value & N) | if value == 0 { Z } else { 0 };
    }

    /// Sets or clears a single status flag mask in `self.p`.
    #[inline(always)]
    pub(crate) fn set_flag(&mut self, mask: u8, on: bool) {
        if on {
            self.p |= mask;
        } else {
            self.p &= !mask;
        }
    }

    /// `LDA`: loads `value` into `A` and updates `N`, `Z`.
    #[inline(always)]
    pub(crate) fn lda(&mut self, value: u8) {
        self.a = value;
        self.set_nz(value);
    }

    /// `LDX`: loads `value` into `X` and updates `N`, `Z`.
    #[inline(always)]
    pub(crate) fn ldx(&mut self, value: u8) {
        self.x = value;
        self.set_nz(value);
    }

    /// `LDY`: loads `value` into `Y` and updates `N`, `Z`.
    #[inline(always)]
    pub(crate) fn ldy(&mut self, value: u8) {
        self.y = value;
        self.set_nz(value);
    }

    /// `ORA`: bitwise OR of `A` and `value`, updating `N`, `Z`.
    #[inline(always)]
    pub(crate) fn ora(&mut self, value: u8) {
        self.a |= value;
        self.set_nz(self.a);
    }

    /// `AND`: bitwise AND of `A` and `value`, updating `N`, `Z`.
    #[inline(always)]
    pub(crate) fn and(&mut self, value: u8) {
        self.a &= value;
        self.set_nz(self.a);
    }

    /// `EOR`: bitwise XOR of `A` and `value`, updating `N`, `Z`.
    #[inline(always)]
    pub(crate) fn eor(&mut self, value: u8) {
        self.a ^= value;
        self.set_nz(self.a);
    }

    /// `BIT`: tests `A & value`; sets `Z` if zero, copies bits 7 and 6 of `value` to `N` and `V`.
    #[inline(always)]
    pub(crate) fn bit(&mut self, value: u8) {
        self.p =
            (self.p & !(N | V | Z)) | (value & (N | V)) | if self.a & value == 0 { Z } else { 0 };
    }

    /// `CMP`, `CPX`, `CPY`: compares `register` against `value`, setting `N`, `Z`, and `C`.
    #[inline(always)]
    pub(crate) fn compare(&mut self, register: u8, value: u8) {
        let diff = register.wrapping_sub(value);
        self.set_nz(diff);
        self.set_flag(C, register >= value);
    }

    /// Binary addition `A + value + C`, updating `N`, `V`, `Z`, `C` and returning the 8-bit sum.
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

    /// `ADC`: adds `value` and carry to `A`, supporting both binary and NMOS 6502 BCD decimal mode.
    pub(crate) fn adc(&mut self, value: u8) {
        if self.p & D == 0 {
            self.a = self.add_binary(value);
            return;
        }
        let carry = self.p & C;
        let binary = self.a.wrapping_add(value).wrapping_add(carry);
        let mut low = (self.a & 0x0F) + (value & 0x0F) + carry;
        if low >= 0x0A {
            low = ((low + 0x06) & 0x0F) + 0x10;
        }
        let sum = u16::from(self.a & 0xF0) + u16::from(value & 0xF0) + u16::from(low);
        let signed =
            i16::from((self.a & 0xF0) as i8) + i16::from((value & 0xF0) as i8) + i16::from(low);
        let adjusted = if sum >= 0xA0 { sum + 0x60 } else { sum };
        self.a = adjusted as u8;
        // NMOS 6502 decimal ADC flags: Z from binary sum, N/V from pre-high-adjust signed sum,
        // C from BCD carry out of bit 7.
        self.p = (self.p & !(N | V | Z | C))
            | (signed as u8 & N)
            | if !(-128..=127).contains(&signed) { V } else { 0 }
            | if binary == 0 { Z } else { 0 }
            | if adjusted > 0xFF { C } else { 0 };
    }

    /// `SBC`: subtracts `value` with borrow (`1 - C`) from `A`, supporting both binary and NMOS
    /// 6502 BCD decimal mode.
    pub(crate) fn sbc(&mut self, value: u8) {
        let borrow = i16::from(self.p & C == 0);
        let binary = self.add_binary(!value);
        if self.p & D == 0 {
            self.a = binary;
            return;
        }
        // NMOS 6502 decimal SBC keeps binary N, V, Z, C flags and adjusts each BCD digit on borrow.
        let mut low = i16::from(self.a & 0x0F) - i16::from(value & 0x0F) - borrow;
        if low < 0 {
            low = ((low - 0x06) & 0x0F) - 0x10;
        }
        let mut diff = i16::from(self.a & 0xF0) - i16::from(value & 0xF0) + low;
        if diff < 0 {
            diff -= 0x60;
        }
        self.a = diff as u8;
    }

    /// `ASL`: shifts left by 1; bit 7 moves into `C`, bit 0 becomes 0.
    #[inline(always)]
    pub(crate) fn asl(&mut self, value: u8) -> u8 {
        let result = value << 1;
        self.set_flag(C, value & 0x80 != 0);
        self.set_nz(result);
        result
    }

    /// `LSR`: shifts right by 1; bit 0 moves into `C`, bit 7 becomes 0.
    #[inline(always)]
    pub(crate) fn lsr(&mut self, value: u8) -> u8 {
        let result = value >> 1;
        self.set_flag(C, value & 0x01 != 0);
        self.set_nz(result);
        result
    }

    /// `ROL`: rotates left by 1 through `C`.
    #[inline(always)]
    pub(crate) fn rol(&mut self, value: u8) -> u8 {
        let result = (value << 1) | (self.p & C);
        self.set_flag(C, value & 0x80 != 0);
        self.set_nz(result);
        result
    }

    /// `ROR`: rotates right by 1 through `C`.
    #[inline(always)]
    pub(crate) fn ror(&mut self, value: u8) -> u8 {
        let result = (value >> 1) | ((self.p & C) << 7);
        self.set_flag(C, value & 0x01 != 0);
        self.set_nz(result);
        result
    }

    /// `INC`: increments `value` by 1 (wrapping) and updates `N`, `Z`.
    #[inline(always)]
    pub(crate) fn inc(&mut self, value: u8) -> u8 {
        let result = value.wrapping_add(1);
        self.set_nz(result);
        result
    }

    /// `DEC`: decrements `value` by 1 (wrapping) and updates `N`, `Z`.
    #[inline(always)]
    pub(crate) fn dec(&mut self, value: u8) -> u8 {
        let result = value.wrapping_sub(1);
        self.set_nz(result);
        result
    }
}
