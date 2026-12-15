//! Neo Geo 16-bit palette RAM and RGB color conversion.
//!
//! Source: NeoGeo Development Wiki (`wiki.neogeodev.org`), "Palettes" and "Colors".
//!
//! Each palette entry is a 16-bit word:
//! - Bit 15: Dark bit (shared LSB lowering all three channels when set)
//! - Bits 14..12: R0, G0, B0 (least significant bits of 5-bit R, G, B)
//! - Bits 11..8: R4..R1
//! - Bits 7..4: G4..G1
//! - Bits 3..0: B4..B1
//!
//! Together with the dark bit, each channel forms a 6-bit DAC level (0..=63).
//! Shadow mode (`REG_SHADOW` / `$3A0001`) halves output brightness on the DAC.

/// Convert a Neo Geo 16-bit palette word into an `0xFF_RR_GG_BB` (XRGB8888 / RGBA8888)
/// pixel value (`[r, g, b, 255]`).
#[inline(always)]
pub const fn neo_color_to_rgba(word: u16, shadow: bool) -> [u8; 4] {
    // Extract 5-bit components (0..=31).
    let r5 = (((word >> 8) & 0xF) << 1) | ((word >> 14) & 1);
    let g5 = (((word >> 4) & 0xF) << 1) | ((word >> 13) & 1);
    let b5 = ((word & 0xF) << 1) | ((word >> 12) & 1);
    // Dark bit (bit 15): when 0, brightness is shifted up by 1 in 6-bit DAC space;
    // when 1, brightness is darkened by 1 LSB (giving 6-bit value = c5 * 2 + (1 - dark)).
    // Pure black with dark bit = 0x8000 -> r5=0, dark=1 -> 0.
    let dark = (word >> 15) & 1;
    let r6 = (r5 << 1) | (dark ^ 1);
    let g6 = (g5 << 1) | (dark ^ 1);
    let b6 = (b5 << 1) | (dark ^ 1);

    // Special case: 0x0000 with dark=0 is nearly black (1/63); 0x8000 is 0/63.
    let mut r = ((r6 as u32 * 255) / 63) as u8;
    let mut g = ((g6 as u32 * 255) / 63) as u8;
    let mut b = ((b6 as u32 * 255) / 63) as u8;

    if shadow {
        r >>= 1;
        g >>= 1;
        b >>= 1;
    }

    [r, g, b, 0xFF]
}

/// Build a 65,536-entry lookup table mapping Neo Geo 16-bit color words to RGBA bytes
/// for fast scanline conversion (no per-pixel math in the hot loop).
pub fn build_color_lut(shadow: bool) -> Box<[[u8; 4]; 65536]> {
    let mut lut = vec![[0u8; 4]; 65536];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = neo_color_to_rgba(i as u16, shadow);
    }
    lut.into_boxed_slice().try_into().expect("65536 entries")
}
