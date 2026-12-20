use forge_state::{StateIo, Stateful};

use crate::tables::{ENERGY, K, K_BITS, PITCH_5110A, PITCH_5220};
use crate::*;

/// Speech data, the first bit of the stream lowest in the first byte.
#[derive(Default)]
struct Bits {
    data: Vec<u8>,
    len: usize,
}

impl Bits {
    fn put(&mut self, value: u32, bits: u8) {
        for i in (0..bits).rev() {
            if self.len.is_multiple_of(8) {
                self.data.push(0);
            }
            let last = self.data.len() - 1;
            self.data[last] |= ((value >> i & 1) as u8) << (self.len % 8);
            self.len += 1;
        }
    }

    /// A voiced frame with a vowel's coefficients.
    fn voiced(&mut self, energy: u32, pitch: u32, pitch_bits: u8) {
        self.put(energy, 4);
        self.put(0, 1);
        self.put(pitch, pitch_bits);
        for (v, w) in [18, 14, 7, 8, 7, 6, 7, 3, 4, 3].into_iter().zip(K_BITS) {
            self.put(v, w);
        }
    }

    fn unvoiced(&mut self, energy: u32, pitch_bits: u8) {
        self.put(energy, 4);
        self.put(0, 1);
        self.put(0, pitch_bits);
        for (v, w) in [10, 14, 7, 8].into_iter().zip(K_BITS) {
            self.put(v, w);
        }
    }
}

struct Rom {
    data: Vec<u8>,
    at: usize,
}

impl Vsm for Rom {
    fn bit(&mut self) -> bool {
        let b = self.data.get(self.at / 8).is_some_and(|b| b >> (self.at % 8) & 1 != 0);
        self.at += 1;
        b
    }
}

/// Gives the chip a whole phrase as a processor does: a byte whenever READY is on.
fn speak_external(chip: &mut Tms5220, data: &[u8], clocks: u32) -> Vec<i16> {
    let mut out = Vec::new();
    let mut data = std::iter::once(&0x60).chain(data).copied();
    for _ in 0..clocks / 16 {
        if chip.ready()
            && let Some(d) = data.next()
        {
            chip.write(d);
        }
        chip.run(16, &mut NoVsm, |s| out.push(s));
    }
    out
}

fn phrase(frames: usize) -> Vec<u8> {
    let mut b = Bits::default();
    for _ in 0..frames {
        b.voiced(12, 33, 6);
    }
    b.put(15, 4);
    b.put(0, 32);
    b.data
}

fn peak(s: &[i16]) -> i32 {
    s.iter().map(|&v| i32::from(v).abs()).max().unwrap_or(0)
}

#[test]
fn the_tables_have_an_entry_for_every_index() {
    for (k, bits) in K.iter().zip(K_BITS) {
        assert_eq!(k.len(), 1 << bits);
        assert!(k.windows(2).all(|w| w[0] < w[1]));
        assert!(k.iter().all(|v| (-512..512).contains(v)));
    }
    assert!(PITCH_5220.windows(2).all(|w| w[0] < w[1]));
    assert!(PITCH_5110A.windows(2).all(|w| w[0] < w[1]));
    assert!(ENERGY[..15].windows(2).all(|w| w[0] < w[1]));
}

#[test]
fn the_5220_speaks_a_phrase_from_its_fifo_and_stops_at_the_stop_code() {
    let mut chip = Tms5220::new(Variant::Tms5220C);
    assert_eq!(chip.status(), 0x60);
    let out = speak_external(&mut chip, &phrase(20), 80 * 200 * 25);
    assert_eq!(out.len(), 200 * 25);
    let voice = &out[2000..4000];
    assert!(peak(voice) > 2000, "peak {}", peak(voice));
    // A voiced sound repeats with its pitch period, 52 samples here.
    assert_eq!(voice[500..552], voice[552..604]);
    assert!(out[out.len() - 100..].iter().all(|&v| v == 0));
    assert_eq!(chip.status() & 0x80, 0);
    assert!(chip.irq());
    chip.read();
    assert!(!chip.irq());
}

#[test]
fn the_5220_starts_once_nine_bytes_wait_and_holds_ready_while_the_fifo_is_full() {
    let mut chip = Tms5220::new(Variant::Tms5220);
    let mut give = |d: u8| {
        chip.write(d);
        assert!(!chip.ready());
        chip.run(16, &mut NoVsm, |_| {});
        (chip.status(), chip.ready())
    };
    give(0x60);
    for _ in 0..8 {
        assert_eq!(give(0xFF), (0x40, true));
    }
    assert_eq!(give(0xFF), (0x80, true));
    for _ in 0..7 {
        assert_eq!(give(0xFF), (0x80, true));
    }
    assert_eq!(give(0xFF), (0x80, false));
}

#[test]
fn the_5220_breaks_off_when_its_fifo_runs_dry() {
    let mut chip = Tms5220::new(Variant::Tms5220);
    let data = phrase(20);
    speak_external(&mut chip, &data[..20], 80 * 200 * 8);
    assert_eq!(chip.status(), 0x60);
    assert!(chip.irq());
    // The chip takes commands again.
    let out = speak_external(&mut chip, &data, 80 * 200 * 10);
    assert!(peak(&out) > 2000);
}

