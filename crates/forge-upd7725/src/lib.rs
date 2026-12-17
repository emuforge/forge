//! NEC uPD7725 / uPD77C25 / uPD96050 16-bit Harvard DSP core.
//!
//! Written clean-room from the public *NEC uPD7725 / uPD77C25 / uPD96050 Digital
//! Signal Processor Datasheet*. Supports both:
//! - [`Model::Upd7725`]: 2K x 24-bit program ROM, 1K x 16-bit data ROM,
//!   256 x 16-bit data RAM, 4-level hardware stack (SNES DSP-1/2/3/4, etc.).
//! - [`Model::Upd96050`]: 16K x 24-bit program ROM, 2K x 16-bit data ROM,
//!   2K x 16-bit data RAM, 8-level hardware stack, and host-accessible RAM
//!   (Seta ST-010/ST-011 on Seta SSV arcade boards and SNES cartridges).
//!
//! Safe Rust (`#![forbid(unsafe_code)]`), zero per-step heap allocations, fast
//! idle-loop skipping when polling `RQM`, and versioned [`forge_state::Stateful`]
//! savestate serialization (`7725` v1).

#![forbid(unsafe_code)]

mod execute;
mod state;
#[cfg(test)]
mod tests;

/// Status register (`SR`) bit definitions for the NEC uPD7725 / uPD96050.
pub mod sr {
    /// Request for Master (bit 15): `1` when DSP is ready for host `DR` access.
    /// Set by DSP reading `DR` (`SRC=8`) or writing `DR` (`DST=6`); cleared when
    /// the host completes a `DR` transfer.
    pub const RQM: u16 = 1 << 15;
    /// User Status Flag 1 (bit 14), readable by host and writable by DSP.
    pub const USF1: u16 = 1 << 14;
    /// User Status Flag 0 (bit 13), readable by host and writable by DSP.
    pub const USF0: u16 = 1 << 13;
    /// Data Register Status (bit 12): in 16-bit host mode (`DRC=0`), `0` means
    /// the low byte is next and `1` means the high byte is next.
    pub const DRS: u16 = 1 << 12;
    /// DMA Mode (bit 11): `0` = non-DMA, `1` = DMA transfer mode.
    pub const DMA: u16 = 1 << 11;
    /// Data Register Control (bit 10): `0` = 16-bit host transfer, `1` = 8-bit.
    pub const DRC: u16 = 1 << 10;
    /// Serial Output Control (bit 9): `0` = 16-bit serial output, `1` = 8-bit.
    pub const SOC: u16 = 1 << 9;
    /// Serial Input Control (bit 8): `0` = 16-bit serial input, `1` = 8-bit.
    pub const SIC: u16 = 1 << 8;
    /// Enable Interrupt (bit 7).
    pub const EI: u16 = 1 << 7;
    /// General-purpose output pin P1 (bit 1).
    pub const P1: u16 = 1 << 1;
    /// General-purpose output pin P0 (bit 0).
    pub const P0: u16 = 1 << 0;
    /// Bits writable by the DSP when loading `SR` (`RQM` and `DRS` are
    /// hardware-controlled; bits 6..=2 are fixed 0).
    pub const WRITABLE_MASK: u16 = USF1 | USF0 | DMA | DRC | SOC | SIC | EI | P1 | P0;
}

/// Chip variant in the NEC uPD7725 / uPD96050 family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Model {
    /// NEC uPD7725 / uPD77C25 (2K x 24-bit PRG, 1K x 16-bit DROM, 256 x 16-bit DRAM, 4-deep stack).
    #[default]
    Upd7725,
    /// NEC uPD96050 (16K x 24-bit PRG, 2K x 16-bit DROM, 2K x 16-bit DRAM, 8-deep stack).
    Upd96050,
}

impl Model {
    /// Program ROM capacity in 24-bit instruction words.
    #[inline]
    #[must_use]
    pub const fn prg_words(self) -> usize {
        match self {
            Self::Upd7725 => 2048,
            Self::Upd96050 => 16_384,
        }
    }

    /// Data ROM capacity in 16-bit words.
    #[inline]
    #[must_use]
    pub const fn drom_words(self) -> usize {
        match self {
            Self::Upd7725 => 1024,
            Self::Upd96050 => 2048,
        }
    }

