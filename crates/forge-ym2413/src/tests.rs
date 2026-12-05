//! What the chip has to do, each as a sentence that must be true. The instruments here are made
//! up: none is a built-in one.

use forge_state::{StateIo, Stateful};

use crate::run::effective_rate_for_tests as effective;
use crate::tables::{Tables, attack_step, decay_step, noise_step, phase_step, tremolo, vibrato};
use crate::{ADDRESS_WAIT, DATA_WAIT, DIVIDER, Eg, LEVEL, Opll, Patches, ROOM, mute};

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

/// No built-in instruments.
const NONE: Patches = [[0; 8]; 18];

/// Writes `value` to register `register` at `at`, with the manual's wait between the two bytes.
/// Returns when the next write may come.
fn poke(opll: &mut Opll, register: u8, value: u8, at: u64) -> u64 {
    opll.write_address(register, at);
    opll.write_data(value, at + ADDRESS_WAIT);
    at + ADDRESS_WAIT + DATA_WAIT
}

/// Writes registers in turn from `at`, and returns when the next write may come.
fn pokes(opll: &mut Opll, writes: &[(u8, u8)], mut at: u64) -> u64 {
    for &(register, value) in writes {
        at = poke(opll, register, value, at);
    }
    at
}

/// The bytes of an instrument from its two operators' fields, in the notation of andete's notes:
/// AM, VIB (PM), EG-TYP, KSR, MULTI, KSL, then TL (modulator) or nothing, the wave, FB (modulator)
/// or nothing, AR, DR, SL, RR.
#[derive(Clone, Copy, Default)]
struct Side {
    am: u8,
    pm: u8,
    eg: u8,
    kr: u8,
    ml: u8,
    kl: u8,
    wf: u8,
    ar: u8,
    dr: u8,
    sl: u8,
    rr: u8,
}

fn instrument(m: Side, c: Side, tl: u8, fb: u8) -> [u8; 8] {
    let flags = |s: Side| s.am << 7 | s.pm << 6 | s.eg << 5 | s.kr << 4 | s.ml;
    [
        flags(m),
        flags(c),
        m.kl << 6 | tl,
        c.kl << 6 | c.wf << 4 | m.wf << 3 | fb,
        m.ar << 4 | m.dr,
        c.ar << 4 | c.dr,
        m.sl << 4 | m.rr,
        c.sl << 4 | c.rr,
    ]
}

/// The modulator andete uses to keep it out of the way: TL 63, fast rates, sustained.
fn quiet_modulator() -> Side {
    Side { eg: 1, ar: 15, dr: 15, rr: 15, ..Side::default() }
}

/// A modulator that stays silent (attack 0 keeps it at the lowest level), so that the carrier is a
/// pure sine.
fn silent_modulator() -> Side {
    Side { eg: 1, ..Side::default() }
}

/// Loads an instrument into registers $00 to $07 from `at`.
fn user(opll: &mut Opll, bytes: [u8; 8], at: u64) -> u64 {
    let writes: Vec<(u8, u8)> = (0u8..8).zip(bytes).collect();
    pokes(opll, &writes, at)
}

/// The DAC level of an operator's output (as the chip's own conversion).
fn dac(output: i32) -> i32 {
    let level = output >> 4;
    if level < 0 { level + 1 } else { level }
}

#[test]
fn registers_go_where_the_manual_maps_them_and_20_to_28_keep_six_bits() {
    let mut opll = Opll::new(&NONE);
    let mut at = 0;
    for register in 0..8 {
        at = poke(&mut opll, register, 0xA0 | register, at);
    }
    at = pokes(&mut opll, &[(0x0E, 0xFF), (0x0F, 0x5A)], at);
    for channel in 0..9 {
        at = pokes(
            &mut opll,
            &[
                (0x10 + channel, 0x80 | channel),
                (0x20 + channel, 0xF0 | channel),
                (0x30 + channel, 0x40 | channel),
            ],
            at,
        );
    }
    let registers = opll.registers();
    assert_eq!(registers.user, [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0xA6, 0xA7]);
    assert_eq!(registers.rhythm, 0x3F);
    assert_eq!(registers.test, 0x5A);
    for channel in 0..9u8 {
        assert_eq!(registers.fnum[usize::from(channel)], 0x80 | channel);
        assert_eq!(registers.key[usize::from(channel)], 0x30 | channel);
        assert_eq!(registers.instrument[usize::from(channel)], 0x40 | channel);
    }
    assert_eq!(registers.address, 0x38);
}

#[test]
fn registers_19_to_1f_29_to_2f_and_39_to_3f_are_the_ones_nine_below() {
    let mut opll = Opll::new(&NONE);
    let mut at = 0;
    for offset in 9..16u8 {
        at = pokes(
            &mut opll,
            &[(0x10 + offset, offset), (0x20 + offset, offset), (0x30 + offset, 0x10 | offset)],
            at,
        );
    }
    let registers = opll.registers();
    for offset in 9..16u8 {
        let channel = usize::from(offset - 9);
        assert_eq!(registers.fnum[channel], offset);
        assert_eq!(registers.key[channel], offset);
        assert_eq!(registers.instrument[channel], 0x10 | offset);
    }
}

#[test]
fn an_address_stays_for_every_data_byte_until_the_next_one() {
    let mut opll = Opll::new(&NONE);
    opll.write_address(0x13, 0);
    for (i, value) in [1, 2, 3].into_iter().enumerate() {
        opll.write_data(value, 100 * i as u64);
        assert_eq!(opll.registers().fnum[3], value);
    }
}

#[test]
fn the_other_addresses_change_nothing() {
    let mut opll = Opll::new(&NONE);
    let before = opll.registers();
    let mut at = 0;
    for register in (0x08..=0x0D).chain(0x40..=0xFF) {
        at = poke(&mut opll, register, 0xFF, at);
    }
    assert_eq!(Opll { address: before.address, ..opll.clone() }.registers(), before);
    opll.run_to(at + 1000);
    assert!(opll.samples().iter().all(|&s| s == 0));
}

#[test]
fn at_power_on_it_is_silent_and_makes_a_sample_every_72_clocks() {
    let mut opll = Opll::new(&NONE);
    opll.run_to(DIVIDER * 500 + 1);
    assert_eq!(opll.samples().len(), 501);
    assert!(opll.samples().iter().all(|&s| s == 0));
}

#[test]
fn the_log_sine_table_runs_from_2137_to_0_and_the_exponent_table_up_to_1018() {
    // andete, `20150409/tab.txt`: "The log-sin values go from 0 to 2137 (so 12 bits per entry).
    // The exp table stores values between 0 and 1018".
    let tables = Tables::new();
    assert_eq!(tables.log_sin[0], 2137);
    assert_eq!(tables.log_sin[255], 0);
    assert_eq!(tables.exp[0], 0);
    assert_eq!(tables.exp[255], 1018);
    assert!(tables.log_sin.windows(2).all(|w| w[0] >= w[1]));
    assert!(tables.exp.windows(2).all(|w| w[0] <= w[1]));
    // No value is near a rounding edge, so no machine's floating point can round it the other way.
    for i in 0..256 {
        let x = (f64::from(i as u16) + 0.5) * std::f64::consts::PI / 512.0;
        let log = -x.sin().log2() * 256.0;
        let exp = ((f64::from(i as u16) / 256.0).exp2() - 1.0) * 1024.0;
        assert!((log.fract() - 0.5).abs() > 1e-4 && (exp.fract() - 0.5).abs() > 1e-4, "{i}");
    }
}

