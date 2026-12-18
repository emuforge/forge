//! Namco C352 32-channel PCM audio synthesizer.
//!
//! Target arcade boards: Namco NB-1 (`Point Blank`, `NebulasRay`, `Outfoxies`, `Mach Breakers`),
//! NB-2, System 11, System 12, and System 22.
//!
//! Features:
//! - 32 independent voices mapped across a 16-bit register file (`0x000..=0x207` byte offsets:
//!   8 x 16-bit words per voice in `0x000..=0x1FF`, plus global control/key-on/random registers
//!   in `0x200..=0x207`);
//! - Per-voice 4-channel output volumes (`vol_f` Front L/R, `vol_r` Rear L/R) with independent
//!   phase inversion flags, downmixed cleanly to stereo `(i16, i16)` or quad `[i16; 4]`;
//! - 8-bit signed linear PCM, 8-bit Namco piecewise-linear mu-law PCM, and 16-bit Galois LFSR
//!   pseudo-random noise;
//! - Forward, reverse, looping, bidirectional (ping-pong) looping, and auto-link playback modes
//!   with 16-bit fractional phase counter and optional linear interpolation (bypassed when
//!   `flag::FILTER` is set);
//! - Deferred key-on and key-off execution triggered on writes to global register `0x202`;
//! - Configurable master clock and divider (`clock / 288` or `clock / 292`);
//! - Zero per-sample heap allocations, `#![forbid(unsafe_code)]`, and `forge-state`
//!   serialization (`C352` v1).
//!
//! Sources (facts only): Public Namco C352 hardware register specification and VGM C352
//! documentation.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Number of hardware PCM voices on the Namco C352.
pub const NUM_VOICES: usize = 32;

/// Default master clock frequency in Hz (`24.576 MHz`).
pub const DEFAULT_CLOCK_HZ: u32 = 24_576_000;

/// Standard internal clock divider (`clock / 288`).
pub const DIVIDER_288: u32 = 288;

/// Alternate internal clock divider (`clock / 292`).
pub const DIVIDER_292: u32 = 292;

/// Global control register byte offset (`0x400`, word index `0x200`).
pub const REG_CONTROL: u16 = 0x400;

/// Global key-on / key-off apply trigger register byte offset (`0x404`, word index `0x202`).
pub const REG_KEYON_APPLY: u16 = 0x404;

/// Global LFSR random / status readback register byte offset (`0x408`, word index `0x204`).
pub const REG_RANDOM: u16 = 0x408;

/// Global auxiliary control register byte offset (`0x40C`, word index `0x206`).
pub const REG_AUX: u16 = 0x40C;

/// Voice flag bit definitions (voice word 3, byte offset `voice * 16 + 0x06`).
pub mod flag {
    /// Bit 0 (`0x0001`): Play sample in reverse (decrementing position).
    pub const REVERSE: u16 = 0x0001;
    /// Bit 1 (`0x0002`): Enable sample looping between `wave_loop` and `wave_end`.
    pub const LOOP: u16 = 0x0002;
    /// Bit 2 (`0x0004`): Disable linear interpolation filter (nearest-neighbor output).
    pub const FILTER: u16 = 0x0004;
    /// Bit 3 (`0x0008`): Decode 8-bit ROM samples via Namco mu-law table instead of linear PCM.
    pub const MULAW: u16 = 0x0008;
    /// Bit 4 (`0x0010`): Output internal 16-bit LFSR noise instead of ROM samples.
    pub const NOISE: u16 = 0x0010;
    /// Bit 5 (`0x0020`): Link mode: seamlessly chain to `wave_bank:wave_start` at end.
    pub const LINK: u16 = 0x0020;
    /// Bit 6 (`0x0040`): Bidirectional (ping-pong) loop direction toggle.
    pub const BIDIR: u16 = 0x0040;
    /// Bit 7 (`0x0080`): Invert Front Right output phase.
    pub const PHASEFR: u16 = 0x0080;
    /// Bit 8 (`0x0100`): Invert Front Left output phase.
    pub const PHASEFL: u16 = 0x0100;
    /// Bit 9 (`0x0200`): Invert Rear Left output phase.
    pub const PHASERL: u16 = 0x0200;
    /// Bit 10 (`0x0400`): Invert Rear Right output phase.
    pub const PHASERR: u16 = 0x0400;
    /// Bit 11 (`0x0800`): Loop history status flag (set after first loop wrap).
    pub const LOOPHIST: u16 = 0x0800;
    /// Bit 12 (`0x1000`): Loop trigger status flag (set on loop boundary crossing).
    pub const LOOPTRG: u16 = 0x1000;
    /// Bit 13 (`0x2000`): Pending key-off request (applied on write to `0x202`).
    pub const KEYOFF: u16 = 0x2000;
    /// Bit 14 (`0x4000`): Pending key-on request (applied on write to `0x202`).
    pub const KEYON: u16 = 0x4000;
    /// Bit 15 (`0x8000`): Voice active/busy status flag.
    pub const BUSY: u16 = 0x8000;
}

