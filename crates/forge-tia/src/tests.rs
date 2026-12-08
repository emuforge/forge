use forge_state::StateIo;

use crate::{
    CLOCKS_PER_LINE, HBLANK_CLOCKS, NTSC_START_LINE, Tia, TiaInputs, VISIBLE_WIDTH, VideoStandard,
};

const LINE: u32 = CLOCKS_PER_LINE as u32;

#[test]
fn playfield_repeat_and_reflect() {
    let mut tia = Tia::new(VideoStandard::Ntsc);
    // Advance to the first captured scanline.
    tia.step_clocks(LINE * u32::from(NTSC_START_LINE));
    tia.write(0x09, 0x00); // COLUBK = 0
    tia.write(0x08, 0x44); // COLUPF = $22
    tia.write(0x0D, 0x10); // PF0 bit 4 -> block 0 (X = 0..4)
    tia.write(0x0E, 0x80); // PF1 bit 7 -> block 4 (X = 16..20)
    tia.write(0x0F, 0x80); // PF2 bit 7 -> block 19 (X = 76..80)
    // Repeated mode (CTRLPF.0 = 0): right half repeats blocks 0, 4, 19 -> X=80..84, 96..100, 156..160.
    tia.step_clocks(LINE);
    let row0 = &tia.picture()[..VISIBLE_WIDTH];
    assert_eq!(row0[0], 0x22);
    assert_eq!(row0[4], 0x00);
    assert_eq!(row0[16], 0x22);
    assert_eq!(row0[76], 0x22);
    assert_eq!(row0[80], 0x22);
    assert_eq!(row0[96], 0x22);
    assert_eq!(row0[156], 0x22);

    // Reflected mode (CTRLPF.0 = 1): right half mirrors -> block 19 at X=80..84, block 0 at X=156..160.
    tia.write(0x0A, 0x01);
    tia.step_clocks(LINE);
    let row1 = &tia.picture()[VISIBLE_WIDTH..2 * VISIBLE_WIDTH];
    assert_eq!(row1[0], 0x22);
    assert_eq!(row1[76], 0x22);
    assert_eq!(row1[80], 0x22);
    assert_eq!(row1[156], 0x22);
    assert_eq!(row1[96], 0x00);
}

#[test]
fn player_position_hmove_and_collision() {
    let mut tia = Tia::new(VideoStandard::Ntsc);
    tia.step_clocks(LINE * u32::from(NTSC_START_LINE));
    tia.write(0x06, 0x28); // COLUP0 = $14
    tia.write(0x07, 0x88); // COLUP1 = $44
    tia.write(0x1B, 0xFF); // GRP0 = all 8 pixels
    tia.write(0x1C, 0xFF); // GRP1 = all 8 pixels

    // Strobe RESP0 at visible X = 12 (hpos = 80) -> appears at X = 12 + 5 = 17.
    tia.step_clocks(u32::from(HBLANK_CLOCKS) + 12);
    tia.write(0x10, 0); // RESP0
    tia.write(0x11, 0); // RESP1 at same spot -> P0-P1 collision!
    tia.step_clocks(LINE - (u32::from(HBLANK_CLOCKS) + 12));

    let row0 = &tia.picture()[..VISIBLE_WIDTH];
    assert_eq!(row0[16], 0x00);
    assert_eq!(row0[17], 0x14);
    assert_eq!(row0[24], 0x14);
    assert_eq!(row0[25], 0x00);
    // CXPPMM ($07) bit 7 = P0-P1 collision.
    assert_eq!(tia.read(0x07, 0x00) & 0x80, 0x80);

    // Clear collisions, move P0 left by 4 (+4 -> $40) and P1 right by 4 (-4 -> $C0) via HMOVE.
    tia.write(0x2C, 0); // CXCLR
    assert_eq!(tia.read(0x07, 0x00) & 0x80, 0x00);
    tia.write(0x20, 0x40); // HMP0 = +4 (left 4 -> X = 13)
    tia.write(0x21, 0xC0); // HMP1 = -4 (right 4 -> X = 21)
    tia.write(0x2A, 0); // HMOVE at hpos = 0
    tia.step_clocks(LINE);

    let row1 = &tia.picture()[VISIBLE_WIDTH..2 * VISIBLE_WIDTH];
    assert_eq!(row1[12], 0x00);
    assert_eq!(row1[13], 0x14); // P0 at 13..21
    assert_eq!(row1[20], 0x14);
    assert_eq!(row1[21], 0x44); // P1 at 21..29
    assert_eq!(row1[28], 0x44);
    assert_eq!(row1[29], 0x00);
    // No longer overlapping!
    assert_eq!(tia.read(0x07, 0x00) & 0x80, 0x00);
}

