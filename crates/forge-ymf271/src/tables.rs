//! The chip's tables: waveforms, levels, envelope times, and the LFO.

use std::f64::consts::TAU;
use std::sync::OnceLock;

/// One, for levels.
pub(crate) const UNITY: u32 = 1 << 16;

/// Milliseconds at 16.9344 MHz for the envelope to go over its 96 dB at rates 4 to 7; each four
/// rates on take half as long.
const ATTACK_MS: [f64; 4] = [6188.12, 4980.68, 4144.76, 3541.04];
const DECAY_MS: [f64; 4] = [93_599.64, 74_837.91, 62_392.02, 53_475.56];

/// The fast rates, 48 to 63, whose times are not quite halvings.
const FAST_ATTACK_MS: [f64; 16] =
    [3.02, 2.47, 2.14, 1.88, 1.70, 1.38, 1.16, 1.02, 0.88, 0.70, 0.57, 0.48, 0.43, 0.43, 0.43, 0.0];
const FAST_DECAY_MS: [f64; 16] = [
    45.69, 36.55, 33.85, 26.09, 22.83, 18.28, 15.22, 13.03, 11.41, 9.12, 7.60, 6.51, 5.69, 5.69,
    5.69, 5.69,
];

/// Levels of the output channels in dB of attenuation.
const CHANNEL_DB: [f64; 16] =
    [0.0, 2.5, 6.0, 8.5, 12.0, 14.5, 18.1, 20.6, 24.1, 26.6, 30.1, 32.6, 36.1, 96.1, 96.1, 96.1];

/// Pitch depth in cents for each `PMS`.
const PMS_CENTS: [f64; 8] = [0.0, 3.378, 5.0646, 6.7495, 10.1143, 20.1699, 40.1076, 79.307];

/// Tables that every chip shares.
pub(crate) struct Tables {
    /// Waveforms 0 to 6; 7 is the external one.
    pub waves: [[i16; 1024]; 8],
    /// Gain for each envelope level, 255 the loudest, 0.375 dB a step.
    pub envelope: [u32; 256],
    /// Gain for each total level, 0.75 dB a step.
    pub total: [u32; 128],
    /// Gain for each output channel level.
    pub channel: [u32; 16],
    /// Envelope units (1/65536 of a level) a sample for each rate, over 255 levels.
    pub attack: [u32; 64],
    /// Samples that a decay over 255 levels takes.
    pub decay: [f64; 64],
    /// Pitch factor for each depth, LFO wave and position.
    pub vibrato: Box<[[[u32; 256]; 4]; 8]>,
    /// The LFO's level for `AMS`, for each wave and position.
    pub tremolo: [[u32; 256]; 4],
}

fn gain(db: f64) -> u32 {
    (65536.0 * 10f64.powf(-db / 20.0)) as u32
}

impl Tables {
    pub(crate) fn get() -> &'static Self {
        static TABLES: OnceLock<Tables> = OnceLock::new();
        TABLES.get_or_init(Self::build)
    }

    fn build() -> Self {
        let mut waves = [[0; 1024]; 8];
        for n in 0..1024 {
            let angle = (n as f64 + 0.5) * TAU / 1024.0;
            let (one, two) = (angle.sin(), ((2 * n) as f64 + 0.5).mul_add(TAU / 1024.0, 0.0).sin());
            let first = n < 512;
            let full = |v: f64| (v * 32767.0) as i16;
            waves[0][n] = full(one);
            waves[1][n] = full(one * one.abs());
            waves[2][n] = full(one.abs());
            waves[3][n] = if first { full(one) } else { 0 };
            waves[4][n] = if first { full(two) } else { 0 };
            waves[5][n] = if first { full(two.abs()) } else { 0 };
            waves[6][n] = 32767;
        }
        // Samples for a time, which the table has to 1/100 ms.
        let time = |rate: usize, slow: [f64; 4], fast: [f64; 16]| {
            let ms = match rate {
                0..4 => f64::INFINITY,
                48.. => fast[rate - 48],
                _ => (slow[rate % 4] / f64::from(1 << (rate / 4 - 1)) * 100.0).round() / 100.0,
            };
            ms * 44.1
        };
        let attack = std::array::from_fn(|rate| {
            let samples = time(rate, ATTACK_MS, FAST_ATTACK_MS);
            (f64::from(255 << 16) / samples).min(f64::from(255 << 16)) as u32
        });
        let decay = std::array::from_fn(|rate| time(rate, DECAY_MS, FAST_DECAY_MS));
        // Each LFO wave from -1 to 1 (saw, square, triangle), for the pitch.
        let swing = |wave: usize, at: usize| {
            let t = at as f64 / 256.0;
            match wave {
                1 if at < 128 => 2.0 * t,
                1 => 2.0 * t - 2.0,
                2 if at < 128 => 1.0,
                2 => -1.0,
                3 if at < 64 => 4.0 * t,
                3 if at < 192 => 2.0 - 4.0 * t,
                3 => 4.0 * t - 4.0,
                _ => 0.0,
            }
        };
        let mut vibrato = Box::new([[[UNITY; 256]; 4]; 8]);
        for (depth, waves) in vibrato.iter_mut().enumerate() {
            for (wave, row) in waves.iter_mut().enumerate() {
                for (at, slot) in row.iter_mut().enumerate() {
                    let cents = PMS_CENTS[depth] * swing(wave, at);
                    *slot = (65536.0 * 2f64.powf(cents / 1200.0)) as u32;
                }
            }
        }
        // The same waves as attenuation, from full to none, for the level.
        let mut tremolo = [[0; 256]; 4];
        for at in 0..256u32 {
            let n = at as usize;
            tremolo[1][n] = UNITY - at * 256;
            tremolo[2][n] = if at < 128 { UNITY } else { 0 };
            tremolo[3][n] = if at < 128 { UNITY - at * 512 } else { (at - 128) * 512 };
        }
        Self {
            waves,
            envelope: std::array::from_fn(|n| gain((255 - n) as f64 * 0.375)),
            total: std::array::from_fn(|n| gain(n as f64 * 0.75)),
            channel: CHANNEL_DB.map(gain),
            attack,
            decay,
            vibrato,
            tremolo,
        }
    }
}

/// The LFO's step a sample, of a whole turn in 32 bits. The data sheet's table is 344.53 Hz
/// (44100 / 128) over 1 to 16 for the highest 16 settings, and each 16 settings below have steps
/// twice as wide.
pub(crate) fn lfo_step(setting: u8) -> u32 {
    let octave = u32::from(15 - (setting >> 4));
    let within = 16 - u64::from(setting & 15);
    // 1 to 16, 17 to 32, then 34 to 64 by 2, 68 to 128 by 4 and so on.
    let period = if octave == 0 { within } else { (16 + within) << (octave - 1) };
    ((1u64 << 25) / period) as u32
}
