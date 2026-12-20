//! Yamaha YMF271 (OPX) 12-group, 48-slot FM and PCM audio synthesizer.
//!
//! Features:
//! - 48 operator slots organized into 12 groups of 4 operators (`FM1..FM4` banks) supporting:
//!   - 4-operator FM synthesis with 16 algorithms (`sync = 0`);
//!   - Dual 2-operator FM synthesis (`sync = 1`);
//!   - 3-op / 2-op FM + PCM hybrid mode with optional `PFM` modulation (`sync = 2`);
//!   - Pure 8-bit linear and packed 12-bit PCM playback from external wave ROM (`sync = 3`);
//! - 8 selectable operator waveforms, feedback, detune/multiple, key-scale, ADSR envelopes,
//!   per-slot LFO (triangle, saw, square, alt) with PMS/AMS, accumulator clipping (`AccOn`),
//!   and 4-channel pan/level output mixing (`Ch0..Ch3` mixed to stereo `(L, R)`);
//! - 7 host address/data port pairs (`0x00..=0x0D`: Timer/Group, FM1, FM2, FM3, FM4, PCM,
//!   External Memory/Group), Timer A (10-bit) and Timer B (8-bit) with IRQ flags, and status
//!   readbacks (`BUSY = 0`, Timer A/B flags, PCM end flags);
//! - Native 44,100 Hz stereo output (`step_sample`), safe Rust (`#![forbid(unsafe_code)]`),
//!   zero per-sample heap allocations, and `forge-state` serialization (`Y271` v1).
//!
//! Sources (facts only): Yamaha *YMF271 (OPX) FM & PCM Sound Generator Application Manual*.

#![forbid(unsafe_code)]

mod state;

use std::f64::consts::PI;
use std::sync::Arc;

/// Standard YMF271 master crystal clock in Hz (`16.9344 MHz`).
pub const YMF271_CLOCK_HZ: u32 = 16_934_400;

/// Master clocks per native output sample (`16,934,400 / 384 = 44,100 Hz`).
pub const CLOCKS_PER_SAMPLE: u32 = 384;

/// Native output sample rate in Hz (`44,100 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 44_100.0;

/// Number of operator groups (`12`).
pub const NUM_GROUPS: usize = 12;

/// Number of FM operator slots (`48 = 12 groups * 4 operators`).
pub const NUM_SLOTS: usize = 48;

/// Maximum 10-bit envelope attenuation (silent).
const ENV_MAX_ATT: u16 = 1023;

/// Fixed-point fractional bits for PCM playback (`16.16`).
const PCM_FRAC_BITS: u32 = 16;

/// Mask for PCM 16-bit fractional position.
const PCM_FRAC_MASK: u32 = (1 << PCM_FRAC_BITS) - 1;

/// Maps a 4-bit YMF271 slot/group register low nibble (`0,1,2, 4,5,6, 8,9,10, 12,13,14`)
/// to its dense `0..12` index. Indices with `(n & 3) == 3` (`3, 7, 11, 15`) are unused.
#[inline(always)]
const fn group_from_nibble(n: u8) -> Option<usize> {
    let low = n & 0x03;
    if low == 3 { None } else { Some((((n >> 2) & 0x03) as usize) * 3 + (low as usize)) }
}

/// Status 1 register bit flags (port `0x00` read).
pub mod status_bits {
    /// Bit 0: Timer A overflow flag.
    pub const TIMER_A: u8 = 0x01;
    /// Bit 1: Timer B overflow flag.
    pub const TIMER_B: u8 = 0x02;
    /// Bit 7: Chip BUSY flag (always 0 in instantaneous register mode).
    pub const BUSY: u8 = 0x80;
}

/// Group synchronization mode (`sync` bits 1..0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum GroupSync {
    /// 4-operator FM channel using one of 16 algorithms.
    Fm4Op = 0,
    /// Two independent 2-operator FM channels.
    Fm2x2Op = 1,
    /// Hybrid 3-op/2-op FM + 1 PCM slot (with optional `PFM` modulation).
    FmPcmHybrid = 2,
    /// Pure PCM waveform playback.
    Pcm = 3,
}

impl GroupSync {
    /// Converts raw 2-bit `sync` field to [`GroupSync`].
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        match bits & 3 {
            0 => Self::Fm4Op,
            1 => Self::Fm2x2Op,
            2 => Self::FmPcmHybrid,
            _ => Self::Pcm,
        }
    }
}

/// ADSR envelope phase of an OPX operator slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvState {
    /// Operator is silent / inactive.
    Off,
    /// Attack ramp toward zero attenuation.
    Attack,
    /// Initial decay toward `D1L`.
    Decay1,
    /// Secondary decay (`D2R`).
    Decay2,
    /// Release ramp after key-off (`RR`).
    Release,
}

/// Precomputed waveform, exponential attenuation, and 4-channel pan/level lookup tables.
struct OpxTables {
    /// 8 selectable 1024-entry signed 14-bit waveforms (`-8192..=8191`).
    waves: [[i16; 1024]; 8],
    /// 1024-entry exponential attenuation table (`0` -> `16384`, `1023` -> `0`).
    att: [i32; 1024],
    /// 16-entry 4-channel output level scale (`0` -> `256`, `1..=14` -> -3 dB steps, `15` -> `0`).
    ch_lvl: [i32; 16],
}

impl OpxTables {
    fn build() -> Self {
        let mut waves = [[0i16; 1024]; 8];
        for i in 0..1024 {
            let phase = (i as f64 + 0.5) * (2.0 * PI) / 1024.0;
            let s = phase.sin();
            let s2 = (2.0 * phase).sin();
            // 0: Full sine
            waves[0][i] = (s * 8191.0).round() as i16;
            // 1: Half sine (positive half only)
            waves[1][i] = if i < 512 { (s * 8191.0).round() as i16 } else { 0 };
            // 2: Absolute sine
            waves[2][i] = (s.abs() * 8191.0).round() as i16;
            // 3: Quarter-pulse sine (0..pi/2 and pi..3pi/2)
            waves[3][i] = if (i < 256) || ((512..768).contains(&i)) {
                (s.abs() * 8191.0).round() as i16
            } else {
                0
            };
            // 4: Alternating double-frequency sine (first half)
            waves[4][i] = if i < 512 { (s2 * 8191.0).round() as i16 } else { 0 };
            // 5: Absolute double-frequency sine (first half)
            waves[5][i] = if i < 512 { (s2.abs() * 8191.0).round() as i16 } else { 0 };
            // 6: Square wave
            waves[6][i] = if i < 512 { 8191 } else { -8191 };
            // 7: Sawtooth / ramp wave
            waves[7][i] = (((i as i32) * 16) - 8192).clamp(-8191, 8191) as i16;
        }

        let mut att = [0i32; 1024];
        for (a, slot) in att.iter_mut().enumerate() {
            if a >= 1020 {
                *slot = 0;
            } else {
                let gain = 2.0f64.powf(-(a as f64) / 64.0);
                *slot = (gain * 16384.0).round() as i32;
            }
        }

        let mut ch_lvl = [0i32; 16];
        for (lvl, slot) in ch_lvl.iter_mut().enumerate() {
            *slot = if lvl == 15 {
                0
            } else {
                (256.0 * 10.0f64.powf(-(lvl as f64) * 3.0 / 20.0)).round() as i32
            };
        }

        Self { waves, att, ch_lvl }
    }

    #[inline(always)]
    fn eval_slot(&self, waveform: u8, phase10: u32, att10: u16) -> i32 {
        if att10 >= 1020 {
            return 0;
        }
        let w = i32::from(self.waves[usize::from(waveform & 7)][(phase10 & 0x3FF) as usize]);
        let g = self.att[usize::from(att10.min(ENV_MAX_ATT))];
        (w * g) >> 14
    }
}

/// Group configuration (`0..12`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Group {
    /// 2-bit group synchronization mode (`0`=4op, `1`=2x2op, `2`=FM+PCM, `3`=PCM).
    pub sync: u8,
    /// PCM FM modulation flag (`bit 7` of group control register).
    pub pfm: bool,
}

