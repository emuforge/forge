//! Yamaha YMF278B (OPL4) FM and 24-channel wavetable audio synthesizer.
//!
//! Written clean-room from the Yamaha *YMF278B (OPL4) Application Manual*.
//!
//! # Architecture
//! - **FM section** (ports `0x00..=0x03`): delegates to [`forge_opl::Opl`] configured as
//!   [`OplVariant::Ymf262`] (OPL3: 18x 2-op / up to 6x 4-op pairs, 8 waveforms, stereo panning,
//!   rhythm mode, and Timer 1/2 with IRQ).
//! - **Wavetable PCM section** (ports `0x04..=0x05`, registers `0x00..=0xF9`): 24 independent
//!   voices reading 12-byte wave headers and 8-bit / 12-bit / 16-bit signed PCM samples from up
//!   to 4 MiB of external wave ROM/SRAM via [`WaveMemory`], with 10-bit F-number + 4-bit signed
//!   octave pitch stepping, linear interpolation, ADSR + damp + pseudo-reverb envelope, per-voice
//!   LFO vibrato/tremolo, 7-bit total level with optional level-direct smoothing, 4-bit stereo
//!   panpot, external memory read/write ports (`0x02..=0x06`), and FM/PCM mix attenuation
//!   (`0xF8`/`0xF9`).
//! - **Clocks:** the PCM section makes a sample in 768 master clocks and the FM section in 684
//!   ([`CLOCKS_PER_FM_SAMPLE`]), as the manual's timer steps of 80.8 us and 323.1 us (4 and 16 FM
//!   samples) give; the FM sound is brought to the PCM section's rate.
//! - **Output**: native `44,100 Hz` stereo (`33.8688 MHz / 768`), safe Rust
//!   (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and versioned `forge-state`
//!   serialization (`OPL4` v2).

#![forbid(unsafe_code)]

mod state;
mod tables;

use forge_opl::{Opl, OplVariant};

use tables::{AM_DEPTH_ATT, EG_INC, LFO_INC, MIX_3DB_ATT, VIB_SCALE, att_to_linear, panpot_att};

/// Standard YMF278B master crystal clock in Hz (`33.8688 MHz`).
pub const YMF278B_CLOCK_HZ: u32 = 33_868_800;

/// Master clocks per native stereo output sample (`768`).
pub const CLOCKS_PER_SAMPLE: u32 = 768;

/// Master clocks per sample of the FM section and tick of its timers (`684`).
pub const CLOCKS_PER_FM_SAMPLE: u32 = 684;

/// Native stereo output sample rate in Hz (`33,868,800 / 768 = 44,100 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 44_100.0;

/// Number of hardware wavetable PCM voices (`24`).
pub const NUM_VOICES: usize = 24;

/// YMF278B chip identification nibble returned in bits `7..=5` of wavetable register `0x02`.
pub const DEVICE_ID: u8 = 0x20;

/// Samples in which a voice gets 0.375 dB louder on its way to a new total level (the whole
/// range in 78.2 ms); it gets quieter at half that speed.
const TL_UP_SAMPLES: u32 = 27;
/// The attenuation (18 dB) from which a voice with pseudo reverb only decays slowly.
const REVERB_FROM: u16 = 192;
/// The rate it decays at from there, without rate correction.
const REVERB_RATE: u8 = 4;
/// The rate of a damped voice.
const DAMP_RATE: u8 = 52;
/// The attenuation (48 dB) at which a decaying voice ends.
const SILENT_FROM: u16 = 512;

/// External 22-bit (up to 4 MiB) wave ROM/SRAM interface for [`Ymf278b`].
///
/// Implemented automatically for slices (`[u8]`), fixed arrays (`[u8; N]`), `Vec<u8>`, and
/// references. Override [`WaveMemory::write_u8`] when external wave SRAM is connected.
pub trait WaveMemory {
    /// Reads one byte from 22-bit external wave memory address `addr` (`0..0x40_0000`).
    fn read_u8(&self, addr: u32) -> u8;

    /// Writes one byte to 22-bit external wave memory address `addr` (`0..0x40_0000`).
    /// Defaults to a no-op for read-only wave ROMs.
    #[inline]
    fn write_u8(&mut self, _addr: u32, _val: u8) {}
}

impl WaveMemory for [u8] {
    #[inline(always)]
    fn read_u8(&self, addr: u32) -> u8 {
        let a = (addr & 0x3F_FFFF) as usize;
        self.get(a).copied().unwrap_or(0)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        let a = (addr & 0x3F_FFFF) as usize;
        if let Some(slot) = self.get_mut(a) {
            *slot = val;
        }
    }
}

impl<const N: usize> WaveMemory for [u8; N] {
    #[inline(always)]
    fn read_u8(&self, addr: u32) -> u8 {
        self.as_slice().read_u8(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        self.as_mut_slice().write_u8(addr, val);
    }
}

impl WaveMemory for Vec<u8> {
    #[inline(always)]
    fn read_u8(&self, addr: u32) -> u8 {
        self.as_slice().read_u8(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        self.as_mut_slice().write_u8(addr, val);
    }
}

impl<T: WaveMemory + ?Sized> WaveMemory for &T {
    #[inline(always)]
    fn read_u8(&self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }
}

impl<T: WaveMemory + ?Sized> WaveMemory for &mut T {
    #[inline(always)]
    fn read_u8(&self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        (**self).write_u8(addr, val);
    }
}

/// Wave sample bit depth encoded in bits `7..=6` of byte 0 of the 12-byte Wave Table Header.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum SampleBits {
    /// 8-bit signed linear PCM (1 byte per sample).
    #[default]
    Bits8 = 0,
    /// 12-bit signed linear PCM (packed 2 samples per 3 bytes).
    Bits12 = 1,
    /// 16-bit big-endian signed linear PCM (2 bytes per sample).
    Bits16 = 2,
}

impl SampleBits {
    #[inline]
    pub(crate) const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Bits8),
            1 => Some(Self::Bits12),
            2 => Some(Self::Bits16),
            _ => None,
        }
    }
}

/// Envelope generator phase for a YMF278B wavetable voice.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum WaveEnvState {
    /// Inactive / silent (`env_level == 1023`).
    #[default]
    Off = 0,
    /// Attack ramp (`AR`) toward 0 dB (`env_level == 0`).
    Attack = 1,
    /// Primary decay (`D1R`) toward decay level (`DL`).
    Decay1 = 2,
    /// Secondary decay (`D2R`) toward silence while key is held.
    Decay2 = 3,
    /// Release ramp (`RR`, or fast damp / pseudo-reverb tail) after key-off.
    Release = 4,
}

impl WaveEnvState {
    #[inline]
    pub(crate) const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Attack),
            2 => Some(Self::Decay1),
            3 => Some(Self::Decay2),
            4 => Some(Self::Release),
            _ => None,
        }
    }
}

