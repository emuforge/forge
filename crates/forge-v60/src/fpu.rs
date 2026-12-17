//! IEEE-754 single (`S`) and double (`L`) floating-point execution (`0x5F` prefix).

use crate::{Bus, V60, am::Size, preg, psw};

impl V60 {
    /// Execute a `0x5F`-prefixed IEEE-754 floating-point instruction.
    ///
    /// Byte 1 encodes `M1 (bit 7) | M2 (bit 6) | subop (bits 5..=0)`, followed by
    /// `AM1` (`src`) and `AM2` (`dst`).
    pub(crate) fn exec_fpu<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x80) != 0;
        let m2 = (sub & 0x40) != 0;
        let op = sub & 0x3F;

        let (sz1, sz2) = match op {
            0x00..=0x03 | 0x08..=0x0B | 0x20 | 0x21 => (Size::W, Size::W),
            0x04 => (Size::H, Size::W), // SCLF.S: int16 exponent, f32 target
            0x10..=0x13 | 0x18..=0x1B => (Size::L, Size::L),
            0x14 => (Size::H, Size::L), // SCLF.L: int16 exponent, f64 target
            0x22 | 0x24 => (Size::W, Size::L), // CVT.WL (i32->f64), CVT.SL (f32->f64)
            0x23 | 0x25 => (Size::L, Size::W), // CVT.LW (f64->i32), CVT.LS (f64->f32)
            _ => return 4,
        };

        let op1 = self.decode_am(bus, m1, sz1, inst_pc);
        let op2 = self.decode_am(bus, m2, sz2, inst_pc);

        match op {
            // Single-precision (f32)
            0x00 => {
                let s = f32::from_bits(self.read_op(bus, op1, Size::W));
                let d = f32::from_bits(self.read_op(bus, op2, Size::W));
                self.set_fp_cmp_flags(d.partial_cmp(&s));
                8
            }
            0x01 => {
                let s = f32::from_bits(self.read_op(bus, op1, Size::W));
                self.write_op(bus, op2, Size::W, s.to_bits());
                self.set_fp_res_flags_f32(s);
                6
            }
            0x02 => {
                let r = -f32::from_bits(self.read_op(bus, op1, Size::W));
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                6
            }
            0x03 => {
                let r = f32::from_bits(self.read_op(bus, op1, Size::W)).abs();
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                6
            }
            0x04 => {
                let exp = i32::from(self.read_op(bus, op1, Size::H) as i16);
                let d = f32::from_bits(self.read_op(bus, op2, Size::W));
                let r = scale_f32(d, exp);
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                10
            }
            0x08 => {
                let s = f32::from_bits(self.read_op(bus, op1, Size::W));
                let d = f32::from_bits(self.read_op(bus, op2, Size::W));
                let r = d + s;
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                12
            }
            0x09 => {
                let s = f32::from_bits(self.read_op(bus, op1, Size::W));
                let d = f32::from_bits(self.read_op(bus, op2, Size::W));
                let r = d - s;
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                12
            }
            0x0A => {
                let s = f32::from_bits(self.read_op(bus, op1, Size::W));
                let d = f32::from_bits(self.read_op(bus, op2, Size::W));
                let r = d * s;
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                16
            }
            0x0B => {
                let s = f32::from_bits(self.read_op(bus, op1, Size::W));
                let d = f32::from_bits(self.read_op(bus, op2, Size::W));
                let r = d / s;
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                24
            }

            // Double-precision (f64)
            0x10 => {
                let s = f64::from_bits(self.read_op_u64(bus, op1));
                let d = f64::from_bits(self.read_op_u64(bus, op2));
                self.set_fp_cmp_flags(d.partial_cmp(&s));
                10
            }
            0x11 => {
                let s = f64::from_bits(self.read_op_u64(bus, op1));
                self.write_op_u64(bus, op2, s.to_bits());
                self.set_fp_res_flags_f64(s);
                8
            }
            0x12 => {
                let r = -f64::from_bits(self.read_op_u64(bus, op1));
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                8
            }
            0x13 => {
                let r = f64::from_bits(self.read_op_u64(bus, op1)).abs();
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                8
            }
            0x14 => {
                let exp = i32::from(self.read_op(bus, op1, Size::H) as i16);
                let d = f64::from_bits(self.read_op_u64(bus, op2));
                let r = scale_f64(d, exp);
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                14
            }
            0x18 => {
                let s = f64::from_bits(self.read_op_u64(bus, op1));
                let d = f64::from_bits(self.read_op_u64(bus, op2));
                let r = d + s;
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                16
            }
            0x19 => {
                let s = f64::from_bits(self.read_op_u64(bus, op1));
                let d = f64::from_bits(self.read_op_u64(bus, op2));
                let r = d - s;
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                16
            }
            0x1A => {
                let s = f64::from_bits(self.read_op_u64(bus, op1));
                let d = f64::from_bits(self.read_op_u64(bus, op2));
                let r = d * s;
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                22
            }
            0x1B => {
                let s = f64::from_bits(self.read_op_u64(bus, op1));
                let d = f64::from_bits(self.read_op_u64(bus, op2));
                let r = d / s;
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                32
            }

            // Conversions
            0x20 => {
                // CVT.WS: i32 -> f32
                let v = self.read_op(bus, op1, Size::W) as i32;
                let r = v as f32;
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                10
            }
            0x21 => {
                // CVT.SW: f32 -> i32 (using TKCW rounding mode)
                let v = f32::from_bits(self.read_op(bus, op1, Size::W));
                let (r, ov) = self.round_to_i32(f64::from(v));
                self.write_op(bus, op2, Size::W, r as u32);
                self.set_flag(psw::Z, r == 0);
                self.set_flag(psw::S, r < 0);
                self.set_flag(psw::OV, ov);
                self.set_flag(psw::CY, false);
                10
            }
            0x22 => {
                // CVT.WL: i32 -> f64
                let v = self.read_op(bus, op1, Size::W) as i32;
                let r = f64::from(v);
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                10
            }
            0x23 => {
                // CVT.LW: f64 -> i32 (using TKCW rounding mode)
                let v = f64::from_bits(self.read_op_u64(bus, op1));
                let (r, ov) = self.round_to_i32(v);
                self.write_op(bus, op2, Size::W, r as u32);
                self.set_flag(psw::Z, r == 0);
                self.set_flag(psw::S, r < 0);
                self.set_flag(psw::OV, ov);
                self.set_flag(psw::CY, false);
                12
            }
            0x24 => {
                // CVT.SL: f32 -> f64
                let v = f32::from_bits(self.read_op(bus, op1, Size::W));
                let r = f64::from(v);
                self.write_op_u64(bus, op2, r.to_bits());
                self.set_fp_res_flags_f64(r);
                8
            }
            0x25 => {
                // CVT.LS: f64 -> f32
                let v = f64::from_bits(self.read_op_u64(bus, op1));
                let r = v as f32;
                self.write_op(bus, op2, Size::W, r.to_bits());
                self.set_fp_res_flags_f32(r);
                8
            }
            _ => 4,
        }
    }

    fn set_fp_cmp_flags(&mut self, ord: Option<std::cmp::Ordering>) {
        match ord {
            Some(std::cmp::Ordering::Equal) => {
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
            }
            Some(std::cmp::Ordering::Less) => {
                self.set_flag(psw::Z, false);
                self.set_flag(psw::S, true);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, true);
            }
            Some(std::cmp::Ordering::Greater) => {
                self.set_flag(psw::Z, false);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
            }
            None => {
                self.set_flag(psw::Z, false);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, true);
                self.set_flag(psw::CY, false);
            }
        }
    }

    fn set_fp_res_flags_f32(&mut self, v: f32) {
        self.set_flag(psw::Z, v == 0.0);
        self.set_flag(psw::S, v.is_sign_negative() && !v.is_nan());
        self.set_flag(psw::OV, v.is_infinite() || v.is_nan());
        self.set_flag(psw::CY, false);
    }

    fn set_fp_res_flags_f64(&mut self, v: f64) {
        self.set_flag(psw::Z, v == 0.0);
        self.set_flag(psw::S, v.is_sign_negative() && !v.is_nan());
        self.set_flag(psw::OV, v.is_infinite() || v.is_nan());
        self.set_flag(psw::CY, false);
    }

    fn round_to_i32(&self, v: f64) -> (i32, bool) {
        if v.is_nan() {
            return (i32::MIN, true);
        }
        let rounded = match self.preg[preg::TKCW] & 0x3 {
            0 => v.round_ties_even(),
            1 => v.ceil(),
            2 => v.floor(),
            _ => v.trunc(),
        };
        if rounded > f64::from(i32::MAX) {
            (i32::MAX, true)
        } else if rounded < f64::from(i32::MIN) {
            (i32::MIN, true)
        } else {
            (rounded as i32, false)
        }
    }
}

fn scale_f32(v: f32, exp: i32) -> f32 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let clamped = exp.clamp(-256, 256);
    f64::from(v) as f32 * (2.0_f64.powi(clamped) as f32)
}

fn scale_f64(v: f64, exp: i32) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let clamped = exp.clamp(-2044, 2044);
    if (-1022..=1023).contains(&clamped) {
        v * 2.0_f64.powi(clamped)
    } else {
        let half = clamped / 2;
        (v * 2.0_f64.powi(half)) * 2.0_f64.powi(clamped - half)
    }
}