/// Single FM operator slot state (`0..48`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// Key-on latch.
    pub key_on: bool,
    /// External output enable flag.
    pub ext_en: bool,
    /// External output routing (`0..=7`).
    pub ext_out: u8,
    /// LFO frequency register (`0..=255`).
    pub lfo_freq: u8,
    /// LFO waveform (`0`=tri, `1`=saw, `2`=square, `3`=alt).
    pub lfo_wave: u8,
    /// Pitch Modulation Sensitivity (`0..=7`).
    pub pms: u8,
    /// Amplitude Modulation Sensitivity (`0..=3`).
    pub ams: u8,
    /// 24-bit LFO phase accumulator.
    pub lfo_phase: u32,
    /// Detune (`0..=7`).
    pub dt: u8,
    /// Frequency multiple (`0..=15`; `0` = 0.5x).
    pub mul: u8,
    /// Total level attenuation (`0..=127`; `0` = loudest).
    pub tl: u8,
    /// Key scale (`0..=7`).
    pub ks: u8,
    /// Attack Rate (`0..=31`).
    pub ar: u8,
    /// Decay 1 Rate (`0..=31`).
    pub d1r: u8,
    /// Decay 2 Rate (`0..=31`).
    pub d2r: u8,
    /// Decay 1 / Sustain Level (`0..=15`).
    pub d1l: u8,
    /// Release Rate (`0..=15`).
    pub rr: u8,
    /// 12-bit F-Number (`0..=4095`).
    pub fns: u16,
    /// 4-bit octave Block (`0..=15`, signed `-8..=+7` in low-octave modes or `0..=7`).
    pub block: u8,
    /// Operator feedback (`0..=7`).
    pub feedback: u8,
    /// Waveform select (`0..=7`).
    pub waveform: u8,
    /// Accumulator saturation mode (`AccOn`).
    pub acc_on: bool,
    /// 4-bit FM algorithm (`0..=15`).
    pub algorithm: u8,
    /// 4-channel output attenuation levels (`[ch0, ch1, ch2, ch3]`, `0` = max, `15` = mute).
    pub ch_level: [u8; 4],
    /// 24-bit phase accumulator (top 10 bits index the 1024-entry wave table).
    pub phase: u32,
    /// Cached 24-bit phase increment per 44.1 kHz sample.
    pub phase_inc: u32,
    /// Envelope generator state.
    pub env_state: EnvState,
    /// 10-bit envelope attenuation (`0` = loudest, `1023` = silent).
    pub env_level: u16,
    /// Previous two outputs for feedback calculation.
    pub out_prev: [i32; 2],
    /// Saturating accumulator register for `AccOn`.
    pub acc_reg: i32,
}

impl Default for Slot {
    fn default() -> Self {
        Self {
            key_on: false,
            ext_en: false,
            ext_out: 0,
            lfo_freq: 0,
            lfo_wave: 0,
            pms: 0,
            ams: 0,
            lfo_phase: 0,
            dt: 0,
            mul: 1,
            tl: 127,
            ks: 0,
            ar: 0,
            d1r: 0,
            d2r: 0,
            d1l: 0,
            rr: 15,
            fns: 0,
            block: 0,
            feedback: 0,
            waveform: 0,
            acc_on: false,
            algorithm: 0,
            ch_level: [0, 0, 15, 15],
            phase: 0,
            phase_inc: 0,
            env_state: EnvState::Off,
            env_level: ENV_MAX_ATT,
            out_prev: [0; 2],
            acc_reg: 0,
        }
    }
}

impl Slot {
    /// Recomputes 24-bit phase increment per 44.1 kHz sample from `fns`, `block`, `dt`, `mul`.
    fn recompute_phase_inc(&mut self) {
        // Yamaha OPX 12-bit FNS + 3-bit block on a 24-bit phase accumulator at 44,100 Hz:
        // freq = Fs * FNS * 2^(block - 1) / 2^21  =>  inc24 = (FNS << block) << 2.
        let oct = self.block & 7;
        let base = (u32::from(self.fns & 0x0FFF) << oct) << 2;
        let dt_mag = u32::from(self.dt & 3) * (1u32 << oct.min(5));
        let detuned =
            if (self.dt & 4) != 0 { base.wrapping_sub(dt_mag) } else { base.wrapping_add(dt_mag) };
        let mul = u32::from(self.mul & 0x0F);
        self.phase_inc = if mul == 0 { detuned >> 1 } else { detuned.wrapping_mul(mul) };
    }

    /// Triggers key-on / key-off transitions.
    fn set_key(&mut self, on: bool) {
        if on && !self.key_on {
            self.key_on = true;
            self.phase = 0;
            self.acc_reg = 0;
            if self.ar >= 31 {
                self.env_level = 0;
                self.env_state = EnvState::Decay1;
            } else {
                self.env_level = ENV_MAX_ATT;
                self.env_state = EnvState::Attack;
            }
        } else if !on && self.key_on {
            self.key_on = false;
            if self.env_state != EnvState::Off {
                self.env_state = EnvState::Release;
            }
        }
    }

    /// Advances the slot's LFO and returns `(pm_offset, am_attenuation)`.
    #[inline]
    fn step_lfo(&mut self) -> (i32, u16) {
        if self.pms == 0 && self.ams == 0 {
            return (0, 0);
        }
        let step = (u32::from(self.lfo_freq) + 1) << 8;
        self.lfo_phase = self.lfo_phase.wrapping_add(step) & 0x00FF_FFFF;
        let top = (self.lfo_phase >> 16) as i32; // 0..=255

        let signed_wave: i32 = match self.lfo_wave & 3 {
            0 => {
                // Triangle (-64..=+64)
                if top < 64 {
                    top
                } else if top < 192 {
                    128 - top
                } else {
                    top - 256
                }
            }
            1 => (top >> 1) - 64, // Sawtooth
            2 => {
                if top < 128 { 64 } else { -64 } // Square
            }
            _ => {
                if (top & 64) == 0 {
                    64
                } else {
                    -64
                }
            }
        };
        let unipolar: u16 = ((signed_wave + 64).clamp(0, 128)) as u16;

        let pm = if self.pms == 0 { 0 } else { (signed_wave * (1 << (self.pms.min(7) - 1))) >> 4 };
        let am = match self.ams & 3 {
            1 => unipolar >> 2,
            2 => unipolar >> 1,
            3 => unipolar,
            _ => 0,
        };
        (pm, am)
    }

    /// Steps the ADSR envelope generator by one 44.1 kHz sample.
    #[inline]
    fn step_eg(&mut self, eg_clock: u32) {
        if self.env_state == EnvState::Off {
            return;
        }
        let keycode = ((self.block & 7) << 2) | (((self.fns >> 10) as u8) & 3);
        let ksr = keycode >> (3u8.saturating_sub(self.ks.min(3)));
        let raw_rate = match self.env_state {
            EnvState::Attack => self.ar * 2,
            EnvState::Decay1 => self.d1r * 2,
            EnvState::Decay2 => self.d2r * 2,
            EnvState::Release => self.rr * 4 + 2,
            EnvState::Off => 0,
        };
        if raw_rate == 0 {
            if self.env_state == EnvState::Decay1 && self.d1l == 0 {
                self.env_state = EnvState::Decay2;
            }
            return;
        }
        let eff_rate = raw_rate.saturating_add(ksr).min(63);
        let shift = u32::from(12u8.saturating_sub(eff_rate >> 2));
        if shift > 0 && (eg_clock & ((1u32 << shift) - 1)) != 0 {
            return;
        }
        let step: u16 = if eff_rate >= 60 {
            16
        } else if eff_rate >= 52 {
            1u16 << ((eff_rate - 48) >> 2)
        } else {
            1
        };

        match self.env_state {
            EnvState::Attack => {
                if eff_rate >= 62 {
                    self.env_level = 0;
                } else {
                    let delta = ((u32::from(self.env_level) * u32::from(step)) >> 4) + 1;
                    self.env_level = self.env_level.saturating_sub(delta as u16);
                }
                if self.env_level == 0 {
                    self.env_state = EnvState::Decay1;
                }
            }
            EnvState::Decay1 => {
                let target = if self.d1l == 15 { ENV_MAX_ATT } else { u16::from(self.d1l) << 6 };
                self.env_level = self.env_level.saturating_add(step).min(ENV_MAX_ATT);
                if self.env_level >= target {
                    self.env_state = EnvState::Decay2;
                }
            }
            EnvState::Decay2 | EnvState::Release => {
                self.env_level = self.env_level.saturating_add(step).min(ENV_MAX_ATT);
                if self.env_level >= ENV_MAX_ATT {
                    self.env_state = EnvState::Off;
                }
            }
            EnvState::Off => {}
        }
    }

    /// Evaluates the operator sample with phase modulation `phase_mod` and AM attenuation `am`.
    #[inline]
    fn eval(&mut self, tables: &OpxTables, phase_mod: i32, am: u16) -> i32 {
        let att = self.env_level.saturating_add(u16::from(self.tl) << 3).saturating_add(am);
        let p10 = ((self.phase >> 14) as i32).wrapping_add(phase_mod) as u32;
        let raw = tables.eval_slot(self.waveform, p10, att);
        if self.acc_on {
            self.acc_reg = (self.acc_reg + raw).clamp(-8192, 8191);
            self.acc_reg
        } else {
            raw
        }
    }
}

