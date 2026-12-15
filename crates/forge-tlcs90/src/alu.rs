//! 8-bit and 16-bit ALU, multiply/divide, shift/rotate, and condition-code helpers
//! for the Toshiba TLCS-90 CPU.

use crate::flag;

/// Mask for the flag bits preserved across standard ALU operations (`I` and `X`).
const PRESERVE_IX: u8 = flag::I | flag::X;

/// Returns `true` when `val` has even parity (an even number of `1` bits).
#[inline]
pub(crate) const fn even_parity8(val: u8) -> bool {
    val.count_ones().is_multiple_of(2)
}

/// Returns `true` when `val` has even parity (an even number of `1` bits).
#[inline]
pub(crate) const fn even_parity16(val: u16) -> bool {
    val.count_ones().is_multiple_of(2)
}

/// Evaluates one of the 16 TLCS-90 4-bit condition codes (`0x0..=0xF`) against `f`.
///
/// Encoding from the Toshiba TLCS-90 User's Manual:
/// - `0x0`: `F` (false)          | `0x8`: `T` (true)
/// - `0x1`: `LT` (`S ^ V`)       | `0x9`: `GE` (`!(S ^ V)`)
/// - `0x2`: `LE` (`Z | (S ^ V)`) | `0xA`: `GT` (`!(Z | (S ^ V))`)
/// - `0x3`: `ULE` (`C | Z`)      | `0xB`: `UGT` (`!(C | Z)`)
/// - `0x4`: `OV`/`PE` (`V`)      | `0xC`: `NOV`/`PO` (`!V`)
/// - `0x5`: `M`/`MI` (`S`)       | `0xD`: `P`/`PL` (`!S`)
/// - `0x6`: `Z`/`EQ` (`Z`)       | `0xE`: `NZ`/`NE` (`!Z`)
/// - `0x7`: `C`/`ULT` (`C`)      | `0xF`: `NC`/`UGE` (`!C`)
#[inline]
pub(crate) const fn eval_cc(f: u8, cc: u8) -> bool {
    let s = (f & flag::S) != 0;
    let z = (f & flag::Z) != 0;
    let v = (f & flag::V) != 0;
    let c = (f & flag::C) != 0;
    let cond = match cc & 0x07 {
        0 => false,
        1 => s ^ v,
        2 => z || (s ^ v),
        3 => c || z,
        4 => v,
        5 => s,
        6 => z,
        _ => c,
    };
    if (cc & 0x08) != 0 { !cond } else { cond }
}

/// 8-bit `ADD` (and `ADC` when `carry_in` is `true`).
#[inline]
pub(crate) const fn add8(a: u8, b: u8, carry_in: bool, old_f: u8) -> (u8, u8) {
    let cin = carry_in as u16;
    let sum = (a as u16) + (b as u16) + cin;
    let res = sum as u8;
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if ((a & 0x0F) + (b & 0x0F) + (cin as u8)) > 0x0F {
        f |= flag::H;
    }
    if ((a ^ res) & (b ^ res) & 0x80) != 0 {
        f |= flag::V;
    }
    if sum > 0xFF {
        f |= flag::C;
    }
    (res, f)
}

/// 8-bit `SUB`, `CP`, and `SBC` (when `carry_in` is `true`).
#[inline]
pub(crate) const fn sub8(a: u8, b: u8, carry_in: bool, old_f: u8) -> (u8, u8) {
    let cin = carry_in as i16;
    let diff = (a as i16) - (b as i16) - cin;
    let res = diff as u8;
    let mut f = (old_f & PRESERVE_IX) | flag::N;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if ((a & 0x0F) as i16) - ((b & 0x0F) as i16) - cin < 0 {
        f |= flag::H;
    }
    if ((a ^ b) & (a ^ res) & 0x80) != 0 {
        f |= flag::V;
    }
    if diff < 0 {
        f |= flag::C;
    }
    (res, f)
}

