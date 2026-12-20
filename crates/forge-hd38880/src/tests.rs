use super::*;

/// Writes frames as the ROMs hold them.
#[derive(Default)]
struct Phrase(Vec<u8>, u32);

impl Phrase {
    fn bits(&mut self, v: u8, n: u32) {
        for i in 0..n {
            if self.1.is_multiple_of(8) {
                self.0.push(0);
            }
            *self.0.last_mut().unwrap() |= (v >> i & 1) << (self.1 % 8);
            self.1 += 1;
        }
    }

    fn frame(&mut self, amplitude: u8, pitch: u8, k1: u8, k2: u8) {
        self.bits(amplitude, 6);
        self.bits(0, 1);
        self.bits(pitch, 6);
        self.bits(k1, 7);
        self.bits(k2, 5);
        (0..8).for_each(|_| self.bits(4, 3));
    }
}

fn send(chip: &mut Hd38880, nibbles: &[u8]) {
    for &n in nibbles {
        chip.write(n, true, true);
        chip.write(n, false, true);
    }
}

const START: [u8; 7] = [2, 0, 0, 0, 0, 0, 12];

fn say(rom: &[u8]) -> Vec<i16> {
    let mut chip = Hd38880::new();
    send(&mut chip, &START);
    let mut out = Vec::new();
    while chip.sounds() {
        out.push(chip.sample(rom));
    }
    out
}

fn run(chip: &mut Hd38880, rom: &[u8], samples: usize) {
    for _ in 0..samples {
        chip.sample(rom);
    }
}

fn rms(s: &[i16]) -> f64 {
    (s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / s.len() as f64).sqrt()
}

#[test]
fn a_phrase_lasts_twenty_milliseconds_a_frame_and_ends_at_its_stop_code() {
    let mut p = Phrase::default();
    (0..5).for_each(|_| p.frame(40, 46, 64, 16));
    p.bits(0, 6);
    p.bits(0, 6);
    p.frame(40, 46, 64, 16);
    p.bits(63, 6);
    let out = say(&p.0);
    // The stop code is found where the next frame would start.
    assert_eq!(out.len(), 8 * 160 + 1 + usize::from(TAIL));
    assert!(out[6 * 160 + 80..7 * 160].iter().all(|s| s.abs() < 40), "two silent frames");
    assert!(rms(&out[7 * 160..8 * 160]) > 500.0);
}

#[test]
fn the_amplitude_is_the_level_whatever_the_filter_does() {
    let level = |k1, k2| {
        let mut p = Phrase::default();
        (0..20).for_each(|_| p.frame(30, 0, k1, k2));
        p.bits(63, 6);
        let mut chip = Hd38880::new();
        send(&mut chip, &START);
        // What the lattice gives, before the last filter.
        let x: Vec<i16> = (0..20 * 160)
            .map(|_| {
                chip.sample(&p.0);
                (chip.x[0] / 256) as i16
            })
            .collect();
        rms(&x[800..])
    };
    let wanted = 30.0 * LEVEL as f64 / 256.0;
    for (k1, k2) in [(32, 16), (64, 10), (90, 22), (0, 24), (110, 18)] {
        let got = level(k1, k2);
        assert!((got / wanted - 1.0).abs() < 0.25, "{k1} {k2}: {got} for {wanted}");
    }
}

#[test]
fn a_voice_repeats_in_its_pitch_period_and_noise_does_not() {
    let likeness = |pitch: u8, by: usize| {
        let mut p = Phrase::default();
        (0..20).for_each(|_| p.frame(40, pitch, 64, 16));
        p.bits(63, 6);
        let s = say(&p.0);
        let (a, b) = (&s[800..2_400], &s[800 + by..2_400 + by]);
        let dot = |x: &[i16], y: &[i16]| {
            x.iter().zip(y).map(|(&x, &y)| f64::from(x) * f64::from(y)).sum::<f64>()
        };
        dot(a, b) / dot(a, a)
    };
    assert!(likeness(46, 66) > 0.95);
    assert!(likeness(46, 50) < 0.7);
    assert!(likeness(0, 66) < 0.5);
}

#[test]
fn a_start_is_not_taken_while_it_talks_but_a_stop_is() {
    let mut p = Phrase::default();
    (0..10).for_each(|_| p.frame(40, 46, 64, 16));
    p.bits(63, 6);
    let mut chip = Hd38880::new();
    send(&mut chip, &START);
    run(&mut chip, &p.0, 1_000);
    let at = chip.at;
    send(&mut chip, &START);
    assert_eq!(chip.at, at);
    send(&mut chip, &[10]);
    assert!(!chip.talking());
    send(&mut chip, &START);
    assert!(chip.talking() && chip.at == 0);
}

#[test]
fn the_values_of_other_commands_are_no_commands() {
    let mut chip = Hd38880::new();
    // INT1 and INT2 with values that would be commands, the speed, and an address.
    send(&mut chip, &[4, 12, 6, 10, 8, 9, 2, 5, 2, 3, 4, 0]);
    assert!(!chip.talking());
    assert_eq!((chip.address(), chip.speed), (0x4325, 10));
    // Both strobes have to be high, and one pulse is one value.
    chip.write(12, true, false);
    chip.write(12, false, true);
    assert!(!chip.talking());
    chip.write(12, true, true);
    chip.write(12, true, true);
    assert!(chip.talking());
}

#[test]
fn it_goes_on_the_same_from_a_savestate() {
    let mut p = Phrase::default();
    for i in 0..20 {
        p.frame(30 + i, if i < 5 { 0 } else { 40 + i }, 40 + i, 10 + i / 2);
    }
    p.bits(63, 6);
    let mut a = Hd38880::new();
    send(&mut a, &START);
    run(&mut a, &p.0, 1_234);
    let mut io = StateIo::save();
    a.state(&mut io);
    let mut b = Hd38880::new();
    b.state(&mut StateIo::load(io.into_bytes()));
    while a.sounds() {
        assert_eq!(a.sample(&p.0), b.sample(&p.0));
    }
    assert!(!b.sounds());
}

#[test]
fn the_savestate_layout_is_pinned() {
    let mut io = StateIo::probe();
    Hd38880::new().state(&mut io);
    assert_eq!(io.shape_hash(), 0x4BE3_C4A4_D0A9_1BD7, "the layout changed");
}

#[test]
fn what_no_rom_holds_ends_a_phrase() {
    let out = say(&[]);
    assert!(out.iter().all(|&s| s == 0));
}
