//! COP1, the floating-point unit (manual chapter 6 and appendix B).
//!
//! Arithmetic is IEEE 754 with all four rounding modes: the host computes the
//! round-to-nearest result and its exact error, and a directed mode steps one unit when the
//! error points away from the result. Results that are NaN become the MIPS default quiet NaN
//! (`0x7FBF_FFFF`, `0x7FF7_FFFF_FFFF_FFFF`), in which a set top fraction bit means signalling.
//! Denormal results are kept, or flushed to zero when `FS` is set.

use crate::cop0::sext32;
use crate::{Bus, Mips3, exc, status};

/// `FCR31` fields.
mod fcr {
    pub const RM: u32 = 3;
    pub const FLAG_SHIFT: u32 = 2;
    pub const ENABLE_SHIFT: u32 = 7;
    pub const CAUSE_SHIFT: u32 = 12;
    pub const C: u32 = 1 << 23;
    pub const FS: u32 = 1 << 24;
    /// Cause bit `E`, unimplemented operation (always enabled).
    pub const CAUSE_E: u32 = 1 << 17;
    /// Bits `CTC1` can write.
    pub const WRITABLE: u32 = 0x0183_FFFF;
}

/// Exception flags, as in the flag, enable and cause fields (bit 0 = inexact).
mod flag {
    pub const I: u32 = 1;
    pub const U: u32 = 2;
    pub const O: u32 = 4;
    pub const Z: u32 = 8;
    pub const V: u32 = 16;
}

const NAN_S: u32 = 0x7FBF_FFFF;
const NAN_D: u64 = 0x7FF7_FFFF_FFFF_FFFF;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Round {
    Nearest,
    Zero,
    Up,
    Down,
}

impl Round {
    const fn from_bits(rm: u32) -> Self {
        match rm & 3 {
            0 => Self::Nearest,
            1 => Self::Zero,
            2 => Self::Up,
            _ => Self::Down,
        }
    }
}

const fn is_snan_s(v: u32) -> bool {
    v & 0x7F80_0000 == 0x7F80_0000 && v & 0x007F_FFFF != 0 && v & 0x0040_0000 != 0
}

const fn is_snan_d(v: u64) -> bool {
    v & 0x7FF0_0000_0000_0000 == 0x7FF0_0000_0000_0000
        && v & 0x000F_FFFF_FFFF_FFFF != 0
        && v & 0x0008_0000_0000_0000 != 0
}

/// One unit in the last place toward `+inf` (`up`) or `-inf`.
fn step_f64(x: f64, up: bool) -> f64 {
    if x.is_nan() || (x.is_infinite() && (x > 0.0) == up) {
        return x;
    }
    if x == 0.0 {
        let tiny = f64::from_bits(1);
        return if up { tiny } else { -tiny };
    }
    let b = x.to_bits();
    let away = (x > 0.0) == up;
    f64::from_bits(if away { b + 1 } else { b - 1 })
}

fn step_f32(x: f32, up: bool) -> f32 {
    if x.is_nan() || (x.is_infinite() && (x > 0.0) == up) {
        return x;
    }
    if x == 0.0 {
        let tiny = f32::from_bits(1);
        return if up { tiny } else { -tiny };
    }
    let b = x.to_bits();
    let away = (x > 0.0) == up;
    f32::from_bits(if away { b + 1 } else { b - 1 })
}

/// Applies a directed rounding mode to a round-to-nearest result whose exact value is
/// `r + err` (only the sign of `err` matters).
fn direct_f64(r: f64, err: f64, mode: Round) -> f64 {
    if err == 0.0 || !r.is_finite() {
        return r;
    }
    match mode {
        Round::Nearest => r,
        Round::Up => {
            if err > 0.0 {
                step_f64(r, true)
            } else {
                r
            }
        }
        Round::Down => {
            if err < 0.0 {
                step_f64(r, false)
            } else {
                r
            }
        }
        Round::Zero => {
            if (err > 0.0) != (r > 0.0) && r != 0.0 {
                step_f64(r, r < 0.0)
            } else {
                r
            }
        }
    }
}

