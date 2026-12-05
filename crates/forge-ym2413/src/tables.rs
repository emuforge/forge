//! The chip's fixed tables and small rules. Each is made from the formula or the measurement that
//! its comment names; none is copied from anyone's table.

use std::f64::consts::PI;

/// The log-sine and exponent ROMs and the key scale levels, made once in [`crate::Opll::new`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tables {
    /// −log2 of a quarter sine in 256 steps, times 256.
    pub(crate) log_sin: [u16; 256],
    /// (2^(i/256) − 1) × 1024.
    pub(crate) exp: [u16; 256],
    /// The key scale attenuation at block 7 for the F-number's top four bits, in envelope steps at
    /// 6 dB an octave.
    pub(crate) ksl: [u8; 16],
}

impl Tables {
    /// The tables, from their formulas.
    ///
    /// **Log-sine and exponent.** Matthew Gambrell and Olli Niemitalo, "OPLx decapsulated", found
    /// these two 256-entry ROMs on the OPL2 and OPL3 dies with formulas that make them. andete
    /// (`20150409/tab.txt`) compared the YM2413's die with the OPL3's and found the same ROMs, and
    /// checked them against the YM2413's output: with these formulas, a sine at volumes 1 to 15
    /// matched every measured sample, and volume 0 within his measuring noise. The formulas, as he
    /// gives them: `round(−log2(sin((i + 0.5) × π / 512)) × 256)` and
    /// `round((2^(i / 256) − 1) × 1024)`. Every value is at least 0.0003 from a rounding edge, so
    /// the floating point of any machine gives the same table (a test checks a few values).
    ///
    /// **Key scale level.** The manual (III-1-3, table III-5) gives the attenuation for each
    /// F-number's top four bits and block at 3 dB an octave; andete (`20151216/ksl.txt`) measured
    /// it in envelope steps of 0.375 dB and found the same. At block 7 and 6 dB an octave the 16
    /// values follow `48 + 16 × log2(f)` steps (6 dB an octave is 16 steps; f = 1 is 18 dB),
    /// rounded up to an even number, and 0 for f = 0: a rule of ours that gives every value of the
    /// manual's table and of andete's measured row (a test compares them).
    pub(crate) fn new() -> Self {
        let mut log_sin = [0; 256];
        let mut exp = [0; 256];
        for i in 0..256 {
            let x = (f64::from(i as u16) + 0.5) * PI / 512.0;
            log_sin[i] = (-x.sin().log2() * 256.0).round() as u16;
            exp[i] = (((f64::from(i as u16) / 256.0).exp2() - 1.0) * 1024.0).round() as u16;
        }
        let mut ksl = [0; 16];
        for (f, value) in ksl.iter_mut().enumerate().skip(1) {
            let steps = 24.0 + 8.0 * f64::from(f as u8).log2();
            *value = 2 * steps.ceil() as u8;
        }
        Self { log_sin, exp, ksl }
    }

    /// One operator's output for a 10-bit phase and an attenuation in envelope steps (0 to 127):
    /// a 13-bit value in ones' complement, so that −0 is −1 (andete's notes, `20150409/tab.txt`,
    /// "table lookup algorithm", and `20160716/small-signals.txt`, "Updated model").
    ///
    /// The phase's bit 9 is the sign and bit 8 mirrors the quarter. The log-sine value and 16 for
    /// each envelope step (0.375 dB is 16 / 256 of 6 dB) are added; the sum's low 8 bits choose
    /// the exponent entry (in reverse, as the log-sine is minus a logarithm), its high bits shift
    /// it right. A half-sine wave (`half`) gives −0 in its second half: the magnitude goes and the
    /// sign stays (`20160716/small-signals.txt`, "Waveform details").
    pub(crate) fn operator(&self, phase: u32, half: bool, attenuation: u8) -> i32 {
        let negative = phase & 0x200 != 0;
        let mut index = (phase & 0xFF) as usize;
        if phase & 0x100 != 0 {
            index ^= 0xFF;
        }
        let log = if negative && half { 0xFFF } else { u32::from(self.log_sin[index]) };
        let total = log + 16 * u32::from(attenuation);
        let mantissa = (i32::from(self.exp[(total & 0xFF) as usize ^ 0xFF]) << 1) | 0x800;
        let magnitude = mantissa >> (total >> 8);
        if negative { !magnitude } else { magnitude }
    }

