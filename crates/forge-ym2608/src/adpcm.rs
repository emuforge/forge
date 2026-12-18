//! Yamaha YM2608 (OPNA) Delta-T ADPCM-B sound source (`$00..=$10` on Port B).
//!
//! Supports variable-rate playback from external ADPCM RAM (default 256 KiB or any caller-provided
//! mutable slice), CPU memory read/write transfers via register `$08`, adaptive step scaling
//! (`127..=24576`), linear sample interpolation, stereo panning, and `EOS` / `BRDY` status flags.
//!
//! Sources (facts only): Yamaha *YM2608 (OPNA) Application Manual*.

/// Yamaha Delta-T (ADPCM-B) adaptive step scale factors (`64` = 1.0x).
const ADPCM_B_SCALE: [i32; 8] = [57, 57, 57, 57, 77, 102, 128, 153];

/// Capacity of the deferred CPU write ring buffer used when `write(port, val)` writes `$08`
/// without an immediate `adpcm_ram` slice reference.
pub(crate) const PENDING_WRITE_CAP: usize = 64;

/// Single variable-rate YM2608 Delta-T ADPCM-B channel.
#[derive(Debug, Clone)]
pub struct AdpcmB {
    /// Control 1 (`$00`): bit 7=START, bit 6=REC, bit 5=MEMDATA, bit 4=REPEAT, bit 3=SPOFF, bit 0=RESET.
    pub control1: u8,
    /// Control 2 (`$01`): bit 7=L, bit 6=R, bit 2=RAMTYPE, bit 1=ROM, bit 0=DA/AD.
    pub control2: u8,
    /// True while playing audio from external ADPCM RAM.
    pub playing: bool,
    /// Loop playback when reaching end address.
    pub repeat: bool,
    /// Left pan enable (`$01` bit 7).
    pub pan_l: bool,
    /// Right pan enable (`$01` bit 6).
    pub pan_r: bool,
    /// Start address register (`$02` low, `$03` high).
    pub start_reg: u16,
    /// Stop / End address register (`$04` low, `$05` high).
    pub end_reg: u16,
    /// Limit address register (`$0C` low, `$0D` high).
    pub limit_reg: u16,
    /// Prescale register (`$06` low, `$07` high).
    pub prescale: u16,
    /// Delta-N frequency step (`$09` low, `$0A` high; `0..=65535`).
    pub delta_n: u16,
    /// Linear output volume (`$0B`; `0..=255`).
    pub level: u8,
    /// Current external RAM byte address.
    pub cur_addr: u32,
    /// End external RAM byte address (inclusive).
    pub end_addr: u32,
    /// Limit external RAM byte address (inclusive).
    pub limit_addr: u32,
    /// True when reading low nibble of `cur_addr`; false for high nibble.
    pub low_nibble: bool,
    /// 16-bit fractional phase accumulator.
    pub phase: u32,
    /// 16-bit signed decoded accumulator (`-32768..=32767`).
    pub acc: i32,
    /// Previous decoded sample for linear interpolation.
    pub prev_acc: i32,
    /// Adaptive step size (`127..=24576`).
    pub step_size: i32,
    /// First-read dummy flag (YM2608 hardware returns 2 dummy reads before first RAM byte).
    pub dummy_reads: u8,
    /// Last byte read from / written to `$08`.
    pub data_latch: u8,
    /// Deferred CPU RAM write queue `(addr, byte)` flushed on next `step_sample`.
    pub(crate) pending_writes: [(u32, u8); PENDING_WRITE_CAP],
    /// Number of valid entries in `pending_writes`.
    pub(crate) pending_count: u8,
}

impl Default for AdpcmB {
    fn default() -> Self {
        Self::new()
    }
}

