//! Savestates, and the palette.

mod common;

use common::*;
use forge_state::{StateIo, Stateful};
use forge_tms9918::{Vdp, Video, palette};

fn save(vdp: &mut Vdp) -> Vec<u8> {
    let mut io = StateIo::save();
    vdp.state(&mut io);
    io.into_bytes()
}

fn load(vdp: &mut Vdp, bytes: Vec<u8>) -> Result<(), String> {
    let mut io = StateIo::load(bytes);
    vdp.state(&mut io);
    io.failed().map_or(Ok(()), |why| Err(why.to_string()))
}

/// A busy scene: a pattern on every column, and sprites.
fn scene() -> Rig {
    let mut rig = Rig::graphics1(4);
    let names: Vec<u8> = (0..768).map(|i| (i % 7) as u8).collect();
    rig.write(NAMES, &names);
    rig.write(
        PATTERNS,
        &[0x81, 0x42, 0x24, 0x18, 0x18, 0x24, 0x42, 0x81, 0xFF, 0, 0xFF, 0, 0xF0, 0x0F, 0xAA, 0x55],
    );
    rig.write(COLOURS, &[0x6A]);
    rig.write(SPRITE_PATTERNS, &[0xFF; 8]);
    rig.write(SPRITES, &[40, 40, 0, 15, 44, 44, 0, 3, 208]);
    rig.reg(1, 0xE0);
    rig
}

#[test]
fn a_state_saved_in_the_middle_of_a_line_goes_on_as_the_vdp_it_came_from() {
    let mut rig = scene();
    rig.frame();
    let middle = rig.line_start(42) + 301;
    rig.vdp.run_to(middle);
    rig.vdp.write_data(0x77, middle);
    let bytes = save(&mut rig.vdp);
    let mut copy = Vdp::new(Video::Ntsc);
    load(&mut copy, bytes).unwrap();
    let end = rig.vdp.frame_end() + rig.vdp.frame_length();
    for vdp in [&mut rig.vdp, &mut copy] {
        vdp.write_control(0x07, middle + 500);
        vdp.write_control(0x87, middle + 600);
    }
    rig.vdp.run_to(end);
    copy.run_to(end);
    assert_eq!(rig.vdp.picture().pixels, copy.picture().pixels);
    assert_eq!(rig.vdp.read_status(end + 1), copy.read_status(end + 1));
    assert_eq!(save(&mut rig.vdp), save(&mut copy));
}

#[test]
fn a_state_saved_at_the_end_of_a_frame_has_that_frames_picture() {
    let mut rig = scene();
    let picture = rig.frame();
    let bytes = save(&mut rig.vdp);
    let mut copy = Vdp::new(Video::Ntsc);
    load(&mut copy, bytes).unwrap();
    assert_eq!(copy.picture().pixels, &picture[..]);
}

#[test]
fn a_state_of_the_other_video_standard_is_refused() {
    let mut rig = scene();
    let bytes = save(&mut rig.vdp);
    let mut pal = Vdp::new(Video::Pal);
    assert!(load(&mut pal, bytes).is_err());
}

#[test]
fn a_damaged_state_is_refused() {
    let mut rig = scene();
    let mut bytes = save(&mut rig.vdp);
    // The first register byte, after the section's header, the standard and the memory.
    bytes[16 + 1 + 0x4000] = 0xFF;
    let mut copy = Vdp::new(Video::Ntsc);
    assert!(load(&mut copy, bytes).is_err());
}

/// When this fails, what is in a state changed: give the section a new version, and still read
/// the one before.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    let mut vdp = Vdp::new(Video::Ntsc);
    vdp.state(&mut io);
    assert_eq!(io.shape_hash(), 5177235060642512216);
}

#[test]
fn the_palette_has_black_gray_and_white_where_ti_puts_them() {
    let p = palette();
    assert_eq!(p[0], [0, 0, 0]);
    assert_eq!(p[1], [0, 0, 0]);
    assert_eq!(p[14], [204, 204, 204]);
    assert_eq!(p[15], [255, 255, 255]);
}

#[test]
fn the_palette_follows_tis_formula_for_the_colours() {
    // Dark blue: Y 0.40, R-Y 0.40, B-Y 1.00. R = 0.40 + 1.14 (0.40 - 0.47) = 0.320, B = 0.40 +
    // 2.03 (1.00 - 0.47) = 1.476 (limited to 1), G = (0.40 - 0.30 R - 0.11 B) / 0.59 = 0.240.
    assert_eq!(palette()[4], [82, 61, 255]);
    // Medium red is redder than dark red, and light green brighter than medium green.
    let p = palette();
    assert!(p[8][0] >= p[6][0]);
    assert!(p[3][1] >= p[2][1]);
}
