//! Namco C140 (24-channel) and C219 (16-channel) PCM audio synthesizers.
//!
//! Features:
//! - [`Variant::C140`] (Namco System 2 / System 21): 24 independent channels across a 512-byte
//!   register space (`0x000..=0x1FF`, 16 bytes per channel plus global control registers), 12-bit
//!   signed linear PCM (8-bit or 12-bit ROM fetch) and 8-bit compressed floating-point PCM,
//!   per-channel 8-bit bank register, and 16-bit start/end/loop pointers;
//! - [`Variant::C219`] (Namco NA-1 / NA-2): 16 independent channels (`0x000..=0x0FF`) plus
//!   4-group 2-bit bank registers at `0x1F0..=0x1F7` (`0x1F7` ch 0..3, `0x1F1` ch 4..7,
//!   `0x1F3` ch 8..11, `0x1F5` ch 12..15, 128 KiB per bank), 8-bit signed linear PCM, 8-bit
//!   Namco mu-law compressed PCM, 16-bit LFSR pseudo-random noise mode, and right-channel phase
//!   inversion;
//! - 16-bit frequency step with 16-bit fractional phase accumulator and linear sample
//!   interpolation;
//! - Independent 8-bit stereo left and right channel volumes (`lvol`, `rvol`);
//! - Zero per-sample heap allocations, `#![forbid(unsafe_code)]`, and `forge-state`
//!   serialization (`C140` v1).
//!
//! Sources (facts only): Public Namco C140 / C219 (ASIC219) hardware register maps and VGM 1.61
//! specification notes.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Maximum number of PCM channels supported by this chip family (C140 = 24).
pub const MAX_CHANNELS: usize = 24;

/// Number of hardware channels on the Namco C140.
pub const C140_CHANNELS: usize = 24;

/// Number of hardware channels on the Namco C219 (ASIC219).
pub const C219_CHANNELS: usize = 16;

/// Size of the chip register map in bytes (`0x000..=0x1FF`).
pub const REG_SIZE: usize = 0x200;

/// Default native sample clock for Namco C140 on System 2 (`21,390 Hz` nominal).
pub const C140_DEFAULT_RATE_HZ: u32 = 21_390;

/// Default native sample clock for Namco C219 on NA-1 (`44,100 Hz` nominal).
pub const C219_DEFAULT_RATE_HZ: u32 = 44_100;

/// Channel mode byte bits for [`Variant::C140`] (register offset `+0x05`).
pub mod mode_c140 {
    /// Bit 7 (`0x80`): Key-on trigger on write; active/busy status on read.
    pub const KEYON: u8 = 0x80;
    /// Bit 4 (`0x10`): Enable looping from `loop_addr` upon reaching `end_addr`.
    pub const LOOP: u8 = 0x10;
    /// Bit 3 (`0x08`): Select 8-bit compressed PCM instead of linear signed PCM.
    pub const COMPRESSED: u8 = 0x08;
}

/// Channel mode byte bits for [`Variant::C219`] (register offset `+0x05`).
pub mod mode_c219 {
    /// Bit 7 (`0x80`): Key-on trigger on write; active/busy status on read.
    pub const KEYON: u8 = 0x80;
    /// Bit 6 (`0x40`): Invert right-channel output phase (surround/widening effect).
    pub const INVERT: u8 = 0x40;
    /// Bit 4 (`0x10`): Enable looping from `loop_addr` upon reaching `end_addr`.
    pub const LOOP: u8 = 0x10;
    /// Bit 2 (`0x04`): Enable 16-bit LFSR pseudo-random noise generator instead of ROM PCM.
    pub const NOISE: u8 = 0x04;
    /// Bit 0 (`0x01`): Select 8-bit Namco mu-law compressed PCM instead of 8-bit signed linear.
    pub const MULAW: u8 = 0x01;
}

/// Chip hardware variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Variant {
    /// Namco C140: 24 channels, per-channel bank register, 12-bit linear + 8-bit compressed PCM.
    #[default]
    C140,
    /// Namco C219 (ASIC219): 16 channels, 4 shared 2-bit banks (`0x1F0..=0x1F7`), 8-bit linear +
    /// 8-bit Namco mu-law + pseudo-random noise + right-channel phase inversion.
    C219,
}

