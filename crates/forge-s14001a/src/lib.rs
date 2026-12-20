//! TSI S14001A speech synthesizer: Forrest Mozer's compressed waveforms, played from a ROM.
//!
//! Used by Stern's *Berzerk* and *Frenzy*, by talking pinballs, and by TSI's talking calculator.
//!
//! The chip addresses 4 KiB. Six pins choose a word and a pulse on START plays it:
//!
//! - two bytes at twice the word's number hold the 12-bit address of its syllables, high bits
//!   first;
//! - a syllable is two bytes. The first is its waveform's address, divided by 16. The second is
//!   the settings: bit 7 marks the word's last syllable, bit 6 voiced sound, bit 5 silence, and
//!   bits 0 to 4 are a counter that runs up until it overflows;
//! - a waveform is 2-bit changes of the level, high bits first. How far a code moves the level
//!   depends on the code before it.
//!
//! A period is 128 samples. Unvoiced sound plays 32 bytes a period, all of it. Voiced sound stores
//! a quarter: 32 samples forward, the same backward, then half a period of silence. The voiced
//! counter's low two bits count how often a period is repeated, and its upper three bits how many
//! there are.
//!
//! # What it rests on
//!
//! The pins and the kinds of compression are in TSI's data sheet and in Mozer's patents (US
//! 4,214,125 and 4,314,105). The bit layout, the table of steps and the times were measured: ROMs
//! filled with random data, with every value of the settings, were played through MAME's S14001A
//! as a closed box, and all samples of this crate are the same. Nothing was taken from
//! MAME's source.
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Clocks in one sample.
pub const CLOCKS_PER_SAMPLE: u32 = 2;
/// Bytes of speech ROM that the chip addresses.
pub const ROM_SIZE: usize = 0x1000;

const PERIOD: u8 = 128;
/// Samples from START to the first of the word, between syllables, and from the last to not busy.
const LEAD: u8 = 6;
const BETWEEN: u8 = 2;
const TAIL: u8 = 16;

/// How far a code moves the level, by the code before it.
const STEPS: [[i8; 4]; 4] = [[-3, -1, 0, 1], [-3, -1, 0, 1], [-1, 0, 1, 3], [-1, 0, 1, 3]];
/// The code that a period's first one follows.
const FIRST_AFTER: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Phase {
    #[default]
    Idle,
    /// Samples to wait; then the syllable at the address starts.
    Fetch(u8),
    /// Samples played of this period.
    Play(u8),
    /// Samples to wait; then the chip is free.
    Tail(u8),
}

/// The chip.
#[derive(Debug, Clone, Default)]
pub struct S14001a {
    word: u8,
    phase: Phase,
    syllable: u16,
    wave: u16,
    settings: u8,
    count: u8,
    level: i8,
}

impl S14001a {
    /// A chip at rest.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// START: plays word `word` (0 to 63), also while another one sounds.
    pub fn start(&mut self, word: u8) {
        self.word = word & 0x3F;
        self.phase = Phase::Fetch(LEAD);
        self.syllable = u16::MAX;
        self.level = 0;
    }

    /// The BUSY pin.
    #[must_use]
    pub fn busy(&self) -> bool {
        self.phase != Phase::Idle
    }

    /// The next sample, of [`CLOCKS_PER_SAMPLE`] clocks: -7 to 8 steps of the 4-bit converter from
    /// its middle.
    pub fn sample(&mut self, rom: &[u8]) -> i8 {
        match self.phase {
            Phase::Idle => 0,
            Phase::Tail(n) => {
                self.phase = if n > 1 { Phase::Tail(n - 1) } else { Phase::Idle };
                0
            }
            Phase::Fetch(n) if n > 1 => {
                self.phase = Phase::Fetch(n - 1);
                0
            }
            Phase::Fetch(_) => {
                self.fetch(rom);
                self.phase = Phase::Play(0);
                0
            }
            Phase::Play(at) => {
                self.play(rom, at);
                let s = self.level;
                self.phase = if at + 1 < PERIOD { Phase::Play(at + 1) } else { self.next_period() };
                s
            }
        }
    }

    fn voiced(&self) -> bool {
        self.settings & 0x40 != 0
    }

    fn fetch(&mut self, rom: &[u8]) {
        let byte = |a: u16| rom.get(usize::from(a) % ROM_SIZE).copied().unwrap_or(0);
        if self.syllable == u16::MAX {
            let at = u16::from(self.word) * 2;
            self.syllable = u16::from(byte(at)) << 4 | u16::from(byte(at + 1)) >> 4;
        }
        self.wave = u16::from(byte(self.syllable)) << 4;
        self.settings = byte(self.syllable + 1);
        self.count = self.settings & 0x1F;
        self.syllable = (self.syllable + 2) & 0xFFF;
    }

    fn next_period(&mut self) -> Phase {
        self.level = 0;
        self.count += 1;
        if !self.voiced() {
            self.wave += 32;
        } else if self.count & 3 == 0 {
            // The next quarter, with the repeats that the settings ask for.
            self.wave += 8;
            if self.count < 32 {
                self.count |= self.settings & 3;
            }
        }
        match (self.count < 32, self.settings & 0x80 != 0) {
            (true, _) => Phase::Play(0),
            (_, false) => Phase::Fetch(BETWEEN),
            (_, true) => Phase::Tail(TAIL),
        }
    }

