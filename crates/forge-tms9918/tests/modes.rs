//! What each mode draws from small setups of memory.

mod common;

use common::*;
use forge_tms9918::Video;

#[test]
fn graphics_1_draws_a_name_with_its_group_colours_and_the_backdrop_where_they_are_0() {
    let mut rig = Rig::graphics1(4);
    // Row 2, column 3 has name 9, in colour group 1 (names 8 to 15).
    rig.write(NAMES + 2 * 32 + 3, &[9]);
    rig.write(PATTERNS + 9 * 8, &[0xF0; 8]);
    rig.write(COLOURS + 1, &[0x6A]);
    let p = rig.frame();
    for y in 16..24 {
        assert_eq!(&row(&p, y)[24..32], &[6, 6, 6, 6, 10, 10, 10, 10]);
        assert_eq!(px(&p, 23, y), 4);
        assert_eq!(px(&p, 32, y), 4);
    }
    // Name 0 is in group 0, whose colours are 0: the backdrop.
    assert!(row(&p, 0).iter().all(|&c| c == 4));
}

#[test]
fn graphics_2_uses_a_pattern_and_colour_byte_for_each_third_of_the_screen() {
    let mut rig = Rig::graphics1(4);
    rig.reg(0, 0x02);
    rig.reg(3, 0xFF);
    rig.reg(4, 0x03);
    // Row 9 is in the second third: name 5 there reads $0800 + 5 * 8 and $2800 + 5 * 8.
    rig.write(NAMES + 9 * 32, &[5]);
    rig.write(0x0800 + 5 * 8 + 1, &[0xFF]);
    rig.write(COLOURS + 0x0800 + 5 * 8 + 1, &[0x31]);
    let p = rig.frame();
    assert!(row(&p, 73)[..8].iter().all(|&c| c == 3));
    assert!(row(&p, 72)[..8].iter().all(|&c| c == 4));
}

#[test]
fn graphics_2_ands_the_low_bits_of_registers_3_and_4_with_the_address() {
    let mut rig = Rig::graphics1(4);
    rig.reg(0, 0x02);
    // Register 4 = 0: every third reads the first pattern table. Register 3 = $80: colours fold
    // onto the table's first 64 bytes.
    rig.reg(3, 0x80);
    rig.reg(4, 0x00);
    rig.write(NAMES + 9 * 32, &[5]);
    rig.write(5 * 8 + 1, &[0x0F]);
    rig.write(COLOURS + ((5 * 8 + 1) & 0x3F), &[0x50]);
    let p = rig.frame();
    assert_eq!(&row(&p, 73)[..8], &[4, 4, 4, 4, 5, 5, 5, 5]);
}

#[test]
fn multicolour_draws_4_by_4_blocks_with_the_high_four_bits_on_the_left() {
    let mut rig = Rig::graphics1(4);
    rig.reg(4, 0x01);
    rig.reg(1, 0xC8);
    // Row 1, column 2: name 3, whose bytes 2 and 3 are this row's.
    rig.write(NAMES + 32 + 2, &[3]);
    rig.write(0x0800 + 3 * 8 + 2, &[0x9C, 0x50]);
    let p = rig.frame();
    for y in 8..12 {
        assert_eq!(&row(&p, y)[16..24], &[9, 9, 9, 9, 12, 12, 12, 12]);
    }
    for y in 12..16 {
        assert_eq!(&row(&p, y)[16..24], &[5, 5, 5, 5, 4, 4, 4, 4]);
    }
}

#[test]
fn text_mode_draws_40_characters_of_6_dots_from_6_dots_into_the_picture() {
    let mut rig = Rig::graphics1(0);
    rig.reg(2, 0x00);
    rig.reg(4, 0x01);
    rig.reg(7, 0xF4);
    rig.write(1, &[1]);
    // The low two bits are not drawn.
    rig.write(0x0800 + 8, &[0b1010_0111]);
    rig.reg(1, 0xD0);
    let p = rig.frame();
    assert!(row(&p, 0)[..12].iter().all(|&c| c == 4));
    assert_eq!(&row(&p, 0)[12..18], &[15, 4, 15, 4, 4, 15]);
    assert!(row(&p, 0)[246..].iter().all(|&c| c == 4));
}

#[test]
fn text_mode_with_m3_reads_the_pattern_table_of_each_third() {
    let mut rig = Rig::graphics1(0);
    rig.reg(0, 0x02);
    rig.reg(2, 0x00);
    rig.reg(4, 0x07);
    rig.reg(7, 0xF4);
    rig.write(8 * 40, &[2]);
    rig.write(0x2000 + 0x0800 + 2 * 8, &[0xFC]);
    rig.reg(1, 0xD0);
    let p = rig.frame();
    assert_eq!(&row(&p, 64)[4..14], &[4, 4, 15, 15, 15, 15, 15, 15, 4, 4]);
}

#[test]
fn multicolour_with_m3_reads_the_pattern_table_of_each_third() {
    let mut rig = Rig::graphics1(4);
    rig.reg(0, 0x02);
    rig.reg(4, 0x07);
    rig.write(NAMES + 8 * 32, &[2]);
    rig.write(0x2000 + 0x0800 + 2 * 8, &[0x9C]);
    rig.reg(1, 0xC8);
    let p = rig.frame();
    assert_eq!(&row(&p, 64)[..8], &[9, 9, 9, 9, 12, 12, 12, 12]);
}

#[test]
fn m1_with_m2_draws_four_dots_of_the_text_colour_and_two_of_the_backdrop() {
    let mut rig = Rig::graphics1(0);
    rig.reg(7, 0xF4);
    rig.reg(1, 0xD8);
    let p = rig.frame();
    for y in [0, 100, 191] {
        assert_eq!(
            &row(&p, y)[..18],
            &[4, 4, 4, 4, 4, 4, 15, 15, 15, 15, 4, 4, 15, 15, 15, 15, 4, 4]
        );
    }
}

#[test]
fn a_blanked_screen_shows_only_the_backdrop_and_no_sprites() {
    let mut rig = Rig::graphics1(7);
    rig.write(NAMES, &[1; 768]);
    rig.write(PATTERNS + 8, &[0xFF; 8]);
    rig.write(COLOURS, &[0xF0]);
    rig.write(SPRITES, &[10, 10, 0, 15, 208]);
    rig.write(SPRITE_PATTERNS, &[0xFF; 8]);
    rig.reg(1, 0x80);
    let p = rig.frame();
    assert!(p.iter().all(|&c| c == 7));
}

#[test]
fn a_transparent_backdrop_is_colour_0_which_the_palette_makes_black() {
    let mut rig = Rig::graphics1(0);
    let p = rig.frame();
    assert!(p.iter().all(|&c| c == 0));
    assert_eq!(forge_tms9918::palette()[0], [0, 0, 0]);
}

#[test]
fn the_pal_chip_draws_the_same_picture() {
    let mut rig = Rig::new(Video::Pal);
    rig.reg(2, 6);
    rig.reg(3, 0x80);
    rig.reg(5, 0x36);
    rig.reg(7, 4);
    rig.write(SPRITES, &[208]);
    rig.write(NAMES + 2 * 32 + 3, &[9]);
    rig.write(9 * 8, &[0xF0; 8]);
    rig.write(COLOURS + 1, &[0x6A]);
    rig.reg(1, 0xC0);
    let p = rig.frame();
    assert_eq!(&row(&p, 20)[24..32], &[6, 6, 6, 6, 10, 10, 10, 10]);
}