impl Variant {
    /// Returns the number of active hardware channels for this variant.
    #[must_use]
    pub const fn channel_count(self) -> usize {
        match self {
            Self::C140 => C140_CHANNELS,
            Self::C219 => C219_CHANNELS,
        }
    }
}

/// Sample ROM layout used for C140 linear PCM reads (`mode_c140::COMPRESSED == 0`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LinearFormat {
    /// 1 byte per sample: signed 8-bit PCM placed in the upper 8 bits of the 12-bit DAC
    /// (`(byte as i8 as i16) << 8`), matching standard 8-bit EPROM boards.
    #[default]
    Linear8,
    /// 2 bytes per sample (big-endian 16-bit word): 12-bit signed PCM in bits 15..4
    /// (`word & !0x000F`).
    Linear12Be,
    /// 2 bytes per sample (little-endian 16-bit word): 12-bit signed PCM in bits 15..4
    /// (`word & !0x000F`).
    Linear12Le,
}

/// External ROM bank mapping mode for [`Variant::C140`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BankMode {
    /// Flat 64 KiB banks: `((bank as u32) << 16) | (offset as u32)`.
    #[default]
    Linear,
    /// Namco System 2 PCB bank wiring: `(((bank & 0x08) << 1) | (bank & 0x07)) << 16 | offset`.
    System2,
    /// Namco System 21 PCB bank wiring: `(((bank & 0x08) << 1) | (bank & 0x07)) << 16 | offset`,
    /// preserving upper bank bits `0x30` as well (`((bank & 0x38) << 1 | (bank & 0x07))`).
    System21,
}

impl BankMode {
    /// Maps a C140 channel `bank` byte and 16-bit `offset` to a flat sample index.
    #[must_use]
    pub const fn sample_index(self, bank: u8, offset: u16) -> u32 {
        let bank_num = match self {
            Self::Linear => bank as u32,
            Self::System2 => (((bank & 0x08) as u32) << 1) | ((bank & 0x07) as u32),
            Self::System21 => (((bank & 0x38) as u32) << 1) | ((bank & 0x07) as u32),
        };
        (bank_num << 16) | (offset as u32)
    }
}

/// External sample ROM read interface for [`NamcoC140`].
///
/// Implemented automatically for `[u8]`, `[u8; N]`, `Vec<u8>`, and shared references.
pub trait SampleMemory {
    /// Reads one byte from sample ROM at `addr`.
    fn read_byte(&self, addr: u32) -> u8;
}

impl SampleMemory for [u8] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        if self.is_empty() {
            return 0;
        }
        let idx = addr as usize;
        self[if idx < self.len() { idx } else { idx % self.len() }]
    }
}

impl<const N: usize> SampleMemory for [u8; N] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl SampleMemory for Vec<u8> {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl<T: SampleMemory + ?Sized> SampleMemory for &T {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        (**self).read_byte(addr)
    }
}

/// Decodes a Namco C140 8-bit compressed PCM byte to a signed 16-bit sample (`-31744..=31744`).
///
/// Format: bit 7 is sign (`0` = positive, `1` = negative), bits 6..3 are a 4-bit mantissa
/// (`0..=15`), and bits 2..0 are a 3-bit exponent/shift (`0..=7`), expanding to signed 12-bit
/// PCM shifted left by 4 into 16-bit signed space.
#[inline]
#[must_use]
pub const fn decode_c140_compressed(byte: u8) -> i16 {
    let sign = (byte & 0x80) != 0;
    let mant = ((byte >> 3) & 0x0F) as i32;
    let exp = (byte & 0x07) as u32;
    let mag12 = if exp == 0 { mant } else { (mant + 16) << (exp - 1) };
    let val16 = mag12 << 4;
    if sign { -val16 as i16 } else { val16 as i16 }
}

/// Builds the 256-entry Namco C219 / C352 piecewise-linear mu-law lookup table at compile time.
const fn build_c219_mulaw_table() -> [i16; 256] {
    let mut table = [0i16; 256];
    let mut j: i32 = 0;
    let mut i = 0usize;
    while i < 128 {
        let pos = (j << 5) as u16;
        table[i] = pos as i16;
        table[i + 128] = ((!pos) & 0xFFE0) as i16;
        if i < 16 {
            j += 1;
        } else if i < 24 {
            j += 2;
        } else if i < 48 {
            j += 4;
        } else if i < 100 {
            j += 8;
        } else {
            j += 16;
        }
        i += 1;
    }
    table
}

