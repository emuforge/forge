//! Motorola MC6800 / MC6802 / MC6808 / MC6801 / MC6803 and Hitachi HD63701
//! 8-bit microprocessor family core.
//!
//! Written from public Motorola and Hitachi documentation:
//! - Motorola *M6800 Microprocessor Applications Manual* and *MC6800/MC6802/MC6808 Data Sheets*;
//! - Motorola *MC6801/MC6803 Reference Manual* (16-bit `D` accumulator ops, `MUL`, `ABX`,
//!   `PSHX`/`PULX`, `LSRD`/`ASLD`, `ADDD`/`SUBD`/`LDD`/`STD`, `BRN`, `JSR` direct, internal
//!   128-byte RAM, and 16-bit free-running timer with input capture, output compare, and overflow
//!   interrupts);
//! - Hitachi *HD6301 / HD63701 Microcomputer Handbook* (`AIM`, `OIM`, `EIM`, `TIM`, `XGDX`,
//!   `SLP`, and illegal-opcode `TRAP` vector);
//! - Motorola *M68HC11 Reference Manual*, `CLI`: a `CLI` that clears `I` lets the next
//!   instruction run before a pending maskable interrupt is taken.
//!
//! Safe Rust (`#![forbid(unsafe_code)]`), zero per-step heap allocations, and full `forge-state`
//! serialization (`6800` v2).

#![forbid(unsafe_code)]

mod execute;

use forge_state::{StateIo, Stateful};

/// Condition Code Register (`CC`) bit masks (`11HINZVC`).
pub mod cc {
    /// Fixed high bits (`0xC0`), always read as `1`.
    pub const FIXED: u8 = 0xC0;
    /// Half-carry from bit 3 to bit 4 (`0x20`).
    pub const H: u8 = 0x20;
    /// Maskable interrupt inhibit (`0x10`).
    pub const I: u8 = 0x10;
    /// Negative (`0x08`).
    pub const N: u8 = 0x08;
    /// Zero (`0x04`).
    pub const Z: u8 = 0x04;
    /// Two's-complement overflow (`0x02`).
    pub const V: u8 = 0x02;
    /// Carry / borrow (`0x01`).
    pub const C: u8 = 0x01;
}

/// Hardware interrupt vectors at the top of the 64 KiB address space.
pub mod vector {
    /// HD63701 illegal opcode / address error trap (`$FFEE`).
    pub const TRAP: u16 = 0xFFEE;
    /// MC6801/6803/HD63701 Serial Communications Interface (`$FFF0`).
    pub const SCI: u16 = 0xFFF0;
    /// MC6801/6803/HD63701 Timer Overflow (`$FFF2`).
    pub const TOF: u16 = 0xFFF2;
    /// MC6801/6803/HD63701 Timer Output Compare (`$FFF4`).
    pub const OCF: u16 = 0xFFF4;
    /// MC6801/6803/HD63701 Timer Input Capture (`$FFF6`).
    pub const ICF: u16 = 0xFFF6;
    /// External maskable interrupt (`IRQ` / `IRQ1`, `$FFF8`).
    pub const IRQ: u16 = 0xFFF8;
    /// Software interrupt (`SWI`, `$FFFA`).
    pub const SWI: u16 = 0xFFFA;
    /// Non-maskable interrupt (`NMI`, `$FFFC`).
    pub const NMI: u16 = 0xFFFC;
    /// Reset vector (`RESET`, `$FFFE`).
    pub const RESET: u16 = 0xFFFE;
}

/// Timer Control and Status Register (`TCSR`, `$0008`) bit masks on 6801/6803/HD63701.
pub mod tcsr {
    /// Input Capture Flag (`0x80`, read-only status).
    pub const ICF: u8 = 0x80;
    /// Output Compare Flag (`0x40`, read-only status).
    pub const OCF: u8 = 0x40;
    /// Timer Overflow Flag (`0x20`, read-only status).
    pub const TOF: u8 = 0x20;
    /// Enable Input Capture Interrupt (`0x10`).
    pub const EICI: u8 = 0x10;
    /// Enable Output Compare Interrupt (`0x08`).
    pub const EOCI: u8 = 0x08;
    /// Enable Timer Overflow Interrupt (`0x04`).
    pub const ETOI: u8 = 0x04;
    /// Input Edge polarity (`0x02`: 0 = falling, 1 = rising).
    pub const IEDG: u8 = 0x02;
    /// Output Level driven on compare match (`0x01`).
    pub const OLVL: u8 = 0x01;
}

