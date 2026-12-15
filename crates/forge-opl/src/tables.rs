//! Precomputed log-sine, exponential, KSL, multiplier, and envelope tables for the Yamaha OPL
//! family (YM3526, YM3812, Y8950, YMF262).
//!
//! Sources (facts only): Yamaha *YM3526/YM3812/Y8950/YMF262 Application Manuals* and published
//! OPL2/OPL3 log-sine and exponential ROM formulas.

use std::f64::consts::PI;

/// OPL phase frequency multipliers, doubled so 0.5x is represented as `1`.
pub(crate) const MULTIPLY: [u32; 16] = [1, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 20, 24, 24, 30, 30];

/// OPL envelope generator increment table (indexed by `(row, eg_cycle_mod_8)`).
///
/// - Rows `0..=3`: `eff_rate < 52` (`hi <= 12`, `lo = 0..=3`), averages `4/8, 5/8, 6/8, 7/8`.
/// - Rows `4..=7`: `eff_rate = 52..=55` (`hi = 13`, `lo = 0..=3`), averages `1.00, 1.25, 1.50, 1.75`.
/// - Rows `8..=11`: `eff_rate = 56..=59` (`hi = 14`, `lo = 0..=3`), averages `2.00, 2.50, 3.00, 3.50`.
/// - Row `12`: `eff_rate = 60..=63` (`hi = 15`), constant `4` steps/sample (`2.40 ms` decay).
pub(crate) const EG_INC: [[u8; 8]; 13] = [
    [0, 1, 0, 1, 0, 1, 0, 1], // row 0:  hi <= 12, lo = 0 (avg 0.500)
    [0, 1, 0, 1, 1, 1, 0, 1], // row 1:  hi <= 12, lo = 1 (avg 0.625)
    [0, 1, 1, 1, 0, 1, 1, 1], // row 2:  hi <= 12, lo = 2 (avg 0.750)
    [0, 1, 1, 1, 1, 1, 1, 1], // row 3:  hi <= 12, lo = 3 (avg 0.875)
    [1, 1, 1, 1, 1, 1, 1, 1], // row 4:  hi == 13, lo = 0 (avg 1.000)
    [1, 1, 1, 2, 1, 1, 1, 2], // row 5:  hi == 13, lo = 1 (avg 1.250)
    [1, 2, 1, 2, 1, 2, 1, 2], // row 6:  hi == 13, lo = 2 (avg 1.500)
    [1, 2, 2, 2, 1, 2, 2, 2], // row 7:  hi == 13, lo = 3 (avg 1.750)
    [2, 2, 2, 2, 2, 2, 2, 2], // row 8:  hi == 14, lo = 0 (avg 2.000)
    [2, 2, 2, 4, 2, 2, 2, 4], // row 9:  hi == 14, lo = 1 (avg 2.500)
    [2, 4, 2, 4, 2, 4, 2, 4], // row 10: hi == 14, lo = 2 (avg 3.000)
    [2, 4, 4, 4, 2, 4, 4, 4], // row 11: hi == 14, lo = 3 (avg 3.500)
    [4, 4, 4, 4, 4, 4, 4, 4], // row 12: hi == 15, all lo (avg 4.000)
];

/// Number of 64-sample steps in one OPL tremolo (AM) cycle (`210 * 64 = 13,440` samples, ~3.7 Hz).
pub(crate) const TREMOLO_PLACES: u8 = 210;

/// Maps an OPL register offset (`0x00..=0x1F`) within a bank to `(channel_in_bank, op_slot)`.
/// Slot `0` is the modulator and slot `1` is the carrier.
pub(crate) const OFFSET_TO_CH_OP: [Option<(usize, usize)>; 32] = [
    Some((0, 0)), // 0x00
    Some((1, 0)), // 0x01
    Some((2, 0)), // 0x02
    Some((0, 1)), // 0x03
    Some((1, 1)), // 0x04
    Some((2, 1)), // 0x05
    None,         // 0x06
    None,         // 0x07
    Some((3, 0)), // 0x08
    Some((4, 0)), // 0x09
    Some((5, 0)), // 0x0A
    Some((3, 1)), // 0x0B
    Some((4, 1)), // 0x0C
    Some((5, 1)), // 0x0D
    None,         // 0x0E
    None,         // 0x0F
    Some((6, 0)), // 0x10
    Some((7, 0)), // 0x11
    Some((8, 0)), // 0x12
    Some((6, 1)), // 0x13
    Some((7, 1)), // 0x14
    Some((8, 1)), // 0x15
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];

