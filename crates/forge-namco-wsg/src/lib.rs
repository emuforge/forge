//! Clean-room Namco Wavetable Sound Generator (WSG) family crate.
//!
//! Supports both the classic 3-voice PROM-based WSG and the 8-voice PROM/RAM mono and stereo
//! evolutions used across 1980s Namco arcade hardware:
//! - [`Variant::Wsg3`]: 3-voice mono WSG with 256-byte external waveform PROM (8 waveforms of 32
//!   4-bit samples, 32 4-bit registers, `96,000 Hz` clock) used in *Pac-Man*, *Ms. Pac-Man*,
//!   *Galaga*, *Dig Dug*, and *Xevious*;
//! - [`Variant::Namco15xx`]: 8-voice mono WSG with 256-byte external waveform PROM (8 waveforms of
//!   32 4-bit samples, 64 registers, `24,000 Hz` clock) used in *Mappy*, *Super Pac-Man*, *Tower
//!   of Druaga*, and *Dig Dug II*;
//! - [`Variant::Cus30`]: 8-voice stereo WSG with 256-byte writable waveform RAM (16 packed
//!   32-sample 4-bit waveforms, 64 voice registers with independent 4-bit left/right volumes and
//!   per-voice noise mode, `24,000 Hz` clock) used in *Pac-Land*, *Sky Kid*, *Baraduke*, *Namco
//!   System 86*, and *Namco System 1*.
//!
//! Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//! serialization (`NWSG` v1).

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Native tick rate of the 3-voice Namco WSG (`18.432 MHz / 6 / 32 = 96,000 Hz`).
pub const NAMCO_WSG_CLOCK_HZ: u32 = 96_000;

/// Native per-voice tick rate of the 8-voice Namco 15XX / CUS30 WSG (`24,000 Hz`).
pub const NAMCO_WSG_8VOICE_CLOCK_HZ: u32 = 24_000;

/// Maximum number of voices supported across all variants.
pub const MAX_VOICES: usize = 8;

/// Hardware variant of the Namco WSG family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    /// 3-voice mono PROM WSG (*Pac-Man*, *Galaga*, *Dig Dug*, *Xevious*).
    #[default]
    Wsg3,
    /// 8-voice mono PROM WSG (*Mappy*, *Super Pac-Man*, *Tower of Druaga*, *Dig Dug II*).
    Namco15xx,
    /// 8-voice stereo RAM WSG with noise mode (*Pac-Land*, *Namco System 86*, *Namco System 1*).
    Cus30,
}

impl Variant {
    /// Returns the number of active voices (`3` or `8`).
    #[inline]
    #[must_use]
    pub const fn voice_count(self) -> usize {
        match self {
            Self::Wsg3 => 3,
            Self::Namco15xx | Self::Cus30 => 8,
        }
    }

    /// Returns the native internal tick clock in Hz (`96,000` for 3-voice, `24,000` for 8-voice).
    #[inline]
    #[must_use]
    pub const fn native_clock_hz(self) -> u32 {
        match self {
            Self::Wsg3 => NAMCO_WSG_CLOCK_HZ,
            Self::Namco15xx | Self::Cus30 => NAMCO_WSG_8VOICE_CLOCK_HZ,
        }
    }

    /// Returns `true` if this variant supports independent left/right stereo volumes.
    #[inline]
    #[must_use]
    pub const fn is_stereo(self) -> bool {
        matches!(self, Self::Cus30)
    }
}