/// PCM voice parameters for one of the 12 groups (`0..12`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PcmVoice {
    /// 23-bit sample start address in external wave ROM (bytes for 8-bit, sample index for 12-bit).
    pub start_addr: u32,
    /// 23-bit sample end offset (relative to start or absolute byte/sample offset).
    pub end_addr: u32,
    /// 23-bit loop offset.
    pub loop_addr: u32,
    /// True for packed 12-bit PCM, false for 8-bit signed PCM.
    pub is_12bit: bool,
    /// Loop enable.
    pub loop_en: bool,
    /// Bidirectional (alternate) loop enable.
    pub alt_loop: bool,
    /// Raw PCM control register (`0x90 + g`).
    pub ctrl: u8,
    /// 16.16 fixed-point playback position relative to `start_addr`.
    pub pos: u32,
    /// Current playback direction in bidirectional mode.
    pub reverse: bool,
    /// True while PCM voice is actively playing.
    pub active: bool,
    /// Optional PCM-bank F-number override.
    pub fns: u16,
    /// Optional PCM-bank block override.
    pub block: u8,
    /// True if PCM-bank pitch registers were explicitly written.
    pub has_own_pitch: bool,
}

impl PcmVoice {
    /// Fetches a decoded 16-bit signed PCM sample at `offset` samples from `start_addr`.
    #[inline]
    fn fetch_sample(&self, rom: &[u8], offset: u32) -> i32 {
        if rom.is_empty() {
            return 0;
        }
        let len = rom.len();
        let read_byte = |addr: u32| -> u8 {
            let a = addr as usize;
            rom[if a < len { a } else { a % len }]
        };
        if self.is_12bit {
            let pair_base = self.start_addr.wrapping_add((offset >> 1) * 3);
            if (offset & 1) == 0 {
                let b0 = read_byte(pair_base);
                let b1 = read_byte(pair_base.wrapping_add(1));
                let s = ((i16::from(b0 as i8)) << 8) | i16::from(b1 & 0xF0);
                i32::from(s)
            } else {
                let b1 = read_byte(pair_base.wrapping_add(1));
                let b2 = read_byte(pair_base.wrapping_add(2));
                let s = ((i16::from(b2 as i8)) << 8) | (i16::from(b1 & 0x0F) << 4);
                i32::from(s)
            }
        } else {
            let b = read_byte(self.start_addr.wrapping_add(offset));
            i32::from(b as i8) << 8
        }
    }

    /// Computes the 16.16 fixed-point step per 44.1 kHz sample from `(fns, block)` and `fs`.
    #[inline]
    fn step_for_pitch(fns: u16, block: u8, ctrl: u8) -> u32 {
        // Signed 4-bit octave (`-8..=+7`): block 0, fns 0x400 (1024) -> 1.0x (65536 = 44.1 kHz).
        let oct =
            if (block & 0x08) != 0 { ((block & 0x0F) | 0xF0) as i8 } else { (block & 0x07) as i8 };
        let base = u64::from(fns & 0x0FFF) << 6; // 1024 << 6 = 65536 = 1.0x
        let raw = if oct >= 0 { base << ((oct as u32) & 7) } else { base >> ((-oct) as u32) };
        let scaled = match ctrl & 0x03 {
            1 => raw >> 1,             // 22.05 kHz base
            2 => (raw * 47_555) >> 16, // 32.00 kHz base (32000 / 44100 * 65536)
            _ => raw,                  // 44.10 kHz base
        };
        scaled.min(u64::from(u32::MAX)) as u32
    }

    /// Advances the PCM voice by one sample and returns `(sample_14bit, hit_end)`.
    fn step(&mut self, rom: &[u8], fns: u16, block: u8) -> (i32, bool) {
        if !self.active {
            return (0, false);
        }
        let int_idx = self.pos >> PCM_FRAC_BITS;
        let frac = (self.pos & PCM_FRAC_MASK) as i32;
        let s0 = self.fetch_sample(rom, int_idx);
        let sample16 = if frac == 0 {
            s0
        } else {
            let next = if !self.reverse { int_idx + 1 } else { int_idx.saturating_sub(1) };
            let s1 = self.fetch_sample(rom, next);
            s0 + (((s1 - s0) * frac) >> PCM_FRAC_BITS)
        };

        let (p_fns, p_blk) = if self.has_own_pitch { (self.fns, self.block) } else { (fns, block) };
        let step = u64::from(Self::step_for_pitch(p_fns, p_blk, self.ctrl));
        let end_len = self.end_addr;
        let loop_off = self.loop_addr;
        let end_fp = u64::from(end_len) << PCM_FRAC_BITS;
        let loop_fp = u64::from(loop_off.min(end_len)) << PCM_FRAC_BITS;
        let cur = u64::from(self.pos);
        let mut hit_end = false;

        if !self.reverse {
            let next = cur + step;
            if end_fp > 0 && next >= end_fp {
                hit_end = true;
                if self.loop_en && loop_fp < end_fp {
                    if self.alt_loop {
                        self.reverse = true;
                        let over = next - end_fp;
                        self.pos = end_fp.saturating_sub(over).max(loop_fp) as u32;
                    } else {
                        let span = end_fp - loop_fp;
                        self.pos = (loop_fp + ((next - loop_fp) % span)) as u32;
                    }
                } else {
                    self.active = false;
                }
            } else {
                self.pos = next as u32;
            }
        } else if cur <= loop_fp + step {
            hit_end = true;
            if self.loop_en && self.alt_loop {
                self.reverse = false;
                let over = (loop_fp + step) - cur;
                self.pos = (loop_fp + over).min(end_fp) as u32;
            } else {
                self.active = false;
            }
        } else {
            self.pos = (cur - step) as u32;
        }

        // Scale 16-bit PCM down to 14-bit operator amplitude range (`-8192..=8191`).
        (sample16 >> 2, hit_end)
    }
}

/// Yamaha YMF271 (OPX) 12-group, 48-slot FM and PCM sound synthesizer.
#[derive(Clone)]
pub struct Ymf271 {
    /// Latched register addresses for the 7 address/data port pairs (`0..7`).
    pub addr_latch: [u8; 7],
    /// Status 1 flags (`bit 0 = Timer A`, `bit 1 = Timer B`).
    pub status: u8,
    /// PCM End flags for groups `0..=11` (bits `11..0`).
    pub pcm_end_flags: u16,
    /// Timer A 10-bit reload value.
    pub timer_a_reload: u16,
    /// Timer A countdown in native samples (`1..=1024`).
    pub timer_a_counter: u16,
    /// Timer B 8-bit reload value.
    pub timer_b_reload: u8,
    /// Timer B countdown in 16-sample ticks (`1..=256`).
    pub timer_b_counter: u16,
    /// Timer B sub-sample prescaler (`0..16`).
    pub timer_b_sub: u8,
    /// Timer control register (`0x13`).
    pub timer_ctrl: u8,
    /// 23-bit external memory read/write address (`0x14..=0x16`).
    pub ext_addr: u32,
    /// External memory read mode flag (`0x16` bit 7).
    pub ext_read: bool,
    /// Last data byte written to / read from external memory window (`0x17`).
    pub ext_data: u8,
    /// Global envelope generator clock counter.
    pub eg_clock: u32,
    /// 12 group configurations.
    pub groups: [Group; NUM_GROUPS],
    /// 48 FM operator slots (`group g` owns `g, g+12, g+24, g+36`).
    pub slots: [Slot; NUM_SLOTS],
    /// 12 PCM voice configurations (one per group).
    pub pcm: [PcmVoice; NUM_GROUPS],
    /// Precomputed waveform, attenuation, and pan lookup tables.
    tables: Arc<OpxTables>,
}

impl core::fmt::Debug for Ymf271 {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Ymf271")
            .field("status", &self.status)
            .field("pcm_end_flags", &self.pcm_end_flags)
            .field("timer_ctrl", &self.timer_ctrl)
            .field("ext_addr", &self.ext_addr)
            .finish_non_exhaustive()
    }
}

impl Default for Ymf271 {
    fn default() -> Self {
        Self::new()
    }
}

impl Ymf271 {
    /// Creates a freshly reset Yamaha YMF271 (OPX).
    #[must_use]
    pub fn new() -> Self {
        Self {
            addr_latch: [0; 7],
            status: 0,
            pcm_end_flags: 0,
            timer_a_reload: 0,
            timer_a_counter: 0,
            timer_b_reload: 0,
            timer_b_counter: 0,
            timer_b_sub: 0,
            timer_ctrl: 0,
            ext_addr: 0,
            ext_read: false,
            ext_data: 0,
            eg_clock: 0,
            groups: core::array::from_fn(|_| Group::default()),
            slots: core::array::from_fn(|_| Slot::default()),
            pcm: core::array::from_fn(|_| PcmVoice::default()),
            tables: Arc::new(OpxTables::build()),
        }
    }

