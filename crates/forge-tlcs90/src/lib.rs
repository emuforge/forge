//! Toshiba TLCS-90 (`TMP90840` / `TMP90841` / `TMP90844`) 8-bit CPU and integrated
//! microcontroller core, written clean-room from public Toshiba technical manuals under MPL-2.0.
//!
//! **What it rests on** is listed in the crate's `README.md`. Implementation rules follow the
//! *Toshiba TLCS-90 Family User's Manual* and *TMP90840 / TMP90841 / TMP90844 Data Sheet*.
//!
//! # Architecture & Timing
//!
//! - **Clock unit:** [`Cpu::step`] returns and [`Cpu::cycles`] counts TLCS-90 CPU **states**,
//!   where `1 state = 2 oscillator clocks` ([`CLOCKS_PER_STATE`]).
//! - **Registers:** Main bank (`AF`, `BC`, `DE`, `HL`), alternate bank (`AF'`, `BC'`, `DE'`,
//!   `HL'`), index registers (`IX`, `IY`), stack pointer (`SP`), and program counter (`PC`).
//! - **Flags (`F`):** `S Z I H X V N C`, where bit 5 (`I`) is the global interrupt enable
//!   flip-flop. Interrupt acceptance and `SWI` push `PC` then `AF` (recording the old `I` bit)
//!   and clear `I`; `RETI` pops `AF` (restoring `I`) and `PC`.
//! - **Memory map:**
//!   - `0xFFC0..=0xFFFF`: Internal Special Function Registers ([`sfr`]).
//!   - `0xFEC0..=0xFFBF`: 256-byte internal RAM (enabled by default; configurable via
//!     [`Cpu::set_internal_ram_enabled`]).
//!   - All other addresses delegate to [`Bus::read`] / [`Bus::fetch`] / [`Bus::write`].
//! - **Integrated peripherals:** 4x 8-bit timers (`T0..T3`, independent, cascaded, and 16-bit
//!   modes) with prescaler (`phiT1`/`phiT4`/`phiT16`), 16-bit timer `T4` with dual compare and
//!   capture, watchdog timer (`WDMOD`/`WDCR`), fixed-priority interrupt controller
//!   (`INTEH`/`INTEL`/`IRFH`/`IRFL`), I/O ports `P0..P8`, bank registers `BX`/`BY`, serial
//!   interface, and A/D converter hooks.
//! - Zero `unsafe`, no heap allocation, plain savestate serialization via
//!   [`forge_state::Stateful`].
//!
//! ```
//! use forge_tlcs90::{Bus, Cpu};
//!
//! struct Machine {
//!     mem: [u8; 0x10000],
//! }
//!
//! impl Bus for Machine {
//!     fn read(&mut self, addr: u16) -> u8 {
//!         self.mem[usize::from(addr)]
//!     }
//!     fn write(&mut self, addr: u16, val: u8) {
//!         self.mem[usize::from(addr)] = val;
//!     }
//! }
//!
//! let mut machine = Machine { mem: [0; 0x10000] };
//! // LD A, 0x20; ADD A, 0x22; HALT
//! machine.mem[..5].copy_from_slice(&[0x36, 0x20, 0x68, 0x22, 0x01]);
//!
//! let mut cpu = Cpu::new();
//! cpu.run(&mut machine, 12);
//! assert_eq!(cpu.a, 0x42);
//! assert!(cpu.halted());
//! ```
#![forbid(unsafe_code)]

mod alu;
mod execute;
mod io;
mod state;

/// Oscillator clock periods (`X1`) per TLCS-90 CPU state (`1 state = 2 / fc`).
pub const CLOCKS_PER_STATE: u32 = 2;

/// Flag register (`F`) bit masks (`S Z I H X V N C`).
pub mod flag {
    /// Sign flag (bit 7): copy of the result's most significant bit.
    pub const S: u8 = 0x80;
    /// Zero flag (bit 6): set when the result is zero.
    pub const Z: u8 = 0x40;
    /// Interrupt enable flag `I` / `IFF` (bit 5): `1` = enabled (`EI`), `0` = disabled (`DI`).
    pub const I: u8 = 0x20;
    /// Half-carry flag (bit 4): carry/borrow out of bit 3 (8-bit) or bit 11 (16-bit).
    pub const H: u8 = 0x10;
    /// Reserved / unused bit `X` (bit 3).
    pub const X: u8 = 0x08;
    /// Parity / signed overflow flag `V` (bit 2).
    pub const V: u8 = 0x04;
    /// Add/subtract flag `N` (bit 1): `0` after add, `1` after subtract (used by `DAA`).
    pub const N: u8 = 0x02;
    /// Carry / borrow flag `C` (bit 0).
    pub const C: u8 = 0x01;
}

/// Hardware and software interrupt vector addresses (`0x0000..=0x0080`).
pub mod vector {
    /// Hardware reset entry point (`0x0000`).
    pub const RESET: u16 = 0x0000;
    /// Software interrupt `SWI` (`0x0010`).
    pub const SWI: u16 = 0x0010;
    /// Non-maskable interrupt `NMI` (`0x0018`).
    pub const NMI: u16 = 0x0018;
    /// Watchdog timer interrupt `INTWD` (`0x0020`).
    pub const INTWD: u16 = 0x0020;
    /// External interrupt 0 `INT0` (`0x0028`).
    pub const INT0: u16 = 0x0028;
    /// 8-bit Timer 0 match interrupt `INTT0` (`0x0030`).
    pub const INTT0: u16 = 0x0030;
    /// 8-bit Timer 1 match interrupt `INTT1` (`0x0038`).
    pub const INTT1: u16 = 0x0038;
    /// A/D conversion end interrupt `INTAD` (`0x0040`, shared with `INTT2`; `INTEH` `ADIS` picks).
    pub const INTAD: u16 = 0x0040;
    /// 8-bit Timer 2 match interrupt `INTT2` (`0x0040`, shared with `INTAD`).
    pub const INTT2: u16 = 0x0040;
    /// 8-bit Timer 3 match interrupt `INTT3` (`0x0048`).
    pub const INTT3: u16 = 0x0048;
    /// 16-bit Timer 4 `TREG4` match interrupt `INTT4` (`0x0050`).
    pub const INTT4: u16 = 0x0050;
    /// External interrupt 1 `INT1` (`0x0058`).
    pub const INT1: u16 = 0x0058;
    /// 16-bit Timer 4 `TREG5` match interrupt `INTT5` (`0x0060`).
    pub const INTT5: u16 = 0x0060;
    /// External interrupt 2 `INT2` (`0x0068`).
    pub const INT2: u16 = 0x0068;
    /// Serial receive complete interrupt `INTRX` (`0x0070`).
    pub const INTRX: u16 = 0x0070;
    /// Serial transmit complete interrupt `INTTX` (`0x0078`).
    pub const INTTX: u16 = 0x0078;
}

/// Internal Special Function Register (SFR) addresses (`0xFFC0..=0xFFEF`) for
/// `TMP90840` / `TMP90841` / `TMP90844`.
pub mod sfr {
    /// Port 0 data register.
    pub const P0: u16 = 0xFFC0;
    /// Port 1 data register.
    pub const P1: u16 = 0xFFC1;
    /// Port 0/1 control register (write-only; shares address with [`IRFL`]).
    pub const P01CR: u16 = 0xFFC2;
    /// Interrupt request flag low register (read-only; shares address with [`P01CR`]).
    pub const IRFL: u16 = 0xFFC2;
    /// Interrupt request flag high register (read-only).
    pub const IRFH: u16 = 0xFFC3;
    /// Port 2 data register.
    pub const P2: u16 = 0xFFC4;
    /// Port 2 control register.
    pub const P2CR: u16 = 0xFFC5;
    /// Port 3 data register.
    pub const P3: u16 = 0xFFC6;
    /// Port 3 control register.
    pub const P3CR: u16 = 0xFFC7;
    /// Port 4 data register.
    pub const P4: u16 = 0xFFC8;
    /// Port 4 control register.
    pub const P4CR: u16 = 0xFFC9;
    /// Port 5 data register (analog/digital input port).
    pub const P5: u16 = 0xFFCA;
    /// Stepping motor mode register.
    pub const SMMOD: u16 = 0xFFCB;
    /// Port 6 data register.
    pub const P6: u16 = 0xFFCC;
    /// Port 7 data register.
    pub const P7: u16 = 0xFFCD;
    /// Port 6/7 control register.
    pub const P67CR: u16 = 0xFFCE;
    /// Stepping motor control register.
    pub const SMCR: u16 = 0xFFCF;
    /// Port 8 data register.
    pub const P8: u16 = 0xFFD0;
    /// Port 8 control register.
    pub const P8CR: u16 = 0xFFD1;
    /// Watchdog timer mode register.
    pub const WDMOD: u16 = 0xFFD2;
    /// Watchdog timer control register (`0x4E` = clear, `0xB1` = disable).
    pub const WDCR: u16 = 0xFFD3;
    /// 8-bit Timer 0 compare register.
    pub const TREG0: u16 = 0xFFD4;
    /// 8-bit Timer 1 compare register.
    pub const TREG1: u16 = 0xFFD5;
    /// 8-bit Timer 2 compare register.
    pub const TREG2: u16 = 0xFFD6;
    /// 8-bit Timer 3 compare register.
    pub const TREG3: u16 = 0xFFD7;
    /// 8-bit timer clock source register.
    pub const TCLK: u16 = 0xFFD8;
    /// 8-bit timer flip-flop control register.
    pub const TFFCR: u16 = 0xFFD9;
    /// 8-bit timer mode register.
    pub const TMOD: u16 = 0xFFDA;
    /// Timer run control register (`T0..T4` and prescaler).
    pub const TRUN: u16 = 0xFFDB;
    /// 16-bit Timer 4 capture register 1 low byte.
    pub const CAP1L: u16 = 0xFFDC;
    /// 16-bit Timer 4 capture register 1 high byte.
    pub const CAP1H: u16 = 0xFFDD;
    /// 16-bit Timer 4 capture register 2 low byte.
    pub const CAP2L: u16 = 0xFFDE;
    /// 16-bit Timer 4 capture register 2 high byte.
    pub const CAP2H: u16 = 0xFFDF;
    /// 16-bit Timer 4 compare register 4 low byte.
    pub const TREG4L: u16 = 0xFFE0;
    /// 16-bit Timer 4 compare register 4 high byte.
    pub const TREG4H: u16 = 0xFFE1;
    /// 16-bit Timer 4 compare register 5 low byte.
    pub const TREG5L: u16 = 0xFFE2;
    /// 16-bit Timer 4 compare register 5 high byte.
    pub const TREG5H: u16 = 0xFFE3;
    /// 16-bit Timer 4 mode register.
    pub const T4MOD: u16 = 0xFFE4;
    /// 16-bit Timer 4 flip-flop control register.
    pub const T4FFCR: u16 = 0xFFE5;
    /// Interrupt enable register low (`INTAD`, `INTT2`, `INTT3`, `INT1`, `INTT4`, `INTT5`, `INT2`, `INTRX`/`INTTX`).
    pub const INTEL: u16 = 0xFFE6;
    /// Interrupt enable register high (`INT0`, `INTT0`, `INTT1` in bits 2..=0).
    pub const INTEH: u16 = 0xFFE7;
    /// Micro-DMA enable register.
    pub const DMAEH: u16 = 0xFFE8;
    /// Serial channel mode register.
    pub const SCMOD: u16 = 0xFFE9;
    /// Serial channel control register.
    pub const SCCR: u16 = 0xFFEA;
    /// Serial channel transmit/receive buffer register.
    pub const SCBUF: u16 = 0xFFEB;
    /// Bank register X: `A19..A16` of `IX`-indexed operands.
    pub const BX: u16 = 0xFFEC;
    /// Bank register Y: `A19..A16` of `IY`-indexed operands.
    pub const BY: u16 = 0xFFED;
    /// A/D conversion result register.
    pub const ADREG: u16 = 0xFFEE;
    /// A/D converter mode register.
    pub const ADMOD: u16 = 0xFFEF;
}

