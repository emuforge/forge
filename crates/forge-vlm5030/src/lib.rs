//! Sanyo VLM5030 10-pole LPC (Linear Predictive Coding) speech synthesizer.
//!
//! Used in arcade hardware including Konami *Track & Field*, *Yie Ar Kung-Fu*, *Nemesis* /
//! *Gradius*, *Jail Break*, and Nintendo *Punch-Out!!*.
//!
//! Features:
//! - Hardware speech ROM bitstream parser supporting:
//!   - 48-bit (6-byte) voiced/unvoiced LPC speech frames (`bit 0 = 0`, 5-bit pitch, 5-bit energy,
//!     and 10 PARCOR reflection coefficients `K1..K10` with `6, 5, 4, 4, 3, 3, 3, 3, 3, 3` bits);
//!   - 8-bit silence frames (`bits 1..0 = 01`, encoding `2, 4, 6, or 8` silent frames);
//!   - 8-bit end-of-speech stop frames (`bits 1..0 = 11`, `0x03`);
//! - Clean-room PARCOR/LPC-10 quantization tables (logarithmic energy, voiced pitch periods,
//!   Log-Area-Ratio spaced `K1..K2` and linear `K3..K10` reflection coefficients strictly inside
//!   the unit circle `|k_i| < 1`);
//! - Phase-dispersed glottal chirp excitation for voiced speech and 16-bit maximal-length LFSR
//!   noise excitation for unvoiced speech;
//! - 10-pole all-pole two-multiplier lattice filter in pure fixed-point integer arithmetic
//!   (mathematically Schur-Cohn stable, zero NaNs, zero clipping blowups);
//! - Frame-to-frame parameter interpolation every 20 samples (`2.5 ms`) across 160-sample
//!   (`20 ms`) frames at the native `clock / 440` sample rate (`8,135.33 Hz` at `3.579545 MHz`);
//! - Hardware control pins: `D0..D7` data latch, `RST` (reset), `ST` (start pulse), `VCU`
//!   (voice control unit / direct address select), and `BSY` (busy status output);
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`VLM5` v1).
//!
//! Sources (facts only): Sanyo *VLM5030 Speech Synthesis LSI Datasheet*, VLM5030 bitstream frame
//! format documentation, and Markel & Gray *Linear Prediction of Speech* (PARCOR lattice theory).

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful, state_enum};

/// Standard master input clock frequency in Hz (`3.579545 MHz` NTSC colorburst).
pub const DEFAULT_CLOCK_HZ: u32 = 3_579_545;

/// Hardware master clocks per native audio sample (`5 PWM cycles * 88 clocks = 440`, yielding
/// `8,135.33 Hz` at `3.579545 MHz`).
pub const CLOCKS_PER_SAMPLE: u32 = 440;

/// Number of native samples per parameter interpolation step (`20` samples ~ `2.46 ms`).
pub const SAMPLES_PER_INTERP: u8 = 20;

/// Number of interpolation steps per speech frame (`8 * 20 = 160` samples ~ `19.67 ms`).
pub const INTERP_STEPS_PER_FRAME: u8 = 8;

/// Total native samples per speech frame (`160` samples).
pub const SAMPLES_PER_FRAME: u32 = (SAMPLES_PER_INTERP as u32) * (INTERP_STEPS_PER_FRAME as u32);

/// Number of reflection coefficients (poles) in the VLM5030 LPC lattice filter.
pub const NUM_POLES: usize = 10;

/// 8-bit end-of-speech stop frame marker (`0000_0011`).
pub const STOP_FRAME: u8 = 0x03;

/// Reflection coefficient indices that decode to `0` across all 10 stages (flat pass-through
/// filter).
pub const FLAT_K_INDICES: [u8; NUM_POLES] = [32, 16, 8, 8, 4, 4, 4, 4, 4, 4];

/// Initial non-zero seed for the 16-bit maximal-length Galois LFSR noise generator.
const LFSR_SEED: u16 = 0xACE1;

/// Maximal-length 16-bit Galois LFSR feedback polynomial (`x^16 + x^14 + x^13 + x^11 + 1`).
const LFSR_TAPS: u16 = 0xB400;

/// Internal fixed-point headroom clamp for lattice delay stages (prevents integer overflow even
/// under maximally resonant synthetic coefficient sequences).
const LATTICE_CLAMP: i64 = 1_048_576;

/// 32-entry logarithmic RMS excitation energy table (`0` = silent, `1..=31` spanning ~36 dB up to
/// `255`).
pub const ENERGY_TABLE: [i32; 32] = [
    0, 4, 5, 6, 7, 8, 9, 11, 13, 15, 17, 20, 23, 27, 31, 36, 42, 49, 57, 66, 76, 88, 102, 118, 136,
    157, 181, 208, 224, 236, 246, 255,
];

/// 32-entry voiced pitch period table in native samples (`0` = unvoiced LFSR noise, `1..=31` =
/// voiced periods from `24` samples / `338.97 Hz` down to `144` samples / `56.50 Hz` at
/// `8,135.33 Hz`).
pub const PITCH_TABLE: [u16; 32] = [
    0, 24, 28, 32, 36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80, 84, 88, 92, 96, 100, 104, 108,
    112, 116, 120, 124, 128, 132, 136, 140, 144,
];

/// 24-sample zero-mean phase-dispersed glottal chirp excitation table for voiced frames.
///
/// Length `24` fits completely inside every voiced pitch period (`PITCH_TABLE[1..=31] >= 24`) so
/// every pitch cycle contains a complete, unclipped excitation pulse.
pub const CHIRP_TABLE: [i16; 24] = [
    0, 44, 96, 118, 86, 12, -74, -116, -84, 6, 88, 102, 42, -48, -96, -68, 10, 72, 64, 4, -52, -58,
    -18, 10,
];

