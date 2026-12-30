//! SH-4 Floating-Point Unit (`0xFxxx`) operations.
//!
//! Implements single-precision (`PR=0`), double-precision (`PR=1`), vector dot
//! product (`FIPR`), 4x4 matrix-vector transform (`FTRV`), trigonometric sine
//! and cosine (`FSCA`), and reciprocal square root (`FSRRA`) per Hitachi's
//! *SH-4 CPU Core Architecture* programming manual.

use core::f64::consts::FRAC_PI_2;
use std::sync::OnceLock;

use crate::{Sh4, fpscr, sr};

/// Canonical SH-4 single-precision quiet NaN.
pub const QNAN_F32: u32 = 0x7FBF_FFFF;
/// Canonical SH-4 double-precision quiet NaN.
pub const QNAN_F64: u64 = 0x7FF7_FFFF_FFFF_FFFF;

/// Reads an IEEE-754 `f32` from raw `u32` bits, flushing subnormals to signed
/// zero when `dn` is true without redundant float-to-int bitcasts.
#[inline(always)]
fn bits_to_f32_dn(bits: u32, dn: bool) -> f32 {
    if dn && (bits & 0x7FFF_FFFF) < 0x0080_0000 {
        f32::from_bits(bits & 0x8000_0000)
    } else {
        f32::from_bits(bits)
    }
}

/// Flushes a single-precision subnormal to signed zero when `dn` is true.
#[inline(always)]
pub fn flush_f32(v: f32, dn: bool) -> f32 {
    if dn {
        let bits = v.to_bits();
        if (bits & 0x7FFF_FFFF) < 0x0080_0000 {
            return f32::from_bits(bits & 0x8000_0000);
        }
    }
    v
}

/// Flushes a double-precision subnormal to signed zero when `dn` is true.
#[inline(always)]
pub fn flush_f64(v: f64, dn: bool) -> f64 {
    if dn {
        let bits = v.to_bits();
        if (bits & 0x7FFF_FFFF_FFFF_FFFF) < 0x0010_0000_0000_0000 {
            return f64::from_bits(bits & 0x8000_0000_0000_0000);
        }
    }
    v
}

/// Normalizes an `f32` result for SH-4: flushes denormals when `dn` is true,
/// and canonicalizes NaN payloads.
#[inline(always)]
pub fn finish_f32(v: f32, dn: bool) -> u32 {
    let bits = v.to_bits();
    let abs = bits & 0x7FFF_FFFF;
    if abs > 0x7F80_0000 {
        QNAN_F32
    } else if dn && abs < 0x0080_0000 {
        bits & 0x8000_0000
    } else {
        bits
    }
}

/// Normalizes an `f64` result for SH-4: flushes denormals when `dn` is true,
/// and canonicalizes NaN payloads.
#[inline(always)]
pub fn finish_f64(v: f64, dn: bool) -> u64 {
    let bits = v.to_bits();
    let abs = bits & 0x7FFF_FFFF_FFFF_FFFF;
    if abs > 0x7FF0_0000_0000_0000 {
        QNAN_F64
    } else if dn && abs < 0x0010_0000_0000_0000 {
        bits & 0x8000_0000_0000_0000
    } else {
        bits
    }
}

/// Converts a single-precision float to signed 32-bit integer (`FTRC FRn, FPUL`),
/// truncating toward zero with SH-4 overflow/NaN saturation.
#[inline]
pub fn ftrc_f32(v: f32, dn: bool) -> u32 {
    let v = flush_f32(v, dn);
    if v.is_nan() {
        return 0x8000_0000;
    }
    if v >= 2_147_483_648.0f32 {
        return 0x7FFF_FFFF;
    }
    if v <= -2_147_483_648.0f32 {
        return 0x8000_0000;
    }
    (v as i32) as u32
}

