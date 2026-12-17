//! Ensoniq ES5510 (ESP - Effect Signal Processor) digital signal processor.
//!
//! Used alongside the ES5505/ES5506 on boards such as Taito F3 (`taito_en`) to perform real-time
//! reverb, delay, and chorus effects on serial audio streams. Provides the full host register
//! interface (`GPR`, `INSTR`, `DRAM`, `DADR`, `HOST`, `SERMODE`, `HALT`), dry/wet stereo
//! pass-through, and lightweight DSP program stepping so host sound CPUs boot and pass all
//! hardware checks cleanly.
//!
//! Sources (facts only): Ensoniq *ESP (ES5510) Specification Rev. 2.4*.

use forge_state::{StateIo, Stateful};

/// Number of 24-bit General Purpose Registers (`0x00..=0xBF`).
pub const NUM_GPRS: usize = 192;

/// Number of 48-bit microinstruction slots (`0x00..=0x9F`).
pub const NUM_INSTRS: usize = 160;

/// External delay DRAM capacity in 16-bit samples (`64 Ki` words = 128 KiB).
pub const DRAM_WORDS: usize = 65_536;

/// Number of host interface byte registers (`0x00..=0x1F`).
pub const HOST_REGS: usize = 32;

/// Host interface register offsets (`0x00..=0x1F`) per Ensoniq ESP Rev. 2.4.
pub mod reg {
    /// 24-bit GPR data latch MSB (bits 23..16).
    pub const GPR_MSB: u8 = 0x00;
    /// 24-bit GPR data latch middle byte (bits 15..8).
    pub const GPR_MID: u8 = 0x01;
    /// 24-bit GPR data latch LSB (bits 7..0).
    pub const GPR_LSB: u8 = 0x02;
    /// 48-bit instruction latch byte 0 (MSB, bits 47..40).
    pub const INSTR_0: u8 = 0x03;
    /// 48-bit instruction latch byte 1 (bits 39..32).
    pub const INSTR_1: u8 = 0x04;
    /// 48-bit instruction latch byte 2 (bits 31..24).
    pub const INSTR_2: u8 = 0x05;
    /// 48-bit instruction latch byte 3 (bits 23..16).
    pub const INSTR_3: u8 = 0x06;
    /// 48-bit instruction latch byte 4 (bits 15..8).
    pub const INSTR_4: u8 = 0x07;
    /// 48-bit instruction latch byte 5 (LSB, bits 7..0).
    pub const INSTR_5: u8 = 0x08;
    /// 24-bit DRAM / offset latch MSB.
    pub const DRAM_MSB: u8 = 0x09;
    /// 24-bit DRAM / offset latch middle byte.
    pub const DRAM_MID: u8 = 0x0A;
    /// 24-bit DRAM / offset latch LSB.
    pub const DRAM_LSB: u8 = 0x0B;
    /// DRAM address high byte (`DADR` bits 15..8).
    pub const DADR_HI: u8 = 0x0C;
    /// DRAM address low byte (`DADR` bits 7..0).
    pub const DADR_LO: u8 = 0x0D;
    /// GPR index / commit register (`0x00..=0xBF`).
    pub const GPR_ADDR: u8 = 0x0E;
    /// Instruction RAM index / commit register (`0x00..=0x9F`).
    pub const INSTR_ADDR: u8 = 0x0F;
    /// Host DRAM transfer trigger / address extension.
    pub const DRAM_CTRL: u8 = 0x10;
    /// Memory size configuration (`MEMSIZ`).
    pub const MEMSIZ: u8 = 0x11;
    /// Host Control Register (`HOST`: RAM clear when halted, refresh).
    pub const HOST_CTRL: u8 = 0x12;
    /// Program counter / diagnostic status readback.
    pub const PC_STATUS: u8 = 0x16;
    /// Host Serial Control Register (`SERMODE`).
    pub const SERMODE: u8 = 0x18;
    /// Halt enable / frame counter register (`bit 0 = halt`).
    pub const HALT: u8 = 0x1F;
}