/// External wave ROM interface for [`NamcoC352`].
///
/// Implemented automatically for `[u8]`, `[u8; N]`, `Vec<u8>`, and shared references.
pub trait WaveMemory {
    /// Reads one byte from wave ROM at 32-bit address `addr`.
    fn read_byte(&self, addr: u32) -> u8;
}

impl WaveMemory for [u8] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        if self.is_empty() {
            return 0;
        }
        let idx = addr as usize;
        self[if idx < self.len() { idx } else { idx % self.len() }]
    }
}

impl<const N: usize> WaveMemory for [u8; N] {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl WaveMemory for Vec<u8> {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        self.as_slice().read_byte(addr)
    }
}

impl<T: WaveMemory + ?Sized> WaveMemory for &T {
    #[inline(always)]
    fn read_byte(&self, addr: u32) -> u8 {
        (**self).read_byte(addr)
    }
}

/// Builds the 256-entry Namco C352 piecewise-linear mu-law decoding table at compile time.
const fn build_mulaw_table() -> [i16; 256] {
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

/// Precomputed 256-entry Namco C352 mu-law table.
const MULAW_TABLE: [i16; 256] = build_mulaw_table();

/// Decodes an 8-bit Namco C352 mu-law byte into a signed 16-bit linear PCM sample.
#[inline]
#[must_use]
pub const fn decode_mulaw(byte: u8) -> i16 {
    MULAW_TABLE[byte as usize]
}

/// State of a single C352 PCM voice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Voice {
    /// Front channel volume register (high byte = Front Left, low byte = Front Right).
    pub vol_f: u16,
    /// Rear channel volume register (high byte = Rear Left, low byte = Rear Right).
    pub vol_r: u16,
    /// 16-bit playback frequency step (`0x0000..=0xFFFF`).
    pub freq: u16,
    /// 16-bit voice control and status flags ([`flag`]).
    pub flags: u16,
    /// 16-bit upper sample ROM bank address (`bits 31..16`).
    pub wave_bank: u16,
    /// 16-bit sample start address within `wave_bank`.
    pub wave_start: u16,
    /// 16-bit sample end address within `wave_bank`.
    pub wave_end: u16,
    /// 16-bit sample loop point address within `wave_bank`.
    pub wave_loop: u16,
    /// Active 32-bit ROM byte address (`(bank << 16) | offset`).
    pub pos: u32,
    /// 16-bit fractional phase counter (`0x0000..=0xFFFF`).
    pub counter: u16,
    /// Current decoded 16-bit sample.
    pub sample: i16,
    /// Previous decoded 16-bit sample (used for linear interpolation).
    pub last_sample: i16,
    /// Current runtime playback direction (`true` = decrementing / reverse).
    pub dir_reverse: bool,
    /// Whether the voice has bounced backward during a bidirectional loop.
    pub bidir_bounced: bool,
}

impl Voice {
    /// Reads word `w` (`0..8`) of this voice's register block.
    #[must_use]
    pub const fn read_word(&self, w: usize) -> u16 {
        match w {
            0 => self.vol_f,
            1 => self.vol_r,
            2 => self.freq,
            3 => self.flags,
            4 => self.wave_bank,
            5 => self.wave_start,
            6 => self.wave_end,
            7 => self.wave_loop,
            _ => 0,
        }
    }

