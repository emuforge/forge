//! Computational units (ALU, MAC, Barrel Shifter) and condition evaluator for [`Adsp21xx`].

use crate::{Adsp21xx, astat, mstat};

impl Adsp21xx {
    /// Evaluate a 4-bit `IF cond` condition code (`0x0..=0xF`).
    ///
    /// Note: code `0xE` (`NOT CE`) decrements `CNTR` as a side effect per ADSP-2100 hardware.
    #[inline]
    pub(crate) fn eval_cond(&mut self, cond: u8) -> bool {
        let a = self.astat;
        let az = (a & astat::AZ) != 0;
        let an = (a & astat::AN) != 0;
        let av = (a & astat::AV) != 0;
        let ac = (a & astat::AC) != 0;
        let as_flag = (a & astat::AS) != 0;
        let mv = (a & astat::MV) != 0;
        match cond & 0xF {
            0x0 => az,                 // EQ
            0x1 => !az,                // NE
            0x2 => !((an ^ av) || az), // GT
            0x3 => (an ^ av) || az,    // LE
            0x4 => an ^ av,            // LT
            0x5 => !(an ^ av),         // GE
            0x6 => av,                 // AV
            0x7 => !av,                // NOT AV
            0x8 => ac,                 // AC
            0x9 => !ac,                // NOT AC
            0xA => as_flag,            // NEG (AS)
            0xB => !as_flag,           // POS (NOT AS)
            0xC => mv,                 // MV
            0xD => !mv,                // NOT MV
            0xE => {
                // NOT CE: true if CNTR != 1; always decrements CNTR (14-bit).
                let expired = self.cntr == 1;
                self.cntr = self.cntr.wrapping_sub(1) & 0x3FFF;
                !expired
            }
            _ => true, // TRUE
        }
    }

    /// Evaluate a 4-bit `DO ... UNTIL term` termination condition (`!eval_cond(term)`).
    #[inline]
    pub(crate) fn eval_term(&mut self, term: u8) -> bool {
        !self.eval_cond(term)
    }

    /// Read ALU `Xop` (3-bit) from the active register bank.
    #[inline]
    pub(crate) fn read_alu_x(&self, xop: u8) -> u16 {
        let r = self.regs();
        match xop & 7 {
            0 => r.ax0,
            1 => r.ax1,
            2 => r.ar,
            3 => r.mr0,
            4 => r.mr1,
            5 => i16::from(r.mr2 as i8) as u16,
            6 => r.sr0,
            _ => r.sr1,
        }
    }

    /// Read ALU `Yop` (2-bit) from the active register bank.
    #[inline]
    pub(crate) fn read_alu_y(&self, yop: u8) -> u16 {
        let r = self.regs();
        match yop & 3 {
            0 => r.ay0,
            1 => r.ay1,
            2 => r.af,
            _ => 0,
        }
    }

    /// Read MAC `Xop` (3-bit) from the active register bank.
    #[inline]
    fn read_mac_x(&self, xop: u8) -> u16 {
        let r = self.regs();
        match xop & 7 {
            0 => r.mx0,
            1 => r.mx1,
            2 => r.ar,
            3 => r.mr0,
            4 => r.mr1,
            5 => i16::from(r.mr2 as i8) as u16,
            6 => r.sr0,
            _ => r.sr1,
        }
    }

    /// Read MAC `Yop` (2-bit) from the active register bank.
    #[inline]
    fn read_mac_y(&self, yop: u8) -> u16 {
        let r = self.regs();
        match yop & 3 {
            0 => r.my0,
            1 => r.my1,
            2 => r.mf,
            _ => 0,
        }
    }

    /// Read Shifter `Xop` (3-bit) from the active register bank.
    #[inline]
    fn read_shift_x(&self, xop: u8) -> u16 {
        let r = self.regs();
        match xop & 7 {
            0 => r.si,
            1 => 0,
            2 => r.ar,
            3 => r.mr0,
            4 => r.mr1,
            5 => i16::from(r.mr2 as i8) as u16,
            6 => r.sr0,
            _ => r.sr1,
        }
    }

    /// Execute an ALU or MAC operation given `z_fb` (`false` = `AR`/`MR`, `true` = `AF`/`MF`),
    /// 5-bit `amf`, 2-bit `yop`, and 3-bit `xop`.
    #[inline]
    pub(crate) fn exec_alu_mac(&mut self, z_fb: bool, amf: u8, yop: u8, xop: u8) {
        if amf == 0 {
            return;
        }
        if amf >= 0x10 {
            self.exec_alu(z_fb, amf, yop, xop);
        } else {
            self.exec_mac(z_fb, amf, yop, xop);
        }
    }