/// Single YMF278B wavetable PCM voice (1 of 24).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaveVoice {
    /// 9-bit selected wave number (`0..=511`).
    pub wave_num: u16,
    /// True if `wave_num` changed via a memory-less register write and header needs lazy fetch.
    pub header_dirty: bool,
    /// Sample PCM format decoded from the wave table header.
    pub bits: SampleBits,
    /// 22-bit wave start byte address in external wave memory.
    pub start_addr: u32,
    /// 16-bit loop restart offset in samples from `start_addr`.
    pub loop_addr: u16,
    /// Wave length in samples (`1..=65536`, decoded as `0x1_0000 - raw_end`).
    pub end_len: u32,
    /// 10-bit F-Number (`0..=1023`).
    pub fnum: u16,
    /// 4-bit signed octave (`-8..=+7`).
    pub oct: i8,
    /// Current integer sample position (`0..end_len`).
    pub pos: u32,
    /// 16-bit fractional sample phase (`0..=65535`).
    pub frac: u16,
    /// Target 7-bit Total Level attenuation (`0..=127`, `0.375 dB` per step).
    pub tl: u8,
    /// Current smoothed Total Level attenuation in 10-bit units (`0..=508`).
    pub tl_current: u16,
    /// Level Direct flag (`true` = immediate TL changes, `false` = smooth slewing).
    pub ld: bool,
    /// 4-bit stereo panpot (`0x0` = center, `0x1..=0x7` = right, `0x8` = mute, `0x9..=0xF` = left).
    pub panpot: u8,
    /// Output channel select (`false` = DO1, `true` = DO2).
    pub output_ch: bool,
    /// Key-on latch (`0x68..=0x7F` bit 7).
    pub key_on: bool,
    /// Damp flag (`0x68..=0x7F` bit 6): forces fast release decay.
    pub damp: bool,
    /// Pseudo-reverb flag (`0x38..=0x4F` bit 3): slows release tail below -18 dB.
    pub pseudo_reverb: bool,
    /// Attack Rate (`0..=15`).
    pub ar: u8,
    /// Decay 1 Rate (`0..=15`).
    pub d1r: u8,
    /// Decay Level (`0..=15`, `3 dB` steps; `15` = -93 dB).
    pub dl: u8,
    /// Decay 2 Rate (`0..=15`).
    pub d2r: u8,
    /// Rate Correction (`0..=15`; `15` disables rate correction).
    pub rc: u8,
    /// Release Rate (`0..=15`).
    pub rr: u8,
    /// Current envelope generator state.
    pub env_state: WaveEnvState,
    /// Current 10-bit envelope attenuation (`0` = 0 dB, `1023` = silent).
    pub env_level: u16,
    /// LFO frequency selector (`0..=7`).
    pub lfo_freq: u8,
    /// Vibrato depth selector (`0..=7`).
    pub vib: u8,
    /// Tremolo (AM) depth selector (`0..=7`).
    pub am: u8,
    /// LFO reset/hold flag (`0x68..=0x7F` bit 5).
    pub lfo_reset: bool,
    /// 24-bit LFO phase accumulator.
    pub lfo_phase: u32,
}

impl Default for WaveVoice {
    fn default() -> Self {
        Self::new()
    }
}