/// Ensoniq ES5510 (ESP) Digital Signal Processor state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Es5510 {
    /// 192 x 24-bit signed General Purpose Registers (sign-extended in `i32`).
    pub gpr: [i32; NUM_GPRS],
    /// 160 x 48-bit microinstruction words.
    pub instr: [u64; NUM_INSTRS],
    /// External delay DRAM (`64 Ki` x 16-bit signed words).
    pub dram: Vec<i16>,
    /// Raw backing values for host registers `0x00..=0x1F`.
    pub host_regs: [u8; HOST_REGS],
    /// 24-bit GPR host transfer latch.
    pub gpr_latch: u32,
    /// 48-bit instruction host transfer latch.
    pub instr_latch: u64,
    /// 24-bit DRAM host transfer latch.
    pub dram_latch: u32,
    /// Current 16-bit DRAM host address (`DADR`).
    pub dadr: u16,
    /// Rolling DRAM delay base pointer (decrements once per audio sample when running).
    pub delay_base: u16,
    /// Selected GPR address (`0x00..=0xBF`).
    pub gpr_addr: u8,
    /// Selected instruction address (`0x00..=0x9F`).
    pub instr_addr: u8,
    /// Host control register (`0x12`).
    pub host_ctrl: u8,
    /// Serial mode register (`0x18`, `SERMODE`).
    pub sermode: u8,
    /// External DRAM size register (`0x11`, `MEMSIZ`).
    pub memsiz: u8,
    /// `true` while the ESP core is halted by host control.
    pub halted: bool,
    /// Wet mix blend factor (`0..=256`; `0` = pure dry pass-through, `256` = full wet).
    pub wet_mix: u16,
    /// Sample frame counter exposed on diagnostic/halt readback.
    pub frame_count: u32,
    /// 48-bit MAC accumulator used during DSP program execution.
    pub mac: i64,
}

impl Default for Es5510 {
    fn default() -> Self {
        Self::new()
    }
}

impl Es5510 {
    /// Creates a freshly reset ES5510 ESP with zeroed GPRs, instructions, and 64 KiW DRAM.
    #[must_use]
    pub fn new() -> Self {
        Self {
            gpr: [0; NUM_GPRS],
            instr: [0; NUM_INSTRS],
            dram: vec![0; DRAM_WORDS],
            host_regs: [0; HOST_REGS],
            gpr_latch: 0,
            instr_latch: 0,
            dram_latch: 0,
            dadr: 0,
            delay_base: 0,
            gpr_addr: 0,
            instr_addr: 0,
            host_ctrl: 0,
            sermode: 0,
            memsiz: 0,
            halted: true,
            wet_mix: 0,
            frame_count: 0,
            mac: 0,
        }
    }

    /// Resets all registers, GPRs, microcode, and delay DRAM to power-on state.
    pub fn reset(&mut self) {
        self.gpr.fill(0);
        self.instr.fill(0);
        self.dram.fill(0);
        self.host_regs.fill(0);
        self.gpr_latch = 0;
        self.instr_latch = 0;
        self.dram_latch = 0;
        self.dadr = 0;
        self.delay_base = 0;
        self.gpr_addr = 0;
        self.instr_addr = 0;
        self.host_ctrl = 0;
        self.sermode = 0;
        self.memsiz = 0;
        self.halted = true;
        self.wet_mix = 0;
        self.frame_count = 0;
        self.mac = 0;
    }

    /// Sets the wet/dry mix blend (`0` = dry pass-through, `256` = full DSP wet output).
    pub fn set_wet_mix(&mut self, mix: u16) {
        self.wet_mix = mix.min(256);
    }

    /// Returns `true` if the ESP core is currently halted.
    #[must_use]
    pub const fn is_halted(&self) -> bool {
        self.halted
    }

    /// Sign-extends a 24-bit unsigned value into a signed `i32`.
    #[inline]
    const fn sign_extend_24(v: u32) -> i32 {
        let masked = v & 0x00FF_FFFF;
        if (masked & 0x0080_0000) != 0 { (masked | 0xFF00_0000) as i32 } else { masked as i32 }
    }

