//! What the chip has to do, each as a sentence that must be true.

use forge_state::{StateIo, Stateful};

use crate::{DIVIDER, Kind, Psg, ROOM, SWING};

/// The NTSC input clock (SMS Power!'s SN76489 page, "How the SN76489 makes sound").
const NTSC: u64 = 3_579_545;

/// A small random source for the tests, the same each run.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    fn byte(&mut self) -> u8 {
        self.next() as u8
    }
}

/// A chip of each kind.
fn both() -> [Psg; 2] {
    [Psg::new(Kind::Ti), Psg::new(Kind::Sega)]
}

/// Bytes that set channel `channel`'s tone period.
fn tone(psg: &mut Psg, channel: u8, period: u16, at: u64) {
    psg.write(0x80 | (channel << 5) | (period & 0x0F) as u8, at);
    psg.write((period >> 4) as u8 & 0x3F, at);
}

/// A byte that sets channel `channel`'s attenuation.
fn volume(psg: &mut Psg, channel: u8, value: u8, at: u64) {
    psg.write(0x90 | (channel << 5) | (value & 0x0F), at);
}

/// The left side of the samples.
fn left(psg: &Psg) -> Vec<i16> {
    psg.samples().iter().step_by(2).copied().collect()
}

#[test]
fn a_latch_byte_sets_the_low_four_bits_and_a_data_byte_the_high_six_of_a_tone() {
    let mut psg = Psg::new(Kind::Sega);
    psg.write(0x8E, 0); // latch, channel 0, tone, 1110
    assert_eq!(psg.registers().tone[0], 0x00E);
    psg.write(0x0F, 0); // data 001111
    assert_eq!(psg.registers().tone[0], 0x0FE);
    // The register changes at once with each byte, keeping the other part.
    psg.write(0x81, 0);
    assert_eq!(psg.registers().tone[0], 0x0F1);
    psg.write(0x3F, 0);
    assert_eq!(psg.registers().tone[0], 0x3F1);
}

#[test]
fn a_data_byte_goes_to_the_latched_register_however_many_come() {
    let mut psg = Psg::new(Kind::Ti);
    psg.write(0xC5, 0); // latch, channel 2, tone, 0101
    for high in [0x01, 0x22, 0x3F] {
        psg.write(high, 0);
        assert_eq!(psg.registers().tone[2], (u16::from(high) << 4) | 5);
    }
    assert_eq!(psg.registers().latched, 4);
}

#[test]
fn at_power_on_tone_0_is_latched_and_everything_is_silent() {
    for mut psg in both() {
        let registers = psg.registers();
        assert_eq!(registers.volume, [15; 4]);
        assert_eq!(registers.tone, [0; 3]);
        assert_eq!(registers.latched, 0);
        psg.write(0x12, 0);
        assert_eq!(psg.registers().tone[0], 0x120);
        psg.run_to(DIVIDER * 100);
        assert!(psg.samples().iter().all(|&s| s == 0));
        assert_eq!(psg.samples().len(), 200);
    }
}

#[test]
fn a_data_byte_after_a_volume_latch_sets_the_volume_again() {
    let mut psg = Psg::new(Kind::Sega);
    psg.write(0xDF, 0); // latch, channel 2, volume, 1111
    assert_eq!(psg.registers().volume[2], 15);
    psg.write(0x00, 0); // data 000000: full volume
    assert_eq!(psg.registers().volume[2], 0);
    psg.write(0x2A, 0); // only the low 4 bits count
    assert_eq!(psg.registers().volume[2], 0xA);
    assert_eq!(psg.registers().tone, [0; 3]);
}

#[test]
fn a_data_byte_after_a_noise_latch_sets_the_noise_again() {
    let mut psg = Psg::new(Kind::Sega);
    psg.write(0xE5, 0); // latch, noise, white, medium rate
    assert_eq!(psg.registers().noise, 5);
    psg.write(0x04, 0); // data: white, high rate
    assert_eq!(psg.registers().noise, 4);
    // A latch byte's top data bit is not in the 3-bit register.
    psg.write(0xEF, 0);
    assert_eq!(psg.registers().noise, 7);
}

#[test]
fn a_tone_period_of_0xfe_sounds_at_440_hz_on_an_ntsc_clock() {
    for mut psg in both() {
        tone(&mut psg, 0, 0xFE, 0);
        volume(&mut psg, 0, 0, 0);
        // One second, a part at a time.
        let mut samples = Vec::new();
        for at in (0..=NTSC).step_by(DIVIDER as usize * 1000).skip(1).chain([NTSC]) {
            psg.run_to(at);
            samples.extend(left(&psg));
            psg.clear();
        }
        let rises = samples.windows(2).filter(|w| w[0] < 0 && w[1] >= 0).count();
        // N / (32 × 254) = 440.4 Hz.
        assert!((440..=441).contains(&rises), "{rises}");
    }
}