    /// Writes word `w` (`0..8`) of this voice's register block.
    pub fn write_word(&mut self, w: usize, val: u16) {
        match w {
            0 => self.vol_f = val,
            1 => self.vol_r = val,
            2 => self.freq = val,
            3 => self.flags = val,
            4 => self.wave_bank = val,
            5 => self.wave_start = val,
            6 => self.wave_end = val,
            7 => self.wave_loop = val,
            _ => {}
        }
    }

    /// Returns `true` if this voice is currently active (`flag::BUSY` is set).
    #[must_use]
    pub const fn is_busy(&self) -> bool {
        (self.flags & flag::BUSY) != 0
    }

    fn state(&mut self, io: &mut StateIo) {
        self.vol_f.state(io);
        self.vol_r.state(io);
        self.freq.state(io);
        self.flags.state(io);
        self.wave_bank.state(io);
        self.wave_start.state(io);
        self.wave_end.state(io);
        self.wave_loop.state(io);
        self.pos.state(io);
        self.counter.state(io);
        self.sample.state(io);
        self.last_sample.state(io);
        self.dir_reverse.state(io);
        self.bidir_bounced.state(io);
    }
}

/// Namco C352 32-channel PCM audio synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamcoC352 {
    clock_hz: u32,
    clock_divider: u32,
    control: u16,
    aux_reg: u16,
    noise_lfsr: u16,
    voices: [Voice; NUM_VOICES],
    last_sample: (i16, i16),
}

impl Default for NamcoC352 {
    fn default() -> Self {
        Self::new()
    }
}

