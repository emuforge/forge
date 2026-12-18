//! Sega MultiPCM (Yamaha YMW258-F / GEW8) 28-channel stereo PCM synthesizer.
//!
//! Features:
//! - 28 independent PCM channels addressed through the 3-port host write interface
//!   (`port 0` = data, `port 1` = slot select `0..=31` mapped via hardware LUT skipping dead slots
//!   `7, 15, 23, 31`, `port 2` = register select `0..=7`);
//! - 12-byte external wave ROM sample header lookup (22-bit start address, 8-bit / 12-bit format
//!   flag, 16-bit loop start, 16-bit two's-complement end length, LFO/VIB/AM, and AR/D1R/DL/D2R/RR/RC);
//! - 10-bit pitch (`FNS`) + 4-bit signed octave (`OCT`) with 16.16 fixed-point phase accumulator
//!   and linear sample interpolation;
//! - 8-bit signed linear PCM and packed 12-bit Yamaha linear PCM decoding;
//! - ADSR envelope generator (Attack, Decay 1, Decay 2, Release / Damp), 7-bit Total Level with
//!   optional smooth interpolation, per-channel LFO pitch vibrato and amplitude tremolo, and
//!   4-bit stereo panpot;
//! - External ROM bank switching (`write_bank` / `set_bank_base`) for Sega System 32 and Multi 32;
//! - Native 44,100 Hz stereo output (`step_sample`), safe Rust (`#![forbid(unsafe_code)]`),
//!   zero per-sample heap allocations, and `forge-state` serialization (`MPCM` v1).
//!
//! Sources (facts only): Yamaha *YMW258-F (GEW8) MultiPCM* Datasheet and Sega System 32 hardware
//! interface documentation.

#![forbid(unsafe_code)]

mod state;

/// Yamaha's 8-step envelope increment patterns, by the effective rate's two low bits (rows 0 to 3
/// below rate 52, 4 to 7 and 8 to 11 for rates 52 to 59, 12 from rate 60), as forge-ymf278b
/// has them from the YMF278B (OPL4) application manual.
const EG_INC: [[u8; 8]; 13] = [
    [0, 1, 0, 1, 0, 1, 0, 1],
    [0, 1, 0, 1, 1, 1, 0, 1],
    [0, 1, 1, 1, 0, 1, 1, 1],
    [0, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 1, 1, 1, 1, 1],
    [1, 1, 1, 2, 1, 1, 1, 2],
    [1, 2, 1, 2, 1, 2, 1, 2],
    [1, 2, 2, 2, 1, 2, 2, 2],
    [2, 2, 2, 2, 2, 2, 2, 2],
    [2, 2, 2, 4, 2, 2, 2, 4],
    [2, 4, 2, 4, 2, 4, 2, 4],
    [2, 4, 4, 4, 2, 4, 4, 4],
    [4, 4, 4, 4, 4, 4, 4, 4],
];

/// Number of active PCM channels on the YMW258-F (MultiPCM).
pub const NUM_CHANNELS: usize = 28;

/// Native stereo output sample rate in Hz (`44,100 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 44_100.0;

/// Hardware slot lookup table mapping written 5-bit slot numbers (`0..=31`) to channels
/// `0..=27`, skipping the 4 unused hardware slots (`7, 15, 23, 31`).
pub const SLOT_MAP: [Option<u8>; 32] = [
    Some(0),
    Some(1),
    Some(2),
    Some(3),
    Some(4),
    Some(5),
    Some(6),
    None,
    Some(7),
    Some(8),
    Some(9),
    Some(10),
    Some(11),
    Some(12),
    Some(13),
    None,
    Some(14),
    Some(15),
    Some(16),
    Some(17),
    Some(18),
    Some(19),
    Some(20),
    None,
    Some(21),
    Some(22),
    Some(23),
    Some(24),
    Some(25),
    Some(26),
    Some(27),
    None,
];

/// Fixed-point fractional bits for the sample phase accumulator (`16.16`).
const PHASE_FRAC_BITS: u32 = 16;

/// Mask for the 16-bit fractional phase (`0xFFFF`).
const PHASE_FRAC_MASK: u32 = (1 << PHASE_FRAC_BITS) - 1;

/// Maximum 10-bit envelope attenuation (silent).
const ENV_MAX_ATT: u16 = 1023;

/// LFO phase step per 44.1 kHz sample (in 24-bit phase units, matching ~0.168 Hz to ~50 Hz).
const LFO_STEP: [u32; 8] = [64, 148, 256, 396, 560, 800, 1520, 19000];

/// Vibrato depth shifts (max pitch deviation in cents / fractional pitch units for `vib = 0..=7`).
const VIB_SCALE: [i32; 8] = [0, 3, 6, 12, 24, 48, 96, 192];

/// Amplitude modulation depth shifts (peak attenuation added in 10-bit EG units for `am = 0..=7`).
const AM_SCALE: [u16; 8] = [0, 8, 16, 32, 64, 128, 256, 512];

/// Builds a 1024-entry exponential attenuation table (`att = 0` -> `16384`, `att = 1023` -> `0`,
/// `-0.09375 dB` per step -> `-96 dB` full range).
fn build_att_table() -> [i32; 1024] {
    let mut lut = [0i32; 1024];
    for (att, slot) in lut.iter_mut().enumerate() {
        if att >= 1020 {
            *slot = 0;
        } else {
            let gain = 2.0f64.powf(-(att as f64) / 64.0);
            *slot = (gain * 16384.0).round() as i32;
        }
    }
    lut
}