/// Converts a double-precision float to signed 32-bit integer (`FTRC DRn, FPUL`),
/// truncating toward zero with SH-4 overflow/NaN saturation.
#[inline]
pub fn ftrc_f64(v: f64, dn: bool) -> u32 {
    let v = flush_f64(v, dn);
    if v.is_nan() {
        return 0x8000_0000;
    }
    if v >= 2_147_483_648.0f64 {
        return 0x7FFF_FFFF;
    }
    if v <= -2_147_483_648.0f64 {
        return 0x8000_0000;
    }
    (v as i32) as u32
}

/// Computes SH-4 `FSCA` sine and cosine from the 16-bit angle `angle`
/// (`2 * pi * angle / 65536`).
///
/// Uses quadrant reduction so the four cardinal angles (`0x0000`, `0x4000`,
/// `0x8000`, `0xC000`) yield exact `0.0`, `1.0`, and `-1.0`, while all other
/// angles match SH-4's internal 16-bit trig table within its hardware precision.
#[inline]
#[must_use]
pub fn fsca_sin_cos(angle: u16) -> (f32, f32) {
    let quadrant = angle >> 14;
    let offset = angle & 0x3FFF;
    let (s, c) = if offset == 0 {
        (0.0f64, 1.0f64)
    } else {
        let rad = (f64::from(offset) / 16_384.0) * FRAC_PI_2;
        rad.sin_cos()
    };
    let (sin_v, cos_v) = match quadrant {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    };
    // Avoid -0.0 on exact cardinal angles (SH-4 table returns +0.0).
    let sin_f = if sin_v == 0.0 { 0.0f32 } else { sin_v as f32 };
    let cos_f = if cos_v == 0.0 { 0.0f32 } else { cos_v as f32 };
    (sin_f, cos_f)
}

/// Returns the shared 65,536-entry `FSCA` `(sin_bits, cos_bits)` lookup table
/// indexed by the low 16 bits of `FPUL`.
///
/// Built lazily once (512 KiB) and shared by both the interpreter and
/// `forge-sh4-jit` for bit-identical trigonometric results.
#[inline]
#[must_use]
pub fn fsca_table() -> &'static [(u32, u32); 65_536] {
    static TABLE: OnceLock<Box<[(u32, u32); 65_536]>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut v = Vec::with_capacity(65_536);
        for angle in 0..=u16::MAX {
            let (s, c) = fsca_sin_cos(angle);
            v.push((s.to_bits(), c.to_bits()));
        }
        v.into_boxed_slice().try_into().expect("65536 FSCA entries")
    })
}

impl Sh4 {
    /// Whether `FPSCR.DN` (flush denormals to zero) is enabled.
    #[inline]
    pub(crate) const fn fpu_dn(&self) -> bool {
        (self.fpscr & fpscr::DN) != 0
    }

    /// Reads double-precision register `DR(even_n)` as raw IEEE-754 `u64` bits.
    ///
    /// On SH-4, `DR(2k)` always holds the high 32 bits in `FR(2k)` and the low
    /// 32 bits in `FR(2k + 1)`.
    #[inline]
    #[must_use]
    pub fn dr_bits(&self, even_n: usize) -> u64 {
        let idx = even_n & 14;
        (u64::from(self.fr[idx]) << 32) | u64::from(self.fr[idx + 1])
    }

    /// Writes double-precision register `DR(even_n)` from raw IEEE-754 `u64` bits.
    #[inline]
    pub fn set_dr_bits(&mut self, even_n: usize, bits: u64) {
        let idx = even_n & 14;
        self.fr[idx] = (bits >> 32) as u32;
        self.fr[idx + 1] = bits as u32;
    }

    /// Reads `DR(even_n)` as `f64`.
    #[inline]
    #[must_use]
    pub fn dr_f64(&self, even_n: usize) -> f64 {
        f64::from_bits(self.dr_bits(even_n))
    }

    /// Writes `DR(even_n)` from `f64`.
    #[inline]
    pub fn set_dr_f64(&mut self, even_n: usize, val: f64) {
        self.set_dr_bits(even_n, val.to_bits());
    }