#[test]
fn the_5220c_speaks_faster_with_shorter_frames_and_the_5220_does_not() {
    let length = |variant, rate: u8| {
        let mut chip = Tms5220::new(variant);
        chip.write(rate);
        chip.run(16, &mut NoVsm, |_| {});
        let out = speak_external(&mut chip, &phrase(20), 80 * 200 * 30);
        let first = out.iter().position(|&v| v != 0).unwrap_or(0);
        out.iter().rposition(|&v| v != 0).unwrap_or(0) - first
    };
    let full = length(Variant::Tms5220C, 0);
    let half = length(Variant::Tms5220C, 2);
    assert!(full.abs_diff(2 * half) < 400, "{full} {half}");
    assert_eq!(length(Variant::Tms5220, 2), full);
}

#[test]
fn the_5220_speaks_from_a_speech_rom() {
    let mut chip = Tms5220::new(Variant::Tms5220);
    // The first pulse after power-on gives the ROM its address.
    let mut b = Bits::default();
    b.put(0, 1);
    for _ in 0..5 {
        b.unvoiced(13, 6);
    }
    b.put(15, 4);
    let bits = b.len;
    let mut rom = Rom { data: b.data, at: 0 };
    let mut out = Vec::new();
    chip.write(0x50);
    chip.run(80 * 200 * 10, &mut rom, |s| out.push(s));
    assert_eq!(rom.at, bits);
    assert!(peak(&out) > 2000);
    assert_eq!(chip.status(), 0x60);
}

fn pulse(chip: &mut Tms5110, ctl: u8, rom: &mut Rom) {
    chip.set_ctl(ctl);
    chip.set_pdc(true, rom);
    chip.set_pdc(false, rom);
}

#[test]
fn the_5110_speaks_from_its_rom_until_the_stop_code() {
    let mut b = Bits::default();
    for _ in 0..4 {
        b.voiced(12, 16, 5);
    }
    b.put(0, 4);
    b.unvoiced(12, 5);
    b.put(15, 4);
    let bits = b.len;
    let mut rom = Rom { data: b.data, at: 0 };
    let mut chip = Tms5110::new();
    pulse(&mut chip, 0x0, &mut rom);
    pulse(&mut chip, 0xA, &mut rom);
    assert!(chip.talking());
    let mut out = Vec::new();
    chip.run(80 * 200 * 10, &mut rom, |s| out.push(s));
    assert_eq!(rom.at, bits);
    assert!(peak(&out) > 2000);
    assert!(!chip.talking());
    pulse(&mut chip, 0xE, &mut rom);
    pulse(&mut chip, 0xF, &mut rom);
    assert_eq!(chip.ctl(), (Ctl::TalkStatus, 0));
}

#[test]
fn the_5110_gives_its_rom_an_address_and_reads_bits_after_one_more_pulse() {
    let mut rom = Rom { data: vec![0b0001_1010], at: 0 };
    let mut chip = Tms5110::new();
    pulse(&mut chip, 0x2, &mut rom);
    pulse(&mut chip, 0x0, &mut rom);
    for _ in 0..4 {
        pulse(&mut chip, 0x8, &mut rom);
    }
    assert_eq!(rom.at, 5);
    pulse(&mut chip, 0x4, &mut rom);
    pulse(&mut chip, 0xF, &mut rom);
    assert_eq!(chip.ctl(), (Ctl::Data, 0b1011));
}

#[test]
fn a_voiced_phrase_does_not_start_with_noise() {
    let mut chip = Tms5220::new(Variant::Tms5220);
    let sound = speak_external(&mut chip, &phrase(20)[..16], 80 * 420);
    let first = sound.iter().position(|&v| v != 0).expect("speech");
    // The chirp starts with a step of nothing and grows; noise starts at full strength.
    let loudest = peak(&sound);
    assert!(i32::from(sound[first]).abs() * 8 < loudest, "{} of {loudest}", sound[first]);
}

#[test]
fn a_loaded_state_speaks_on_as_the_saved_one_does() {
    let mut chip = Tms5220::new(Variant::Tms5220C);
    let data = phrase(20);
    speak_external(&mut chip, &data[..40], 80 * 450);
    let mut save = StateIo::save();
    chip.state(&mut save);
    let mut other = Tms5220::new(Variant::Tms5220);
    let mut load = StateIo::load(save.into_bytes());
    other.state(&mut load);
    assert!(load.failed().is_none());
    let (mut a, mut b) = (Vec::new(), Vec::new());
    chip.run(80 * 400, &mut NoVsm, |s| a.push(s));
    other.run(80 * 400, &mut NoVsm, |s| b.push(s));
    assert!(peak(&a) > 0);
    assert_eq!(a, b);
}

#[test]
fn the_state_layouts_are_the_recorded_ones() {
    let mut io = StateIo::probe();
    Tms5220::new(Variant::Tms5220).state(&mut io);
    assert_eq!(io.shape_hash(), 12705622446736119568, "{}", io.shape());
    let mut io = StateIo::probe();
    Tms5110::new().state(&mut io);
    assert_eq!(io.shape_hash(), 8227239355447684808, "{}", io.shape());
}
