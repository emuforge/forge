//! When in a line the VDP does what: its memory slots, the loads of its shift register, and the
//! slots that it leaves to the CPU.
//!
//! A line has 342 dots, two input clocks each. The VDP's own horizontal counter counts 0 to 295
//! and then 466 to 511 (Sergio Maggi's 1978 "9918 address select / RAM data load timing"
//! diagram, from Karl Guttag's documents: its scale jumps from 295 to 466). Here a dot is its
//! place in the line, 0 to 341: counts from 466 are dots `count - 170`.
//!
//! A memory cycle is two dots (TI data manual, section 2.1.5: "a memory cycle takes about 372
//! nanoseconds", and a dot is 186 ns, section 5.5), so every slot is on an even dot.

/// Dots in a line.
pub const DOTS: u16 = 342;

/// The first dot of the 256 that the picture has: the left border of the graphics and
/// multicolour modes is 13 dots (TI data manual, table 3-3), counted from count 0, where the
/// blanking ends (Maggi's diagram: blanking from count 284 to 0, the 58 dots that table 3-3
/// gives to blanking and sync).
pub const PICTURE_START: u16 = 13;

/// The first dot of text mode's 240: its left border is 19 dots (TI data manual, table 3-3), so
/// in the picture it starts 6 dots after the graphics modes' first.
pub const TEXT_START: u16 = 19;

/// The dot where the evaluation of the sprites for the line after next begins (sprite 0's
/// vertical position is read here), and the list of the one before is forgotten. Maggi's
/// diagram reads eight vertical positions at counts 496 to 510, ahead of the line.
pub const EVAL_START: u16 = 326;

/// What the VDP does in a dot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Nothing that can be seen.
    Idle,
    /// Reads the name of this column (graphics modes) or character (text mode).
    Name,
    /// Reads the colour byte of the column (Graphics I and II).
    Colour,
    /// Reads the pattern byte of the column or character.
    Pattern,
    /// Moves the fetched bytes into the shift register, whose first pixel is this dot.
    Load,
    /// Reads the vertical position of this sprite, to see whether it is on the next line.
    Eval(u8),
    /// One of the six reads for a sprite found on the next line: the found sprite (0 to 3) and
    /// which read (see [`Part`]).
    Attr(u8, Part),
}

/// The reads for one sprite of the next line, in their order (Guttag, "Pattern and sprite
/// processing", 1978: vertical position again, horizontal position, name, tag, then one or two
/// pattern bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The vertical position again, which gives the row of the pattern.
    Y,
    /// The horizontal position.
    X,
    /// The pattern's name.
    Name,
    /// The early clock bit and the colour.
    Tag,
    /// The pattern's left byte.
    Left,
    /// The pattern's right byte (16 x 16 sprites only).
    Right,
}

/// The dots of a found sprite's six reads. Maggi's diagram, read to the slot as well as a hand
/// drawing allows (guess where a pulse sits between two marks): sprites 0 and 1 from count 258,
/// sprite 2 around the jump to 466, and sprite 3 before 488.
const ATTR_DOTS: [[u16; 6]; 4] = [
    [258, 260, 262, 264, 266, 268],
    [272, 274, 276, 278, 280, 282],
    [284, 286, 298, 300, 302, 304],
    [306, 308, 310, 312, 314, 316],
];

const PARTS: [Part; 6] = [Part::Y, Part::X, Part::Name, Part::Tag, Part::Left, Part::Right];

/// The slots of the graphics and multicolour modes. In each 8 dots: the name at 0, a free slot
/// at 2, the colour at 4 and the pattern at 6 (Maggi's diagram, and Guttag's "Pattern and sprite
/// processing": name, colour, pattern). Of each four free slots, the first goes to the CPU and
/// three read sprites' vertical positions: sprites 8 to 31 here, as sprites 0 to 7 are read at
/// the end of the line before (the diagram's second row of vertical reads). The column fetched at
/// dot `8c` shows from dot `13 + 8c`.
pub const TILES: [Act; DOTS as usize] = tiles();

const fn tiles() -> [Act; DOTS as usize] {
    let mut acts = [Act::Idle; DOTS as usize];
    let mut c = 0;
    while c < 32 {
        acts[8 * c] = Act::Name;
        acts[8 * c + 4] = Act::Colour;
        acts[8 * c + 6] = Act::Pattern;
        acts[PICTURE_START as usize + 8 * c] = Act::Load;
        if c % 4 != 0 {
            let j = (c / 4) * 3 + (c % 4) - 1;
            acts[8 * c + 2] = Act::Eval(8 + j as u8);
        }
        c += 1;
    }
    let mut k = 0;
    while k < 4 {
        let mut p = 0;
        while p < 6 {
            acts[ATTR_DOTS[k][p] as usize] = Act::Attr(k as u8, PARTS[p]);
            p += 1;
        }
        k += 1;
    }
    let mut i = 0;
    while i < 8 {
        acts[EVAL_START as usize + 2 * i] = Act::Eval(i as u8);
        i += 1;
    }
    acts
}

/// For each dot of [`TILES`], the next dot after it that has an act, or is [`EVAL_START`] (where
/// the sprite search starts again), or [`DOTS`]: the dots in between only draw.
pub const TILES_NEXT: [u16; DOTS as usize] = next_acts(&TILES);