#[test]
fn each_tone_period_gives_a_half_wave_of_that_many_steps() {
    for period in [2u16, 3, 5, 7, 0x10, 0xFE, 0x3FF] {
        for mut psg in both() {
            tone(&mut psg, 1, period, 0);
            let mut edges = 0;
            let mut was = psg.flip & 2;
            let steps = 32 * u64::from(period) * 6;
            for _ in 0..steps {
                psg.run(1);
                if psg.flip & 2 != was {
                    edges += 1;
                    was = psg.flip & 2;
                }
            }
            // N / (32 n): one wave each 2n steps of 16 clocks; the first edge comes on the first
            // step, as the counter starts at 0.
            assert_eq!(edges, steps / u64::from(period), "period {period}");
        }
    }
}

#[test]
fn a_tone_period_of_0_or_1_holds_the_output_high() {
    for period in [0, 1] {
        for mut psg in both() {
            tone(&mut psg, 0, period, 0);
            volume(&mut psg, 0, 0, 0);
            psg.run_to(DIVIDER * 500);
            let high = Psg::half_level(0) as i16;
            assert!(psg.samples().iter().all(|&s| s == high), "period {period}");
        }
    }
}

#[test]
fn each_volume_step_is_2_db_below_the_one_before_and_15_is_silent() {
    let mut psg = Psg::new(Kind::Sega);
    tone(&mut psg, 0, 0, 0);
    let mut levels = Vec::new();
    for value in 0..16 {
        let at = u64::from(value) * DIVIDER * 4;
        volume(&mut psg, 0, value, at);
        psg.run_to(at + DIVIDER * 4);
        levels.push(*psg.samples().last().unwrap());
    }
    assert_eq!(i32::from(levels[0]), SWING / 2);
    for pair in levels[..15].windows(2) {
        let db = 20.0 * (f64::from(pair[1]) / f64::from(pair[0])).log10();
        assert!((db + 2.0).abs() < 0.05, "{pair:?}: {db} dB");
    }
    assert_eq!(levels[15], 0);
}

#[test]
fn four_channels_at_full_volume_stay_inside_the_samples_range() {
    let mut psg = Psg::new(Kind::Sega);
    for channel in 0..3 {
        tone(&mut psg, channel, 0, 0);
    }
    psg.write(0xE0, 0);
    for channel in 0..4 {
        volume(&mut psg, channel, 0, 0);
    }
    psg.run_to(DIVIDER * 2000);
    let top = *psg.samples().iter().max().unwrap();
    // Three tones held high and the noise at 1 in some samples.
    assert_eq!(i32::from(top), 3 * SWING / 2 + SWING);
    assert!(i32::from(top) < 32767 * 2 / 3);
}

/// The noise channel's output after each shift of its register, from the reset, as bits.
fn noise_bits(kind: Kind, white: bool, shifts: usize) -> Vec<bool> {
    let mut psg = Psg::new(kind);
    psg.write(if white { 0xE4 } else { 0xE0 }, 0);
    (0..shifts)
        .map(|_| {
            psg.shift_noise();
            psg.shift & 1 != 0
        })
        .collect()
}

/// How many shifts the noise register takes to come back to its reset value.
fn noise_period(kind: Kind, white: bool) -> u64 {
    let mut psg = Psg::new(kind);
    psg.write(if white { 0xE4 } else { 0xE0 }, 0);
    let start = psg.shift;
    for shifts in 1..=1 << 17 {
        psg.shift_noise();
        if psg.shift == start {
            return shifts;
        }
    }
    panic!("the noise does not come back");
}

#[test]
fn periodic_noise_repeats_every_16_shifts_on_segas_chip_and_every_15_on_tis() {
    for (kind, length) in [(Kind::Sega, 16), (Kind::Ti, 15)] {
        assert_eq!(noise_period(kind, false), length);
        let bits = noise_bits(kind, false, 4 * length as usize);
        // One 1 in each loop (the reset leaves one bit set), so a duty of 1/16 or 1/15.
        assert_eq!(bits.iter().filter(|&&b| b).count(), 4);
        assert!(bits.chunks(length as usize).all(|loop_| loop_ == &bits[..length as usize]));
    }
}

