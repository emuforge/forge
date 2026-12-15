//! Seta / Allumer X1-010 16-channel stereo wavetable and PCM synthesizer.
//!
//! Used on Seta 1 and Seta 2 arcade hardware (*Twin Eagle*, *Downtown*, *Caliber 50*, *Daioh*,
//! *Kiwame*, *Thunder Blaster*, and others).
//!
//! Features:
//! - 16 independent stereo channels mapped into the 8 KiB (`0x0000..=0x1FFF`) RAM window:
//!   - `0x0000..=0x007F`: 16 x 8-byte channel parameter blocks;
//!   - `0x0080..=0x0FFF`: hardware volume envelope shapes (128 bytes per shape, stereo 4-bit
//!     L/R volume nibbles per step);
//!   - `0x1000..=0x1FFF`: 4 KiB internal waveform RAM (32 waveforms x 128 signed 8-bit samples);
//! - Dual per-channel synthesis modes:
//!   - **Wavetable mode** (`status` bit 1 = 1): 16-bit frequency step over 128-sample signed 8-bit
//!     RAM waveforms (`0x1000 + wave_idx * 128`) modulated by a 128-step stereo hardware volume
//!     envelope (looping or one-shot);
//!   - **PCM sample mode** (`status` bit 1 = 0): 8-bit frequency step (`freq * clock / 8192`)
//!     streaming signed 8-bit PCM from external sample ROM between 4 KiB aligned start
//!     (`start << 12`) and end (`(256 - end) << 12`) boundaries, with one-shot or loop playback
//!     and direct 4-bit L/R stereo volume nibbles;
//! - Native `clock / 512` sample clock (`31,250 Hz` at the standard `16 MHz` crystal) plus
//!   fractional-accumulator resampling to arbitrary host output rates;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`X101` v1).
//!
//! Sources (facts only): Seta / Allumer X1-010 hardware memory map, register layout, and clock
//! specifications.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Number of independent sound channels on the Seta X1-010.
pub const NUM_CHANNELS: usize = 16;

/// Total size of the X1-010 internal/attached RAM space in bytes (`0x0000..=0x1FFF`, 8 KiB).
pub const RAM_SIZE: usize = 0x2000;

/// Base address of the 4 KiB waveform RAM inside the 8 KiB space (`0x1000..=0x1FFF`).
pub const WAVE_RAM_BASE: usize = 0x1000;

/// Number of bytes per waveform and per envelope shape.
pub const WAVE_LEN: usize = 128;

/// Number of 128-byte waveform slots in the 4 KiB waveform RAM (`0..32`).
pub const NUM_WAVEFORMS: usize = 32;

/// Number of 128-byte envelope slots across `0x0000..=0x0FFF` (`1..32` usable without overlapping
/// channel registers at `0x0000..=0x007F`).
pub const NUM_ENVELOPES: usize = 32;

/// Standard master crystal clock frequency in Hz on Seta 1 / Seta 2 boards (`16 MHz`).
pub const DEFAULT_CLOCK_HZ: u32 = 16_000_000;

/// Hardware master clock divider producing the native sample rate (`16 MHz / 512 = 31,250 Hz`).
pub const CLOCK_DIVIDER: u32 = 512;

/// Fractional phase bits used by the wavetable oscillator (`10` bits -> `128 * 1024 = 131,072`
/// phase units per waveform cycle, reaching Nyquist `native_rate / 2` at `freq = 65535`).
pub const WAVE_FRAC_BITS: u32 = 10;

/// Fractional phase bits used by the hardware envelope generator (`10` bits -> `128 * 1024`
/// phase units per 128-step envelope).
pub const ENV_FRAC_BITS: u32 = 10;

/// Fractional phase bits used by the PCM sample reader (`4` bits -> `freq * native_rate / 16` =
/// `freq * clock / 8192`).
pub const PCM_FRAC_BITS: u32 = 4;

/// External PCM ROM block alignment in bytes (`4 KiB`, `addr = reg << 12`).
pub const PCM_BLOCK_SHIFT: u32 = 12;

/// Channel status bit 0 (`0x01`): channel key-on / active enable.
pub const STATUS_KEYON: u8 = 0x01;

