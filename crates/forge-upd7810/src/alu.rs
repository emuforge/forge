//! Arithmetic and logic. Fifteen operations in one order serve every operand form: register,
//! immediate, special register, working register, memory and `EA`.

use crate::{Cpu, psw};

/// Whether operation `op` (`1..=15`) writes its result; the others only compare.
pub(crate) const fn stores(op: u8) -> bool {
    // ANA XRA ORA ADDNC SUBNB ADD ADC SUB SBB
    0b0101_0101_0101_1110 & (1 << op) != 0
}

impl Cpu {
    #[inline(always)]
    pub(crate) const fn cy(&self) -> bool {
        self.psw & psw::CY != 0
    }

    #[inline(always)]
    pub(crate) const fn skip_if(&mut self, cond: bool) {
        if cond {
            self.psw |= psw::SK;
        }
    }

    #[inline(always)]
    pub(crate) const fn set_cy(&mut self, cy: bool) {
        self.psw = self.psw & !psw::CY | cy as u8;
    }

    #[inline(always)]
    const fn set_z(&mut self, zero: bool) {
        self.psw = self.psw & !psw::Z | if zero { psw::Z } else { 0 };
    }

    #[inline(always)]
    const fn flags(&mut self, zero: bool, half: bool, carry: bool) {
        self.psw = self.psw & !(psw::Z | psw::HC | psw::CY)
            | if zero { psw::Z } else { 0 }
            | if half { psw::HC } else { 0 }
            | carry as u8;
    }

    #[inline(always)]
    const fn add8(&mut self, x: u8, y: u8, c: bool) -> u8 {
        let wide = x as u16 + y as u16 + c as u16;
        let res = wide as u8;
        self.flags(res == 0, (x ^ y ^ res) & 0x10 != 0, wide > 0xFF);
        res
    }

    #[inline(always)]
    const fn sub8(&mut self, x: u8, y: u8, c: bool) -> u8 {
        let wide = (x as u16).wrapping_sub(y as u16).wrapping_sub(c as u16);
        let res = wide as u8;
        self.flags(res == 0, (x ^ y ^ res) & 0x10 != 0, wide > 0xFF);
        res
    }

    /// Operation `op` on `x` and `y`: the result, which only [`stores`] ones keep.
    #[inline(always)]
    pub(crate) fn alu8(&mut self, op: u8, x: u8, y: u8) -> u8 {
        match op & 15 {
            0x1 => self.logic8(x & y),
            0x2 => self.logic8(x ^ y),
            0x3 => self.logic8(x | y),
            0x4 => {
                let res = self.add8(x, y, false);
                self.skip_if(!self.cy());
                res
            }
            0x5 => {
                let res = self.sub8(x, y, true);
                self.skip_if(!self.cy());
                res
            }
            0x6 => {
                let res = self.sub8(x, y, false);
                self.skip_if(!self.cy());
                res
            }
            0x7 => {
                let res = self.sub8(x, y, false);
                self.skip_if(self.cy());
                res
            }
            0x8 => self.add8(x, y, false),
            0x9 => {
                let res = self.logic8(x & y);
                self.skip_if(res != 0);
                res
            }
            0xA => self.add8(x, y, self.cy()),
            0xB => {
                let res = self.logic8(x & y);
                self.skip_if(res == 0);
                res
            }
            0xC => self.sub8(x, y, false),
            0xD => {
                let res = self.sub8(x, y, false);
                self.skip_if(res != 0);
                res
            }
            0xE => self.sub8(x, y, self.cy()),
            0xF => {
                let res = self.sub8(x, y, false);
                self.skip_if(res == 0);
                res
            }
            _ => y,
        }
    }

    #[inline(always)]
    const fn logic8(&mut self, res: u8) -> u8 {
        self.set_z(res == 0);
        res
    }

    const fn add16(&mut self, x: u16, y: u16, c: bool) -> u16 {
        let wide = x as u32 + y as u32 + c as u32;
        let res = wide as u16;
        self.flags(res == 0, (x ^ y ^ res) & 0x10 != 0, wide > 0xFFFF);
        res
    }

    const fn sub16(&mut self, x: u16, y: u16, c: bool) -> u16 {
        let wide = (x as u32).wrapping_sub(y as u32).wrapping_sub(c as u32);
        let res = wide as u16;
        self.flags(res == 0, (x ^ y ^ res) & 0x10 != 0, wide > 0xFFFF);
        res
    }

    /// [`Cpu::alu8`]'s operations on 16 bits.
    pub(crate) fn alu16(&mut self, op: u8, x: u16, y: u16) -> u16 {
        let res = match op & 15 {
            0x1 | 0x9 | 0xB => x & y,
            0x2 => x ^ y,
            0x3 => x | y,
            0x4 | 0x8 => self.add16(x, y, false),
            0x5 => self.sub16(x, y, true),
            0xA => self.add16(x, y, self.cy()),
            0xE => self.sub16(x, y, self.cy()),
            _ => self.sub16(x, y, false),
        };
        self.set_z(res == 0);
        match op & 15 {
            0x4..=0x6 => self.skip_if(!self.cy()),
            0x7 => self.skip_if(self.cy()),
            0x9 | 0xD => self.skip_if(res != 0),
            0xB | 0xF => self.skip_if(res == 0),
            _ => {}
        }
        res
    }

    /// `INR`: the carry is not a flag here, it only skips.
    #[inline(always)]
    pub(crate) const fn inr(&mut self, x: u8) -> u8 {
        let res = x.wrapping_add(1);
        self.flags(res == 0, res & 15 == 0, self.cy());
        self.skip_if(res == 0);
        res
    }

    /// `DCR`: the borrow is not a flag here, it only skips.
    #[inline(always)]
    pub(crate) const fn dcr(&mut self, x: u8) -> u8 {
        let res = x.wrapping_sub(1);
        self.flags(res == 0, res & 15 == 15, self.cy());
        self.skip_if(x == 0);
        res
    }

    /// `DAA`: corrects `x` after adding two packed decimal numbers.
    pub(crate) const fn daa(&mut self, x: u8) -> u8 {
        let half = self.psw & psw::HC != 0;
        let (lo, hi) = (x & 15, x >> 4);
        let low = half || lo > 9;
        let high = self.cy() || hi > 9 || (hi == 9 && lo > 9);
        let add = if low { 0x06 } else { 0 } | if high { 0x60 } else { 0 };
        let res = x.wrapping_add(add);
        self.flags(res == 0, (x ^ add ^ res) & 0x10 != 0, high);
        res
    }

    /// Shifts one bit `left` or right; `fill` comes in at the other end and the bit that falls
    /// out is the carry.
    #[inline(always)]
    pub(crate) const fn shift8(&mut self, x: u8, left: bool, fill: bool) -> u8 {
        let (res, out) = if left {
            (x << 1 | fill as u8, x & 0x80 != 0)
        } else {
            (x >> 1 | (fill as u8) << 7, x & 1 != 0)
        };
        self.set_cy(out);
        res
    }

    /// [`Cpu::shift8`] on 16 bits.
    #[inline(always)]
    pub(crate) const fn shift16(&mut self, x: u16, left: bool, fill: bool) -> u16 {
        let (res, out) = if left {
            (x << 1 | fill as u16, x & 0x8000 != 0)
        } else {
            (x >> 1 | (fill as u16) << 15, x & 1 != 0)
        };
        self.set_cy(out);
        res
    }
}