/// 8-bit `AND`. Sets `H = 1`, `N = 0`, `C = 0`, `V = even parity`.
#[inline]
pub(crate) const fn and8(a: u8, b: u8, old_f: u8) -> (u8, u8) {
    let res = a & b;
    let mut f = (old_f & PRESERVE_IX) | flag::H;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity8(res) {
        f |= flag::V;
    }
    (res, f)
}

/// 8-bit `XOR`. Clears `H`, `N`, `C`, sets `V = even parity`.
#[inline]
pub(crate) const fn xor8(a: u8, b: u8, old_f: u8) -> (u8, u8) {
    let res = a ^ b;
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity8(res) {
        f |= flag::V;
    }
    (res, f)
}

/// 8-bit `OR`. Clears `H`, `N`, `C`, sets `V = even parity`.
#[inline]
pub(crate) const fn or8(a: u8, b: u8, old_f: u8) -> (u8, u8) {
    let res = a | b;
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity8(res) {
        f |= flag::V;
    }
    (res, f)
}

/// Executes one of the 8 standard 8-bit ALU operations (`0..=7`:
/// `ADD, ADC, SUB, SBC, AND, XOR, OR, CP`).
///
/// Returns `(result, new_f, write_back)` where `write_back` is `false` for `CP`.
#[inline]
pub(crate) const fn alu8(op: u8, a: u8, b: u8, old_f: u8) -> (u8, u8, bool) {
    let c = (old_f & flag::C) != 0;
    match op & 7 {
        0 => {
            let (r, f) = add8(a, b, false, old_f);
            (r, f, true)
        }
        1 => {
            let (r, f) = add8(a, b, c, old_f);
            (r, f, true)
        }
        2 => {
            let (r, f) = sub8(a, b, false, old_f);
            (r, f, true)
        }
        3 => {
            let (r, f) = sub8(a, b, c, old_f);
            (r, f, true)
        }
        4 => {
            let (r, f) = and8(a, b, old_f);
            (r, f, true)
        }
        5 => {
            let (r, f) = xor8(a, b, old_f);
            (r, f, true)
        }
        6 => {
            let (r, f) = or8(a, b, old_f);
            (r, f, true)
        }
        _ => {
            let (_, f) = sub8(a, b, false, old_f);
            (a, f, false)
        }
    }
}

/// 8-bit `INC`. Preserves `C`, `I`, and `X`.
#[inline]
pub(crate) const fn inc8(val: u8, old_f: u8) -> (u8, u8) {
    let res = val.wrapping_add(1);
    let mut f = old_f & (PRESERVE_IX | flag::C);
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if (val & 0x0F) == 0x0F {
        f |= flag::H;
    }
    if val == 0x7F {
        f |= flag::V;
    }
    (res, f)
}

/// 8-bit `DEC`. Preserves `C`, `I`, and `X`.
#[inline]
pub(crate) const fn dec8(val: u8, old_f: u8) -> (u8, u8) {
    let res = val.wrapping_sub(1);
    let mut f = (old_f & (PRESERVE_IX | flag::C)) | flag::N;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if (val & 0x0F) == 0x00 {
        f |= flag::H;
    }
    if val == 0x80 {
        f |= flag::V;
    }
    (res, f)
}

/// Decimal Adjust Accumulator (`DAA A`).
#[inline]
pub(crate) const fn daa(a: u8, old_f: u8) -> (u8, u8) {
    let n = (old_f & flag::N) != 0;
    let h = (old_f & flag::H) != 0;
    let c = (old_f & flag::C) != 0;

    let mut corr: u8 = 0;
    let mut new_c = c;
    if h || (a & 0x0F) > 9 {
        corr |= 0x06;
    }
    if c || a > 0x99 {
        corr |= 0x60;
        new_c = true;
    }

    let res = if n { a.wrapping_sub(corr) } else { a.wrapping_add(corr) };
    let mut f = old_f & (PRESERVE_IX | flag::N);
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if ((a ^ res) & 0x10) != 0 {
        f |= flag::H;
    }
    if even_parity8(res) {
        f |= flag::V;
    }
    if new_c {
        f |= flag::C;
    }
    (res, f)
}