    /// Resets all groups, slots, PCM voices, and timers to power-on state.
    pub fn reset(&mut self) {
        self.addr_latch = [0; 7];
        self.status = 0;
        self.pcm_end_flags = 0;
        self.timer_a_reload = 0;
        self.timer_a_counter = 0;
        self.timer_b_reload = 0;
        self.timer_b_counter = 0;
        self.timer_b_sub = 0;
        self.timer_ctrl = 0;
        self.ext_addr = 0;
        self.ext_read = false;
        self.ext_data = 0;
        self.eg_clock = 0;
        self.groups = core::array::from_fn(|_| Group::default());
        self.slots = core::array::from_fn(|_| Slot::default());
        self.pcm = core::array::from_fn(|_| PcmVoice::default());
    }

    /// Returns the native output sample rate (`44,100 Hz`).
    #[must_use]
    pub const fn sample_rate(&self) -> f64 {
        NATIVE_SAMPLE_RATE
    }

    /// Returns `true` if either Timer A or Timer B has an enabled, active IRQ pending.
    #[must_use]
    pub const fn irq_pending(&self) -> bool {
        ((self.status & status_bits::TIMER_A) != 0 && (self.timer_ctrl & 0x04) != 0)
            || ((self.status & status_bits::TIMER_B) != 0 && (self.timer_ctrl & 0x08) != 0)
    }

    /// Returns Status 1 (`BUSY = 0`, bit 1 = Timer B flag, bit 0 = Timer A flag).
    #[must_use]
    pub const fn status1(&self) -> u8 {
        self.status & (status_bits::TIMER_A | status_bits::TIMER_B)
    }

    /// Returns the 12-bit PCM end-of-sample flags (bits `11..0` for groups `11..0`).
    #[must_use]
    pub const fn pcm_end_flags(&self) -> u16 {
        self.pcm_end_flags & 0x0FFF
    }

    /// Reads a byte from the YMF271 host port interface (`offset & 0x0F`):
    /// - `0x00`: Status 1 (`BUSY = 0`, bit 1 = Timer B, bit 0 = Timer A)
    /// - `0x01`: Status 2 (PCM end flags `0..=7`)
    /// - `0x02`: Status 3 (PCM end flags `8..=11`, or external ROM read when `ext_read` is active)
    /// - `0x0D`: External ROM data read at `ext_addr` (auto-increments `ext_addr`)
    pub fn read(&mut self, offset: u8, rom: &[u8]) -> u8 {
        match offset & 0x0F {
            0x00 => self.status1(),
            0x01 => (self.pcm_end_flags & 0x00FF) as u8,
            0x02 => {
                if self.ext_read {
                    self.read_ext_mem(rom)
                } else {
                    ((self.pcm_end_flags >> 8) & 0x000F) as u8
                }
            }
            0x0D => self.read_ext_mem(rom),
            _ => 0,
        }
    }

    /// Reads one byte from `rom` at `ext_addr` and post-increments `ext_addr` (23-bit wrap).
    pub fn read_ext_mem(&mut self, rom: &[u8]) -> u8 {
        let byte = if rom.is_empty() {
            0
        } else {
            let a = self.ext_addr as usize;
            rom[if a < rom.len() { a } else { a % rom.len() }]
        };
        self.ext_data = byte;
        self.ext_addr = (self.ext_addr + 1) & 0x007F_FFFF;
        byte
    }

    /// Writes a byte to one of the YMF271 address/data port pairs (`0x00..=0x0D`):
    /// - `0x00` / `0x01`: Bank 0 (`FM1`: slots `0..=11`)
    /// - `0x02` / `0x03`: Bank 1 (`FM2`: slots `12..=23`)
    /// - `0x04` / `0x05`: Bank 2 (`FM3`: slots `24..=35`)
    /// - `0x06` / `0x07`: Bank 3 (`FM4`: slots `36..=47`)
    /// - `0x08` / `0x09`: Bank 4 (`PCM`: PCM slots `0..=11`)
    /// - `0x0C` / `0x0D`: Bank 6 (Timer / Group / External Memory control)
    ///
    /// A byte written to the external memory is lost, as on a board that has ROM there.
    pub fn write(&mut self, offset: u8, data: u8) {
        self.write_memory(offset, data);
    }

    /// [`Self::write`] for a board with external memory that can be written: returns the byte that
    /// goes there, and where.
    pub fn write_memory(&mut self, offset: u8, data: u8) -> Option<(u32, u8)> {
        let off = offset & 0x0F;
        if off >= 0x0E {
            return None;
        }
        let bank = usize::from(off >> 1);
        if (off & 1) == 0 {
            self.addr_latch[bank] = data;
            return None;
        }
        let reg = self.addr_latch[bank];
        let stored = (bank == 6 && reg == 0x17).then_some((self.ext_addr, data));
        match bank {
            0 => self.write_fm_bank(0, reg, data),
            1 => self.write_fm_bank(1, reg, data),
            2 => self.write_fm_bank(2, reg, data),
            3 => self.write_fm_bank(3, reg, data),
            4 => self.write_pcm_reg(reg, data),
            6 => self.write_timer_group(reg, data),
            _ => {}
        }
        stored
    }

    /// Whether a read of `offset` takes a byte from the external memory.
    #[must_use]
    pub fn reads_memory(&self, offset: u8) -> bool {
        offset & 15 == 2 && self.ext_read
    }

    /// Takes the next byte from the external memory.
    pub fn take_memory_byte(&mut self, read: impl Fn(u32) -> u8) -> u8 {
        self.ext_data = read(self.ext_addr);
        self.ext_addr = (self.ext_addr + 1) & 0x007F_FFFF;
        self.ext_data
    }

    fn write_timer_group(&mut self, reg: u8, data: u8) {
        match reg {
            0x00..=0x0E => {
                if let Some(g) = group_from_nibble(reg) {
                    self.groups[g].sync = data & 0x03;
                    self.groups[g].pfm = (data & 0x80) != 0;
                }
            }
            0x10 => {
                self.timer_a_reload = (self.timer_a_reload & 0x0003) | (u16::from(data) << 2);
            }
            0x11 => {
                self.timer_a_reload = (self.timer_a_reload & 0x03FC) | u16::from(data & 3);
            }
            0x12 => {
                self.timer_b_reload = data;
            }
            0x13 => {
                let prev = self.timer_ctrl;
                self.timer_ctrl = data;
                if (data & 0x10) != 0 {
                    self.status &= !status_bits::TIMER_A;
                }
                if (data & 0x20) != 0 {
                    self.status &= !status_bits::TIMER_B;
                }
                if (data & 0x01) != 0 && (prev & 0x01) == 0 {
                    self.timer_a_counter = 1024 - self.timer_a_reload;
                }
                if (data & 0x02) != 0 && (prev & 0x02) == 0 {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    self.timer_b_sub = 0;
                }
            }
            0x14 => {
                self.ext_addr = (self.ext_addr & 0x007F_FF00) | u32::from(data);
            }
            0x15 => {
                self.ext_addr = (self.ext_addr & 0x007F_00FF) | (u32::from(data) << 8);
            }
            0x16 => {
                self.ext_read = (data & 0x80) != 0;
                self.ext_addr = (self.ext_addr & 0x0000_FFFF) | (u32::from(data & 0x7F) << 16);
            }
            0x17 => {
                self.ext_data = data;
                self.ext_addr = (self.ext_addr + 1) & 0x007F_FFFF;
            }
            _ => {}
        }
    }

