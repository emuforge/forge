//! Analog Devices ADSP-2105 / ADSP-2115 / ADSP-2101 24-bit fixed-point DSP core.
//!
//! Clean-room implementation based on the public *Analog Devices ADSP-2100 Family User's Manual*
//! and *ADSP-2105 / ADSP-2115 Datasheet*. Supports:
//! - Harvard architecture with 14-bit Program Memory (`PM`, 24-bit words) and 14-bit Data
//!   Memory (`DM`, 16-bit words).
//! - Full computational register file: ALU (`AX0`, `AX1`, `AY0`, `AY1`, `AF`, `AR`), MAC
//!   (`MX0`, `MX1`, `MY0`, `MY1`, `MF`, 40-bit `MR0`/`MR1`/`MR2`), Shifter (`SI`, `SE`, `SB`,
//!   `SR0`, `SR1`), plus full background secondary register bank (`ENA SEC_REG`).
//! - Dual Data Address Generators (`DAG1`: `I0..I3`/`M0..M3`/`L0..L3` with `BIT_REV`;
//!   `DAG2`: `I4..I7`/`M4..M7`/`L4..L7`) with exact circular modulo addressing (`L != 0`).
//! - Program Sequencer with 16-deep PC stack, 4-deep Count stack, 4-deep Loop stack
//!   (zero-overhead `DO ... UNTIL` loops), and 4-deep Status stack (`ASTAT`, `MSTAT`, `IMASK`).
//! - Complete 24-bit instruction set (all 30+ opcode formats including parallel compute +
//!   dual/single DM/PM/register moves, `DIVS`/`DIVQ`, `SAT MR`, `EXP`/`EXPADJ`/`NORM`,
//!   `DO UNTIL`, `MODIFY`, `ENA`/`DIS`, `PUSH`/`POP`, `JUMP`/`CALL`/`RTS`/`RTI`, `IDLE`,
//!   `NOP`, `TRAP`).
//! - On-chip peripherals mapped at `DM 0x3FE0..=0x3FFF`: SPORT1 (and SPORT0 on 2101/2115) with
//!   TX/RX autobuffer DMA and wrap IRQ (used by Midway DCS sound hardware), Programmable Timer
//!   (`TSCALE`/`TCOUNT`/`TPERIOD`), `SYSCTRL`, `MEMWAIT`, and `IDLE` cycle fast-forward.
//! - Busy loops run ahead, with the same result as each cycle: a one-instruction `NOP`
//!   `DO ... UNTIL CE` delay loop, and a short polling loop of register-only instructions once
//!   an iteration leaves the registers as the one before, each up to the next timer
//!   or SPORT event and the end of the run.
//! - Safe Rust (`#![forbid(unsafe_code)]`), fast generic [`Bus`] with optional `dyn-bus` feature,
//!   and `forge-state` serialization.

#![forbid(unsafe_code)]

mod compute;
mod dag;
mod execute;
mod peripherals;
mod spin;
mod state;

#[cfg(test)]
mod tests;

/// `ASTAT` (Arithmetic Status Register, 8-bit) bit definitions.
pub mod astat {
    /// ALU Zero (bit 0).
    pub const AZ: u8 = 1 << 0;
    /// ALU Negative (bit 1).
    pub const AN: u8 = 1 << 1;
    /// ALU Overflow (bit 2).
    pub const AV: u8 = 1 << 2;
    /// ALU Carry (bit 3).
    pub const AC: u8 = 1 << 3;
    /// ALU X-input Sign, set by `ABS` (bit 4).
    pub const AS: u8 = 1 << 4;
    /// ALU Quotient, set by `DIVS`/`DIVQ` (bit 5).
    pub const AQ: u8 = 1 << 5;
    /// MAC Overflow (bit 6).
    pub const MV: u8 = 1 << 6;
    /// Shifter Input Sign, set by `EXP` (bit 7).
    pub const SS: u8 = 1 << 7;
}

/// `MSTAT` (Mode Status Register, 7-bit) bit definitions.
pub mod mstat {
    /// Secondary Register Bank Enable (bit 0).
    pub const SEC_REG: u8 = 1 << 0;
    /// Bit-Reverse Addressing Enable for DAG1 (bit 1).
    pub const BIT_REV: u8 = 1 << 1;
    /// Sticky ALU Overflow Latch Enable (bit 2).
    pub const AV_LATCH: u8 = 1 << 2;
    /// ALU `AR` Saturation Mode Enable (bit 3).
    pub const AR_SAT: u8 = 1 << 3;
    /// Multiplier Mode (bit 4): `0` = Fractional (default), `1` = Integer.
    pub const M_MODE: u8 = 1 << 4;
    /// Programmable Timer Enable (bit 5).
    pub const TIMER: u8 = 1 << 5;
    /// Go Mode Enable (bit 6).
    pub const GO_MODE: u8 = 1 << 6;
    /// Valid bits mask (`0x7F`).
    pub const MASK: u8 = 0x7F;
}