    /// The key scale attenuation in envelope steps for `ksl` (0 to 3: 0, 1.5, 3 and 6 dB an
    /// octave, the manual's table III-4; andete notes that the other OPL chips swap 1 and 2), a
    /// block and a 9-bit F-number. Each block lower takes 16 steps (6 dB) off, nothing goes below
    /// 0, and 3 dB and 1.5 dB an octave are a half and a quarter (the manual's notes to table
    /// III-5; andete, `20151216/ksl.txt`, measured all three and found these values).
    pub(crate) fn key_scale(&self, ksl: u8, block: u8, fnum: u32) -> u8 {
        if ksl == 0 {
            return 0;
        }
        let top = i32::from(self.ksl[(fnum >> 5) as usize]);
        let level = top - 16 * (7 - i32::from(block));
        if level <= 0 { 0 } else { (level >> (3 - ksl)) as u8 }
    }
}

/// The multiplier for each value of MULTI, doubled so that ½ is whole: the manual's table III-1
/// (½, 1, 2, … 10, 10, 12, 12, 15, 15), each times two, which andete (`20150316.txt`) confirmed by
/// the phase steps he measured.
const MULTIPLY: [u32; 16] = [1, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 20, 24, 24, 30, 30];

/// The vibrato's change to `2 × fnum` at column `column` (0 to 7) of the global counter's bits 12
/// to 10: a triangle whose peak is the F-number's top three bits, half of it either side, then the
/// same negative. andete (`20151201.txt`) describes it so ("the 3rd column is simply the upper 3
/// bits of fnum, the other columns are down-shifted and/or negated versions of it"), measured the
/// row of the highest F-numbers (0, +3, +7, +3, 0, −3, −7, −3), the 1,024 samples of each column
/// and the 8,192 of a period (6.07 Hz; the manual says 6.4 Hz).
pub(crate) fn vibrato(fnum: u32, column: u32) -> i32 {
    let peak = (fnum >> 6) as i32;
    match column & 7 {
        1 | 3 => peak >> 1,
        2 => peak,
        5 | 7 => -(peak >> 1),
        6 => -peak,
        _ => 0,
    }
}

/// How far the phase counter moves in one sample, kept to 19 bits by the caller:
/// `((2 × fnum + vibrato) × multiplier << block) >> 2`. andete (`20150316.txt`) measured the steps without vibrato,
/// `((fnum × multiplier) << block) >> 1` with the doubled multiplier, for many settings and up to
/// the highest (where the 20th bit is lost in the 19-bit counter); `20151201.txt` gives the form
/// with vibrato, which is the same when the vibrato is 0.
pub(crate) fn phase_step(fnum: u32, block: u8, multi: u8, vibrato: i32) -> u32 {
    let base = (2 * fnum as i32 + vibrato) as u32;
    ((base * MULTIPLY[usize::from(multi)]) << block) >> 2
}

/// The tremolo's attenuation, 0 to 13 envelope steps, at place `place` (0 to 209) of its cycle.
/// andete (`20151128/am.txt`) measured a triangle of 14 levels: 0 for 15 places, each of 1 to 12
/// for 8 places on the way up and 8 on the way down, and 13 for 3, at 64 samples a place (13,440
/// samples, 3.7 Hz, as the manual says). His description: a count up from 0 to 26 and back in
/// steps of four places (0 for seven, 26 for three), halved.
pub(crate) fn tremolo(place: u8) -> u8 {
    let raw = match place {
        0..=6 => 0,
        7..=106 => (place - 7) / 4 + 1,
        107..=109 => 26,
        _ => (209 - place) / 4 + 1,
    };
    raw >> 1
}

/// Places of [`tremolo`]'s cycle.
pub(crate) const TREMOLO_PLACES: u8 = 210;

/// For each rate's low two bits, which of eight turns of the global counter move the envelope:
/// bit `n` for turn `n`. andete (`20160210/adsr-transitions.txt`, "Conclusion") found the four
/// sequences by the length of the first step after a change of state: 0,1,0,1,0,1,0,1;
/// 0,1,0,1,1,1,0,1; 0,1,1,1,0,1,1,1; 0,1,1,1,1,1,1,1.
const TURNS: [u8; 4] = [0b1010_1010, 0b1011_1010, 0b1110_1110, 0b1111_1110];

