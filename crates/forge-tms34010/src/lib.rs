//! Texas Instruments TMS34010 / TMS34020 Graphics System Processor (GSP) core.
//!
//! Clean-room implementation based on the public *TI TMS34010 User's Guide* (SPVU001B) and
//! *TI TMS34020 User's Guide* (SPVU019). Supports:
//! - Both [`Model::Tms34010`] (Midway Y-Unit, T-Unit, W-Unit, ArtMagic) and
//!   [`Model::Tms34020`] (Midway X-Unit).
//! - Full 32-bit bit-addressable architecture with A-file (`A0..A14`), B-file (`B0..B14`),
//!   shared `SP` (`R15`), `PC`, and `ST`.
//! - Arbitrary 1..=32-bit little-endian memory field engine with `FE0`/`FE1`, `FS0`/`FS1`,
//!   and `SETF`.
//! - Complete TMS34010 ALU, shift/rotate, multiply/divide/modulo, field/byte/multiple move,
//!   and control-flow instruction sets, plus TMS34020 extensions (`BLMOVE`, `CLIP`, `CMPK`,
//!   `CEXEC`, `CMOV*`, `CVDXYL`, `CVSXYL`, `FLINE`, `MWAIT`, `PFILL`, `RMO`, `TFILL`, `VBLT`,
//!   `VFILL`, `VLCOL`).
//! - Hardware graphics / PixBlt engine (`PIXBLT` all 6 variants, `FILL L`/`XY`, `PIXT` all 6
//!   variants, `DRAV`, `LINE 0`/`1`, `CPW`) honoring `CONVSP`, `CONVDP`, `PSIZE`, `CONTROL`
//!   (`PPOP 0..=21`, `PBH`, `PBV`, `W 0..=3`, `T`), `COLOR0`/`COLOR1`, `PMASK`, and
//!   `WSTART`/`WEND`.
//! - On-chip I/O register file (`0xC000_0000..=0xC000_01FF` on 34010, extended through
//!   `0xC000_03FF` on 34020), host interface with auto-increment, scanline/`DPYINT` helper,
//!   and VRAM shift-register transfer hooks (`DPYCTL.SRT`).
//! - Safe Rust (`#![forbid(unsafe_code)]`), fast generic [`Bus`] with optional `dyn-bus` feature,
//!   and `forge-state` serialization.

#![forbid(unsafe_code)]

mod execute;
mod graphics;
mod memory;
mod spin;
mod state;

#[cfg(test)]
mod tests;

/// Status register (`ST`) bit definitions.
pub mod st {
    /// Sign / Negative flag (bit 31).
    pub const N: u32 = 1 << 31;
    /// Carry / Borrow flag (bit 30).
    pub const C: u32 = 1 << 30;
    /// Zero flag (bit 29).
    pub const Z: u32 = 1 << 29;
    /// Overflow / Window-hit flag (bit 28).
    pub const V: u32 = 1 << 28;
    /// PixBlt Execute interrupted flag (bit 25).
    pub const PBX: u32 = 1 << 25;
    /// Interrupt Enable flag (bit 21).
    pub const IE: u32 = 1 << 21;
    /// Field 1 Sign Extension (bit 11): 1 = sign-extend, 0 = zero-extend.
    pub const FE1: u32 = 1 << 11;
    /// Field 1 Size mask (bits 10..=6; 0 encodes 32 bits).
    pub const FS1_MASK: u32 = 0x1F << 6;
    /// Field 0 Sign Extension (bit 5): 1 = sign-extend, 0 = zero-extend.
    pub const FE0: u32 = 1 << 5;
    /// Field 0 Size mask (bits 4..=0; 0 encodes 32 bits).
    pub const FS0_MASK: u32 = 0x1F;
    /// Mask of implemented writable bits in `ST`.
    pub const VALID_MASK: u32 = 0xF220_0FFF;
    /// Hardware reset value of `ST` (`FS0 = 16`, `FE0 = 0`, `FS1 = 0 [32]`, `FE1 = 0`, `IE = 0`).
    pub const RESET: u32 = 0x0000_0010;
}

/// `CONTROL` I/O register (`0xC000_00B0`) bit definitions.
pub mod control {
    /// Cache Disable (bit 15).
    pub const CD: u16 = 1 << 15;
    /// Pixel Processing Operation (`PPOP`, bits 14..=10).
    pub const PPOP_MASK: u16 = 0x1F << 10;
    /// PixBlt Vertical direction (bit 9): 0 = top-to-bottom, 1 = bottom-to-top.
    pub const PBV: u16 = 1 << 9;
    /// PixBlt Horizontal direction (bit 8): 0 = left-to-right, 1 = right-to-left.
    pub const PBH: u16 = 1 << 8;
    /// Windowing mode mask (`W[1:0]`, bits 7..=6).
    pub const W_MASK: u16 = 0x03 << 6;
    /// Transparency enable (bit 5).
    pub const T: u16 = 1 << 5;
}