fn direct_f32(r: f32, err: f64, mode: Round) -> f32 {
    if err == 0.0 || !r.is_finite() {
        return r;
    }
    match mode {
        Round::Nearest => r,
        Round::Up => {
            if err > 0.0 {
                step_f32(r, true)
            } else {
                r
            }
        }
        Round::Down => {
            if err < 0.0 {
                step_f32(r, false)
            } else {
                r
            }
        }
        Round::Zero => {
            if (err > 0.0) != (r > 0.0) && r != 0.0 {
                step_f32(r, r < 0.0)
            } else {
                r
            }
        }
    }
}

/// A double-precision operation's round-to-nearest result and the sign-bearing error to the
/// exact result (zero when exact).
fn op_f64(funct: u32, a: f64, b: f64) -> (f64, f64) {
    match funct {
        0 => {
            let s = a + b;
            let bb = s - a;
            let err = (a - (s - bb)) + (b - bb);
            (s, if s.is_finite() { err } else { 0.0 })
        }
        1 => {
            let s = a - b;
            let bb = s - a;
            let err = (a - (s - bb)) + (-b - bb);
            (s, if s.is_finite() { err } else { 0.0 })
        }
        2 => {
            let p = a * b;
            (p, if p.is_finite() { a.mul_add(b, -p) } else { 0.0 })
        }
        3 => {
            let q = a / b;
            // a - q*b has the sign of the error times the sign of b.
            let r = if q.is_finite() && b != 0.0 { (-q).mul_add(b, a) } else { 0.0 };
            (q, if b < 0.0 { -r } else { r })
        }
        _ => {
            let s = a.sqrt();
            let r = if s.is_finite() && s > 0.0 { (-s).mul_add(s, a) } else { 0.0 };
            (s, r)
        }
    }
}

impl Mips3 {
    #[inline]
    fn fr(&self) -> bool {
        self.cp0.status & status::FR != 0
    }

    pub(crate) fn fpr_w(&self, n: usize) -> u32 {
        if self.fr() || n & 1 == 0 { self.fpr[n] as u32 } else { (self.fpr[n & !1] >> 32) as u32 }
    }

    pub(crate) fn set_fpr_w(&mut self, n: usize, v: u32) {
        if self.fr() || n & 1 == 0 {
            self.fpr[n] = (self.fpr[n] & !0xFFFF_FFFF) | u64::from(v);
        } else {
            let e = n & !1;
            self.fpr[e] = (self.fpr[e] & 0xFFFF_FFFF) | (u64::from(v) << 32);
        }
    }

    pub(crate) fn fpr_d(&self, n: usize) -> u64 {
        if self.fr() { self.fpr[n] } else { self.fpr[n & !1] }
    }

    pub(crate) fn set_fpr_d(&mut self, n: usize, v: u64) {
        if self.fr() {
            self.fpr[n] = v;
        } else {
            self.fpr[n & !1] = v;
        }
    }

    #[inline(always)]
    fn cu1(&mut self) -> bool {
        if self.cp0.status & status::CU1 == 0 {
            self.cop_unusable(1);
            return false;
        }
        true
    }

    pub(crate) fn lwc1<B: Bus>(&mut self, bus: &mut B, op: u32) {
        if !self.cu1() {
            return;
        }
        if let Some(p) = self.data_addr::<false>(op, 3) {
            let v = bus.read_u32(p);
            self.set_fpr_w(((op >> 16) & 31) as usize, v);
        }
    }

    pub(crate) fn ldc1<B: Bus>(&mut self, bus: &mut B, op: u32) {
        if !self.cu1() {
            return;
        }
        if let Some(p) = self.data_addr::<false>(op, 7) {
            let v = bus.read_u64(p);
            self.set_fpr_d(((op >> 16) & 31) as usize, v);
        }
    }

    pub(crate) fn swc1<B: Bus>(&mut self, bus: &mut B, op: u32) {
        if !self.cu1() {
            return;
        }
        let v = self.fpr_w(((op >> 16) & 31) as usize);
        if let Some(p) = self.data_addr::<true>(op, 3) {
            bus.write_u32(p, v);
        }
    }

