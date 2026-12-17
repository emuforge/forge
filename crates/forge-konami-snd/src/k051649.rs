//! Konami K051649 (SCC - Sound Creative Chip) 5-channel 32-byte wavetable synthesizer.
//!
//! Used in Gradius / Nemesis 2, Haunted Castle, City Bomber, Hexion, and Konami MSX2 cartridges.
//!
//! Hardware summary:
//! - 5 wavetable channels with 32-byte signed 8-bit waveforms (`-128..=127`);
//! - Classic K051649 shares Waveform 4 (`0x60..=0x7F`) between Channels 4 and 5 (index 3 & 4);
//!   optional independent Channel 5 waveform is also accessible via [`K051649::write_wave_ch4`]
//!   (SCC+ compatibility);
//! - 12-bit period divider (`fnum` in `0..=4095`) clocked at `clock_hz`:
//!   `f_out = clock_hz / (32 * (fnum + 1))` for `fnum >= 9` (`fnum <= 8` holds silent per SCC
//!   hardware behavior);
//! - 4-bit per-channel volume (`0..=15`) and 5-bit channel enable mask (`0x8F`, mirrored at
//!   `0x90..=0x9F`);
//! - `forge-state` serialization (`K516` v1).

use forge_state::{StateIo, Stateful};

/// Standard K051649 master clock in Hz (`3.579545 MHz`).
pub const K051649_CLOCK_HZ: u32 = 3_579_545;

/// Master clocks per native output sample (`64` -> `~55,930.39 Hz` at `3.579545 MHz`).
pub const CLOCKS_PER_SAMPLE: u32 = 64;

/// Internal SCC divider ticks (`clock_hz`) per native output sample (`64`).
const TICKS_PER_SAMPLE: u32 = CLOCKS_PER_SAMPLE;

/// Number of wavetable channels on the K051649 SCC.
pub const NUM_CHANNELS: usize = 5;

/// Number of signed 8-bit samples in each channel's waveform table.
pub const WAVE_LEN: usize = 32;

/// Internal state of one K051649 SCC channel.
#[derive(Debug, Clone, Default)]
struct Channel {
    wave: [i8; WAVE_LEN],
    period: u16,
    counter: u16,
    wave_pos: u8,
    volume: u8,
    enabled: bool,
}

impl Channel {
    fn step_sample(&mut self) -> i32 {
        if !self.enabled || self.volume == 0 || self.period < 9 {
            return 0;
        }

        let reload = u32::from(self.period & 0x0FFF) + 1;
        let mut acc = 0i64;
        let mut remaining = TICKS_PER_SAMPLE;

        while remaining > 0 {
            let cur_sample = i64::from(self.wave[usize::from(self.wave_pos & 0x1F)]);
            let cur_cnt = u32::from(self.counter);
            let step_len = if cur_cnt == 0 { reload } else { cur_cnt };
            if remaining < step_len {
                acc += cur_sample * i64::from(remaining);
                self.counter = (step_len - remaining) as u16;
                remaining = 0;
            } else {
                acc += cur_sample * i64::from(step_len);
                remaining -= step_len;
                self.counter = reload as u16;
                self.wave_pos = (self.wave_pos + 1) & 0x1F;
            }
        }

        let avg = (acc / i64::from(TICKS_PER_SAMPLE)) as i32; // -128..=127
        (avg * i32::from(self.volume & 0x0F)) << 3
    }
}

/// Konami K051649 (SCC) 5-channel wavetable synthesizer.
#[derive(Debug, Clone)]
pub struct K051649 {
    clock_hz: u32,
    shared_ch34_wave: bool,
    key_mask: u8,
    channels: [Channel; NUM_CHANNELS],
}

impl Default for K051649 {
    fn default() -> Self {
        Self::new()
    }
}