/// 64-entry (6-bit) Q9 reflection coefficient table for `K1` (`-496..=+496`, strictly `|k| < 1`).
///
/// Spaced via Log-Area-Ratio (`tanh`) compression for finer formant resolution near `+-1.0`,
/// with `K1_TABLE[32] == 0`.
pub const K1_TABLE: [i16; 64] = [
    -496, -493, -490, -486, -482, -478, -473, -467, -461, -454, -446, -438, -429, -419, -408, -396,
    -383, -369, -354, -337, -319, -300, -279, -257, -233, -208, -182, -154, -125, -95, -64, -32, 0,
    32, 64, 95, 125, 154, 182, 208, 233, 257, 279, 300, 319, 337, 354, 369, 383, 396, 408, 419,
    429, 438, 446, 454, 461, 467, 473, 478, 482, 486, 490, 496,
];

/// 32-entry (5-bit) Q9 reflection coefficient table for `K2` (`-486..=+486`, strictly `|k| < 1`),
/// with `K2_TABLE[16] == 0`.
pub const K2_TABLE: [i16; 32] = [
    -486, -478, -468, -456, -442, -425, -405, -382, -355, -324, -289, -250, -206, -159, -108, -55,
    0, 55, 108, 159, 206, 250, 289, 324, 355, 382, 405, 425, 442, 456, 468, 486,
];

/// 16-entry (4-bit) Q9 reflection coefficient table for `K3` and `K4` (`-448..=+448`), with index
/// `8 == 0`.
pub const K3_K4_TABLE: [i16; 16] =
    [-448, -392, -336, -280, -224, -168, -112, -56, 0, 56, 112, 168, 224, 280, 336, 448];

/// 8-entry (3-bit) Q9 reflection coefficient table for `K5..K10` (`-384..=+384`), with index
/// `4 == 0`.
pub const K5_K10_TABLE: [i16; 8] = [-384, -288, -192, -96, 0, 96, 192, 384];

/// Decoded VLM5030 bitstream frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Frame {
    /// End-of-speech stop frame (`0x03`, 1 byte).
    Stop,
    /// Silence frame (`xxxxSS01`, 1 byte) specifying `2, 4, 6, or 8` silent frame periods.
    Silence {
        /// Number of consecutive 160-sample silent frames (`2, 4, 6, or 8`).
        frames: u8,
    },
    /// 48-bit (6-byte) active LPC speech frame.
    Speech {
        /// 5-bit pitch index (`0` = unvoiced, `1..=31` = voiced period).
        pitch_idx: u8,
        /// 5-bit energy index (`0` = silent, `1..=31` = energy level).
        energy_idx: u8,
        /// Raw quantized reflection coefficient indices `[K1..K10]`.
        k_idx: [u8; NUM_POLES],
    },
}

/// Decodes one VLM5030 frame from the front of `bytes`, returning `(frame, bytes_consumed)`.
///
/// Returns `None` if `bytes` is empty or has fewer than 6 bytes for a 48-bit speech frame.
#[must_use]
pub fn decode_frame(bytes: &[u8]) -> Option<(Frame, usize)> {
    let b0 = *bytes.first()?;
    match b0 & 0x03 {
        0x03 => Some((Frame::Stop, 1)),
        0x01 => {
            let ss = (b0 >> 2) & 0x03;
            let frames = (ss + 1) * 2;
            Some((Frame::Silence { frames }, 1))
        }
        _ => {
            if bytes.len() < 6 {
                return None;
            }
            let word = u64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], 0, 0,
            ]);
            let pitch_idx = ((word >> 1) & 0x1F) as u8;
            let energy_idx = ((word >> 6) & 0x1F) as u8;
            let k_idx = [
                ((word >> 42) & 0x3F) as u8, // K1 (6 bits)
                ((word >> 37) & 0x1F) as u8, // K2 (5 bits)
                ((word >> 33) & 0x0F) as u8, // K3 (4 bits)
                ((word >> 29) & 0x0F) as u8, // K4 (4 bits)
                ((word >> 26) & 0x07) as u8, // K5 (3 bits)
                ((word >> 23) & 0x07) as u8, // K6 (3 bits)
                ((word >> 20) & 0x07) as u8, // K7 (3 bits)
                ((word >> 17) & 0x07) as u8, // K8 (3 bits)
                ((word >> 14) & 0x07) as u8, // K9 (3 bits)
                ((word >> 11) & 0x07) as u8, // K10 (3 bits)
            ];
            Some((Frame::Speech { pitch_idx, energy_idx, k_idx }, 6))
        }
    }
}

/// Encodes a 48-bit (6-byte) VLM5030 speech frame from `pitch_idx` (`0..=31`), `energy_idx`
/// (`0..=31`), and reflection coefficient indices `k_idx` (`K1..K10`).
#[must_use]
pub const fn encode_speech_frame(pitch_idx: u8, energy_idx: u8, k_idx: [u8; NUM_POLES]) -> [u8; 6] {
    let mut word: u64 = 0; // bit 0 = 0 (speech frame)
    word |= ((pitch_idx & 0x1F) as u64) << 1;
    word |= ((energy_idx & 0x1F) as u64) << 6;
    word |= ((k_idx[9] & 0x07) as u64) << 11;
    word |= ((k_idx[8] & 0x07) as u64) << 14;
    word |= ((k_idx[7] & 0x07) as u64) << 17;
    word |= ((k_idx[6] & 0x07) as u64) << 20;
    word |= ((k_idx[5] & 0x07) as u64) << 23;
    word |= ((k_idx[4] & 0x07) as u64) << 26;
    word |= ((k_idx[3] & 0x0F) as u64) << 29;
    word |= ((k_idx[2] & 0x0F) as u64) << 33;
    word |= ((k_idx[1] & 0x1F) as u64) << 37;
    word |= ((k_idx[0] & 0x3F) as u64) << 42;
    let le = word.to_le_bytes();
    [le[0], le[1], le[2], le[3], le[4], le[5]]
}

