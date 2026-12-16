//! Irem GA20 4-channel unsigned 8-bit PCM sample player.
//!
//! Used on Irem M92 (*In the Hunt*, *GunForce II*, *R-Type Leo*, *Hook*, *Undercover Cops*,
//! *Ninja Baseball Bat Man*) and Irem M107 arcade hardware.
//!
//! Features:
//! - 4 independent PCM channels mapped across 32 bytes (`0x00..=0x1F`, 8 registers per channel):
//!   - `+0x00` / `+0x01`: 16-bit start address word (low / high shifted by 8), shifted left by 4
//!     bits for 16-byte aligned 20-bit ROM addressing (`0x00000..=0xFFFFF`, 1 MiB);
//!   - `+0x02` / `+0x03`: 16-bit end address word (low / high shifted by 8), shifted left by 4
//!     bits;
//!   - `+0x04`: 8-bit playback rate divider (period = `256 - rate` native ticks at `clock / 4`);
//!   - `+0x05`: 8-bit volume, a gain of `v * 256 / (v + 10)`;
//!   - `+0x06`: control: bit 1 set starts playback from the start address, clear stops it;
//!   - `+0x07`: channel active status readback (`1` while playing, `0` when stopped);
//! - Unsigned 8-bit PCM decoding (`sample - 128`); a `0x00` sample byte ends playback (the end
//!   address registers are kept but do not stop it);
//! - Native `clock / 4` tick stepping (`894,886.25 Hz` at the standard `3.579545 MHz` clock) and
//!   fractional-accumulator resampling to arbitrary host output sample rates;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`GA20` v1).
//!
//! Sources (facts only): Irem M92 / M107 arcade hardware documentation and Nanao GA20 register
//! map specifications. The volume curve, the key-on bit and the end of playback follow MAME
//! 0.289's `iremga20.cpp` (BSD-3-Clause; Acho A. Tang, R. Belmont, Valley Bell).

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Number of hardware PCM channels on the Irem GA20.
pub const NUM_CHANNELS: usize = 4;

/// Total size of the GA20 register space in bytes (4 channels x 8 registers).
pub const NUM_REGS: usize = 32;

/// Standard master clock frequency in Hz on Irem M92 and M107 boards (`3.579545 MHz`).
pub const DEFAULT_CLOCK_HZ: u32 = 3_579_545;

/// Hardware clock divider producing the native channel tick clock (`clock / 4`).
pub const CLOCK_DIVIDER: u32 = 4;

/// 20-bit external sample ROM address mask (`1 MiB` address space).
pub const ROM_ADDR_MASK: u32 = 0x000F_FFFF;

/// Sample byte value (`0x00`) that immediately terminates channel playback.
pub const SAMPLE_TERMINATOR: u8 = 0x00;

/// Neutral midpoint of unsigned 8-bit PCM (`0x80` = zero amplitude).
pub const SAMPLE_CENTER: u8 = 0x80;

/// State of one of the 4 Irem GA20 PCM channels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ga20Channel {
    /// 20-bit ROM start byte address (`((reg1 << 8) | reg0) << 4`).
    pub start: u32,
    /// 20-bit ROM end byte address (`((reg3 << 8) | reg2) << 4`).
    pub end: u32,
    /// Current 20-bit ROM read position.
    pub pos: u32,
    /// 8-bit rate register (`period = 256 - rate` native ticks).
    pub rate: u8,
    /// The gain the volume register gives: `v * 256 / (v + 10)` (`0..=246`).
    pub volume: u8,
    /// Native ticks remaining until the next ROM byte fetch (`0` triggers immediate fetch).
    pub counter: u16,
    /// Currently latched unsigned 8-bit PCM byte (`0x80` = silent).
    pub sample: u8,
    /// True while the channel is actively playing.
    pub playing: bool,
}

impl Default for Ga20Channel {
    fn default() -> Self {
        Self::new()
    }
}