#[test]
fn a_sine_at_each_volume_peaks_at_the_amplitudes_andete_measured() {
    // andete, `20150311.txt` (volume table) and `20150409/tab.txt` (180, not 181, for volume 1).
    let measured = [255, 180, 127, 90, 63, 45, 31, 22, 15, 11, 7, 5, 3, 2, 1, 1];
    let tables = Tables::new();
    for (volume, &peak) in measured.iter().enumerate() {
        let most = (0..1024).map(|p| dac(tables.operator(p, false, 8 * volume as u8))).max();
        let least = (0..1024).map(|p| dac(tables.operator(p, false, 8 * volume as u8))).min();
        assert_eq!(most, Some(peak), "volume {volume}");
        assert_eq!(least, Some(-peak), "volume {volume}");
    }
}

#[test]
fn small_signals_last_as_long_as_andete_measured_at_envelope_levels_112_to_127() {
    // andete, `20160716/small-signals.txt`: the width of the +1 peak of a sine of 1,024 samples.
    let widths = [342, 332, 324, 314, 304, 294, 282, 270, 256, 240, 224, 206, 186, 162, 132, 94];
    let tables = Tables::new();
    for (level, &width) in (112..128).zip(widths.iter()) {
        let peak = (0..1024).filter(|&p| tables.operator(p, false, level) >> 4 >= 1).count();
        assert_eq!(peak, width, "level {level}");
    }
}

#[test]
fn the_half_sine_keeps_its_first_half_and_gives_minus_zero_in_its_second() {
    // andete, `20151216/ksl.txt` (the shape) and `20160716/small-signals.txt` (−0, not +0).
    let tables = Tables::new();
    for phase in 0..512 {
        assert_eq!(tables.operator(phase, true, 0), tables.operator(phase, false, 0));
    }
    for phase in 512..1024 {
        assert_eq!(tables.operator(phase, true, 0), -1);
    }
}

#[test]
fn the_phase_moves_by_the_steps_andete_measured() {
    // andete, `20150316.txt`: (MULTI, block, F-number) and the step in 1/512 of a table entry.
    let low = [
        (0, 0, [0, 0, 1, 1, 2, 4]),
        (0, 1, [0, 1, 2, 3, 4, 8]),
        (0, 2, [0, 2, 4, 6, 8, 16]),
        (1, 0, [0, 1, 2, 3, 4, 8]),
        (1, 1, [0, 2, 4, 6, 8, 16]),
    ];
    for (multi, block, steps) in low {
        for (fnum, step) in [0, 1, 2, 3, 4, 8].into_iter().zip(steps) {
            assert_eq!(phase_step(fnum, block, multi, 0), step, "{multi} {block} {fnum}");
        }
    }
    for block in 0..8 {
        assert_eq!(phase_step(256, block, 0, 0), 0x80 << block);
    }
    for multi in 1..=9u8 {
        let step =
            [0, 0x8000, 0x10000, 0x18000, 0x20000, 0x28000, 0x30000, 0x38000, 0x40000, 0x48000];
        assert_eq!(phase_step(256, 7, multi, 0), step[usize::from(multi)]);
    }
    // The highest: 0xEF880, whose 20th bit the 19-bit counter loses.
    assert_eq!(phase_step(511, 7, 15, 0), 0xEF880);

    // And the chip's own counter, from one sample to the next.
    let mut opll = Opll::new(&NONE);
    let carrier = Side { ml: 3, eg: 1, ar: 15, ..Side::default() };
    let mut at = user(&mut opll, instrument(silent_modulator(), carrier, 63, 0), 0);
    at = pokes(&mut opll, &[(0x10, 0xFF), (0x20, 0x1F)], at); // F-number 511, block 7, key on
    opll.run_to(at + 100 * DIVIDER);
    let before = opll.ops[1].phase;
    opll.run_to(opll.sample * DIVIDER + 1);
    assert_eq!(opll.ops[1].phase, (before + phase_step(511, 7, 3, 0)) & 0x7FFFF);
}

#[test]
fn vibrato_moves_the_step_through_andetes_eight_values_1024_samples_each() {
    // andete, `20151201.txt`: F-number $1C0, block 6, MULTI 1.
    let steps = [28672, 28768, 28896, 28768, 28672, 28576, 28448, 28576];
    for (column, step) in steps.into_iter().enumerate() {
        assert_eq!(phase_step(0x1C0, 6, 1, vibrato(0x1C0, column as u32)), step);
    }
    // Low F-numbers have no vibrato.
    assert!((0..8).all(|column| vibrato(0x3F, column) == 0));

    let mut opll = Opll::new(&NONE);
    let carrier = Side { pm: 1, ml: 1, eg: 1, ar: 15, ..Side::default() };
    let mut at = user(&mut opll, instrument(quiet_modulator(), carrier, 63, 0), 0);
    at = pokes(&mut opll, &[(0x10, 0xC0), (0x20, 0x1D)], at); // $1C0, block 6, key on
    opll.run_to(at);
    let mut seen = Vec::new();
    for _ in 0..3 * 8192 {
        let column = (opll.counter >> 10) & 7;
        let before = opll.ops[1].phase;
        opll.run_to((opll.sample + 1) * DIVIDER);
        let step = (opll.ops[1].phase + 0x80000 - before) & 0x7FFFF;
        assert_eq!(step, steps[column as usize]);
        seen.push(step);
    }
    // Each value lasts 1,024 samples: a period is 8,192 (6.07 Hz).
    let changes = seen.windows(2).filter(|w| w[0] != w[1]).count();
    assert!((22..=24).contains(&changes), "{changes}");
}

/// The intervals between moves of a decay at `rate` in its steady state, in half samples: a sample
/// that moves two levels counts as one interval of half a sample, as andete counts them.
fn decay_intervals(rate: u8, samples: u32) -> Vec<u32> {
    let mut intervals = Vec::new();
    let (mut level, mut since) = (0, 0);
    for counter in 0..samples {
        let next = decay_step(level, rate, counter);
        since += 1;
        match next - level {
            0 => {}
            1 => {
                intervals.push(2 * since);
                since = 0;
            }
            _ => {
                intervals.push(since);
                since = 0;
            }
        }
        level = if next > 100 { 0 } else { next };
    }
    // The first interval started with the counter, not after a move.
    intervals.remove(0);
    intervals
}

/// Whether `seen` is `pattern` repeated, starting anywhere in it.
fn repeats(seen: &[u32], pattern: &[u32]) -> bool {
    (0..pattern.len()).any(|start| {
        seen.iter().enumerate().all(|(i, &s)| s == pattern[(start + i) % pattern.len()])
    })
}

#[test]
fn each_decay_rate_moves_with_the_timing_andete_measured() {
    // andete, `20150320.txt` (rates 4 to 51) and `20170126/attack.txt`, section 3 (44 to 63), in
    // samples between moves; 0.5 is a move of two levels in a sample.
    let measured: [(u8, &[f64]); 21] = [
        (4, &[8192.0]),
        (9, &[4096.0, 4096.0, 4096.0, 2048.0, 2048.0]),
        (14, &[2048.0, 1024.0, 1024.0]),
        (19, &[1024.0, 512.0, 512.0, 512.0, 512.0, 512.0, 512.0]),
        (44, &[8.0]),
        (45, &[8.0, 8.0, 8.0, 4.0, 4.0]),
        (46, &[8.0, 4.0, 4.0]),
        (47, &[8.0, 4.0, 4.0, 4.0, 4.0, 4.0, 4.0]),
        (48, &[4.0]),
        (49, &[4.0, 4.0, 4.0, 2.0, 2.0]),
        (50, &[4.0, 2.0, 2.0]),
        (51, &[4.0, 2.0, 2.0, 2.0, 2.0, 2.0, 2.0]),
        (52, &[2.0]),
        (53, &[2.0, 2.0, 2.0, 2.0, 2.0, 2.0, 1.0, 1.0, 1.0, 1.0]),
        (54, &[2.0, 2.0, 1.0, 1.0, 1.0, 1.0]),
        (55, &[2.0, 2.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]),
        (56, &[1.0]),
        (57, &[0.5, 0.5, 0.5, 0.5, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0]),
        (58, &[0.5, 0.5, 0.5, 0.5, 1.0, 1.0, 1.0, 1.0]),
        (59, &[0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 1.0, 1.0, 1.0, 1.0]),
        (60, &[0.5]),
    ];
    for (rate, pattern) in measured {
        let pattern: Vec<u32> = pattern.iter().map(|&x| (2.0 * x) as u32).collect();
        let samples = if rate < 20 { 1 << 17 } else { 4096 };
        let seen = decay_intervals(rate, samples);
        assert!(seen.len() > pattern.len(), "rate {rate}");
        assert!(repeats(&seen, &pattern), "rate {rate}: {:?}", &seen[..seen.len().min(40)]);
    }
    for rate in 61..64 {
        assert!(decay_intervals(rate, 100).iter().all(|&i| i == 1));
    }
    for rate in 0..4 {
        assert!((0..1 << 16).all(|counter| decay_step(5, rate, counter) == 5));
    }
}

