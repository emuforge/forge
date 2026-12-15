//! Yamaha YM2610 ADPCM-A (6 fixed-rate 18.5 kHz channels) and ADPCM-B
//! (1 variable-rate Delta-T channel).
//!
//! Sources: NeoGeo Development Wiki (`wiki.neogeodev.org`), "YM2610" and
//! "ADPCM codecs".

/// 49-entry Yamaha ADPCM-A step size table (NeoGeo Development Wiki, "ADPCM codecs").
const ADPCM_A_STEP: [i32; 49] = [
    16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130,
    143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449, 494, 544, 598, 658, 724, 796,
    876, 963, 1060, 1166, 1282, 1411, 1552,
];

/// ADPCM-A step index adjustments indexed by lower 3 bits of nibble.
const ADPCM_A_ADJ: [i32; 8] = [-1, -1, -1, -1, 2, 5, 7, 9];

/// Yamaha Delta-T (ADPCM-B) step scale factors (64 = 1.0x).
const ADPCM_B_SCALE: [i32; 8] = [57, 57, 57, 57, 77, 102, 128, 153];

/// Single ADPCM-A channel state.
#[derive(Debug, Clone)]
pub struct AdpcmAChannel {
    /// True while playing.
    pub playing: bool,
    /// Left pan enable.
    pub pan_l: bool,
    /// Right pan enable.
    pub pan_r: bool,
    /// Channel volume level (0..=31; 31 = loudest, -0.75 dB per step down).
    pub level: u8,
    /// Start address register (256-byte units, 16-bit).
    pub start_reg: u16,
    /// End address register (256-byte units, 16-bit).
    pub end_reg: u16,
    /// Current byte address in ADPCM-A ROM/RAM.
    pub cur_addr: u32,
    /// End byte address (inclusive).
    pub end_addr: u32,
    /// True when reading the low nibble of `cur_addr`; false for high nibble.
    pub low_nibble: bool,
    /// 12-bit signed accumulator (-2048..=2047).
    pub acc: i32,
    /// Step index (0..=48).
    pub step_idx: i32,
    /// Current output sample.
    pub sample: i32,
}

impl Default for AdpcmAChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl AdpcmAChannel {
    /// Create a silent ADPCM-A channel.
    pub const fn new() -> Self {
        Self {
            playing: false,
            pan_l: true,
            pan_r: true,
            level: 0,
            start_reg: 0,
            end_reg: 0,
            cur_addr: 0,
            end_addr: 0,
            low_nibble: false,
            acc: 0,
            step_idx: 0,
            sample: 0,
        }
    }

    /// Key on the channel at `start_reg << 8` through `(end_reg << 8) | 0xFF`.
    pub fn key_on(&mut self) {
        self.playing = true;
        self.cur_addr = u32::from(self.start_reg) << 8;
        self.end_addr = (u32::from(self.end_reg) << 8) | 0xFF;
        self.low_nibble = false;
        self.acc = 0;
        self.step_idx = 0;
        self.sample = 0;
    }

    /// Key off the channel immediately.
    pub fn key_off(&mut self) {
        self.playing = false;
        self.sample = 0;
    }

    /// Decode one 18.5 kHz sample from `rom`. Returns `true` if end-of-sample was reached.
    pub fn step(&mut self, rom: &[u8]) -> bool {
        if !self.playing {
            self.sample = 0;
            return false;
        }
        if rom.is_empty() {
            self.playing = false;
            self.sample = 0;
            return true;
        }
        let addr = self.cur_addr as usize;
        let len = rom.len();
        let byte = rom[if addr < len { addr } else { addr % len }];
        let nibble = if self.low_nibble { byte & 0x0F } else { byte >> 4 };

        let step = ADPCM_A_STEP[self.step_idx as usize];
        let mut delta = ((2 * i32::from(nibble & 7) + 1) * step) >> 3;
        if nibble & 8 != 0 {
            delta = -delta;
        }
        self.acc = (self.acc + delta).clamp(-2048, 2047);
        self.step_idx = (self.step_idx + ADPCM_A_ADJ[usize::from(nibble & 7)]).clamp(0, 48);
        self.sample = self.acc;

        if self.low_nibble {
            self.low_nibble = false;
            if self.cur_addr == self.end_addr {
                self.playing = false;
                return true;
            }
            // ADPCM-A increments within 1 MiB banks (upper 4 address bits fixed).
            self.cur_addr = (self.cur_addr & 0x00F0_0000) | ((self.cur_addr + 1) & 0x000F_FFFF);
        } else {
            self.low_nibble = true;
        }
        false
    }
}