/// Namco WSG wavetable sound generator (3-voice PROM, 8-voice 15XX PROM, or 8-voice CUS30 RAM).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamcoWsg {
    variant: Variant,
    /// Waveform storage (256 bytes).
    ///
    /// - `Wsg3` / `Namco15xx`: 8 waveforms x 32 bytes (low nibble of each byte is one 4-bit sample).
    /// - `Cus30`: 16 waveforms x 16 bytes (packed 2 samples/byte: low nibble = even sample, high
    ///   nibble = odd sample).
    wave_mem: [u8; 256],
    /// Register file (`0..32` used for `Wsg3`, `0..64` used for `Namco15xx` / `Cus30`).
    regs: [u8; 64],
    /// 20-bit phase accumulators for up to 8 voices.
    counter: [u32; MAX_VOICES],
    /// Per-voice 16-bit LFSR state for CUS30 noise mode.
    noise_lfsr: [u16; MAX_VOICES],
    /// Master sound output enable latch (Pac-Man `0x5001`; default `true` on Galaga/8-voice).
    enabled: bool,
    /// Fractional accumulator for resampling internal ticks to host output rate.
    step_accum: u32,
}

impl Default for NamcoWsg {
    fn default() -> Self {
        Self::new_3voice(&[])
    }
}

impl NamcoWsg {
    /// Creates a new 3-voice Namco WSG initialized from a 256-byte waveform PROM.
    ///
    /// Equivalent to [`NamcoWsg::new_3voice`].
    #[must_use]
    pub fn new(wave_prom_slice: &[u8]) -> Self {
        Self::new_3voice(wave_prom_slice)
    }

    /// Creates a 3-voice PROM WSG (*Pac-Man*, *Galaga*, *Dig Dug*).
    #[must_use]
    pub fn new_3voice(wave_prom_slice: &[u8]) -> Self {
        let mut wsg = Self::with_variant(Variant::Wsg3);
        wsg.load_wave_prom(wave_prom_slice);
        wsg
    }

    /// Creates an 8-voice mono PROM WSG (Namco 15XX: *Mappy*, *Super Pac-Man*, *Tower of Druaga*).
    #[must_use]
    pub fn new_15xx(wave_prom_slice: &[u8]) -> Self {
        let mut wsg = Self::with_variant(Variant::Namco15xx);
        wsg.load_wave_prom(wave_prom_slice);
        wsg
    }

    /// Creates an 8-voice stereo RAM WSG (Namco CUS30: *Pac-Land*, *Namco System 1*).
    #[must_use]
    pub fn new_cus30() -> Self {
        Self::with_variant(Variant::Cus30)
    }

    /// Creates a freshly initialized WSG of the specified `variant`.
    #[must_use]
    pub fn with_variant(variant: Variant) -> Self {
        Self {
            variant,
            wave_mem: [0; 256],
            regs: [0; 64],
            counter: [0; MAX_VOICES],
            noise_lfsr: [0xACE1; MAX_VOICES],
            enabled: true,
            step_accum: 0,
        }
    }

    /// Returns the configured hardware [`Variant`].
    #[inline]
    #[must_use]
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    /// Loads up to 256 bytes into waveform PROM / RAM.
    ///
    /// For [`Variant::Wsg3`] and [`Variant::Namco15xx`], bytes are stored as 8 unpacked 32-byte
    /// waveforms (low nibble per sample). For [`Variant::Cus30`], bytes are copied directly into
    /// the 256-byte packed waveform RAM (16 waveforms of 16 bytes = 32 nibbles each).
    pub fn load_wave_prom(&mut self, data: &[u8]) {
        self.wave_mem.fill(0);
        let n = data.len().min(256);
        self.wave_mem[..n].copy_from_slice(&data[..n]);
    }

    /// Loads an unpacked 256-byte PROM (8 waveforms x 32 bytes, low nibble each) into CUS30 packed
    /// waveform RAM (slots `0..8`), useful for hybrid boards that initialize RAM from PROM.
    pub fn load_unpacked_prom_into_cus30(&mut self, prom: &[u8]) {
        for wave in 0..8 {
            for pair in 0..16 {
                let even = prom.get(wave * 32 + pair * 2).copied().unwrap_or(0) & 0x0F;
                let odd = prom.get(wave * 32 + pair * 2 + 1).copied().unwrap_or(0) & 0x0F;
                self.wave_mem[wave * 16 + pair] = even | (odd << 4);
            }
        }
    }

