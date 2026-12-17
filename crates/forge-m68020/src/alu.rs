//! ALU, condition codes, BCD, `PACK`/`UNPK`, 16/32/64-bit multiply/divide, and shift/rotate.
//!
//! Flag rules follow the *M68000 Family Programmer's Reference Manual* (M68000PM/AD).

use crate::{Cpu, SR_C, SR_N, SR_V, SR_X, SR_Z, Size};

impl Cpu {
    /// Evaluate a 4-bit M68000 condition code (`0x0..=0xF`).
    #[inline(always)]
    pub(crate) const fn test_cc(&self, cc: u8) -> bool {
        let c = self.sr & SR_C != 0;
        let v = self.sr & SR_V != 0;
        let z = self.sr & SR_Z != 0;
        let n = self.sr & SR_N != 0;
        match cc & 0xF {
            0x0 => true,           // T
            0x1 => false,          // F
            0x2 => !c && !z,       // HI
            0x3 => c || z,         // LS
            0x4 => !c,             // CC / HS
            0x5 => c,              // CS / LO
            0x6 => !z,             // NE
            0x7 => z,              // EQ
            0x8 => !v,             // VC
            0x9 => v,              // VS
            0xA => !n,             // PL
            0xB => n,              // MI
            0xC => n == v,         // GE
            0xD => n != v,         // LT
            0xE => !z && (n == v), // GT
            0xF => z || (n != v),  // LE
            _ => unreachable!(),
        }
    }

    /// Set N and Z from `val` (masked to `size`), clear V and C, leave X unchanged.
    #[inline(always)]
    pub(crate) fn set_nz_clear_vc(&mut self, val: u32, size: Size) {
        let m = val & size.mask();
        self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
        if m == 0 {
            self.sr |= SR_Z;
        }
        if m & size.sign_bit() != 0 {
            self.sr |= SR_N;
        }
    }

