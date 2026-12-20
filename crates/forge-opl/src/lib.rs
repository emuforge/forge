//! Yamaha OPL family audio synthesizer: YM3526 (OPL), YM3812 (OPL2), Y8950 (MSX-AUDIO),
//! and YMF262 (OPL3).
//!
//! Features:
//! - Configurable [`OplVariant`] selecting YM3526 (OPL1), YM3812 (OPL2), Y8950 (MSX-AUDIO), or
//!   YMF262 (OPL3);
//! - 9x 2-operator channels on OPL1/OPL2/Y8950; 18x 2-operator channels with up to 6x 4-operator
//!   pairs and stereo panning on OPL3;
//! - 1 waveform on OPL1/Y8950, 4 waveforms on OPL2 (gated by `$01` bit 5), and 8 waveforms on OPL3;
//! - Rhythm mode (`$BD` bit 5) with Bass Drum, Snare Drum, Tom-Tom, Top Cymbal, and High-Hat;
//! - Timer 1 (80 us steps) and Timer 2 (320 us steps) with maskable IRQ status readback (`$02..$04`);
//! - Y8950 variable-rate Delta-T ADPCM channel (`$07..$12`) with EOS status flag;
//! - Safe Rust (`#![forbid(unsafe_code)]`), zero per-sample heap allocations, and `forge-state`
//!   serialization (`YOPL` v1).
//!
//! Sources (facts only): Yamaha *YM3526/YM3812/Y8950/YMF262 Application Manuals*.
//!
//! What the manuals leave open was measured on MAME 0.289's chips as they run, from the same register
//! writes and at the chip's own rate, without reading their source: the modulation depth, the
//! operators' 14 bits, the sample by which a first operator is late before the YMF262, the noise and
//! the drums' phases. Levels, waveforms, feedback, key scaling and drums come out the same to the
//! DAC's last bit. Where the two differ, this crate follows the manuals:
//! - The envelope and the tremolo move in steps of 0.1875 dB, MAME's in steps of half that. The manual's
//!   attack times are 34.5 (0 to 100%) and 18.1 (10 to 90%) units; this crate takes 35.0 and 18.6, MAME
//!   36.5 and 19.8.
//! - Effective rate 7 is 7/4 of rate 4, where MAME has 6/4, and attack rates 60 and 61 need no time.
//! - The silent half of waveforms 1, 3, 4 and 5 is 0, where MAME holds 12 of 4,084.
//! - Vibrato does not carry F-Numbers near `3FF` over to 0.

#![forbid(unsafe_code)]

pub mod adpcm;
mod state;
mod tables;

use std::fmt;
use std::sync::Arc;

use adpcm::Y8950Adpcm;
use tables::{
    EG_INC, OFFSET_TO_CH_OP, OplTables, TREMOLO_PLACES, calc_phase_step, tremolo_att, vibrato_delta,
};

/// Standard NTSC OPL1/OPL2/Y8950 input clock in Hz (`3.579545 MHz`).
pub const OPL_CLOCK_HZ: u32 = 3_579_545;

/// Standard OPL3 (YMF262) input clock in Hz (`14.318180 MHz`).
pub const OPL3_CLOCK_HZ: u32 = 14_318_180;

/// Master clocks per native output sample on OPL1/OPL2/Y8950 (`72`).
pub const OPL_CLOCKS_PER_SAMPLE: u32 = 72;

/// Master clocks per native output sample on OPL3 (`288`).
pub const OPL3_CLOCKS_PER_SAMPLE: u32 = 288;

/// Native sample rate in Hz (`3,579,545 / 72 ≈ 49,715.9 Hz`).
pub const NATIVE_SAMPLE_RATE: f64 = 3_579_545.0 / 72.0;

/// Hardware OPL family silicon variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OplVariant {
    /// Yamaha YM3526 (OPL): 9x 2-op mono channels, sine wave only, rhythm mode, 2 timers.
    Ym3526 = 0,
    /// Yamaha YM3812 (OPL2): 9x 2-op mono channels, 4 waveforms, rhythm mode, 2 timers.
    Ym3812 = 1,
    /// Yamaha Y8950 (MSX-AUDIO): YM3526 OPL + variable-rate Delta-T ADPCM channel.
    Y8950 = 2,
    /// Yamaha YMF262 (OPL3): 18x 2-op (up to 6x 4-op pairs), 8 waveforms, stereo panning.
    Ymf262 = 3,
}

impl OplVariant {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Ym3526),
            1 => Some(Self::Ym3812),
            2 => Some(Self::Y8950),
            3 => Some(Self::Ymf262),
            _ => None,
        }
    }

    /// Returns master input clocks per native output sample (`72` for OPL1/2/Y8950, `288` for OPL3).
    #[must_use]
    pub const fn clocks_per_sample(self) -> u32 {
        match self {
            Self::Ymf262 => OPL3_CLOCKS_PER_SAMPLE,
            Self::Ym3526 | Self::Ym3812 | Self::Y8950 => OPL_CLOCKS_PER_SAMPLE,
        }
    }
}

/// Envelope generator phase for an OPL operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum EnvState {
    /// Silent / inactive (`env_level == 511`).
    Off = 0,
    /// Attack ramp toward zero attenuation.
    Attack = 1,
    /// Primary decay (`DR`) toward sustain level (`SL`).
    Decay = 2,
    /// Sustain hold (when `EGT == true`) or percussive release decay (when `EGT == false`).
    Sustain = 3,
    /// Release ramp (`RR`) after key-off.
    Release = 4,
}

impl EnvState {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Off),
            1 => Some(Self::Attack),
            2 => Some(Self::Decay),
            3 => Some(Self::Sustain),
            4 => Some(Self::Release),
            _ => None,
        }
    }
}

/// The vibrato starts at its highest, as MAME's does.
const VIBRATO_START: u32 = 2 << 10;

/// Key-on source bitmask constants for an OPL operator.
const KEY_MELODY: u8 = 0x01;
const KEY_RHYTHM: u8 = 0x02;

/// Single OPL FM operator state.
#[derive(Debug, Clone)]
pub struct OplOperator {
    /// Tremolo (AM) enable (`$20..$35` bit 7).
    pub am: bool,
    /// Vibrato (PM) enable (`$20..$35` bit 6).
    pub vib: bool,
    /// Envelope generator type / sustain hold (`$20..$35` bit 5).
    pub egt: bool,
    /// Key scale rate (`$20..$35` bit 4).
    pub ksr: bool,
    /// Frequency multiplier (`$20..$35` bits 3..0).
    pub mult: u8,
    /// Key scale level (`$40..$55` bits 7..6).
    pub ksl: u8,
    /// Total level attenuation (`$40..$55` bits 5..0, 0.75 dB steps).
    pub tl: u8,
    /// Attack rate (`$60..$75` bits 7..4).
    pub ar: u8,
    /// Decay rate (`$60..$75` bits 3..0).
    pub dr: u8,
    /// Sustain level (`$80..$95` bits 7..4).
    pub sl: u8,
    /// Release rate (`$80..$95` bits 3..0).
    pub rr: u8,
    /// Waveform select (`$E0..$F5`, 0..=7).
    pub waveform: u8,
    /// 20-bit phase accumulator (`0..2^20`; top 10 bits index the 1024-entry waveform table).
    pub phase: u32,
    /// 9-bit envelope attenuation (`0` = loudest, `511` = silent).
    pub env_level: u16,
    /// Current envelope phase.
    pub env_state: EnvState,
    /// Active key-on source bitmask (`KEY_MELODY` | `KEY_RHYTHM`).
    pub key_mask: u8,
    /// Whether the key was down at the last sample and has not been let go since. The chip looks at
    /// its keys once a sample. A key let go and pressed between two samples starts its note again
    /// here, though not on MAME's: no game was seen to do it, and a board that hands its writes over
    /// in slices loses no note.
    pub keyed: bool,
    /// Last two outputs (used for modulator self-feedback).
    pub out_prev: [i32; 2],
}

impl Default for OplOperator {
    fn default() -> Self {
        Self::new()
    }
}

impl OplOperator {
    /// Creates a silent, keyed-off OPL operator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            am: false,
            vib: false,
            egt: false,
            ksr: false,
            mult: 0,
            ksl: 0,
            tl: 63,
            ar: 0,
            dr: 0,
            sl: 0,
            rr: 15,
            waveform: 0,
            phase: 0,
            env_level: 511,
            env_state: EnvState::Off,
            key_mask: 0,
            keyed: false,
            out_prev: [0; 2],
        }
    }

    fn set_key_bit(&mut self, bit: u8, on: bool) {
        if on {
            self.key_mask |= bit;
        } else {
            self.key_mask &= !bit;
            if self.key_mask == 0 {
                self.release();
            }
        }
    }

    fn release(&mut self) {
        if self.keyed && self.env_state != EnvState::Off {
            self.env_state = EnvState::Release;
        }
        self.keyed = false;
    }

    /// The rate of the envelope, 0 to 63, for a register's `rate` above 0.
    #[inline(always)]
    const fn effective_rate(&self, rate: u8, key_code: u8) -> u8 {
        let rate = rate * 4 + if self.ksr { key_code } else { key_code >> 2 };
        if rate > 63 { 63 } else { rate }
    }

    /// Takes the key as it is at a sample.
    fn take_key(&mut self, on: bool, key_code: u8) {
        if on && !self.keyed {
            self.phase = 0;
            self.env_state = EnvState::Attack;
            if self.ar != 0 && self.effective_rate(self.ar, key_code) >= INSTANT_ATTACK {
                self.env_level = 0;
                self.env_state = EnvState::Decay;
            }
            self.keyed = true;
        } else if !on {
            self.release();
        }
    }
}

/// The first attack rate that needs no time. It works at key-on only: an attack under way that is
/// given such a rate stands still.
const INSTANT_ATTACK: u8 = 60;

/// Block and the top bits of the F-Number as a number from 0 to 15, for the rates' key scaling.
#[inline(always)]
const fn key_code(fnum: u16, block: u8, nts: bool) -> u8 {
    (block & 7) << 1 | (fnum >> if nts { 8 } else { 9 }) as u8 & 1
}

