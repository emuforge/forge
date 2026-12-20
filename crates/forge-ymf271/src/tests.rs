//! The chip against its data sheet: levels, times, pitch, wiring, timers and memory access.

use forge_state::{StateIo, Stateful};

use crate::{NUM_SLOTS, Phase, Ymf271, status};

const PCM: u8 = 4;
const COMMON: u8 = 6;

fn put(chip: &mut Ymf271, bank: u8, reg: u8, val: u8) {
    chip.write(bank * 2, reg);
    chip.write(bank * 2 + 1, val);
}

/// Slot `n` of group 0 with a steady envelope: waveform, total level, pitch.
fn slot(chip: &mut Ymf271, n: u8, wave: u8, level: u8, fns: u16, block: u8) {
    for (reg, val) in [
        (0x30, 1),
        (0x40, level),
        (0x50, 31),
        (0x60, 0),
        (0x70, 0),
        (0x80, 15),
        (0xa0, block << 4 | (fns >> 8) as u8),
        (0x90, fns as u8),
        (0xb0, wave),
        (0xd0, 0),
        (0xe0, 0xff),
    ] {
        put(chip, n, reg, val);
    }
}

/// Voice 0, which slot 1 of group 0 plays.
fn voice(chip: &mut Ymf271, start: u32, end: u32, repeat: u32, control: u8) {
    put(chip, COMMON, 0, 3);
    for (reg, word) in [(0x00, start), (0x30, end), (0x60, repeat)] {
        for n in 0..3u8 {
            put(chip, PCM, reg + (n << 4), (word >> (8 * n)) as u8);
        }
    }
    put(chip, PCM, 0x90, control);
}

fn run(chip: &mut Ymf271, memory: &[u8], samples: usize) -> Vec<[i16; 4]> {
    (0..samples).map(|_| chip.step_channels(memory)).collect()
}

/// Samples of a steady 8-bit value played at total level `level` and output levels `out`.
fn steady(level: u8, out: u8) -> [i16; 4] {
    let mut chip = Ymf271::new();
    let memory = [0x7f; 64];
    slot(&mut chip, 0, 7, level, 0, 0);
    voice(&mut chip, 0, 60, 0, 0);
    put(&mut chip, 0, 0xd0, out);
    put(&mut chip, 0, 0x00, 1);
    run(&mut chip, &memory, 40)[39]
}

fn decibels(a: i16, b: i16) -> f64 {
    20.0 * (f64::from(b) / f64::from(a)).log10()
}

#[test]
fn a_total_level_step_is_three_quarters_of_a_decibel() {
    let full = steady(0, 0)[0];
    assert_eq!(full, 127 * 64);
    for level in [1, 8, 20, 40] {
        let db = decibels(steady(level, 0)[0], full);
        assert!((db - 0.75 * f64::from(level)).abs() < 0.05, "level {level}: {db}");
    }
}

#[test]
fn the_output_levels_are_the_data_sheets_and_the_upper_four_bits_are_channel_0() {
    let full = steady(0, 0)[0];
    for (step, db) in [(1, 2.5), (2, 6.0), (4, 12.0), (7, 20.6), (12, 36.1)] {
        let [left, right, ..] = steady(0, step << 4);
        assert_eq!(right, full);
        assert!((decibels(left, full) - db).abs() < 0.1, "step {step}");
    }
    assert_eq!(steady(0, 0xf0)[0], 0);
}

#[test]
fn the_envelope_takes_the_data_sheets_times() {
    let mut chip = Ymf271::new();
    let memory = [0x7f; 64];
    slot(&mut chip, 0, 7, 0, 0, 0);
    voice(&mut chip, 0, 60, 0, 0);
    // Attack rate 32: 48.34 ms over 96 dB, from 60 dB down.
    put(&mut chip, 0, 0x50, 16);
    // Decay 1 rate 32 to 24 dB, which takes its whole time; then decay 2 at rate 40.
    put(&mut chip, 0, 0x60, 16);
    put(&mut chip, 0, 0x70, 20);
    put(&mut chip, 0, 0x80, 0x4f);
    put(&mut chip, 0, 0x00, 1);
    let phase = |chip: &Ymf271| chip.slots()[0].phase;
    let mut lengths = Vec::new();
    for wanted in [Phase::Attack, Phase::Decay1, Phase::Decay2] {
        let mut n = 0u32;
        while phase(&chip) == wanted {
            run(&mut chip, &memory, 1);
            n += 1;
        }
        lengths.push(f64::from(n) / 44.1);
    }
    let wanted = [48.34 * 160.0 / 255.0, 731.25, 182.81 * 191.0 / 255.0];
    for (n, w) in lengths.iter().zip(wanted) {
        assert!((n / w - 1.0).abs() < 0.02, "{n} ms, not {w}");
    }
    assert_eq!(phase(&chip), Phase::Off);
}