/// Supported processor variants in the M6800 family.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Variant {
    /// Original Motorola MC6800 (no internal RAM or timer).
    #[default]
    M6800,
    /// Motorola MC6802 (MC6800 ISA with 128 bytes of internal RAM at `$0000..=$007F`).
    M6802,
    /// Motorola MC6808 (MC6800 ISA with on-chip oscillator, no internal RAM).
    M6808,
    /// Motorola MC6801 (6801 ISA extensions, 128B internal RAM at `$0080..=$00FF`, internal timer).
    M6801,
    /// Motorola MC6803 (ROM-less MC6801 with identical ISA, internal 128B RAM, and timer).
    M6803,
    /// Hitachi HD63701 / HD6301 (6801 superset with `AIM`/`OIM`/`EIM`/`TIM`/`XGDX`/`SLP`/`TRAP`).
    Hd63701,
}

impl Variant {
    /// Returns `true` if this variant supports the MC6801/MC6803 ISA extensions.
    #[inline]
    #[must_use]
    pub const fn has_6801_isa(self) -> bool {
        matches!(self, Self::M6801 | Self::M6803 | Self::Hd63701)
    }

    /// Returns `true` if this variant supports the Hitachi HD63701/HD6301 extensions.
    #[inline]
    #[must_use]
    pub const fn is_hd63701(self) -> bool {
        matches!(self, Self::Hd63701)
    }

    /// Returns `true` if this variant has the 6801/6803/HD63701 internal I/O register block
    /// (`$0000..=$001F`) and 16-bit free-running timer.
    #[inline]
    #[must_use]
    pub const fn has_6801_io(self) -> bool {
        matches!(self, Self::M6801 | Self::M6803 | Self::Hd63701)
    }

    /// Returns `true` if this variant has 128 bytes of internal RAM.
    #[inline]
    #[must_use]
    pub const fn has_internal_ram(self) -> bool {
        matches!(self, Self::M6802 | Self::M6801 | Self::M6803 | Self::Hd63701)
    }
}

/// Memory and I/O port interface between an M6800-family CPU and a host system bus.
pub trait Bus {
    /// Reads one byte from the 16-bit address bus.
    fn read(&mut self, addr: u16) -> u8;

    /// Fetches an instruction opcode or immediate operand byte from `addr`.
    ///
    /// Defaults to [`Bus::read`]; machines that distinguish code fetches from data reads may
    /// override this method.
    #[inline]
    fn fetch(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }

    /// Writes one byte to the 16-bit address bus.
    fn write(&mut self, addr: u16, val: u8);

    /// Reads external input pin levels for an on-chip I/O port (`1..=4`) on 6801/6803/HD63701.
    #[inline]
    fn read_port(&mut self, _port: u8) -> u8 {
        0xFF
    }

    /// Receives output pin levels written to an on-chip I/O port (`1..=4`) on 6801/6803/HD63701.
    #[inline]
    fn write_port(&mut self, _port: u8, _val: u8) {}
}

