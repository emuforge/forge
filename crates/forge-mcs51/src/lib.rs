//! The Intel MCS-51 microcontroller family (8031, 8051, 8751, 8052), our own clean-room
//! implementation from public Intel documentation, exact to each machine cycle.
//!
//! **What it rests on** is listed in the crate's `README.md`.
//!
//! # The contract with a machine
//!
//! - **Time** is counted in machine cycles since reset ([`Cpu::cycles`]): one machine cycle is
//!   12 oscillator periods ([`CLOCKS_PER_CYCLE`]). Every instruction takes 1, 2, or 4 machine
//!   cycles.
//! - **Every access names its cycle** (`at`), moving monotonically forward within each
//!   instruction so a machine can catch its other chips up lazily.
//! - **Memory spaces** follow the Harvard MCS-51 layout:
//!   - 64 KB program memory (`CODE`) via [`Bus::program`] and [`Bus::program_data`].
//!   - 128 bytes (8031/8051/8751) or 256 bytes (8052) internal RAM, with direct addressing above
//!     `$7F` selecting Special Function Registers (SFRs) and indirect addressing above `$7F`
//!     selecting upper internal RAM on the 8052.
//!   - 64 KB external data memory (`XDATA`) via [`Bus::read_external`] / [`Bus::write_external`]
//!     and 8-bit indirect `MOVX @Ri` via [`Bus::read_external_r`] / [`Bus::write_external_r`].
//! - **Ports P0 to P3** distinguish pin reads from read-modify-write latch reads, matching the
//!   hardware quasi-bidirectional port structure.
//! - **Timers & interrupts:** Timers 0 and 1 (modes 0 to 3), 8052 Timer 2 (capture, auto-reload,
//!   and baud-rate generator modes), and the 2-level priority interrupt controller (`IE`/`IP`) are
//!   modeled inside the CPU.
//! - It allocates nothing, has no threads and no `unsafe`, and its state is plain data
//!   ([`forge_state::Stateful`]).
//!
//! ```
//! use forge_mcs51::{Bus, Cpu, Model};
//!
//! struct Machine {
//!     rom: Vec<u8>,
//! }
//!
//! impl Bus for Machine {
//!     fn program(&mut self, address: u16, _at: u64) -> u8 {
//!         self.rom[usize::from(address)]
//!     }
//! }
//!
//! let mut machine = Machine { rom: vec![0; 0x1000] };
//! // MOV A, #$21; ADD A, #$21; SJMP -2
//! machine.rom[..6].copy_from_slice(&[0x74, 0x21, 0x24, 0x21, 0x80, 0xFE]);
//! let mut cpu = Cpu::new(Model::I8051);
//! cpu.run(&mut machine, 10);
//! assert_eq!((cpu.a, cpu.pc), (0x42, 4));
//! assert_eq!(cpu.cycles(), 10);
//! ```
#![forbid(unsafe_code)]

pub mod ds5002;
mod execute;
mod state;

/// Oscillator periods per MCS-51 machine cycle.
pub const CLOCKS_PER_CYCLE: u64 = 12;

/// Special Function Register addresses (`0x80..=0xFF`).
pub mod sfr {
    /// Port 0 latch/pins (bit-addressable).
    pub const P0: u8 = 0x80;
    /// Stack pointer (resets to `0x07`).
    pub const SP: u8 = 0x81;
    /// Data pointer low byte.
    pub const DPL: u8 = 0x82;
    /// Data pointer high byte.
    pub const DPH: u8 = 0x83;
    /// Power control register.
    pub const PCON: u8 = 0x87;
    /// Timer/counter control register (bit-addressable).
    pub const TCON: u8 = 0x88;
    /// Timer/counter mode register.
    pub const TMOD: u8 = 0x89;
    /// Timer 0 low byte.
    pub const TL0: u8 = 0x8A;
    /// Timer 1 low byte.
    pub const TL1: u8 = 0x8B;
    /// Timer 0 high byte.
    pub const TH0: u8 = 0x8C;
    /// Timer 1 high byte.
    pub const TH1: u8 = 0x8D;
    /// Port 1 latch/pins (bit-addressable).
    pub const P1: u8 = 0x90;
    /// Serial port control register (bit-addressable).
    pub const SCON: u8 = 0x98;
    /// Serial data buffer.
    pub const SBUF: u8 = 0x99;
    /// Port 2 latch/pins (bit-addressable).
    pub const P2: u8 = 0xA0;
    /// Interrupt enable register (bit-addressable).
    pub const IE: u8 = 0xA8;
    /// Port 3 latch/pins (bit-addressable).
    pub const P3: u8 = 0xB0;
    /// Interrupt priority register (bit-addressable).
    pub const IP: u8 = 0xB8;
    /// Timer 2 control register, 8052 only (bit-addressable).
    pub const T2CON: u8 = 0xC8;
    /// Timer 2 reload/capture low byte, 8052 only.
    pub const RCAP2L: u8 = 0xCA;
    /// Timer 2 reload/capture high byte, 8052 only.
    pub const RCAP2H: u8 = 0xCB;
    /// Timer 2 low byte, 8052 only.
    pub const TL2: u8 = 0xCC;
    /// Timer 2 high byte, 8052 only.
    pub const TH2: u8 = 0xCD;
    /// Program status word (bit-addressable).
    pub const PSW: u8 = 0xD0;
    /// Accumulator (bit-addressable).
    pub const ACC: u8 = 0xE0;
    /// B register (bit-addressable).
    pub const B: u8 = 0xF0;
}

/// Bit masks for the Program Status Word ([`Cpu::psw`]).
pub mod psw {
    /// Carry flag (bit 7).
    pub const CY: u8 = 0x80;
    /// Auxiliary carry flag, carry out of bit 3 (bit 6).
    pub const AC: u8 = 0x40;
    /// General-purpose flag 0 (bit 5).
    pub const F0: u8 = 0x20;
    /// Register bank select bit 1 (bit 4).
    pub const RS1: u8 = 0x10;
    /// Register bank select bit 0 (bit 3).
    pub const RS0: u8 = 0x08;
    /// Signed overflow flag (bit 2).
    pub const OV: u8 = 0x04;
    /// User-defined flag 1 (bit 1).
    pub const F1: u8 = 0x02;
    /// Odd parity of accumulator `A` (bit 0, read-only in hardware).
    pub const P: u8 = 0x01;
}

