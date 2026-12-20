use super::*;

/// What the chip says for `phones` (inflection in bits 6 and 7), each written as A/R rises.
fn say(phones: &[u8]) -> Vec<i16> {
    let mut chip = Sc01::new();
    let mut out = Vec::new();
    for &p in phones {
        assert!(chip.request());
        chip.set_inflection(p >> 6);
        chip.write(p);
        while !chip.request() {
            out.push(chip.sample());
        }
    }
    out
}

fn rms(s: &[i16]) -> f64 {
    (s.iter().map(|&v| f64::from(v).powi(2)).sum::<f64>() / s.len().max(1) as f64).sqrt()
}

/// The power at `hz` in samples at the nominal rate.
fn power(s: &[i16], hz: f64) -> f64 {
    let (mut re, mut im) = (0.0, 0.0);
    for (i, &v) in s.iter().enumerate() {
        let (w, a) = (
            0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / s.len() as f64).cos(),
            std::f64::consts::TAU * hz * i as f64 / 40_000.0,
        );
        re += f64::from(v) * w * a.cos();
        im += f64::from(v) * w * a.sin();
    }
    10.0 * ((re * re + im * im) / (s.len() as f64).powi(2)).max(1e-9).log10()
}

#[test]
fn it_is_silent_and_asks_for_a_phoneme_at_power_on() {
    let mut chip = Sc01::new();
    assert!(chip.request() && chip.samples_to_request().is_none());
    assert!((0..2_000).all(|_| chip.sample() == 0));
}

#[test]
fn phonemes_last_as_long_as_the_data_sheet_says() {
    // Its table, in ms at 720 kHz, rounded.
    for (phone, ms) in [(0x03, 47), (0x00, 59), (0x24, 250), (0x2C, 185), (0x1F, 90), (0x25, 103)] {
        let got = say(&[phone]).len() as f64 / 40.0;
        assert!((got - f64::from(ms)).abs() < 0.06 * f64::from(ms), "{phone:02X}: {got} ms");
    }
}

#[test]
fn the_time_to_the_next_request_is_exact() {
    let mut chip = Sc01::new();
    chip.write(0x24);
    let n = chip.samples_to_request().unwrap();
    for _ in 1..n {
        chip.sample();
        assert!(!chip.request());
    }
    chip.sample();
    assert!(chip.request());
}

#[test]
fn vowels_have_their_formants() {
    // E (2C): low F1, high F2. AH (24): high F1, and F2 near it.
    let e = say(&[0x2C, 0x2C]);
    let ah = say(&[0x24, 0x24]);
    let (e, ah) = (&e[8_000..], &ah[10_000..]);
    let near = |s: &[i16], hz: f64| {
        (-6..=6).map(|d| power(s, hz + 10.0 * f64::from(d))).fold(-99.0, f64::max)
    };
    assert!(near(e, 310.0) > near(e, 700.0) + 15.0);
    assert!(near(e, 2_350.0) > near(e, 1_500.0) + 6.0);
    assert!(near(ah, 730.0) > near(ah, 310.0) + 8.0);
    assert!(near(ah, 1_270.0) > near(ah, 2_000.0) + 20.0);
}

#[test]
fn a_higher_inflection_is_a_higher_pitch() {
    let period = |inflection: u8| {
        let s = say(&[0x24 | inflection << 6, 0x24 | inflection << 6]);
        let s = &s[12_000..];
        (200..560)
            .max_by_key(|&lag| {
                s.iter()
                    .zip(&s[lag..])
                    .take(3_000)
                    .map(|(&a, &b)| i64::from(a) * i64::from(b))
                    .sum::<i64>()
            })
            .unwrap()
    };
    assert_eq!([0, 1, 2, 3].map(period), [512, 448, 384, 320]);
}

#[test]
fn a_stop_is_silent_until_the_next_phoneme_opens_it() {
    let s = say(&[0x24, 0x1E, 0x24]); // AH D AH
    let d = say(&[0x24]).len();
    let n = say(&[0x1E]).len();
    assert!(rms(&s[d..d + 200]) > 200.0);
    assert_eq!(rms(&s[d + n - 300..d + n]) as u32, 0);
    assert!(rms(&s[d + n + 5_000..]) > 1_000.0);
}

#[test]
fn a_pause_ends_in_silence_and_s_hisses_high() {
    assert_eq!(rms(&say(&[0x24, 0x3E])[14_000..]) as u32, 0);
    let s = say(&[0x1F, 0x1F, 0x1F]);
    let band = |a: i32, b: i32| {
        (a..b).map(|k| power(&s[6_000..], f64::from(k) * 50.0)).sum::<f64>() / f64::from(b - a)
    };
    assert!(band(76, 84) > band(20, 40) + 10.0);
}

#[test]
fn a_saved_chip_speaks_on_as_it_was() {
    let mut chip = Sc01::new();
    chip.write(0x2B);
    for _ in 0..1_234 {
        chip.sample();
    }
    let mut io = StateIo::save();
    chip.state(&mut io);
    let mut other = Sc01::new();
    let mut io = StateIo::load(io.into_bytes());
    other.state(&mut io);
    assert_eq!(io.failed(), None);
    for _ in 0..6_000 {
        assert_eq!(chip.sample(), other.sample());
    }
}

#[test]
fn a_stop_cuts_the_voice_off_and_a_pause_lets_it_fade() {
    let loudest_after = |phone: u8, from: usize| {
        let mut c = Sc01::new();
        c.write(0x24);
        for _ in 0..8_000 {
            c.sample();
        }
        c.write(phone);
        let s: Vec<i16> = (0..1_200).map(|_| c.sample()).collect();
        s[from..].iter().map(|v| v.unsigned_abs()).max().unwrap()
    };
    assert!(loudest_after(0x3F, 0) > 2_000);
    assert_eq!(loudest_after(0x3F, 300), 0);
    assert!(loudest_after(0x3E, 300) > 1_000);
}
