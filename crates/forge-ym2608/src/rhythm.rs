//! Yamaha YM2608 (OPNA) 6-channel Rhythm section (`$10..=$1D` on Port A) powered by
//! clean-room procedurally synthesized PCM drum tables.
//!
//! No external `ym2608.zip` rhythm ROM is required: all six classic OPNA drum voices
//! (Bass Drum, Snare Drum, Top Cymbal, Hi-Hat, Tom-Tom, Rim Shot) are synthesized cleanly
//! from first-principles acoustic envelopes, pitch-swept sine/harmonic modes, and LFSR noise
//! at the native 18,518.5 Hz (`55,555.56 Hz / 3`) OPNA rhythm clock.

use std::f64::consts::TAU;
use std::sync::OnceLock;

/// Number of OPNA rhythm instruments (`BD, SD, TOP, HH, TOM, RIM`).
pub const NUM_RHYTHM: usize = 6;

/// Native OPNA rhythm playback sample rate (`8 MHz / 432 = 18,518.52 Hz`).
const RHYTHM_RATE_HZ: f64 = 8_000_000.0 / 432.0;

/// Rhythm instrument indices matching `$10` bits 0..5 and `$18..=$1D`.
pub mod drum {
    /// Bass Drum (`$10` bit 0, `$18`).
    pub const BD: usize = 0;
    /// Snare Drum (`$10` bit 1, `$19`).
    pub const SD: usize = 1;
    /// Top Cymbal (`$10` bit 2, `$1A`).
    pub const TOP: usize = 2;
    /// Hi-Hat (`$10` bit 3, `$1B`).
    pub const HH: usize = 3;
    /// Tom-Tom (`$10` bit 4, `$1C`).
    pub const TOM: usize = 4;
    /// Rim Shot (`$10` bit 5, `$1D`).
    pub const RIM: usize = 5;
}

/// Precomputed procedural PCM drum kit and `-0.75 dB/step` attenuation lookup table.
pub(crate) struct RhythmTables {
    /// Synthesized 12-bit signed PCM drum waveforms (`-2048..=2047`) for `BD..RIM`.
    pub samples: [Vec<i16>; NUM_RHYTHM],
    /// Attenuation LUT indexed by `total_att = (63 - master_tl) + (31 - ch_il)` (`0..=127`).
    pub vol_lut: [i32; 128],
}

static RHYTHM_TABLES: OnceLock<RhythmTables> = OnceLock::new();

/// Returns a reference to the lazily initialized procedural rhythm tables.
pub(crate) fn rhythm_tables() -> &'static RhythmTables {
    RHYTHM_TABLES.get_or_init(RhythmTables::build)
}

/// Deterministic 16-bit Galois LFSR returning a noise sample in `[-1.0, 1.0]`.
#[inline]
fn lfsr_next(state: &mut u32) -> f64 {
    let bit = (*state ^ (*state >> 2) ^ (*state >> 3) ^ (*state >> 5)) & 1;
    *state = (*state >> 1) | (bit << 15);
    ((*state & 0xFFFF) as f64) / 32767.5 - 1.0
}

impl RhythmTables {
    fn build() -> Self {
        let samples = [
            Self::synth_bd(),
            Self::synth_sd(),
            Self::synth_top(),
            Self::synth_hh(),
            Self::synth_tom(),
            Self::synth_rim(),
        ];

        let mut vol_lut = [0i32; 128];
        for (att, slot) in vol_lut.iter_mut().enumerate() {
            let gain = 10.0f64.powf(-(att as f64) * 0.75 / 20.0);
            *slot = (gain * 1024.0).round() as i32;
        }

        Self { samples, vol_lut }
    }

    /// 0: Bass Drum (punchy pitch-swept sine 155 Hz -> 48 Hz + short click).
    fn synth_bd() -> Vec<i16> {
        let len = (RHYTHM_RATE_HZ * 0.18) as usize;
        let mut out = Vec::with_capacity(len);
        let mut phase = 0.0f64;
        for i in 0..len {
            let t = (i as f64) / RHYTHM_RATE_HZ;
            let freq = 48.0 + 107.0 * (-t / 0.022).exp();
            phase += TAU * freq / RHYTHM_RATE_HZ;
            let body = phase.sin() * (-t / 0.065).exp();
            let click = (TAU * 900.0 * t).sin() * (-t / 0.0025).exp() * 0.35;
            let v = ((body + click) * 1950.0).clamp(-2048.0, 2047.0);
            out.push(v.round() as i16);
        }
        out
    }

    /// 1: Snare Drum (185 Hz -> 130 Hz membrane tone + crisp LFSR wire noise).
    fn synth_sd() -> Vec<i16> {
        let len = (RHYTHM_RATE_HZ * 0.16) as usize;
        let mut out = Vec::with_capacity(len);
        let mut phase = 0.0f64;
        let mut rng = 0xACE1u32;
        let mut prev_n = 0.0f64;
        for i in 0..len {
            let t = (i as f64) / RHYTHM_RATE_HZ;
            let freq = 130.0 + 55.0 * (-t / 0.015).exp();
            phase += TAU * freq / RHYTHM_RATE_HZ;
            let tone = phase.sin() * (-t / 0.032).exp() * 0.65;
            let n = lfsr_next(&mut rng);
            let hp = n - prev_n * 0.45;
            prev_n = n;
            let wires = hp * (-t / 0.055).exp() * 0.65;
            let v = ((tone + wires) * 1900.0).clamp(-2048.0, 2047.0);
            out.push(v.round() as i16);
        }
        out
    }