/// Bit masks for Timer/Counter Control ([`Cpu::tcon`]).
pub mod tcon {
    /// Timer 1 overflow flag (bit 7).
    pub const TF1: u8 = 0x80;
    /// Timer 1 run control (bit 6).
    pub const TR1: u8 = 0x40;
    /// Timer 0 overflow flag (bit 5).
    pub const TF0: u8 = 0x20;
    /// Timer 0 run control (bit 4).
    pub const TR0: u8 = 0x10;
    /// External interrupt 1 edge/level flag (bit 3).
    pub const IE1: u8 = 0x08;
    /// External interrupt 1 type: 0 = low level, 1 = falling edge (bit 2).
    pub const IT1: u8 = 0x04;
    /// External interrupt 0 edge/level flag (bit 1).
    pub const IE0: u8 = 0x02;
    /// External interrupt 0 type: 0 = low level, 1 = falling edge (bit 0).
    pub const IT0: u8 = 0x01;
}

/// Bit masks for Timer/Counter Mode ([`Cpu::tmod`]).
pub mod tmod {
    /// Timer 1 gate control (bit 7).
    pub const GATE1: u8 = 0x80;
    /// Timer 1 counter/timer select: 0 = timer, 1 = counter (bit 6).
    pub const CT1: u8 = 0x40;
    /// Timer 1 mode bits mask (bits 5..4).
    pub const M1_MASK: u8 = 0x30;
    /// Timer 0 gate control (bit 3).
    pub const GATE0: u8 = 0x08;
    /// Timer 0 counter/timer select: 0 = timer, 1 = counter (bit 2).
    pub const CT0: u8 = 0x04;
    /// Timer 0 mode bits mask (bits 1..0).
    pub const M0_MASK: u8 = 0x03;
}

/// Bit masks for Interrupt Enable ([`Cpu::ie`]).
pub mod ie {
    /// Global interrupt enable (bit 7).
    pub const EA: u8 = 0x80;
    /// Timer 2 interrupt enable, 8052 only (bit 5).
    pub const ET2: u8 = 0x20;
    /// Serial port interrupt enable (bit 4).
    pub const ES: u8 = 0x10;
    /// Timer 1 interrupt enable (bit 3).
    pub const ET1: u8 = 0x08;
    /// External interrupt 1 enable (bit 2).
    pub const EX1: u8 = 0x04;
    /// Timer 0 interrupt enable (bit 1).
    pub const ET0: u8 = 0x02;
    /// External interrupt 0 enable (bit 0).
    pub const EX0: u8 = 0x01;
}

/// Bit masks for Interrupt Priority ([`Cpu::ip`]).
pub mod ip {
    /// Timer 2 priority, 8052 only (bit 5).
    pub const PT2: u8 = 0x20;
    /// Serial port priority (bit 4).
    pub const PS: u8 = 0x10;
    /// Timer 1 priority (bit 3).
    pub const PT1: u8 = 0x08;
    /// External interrupt 1 priority (bit 2).
    pub const PX1: u8 = 0x04;
    /// Timer 0 priority (bit 1).
    pub const PT0: u8 = 0x02;
    /// External interrupt 0 priority (bit 0).
    pub const PX0: u8 = 0x01;
}

/// Bit masks for Serial Control ([`Cpu::scon`]).
pub mod scon {
    /// Serial mode bit 0 (bit 7).
    pub const SM0: u8 = 0x80;
    /// Serial mode bit 1 (bit 6).
    pub const SM1: u8 = 0x40;
    /// Multiprocessor communication enable (bit 5).
    pub const SM2: u8 = 0x20;
    /// Receiver enable (bit 4).
    pub const REN: u8 = 0x10;
    /// 9th transmit data bit (bit 3).
    pub const TB8: u8 = 0x08;
    /// 9th received data bit (bit 2).
    pub const RB8: u8 = 0x04;
    /// Transmit interrupt flag (bit 1).
    pub const TI: u8 = 0x02;
    /// Receive interrupt flag (bit 0).
    pub const RI: u8 = 0x01;
}

/// Bit masks for 8052 Timer 2 Control ([`Cpu::t2con`]).
pub mod t2con {
    /// Timer 2 overflow flag (bit 7).
    pub const TF2: u8 = 0x80;
    /// Timer 2 external flag (bit 6).
    pub const EXF2: u8 = 0x40;
    /// Receive clock flag (bit 5).
    pub const RCLK: u8 = 0x20;
    /// Transmit clock flag (bit 4).
    pub const TCLK: u8 = 0x10;
    /// Timer 2 external enable (bit 3).
    pub const EXEN2: u8 = 0x08;
    /// Timer 2 run control (bit 2).
    pub const TR2: u8 = 0x04;
    /// Timer 2 counter/timer select: 0 = timer, 1 = counter (bit 1).
    pub const CT2: u8 = 0x02;
    /// Capture/reload select: 0 = auto-reload, 1 = capture (bit 0).
    pub const CPRL2: u8 = 0x01;
}

/// What the MCS-51 is connected to. Every method receives the machine cycle `at` of the access.
pub trait Bus {
    /// Read a byte of program memory (`CODE`) for instruction fetch.
    fn program(&mut self, address: u16, at: u64) -> u8;

    /// Read a byte of program memory as data (`MOVC A, @A+DPTR` and `MOVC A, @A+PC`).
    /// Defaults to [`Bus::program`].
    fn program_data(&mut self, address: u16, at: u64) -> u8 {
        self.program(address, at)
    }

    /// Read a byte of external data memory (`MOVX A, @DPTR`). Defaults to `0xFF`.
    fn read_external(&mut self, address: u16, at: u64) -> u8 {
        let _ = (address, at);
        0xFF
    }

    /// Write a byte of external data memory (`MOVX @DPTR, A`). Defaults to a no-op.
    fn write_external(&mut self, address: u16, value: u8, at: u64) {
        let _ = (address, value, at);
    }

    /// Read external data memory via 8-bit indirect `MOVX A, @R0` or `MOVX A, @R1`.
    /// Defaults to combining the P2 output latch as the high byte with `address` as the low byte
    /// and calling [`Bus::read_external`].
    fn read_external_r(&mut self, address: u8, p2_latch: u8, at: u64) -> u8 {
        self.read_external((u16::from(p2_latch) << 8) | u16::from(address), at)
    }

