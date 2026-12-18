//! Mitsubishi M37710 / M37702 (MELPS 7700) 16-bit microcontroller core.
//!
//! Target arcade boards: Namco NA-1 (`C69` = M37710) and Namco NB-1 (`C75` = M37702).
//!
//! Features:
//! - Dual 16-bit accumulators (`A`, `B`), 16-bit index registers (`X`, `Y`), 16-bit stack pointer
//!   (`S`), 16-bit Direct Page Register (`DPR`), 8-bit Data Bank (`DT`) and Program Bank (`PG`)
//!   registers, 8-bit status flags (`P`: `N V M X D I Z C`), and 3-bit Interrupt Priority Level
//!   (`IPL`);
//! - Full M37710 / M37702 instruction set: 65816-derived base matrix with 8/16-bit `M`/`X`
//!   sizing, `0x42` accumulator-B prefix, `0x89` extended math/control prefix (`MPY`, `MPYS`,
//!   `DIV`, `DIVS`, `EXTS`, `EXTZ`, `LDT`, `RLA`, `XAB`), direct/absolute bit ops (`SEB`, `CLB`,
//!   `BBS`, `BBC`), `LDM`, `CLM`/`SEM`, `CLP`/`SEP`, `PSH`/`PUL`, `MVP`/`MVN`, `JML`/`JSL`/`RTL`,
//!   5-byte `BRK`/`RTI` stack frame, `WIT` with O(1) fast-forward, and `STP`;
//! - Internal SFR area (`0x000000..=0x00007F`): Parallel I/O ports `P0..P8` with direction
//!   registers, 8-channel 8/10-bit ADC (`ADCON0/1`, `AD0..AD7`), UART0/UART1 stubs, 8 hardware
//!   timers (`TA0..TA4`, `TB0..TB2`) with reload, prescalers (`f/1`, `f/8`, `f/32`, `f/64`),
//!   one-shot/periodic modes, deferred cycle accumulation, and 16 Interrupt Control Registers
//!   (`0x0070..=0x007F`) mapped to exact vectors (`0x00FFD6..=0x00FFFF`);
//! - 2 KiB internal RAM (`0x000080..=0x00087F`) with external bus pass-through for ROM/RAM
//!   (including optional internal ROM window `0x00C000..=0x00FFFF`);
//! - Fast-by-default [`Bus`] trait with optional `dyn-bus` feature, `#![forbid(unsafe_code)]`,
//!   and `forge-state` serialization (`M377` v1).
//!
//! Sources (facts only): *Mitsubishi 7700 Series Software Manual* and *M37710 / M37702 Group
//! User's Manual*.

#![forbid(unsafe_code)]

mod execute;
pub mod sfr;
mod spin;
mod state;

use sfr::{NO_TIMER_EVENT, SfrState};

/// Size of the internal RAM on M37710 / M37702 (`0x000080..=0x00087F` = 2 KiB).
pub const INTERNAL_RAM_SIZE: usize = 0x0800;

/// Base address of internal RAM in Bank 0.
pub const INTERNAL_RAM_START: u32 = 0x0000_0080;

/// Inclusive end address of internal RAM in Bank 0.
pub const INTERNAL_RAM_END: u32 = INTERNAL_RAM_START + (INTERNAL_RAM_SIZE as u32) - 1;

/// Processor status flag bit positions in [`M37710::p`].
pub mod flag {
    /// Bit 0 (`0x01`): Carry.
    pub const C: u8 = 0x01;
    /// Bit 1 (`0x02`): Zero.
    pub const Z: u8 = 0x02;
    /// Bit 2 (`0x04`): Interrupt disable (`1` = maskable interrupts disabled).
    pub const I: u8 = 0x04;
    /// Bit 3 (`0x08`): Decimal (BCD) mode for `ADC`/`SBC`.
    pub const D: u8 = 0x08;
    /// Bit 4 (`0x10`): Index register width (`0` = 16-bit `X`/`Y`, `1` = 8-bit `X`/`Y`).
    pub const X: u8 = 0x10;
    /// Bit 5 (`0x20`): Data/accumulator width (`0` = 16-bit `A`/`B`/mem, `1` = 8-bit).
    pub const M: u8 = 0x20;
    /// Bit 6 (`0x40`): Signed overflow.
    pub const V: u8 = 0x40;
    /// Bit 7 (`0x80`): Negative.
    pub const N: u8 = 0x80;
}

/// Bank 0 hardware interrupt and exception vector addresses (`0x00FFD6..=0x00FFFF`).
pub mod vector {
    /// A/D converter conversion complete vector (`0xFFD6`).
    pub const AD: u16 = 0xFFD6;
    /// UART1 transmit vector (`0xFFD8`).
    pub const UART1_TX: u16 = 0xFFD8;
    /// UART1 receive vector (`0xFFDA`).
    pub const UART1_RX: u16 = 0xFFDA;
    /// UART0 transmit vector (`0xFFDC`).
    pub const UART0_TX: u16 = 0xFFDC;
    /// UART0 receive vector (`0xFFDE`).
    pub const UART0_RX: u16 = 0xFFDE;
    /// Timer B2 vector (`0xFFE0`).
    pub const TIMER_B2: u16 = 0xFFE0;
    /// Timer B1 vector (`0xFFE2`).
    pub const TIMER_B1: u16 = 0xFFE2;
    /// Timer B0 vector (`0xFFE4`).
    pub const TIMER_B0: u16 = 0xFFE4;
    /// Timer A4 vector (`0xFFE6`).
    pub const TIMER_A4: u16 = 0xFFE6;
    /// Timer A3 vector (`0xFFE8`).
    pub const TIMER_A3: u16 = 0xFFE8;
    /// Timer A2 vector (`0xFFEA`).
    pub const TIMER_A2: u16 = 0xFFEA;
    /// Timer A1 vector (`0xFFEC`).
    pub const TIMER_A1: u16 = 0xFFEC;
    /// Timer A0 vector (`0xFFEE`).
    pub const TIMER_A0: u16 = 0xFFEE;
    /// External `INT2` pin vector (`0xFFF0`).
    pub const INT2: u16 = 0xFFF0;
    /// External `INT1` pin vector (`0xFFF2`).
    pub const INT1: u16 = 0xFFF2;
    /// External `INT0` pin vector (`0xFFF4`).
    pub const INT0: u16 = 0xFFF4;
    /// Watchdog timer vector (`0xFFF6`).
    pub const WDT: u16 = 0xFFF6;
    /// DBC / reserved non-maskable vector (`0xFFF8`).
    pub const DBC: u16 = 0xFFF8;
    /// `BRK` software interrupt vector (`0xFFFA`).
    pub const BRK: u16 = 0xFFFA;
    /// Divide-by-zero trap vector (`0xFFFC`).
    pub const ZERO_DIV: u16 = 0xFFFC;
    /// Hardware reset vector (`0xFFFE`).
    pub const RESET: u16 = 0xFFFE;
}

