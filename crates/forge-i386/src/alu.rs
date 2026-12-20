//! Arithmetic, its flags, and the conditions that read them.

use crate::{Core, Fault, flag};

/// The bits of an `N` byte value.
#[inline(always)]
pub(crate) const fn mask<const N: usize>() -> u32 {
    match N {
        1 => 0xff,
        2 => 0xffff,
        _ => 0xffff_ffff,
    }
}

/// How far an `N` byte value is from the top of 32 bits.
#[inline(always)]
const fn up<const N: usize>() -> u32 {
    32 - 8 * N as u32
}

/// An `N` byte value with its sign in bit 31 and above its own bits.
#[inline(always)]
pub(crate) const fn extend<const N: usize>(val: u32) -> u32 {
    ((val << up::<N>()) as i32 >> up::<N>()) as u32
}

/// The flags `EFLAGS` keeps apart from the arithmetic ones.
const SYSTEM: u32 = flag::TF | flag::IF | flag::DF | flag::IOPL | flag::NT | flag::RF | flag::VM;

impl Core {
    #[inline(always)]
    pub(crate) fn cf(&self) -> u32 {
        self.cv >> 31
    }

    #[inline(always)]
    pub(crate) fn of(&self) -> u32 {
        (self.cv >> 31) ^ ((self.cv >> 30) & 1)
    }

    #[inline(always)]
    pub(crate) fn af(&self) -> u32 {
        (self.fa >> 3) & 1
    }

    #[inline(always)]
    fn pf(&self) -> bool {
        (self.fp as u8).count_ones() & 1 == 0
    }

    #[inline(always)]
    pub(crate) fn zf(&self) -> bool {
        self.fz == 0
    }

    #[inline(always)]
    fn sf(&self) -> u32 {
        self.fs >> 31
    }

    /// Sets `CF` and `OF` (each 0 or 1).
    #[inline(always)]
    pub(crate) fn set_cf_of(&mut self, cf: u32, of: u32) {
        self.cv = (cf << 31) | ((cf ^ of) << 30);
    }

    #[inline(always)]
    pub(crate) fn set_cf(&mut self, cf: u32) {
        self.set_cf_of(cf, self.of());
    }

    #[inline(always)]
    pub(crate) fn set_zf(&mut self, zf: bool) {
        self.fz = u32::from(!zf);
    }

    /// Sets `SF`, `ZF` and `PF` from an `N` byte result.
    #[inline(always)]
    pub(crate) fn set_szp<const N: usize>(&mut self, val: u32) {
        let val = extend::<N>(val);
        self.fz = val;
        self.fs = val;
        self.fp = val;
    }

    /// `EFLAGS` as `PUSHFD` stores it.
    pub(crate) fn eflags(&self) -> u32 {
        self.sys
            | 2
            | self.cf()
            | (u32::from(self.pf()) << 2)
            | (self.af() << 4)
            | (u32::from(self.zf()) << 6)
            | (self.sf() << 7)
            | (self.of() << 11)
    }

    /// Sets every flag.
    pub(crate) fn set_eflags(&mut self, val: u32) {
        self.fz = !val & flag::ZF;
        self.fs = val << 24;
        self.fp = u32::from(val & flag::PF == 0);
        self.fa = val >> 1;
        self.set_cf_of(val & 1, (val >> 11) & 1);
        self.sys = val & SYSTEM;
        self.look();
    }

    /// The condition `n` of `Jcc`, `SETcc`.
    #[inline(always)]
    pub(crate) fn condition(&self, n: u8) -> bool {
        let yes = match (n >> 1) & 7 {
            0 => self.of() != 0,
            1 => self.cf() != 0,
            2 => self.zf(),
            3 => self.cf() != 0 || self.zf(),
            4 => self.sf() != 0,
            5 => self.pf(),
            6 => self.sf() != self.of(),
            _ => self.zf() || self.sf() != self.of(),
        };
        yes != (n & 1 != 0)
    }

    #[inline(always)]
    pub(crate) fn add<const N: usize>(&mut self, a: u32, b: u32, carry: u32) -> u32 {
        let sum = a.wrapping_add(b).wrapping_add(carry);
        let out = (a & b) | ((a | b) & !sum);
        self.cv = out << up::<N>();
        self.fa = out;
        self.set_szp::<N>(sum);
        sum & mask::<N>()
    }

    #[inline(always)]
    pub(crate) fn sub<const N: usize>(&mut self, a: u32, b: u32, borrow: u32) -> u32 {
        let diff = a.wrapping_sub(b).wrapping_sub(borrow);
        let out = (!a & b) | ((!a | b) & diff);
        self.cv = out << up::<N>();
        self.fa = out;
        self.set_szp::<N>(diff);
        diff & mask::<N>()
    }

    /// The flags of `AND`, `OR`, `XOR` and `TEST` (`AF` is undefined; here it is cleared).
    #[inline(always)]
    pub(crate) fn logic<const N: usize>(&mut self, val: u32) -> u32 {
        self.cv = 0;
        self.fa = 0;
        self.set_szp::<N>(val);
        val
    }

