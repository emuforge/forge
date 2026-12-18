//! Ensoniq ES5505 (OTIS) and ES5506 (OTTO) 32-voice wavetable synthesizers with ES5510 ESP DSP.
//!
//! Features:
//! - Selectable silicon variant:
//!   - [`Variant::Es5505`] (OTIS): 16-bit paged register bus (`0x00..=0x0F`, page register `0x0F`),
//!     32 voices, 4 stereo channel pairs, 16-bit linear PCM across up to 4 banks, 9-bit fractional
//!     phase accumulator, 2-pole cascaded resonant filter (`K1`/`K2`), and 8-bit log L/R volumes;
//!   - [`Variant::Es5506`] (OTTO): 8-bit 64-byte paged register bus (`0x00..=0x3F`, 16 x 32-bit
//!     big-endian registers with page register `0x0F`), 32 voices, 6 stereo channel pairs,
//!     16-bit linear or 8-bit compressed PCM across 4 banks, 11-bit fractional phase accumulator,
//!     16-bit `K1`/`K2` filter, and hardware volume/filter ramp envelopes (`EC`, `LVRAMP`,
//!     `RVRAMP`, `K1RAMP`, `K2RAMP`);
//! - Forward, reverse, looping, and bidirectional (ping-pong) playback with linear interpolation;
//! - Per-voice IRQ generation (`IRQE`/`IRQ`) and `IRQV` vector readback/clear;
//! - Companion Ensoniq ES5510 (ESP) DSP in [`es5510`] with host register interface and dry/wet
//!   pass-through;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero heap allocations in `step_sample`, and
//!   `forge-state` serialization (`E55X` v1 / `E510` v1).
//!
//! Sources (facts only): Ensoniq *ES5505 (OTIS)*, *ES5506 (OTTO)*, and *ES5510 (ESP Rev. 2.4)*
//! Technical Specifications.

#![forbid(unsafe_code)]

pub mod es5510;
mod state;

/// Number of hardware wavetable voices (32 on both ES5505 and ES5506).
pub const NUM_VOICES: usize = 32;

/// Number of stereo output channel pairs on ES5505 (4 pairs = 8 mono outputs).
pub const ES5505_CHANNELS: usize = 4;

/// Number of stereo output channel pairs on ES5506 (6 pairs = 12 mono outputs).
pub const ES5506_CHANNELS: usize = 6;

/// Fractional accumulator bits on ES5505 (20.9 fixed point).
pub const ES5505_FRAC_BITS: u32 = 9;

/// Fractional accumulator bits on ES5506 (21.11 fixed point).
pub const ES5506_FRAC_BITS: u32 = 11;

/// Common and variant-specific Control Register (`CR`) bit masks.
pub mod cr {
    /// Bit 0: `STOP0` (voice stopped by CPU or end-of-sample). Both `STOP0` and `STOP1` must be 0 to run.
    pub const STOP0: u16 = 0x0001;
    /// Bit 1: `STOP1` (voice stopped by CPU). Both `STOP0` and `STOP1` must be 0 to run.
    pub const STOP1: u16 = 0x0002;
    /// Bit 2 (ES5506): `LEI` (loop end ignore / envelope loop control).
    pub const LEI: u16 = 0x0004;
    /// Bit 3: `LPE` (loop enable).
    pub const LPE: u16 = 0x0008;
    /// Bit 4: `BLE` (bidirectional / ping-pong loop enable).
    pub const BLE: u16 = 0x0010;
    /// Bit 5: `IRQE` (interrupt enable on loop/stop boundary).
    pub const IRQE: u16 = 0x0020;
    /// Bit 6: `DIR` (playback direction: `0` = forward, `1` = reverse).
    pub const DIR: u16 = 0x0040;
    /// Bit 7: `IRQ` (interrupt pending flag).
    pub const IRQ: u16 = 0x0080;
    /// Bits 9..8: `LP` filter mode select (`LP3` = bit 8, `LP4` = bit 9).
    pub const LP_MASK: u16 = 0x0300;
    /// Bit 8: `LP3` (0 = low-pass stage 3, 1 = high-pass stage 3).
    pub const LP3: u16 = 0x0100;
    /// Bit 9: `LP4` (0 = low-pass stage 4, 1 = high-pass stage 4).
    pub const LP4: u16 = 0x0200;
    /// Bits 11..10 (ES5505): `CA` stereo channel pair assign (`0..=3`).
    pub const ES5505_CA_MASK: u16 = 0x0C00;
    /// Bits 13..12 (ES5505): `BS` external bank select (`0..=3`).
    pub const ES5505_BS_MASK: u16 = 0x3000;
    /// Bits 12..10 (ES5506): `CA` stereo channel pair assign (`0..=5`).
    pub const ES5506_CA_MASK: u16 = 0x1C00;
    /// Bit 13 (ES5506): `CMPD` (`1` = 8-bit compressed PCM, `0` = 16-bit linear PCM).
    pub const ES5506_CMPD: u16 = 0x2000;
    /// Bits 15..14 (ES5506): `BS` external bank select (`0..=3`).
    pub const ES5506_BS_MASK: u16 = 0xC000;
}

/// Ensoniq synthesizer silicon variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// Ensoniq ES5505 (OTIS): 16-bit register interface, 4 stereo pairs, 9-bit frac.
    Es5505,
    /// Ensoniq ES5506 (OTTO): 8-bit paged 32-bit registers, 6 stereo pairs, 11-bit frac, ramps, 8-bit CMPD.
    Es5506,
}

/// Byte order of 16-bit linear PCM words in external sample ROM slices.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleEndian {
    /// Big-endian 16-bit signed words (default for 68000-family arcade boards).
    Big,
    /// Little-endian 16-bit signed words.
    Little,
}

/// Decodes an Ensoniq ES5506 8-bit compressed floating-point sample byte (`CMPD = 1`) into a
/// signed 16-bit linear PCM sample.
///
/// Format: bit 7 = sign, bits 6..4 = 3-bit exponent (`0..=7`), bits 3..0 = 4-bit mantissa.
#[inline]
#[must_use]
pub const fn decode_compressed(byte: u8) -> i16 {
    let sign = (byte & 0x80) != 0;
    let exp = ((byte >> 4) & 0x07) as u32;
    let mant = (byte & 0x0F) as i32;
    let mag = if exp == 0 { mant << 4 } else { (((0x10 | mant) << exp) - 0x10) << 3 };
    let clamped = if mag > 32767 { 32767 } else { mag };
    if sign { -clamped as i16 } else { clamped as i16 }
}

/// Converts a 16-bit Ensoniq logarithmic volume register (`LVOL`/`RVOL`) into a 16-bit linear
/// gain (`0..=65535`).
///
/// The top 4 bits (`15..12`) specify the exponent (`0..=15`) and the next 8 bits (`11..4`)
/// specify the mantissa (`0..=255`). On ES5505, only the top 8 bits (`15..8`) are writable,
/// leaving bits `7..0` zero.
#[inline]
#[must_use]
pub const fn volume_to_linear(vol16: u16) -> u16 {
    let top12 = vol16 >> 4;
    if top12 == 0 {
        return 0;
    }
    let exp = (top12 >> 8) as u32;
    let mant = 0x0100u32 | ((top12 & 0x00FF) as u32);
    let linear = (mant << exp) >> 8;
    if linear > 0xFFFF { 0xFFFF } else { linear as u16 }
}

