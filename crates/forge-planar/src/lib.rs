//! Bit-planar tile rows to the colour numbers of their 8 dots, all at once (see `README.md`).
//!
//! A row of a plane is a byte with the leftmost dot in bit 7. The result holds the 8 dots in the
//! 8 bytes of a `u64`, the leftmost in the lowest byte, so that `(dots >> (8 * x)) as u8` is dot
//! `x` and `dots.to_le_bytes()` all of them in order.
#![forbid(unsafe_code)]

/// Each bit of a byte in a byte of its own: bit 7 (the leftmost dot) in the lowest byte, as 0 or 1.
pub const SPREAD: [u64; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut dot = 0;
        while dot < 8 {
            table[byte] |= ((byte as u64 >> (7 - dot)) & 1) << (8 * dot);
            dot += 1;
        }
        byte += 1;
    }
    table
};

/// The 8 bits of `byte`, each as 0 or 1 in a byte of its own, the leftmost dot (bit 7) lowest.
#[inline(always)]
#[must_use]
pub fn spread(byte: u8) -> u64 {
    SPREAD[usize::from(byte)]
}

/// The colour numbers (0 to 3) of a row of two planes: bit 0 from `p0`, bit 1 from `p1`.
#[inline(always)]
#[must_use]
pub fn planes2(p0: u8, p1: u8) -> u64 {
    spread(p0) | (spread(p1) << 1)
}

/// The colour numbers (0 to 15) of a row of four planes: bit `p` from plane `p`.
#[inline(always)]
#[must_use]
pub fn planes4(planes: [u8; 4]) -> u64 {
    let [a, b, c, d] = planes.map(spread);
    a | (b << 1) | (c << 2) | (d << 3)
}

/// A row of one plane in two colours: `c1` where `pattern` has a 1 and `c0` where it has a 0. The
/// colours are whole bytes. In each byte, `c0 ^ (bit × (c0 ^ c1))`: the product has no carry, as
/// each byte of [`SPREAD`] is 0 or 1.
#[inline(always)]
#[must_use]
pub fn two_colours(pattern: u8, c0: u8, c1: u8) -> u64 {
    let (c0, c1) = (u64::from(c0), u64::from(c1));
    (c0 * 0x0101_0101_0101_0101) ^ (spread(pattern) * (c0 ^ c1))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dot `x` (0 the leftmost) of a plane: bit 7 - x.
    fn bit(plane: u8, x: usize) -> u8 {
        (plane >> (7 - x)) & 1
    }

    fn dot(dots: u64, x: usize) -> u8 {
        (dots >> (8 * x)) as u8
    }

    #[test]
    fn two_planes_give_each_dot_as_its_bits_alone_for_every_pair_of_bytes() {
        for p0 in 0..=255 {
            for p1 in 0..=255 {
                let dots = planes2(p0, p1);
                for x in 0..8 {
                    assert_eq!(dot(dots, x), bit(p0, x) | (bit(p1, x) << 1), "{p0} {p1} dot {x}");
                }
            }
        }
    }

    #[test]
    fn four_planes_give_each_dot_as_its_bits_alone() {
        // Every byte in each plane, with every byte in a second and patterns in the other two:
        // each plane is ORed into bits of its own.
        for p in 0..4 {
            for q in (0..4).filter(|&q| q != p) {
                for byte in 0..=255 {
                    for other in 0..=255 {
                        for rest in [0x00, 0xA5] {
                            let mut planes = [rest; 4];
                            planes[q] = other;
                            planes[p] = byte;
                            let dots = planes4(planes);
                            for x in 0..8 {
                                let alone: u8 = (0..4).map(|i| bit(planes[i], x) << i).sum();
                                assert_eq!(dot(dots, x), alone, "{planes:?} dot {x}");
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn two_colours_give_each_dot_its_colour_for_every_pattern_and_pair_of_bytes() {
        for pattern in 0..=255 {
            for c0 in 0..=255 {
                for c1 in [0, 1, 7, 15, 16, 128, 255, c0, !c0] {
                    let dots = two_colours(pattern, c0, c1);
                    for x in 0..8 {
                        let want = if bit(pattern, x) == 1 { c1 } else { c0 };
                        assert_eq!(dot(dots, x), want, "{pattern} {c0} {c1} dot {x}");
                    }
                }
            }
        }
    }
}