/// Motorola MC6800 / MC6802 / MC6808 / MC6801 / MC6803 / Hitachi HD63701 CPU core.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// Selected silicon variant.
    pub variant: Variant,
    /// Accumulator A (high byte of 16-bit accumulator `D`).
    pub a: u8,
    /// Accumulator B (low byte of 16-bit accumulator `D`).
    pub b: u8,
    /// 16-bit Index register X.
    pub x: u16,
    /// 16-bit Stack Pointer.
    pub sp: u16,
    /// 16-bit Program Counter.
    pub pc: u16,
    /// Condition Code register (`11HINZVC`).
    pub cc: u8,
    /// True while halted in `WAI` (registers already pushed on the stack).
    pub wai: bool,
    /// True while halted in HD63701 `SLP` (registers not pushed; wakes on any interrupt).
    pub sleeping: bool,
    /// Level-sensitive external IRQ (`IRQ` / `IRQ1`) line state (`true` = asserted).
    pub irq_line: bool,
    /// Latched edge-triggered NMI request.
    pub nmi_pending: bool,
    /// Previous NMI line level for rising-edge detection (`false -> true`).
    pub nmi_prev: bool,
    /// Total executed E-clock cycles since reset.
    pub cycles: u64,

    // On-chip 6801/6803/HD63701 / 6802 internal peripherals.
    /// Enables internal RAM and `$0000..=$001F` register decoding when supported by `variant`.
    pub internal_peripherals: bool,
    /// 128-byte internal RAM (`$0000..=$007F` on MC6802; `$0080..=$00FF` on 6801/6803/HD63701).
    pub internal_ram: [u8; 128],
    /// RAM Control Register (`$0014`; bit 6 = `RAME`, bit 7 = `STBY`).
    pub ramcr: u8,
    /// Data Direction Registers for on-chip ports 1..=4.
    pub ddr: [u8; 4],
    /// Output Data Latches for on-chip ports 1..=4.
    pub port_out: [u8; 4],
    /// Port 3 Control/Status Register (`$000F`).
    pub p3csr: u8,
    /// SCI Rate and Mode Control Register (`$0010`).
    pub rmcr: u8,
    /// SCI Transmit/Receive Control and Status Register (`$0011`).
    pub trcsr: u8,
    /// SCI Receive Data Register (`$0012`).
    pub rdr: u8,
    /// SCI Transmit Data Register (`$0013`).
    pub tdr: u8,
    /// Reserved / extended internal register bytes (`$0015..=$001F`).
    pub ext_io: [u8; 11],

    /// Timer Control and Status Register (`$0008`).
    pub tcsr: u8,
    /// 16-bit free-running timer counter (`$0009:$000A`).
    pub counter: u16,
    /// Latched low byte of `counter` captured on read of `$0009`.
    counter_latch: u8,
    /// 16-bit Output Compare Register (`$000B:$000C`).
    pub ocr: u16,
    /// 16-bit Input Capture Register (`$000D:$000E`).
    pub icr: u16,
    /// Snapshot of TCSR status flags seen during the last read of `$0008` (for 2-step flag clear).
    tcsr_read_flags: u8,
    /// Output compare match is inhibited between writing `$000B` (OCRH) and writing `$000C` (OCRL).
    ocr_inhibit: bool,
    /// Previous timer input pin (`TIN`) level for edge-triggered Input Capture.
    tin_prev: bool,
    /// Set by a `CLI` that clears `I`: a pending maskable interrupt waits one more instruction
    /// (Motorola M68HC11 Reference Manual, `CLI`: "one E-clock cycle delay in the clearing
    /// mechanism", the following instruction always runs first).
    cli_delay: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new(Variant::M6800)
    }
}

impl Cpu {
    /// Creates a new CPU instance for the given silicon `variant`.
    #[must_use]
    pub const fn new(variant: Variant) -> Self {
        let internal_peripherals = variant.has_internal_ram() || variant.has_6801_io();
        Self {
            variant,
            a: 0,
            b: 0,
            x: 0,
            sp: 0,
            pc: 0,
            cc: cc::FIXED | cc::I,
            wai: false,
            sleeping: false,
            cli_delay: false,
            irq_line: false,
            nmi_pending: false,
            nmi_prev: false,
            cycles: 0,
            internal_peripherals,
            internal_ram: [0; 128],
            ramcr: 0xC0,
            ddr: [0; 4],
            port_out: [0; 4],
            p3csr: 0,
            rmcr: 0,
            trcsr: 0x20,
            rdr: 0,
            tdr: 0,
            ext_io: [0; 11],
            tcsr: 0,
            counter: 0,
            counter_latch: 0,
            ocr: 0xFFFF,
            icr: 0,
            tcsr_read_flags: 0,
            ocr_inhibit: false,
            tin_prev: false,
        }
    }

    /// Returns the 16-bit combined accumulator `D = (A << 8) | B`.
    #[inline]
    #[must_use]
    pub const fn d(&self) -> u16 {
        ((self.a as u16) << 8) | (self.b as u16)
    }

    /// Sets the 16-bit combined accumulator `D` (`A = high`, `B = low`).
    #[inline]
    pub const fn set_d(&mut self, val: u16) {
        self.a = (val >> 8) as u8;
        self.b = val as u8;
    }

    /// Resets the CPU, resets internal timer/registers, and loads `PC` from `$FFFE..=$FFFF`.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.a = 0;
        self.b = 0;
        self.x = 0;
        self.sp = 0;
        self.cc = cc::FIXED | cc::I;
        self.wai = false;
        self.sleeping = false;
        self.cli_delay = false;
        self.irq_line = false;
        self.nmi_pending = false;
        self.nmi_prev = false;
        self.cycles = 0;

