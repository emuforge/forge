//! Sprites: where they show, their sizes, the four on a line, the end of the list, coincidence
//! and the status that they leave.

mod common;

use common::*;

/// Graphics I with a transparent pattern plane, backdrop 1, the sprites' attributes and one
/// solid 8 x 8 pattern (name 0), written while the display is blanked, so that no line has seen a
/// half-written table. The display is turned on and a frame goes by (turned on in the middle of a
/// line, the search starts in the middle of the list), and then the status is cleared.
fn scene(sprites: &[u8]) -> Rig {
    let mut rig = Rig::graphics1(1);
    rig.reg(1, 0x80);
    rig.write(SPRITE_PATTERNS, &[0xFF; 8]);
    rig.write(SPRITES, sprites);
    rig.reg(1, 0xC0);
    rig.frame();
    rig.status();
    rig
}

fn drawn(p: &[u8], colour: u8) -> Vec<(usize, usize)> {
    (0..192 * 256).filter(|&i| p[i] == colour).map(|i| (i % 256, i / 256)).collect()
}

fn bounds(points: &[(usize, usize)]) -> (usize, usize, usize, usize) {
    let x0 = points.iter().map(|p| p.0).min().unwrap();
    let x1 = points.iter().map(|p| p.0).max().unwrap();
    let y0 = points.iter().map(|p| p.1).min().unwrap();
    let y1 = points.iter().map(|p| p.1).max().unwrap();
    (x0, x1, y0, y1)
}

#[test]
fn a_sprite_shows_one_line_below_its_vertical_position() {
    let mut rig = scene(&[10, 20, 0, 15, 208]);
    let p = rig.frame();
    let points = drawn(&p, 15);
    assert_eq!(points.len(), 64);
    assert_eq!(bounds(&points), (20, 27, 11, 18));
}

#[test]
fn a_vertical_position_of_255_shows_from_the_top_line() {
    let mut rig = scene(&[255, 0, 0, 15, 208]);
    let p = rig.frame();
    assert_eq!(bounds(&drawn(&p, 15)), (0, 7, 0, 7));
}

#[test]
fn a_sprite_above_the_screen_shows_its_lower_rows_from_the_top_line() {
    let mut rig = scene(&[250, 0, 0, 15, 208]);
    let p = rig.frame();
    assert_eq!(bounds(&drawn(&p, 15)), (0, 7, 0, 2));
}

#[test]
fn the_early_clock_bit_moves_a_sprite_32_dots_to_the_left() {
    let mut rig = scene(&[10, 36, 0, 0x8F, 208]);
    let p = rig.frame();
    assert_eq!(bounds(&drawn(&p, 15)), (4, 11, 11, 18));
}

#[test]
fn a_sprite_at_the_right_edge_is_cut_by_the_border() {
    let mut rig = scene(&[10, 252, 0, 15, 208]);
    let p = rig.frame();
    assert_eq!(bounds(&drawn(&p, 15)), (252, 255, 11, 18));
}

#[test]
fn a_16_by_16_sprite_takes_its_left_column_then_its_right_from_four_blocks() {
    let mut rig = scene(&[10, 20, 5, 15, 208]);
    // Name 5 is read as 4: its left column has bit 7 set, its right bit 0.
    rig.write(SPRITE_PATTERNS + 4 * 8, &[0x80; 16]);
    rig.write(SPRITE_PATTERNS + 4 * 8 + 16, &[0x01; 16]);
    rig.reg(1, 0xC2);
    let p = rig.frame();
    for y in 11..27 {
        assert_eq!(px(&p, 20, y), 15);
        assert_eq!(px(&p, 35, y), 15);
        assert!((21..35).all(|x| px(&p, x, y) == 1), "line {y}");
    }
    assert_eq!(px(&p, 20, 27), 1);
}

#[test]
fn a_magnified_sprite_draws_each_bit_as_two_by_two_dots() {
    let mut rig = scene(&[10, 20, 1, 15, 208]);
    rig.write(SPRITE_PATTERNS + 8, &[0x80, 0x00, 0x01, 0, 0, 0, 0, 0]);
    rig.reg(1, 0xC1);
    let p = rig.frame();
    let points = drawn(&p, 15);
    assert_eq!(
        points,
        vec![(20, 11), (21, 11), (20, 12), (21, 12), (34, 15), (35, 15), (34, 16), (35, 16)]
    );
}