    /// Write external data memory via 8-bit indirect `MOVX @R0, A` or `MOVX @R1, A`.
    /// Defaults to combining the P2 output latch as the high byte with `address` as the low byte
    /// and calling [`Bus::write_external`].
    fn write_external_r(&mut self, address: u8, p2_latch: u8, value: u8, at: u64) {
        self.write_external((u16::from(p2_latch) << 8) | u16::from(address), value, at);
    }

    /// Read the DS5002FP's byte-wide RAM with `MOVX`, above its partition. Defaults to `0xFF`.
    fn read_byte_wide(&mut self, address: u16, at: u64) -> u8 {
        let _ = (address, at);
        0xFF
    }

    /// Write the DS5002FP's byte-wide RAM with `MOVX`, above its partition. Defaults to a no-op.
    fn write_byte_wide(&mut self, address: u16, value: u8, at: u64) {
        let _ = (address, value, at);
    }

    /// True when `/INT0`, `/INT1` and the counter inputs are never driven: they stay high, and
    /// the CPU need not look at them in each machine cycle.
    #[inline(always)]
    fn pins_unused(&self) -> bool {
        false
    }

    /// Read the pin levels of I/O port `port` (`0..=3`), given its current output `latch`.
    /// On quasi-bidirectional ports, latch bits set to 0 pull their pin low; latch bits set to 1
    /// read external circuitry. Defaults to returning `latch`.
    fn read_port(&mut self, port: u8, latch: u8, at: u64) -> u8 {
        let _ = (port, at);
        latch
    }

    /// Notification that I/O port `port` (`0..=3`) output latch was written with `value`.
    fn write_port(&mut self, port: u8, value: u8, at: u64) {
        let _ = (port, value, at);
    }

    /// `/INT0` pin (P3.2): `true` while asserted low. Defaults to `false`.
    fn int0(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// `/INT1` pin (P3.3): `true` while asserted low. Defaults to `false`.
    fn int1(&mut self, at: u64) -> bool {
        let _ = at;
        false
    }

    /// `T0` counter input pin (P3.4): `true` when high. Defaults to `true`.
    fn t0(&mut self, at: u64) -> bool {
        let _ = at;
        true
    }

    /// `T1` counter input pin (P3.5): `true` when high. Defaults to `true`.
    fn t1(&mut self, at: u64) -> bool {
        let _ = at;
        true
    }

    /// `T2` counter input pin (P1.0, 8052 only): `true` when high. Defaults to `true`.
    fn t2(&mut self, at: u64) -> bool {
        let _ = at;
        true
    }

    /// `T2EX` capture/reload input pin (P1.1, 8052 only): `true` when high. Defaults to `true`.
    fn t2ex(&mut self, at: u64) -> bool {
        let _ = at;
        true
    }

    /// Notification that `value` was written to `SBUF` for serial transmission.
    fn serial_tx(&mut self, value: u8, at: u64) {
        let _ = (value, at);
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so
/// its code is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn program(&mut self, address: u16, at: u64) -> u8 {
        (**self).program(address, at)
    }

    #[inline(always)]
    fn program_data(&mut self, address: u16, at: u64) -> u8 {
        (**self).program_data(address, at)
    }

    #[inline(always)]
    fn read_external(&mut self, address: u16, at: u64) -> u8 {
        (**self).read_external(address, at)
    }

    #[inline(always)]
    fn write_external(&mut self, address: u16, value: u8, at: u64) {
        (**self).write_external(address, value, at)
    }

    #[inline(always)]
    fn read_external_r(&mut self, address: u8, p2_latch: u8, at: u64) -> u8 {
        (**self).read_external_r(address, p2_latch, at)
    }

    #[inline(always)]
    fn write_external_r(&mut self, address: u8, p2_latch: u8, value: u8, at: u64) {
        (**self).write_external_r(address, p2_latch, value, at)
    }

    #[inline(always)]
    fn read_byte_wide(&mut self, address: u16, at: u64) -> u8 {
        (**self).read_byte_wide(address, at)
    }

    #[inline(always)]
    fn write_byte_wide(&mut self, address: u16, value: u8, at: u64) {
        (**self).write_byte_wide(address, value, at)
    }

    #[inline(always)]
    fn pins_unused(&self) -> bool {
        (**self).pins_unused()
    }

    #[inline(always)]
    fn read_port(&mut self, port: u8, latch: u8, at: u64) -> u8 {
        (**self).read_port(port, latch, at)
    }

    #[inline(always)]
    fn write_port(&mut self, port: u8, value: u8, at: u64) {
        (**self).write_port(port, value, at)
    }

    #[inline(always)]
    fn int0(&mut self, at: u64) -> bool {
        (**self).int0(at)
    }

    #[inline(always)]
    fn int1(&mut self, at: u64) -> bool {
        (**self).int1(at)
    }

    #[inline(always)]
    fn t0(&mut self, at: u64) -> bool {
        (**self).t0(at)
    }

    #[inline(always)]
    fn t1(&mut self, at: u64) -> bool {
        (**self).t1(at)
    }

    #[inline(always)]
    fn t2(&mut self, at: u64) -> bool {
        (**self).t2(at)
    }

    #[inline(always)]
    fn t2ex(&mut self, at: u64) -> bool {
        (**self).t2ex(at)
    }

    #[inline(always)]
    fn serial_tx(&mut self, value: u8, at: u64) {
        (**self).serial_tx(value, at)
    }
}

/// Which MCS-51 family device is being emulated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Model {
    /// Intel 8031 (ROMless 8051: 128 bytes internal RAM, Timers 0 and 1).
    I8031 = 0,
    /// Intel 8051 (128 bytes internal RAM, Timers 0 and 1).
    #[default]
    I8051 = 1,
    /// Intel 8751 (EPROM 8051: 128 bytes internal RAM, Timers 0 and 1).
    I8751 = 2,
    /// Intel 8052 (256 bytes internal RAM, Timers 0, 1, and 2).
    I8052 = 3,
    /// Dallas DS5002FP: an 8051 with battery-backed RAM on a byte-wide bus ([`ds5002`]).
    Ds5002 = 4,
}