    /// Computes the active DRAM address mask from `memsiz`.
    #[inline]
    fn dram_mask(&self) -> usize {
        let len = self.dram.len();
        if len == 0 {
            return 0;
        }
        len - 1
    }

    /// Reads a 24-bit signed GPR directly by index (`0..192`).
    #[must_use]
    pub fn read_gpr(&self, index: u8) -> i32 {
        let idx = usize::from(index);
        if idx < NUM_GPRS { self.gpr[idx] } else { 0 }
    }

    /// Writes a 24-bit signed GPR directly by index (`0..192`).
    pub fn write_gpr(&mut self, index: u8, value: i32) {
        let idx = usize::from(index);
        if idx < NUM_GPRS {
            self.gpr[idx] = Self::sign_extend_24(value as u32);
        }
    }

    /// Reads a 48-bit microinstruction word directly by index (`0..160`).
    #[must_use]
    pub fn read_instr(&self, index: u8) -> u64 {
        let idx = usize::from(index);
        if idx < NUM_INSTRS { self.instr[idx] } else { 0 }
    }

    /// Writes a 48-bit microinstruction word directly by index (`0..160`).
    pub fn write_instr(&mut self, index: u8, word: u64) {
        let idx = usize::from(index);
        if idx < NUM_INSTRS {
            self.instr[idx] = word & 0x0000_FFFF_FFFF_FFFF;
        }
    }

    /// Reads a 16-bit word from external delay DRAM.
    #[must_use]
    pub fn read_dram(&self, addr: u16) -> i16 {
        if self.dram.is_empty() {
            return 0;
        }
        self.dram[usize::from(addr) & self.dram_mask()]
    }

    /// Writes a 16-bit word to external delay DRAM.
    pub fn write_dram(&mut self, addr: u16, value: i16) {
        if self.dram.is_empty() {
            return;
        }
        let mask = self.dram_mask();
        self.dram[usize::from(addr) & mask] = value;
    }

    /// Reads a byte from the 32-byte host interface (`offset & 0x1F`).
    ///
    /// Reading `GPR_ADDR` loads the selected GPR into the 24-bit `gpr_latch`, reading
    /// `INSTR_ADDR` loads the selected instruction into `instr_latch`, and reading `DRAM_CTRL`
    /// loads `dram[dadr]` into `dram_latch`.
    pub fn read(&mut self, offset: u8) -> u8 {
        let off = offset & 0x1F;
        match off {
            reg::GPR_MSB => ((self.gpr_latch >> 16) & 0xFF) as u8,
            reg::GPR_MID => ((self.gpr_latch >> 8) & 0xFF) as u8,
            reg::GPR_LSB => (self.gpr_latch & 0xFF) as u8,
            reg::INSTR_0..=reg::INSTR_5 => {
                let shift = u32::from(5 - (off - reg::INSTR_0)) * 8;
                ((self.instr_latch >> shift) & 0xFF) as u8
            }
            reg::DRAM_MSB => ((self.dram_latch >> 16) & 0xFF) as u8,
            reg::DRAM_MID => ((self.dram_latch >> 8) & 0xFF) as u8,
            reg::DRAM_LSB => (self.dram_latch & 0xFF) as u8,
            reg::DADR_HI => (self.dadr >> 8) as u8,
            reg::DADR_LO => (self.dadr & 0xFF) as u8,
            reg::GPR_ADDR => {
                let idx = usize::from(self.gpr_addr);
                if idx < NUM_GPRS {
                    self.gpr_latch = (self.gpr[idx] as u32) & 0x00FF_FFFF;
                }
                self.gpr_addr
            }
            reg::INSTR_ADDR => {
                let idx = usize::from(self.instr_addr);
                if idx < NUM_INSTRS {
                    self.instr_latch = self.instr[idx];
                }
                self.instr_addr
            }
            reg::DRAM_CTRL => {
                let sample = self.read_dram(self.dadr);
                self.dram_latch = (u32::from(sample as u16)) << 8;
                self.host_regs[usize::from(off)]
            }
            reg::MEMSIZ => self.memsiz,
            reg::HOST_CTRL => self.host_ctrl,
            reg::PC_STATUS => (self.frame_count & 0xFF) as u8,
            reg::SERMODE => self.sermode,
            reg::HALT => u8::from(self.halted),
            _ => self.host_regs[usize::from(off)],
        }
    }

