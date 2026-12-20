//! Precomputed lookup tables for the Yamaha YMF278B (OPL4) wavetable synthesizer.
//!
//! All attenuation values use a 10-bit logarithmic scale (`0..=1023`, `0.09375 dB` per step,
//! `64` steps = `-6.02 dB`, `1023` = silence).

/// 64-entry fractional attenuation table: `round(65535 * 2^(-i / 64))` for `i in 0..64`.
pub(crate) const EXP_TABLE: [u16; 64] = [
    65535, 64829, 64131, 63440, 62757, 62081, 61412, 60750, 60096, 59449, 58808, 58175, 57548,
    56928, 56315, 55708, 55108, 54515, 53927, 53346, 52772, 52203, 51641, 51085, 50534, 49990,
    49452, 48919, 48392, 47871, 47355, 46845, 46340, 45841, 45347, 44859, 44376, 43898, 43425,
    42957, 42494, 42036, 41584, 41136, 40693, 40254, 39821, 39392, 38967, 38548, 38132, 37722,
    37315, 36913, 36516, 36122, 35733, 35348, 34968, 34591, 34218, 33850, 33485, 33124,
];

/// Converts a 10-bit logarithmic attenuation (`0` = 0 dB, `1023` = mute) to a 16-bit linear gain
/// (`0..=65535`).
#[inline(always)]
#[must_use]
pub(crate) const fn att_to_linear(att: u16) -> u16 {
    if att >= 1023 {
        return 0;
    }
    let exp = (att >> 6) as u32;
    let frac = (att & 63) as usize;
    EXP_TABLE[frac] >> exp
}

/// 3 dB step attenuation table for panpot and FM/PCM mix levels (`0..=7`):
/// `0` = 0 dB, `1` = -3 dB, ..., `6` = -18 dB, `7` = mute (`1023`).
pub(crate) const MIX_3DB_ATT: [u16; 8] = [0, 32, 64, 96, 128, 160, 192, 1023];

/// Returns `(left_att, right_att)` in 10-bit attenuation units for a 4-bit YMF278B panpot value
/// (`0x0` = center, `0x1..=0x7` = right pan, `0x8` = silent, `0x9..=0xF` = left pan).
#[inline(always)]
#[must_use]
pub(crate) const fn panpot_att(panpot: u8) -> (u16, u16) {
    match panpot & 0x0F {
        0 => (0, 0),
        1..=7 => (MIX_3DB_ATT[(panpot & 0x07) as usize], 0),
        8 => (1023, 1023),
        p => (0, MIX_3DB_ATT[(16 - p) as usize]),
    }
}

/// 24-bit LFO phase increment per 44,100 Hz sample for `LFO` frequency `0..=7`
/// (`0.168, 2.019, 3.196, 4.206, 5.215, 5.888, 6.224, 7.066 Hz`).
pub(crate) const LFO_INC: [u32; 8] = [64, 768, 1216, 1600, 1984, 2240, 2368, 2688];

/// Vibrato pitch scale factor (relative to `4096`) for `VIB` depth `0..=7`
/// (`0, 3.378, 5.065, 6.750, 10.114, 20.170, 40.106, 79.307` cents).
pub(crate) const VIB_SCALE: [i32; 8] = [0, 8, 12, 16, 24, 48, 96, 192];

/// Peak AM tremolo attenuation (in 10-bit `0.09375 dB` steps) for `AM` depth `0..=7`
/// (`0, 1.781, 2.906, 3.656, 4.406, 5.906, 7.406, 11.91 dB`).
pub(crate) const AM_DEPTH_ATT: [u16; 8] = [0, 19, 31, 39, 47, 63, 79, 127];

/// Yamaha 8-step envelope increment pattern rows (indexed by effective rate fractional bits).
pub(crate) const EG_INC: [[u8; 8]; 17] = [
    [0, 1, 0, 1, 0, 1, 0, 1], // 0: 4/8
    [0, 1, 0, 1, 1, 1, 0, 1], // 1: 5/8
    [0, 1, 1, 1, 0, 1, 1, 1], // 2: 6/8
    [0, 1, 1, 1, 1, 1, 1, 1], // 3: 7/8
    [1, 1, 1, 1, 1, 1, 1, 1], // 4: hi=12, lo=0
    [1, 1, 1, 2, 1, 1, 1, 2], // 5: hi=12, lo=1
    [1, 2, 1, 2, 1, 2, 1, 2], // 6: hi=12, lo=2
    [1, 2, 2, 2, 1, 2, 2, 2], // 7: hi=12, lo=3
    [2, 2, 2, 2, 2, 2, 2, 2], // 8: hi=13, lo=0
    [2, 2, 2, 4, 2, 2, 2, 4], // 9: hi=13, lo=1
    [2, 4, 2, 4, 2, 4, 2, 4], // 10: hi=13, lo=2
    [2, 4, 4, 4, 2, 4, 4, 4], // 11: hi=13, lo=3
    [4, 4, 4, 4, 4, 4, 4, 4], // 12: hi=14, lo=0
    [4, 4, 4, 8, 4, 4, 4, 8], // 13: hi=14, lo=1
    [4, 8, 4, 8, 4, 8, 4, 8], // 14: hi=14, lo=2
    [4, 8, 8, 8, 4, 8, 8, 8], // 15: hi=14, lo=3
    [8, 8, 8, 8, 8, 8, 8, 8], // 16: hi=15
];