/// `SSTAT` (Stack Status Register, 8-bit read-only) bit definitions.
pub mod sstat {
    /// PC Stack Empty (bit 0).
    pub const PC_EMPTY: u8 = 1 << 0;
    /// PC Stack Overflow (bit 1).
    pub const PC_OVERFLOW: u8 = 1 << 1;
    /// Count Stack Empty (bit 2).
    pub const COUNT_EMPTY: u8 = 1 << 2;
    /// Count Stack Overflow (bit 3).
    pub const COUNT_OVERFLOW: u8 = 1 << 3;
    /// Status Stack Empty (bit 4).
    pub const STATUS_EMPTY: u8 = 1 << 4;
    /// Status Stack Overflow (bit 5).
    pub const STATUS_OVERFLOW: u8 = 1 << 5;
    /// Loop Stack Empty (bit 6).
    pub const LOOP_EMPTY: u8 = 1 << 6;
    /// Loop Stack Overflow (bit 7).
    pub const LOOP_OVERFLOW: u8 = 1 << 7;
}

/// `IMASK` / `IFC` interrupt bit definitions (bits `5..=0`).
pub mod imask {
    /// Programmable Timer IRQ (bit 0, vector `0x0018`).
    pub const TIMER: u8 = 1 << 0;
    /// SPORT1 Receive / External `IRQ0` (bit 1, vector `0x0014`).
    pub const SPORT1_RX_IRQ0: u8 = 1 << 1;
    /// SPORT1 Transmit / External `IRQ1` (bit 2, vector `0x0010`).
    pub const SPORT1_TX_IRQ1: u8 = 1 << 2;
    /// SPORT0 Receive on 2101/2115 (bit 3, vector `0x000C`).
    pub const SPORT0_RX: u8 = 1 << 3;
    /// SPORT0 Transmit on 2101/2115 (bit 4, vector `0x0008`).
    pub const SPORT0_TX: u8 = 1 << 4;
    /// External `IRQ2` (bit 5, vector `0x0004`, highest priority).
    pub const IRQ2: u8 = 1 << 5;
    /// Valid interrupt mask bits (`0x3F`).
    pub const MASK: u8 = 0x3F;
}

/// `ICNTL` (Interrupt Control Register, 5-bit) bit definitions.
pub mod icntl {
    /// `IRQ0` sensitivity (bit 0): `0` = level, `1` = edge.
    pub const IRQ0_EDGE: u8 = 1 << 0;
    /// `IRQ1` sensitivity (bit 1): `0` = level, `1` = edge.
    pub const IRQ1_EDGE: u8 = 1 << 1;
    /// `IRQ2` sensitivity (bit 2): `0` = level, `1` = edge.
    pub const IRQ2_EDGE: u8 = 1 << 2;
    /// Interrupt nesting enable (bit 4): `0` = non-nested, `1` = nested.
    pub const NEST: u8 = 1 << 4;
    /// Valid bits mask (`0x17`).
    pub const MASK: u8 = 0x17;
}

/// On-chip memory-mapped control register addresses in Data Memory (`0x3FE0..=0x3FFF`).
pub mod mmio {
    /// Base of on-chip control register window.
    pub const BASE: u16 = 0x3FE0;
    /// SPORT1 Autobuffer Control (`0x3FEF`).
    pub const SPORT1_AUTOBUF: u16 = 0x3FEF;
    /// SPORT1 Receive Frame Sync Divide (`0x3FF0`).
    pub const SPORT1_RFSDIV: u16 = 0x3FF0;
    /// SPORT1 Serial Clock Divide (`0x3FF1`).
    pub const SPORT1_SCLKDIV: u16 = 0x3FF1;
    /// SPORT1 Control (`0x3FF2`).
    pub const SPORT1_CTRL: u16 = 0x3FF2;
    /// SPORT0 Autobuffer Control (`0x3FF3`, 2101/2115).
    pub const SPORT0_AUTOBUF: u16 = 0x3FF3;
    /// SPORT0 Receive Frame Sync Divide (`0x3FF4`, 2101/2115).
    pub const SPORT0_RFSDIV: u16 = 0x3FF4;
    /// SPORT0 Serial Clock Divide (`0x3FF5`, 2101/2115).
    pub const SPORT0_SCLKDIV: u16 = 0x3FF5;
    /// SPORT0 Control (`0x3FF6`, 2101/2115).
    pub const SPORT0_CTRL: u16 = 0x3FF6;
    /// Programmable Timer Scale (`0x3FFB`).
    pub const TSCALE: u16 = 0x3FFB;
    /// Programmable Timer Count (`0x3FFC`).
    pub const TCOUNT: u16 = 0x3FFC;
    /// Programmable Timer Period (`0x3FFD`).
    pub const TPERIOD: u16 = 0x3FFD;
    /// Data Memory Waitstate Control (`0x3FFE`).
    pub const MEMWAIT: u16 = 0x3FFE;
    /// System Control Register (`0x3FFF`).
    pub const SYSCTRL: u16 = 0x3FFF;
}