    pub(crate) fn sdc1<B: Bus>(&mut self, bus: &mut B, op: u32) {
        if !self.cu1() {
            return;
        }
        let v = self.fpr_d(((op >> 16) & 31) as usize);
        if let Some(p) = self.data_addr::<true>(op, 7) {
            bus.write_u64(p, v);
        }
    }

    /// Records the exception flags of an operation; returns `false` (and takes the
    /// floating-point exception) when one of them is enabled, so the result is not written.
    fn fpu_flags(&mut self, flags: u32) -> bool {
        let enables = (self.fcr31 >> fcr::ENABLE_SHIFT) & 0x1F;
        self.fcr31 = (self.fcr31 & !(0x3F << fcr::CAUSE_SHIFT)) | (flags << fcr::CAUSE_SHIFT);
        if flags & enables != 0 {
            self.exception(exc::FPE);
            return false;
        }
        self.fcr31 |= flags << fcr::FLAG_SHIFT;
        true
    }

    fn round_mode(&self) -> Round {
        Round::from_bits(self.fcr31 & fcr::RM)
    }

    /// Charges an FPU operation's latency beyond its issue cycle (table 6.14).
    #[inline]
    fn fpu_cycles(&mut self, n: u8) {
        self.cycles += u64::from(n.saturating_sub(1));
    }

    pub(crate) fn exec_cop1(&mut self, op: u32) {
        if !self.cu1() {
            return;
        }
        let fmt = (op >> 21) & 31;
        let ft = ((op >> 16) & 31) as usize;
        let fs = ((op >> 11) & 31) as usize;
        let rt = ft;
        match fmt {
            0 => {
                self.fpu_cycles(2);
                self.r[rt] = sext32(u64::from(self.fpr_w(fs)));
            }
            1 => {
                self.fpu_cycles(2);
                self.r[rt] = self.fpr_d(fs);
            }
            2 => {
                self.fpu_cycles(2);
                let v = match fs {
                    0 => self.config.model.prid(),
                    31 => self.fcr31,
                    _ => 0,
                };
                self.r[rt] = sext32(u64::from(v));
            }
            4 => {
                self.fpu_cycles(2);
                let v = self.r[rt] as u32;
                self.set_fpr_w(fs, v);
            }
            5 => {
                self.fpu_cycles(2);
                let v = self.r[rt];
                self.set_fpr_d(fs, v);
            }
            6 => {
                self.fpu_cycles(3);
                if fs == 31 {
                    self.fcr31 = self.r[rt] as u32 & fcr::WRITABLE;
                    let cause = (self.fcr31 >> fcr::CAUSE_SHIFT) & 0x3F;
                    let enables = ((self.fcr31 >> fcr::ENABLE_SHIFT) & 0x1F)
                        | (fcr::CAUSE_E >> fcr::CAUSE_SHIFT);
                    if cause & enables != 0 {
                        self.exception(exc::FPE);
                    }
                }
            }
            8 => {
                let c = self.fcr31 & fcr::C != 0;
                let taken = match (op >> 16) & 3 {
                    0 | 2 => !c,
                    _ => c,
                };
                let imm = (op as u16 as i16 as i64 as u64) << 2;
                if taken {
                    self.npc = self.pc.wrapping_add(imm);
                    self.next_delay = true;
                } else if (op >> 17) & 1 != 0 {
                    // Likely: the delay slot is skipped.
                    self.pc = self.npc;
                    self.npc = self.npc.wrapping_add(4);
                } else {
                    self.next_delay = true;
                }
            }
            16 => self.fpu_single(op),
            17 => self.fpu_double(op),
            20 | 21 => self.fpu_fixed(op, fmt == 21),
            _ => self.reserved(),
        }
    }

