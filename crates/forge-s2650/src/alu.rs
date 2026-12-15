//! Pure ALU, rotate, compare, BCD adjust, and condition-code helpers for the Signetics 2650.
//!
//! All flag formulas follow the *Signetics 2650 Microprocessor Manual* ("Program Status Word" and
//! "Instruction Descriptions").

use std::cmp::Ordering;

use crate::psl;

/// Computes the 2-bit Condition Code (`CC`, bits 7..6 of `PSL`) from an 8-bit signed result:
/// - `0x00` (`00`): zero
/// - `0x40` (`01`): positive (`1..=127`)
/// - `0x80` (`10`): negative (`-128..=-1`, i.e., bit 7 set)
#[inline(always)]
pub const fn cc_from_value(value: u8) -> u8 {
    if value == 0 {
        psl::CC_EQ
    } else if (value & 0x80) == 0 {
        psl::CC_GT
    } else {
        psl::CC_LT
    }
}

/// Replaces the 2-bit `CC` field in `psl` with `cc` (already shifted to bits 7..6).
#[inline(always)]
pub const fn with_cc(psl_val: u8, cc: u8) -> u8 {
    (psl_val & !psl::CC_MASK) | (cc & psl::CC_MASK)
}

/// Computes `CC` for a `TMI`, `TPSU`, or `TPSL` mask test:
/// `00` (`CC_EQ`) if every bit set in `mask` is also set in `value`, otherwise `10` (`CC_LT`).
#[inline(always)]
pub const fn cc_from_test(value: u8, mask: u8) -> u8 {
    if (value & mask) == mask { psl::CC_EQ } else { psl::CC_LT }
}

/// Computes `CC` for `COMZ`/`COMI`/`COMR`/`COMA` according to `PSL.COM`:
/// - `COM == 0`: signed (arithmetic) two's-complement comparison
/// - `COM == 1`: unsigned (logical) comparison
#[inline(always)]
pub fn compare_cc(lhs: u8, rhs: u8, psl_val: u8) -> u8 {
    let ord = if (psl_val & psl::COM) != 0 { lhs.cmp(&rhs) } else { (lhs as i8).cmp(&(rhs as i8)) };
    let cc = match ord {
        Ordering::Equal => psl::CC_EQ,
        Ordering::Greater => psl::CC_GT,
        Ordering::Less => psl::CC_LT,
    };
    with_cc(psl_val, cc)
}

/// Core 8-bit binary addition `a + b + carry_in` (`carry_in` is 0 or 1), returning `(result, psl)`.
///
/// Updates `CC`, `C` (carry out of bit 7), `IDC` (carry out of bit 3), and `OVF` (signed
/// two's-complement overflow). Preserves `RS`, `WC`, and `COM`.
#[inline(always)]
fn add_raw(a: u8, b: u8, carry_in: u8, psl_val: u8) -> (u8, u8) {
    let sum = u16::from(a) + u16::from(b) + u16::from(carry_in);
    let res = sum as u8;
    let carry = u8::from(sum > 0xFF);
    let idc = if ((a & 0x0F) + (b & 0x0F) + carry_in) > 0x0F { psl::IDC } else { 0 };
    let ovf = if (!(a ^ b) & (a ^ res) & 0x80) != 0 { psl::OVF } else { 0 };
    let kept = psl_val & (psl::RS | psl::WC | psl::COM);
    (res, kept | cc_from_value(res) | idc | ovf | carry)
}

/// Signetics 2650 `ADD` (`ADDZ`, `ADDI`, `ADDR`, `ADDA`):
/// adds `b` (and `C` if `PSL.WC == 1`) to `a`, updating `CC`, `C`, `IDC`, and `OVF`.
#[inline(always)]
pub fn add(a: u8, b: u8, psl_val: u8) -> (u8, u8) {
    let carry_in = if (psl_val & psl::WC) != 0 { psl_val & psl::C } else { 0 };
    add_raw(a, b, carry_in, psl_val)
}