/// Precomputed 256-entry Namco C219 piecewise-linear mu-law table.
const C219_MULAW_TABLE: [i16; 256] = build_c219_mulaw_table();

/// Decodes a Namco C219 8-bit mu-law byte to a signed 16-bit linear PCM sample.
#[inline]
#[must_use]
pub const fn decode_c219_mulaw(byte: u8) -> i16 {
    C219_MULAW_TABLE[byte as usize]
}

/// Internal runtime playback state for one C140/C219 voice channel.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Channel {
    /// Current sample offset (16-bit on C140; 17-bit byte offset on C219).
    pub pos: u32,
    /// Latched end offset (16-bit on C140; 17-bit byte offset on C219).
    pub end_pos: u32,
    /// Latched loop offset (16-bit on C140; 17-bit byte offset on C219).
    pub loop_pos: u32,
    /// 16-bit fractional phase accumulator (`0..=65535`).
    pub frac: u16,
    /// Latched frequency step (`0..=65535`).
    pub freq: u16,
    /// Right channel volume (`0..=255`).
    pub rvol: u8,
    /// Left channel volume (`0..=255`).
    pub lvol: u8,
    /// Latched bank byte (C140 per-channel bank; C219 uses shared group banks).
    pub bank: u8,
    /// Mode flags byte.
    pub mode: u8,
    /// Whether this channel is currently keyed on / active.
    pub active: bool,
    /// Previous fetched sample for linear interpolation.
    pub prev_sample: i16,
    /// Current fetched sample.
    pub cur_sample: i16,
}

impl Channel {
    fn state(&mut self, io: &mut StateIo) {
        self.pos.state(io);
        self.end_pos.state(io);
        self.loop_pos.state(io);
        self.frac.state(io);
        self.freq.state(io);
        self.rvol.state(io);
        self.lvol.state(io);
        self.bank.state(io);
        self.mode.state(io);
        self.active.state(io);
        self.prev_sample.state(io);
        self.cur_sample.state(io);
    }
}

/// Namco C140 (24-channel) / C219 (16-channel) stereo PCM sound synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamcoC140 {
    variant: Variant,
    linear_format: LinearFormat,
    bank_mode: BankMode,
    c219_byte_swap: bool,
    regs: [u8; REG_SIZE],
    channels: [Channel; MAX_CHANNELS],
    noise_lfsr: u16,
    last_sample: (i16, i16),
}

impl Default for NamcoC140 {
    fn default() -> Self {
        Self::new(Variant::C140)
    }
}

impl NamcoC140 {
    /// Creates a freshly reset C140 or C219 synthesizer.
    #[must_use]
    pub fn new(variant: Variant) -> Self {
        Self {
            variant,
            linear_format: LinearFormat::Linear8,
            bank_mode: BankMode::Linear,
            c219_byte_swap: false,
            regs: [0; REG_SIZE],
            channels: core::array::from_fn(|_| Channel::default()),
            noise_lfsr: 0x1234,
            last_sample: (0, 0),
        }
    }

    /// Resets all registers, channels, LFSR state, and output while preserving chip configuration.
    pub fn reset(&mut self) {
        self.regs = [0; REG_SIZE];
        self.channels = core::array::from_fn(|_| Channel::default());
        self.noise_lfsr = 0x1234;
        self.last_sample = (0, 0);
    }

    /// Returns the configured chip [`Variant`].
    #[must_use]
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    /// Returns the active channel count (`24` for C140, `16` for C219).
    #[must_use]
    pub const fn channel_count(&self) -> usize {
        self.variant.channel_count()
    }

    /// Sets the ROM sample format used for C140 linear PCM channels.
    pub fn set_linear_format(&mut self, format: LinearFormat) {
        self.linear_format = format;
    }

    /// Returns the configured C140 linear ROM format.
    #[must_use]
    pub const fn linear_format(&self) -> LinearFormat {
        self.linear_format
    }

    /// Sets the external ROM banking mode for C140 channels.
    pub fn set_bank_mode(&mut self, mode: BankMode) {
        self.bank_mode = mode;
    }

    /// Returns the configured C140 ROM banking mode.
    #[must_use]
    pub const fn bank_mode(&self) -> BankMode {
        self.bank_mode
    }