/// Builds a 4096-entry compile-time volume lookup table indexed by `vol16 >> 4`.
const fn build_volume_table() -> [u16; 4096] {
    let mut lut = [0u16; 4096];
    let mut i = 0usize;
    while i < 4096 {
        lut[i] = volume_to_linear((i as u16) << 4);
        i += 1;
    }
    lut
}

/// Precomputed 4096-entry logarithmic volume lookup table.
const VOLUME_TABLE: [u16; 4096] = build_volume_table();

/// Per-voice wavetable oscillator, 2-pole filter, and envelope ramp state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Voice {
    /// Voice control register (`CR`).
    pub control: u16,
    /// Frequency count (`FC`): 16-bit 6.9 on ES5505, 17-bit 6.11 on ES5506.
    pub freqcount: u32,
    /// Loop start address in fixed-point accumulator format.
    pub start: u32,
    /// Loop end address in fixed-point accumulator format.
    pub end: u32,
    /// Current phase accumulator (`20.9` on ES5505, `21.11` on ES5506).
    pub accum: u32,
    /// Left volume register (`LVOL`, 16-bit).
    pub lvol: u16,
    /// Right volume register (`RVOL`, 16-bit).
    pub rvol: u16,
    /// Left volume ramp register (`LVRAMP`, ES5506).
    pub lvramp: i16,
    /// Right volume ramp register (`RVRAMP`, ES5506).
    pub rvramp: i16,
    /// Envelope ramp countdown (`EC`, 12-bit, ES5506).
    pub ecount: u16,
    /// Filter coefficient K2 (16-bit unsigned; `0xFFFF` = open / bypass).
    pub k2: u16,
    /// Filter coefficient K2 ramp register (`K2RAMP`, ES5506; bit 0 = slow `/8` mode).
    pub k2ramp: i16,
    /// Filter coefficient K1 (16-bit unsigned; `0xFFFF` = open / bypass).
    pub k1: u16,
    /// Filter coefficient K1 ramp register (`K1RAMP`, ES5506; bit 0 = slow `/8` mode).
    pub k1ramp: i16,
    /// Filter stage 4 previous output `O4(n-1)`.
    pub o4n1: i32,
    /// Filter stage 3 previous-2 output `O3(n-2)`.
    pub o3n2: i32,
    /// Filter stage 3 previous-1 output `O3(n-1)`.
    pub o3n1: i32,
    /// Filter stage 2 previous-2 output `O2(n-2)`.
    pub o2n2: i32,
    /// Filter stage 2 previous-1 output `O2(n-1)`.
    pub o2n1: i32,
    /// Filter stage 1 previous output `O1(n-1)`.
    pub o1n1: i32,
}

impl Default for Voice {
    fn default() -> Self {
        Self {
            control: cr::STOP0 | cr::STOP1,
            freqcount: 0,
            start: 0,
            end: 0,
            accum: 0,
            lvol: 0,
            rvol: 0,
            lvramp: 0,
            rvramp: 0,
            ecount: 0,
            k2: 0xFFFF,
            k2ramp: 0,
            k1: 0xFFFF,
            k1ramp: 0,
            o4n1: 0,
            o3n2: 0,
            o3n1: 0,
            o2n2: 0,
            o2n1: 0,
            o1n1: 0,
        }
    }
}

impl Voice {
    /// Returns `true` when neither `STOP0` nor `STOP1` is set.
    #[inline(always)]
    #[must_use]
    pub const fn is_running(&self) -> bool {
        (self.control & (cr::STOP0 | cr::STOP1)) == 0
    }

    /// Applies the 4-pole Ensoniq filter.
    ///
    /// ES5506: poles 1 and 2 are low-pass with `K1`; `LP3`/`LP4` pick poles 3 and 4: neither
    /// set = high-pass, high-pass (`K2`); `LP3` = low-pass (`K1`), high-pass (`K2`); `LP4` =
    /// low-pass, low-pass (`K2`); both = low-pass (`K1`), low-pass (`K2`).
    /// ES5505: this crate's own convention, which a board maps the chip's bits onto: poles 1
    /// and 2 are low-pass with `K2`; poles 3 and 4 use `K1`, low-pass while `LP3`/`LP4` is clear
    /// and high-pass while set.
    /// A high-pass pole is `y = x - x[n-1] + K * y[n-1]`, its product rounded toward zero so
    /// that it settles at 0 and removes DC.
    #[inline]
    fn apply_filter(&mut self, variant: Variant, input: i32) -> i32 {
        let lp_mode = (self.control & cr::LP_MASK) >> 8;
        let k2 = i64::from(self.k2);
        let k1 = i64::from(self.k1);
        let all_low_pass = match variant {
            Variant::Es5505 => 0,
            Variant::Es5506 => 3,
        };

        // Bypass fast path: all four poles low-pass and both coefficients fully open.
        if lp_mode == all_low_pass && self.k1 >= 0xFFF0 && self.k2 >= 0xFFF0 {
            self.o1n1 = input;
            self.o2n2 = self.o2n1;
            self.o2n1 = input;
            self.o3n2 = self.o3n1;
            self.o3n1 = input;
            self.o4n1 = input;
            return input;
        }

        let lp = |prev: i32, x: i32, k: i64| prev + (((i64::from(x - prev) * k) >> 16) as i32);
        let hp = |prev_out: i32, x: i32, prev_x: i32, k: i64| {
            (x - prev_x) + ((i64::from(prev_out) * k / 0x1_0000) as i32)
        };
        let (k12, k3_lp, k3_hp, k4) = match variant {
            Variant::Es5505 => (k2, k1, k1, k1),
            Variant::Es5506 => (k1, if lp_mode == 2 { k2 } else { k1 }, k2, k2),
        };
        let (pole3_low, pole4_low) = match variant {
            Variant::Es5505 => ((lp_mode & 1) == 0, (lp_mode & 2) == 0),
            Variant::Es5506 => (lp_mode != 0, (lp_mode & 2) != 0),
        };

        self.o1n1 = lp(self.o1n1, input, k12).clamp(-32768, 32767);

        let prev_o2 = self.o2n1;
        self.o2n2 = prev_o2;
        self.o2n1 = lp(self.o2n1, self.o1n1, k12).clamp(-32768, 32767);

        let o3 = if pole3_low {
            lp(self.o3n1, self.o2n1, k3_lp)
        } else {
            hp(self.o3n1, self.o2n1, prev_o2, k3_hp)
        };
        let prev_o3 = self.o3n1;
        self.o3n2 = prev_o3;
        self.o3n1 = o3.clamp(-32768, 32767);

        let o4 = if pole4_low {
            lp(self.o4n1, self.o3n1, k4)
        } else {
            hp(self.o4n1, self.o3n1, prev_o3, k4)
        };
        self.o4n1 = o4.clamp(-32768, 32767);
        self.o4n1
    }