impl Ga20Channel {
    /// Creates a freshly reset, silent channel.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            start: 0,
            end: 0,
            pos: 0,
            rate: 0,
            volume: 0,
            counter: 0,
            sample: SAMPLE_CENTER,
            playing: false,
        }
    }

    /// Returns the hardware divider period in native ticks (`256 - rate`, in `1..=256`).
    #[inline]
    #[must_use]
    pub const fn period_ticks(&self) -> u16 {
        256 - (self.rate as u16)
    }

    /// Computes the exact sample playback rate in Hz for the given master `clock_hz`.
    #[inline]
    #[must_use]
    pub fn sample_rate_hz(&self, clock_hz: u32) -> f64 {
        let native_tick_hz = f64::from(clock_hz) / f64::from(CLOCK_DIVIDER);
        native_tick_hz / f64::from(self.period_ticks())
    }
}

/// Irem GA20 4-channel unsigned 8-bit PCM sample player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IremGa20 {
    /// Master input clock frequency in Hz (default `3,579,545 Hz`).
    pub clock_hz: u32,
    /// Raw 32-byte register file (`0x00..=0x1F`).
    pub regs: [u8; NUM_REGS],
    /// State of the 4 independent PCM channels.
    pub channels: [Ga20Channel; NUM_CHANNELS],
    /// Fractional tick accumulator for host-rate resampling (`native_hz / output_rate_hz`).
    tick_accum: u64,
    /// Most recently generated mono sample.
    last_sample: i16,
}

impl Default for IremGa20 {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK_HZ)
    }
}

impl IremGa20 {
    /// Creates a freshly reset GA20 running at `clock_hz`.
    #[must_use]
    pub const fn new(clock_hz: u32) -> Self {
        Self {
            clock_hz,
            regs: [0; NUM_REGS],
            channels: [
                Ga20Channel::new(),
                Ga20Channel::new(),
                Ga20Channel::new(),
                Ga20Channel::new(),
            ],
            tick_accum: 0,
            last_sample: 0,
        }
    }

    /// Resets all registers, channels, accumulators, and output while preserving `clock_hz`.
    pub fn reset(&mut self) {
        self.regs = [0; NUM_REGS];
        self.channels =
            [Ga20Channel::new(), Ga20Channel::new(), Ga20Channel::new(), Ga20Channel::new()];
        self.tick_accum = 0;
        self.last_sample = 0;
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

    /// Returns the native internal tick frequency in Hz (`clock_hz / 4`).
    #[inline]
    #[must_use]
    pub fn native_tick_rate_hz(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCK_DIVIDER)
    }

    /// Returns the exact sample playback rate in Hz for channel `ch` (`0..4`).
    #[must_use]
    pub fn channel_sample_rate_hz(&self, ch: usize) -> f64 {
        if ch >= NUM_CHANNELS {
            return 0.0;
        }
        self.channels[ch].sample_rate_hz(self.clock_hz)
    }

    /// Reads a GA20 register (`addr` masked to `0x00..=0x1F`).
    ///
    /// Reading offset `+7` of any channel (`0x07`, `0x0F`, `0x17`, `0x1F`) returns `1` if that
    /// channel is actively playing or `0` if stopped. Other offsets return the latched register
    /// byte.
    #[must_use]
    pub fn read_reg(&self, addr: u8) -> u8 {
        let offset = usize::from(addr & 0x1F);
        let ch = offset >> 3;
        let reg = offset & 0x07;
        if reg == 7 { u8::from(self.channels[ch].playing) } else { self.regs[offset] }
    }