/// Builds a 16-entry stereo panpot `(left_gain, right_gain)` table (`0..=256`).
///
/// Encoding matches Yamaha YMW258-F / OPL4 4-bit pan:
/// - `0x0`: center (`256, 256`)
/// - `0x1..=0x7`: pan right (`0x7` = full right, left muted)
/// - `0x8`: muted (`0, 0`)
/// - `0x9..=0xF`: pan left (`0x9` = full left, right muted)
fn build_pan_table() -> [(i32, i32); 16] {
    let mut lut = [(256, 256); 16];
    for (pan, slot) in lut.iter_mut().enumerate() {
        *slot = match pan {
            0 => (256, 256),
            8 => (0, 0),
            1..=6 => {
                let att_l = (256.0 * 10.0f64.powf(-(pan as f64) * 3.0 / 20.0)).round() as i32;
                (att_l, 256)
            }
            7 => (0, 256),
            9 => (256, 0),
            10..=15 => {
                let steps = (16 - pan) as f64;
                let att_r = (256.0 * 10.0f64.powf(-steps * 3.0 / 20.0)).round() as i32;
                (256, att_r)
            }
            _ => unreachable!(),
        };
    }
    lut
}

/// ADSR envelope phase of a MultiPCM channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvState {
    /// Channel envelope is inactive / silent.
    Off,
    /// Attack ramp toward 0 attenuation.
    Attack,
    /// Initial decay toward sustain level `DL`.
    Decay1,
    /// Secondary decay (`D2R`).
    Decay2,
    /// Release ramp after key-off (`RR` or fast `DAMP`).
    Release,
}

/// Per-channel state for one of the 28 MultiPCM voices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channel {
    /// Raw register shadow (`0..=7`).
    pub regs: [u8; 8],
    /// 9-bit sample header ID (`0..=511`).
    pub sample_id: u16,
    /// Set when `sample_id` changed and the 12-byte header needs to be read from ROM.
    pub header_dirty: bool,
    /// Current key-on state (reg 4 bit 7).
    pub key_on: bool,
    /// True while the channel is actively producing audio.
    pub playing: bool,
    /// True for Yamaha packed 12-bit PCM, false for 8-bit signed linear PCM.
    pub is_12bit: bool,
    /// 22-bit unbanked sample start byte offset from header bytes `0..=2`.
    pub start_addr: u32,
    /// Loop start offset in samples from header bytes `3..=4`.
    pub loop_start: u32,
    /// End offset in samples (exclusive, `1..=65536`) from header bytes `5..=6`.
    pub end_sample: u32,
    /// 16.16 fixed-point sample position relative to `start_addr`.
    pub pos: u32,
    /// Cached base 16.16 phase step per 44.1 kHz sample.
    pub step: u32,
    /// 4-bit signed octave (`-8..=+7`).
    pub octave: i8,
    /// 10-bit fractional pitch number (`0..=1023`).
    pub fns: u16,
    /// 4-bit stereo panpot (`0..=15`).
    pub pan: u8,
    /// Target 7-bit total level attenuation (`0..=127`).
    pub tl_target: u8,
    /// Current interpolated total level in 10-bit attenuation units (`0..=1016`).
    pub tl_cur: u16,
    /// True when smooth TL interpolation is enabled (reg 5 bit 0 == 0).
    pub tl_interp: bool,
    /// Fast release damp flag (reg 4 bit 6).
    pub damp: bool,
    /// Attack Rate (`0..=15`).
    pub ar: u8,
    /// Decay 1 Rate (`0..=15`).
    pub d1r: u8,
    /// Decay / Sustain Level (`0..=15`).
    pub dl: u8,
    /// Decay 2 Rate (`0..=15`).
    pub d2r: u8,
    /// Release Rate (`0..=15`).
    pub rr: u8,
    /// Rate Correction (`0..=15`).
    pub rc: u8,
    /// Current ADSR envelope phase.
    pub env_state: EnvState,
    /// Current 10-bit envelope attenuation (`0` = loudest, `1023` = silent).
    pub env_level: u16,
    /// LFO frequency index (`0..=7`).
    pub lfo_freq: u8,
    /// Pitch vibrato depth (`0..=7`).
    pub vib_depth: u8,
    /// Amplitude tremolo depth (`0..=7`).
    pub am_depth: u8,
    /// 24-bit LFO phase accumulator.
    pub lfo_phase: u32,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            regs: [0; 8],
            sample_id: 0,
            header_dirty: false,
            key_on: false,
            playing: false,
            is_12bit: false,
            start_addr: 0,
            loop_start: 0,
            end_sample: 0,
            pos: 0,
            step: 1 << PHASE_FRAC_BITS,
            octave: 0,
            fns: 0,
            pan: 0,
            tl_target: 0x7F,
            tl_cur: 0x7F << 3,
            tl_interp: false,
            damp: false,
            ar: 0,
            d1r: 0,
            dl: 0,
            d2r: 0,
            rr: 15,
            rc: 0,
            env_state: EnvState::Off,
            env_level: ENV_MAX_ATT,
            lfo_freq: 0,
            vib_depth: 0,
            am_depth: 0,
            lfo_phase: 0,
        }
    }
}