    /// Reads a 64-bit register pair in little-endian memory transfer order for
    /// `FMOV` (`SZ=1`): low 32 bits (`addr + 0`) = `FR/XF[even]`, high 32 bits
    /// (`addr + 4`) = `FR/XF[even + 1]`.
    #[inline]
    #[must_use]
    pub fn pair_mem_bits(&self, reg: usize) -> u64 {
        let idx = reg & 14;
        if (reg & 1) == 0 {
            u64::from(self.fr[idx]) | (u64::from(self.fr[idx + 1]) << 32)
        } else {
            u64::from(self.xf[idx]) | (u64::from(self.xf[idx + 1]) << 32)
        }
    }

    /// Writes a 64-bit register pair from little-endian memory transfer order
    /// for `FMOV` (`SZ=1`): `FR/XF[even]` = low 32 bits (`addr + 0`),
    /// `FR/XF[even + 1]` = high 32 bits (`addr + 4`).
    #[inline]
    pub fn set_pair_mem_bits(&mut self, reg: usize, bits: u64) {
        let idx = reg & 14;
        let lo = bits as u32;
        let hi = (bits >> 32) as u32;
        if (reg & 1) == 0 {
            self.fr[idx] = lo;
            self.fr[idx + 1] = hi;
        } else {
            self.xf[idx] = lo;
            self.xf[idx + 1] = hi;
        }
    }

    /// `FADD FRm, FRn` (single precision).
    #[inline]
    pub(crate) fn fadd_s(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = bits_to_f32_dn(self.fr[n], dn);
        let b = bits_to_f32_dn(self.fr[m], dn);
        self.fr[n] = finish_f32(a + b, dn);
    }

    /// `FADD DRm, DRn` (double precision).
    #[inline]
    pub(crate) fn fadd_d(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        let b = flush_f64(self.dr_f64(m), dn);
        self.set_dr_bits(n, finish_f64(a + b, dn));
    }

    /// `FSUB FRm, FRn` (single precision).
    #[inline]
    pub(crate) fn fsub_s(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = bits_to_f32_dn(self.fr[n], dn);
        let b = bits_to_f32_dn(self.fr[m], dn);
        self.fr[n] = finish_f32(a - b, dn);
    }

    /// `FSUB DRm, DRn` (double precision).
    #[inline]
    pub(crate) fn fsub_d(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        let b = flush_f64(self.dr_f64(m), dn);
        self.set_dr_bits(n, finish_f64(a - b, dn));
    }

    /// `FMUL FRm, FRn` (single precision).
    #[inline]
    pub(crate) fn fmul_s(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = bits_to_f32_dn(self.fr[n], dn);
        let b = bits_to_f32_dn(self.fr[m], dn);
        self.fr[n] = finish_f32(a * b, dn);
    }

    /// `FMUL DRm, DRn` (double precision).
    #[inline]
    pub(crate) fn fmul_d(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        let b = flush_f64(self.dr_f64(m), dn);
        self.set_dr_bits(n, finish_f64(a * b, dn));
    }

    /// `FDIV FRm, FRn` (single precision).
    #[inline]
    pub(crate) fn fdiv_s(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f32(f32::from_bits(self.fr[n]), dn);
        let b = flush_f32(f32::from_bits(self.fr[m]), dn);
        self.fr[n] = finish_f32(a / b, dn);
    }

    /// `FDIV DRm, DRn` (double precision).
    #[inline]
    pub(crate) fn fdiv_d(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        let b = flush_f64(self.dr_f64(m), dn);
        self.set_dr_bits(n, finish_f64(a / b, dn));
    }

    /// `FSQRT FRn` (single precision).
    #[inline]
    pub(crate) fn fsqrt_s(&mut self, n: usize) {
        let dn = self.fpu_dn();
        let a = flush_f32(f32::from_bits(self.fr[n]), dn);
        self.fr[n] = finish_f32(a.sqrt(), dn);
    }

    /// `FSQRT DRn` (double precision).
    #[inline]
    pub(crate) fn fsqrt_d(&mut self, n: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        self.set_dr_bits(n, finish_f64(a.sqrt(), dn));
    }