    /// Steps ES5506 hardware volume and filter coefficient ramps when `ecount > 0`.
    #[inline]
    fn step_es5506_ramps(&mut self, ramp_tick: u8) {
        if self.ecount == 0 {
            return;
        }
        self.ecount -= 1;

        // LVRAMP / RVRAMP: signed top 8 bits added to 16-bit volume.
        let lv_delta = i32::from(self.lvramp >> 8);
        self.lvol = (i32::from(self.lvol) + lv_delta).clamp(0, 0xFFFF) as u16;
        let rv_delta = i32::from(self.rvramp >> 8);
        self.rvol = (i32::from(self.rvol) + rv_delta).clamp(0, 0xFFFF) as u16;

        // K1RAMP / K2RAMP: signed top 8 bits; bit 0 = slow mode (update every 8 samples).
        let slow_tick = (ramp_tick & 7) == 0;
        if (self.k1ramp & 1) == 0 || slow_tick {
            let d = i32::from(self.k1ramp >> 8);
            self.k1 = (i32::from(self.k1) + d).clamp(0, 0xFFFF) as u16;
        }
        if (self.k2ramp & 1) == 0 || slow_tick {
            let d = i32::from(self.k2ramp >> 8);
            self.k2 = (i32::from(self.k2) + d).clamp(0, 0xFFFF) as u16;
        }
    }

    /// Advances one voice by one native sample using an external sample fetcher
    /// `fetch(bank, sample_idx) -> i32`, returning `(channel_pair, left, right)`.
    fn step_with<F: FnMut(u8, u32) -> i32>(
        &mut self,
        variant: Variant,
        ramp_tick: u8,
        mut fetch: F,
    ) -> (usize, i32, i32) {
        let ch = match variant {
            Variant::Es5505 => usize::from((self.control & cr::ES5505_CA_MASK) >> 10),
            Variant::Es5506 => {
                let raw = usize::from((self.control & cr::ES5506_CA_MASK) >> 10);
                if raw < ES5506_CHANNELS { raw } else { 0 }
            }
        };

        if !self.is_running() {
            return (ch, 0, 0);
        }

        if variant == Variant::Es5506 {
            self.step_es5506_ramps(ramp_tick);
        }

        let bank = match variant {
            Variant::Es5505 => ((self.control & cr::ES5505_BS_MASK) >> 12) as u8,
            Variant::Es5506 => ((self.control & cr::ES5506_BS_MASK) >> 14) as u8,
        };
        let frac_bits = match variant {
            Variant::Es5505 => ES5505_FRAC_BITS,
            Variant::Es5506 => ES5506_FRAC_BITS,
        };
        let frac_mask = (1u32 << frac_bits) - 1;
        let reverse = (self.control & cr::DIR) != 0;
        let looping = (self.control & cr::LPE) != 0;
        let bidir = (self.control & cr::BLE) != 0;

        // Fetch and linearly interpolate current sample.
        let int_idx = self.accum >> frac_bits;
        let frac = (self.accum & frac_mask) as i32;
        let s0 = fetch(bank, int_idx);
        let sample = if frac == 0 {
            s0
        } else {
            let next_idx =
                if !reverse { int_idx.wrapping_add(1) } else { int_idx.saturating_sub(1) };
            let s1 = fetch(bank, next_idx);
            s0 + (((s1 - s0) * frac) >> frac_bits)
        };

        // Advance phase accumulator.
        let step = match variant {
            Variant::Es5505 => u64::from(self.freqcount >> 1),
            Variant::Es5506 => u64::from(self.freqcount),
        };
        let cur = u64::from(self.accum);
        let start = u64::from(self.start);
        let end = u64::from(self.end);

        if !reverse {
            let next = cur + step;
            if end > start && next >= end {
                if (self.control & cr::IRQE) != 0 {
                    self.control |= cr::IRQ;
                }
                if looping {
                    if bidir {
                        self.control |= cr::DIR;
                        let overshoot = next - end;
                        self.accum = end.saturating_sub(overshoot).max(start) as u32;
                    } else {
                        let span = end - start;
                        self.accum = (start + ((next - start) % span)) as u32;
                    }
                } else {
                    self.accum = end as u32;
                    self.control |= cr::STOP0;
                }
            } else {
                self.accum = next as u32;
            }
        } else if end > start && cur <= start + step {
            if (self.control & cr::IRQE) != 0 {
                self.control |= cr::IRQ;
            }
            if looping {
                if bidir {
                    self.control &= !cr::DIR;
                    let overshoot = (start + step) - cur;
                    self.accum = (start + overshoot).min(end) as u32;
                } else {
                    let span = end - start;
                    let under = (start + step) - cur;
                    self.accum = (end - (under % span)).clamp(start, end) as u32;
                }
            } else {
                self.accum = start as u32;
                self.control |= cr::STOP0;
            }
        } else {
            self.accum = cur.wrapping_sub(step) as u32;
        }

        // Apply 2-pole resonant filter and stereo logarithmic volumes.
        let filtered = self.apply_filter(variant, sample);
        let lgain = i64::from(VOLUME_TABLE[usize::from(self.lvol >> 4)]);
        let rgain = i64::from(VOLUME_TABLE[usize::from(self.rvol >> 4)]);
        let left = ((i64::from(filtered) * lgain) >> 16) as i32;
        let right = ((i64::from(filtered) * rgain) >> 16) as i32;
        (ch, left, right)
    }
}

/// Ensoniq ES5505 (OTIS) / ES5506 (OTTO) 32-voice wavetable sound synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Es550x {
    /// Active chip silicon variant (`Es5505` or `Es5506`).
    pub variant: Variant,
    /// Byte order for 16-bit linear PCM sample words.
    pub sample_endian: SampleEndian,
    /// Current register page (`0..=127`, written via register `0x0F`).
    pub page: u8,
    /// Active voice count register `ACT` (`0..=31` -> `1..=32` active voices).
    pub active_voices: u8,
    /// Global mode register (`MODE`, ES5506).
    pub mode: u8,
    /// Serial interface mode register (`SERMODE`, ES5505).
    pub sermode: u16,
    /// Potentiometer / Host A/D register (`PAR`).
    pub par: u16,
    /// Wait-state control register (`W_ST`).
    pub w_st: u16,
    /// Global `DBL` register (ES5505).
    pub dbl: u16,
    /// Global `LBA` register (ES5505).
    pub lba: u16,
    /// Global `DP` register (ES5505).
    pub dp: u16,
    /// Global `IR` register (ES5505).
    pub ir: u16,
    /// 32-bit write assembly latch for ES5506 8-bit host writes.
    pub write_latch: u32,
    /// 32-bit read latch for ES5506 8-bit host reads.
    pub read_latch: u32,
    /// Sample counter modulo 8 for ES5506 slow filter ramps.
    pub ramp_tick: u8,
    /// Last output samples for each of the 6 stereo channel pairs (`0..4` used on ES5505).
    pub channel_out: [(i16, i16); ES5506_CHANNELS],
    /// 32 wavetable voices.
    pub voices: [Voice; NUM_VOICES],
}

/// Convenience alias for an ES5505 (OTIS) synthesizer.
pub type Es5505 = Es550x;

/// Convenience alias for an ES5506 (OTTO) synthesizer.
pub type Es5506 = Es550x;

impl Default for Es550x {
    fn default() -> Self {
        Self::new(Variant::Es5505)
    }
}