/// Encodes an 8-bit VLM5030 silence frame (`2, 4, 6, or 8` frames; clamped to the nearest valid
/// hardware duration).
#[must_use]
pub const fn encode_silence_frame(frames: u8) -> u8 {
    let ss = if frames <= 2 {
        0
    } else if frames <= 4 {
        1
    } else if frames <= 6 {
        2
    } else {
        3
    };
    (ss << 2) | 0x01
}

/// Maps raw reflection coefficient indices `[K1..K10]` to Q9 fixed-point values (`-512..=+511`).
#[must_use]
pub const fn decode_k_coefficients(k_idx: [u8; NUM_POLES]) -> [i16; NUM_POLES] {
    [
        K1_TABLE[(k_idx[0] & 0x3F) as usize],
        K2_TABLE[(k_idx[1] & 0x1F) as usize],
        K3_K4_TABLE[(k_idx[2] & 0x0F) as usize],
        K3_K4_TABLE[(k_idx[3] & 0x0F) as usize],
        K5_K10_TABLE[(k_idx[4] & 0x07) as usize],
        K5_K10_TABLE[(k_idx[5] & 0x07) as usize],
        K5_K10_TABLE[(k_idx[6] & 0x07) as usize],
        K5_K10_TABLE[(k_idx[7] & 0x07) as usize],
        K5_K10_TABLE[(k_idx[8] & 0x07) as usize],
        K5_K10_TABLE[(k_idx[9] & 0x07) as usize],
    ]
}

/// Looks up the 16-bit big-endian phrase start address at `phrase * 2` in `rom`.
#[must_use]
pub fn lookup_phrase_address(rom: &[u8], phrase: u8) -> Option<u16> {
    let off = usize::from(phrase) * 2;
    let hi = *rom.get(off)?;
    let lo = *rom.get(off + 1)?;
    let addr = u16::from_be_bytes([hi, lo]);
    if usize::from(addr) < rom.len() { Some(addr) } else { None }
}

/// Internal playback state of the Sanyo VLM5030.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlayState {
    /// Idle (`BSY = false`), emitting silence.
    #[default]
    Idle,
    /// `ST` rising edge latched the start address (`BSY = true`); waiting for `ST` to return low.
    WaitStartLow,
    /// Actively decoding and synthesizing LPC frames (`BSY = true`).
    Speaking,
}

state_enum!(PlayState { Idle, WaitStartLow, Speaking });

/// Sanyo VLM5030 10-pole LPC speech synthesizer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vlm5030 {
    /// Master input clock frequency in Hz (default `3,579,545 Hz`).
    pub clock_hz: u32,
    /// Current playback state.
    pub state: PlayState,
    /// `RST` reset pin (`true` = held in reset).
    pub rst_pin: bool,
    /// `ST` start pulse pin.
    pub st_pin: bool,
    /// `VCU` voice control unit pin (`false` = phrase table lookup, `true` = direct ROM address).
    pub vcu_pin: bool,
    /// Parallel 8-bit `D0..D7` data bus latch.
    pub data_latch: u8,
    /// Direct 16-bit start address used when `VCU` is high.
    pub vcu_addr: u16,
    /// Current 16-bit speech ROM byte cursor.
    pub rom_addr: u16,
    /// Current interpolation step within the active 160-sample frame (`0..8`).
    interp_step: u8,
    /// Sample counter within the current 20-sample interpolation step (`0..20`).
    sample_in_step: u8,
    /// Remaining silent frames from an 8-bit silence command (`0` during active speech frames).
    silence_frames: u8,
    /// Previous frame's energy level.
    old_energy: i32,
    /// Target frame's energy level.
    new_energy: i32,
    /// Interpolated current energy level.
    cur_energy: i32,
    /// Previous frame's pitch period (`0` = unvoiced).
    old_pitch: u16,
    /// Target frame's pitch period (`0` = unvoiced).
    new_pitch: u16,
    /// Interpolated current pitch period (`0` = unvoiced).
    cur_pitch: u16,
    /// Previous frame's 10 Q9 reflection coefficients.
    old_k: [i16; NUM_POLES],
    /// Target frame's 10 Q9 reflection coefficients.
    new_k: [i16; NUM_POLES],
    /// Interpolated current 10 Q9 reflection coefficients.
    cur_k: [i16; NUM_POLES],
    /// Sample counter within the active voiced pitch period.
    pitch_count: u16,
    /// 16-bit maximal-length Galois LFSR state for unvoiced excitation.
    lfsr: u16,
    /// 10-pole lattice filter backward delay line (`u[0..11]`).
    u: [i32; NUM_POLES + 1],
    /// Fractional accumulator for resampling native `clock / 440` samples to host output rate.
    tick_accum: u64,
    /// Most recently generated mono sample.
    last_sample: i16,
}

impl Default for Vlm5030 {
    fn default() -> Self {
        Self::new(DEFAULT_CLOCK_HZ)
    }
}