/// The same for [`TEXT`].
pub const TEXT_NEXT: [u16; DOTS as usize] = next_acts(&TEXT);

const fn next_acts(acts: &[Act; DOTS as usize]) -> [u16; DOTS as usize] {
    let mut next = [DOTS; DOTS as usize];
    let mut dot = DOTS as usize - 1;
    let mut after = DOTS;
    loop {
        next[dot] = after;
        if !matches!(acts[dot], Act::Idle) || dot == EVAL_START as usize {
            after = dot as u16;
        }
        if dot == 0 {
            break;
        }
        dot -= 1;
    }
    next
}

/// The slots of text mode. Maggi's diagram has a name, a CPU slot and a pattern in each 6 dots;
/// where they sit against TI's 19-dot left border is not drawn. Here character `c`'s name is read
/// at dot `12 + 6c`, the CPU's slot is at `14 + 6c` and the pattern at `16 + 6c`, so that it is
/// loaded at `19 + 6c` before the next pattern arrives (guess: the latest place that a two-stage
/// pipe as in the graphics modes allows).
pub const TEXT: [Act; DOTS as usize] = text();

const fn text() -> [Act; DOTS as usize] {
    let mut acts = [Act::Idle; DOTS as usize];
    let mut c = 0;
    while c < 40 {
        acts[12 + 6 * c] = Act::Name;
        acts[16 + 6 * c] = Act::Pattern;
        acts[TEXT_START as usize + 6 * c] = Act::Load;
        c += 1;
    }
    acts
}

/// Which slots are the CPU's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CpuSlots {
    /// A line of the graphics modes (or the one before the picture): one in each 32 dots while
    /// the picture is drawn, and some in the blanking (Maggi's diagram, the CPU row: counts 256,
    /// 288 to 294 and 488 to 494). The longest wait is 32 dots, 5.95 microseconds, as the TI data
    /// manual's table 2-2 says.
    Tiles,
    /// Multicolour mode: as [`CpuSlots::Tiles`], and also the colour slot that it does not use
    /// (the TI data manual, section 2.1.5: "at least once out of every four memory cycles").
    Multicolour,
    /// Text mode: one in each three slots while the characters are read (section 2.1.5), and
    /// every other slot before and after them.
    Text,
    /// Blanked, or the border: every other slot (Maggi's "refresh mode": refresh and CPU take
    /// turns).
    Refresh,
    /// The line two before the picture: as [`CpuSlots::Refresh`], but none at the end, where
    /// sprites' vertical positions are read.
    RefreshThenSprites,
}

/// Whether dot `dot` is a CPU slot.
pub const fn is_cpu_slot(slots: CpuSlots, dot: u16) -> bool {
    match slots {
        CpuSlots::Tiles => tiles_cpu(dot),
        CpuSlots::Multicolour => tiles_cpu(dot) || (dot < 256 && dot % 8 == 4),
        CpuSlots::Text => {
            if dot >= 12 && dot < 252 {
                dot % 6 == 2
            } else {
                dot % 4 == 2
            }
        }
        CpuSlots::Refresh => dot % 4 == 2,
        CpuSlots::RefreshThenSprites => dot < EVAL_START && dot % 4 == 2,
    }
}

const fn tiles_cpu(dot: u16) -> bool {
    if dot < 256 {
        dot % 32 == 2
    } else {
        matches!(dot, 256 | 288 | 290 | 292 | 294 | 318 | 320 | 322 | 324)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sprite_has_one_evaluation_slot_in_the_tiles_table() {
        let mut seen = [0; 32];
        for act in TILES {
            if let Act::Eval(i) = act {
                seen[usize::from(i)] += 1;
            }
        }
        assert_eq!(seen, [1; 32]);
    }

    #[test]
    fn no_cpu_slot_falls_on_a_slot_the_vdp_uses_in_the_graphics_modes() {
        for dot in 0..DOTS {
            if is_cpu_slot(CpuSlots::Tiles, dot) {
                assert!(matches!(TILES[usize::from(dot)], Act::Idle), "dot {dot}");
            }
        }
    }

    #[test]
    fn the_cpu_never_waits_more_than_32_dots_in_a_graphics_line() {
        let slots: Vec<u16> = (0..DOTS).filter(|&d| is_cpu_slot(CpuSlots::Tiles, d)).collect();
        for pair in slots.windows(2) {
            assert!(pair[1] - pair[0] <= 32, "{pair:?}");
        }
        assert!(slots[0] + DOTS - slots[slots.len() - 1] <= 32);
    }

    #[test]
    fn text_mode_gives_the_cpu_one_slot_in_three_while_it_reads_characters() {
        for c in 0..40 {
            let base = 12 + 6 * c;
            assert!(!is_cpu_slot(CpuSlots::Text, base));
            assert!(is_cpu_slot(CpuSlots::Text, base + 2));
            assert!(!is_cpu_slot(CpuSlots::Text, base + 4));
            assert_eq!(TEXT[usize::from(base)], Act::Name);
            assert_eq!(TEXT[usize::from(base + 4)], Act::Pattern);
        }
    }
}