/// ADSP-21xx processor model variant.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Model {
    /// Analog Devices ADSP-2105 (SPORT1 + Timer; Midway DCS sound board).
    #[default]
    Adsp2105,
    /// Analog Devices ADSP-2115 (SPORT0 + SPORT1 + Timer).
    Adsp2115,
    /// Analog Devices ADSP-2101 (SPORT0 + SPORT1 + Timer).
    Adsp2101,
}

impl Model {
    /// Returns `true` if this model includes `SPORT0` in addition to `SPORT1`.
    #[inline]
    #[must_use]
    pub const fn has_sport0(self) -> bool {
        matches!(self, Self::Adsp2115 | Self::Adsp2101)
    }
}

/// Computational unit register bank (duplicated for primary and secondary banks).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ComputeRegs {
    /// ALU X input 0 (`AX0`).
    pub ax0: u16,
    /// ALU X input 1 (`AX1`).
    pub ax1: u16,
    /// ALU Y input 0 (`AY0`).
    pub ay0: u16,
    /// ALU Y input 1 (`AY1`).
    pub ay1: u16,
    /// ALU Feedback (`AF`).
    pub af: u16,
    /// ALU Result (`AR`).
    pub ar: u16,
    /// MAC X input 0 (`MX0`).
    pub mx0: u16,
    /// MAC X input 1 (`MX1`).
    pub mx1: u16,
    /// MAC Y input 0 (`MY0`).
    pub my0: u16,
    /// MAC Y input 1 (`MY1`).
    pub my1: u16,
    /// MAC Feedback (`MF`).
    pub mf: u16,
    /// MAC Result low 16 bits (`MR0`).
    pub mr0: u16,
    /// MAC Result middle 16 bits (`MR1`).
    pub mr1: u16,
    /// MAC Result upper 8 bits (`MR2`, sign-extended when read as 16-bit).
    pub mr2: u8,
    /// Shifter Input (`SI`).
    pub si: u16,
    /// Shifter Exponent (`SE`, 8-bit signed).
    pub se: i8,
    /// Shifter Block Exponent (`SB`, 5-bit signed).
    pub sb: i8,
    /// Shifter Result low 16 bits (`SR0`).
    pub sr0: u16,
    /// Shifter Result high 16 bits (`SR1`).
    pub sr1: u16,
}

impl ComputeRegs {
    /// Assemble the signed 40-bit MAC accumulator `MR` as an `i64`.
    #[inline]
    #[must_use]
    pub const fn mr_i64(&self) -> i64 {
        let raw = (self.mr0 as u64) | ((self.mr1 as u64) << 16) | ((self.mr2 as u64) << 32);
        // Sign-extend from bit 39.
        ((raw << 24) as i64) >> 24
    }

    /// Write a signed 40-bit value into `MR0`/`MR1`/`MR2`.
    #[inline]
    pub fn set_mr_i64(&mut self, val: i64) {
        let u = val as u64;
        self.mr0 = u as u16;
        self.mr1 = (u >> 16) as u16;
        self.mr2 = (u >> 32) as u8;
    }

    /// Assemble the 32-bit shifter result `(SR1 << 16) | SR0`.
    #[inline]
    #[must_use]
    pub const fn sr_u32(&self) -> u32 {
        (self.sr0 as u32) | ((self.sr1 as u32) << 16)
    }

    /// Write a 32-bit value into `SR0`/`SR1`.
    #[inline]
    pub fn set_sr_u32(&mut self, val: u32) {
        self.sr0 = val as u16;
        self.sr1 = (val >> 16) as u16;
    }
}

/// Entry on the 4-deep hardware `DO ... UNTIL` loop stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LoopEntry {
    /// 14-bit address of the last instruction inside the loop.
    pub end_addr: u16,
    /// 4-bit termination condition code (`0..=15`).
    pub cond: u8,
}

