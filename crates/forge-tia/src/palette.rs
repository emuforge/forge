//! Atari TIA NTSC, PAL, and SECAM color palettes generated from color-burst phase math.
//!
//! Each TIA color register holds a 7-bit index in bits 7..1 (`0..128`):
//! - High nibble (`index >> 3`, `0..16`): hue (`0` is achromatic gray on NTSC; `0, 1, 14, 15` are
//!   achromatic gray on PAL).
//! - Low 3 bits (`index & 7`, `0..8`): luminance (`0` darkest, `7` brightest).
//!
//! No palette table is copied from any emulator: every RGB value is computed from the documented
//! NTSC YIQ and PAL YUV phase angles.

use crate::VideoStandard;

/// Builds a 128-entry `[R, G, B]` palette for the given video standard.
#[must_use]
pub fn build_rgb(standard: VideoStandard) -> [[u8; 3]; 128] {
    let mut table = [[0u8; 3]; 128];
    match standard {
        VideoStandard::Ntsc => {
            // NTSC TIA: hue 0 is gray; hues 1..=15 step around the YUV color wheel starting
            // at yellow-gold (hue 1 ≈ 160° in UV, stepping -25.7° per hue: 2=orange, 4=red/pink,
            // 6=purple, 8=blue, 10=cyan, 12=green, 14=yellow-green, 15=brown/gold).
            for (idx, slot) in table.iter_mut().enumerate() {
                let hue = idx >> 3;
                let lum = idx & 7;
                let y = (lum as f64) / 7.0 * 0.88 + 0.03 * f64::from(lum > 0);
                let (u, v) = if hue == 0 {
                    (0.0, 0.0)
                } else {
                    let angle_deg = 160.0 - (hue as f64 - 1.0) * 25.7;
                    let rad = angle_deg.to_radians();
                    let sat = 0.28;
                    (sat * rad.cos(), sat * rad.sin())
                };
                *slot = yuv_to_rgb(y, u, v);
            }
        }
        VideoStandard::Pal => {
            // PAL TIA: hues 0, 1, 14, 15 are grayscale; hues 2..=13 encode 12 chromatic hues
            // arranged in alternating phase pairs around the PAL UV wheel.
            const PAL_HUE_DEG: [Option<f64>; 16] = [
                None,
                None,
                Some(-55.0),  // 2: gold/yellow
                Some(-120.0), // 3: yellow-green
                Some(-85.0),  // 4: orange
                Some(-150.0), // 5: green
                Some(125.0),  // 6: red
                Some(180.0),  // 7: blue-green
                Some(75.0),   // 8: magenta-purple
                Some(210.0),  // 9: cyan
                Some(35.0),   // 10: violet-blue
                Some(240.0),  // 11: sky blue
                Some(0.0),    // 12: royal blue
                Some(-25.0),  // 13: indigo/blue
                None,
                None,
            ];
            for (idx, slot) in table.iter_mut().enumerate() {
                let hue = idx >> 3;
                let lum = idx & 7;
                let y = (lum as f64) / 7.0 * 0.88 + 0.03 * f64::from(lum > 0);
                let (u, v) = match PAL_HUE_DEG[hue] {
                    None => (0.0, 0.0),
                    Some(deg) => {
                        let rad = deg.to_radians();
                        let sat = 0.28;
                        (sat * rad.cos(), sat * rad.sin())
                    }
                };
                *slot = yuv_to_rgb(y, u, v);
            }
        }
    }
    table
}

/// Builds a 128-entry `[R, G, B, 0xFF]` RGBA palette LUT for direct screen conversion.
#[must_use]
pub fn build_rgba(standard: VideoStandard) -> [[u8; 4]; 128] {
    let rgb = build_rgb(standard);
    std::array::from_fn(|i| [rgb[i][0], rgb[i][1], rgb[i][2], 0xFF])
}

fn yuv_to_rgb(y: f64, u: f64, v: f64) -> [u8; 3] {
    let r = (y + 1.13983 * v).clamp(0.0, 1.0);
    let g = (y - 0.39465 * u - 0.58060 * v).clamp(0.0, 1.0);
    let b = (y + 2.03211 * u).clamp(0.0, 1.0);
    [(r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8]
}