impl Vlm5030 {
    /// Creates a freshly reset VLM5030 clocked at `clock_hz`.
    #[must_use]
    pub const fn new(clock_hz: u32) -> Self {
        Self {
            clock_hz,
            state: PlayState::Idle,
            rst_pin: false,
            st_pin: false,
            vcu_pin: false,
            data_latch: 0,
            vcu_addr: 0,
            rom_addr: 0,
            interp_step: 0,
            sample_in_step: 0,
            silence_frames: 0,
            old_energy: 0,
            new_energy: 0,
            cur_energy: 0,
            old_pitch: 0,
            new_pitch: 0,
            cur_pitch: 0,
            old_k: [0; NUM_POLES],
            new_k: [0; NUM_POLES],
            cur_k: [0; NUM_POLES],
            pitch_count: 0,
            lfsr: LFSR_SEED,
            u: [0; NUM_POLES + 1],
            tick_accum: 0,
            last_sample: 0,
        }
    }

    /// Resets internal speech playback state, lattice filter memory, and accumulators while
    /// preserving `clock_hz` and external pin latches.
    pub fn reset(&mut self) {
        self.state = PlayState::Idle;
        self.rom_addr = 0;
        self.interp_step = 0;
        self.sample_in_step = 0;
        self.silence_frames = 0;
        self.old_energy = 0;
        self.new_energy = 0;
        self.cur_energy = 0;
        self.old_pitch = 0;
        self.new_pitch = 0;
        self.cur_pitch = 0;
        self.old_k = [0; NUM_POLES];
        self.new_k = [0; NUM_POLES];
        self.cur_k = [0; NUM_POLES];
        self.pitch_count = 0;
        self.lfsr = LFSR_SEED;
        self.u = [0; NUM_POLES + 1];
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

    /// Returns the exact native sample rate in Hz (`clock_hz / 440`, `8,135.33 Hz` at 3.579545 MHz).
    #[inline]
    #[must_use]
    pub fn native_sample_rate_hz(&self) -> f64 {
        f64::from(self.clock_hz) / f64::from(CLOCKS_PER_SAMPLE)
    }

    /// Returns the expected voiced pitch frequency in Hz for a given `pitch_idx` (`1..=31`).
    /// Returns `0.0` for `pitch_idx == 0` (unvoiced).
    #[must_use]
    pub fn pitch_frequency_hz(&self, pitch_idx: u8) -> f64 {
        let period = PITCH_TABLE[usize::from(pitch_idx & 0x1F)];
        if period == 0 { 0.0 } else { self.native_sample_rate_hz() / f64::from(period) }
    }

    /// Writes a byte onto the parallel `D0..D7` data bus latch.
    pub fn write_data(&mut self, data: u8) {
        self.data_latch = data;
    }

    /// Sets the `VCU` (Voice Control Unit) pin.
    ///
    /// When `false`, `ST` looks up the 16-bit phrase address at `rom[data_latch * 2..+2]`.
    /// When `true`, `ST` starts directly at `vcu_addr`.
    pub fn set_vcu(&mut self, active: bool) {
        self.vcu_pin = active;
    }

    /// Sets the direct 16-bit speech ROM start address used when `VCU` is high.
    pub fn set_vcu_addr(&mut self, addr: u16) {
        self.vcu_addr = addr;
    }

    /// Sets the active-high `RST` (reset) pin.
    ///
    /// Asserting `RST = true` immediately stops synthesis and clears `BSY`.
    pub fn set_rst(&mut self, active: bool) {
        self.rst_pin = active;
        if active {
            self.reset();
        }
    }

    /// Sets the `ST` (start) control pin.
    ///
    /// - Rising edge (`false -> true`, while `!rst_pin`): latches the phrase start address from
    ///   `rom` (via pointer table if `!vcu_pin`, or `vcu_addr` if `vcu_pin`) and asserts
    ///   `BSY = true`.
    /// - Falling edge (`true -> false`, while `!rst_pin`): fetches the initial LPC frame and
    ///   begins speech synthesis (`BSY = true` until a stop frame is reached).
    pub fn set_st(&mut self, active: bool, rom: &[u8]) {
        let prev = self.st_pin;
        self.st_pin = active;
        if self.rst_pin {
            return;
        }
        if active && !prev {
            let start_addr = if self.vcu_pin {
                if usize::from(self.vcu_addr) < rom.len() { Some(self.vcu_addr) } else { None }
            } else {
                lookup_phrase_address(rom, self.data_latch)
            };
            if let Some(addr) = start_addr {
                self.reset_synth_core();
                self.rom_addr = addr;
                self.state = PlayState::WaitStartLow;
            } else {
                self.state = PlayState::Idle;
            }
        } else if !active && prev && self.state == PlayState::WaitStartLow {
            self.state = PlayState::Speaking;
            self.fetch_next_frame(rom);
        }
    }

    /// Convenience helper pulsing `ST` high then low with the current `data_latch` / `VCU` state.
    pub fn pulse_st(&mut self, rom: &[u8]) -> bool {
        self.set_st(true, rom);
        self.set_st(false, rom);
        self.bsy()
    }

    /// Convenience helper latching `phrase` onto `D0..D7` (with `VCU = false`) and pulsing `ST`.
    ///
    /// Returns `true` if the phrase started speaking (`BSY = true`).
    pub fn start_phrase(&mut self, phrase: u8, rom: &[u8]) -> bool {
        if self.rst_pin {
            return false;
        }
        self.vcu_pin = false;
        self.data_latch = phrase;
        self.pulse_st(rom)
    }

    /// Returns the hardware `BSY` (busy) output pin (`true` while starting or speaking).
    #[inline]
    #[must_use]
    pub const fn bsy(&self) -> bool {
        !self.rst_pin && !matches!(self.state, PlayState::Idle)
    }

    /// Returns the most recently generated signed 16-bit mono sample.
    #[inline]
    #[must_use]
    pub const fn output(&self) -> i16 {
        self.last_sample
    }

    /// Returns the currently active interpolated pitch period (`0` = unvoiced).
    #[inline]
    #[must_use]
    pub const fn current_pitch(&self) -> u16 {
        self.cur_pitch
    }

    /// Returns the currently active interpolated excitation energy (`0..=255`).
    #[inline]
    #[must_use]
    pub const fn current_energy(&self) -> i32 {
        self.cur_energy
    }

    /// Returns the currently active interpolated 10 Q9 reflection coefficients.
    #[inline]
    #[must_use]
    pub const fn current_k(&self) -> &[i16; NUM_POLES] {
        &self.cur_k
    }

    fn reset_synth_core(&mut self) {
        self.interp_step = 0;
        self.sample_in_step = 0;
        self.silence_frames = 0;
        self.old_energy = 0;
        self.new_energy = 0;
        self.cur_energy = 0;
        self.old_pitch = 0;
        self.new_pitch = 0;
        self.cur_pitch = 0;
        self.old_k = [0; NUM_POLES];
        self.new_k = [0; NUM_POLES];
        self.cur_k = [0; NUM_POLES];
        self.pitch_count = 0;
        self.lfsr = LFSR_SEED;
        self.u = [0; NUM_POLES + 1];
    }

    fn stop_to_idle(&mut self) {
        self.state = PlayState::Idle;
        self.silence_frames = 0;
        self.old_energy = 0;
        self.new_energy = 0;
        self.cur_energy = 0;
        self.old_pitch = 0;
        self.new_pitch = 0;
        self.cur_pitch = 0;
        self.old_k = [0; NUM_POLES];
        self.new_k = [0; NUM_POLES];
        self.cur_k = [0; NUM_POLES];
        self.u = [0; NUM_POLES + 1];
    }

    /// Advances to the next LPC frame (or next silent frame within a multi-frame silence command).
    fn fetch_next_frame(&mut self, rom: &[u8]) {
        self.interp_step = 0;
        self.sample_in_step = 0;

        if self.silence_frames > 0 {
            self.silence_frames -= 1;
            self.old_energy = self.new_energy;
            self.new_energy = 0;
            self.old_pitch = self.new_pitch;
            self.new_pitch = 0;
            self.old_k = self.new_k;
            self.new_k = [0; NUM_POLES];
            self.update_interpolated_params();
            return;
        }

        let start = usize::from(self.rom_addr);
        let Some((frame, consumed)) = rom.get(start..).and_then(decode_frame) else {
            self.stop_to_idle();
            return;
        };
        self.rom_addr = self.rom_addr.wrapping_add(consumed as u16);

        match frame {
            Frame::Stop => {
                self.stop_to_idle();
            }
            Frame::Silence { frames } => {
                // Consume the first silent frame now and queue the remaining (frames - 1).
                self.silence_frames = frames.saturating_sub(1);
                self.old_energy = self.new_energy;
                self.new_energy = 0;
                self.old_pitch = self.new_pitch;
                self.new_pitch = 0;
                self.old_k = self.new_k;
                self.new_k = [0; NUM_POLES];
                self.update_interpolated_params();
            }
            Frame::Speech { pitch_idx, energy_idx, k_idx } => {
                let prev_energy = self.new_energy;
                let prev_pitch = self.new_pitch;
                self.old_energy = prev_energy;
                self.old_pitch = prev_pitch;
                self.old_k = self.new_k;

                self.new_energy = ENERGY_TABLE[usize::from(energy_idx & 0x1F)];
                self.new_pitch = PITCH_TABLE[usize::from(pitch_idx & 0x1F)];
                self.new_k = decode_k_coefficients(k_idx);

                // When emerging from silence or crossing the voiced/unvoiced boundary, align
                // pitch and vocal-tract coefficients immediately to avoid sweeping pitch through
                // zero or smearing stale formants.
                if prev_energy == 0 || (prev_pitch == 0) != (self.new_pitch == 0) {
                    self.old_pitch = self.new_pitch;
                    if prev_energy == 0 {
                        self.old_k = self.new_k;
                    }
                }
                self.update_interpolated_params();
            }
        }
    }

    /// Computes interpolated `(cur_energy, cur_pitch, cur_k)` for the current `interp_step`.
    ///
    /// Hardware updates parameters every 20 samples (`2.5 ms`), ramping smoothly from `old` to
    /// `new` across the first 4 interpolation sub-steps and holding `new` across steps `4..8`.
    fn update_interpolated_params(&mut self) {
        let weight = i32::from((self.interp_step + 1).min(4)); // 1..=4 over 4
        if weight >= 4 {
            self.cur_energy = self.new_energy;
            self.cur_pitch = self.new_pitch;
            self.cur_k = self.new_k;
            return;
        }
        self.cur_energy = self.old_energy + ((self.new_energy - self.old_energy) * weight) / 4;
        if self.old_pitch == 0 || self.new_pitch == 0 {
            self.cur_pitch = self.new_pitch;
        } else {
            let p_old = i32::from(self.old_pitch);
            let p_new = i32::from(self.new_pitch);
            self.cur_pitch = (p_old + ((p_new - p_old) * weight) / 4).max(1) as u16;
        }
        for i in 0..NUM_POLES {
            let k_old = i32::from(self.old_k[i]);
            let k_new = i32::from(self.new_k[i]);
            self.cur_k[i] = (k_old + ((k_new - k_old) * weight) / 4) as i16;
        }
    }

    /// Advances the 16-bit maximal-length Galois LFSR and returns a zero-mean bipolar noise bit.
    #[inline]
    fn next_noise_excitation(&mut self) -> i32 {
        let lsb = self.lfsr & 1;
        self.lfsr >>= 1;
        if lsb != 0 {
            self.lfsr ^= LFSR_TAPS;
        }
        if self.lfsr == 0 {
            self.lfsr = LFSR_SEED;
        }
        if lsb != 0 { 48 } else { -48 }
    }

    /// Runs one native sample period (`440` master clocks, `8,135.33 Hz` at `3.579545 MHz`) and
    /// returns the synthesized signed 16-bit sample.
    pub fn step_sample(&mut self, rom: &[u8]) -> i16 {
        if self.rst_pin || self.state != PlayState::Speaking {
            self.last_sample = 0;
            return 0;
        }

        // Generate voiced chirp or unvoiced LFSR excitation.
        let exc = if self.cur_energy == 0 {
            0
        } else if self.cur_pitch > 0 {
            let idx = usize::from(self.pitch_count);
            let chirp = if idx < CHIRP_TABLE.len() { i32::from(CHIRP_TABLE[idx]) } else { 0 };
            self.pitch_count += 1;
            if self.pitch_count >= self.cur_pitch {
                self.pitch_count = 0;
            }
            (chirp * self.cur_energy) >> 6
        } else {
            let noise = self.next_noise_excitation();
            (noise * self.cur_energy) >> 6
        };

        // 10-pole all-pole two-multiplier PARCOR lattice filter (Q9 fixed-point).
        let mut y = i64::from(exc);
        for i in (0..NUM_POLES).rev() {
            let k = i64::from(self.cur_k[i]);
            let ui = i64::from(self.u[i]);
            y -= (k * ui) >> 9;
            let next_u = ui + ((k * y) >> 9);
            self.u[i + 1] = next_u.clamp(-LATTICE_CLAMP, LATTICE_CLAMP) as i32;
        }
        let y_clamped = y.clamp(-LATTICE_CLAMP, LATTICE_CLAMP) as i32;
        self.u[0] = y_clamped;

        let out =
            (i64::from(y_clamped) << 5).clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
        self.last_sample = out;

        // Advance sample / interpolation / frame counters.
        self.sample_in_step += 1;
        if self.sample_in_step >= SAMPLES_PER_INTERP {
            self.sample_in_step = 0;
            self.interp_step += 1;
            if self.interp_step >= INTERP_STEPS_PER_FRAME {
                self.fetch_next_frame(rom);
            } else {
                self.update_interpolated_params();
            }
        }

        out
    }

    /// Advances the VLM5030 by one host output sample period at `output_rate_hz` using a
    /// fractional clock accumulator over the native `clock_hz / 440` sample rate.
    pub fn step_output_sample(&mut self, rom: &[u8], output_rate_hz: u32) -> i16 {
        if output_rate_hz == 0 || self.clock_hz == 0 {
            return self.last_sample;
        }
        let denom = u64::from(output_rate_hz) * u64::from(CLOCKS_PER_SAMPLE);
        self.tick_accum += u64::from(self.clock_hz);
        let steps = self.tick_accum / denom;
        self.tick_accum %= denom;

        for _ in 0..steps {
            let _ = self.step_sample(rom);
        }
        self.last_sample
    }

    /// Renders `out.len()` native-rate samples (`clock_hz / 440`) into `out`.
    pub fn step_samples(&mut self, rom: &[u8], out: &mut [i16]) {
        for slot in out.iter_mut() {
            *slot = self.step_sample(rom);
        }
    }

    /// Renders `out.len()` host-rate samples at `output_rate_hz` into `out`.
    pub fn step_output_samples(&mut self, rom: &[u8], output_rate_hz: u32, out: &mut [i16]) {
        for slot in out.iter_mut() {
            *slot = self.step_output_sample(rom, output_rate_hz);
        }
    }
}

impl Stateful for Vlm5030 {
    /// Section `VLM5`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"VLM5", 1, |io, _| {
            self.clock_hz.state(io);
            self.state.state(io);
            self.rst_pin.state(io);
            self.st_pin.state(io);
            self.vcu_pin.state(io);
            self.data_latch.state(io);
            self.vcu_addr.state(io);
            self.rom_addr.state(io);
            self.interp_step.state(io);
            self.sample_in_step.state(io);
            self.silence_frames.state(io);
            self.old_energy.state(io);
            self.new_energy.state(io);
            self.cur_energy.state(io);
            self.old_pitch.state(io);
            self.new_pitch.state(io);
            self.cur_pitch.state(io);
            for k in &mut self.old_k {
                k.state(io);
            }
            for k in &mut self.new_k {
                k.state(io);
            }
            for k in &mut self.cur_k {
                k.state(io);
            }
            self.pitch_count.state(io);
            self.lfsr.state(io);
            for u in &mut self.u {
                u.state(io);
            }
            self.tick_accum.state(io);
            self.last_sample.state(io);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a minimal speech ROM with phrase 0 pointing to `phrase_bytes` at offset `0x0010`.
    fn build_phrase_rom(phrase_bytes: &[u8]) -> Vec<u8> {
        let mut rom = vec![0u8; 0x10 + phrase_bytes.len()];
        // Phrase 0 pointer at 0x0000..0x0002 (big-endian 0x0010).
        rom[0] = 0x00;
        rom[1] = 0x10;
        rom[0x10..].copy_from_slice(phrase_bytes);
        rom
    }