/// 16-bit `ADD` (`ADD HL/IX/IY/SP, ...`).
///
/// Per the Toshiba TLCS-90 User's Manual, 16-bit `ADD` updates `H`, `N = 0`, and `C`,
/// leaving `S`, `Z`, `I`, `X`, and `V` unchanged.
#[inline]
pub(crate) const fn add16(a: u16, b: u16, old_f: u8) -> (u16, u8) {
    let sum = (a as u32) + (b as u32);
    let res = sum as u16;
    let mut f = old_f & (flag::S | flag::Z | PRESERVE_IX | flag::V);
    if ((a & 0x0FFF) + (b & 0x0FFF)) > 0x0FFF {
        f |= flag::H;
    }
    if sum > 0xFFFF {
        f |= flag::C;
    }
    (res, f)
}

/// 16-bit `ADC HL, ...`. Updates `S`, `Z`, `H`, `V`, `N = 0`, `C`.
#[inline]
pub(crate) const fn adc16(a: u16, b: u16, carry_in: bool, old_f: u8) -> (u16, u8) {
    let cin = carry_in as u32;
    let sum = (a as u32) + (b as u32) + cin;
    let res = sum as u16;
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if ((a & 0x0FFF) as u32) + ((b & 0x0FFF) as u32) + cin > 0x0FFF {
        f |= flag::H;
    }
    if ((a ^ res) & (b ^ res) & 0x8000) != 0 {
        f |= flag::V;
    }
    if sum > 0xFFFF {
        f |= flag::C;
    }
    (res, f)
}

/// 16-bit `SUB`, `CP`, and `SBC` on `HL`. Updates `S`, `Z`, `H`, `V`, `N = 1`, `C`.
#[inline]
pub(crate) const fn sub16(a: u16, b: u16, carry_in: bool, old_f: u8) -> (u16, u8) {
    let cin = carry_in as i32;
    let diff = (a as i32) - (b as i32) - cin;
    let res = diff as u16;
    let mut f = (old_f & PRESERVE_IX) | flag::N;
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if ((a & 0x0FFF) as i32) - ((b & 0x0FFF) as i32) - cin < 0 {
        f |= flag::H;
    }
    if ((a ^ b) & (a ^ res) & 0x8000) != 0 {
        f |= flag::V;
    }
    if diff < 0 {
        f |= flag::C;
    }
    (res, f)
}

/// 16-bit `AND HL, ...`.
#[inline]
pub(crate) const fn and16(a: u16, b: u16, old_f: u8) -> (u16, u8) {
    let res = a & b;
    let mut f = (old_f & PRESERVE_IX) | flag::H;
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity16(res) {
        f |= flag::V;
    }
    (res, f)
}

/// 16-bit `XOR HL, ...`.
#[inline]
pub(crate) const fn xor16(a: u16, b: u16, old_f: u8) -> (u16, u8) {
    let res = a ^ b;
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity16(res) {
        f |= flag::V;
    }
    (res, f)
}

/// 16-bit `OR HL, ...`.
#[inline]
pub(crate) const fn or16(a: u16, b: u16, old_f: u8) -> (u16, u8) {
    let res = a | b;
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity16(res) {
        f |= flag::V;
    }
    (res, f)
}

