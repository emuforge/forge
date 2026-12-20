//! Arithmetic, logic and shifts with the manual's flags.

use crate::{C, Cpu, DA, H, PV, S, Z};

/// Set or clear.
#[inline(always)]
const fn when(on: bool, flag: u16) -> u16 {
    if on { flag } else { 0 }
}

/// The flags of a byte's parity (set when even).
#[inline(always)]
const fn parity(v: u8) -> u16 {
    when(v.count_ones() & 1 == 0, PV)
}

/// Zero and sign of a word.
#[inline(always)]
pub(crate) const fn zs16(v: u16) -> u16 {
    when(v == 0, Z) | when(v & 0x8000 != 0, S)
}

/// Zero and sign of a byte.
#[inline(always)]
pub(crate) const fn zs8(v: u8) -> u16 {
    when(v == 0, Z) | when(v & 0x80 != 0, S)
}

/// Zero and sign of a long word.
#[inline(always)]
pub(crate) const fn zs32(v: u32) -> u16 {
    when(v == 0, Z) | when(v & 0x8000_0000 != 0, S)
}

impl Cpu {
    /// Replaces the flags in `mask`.
    #[inline(always)]
    pub(crate) fn flags(&mut self, mask: u16, value: u16) {
        self.fcw = self.fcw & !mask | value;
    }

    #[inline(always)]
    pub(crate) fn add8(&mut self, a: u8, b: u8, carry: bool) -> u8 {
        let sum = u16::from(a) + u16::from(b) + u16::from(carry);
        let r = sum as u8;
        let half = (a ^ b ^ r) & 0x10 != 0;
        let over = (a ^ r) & (b ^ r) & 0x80 != 0;
        self.flags(
            C | Z | S | PV | DA | H,
            when(sum > 0xFF, C) | zs8(r) | when(over, PV) | when(half, H),
        );
        r
    }

    #[inline(always)]
    pub(crate) fn add16(&mut self, a: u16, b: u16, carry: bool) -> u16 {
        let sum = u32::from(a) + u32::from(b) + u32::from(carry);
        let r = sum as u16;
        let over = (a ^ r) & (b ^ r) & 0x8000 != 0;
        self.flags(C | Z | S | PV, when(sum > 0xFFFF, C) | zs16(r) | when(over, PV));
        r
    }

    #[inline(always)]
    pub(crate) fn add32(&mut self, a: u32, b: u32) -> u32 {
        let (r, carry) = a.overflowing_add(b);
        let over = (a ^ r) & (b ^ r) & 0x8000_0000 != 0;
        self.flags(C | Z | S | PV, when(carry, C) | zs32(r) | when(over, PV));
        r
    }

    #[inline(always)]
    pub(crate) fn sub8(&mut self, a: u8, b: u8, borrow: bool) -> u8 {
        let full = u16::from(a).wrapping_sub(u16::from(b)).wrapping_sub(u16::from(borrow));
        let r = full as u8;
        let half = (a ^ b ^ r) & 0x10 != 0;
        let over = (a ^ b) & (a ^ r) & 0x80 != 0;
        self.flags(
            C | Z | S | PV | DA | H,
            when(full > 0xFF, C) | zs8(r) | when(over, PV) | DA | when(half, H),
        );
        r
    }

    #[inline(always)]
    pub(crate) fn sub16(&mut self, a: u16, b: u16, borrow: bool) -> u16 {
        let full = u32::from(a).wrapping_sub(u32::from(b)).wrapping_sub(u32::from(borrow));
        let r = full as u16;
        let over = (a ^ b) & (a ^ r) & 0x8000 != 0;
        self.flags(C | Z | S | PV, when(full > 0xFFFF, C) | zs16(r) | when(over, PV));
        r
    }

    #[inline(always)]
    pub(crate) fn sub32(&mut self, a: u32, b: u32) -> u32 {
        let (r, borrow) = a.overflowing_sub(b);
        let over = (a ^ b) & (a ^ r) & 0x8000_0000 != 0;
        self.flags(C | Z | S | PV, when(borrow, C) | zs32(r) | when(over, PV));
        r
    }