impl Es550x {
    /// Creates a freshly reset synthesizer for the specified [`Variant`].
    #[must_use]
    pub fn new(variant: Variant) -> Self {
        Self {
            variant,
            sample_endian: SampleEndian::Big,
            page: 0,
            active_voices: (NUM_VOICES - 1) as u8,
            mode: 0,
            sermode: 0,
            par: 0,
            w_st: 0,
            dbl: 0,
            lba: 0,
            dp: 0,
            ir: 0,
            write_latch: 0,
            read_latch: 0,
            ramp_tick: 0,
            channel_out: [(0, 0); ES5506_CHANNELS],
            voices: core::array::from_fn(|_| Voice::default()),
        }
    }

    /// Creates a freshly reset Ensoniq ES5505 (OTIS).
    #[must_use]
    pub fn new_es5505() -> Self {
        Self::new(Variant::Es5505)
    }

    /// Creates a freshly reset Ensoniq ES5506 (OTTO).
    #[must_use]
    pub fn new_es5506() -> Self {
        Self::new(Variant::Es5506)
    }

    /// Resets all voices and registers while preserving [`Variant`] and [`SampleEndian`].
    pub fn reset(&mut self) {
        let variant = self.variant;
        let endian = self.sample_endian;
        *self = Self::new(variant);
        self.sample_endian = endian;
    }

    /// Returns the active [`Variant`].
    #[must_use]
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    /// Configures the byte order used when fetching 16-bit PCM sample words from `regions`.
    pub fn set_sample_endian(&mut self, endian: SampleEndian) {
        self.sample_endian = endian;
    }

    /// Returns the configured [`SampleEndian`].
    #[must_use]
    pub const fn sample_endian(&self) -> SampleEndian {
        self.sample_endian
    }

    /// Returns the active register page (`0..=127`).
    #[must_use]
    pub const fn page(&self) -> u8 {
        self.page
    }

    /// Returns the number of active voices (`1..=32`).
    #[must_use]
    pub const fn active_voice_count(&self) -> usize {
        ((self.active_voices & 0x1F) as usize) + 1
    }

    /// Returns `true` if any active voice currently has its `IRQ` pending bit set.
    #[must_use]
    pub fn irq_pending(&self) -> bool {
        let limit = self.active_voice_count();
        self.voices[..limit].iter().any(|v| (v.control & cr::IRQ) != 0)
    }

    /// Polls `IRQV`: returns the lowest-indexed active voice with `IRQ` pending (bit 7 = 0,
    /// bits 4..0 = voice index) and clears that voice's `IRQ` flag, or returns `0x80` if none.
    pub fn poll_irqv(&mut self) -> u8 {
        let limit = self.active_voice_count();
        for (idx, voice) in self.voices[..limit].iter_mut().enumerate() {
            if (voice.control & cr::IRQ) != 0 {
                voice.control &= !cr::IRQ;
                return (idx as u8) & 0x1F;
            }
        }
        0x80
    }

    /// Reads a 16-bit register from the ES5505 (OTIS) host bus (`offset & 0x0F`).
    ///
    /// Global registers `0x0D` (`ACT`), `0x0E` (`IRQV`), and `0x0F` (`PAGE`) are accessible
    /// across all pages per the Ensoniq ES5505 datasheet.
    pub fn read_u16(&mut self, offset: u8) -> u16 {
        let reg = offset & 0x0F;
        match reg {
            0x0D => return u16::from(self.active_voices),
            0x0E => return u16::from(self.poll_irqv()),
            0x0F => return u16::from(self.page),
            _ => {}
        }
        let page = self.page;
        if page < 0x20 {
            let v = &self.voices[usize::from(page)];
            match reg {
                0x00 => v.control,
                0x01 => (v.freqcount & 0xFFFF) as u16,
                0x02 => (v.start >> 16) as u16,
                0x03 => (v.start & 0xFFFF) as u16,
                0x04 => (v.end >> 16) as u16,
                0x05 => (v.end & 0xFFFF) as u16,
                0x06 => v.k2,
                0x07 => v.k1,
                0x08 => v.lvol & 0xFF00,
                0x09 => v.rvol & 0xFF00,
                0x0A => (v.accum >> 16) as u16,
                0x0B => (v.accum & 0xFFFF) as u16,
                _ => 0,
            }
        } else if page < 0x40 {
            let v = &self.voices[usize::from(page - 0x20)];
            match reg {
                0x00 => v.control,
                0x01 => v.o4n1 as i16 as u16,
                0x02 => v.o3n2 as i16 as u16,
                0x03 => v.o3n1 as i16 as u16,
                0x04 => v.o2n2 as i16 as u16,
                0x05 => v.o2n1 as i16 as u16,
                0x06 => v.o1n1 as i16 as u16,
                0x07 => self.w_st,
                0x08 => self.dbl,
                0x09 => self.lba,
                0x0A => self.dp,
                0x0B => self.ir,
                _ => 0,
            }
        } else if page == 0x40 {
            match reg {
                0x00 => self.channel_out[0].0 as u16,
                0x01 => self.channel_out[0].1 as u16,
                0x02 => self.channel_out[1].0 as u16,
                0x03 => self.channel_out[1].1 as u16,
                0x04 => self.channel_out[2].0 as u16,
                0x05 => self.channel_out[2].1 as u16,
                0x06 => self.channel_out[3].0 as u16,
                0x07 => self.channel_out[3].1 as u16,
                0x08 => self.sermode,
                0x09 => self.par,
                0x0A => self.ir,
                _ => 0,
            }
        } else {
            0
        }
    }

    /// Writes a 16-bit register on the ES5505 (OTIS) host bus (`offset & 0x0F`).
    ///
    /// Global registers `0x0D` (`ACT`) and `0x0F` (`PAGE`) are writable across all pages
    /// (`0x0E` `IRQV` is read-only) per the Ensoniq ES5505 datasheet.
    pub fn write_u16(&mut self, offset: u8, val: u16) {
        let reg = offset & 0x0F;
        match reg {
            0x0D => {
                self.active_voices = (val & 0x1F) as u8;
                return;
            }
            0x0E => return,
            0x0F => {
                self.page = (val & 0x7F) as u8;
                return;
            }
            _ => {}
        }
        let page = self.page;
        if page < 0x20 {
            let v = &mut self.voices[usize::from(page)];
            match reg {
                0x00 => v.control = val,
                0x01 => v.freqcount = u32::from(val),
                0x02 => v.start = (v.start & 0x0000_FFFF) | (u32::from(val) << 16),
                0x03 => v.start = (v.start & 0xFFFF_0000) | u32::from(val),
                0x04 => v.end = (v.end & 0x0000_FFFF) | (u32::from(val) << 16),
                0x05 => v.end = (v.end & 0xFFFF_0000) | u32::from(val),
                0x06 => v.k2 = val,
                0x07 => v.k1 = val,
                0x08 => v.lvol = val & 0xFF00,
                0x09 => v.rvol = val & 0xFF00,
                0x0A => v.accum = (v.accum & 0x0000_FFFF) | (u32::from(val) << 16),
                0x0B => v.accum = (v.accum & 0xFFFF_0000) | u32::from(val),
                _ => {}
            }
        } else if page < 0x40 {
            let v = &mut self.voices[usize::from(page - 0x20)];
            match reg {
                0x00 => v.control = val,
                0x01 => v.o4n1 = i32::from(val as i16),
                0x02 => v.o3n2 = i32::from(val as i16),
                0x03 => v.o3n1 = i32::from(val as i16),
                0x04 => v.o2n2 = i32::from(val as i16),
                0x05 => v.o2n1 = i32::from(val as i16),
                0x06 => v.o1n1 = i32::from(val as i16),
                0x07 => self.w_st = val,
                0x08 => self.dbl = val,
                0x09 => self.lba = val,
                0x0A => self.dp = val,
                0x0B => self.ir = val,
                _ => {}
            }
        } else if page == 0x40 {
            match reg {
                0x08 => self.sermode = val,
                0x09 => self.par = val,
                0x0A => self.ir = val,
                _ => {}
            }
        }
    }