    /// Resets dynamic WSG registers, phase accumulators, and noise LFSRs.
    ///
    /// Preserves waveform PROM bytes on [`Variant::Wsg3`] and [`Variant::Namco15xx`]; clears
    /// waveform RAM on [`Variant::Cus30`].
    pub fn reset(&mut self, enabled_by_default: bool) {
        self.regs = [0; 64];
        self.counter = [0; MAX_VOICES];
        self.noise_lfsr = [0xACE1; MAX_VOICES];
        self.enabled = enabled_by_default;
        self.step_accum = 0;
        if self.variant == Variant::Cus30 {
            self.wave_mem.fill(0);
        }
    }

    /// Enables or mutes master WSG output.
    #[inline]
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// Returns whether master WSG output is currently enabled.
    #[inline]
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Writes a byte to the sound register file.
    ///
    /// - `Wsg3`: `offset` in `0..32`, masked to low 4 bits (`0x0F`).
    /// - `Namco15xx` / `Cus30`: `offset` in `0..64`, full 8-bit register value stored.
    #[inline]
    pub fn write_reg(&mut self, offset: usize, data: u8) {
        match self.variant {
            Variant::Wsg3 => {
                if offset < 32 {
                    self.regs[offset] = data & 0x0F;
                }
            }
            Variant::Namco15xx | Variant::Cus30 => {
                if offset < 64 {
                    self.regs[offset] = data;
                }
            }
        }
    }

    /// Reads back a byte from the sound register file.
    #[inline]
    #[must_use]
    pub fn read_reg(&self, offset: usize) -> u8 {
        match self.variant {
            Variant::Wsg3 => {
                if offset < 32 {
                    self.regs[offset] & 0x0F
                } else {
                    0
                }
            }
            Variant::Namco15xx | Variant::Cus30 => {
                if offset < 64 {
                    self.regs[offset]
                } else {
                    0
                }
            }
        }
    }

    /// Writes one byte to CUS30 waveform RAM (`offset` in `0..256`).
    #[inline]
    pub fn write_wave_ram(&mut self, offset: usize, data: u8) {
        if offset < 256 {
            self.wave_mem[offset] = data;
        }
    }

    /// Reads one byte from waveform PROM / RAM (`offset` in `0..256`).
    #[inline]
    #[must_use]
    pub fn read_wave_ram(&self, offset: usize) -> u8 {
        if offset < 256 { self.wave_mem[offset] } else { 0 }
    }

    /// Unified CUS30 memory-mapped write (`0x000..=0x0FF` waveform RAM, `0x100..=0x13F` voice regs).
    #[inline]
    pub fn write_cus30(&mut self, addr: u16, data: u8) {
        match addr {
            0x000..=0x0FF => self.wave_mem[usize::from(addr)] = data,
            0x100..=0x13F => self.regs[usize::from(addr - 0x100)] = data,
            _ => {}
        }
    }

    /// Unified CUS30 memory-mapped read (`0x000..=0x0FF` waveform RAM, `0x100..=0x13F` voice regs).
    #[inline]
    #[must_use]
    pub fn read_cus30(&self, addr: u16) -> u8 {
        match addr {
            0x000..=0x0FF => self.wave_mem[usize::from(addr)],
            0x100..=0x13F => self.regs[usize::from(addr - 0x100)],
            _ => 0,
        }
    }

    #[inline]
    fn wsg3_freq(&self, voice: usize) -> u32 {
        match voice {
            0 => {
                u32::from(self.regs[0x10])
                    | (u32::from(self.regs[0x11]) << 4)
                    | (u32::from(self.regs[0x12]) << 8)
                    | (u32::from(self.regs[0x13]) << 12)
                    | (u32::from(self.regs[0x14]) << 16)
            }
            1 => {
                (u32::from(self.regs[0x16]) << 4)
                    | (u32::from(self.regs[0x17]) << 8)
                    | (u32::from(self.regs[0x18]) << 12)
                    | (u32::from(self.regs[0x19]) << 16)
            }
            _ => {
                (u32::from(self.regs[0x1B]) << 4)
                    | (u32::from(self.regs[0x1C]) << 8)
                    | (u32::from(self.regs[0x1D]) << 12)
                    | (u32::from(self.regs[0x1E]) << 16)
            }
        }
    }