impl WaveVoice {
    /// Creates a freshly reset, silent wavetable voice.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            wave_num: 0,
            header_dirty: false,
            bits: SampleBits::Bits8,
            start_addr: 0,
            loop_addr: 0,
            end_len: 1,
            fnum: 0,
            oct: 0,
            pos: 0,
            frac: 0,
            tl: 0,
            tl_current: 0,
            ld: false,
            panpot: 0,
            output_ch: false,
            key_on: false,
            damp: false,
            pseudo_reverb: false,
            ar: 0,
            d1r: 0,
            dl: 0,
            d2r: 0,
            rc: 15,
            rr: 0,
            env_state: WaveEnvState::Off,
            env_level: 1023,
            lfo_freq: 0,
            vib: 0,
            am: 0,
            lfo_reset: false,
            lfo_phase: 0,
        }
    }

    /// Loads the 12-byte wave table header for `self.wave_num` from `mem`.
    pub(crate) fn load_header<M: WaveMemory + ?Sized>(&mut self, mem: &M, wth: u8) {
        let wave = u32::from(self.wave_num & 0x1FF);
        let hdr_addr = if wave < 384 || wth == 0 {
            wave * 12
        } else {
            ((u32::from(wth & 0x07)) << 19) + (wave - 384) * 12
        };

        let mut b = [0u8; 12];
        for (i, slot) in b.iter_mut().enumerate() {
            *slot = mem.read_u8((hdr_addr + i as u32) & 0x3F_FFFF);
        }

        self.bits = match (b[0] >> 6) & 0x03 {
            0 => SampleBits::Bits8,
            1 => SampleBits::Bits12,
            2 => SampleBits::Bits16,
            _ => SampleBits::Bits8,
        };
        self.start_addr = (u32::from(b[0] & 0x3F) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        self.loop_addr = u16::from_be_bytes([b[3], b[4]]);
        let raw_end = u16::from_be_bytes([b[5], b[6]]);
        self.end_len = 0x1_0000u32 - u32::from(raw_end);

        self.lfo_freq = (b[7] >> 3) & 0x07;
        self.vib = b[7] & 0x07;
        self.ar = (b[8] >> 4) & 0x0F;
        self.d1r = b[8] & 0x0F;
        self.dl = (b[9] >> 4) & 0x0F;
        self.d2r = b[9] & 0x0F;
        self.rc = (b[10] >> 4) & 0x0F;
        self.rr = b[10] & 0x0F;
        self.am = b[11] & 0x07;
        self.header_dirty = false;
    }

    /// Triggers key-on (starts playback from sample 0 and enters Attack/Decay1). The total level
    /// goes on towards its register as before.
    pub(crate) fn trigger_key_on(&mut self) {
        self.pos = 0;
        self.frac = 0;
        if self.ar >= 15 {
            self.env_level = 0;
            self.env_state = WaveEnvState::Decay1;
        } else {
            self.env_level = 1023;
            self.env_state = WaveEnvState::Attack;
        }
    }

    /// Reads one signed 16-bit PCM sample at integer offset `sample_idx` from `self.start_addr`.
    #[inline]
    fn fetch_sample<M: WaveMemory + ?Sized>(&self, mem: &M, sample_idx: u32) -> i32 {
        match self.bits {
            SampleBits::Bits8 => {
                let addr = (self.start_addr.wrapping_add(sample_idx)) & 0x3F_FFFF;
                i32::from(mem.read_u8(addr) as i8) << 8
            }
            SampleBits::Bits12 => {
                let pair = sample_idx >> 1;
                let base = self.start_addr.wrapping_add(pair * 3);
                let b1 = mem.read_u8((base + 1) & 0x3F_FFFF);
                let raw12 = if (sample_idx & 1) == 0 {
                    let b0 = mem.read_u8(base & 0x3F_FFFF);
                    (u16::from(b0) << 4) | u16::from(b1 & 0x0F)
                } else {
                    let b2 = mem.read_u8((base + 2) & 0x3F_FFFF);
                    (u16::from(b2) << 4) | u16::from(b1 >> 4)
                };
                i32::from((raw12 << 4) as i16)
            }
            SampleBits::Bits16 => {
                let base = self.start_addr.wrapping_add(sample_idx << 1);
                let hi = mem.read_u8(base & 0x3F_FFFF);
                let lo = mem.read_u8((base + 1) & 0x3F_FFFF);
                i32::from(i16::from_be_bytes([hi, lo]))
            }
        }
    }

    /// Computes effective 6-bit EG rate (`0..=63`) applying YMF278B rate correction (`RC`).
    #[inline]
    fn effective_rate(&self, base_rate: u8) -> u8 {
        if base_rate == 0 {
            return 0;
        }
        let corr = if self.rc >= 15 {
            0i32
        } else {
            let oct_adj = (i32::from(self.oct) + i32::from(self.rc)).min(15);
            oct_adj * 2 + i32::from((self.fnum >> 9) & 1)
        };
        (i32::from(base_rate) * 4 + corr).clamp(0, 63) as u8
    }

    /// Advances the voice envelope generator by one 44,100 Hz sample tick.
    fn step_eg(&mut self, eg_clock: u32) {
        // Smooth Total Level slewing when LD == false.
        let target_tl = u16::from(self.tl) << 2;
        if self.ld {
            self.tl_current = target_tl;
        } else if self.tl_current > target_tl {
            // Louder: the whole range in 78.2 ms.
            if eg_clock.is_multiple_of(TL_UP_SAMPLES) {
                self.tl_current = self.tl_current.saturating_sub(4).max(target_tl);
            }
        } else if self.tl_current < target_tl && eg_clock.is_multiple_of(TL_UP_SAMPLES * 2) {
            // Quieter: in 156.4 ms.
            self.tl_current = (self.tl_current + 4).min(target_tl);
        }

        if self.env_state == WaveEnvState::Off {
            return;
        }

        if self.env_state == WaveEnvState::Decay1 {
            let dl_target = if self.dl == 15 { 992 } else { u16::from(self.dl) << 5 };
            if self.env_level >= dl_target {
                self.env_state = WaveEnvState::Decay2;
            }
        }

        let reverb = self.pseudo_reverb && self.env_level >= REVERB_FROM;
        let eff_rate = match self.env_state {
            WaveEnvState::Attack => self.effective_rate(self.ar),
            WaveEnvState::Release if self.damp => DAMP_RATE,
            WaveEnvState::Decay1 | WaveEnvState::Decay2 | WaveEnvState::Release if reverb => {
                REVERB_RATE
            }
            WaveEnvState::Decay1 => self.effective_rate(self.d1r),
            WaveEnvState::Decay2 => self.effective_rate(self.d2r),
            WaveEnvState::Release => self.effective_rate(self.rr),
            WaveEnvState::Off => 0,
        };

        if eff_rate == 0 {
            return;
        }

        let hi = eff_rate >> 2;
        let lo = eff_rate & 3;
        let shift = u32::from(11u8.saturating_sub(hi));
        if (eg_clock & ((1u32 << shift) - 1)) != 0 {
            return;
        }
        let step_idx = ((eg_clock >> shift) & 7) as usize;
        let row = match hi {
            0..=11 => usize::from(lo),
            12..=14 => usize::from((hi - 11) * 4 + lo),
            _ => 16,
        };
        let delta = u16::from(EG_INC[row][step_idx]);
        if delta == 0 {
            return;
        }

        match self.env_state {
            WaveEnvState::Attack => {
                if eff_rate >= 60 {
                    self.env_level = 0;
                } else {
                    let step = ((u32::from(self.env_level) * u32::from(delta)) >> 4) + 1;
                    self.env_level = self.env_level.saturating_sub(step as u16);
                }
                if self.env_level == 0 {
                    self.env_state = WaveEnvState::Decay1;
                }
            }
            WaveEnvState::Decay1 => {
                let dl_target = if self.dl == 15 { 992 } else { u16::from(self.dl) << 5 };
                self.env_level = self.env_level.saturating_add(delta).min(1023);
                if self.env_level >= dl_target {
                    self.env_state = WaveEnvState::Decay2;
                }
            }
            WaveEnvState::Decay2 | WaveEnvState::Release => {
                self.env_level = self.env_level.saturating_add(delta).min(1023);
            }
            WaveEnvState::Off => {}
        }
        if self.env_state != WaveEnvState::Attack && self.env_level >= SILENT_FROM {
            self.env_level = 1023;
            self.env_state = WaveEnvState::Off;
        }
    }

    /// Computes signed bipolar triangle wave in `-256..=+255` from the 24-bit LFO phase.
    #[inline]
    fn lfo_triangle(&self) -> i32 {
        let p = ((self.lfo_phase >> 14) & 0x3FF) as i32; // 0..1023
        if p < 256 {
            p
        } else if p < 768 {
            511 - p
        } else {
            p - 1024
        }
    }

    /// Steps one 44,100 Hz sample for this voice and returns its stereo `(left, right)` mix delta.
    fn step<M: WaveMemory + ?Sized>(&mut self, mem: &M, wth: u8, eg_clock: u32) -> (i32, i32) {
        if self.header_dirty {
            self.load_header(mem, wth);
        }

        // Advance LFO phase.
        if self.lfo_reset {
            self.lfo_phase = 0;
        } else {
            self.lfo_phase =
                self.lfo_phase.wrapping_add(LFO_INC[(self.lfo_freq & 7) as usize]) & 0x00FF_FFFF;
        }

        self.step_eg(eg_clock);

        if self.env_state == WaveEnvState::Off {
            return (0, 0);
        }

        let end_len = self.end_len.max(1);
        let loop_start = u32::from(self.loop_addr).min(end_len - 1);

        // Fetch current and next sample for linear interpolation.
        let s0 = self.fetch_sample(mem, self.pos);
        let next_pos = if self.pos + 1 >= end_len { loop_start } else { self.pos + 1 };
        let sample = if self.frac == 0 {
            s0
        } else {
            let s1 = self.fetch_sample(mem, next_pos);
            s0 + (((s1 - s0) * i32::from(self.frac)) >> 16)
        };

        // Compute 16.16 phase step with vibrato modulation.
        // Per the Yamaha YMF278B (OPL4) Application Manual, normal pitch (1.0x fs) is
        // F-Number = 0, OCT = +1: rate = (1024 + F-Number) / 1024 * 2^(OCT - 1).
        let base_step = (1024i64 + i64::from(self.fnum & 0x3FF)) << 6;
        let vib_scale = i64::from(VIB_SCALE[(self.vib & 7) as usize]);
        let lfo_tri = i64::from(self.lfo_triangle()); // -256..+255
        let vib_mod = if vib_scale != 0 { (base_step * vib_scale * lfo_tri) >> 20 } else { 0 };
        let pitched = (base_step + vib_mod).max(1) as u64;
        let oct_shift = i32::from(self.oct) - 1;
        let step = if oct_shift >= 0 {
            pitched << (oct_shift as u32)
        } else {
            (pitched >> ((-oct_shift) as u32)).max(1)
        };

        // Advance phase accumulator and wrap at end_len -> loop_start.
        let total_frac = u64::from(self.frac) + step;
        self.frac = (total_frac & 0xFFFF) as u16;
        let int_adv = (total_frac >> 16) as u32;
        let new_pos = self.pos.wrapping_add(int_adv);
        if new_pos >= end_len {
            let loop_len = (end_len - loop_start).max(1);
            self.pos = loop_start + ((new_pos - end_len) % loop_len);
        } else {
            self.pos = new_pos;
        }

        // Compute AM tremolo attenuation (unipolar 0..=AM_DEPTH_ATT).
        let am_peak = u32::from(AM_DEPTH_ATT[(self.am & 7) as usize]);
        let am_att = if am_peak != 0 {
            let unipolar = ((self.lfo_triangle() + 256) as u32) >> 1; // 0..255
            ((am_peak * unipolar) >> 8) as u16
        } else {
            0
        };

        // Combine EG + smoothed TL + AM + panpot into left/right 10-bit attenuations.
        let base_att = self.env_level.saturating_add(self.tl_current).saturating_add(am_att);
        let (pan_l, pan_r) = panpot_att(self.panpot);
        let gain_l = i64::from(att_to_linear(base_att.saturating_add(pan_l)));
        let gain_r = i64::from(att_to_linear(base_att.saturating_add(pan_r)));

        // Scale down per-voice headroom (24 voices) so normal polyphony mixes cleanly.
        let left = ((i64::from(sample) * gain_l) >> 18) as i32;
        let right = ((i64::from(sample) * gain_r) >> 18) as i32;
        (left, right)
    }
}

