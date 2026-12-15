//! Konami K005289 dual-channel 12-bit programmable timer wavetable generator.
//!
//! Used in early Konami arcade hardware including Nemesis / Gradius, TwinBee, and Bubble System
//! boards alongside an AY-3-8910 PSG (which supplies the external 4-bit volume and 3-bit PROM
//! waveform bank lines).
//!
//! Hardware summary:
//! - 2 independent 12-bit frequency timer channels with latched frequency updates (`ld1`/`ld2`
//!   latch a 12-bit value from the address bus; `tg1`/`tg2` commit the latched value into the
//!   active reload register);
//! - Each channel's 12-bit up-counter counts from `freq` to `0x1000` (`4096`) at `clock_hz`,
//!   stepping a 5-bit waveform address (`0..=31`) through an external 4-bit wavetable PROM
//!   (`SampleMemory`), giving exact output frequency `f_out = clock_hz / (32 * (4096 - freq))`;
//! - 3-bit waveform bank select (`0..=7`, 32 bytes each) and 4-bit volume (`0..=15`) per channel;
//! - `forge-state` serialization (`K052` v1).

use forge_state::{StateIo, Stateful};

use crate::SampleMemory;

/// Standard K005289 master clock in Hz (`3.579545 MHz`).
pub const K005289_CLOCK_HZ: u32 = 3_579_545;

/// Master clocks per native output sample (`64` -> `~55,930.39 Hz` at `3.579545 MHz`).
pub const CLOCKS_PER_SAMPLE: u32 = 64;

/// Internal state of one K005289 wavetable timer channel.
#[derive(Debug, Clone, Default)]
struct Channel {
    /// Latched 12-bit frequency value (set via `ld1`/`ld2`).
    latch: u16,
    /// Active 12-bit reload value (committed via `tg1`/`tg2`).
    freq: u16,
    /// Current 12-bit up-counter (`freq..4096`).
    counter: u16,
    /// Current 5-bit wavetable address (`0..=31`).
    wave_pos: u8,
    /// External 3-bit PROM waveform bank (`0..=7`).
    wave_bank: u8,
    /// External 4-bit volume (`0..=15`).
    volume: u8,
}

impl Channel {
    fn step_sample<M: SampleMemory + ?Sized>(&mut self, prom: &M) -> i32 {
        if self.volume == 0 {
            // Even when muted, the hardware timer counter still advances.
            self.advance_counter_only();
            return 0;
        }

        let mut acc = 0i64;
        let mut remaining = CLOCKS_PER_SAMPLE;
        let reload = u32::from(self.freq & 0x0FFF);
        let bank_base = u32::from(self.wave_bank & 0x07) << 5;

        while remaining > 0 {
            let raw = prom.read_byte(bank_base | u32::from(self.wave_pos & 0x1F)) & 0x0F;
            let sample = i64::from(raw) - 8; // Signed 4-bit centered (-8..=+7)
            let cur_cnt = u32::from(self.counter & 0x0FFF);
            let to_overflow = 4096 - cur_cnt;
            if remaining < to_overflow {
                acc += sample * i64::from(remaining);
                self.counter = (cur_cnt + remaining) as u16;
                remaining = 0;
            } else {
                acc += sample * i64::from(to_overflow);
                remaining -= to_overflow;
                self.counter = reload as u16;
                self.wave_pos = (self.wave_pos + 1) & 0x1F;
            }
        }

        let avg = (acc * 256) / i64::from(CLOCKS_PER_SAMPLE); // Fixed 8.8 centered (-2048..=+1792)
        ((avg * i64::from(self.volume & 0x0F)) >> 3) as i32
    }

    fn advance_counter_only(&mut self) {
        let mut remaining = CLOCKS_PER_SAMPLE;
        let reload = u32::from(self.freq & 0x0FFF);
        while remaining > 0 {
            let cur_cnt = u32::from(self.counter & 0x0FFF);
            let to_overflow = 4096 - cur_cnt;
            if remaining < to_overflow {
                self.counter = (cur_cnt + remaining) as u16;
                remaining = 0;
            } else {
                remaining -= to_overflow;
                self.counter = reload as u16;
                self.wave_pos = (self.wave_pos + 1) & 0x1F;
            }
        }
    }
}

/// Konami K005289 dual-channel 12-bit programmable timer wavetable generator.
#[derive(Debug, Clone)]
pub struct K005289 {
    clock_hz: u32,
    channels: [Channel; 2],
}