#[test]
fn white_noise_repeats_after_32767_shifts_on_tis_chip_and_57337_on_segas() {
    // TI's taps give the longest a 15-bit register can (2^15 - 1). Sega's 57,337 is computed from
    // the documented taps; no source gives the number.
    assert_eq!(noise_period(Kind::Ti, true), (1 << 15) - 1);
    assert_eq!(noise_period(Kind::Sega, true), 57_337);
}

#[test]
fn a_write_to_the_noise_register_resets_it_even_with_the_same_value() {
    for (kind, reset) in [(Kind::Ti, 0x4000), (Kind::Sega, 0x8000)] {
        let mut psg = Psg::new(kind);
        psg.write(0xE4, 0);
        psg.run_to(DIVIDER * 1000);
        assert_ne!(psg.registers().shift, reset);
        psg.write(0xE4, DIVIDER * 1000);
        assert_eq!(psg.registers().shift, reset);
        // A data byte to it too.
        psg.run_to(DIVIDER * 2000);
        psg.write(0x04, DIVIDER * 2000);
        assert_eq!(psg.registers().shift, reset);
    }
}

/// Shifts of the noise register in `steps` steps of a chip set up by `setup`.
fn shifts_in(kind: Kind, steps: u64, setup: impl Fn(&mut Psg)) -> u64 {
    let mut psg = Psg::new(kind);
    setup(&mut psg);
    let mut shifts = 0;
    let mut reference = psg.clone();
    for _ in 0..steps {
        psg.run(1);
        reference.shift_noise();
        // Each step either shifted once or not at all.
        if psg.shift == reference.shift {
            shifts += 1;
        } else {
            reference.shift = psg.shift;
        }
    }
    shifts
}

#[test]
fn the_noise_shifts_at_n_512_n_1024_and_n_2048_or_with_tone_2() {
    for kind in [Kind::Ti, Kind::Sega] {
        for rate in 0..3u8 {
            let steps = 128 * 50;
            let shifts = shifts_in(kind, steps, |psg| _ = psg.write(0xE4 | rate, 0));
            // 16 input clocks a step: N/512 is a shift each 32 steps.
            assert_eq!(shifts, steps / (32 << rate), "rate {rate}");
        }
        for period in [3u16, 0x40, 0x123] {
            let steps = 2 * u64::from(period) * 40;
            let shifts = shifts_in(kind, steps, |psg| {
                tone(psg, 2, period, 0);
                psg.write(0xE7, 0);
            });
            // Once each wave of tone 2.
            assert_eq!(shifts, 40, "period {period}");
        }
    }
}

#[test]
fn the_stereo_register_puts_each_channel_on_its_sides() {
    let mut psg = Psg::new(Kind::Sega);
    tone(&mut psg, 1, 0, 0);
    volume(&mut psg, 1, 0, 0);
    let high = Psg::half_level(0) as i16;
    let cases = [(0xFF, [high, high]), (0x20, [high, 0]), (0x02, [0, high]), (0xDD, [0, 0])];
    for (i, (value, sides)) in cases.into_iter().enumerate() {
        let at = i as u64 * DIVIDER * 10;
        psg.stereo(value, at);
        psg.run_to(at + DIVIDER * 10);
        let last = psg.samples().len() - 2;
        assert_eq!(psg.samples()[last..], sides, "{value:02X}");
    }
}

#[test]
fn tis_chip_holds_ready_low_for_32_clocks_on_each_write_and_segas_never() {
    let (mut ti, mut sega) = (Psg::new(Kind::Ti), Psg::new(Kind::Sega));
    for value in [0x80, 0x0F, 0x9F, 0xE4, 0x3F] {
        assert_eq!(ti.write(value, 100), 32);
        assert_eq!(sega.write(value, 100), 0);
    }
}

#[test]
fn a_sample_is_the_mean_of_its_five_steps() {
    let mut psg = Psg::new(Kind::Sega);
    tone(&mut psg, 0, 0, 0);
    // Volume 0 for two steps of the first sample, then silent.
    volume(&mut psg, 0, 0, 0);
    volume(&mut psg, 0, 15, 32);
    psg.run_to(DIVIDER);
    let mean = (2.0 * f64::from(Psg::half_level(0)) / 5.0).round() as i16;
    assert_eq!(psg.samples(), [mean, mean]);
}

/// A byte that a program might write: mostly the registers that make sound, sometimes anything.
fn some_byte(random: &mut Random) -> u8 {
    match random.below(8) {
        // Short tone periods: many edges.
        0 => 0x80 | (random.byte() & 0x6F),
        1 => random.byte() & 0x03,
        2 => 0x90 | (random.byte() & 0x6F),
        3 => 0xE0 | (random.byte() & 0x0F),
        _ => random.byte(),
    }
}