/// Channel status bit 1 (`0x02`): `1` selects internal RAM wavetable mode, `0` selects external
/// ROM PCM sample mode.
pub const STATUS_WAVETABLE: u8 = 0x02;

/// Channel status bit 2 (`0x04`):
/// - In wavetable mode: `1` selects one-shot envelope (stops channel when envelope finishes), `0`
///   loops the envelope.
/// - In PCM mode: `1` enables sample looping back to start at end boundary, `0` stops at end
///   (one-shot).
pub const STATUS_ONESHOT_OR_LOOP: u8 = 0x04;

/// Runtime phase state of one of the 16 X1-010 channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X1010Channel {
    /// Phase accumulator (`10`-bit fractional in wavetable mode; `4`-bit fractional byte offset
    /// in PCM mode).
    pub phase: u32,
    /// Envelope phase accumulator (`10`-bit fractional step index in `0..128`).
    pub env_phase: u32,
    /// Latched active state (synchronized with bit 0 of the channel status register).
    pub active: bool,
}

impl Default for X1010Channel {
    fn default() -> Self {
        Self::new()
    }
}

impl X1010Channel {
    /// Creates a freshly reset, inactive channel.
    #[must_use]
    pub const fn new() -> Self {
        Self { phase: 0, env_phase: 0, active: false }
    }
}

/// Seta / Allumer X1-010 16-channel stereo wavetable and PCM synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct X1010 {
    /// Master input clock frequency in Hz (default `16,000,000 Hz`).
    pub clock_hz: u32,
    /// 8 KiB internal/shared RAM (`0x0000..=0x007F` channel registers, `0x0080..=0x0FFF` envelope
    /// shapes, `0x1000..=0x1FFF` 4 KiB waveform RAM).
    pub ram: [u8; RAM_SIZE],
    /// Per-channel runtime phase accumulators.
    pub channels: [X1010Channel; NUM_CHANNELS],
    /// Fractional accumulator for resampling native ticks to an arbitrary host output rate.
    tick_accum: u64,
    /// Most recently generated stereo sample `(left, right)`.
    last_sample: (i16, i16),
}

impl Default for X1010 {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK_HZ)
    }
}

impl X1010 {
    /// Creates a freshly reset X1-010 running at `clock_hz`.
    #[must_use]
    pub const fn new(clock_hz: u32) -> Self {
        Self {
            clock_hz,
            ram: [0; RAM_SIZE],
            channels: [const { X1010Channel::new() }; NUM_CHANNELS],
            tick_accum: 0,
            last_sample: (0, 0),
        }
    }

    /// Resets RAM, channel accumulators, and output while preserving `clock_hz`.
    pub fn reset(&mut self) {
        self.ram = [0; RAM_SIZE];
        self.channels = [const { X1010Channel::new() }; NUM_CHANNELS];
        self.tick_accum = 0;
        self.last_sample = (0, 0);
    }

    /// Returns the master input clock frequency in Hz.
    #[inline]
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Updates the master input clock frequency in Hz.
    pub fn set_clock_hz(&mut self, clock_hz: u32) {
        self.clock_hz = clock_hz;
    }