/// `DPYCTL` I/O register (`0xC000_0080`) bit definitions.
pub mod dpyctl {
    /// Enable Video display (bit 15).
    pub const ENV: u16 = 1 << 15;
    /// Non-Interlaced mode (bit 14).
    pub const NIL: u16 = 1 << 14;
    /// Disable External Video sync (bit 13).
    pub const DXV: u16 = 1 << 13;
    /// Screen Refresh Enable (bit 12).
    pub const SRE: u16 = 1 << 12;
    /// Shift Register Transfer enable (bit 11): asserts `TR/QE` on data bus cycles.
    pub const SRT: u16 = 1 << 11;
    /// Horizontal Sync Direction (bit 10).
    pub const HSD: u16 = 1 << 10;
    /// Display Address Update mask (`UDT`, bits 9..=2).
    pub const UDT_MASK: u16 = 0xFF << 2;
    /// Origin select (bit 1): 0 = top-left, 1 = bottom-left.
    pub const ORG: u16 = 1 << 1;
}

/// `HSTCTLL` (`0xC000_00F0`) and `HSTCTLH` (`0xC000_0100`) bit definitions.
pub mod hstctl {
    /// GSP-to-Host interrupt flag in `HSTCTLL` (bit 7).
    pub const INTOUT: u16 = 1 << 7;
    /// Host-to-GSP interrupt flag in `HSTCTLL` (bit 3).
    pub const INTIN: u16 = 1 << 3;
    /// Halt GSP execution in `HSTCTLH` (bit 15).
    pub const HLT: u16 = 1 << 15;
    /// Cache Flush in `HSTCTLH` (bit 14).
    pub const CF: u16 = 1 << 14;
    /// Lower Byte Last in `HSTCTLH` (bit 13).
    pub const LBL: u16 = 1 << 13;
    /// Increment Host Address on Read in `HSTCTLH` (bit 12).
    pub const INCR: u16 = 1 << 12;
    /// Increment Host Address on Write in `HSTCTLH` (bit 11).
    pub const INCW: u16 = 1 << 11;
    /// NMI Mode in `HSTCTLH` (bit 9): 0 = save PC/ST on stack, 1 = skip stack push.
    pub const NMIM: u16 = 1 << 9;
    /// Trigger NMI in `HSTCTLH` (bit 8).
    pub const NMI: u16 = 1 << 8;
}

/// `INTENB` (`0xC000_0110`) and `INTPEND` (`0xC000_0120`) bit definitions.
pub mod int_bit {
    /// External Interrupt 1 (bit 1, trap 1, vector `0xFFFF_FFC0`).
    pub const X1: u16 = 1 << 1;
    /// External Interrupt 2 (bit 2, trap 2, vector `0xFFFF_FFA0`).
    pub const X2: u16 = 1 << 2;
    /// Host Interrupt (bit 9, trap 9, vector `0xFFFF_FEC0`).
    pub const HI: u16 = 1 << 9;
    /// Display Interrupt (bit 10, trap 10, vector `0xFFFF_FEA0`).
    pub const DI: u16 = 1 << 10;
    /// Window Violation Interrupt (bit 11, trap 11, vector `0xFFFF_FE80`).
    pub const WV: u16 = 1 << 11;
    /// Mask of all implemented interrupt bits.
    pub const MASK: u16 = X1 | X2 | HI | DI | WV;
}