    /// Reads a 32-bit paged register directly on the ES5506 (OTTO) (`reg & 0x0F`, `0x0F` = `PAGE`).
    pub fn read_reg_u32(&mut self, reg: u8) -> u32 {
        let r = reg & 0x0F;
        if r == 0x0F {
            return u32::from(self.page);
        }
        let page = self.page;
        // Common global registers present across voice pages 0x00..=0x3F.
        if page < 0x40 {
            match r {
                0x0B => return u32::from(self.active_voices),
                0x0C => return u32::from(self.mode),
                0x0D => return u32::from(self.par),
                0x0E => return u32::from(self.poll_irqv()),
                _ => {}
            }
        }
        if page < 0x20 {
            let v = &self.voices[usize::from(page)];
            match r {
                0x00 => u32::from(v.control),
                0x01 => v.freqcount & 0x0001_FFFF,
                0x02 => u32::from(v.lvol),
                0x03 => u32::from(v.lvramp as u16),
                0x04 => u32::from(v.rvol),
                0x05 => u32::from(v.rvramp as u16),
                0x06 => u32::from(v.ecount & 0x0FFF),
                0x07 => u32::from(v.k2),
                0x08 => u32::from(v.k2ramp as u16),
                0x09 => u32::from(v.k1),
                0x0A => u32::from(v.k1ramp as u16),
                _ => 0,
            }
        } else if page < 0x40 {
            let v = &self.voices[usize::from(page - 0x20)];
            match r {
                0x00 => u32::from(v.control),
                0x01 => v.start,
                0x02 => v.end,
                0x03 => v.accum,
                0x04 => (v.o4n1 as u32) & 0x00FF_FFFF,
                0x05 => (v.o3n2 as u32) & 0x00FF_FFFF,
                0x06 => (v.o3n1 as u32) & 0x00FF_FFFF,
                0x07 => (v.o2n2 as u32) & 0x00FF_FFFF,
                0x08 => (v.o2n1 as u32) & 0x00FF_FFFF,
                0x09 => (v.o1n1 as u32) & 0x00FF_FFFF,
                0x0A => u32::from(self.w_st),
                _ => 0,
            }
        } else if page == 0x40 {
            match r {
                0x00..=0x0B => {
                    let pair = usize::from(r >> 1);
                    let sample = if (r & 1) == 0 {
                        self.channel_out[pair].0
                    } else {
                        self.channel_out[pair].1
                    };
                    u32::from(sample as u16)
                }
                0x0C => u32::from(self.mode),
                0x0D => u32::from(self.par),
                0x0E => u32::from(self.poll_irqv()),
                _ => 0,
            }
        } else {
            0
        }
    }

    /// Writes a 32-bit paged register directly on the ES5506 (OTTO) (`reg & 0x0F`, `0x0F` = `PAGE`).
    pub fn write_reg_u32(&mut self, reg: u8, val: u32) {
        let r = reg & 0x0F;
        if r == 0x0F {
            self.page = (val & 0x7F) as u8;
            return;
        }
        let page = self.page;
        if page < 0x40 {
            match r {
                0x0B => {
                    self.active_voices = (val & 0x1F) as u8;
                    return;
                }
                0x0C => {
                    self.mode = (val & 0xFF) as u8;
                    return;
                }
                0x0D => {
                    self.par = (val & 0xFFFF) as u16;
                    return;
                }
                0x0E => return,
                _ => {}
            }
        }
        if page < 0x20 {
            let v = &mut self.voices[usize::from(page)];
            match r {
                0x00 => v.control = (val & 0xFFFF) as u16,
                0x01 => v.freqcount = val & 0x0001_FFFF,
                0x02 => v.lvol = (val & 0xFFFF) as u16,
                0x03 => v.lvramp = (val & 0xFFFF) as u16 as i16,
                0x04 => v.rvol = (val & 0xFFFF) as u16,
                0x05 => v.rvramp = (val & 0xFFFF) as u16 as i16,
                0x06 => v.ecount = (val & 0x0FFF) as u16,
                0x07 => v.k2 = (val & 0xFFFF) as u16,
                0x08 => v.k2ramp = (val & 0xFFFF) as u16 as i16,
                0x09 => v.k1 = (val & 0xFFFF) as u16,
                0x0A => v.k1ramp = (val & 0xFFFF) as u16 as i16,
                _ => {}
            }
        } else if page < 0x40 {
            let v = &mut self.voices[usize::from(page - 0x20)];
            let sext24 = |x: u32| -> i32 {
                let m = x & 0x00FF_FFFF;
                if (m & 0x0080_0000) != 0 { (m | 0xFF00_0000) as i32 } else { m as i32 }
            };
            match r {
                0x00 => v.control = (val & 0xFFFF) as u16,
                0x01 => v.start = val,
                0x02 => v.end = val,
                0x03 => v.accum = val,
                0x04 => v.o4n1 = sext24(val),
                0x05 => v.o3n2 = sext24(val),
                0x06 => v.o3n1 = sext24(val),
                0x07 => v.o2n2 = sext24(val),
                0x08 => v.o2n1 = sext24(val),
                0x09 => v.o1n1 = sext24(val),
                0x0A => self.w_st = (val & 0xFFFF) as u16,
                _ => {}
            }
        } else if page == 0x40 {
            match r {
                0x0C => self.mode = (val & 0xFF) as u8,
                0x0D => self.par = (val & 0xFFFF) as u16,
                _ => {}
            }
        }
    }

    /// Reads one byte from the ES5506 8-bit host bus (`offset & 0x3F`, `HA5..HA0`).
    ///
    /// `reg = (offset >> 2) & 0x0F`, `lane = offset & 3` (big-endian: lane 0 = MSB bits 31..24,
    /// lane 3 = LSB bits 7..0). Reading lane 0 latches the 32-bit register; reading `reg == 0x0F`
    /// returns `page` directly on any lane.
    pub fn read_u8(&mut self, offset: u8) -> u8 {
        let reg = (offset >> 2) & 0x0F;
        let lane = offset & 3;
        if reg == 0x0F {
            return self.page;
        }
        if lane == 0 {
            self.read_latch = self.read_reg_u32(reg);
        }
        let shift = u32::from(3 - lane) * 8;
        ((self.read_latch >> shift) & 0xFF) as u8
    }

