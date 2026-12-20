use super::*;

/// Indices that leave every stage of the lattice open.
const FLAT: [u8; NUM_POLES] = [48, 0, 0, 0, 0, 0, 0, 0, 0, 0];

fn speech(pitch: u8, energy: u8, k: [u8; NUM_POLES]) -> Frame {
    Frame::Speech { pitch, energy, k }
}

/// A ROM whose phrase 2 is `frames`.
fn rom(frames: &[Frame]) -> Vec<u8> {
    let mut rom = vec![0xFF; 0x4000];
    rom[2..4].copy_from_slice(&[0x01, 0x00]);
    let mut at = 0x100;
    for f in frames {
        let (bytes, n) = f.encode();
        rom[at..at + n].copy_from_slice(&bytes[..n]);
        at += n;
    }
    rom
}

/// What the chip says for `frames` with `setting`, and after how many samples BSY fell.
fn say(setting: u8, frames: &[Frame]) -> (Vec<i32>, usize) {
    let rom = rom(frames);
    let mut chip = Vlm5030::default();
    chip.set_rst(true);
    chip.write_data(setting);
    chip.set_rst(false);
    chip.write_data(2);
    chip.set_st(true, &rom);
    assert!(chip.bsy());
    chip.set_st(false, &rom);
    let mut out = Vec::new();
    let mut busy = 0;
    for n in 0..20_000 {
        out.push(i32::from(chip.step_sample(&rom)) / 64);
        if chip.bsy() {
            busy = n + 2;
        }
    }
    (out, busy)
}

fn pulses(s: &[i32]) -> Vec<(usize, i32)> {
    s.iter().copied().enumerate().filter(|p| p.1 != 0).collect()
}

#[test]
fn frames_go_into_bytes_and_back() {
    for f in [
        Frame::Stop,
        Frame::Silence { frames: 2 },
        Frame::Silence { frames: 0 },
        Frame::Silence { frames: 8 },
        Frame::Silence { frames: 62 },
        speech(31, 17, [63, 1, 15, 2, 7, 1, 6, 2, 5, 3]),
    ] {
        let (bytes, n) = f.encode();
        assert_eq!(Frame::decode(bytes), (f, n as u16));
    }
}

#[test]
fn a_held_frame_is_pulses_at_its_pitch_and_fades_out_in_four_steps() {
    // Measured: the first pulse 360 samples after ST, then every 57 until the last frame's fade.
    let (s, busy) = say(0x00, &[speech(20, 25, FLAT), speech(20, 25, FLAT), Frame::Stop]);
    let p = pulses(&s);
    assert_eq!(&p[..4], &[(360, 75), (417, 75), (474, 75), (521, 57)]);
    assert!(p[4..].iter().all(|p| p.1 < 75) && p.last().unwrap().0 < 680);
    assert_eq!(busy, 560);
}

#[test]
fn the_setting_pins_change_speed_glide_and_pitch() {
    let frames = [speech(20, 25, FLAT); 5];
    let frames = [&frames[..], &[Frame::Stop]].concat();
    // As measured: the first pulse, the pitch and the end of BSY.
    for (setting, first, period, busy) in [
        (0x00, 360, 57, 1040),
        (0x01, 200, 57, 560),
        (0x02, 120, 57, 320),
        (0x08, 270, 57, 780),
        (0x10, 180, 57, 520),
        (0x28, 540, 57, 1560),
        (0x30, 450, 57, 1300),
        (0x40, 360, 65, 1040),
        (0x80, 360, 49, 1040),
    ] {
        let (s, end) = say(setting, &frames);
        let p = pulses(&s);
        assert_eq!((p[0].0, p[1].0 - p[0].0, end), (first, period, busy), "{setting:02X}");
    }
}

#[test]
fn a_stage_of_the_lattice_decays_as_measured() {
    // K1 index 0 and K2 index 4 after a pulse of 127, from the chip's recordings.
    let decay = |stage: usize, index: u8, n: usize| {
        let mut k = FLAT;
        k[stage] = index;
        let (s, _) = say(0, &[speech(31, 31, k), speech(31, 31, k), Frame::Stop]);
        (0..n).map(|i| s[360 + i * (stage + 1)]).collect::<Vec<_>>()
    };
    assert_eq!(decay(0, 0, 8), [127, 96, 73, 55, 41, 31, 23, 17]);
    assert_eq!(decay(0, 40, 5), [127, -58, 26, -12, 5]);
    assert_eq!(decay(1, 4, 5), [127, 48, 18, 6, 2]);
}

#[test]
fn silence_lasts_its_frames() {
    for (frames, first) in [(0, 360), (2, 680), (4, 1000), (8, 1640), (62, 10_280)] {
        let (s, _) = say(0, &[Frame::Silence { frames }, speech(20, 25, FLAT), Frame::Stop]);
        assert_eq!(pulses(&s)[0].0, first);
    }
}