#[test]
fn a_decay_stops_at_level_127() {
    assert_eq!(decay_step(126, 63, 0), 127);
    assert_eq!(decay_step(127, 63, 0), 127);
    assert_eq!(decay_step(127, 4, 0), 127);
}

/// The attack's levels from 127 at `rate`, the counter starting at `start`: (sample, level) at
/// each move, until 0.
fn attack_moves(rate: u8, start: u32) -> Vec<(u32, u8)> {
    let mut moves = Vec::new();
    let mut level = 127;
    let mut counter = start;
    while level > 0 && counter < start + (1 << 20) {
        let next = attack_step(level, rate, counter);
        if next != level {
            moves.push((counter - start, next));
        }
        level = next;
        counter += 1;
    }
    moves
}

#[test]
fn a_slow_attack_visits_andetes_levels_from_127_and_from_124() {
    // andete, `20170126/attack.txt`, 2.3: x − (x >> 4) − 1 from 127, and from 124 (2.9).
    let from_127 = [
        127, 119, 111, 104, 97, 90, 84, 78, 73, 68, 63, 59, 55, 51, 47, 44, 41, 38, 35, 32, 29, 27,
        25, 23, 21, 19, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0,
    ];
    let from_124 = [
        124, 116, 108, 101, 94, 88, 82, 76, 71, 66, 61, 57, 53, 49, 45, 42, 39, 36, 33, 30, 28, 26,
        24, 22, 20, 18, 16, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1,
    ];
    for path in [&from_127[..], &from_124[..]] {
        let mut level = path[0];
        for &next in &path[1..] {
            // Rate 40 (10:0) moves at counter 8.
            level = attack_step(level, 40, 8);
            assert_eq!(level, next);
        }
    }
    // The 12 plateaus of the old measurement (`20150327/attack-rates.txt`) are every fourth, and
    // the end.
    let mut plateaus: Vec<u8> = from_127.iter().step_by(4).copied().collect();
    plateaus.push(0);
    assert_eq!(plateaus, [127, 97, 73, 55, 41, 29, 21, 14, 10, 6, 2, 0]);
}

#[test]
fn a_slow_attack_moves_four_samples_in_a_row_as_andete_measured() {
    // andete, `20170126/attack.txt`, 2.4 and 2.5: the sample of each level, counted from the first
    // move. Rates 7:0 and 10:0 move in fours every 128 and 16 samples; 11:0 to 11:2 as tabled.
    let every = |period: u32| -> Vec<u32> {
        (0..11).flat_map(|group| (0..4).map(move |i| group * period + i)).take(42).collect()
    };
    let tables: [(u8, Vec<u32>); 5] = [
        (28, every(128)),
        (40, every(16)),
        (44, every(8)),
        (
            45,
            vec![
                0, 1, 2, 3, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 24, 25, 26, 27, 32, 33,
                34, 35, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 56, 57, 58, 59, 64, 65,
            ],
        ),
        (
            46,
            vec![
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 30,
                31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 46, 47, 48, 49, 50, 51, 52, 53,
            ],
        ),
    ];
    for (rate, samples) in tables {
        let found = (0..1 << 13).any(|start| {
            let moves = attack_moves(rate, start);
            let first = moves[0].0;
            moves.len() == 42 && moves.iter().zip(&samples).all(|(&(at, _), &s)| at - first == s)
        });
        assert!(found, "rate {rate}");
    }
}

#[test]
fn a_fast_attack_takes_andetes_levels_sample_by_sample() {
    // andete, `20170126/attack.txt`, 2.6: the levels from 127, one a sample, for 12:0 to 14:3.
    let columns: [(u8, &[u8]); 12] = [
        (
            48,
            &[
                127, 119, 111, 104, 97, 90, 84, 78, 73, 68, 63, 59, 55, 51, 47, 44, 41, 38, 35, 32,
                29, 27, 25, 23, 21, 19, 17, 15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0,
            ],
        ),
        (
            49,
            &[
                127, 111, 97, 90, 84, 78, 73, 68, 63, 59, 55, 51, 47, 44, 41, 35, 30, 26, 22, 20,
                18, 16, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0,
            ],
        ),
        (
            50,
            &[
                127, 119, 111, 104, 90, 78, 68, 59, 55, 51, 47, 44, 38, 33, 28, 24, 22, 20, 18, 16,
                13, 11, 9, 7, 6, 5, 4, 3, 2, 1, 0,
            ],
        ),
        (
            51,
            &[
                127, 111, 97, 84, 73, 63, 55, 48, 44, 41, 38, 35, 30, 26, 22, 19, 16, 13, 11, 9, 7,
                6, 5, 4, 3, 2, 1, 0,
            ],
        ),
        (
            52,
            &[
                127, 111, 97, 84, 73, 63, 55, 48, 41, 35, 30, 26, 22, 19, 16, 13, 11, 9, 7, 6, 5,
                4, 3, 2, 1, 0,
            ],
        ),
        // His resolved table has 73 for the third level; his measurement there says 71 to 72, and
        // 72 is what formula 3 makes of 83 and what makes the next level, 62: a slip of the pen.
        (53, &[127, 95, 83, 72, 62, 54, 47, 41, 35, 30, 26, 22, 19, 16, 11, 8, 5, 3, 2, 1, 0]),
        (54, &[127, 95, 83, 72, 62, 54, 40, 29, 21, 15, 13, 11, 9, 7, 5, 3, 2, 1, 0]),
        (55, &[127, 95, 71, 53, 39, 29, 21, 15, 13, 11, 9, 7, 5, 3, 2, 1, 0]),
        (56, &[127, 95, 71, 53, 39, 29, 21, 15, 11, 8, 5, 3, 2, 1, 0]),
        (57, &[127, 95, 71, 53, 39, 29, 21, 15, 11, 8, 5, 3, 1, 0]),
        (58, &[127, 95, 71, 35, 17, 8, 3, 2, 1, 0]),
        (59, &[127, 63, 31, 15, 7, 3, 1, 0]),
    ];
    for (rate, column) in columns {
        // The counter's value when the attack starts is not known (andete's results vary with it).
        let found = (0..16).any(|start| {
            let mut level = 127;
            let mut path = vec![level];
            for counter in start..start + 64 {
                level = attack_step(level, rate, counter);
                path.push(level);
                if level == 0 {
                    break;
                }
            }
            path == column
        });
        assert!(found, "rate {rate}");
    }
}

#[test]
fn attack_rates_0_to_3_and_60_to_63_do_not_move_an_attack_under_way() {
    for rate in (0..4).chain(60..64) {
        assert!((0..1 << 14).all(|counter| attack_step(100, rate, counter) == 100));
    }
}