    /// Returns the native stereo output sample rate in Hz (`clock_hz / 512`, `31,250 Hz` at 16 MHz).
    #[inline]
    #[must_use]
    pub fn native_sample_rate_hz(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCK_DIVIDER)
    }

    /// Reads a byte from the 8 KiB X1-010 RAM (`addr` masked to `0x0000..=0x1FFF`).
    #[inline]
    #[must_use]
    pub fn read_ram(&self, addr: u16) -> u8 {
        self.ram[usize::from(addr & 0x1FFF)]
    }

    /// Writes a byte to the 8 KiB X1-010 RAM (`addr` masked to `0x0000..=0x1FFF`).
    ///
    /// Writing a channel status byte (`0x0000 + ch * 8`) with [`STATUS_KEYON`] transitioning from
    /// `0` to `1` resets that channel's phase and envelope accumulators to zero.
    pub fn write_ram(&mut self, addr: u16, val: u8) {
        let idx = usize::from(addr & 0x1FFF);
        let prev = self.ram[idx];
        self.ram[idx] = val;

        if idx < NUM_CHANNELS * 8 && (idx & 0x07) == 0 {
            let ch = idx >> 3;
            let was_on = (prev & STATUS_KEYON) != 0;
            let now_on = (val & STATUS_KEYON) != 0;
            if now_on && !was_on {
                self.channels[ch].phase = 0;
                self.channels[ch].env_phase = 0;
            }
            self.channels[ch].active = now_on;
        }
    }

    /// Writes a 128-sample signed 8-bit waveform into slot `wave_idx` (`0..32`) of the 4 KiB
    /// waveform RAM (`0x1000..=0x1FFF`).
    pub fn write_waveform(&mut self, wave_idx: u8, samples: &[i8; WAVE_LEN]) {
        let slot = usize::from(wave_idx & 0x1F);
        let base = WAVE_RAM_BASE + slot * WAVE_LEN;
        for (i, &s) in samples.iter().enumerate() {
            self.ram[base + i] = s as u8;
        }
    }

    /// Writes a 128-byte stereo envelope shape into slot `shape_idx` (`0..32`, typically `1..=31`
    /// so channel registers at `0x0000..=0x007F` are preserved).
    ///
    /// Each byte encodes a 4-bit left volume in bits `7..4` and a 4-bit right volume in bits
    /// `3..0`.
    pub fn write_envelope(&mut self, shape_idx: u8, shape: &[u8; WAVE_LEN]) {
        let slot = usize::from(shape_idx & 0x1F);
        let base = slot * WAVE_LEN;
        self.ram[base..base + WAVE_LEN].copy_from_slice(shape);
    }

    /// Returns a shared reference to the 8 KiB RAM array.
    #[inline]
    #[must_use]
    pub const fn ram(&self) -> &[u8; RAM_SIZE] {
        &self.ram
    }

    /// Returns a mutable reference to the 8 KiB RAM array.
    #[inline]
    pub fn ram_mut(&mut self) -> &mut [u8; RAM_SIZE] {
        &mut self.ram
    }

    /// Returns `true` if channel `ch` (`0..16`) is currently active (`STATUS_KEYON` set).
    #[inline]
    #[must_use]
    pub fn is_channel_active(&self, ch: usize) -> bool {
        ch < NUM_CHANNELS && (self.ram[ch * 8] & STATUS_KEYON) != 0
    }

    /// Returns a 16-bit mask of active channels (bit `ch` = 1 when channel `ch` is playing).
    #[must_use]
    pub fn active_channel_mask(&self) -> u16 {
        let mut mask = 0u16;
        for ch in 0..NUM_CHANNELS {
            if (self.ram[ch * 8] & STATUS_KEYON) != 0 {
                mask |= 1 << ch;
            }
        }
        mask
    }

    /// Computes the exact wavetable fundamental frequency in Hz for channel `ch` (`0..16`).
    ///
    /// Formula: `freq_16 * (clock_hz / 512) / (128 * 2^10) = freq_16 * clock_hz / 67,108,864`.
    #[must_use]
    pub fn wavetable_frequency_hz(&self, ch: usize) -> f64 {
        if ch >= NUM_CHANNELS {
            return 0.0;
        }
        let base = ch * 8;
        let freq = u16::from_le_bytes([self.ram[base + 2], self.ram[base + 3]]);
        let period_units = f64::from((WAVE_LEN as u32) << WAVE_FRAC_BITS);
        f64::from(freq) * self.native_sample_rate_hz() / period_units
    }

    /// Computes the exact PCM byte playback rate in Hz for channel `ch` (`0..16`).
    ///
    /// Formula: `freq_8 * (clock_hz / 512) / 16 = freq_8 * clock_hz / 8192`.
    #[must_use]
    pub fn pcm_sample_rate_hz(&self, ch: usize) -> f64 {
        if ch >= NUM_CHANNELS {
            return 0.0;
        }
        let freq = self.ram[ch * 8 + 2];
        let frac_scale = f64::from(1u32 << PCM_FRAC_BITS);
        f64::from(freq) * self.native_sample_rate_hz() / frac_scale
    }

    /// Computes the full 128-step envelope cycle rate in Hz for channel `ch` (`0..16`).
    #[must_use]
    pub fn envelope_frequency_hz(&self, ch: usize) -> f64 {
        if ch >= NUM_CHANNELS {
            return 0.0;
        }
        let env_freq = self.ram[ch * 8 + 4];
        let period_units = f64::from((WAVE_LEN as u32) << ENV_FRAC_BITS);
        f64::from(env_freq) * self.native_sample_rate_hz() / period_units
    }

    /// Returns the most recently generated stereo sample `(left, right)`.
    #[inline]
    #[must_use]
    pub const fn output(&self) -> (i16, i16) {
        self.last_sample
    }

    /// Advances all 16 channels by one native sample period (`clock_hz / 512`) using external
    /// sample `rom` and returns the mixed stereo sample `(left, right)`.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        let mut left_mix: i32 = 0;
        let mut right_mix: i32 = 0;

        for ch in 0..NUM_CHANNELS {
            let base = ch * 8;
            let status = self.ram[base];
            if (status & STATUS_KEYON) == 0 {
                self.channels[ch].active = false;
                continue;
            }
            self.channels[ch].active = true;

            if (status & STATUS_WAVETABLE) != 0 {
                // Wavetable mode: 128-sample signed 8-bit wave in 0x1000..=0x1FFF with 128-step
                // hardware stereo volume envelope.
                let wave_slot = usize::from(self.ram[base + 1] & 0x1F);
                let freq = u32::from(u16::from_le_bytes([self.ram[base + 2], self.ram[base + 3]]));
                let env_freq = u32::from(self.ram[base + 4]);
                let env_slot = usize::from(self.ram[base + 5] & 0x1F);

                let env_step = (self.channels[ch].env_phase >> ENV_FRAC_BITS) as usize;
                if env_step >= WAVE_LEN {
                    if (status & STATUS_ONESHOT_OR_LOOP) != 0 {
                        self.ram[base] = status & !STATUS_KEYON;
                        self.channels[ch].active = false;
                        continue;
                    }
                    self.channels[ch].env_phase &= ((WAVE_LEN as u32) << ENV_FRAC_BITS) - 1;
                }

                let env_idx =
                    ((self.channels[ch].env_phase >> ENV_FRAC_BITS) as usize) & (WAVE_LEN - 1);
                let env_byte = self.ram[env_slot * WAVE_LEN + env_idx];
                let vol_l = i32::from((env_byte >> 4) & 0x0F);
                let vol_r = i32::from(env_byte & 0x0F);

                let wave_idx =
                    ((self.channels[ch].phase >> WAVE_FRAC_BITS) as usize) & (WAVE_LEN - 1);
                let sample =
                    i32::from(self.ram[WAVE_RAM_BASE + wave_slot * WAVE_LEN + wave_idx] as i8);

                left_mix += sample * vol_l;
                right_mix += sample * vol_r;

                let wave_mask = ((WAVE_LEN as u32) << WAVE_FRAC_BITS) - 1;
                self.channels[ch].phase = self.channels[ch].phase.wrapping_add(freq) & wave_mask;

                let next_env = self.channels[ch].env_phase.wrapping_add(env_freq);
                let env_limit = (WAVE_LEN as u32) << ENV_FRAC_BITS;
                if next_env >= env_limit {
                    if (status & STATUS_ONESHOT_OR_LOOP) != 0 {
                        self.ram[base] = status & !STATUS_KEYON;
                        self.channels[ch].active = false;
                        self.channels[ch].env_phase = env_limit;
                    } else {
                        self.channels[ch].env_phase = next_env & (env_limit - 1);
                    }
                } else {
                    self.channels[ch].env_phase = next_env;
                }
            } else {
                // PCM sample mode: external signed 8-bit ROM streaming between 4 KiB boundaries.
                let vol_byte = self.ram[base + 1];
                let vol_l = i32::from((vol_byte >> 4) & 0x0F);
                let vol_r = i32::from(vol_byte & 0x0F);
                let freq = u32::from(self.ram[base + 2]);
                let start_addr = u32::from(self.ram[base + 4]) << PCM_BLOCK_SHIFT;
                let end_raw = self.ram[base + 5];
                let end_addr = (0x100u32 - u32::from(end_raw)) << PCM_BLOCK_SHIFT;

                if end_addr <= start_addr {
                    self.ram[base] = status & !STATUS_KEYON;
                    self.channels[ch].active = false;
                    continue;
                }

                let byte_addr = start_addr.saturating_add(self.channels[ch].phase >> PCM_FRAC_BITS);
                if byte_addr >= end_addr {
                    if (status & STATUS_ONESHOT_OR_LOOP) != 0 {
                        self.channels[ch].phase &= (1u32 << PCM_FRAC_BITS) - 1;
                    } else {
                        self.ram[base] = status & !STATUS_KEYON;
                        self.channels[ch].active = false;
                        continue;
                    }
                }

                let fetch_addr =
                    start_addr.saturating_add(self.channels[ch].phase >> PCM_FRAC_BITS) as usize;
                let raw = if rom.is_empty() {
                    0u8
                } else if fetch_addr < rom.len() {
                    rom[fetch_addr]
                } else {
                    rom[fetch_addr % rom.len()]
                };
                let sample = i32::from(raw as i8);

                left_mix += sample * vol_l;
                right_mix += sample * vol_r;

                self.channels[ch].phase = self.channels[ch].phase.saturating_add(freq);
                let next_byte_addr =
                    start_addr.saturating_add(self.channels[ch].phase >> PCM_FRAC_BITS);
                if next_byte_addr >= end_addr {
                    if (status & STATUS_ONESHOT_OR_LOOP) != 0 {
                        let span_bytes = end_addr - start_addr;
                        let span_phase = span_bytes << PCM_FRAC_BITS;
                        if span_phase > 0 {
                            self.channels[ch].phase %= span_phase;
                        } else {
                            self.channels[ch].phase = 0;
                        }
                    } else {
                        self.ram[base] = status & !STATUS_KEYON;
                        self.channels[ch].active = false;
                    }
                }
            }
        }

        // 16 channels * (-128..=127) * (0..=15) = [-30720, +30480], fitting cleanly in i16.
        let left = left_mix.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let right = right_mix.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        self.last_sample = (left, right);
        (left, right)
    }

    /// Advances the X1-010 by one host output sample period at `output_rate_hz`, returning the
    /// stereo `(left, right)` sample.
    pub fn step_output_sample(&mut self, rom: &[u8], output_rate_hz: u32) -> (i16, i16) {
        if output_rate_hz == 0 || self.clock_hz == 0 {
            return self.last_sample;
        }
        let denom = u64::from(output_rate_hz) * u64::from(CLOCK_DIVIDER);
        self.tick_accum += u64::from(self.clock_hz);
        let ticks = self.tick_accum / denom;
        self.tick_accum %= denom;

        if ticks == 0 {
            return self.last_sample;
        }
        let mut sum_l: i64 = 0;
        let mut sum_r: i64 = 0;
        for _ in 0..ticks {
            let (l, r) = self.step_sample(rom);
            sum_l += i64::from(l);
            sum_r += i64::from(r);
        }
        let l = (sum_l / (ticks as i64)).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        let r = (sum_r / (ticks as i64)).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        self.last_sample = (l, r);
        (l, r)
    }

    /// Renders `out.len()` stereo samples at `output_rate_hz` into `out` without allocating.
    pub fn step_output_samples(&mut self, rom: &[u8], output_rate_hz: u32, out: &mut [(i16, i16)]) {
        for slot in out.iter_mut() {
            *slot = self.step_output_sample(rom, output_rate_hz);
        }
    }
}