/// Whether turn `turn` (0 to 7) moves an envelope of rate `rate`.
fn moves(rate: u8, turn: u32) -> bool {
    TURNS[usize::from(rate & 3)] >> (turn & 7) & 1 != 0
}

/// The attack's step: `x − (x >> n) − 1` (andete's notes, `20170126/attack.txt`, 2.3 and 2.6:
/// "formula f1 to f4"; it never goes below 0).
fn attack_formula(level: u8, n: u32) -> u8 {
    (level - (level >> n)).saturating_sub(1)
}

/// The envelope level after one sample of attack at effective rate `rate`, with the global counter
/// at `counter`. andete's notes, `20170126/attack.txt`:
///
/// - Rates 0 to 3 and 60 to 63 do not move (2.8: attack rate 15 is instant only when the attack
///   starts, and pauses an attack that is under way).
/// - Rates 4 to 47 (2.5): as a decay, but the counter's two lowest bits are ignored when the bits
///   below `13 − rate / 4` are checked for zero, so four samples in a row move; a move applies
///   formula 4.
/// - Rates 48 to 59 (2.7): every sample applies formula `16 − rate / 4`, one less when the turn
///   at column `(counter >> 1) & 6` is set.
pub(crate) fn attack_step(level: u8, rate: u8, counter: u32) -> u8 {
    match rate {
        4..=47 => {
            let shift = 13 - u32::from(rate / 4);
            let mask = ((1 << shift) - 1) & !3;
            if counter & mask == 0 && moves(rate, counter >> shift) {
                attack_formula(level, 4)
            } else {
                level
            }
        }
        48..=59 => {
            let mut n = 16 - u32::from(rate / 4);
            if moves(rate, (counter >> 1) & 6) {
                n -= 1;
            }
            attack_formula(level, n)
        }
        _ => level,
    }
}

/// The envelope level after one sample of damp, decay, sustain or release at effective rate
/// `rate`, with the global counter at `counter`; it stops at 127.
///
/// - Rates 0 to 3 do not move (andete's notes, `20150320.txt`).
/// - Rates 4 to 51 (the same notes): when the counter's bits below `13 − rate / 4` are all 0, the
///   next three bits choose a turn, and a set turn adds 1. He measured rates 4, 9, 14, 19 and 48
///   to 51 this way.
/// - Rates 52 to 59 move every sample or every other (`20150320.txt`, measured again in
///   `20170126/attack.txt`, section 3): rate 13:x adds 1 every second sample, and 1 every sample
///   while the turn at column `(counter >> 1) & 6` is set; 14:x adds 1 every sample, and 2 while
///   that turn is set. He gives what happens, 4, 8 or 12 samples of the faster pace in 16, and
///   says that it is likely not how the chip does it. Taking the turns as the attack does (2.7 of
///   the same notes) gives exactly his sequences, and that is our rule; where in the counter's
///   cycle the faster samples fall cannot be seen from outside, so their place is a guess.
/// - Rates 60 to 63 add 2 every sample.
pub(crate) fn decay_step(level: u8, rate: u8, counter: u32) -> u8 {
    let add = match rate {
        4..=51 => {
            let shift = 13 - u32::from(rate / 4);
            u8::from(counter & ((1 << shift) - 1) == 0 && moves(rate, counter >> shift))
        }
        52..=55 => u8::from(moves(rate, (counter >> 1) & 6) || counter & 1 != 0),
        56..=59 => 1 + u8::from(moves(rate, (counter >> 1) & 6)),
        60..=63 => 2,
        _ => 0,
    };
    (level + add).min(127)
}

/// One step of the noise register: 23 bits, the new bit the parity of bits 0 and 14, into bit 22;
/// bit 0 is the noise. This is the polynomial x^23 + x^9 + 1, stepped once for each of the 18
/// operators of a sample: andete (`lfsr/lfsr.txt`, update of 2020-01-02) found it so, after first
/// measuring the sequence that a sound sees once a sample (x^23 + x^9 + x^8 + x + 1, which this
/// gives at every 18th step). Which way round the register runs is the one that gives the order of
/// his measured bits: a test checks his 120 bits and his high hat's and snare drum's 50 each.
pub(crate) fn noise_step(noise: u32) -> u32 {
    let bit = (noise ^ (noise >> 14)) & 1;
    (noise >> 1) | (bit << 22)
}