    fn write_fm_bank(&mut self, op_bank: usize, reg: u8, data: u8) {
        let Some(g) = group_from_nibble(reg & 0x0F) else {
            return;
        };
        let slot_idx = op_bank * NUM_GROUPS + g;
        let param = reg & 0xF0;

        if param == 0x00 {
            let on = (data & 0x01) != 0;
            let sync = GroupSync::from_bits(self.groups[g].sync);
            let slot = &mut self.slots[slot_idx];
            let was_on = slot.key_on;
            slot.ext_en = (data & 0x02) != 0;
            slot.ext_out = (data >> 2) & 0x07;
            slot.set_key(on);

            // Key-on synchronization per group mode:
            // - Fm4Op: FM1 key-on broadcasts to FM2..FM4 and propagates pitch/pan.
            // - Fm2x2Op: FM1 broadcasts to FM2; FM3 broadcasts to FM4.
            // - FmPcmHybrid: FM1 triggers PCM voice (for PCM-capable groups 0, 4, 8) + FM2..FM3.
            // - Pcm (4xPCM): each of FM1..FM4 independently triggers its own PCM voice on groups 0, 4, 8.
            match sync {
                GroupSync::Fm4Op => {
                    if op_bank == 0 {
                        let (fns, blk, ch_lvl) = (
                            self.slots[slot_idx].fns,
                            self.slots[slot_idx].block,
                            self.slots[slot_idx].ch_level,
                        );
                        for k in 1..4 {
                            let dst = &mut self.slots[k * NUM_GROUPS + g];
                            dst.fns = fns;
                            dst.block = blk;
                            dst.ch_level = ch_lvl;
                            dst.recompute_phase_inc();
                            dst.set_key(on);
                        }
                    }
                }
                GroupSync::Fm2x2Op => {
                    if op_bank == 0 || op_bank == 2 {
                        let (fns, blk, ch_lvl) = (
                            self.slots[slot_idx].fns,
                            self.slots[slot_idx].block,
                            self.slots[slot_idx].ch_level,
                        );
                        let dst = &mut self.slots[(op_bank + 1) * NUM_GROUPS + g];
                        dst.fns = fns;
                        dst.block = blk;
                        dst.ch_level = ch_lvl;
                        dst.recompute_phase_inc();
                        dst.set_key(on);
                    }
                }
                GroupSync::FmPcmHybrid => {
                    if op_bank == 0 {
                        self.slots[NUM_GROUPS + g].set_key(on);
                        self.slots[2 * NUM_GROUPS + g].set_key(on);
                        if g % 4 == 0 && on && !was_on {
                            self.trigger_pcm(g / 4);
                        }
                    }
                }
                GroupSync::Pcm => {
                    if g % 4 == 0 && on && !was_on {
                        self.trigger_pcm(op_bank * 3 + (g / 4));
                    }
                }
            }
            return;
        }

        let sync = GroupSync::from_bits(self.groups[g].sync);
        let slot = &mut self.slots[slot_idx];
        match param {
            0x10 => slot.lfo_freq = data,
            0x20 => {
                slot.lfo_wave = data & 0x03;
                slot.pms = (data >> 2) & 0x07;
                slot.ams = (data >> 5) & 0x03;
            }
            0x30 => {
                slot.dt = (data >> 4) & 0x07;
                slot.mul = data & 0x0F;
                slot.recompute_phase_inc();
            }
            0x40 => slot.tl = data & 0x7F,
            0x50 => {
                slot.ks = (data >> 5) & 0x07;
                slot.ar = data & 0x1F;
            }
            0x60 => slot.d1r = data & 0x1F,
            0x70 => slot.d2r = data & 0x1F,
            0x80 => {
                slot.d1l = (data >> 4) & 0x0F;
                slot.rr = data & 0x0F;
            }
            0x90 => {
                slot.fns = (slot.fns & 0x0F00) | u16::from(data);
                slot.recompute_phase_inc();
                let fns = slot.fns;
                if sync == GroupSync::Fm4Op && op_bank == 0 {
                    for k in 1..4 {
                        let dst = &mut self.slots[k * NUM_GROUPS + g];
                        dst.fns = fns;
                        dst.recompute_phase_inc();
                    }
                } else if sync == GroupSync::Fm2x2Op && (op_bank == 0 || op_bank == 2) {
                    let dst = &mut self.slots[(op_bank + 1) * NUM_GROUPS + g];
                    dst.fns = fns;
                    dst.recompute_phase_inc();
                }
            }
            0xA0 => {
                slot.block = (data >> 4) & 0x0F;
                slot.fns = (slot.fns & 0x00FF) | (u16::from(data & 0x0F) << 8);
                slot.recompute_phase_inc();
                let (fns, blk) = (slot.fns, slot.block);
                if sync == GroupSync::Fm4Op && op_bank == 0 {
                    for k in 1..4 {
                        let dst = &mut self.slots[k * NUM_GROUPS + g];
                        dst.fns = fns;
                        dst.block = blk;
                        dst.recompute_phase_inc();
                    }
                } else if sync == GroupSync::Fm2x2Op && (op_bank == 0 || op_bank == 2) {
                    let dst = &mut self.slots[(op_bank + 1) * NUM_GROUPS + g];
                    dst.fns = fns;
                    dst.block = blk;
                    dst.recompute_phase_inc();
                }
            }
            0xB0 => {
                slot.acc_on = (data & 0x80) != 0;
                slot.feedback = (data >> 4) & 0x07;
                slot.waveform = data & 0x07;
            }
            0xC0 => {
                slot.algorithm = data & 0x0F;
            }
            0xD0 => {
                slot.ch_level[0] = data & 0x0F;
                slot.ch_level[1] = (data >> 4) & 0x0F;
                let (c0, c1) = (slot.ch_level[0], slot.ch_level[1]);
                if sync == GroupSync::Fm4Op && op_bank == 0 {
                    for k in 1..4 {
                        self.slots[k * NUM_GROUPS + g].ch_level[0] = c0;
                        self.slots[k * NUM_GROUPS + g].ch_level[1] = c1;
                    }
                } else if sync == GroupSync::Fm2x2Op && (op_bank == 0 || op_bank == 2) {
                    self.slots[(op_bank + 1) * NUM_GROUPS + g].ch_level[0] = c0;
                    self.slots[(op_bank + 1) * NUM_GROUPS + g].ch_level[1] = c1;
                }
            }
            0xE0 => {
                slot.ch_level[2] = data & 0x0F;
                slot.ch_level[3] = (data >> 4) & 0x0F;
                let (c2, c3) = (slot.ch_level[2], slot.ch_level[3]);
                if sync == GroupSync::Fm4Op && op_bank == 0 {
                    for k in 1..4 {
                        self.slots[k * NUM_GROUPS + g].ch_level[2] = c2;
                        self.slots[k * NUM_GROUPS + g].ch_level[3] = c3;
                    }
                } else if sync == GroupSync::Fm2x2Op && (op_bank == 0 || op_bank == 2) {
                    self.slots[(op_bank + 1) * NUM_GROUPS + g].ch_level[2] = c2;
                    self.slots[(op_bank + 1) * NUM_GROUPS + g].ch_level[3] = c3;
                }
            }
            _ => {}
        }
    }

    fn write_pcm_reg(&mut self, reg: u8, data: u8) {
        let Some(p_idx) = group_from_nibble(reg & 0x0F) else {
            return;
        };
        let p = &mut self.pcm[p_idx];
        match reg & 0xF0 {
            0x00 => p.start_addr = (p.start_addr & 0x007F_FF00) | u32::from(data),
            0x10 => p.start_addr = (p.start_addr & 0x007F_00FF) | (u32::from(data) << 8),
            0x20 => p.start_addr = (p.start_addr & 0x0000_FFFF) | (u32::from(data & 0x7F) << 16),
            0x30 => p.end_addr = (p.end_addr & 0x007F_FF00) | u32::from(data),
            0x40 => p.end_addr = (p.end_addr & 0x007F_00FF) | (u32::from(data) << 8),
            0x50 => p.end_addr = (p.end_addr & 0x0000_FFFF) | (u32::from(data & 0x7F) << 16),
            0x60 => p.loop_addr = (p.loop_addr & 0x007F_FF00) | u32::from(data),
            0x70 => p.loop_addr = (p.loop_addr & 0x007F_00FF) | (u32::from(data) << 8),
            0x80 => {
                p.alt_loop = (data & 0x80) != 0;
                p.loop_addr = (p.loop_addr & 0x0000_FFFF) | (u32::from(data & 0x7F) << 16);
            }
            0x90 => {
                p.ctrl = data;
                p.is_12bit = (data & 0x04) != 0;
                p.loop_en = true;
            }
            0xA0 => {
                p.fns = (p.fns & 0x0F00) | u16::from(data);
                p.has_own_pitch = true;
            }
            0xB0 => {
                p.block = (data >> 4) & 0x0F;
                p.fns = (p.fns & 0x00FF) | (u16::from(data & 0x0F) << 8);
                p.has_own_pitch = true;
            }
            _ => {}
        }
    }

    fn trigger_pcm(&mut self, p_idx: usize) {
        let p = &mut self.pcm[p_idx];
        p.pos = 0;
        p.reverse = false;
        p.active = true;
        p.loop_en = p.loop_addr < p.end_addr;
        self.pcm_end_flags &= !(1u16 << p_idx);
    }

    /// Advances Timers A and B by one native 44,100 Hz sample tick.
    pub fn step_timers(&mut self) {
        if (self.timer_ctrl & 0x01) != 0 {
            if self.timer_a_counter <= 1 {
                self.timer_a_counter = 1024 - self.timer_a_reload;
                self.status |= status_bits::TIMER_A;
            } else {
                self.timer_a_counter -= 1;
            }
        }
        if (self.timer_ctrl & 0x02) != 0 {
            self.timer_b_sub += 1;
            if self.timer_b_sub >= 16 {
                self.timer_b_sub = 0;
                if self.timer_b_counter <= 1 {
                    self.timer_b_counter = 256 - u16::from(self.timer_b_reload);
                    self.status |= status_bits::TIMER_B;
                } else {
                    self.timer_b_counter -= 1;
                }
            }
        }
    }