impl Stateful for X1010Channel {
    fn state(&mut self, io: &mut StateIo) {
        self.phase.state(io);
        self.env_phase.state(io);
        self.active.state(io);
    }
}

impl Stateful for X1010 {
    /// Section `X101`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"X101", 1, |io, _| {
            self.clock_hz.state(io);
            io.bytes(&mut self.ram);
            for ch in &mut self.channels {
                ch.state(io);
            }
            self.tick_accum.state(io);
            self.last_sample.0.state(io);
            self.last_sample.1.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::TAU;

    fn sine_wave_128() -> [i8; WAVE_LEN] {
        let mut wave = [0i8; WAVE_LEN];
        for (i, slot) in wave.iter_mut().enumerate() {
            let phase = TAU * (i as f64) / (WAVE_LEN as f64);
            *slot = (phase.sin() * 120.0).round() as i8;
        }
        wave
    }

    fn setup_wavetable_ch(
        chip: &mut X1010,
        ch: usize,
        wave_idx: u8,
        freq: u16,
        env_freq: u8,
        env_shape: u8,
        oneshot: bool,
    ) {
        let base = (ch * 8) as u16;
        chip.write_ram(base + 1, wave_idx);
        chip.write_ram(base + 2, (freq & 0xFF) as u8);
        chip.write_ram(base + 3, (freq >> 8) as u8);
        chip.write_ram(base + 4, env_freq);
        chip.write_ram(base + 5, env_shape);
        let status =
            STATUS_KEYON | STATUS_WAVETABLE | if oneshot { STATUS_ONESHOT_OR_LOOP } else { 0 };
        chip.write_ram(base, status);
    }

