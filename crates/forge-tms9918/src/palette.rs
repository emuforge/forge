//! The colours, made from TI's published voltages.

/// Y, R-Y and B-Y of colours 1 to 15, as fractions of the white-to-black swing: the TMS9928A and
/// TMS9929A columns of table 2-3 of TI's "TMS9918A/TMS9928A/TMS9929A Video Display Processors"
/// data manual (1982). Colour 0 is transparent and has none.
const VOLTAGES: [[f64; 3]; 15] = [
    [0.00, 0.47, 0.47],
    [0.53, 0.07, 0.20],
    [0.67, 0.17, 0.27],
    [0.40, 0.40, 1.00],
    [0.53, 0.43, 0.93],
    [0.47, 0.83, 0.30],
    [0.73, 0.00, 0.70],
    [0.53, 0.93, 0.27],
    [0.67, 0.93, 0.27],
    [0.73, 0.57, 0.07],
    [0.80, 0.57, 0.17],
    [0.47, 0.13, 0.23],
    [0.53, 0.73, 0.67],
    [0.80, 0.47, 0.47],
    [1.00, 0.47, 0.47],
];

/// The colour-difference outputs' level for no colour: black, gray and white have 0.47 on both
/// (table 2-3).
const NO_COLOUR: f64 = 0.47;

/// RGB for each colour number, made from TI's published luminance and colour-difference voltages.
///
/// The formula is TI's, from its application report SPPA004A, "TMS9928/29 and TMS9128/29 Interface
/// to Color Monitors": the VDP's R-Y output is R-Y divided by 1.14 and its B-Y output B-Y divided
/// by 2.03 ("in conformance to standard industry practice"), and G = (Y - (0.30 R + 0.11 B)) /
/// 0.59 from "the NTSC equation Y = .3R + .11B + .59G". So, with the table's values less the
/// no-colour level:
///
/// - R = Y + 1.14 (R-Y)
/// - B = Y + 2.03 (B-Y)
/// - G = (Y - 0.30 R - 0.11 B) / 0.59
///
/// each limited to 0 to 1 and scaled to 255. Colour 0, transparent, is black where nothing is
/// behind it (data manual, section 2.4), as colour 1 is.
///
/// The TMS9918A of the SG-1000 makes composite video itself, and TI gives its colours only as a
/// luminance and a chrominance amplitude, without the phase; these colours are the ones its
/// TMS9928A and TMS9929A siblings encode.
#[must_use]
pub fn palette() -> [[u8; 3]; 16] {
    let mut colours = [[0; 3]; 16];
    for (colour, &[y, r_y, b_y]) in colours[1..].iter_mut().zip(&VOLTAGES) {
        let r = y + 1.14 * (r_y - NO_COLOUR);
        let b = y + 2.03 * (b_y - NO_COLOUR);
        let g = (y - 0.30 * r - 0.11 * b) / 0.59;
        *colour = [r, g, b].map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    colours
}