/// On-chip I/O register word indices (offset `(bit_addr - 0xC000_0000) >> 4`).
pub mod io_reg {
    /// Horizontal End Sync (`0xC000_0000`).
    pub const HESYNC: usize = 0;
    /// Horizontal End Blank (`0xC000_0010`).
    pub const HEBLNK: usize = 1;
    /// Horizontal Start Blank (`0xC000_0020`).
    pub const HSBLNK: usize = 2;
    /// Horizontal Total (`0xC000_0030`).
    pub const HTOTAL: usize = 3;
    /// Vertical End Sync (`0xC000_0040`).
    pub const VESYNC: usize = 4;
    /// Vertical End Blank (`0xC000_0050`).
    pub const VEBLNK: usize = 5;
    /// Vertical Start Blank (`0xC000_0060`).
    pub const VSBLNK: usize = 6;
    /// Vertical Total (`0xC000_0070`).
    pub const VTOTAL: usize = 7;
    /// Display Control (`0xC000_0080`).
    pub const DPYCTL: usize = 8;
    /// Display Start (`0xC000_0090`).
    pub const DPYSTRT: usize = 9;
    /// Display Interrupt scanline (`0xC000_00A0`).
    pub const DPYINT: usize = 10;
    /// Graphics / Cache Control (`0xC000_00B0`).
    pub const CONTROL: usize = 11;
    /// Host Interface Data (`0xC000_00C0`).
    pub const HSTDATA: usize = 12;
    /// Host Interface Address Low (`0xC000_00D0`).
    pub const HSTADRL: usize = 13;
    /// Host Interface Address High (`0xC000_00E0`).
    pub const HSTADRH: usize = 14;
    /// Host Interface Control Low (`0xC000_00F0`).
    pub const HSTCTLL: usize = 15;
    /// Host Interface Control High (`0xC000_0100`).
    pub const HSTCTLH: usize = 16;
    /// Interrupt Enable (`0xC000_0110`).
    pub const INTENB: usize = 17;
    /// Interrupt Pending (`0xC000_0120`).
    pub const INTPEND: usize = 18;
    /// XY-to-Linear Source Pitch Conversion (`0xC000_0130`).
    pub const CONVSP: usize = 19;
    /// XY-to-Linear Destination Pitch Conversion (`0xC000_0140`).
    pub const CONVDP: usize = 20;
    /// Pixel Size in bits (`0xC000_0150`).
    pub const PSIZE: usize = 21;
    /// Plane Mask (low 16 bits on 34020, full 16 bits on 34010; `0xC000_0160`).
    pub const PMASK: usize = 22;
    /// TMS34020 Plane Mask High (`0xC000_0170`).
    pub const PMASKH: usize = 23;
    /// TMS34020 Mask Pitch Conversion (`0xC000_0180`).
    pub const CONVMP: usize = 24;
    /// TMS34020 Control mirror / extended (`0xC000_0190`).
    pub const CONTROL2: usize = 25;
    /// TMS34020 Configuration (`0xC000_01A0`).
    pub const CONFIG: usize = 26;
    /// Display Tap Point (`0xC000_01B0`).
    pub const DPYTAP: usize = 27;
    /// Horizontal Counter (`0xC000_01C0`).
    pub const HCOUNT: usize = 28;
    /// Vertical Counter (`0xC000_01D0`).
    pub const VCOUNT: usize = 29;
    /// Display Address (`0xC000_01E0`).
    pub const DPYADR: usize = 30;
    /// Refresh / Display Count (`0xC000_01F0`).
    pub const REFCNT: usize = 31;
    /// TMS34020 Display Start Low (`0xC000_0200`).
    pub const DPYSTL: usize = 32;
    /// TMS34020 Display Start High (`0xC000_0210`).
    pub const DPYSTH: usize = 33;
    /// TMS34020 Display Next Low (`0xC000_0220`).
    pub const DPYNXL: usize = 34;
    /// TMS34020 Display Next High (`0xC000_0230`).
    pub const DPYNXH: usize = 35;
    /// TMS34020 Display Increment Low (`0xC000_0240`).
    pub const DINCL: usize = 36;
    /// TMS34020 Display Increment High (`0xC000_0250`).
    pub const DINCH: usize = 37;
    /// TMS34020 Display Mask (`0xC000_02E0`).
    pub const DPYMSK: usize = 46;
    /// TMS34020 Set Vertical Count (`0xC000_0300`).
    pub const SETVCNT: usize = 48;
    /// TMS34020 Set Horizontal Count (`0xC000_0310`).
    pub const SETHCNT: usize = 49;
}

/// TMS34020 on-chip I/O register indices that differ from TMS34010 (TI SPVU019 Table 5-1).
///
/// The TMS34020 interleaves vertical and horizontal CRT timing registers into 32-bit pairs
/// (`VESYNC`/`HESYNC`, `VEBLNK`/`HEBLNK`, `VSBLNK`/`HSBLNK`, `VTOTAL`/`HTOTAL`, `VCOUNT`/`HCOUNT`).
pub mod io_reg34020 {
    /// Vertical End Sync (`0xC000_0000`).
    pub const VESYNC: usize = 0;
    /// Horizontal End Sync (`0xC000_0010`).
    pub const HESYNC: usize = 1;
    /// Vertical End Blank (`0xC000_0020`).
    pub const VEBLNK: usize = 2;
    /// Horizontal End Blank (`0xC000_0030`).
    pub const HEBLNK: usize = 3;
    /// Vertical Start Blank (`0xC000_0040`).
    pub const VSBLNK: usize = 4;
    /// Horizontal Start Blank (`0xC000_0050`).
    pub const HSBLNK: usize = 5;
    /// Vertical Total (`0xC000_0060`).
    pub const VTOTAL: usize = 6;
    /// Horizontal Total (`0xC000_0070`).
    pub const HTOTAL: usize = 7;
    /// Vertical Counter (`0xC000_01C0`).
    pub const VCOUNT: usize = 28;
    /// Horizontal Counter (`0xC000_01D0`).
    pub const HCOUNT: usize = 29;
}