impl Channel {
    /// Recomputes `step` from 10-bit `fns` and 4-bit signed `octave`.
    fn recompute_step(&mut self) {
        // The GEW pitch the OPL4's PCM part shares (YMF278B application manual, as forge-ymf278b):
        // (1024 + FNS) / 1024 x 2^(OCT - 1) samples a tick, so OCT 1 and FNS 0 play at 1.0x.
        let base = (1024u32 + u32::from(self.fns & 0x3FF)) << 6;
        let shift = i32::from(self.octave) - 1;
        self.step = if shift >= 0 { base << (shift as u32) } else { base >> ((-shift) as u32) };
    }

    /// Loads the 12-byte sample header for `self.sample_id` from external ROM.
    fn load_header(&mut self, rom: &[u8], banks: &[u32; 4]) {
        self.header_dirty = false;
        let hdr_base = u32::from(self.sample_id) * 12;
        let mut h = [0u8; 12];
        for (i, slot) in h.iter_mut().enumerate() {
            *slot = read_banked_byte(rom, banks, hdr_base + i as u32);
        }
        self.is_12bit = (h[0] & 0x40) != 0;
        self.start_addr = (u32::from(h[0] & 0x3F) << 16) | (u32::from(h[1]) << 8) | u32::from(h[2]);
        self.loop_start = u32::from(u16::from_be_bytes([h[3], h[4]]));
        let raw_end = u16::from_be_bytes([h[5], h[6]]);
        self.end_sample =
            if raw_end == 0 { 0x1_0000 } else { u32::from(0u16.wrapping_sub(raw_end)) };

        // Header byte 7: LFO freq (bits 5..3) and VIB depth (bits 2..0).
        self.lfo_freq = (h[7] >> 3) & 7;
        self.vib_depth = h[7] & 7;
        // Header bytes 8..11: envelope & AM parameters.
        self.ar = (h[8] >> 4) & 0x0F;
        self.d1r = h[8] & 0x0F;
        self.dl = (h[9] >> 4) & 0x0F;
        self.d2r = h[9] & 0x0F;
        self.rc = (h[10] >> 4) & 0x0F;
        self.rr = h[10] & 0x0F;
        self.am_depth = h[11] & 7;
    }

    /// Reads one decoded 16-bit signed sample at sample index `idx` relative to `start_addr`.
    #[inline]
    fn fetch_sample(&self, rom: &[u8], banks: &[u32; 4], idx: u32) -> i32 {
        if self.is_12bit {
            // Yamaha packed 12-bit PCM: 2 samples per 3 bytes.
            // Even sample 2k:   (b0 << 8) | (b1 & 0xF0)
            // Odd sample  2k+1: (b2 << 8) | ((b1 & 0x0F) << 4)
            let pair_base = self.start_addr.wrapping_add((idx >> 1) * 3);
            if (idx & 1) == 0 {
                let b0 = read_banked_byte(rom, banks, pair_base);
                let b1 = read_banked_byte(rom, banks, pair_base.wrapping_add(1));
                let s = ((i16::from(b0 as i8)) << 8) | i16::from(b1 & 0xF0);
                i32::from(s)
            } else {
                let b1 = read_banked_byte(rom, banks, pair_base.wrapping_add(1));
                let b2 = read_banked_byte(rom, banks, pair_base.wrapping_add(2));
                let s = ((i16::from(b2 as i8)) << 8) | (i16::from(b1 & 0x0F) << 4);
                i32::from(s)
            }
        } else {
            let b = read_banked_byte(rom, banks, self.start_addr.wrapping_add(idx));
            i32::from(b as i8) << 8
        }
    }

    /// Computes effective 6-bit envelope rate (`0..=63`) applying octave and rate correction `RC`.
    #[inline]
    fn effective_rate(&self, rate4: u8) -> u8 {
        if rate4 == 0 {
            return 0;
        }
        // Rate correction as the OPL4's PCM part has it (forge-ymf278b): twice (OCT + RC), held to
        // 0..=15, plus FNS bit 9.
        let mut r = i32::from(rate4) * 4;
        if self.rc < 15 {
            let oct_adj = (i32::from(self.octave) + i32::from(self.rc)).clamp(0, 15);
            r += oct_adj * 2 + i32::from((self.fns >> 9) & 1);
        }
        r.clamp(0, 63) as u8
    }

