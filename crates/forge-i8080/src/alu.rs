//! Intel 8080 arithmetic and logic unit (ALU) and flag semantics.
//!
//! All rules follow the *Intel 8080 Microcomputer Systems User's Manual* (1975) and *Intel 8080
//! Assembly Language Programming Manual* (1975):
//!
//! - Fixed flag bits: bit 1 is always 1, bits 3 and 5 are always 0.
//! - `P` (bit 2) is always even parity of the 8-bit result, never signed overflow.
//! - Subtraction (`SUB`, `SBB`, `CMP`, `DCR`) uses two's-complement addition internally, so `AC`
//!   is the carry out of bit 3 of `a + (!b) + (1 - cy)` (i.e. set when there is NO half-borrow),
//!   while `CY` is inverted to represent borrow (`1` when `a < b + cy`).
//! - `ANA` / `ANI` clear `CY` and set `AC` to bit 3 of `(a | operand)`.
//! - `XRA` / `XRI` / `ORA` / `ORI` clear both `CY` and `AC`.
//! - `DAA` performs two-step BCD addition adjustment (the 8080 has no subtract flag).

use crate::Cpu;
use crate::flag::{self, AC, CY, ONE, P, S, Z};

/// Precomputed `S | Z | P | ONE` flag byte for every 8-bit result value.
pub(crate) const SZP: [u8; 256] = {
    let mut table = [0u8; 256];
    let mut value = 0usize;
    while value < 256 {
        let byte = value as u8;
        let sign = byte & S;
        let zero = if byte == 0 { Z } else { 0 };
        let parity = if byte.count_ones().is_multiple_of(2) { P } else { 0 };
        table[value] = sign | zero | parity | ONE;
        value += 1;
    }
    table
};

impl Cpu {
    /// Executes one of the eight accumulator ALU operations (`ADD`, `ADC`, `SUB`, `SBB`, `ANA`,
    /// `XRA`, `ORA`, `CMP`) indexed by opcode bits 5..=3.
    #[inline(always)]
    pub(crate) fn alu(&mut self, operation: u8, value: u8) {
        match operation & 7 {
            0 => self.add8(value, 0),
            1 => self.add8(value, self.f & CY),
            2 => self.a = self.sub8(value, 0),
            3 => self.a = self.sub8(value, self.f & CY),
            4 => self.ana(value),
            5 => self.xra(value),
            6 => self.ora(value),
            _ => {
                let _ = self.sub8(value, 0);
            }
        }
    }

    /// `ADD` / `ADC` / `ADI` / `ACI`: `A = A + value + carry`.
    #[inline(always)]
    fn add8(&mut self, value: u8, carry: u8) {
        let a = self.a;
        let sum = u16::from(a) + u16::from(value) + u16::from(carry);
        let result = sum as u8;
        let ac = (a ^ value ^ result) & AC;
        let cy = (sum >> 8) as u8 & CY;
        self.a = result;
        self.f = SZP[usize::from(result)] | ac | cy;
    }

    /// `SUB` / `SBB` / `SUI` / `SBI` / `CMP` / `CPI`: returns `A - value - carry` and sets flags.
    ///
    /// Computed as two's-complement addition `A + (!value) + (1 - carry)`:
    /// - `AC` is the carry out of bit 3 of that addition (`!(a ^ value ^ result) & AC`).
    /// - `CY` is the inverted carry out of bit 7 (1 on borrow).
    #[inline(always)]
    fn sub8(&mut self, value: u8, carry: u8) -> u8 {
        let a = self.a;
        let rhs = !value;
        let cin = 1 - carry;
        let sum = u16::from(a) + u16::from(rhs) + u16::from(cin);
        let result = sum as u8;
        let ac = (!(a ^ value ^ result)) & AC;
        let cy = if sum <= 0xFF { CY } else { 0 };
        self.f = SZP[usize::from(result)] | ac | cy;
        result
    }

    /// `ANA` / `ANI`: `A &= value`. Clears `CY`; sets `AC` to bit 3 of `(old_a | value)`
    /// (the manual, `ANA` / `ANI` note comparing 8080 and 8085).
    #[inline(always)]
    fn ana(&mut self, value: u8) {
        let ac = if ((self.a | value) & 0x08) != 0 { AC } else { 0 };
        self.a &= value;
        self.f = SZP[usize::from(self.a)] | ac;
    }