    /// Enables or disables 16-bit odd/even byte-swapping on C219 sample ROM reads (for NA-1
    /// big-endian 16-bit sound RAM wiring).
    pub fn set_c219_byte_swap(&mut self, swap: bool) {
        self.c219_byte_swap = swap;
    }

    /// Returns whether C219 byte-swapping is enabled.
    #[must_use]
    pub const fn c219_byte_swap(&self) -> bool {
        self.c219_byte_swap
    }

    /// Returns a shared reference to the 512-byte register file.
    #[must_use]
    pub const fn regs(&self) -> &[u8; REG_SIZE] {
        &self.regs
    }

    /// Returns a shared reference to channel `ch`, or `None` if out of range for this variant.
    #[must_use]
    pub fn channel(&self, ch: usize) -> Option<&Channel> {
        if ch < self.channel_count() { Some(&self.channels[ch]) } else { None }
    }

    /// Returns `true` if channel `ch` is currently active/playing.
    #[must_use]
    pub fn is_channel_active(&self, ch: usize) -> bool {
        ch < self.channel_count() && self.channels[ch].active
    }

    /// Returns a 24-bit bitmask of currently active channels.
    #[must_use]
    pub fn active_channel_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (ch, channel) in self.channels.iter().enumerate().take(self.channel_count()) {
            if channel.active {
                mask |= 1u32 << ch;
            }
        }
        mask
    }

    /// Returns the C219 2-bit bank index (`0..=3`) currently selected for channel `ch` (`0..16`).
    ///
    /// Bank register mapping on C219:
    /// - channels `0..=3`: `regs[0x1F7] & 0x03`
    /// - channels `4..=7`: `regs[0x1F1] & 0x03`
    /// - channels `8..=11`: `regs[0x1F3] & 0x03`
    /// - channels `12..=15`: `regs[0x1F5] & 0x03`
    #[must_use]
    pub const fn c219_bank_for_channel(&self, ch: usize) -> u8 {
        let reg_addr = match ch >> 2 {
            0 => 0x1F7,
            1 => 0x1F1,
            2 => 0x1F3,
            _ => 0x1F5,
        };
        self.regs[reg_addr] & 0x03
    }

    /// Returns the most recently generated stereo output sample `(left, right)`.
    #[must_use]
    pub const fn output(&self) -> (i16, i16) {
        self.last_sample
    }

    /// Reads one byte from the 512-byte register space (`addr & 0x1FF`).
    ///
    /// Reading a channel's mode register (`ch * 16 + 0x05`) reflects its live key-on/busy state
    /// in bit 7 (`0x80`).
    #[must_use]
    pub fn read_reg(&self, addr: u16) -> u8 {
        let a = usize::from(addr & 0x1FF);
        let ch = a >> 4;
        if ch < self.channel_count() && (a & 0x0F) == 0x05 {
            let status = if self.channels[ch].active { 0x80 } else { 0x00 };
            return (self.regs[a] & 0x7F) | status;
        }
        self.regs[a]
    }

    /// Writes one byte to the 512-byte register space (`addr & 0x1FF`).
    pub fn write_reg(&mut self, addr: u16, val: u8) {
        let a = usize::from(addr & 0x1FF);
        self.regs[a] = val;

        let ch = a >> 4;
        if ch >= self.channel_count() {
            return;
        }

        let reg = a & 0x0F;
        let base = ch << 4;
        match reg {
            0x00 => self.channels[ch].rvol = val,
            0x01 => self.channels[ch].lvol = val,
            0x02 | 0x03 => {
                self.channels[ch].freq =
                    u16::from_be_bytes([self.regs[base + 2], self.regs[base + 3]]);
            }
            0x04 => self.channels[ch].bank = val,
            0x05 => {
                self.channels[ch].mode = val;
                if (val & 0x80) != 0 {
                    let start = u16::from_be_bytes([self.regs[base + 6], self.regs[base + 7]]);
                    let end = u16::from_be_bytes([self.regs[base + 8], self.regs[base + 9]]);
                    let lp = u16::from_be_bytes([self.regs[base + 10], self.regs[base + 11]]);
                    let c = &mut self.channels[ch];
                    match self.variant {
                        Variant::C140 => {
                            c.pos = u32::from(start);
                            c.end_pos = u32::from(end);
                            c.loop_pos = u32::from(lp);
                        }
                        Variant::C219 => {
                            // C219 addresses 16-bit word offsets within 128 KiB banks (<< 1).
                            c.pos = u32::from(start) << 1;
                            c.end_pos = u32::from(end) << 1;
                            c.loop_pos = u32::from(lp) << 1;
                        }
                    }
                    c.frac = 0xFFFF;
                    c.prev_sample = 0;
                    c.cur_sample = 0;
                    c.active = true;
                } else {
                    self.channels[ch].active = false;
                }
            }
            0x08 | 0x09 => {
                let end = u16::from_be_bytes([self.regs[base + 8], self.regs[base + 9]]);
                self.channels[ch].end_pos = match self.variant {
                    Variant::C140 => u32::from(end),
                    Variant::C219 => u32::from(end) << 1,
                };
            }
            0x0A | 0x0B => {
                let lp = u16::from_be_bytes([self.regs[base + 10], self.regs[base + 11]]);
                self.channels[ch].loop_pos = match self.variant {
                    Variant::C140 => u32::from(lp),
                    Variant::C219 => u32::from(lp) << 1,
                };
            }
            _ => {}
        }
    }

    /// Advances the internal 16-bit Galois LFSR by one step and returns the new state.
    #[inline]
    fn step_noise_lfsr(&mut self) -> u16 {
        let lfsr = if self.noise_lfsr == 0 { 0x1234 } else { self.noise_lfsr };
        let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
        self.noise_lfsr = (lfsr >> 1) | (bit << 15);
        self.noise_lfsr
    }

    /// Fetches one decoded 16-bit signed sample for channel `ch` from `mem`.
    #[inline]
    fn fetch_channel_sample<M: SampleMemory + ?Sized>(&mut self, ch: usize, mem: &M) -> i16 {
        match self.variant {
            Variant::C140 => {
                let c = &self.channels[ch];
                let idx = self.bank_mode.sample_index(c.bank, (c.pos & 0xFFFF) as u16);
                if (c.mode & mode_c140::COMPRESSED) != 0 {
                    decode_c140_compressed(mem.read_byte(idx))
                } else {
                    match self.linear_format {
                        LinearFormat::Linear8 => i16::from(mem.read_byte(idx) as i8) << 8,
                        LinearFormat::Linear12Be => {
                            let byte_addr = idx << 1;
                            let hi = mem.read_byte(byte_addr);
                            let lo = mem.read_byte(byte_addr.wrapping_add(1));
                            i16::from_be_bytes([hi, lo]) & !0x000F
                        }
                        LinearFormat::Linear12Le => {
                            let byte_addr = idx << 1;
                            let lo = mem.read_byte(byte_addr);
                            let hi = mem.read_byte(byte_addr.wrapping_add(1));
                            i16::from_le_bytes([lo, hi]) & !0x000F
                        }
                    }
                }
            }
            Variant::C219 => {
                let mode = self.channels[ch].mode;
                if (mode & mode_c219::NOISE) != 0 {
                    return self.step_noise_lfsr() as i16;
                }
                let bank = u32::from(self.c219_bank_for_channel(ch));
                let offset = self.channels[ch].pos & 0x1_FFFF;
                let addr = (bank << 17) | if self.c219_byte_swap { offset ^ 1 } else { offset };
                let raw = mem.read_byte(addr);
                if (mode & mode_c219::MULAW) != 0 {
                    decode_c219_mulaw(raw)
                } else {
                    i16::from(raw as i8) << 8
                }
            }
        }
    }

    /// Advances all channels by one native sample period using `rom` and returns `(left, right)`.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        self.step_sample_mem(rom)
    }

    /// Advances all channels by one native sample period using any [`SampleMemory`] implementation
    /// and returns `(left, right)`.
    pub fn step_sample_mem<M: SampleMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        let mut left_mix: i32 = 0;
        let mut right_mix: i32 = 0;
        let count = self.channel_count();
        let addr_mask: u32 = match self.variant {
            Variant::C140 => 0xFFFF,
            Variant::C219 => 0x1_FFFF,
        };

        for ch in 0..count {
            if !self.channels[ch].active {
                continue;
            }

            let freq = self.channels[ch].freq;
            let next_frac = u32::from(self.channels[ch].frac) + u32::from(freq);
            let is_noise =
                self.variant == Variant::C219 && (self.channels[ch].mode & mode_c219::NOISE) != 0;

            if next_frac >= 0x1_0000 {
                self.channels[ch].frac = (next_frac & 0xFFFF) as u16;
                self.channels[ch].prev_sample = self.channels[ch].cur_sample;
                let sample = self.fetch_channel_sample(ch, mem);
                self.channels[ch].cur_sample = sample;

                if !is_noise {
                    let c = &mut self.channels[ch];
                    let pos = c.pos & addr_mask;
                    let end_pos = c.end_pos & addr_mask;
                    if pos == end_pos {
                        let looping = (c.mode & 0x10) != 0;
                        if looping {
                            c.pos = c.loop_pos & addr_mask;
                        } else {
                            c.active = false;
                        }
                    } else {
                        c.pos = pos.wrapping_add(1) & addr_mask;
                    }
                }
            } else {
                self.channels[ch].frac = next_frac as u16;
            }

            let c = &self.channels[ch];
            let sample = if is_noise || c.freq == 0 {
                i32::from(c.cur_sample)
            } else {
                let prev = i64::from(c.prev_sample);
                let cur = i64::from(c.cur_sample);
                let frac = i64::from(c.frac);
                (prev + (((cur - prev) * frac) >> 16)) as i32
            };

            let l_contrib = (sample * i32::from(c.lvol)) / 256;
            let r_contrib = (sample * i32::from(c.rvol)) / 256;
            left_mix += l_contrib;
            if self.variant == Variant::C219 && (c.mode & mode_c219::INVERT) != 0 {
                right_mix -= r_contrib;
            } else {
                right_mix += r_contrib;
            }
        }

        let left = (left_mix / 8).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let right = (right_mix / 8).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        self.last_sample = (left, right);
        (left, right)
    }

    /// Advances all channels by one native sample period using a ROM fetch callback and returns
    /// `(left, right)`.
    pub fn step_sample_with<F: Fn(u32) -> u8>(&mut self, read_rom: F) -> (i16, i16) {
        struct FnMem<F>(F);
        impl<F: Fn(u32) -> u8> SampleMemory for FnMem<F> {
            #[inline(always)]
            fn read_byte(&self, addr: u32) -> u8 {
                (self.0)(addr)
            }
        }
        self.step_sample_mem(&FnMem(read_rom))
    }
}

