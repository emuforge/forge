//! What each phoneme sounds like, as measured (see the crate's description).

/// A noise color: how much of the noise goes straight to F4, how much through a resonance and F3
/// first, and where that resonance is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hiss {
    /// Loudness, 1 being the S.
    pub level: f32,
    /// The share that goes straight to F4.
    pub direct: f32,
    /// The share that goes through F2 and F3.
    pub shaped: f32,
    /// The resonance before F3 in Hz, and its width.
    pub f2: f32,
    pub width: f32,
}

/// S, Z, TH: only F4 colors them.
const HISSING: Hiss = Hiss { level: 1.0, direct: 1.0, shaped: 0.0, f2: 300.0, width: 3_200.0 };
/// SH, CH, ZH, J: F3 stands out.
const HUSHING: Hiss =
    Hiss { level: 1.0, direct: 0.1371, shaped: -0.2768, f2: 300.0, width: 3_200.0 };
/// F.
const BLOWING: Hiss =
    Hiss { level: 1.0, direct: 0.0542, shaped: 0.1562, f2: 4_034.0, width: 3_409.0 };
/// The K's burst.
const TICKING: Hiss = Hiss { level: 1.0, direct: 1.0, shaped: 0.09, f2: 3_520.0, width: 885.0 };
/// V, H and the P's burst.
const BREATHING: Hiss =
    Hiss { level: 1.0, direct: 0.0857, shaped: 0.0608, f2: 3_520.0, width: 885.0 };

/// One phoneme.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Phoneme {
    /// Its length in units of 128 samples, 3.2 ms at the nominal clock.
    pub duration: u8,
    /// F1's step, 1 to 15; F2's and F3's frequencies squared, in thousands; F2's width in Hz.
    pub f1: u8,
    pub f2: f32,
    pub f2_width: f32,
    pub f3: f32,
    /// The voice's level, 0 to 15.
    pub voice: f32,
    /// The hiss.
    pub hiss: Hiss,
    /// Sixteenths of its length until the voice, the hiss and the closure move to its settings.
    pub voice_delay: f32,
    pub hiss_delay: f32,
    pub gate_delay: f32,
    /// A stop: the mouth closes.
    pub closed: bool,
    /// A pause: the formants stay where they are.
    pub holds: bool,
}

/// A voiced phoneme: duration, F1, F2, F3, voice, its delay, and the delay of the last hiss's end.
const fn vowel(duration: u8, f1: u8, f2: f32, f3: f32, voice: f32, delays: (f32, f32)) -> Phoneme {
    Phoneme {
        duration,
        f1,
        f2,
        f2_width: 70.3,
        f3,
        voice,
        hiss: Hiss { level: 0.0, ..HISSING },
        voice_delay: delays.0,
        hiss_delay: delays.1,
        gate_delay: delays.0,
        closed: false,
        holds: false,
    }
}

/// A phoneme with hiss: its color and level, then as [`vowel`].
const fn fricative(hiss: Hiss, level: f32, p: Phoneme) -> Phoneme {
    Phoneme { hiss: Hiss { level, ..hiss }, gate_delay: p.hiss_delay, ..p }
}

/// A stop consonant, closed after `gate_delay`.
const fn stop(p: Phoneme) -> Phoneme {
    Phoneme { closed: true, gate_delay: p.hiss_delay, ..p }
}

/// A nasal: F2 is wide.
const fn nasal(f2_width: f32, p: Phoneme) -> Phoneme {
    Phoneme { f2_width, ..p }
}

/// A pause.
const fn pause(duration: u8, delays: (f32, f32)) -> Phoneme {
    Phoneme {
        holds: true,
        gate_delay: delays.1,
        ..vowel(duration, 9, 3_391.0, 6_355.0, 0.0, delays)
    }
}