    /// `FSRRA FRn` (single-precision reciprocal square root: `1 / sqrt(FRn)`).
    #[inline]
    pub(crate) fn fsrra(&mut self, n: usize) {
        let dn = self.fpu_dn();
        let a = flush_f32(f32::from_bits(self.fr[n]), dn);
        let r = if a.is_nan() || a < 0.0 {
            f32::NAN
        } else if a == 0.0 {
            if a.is_sign_negative() { f32::NEG_INFINITY } else { f32::INFINITY }
        } else {
            (1.0f64 / f64::from(a).sqrt()) as f32
        };
        self.fr[n] = finish_f32(r, dn);
    }

    /// `FMAC FR0, FRm, FRn`: `FRn = FR0 * FRm + FRn`.
    #[inline]
    pub(crate) fn fmac(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let f0 = bits_to_f32_dn(self.fr[0], dn);
        let fm = bits_to_f32_dn(self.fr[m], dn);
        let fn_v = bits_to_f32_dn(self.fr[n], dn);
        let prod = flush_f32(f0 * fm, dn);
        self.fr[n] = finish_f32(prod + fn_v, dn);
    }

    /// `FCMP/EQ` (single precision).
    #[inline]
    pub(crate) fn fcmp_eq_s(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f32(f32::from_bits(self.fr[n]), dn);
        let b = flush_f32(f32::from_bits(self.fr[m]), dn);
        self.set_t(a == b);
    }

    /// `FCMP/EQ` (double precision).
    #[inline]
    pub(crate) fn fcmp_eq_d(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        let b = flush_f64(self.dr_f64(m), dn);
        self.set_t(a == b);
    }

    /// `FCMP/GT` (single precision).
    #[inline]
    pub(crate) fn fcmp_gt_s(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f32(f32::from_bits(self.fr[n]), dn);
        let b = flush_f32(f32::from_bits(self.fr[m]), dn);
        self.set_t(a > b);
    }

    /// `FCMP/GT` (double precision).
    #[inline]
    pub(crate) fn fcmp_gt_d(&mut self, n: usize, m: usize) {
        let dn = self.fpu_dn();
        let a = flush_f64(self.dr_f64(n), dn);
        let b = flush_f64(self.dr_f64(m), dn);
        self.set_t(a > b);
    }

    /// `FLOAT FPUL, FRn` (single precision).
    #[inline]
    pub(crate) fn float_s(&mut self, n: usize) {
        self.fr[n] = ((self.fpul as i32) as f32).to_bits();
    }

    /// `FLOAT FPUL, DRn` (double precision).
    #[inline]
    pub(crate) fn float_d(&mut self, n: usize) {
        self.set_dr_f64(n, f64::from(self.fpul as i32));
    }

    /// `FTRC FRn, FPUL` (single precision).
    #[inline]
    pub(crate) fn ftrc_s(&mut self, n: usize) {
        self.fpul = ftrc_f32(f32::from_bits(self.fr[n]), self.fpu_dn());
    }

    /// `FTRC DRn, FPUL` (double precision).
    #[inline]
    pub(crate) fn ftrc_d(&mut self, n: usize) {
        self.fpul = ftrc_f64(self.dr_f64(n), self.fpu_dn());
    }

    /// `FCNVSD FPUL, DRn` (single in `FPUL` -> double in `DRn`).
    #[inline]
    pub(crate) fn fcnvsd(&mut self, n: usize) {
        let dn = self.fpu_dn();
        let s = flush_f32(f32::from_bits(self.fpul), dn);
        self.set_dr_bits(n, finish_f64(f64::from(s), dn));
    }

    /// `FCNVDS DRn, FPUL` (double in `DRn` -> single in `FPUL`).
    #[inline]
    pub(crate) fn fcnvds(&mut self, n: usize) {
        let dn = self.fpu_dn();
        let d = flush_f64(self.dr_f64(n), dn);
        self.fpul = finish_f32(d as f32, dn);
    }