    /// Data RAM capacity in 16-bit words.
    #[inline]
    #[must_use]
    pub const fn dram_words(self) -> usize {
        match self {
            Self::Upd7725 => 256,
            Self::Upd96050 => 2048,
        }
    }

    /// Hardware call stack depth.
    #[inline]
    #[must_use]
    pub const fn stack_depth(self) -> usize {
        match self {
            Self::Upd7725 => 4,
            Self::Upd96050 => 8,
        }
    }

    /// Program counter bitmask (`0x07FF` on uPD7725, `0x3FFF` on uPD96050).
    #[inline]
    #[must_use]
    pub const fn pc_mask(self) -> u16 {
        (self.prg_words() - 1) as u16
    }

    /// ROM pointer (`RP`) bitmask (`0x03FF` on uPD7725, `0x07FF` on uPD96050).
    #[inline]
    #[must_use]
    pub const fn rp_mask(self) -> u16 {
        (self.drom_words() - 1) as u16
    }

    /// Data RAM pointer (`DP`) bitmask (`0x00FF` on uPD7725, `0x07FF` on uPD96050).
    #[inline]
    #[must_use]
    pub const fn dp_mask(self) -> u16 {
        (self.dram_words() - 1) as u16
    }

    /// Stack pointer bitmask (`0x03` on uPD7725, `0x07` on uPD96050).
    #[inline]
    #[must_use]
    pub const fn sp_mask(self) -> u8 {
        (self.stack_depth() - 1) as u8
    }
}

/// Six-flag status bank associated with accumulator `A` (`flaga`) or `B` (`flagb`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Flags {
    /// Single-operation signed overflow flag (`OV0`).
    pub ov0: bool,
    /// Two-stage sticky overflow flag (`OV1`), cleared by logical/shift ops or
    /// when a reverse overflow returns the value into 16-bit signed range.
    pub ov1: bool,
    /// Zero flag (`Z`).
    pub z: bool,
    /// Carry / borrow flag (`C`).
    pub c: bool,
    /// Result sign bit (`S0`, equal to bit 15 of the ALU result).
    pub s0: bool,
    /// True sign bit (`S1`, tracks the un-wrapped sign across overflow for `SGN`).
    pub s1: bool,
}

impl Flags {
    /// All flags cleared.
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self { ov0: false, ov1: false, z: false, c: false, s0: false, s1: false }
    }

    /// Pack flags into a 6-bit byte (`S1:5, S0:4, C:3, Z:2, OV1:1, OV0:0`).
    #[inline]
    #[must_use]
    pub const fn to_u8(self) -> u8 {
        (self.ov0 as u8)
            | ((self.ov1 as u8) << 1)
            | ((self.z as u8) << 2)
            | ((self.c as u8) << 3)
            | ((self.s0 as u8) << 4)
            | ((self.s1 as u8) << 5)
    }

    /// Unpack flags from a 6-bit byte (`S1:5, S0:4, C:3, Z:2, OV1:1, OV0:0`).
    #[inline]
    #[must_use]
    pub const fn from_u8(v: u8) -> Self {
        Self {
            ov0: (v & 0x01) != 0,
            ov1: (v & 0x02) != 0,
            z: (v & 0x04) != 0,
            c: (v & 0x08) != 0,
            s0: (v & 0x10) != 0,
            s1: (v & 0x20) != 0,
        }
    }
}