    fn setup_pcm_ch(
        chip: &mut X1010,
        ch: usize,
        vol: u8,
        freq: u8,
        start_block: u8,
        end_reg: u8,
        loop_pcm: bool,
    ) {
        let base = (ch * 8) as u16;
        chip.write_ram(base + 1, vol);
        chip.write_ram(base + 2, freq);
        chip.write_ram(base + 4, start_block);
        chip.write_ram(base + 5, end_reg);
        let status = STATUS_KEYON | if loop_pcm { STATUS_ONESHOT_OR_LOOP } else { 0 };
        chip.write_ram(base, status);
    }

    #[test]
    fn exact_wavetable_frequency_hz_at_native_and_resampled_rates() {
        let mut chip = X1010::default();
        assert!((chip.native_sample_rate_hz() - 31_250.0).abs() < 1e-9);

        chip.write_waveform(0, &sine_wave_128());
        chip.write_envelope(1, &[0xFF; WAVE_LEN]); // full L/R volume = 15/15

        // Target A4 = 440 Hz: freq = round(440 * 131072 / 31250) = 1845 -> 439.882278 Hz.
        let freq: u16 = 1845;
        setup_wavetable_ch(&mut chip, 0, 0, freq, 0, 1, false);

        let expected_hz = f64::from(freq) * 31_250.0 / 131_072.0;
        assert!((chip.wavetable_frequency_hz(0) - expected_hz).abs() < 1e-9);
        assert!((expected_hz - 439.882_278_442_382_8).abs() < 1e-6);

        // Render 1 full second at native 31,250 Hz and count positive-going zero crossings.
        let n = 31_250usize;
        let mut samples = Vec::with_capacity(n);
        for _ in 0..n {
            samples.push(chip.step_sample(&[]).0);
        }
        let crossings = samples.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
        let measured_hz = crossings as f64;
        assert!(
            (measured_hz - expected_hz).abs() <= 1.5,
            "native measured {measured_hz} Hz vs expected {expected_hz:.2} Hz"
        );

        // Also verify 48 kHz resampled output maintains the same fundamental frequency.
        let mut chip48 = X1010::default();
        chip48.write_waveform(0, &sine_wave_128());
        chip48.write_envelope(1, &[0xFF; WAVE_LEN]);
        setup_wavetable_ch(&mut chip48, 0, 0, freq, 0, 1, false);
        let mut buf48 = vec![(0i16, 0i16); 48_000];
        chip48.step_output_samples(&[], 48_000, &mut buf48);
        let crossings48 = buf48.windows(2).filter(|w| w[0].0 <= 0 && w[1].0 > 0).count();
        assert!(
            ((crossings48 as f64) - expected_hz).abs() <= 2.0,
            "48kHz measured {crossings48} Hz vs expected {expected_hz:.2} Hz"
        );
    }