/// Entry on the 4-deep hardware status stack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatusEntry {
    /// Saved `ASTAT`.
    pub astat: u8,
    /// Saved `MSTAT`.
    pub mstat: u8,
    /// Saved `IMASK`.
    pub imask: u8,
}

/// Memory and serial-port bus interface driven by an [`Adsp21xx`] DSP.
pub trait Bus {
    /// Read a 24-bit instruction or data word from Program Memory at 14-bit address `addr`.
    fn read_pm(&mut self, addr: u16) -> u32;

    /// Write a 24-bit word to Program Memory at 14-bit address `addr`.
    fn write_pm(&mut self, addr: u16, val: u32);

    /// Read a 16-bit word from Data Memory at 14-bit address `addr` (`0x0000..=0x3FDF`).
    fn read_dm(&mut self, addr: u16) -> u16;

    /// Write a 16-bit word to Data Memory at 14-bit address `addr` (`0x0000..=0x3FDF`).
    fn write_dm(&mut self, addr: u16, val: u16);

    /// Transmit one serial word from `SPORT1` (used for Midway DCS DAC audio streaming).
    fn sport1_tx(&mut self, _word: u16) {}

    /// Poll for an incoming serial word for `SPORT1` receive. Defaults to `None`.
    fn sport1_rx(&mut self) -> Option<u16> {
        None
    }

    /// Transmit one serial word from `SPORT0` (ADSP-2101 / ADSP-2115).
    fn sport0_tx(&mut self, _word: u16) {}

    /// Poll for an incoming serial word for `SPORT0` receive. Defaults to `None`.
    fn sport0_rx(&mut self) -> Option<u16> {
        None
    }

    /// Optional observer invoked when `FL0`/`FL1`/`FL2` output flag pins change.
    fn flag_out(&mut self, _flags: u8) {}
}

/// Blanket implementation allowing `&mut dyn Bus` when the `dyn-bus` feature is enabled.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_pm(&mut self, addr: u16) -> u32 {
        (**self).read_pm(addr)
    }

    #[inline(always)]
    fn write_pm(&mut self, addr: u16, val: u32) {
        (**self).write_pm(addr, val)
    }

    #[inline(always)]
    fn read_dm(&mut self, addr: u16) -> u16 {
        (**self).read_dm(addr)
    }

    #[inline(always)]
    fn write_dm(&mut self, addr: u16, val: u16) {
        (**self).write_dm(addr, val)
    }

    #[inline(always)]
    fn sport1_tx(&mut self, word: u16) {
        (**self).sport1_tx(word)
    }

    #[inline(always)]
    fn sport1_rx(&mut self) -> Option<u16> {
        (**self).sport1_rx()
    }

    #[inline(always)]
    fn sport0_tx(&mut self, word: u16) {
        (**self).sport0_tx(word)
    }

    #[inline(always)]
    fn sport0_rx(&mut self) -> Option<u16> {
        (**self).sport0_rx()
    }

    #[inline(always)]
    fn flag_out(&mut self, flags: u8) {
        (**self).flag_out(flags)
    }
}

/// Internal timer and SPORT peripheral state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PeripheralState {
    /// On-chip memory-mapped control registers (`DM 0x3FE0..=0x3FFF`).
    pub ctrl_regs: [u16; 32],
    /// Timer prescaler down-counter (`0..=TSCALE`).
    pub timer_prescale: u16,
    /// `SPORT1` cycle accumulator toward next serial word.
    pub sport1_accum: u32,
    /// `SPORT1` TX register (`TX1`).
    pub tx1: u16,
    /// `SPORT1` RX register (`RX1`).
    pub rx1: u16,
    /// `true` when software wrote `TX1` awaiting non-autobuffer shift-out (or started autobuffer).
    pub tx1_active: bool,
    /// `SPORT0` cycle accumulator toward next serial word.
    pub sport0_accum: u32,
    /// `SPORT0` TX register (`TX0`).
    pub tx0: u16,
    /// `SPORT0` RX register (`RX0`).
    pub rx0: u16,
    /// `true` when `TX0` is active.
    pub tx0_active: bool,
    /// Cached internal-clock `SPORT1` word period in DSP cycles (`0` when disabled or external).
    pub(crate) sport1_period: u32,
    /// Cached internal-clock `SPORT0` word period in DSP cycles (`0` when disabled or external).
    pub(crate) sport0_period: u32,
}