/// Implied B-file graphics register indices (`B0..B14`).
pub mod breg {
    /// Source Address (`B0`).
    pub const SADDR: usize = 0;
    /// Source Pitch in bits (`B1`).
    pub const SPTCH: usize = 1;
    /// Destination Address (`B2`).
    pub const DADDR: usize = 2;
    /// Destination Pitch in bits (`B3`).
    pub const DPTCH: usize = 3;
    /// Screen Origin Linear Bit Address (`B4`).
    pub const OFFSET: usize = 4;
    /// Window Start `[Ymin:Xmin]` (`B5`).
    pub const WSTART: usize = 5;
    /// Window End `[Ymax:Xmax]` (`B6`).
    pub const WEND: usize = 6;
    /// Delta Y / Delta X `[DY:DX]` (`B7`).
    pub const DYDX: usize = 7;
    /// Background Color (`B8`).
    pub const COLOR0: usize = 8;
    /// Foreground Color (`B9`).
    pub const COLOR1: usize = 9;
    /// Line / PixBlt Count (`B10`).
    pub const COUNT: usize = 10;
    /// Line Diagonal Increment (`B11`).
    pub const INC1: usize = 11;
    /// Line Axial Increment / Pattern (`B12`).
    pub const INC2: usize = 12;
    /// Pattern / Temporary (`B13`).
    pub const PATTRN: usize = 13;
    /// Temporary (`B14`).
    pub const TEMP: usize = 14;
}

/// TMS340x0 processor model variant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Model {
    /// TI TMS34010 (16-bit I/O range `0xC000_0000..=0xC000_01FF`, `REV = 0`).
    #[default]
    Tms34010,
    /// TI TMS34020 (extended I/O range `0xC000_0000..=0xC000_03FF`, 32-bit `PMASK`, 32 bpp,
    /// `BLMOVE`/`CLIP`/`CMPK`/`FLINE`/`PFILL`/`RMO`/`TFILL`/`VBLT`/`VFILL`/`VLCOL`, `REV = 8`).
    Tms34020,
}

impl Model {
    /// Returns `true` if this model is a TMS34020.
    #[inline]
    #[must_use]
    pub const fn is_34020(self) -> bool {
        matches!(self, Self::Tms34020)
    }

    /// Returns the revision ID returned by the `REV` instruction.
    #[inline]
    #[must_use]
    pub const fn revision_id(self) -> u32 {
        match self {
            Self::Tms34010 => 0x0000_0000,
            Self::Tms34020 => 0x0000_0008,
        }
    }
}

/// Memory, I/O, and VRAM shift-register bus interface driven by a [`Tms34010`] processor.
///
/// All memory addresses passed to `read_u16`, `write_u16`, `shiftreg_read`, and `shiftreg_write`
/// are 16-bit-aligned **bit addresses** (bits `3..=0` are always `0`), but that the shift-register
/// hooks get a 32-bit pixel's own address, once for the pixel.
pub trait Bus {
    /// Whether [`Bus::read_is_pure`] is ever true: a board that answers it says so here, so that the
    /// others pay nothing for the search for wait loops.
    #[inline(always)]
    fn has_pure_reads(&self) -> bool {
        false
    }

    /// Whether `addr` is plain memory, whose reads change nothing and give the same until the processor
    /// writes or its run ends. [`Tms34010::run`] passes loops that only read such memory and come back
    /// with the same registers.
    #[inline(always)]
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }

    /// Read a 16-bit little-endian word at 16-bit-aligned bit address `addr`.
    fn read_u16(&mut self, addr: u32) -> u16;

    /// Write a 16-bit little-endian word at 16-bit-aligned bit address `addr`.
    fn write_u16(&mut self, addr: u32, val: u16);

    /// Optional override hook when reading on-chip I/O register `reg`
    /// (`0..32` on 34010, `0..64` on 34020). Returning `None` (default) uses the CPU's
    /// internal register value; returning `Some(v)` supplies `v` instead.
    fn read_io(&mut self, _reg: u16) -> Option<u16> {
        None
    }

    /// Optional observer callback invoked whenever on-chip I/O register `reg` is written.
    fn write_io(&mut self, _reg: u16, _val: u16) {}

    /// VRAM memory-to-shift-register transfer callback invoked on pixel reads when
    /// `DPYCTL.SRT` (bit 11) is set.
    ///
    /// Return `true` if `addr` lies in VRAM and was handled as a shift-register read;
    /// return `false` (default) to perform a normal [`Bus::read_u16`] (for ROM/DRAM).
    fn shiftreg_read(&mut self, _addr: u32) -> bool {
        false
    }

    /// VRAM shift-register-to-memory transfer callback invoked on pixel writes when
    /// `DPYCTL.SRT` (bit 11) is set (used by Midway auto-erase and fast row clears).
    ///
    /// Return `true` if `addr` lies in VRAM and was handled as a shift-register write;
    /// return `false` (default) to perform a normal [`Bus::write_u16`].
    fn shiftreg_write(&mut self, _addr: u32) -> bool {
        false
    }
}