/// NEC uPD7725 / uPD96050 16-bit Harvard DSP instance.
#[derive(Clone, Debug)]
pub struct Upd7725 {
    model: Model,
    /// Program counter (11-bit on uPD7725, 14-bit on uPD96050).
    pub pc: u16,
    /// Hardware call stack (low 4 entries used on uPD7725, all 8 on uPD96050).
    pub stack: [u16; 8],
    /// Hardware call stack pointer.
    pub sp: u8,
    /// Data ROM pointer (10-bit on uPD7725, 11-bit on uPD96050).
    pub rp: u16,
    /// Data RAM pointer (8-bit on uPD7725, 11-bit on uPD96050).
    pub dp: u16,
    /// 16-bit accumulator A.
    pub a: u16,
    /// 16-bit accumulator B.
    pub b: u16,
    /// Status flags for accumulator A.
    pub flaga: Flags,
    /// Status flags for accumulator B.
    pub flagb: Flags,
    /// 16-bit temporary register `TR`.
    pub tr: u16,
    /// 16-bit temporary register B (`TRB`).
    pub trb: u16,
    /// 16-bit signed multiplier input `K`.
    pub k: u16,
    /// 16-bit signed multiplier input `L`.
    pub l: u16,
    /// Multiplier output high 16 bits (`M` = bits 30..=15 of `K * L`).
    pub m: u16,
    /// Multiplier output low 16 bits (`N` = bits 14..=0 of `K * L`, shifted left 1).
    pub n: u16,
    /// 16-bit host/DSP bidirectional data register (`DR`).
    pub dr: u16,
    /// 16-bit status register (`SR`).
    pub sr: u16,
    /// 16-bit serial input register (`SI`).
    pub si: u16,
    /// 16-bit serial output register (`SO`).
    pub so: u16,
    /// External serial input acknowledge flag (`SIAK`, tested by `JSIAK`/`JNSIAK`).
    pub siack: bool,
    /// External serial output acknowledge flag (`SOAK`, tested by `JSOAK`/`JNSOAK`).
    pub soack: bool,
    /// Total DSP instruction cycles executed since creation/reset.
    cycles: u64,
    /// Program ROM (`2048` or `16384` x 24-bit words).
    prg: Vec<u32>,
    /// Data ROM (`1024` or `2048` x 16-bit words).
    drom: Vec<u16>,
    /// Internal Data RAM (`256` or `2048` x 16-bit words).
    dram: Vec<u16>,
}

impl Default for Upd7725 {
    fn default() -> Self {
        Self::new()
    }
}

impl Upd7725 {
    /// Create a new NEC uPD7725 (`Model::Upd7725`) in power-on reset state.
    #[must_use]
    pub fn new() -> Self {
        Self::with_model(Model::Upd7725)
    }

    /// Create a new NEC uPD96050 (`Model::Upd96050`) in power-on reset state.
    #[must_use]
    pub fn upd96050() -> Self {
        Self::with_model(Model::Upd96050)
    }

    /// Create a new DSP of the selected [`Model`] in power-on reset state.
    #[must_use]
    pub fn with_model(model: Model) -> Self {
        Self {
            model,
            pc: 0,
            stack: [0; 8],
            sp: 0,
            rp: model.rp_mask(),
            dp: 0,
            a: 0,
            b: 0,
            flaga: Flags::new(),
            flagb: Flags::new(),
            tr: 0,
            trb: 0,
            k: 0,
            l: 0,
            m: 0,
            n: 0,
            dr: 0,
            sr: 0,
            si: 0,
            so: 0,
            siack: false,
            soack: false,
            cycles: 0,
            prg: vec![0; model.prg_words()],
            drom: vec![0; model.drom_words()],
            dram: vec![0; model.dram_words()],
        }
    }