    #[test]
    fn pcm_sample_playback_rate_end_stop_and_loop() {
        // 8 KiB external ROM: block 0 (0x0000..0x1000) holds a 32-byte square wave (16 pos, 16 neg).
        let mut rom = vec![0u8; 0x4000];
        for (i, byte) in rom[0x1000..0x2000].iter_mut().enumerate() {
            *byte = if (i % 32) < 16 { 100i8 as u8 } else { (-100i8) as u8 };
        }

        // One-shot PCM: start = block 1 (0x1000), end = 0x100 - 0xFE = 2 -> 0x2000 (4096 bytes).
        // freq = 8 -> playback rate = 8 * 16_000_000 / 8192 = 15,625 Hz (0.5 ROM bytes/native tick).
        // 4096 bytes at 0.5 bytes/tick = exactly 8192 native ticks before stopping!
        let mut chip = X1010::default();
        setup_pcm_ch(&mut chip, 3, 0xFF, 8, 1, 0xFE, false);
        assert!((chip.pcm_sample_rate_hz(3) - 15_625.0).abs() < 1e-9);
        assert!(chip.is_channel_active(3));

        let mut samples = Vec::with_capacity(8192);
        for tick in 0..8192 {
            assert!(chip.is_channel_active(3), "stopped early at tick {tick}");
            samples.push(chip.step_sample(&rom).0);
        }
        // Must stop right after tick 8191 finishes byte 0x1FFF.
        assert!(!chip.is_channel_active(3));
        assert_eq!(chip.read_ram(3 * 8) & STATUS_KEYON, 0);
        assert_eq!(chip.step_sample(&rom), (0, 0));

        // 4096 bytes / 32 bytes per cycle = 128 cycles over 8192 ticks (0.262144 s) -> 488.28125 Hz.
        let crossings = samples.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
        assert!((crossings as isize - 127).abs() <= 1, "expected ~128 cycles, got {crossings}");

        // Loop PCM mode: must stay active past 8192 ticks and keep producing cycles.
        let mut loop_chip = X1010::default();
        setup_pcm_ch(&mut loop_chip, 3, 0xFF, 8, 1, 0xFE, true);
        let mut loop_buf = Vec::with_capacity(16_384);
        for _ in 0..16_384 {
            loop_buf.push(loop_chip.step_sample(&rom).0);
        }
        assert!(loop_chip.is_channel_active(3));
        let loop_crossings = loop_buf.windows(2).filter(|w| w[0] <= 0 && w[1] > 0).count();
        assert!(
            (loop_crossings as isize - 255).abs() <= 2,
            "expected ~256 looped cycles, got {loop_crossings}"
        );
    }