/// Blanket implementation allowing `&mut dyn Bus` when the `dyn-bus` feature is enabled.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn has_pure_reads(&self) -> bool {
        (**self).has_pure_reads()
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }

    #[inline(always)]
    fn read_u16(&mut self, addr: u32) -> u16 {
        (**self).read_u16(addr)
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16) {
        (**self).write_u16(addr, val)
    }

    #[inline(always)]
    fn read_io(&mut self, reg: u16) -> Option<u16> {
        (**self).read_io(reg)
    }

    #[inline(always)]
    fn write_io(&mut self, reg: u16, val: u16) {
        (**self).write_io(reg, val)
    }

    #[inline(always)]
    fn shiftreg_read(&mut self, addr: u32) -> bool {
        (**self).shiftreg_read(addr)
    }

    #[inline(always)]
    fn shiftreg_write(&mut self, addr: u32) -> bool {
        (**self).shiftreg_write(addr)
    }
}

/// Texas Instruments TMS34010 / TMS34020 Graphics System Processor state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tms34010 {
    /// Selected GSP variant.
    model: Model,
    /// A-file general-purpose registers `A0..A14`.
    pub a: [u32; 15],
    /// B-file general-purpose / implied graphics registers `B0..B14`.
    pub b: [u32; 15],
    /// Shared stack pointer (`A15` / `B15` / `SP`).
    pub sp: u32,
    /// Program Counter (32-bit bit address, low 4 bits always 0).
    pub pc: u32,
    /// Status register (`ST`).
    pub st: u32,
    /// On-chip I/O registers (`0..32` on 34010, `0..64` on 34020).
    pub io: [u16; 64],
    /// External `INT1` line level.
    irq1_line: bool,
    /// External `INT2` line level.
    irq2_line: bool,
    /// Edge-latched NMI pending flag.
    nmi_pending: bool,
    /// TMS34020 VRAM color latch (`VLCOL`).
    vram_color_latch: u32,
    /// Total CPU cycles executed since creation or reset.
    cycles: u64,
    /// The loop that may be a wait (`spin.rs`), which no savestate has.
    spin: spin::Spin,
}

impl Default for Tms34010 {
    fn default() -> Self {
        Self::new()
    }
}