    #[test]
    fn frame_codec_roundtrips_speech_silence_and_stop() {
        let k_in = [55, 29, 14, 2, 7, 1, 6, 3, 5, 0];
        let encoded = encode_speech_frame(19, 27, k_in);
        let (frame, consumed) = decode_frame(&encoded).expect("valid speech frame");
        assert_eq!(consumed, 6);
        assert_eq!(frame, Frame::Speech { pitch_idx: 19, energy_idx: 27, k_idx: k_in });

        for &dur in &[2u8, 4, 6, 8] {
            let b = encode_silence_frame(dur);
            let (sframe, scons) = decode_frame(&[b]).expect("valid silence frame");
            assert_eq!(scons, 1);
            assert_eq!(sframe, Frame::Silence { frames: dur });
        }

        let (stop, stop_cons) = decode_frame(&[STOP_FRAME]).expect("valid stop frame");
        assert_eq!(stop_cons, 1);
        assert_eq!(stop, Frame::Stop);
    }

    #[test]
    fn voiced_pitch_period_hz_matches_autocorrelation_peak() {
        // Test multiple voiced pitch indices and measure the exact pitch period via normalized
        // autocorrelation over steady-state voiced frames.
        for pitch_idx in [3u8, 10, 20, 28] {
            let expected_period = usize::from(PITCH_TABLE[usize::from(pitch_idx)]);
            let mut stream = Vec::new();
            // 10 steady voiced frames with gentle vowel-like K1/K2 formants so we have 1600
            // native samples (~197 ms) of voiced output.
            let vowel_k = [18, 22, 9, 7, 4, 4, 4, 4, 4, 4];
            let f = encode_speech_frame(pitch_idx, 24, vowel_k);
            for _ in 0..10 {
                stream.extend_from_slice(&f);
            }
            stream.push(STOP_FRAME);
            let rom = build_phrase_rom(&stream);

            let mut chip = Vlm5030::default();
            assert!((chip.native_sample_rate_hz() - (3_579_545.0 / 440.0)).abs() < 1e-6);
            assert!(chip.start_phrase(0, &rom));

            let mut samples = vec![0i16; 1600];
            chip.step_samples(&rom, &mut samples);

            // Analyze steady-state region (skip initial 320 samples of startup ramp).
            let steady = &samples[320..1440];
            let mut best_lag = 0usize;
            let mut best_corr = f64::NEG_INFINITY;
            for lag in 20..=150 {
                let mut dot = 0.0f64;
                for i in 0..(steady.len() - lag) {
                    dot += f64::from(steady[i]) * f64::from(steady[i + lag]);
                }
                if dot > best_corr {
                    best_corr = dot;
                    best_lag = lag;
                }
            }

            assert_eq!(
                best_lag, expected_period,
                "pitch_idx={pitch_idx}: autocorrelation peak at lag {best_lag}, expected {expected_period}"
            );
            let measured_hz = chip.native_sample_rate_hz() / (best_lag as f64);
            let expected_hz = chip.pitch_frequency_hz(pitch_idx);
            assert!((measured_hz - expected_hz).abs() < 1e-6);
        }
    }