impl Stateful for NamcoC140 {
    /// Section `C140`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"C140", 1, |io, _| {
            let mut variant_tag: u8 = match self.variant {
                Variant::C140 => 0,
                Variant::C219 => 1,
            };
            variant_tag.state(io);
            if io.loading() {
                self.variant = match variant_tag {
                    0 => Variant::C140,
                    1 => Variant::C219,
                    _ => {
                        io.fail("invalid NamcoC140 variant tag");
                        return;
                    }
                };
            }

            let mut fmt_tag: u8 = match self.linear_format {
                LinearFormat::Linear8 => 0,
                LinearFormat::Linear12Be => 1,
                LinearFormat::Linear12Le => 2,
            };
            fmt_tag.state(io);
            if io.loading() {
                self.linear_format = match fmt_tag {
                    0 => LinearFormat::Linear8,
                    1 => LinearFormat::Linear12Be,
                    2 => LinearFormat::Linear12Le,
                    _ => {
                        io.fail("invalid NamcoC140 linear format tag");
                        return;
                    }
                };
            }

            let mut bank_tag: u8 = match self.bank_mode {
                BankMode::Linear => 0,
                BankMode::System2 => 1,
                BankMode::System21 => 2,
            };
            bank_tag.state(io);
            if io.loading() {
                self.bank_mode = match bank_tag {
                    0 => BankMode::Linear,
                    1 => BankMode::System2,
                    2 => BankMode::System21,
                    _ => {
                        io.fail("invalid NamcoC140 bank mode tag");
                        return;
                    }
                };
            }