#[test]
fn key_off_releases_at_four_times_the_release_setting() {
    let mut chip = Ymf271::new();
    slot(&mut chip, 0, 6, 0, 0, 0);
    put(&mut chip, 0, 0xc0, 15);
    put(&mut chip, 0, 0x80, 8);
    put(&mut chip, 0, 0x00, 1);
    run(&mut chip, &[], 100);
    put(&mut chip, 0, 0x00, 0);
    let samples = run(&mut chip, &[], 60_000);
    let silent = samples.iter().position(|s| s[0] == 0).expect("it ends");
    // Rate 32: 731 ms for 96 dB; the output is 0 from 78 dB on.
    let ms = silent as f64 / 44.1;
    assert!((ms - 731.0 * 78.0 / 96.0).abs() < 15.0, "{ms} ms");
}

#[test]
fn an_operator_plays_fns_times_2_to_the_block_over_2_to_the_21() {
    let mut chip = Ymf271::new();
    // 400h in block 5: 689.06 Hz, 64 samples a turn.
    put(&mut chip, 0, 0xc0, 15);
    slot(&mut chip, 0, 0, 0, 0x400, 5);
    put(&mut chip, 0, 0x00, 1);
    let out = run(&mut chip, &[], 1000);
    for n in 100..900 {
        assert_eq!(out[n][0], out[n + 64][0]);
    }
    assert!(out[100..164].iter().any(|s| s[0] > 8180));
    assert!(out[100..164].iter().any(|s| s[0] < -8180));
}

#[test]
fn the_external_waveform_plays_1_to_2_samples_in_octaves_from_minus_8_to_7() {
    let memory: Vec<u8> = (0..=255).collect();
    for (fns, block, control, step) in [
        (0x000u16, 0u8, 0u8, 1.0),
        (0x400, 0, 0, 1.5),
        (0x000, 2, 0, 4.0),
        (0x000, 15, 0, 0.5),
        (0x000, 1, 1, 1.0),
        (0x000, 3, 2, 2.0),
    ] {
        let mut chip = Ymf271::new();
        slot(&mut chip, 0, 7, 0, fns, block);
        voice(&mut chip, 0, 255, 0, control);
        put(&mut chip, 0, 0x00, 1);
        let out = run(&mut chip, &memory, 60);
        let at = |n: usize| f64::from((out[n][0] / 64) as u8);
        assert!((at(32) - at(20) - 12.0 * step).abs() <= 1.0, "{fns:x} {block} {control}");
    }
}

#[test]
fn a_loop_goes_back_to_its_start_and_sets_the_end_flag() {
    let memory: Vec<u8> = (1..=16).collect();
    let mut chip = Ymf271::new();
    slot(&mut chip, 0, 7, 0, 0, 0);
    voice(&mut chip, 0, 15, 8, 0);
    put(&mut chip, 0, 0x00, 1);
    let out = run(&mut chip, &memory, 16);
    assert_eq!(chip.read(0, &memory), 0);
    let more = run(&mut chip, &memory, 14);
    assert_eq!(chip.read(0, &memory), 8, "voice 0 has ended");
    let heard: Vec<i16> = out[13..].iter().chain(&more).map(|s| s[0] / 64).collect();
    assert_eq!(heard[..10], [14, 15, 16, 10, 11, 12, 13, 14, 15, 16]);
    put(&mut chip, 0, 0x00, 1);
    assert_eq!(chip.read(0, &memory), 0, "a key on clears it");
}

#[test]
fn twelve_bit_samples_lie_in_pairs_of_three_bytes() {
    let memory = [0x12, 0x3a, 0x45, 0x9f, 0x01, 0x80];
    let mut chip = Ymf271::new();
    slot(&mut chip, 0, 7, 0, 0, 0);
    voice(&mut chip, 0, 3, 3, 4);
    let v = chip.voices[0];
    let words: Vec<i32> = (0..4).map(|n| v.sample(&memory, n)).collect();
    assert_eq!(words, [0x1230, 0x45a0, 0x9f00 - 0x1_0000, 0x8010 - 0x1_0000]);
}

#[test]
fn slot_1_keys_and_tunes_the_four_slots_of_a_voice() {
    let mut chip = Ymf271::new();
    for n in 0..4 {
        slot(&mut chip, n, 0, 0, 0x100, 2);
    }
    put(&mut chip, 0, 0xa0, 0x34);
    put(&mut chip, 0, 0x90, 0x56);
    put(&mut chip, 1, 0x00, 1);
    assert_eq!(chip.slots()[12].phase, Phase::Off, "slot 2 has no key of its own");
    put(&mut chip, 0, 0x00, 1);
    for n in 0..4 {
        let s = &chip.slots()[12 * n];
        assert_eq!((s.phase, s.regs.fns, s.regs.block), (Phase::Attack, 0x456, 3), "slot {n}");
    }
    // Two voices of two: slot 1 leads slot 3, slot 2 leads slot 4.
    put(&mut chip, COMMON, 0, 1);
    put(&mut chip, 1, 0x00, 0);
    let phases = [0, 1, 2, 3].map(|n| chip.slots()[12 * n].phase == Phase::Release);
    assert_eq!(phases, [false, true, false, true]);
}