#[test]
fn the_effective_rate_is_four_times_the_rate_plus_the_key_scale_as_andete_measured() {
    // andete, `20151224/sl-ksr.txt`, a to j: (R, KSR, block, F-number's top bit, rate).
    let measured = [
        (4, false, 4, 0, 18),
        (4, false, 4, 1, 18),
        (4, true, 1, 0, 18),
        (3, true, 3, 0, 18),
        (2, true, 5, 0, 18),
        (4, true, 4, 1, 25),
        (4, true, 4, 0, 24),
        (4, true, 3, 0, 22),
        (3, true, 5, 0, 22),
        (2, false, 5, 0, 10),
    ];
    for (r, ksr, block, top, rate) in measured {
        assert_eq!(effective(r, ksr, block, top << 8), rate);
    }
    // The manual: R = 0 is rate 0 whatever the key; at most 63.
    assert_eq!(effective(0, true, 7, 0x100), 0);
    assert_eq!(effective(15, true, 7, 0x100), 63);
}

#[test]
fn the_key_scale_level_is_what_the_manual_gives_and_andete_measured() {
    // andete, `20151216/ksl.txt`: block 7 for KSL 1 to 3, in envelope steps, and some of the other
    // blocks that he measured, as (KSL, block, F-number's top four bits, steps).
    let tables = Tables::new();
    let rows: [(u8, [u8; 16]); 3] = [
        (1, [0, 12, 16, 18, 20, 21, 22, 23, 24, 25, 25, 26, 26, 27, 27, 28]),
        (2, [0, 24, 32, 37, 40, 43, 45, 47, 48, 50, 51, 52, 53, 54, 55, 56]),
        (3, [0, 48, 64, 74, 80, 86, 90, 94, 96, 100, 102, 104, 106, 108, 110, 112]),
    ];
    for (ksl, row) in rows {
        for (top, &steps) in row.iter().enumerate() {
            assert_eq!(tables.key_scale(ksl, 7, (top as u32) << 5), steps, "{ksl} {top}");
        }
    }
    let sparse = [
        (2, 2, 5, 3),
        (2, 3, 6, 13),
        (2, 3, 7, 15),
        (2, 4, 8, 24),
        (2, 5, 0xA, 35),
        (2, 6, 0xD, 46),
        (3, 1, 9, 4),
        (3, 1, 0xF, 16),
        (3, 2, 7, 14),
        (3, 3, 3, 10),
        (3, 4, 2, 16),
        (3, 5, 3, 42),
        (3, 6, 0xB, 88),
        (3, 0, 8, 0),
    ];
    for (ksl, block, top, steps) in sparse {
        assert_eq!(tables.key_scale(ksl, block, top << 5), steps, "{ksl} {block} {top}");
    }
    assert!((0..512).all(|fnum| tables.key_scale(0, 7, fnum) == 0));
}

#[test]
fn the_tremolo_is_a_triangle_of_14_levels_held_15_8_and_3_places_of_64_samples() {
    // andete, `20151128/am.txt`.
    let levels: Vec<u8> = (0..210).map(tremolo).collect();
    assert_eq!(levels.iter().max(), Some(&13));
    let mut runs: Vec<(u8, u32)> = Vec::new();
    // From the last place of 0 before the rise, round the cycle.
    for &level in levels.iter().cycle().skip(206).take(210) {
        match runs.last_mut() {
            Some((l, n)) if *l == level => *n += 1,
            _ => runs.push((level, 1)),
        }
    }
    let mut expected = vec![(0, 15)];
    expected.extend((1..13).map(|l| (l, 8)));
    expected.push((13, 3));
    expected.extend((1..13).rev().map(|l| (l, 8)));
    assert_eq!(runs, expected);

    // In the chip, a place lasts 64 samples: a whole cycle is 13,440 (3.7 Hz).
    let mut opll = Opll::new(&NONE);
    opll.run_to(13_440 * DIVIDER);
    assert_eq!(opll.am, 0);
    opll.run_to(64 * DIVIDER);
    assert_eq!(opll.am, 0);
    opll.run_to(13_441 * DIVIDER);
    assert_eq!(opll.am, 0);
    opll.run_to(13_504 * DIVIDER);
    assert_eq!(opll.am, 1);
}

/// Every 18th bit of the noise register from `state`, starting `offset` steps in.
fn every_18th(mut state: u32, offset: u32, count: usize) -> Vec<u32> {
    for _ in 0..offset {
        state = noise_step(state);
    }
    let mut bits = Vec::new();
    for _ in 0..count {
        bits.push(state & 1);
        for _ in 0..18 {
            state = noise_step(state);
        }
    }
    bits
}

#[test]
fn the_noise_seen_once_a_sample_follows_the_recurrence_andete_measured() {
    // andete, `lfsr/lfsr.txt`: 120 bits of the snare drum's noise, which fit
    // x^23 + x^9 + x^8 + x + 1 (each bit the parity of the bits 1, 8, 9 and 23 before it).
    let measured = "110101001001110110010011010111010111000010110100011001110010\
                    011010010110000111011001010001011100011100011011111010010001";
    let measured: Vec<u32> = measured.bytes().map(|b| u32::from(b - b'0')).collect();
    let fits = |bits: &[u32]| {
        (23..bits.len()).all(|n| bits[n] == bits[n - 1] ^ bits[n - 8] ^ bits[n - 9] ^ bits[n - 23])
    };
    assert!(fits(&measured));
    assert!(fits(&every_18th(1, 0, 2000)));
    assert!(fits(&every_18th(0x5A5A5, 7, 2000)));
    // The register never reaches 0 from another value, and runs 2^23 − 1 steps before it repeats.
    let mut state = 1;
    for step in 1..(1u32 << 23) {
        state = noise_step(state);
        assert!(state != 1 || step == (1 << 23) - 1);
        assert_ne!(state, 0);
    }
    assert_eq!(state, 1);
}

#[test]
fn andetes_measured_high_hat_and_snare_drum_noise_come_from_one_register_three_steps_apart() {
    // andete, `rhythm/rhythm.md`, update of 2020-01-02: 50 noise bits of each, played together.
    let hh = "00011000110100100001001000110011000010110011001101";
    let sd = "10010001100000110111000101001100101101111111010011";
    // Each bit is a parity of the register's 23 starting bits: solve for them over GF(2).
    let mut rows: Vec<(u32, u32)> = Vec::new();
    let unit: Vec<u32> = (0..23).map(|i| 1 << i).collect();
    let symbolic = |offset: u32, count: usize| -> Vec<u32> {
        // The same register on masks of the starting bits.
        let mut state = unit.clone();
        let step = |s: &mut Vec<u32>| {
            let bit = s[0] ^ s[14];
            s.remove(0);
            s.push(bit);
        };
        for _ in 0..offset {
            step(&mut state);
        }
        let mut out = Vec::new();
        for _ in 0..count {
            out.push(state[0]);
            for _ in 0..18 {
                step(&mut state);
            }
        }
        out
    };
    for (mask, bit) in symbolic(13, 50).into_iter().zip(hh.bytes()) {
        rows.push((mask, u32::from(bit - b'0')));
    }
    for (mask, bit) in symbolic(16, 50).into_iter().zip(sd.bytes()) {
        rows.push((mask, u32::from(bit - b'0')));
    }
    let mut pivots: Vec<(u32, u32)> = Vec::new();
    for (mut mask, mut value) in rows {
        for &(p, v) in &pivots {
            if mask & (p & p.wrapping_neg()) != 0 {
                mask ^= p;
                value ^= v;
            }
        }
        if mask == 0 {
            assert_eq!(value, 0, "the measured bits contradict one register");
        } else {
            let low = mask & mask.wrapping_neg();
            for (p, v) in &mut pivots {
                if *p & low != 0 {
                    *p ^= mask;
                    *v ^= value;
                }
            }
            pivots.push((mask, value));
        }
    }
    // A starting register that gives them: and it gives the bits back through the chip's rule.
    let state = pivots.iter().fold(0, |s, &(p, v)| s | (v * (p & p.wrapping_neg())));
    let to_bits =
        |bits: Vec<u32>| bits.into_iter().map(|b| char::from(b'0' + b as u8)).collect::<String>();
    assert_eq!(to_bits(every_18th(state, 13, 50)), hh);
    assert_eq!(to_bits(every_18th(state, 16, 50)), sd);
}