impl NamcoC352 {
    /// Creates a new Namco C352 with default clock (`24.576 MHz`) and divider (`288`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock_divider(DEFAULT_CLOCK_HZ, DIVIDER_288)
    }

    /// Creates a new Namco C352 with a custom master clock and sample divider (`288` or `292`).
    ///
    /// # Panics
    /// Panics if `clock_hz == 0` or `clock_divider == 0`.
    #[must_use]
    pub fn with_clock_divider(clock_hz: u32, clock_divider: u32) -> Self {
        assert!(clock_hz > 0, "C352 clock_hz must be non-zero");
        assert!(clock_divider > 0, "C352 clock_divider must be non-zero");
        Self {
            clock_hz,
            clock_divider,
            control: 0,
            aux_reg: 0,
            noise_lfsr: 0x1234,
            voices: core::array::from_fn(|_| Voice::default()),
            last_sample: (0, 0),
        }
    }

    /// Resets all voices, control registers, LFSR state, and outputs while preserving clock config.
    pub fn reset(&mut self) {
        self.control = 0;
        self.aux_reg = 0;
        self.noise_lfsr = 0x1234;
        self.voices = core::array::from_fn(|_| Voice::default());
        self.last_sample = (0, 0);
    }

    /// Returns the configured master clock frequency in Hz.
    #[must_use]
    pub const fn clock_hz(&self) -> u32 {
        self.clock_hz
    }

    /// Returns the configured clock divider (`288`, `292`, or custom).
    #[must_use]
    pub const fn clock_divider(&self) -> u32 {
        self.clock_divider
    }

    /// Updates the internal clock divider (typically [`DIVIDER_288`] or [`DIVIDER_292`]).
    ///
    /// # Panics
    /// Panics if `divider == 0`.
    pub fn set_clock_divider(&mut self, divider: u32) {
        assert!(divider > 0, "C352 clock_divider must be non-zero");
        self.clock_divider = divider;
    }

    /// Returns the native output sample rate in Hz (`clock_hz / clock_divider`).
    #[must_use]
    pub fn sample_rate(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(self.clock_divider)
    }

    /// Returns a shared reference to voice `idx` (`0..32`).
    #[must_use]
    pub fn voice(&self, idx: usize) -> Option<&Voice> {
        self.voices.get(idx)
    }

    /// Returns a 32-bit bitmask of active (`flag::BUSY`) voices.
    #[must_use]
    pub fn active_voice_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (i, v) in self.voices.iter().enumerate() {
            if v.is_busy() {
                mask |= 1u32 << i;
            }
        }
        mask
    }

    /// Returns the most recently generated stereo output sample `(left, right)`.
    #[must_use]
    pub const fn output(&self) -> (i16, i16) {
        self.last_sample
    }

    /// Reads a 16-bit register by **byte offset** (`0x000..=0x7FF`, aligned to even word).
    ///
    /// Voice registers occupy `0x000..=0x1FF` (16 bytes / 8 words per voice, word indices
    /// `0x000..=0x0FF`), and global registers occupy `0x400..=0x40F` (word indices `0x200..=0x207`).
    #[must_use]
    pub fn read_u16(&self, byte_addr: u16) -> u16 {
        self.read_word((byte_addr & 0x7FE) >> 1)
    }

    /// Writes a 16-bit register by **byte offset** (`0x000..=0x7FF`, aligned to even word).
    ///
    /// Writing to `0x404` ([`REG_KEYON_APPLY`], word `0x202`) commits all pending `flag::KEYON`
    /// and `flag::KEYOFF` requests across all 32 voices.
    pub fn write_u16(&mut self, byte_addr: u16, val: u16) {
        self.write_word((byte_addr & 0x7FE) >> 1, val);
    }

    /// Reads a 16-bit register by **word index** (`0x000..=0x3FF`).
    #[must_use]
    pub fn read_word(&self, word_idx: u16) -> u16 {
        let idx = usize::from(word_idx);
        if idx < NUM_VOICES * 8 {
            return self.voices[idx >> 3].read_word(idx & 7);
        }
        match idx {
            0x200 => self.control,
            0x202..=0x205 => self.noise_lfsr,
            0x206 => self.aux_reg,
            _ => 0,
        }
    }

    /// Writes a 16-bit register by **word index** (`0x000..=0x3FF`).
    pub fn write_word(&mut self, word_idx: u16, val: u16) {
        let idx = usize::from(word_idx);
        if idx < NUM_VOICES * 8 {
            self.voices[idx >> 3].write_word(idx & 7, val);
            return;
        }
        match idx {
            0x200 => self.control = val,
            0x202 => self.apply_key_events(),
            0x206 => self.aux_reg = val,
            _ => {}
        }
    }

    /// Reads one byte from the big-endian register space (`0x000..=0x7FF`).
    #[must_use]
    pub fn read_u8(&self, byte_addr: u16) -> u8 {
        let word = self.read_u16(byte_addr);
        if (byte_addr & 1) == 0 { (word >> 8) as u8 } else { (word & 0xFF) as u8 }
    }

    /// Writes one byte to the big-endian register space (`0x000..=0x7FF`).
    ///
    /// Writing either byte of `0x404..=0x405` (word `0x202`) triggers deferred key-on/key-off
    /// application.
    pub fn write_u8(&mut self, byte_addr: u16, val: u8) {
        let word_idx = (byte_addr & 0x7FE) >> 1;
        if word_idx == 0x202 {
            self.apply_key_events();
            return;
        }
        let cur = self.read_word(word_idx);
        let updated = if (byte_addr & 1) == 0 {
            (cur & 0x00FF) | (u16::from(val) << 8)
        } else {
            (cur & 0xFF00) | u16::from(val)
        };
        self.write_word(word_idx, updated);
    }

    /// Commits pending `flag::KEYON` and `flag::KEYOFF` requests across all 32 voices.
    pub fn apply_key_events(&mut self) {
        for v in &mut self.voices {
            if (v.flags & flag::KEYON) != 0 {
                v.pos = (u32::from(v.wave_bank) << 16) | u32::from(v.wave_start);
                v.counter = 0xFFFF;
                v.sample = 0;
                v.last_sample = 0;
                v.dir_reverse = (v.flags & flag::REVERSE) != 0;
                v.bidir_bounced = false;
                v.flags |= flag::BUSY;
                v.flags &= !(flag::KEYON | flag::KEYOFF | flag::LOOPHIST | flag::LOOPTRG);
            } else if (v.flags & flag::KEYOFF) != 0 {
                v.flags &= !(flag::BUSY | flag::KEYOFF);
                v.counter = 0;
            }
        }
    }

    /// Advances the internal 16-bit Galois LFSR noise generator by one step.
    #[inline]
    fn step_noise_lfsr(&mut self) -> u16 {
        let lfsr = if self.noise_lfsr == 0 { 0x1234 } else { self.noise_lfsr };
        let bit = (lfsr ^ (lfsr >> 2) ^ (lfsr >> 3) ^ (lfsr >> 5)) & 1;
        self.noise_lfsr = (lfsr >> 1) | (bit << 15);
        self.noise_lfsr
    }

    /// Advances all 32 voices by one native sample period and returns quad outputs
    /// `[front_left, front_right, rear_left, rear_right]`.
    pub fn step_sample_quad<M: WaveMemory + ?Sized>(&mut self, mem: &M) -> [i16; 4] {
        let mut fl_mix: i32 = 0;
        let mut fr_mix: i32 = 0;
        let mut rl_mix: i32 = 0;
        let mut rr_mix: i32 = 0;

        for idx in 0..NUM_VOICES {
            if (self.voices[idx].flags & flag::BUSY) == 0 {
                continue;
            }

            let freq = self.voices[idx].freq;
            let next_counter = u32::from(self.voices[idx].counter) + u32::from(freq);

            if next_counter >= 0x1_0000 {
                let flags = self.voices[idx].flags;
                self.voices[idx].counter = (next_counter & 0xFFFF) as u16;
                self.voices[idx].last_sample = self.voices[idx].sample;

                if (flags & flag::NOISE) != 0 {
                    let noise = self.step_noise_lfsr();
                    self.voices[idx].sample = noise as i16;
                } else {
                    let pos = self.voices[idx].pos;
                    let raw = mem.read_byte(pos);
                    let decoded = if (flags & flag::MULAW) != 0 {
                        decode_mulaw(raw)
                    } else {
                        i16::from(raw as i8) << 8
                    };
                    self.voices[idx].sample = decoded;

                    let v = &mut self.voices[idx];
                    let cur_off = (pos & 0xFFFF) as u16;

                    if !v.dir_reverse {
                        if cur_off == v.wave_end {
                            if (v.flags & flag::LINK) != 0 && (v.flags & flag::LOOP) != 0 {
                                v.pos = (u32::from(v.wave_bank) << 16) | u32::from(v.wave_start);
                                v.flags |= flag::LOOPHIST | flag::LOOPTRG;
                            } else if (v.flags & flag::LOOP) != 0 {
                                v.flags |= flag::LOOPHIST | flag::LOOPTRG;
                                if (v.flags & flag::BIDIR) != 0 {
                                    v.dir_reverse = true;
                                    v.bidir_bounced = true;
                                    if v.wave_end != v.wave_loop {
                                        v.pos = pos.wrapping_sub(1);
                                    }
                                } else {
                                    v.pos = (u32::from(v.wave_bank) << 16) | u32::from(v.wave_loop);
                                }
                            } else {
                                v.flags &= !flag::BUSY;
                            }
                        } else {
                            v.pos = pos.wrapping_add(1);
                        }
                    } else {
                        let lower_bound = if v.bidir_bounced { v.wave_loop } else { v.wave_end };
                        if cur_off == lower_bound {
                            if (v.flags & flag::LOOP) != 0 {
                                v.flags |= flag::LOOPHIST | flag::LOOPTRG;
                                if (v.flags & flag::BIDIR) != 0 {
                                    v.dir_reverse = false;
                                    v.bidir_bounced = false;
                                    if v.wave_end != v.wave_loop {
                                        v.pos = pos.wrapping_add(1);
                                    }
                                } else {
                                    v.pos = (u32::from(v.wave_bank) << 16) | u32::from(v.wave_loop);
                                }
                            } else {
                                v.flags &= !flag::BUSY;
                            }
                        } else {
                            v.pos = pos.wrapping_sub(1);
                        }
                    }
                }
            } else {
                self.voices[idx].counter = next_counter as u16;
            }

            let v = &self.voices[idx];
            let out = if (v.flags & (flag::FILTER | flag::NOISE)) != 0 || v.freq == 0 {
                i32::from(v.sample)
            } else {
                let prev = i64::from(v.last_sample);
                let cur = i64::from(v.sample);
                let frac = i64::from(v.counter);
                (prev + (((cur - prev) * frac) >> 16)) as i32
            };

            let fl_vol = i32::from((v.vol_f >> 8) & 0xFF);
            let fr_vol = i32::from(v.vol_f & 0xFF);
            let rl_vol = i32::from((v.vol_r >> 8) & 0xFF);
            let rr_vol = i32::from(v.vol_r & 0xFF);

            let fl = (out * fl_vol) / 256;
            let fr = (out * fr_vol) / 256;
            let rl = (out * rl_vol) / 256;
            let rr = (out * rr_vol) / 256;

            fl_mix += if (v.flags & flag::PHASEFL) != 0 { -fl } else { fl };
            fr_mix += if (v.flags & flag::PHASEFR) != 0 { -fr } else { fr };
            rl_mix += if (v.flags & flag::PHASERL) != 0 { -rl } else { rl };
            rr_mix += if (v.flags & flag::PHASERR) != 0 { -rr } else { rr };
        }

        let clamp = |x: i32| (x / 8).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        [clamp(fl_mix), clamp(fr_mix), clamp(rl_mix), clamp(rr_mix)]
    }

    /// Advances all 32 voices by one native sample period using `rom` and returns stereo
    /// `(left, right)` mixed from front and rear outputs.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        self.step_sample_mem(rom)
    }

    /// Advances all 32 voices by one native sample period using any [`WaveMemory`] and returns
    /// stereo `(left, right)`.
    pub fn step_sample_mem<M: WaveMemory + ?Sized>(&mut self, mem: &M) -> (i16, i16) {
        let [fl, fr, rl, rr] = self.step_sample_quad(mem);
        let left =
            (i32::from(fl) + i32::from(rl)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let right =
            (i32::from(fr) + i32::from(rr)).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        self.last_sample = (left, right);
        (left, right)
    }
}