    /// `INC`: [`Core::add`] of 1 that keeps `CF`.
    #[inline(always)]
    pub(crate) fn inc<const N: usize>(&mut self, a: u32) -> u32 {
        let cf = self.cf();
        let r = self.add::<N>(a, 1, 0);
        self.set_cf(cf);
        r
    }

    /// `DEC`: [`Core::sub`] of 1 that keeps `CF`.
    #[inline(always)]
    pub(crate) fn dec<const N: usize>(&mut self, a: u32) -> u32 {
        let cf = self.cf();
        let r = self.sub::<N>(a, 1, 0);
        self.set_cf(cf);
        r
    }

    /// The eight operations that share an encoding: `ADD`, `OR`, `ADC`, `SBB`, `AND`, `SUB`,
    /// `XOR`, `CMP`.
    #[inline(always)]
    pub(crate) fn arith<const N: usize>(&mut self, op: u8, a: u32, b: u32) -> u32 {
        match op & 7 {
            0 => self.add::<N>(a, b, 0),
            1 => self.logic::<N>(a | b),
            2 => self.add::<N>(a, b, self.cf()),
            3 => self.sub::<N>(a, b, self.cf()),
            4 => self.logic::<N>(a & b),
            6 => self.logic::<N>(a ^ b),
            _ => self.sub::<N>(a, b, 0),
        }
    }

    /// The shifts and rotates that share an encoding: `ROL`, `ROR`, `RCL`, `RCR`, `SHL`, `SHR`,
    /// (`SHL`), `SAR`. The manual defines `OF` for a count of 1; other counts use the same
    /// formula.
    #[inline]
    pub(crate) fn shift<const N: usize>(&mut self, op: u8, a: u32, count: u32) -> u32 {
        let count = count & 31;
        if count == 0 {
            return a;
        }
        let bits = 8 * N as u32;
        let top = bits - 1;
        let bit = |v: u32, n: u32| (v >> n) & 1;
        match op & 7 {
            0 => {
                let c = count % bits;
                let wide = u64::from(a);
                let r = ((wide << c) | (wide >> (bits - c))) as u32 & mask::<N>();
                self.set_cf_of(r & 1, bit(r, top) ^ (r & 1));
                r
            }
            1 => {
                let c = count % bits;
                let wide = u64::from(a);
                let r = ((wide >> c) | (wide << (bits - c))) as u32 & mask::<N>();
                self.set_cf_of(bit(r, top), bit(r, top) ^ bit(r, top - 1));
                r
            }
            2 | 3 => {
                // A rotate through the carry turns `bits + 1` bits.
                let left = op & 1 == 0;
                let c = count % (bits + 1);
                let wide = u64::from(a) | (u64::from(self.cf()) << bits);
                let turned = if left {
                    (wide << c) | (wide >> (bits + 1 - c))
                } else {
                    (wide >> c) | (wide << (bits + 1 - c))
                };
                let r = turned as u32 & mask::<N>();
                let cf = (turned >> bits) as u32 & 1;
                let other = if left { cf } else { bit(r, top - 1) };
                self.set_cf_of(cf, bit(r, top) ^ other);
                r
            }
            5 => {
                let r = a >> count;
                self.set_cf_of(bit(a, count - 1), bit(r, top) ^ bit(r, top - 1));
                self.fa = 0;
                self.set_szp::<N>(r);
                r
            }
            7 => {
                let a = extend::<N>(a) as i32;
                let r = (a >> count) as u32 & mask::<N>();
                self.set_cf_of(bit(a as u32, count - 1), 0);
                self.fa = 0;
                self.set_szp::<N>(r);
                r
            }
            _ => {
                let wide = u64::from(a) << count;
                let r = wide as u32 & mask::<N>();
                let cf = (wide >> bits) as u32 & 1;
                self.set_cf_of(cf, bit(r, top) ^ cf);
                self.fa = 0;
                self.set_szp::<N>(r);
                r
            }
        }
    }

    /// `SHLD` (`left`) and `SHRD`: `a` shifted, filled from `b`. The manual leaves a count above
    /// the operand's size undefined; here the pair of operands turns on.
    #[inline]
    pub(crate) fn shift_double<const N: usize>(
        &mut self,
        left: bool,
        a: u32,
        b: u32,
        count: u32,
    ) -> u32 {
        let count = count & 31;
        if count == 0 {
            return a;
        }
        let bits = 8 * N as u32;
        let (wa, wb) = (u64::from(a), u64::from(b));
        let (r, cf);
        if left {
            let (pair, width) =
                if N == 2 { ((wa << 32) | (wb << 16) | wa, 48) } else { ((wa << 32) | wb, 64) };
            r = ((pair << count) >> (width - bits)) as u32 & mask::<N>();
            cf = (pair >> (width - count)) as u32 & 1;
        } else {
            let pair = if N == 2 { (wa << 32) | (wb << 16) | wa } else { (wb << 32) | wa };
            r = (pair >> count) as u32 & mask::<N>();
            cf = (pair >> (count - 1)) as u32 & 1;
        }
        self.set_cf_of(cf, ((r ^ a) >> (bits - 1)) & 1);
        self.fa = 0;
        self.set_szp::<N>(r);
        r
    }

