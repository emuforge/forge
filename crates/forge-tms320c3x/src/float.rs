//! The chip's floating-point numbers: an exponent of eight bits and a mantissa in two's
//! complement, whose bit above the sign is not stored because it is the sign's opposite.

/// An extended-precision number: exponent and a mantissa of 32 bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Float {
    /// The exponent; -128 is the number 0.
    pub exp: i32,
    /// The sign, then 31 bits of the fraction.
    pub man: u32,
}

/// What an operation says about its result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    /// It was too large.
    pub over: bool,
    /// It was too small, and is 0 now.
    pub under: bool,
}

impl Float {
    /// 0.
    pub const ZERO: Self = Self { exp: -128, man: 0 };

    /// The number in a 32-bit word of memory.
    #[inline(always)]
    #[must_use]
    pub const fn from_word(v: u32) -> Self {
        Self { exp: v as i32 >> 24, man: v << 8 }
    }

    /// As a 32-bit word: the mantissa's lowest eight bits are dropped.
    #[inline(always)]
    #[must_use]
    pub const fn word(self) -> u32 {
        (self.exp as u32) << 24 | self.man >> 8
    }

    /// An instruction's immediate number: four bits of exponent and twelve of mantissa.
    #[inline(always)]
    #[must_use]
    pub const fn from_short(v: u16) -> Self {
        let exp = (v as i16 >> 12) as i32;
        if exp == -8 { Self::ZERO } else { Self { exp, man: (v as u32) << 20 } }
    }

    /// Whether it is 0.
    #[inline(always)]
    #[must_use]
    pub const fn is_zero(self) -> bool {
        self.exp == -128
    }

    /// Whether it is below 0.
    #[inline(always)]
    #[must_use]
    pub const fn negative(self) -> bool {
        self.man >> 31 != 0
    }

    /// The mantissa with its hidden bit: 1 is 2^31.
    #[inline(always)]
    const fn whole(self) -> i64 {
        if self.is_zero() {
            return 0;
        }
        let m = self.man as i32 as i64;
        if m < 0 { m - (1 << 31) } else { m + (1 << 31) }
    }

    /// `v` times 2 to the power of `exp - unit`.
    #[inline(always)]
    #[must_use]
    pub const fn normal(v: i64, exp: i32, unit: i32) -> (Self, Range) {
        let top = 63 - (v ^ (v >> 63)).leading_zeros() as i32;
        if v == 0 {
            return (Self::ZERO, Range { over: false, under: false });
        }
        let m = if top >= 31 { v >> (top - 31) } else { v << (31 - top) };
        let exp = exp + top - unit;
        let man = m as u32 ^ 0x8000_0000;
        if exp > 127 {
            let man = if v < 0 { 0x8000_0000 } else { 0x7FFF_FFFF };
            return (Self { exp: 127, man }, Range { over: true, under: false });
        }
        if exp < -127 {
            return (Self::ZERO, Range { over: false, under: true });
        }
        (Self { exp, man }, Range { over: false, under: false })
    }

    /// An integer.
    #[inline(always)]
    #[must_use]
    pub const fn from_int(v: i32) -> Self {
        Self::normal(v as i64, 0, 0).0
    }

    /// The largest integer that is not above it, and whether there is none of 32 bits.
    #[inline(always)]
    #[must_use]
    pub const fn to_int(self) -> (i32, bool) {
        if self.exp > 30 {
            return (if self.negative() { i32::MIN } else { i32::MAX }, true);
        }
        let shift = 31 - self.exp;
        ((self.whole() >> if shift > 63 { 63 } else { shift }) as i32, false)
    }

    /// The sum of `self` and `o`, or their difference.
    #[inline(always)]
    #[must_use]
    pub const fn add(self, o: Self, minus: bool) -> (Self, Range) {
        let (mut a, mut b) = (self.whole(), o.whole());
        if minus {
            b = -b;
        }
        let apart = self.exp - o.exp;
        let exp = if apart >= 0 {
            b = if apart > 32 { 0 } else { b >> apart };
            self.exp
        } else {
            a = if apart < -32 { 0 } else { a >> -apart };
            o.exp
        };
        Self::normal(a + b, exp, 31)
    }

    /// The product, of 24 bits of each mantissa.
    #[inline(always)]
    #[must_use]
    pub const fn mul(self, o: Self) -> (Self, Range) {
        let (a, b) = (self.whole() >> 8, o.whole() >> 8);
        Self::normal(a * b, self.exp + o.exp, 46)
    }

    /// The number with the opposite sign.
    #[inline(always)]
    #[must_use]
    pub const fn neg(self) -> (Self, Range) {
        Self::normal(-self.whole(), self.exp, 31)
    }

    /// Rounded to the 24 bits of a word's mantissa.
    #[must_use]
    pub const fn round(self) -> (Self, Range) {
        if self.is_zero() {
            return (self, Range { over: false, under: false });
        }
        let (v, range) = Self::normal(self.whole() + 0x80, self.exp, 31);
        (Self { exp: v.exp, man: v.man & !0xFF }, range)
    }

    /// A mantissa without a hidden bit, made normal.
    #[must_use]
    pub const fn normalize(self) -> (Self, Range) {
        Self::normal(self.man as i32 as i64, self.exp, 31)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(v: f64) -> Float {
        let exp = if v == 0.0 { return Float::ZERO } else { v.abs().log2().floor() as i32 };
        Float::normal((v * f64::from(31 - exp).exp2()) as i64, exp, 31).0
    }

    #[test]
    fn one_and_minus_one_have_the_manuals_patterns() {
        assert_eq!(f(1.0).word(), 0x0000_0000);
        assert_eq!(f(-1.0).word(), 0xFF80_0000);
        assert_eq!(f(-2.0).word(), 0x0080_0000);
        assert_eq!(f(1.5).word(), 0x0040_0000);
        assert_eq!(Float::ZERO.word(), 0x8000_0000);
    }

    #[test]
    fn sums_and_products_are_exact_where_they_fit() {
        for (a, b) in [(1.5, 2.25), (-3.0, 0.125), (100.0, -100.0), (-1.0, -1.0), (0.0, 7.0)] {
            assert_eq!(f(a).add(f(b), false).0, f(a + b), "{a}+{b}");
            assert_eq!(f(a).add(f(b), true).0, f(a - b), "{a}-{b}");
            assert_eq!(f(a).mul(f(b)).0, f(a * b), "{a}*{b}");
        }
    }

    #[test]
    fn integers_round_down() {
        assert_eq!(f(2.75).to_int(), (2, false));
        assert_eq!(f(-2.25).to_int(), (-3, false));
        assert_eq!(f(-0.001).to_int(), (-1, false));
        assert_eq!(Float::from_int(i32::MIN).to_int(), (i32::MIN, false));
        assert_eq!(f(3e9).to_int(), (i32::MAX, true));
    }

    #[test]
    fn a_result_out_of_range_stops_at_the_limit() {
        let big = Float { exp: 127, man: 0x7FFF_FFFF };
        assert_eq!(big.add(big, false), (big, Range { over: true, under: false }));
        let small = Float { exp: -127, man: 0 };
        assert_eq!(small.mul(small), (Float::ZERO, Range { over: false, under: true }));
    }
}