impl PeripheralState {
    const fn new() -> Self {
        Self {
            ctrl_regs: [0; 32],
            timer_prescale: 0,
            sport1_accum: 0,
            tx1: 0,
            rx1: 0,
            tx1_active: false,
            sport0_accum: 0,
            tx0: 0,
            rx0: 0,
            tx0_active: false,
            sport1_period: 0,
            sport0_period: 0,
        }
    }
}

/// Analog Devices ADSP-2105 / ADSP-2115 / ADSP-2101 24-bit DSP state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adsp21xx {
    /// Selected ADSP-21xx model variant.
    model: Model,
    /// Primary (`[0]`) and secondary (`[1]`) computational register banks.
    pub banks: [ComputeRegs; 2],
    /// DAG1 (`0..4`) and DAG2 (`4..8`) Index registers (`I0..I7`, 14-bit).
    pub i: [u16; 8],
    /// DAG1 (`0..4`) and DAG2 (`4..8`) Modify registers (`M0..M7`, 14-bit signed).
    pub m: [u16; 8],
    /// DAG1 (`0..4`) and DAG2 (`4..8`) Length registers (`L0..L7`, 14-bit).
    pub l: [u16; 8],
    /// Program Counter (14-bit).
    pub pc: u16,
    /// 8-bit Program Memory data extension register (`PX`).
    pub px: u8,
    /// Loop Counter (`CNTR`, 14-bit).
    pub cntr: u16,
    /// Arithmetic Status Register (`ASTAT`).
    pub astat: u8,
    /// Mode Status Register (`MSTAT`).
    pub mstat: u8,
    /// Interrupt Mask Register (`IMASK`).
    pub imask: u8,
    /// Interrupt Control Register (`ICNTL`).
    pub icntl: u8,
    /// Latched pending interrupts (bits matching [`imask`]).
    pub irq_latch: u8,
    /// Current external `IRQ0`/`IRQ1`/`IRQ2` pin levels (bits 0..=2).
    irq_lines: u8,
    /// Program Memory Overlay register (`PMOVLAY`).
    pub pmovlay: u16,
    /// Data Memory Overlay register (`DMOVLAY`).
    pub dmovlay: u16,
    /// Output flag pins (`FL0..FL2`, bits 0..=2).
    pub flag_pins: u8,
    /// 16-deep PC stack.
    pub pc_stack: [u16; 16],
    /// Current PC stack depth (`0..=16`).
    pub pc_sp: u8,
    /// Sticky PC stack overflow flag.
    pc_overflow: bool,
    /// 4-deep Count stack.
    pub count_stack: [u16; 4],
    /// Current Count stack depth (`0..=4`).
    pub count_sp: u8,
    /// Sticky Count stack overflow flag.
    count_overflow: bool,
    /// 4-deep Loop stack.
    pub loop_stack: [LoopEntry; 4],
    /// Current Loop stack depth (`0..=4`).
    pub loop_sp: u8,
    /// Sticky Loop stack overflow flag.
    loop_overflow: bool,
    /// 4-deep Status stack.
    pub status_stack: [StatusEntry; 4],
    /// Current Status stack depth (`0..=4`).
    pub status_sp: u8,
    /// Sticky Status stack overflow flag.
    status_overflow: bool,
    /// `true` while halted in `IDLE` waiting for an unmasked interrupt.
    pub idle: bool,
    /// A one-instruction `DO ... UNTIL CE` loop of `NOP` just went round: whole iterations of it
    /// can be run at once. Derived, never saved.
    nop_loop: bool,
    /// A backward `JUMP` just ran (from `spin.from`); derived, never saved.
    jump_back: bool,
    /// The polling loop being watched ([`spin`]); derived, never saved.
    spin: spin::SpinTrack,
    /// `true` if a `TRAP` instruction was executed (cleared on reset).
    pub trapped: bool,
    /// On-chip peripheral state (Timer, SPORT1, SPORT0, control regs).
    pub(crate) periph: PeripheralState,
    /// Total DSP cycles executed since creation or reset.
    cycles: u64,
}

impl Default for Adsp21xx {
    fn default() -> Self {
        Self::new()
    }
}