/// Writes, stereo writes and asks for sound at random times. `small` also asks for the sound
/// between them, at random short distances; `one_by_one` makes it one step at a time.
fn play(kind: Kind, seed: u64, small: bool, one_by_one: bool) -> (Vec<i16>, Psg) {
    let mut random = Random(seed);
    // The distances of the small runs come from their own source, so that the writes are the same.
    let mut distances = Random(seed ^ 0x5555_AAAA_0F0F_F0F0);
    let mut psg = Psg::new(kind);
    let mut sound = Vec::new();
    let mut at = random.below(1000);
    for _ in 0..3000 {
        let next = at + random.below(400);
        if small {
            while at < next {
                at += 1 + distances.below(120);
                if one_by_one {
                    psg.catch_up_one_by_one(at.min(next));
                } else {
                    psg.run_to(at.min(next));
                }
            }
        }
        at = next;
        let value = some_byte(&mut random);
        if one_by_one {
            psg.catch_up_one_by_one(at);
        }
        if random.below(20) == 0 {
            psg.stereo(random.byte(), at);
        } else {
            psg.write(value, at);
        }
        if psg.samples().len() > ROOM {
            sound.extend_from_slice(psg.samples());
            psg.clear();
        }
    }
    if one_by_one {
        psg.catch_up_one_by_one(at + 5000);
    }
    psg.run_to(at + 5000);
    sound.extend_from_slice(psg.samples());
    // When it was cleared depends on how the sound was asked for.
    psg.clear();
    (sound, psg)
}

#[test]
fn sound_made_in_one_batch_is_the_same_as_in_many_small_ones_and_one_step_at_a_time() {
    for kind in [Kind::Ti, Kind::Sega] {
        for seed in 1..40 {
            let (batch, chip) = play(kind, seed, false, false);
            let (small, small_chip) = play(kind, seed, true, false);
            let (steps, steps_chip) = play(kind, seed, true, true);
            assert!(batch.iter().any(|&s| s != 0));
            assert_eq!(batch, small, "{kind:?} seed {seed}");
            assert_eq!(batch, steps, "{kind:?} seed {seed}");
            assert_eq!(chip, small_chip);
            assert_eq!(chip, steps_chip);
        }
    }
}

#[test]
fn a_whole_pal_frame_fits_in_the_buffer_and_more_is_dropped_without_growing_it() {
    let mut psg = Psg::new(Kind::Sega);
    // 228 × 313 input clocks.
    psg.run_to(228 * 313);
    assert_eq!(psg.samples().len(), 2 * (228 * 313 / DIVIDER as usize));
    psg.run_to(DIVIDER * 100_000);
    assert_eq!(psg.samples().len(), 2 * ROOM);
    // The chip ran on.
    assert_eq!(psg.step, 100_000 * 5);
    psg.clear();
    psg.run_to(DIVIDER * 100_001);
    assert_eq!(psg.samples().len(), 2);
}

fn save(psg: &mut Psg) -> Vec<u8> {
    let mut io = StateIo::save();
    psg.state(&mut io);
    io.into_bytes()
}

fn load(psg: &mut Psg, state: &[u8]) -> Result<(), String> {
    let mut io = StateIo::load(state.to_vec());
    psg.state(&mut io);
    io.failed().map_or(Ok(()), |why| Err(why.to_owned()))
}

#[test]
fn a_loaded_chip_goes_on_as_the_one_that_was_saved() {
    for kind in [Kind::Ti, Kind::Sega] {
        for seed in 1..20 {
            let mut random = Random(seed * 77);
            let (_, mut psg) = play(kind, seed, false, false);
            // Somewhere inside a sample.
            psg.run_to(psg.step * 16 + 1 + random.below(70));
            psg.clear();
            let state = save(&mut psg);
            let mut other = play(kind, seed + 100, false, false).1;
            load(&mut other, &state).unwrap();
            other.clear();
            for _ in 0..200 {
                let at = psg.step * 16 + random.below(300);
                let value = some_byte(&mut random);
                psg.write(value, at);
                other.write(value, at);
            }
            assert_eq!(psg, other);
        }
    }
}

#[test]
fn a_state_of_the_other_chip_is_refused() {
    let state = save(&mut Psg::new(Kind::Ti));
    assert!(load(&mut Psg::new(Kind::Sega), &state).is_err());
}

/// When this fails, what is in a state changed: give its section a new version, and still read
/// the one before.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Psg::new(Kind::Ti).state(&mut io);
    assert_eq!(io.shape_hash(), 11716129010071767114, "{}", io.shape());
}