    fn fpu_single(&mut self, op: u32) {
        let ft = ((op >> 16) & 31) as usize;
        let fs = ((op >> 11) & 31) as usize;
        let fd = ((op >> 6) & 31) as usize;
        let funct = op & 0x3F;
        let ab = self.fpr_w(fs);
        let bb = self.fpr_w(ft);
        let a = f32::from_bits(ab);
        let b = f32::from_bits(bb);
        let mode = self.round_mode();
        match funct {
            0..=4 => {
                let lat = match funct {
                    0 | 1 => 4,
                    2 => self.config.model.fmul_cycles()[0],
                    3 => 32,
                    _ => 31,
                };
                self.fpu_cycles(lat);
                let mut fl = 0;
                if is_snan_s(ab) || (funct != 4 && is_snan_s(bb)) {
                    fl |= flag::V;
                }
                // Single precision through double: one rounding of an at most once-rounded
                // value, exact enough for every operation here (53 >= 2 * 24 + 2).
                let (x, e) = op_f64(funct, f64::from(a), f64::from(b));
                let mut r = x as f32;
                let err = (x - f64::from(r)) + e;
                if r.is_nan() {
                    if !a.is_nan() && !(funct != 4 && b.is_nan()) {
                        fl |= flag::V;
                    }
                    self.single_result(fd, NAN_S, fl);
                    return;
                }
                if funct == 3 && b == 0.0 && a.is_finite() {
                    fl |= flag::Z;
                }
                r = direct_f32(r, err, mode);
                if err != 0.0 {
                    fl |= flag::I;
                }
                if r.is_infinite()
                    && a.is_finite()
                    && (funct == 4 || b.is_finite())
                    && fl & flag::Z == 0
                {
                    fl |= flag::O | flag::I;
                    r = overflow_f32(r, mode);
                }
                let bits = self.flush_s(r.to_bits(), err != 0.0, &mut fl);
                self.single_result(fd, bits, fl);
            }
            5 => self.single_move(fd, ab & 0x7FFF_FFFF),
            6 => self.single_move(fd, ab),
            7 => self.single_move(fd, ab ^ 0x8000_0000),
            8..=15 => {
                self.fpu_cycles(4);
                let m = fixed_mode(funct, mode);
                self.convert_to_fixed(fd, f64::from(a), is_snan_s(ab), m, funct < 12);
            }
            33 => {
                self.fpu_cycles(2);
                let mut fl = 0;
                let bits = if a.is_nan() {
                    if is_snan_s(ab) {
                        fl |= flag::V;
                    }
                    NAN_D
                } else {
                    f64::from(a).to_bits()
                };
                if self.fpu_flags(fl) {
                    self.set_fpr_d(fd, bits);
                }
            }
            36 | 37 => {
                self.fpu_cycles(4);
                self.convert_to_fixed(fd, f64::from(a), is_snan_s(ab), mode, funct == 37);
            }
            48..=63 => {
                self.fpu_cycles(3);
                let un = a.is_nan() || b.is_nan();
                let snan = is_snan_s(ab) || is_snan_s(bb);
                self.compare(funct, un, snan, !un && a == b, !un && a < b);
            }
            _ => self.reserved(),
        }
    }