/// Executes one of the 8 16-bit `HL` ALU operations (`0..=7`:
/// `ADD, ADC, SUB, SBC, AND, XOR, OR, CP`).
///
/// Returns `(result, new_f, write_back)` where `write_back` is `false` for `CP`.
#[inline]
pub(crate) const fn alu16(op: u8, a: u16, b: u16, old_f: u8) -> (u16, u8, bool) {
    let c = (old_f & flag::C) != 0;
    match op & 7 {
        0 => {
            let (r, f) = add16(a, b, old_f);
            (r, f, true)
        }
        1 => {
            let (r, f) = adc16(a, b, c, old_f);
            (r, f, true)
        }
        2 => {
            let (r, f) = sub16(a, b, false, old_f);
            (r, f, true)
        }
        3 => {
            let (r, f) = sub16(a, b, c, old_f);
            (r, f, true)
        }
        4 => {
            let (r, f) = and16(a, b, old_f);
            (r, f, true)
        }
        5 => {
            let (r, f) = xor16(a, b, old_f);
            (r, f, true)
        }
        6 => {
            let (r, f) = or16(a, b, old_f);
            (r, f, true)
        }
        _ => {
            let (_, f) = sub16(a, b, false, old_f);
            (a, f, false)
        }
    }
}

/// 16-bit memory `INCW`. Updates `S`, `Z`, `H`, `V`, `N = 0`, preserves `C`, `I`, `X`.
#[inline]
pub(crate) const fn inc16_mem(val: u16, old_f: u8) -> (u16, u8) {
    let res = val.wrapping_add(1);
    let mut f = old_f & (PRESERVE_IX | flag::C);
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if (val & 0x0FFF) == 0x0FFF {
        f |= flag::H;
    }
    if val == 0x7FFF {
        f |= flag::V;
    }
    (res, f)
}

/// 16-bit memory `DECW`. Updates `S`, `Z`, `H`, `V`, `N = 1`, preserves `C`, `I`, `X`.
#[inline]
pub(crate) const fn dec16_mem(val: u16, old_f: u8) -> (u16, u8) {
    let res = val.wrapping_sub(1);
    let mut f = (old_f & (PRESERVE_IX | flag::C)) | flag::N;
    if (res & 0x8000) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if (val & 0x0FFF) == 0x0000 {
        f |= flag::H;
    }
    if val == 0x8000 {
        f |= flag::V;
    }
    (res, f)
}

/// 8-bit shift or rotate (`op = 0..=7`: `RLC, RRC, RL, RR, SLA, SRA, SLL, SRL`).
///
/// Updates `S`, `Z`, `H = 0`, `V = even parity`, `N = 0`, `C`.
/// Per the Toshiba TLCS-90 User's Manual, both `SLA` and `SLL` shift `0` into bit 0.
#[inline]
pub(crate) const fn shift_rot(op: u8, val: u8, old_f: u8) -> (u8, u8) {
    let old_c = (old_f & flag::C) != 0;
    let (res, new_c) = match op & 7 {
        0 => (val.rotate_left(1), (val & 0x80) != 0),  // RLC
        1 => (val.rotate_right(1), (val & 0x01) != 0), // RRC
        2 => ((val << 1) | (old_c as u8), (val & 0x80) != 0), // RL
        3 => ((val >> 1) | ((old_c as u8) << 7), (val & 0x01) != 0), // RR
        4 | 6 => (val << 1, (val & 0x80) != 0),        // SLA / SLL
        5 => ((val >> 1) | (val & 0x80), (val & 0x01) != 0), // SRA
        _ => (val >> 1, (val & 0x01) != 0),            // SRL
    };
    let mut f = old_f & PRESERVE_IX;
    if (res & 0x80) != 0 {
        f |= flag::S;
    }
    if res == 0 {
        f |= flag::Z;
    }
    if even_parity8(res) {
        f |= flag::V;
    }
    if new_c {
        f |= flag::C;
    }
    (res, f)
}

/// Computes `BIT b, val` flags: sets `Z` if bit `b` is `0`, `H = 1`, `N = 0`, preserves `I`, `X`, `C`.
#[inline]
pub(crate) const fn bit_flags(bit: u8, val: u8, old_f: u8) -> u8 {
    let mut f = (old_f & (PRESERVE_IX | flag::C)) | flag::H;
    let masked = val & (1u8 << (bit & 7));
    if masked == 0 {
        f |= flag::Z | flag::V;
    } else if (masked & 0x80) != 0 {
        f |= flag::S;
    }
    f
}