    /// Accumulates a 14-bit sample into the 4 output buses using `ch_level[0..4]`.
    #[inline(always)]
    fn mix_into_bus(bus: &mut [i32; 4], sample: i32, ch_level: &[u8; 4], ch_lvl_lut: &[i32; 16]) {
        for c in 0..4 {
            let gain = ch_lvl_lut[usize::from(ch_level[c] & 0x0F)];
            if gain > 0 {
                bus[c] += (sample * gain) >> 8;
            }
        }
    }

    /// Advances all 12 groups (48 slots + 12 PCM voices) and both timers by one native 44,100 Hz
    /// sample, returning the 4 output bus channels `[ch0, ch1, ch2, ch3]`.
    ///
    /// Performs zero heap allocations.
    pub fn step_channels(&mut self, rom: &[u8]) -> [i16; 4] {
        self.step_timers();
        self.eg_clock = self.eg_clock.wrapping_add(1);
        let eg_clock = self.eg_clock;
        let tables = Arc::clone(&self.tables);
        let mut bus = [0i32; 4];

        for g in 0..NUM_GROUPS {
            let sync = GroupSync::from_bits(self.groups[g].sync);
            let pfm = self.groups[g].pfm;
            let idx = [g, g + NUM_GROUPS, g + 2 * NUM_GROUPS, g + 3 * NUM_GROUPS];

            // Advance phase, LFO, and envelope for all 4 slots in this group.
            let mut pm = [0i32; 4];
            let mut am = [0u16; 4];
            for k in 0..4 {
                let s = &mut self.slots[idx[k]];
                let (p, a) = s.step_lfo();
                pm[k] = p;
                am[k] = a;
                s.phase = s.phase.wrapping_add(s.phase_inc) & 0x00FF_FFFF;
                s.step_eg(eg_clock);
            }

            // Compute Op1 feedback modulation.
            let fb_mod = {
                let s0 = &self.slots[idx[0]];
                if s0.feedback == 0 {
                    0
                } else {
                    (s0.out_prev[0] + s0.out_prev[1]) >> (10 - s0.feedback)
                }
            };

            match sync {
                GroupSync::Fm4Op => {
                    let alg = self.slots[idx[0]].algorithm & 0x0F;
                    let o0 = self.slots[idx[0]].eval(&tables, fb_mod + pm[0], am[0]);
                    self.slots[idx[0]].out_prev[1] = self.slots[idx[0]].out_prev[0];
                    self.slots[idx[0]].out_prev[0] = o0;

                    let m0 = o0 >> 1;
                    let (o1, o2, o3, carriers_mask) = match alg {
                        0 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, (o1 >> 1) + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, (o2 >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1000u8)
                        }
                        1 => {
                            let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                            let o2 =
                                self.slots[idx[2]].eval(&tables, ((o0 + o1) >> 1) + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, (o2 >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1000)
                        }
                        2 => {
                            let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, (o1 >> 1) + pm[2], am[2]);
                            let o3 =
                                self.slots[idx[3]].eval(&tables, ((o0 + o2) >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1000)
                        }
                        3 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, pm[2], am[2]);
                            let o3 =
                                self.slots[idx[3]].eval(&tables, ((o1 + o2) >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1000)
                        }
                        4 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, (o2 >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1010)
                        }
                        5 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, m0 + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, m0 + pm[3], am[3]);
                            (o1, o2, o3, 0b1110)
                        }
                        6 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, pm[3], am[3]);
                            (o1, o2, o3, 0b1110)
                        }
                        7 | 15 => {
                            let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, pm[3], am[3]);
                            (o1, o2, o3, 0b1111)
                        }
                        8 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, (o1 >> 1) + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, (o1 >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1100)
                        }
                        9 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, (o1 >> 1) + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, pm[3], am[3]);
                            (o1, o2, o3, 0b1100)
                        }
                        10 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, m0 + pm[2], am[2]);
                            let o3 =
                                self.slots[idx[3]].eval(&tables, ((o1 + o2) >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1000)
                        }
                        11 => {
                            let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                            let o2 =
                                self.slots[idx[2]].eval(&tables, ((o0 + o1) >> 1) + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, pm[3], am[3]);
                            (o1, o2, o3, 0b1100)
                        }
                        12 => {
                            let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, m0 + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, (o1 >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1100)
                        }
                        13 => {
                            let o1 = self.slots[idx[1]].eval(&tables, m0 + pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, m0 + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, pm[3], am[3]);
                            (o1, o2, o3, 0b1110)
                        }
                        14 => {
                            let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                            let o2 = self.slots[idx[2]].eval(&tables, (o1 >> 1) + pm[2], am[2]);
                            let o3 = self.slots[idx[3]].eval(&tables, (o2 >> 1) + pm[3], am[3]);
                            (o1, o2, o3, 0b1001)
                        }
                        _ => unreachable!(),
                    };
                    let outs = [o0, o1, o2, o3];
                    for k in 0..4 {
                        if (carriers_mask & (1 << k)) != 0 {
                            Self::mix_into_bus(
                                &mut bus,
                                outs[k],
                                &self.slots[idx[k]].ch_level,
                                &tables.ch_lvl,
                            );
                        }
                    }
                }
                GroupSync::Fm2x2Op => {
                    // Pair A: slots 0 & 1; Pair B: slots 2 & 3.
                    let alg_a = self.slots[idx[0]].algorithm & 1;
                    let o0 = self.slots[idx[0]].eval(&tables, fb_mod + pm[0], am[0]);
                    self.slots[idx[0]].out_prev[1] = self.slots[idx[0]].out_prev[0];
                    self.slots[idx[0]].out_prev[0] = o0;
                    if alg_a == 0 {
                        let o1 = self.slots[idx[1]].eval(&tables, (o0 >> 1) + pm[1], am[1]);
                        Self::mix_into_bus(
                            &mut bus,
                            o1,
                            &self.slots[idx[1]].ch_level,
                            &tables.ch_lvl,
                        );
                    } else {
                        let o1 = self.slots[idx[1]].eval(&tables, pm[1], am[1]);
                        Self::mix_into_bus(
                            &mut bus,
                            o0,
                            &self.slots[idx[0]].ch_level,
                            &tables.ch_lvl,
                        );
                        Self::mix_into_bus(
                            &mut bus,
                            o1,
                            &self.slots[idx[1]].ch_level,
                            &tables.ch_lvl,
                        );
                    }

                    let alg_b = self.slots[idx[2]].algorithm & 1;
                    let fb_b = {
                        let s2 = &self.slots[idx[2]];
                        if s2.feedback == 0 {
                            0
                        } else {
                            (s2.out_prev[0] + s2.out_prev[1]) >> (10 - s2.feedback)
                        }
                    };
                    let o2 = self.slots[idx[2]].eval(&tables, fb_b + pm[2], am[2]);
                    self.slots[idx[2]].out_prev[1] = self.slots[idx[2]].out_prev[0];
                    self.slots[idx[2]].out_prev[0] = o2;
                    if alg_b == 0 {
                        let o3 = self.slots[idx[3]].eval(&tables, (o2 >> 1) + pm[3], am[3]);
                        Self::mix_into_bus(
                            &mut bus,
                            o3,
                            &self.slots[idx[3]].ch_level,
                            &tables.ch_lvl,
                        );
                    } else {
                        let o3 = self.slots[idx[3]].eval(&tables, pm[3], am[3]);
                        Self::mix_into_bus(
                            &mut bus,
                            o2,
                            &self.slots[idx[2]].ch_level,
                            &tables.ch_lvl,
                        );
                        Self::mix_into_bus(
                            &mut bus,
                            o3,
                            &self.slots[idx[3]].ch_level,
                            &tables.ch_lvl,
                        );
                    }
                }
                GroupSync::FmPcmHybrid => {
                    // PCM voice plus 2-op/3-op FM; if `pfm` is set, PCM output modulates FM slot 1.
                    let pcm_scaled = if g % 4 == 0 {
                        let p_idx = g / 4;
                        let (fns0, blk0) = (self.slots[idx[0]].fns, self.slots[idx[0]].block);
                        let (pcm_raw, hit_end) = self.pcm[p_idx].step(rom, fns0, blk0);
                        if hit_end {
                            self.pcm_end_flags |= 1u16 << p_idx;
                        }
                        let att0 = self.slots[idx[0]]
                            .env_level
                            .saturating_add(u16::from(self.slots[idx[0]].tl) << 3)
                            .saturating_add(am[0])
                            .min(ENV_MAX_ATT);
                        (pcm_raw * tables.att[usize::from(att0)]) >> 14
                    } else {
                        0
                    };

                    let mod_in = if pfm { pcm_scaled >> 1 } else { 0 };
                    let o1 = self.slots[idx[1]].eval(&tables, mod_in + pm[1], am[1]);
                    let o2 = self.slots[idx[2]].eval(&tables, (o1 >> 1) + pm[2], am[2]);
                    if !pfm && g % 4 == 0 {
                        Self::mix_into_bus(
                            &mut bus,
                            pcm_scaled,
                            &self.slots[idx[0]].ch_level,
                            &tables.ch_lvl,
                        );
                    }
                    Self::mix_into_bus(&mut bus, o2, &self.slots[idx[2]].ch_level, &tables.ch_lvl);
                }
                GroupSync::Pcm => {
                    if g % 4 == 0 {
                        let pcm_col = g / 4;
                        for op_bank in 0..4 {
                            let s_idx = idx[op_bank];
                            let p_idx = op_bank * 3 + pcm_col;
                            if self.slots[s_idx].env_state == EnvState::Off {
                                self.pcm[p_idx].active = false;
                                continue;
                            }
                            let (fns, blk) = (self.slots[s_idx].fns, self.slots[s_idx].block);
                            let (pcm_raw, hit_end) = self.pcm[p_idx].step(rom, fns, blk);
                            if hit_end {
                                self.pcm_end_flags |= 1u16 << p_idx;
                            }
                            let att = self.slots[s_idx]
                                .env_level
                                .saturating_add(u16::from(self.slots[s_idx].tl) << 3)
                                .saturating_add(am[op_bank])
                                .min(ENV_MAX_ATT);
                            let pcm_scaled = (pcm_raw * tables.att[usize::from(att)]) >> 14;
                            Self::mix_into_bus(
                                &mut bus,
                                pcm_scaled,
                                &self.slots[s_idx].ch_level,
                                &tables.ch_lvl,
                            );
                        }
                    }
                }
            }
        }

        [
            (bus[0] >> 1).clamp(-32768, 32767) as i16,
            (bus[1] >> 1).clamp(-32768, 32767) as i16,
            (bus[2] >> 1).clamp(-32768, 32767) as i16,
            (bus[3] >> 1).clamp(-32768, 32767) as i16,
        ]
    }

    /// Advances the YMF271 by one native 44,100 Hz sample and returns stereo `(left, right)`
    /// by summing `(ch0 + ch2)` to left and `(ch1 + ch3)` to right.
    ///
    /// Performs zero heap allocations.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        let ch = self.step_channels(rom);
        let l = (i32::from(ch[0]) + i32::from(ch[2])).clamp(-32768, 32767) as i16;
        let r = (i32::from(ch[1]) + i32::from(ch[3])).clamp(-32768, 32767) as i16;
        (l, r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    fn write_bank(chip: &mut Ymf271, port_addr: u8, reg: u8, val: u8) {
        chip.write(port_addr, reg);
        chip.write(port_addr + 1, val);
    }

    #[test]
    fn timers_fire_irq_and_clear_via_timer_ctrl() {
        let mut chip = Ymf271::new();
        assert!(!chip.irq_pending());
        assert_eq!(chip.read(0x00, &[]), 0x00);

        // Timer A: reload = 1020 -> expires after 4 native samples.
        write_bank(&mut chip, 0x0C, 0x10, (1020 >> 2) as u8);
        write_bank(&mut chip, 0x0C, 0x11, (1020 & 3) as u8);
        // Timer B: reload = 255 -> expires after 16 native samples.
        write_bank(&mut chip, 0x0C, 0x12, 255);
        // Load & Enable both timers WITHOUT IRQ enable (0x03): status flags must still latch.
        write_bank(&mut chip, 0x0C, 0x13, 0x03);
        for _ in 0..4 {
            chip.step_sample(&[]);
        }
        assert_eq!(chip.status1(), status_bits::TIMER_A);
        assert!(!chip.irq_pending());

        // Reset flags and enable both timers + IRQ enable (bits 3..0 = 0x0F).
        write_bank(&mut chip, 0x0C, 0x13, 0x30);
        assert_eq!(chip.status1(), 0);
        write_bank(&mut chip, 0x0C, 0x13, 0x0F);

        for _ in 0..3 {
            chip.step_sample(&[]);
            assert_eq!(chip.status1(), 0);
        }
        chip.step_sample(&[]);
        assert_eq!(chip.status1(), status_bits::TIMER_A);
        assert!(chip.irq_pending());

        for _ in 0..12 {
            chip.step_sample(&[]);
        }
        assert_eq!(chip.status1(), status_bits::TIMER_A | status_bits::TIMER_B);

        // Reset both flags via bits 4 and 5 of reg 0x13.
        write_bank(&mut chip, 0x0C, 0x13, 0x3F);
        assert_eq!(chip.status1(), 0);
        assert!(!chip.irq_pending());
    }

    #[test]
    fn four_op_fm_produces_pitched_stereo_audio_and_panning() {
        let mut chip = Ymf271::new();
        // Group 0: 4-op FM (sync = 0) via Timer/Group bank (ports 0x0C/0x0D).
        write_bank(&mut chip, 0x0C, 0x00, 0x00);
        // Algorithm 7 (all 4 carriers) on FM1 slot 0 (ports 0x00/0x01);
        // pitch & pan written to FM1 propagate to FM2..FM4.
        write_bank(&mut chip, 0x00, 0xC0, 0x07);
        write_bank(&mut chip, 0x00, 0x90, 0x00);
        write_bank(&mut chip, 0x00, 0xA0, 0x44); // block=4, fns_hi=4 -> fns=1024
        // Ch0 (Left) = 0 (loudest), Ch1 (Right) = 15 (muted), Ch2/Ch3 = 15 (muted).
        write_bank(&mut chip, 0x00, 0xD0, 0xF0);
        write_bank(&mut chip, 0x00, 0xE0, 0xFF);
        // Configure Op4 (FM4, ports 0x06/0x07), group 0: MUL=1, TL=0, AR=31, WF=0.
        write_bank(&mut chip, 0x06, 0x30, 0x01);
        write_bank(&mut chip, 0x06, 0x40, 0x00);
        write_bank(&mut chip, 0x06, 0x50, 0x1F);
        write_bank(&mut chip, 0x06, 0xB0, 0x00); // sine

        // Key on Group 0 via FM1 slot 0.
        write_bank(&mut chip, 0x00, 0x00, 0x01);

        let mut peak_l = 0i16;
        let mut peak_r = 0i16;
        for _ in 0..256 {
            let (l, r) = chip.step_sample(&[]);
            peak_l = peak_l.max(l.abs());
            peak_r = peak_r.max(r.abs());
        }
        assert!(peak_l > 2000, "expected strong left FM output, got {peak_l}");
        assert_eq!(peak_r, 0, "expected muted right output, got {peak_r}");
    }

    #[test]
    fn pcm_mode_8bit_and_12bit_with_end_flag_and_ext_rom_read() {
        let mut rom = vec![0u8; 0x100];
        // 8-bit sample at 0x20..0x28 (+96 constant).
        for b in &mut rom[0x20..0x28] {
            *b = 96u8;
        }
        // External memory read test bytes at 0x80..0x82.
        rom[0x80] = 0xAB;
        rom[0x81] = 0xCD;

        let mut chip = Ymf271::new();
        // Read external ROM via regs 0x14..0x16 (with bit 7 = read mode) and port 0x02 / 0x0D.
        write_bank(&mut chip, 0x0C, 0x14, 0x80);
        write_bank(&mut chip, 0x0C, 0x15, 0x00);
        write_bank(&mut chip, 0x0C, 0x16, 0x80);
        assert_eq!(chip.read(0x02, &rom), 0xAB);
        assert_eq!(chip.read(0x0D, &rom), 0xCD);

        // Configure Group 0 in 4xPCM mode (sync = 3), 8-bit one-shot at 0x20, length 8.
        write_bank(&mut chip, 0x0C, 0x00, 0x03);
        write_bank(&mut chip, 0x08, 0x00, 0x20); // start = 0x20
        write_bank(&mut chip, 0x08, 0x30, 0x08); // relative end = 8 samples
        write_bank(&mut chip, 0x08, 0x60, 0x08); // loop == end -> one-shot stop
        write_bank(&mut chip, 0x08, 0x90, 0x00); // 8-bit, 44.1 kHz
        // Slot 0 (FM1 group 0): TL=0, AR=31, center pan Ch0=0, Ch1=0, FNS=0x800, BLOCK=0 (1.0x).
        write_bank(&mut chip, 0x00, 0x40, 0x00);
        write_bank(&mut chip, 0x00, 0x50, 0x1F);
        write_bank(&mut chip, 0x00, 0x90, 0x00);
        write_bank(&mut chip, 0x00, 0xA0, 0x04); // block=0, fns=0x400 -> 1.0x
        write_bank(&mut chip, 0x00, 0xD0, 0x00);
        write_bank(&mut chip, 0x00, 0xE0, 0xFF);
        // Key On FM1 Group 0 (PCM voice 0).
        write_bank(&mut chip, 0x00, 0x00, 0x01);

        let mut peak = 0i16;
        for _ in 0..8 {
            let (l, r) = chip.step_sample(&rom);
            assert_eq!(l, r);
            peak = peak.max(l);
        }
        assert!(peak > 1500, "expected strong PCM sample, got {peak}");
        // PCM End flag bit 0 must now be set in Status 2 (port 0x01).
        assert_ne!(chip.read(0x01, &rom) & 0x01, 0);
        assert_eq!(chip.step_sample(&rom), (0, 0));

        // Verify independent 4th PCM slot in Group 0 (FM4 -> PCM reg nibble 0x0C, index 9).
        write_bank(&mut chip, 0x08, 0x0C, 0x20);
        write_bank(&mut chip, 0x08, 0x3C, 0x08);
        write_bank(&mut chip, 0x08, 0x6C, 0x08);
        write_bank(&mut chip, 0x08, 0x9C, 0x00);
        write_bank(&mut chip, 0x06, 0x40, 0x00);
        write_bank(&mut chip, 0x06, 0x50, 0x1F);
        write_bank(&mut chip, 0x06, 0x90, 0x00);
        write_bank(&mut chip, 0x06, 0xA0, 0x04);
        write_bank(&mut chip, 0x06, 0xD0, 0x00);
        write_bank(&mut chip, 0x06, 0xE0, 0xFF);
        write_bank(&mut chip, 0x06, 0x00, 0x01);
        let mut peak4 = 0i16;
        for _ in 0..8 {
            peak4 = peak4.max(chip.step_sample(&rom).0);
        }
        assert!(peak4 > 1500, "expected strong FM4 4xPCM sample, got {peak4}");
        assert_ne!(chip.pcm_end_flags() & (1 << 9), 0);
    }

    #[test]
    fn hybrid_pcm_fm_and_12bit_pcm_playback() {
        let mut rom = vec![0u8; 0x40];
        // Two 12-bit packed positive samples: b0=0x50, b1=0x48, b2=0x60.
        rom[0] = 0x50;
        rom[1] = 0x48;
        rom[2] = 0x60;
        rom[3] = 0x50;
        rom[4] = 0x48;
        rom[5] = 0x60;

        let mut chip = Ymf271::new();
        // Group 0: Hybrid FM+PCM (`sync = 2`), PFM = 0.
        write_bank(&mut chip, 0x0C, 0x00, 0x02);
        write_bank(&mut chip, 0x08, 0x00, 0x00); // start = 0
        write_bank(&mut chip, 0x08, 0x30, 0x04); // end = 4 samples
        write_bank(&mut chip, 0x08, 0x60, 0x00); // loop = 0
        write_bank(&mut chip, 0x08, 0x90, 0x04); // bit 2 = 12-bit
        write_bank(&mut chip, 0x00, 0x40, 0x00); // Slot 0 TL=0
        write_bank(&mut chip, 0x00, 0x50, 0x1F); // Slot 0 AR=31
        write_bank(&mut chip, 0x00, 0x90, 0x00);
        write_bank(&mut chip, 0x00, 0xA0, 0x04); // block=0, fns=0x400 -> 1.0x
        write_bank(&mut chip, 0x00, 0xD0, 0x00);
        write_bank(&mut chip, 0x00, 0xE0, 0xFF);
        write_bank(&mut chip, 0x00, 0x00, 0x01); // Key On

        let s0 = chip.step_sample(&rom).0;
        let s1 = chip.step_sample(&rom).0;
        assert!(s0 > 1000 && s1 > s0, "expected rising 12-bit samples: s0={s0}, s1={s1}");
    }

    #[test]
    fn state_roundtrip_preserves_synthesis_output() {
        let mut chip = Ymf271::new();
        write_bank(&mut chip, 0x0C, 0x00, 0x00);
        write_bank(&mut chip, 0x00, 0xC0, 0x00); // 4-op serial alg 0
        for bank_port in [0x00u8, 0x02, 0x04, 0x06] {
            write_bank(&mut chip, bank_port, 0x30, 0x12);
            write_bank(&mut chip, bank_port, 0x40, 0x10);
            write_bank(&mut chip, bank_port, 0x50, 0x1C);
            write_bank(&mut chip, bank_port, 0x90, 0x80);
            write_bank(&mut chip, bank_port, 0xA0, 0x32);
            write_bank(&mut chip, bank_port, 0xB0, 0x31); // feedback + half sine
            write_bank(&mut chip, bank_port, 0xD0, 0x00);
        }
        write_bank(&mut chip, 0x00, 0x00, 0x01);
        for _ in 0..30 {
            chip.step_sample(&[]);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Ymf271::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());

        for i in 0..32 {
            assert_eq!(chip.step_sample(&[]), restored.step_sample(&[]), "sample {i}");
        }
    }

    #[test]
    fn all_16_algorithms_2x2op_waveforms_and_bidirectional_pcm() {
        // Verify all 16 4-op FM algorithms produce audio without overflow or panic.
        for alg in 0..16u8 {
            let mut chip = Ymf271::new();
            write_bank(&mut chip, 0x0C, 0x00, 0x00);
            write_bank(&mut chip, 0x00, 0xC0, alg);
            for (idx, bank_port) in [0x00u8, 0x02, 0x04, 0x06].into_iter().enumerate() {
                write_bank(&mut chip, bank_port, 0x30, 0x01);
                write_bank(&mut chip, bank_port, 0x40, 0x00);
                write_bank(&mut chip, bank_port, 0x50, 0x1F);
                write_bank(&mut chip, bank_port, 0x90, 0x00);
                write_bank(&mut chip, bank_port, 0xA0, 0x44);
                write_bank(&mut chip, bank_port, 0xB0, ((idx as u8) & 7) | 0x20);
                write_bank(&mut chip, bank_port, 0xD0, 0x00);
            }
            write_bank(&mut chip, 0x00, 0x00, 0x01);
            let mut peak = 0i16;
            for _ in 0..64 {
                peak = peak.max(chip.step_sample(&[]).0.abs());
            }
            assert!(peak > 500, "algorithm {alg} produced silent output: {peak}");
        }

        // Verify 2x2-op mode (`sync = 1`) and AccOn waveform distortion.
        let mut chip = Ymf271::new();
        write_bank(&mut chip, 0x0C, 0x00, 0x01);
        write_bank(&mut chip, 0x00, 0xC0, 0x01); // parallel 2-op pair A
        write_bank(&mut chip, 0x00, 0x30, 0x01);
        write_bank(&mut chip, 0x00, 0x40, 0x00);
        write_bank(&mut chip, 0x00, 0x50, 0x1F);
        write_bank(&mut chip, 0x00, 0xA0, 0x44);
        write_bank(&mut chip, 0x00, 0xB0, 0x86); // AccOn + square wave
        write_bank(&mut chip, 0x00, 0xD0, 0x00);
        write_bank(&mut chip, 0x00, 0x00, 0x01);
        let mut peak = 0i16;
        for _ in 0..32 {
            peak = peak.max(chip.step_sample(&[]).0.abs());
        }
        assert!(peak > 1000);

        // Verify bidirectional PCM looping flips direction cleanly.
        let rom: Vec<u8> = (0..16u8).map(|i| i * 6).collect();
        let mut chip = Ymf271::new();
        write_bank(&mut chip, 0x0C, 0x00, 0x03);
        write_bank(&mut chip, 0x08, 0x00, 0x00);
        write_bank(&mut chip, 0x08, 0x30, 0x08);
        write_bank(&mut chip, 0x08, 0x60, 0x00);
        write_bank(&mut chip, 0x08, 0x80, 0x80); // bit 7 = alt_loop
        write_bank(&mut chip, 0x08, 0x90, 0x00); // 8-bit
        write_bank(&mut chip, 0x00, 0x40, 0x00);
        write_bank(&mut chip, 0x00, 0x50, 0x1F);
        write_bank(&mut chip, 0x00, 0x90, 0x00);
        write_bank(&mut chip, 0x00, 0xA0, 0x04); // block=0, fns=0x400 -> 1.0x
        write_bank(&mut chip, 0x00, 0xD0, 0x00);
        write_bank(&mut chip, 0x00, 0x00, 0x01);
        let mut saw_rev = false;
        for _ in 0..20 {
            chip.step_sample(&rom);
            if chip.pcm[0].reverse {
                saw_rev = true;
            }
        }
        assert!(saw_rev && chip.pcm[0].active);
    }
}