    /// Writes a GA20 register (`addr` masked to `0x00..=0x1F`).
    ///
    /// Per-channel offsets (`ch = (addr & 0x1F) >> 3`, `reg = addr & 7`):
    /// - `0`: Start address low byte (bits `11..4` of 20-bit ROM address);
    /// - `1`: Start address high byte (bits `19..12` of 20-bit ROM address);
    /// - `2`: End address low byte (bits `11..4` of 20-bit ROM address);
    /// - `3`: End address high byte (bits `19..12` of 20-bit ROM address);
    /// - `4`: Rate divider (`period = 256 - rate` native ticks);
    /// - `5`: Volume (gain `v * 256 / (v + 10)`);
    /// - `6`: Control (bit 1 set starts playback from `start`, clear stops it);
    /// - `7`: Read-only status slot (writes are latched in `regs` without side effects).
    pub fn write_reg(&mut self, addr: u8, val: u8) {
        let offset = usize::from(addr & 0x1F);
        let ch = offset >> 3;
        let reg = offset & 0x07;
        self.regs[offset] = val;

        let channel = &mut self.channels[ch];
        match reg {
            0 => {
                channel.start = (channel.start & !0x0000_0FF0) | (u32::from(val) << 4);
            }
            1 => {
                channel.start = (channel.start & !0x000F_F000) | (u32::from(val) << 12);
            }
            2 => {
                channel.end = (channel.end & !0x0000_0FF0) | (u32::from(val) << 4);
            }
            3 => {
                channel.end = (channel.end & !0x000F_F000) | (u32::from(val) << 12);
            }
            4 => {
                channel.rate = val;
            }
            5 => {
                channel.volume = (u32::from(val) * 256 / (u32::from(val) + 10)) as u8;
            }
            6 => {
                if val & 0x02 == 0 {
                    channel.playing = false;
                    channel.sample = SAMPLE_CENTER;
                } else {
                    channel.playing = true;
                    channel.pos = channel.start & ROM_ADDR_MASK;
                    channel.counter = 0;
                    channel.sample = SAMPLE_CENTER;
                }
            }
            _ => {}
        }
    }

    /// Returns `true` if channel `ch` (`0..4`) is currently playing.
    #[inline]
    #[must_use]
    pub fn is_channel_active(&self, ch: usize) -> bool {
        ch < NUM_CHANNELS && self.channels[ch].playing
    }

    /// Returns a 4-bit active channel mask (bit `ch` = 1 when channel `ch` is playing).
    #[must_use]
    pub fn active_channel_mask(&self) -> u8 {
        let mut mask = 0u8;
        for (ch, channel) in self.channels.iter().enumerate() {
            if channel.playing {
                mask |= 1 << ch;
            }
        }
        mask
    }

    /// Returns the most recently generated mono output sample.
    #[inline]
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last_sample
    }

    /// Advances all 4 channels by one native GA20 tick (`clock_hz / 4`) using `rom` and returns
    /// the mixed signed 16-bit mono sample.
    pub fn step_tick(&mut self, rom: &[u8]) -> i16 {
        let mut mix: i32 = 0;

        for ch in &mut self.channels {
            if !ch.playing {
                continue;
            }

            if ch.counter == 0 {
                let raw = rom.get(ch.pos as usize).copied().unwrap_or(SAMPLE_TERMINATOR);
                if raw == SAMPLE_TERMINATOR {
                    ch.playing = false;
                    ch.sample = SAMPLE_CENTER;
                    continue;
                }
                ch.sample = raw;
                ch.pos = (ch.pos + 1) & ROM_ADDR_MASK;
                ch.counter = ch.period_ticks();
            }

            let pcm = i32::from(ch.sample) - i32::from(SAMPLE_CENTER);
            mix += pcm * i32::from(ch.volume);

            ch.counter -= 1;
        }

        // 4 channels * (-128..=127) * (0..=255) = [-130560, 129540]; >> 2 fits in i16 without
        // clipping full-scale mixes.
        let out = (mix >> 2).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        self.last_sample = out;
        out
    }

    /// Advances the GA20 by one host output sample period at `output_rate_hz`, averaging all
    /// native ticks elapsed in that period to suppress aliasing.
    pub fn step_sample(&mut self, rom: &[u8], output_rate_hz: u32) -> i16 {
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

        let mut sum: i64 = 0;
        for _ in 0..ticks {
            sum += i64::from(self.step_tick(rom));
        }
        let avg = (sum / (ticks as i64)).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        self.last_sample = avg;
        avg
    }

    /// Renders `out.len()` mono samples at `output_rate_hz` into `out` without allocating.
    pub fn step_samples(&mut self, rom: &[u8], output_rate_hz: u32, out: &mut [i16]) {
        for slot in out.iter_mut() {
            *slot = self.step_sample(rom, output_rate_hz);
        }
    }
}