    #[inline]
    fn wsg3_volume(&self, voice: usize) -> i32 {
        match voice {
            0 => i32::from(self.regs[0x15]),
            1 => i32::from(self.regs[0x1A]),
            _ => i32::from(self.regs[0x1F]),
        }
    }

    #[inline]
    fn wsg3_wave(&self, voice: usize) -> usize {
        match voice {
            0 => usize::from(self.regs[0x05] & 0x07),
            1 => usize::from(self.regs[0x0A] & 0x07),
            _ => usize::from(self.regs[0x0F] & 0x07),
        }
    }

    #[inline]
    fn sample_unpacked_wave(&self, wave: usize, pos: usize) -> i32 {
        i32::from(self.wave_mem[((wave & 7) << 5) | (pos & 0x1F)] & 0x0F) - 8
    }

    #[inline]
    fn sample_cus30_wave(&self, wave: usize, pos: usize) -> i32 {
        let byte = self.wave_mem[((wave & 0x0F) << 4) | ((pos >> 1) & 0x0F)];
        let nibble = if (pos & 1) == 0 { byte & 0x0F } else { byte >> 4 };
        i32::from(nibble) - 8
    }

    /// Advances the WSG by one native tick and returns the signed raw `(left, right)` mix.
    ///
    /// For mono variants (`Wsg3` and `Namco15xx`), `left == right`.
    #[inline]
    pub fn tick_stereo(&mut self) -> (i32, i32) {
        match self.variant {
            Variant::Wsg3 => {
                let s = self.tick_wsg3();
                (s, s)
            }
            Variant::Namco15xx => {
                let s = self.tick_15xx();
                (s, s)
            }
            Variant::Cus30 => self.tick_cus30(),
        }
    }

    /// Advances the WSG by one native tick and returns the signed raw mono mix.
    #[inline]
    pub fn tick_mono(&mut self) -> i32 {
        let (l, r) = self.tick_stereo();
        if self.variant.is_stereo() { (l + r) >> 1 } else { l }
    }

    /// Alias for [`NamcoWsg::tick_mono`] preserved for 3-voice `96 kHz` callers.
    #[inline]
    pub fn tick_96khz(&mut self) -> i32 {
        self.tick_mono()
    }

    fn tick_wsg3(&mut self) -> i32 {
        let mut sum = 0i32;
        for voice in 0..3 {
            let freq = self.wsg3_freq(voice);
            self.counter[voice] = (self.counter[voice].wrapping_add(freq)) & 0x000F_FFFF;
            if self.enabled {
                let vol = self.wsg3_volume(voice);
                if vol > 0 && freq > 0 {
                    let wave = self.wsg3_wave(voice);
                    let pos = ((self.counter[voice] >> 15) & 0x1F) as usize;
                    sum += self.sample_unpacked_wave(wave, pos) * vol;
                }
            }
        }
        sum
    }

    fn tick_15xx(&mut self) -> i32 {
        let mut sum = 0i32;
        for voice in 0..8 {
            let base = voice * 8;
            let vol = i32::from(self.regs[base + 3] & 0x0F);
            let freq = u32::from(self.regs[base + 4])
                | (u32::from(self.regs[base + 5]) << 8)
                | (u32::from(self.regs[base + 6] & 0x0F) << 16);
            let wave = usize::from((self.regs[base + 6] >> 4) & 0x07);

            self.counter[voice] = (self.counter[voice].wrapping_add(freq)) & 0x000F_FFFF;
            if self.enabled && vol > 0 && freq > 0 {
                let pos = ((self.counter[voice] >> 15) & 0x1F) as usize;
                sum += self.sample_unpacked_wave(wave, pos) * vol;
            }
        }
        sum
    }