impl Stateful for NamcoC352 {
    /// Section `C352`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"C352", 1, |io, _| {
            self.clock_hz.state(io);
            self.clock_divider.state(io);
            self.control.state(io);
            self.aux_reg.state(io);
            self.noise_lfsr.state(io);
            for v in &mut self.voices {
                v.state(io);
            }
            self.last_sample.0.state(io);
            self.last_sample.1.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::too_many_arguments)]
    fn configure_voice(
        chip: &mut NamcoC352,
        v: u16,
        vol_f: u16,
        vol_r: u16,
        freq: u16,
        flags: u16,
        bank: u16,
        start: u16,
        end: u16,
        lp: u16,
    ) {
        let base = v * 16;
        chip.write_u16(base, vol_f);
        chip.write_u16(base + 2, vol_r);
        chip.write_u16(base + 4, freq);
        chip.write_u16(base + 6, flags);
        chip.write_u16(base + 8, bank);
        chip.write_u16(base + 10, start);
        chip.write_u16(base + 12, end);
        chip.write_u16(base + 14, lp);
    }

    #[test]
    fn deferred_keyon_linear_pcm_and_one_shot_stop() {
        let mut rom = vec![0u8; 0x100];
        rom[0x10] = 64;
        rom[0x11] = 32;

        let mut chip = NamcoC352::new();
        configure_voice(
            &mut chip,
            0,
            0xFF80, // Front L=255, Front R=128
            0x0000,
            0xFFFF,
            flag::KEYON | flag::FILTER,
            0,
            0x0010,
            0x0011,
            0x0010,
        );

        // Before writing 0x202, voice must NOT be busy yet.
        assert_eq!(chip.active_voice_mask(), 0);
        assert_eq!(chip.step_sample(&rom), (0, 0));

        // Commit key-on via register 0x202.
        chip.write_u16(REG_KEYON_APPLY, 0);
        assert_eq!(chip.active_voice_mask(), 1);
        assert_eq!(chip.read_u16(0x006) & flag::KEYON, 0);
        assert_ne!(chip.read_u16(0x006) & flag::BUSY, 0);

        let (l0, r0) = chip.step_sample(&rom);
        assert!(l0 > 0 && r0 > 0 && l0 > r0);

        let (l1, r1) = chip.step_sample(&rom);
        assert!(l1 > 0 && r1 > 0 && l1 < l0);
        assert_eq!(chip.active_voice_mask(), 0);
        assert_eq!(chip.step_sample(&rom), (0, 0));
    }

    #[test]
    fn mulaw_table_and_playback() {
        assert_eq!(decode_mulaw(0x00), 0);
        assert_eq!(decode_mulaw(0x01), 32);
        assert_eq!(decode_mulaw(0x10), 512);
        assert_eq!(decode_mulaw(0x7F), 31_232);
        assert_eq!(decode_mulaw(0x80), -32);
        assert_eq!(decode_mulaw(0xFF), -31_264);

        let mut rom = vec![0u8; 0x40];
        rom[0] = 0x7F;
        rom[1] = 0xFF;

        let mut chip = NamcoC352::new();
        configure_voice(
            &mut chip,
            3,
            0xFFFF,
            0x0000,
            0xFFFF,
            flag::KEYON | flag::LOOP | flag::MULAW | flag::FILTER,
            0,
            0,
            1,
            0,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);

        let (l0, r0) = chip.step_sample(&rom);
        assert_eq!(l0, r0);
        assert!(l0 > 3000);

        let (l1, r1) = chip.step_sample(&rom);
        assert_eq!(l1, r1);
        assert!(l1 < -3000);
        assert_ne!(chip.read_u16(3 * 16 + 6) & flag::LOOPHIST, 0);
    }

    #[test]
    fn reverse_and_bidirectional_loop_playback() {
        let mut rom = vec![0u8; 0x20];
        rom[0x04] = 10;
        rom[0x05] = 20;
        rom[0x06] = 30;
        rom[0x07] = 40;

        // Reverse one-shot from 0x07 down to 0x04.
        let mut chip = NamcoC352::new();
        configure_voice(
            &mut chip,
            0,
            0xFF00,
            0x0000,
            0xFFFF,
            flag::KEYON | flag::REVERSE | flag::FILTER,
            0,
            0x0007,
            0x0004,
            0x0007,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);
        let rev: Vec<i16> = (0..4).map(|_| chip.step_sample(&rom).0).collect();
        assert!(rev[0] > rev[1] && rev[1] > rev[2] && rev[2] > rev[3]);
        assert_eq!(chip.active_voice_mask(), 0);

        // Bidirectional (ping-pong) loop between 0x04 and 0x07: 10, 20, 30, 40, 30, 20, 10, 20...
        chip.reset();
        configure_voice(
            &mut chip,
            1,
            0xFF00,
            0x0000,
            0xFFFF,
            flag::KEYON | flag::LOOP | flag::BIDIR | flag::FILTER,
            0,
            0x0004,
            0x0007,
            0x0004,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);
        let seq: Vec<i16> = (0..8).map(|_| chip.step_sample(&rom).0).collect();
        assert!(seq[0] < seq[1] && seq[1] < seq[2] && seq[2] < seq[3]);
        assert_eq!(seq[4], seq[2]);
        assert_eq!(seq[5], seq[1]);
        assert_eq!(seq[6], seq[0]);
        assert_eq!(seq[7], seq[1]);
    }

    #[test]
    fn noise_mode_stereo_phase_invert_and_clock_dividers() {
        let rom = vec![64u8; 0x10];
        let mut chip = NamcoC352::with_clock_divider(DEFAULT_CLOCK_HZ, DIVIDER_292);
        assert!((chip.sample_rate() - (24_576_000.0 / 292.0)).abs() < 0.01);
        chip.set_clock_divider(DIVIDER_288);
        assert!((chip.sample_rate() - (24_576_000.0 / 288.0)).abs() < 0.01);

        // Noise voice on voice 10.
        configure_voice(
            &mut chip,
            10,
            0xFFFF,
            0x0000,
            0xFFFF,
            flag::KEYON | flag::NOISE,
            0,
            0,
            0,
            0,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);
        let noise_out: Vec<i16> = (0..32).map(|_| chip.step_sample(&rom).0).collect();
        assert!(noise_out.iter().any(|&s| s > 0));
        assert!(noise_out.iter().any(|&s| s < 0));
        assert!(noise_out.windows(2).any(|w| w[0] != w[1]));

        // Key-off voice 10 via 0x202.
        chip.write_u16(10 * 16 + 6, flag::KEYOFF);
        chip.write_u16(REG_KEYON_APPLY, 0);
        assert_eq!(chip.active_voice_mask(), 0);

        // Phase invert FR + rear mix test on voice 31.
        configure_voice(
            &mut chip,
            31,
            0x8080,
            0x4040,
            0xFFFF,
            flag::KEYON | flag::FILTER | flag::PHASEFR | flag::PHASERR,
            0,
            0,
            1,
            0,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);
        let (l, r) = chip.step_sample(&rom);
        assert!(l > 0);
        assert_eq!(r, -l);
    }

    #[test]
    fn linear_interpolation_smooths_transitions() {
        let mut rom = vec![0u8; 0x10];
        rom[0] = 0;
        rom[1] = 100;
        rom[2] = 100;

        let mut chip = NamcoC352::new();
        configure_voice(
            &mut chip,
            0,
            0xFF00,
            0x0000,
            0x4000, // 0.25 sample/step
            flag::KEYON | flag::LOOP,
            0,
            0,
            2,
            0,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);
        let samples: Vec<i16> = (0..10).map(|_| chip.step_sample(&rom).0).collect();
        // Verify gradual ramp between 0 and 100 instead of a single abrupt step.
        assert!(samples.iter().any(|&s| s > 0 && s < samples[7]));
    }

    #[test]
    fn savestate_roundtrip_matches_stream() {
        let mut rom = vec![0u8; 0x400];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = ((i.wrapping_mul(53)) & 0xFF) as u8;
        }
        let mut chip = NamcoC352::new();
        configure_voice(
            &mut chip,
            0,
            0xC0A0,
            0x4060,
            0x6789,
            flag::KEYON | flag::LOOP | flag::MULAW,
            0,
            0x0004,
            0x0080,
            0x0004,
        );
        configure_voice(
            &mut chip,
            5,
            0x8080,
            0x0000,
            0x9ABC,
            flag::KEYON | flag::NOISE,
            0,
            0,
            0,
            0,
        );
        chip.write_u16(REG_KEYON_APPLY, 0);
        for _ in 0..9 {
            chip.step_sample(&rom);
        }

        let mut io = StateIo::save();
        chip.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = NamcoC352::with_clock_divider(12_000_000, DIVIDER_292);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, chip);

        for i in 0..32 {
            assert_eq!(chip.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
        }
    }

    #[test]
    fn link_mode_and_big_endian_byte_register_access() {
        let mut rom = vec![0u8; 0x20];
        rom[0x00] = 20;
        rom[0x01] = 20;
        rom[0x08] = 80;
        rom[0x09] = 80;

        let mut chip = NamcoC352::new();
        // Write voice 0 via big-endian byte accesses.
        chip.write_u8(0x00, 0xFF); // FL vol
        chip.write_u8(0x01, 0x00); // FR vol
        chip.write_u8(0x04, 0xFF); // freq hi
        chip.write_u8(0x05, 0xFF); // freq lo
        chip.write_u16(0x06, flag::KEYON | flag::LOOP | flag::LINK | flag::FILTER);
        chip.write_u16(0x0A, 0x0000); // start
        chip.write_u16(0x0C, 0x0001); // end
        // Trigger key-on via byte write to 0x202.
        chip.write_u8(REG_KEYON_APPLY, 0x00);
        assert_eq!(chip.read_u8(0x00), 0xFF);
        assert_eq!(chip.active_voice_mask(), 1);

        let s0 = chip.step_sample(&rom).0;
        // Queue next linked block start while current block finishes at end=0x0001.
        chip.write_u16(0x0A, 0x0008);
        let _s1 = chip.step_sample(&rom).0;
        // Now at 0x0008; update end for the chained block and verify sample is 4x s0.
        chip.write_u16(0x0C, 0x0009);
        let s2 = chip.step_sample(&rom).0;
        assert!(s2 > s0 * 3, "expected linked block sample {s2} > 3 * {s0}");
    }
}