impl Default for K005289 {
    fn default() -> Self {
        Self::new()
    }
}

impl K005289 {
    /// Creates a new K005289 clocked at `3.579545 MHz`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(K005289_CLOCK_HZ)
    }

    /// Creates a new K005289 with a custom master clock in Hz.
    ///
    /// # Panics
    /// Panics if `clock_hz == 0`.
    #[must_use]
    pub fn with_clock(clock_hz: u32) -> Self {
        assert!(clock_hz > 0, "K005289 master clock must be non-zero");
        Self { clock_hz, channels: [Channel::default(), Channel::default()] }
    }

    /// Resets the chip while preserving master clock.
    pub fn reset(&mut self) {
        let clk = self.clock_hz;
        *self = Self::with_clock(clk);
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

    /// Asserts `LD1`: latches the 12-bit address bus value into Channel 0's frequency latch.
    pub fn ld1(&mut self, addr12: u16) {
        self.channels[0].latch = addr12 & 0x0FFF;
    }

    /// Asserts `LD2`: latches the 12-bit address bus value into Channel 1's frequency latch.
    pub fn ld2(&mut self, addr12: u16) {
        self.channels[1].latch = addr12 & 0x0FFF;
    }

    /// Asserts `TG1`: commits Channel 0's latched 12-bit frequency into its active reload register.
    pub fn tg1(&mut self) {
        self.channels[0].freq = self.channels[0].latch;
        self.channels[0].counter = self.channels[0].freq;
    }

    /// Asserts `TG2`: commits Channel 1's latched 12-bit frequency into its active reload register.
    pub fn tg2(&mut self) {
        self.channels[1].freq = self.channels[1].latch;
        self.channels[1].counter = self.channels[1].freq;
    }

    /// Sets external control parameters for channel `ch` (`0` or `1`) from the companion AY-3-8910
    /// I/O port byte: bits `3..=0` = 4-bit volume (`0..=15`), bits `7..=5` = 3-bit PROM wave bank.
    pub fn write_control_port(&mut self, ch: usize, port_byte: u8) {
        if let Some(c) = self.channels.get_mut(ch) {
            c.volume = port_byte & 0x0F;
            c.wave_bank = (port_byte >> 5) & 0x07;
        }
    }

    /// Sets channel `ch` (`0` or `1`) volume (`0..=15`) directly.
    pub fn set_volume(&mut self, ch: usize, volume: u8) {
        if let Some(c) = self.channels.get_mut(ch) {
            c.volume = volume & 0x0F;
        }
    }

    /// Sets channel `ch` (`0` or `1`) PROM waveform bank (`0..=7`) directly.
    pub fn set_wave_bank(&mut self, ch: usize, bank: u8) {
        if let Some(c) = self.channels.get_mut(ch) {
            c.wave_bank = bank & 0x07;
        }
    }

    /// Returns the active 12-bit frequency reload value for channel `ch` (`0` or `1`).
    #[must_use]
    pub fn active_freq(&self, ch: usize) -> u16 {
        self.channels.get(ch).map_or(0, |c| c.freq)
    }

    /// Advances both channels by one native sample (`64` master clocks) reading 4-bit waveforms
    /// from `prom`, and returns mono PCM.
    pub fn step_sample<M: SampleMemory + ?Sized>(&mut self, prom: &M) -> i16 {
        let s0 = self.channels[0].step_sample(prom);
        let s1 = self.channels[1].step_sample(prom);
        ((s0 + s1) >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }

    /// Advances both channels by one native sample and returns dual-mono stereo `(s, s)`.
    pub fn step_sample_stereo<M: SampleMemory + ?Sized>(&mut self, prom: &M) -> (i16, i16) {
        let s = self.step_sample(prom);
        (s, s)
    }
}

impl Stateful for K005289 {
    /// Section `K052`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"K052", 1, |io, _| {
            self.clock_hz.state(io);
            for ch in &mut self.channels {
                ch.latch.state(io);
                ch.freq.state(io);
                ch.counter.state(io);
                ch.wave_pos.state(io);
                ch.wave_bank.state(io);
                ch.volume.state(io);
            }
            if io.loading() && self.clock_hz == 0 {
                io.fail("K005289 clock_hz must be non-zero");
            }
        });
    }
}