impl Tms34010 {
    /// Create a new TMS34010 (`Model::Tms34010`) in power-on reset state.
    ///
    /// Call [`Tms34010::reset`] with a [`Bus`] to load the initial `PC` from `0xFFFF_FFE0`.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_model(Model::Tms34010)
    }

    /// Create a new TMS34020 (`Model::Tms34020`) in power-on reset state.
    #[must_use]
    pub const fn tms34020() -> Self {
        Self::with_model(Model::Tms34020)
    }

    /// Create a new processor of the specified [`Model`] in power-on reset state.
    #[must_use]
    pub const fn with_model(model: Model) -> Self {
        Self {
            model,
            a: [0; 15],
            b: [0; 15],
            sp: 0,
            pc: 0,
            st: st::RESET,
            io: [0; 64],
            irq1_line: false,
            irq2_line: false,
            nmi_pending: false,
            vram_color_latch: 0,
            cycles: 0,
            spin: spin::Spin::NONE,
        }
    }

    /// Returns the configured [`Model`].
    #[inline]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Returns total cycles executed since creation or reset.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Returns `true` if halted by the host interface (`HSTCTLH.HLT`).
    #[inline]
    #[must_use]
    pub const fn is_halted(&self) -> bool {
        (self.io[io_reg::HSTCTLH] & hstctl::HLT) != 0
    }

    /// Reset CPU state and load the reset vector from bit address `0xFFFF_FFE0`.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.reset_body(&mut bus);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.reset_body(bus);
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn reset_body<B: Bus>(&mut self, bus: &mut B) {
        let model = self.model;
        *self = Self::with_model(model);
        self.pc = self.read_u32_aligned(bus, 0xFFFF_FFE0) & !0xF;
    }

    /// Read a register from file `b_file` (`false` = A-file, `true` = B-file), index `0..=15`.
    #[inline(always)]
    #[must_use]
    pub const fn reg(&self, b_file: bool, idx: usize) -> u32 {
        let idx = idx & 15;
        if idx == 15 {
            self.sp
        } else if b_file {
            self.b[idx]
        } else {
            self.a[idx]
        }
    }

    /// Write a register in file `b_file` (`false` = A-file, `true` = B-file), index `0..=15`.
    #[inline(always)]
    pub fn set_reg(&mut self, b_file: bool, idx: usize, val: u32) {
        let idx = idx & 15;
        if idx == 15 {
            self.sp = val;
        } else if b_file {
            self.b[idx] = val;
        } else {
            self.a[idx] = val;
        }
    }

    /// Returns the bit width (`1..=32`) of field `field` (`0` or `1`).
    #[inline(always)]
    #[must_use]
    pub const fn field_size(&self, field: u8) -> u32 {
        let raw = if field == 0 { self.st & 0x1F } else { (self.st >> 6) & 0x1F };
        if raw == 0 { 32 } else { raw }
    }

    /// Returns `true` if field `field` (`0` or `1`) sign-extends on memory reads.
    #[inline(always)]
    #[must_use]
    pub const fn field_signed(&self, field: u8) -> bool {
        if field == 0 { (self.st & st::FE0) != 0 } else { (self.st & st::FE1) != 0 }
    }

    /// Assert or deassert the external `INT1` interrupt line.
    #[inline]
    pub fn set_irq1(&mut self, asserted: bool) {
        self.irq1_line = asserted;
        if asserted {
            self.io[io_reg::INTPEND] |= int_bit::X1;
        } else {
            self.io[io_reg::INTPEND] &= !int_bit::X1;
        }
    }

    /// Assert or deassert the external `INT2` interrupt line.
    #[inline]
    pub fn set_irq2(&mut self, asserted: bool) {
        self.irq2_line = asserted;
        if asserted {
            self.io[io_reg::INTPEND] |= int_bit::X2;
        } else {
            self.io[io_reg::INTPEND] &= !int_bit::X2;
        }
    }

    /// Latch a non-maskable interrupt (`NMI`, trap 8, vector `0xFFFF_FEE0`).
    #[inline]
    pub fn raise_nmi(&mut self) {
        self.nmi_pending = true;
    }

    /// Update the vertical scanline counter (`VCOUNT`) and trigger `DPYINT` (`INTPEND.DI`)
    /// when `vcount == DPYINT`. Also updates `DPYADR` on active display lines when `DPYCTL.ENV`
    /// is set.
    pub fn set_scanline(&mut self, vcount: u16) {
        let is_20 = self.model.is_34020();
        let vcount_reg = if is_20 { io_reg34020::VCOUNT } else { io_reg::VCOUNT };
        self.io[vcount_reg] = vcount;
        if vcount == self.io[io_reg::DPYINT] {
            self.io[io_reg::INTPEND] |= int_bit::DI;
        }
        let dpyctl = self.io[io_reg::DPYCTL];
        if (dpyctl & dpyctl::ENV) != 0 {
            let veblnk = self.io[if is_20 { io_reg34020::VEBLNK } else { io_reg::VEBLNK }];
            let vsblnk = self.io[if is_20 { io_reg34020::VSBLNK } else { io_reg::VSBLNK }];
            if vcount == vsblnk {
                if !is_20 {
                    self.io[io_reg::DPYADR] = self.io[io_reg::DPYSTRT];
                } else {
                    self.io[io_reg::DPYNXL] = self.io[io_reg::DPYSTL] & 0xFFE0;
                    self.io[io_reg::DPYNXH] = self.io[io_reg::DPYSTH];
                }
            } else if vcount >= veblnk && vcount < vsblnk {
                if !is_20 {
                    let dpyadr = self.io[io_reg::DPYADR];
                    self.io[io_reg::DPYADR] = if (dpyadr & 3) == 0 {
                        (dpyadr & 0xFFFC).wrapping_sub(dpyctl & dpyctl::UDT_MASK)
                            | (self.io[io_reg::DPYSTRT] & 3)
                    } else {
                        (dpyadr & 0xFFFC) | (dpyadr.wrapping_sub(1) & 3)
                    };
                } else {
                    let mut dpynx = u32::from(self.io[io_reg::DPYNXL])
                        | (u32::from(self.io[io_reg::DPYNXH]) << 16);
                    let dinc = u32::from(self.io[io_reg::DINCL])
                        | (u32::from(self.io[io_reg::DINCH]) << 16);
                    dpynx = (dpynx & 0xFFFF_FFE0) | (dpynx.wrapping_add(dinc) & 0x1F);
                    if (dpynx & 0x1F) == 0 {
                        dpynx = dpynx.wrapping_add(dinc & 0xFFFF_FFE0);
                    }
                    self.io[io_reg::DPYNXL] = dpynx as u16;
                    self.io[io_reg::DPYNXH] = (dpynx >> 16) as u16;
                }
            }
        }
    }

    /// Advance `VCOUNT` by one scanline, wrapping from `VTOTAL` back to `0`, and apply
    /// [`Tms34010::set_scanline`]. Returns the new `VCOUNT`.
    pub fn advance_scanline(&mut self) -> u16 {
        let is_20 = self.model.is_34020();
        let vtotal = self.io[if is_20 { io_reg34020::VTOTAL } else { io_reg::VTOTAL }];
        let cur = self.io[if is_20 { io_reg34020::VCOUNT } else { io_reg::VCOUNT }];
        let next = if vtotal != 0 && cur >= vtotal { 0 } else { cur.wrapping_add(1) };
        self.set_scanline(next);
        next
    }

    /// Read one of the 4 host interface registers (`HFS1:HFS0` = `reg & 3`: `0` = `HSTADRL`,
    /// `1` = `HSTADRH`, `2` = `HSTDATA`, `3` = `HSTCTLL`/`HSTCTLH` packed as `(HSTCTLH << 8) | HSTCTLL`).
    ///
    /// Reading `HSTDATA` (`reg == 2`) reads the 16-bit memory word at `HSTADR`, and
    /// auto-increments `HSTADR` by 16 bits when `HSTCTLH.INCR` (bit 12) is set.
    pub fn host_read<B: Bus>(&mut self, bus: &mut B, reg: u8) -> u16 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.host_read_body(&mut bus, reg)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.host_read_body(bus, reg)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn host_read_body<B: Bus>(&mut self, bus: &mut B, reg: u8) -> u16 {
        match reg & 3 {
            0 => self.io[io_reg::HSTADRL],
            1 => self.io[io_reg::HSTADRH],
            2 => {
                let addr = self.host_addr();
                let val = self.read_word_mem(bus, addr);
                self.io[io_reg::HSTDATA] = val;
                if (self.io[io_reg::HSTCTLH] & hstctl::INCR) != 0 {
                    self.set_host_addr(addr.wrapping_add(16));
                }
                val
            }
            _ => (self.io[io_reg::HSTCTLH] & 0xFF00) | (self.io[io_reg::HSTCTLL] & 0x00FF),
        }
    }

    /// Write one of the 4 host interface registers (`HFS1:HFS0` = `reg & 3`: `0` = `HSTADRL`,
    /// `1` = `HSTADRH`, `2` = `HSTDATA`, `3` = `HSTCTLL`/`HSTCTLH` packed as `(HSTCTLH << 8) | HSTCTLL`).
    ///
    /// Writing `HSTDATA` (`reg == 2`) writes to memory at `HSTADR` and auto-increments `HSTADR`
    /// by 16 bits when `HSTCTLH.INCW` (bit 11) is set. Writing `HSTCTLL.INTIN` (bit 3) sets
    /// `INTPEND.HI`, clearing `HSTCTLL.INTOUT` (bit 7 = 0) acknowledges GSP-to-host IRQ, and
    /// writing `HSTCTLH.NMI` latches an NMI.
    pub fn host_write<B: Bus>(&mut self, bus: &mut B, reg: u8, val: u16) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.host_write_body(&mut bus, reg, val);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.host_write_body(bus, reg, val);
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn host_write_body<B: Bus>(&mut self, bus: &mut B, reg: u8, val: u16) {
        match reg & 3 {
            0 => self.io[io_reg::HSTADRL] = val & !0xF,
            1 => self.io[io_reg::HSTADRH] = val,
            2 => {
                self.io[io_reg::HSTDATA] = val;
                let addr = self.host_addr();
                self.write_word_mem(bus, addr, val);
                if (self.io[io_reg::HSTCTLH] & hstctl::INCW) != 0 {
                    self.set_host_addr(addr.wrapping_add(16));
                }
            }
            _ => {
                let old_lo = self.io[io_reg::HSTCTLL] & 0x00FF;
                // Host modifies MSGIN (2..0), sets INTIN (bit 3), and can clear INTOUT (bit 7).
                let mut new_lo = (old_lo & 0xFFF8) | (val & 0x0007);
                new_lo &= val | !hstctl::INTOUT;
                new_lo |= val & hstctl::INTIN;
                self.io[io_reg::HSTCTLL] = new_lo & 0x00FF;
                if (new_lo & hstctl::INTIN) != 0 {
                    self.io[io_reg::INTPEND] |= int_bit::HI;
                }
                let hi = val & 0xFF00;
                self.io[io_reg::HSTCTLH] = hi;
                if (hi & hstctl::NMI) != 0 {
                    self.nmi_pending = true;
                }
            }
        }
    }

    #[inline]
    const fn host_addr(&self) -> u32 {
        (((self.io[io_reg::HSTADRH] as u32) << 16) | (self.io[io_reg::HSTADRL] as u32)) & !0xF
    }

    #[inline]
    fn set_host_addr(&mut self, addr: u32) {
        let aligned = addr & !0xF;
        self.io[io_reg::HSTADRL] = aligned as u16;
        self.io[io_reg::HSTADRH] = (aligned >> 16) as u16;
    }

    /// Execute one instruction (or service a pending interrupt / idle while halted) and return
    /// the number of CPU cycles consumed.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    /// Execute instructions until at least `target_cycles` have elapsed, returning the actual
    /// number of cycles executed.
    pub fn run<B: Bus>(&mut self, bus: &mut B, target_cycles: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, target_cycles)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, target_cycles)
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, target_cycles: u32) -> u32 {
        if self.is_halted() {
            self.cycles = self.cycles.wrapping_add(u64::from(target_cycles));
            return target_cycles;
        }
        let mut elapsed = 0u32;
        let pure = bus.has_pure_reads();
        self.forget_wait();
        while elapsed < target_cycles {
            if self.is_halted() {
                let rem = target_cycles - elapsed;
                self.cycles = self.cycles.wrapping_add(u64::from(rem));
                return target_cycles;
            }
            let from = self.pc;
            let cyc = if self.has_pending_interrupt() {
                self.take_pending_interrupt(bus)
            } else {
                self.execute_one(bus)
            };
            self.cycles = self.cycles.wrapping_add(u64::from(cyc));
            elapsed = elapsed.saturating_add(cyc);
            if pure && self.pc < from && elapsed < target_cycles {
                let passed = self.pass_wait(from, target_cycles - elapsed);
                self.cycles = self.cycles.wrapping_add(u64::from(passed));
                elapsed += passed;
            }
        }
        elapsed
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        if self.is_halted() {
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }

        let cyc = if self.has_pending_interrupt() {
            self.take_pending_interrupt(bus)
        } else {
            self.execute_one(bus)
        };
        self.cycles = self.cycles.wrapping_add(u64::from(cyc));
        cyc
    }

    /// Hot-path check for NMI or enabled maskable interrupt, preserving level-sensitive
    /// `INTPEND` refresh semantics when `ST.IE == 1`.
    #[inline(always)]
    fn has_pending_interrupt(&mut self) -> bool {
        if self.nmi_pending {
            return true;
        }
        if (self.st & st::IE) == 0 {
            return false;
        }
        if self.irq1_line || self.irq2_line {
            if self.irq1_line {
                self.io[io_reg::INTPEND] |= int_bit::X1;
            }
            if self.irq2_line {
                self.io[io_reg::INTPEND] |= int_bit::X2;
            }
        }
        (self.io[io_reg::INTPEND] & self.io[io_reg::INTENB] & int_bit::MASK) != 0
    }

    /// Cold-path interrupt dispatch (called only when `has_pending_interrupt()` is true).
    #[cold]
    #[inline(never)]
    fn take_pending_interrupt<B: Bus>(&mut self, bus: &mut B) -> u32 {
        if self.nmi_pending {
            self.nmi_pending = false;
            let skip_push = (self.io[io_reg::HSTCTLH] & hstctl::NMIM) != 0;
            if !skip_push {
                self.push_u32(bus, self.pc);
                self.push_u32(bus, self.st);
            }
            self.st = st::RESET;
            self.pc = self.read_u32_aligned(bus, 0xFFFF_FEE0) & !0xF;
            return 16;
        }

        let active = self.io[io_reg::INTPEND] & self.io[io_reg::INTENB] & int_bit::MASK;
        // Priority order per SPVU001B Table 8-1: INT1 (1) > INT2 (2) > HI (9) > DI (10) > WV (11).
        let trap_num: u32 = if (active & int_bit::X1) != 0 {
            1
        } else if (active & int_bit::X2) != 0 {
            2
        } else if (active & int_bit::HI) != 0 {
            9
        } else if (active & int_bit::DI) != 0 {
            10
        } else {
            11
        };

        self.take_trap(bus, trap_num);
        16
    }

    /// Push `PC` and `ST`, reset `ST` to `0x0000_0010` (`FS0=16, FS1=32, IE=0`), and vector to trap `n` (`0..=31`).
    pub(crate) fn take_trap<B: Bus>(&mut self, bus: &mut B, trap_num: u32) {
        self.push_u32(bus, self.pc);
        self.push_u32(bus, self.st);
        self.st = st::RESET;
        let vec_addr = 0xFFFF_FFE0u32.wrapping_sub((trap_num & 31) << 5);
        self.pc = self.read_u32_aligned(bus, vec_addr) & !0xF;
    }
}