    /// Moves the level to sample `at` of the period.
    fn play(&mut self, rom: &[u8], at: u8) {
        let step = |n: u8| {
            let code = |n: u8| {
                let a = usize::from(self.wave + u16::from(n / 4)) % ROM_SIZE;
                rom.get(a).copied().unwrap_or(0) >> (6 - n % 4 * 2) & 3
            };
            let before = if n == 0 { FIRST_AFTER } else { code(n - 1) };
            STEPS[usize::from(before)][usize::from(code(n))]
        };
        let change = match (self.settings & 0x20 != 0, self.voiced(), at) {
            (true, ..) | (_, true, 32) => 0,
            (_, true, 33..64) => -step(64 - at),
            (_, true, 64..) => {
                self.level = 0;
                0
            }
            _ => step(at),
        };
        self.level = (self.level + change).clamp(-7, 8);
    }
}

impl Stateful for Phase {
    fn state(&mut self, io: &mut StateIo) {
        let (mut kind, mut n) = match *self {
            Phase::Idle => (0, 0),
            Phase::Fetch(n) => (1, n),
            Phase::Play(n) => (2, n),
            Phase::Tail(n) => (3, n),
        };
        io.io(&mut kind);
        io.io(&mut n);
        if io.loading() {
            *self = match kind {
                1 => Phase::Fetch(n),
                2 => Phase::Play(n.min(PERIOD - 1)),
                3 => Phase::Tail(n),
                _ => Phase::Idle,
            };
        }
    }
}

impl Stateful for S14001a {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"S14A", 1, |io, _| {
            io.io(&mut self.word);
            self.phase.state(io);
            io.io(&mut self.syllable);
            io.io(&mut self.wave);
            io.io(&mut self.settings);
            io.io(&mut self.count);
            io.io(&mut self.level);
        });
        if io.loading() {
            self.wave &= 0xFFF;
            self.count &= 0x1F;
            self.level = self.level.clamp(-7, 8);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Word 0 with the syllables `s`; waveforms from 0x100 are codes 2, 3, 2, 3, then zeros.
    fn rom(s: &[[u8; 2]]) -> Vec<u8> {
        let mut r = vec![0xAA; ROM_SIZE];
        r[..2].copy_from_slice(&[0x08, 0x00]);
        r[0x80..0x80 + s.len() * 2].copy_from_slice(&s.concat());
        r[0x100] = 0b10_11_10_11;
        r
    }

    fn play(rom: &[u8]) -> Vec<i8> {
        let mut c = S14001a::new();
        c.start(0);
        let mut v = Vec::new();
        while c.busy() {
            v.push(c.sample(rom));
        }
        v
    }

    #[test]
    fn a_voiced_period_goes_forward_and_back_and_rests_for_half_its_time() {
        let v = play(&rom(&[[0x10, 0xDF]]));
        let p = &v[usize::from(LEAD)..][..128];
        assert_eq!(p[..6], [1, 4, 5, 8, 8, 8]);
        assert_eq!(p[31], p[32]);
        // Backward, the clamped top has cost the way up: the bottom is the limit.
        assert_eq!(p[60..64], [-7, -7, -7, -7]);
        assert!(p[64..].iter().all(|&s| s == 0));
    }

    #[test]
    fn the_counter_says_how_long_a_syllable_is() {
        let periods =
            |settings: u8| (play(&rom(&[[0x10, settings]])).len() - usize::from(LEAD + TAIL)) / 128;
        for n in 0..32 {
            assert_eq!(periods(0x80 | n), usize::from(32 - n));
            assert_eq!(periods(0xA0 | n), usize::from(32 - n));
            assert_eq!(periods(0xC0 | n), usize::from((4 - n % 4) * (8 - n / 4)));
        }
    }

    #[test]
    fn syllables_follow_until_the_marked_one_with_two_samples_between() {
        let v = play(&rom(&[[0x10, 0x1F], [0x10, 0x3F], [0x10, 0x9F]]));
        assert_eq!(v.len(), usize::from(LEAD + 2 * BETWEEN + TAIL) + 3 * 128);
        let second = usize::from(LEAD + BETWEEN) + 128;
        assert!(v[second..second + 128].iter().all(|&s| s == 0));
        assert_eq!(v[second + 130], 1);
    }

    #[test]
    fn a_start_cuts_off_the_word_that_sounds() {
        let r = rom(&[[0x10, 0x80]]);
        let mut c = S14001a::new();
        c.start(0);
        for _ in 0..300 {
            c.sample(&r);
        }
        c.start(0);
        let again: Vec<_> = (0..8).map(|_| c.sample(&r)).collect();
        assert_eq!(again, [0, 0, 0, 0, 0, 0, 1, 4]);
    }

    #[test]
    fn a_saved_chip_goes_on_the_same() {
        let r = rom(&[[0x10, 0x52], [0x20, 0x9C]]);
        let mut a = S14001a::new();
        a.start(0);
        for _ in 0..777 {
            a.sample(&r);
        }
        let mut io = StateIo::save();
        a.state(&mut io);
        let mut b = S14001a::new();
        let mut io = StateIo::load(io.into_bytes());
        b.state(&mut io);
        assert_eq!(io.failed(), None);
        while a.busy() {
            assert_eq!(a.sample(&r), b.sample(&r));
        }
        assert!(!b.busy());
    }
}