    /// `dst + src`, updating X, N, Z, V, C.
    #[inline(always)]
    pub(crate) fn alu_add(&mut self, dst: u32, src: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let d = dst & mask;
        let s = src & mask;
        let sum = u64::from(d) + u64::from(s);
        let res = (sum as u32) & mask;

        let carry = sum > u64::from(mask);
        let overflow = ((d ^ res) & (s ^ res) & sign) != 0;

        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if overflow {
            self.sr |= SR_V;
        }
        if carry {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// `dst + src + X`, updating X, N, Z (cleared if non-zero, else unchanged), V, C.
    pub(crate) fn alu_addx(&mut self, dst: u32, src: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let d = dst & mask;
        let s = src & mask;
        let x = u64::from((self.sr & SR_X) != 0);
        let sum = u64::from(d) + u64::from(s) + x;
        let res = (sum as u32) & mask;

        let carry = sum > u64::from(mask);
        let overflow = ((d ^ res) & (s ^ res) & sign) != 0;

        self.sr &= !(SR_X | SR_N | SR_V | SR_C);
        if res != 0 {
            self.sr &= !SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if overflow {
            self.sr |= SR_V;
        }
        if carry {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// `dst - src`. Updates N, Z, V, C; updates X only if `set_x` is true (SUB vs CMP).
    #[inline(always)]
    pub(crate) fn alu_sub(&mut self, dst: u32, src: u32, size: Size, set_x: bool) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let d = dst & mask;
        let s = src & mask;
        let res = d.wrapping_sub(s) & mask;

        let borrow = s > d;
        let overflow = ((d ^ s) & (d ^ res) & sign) != 0;

        self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
        if set_x {
            self.sr &= !SR_X;
        }
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if overflow {
            self.sr |= SR_V;
        }
        if borrow {
            self.sr |= SR_C;
            if set_x {
                self.sr |= SR_X;
            }
        }
        res
    }

    /// `dst - src - X`, updating X, N, Z (cleared if non-zero, else unchanged), V, C.
    pub(crate) fn alu_subx(&mut self, dst: u32, src: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let d = dst & mask;
        let s = src & mask;
        let x = u64::from((self.sr & SR_X) != 0);
        let diff = u64::from(d).wrapping_sub(u64::from(s)).wrapping_sub(x);
        let res = (diff as u32) & mask;

        let borrow = u64::from(s) + x > u64::from(d);
        let overflow = ((d ^ s) & (d ^ res) & sign) != 0;

        self.sr &= !(SR_X | SR_N | SR_V | SR_C);
        if res != 0 {
            self.sr &= !SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if overflow {
            self.sr |= SR_V;
        }
        if borrow {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// `ABCD`: `dst + src + X` in packed BCD.
    pub(crate) fn alu_abcd(&mut self, dst: u8, src: u8) -> u8 {
        let x = u16::from((self.sr & SR_X) != 0);
        let d = u16::from(dst);
        let s = u16::from(src);

        let mut lo = (d & 0x0F) + (s & 0x0F) + x;
        let hi = (d & 0xF0) + (s & 0xF0);
        let unadjusted = (hi + lo) as u8;
        let mut carry = false;

        if lo > 0x09 {
            lo += 0x06;
        }
        let mut total = hi + lo;
        if total > 0x9F {
            total += 0x60;
            carry = true;
        }
        if total > 0xFF {
            carry = true;
        }
        let res = total as u8;
        let v = (!unadjusted & res & 0x80) != 0;

        self.sr &= !(SR_X | SR_N | SR_V | SR_C);
        if res != 0 {
            self.sr &= !SR_Z;
        }
        if res & 0x80 != 0 {
            self.sr |= SR_N;
        }
        if v {
            self.sr |= SR_V;
        }
        if carry {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// `SBCD` / `NBCD`: `dst - src - X` in packed BCD.
    pub(crate) fn alu_sbcd(&mut self, dst: u8, src: u8) -> u8 {
        let x = i32::from((self.sr & SR_X) != 0);
        let d = i32::from(dst);
        let s = i32::from(src);

        let bin = d - s - x;
        let lo_borrow = (d & 0x0F) - (s & 0x0F) - x < 0;
        let mut adj = bin;
        if lo_borrow {
            adj -= 0x06;
        }
        let mut borrow = bin < 0;
        if adj < 0 {
            borrow = true;
        }
        if borrow {
            adj -= 0x60;
        }
        let unadjusted = bin as u8;
        let res = adj as u8;
        let v = (unadjusted & !res & 0x80) != 0;

        self.sr &= !(SR_X | SR_N | SR_V | SR_C);
        if res != 0 {
            self.sr &= !SR_Z;
        }
        if res & 0x80 != 0 {
            self.sr |= SR_N;
        }
        if v {
            self.sr |= SR_V;
        }
        if borrow {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// `PACK`: add 16-bit adjustment to `src` and pack nibbles `[11:8]` and `[3:0]` into a byte.
    #[inline(always)]
    pub(crate) const fn alu_pack(src: u16, adj: u16) -> u8 {
        let sum = src.wrapping_add(adj);
        (((sum >> 4) & 0x00F0) | (sum & 0x000F)) as u8
    }

    /// `UNPK`: expand byte nibbles into two bytes and add 16-bit adjustment.
    #[inline(always)]
    pub(crate) const fn alu_unpk(src: u8, adj: u16) -> u16 {
        let expanded = (((src & 0xF0) as u16) << 4) | ((src & 0x0F) as u16);
        expanded.wrapping_add(adj)
    }

    /// Unsigned 32 / 16 divide (`DIVU.W`). Returns `None` on divide-by-zero.
    /// On overflow, returns original `dividend` unchanged with `V=1, C=0`.
    pub(crate) fn alu_divu_w(&mut self, dividend: u32, divisor: u16) -> Option<u32> {
        if divisor == 0 {
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            return None;
        }
        let div = u32::from(divisor);
        let quot = dividend / div;
        let rem = dividend % div;
        if quot > 0xFFFF {
            self.sr = (self.sr & !(SR_Z | SR_C)) | SR_V | SR_N;
            return Some(dividend);
        }
        let q16 = quot as u16;
        let r16 = rem as u16;
        let res = (u32::from(r16) << 16) | u32::from(q16);
        self.set_nz_clear_vc(u32::from(q16), Size::Word);
        Some(res)
    }

    /// Signed 32 / 16 divide (`DIVS.W`). Returns `None` on divide-by-zero.
    /// On overflow, returns original `dividend` unchanged with `V=1, C=0`.
    pub(crate) fn alu_divs_w(&mut self, dividend: u32, divisor: u16) -> Option<u32> {
        if divisor == 0 {
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            return None;
        }
        let dvd = dividend as i32;
        let dvs = i32::from(divisor as i16);
        if dvd == i32::MIN && dvs == -1 {
            self.sr = (self.sr & !(SR_Z | SR_C)) | SR_V | SR_N;
            return Some(dividend);
        }
        let quot = dvd / dvs;
        let rem = dvd % dvs;
        if !(-32768..=32767).contains(&quot) {
            self.sr = (self.sr & !(SR_Z | SR_C)) | SR_V | SR_N;
            return Some(dividend);
        }
        let q16 = quot as i16 as u16;
        let r16 = rem as i16 as u16;
        let res = (u32::from(r16) << 16) | u32::from(q16);
        self.set_nz_clear_vc(u32::from(q16), Size::Word);
        Some(res)
    }

    /// MC68020 32x32->32 or 32x32->64 unsigned multiply (`MULU.L`).
    pub(crate) fn alu_mulu_l(&mut self, src: u32, dl: usize, dh: usize, is_64: bool) {
        let prod = u64::from(src) * u64::from(self.d[dl]);
        if is_64 {
            self.d[dh] = (prod >> 32) as u32;
            self.d[dl] = prod as u32;
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            if prod == 0 {
                self.sr |= SR_Z;
            }
            if prod & (1u64 << 63) != 0 {
                self.sr |= SR_N;
            }
        } else {
            let res = prod as u32;
            self.d[dl] = res;
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            if res == 0 {
                self.sr |= SR_Z;
            }
            if res & 0x8000_0000 != 0 {
                self.sr |= SR_N;
            }
            if (prod >> 32) != 0 {
                self.sr |= SR_V;
            }
        }
    }

    /// MC68020 32x32->32 or 32x32->64 signed multiply (`MULS.L`).
    pub(crate) fn alu_muls_l(&mut self, src: u32, dl: usize, dh: usize, is_64: bool) {
        let prod = i64::from(src as i32) * i64::from(self.d[dl] as i32);
        if is_64 {
            let bits = prod as u64;
            self.d[dh] = (bits >> 32) as u32;
            self.d[dl] = bits as u32;
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            if prod == 0 {
                self.sr |= SR_Z;
            }
            if prod < 0 {
                self.sr |= SR_N;
            }
        } else {
            let res = prod as u32;
            self.d[dl] = res;
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            if res == 0 {
                self.sr |= SR_Z;
            }
            if res & 0x8000_0000 != 0 {
                self.sr |= SR_N;
            }
            if prod < i64::from(i32::MIN) || prod > i64::from(i32::MAX) {
                self.sr |= SR_V;
            }
        }
    }

    /// MC68020 32/32 or 64/32 unsigned divide (`DIVU.L` / `DIVUL.L`).
    /// Returns `Err(())` on divide by zero (registers unchanged).
    /// On overflow, sets `V=1, C=0`, leaves registers unchanged, and returns `Ok(())`.
    pub(crate) fn alu_divu_l(
        &mut self,
        divisor: u32,
        dq: usize,
        dr: usize,
        is_64: bool,
    ) -> Result<(), ()> {
        if divisor == 0 {
            return Err(());
        }
        let dividend = if is_64 {
            (u64::from(self.d[dr]) << 32) | u64::from(self.d[dq])
        } else {
            u64::from(self.d[dq])
        };
        let dvs = u64::from(divisor);
        let quot = dividend / dvs;
        let rem = dividend % dvs;
        if quot > u64::from(u32::MAX) {
            self.sr = (self.sr & !SR_C) | SR_V;
            return Ok(());
        }
        let q32 = quot as u32;
        if dr != dq {
            self.d[dr] = rem as u32;
        }
        self.d[dq] = q32;
        self.set_nz_clear_vc(q32, Size::Long);
        Ok(())
    }

    /// MC68020 32/32 or 64/32 signed divide (`DIVS.L` / `DIVSL.L`).
    /// Returns `Err(())` on divide by zero (registers unchanged).
    /// On overflow, sets `V=1, C=0`, leaves registers unchanged, and returns `Ok(())`.
    pub(crate) fn alu_divs_l(
        &mut self,
        divisor: u32,
        dq: usize,
        dr: usize,
        is_64: bool,
    ) -> Result<(), ()> {
        if divisor == 0 {
            return Err(());
        }
        let dividend = if is_64 {
            ((u64::from(self.d[dr]) << 32) | u64::from(self.d[dq])) as i64
        } else {
            i64::from(self.d[dq] as i32)
        };
        let dvs = i64::from(divisor as i32);
        if dividend == i64::MIN && dvs == -1 {
            self.sr = (self.sr & !SR_C) | SR_V;
            return Ok(());
        }
        let quot = dividend / dvs;
        let rem = dividend % dvs;
        if quot < i64::from(i32::MIN) || quot > i64::from(i32::MAX) {
            self.sr = (self.sr & !SR_C) | SR_V;
            return Ok(());
        }
        let q32 = quot as i32 as u32;
        if dr != dq {
            self.d[dr] = rem as i32 as u32;
        }
        self.d[dq] = q32;
        self.set_nz_clear_vc(q32, Size::Long);
        Ok(())
    }

    /// Arithmetic Shift Left (`ASL`) by `count` (`0..=63`).
    pub(crate) fn alu_asl(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        if count == 0 {
            self.set_nz_clear_vc(res, size);
            return res;
        }
        let mut overflow = false;
        let mut last_out = false;
        for _ in 0..count {
            let before_sign = (res & sign) != 0;
            last_out = before_sign;
            res = (res << 1) & mask;
            let after_sign = (res & sign) != 0;
            if before_sign != after_sign {
                overflow = true;
            }
        }
        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if overflow {
            self.sr |= SR_V;
        }
        if last_out {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// Arithmetic Shift Right (`ASR`) by `count` (`0..=63`).
    pub(crate) fn alu_asr(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        if count == 0 {
            self.set_nz_clear_vc(res, size);
            return res;
        }
        let sign_val = res & sign;
        let mut last_out = false;
        for _ in 0..count {
            last_out = (res & 1) != 0;
            res = (res >> 1) | sign_val;
        }
        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if last_out {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// Logical Shift Left (`LSL`) by `count` (`0..=63`).
    pub(crate) fn alu_lsl(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        if count == 0 {
            self.set_nz_clear_vc(res, size);
            return res;
        }
        let mut last_out = false;
        for _ in 0..count {
            last_out = (res & sign) != 0;
            res = (res << 1) & mask;
        }
        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if last_out {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// Logical Shift Right (`LSR`) by `count` (`0..=63`).
    pub(crate) fn alu_lsr(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        if count == 0 {
            self.set_nz_clear_vc(res, size);
            return res;
        }
        let mut last_out = false;
        for _ in 0..count {
            last_out = (res & 1) != 0;
            res >>= 1;
        }
        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if last_out {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// Rotate Left (`ROL`) by `count` (`0..=63`). Leaves X unchanged.
    pub(crate) fn alu_rol(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        if count == 0 {
            self.set_nz_clear_vc(res, size);
            return res;
        }
        let mut last_out = false;
        for _ in 0..count {
            last_out = (res & sign) != 0;
            res = ((res << 1) & mask) | u32::from(last_out);
        }
        self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if last_out {
            self.sr |= SR_C;
        }
        res
    }

    /// Rotate Right (`ROR`) by `count` (`0..=63`). Leaves X unchanged.
    pub(crate) fn alu_ror(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        if count == 0 {
            self.set_nz_clear_vc(res, size);
            return res;
        }
        let mut last_out = false;
        for _ in 0..count {
            last_out = (res & 1) != 0;
            res = (res >> 1) | if last_out { sign } else { 0 };
        }
        self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if last_out {
            self.sr |= SR_C;
        }
        res
    }

    /// Rotate Left with Extend (`ROXL`) by `count` (`0..=63`).
    pub(crate) fn alu_roxl(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        let mut x = (self.sr & SR_X) != 0;
        if count == 0 {
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            if res == 0 {
                self.sr |= SR_Z;
            }
            if res & sign != 0 {
                self.sr |= SR_N;
            }
            if x {
                self.sr |= SR_C;
            }
            return res;
        }
        for _ in 0..count {
            let out = (res & sign) != 0;
            res = ((res << 1) & mask) | u32::from(x);
            x = out;
        }
        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if x {
            self.sr |= SR_C | SR_X;
        }
        res
    }

    /// Rotate Right with Extend (`ROXR`) by `count` (`0..=63`).
    pub(crate) fn alu_roxr(&mut self, val: u32, count: u32, size: Size) -> u32 {
        let mask = size.mask();
        let sign = size.sign_bit();
        let mut res = val & mask;
        let mut x = (self.sr & SR_X) != 0;
        if count == 0 {
            self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
            if res == 0 {
                self.sr |= SR_Z;
            }
            if res & sign != 0 {
                self.sr |= SR_N;
            }
            if x {
                self.sr |= SR_C;
            }
            return res;
        }
        for _ in 0..count {
            let out = (res & 1) != 0;
            res = (res >> 1) | if x { sign } else { 0 };
            x = out;
        }
        self.sr &= !(SR_X | SR_N | SR_Z | SR_V | SR_C);
        if res == 0 {
            self.sr |= SR_Z;
        }
        if res & sign != 0 {
            self.sr |= SR_N;
        }
        if x {
            self.sr |= SR_C | SR_X;
        }
        res
    }
}