/// Signetics 2650 `SUB` (`SUBZ`, `SUBI`, `SUBR`, `SUBA`):
/// performs two's-complement subtraction `a + !b + carry_in`, where `carry_in` is `1` when
/// `PSL.WC == 0` and `PSL.C` when `PSL.WC == 1`.
///
/// On the 2650, `C` and `IDC` use inverted-borrow semantics (`1` = no borrow, `0` = borrow),
/// matching `add_raw(a, !b, carry_in)`.
#[inline(always)]
pub fn sub(a: u8, b: u8, psl_val: u8) -> (u8, u8) {
    let carry_in = if (psl_val & psl::WC) != 0 { psl_val & psl::C } else { 1 };
    add_raw(a, !b, carry_in, psl_val)
}

/// Signetics 2650 `RRL` (Rotate Register Left).
///
/// - When `PSL.WC == 0`: 8-bit circular rotate left; `C`, `IDC`, and `OVF` are unchanged.
/// - When `PSL.WC == 1`: 9-bit rotate left through `C` (`bit 7 -> C`, `old C -> bit 0`),
///   `IDC` receives bit 5 of the rotated result, and `OVF` is set if bit 7 changed polarity.
///
/// Always updates `CC` from the rotated value.
#[inline(always)]
pub fn rrl(old: u8, psl_val: u8) -> (u8, u8) {
    if (psl_val & psl::WC) != 0 {
        let old_c = psl_val & psl::C;
        let new_c = (old >> 7) & 1;
        let res = (old << 1) | old_c;
        let idc = if (res & 0x20) != 0 { psl::IDC } else { 0 };
        let ovf = if ((old ^ res) & 0x80) != 0 { psl::OVF } else { 0 };
        let kept = psl_val & (psl::RS | psl::WC | psl::COM);
        (res, kept | cc_from_value(res) | idc | ovf | new_c)
    } else {
        let res = old.rotate_left(1);
        (res, with_cc(psl_val, cc_from_value(res)))
    }
}

/// Signetics 2650 `RRR` (Rotate Register Right).
///
/// - When `PSL.WC == 0`: 8-bit circular rotate right; `C`, `IDC`, and `OVF` are unchanged.
/// - When `PSL.WC == 1`: 9-bit rotate right through `C` (`bit 0 -> C`, `old C -> bit 7`),
///   `IDC` receives bit 5 of the rotated result (old bit 6), and `OVF` is set if bit 7 changed
///   polarity.
///
/// Always updates `CC` from the rotated value.
#[inline(always)]
pub fn rrr(old: u8, psl_val: u8) -> (u8, u8) {
    if (psl_val & psl::WC) != 0 {
        let old_c = psl_val & psl::C;
        let new_c = old & 1;
        let res = (old >> 1) | (old_c << 7);
        let idc = if (res & 0x20) != 0 { psl::IDC } else { 0 };
        let ovf = if ((old ^ res) & 0x80) != 0 { psl::OVF } else { 0 };
        let kept = psl_val & (psl::RS | psl::WC | psl::COM);
        (res, kept | cc_from_value(res) | idc | ovf | new_c)
    } else {
        let res = old.rotate_right(1);
        (res, with_cc(psl_val, cc_from_value(res)))
    }
}

/// Signetics 2650 `DAR` (Decimal Adjust Register).
///
/// Independently adds `0xA` (modulo 16, with no carry between nibbles) to:
/// - the high nibble if `PSL.C == 0`
/// - the low nibble if `PSL.IDC == 0`
///
/// Leaves `C`, `IDC`, `OVF`, `RS`, `WC`, and `COM` unchanged, and updates `CC` from the resulting
/// byte.
#[inline(always)]
pub fn dar(value: u8, psl_val: u8) -> (u8, u8) {
    let mut hi = value >> 4;
    let mut lo = value & 0x0F;
    if (psl_val & psl::C) == 0 {
        hi = hi.wrapping_add(0x0A) & 0x0F;
    }
    if (psl_val & psl::IDC) == 0 {
        lo = lo.wrapping_add(0x0A) & 0x0F;
    }
    let res = (hi << 4) | lo;
    (res, with_cc(psl_val, cc_from_value(res)))
}
