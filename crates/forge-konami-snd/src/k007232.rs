//! Konami K007232 dual-channel 7-bit PCM sample player.
//!
//! Used on late-1980s Konami arcade boards (Haunted Castle, Ajax, Aliens, Contra/Super Contra
//! derivatives, Gradius II, etc.).
//!
//! Hardware summary:
//! - 2 independent PCM channels, each addressing a 17-bit sample window (`128 KiB`) plus an
//!   external PCB bank offset via [`K007232::set_bank`];
//! - 12-bit reloadable frequency up-counter clocked at `clock_hz / 4`, yielding sample playback
//!   rate `clock_hz / (4 * (4096 - freq))`;
//! - 7-bit unsigned PCM samples (`bits 6..0`, centered at `64`) with `bit 7` (`0x80`) acting as
//!   the hardware end-of-sample marker (triggering either loop reload or voice stop);
//! - External volume latch register (`0x0C`) plus configurable stereo/dual volume gains;
//! - `forge-state` serialization (`K072` v1).

use forge_state::{StateIo, Stateful};

use crate::SampleMemory;

/// Standard K007232 master clock in Hz (`3.579545 MHz`).
pub const K007232_CLOCK_HZ: u32 = 3_579_545;

/// Master clocks per native stereo output sample (`128` -> `~27,965.2 Hz` at `3.579545 MHz`).
pub const CLOCKS_PER_SAMPLE: u32 = 128;

/// Divider ticks (`clock / 4`) executed per native output sample (`128 / 4 = 32`).
const TICKS_PER_SAMPLE: u32 = CLOCKS_PER_SAMPLE / 4;

/// 17-bit internal channel address mask (`128 KiB` per channel window).
pub const ADDR_MASK: u32 = 0x0001_FFFF;

/// Internal state of one K007232 PCM channel.
#[derive(Debug, Clone, Default)]
struct Channel {
    freq: u16,
    counter: u16,
    start_addr: u32,
    cur_addr: u32,
    bank_offset: u32,
    playing: bool,
    loop_enable: bool,
    cur_sample: i16,
    vol_left: u8,
    vol_right: u8,
}

impl Channel {
    fn key_on<M: SampleMemory + ?Sized>(&mut self, mem: Option<&M>) {
        self.cur_addr = self.start_addr & ADDR_MASK;
        self.counter = self.freq & 0x0FFF;
        self.playing = true;
        if let Some(m) = mem {
            self.fetch_current(m);
        }
    }

    fn fetch_current<M: SampleMemory + ?Sized>(&mut self, mem: &M) {
        let raw = mem.read_byte(self.bank_offset.wrapping_add(self.cur_addr & ADDR_MASK));
        if (raw & 0x80) != 0 {
            if self.loop_enable {
                self.cur_addr = self.start_addr & ADDR_MASK;
                let looped =
                    mem.read_byte(self.bank_offset.wrapping_add(self.cur_addr & ADDR_MASK));
                if (looped & 0x80) != 0 {
                    self.playing = false;
                    self.cur_sample = 0;
                } else {
                    self.cur_sample = (i16::from(looped & 0x7F) - 64) << 8;
                }
            } else {
                self.playing = false;
                self.cur_sample = 0;
            }
        } else {
            self.cur_sample = (i16::from(raw & 0x7F) - 64) << 8;
        }
    }

    fn step_sample<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> (i32, i32) {
        if !self.playing {
            return (0, 0);
        }

        // Advance the 12-bit frequency counter by TICKS_PER_SAMPLE (32) divider ticks and
        // average the channel output across the sample period for clean timing.
        let mut acc = 0i64;
        let mut remaining = TICKS_PER_SAMPLE;
        let reload = u32::from(self.freq & 0x0FFF);

        while remaining > 0 {
            if !self.playing {
                break;
            }
            let cur_cnt = u32::from(self.counter & 0x0FFF);
            let to_overflow = 4096 - cur_cnt;
            if remaining < to_overflow {
                acc += i64::from(self.cur_sample) * i64::from(remaining);
                self.counter = (cur_cnt + remaining) as u16;
                remaining = 0;
            } else {
                acc += i64::from(self.cur_sample) * i64::from(to_overflow);
                remaining -= to_overflow;
                self.counter = reload as u16;
                self.cur_addr = (self.cur_addr + 1) & ADDR_MASK;
                self.fetch_current(mem);
            }
        }

        let avg = (acc / i64::from(TICKS_PER_SAMPLE)) as i32;
        let l = (avg * i32::from(self.vol_left)) >> 4;
        let r = (avg * i32::from(self.vol_right)) >> 4;
        (l, r)
    }
}

/// Konami K007232 dual-channel 7-bit PCM synthesizer.
#[derive(Debug, Clone)]
pub struct K007232 {
    clock_hz: u32,
    regs: [u8; 14],
    port_latch: u8,
    channels: [Channel; 2],
}

impl Default for K007232 {
    fn default() -> Self {
        Self::new()
    }
}