#[test]
fn no_pitch_is_noise_of_the_same_height() {
    let (s, _) = say(0, &[speech(0, 20, FLAT), speech(0, 20, FLAT), Frame::Stop]);
    let s = &s[360..520];
    assert!(s.iter().all(|v| v.abs() == 47));
    let up = s.iter().filter(|&&v| v > 0).count();
    assert!((50..110).contains(&up));
}

#[test]
fn a_phrase_is_found_by_its_table_entry_and_by_a_direct_address() {
    let rom = rom(&[speech(20, 25, FLAT), Frame::Stop]);
    let mut chip = Vlm5030::default();
    chip.write_data(2);
    chip.set_st(true, &rom);
    chip.set_st(false, &rom);
    assert_eq!(chip.address, 0x100);
    chip.set_vcu(true);
    chip.write_data(0x12);
    chip.set_st(true, &rom);
    chip.set_st(false, &rom);
    chip.set_vcu(false);
    chip.write_data(0x34);
    chip.set_st(true, &rom);
    chip.set_st(false, &rom);
    assert_eq!(chip.address, 0x1234);
}

#[test]
fn the_fall_of_st_takes_the_phrase_also_when_its_rise_was_before_a_reset() {
    let rom = rom(&[speech(20, 25, FLAT), Frame::Stop]);
    let mut chip = Vlm5030::default();
    chip.write_data(8);
    chip.set_st(true, &rom);
    assert!(chip.bsy());
    chip.set_rst(true);
    chip.set_rst(false);
    assert!(!chip.bsy());
    chip.write_data(2);
    chip.set_st(true, &rom);
    assert!(!chip.bsy());
    chip.set_st(false, &rom);
    assert!(chip.bsy());
    assert_eq!(chip.address, 0x100);
}

#[test]
fn the_reset_pin_silences_it_at_once() {
    let rom = rom(&[speech(0, 31, FLAT), speech(0, 31, FLAT), Frame::Stop]);
    let mut chip = Vlm5030::default();
    chip.write_data(2);
    chip.set_st(true, &rom);
    chip.set_st(false, &rom);
    for _ in 0..400 {
        chip.step_sample(&rom);
    }
    assert!(chip.output() != 0 && chip.bsy());
    chip.set_rst(true);
    assert!(chip.output() == 0 && !chip.bsy());
    assert_eq!(chip.step_sample(&rom), 0);
}

#[test]
fn any_data_leaves_the_filter_bounded() {
    let mut data = vec![0u8; 0x4000];
    let mut x = 1u32;
    for b in &mut data {
        x = x.wrapping_mul(1_103_515_245).wrapping_add(12_345);
        *b = (x >> 16) as u8 & 0xFE;
    }
    data[2..4].copy_from_slice(&[1, 0]);
    let mut chip = Vlm5030::default();
    chip.write_data(2);
    chip.set_st(true, &data);
    chip.set_st(false, &data);
    for _ in 0..100_000 {
        chip.step_sample(&data);
    }
}

#[test]
fn a_saved_chip_speaks_on_as_it_was() {
    let rom = rom(&[speech(20, 25, [3, 4, 5, 6, 1, 2, 3, 1, 2, 3]); 9]);
    let mut chip = Vlm5030::default();
    chip.write_data(2);
    chip.set_st(true, &rom);
    chip.set_st(false, &rom);
    for _ in 0..777 {
        chip.step_output_sample(&rom, 44_100);
    }
    let mut io = StateIo::save();
    chip.state(&mut io);
    let mut other = Vlm5030::new(1);
    let mut io = StateIo::load(io.into_bytes());
    other.state(&mut io);
    assert_eq!(io.failed(), None);
    for _ in 0..5_000 {
        assert_eq!(chip.step_output_sample(&rom, 44_100), other.step_output_sample(&rom, 44_100));
    }
}

#[test]
fn a_frame_from_no_energy_is_silent_and_keeps_the_pitch_it_starts_from() {
    // Measured: pitch 31 runs on unheard until the second frame's end, then comes 57.
    let (s, _) =
        say(0, &[speech(10, 0, FLAT), speech(20, 31, FLAT), speech(20, 31, FLAT), Frame::Stop]);
    assert_eq!(&pulses(&s)[..3], &[(572, 127), (629, 127), (681, 96)]);
}

#[test]
fn the_filter_opens_as_speech_fades_into_silence() {
    let mut k = FLAT;
    k[0] = 40;
    let frames = [speech(1, 31, k), speech(1, 31, k), Frame::Silence { frames: 2 }, Frame::Stop];
    let (s, _) = say(0, &frames);
    // The sample after a pulse is -K1 times it: 237 of 512, then three quarters, a half, a quarter.
    let after = |from: usize| {
        let at = (from..from + 40).find(|&i| s[i] > 20).unwrap();
        (s[at], s[at + 1])
    };
    assert_eq!(after(480), (127, -58));
    assert_eq!(after(525), (96, -33));
    assert_eq!(after(565), (64, -14));
    assert_eq!(after(605), (32, -3));
}