    /// `FIPR FVm, FVn`: 4-element inner product stored in `FR[vn + 3]`.
    #[inline]
    pub(crate) fn fipr(&mut self, vn_base: usize, vm_base: usize) {
        let dn = self.fpu_dn();
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{
                f64x2_extract_lane, f64x2_mul, f64x2_promote_low_f32x4, i32x4_shuffle, u32x4,
                u32x4_lt, u32x4_splat, v128, v128_and, v128_bitselect,
            };
            let fr = &self.fr;
            let abs_mask = u32x4_splat(0x7FFF_FFFF);
            let min_norm = u32x4_splat(0x0080_0000);
            let sign_mask = u32x4_splat(0x8000_0000);
            let load_vec = |base: usize| -> (v128, v128) {
                let raw = u32x4(fr[base], fr[base + 1], fr[base + 2], fr[base + 3]);
                let clean = if dn {
                    let is_sub = u32x4_lt(v128_and(raw, abs_mask), min_norm);
                    v128_bitselect(v128_and(raw, sign_mask), raw, is_sub)
                } else {
                    raw
                };
                (
                    f64x2_promote_low_f32x4(clean),
                    f64x2_promote_low_f32x4(i32x4_shuffle::<2, 3, 2, 3>(clean, clean)),
                )
            };
            let (a01, a23) = load_vec(vn_base);
            let (b01, b23) = load_vec(vm_base);
            let p01 = f64x2_mul(a01, b01);
            let p23 = f64x2_mul(a23, b23);
            let s01 = f64x2_extract_lane::<0>(p01) + f64x2_extract_lane::<1>(p01);
            let s23 = f64x2_extract_lane::<0>(p23) + f64x2_extract_lane::<1>(p23);
            self.fr[vn_base + 3] = finish_f32((s01 + s23) as f32, dn);
        }

        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let a0 = f64::from(bits_to_f32_dn(self.fr[vn_base], dn));
            let a1 = f64::from(bits_to_f32_dn(self.fr[vn_base + 1], dn));
            let a2 = f64::from(bits_to_f32_dn(self.fr[vn_base + 2], dn));
            let a3 = f64::from(bits_to_f32_dn(self.fr[vn_base + 3], dn));
            let b0 = f64::from(bits_to_f32_dn(self.fr[vm_base], dn));
            let b1 = f64::from(bits_to_f32_dn(self.fr[vm_base + 1], dn));
            let b2 = f64::from(bits_to_f32_dn(self.fr[vm_base + 2], dn));
            let b3 = f64::from(bits_to_f32_dn(self.fr[vm_base + 3], dn));
            let acc = (a0 * b0 + a1 * b1) + (a2 * b2 + a3 * b3);
            self.fr[vn_base + 3] = finish_f32(acc as f32, dn);
        }
    }

    /// `FTRV XMTRX, FVn`: multiplies column-major 4x4 matrix `XF[0..16]` by
    /// 4-element vector `FR[vn_base..vn_base+4]`.
    #[inline]
    pub(crate) fn ftrv(&mut self, vn_base: usize) {
        let dn = self.fpu_dn();

        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            use core::arch::wasm32::{
                f32x4_demote_f64x2_zero, f64x2_add, f64x2_mul, f64x2_promote_low_f32x4,
                i32x4_shuffle, i64x2_shuffle, u32x4, u32x4_extract_lane, u32x4_gt, u32x4_lt,
                u32x4_splat, v128, v128_and, v128_bitselect,
            };
            let xf = &self.xf;
            let fr = &self.fr;
            let abs_mask = u32x4_splat(0x7FFF_FFFF);
            let min_norm = u32x4_splat(0x0080_0000);
            let sign_mask = u32x4_splat(0x8000_0000);
            let load_pair = |raw: v128| -> (v128, v128) {
                let clean = if dn {
                    let is_sub = u32x4_lt(v128_and(raw, abs_mask), min_norm);
                    v128_bitselect(v128_and(raw, sign_mask), raw, is_sub)
                } else {
                    raw
                };
                let lo = f64x2_promote_low_f32x4(clean);
                let hi = f64x2_promote_low_f32x4(i32x4_shuffle::<2, 3, 2, 3>(clean, clean));
                (lo, hi)
            };

            let vraw = u32x4(fr[vn_base], fr[vn_base + 1], fr[vn_base + 2], fr[vn_base + 3]);
            let (v01, v23) = load_pair(vraw);
            let sv0 = i64x2_shuffle::<0, 0>(v01, v01);
            let sv1 = i64x2_shuffle::<1, 1>(v01, v01);
            let sv2 = i64x2_shuffle::<0, 0>(v23, v23);
            let sv3 = i64x2_shuffle::<1, 1>(v23, v23);

            let (c0_lo, c0_hi) = load_pair(u32x4(xf[0], xf[1], xf[2], xf[3]));
            let (c1_lo, c1_hi) = load_pair(u32x4(xf[4], xf[5], xf[6], xf[7]));
            let (c2_lo, c2_hi) = load_pair(u32x4(xf[8], xf[9], xf[10], xf[11]));
            let (c3_lo, c3_hi) = load_pair(u32x4(xf[12], xf[13], xf[14], xf[15]));

            let r01 = f64x2_add(
                f64x2_add(
                    f64x2_add(f64x2_mul(c0_lo, sv0), f64x2_mul(c1_lo, sv1)),
                    f64x2_mul(c2_lo, sv2),
                ),
                f64x2_mul(c3_lo, sv3),
            );
            let r23 = f64x2_add(
                f64x2_add(
                    f64x2_add(f64x2_mul(c0_hi, sv0), f64x2_mul(c1_hi, sv1)),
                    f64x2_mul(c2_hi, sv2),
                ),
                f64x2_mul(c3_hi, sv3),
            );
            let d01 = f32x4_demote_f64x2_zero(r01);
            let d23 = f32x4_demote_f64x2_zero(r23);
            let mut res = i32x4_shuffle::<0, 1, 4, 5>(d01, d23);
            let abs = v128_and(res, abs_mask);
            if dn {
                let is_sub = u32x4_lt(abs, min_norm);
                res = v128_bitselect(v128_and(res, sign_mask), res, is_sub);
            }
            let is_nan = u32x4_gt(abs, u32x4_splat(0x7F80_0000));
            res = v128_bitselect(u32x4_splat(QNAN_F32), res, is_nan);
            self.fr[vn_base] = u32x4_extract_lane::<0>(res);
            self.fr[vn_base + 1] = u32x4_extract_lane::<1>(res);
            self.fr[vn_base + 2] = u32x4_extract_lane::<2>(res);
            self.fr[vn_base + 3] = u32x4_extract_lane::<3>(res);
        }

        #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let v0 = f64::from(bits_to_f32_dn(self.fr[vn_base], dn));
            let v1 = f64::from(bits_to_f32_dn(self.fr[vn_base + 1], dn));
            let v2 = f64::from(bits_to_f32_dn(self.fr[vn_base + 2], dn));
            let v3 = f64::from(bits_to_f32_dn(self.fr[vn_base + 3], dn));
            let mut out = [0u32; 4];
            for row in 0..4 {
                let m0 = f64::from(bits_to_f32_dn(self.xf[row], dn));
                let m1 = f64::from(bits_to_f32_dn(self.xf[4 + row], dn));
                let m2 = f64::from(bits_to_f32_dn(self.xf[8 + row], dn));
                let m3 = f64::from(bits_to_f32_dn(self.xf[12 + row], dn));
                let sum = m0 * v0 + m1 * v1 + m2 * v2 + m3 * v3;
                out[row] = finish_f32(sum as f32, dn);
            }
            self.fr[vn_base..vn_base + 4].copy_from_slice(&out);
        }
    }

    /// `FSCA FPUL, DRn`: computes `FR[n] = sin(angle)`, `FR[n+1] = cos(angle)`.
    #[inline]
    pub(crate) fn fsca(&mut self, even_n: usize) {
        let idx = even_n & 14;
        let (s, c) = fsca_table()[(self.fpul as u16) as usize];
        self.fr[idx] = s;
        self.fr[idx + 1] = c;
    }

    /// Branch-free update of `SR.T`.
    #[inline(always)]
    pub(crate) fn set_t(&mut self, val: bool) {
        self.sr = (self.sr & !sr::T) | u32::from(val);
    }
}