    #[test]
    fn envelope_modulation_decay_and_oneshot_stop() {
        let mut chip = X1010::default();
        // Constant DC waveform (+100) so output amplitude directly reflects the envelope volume.
        chip.write_waveform(2, &[100i8; WAVE_LEN]);

        // Linear decay envelope from 15 down to 0 across 128 steps (8 steps per volume level).
        let mut decay_env = [0u8; WAVE_LEN];
        for (i, slot) in decay_env.iter_mut().enumerate() {
            let level = (15 - (i / 8)) as u8;
            *slot = (level << 4) | level;
        }
        chip.write_envelope(3, &decay_env);

        // env_freq = 128 -> 128 / 1024 = 1/8 envelope step per tick -> 8 ticks per envelope entry,
        // 1024 ticks for the full 128-step envelope.
        setup_wavetable_ch(&mut chip, 5, 2, 0, 128, 3, true);
        let expected_env_hz = 128.0 * 31_250.0 / 131_072.0;
        assert!((chip.envelope_frequency_hz(5) - expected_env_hz).abs() < 1e-9);

        // Tick 0: envelope index 0 -> vol 15 -> 100 * 15 = 1500.
        let s0 = chip.step_sample(&[]);
        assert_eq!(s0, (1500, 1500));

        // Advance to tick 512 (halfway, envelope index 64 -> level = 15 - 8 = 7 -> 700).
        for _ in 1..512 {
            let _ = chip.step_sample(&[]);
        }
        let s_mid = chip.step_sample(&[]);
        assert_eq!(s_mid, (700, 700));
        assert!(chip.is_channel_active(5));

        // Advance to the end of the 1024-tick one-shot envelope.
        for _ in 513..1024 {
            let _ = chip.step_sample(&[]);
        }
        assert!(!chip.is_channel_active(5));
        assert_eq!(chip.step_sample(&[]), (0, 0));

        // Looping envelope must remain active and wrap back to volume 15 at tick 1024.
        let mut loop_chip = X1010::default();
        loop_chip.write_waveform(2, &[100i8; WAVE_LEN]);
        loop_chip.write_envelope(3, &decay_env);
        setup_wavetable_ch(&mut loop_chip, 5, 2, 0, 128, 3, false);
        for _ in 0..1024 {
            let _ = loop_chip.step_sample(&[]);
        }
        assert!(loop_chip.is_channel_active(5));
        assert_eq!(loop_chip.step_sample(&[]), (1500, 1500));
    }