    fn fpu_double(&mut self, op: u32) {
        let ft = ((op >> 16) & 31) as usize;
        let fs = ((op >> 11) & 31) as usize;
        let fd = ((op >> 6) & 31) as usize;
        let funct = op & 0x3F;
        let ab = self.fpr_d(fs);
        let bb = self.fpr_d(ft);
        let a = f64::from_bits(ab);
        let b = f64::from_bits(bb);
        let mode = self.round_mode();
        match funct {
            0..=4 => {
                let lat = match funct {
                    0 | 1 => 4,
                    2 => self.config.model.fmul_cycles()[1],
                    3 => 61,
                    _ => 60,
                };
                self.fpu_cycles(lat);
                let mut fl = 0;
                if is_snan_d(ab) || (funct != 4 && is_snan_d(bb)) {
                    fl |= flag::V;
                }
                let (mut r, err) = op_f64(funct, a, b);
                if r.is_nan() {
                    if !a.is_nan() && !(funct != 4 && b.is_nan()) {
                        fl |= flag::V;
                    }
                    self.double_result(fd, NAN_D, fl);
                    return;
                }
                if funct == 3 && b == 0.0 && a.is_finite() {
                    fl |= flag::Z;
                }
                r = direct_f64(r, err, mode);
                if err != 0.0 {
                    fl |= flag::I;
                }
                if r.is_infinite()
                    && a.is_finite()
                    && (funct == 4 || b.is_finite())
                    && fl & flag::Z == 0
                {
                    fl |= flag::O | flag::I;
                    r = overflow_f64(r, mode);
                }
                let bits = self.flush_d(r.to_bits(), err != 0.0, &mut fl);
                self.double_result(fd, bits, fl);
            }
            5 => self.double_move(fd, ab & 0x7FFF_FFFF_FFFF_FFFF),
            6 => self.double_move(fd, ab),
            7 => self.double_move(fd, ab ^ 0x8000_0000_0000_0000),
            8..=15 => {
                self.fpu_cycles(4);
                let m = fixed_mode(funct, mode);
                self.convert_to_fixed(fd, a, is_snan_d(ab), m, funct < 12);
            }
            32 => {
                self.fpu_cycles(4);
                let mut fl = 0;
                if a.is_nan() {
                    if is_snan_d(ab) {
                        fl |= flag::V;
                    }
                    self.single_result(fd, NAN_S, fl);
                    return;
                }
                let mut r = a as f32;
                let err = a - f64::from(r);
                r = direct_f32(r, err, mode);
                if err != 0.0 {
                    fl |= flag::I;
                }
                if r.is_infinite() && a.is_finite() {
                    fl |= flag::O | flag::I;
                    r = overflow_f32(r, mode);
                }
                let bits = self.flush_s(r.to_bits(), err != 0.0, &mut fl);
                self.single_result(fd, bits, fl);
            }
            36 | 37 => {
                self.fpu_cycles(4);
                self.convert_to_fixed(fd, a, is_snan_d(ab), mode, funct == 37);
            }
            48..=63 => {
                self.fpu_cycles(3);
                let un = a.is_nan() || b.is_nan();
                let snan = is_snan_d(ab) || is_snan_d(bb);
                self.compare(funct, un, snan, !un && a == b, !un && a < b);
            }
            _ => self.reserved(),
        }
    }

    /// `CVT.S` and `CVT.D` from a word (`W`) or long (`L`) in `fs`.
    fn fpu_fixed(&mut self, op: u32, long: bool) {
        let fs = ((op >> 11) & 31) as usize;
        let fd = ((op >> 6) & 31) as usize;
        let funct = op & 0x3F;
        let v: i64 = if long { self.fpr_d(fs) as i64 } else { i64::from(self.fpr_w(fs) as i32) };
        let mode = self.round_mode();
        self.fpu_cycles(6);
        match funct {
            32 => {
                let r = v as f32;
                let err = (i128::from(v) - r as i128) as f64;
                let r = direct_f32(r, err, mode);
                let fl = if err != 0.0 { flag::I } else { 0 };
                self.single_result(fd, r.to_bits(), fl);
            }
            33 => {
                let r = v as f64;
                let err = (i128::from(v) - r as i128) as f64;
                let r = direct_f64(r, err, mode);
                let fl = if err != 0.0 { flag::I } else { 0 };
                self.double_result(fd, r.to_bits(), fl);
            }
            _ => self.reserved(),
        }
    }

    fn single_move(&mut self, fd: usize, bits: u32) {
        self.set_fpr_w(fd, bits);
    }

    fn double_move(&mut self, fd: usize, bits: u64) {
        self.set_fpr_d(fd, bits);
    }

    fn single_result(&mut self, fd: usize, bits: u32, fl: u32) {
        if self.fpu_flags(fl) {
            self.set_fpr_w(fd, bits);
        }
    }

    fn double_result(&mut self, fd: usize, bits: u64, fl: u32) {
        if self.fpu_flags(fl) {
            self.set_fpr_d(fd, bits);
        }
    }

    /// Underflow and the `FS` flush of a single result.
    fn flush_s(&self, bits: u32, inexact: bool, fl: &mut u32) -> u32 {
        let tiny = bits & 0x7F80_0000 == 0 && bits & 0x007F_FFFF != 0;
        if tiny || (bits & 0x7FFF_FFFF == 0 && inexact) {
            if inexact {
                *fl |= flag::U;
            }
            if self.fcr31 & fcr::FS != 0 && tiny {
                *fl |= flag::U | flag::I;
                return bits & 0x8000_0000;
            }
        }
        bits
    }