            self.c219_byte_swap.state(io);
            io.bytes(&mut self.regs);
            for ch in &mut self.channels {
                ch.state(io);
            }
            self.noise_lfsr.state(io);
            self.last_sample.0.state(io);
            self.last_sample.1.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn setup_channel(
        chip: &mut NamcoC140,
        ch: u16,
        lvol: u8,
        rvol: u8,
        freq: u16,
        bank: u8,
        start: u16,
        end: u16,
        loop_addr: u16,
        mode: u8,
    ) {
        let base = ch * 16;
        chip.write_reg(base, rvol);
        chip.write_reg(base + 1, lvol);
        chip.write_reg(base + 2, (freq >> 8) as u8);
        chip.write_reg(base + 3, (freq & 0xFF) as u8);
        chip.write_reg(base + 4, bank);
        chip.write_reg(base + 6, (start >> 8) as u8);
        chip.write_reg(base + 7, (start & 0xFF) as u8);
        chip.write_reg(base + 8, (end >> 8) as u8);
        chip.write_reg(base + 9, (end & 0xFF) as u8);
        chip.write_reg(base + 10, (loop_addr >> 8) as u8);
        chip.write_reg(base + 11, (loop_addr & 0xFF) as u8);
        chip.write_reg(base + 5, mode);
    }