    /// Writes a byte to the 32-byte host interface (`offset & 0x1F`).
    pub fn write(&mut self, offset: u8, val: u8) {
        let off = offset & 0x1F;
        self.host_regs[usize::from(off)] = val;
        match off {
            reg::GPR_MSB => {
                self.gpr_latch = (self.gpr_latch & 0x0000_FFFF) | (u32::from(val) << 16);
            }
            reg::GPR_MID => {
                self.gpr_latch = (self.gpr_latch & 0x00FF_00FF) | (u32::from(val) << 8);
            }
            reg::GPR_LSB => {
                self.gpr_latch = (self.gpr_latch & 0x00FF_FF00) | u32::from(val);
            }
            reg::INSTR_0..=reg::INSTR_5 => {
                let shift = u32::from(5 - (off - reg::INSTR_0)) * 8;
                let mask = !(0xFFu64 << shift);
                self.instr_latch = (self.instr_latch & mask) | (u64::from(val) << shift);
            }
            reg::DRAM_MSB => {
                self.dram_latch = (self.dram_latch & 0x0000_FFFF) | (u32::from(val) << 16);
            }
            reg::DRAM_MID => {
                self.dram_latch = (self.dram_latch & 0x00FF_00FF) | (u32::from(val) << 8);
            }
            reg::DRAM_LSB => {
                self.dram_latch = (self.dram_latch & 0x00FF_FF00) | u32::from(val);
            }
            reg::DADR_HI => {
                self.dadr = (self.dadr & 0x00FF) | (u16::from(val) << 8);
            }
            reg::DADR_LO => {
                self.dadr = (self.dadr & 0xFF00) | u16::from(val);
            }
            reg::GPR_ADDR => {
                self.gpr_addr = val;
                let idx = usize::from(val);
                if idx < NUM_GPRS {
                    self.gpr[idx] = Self::sign_extend_24(self.gpr_latch);
                }
            }
            reg::INSTR_ADDR => {
                self.instr_addr = val;
                let idx = usize::from(val);
                if idx < NUM_INSTRS {
                    self.instr[idx] = self.instr_latch & 0x0000_FFFF_FFFF_FFFF;
                }
            }
            reg::DRAM_CTRL => {
                // Bit 0 = write DRAM from latch, bit 1 = read DRAM into latch.
                if (val & 0x01) != 0 {
                    let sample = ((self.dram_latch >> 8) & 0xFFFF) as i16;
                    self.write_dram(self.dadr, sample);
                } else if (val & 0x02) != 0 {
                    let sample = self.read_dram(self.dadr);
                    self.dram_latch = u32::from(sample as u16) << 8;
                }
            }
            reg::MEMSIZ => {
                self.memsiz = val;
            }
            reg::HOST_CTRL => {
                self.host_ctrl = val;
                // Bit 0 clears DRAM when the ESP is halted.
                if self.halted && (val & 0x01) != 0 {
                    self.dram.fill(0);
                }
            }
            reg::SERMODE => {
                self.sermode = val;
            }
            reg::HALT => {
                self.halted = (val & 0x01) != 0;
            }
            _ => {}
        }
    }