/// Single 2-operator OPL channel.
#[derive(Debug, Clone)]
pub struct OplChannel {
    /// Two operators: `[0]` = modulator, `[1]` = carrier.
    pub ops: [OplOperator; 2],
    /// 10-bit F-Number (`0..=1023`).
    pub fnum: u16,
    /// 3-bit octave Block (`0..=7`).
    pub block: u8,
    /// Melody key-on latch (`$B0..$B8` bit 5).
    pub key_on: bool,
    /// 3-bit modulator feedback (`$C0..$C8` bits 3..1).
    pub feedback: u8,
    /// Connection mode (`$C0..$C8` bit 0: `false` = FM, `true` = additive).
    pub cnt: bool,
    /// OPL3 output routing bitmask (`$C0..$C8` bits 7..4; bit 0 = CHA/Left, bit 1 = CHB/Right).
    pub pan_mask: u8,
}

impl Default for OplChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl OplChannel {
    /// Creates a silent 2-operator OPL channel with default center stereo routing.
    #[must_use]
    pub fn new() -> Self {
        Self {
            ops: [OplOperator::new(), OplOperator::new()],
            fnum: 0,
            block: 0,
            key_on: false,
            feedback: 0,
            cnt: false,
            pan_mask: 0x03,
        }
    }
}

/// OPL3 4-op channel pairs: `(primary_ch, secondary_ch)` for bits `0..=5` of Bank 1 `$04`.
const FOUR_OP_PAIRS: [(usize, usize); 6] = [(0, 3), (1, 4), (2, 5), (9, 12), (10, 13), (11, 14)];

/// Configurable Yamaha OPL / OPL2 / Y8950 / OPL3 synthesizer.
#[derive(Clone)]
pub struct Opl {
    /// Selected silicon variant.
    pub variant: OplVariant,
    /// Latched register address for Bank 0 (Port 0).
    pub addr0: u8,
    /// Latched register address for Bank 1 (Port 2, OPL3 only).
    pub addr1: u8,
    /// OPL2 Waveform Select Enable (`$01` bit 5).
    pub wse: bool,
    /// OPL3 `NEW` mode enable (Bank 1 `$05` bit 0).
    pub opl3_mode: bool,
    /// OPL3 4-operator channel pairing bitmask (Bank 1 `$04` bits 5..0).
    pub four_op_mask: u8,
    /// CSM mode enable (`$08` bit 7).
    pub csm_enable: bool,
    /// Note-select / keyboard split (`$08` bit 6).
    pub nts: bool,
    /// True if CSM triggered a key-on pulse on the previous sample.
    pub csm_active: bool,
    /// A key register was written since the last sample.
    keys_written: bool,
    /// Timer 1 8-bit reload (`$02`).
    pub timer1_reload: u8,
    /// Timer 1 countdown in 4-sample (80 us) ticks (`1..=256`).
    pub timer1_counter: u16,
    /// Timer 1 sub-tick counter (`0..4` samples).
    pub timer1_sub: u8,
    /// Timer 2 8-bit reload (`$03`).
    pub timer2_reload: u8,
    /// Timer 2 countdown in 16-sample (320 us) ticks (`1..=256`).
    pub timer2_counter: u16,
    /// Timer 2 sub-tick counter (`0..16` samples).
    pub timer2_sub: u8,
    /// Timer/IRQ control register (`$04`, bits 6..0).
    pub timer_ctrl: u8,
    /// Latched unmasked status bits (bit 6 = T1, bit 5 = T2, bit 4 = Y8950 EOS, bit 3 = BRDY).
    pub status_flags: u8,
    /// Tremolo depth (`$BD` bit 7: `false` = 1.0 dB, `true` = 4.8 dB).
    pub am_depth: bool,
    /// Vibrato depth (`$BD` bit 6: `false` = 7 cents, `true` = 14 cents).
    pub vib_depth: bool,
    /// Rhythm mode enable (`$BD` bit 5).
    pub rhythm_mode: bool,
    /// Rhythm instrument key-on bits (`$BD` bits 4..0: BD, SD, TOM, TC, HH).
    pub rhythm_keys: u8,
    /// Global envelope generator clock counter.
    pub eg_clock: u32,
    /// Tremolo sub-sample counter (`0..64`).
    pub am_sub: u8,
    /// Tremolo table index (`0..210`).
    pub am_place: u8,
    /// Global vibrato sample counter (bits 12..10 select column `0..8`).
    pub vib_clock: u32,
    /// 23-bit LFSR noise shift register for rhythm mode.
    pub noise_lfsr: u32,
    /// Up to 18 2-operator channels (channels `0..=8` on all variants, `9..=17` on OPL3).
    pub channels: [OplChannel; 18],
    /// Y8950 variable-rate Delta-T ADPCM unit.
    pub adpcm: Y8950Adpcm,
    /// Precomputed log-sine, exponential, and KSL lookup tables.
    tables: Arc<OplTables>,
}

impl fmt::Debug for Opl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Opl")
            .field("variant", &self.variant)
            .field("opl3_mode", &self.opl3_mode)
            .field("rhythm_mode", &self.rhythm_mode)
            .field("status_flags", &self.status_flags)
            .finish_non_exhaustive()
    }
}

impl Default for Opl {
    fn default() -> Self {
        Self::ym3812()
    }
}

impl Opl {
    /// Creates a freshly reset OPL synthesizer for the given [`OplVariant`].
    #[must_use]
    pub fn new(variant: OplVariant) -> Self {
        Self {
            variant,
            addr0: 0,
            addr1: 0,
            wse: false,
            opl3_mode: false,
            four_op_mask: 0,
            csm_enable: false,
            nts: false,
            csm_active: false,
            keys_written: true,
            timer1_reload: 0,
            timer1_counter: 0,
            timer1_sub: 0,
            timer2_reload: 0,
            timer2_counter: 0,
            timer2_sub: 0,
            timer_ctrl: 0,
            status_flags: 0,
            am_depth: false,
            vib_depth: false,
            rhythm_mode: false,
            rhythm_keys: 0,
            eg_clock: 0,
            am_sub: 0,
            am_place: 0,
            vib_clock: VIBRATO_START,
            noise_lfsr: 1,
            channels: std::array::from_fn(|_| OplChannel::new()),
            adpcm: Y8950Adpcm::new(),
            tables: Arc::new(OplTables::build()),
        }
    }

    /// Creates a freshly reset Yamaha YM3526 (OPL1).
    #[must_use]
    pub fn ym3526() -> Self {
        Self::new(OplVariant::Ym3526)
    }

    /// Creates a freshly reset Yamaha YM3812 (OPL2).
    #[must_use]
    pub fn ym3812() -> Self {
        Self::new(OplVariant::Ym3812)
    }

    /// Creates a freshly reset Yamaha Y8950 (MSX-AUDIO).
    #[must_use]
    pub fn y8950() -> Self {
        Self::new(OplVariant::Y8950)
    }

    /// Creates a freshly reset Yamaha YMF262 (OPL3).
    #[must_use]
    pub fn ymf262() -> Self {
        Self::new(OplVariant::Ymf262)
    }

    /// Resets all registers, channels, timers, and ADPCM state while preserving [`OplVariant`].
    pub fn reset(&mut self) {
        let variant = self.variant;
        let tables = Arc::clone(&self.tables);
        *self = Self::new(variant);
        self.tables = tables;
    }

    /// Returns the configured [`OplVariant`].
    #[must_use]
    #[inline(always)]
    pub const fn variant(&self) -> OplVariant {
        self.variant
    }

    /// Returns master clocks per native output sample for the active variant.
    #[must_use]
    #[inline(always)]
    pub const fn clocks_per_sample(&self) -> u32 {
        self.variant.clocks_per_sample()
    }

    /// Returns `true` if any unmasked timer (or Y8950 ADPCM) IRQ flag is asserted.
    #[must_use]
    #[inline(always)]
    pub const fn irq(&self) -> bool {
        (self.read_status() & 0x80) != 0
    }

    /// Reads the OPL status register (Port 0 read):
    /// - bit 7: composite IRQ flag;
    /// - bit 6: Timer 1 overflow (when not masked by `$04` bit 6);
    /// - bit 5: Timer 2 overflow (when not masked by `$04` bit 5);
    /// - bit 4 (Y8950): ADPCM end-of-sample (when not masked by `$04` bit 4).
    #[must_use]
    #[inline(always)]
    pub const fn read_status(&self) -> u8 {
        let active_mask = match self.variant {
            OplVariant::Y8950 => 0x78,
            _ => 0x60,
        };
        let unmasked = self.status_flags & active_mask & !(self.timer_ctrl & active_mask);
        if unmasked != 0 { 0x80 | unmasked } else { 0x00 }
    }

    /// Reads the CPU port interface (`port & 3` on OPL3, `port & 1` on OPL1/2/Y8950).
    #[must_use]
    pub const fn read_port(&self, port: u8) -> u8 {
        if port & 1 == 0 { self.read_status() } else { 0xFF }
    }

    /// Writes the CPU port interface:
    /// - `port & 3 == 0`: Bank 0 address latch;
    /// - `port & 3 == 1`: Bank 0 data write;
    /// - `port & 3 == 2`: Bank 1 address latch (OPL3 only; mirrors Bank 0 on OPL1/2/Y8950);
    /// - `port & 3 == 3`: Bank 1 data write (OPL3 only; mirrors Bank 0 on OPL1/2/Y8950).
    pub fn write_port(&mut self, port: u8, val: u8) {
        let p = if self.variant == OplVariant::Ymf262 { port & 3 } else { port & 1 };
        match p {
            0 => self.addr0 = val,
            1 => self.write_reg(0, self.addr0, val),
            2 => self.addr1 = val,
            3 => self.write_reg(1, self.addr1, val),
            _ => unreachable!(),
        }
    }