    fn tick_cus30(&mut self) -> (i32, i32) {
        let mut sum_l = 0i32;
        let mut sum_r = 0i32;
        for voice in 0..8 {
            let base = voice * 8;
            let r0 = self.regs[base];
            let r1 = self.regs[base + 1];
            let r2 = self.regs[base + 2];
            let r3 = self.regs[base + 3];
            let r4 = self.regs[base + 4];

            let vol_l = i32::from(r0 & 0x0F);
            let vol_r = i32::from(r4 & 0x0F);
            let noise = ((r0 | r4) & 0x80) != 0;
            let wave = usize::from((r1 >> 4) & 0x0F);
            let freq = (u32::from(r1 & 0x0F) << 16) | (u32::from(r2) << 8) | u32::from(r3);

            let prev = self.counter[voice];
            let next = prev.wrapping_add(freq);
            self.counter[voice] = next & 0x000F_FFFF;

            if noise && (next >> 15) != (prev >> 15) {
                // Advance 16-bit maximal-length Galois LFSR on sample boundary.
                let lfsr = self.noise_lfsr[voice];
                let bit = lfsr & 1;
                let mut shifted = lfsr >> 1;
                if bit != 0 {
                    shifted ^= 0xB400;
                }
                self.noise_lfsr[voice] = if shifted == 0 { 0xACE1 } else { shifted };
            }

            if self.enabled && (vol_l > 0 || vol_r > 0) && freq > 0 {
                let raw = if noise {
                    if (self.noise_lfsr[voice] & 1) != 0 { 7 } else { -8 }
                } else {
                    let pos = ((self.counter[voice] >> 15) & 0x1F) as usize;
                    self.sample_cus30_wave(wave, pos)
                };
                sum_l += raw * vol_l;
                sum_r += raw * vol_r;
            }
        }
        (sum_l, sum_r)
    }

    #[inline]
    fn scale_raw_to_i16(&self, raw: i32) -> i16 {
        // 3-voice max = 3 * 8 * 15 = 360 (* 64 -> ~23,040).
        // 8-voice max = 8 * 8 * 15 = 960 (* 28 -> ~26,880).
        let gain = match self.variant {
            Variant::Wsg3 => 64,
            Variant::Namco15xx | Variant::Cus30 => 28,
        };
        (raw * gain).clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
    }

    /// Evaluates the current instantaneous `(left, right)` mix without advancing phase counters.
    ///
    /// Used to initialize the hold value at the start of [`Self::render_mono`] and
    /// [`Self::render_stereo`] so upsampling (`24 kHz -> 44.1 kHz`) never inserts a zero click
    /// at chunk boundaries when the first output sample requires zero internal ticks.
    fn current_stereo(&self) -> (i32, i32) {
        if !self.enabled {
            return (0, 0);
        }
        match self.variant {
            Variant::Wsg3 => {
                let mut sum = 0i32;
                for voice in 0..3 {
                    let freq = self.wsg3_freq(voice);
                    let vol = self.wsg3_volume(voice);
                    if vol > 0 && freq > 0 {
                        let wave = self.wsg3_wave(voice);
                        let pos = ((self.counter[voice] >> 15) & 0x1F) as usize;
                        sum += self.sample_unpacked_wave(wave, pos) * vol;
                    }
                }
                (sum, sum)
            }
            Variant::Namco15xx => {
                let mut sum = 0i32;
                for voice in 0..8 {
                    let base = voice * 8;
                    let vol = i32::from(self.regs[base + 3] & 0x0F);
                    let freq = u32::from(self.regs[base + 4])
                        | (u32::from(self.regs[base + 5]) << 8)
                        | (u32::from(self.regs[base + 6] & 0x0F) << 16);
                    if vol > 0 && freq > 0 {
                        let wave = usize::from((self.regs[base + 6] >> 4) & 0x07);
                        let pos = ((self.counter[voice] >> 15) & 0x1F) as usize;
                        sum += self.sample_unpacked_wave(wave, pos) * vol;
                    }
                }
                (sum, sum)
            }
            Variant::Cus30 => {
                let mut sum_l = 0i32;
                let mut sum_r = 0i32;
                for voice in 0..8 {
                    let base = voice * 8;
                    let r0 = self.regs[base];
                    let r1 = self.regs[base + 1];
                    let r2 = self.regs[base + 2];
                    let r3 = self.regs[base + 3];
                    let r4 = self.regs[base + 4];
                    let vol_l = i32::from(r0 & 0x0F);
                    let vol_r = i32::from(r4 & 0x0F);
                    let noise = ((r0 | r4) & 0x80) != 0;
                    let freq = (u32::from(r1 & 0x0F) << 16) | (u32::from(r2) << 8) | u32::from(r3);
                    if (vol_l > 0 || vol_r > 0) && freq > 0 {
                        let raw = if noise {
                            if (self.noise_lfsr[voice] & 1) != 0 { 7 } else { -8 }
                        } else {
                            let wave = usize::from((r1 >> 4) & 0x0F);
                            let pos = ((self.counter[voice] >> 15) & 0x1F) as usize;
                            self.sample_cus30_wave(wave, pos)
                        };
                        sum_l += raw * vol_l;
                        sum_r += raw * vol_r;
                    }
                }
                (sum_l, sum_r)
            }
        }
    }