/// A chip that plays `bytes` as the user's instrument on channel 0 at F-number `fnum` and block
/// `block`, volume 0, keyed on at the end of the writes. Returns it and the time of the key on.
fn playing(bytes: [u8; 8], fnum: u16, block: u8) -> (Opll, u64) {
    let mut opll = Opll::new(&NONE);
    let at = user(&mut opll, bytes, 0);
    let at = pokes(&mut opll, &[(0x10, fnum as u8), (0x30, 0x00)], at);
    let key = (fnum >> 8) as u8 | block << 1 | 0x10;
    let at = poke(&mut opll, 0x20, key, at);
    opll.run_to(at);
    (opll, at)
}

/// Runs to the end of the next sample.
fn one(opll: &mut Opll) {
    opll.run_to((opll.sample + 1) * DIVIDER);
}

#[test]
fn a_channel_gives_every_sample_of_andetes_two_operator_model() {
    // andete, `20151203/mod-car.txt` and `20151212/fb.txt`: modulator and carrier at F-number
    // $40, block 0, MULTI 0, attack 15, decay 0, sustained; TL and FB as below. His model, written
    // from his description: the modulator's phase one sample behind the carrier's, its output
    // halved, twice that added to the carrier's phase, and the last two outputs fed back.
    let tables = Tables::new();
    for (tl, fb) in [(63, 0), (37, 0), (8, 0), (0, 0), (37, 7), (63, 7), (0, 5), (0, 7)] {
        let side = Side { eg: 1, ar: 15, ..Side::default() };
        let (mut opll, _) = playing(instrument(side, side, tl, fb), 0x40, 0);
        // The samples since the key on, which the carrier's phase counts (32 a sample).
        let done = (opll.ops[1].phase / 32) as usize;
        let mut got = opll.samples()[opll.samples().len() - done..].to_vec();
        opll.clear();
        let (mut last, mut before) = (0i32, 0i32);
        for k in 0..16 * 1024u32 {
            if k as usize >= done {
                one(&mut opll);
                got.extend_from_slice(opll.samples());
                opll.clear();
            }
            let feedback = if fb == 0 { 0 } else { (last + before) >> (8 - fb) };
            let m =
                tables.operator((k / 16).wrapping_add_signed(feedback) & 0x3FF, false, 2 * tl) >> 1;
            (before, last) = (last, m);
            let c = tables.operator(((k + 1) / 16).wrapping_add_signed(2 * m) & 0x3FF, false, 0);
            let sample = got[k as usize];
            assert_eq!(i32::from(sample), LEVEL * dac(c), "TL {tl} FB {fb} sample {k}");
        }
    }
}

#[test]
fn a_full_volume_sine_reaches_255_times_the_level() {
    let carrier = Side { eg: 1, ar: 15, ..Side::default() };
    let (mut opll, at) = playing(instrument(silent_modulator(), carrier, 63, 0), 0x100, 0);
    opll.run_to(at + 5000 * DIVIDER);
    let most = opll.samples().iter().max().copied();
    let least = opll.samples().iter().min().copied();
    assert_eq!(most, Some(255 * LEVEL as i16));
    assert_eq!(least, Some(-255 * LEVEL as i16));
}

#[test]
fn an_attack_with_rate_15_is_at_level_0_in_the_first_sample_after_the_damp() {
    // andete, `20170126/attack.txt`, 2.8: a sine of four samples is at full scale on the first.
    // F-number 256 at block 7 and MULTI 1 move 64 of the sine's 1,024 places a sample.
    let carrier = Side { eg: 1, ar: 15, ml: 1, ..Side::default() };
    let (mut opll, at) = playing(instrument(silent_modulator(), carrier, 63, 0), 0x100, 7);
    opll.run_to(at + 16 * DIVIDER);
    assert_eq!(opll.ops[1].env, 0);
    let tables = Tables::new();
    let first = opll.samples().iter().position(|&s| s != 0).unwrap();
    // The first sample after the key on is the sine at 64 places, at full envelope.
    assert_eq!(i32::from(opll.samples()[first]), LEVEL * dac(tables.operator(64, false, 0)));
    assert_eq!(opll.samples()[first + 3], 255 * LEVEL as i16);
}

#[test]
fn an_attack_rate_of_15_pauses_an_attack_under_way() {
    // andete, `20170126/attack.txt`, 2.8, "toggle attack 15".
    let carrier = Side { eg: 1, ar: 6, ..Side::default() };
    let (mut opll, at) = playing(instrument(quiet_modulator(), carrier, 63, 0), 0x100, 0);
    opll.run_to(at + 1500 * DIVIDER);
    assert_eq!(opll.ops[1].eg, Eg::Attack);
    let paused = opll.ops[1].env;
    let now = opll.sample * DIVIDER;
    let at = poke(&mut opll, 0x05, 0xF0, now);
    opll.run_to(at + 20_000 * DIVIDER);
    assert_eq!(opll.ops[1].eg, Eg::Attack);
    assert!(opll.ops[1].env <= paused && opll.ops[1].env + 8 >= paused);
    let level = opll.ops[1].env;
    let now = opll.sample * DIVIDER;
    let at = poke(&mut opll, 0x05, 0x60, now);
    opll.run_to(at + 5000 * DIVIDER);
    assert!(opll.ops[1].env < level);
}

/// The level at which the carrier's next attack starts: it runs until the carrier attacks.
fn attack_start(opll: &mut Opll) -> u8 {
    for _ in 0..100_000 {
        one(opll);
        if opll.ops[1].eg == Eg::Attack {
            return opll.ops[1].env;
        }
    }
    panic!("no attack");
}

#[test]
fn an_attack_after_a_damp_starts_at_124_and_after_a_finished_release_at_127() {
    // andete, `20170126/attack.txt`, 2.9. Attack 0 holds the level where the attack starts.
    let carrier = Side { eg: 1, ar: 0, rr: 15, ..Side::default() };
    let bytes = instrument(quiet_modulator(), carrier, 63, 0);
    // Sustain at level 0: an attack of rate 15 first.
    let (mut opll, _) =
        playing(instrument(quiet_modulator(), Side { ar: 15, ..carrier }, 63, 0), 0, 0);
    one(&mut opll);
    assert_eq!(opll.ops[1].env, 0);
    // Key off with release 0 keeps the level at 0, then key on: the damp phase takes it to 124.
    let now = opll.sample * DIVIDER;
    let at = user(&mut opll, instrument(quiet_modulator(), Side { rr: 0, ..carrier }, 63, 0), now);
    let at = poke(&mut opll, 0x20, 0x00, at);
    let at = poke(&mut opll, 0x20, 0x10, at + 10 * DIVIDER);
    opll.run_to(at);
    assert_eq!(opll.ops[1].eg, Eg::Damp);
    assert_eq!(attack_start(&mut opll), 124);
    // A release that finishes (rate 15) leaves 127, and the attack starts there.
    let now = opll.sample * DIVIDER;
    let at = user(&mut opll, bytes, now);
    let at = poke(&mut opll, 0x20, 0x00, at);
    let at = poke(&mut opll, 0x20, 0x10, at + 1000 * DIVIDER);
    opll.run_to(at);
    assert_eq!(attack_start(&mut opll), 127);
}