impl Model {
    /// Returns `true` if this chip has the upper 128 bytes of indirect-only internal RAM
    /// (`0x80..=0xFF`).
    #[must_use]
    pub const fn has_upper_ram(self) -> bool {
        matches!(self, Self::I8052)
    }

    /// Returns `true` if this chip includes Timer 2 and its SFRs (`T2CON`, `RCAP2L/H`, `TL2/TH2`).
    #[must_use]
    pub const fn has_timer2(self) -> bool {
        matches!(self, Self::I8052)
    }

    /// Internal RAM size in bytes (128 for 8031/8051/8751, 256 for 8052).
    #[must_use]
    pub const fn ram_size(self) -> usize {
        if self.has_upper_ram() { 256 } else { 128 }
    }

    pub(crate) const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::I8031),
            1 => Some(Self::I8051),
            2 => Some(Self::I8751),
            3 => Some(Self::I8052),
            4 => Some(Self::Ds5002),
            _ => None,
        }
    }
}

/// Interrupt source identifier in fixed polling priority order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InterruptSource {
    Ext0,
    Timer0,
    Ext1,
    Timer1,
    Serial,
    Timer2,
}

impl InterruptSource {
    const fn vector(self) -> u16 {
        match self {
            Self::Ext0 => 0x0003,
            Self::Timer0 => 0x000B,
            Self::Ext1 => 0x0013,
            Self::Timer1 => 0x001B,
            Self::Serial => 0x0023,
            Self::Timer2 => 0x002B,
        }
    }
}

/// An Intel MCS-51 microcontroller (`8031`, `8051`, `8751`, or `8052`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// Chip variant (128B vs 256B internal RAM, Timer 2 presence).
    pub model: Model,
    /// 16-bit program counter.
    pub pc: u16,
    /// Accumulator (`ACC`, SFR `0xE0`).
    pub a: u8,
    /// B register (SFR `0xF0`).
    pub b: u8,
    /// Program status word (`PSW`, SFR `0xD0`). Bit 0 (`P`) tracks odd parity of `a`.
    pub psw: u8,
    /// Stack pointer (`SP`, SFR `0x81`), resets to `0x07`.
    pub sp: u8,
    /// Data pointer low byte (`DPL`, SFR `0x82`).
    pub dpl: u8,
    /// Data pointer high byte (`DPH`, SFR `0x83`).
    pub dph: u8,
    /// Power control register (`PCON`, SFR `0x87`).
    pub pcon: u8,
    /// Timer/counter control register (`TCON`, SFR `0x88`).
    pub tcon: u8,
    /// Timer/counter mode register (`TMOD`, SFR `0x89`).
    pub tmod: u8,
    /// Timer 0 low byte (`TL0`, SFR `0x8A`).
    pub tl0: u8,
    /// Timer 1 low byte (`TL1`, SFR `0x8B`).
    pub tl1: u8,
    /// Timer 0 high byte (`TH0`, SFR `0x8C`).
    pub th0: u8,
    /// Timer 1 high byte (`TH1`, SFR `0x8D`).
    pub th1: u8,
    /// Serial port control register (`SCON`, SFR `0x98`).
    pub scon: u8,
    /// Serial receive buffer (`SBUF` read, SFR `0x99`).
    pub sbuf_rx: u8,
    /// Serial transmit buffer (`SBUF` write, SFR `0x99`).
    pub sbuf_tx: u8,
    /// Interrupt enable register (`IE`, SFR `0xA8`).
    pub ie: u8,
    /// Interrupt priority register (`IP`, SFR `0xB8`).
    pub ip: u8,
    /// Timer 2 control register (`T2CON`, SFR `0xC8`, 8052 only).
    pub t2con: u8,
    /// Timer 2 reload/capture low byte (`RCAP2L`, SFR `0xCA`, 8052 only).
    pub rcap2l: u8,
    /// Timer 2 reload/capture high byte (`RCAP2H`, SFR `0xCB`, 8052 only).
    pub rcap2h: u8,
    /// Timer 2 low byte (`TL2`, SFR `0xCC`, 8052 only).
    pub tl2: u8,
    /// Timer 2 high byte (`TH2`, SFR `0xCD`, 8052 only).
    pub th2: u8,
    /// Output latches for ports P0, P1, P2, and P3 (reset to `0xFF`).
    pub ports: [u8; 4],
    /// Internal RAM (`0x00..=0x7F` on 8051; `0x00..=0xFF` on 8052).
    pub ram: [u8; 256],
    /// True while a high-priority interrupt handler is active.
    pub in_high_int: bool,
    /// True while a low-priority interrupt handler is active.
    pub in_low_int: bool,
    /// One-instruction interrupt inhibit after `RETI` or writes to `IE`/`IP`.
    pub int_inhibit: bool,
    /// Previous sampled `/INT0` low state for falling-edge detection.
    prev_int0: bool,
    /// Previous sampled `/INT1` low state for falling-edge detection.
    prev_int1: bool,
    /// Previous sampled `T0` high state for falling-edge detection.
    prev_t0: bool,
    /// Previous sampled `T1` high state for falling-edge detection.
    prev_t1: bool,
    /// Previous sampled `T2` high state for falling-edge detection.
    prev_t2: bool,
    /// Previous sampled `T2EX` high state for falling-edge detection.
    prev_t2ex: bool,
    /// Total machine cycles elapsed since power on / reset.
    cycles: u64,
    /// The DS5002FP's own registers (unused by the other models).
    pub ds5002: ds5002::Ds5002,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new(Model::I8051)
    }
}

impl Cpu {
    /// Creates a new MCS-51 CPU in its hardware reset state.
    #[must_use]
    pub const fn new(model: Model) -> Self {
        Self {
            model,
            pc: 0,
            a: 0,
            b: 0,
            psw: 0,
            sp: 0x07,
            dpl: 0,
            dph: 0,
            pcon: 0,
            tcon: 0,
            tmod: 0,
            tl0: 0,
            tl1: 0,
            th0: 0,
            th1: 0,
            scon: 0,
            sbuf_rx: 0,
            sbuf_tx: 0,
            ie: 0,
            ip: 0,
            t2con: 0,
            rcap2l: 0,
            rcap2h: 0,
            tl2: 0,
            th2: 0,
            ports: [0xFF; 4],
            ram: [0; 256],
            in_high_int: false,
            in_low_int: false,
            int_inhibit: false,
            prev_int0: false,
            prev_int1: false,
            prev_t0: true,
            prev_t1: true,
            prev_t2: true,
            prev_t2ex: true,
            cycles: 0,
            ds5002: ds5002::Ds5002::NONE,
        }
    }