/// Internal SFR byte offsets within Bank 0 (`0x000000..=0x00007F`).
pub mod sfr_addr {
    /// Port P0 register (`0x02`).
    pub const P0: u8 = 0x02;
    /// Port P1 register (`0x03`).
    pub const P1: u8 = 0x03;
    /// Port P0 direction register (`0x04`).
    pub const P0D: u8 = 0x04;
    /// Port P1 direction register (`0x05`).
    pub const P1D: u8 = 0x05;
    /// Port P2 register (`0x06`).
    pub const P2: u8 = 0x06;
    /// Port P3 register (`0x07`).
    pub const P3: u8 = 0x07;
    /// Port P2 direction register (`0x08`).
    pub const P2D: u8 = 0x08;
    /// Port P3 direction register (`0x09`).
    pub const P3D: u8 = 0x09;
    /// Port P4 register (`0x0A`).
    pub const P4: u8 = 0x0A;
    /// Port P5 register (`0x0B`).
    pub const P5: u8 = 0x0B;
    /// Port P4 direction register (`0x0C`).
    pub const P4D: u8 = 0x0C;
    /// Port P5 direction register (`0x0D`).
    pub const P5D: u8 = 0x0D;
    /// Port P6 register (`0x0E`).
    pub const P6: u8 = 0x0E;
    /// Port P7 register (`0x0F`).
    pub const P7: u8 = 0x0F;
    /// Port P6 direction register (`0x10`).
    pub const P6D: u8 = 0x10;
    /// Port P7 direction register (`0x11`).
    pub const P7D: u8 = 0x11;
    /// Port P8 register (`0x12`).
    pub const P8: u8 = 0x12;
    /// Port P8 direction register (`0x14`).
    pub const P8D: u8 = 0x14;
    /// A/D control register 0 (`0x1E`).
    pub const ADCON0: u8 = 0x1E;
    /// A/D control register 1 (`0x1F`).
    pub const ADCON1: u8 = 0x1F;
    /// A/D conversion result 0 base (`0x20`, 8 x 16-bit LE through `0x2F`).
    pub const AD0: u8 = 0x20;
    /// UART0 mode register base (`0x30..=0x37`).
    pub const UART0_BASE: u8 = 0x30;
    /// UART1 mode register base (`0x38..=0x3F`).
    pub const UART1_BASE: u8 = 0x38;
    /// Timer A/B count start flag (`0x40`).
    pub const TABSR: u8 = 0x40;
    /// One-shot start flag (`0x42`).
    pub const ONSF: u8 = 0x42;
    /// Up-down flag (`0x44`).
    pub const UDF: u8 = 0x44;
    /// Timer A0 reload/counter base (`0x46`, 8 x 16-bit LE through `0x55`).
    pub const TA0: u8 = 0x46;
    /// Timer A0 mode register base (`0x56..=0x5D` for `TA0MR..TB2MR`).
    pub const TA0MR: u8 = 0x56;
    /// Processor mode register 0 (`0x5E`).
    pub const PM0: u8 = 0x5E;
    /// Processor mode register 1 (`0x5F`).
    pub const PM1: u8 = 0x5F;
    /// Watchdog timer register (`0x60`).
    pub const WDT: u8 = 0x60;
    /// Watchdog timer frequency select (`0x61`).
    pub const WDCF: u8 = 0x61;
    /// Interrupt Control Register base (`0x70..=0x7F`: `ADIC` .. `INT2IC`).
    pub const ICR_BASE: u8 = 0x70;
}

/// Mitsubishi 7700 hardware variant.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Variant {
    /// Mitsubishi M37710 (e.g. Namco NA-1 `C69`).
    #[default]
    M37710,
    /// Mitsubishi M37702 (e.g. Namco NB-1 `C75`).
    M37702,
}

impl Variant {
    /// Returns the inclusive end address of internal RAM in Bank 0 for this variant.
    ///
    /// - `M37702` (512 bytes): `0x000080..=0x00027F`
    /// - `M37710` (2 KiB): `0x000080..=0x00087F`
    #[inline]
    #[must_use]
    pub const fn internal_ram_end(self) -> u32 {
        match self {
            Self::M37702 => INTERNAL_RAM_START + 0x0200 - 1,
            Self::M37710 => INTERNAL_RAM_END,
        }
    }
}