#[test]
fn vdel_latches_previous_player_pattern() {
    let mut tia = Tia::new(VideoStandard::Ntsc);
    tia.step_clocks(LINE * u32::from(NTSC_START_LINE));
    tia.write(0x06, 0x40); // COLUP0 = $20
    tia.write(0x25, 0x01); // VDELP0 on
    tia.write(0x1B, 0xF0); // GRP0 = left 4 pixels (not yet copied to old!)
    tia.write(0x10, 0); // RESP0 during HBLANK -> X = 3
    tia.step_clocks(LINE);
    // Old pattern was 0, so nothing drawn yet.
    assert_eq!(tia.picture()[3], 0x00);

    // Writing GRP1 latches GRP0 -> GRP0_OLD.
    tia.write(0x1C, 0x00);
    tia.step_clocks(LINE);
    let row1 = &tia.picture()[VISIBLE_WIDTH..2 * VISIBLE_WIDTH];
    assert_eq!(row1[3], 0x20);
    assert_eq!(row1[6], 0x20);
    assert_eq!(row1[7], 0x00);
}

#[test]
fn inputs_latch_and_paddles_charge() {
    let mut tia = Tia::new(VideoStandard::Ntsc);
    tia.set_inputs(TiaInputs { fire0: true, fire1: false, paddles: [Some(5), None, None, None] });
    // Active low fire0 -> bit 7 = 0; floating bits 5..0 preserved.
    assert_eq!(tia.read(0x0C, 0x35), 0x35);
    assert_eq!(tia.read(0x0D, 0x35), 0xB5);

    // Latch fire0 via VBLANK.6; releasing fire0 keeps INPT4 low until latch cleared.
    tia.write(0x01, 0x40);
    tia.set_inputs(TiaInputs { fire0: false, fire1: false, paddles: [Some(5), None, None, None] });
    assert_eq!(tia.read(0x0C, 0x00) & 0x80, 0x00);
    tia.write(0x01, 0x00);
    assert_eq!(tia.read(0x0C, 0x00) & 0x80, 0x80);

    // Dump paddles via VBLANK.7, then release and step 5 scanlines.
    tia.write(0x01, 0x80);
    assert_eq!(tia.read(0x08, 0x00) & 0x80, 0x00);
    tia.write(0x01, 0x00);
    tia.step_clocks(LINE * 4);
    assert_eq!(tia.read(0x08, 0x00) & 0x80, 0x00);
    tia.step_clocks(LINE);
    assert_eq!(tia.read(0x08, 0x00) & 0x80, 0x80);
}

#[test]
fn audio_generates_two_samples_per_scanline_and_savestate_roundtrips() {
    let mut tia = Tia::new(VideoStandard::Ntsc);
    tia.write(0x15, 0x04); // AUDC0 = pure tone
    tia.write(0x17, 0x02); // AUDF0 = /3
    tia.write(0x19, 0x0F); // AUDV0 = max
    tia.step_clocks(LINE * 10);
    assert_eq!(tia.audio().len(), 20);
    assert!(tia.audio().iter().any(|&s| s > 0));

    let mut save = StateIo::save();
    forge_state::Stateful::state(&mut tia, &mut save);
    let bytes = save.into_bytes();

    let mut loaded = Tia::new(VideoStandard::Pal);
    let mut load = StateIo::load(bytes);
    forge_state::Stateful::state(&mut loaded, &mut load);
    assert!(load.failed().is_none(), "{:?}", load.failed());

    tia.clear_audio();
    loaded.clear_audio();
    tia.step_clocks(LINE * 5);
    loaded.step_clocks(LINE * 5);
    assert_eq!(tia.audio(), loaded.audio());
    assert_eq!(tia.picture(), loaded.picture());
}

#[test]
fn asymmetric_playfield_cycle_48_does_not_corrupt_left_half() {
    let mut tia = Tia::new(VideoStandard::Ntsc);
    tia.step_clocks(LINE * u32::from(NTSC_START_LINE));
    tia.write(0x09, 0x00); // COLUBK = 0
    tia.write(0x08, 0x24); // COLUPF = $12
    tia.write(0x0F, 0x80); // PF2 bit 7 -> X = 76..80 on left half
    // Advance to cycle 48 (`hpos = 144`, X = 76) and clear PF2 for the right half.
    tia.step_clocks(144);
    tia.write(0x0F, 0x00);
    tia.step_clocks(LINE - 144);

    let row = &tia.picture()[..VISIBLE_WIDTH];
    // Left half block 19 (X = 76..80) stays lit, right half stays clear.
    assert_eq!(row[75], 0x00);
    assert_eq!(row[76], 0x12);
    assert_eq!(row[79], 0x12);
    assert_eq!(row[80], 0x00);
    assert_eq!(row[156], 0x00);
}
