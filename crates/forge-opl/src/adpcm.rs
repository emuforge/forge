//! Yamaha Y8950 (MSX-AUDIO) variable-rate Delta-T ADPCM playback engine.
//!
//! Sources (facts only): Yamaha *Y8950 MSX-AUDIO LSI Application Manual*.

/// Yamaha Delta-T step scale factors (64 = 1.0x).
const DELTA_T_SCALE: [i32; 8] = [57, 57, 57, 57, 77, 102, 128, 153];

/// Single variable-rate Delta-T ADPCM channel present on the Yamaha Y8950.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Y8950Adpcm {
    /// Control 1 register (`$07`): bit 7 = START, bit 4 = REPEAT, bit 0 = RESET.
    pub ctrl1: u8,
    /// Control 2 register (`$08`): bit 0 = address granularity (`0` = 32-byte, `1` = 4-byte).
    pub ctrl2: u8,
    /// True while playing ADPCM data from external ROM/RAM.
    pub playing: bool,
    /// Loop playback from `start_reg` upon reaching `stop_reg`.
    pub repeat: bool,
    /// 16-bit start address register (`$09` low, `$0A` high).
    pub start_reg: u16,
    /// 16-bit stop address register (`$0B` low, `$0C` high).
    pub stop_reg: u16,
    /// 16-bit Delta-N frequency step (`$10` low, `$11` high).
    pub delta_n: u16,
    /// Linear output volume (`$12`, `0..=255`).
    pub level: u8,
    /// Current byte address in external ADPCM memory.
    pub cur_addr: u32,
    /// Inclusive end byte address in external ADPCM memory.
    pub end_addr: u32,
    /// False when decoding the high nibble, true for the low nibble.
    pub low_nibble: bool,
    /// 16-bit fractional phase accumulator (`0..0x1_0000`).
    pub phase: u32,
    /// Current 16-bit signed ADPCM predictor (`-32768..=32767`).
    pub acc: i32,
    /// Previous decoded sample for linear interpolation.
    pub prev_acc: i32,
    /// Adaptive step size (`127..=24576`).
    pub step_size: i32,
}

impl Default for Y8950Adpcm {
    fn default() -> Self {
        Self::new()
    }
}

impl Y8950Adpcm {
    /// Creates a freshly reset, silent Y8950 Delta-T ADPCM unit.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ctrl1: 0,
            ctrl2: 0,
            playing: false,
            repeat: false,
            start_reg: 0,
            stop_reg: 0,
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

    /// Resets the ADPCM unit to power-on defaults.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Returns the bit shift applied to `start_reg` and `stop_reg` (`5` for 8-bit ROM/RAM,
    /// `2` for 1-bit DRAM mode).
    #[must_use]
    #[inline(always)]
    pub const fn addr_shift(&self) -> u32 {
        if self.ctrl2 & 0x01 != 0 { 2 } else { 5 }
    }

    /// Writes Y8950 Control 1 register (`$07`).
    pub fn write_ctrl1(&mut self, val: u8) {
        self.ctrl1 = val;
        self.repeat = (val & 0x10) != 0;
        if val & 0x01 != 0 {
            self.playing = false;
            self.acc = 0;
            self.prev_acc = 0;
            self.step_size = 127;
            self.phase = 0;
            self.low_nibble = false;
        }
        if val & 0x80 != 0 {
            let shift = self.addr_shift();
            let mask = (1u32 << shift) - 1;
            self.playing = true;
            self.cur_addr = u32::from(self.start_reg) << shift;
            self.end_addr = (u32::from(self.stop_reg) << shift) | mask;
            self.low_nibble = false;
            self.acc = 0;
            self.prev_acc = 0;
            self.step_size = 127;
            self.phase = 0;
        }
    }

    /// Writes Y8950 Control 2 register (`$08`, lower bits control memory mode).
    pub fn write_ctrl2(&mut self, val: u8) {
        self.ctrl2 = val;
    }

    /// Advances the Y8950 ADPCM channel by one native OPL sample (~49.7 kHz).
    /// Returns `(scaled_sample, reached_eos)`.
    pub fn step(&mut self, rom: &[u8]) -> (i32, bool) {
        if !self.playing {
            return (0, false);
        }
        let mut eos = false;
        self.phase += u32::from(self.delta_n);
        if self.phase >= 0x1_0000 {
            self.phase &= 0xFFFF;
            if rom.is_empty() {
                self.playing = false;
                return (0, true);
            }
            let addr = self.cur_addr as usize;
            let byte = rom[if addr < rom.len() { addr } else { addr % rom.len() }];
            let nibble = if self.low_nibble { byte & 0x0F } else { byte >> 4 };

            self.prev_acc = self.acc;
            let mut delta = ((2 * i32::from(nibble & 7) + 1) * self.step_size) >> 3;
            if nibble & 8 != 0 {
                delta = -delta;
            }
            self.acc = (self.acc + delta).clamp(-32768, 32767);
            self.step_size =
                ((self.step_size * DELTA_T_SCALE[usize::from(nibble & 7)]) >> 6).clamp(127, 24576);

            if self.low_nibble {
                self.low_nibble = false;
                if self.cur_addr >= self.end_addr {
                    eos = true;
                    if self.repeat {
                        let shift = self.addr_shift();
                        self.cur_addr = u32::from(self.start_reg) << shift;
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

        let diff = i64::from(self.acc) - i64::from(self.prev_acc);
        let interp = self.prev_acc + ((diff * i64::from(self.phase)) >> 16) as i32;
        // Against the FM as MAME 0.289's Y8950 has it, over four levels and rates of a test sample.
        let scaled = (interp * i32::from(self.level)) >> 11;
        (scaled, eos)
    }
}