#[test]
fn only_four_sprites_show_on_a_line_and_the_fifth_sets_its_flag_and_number() {
    let mut sat = Vec::new();
    for i in 0..5u8 {
        sat.extend([50, 40 * i, 0, 2 + i]);
    }
    sat.push(208);
    let mut rig = scene(&sat);
    let p = rig.frame();
    for i in 0..4 {
        assert_eq!(px(&p, 40 * i, 51), 2 + i as u8);
    }
    assert_eq!(px(&p, 160, 51), 1, "the fifth is not drawn");
    let status = rig.status();
    assert_eq!(status & 0x40, 0x40);
    assert_eq!(status & 0x1F, 4);
}

#[test]
fn the_fifth_sprite_flag_is_not_set_while_the_frame_flag_is() {
    let mut sat = Vec::new();
    for i in 0..4u8 {
        sat.extend([50, 40 * i, 0, 2]);
    }
    sat.extend([100, 0, 0, 2, 208]);
    let mut rig = scene(&sat);
    rig.frame();
    // The frame flag is set and stays set: sprite 4 moves onto the line of the other four.
    rig.write(SPRITES + 16, &[50]);
    let p = rig.frame();
    assert_eq!(px(&p, 0, 51), 2);
    // No fifth sprite flag, and the number goes on following where the search stops.
    assert_eq!(rig.status(), 0x80 | 5);
}

#[test]
fn a_vertical_position_of_208_ends_the_list_and_its_number_is_in_the_status() {
    let mut rig = scene(&[10, 0, 0, 15, 20, 0, 0, 15, 30, 0, 0, 15, 208, 0, 0, 15, 40, 0, 0, 15]);
    let p = rig.frame();
    assert_eq!(bounds(&drawn(&p, 15)), (0, 7, 11, 38));
    assert_eq!(rig.status(), 0x80 | 3);
}

#[test]
fn without_an_end_the_status_number_is_31() {
    let mut sat = Vec::new();
    // Four sprites at most on a line, and none at 208.
    for i in 0..32u8 {
        sat.extend([100 + 2 * i, 16 * (i % 16), 0, 0]);
    }
    let mut rig = scene(&sat);
    rig.frame();
    assert_eq!(rig.status(), 0x80 | 31);
}

#[test]
fn two_sprites_with_a_pixel_on_the_same_dot_set_the_coincidence_flag() {
    let mut rig = scene(&[10, 20, 0, 15, 15, 27, 0, 3, 208]);
    let p = rig.frame();
    assert_eq!(px(&p, 27, 16), 15, "sprite 0 is in front");
    assert_eq!(px(&p, 28, 16), 3);
    assert_eq!(rig.status() & 0x20, 0x20);
    assert_eq!(rig.status() & 0x20, 0, "a read clears it");
}

#[test]
fn sprites_next_to_each_other_do_not_coincide() {
    let mut rig = scene(&[10, 20, 0, 15, 10, 28, 0, 3, 208]);
    rig.frame();
    assert_eq!(rig.status() & 0x20, 0);
}

#[test]
fn a_sprite_of_colour_0_is_transparent_but_coincides() {
    let mut rig = scene(&[10, 20, 0, 0, 10, 24, 0, 6, 208]);
    let p = rig.frame();
    assert_eq!(px(&p, 22, 11), 1, "colour 0 shows what is behind");
    assert_eq!(px(&p, 26, 11), 6, "and the next sprite through it");
    assert_eq!(rig.status() & 0x20, 0x20);
}

#[test]
fn a_fifth_sprite_that_is_not_drawn_does_not_coincide() {
    let mut sat = Vec::new();
    for i in 0..4u8 {
        sat.extend([50, 40 * i, 0, 2]);
    }
    sat.extend([50, 4, 0, 3, 208]);
    let mut rig = scene(&sat);
    rig.frame();
    let status = rig.status();
    assert_eq!(status & 0x60, 0x40);
}

#[test]
fn sprites_are_not_drawn_in_text_mode() {
    let mut rig = scene(&[10, 20, 0, 15, 208]);
    rig.reg(7, 0x41);
    rig.reg(1, 0xD0);
    let p = rig.frame();
    assert!(drawn(&p, 15).is_empty());
}

#[test]
fn sprites_are_drawn_over_patterns_and_patterns_over_the_backdrop() {
    let mut rig = scene(&[10, 4, 0, 15, 208]);
    rig.write(NAMES + 32, &[1, 1]);
    rig.write(PATTERNS + 8, &[0xFF; 8]);
    rig.write(COLOURS, &[0x70]);
    let p = rig.frame();
    assert_eq!(&row(&p, 12)[..14], &[7, 7, 7, 7, 15, 15, 15, 15, 15, 15, 15, 15, 7, 7]);
    assert_eq!(px(&p, 16, 12), 1);
}