impl Stateful for Ga20Channel {
    fn state(&mut self, io: &mut StateIo) {
        self.start.state(io);
        self.end.state(io);
        self.pos.state(io);
        self.rate.state(io);
        self.volume.state(io);
        self.counter.state(io);
        self.sample.state(io);
        self.playing.state(io);
    }
}

impl Stateful for IremGa20 {
    /// Section `GA20`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"GA20", 1, |io, _| {
            self.clock_hz.state(io);
            io.bytes(&mut self.regs);
            for ch in &mut self.channels {
                ch.state(io);
            }
            self.tick_accum.state(io);
            self.last_sample.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Configures a channel via raw GA20 register writes.
    fn configure_channel(
        chip: &mut IremGa20,
        ch: u8,
        start_word: u16,
        end_word: u16,
        rate: u8,
        volume: u8,
        play: u8,
    ) {
        let base = ch * 8;
        chip.write_reg(base, (start_word & 0xFF) as u8);
        chip.write_reg(base + 1, (start_word >> 8) as u8);
        chip.write_reg(base + 2, (end_word & 0xFF) as u8);
        chip.write_reg(base + 3, (end_word >> 8) as u8);
        chip.write_reg(base + 4, rate);
        chip.write_reg(base + 5, volume);
        chip.write_reg(base + 6, play);
    }

    #[test]
    fn exact_sample_playback_rate_hz_and_square_wave_frequency() {
        // Construct a 16-byte periodic square wave (8 high samples, 8 low samples) in ROM so that
        // one full wave cycle equals 16 ROM bytes. At rate = 176, period = 256 - 176 = 80 native
        // ticks per byte. At 3,579,545 Hz / 4 = 894,886.25 Hz native tick rate:
        //   sample_rate_hz = 894,886.25 / 80 = 11,186.078125 Hz
        //   wave_freq_hz   = 11,186.078125 / 16 = 699.1298828125 Hz
        let mut rom = vec![0x80u8; 0x2000];
        let start_addr = 0x0100usize;
        let end_addr = 0x1100usize; // 4096 bytes = 256 full square-wave cycles
        for (i, slot) in rom[start_addr..end_addr].iter_mut().enumerate() {
            *slot = if (i % 16) < 8 { 0xE0 } else { 0x20 };
        }

        let mut chip = IremGa20::default();
        let rate: u8 = 176;
        configure_channel(
            &mut chip,
            0,
            (start_addr >> 4) as u16,
            (end_addr >> 4) as u16,
            rate,
            255,
            0x02,
        );

        let expected_sample_rate =
            (DEFAULT_CLOCK_HZ as f64 / 4.0) / f64::from(256 - u16::from(rate));
        assert!((chip.channel_sample_rate_hz(0) - expected_sample_rate).abs() < 1e-9);
        assert!((expected_sample_rate - 11_186.078_125).abs() < 1e-6);

        // Measure positive-going zero crossings across 1 second of resampled 48 kHz audio.
        let output_rate = 48_000u32;
        let num_samples = 12_000usize; // 0.25 seconds
        let mut buf = vec![0i16; num_samples];
        chip.step_samples(&rom, output_rate, &mut buf);

        let mut rising_crossings = 0usize;
        for w in buf.windows(2) {
            if w[0] <= 0 && w[1] > 0 {
                rising_crossings += 1;
            }
        }
        let measured_wave_hz =
            (rising_crossings as f64) / (num_samples as f64 / f64::from(output_rate));
        let expected_wave_hz = expected_sample_rate / 16.0;
        assert!(
            (measured_wave_hz - expected_wave_hz).abs() < 5.0,
            "measured {measured_wave_hz:.2} Hz vs expected {expected_wave_hz:.2} Hz"
        );
    }