    /// Resets the CPU registers and peripherals while preserving internal RAM and the elapsed
    /// machine cycle counter.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.a = 0;
        self.b = 0;
        self.psw = 0;
        self.sp = 0x07;
        self.dpl = 0;
        self.dph = 0;
        self.pcon = 0;
        self.tcon = 0;
        self.tmod = 0;
        self.tl0 = 0;
        self.tl1 = 0;
        self.th0 = 0;
        self.th1 = 0;
        self.scon = 0;
        self.sbuf_rx = 0;
        self.sbuf_tx = 0;
        self.ie = 0;
        self.ip = 0;
        self.t2con = 0;
        self.rcap2l = 0;
        self.rcap2h = 0;
        self.tl2 = 0;
        self.th2 = 0;
        self.ports = [0xFF; 4];
        self.in_high_int = false;
        self.in_low_int = false;
        self.int_inhibit = false;
        self.prev_int0 = false;
        self.prev_int1 = false;
        self.prev_t0 = true;
        self.prev_t1 = true;
        self.prev_t2 = true;
        self.prev_t2ex = true;
    }

    /// Returns the number of machine cycles elapsed since power on.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Returns the number of oscillator clock periods elapsed (`cycles * 12`).
    #[must_use]
    pub const fn osc_clocks(&self) -> u64 {
        self.cycles * CLOCKS_PER_CYCLE
    }

    /// Returns the 16-bit data pointer `DPTR` (`(DPH << 8) | DPL`).
    #[must_use]
    pub const fn dptr(&self) -> u16 {
        ((self.dph as u16) << 8) | (self.dpl as u16)
    }

    /// Sets the 16-bit data pointer `DPTR`.
    pub const fn set_dptr(&mut self, value: u16) {
        self.dph = (value >> 8) as u8;
        self.dpl = value as u8;
    }

    /// Sets the accumulator `A` and updates the odd parity flag `PSW.P`.
    #[inline(always)]
    pub fn set_a(&mut self, value: u8) {
        self.a = value;
        self.update_parity();
    }

    /// Updates `PSW.P` to reflect the odd parity of `A`.
    #[inline(always)]
    pub(crate) fn update_parity(&mut self) {
        let parity = (self.a.count_ones() as u8) & 1;
        self.psw = (self.psw & !psw::P) | parity;
    }

    /// Returns the base address (`0x00`, `0x08`, `0x10`, or `0x18`) of the active register bank
    /// selected by `PSW.RS1:RS0`.
    #[inline(always)]
    #[must_use]
    pub const fn bank_base(&self) -> u8 {
        self.psw & (psw::RS1 | psw::RS0)
    }

    /// Reads register `R0..R7` from the active register bank.
    #[inline(always)]
    #[must_use]
    pub const fn reg(&self, n: u8) -> u8 {
        self.ram[(self.bank_base() + (n & 7)) as usize]
    }

    /// Writes register `R0..R7` in the active register bank.
    #[inline(always)]
    pub fn set_reg(&mut self, n: u8, value: u8) {
        self.ram[(self.bank_base() + (n & 7)) as usize] = value;
    }

    /// Delivers a received byte into the serial port receiver (`SBUF` and `SCON.RI`).
    /// Only updates `sbuf_rx` and sets `RI` when reception is enabled (`SCON.REN == 1`).
    pub fn receive_serial(&mut self, value: u8) {
        if (self.scon & scon::REN) != 0 {
            self.sbuf_rx = value;
            self.scon |= scon::RI;
        }
    }

    /// Marks the serial transmitter complete by setting `SCON.TI`.
    pub fn complete_serial_tx(&mut self) {
        self.scon |= scon::TI;
    }

    /// Runs instructions until [`Cpu::cycles`] reaches or exceeds `until`.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn run_body(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            self.step(bus);
        }
    }

    /// Executes one instruction or one interrupt entry sequence, advancing timers and sampling
    /// external pins for each elapsed machine cycle. Returns the machine cycles consumed
    /// (`1`, `2`, or `4`).
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body(&mut self, bus: &mut impl Bus) -> u32 {
        let before = self.cycles;

        if !self.int_inhibit {
            if let Some((source, high_priority)) = self.pending_interrupt() {
                self.take_interrupt(bus, source, high_priority);
                return (self.cycles - before) as u32;
            }
        } else {
            self.int_inhibit = false;
        }

        let op = self.fetch_pc(bus);
        let cycles = self.execute(bus, op);
        self.advance_cycles(bus, cycles);
        cycles
    }

    /// Fetches a byte from program memory at `PC` and increments `PC`.
    #[inline(always)]
    pub(crate) fn fetch_pc(&mut self, bus: &mut impl Bus) -> u8 {
        let byte = bus.program(self.pc, self.cycles);
        self.pc = self.pc.wrapping_add(1);
        byte
    }

    /// Reads internal RAM via indirect addressing (`@R0`, `@R1`, or stack).
    /// Addresses `0x80..=0xFF` access upper internal RAM on 8052 and return `0xFF` on 8051.
    #[inline(always)]
    pub(crate) fn read_indirect(&self, addr: u8) -> u8 {
        if addr < 0x80 || self.model.has_upper_ram() { self.ram[usize::from(addr)] } else { 0xFF }
    }

    /// Writes internal RAM via indirect addressing (`@R0`, `@R1`, or stack).
    /// Addresses `0x80..=0xFF` write upper internal RAM on 8052 and are ignored on 8051.
    #[inline(always)]
    pub(crate) fn write_indirect(&mut self, addr: u8, value: u8) {
        if addr < 0x80 || self.model.has_upper_ram() {
            self.ram[usize::from(addr)] = value;
        }
    }

    /// Reads via direct addressing (`0x00..=0x7F` internal RAM, `0x80..=0xFF` SFR).
    /// When `latch_read` is `true` (read-modify-write instructions), port SFRs return their output
    /// latch rather than external pin levels.
    pub(crate) fn read_direct(&mut self, bus: &mut impl Bus, addr: u8, latch_read: bool) -> u8 {
        if addr < 0x80 {
            return self.ram[usize::from(addr)];
        }
        match addr {
            sfr::P0 => self.read_port_sfr(bus, 0, latch_read),
            sfr::SP => self.sp,
            sfr::DPL => self.dpl,
            sfr::DPH => self.dph,
            sfr::PCON => self.pcon,
            sfr::TCON => self.tcon,
            sfr::TMOD => self.tmod,
            sfr::TL0 => self.tl0,
            sfr::TL1 => self.tl1,
            sfr::TH0 => self.th0,
            sfr::TH1 => self.th1,
            sfr::P1 => self.read_port_sfr(bus, 1, latch_read),
            sfr::SCON => self.scon,
            sfr::SBUF => self.sbuf_rx,
            sfr::P2 => self.read_port_sfr(bus, 2, latch_read),
            sfr::IE => self.ie,
            sfr::P3 => self.read_port_sfr(bus, 3, latch_read),
            sfr::IP => self.ip,
            sfr::T2CON if self.model.has_timer2() => self.t2con,
            sfr::RCAP2L if self.model.has_timer2() => self.rcap2l,
            sfr::RCAP2H if self.model.has_timer2() => self.rcap2h,
            sfr::TL2 if self.model.has_timer2() => self.tl2,
            sfr::TH2 if self.model.has_timer2() => self.th2,
            sfr::PSW => self.psw,
            sfr::ACC => self.a,
            sfr::B => self.b,
            _ if self.model == Model::Ds5002 => self.ds5002_read(addr),
            _ => 0xFF,
        }
    }

    /// Writes via direct addressing (`0x00..=0x7F` internal RAM, `0x80..=0xFF` SFR).
    pub(crate) fn write_direct(&mut self, bus: &mut impl Bus, addr: u8, value: u8) {
        if addr < 0x80 {
            self.ram[usize::from(addr)] = value;
            return;
        }
        match addr {
            sfr::P0 => self.write_port_sfr(bus, 0, value),
            sfr::SP => self.sp = value,
            sfr::DPL => self.dpl = value,
            sfr::DPH => self.dph = value,
            sfr::PCON if self.model == Model::Ds5002 => self.ds5002_write_pcon(value),
            sfr::PCON => self.pcon = value,
            sfr::TCON => self.tcon = value,
            sfr::TMOD => self.tmod = value,
            sfr::TL0 => self.tl0 = value,
            sfr::TL1 => self.tl1 = value,
            sfr::TH0 => self.th0 = value,
            sfr::TH1 => self.th1 = value,
            sfr::P1 => self.write_port_sfr(bus, 1, value),
            sfr::SCON => self.scon = value,
            sfr::SBUF => {
                self.sbuf_tx = value;
                bus.serial_tx(value, self.cycles);
            }
            sfr::P2 => self.write_port_sfr(bus, 2, value),
            sfr::IE => {
                self.ie = value;
                self.int_inhibit = true;
            }
            sfr::P3 => self.write_port_sfr(bus, 3, value),
            sfr::IP => {
                if self.model == Model::Ds5002 {
                    self.ds5002_write_ip(value);
                } else {
                    self.ip = value;
                }
                self.int_inhibit = true;
            }
            sfr::T2CON if self.model.has_timer2() => self.t2con = value,
            sfr::RCAP2L if self.model.has_timer2() => self.rcap2l = value,
            sfr::RCAP2H if self.model.has_timer2() => self.rcap2h = value,
            sfr::TL2 if self.model.has_timer2() => self.tl2 = value,
            sfr::TH2 if self.model.has_timer2() => self.th2 = value,
            sfr::PSW => {
                self.psw = (value & !psw::P) | (self.psw & psw::P);
            }
            sfr::ACC => self.set_a(value),
            sfr::B => self.b = value,
            _ if self.model == Model::Ds5002 => self.ds5002_write(addr, value),
            _ => {}
        }
    }

    #[inline(always)]
    fn read_port_sfr(&self, bus: &mut impl Bus, port: u8, latch_read: bool) -> u8 {
        let latch = self.ports[usize::from(port)];
        if latch_read { latch } else { bus.read_port(port, latch, self.cycles) }
    }

    #[inline(always)]
    fn write_port_sfr(&mut self, bus: &mut impl Bus, port: u8, value: u8) {
        self.ports[usize::from(port)] = value;
        bus.write_port(port, value, self.cycles);
    }

    /// Translates an 8-bit bit address (`0x00..=0xFF`) to `(direct_byte_addr, bit_mask)`.
    #[inline(always)]
    const fn bit_location(bit_addr: u8) -> (u8, u8) {
        let byte_addr = if bit_addr < 0x80 { 0x20 + (bit_addr >> 3) } else { bit_addr & 0xF8 };
        (byte_addr, 1u8 << (bit_addr & 7))
    }

    /// Reads an addressable bit (`latch_read` true for read-modify-write instructions).
    pub(crate) fn read_bit(&mut self, bus: &mut impl Bus, bit_addr: u8, latch_read: bool) -> bool {
        let (byte_addr, mask) = Self::bit_location(bit_addr);
        (self.read_direct(bus, byte_addr, latch_read) & mask) != 0
    }

    /// Writes an addressable bit (always uses a latch read on port SFRs).
    pub(crate) fn write_bit(&mut self, bus: &mut impl Bus, bit_addr: u8, value: bool) {
        let (byte_addr, mask) = Self::bit_location(bit_addr);
        let cur = self.read_direct(bus, byte_addr, true);
        let next = if value { cur | mask } else { cur & !mask };
        self.write_direct(bus, byte_addr, next);
    }

    /// Pushes a byte onto the internal RAM stack (pre-increment `SP`).
    #[inline(always)]
    pub(crate) fn push(&mut self, value: u8) {
        self.sp = self.sp.wrapping_add(1);
        self.write_indirect(self.sp, value);
    }

    /// Pops a byte from the internal RAM stack (post-decrement `SP`).
    #[inline(always)]
    pub(crate) fn pop(&mut self) -> u8 {
        let value = self.read_indirect(self.sp);
        self.sp = self.sp.wrapping_sub(1);
        value
    }

    /// Pushes a 16-bit address (low byte first, high byte second).
    #[inline(always)]
    pub(crate) fn push16(&mut self, value: u16) {
        self.push(value as u8);
        self.push((value >> 8) as u8);
    }

    /// Pops a 16-bit address (high byte first, low byte second).
    #[inline(always)]
    pub(crate) fn pop16(&mut self) -> u16 {
        let hi = u16::from(self.pop());
        let lo = u16::from(self.pop());
        (hi << 8) | lo
    }

    /// Returns the highest-priority pending, enabled, and unblocked interrupt, if any.
    fn pending_interrupt(&self) -> Option<(InterruptSource, bool)> {
        if (self.ie & ie::EA) == 0 || self.in_high_int {
            return None;
        }

        let candidates: [(bool, u8, InterruptSource); 6] = [
            (
                (self.tcon & tcon::IE0) != 0 && (self.ie & ie::EX0) != 0,
                ip::PX0,
                InterruptSource::Ext0,
            ),
            (
                (self.tcon & tcon::TF0) != 0 && (self.ie & ie::ET0) != 0,
                ip::PT0,
                InterruptSource::Timer0,
            ),
            (
                (self.tcon & tcon::IE1) != 0 && (self.ie & ie::EX1) != 0,
                ip::PX1,
                InterruptSource::Ext1,
            ),
            (
                (self.tcon & tcon::TF1) != 0 && (self.ie & ie::ET1) != 0,
                ip::PT1,
                InterruptSource::Timer1,
            ),
            (
                (self.scon & (scon::RI | scon::TI)) != 0 && (self.ie & ie::ES) != 0,
                ip::PS,
                InterruptSource::Serial,
            ),
            (
                self.model.has_timer2()
                    && (self.t2con & (t2con::TF2 | t2con::EXF2)) != 0
                    && (self.ie & ie::ET2) != 0,
                ip::PT2,
                InterruptSource::Timer2,
            ),
        ];

        // First scan high-priority sources (IP bit = 1) in polling order.
        for &(pending, ip_mask, source) in &candidates {
            if pending && (self.ip & ip_mask) != 0 {
                return Some((source, true));
            }
        }

        // Low-priority sources (IP bit = 0) cannot preempt an active low-priority ISR.
        if self.in_low_int {
            return None;
        }
        for &(pending, ip_mask, source) in &candidates {
            if pending && (self.ip & ip_mask) == 0 {
                return Some((source, false));
            }
        }

        None
    }

    /// Enters an interrupt handler (hardware `LCALL` taking 2 machine cycles).
    fn take_interrupt(&mut self, bus: &mut impl Bus, source: InterruptSource, high_priority: bool) {
        match source {
            InterruptSource::Ext0 => {
                if (self.tcon & tcon::IT0) != 0 {
                    self.tcon &= !tcon::IE0;
                }
            }
            InterruptSource::Timer0 => {
                self.tcon &= !tcon::TF0;
            }
            InterruptSource::Ext1 => {
                if (self.tcon & tcon::IT1) != 0 {
                    self.tcon &= !tcon::IE1;
                }
            }
            InterruptSource::Timer1 => {
                self.tcon &= !tcon::TF1;
            }
            InterruptSource::Serial | InterruptSource::Timer2 => {
                // RI/TI and TF2/EXF2 are cleared by software in the ISR.
            }
        }

        if high_priority {
            self.in_high_int = true;
        } else {
            self.in_low_int = true;
        }

        self.push16(self.pc);
        self.pc = source.vector();
        self.advance_cycles(bus, 2);
    }

    /// Advances the machine cycle counter, external interrupt latches, and all timers by `count`
    /// machine cycles.
    #[inline(always)]
    fn advance_cycles(&mut self, bus: &mut impl Bus, count: u32) {
        if bus.pins_unused() && !self.model.has_timer2() {
            self.advance_unused_pins(count);
        } else {
            self.advance_pins(bus, count);
        }
        if self.model == Model::Ds5002 {
            self.ds5002_watchdog();
        }
    }

    /// [`Cpu::advance_cycles`] when every pin it looks at stays high.
    #[inline(always)]
    fn advance_unused_pins(&mut self, count: u32) {
        self.cycles += u64::from(count);
        (self.prev_int0, self.prev_int1) = (false, false);
        (self.prev_t0, self.prev_t1) = (true, true);
        // A level-triggered interrupt input that is high takes its request back.
        if self.tcon & tcon::IT0 == 0 {
            self.tcon &= !tcon::IE0;
        }
        if self.tcon & tcon::IT1 == 0 {
            self.tcon &= !tcon::IE1;
        }
        if self.tcon & (tcon::TR0 | tcon::TR1) != 0 || self.tmod & tmod::M0_MASK == 3 {
            for _ in 0..count {
                self.tick_timers_0_1(false, false, false, false);
            }
        }
    }

    /// [`Cpu::advance_cycles`], looking at every pin in each machine cycle.
    fn advance_pins(&mut self, bus: &mut impl Bus, count: u32) {
        for _ in 0..count {
            let at = self.cycles;
            self.cycles += 1;

            // Sample external interrupt pins.
            let int0_low = bus.int0(at);
            if (self.tcon & tcon::IT0) != 0 {
                if !self.prev_int0 && int0_low {
                    self.tcon |= tcon::IE0;
                }
            } else if int0_low {
                self.tcon |= tcon::IE0;
            } else {
                self.tcon &= !tcon::IE0;
            }
            self.prev_int0 = int0_low;

            let int1_low = bus.int1(at);
            if (self.tcon & tcon::IT1) != 0 {
                if !self.prev_int1 && int1_low {
                    self.tcon |= tcon::IE1;
                }
            } else if int1_low {
                self.tcon |= tcon::IE1;
            } else {
                self.tcon &= !tcon::IE1;
            }
            self.prev_int1 = int1_low;

            // Sample counter input pins T0 and T1.
            let t0_high = bus.t0(at);
            let t0_fall = self.prev_t0 && !t0_high;
            self.prev_t0 = t0_high;

            let t1_high = bus.t1(at);
            let t1_fall = self.prev_t1 && !t1_high;
            self.prev_t1 = t1_high;

            self.tick_timers_0_1(int0_low, int1_low, t0_fall, t1_fall);

            if self.model.has_timer2() {
                let t2_high = bus.t2(at);
                let t2_fall = self.prev_t2 && !t2_high;
                self.prev_t2 = t2_high;

                let t2ex_high = bus.t2ex(at);
                let t2ex_fall = self.prev_t2ex && !t2ex_high;
                self.prev_t2ex = t2ex_high;

                self.tick_timer2(t2_fall, t2ex_fall);
            }
        }
    }

    /// Advances Timers 0 and 1 by one machine cycle.
    fn tick_timers_0_1(&mut self, int0_low: bool, int1_low: bool, t0_fall: bool, t1_fall: bool) {
        let mode0 = self.tmod & tmod::M0_MASK;
        let mode1 = (self.tmod & tmod::M1_MASK) >> 4;

        // Timer 0
        let t0_gate_ok = (self.tmod & tmod::GATE0) == 0 || !int0_low;
        let t0_run = (self.tcon & tcon::TR0) != 0 && t0_gate_ok;
        let t0_tick = if (self.tmod & tmod::CT0) != 0 { t0_fall } else { true };

        if t0_run && t0_tick {
            match mode0 {
                0 => {
                    // Mode 0: 13-bit timer (TL0[4:0] + TH0[7:0]).
                    let lo = (self.tl0 & 0x1F) + 1;
                    if lo >= 0x20 {
                        self.tl0 &= 0xE0;
                        let (hi, overflow) = self.th0.overflowing_add(1);
                        self.th0 = hi;
                        if overflow {
                            self.tcon |= tcon::TF0;
                        }
                    } else {
                        self.tl0 = (self.tl0 & 0xE0) | lo;
                    }
                }
                1 => {
                    // Mode 1: 16-bit timer.
                    let (lo, carry) = self.tl0.overflowing_add(1);
                    self.tl0 = lo;
                    if carry {
                        let (hi, overflow) = self.th0.overflowing_add(1);
                        self.th0 = hi;
                        if overflow {
                            self.tcon |= tcon::TF0;
                        }
                    }
                }
                2 => {
                    // Mode 2: 8-bit auto-reload from TH0.
                    let (lo, overflow) = self.tl0.overflowing_add(1);
                    if overflow {
                        self.tl0 = self.th0;
                        self.tcon |= tcon::TF0;
                    } else {
                        self.tl0 = lo;
                    }
                }
                _ => {
                    // Mode 3: TL0 is an independent 8-bit timer/counter using TR0/TF0.
                    let (lo, overflow) = self.tl0.overflowing_add(1);
                    self.tl0 = lo;
                    if overflow {
                        self.tcon |= tcon::TF0;
                    }
                }
            }
        }

        // In Timer 0 Mode 3, TH0 is an independent 8-bit timer clocked by internal machine cycles
        // under TR1 control, setting TF1 on overflow.
        if mode0 == 3 && (self.tcon & tcon::TR1) != 0 {
            let (hi, overflow) = self.th0.overflowing_add(1);
            self.th0 = hi;
            if overflow {
                self.tcon |= tcon::TF1;
            }
        }

        // Timer 1
        // When Timer 0 is in Mode 3, Timer 1's TR1/TF1 are owned by TH0; Timer 1 still runs
        // freely in modes 0..2 (e.g. as a baud-rate generator) without setting TF1.
        let t1_hijacked = mode0 == 3;
        let t1_gate_ok = (self.tmod & tmod::GATE1) == 0 || !int1_low;
        let t1_run = if t1_hijacked {
            mode1 != 3
        } else {
            (self.tcon & tcon::TR1) != 0 && t1_gate_ok && mode1 != 3
        };
        let t1_tick = if (self.tmod & tmod::CT1) != 0 { t1_fall } else { true };

        if t1_run && t1_tick {
            let mut overflowed = false;
            match mode1 {
                0 => {
                    let lo = (self.tl1 & 0x1F) + 1;
                    if lo >= 0x20 {
                        self.tl1 &= 0xE0;
                        let (hi, overflow) = self.th1.overflowing_add(1);
                        self.th1 = hi;
                        overflowed = overflow;
                    } else {
                        self.tl1 = (self.tl1 & 0xE0) | lo;
                    }
                }
                1 => {
                    let (lo, carry) = self.tl1.overflowing_add(1);
                    self.tl1 = lo;
                    if carry {
                        let (hi, overflow) = self.th1.overflowing_add(1);
                        self.th1 = hi;
                        overflowed = overflow;
                    }
                }
                2 => {
                    let (lo, overflow) = self.tl1.overflowing_add(1);
                    if overflow {
                        self.tl1 = self.th1;
                        overflowed = true;
                    } else {
                        self.tl1 = lo;
                    }
                }
                _ => {}
            }
            if overflowed && !t1_hijacked {
                self.tcon |= tcon::TF1;
            }
        }
    }

    /// Advances 8052 Timer 2 by one machine cycle.
    fn tick_timer2(&mut self, t2_fall: bool, t2ex_fall: bool) {
        let baud_mode = (self.t2con & (t2con::RCLK | t2con::TCLK)) != 0;
        let capture_mode = !baud_mode && (self.t2con & t2con::CPRL2) != 0;
        let reload_mode = !baud_mode && !capture_mode;

        if t2ex_fall && (self.t2con & t2con::EXEN2) != 0 {
            self.t2con |= t2con::EXF2;
            if capture_mode {
                self.rcap2l = self.tl2;
                self.rcap2h = self.th2;
            } else if reload_mode {
                self.tl2 = self.rcap2l;
                self.th2 = self.rcap2h;
            }
        }

        if (self.t2con & t2con::TR2) == 0 {
            return;
        }

        let ticks: u32 = if (self.t2con & t2con::CT2) != 0 {
            u32::from(t2_fall)
        } else if baud_mode {
            // In baud-rate generator mode, Timer 2 clocks at f_osc / 2 (6 ticks per machine cycle).
            6
        } else {
            1
        };

        for _ in 0..ticks {
            let (lo, carry) = self.tl2.overflowing_add(1);
            self.tl2 = lo;
            if carry {
                let (hi, overflow) = self.th2.overflowing_add(1);
                self.th2 = hi;
                if overflow {
                    if baud_mode {
                        self.tl2 = self.rcap2l;
                        self.th2 = self.rcap2h;
                    } else if reload_mode {
                        self.tl2 = self.rcap2l;
                        self.th2 = self.rcap2h;
                        self.t2con |= t2con::TF2;
                    } else {
                        self.t2con |= t2con::TF2;
                    }
                }
            }
        }
    }
}
