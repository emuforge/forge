//! The instructions.

use crate::float::{Float, Range};
use crate::reg::{AR0, DP, RC, RE, RS, ST};
use crate::{ADDRESS, Bus, Tms320c31, st};

/// The flags that most results set or clear.
const RESULT: u32 = st::V | st::Z | st::N | st::UF;

impl Tms320c31 {
    #[inline(always)]
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, op: u32) {
        match op >> 29 {
            0 => self.general(bus, op),
            1 => self.three(bus, op),
            // LDFcond, LDIcond
            2 => {
                let dst = (op >> 16 & 31) as usize;
                if op >> 28 & 1 == 0 {
                    let v = self.float_operand(bus, op);
                    if self.holds(op >> 23 & 31) {
                        self.set_float(dst, v);
                    }
                } else {
                    let v = self.int_operand(bus, op);
                    if self.holds(op >> 23 & 31) {
                        self.r[dst] = v;
                    }
                }
            }
            3 => self.branch(bus, op),
            4 | 5 => self.multiply_and_add(bus, op),
            _ => self.beside_a_store(bus, op),
        }
    }

    /// Whether condition `c` holds.
    #[inline(always)]
    fn holds(&self, c: u32) -> bool {
        let f = self.r[ST];
        let is = |bits: u32| f & bits != 0;
        match c {
            0x00 => true,
            0x01 => is(st::C),
            0x02 => is(st::C | st::Z),
            0x03 => !is(st::C | st::Z),
            0x04 => !is(st::C),
            0x05 => is(st::Z),
            0x06 => !is(st::Z),
            0x07 => is(st::N),
            0x08 => is(st::N | st::Z),
            0x09 => !is(st::N | st::Z),
            0x0A => !is(st::N),
            0x0C => !is(st::V),
            0x0D => is(st::V),
            0x0E => !is(st::UF),
            0x0F => is(st::UF),
            0x10 => !is(st::LV),
            0x11 => is(st::LV),
            0x12 => !is(st::LUF),
            0x13 => is(st::LUF),
            0x14 => is(st::Z | st::UF),
            _ => false,
        }
    }

    #[inline(always)]
    fn set_float(&mut self, n: usize, v: Float) {
        self.r[n & 7] = v.man;
        self.exp[n & 7] = v.exp;
    }

    /// The address of a general operand in memory.
    #[inline(always)]
    fn address(&mut self, op: u32) -> u32 {
        if op >> 21 & 3 == 1 {
            (self.r[DP] & 0xFF) << 16 | op & 0xFFFF
        } else {
            self.indirect(op >> 8 & 0xFF, op & 0xFF)
        }
    }

    /// A general operand whose immediate form has a sign.
    #[inline(always)]
    fn int_operand(&mut self, bus: &mut impl Bus, op: u32) -> u32 {
        match op >> 21 & 3 {
            0 => self.r[(op & 31) as usize],
            3 => op as u16 as i16 as u32,
            _ => {
                let a = self.address(op);
                self.load(bus, a)
            }
        }
    }

    /// A general operand whose immediate form has none.
    #[inline(always)]
    fn bits_operand(&mut self, bus: &mut impl Bus, op: u32) -> u32 {
        if op >> 21 & 3 == 3 { op & 0xFFFF } else { self.int_operand(bus, op) }
    }

    #[inline(always)]
    fn float_operand(&mut self, bus: &mut impl Bus, op: u32) -> Float {
        match op >> 21 & 3 {
            0 => self.float((op & 7) as usize),
            3 => Float::from_short(op as u16),
            _ => {
                let a = self.address(op);
                Float::from_word(self.load(bus, a))
            }
        }
    }

    #[inline(always)]
    fn flags(&mut self, clear: u32, set: u32) {
        self.r[ST] = self.r[ST] & !clear | set;
    }

    /// An integer result: only the first eight registers change the flags.
    #[inline(always)]
    fn put(&mut self, dst: usize, v: u32) {
        self.r[dst] = v;
        if dst < 8 {
            self.flags(RESULT, zn(v));
        }
    }

    /// The same for a result with a carry.
    #[inline(always)]
    fn put_carry(&mut self, dst: usize, v: u32, carry: bool) {
        self.r[dst] = v;
        if dst < 8 {
            self.flags(RESULT | st::C, zn(v) | u32::from(carry));
        }
    }

    /// The same for a sum, which may overflow.
    #[inline(always)]
    fn put_sum(&mut self, dst: usize, (v, carry, over): (u32, bool, bool)) {
        let mut v = v;
        if over && self.r[ST] & st::OVM != 0 {
            v = if v >> 31 != 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
        }
        self.r[dst] = v;
        if dst < 8 {
            let over = if over { st::V | st::LV } else { 0 };
            self.flags(RESULT | st::C, zn(v) | over | u32::from(carry));
        }
    }

    #[inline(always)]
    fn put_float(&mut self, dst: usize, (v, range): (Float, Range)) {
        self.set_float(dst, v);
        self.float_flags(v, range);
    }

    #[inline(always)]
    fn float_flags(&mut self, v: Float, range: Range) {
        let mut set = 0;
        if v.is_zero() {
            set |= st::Z;
        } else if v.negative() {
            set |= st::N;
        }
        if range.over {
            set |= st::V | st::LV;
        }
        if range.under {
            set |= st::UF | st::LUF;
        }
        self.flags(RESULT, set);
    }

    #[inline(always)]
    fn carry(&self) -> u32 {
        self.r[ST] & st::C
    }

    #[inline(always)]
    fn compare(&mut self, a: u32, b: u32) {
        let (v, borrow, over) = sub(a, b, 0);
        let over = if over { st::V | st::LV } else { 0 };
        self.flags(RESULT | st::C, zn(v) | over | u32::from(borrow));
    }

    #[inline(always)]
    fn put_product(&mut self, dst: usize, a: u32, b: u32) {
        let short = |v: u32| i64::from((v << 8) as i32 >> 8);
        let v = short(a) * short(b);
        let over = i64::from(v as i32) != v;
        let mut low = v as u32;
        if over && self.r[ST] & st::OVM != 0 {
            low = if v < 0 { 0x8000_0000 } else { 0x7FFF_FFFF };
        }
        self.r[dst] = low;
        if dst < 8 {
            self.flags(RESULT, zn(low) | if over { st::V | st::LV } else { 0 });
        }
    }

    /// `v` shifted by `by`, whose seven low bits have a sign: to the left when it is positive.
    #[inline(always)]
    fn shift(&mut self, dst: usize, v: u32, by: u32, signed: bool) {
        let by = (by << 25) as i32 >> 25;
        let (v, carry) = if by > 0 {
            let wide = u64::from(v) << by.min(63);
            (wide as u32, by <= 32 && wide >> 32 & 1 != 0)
        } else if by < 0 {
            let by = -by;
            if signed {
                let wide = i64::from(v as i32);
                ((wide >> by.min(63)) as u32, wide >> (by - 1).min(63) & 1 != 0)
            } else {
                let wide = u64::from(v);
                ((wide >> by.min(63)) as u32, wide >> (by - 1).min(63) & 1 != 0)
            }
        } else {
            (v, false)
        };
        self.put_carry(dst, v, carry);
    }

    #[inline(always)]
    fn general(&mut self, bus: &mut impl Bus, op: u32) {
        let dst = (op >> 16 & 31) as usize;
        match op >> 23 & 0x3F {
            // ABSF, ABSI
            0x00 => {
                let v = self.float_operand(bus, op);
                let v = if v.negative() { v.neg() } else { (v, Range::default()) };
                self.put_float(dst, v);
            }
            0x01 => {
                let v = self.int_operand(bus, op);
                self.put_abs(dst, v);
            }
            // ADDC, ADDF, ADDI
            0x02 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, add(self.r[dst], v, self.carry()));
            }
            0x03 => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, self.float(dst).add(v, false));
            }
            0x04 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, add(self.r[dst], v, 0));
            }
            // AND, ANDN
            0x05 => {
                let v = self.bits_operand(bus, op);
                self.put(dst, self.r[dst] & v);
            }
            0x06 => {
                let v = self.bits_operand(bus, op);
                self.put(dst, self.r[dst] & !v);
            }
            // ASH
            0x07 => {
                let v = self.int_operand(bus, op);
                self.shift(dst, self.r[dst], v, true);
            }
            // CMPF, CMPI
            0x08 => {
                let v = self.float_operand(bus, op);
                let (v, range) = self.float(dst).add(v, true);
                self.float_flags(v, range);
            }
            0x09 => {
                let v = self.int_operand(bus, op);
                self.compare(self.r[dst], v);
            }
            // FIX, FLOAT
            0x0A => {
                let v = self.float_operand(bus, op);
                self.put_fixed(dst, v);
            }
            0x0B => {
                let v = self.int_operand(bus, op);
                self.put_float(dst, (Float::from_int(v as i32), Range::default()));
            }
            // IDLE
            0x0C => {
                self.r[ST] |= st::GIE;
                self.idle = true;
            }
            // LDE, LDF, LDFI
            0x0D => {
                let v = self.float_operand(bus, op);
                self.exp[dst & 7] = v.exp;
                if v.is_zero() {
                    self.r[dst & 7] = 0;
                }
            }
            0x0E | 0x0F => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, (v, Range::default()));
            }
            // LDI, LDII
            0x10 | 0x11 => {
                let v = self.int_operand(bus, op);
                self.put(dst, v);
            }
            // LDM
            0x12 => self.r[dst & 7] = self.float_operand(bus, op).man,
            // LSH
            0x13 => {
                let v = self.int_operand(bus, op);
                self.shift(dst, self.r[dst], v, false);
            }
            // MPYF, MPYI
            0x14 => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, self.float(dst).mul(v));
            }
            0x15 => {
                let v = self.int_operand(bus, op);
                self.put_product(dst, self.r[dst], v);
            }
            // NEGB, NEGF, NEGI
            0x16 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, sub(0, v, self.carry()));
            }
            0x17 => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, v.neg());
            }
            0x18 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, sub(0, v, 0));
            }
            // NOP and IACK may change an auxiliary register.
            0x19 | 0x36 => {
                if op >> 21 & 3 == 2 {
                    self.address(op);
                }
            }
            // NORM
            0x1A => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, v.normalize());
            }
            // NOT
            0x1B => {
                let v = self.bits_operand(bus, op);
                self.put(dst, !v);
            }
            // POP, POPF, PUSH, PUSHF
            0x1C => {
                let v = self.pop(bus);
                self.put(dst, v);
            }
            0x1D => {
                let v = Float::from_word(self.pop(bus));
                self.put_float(dst, (v, Range::default()));
            }
            0x1E => self.push(bus, self.r[dst]),
            0x1F => self.push(bus, self.float(dst).word()),
            // OR
            0x20 => {
                let v = self.bits_operand(bus, op);
                self.put(dst, self.r[dst] | v);
            }
            // RND
            0x22 => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, v.round());
            }
            // ROL, ROLC, ROR, RORC
            0x23 => {
                let v = self.r[dst].rotate_left(1);
                self.put_carry(dst, v, v & 1 != 0);
            }
            0x24 => {
                let v = self.r[dst];
                self.put_carry(dst, v << 1 | self.carry(), v >> 31 != 0);
            }
            0x25 => {
                let v = self.r[dst].rotate_right(1);
                self.put_carry(dst, v, v >> 31 != 0);
            }
            0x26 => {
                let v = self.r[dst];
                self.put_carry(dst, v >> 1 | self.carry() << 31, v & 1 != 0);
            }
            // RPTS: the next instruction alone
            0x27 => {
                self.r[RC] = self.bits_operand(bus, op);
                self.r[RS] = self.pc;
                self.r[RE] = self.pc;
                self.r[ST] |= st::RM;
                self.single = true;
                self.cycles += 3;
            }
            // STF, STFI, STI, STII
            0x28 | 0x29 => {
                let a = self.address(op);
                self.store(bus, a, self.float(dst).word());
            }
            0x2A | 0x2B => {
                let a = self.address(op);
                self.store(bus, a, self.r[dst]);
            }
            // SUBB
            0x2D => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, sub(self.r[dst], v, self.carry()));
            }
            // SUBC, a division's step
            0x2E => {
                let v = self.int_operand(bus, op);
                let old = self.r[dst];
                self.r[dst] = if old >= v { (old - v) << 1 | 1 } else { old << 1 };
            }
            // SUBF, SUBI
            0x2F => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, self.float(dst).add(v, true));
            }
            0x30 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, sub(self.r[dst], v, 0));
            }
            // SUBRB, SUBRF, SUBRI
            0x31 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, sub(v, self.r[dst], self.carry()));
            }
            0x32 => {
                let v = self.float_operand(bus, op);
                self.put_float(dst, v.add(self.float(dst), true));
            }
            0x33 => {
                let v = self.int_operand(bus, op);
                self.put_sum(dst, sub(v, self.r[dst], 0));
            }
            // TSTB, XOR
            0x34 => {
                let v = self.bits_operand(bus, op);
                self.flags(RESULT, zn(self.r[dst] & v));
            }
            0x35 => {
                let v = self.bits_operand(bus, op);
                self.put(dst, self.r[dst] ^ v);
            }
            _ => {}
        }
    }

    #[inline(always)]
    fn put_abs(&mut self, dst: usize, v: u32) {
        let over = v == 0x8000_0000;
        let mut v = (v as i32).unsigned_abs();
        if over && self.r[ST] & st::OVM != 0 {
            v = 0x7FFF_FFFF;
        }
        self.r[dst] = v;
        if dst < 8 {
            self.flags(RESULT, zn(v) | if over { st::V | st::LV } else { 0 });
        }
    }

    #[inline(always)]
    fn put_fixed(&mut self, dst: usize, v: Float) {
        let (v, over) = v.to_int();
        self.r[dst] = v as u32;
        if dst < 8 {
            self.flags(RESULT, zn(v as u32) | if over { st::V | st::LV } else { 0 });
        }
    }

    /// The instructions with two sources and another place for the result.
    #[inline(always)]
    fn three(&mut self, bus: &mut impl Bus, op: u32) {
        let dst = (op >> 16 & 31) as usize;
        let kind = op >> 23 & 0x3F;
        let (first, second) = (op >> 21 & 1 != 0, op >> 22 & 1 != 0);
        if matches!(kind, 0x01 | 0x06 | 0x09 | 0x0D) {
            let a = if first {
                let a = self.indirect(op >> 8 & 0xFF, 1);
                Float::from_word(self.load(bus, a))
            } else {
                self.float((op >> 8 & 7) as usize)
            };
            let b = if second {
                let a = self.indirect(op & 0xFF, 1);
                Float::from_word(self.load(bus, a))
            } else {
                self.float((op & 7) as usize)
            };
            match kind {
                0x01 => self.put_float(dst, a.add(b, false)),
                0x06 => {
                    let (v, range) = a.add(b, true);
                    self.float_flags(v, range);
                }
                0x09 => self.put_float(dst, a.mul(b)),
                _ => self.put_float(dst, a.add(b, true)),
            }
            return;
        }
        let a = if first {
            let a = self.indirect(op >> 8 & 0xFF, 1);
            self.load(bus, a)
        } else {
            self.r[(op >> 8 & 31) as usize]
        };
        let b = if second {
            let a = self.indirect(op & 0xFF, 1);
            self.load(bus, a)
        } else {
            self.r[(op & 31) as usize]
        };
        match kind {
            0x00 => self.put_sum(dst, add(a, b, self.carry())),
            0x02 => self.put_sum(dst, add(a, b, 0)),
            0x03 => self.put(dst, a & b),
            0x04 => self.put(dst, a & !b),
            0x05 => self.shift(dst, a, b, true),
            0x07 => self.compare(a, b),
            0x08 => self.shift(dst, a, b, false),
            0x0A => self.put_product(dst, a, b),
            0x0B => self.put(dst, a | b),
            0x0C => self.put_sum(dst, sub(a, b, self.carry())),
            0x0E => self.put_sum(dst, sub(a, b, 0)),
            0x0F => self.flags(RESULT, zn(a & b)),
            0x10 => self.put(dst, a ^ b),
            _ => {}
        }
    }

    /// A multiplication beside a sum or a difference.
    #[inline(always)]
    fn multiply_and_add(&mut self, bus: &mut impl Bus, op: u32) {
        let product = (op >> 23 & 1) as usize;
        let sum = 2 + (op >> 22 & 1) as usize;
        let (one, two) = ((op >> 19 & 7) as usize, (op >> 16 & 7) as usize);
        let three = self.indirect(op >> 8 & 0xFF, 1);
        let three = self.load(bus, three);
        let four = self.indirect(op & 0xFF, 1);
        let four = self.load(bus, four);
        let way = op >> 24 & 3;
        let minus = op >> 26 & 1 != 0;
        if op >> 27 & 1 == 0 {
            let (one, two) = (self.float(one), self.float(two));
            let (three, four) = (Float::from_word(three), Float::from_word(four));
            let (a, b, c, d) = match way {
                0 => (three, four, one, two),
                1 => (three, one, four, two),
                2 => (one, two, three, four),
                _ => (three, one, two, four),
            };
            let (m, mr) = a.mul(b);
            let (s, sr) = c.add(d, minus);
            self.set_float(product, m);
            self.set_float(sum, s);
            // The flags are those of both together.
            self.flags(RESULT, 0);
            for (v, range) in [(m, mr), (s, sr)] {
                let before = self.r[ST];
                self.float_flags(v, range);
                self.r[ST] |= before & RESULT;
            }
        } else {
            let (one, two) = (self.r[one], self.r[two]);
            let (a, b, c, d) = match way {
                0 => (three, four, one, two),
                1 => (three, one, four, two),
                2 => (one, two, three, four),
                _ => (three, one, two, four),
            };
            self.put_product(product, a, b);
            let before = self.r[ST];
            self.put_sum(sum, if minus { sub(c, d, 0) } else { add(c, d, 0) });
            self.r[ST] |= before & RESULT;
        }
    }

    /// The instructions that store a register, or load a second one, at the same time.
    #[inline(always)]
    fn beside_a_store(&mut self, bus: &mut impl Bus, op: u32) {
        let dst = (op >> 22 & 7) as usize;
        let one = (op >> 19 & 7) as usize;
        let stored = (op >> 16 & 7) as usize;
        let kind = op >> 25 & 0x1F;
        match kind {
            // STF || STF, STI || STI
            0x00 | 0x01 => {
                let value = |c: &Self, n: usize| {
                    if kind == 0 { c.float(n).word() } else { c.r[n] }
                };
                let (a, b) = (value(self, dst), value(self, stored));
                let to = self.indirect(op & 0xFF, 1);
                let other = self.indirect(op >> 8 & 0xFF, 1);
                self.store(bus, to, a);
                self.store(bus, other, b);
                return;
            }
            // LDF || LDF, LDI || LDI
            0x02 | 0x03 => {
                let a = self.indirect(op & 0xFF, 1);
                let a = self.load(bus, a);
                let b = self.indirect(op >> 8 & 0xFF, 1);
                let b = self.load(bus, b);
                if kind == 2 {
                    self.set_float(one, Float::from_word(a));
                    self.set_float(dst, Float::from_word(b));
                } else {
                    self.r[one] = a;
                    self.r[dst] = b;
                }
                return;
            }
            _ => {}
        }
        let v = self.indirect(op & 0xFF, 1);
        let v = self.load(bus, v);
        let to = self.indirect(op >> 8 & 0xFF, 1);
        let floats = matches!(kind, 0x04 | 0x06 | 0x0B | 0x0C | 0x0F | 0x11 | 0x15);
        let out = if floats { self.float(stored).word() } else { self.r[stored] };
        let f = Float::from_word(v);
        let fine = Range::default();
        match kind {
            0x04 => self.put_float(dst, if f.negative() { f.neg() } else { (f, fine) }),
            0x05 => self.put_abs(dst, v),
            0x06 => self.put_float(dst, self.float(one).add(f, false)),
            0x07 => self.put_sum(dst, add(self.r[one], v, 0)),
            0x08 => self.put(dst, self.r[one] & v),
            0x09 => self.shift(dst, v, self.r[one], true),
            0x0A => self.put_fixed(dst, f),
            0x0B => self.put_float(dst, (Float::from_int(v as i32), fine)),
            // A load beside a store leaves the flags.
            0x0C => self.set_float(dst, f),
            0x0D => self.r[dst] = v,
            0x0E => self.shift(dst, v, self.r[one], false),
            0x0F => self.put_float(dst, self.float(one).mul(f)),
            0x10 => self.put_product(dst, self.r[one], v),
            0x11 => self.put_float(dst, f.neg()),
            0x12 => self.put_sum(dst, sub(0, v, 0)),
            0x13 => self.put(dst, !v),
            0x14 => self.put(dst, self.r[one] | v),
            0x15 => self.put_float(dst, f.add(self.float(one), true)),
            0x16 => self.put_sum(dst, sub(v, self.r[one], 0)),
            0x17 => self.put(dst, self.r[one] ^ v),
            _ => {}
        }
        self.store(bus, to, out);
    }

    fn branch(&mut self, bus: &mut impl Bus, op: u32) {
        let to = op & ADDRESS;
        match op >> 24 & 0x1F {
            // BR, BRD, CALL, RPTB, SWI
            0x00 => self.jump(to),
            0x01 => {
                self.three_more(bus);
                self.pc = to;
            }
            0x02 => {
                self.push(bus, self.pc);
                self.jump(to);
            }
            0x04 => {
                self.r[RS] = self.pc;
                self.r[RE] = to;
                self.r[ST] |= st::RM;
                self.cycles += 3;
            }
            // Bcond
            0x08..=0x0B => {
                let taken = self.holds(op >> 16 & 31);
                self.go(bus, op, taken);
            }
            // DBcond
            0x0C..=0x0F => {
                let ar = AR0 + (op >> 22 & 7) as usize;
                let held = self.holds(op >> 16 & 31);
                let left = self.r[ar].wrapping_sub(1) & ADDRESS;
                self.r[ar] = self.r[ar] & !ADDRESS | left;
                self.go(bus, op, held && left & 0x80_0000 == 0);
            }
            // CALLcond
            0x10..=0x13 => {
                if self.holds(op >> 16 & 31) {
                    let back = self.pc;
                    let to = self.target(op, 0);
                    self.push(bus, back);
                    self.jump(to);
                }
            }
            // TRAPcond
            0x14 => {
                if self.holds(op >> 16 & 31) {
                    self.r[ST] &= !st::GIE;
                    self.push(bus, self.pc);
                    self.jump(0x80_9FE0 + (op & 31));
                }
            }
            // RETIcond, RETScond
            0x18 if self.holds(op >> 16 & 31) => {
                let to = self.pop(bus);
                self.jump(to & ADDRESS);
                if op >> 23 & 1 == 0 {
                    self.r[ST] |= st::GIE;
                }
            }
            _ => {}
        }
    }

    #[inline(always)]
    fn jump(&mut self, to: u32) {
        self.pc = to;
        self.cycles += 3;
    }

    /// Where a conditional branch goes; `more` words are between it and what it counts from.
    #[inline(always)]
    fn target(&self, op: u32, more: u32) -> u32 {
        if op >> 25 & 1 == 0 {
            self.r[(op & 31) as usize] & ADDRESS
        } else {
            self.pc.wrapping_add(more).wrapping_add(op as u16 as i16 as u32) & ADDRESS
        }
    }

    #[inline(always)]
    fn go(&mut self, bus: &mut impl Bus, op: u32, taken: bool) {
        if op >> 21 & 1 == 0 {
            if taken {
                let to = self.target(op, 0);
                self.jump(to);
            }
        } else if taken {
            let to = self.target(op, 2);
            self.three_more(bus);
            self.pc = to;
        }
    }

    /// The three instructions after a delayed branch.
    #[inline(always)]
    fn three_more(&mut self, bus: &mut impl Bus) {
        for _ in 0..3 {
            self.after_branch(bus);
        }
    }

    #[inline(never)]
    fn after_branch(&mut self, bus: &mut impl Bus) {
        self.one(bus);
    }
}

#[inline(always)]
const fn zn(v: u32) -> u32 {
    if v == 0 {
        st::Z
    } else if v >> 31 != 0 {
        st::N
    } else {
        0
    }
}

/// The sum with its carry and overflow.
#[inline(always)]
const fn add(a: u32, b: u32, carry: u32) -> (u32, bool, bool) {
    let wide = a as u64 + b as u64 + carry as u64;
    let v = wide as u32;
    (v, wide >> 32 != 0, (a ^ v) & (b ^ v) & 0x8000_0000 != 0)
}

/// `a - b` with its borrow and overflow.
#[inline(always)]
const fn sub(a: u32, b: u32, borrow: u32) -> (u32, bool, bool) {
    let v = a.wrapping_sub(b).wrapping_sub(borrow);
    (v, (a as u64) < b as u64 + borrow as u64, (a ^ b) & (a ^ v) & 0x8000_0000 != 0)
}