impl Adsp21xx {
    /// Create a new ADSP-2105 (`Model::Adsp2105`) in power-on reset state.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_model(Model::Adsp2105)
    }

    /// Create a new ADSP-2115 (`Model::Adsp2115`) in power-on reset state.
    #[must_use]
    pub const fn adsp2115() -> Self {
        Self::with_model(Model::Adsp2115)
    }

    /// Create a new ADSP-2101 (`Model::Adsp2101`) in power-on reset state.
    #[must_use]
    pub const fn adsp2101() -> Self {
        Self::with_model(Model::Adsp2101)
    }

    /// Create a new DSP of the specified [`Model`] in power-on reset state.
    #[must_use]
    pub const fn with_model(model: Model) -> Self {
        Self {
            model,
            banks: [
                ComputeRegs {
                    ax0: 0,
                    ax1: 0,
                    ay0: 0,
                    ay1: 0,
                    af: 0,
                    ar: 0,
                    mx0: 0,
                    mx1: 0,
                    my0: 0,
                    my1: 0,
                    mf: 0,
                    mr0: 0,
                    mr1: 0,
                    mr2: 0,
                    si: 0,
                    se: 0,
                    sb: 0,
                    sr0: 0,
                    sr1: 0,
                },
                ComputeRegs {
                    ax0: 0,
                    ax1: 0,
                    ay0: 0,
                    ay1: 0,
                    af: 0,
                    ar: 0,
                    mx0: 0,
                    mx1: 0,
                    my0: 0,
                    my1: 0,
                    mf: 0,
                    mr0: 0,
                    mr1: 0,
                    mr2: 0,
                    si: 0,
                    se: 0,
                    sb: 0,
                    sr0: 0,
                    sr1: 0,
                },
            ],
            i: [0; 8],
            m: [0; 8],
            l: [0; 8],
            pc: 0,
            px: 0,
            cntr: 0,
            astat: 0,
            mstat: 0,
            imask: 0,
            icntl: 0,
            irq_latch: 0,
            irq_lines: 0,
            pmovlay: 0,
            dmovlay: 0,
            flag_pins: 0,
            pc_stack: [0; 16],
            pc_sp: 0,
            pc_overflow: false,
            count_stack: [0; 4],
            count_sp: 0,
            count_overflow: false,
            loop_stack: [LoopEntry { end_addr: 0, cond: 0 }; 4],
            loop_sp: 0,
            loop_overflow: false,
            status_stack: [StatusEntry { astat: 0, mstat: 0, imask: 0 }; 4],
            status_sp: 0,
            status_overflow: false,
            idle: false,
            nop_loop: false,
            jump_back: false,
            spin: spin::SpinTrack::NONE,
            trapped: false,
            periph: PeripheralState::new(),
            cycles: 0,
        }
    }

    /// Reset the DSP to power-on defaults (preserving the selected [`Model`]).
    pub fn reset(&mut self) {
        *self = Self::with_model(self.model);
    }

    /// Returns the configured [`Model`].
    #[inline]
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Returns total cycles executed since creation or [`Adsp21xx::reset`].
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Returns a reference to the currently active computational register bank
    /// (primary if `MSTAT.SEC_REG == 0`, secondary if `1`).
    #[inline(always)]
    #[must_use]
    pub const fn regs(&self) -> &ComputeRegs {
        &self.banks[(self.mstat & mstat::SEC_REG) as usize]
    }

    /// Returns a mutable reference to the currently active computational register bank.
    #[inline(always)]
    pub fn regs_mut(&mut self) -> &mut ComputeRegs {
        &mut self.banks[(self.mstat & mstat::SEC_REG) as usize]
    }

    /// Compute the read-only `SSTAT` (Stack Status) register value.
    #[inline]
    #[must_use]
    pub const fn sstat(&self) -> u8 {
        let mut s = 0u8;
        if self.pc_sp == 0 {
            s |= sstat::PC_EMPTY;
        }
        if self.pc_overflow {
            s |= sstat::PC_OVERFLOW;
        }
        if self.count_sp == 0 {
            s |= sstat::COUNT_EMPTY;
        }
        if self.count_overflow {
            s |= sstat::COUNT_OVERFLOW;
        }
        if self.status_sp == 0 {
            s |= sstat::STATUS_EMPTY;
        }
        if self.status_overflow {
            s |= sstat::STATUS_OVERFLOW;
        }
        if self.loop_sp == 0 {
            s |= sstat::LOOP_EMPTY;
        }
        if self.loop_overflow {
            s |= sstat::LOOP_OVERFLOW;
        }
        s
    }

    /// Read one of the 32 on-chip DM-mapped control registers (`0x3FE0..=0x3FFF`).
    #[inline]
    #[must_use]
    pub const fn ctrl_reg(&self, dm_addr: u16) -> u16 {
        self.periph.ctrl_regs[(dm_addr.wrapping_sub(mmio::BASE) & 0x1F) as usize]
    }

    /// Assert or deassert external `IRQ0` (shared with `SPORT1 RX` when SPORT1 is disabled).
    pub fn set_irq0(&mut self, asserted: bool) {
        let was = (self.irq_lines & 1) != 0;
        if asserted {
            self.irq_lines |= 1;
            if !was || (self.icntl & icntl::IRQ0_EDGE) == 0 {
                self.irq_latch |= imask::SPORT1_RX_IRQ0;
            }
        } else {
            self.irq_lines &= !1;
            if (self.icntl & icntl::IRQ0_EDGE) == 0 {
                self.irq_latch &= !imask::SPORT1_RX_IRQ0;
            }
        }
    }

    /// Assert or deassert external `IRQ1` (shared with `SPORT1 TX` when SPORT1 is disabled).
    pub fn set_irq1(&mut self, asserted: bool) {
        let was = (self.irq_lines & 2) != 0;
        if asserted {
            self.irq_lines |= 2;
            if !was || (self.icntl & icntl::IRQ1_EDGE) == 0 {
                self.irq_latch |= imask::SPORT1_TX_IRQ1;
            }
        } else {
            self.irq_lines &= !2;
            if (self.icntl & icntl::IRQ1_EDGE) == 0 {
                self.irq_latch &= !imask::SPORT1_TX_IRQ1;
            }
        }
    }

    /// Assert or deassert external `IRQ2` (vector `0x0004`, highest priority).
    pub fn set_irq2(&mut self, asserted: bool) {
        let was = (self.irq_lines & 4) != 0;
        if asserted {
            self.irq_lines |= 4;
            if !was || (self.icntl & icntl::IRQ2_EDGE) == 0 {
                self.irq_latch |= imask::IRQ2;
            }
        } else {
            self.irq_lines &= !4;
            if (self.icntl & icntl::IRQ2_EDGE) == 0 {
                self.irq_latch &= !imask::IRQ2;
            }
        }
    }

    /// Latch a single-pulse interrupt bit directly (e.g., [`imask::IRQ2`]).
    #[inline]
    pub fn latch_irq(&mut self, bit: u8) {
        self.irq_latch |= bit & imask::MASK;
    }

    /// Manually clock one `SPORT1` word transfer (useful for boards using an external serial
    /// clock where `SPORT1_CTRL.ISCLK == 0`).
    pub fn clock_sport1_word<B: Bus>(&mut self, bus: &mut B) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.sport1_transfer_word(&mut bus);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.sport1_transfer_word(bus);
    }

    /// Execute one DSP cycle (one instruction, interrupt dispatch, or one `IDLE` cycle) and
    /// advance on-chip peripherals (Timer, SPORT1/SPORT0). Returns cycles consumed (`1`).
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.step_body(&mut bus)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.step_body(bus)
    }

    /// Run the DSP for `target_cycles` cycles, fast-forwarding through `IDLE` periods between
    /// timer/SPORT events. Returns the exact number of cycles executed.
    pub fn run<B: Bus>(&mut self, bus: &mut B, target_cycles: u32) -> u32 {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, target_cycles)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, target_cycles)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn run_body<B: Bus>(&mut self, bus: &mut B, target_cycles: u32) -> u32 {
        let mut remaining = target_cycles;
        self.forget_poll_loop();
        while remaining > 0 {
            if self.idle {
                if !self.has_serviceable_irq() {
                    let jump = self.cycles_until_next_peripheral_event().min(remaining);
                    self.tick_peripherals(bus, jump);
                    self.cycles = self.cycles.wrapping_add(u64::from(jump));
                    remaining -= jump;
                    if self.has_serviceable_irq() {
                        self.idle = false;
                    }
                    continue;
                }
                self.idle = false;
            }
            if ((self.irq_latch & self.imask) != 0 || (self.irq_lines != 0 && self.imask != 0))
                && self.check_and_service_irq()
            {
                self.tick_peripherals_one(bus);
                self.cycles = self.cycles.wrapping_add(1);
                remaining -= 1;
                continue;
            }
            self.execute_one(bus);
            self.tick_peripherals_one(bus);
            self.cycles = self.cycles.wrapping_add(1);
            remaining -= 1;
            if self.nop_loop {
                remaining -= self.run_nop_loop(bus, remaining);
            }
            if self.jump_back {
                self.jump_back = false;
                remaining -= self.run_poll_loop(bus, self.spin.from, remaining);
            }
        }
        target_cycles
    }

    /// Runs whole iterations of a one-instruction `NOP` loop that counts down `CNTR`, as many
    /// as `remaining` allows and stopping before the last one and at the next timer or SPORT
    /// event. Each iteration is a cycle that decrements `CNTR` and ticks the peripherals, as
    /// `IDLE` ticks them. Returns the cycles run.
    #[cold]
    #[inline(never)]
    fn run_nop_loop<B: Bus>(&mut self, bus: &mut B, remaining: u32) -> u32 {
        self.nop_loop = false;
        if (self.irq_latch & self.imask) != 0 || (self.irq_lines != 0 && self.imask != 0) {
            return 0;
        }
        // Iterations that go round again: the one that finds CNTR at 1 ends the loop.
        let again = u32::from(self.cntr.wrapping_sub(1) & 0x3FFF);
        let n = again.min(remaining).min(self.cycles_until_next_peripheral_event());
        if n == 0 {
            return 0;
        }
        self.cntr = self.cntr.wrapping_sub(n as u16) & 0x3FFF;
        self.tick_peripherals(bus, n);
        self.cycles = self.cycles.wrapping_add(u64::from(n));
        n
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn step_body<B: Bus>(&mut self, bus: &mut B) -> u32 {
        if ((self.irq_latch & self.imask) != 0 || (self.irq_lines != 0 && self.imask != 0))
            && self.check_and_service_irq()
        {
            self.idle = false;
            self.tick_peripherals_one(bus);
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }

        if self.idle {
            self.tick_peripherals_one(bus);
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }

        self.execute_one(bus);
        self.nop_loop = false;
        self.jump_back = false;
        self.tick_peripherals_one(bus);
        self.cycles = self.cycles.wrapping_add(1);
        1
    }

    /// Push a 14-bit address onto the 16-deep PC stack.
    #[inline]
    pub(crate) fn push_pc(&mut self, addr: u16) {
        let idx = usize::from(self.pc_sp);
        if idx < 16 {
            self.pc_stack[idx] = addr & 0x3FFF;
            self.pc_sp += 1;
        } else {
            self.pc_overflow = true;
            self.pc_stack[15] = addr & 0x3FFF;
        }
    }

    /// Pop a 14-bit address from the 16-deep PC stack.
    #[inline]
    pub(crate) fn pop_pc(&mut self) -> u16 {
        if self.pc_sp > 0 {
            self.pc_sp -= 1;
            self.pc_stack[usize::from(self.pc_sp)]
        } else {
            0
        }
    }

    /// Peek at the top of the PC stack without popping.
    #[inline]
    #[must_use]
    pub(crate) const fn peek_pc(&self) -> u16 {
        if self.pc_sp > 0 { self.pc_stack[(self.pc_sp - 1) as usize] } else { 0 }
    }

    /// Push a 14-bit counter value onto the 4-deep Count stack.
    #[inline]
    pub(crate) fn push_count(&mut self, val: u16) {
        let idx = usize::from(self.count_sp);
        if idx < 4 {
            self.count_stack[idx] = val & 0x3FFF;
            self.count_sp += 1;
        } else {
            self.count_overflow = true;
            self.count_stack[3] = val & 0x3FFF;
        }
    }

    /// Pop a 14-bit counter value from the 4-deep Count stack.
    #[inline]
    pub(crate) fn pop_count(&mut self) -> u16 {
        if self.count_sp > 0 {
            self.count_sp -= 1;
            self.count_stack[usize::from(self.count_sp)]
        } else {
            0
        }
    }

    /// Push a [`LoopEntry`] onto the 4-deep Loop stack.
    #[inline]
    pub(crate) fn push_loop(&mut self, entry: LoopEntry) {
        let idx = usize::from(self.loop_sp);
        if idx < 4 {
            self.loop_stack[idx] = entry;
            self.loop_sp += 1;
        } else {
            self.loop_overflow = true;
            self.loop_stack[3] = entry;
        }
    }

    /// Pop from the 4-deep Loop stack.
    #[inline]
    pub(crate) fn pop_loop(&mut self) {
        if self.loop_sp > 0 {
            self.loop_sp -= 1;
        }
    }

    /// Push `(ASTAT, MSTAT, IMASK)` onto the 4-deep Status stack.
    #[inline]
    pub(crate) fn push_status(&mut self) {
        let entry = StatusEntry { astat: self.astat, mstat: self.mstat, imask: self.imask };
        let idx = usize::from(self.status_sp);
        if idx < 4 {
            self.status_stack[idx] = entry;
            self.status_sp += 1;
        } else {
            self.status_overflow = true;
            self.status_stack[3] = entry;
        }
    }

    /// Pop `(ASTAT, MSTAT, IMASK)` from the 4-deep Status stack.
    #[inline]
    pub(crate) fn pop_status(&mut self) {
        if self.status_sp > 0 {
            self.status_sp -= 1;
            let entry = self.status_stack[usize::from(self.status_sp)];
            self.astat = entry.astat;
            self.mstat = entry.mstat & mstat::MASK;
            self.imask = entry.imask & imask::MASK;
        }
    }
}