/// Single variable-rate ADPCM-B (Delta-T) channel.
#[derive(Debug, Clone)]
pub struct AdpcmBChannel {
    /// True while playing.
    pub playing: bool,
    /// Loop playback when reaching end address.
    pub repeat: bool,
    /// Left pan enable.
    pub pan_l: bool,
    /// Right pan enable.
    pub pan_r: bool,
    /// Start address register (256-byte units).
    pub start_reg: u16,
    /// End address register (256-byte units).
    pub end_reg: u16,
    /// Delta-N frequency step (0..=65535 -> up to 55.555 kHz).
    pub delta_n: u16,
    /// Linear output volume (0..=255).
    pub level: u8,
    /// Current byte address in ADPCM-B ROM/RAM.
    pub cur_addr: u32,
    /// End byte address (inclusive).
    pub end_addr: u32,
    /// True when reading low nibble.
    pub low_nibble: bool,
    /// 16-bit fractional phase accumulator.
    pub phase: u32,
    /// 16-bit signed accumulator (-32768..=32767).
    pub acc: i32,
    /// Previous decoded sample for linear interpolation.
    pub prev_acc: i32,
    /// Adaptive step size (127..=24576).
    pub step_size: i32,
}

impl Default for AdpcmBChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl AdpcmBChannel {
    /// Create a silent ADPCM-B channel.
    pub const fn new() -> Self {
        Self {
            playing: false,
            repeat: false,
            pan_l: true,
            pan_r: true,
            start_reg: 0,
            end_reg: 0,
            delta_n: 0,
            level: 0,
            cur_addr: 0,
            end_addr: 0,
            low_nibble: false,
            phase: 0,
            acc: 0,
            prev_acc: 0,
            step_size: 127,
        }
    }

    /// Write `$10` control register (bit 7 = start, bit 4 = repeat, bit 0 = reset).
    pub fn write_control(&mut self, val: u8) {
        self.repeat = (val & 0x10) != 0;
        if val & 0x01 != 0 {
            self.playing = false;
            self.acc = 0;
            self.prev_acc = 0;
            self.step_size = 127;
            self.phase = 0;
        }
        if val & 0x80 != 0 {
            self.playing = true;
            self.cur_addr = u32::from(self.start_reg) << 8;
            self.end_addr = (u32::from(self.end_reg) << 8) | 0xFF;
            self.low_nibble = false;
            self.acc = 0;
            self.prev_acc = 0;
            self.step_size = 127;
            self.phase = 0;
        }
    }

    /// Advance ADPCM-B by one 55.555 kHz FM sample. Returns `(left, right, reached_eos)`.
    pub fn step(&mut self, rom: &[u8]) -> (i32, i32, bool) {
        if !self.playing {
            return (0, 0, false);
        }
        let mut eos = false;
        self.phase += u32::from(self.delta_n);
        if self.phase >= 0x1_0000 {
            self.phase &= 0xFFFF;
            if rom.is_empty() {
                self.playing = false;
                return (0, 0, true);
            }
            let addr = self.cur_addr as usize;
            let len = rom.len();
            let byte = rom[if addr < len { addr } else { addr % len }];
            let nibble = if self.low_nibble { byte & 0x0F } else { byte >> 4 };

            self.prev_acc = self.acc;
            let mut delta = ((2 * i32::from(nibble & 7) + 1) * self.step_size) >> 3;
            if nibble & 8 != 0 {
                delta = -delta;
            }
            self.acc = (self.acc + delta).clamp(-32768, 32767);
            self.step_size =
                ((self.step_size * ADPCM_B_SCALE[usize::from(nibble & 7)]) >> 6).clamp(127, 24576);

            if self.low_nibble {
                self.low_nibble = false;
                if self.cur_addr == self.end_addr {
                    eos = true;
                    if self.repeat {
                        self.cur_addr = u32::from(self.start_reg) << 8;
                        self.acc = 0;
                        self.prev_acc = 0;
                        self.step_size = 127;
                    } else {
                        self.playing = false;
                    }
                } else {
                    self.cur_addr = (self.cur_addr + 1) & 0x00FF_FFFF;
                }
            } else {
                self.low_nibble = true;
            }
        }

        // Linearly interpolate between previous and current sample by fractional phase.
        let interp = self.prev_acc + (((self.acc - self.prev_acc) * (self.phase as i32)) >> 16);
        let scaled = (interp * i32::from(self.level)) >> 8;
        let l = if self.pan_l { scaled } else { 0 };
        let r = if self.pan_r { scaled } else { 0 };
        (l, r, eos)
    }
}

/// Precomputed attenuation curve for ADPCM-A (6-bit master + 5-bit channel = 0..=94).
pub(crate) fn build_adpcm_a_vol_lut() -> [i32; 128] {
    let mut lut = [0i32; 128];
    for (att, slot) in lut.iter_mut().enumerate() {
        // Each step is -0.75 dB; att = 0 is full scale (1024).
        let gain = 10.0f64.powf(-(att as f64) * 0.75 / 20.0);
        *slot = (gain * 1024.0).round() as i32;
    }
    lut
}