        self.ramcr = 0xC0;
        self.ddr = [0; 4];
        self.port_out = [0; 4];
        self.p3csr = 0;
        self.rmcr = 0;
        self.trcsr = 0x20;
        self.rdr = 0;
        self.tdr = 0;
        self.ext_io = [0; 11];

        self.tcsr = 0;
        self.counter = 0;
        self.counter_latch = 0;
        self.ocr = 0xFFFF;
        self.icr = 0;
        self.tcsr_read_flags = 0;
        self.ocr_inhibit = false;
        self.tin_prev = false;

        self.pc = self.mem_read16(bus, vector::RESET);
    }

    /// Sets the level-sensitive external `IRQ` (`IRQ1`) input line.
    #[inline]
    pub fn set_irq(&mut self, asserted: bool) {
        self.irq_line = asserted;
    }

    /// Sets the edge-sensitive `NMI` input line (latches on `false -> true` transition).
    #[inline]
    pub fn set_nmi(&mut self, asserted: bool) {
        if asserted && !self.nmi_prev {
            self.nmi_pending = true;
        }
        self.nmi_prev = asserted;
    }

    /// Drives the 6801/6803/HD63701 Timer Input (`TIN`) pin.
    ///
    /// Captures the current free-running counter into `ICR` and sets `TCSR.ICF` when the edge
    /// matches `TCSR.IEDG` (`0` = falling edge, `1` = rising edge).
    pub fn set_tin(&mut self, level: bool) {
        if level != self.tin_prev {
            self.tin_prev = level;
            if self.variant.has_6801_io() {
                let rising = (self.tcsr & tcsr::IEDG) != 0;
                if level == rising {
                    self.icr = self.counter;
                    self.tcsr |= tcsr::ICF;
                }
            }
        }
    }

    /// Directly triggers a Timer Input Capture event, latching `counter` into `ICR` and setting
    /// `TCSR.ICF`.
    #[inline]
    pub fn trigger_input_capture(&mut self) {
        if self.variant.has_6801_io() {
            self.icr = self.counter;
            self.tcsr |= tcsr::ICF;
        }
    }

    /// Returns `true` if any internal 6801/6803/HD63701 timer interrupt is both flagged and
    /// enabled (`ICF & EICI`, `OCF & EOCI`, or `TOF & ETOI`).
    #[inline]
    #[must_use]
    pub const fn timer_irq_pending(&self) -> bool {
        if !self.variant.has_6801_io() {
            return false;
        }
        ((self.tcsr & tcsr::ICF) != 0 && (self.tcsr & tcsr::EICI) != 0)
            || ((self.tcsr & tcsr::OCF) != 0 && (self.tcsr & tcsr::EOCI) != 0)
            || ((self.tcsr & tcsr::TOF) != 0 && (self.tcsr & tcsr::ETOI) != 0)
    }

    /// Reads a byte through the CPU's internal peripheral decoder (if enabled) or external `bus`.
    #[inline]
    pub(crate) fn mem_read(&mut self, bus: &mut impl Bus, addr: u16) -> u8 {
        if self.internal_peripherals {
            if self.variant.has_6801_io() && addr < 0x0020 {
                return self.read_internal_io(bus, addr as u8);
            }
            if self.variant == Variant::M6802 && addr < 0x0080 {
                return self.internal_ram[usize::from(addr)];
            }
            if self.variant.has_6801_io()
                && (0x0080..=0x00FF).contains(&addr)
                && (self.ramcr & 0x40) != 0
            {
                return self.internal_ram[usize::from(addr - 0x0080)];
            }
        }
        bus.read(addr)
    }

    /// Fetches a code/operand byte through internal RAM (if mapped) or `bus.fetch`.
    #[inline]
    pub(crate) fn mem_fetch(&mut self, bus: &mut impl Bus, addr: u16) -> u8 {
        if self.internal_peripherals {
            if self.variant.has_6801_io() && addr < 0x0020 {
                return self.read_internal_io(bus, addr as u8);
            }
            if self.variant == Variant::M6802 && addr < 0x0080 {
                return self.internal_ram[usize::from(addr)];
            }
            if self.variant.has_6801_io()
                && (0x0080..=0x00FF).contains(&addr)
                && (self.ramcr & 0x40) != 0
            {
                return self.internal_ram[usize::from(addr - 0x0080)];
            }
        }
        bus.fetch(addr)
    }

    /// Writes a byte through the CPU's internal peripheral decoder (if enabled) or external `bus`.
    #[inline]
    pub(crate) fn mem_write(&mut self, bus: &mut impl Bus, addr: u16, val: u8) {
        if self.internal_peripherals {
            if self.variant.has_6801_io() && addr < 0x0020 {
                self.write_internal_io(bus, addr as u8, val);
                return;
            }
            if self.variant == Variant::M6802 && addr < 0x0080 {
                self.internal_ram[usize::from(addr)] = val;
                return;
            }
            if self.variant.has_6801_io()
                && (0x0080..=0x00FF).contains(&addr)
                && (self.ramcr & 0x40) != 0
            {
                self.internal_ram[usize::from(addr - 0x0080)] = val;
                return;
            }
        }
        bus.write(addr, val);
    }

    #[inline]
    pub(crate) fn mem_read16(&mut self, bus: &mut impl Bus, addr: u16) -> u16 {
        let hi = u16::from(self.mem_read(bus, addr));
        let lo = u16::from(self.mem_read(bus, addr.wrapping_add(1)));
        (hi << 8) | lo
    }

    #[inline]
    pub(crate) fn mem_write16(&mut self, bus: &mut impl Bus, addr: u16, val: u16) {
        self.mem_write(bus, addr, (val >> 8) as u8);
        self.mem_write(bus, addr.wrapping_add(1), val as u8);
    }

    fn read_internal_io(&mut self, bus: &mut impl Bus, reg: u8) -> u8 {
        match reg {
            0x00 | 0x01 => 0xFF,
            0x02 => {
                let ext = bus.read_port(1);
                (self.port_out[0] & self.ddr[0]) | (ext & !self.ddr[0])
            }
            0x03 => {
                let ext = bus.read_port(2);
                (self.port_out[1] & self.ddr[1]) | (ext & !self.ddr[1])
            }
            0x04 | 0x05 => 0xFF,
            0x06 => {
                let ext = bus.read_port(3);
                (self.port_out[2] & self.ddr[2]) | (ext & !self.ddr[2])
            }
            0x07 => {
                let ext = bus.read_port(4);
                (self.port_out[3] & self.ddr[3]) | (ext & !self.ddr[3])
            }
            0x08 => {
                // Reading TCSR arms the two-step clear sequence for ICF/OCF/TOF.
                self.tcsr_read_flags |= self.tcsr & (tcsr::ICF | tcsr::OCF | tcsr::TOF);
                self.tcsr
            }
            0x09 => {
                // Reading FRCH latches FRCL and clears TOF if TCSR was previously read with TOF=1.
                if (self.tcsr_read_flags & tcsr::TOF) != 0 {
                    self.tcsr &= !tcsr::TOF;
                    self.tcsr_read_flags &= !tcsr::TOF;
                }
                self.counter_latch = self.counter as u8;
                (self.counter >> 8) as u8
            }
            0x0A => self.counter_latch,
            0x0B => (self.ocr >> 8) as u8,
            0x0C => self.ocr as u8,
            0x0D => {
                // Reading ICRH clears ICF if TCSR was previously read with ICF=1.
                if (self.tcsr_read_flags & tcsr::ICF) != 0 {
                    self.tcsr &= !tcsr::ICF;
                    self.tcsr_read_flags &= !tcsr::ICF;
                }
                (self.icr >> 8) as u8
            }
            0x0E => self.icr as u8,
            0x0F => self.p3csr,
            0x10 => self.rmcr,
            0x11 => self.trcsr,
            0x12 => self.rdr,
            0x13 => self.tdr,
            0x14 => self.ramcr,
            0x15..=0x1F => self.ext_io[usize::from(reg - 0x15)],
            _ => 0xFF,
        }
    }

    fn write_internal_io(&mut self, bus: &mut impl Bus, reg: u8, val: u8) {
        match reg {
            0x00 => {
                if self.ddr[0] != val {
                    self.ddr[0] = val;
                    bus.write_port(1, (self.port_out[0] & self.ddr[0]) | (!self.ddr[0]));
                }
            }
            0x01 => {
                if self.ddr[1] != val {
                    self.ddr[1] = val;
                    bus.write_port(2, (self.port_out[1] & self.ddr[1]) | (!self.ddr[1]));
                }
            }
            0x02 => {
                self.port_out[0] = val;
                bus.write_port(1, (self.port_out[0] & self.ddr[0]) | (!self.ddr[0]));
            }
            0x03 => {
                self.port_out[1] = val;
                bus.write_port(2, (self.port_out[1] & self.ddr[1]) | (!self.ddr[1]));
            }
            0x04 => {
                if self.ddr[2] != val {
                    self.ddr[2] = val;
                    bus.write_port(3, (self.port_out[2] & self.ddr[2]) | (!self.ddr[2]));
                }
            }
            0x05 => {
                if self.ddr[3] != val {
                    self.ddr[3] = val;
                    bus.write_port(4, (self.port_out[3] & self.ddr[3]) | (!self.ddr[3]));
                }
            }
            0x06 => {
                self.port_out[2] = val;
                bus.write_port(3, (self.port_out[2] & self.ddr[2]) | (!self.ddr[2]));
            }
            0x07 => {
                self.port_out[3] = val;
                bus.write_port(4, (self.port_out[3] & self.ddr[3]) | (!self.ddr[3]));
            }
            0x08 => {
                // Bits 7..5 (ICF, OCF, TOF) are read-only status bits; bits 4..0 are writable.
                self.tcsr = (self.tcsr & 0xE0) | (val & 0x1F);
            }
            0x09 => {
                // MC6801 datasheet: writing FRCH presets the free-running counter to 0xFFF8.
                self.counter = 0xFFF8;
            }
            0x0A => {
                // Writing FRCL is ignored on MC6801/MC6803.
            }
            0x0B => {
                self.ocr = (self.ocr & 0x00FF) | (u16::from(val) << 8);
                self.ocr_inhibit = true;
                if (self.tcsr_read_flags & tcsr::OCF) != 0 {
                    self.tcsr &= !tcsr::OCF;
                    self.tcsr_read_flags &= !tcsr::OCF;
                }
            }
            0x0C => {
                self.ocr = (self.ocr & 0xFF00) | u16::from(val);
                self.ocr_inhibit = false;
                if (self.tcsr_read_flags & tcsr::OCF) != 0 {
                    self.tcsr &= !tcsr::OCF;
                    self.tcsr_read_flags &= !tcsr::OCF;
                }
            }
            0x0D | 0x0E => {
                // Input Capture Register is read-only.
            }
            0x0F => self.p3csr = (self.p3csr & 0x80) | (val & 0x7F),
            0x10 => self.rmcr = val & 0x0F,
            0x11 => self.trcsr = (self.trcsr & 0xE0) | (val & 0x1F),
            0x12 => {}
            0x13 => self.tdr = val,
            0x14 => self.ramcr = (self.ramcr & 0x80) | (val & 0x40),
            0x15..=0x1F => self.ext_io[usize::from(reg - 0x15)] = val,
            _ => {}
        }
    }

    /// Advances the 6801/6803/HD63701 16-bit free-running timer by `cycles` E-clock cycles.
    pub(crate) fn tick_timer(&mut self, cycles: u32) {
        if !self.variant.has_6801_io() || cycles == 0 {
            return;
        }
        let start = u32::from(self.counter);
        let end = start + cycles;
        let ocr = u32::from(self.ocr);

        // Check Output Compare match in (start, end] (modulo 65536).
        if !self.ocr_inhibit {
            let hit = if end <= 0xFFFF {
                ocr > start && ocr <= end
            } else {
                ocr > start || ocr <= (end & 0xFFFF)
            };
            if hit {
                self.tcsr |= tcsr::OCF;
            }
        }

        // Check 16-bit overflow wrap past 0xFFFF -> 0x0000.
        if end > 0xFFFF {
            self.tcsr |= tcsr::TOF;
        }

        self.counter = (end & 0xFFFF) as u16;
    }

    /// Executes a single instruction or pending interrupt and returns E-clock cycles elapsed.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let cli_delay = core::mem::take(&mut self.cli_delay);
        // 1. Check pending NMI (highest priority maskable/non-maskable runtime interrupt).
        if self.nmi_pending {
            self.nmi_pending = false;
            self.sleeping = false;
            if !self.wai {
                self.push_interrupt_frame(bus);
            }
            self.wai = false;
            self.cc |= cc::I;
            self.pc = self.mem_read16(bus, vector::NMI);
            let cyc = 12;
            self.cycles += u64::from(cyc);
            self.tick_timer(cyc);
            return cyc;
        }

        // 2. Check maskable interrupts (external IRQ, then 6801/6803/HD63701 timer ICF/OCF/TOF).
        let pending_maskable = self.highest_maskable_vector();
        if let Some(vec_addr) = pending_maskable {
            if !self.flag(cc::I) && !cli_delay {
                self.sleeping = false;
                if !self.wai {
                    self.push_interrupt_frame(bus);
                }
                self.wai = false;
                self.cc |= cc::I;
                self.pc = self.mem_read16(bus, vec_addr);
                let cyc = 12;
                self.cycles += u64::from(cyc);
                self.tick_timer(cyc);
                return cyc;
            } else if self.sleeping {
                // HD63701 datasheet: an enabled interrupt wakes SLP even if CC.I=1, continuing
                // at the instruction immediately following SLP without vectoring.
                self.sleeping = false;
            }
        }

        // 3. Idle while waiting in WAI or HD63701 SLP.
        if self.wai || self.sleeping {
            let cyc = 2;
            self.cycles += u64::from(cyc);
            self.tick_timer(cyc);
            return cyc;
        }

        // 4. Fetch and execute one instruction.
        let op = self.fetch8(bus);
        let cyc = self.execute_op(op, bus);
        self.cycles += u64::from(cyc);
        self.tick_timer(cyc);
        cyc
    }

    /// Runs whole instructions until `self.cycles >= until`, returning total cycles executed in
    /// this call.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) -> u64 {
        let start = self.cycles;
        while self.cycles < until {
            self.step(bus);
        }
        self.cycles - start
    }

    /// Returns the highest-priority pending maskable interrupt vector, ignoring `CC.I`.
    #[inline]
    fn highest_maskable_vector(&self) -> Option<u16> {
        if self.irq_line {
            return Some(vector::IRQ);
        }
        if self.variant.has_6801_io() {
            if (self.tcsr & tcsr::ICF) != 0 && (self.tcsr & tcsr::EICI) != 0 {
                return Some(vector::ICF);
            }
            if (self.tcsr & tcsr::OCF) != 0 && (self.tcsr & tcsr::EOCI) != 0 {
                return Some(vector::OCF);
            }
            if (self.tcsr & tcsr::TOF) != 0 && (self.tcsr & tcsr::ETOI) != 0 {
                return Some(vector::TOF);
            }
        }
        None
    }
}