/// Maskable hardware interrupt sources mapped to ICRs `0x0070..=0x007F` and vectors
/// `0x00FFD6..=0x00FFF4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum IrqSource {
    /// A/D converter (`0x0070`, vector `0xFFD6`).
    Adc = 0,
    /// UART0 transmit (`0x0071`, vector `0xFFDC`).
    Uart0Tx = 1,
    /// UART0 receive (`0x0072`, vector `0xFFDE`).
    Uart0Rx = 2,
    /// UART1 transmit (`0x0073`, vector `0xFFD8`).
    Uart1Tx = 3,
    /// UART1 receive (`0x0074`, vector `0xFFDA`).
    Uart1Rx = 4,
    /// Timer A0 (`0x0075`, vector `0xFFEE`).
    TimerA0 = 5,
    /// Timer A1 (`0x0076`, vector `0xFFEC`).
    TimerA1 = 6,
    /// Timer A2 (`0x0077`, vector `0xFFEA`).
    TimerA2 = 7,
    /// Timer A3 (`0x0078`, vector `0xFFE8`).
    TimerA3 = 8,
    /// Timer A4 (`0x0079`, vector `0xFFE6`).
    TimerA4 = 9,
    /// Timer B0 (`0x007A`, vector `0xFFE4`).
    TimerB0 = 10,
    /// Timer B1 (`0x007B`, vector `0xFFE2`).
    TimerB1 = 11,
    /// Timer B2 (`0x007C`, vector `0xFFE0`).
    TimerB2 = 12,
    /// External `INT0` pin (`0x007D`, vector `0xFFF4`).
    Int0 = 13,
    /// External `INT1` pin (`0x007E`, vector `0xFFF2`).
    Int1 = 14,
    /// External `INT2` pin (`0x007F`, vector `0xFFF0`).
    Int2 = 15,
}

impl IrqSource {
    /// Returns the index (`0..=15`) into the ICR table (`0x0070 + idx`).
    #[inline]
    #[must_use]
    pub const fn icr_index(self) -> usize {
        self as usize
    }

    /// Returns the Bank 0 SFR address (`0x70..=0x7F`) of this source's Interrupt Control Register.
    #[inline]
    #[must_use]
    pub const fn icr_addr(self) -> u8 {
        0x70 + (self as u8)
    }

    /// Returns the Bank 0 vector address (`0xFFD6..=0xFFF4`) for this interrupt source.
    #[inline]
    #[must_use]
    pub const fn vector(self) -> u16 {
        sfr::icr_index_to_vector(self as usize)
    }
}

/// External memory, parallel port, and ADC bus interface for [`M37710`].
pub trait Bus {
    /// Reads one byte from the 24-bit external address space (`0x000000..=0xFFFFFF`).
    fn read_u8(&mut self, addr: u32) -> u8;

    /// Writes one byte to the 24-bit external address space (`0x000000..=0xFFFFFF`).
    fn write_u8(&mut self, addr: u32, val: u8);

    /// Samples external input pins on parallel port `port` (`0..=8` for `P0..=P8`).
    ///
    /// Bits configured as outputs in the port direction register return the output latch; input
    /// bits sample this method. Defaults to `0xFF`.
    fn read_port(&mut self, _port: u8) -> u8 {
        0xFF
    }

    /// Receives output pin states written to parallel port `port` (`0..=8` for `P0..=P8`).
    fn write_port(&mut self, _port: u8, _val: u8) {}

    /// Samples analog input channel `channel` (`0..=7` for `AN0..=AN7`), returning an unsigned
    /// 10-bit value (`0..=1023`). Defaults to `0`.
    fn read_adc(&mut self, _channel: u8) -> u16 {
        0
    }

    /// True if reading or fetching external `addr` has no side effect and gives the same value
    /// until this CPU writes it or its run ends: plain ROM, and RAM that nothing else writes
    /// while this CPU runs. A board that answers `true` for any address also promises that its
    /// interrupt inputs change only between runs. It lets [`M37710::run`] pass wait loops at
    /// once; `false` (the default) keeps every instruction stepped.
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }
}

/// Allows `&mut dyn Bus` dispatch when the `dyn-bus` feature is enabled.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_u8(&mut self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8) {
        (**self).write_u8(addr, val)
    }

    #[inline(always)]
    fn read_port(&mut self, port: u8) -> u8 {
        (**self).read_port(port)
    }

    #[inline(always)]
    fn write_port(&mut self, port: u8, val: u8) {
        (**self).write_port(port, val)
    }

    #[inline(always)]
    fn read_adc(&mut self, channel: u8) -> u16 {
        (**self).read_adc(channel)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }
}

/// Alias for [`M37710`].
pub type Cpu = M37710;

/// Mitsubishi M37710 / M37702 16-bit microcontroller state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct M37710 {
    /// Primary 16-bit accumulator (`A`).
    pub a: u16,
    /// Secondary 16-bit accumulator (`B`, selected via `0x42` prefix).
    pub b: u16,
    /// 16-bit index register `X`.
    pub x: u16,
    /// 16-bit index register `Y`.
    pub y: u16,
    /// 16-bit stack pointer `S` (Bank 0).
    pub s: u16,
    /// 16-bit Direct Page Register (`DPR`, Bank 0).
    pub dpr: u16,
    /// 8-bit Data Bank Register (`DT`).
    pub dt: u8,
    /// 8-bit Program Bank Register (`PG`).
    pub pg: u8,
    /// 16-bit Program Counter (`PC`).
    pub pc: u16,
    /// Lower byte of Processor Status Register (`N V M X D I Z C`).
    pub p: u8,
    /// 3-bit Interrupt Priority Level (`IPL`, `0..=7`, upper byte of PSW).
    pub ipl: u8,
    pub(crate) variant: Variant,
    pub(crate) cycles: u64,
    pub(crate) waiting: bool,
    pub(crate) stopped: bool,
    pub(crate) internal_ram_enabled: bool,
    pub(crate) internal_ram: [u8; INTERNAL_RAM_SIZE],
    pub(crate) sfr: SfrState,
    /// Loops found not to be waits (`spin.rs`).
    spin: spin::SpinCache,
}