    #[test]
    fn unvoiced_noise_energy_scales_with_energy_index_and_is_broadband() {
        let mut rms_levels = Vec::new();
        for energy_idx in [0u8, 10, 20, 31] {
            let mut stream = Vec::new();
            let f = encode_speech_frame(0, energy_idx, FLAT_K_INDICES);
            for _ in 0..4 {
                stream.extend_from_slice(&f);
            }
            stream.push(STOP_FRAME);
            let rom = build_phrase_rom(&stream);

            let mut chip = Vlm5030::default();
            assert!(chip.start_phrase(0, &rom));
            let mut samples = vec![0i16; 640];
            chip.step_samples(&rom, &mut samples);

            let steady = &samples[160..640];
            let mean_sq = steady.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>()
                / (steady.len() as f64);
            let rms = mean_sq.sqrt();
            rms_levels.push(rms);

            if energy_idx > 0 {
                // Unvoiced broadband LFSR noise must have high zero-crossing density (~50% of
                // samples flip sign for white noise) and near-zero DC bias.
                let flips = steady.windows(2).filter(|w| (w[0] >= 0) != (w[1] >= 0)).count();
                let flip_ratio = (flips as f64) / (steady.len() as f64);
                assert!(
                    (0.35..=0.65).contains(&flip_ratio),
                    "energy_idx={energy_idx} unvoiced flip ratio {flip_ratio:.3} not noise-like"
                );
            }
        }

        assert_eq!(rms_levels[0], 0.0);
        assert!(
            rms_levels.windows(2).all(|w| w[1] > w[0] * 1.5),
            "unvoiced RMS should increase monotonically with energy: {rms_levels:?}"
        );
    }