    /// `XRA` / `XRI`: `A ^= value`. Clears `CY` and `AC`.
    #[inline(always)]
    fn xra(&mut self, value: u8) {
        self.a ^= value;
        self.f = SZP[usize::from(self.a)];
    }

    /// `ORA` / `ORI`: `A |= value`. Clears `CY` and `AC`.
    #[inline(always)]
    fn ora(&mut self, value: u8) {
        self.a |= value;
        self.f = SZP[usize::from(self.a)];
    }

    /// `INR`: increments `value` by 1. Affects `S`, `Z`, `AC`, `P`; preserves `CY`.
    #[inline(always)]
    pub(crate) fn inr(&mut self, value: u8) -> u8 {
        let result = value.wrapping_add(1);
        let ac = if (value & 0x0F) == 0x0F { AC } else { 0 };
        self.f = SZP[usize::from(result)] | ac | (self.f & CY);
        result
    }

    /// `DCR`: decrements `value` by 1. Affects `S`, `Z`, `AC`, `P`; preserves `CY`.
    ///
    /// Two's-complement addition `value + 0xFF` carries out of bit 3 whenever `(value & 0x0F) != 0`.
    #[inline(always)]
    pub(crate) fn dcr(&mut self, value: u8) -> u8 {
        let result = value.wrapping_sub(1);
        let ac = if (value & 0x0F) != 0 { AC } else { 0 };
        self.f = SZP[usize::from(result)] | ac | (self.f & CY);
        result
    }

    /// `DAD rp`: `HL += value`. Affects `CY` only; `S`, `Z`, `AC`, `P` are preserved.
    #[inline(always)]
    pub(crate) fn dad(&mut self, value: u16) {
        let sum = u32::from(self.hl) + u32::from(value);
        self.hl = sum as u16;
        let cy = if sum > 0xFFFF { CY } else { 0 };
        self.f = flag::normalize((self.f & !CY) | cy);
    }

    /// `DAA`: Decimal Adjust Accumulator (the manual, `DAA`).
    ///
    /// Step 1: if low nibble > 9 or `AC == 1`, add `0x06`, setting `AC` from the bit-3 carry and
    /// updating `CY` if bit 7 overflows.
    /// Step 2: if high nibble > 9 or `CY == 1`, add `0x60`, setting `CY` if bit 7 overflows
    /// (preserving a previously set `CY`).
    pub(crate) fn daa(&mut self) {
        let mut a = u16::from(self.a);
        let mut cy = (self.f & CY) != 0;
        let ac;

        if (a & 0x0F) > 9 || (self.f & AC) != 0 {
            ac = ((a & 0x0F) + 6) > 0x0F;
            a += 6;
            if a > 0xFF {
                cy = true;
                a &= 0xFF;
            }
        } else {
            ac = false;
        }

        if (a >> 4) > 9 || cy {
            a += 0x60;
            if a > 0xFF {
                cy = true;
            }
        }

        self.a = a as u8;
        self.f = SZP[usize::from(self.a)] | if ac { AC } else { 0 } | if cy { CY } else { 0 };
    }

    /// `RLC` (`0`), `RRC` (`1`), `RAL` (`2`), `RAR` (`3`). Affects `CY` only.
    #[inline(always)]
    pub(crate) fn rotate_a(&mut self, operation: u8) {
        let a = self.a;
        let old_cy = self.f & CY;
        let (result, new_cy) = match operation & 3 {
            0 => (a.rotate_left(1), a >> 7),
            1 => (a.rotate_right(1), a & 1),
            2 => ((a << 1) | old_cy, a >> 7),
            _ => ((a >> 1) | (old_cy << 7), a & 1),
        };
        self.a = result;
        self.f = flag::normalize((self.f & !CY) | new_cy);
    }

    /// Evaluates one of the eight 8080 branch conditions (`NZ, Z, NC, C, PO, PE, P, M`).
    #[inline(always)]
    pub(crate) const fn condition(&self, code: u8) -> bool {
        match code & 7 {
            0 => (self.f & Z) == 0,
            1 => (self.f & Z) != 0,
            2 => (self.f & CY) == 0,
            3 => (self.f & CY) != 0,
            4 => (self.f & P) == 0,
            5 => (self.f & P) != 0,
            6 => (self.f & S) == 0,
            _ => (self.f & S) != 0,
        }
    }
}