    /// Advances the ADSR envelope generator by one 44.1 kHz sample.
    #[inline]
    fn step_envelope(&mut self, eg_clock: u32) {
        if self.env_state == EnvState::Off {
            return;
        }
        let rate = match self.env_state {
            EnvState::Attack => self.effective_rate(self.ar),
            EnvState::Decay1 => self.effective_rate(self.d1r),
            EnvState::Decay2 => self.effective_rate(self.d2r),
            EnvState::Release => {
                if self.damp {
                    60
                } else {
                    self.effective_rate(self.rr)
                }
            }
            EnvState::Off => 0,
        };
        if rate == 0 {
            if self.env_state == EnvState::Decay1 && self.dl == 0 {
                self.env_state = EnvState::Decay2;
            }
            return;
        }

        // Shift determines how often the envelope ticks; high rates step multiple units per tick.
        let shift = u32::from(12u8.saturating_sub(rate >> 2));
        if shift > 0 && (eg_clock & ((1u32 << shift) - 1)) != 0 {
            return;
        }
        let step: u16 = if self.env_state != EnvState::Attack {
            // Decay and release follow the GEW envelope that the OPL4's PCM part shares: an
            // 8-step pattern by the rate's two low bits (as forge-ymf278b, from Yamaha's YMF278B
            // application manual), half a unit a tick at a whole rate.
            let row = match rate >> 2 {
                0..=12 => usize::from(rate & 3),
                13 => usize::from(4 + (rate & 3)),
                14 => usize::from(8 + (rate & 3)),
                _ => 12,
            };
            let step = u16::from(EG_INC[row][((eg_clock >> shift) & 7) as usize]);
            if step == 0 {
                return;
            }
            step
        } else if rate >= 60 {
            16
        } else if rate >= 52 {
            1u16 << ((rate - 48) >> 2)
        } else {
            1
        };

        match self.env_state {
            EnvState::Attack => {
                if rate >= 60 {
                    self.env_level = 0;
                } else {
                    let delta = ((u32::from(self.env_level) * u32::from(step)) >> 4) + 1;
                    self.env_level = self.env_level.saturating_sub(delta as u16);
                }
                if self.env_level == 0 {
                    self.env_state = EnvState::Decay1;
                }
            }
            EnvState::Decay1 => {
                let target = if self.dl == 15 { ENV_MAX_ATT } else { u16::from(self.dl) << 6 };
                self.env_level = self.env_level.saturating_add(step).min(ENV_MAX_ATT);
                if self.env_level >= target {
                    self.env_state = EnvState::Decay2;
                }
            }
            EnvState::Decay2 | EnvState::Release => {
                self.env_level = self.env_level.saturating_add(step).min(ENV_MAX_ATT);
                if self.env_level >= ENV_MAX_ATT {
                    self.env_state = EnvState::Off;
                    self.playing = false;
                }
            }
            EnvState::Off => {}
        }
    }
}

/// Reads a single byte from `rom` using the 4 x 512 KiB `banks` mapping.
#[inline(always)]
fn read_banked_byte(rom: &[u8], banks: &[u32; 4], addr: u32) -> u8 {
    if rom.is_empty() {
        return 0;
    }
    let quadrant = ((addr >> 19) & 3) as usize;
    let offset = addr & 0x0007_FFFF;
    let mapped = (banks[quadrant].wrapping_add(offset)) as usize;
    rom[if mapped < rom.len() { mapped } else { mapped % rom.len() }]
}

/// Sega MultiPCM (Yamaha YMW258-F) 28-channel stereo PCM sound synthesizer.
#[derive(Clone)]
pub struct MultiPcm {
    /// Latched active channel index (`0..=27`, or `None` if a dead slot `7/15/23/31` was selected).
    pub cur_slot: Option<u8>,
    /// Latched register index (`0..=7`).
    pub cur_reg: u8,
    /// Base byte addresses for the 4 x 512 KiB external ROM bank windows.
    pub banks: [u32; 4],
    /// Global envelope tick counter (increments every 44.1 kHz sample).
    pub eg_clock: u32,
    /// 28 independent PCM channels.
    pub channels: [Channel; NUM_CHANNELS],
    /// Precomputed 1024-entry exponential attenuation table.
    att_table: [i32; 1024],
    /// Precomputed 16-entry stereo panpot gain table.
    pan_table: [(i32, i32); 16],
}

impl core::fmt::Debug for MultiPcm {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("MultiPcm")
            .field("cur_slot", &self.cur_slot)
            .field("cur_reg", &self.cur_reg)
            .field("banks", &self.banks)
            .field("eg_clock", &self.eg_clock)
            .finish_non_exhaustive()
    }
}

impl Default for MultiPcm {
    fn default() -> Self {
        Self::new()
    }
}