    /// Clocks of a multiplication, whose early-out algorithm stops at the multiplier's highest
    /// bit: `max(ceiling(log2 |m|), 3) + 6`, and 9 for 0.
    #[inline(always)]
    pub(crate) fn multiply_clocks(m: u32) -> u64 {
        let log = 32 - (m.max(1) - 1).leading_zeros();
        u64::from(log.max(3)) + 6
    }

    /// `MUL`, `IMUL` of the accumulator (`op` 4 and 5), `DIV` and `IDIV` (6 and 7).
    #[inline]
    pub(crate) fn multiply_divide<const N: usize>(
        &mut self,
        op: u8,
        val: u32,
    ) -> Result<(), Fault> {
        let bits = 8 * N as u32;
        let low = self.rd_reg::<N>(0);
        // The high half is AH for bytes, DX or EDX otherwise.
        let high_reg = if N == 1 { 4 } else { 2 };
        match op & 7 {
            4 => {
                self.cycles += Self::multiply_clocks(val);
                let product = u64::from(low) * u64::from(val);
                let high = (product >> bits) as u32;
                self.wr_reg::<N>(0, product as u32);
                self.wr_reg::<N>(high_reg, high);
                let over = u32::from(high != 0);
                self.set_cf_of(over, over);
            }
            5 => {
                let signed = extend::<N>(val) as i32;
                self.cycles += Self::multiply_clocks(signed.unsigned_abs());
                let product = i64::from(extend::<N>(low) as i32) * i64::from(signed);
                self.wr_reg::<N>(0, product as u32);
                self.wr_reg::<N>(high_reg, (product >> bits) as u32);
                let over = u32::from(i64::from(extend::<N>(product as u32) as i32) != product);
                self.set_cf_of(over, over);
            }
            6 => {
                if val == 0 {
                    return Err(Fault::DE);
                }
                let wide = (u64::from(self.rd_reg::<N>(high_reg)) << bits) | u64::from(low);
                let quotient = wide / u64::from(val);
                if quotient > u64::from(mask::<N>()) {
                    return Err(Fault::DE);
                }
                self.wr_reg::<N>(0, quotient as u32);
                self.wr_reg::<N>(high_reg, (wide % u64::from(val)) as u32);
            }
            _ => {
                let by = i64::from(extend::<N>(val) as i32);
                if by == 0 {
                    return Err(Fault::DE);
                }
                let wide = (u64::from(self.rd_reg::<N>(high_reg)) << bits) | u64::from(low);
                let wide = (wide << (64 - 2 * bits)) as i64 >> (64 - 2 * bits);
                let Some(quotient) = wide.checked_div(by) else { return Err(Fault::DE) };
                if i64::from(extend::<N>(quotient as u32) as i32) != quotient {
                    return Err(Fault::DE);
                }
                self.wr_reg::<N>(0, quotient as u32);
                self.wr_reg::<N>(high_reg, wide.wrapping_rem(by) as u32);
            }
        }
        Ok(())
    }

    /// The two and three operand `IMUL`: the product cut to the operand's size.
    #[inline(always)]
    pub(crate) fn multiply_signed<const N: usize>(&mut self, a: u32, m: u32) -> u32 {
        let m = extend::<N>(m) as i32;
        self.cycles += Self::multiply_clocks(m.unsigned_abs());
        let product = i64::from(extend::<N>(a) as i32) * i64::from(m);
        let over = u32::from(i64::from(extend::<N>(product as u32) as i32) != product);
        self.set_cf_of(over, over);
        product as u32 & mask::<N>()
    }

    /// `DAA` (`op` 0), `DAS` (1), `AAA` (2) and `AAS` (3).
    pub(crate) fn decimal_adjust(&mut self, op: u8) {
        let al = self.r[0] & 0xff;
        let low = al & 15 > 9 || self.af() != 0;
        let by = |n: u32| if op & 1 == 0 { n } else { n.wrapping_neg() };
        if op < 2 {
            let high = al > 0x99 || self.cf() != 0;
            let mut r = al;
            let mut carry = high;
            if low {
                r = r.wrapping_add(by(6));
                carry |= r > 0xff;
            }
            if high {
                r = r.wrapping_add(by(0x60));
            }
            self.wr_reg::<1>(0, r);
            self.set_szp::<1>(r);
            self.set_cf_of(u32::from(carry), 0);
        } else {
            let mut ax = self.r[0];
            if low {
                // The adjustment carries from AL into AH, as a 386 and its successors do it.
                ax = ax.wrapping_add(by(0x106));
            }
            self.wr_reg::<2>(0, ax & 0xff0f);
            self.set_cf(u32::from(low));
        }
        self.fa = u32::from(low) << 3;
    }
}
