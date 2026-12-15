//! ALU, shift/rotate, multiply/divide, and bit-operation helpers for `forge-hd6309`.

use crate::{Cpu, cc};

impl Cpu {
    #[inline]
    pub(crate) fn set_nz8(&mut self, val: u8) {
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (val & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    #[inline]
    pub(crate) fn set_nz16(&mut self, val: u16) {
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (val & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    #[inline]
    pub(crate) fn set_nz32(&mut self, val: u32) {
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (val & 0x8000_0000) != 0 {
            self.cc |= cc::N;
        }
        if val == 0 {
            self.cc |= cc::Z;
        }
    }

    #[inline]
    pub(crate) fn alu_add8(&mut self, lhs: u8, rhs: u8, carry: u8) -> u8 {
        let sum = u16::from(lhs) + u16::from(rhs) + u16::from(carry);
        let res = sum as u8;
        self.cc &= !(cc::H | cc::N | cc::Z | cc::V | cc::C);
        if ((lhs & 0x0F) + (rhs & 0x0F) + carry) > 0x0F {
            self.cc |= cc::H;
        }
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((lhs ^ res) & (rhs ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        if sum > 0xFF {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_sub8(&mut self, lhs: u8, rhs: u8, borrow: u8) -> u8 {
        let diff = u16::from(lhs).wrapping_sub(u16::from(rhs)).wrapping_sub(u16::from(borrow));
        let res = diff as u8;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((lhs ^ rhs) & (lhs ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        if (diff & 0x0100) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_add16(&mut self, lhs: u16, rhs: u16, carry: u16) -> u16 {
        let sum = u32::from(lhs) + u32::from(rhs) + u32::from(carry);
        let res = sum as u16;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((lhs ^ res) & (rhs ^ res) & 0x8000) != 0 {
            self.cc |= cc::V;
        }
        if sum > 0xFFFF {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_sub16(&mut self, lhs: u16, rhs: u16, borrow: u16) -> u16 {
        let diff = u32::from(lhs).wrapping_sub(u32::from(rhs)).wrapping_sub(u32::from(borrow));
        let res = diff as u16;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((lhs ^ rhs) & (lhs ^ res) & 0x8000) != 0 {
            self.cc |= cc::V;
        }
        if (diff & 0x0001_0000) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_neg8(&mut self, val: u8) -> u8 {
        let res = 0u8.wrapping_sub(val);
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x80 {
            self.cc |= cc::V;
        }
        if val != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_neg16(&mut self, val: u16) -> u16 {
        let res = 0u16.wrapping_sub(val);
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x8000 {
            self.cc |= cc::V;
        }
        if val != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_com8(&mut self, val: u8) -> u8 {
        let res = !val;
        self.set_nz8(res);
        self.cc |= cc::C;
        res
    }

    #[inline]
    pub(crate) fn alu_com16(&mut self, val: u16) -> u16 {
        let res = !val;
        self.set_nz16(res);
        self.cc |= cc::C;
        res
    }

    #[inline]
    pub(crate) fn alu_lsr8(&mut self, val: u8) -> u8 {
        let res = val >> 1;
        self.cc &= !(cc::N | cc::Z | cc::C);
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (val & 0x01) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_lsr16(&mut self, val: u16) -> u16 {
        let res = val >> 1;
        self.cc &= !(cc::N | cc::Z | cc::C);
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (val & 0x0001) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_ror8(&mut self, val: u8) -> u8 {
        let cin = if (self.cc & cc::C) != 0 { 0x80 } else { 0 };
        let res = (val >> 1) | cin;
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (val & 0x01) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_ror16(&mut self, val: u16) -> u16 {
        let cin = if (self.cc & cc::C) != 0 { 0x8000 } else { 0 };
        let res = (val >> 1) | cin;
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (val & 0x0001) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_asr8(&mut self, val: u8) -> u8 {
        let res = (val >> 1) | (val & 0x80);
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (val & 0x01) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_asr16(&mut self, val: u16) -> u16 {
        let res = (val >> 1) | (val & 0x8000);
        self.cc &= !(cc::N | cc::Z | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (val & 0x0001) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_asl8(&mut self, val: u8) -> u8 {
        let res = val << 1;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((val ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        if (val & 0x80) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_asl16(&mut self, val: u16) -> u16 {
        let res = val << 1;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((val ^ res) & 0x8000) != 0 {
            self.cc |= cc::V;
        }
        if (val & 0x8000) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_rol8(&mut self, val: u8) -> u8 {
        let cin = u8::from((self.cc & cc::C) != 0);
        let res = (val << 1) | cin;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((val ^ res) & 0x80) != 0 {
            self.cc |= cc::V;
        }
        if (val & 0x80) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_rol16(&mut self, val: u16) -> u16 {
        let cin = u16::from((self.cc & cc::C) != 0);
        let res = (val << 1) | cin;
        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if ((val ^ res) & 0x8000) != 0 {
            self.cc |= cc::V;
        }
        if (val & 0x8000) != 0 {
            self.cc |= cc::C;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_dec8(&mut self, val: u8) -> u8 {
        let res = val.wrapping_sub(1);
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x80 {
            self.cc |= cc::V;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_dec16(&mut self, val: u16) -> u16 {
        let res = val.wrapping_sub(1);
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x8000 {
            self.cc |= cc::V;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_inc8(&mut self, val: u8) -> u8 {
        let res = val.wrapping_add(1);
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (res & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x7F {
            self.cc |= cc::V;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_inc16(&mut self, val: u16) -> u16 {
        let res = val.wrapping_add(1);
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (res & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
        if val == 0x7FFF {
            self.cc |= cc::V;
        }
        res
    }

    #[inline]
    pub(crate) fn alu_clr8(&mut self) -> u8 {
        self.cc &= !(cc::N | cc::V | cc::C);
        self.cc |= cc::Z;
        0
    }

    #[inline]
    pub(crate) fn alu_clr16(&mut self) -> u16 {
        self.cc &= !(cc::N | cc::V | cc::C);
        self.cc |= cc::Z;
        0
    }

    #[inline]
    pub(crate) fn alu_daa(&mut self) {
        let msn = self.a & 0xF0;
        let lsn = self.a & 0x0F;
        let mut cf: u8 = 0;
        if lsn > 0x09 || (self.cc & cc::H) != 0 {
            cf |= 0x06;
        }
        if msn > 0x80 && lsn > 0x09 {
            cf |= 0x60;
        }
        if msn > 0x90 || (self.cc & cc::C) != 0 {
            cf |= 0x60;
        }
        let sum = u16::from(self.a) + u16::from(cf);
        self.a = sum as u8;
        self.cc &= !(cc::N | cc::Z | cc::V);
        if (self.a & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if self.a == 0 {
            self.cc |= cc::Z;
        }
        if sum > 0xFF {
            self.cc |= cc::C;
        }
    }

    #[inline]
    pub(crate) fn alu_mul(&mut self) {
        let res = u16::from(self.a) * u16::from(self.b);
        self.set_d(res);
        self.cc &= !(cc::Z | cc::C);
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (res & 0x0080) != 0 {
            self.cc |= cc::C;
        }
    }

    /// HD6309 signed 16x16 -> 32-bit multiply: `Q = (D as i16) * (rhs as i16)`.
    #[inline]
    pub(crate) fn alu_muld(&mut self, rhs: u16) {
        let res = (i32::from(self.d() as i16)).wrapping_mul(i32::from(rhs as i16)) as u32;
        self.set_q(res);
        self.cc &= !(cc::N | cc::Z);
        if (res & 0x8000_0000) != 0 {
            self.cc |= cc::N;
        }
        if res == 0 {
            self.cc |= cc::Z;
        }
    }

    /// HD6309 signed 16/8 divide: `D / (rhs as i8)` -> quotient in `B`, remainder in `A`.
    /// Returns `Err(())` on division by zero so the caller can invoke the `$FFF0` trap.
    pub(crate) fn alu_divd(&mut self, rhs: u8) -> Result<(), ()> {
        if rhs == 0 {
            return Err(());
        }
        let dividend = i32::from(self.d() as i16);
        let divisor = i32::from(rhs as i8);
        let q = dividend / divisor;
        let r = dividend % divisor;

        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if !(-256..=255).contains(&q) {
            // Hard overflow: D unchanged, V set.
            self.cc |= cc::V;
            return Ok(());
        }
        let qb = q as u8;
        let ra = r as u8;
        self.a = ra;
        self.b = qb;
        if (qb & 0x80) != 0 {
            self.cc |= cc::N;
        }
        if qb == 0 {
            self.cc |= cc::Z;
        }
        if !(-128..=127).contains(&q) {
            self.cc |= cc::V;
        }
        if (qb & 0x01) != 0 {
            self.cc |= cc::C;
        }
        Ok(())
    }

    /// HD6309 signed 32/16 divide: `Q / (rhs as i16)` -> quotient in `W`, remainder in `D`.
    /// Returns `Err(())` on division by zero so the caller can invoke the `$FFF0` trap.
    pub(crate) fn alu_divq(&mut self, rhs: u16) -> Result<(), ()> {
        if rhs == 0 {
            return Err(());
        }
        let dividend = i64::from(self.q() as i32);
        let divisor = i64::from(rhs as i16);
        let q = dividend / divisor;
        let r = dividend % divisor;

        self.cc &= !(cc::N | cc::Z | cc::V | cc::C);
        if !(-65536..=65535).contains(&q) {
            // Hard overflow: Q unchanged, V set.
            self.cc |= cc::V;
            return Ok(());
        }
        let qw = q as u16;
        let rd = r as u16;
        self.set_d(rd);
        self.set_w(qw);
        if (qw & 0x8000) != 0 {
            self.cc |= cc::N;
        }
        if qw == 0 {
            self.cc |= cc::Z;
        }
        if !(-32768..=32767).contains(&q) {
            self.cc |= cc::V;
        }
        if (qw & 0x0001) != 0 {
            self.cc |= cc::C;
        }
        Ok(())
    }

    /// Konami 052001 `LMUL`: unsigned 16x16 multiply `X * Y` -> `X` (high 16), `Y` (low 16).
    #[inline]
    pub(crate) fn alu_konami_lmul(&mut self) {
        let res = u32::from(self.x) * u32::from(self.y);
        self.x = (res >> 16) as u16;
        self.y = res as u16;
        self.cc &= !(cc::Z | cc::C);
        if res == 0 {
            self.cc |= cc::Z;
        }
        if (res & 0x8000) != 0 {
            self.cc |= cc::C;
        }
    }

    /// Konami 052001 `DIVX`: unsigned 16/8 divide `X / B` -> `X` (quotient), `B` (remainder).
    #[inline]
    pub(crate) fn alu_konami_divx(&mut self) {
        self.cc &= !(cc::Z | cc::C);
        if self.b == 0 {
            self.x = 0xFFFF;
            self.b = 0;
            self.cc |= cc::C;
        } else {
            let divisor = u16::from(self.b);
            let q = self.x / divisor;
            let r = (self.x % divisor) as u8;
            self.x = q;
            self.b = r;
            if q == 0 {
                self.cc |= cc::Z;
            }
            if (q & 0x0080) != 0 {
                self.cc |= cc::C;
            }
        }
    }

    /// Evaluate standard 6809/6309/Konami branch condition code `cond & 0x0F`.
    #[inline]
    pub(crate) fn eval_branch(&self, cond: u8) -> bool {
        let c = (self.cc & cc::C) != 0;
        let v = (self.cc & cc::V) != 0;
        let z = (self.cc & cc::Z) != 0;
        let n = (self.cc & cc::N) != 0;
        match cond & 0x0F {
            0x0 => true,         // BRA
            0x1 => false,        // BRN
            0x2 => !(c || z),    // BHI
            0x3 => c || z,       // BLS
            0x4 => !c,           // BHS / BCC
            0x5 => c,            // BLO / BCS
            0x6 => !z,           // BNE
            0x7 => z,            // BEQ
            0x8 => !v,           // BVC
            0x9 => v,            // BVS
            0xA => !n,           // BPL
            0xB => n,            // BMI
            0xC => n == v,       // BGE
            0xD => n != v,       // BLT
            0xE => !z && n == v, // BGT
            _ => z || n != v,    // BLE
        }
    }
}