    /// Compares bytes: a subtraction that leaves DA and H alone.
    #[inline(always)]
    pub(crate) fn cmp8(&mut self, a: u8, b: u8) {
        let r = a.wrapping_sub(b);
        let over = (a ^ b) & (a ^ r) & 0x80 != 0;
        self.flags(C | Z | S | PV, when(a < b, C) | zs8(r) | when(over, PV));
    }

    /// Zero, sign and parity of a byte result.
    #[inline(always)]
    pub(crate) fn logic8(&mut self, r: u8) -> u8 {
        self.flags(Z | S | PV, zs8(r) | parity(r));
        r
    }

    /// Zero and sign of a word result.
    #[inline(always)]
    pub(crate) fn logic16(&mut self, r: u16) -> u16 {
        self.flags(Z | S, zs16(r));
        r
    }

    pub(crate) fn inc8(&mut self, a: u8, n: u8) -> u8 {
        let r = a.wrapping_add(n);
        self.flags(Z | S | PV, zs8(r) | when((a ^ r) & !(a ^ n) & 0x80 != 0, PV));
        r
    }

    pub(crate) fn inc16(&mut self, a: u16, n: u16) -> u16 {
        let r = a.wrapping_add(n);
        self.flags(Z | S | PV, zs16(r) | when((a ^ r) & !(a ^ n) & 0x8000 != 0, PV));
        r
    }

    pub(crate) fn dec8(&mut self, a: u8, n: u8) -> u8 {
        let r = a.wrapping_sub(n);
        self.flags(Z | S | PV, zs8(r) | when((a ^ r) & (a ^ n) & 0x80 != 0, PV));
        r
    }

    pub(crate) fn dec16(&mut self, a: u16, n: u16) -> u16 {
        let r = a.wrapping_sub(n);
        self.flags(Z | S | PV, zs16(r) | when((a ^ r) & (a ^ n) & 0x8000 != 0, PV));
        r
    }

    pub(crate) fn neg8(&mut self, a: u8) -> u8 {
        let r = a.wrapping_neg();
        self.flags(C | Z | S | PV, when(r != 0, C) | zs8(r) | when(r == 0x80, PV));
        r
    }

    pub(crate) fn neg16(&mut self, a: u16) -> u16 {
        let r = a.wrapping_neg();
        self.flags(C | Z | S | PV, when(r != 0, C) | zs16(r) | when(r == 0x8000, PV));
        r
    }

    /// `DAB`: makes the last byte sum or difference decimal (the manual's table).
    pub(crate) fn dab(&mut self, a: u8) -> u8 {
        let (carry, half) = (self.fcw & C != 0, self.fcw & H != 0);
        let low = half || a & 0x0F > 9;
        let (r, carry) = if self.fcw & DA == 0 {
            let high = carry || a > 0x99;
            (a.wrapping_add(when(low, 6) as u8).wrapping_add(when(high, 0x60) as u8), high)
        } else {
            let fix = when(half, 6) as u8 + when(carry, 0x60) as u8;
            (a.wrapping_sub(fix), carry)
        };
        self.flags(C | Z | S, when(carry, C) | zs8(r));
        r
    }

    /// `RL`, `RLC`, `RR` and `RRC` of a word, `twice` or once. `kind` is the instruction's bits 3-2.
    pub(crate) fn rotate16(&mut self, mut v: u16, kind: u16, twice: bool) -> u16 {
        let mut over = false;
        for _ in 0..=u8::from(twice) {
            let carry = u16::from(self.fcw & C != 0);
            let (r, out) = match kind {
                0 => (v.rotate_left(1), v >> 15),
                1 => (v.rotate_right(1), v & 1),
                2 => (v << 1 | carry, v >> 15),
                _ => (v >> 1 | carry << 15, v & 1),
            };
            over |= (r ^ v) & 0x8000 != 0;
            self.flags(C, when(out != 0, C));
            v = r;
        }
        self.flags(Z | S | PV, zs16(v) | when(over, PV));
        v
    }

