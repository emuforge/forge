use forge_state::StateIo;

use crate::{AUDIO_DIVIDER, Load, Pokey};

#[test]
fn timer_irq_fires_and_clears_via_irqen() {
    let mut pokey = Pokey::new();
    pokey.write(0x08, 0x40); // AUDCTL: Ch0 at 1.79 MHz
    pokey.write(0x00, 6); // AUDF0 = 6: every 6 + 4 cycles at 1.79 MHz
    pokey.write(0x09, 0); // STIMER reload
    pokey.write(0x0E, 0x01); // IRQEN bit 0
    assert!(!pokey.irq());

    pokey.tick(9);
    assert!(!pokey.irq());
    pokey.tick(1);
    assert!(pokey.irq());
    assert_eq!(pokey.read(0x0E) & 0x01, 0x00);

    // Clearing bit 0 in IRQEN acknowledges the IRQ.
    pokey.write(0x0E, 0x00);
    assert!(!pokey.irq());
    assert_eq!(pokey.read(0x0E) & 0x01, 0x01);
}

#[test]
fn pot_scan_latches_targets_and_clears_allpot() {
    let mut pokey = Pokey::new();
    pokey.set_pot(0, 40);
    pokey.set_pot(1, 180);
    pokey.write(0x0F, 0x07); // SKCTL: fast pot scan + normal mode
    pokey.write(0x0B, 0); // POTGO
    assert_eq!(pokey.read(0x08), 0xFF);

    pokey.tick(50);
    assert_eq!(pokey.read(0x00), 40);
    assert_eq!(pokey.read(0x08) & 0x01, 0);
    assert_ne!(pokey.read(0x08) & 0x02, 0);

    pokey.tick(200);
    assert_eq!(pokey.read(0x01), 180);
    assert_eq!(pokey.read(0x08), 0x00);
}

#[test]
fn audio_output_and_savestate_roundtrip() {
    let mut pokey = Pokey::new();
    pokey.write(0x00, 12); // AUDF0
    pokey.write(0x01, 0xAF); // Pure tone, max volume
    pokey.write(0x09, 0); // STIMER
    pokey.tick(AUDIO_DIVIDER * 64);
    assert_eq!(pokey.audio().len(), 64);
    assert!(pokey.audio().iter().any(|&s| s > 0));

    let mut save = StateIo::save();
    forge_state::Stateful::state(&mut pokey, &mut save);
    let bytes = save.into_bytes();

    let mut loaded = Pokey::new();
    let mut load = StateIo::load(bytes);
    forge_state::Stateful::state(&mut loaded, &mut load);
    assert!(load.failed().is_none(), "{:?}", load.failed());

    pokey.clear_audio();
    loaded.clear_audio();
    pokey.tick(AUDIO_DIVIDER * 32);
    loaded.tick(AUDIO_DIVIDER * 32);
    assert_eq!(pokey.audio(), loaded.audio());
    assert_eq!(pokey.read(0x0A), loaded.read(0x0A));
}

/// What `setup` plays in a second, as the number of times the level rises.
fn rises(setup: &[(u16, u8)]) -> usize {
    let mut p = Pokey::new();
    p.set_output(1_790_000, 1, Load::Linear(1));
    for &(r, v) in setup {
        p.write(r, v);
    }
    let (mut last, mut n) = (0, 0);
    for _ in 0..1000 {
        p.clear_audio();
        p.tick(1790);
        for &s in p.audio() {
            n += usize::from(s > last);
            last = s;
        }
    }
    n
}

#[test]
fn tones_have_the_hardware_manuals_frequencies() {
    let near = |n: usize, want: f64| (n as f64 - want).abs() <= want * 0.001 + 2.0;
    let clock = 1_790_000.0;
    // Fin / (2 * (AUDF + M)).
    assert!(near(rises(&[(0, 99), (1, 0xA8)]), clock / 28.0 / 200.0));
    assert!(near(rises(&[(8, 1), (0, 19), (1, 0xA8)]), clock / 114.0 / 40.0));
    assert!(near(rises(&[(8, 0x40), (0, 100), (1, 0xA8)]), clock / 208.0));
    assert!(near(rises(&[(8, 0x50), (0, 0x20), (2, 3), (3, 0xA8)]), clock / 2.0 / 807.0));
    assert!(near(rises(&[(8, 0x10), (0, 0x20), (2, 1), (3, 0xA8)]), clock / 28.0 / 2.0 / 289.0));
}