#[test]
fn the_damp_phase_falls_at_rate_12_with_the_key_scale() {
    // andete, `20151231/envelope.txt`: "the damp-phase behaves just like a decay- or
    // release-phase with basis rate=12", 10 ms for 48 dB at block 0 (the manual says 10 ms too).
    for (block, ksr, top, rate) in
        [(0u8, 0u8, 0u16, 48u8), (7, 0, 0, 51), (7, 1, 1, 63), (2, 1, 0, 52)]
    {
        let side = Side { eg: 1, ar: 15, kr: ksr, ..Side::default() };
        let (mut opll, _) = playing(instrument(side, side, 63, 0), top << 8, block);
        one(&mut opll);
        assert_eq!(opll.ops[1].env, 0);
        let now = opll.sample * DIVIDER;
        let at = poke(&mut opll, 0x20, top as u8 | block << 1, now);
        let at = poke(&mut opll, 0x20, top as u8 | block << 1 | 0x10, at);
        opll.run_to(at);
        // The same steps as a decay at that rate, from where the counter is.
        let mut expected = opll.ops[1].env;
        let mut counter = opll.counter;
        let mut samples = 0;
        while expected < 124 {
            assert_eq!(opll.ops[1].eg, Eg::Damp);
            expected = decay_step(expected, rate, counter);
            counter += 1;
            one(&mut opll);
            assert_eq!(opll.ops[1].env, expected);
            samples += 1;
        }
        if rate == 48 {
            // 124 levels, 4 samples each: about 10 ms at 49,716 samples a second.
            assert!((490..=500).contains(&samples), "{samples}");
        }
    }
}

#[test]
fn the_decay_stops_at_eight_times_the_sustain_level() {
    // andete, `20151224/sl-ksr.txt`: SL n stops at level 8n.
    for sl in 0..16u8 {
        let carrier = Side { eg: 1, ar: 15, dr: 12, sl, ..Side::default() };
        let (mut opll, at) = playing(instrument(quiet_modulator(), carrier, 63, 0), 0x100, 4);
        opll.run_to(at + 3000 * DIVIDER);
        assert_eq!(opll.ops[1].env, 8 * sl);
        assert_eq!(opll.ops[1].eg, Eg::Sustain);
    }
}

#[test]
fn a_decay_that_passes_its_sustain_level_on_an_odd_level_stops_at_the_next_and_a_new_sl_above_it_is_never_met()
 {
    // andete, `20151231/envelope.txt`, b3: SL 1 stopped at level 9; b2: an SL above the level
    // lets the decay go on to the end.
    let mut opll = Opll::new(&NONE);
    opll.user = instrument(quiet_modulator(), Side { eg: 1, sl: 1, ..Side::default() }, 63, 0);
    opll.key[0] = 0x10;
    opll.ops[1] = crate::Op { env: 7, eg: Eg::Decay, key: true, ..opll.ops[1] };
    // Decay rate 15: two levels a sample, 7 to 9.
    opll.user[5] = 0x0F;
    one(&mut opll);
    one(&mut opll);
    assert_eq!(opll.ops[1].env, 9);
    assert_eq!(opll.ops[1].eg, Eg::Sustain);

    opll.ops[1] = crate::Op { env: 30, eg: Eg::Decay, ..opll.ops[1] };
    opll.user[7] = 0x10; // SL 1 is above level 30
    for _ in 0..200 {
        one(&mut opll);
    }
    assert_eq!(opll.ops[1].env, 127);
    assert_eq!(opll.ops[1].eg, Eg::Decay);
}

#[test]
fn a_new_sustain_level_does_nothing_in_the_sustain_phase() {
    // andete, `20151231/envelope.txt`, b1.
    let carrier = Side { eg: 1, ar: 15, dr: 12, sl: 2, ..Side::default() };
    let (mut opll, at) = playing(instrument(quiet_modulator(), carrier, 63, 0), 0x100, 4);
    opll.run_to(at + 3000 * DIVIDER);
    assert_eq!(opll.ops[1].env, 16);
    let now = opll.sample * DIVIDER;
    let at = poke(&mut opll, 0x07, 0x80, now);
    opll.run_to(at + 3000 * DIVIDER);
    assert_eq!(opll.ops[1].env, 16);
}

/// Samples between the carrier's moves once it is falling steadily.
fn interval(opll: &mut Opll) -> u32 {
    let mut moves = Vec::new();
    let mut level = opll.ops[1].env;
    for n in 0..40_000 {
        one(opll);
        if opll.ops[1].env != level {
            moves.push(n);
            level = opll.ops[1].env;
        }
        if moves.len() == 4 {
            break;
        }
    }
    assert_eq!(moves.len(), 4);
    moves[3] - moves[2]
}

#[test]
fn a_released_carrier_falls_at_rate_5_with_sus_7_in_a_percussive_tone_and_rr_in_a_sustained_one() {
    // andete, `20151231/envelope.txt`; the manual, III-1-6. At block 0 without KSR a rate of 4n
    // moves once in 2^(14 − n) samples (rates with low bits 0: every other turn).
    for (sustained, rr, sus, rate) in
        [(1u8, 3u8, false, 3u32), (1, 3, true, 5), (0, 3, false, 7), (0, 3, true, 5)]
    {
        let carrier = Side { eg: sustained, ar: 15, rr, ..Side::default() };
        let (mut opll, at) = playing(instrument(quiet_modulator(), carrier, 63, 0), 0x100, 0);
        let off = if sus { 0x20 } else { 0x00 };
        let at = poke(&mut opll, 0x20, off, at + 10 * DIVIDER);
        opll.run_to(at);
        assert_eq!(interval(&mut opll), 1 << (14 - rate), "EG {sustained} SUS {sus}");
    }
}

#[test]
fn a_percussive_tone_falls_at_its_release_rate_after_its_sustain_level_and_a_sustained_one_holds() {
    // andete, `20151231/envelope.txt`, "Percussive Tone": DR to SL, then RR while the key is on.
    for (eg, held) in [(0u8, false), (1, true)] {
        let carrier = Side { eg, ar: 15, dr: 12, sl: 2, rr: 4, ..Side::default() };
        let (mut opll, at) = playing(instrument(quiet_modulator(), carrier, 63, 0), 0x100, 0);
        opll.run_to(at + 2000 * DIVIDER);
        assert_eq!(opll.ops[1].eg, Eg::Sustain);
        let level = opll.ops[1].env;
        opll.run_to(at + 30_000 * DIVIDER);
        assert_eq!(opll.ops[1].env == level, held);
        if !held {
            // Rate 16: once in 1,024 samples.
            assert_eq!(interval(&mut opll), 1024);
        }
    }
}

#[test]
fn a_modulator_does_not_release_when_its_key_goes_off() {
    // andete, `20151231/envelope.txt`, "Modulator-envelope has no release phase?".
    let side = Side { eg: 1, ar: 15, dr: 12, sl: 2, rr: 15, ..Side::default() };
    let (mut opll, at) = playing(instrument(side, side, 0, 0), 0x100, 0);
    let at = poke(&mut opll, 0x20, 0x00, at + 2000 * DIVIDER);
    opll.run_to(at + 2000 * DIVIDER);
    assert_eq!(opll.ops[0].env, 16);
    assert_eq!(opll.ops[1].env, 127);
}

#[test]
fn an_operator_is_plus_zero_from_envelope_level_124_on() {
    // andete, `20160716/small-signals.txt`.
    let opll = Opll::new(&NONE);
    for phase in [0x100, 0x300] {
        assert_eq!(
            opll.operator(phase, false, 0, 123).signum(),
            if phase == 0x100 { 1 } else { -1 }
        );
        assert_eq!(opll.operator(phase, false, 0, 124), 0);
        assert_eq!(opll.operator(phase, false, 0, 127), 0);
    }
}

/// An instrument of fast attack, no decay, sustained, for each operator.
fn held() -> [u8; 8] {
    let side = Side { eg: 1, ar: 15, ..Side::default() };
    instrument(side, side, 63, 0)
}