    /// Writes one byte to the ES5506 8-bit host bus (`offset & 0x3F`, `HA5..HA0`).
    ///
    /// `reg = (offset >> 2) & 0x0F`, `lane = offset & 3` (big-endian: lane 0 = MSB, lane 3 = LSB).
    /// Writing lane 3 commits the assembled 32-bit `write_latch` to `reg`. Writing `reg == 0x0F`
    /// updates `page` immediately.
    pub fn write_u8(&mut self, offset: u8, val: u8) {
        let reg = (offset >> 2) & 0x0F;
        let lane = offset & 3;
        if reg == 0x0F {
            self.page = val & 0x7F;
            return;
        }
        let shift = u32::from(3 - lane) * 8;
        let mask = !(0xFFu32 << shift);
        self.write_latch = (self.write_latch & mask) | (u32::from(val) << shift);
        if lane == 3 {
            self.write_reg_u32(reg, self.write_latch);
        }
    }

    /// Advances all active voices by one sample period using an external sample fetcher
    /// `fetch(voice_idx, bank, sample_idx) -> i32` (for boards with external per-voice bank
    /// mappers) and returns all 6 stereo channel pairs (`0..4` active on ES5505, `0..6` on ES5506).
    ///
    /// Performs zero heap allocations.
    pub fn step_channels_with<F: FnMut(usize, u8, u32) -> i32>(
        &mut self,
        mut fetch: F,
    ) -> [(i16, i16); ES5506_CHANNELS] {
        let mut ch_l = [0i32; ES5506_CHANNELS];
        let mut ch_r = [0i32; ES5506_CHANNELS];
        let limit = self.active_voice_count();
        let variant = self.variant;
        let ramp_tick = self.ramp_tick;

        for (vidx, voice) in self.voices[..limit].iter_mut().enumerate() {
            let (ch, l, r) =
                voice.step_with(variant, ramp_tick, |bank, idx| fetch(vidx, bank, idx));
            ch_l[ch] += l;
            ch_r[ch] += r;
        }

        self.ramp_tick = self.ramp_tick.wrapping_add(1);
        for i in 0..ES5506_CHANNELS {
            // Divide by 4 for headroom across polyphonic voices.
            let l = (ch_l[i] >> 2).clamp(-32768, 32767) as i16;
            let r = (ch_r[i] >> 2).clamp(-32768, 32767) as i16;
            self.channel_out[i] = (l, r);
        }
        self.channel_out
    }

    /// Advances all active voices by one sample period using an external sample fetcher
    /// `fetch(voice_idx, bank, sample_idx) -> i32` and returns a summed stereo `(left, right)`
    /// mix across all active output channel pairs.
    ///
    /// Performs zero heap allocations.
    pub fn step_sample_with<F: FnMut(usize, u8, u32) -> i32>(&mut self, fetch: F) -> (i16, i16) {
        let channels = self.step_channels_with(fetch);
        let num_ch = match self.variant {
            Variant::Es5505 => ES5505_CHANNELS,
            Variant::Es5506 => ES5506_CHANNELS,
        };
        let mut sum_l: i32 = 0;
        let mut sum_r: i32 = 0;
        for &(l, r) in &channels[..num_ch] {
            sum_l += i32::from(l);
            sum_r += i32::from(r);
        }
        (sum_l.clamp(-32768, 32767) as i16, sum_r.clamp(-32768, 32767) as i16)
    }

    /// Advances all active voices by one sample period using the 4 external sample banks in
    /// `regions` and returns all 6 stereo channel pairs (`0..4` active on ES5505, `0..6` on ES5506).
    ///
    /// Performs zero heap allocations.
    pub fn step_channels(&mut self, regions: &[&[u8]; 4]) -> [(i16, i16); ES5506_CHANNELS] {
        let variant = self.variant;
        let endian = self.sample_endian;
        // Read each voice's compressed flag inline via Voice::fetch_sample using a direct loop.
        let mut ch_l = [0i32; ES5506_CHANNELS];
        let mut ch_r = [0i32; ES5506_CHANNELS];
        let limit = self.active_voice_count();
        let ramp_tick = self.ramp_tick;

        for voice in &mut self.voices[..limit] {
            let compressed = variant == Variant::Es5506 && (voice.control & cr::ES5506_CMPD) != 0;
            let (ch, l, r) = voice.step_with(variant, ramp_tick, |bank, idx| {
                let rom = regions[usize::from(bank & 3)];
                if rom.is_empty() {
                    return 0;
                }
                if compressed {
                    let a = (idx as usize) % rom.len();
                    i32::from(decode_compressed(rom[a]))
                } else {
                    let word_count = rom.len() >> 1;
                    if word_count == 0 {
                        return 0;
                    }
                    let byte_off = ((idx as usize) % word_count) << 1;
                    let sample = match endian {
                        SampleEndian::Big => i16::from_be_bytes([rom[byte_off], rom[byte_off + 1]]),
                        SampleEndian::Little => {
                            i16::from_le_bytes([rom[byte_off], rom[byte_off + 1]])
                        }
                    };
                    i32::from(sample)
                }
            });
            ch_l[ch] += l;
            ch_r[ch] += r;
        }

        self.ramp_tick = self.ramp_tick.wrapping_add(1);
        for i in 0..ES5506_CHANNELS {
            let l = (ch_l[i] >> 2).clamp(-32768, 32767) as i16;
            let r = (ch_r[i] >> 2).clamp(-32768, 32767) as i16;
            self.channel_out[i] = (l, r);
        }
        self.channel_out
    }