    #[test]
    fn c140_linear_stereo_and_one_shot_stop() {
        let mut rom = vec![0u8; 0x100];
        rom[0x10] = 64u8;
        rom[0x11] = 64u8;

        let mut chip = NamcoC140::new(Variant::C140);
        // Channel 0: L=255, R=128, freq=0xFFFF (~1 sample/step), start=0x10, end=0x11, one-shot.
        setup_channel(&mut chip, 0, 255, 128, 0xFFFF, 0, 0x0010, 0x0011, 0x0010, mode_c140::KEYON);
        assert!(chip.is_channel_active(0));
        assert_ne!(chip.read_reg(0x05) & mode_c140::KEYON, 0);

        let (l0, r0) = chip.step_sample(&rom);
        // First sample fetches ROM[0x10] = +64 (16384), interpolated with prev=0 at frac=0xFFFE.
        assert!(l0 > 0);
        assert!(r0 > 0);
        assert!(l0 > r0);

        // Second step reaches end (0x11) and clears active after fetching.
        let (l1, r1) = chip.step_sample(&rom);
        assert!(l1 > 0 && r1 > 0);
        assert!(!chip.is_channel_active(0));
        assert_eq!(chip.read_reg(0x05) & mode_c140::KEYON, 0);
        assert_eq!(chip.step_sample(&rom), (0, 0));
    }

    #[test]
    fn c140_linear12_and_compressed_decoding() {
        // Test C140 8-bit compressed decoder monotonicity and sign symmetry.
        assert_eq!(decode_c140_compressed(0x00), 0);
        assert_eq!(decode_c140_compressed(0x80), 0);
        assert_eq!(decode_c140_compressed(0x7F), 31_744);
        assert_eq!(decode_c140_compressed(0xFF), -31_744);
        assert_eq!(decode_c140_compressed(0x08), 16);
        assert_eq!(decode_c140_compressed(0x88), -16);

        let mut rom = vec![0u8; 0x100];
        rom[0x00] = 0x7F; // +31744
        rom[0x01] = 0xFF; // -31744

        let mut chip = NamcoC140::new(Variant::C140);
        setup_channel(
            &mut chip,
            2,
            255,
            255,
            0xFFFF,
            0,
            0x0000,
            0x0001,
            0x0000,
            mode_c140::KEYON | mode_c140::LOOP | mode_c140::COMPRESSED,
        );
        let (l_pos, r_pos) = chip.step_sample(&rom);
        assert_eq!(l_pos, r_pos);
        assert!(l_pos > 3000);

        let (l_neg, r_neg) = chip.step_sample(&rom);
        assert_eq!(l_neg, r_neg);
        assert!(l_neg < -3000);

        // Verify 12-bit big-endian linear format as well.
        let mut rom12 = vec![0u8; 0x20];
        rom12[0..2].copy_from_slice(&(0x4000i16).to_be_bytes());
        rom12[2..4].copy_from_slice(&(0x4000i16).to_be_bytes());
        let mut chip12 = NamcoC140::new(Variant::C140);
        chip12.set_linear_format(LinearFormat::Linear12Be);
        setup_channel(
            &mut chip12,
            0,
            255,
            255,
            0xFFFF,
            0,
            0x0000,
            0x0001,
            0x0000,
            mode_c140::KEYON | mode_c140::LOOP,
        );
        let (l, r) = chip12.step_sample(&rom12);
        assert_eq!(l, r);
        assert!(l > 1500);
    }