impl Default for M37710 {
    fn default() -> Self {
        Self::new(Variant::M37710)
    }
}

impl M37710 {
    /// Creates a newly initialized M37710 / M37702 CPU.
    ///
    /// Call [`M37710::reset`] with a [`Bus`] to load the reset vector from `0x00FFFE..=0x00FFFF`.
    #[must_use]
    pub fn new(variant: Variant) -> Self {
        Self {
            a: 0,
            b: 0,
            x: 0,
            y: 0,
            s: 0x01FF,
            dpr: 0,
            dt: 0,
            pg: 0,
            pc: 0,
            p: flag::I,
            ipl: 0,
            variant,
            cycles: 0,
            waiting: false,
            stopped: false,
            internal_ram_enabled: true,
            internal_ram: [0; INTERNAL_RAM_SIZE],
            sfr: SfrState::new(),
            spin: spin::SpinCache::NONE,
        }
    }

    /// Resets CPU registers, internal SFRs, and power state without touching external memory.
    pub fn reset_state(&mut self) {
        self.a = 0;
        self.b = 0;
        self.x = 0;
        self.y = 0;
        self.s = 0x01FF;
        self.dpr = 0;
        self.dt = 0;
        self.pg = 0;
        self.pc = 0;
        self.p = flag::I;
        self.ipl = 0;
        self.waiting = false;
        self.stopped = false;
        self.sfr = SfrState::new();
    }

    /// Performs a hardware reset, resetting registers and SFRs and loading `PC` from `0x00FFFE`.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        self.reset_state();
        let lo = self.read_mem(bus, u32::from(vector::RESET));
        let hi = self.read_mem(bus, u32::from(vector::RESET.wrapping_add(1)));
        self.pc = u16::from_le_bytes([lo, hi]);
    }

    /// Returns the configured [`Variant`].
    #[must_use]
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    /// Returns total CPU cycles executed since creation.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Returns `true` if the CPU is currently in `WIT` wait-for-interrupt state.
    #[must_use]
    pub const fn is_waiting(&self) -> bool {
        self.waiting
    }

    /// Returns `true` if the CPU is currently halted in `STP` stop state.
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        self.stopped
    }

    /// Enables or disables internal 2 KiB RAM mapping at `0x000080..=0x00087F` (enabled by
    /// default).
    pub fn set_internal_ram_enabled(&mut self, enabled: bool) {
        self.internal_ram_enabled = enabled;
    }

    /// Returns a shared reference to the 2 KiB internal RAM (`0x000080..=0x00087F`).
    #[must_use]
    pub const fn internal_ram(&self) -> &[u8; INTERNAL_RAM_SIZE] {
        &self.internal_ram
    }

    /// Returns a mutable reference to the 2 KiB internal RAM (`0x000080..=0x00087F`).
    pub fn internal_ram_mut(&mut self) -> &mut [u8; INTERNAL_RAM_SIZE] {
        &mut self.internal_ram
    }

    /// Returns a shared reference to the internal SFR peripheral block.
    #[must_use]
    pub const fn sfr(&self) -> &SfrState {
        &self.sfr
    }

    /// Returns a mutable reference to the internal SFR peripheral block.
    pub fn sfr_mut(&mut self) -> &mut SfrState {
        &mut self.sfr
    }

    /// Asserts a maskable interrupt request (`IR` bit 3) for `source` in its ICR.
    pub fn assert_irq(&mut self, source: IrqSource) {
        self.sfr.assert_irq(source);
    }

    /// Clears a maskable interrupt request (`IR` bit 3) for `source` in its ICR.
    pub fn clear_irq(&mut self, source: IrqSource) {
        self.sfr.clear_irq(source);
    }

    /// Reads one byte from the unified 24-bit address space (internal SFRs `0x000000..=0x00007F`,
    /// internal RAM `0x000080..=0x00087F`, and external [`Bus`] for all other addresses).
    #[inline(always)]
    pub fn read_mem(&mut self, bus: &mut impl Bus, addr: u32) -> u8 {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0000_0080 {
            return self.sfr.read(bus, a as u8);
        }
        if self.internal_ram_enabled && a <= self.variant.internal_ram_end() {
            return self.internal_ram[(a - INTERNAL_RAM_START) as usize];
        }
        bus.read_u8(a)
    }

    /// Writes one byte to the unified 24-bit address space (internal SFRs `0x000000..=0x00007F`,
    /// internal RAM `0x000080..=0x00087F`, and external [`Bus`] for all other addresses).
    #[inline(always)]
    pub fn write_mem(&mut self, bus: &mut impl Bus, addr: u32, val: u8) {
        let a = addr & 0x00FF_FFFF;
        if a < 0x0000_0080 {
            self.sfr.write(bus, a as u8, val);
            return;
        }
        if self.internal_ram_enabled && a <= self.variant.internal_ram_end() {
            self.internal_ram[(a - INTERNAL_RAM_START) as usize] = val;
            return;
        }
        bus.write_u8(a, val);
    }

    /// Executes a single instruction (or services a pending interrupt / idles in `WIT`/`STP`)
    /// and returns the number of cycles consumed.
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut dyn_bus: &mut dyn Bus = bus;
            self.step_body(&mut dyn_bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body(&mut self, bus: &mut impl Bus) -> u32 {
        if self.stopped {
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }
        if let Some(irq_cyc) = self.service_pending_irq(bus) {
            self.cycles = self.cycles.wrapping_add(u64::from(irq_cyc));
            self.sfr.add_cycles(irq_cyc);
            return irq_cyc;
        }
        if self.waiting {
            self.cycles = self.cycles.wrapping_add(1);
            self.sfr.add_cycles(1);
            return 1;
        }
        let cyc = self.execute_one(bus);
        self.cycles = self.cycles.wrapping_add(u64::from(cyc));
        self.sfr.add_cycles(cyc);
        cyc
    }

    /// Runs the CPU for at least `cycles` cycles (with O(1) `WIT` fast-forwarding across idle
    /// spans) and returns the exact number of cycles actually executed.
    pub fn run(&mut self, bus: &mut impl Bus, cycles: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut dyn_bus: &mut dyn Bus = bus;
            self.run_body(&mut dyn_bus, cycles)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, cycles)
    }

    #[inline(never)]
    fn run_body(&mut self, bus: &mut impl Bus, cycles: u32) -> u32 {
        let mut executed = 0u32;
        while executed < cycles {
            if self.stopped {
                let rem = cycles - executed;
                self.cycles = self.cycles.wrapping_add(u64::from(rem));
                return cycles;
            }
            if let Some(irq_cyc) = self.service_pending_irq(bus) {
                executed = executed.saturating_add(irq_cyc);
                self.cycles = self.cycles.wrapping_add(u64::from(irq_cyc));
                self.sfr.add_cycles(irq_cyc);
                continue;
            }
            if self.waiting {
                let rem = cycles - executed;
                let to_timer = self.sfr.cycles_to_next_timer();
                let skip = if to_timer == NO_TIMER_EVENT { rem } else { rem.min(to_timer.max(1)) };
                executed = executed.saturating_add(skip);
                self.cycles = self.cycles.wrapping_add(u64::from(skip));
                self.sfr.add_cycles(skip);
                continue;
            }
            let pc = self.pc;
            let cyc = self.execute_one(bus);
            executed = executed.saturating_add(cyc);
            self.cycles = self.cycles.wrapping_add(u64::from(cyc));
            self.sfr.add_cycles(cyc);
            if executed < cycles && self.branched_back(pc) {
                executed += self.spin(bus, cycles - executed);
            }
        }
        executed
    }
}