impl MultiPcm {
    /// Creates a freshly reset MultiPCM with flat unbanked 2 MiB ROM mapping.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cur_slot: Some(0),
            cur_reg: 0,
            banks: [0x0000_0000, 0x0008_0000, 0x0010_0000, 0x0018_0000],
            eg_clock: 0,
            channels: core::array::from_fn(|_| Channel::default()),
            att_table: build_att_table(),
            pan_table: build_pan_table(),
        }
    }

    /// Resets all 28 channels, host latches, and ROM bank windows to power-on state.
    pub fn reset(&mut self) {
        self.cur_slot = Some(0);
        self.cur_reg = 0;
        self.banks = [0x0000_0000, 0x0008_0000, 0x0010_0000, 0x0018_0000];
        self.eg_clock = 0;
        self.channels = core::array::from_fn(|_| Channel::default());
    }

    /// Returns the native stereo sample rate (`44,100 Hz`).
    #[must_use]
    pub const fn sample_rate(&self) -> f64 {
        NATIVE_SAMPLE_RATE
    }

    /// Writes a Sega System 32 external ROM bank switch register.
    ///
    /// `offset & 3` selects one of the four 512 KiB address windows (`0x000000`, `0x080000`,
    /// `0x100000`, `0x180000`) and sets its base byte offset to `(bank as u32) << 19`.
    pub fn write_bank(&mut self, offset: u8, bank: u8) {
        self.banks[usize::from(offset & 3)] = u32::from(bank) << 19;
    }

    /// Configures both 512 KiB quadrants of either the lower 1 MiB (`high_half = false`) or
    /// upper 1 MiB (`high_half = true`) window to a 1 MiB bank index (`bank << 20`).
    pub fn write_bank_1m(&mut self, high_half: bool, bank: u8) {
        let base = u32::from(bank) << 20;
        let idx = if high_half { 2 } else { 0 };
        self.banks[idx] = base;
        self.banks[idx + 1] = base + 0x0008_0000;
    }

    /// Directly sets the base byte address for bank quadrant `quadrant` (`0..4`).
    pub fn set_bank_base(&mut self, quadrant: usize, base_addr: u32) {
        if quadrant < 4 {
            self.banks[quadrant] = base_addr;
        }
    }

    /// Reads a host I/O port (`offset & 3`). Returns `0x00` (ready / not busy).
    #[must_use]
    pub const fn read_port(&self, _offset: u8) -> u8 {
        0x00
    }

    /// Writes a host I/O port (`offset & 3`):
    /// - `0`: Data write to currently selected `(cur_slot, cur_reg)`
    /// - `1`: Slot select (`0..=31`, mapped through [`SLOT_MAP`] skipping `7, 15, 23, 31`)
    /// - `2`: Register select (`0..=7`)
    pub fn write_port(&mut self, offset: u8, data: u8) {
        match offset & 3 {
            0 => {
                if let Some(slot) = self.cur_slot {
                    self.write_channel_reg(usize::from(slot), self.cur_reg, data);
                }
            }
            1 => {
                self.cur_slot = SLOT_MAP[usize::from(data & 0x1F)];
            }
            2 => {
                self.cur_reg = data & 0x07;
            }
            _ => {}
        }
    }

    /// Writes register `reg` (`0..=7`) of channel `ch` (`0..28`) directly.
    pub fn write_channel_reg(&mut self, ch_idx: usize, reg: u8, data: u8) {
        if ch_idx >= NUM_CHANNELS {
            return;
        }
        let ch = &mut self.channels[ch_idx];
        let r = usize::from(reg & 7);
        ch.regs[r] = data;
        match r {
            0 => {
                ch.pan = (data >> 4) & 0x0F;
            }
            1 => {
                ch.sample_id = (ch.sample_id & 0x0100) | u16::from(data);
                ch.header_dirty = true;
            }
            2 => {
                let hi_bit = u16::from(data & 1) << 8;
                if (ch.sample_id & 0x0100) != hi_bit {
                    ch.sample_id = (ch.sample_id & 0x00FF) | hi_bit;
                    ch.header_dirty = true;
                }
                ch.fns = (ch.fns & 0x03C0) | u16::from((data >> 2) & 0x3F);
                ch.recompute_step();
            }
            3 => {
                // Sign-extend 4-bit octave in bits 7..4 (`-8..=+7`).
                let raw_oct = (data >> 4) & 0x0F;
                ch.octave =
                    if (raw_oct & 0x08) != 0 { (raw_oct | 0xF0) as i8 } else { raw_oct as i8 };
                ch.fns = (ch.fns & 0x003F) | (u16::from(data & 0x0F) << 6);
                ch.recompute_step();
            }
            4 => {
                let on = (data & 0x80) != 0;
                ch.damp = (data & 0x40) != 0;
                if on && !ch.key_on {
                    ch.key_on = true;
                    ch.playing = true;
                    ch.pos = 0;
                    ch.lfo_phase = 0;
                    ch.env_level = ENV_MAX_ATT;
                    ch.env_state = EnvState::Attack;
                    ch.header_dirty = true;
                } else if !on && ch.key_on {
                    ch.key_on = false;
                    if ch.env_state != EnvState::Off {
                        ch.env_state = EnvState::Release;
                    }
                }
            }
            5 => {
                ch.tl_target = (data >> 1) & 0x7F;
                ch.tl_interp = (data & 1) == 0;
                if !ch.tl_interp {
                    ch.tl_cur = u16::from(ch.tl_target) << 3;
                }
            }
            6 => {
                ch.lfo_freq = (data >> 3) & 7;
                ch.vib_depth = data & 7;
            }
            7 => {
                ch.am_depth = data & 7;
            }
            _ => unreachable!(),
        }
    }

    /// Returns a 32-bit bitmask of currently playing channels (bits `0..28`).
    #[must_use]
    pub fn active_channel_mask(&self) -> u32 {
        let mut mask = 0u32;
        for (i, ch) in self.channels.iter().enumerate() {
            if ch.playing {
                mask |= 1 << i;
            }
        }
        mask
    }

    /// Advances all 28 channels by one native 44,100 Hz sample using `rom` and returns
    /// stereo `(left, right)` PCM output.
    ///
    /// Performs zero heap allocations.
    pub fn step_sample(&mut self, rom: &[u8]) -> (i16, i16) {
        self.eg_clock = self.eg_clock.wrapping_add(1);
        let eg_clock = self.eg_clock;
        let banks = self.banks;

        let mut mix_l: i64 = 0;
        let mut mix_r: i64 = 0;

        for ch in &mut self.channels {
            if ch.header_dirty {
                ch.load_header(rom, &banks);
                if ch.key_on && ch.ar >= 15 {
                    ch.env_level = 0;
                    ch.env_state = EnvState::Decay1;
                }
            }
            if !ch.playing {
                continue;
            }

            // Smooth TL interpolation when bit 0 of reg 5 == 0.
            let target_tl = u16::from(ch.tl_target) << 3;
            if ch.tl_interp {
                if ch.tl_cur < target_tl {
                    ch.tl_cur = (ch.tl_cur + 4).min(target_tl);
                } else if ch.tl_cur > target_tl {
                    ch.tl_cur = ch.tl_cur.saturating_sub(4).max(target_tl);
                }
            } else {
                ch.tl_cur = target_tl;
            }

            // Advance per-channel LFO (triangle wave for both AM and VIB).
            ch.lfo_phase =
                ch.lfo_phase.wrapping_add(LFO_STEP[usize::from(ch.lfo_freq & 7)]) & 0x00FF_FFFF;
            let lfo_top = (ch.lfo_phase >> 16) as i32; // 0..=255
            // Signed triangle wave (-64..=+64) for vibrato.
            let vib_tri = if lfo_top < 64 {
                lfo_top
            } else if lfo_top < 192 {
                128 - lfo_top
            } else {
                lfo_top - 256
            };
            // Unipolar triangle wave (0..=127) for AM tremolo.
            let am_tri = if lfo_top < 128 { lfo_top as u16 } else { (255 - lfo_top) as u16 };

            // Fetch linearly interpolated sample.
            let int_idx = ch.pos >> PHASE_FRAC_BITS;
            let frac = (ch.pos & PHASE_FRAC_MASK) as i32;
            let s0 = ch.fetch_sample(rom, &banks, int_idx);
            let sample = if frac == 0 {
                s0
            } else {
                let mut next_idx = int_idx + 1;
                if ch.end_sample > 0 && next_idx >= ch.end_sample {
                    next_idx = if ch.loop_start < ch.end_sample { ch.loop_start } else { int_idx };
                }
                let s1 = ch.fetch_sample(rom, &banks, next_idx);
                s0 + (((s1 - s0) * frac) >> PHASE_FRAC_BITS)
            };

            // Advance phase accumulator with vibrato modulation.
            let vib_mod = if ch.vib_depth == 0 {
                0i64
            } else {
                let scale = i64::from(VIB_SCALE[usize::from(ch.vib_depth & 7)]);
                (i64::from(ch.step) * i64::from(vib_tri) * scale) >> 18
            };
            let eff_step = (i64::from(ch.step) + vib_mod).max(1) as u64;
            let next_pos = u64::from(ch.pos) + eff_step;
            let end_fp = u64::from(ch.end_sample) << PHASE_FRAC_BITS;
            let loop_fp = u64::from(ch.loop_start) << PHASE_FRAC_BITS;

            if end_fp > 0 && next_pos >= end_fp {
                if loop_fp < end_fp {
                    let span = end_fp - loop_fp;
                    ch.pos = (loop_fp + ((next_pos - loop_fp) % span)) as u32;
                } else {
                    ch.playing = false;
                    ch.env_state = EnvState::Off;
                }
            } else {
                ch.pos = next_pos as u32;
            }

            // Step ADSR envelope and compute total attenuation (EG + TL + AM).
            ch.step_envelope(eg_clock);
            let am_att = if ch.am_depth == 0 {
                0
            } else {
                ((u32::from(am_tri) * u32::from(AM_SCALE[usize::from(ch.am_depth & 7)])) >> 7)
                    as u16
            };
            let total_att =
                ch.env_level.saturating_add(ch.tl_cur).saturating_add(am_att).min(ENV_MAX_ATT);
            let gain = i64::from(self.att_table[usize::from(total_att)]);
            let amp = (i64::from(sample) * gain) >> 14;
            let (pl, pr) = self.pan_table[usize::from(ch.pan & 0x0F)];
            mix_l += (amp * i64::from(pl)) >> 8;
            mix_r += (amp * i64::from(pr)) >> 8;
        }

        // Headroom scaling across 28 polyphonic channels.
        let left = (mix_l >> 2).clamp(-32768, 32767) as i16;
        let right = (mix_r >> 2).clamp(-32768, 32767) as i16;
        (left, right)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    struct HeaderCfg {
        start: u32,
        is_12bit: bool,
        loop_start: u16,
        length: u16,
        lfo_vib: u8,
        ar: u8,
        d1r: u8,
        dl: u8,
        d2r: u8,
        rc: u8,
        rr: u8,
        am: u8,
    }

    fn write_header(rom: &mut [u8], id: usize, cfg: HeaderCfg) {
        let base = id * 12;
        let fmt = if cfg.is_12bit { 0x40 } else { 0x00 };
        rom[base] = fmt | (((cfg.start >> 16) & 0x3F) as u8);
        rom[base + 1] = ((cfg.start >> 8) & 0xFF) as u8;
        rom[base + 2] = (cfg.start & 0xFF) as u8;
        let lp = cfg.loop_start.to_be_bytes();
        rom[base + 3] = lp[0];
        rom[base + 4] = lp[1];
        let neg_len = 0u16.wrapping_sub(cfg.length).to_be_bytes();
        rom[base + 5] = neg_len[0];
        rom[base + 6] = neg_len[1];
        rom[base + 7] = cfg.lfo_vib;
        rom[base + 8] = (cfg.ar << 4) | (cfg.d1r & 0x0F);
        rom[base + 9] = (cfg.dl << 4) | (cfg.d2r & 0x0F);
        rom[base + 10] = (cfg.rc << 4) | (cfg.rr & 0x0F);
        rom[base + 11] = cfg.am & 7;
    }

    fn write_reg(pcm: &mut MultiPcm, slot: u8, reg: u8, data: u8) {
        pcm.write_port(1, slot);
        pcm.write_port(2, reg);
        pcm.write_port(0, data);
    }

    #[test]
    fn slot_lut_skips_dead_slots_and_maps_all_28_channels() {
        let mut count = 0;
        for (raw, mapped) in SLOT_MAP.iter().enumerate() {
            if matches!(raw, 7 | 15 | 23 | 31) {
                assert_eq!(*mapped, None);
            } else {
                assert_eq!(*mapped, Some(count));
                count += 1;
            }
        }
        assert_eq!(count, NUM_CHANNELS as u8);
    }

    #[test]
    fn eight_bit_pcm_playback_panpot_and_key_off_release() {
        let mut rom = vec![0u8; 0x1000];
        // Sample 0 at 0x100: constant +100 (8-bit signed), length 64, looping from 0.
        write_header(
            &mut rom,
            0,
            HeaderCfg {
                start: 0x100,
                is_12bit: false,
                loop_start: 0,
                length: 64,
                lfo_vib: 0,
                ar: 15,
                d1r: 0,
                dl: 0,
                d2r: 0,
                rc: 0,
                rr: 15,
                am: 0,
            },
        );
        for b in &mut rom[0x100..0x140] {
            *b = 100u8;
        }

        let mut pcm = MultiPcm::new();
        // Slot 8 maps to channel 7 (skipping dead slot 7).
        write_reg(&mut pcm, 8, 0, 0x90); // Pan 0x9 = full left (right muted)
        write_reg(&mut pcm, 8, 1, 0); // Sample ID 0
        write_reg(&mut pcm, 8, 2, 0x00); // FNS low = 0
        write_reg(&mut pcm, 8, 3, 0x00); // Oct = 0, FNS high = 0 (0.5x)
        write_reg(&mut pcm, 8, 5, 0x01); // TL = 0 (loudest), direct (bit 0 = 1)
        write_reg(&mut pcm, 8, 4, 0x80); // Key On

        assert_eq!(pcm.active_channel_mask(), 1 << 7);
        let (l, r) = pcm.step_sample(&rom);
        assert!(l > 2000, "expected strong left output, got {l}");
        assert_eq!(r, 0, "expected muted right output on pan 0x9, got {r}");

        // Key Off with fast RR=15 releases to silence: from rate 60, 4 units a sample, 256 samples.
        write_reg(&mut pcm, 8, 4, 0x00);
        for _ in 0..300 {
            pcm.step_sample(&rom);
        }
        assert_eq!(pcm.active_channel_mask(), 0);
        assert_eq!(pcm.step_sample(&rom), (0, 0));
    }

    #[test]
    fn twelve_bit_packed_pcm_and_bank_switching() {
        // 1 MiB ROM (two 512 KiB banks): headers in bank 0, wave data in bank 1 (at 0x080000).
        let mut rom = vec![0u8; 0x10_0000];
        // Header 1 points to start = 0x080100 (quadrant 1 + 0x100), 12-bit packed, 4 samples.
        write_header(
            &mut rom,
            1,
            HeaderCfg {
                start: 0x08_0100,
                is_12bit: true,
                loop_start: 0,
                length: 4,
                lfo_vib: 0,
                ar: 15,
                d1r: 0,
                dl: 0,
                d2r: 0,
                rc: 0,
                rr: 15,
                am: 0,
            },
        );
        // Pack two 12-bit positive samples into bytes at bank 1 + 0x100 = 0x08_0100:
        // S0 = 0x4000 (b0=0x40, b1_hi=0x0), S1 = 0x6080 (b2=0x60, b1_lo=0x8)
        rom[0x08_0100] = 0x40;
        rom[0x08_0101] = 0x08;
        rom[0x08_0102] = 0x60;
        rom[0x08_0103] = 0x40;
        rom[0x08_0104] = 0x08;
        rom[0x08_0105] = 0x60;

        let mut pcm = MultiPcm::new();
        pcm.write_bank(1, 1); // Quadrant 1 -> bank 1 (0x08_0000)
        write_reg(&mut pcm, 0, 0, 0x00); // Center pan
        write_reg(&mut pcm, 0, 1, 1); // Sample ID 1
        write_reg(&mut pcm, 0, 2, 0x00);
        write_reg(&mut pcm, 0, 3, 0x00);
        write_reg(&mut pcm, 0, 5, 0x01); // Max volume
        write_reg(&mut pcm, 0, 4, 0x80); // Key On

        let s0 = pcm.step_sample(&rom).0;
        let s1 = pcm.step_sample(&rom).0;
        assert!(s0 > 2000 && s1 > s0, "expected 12-bit packed rising samples: s0={s0}, s1={s1}");
    }

    #[test]
    fn pitch_octave_and_linear_interpolation_measure_accurately() {
        // 64-sample single sine cycle in 8-bit signed PCM.
        let mut rom = vec![0u8; 0x200];
        write_header(
            &mut rom,
            0,
            HeaderCfg {
                start: 0x100,
                is_12bit: false,
                loop_start: 0,
                length: 64,
                lfo_vib: 0,
                ar: 15,
                d1r: 0,
                dl: 0,
                d2r: 0,
                rc: 0,
                rr: 15,
                am: 0,
            },
        );
        for i in 0..64 {
            let v = ((i as f64) * core::f64::consts::TAU / 64.0).sin() * 100.0;
            rom[0x100 + i] = (v.round() as i8) as u8;
        }

        // Oct = 0, FNS = 0 -> 2^(0 - 1) = 0.5x -> 44100 * 0.5 / 64 = 344.53 Hz.
        let mut pcm = MultiPcm::new();
        write_reg(&mut pcm, 0, 0, 0x00);
        write_reg(&mut pcm, 0, 1, 0);
        write_reg(&mut pcm, 0, 2, 0x00);
        write_reg(&mut pcm, 0, 3, 0x00);
        write_reg(&mut pcm, 0, 5, 0x01);
        write_reg(&mut pcm, 0, 4, 0x80);

        let samples: Vec<i16> = (0..4096).map(|_| pcm.step_sample(&rom).0).collect();
        let mut crossings = Vec::new();
        for i in 128..samples.len() {
            if samples[i - 1] <= 0 && samples[i] > 0 {
                let frac = f64::from(-samples[i - 1])
                    / f64::from(i32::from(samples[i]) - i32::from(samples[i - 1]));
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(crossings.len() >= 10);
        let measured = ((crossings.len() - 1) as f64) * NATIVE_SAMPLE_RATE
            / (crossings.last().unwrap() - crossings[0]);
        let expected = NATIVE_SAMPLE_RATE * 0.5 / 64.0;
        assert!(
            (measured - expected).abs() / expected < 0.01,
            "measured {measured:.2} Hz, expected {expected:.2} Hz"
        );
    }

    #[test]
    fn state_roundtrip_is_bit_exact() {
        let mut rom = vec![0u8; 0x400];
        write_header(
            &mut rom,
            0,
            HeaderCfg {
                start: 0x100,
                is_12bit: false,
                loop_start: 0,
                length: 64,
                lfo_vib: 0x34,
                ar: 12,
                d1r: 4,
                dl: 4,
                d2r: 2,
                rc: 0,
                rr: 8,
                am: 3,
            },
        );
        for i in 0..64 {
            rom[0x100 + i] = ((i as i8).wrapping_mul(3)) as u8;
        }
        let mut pcm = MultiPcm::new();
        pcm.write_bank(0, 0);
        write_reg(&mut pcm, 2, 0, 0x20);
        write_reg(&mut pcm, 2, 1, 0);
        write_reg(&mut pcm, 2, 2, 0x40);
        write_reg(&mut pcm, 2, 3, 0x02);
        write_reg(&mut pcm, 2, 5, 0x10);
        write_reg(&mut pcm, 2, 4, 0x80);
        for _ in 0..25 {
            pcm.step_sample(&rom);
        }

        let mut io = StateIo::save();
        pcm.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = MultiPcm::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());

        for i in 0..32 {
            assert_eq!(pcm.step_sample(&rom), restored.step_sample(&rom), "sample {i}");
        }
    }

    #[test]
    fn tl_interpolation_damp_release_lfo_and_empty_rom_safety() {
        let mut rom = vec![0u8; 0x200];
        write_header(
            &mut rom,
            0,
            HeaderCfg {
                start: 0x100,
                is_12bit: false,
                loop_start: 0,
                length: 64,
                lfo_vib: 0x38, // Fast LFO + vibrato
                ar: 15,
                d1r: 0,
                dl: 0,
                d2r: 0,
                rc: 0,
                rr: 1, // Very slow normal release
                am: 6, // Strong AM tremolo
            },
        );
        for b in &mut rom[0x100..0x140] {
            *b = 100u8;
        }

        let mut pcm = MultiPcm::new();
        write_reg(&mut pcm, 0, 0, 0x00);
        write_reg(&mut pcm, 0, 1, 0);
        write_reg(&mut pcm, 0, 5, 0xFE); // TL = 0x7F (quiet), interp enabled (bit 0 = 0)
        write_reg(&mut pcm, 0, 4, 0x80); // Key On
        pcm.step_sample(&rom);
        // Ramp TL smoothly to 0 (loudest) with interp enabled.
        write_reg(&mut pcm, 0, 5, 0x00);
        let first = pcm.step_sample(&rom).0;
        for _ in 0..300 {
            pcm.step_sample(&rom);
        }
        let ramped = pcm.step_sample(&rom).0;
        assert!(
            ramped > first,
            "expected TL interpolation ramp-up: first={first}, ramped={ramped}"
        );

        // Key-off with DAMP bit 6 set silences quickly despite slow RR=1.
        write_reg(&mut pcm, 0, 4, 0x40);
        for _ in 0..300 {
            pcm.step_sample(&rom);
        }
        assert_eq!(pcm.active_channel_mask(), 0);

        // Empty ROM never panics and outputs silence.
        write_reg(&mut pcm, 1, 1, 0);
        write_reg(&mut pcm, 1, 4, 0x80);
        assert_eq!(pcm.step_sample(&[]), (0, 0));
    }

    #[test]
    fn decay_takes_the_opl4_time() {
        // Rate 32 (D2R 8, no rate correction) ticks every 16 samples at half a unit a tick:
        // 1023 units in 32,720 samples, 0.742 s (the first tick is at sample 16).
        let mut ch = Channel {
            env_state: EnvState::Decay2,
            d2r: 8,
            rc: 15,
            playing: true,
            env_level: 0,
            ..Channel::default()
        };
        let mut samples = 0u32;
        while ch.env_state != EnvState::Off {
            samples += 1;
            ch.step_envelope(samples);
        }
        assert_eq!(samples, 32_720);
    }
}