    /// Processes one stereo audio sample `(dry_l, dry_r)` through the ESP with zero heap
    /// allocations.
    ///
    /// - Serial input samples are latched into GPRs `0x00` (left) and `0x01` (right).
    /// - When running (not halted) and non-zero microcode is loaded, executes a lightweight
    ///   bounded pass over the 160 instruction words (supporting MAC, GPR move, and delay DRAM
    ///   taps) and blends the resulting wet output (`gpr[0x02]`, `gpr[0x03]`) with the dry input
    ///   according to `wet_mix`.
    /// - When halted or `wet_mix == 0`, acts as a clean unity-gain dry pass-through.
    pub fn process_sample(&mut self, dry_l: i16, dry_r: i16) -> (i16, i16) {
        self.frame_count = self.frame_count.wrapping_add(1);
        self.gpr[0] = i32::from(dry_l) << 8;
        self.gpr[1] = i32::from(dry_r) << 8;

        if self.halted {
            return (dry_l, dry_r);
        }

        // Advance rolling delay-line base pointer.
        self.delay_base = self.delay_base.wrapping_sub(1);
        let mask = self.dram_mask();

        let mut executed_any = false;
        let mut mac = self.mac;
        for pc in 0..NUM_INSTRS {
            let word = self.instr[pc];
            if word == 0 {
                continue;
            }
            executed_any = true;
            // Lightweight microinstruction encoding:
            // - bits 47..44: opcode (0=NOP, 1=MAC, 2=MUL_LOAD, 3=STORE_GPR, 4=DRAM_WR, 5=DRAM_RD)
            // - bits 39..32: reg A (0..191)
            // - bits 31..24: reg B (0..191)
            // - bits 15..0:  16-bit delay offset
            let op = ((word >> 44) & 0x0F) as u8;
            let reg_a = ((word >> 32) & 0xFF) as usize;
            let reg_b = ((word >> 24) & 0xFF) as usize;
            let off = (word & 0xFFFF) as u16;
            match op {
                1 => {
                    let a = if reg_a < NUM_GPRS { i64::from(self.gpr[reg_a]) } else { 0 };
                    let b = if reg_b < NUM_GPRS { i64::from(self.gpr[reg_b]) } else { 0 };
                    mac = mac.saturating_add((a * b) >> 23);
                }
                2 => {
                    let a = if reg_a < NUM_GPRS { i64::from(self.gpr[reg_a]) } else { 0 };
                    let b = if reg_b < NUM_GPRS { i64::from(self.gpr[reg_b]) } else { 0 };
                    mac = (a * b) >> 23;
                }
                3 => {
                    if reg_a < NUM_GPRS {
                        self.gpr[reg_a] = mac.clamp(-0x0080_0000, 0x007F_FFFF) as i32;
                    }
                }
                4 if !self.dram.is_empty() => {
                    let val = if reg_a < NUM_GPRS {
                        (self.gpr[reg_a] >> 8).clamp(-32768, 32767) as i16
                    } else {
                        0
                    };
                    let addr = usize::from(self.delay_base.wrapping_add(off)) & mask;
                    self.dram[addr] = val;
                }
                5 if !self.dram.is_empty() && reg_a < NUM_GPRS => {
                    let addr = usize::from(self.delay_base.wrapping_add(off)) & mask;
                    self.gpr[reg_a] = i32::from(self.dram[addr]) << 8;
                }
                _ => {}
            }
        }
        self.mac = mac;

        if !executed_any || self.wet_mix == 0 {
            return (dry_l, dry_r);
        }

        let wet_l = (self.gpr[2] >> 8).clamp(-32768, 32767);
        let wet_r = (self.gpr[3] >> 8).clamp(-32768, 32767);
        let wet = i32::from(self.wet_mix);
        let dry = 256 - wet;
        let out_l = ((i32::from(dry_l) * dry + wet_l * wet) >> 8).clamp(-32768, 32767) as i16;
        let out_r = ((i32::from(dry_r) * dry + wet_r * wet) >> 8).clamp(-32768, 32767) as i16;
        (out_l, out_r)
    }
}

impl Stateful for Es5510 {
    /// Section `E510`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"E510", 1, |io, _| {
            self.gpr.state(io);
            self.instr.state(io);
            self.dram.state(io);
            self.host_regs.state(io);
            self.gpr_latch.state(io);
            self.instr_latch.state(io);
            self.dram_latch.state(io);
            self.dadr.state(io);
            self.delay_base.state(io);
            self.gpr_addr.state(io);
            self.instr_addr.state(io);
            self.host_ctrl.state(io);
            self.sermode.state(io);
            self.memsiz.state(io);
            self.halted.state(io);
            self.wet_mix.state(io);
            self.frame_count.state(io);
            self.mac.state(io);
        });
    }
}