impl K051649 {
    /// Creates a new K051649 SCC clocked at `3.579545 MHz` (classic shared Ch4/Ch5 waveform mode).
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(K051649_CLOCK_HZ)
    }

    /// Creates a new K051649 SCC with a custom master clock in Hz.
    ///
    /// # Panics
    /// Panics if `clock_hz == 0`.
    #[must_use]
    pub fn with_clock(clock_hz: u32) -> Self {
        assert!(clock_hz > 0, "K051649 master clock must be non-zero");
        Self {
            clock_hz,
            shared_ch34_wave: true,
            key_mask: 0,
            channels: core::array::from_fn(|_| Channel::default()),
        }
    }

    /// Resets the chip while preserving master clock and shared-waveform mode.
    pub fn reset(&mut self) {
        let clk = self.clock_hz;
        let shared = self.shared_ch34_wave;
        *self = Self::with_clock(clk);
        self.shared_ch34_wave = shared;
    }

    /// Enables or disables SCC+ independent Channel 5 waveform mode (`false` = classic shared).
    pub fn set_independent_ch5_wave(&mut self, independent: bool) {
        self.shared_ch34_wave = !independent;
    }

    /// Returns the master clock frequency in Hz.
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Returns the native output sample rate in Hz (`clock_hz / 64`).
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Writes a byte directly into Channel 5's (index 4) 32-byte waveform table (`offset & 0x1F`),
    /// useful in SCC+ mode.
    pub fn write_wave_ch4(&mut self, offset: u8, data: u8) {
        self.channels[4].wave[usize::from(offset & 0x1F)] = data as i8;
    }

    /// Reads from the SCC memory-mapped register window (`offset` relative to `$9800`, `0x00..=0x9F`).
    #[must_use]
    pub fn read(&self, offset: u8) -> u8 {
        let reg = if (0x90..=0x9F).contains(&offset) { offset - 0x10 } else { offset };
        match reg {
            0x00..=0x1F => self.channels[0].wave[usize::from(reg)] as u8,
            0x20..=0x3F => self.channels[1].wave[usize::from(reg - 0x20)] as u8,
            0x40..=0x5F => self.channels[2].wave[usize::from(reg - 0x40)] as u8,
            0x60..=0x7F => self.channels[3].wave[usize::from(reg - 0x60)] as u8,
            0x80..=0x89 => {
                let ch = usize::from((reg - 0x80) >> 1);
                if (reg & 1) == 0 {
                    (self.channels[ch].period & 0xFF) as u8
                } else {
                    ((self.channels[ch].period >> 8) & 0x0F) as u8
                }
            }
            0x8A..=0x8E => self.channels[usize::from(reg - 0x8A)].volume,
            0x8F => self.key_mask,
            _ => 0xFF,
        }
    }

    /// Writes to the SCC memory-mapped register window (`offset` relative to `$9800`, `0x00..=0x9F`).
    pub fn write(&mut self, offset: u8, data: u8) {
        let reg = if (0x90..=0x9F).contains(&offset) { offset - 0x10 } else { offset };
        match reg {
            0x00..=0x1F => self.channels[0].wave[usize::from(reg)] = data as i8,
            0x20..=0x3F => self.channels[1].wave[usize::from(reg - 0x20)] = data as i8,
            0x40..=0x5F => self.channels[2].wave[usize::from(reg - 0x40)] = data as i8,
            0x60..=0x7F => {
                let idx = usize::from(reg - 0x60);
                self.channels[3].wave[idx] = data as i8;
                if self.shared_ch34_wave {
                    self.channels[4].wave[idx] = data as i8;
                }
            }
            0x80..=0x89 => {
                let ch = usize::from((reg - 0x80) >> 1);
                if (reg & 1) == 0 {
                    self.channels[ch].period =
                        (self.channels[ch].period & 0x0F00) | u16::from(data);
                } else {
                    self.channels[ch].period =
                        (self.channels[ch].period & 0x00FF) | (u16::from(data & 0x0F) << 8);
                }
            }
            0x8A..=0x8E => {
                self.channels[usize::from(reg - 0x8A)].volume = data & 0x0F;
            }
            0x8F => {
                self.key_mask = data & 0x1F;
                for (i, ch) in self.channels.iter_mut().enumerate() {
                    ch.enabled = (self.key_mask & (1 << i)) != 0;
                }
            }
            _ => {}
        }
    }

    /// Advances all 5 channels by one native sample (`64` master clocks) and returns mono PCM.
    pub fn step_sample(&mut self) -> i16 {
        let mut mix = 0i32;
        for ch in &mut self.channels {
            mix += ch.step_sample();
        }
        (mix >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }

    /// Advances all 5 channels by one native sample and returns dual-mono stereo `(s, s)`.
    pub fn step_sample_stereo(&mut self) -> (i16, i16) {
        let s = self.step_sample();
        (s, s)
    }
}

impl Stateful for K051649 {
    /// Section `K516`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"K516", 1, |io, _| {
            self.clock_hz.state(io);
            self.shared_ch34_wave.state(io);
            self.key_mask.state(io);
            for ch in &mut self.channels {
                ch.wave.state(io);
                ch.period.state(io);
                ch.counter.state(io);
                ch.wave_pos.state(io);
                ch.volume.state(io);
                ch.enabled.state(io);
            }
            if io.loading() && self.clock_hz == 0 {
                io.fail("K051649 clock_hz must be non-zero");
            }
        });
    }
}