impl AdpcmB {
    /// Creates a silent, reset YM2608 ADPCM-B channel.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            control1: 0,
            control2: 0xC0,
            playing: false,
            repeat: false,
            pan_l: true,
            pan_r: true,
            start_reg: 0,
            end_reg: 0,
            limit_reg: 0xFFFF,
            prescale: 0,
            delta_n: 0,
            level: 0,
            cur_addr: 0,
            end_addr: 0,
            limit_addr: 0x3_FFFF,
            low_nibble: false,
            phase: 0,
            acc: 0,
            prev_acc: 0,
            step_size: 127,
            dummy_reads: 0,
            data_latch: 0,
            pending_writes: [(0, 0); PENDING_WRITE_CAP],
            pending_count: 0,
        }
    }

    /// Returns the address bit shift (`8` = 256-byte blocks for 8-bit ROM/RAM when `x8` bit 0 is
    /// set, `5` = 32-byte blocks when `RAMTYPE` bit 1 is set, `2` = 4-byte blocks for 1-bit DRAM).
    #[inline]
    #[must_use]
    pub const fn addr_shift(&self) -> u32 {
        if (self.control2 & 0x01) != 0 {
            8
        } else if (self.control2 & 0x06) != 0 {
            5
        } else {
            2
        }
    }

    /// Computes start byte address from `start_reg`.
    #[inline]
    #[must_use]
    pub const fn start_byte_addr(&self) -> u32 {
        (self.start_reg as u32) << self.addr_shift()
    }

    /// Computes inclusive end byte address from `end_reg`.
    #[inline]
    #[must_use]
    pub const fn end_byte_addr(&self) -> u32 {
        let shift = self.addr_shift();
        ((self.end_reg as u32) << shift) | ((1u32 << shift) - 1)
    }

    /// Computes inclusive limit byte address from `limit_reg`.
    #[inline]
    #[must_use]
    pub const fn limit_byte_addr(&self) -> u32 {
        let shift = self.addr_shift();
        ((self.limit_reg as u32) << shift) | ((1u32 << shift) - 1)
    }

    /// Handles a write to Port B `$00` (Control 1). Returns `(set_brdy, set_eos)`.
    pub fn write_control1(&mut self, val: u8) -> (bool, bool) {
        self.control1 = val;
        self.repeat = (val & 0x10) != 0;
        let mut brdy = false;

        if (val & 0x01) != 0 {
            self.playing = false;
            self.acc = 0;
            self.prev_acc = 0;
            self.step_size = 127;
            self.phase = 0;
            self.dummy_reads = 0;
        }

        let start = (val & 0x80) != 0;
        let rec = (val & 0x40) != 0;
        let mem = (val & 0x20) != 0;

        if mem && !start {
            // CPU external memory access mode (write if REC=1, read if REC=0).
            self.playing = false;
            self.cur_addr = self.start_byte_addr();
            self.end_addr = self.end_byte_addr();
            self.limit_addr = self.limit_byte_addr();
            self.dummy_reads = if rec { 0 } else { 2 };
            brdy = true;
        } else if start && !rec {
            // Audio playback mode.
            self.playing = true;
            self.cur_addr = self.start_byte_addr();
            self.end_addr = self.end_byte_addr();
            self.limit_addr = self.limit_byte_addr();
            self.low_nibble = false;
            self.acc = 0;
            self.prev_acc = 0;
            self.step_size = 127;
            self.phase = 0;
        }

        (brdy, false)
    }

    /// Handles a write to Port B `$01` (Control 2).
    pub fn write_control2(&mut self, val: u8) {
        self.control2 = val;
        self.pan_l = (val & 0x80) != 0;
        self.pan_r = (val & 0x40) != 0;
    }

    /// Writes one byte to external ADPCM RAM via Port B `$08` when in CPU memory write mode.
    /// Returns `(set_brdy, set_eos)`.
    pub fn write_data(&mut self, val: u8, adpcm_ram: Option<&mut [u8]>) -> (bool, bool) {
        self.data_latch = val;
        let mem_write = (self.control1 & 0xE0) == 0x60; // START=0, REC=1, MEMDATA=1
        if !mem_write {
            return (false, false);
        }
        let addr = self.cur_addr;
        if let Some(ram) = adpcm_ram {
            if !ram.is_empty() {
                let idx = (addr as usize) % ram.len();
                ram[idx] = val;
            }
        } else if usize::from(self.pending_count) < PENDING_WRITE_CAP {
            self.pending_writes[usize::from(self.pending_count)] = (addr, val);
            self.pending_count += 1;
        }

        let mut eos = false;
        if self.cur_addr >= self.end_addr || self.cur_addr >= self.limit_addr {
            eos = true;
            self.cur_addr = self.start_byte_addr();
        } else {
            self.cur_addr = (self.cur_addr + 1) & 0x001F_FFFF;
        }
        (true, eos)
    }

    /// Reads one byte from external ADPCM RAM via Port B `$08` when in CPU memory read mode.
    /// Returns `(byte, set_brdy, set_eos)`.
    pub fn read_data(&mut self, adpcm_ram: &[u8]) -> (u8, bool, bool) {
        let mem_read = (self.control1 & 0xE0) == 0x20; // START=0, REC=0, MEMDATA=1
        if !mem_read {
            return (self.data_latch, false, false);
        }
        if self.dummy_reads > 0 {
            self.dummy_reads -= 1;
            return (0, true, false);
        }
        let byte = if adpcm_ram.is_empty() {
            0
        } else {
            let idx = (self.cur_addr as usize) % adpcm_ram.len();
            adpcm_ram[idx]
        };
        self.data_latch = byte;
        let mut eos = false;
        if self.cur_addr >= self.end_addr || self.cur_addr >= self.limit_addr {
            eos = true;
            self.cur_addr = self.start_byte_addr();
        } else {
            self.cur_addr = (self.cur_addr + 1) & 0x001F_FFFF;
        }
        (byte, true, eos)
    }

    /// Flushes any deferred CPU RAM writes queued via `write()` into `adpcm_ram`.
    pub fn flush_pending_writes(&mut self, adpcm_ram: &mut [u8]) {
        if self.pending_count == 0 {
            return;
        }
        if !adpcm_ram.is_empty() {
            let len = adpcm_ram.len();
            for &(addr, byte) in self.pending_writes.iter().take(usize::from(self.pending_count)) {
                adpcm_ram[(addr as usize) % len] = byte;
            }
        }
        self.pending_count = 0;
    }

    /// Advances ADPCM-B by one 55.555 kHz FM sample. Returns `(left, right, reached_eos)`.
    pub fn step(&mut self, adpcm_ram: &mut [u8]) -> (i32, i32, bool) {
        self.flush_pending_writes(adpcm_ram);
        if !self.playing {
            return (0, 0, false);
        }
        let mut eos = false;
        self.phase += u32::from(self.delta_n);
        if self.phase >= 0x1_0000 {
            self.phase &= 0xFFFF;
            if adpcm_ram.is_empty() {
                self.playing = false;
                return (0, 0, true);
            }
            let len = adpcm_ram.len();
            let addr = self.cur_addr as usize;
            let byte = adpcm_ram[if addr < len { addr } else { addr % len }];
            let nibble = if self.low_nibble { byte & 0x0F } else { byte >> 4 };

            self.prev_acc = self.acc;
            let mut delta = ((2 * i32::from(nibble & 7) + 1) * self.step_size) >> 3;
            if (nibble & 8) != 0 {
                delta = -delta;
            }
            self.acc = (self.acc + delta).clamp(-32768, 32767);
            self.step_size =
                ((self.step_size * ADPCM_B_SCALE[usize::from(nibble & 7)]) >> 6).clamp(127, 24576);

            if self.low_nibble {
                self.low_nibble = false;
                if self.cur_addr == self.end_addr || self.cur_addr == self.limit_addr {
                    eos = true;
                    if self.repeat {
                        self.cur_addr = self.start_byte_addr();
                        self.acc = 0;
                        self.prev_acc = 0;
                        self.step_size = 127;
                    } else {
                        self.playing = false;
                    }
                } else {
                    self.cur_addr = (self.cur_addr + 1) & 0x001F_FFFF;
                }
            } else {
                self.low_nibble = true;
            }
        }

        let interp = self.prev_acc + (((self.acc - self.prev_acc) * (self.phase as i32)) >> 16);
        let scaled = (interp * i32::from(self.level)) >> 8;
        let l = if self.pan_l { scaled } else { 0 };
        let r = if self.pan_r { scaled } else { 0 };
        (l, r, eos)
    }
}
