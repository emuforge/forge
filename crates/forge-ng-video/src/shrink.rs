//! Mathematically generated L0 vertical sprite-shrink table and horizontal
//! sprite-shrink tables.
//!
//! Source: NeoGeo Development Wiki (`wiki.neogeodev.org`), "L0 ROM" and
//! "Sprite shrinking".
//!
//! No bytes from SNK's `000-lo.lo` mask ROM are used. Instead, each of the 256
//! vertical shrink tables (`v = 0..=255`) maps rendered lines `0..=v` across
//! the 256 source lines (16 tiles × 16 rows) of the top half of a sprite using
//! uniform scaling. The bottom half (lines `256..=511`) reads the table in
//! reverse and XORs the tile index with 31 and pixel row with 15, matching LSPC2
//! hardware addressing.

/// Generate the 64 KiB L0 vertical shrink table (256 shrink values × 256 lines).
///
/// Each byte encodes `(tile_index_0_to_15 << 4) | pixel_row_0_to_15`.
/// Entries with `line > v_shrink` are filled with `0xFF`.
pub fn generate_l0_table() -> Box<[u8; 65536]> {
    let mut table = vec![0xFFu8; 65536];
    for v in 0usize..256 {
        let base = v * 256;
        let height = v + 1;
        for line in 0..height {
            // Map line in 0..height uniformly across 0..256.
            // At v = 255 (height = 256), src_line == line (exact 1:1 identity).
            let src_line = (line * 256) / height;
            table[base + line] = src_line as u8;
        }
    }
    table.into_boxed_slice().try_into().expect("65536 bytes")
}

/// Horizontal shrink pixel-selection tables for widths `1..=16` (`h_shrink = 0..=15`).
///
/// Neo Geo horizontal shrinking drops pixels symmetrically across the 16-pixel
/// tile width as `h_shrink` decreases from 15 (full 16 pixels) to 0 (1 pixel).
/// Entry `[h][dx]` gives the source pixel column `0..=15` for output pixel `dx`
/// (`0..=h`).
pub const H_SHRINK_COLS: [[u8; 16]; 16] = build_h_shrink_tables();

const fn build_h_shrink_tables() -> [[u8; 16]; 16] {
    // Symmetric pixel-keep priority order documented for Neo Geo LSPC horizontal
    // shrinking: keeps center and evenly spaced columns as width shrinks.
    const ORDER: [u8; 16] = [8, 0, 12, 4, 10, 2, 14, 6, 9, 1, 13, 5, 11, 3, 15, 7];

    let mut out = [[0u8; 16]; 16];
    let mut h = 0usize;
    while h < 16 {
        let width = h + 1;
        // Mark the `width` highest-priority source columns as kept.
        let mut kept = [false; 16];
        let mut i = 0;
        while i < width {
            kept[ORDER[i] as usize] = true;
            i += 1;
        }
        // Compact kept columns in ascending x order into out[h][0..width].
        let mut col = 0usize;
        let mut dst = 0usize;
        while col < 16 {
            if kept[col] {
                out[h][dst] = col as u8;
                dst += 1;
            }
            col += 1;
        }
        h += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn l0_table_full_height_is_identity() {
        let l0 = generate_l0_table();
        for line in 0..256 {
            assert_eq!(l0[0xFF * 256 + line], line as u8);
        }
    }

    #[test]
    fn h_shrink_full_width_is_identity_and_monotonic() {
        for (x, &col) in H_SHRINK_COLS[15].iter().enumerate() {
            assert_eq!(col, x as u8);
        }
        for (h, row) in H_SHRINK_COLS.iter().enumerate() {
            let width = h + 1;
            for i in 1..width {
                assert!(row[i] > row[i - 1], "columns must be strictly increasing for h={h}");
            }
        }
    }
}