    #[test]
    fn bsy_pin_timing_from_st_pulse_through_speech_silence_and_stop_frame() {
        // Phrase: 2 speech frames (320 samples) + 1 silence frame of 2 frames (320 samples) +
        // 1 speech frame (160 samples) + STOP_FRAME = 5 * 160 = 800 native samples total!
        let mut stream = Vec::new();
        let voiced = encode_speech_frame(12, 22, FLAT_K_INDICES);
        stream.extend_from_slice(&voiced);
        stream.extend_from_slice(&voiced);
        stream.push(encode_silence_frame(2));
        stream.extend_from_slice(&voiced);
        stream.push(STOP_FRAME);
        let rom = build_phrase_rom(&stream);

        let mut chip = Vlm5030::default();
        assert!(!chip.bsy());

        // ST rising edge latches phrase and immediately asserts BSY while waiting for ST low.
        chip.write_data(0);
        chip.set_st(true, &rom);
        assert!(chip.bsy());
        assert_eq!(chip.state, PlayState::WaitStartLow);
        assert_eq!(chip.step_sample(&rom), 0); // silent until ST returns low

        // ST falling edge starts playback.
        chip.set_st(false, &rom);
        assert!(chip.bsy());
        assert_eq!(chip.state, PlayState::Speaking);

        // Exactly 799 samples must keep BSY = true; the 800th sample finishes frame 5, parses
        // STOP_FRAME, and drops BSY = false.
        let mut active_samples = 0usize;
        for sample_idx in 0..799 {
            let _ = chip.step_sample(&rom);
            assert!(chip.bsy(), "BSY dropped early at sample {sample_idx}");
            active_samples += 1;
        }
        let _ = chip.step_sample(&rom);
        active_samples += 1;
        assert_eq!(active_samples, 5 * (SAMPLES_PER_FRAME as usize));
        assert!(!chip.bsy(), "BSY should drop immediately after the stop frame");
        assert_eq!(chip.state, PlayState::Idle);
        assert_eq!(chip.step_sample(&rom), 0);

        // Verify RST pin immediately clears BSY mid-phrase and VCU direct-address start works.
        chip.set_vcu(true);
        chip.set_vcu_addr(0x0010);
        assert!(chip.pulse_st(&rom));
        assert!(chip.bsy());
        for _ in 0..50 {
            let _ = chip.step_sample(&rom);
        }
        chip.set_rst(true);
        assert!(!chip.bsy());
        assert_eq!(chip.step_sample(&rom), 0);
        chip.set_rst(false);
        assert!(!chip.bsy());
    }