#[test]
fn each_distortion_is_the_noise_the_manual_gives_it() {
    let n = |audc: u8| rises(&[(0, 28), (1, audc)]);
    // Bit 5 is a pure tone, with the 5-bit counter holding it back unless bit 7 is set.
    assert_eq!(n(0xA8), n(0xE8));
    assert!(n(0x28) < n(0xA8) && n(0x28) == n(0x68));
    // The 4-bit counter's noise repeats, the 17-bit one's does not: neither is the tone.
    assert!(n(0xC8) != n(0xA8) && n(0x88) != n(0xC8) && n(0x88) != n(0xA8));
}

#[test]
fn ticking_by_cycles_or_by_frames_gives_the_same() {
    let setup = [(0, 5), (1, 0x84), (2, 9), (3, 0x46), (4, 200), (5, 0xA3), (6, 31), (7, 0x2F)];
    for audctl in [0x00, 0x7E, 0x81, 0x28, 0xFF] {
        let mut all: Vec<(Pokey, u32)> =
            [1, 7, 331, 25_000].iter().map(|&n| (Pokey::new(), n)).collect();
        for (p, step) in &mut all {
            p.write(8, audctl);
            p.write(0x0E, 0x03);
            for (r, v) in setup {
                p.write(r, v);
            }
            p.write(0x0B, 0);
            let mut left = 50_000;
            while left != 0 {
                let n = left.min(*step);
                p.tick(n);
                left -= n;
            }
        }
        let first = &all[0].0;
        for (p, step) in &all[1..] {
            assert_eq!(first.audio(), p.audio(), "{audctl:02X} by {step}");
            let regs = |p: &Pokey| (0..16).map(|r| p.read(r)).collect::<Vec<_>>();
            assert_eq!(regs(first), regs(p), "{audctl:02X} by {step}");
        }
    }
}

#[test]
fn random_is_the_17_bit_counter_from_the_end_of_init_mode() {
    let mut p = Pokey::new();
    p.write(0x0F, 0);
    p.tick(1000);
    assert_eq!(p.read(0x0A), 0xFF);
    p.write(0x0F, 3);
    let mut s = 0x1FFFFu32;
    for at in 0..5000 {
        assert_eq!(u32::from(p.read(0x0A)), (s >> 9) & 0xFF, "{at}");
        p.tick(1);
        s = (s >> 1) | (((s ^ (s >> 5)) & 1) << 16);
    }
}

#[test]
fn the_saved_layout_is_version_2() {
    let mut io = StateIo::probe();
    forge_state::Stateful::state(&mut Pokey::new(), &mut io);
    assert!(io.shape().starts_with("POKYv2{"), "{}", io.shape());
}

/// The level of channels held at `volumes`.
fn held(load: Load, volumes: [u8; 4]) -> i32 {
    let mut p = Pokey::new();
    p.set_output(1_512_000, 8, load);
    for (i, v) in volumes.iter().enumerate() {
        p.write(i as u16 * 2 + 1, 0x10 | v);
    }
    p.tick(8 * 1000);
    i32::from(p.audio()[999])
}