/// Yamaha YMF278B (OPL4) FM + 24-channel wavetable audio synthesizer.
#[derive(Debug, Clone)]
pub struct Ymf278b {
    /// Embedded OPL3 (YMF262) FM synthesis core (ports `0x00..=0x03`).
    pub opl: Opl,
    /// OPL4 wavetable enable latch (`NEW2`, FM Bank 1 register `0x05` bit 1).
    pub opl4_mode: bool,
    /// Latched wavetable register address (Port `0x04`).
    pub wave_addr: u8,
    /// Wave table header relocation index (`0..=7`, register `0x02` bits `4..=2`).
    pub wave_table_header: u8,
    /// External wave memory type bit (`0..=1`, register `0x02` bit 1).
    pub mem_type: u8,
    /// CPU external wave memory access mode (`register 0x02` bit 0).
    pub mem_access: bool,
    /// 22-bit external wave memory address pointer (`registers 0x03..=0x05`).
    pub mem_addr: u32,
    /// FM output left attenuation index (`0..=7`, register `0xF8` bits `2..=0`).
    pub fm_mix_l: u8,
    /// FM output right attenuation index (`0..=7`, register `0xF8` bits `5..=3`).
    pub fm_mix_r: u8,
    /// PCM output left attenuation index (`0..=7`, register `0xF9` bits `2..=0`).
    pub pcm_mix_l: u8,
    /// PCM output right attenuation index (`0..=7`, register `0xF9` bits `5..=3`).
    pub pcm_mix_r: u8,
    /// Global wavetable envelope generator clock counter.
    pub eg_clock: u32,
    /// 24 independent wavetable PCM voices.
    pub voices: [WaveVoice; NUM_VOICES],
    /// Master clocks from the FM section's last sample to the output's last one (`0..684`).
    fm_clock: u32,
    /// The FM section's last two samples, left and right, the older one first.
    fm_out: [[i16; 2]; 2],
}

impl Default for Ymf278b {
    fn default() -> Self {
        Self::new()
    }
}