impl K007232 {
    /// Creates a new K007232 clocked at `3.579545 MHz`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(K007232_CLOCK_HZ)
    }

    /// Creates a new K007232 with a custom master clock in Hz.
    ///
    /// # Panics
    /// Panics if `clock_hz == 0`.
    #[must_use]
    pub fn with_clock(clock_hz: u32) -> Self {
        assert!(clock_hz > 0, "K007232 master clock must be non-zero");
        let mut ch0 = Channel::default();
        let mut ch1 = Channel::default();
        ch0.vol_left = 15;
        ch0.vol_right = 15;
        ch1.vol_left = 15;
        ch1.vol_right = 15;
        Self { clock_hz, regs: [0; 14], port_latch: 0xFF, channels: [ch0, ch1] }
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

    /// Returns the native stereo output sample rate in Hz (`clock_hz / 128`).
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Sets the external sample ROM byte offset for channel 0 (`bank_a`) and channel 1 (`bank_b`).
    pub fn set_bank(&mut self, bank_a: u32, bank_b: u32) {
        self.channels[0].bank_offset = bank_a;
        self.channels[1].bank_offset = bank_b;
    }

    /// Sets explicit stereo volume levels (`0..=15`) for channel `ch` (`0` or `1`).
    pub fn set_volume(&mut self, ch: usize, left: u8, right: u8) {
        if let Some(c) = self.channels.get_mut(ch) {
            c.vol_left = left & 0x0F;
            c.vol_right = right & 0x0F;
        }
    }

    /// Returns the last value written to external volume/port register `0x0C`.
    #[must_use]
    pub const fn port_latch(&self) -> u8 {
        self.port_latch
    }

    /// Returns `true` if channel `ch` (`0` or `1`) is currently playing.
    #[must_use]
    pub fn is_playing(&self, ch: usize) -> bool {
        self.channels.get(ch).is_some_and(|c| c.playing)
    }

    /// Reads register `offset` (`0x00..=0x0D`). Reading `0x05` or `0x0B` triggers key-on for
    /// channel 0 or channel 1 respectively (matching real K007232 hardware strobe behavior).
    pub fn read<M: SampleMemory + ?Sized>(&mut self, offset: u8, mem: Option<&M>) -> u8 {
        let reg = (offset & 0x0F) as usize;
        match reg {
            0x05 => {
                self.channels[0].key_on(mem);
                0
            }
            0x0B => {
                self.channels[1].key_on(mem);
                0
            }
            0x00..=0x0D => self.regs[reg],
            _ => 0,
        }
    }

    /// Writes register `offset` (`0x00..=0x0D`).
    pub fn write<M: SampleMemory + ?Sized>(&mut self, offset: u8, data: u8, mem: Option<&M>) {
        let reg = (offset & 0x0F) as usize;
        if reg < self.regs.len() {
            self.regs[reg] = data;
        }
        match reg {
            0x00 => {
                self.channels[0].freq = (self.channels[0].freq & 0x0F00) | u16::from(data);
            }
            0x01 => {
                self.channels[0].freq =
                    (self.channels[0].freq & 0x00FF) | (u16::from(data & 0x0F) << 8);
            }
            0x02 => {
                self.channels[0].start_addr =
                    (self.channels[0].start_addr & 0x0001_FF00) | u32::from(data);
            }
            0x03 => {
                self.channels[0].start_addr =
                    (self.channels[0].start_addr & 0x0001_00FF) | (u32::from(data) << 8);
            }
            0x04 => {
                self.channels[0].start_addr =
                    (self.channels[0].start_addr & 0x0000_FFFF) | (u32::from(data & 0x01) << 16);
            }
            0x05 => {
                self.channels[0].key_on(mem);
            }
            0x06 => {
                self.channels[1].freq = (self.channels[1].freq & 0x0F00) | u16::from(data);
            }
            0x07 => {
                self.channels[1].freq =
                    (self.channels[1].freq & 0x00FF) | (u16::from(data & 0x0F) << 8);
            }
            0x08 => {
                self.channels[1].start_addr =
                    (self.channels[1].start_addr & 0x0001_FF00) | u32::from(data);
            }
            0x09 => {
                self.channels[1].start_addr =
                    (self.channels[1].start_addr & 0x0001_00FF) | (u32::from(data) << 8);
            }
            0x0A => {
                self.channels[1].start_addr =
                    (self.channels[1].start_addr & 0x0000_FFFF) | (u32::from(data & 0x01) << 16);
            }
            0x0B => {
                self.channels[1].key_on(mem);
            }
            0x0C => {
                // External volume latch: low nibble = ch0 volume, high nibble = ch1 volume.
                self.port_latch = data;
                let v0 = data & 0x0F;
                let v1 = (data >> 4) & 0x0F;
                self.channels[0].vol_left = v0;
                self.channels[0].vol_right = v0;
                self.channels[1].vol_left = v1;
                self.channels[1].vol_right = v1;
            }
            0x0D => {
                self.channels[0].loop_enable = (data & 0x01) != 0;
                self.channels[1].loop_enable = (data & 0x02) != 0;
            }
            _ => {}
        }
    }

    /// Advances both channels by one native sample (`128` master clocks) and returns stereo `(L, R)`.
    pub fn step_sample_stereo<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        let (l0, r0) = self.channels[0].step_sample(mem);
        let (l1, r1) = self.channels[1].step_sample(mem);
        let mix_l = ((l0 + l1) >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let mix_r = ((r0 + r1) >> 1).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        (mix_l, mix_r)
    }

    /// Advances both channels by one native sample and returns a mono downmix.
    pub fn step_sample<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> i16 {
        let (l, r) = self.step_sample_stereo(mem);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }
}

impl Stateful for K007232 {
    /// Section `K072`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"K072", 1, |io, _| {
            self.clock_hz.state(io);
            self.regs.state(io);
            self.port_latch.state(io);
            for ch in &mut self.channels {
                ch.freq.state(io);
                ch.counter.state(io);
                ch.start_addr.state(io);
                ch.cur_addr.state(io);
                ch.bank_offset.state(io);
                ch.playing.state(io);
                ch.loop_enable.state(io);
                ch.cur_sample.state(io);
                ch.vol_left.state(io);
                ch.vol_right.state(io);
            }
            if io.loading() && self.clock_hz == 0 {
                io.fail("K007232 clock_hz must be non-zero");
            }
        });
    }
}