#[test]
fn slot_3_modulates_slot_2_by_up_to_two_turns() {
    // Algorithm 13 lets slot 2 be heard; slot 3 is a steady wave, and slot 2 rests at phase 0.
    let turns = |level: u8, depth: u8| {
        let mut chip = Ymf271::new();
        put(&mut chip, 0, 0xc0, 13);
        for n in 0..4 {
            slot(&mut chip, n, 0, 127, 0, 0);
        }
        slot(&mut chip, 2, 6, level, 0, 0);
        slot(&mut chip, 1, 0, 0, 0, 0);
        put(&mut chip, 1, 0xb0, depth << 4);
        put(&mut chip, 0, 0x00, 1);
        run(&mut chip, &[], 100)[99][0]
    };
    // 24 dB below two turns, and a quarter of that at depth 2.
    let sine = |entries: f64| {
        (((entries.floor() + 0.5) / 1024.0 * std::f64::consts::TAU).sin() * 8191.75) as i16
    };
    let shift = 2048.0 * 10f64.powf(-24.0 / 20.0);
    assert!((turns(32, 0) - sine(shift)).abs() <= 30);
    assert!((turns(32, 2) - sine(shift / 4.0)).abs() <= 30);
}

#[test]
fn the_highest_lfo_setting_turns_every_128_samples_and_setting_0_takes_25_minutes() {
    use crate::tables::lfo_step;
    assert_eq!(lfo_step(255), 1 << 25);
    assert_eq!(lfo_step(240), (1 << 25) / 16);
    assert_eq!(lfo_step(239), (1 << 25) / 17);
    assert_eq!(lfo_step(224), (1 << 25) / 32);
    assert_eq!(lfo_step(223), (1 << 25) / 34);
    assert_eq!(lfo_step(192), (1 << 25) / 128);
    // 0.00066 Hz.
    let hertz = f64::from(lfo_step(0)) * 44100.0 / 2f64.powi(32);
    assert!((hertz - 0.00066).abs() < 0.00001);
}

#[test]
fn the_timers_count_samples_and_raise_the_interrupt_when_allowed() {
    let mut chip = Ymf271::new();
    put(&mut chip, COMMON, 0x10, (924 >> 2) as u8);
    put(&mut chip, COMMON, 0x11, (924u16 & 3) as u8);
    put(&mut chip, COMMON, 0x12, 250);
    put(&mut chip, COMMON, 0x13, 0x07);
    run(&mut chip, &[], 95);
    assert_eq!(chip.read(0, &[]), 0);
    run(&mut chip, &[], 1);
    assert_eq!((chip.read(0, &[]), chip.irq_pending()), (status::TIMER_B, false));
    // Writing the start bit again does not start it again.
    put(&mut chip, COMMON, 0x13, 0x27);
    run(&mut chip, &[], 4);
    assert_eq!((chip.read(0, &[]), chip.irq_pending()), (status::TIMER_A, true));
    put(&mut chip, COMMON, 0x13, 0x17);
    assert!(!chip.irq_pending());
    run(&mut chip, &[], 92);
    assert_eq!(chip.read(0, &[]), status::TIMER_B);
}

#[test]
fn memory_is_read_a_byte_ahead_and_written_after_the_address_moves() {
    let memory: Vec<u8> = (0..64).collect();
    let mut chip = Ymf271::new();
    for (reg, val) in [(0x14, 0x10), (0x15, 0), (0x16, 0x80)] {
        put(&mut chip, COMMON, reg, val);
    }
    let seen = [0; 4].map(|_: u8| chip.read(2, &memory));
    assert_eq!(seen[1..], [0x11, 0x12, 0x13]);
    put(&mut chip, COMMON, 0x16, 0);
    chip.write(12, 0x17);
    assert_eq!(chip.write_memory(13, 0x55), Some((0x14 + 1, 0x55)));
    assert_eq!(chip.write_memory(13, 0x66), Some((0x16, 0x66)));
}