    #[test]
    fn stereo_left_right_channel_separation() {
        let mut chip = X1010::default();
        chip.write_waveform(0, &[80i8; WAVE_LEN]);
        chip.write_envelope(1, &[0xF0; WAVE_LEN]); // hard left: L=15, R=0
        chip.write_envelope(2, &[0x0F; WAVE_LEN]); // hard right: L=0, R=15

        // Channel 0 hard left.
        setup_wavetable_ch(&mut chip, 0, 0, 0, 0, 1, false);
        assert_eq!(chip.step_sample(&[]), (80 * 15, 0));

        // Add channel 1 hard right with PCM (+50 in ROM, vol = 0x0A -> L=0, R=10).
        let rom = vec![50i8 as u8; 0x2000];
        setup_pcm_ch(&mut chip, 1, 0x0A, 1, 0, 0xFF, false);
        assert_eq!(chip.step_sample(&rom), (80 * 15, 50 * 10));

        // Asymmetric stereo envelope on channel 2 (L=12, R=4) alone.
        let mut asym = X1010::default();
        asym.write_waveform(0, &[100i8; WAVE_LEN]);
        asym.write_envelope(4, &[0xC4; WAVE_LEN]);
        setup_wavetable_ch(&mut asym, 2, 0, 0, 0, 4, false);
        let (l, r) = asym.step_sample(&[]);
        assert_eq!(l, 1200);
        assert_eq!(r, 400);
        assert_eq!(l, r * 3);
    }

    #[test]
    fn sixteen_channel_full_scale_mix_does_not_clip() {
        let mut chip = X1010::default();
        chip.write_waveform(0, &[127i8; WAVE_LEN]);
        chip.write_envelope(1, &[0xFF; WAVE_LEN]);
        for ch in 0..NUM_CHANNELS {
            setup_wavetable_ch(&mut chip, ch, 0, 0, 0, 1, false);
        }
        assert_eq!(chip.active_channel_mask(), 0xFFFF);
        // 16 * 127 * 15 = 30,480 (no i16 overflow)
        assert_eq!(chip.step_sample(&[]), (30_480, 30_480));
    }

    #[test]
    fn savestate_roundtrip_matches_bit_for_bit() {
        let mut rom = vec![0u8; 0x4000];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = ((i * 19 + 5) & 0xFF) as u8;
        }

        let mut original = X1010::default();
        original.write_waveform(0, &sine_wave_128());
        let mut env = [0u8; WAVE_LEN];
        for (i, slot) in env.iter_mut().enumerate() {
            let l = ((i >> 3) & 0x0F) as u8;
            let r = (15 - l) & 0x0F;
            *slot = (l << 4) | r;
        }
        original.write_envelope(2, &env);
        setup_wavetable_ch(&mut original, 0, 0, 1845, 64, 2, false);
        setup_pcm_ch(&mut original, 7, 0xD7, 6, 0, 0xFE, true);

        for _ in 0..200 {
            let _ = original.step_output_sample(&rom, 44_100);
        }

        let mut save_io = StateIo::save();
        original.state(&mut save_io);
        let bytes = save_io.into_bytes();

        let mut restored = X1010::new(8_000_000);
        let mut load_io = StateIo::load(bytes);
        restored.state(&mut load_io);
        assert!(load_io.failed().is_none());
        assert_eq!(original, restored);

        for _ in 0..256 {
            assert_eq!(
                original.step_output_sample(&rom, 44_100),
                restored.step_output_sample(&rom, 44_100)
            );
        }
    }
}