    #[test]
    fn rate_divider_exact_tick_period_for_multiple_rates() {
        for rate in [0u8, 128, 200, 250, 255] {
            let expected_period = usize::from(256 - u16::from(rate));
            let mut rom = vec![0x80u8; 0x0200];
            // Alternating +64 (0xC0) and -64 (0x40) samples starting at 0x0010.
            for (i, byte) in rom[0x0010..0x0100].iter_mut().enumerate() {
                *byte = if i % 2 == 0 { 0xC0 } else { 0x40 };
            }

            let mut chip = IremGa20::default();
            configure_channel(&mut chip, 1, 0x0001, 0x0010, rate, 255, 0x02);

            // First byte (0xC0 -> positive) must hold for exactly `expected_period` ticks.
            for tick in 0..expected_period {
                let s = chip.step_tick(&rom);
                assert!(s > 0, "rate={rate} tick={tick} expected positive, got {s}");
            }
            // Next byte (0x40 -> negative) must hold for exactly `expected_period` ticks.
            for tick in 0..expected_period {
                let s = chip.step_tick(&rom);
                assert!(s < 0, "rate={rate} tick={tick} expected negative, got {s}");
            }
        }
    }

    #[test]
    fn terminator_byte_zero_stops_channel_and_updates_status_readback() {
        let mut rom = vec![0x80u8; 0x0200];
        // Place 5 non-zero samples at 0x0020..0x0025 followed by a 0x00 terminator.
        rom[0x0020..0x0025].copy_from_slice(&[0xC0, 0xD0, 0xE0, 0xF0, 0xFF]);
        rom[0x0025] = SAMPLE_TERMINATOR;

        let mut chip = IremGa20::default();
        // Set end far past the terminator so the 0x00 byte is what stops playback.
        // rate = 252 -> period = 4 native ticks per byte.
        configure_channel(&mut chip, 2, 0x0002, 0x0010, 252, 200, 0x02);

        // Status register 0x17 (channel 2 offset +7) must read 1 while playing.
        assert_eq!(chip.read_reg(2 * 8 + 7), 1);
        assert_eq!(chip.active_channel_mask(), 0b0100);

        // 5 samples * 4 ticks = 20 ticks must all be active and non-zero.
        for tick in 0..20 {
            let s = chip.step_tick(&rom);
            assert!(s > 0, "tick {tick} expected positive sample, got {s}");
            assert_eq!(chip.read_reg(2 * 8 + 7), 1);
        }

        // Tick 20 fetches rom[0x0025] == 0x00 and immediately stops the channel.
        let stop_sample = chip.step_tick(&rom);
        assert_eq!(stop_sample, 0);
        assert_eq!(chip.read_reg(2 * 8 + 7), 0);
        assert!(!chip.is_channel_active(2));
        assert_eq!(chip.active_channel_mask(), 0);
    }

    #[test]
    fn end_address_does_not_stop_and_key_on_needs_bit_1() {
        let rom = vec![0xC0u8; 0x0200];
        let mut chip = IremGa20::default();
        // start = 0x0010, end = 0x0020; rate = 254 -> period = 2 ticks/byte. Only a 0x00 byte
        // ends playback (MAME `iremga20.cpp`), so it plays on past the end address.
        configure_channel(&mut chip, 3, 0x0001, 0x0002, 254, 255, 0x02);
        for tick in 0..64 {
            assert!(chip.step_tick(&rom) > 0, "tick {tick} expected active output");
        }
        assert_eq!(chip.read_reg(3 * 8 + 7), 1);
        // A control value without bit 1 stops it.
        chip.write_reg(3 * 8 + 6, 0x01);
        assert_eq!(chip.read_reg(3 * 8 + 7), 0);
        assert_eq!(chip.step_tick(&rom), 0);
    }