impl Stateful for Cpu {
    /// Section `6800`, version 2 (version 1 has no `cli_delay`).
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6800", 2, |io, ver| {
            let mut variant_id = match self.variant {
                Variant::M6800 => 0u8,
                Variant::M6802 => 1,
                Variant::M6808 => 2,
                Variant::M6801 => 3,
                Variant::M6803 => 4,
                Variant::Hd63701 => 5,
            };
            variant_id.state(io);
            if io.loading() {
                match variant_id {
                    0 => self.variant = Variant::M6800,
                    1 => self.variant = Variant::M6802,
                    2 => self.variant = Variant::M6808,
                    3 => self.variant = Variant::M6801,
                    4 => self.variant = Variant::M6803,
                    5 => self.variant = Variant::Hd63701,
                    _ => io.fail("unknown M6800 variant id"),
                }
            }

            self.a.state(io);
            self.b.state(io);
            self.x.state(io);
            self.sp.state(io);
            self.pc.state(io);
            self.cc.state(io);
            self.wai.state(io);
            self.sleeping.state(io);
            self.irq_line.state(io);
            self.nmi_pending.state(io);
            self.nmi_prev.state(io);
            self.cycles.state(io);

            self.internal_peripherals.state(io);
            self.internal_ram.state(io);
            self.ramcr.state(io);
            self.ddr.state(io);
            self.port_out.state(io);
            self.p3csr.state(io);
            self.rmcr.state(io);
            self.trcsr.state(io);
            self.rdr.state(io);
            self.tdr.state(io);
            self.ext_io.state(io);

            self.tcsr.state(io);
            self.counter.state(io);
            self.counter_latch.state(io);
            self.ocr.state(io);
            self.icr.state(io);
            self.tcsr_read_flags.state(io);
            self.ocr_inhibit.state(io);
            self.tin_prev.state(io);
            if ver >= 2 {
                self.cli_delay.state(io);
            } else if io.loading() {
                self.cli_delay = false;
            }

            if io.loading() {
                self.cc |= cc::FIXED;
            }
        });
    }
}