impl Ymf278b {
    /// Creates a freshly reset Yamaha YMF278B (OPL4) synthesizer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            opl: Opl::new(OplVariant::Ymf262),
            opl4_mode: false,
            wave_addr: 0,
            wave_table_header: 0,
            mem_type: 0,
            mem_access: false,
            mem_addr: 0,
            fm_mix_l: 0,
            fm_mix_r: 0,
            pcm_mix_l: 0,
            pcm_mix_r: 0,
            eg_clock: 0,
            voices: core::array::from_fn(|_| WaveVoice::new()),
            fm_clock: 0,
            fm_out: [[0; 2]; 2],
        }
    }

    /// Resets both FM and wavetable sections to power-on state.
    pub fn reset(&mut self) {
        self.opl.reset();
        self.opl4_mode = false;
        self.wave_addr = 0;
        self.wave_table_header = 0;
        self.mem_type = 0;
        self.mem_access = false;
        self.mem_addr = 0;
        self.fm_mix_l = 0;
        self.fm_mix_r = 0;
        self.pcm_mix_l = 0;
        self.pcm_mix_r = 0;
        self.eg_clock = 0;
        for voice in &mut self.voices {
            *voice = WaveVoice::new();
        }
        self.fm_clock = 0;
        self.fm_out = [[0; 2]; 2];
    }

    /// Output samples until a running, unmasked timer next raises the interrupt, or `None` when
    /// no timer will or it is raised already.
    #[must_use]
    pub fn samples_to_irq(&self) -> Option<u64> {
        let c = &self.opl;
        if c.irq() {
            return None;
        }
        let left = |on: bool, count: u16, sub: u8, per: u64| {
            on.then(|| u64::from(count.max(1)) * per - u64::from(sub))
        };
        let t1 = left(c.timer_ctrl & 0x41 == 0x01, c.timer1_counter, c.timer1_sub, 4);
        let t2 = left(c.timer_ctrl & 0x22 == 0x02, c.timer2_counter, c.timer2_sub, 16);
        let fm = match (t1, t2) {
            (Some(a), Some(b)) => a.min(b),
            (a, b) => a.or(b)?,
        };
        let clocks = fm * u64::from(CLOCKS_PER_FM_SAMPLE) - u64::from(self.fm_clock);
        Some(clocks.div_ceil(u64::from(CLOCKS_PER_SAMPLE)))
    }

    /// Returns `true` if the OPL3 FM timers have an active unmasked IRQ.
    #[inline(always)]
    #[must_use]
    pub const fn irq(&self) -> bool {
        self.opl.irq()
    }

    /// Reads the YMF278B status register (Port `0x00`): FM timer IRQ bits in `7..=5`, ready flags
    /// (`BUSY = 0`, `LD = 0`) in bits `1..=0`.
    #[inline(always)]
    #[must_use]
    pub const fn read_status(&self) -> u8 {
        self.opl.read_status()
    }

    /// Reads a CPU I/O port (`0..=5`) without external wave memory access (use
    /// [`Ymf278b::read_port_mem`] to read external wave ROM/SRAM via register `0x06`).
    pub fn read_port(&mut self, port: u8) -> u8 {
        self.read_port_mem(port, &[] as &[u8])
    }

    /// Reads a CPU I/O port (`0..=5`):
    /// - `0`, `2`: FM status register;
    /// - `1`, `3`: returns `0xFF`;
    /// - `4`: returns status (ready);
    /// - `5`: reads the currently selected wavetable register (`self.wave_addr`), including
    ///   external wave memory readback and address auto-increment on register `0x06`.
    pub fn read_port_mem<M: WaveMemory + ?Sized>(&mut self, port: u8, mem: &M) -> u8 {
        match port {
            0 | 2 => self.read_status(),
            1 | 3 => 0xFF,
            4 => self.read_status(),
            5 => self.read_wave_reg(self.wave_addr, mem),
            _ => 0xFF,
        }
    }

    /// Writes a CPU I/O port (`0..=5`) without an immediate external memory reference.
    /// Wave table headers triggered by writing registers `0x08..=0x1F` are loaded lazily on the
    /// next [`Ymf278b::step_sample`] call.
    pub fn write_port(&mut self, port: u8, val: u8) {
        match port {
            0 => self.opl.write_port(0, val),
            1 => self.opl.write_port(1, val),
            2 => self.opl.write_port(2, val),
            3 => {
                if self.opl.addr1 == 0x05 {
                    self.opl4_mode = (val & 0x02) != 0;
                }
                self.opl.write_port(3, val);
            }
            4 => self.wave_addr = val,
            5 => self.write_wave_reg(self.wave_addr, val),
            _ => {}
        }
    }

    /// Writes a CPU I/O port (`0..=5`) with access to external wave memory (enables immediate
    /// wave header loads on `0x08..=0x1F` and external wave SRAM writes on register `0x06`).
    pub fn write_port_mem<M: WaveMemory + ?Sized>(&mut self, port: u8, val: u8, mem: &mut M) {
        match port {
            0..=4 => self.write_port(port, val),
            5 => self.write_wave_reg_mem(self.wave_addr, val, mem),
            _ => {}
        }
    }

    /// Directly writes an FM register (`bank` `0` or `1`, `reg`, `val`), tracking OPL4 `NEW2`.
    pub fn write_fm_reg(&mut self, bank: u8, reg: u8, val: u8) {
        if (bank & 1) == 1 && reg == 0x05 {
            self.opl4_mode = (val & 0x02) != 0;
        }
        self.opl.write_reg(bank, reg, val);
    }

    /// Reads wavetable register `reg` (`0x00..=0xF9`).
    pub fn read_wave_reg<M: WaveMemory + ?Sized>(&mut self, reg: u8, mem: &M) -> u8 {
        match reg {
            0x02 => {
                DEVICE_ID
                    | ((self.wave_table_header & 0x07) << 2)
                    | ((self.mem_type & 0x01) << 1)
                    | u8::from(self.mem_access)
            }
            0x03 => ((self.mem_addr >> 16) & 0x3F) as u8,
            0x04 => ((self.mem_addr >> 8) & 0xFF) as u8,
            0x05 => (self.mem_addr & 0xFF) as u8,
            0x06 => {
                if self.mem_access {
                    let val = mem.read_u8(self.mem_addr);
                    self.mem_addr = (self.mem_addr + 1) & 0x3F_FFFF;
                    val
                } else {
                    0xFF
                }
            }
            0x08..=0x1F => (self.voices[usize::from(reg - 0x08)].wave_num & 0xFF) as u8,
            0x20..=0x37 => {
                let v = &self.voices[usize::from(reg - 0x20)];
                (((v.fnum & 0x7F) as u8) << 1) | ((v.wave_num >> 8) as u8 & 1)
            }
            0x38..=0x4F => {
                let v = &self.voices[usize::from(reg - 0x38)];
                (((v.oct as u8) & 0x0F) << 4)
                    | (u8::from(v.pseudo_reverb) << 3)
                    | ((v.fnum >> 7) as u8 & 0x07)
            }
            0x50..=0x67 => {
                let v = &self.voices[usize::from(reg - 0x50)];
                ((v.tl & 0x7F) << 1) | u8::from(v.ld)
            }
            0x68..=0x7F => {
                let v = &self.voices[usize::from(reg - 0x68)];
                (u8::from(v.key_on) << 7)
                    | (u8::from(v.damp) << 6)
                    | (u8::from(v.lfo_reset) << 5)
                    | (u8::from(v.output_ch) << 4)
                    | (v.panpot & 0x0F)
            }
            0x80..=0x97 => {
                let v = &self.voices[usize::from(reg - 0x80)];
                ((v.lfo_freq & 0x07) << 3) | (v.vib & 0x07)
            }
            0x98..=0xAF => {
                let v = &self.voices[usize::from(reg - 0x98)];
                ((v.ar & 0x0F) << 4) | (v.d1r & 0x0F)
            }
            0xB0..=0xC7 => {
                let v = &self.voices[usize::from(reg - 0xB0)];
                ((v.dl & 0x0F) << 4) | (v.d2r & 0x0F)
            }
            0xC8..=0xDF => {
                let v = &self.voices[usize::from(reg - 0xC8)];
                ((v.rc & 0x0F) << 4) | (v.rr & 0x0F)
            }
            0xE0..=0xF7 => self.voices[usize::from(reg - 0xE0)].am & 0x07,
            0xF8 => ((self.fm_mix_r & 0x07) << 3) | (self.fm_mix_l & 0x07),
            0xF9 => ((self.pcm_mix_r & 0x07) << 3) | (self.pcm_mix_l & 0x07),
            _ => 0xFF,
        }
    }

    /// Writes wavetable register `reg` (`0x00..=0xF9`) without immediate external memory access.
    pub fn write_wave_reg(&mut self, reg: u8, val: u8) {
        self.write_wave_reg_inner::<[u8]>(reg, val, None);
    }

    /// Writes wavetable register `reg` (`0x00..=0xF9`) with access to external wave memory.
    pub fn write_wave_reg_mem<M: WaveMemory + ?Sized>(&mut self, reg: u8, val: u8, mem: &mut M) {
        self.write_wave_reg_inner(reg, val, Some(mem));
    }

    fn write_wave_reg_inner<M: WaveMemory + ?Sized>(
        &mut self,
        reg: u8,
        val: u8,
        mem: Option<&mut M>,
    ) {
        match reg {
            0x02 => {
                self.wave_table_header = (val >> 2) & 0x07;
                self.mem_type = (val >> 1) & 0x01;
                self.mem_access = (val & 0x01) != 0;
            }
            0x03 => {
                self.mem_addr = (self.mem_addr & 0x00_FFFF) | (u32::from(val & 0x3F) << 16);
            }
            0x04 => {
                self.mem_addr = (self.mem_addr & 0x3F_00FF) | (u32::from(val) << 8);
            }
            0x05 => {
                self.mem_addr = (self.mem_addr & 0x3F_FF00) | u32::from(val);
            }
            0x06 => {
                if self.mem_access {
                    if let Some(m) = mem {
                        m.write_u8(self.mem_addr, val);
                    }
                    self.mem_addr = (self.mem_addr + 1) & 0x3F_FFFF;
                }
            }
            0x08..=0x1F => {
                let ch = usize::from(reg - 0x08);
                let v = &mut self.voices[ch];
                v.wave_num = (v.wave_num & 0x100) | u16::from(val);
                if let Some(m) = mem {
                    v.load_header(m, self.wave_table_header);
                } else {
                    v.header_dirty = true;
                }
            }
            0x20..=0x37 => {
                let ch = usize::from(reg - 0x20);
                let v = &mut self.voices[ch];
                v.wave_num = (v.wave_num & 0x0FF) | (u16::from(val & 0x01) << 8);
                v.fnum = (v.fnum & 0x380) | u16::from(val >> 1);
            }
            0x38..=0x4F => {
                let ch = usize::from(reg - 0x38);
                let v = &mut self.voices[ch];
                // 4-bit signed two's complement octave (-8..=+7).
                v.oct = ((val as i8) >> 4).clamp(-8, 7);
                v.pseudo_reverb = (val & 0x08) != 0;
                v.fnum = (v.fnum & 0x07F) | (u16::from(val & 0x07) << 7);
            }
            0x50..=0x67 => {
                let ch = usize::from(reg - 0x50);
                let v = &mut self.voices[ch];
                v.tl = (val >> 1) & 0x7F;
                v.ld = (val & 0x01) != 0;
                if v.ld {
                    v.tl_current = u16::from(v.tl) << 2;
                }
            }
            0x68..=0x7F => {
                let ch = usize::from(reg - 0x68);
                let v = &mut self.voices[ch];
                let new_key_on = (val & 0x80) != 0;
                v.damp = (val & 0x40) != 0;
                v.lfo_reset = (val & 0x20) != 0;
                v.output_ch = (val & 0x10) != 0;
                v.panpot = val & 0x0F;
                if v.lfo_reset {
                    v.lfo_phase = 0;
                }
                if new_key_on && !v.key_on {
                    v.trigger_key_on();
                } else if ((!new_key_on && v.key_on) || v.damp) && v.env_state != WaveEnvState::Off
                {
                    v.env_state = WaveEnvState::Release;
                }
                v.key_on = new_key_on;
            }
            0x80..=0x97 => {
                let ch = usize::from(reg - 0x80);
                let v = &mut self.voices[ch];
                v.lfo_freq = (val >> 3) & 0x07;
                v.vib = val & 0x07;
            }
            0x98..=0xAF => {
                let ch = usize::from(reg - 0x98);
                let v = &mut self.voices[ch];
                v.ar = (val >> 4) & 0x0F;
                v.d1r = val & 0x0F;
            }
            0xB0..=0xC7 => {
                let ch = usize::from(reg - 0xB0);
                let v = &mut self.voices[ch];
                v.dl = (val >> 4) & 0x0F;
                v.d2r = val & 0x0F;
            }
            0xC8..=0xDF => {
                let ch = usize::from(reg - 0xC8);
                let v = &mut self.voices[ch];
                v.rc = (val >> 4) & 0x0F;
                v.rr = val & 0x0F;
            }
            0xE0..=0xF7 => {
                let ch = usize::from(reg - 0xE0);
                self.voices[ch].am = val & 0x07;
            }
            0xF8 => {
                self.fm_mix_r = (val >> 3) & 0x07;
                self.fm_mix_l = val & 0x07;
            }
            0xF9 => {
                self.pcm_mix_r = (val >> 3) & 0x07;
                self.pcm_mix_l = val & 0x07;
            }
            _ => {}
        }
    }

    /// Advances the YMF278B (both OPL3 FM and 24-channel PCM) by one native `44,100 Hz` sample
    /// and returns mixed stereo `(left, right)` PCM samples.
    pub fn step_sample<M: WaveMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        self.eg_clock = self.eg_clock.wrapping_add(1);
        let eg_clock = self.eg_clock;
        let wth = self.wave_table_header;

        // 1. Step OPL3 FM core at its own rate and apply FM mix attenuation (register 0xF8).
        self.fm_clock += CLOCKS_PER_SAMPLE;
        while self.fm_clock >= CLOCKS_PER_FM_SAMPLE {
            self.fm_clock -= CLOCKS_PER_FM_SAMPLE;
            self.fm_out[0] = self.fm_out[1];
            self.fm_out[1] = self.opl.step_sample_stereo().into();
        }
        let between = |ch: usize| {
            let (old, new) = (i32::from(self.fm_out[0][ch]), i32::from(self.fm_out[1][ch]));
            old + (new - old) * self.fm_clock as i32 / CLOCKS_PER_FM_SAMPLE as i32
        };
        let (fm_l_raw, fm_r_raw) = (between(0), between(1));
        let fm_gain_l = i64::from(att_to_linear(MIX_3DB_ATT[(self.fm_mix_l & 7) as usize]));
        let fm_gain_r = i64::from(att_to_linear(MIX_3DB_ATT[(self.fm_mix_r & 7) as usize]));
        let fm_l = ((i64::from(fm_l_raw) * fm_gain_l) >> 16) as i32;
        let fm_r = ((i64::from(fm_r_raw) * fm_gain_r) >> 16) as i32;

        // 2. Step all 24 wavetable PCM voices and apply PCM mix attenuation (register 0xF9).
        let mut pcm_acc_l: i32 = 0;
        let mut pcm_acc_r: i32 = 0;
        for voice in &mut self.voices {
            let (vl, vr) = voice.step(mem, wth, eg_clock);
            pcm_acc_l += vl;
            pcm_acc_r += vr;
        }
        let pcm_gain_l = i64::from(att_to_linear(MIX_3DB_ATT[(self.pcm_mix_l & 7) as usize]));
        let pcm_gain_r = i64::from(att_to_linear(MIX_3DB_ATT[(self.pcm_mix_r & 7) as usize]));
        let pcm_l = ((i64::from(pcm_acc_l) * pcm_gain_l) >> 16) as i32;
        let pcm_r = ((i64::from(pcm_acc_r) * pcm_gain_r) >> 16) as i32;

        let mix_l = (fm_l + pcm_l).clamp(-32768, 32767) as i16;
        let mix_r = (fm_r + pcm_r).clamp(-32768, 32767) as i16;
        (mix_l, mix_r)
    }

    /// Convenience wrapper around [`Ymf278b::step_sample`] taking a plain ROM byte slice.
    #[inline]
    pub fn step_sample_slice(&mut self, rom: &[u8]) -> (i16, i16) {
        self.step_sample(rom)
    }

    /// Fills `out` with consecutive `44,100 Hz` stereo `(left, right)` samples.
    pub fn step_samples<M: WaveMemory + ?Sized>(&mut self, mem: &M, out: &mut [(i16, i16)]) {
        for slot in out.iter_mut() {
            *slot = self.step_sample(mem);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    /// Helper to write a 12-byte YMF278B wave header into `rom` at `wave_num * 12`.
    #[allow(clippy::too_many_arguments)]
    fn write_wave_header(
        rom: &mut [u8],
        hdr_base: usize,
        bits: SampleBits,
        start_addr: u32,
        loop_addr: u16,
        end_len: u32,
        ar: u8,
        d1r: u8,
        dl: u8,
        d2r: u8,
        rc: u8,
        rr: u8,
        lfo_freq: u8,
        vib: u8,
        am: u8,
    ) {
        let raw_end = (0x1_0000u32 - end_len) as u16;
        rom[hdr_base] = ((bits as u8) << 6) | ((start_addr >> 16) as u8 & 0x3F);
        rom[hdr_base + 1] = ((start_addr >> 8) & 0xFF) as u8;
        rom[hdr_base + 2] = (start_addr & 0xFF) as u8;
        rom[hdr_base + 3] = (loop_addr >> 8) as u8;
        rom[hdr_base + 4] = (loop_addr & 0xFF) as u8;
        rom[hdr_base + 5] = (raw_end >> 8) as u8;
        rom[hdr_base + 6] = (raw_end & 0xFF) as u8;
        rom[hdr_base + 7] = ((lfo_freq & 7) << 3) | (vib & 7);
        rom[hdr_base + 8] = ((ar & 15) << 4) | (d1r & 15);
        rom[hdr_base + 9] = ((dl & 15) << 4) | (d2r & 15);
        rom[hdr_base + 10] = ((rc & 15) << 4) | (rr & 15);
        rom[hdr_base + 11] = am & 7;
    }

    #[test]
    fn fm_section_and_mix_controls() {
        let mut chip = Ymf278b::new();
        // Enable OPL3 + OPL4 (NEW=1, NEW2=1) via FM Bank 1 reg 0x05.
        chip.write_port(2, 0x05);
        chip.write_port(3, 0x03);
        assert!(chip.opl4_mode);
        assert!(chip.opl.opl3_mode);

        // Configure a simple 2-op sine tone on FM channel 0 (carrier offset 3, mod offset 0).
        chip.write_fm_reg(0, 0x20, 0x21);
        chip.write_fm_reg(0, 0x40, 0x3F); // Silent modulator
        chip.write_fm_reg(0, 0x60, 0xF0);
        chip.write_fm_reg(0, 0x80, 0x0F);

        chip.write_fm_reg(0, 0x23, 0x21); // EGT=1, MULT=1
        chip.write_fm_reg(0, 0x43, 0x00); // TL=0
        chip.write_fm_reg(0, 0x63, 0xF0); // Instant AR=15
        chip.write_fm_reg(0, 0x83, 0x0F); // SL=0, RR=15
        chip.write_fm_reg(0, 0xC0, 0x30); // OPL3 L+R
        chip.write_fm_reg(0, 0xA0, 0x41);
        chip.write_fm_reg(0, 0xB0, 0x31); // Key-on

        let mut peak_full = 0i32;
        for _ in 0..200 {
            let (l, r) = chip.step_sample_slice(&[]);
            peak_full = peak_full.max(i32::from(l).abs()).max(i32::from(r).abs());
        }
        assert!(peak_full > 500, "FM output expected non-zero, got {peak_full}");

        // Mute FM via register 0xF8 (FM_MIX_L = 7, FM_MIX_R = 7).
        chip.write_wave_reg(0xF8, 0x3F);
        let (l, r) = chip.step_sample_slice(&[]);
        assert_eq!((l, r), (0, 0));
    }

    #[test]
    fn pcm_8bit_12bit_16bit_decode_and_looping() {
        let mut rom = vec![0u8; 0x4000];

        // Wave 0: 8-bit signed PCM at 0x1000 (+100, -100 looping).
        rom[0x1000] = 100u8;
        rom[0x1001] = (-100i8) as u8;
        write_wave_header(
            &mut rom,
            0,
            SampleBits::Bits8,
            0x1000,
            0,
            2,
            15,
            0,
            0,
            0,
            15,
            15,
            0,
            0,
            0,
        );

        // Wave 1: 12-bit packed PCM at 0x1100: S0 = +0x700 (+28672 in 16-bit), S1 = -0x700 (-28672).
        // S0 = 0x700 -> b0 = 0x70, b1_hi = 0x0; S1 = 0x900 -> b2 = 0x90, b1_lo = 0x0.
        rom[0x1100] = 0x70;
        rom[0x1101] = 0x00;
        rom[0x1102] = 0x90;
        write_wave_header(
            &mut rom,
            12,
            SampleBits::Bits12,
            0x1100,
            0,
            2,
            15,
            0,
            0,
            0,
            15,
            15,
            0,
            0,
            0,
        );

        // Wave 2: 16-bit big-endian PCM at 0x1200 (+20000, -20000).
        rom[0x1200..0x1202].copy_from_slice(&20000i16.to_be_bytes());
        rom[0x1202..0x1204].copy_from_slice(&(-20000i16).to_be_bytes());
        write_wave_header(
            &mut rom,
            24,
            SampleBits::Bits16,
            0x1200,
            0,
            2,
            15,
            0,
            0,
            0,
            15,
            15,
            0,
            0,
            0,
        );

        for (wave_num, expected_min_abs) in [(0u8, 4000i16), (1u8, 5000i16), (2u8, 4000i16)] {
            let mut chip = Ymf278b::new();
            chip.write_wave_reg_mem(0x08, wave_num, &mut rom); // Ch 0 wave header
            chip.write_wave_reg(0x20, 0x00); // Fnum low = 0
            chip.write_wave_reg(0x38, 0x10); // Oct = +1 (normal pitch, 1.0x sample/tick)
            chip.write_wave_reg(0x50, 0x01); // TL = 0, LD = 1
            chip.write_wave_reg(0x68, 0x80); // Key-on, center pan

            let (s0_l, s0_r) = chip.step_sample(&rom);
            let (s1_l, s1_r) = chip.step_sample(&rom);
            let (s2_l, _) = chip.step_sample(&rom); // Looped back to sample 0!
            assert_eq!(s0_l, s0_r);
            assert_eq!(s1_l, s1_r);
            assert!(s0_l > expected_min_abs, "wave {wave_num} s0={s0_l}");
            assert!(s1_l < -expected_min_abs, "wave {wave_num} s1={s1_l}");
            assert_eq!(s0_l, s2_l, "wave {wave_num} should loop cleanly");
        }

        // Verify OCT = 0 plays at 0.5x sample/tick (half rate, interpolating midpoint).
        let mut chip_half = Ymf278b::new();
        chip_half.write_wave_reg_mem(0x08, 2, &mut rom);
        chip_half.write_wave_reg(0x20, 0x00);
        chip_half.write_wave_reg(0x38, 0x00); // Oct = 0 (0.5x sample/tick)
        chip_half.write_wave_reg(0x50, 0x01);
        chip_half.write_wave_reg(0x68, 0x80);
        let (h0, _) = chip_half.step_sample(&rom); // pos 0.0 -> +20000
        let (h1, _) = chip_half.step_sample(&rom); // pos 0.5 -> midpoint ~0
        let (h2, _) = chip_half.step_sample(&rom); // pos 1.0 -> -20000
        assert!(h0 > 4000, "half-rate s0={h0}");
        assert!(h1.abs() < 10, "half-rate midpoint s1={h1}");
        assert!(h2 < -4000, "half-rate s2={h2}");
    }

    #[test]
    fn envelope_damp_panning_and_memory_rw() {
        let mut rom = vec![0u8; 0x2000];
        // Constant DC +24000 16-bit wave at 0x1000.
        rom[0x1000..0x1002].copy_from_slice(&24000i16.to_be_bytes());
        write_wave_header(
            &mut rom,
            0,
            SampleBits::Bits16,
            0x1000,
            0,
            1,
            15,
            0,
            0,
            0,
            15,
            10,
            0,
            0,
            0,
        );

        let mut chip = Ymf278b::new();
        // Verify Device ID and external memory write/read via 0x02..=0x06.
        chip.write_port(4, 0x02);
        chip.write_port(5, 0x01); // MA = 1
        assert_eq!(chip.read_port_mem(5, &rom) & 0xE0, DEVICE_ID);
        chip.write_wave_reg(0x03, 0x00);
        chip.write_wave_reg(0x04, 0x18);
        chip.write_wave_reg(0x05, 0x00); // addr = 0x1800
        chip.write_wave_reg_mem(0x06, 0xAB, &mut rom);
        chip.write_wave_reg_mem(0x06, 0xCD, &mut rom);
        assert_eq!(rom[0x1800], 0xAB);
        assert_eq!(rom[0x1801], 0xCD);
        chip.write_wave_reg(0x05, 0x00);
        assert_eq!(chip.read_wave_reg(0x06, &rom), 0xAB);
        assert_eq!(chip.read_wave_reg(0x06, &rom), 0xCD);

        // Hard-left pan (0x9) vs hard-right pan (0x7) vs mute (0x8).
        chip.write_wave_reg_mem(0x08, 0, &mut rom);
        chip.write_wave_reg(0x50, 0x01); // TL=0, LD=1
        chip.write_wave_reg(0x68, 0x89); // Key-on, pan = 0x9 (hard left)
        let (l, r) = chip.step_sample(&rom);
        assert!(l > 4000 && r == 0, "hard left expected (l>0, r=0), got ({l}, {r})");

        chip.write_wave_reg(0x68, 0x87); // pan = 0x7 (hard right)
        let (l, r) = chip.step_sample(&rom);
        assert!(l == 0 && r > 4000, "hard right expected (l=0, r>0), got ({l}, {r})");

        chip.write_wave_reg(0x68, 0x88); // pan = 0x8 (silent)
        let (l, r) = chip.step_sample(&rom);
        assert_eq!((l, r), (0, 0));

        // Release with DAMP=1 decays quickly to Off.
        chip.write_wave_reg(0x68, 0x40); // Key-off, DAMP=1, center pan
        for _ in 0..600 {
            chip.step_sample(&rom);
        }
        assert_eq!(chip.voices[0].env_state, WaveEnvState::Off);
    }

    #[test]
    fn relocated_wave_header_lfo_and_level_direct() {
        // Test Wave Table Header relocation (WTH = 1 -> 0x08_0000 for waves 384..=511).
        let mut rom = vec![0u8; 0x08_1000];
        let hdr_base = 0x08_0000usize; // wave 384 at WTH = 1
        rom[0x08_0100..0x08_0102].copy_from_slice(&20000i16.to_be_bytes());
        write_wave_header(
            &mut rom,
            hdr_base,
            SampleBits::Bits16,
            0x08_0100,
            0,
            1,
            15,
            0,
            0,
            0,
            15,
            10,
            7, // fast LFO
            4, // vibrato
            7, // strong AM tremolo
        );

        let mut chip = Ymf278b::new();
        chip.write_wave_reg(0x02, 1 << 2); // WTH = 1
        // Wave 384 = 0x180 -> bit 8 in reg 0x20, low byte 0x80 in reg 0x08.
        chip.write_wave_reg(0x20, 0x01); // wave_num bit 8 = 1
        chip.write_wave_reg_mem(0x08, 0x80, &mut rom); // wave_num low = 0x80 -> 384
        assert_eq!(chip.voices[0].start_addr, 0x08_0100);

        chip.write_wave_reg(0x50, 0x01); // TL = 0, LD = 1
        chip.write_wave_reg(0x68, 0x80); // Key-on

        // Collect 8000 samples (~180 ms) to observe AM tremolo modulation across LFO cycle.
        let mut out = vec![(0i16, 0i16); 8000];
        chip.step_samples(&rom, &mut out);
        let min_l = out.iter().map(|&(l, _)| l).min().unwrap_or(0);
        let max_l = out.iter().map(|&(l, _)| l).max().unwrap_or(0);
        assert!(
            max_l > min_l * 2,
            "AM tremolo should modulate amplitude: min={min_l}, max={max_l}"
        );

        // Smooth TL slewing (LD = 0): writing TL=64 should not jump immediately.
        chip.write_wave_reg(0x50, 64 << 1); // TL = 64, LD = 0
        assert_eq!(chip.voices[0].tl_current, 0);
        for _ in 0..400 {
            chip.step_sample(&rom);
        }
        assert!(chip.voices[0].tl_current > 0 && chip.voices[0].tl_current < (64 << 2));

        // PCM mute via register 0xF9 silences wavetable output.
        chip.write_wave_reg(0xF9, 0x3F);
        assert_eq!(chip.step_sample(&rom), (0, 0));
    }

    #[test]
    fn savestate_roundtrip_and_corruption_rejection() {
        let mut rom = vec![0u8; 0x2000];
        rom[0x1000..0x1002].copy_from_slice(&16000i16.to_be_bytes());
        rom[0x1002..0x1004].copy_from_slice(&(-16000i16).to_be_bytes());
        write_wave_header(
            &mut rom,
            0,
            SampleBits::Bits16,
            0x1000,
            0,
            2,
            12,
            4,
            3,
            2,
            10,
            8,
            3,
            2,
            2,
        );

        let mut chip = Ymf278b::new();
        chip.write_fm_reg(1, 0x05, 0x03);
        chip.write_wave_reg_mem(0x08, 0, &mut rom);
        chip.write_wave_reg(0x20, 0x40);
        chip.write_wave_reg(0x38, 0x10);
        chip.write_wave_reg(0x50, 0x10);
        chip.write_wave_reg(0x68, 0x80);

        for _ in 0..50 {
            chip.step_sample(&rom);
        }

        let mut save_io = StateIo::save();
        chip.state(&mut save_io);
        assert!(save_io.failed().is_none());
        let saved = save_io.into_bytes();

        let mut restored = Ymf278b::new();
        let mut load_io = StateIo::load(saved);
        restored.state(&mut load_io);
        assert!(load_io.failed().is_none());

        // Subsequent synthesized samples must match bit-for-bit.
        for _ in 0..100 {
            assert_eq!(chip.step_sample(&rom), restored.step_sample(&rom));
        }

        // Reject invalid voice state on load.
        let mut bad = chip.clone();
        bad.voices[0].end_len = 0; // violates 1..=65536 invariant
        let mut bad_save = StateIo::save();
        bad.state(&mut bad_save);
        let bad_bytes = bad_save.into_bytes();
        let mut check = Ymf278b::new();
        let mut bad_load = StateIo::load(bad_bytes);
        check.state(&mut bad_load);
        assert!(bad_load.failed().is_some());
    }

    #[test]
    fn the_fm_sections_timer_1_steps_every_80_8_microseconds() {
        let mut ymf = Ymf278b::new();
        ymf.write_fm_reg(0, 0x02, 256u16.wrapping_sub(250) as u8);
        ymf.write_fm_reg(0, 0x04, 0x01);
        let expected = ymf.samples_to_irq();
        let mut n = 0;
        while !ymf.irq() {
            ymf.step_sample(&[] as &[u8]);
            n += 1;
        }
        assert_eq!(expected, Some(n));
        // 250 steps are 20.2 ms: 891 samples of 44.1 kHz.
        assert_eq!(n, 891);
        assert_eq!(ymf.samples_to_irq(), None);
    }

    /// Samples until voice 0 ends, with its header's envelope.
    fn samples_to_end(d1r: u8, rc: u8, oct: u8, pseudo_reverb: bool) -> u32 {
        let mut rom = vec![0u8; 0x200];
        rom[0x100..0x102].copy_from_slice(&16000i16.to_be_bytes());
        write_wave_header(
            &mut rom,
            0,
            SampleBits::Bits16,
            0x100,
            0,
            1,
            15,
            d1r,
            15,
            d1r,
            rc,
            15,
            0,
            0,
            0,
        );
        let mut chip = Ymf278b::new();
        chip.write_wave_reg_mem(0x08, 0, &mut rom);
        chip.write_wave_reg(0x38, oct << 4 | u8::from(pseudo_reverb) << 3);
        chip.write_wave_reg(0x50, 1);
        chip.write_wave_reg(0x68, 0x80);
        let mut n = 0;
        while chip.voices[0].env_state != WaveEnvState::Off {
            chip.step_sample(&rom);
            n += 1;
        }
        n
    }

    #[test]
    fn a_voice_decays_48_db_at_its_rate_and_ends() {
        // Rate 32: a step of 0.09375 dB every 8 samples of 8, half the time.
        let rate_32 = samples_to_end(8, 15, 0, false);
        assert!(rate_32.abs_diff(8_192) < 16, "{rate_32}");
        // Four rates up is twice as fast, and so are two octaves with rate correction.
        assert!(samples_to_end(9, 15, 0, false).abs_diff(rate_32 / 2) < 16);
        assert!(samples_to_end(8, 0, 2, false).abs_diff(rate_32 / 2) < 16);
        // Octaves below zero slow it.
        assert!(samples_to_end(8, 0, 0xE, false).abs_diff(rate_32 * 2) < 16);
    }

    #[test]
    fn pseudo_reverb_holds_a_voice_from_18_db_down() {
        let plain = samples_to_end(8, 15, 0, false);
        // 18 dB as before, then 30 dB at 2 dB a second.
        let held = samples_to_end(8, 15, 0, true);
        assert!(held > plain * 60 && held.abs_diff(plain * 3 / 8 + 655_360) < 5_000, "{held}");
    }

    #[test]
    fn two_12_bit_samples_share_the_middle_byte_low_half_first() {
        let mut rom = vec![0u8; 0x200];
        rom[0x100..0x103].copy_from_slice(&[0x12, 0x63, 0x45]);
        write_wave_header(
            &mut rom,
            0,
            SampleBits::Bits12,
            0x100,
            0,
            2,
            15,
            0,
            0,
            0,
            15,
            15,
            0,
            0,
            0,
        );
        let mut voice = WaveVoice::new();
        voice.load_header(&rom, 0);
        assert_eq!(voice.fetch_sample(&rom, 0), 0x1230);
        assert_eq!(voice.fetch_sample(&rom, 1), 0x4560);
    }
}