    /// Execute an ALU operation (`amf` in `0x10..=0x1F`).
    fn exec_alu(&mut self, z_fb: bool, amf: u8, yop: u8, xop: u8) {
        let x = self.read_alu_x(xop);
        let y = self.read_alu_y(yop);
        let c_in = u32::from((self.astat & astat::AC) != 0);

        let mut new_as = (self.astat & astat::AS) != 0;
        let (res, carry, ovf) = match amf {
            0x10 => (y, false, false), // PASS Y
            0x11 => {
                // Y + 1
                let sum = u32::from(y) + 1;
                let r = sum as u16;
                (r, sum > 0xFFFF, y == 0x7FFF)
            }
            0x12 => {
                // X + Y + C
                let sum = u32::from(x) + u32::from(y) + c_in;
                let r = sum as u16;
                let v = (((x ^ r) & (y ^ r)) & 0x8000) != 0;
                (r, sum > 0xFFFF, v)
            }
            0x13 => {
                // X + Y (PASS X when yop == 3)
                let sum = u32::from(x) + u32::from(y);
                let r = sum as u16;
                let v = (((x ^ r) & (y ^ r)) & 0x8000) != 0;
                (r, sum > 0xFFFF, v)
            }
            0x14 => (!y, false, false), // NOT Y
            0x15 => {
                // -Y (0 - Y = 0 + !Y + 1)
                let sum = u32::from(!y) + 1;
                let r = sum as u16;
                (r, sum > 0xFFFF, y == 0x8000)
            }
            0x16 => {
                // X - Y + C - 1 = X + !Y + C
                let ny = !y;
                let sum = u32::from(x) + u32::from(ny) + c_in;
                let r = sum as u16;
                let v = (((x ^ r) & (ny ^ r)) & 0x8000) != 0;
                (r, sum > 0xFFFF, v)
            }
            0x17 => {
                // X - Y = X + !Y + 1
                let ny = !y;
                let sum = u32::from(x) + u32::from(ny) + 1;
                let r = sum as u16;
                let v = (((x ^ r) & (ny ^ r)) & 0x8000) != 0;
                (r, sum > 0xFFFF, v)
            }
            0x18 => {
                // Y - 1 = Y + 0xFFFF
                let sum = u32::from(y) + 0xFFFF;
                let r = sum as u16;
                (r, sum > 0xFFFF, y == 0x8000)
            }
            0x19 => {
                // Y - X = Y + !X + 1
                let nx = !x;
                let sum = u32::from(y) + u32::from(nx) + 1;
                let r = sum as u16;
                let v = (((y ^ r) & (nx ^ r)) & 0x8000) != 0;
                (r, sum > 0xFFFF, v)
            }
            0x1A => {
                // Y - X + C - 1 = Y + !X + C
                let nx = !x;
                let sum = u32::from(y) + u32::from(nx) + c_in;
                let r = sum as u16;
                let v = (((y ^ r) & (nx ^ r)) & 0x8000) != 0;
                (r, sum > 0xFFFF, v)
            }
            0x1B => (!x, false, false),    // NOT X
            0x1C => (x & y, false, false), // X AND Y
            0x1D => (x | y, false, false), // X OR Y
            0x1E => (x ^ y, false, false), // X XOR Y
            _ => {
                // 0x1F: ABS X
                let neg = (x & 0x8000) != 0;
                new_as = neg;
                if x == 0x8000 {
                    (0x8000, false, true)
                } else if neg {
                    (0u16.wrapping_sub(x), false, false)
                } else {
                    (x, false, false)
                }
            }
        };

        let az = res == 0;
        let an = (res & 0x8000) != 0;
        let av_latch = (self.mstat & mstat::AV_LATCH) != 0;
        let av = if av_latch { ((self.astat & astat::AV) != 0) || ovf } else { ovf };

        let mut a = self.astat & !(astat::AZ | astat::AN | astat::AV | astat::AC | astat::AS);
        if az {
            a |= astat::AZ;
        }
        if an {
            a |= astat::AN;
        }
        if av {
            a |= astat::AV;
        }
        if carry {
            a |= astat::AC;
        }
        if new_as {
            a |= astat::AS;
        }
        self.astat = a;

        // Saturate AR if MSTAT.AR_SAT is enabled and overflow occurred.
        let stored = if !z_fb && ovf && (self.mstat & mstat::AR_SAT) != 0 {
            if an { 0x7FFF } else { 0x8000 }
        } else {
            res
        };

        if z_fb {
            self.regs_mut().af = stored;
        } else {
            self.regs_mut().ar = stored;
        }
    }