    #[test]
    fn volume_scaling_follows_the_register_curve_and_register_stop_halts_immediately() {
        let mut rom = vec![0x80u8; 0x0100];
        // Constant +100 amplitude (0x80 + 100 = 0xE4)
        rom[0x0010..0x0040].fill(0xE4);

        let mut samples = Vec::new();
        for vol in [0u8, 64, 128, 192, 255] {
            let mut chip = IremGa20::default();
            configure_channel(&mut chip, 0, 0x0001, 0x0004, 255, vol, 0x02);
            let s = chip.step_tick(&rom);
            let gain = i32::from(vol) * 256 / (i32::from(vol) + 10);
            let expected = ((100 * gain) >> 2) as i16;
            assert_eq!(s, expected, "vol={vol}");
            samples.push(s);
        }
        assert_eq!(samples[0], 0);
        assert!(samples.windows(2).all(|w| w[1] > w[0]));

        // Writing 0 to reg +6 immediately stops playback and clears status readback.
        let mut chip = IremGa20::default();
        configure_channel(&mut chip, 0, 0x0001, 0x0004, 255, 255, 0x02);
        assert!(chip.step_tick(&rom) > 0);
        assert_eq!(chip.read_reg(7), 1);
        chip.write_reg(6, 0);
        assert_eq!(chip.read_reg(7), 0);
        assert_eq!(chip.step_tick(&rom), 0);
    }

    #[test]
    fn four_channel_full_scale_mix_does_not_clip() {
        let mut rom = vec![0xFFu8; 0x0200];
        rom[0x0100..0x0200].fill(0x01);

        let mut chip = IremGa20::default();
        for ch in 0..4u8 {
            configure_channel(&mut chip, ch, 0x0001, 0x0010, 255, 255, 0x02);
        }
        assert_eq!(chip.active_channel_mask(), 0b1111);
        let peak_pos = chip.step_tick(&rom);
        // 4 * 127 * 246 >> 2 = 31242 (volume 255 is a gain of 246)
        assert_eq!(peak_pos, 31_242);

        for ch in 0..4u8 {
            configure_channel(&mut chip, ch, 0x0010, 0x0020, 255, 255, 0x02);
        }
        let peak_neg = chip.step_tick(&rom);
        // 4 * (-127) * 246 >> 2 = -31242
        assert_eq!(peak_neg, -31_242);
    }

    #[test]
    fn savestate_roundtrip_produces_identical_output() {
        let mut rom = vec![0x80u8; 0x0400];
        for (i, b) in rom.iter_mut().enumerate() {
            let v = ((i * 29 + 17) & 0xFF) as u8;
            *b = if v == 0 { 1 } else { v };
        }

        let mut original = IremGa20::default();
        configure_channel(&mut original, 0, 0x0001, 0x0020, 180, 220, 0x02);
        configure_channel(&mut original, 2, 0x0010, 0x0030, 210, 160, 0x01);

        for _ in 0..123 {
            let _ = original.step_sample(&rom, 44_100);
        }

        let mut save_io = StateIo::save();
        original.state(&mut save_io);
        let bytes = save_io.into_bytes();

        let mut restored = IremGa20::new(1_000_000);
        let mut load_io = StateIo::load(bytes);
        restored.state(&mut load_io);
        assert!(load_io.failed().is_none());
        assert_eq!(original, restored);

        for _ in 0..256 {
            assert_eq!(original.step_sample(&rom, 44_100), restored.step_sample(&rom, 44_100));
        }
    }
}