    /// Generates mono `i16` samples at `output_rate_hz` into `dst` without allocating, box-averaging
    /// internal ticks when downsampling or holding when upsampling.
    pub fn render_mono(&mut self, output_rate_hz: u32, dst: &mut [i16]) {
        let rate = output_rate_hz.max(8_000);
        let clock = self.variant.native_clock_hz();
        let (init_l, init_r) = self.current_stereo();
        let mut last = if self.variant.is_stereo() { (init_l + init_r) >> 1 } else { init_l };
        for slot in dst.iter_mut() {
            self.step_accum += clock;
            let mut ticks = 0i32;
            let mut acc = 0i32;
            while self.step_accum >= rate {
                self.step_accum -= rate;
                acc += self.tick_mono();
                ticks += 1;
            }
            if ticks > 0 {
                last = acc / ticks;
            }
            *slot = if self.enabled { self.scale_raw_to_i16(last) } else { 0 };
        }
    }

    /// Generates stereo `(left, right)` `i16` samples at `output_rate_hz` into `dst` without
    /// allocating.
    pub fn render_stereo(&mut self, output_rate_hz: u32, dst: &mut [(i16, i16)]) {
        let rate = output_rate_hz.max(8_000);
        let clock = self.variant.native_clock_hz();
        let mut last = self.current_stereo();
        for slot in dst.iter_mut() {
            self.step_accum += clock;
            let mut ticks = 0i32;
            let mut acc_l = 0i32;
            let mut acc_r = 0i32;
            while self.step_accum >= rate {
                self.step_accum -= rate;
                let (l, r) = self.tick_stereo();
                acc_l += l;
                acc_r += r;
                ticks += 1;
            }
            if ticks > 0 {
                last = (acc_l / ticks, acc_r / ticks);
            }
            *slot = if self.enabled {
                (self.scale_raw_to_i16(last.0), self.scale_raw_to_i16(last.1))
            } else {
                (0, 0)
            };
        }
    }
}

impl Stateful for NamcoWsg {
    /// Section `NWSG`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"NWSG", 1, |io, _| {
            let mut variant_id = match self.variant {
                Variant::Wsg3 => 0u8,
                Variant::Namco15xx => 1,
                Variant::Cus30 => 2,
            };
            variant_id.state(io);
            if io.loading() {
                match variant_id {
                    0 => self.variant = Variant::Wsg3,
                    1 => self.variant = Variant::Namco15xx,
                    2 => self.variant = Variant::Cus30,
                    _ => io.fail("unknown Namco WSG variant id"),
                }
            }
            self.wave_mem.state(io);
            self.regs.state(io);
            self.counter.state(io);
            self.noise_lfsr.state(io);
            self.enabled.state(io);
            self.step_accum.state(io);
        });
    }
}
