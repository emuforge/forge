//! Pure ALU and read-modify-write flag helpers for the Motorola HMOS M6805.
//!
//! All flag semantics follow the *Motorola M6805 HMOS / M146805 CMOS Family Microcomputer /
//! Microprocessor User's Manual* (M6805UM).

use crate::cc;

/// Sets `N` and `Z` from `value`, preserving `H`, `I`, `C`, and the fixed upper bits.
#[inline(always)]
pub(crate) fn set_nz(cc_reg: &mut u8, value: u8) {
    let mut flags = (*cc_reg & !(cc::N | cc::Z)) | cc::FIXED;
    if (value & 0x80) != 0 {
        flags |= cc::N;
    }
    if value == 0 {
        flags |= cc::Z;
    }
    *cc_reg = flags;
}

/// Sets or clears `C` while preserving all other flags.
#[inline(always)]
pub(crate) fn set_c(cc_reg: &mut u8, carry: bool) {
    if carry {
        *cc_reg = (*cc_reg | cc::C) | cc::FIXED;
    } else {
        *cc_reg = (*cc_reg & !cc::C) | cc::FIXED;
    }
}

/// `ADD` (`A + operand`): updates `H`, `N`, `Z`, `C`.
#[inline(always)]
pub(crate) fn add(cc_reg: &mut u8, lhs: u8, rhs: u8) -> u8 {
    let sum = u16::from(lhs) + u16::from(rhs);
    let result = sum as u8;
    let half = (lhs & 0x0F) + (rhs & 0x0F) > 0x0F;
    let mut flags = (*cc_reg & !(cc::H | cc::N | cc::Z | cc::C)) | cc::FIXED;
    if half {
        flags |= cc::H;
    }
    if (result & 0x80) != 0 {
        flags |= cc::N;
    }
    if result == 0 {
        flags |= cc::Z;
    }
    if sum > 0xFF {
        flags |= cc::C;
    }
    *cc_reg = flags;
    result
}

/// `ADC` (`A + operand + C`): updates `H`, `N`, `Z`, `C`.
#[inline(always)]
pub(crate) fn adc(cc_reg: &mut u8, lhs: u8, rhs: u8) -> u8 {
    let carry_in = u8::from((*cc_reg & cc::C) != 0);
    let sum = u16::from(lhs) + u16::from(rhs) + u16::from(carry_in);
    let result = sum as u8;
    let half = (lhs & 0x0F) + (rhs & 0x0F) + carry_in > 0x0F;
    let mut flags = (*cc_reg & !(cc::H | cc::N | cc::Z | cc::C)) | cc::FIXED;
    if half {
        flags |= cc::H;
    }
    if (result & 0x80) != 0 {
        flags |= cc::N;
    }
    if result == 0 {
        flags |= cc::Z;
    }
    if sum > 0xFF {
        flags |= cc::C;
    }
    *cc_reg = flags;
    result
}

/// `SUB`, `CMP`, `CPX` (`lhs - rhs`): updates `N`, `Z`, `C` (`H` is unchanged).
#[inline(always)]
pub(crate) fn sub(cc_reg: &mut u8, lhs: u8, rhs: u8) -> u8 {
    let diff = u16::from(lhs).wrapping_sub(u16::from(rhs));
    let result = diff as u8;
    let mut flags = (*cc_reg & !(cc::N | cc::Z | cc::C)) | cc::FIXED;
    if (result & 0x80) != 0 {
        flags |= cc::N;
    }
    if result == 0 {
        flags |= cc::Z;
    }
    if u16::from(lhs) < u16::from(rhs) {
        flags |= cc::C;
    }
    *cc_reg = flags;
    result
}

/// `SBC` (`lhs - rhs - C`): updates `N`, `Z`, `C` (`H` is unchanged).
#[inline(always)]
pub(crate) fn sbc(cc_reg: &mut u8, lhs: u8, rhs: u8) -> u8 {
    let borrow_in = u16::from((*cc_reg & cc::C) != 0);
    let subtrahend = u16::from(rhs) + borrow_in;
    let result = u16::from(lhs).wrapping_sub(subtrahend) as u8;
    let mut flags = (*cc_reg & !(cc::N | cc::Z | cc::C)) | cc::FIXED;
    if (result & 0x80) != 0 {
        flags |= cc::N;
    }
    if result == 0 {
        flags |= cc::Z;
    }
    if u16::from(lhs) < subtrahend {
        flags |= cc::C;
    }
    *cc_reg = flags;
    result
}