/// A chip with an FM voice, a pair of voices and samples sounding.
fn busy() -> (Ymf271, Vec<u8>) {
    let memory: Vec<u8> = (0..4096u32).map(|n| ((n * n) >> 5) as u8).collect();
    let mut chip = Ymf271::new();
    for n in 0..4 {
        slot(&mut chip, n, n, 10 * n, 0x300 + u16::from(n), 3);
        put(&mut chip, n, 0x20, 3 | n << 3 | n << 6);
        put(&mut chip, n, 0x10, 0xf0 | n);
        put(&mut chip, n, 0x70, 12 + n);
    }
    put(&mut chip, 0, 0xb0, 0x50);
    put(&mut chip, 0, 0x00, 1);
    // Group 4 plays samples from slot 2.
    put(&mut chip, COMMON, 5, 3);
    for (reg, val) in [(0x35, 2), (0x45, 3), (0x55, 31), (0xb5, 7), (0xd5, 0x24), (0xe5, 0xff)] {
        put(&mut chip, 1, reg, val);
    }
    put(&mut chip, PCM, 0x35 + 1, 0xff);
    put(&mut chip, PCM, 0x35, 0xff);
    put(&mut chip, 1, 0x05, 1);
    put(&mut chip, COMMON, 0x12, 200);
    put(&mut chip, COMMON, 0x13, 0x0a);
    (chip, memory)
}

#[test]
fn samples_made_in_runs_are_the_ones_made_one_by_one() {
    let (mut a, memory) = busy();
    let mut b = a.clone();
    let one: Vec<[i16; 4]> = run(&mut a, &memory, 3000);
    let mut other = Vec::new();
    for part in [1, 7, 500, 92, 1400, 1000] {
        for _ in 0..part {
            b.tick();
        }
        b.sync(&memory);
        if part > 90 {
            b.drain(&memory, |frame| other.push(frame));
        }
    }
    assert!(one == other);
    assert_eq!(a.read(0, &memory), b.read(0, &memory));
}

#[test]
fn a_savestate_goes_on_as_the_chip_did() {
    let (mut chip, memory) = busy();
    run(&mut chip, &memory, 700);
    let mut io = StateIo::save_into(Vec::new());
    chip.state(&mut io);
    let bytes = io.into_bytes();
    let mut other = Ymf271::new();
    let mut io = StateIo::load(bytes);
    other.state(&mut io);
    assert_eq!(io.failed(), None);
    assert!(other == chip);
    assert!(run(&mut chip, &memory, 5000) == run(&mut other, &memory, 5000));
}

/// A version 1 section: the registers of a chip, each field as it was kept.
fn first_version() -> Vec<u8> {
    let mut io = StateIo::save_into(Vec::new());
    io.section(*b"Y271", 1, |io, _| {
        fn put<T: Stateful>(io: &mut StateIo, mut val: T) {
            val.state(io);
        }
        put(io, [0x13u8; 7]);
        put(io, 1u8);
        put(io, 0u16);
        put(io, 924u16);
        put(io, 60u16);
        put(io, 200u8);
        put(io, 30u16);
        put(io, 5u8);
        put(io, 0x0fu8);
        put(io, 0x1234u32);
        put(io, true);
        put(io, 0u8);
        put(io, 0u32);
        for g in 0..12u8 {
            put(io, g & 3);
            put(io, false);
        }
        for n in 0..NUM_SLOTS as u8 {
            put(io, false);
            put(io, false);
            put(io, 0u8);
            put(io, n);
            put(io, [2u8, 7, 2]);
            put(io, 0u32);
            put(io, [1u8, 2, 30, 3, 31, 4, 5, 6, 7]);
            put(io, 0x345u16);
            put(io, [4u8, 1, 7]);
            put(io, true);
            put(io, 9u8);
            put(io, [1u8, 2, 3, 4]);
            put(io, [0u32; 2]);
            put(io, 0u8);
            put(io, 1023u16);
            put(io, [0i32; 3]);
        }
        for n in 0..12u32 {
            put(io, [n, 2 * n, 3 * n]);
            put(io, [false, true, true]);
            put(io, 5u8);
            put(io, 0u32);
            put(io, [false; 2]);
            put(io, 0u16);
            put(io, 0u8);
            put(io, false);
        }
    });
    io.into_bytes()
}

#[test]
fn a_version_1_savestate_gives_its_registers() {
    let mut chip = Ymf271::new();
    let mut io = StateIo::load(first_version());
    chip.state(&mut io);
    assert_eq!(io.failed(), None);
    let r = chip.slots()[14].regs;
    assert_eq!((r.lfo_freq, r.lfo_wave, r.pms, r.ams), (14, 2, 3, 1));
    assert_eq!((r.fns, r.block, r.feedback, r.waveform, r.algorithm), (0x345, 4, 1, 7, 9));
    assert_eq!(r.levels, [2, 1, 4, 3]);
    assert_eq!((r.total_level, r.attack, r.release), (30, 31, 7));
    assert_eq!((chip.voices[3].end, chip.voices[3].control), (6, 5));
    assert_eq!((chip.left_a, chip.left_b), (60, 475));
    run(&mut chip, &[], 100);
}