    /// 2: Top Cymbal (inharmonic metallic 6-partial shimmer + high-pass noise tail).
    fn synth_top() -> Vec<i16> {
        let len = (RHYTHM_RATE_HZ * 0.45) as usize;
        let mut out = Vec::with_capacity(len);
        let freqs = [312.0, 449.0, 621.0, 811.0, 1187.0, 1693.0];
        let mut rng = 0x51A7u32;
        let mut prev_n = 0.0f64;
        for i in 0..len {
            let t = (i as f64) / RHYTHM_RATE_HZ;
            let mut metal = 0.0f64;
            for &f in &freqs {
                let s = (TAU * f * t).sin();
                metal += if s >= 0.0 { 1.0 } else { -1.0 };
            }
            metal /= freqs.len() as f64;
            let n = lfsr_next(&mut rng);
            let hp = n - prev_n * 0.72;
            prev_n = n;
            let env = (-t / 0.145).exp();
            let v = ((metal * 0.45 + hp * 0.55) * env * 1800.0).clamp(-2048.0, 2047.0);
            out.push(v.round() as i16);
        }
        out
    }

    /// 3: Hi-Hat (short crisp high-pass metallic noise burst).
    fn synth_hh() -> Vec<i16> {
        let len = (RHYTHM_RATE_HZ * 0.075) as usize;
        let mut out = Vec::with_capacity(len);
        let freqs = [419.0, 613.0, 887.0, 1291.0, 1907.0];
        let mut rng = 0xC0DEu32;
        let mut prev_n = 0.0f64;
        for i in 0..len {
            let t = (i as f64) / RHYTHM_RATE_HZ;
            let mut metal = 0.0f64;
            for &f in &freqs {
                metal += if (TAU * f * t).sin() >= 0.0 { 1.0 } else { -1.0 };
            }
            metal /= freqs.len() as f64;
            let n = lfsr_next(&mut rng);
            let hp = n - prev_n * 0.80;
            prev_n = n;
            let env = (-t / 0.018).exp();
            let v = ((metal * 0.40 + hp * 0.60) * env * 1850.0).clamp(-2048.0, 2047.0);
            out.push(v.round() as i16);
        }
        out
    }

    /// 4: Tom-Tom (warm pitch-swept 215 Hz -> 108 Hz resonant drum).
    fn synth_tom() -> Vec<i16> {
        let len = (RHYTHM_RATE_HZ * 0.21) as usize;
        let mut out = Vec::with_capacity(len);
        let mut phase = 0.0f64;
        for i in 0..len {
            let t = (i as f64) / RHYTHM_RATE_HZ;
            let freq = 108.0 + 107.0 * (-t / 0.030).exp();
            phase += TAU * freq / RHYTHM_RATE_HZ;
            let body = (phase.sin() + 0.18 * (2.0 * phase).sin()) * (-t / 0.072).exp();
            let v = (body * 1850.0).clamp(-2048.0, 2047.0);
            out.push(v.round() as i16);
        }
        out
    }

    /// 5: Rim Shot (sharp woody dual-mode click + short snap).
    fn synth_rim() -> Vec<i16> {
        let len = (RHYTHM_RATE_HZ * 0.055) as usize;
        let mut out = Vec::with_capacity(len);
        let mut rng = 0x3719u32;
        for i in 0..len {
            let t = (i as f64) / RHYTHM_RATE_HZ;
            let woody = (TAU * 1680.0 * t).sin() * (-t / 0.008).exp() * 0.65
                + (TAU * 470.0 * t).sin() * (-t / 0.012).exp() * 0.40;
            let snap = lfsr_next(&mut rng) * (-t / 0.003).exp() * 0.30;
            let v = ((woody + snap) * 1950.0).clamp(-2048.0, 2047.0);
            out.push(v.round() as i16);
        }
        out
    }
}

/// Playback state for one of the 6 OPNA rhythm channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RhythmChannel {
    /// True while playing.
    pub playing: bool,
    /// Left pan enable (`$18..=$1D` bit 7).
    pub pan_l: bool,
    /// Right pan enable (`$18..=$1D` bit 6).
    pub pan_r: bool,
    /// Instrument level (`0..=31`; `31` = loudest, `-0.75 dB` per step down).
    pub level: u8,
    /// Current sample index inside the procedural drum table.
    pub pos: u32,
    /// Most recent 12-bit signed sample (`-2048..=2047`).
    pub sample: i16,
}

impl Default for RhythmChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl RhythmChannel {
    /// Creates a silent rhythm channel.
    #[must_use]
    pub const fn new() -> Self {
        Self { playing: false, pan_l: true, pan_r: true, level: 0, pos: 0, sample: 0 }
    }

    /// Triggers key-on from sample 0.
    pub fn key_on(&mut self) {
        self.playing = true;
        self.pos = 0;
        self.sample = 0;
    }

    /// Dumps (silences) this rhythm channel immediately.
    pub fn dump(&mut self) {
        self.playing = false;
        self.sample = 0;
    }

    /// Advances by one 18.5 kHz rhythm tick using `table`.
    #[inline]
    pub fn step(&mut self, table: &[i16]) {
        if !self.playing {
            self.sample = 0;
            return;
        }
        let idx = self.pos as usize;
        if idx >= table.len() {
            self.playing = false;
            self.sample = 0;
            return;
        }
        self.sample = table[idx];
        self.pos += 1;
        if (self.pos as usize) >= table.len() {
            self.playing = false;
        }
    }
}