    fn flush_d(&self, bits: u64, inexact: bool, fl: &mut u32) -> u64 {
        let tiny = bits & 0x7FF0_0000_0000_0000 == 0 && bits & 0x000F_FFFF_FFFF_FFFF != 0;
        if tiny || (bits & 0x7FFF_FFFF_FFFF_FFFF == 0 && inexact) {
            if inexact {
                *fl |= flag::U;
            }
            if self.fcr31 & fcr::FS != 0 && tiny {
                *fl |= flag::U | flag::I;
                return bits & 0x8000_0000_0000_0000;
            }
        }
        bits
    }

    /// Converts to a word or long in rounding mode `m`; a NaN or out-of-range value gives the
    /// largest positive integer and the invalid flag.
    fn convert_to_fixed(&mut self, fd: usize, x: f64, snan: bool, m: Round, long: bool) {
        let r = match m {
            Round::Nearest => x.round_ties_even(),
            Round::Zero => x.trunc(),
            Round::Up => x.ceil(),
            Round::Down => x.floor(),
        };
        let (lo, hi) = if long {
            (-9_223_372_036_854_775_808.0, 9_223_372_036_854_775_808.0)
        } else {
            (-2_147_483_648.0, 2_147_483_648.0)
        };
        let mut fl = if snan { flag::V } else { 0 };
        let out_of_range = x.is_nan() || r < lo || r >= hi;
        let v: i64 = if out_of_range {
            fl |= flag::V;
            if long { i64::MAX } else { i64::from(i32::MAX) }
        } else {
            if r != x {
                fl |= flag::I;
            }
            r as i64
        };
        if !self.fpu_flags(fl) {
            return;
        }
        if long {
            self.set_fpr_d(fd, v as u64);
        } else {
            self.set_fpr_w(fd, v as u32);
        }
    }

    /// `C.cond.fmt`: bit 0 unordered, bit 1 equal, bit 2 less, bit 3 signal on unordered.
    fn compare(&mut self, funct: u32, un: bool, snan: bool, eq: bool, lt: bool) {
        let cond = funct & 15;
        let c = (un && cond & 1 != 0) || (eq && cond & 2 != 0) || (lt && cond & 4 != 0);
        let fl = if snan || (un && cond & 8 != 0) { flag::V } else { 0 };
        if !self.fpu_flags(fl) {
            return;
        }
        if c {
            self.fcr31 |= fcr::C;
        } else {
            self.fcr31 &= !fcr::C;
        }
    }
}

/// The rounding mode of `ROUND`/`TRUNC`/`CEIL`/`FLOOR` (`funct` 8..=15).
const fn fixed_mode(funct: u32, _mode: Round) -> Round {
    match funct & 3 {
        0 => Round::Nearest,
        1 => Round::Zero,
        2 => Round::Up,
        _ => Round::Down,
    }
}

/// An overflowed result: infinity, or the largest finite value where the mode rounds toward it.
fn overflow_f32(r: f32, mode: Round) -> f32 {
    let neg = r < 0.0;
    match (mode, neg) {
        (Round::Zero, _) | (Round::Up, true) | (Round::Down, false) => {
            if neg {
                -f32::MAX
            } else {
                f32::MAX
            }
        }
        _ => r,
    }
}

fn overflow_f64(r: f64, mode: Round) -> f64 {
    let neg = r < 0.0;
    match (mode, neg) {
        (Round::Zero, _) | (Round::Up, true) | (Round::Down, false) => {
            if neg {
                -f64::MAX
            } else {
                f64::MAX
            }
        }
        _ => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directed_rounding_steps_one_unit_toward_the_mode() {
        let (r, e) = op_f64(3, 1.0, 3.0);
        assert!(e != 0.0);
        let up = direct_f64(r, e, Round::Up);
        let down = direct_f64(r, e, Round::Down);
        assert!(up > down);
        assert_eq!(up.to_bits() - down.to_bits(), 1);
        assert_eq!(direct_f64(r, e, Round::Zero), down);
    }
}