    #[test]
    fn lattice_filter_remains_bounded_and_stable_under_extreme_coefficients() {
        // Stress-test every extreme reflection-coefficient boundary (all min, all max, alternating
        // min/max) at maximum energy across voiced and unvoiced frames, then verify decay to 0
        // during silence.
        let extreme_vectors = [
            [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            [63, 31, 15, 15, 7, 7, 7, 7, 7, 7],
            [0, 31, 0, 15, 0, 7, 0, 7, 0, 7],
            [63, 0, 15, 0, 7, 0, 7, 0, 7, 0],
        ];
        // Verify all table entries satisfy |k| < 512 (unit-circle Schur-Cohn stability).
        assert!(K1_TABLE.iter().all(|&k| k.abs() < 512));
        assert!(K2_TABLE.iter().all(|&k| k.abs() < 512));
        assert!(K3_K4_TABLE.iter().all(|&k| k.abs() < 512));
        assert!(K5_K10_TABLE.iter().all(|&k| k.abs() < 512));

        let mut stream = Vec::new();
        for &k in &extreme_vectors {
            stream.extend_from_slice(&encode_speech_frame(5, 31, k));
            stream.extend_from_slice(&encode_speech_frame(0, 31, k));
        }
        // Append 8 silent frames (1280 samples) so the filter must ring down smoothly to 0.
        stream.push(encode_silence_frame(8));
        stream.push(STOP_FRAME);
        let rom = build_phrase_rom(&stream);

        let mut chip = Vlm5030::default();
        assert!(chip.start_phrase(0, &rom));

        let total = 16 * (SAMPLES_PER_FRAME as usize);
        let mut buf = vec![0i16; total];
        chip.step_samples(&rom, &mut buf);

        // Must have produced non-trivial speech energy during extreme frames.
        assert!(buf[..8 * 160].iter().any(|&s| s.abs() > 1000));
        // After 8 silent frames, the stable filter must decay completely to near-zero.
        let tail_peak = buf[total - 64..].iter().map(|&s| s.abs()).max().unwrap_or(0);
        assert!(
            tail_peak <= 2,
            "expected stable filter decay during silence, got tail_peak={tail_peak}"
        );
    }

    #[test]
    fn savestate_roundtrip_matches_bit_for_bit() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&encode_speech_frame(8, 25, [15, 24, 11, 5, 6, 2, 5, 3, 4, 4]));
        stream.extend_from_slice(&encode_speech_frame(14, 29, [48, 9, 4, 12, 2, 6, 3, 5, 4, 3]));
        stream.extend_from_slice(&encode_speech_frame(0, 20, [20, 12, 8, 8, 4, 4, 4, 4, 4, 4]));
        stream.push(STOP_FRAME);
        let rom = build_phrase_rom(&stream);

        let mut original = Vlm5030::default();
        assert!(original.start_phrase(0, &rom));
        for _ in 0..217 {
            let _ = original.step_output_sample(&rom, 44_100);
        }

        let mut save_io = StateIo::save();
        original.state(&mut save_io);
        let bytes = save_io.into_bytes();

        let mut restored = Vlm5030::new(1_000_000);
        let mut load_io = StateIo::load(bytes);
        restored.state(&mut load_io);
        assert!(load_io.failed().is_none());
        assert_eq!(original, restored);

        for _ in 0..1024 {
            assert_eq!(
                original.step_output_sample(&rom, 44_100),
                restored.step_output_sample(&rom, 44_100)
            );
        }
    }
}