#[cfg(test)]
mod tests {
    use forge_state::{StateIo, Stateful};

    use super::*;

    struct TestBus {
        mem: Vec<u8>,
        ports_in: [u8; 9],
        ports_out: [u8; 9],
        adc: [u16; 8],
    }

    impl TestBus {
        fn new() -> Self {
            Self {
                mem: vec![0; 0x3_0000], // 192 KiB (Banks 0, 1, 2)
                ports_in: [0xFF; 9],
                ports_out: [0; 9],
                adc: [0; 8],
            }
        }

        fn load(&mut self, addr: u32, code: &[u8]) {
            let start = addr as usize;
            self.mem[start..start + code.len()].copy_from_slice(code);
        }

        fn set_vector(&mut self, vec_addr: u16, target: u16) {
            let [lo, hi] = target.to_le_bytes();
            self.mem[usize::from(vec_addr)] = lo;
            self.mem[usize::from(vec_addr.wrapping_add(1))] = hi;
        }
    }

    impl Bus for TestBus {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.mem[(addr as usize) % self.mem.len()]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            let len = self.mem.len();
            self.mem[(addr as usize) % len] = val;
        }

        fn read_port(&mut self, port: u8) -> u8 {
            self.ports_in[usize::from(port).min(8)]
        }

        fn write_port(&mut self, port: u8, val: u8) {
            self.ports_out[usize::from(port).min(8)] = val;
        }