    /// Execute `DIVS Y, X` (signed division step 0).
    pub(crate) fn exec_divs(&mut self, yop: u8, xop: u8) {
        let x = self.read_alu_x(xop);
        let y = self.read_alu_y(yop);
        let aq = ((y ^ x) & 0x8000) != 0;
        let ay0 = self.regs().ay0;
        let new_af = (y << 1) | ((ay0 >> 15) & 1);
        let new_ay0 = (ay0 << 1) | u16::from(aq);

        let r = self.regs_mut();
        r.af = new_af;
        r.ay0 = new_ay0;
        if aq {
            self.astat |= astat::AQ;
        } else {
            self.astat &= !astat::AQ;
        }
    }

    /// Execute `DIVQ X` (non-restoring division quotient iteration).
    pub(crate) fn exec_divq(&mut self, xop: u8) {
        let x = self.read_alu_x(xop);
        let af = self.regs().af;
        let ay0 = self.regs().ay0;
        let old_aq = (self.astat & astat::AQ) != 0;

        let tmp = if old_aq { af.wrapping_add(x) } else { af.wrapping_sub(x) };
        let new_aq = ((tmp ^ x) & 0x8000) != 0;
        let qbit = u16::from(!new_aq);
        let new_af = (tmp << 1) | ((ay0 >> 15) & 1);
        let new_ay0 = (ay0 << 1) | qbit;

        let r = self.regs_mut();
        r.af = new_af;
        r.ay0 = new_ay0;
        if new_aq {
            self.astat |= astat::AQ;
        } else {
            self.astat &= !astat::AQ;
        }
    }

    /// Execute a MAC operation (`amf` in `0x01..=0x0F`).
    fn exec_mac(&mut self, z_fb: bool, amf: u8, yop: u8, xop: u8) {
        let x_raw = self.read_mac_x(xop);
        let y_raw = if (yop & 3) == 3 {
            // Special Yop == 11 encodings:
            // AMF 0x01 -> MR = 0; AMF 0x02/0x03 -> round MR; AMF 0x04..0x0F -> X * X.
            match amf {
                0x01 => {
                    if z_fb {
                        self.regs_mut().mf = 0;
                    } else {
                        self.regs_mut().set_mr_i64(0);
                    }
                    self.astat &= !astat::MV;
                    return;
                }
                0x02 | 0x03 => 0,
                _ => x_raw,
            }
        } else {
            self.read_mac_y(yop)
        };

        let (x_signed, y_signed) = match amf {
            0x01..=0x04 | 0x08 | 0x0C => (true, true), // SS / RND
            0x05 | 0x09 | 0x0D => (true, false),       // SU
            0x06 | 0x0A | 0x0E => (false, true),       // US
            0x07 | 0x0B | 0x0F => (false, false),      // UU
            _ => (true, true),
        };

        let xv = if x_signed { i64::from(x_raw as i16) } else { i64::from(x_raw) };
        let yv = if y_signed { i64::from(y_raw as i16) } else { i64::from(y_raw) };
        let mut prod = xv.wrapping_mul(yv);

        // Fractional mode (M_MODE == 0) shifts product left by 1 bit.
        if (self.mstat & mstat::M_MODE) == 0 {
            prod = prod.wrapping_shl(1);
        }

        let mr = self.regs().mr_i64();
        let mut acc = match amf {
            0x01 | 0x04..=0x07 => prod,
            0x02 | 0x08..=0x0B => mr.wrapping_add(prod),
            _ => mr.wrapping_sub(prod), // 0x03 | 0x0C..=0x0F
        };

        // Mask to signed 40-bit range.
        acc = (acc << 24) >> 24;

        // Unbiased round-to-nearest-even for RND opcodes (AMF 0x01..=0x03).
        if amf <= 0x03 {
            acc = acc.wrapping_add(0x8000);
            if (acc & 0xFFFF) == 0 {
                acc &= !0x1_0000;
            }
            acc = (acc << 24) >> 24;
        }

        // MV flag: bits 39..=31 are not all identical (sign-extension overflow beyond 32 bits).
        let upper = ((acc as u64) >> 31) & 0x1FF;
        let mv = upper != 0 && upper != 0x1FF;
        if mv {
            self.astat |= astat::MV;
        } else {
            self.astat &= !astat::MV;
        }

        if z_fb {
            self.regs_mut().mf = ((acc as u64) >> 16) as u16;
        } else {
            self.regs_mut().set_mr_i64(acc);
        }
    }