/// The phonemes by code.
#[rustfmt::skip]
pub static PHONEMES: [Phoneme; 64] = [
    vowel(19, 9, 3391.0, 6355.0, 15.00, (7.75, 2.25)), // 00 EH3
    vowel(23, 9, 3391.0, 6355.0, 15.00, (7.25, 3.00)), // 01 EH2
    vowel(38, 9, 3391.0, 6355.0, 15.00, (6.00, 2.50)), // 02 EH1
    pause(15, (2.50, 2.00)), // 03 PA0
    stop(fricative(HISSING, 0.130, vowel(15, 2, 3391.0, 6355.0, 0.00, (6.00, 6.00)))), // 04 DT
    vowel(23, 6, 4485.0, 6355.0, 15.00, (6.00, 1.75)), // 05 A2
    vowel(33, 6, 4485.0, 6355.0, 15.00, (5.00, 1.50)), // 06 A1
    fricative(HUSHING, 0.890, vowel(29, 2, 4485.0, 7627.0, 1.00, (6.75, 7.75))), // 07 ZH
    vowel(23, 15, 1626.0, 6355.0, 9.00, (5.75, 3.00)), // 08 AH2
    vowel(18, 5, 4108.0, 6789.0, 15.00, (4.25, 2.50)), // 09 I3
    vowel(26, 5, 4108.0, 6789.0, 15.00, (5.25, 2.75)), // 0A I2
    vowel(38, 5, 4108.0, 6789.0, 15.00, (5.25, 2.25)), // 0B I1
    nasal(2052.0, vowel(33, 1, 776.0, 5500.0, 9.56, (6.25, 5.25))), // 0C M
    nasal(1915.0, vowel(26, 1, 2809.0, 7220.0, 11.49, (5.75, 3.25))), // 0D N
    stop(vowel(23, 1, 1626.0, 6789.0, 7.00, (5.00, 5.00))), // 0E B
    fricative(BREATHING, 1.003, vowel(23, 2, 1626.0, 5500.0, 1.00, (6.50, 7.75))), // 0F V
    fricative(HUSHING, 1.000, vowel(23, 2, 4108.0, 7627.0, 0.00, (6.75, 8.00))), // 10 CH
    fricative(HUSHING, 1.000, vowel(38, 2, 4108.0, 7627.0, 0.00, (2.75, 7.75))), // 11 SH
    fricative(HISSING, 0.730, vowel(23, 2, 1626.0, 7220.0, 1.00, (4.75, 7.00))), // 12 Z
    vowel(46, 13, 1249.0, 5930.0, 11.00, (3.00, 1.25)), // 13 AW1
    nasal(1438.0, vowel(38, 2, 4592.0, 6355.0, 11.48, (3.00, 2.25))), // 14 NG
    vowel(46, 15, 1626.0, 6355.0, 9.00, (4.00, 2.50)), // 15 AH1
    vowel(33, 8, 1249.0, 5930.0, 15.00, (5.00, 1.75)), // 16 OO1
    vowel(58, 8, 1249.0, 5930.0, 15.00, (4.00, 1.25)), // 17 OO
    vowel(33, 6, 1249.0, 8043.0, 10.00, (7.50, 3.50)), // 18 L
    stop(fricative(TICKING, 0.062, vowel(26, 2, 4108.0, 5058.0, 0.00, (1.00, 1.00)))), // 19 K
    fricative(HUSHING, 0.770, vowel(15, 1, 3768.0, 7627.0, 2.00, (3.00, 11.25))), // 1A J
    fricative(BREATHING, 0.150, vowel(23, 4, 3057.0, 5500.0, 0.00, (2.75, 8.50))), // 1B H
    stop(vowel(23, 2, 4108.0, 5058.0, 7.00, (6.00, 6.00))), // 1C G
    fricative(BLOWING, 1.000, vowel(33, 4, 1626.0, 5500.0, 0.00, (1.75, 6.00))), // 1D F
    stop(vowel(18, 1, 3768.0, 7627.0, 7.00, (8.00, 8.00))), // 1E D
    fricative(HISSING, 1.000, vowel(29, 4, 2680.0, 6355.0, 0.00, (1.75, 9.00))), // 1F S
    vowel(58, 6, 4485.0, 6355.0, 15.00, (4.00, 2.25)), // 20 A
    vowel(21, 3, 5539.0, 7627.0, 15.00, (7.00, 1.75)), // 21 AY
    vowel(26, 1, 5199.0, 7220.0, 8.00, (5.75, 1.25)), // 22 Y1
    vowel(15, 12, 1626.0, 6355.0, 14.00, (8.25, 4.50)), // 23 UH3
    vowel(76, 15, 1626.0, 6355.0, 9.00, (4.00, 2.00)), // 24 AH
    stop(fricative(BREATHING, 1.000, vowel(33, 2, 1249.0, 5058.0, 0.00, (2.00, 2.00)))), // 25 P
    vowel(58, 7, 909.0, 6355.0, 15.00, (4.00, 2.25)), // 26 O
    vowel(58, 5, 4108.0, 6789.0, 15.00, (3.75, 2.25)), // 27 I
    vowel(58, 3, 909.0, 5930.0, 15.00, (4.00, 2.25)), // 28 U
    vowel(33, 2, 5539.0, 7220.0, 12.00, (6.00, 1.50)), // 29 Y
    stop(fricative(HISSING, 1.000, vowel(23, 2, 3391.0, 6355.0, 0.00, (2.00, 2.00)))), // 2A T
    vowel(29, 6, 1963.0, 2896.0, 12.00, (7.25, 4.25)), // 2B R
    vowel(58, 2, 5539.0, 7627.0, 15.00, (3.00, 1.25)), // 2C E
    vowel(26, 3, 532.0, 5500.0, 15.00, (8.50, 4.50)), // 2D W
    vowel(58, 13, 3768.0, 6355.0, 11.00, (3.00, 1.50)), // 2E AE
    vowel(33, 13, 3768.0, 6355.0, 11.00, (3.00, 1.50)), // 2F AE1
    vowel(29, 13, 1249.0, 5930.0, 11.00, (6.00, 1.50)), // 30 AW2
    vowel(23, 12, 1626.0, 6355.0, 14.00, (7.25, 5.00)), // 31 UH2
    vowel(33, 12, 1626.0, 6355.0, 14.00, (6.00, 3.75)), // 32 UH1
    vowel(58, 12, 1626.0, 6355.0, 14.00, (5.00, 3.25)), // 33 UH
    vowel(26, 7, 909.0, 6355.0, 15.00, (4.50, 2.00)), // 34 O2
    vowel(38, 7, 909.0, 5930.0, 15.00, (4.00, 2.25)), // 35 O1
    vowel(19, 5, 1963.0, 5058.0, 15.00, (10.00, 5.00)), // 36 IU
    vowel(29, 3, 909.0, 5930.0, 15.00, (4.75, 2.25)), // 37 U1
    fricative(HISSING, 0.067, vowel(26, 3, 3057.0, 6789.0, 1.00, (3.50, 7.50))), // 38 THV
    fricative(HISSING, 0.200, vowel(23, 5, 3057.0, 6355.0, 0.00, (0.25, 9.50))), // 39 TH
    vowel(46, 6, 1963.0, 2896.0, 15.00, (4.25, 1.25)), // 3A ER
    vowel(58, 9, 3391.0, 6355.0, 15.00, (5.00, 2.25)), // 3B EH
    vowel(38, 2, 5539.0, 7627.0, 15.00, (4.75, 2.50)), // 3C E1
    vowel(76, 13, 1249.0, 5930.0, 11.00, (5.00, 3.25)), // 3D AW
    pause(58, (3.75, 4.00)), // 3E PA1
    Phoneme { gate_delay: 1.5, closed: true, ..pause(15, (0.00, 4.50)) }, // 3F STOP
];