/// A chip in rhythm mode with `held` rhythm instruments, channels 6 to 8 at F-number $100 and
/// blocks 2, 3 and 4, every volume 0, and the rhythm keys `keys`.
fn drums(keys: u8) -> (Opll, u64) {
    let mut patches = NONE;
    patches[15..].fill(held());
    let mut opll = Opll::new(&patches);
    let at = pokes(
        &mut opll,
        &[(0x16, 0x00), (0x17, 0x00), (0x18, 0x00), (0x26, 0x05), (0x27, 0x07), (0x28, 0x09)],
        0,
    );
    let at = pokes(&mut opll, &[(0x36, 0x00), (0x37, 0x00), (0x38, 0x00), (0x0E, 0x20 | keys)], at);
    opll.run_to(at);
    (opll, at)
}

#[test]
fn in_rhythm_mode_the_bass_drum_is_channel_6_put_out_twice() {
    // The manual, III-4 and figure III-3; andete, `rhythm/rhythm.md`.
    let side = Side { eg: 1, ar: 12, dr: 3, sl: 4, ml: 2, ..Side::default() };
    let bytes = instrument(side, Side { ml: 1, ..side }, 20, 3);
    let mut melodic = Opll::new(&NONE);
    let at = user(&mut melodic, bytes, 0);
    let at = pokes(&mut melodic, &[(0x16, 0x20), (0x36, 0x03), (0x26, 0x15)], at);
    let mut patches = NONE;
    patches[15] = bytes;
    let mut rhythm = Opll::new(&patches);
    // The same number of writes, so that both key on at the same time.
    let mut writes: Vec<(u8, u8)> = (0u8..8).map(|r| (r, 0)).collect();
    writes[0] = (0x26, 0x05);
    writes.extend([(0x16, 0x20), (0x36, 0x03), (0x0E, 0x30)]);
    let at2 = pokes(&mut rhythm, &writes, 0);
    assert_eq!(at, at2);
    melodic.run_to(at + 5000 * DIVIDER);
    rhythm.run_to(at + 5000 * DIVIDER);
    let doubled: Vec<i16> = melodic.samples().iter().map(|&s| 2 * s).collect();
    assert!(doubled.iter().any(|&s| s != 0));
    assert_eq!(rhythm.samples(), doubled);
}

#[test]
fn each_rhythm_sound_plays_with_its_key_in_0e_or_its_channels_key_at_its_volume() {
    // The manual, III-1-7 and III-1-8; andete, `rhythm/rhythm.md` ("as-if the 'corresponding'
    // bits are OR'ed together").
    let sounds = [
        (0x10, mute::BASS_DRUM, 0x36, 0x0F, 6),
        (0x01, mute::HIGH_HAT, 0x37, 0xF0, 7),
        (0x08, mute::SNARE_DRUM, 0x37, 0x0F, 7),
        (0x04, mute::TOM_TOM, 0x38, 0xF0, 8),
        (0x02, mute::TOP_CYMBAL, 0x38, 0x0F, 8),
    ];
    let all = sounds.iter().fold(0, |m, s| m | s.1);
    for (key, bit, volume_register, volume_bits, channel) in sounds {
        let loudness = |opll: &mut Opll, from: u64| {
            opll.clear();
            opll.run_to(from + 3000 * DIVIDER);
            opll.samples().iter().map(|&s| i64::from(s).abs()).sum::<i64>()
        };
        // Its own key only, everything else muted.
        let (mut opll, at) = drums(key);
        opll.set_muted(all & !bit);
        let loud = loudness(&mut opll, at);
        assert!(loud > 0, "{bit:x}");
        // Its volume at 15 makes it quieter.
        let now = opll.sample * DIVIDER;
        let at = poke(&mut opll, volume_register, volume_bits, now);
        assert!(loudness(&mut opll, at) * 8 < loud, "{bit:x}");
        // Muted, nothing.
        let (mut opll, at) = drums(key);
        opll.set_muted(all);
        assert_eq!(loudness(&mut opll, at), 0);
        // No key: nothing; the channel's key bit: it plays.
        let (mut opll, at) = drums(0);
        opll.set_muted(all & !bit);
        assert_eq!(loudness(&mut opll, at), 0, "{bit:x}");
        let key_register = 0x20 + channel;
        let block = [0x05, 0x07, 0x09][usize::from(channel - 6)];
        let now = opll.sample * DIVIDER;
        let at = poke(&mut opll, key_register, block | 0x10, now);
        assert!(loudness(&mut opll, at) > 0, "{bit:x}");
    }
}

#[test]
fn the_top_cymbal_is_always_at_full_scale_either_way() {
    // andete, `rhythm/rhythm.md`, "Top cymbal": it reaches −255 and +255.
    let (mut opll, at) = drums(0x02);
    opll.set_muted(mute::BASS_DRUM | mute::HIGH_HAT | mute::SNARE_DRUM | mute::TOM_TOM);
    opll.clear();
    opll.run_to(at + 4000 * DIVIDER);
    let full = 2 * 255 * LEVEL as i16;
    assert!(opll.samples()[2..].iter().all(|&s| s == full || s == -full));
    assert!(opll.samples().contains(&full) && opll.samples().contains(&-full));
}

#[test]
fn the_snare_drum_gives_plus_zero_minus_full_plus_full_and_minus_zero_from_the_noise_and_a_phase_bit()
 {
    // andete, `rhythm/rhythm.md`, "Snare drum" and its update: four values; with a phase that
    // stands still (F-number 0) the noise alone chooses between two of them.
    let (mut opll, _) = drums(0x08);
    opll.set_muted(!mute::SNARE_DRUM);
    let now = opll.sample * DIVIDER;
    let at = pokes(&mut opll, &[(0x17, 0x00), (0x27, 0x00)], now);
    opll.clear();
    opll.run_to(at + 2000 * DIVIDER);
    let full = 2 * 255 * LEVEL as i16;
    let samples = &opll.samples()[2..];
    // Bit 8 of the high hat's phase stands still too: +full and +0, or −full and −0.
    let loud = samples.iter().copied().find(|&s| s != 0).unwrap();
    assert!(loud == full || loud == -full);
    assert!(samples.iter().all(|&s| s == 0 || s == loud));
    assert!(samples.contains(&0));
    // Moving, it takes all four (+0 and −0 are both 0 here).
    let now = opll.sample * DIVIDER;
    let at = pokes(&mut opll, &[(0x17, 0x50), (0x27, 0x05)], now);
    opll.clear();
    opll.run_to(at + 20_000 * DIVIDER);
    let samples = &opll.samples()[2..];
    assert!(samples.iter().all(|&s| s == 0 || s == full || s == -full));
    assert!(samples.contains(&-full) && samples.contains(&full));
}

#[test]
fn the_high_hat_takes_the_four_phases_andete_found() {
    // andete, `rhythm/rhythm.md`, "High hat": phases $D0, $234, $34 and $2D0.
    let (mut opll, at) = drums(0x01);
    opll.set_muted(!mute::HIGH_HAT);
    opll.clear();
    opll.run_to(at + 20_000 * DIVIDER);
    let tables = Tables::new();
    let values: Vec<i16> = [0xD0, 0x234, 0x34, 0x2D0]
        .iter()
        .map(|&p| (2 * LEVEL * dac(tables.operator(p, false, 0))) as i16)
        .collect();
    let samples = &opll.samples()[2..];
    assert!(samples.iter().all(|s| values.contains(s)));
    for value in values {
        assert!(samples.contains(&value), "{value}");
    }
}