/// Precomputed quarter-wave log-sine, exponential, and key-scale-level tables for OPL chips.
pub(crate) struct OplTables {
    /// `-log2(sin((i + 0.5) * pi / 512)) * 256` for quarter-wave index `0..256`.
    log_sin: [u16; 256],
    /// `(2^(i / 256) - 1) * 1024` for fractional exponent index `0..256`.
    exp: [u16; 256],
    /// Key-scale attenuation at block 7 and 6 dB/octave in 0.1875 dB steps, indexed by `fnum >> 6`.
    ksl_6db: [u16; 16],
}

impl OplTables {
    pub(crate) fn build() -> Self {
        let mut log_sin = [0u16; 256];
        let mut exp = [0u16; 256];
        for i in 0..256 {
            let x = (f64::from(i as u16) + 0.5) * PI / 512.0;
            log_sin[i] = (-x.sin().log2() * 256.0).round() as u16;
            exp[i] = (((f64::from(i as u16) / 256.0).exp2() - 1.0) * 1024.0).round() as u16;
        }
        // Exact Yamaha OPL KSL ROM table at block 7, 6.0 dB/oct, in 0.1875 dB steps
        // (4x the 0.75 dB ROM values [0, 24, 32, 37, 40, 43, 45, 47, 48, 50, 51, 52, 53, 54, 55, 56],
        // spanning 18.0 dB at fnum>>6 == 1 to 42.0 dB at fnum>>6 == 15 at block 7).
        let ksl_6db: [u16; 16] =
            [0, 96, 128, 148, 160, 172, 180, 188, 192, 200, 204, 208, 212, 216, 220, 224];
        Self { log_sin, exp, ksl_6db }
    }

    /// Evaluates one OPL operator waveform (`0..=7`) for a 10-bit phase and 9-bit attenuation
    /// (`0..=511`, 0.1875 dB/step). Returns a signed 13-bit sample (`-4095..=4095`).
    #[inline(always)]
    pub(crate) fn eval_waveform(&self, phase10: u32, waveform: u8, att9: u16) -> i32 {
        if att9 >= 511 {
            return 0;
        }
        let p = phase10 & 0x3FF;
        let (log, neg) = match waveform & 7 {
            0 => {
                // Full sine (OPL1/OPL2/Y8950/OPL3).
                let neg = (p & 0x200) != 0;
                let idx = if (p & 0x100) != 0 { (p & 0xFF) ^ 0xFF } else { p & 0xFF };
                (u32::from(self.log_sin[idx as usize]), neg)
            }
            1 => {
                // Half-sine: positive half only (OPL2/OPL3).
                if (p & 0x200) != 0 {
                    return 0;
                }
                let idx = if (p & 0x100) != 0 { (p & 0xFF) ^ 0xFF } else { p & 0xFF };
                (u32::from(self.log_sin[idx as usize]), false)
            }
            2 => {
                // Abs-sine: full-wave rectified sine (OPL2/OPL3).
                let idx = if (p & 0x100) != 0 { (p & 0xFF) ^ 0xFF } else { p & 0xFF };
                (u32::from(self.log_sin[idx as usize]), false)
            }
            3 => {
                // Pulse-sine: quarters 0 and 2 only, positive (OPL2/OPL3).
                if (p & 0x100) != 0 {
                    return 0;
                }
                (u32::from(self.log_sin[(p & 0xFF) as usize]), false)
            }
            4 => {
                // Double-frequency sine in first half, silent in second half (OPL3).
                if (p & 0x200) != 0 {
                    return 0;
                }
                let p2 = (p & 0x1FF) << 1;
                let neg = (p2 & 0x200) != 0;
                let idx = if (p2 & 0x100) != 0 { (p2 & 0xFF) ^ 0xFF } else { p2 & 0xFF };
                (u32::from(self.log_sin[idx as usize]), neg)
            }
            5 => {
                // Double-frequency abs-sine in first half, silent in second half (OPL3).
                if (p & 0x200) != 0 {
                    return 0;
                }
                let p2 = (p & 0x1FF) << 1;
                let idx = if (p2 & 0x100) != 0 { (p2 & 0xFF) ^ 0xFF } else { p2 & 0xFF };
                (u32::from(self.log_sin[idx as usize]), false)
            }
            6 => {
                // Square wave: maximum amplitude positive/negative halves (OPL3).
                (0u32, (p & 0x200) != 0)
            }
            7 => {
                // Derived square / exponential sawtooth (OPL3).
                let neg = (p & 0x200) != 0;
                let ramp = if neg { (p & 0x1FF) ^ 0x1FF } else { p & 0x1FF };
                (ramp << 3, neg)
            }
            _ => unreachable!(),
        };

        let total = log + (u32::from(att9) << 3);
        let shift = total >> 8;
        if shift >= 13 {
            return 0;
        }
        let mantissa = (i32::from(self.exp[((total & 0xFF) as usize) ^ 0xFF]) << 1) | 0x800;
        let mag = mantissa >> shift;
        if neg { -mag } else { mag }
    }