    /// As [`Cpu::rotate16`], for a byte.
    pub(crate) fn rotate8(&mut self, mut v: u8, kind: u16, twice: bool) -> u8 {
        let mut over = false;
        for _ in 0..=u8::from(twice) {
            let carry = u8::from(self.fcw & C != 0);
            let (r, out) = match kind {
                0 => (v.rotate_left(1), v >> 7),
                1 => (v.rotate_right(1), v & 1),
                2 => (v << 1 | carry, v >> 7),
                _ => (v >> 1 | carry << 7, v & 1),
            };
            over |= (r ^ v) & 0x80 != 0;
            self.flags(C, when(out != 0, C));
            v = r;
        }
        self.flags(Z | S | PV, zs8(v) | when(over, PV));
        v
    }

    /// Shifts the top `bits` of a long word (the operand, aligned to bit 31) by `count`, left when
    /// positive. The overflow flag of an arithmetic left shift says that the sign changed on the
    /// way; a logical shift leaves it (the manual calls it undefined).
    pub(crate) fn shift(&mut self, v: u32, bits: u32, count: i16, arithmetic: bool) -> u32 {
        let mask = u32::MAX << (32 - bits);
        let n = u32::from(count.unsigned_abs());
        let (r, carry, over);
        if count == 0 {
            (r, carry, over) = (v, false, false);
        } else if count > 0 {
            r = if n > 31 { 0 } else { v << n };
            carry = n <= bits && v >> (32 - n.min(32)) & 1 != 0;
            over = if arithmetic {
                // The bits that pass through the sign, with the one that stays there.
                let seen = if n >= bits { v } else { v >> (31 - n) };
                let all = if n >= bits { mask } else { u32::MAX >> (31 - n) };
                !(seen & all == 0 || (seen & all == all && n < bits))
            } else {
                false
            };
        } else {
            let low = 32 - bits;
            let out = if arithmetic {
                ((v as i32) >> (low + n - 1).min(31)) & 1 != 0
            } else {
                low + n - 1 < 32 && v >> (low + n - 1) & 1 != 0
            };
            carry = out;
            let moved = if arithmetic {
                ((v as i32) >> n.min(31)) as u32
            } else {
                v.checked_shr(n).unwrap_or(0)
            };
            r = moved & mask;
            over = false;
        }
        let changed = if arithmetic { C | Z | S | PV } else { C | Z | S };
        self.flags(changed, when(carry, C) | zs32(r) | when(over, PV));
        r
    }

    /// `MULT`: 16 by 16 bits, signed. Carry says that the product needs more than 16 bits.
    pub(crate) fn mult(&mut self, a: u16, b: u16) -> u32 {
        let r = i32::from(a as i16) * i32::from(b as i16);
        let wide = i32::from(r as i16) != r;
        self.flags(C | Z | S | PV, when(wide, C) | zs32(r as u32));
        r as u32
    }

    /// `MULTL`: 32 by 32 bits, signed.
    pub(crate) fn multl(&mut self, a: u32, b: u32) -> u64 {
        let r = i64::from(a as i32) * i64::from(b as i32);
        let wide = i64::from(r as i32) != r;
        self.flags(C | Z | S | PV, when(wide, C) | when(r == 0, Z) | when(r < 0, S));
        r as u64
    }

    /// `DIV` and `DIVL` of `a` by `b` into `bits`: quotient and remainder, or `None` when the
    /// registers stay. The cases are the manual's.
    pub(crate) fn divide(&mut self, a: i64, b: i64, bits: u32) -> Option<(i64, i64)> {
        if b == 0 {
            self.flags(C | Z | S | PV, Z | PV);
            return None;
        }
        let (q, r) = (a.wrapping_div(b), a.wrapping_rem(b));
        let limit = 1i64 << (bits - 1);
        let sign = when(q < 0, S);
        if (-limit..limit).contains(&q) {
            self.flags(C | Z | S | PV, when(q == 0, Z) | sign);
        } else if (-limit * 2..limit * 2).contains(&q) {
            // One more bit: the sign flag has the quotient's, and the register the rest.
            self.flags(C | Z | S | PV, when(q == 0, Z) | sign | PV | C);
        } else {
            self.flags(C | Z | S | PV, sign | PV);
            return None;
        }
        Some((q, r))
    }
}