    /// Directly writes register `reg` on `bank` (`0` = primary bank, `1` = OPL3 secondary bank).
    pub fn write_reg(&mut self, bank: u8, reg: u8, val: u8) {
        let bank = if self.variant == OplVariant::Ymf262 { bank & 1 } else { 0 };

        if bank == 1 {
            if reg == 0x05 {
                self.opl3_mode = (val & 0x01) != 0;
                if !self.opl3_mode {
                    self.four_op_mask = 0;
                }
                return;
            }
            if !self.opl3_mode {
                return;
            }
            if reg == 0x04 {
                self.four_op_mask = val & 0x3F;
                return;
            }
            self.write_channel_or_op_reg(9, reg, val);
            return;
        }

        // Bank 0 global registers.
        match reg {
            0x01 => {
                if matches!(self.variant, OplVariant::Ym3812 | OplVariant::Ymf262) {
                    self.wse = (val & 0x20) != 0;
                }
            }
            0x02 => {
                self.timer1_reload = val;
            }
            0x03 => {
                self.timer2_reload = val;
            }
            0x04 => {
                if val & 0x80 != 0 {
                    // IRQ reset clears all status flags and ignores other bits in this write.
                    self.status_flags = 0;
                } else {
                    let prev = self.timer_ctrl;
                    self.timer_ctrl = val & 0x7F;
                    // Masking a flag also clears that flag bit.
                    self.status_flags &= !(val & 0x78);
                    if (val & 0x01 != 0) && (prev & 0x01 == 0) {
                        self.timer1_counter = 256 - u16::from(self.timer1_reload);
                        self.timer1_sub = 0;
                    }
                    if (val & 0x02 != 0) && (prev & 0x02 == 0) {
                        self.timer2_counter = 256 - u16::from(self.timer2_reload);
                        self.timer2_sub = 0;
                    }
                }
            }
            0x07 if self.variant == OplVariant::Y8950 => {
                self.adpcm.write_ctrl1(val);
            }
            0x08 => {
                self.csm_enable = (val & 0x80) != 0;
                self.nts = (val & 0x40) != 0;
                if self.variant == OplVariant::Y8950 {
                    self.adpcm.write_ctrl2(val);
                }
            }
            0x09 if self.variant == OplVariant::Y8950 => {
                self.adpcm.start_reg = (self.adpcm.start_reg & 0xFF00) | u16::from(val);
            }
            0x0A if self.variant == OplVariant::Y8950 => {
                self.adpcm.start_reg = (self.adpcm.start_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x0B if self.variant == OplVariant::Y8950 => {
                self.adpcm.stop_reg = (self.adpcm.stop_reg & 0xFF00) | u16::from(val);
            }
            0x0C if self.variant == OplVariant::Y8950 => {
                self.adpcm.stop_reg = (self.adpcm.stop_reg & 0x00FF) | (u16::from(val) << 8);
            }
            0x10 if self.variant == OplVariant::Y8950 => {
                self.adpcm.delta_n = (self.adpcm.delta_n & 0xFF00) | u16::from(val);
            }
            0x11 if self.variant == OplVariant::Y8950 => {
                self.adpcm.delta_n = (self.adpcm.delta_n & 0x00FF) | (u16::from(val) << 8);
            }
            0x12 if self.variant == OplVariant::Y8950 => {
                self.adpcm.level = val;
            }
            0xBD => {
                self.keys_written = true;
                self.am_depth = (val & 0x80) != 0;
                self.vib_depth = (val & 0x40) != 0;
                let was_rhythm = self.rhythm_mode;
                self.rhythm_mode = (val & 0x20) != 0;
                self.rhythm_keys = val & 0x1F;
                if self.rhythm_mode {
                    let bd = (val & 0x10) != 0;
                    let sd = (val & 0x08) != 0;
                    let tom = (val & 0x04) != 0;
                    let tc = (val & 0x02) != 0;
                    let hh = (val & 0x01) != 0;
                    self.channels[6].ops[0].set_key_bit(KEY_RHYTHM, bd);
                    self.channels[6].ops[1].set_key_bit(KEY_RHYTHM, bd);
                    self.channels[7].ops[0].set_key_bit(KEY_RHYTHM, hh);
                    self.channels[7].ops[1].set_key_bit(KEY_RHYTHM, sd);
                    self.channels[8].ops[0].set_key_bit(KEY_RHYTHM, tom);
                    self.channels[8].ops[1].set_key_bit(KEY_RHYTHM, tc);
                } else if was_rhythm {
                    for ch in &mut self.channels[6..=8] {
                        ch.ops[0].set_key_bit(KEY_RHYTHM, false);
                        ch.ops[1].set_key_bit(KEY_RHYTHM, false);
                    }
                }
            }
            _ => self.write_channel_or_op_reg(0, reg, val),
        }
    }

    fn write_channel_or_op_reg(&mut self, ch_base: usize, reg: u8, val: u8) {
        match reg {
            0x20..=0x35 | 0x40..=0x55 | 0x60..=0x75 | 0x80..=0x95 | 0xE0..=0xF5 => {
                let offset = usize::from(reg & 0x1F);
                let Some((sub_ch, slot)) = OFFSET_TO_CH_OP[offset] else {
                    return;
                };
                let op = &mut self.channels[ch_base + sub_ch].ops[slot];
                match reg & 0xE0 {
                    0x20 => {
                        op.am = (val & 0x80) != 0;
                        op.vib = (val & 0x40) != 0;
                        op.egt = (val & 0x20) != 0;
                        op.ksr = (val & 0x10) != 0;
                        op.mult = val & 0x0F;
                    }
                    0x40 => {
                        op.ksl = (val >> 6) & 3;
                        op.tl = val & 0x3F;
                    }
                    0x60 => {
                        op.ar = (val >> 4) & 0x0F;
                        op.dr = val & 0x0F;
                    }
                    0x80 => {
                        op.sl = (val >> 4) & 0x0F;
                        op.rr = val & 0x0F;
                    }
                    0xE0 => {
                        op.waveform = match self.variant {
                            OplVariant::Ym3526 | OplVariant::Y8950 => 0,
                            OplVariant::Ym3812 => val & 0x03,
                            OplVariant::Ymf262 => {
                                if self.opl3_mode {
                                    val & 0x07
                                } else {
                                    val & 0x03
                                }
                            }
                        };
                    }
                    _ => {}
                }
            }
            0xA0..=0xA8 => {
                let ch_idx = ch_base + usize::from(reg - 0xA0);
                let ch = &mut self.channels[ch_idx];
                ch.fnum = (ch.fnum & 0x300) | u16::from(val);
            }
            0xB0..=0xB8 => {
                let ch_idx = ch_base + usize::from(reg - 0xB0);
                let key_on = (val & 0x20) != 0;
                self.keys_written = true;
                let block = (val >> 2) & 0x07;
                let fnum_hi = u16::from(val & 0x03) << 8;

                // Determine if this channel is the primary of an active OPL3 4-op pair.
                let paired_secondary = self.secondary_of_four_op(ch_idx);

                let ch = &mut self.channels[ch_idx];
                ch.block = block;
                ch.fnum = (ch.fnum & 0x0FF) | fnum_hi;
                ch.key_on = key_on;
                ch.ops[0].set_key_bit(KEY_MELODY, key_on);
                ch.ops[1].set_key_bit(KEY_MELODY, key_on);

                if let Some(sec_idx) = paired_secondary {
                    let sec = &mut self.channels[sec_idx];
                    sec.ops[0].set_key_bit(KEY_MELODY, key_on);
                    sec.ops[1].set_key_bit(KEY_MELODY, key_on);
                }
            }
            0xC0..=0xC8 => {
                let ch_idx = ch_base + usize::from(reg - 0xC0);
                let ch = &mut self.channels[ch_idx];
                ch.feedback = (val >> 1) & 0x07;
                ch.cnt = (val & 0x01) != 0;
                if self.variant == OplVariant::Ymf262 && self.opl3_mode {
                    ch.pan_mask = (val >> 4) & 0x0F;
                }
            }
            _ => {}
        }
    }

    /// If `ch_idx` is the primary channel of an active OPL3 4-op pair, returns its secondary index.
    #[inline(always)]
    fn secondary_of_four_op(&self, ch_idx: usize) -> Option<usize> {
        if self.variant != OplVariant::Ymf262 || !self.opl3_mode || self.four_op_mask == 0 {
            return None;
        }
        for (bit, &(prim, sec)) in FOUR_OP_PAIRS.iter().enumerate() {
            if prim == ch_idx && (self.four_op_mask & (1 << bit)) != 0 {
                return Some(sec);
            }
        }
        None
    }

    /// Returns true if `ch_idx` is currently consumed as the secondary channel of a 4-op pair.
    #[inline(always)]
    fn is_four_op_secondary(&self, ch_idx: usize) -> bool {
        if self.variant != OplVariant::Ymf262 || !self.opl3_mode || self.four_op_mask == 0 {
            return false;
        }
        for (bit, &(_, sec)) in FOUR_OP_PAIRS.iter().enumerate() {
            if sec == ch_idx && (self.four_op_mask & (1 << bit)) != 0 {
                return true;
            }
        }
        false
    }

    #[inline(always)]
    fn effective_waveform(&self, op_waveform: u8) -> u8 {
        match self.variant {
            OplVariant::Ym3526 | OplVariant::Y8950 => 0,
            OplVariant::Ym3812 => {
                if self.wse {
                    op_waveform & 0x03
                } else {
                    0
                }
            }
            OplVariant::Ymf262 => {
                // It has no enable bit for waveforms.
                op_waveform & if self.opl3_mode { 0x07 } else { 0x03 }
            }
        }
    }

    #[cold]
    fn take_keys(&mut self) {
        self.keys_written = false;
        for ch_idx in 0..self.channels.len() {
            let pitch = match FOUR_OP_PAIRS.iter().position(|&(_, sec)| sec == ch_idx) {
                Some(pair) if self.is_four_op_secondary(ch_idx) => FOUR_OP_PAIRS[pair].0,
                _ => ch_idx,
            };
            let code = key_code(self.channels[pitch].fnum, self.channels[pitch].block, self.nts);
            let csm = self.csm_active && ch_idx < 9;
            for op in &mut self.channels[ch_idx].ops {
                op.take_key(op.key_mask != 0 || csm, code);
            }
        }
    }

    fn advance_timers(&mut self) -> bool {
        let mut t1_overflow = false;
        if self.timer_ctrl & 0x01 != 0 {
            self.timer1_sub += 1;
            if self.timer1_sub >= 4 {
                self.timer1_sub = 0;
                if self.timer1_counter <= 1 {
                    self.timer1_counter = 256 - u16::from(self.timer1_reload);
                    t1_overflow = true;
                    if self.timer_ctrl & 0x40 == 0 {
                        self.status_flags |= 0x40;
                    }
                } else {
                    self.timer1_counter -= 1;
                }
            }
        }
        if self.timer_ctrl & 0x02 != 0 {
            self.timer2_sub += 1;
            if self.timer2_sub >= 16 {
                self.timer2_sub = 0;
                if self.timer2_counter <= 1 {
                    self.timer2_counter = 256 - u16::from(self.timer2_reload);
                    if self.timer_ctrl & 0x20 == 0 {
                        self.status_flags |= 0x20;
                    }
                } else {
                    self.timer2_counter -= 1;
                }
            }
        }
        t1_overflow
    }

    #[inline(always)]
    fn step_noise(&mut self) -> u32 {
        let bit = (self.noise_lfsr
            ^ (self.noise_lfsr >> 14)
            ^ (self.noise_lfsr >> 15)
            ^ (self.noise_lfsr >> 22))
            & 1;
        self.noise_lfsr = (self.noise_lfsr >> 1) | (bit << 22);
        !self.noise_lfsr & 1
    }

    fn step_operator_eg(op: &mut OplOperator, fnum: u16, block: u8, nts: bool, eg_clock: u32) {
        if op.env_state == EnvState::Off {
            return;
        }
        if op.env_state == EnvState::Decay {
            let sl_target = if op.sl == 15 { 496 } else { u16::from(op.sl) << 4 };
            if op.env_level >= sl_target {
                op.env_state = EnvState::Sustain;
            }
        }
        let base_rate = match op.env_state {
            EnvState::Attack => op.ar,
            EnvState::Decay => op.dr,
            EnvState::Sustain => {
                if op.egt {
                    0
                } else {
                    op.rr
                }
            }
            EnvState::Release => op.rr,
            EnvState::Off => 0,
        };
        if base_rate == 0 {
            return;
        }
        let eff_rate = op.effective_rate(base_rate, key_code(fnum, block, nts));
        let hi = eff_rate >> 2;
        let lo = eff_rate & 3;
        let shift = u32::from(12u8.saturating_sub(hi));
        if (eg_clock & ((1u32 << shift) - 1)) != 0 {
            return;
        }
        let step_idx = ((eg_clock >> shift) & 7) as usize;
        let row = match hi {
            0..=12 => usize::from(lo),
            13 => usize::from(4 + lo),
            14 => usize::from(8 + lo),
            _ => 12,
        };
        let delta = u16::from(EG_INC[row][step_idx]);
        match op.env_state {
            EnvState::Attack => {
                if eff_rate < INSTANT_ATTACK && delta > 0 {
                    let step = ((u32::from(op.env_level) * u32::from(delta)) >> 3) + 1;
                    op.env_level = op.env_level.saturating_sub(step as u16);
                }
                if op.env_level == 0 {
                    op.env_state = EnvState::Decay;
                }
            }
            EnvState::Decay => {
                let sl_target = if op.sl == 15 { 496 } else { u16::from(op.sl) << 4 };
                op.env_level = op.env_level.saturating_add(delta).min(511);
                if op.env_level >= sl_target {
                    op.env_state = EnvState::Sustain;
                }
            }
            EnvState::Sustain | EnvState::Release => {
                op.env_level = op.env_level.saturating_add(delta).min(511);
                if op.env_level >= 511 {
                    op.env_state = EnvState::Off;
                }
            }
            EnvState::Off => {}
        }
    }

    fn channel_pan(&self, ch_idx: usize) -> (bool, bool) {
        if self.variant == OplVariant::Ymf262 && self.opl3_mode {
            let mask = self.channels[ch_idx].pan_mask;
            ((mask & 0x01) != 0, (mask & 0x02) != 0)
        } else {
            (true, true)
        }
    }

    /// Advances the OPL synthesizer by one native sample using `adpcm_rom` for the Y8950
    /// Delta-T ADPCM channel (ignored on other variants) and returns stereo `(left, right)`.
    pub fn step_sample_stereo_with_rom(&mut self, adpcm_rom: &[u8]) -> (i16, i16) {
        // 1. Timers, and the keys. Timer 1 presses all keys for one sample in CSM mode.
        let csm = self.advance_timers() && self.csm_enable;
        if self.keys_written || csm != self.csm_active {
            self.csm_active = csm;
            self.take_keys();
        }

        // 2. Global EG, AM, Vibrato, and LFSR noise clocks.
        self.eg_clock = self.eg_clock.wrapping_add(1);
        self.am_sub += 1;
        if self.am_sub >= 64 {
            self.am_sub = 0;
            self.am_place += 1;
            if self.am_place >= TREMOLO_PLACES {
                self.am_place = 0;
            }
        }
        let am_att = tremolo_att(self.am_place, self.am_depth);
        let vib_col = ((self.vib_clock >> 10) & 7) as u8;
        self.vib_clock = self.vib_clock.wrapping_add(1);
        let noise_bit = self.step_noise();

        let nts = self.nts;
        let eg_clock = self.eg_clock;
        let vib_depth = self.vib_depth;
        let num_channels =
            if self.variant == OplVariant::Ymf262 && self.opl3_mode { 18 } else { 9 };

        let mut mix_l: i32 = 0;
        let mut mix_r: i32 = 0;

        for ch_idx in 0..num_channels {
            // Skip secondary channels of active OPL3 4-op pairs (synthesized with primary).
            if self.is_four_op_secondary(ch_idx) {
                continue;
            }
            // Rhythm mode replaces Bank 0 channels 6, 7, 8.
            if self.rhythm_mode && (6..=8).contains(&ch_idx) {
                continue;
            }

            if let Some(sec_idx) = self.secondary_of_four_op(ch_idx) {
                let sample = self
                    .step_four_op_pair(ch_idx, sec_idx, nts, eg_clock, am_att, vib_col, vib_depth);
                let (pan_l, pan_r) = self.channel_pan(ch_idx);
                if pan_l {
                    mix_l += sample;
                }
                if pan_r {
                    mix_r += sample;
                }
            } else {
                let sample =
                    self.step_two_op_channel(ch_idx, nts, eg_clock, am_att, vib_col, vib_depth);
                let (pan_l, pan_r) = self.channel_pan(ch_idx);
                if pan_l {
                    mix_l += sample;
                }
                if pan_r {
                    mix_r += sample;
                }
            }
        }

        // 3. Rhythm mode channels (Bank 0 ch 6=BD, ch 7=HH+SD, ch 8=TOM+TC).
        if self.rhythm_mode {
            let (r_l, r_r) = self.step_rhythm(nts, eg_clock, am_att, vib_col, vib_depth, noise_bit);
            mix_l += r_l;
            mix_r += r_r;
        }

        // 4. Y8950 Delta-T ADPCM channel.
        if self.variant == OplVariant::Y8950 {
            let (adpcm_out, eos) = self.adpcm.step(adpcm_rom);
            if eos && (self.timer_ctrl & 0x10 == 0) {
                self.status_flags |= 0x10;
            }
            mix_l += adpcm_out;
            mix_r += adpcm_out;
        }

        (mix_l.clamp(-32768, 32767) as i16, mix_r.clamp(-32768, 32767) as i16)
    }

    fn step_two_op_channel(
        &mut self,
        ch_idx: usize,
        nts: bool,
        eg_clock: u32,
        am_att: u16,
        vib_col: u8,
        vib_depth: bool,
    ) -> i32 {
        let fnum = self.channels[ch_idx].fnum;
        let block = self.channels[ch_idx].block;
        let feedback = self.channels[ch_idx].feedback;
        let cnt = self.channels[ch_idx].cnt;
        let wf0 = self.effective_waveform(self.channels[ch_idx].ops[0].waveform);
        let wf1 = self.effective_waveform(self.channels[ch_idx].ops[1].waveform);

        let tables = &self.tables;
        let ch = &mut self.channels[ch_idx];
        let vib_d = vibrato_delta(fnum, vib_col, vib_depth);

        for op in &mut ch.ops {
            let v = if op.vib { vib_d } else { 0 };
            let inc = calc_phase_step(fnum, block, op.mult, v);
            op.phase = op.phase.wrapping_add(inc) & 0xF_FFFF;
            Self::step_operator_eg(op, fnum, block, nts, eg_clock);
        }

        let att0 = op_total_att(&ch.ops[0], block, fnum, am_att, tables);
        let att1 = op_total_att(&ch.ops[1], block, fnum, am_att, tables);

        let fb_mod = if feedback == 0 {
            0
        } else {
            (ch.ops[0].out_prev[0] + ch.ops[0].out_prev[1]) >> (10 - feedback)
        };
        let p0 = ((ch.ops[0].phase >> 10) as i32).wrapping_add(fb_mod) as u32;
        let out0 = tables.eval_waveform(p0, wf0, att0);
        let before = ch.ops[0].out_prev[0];
        ch.ops[0].out_prev = [out0, before];
        // On the chips before the YMF262 the first operator is heard, and turns the second, a sample
        // late.
        let modulator = if self.variant == OplVariant::Ymf262 { out0 } else { before };

        let p1_base = (ch.ops[1].phase >> 10) as i32;
        if cnt {
            let out1 = tables.eval_waveform(p1_base as u32, wf1, att1);
            (modulator >> 1) + (out1 >> 1)
        } else {
            // A modulator at full level (4,084) turns the carrier's phase by four cycles, 8 pi.
            let p1 = p1_base.wrapping_add(modulator >> 1) as u32;
            tables.eval_waveform(p1, wf1, att1) >> 1
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn step_four_op_pair(
        &mut self,
        prim_idx: usize,
        sec_idx: usize,
        nts: bool,
        eg_clock: u32,
        am_att: u16,
        vib_col: u8,
        vib_depth: bool,
    ) -> i32 {
        let fnum = self.channels[prim_idx].fnum;
        let block = self.channels[prim_idx].block;
        let feedback = self.channels[prim_idx].feedback;
        let cnt_a = self.channels[prim_idx].cnt;
        let cnt_b = self.channels[sec_idx].cnt;

        let wf0 = self.effective_waveform(self.channels[prim_idx].ops[0].waveform);
        let wf1 = self.effective_waveform(self.channels[prim_idx].ops[1].waveform);
        let wf2 = self.effective_waveform(self.channels[sec_idx].ops[0].waveform);
        let wf3 = self.effective_waveform(self.channels[sec_idx].ops[1].waveform);

        let vib_d = vibrato_delta(fnum, vib_col, vib_depth);

        // Advance phase and EG for all 4 operators using primary channel's (fnum, block).
        for idx in [prim_idx, sec_idx] {
            for op in &mut self.channels[idx].ops {
                let v = if op.vib { vib_d } else { 0 };
                let inc = calc_phase_step(fnum, block, op.mult, v);
                op.phase = op.phase.wrapping_add(inc) & 0xF_FFFF;
                Self::step_operator_eg(op, fnum, block, nts, eg_clock);
            }
        }

        let tables = &self.tables;
        let att0 = op_total_att(&self.channels[prim_idx].ops[0], block, fnum, am_att, tables);
        let att1 = op_total_att(&self.channels[prim_idx].ops[1], block, fnum, am_att, tables);
        let att2 = op_total_att(&self.channels[sec_idx].ops[0], block, fnum, am_att, tables);
        let att3 = op_total_att(&self.channels[sec_idx].ops[1], block, fnum, am_att, tables);

        let fb_mod = if feedback == 0 {
            0
        } else {
            let prev = self.channels[prim_idx].ops[0].out_prev;
            (prev[0] + prev[1]) >> (10 - feedback)
        };
        let p0 = ((self.channels[prim_idx].ops[0].phase >> 10) as i32).wrapping_add(fb_mod) as u32;
        let out0 = tables.eval_waveform(p0, wf0, att0);
        self.channels[prim_idx].ops[0].out_prev[1] = self.channels[prim_idx].ops[0].out_prev[0];
        self.channels[prim_idx].ops[0].out_prev[0] = out0;

        let p1_base = (self.channels[prim_idx].ops[1].phase >> 10) as i32;
        let p2_base = (self.channels[sec_idx].ops[0].phase >> 10) as i32;
        let p3_base = (self.channels[sec_idx].ops[1].phase >> 10) as i32;

        match (cnt_a, cnt_b) {
            (false, false) => {
                // FM-FM: Op1 -> Op2 -> Op3 -> Op4
                let out1 = tables.eval_waveform(p1_base.wrapping_add(out0 >> 1) as u32, wf1, att1);
                let out2 = tables.eval_waveform(p2_base.wrapping_add(out1 >> 1) as u32, wf2, att2);
                tables.eval_waveform(p3_base.wrapping_add(out2 >> 1) as u32, wf3, att3) >> 1
            }
            (false, true) => {
                // FM-AM: (Op1 -> Op2) + (Op3 -> Op4)
                let out1 = tables.eval_waveform(p1_base.wrapping_add(out0 >> 1) as u32, wf1, att1);
                let out2 = tables.eval_waveform(p2_base as u32, wf2, att2);
                let out3 = tables.eval_waveform(p3_base.wrapping_add(out2 >> 1) as u32, wf3, att3);
                (out1 >> 1) + (out3 >> 1)
            }
            (true, false) => {
                // AM-FM: Op1 + (Op2 -> Op3 -> Op4)
                let out1 = tables.eval_waveform(p1_base as u32, wf1, att1);
                let out2 = tables.eval_waveform(p2_base.wrapping_add(out1 >> 1) as u32, wf2, att2);
                let out3 = tables.eval_waveform(p3_base.wrapping_add(out2 >> 1) as u32, wf3, att3);
                (out0 >> 1) + (out3 >> 1)
            }
            (true, true) => {
                // AM-AM: Op1 + (Op2 -> Op3) + Op4
                let out1 = tables.eval_waveform(p1_base as u32, wf1, att1);
                let out2 = tables.eval_waveform(p2_base.wrapping_add(out1 >> 1) as u32, wf2, att2);
                let out3 = tables.eval_waveform(p3_base as u32, wf3, att3);
                (out0 >> 1) + (out2 >> 1) + (out3 >> 1)
            }
        }
    }

    fn step_rhythm(
        &mut self,
        nts: bool,
        eg_clock: u32,
        am_att: u16,
        vib_col: u8,
        vib_depth: bool,
        noise_bit: u32,
    ) -> (i32, i32) {
        // Advance phases and envelopes on channels 6, 7, 8.
        for ch in &mut self.channels[6..=8] {
            let fnum = ch.fnum;
            let block = ch.block;
            let vib_d = vibrato_delta(fnum, vib_col, vib_depth);
            for op in &mut ch.ops {
                let v = if op.vib { vib_d } else { 0 };
                let inc = calc_phase_step(fnum, block, op.mult, v);
                op.phase = op.phase.wrapping_add(inc) & 0xF_FFFF;
                Self::step_operator_eg(op, fnum, block, nts, eg_clock);
            }
        }

        // Bass Drum (Ch 6: 2-op drum, +6 dB).
        let bd_out = {
            let fnum = self.channels[6].fnum;
            let block = self.channels[6].block;
            let fb = self.channels[6].feedback;
            let cnt = self.channels[6].cnt;
            let wf0 = self.effective_waveform(self.channels[6].ops[0].waveform);
            let wf1 = self.effective_waveform(self.channels[6].ops[1].waveform);
            let tables = &self.tables;
            let att0 = op_total_att(&self.channels[6].ops[0], block, fnum, am_att, tables);
            let att1 = op_total_att(&self.channels[6].ops[1], block, fnum, am_att, tables);
            let fb_mod = if fb == 0 {
                0
            } else {
                let prev = self.channels[6].ops[0].out_prev;
                (prev[0] + prev[1]) >> (10 - fb)
            };
            let p0 = ((self.channels[6].ops[0].phase >> 10) as i32).wrapping_add(fb_mod) as u32;
            let out0 = tables.eval_waveform(p0, wf0, att0);
            self.channels[6].ops[0].out_prev = [out0, self.channels[6].ops[0].out_prev[0]];
            let p1 = if cnt {
                self.channels[6].ops[1].phase >> 10
            } else {
                ((self.channels[6].ops[1].phase >> 10) as i32).wrapping_add(out0 >> 1) as u32
            };
            tables.eval_waveform(p1, wf1, att1)
        };

        // Shared phase bit for High-Hat and Top Cymbal from Ch 7 op 0 and Ch 8 op 1.
        let hh_p = self.channels[7].ops[0].phase >> 10;
        let tc_p = self.channels[8].ops[1].phase >> 10;
        let rm_bit = ((((hh_p >> 2) ^ (hh_p >> 7)) & 1)
            | ((hh_p >> 3) & 1)
            | (((tc_p >> 5) ^ (tc_p >> 3)) & 1))
            != 0;

        // High-Hat (Ch 7 op 0).
        let hh_phase =
            u32::from(rm_bit) << 9 | if rm_bit == (noise_bit != 0) { 0x34 } else { 0xD0 };
        let wf_hh = self.effective_waveform(self.channels[7].ops[0].waveform);
        let att_hh = op_total_att(
            &self.channels[7].ops[0],
            self.channels[7].block,
            self.channels[7].fnum,
            am_att,
            &self.tables,
        );
        let hh_out = self.tables.eval_waveform(hh_phase, wf_hh, att_hh);

        // Snare Drum (Ch 7 op 1, gated by Ch 7 op 0 bit 8 and noise).
        let sd_bit8 = (hh_p >> 8) & 1;
        let sd_phase = (sd_bit8 << 9) | ((sd_bit8 ^ noise_bit) << 8);
        let wf_sd = self.effective_waveform(self.channels[7].ops[1].waveform);
        let att_sd = op_total_att(
            &self.channels[7].ops[1],
            self.channels[7].block,
            self.channels[7].fnum,
            am_att,
            &self.tables,
        );
        let sd_out = self.tables.eval_waveform(sd_phase, wf_sd, att_sd);

        // Tom-Tom (Ch 8 op 0).
        let wf_tom = self.effective_waveform(self.channels[8].ops[0].waveform);
        let att_tom = op_total_att(
            &self.channels[8].ops[0],
            self.channels[8].block,
            self.channels[8].fnum,
            am_att,
            &self.tables,
        );
        let tom_out =
            self.tables.eval_waveform(self.channels[8].ops[0].phase >> 10, wf_tom, att_tom);

        // Top Cymbal (Ch 8 op 1).
        let tc_phase = if rm_bit { 0x300 } else { 0x100 };
        let wf_tc = self.effective_waveform(self.channels[8].ops[1].waveform);
        let att_tc = op_total_att(
            &self.channels[8].ops[1],
            self.channels[8].block,
            self.channels[8].fnum,
            am_att,
            &self.tables,
        );
        let tc_out = self.tables.eval_waveform(tc_phase, wf_tc, att_tc);

        let mut mix_l = 0i32;
        let mut mix_r = 0i32;
        for (ch_idx, sample) in
            [(6, drum(bd_out)), (7, drum(hh_out) + drum(sd_out)), (8, drum(tom_out) + drum(tc_out))]
        {
            let (pan_l, pan_r) = self.channel_pan(ch_idx);
            if pan_l {
                mix_l += sample;
            }
            if pan_r {
                mix_r += sample;
            }
        }
        (mix_l, mix_r)
    }

    /// Advances the OPL synthesizer by one native sample (with empty ADPCM ROM) and returns
    /// stereo `(left, right)` PCM samples in `i16`.
    pub fn step_sample_stereo(&mut self) -> (i16, i16) {
        self.step_sample_stereo_with_rom(&[])
    }

    /// Advances the OPL synthesizer by one native sample using `adpcm_rom` and returns a mono `i16`.
    pub fn step_sample_with_rom(&mut self, adpcm_rom: &[u8]) -> i16 {
        let (l, r) = self.step_sample_stereo_with_rom(adpcm_rom);
        ((i32::from(l) + i32::from(r)) >> 1) as i16
    }

    /// Advances the OPL synthesizer by one native sample and returns a mono `i16`.
    pub fn step_sample(&mut self) -> i16 {
        self.step_sample_with_rom(&[])
    }

    /// Advances Timer 1 and Timer 2 only without synthesizing audio.
    pub fn step_timers_only(&mut self, samples: u32) {
        for _ in 0..samples {
            self.advance_timers();
        }
    }
}

/// A drum as it is heard, twice as loud as a melody voice.
#[inline(always)]
const fn drum(out: i32) -> i32 {
    (out >> 1) << 1
}

#[inline(always)]
fn op_total_att(op: &OplOperator, block: u8, fnum: u16, am_att: u16, tables: &OplTables) -> u16 {
    let ksl = tables.key_scale_level(op.ksl, block, fnum);
    let am = if op.am { am_att } else { 0 };
    op.env_level
        .saturating_add(u16::from(op.tl) << 2)
        .saturating_add(ksl)
        .saturating_add(am)
        .min(511)
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    const CH_TO_CARRIER_OFF: [u8; 9] = [0x03, 0x04, 0x05, 0x0B, 0x0C, 0x0D, 0x13, 0x14, 0x15];
    const CH_TO_MOD_OFF: [u8; 9] = [0x00, 0x01, 0x02, 0x08, 0x09, 0x0A, 0x10, 0x11, 0x12];

    fn setup_2op_tone(opl: &mut Opl, bank: u8, ch: u8, waveform: u8) {
        let m = CH_TO_MOD_OFF[usize::from(ch)];
        let c = CH_TO_CARRIER_OFF[usize::from(ch)];
        opl.write_reg(bank, 0x20 + m, 0x21); // EGT=1, MULT=1
        opl.write_reg(bank, 0x40 + m, 0x3F); // Silent modulator
        opl.write_reg(bank, 0x60 + m, 0xF0);
        opl.write_reg(bank, 0x80 + m, 0x0F);

        opl.write_reg(bank, 0x20 + c, 0x21); // EGT=1, MULT=1
        opl.write_reg(bank, 0x40 + c, 0x00); // Carrier TL=0
        opl.write_reg(bank, 0x60 + c, 0xF0); // Instant AR=15, DR=0
        opl.write_reg(bank, 0x80 + c, 0x0F); // SL=0, RR=15
        opl.write_reg(bank, 0xE0 + c, waveform);
        opl.write_reg(bank, 0xC0 + ch, 0x30); // OPL3 L+R, FM mode
        opl.write_reg(bank, 0xA0 + ch, 0x41);
        opl.write_reg(bank, 0xB0 + ch, 0x31); // Key-on, Block 4, Fnum 0x141
    }

    #[test]
    fn all_four_variants_synthesize_bounded_audio() {
        for variant in
            [OplVariant::Ym3526, OplVariant::Ym3812, OplVariant::Y8950, OplVariant::Ymf262]
        {
            let mut opl = Opl::new(variant);
            if variant == OplVariant::Ymf262 {
                opl.write_reg(1, 0x05, 0x01); // Enable OPL3 mode
            }
            setup_2op_tone(&mut opl, 0, 0, 0);
            let mut peak = 0i32;
            for _ in 0..300 {
                let (l, r) = opl.step_sample_stereo();
                peak = peak.max(i32::from(l).abs()).max(i32::from(r).abs());
            }
            assert!(peak > 1000 && peak <= 32767, "{variant:?} peak out of range: {peak}");
        }
    }

    /// How much of harmonic `n` of a voice of `period` samples there is in `samples`.
    fn harmonic(samples: &[f64], n: f64, period: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (i, v) in samples.iter().enumerate() {
            let angle = std::f64::consts::TAU * n * i as f64 / period;
            (re, im) = (re + v * angle.cos(), im + v * angle.sin());
        }
        (re * re + im * im).sqrt() * 2.0 / samples.len() as f64
    }

    #[test]
    fn a_modulator_at_full_level_turns_the_carrier_by_four_cycles() {
        // A modulator 18 dB down turns it by half a cycle either way. The sine of a sine has Bessel functions
        // of that angle as its harmonics: the n-th is J(n-1) with J(n+1) added or taken away.
        let mut opl = Opl::ym3812();
        setup_2op_tone(&mut opl, 0, 0, 0);
        opl.write_reg(0, 0x40, 0x18);
        opl.write_reg(0, 0xA0, 0x00);
        opl.write_reg(0, 0xB0, 0x32); // F-number 0x200, block 4: 128 samples a cycle
        let samples: Vec<f64> = (0..12_800).map(|_| f64::from(opl.step_sample())).collect();
        let level = |n| harmonic(&samples[1_280..], n, 128.0);
        let full = 4_084.0;
        for (n, want) in [(1.0, 0.795), (2.0, 0.613), (3.0, 0.330), (4.0, 0.391)] {
            let got = level(n) / full;
            assert!((got - want).abs() < 0.02, "harmonic {n}: {got:.3}, not {want}");
        }
    }

    #[test]
    fn waveforms_differ_across_opl1_opl2_and_opl3() {
        // OPL1 ignores waveform select (always sine).
        let mut opl1_a = Opl::ym3526();
        let mut opl1_b = Opl::ym3526();
        setup_2op_tone(&mut opl1_a, 0, 0, 0);
        setup_2op_tone(&mut opl1_b, 0, 0, 2);
        for _ in 0..200 {
            assert_eq!(opl1_a.step_sample(), opl1_b.step_sample());
        }

        // OPL2 enables 4 distinct waveforms when $01 bit 5 (WSE) is set.
        let mut opl2_waves = Vec::new();
        for wf in 0..4u8 {
            let mut opl = Opl::ym3812();
            opl.write_reg(0, 0x01, 0x20); // WSE = 1
            setup_2op_tone(&mut opl, 0, 0, wf);
            let samples: Vec<i16> = (0..256).map(|_| opl.step_sample()).collect();
            assert!(samples.iter().any(|&s| s != 0), "OPL2 wf {wf} silent");
            opl2_waves.push(samples);
        }
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert_ne!(opl2_waves[i], opl2_waves[j], "OPL2 wf {i} == wf {j}");
            }
        }
        // Half-sine (wf 1) must never go negative.
        assert!(opl2_waves[1].iter().all(|&s| s >= 0));

        // OPL3 enables all 8 distinct waveforms when NEW mode is set.
        let mut opl3_waves = Vec::new();
        for wf in 0..8u8 {
            let mut opl = Opl::ymf262();
            opl.write_reg(1, 0x05, 0x01); // OPL3 NEW mode
            setup_2op_tone(&mut opl, 0, 0, wf);
            let samples: Vec<i16> = (0..256).map(|_| opl.step_sample()).collect();
            assert!(samples.iter().any(|&s| s != 0), "OPL3 wf {wf} silent");
            opl3_waves.push(samples);
        }
        for i in 0..8 {
            for j in (i + 1)..8 {
                assert_ne!(opl3_waves[i], opl3_waves[j], "OPL3 wf {i} == wf {j}");
            }
        }
    }

    #[test]
    fn opl3_bank1_stereo_panning_and_four_op_pairs_work() {
        let mut opl = Opl::ymf262();
        opl.write_reg(1, 0x05, 0x01); // Enable OPL3 mode
        setup_2op_tone(&mut opl, 1, 2, 0); // Bank 1 channel 2 -> global ch 11
        opl.write_reg(1, 0xC2, 0x10); // Left only (CHA)

        let mut peak_l = 0i32;
        let mut peak_r = 0i32;
        for _ in 0..200 {
            let (l, r) = opl.step_sample_stereo();
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l > 1000 && peak_r == 0, "OPL3 left-only pan failed: {peak_l}/{peak_r}");

        opl.write_reg(1, 0xC2, 0x20); // Right only (CHB)
        peak_l = 0;
        peak_r = 0;
        for _ in 0..200 {
            let (l, r) = opl.step_sample_stereo();
            peak_l = peak_l.max(i32::from(l).abs());
            peak_r = peak_r.max(i32::from(r).abs());
        }
        assert!(peak_l == 0 && peak_r > 1000, "OPL3 right-only pan failed: {peak_l}/{peak_r}");

        // Test all 4 OPL3 4-op algorithms on pair 0 (Ch 0 + Ch 3).
        for algo in 0..4u8 {
            let mut opl = Opl::ymf262();
            opl.write_reg(1, 0x05, 0x01);
            opl.write_reg(1, 0x04, 0x01); // Pair Ch 0 + Ch 3
            for off in [0x00, 0x03, 0x08, 0x0B] {
                opl.write_reg(0, 0x20 + off, 0x21);
                opl.write_reg(0, 0x40 + off, 0x04);
                opl.write_reg(0, 0x60 + off, 0xF0);
                opl.write_reg(0, 0x80 + off, 0x0F);
            }
            opl.write_reg(0, 0xC0, 0x30 | ((algo >> 1) & 1));
            opl.write_reg(0, 0xC3, 0x30 | (algo & 1));
            opl.write_reg(0, 0xA0, 0x80);
            opl.write_reg(0, 0xB0, 0x31);
            let mut peak = 0i32;
            for _ in 0..250 {
                let (l, _) = opl.step_sample_stereo();
                peak = peak.max(i32::from(l).abs());
            }
            assert!(peak > 500, "OPL3 4-op algo {algo} produced silent audio");
        }
    }

    #[test]
    fn rhythm_mode_instruments_all_produce_audio() {
        for &(bit, name) in &[(0x10, "BD"), (0x08, "SD"), (0x04, "TOM"), (0x02, "TC"), (0x01, "HH")]
        {
            let mut opl = Opl::ym3812();
            // Configure channels 6, 7, 8 operators with instant attack and full volume.
            for ch in 6..=8usize {
                for off in [CH_TO_MOD_OFF[ch], CH_TO_CARRIER_OFF[ch]] {
                    opl.write_reg(0, 0x20 + off, 0x21);
                    opl.write_reg(0, 0x40 + off, 0x00);
                    opl.write_reg(0, 0x60 + off, 0xF0);
                    opl.write_reg(0, 0x80 + off, 0x0F);
                }
                opl.write_reg(0, 0xA0 + ch as u8, 0x80);
                opl.write_reg(0, 0xB0 + ch as u8, 0x11); // Block 4, key_on = 0 (rhythm triggers)
            }
            opl.write_reg(0, 0xBD, 0x20 | bit); // Rhythm mode + instrument key-on
            let mut peak = 0i32;
            for _ in 0..250 {
                peak = peak.max(i32::from(opl.step_sample()).abs());
            }
            assert!(peak > 500, "rhythm instrument {name} was silent: peak={peak}");
        }
    }

    #[test]
    fn timers_overflow_assert_irq_and_reset() {
        let mut opl = Opl::ym3812();
        assert!(!opl.irq());
        assert_eq!(opl.read_status(), 0x00);

        // Timer 1 reload = 254 -> 2 * 4 = 8 samples.
        opl.write_reg(0, 0x02, 254);
        opl.write_reg(0, 0x04, 0x01); // Start Timer 1, unmasked
        for _ in 0..7 {
            opl.step_sample();
        }
        assert!(!opl.irq());
        opl.step_sample();
        assert!(opl.irq());
        assert_eq!(opl.read_status(), 0xC0); // IRQ + T1

        // Reset IRQ ($04 bit 7).
        opl.write_reg(0, 0x04, 0x80);
        assert!(!opl.irq());
        assert_eq!(opl.read_status(), 0x00);

        // Timer 2 reload = 255 -> 1 * 16 = 16 samples, mask Timer 1.
        opl.write_reg(0, 0x03, 255);
        opl.write_reg(0, 0x04, 0x42); // Mask T1, Start T2
        for _ in 0..15 {
            opl.step_sample();
        }
        assert!(!opl.irq());
        opl.step_sample();
        assert!(opl.irq());
        assert_eq!(opl.read_status(), 0xA0); // IRQ + T2
    }

    #[test]
    fn y8950_delta_t_adpcm_decodes_and_sets_eos_flag() {
        let mut opl = Opl::y8950();
        // 64 bytes of alternating positive/negative ADPCM nibbles.
        let mut rom = [0u8; 64];
        for (i, b) in rom.iter_mut().enumerate() {
            *b = if i & 1 == 0 { 0x65 } else { 0xE3 };
        }
        opl.write_reg(0, 0x08, 0x00); // 32-byte address granularity
        opl.write_reg(0, 0x09, 0x00); // Start = 0x0000 (byte 0)
        opl.write_reg(0, 0x0A, 0x00);
        opl.write_reg(0, 0x0B, 0x01); // Stop = 0x0001 (byte 63)
        opl.write_reg(0, 0x0C, 0x00);
        opl.write_reg(0, 0x10, 0x00); // Delta-N = 0x8000 (half native rate)
        opl.write_reg(0, 0x11, 0x80);
        opl.write_reg(0, 0x12, 0xFF); // Full volume
        opl.write_reg(0, 0x07, 0x80); // Start playback (non-repeating)

        let mut peak = 0i32;
        for _ in 0..300 {
            let s = opl.step_sample_with_rom(&rom);
            peak = peak.max(i32::from(s).abs());
        }
        assert!(peak > 200, "Y8950 ADPCM should produce audible output, peak={peak}");
        assert!(!opl.adpcm.playing, "Y8950 ADPCM should stop at end address");
        assert_eq!(opl.read_status() & 0x90, 0x90, "Y8950 EOS + IRQ flags should be set");
    }

    #[test]
    fn state_save_load_is_bit_exact_deterministic() {
        let mut opl = Opl::ymf262();
        opl.write_reg(1, 0x05, 0x01);
        setup_2op_tone(&mut opl, 0, 0, 3);
        setup_2op_tone(&mut opl, 1, 1, 6);
        opl.write_reg(0, 0x02, 240);
        opl.write_reg(0, 0x04, 0x01);
        for _ in 0..200 {
            opl.step_sample_stereo();
        }

        let mut io = StateIo::save();
        opl.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Opl::ym3526();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored.variant(), OplVariant::Ymf262);

        for i in 0..400 {
            assert_eq!(opl.step_sample_stereo(), restored.step_sample_stereo(), "sample {i}");
            assert_eq!(opl.read_status(), restored.read_status(), "status {i}");
        }

        // Invalid variant fails loading.
        let mut bad = Opl::ym3812();
        let mut io = StateIo::save();
        bad.state(&mut io);
        let mut raw = io.into_bytes();
        raw[10] = 99;
        let mut target = Opl::ym3812();
        let mut io = StateIo::load(raw);
        target.state(&mut io);
        assert!(io.failed().is_some());
    }

    #[test]
    fn state_layout_matches_v2() {
        let mut io = StateIo::probe();
        Opl::ym3812().state(&mut io);
        assert_eq!(io.shape_hash(), 3_732_171_662_184_714_400, "{}", io.shape());
    }

    #[test]
    fn a_version_1_state_holds_its_notes() {
        let mut opl = Opl::ym3812();
        setup_2op_tone(&mut opl, 0, 0, 0);
        opl.channels[0].ops[0].out_prev = [100, -100];
        for _ in 0..100 {
            opl.step_sample();
        }
        let mut io = StateIo::save();
        io.section(*b"YOPL", 1, |io, version| opl.state_as(io, version));
        let mut loaded = Opl::ym3812();
        let mut io = StateIo::load(io.into_bytes());
        loaded.state(&mut io);
        assert!(io.failed().is_none(), "{:?}", io.failed());
        let before = opl.channels[0].ops[1].phase;
        loaded.step_sample();
        opl.step_sample();
        assert!(before != 0 && loaded.channels[0].ops[1].phase == opl.channels[0].ops[1].phase);
    }

    /// Both operators' registers 20, 40, 60, 80 and E0, then channel 0's C0 and its key.
    fn play(opl: &mut Opl, modulator: [u8; 5], carrier: [u8; 5], c0: u8, fnum: u16, block: u8) {
        opl.write_reg(0, 0x01, 0x20);
        for (slot, regs) in [(0, modulator), (3, carrier)] {
            for (base, val) in [0x20, 0x40, 0x60, 0x80, 0xE0].into_iter().zip(regs) {
                opl.write_reg(0, base + slot, val);
            }
        }
        opl.write_reg(0, 0xC0, c0);
        opl.write_reg(0, 0xA0, fnum as u8);
        opl.write_reg(0, 0xB0, 0x20 | block << 2 | (fnum >> 8) as u8);
    }

    /// The next 24 samples from the first that is not 0.
    fn heard(opl: &mut Opl) -> Vec<i16> {
        let mut samples = (0..1_000).map(|_| opl.step_sample()).skip_while(|&v| v == 0);
        samples.by_ref().take(24).collect()
    }

    /// The samples are those of MAME 0.289's YM3812, recorded at the chip's own rate from the same
    /// register writes and at a level where its DAC keeps every bit.
    #[test]
    fn voices_are_mames_to_the_bit() {
        let mut opl = Opl::ym3812();
        let quiet = [0x21, 0x20, 0xF0, 0x0F, 0];
        play(&mut opl, [0x21, 0, 0xF0, 0x0F, 0], quiet, 0x0A, 0x2F3, 4);
        let feedback = [
            18, 240, 64, -233, 3, -198, 115, -253, -87, -249, -187, 89, 194, 21, -103, 71, 176,
            -121, 219, 246, 239, 254, 255, 243,
        ];
        assert_eq!(heard(&mut opl), feedback);

        let mut opl = Opl::ym3812();
        let quiet = |mult: u8| [0x20 | mult, 0x28, 0xF0, 0x0F, 0];
        play(&mut opl, quiet(2), quiet(1), 0x01, 0x2F3, 5);
        let added = [
            18, 72, 123, 167, 200, 223, 233, 230, 216, 191, 158, 119, 79, 39, 4, -26, -47, -60,
            -64, -59, -48, -32, -13, 5,
        ];
        assert_eq!(heard(&mut opl), added);

        let mut opl = Opl::ym3812();
        for slot in [0x10, 0x13] {
            for (base, val) in [(0x20, 0x21), (0x40, 0x28), (0x60, 0xF0), (0x80, 0x0F)] {
                opl.write_reg(0, base + slot, val);
            }
        }
        opl.write_reg(0, 0xB6, 0x12);
        opl.write_reg(0, 0xBD, 0x30);
        let drum = [
            22, 44, 66, 88, 108, 128, 146, 162, 180, 192, 206, 218, 228, 236, 242, 248, 250, 254,
            254, 254, 252, 250, 246, 240,
        ];
        assert_eq!(heard(&mut opl), drum);
    }

    #[test]
    fn the_hi_hat_is_at_its_outer_phase_when_phase_bit_and_noise_differ() {
        let mut opl = Opl::ym3812();
        for (reg, val) in [(0x31, 0x21), (0x51, 0), (0x71, 0xF0), (0x91, 0x0F), (0xBD, 0x21)] {
            opl.write_reg(0, reg, val);
        }
        // The pitches are 0, so the phase bit stays 0 and only the noise is heard.
        for _ in 0..200 {
            let out = opl.step_sample();
            let noise = opl.noise_lfsr & 1 == 0;
            assert_eq!(out, if noise { 7_824 } else { 2_584 });
        }
    }

    #[test]
    fn a_key_let_go_and_pressed_between_two_samples_starts_the_note_again() {
        let mut opl = Opl::ym3812();
        play(&mut opl, [0x21, 0x3F, 0xF0, 0x0F, 0], [0x21, 0, 0xF8, 0x4F, 0], 0, 0x200, 4);
        for _ in 0..1_000 {
            opl.step_sample();
        }
        assert!(opl.channels[0].ops[1].env_level > 0);
        opl.write_reg(0, 0xB0, 0x12);
        opl.write_reg(0, 0xB0, 0x32);
        opl.step_sample();
        assert_eq!(opl.channels[0].ops[1].env_level, 0);
    }

    #[test]
    fn an_attack_under_way_stands_still_at_the_rates_that_need_no_time() {
        let mut opl = Opl::ym3812();
        play(&mut opl, [0x21, 0x3F, 0xF0, 0x0F, 0], [0x21, 0, 0x40, 0x0F, 0], 0, 0x200, 4);
        for _ in 0..2_000 {
            opl.step_sample();
        }
        let level = opl.channels[0].ops[1].env_level;
        assert!((1..511).contains(&level));
        opl.write_reg(0, 0x63, 0xF0);
        for _ in 0..2_000 {
            opl.step_sample();
        }
        assert_eq!(opl.channels[0].ops[1].env_level, level);
    }

    fn measure_zero_crossing_hz(samples: &[i16], sample_rate: f64) -> f64 {
        let mut crossings = Vec::new();
        for i in 1..samples.len() {
            if samples[i - 1] <= 0 && samples[i] > 0 {
                let frac = f64::from(-samples[i - 1])
                    / f64::from(i32::from(samples[i]) - i32::from(samples[i - 1]));
                crossings.push((i - 1) as f64 + frac);
            }
        }
        assert!(crossings.len() >= 4, "too few rising zero crossings: {}", crossings.len());
        let span = crossings.last().unwrap() - crossings.first().unwrap();
        let cycles = (crossings.len() - 1) as f64;
        cycles * sample_rate / span
    }

    #[test]
    fn measured_pitch_matches_opl_datasheet_formula() {
        // Yamaha OPL formula: f_out = (fnum * fs / 2^20) * 2^block * mult
        // At fs = 3,579,545 / 72 = 49,715.9028 Hz:
        // block=4, fnum=577, mult=1 -> 437.715 Hz (not 875.43 Hz!).
        let cases: &[(u8, u16, u8, f64)] = &[
            (4, 577, 1, 577.0 * 16.0 * 1.0 * NATIVE_SAMPLE_RATE / 1_048_576.0),
            (4, 577, 0, 577.0 * 16.0 * 0.5 * NATIVE_SAMPLE_RATE / 1_048_576.0),
            (4, 577, 2, 577.0 * 16.0 * 2.0 * NATIVE_SAMPLE_RATE / 1_048_576.0),
            (5, 577, 1, 577.0 * 32.0 * 1.0 * NATIVE_SAMPLE_RATE / 1_048_576.0),
            (3, 580, 1, 580.0 * 8.0 * 1.0 * NATIVE_SAMPLE_RATE / 1_048_576.0),
        ];

        for &(block, fnum, mult, expected_hz) in cases {
            let mut opl = Opl::ym3812();
            opl.write_reg(0, 0x20, 0x20 | mult);
            opl.write_reg(0, 0x40, 0x3F); // Silent modulator
            opl.write_reg(0, 0x60, 0xF0);
            opl.write_reg(0, 0x80, 0x0F);

            opl.write_reg(0, 0x23, 0x20 | mult); // Carrier: EGT=1, MULT=mult
            opl.write_reg(0, 0x43, 0x00); // TL=0
            opl.write_reg(0, 0x63, 0xF0); // Instant attack, DR=0
            opl.write_reg(0, 0x83, 0x0F); // SL=0, RR=15
            opl.write_reg(0, 0xC0, 0x00); // FM mode
            opl.write_reg(0, 0xA0, (fnum & 0xFF) as u8);
            opl.write_reg(0, 0xB0, 0x20 | ((block & 7) << 2) | ((fnum >> 8) as u8 & 3));

            let samples: Vec<i16> = (0..4096).map(|_| opl.step_sample()).collect();
            let measured = measure_zero_crossing_hz(&samples[64..], NATIVE_SAMPLE_RATE);
            let rel_err = (measured - expected_hz).abs() / expected_hz;
            assert!(
                rel_err < 0.005,
                "block={block} fnum={fnum} mult={mult}: measured {measured:.2} Hz, expected {expected_hz:.2} Hz"
            );
        }
    }

    #[test]
    fn envelope_decay_and_attack_match_opl_datasheet_times() {
        // Yamaha YM3812 Application Manual 0..90 dB (480 steps) decay times at fs = 49,715.9 Hz:
        // DR=8 -> 306.88 ms, DR=10 -> 76.72 ms, DR=12 -> 19.18 ms,
        // DR=13 -> 9.59 ms, DR=14 -> 4.79 ms, DR=15 -> 2.40 ms.
        let cases: &[(u8, f64)] =
            &[(8, 306.88), (10, 76.72), (12, 19.18), (13, 9.59), (14, 4.79), (15, 2.40)];

        for &(dr, expected_ms) in cases {
            let mut opl = Opl::ym3812();
            opl.write_reg(0, 0x23, 0x21); // EGT=1, KSR=0, MULT=1
            opl.write_reg(0, 0x43, 0x00); // TL=0
            opl.write_reg(0, 0x63, 0xF0 | dr); // AR=15 (instant), DR=dr
            opl.write_reg(0, 0x83, 0xF0); // SL=15 (496 steps), RR=0
            opl.write_reg(0, 0xA0, 0x00);
            opl.write_reg(0, 0xB0, 0x20); // Key-on, block=0, fnum=0 (ksr_val=0)

            opl.step_sample();
            let mut samples = 1u32;
            while opl.channels[0].ops[1].env_level < 480 && samples < 100_000 {
                opl.step_sample();
                samples += 1;
            }
            assert!(
                opl.channels[0].ops[1].env_level >= 480,
                "DR={dr} failed to decay to 480 within 100k samples (stuck at {})",
                opl.channels[0].ops[1].env_level
            );
            let measured_ms = f64::from(samples) * 1000.0 / NATIVE_SAMPLE_RATE;
            let rel_err = (measured_ms - expected_ms).abs() / expected_ms;
            assert!(
                rel_err < 0.03,
                "DR={dr}: measured {measured_ms:.2} ms, expected {expected_ms:.2} ms"
            );
        }

        // Verify attack time at AR=12 (~1.38 ms) and AR=8 (~22.08 ms).
        for &(ar, expected_ms) in &[(8u8, 22.08f64), (12u8, 1.38f64)] {
            let mut opl = Opl::ym3812();
            opl.write_reg(0, 0x23, 0x21);
            opl.write_reg(0, 0x43, 0x00);
            opl.write_reg(0, 0x63, ar << 4); // AR=ar, DR=0
            opl.write_reg(0, 0x83, 0x00);
            opl.write_reg(0, 0xA0, 0x00);
            opl.write_reg(0, 0xB0, 0x20);

            let mut samples = 0u32;
            while opl.channels[0].ops[1].env_level > 0 && samples < 10_000 {
                opl.step_sample();
                samples += 1;
            }
            assert_eq!(opl.channels[0].ops[1].env_level, 0, "AR={ar} did not complete attack");
            let measured_ms = f64::from(samples) * 1000.0 / NATIVE_SAMPLE_RATE;
            let rel_err = (measured_ms - expected_ms).abs() / expected_ms;
            assert!(
                rel_err < 0.06,
                "AR={ar}: measured {measured_ms:.2} ms, expected {expected_ms:.2} ms"
            );
        }

        // Percussive mode (EGT=0) with SL=0 and DR=0 must transition immediately to Sustain
        // and decay at RR rather than sticking at env_level=0 forever.
        let mut opl = Opl::ym3812();
        opl.write_reg(0, 0x23, 0x01); // EGT=0 (percussive), MULT=1
        opl.write_reg(0, 0x63, 0xF0); // AR=15, DR=0
        opl.write_reg(0, 0x83, 0x0F); // SL=0, RR=15
        opl.write_reg(0, 0xB0, 0x20);
        for _ in 0..200 {
            opl.step_sample();
        }
        assert_eq!(opl.channels[0].ops[1].env_state, EnvState::Off);
        assert_eq!(opl.channels[0].ops[1].env_level, 511);
    }

    #[test]
    fn key_scale_level_matches_opl_datasheet_across_all_settings() {
        let tables = OplTables::build();
        // Pitch-invariance check: (block=7, fnum>>6 == 1) and (block=4, fnum>>6 == 8) have the
        // same pitch (64 * 2^7 == 512 * 2^4) and must yield identical KSL attenuation (18.0 dB = 96 steps at 6 dB/oct).
        assert_eq!(tables.key_scale_level(3, 7, 0x040), 96);
        assert_eq!(tables.key_scale_level(3, 4, 0x200), 96);
        // Block 4, fnum>>6 == 1 is the 0 dB floor; block 7, fnum>>6 == 15 is 42.0 dB (224 steps).
        assert_eq!(tables.key_scale_level(3, 4, 0x040), 0);
        assert_eq!(tables.key_scale_level(3, 7, 0x3C0), 224);
        // Verify all 4 KSL settings at (block=7, fnum>>6 == 15): 0, 3.0, 1.5, 6.0 dB/oct.
        assert_eq!(tables.key_scale_level(0, 7, 0x3C0), 0); // 0.0 dB/oct
        assert_eq!(tables.key_scale_level(1, 7, 0x3C0), 112); // 3.0 dB/oct (21.0 dB)
        assert_eq!(tables.key_scale_level(2, 7, 0x3C0), 56); // 1.5 dB/oct (10.5 dB)
        assert_eq!(tables.key_scale_level(3, 7, 0x3C0), 224); // 6.0 dB/oct (42.0 dB)
    }
}