    #[test]
    fn c140_looping_and_24_channels() {
        let mut rom = vec![0u8; 0x2_0000];
        // Bank 1 (0x10000..): alternating +80 / -80.
        rom[0x1_0000] = 80u8;
        rom[0x1_0001] = (-80i8) as u8;

        let mut chip = NamcoC140::new(Variant::C140);
        // Channel 23 (the 24th channel) in bank 1, looping.
        setup_channel(
            &mut chip,
            23,
            200,
            200,
            0xFFFF,
            1,
            0x0000,
            0x0001,
            0x0000,
            mode_c140::KEYON | mode_c140::LOOP,
        );
        assert_eq!(chip.active_channel_mask(), 1u32 << 23);

        let mut saw_pos = false;
        let mut saw_neg = false;
        for _ in 0..16 {
            let (l, r) = chip.step_sample(&rom);
            assert_eq!(l, r);
            if l > 0 {
                saw_pos = true;
            }
            if l < 0 {
                saw_neg = true;
            }
            assert!(chip.is_channel_active(23));
        }
        assert!(saw_pos && saw_neg);
    }

    #[test]
    fn c219_16_channels_banks_mulaw_noise_and_phase_invert() {
        // 4 banks of 128 KiB = 512 KiB ROM.
        let mut rom = vec![0u8; 4 * 0x2_0000];
        // Bank 2 starts at 0x40000. C219 word start=0x0010 -> byte offset 0x0020.
        rom[0x4_0020] = 0x70; // C219 mulaw positive (~+17408..+31232)
        rom[0x4_0021] = 0x70;
        rom[0x4_0022] = 0x70;

        let mut chip = NamcoC140::new(Variant::C219);
        assert_eq!(chip.channel_count(), 16);

        // Channels 4..7 use bank register 0x1F1. Select bank 2.
        chip.write_reg(0x1F1, 0x02);
        assert_eq!(chip.c219_bank_for_channel(5), 2);

        // Channel 5: mulaw + invert right channel phase + loop.
        setup_channel(
            &mut chip,
            5,
            255,
            255,
            0xFFFF,
            0,
            0x0010,
            0x0011,
            0x0010,
            mode_c219::KEYON | mode_c219::LOOP | mode_c219::MULAW | mode_c219::INVERT,
        );
        // Channel 16+ must be ignored on C219.
        setup_channel(&mut chip, 16, 255, 255, 0xFFFF, 0, 0x0000, 0x0001, 0x0000, mode_c219::KEYON);
        assert!(!chip.is_channel_active(16));
        assert_eq!(chip.active_channel_mask(), 1u32 << 5);

        let (l, r) = chip.step_sample(&rom);
        assert!(l > 1000, "expected positive left sample, got {l}");
        assert_eq!(r, -l, "C219 INVERT must negate right channel");

        // Now test C219 pseudo-random noise mode on channel 12.
        chip.reset();
        setup_channel(
            &mut chip,
            12,
            255,
            255,
            0xFFFF,
            0,
            0,
            0,
            0,
            mode_c219::KEYON | mode_c219::NOISE,
        );
        let outputs: Vec<i16> = (0..32).map(|_| chip.step_sample(&rom).0).collect();
        assert!(outputs.iter().any(|&s| s > 0));
        assert!(outputs.iter().any(|&s| s < 0));
        assert!(outputs.windows(2).any(|w| w[0] != w[1]));
    }

    #[test]
    fn savestate_roundtrip_preserves_exact_stream() {
        let mut rom = vec![0u8; 0x1000];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(37)) & 0xFF) as u8;
        }

        let mut chip = NamcoC140::new(Variant::C219);
        chip.write_reg(0x1F7, 0);
        setup_channel(
            &mut chip,
            0,
            200,
            150,
            0x4321,
            0,
            0x0004,
            0x0080,
            0x0004,
            mode_c219::KEYON | mode_c219::LOOP | mode_c219::MULAW,
        );
        setup_channel(
            &mut chip,
            1,
            100,
            180,
            0x9876,
            0,
            0,
            0,
            0,
            mode_c219::KEYON | mode_c219::NOISE,
        );

        for _ in 0..11 {
            chip.step_sample(&rom);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = NamcoC140::new(Variant::C140);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        for i in 0..32 {
            assert_eq!(chip.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
        }
    }
}