    /// Advances all active voices by one sample period using `regions` and returns a summed
    /// stereo `(left, right)` mix across all active output channel pairs.
    ///
    /// Performs zero heap allocations.
    pub fn step_sample(&mut self, regions: &[&[u8]; 4]) -> (i16, i16) {
        let channels = self.step_channels(regions);
        let num_ch = match self.variant {
            Variant::Es5505 => ES5505_CHANNELS,
            Variant::Es5506 => ES5506_CHANNELS,
        };
        let mut sum_l: i32 = 0;
        let mut sum_r: i32 = 0;
        for &(l, r) in &channels[..num_ch] {
            sum_l += i32::from(l);
            sum_r += i32::from(r);
        }
        (sum_l.clamp(-32768, 32767) as i16, sum_r.clamp(-32768, 32767) as i16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::es5510::Es5510;
    use forge_state::{StateIo, Stateful};

    fn make_be_rom(samples: &[i16]) -> Vec<u8> {
        let mut out = Vec::with_capacity(samples.len() * 2);
        for &s in samples {
            out.extend_from_slice(&s.to_be_bytes());
        }
        out
    }

    #[test]
    fn es5506_high_pass_poles_remove_dc_and_es5505_low_pass_poles_keep_it() {
        let mut v6 = Voice { control: 0, k1: 0xFF80, k2: 0xF030, ..Voice::default() };
        let mut out6 = 0;
        for _ in 0..20_000 {
            out6 = v6.apply_filter(Variant::Es5506, 8000);
        }
        assert_eq!(out6, 0, "LP3 and LP4 clear: two high-pass poles settle at 0");

        let mut v5 = Voice { control: 0, k1: 0xFF80, k2: 0xF030, ..Voice::default() };
        let mut out5 = 0;
        for _ in 0..20_000 {
            out5 = v5.apply_filter(Variant::Es5505, 8000);
        }
        assert!((7990..=8000).contains(&out5), "ES5505 low-pass poles pass DC, got {out5}");

        let mut lp6 =
            Voice { control: cr::LP3 | cr::LP4, k1: 0xFF80, k2: 0xF030, ..Voice::default() };
        let mut out = 0;
        for _ in 0..20_000 {
            out = lp6.apply_filter(Variant::Es5506, 8000);
        }
        assert!((7990..=8000).contains(&out), "ES5506 LP3+LP4: four low-pass poles, got {out}");
    }

    #[test]
    fn es5505_one_shot_playback_and_irqv() {
        let rom = make_be_rom(&[8000, 12000, 16000, 20000, 0, 0]);
        let regions: [&[u8]; 4] = [&rom, &[], &[], &[]];
        let mut chip = Es550x::new_es5505();

        // Select page 0 (voice 0) via register 0x0F.
        chip.write_u16(0x0F, 0);
        assert_eq!(chip.read_u16(0x0F), 0);

        // FC = 0x0400 -> 1.0 sample/tick (0x0400 >> 1 = 0x0200 = 1 << 9).
        chip.write_u16(0x01, 0x0400);
        // Start = 0, End = 4 << 9 = 0x0800, Accum = 0.
        chip.write_u16(0x02, 0x0000);
        chip.write_u16(0x03, 0x0000);
        chip.write_u16(0x04, 0x0000);
        chip.write_u16(0x05, 4 << ES5505_FRAC_BITS);
        chip.write_u16(0x0A, 0x0000);
        chip.write_u16(0x0B, 0x0000);
        // Open filter (K1 = K2 = 0xFFFF), max LVOL, half-ish RVOL.
        chip.write_u16(0x06, 0xFFFF);
        chip.write_u16(0x07, 0xFFFF);
        chip.write_u16(0x08, 0xFF00);
        chip.write_u16(0x09, 0xEF00);
        // Start voice 0 forward, one-shot, IRQE enabled, channel 0, bank 0.
        chip.write_u16(0x00, cr::IRQE);

        let mut samples = Vec::new();
        for _ in 0..4 {
            assert!(!chip.irq_pending());
            samples.push(chip.step_sample(&regions));
        }
        assert!(samples[0].0 > 0);
        assert!(samples[3].0 > samples[0].0);
        assert!(samples[0].0 > samples[0].1);

        // Voice hit end on step 4 -> stopped and IRQ pending.
        assert!(chip.irq_pending());
        assert!(!chip.voices[0].is_running());

        // Read IRQV via global register 0x0E (accessible on all pages); returns voice 0 and clears IRQ.
        assert_eq!(chip.read_u16(0x0E), 0x0000);
        assert!(!chip.irq_pending());
        chip.write_u16(0x0F, 0x40);
        assert_eq!(chip.read_u16(0x0E), 0x0080);
    }

    #[test]
    fn es5505_bidirectional_loop_and_linear_interpolation() {
        let rom = make_be_rom(&[0, 10000, 20000, 30000]);
        let regions: [&[u8]; 4] = [&rom, &[], &[], &[]];
        let mut chip = Es550x::new_es5505();

        chip.write_u16(0x0F, 0);
        // FC = 0x0200 -> 0.5 samples/tick (exercises fractional interpolation).
        chip.write_u16(0x01, 0x0200);
        chip.write_u16(0x03, 0);
        chip.write_u16(0x05, 3 << ES5505_FRAC_BITS);
        chip.write_u16(0x08, 0xFF00);
        chip.write_u16(0x09, 0xFF00);
        chip.write_u16(0x00, cr::LPE | cr::BLE);

        let s0 = chip.step_sample(&regions).0; // pos 0.0 -> 0
        let s1 = chip.step_sample(&regions).0; // pos 0.5 -> ~5000
        let s2 = chip.step_sample(&regions).0; // pos 1.0 -> ~10000
        assert_eq!(s0, 0);
        assert!(s1 > 0 && s2 > s1, "expected rising interpolation: s0={s0}, s1={s1}, s2={s2}");

        // Continue past end to verify direction flips to reverse and stays running.
        let mut saw_reverse = false;
        for _ in 0..12 {
            chip.step_sample(&regions);
            if (chip.voices[0].control & cr::DIR) != 0 {
                saw_reverse = true;
            }
            assert!(chip.voices[0].is_running());
        }
        assert!(saw_reverse);
    }

    #[test]
    fn es5506_8bit_bus_compressed_pcm_ramps_and_6_channels() {
        // Bank 2 compressed ROM containing a positive constant byte (exp=6, mant=8).
        let bank2 = vec![0x68u8; 64];
        let regions: [&[u8]; 4] = [&[], &[], &bank2, &[]];
        let mut chip = Es550x::new_es5506();

        // Select voice 1 page 1 via 8-bit bus at offset 0x3F (reg 0x0F).
        chip.write_u8(0x3F, 0x01);
        assert_eq!(chip.read_u8(0x3F), 0x01);

        // Write 32-bit FC = 0x0800 (1.0x on 11-bit frac) via 4 big-endian bytes to reg 0x01 (0x04..0x07).
        for (i, b) in 0x0000_0800u32.to_be_bytes().into_iter().enumerate() {
            chip.write_u8(0x04 + i as u8, b);
        }
        // Verify 8-bit readback of FC.
        let mut read_fc = [0u8; 4];
        for (i, slot) in read_fc.iter_mut().enumerate() {
            *slot = chip.read_u8(0x04 + i as u8);
        }
        assert_eq!(u32::from_be_bytes(read_fc), 0x0000_0800);

        // Set LVOL = 0x8000, LVRAMP = +0x0400 (ramps up by +4/sample), EC = 16, K1 = K2 = 0xFFFF.
        chip.write_reg_u32(0x02, 0x8000);
        chip.write_reg_u32(0x03, 0x0400);
        chip.write_reg_u32(0x04, 0x8000);
        chip.write_reg_u32(0x05, 0x0000);
        chip.write_reg_u32(0x06, 16);
        chip.write_reg_u32(0x07, 0xFFFF);
        chip.write_reg_u32(0x09, 0xFFFF);

        // Switch to page 0x21 (voice 1 address page) to set START = 0, END = 32 << 11, ACC = 0.
        chip.write_reg_u32(0x0F, 0x21);
        chip.write_reg_u32(0x01, 0);
        chip.write_reg_u32(0x02, 32 << ES5506_FRAC_BITS);
        chip.write_reg_u32(0x03, 0);

        // Start voice 1: bank 2 (BS = 2 << 14), CMPD = 1, channel pair 5 (CA = 5 << 10), LPE = 1.
        let ctrl = u32::from((2 << 14) | cr::ES5506_CMPD | (5 << 10) | cr::LPE);
        chip.write_reg_u32(0x00, ctrl);

        let first = chip.step_channels(&regions);
        assert_eq!(first[0], (0, 0));
        assert!(first[5].0 > 0);
        let vol_after_1 = chip.voices[1].lvol;
        for _ in 0..15 {
            chip.step_channels(&regions);
        }
        assert_eq!(chip.voices[1].ecount, 0);
        assert!(chip.voices[1].lvol > vol_after_1);
    }

    #[test]
    fn es5505_filter_lowpass_attenuates_high_frequency_signal() {
        // Alternating +/-24000 Nyquist square wave.
        let mut wave = Vec::with_capacity(64);
        for i in 0..64 {
            wave.push(if i % 2 == 0 { 24000 } else { -24000 });
        }
        let rom = make_be_rom(&wave);
        let regions: [&[u8]; 4] = [&rom, &[], &[], &[]];

        let run_peak = |k: u16| -> i16 {
            let mut chip = Es550x::new_es5505();
            chip.write_u16(0x0F, 0);
            chip.write_u16(0x01, 0x0400);
            chip.write_u16(0x05, 64 << ES5505_FRAC_BITS);
            chip.write_u16(0x06, k);
            chip.write_u16(0x07, k);
            chip.write_u16(0x08, 0xFF00);
            chip.write_u16(0x09, 0xFF00);
            chip.write_u16(0x00, cr::LPE);
            let mut peak = 0i16;
            for _ in 0..48 {
                let s = chip.step_sample(&regions).0.abs();
                peak = peak.max(s);
            }
            peak
        };

        let open_peak = run_peak(0xFFFF);
        let closed_peak = run_peak(0x2000);
        assert!(open_peak > 4000);
        assert!(
            closed_peak < open_peak / 4,
            "expected heavy attenuation: open={open_peak}, closed={closed_peak}"
        );
    }

    #[test]
    fn es5510_host_interface_and_dry_wet_dsp() {
        let mut esp = Es5510::new();
        assert!(esp.is_halted());

        // Host GPR write/read via latches.
        esp.write(es5510::reg::GPR_MSB, 0x12);
        esp.write(es5510::reg::GPR_MID, 0x34);
        esp.write(es5510::reg::GPR_LSB, 0x56);
        esp.write(es5510::reg::GPR_ADDR, 0xA0);
        assert_eq!(esp.read_gpr(0xA0), 0x0012_3456);

        // Clear latch and read back via GPR_ADDR read.
        esp.write(es5510::reg::GPR_MSB, 0);
        esp.write(es5510::reg::GPR_MID, 0);
        esp.write(es5510::reg::GPR_LSB, 0);
        assert_eq!(esp.read(es5510::reg::GPR_ADDR), 0xA0);
        assert_eq!(esp.read(es5510::reg::GPR_MSB), 0x12);
        assert_eq!(esp.read(es5510::reg::GPR_MID), 0x34);
        assert_eq!(esp.read(es5510::reg::GPR_LSB), 0x56);

        // DRAM host write/read and halted clear.
        esp.write(es5510::reg::DADR_HI, 0x00);
        esp.write(es5510::reg::DADR_LO, 0x10);
        esp.write(es5510::reg::DRAM_MSB, 0x40);
        esp.write(es5510::reg::DRAM_MID, 0x00);
        esp.write(es5510::reg::DRAM_CTRL, 0x01);
        assert_eq!(esp.read_dram(0x0010), 0x4000);
        esp.write(es5510::reg::HOST_CTRL, 0x01); // Clear DRAM while halted.
        assert_eq!(esp.read_dram(0x0010), 0);

        // While halted, process_sample passes dry signal unchanged.
        assert_eq!(esp.process_sample(1234, -5678), (1234, -5678));

        // Unhalt and run a tiny delay tap program (write dry_l to DRAM[+0], read DRAM[+1] into gpr[2]).
        esp.write(es5510::reg::HALT, 0);
        assert!(!esp.is_halted());
        esp.write_instr(0, 4u64 << 44); // DRAM_WR gpr[0] at offset 0
        esp.write_instr(1, (5u64 << 44) | (2u64 << 32) | 0x0001); // DRAM_RD gpr[2] at offset 1
        esp.set_wet_mix(256);
        let first = esp.process_sample(10000, 0);
        let second = esp.process_sample(0, 0);
        assert_eq!(first.0, 0);
        assert_eq!(second.0, 10000);
    }

    #[test]
    fn state_roundtrip_for_es550x_and_es5510() {
        let rom = make_be_rom(&[1000, 5000, 9000, 13000, 17000, 21000]);
        let regions: [&[u8]; 4] = [&rom, &[], &[], &[]];
        let mut chip = Es550x::new_es5506();
        chip.write_reg_u32(0x0F, 0);
        chip.write_reg_u32(0x01, 0x0600);
        chip.write_reg_u32(0x02, 0xE000);
        chip.write_reg_u32(0x04, 0xD000);
        chip.write_reg_u32(0x0F, 0x20);
        chip.write_reg_u32(0x02, 6 << ES5506_FRAC_BITS);
        chip.write_reg_u32(0x00, u32::from(cr::LPE));
        for _ in 0..5 {
            chip.step_sample(&regions);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Es550x::new_es5505();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);
        for _ in 0..10 {
            assert_eq!(chip.step_sample(&regions), restored.step_sample(&regions));
        }

        let mut esp = Es5510::new();
        esp.write_gpr(5, -12345);
        esp.write_instr(3, 0x0012_3456_789A);
        esp.write_dram(42, 9876);
        esp.set_wet_mix(128);
        let mut io = StateIo::save();
        esp.state(&mut io);
        let bytes = io.into_bytes();
        let mut esp_back = Es5510::new();
        let mut io = StateIo::load(bytes);
        esp_back.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(esp_back, esp);
    }

    #[test]
    fn es5505_multi_bank_reverse_little_endian_and_active_voice_limit() {
        let mut rom_bank3 = Vec::new();
        for s in [4000i16, 8000, 12000, 16000] {
            rom_bank3.extend_from_slice(&s.to_le_bytes());
        }
        let regions: [&[u8]; 4] = [&[], &[], &[], &rom_bank3];
        let mut chip = Es550x::new_es5505();
        chip.set_sample_endian(SampleEndian::Little);

        // Limit active voices to 2 via global ACT register 0x0D (ACT = 1 -> voices 0 and 1 active).
        chip.write_u16(0x0F, 0x00);
        chip.write_u16(0x0D, 1);
        assert_eq!(chip.active_voice_count(), 2);
        assert_eq!(chip.read_u16(0x0D), 1);

        // Voice 0 plays reverse one-shot from bank 3 (BS = 3 << 12).
        chip.write_u16(0x0F, 0);
        chip.write_u16(0x01, 0x0400);
        chip.write_u16(0x03, 0);
        chip.write_u16(0x05, 3 << ES5505_FRAC_BITS);
        chip.write_u16(0x0B, 3 << ES5505_FRAC_BITS);
        chip.write_u16(0x08, 0xFF00);
        chip.write_u16(0x09, 0xFF00);
        chip.write_u16(0x00, (3 << 12) | cr::DIR | cr::IRQE);

        let s0 = chip.step_sample(&regions).0;
        let s1 = chip.step_sample(&regions).0;
        let s2 = chip.step_sample(&regions).0;
        assert!(
            s0 > s1 && s1 > s2 && s2 > 0,
            "expected descending reverse playback: {s0}, {s1}, {s2}"
        );
        assert!(chip.irq_pending());
        assert!(!chip.voices[0].is_running());

        // Symmetry check on 8-bit compressed decoder.
        assert_eq!(decode_compressed(0x00), 0);
        assert_eq!(decode_compressed(0x80), 0);
        assert_eq!(decode_compressed(0x5A), -decode_compressed(0xDA));
        assert!(decode_compressed(0x7F) > 20000);
    }
}