/// Bit masks for [`sfr::TRUN`] (Timer Run Register).
pub mod trun {
    /// Timer 0 run (`1` = run, `0` = stop and clear).
    pub const T0RUN: u8 = 0x01;
    /// Timer 1 run (`1` = run, `0` = stop and clear).
    pub const T1RUN: u8 = 0x02;
    /// Timer 2 run (`1` = run, `0` = stop and clear).
    pub const T2RUN: u8 = 0x04;
    /// Timer 3 run (`1` = run, `0` = stop and clear).
    pub const T3RUN: u8 = 0x08;
    /// 16-bit Timer 4 run (`1` = run, `0` = stop and clear).
    pub const T4RUN: u8 = 0x10;
    /// Internal timer prescaler run (`1` = run, `0` = stop and clear).
    pub const PRRUN: u8 = 0x20;
}

/// Bit masks for [`sfr::TMOD`] (8-bit Timer Mode Register).
pub mod tmod {
    /// PWM0 cycle select mask (bits `1..=0`).
    pub const PWM0_MASK: u8 = 0x03;
    /// Timer 0/1 mode mask (bits `3..=2`: `00`=8-bit, `01`=16-bit, `10`=PPG, `11`=PWM).
    pub const T01M_MASK: u8 = 0x0C;
    /// Timer 0/1 16-bit cascaded mode (`T01M = 01` in bits `3..=2`).
    pub const T01_16BIT: u8 = 0x04;
    /// Timer 2/3 mode mask (bits `5..=4`: `00`=8-bit, `01`=16-bit, `10`=PPG, `11`=PWM).
    pub const T23M_MASK: u8 = 0x30;
    /// Timer 2/3 16-bit cascaded mode (`T23M = 01` in bits `5..=4`).
    pub const T23_16BIT: u8 = 0x10;
}

/// Bit masks for [`sfr::T4MOD`] (16-bit Timer 4 Mode Register).
pub mod t4mod {
    /// Timer 4 clock select mask (`00`=TI4, `01`=phiT1, `10`=phiT4, `11`=phiT16).
    pub const T4M_MASK: u8 = 0x03;
    /// Clear Timer 4 counter on `TREG5` match (`1` = enable clear).
    pub const CLE: u8 = 0x04;
    /// Software capture trigger (`0` = latch `T4` into `CAP1`).
    pub const CAP1IN: u8 = 0x20;
}

/// Bit masks for [`sfr::INTEH`] (`0xFFE7`) and [`sfr::IRFH`] (`0xFFC3`).
pub mod inteh {
    /// External interrupt 0 (`INT0`, vector `0x0028`, bit 2).
    pub const INT0: u8 = 0x04;
    /// Timer 0 interrupt (`INTT0`, vector `0x0030`, bit 1).
    pub const INTT0: u8 = 0x02;
    /// Timer 1 interrupt (`INTT1`, vector `0x0038`, bit 0).
    pub const INTT1: u8 = 0x01;
}

/// Bit masks for [`sfr::INTEL`] (`0xFFE6`) and [`sfr::IRFL`] (`0xFFC2`).
pub mod intel {
    /// A/D conversion interrupt (`INTAD`, vector `0x0040`, bit 7, when `INTEH` `ADIS` is 1).
    pub const INTAD: u8 = 0x80;
    /// Timer 2 interrupt (`INTT2`, vector `0x0040`, bit 7, when `INTEH` `ADIS` is 0).
    pub const INTT2: u8 = 0x80;
    /// Timer 3 interrupt (`INTT3`, vector `0x0048`, bit 6).
    pub const INTT3: u8 = 0x40;
    /// Timer 4 `TREG4` interrupt (`INTT4`, vector `0x0050`, bit 5).
    pub const INTT4: u8 = 0x20;
    /// External interrupt 1 (`INT1`, vector `0x0058`, bit 4).
    pub const INT1: u8 = 0x10;
    /// Timer 4 `TREG5` interrupt (`INTT5`, vector `0x0060`, bit 3).
    pub const INTT5: u8 = 0x08;
    /// External interrupt 2 (`INT2`, vector `0x0068`, bit 2).
    pub const INT2: u8 = 0x04;
    /// Serial receive interrupt (`INTRX`, vector `0x0070`, bit 1).
    pub const INTRX: u8 = 0x02;
    /// Serial transmit interrupt (`INTTX`, vector `0x0078`, bit 0).
    pub const INTTX: u8 = 0x01;
}

/// Which Toshiba TLCS-90 chip variant is emulated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Model {
    /// TMP90840 (8 KiB mask ROM, 256 B internal RAM at `0xFEC0..=0xFFBF`, internal I/O).
    Tmp90840 = 0,
    /// TMP90841 (ROM-less, 256 B internal RAM at `0xFEC0..=0xFFBF`, internal I/O).
    #[default]
    Tmp90841 = 1,
    /// TMP90844 (8 KiB EPROM/OTP, 256 B internal RAM at `0xFEC0..=0xFFBF`, internal I/O).
    Tmp90844 = 2,
}

impl Model {
    /// Converts a raw serialized discriminant back to a [`Model`].
    #[must_use]
    pub(crate) const fn from_u8(id: u8) -> Option<Self> {
        match id {
            0 => Some(Self::Tmp90840),
            1 => Some(Self::Tmp90841),
            2 => Some(Self::Tmp90844),
            _ => None,
        }
    }
}

/// Bank register selector passed to [`Bus::write_bank`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bank {
    /// Bank register `BX` (`0xFFEC`): `A19..A16` of `IX`-indexed operands.
    Bx,
    /// Bank register `BY` (`0xFFED`): `A19..A16` of `IY`-indexed operands.
    By,
}

/// Maskable interrupt sources managed by the TLCS-90 interrupt controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Irq {
    /// External `INT0` (vector `0x0028`, `INTEH` bit 2).
    Int0,
    /// 8-bit Timer 0 `INTT0` (vector `0x0030`, `INTEH` bit 1).
    IntT0,
    /// 8-bit Timer 1 `INTT1` (vector `0x0038`, `INTEH` bit 0).
    IntT1,
    /// A/D converter `INTAD` (vector `0x0040`, `INTEL` bit 7 with `INTEH` `ADIS` set).
    IntAd,
    /// 8-bit Timer 2 `INTT2` (vector `0x0040`, `INTEL` bit 7 with `INTEH` `ADIS` clear).
    IntT2,
    /// 8-bit Timer 3 `INTT3` (vector `0x0048`, `INTEL` bit 6).
    IntT3,
    /// External `INT1` (vector `0x0058`, `INTEL` bit 4).
    Int1,
    /// 16-bit Timer 4 `TREG4` match `INTT4` (vector `0x0050`, `INTEL` bit 5).
    IntT4,
    /// 16-bit Timer 4 `TREG5` match `INTT5` (vector `0x0060`, `INTEL` bit 3).
    IntT5,
    /// External `INT2` (vector `0x0068`, `INTEL` bit 2).
    Int2,
    /// Serial receive `INTRX` (vector `0x0070`, `INTEL` bit 1).
    IntRx,
    /// Serial transmit `INTTX` (vector `0x0078`, `INTEL` bit 0).
    IntTx,
}

/// Memory and I/O port interface between the TLCS-90 MCU and a host system bus.
pub trait Bus {
    /// Reads one byte from external memory at `addr`.
    fn read(&mut self, addr: u16) -> u8;

    /// Fetches one instruction or immediate byte from external memory at `addr`.
    ///
    /// Defaults to [`Bus::read`]; hosts distinguishing opcode fetches from data reads
    /// may override this method.
    #[inline]
    fn fetch(&mut self, addr: u16) -> u8 {
        self.read(addr)
    }

    /// Writes one byte `val` to external memory at `addr`.
    fn write(&mut self, addr: u16, val: u8);

    /// Reads one byte at a 20-bit address: an `IX`- or `IY`-indexed operand while its bank
    /// register (`BX` or `BY`) is not zero gives `A19..A16` from it. Defaults to [`Bus::read`] of
    /// the low 16 bits.
    #[inline]
    fn read_far(&mut self, addr: u32) -> u8 {
        self.read(addr as u16)
    }

    /// Writes one byte at a 20-bit address, as [`Bus::read_far`]. Defaults to [`Bus::write`] of
    /// the low 16 bits.
    #[inline]
    fn write_far(&mut self, addr: u32, val: u8) {
        self.write(addr as u16, val);
    }

    /// Reads the external pin levels of MCU I/O port `port` (`0..=8`). Defaults to `0xFF`.
    #[inline]
    fn read_port(&mut self, _port: u8) -> u8 {
        0xFF
    }

    /// Observes a write of `val` to MCU I/O port `port` (`0..=8`). Defaults to a no-op.
    #[inline]
    fn write_port(&mut self, _port: u8, _val: u8) {}

    /// Observes a write to bank register `BX` (`0xFFEC`) or `BY` (`0xFFED`) (low 4 bits).
    /// Defaults to a no-op.
    #[inline]
    fn write_bank(&mut self, _bank: Bank, _val: u8) {}

    /// Observes a byte transmitted via serial buffer [`sfr::SCBUF`]. Defaults to a no-op.
    #[inline]
    fn serial_tx(&mut self, _val: u8) {}

    /// Samples analog input channel `channel` (`0..=3`) when A/D conversion starts.
    /// Defaults to `0x00`.
    #[inline]
    fn read_adc(&mut self, _channel: u8) -> u8 {
        0x00
    }
}