    /// Hardware reset: clears all internal registers and Data RAM while
    /// preserving the loaded Program ROM and Data ROM.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.stack = [0; 8];
        self.sp = 0;
        self.rp = self.model.rp_mask();
        self.dp = 0;
        self.a = 0;
        self.b = 0;
        self.flaga = Flags::new();
        self.flagb = Flags::new();
        self.tr = 0;
        self.trb = 0;
        self.k = 0;
        self.l = 0;
        self.m = 0;
        self.n = 0;
        self.dr = 0;
        self.sr = 0;
        self.si = 0;
        self.so = 0;
        self.siack = false;
        self.soack = false;
        self.cycles = 0;
        self.dram.fill(0);
    }

    /// Active chip variant.
    #[inline]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Total DSP instruction cycles executed since creation or reset.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Program ROM slice (24-bit instructions in low 24 bits of each `u32`).
    #[inline]
    #[must_use]
    pub fn prg(&self) -> &[u32] {
        &self.prg
    }

    /// Data ROM slice (16-bit words).
    #[inline]
    #[must_use]
    pub fn drom(&self) -> &[u16] {
        &self.drom
    }

    /// Internal Data RAM slice (16-bit words).
    #[inline]
    #[must_use]
    pub fn ram(&self) -> &[u16] {
        &self.dram
    }

    /// Mutable reference to internal Data RAM (16-bit words).
    #[inline]
    pub fn ram_mut(&mut self) -> &mut [u16] {
        &mut self.dram
    }

    /// Load 24-bit instruction words into Program ROM (masked to 24 bits).
    pub fn load_prg(&mut self, words: &[u32]) {
        self.prg.fill(0);
        for (dst, &src) in self.prg.iter_mut().zip(words.iter()) {
            *dst = src & 0x00FF_FFFF;
        }
    }

    /// Load packed 3-byte little-endian 24-bit instructions into Program ROM.
    pub fn load_prg_bytes_le(&mut self, bytes: &[u8]) {
        self.prg.fill(0);
        let (chunks, _) = bytes.as_chunks::<3>();
        for (dst, &[b0, b1, b2]) in self.prg.iter_mut().zip(chunks.iter()) {
            *dst = u32::from(b0) | (u32::from(b1) << 8) | (u32::from(b2) << 16);
        }
    }

    /// Load packed 3-byte big-endian 24-bit instructions into Program ROM.
    pub fn load_prg_bytes_be(&mut self, bytes: &[u8]) {
        self.prg.fill(0);
        let (chunks, _) = bytes.as_chunks::<3>();
        for (dst, &[b2, b1, b0]) in self.prg.iter_mut().zip(chunks.iter()) {
            *dst = (u32::from(b2) << 16) | (u32::from(b1) << 8) | u32::from(b0);
        }
    }

    /// Load 16-bit words into Data ROM.
    pub fn load_drom(&mut self, words: &[u16]) {
        self.drom.fill(0);
        let n = self.drom.len().min(words.len());
        self.drom[..n].copy_from_slice(&words[..n]);
    }

    /// Load little-endian 16-bit words into Data ROM.
    pub fn load_drom_bytes_le(&mut self, bytes: &[u8]) {
        self.drom.fill(0);
        let (chunks, _) = bytes.as_chunks::<2>();
        for (dst, &chunk) in self.drom.iter_mut().zip(chunks.iter()) {
            *dst = u16::from_le_bytes(chunk);
        }
    }

    /// Load big-endian 16-bit words into Data ROM.
    pub fn load_drom_bytes_be(&mut self, bytes: &[u8]) {
        self.drom.fill(0);
        let (chunks, _) = bytes.as_chunks::<2>();
        for (dst, &chunk) in self.drom.iter_mut().zip(chunks.iter()) {
            *dst = u16::from_be_bytes(chunk);
        }
    }

    /// Load a standard concatenated ROM image (3-byte LE PRG followed by 2-byte LE DROM,
    /// e.g. 8 KiB for uPD7725 or 52 KiB for uPD96050).
    pub fn load_rom_image_le(&mut self, bytes: &[u8]) {
        let prg_bytes = self.model.prg_words() * 3;
        let split = prg_bytes.min(bytes.len());
        self.load_prg_bytes_le(&bytes[..split]);
        if bytes.len() > prg_bytes {
            self.load_drom_bytes_le(&bytes[prg_bytes..]);
        } else {
            self.drom.fill(0);
        }
    }

    /// Load a standard concatenated ROM image (3-byte BE PRG followed by 2-byte BE DROM).
    pub fn load_rom_image_be(&mut self, bytes: &[u8]) {
        let prg_bytes = self.model.prg_words() * 3;
        let split = prg_bytes.min(bytes.len());
        self.load_prg_bytes_be(&bytes[..split]);
        if bytes.len() > prg_bytes {
            self.load_drom_bytes_be(&bytes[prg_bytes..]);
        } else {
            self.drom.fill(0);
        }
    }

    /// Direct host read of a 16-bit word from internal Data RAM (used by uPD96050 boards).
    #[inline]
    #[must_use]
    pub fn read_ram(&self, word_addr: u16) -> u16 {
        let idx = usize::from(word_addr & self.model.dp_mask());
        self.dram[idx]
    }

    /// Direct host write of a 16-bit word to internal Data RAM (used by uPD96050 boards).
    #[inline]
    pub fn write_ram(&mut self, word_addr: u16, val: u16) {
        let idx = usize::from(word_addr & self.model.dp_mask());
        self.dram[idx] = val;
    }

    /// Direct host read of a byte from internal Data RAM (little-endian: even = low byte,
    /// odd = high byte).
    #[inline]
    #[must_use]
    pub fn read_ram_u8(&self, byte_addr: u16) -> u8 {
        let word = self.read_ram(byte_addr >> 1);
        if byte_addr & 1 == 0 { word as u8 } else { (word >> 8) as u8 }
    }

    /// Direct host write of a byte to internal Data RAM (little-endian: even = low byte,
    /// odd = high byte).
    #[inline]
    pub fn write_ram_u8(&mut self, byte_addr: u16, val: u8) {
        let idx = usize::from((byte_addr >> 1) & self.model.dp_mask());
        if byte_addr & 1 == 0 {
            self.dram[idx] = (self.dram[idx] & 0xFF00) | u16::from(val);
        } else {
            self.dram[idx] = (self.dram[idx] & 0x00FF) | (u16::from(val) << 8);
        }
    }

    /// Host read of the 8-bit status register (returns bits 15..=8 of `SR`, with `RQM` in bit 7).
    #[inline]
    #[must_use]
    pub const fn read_status(&self) -> u8 {
        (self.sr >> 8) as u8
    }

    /// Host read of the full 16-bit status register `SR`.
    #[inline]
    #[must_use]
    pub const fn read_status_u16(&self) -> u16 {
        self.sr
    }

    /// Host 8-bit read of `DR`.
    ///
    /// - When `SR.DRC == 1` (8-bit mode): returns the low byte of `DR` and clears `RQM` and `DRS`.
    /// - When `SR.DRC == 0` (16-bit mode): returns the low byte on `DRS == 0` (setting `DRS = 1`),
    ///   then the high byte on `DRS == 1` (clearing `DRS` and `RQM`).
    #[inline]
    pub fn read_data(&mut self) -> u8 {
        if self.sr & sr::DRC != 0 {
            self.sr &= !(sr::DRS | sr::RQM);
            self.dr as u8
        } else if self.sr & sr::DRS == 0 {
            self.sr |= sr::DRS;
            self.dr as u8
        } else {
            self.sr &= !(sr::DRS | sr::RQM);
            (self.dr >> 8) as u8
        }
    }

    /// Host 8-bit write to `DR`.
    ///
    /// - When `SR.DRC == 1` (8-bit mode): writes the low byte of `DR` and clears `RQM` and `DRS`.
    /// - When `SR.DRC == 0` (16-bit mode): writes the low byte on `DRS == 0` (setting `DRS = 1`),
    ///   then the high byte on `DRS == 1` (clearing `DRS` and `RQM`).
    #[inline]
    pub fn write_data(&mut self, val: u8) {
        if self.sr & sr::DRC != 0 {
            self.dr = (self.dr & 0xFF00) | u16::from(val);
            self.sr &= !(sr::DRS | sr::RQM);
        } else if self.sr & sr::DRS == 0 {
            self.dr = (self.dr & 0xFF00) | u16::from(val);
            self.sr |= sr::DRS;
        } else {
            self.dr = (self.dr & 0x00FF) | (u16::from(val) << 8);
            self.sr &= !(sr::DRS | sr::RQM);
        }
    }

    /// Host 16-bit read of `DR` (transfers all 16 bits in one bus cycle and clears `DRS` and `RQM`).
    #[inline]
    pub fn read_data_u16(&mut self) -> u16 {
        self.sr &= !(sr::DRS | sr::RQM);
        self.dr
    }

    /// Host 16-bit write to `DR` (transfers all 16 bits in one bus cycle and clears `DRS` and `RQM`).
    #[inline]
    pub fn write_data_u16(&mut self, val: u16) {
        self.dr = val;
        self.sr &= !(sr::DRS | sr::RQM);
    }

    /// Execute one 24-bit instruction (1 cycle) and return `1`.
    pub fn step(&mut self) -> u32 {
        let _ = self.step_inner();
        self.cycles = self.cycles.wrapping_add(1);
        1
    }

    /// Execute `cycles` DSP cycles, fast-forwarding tight `RQM`-wait self-loops in O(1).
    pub fn run(&mut self, cycles: u32) -> u32 {
        let mut remaining = cycles;
        while remaining > 0 {
            let idle_spin = self.step_inner();
            self.cycles = self.cycles.wrapping_add(1);
            remaining -= 1;
            if idle_spin && remaining > 0 {
                // Waiting on host DR access (`JRQM self` / `JNRQM self`): no internal
                // state can change until the host interacts with `DR`.
                self.cycles = self.cycles.wrapping_add(u64::from(remaining));
                return cycles;
            }
        }
        cycles
    }
}