    /// Execute `IF MV SAT MR` (`0x05_0000`): clamp `MR` to signed 32-bit range if `ASTAT.MV == 1`.
    pub(crate) fn exec_sat_mr(&mut self) {
        if (self.astat & astat::MV) != 0 {
            let mr = self.regs().mr_i64();
            let clamped = if mr < 0 { -0x8000_0000i64 } else { 0x7FFF_FFFFi64 };
            self.regs_mut().set_mr_i64(clamped);
        }
    }

    /// Execute a Barrel Shifter operation (`sf` in `0x0..=0xF`, 3-bit `xop`, optional immediate
    /// 8-bit signed exponent `imm_exp` for Type 15; `None` uses `SE`).
    pub(crate) fn exec_shift(&mut self, sf: u8, xop: u8, imm_exp: Option<i8>) {
        let x = self.read_shift_x(xop);
        let se = self.regs().se;

        match sf & 0xF {
            0x0..=0xB => {
                let is_or = (sf & 1) != 0;
                let is_lo = (sf & 2) != 0;
                let is_norm = sf >= 0x8;
                // ASHIFT (0x4..=0x7) and NORM HI (0x8..=0x9) are arithmetic; LSHIFT (0x0..=0x3)
                // and NORM LO (0xA..=0xB) are logical (zero-extended into bits 31..16).
                let is_arith = (0x4..=0x9).contains(&sf);

                let exp = if let Some(e) = imm_exp {
                    i32::from(e)
                } else if is_norm {
                    -i32::from(se)
                } else {
                    i32::from(se)
                };

                let base: u32 = if is_lo {
                    if is_arith { i32::from(x as i16) as u32 } else { u32::from(x) }
                } else {
                    u32::from(x) << 16
                };

                let shifted = if exp == 0 {
                    base
                } else if exp > 0 {
                    if exp >= 32 { 0 } else { base << (exp as u32) }
                } else {
                    let r = (-exp) as u32;
                    if is_arith {
                        if r >= 32 {
                            if (base as i32) < 0 { u32::MAX } else { 0 }
                        } else {
                            ((base as i32) >> r) as u32
                        }
                    } else if r >= 32 {
                        0
                    } else {
                        base >> r
                    }
                };

                let res = if is_or { self.regs().sr_u32() | shifted } else { shifted };
                self.regs_mut().set_sr_u32(res);
            }
            0xC => {
                // SE = EXP X (HI)
                let (exp, sign) = Self::derive_exp_hi(x);
                self.regs_mut().se = exp;
                if sign {
                    self.astat |= astat::SS;
                } else {
                    self.astat &= !astat::SS;
                }
            }
            0xD => {
                // SE = EXP X (HIX)
                if (self.astat & astat::AV) != 0 {
                    self.regs_mut().se = 1;
                    // True sign is opposite of overflowed sign bit.
                    if (x & 0x8000) == 0 {
                        self.astat |= astat::SS;
                    } else {
                        self.astat &= !astat::SS;
                    }
                } else {
                    let (exp, sign) = Self::derive_exp_hi(x);
                    self.regs_mut().se = exp;
                    if sign {
                        self.astat |= astat::SS;
                    } else {
                        self.astat &= !astat::SS;
                    }
                }
            }
            0xE => {
                // SE = EXP X (LO)
                let ss = (self.astat & astat::SS) != 0;
                let xored = if ss { !x } else { x };
                let leading = xored.leading_zeros() as i8;
                let exp = if leading >= 16 { -31 } else { -(15 + leading) };
                self.regs_mut().se = exp;
            }
            _ => {
                // 0xF: SB = EXPADJ X
                let (exp, _) = Self::derive_exp_hi(x);
                let sb = self.regs().sb;
                if exp > sb {
                    self.regs_mut().sb = exp;
                }
            }
        }
    }

    /// Compute redundant sign bits for `EXP X (HI)`: returns `(negative_count, sign_bit)`.
    #[inline]
    fn derive_exp_hi(x: u16) -> (i8, bool) {
        let sign = (x & 0x8000) != 0;
        let norm = if sign { !x } else { x };
        // `norm` has bit 15 == 0; leading_zeros() is in 1..=16.
        // Redundant sign bits = leading_zeros() - 1 (0..=15).
        let redundant = (norm.leading_zeros() - 1) as i8;
        (-redundant, sign)
    }
}