/// Toshiba TLCS-90 (`TMP90840` / `TMP90841` / `TMP90844`) CPU and MCU state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    model: Model,

    /// 8-bit accumulator `A`.
    pub a: u8,
    /// 8-bit flag register `F` (`S Z I H X V N C`).
    pub f: u8,
    /// 8-bit register `B`.
    pub b: u8,
    /// 8-bit register `C`.
    pub c: u8,
    /// 8-bit register `D`.
    pub d: u8,
    /// 8-bit register `E`.
    pub e: u8,
    /// 8-bit register `H`.
    pub h: u8,
    /// 8-bit register `L`.
    pub l: u8,

    /// Alternate accumulator `A'`.
    pub a_alt: u8,
    /// Alternate flag register `F'`.
    pub f_alt: u8,
    /// Alternate register `B'`.
    pub b_alt: u8,
    /// Alternate register `C'`.
    pub c_alt: u8,
    /// Alternate register `D'`.
    pub d_alt: u8,
    /// Alternate register `E'`.
    pub e_alt: u8,
    /// Alternate register `H'`.
    pub h_alt: u8,
    /// Alternate register `L'`.
    pub l_alt: u8,

    /// 16-bit index register `IX`.
    pub ix: u16,
    /// 16-bit index register `IY`.
    pub iy: u16,
    /// 16-bit stack pointer `SP`.
    pub sp: u16,
    /// 16-bit program counter `PC`.
    pub pc: u16,

    /// CPU is halted waiting for an interrupt or reset.
    pub(crate) halted: bool,
    /// `EI` 1-instruction delay before maskable interrupts are sampled.
    pub(crate) ei_delay: bool,
    /// Current external NMI pin state (active-high logical representation).
    pub(crate) nmi_line: bool,
    /// Latched rising edge on NMI.
    pub(crate) nmi_pending: bool,
    /// Current external `INT0` pin state.
    pub(crate) int0_line: bool,
    /// When `true`, `INT0` is sampled as active-high level instead of rising edge.
    pub(crate) int0_level_triggered: bool,
    /// Current external `INT1` pin state.
    pub(crate) int1_line: bool,
    /// Current external `INT2` pin state.
    pub(crate) int2_line: bool,

    /// Whether `0xFEC0..=0xFFBF` is handled by `internal_ram` inside [`Cpu`].
    pub(crate) internal_ram_enabled: bool,
    /// 256-byte on-chip RAM mapped at `0xFEC0..=0xFFBF`.
    pub(crate) internal_ram: [u8; 256],

    /// Output latches for I/O ports `P0..P8`.
    pub(crate) port_latch: [u8; 9],
    /// Port 0/1 control register (`P01CR`).
    pub(crate) p01cr: u8,
    /// Port 2 control register (`P2CR`).
    pub(crate) p2cr: u8,
    /// Port 3 control register (`P3CR`).
    pub(crate) p3cr: u8,
    /// Port 4 control register (`P4CR`).
    pub(crate) p4cr: u8,
    /// Port 6/7 control register (`P67CR`).
    pub(crate) p67cr: u8,
    /// Port 8 control register (`P8CR`).
    pub(crate) p8cr: u8,
    /// Stepping motor mode register (`SMMOD`).
    pub(crate) smmod: u8,
    /// Stepping motor control register (`SMCR`).
    pub(crate) smcr: u8,

    /// Watchdog timer mode register (`WDMOD`).
    pub(crate) wdmod: u8,
    /// Whether the watchdog timer is currently enabled.
    pub(crate) wdt_enabled: bool,
    /// Watchdog state counter.
    pub(crate) wdt_cnt: u32,
    /// Latched watchdog timeout interrupt (`INTWD`).
    pub(crate) wdt_pending: bool,

    /// 8-bit timer compare registers `TREG0..TREG3`.
    pub(crate) treg: [u8; 4],
    /// 8-bit timer up-counters `T0..T3`.
    pub(crate) t_cnt: [u8; 4],
    /// 8-bit timer clock select register (`TCLK`).
    pub(crate) tclk: u8,
    /// 8-bit timer flip-flop control register (`TFFCR`).
    pub(crate) tffcr: u8,
    /// Timer flip-flop `TFF1` output state.
    pub(crate) tff1: bool,
    /// Timer flip-flop `TFF3` output state.
    pub(crate) tff3: bool,
    /// 8-bit timer mode register (`TMOD`).
    pub(crate) tmod: u8,
    /// Timer run register (`TRUN`).
    pub(crate) trun: u8,
    /// 11-bit prescaler state counter (`0..=2047`).
    pub(crate) prescaler: u16,

    /// 16-bit Timer 4 up-counter.
    pub(crate) t4_cnt: u16,
    /// 16-bit Timer 4 compare register `TREG4`.
    pub(crate) treg4: u16,
    /// 16-bit Timer 4 compare register `TREG5`.
    pub(crate) treg5: u16,
    /// 16-bit Timer 4 capture register `CAP1`.
    pub(crate) cap1: u16,
    /// 16-bit Timer 4 capture register `CAP2`.
    pub(crate) cap2: u16,
    /// 16-bit Timer 4 mode register (`T4MOD`).
    pub(crate) t4mod: u8,
    /// 16-bit Timer 4 flip-flop control register (`T4FFCR`).
    pub(crate) t4ffcr: u8,
    /// Timer flip-flop `TFF4` output state.
    pub(crate) tff4: bool,
    /// Timer flip-flop `TFF5` output state.
    pub(crate) tff5: bool,

    /// Interrupt enable low register (`INTEL`).
    pub(crate) intel: u8,
    /// Interrupt enable high register (`INTEH`).
    pub(crate) inteh: u8,
    /// Interrupt request flag low register (`IRFL`).
    pub(crate) irfl: u8,
    /// Interrupt request flag high register (`IRFH`).
    pub(crate) irfh: u8,
    /// Micro-DMA enable register (`DMAEH`).
    pub(crate) dmaeh: u8,

    /// Serial mode register (`SCMOD`).
    pub(crate) scmod: u8,
    /// Serial control register (`SCCR`).
    pub(crate) sccr: u8,
    /// Serial receive buffer (`SCBUF` read).
    pub(crate) scbuf_rx: u8,
    /// Serial transmit buffer (`SCBUF` write).
    pub(crate) scbuf_tx: u8,

    /// Bank register `BX` (bits 3..0).
    pub(crate) bx: u8,
    /// Bank register `BY` (bits 3..0).
    pub(crate) by: u8,
    /// `A19..A16` of the current instruction's memory operand: `BX` or `BY` for an `IX` or `IY`
    /// index, else 0.
    pub(crate) ea_bank: u8,

    /// A/D conversion result register (`ADREG`).
    pub(crate) adreg: u8,
    /// A/D mode register (`ADMOD`).
    pub(crate) admod: u8,

    /// Total elapsed TLCS-90 states since reset.
    pub(crate) cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// Creates a new `TMP90841` TLCS-90 CPU in its post-reset state (`PC = 0x0000`).
    #[must_use]
    pub fn new() -> Self {
        Self::with_model(Model::Tmp90841)
    }

    /// Creates a new TLCS-90 CPU for the requested chip [`Model`] in its post-reset state.
    #[must_use]
    pub fn with_model(model: Model) -> Self {
        Self {
            model,
            a: 0,
            f: 0,
            b: 0,
            c: 0,
            d: 0,
            e: 0,
            h: 0,
            l: 0,
            a_alt: 0,
            f_alt: 0,
            b_alt: 0,
            c_alt: 0,
            d_alt: 0,
            e_alt: 0,
            h_alt: 0,
            l_alt: 0,
            ix: 0,
            iy: 0,
            sp: 0,
            pc: vector::RESET,
            halted: false,
            ei_delay: false,
            nmi_line: false,
            nmi_pending: false,
            int0_line: false,
            int0_level_triggered: false,
            int1_line: false,
            int2_line: false,
            internal_ram_enabled: true,
            internal_ram: [0; 256],
            port_latch: [0; 9],
            p01cr: 0,
            p2cr: 0,
            p3cr: 0,
            p4cr: 0,
            p67cr: 0,
            p8cr: 0,
            smmod: 0,
            smcr: 0,
            wdmod: 0,
            wdt_enabled: false,
            wdt_cnt: 0,
            wdt_pending: false,
            treg: [0; 4],
            t_cnt: [0; 4],
            tclk: 0,
            tffcr: 0,
            tff1: false,
            tff3: false,
            tmod: 0,
            trun: 0,
            prescaler: 0,
            t4_cnt: 0,
            treg4: 0,
            treg5: 0,
            cap1: 0,
            cap2: 0,
            t4mod: 0,
            t4ffcr: 0,
            tff4: false,
            tff5: false,
            intel: 0,
            inteh: 0,
            irfl: 0,
            irfh: 0,
            dmaeh: 0,
            scmod: 0,
            sccr: 0,
            scbuf_rx: 0,
            scbuf_tx: 0,
            bx: 0,
            by: 0,
            ea_bank: 0,
            adreg: 0,
            admod: 0,
            cycles: 0,
        }
    }

    /// Resets the CPU and integrated peripherals, preserving [`Model`] and internal RAM enable
    /// configuration. Clears `PC` to `0x0000`, disables interrupts (`I = 0`), stops timers,
    /// and clears interrupt latches.
    pub fn reset(&mut self) {
        let model = self.model;
        let ram_enabled = self.internal_ram_enabled;
        let int0_level = self.int0_level_triggered;
        *self = Self::with_model(model);
        self.internal_ram_enabled = ram_enabled;
        self.int0_level_triggered = int0_level;
    }

    /// Returns the emulated chip [`Model`].
    #[inline]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Runs the CPU until at least `target_states` additional states have elapsed,
    /// returning the exact number of states executed.
    pub fn run(&mut self, bus: &mut impl Bus, target_states: u32) -> u32 {
        let mut elapsed = 0u32;
        while elapsed < target_states {
            elapsed += self.step(bus);
        }
        elapsed
    }

    /// Returns total elapsed TLCS-90 CPU states since reset.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Returns `true` if the CPU is currently halted.
    #[inline]
    #[must_use]
    pub const fn halted(&self) -> bool {
        self.halted
    }

    /// Returns `true` if maskable interrupts are globally enabled (`F` bit 5 `I` = 1).
    #[inline]
    #[must_use]
    pub const fn iff(&self) -> bool {
        (self.f & flag::I) != 0
    }

    /// Returns the 16-bit `AF` register pair (`(A << 8) | F`).
    #[inline]
    #[must_use]
    pub const fn af(&self) -> u16 {
        u16::from_be_bytes([self.a, self.f])
    }

    /// Sets the 16-bit `AF` register pair.
    #[inline]
    pub fn set_af(&mut self, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.a = hi;
        self.f = lo;
    }

    /// Returns the 16-bit `BC` register pair.
    #[inline]
    #[must_use]
    pub const fn bc(&self) -> u16 {
        u16::from_be_bytes([self.b, self.c])
    }

    /// Sets the 16-bit `BC` register pair.
    #[inline]
    pub fn set_bc(&mut self, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.b = hi;
        self.c = lo;
    }

    /// Returns the 16-bit `DE` register pair.
    #[inline]
    #[must_use]
    pub const fn de(&self) -> u16 {
        u16::from_be_bytes([self.d, self.e])
    }

    /// Sets the 16-bit `DE` register pair.
    #[inline]
    pub fn set_de(&mut self, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.d = hi;
        self.e = lo;
    }

    /// Returns the 16-bit `HL` register pair.
    #[inline]
    #[must_use]
    pub const fn hl(&self) -> u16 {
        u16::from_be_bytes([self.h, self.l])
    }

    /// Sets the 16-bit `HL` register pair.
    #[inline]
    pub fn set_hl(&mut self, val: u16) {
        let [hi, lo] = val.to_be_bytes();
        self.h = hi;
        self.l = lo;
    }

    /// Returns the current 4-bit `BX` bank register (`0xFFEC`).
    #[inline]
    #[must_use]
    pub const fn bx(&self) -> u8 {
        self.bx
    }

    /// Returns the current 4-bit `BY` bank register (`0xFFED`).
    #[inline]
    #[must_use]
    pub const fn by(&self) -> u8 {
        self.by
    }

    /// Enables or disables the 256-byte on-chip RAM mapped at `0xFEC0..=0xFFBF`.
    ///
    /// Enabled by default. Disabling it routes `0xFEC0..=0xFFBF` through [`Bus`].
    #[inline]
    pub fn set_internal_ram_enabled(&mut self, enabled: bool) {
        self.internal_ram_enabled = enabled;
    }

    /// Returns a shared slice of the 256-byte on-chip RAM (`0xFEC0..=0xFFBF`).
    #[inline]
    #[must_use]
    pub const fn internal_ram(&self) -> &[u8; 256] {
        &self.internal_ram
    }

    /// Returns a mutable slice of the 256-byte on-chip RAM (`0xFEC0..=0xFFBF`).
    #[inline]
    pub fn internal_ram_mut(&mut self) -> &mut [u8; 256] {
        &mut self.internal_ram
    }

    /// Reads one byte from internal RAM by full address (`0xFEC0..=0xFFBF`).
    #[inline]
    #[must_use]
    pub const fn read_ram(&self, addr: u16) -> u8 {
        self.internal_ram[(addr.wrapping_sub(0xFEC0) & 0xFF) as usize]
    }

    /// Writes one byte to internal RAM by full address (`0xFEC0..=0xFFBF`).
    #[inline]
    pub fn write_ram(&mut self, addr: u16, val: u8) {
        self.internal_ram[(addr.wrapping_sub(0xFEC0) & 0xFF) as usize] = val;
    }

    /// Returns the last latched output value written to port `port` (`0..=8`).
    #[inline]
    #[must_use]
    pub const fn port_latch(&self, port: u8) -> u8 {
        if port < 9 { self.port_latch[port as usize] } else { 0 }
    }

    /// Returns the current output state of Timer flip-flop `TFF1` (Timers 0/1).
    #[inline]
    #[must_use]
    pub const fn tff1(&self) -> bool {
        self.tff1
    }

    /// Returns the current output state of Timer flip-flop `TFF3` (Timers 2/3).
    #[inline]
    #[must_use]
    pub const fn tff3(&self) -> bool {
        self.tff3
    }

    /// Returns the current output state of Timer flip-flop `TFF4` (Timer 4).
    #[inline]
    #[must_use]
    pub const fn tff4(&self) -> bool {
        self.tff4
    }

    /// Returns the current output state of Timer flip-flop `TFF5` (Timer 4).
    #[inline]
    #[must_use]
    pub const fn tff5(&self) -> bool {
        self.tff5
    }

    /// Drives the logical NMI input line (`false -> true` latches a non-maskable interrupt).
    #[inline]
    pub fn set_nmi(&mut self, asserted: bool) {
        if asserted && !self.nmi_line {
            self.nmi_pending = true;
        }
        self.nmi_line = asserted;
    }

    /// Latches a single NMI edge immediately without changing the stored pin state.
    #[inline]
    pub fn pulse_nmi(&mut self) {
        self.nmi_pending = true;
    }

    /// Configures whether `INT0` is active-high level-triggered (`true`) or rising-edge-triggered
    /// (`false`, default).
    #[inline]
    pub fn set_int0_level_triggered(&mut self, level_triggered: bool) {
        self.int0_level_triggered = level_triggered;
    }

    /// Drives the external `INT0` pin (`false -> true` edge, or active level when configured).
    #[inline]
    pub fn set_int0(&mut self, asserted: bool) {
        if asserted && (!self.int0_line || self.int0_level_triggered) {
            self.raise_irq(Irq::Int0);
        }
        self.int0_line = asserted;
    }

    /// Drives the external `INT1` pin (`false -> true` latches `INT1` if enabled in `INTEL`).
    #[inline]
    pub fn set_int1(&mut self, asserted: bool) {
        if asserted && !self.int1_line {
            self.raise_irq(Irq::Int1);
        }
        self.int1_line = asserted;
    }

    /// Drives the external `INT2` pin (`false -> true` latches `INT2` if enabled in `INTEL`).
    #[inline]
    pub fn set_int2(&mut self, asserted: bool) {
        if asserted && !self.int2_line {
            self.raise_irq(Irq::Int2);
        }
        self.int2_line = asserted;
    }

    /// Directly raises a maskable interrupt request if enabled in `INTEH`/`INTEL`.
    #[inline]
    pub fn trigger_irq(&mut self, irq: Irq) {
        self.raise_irq(irq);
    }

    /// Returns `true` if any enabled maskable interrupt, `NMI`, or `INTWD` is pending.
    #[inline]
    #[must_use]
    pub fn has_pending_interrupt(&self) -> bool {
        self.nmi_pending || self.wdt_pending || self.has_pending_maskable_irq()
    }

    /// Delivers `count` external clock pulses on `TI0` (when `T0CLK == 00` and `T0RUN == 1`).
    pub fn pulse_ti0(&mut self, count: u32) {
        if (self.trun & trun::T0RUN) == 0 || (self.tclk & 0x03) != 0 {
            return;
        }
        if (self.tmod & tmod::T01M_MASK) == tmod::T01_16BIT {
            self.clock_timer01_16bit(count);
        } else {
            let matches = self.clock_timer0_8bit(count);
            if (self.trun & trun::T1RUN) != 0 && ((self.tclk >> 2) & 0x03) == 0 {
                self.clock_timer1_8bit(matches);
            }
        }
    }

    /// Delivers `count` external clock pulses on `TI4` (when `T4M == 00` and `T4RUN == 1`).
    pub fn pulse_ti4(&mut self, count: u32) {
        if (self.trun & trun::T4RUN) != 0 && (self.t4mod & t4mod::T4M_MASK) == 0 {
            self.clock_timer4(count);
        }
    }

    /// Captures the current 16-bit Timer 4 counter into `CAP1` (`0xFFDC..=0xFFDD`).
    #[inline]
    pub fn capture_t4_1(&mut self) {
        self.cap1 = self.t4_cnt;
    }

    /// Captures the current 16-bit Timer 4 counter into `CAP2` (`0xFFDE..=0xFFDF`).
    #[inline]
    pub fn capture_t4_2(&mut self) {
        self.cap2 = self.t4_cnt;
    }

    /// Delivers a received byte to the serial buffer (`SCBUF`) and raises `INTRX`.
    #[inline]
    pub fn receive_serial(&mut self, byte: u8) {
        self.scbuf_rx = byte;
        self.sccr |= 0x01;
        self.raise_irq(Irq::IntRx);
    }

    /// Returns the current 16-bit Timer 4 counter value (for inspection/testing).
    #[inline]
    #[must_use]
    pub const fn timer4_counter(&self) -> u16 {
        self.t4_cnt
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_state::{StateIo, Stateful};

    struct TestBus {
        mem: [u8; 0x10000],
        ports_in: [u8; 9],
        ports_out: [u8; 9],
        bx_writes: Vec<u8>,
        by_writes: Vec<u8>,
        tx_bytes: Vec<u8>,
        adc_val: u8,
        far_writes: Vec<(u32, u8)>,
    }

    impl TestBus {
        fn new() -> Self {
            Self {
                mem: [0; 0x10000],
                ports_in: [0xFF; 9],
                ports_out: [0; 9],
                bx_writes: Vec::new(),
                by_writes: Vec::new(),
                tx_bytes: Vec::new(),
                adc_val: 0,
                far_writes: Vec::new(),
            }
        }

        fn load(&mut self, addr: u16, code: &[u8]) {
            let start = usize::from(addr);
            self.mem[start..start + code.len()].copy_from_slice(code);
        }
    }

    impl Bus for TestBus {
        fn read(&mut self, addr: u16) -> u8 {
            self.mem[usize::from(addr)]
        }

        fn write(&mut self, addr: u16, val: u8) {
            self.mem[usize::from(addr)] = val;
        }

        fn write_far(&mut self, addr: u32, val: u8) {
            self.far_writes.push((addr, val));
        }

        fn read_port(&mut self, port: u8) -> u8 {
            self.ports_in[usize::from(port)]
        }

        fn write_port(&mut self, port: u8, val: u8) {
            self.ports_out[usize::from(port)] = val;
        }

        fn write_bank(&mut self, bank: Bank, val: u8) {
            match bank {
                Bank::Bx => self.bx_writes.push(val),
                Bank::By => self.by_writes.push(val),
            }
        }

        fn serial_tx(&mut self, val: u8) {
            self.tx_bytes.push(val);
        }

        fn read_adc(&mut self, _channel: u8) -> u8 {
            self.adc_val
        }
    }

    #[test]
    fn timer2_shares_vector_0x40_with_the_ad_converter() {
        let mut cpu = Cpu::new();
        cpu.intel = intel::INTT2 | intel::INTT3;
        cpu.raise_irq(Irq::IntT3);
        cpu.raise_irq(Irq::IntT2);
        assert_eq!(cpu.take_pending_maskable_irq(), Some(0x0040));
        assert_eq!(cpu.take_pending_maskable_irq(), Some(0x0048));
        // With ADIS set, the shared request is the A/D converter's.
        cpu.inteh = 0x08;
        cpu.raise_irq(Irq::IntT2);
        assert_eq!(cpu.take_pending_maskable_irq(), None);
        cpu.raise_irq(Irq::IntAd);
        assert_eq!(cpu.take_pending_maskable_irq(), Some(0x0040));
    }

    #[test]
    fn accumulator_shifts() {
        let mut bus = TestBus::new();
        // LD A, 0x81; SLAA; LD A, 0x81; SRAA; LD A, 0x81; SLLA; LD A, 0x81; SRLA
        bus.load(0x0000, &[0x36, 0x81, 0xA4, 0x36, 0x81, 0xA5, 0x36, 0x81, 0xA6, 0x36, 0x81, 0xA7]);
        let mut cpu = Cpu::new();
        let mut out = Vec::new();
        for _ in 0..4 {
            cpu.step(&mut bus);
            cpu.step(&mut bus);
            out.push((cpu.a, cpu.f & flag::C != 0));
        }
        assert_eq!(out, vec![(0x02, true), (0xC0, true), (0x02, true), (0x40, true)]);
    }

    #[test]
    fn index_registers_take_their_bank_register_as_a19_a16() {
        let mut bus = TestBus::new();
        bus.load(
            0x0000,
            &[
                0x36, 0x0F, // LD A, 0x0F
                0x2F, 0xEC, // LD (0xFFEC), A: BX = 0x0F
                0x3C, 0x00, 0xEF, // LD IX, 0xEF00
                0xEC, 0x37, 0x60, // LD (IX), 0x60
                0xF4, 0x01, 0x37, 0xFE, // LD (IX+1), 0xFE
                0xEA, 0x37, 0x55, // LD (HL), 0x55: not banked
            ],
        );
        let mut cpu = Cpu::new();
        for _ in 0..6 {
            cpu.step(&mut bus);
        }
        assert_eq!(bus.far_writes, vec![(0x0F_EF00, 0x60), (0x0F_EF01, 0xFE)]);
        assert_eq!(bus.mem[0x0000], 0x55);
    }

    #[test]
    fn loads_immediate_register_direct_and_extended() {
        let mut bus = TestBus::new();
        // LD B, 0x11; LD C, 0x22; LD A, B; LD D, A; LD (0xFF10), A; LD A, 0x00; LD A, (0xFF10)
        // LD HL, 0x1234; LD (0xFF20), HL; LD HL, 0x0000; LD HL, (0xFF20)
        // LDW (0xFF30), 0xBEEF; LD E, C (F9 33); LD IX, HL (FA 3C)
        bus.load(
            0x0000,
            &[
                0x30, 0x11, // LD B, 0x11
                0x31, 0x22, // LD C, 0x22
                0x20, // LD A, B
                0x2A, // LD D, A
                0x2F, 0x10, // LD (0xFF10), A
                0x36, 0x00, // LD A, 0x00
                0x27, 0x10, // LD A, (0xFF10)
                0x3A, 0x34, 0x12, // LD HL, 0x1234
                0x4F, 0x20, // LD (0xFF20), HL
                0x3A, 0x00, 0x00, // LD HL, 0x0000
                0x47, 0x20, // LD HL, (0xFF20)
                0x3F, 0x30, 0xEF, 0xBE, // LDW (0xFF30), 0xBEEF
                0xF9, 0x33, // LD E, C
                0xFA, 0x3C, // LD IX, HL
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..14 {
            cpu.step(&mut bus);
        }

        assert_eq!(cpu.b, 0x11);
        assert_eq!(cpu.c, 0x22);
        assert_eq!(cpu.d, 0x11);
        assert_eq!(cpu.e, 0x22);
        assert_eq!(cpu.a, 0x11);
        assert_eq!(cpu.hl(), 0x1234);
        assert_eq!(cpu.ix, 0x1234);
        assert_eq!(cpu.read_ram(0xFF10), 0x11);
        assert_eq!(cpu.read_ram(0xFF30), 0xEF);
        assert_eq!(cpu.read_ram(0xFF31), 0xBE);
    }

    #[test]
    fn addressing_modes_indexed_and_base_indexed_signed() {
        let mut bus = TestBus::new();
        bus.mem[0x2004] = 0x5A;
        bus.mem[0x1FFC] = 0xA5;
        bus.mem[0x3000] = 0x77;
        bus.mem[0x2FFE] = 0x88;

        // LD IX, 0x2000; LD A, (IX+4); LD B, (IX-4); LDA DE, IX+0x10
        // LD HL, 0x3000; LD A, -2 (0xFE); LD C, (HL+A) -> reads 0x2FFE (signed A!)
        // LD (0x4000), C; LD (0x4002), DE; LDW (0x4004), 0xCAFE; LD IY, (0x4004)
        bus.load(
            0x0000,
            &[
                0x3C, 0x00, 0x20, // LD IX, 0x2000
                0xF0, 0x04, 0x2E, // LD A, (IX+4)
                0xF0, 0xFC, 0x28, // LD B, (IX-4)
                0xF4, 0x10, 0x39, // LDA DE, IX+0x10
                0x3A, 0x00, 0x30, // LD HL, 0x3000
                0x36, 0xFE, // LD A, -2
                0xF3, 0x29, // LD C, (HL+A)
                0xEB, 0x00, 0x40, 0x21, // LD (0x4000), C
                0xEB, 0x02, 0x40, 0x41, // LD (0x4002), DE
                0xEB, 0x04, 0x40, 0x3F, 0xFE, 0xCA, // LDW (0x4004), 0xCAFE
                0xE3, 0x04, 0x40, 0x4D, // LD IY, (0x4004)
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..11 {
            cpu.step(&mut bus);
        }

        assert_eq!(cpu.b, 0xA5);
        assert_eq!(cpu.de(), 0x2010);
        assert_eq!(cpu.c, 0x88);
        assert_eq!(bus.mem[0x4000], 0x88);
        assert_eq!(bus.mem[0x4002], 0x10);
        assert_eq!(bus.mem[0x4003], 0x20);
        assert_eq!(cpu.iy, 0xCAFE);
    }

    #[test]
    fn stack_push_pop_and_exchanges() {
        let mut bus = TestBus::new();
        bus.load(
            0x0000,
            &[
                0x3E, 0xA0, 0xFF, // LD SP, 0xFFA0
                0x38, 0x34, 0x12, // LD BC, 0x1234
                0x39, 0x78, 0x56, // LD DE, 0x5678
                0x3A, 0xBC, 0x9A, // LD HL, 0x9ABC
                0x08, // EX DE, HL
                0x50, // PUSH BC
                0xE6, 0x52, // EX (SP), HL
                0x59, // POP DE
                0x03, // EI (sets I bit)
                0x36, 0x7F, // LD A, 0x7F
                0x86, // INC A -> 0x80 (S=1, H=1, V=1)
                0x56, // PUSH AF
                0x02, // DI (clears I bit)
                0x5E, // POP AF (must preserve I=0!)
                0x09, // EX AF, AF'
                0x0A, // EXX
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..16 {
            cpu.step(&mut bus);
        }

        assert_eq!(cpu.sp, 0xFFA0);
        assert_eq!(cpu.hl_alt(), 0x1234);
        assert_eq!(cpu.de_alt(), 0x5678);
        assert_eq!(cpu.bc_alt(), 0x1234);
        assert_eq!(cpu.a_alt, 0x80);
        assert!(!cpu.iff(), "POP AF must not overwrite I flag");
        assert_eq!(cpu.f_alt & (flag::S | flag::H | flag::V), flag::S | flag::H | flag::V);
    }

    #[test]
    fn all_addressing_modes_src_and_dst() {
        let mut bus = TestBus::new();
        bus.mem[0x1000] = 0x11;
        bus.mem[0x1100] = 0x22;
        bus.mem[0x1200] = 0x33;
        bus.mem[0x1300] = 0x44;
        bus.mem[0x1400] = 0x55;
        bus.mem[0x1500] = 0x66;
        bus.mem[0x1405] = 0x77;
        bus.mem[0x13FB] = 0x88;

        let mut cpu = Cpu::new();
        cpu.set_bc(0x1000);
        cpu.set_de(0x1100);
        cpu.set_hl(0x1200);
        cpu.ix = 0x1300;
        cpu.iy = 0x1400;
        cpu.sp = 0x1500;
        cpu.write_ram(0xFF42, 0x99);

        // Test (BC), (DE), (HL), (IX), (IY), (SP), (FF00+n) src prefix, (IY+5), (IY-5), (SP+0)
        bus.load(
            0x0000,
            &[
                0xE0, 0x2E, // LD A, (BC) -> 0x11
                0xE8, 0x26, // LD (BC), A -> writes 0x11
                0xE1, 0x28, // LD B, (DE) -> 0x22
                0xE2, 0x29, // LD C, (HL) -> 0x33
                0xE4, 0x2A, // LD D, (IX) -> 0x44
                0xE5, 0x2B, // LD E, (IY) -> 0x55
                0xE6, 0x2C, // LD H, (SP) -> 0x66
                0xE7, 0x42, 0x2D, // LD L, (0xFF42) -> 0x99
                0xF1, 0x05, 0x2E, // LD A, (IY+5) -> 0x77
                0xF5, 0x06, 0x26, // LD (IY+6), A -> writes 0x77 to 0x1406
                0xF1, 0xFB, 0x2E, // LD A, (IY-5) -> 0x88
                0xF6, 0x01, 0x37, 0xCC, // LD (SP+1), 0xCC -> writes 0xCC to 0x1501
                0xEF, 0x43, 0x26, // LD (0xFF43), A -> writes 0x88 to internal RAM 0xFF43
                0xF2, 0x01, 0x2E, // LD A, (SP+1) -> reads 0xCC
            ],
        );

        for _ in 0..14 {
            cpu.step(&mut bus);
        }

        assert_eq!(cpu.b, 0x22);
        assert_eq!(cpu.c, 0x33);
        assert_eq!(cpu.d, 0x44);
        assert_eq!(cpu.e, 0x55);
        assert_eq!(cpu.h, 0x66);
        assert_eq!(cpu.l, 0x99);
        assert_eq!(bus.mem[0x1406], 0x77);
        assert_eq!(bus.mem[0x1501], 0xCC);
        assert_eq!(cpu.read_ram(0xFF43), 0x88);
        assert_eq!(cpu.a, 0xCC);
    }

    #[test]
    fn daa_subtraction_and_alu_mem_immediate() {
        let mut bus = TestBus::new();
        bus.mem[0x2000] = 0x10;
        // BCD subtraction: 0x52 - 0x28 = 0x2A (H=1, N=1) -> DAA -> 0x24
        // Also test ALU (HL), n: ADD (HL), 0x05 -> 0x15; CP (HL), 0x15 -> Z=1, mem stays 0x15
        bus.load(
            0x0000,
            &[
                0x36, 0x52, // LD A, 0x52
                0x6A, 0x28, // SUB A, 0x28
                0x0B, // DAA A -> 0x24
                0x3A, 0x00, 0x20, // LD HL, 0x2000
                0xE2, 0x68, 0x05, // ADD (HL), 0x05 -> 0x15
                0xE2, 0x6F, 0x15, // CP (HL), 0x15 -> Z=1
                0xE2, 0x6C, 0x0F, // AND (HL), 0x0F -> 0x05
                0xE2, 0x6E, 0xA0, // OR (HL), 0xA0 -> 0xA5
                0xE2, 0x6D, 0xFF, // XOR (HL), 0xFF -> 0x5A
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..6 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.a, 0x24);
        assert_eq!(bus.mem[0x2000], 0x15);
        assert_ne!(cpu.f & flag::Z, 0);

        for _ in 0..3 {
            cpu.step(&mut bus);
        }
        assert_eq!(bus.mem[0x2000], 0x5A);
    }

    #[test]
    fn add_ix_iy_sp_preserves_szv_flags() {
        let mut bus = TestBus::new();
        bus.mem[0x3000] = 0x00;
        bus.mem[0x3001] = 0x80;
        bus.load(
            0x0000,
            &[
                0x3C, 0x00, 0x90, // LD IX, 0x9000
                0x3D, 0x01, 0x00, // LD IY, 0x0001
                0x3E, 0x10, 0x00, // LD SP, 0x0010
                0x14, 0x00, 0x80, // ADD IX, 0x8000 -> 0x1000, C=1, S/Z/V preserved!
                0xFC, 0x15, // ADD IY, IX -> 0x1001, C=0
                0xE3, 0x00, 0x30, 0x16, // ADD SP, (0x3000) -> 0x8010
            ],
        );

        let mut cpu = Cpu::new();
        cpu.f = flag::S | flag::Z | flag::V | flag::N;
        for _ in 0..4 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.ix, 0x1000);
        assert_eq!(
            cpu.f & (flag::S | flag::Z | flag::V | flag::N | flag::C),
            flag::S | flag::Z | flag::V | flag::C
        );

        cpu.step(&mut bus); // ADD IY, IX
        assert_eq!(cpu.iy, 0x1001);
        assert_eq!(cpu.f & flag::C, 0);

        cpu.step(&mut bus); // ADD SP, (0x3000)
        assert_eq!(cpu.sp, 0x8010);
    }

    #[test]
    fn accumulator_rotates_and_mem_shifts_bits() {
        let mut bus = TestBus::new();
        bus.mem[0x2000] = 0x85;
        bus.load(
            0x0000,
            &[
                0x36, 0x81, // LD A, 0x81
                0xA0, // RLCA -> 0x03, C=1
                0xA1, // RRCA -> 0x81, C=1
                0x0C, // RCF -> C=0
                0xA2, // RLA -> 0x02, C=1
                0xA3, // RRA -> 0x81, C=0
                0x3A, 0x00, 0x20, // LD HL, 0x2000
                0xE2, 0xA0, // RLC (HL): 0x85 -> 0x0B, C=1
                0xE2, 0xA1, // RRC (HL): 0x0B -> 0x85, C=1
                0xE2, 0xA2, // RL (HL):  0x85 with C=1 -> 0x0B, C=1
                0xE2, 0xA3, // RR (HL):  0x0B with C=1 -> 0x85, C=1
                0xE2, 0x18, // TSET 0, (HL): bit 0 was 1 -> Z=0
                0xE2, 0xB0, // RES 0, (HL) -> 0x84
                0xE2, 0xA8, // BIT 0, (HL) -> Z=1
                0xE2, 0xB9, // SET 1, (HL) -> 0x86
            ],
        );

        let mut cpu = Cpu::new();
        cpu.step(&mut bus); // LD A
        cpu.step(&mut bus); // RLCA
        assert_eq!(cpu.a, 0x03);
        assert_ne!(cpu.f & flag::C, 0);
        cpu.step(&mut bus); // RRCA
        assert_eq!(cpu.a, 0x81);
        assert_ne!(cpu.f & flag::C, 0);
        cpu.step(&mut bus); // RCF
        cpu.step(&mut bus); // RLA
        assert_eq!(cpu.a, 0x02);
        assert_ne!(cpu.f & flag::C, 0);
        cpu.step(&mut bus); // RRA
        assert_eq!(cpu.a, 0x81);
        assert_eq!(cpu.f & flag::C, 0);

        for _ in 0..5 {
            cpu.step(&mut bus);
        }
        assert_eq!(bus.mem[0x2000], 0x85);
        cpu.step(&mut bus); // TSET 0
        assert_eq!(cpu.f & flag::Z, 0);
        cpu.step(&mut bus); // RES 0
        assert_eq!(bus.mem[0x2000], 0x84);
        cpu.step(&mut bus); // BIT 0
        assert_ne!(cpu.f & flag::Z, 0);
        cpu.step(&mut bus); // SET 1
        assert_eq!(bus.mem[0x2000], 0x86);
    }

    #[test]
    fn block_lddr_cpdr_and_djnz_bc() {
        let mut bus = TestBus::new();
        bus.mem[0x1000..0x1004].copy_from_slice(&[0xAA, 0xBB, 0xCC, 0xDD]);
        bus.load(
            0x0000,
            &[
                0x3A, 0x03, 0x10, // LD HL, 0x1003
                0x39, 0x03, 0x20, // LD DE, 0x2003
                0x38, 0x04, 0x00, // LD BC, 4
                0xFE, 0x5B, // LDDR
                0x3A, 0x03, 0x20, // LD HL, 0x2003
                0x38, 0x04, 0x00, // LD BC, 4
                0x36, 0xBB, // LD A, 0xBB
                0xFE, 0x5F, // CPDR (finds 0xBB at 0x2001 on 3rd step)
                0x38, 0x02, 0x01, // LD BC, 0x0102 (258 iterations)
                0x86, // INC A
                0x19, 0xFD, // DJNZ BC, -3
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..7 {
            cpu.step(&mut bus);
        }
        assert_eq!(&bus.mem[0x2000..0x2004], &[0xAA, 0xBB, 0xCC, 0xDD]);

        for _ in 0..6 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.hl(), 0x2000);
        assert_eq!(cpu.bc(), 1);
        assert_ne!(cpu.f & flag::Z, 0);

        cpu.a = 0;
        cpu.step(&mut bus); // LD BC, 258
        for _ in 0..(258 * 2) {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.bc(), 0);
        assert_eq!(cpu.a, 2); // 258 mod 256 == 2
    }

    #[test]
    fn all_sixteen_condition_codes() {
        // Verify every 4-bit condition code against alu::eval_cc symmetry and semantics.
        for f in 0u8..=255 {
            for cc in 0u8..8 {
                assert_eq!(
                    alu::eval_cc(f, cc),
                    !alu::eval_cc(f, cc | 8),
                    "cc {cc} and {} must be exact complements for F={f:#04X}",
                    cc | 8
                );
            }
            assert!(!alu::eval_cc(f, 0x0)); // F
            assert!(alu::eval_cc(f, 0x8)); // T
            assert_eq!(alu::eval_cc(f, 0x3), ((f & (flag::C | flag::Z)) != 0)); // ULE
            assert_eq!(alu::eval_cc(f, 0xB), ((f & (flag::C | flag::Z)) == 0)); // UGT
        }
    }

    #[test]
    fn halt_wakeup_nmi_and_maskable_irq() {
        let mut bus = TestBus::new();
        bus.load(0x0100, &[0x01, 0x36, 0x77]); // HALT; LD A, 0x77
        bus.load(0x0018, &[0x30, 0x55, 0x1F]); // NMI: LD B, 0x55; RETI

        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.sp = 0xFFA0;
        cpu.step(&mut bus); // HALT
        assert!(cpu.halted());

        // Maskable IRQ while DI must not wake HALT.
        cpu.write_sfr(sfr::INTEH, inteh::INT0, &mut bus);
        cpu.set_int0(true);
        assert_eq!(cpu.step(&mut bus), 2);
        assert!(cpu.halted());

        // NMI wakes HALT even while DI.
        cpu.pulse_nmi();
        cpu.step(&mut bus); // vectors to NMI
        assert!(!cpu.halted());
        assert_eq!(cpu.pc, vector::NMI);
        cpu.step(&mut bus); // LD B, 0x55
        cpu.step(&mut bus); // RETI -> resumes at 0x0101
        assert_eq!(cpu.b, 0x55);
        cpu.step(&mut bus); // LD A, 0x77
        assert_eq!(cpu.a, 0x77);
    }

    #[test]
    fn timers_16bit_t01_t23_treg_zero_and_external_pulses() {
        let mut bus = TestBus::new();
        bus.load(0x0000, &[0xC8, 0xFE]); // JR -2

        let mut cpu = Cpu::new();
        // 16-bit T0+T1 mode with target = 0x0102 (258 ticks) via external TI0 pulses.
        cpu.write_sfr(sfr::TREG0, 0x02, &mut bus);
        cpu.write_sfr(sfr::TREG1, 0x01, &mut bus);
        cpu.write_sfr(sfr::TCLK, 0x00, &mut bus); // T0CLK = TI0
        cpu.write_sfr(sfr::TMOD, tmod::T01_16BIT, &mut bus);
        cpu.write_sfr(sfr::TFFCR, 0xC9, &mut bus); // TFF1C = 10 (clear), TFF1IE = 1, TFF3C = 11 (don't care)
        cpu.write_sfr(sfr::INTEH, inteh::INTT1, &mut bus);
        cpu.write_sfr(sfr::TRUN, trun::T0RUN | trun::T1RUN, &mut bus);

        cpu.pulse_ti0(257);
        assert_eq!(cpu.read_sfr(sfr::IRFH, &mut bus) & inteh::INTT1, 0);
        assert!(!cpu.tff1());

        cpu.pulse_ti0(1);
        assert_ne!(cpu.read_sfr(sfr::IRFH, &mut bus) & inteh::INTT1, 0);
        assert!(cpu.tff1());

        // T2 with TREG2 = 0 -> period of 256 ticks on phiT4 (32 states/tick -> 8192 states).
        cpu.reset();
        cpu.write_sfr(sfr::TREG2, 0x00, &mut bus);
        cpu.write_sfr(sfr::TCLK, 0x20, &mut bus); // T2CLK = phiT4 (10 << 4)
        cpu.write_sfr(sfr::INTEL, intel::INTT2, &mut bus);
        cpu.write_sfr(sfr::TRUN, trun::PRRUN | trun::T2RUN, &mut bus);

        cpu.run(&mut bus, 255 * 32);
        assert_eq!(cpu.read_sfr(sfr::IRFL, &mut bus) & intel::INTT2, 0);
        cpu.run(&mut bus, 32);
        assert_ne!(cpu.read_sfr(sfr::IRFL, &mut bus) & intel::INTT2, 0);
    }

    #[test]
    fn internal_ram_disable_and_savestate_validation() {
        let mut bus = TestBus::new();
        bus.mem[0xFF10] = 0xAA;
        bus.load(0x0000, &[0x27, 0x10]); // LD A, (0xFF10)

        let mut cpu = Cpu::new();
        cpu.write_ram(0xFF10, 0x55);
        cpu.set_internal_ram_enabled(false);
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0xAA, "disabled internal RAM must delegate 0xFEC0..=0xFFBF to Bus");

        // Savestate rejects invalid model discriminant.
        let mut save = StateIo::save();
        cpu.state(&mut save);
        let mut bytes = save.into_bytes();
        // Section header is 4-byte tag + 2-byte version + 4-byte length = 10 bytes; next byte is model_id.
        bytes[10] = 99;
        let mut restored = Cpu::new();
        let mut load = StateIo::load(bytes);
        restored.state(&mut load);
        assert!(load.failed().is_some());
    }

    #[test]
    fn alu_8bit_and_daa_cpl_neg_carry() {
        let mut bus = TestBus::new();
        // BCD addition: 0x29 + 0x38 = 0x61 -> DAA -> 0x67
        // Then CPL, NEG, SCF, CCF, RCF
        bus.load(
            0x0000,
            &[
                0x36, 0x29, // LD A, 0x29
                0x68, 0x38, // ADD A, 0x38 -> 0x61, H=1
                0x0B, // DAA A -> 0x67
                0x28, // LD B, A (0x67)
                0x10, // CPL A -> 0x98
                0x29, // LD C, A (0x98)
                0x36, 0x80, // LD A, 0x80
                0x11, // NEG A -> 0x80, V=1, C=1, N=1
                0x2A, // LD D, A
                0x0D, // SCF -> C=1, H=0, N=0
                0x0E, // CCF -> C=0, H=1, N=0
                0x0C, // RCF -> C=0, H=0, N=0
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..8 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.b, 0x67);
        assert_eq!(cpu.c, 0x98);
        assert_eq!(cpu.a, 0x80);
        assert_eq!(
            cpu.f & (flag::S | flag::V | flag::N | flag::C),
            flag::S | flag::V | flag::N | flag::C
        );

        cpu.step(&mut bus); // LD D, A
        cpu.step(&mut bus); // SCF
        assert_eq!(cpu.f & (flag::C | flag::H | flag::N), flag::C);
        cpu.step(&mut bus); // CCF
        assert_eq!(cpu.f & (flag::C | flag::H | flag::N), flag::H);
        cpu.step(&mut bus); // RCF
        assert_eq!(cpu.f & (flag::C | flag::H | flag::N), 0);
    }

    #[test]
    fn alu_16bit_and_incx_decx() {
        let mut bus = TestBus::new();
        bus.load(
            0x0000,
            &[
                0x3A, 0x00, 0x10, // LD HL, 0x1000
                0x78, 0x34, 0x02, // ADD HL, 0x0234 -> 0x1234
                0x7A, 0x34, 0x02, // SUB HL, 0x0234 -> 0x1000
                0x7C, 0xFF, 0x0F, // AND HL, 0x0FFF -> 0x0000, Z=1
                0x7E, 0x55, 0xAA, // OR HL, 0xAA55 -> 0xAA55
                0x7D, 0xFF, 0xFF, // XOR HL, 0xFFFF -> 0x55AA
                0x7F, 0x55, 0x55, // CP HL, 0x5555 (HL stays 0x55AA)
                // INCW / DECW on direct memory
                0x3F, 0x10, 0xFF, 0x7F, // LDW (0xFF10), 0x7FFF
                0x97, 0x10, // INCW (0xFF10) -> 0x8000, V=1, S=1
                0x9F, 0x10, // DECW (0xFF10) -> 0x7FFF, V=1, N=1
                // INCX / DECX controlled by H flag
                0x37, 0x12, 0x40, // LD (0xFF12), 0x40
                0x0C, // RCF -> H=0
                0x07, 0x12, // INCX (0xFF12) -> skipped since H=0
                0x10, // CPL A -> sets H=1
                0x07, 0x12, // INCX (0xFF12) -> 0x41 since H=1
                0x10, // CPL A -> sets H=1
                0x0F, 0x12, // DECX (0xFF12) -> 0x40 since H=1
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..7 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.hl(), 0x55AA);
        assert_eq!(cpu.f & flag::Z, 0);

        cpu.step(&mut bus); // LDW
        cpu.step(&mut bus); // INCW
        assert_eq!(u16::from_le_bytes([cpu.read_ram(0xFF10), cpu.read_ram(0xFF11)]), 0x8000);
        assert_eq!(cpu.f & (flag::S | flag::V | flag::N), flag::S | flag::V);

        cpu.step(&mut bus); // DECW
        assert_eq!(u16::from_le_bytes([cpu.read_ram(0xFF10), cpu.read_ram(0xFF11)]), 0x7FFF);
        assert_eq!(cpu.f & (flag::S | flag::V | flag::N), flag::V | flag::N);

        for _ in 0..3 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.read_ram(0xFF12), 0x40); // INCX skipped
        cpu.step(&mut bus); // CPL
        cpu.step(&mut bus); // INCX taken
        assert_eq!(cpu.read_ram(0xFF12), 0x41);
        cpu.step(&mut bus); // CPL
        cpu.step(&mut bus); // DECX taken
        assert_eq!(cpu.read_ram(0xFF12), 0x40);
    }

    #[test]
    fn mul_and_div_normal_and_overflow() {
        let mut bus = TestBus::new();
        bus.load(
            0x0000,
            &[
                0x3A, 0x19, 0x00, // LD HL, 25 (L = 25)
                0x12, 0x0A, // MUL HL, 10 -> HL = 250 (0x00FA)
                0x30, 0x07, // LD B, 7
                0xF8, 0x13, // DIV HL, B -> 250 / 7 = 35 rem 5 -> L=35, H=5, V=0
                0x30, 0x00, // LD B, 0
                0xF8, 0x13, // DIV HL, B -> div by zero -> V=1
                0x3A, 0x00, 0x05, // LD HL, 0x0500 (H = 5)
                0x13, 0x05, // DIV HL, 5 -> quotient 256 overflows 8 bits -> V=1
            ],
        );

        let mut cpu = Cpu::new();
        cpu.step(&mut bus); // LD HL
        cpu.step(&mut bus); // MUL
        assert_eq!(cpu.hl(), 250);

        cpu.step(&mut bus); // LD B, 7
        cpu.step(&mut bus); // DIV HL, B
        assert_eq!(cpu.l, 35);
        assert_eq!(cpu.h, 5);
        assert_eq!(cpu.f & flag::V, 0);

        cpu.step(&mut bus); // LD B, 0
        cpu.step(&mut bus); // DIV HL, 0
        assert_ne!(cpu.f & flag::V, 0);

        cpu.f &= !flag::V;
        cpu.step(&mut bus); // LD HL, 0x0500
        cpu.step(&mut bus); // DIV HL, 5 -> overflow
        assert_ne!(cpu.f & flag::V, 0);
    }

    #[test]
    fn shifts_rotates_rld_rrd_and_bits() {
        let mut bus = TestBus::new();
        bus.mem[0x1000] = 0x34;
        bus.load(
            0x0000,
            &[
                0x36, 0x12, // LD A, 0x12
                0x3A, 0x00, 0x10, // LD HL, 0x1000
                0xE2, 0x10, // RLD (HL): A=0x13, (HL)=0x42
                0xE2, 0x11, // RRD (HL): A=0x12, (HL)=0x34
                0x30, 0x81, // LD B, 0x81
                0xF8, 0xA4, // SLA B -> 0x02, C=1
                0xF8, 0xA6, // SLL B -> 0x04, C=0 (TLCS-90 SLL shifts 0 into bit 0)
                0xF8, 0xA5, // SRA B -> 0x02
                0xF8, 0xA7, // SRL B -> 0x01
                0xF8, 0x19, // TSET 1, B -> bit 1 was 0 (Z=1), now B = 0x03
                0xF8, 0xA9, // BIT 1, B -> bit 1 is 1 (Z=0)
                0xF8, 0xB0, // RES 0, B -> B = 0x02
                0xF8, 0xBF, // SET 7, B -> B = 0x82
            ],
        );

        let mut cpu = Cpu::new();
        cpu.step(&mut bus); // LD A
        cpu.step(&mut bus); // LD HL
        cpu.step(&mut bus); // RLD
        assert_eq!(cpu.a, 0x13);
        assert_eq!(bus.mem[0x1000], 0x42);

        cpu.step(&mut bus); // RRD
        assert_eq!(cpu.a, 0x12);
        assert_eq!(bus.mem[0x1000], 0x34);

        cpu.step(&mut bus); // LD B, 0x81
        cpu.step(&mut bus); // SLA B
        assert_eq!(cpu.b, 0x02);
        assert_ne!(cpu.f & flag::C, 0);

        cpu.step(&mut bus); // SLL B
        assert_eq!(cpu.b, 0x04);
        assert_eq!(cpu.f & flag::C, 0);

        cpu.step(&mut bus); // SRA B
        assert_eq!(cpu.b, 0x02);

        cpu.step(&mut bus); // SRL B
        assert_eq!(cpu.b, 0x01);

        cpu.step(&mut bus); // TSET 1, B
        assert_ne!(cpu.f & flag::Z, 0);
        assert_eq!(cpu.b, 0x03);

        cpu.step(&mut bus); // BIT 1, B
        assert_eq!(cpu.f & flag::Z, 0);

        cpu.step(&mut bus); // RES 0, B
        assert_eq!(cpu.b, 0x02);

        cpu.step(&mut bus); // SET 7, B
        assert_eq!(cpu.b, 0x82);
    }

    #[test]
    fn block_transfer_ldir_and_search_cpir() {
        let mut bus = TestBus::new();
        bus.mem[0x1000..0x1004].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);
        bus.load(
            0x0000,
            &[
                0x3A, 0x00, 0x10, // LD HL, 0x1000
                0x39, 0x00, 0x20, // LD DE, 0x2000
                0x38, 0x04, 0x00, // LD BC, 4
                0xFE, 0x59, // LDIR
                0x3A, 0x00, 0x20, // LD HL, 0x2000
                0x38, 0x04, 0x00, // LD BC, 4
                0x36, 0x33, // LD A, 0x33
                0xFE, 0x5D, // CPIR
            ],
        );

        let mut cpu = Cpu::new();
        // 3 setup + 4 LDIR iterations = 7 steps
        for _ in 0..7 {
            cpu.step(&mut bus);
        }
        assert_eq!(&bus.mem[0x2000..0x2004], &[0x11, 0x22, 0x33, 0x44]);
        assert_eq!(cpu.bc(), 0);
        assert_eq!(cpu.f & flag::V, 0);

        // 3 setup + 3 CPIR iterations (finds 0x33 at index 2) = 6 steps
        for _ in 0..6 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.hl(), 0x2003);
        assert_eq!(cpu.bc(), 1);
        assert_ne!(cpu.f & flag::Z, 0);
        assert_ne!(cpu.f & flag::V, 0);
    }

    #[test]
    fn relative_jrl_calr_ldar_use_pc_plus_2_base_and_djnz() {
        let mut bus = TestBus::new();
        // At 0x0100: LDAR HL, $+2+0x0010 -> HL = 0x0112 (3 bytes: 0x0100..0x0102)
        // At 0x0103: CALR $+2+0x0020 -> pushes 0x0106, jumps to 0x0125
        // At 0x0106: JRL  $+2+0x0030 -> jumps to 0x0138
        // At 0x0125: LD A, 0x99; RET
        // At 0x0138: LD B, 3; loop: INC C; DJNZ loop (-3)
        bus.load(
            0x0100,
            &[
                0x17, 0x10, 0x00, // LDAR HL, $+2+0x10
                0x1D, 0x20, 0x00, // CALR $+2+0x20
                0x1B, 0x30, 0x00, // JRL $+2+0x30
            ],
        );
        bus.load(0x0125, &[0x36, 0x99, 0x1E]); // LD A, 0x99; RET
        bus.load(0x0138, &[0x30, 0x03, 0x81, 0x18, 0xFD]); // LD B, 3; INC C; DJNZ -3

        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.sp = 0xFFA0;

        cpu.step(&mut bus); // LDAR
        assert_eq!(cpu.hl(), 0x0112);

        cpu.step(&mut bus); // CALR
        assert_eq!(cpu.pc, 0x0125);
        assert_eq!(cpu.sp, 0xFF9E);

        cpu.step(&mut bus); // LD A, 0x99
        cpu.step(&mut bus); // RET -> 0x0106
        assert_eq!(cpu.pc, 0x0106);
        assert_eq!(cpu.a, 0x99);

        cpu.step(&mut bus); // JRL -> 0x0138
        assert_eq!(cpu.pc, 0x0138);

        // Execute DJNZ loop (1 LD B + 3 * (INC C + DJNZ) = 7 steps)
        for _ in 0..7 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.b, 0);
        assert_eq!(cpu.c, 3);
    }

    #[test]
    fn condition_codes_and_conditional_jp_call_ret() {
        let mut bus = TestBus::new();
        // Compare signed: A = 0x80 (-128), CP 0x01 (+1) -> S=0, V=1 -> S^V=1 -> LT true, GE false
        // JP LT, 0x0200 (EB 00 02 C1)
        // At 0x0200: CALL LT, 0x0220 (EB 20 02 D1); HALT
        // At 0x0220: LD B, 0x42; RET LT (FE D1)
        bus.load(
            0x0000,
            &[
                0x3E, 0xA0, 0xFF, // LD SP, 0xFFA0
                0x36, 0x80, // LD A, 0x80
                0x6F, 0x01, // CP A, 0x01
                0xEB, 0x00, 0x02, 0xC1, // JP LT, 0x0200
            ],
        );
        bus.load(0x0200, &[0xEB, 0x20, 0x02, 0xD1, 0x01]);
        bus.load(0x0220, &[0x30, 0x42, 0xFE, 0xD1]);

        let mut cpu = Cpu::new();
        for _ in 0..8 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.b, 0x42);
        assert!(cpu.halted());
    }

    #[test]
    fn swi_nmi_irq_priority_ei_delay_and_reti() {
        let mut bus = TestBus::new();
        // Main at 0x0100:
        //   LD SP, 0xFFA0
        //   LD A, 0x55
        //   SWI (pushes PC & AF, jumps to 0x0010, clears I)
        //   EI
        //   LD B, 0x11  (must execute before pending INT0 due to EI delay!)
        //   NOP
        bus.load(
            0x0100,
            &[
                0x3E, 0xA0, 0xFF, // LD SP, 0xFFA0
                0x36, 0x55, // LD A, 0x55
                0xFF, // SWI
                0x03, // EI
                0x30, 0x11, // LD B, 0x11
                0x00, // NOP
            ],
        );
        // SWI handler at 0x0010: LD A, 0xAA; RETI (restores A=0x55!)
        bus.load(0x0010, &[0x36, 0xAA, 0x1F]);
        // INT0 handler at 0x0028: LD C, 0x77; RETI
        bus.load(0x0028, &[0x31, 0x77, 0x1F]);
        // INTT0 handler at 0x0030: LD D, 0x88; RETI
        bus.load(0x0030, &[0x32, 0x88, 0x1F]);

        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.step(&mut bus); // LD SP
        cpu.step(&mut bus); // LD A, 0x55
        cpu.step(&mut bus); // SWI -> 0x0010
        assert_eq!(cpu.pc, vector::SWI);
        assert!(!cpu.iff());

        cpu.step(&mut bus); // LD A, 0xAA
        assert_eq!(cpu.a, 0xAA);
        cpu.step(&mut bus); // RETI -> restores A=0x55, PC=0x0106
        assert_eq!(cpu.a, 0x55);
        assert_eq!(cpu.pc, 0x0106);

        // Enable INT0 and INTT0 and trigger both: INT0 has higher priority.
        cpu.write_sfr(sfr::INTEH, inteh::INT0 | inteh::INTT0, &mut bus);
        cpu.trigger_irq(Irq::IntT0);
        cpu.set_int0(true);

        cpu.step(&mut bus); // EI (sets ei_delay)
        assert!(cpu.iff());
        cpu.step(&mut bus); // LD B, 0x11 MUST run before INT0
        assert_eq!(cpu.b, 0x11);

        cpu.step(&mut bus); // Takes INT0 (higher priority than INTT0)
        assert_eq!(cpu.pc, vector::INT0);
        assert!(!cpu.iff());
        cpu.step(&mut bus); // LD C, 0x77
        cpu.step(&mut bus); // RETI -> restores I=1
        assert!(cpu.iff());
        assert_eq!(cpu.c, 0x77);

        cpu.step(&mut bus); // Next step takes pending INTT0
        assert_eq!(cpu.pc, vector::INTT0);
        cpu.step(&mut bus); // LD D, 0x88
        cpu.step(&mut bus); // RETI
        assert_eq!(cpu.d, 0x88);
    }

    #[test]
    fn timers_8bit_cascade_16bit_and_timer4() {
        let mut bus = TestBus::new();
        // Infinite NOP loop at 0x0000..0x0003 with JR -2 at 0x0001
        bus.load(0x0000, &[0x00, 0xC8, 0xFE]);

        let mut cpu = Cpu::new();
        // Configure T0 (8-bit, TREG0 = 3, phiT1 = every 8 states -> matches every 24 states)
        // Configure T1 clocked by TO0TRG (T1CLK = 00), TREG1 = 2 -> matches every 48 states
        cpu.write_sfr(sfr::TREG0, 3, &mut bus);
        cpu.write_sfr(sfr::TREG1, 2, &mut bus);
        cpu.write_sfr(sfr::TCLK, 0x01, &mut bus); // T0=phiT1, T1=TO0TRG
        cpu.write_sfr(sfr::TMOD, 0x00, &mut bus); // 8-bit independent
        cpu.write_sfr(sfr::INTEH, inteh::INTT0 | inteh::INTT1, &mut bus);
        cpu.write_sfr(sfr::TRUN, trun::PRRUN | trun::T0RUN | trun::T1RUN, &mut bus);

        cpu.run(&mut bus, 24);
        assert_ne!(cpu.read_sfr(sfr::IRFH, &mut bus) & inteh::INTT0, 0);
        assert_eq!(cpu.read_sfr(sfr::IRFH, &mut bus) & inteh::INTT1, 0);

        cpu.run(&mut bus, 24);
        assert_ne!(cpu.read_sfr(sfr::IRFH, &mut bus) & inteh::INTT1, 0);

        // Now test 16-bit Timer 4 with TREG4 = 2, TREG5 = 4, CLE = 1, phiT1 (8 states/tick)
        cpu.reset();
        cpu.write_sfr(sfr::TREG4L, 2, &mut bus);
        cpu.write_sfr(sfr::TREG4H, 0, &mut bus);
        cpu.write_sfr(sfr::TREG5L, 4, &mut bus);
        cpu.write_sfr(sfr::TREG5H, 0, &mut bus);
        cpu.write_sfr(sfr::T4MOD, 0x01 | t4mod::CLE | t4mod::CAP1IN, &mut bus);
        cpu.write_sfr(sfr::INTEL, intel::INTT4 | intel::INTT5, &mut bus);
        cpu.write_sfr(sfr::TRUN, trun::PRRUN | trun::T4RUN, &mut bus);

        cpu.run(&mut bus, 16); // 2 ticks -> TREG4 match
        assert_ne!(cpu.read_sfr(sfr::IRFL, &mut bus) & intel::INTT4, 0);
        assert_eq!(cpu.read_sfr(sfr::IRFL, &mut bus) & intel::INTT5, 0);

        cpu.capture_t4_2();
        assert_eq!(cpu.read_sfr(sfr::CAP2L, &mut bus), 2);

        cpu.run(&mut bus, 16); // 4 ticks -> TREG5 match + auto-clear to 0
        assert_ne!(cpu.read_sfr(sfr::IRFL, &mut bus) & intel::INTT5, 0);
        assert_eq!(cpu.timer4_counter(), 0);
    }

    #[test]
    fn ports_banks_serial_adc_and_watchdog() {
        let mut bus = TestBus::new();
        bus.ports_in[4] = 0x3C;
        bus.adc_val = 0xAB;
        // Read P4, write P6, write BX/BY, start ADC, write SCBUF
        bus.load(
            0x0000,
            &[
                0x27, 0xC8, // LD A, (0xFFC8) = P4
                0x2F, 0xCC, // LD (0xFFCC), A = P6
                0x37, 0xEC, 0x05, // LD (0xFFEC), 0x05 = BX
                0x37, 0xED, 0x0A, // LD (0xFFED), 0x0A = BY
                0x37, 0xEF, 0x05, // LD (0xFFEF), 0x05 = ADMOD (ch1, start)
                0x27, 0xEE, // LD A, (0xFFEE) = ADREG
                0x2F, 0xEB, // LD (0xFFEB), A = SCBUF
            ],
        );

        let mut cpu = Cpu::new();
        for _ in 0..7 {
            cpu.step(&mut bus);
        }

        assert_eq!(bus.ports_out[6], 0x3C);
        assert_eq!(cpu.port_latch(6), 0x3C);
        assert_eq!(cpu.bx(), 0x05);
        assert_eq!(cpu.by(), 0x0A);
        assert_eq!(bus.bx_writes, vec![0x05]);
        assert_eq!(bus.by_writes, vec![0x0A]);
        assert_eq!(cpu.a, 0xAB);
        assert_eq!(bus.tx_bytes, vec![0xAB]);

        // Watchdog timeout triggers INTWD (0x0020)
        cpu.reset();
        bus.load(0x0000, &[0xC8, 0xFE]); // JR -2
        bus.load(0x0020, &[0x36, 0xDD, 0x1F]); // LD A, 0xDD; RETI
        cpu.sp = 0xFFA0;
        cpu.write_sfr(sfr::WDMOD, 0x80, &mut bus); // enable WDT, 2^14 states
        cpu.run(&mut bus, 1 << 14);
        cpu.step(&mut bus); // vector to INTWD
        assert_eq!(cpu.pc, vector::INTWD);
    }

    #[test]
    fn savestate_round_trip_preserves_full_state() {
        let mut bus = TestBus::new();
        bus.load(0x0000, &[0x36, 0x42, 0x3A, 0x34, 0x12, 0x03, 0x00]);

        let mut cpu = Cpu::with_model(Model::Tmp90844);
        cpu.sp = 0xFF90;
        cpu.ix = 0xCAFE;
        cpu.iy = 0xBEEF;
        cpu.write_ram(0xFF05, 0x7E);
        cpu.write_sfr(sfr::BX, 0x03, &mut bus);
        cpu.write_sfr(sfr::BY, 0x09, &mut bus);
        cpu.write_sfr(sfr::TREG0, 10, &mut bus);
        cpu.write_sfr(sfr::TCLK, 0x01, &mut bus);
        cpu.write_sfr(sfr::TRUN, trun::PRRUN | trun::T0RUN, &mut bus);
        cpu.run(&mut bus, 20);

        let mut save = StateIo::save();
        cpu.state(&mut save);
        let bytes = save.into_bytes();

        let mut restored = Cpu::new();
        let mut load = StateIo::load(bytes);
        restored.state(&mut load);
        assert!(load.failed().is_none());
        assert_eq!(restored, cpu);
    }

    #[test]
    fn dst_and_reg_prefix_alu_immediate_ops() {
        let mut bus = TestBus::new();
        bus.mem[0x2000] = 0xFF;
        bus.mem[0x2001] = 0x10;
        // 0xEA 0x6F 0xFF -> CP (HL), 0xFF (dst prefix, no writeback, 8 states)
        // 0xEA 0x68 0x05 -> ADD (HL), 0x05 (dst prefix, writeback, 10 states)
        // 0xF8 0x68 0x07 -> ADD B, 0x07 (reg prefix g=0=B, 6 states)
        // 0xF9 0x6F 0x42 -> CP C, 0x42 (reg prefix g=1=C, no writeback, 6 states)
        bus.load(0x0100, &[0xEA, 0x6F, 0xFF, 0xEA, 0x68, 0x05, 0xF8, 0x68, 0x07, 0xF9, 0x6F, 0x42]);

        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.set_hl(0x2000);
        cpu.b = 0x20;
        cpu.c = 0x42;

        // CP (HL), 0xFF must consume 0xFF (not execute SWI) and set Z=1.
        let s1 = cpu.step(&mut bus);
        assert_eq!(s1, 8);
        assert_eq!(cpu.pc, 0x0103);
        assert_ne!(cpu.f & flag::Z, 0);
        assert_eq!(bus.mem[0x2000], 0xFF);

        // ADD (HL), 0x05 on 0x2001 -> 0x15
        cpu.set_hl(0x2001);
        let s2 = cpu.step(&mut bus);
        assert_eq!(s2, 10);
        assert_eq!(bus.mem[0x2001], 0x15);

        // ADD B, 0x07 -> B = 0x27
        let s3 = cpu.step(&mut bus);
        assert_eq!(s3, 6);
        assert_eq!(cpu.b, 0x27);

        // CP C, 0x42 -> Z = 1, C unchanged
        let s4 = cpu.step(&mut bus);
        assert_eq!(s4, 6);
        assert_ne!(cpu.f & flag::Z, 0);
        assert_eq!(cpu.c, 0x42);
    }

    #[test]
    fn inteh_intel_tmp90840_split_and_tmod_16bit_timer01() {
        let mut bus = TestBus::new();
        // Main loop: EI (0x03); NOP (0x00); JR -2 (0xC8, 0xFE)
        bus.load(0x0100, &[0x03, 0x00, 0xC8, 0xFE]);
        // INTT1 ISR at 0x0038: LD B, 0x38; RETI
        bus.load(0x0038, &[0x30, 0x38, 0x1F]);
        // INT1 ISR at 0x0058: LD C, 0x58; RETI
        bus.load(0x0058, &[0x31, 0x58, 0x1F]);

        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.sp = 0xFFA0;

        // NMK004-style 16-bit Timer 0+1 setup: TMOD=0x04 (T01M=01 in bits 3..2),
        // TREG0=0x3B, TREG1=0x01 (target = 0x013B = 315 ticks on phiT1 = 8 states/tick),
        // INTEH=0x01 (INTT1 -> 0x0038), INTEL=0x10 (INT1 -> 0x0058).
        cpu.write_sfr(sfr::TMOD, 0x04, &mut bus);
        cpu.write_sfr(sfr::TCLK, 0x01, &mut bus); // T0CLK = phiT1
        cpu.write_sfr(sfr::TREG0, 0x3B, &mut bus);
        cpu.write_sfr(sfr::TREG1, 0x01, &mut bus);
        cpu.write_sfr(sfr::INTEH, 0x01, &mut bus); // INTT1 (bit 0)
        cpu.write_sfr(sfr::INTEL, 0x10, &mut bus); // INT1 (bit 4)
        cpu.write_sfr(sfr::TRUN, 0x23, &mut bus); // PRRUN | T1RUN | T0RUN

        // Enable interrupts via EI + NOP.
        cpu.step(&mut bus);
        cpu.step(&mut bus);

        // Before 315 * 8 = 2520 states, INTT1 has not fired yet.
        cpu.run(&mut bus, 314 * 8 - 8);
        assert_eq!(cpu.b, 0x00);

        // Advance past match -> INTT1 fires at 0x0038 and sets B = 0x38.
        cpu.run(&mut bus, 64);
        assert_eq!(cpu.b, 0x38);

        // External INT1 (INTEL=0x10) vectors to 0x0058 and sets C = 0x58.
        cpu.set_int1(true);
        cpu.step(&mut bus); // enters 0x0058
        assert_eq!(cpu.pc, vector::INT1);
        assert_eq!(vector::INT1, 0x0058);
        cpu.step(&mut bus); // LD C, 0x58
        cpu.step(&mut bus); // RETI
        assert_eq!(cpu.c, 0x58);
    }

    impl Cpu {
        fn bc_alt(&self) -> u16 {
            u16::from_be_bytes([self.b_alt, self.c_alt])
        }
        fn de_alt(&self) -> u16 {
            u16::from_be_bytes([self.d_alt, self.e_alt])
        }
        fn hl_alt(&self) -> u16 {
            u16::from_be_bytes([self.h_alt, self.l_alt])
        }
    }
}