        fn read_adc(&mut self, channel: u8) -> u16 {
            self.adc[usize::from(channel & 7)]
        }
    }

    #[test]
    fn reset_and_a_b_prefix_operations() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        // Program in 16-bit mode (M=0, X=0 after reset):
        //   LDA #$1234        (A9 34 12)
        //   LDB #$0010        (42 A9 10 00)
        //   CLC               (18)
        //   ADC B, #$0025     (42 69 25 00) -> B = 0x0035
        //   STB $0100         (42 8D 00 01) -> internal RAM[0x0100] = 0x0035
        //   PHB               (42 48)
        //   XAB               (42 28)       -> A = 0x0035, B = 0x1234
        //   ASL B             (42 0A)       -> B = 0x2468
        //   PLB               (42 68)       -> B = 0x0035
        //   RLA #4            (02 04)       -> A = 0x0350
        bus.load(
            0x8000,
            &[
                0xA9, 0x34, 0x12, // LDA #$1234
                0x42, 0xA9, 0x10, 0x00, // LDB #$0010
                0x18, // CLC
                0x42, 0x69, 0x25, 0x00, // ADC B, #$0025
                0x42, 0x8D, 0x00, 0x01, // STB $0100
                0x42, 0x48, // PHB
                0x42, 0x28, // XAB
                0x42, 0x0A, // ASL B
                0x42, 0x68, // PLB
                0x02, 0x04, // RLA #4
            ],
        );

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);
        assert_eq!(cpu.pc, 0x8000);

        for _ in 0..10 {
            cpu.step(&mut bus);
        }

        assert_eq!(cpu.a, 0x0350);
        assert_eq!(cpu.b, 0x0035);
        assert_eq!(cpu.read_mem(&mut bus, 0x0100), 0x35);
        assert_eq!(cpu.read_mem(&mut bus, 0x0101), 0x00);
    }

    #[test]
    fn eight_bit_and_sixteen_bit_m_x_modes_and_bcd() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        bus.load(
            0x8000,
            &[
                0xA9,
                0x34,
                0x12, // LDA #$1234 (M=0)
                0xA2,
                0x78,
                0x56, // LDX #$5678 (X=0)
                0xF8, // SEM (M=1, 8-bit A/mem)
                0xA9,
                0x99, // LDA #$99 -> A must be 0x1299 (high byte preserved!)
                0xE2,
                flag::X, // SEP #$10 (X=1): Mitsubishi 7700 preserves XH (0x5678 stays 0x5678)
                0xE2,
                flag::D, // SEP #$08 (D=1, BCD)
                0x18,    // CLC
                0x69,
                0x01, // ADC #$01 (BCD: 0x99 + 0x01 = 0x00, C=1)
                0xC2,
                flag::D | flag::M | flag::X, // CLP #$38 (binary, 16-bit M/X)
                0x38,                        // SEC
                0xE9,
                0x00,
                0x02, // SBC #$0200 -> 0x1200 - 0x0200 = 0x1000
            ],
        );

        let mut cpu = M37710::new(Variant::M37702);
        cpu.reset(&mut bus);
        for _ in 0..11 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.a, 0x1000);
        assert_eq!(cpu.x, 0x5678);
        assert_ne!(cpu.p & flag::C, 0);
    }

    #[test]
    fn hardware_mpy_mpys_div_divs_exts_extz_ldt_and_zero_div() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        bus.set_vector(vector::ZERO_DIV, 0x9000);
        bus.load(
            0x8000,
            &[
                // 16-bit unsigned MPY: 0x1000 * 0x0020 = 0x0002_0000 -> B=0x0002, A=0x0000
                0xA9, 0x00, 0x10, // LDA #$1000
                0x89, 0x09, 0x20, 0x00, // MPY #$0020
                // 16-bit unsigned DIV: (0x0002_0000) / 0x0003 = 0xAAAA rem 2
                0x89, 0x29, 0x03, 0x00, // DIV #$0003
                // Signed MPYS: -10 (0xFFF6) * 7 = -70 (0xFFFF_FFBA) -> B=0xFFFF, A=0xFFBA
                0xA9, 0xF6, 0xFF, // LDA #$FFF6
                0x42, 0x89, 0x09, 0x07, 0x00, // MPYS #$0007
                // Signed DIVS: -70 / 3 = -23 (0xFFE9) rem -1 (0xFFFF)
                0x42, 0x89, 0x29, 0x03, 0x00, // DIVS #$0003
                // EXTS & EXTZ & LDT
                0xA9, 0x80, 0x12, // LDA #$1280
                0x89, 0x08, // EXTS -> 0xFF80
                0x42, 0xA9, 0x80, 0x34, // LDB #$3480
                0x42, 0x89, 0x18, // EXTZ B -> 0x0080
                0x89, 0xC2, 0x02, // LDT #$02
                // Trigger Zero Divide trap!
                0x89, 0x29, 0x00, 0x00, // DIV #$0000 -> jumps to 0x9000
            ],
        );
        // Zero-divide ISR: LDA #$DEAD, RTI
        bus.load(0x9000, &[0xA9, 0xAD, 0xDE, 0x40]);

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);

        // Execute MPY
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!((cpu.b, cpu.a), (0x0002, 0x0000));

        // Execute DIV
        cpu.step(&mut bus);
        assert_eq!((cpu.a, cpu.b), (0xAAAA, 0x0002));
        assert_eq!(cpu.p & flag::V, 0);

        // Execute MPYS
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!((cpu.b, cpu.a), (0xFFFF, (-70i16) as u16));

        // Execute DIVS
        cpu.step(&mut bus);
        assert_eq!((cpu.a, cpu.b), ((-23i16) as u16, (-1i16) as u16));

        // Execute EXTS, LDB, EXTZ B, LDT
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0xFF80);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!(cpu.b, 0x0080);
        cpu.step(&mut bus);
        assert_eq!(cpu.dt, 0x02);

        // Execute DIV #$0000 -> enters ZERO_DIV handler at 0x9000, runs LDA #$DEAD + RTI.
        let saved_pc_after_div = cpu.pc + 4;
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x9000);
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0xDEAD);
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, saved_pc_after_div);

        // Verify 8-bit MPY (M=1) puts high byte in B_lo, low byte in A_lo, and clears C.
        bus.load(
            0x8100,
            &[
                0x38, // SEC (set carry before MPY)
                0xF8, // SEM (8-bit M)
                0xA9, 0x20, // LDA #$20
                0x89, 0x09, 0x15, // MPY #$15 -> 0x02A0 => B_lo=0x02, A_lo=0xA0, C=0
            ],
        );
        cpu.pc = 0x8100;
        cpu.a = 0x1200;
        cpu.b = 0x3400;
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_ne!(cpu.p & flag::C, 0);
        cpu.step(&mut bus);
        assert_eq!(cpu.a, 0x12A0);
        assert_eq!(cpu.b, 0x3402);
        assert_eq!(cpu.p & flag::C, 0);
    }

    #[test]
    fn bit_ops_seb_clb_bbs_bbc_and_block_move_mvn() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        bus.load(
            0x8000,
            &[
                0xF8, // SEM (8-bit M)
                0xA9, 0x80, // LDA #$80 (DPR = 0x0080 -> internal RAM)
                0xD8, // CLM
                0xA9, 0x80, 0x00, // LDA #$0080
                0x5B, // TAD -> DPR = 0x0080
                0xF8, // SEM (8-bit ops)
                0x64, 0x00, 0x05, // LDM #$05, dp($00) -> [0x80] = 0x05
                0x04, 0x00, 0x80, // SEB #$80, dp($00) -> [0x80] = 0x85
                0x14, 0x00, 0x01, // CLB #$01, dp($00) -> [0x80] = 0x84
                0x24, 0x00, 0x84, 0x02, // BBS #$84, dp($00), +2 (taken! skips 2 NOPs)
                0xEA, 0xEA, // skipped
                0x34, 0x00, 0x01, 0x02, // BBC #$01, dp($00), +2 (taken! skips 2 NOPs)
                0xEA, 0xEA, // skipped
                // MVN copy 4 bytes from Bank 1 $0000 to Bank 2 $0010 (exact count in A = 4)
                0xD8, // CLM
                0xA9, 0x04, 0x00, // LDA #4 (exact byte count = 4)
                0xA2, 0x00, 0x00, // LDX #$0000
                0xA0, 0x10, 0x00, // LDY #$0010
                0x54, 0x02, 0x01, // MVN dst=2, src=1
            ],
        );
        bus.load(0x1_0000, &[0xAA, 0xBB, 0xCC, 0xDD]);

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);
        cpu.run(&mut bus, 120);

        assert_eq!(cpu.read_mem(&mut bus, 0x0080), 0x84);
        assert_eq!(bus.mem[0x2_0010..0x2_0014], [0xAA, 0xBB, 0xCC, 0xDD]);
        assert_eq!(cpu.dt, 0x02);
        assert_eq!(cpu.a, 0x0000);
    }

    #[test]
    fn ports_adc_timers_priority_irq_and_wit_fast_forward() {
        let mut bus = TestBus::new();
        bus.ports_in[4] = 0xF0;
        bus.adc[3] = 0x02AB;
        bus.set_vector(vector::RESET, 0x8000);
        bus.set_vector(vector::TIMER_A0, 0x8100);
        bus.set_vector(vector::TIMER_A1, 0x8200);

        // Main program:
        //   Configure P4D = 0x0F (low nibble out, high nibble in), write P4 = 0x05, read P4 -> A
        //   Configure ADCON1 = 0x08 (10-bit), ADCON0 = 0x43 (start ch 3), read AD3 -> X
        //   Configure TA0 reload = 99 (100 cycles at f/1), TA0MR = 0x00 (timer mode, f/1)
        //   Configure TA0IC = 0x05 (priority 5), TA1 reload = 99, TA1IC = 0x03 (priority 3)
        //   Start TA0 & TA1 via TABSR = 0x03, CLI, then WIT!
        bus.load(
            0x8000,
            &[
                0xF8, // SEM (8-bit M)
                0x64,
                sfr_addr::P4D,
                0x0F, // P4D = 0x0F
                0x64,
                sfr_addr::P4,
                0x05, // P4 = 0x05
                0xA5,
                sfr_addr::P4, // LDA P4 -> 0xF5
                0x85,
                0x90, // STA $90 (internal RAM)
                0x64,
                sfr_addr::ADCON1,
                0x08, // 10-bit ADC
                0x64,
                sfr_addr::ADCON0,
                0x43, // Start ch 3 one-shot
                0xAE,
                0x26,
                0x00, // LDX $0026 (AD3, 16-bit X=0 -> 0x02AB)
                0x8E,
                0x92,
                0x00, // STX $0092
                // Set TA0 reload = 99 (0x0063) and TA1 reload = 99 (0x0063)
                0xD8, // CLM (16-bit M)
                0x64,
                sfr_addr::TA0,
                0x63,
                0x00, // TA0 = 99
                0x64,
                sfr_addr::TA0 + 2,
                0x63,
                0x00, // TA1 = 99
                0xF8, // SEM (8-bit M)
                0x64,
                sfr_addr::TA0MR,
                0x00, // TA0MR = f/1 timer
                0x64,
                sfr_addr::TA0MR + 1,
                0x00, // TA1MR = f/1 timer
                0x64,
                IrqSource::TimerA0.icr_addr(),
                0x05, // TA0 priority 5
                0x64,
                IrqSource::TimerA1.icr_addr(),
                0x03, // TA1 priority 3
                0x64,
                sfr_addr::TABSR,
                0x03, // Start TA0 and TA1
                0x58, // CLI
                0xCB, // WIT (fast-forwards straight to timer expiry!)
                0xEA, // NOP after waking from ISR
            ],
        );

        // TA0 ISR (priority 5): increment [$00A0], RTI
        bus.load(
            0x8100,
            &[
                0xE6, 0xA0, // INC $A0
                0x40, // RTI
            ],
        );
        // TA1 ISR (priority 3): increment [$00A1], RTI
        bus.load(
            0x8200,
            &[
                0xE6, 0xA1, // INC $A1
                0x40, // RTI
            ],
        );

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);

        // Run up to WIT and then across the 100-cycle timer expiry.
        cpu.run(&mut bus, 250);

        assert_eq!(bus.ports_out[4], 0x05);
        assert_eq!(cpu.read_mem(&mut bus, 0x0090), 0xF5);
        let adc_saved =
            u16::from_le_bytes([cpu.read_mem(&mut bus, 0x0092), cpu.read_mem(&mut bus, 0x0093)]);
        assert_eq!(adc_saved, 0x02AB);
        // Both TA0 (higher priority 5) and TA1 (priority 3) fired and ran their ISRs!
        assert!(cpu.read_mem(&mut bus, 0x00A0) >= 1, "TA0 ISR must have run");
        assert!(cpu.read_mem(&mut bus, 0x00A1) >= 1, "TA1 ISR must have run");
        assert_eq!(cpu.ipl, 0, "RTI must restore IPL back to 0");
    }

    #[test]
    fn timer_prescaler_f8_and_oneshot_mode() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        bus.load(0x8000, &[0xCB]); // WIT

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);
        // Configure TA2: reload = 9 (10 ticks) * f/8 = 80 cycles, one-shot mode (0x42 = prescale f/8 | TMOD=2).
        cpu.write_mem(&mut bus, u32::from(sfr_addr::TA0 + 4), 9);
        cpu.write_mem(&mut bus, u32::from(sfr_addr::TA0 + 5), 0);
        cpu.write_mem(&mut bus, u32::from(sfr_addr::TA0MR + 2), 0x42);
        cpu.write_mem(&mut bus, u32::from(sfr_addr::TABSR), 1 << 2);

        // 70 cycles: not expired yet.
        cpu.run(&mut bus, 70);
        assert_eq!(cpu.read_mem(&mut bus, u32::from(IrqSource::TimerA2.icr_addr())) & 0x08, 0);

        // 20 more cycles (90 total >= 80): expired and auto-stopped in one-shot mode.
        cpu.run(&mut bus, 20);
        assert_ne!(cpu.read_mem(&mut bus, u32::from(IrqSource::TimerA2.icr_addr())) & 0x08, 0);
        assert_eq!(cpu.read_mem(&mut bus, u32::from(sfr_addr::TABSR)) & (1 << 2), 0);
    }

    #[test]
    fn savestate_roundtrip_preserves_exact_cpu_and_timer_execution() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        bus.load(
            0x8000,
            &[
                0xA9, 0x01, 0x00, // LDA #$0001
                0x1A, // INC A
                0x42, 0x1A, // INC B
                0x80, 0xFB, // BRA -5 (loop INC A / INC B)
            ],
        );

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);
        // Start TA0 so deferred timer state is non-trivial.
        cpu.write_mem(&mut bus, u32::from(sfr_addr::TA0), 200);
        cpu.write_mem(&mut bus, u32::from(sfr_addr::TABSR), 0x01);
        cpu.run(&mut bus, 35);

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = M37710::new(Variant::M37702);
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none());
        assert_eq!(restored, cpu);

        // Both must produce identical state after further execution.
        let mut bus2 = TestBus::new();
        bus2.mem = bus.mem.clone();
        cpu.run(&mut bus, 50);
        restored.run(&mut bus2, 50);
        assert_eq!(cpu, restored);
    }

    #[test]
    fn psh_pul_jsl_rtl_nested_irq_priority_and_stp() {
        let mut bus = TestBus::new();
        bus.set_vector(vector::RESET, 0x8000);
        bus.set_vector(vector::INT1, 0x8300); // priority 2
        bus.set_vector(vector::INT0, 0x8400); // priority 5
        bus.set_vector(vector::BRK, 0x8500);

        // Main: JSL $018000 -> Bank 1 subroutine -> RTL -> PSH/PUL -> BRK -> STP
        bus.load(
            0x8000,
            &[
                0xA9, 0x11, 0x22, // LDA #$2211
                0x42, 0xA9, 0x33, 0x44, // LDB #$4433
                0x22, 0x00, 0x80, 0x01, // JSL $01:8000
                0xEB, 0x03, // PSH A|B
                0xA9, 0x00, 0x00, // LDA #0
                0x42, 0xA9, 0x00, 0x00, // LDB #0
                0xFB, 0x03, // PUL A|B
                0x00, 0x77, // BRK #$77
                0x58, // CLI
                0xEA, // NOP (INT1 fires here!)
                0xDB, // STP
            ],
        );
        // Bank 1 subroutine at $01:8000: INC A (0x3A on Mitsubishi 7700), RTL
        bus.load(0x1_8000, &[0x3A, 0x6B]);
        // BRK ISR at $00:8500: INC X, RTI
        bus.load(0x8500, &[0xE8, 0x40]);
        // INT1 ISR (level 2): CLI (allows higher priority INT0 to nest!), NOP, INC Y, RTI
        bus.load(0x8300, &[0x58, 0xEA, 0xC8, 0x40]);
        // INT0 ISR (level 5): INC X, RTI
        bus.load(0x8400, &[0xE8, 0x40]);

        let mut cpu = M37710::new(Variant::M37710);
        cpu.reset(&mut bus);

        // Run JSL -> Bank 1 INC A -> RTL -> PSH -> clear -> PUL -> BRK -> BRK ISR -> CLI
        for _ in 0..13 {
            cpu.step(&mut bus);
        }
        assert_eq!(cpu.a, 0x2212);
        assert_eq!(cpu.b, 0x4433);
        assert_eq!(cpu.x, 1); // incremented by BRK ISR
        assert_eq!(cpu.pg, 0);

        // Configure INT1 (priority 2) and INT0 (priority 5), assert INT1 first.
        cpu.write_mem(&mut bus, u32::from(IrqSource::Int1.icr_addr()), 0x0A); // IR=1, ILVL=2
        cpu.write_mem(&mut bus, u32::from(IrqSource::Int0.icr_addr()), 0x05); // IR=0, ILVL=5

        // Step accepts INT1 (IPL becomes 2, enters 0x8300).
        cpu.step(&mut bus);
        assert_eq!((cpu.pc, cpu.ipl), (0x8300, 2));
        // Execute CLI inside INT1 ISR.
        cpu.step(&mut bus);
        // Assert higher-priority INT0 while inside INT1 ISR!
        cpu.assert_irq(IrqSource::Int0);
        // Next step preempts INT1 and enters INT0 ISR at 0x8400 with IPL=5.
        cpu.step(&mut bus);
        assert_eq!((cpu.pc, cpu.ipl), (0x8400, 5));
        // Run INT0 ISR (INC X, RTI) -> returns to INT1 ISR with IPL=2.
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!((cpu.x, cpu.ipl), (2, 2));
        // Run rest of INT1 ISR (NOP, INC Y, RTI) -> returns to main with IPL=0.
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_eq!((cpu.y, cpu.ipl), (1, 0));

        // Execute main NOP and STP -> CPU stops until reset.
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert!(cpu.is_stopped());
        let pc_stopped = cpu.pc;
        cpu.run(&mut bus, 50);
        assert_eq!(cpu.pc, pc_stopped);
        cpu.reset(&mut bus);
        assert!(!cpu.is_stopped());
    }
}