    /// Computes OPL key-scale-level attenuation in 0.1875 dB steps (`0..=224`).
    ///
    /// OPL1/2/3 KSL bit encoding (`$40..$55` bits 7..6):
    /// `0` = 0 dB/oct, `1` = 3.0 dB/oct, `2` = 1.5 dB/oct, `3` = 6.0 dB/oct.
    #[inline(always)]
    pub(crate) fn key_scale_level(&self, ksl: u8, block: u8, fnum: u16) -> u16 {
        let shift = match ksl & 3 {
            1 => 1, // 3.0 dB/oct
            2 => 2, // 1.5 dB/oct
            3 => 0, // 6.0 dB/oct
            _ => return 0,
        };
        let base = i32::from(self.ksl_6db[usize::from((fnum >> 6) & 0x0F)]);
        let level = base - 32 * (7 - i32::from(block & 7));
        if level <= 0 { 0 } else { (level >> shift) as u16 }
    }
}

/// Computes OPL tremolo (AM) attenuation in 0.1875 dB steps for `place` (`0..210`).
#[inline(always)]
pub(crate) fn tremolo_att(place: u8, deep: bool) -> u16 {
    let raw = match place {
        0..=6 => 0u16,
        7..=106 => u16::from((place - 7) / 4 + 1),
        107..=109 => 26,
        _ => u16::from((209u8.saturating_sub(place)) / 4 + 1),
    };
    if deep { raw } else { raw >> 2 }
}

/// Computes OPL vibrato F-Number delta (added to `2 * fnum`) for `column` (`0..8`).
#[inline(always)]
pub(crate) fn vibrato_delta(fnum: u16, column: u8, deep: bool) -> i32 {
    let mut peak = i32::from((fnum >> 7) & 7);
    if deep {
        peak <<= 1;
    }
    match column & 7 {
        1 | 3 => peak >> 1,
        2 => peak,
        5 | 7 => -(peak >> 1),
        6 => -peak,
        _ => 0,
    }
}

/// Computes 20-bit OPL phase increment for one sample from `(fnum, block, mult, vib_delta)`.
///
/// With a 20-bit phase accumulator (`0..2^20`) and top 10 bits (`phase >> 10`) indexing the
/// 1024-entry waveform table, the output frequency is `(fnum * fs / 2^20) * 2^block * mult`.
#[inline(always)]
pub(crate) fn calc_phase_step(fnum: u16, block: u8, mult: u8, vib: i32) -> u32 {
    let base = ((i32::from(fnum & 0x3FF) << 1) + vib).max(0) as u32;
    ((base * MULTIPLY[usize::from(mult & 0x0F)]) << (block & 7)) >> 2
}