/// `NEG` (`0 - val`): updates `N`, `Z`, `C` (`C` set iff `val != 0`).
#[inline(always)]
pub(crate) fn neg(cc_reg: &mut u8, value: u8) -> u8 {
    let result = 0u8.wrapping_sub(value);
    set_nz(cc_reg, result);
    set_c(cc_reg, result != 0);
    result
}

/// `COM` (`!val`): updates `N`, `Z`, and always sets `C = 1`.
#[inline(always)]
pub(crate) fn com(cc_reg: &mut u8, value: u8) -> u8 {
    let result = !value;
    set_nz(cc_reg, result);
    set_c(cc_reg, true);
    result
}

/// `LSR` (logical shift right): `N = 0`, updates `Z`, `C = old bit 0`.
#[inline(always)]
pub(crate) fn lsr(cc_reg: &mut u8, value: u8) -> u8 {
    let carry = (value & 0x01) != 0;
    let result = value >> 1;
    set_nz(cc_reg, result);
    set_c(cc_reg, carry);
    result
}

/// `ROR` (rotate right through carry): updates `N`, `Z`, `C = old bit 0`.
#[inline(always)]
pub(crate) fn ror(cc_reg: &mut u8, value: u8) -> u8 {
    let old_carry = u8::from((*cc_reg & cc::C) != 0);
    let new_carry = (value & 0x01) != 0;
    let result = (value >> 1) | (old_carry << 7);
    set_nz(cc_reg, result);
    set_c(cc_reg, new_carry);
    result
}

/// `ASR` (arithmetic shift right): preserves bit 7, updates `N`, `Z`, `C = old bit 0`.
#[inline(always)]
pub(crate) fn asr(cc_reg: &mut u8, value: u8) -> u8 {
    let carry = (value & 0x01) != 0;
    let result = (value >> 1) | (value & 0x80);
    set_nz(cc_reg, result);
    set_c(cc_reg, carry);
    result
}

/// `ASL` / `LSL` (arithmetic/logical shift left): updates `N`, `Z`, `C = old bit 7`.
#[inline(always)]
pub(crate) fn asl(cc_reg: &mut u8, value: u8) -> u8 {
    let carry = (value & 0x80) != 0;
    let result = value << 1;
    set_nz(cc_reg, result);
    set_c(cc_reg, carry);
    result
}

/// `ROL` (rotate left through carry): updates `N`, `Z`, `C = old bit 7`.
#[inline(always)]
pub(crate) fn rol(cc_reg: &mut u8, value: u8) -> u8 {
    let old_carry = u8::from((*cc_reg & cc::C) != 0);
    let new_carry = (value & 0x80) != 0;
    let result = (value << 1) | old_carry;
    set_nz(cc_reg, result);
    set_c(cc_reg, new_carry);
    result
}

/// `DEC` (`val - 1`): updates `N`, `Z` (`C` unchanged).
#[inline(always)]
pub(crate) fn dec(cc_reg: &mut u8, value: u8) -> u8 {
    let result = value.wrapping_sub(1);
    set_nz(cc_reg, result);
    result
}

/// `INC` (`val + 1`): updates `N`, `Z` (`C` unchanged).
#[inline(always)]
pub(crate) fn inc(cc_reg: &mut u8, value: u8) -> u8 {
    let result = value.wrapping_add(1);
    set_nz(cc_reg, result);
    result
}

/// `TST`: updates `N`, `Z` (`C` unchanged).
#[inline(always)]
pub(crate) fn tst(cc_reg: &mut u8, value: u8) {
    set_nz(cc_reg, value);
}

/// `CLR`: sets `N = 0`, `Z = 1` (`C` unchanged), returns `0`.
#[inline(always)]
pub(crate) fn clr(cc_reg: &mut u8) -> u8 {
    set_nz(cc_reg, 0);
    0
}
