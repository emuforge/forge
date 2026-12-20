//! One of the 48 slots: its registers, envelope, LFO and pitch.

use crate::tables::{Tables, lfo_step};

/// The loudest envelope level, in its units of 1/65536 of 0.375 dB.
pub(crate) const LOUDEST: i32 = 255 << 16;
/// Where an attack starts: 60 dB down.
const ATTACK_FROM: i32 = (255 - 160) << 16;

/// The envelope's part.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Silent, until the next key on.
    #[default]
    Off,
    /// Up to the loudest level.
    Attack,
    /// Down to the decay 1 level.
    Decay1,
    /// On down while the key is held.
    Decay2,
    /// Down after key off.
    Release,
}

/// A slot's registers as written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(missing_docs)]
pub struct Registers {
    pub key: bool,
    pub ext_out: u8,
    pub lfo_freq: u8,
    pub lfo_wave: u8,
    pub pms: u8,
    pub ams: u8,
    pub detune: u8,
    pub multiple: u8,
    pub total_level: u8,
    pub key_scale: u8,
    pub attack: u8,
    pub decay1: u8,
    pub decay2: u8,
    pub decay1_level: u8,
    pub release: u8,
    pub block: u8,
    /// `FNS`; its upper bits and the block are taken when the lower ones are written.
    pub fns: u16,
    pub block_latch: u8,
    pub fns_latch: u8,
    pub feedback: u8,
    pub waveform: u8,
    pub accumulate: bool,
    pub algorithm: u8,
    /// Attenuation steps for output channels 0 to 3.
    pub levels: [u8; 4],
}

impl Default for Registers {
    fn default() -> Self {
        Self {
            key: false,
            ext_out: 0,
            lfo_freq: 0,
            lfo_wave: 0,
            pms: 0,
            ams: 0,
            detune: 0,
            multiple: 0,
            total_level: 127,
            key_scale: 0,
            attack: 0,
            decay1: 0,
            decay2: 0,
            decay1_level: 0,
            release: 0,
            block: 0,
            fns: 0,
            block_latch: 0,
            fns_latch: 0,
            feedback: 0,
            waveform: 0,
            accumulate: false,
            algorithm: 0,
            levels: [15; 4],
        }
    }
}

/// A slot: its registers and what they are doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Slot {
    /// The registers.
    pub regs: Registers,
    /// The envelope's part.
    pub phase: Phase,
    /// The envelope's level.
    pub(crate) level: i32,
    /// Level units a sample for decay 1, decay 2 and release, set at key on.
    pub(crate) slopes: [i32; 4],
    /// Position in the waveform, 1/65536 of an entry or of a sample.
    pub(crate) pos: u64,
    /// The LFO's position, a turn in 32 bits.
    pub(crate) lfo: u32,
    /// Step of `pos` a sample: derived from the registers.
    pub(crate) step: u32,
    pub(crate) lfo_step: u32,
    /// The last two outputs, for feedback.
    pub(crate) last: [i32; 2],
}

/// The external waveform.
pub(crate) const EXTERNAL: u8 = 7;

/// The key code: the block, with two bits from where `fns` lies in its octave.
fn key_code(r: &Registers) -> u8 {
    let (fns, marks) = if r.waveform == EXTERNAL {
        (r.fns & 0x7ff, [0x100, 0x300, 0x500])
    } else {
        (r.fns, [0x780, 0x900, 0xa80])
    };
    let part = marks.iter().filter(|&&m| fns >= m).count() as u8;
    // Blocks 8 to 15 are octaves below 0, only for the external waveform; they count from 0
    // as the others do.
    (r.block & 7) << 2 | part
}

/// What the key scale adds to an envelope rate: at most 31.
fn key_scale(setting: u8, code: u8) -> u8 {
    let more = match setting {
        0 => 0,
        1 => code >> 3,
        2 => code >> 2,
        3 => code >> 1,
        4 => code,
        5 => code + 2,
        6 => code + 4,
        _ => code + 8,
    };
    more.min(31)
}

impl Slot {
    /// A slot after reset.
    pub(crate) fn new() -> Self {
        let mut slot = Self::default();
        slot.set_lfo();
        slot
    }