#[test]
fn a_whole_pal_frame_fits_in_the_buffer_and_more_is_dropped_without_growing_it() {
    let mut opll = Opll::new(&NONE);
    opll.run_to(228 * 313);
    assert_eq!(opll.samples().len(), (228 * 313usize).div_ceil(DIVIDER as usize));
    opll.run_to(DIVIDER * 100_000);
    assert_eq!(opll.samples().len(), ROOM);
    assert_eq!(opll.sample, 100_000);
    opll.clear();
    opll.run_to(DIVIDER * 100_001);
    assert_eq!(opll.samples().len(), 1);
}

#[test]
fn a_write_is_heard_from_the_first_sample_that_starts_at_or_after_it() {
    let carrier = Side { eg: 1, ar: 15, ..Side::default() };
    let mut opll = Opll::new(&NONE);
    let at = user(&mut opll, instrument(quiet_modulator(), carrier, 63, 0), 0);
    let at = pokes(&mut opll, &[(0x10, 0x00), (0x30, 0x00)], at);
    let start = at.next_multiple_of(DIVIDER) + 10 * DIVIDER;
    // Key on at one clock after a sample's start: the next sample is the first to hear it.
    opll.write_address(0x20, start - 20);
    opll.write_data(0x1F, start + 1);
    assert_eq!(opll.sample, start / DIVIDER + 1);
    assert!(!opll.ops[1].key);
    one(&mut opll);
    assert!(opll.ops[1].key);
}

/// Some made-up instruments: random bytes, with fast attacks more often than not.
fn made_up(random: &mut Random) -> Patches {
    let mut patches = NONE;
    for patch in &mut patches {
        for byte in patch.iter_mut() {
            *byte = random.byte();
        }
        if random.below(3) != 0 {
            patch[4] |= 0xC0;
            patch[5] |= 0xC0;
        }
    }
    patches
}

/// A register write that a program might make: mostly the ones that make sound.
fn some_write(random: &mut Random) -> (u8, u8) {
    let channel = random.below(9) as u8;
    match random.below(12) {
        0..=2 => (0x20 + channel, random.byte() & 0x3F),
        3 => (0x20 + channel, 0x10 | (random.byte() & 0x2F)),
        4 | 5 => (0x10 + channel, random.byte()),
        6 => (0x30 + channel, random.byte()),
        7 => (random.below(8) as u8, random.byte()),
        8 => (0x0E, random.byte() & 0x3F),
        9 => (0x0E, 0x20 | random.byte()),
        10 => (0x19 + random.below(7) as u8, random.byte()),
        _ => (random.byte(), random.byte()),
    }
}

/// Random writes at random times. `small` also asks for the sound between them, at random short
/// distances; `one_by_one` makes it one sample at a time.
fn play(seed: u64, small: bool, one_by_one: bool) -> (Vec<i16>, Opll) {
    let mut random = Random(seed);
    // The distances of the small runs come from their own source, so that the writes are the same.
    let mut distances = Random(seed ^ 0x5555_AAAA_0F0F_F0F0);
    let mut opll = Opll::new(&made_up(&mut random));
    let mut sound = Vec::new();
    let mut at = random.below(1000);
    for _ in 0..1500 {
        let next = at + random.below(3000);
        if small {
            while at < next {
                at += 1 + distances.below(400);
                if one_by_one {
                    opll.catch_up_one_by_one(at.min(next));
                } else {
                    opll.run_to(at.min(next));
                }
            }
        }
        at = next;
        let (register, value) = some_write(&mut random);
        if one_by_one {
            opll.catch_up_one_by_one(at);
        }
        opll.write_address(register, at);
        at += random.below(30);
        if one_by_one {
            opll.catch_up_one_by_one(at);
        }
        opll.write_data(value, at);
        if opll.samples().len() > ROOM / 2 {
            sound.extend_from_slice(opll.samples());
            opll.clear();
        }
    }
    if one_by_one {
        opll.catch_up_one_by_one(at + 50_000);
    }
    opll.run_to(at + 50_000);
    sound.extend_from_slice(opll.samples());
    // When it was cleared depends on how the sound was asked for.
    opll.clear();
    (sound, opll)
}

#[test]
fn sound_made_in_one_batch_is_the_same_as_in_many_small_ones_and_one_sample_at_a_time() {
    for seed in 1..13 {
        let (batch, chip) = play(seed, false, false);
        let (small, small_chip) = play(seed, true, false);
        let (steps, steps_chip) = play(seed, true, true);
        assert!(batch.iter().filter(|&&s| s != 0).count() > 1000, "seed {seed}");
        assert_eq!(batch, small, "seed {seed}");
        assert_eq!(batch, steps, "seed {seed}");
        assert_eq!(chip, small_chip);
        assert_eq!(chip, steps_chip);
    }
}

#[test]
fn every_sample_fits_the_documented_range() {
    for seed in 50..56 {
        let (sound, _) = play(seed, false, false);
        assert!(sound.iter().all(|&s| i32::from(s).abs() <= 4080 * LEVEL));
    }
}

fn save(opll: &mut Opll) -> Vec<u8> {
    let mut io = StateIo::save();
    opll.state(&mut io);
    io.into_bytes()
}

fn load(opll: &mut Opll, state: &[u8]) -> Result<(), String> {
    let mut io = StateIo::load(state.to_vec());
    opll.state(&mut io);
    io.failed().map_or(Ok(()), |why| Err(why.to_owned()))
}

#[test]
fn a_loaded_chip_goes_on_as_the_one_that_was_saved() {
    for seed in 1..6 {
        let mut random = Random(seed * 77);
        let (_, mut opll) = play(seed, false, false);
        // Somewhere inside a sample.
        opll.run_to(opll.sample * DIVIDER + 1 + random.below(70));
        let state = save(&mut opll);
        opll.clear();
        // A chip with the same instruments that did something else.
        let mut other = Opll::new(opll.patches());
        let (_, played) = play(seed + 100, false, false);
        other.ops = played.ops;
        other.counter = played.counter;
        load(&mut other, &state).unwrap();
        other.clear();
        for _ in 0..300 {
            let at = opll.sample * DIVIDER + random.below(3000);
            let (register, value) = some_write(&mut random);
            for chip in [&mut opll, &mut other] {
                chip.write_address(register, at);
                chip.write_data(value, at + 12);
            }
        }
        assert_eq!(opll, other);
    }
}

#[test]
fn a_state_with_values_the_chip_cannot_have_is_refused() {
    let mut opll = Opll::new(&NONE);
    opll.noise = 0;
    let state = save(&mut opll);
    assert!(load(&mut Opll::new(&NONE), &state).is_err());
    let mut opll = Opll::new(&NONE);
    opll.ops[3].env = 200;
    let state = save(&mut opll);
    assert!(load(&mut Opll::new(&NONE), &state).is_err());
}

/// When this fails, what is in a state changed: give its section a new version, and still read
/// the one before.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Opll::new(&NONE).state(&mut io);
    assert_eq!(io.shape_hash(), 9990529072006312288, "{}", io.shape());
}

#[test]
fn clearing_the_registers_silences_it_and_keeps_its_counter_and_time() {
    let mut opll = Opll::new(&NONE);
    let tone = instrument(silent_modulator(), quiet_modulator(), 0, 0);
    let mut at = user(&mut opll, tone, 0);
    at = pokes(&mut opll, &[(0x10, 0x80), (0x30, 0x00), (0x20, 0x18), (0x0E, 0x20)], at);
    opll.run_to(at + DIVIDER * 200);
    assert!(opll.samples().iter().any(|&s| s != 0), "the tone plays before");
    let (counter, sample) = (opll.counter, opll.sample);
    opll.clear_registers(at + DIVIDER * 200);
    assert_eq!(opll.registers(), Opll::new(&NONE).registers());
    assert_eq!((opll.counter, opll.sample, opll.am), (counter, sample, 0));
    opll.clear();
    opll.run_to(at + DIVIDER * 400);
    assert_eq!(opll.samples().len(), 200);
    assert!(opll.samples().iter().all(|&s| s == 0), "silent after");
}