#[test]
fn levels_follow_the_board_circuit() {
    // MAME's levels on Tempest (10 kOhm, full scale 16,384), from silence down.
    let up = Load::PullUp { ohms: 10_000, picofarads: 15_000, full: 16_384 };
    for (volumes, want) in [
        ([1, 0, 0, 0], 1562),
        ([2, 0, 0, 0], 4327),
        ([4, 0, 0, 0], 8816),
        ([8, 0, 0, 0], 11_925),
        ([15, 0, 0, 0], 13_182),
        ([15, 15, 15, 15], 15_231),
    ] {
        let got = held(up, volumes);
        assert!((got - want).abs() <= 8, "{volumes:?}: {got}, not {want}");
    }
    // On Major Havoc (1 kOhm feedback, full scale 8,192) the channels add up.
    let sum = Load::OpAmp { ohms: 1000, picofarads: 1000, full: 8192 };
    for (volumes, want) in [([1, 0, 0, 0], 90), ([8, 0, 0, 0], 2408), ([15, 15, 15, 15], 15_292)] {
        let got = held(sum, volumes);
        assert!((got - want).abs() <= 8, "{volumes:?}: {got}, not {want}");
    }
}

#[test]
fn a_capacitor_charges_slower_than_it_discharges() {
    let mut p = Pokey::new();
    let load = Load::PullUp { ohms: 10_000, picofarads: 15_000, full: 16_384 };
    p.set_output(1_512_000, 1, load);
    p.write(1, 0x18);
    p.tick(1512);
    let fall = p.audio().iter().filter(|&&s| s < 7_513).count();
    p.write(1, 0x10);
    p.clear_audio();
    p.tick(1512);
    let rise = p.audio().iter().filter(|&&s| s > 4_412).count();
    // 150 us through the resistor, and less than 40 with the transistor beside it.
    assert!((216..=228).contains(&rise), "{rise}");
    assert!((50..=60).contains(&fall), "{fall}");
}

#[test]
fn switches_on_the_pot_pins_read_0_in_init_mode_until_potgo() {
    let mut p = Pokey::new();
    p.write(15, 0);
    assert_eq!(p.read_pins(0xFD), 0);
    p.write(11, 0);
    assert_eq!(p.read_pins(0xFD), 0xFD);
    p.write(15, 0);
    p.write(15, 7);
    assert_eq!(p.read_pins(0xFD), 0xFD);
}

#[test]
fn a_pot_shows_the_scans_count_until_it_is_charged() {
    let mut p = Pokey::new();
    p.write(0x0F, 0x03);
    p.set_pot(0, 50);
    p.set_pot(1, 228);
    p.write(0x0B, 0);
    p.tick(114 * 20);
    assert_eq!((p.read(0), p.read(1)), (p.read(1), p.read(1)));
    assert!((19..=20).contains(&p.read(0)), "{}", p.read(0));
    p.tick(114 * 80);
    assert_eq!(p.read(0), 50);
    assert!((99..=100).contains(&p.read(1)));
    p.tick(114 * 200);
    assert_eq!((p.read(1), p.read(8)), (228, 0));
}

#[test]
fn a_tone_keeps_its_time_while_it_is_not_heard() {
    let mut chips = [Pokey::new(), Pokey::new()];
    for p in &mut chips {
        p.write(0x0F, 0x03);
        p.write(0x00, 12);
        p.write(0x01, 0xA8);
    }
    for silent in [1_000, 1_375, 5_004, 23_571] {
        chips[0].write(0x01, 0xA0);
        for p in &mut chips {
            p.tick(silent);
        }
        chips[0].write(0x01, 0xA8);
        for p in &mut chips {
            p.clear_audio();
            p.tick(AUDIO_DIVIDER * 100);
        }
        // The first sample holds the moment of the change.
        assert_eq!(chips[0].audio()[2..], chips[1].audio()[2..], "{silent}");
    }
}

#[test]
fn init_mode_holds_a_pot_scan_until_it_ends() {
    let mut pokey = Pokey::new();
    pokey.set_pot(0, 128);
    pokey.write(0x0F, 0x03);
    pokey.write(0x0B, 0); // POTGO
    pokey.tick(114 * 20);
    pokey.write(0x0F, 0x00);
    pokey.tick(114 * 400);
    assert_ne!(pokey.read(0x00), 128, "held");
    pokey.write(0x0F, 0x03);
    pokey.tick(114 * 120);
    assert_eq!(pokey.read(0x00), 128);
}