    /// Works out the pitch step from the registers; `rate` is the external waveform's shift for
    /// its sampling rate.
    pub(crate) fn set_step(&mut self, rate: u8) {
        let r = &self.regs;
        let base = if r.waveform == EXTERNAL {
            // 1 to 2 times the sampling rate, in octaves from -8 to 7.
            let mantissa = u64::from(r.fns & 0x7ff | 0x800) << 5 << 8;
            let octave = if r.block & 8 != 0 { 16 - r.block } else { 0 };
            let up = if r.block & 8 == 0 { r.block } else { 0 };
            (mantissa << up >> octave >> rate) as u32 as u64
        } else if r.block & 8 == 0 {
            ((u64::from(r.fns) << r.block) * 32) << 8
        } else {
            ((u64::from(r.fns) * 32) << 8) >> (16 - r.block)
        };
        let step = match r.multiple {
            0 => base >> 1,
            n => base * u64::from(n),
        };
        self.step = u32::try_from(step >> 8).unwrap_or(u32::MAX);
    }

    pub(crate) fn set_lfo(&mut self) {
        self.lfo_step = lfo_step(self.regs.lfo_freq);
    }

    /// Key on: the waveform, the LFO and the envelope start.
    pub(crate) fn key_on(&mut self, tables: &Tables) {
        self.pos = 0;
        self.lfo = 0;
        self.last = [0; 2];
        let r = &self.regs;
        let scale = key_scale(r.key_scale, key_code(r));
        let rate = |setting: u8, by: u8| usize::from((setting * by + scale).min(63));
        let decay =
            |rate: usize, levels: i32| (f64::from(levels << 16) / tables.decay[rate]) as i32;
        // Decay 1 reaches its level in the time that the rate gives for the whole range.
        let floor = i32::from(r.decay1_level) * 16;
        self.slopes = [
            tables.attack[rate(r.attack, 2)] as i32,
            decay(rate(r.decay1, 2), floor),
            decay(rate(r.decay2, 2), 255),
            decay(rate(r.release, 4), 255),
        ];
        self.level = if self.slopes[0] >= LOUDEST { LOUDEST } else { ATTACK_FROM };
        self.phase = Phase::Attack;
    }

    pub(crate) fn key_off(&mut self) {
        if self.phase != Phase::Off {
            self.phase = Phase::Release;
        }
    }

    /// One sample of the envelope.
    #[inline(always)]
    pub(crate) fn step_envelope(&mut self) {
        match self.phase {
            Phase::Off => {}
            Phase::Attack => {
                self.level += self.slopes[0];
                if self.level >= LOUDEST {
                    self.level = LOUDEST;
                    self.phase = Phase::Decay1;
                }
            }
            Phase::Decay1 => {
                self.level -= self.slopes[1];
                if self.level >> 16 <= 255 - i32::from(self.regs.decay1_level) * 16 {
                    self.phase = Phase::Decay2;
                }
            }
            Phase::Decay2 | Phase::Release => {
                self.level -= self.slopes[if self.phase == Phase::Decay2 { 2 } else { 3 }];
                if self.level <= 0 {
                    self.level = 0;
                    self.phase = Phase::Off;
                }
            }
        }
    }

    /// The slot's gain now, 16 bits after the point.
    #[inline(always)]
    pub(crate) fn gain(&self, tables: &Tables) -> i32 {
        let mut gain = u64::from(tables.envelope[(self.level >> 16) as usize & 255]);
        if self.regs.ams != 0 && self.regs.lfo_wave != 0 {
            /// Attenuation at the LFO's lowest point, as a share of the level.
            const DEPTH: [u64; 4] = [0, 33_124, 16_742, 4277];
            let lfo =
                tables.tremolo[usize::from(self.regs.lfo_wave & 3)][(self.lfo >> 24) as usize];
            let depth = (u64::from(lfo) * DEPTH[usize::from(self.regs.ams & 3)]) >> 16;
            gain -= (gain * depth) >> 16;
        }
        ((gain * u64::from(tables.total[usize::from(self.regs.total_level & 127)])) >> 16) as i32
    }

    /// One sample of the LFO, which moves before the sample is made.
    #[inline(always)]
    pub(crate) fn step_lfo(&mut self) {
        self.lfo = self.lfo.wrapping_add(self.lfo_step);
    }

    /// One sample of pitch.
    #[inline(always)]
    pub(crate) fn advance(&mut self, tables: &Tables) {
        let mut step = u64::from(self.step);
        let r = &self.regs;
        if r.pms != 0 {
            let factor = tables.vibrato[usize::from(r.pms & 7)][usize::from(r.lfo_wave & 3)]
                [(self.lfo >> 24) as usize];
            step = (step * u64::from(factor)) >> 16;
        }
        self.pos += step;
    }
}
