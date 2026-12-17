//! NEC V25 / V35 (`uPD70320` / `uPD70330`) microcontroller peripherals, register banks,
//! Special Function Registers (SFRs), dual 16-bit timers, parallel I/O ports, and on-chip
//! interrupt controller.
//!
//! Written clean-room from public NEC uPD70320 / uPD70330 V25/V35 User's Manual hardware
//! specifications.

use crate::{Bus, V30, flag, reg16, seg};

/// Parallel I/O port identifiers passed to [`Bus::read_port`] and [`Bus::write_port`].
pub mod port {
    /// Port 0 (`P0`, bidirectional 8-bit I/O port).
    pub const P0: u8 = 0;
    /// Port 1 (`P1`, bidirectional 8-bit I/O port).
    pub const P1: u8 = 1;
    /// Port 2 (`P2`, bidirectional 8-bit I/O port).
    pub const P2: u8 = 2;
    /// Port T (`PT`, 8-bit comparator / input-only port).
    pub const PT: u8 = 3;
}

/// Special Function Register (SFR) offsets within the 256-byte SFR page
/// (`((IDB as u32) << 12) | 0xF00 | offset`).
pub mod sfr {
    /// Port 0 data register.
    pub const P0: u8 = 0x00;
    /// Port 0 mode (direction: 1 = input, 0 = output; reset `0xFF`).
    pub const PM0: u8 = 0x01;
    /// Port 0 mode control (0 = port I/O, 1 = alternate/control function).
    pub const PMC0: u8 = 0x02;

    /// Port 1 data register.
    pub const P1: u8 = 0x08;
    /// Port 1 mode (direction: 1 = input, 0 = output; reset `0xFF`).
    pub const PM1: u8 = 0x09;
    /// Port 1 mode control (0 = port I/O, 1 = alternate/control function).
    pub const PMC1: u8 = 0x0A;

    /// Port 2 data register.
    pub const P2: u8 = 0x10;
    /// Port 2 mode (direction: 1 = input, 0 = output; reset `0xFF`).
    pub const PM2: u8 = 0x11;
    /// Port 2 mode control (0 = port I/O, 1 = alternate/control function).
    pub const PMC2: u8 = 0x12;

    /// Port T comparator / input-only port data register.
    pub const PT: u8 = 0x38;
    /// Port T threshold / mode control register.
    pub const PMT: u8 = 0x3B;

    /// External interrupt mode register (`NMI` and `INTP0..=INTP2` edge control).
    pub const INTM: u8 = 0x40;
    /// External interrupt 0 macro service channel register.
    pub const EMS0: u8 = 0x44;
    /// External interrupt 1 macro service channel register.
    pub const EMS1: u8 = 0x45;
    /// External interrupt 2 macro service channel register.
    pub const EMS2: u8 = 0x46;
    /// External interrupt 0 (`INTP0`) control register (vector `24`).
    pub const EXIC0: u8 = 0x4C;
    /// External interrupt 1 (`INTP1`) control register (vector `25`).
    pub const EXIC1: u8 = 0x4D;
    /// External interrupt 2 (`INTP2`) control register (vector `26`).
    pub const EXIC2: u8 = 0x4E;

    /// Serial channel 0 receive buffer.
    pub const RXB0: u8 = 0x60;
    /// Serial channel 0 transmit buffer.
    pub const TXB0: u8 = 0x62;
    /// Serial channel 0 receive macro service channel register.
    pub const SRMS0: u8 = 0x65;
    /// Serial channel 0 transmit macro service channel register.
    pub const STMS0: u8 = 0x66;
    /// Serial channel 0 mode register.
    pub const SCM0: u8 = 0x68;
    /// Serial channel 0 clock control register.
    pub const SCC0: u8 = 0x69;
    /// Serial channel 0 baud rate generator register.
    pub const BRG0: u8 = 0x6A;
    /// Serial channel 0 error status register.
    pub const SCE0: u8 = 0x6B;
    /// Serial channel 0 error interrupt control register (`SERIC0`, vector `12`).
    pub const SEIC0: u8 = 0x6C;
    /// Serial channel 0 receive interrupt control register (vector `13`).
    pub const SRIC0: u8 = 0x6D;
    /// Serial channel 0 transmit interrupt control register (vector `14`).
    pub const STIC0: u8 = 0x6E;

    /// Serial channel 1 receive buffer.
    pub const RXB1: u8 = 0x70;
    /// Serial channel 1 transmit buffer.
    pub const TXB1: u8 = 0x72;
    /// Serial channel 1 receive macro service channel register.
    pub const SRMS1: u8 = 0x75;
    /// Serial channel 1 transmit macro service channel register.
    pub const STMS1: u8 = 0x76;
    /// Serial channel 1 mode register.
    pub const SCM1: u8 = 0x78;
    /// Serial channel 1 clock control register.
    pub const SCC1: u8 = 0x79;
    /// Serial channel 1 baud rate generator register.
    pub const BRG1: u8 = 0x7A;
    /// Serial channel 1 error status register.
    pub const SCE1: u8 = 0x7B;
    /// Serial channel 1 error interrupt control register (`SERIC1`, vector `16`).
    pub const SEIC1: u8 = 0x7C;
    /// Serial channel 1 receive interrupt control register (vector `17`).
    pub const SRIC1: u8 = 0x7D;
    /// Serial channel 1 transmit interrupt control register (vector `18`).
    pub const STIC1: u8 = 0x7E;

    /// Timer 0 counter register low byte (`TM0`, 16-bit LE at `0x80..=0x81`).
    pub const TM0_LO: u8 = 0x80;
    /// Timer 0 counter register high byte (`TM0`).
    pub const TM0_HI: u8 = 0x81;
    /// Timer 0 modulo/reload register low byte (`MD0`, 16-bit LE at `0x82..=0x83`).
    pub const MD0_LO: u8 = 0x82;
    /// Timer 0 modulo/reload register high byte (`MD0`).
    pub const MD0_HI: u8 = 0x83;
    /// Timer 1 counter register low byte (`TM1`, 16-bit LE at `0x88..=0x89`).
    pub const TM1_LO: u8 = 0x88;
    /// Timer 1 counter register high byte (`TM1`).
    pub const TM1_HI: u8 = 0x89;
    /// Timer 1 modulo/reload register low byte (`MD1`, 16-bit LE at `0x8A..=0x8B`).
    pub const MD1_LO: u8 = 0x8A;
    /// Timer 1 modulo/reload register high byte (`MD1`).
    pub const MD1_HI: u8 = 0x8B;

    /// Timer 0 mode control register.
    pub const TMC0: u8 = 0x90;
    /// Timer 1 mode control register.
    pub const TMC1: u8 = 0x91;
    /// Timer 0 macro service channel register.
    pub const TMMS0: u8 = 0x94;
    /// Timer 1 macro service channel register.
    pub const TMMS1: u8 = 0x95;
    /// Timer 2 macro service channel register.
    pub const TMMS2: u8 = 0x96;
    /// Timer 0 (`INTTU0`) interrupt control register (vector `28`).
    pub const TMIC0: u8 = 0x9C;
    /// Timer 1 (`INTTU1`) interrupt control register (vector `29`).
    pub const TMIC1: u8 = 0x9D;
    /// Timer 2 (`INTTU2`) interrupt control register (vector `30`).
    pub const TMIC2: u8 = 0x9E;

    /// DMA channel 0 control register.
    pub const DMAC0: u8 = 0xA0;
    /// DMA channel 0 mode register.
    pub const DMAM0: u8 = 0xA1;
    /// DMA channel 1 control register.
    pub const DMAC1: u8 = 0xA2;
    /// DMA channel 1 mode register.
    pub const DMAM1: u8 = 0xA3;
    /// DMA channel 0 (`INTD0`) interrupt control register (vector `20`).
    pub const DIC0: u8 = 0xAC;
    /// DMA channel 1 (`INTD1`) interrupt control register (vector `21`).
    pub const DIC1: u8 = 0xAD;

    /// Standby control register.
    pub const STBC: u8 = 0xE0;
    /// Refresh mode register (reset `0xFC`).
    pub const RFM: u8 = 0xE1;
    /// Wait state control register low byte (`WTC`, 16-bit LE at `0xE8..=0xE9`, reset `0x5555`).
    pub const WTC_LO: u8 = 0xE8;
    /// Wait state control register high byte (`WTC`).
    pub const WTC_HI: u8 = 0xE9;
    /// System flag register.
    pub const FLAG: u8 = 0xEA;
    /// Processor control register (`RAMEN` bit 6, clock divider bits 1..=0; reset `0x4E`).
    pub const PRC: u8 = 0xEB;
    /// Time base counter (`INTTB`) interrupt control register (vector `31`, fixed priority 7).
    pub const TBIC: u8 = 0xEC;
    /// Interrupt request status register (read-only).
    pub const IRQS: u8 = 0xEF;
    /// In-Service Priority Register (bits 0..=7 = priorities 0..=7; cleared by `FINT`).
    pub const ISPR: u8 = 0xFC;
    /// Internal Data Area Base Register (upper 8 bits of 20-bit address for `E00..=FFF`; reset `0xFF`).
    pub const IDB: u8 = 0xFF;
}

/// Bit masks for V25 / V35 Interrupt Control Registers (`xxIC`).
pub mod ic_bit {
    /// Interrupt Request Flag (bit 7): 1 = request pending.
    pub const IF: u8 = 1 << 7;
    /// Interrupt Mask Flag (bit 6): 1 = masked (disabled), 0 = enabled.
    pub const MK: u8 = 1 << 6;
    /// Macro Service select (bit 5): 1 = macro service, 0 = interrupt.
    pub const MS: u8 = 1 << 5;
    /// Register Bank Switching select (bit 4): 1 = register bank switch, 0 = vectored interrupt.
    pub const BK: u8 = 1 << 4;
    /// Priority level mask (bits 2..=0, 0 = highest .. 7 = lowest).
    pub const PR_MASK: u8 = 0x07;
    /// Power-on reset value (`MK = 1`, `PR = 7`).
    pub const RESET: u8 = MK | PR_MASK;
}

/// NEC V25 / V35 on-chip interrupt sources managed by the internal interrupt controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum V25Irq {
    /// External interrupt pin 0 (`INTP0`, `EXIC0`, vector `24`).
    Intp0,
    /// External interrupt pin 1 (`INTP1`, `EXIC1`, vector `25`).
    Intp1,
    /// External interrupt pin 2 (`INTP2`, `EXIC2`, vector `26`).
    Intp2,
    /// Timer unit 0 (`INTTU0` from `TM0`, `TMIC0`, vector `28`).
    Timer0,
    /// Timer unit 1 (`INTTU1` from `MD0`, `TMIC1`, vector `29`).
    Timer1,
    /// Timer unit 2 (`INTTU2` from `TM1`, `TMIC2`, vector `30`).
    Timer2,
    /// DMA channel 0 (`INTD0`, `DIC0`, vector `20`).
    Dma0,
    /// DMA channel 1 (`INTD1`, `DIC1`, vector `21`).
    Dma1,
    /// Serial channel 0 error (`INTSER0`, `SEIC0`, vector `12`).
    SerErr0,
    /// Serial channel 0 receive (`INTSR0`, `SRIC0`, vector `13`).
    SerRx0,
    /// Serial channel 0 transmit (`INTST0`, `STIC0`, vector `14`).
    SerTx0,
    /// Serial channel 1 error (`INTSER1`, `SEIC1`, vector `16`).
    SerErr1,
    /// Serial channel 1 receive (`INTSR1`, `SRIC1`, vector `17`).
    SerRx1,
    /// Serial channel 1 transmit (`INTST1`, `STIC1`, vector `18`).
    SerTx1,
    /// Time base counter (`INTTB`, `TBIC`, vector `31`, fixed priority 7).
    TimeBase,
}

impl V25Irq {
    /// All V25/V35 internal interrupt sources in fixed tie-break priority order
    /// (highest to lowest when two sources share the same programmed priority level).
    pub const ALL_BY_PRIORITY: [Self; 15] = [
        Self::Intp0,
        Self::Intp1,
        Self::Intp2,
        Self::Timer0,
        Self::Timer1,
        Self::Timer2,
        Self::Dma0,
        Self::Dma1,
        Self::SerErr0,
        Self::SerRx0,
        Self::SerTx0,
        Self::SerErr1,
        Self::SerRx1,
        Self::SerTx1,
        Self::TimeBase,
    ];

    /// Bit position (`1 << index`) matching [`Self::ALL_BY_PRIORITY`].
    #[inline(always)]
    pub(crate) const fn mask_bit(self) -> u16 {
        let idx = match self {
            Self::Intp0 => 0,
            Self::Intp1 => 1,
            Self::Intp2 => 2,
            Self::Timer0 => 3,
            Self::Timer1 => 4,
            Self::Timer2 => 5,
            Self::Dma0 => 6,
            Self::Dma1 => 7,
            Self::SerErr0 => 8,
            Self::SerRx0 => 9,
            Self::SerTx0 => 10,
            Self::SerErr1 => 11,
            Self::SerRx1 => 12,
            Self::SerTx1 => 13,
            Self::TimeBase => 14,
        };
        1u16 << idx
    }

    /// Returns the 8-bit interrupt vector number in the IVT (`0x00000..=0x003FF`).
    #[inline]
    #[must_use]
    pub const fn vector(self) -> u8 {
        match self {
            Self::SerErr0 => 12,
            Self::SerRx0 => 13,
            Self::SerTx0 => 14,
            Self::SerErr1 => 16,
            Self::SerRx1 => 17,
            Self::SerTx1 => 18,
            Self::Dma0 => 20,
            Self::Dma1 => 21,
            Self::Intp0 => 24,
            Self::Intp1 => 25,
            Self::Intp2 => 26,
            Self::Timer0 => 28,
            Self::Timer1 => 29,
            Self::Timer2 => 30,
            Self::TimeBase => 31,
        }
    }

    /// Returns the SFR byte offset of this source's interrupt control register (`xxIC`).
    #[inline]
    #[must_use]
    pub const fn sfr_offset(self) -> u8 {
        match self {
            Self::Intp0 => sfr::EXIC0,
            Self::Intp1 => sfr::EXIC1,
            Self::Intp2 => sfr::EXIC2,
            Self::Timer0 => sfr::TMIC0,
            Self::Timer1 => sfr::TMIC1,
            Self::Timer2 => sfr::TMIC2,
            Self::Dma0 => sfr::DIC0,
            Self::Dma1 => sfr::DIC1,
            Self::SerErr0 => sfr::SEIC0,
            Self::SerRx0 => sfr::SRIC0,
            Self::SerTx0 => sfr::STIC0,
            Self::SerErr1 => sfr::SEIC1,
            Self::SerRx1 => sfr::SRIC1,
            Self::SerTx1 => sfr::STIC1,
            Self::TimeBase => sfr::TBIC,
        }
    }

    /// SFR offset whose `PR2..PR0` bits control this interrupt's priority group,
    /// or `None` for `TimeBase` (fixed priority 7).
    pub(crate) const fn priority_sfr_offset(self) -> Option<u8> {
        match self {
            Self::Intp0 => Some(sfr::EXIC0),
            Self::Intp1 => Some(sfr::EXIC1),
            Self::Intp2 => Some(sfr::EXIC2),
            Self::Timer0 | Self::Timer1 | Self::Timer2 => Some(sfr::TMIC0),
            Self::Dma0 | Self::Dma1 => Some(sfr::DIC0),
            Self::SerErr0 | Self::SerRx0 | Self::SerTx0 => Some(sfr::SEIC0),
            Self::SerErr1 | Self::SerRx1 | Self::SerTx1 => Some(sfr::SEIC1),
            Self::TimeBase => None,
        }
    }
}

/// Register offsets within each 32-byte V25/V35 register bank inside internal RAM.
///
/// Per the NEC uPD70320/uPD70330 manual, `+0x00` is reserved, `+0x02` is the
/// bank-switch vector PC, `+0x04` is the saved PSW, and `+0x06` is the saved PC.
mod bank_off {
    pub const VECTOR_PC: usize = 0x02;
    pub const SAVE_PSW: usize = 0x04;
    pub const SAVE_PC: usize = 0x06;
    pub const DS0: usize = 0x08;
    pub const SS: usize = 0x0A;
    pub const PS: usize = 0x0C;
    pub const DS1: usize = 0x0E;
    pub const IY: usize = 0x10;
    pub const IX: usize = 0x12;
    pub const BP: usize = 0x14;
    pub const SP: usize = 0x16;
    pub const BW: usize = 0x18;
    pub const DW: usize = 0x1A;
    pub const CW: usize = 0x1C;
    pub const AW: usize = 0x1E;
}

/// Time base counter overflow period in internal CPU clocks (`2^20`).
const TIME_BASE_PERIOD: u32 = 1 << 20;

/// Internal state of NEC V25 / V35 microcontroller peripherals.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct V25State {
    /// 256-byte internal RAM (`IDB:E00..=EFF`), holding 8 register banks of 32 bytes each.
    pub(crate) internal_ram: [u8; 256],
    /// 256-byte SFR register file (`IDB:F00..=FFF`).
    pub(crate) sfr: [u8; 256],
    /// Timer 0 16-bit down-counter (`TM0`).
    pub(crate) tm0: u16,
    /// Timer 0 16-bit modulo / secondary down-counter (`MD0`).
    pub(crate) md0: u16,
    /// Timer 1 16-bit down-counter (`TM1`).
    pub(crate) tm1: u16,
    /// Timer 1 16-bit modulo register (`MD1`).
    pub(crate) md1: u16,
    /// Prescaler cycle accumulator for `TM0`.
    pub(crate) tm0_prescale: u16,
    /// Prescaler cycle accumulator for `MD0` (one-shot / dual mode).
    pub(crate) md0_prescale: u16,
    /// Prescaler cycle accumulator for `TM1`.
    pub(crate) tm1_prescale: u16,
    /// Time base counter cycle accumulator (`INTTB`).
    pub(crate) tb_cycles: u32,
    /// Latched logical assertion levels for `INTP0..=INTP2`.
    pub(crate) intp_level: [bool; 3],
    /// True while halted in `STOP` standby mode (clocks and timers frozen).
    pub(crate) stopped: bool,
    /// Derived cache: bit `i` is set iff `V25Irq::ALL_BY_PRIORITY[i]` has `IF=1` and `MK=0`.
    pub(crate) irq_ready_mask: u16,
    /// Derived cache: true iff at least one V25 timer or the time-base counter is enabled.
    pub(crate) timers_active: bool,
    /// Derived cache: deferred CPU cycles accrued since the last timer flush (always `< next_timer_event`).
    pub(crate) timer_accum: u32,
    /// Derived cache: minimum CPU cycles until any enabled timer or time-base counter can expire.
    pub(crate) next_timer_event: u32,
}

impl V25State {
    /// Hardware power-on reset state for NEC V25 / V35 peripherals.
    pub(crate) const fn new() -> Self {
        let mut internal_ram = [0u8; 256];
        // Bank 7 is active at reset; mirror CS = 0xFFFF in Bank 7 PS slot (+0x0C).
        internal_ram[7 * 32 + bank_off::PS] = 0xFF;
        internal_ram[7 * 32 + bank_off::PS + 1] = 0xFF;

        let mut sfr = [0u8; 256];
        sfr[sfr::PM0 as usize] = 0xFF;
        sfr[sfr::PM1 as usize] = 0xFF;
        sfr[sfr::PM2 as usize] = 0xFF;

        sfr[sfr::EXIC0 as usize] = ic_bit::RESET;
        sfr[sfr::EXIC1 as usize] = ic_bit::RESET;
        sfr[sfr::EXIC2 as usize] = ic_bit::RESET;
        sfr[sfr::SEIC0 as usize] = ic_bit::RESET;
        sfr[sfr::SRIC0 as usize] = ic_bit::RESET;
        sfr[sfr::STIC0 as usize] = ic_bit::RESET;
        sfr[sfr::SEIC1 as usize] = ic_bit::RESET;
        sfr[sfr::SRIC1 as usize] = ic_bit::RESET;
        sfr[sfr::STIC1 as usize] = ic_bit::RESET;
        sfr[sfr::TMIC0 as usize] = ic_bit::RESET;
        sfr[sfr::TMIC1 as usize] = ic_bit::RESET;
        sfr[sfr::TMIC2 as usize] = ic_bit::RESET;
        sfr[sfr::DIC0 as usize] = ic_bit::RESET;
        sfr[sfr::DIC1 as usize] = ic_bit::RESET;
        sfr[sfr::TBIC as usize] = ic_bit::RESET;

        sfr[sfr::RFM as usize] = 0xFC;
        sfr[sfr::WTC_LO as usize] = 0x55;
        sfr[sfr::WTC_HI as usize] = 0x55;
        // PRC reset: RAMEN (bit 6) = 1, TB/MS = 11, PCK = 10 (/8) -> 0x4E.
        sfr[sfr::PRC as usize] = 0x4E;
        sfr[sfr::IDB as usize] = 0xFF;

        Self {
            internal_ram,
            sfr,
            tm0: 0,
            md0: 0,
            tm1: 0,
            md1: 0,
            tm0_prescale: 0,
            md0_prescale: 0,
            tm1_prescale: 0,
            tb_cycles: 0,
            intp_level: [false; 3],
            stopped: false,
            irq_ready_mask: 0,
            // PRC resets to 0x4E (bit 2 = TimeBase enabled).
            timers_active: true,
            timer_accum: 0,
            next_timer_event: TIME_BASE_PERIOD,
        }
    }

    /// Recomputes derived fast-path caches (`irq_ready_mask`, `timers_active`, `next_timer_event`) from state.
    pub(crate) fn refresh_caches(&mut self) {
        self.refresh_irq_ready_mask();
        self.refresh_timers_active();
    }

    /// Recomputes `irq_ready_mask` from all 15 `xxIC` SFR bytes.
    pub(crate) fn refresh_irq_ready_mask(&mut self) {
        let mut mask = 0u16;
        for irq in V25Irq::ALL_BY_PRIORITY {
            let ic = self.sfr[irq.sfr_offset() as usize];
            if (ic & (ic_bit::IF | ic_bit::MK)) == ic_bit::IF {
                mask |= irq.mask_bit();
            }
        }
        self.irq_ready_mask = mask;
    }

    /// Recomputes `timers_active` and `next_timer_event` from `TMC0`, `TMC1`, `PRC`, and counters.
    #[inline]
    pub(crate) fn refresh_timers_active(&mut self) {
        let tmc0 = self.sfr[sfr::TMC0 as usize];
        let tmc1 = self.sfr[sfr::TMC1 as usize];
        let prc = self.sfr[sfr::PRC as usize];
        let oneshot0 = (tmc0 & 0x03) == 0x03;
        let tm0_en = (tmc0 & 0x80) != 0;
        let md0_en = oneshot0 && (tmc0 & 0x20) != 0;
        let tm1_en = (tmc1 & 0x80) != 0;
        let tb_en = (prc & 0x04) != 0;
        self.timers_active = tm0_en || md0_en || tm1_en || tb_en;
        if !self.timers_active {
            self.next_timer_event = u32::MAX;
            return;
        }
        let mut next = u32::MAX;
        if tm0_en {
            let div: u32 = if (tmc0 & 0x40) != 0 {
                128
            } else if oneshot0 {
                12
            } else {
                6
            };
            let cur = if self.tm0 == 0 { 0x1_0000u32 } else { u32::from(self.tm0) };
            let cyc = (cur * div).saturating_sub(u32::from(self.tm0_prescale)).max(1);
            next = next.min(cyc);
        }
        if md0_en {
            let div: u32 = if (tmc0 & 0x10) != 0 { 128 } else { 12 };
            let cur = if self.md0 == 0 { 0x1_0000u32 } else { u32::from(self.md0) };
            let cyc = (cur * div).saturating_sub(u32::from(self.md0_prescale)).max(1);
            next = next.min(cyc);
        }
        if tm1_en {
            let div: u32 = if (tmc1 & 0x40) != 0 { 128 } else { 6 };
            let cur = if self.tm1 == 0 { 0x1_0000u32 } else { u32::from(self.tm1) };
            let cyc = (cur * div).saturating_sub(u32::from(self.tm1_prescale)).max(1);
            next = next.min(cyc);
        }
        if tb_en {
            let cyc = TIME_BASE_PERIOD.saturating_sub(self.tb_cycles).max(1);
            next = next.min(cyc);
        }
        self.next_timer_event = next;
    }

    #[inline]
    pub(crate) const fn idb(&self) -> u8 {
        self.sfr[sfr::IDB as usize]
    }

    #[inline]
    pub(crate) const fn ram_enabled(&self) -> bool {
        (self.sfr[sfr::PRC as usize] & 0x40) != 0
    }

    #[inline]
    pub(crate) const fn ida_base(&self) -> u32 {
        ((self.sfr[sfr::IDB as usize] as u32) << 12) | 0xE00
    }

    #[inline]
    pub(crate) const fn in_ida_window(&self, phys: u32) -> bool {
        (phys & 0xF_FE00) == self.ida_base()
    }

    #[inline]
    pub(crate) const fn read_ram_u16(&self, off: usize) -> u16 {
        u16::from_le_bytes([self.internal_ram[off], self.internal_ram[off + 1]])
    }

    #[inline]
    pub(crate) fn write_ram_u16(&mut self, off: usize, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.internal_ram[off] = lo;
        self.internal_ram[off + 1] = hi;
    }
}

impl V30 {
    // ------------------------------------------------------------------------
    // Public V25 / V35 state inspection and interrupt control helpers
    // ------------------------------------------------------------------------

    /// Returns the active register bank index (`0..=7`, from PSW bits 14..=12 `RB2..RB0`).
    ///
    /// At reset this is `7`. On non-V25 models bits 14..=12 are fixed `111`, so this returns `7`.
    #[inline]
    #[must_use]
    pub const fn register_bank(&self) -> u8 {
        ((self.flags >> 12) & 7) as u8
    }

    /// Returns the V25/V35 Internal Data Area Base Register (`IDB`, reset `0xFF`).
    #[inline]
    #[must_use]
    pub const fn idb(&self) -> u8 {
        self.v25.idb()
    }

    /// Sets the V25/V35 Internal Data Area Base Register (`IDB`).
    #[inline]
    pub fn set_idb(&mut self, val: u8) {
        self.v25.sfr[sfr::IDB as usize] = val;
        if self.model.is_v25_family() {
            self.ida_window = self.v25.ida_base();
        }
    }

    /// Returns the V25/V35 In-Service Priority Register (`ISPR`, SFR `0xFC`).
    #[inline]
    #[must_use]
    pub const fn ispr(&self) -> u8 {
        self.v25.sfr[sfr::ISPR as usize]
    }

    /// Returns the V25/V35 Processor Control Register (`PRC`, SFR `0xEB`, reset `0x4E`).
    #[inline]
    #[must_use]
    pub const fn prc(&self) -> u8 {
        self.v25.sfr[sfr::PRC as usize]
    }

    /// Returns the V25/V35 clock divider selected by `PRC` bits 1..=0 (`2`, `4`, `8`, or `16`).
    #[inline]
    #[must_use]
    pub const fn prc_clock_divider(&self) -> u8 {
        2u8 << (self.v25.sfr[sfr::PRC as usize] & 3)
    }

    /// Returns `true` if the V25/V35 is currently halted in software `STOP` standby mode.
    #[inline]
    #[must_use]
    pub const fn is_stopped(&self) -> bool {
        self.v25.stopped
    }

    /// Returns the output latch value of V25/V35 parallel port `port` (`0..=2` for `P0..=P2`).
    #[inline]
    #[must_use]
    pub const fn v25_port_latch(&self, port_idx: u8) -> u8 {
        match port_idx {
            0 => self.v25.sfr[sfr::P0 as usize],
            1 => self.v25.sfr[sfr::P1 as usize],
            2 => self.v25.sfr[sfr::P2 as usize],
            _ => 0,
        }
    }

    /// Returns the direction mode register (`PM0..=PM2`, 1 = input, 0 = output) for `port` `0..=2`.
    #[inline]
    #[must_use]
    pub const fn v25_port_mode(&self, port_idx: u8) -> u8 {
        match port_idx {
            0 => self.v25.sfr[sfr::PM0 as usize],
            1 => self.v25.sfr[sfr::PM1 as usize],
            2 => self.v25.sfr[sfr::PM2 as usize],
            _ => 0xFF,
        }
    }

    /// Returns the alternate-function mode control register (`PMC0..=PMC2`) for `port` `0..=2`.
    #[inline]
    #[must_use]
    pub const fn v25_port_ctrl(&self, port_idx: u8) -> u8 {
        match port_idx {
            0 => self.v25.sfr[sfr::PMC0 as usize],
            1 => self.v25.sfr[sfr::PMC1 as usize],
            2 => self.v25.sfr[sfr::PMC2 as usize],
            _ => 0,
        }
    }

    /// Latches the interrupt request flag (`IF`, bit 7) of a V25/V35 internal interrupt source.
    #[inline]
    pub fn raise_v25_irq(&mut self, irq: V25Irq) {
        let slot = &mut self.v25.sfr[irq.sfr_offset() as usize];
        let next = *slot | ic_bit::IF;
        *slot = next;
        if (next & ic_bit::MK) == 0 {
            self.v25.irq_ready_mask |= irq.mask_bit();
        }
    }

    /// Updates the logical assertion level of V25/V35 external interrupt input `INTP0..=INTP2`
    /// (`line` in `0..=2`).
    ///
    /// Latches the corresponding `EXICn` request flag (`IF`) on a `false -> true` assertion edge,
    /// and also on `true -> false` when `INTM` selects both-edge detection (`0b11`) for that pin.
    pub fn set_intp(&mut self, line: u8, asserted: bool) {
        let idx = usize::from(line);
        if idx >= 3 {
            return;
        }
        let prev = self.v25.intp_level[idx];
        self.v25.intp_level[idx] = asserted;

        let both_edges = ((self.v25.sfr[sfr::INTM as usize] >> (2 + idx * 2)) & 0x03) == 0x03;
        let triggered = (!prev && asserted) || (both_edges && prev && !asserted);
        if triggered {
            let irq = match line {
                0 => V25Irq::Intp0,
                1 => V25Irq::Intp1,
                _ => V25Irq::Intp2,
            };
            self.raise_v25_irq(irq);
        }
    }

    /// Read one byte from the V25/V35 internal 256-byte RAM (`0x00..=0xFF`), staying coherent
    /// with live CPU registers in the active register bank.
    #[must_use]
    pub fn read_v25_ram(&self, off: u8) -> u8 {
        let idx = usize::from(off);
        let bank = (idx >> 5) as u8;
        let slot = idx & 0x1F;
        if bank == self.register_bank() && slot >= bank_off::DS0 {
            let word = self.read_live_bank_word(slot & !1);
            return if (slot & 1) == 0 { word as u8 } else { (word >> 8) as u8 };
        }
        self.v25.internal_ram[idx]
    }

    /// Write one byte to the V25/V35 internal 256-byte RAM (`0x00..=0xFF`), keeping live CPU
    /// registers in the active register bank coherent.
    pub fn write_v25_ram(&mut self, off: u8, val: u8) {
        let idx = usize::from(off);
        self.v25.internal_ram[idx] = val;
        let bank = (idx >> 5) as u8;
        let slot = idx & 0x1F;
        if bank == self.register_bank() && slot >= bank_off::DS0 {
            let aligned = slot & !1;
            let mut word = self.read_live_bank_word(aligned);
            if (slot & 1) == 0 {
                word = (word & 0xFF00) | u16::from(val);
            } else {
                word = (word & 0x00FF) | (u16::from(val) << 8);
            }
            self.write_live_bank_word(aligned, word);
        }
    }

    #[inline]
    fn live_tm0(&self) -> u16 {
        let acc = self.v25.timer_accum;
        let tmc0 = self.v25.sfr[sfr::TMC0 as usize];
        if acc == 0 || (tmc0 & 0x80) == 0 {
            return self.v25.tm0;
        }
        let oneshot0 = (tmc0 & 0x03) == 0x03;
        let div: u32 = if (tmc0 & 0x40) != 0 {
            128
        } else if oneshot0 {
            12
        } else {
            6
        };
        let ticks = (u32::from(self.v25.tm0_prescale) + acc) / div;
        let cur = if self.v25.tm0 == 0 { 0x1_0000u32 } else { u32::from(self.v25.tm0) };
        (cur - ticks) as u16
    }

    #[inline]
    fn live_md0(&self) -> u16 {
        let acc = self.v25.timer_accum;
        let tmc0 = self.v25.sfr[sfr::TMC0 as usize];
        if acc == 0 || (tmc0 & 0x03) != 0x03 || (tmc0 & 0x20) == 0 {
            return self.v25.md0;
        }
        let div: u32 = if (tmc0 & 0x10) != 0 { 128 } else { 12 };
        let ticks = (u32::from(self.v25.md0_prescale) + acc) / div;
        let cur = if self.v25.md0 == 0 { 0x1_0000u32 } else { u32::from(self.v25.md0) };
        (cur - ticks) as u16
    }

    #[inline]
    fn live_tm1(&self) -> u16 {
        let acc = self.v25.timer_accum;
        let tmc1 = self.v25.sfr[sfr::TMC1 as usize];
        if acc == 0 || (tmc1 & 0x80) == 0 {
            return self.v25.tm1;
        }
        let div: u32 = if (tmc1 & 0x40) != 0 { 128 } else { 6 };
        let ticks = (u32::from(self.v25.tm1_prescale) + acc) / div;
        let cur = if self.v25.tm1 == 0 { 0x1_0000u32 } else { u32::from(self.v25.tm1) };
        (cur - ticks) as u16
    }

    /// Read one byte from a V25/V35 Special Function Register (`0x00..=0xFF`).
    pub fn read_v25_sfr<B: Bus>(&self, bus: &mut B, off: u8) -> u8 {
        match off {
            sfr::P0 => self.read_io_port(bus, 0),
            sfr::P1 => self.read_io_port(bus, 1),
            sfr::P2 => self.read_io_port(bus, 2),
            sfr::PT => bus.read_port(port::PT),
            sfr::TM0_LO => self.live_tm0() as u8,
            sfr::TM0_HI => (self.live_tm0() >> 8) as u8,
            sfr::MD0_LO => self.live_md0() as u8,
            sfr::MD0_HI => (self.live_md0() >> 8) as u8,
            sfr::TM1_LO => self.live_tm1() as u8,
            sfr::TM1_HI => (self.live_tm1() >> 8) as u8,
            sfr::MD1_LO => self.v25.md1 as u8,
            sfr::MD1_HI => (self.v25.md1 >> 8) as u8,
            _ => self.v25.sfr[usize::from(off)],
        }
    }

    /// Write one byte to a V25/V35 Special Function Register (`0x00..=0xFF`).
    pub fn write_v25_sfr<B: Bus>(&mut self, bus: &mut B, off: u8, val: u8) {
        match off {
            sfr::P0 => {
                self.v25.sfr[sfr::P0 as usize] = val;
                bus.write_port(port::P0, val);
            }
            sfr::P1 => {
                self.v25.sfr[sfr::P1 as usize] = val;
                bus.write_port(port::P1, val);
            }
            sfr::P2 => {
                self.v25.sfr[sfr::P2 as usize] = val;
                bus.write_port(port::P2, val);
            }
            // Input-only / read-only SFRs:
            sfr::PT | sfr::IRQS | sfr::ISPR => {}
            sfr::TM0_LO => {
                self.v25_flush_timers();
                self.v25.tm0 = (self.v25.tm0 & 0xFF00) | u16::from(val);
                self.v25.sfr[sfr::TM0_LO as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::TM0_HI => {
                self.v25_flush_timers();
                self.v25.tm0 = (self.v25.tm0 & 0x00FF) | (u16::from(val) << 8);
                self.v25.sfr[sfr::TM0_HI as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::MD0_LO => {
                self.v25_flush_timers();
                self.v25.md0 = (self.v25.md0 & 0xFF00) | u16::from(val);
                self.v25.sfr[sfr::MD0_LO as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::MD0_HI => {
                self.v25_flush_timers();
                self.v25.md0 = (self.v25.md0 & 0x00FF) | (u16::from(val) << 8);
                self.v25.sfr[sfr::MD0_HI as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::TM1_LO => {
                self.v25_flush_timers();
                self.v25.tm1 = (self.v25.tm1 & 0xFF00) | u16::from(val);
                self.v25.sfr[sfr::TM1_LO as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::TM1_HI => {
                self.v25_flush_timers();
                self.v25.tm1 = (self.v25.tm1 & 0x00FF) | (u16::from(val) << 8);
                self.v25.sfr[sfr::TM1_HI as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::MD1_LO => {
                self.v25_flush_timers();
                self.v25.md1 = (self.v25.md1 & 0xFF00) | u16::from(val);
                self.v25.sfr[sfr::MD1_LO as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::MD1_HI => {
                self.v25_flush_timers();
                self.v25.md1 = (self.v25.md1 & 0x00FF) | (u16::from(val) << 8);
                self.v25.sfr[sfr::MD1_HI as usize] = val;
                self.v25.refresh_timers_active();
            }
            sfr::TMC0 => {
                self.v25_flush_timers();
                let prev = self.v25.sfr[sfr::TMC0 as usize];
                self.v25.sfr[sfr::TMC0 as usize] = val;
                let oneshot = (val & 0x03) == 0x03;
                // On 0 -> 1 start edge of TS0 (bit 7): reset prescaler and reload from MD0 when
                // one-shot mode or TM0 is zero.
                if (prev & 0x80) == 0 && (val & 0x80) != 0 {
                    self.v25.tm0_prescale = 0;
                    if oneshot || self.v25.tm0 == 0 {
                        self.v25.tm0 = self.v25.md0;
                    }
                }
                if (prev & 0x20) == 0 && (val & 0x20) != 0 {
                    self.v25.md0_prescale = 0;
                }
                self.v25.refresh_timers_active();
            }
            sfr::TMC1 => {
                self.v25_flush_timers();
                let prev = self.v25.sfr[sfr::TMC1 as usize];
                self.v25.sfr[sfr::TMC1 as usize] = val;
                if (prev & 0x80) == 0 && (val & 0x80) != 0 {
                    self.v25.tm1_prescale = 0;
                    if self.v25.tm1 == 0 {
                        self.v25.tm1 = self.v25.md1;
                    }
                }
                self.v25.refresh_timers_active();
            }
            sfr::EXIC0
            | sfr::EXIC1
            | sfr::EXIC2
            | sfr::SEIC0
            | sfr::SRIC0
            | sfr::STIC0
            | sfr::SEIC1
            | sfr::SRIC1
            | sfr::STIC1
            | sfr::TMIC0
            | sfr::TMIC1
            | sfr::TMIC2
            | sfr::DIC0
            | sfr::DIC1 => {
                // Bit 3 is reserved (always 0).
                self.v25.sfr[usize::from(off)] = val & 0xF7;
                self.v25.refresh_irq_ready_mask();
            }
            sfr::TBIC => {
                // Time base counter interrupt has fixed priority level 7.
                self.v25.sfr[sfr::TBIC as usize] = (val & (ic_bit::IF | ic_bit::MK)) | 0x07;
                self.v25.refresh_irq_ready_mask();
            }
            sfr::PRC => {
                self.v25_flush_timers();
                // Bit 7 is reserved (0).
                self.v25.sfr[sfr::PRC as usize] = val & 0x7F;
                self.v25.refresh_timers_active();
            }
            sfr::IDB => {
                self.v25.sfr[sfr::IDB as usize] = val;
                self.ida_window = self.v25.ida_base();
            }
            _ => {
                self.v25.sfr[usize::from(off)] = val;
            }
        }
    }

    // ------------------------------------------------------------------------
    // Internal physical memory routing for V25 / V35 Internal Data Area
    // ------------------------------------------------------------------------

    #[inline]
    pub(crate) fn v25_read_ida_u8<B: Bus>(&self, bus: &mut B, phys: u32) -> u8 {
        let off = (phys & 0x1FF) as u16;
        if off < 0x100 {
            if self.v25.ram_enabled() {
                return self.read_v25_ram(off as u8);
            }
            bus.read_u8(phys)
        } else {
            self.read_v25_sfr(bus, (off - 0x100) as u8)
        }
    }

    #[inline]
    pub(crate) fn v25_write_ida_u8<B: Bus>(&mut self, bus: &mut B, phys: u32, val: u8) {
        let off = (phys & 0x1FF) as u16;
        if off < 0x100 {
            if self.v25.ram_enabled() {
                self.write_v25_ram(off as u8, val);
                return;
            }
            bus.write_u8(phys, val);
        } else {
            self.write_v25_sfr(bus, (off - 0x100) as u8, val);
        }
    }

    #[inline]
    pub(crate) fn v25_read_phys_u8<B: Bus>(&self, bus: &mut B, phys: u32) -> u8 {
        if self.v25.in_ida_window(phys) {
            return self.v25_read_ida_u8(bus, phys);
        }
        bus.read_u8(phys)
    }

    #[inline]
    pub(crate) fn v25_write_phys_u8<B: Bus>(&mut self, bus: &mut B, phys: u32, val: u8) {
        if self.v25.in_ida_window(phys) {
            self.v25_write_ida_u8(bus, phys, val);
            return;
        }
        bus.write_u8(phys, val);
    }

    /// Returns `true` if the physical range `[start, start + len)` overlaps the V25/V35 internal
    /// data area window (`IDB:E00..=FFF`).
    #[inline]
    pub(crate) fn v25_range_overlaps_ida(&self, start: u32, len: u32) -> bool {
        if len == 0 {
            return false;
        }
        let ida_start = self.v25.ida_base();
        let ida_end = ida_start + 0x200;
        let end = start + len;
        if end <= 0x10_0000 {
            start < ida_end && end > ida_start
        } else {
            // Wraps past 1 MiB boundary: check both halves.
            let wrap_end = end & 0xF_FFFF;
            (start < ida_end) || (wrap_end > ida_start)
        }
    }

    // ------------------------------------------------------------------------
    // Register bank synchronization and V25 / V35 MCU instructions
    // ------------------------------------------------------------------------

    #[inline]
    fn read_live_bank_word(&self, aligned_slot: usize) -> u16 {
        match aligned_slot {
            bank_off::DS0 => self.sreg[seg::DS],
            bank_off::SS => self.sreg[seg::SS],
            bank_off::PS => self.sreg[seg::CS],
            bank_off::DS1 => self.sreg[seg::ES],
            bank_off::IY => self.gpr[reg16::DI],
            bank_off::IX => self.gpr[reg16::SI],
            bank_off::BP => self.gpr[reg16::BP],
            bank_off::SP => self.gpr[reg16::SP],
            bank_off::BW => self.gpr[reg16::BX],
            bank_off::DW => self.gpr[reg16::DX],
            bank_off::CW => self.gpr[reg16::CX],
            bank_off::AW => self.gpr[reg16::AX],
            _ => 0,
        }
    }

    #[inline]
    fn write_live_bank_word(&mut self, aligned_slot: usize, val: u16) {
        match aligned_slot {
            bank_off::DS0 => self.sreg[seg::DS] = val,
            bank_off::SS => self.sreg[seg::SS] = val,
            bank_off::PS => self.sreg[seg::CS] = val,
            bank_off::DS1 => self.sreg[seg::ES] = val,
            bank_off::IY => self.gpr[reg16::DI] = val,
            bank_off::IX => self.gpr[reg16::SI] = val,
            bank_off::BP => self.gpr[reg16::BP] = val,
            bank_off::SP => self.gpr[reg16::SP] = val,
            bank_off::BW => self.gpr[reg16::BX] = val,
            bank_off::DW => self.gpr[reg16::DX] = val,
            bank_off::CW => self.gpr[reg16::CX] = val,
            bank_off::AW => self.gpr[reg16::AX] = val,
            _ => {}
        }
    }

    /// Flush live `gpr` and `sreg` registers into the active register bank in `internal_ram`.
    pub(crate) fn v25_flush_active_bank(&mut self) {
        let base = usize::from(self.register_bank()) * 32;
        self.v25.write_ram_u16(base + bank_off::DS0, self.sreg[seg::DS]);
        self.v25.write_ram_u16(base + bank_off::SS, self.sreg[seg::SS]);
        self.v25.write_ram_u16(base + bank_off::PS, self.sreg[seg::CS]);
        self.v25.write_ram_u16(base + bank_off::DS1, self.sreg[seg::ES]);
        self.v25.write_ram_u16(base + bank_off::IY, self.gpr[reg16::DI]);
        self.v25.write_ram_u16(base + bank_off::IX, self.gpr[reg16::SI]);
        self.v25.write_ram_u16(base + bank_off::BP, self.gpr[reg16::BP]);
        self.v25.write_ram_u16(base + bank_off::SP, self.gpr[reg16::SP]);
        self.v25.write_ram_u16(base + bank_off::BW, self.gpr[reg16::BX]);
        self.v25.write_ram_u16(base + bank_off::DW, self.gpr[reg16::DX]);
        self.v25.write_ram_u16(base + bank_off::CW, self.gpr[reg16::CX]);
        self.v25.write_ram_u16(base + bank_off::AW, self.gpr[reg16::AX]);
    }

    /// Load live `gpr` and `sreg` registers from `bank` (`0..=7`) in `internal_ram`.
    fn v25_load_bank(&mut self, bank: u8) {
        let base = usize::from(bank & 7) * 32;
        self.sreg[seg::DS] = self.v25.read_ram_u16(base + bank_off::DS0);
        self.sreg[seg::SS] = self.v25.read_ram_u16(base + bank_off::SS);
        self.sreg[seg::CS] = self.v25.read_ram_u16(base + bank_off::PS);
        self.sreg[seg::ES] = self.v25.read_ram_u16(base + bank_off::DS1);
        self.gpr[reg16::DI] = self.v25.read_ram_u16(base + bank_off::IY);
        self.gpr[reg16::SI] = self.v25.read_ram_u16(base + bank_off::IX);
        self.gpr[reg16::BP] = self.v25.read_ram_u16(base + bank_off::BP);
        self.gpr[reg16::SP] = self.v25.read_ram_u16(base + bank_off::SP);
        self.gpr[reg16::BX] = self.v25.read_ram_u16(base + bank_off::BW);
        self.gpr[reg16::DX] = self.v25.read_ram_u16(base + bank_off::DW);
        self.gpr[reg16::CX] = self.v25.read_ram_u16(base + bank_off::CW);
        self.gpr[reg16::AX] = self.v25.read_ram_u16(base + bank_off::AW);
    }

    /// Perform a register-bank context switch (`BRKCS` or register-bank-switching interrupt)
    /// into `target_bank` (`0..=7`).
    pub(crate) fn v25_brkcs(&mut self, target_bank: u8) -> u32 {
        let new_bank = target_bank & 7;
        let old_ip = self.ip;
        let old_flags = self.flags;

        self.v25_flush_active_bank();
        let new_base = usize::from(new_bank) * 32;
        self.v25.write_ram_u16(new_base + bank_off::SAVE_PC, old_ip);
        self.v25.write_ram_u16(new_base + bank_off::SAVE_PSW, old_flags);

        self.ip = self.v25.read_ram_u16(new_base + bank_off::VECTOR_PC);
        self.v25_load_bank(new_bank);

        let md_bit = if self.model.is_v25_security() { 0 } else { flag::MD };
        self.flags = (self.flags & !(flag::RB_MASK | flag::IF | flag::TF | flag::MD))
            | (u16::from(new_bank) << 12)
            | md_bit;
        self.halted = false;
        self.v25.stopped = false;
        15
    }

    /// Execute `RETRBI` (`0x0F 0x91`): return from register-bank context switch / interrupt.
    pub(crate) fn v25_retrbi(&mut self) -> u32 {
        let cur_base = usize::from(self.register_bank()) * 32;
        let saved_ip = self.v25.read_ram_u16(cur_base + bank_off::SAVE_PC);
        let saved_psw = self.v25.read_ram_u16(cur_base + bank_off::SAVE_PSW);
        let prev_bank = ((saved_psw >> 12) & 7) as u8;

        self.v25_flush_active_bank();
        self.flags = saved_psw;
        self.v25_load_bank(prev_bank);
        self.ip = saved_ip;
        12
    }

    /// Execute `TSKSW` (`0x0F 0x94`): task switch to `target_bank` (`0..=7`).
    pub(crate) fn v25_tsksw(&mut self, target_bank: u8) -> u32 {
        let new_bank = target_bank & 7;
        let old_base = usize::from(self.register_bank()) * 32;
        let new_base = usize::from(new_bank) * 32;

        self.v25_flush_active_bank();
        self.v25.write_ram_u16(old_base + bank_off::SAVE_PC, self.ip);
        self.v25.write_ram_u16(old_base + bank_off::SAVE_PSW, self.flags);

        self.v25_load_bank(new_bank);
        self.ip = self.v25.read_ram_u16(new_base + bank_off::SAVE_PC);
        let next_psw = self.v25.read_ram_u16(new_base + bank_off::SAVE_PSW);
        self.flags = (next_psw & !flag::RB_MASK) | (u16::from(new_bank) << 12);
        16
    }

    /// Execute `MOVSPA` (`0x0F 0x25`): copy `SS` and `SP` from the previous register bank
    /// (identified by bits 14..=12 of the current bank's Save PSW) into the current bank.
    pub(crate) fn v25_movspa(&mut self) -> u32 {
        let cur_bank = self.register_bank();
        let cur_base = usize::from(cur_bank) * 32;
        let saved_psw = self.v25.read_ram_u16(cur_base + bank_off::SAVE_PSW);
        let prev_bank = ((saved_psw >> 12) & 7) as u8;

        if prev_bank != cur_bank {
            let prev_base = usize::from(prev_bank) * 32;
            let prev_ss = self.v25.read_ram_u16(prev_base + bank_off::SS);
            let prev_sp = self.v25.read_ram_u16(prev_base + bank_off::SP);
            self.sreg[seg::SS] = prev_ss;
            self.gpr[reg16::SP] = prev_sp;
            self.v25.write_ram_u16(cur_base + bank_off::SS, prev_ss);
            self.v25.write_ram_u16(cur_base + bank_off::SP, prev_sp);
        }
        16
    }

    /// Execute `MOVSPB` (`0x0F 0x95`): copy current `SS` and `SP` into `target_bank` (`0..=7`)
    /// before a bank switch.
    pub(crate) fn v25_movspb(&mut self, target_bank: u8) -> u32 {
        let dst_base = usize::from(target_bank & 7) * 32;
        self.v25.write_ram_u16(dst_base + bank_off::SS, self.sreg[seg::SS]);
        self.v25.write_ram_u16(dst_base + bank_off::SP, self.gpr[reg16::SP]);
        11
    }

    /// Execute `FINT` (`0x0F 0x92`): clear the highest-priority (lowest bit index) set bit in `ISPR`.
    pub(crate) fn v25_fint(&mut self) -> u32 {
        let ispr = self.v25.sfr[sfr::ISPR as usize];
        self.v25.sfr[sfr::ISPR as usize] = ispr & ispr.wrapping_sub(1);
        2
    }

    /// Execute `BTCLR` (`0x0F 0x9C`): test `bit` (`0..=7`) in SFR `sfr_off`; if set, clear it
    /// and branch relative by `disp8` without modifying PSW flags.
    pub(crate) fn v25_btclr<B: Bus>(
        &mut self,
        bus: &mut B,
        sfr_off: u8,
        bit: u8,
        disp8: i8,
    ) -> u32 {
        let mask = 1u8 << (bit & 7);
        let val = self.read_v25_sfr(bus, sfr_off);
        if (val & mask) != 0 {
            self.write_v25_sfr(bus, sfr_off, val & !mask);
            self.ip = self.ip.wrapping_add(disp8 as i16 as u16);
            15
        } else {
            11
        }
    }

    /// Execute `STOP` (`0x0F 0x9E`): enter standby stop mode (halts CPU and freezes timers until
    /// woken by NMI or an unmasked external interrupt).
    pub(crate) fn v25_stop(&mut self) -> u32 {
        self.v25_flush_timers();
        self.halted = true;
        self.v25.stopped = true;
        2
    }

    // ------------------------------------------------------------------------
    // Parallel I/O port helpers
    // ------------------------------------------------------------------------

    fn read_io_port<B: Bus>(&self, bus: &mut B, port_idx: u8) -> u8 {
        let (latch, mode) = match port_idx {
            0 => (self.v25.sfr[sfr::P0 as usize], self.v25.sfr[sfr::PM0 as usize]),
            1 => (self.v25.sfr[sfr::P1 as usize], self.v25.sfr[sfr::PM1 as usize]),
            _ => (self.v25.sfr[sfr::P2 as usize], self.v25.sfr[sfr::PM2 as usize]),
        };
        let ext = if mode != 0 { bus.read_port(port_idx) } else { 0 };
        (ext & mode) | (latch & !mode)
    }

    // ------------------------------------------------------------------------
    // Dual 16-bit timers and time base counter
    // ------------------------------------------------------------------------

    /// Advance V25/V35 internal timers (`TM0`/`MD0`/`TM1`) and time base counter by `cycles`
    /// CPU clock cycles.
    #[inline(always)]
    pub(crate) fn v25_tick_timers(&mut self, cycles: u32) {
        if self.v25.stopped || !self.v25.timers_active || cycles == 0 {
            return;
        }
        let acc = self.v25.timer_accum.saturating_add(cycles);
        self.v25.timer_accum = acc;
        if acc >= self.v25.next_timer_event {
            self.v25_flush_timers();
        }
    }

    /// Applies any deferred timer cycles and recomputes `next_timer_event`.
    #[inline]
    pub(crate) fn v25_flush_timers(&mut self) {
        let acc = self.v25.timer_accum;
        if acc == 0 {
            return;
        }
        self.v25.timer_accum = 0;
        self.v25_tick_timers_slow(acc);
        self.v25.refresh_timers_active();
    }

    #[inline(always)]
    fn div_rem_prescale(total: u32, div: u32) -> (u32, u16) {
        if total < div {
            (0, total as u16)
        } else if div == 128 {
            (total >> 7, (total & 127) as u16)
        } else if total < (div << 1) {
            (1, (total - div) as u16)
        } else {
            (total / div, (total % div) as u16)
        }
    }

    fn v25_tick_timers_slow(&mut self, cycles: u32) {
        // --- Timer 0 (TM0 + optional MD0 in one-shot / dual countdown mode) ---
        let tmc0 = self.v25.sfr[sfr::TMC0 as usize];
        let oneshot0 = (tmc0 & 0x03) == 0x03;

        if (tmc0 & 0x80) != 0 {
            let div: u32 = if (tmc0 & 0x40) != 0 {
                128
            } else if oneshot0 {
                12
            } else {
                6
            };
            let total = u32::from(self.v25.tm0_prescale) + cycles;
            let (ticks, rem) = Self::div_rem_prescale(total, div);
            self.v25.tm0_prescale = rem;
            if ticks != 0 {
                self.advance_tm0(ticks, oneshot0);
            }
        }

        if oneshot0 && (tmc0 & 0x20) != 0 {
            let div: u32 = if (tmc0 & 0x10) != 0 { 128 } else { 12 };
            let total = u32::from(self.v25.md0_prescale) + cycles;
            let (ticks, rem) = Self::div_rem_prescale(total, div);
            self.v25.md0_prescale = rem;
            if ticks != 0 {
                self.advance_md0_oneshot(ticks);
            }
        }

        // --- Timer 1 (TM1, interval reload from MD1, generates INTTU2 / TMIC2) ---
        let tmc1 = self.v25.sfr[sfr::TMC1 as usize];
        if (tmc1 & 0x80) != 0 {
            let div: u32 = if (tmc1 & 0x40) != 0 { 128 } else { 6 };
            let total = u32::from(self.v25.tm1_prescale) + cycles;
            let (ticks, rem) = Self::div_rem_prescale(total, div);
            self.v25.tm1_prescale = rem;
            if ticks != 0 {
                self.advance_tm1(ticks);
            }
        }

        // --- Time base counter (INTTB / TBIC, overflows every 2^20 CPU cycles) ---
        if (self.v25.sfr[sfr::PRC as usize] & 0x04) != 0 {
            let next_tb = self.v25.tb_cycles.wrapping_add(cycles);
            if next_tb >= TIME_BASE_PERIOD {
                self.v25.tb_cycles = next_tb & (TIME_BASE_PERIOD - 1);
                self.raise_v25_irq(V25Irq::TimeBase);
            } else {
                self.v25.tb_cycles = next_tb;
            }
        }
    }

    fn advance_tm0(&mut self, mut ticks: u32, oneshot: bool) {
        if oneshot {
            let rem = if self.v25.tm0 == 0 { 0x1_0000u32 } else { u32::from(self.v25.tm0) };
            if ticks >= rem {
                self.v25.tm0 = 0;
                self.v25.sfr[sfr::TMC0 as usize] &= !0x80; // stop TM0 on one-shot completion
                self.v25.refresh_timers_active();
                self.raise_v25_irq(V25Irq::Timer0);
            } else {
                self.v25.tm0 = (rem - ticks) as u16;
            }
            return;
        }

        let reload = if self.v25.md0 == 0 { 0x1_0000u32 } else { u32::from(self.v25.md0) };
        let cur = if self.v25.tm0 == 0 { 0x1_0000u32 } else { u32::from(self.v25.tm0) };
        if ticks >= cur {
            ticks -= cur;
            self.raise_v25_irq(V25Irq::Timer0);
            let rem = ticks % reload;
            self.v25.tm0 = if rem == 0 { self.v25.md0 } else { (reload - rem) as u16 };
        } else {
            self.v25.tm0 = (cur - ticks) as u16;
        }
    }

    fn advance_md0_oneshot(&mut self, ticks: u32) {
        let rem = if self.v25.md0 == 0 { 0x1_0000u32 } else { u32::from(self.v25.md0) };
        if ticks >= rem {
            self.v25.md0 = 0;
            self.v25.sfr[sfr::TMC0 as usize] &= !0x20; // stop MD0 on one-shot completion
            self.v25.refresh_timers_active();
            self.raise_v25_irq(V25Irq::Timer1);
        } else {
            self.v25.md0 = (rem - ticks) as u16;
        }
    }

    fn advance_tm1(&mut self, mut ticks: u32) {
        let reload = if self.v25.md1 == 0 { 0x1_0000u32 } else { u32::from(self.v25.md1) };
        let cur = if self.v25.tm1 == 0 { 0x1_0000u32 } else { u32::from(self.v25.tm1) };
        if ticks >= cur {
            ticks -= cur;
            self.raise_v25_irq(V25Irq::Timer2);
            let rem = ticks % reload;
            self.v25.tm1 = if rem == 0 { self.v25.md1 } else { (reload - rem) as u16 };
        } else {
            self.v25.tm1 = (cur - ticks) as u16;
        }
    }

    // ------------------------------------------------------------------------
    // Internal interrupt controller arbitration and dispatch
    // ------------------------------------------------------------------------

    /// Poll the highest-priority eligible pending V25/V35 internal interrupt.
    ///
    /// Returns `Some((irq, priority, bank_switch))` when an unmasked request has strictly higher
    /// priority (lower numerical value `0..=7`) than every active bit in `ISPR`.
    #[inline(always)]
    pub(crate) fn v25_poll_pending_irq(&self) -> Option<(V25Irq, u8, bool)> {
        if self.v25.irq_ready_mask == 0 {
            return None;
        }
        self.v25_poll_pending_irq_slow()
    }

    fn v25_poll_pending_irq_slow(&self) -> Option<(V25Irq, u8, bool)> {
        let ispr = self.v25.sfr[sfr::ISPR as usize];
        let min_in_service = if ispr == 0 { 8u8 } else { ispr.trailing_zeros() as u8 };

        let mut best: Option<(V25Irq, u8, bool)> = None;
        let mut mask = self.v25.irq_ready_mask;
        while mask != 0 {
            let idx = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            let irq = V25Irq::ALL_BY_PRIORITY[idx];
            let ic = self.v25.sfr[irq.sfr_offset() as usize];
            let prio = match irq.priority_sfr_offset() {
                Some(off) => self.v25.sfr[off as usize] & ic_bit::PR_MASK,
                None => 7,
            };
            if prio >= min_in_service {
                continue;
            }
            let better = match best {
                None => true,
                Some((_, best_prio, _)) => prio < best_prio,
            };
            if better {
                let bank_switch = (ic & ic_bit::MS) == 0 && (ic & ic_bit::BK) != 0;
                best = Some((irq, prio, bank_switch));
                if prio == 0 {
                    // Priority 0 in fixed tie-break order cannot be beaten.
                    break;
                }
            }
        }
        best
    }

    /// Service an accepted V25/V35 internal interrupt (clearing its `IF` flag, setting its
    /// priority bit in `ISPR`, recording `IRQS`, and entering either register-bank-switching
    /// mode or standard vectored interrupt mode).
    pub(crate) fn v25_service_irq<B: Bus>(
        &mut self,
        bus: &mut B,
        irq: V25Irq,
        prio: u8,
        bank_switch: bool,
    ) -> u32 {
        self.v25.sfr[irq.sfr_offset() as usize] &= !ic_bit::IF;
        self.v25.irq_ready_mask &= !irq.mask_bit();
        self.v25.sfr[sfr::ISPR as usize] |= 1u8 << (prio & 7);
        self.v25.sfr[sfr::IRQS as usize] = irq.vector();
        self.halted = false;
        self.v25.stopped = false;

        if bank_switch { self.v25_brkcs(prio) } else { self.interrupt(bus, irq.vector()) }
    }
}

#[cfg(test)]
mod tests {
    use forge_state::{StateIo, Stateful};

    use super::*;
    use crate::{Model, V30, flag, reg16, seg};

    struct V25TestBus {
        ram: Vec<u8>,
        port_in: [u8; 4],
        port_writes: Vec<(u8, u8)>,
        op_xor: u8,
        op_fetches: Vec<u32>,
        operand_fetches: Vec<u32>,
        pending_irq: Option<u8>,
        pending_nmi: bool,
    }

    impl V25TestBus {
        fn new() -> Self {
            Self {
                ram: vec![0; 1 << 20],
                port_in: [0xFF; 4],
                port_writes: Vec::new(),
                op_xor: 0,
                op_fetches: Vec::new(),
                operand_fetches: Vec::new(),
                pending_irq: None,
                pending_nmi: false,
            }
        }

        fn load(&mut self, addr: u32, bytes: &[u8]) {
            let a = addr as usize;
            self.ram[a..a + bytes.len()].copy_from_slice(bytes);
        }

        fn set_ivt(&mut self, vec: u8, cs: u16, ip: u16) {
            let a = usize::from(vec) * 4;
            let [ip_lo, ip_hi] = ip.to_le_bytes();
            let [cs_lo, cs_hi] = cs.to_le_bytes();
            self.ram[a] = ip_lo;
            self.ram[a + 1] = ip_hi;
            self.ram[a + 2] = cs_lo;
            self.ram[a + 3] = cs_hi;
        }
    }

    impl Bus for V25TestBus {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.ram[(addr & 0xF_FFFF) as usize]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            self.ram[(addr & 0xF_FFFF) as usize] = val;
        }

        fn fetch_u8(&mut self, addr: u32) -> u8 {
            let p = addr & 0xF_FFFF;
            self.operand_fetches.push(p);
            self.ram[p as usize]
        }

        fn fetch_op_u8(&mut self, addr: u32) -> u8 {
            let p = addr & 0xF_FFFF;
            self.op_fetches.push(p);
            self.ram[p as usize] ^ self.op_xor
        }

        fn read_port(&mut self, port_idx: u8) -> u8 {
            self.port_in.get(usize::from(port_idx)).copied().unwrap_or(0xFF)
        }

        fn write_port(&mut self, port_idx: u8, val: u8) {
            self.port_writes.push((port_idx, val));
        }

        fn poll_irq(&mut self) -> Option<u8> {
            self.pending_irq
        }

        fn ack_irq(&mut self, _vec: u8) {
            self.pending_irq = None;
        }

        fn poll_nmi(&mut self) -> bool {
            self.pending_nmi
        }

        fn ack_nmi(&mut self) {
            self.pending_nmi = false;
        }
    }

    #[test]
    fn fetch_op_u8_separates_opcodes_and_prefixes_from_operands() {
        let key = 0xA5u8;
        let mut bus = V25TestBus::new();
        bus.op_xor = key;
        let mut cpu = V30::v35();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.sreg[seg::ES] = 0x1000;
        cpu.ip = 0x0100;
        cpu.gpr[reg16::BX] = 0x0020;

        // Data at ES:[BX+0x04] = 0x10024 -> 0xBEEF
        bus.load(0x10024, &[0xEF, 0xBE]);

        // Program at 0x0100 (only prefixes and primary native opcodes are XORed;
        // 0x0F secondary bytes, operands, and 8080-mode fetches stay unencrypted):
        // 0x0100: ES: (0x26^k) MOV AX, [BX+0x04] (0x8B^k, modrm 0x47, disp8 0x04)
        // 0x0104: MOV CX, 0x1234 (0xB9^k, imm16 0x34, 0x12)
        // 0x0107: BTCLR FLAG, 3, +2 (0x0F^k, 0x9C, sfr 0xEA, bit 0x03, disp8 0x02)
        // 0x010C: NOP (skipped by BTCLR)
        // 0x010D: NOP (skipped by BTCLR)
        // 0x010E: JMP FAR 0x2000:0x0050 (0xEA^k, ip 0x50,0x00, cs 0x00,0x20)
        bus.load(
            0x0100,
            &[
                0x26 ^ key,
                0x8B ^ key,
                0x47,
                0x04,
                0xB9 ^ key,
                0x34,
                0x12,
                0x0F ^ key,
                0x9C,
                sfr::FLAG,
                0x03,
                0x02,
                0x90 ^ key,
                0x90 ^ key,
                0xEA ^ key,
                0x50,
                0x00,
                0x00,
                0x20,
            ],
        );
        cpu.write_v25_sfr(&mut bus, sfr::FLAG, 1 << 3);

        cpu.step(&mut bus); // ES: MOV AX, [BX+4]
        assert_eq!(cpu.r16(reg16::AX), 0xBEEF);

        cpu.step(&mut bus); // MOV CX, 0x1234
        assert_eq!(cpu.r16(reg16::CX), 0x1234);

        cpu.step(&mut bus); // BTCLR FLAG, 3, +2
        assert_eq!(cpu.read_v25_sfr(&mut bus, sfr::FLAG), 0);
        assert_eq!(cpu.ip, 0x010E);

        cpu.step(&mut bus); // JMP FAR 2000:0050
        assert_eq!(cpu.sreg[seg::CS], 0x2000);
        assert_eq!(cpu.ip, 0x0050);

        // Verify exact opcode vs operand address separation (0x0108 = 0x0F secondary byte
        // goes through fetch_u8, NOT fetch_op_u8).
        assert_eq!(bus.op_fetches, vec![0x0100, 0x0101, 0x0104, 0x0107, 0x010E]);
        assert_eq!(
            bus.operand_fetches,
            vec![
                0x0102, 0x0103, 0x0105, 0x0106, 0x0108, 0x0109, 0x010A, 0x010B, 0x010F, 0x0110,
                0x0111, 0x0112
            ]
        );

        // Also verify 8080 emulation mode (MD=0) fallback fetches go through fetch_u8
        // (unencrypted), not fetch_op_u8.
        bus.op_fetches.clear();
        bus.operand_fetches.clear();
        cpu.sreg[seg::SS] = 0x0000;
        cpu.gpr[reg16::SP] = 0x0400;
        // Vector 0x40 -> 0x0000:0x0200
        bus.load(0x0100, &[0x00, 0x02, 0x00, 0x00]);
        // At 0x2000:0x0050: BRKEM 0x40 (0x0F^k, 0xFF, 0x40)
        bus.load(0x20050, &[0x0F ^ key, 0xFF, 0x40]);
        // At 0x0000:0x0200 (8080 mode, unencrypted): RETEM (0xED, 0xFD)
        bus.load(0x0200, &[0xED, 0xFD]);

        cpu.step(&mut bus); // BRKEM 0x40 enters 8080 mode (MD=0)
        assert_eq!(cpu.flags & flag::MD, 0);
        assert_eq!(cpu.sreg[seg::CS], 0x0000);
        assert_eq!(cpu.ip, 0x0200);

        cpu.step(&mut bus); // RETEM returns to native mode (MD=1)
        assert_ne!(cpu.flags & flag::MD, 0);
        assert_eq!(cpu.sreg[seg::CS], 0x2000);
        assert_eq!(cpu.ip, 0x0053);

        // Only BRKEM's primary 0x0F used fetch_op_u8; 0xFF, 0x40, and 8080 RETEM (0xED, 0xFD)
        // all used fetch_u8.
        assert_eq!(bus.op_fetches, vec![0x20050]);
        assert_eq!(bus.operand_fetches, vec![0x20051, 0x20052, 0x0200, 0x0201]);
    }

    #[test]
    fn v25_idb_internal_ram_sfr_window_and_relocation() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v25();
        assert_eq!(cpu.idb(), 0xFF);
        assert_eq!(cpu.register_bank(), 7);
        assert_eq!(cpu.prc(), 0x4E);
        assert_eq!(cpu.prc_clock_divider(), 8);

        // External memory behind default IDA window (0xFFE00..=0xFFFFF).
        bus.write_u8(0xFFE00, 0x5A);
        bus.write_u8(0xFFF00, 0x77);
        bus.write_u8(0x42E00, 0x99);

        // Live register bank 7 AW (AX) sits at Bank 7 + 0x1E = offset 0xFE -> phys 0xFFEFE..=0xFFEFF.
        cpu.sreg[seg::DS] = 0xFF00;
        cpu.gpr[reg16::AX] = 0x1234;
        assert_eq!(cpu.mem_read_u16(&mut bus, seg::DS, 0x0EFE), 0x1234);

        // Writing through memory into active bank updates live AX immediately.
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0EFE, 0xCAFE);
        assert_eq!(cpu.gpr[reg16::AX], 0xCAFE);
        // External RAM underneath was not touched.
        assert_eq!(bus.read_u8(0xFFEFE), 0x00);

        // Disabling RAMEN (PRC bit 6 = 0) exposes external RAM at IDB:E00..=EFF while keeping SFRs.
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0FEB, 0x0E);
        assert_eq!(cpu.prc(), 0x0E);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0E00), 0x5A);
        // Re-enable RAMEN via SFR at 0xFFFEB (still mapped!).
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0FEB, 0x4E);
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0E00, 0x33);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0E00), 0x33);
        assert_eq!(bus.read_u8(0xFFE00), 0x5A);

        // Relocate IDB to 0x42 via SFR 0xFFFFF: internal data area moves to 0x42E00..=0x42FFF.
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0FFF, 0x42);
        assert_eq!(cpu.idb(), 0x42);
        // Old 0xFFE00 and 0xFFF00 now hit external bus.
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0E00), 0x5A);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F00), 0x77);
        // New 0x42E00 hits internal RAM (0x33) and 0x42FFF reads IDB (0x42).
        cpu.sreg[seg::DS] = 0x4200;
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0E00), 0x33);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0FFF), 0x42);

        // Non-V25 Model::V30 does not intercept 0xFFE00..=0xFFFFF.
        let v30 = V30::new();
        assert_eq!(v30.mem_read_u8(&mut bus, seg::CS, 0x0000), 0x00);
        let mut v30_check = V30::with_model(Model::V30);
        v30_check.sreg[seg::DS] = 0xFF00;
        assert_eq!(v30_check.mem_read_u8(&mut bus, seg::DS, 0x0E00), 0x5A);
        assert_eq!(v30_check.mem_read_u8(&mut bus, seg::DS, 0x0F00), 0x77);
    }

    #[test]
    fn v25_brkcs_retrbi_movspa_movspb_and_tsksw_work() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v25();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.sreg[seg::DS] = 0xFF00;
        cpu.sreg[seg::SS] = 0x6000;
        cpu.gpr[reg16::SP] = 0x0400;
        cpu.gpr[reg16::AX] = 0x0002; // Target bank 2
        cpu.gpr[reg16::BX] = 0xDEAD;
        cpu.ip = 0x0100;
        cpu.set_flags(flag::IF | flag::CF | flag::F0 | flag::F1);

        // Configure Bank 2 in internal RAM (offset 2*32 = 0x40 -> 0xFFE40..=0xFFE5F):
        // Vector PC (+0x02) = 0x0200, PS (+0x0C) = 0x0000, DS0 (+0x08) = 0x2222, AW (+0x1E) = 0xCAFE
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E42, 0x0200);
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E48, 0x2222);
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E4C, 0x0000);
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E5E, 0xCAFE);

        // Main program at 0x0100 (Bank 7):
        // 0x0100: MOVSPB AX (0F 95 F8) -> copies SS=0x6000, SP=0x0400 into Bank 2
        // 0x0103: MOV SP, 0x0800 (BC 00 08)
        // 0x0106: BRKCS AX (0F 2D C0) -> switches to Bank 2 at 0x0000:0x0200
        // 0x0109: NOP (return point after RETRBI)
        bus.load(0x0100, &[0x0F, 0x95, 0xF8, 0xBC, 0x00, 0x08, 0x0F, 0x2D, 0xC0, 0x90]);

        // Bank 2 handler at 0x0200:
        // 0x0200: MOVSPA (0F 25) -> pulls Bank 7's updated SS=0x6000, SP=0x0800
        // 0x0202: RETRBI (0F 91) -> returns to Bank 7 at 0x0109 with original flags
        bus.load(0x0200, &[0x0F, 0x25, 0x0F, 0x91]);

        cpu.step(&mut bus); // MOVSPB AX
        assert_eq!(cpu.mem_read_u16(&mut bus, seg::DS, 0x0E4A), 0x6000);
        assert_eq!(cpu.mem_read_u16(&mut bus, seg::DS, 0x0E56), 0x0400);

        cpu.step(&mut bus); // MOV SP, 0x0800
        assert_eq!(cpu.gpr[reg16::SP], 0x0800);

        cpu.step(&mut bus); // BRKCS AX
        assert_eq!(cpu.register_bank(), 2);
        assert_eq!(cpu.ip, 0x0200);
        assert_eq!(cpu.sreg[seg::CS], 0x0000);
        assert_eq!(cpu.sreg[seg::DS], 0x2222);
        assert_eq!(cpu.gpr[reg16::AX], 0xCAFE);
        assert_eq!(cpu.sreg[seg::SS], 0x6000);
        assert_eq!(cpu.gpr[reg16::SP], 0x0400);
        assert!(!cpu.has_flag(flag::IF));
        assert!(!cpu.has_flag(flag::TF));

        // Verify SAHF and POPF preserve RB2..RB0 (bank 2) on V25/V35.
        cpu.set_r8(4, 0xFF); // AH = 0xFF
        cpu.set_flags(flag::ZF | flag::F0);
        assert_eq!(cpu.register_bank(), 2);
        assert!(cpu.has_flag(flag::F0));

        cpu.step(&mut bus); // MOVSPA
        assert_eq!(cpu.sreg[seg::SS], 0x6000);
        assert_eq!(cpu.gpr[reg16::SP], 0x0800);

        cpu.step(&mut bus); // RETRBI
        assert_eq!(cpu.register_bank(), 7);
        assert_eq!(cpu.ip, 0x0109);
        assert_eq!(cpu.gpr[reg16::BX], 0xDEAD);
        assert!(cpu.has_flag(flag::IF));
        assert!(cpu.has_flag(flag::CF));
        assert!(cpu.has_flag(flag::F0));
        assert!(cpu.has_flag(flag::F1));

        // Test TSKSW to Bank 1 and back.
        cpu.sreg[seg::DS] = 0xFF00;
        // Bank 1 (offset 0x20): Save PSW (+0x04) = 0x9042, Save PC (+0x06) = 0x0300, PS (+0x0C) = 0, AW = 0x7777
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E24, flag::MD | flag::IBRK | flag::ZF);
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E26, 0x0300);
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E2C, 0x0000);
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E3E, 0x7777);
        cpu.gpr[reg16::CX] = 1;
        bus.load(0x0109, &[0x0F, 0x94, 0xF9]); // TSKSW CX
        cpu.step(&mut bus);
        assert_eq!(cpu.register_bank(), 1);
        assert_eq!(cpu.ip, 0x0300);
        assert_eq!(cpu.gpr[reg16::AX], 0x7777);
        assert!(cpu.has_flag(flag::ZF));
    }

    #[test]
    fn v25_btclr_tests_clears_and_branches_without_modifying_flags() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v35();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.ip = 0x0100;
        cpu.set_flags(flag::CF | flag::ZF | flag::OF);
        let orig_flags = cpu.flags;

        // Set bit 7 (IF) in TMIC0 while keeping MK=1 so it doesn't fire as an IRQ.
        cpu.write_v25_sfr(&mut bus, sfr::TMIC0, ic_bit::IF | ic_bit::MK | 3);

        // 0x0100: BTCLR TMIC0, 7, +5 (jumps from 0x0105 -> 0x010A)
        // 0x010A: BTCLR TMIC0, 7, +5 (now bit 7 is 0 -> falls through to 0x010F)
        bus.load(0x0100, &[0x0F, 0x9C, sfr::TMIC0, 7, 5]);
        bus.load(0x010A, &[0x0F, 0x9C, sfr::TMIC0, 7, 5]);

        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x010A);
        assert_eq!(cpu.read_v25_sfr(&mut bus, sfr::TMIC0), ic_bit::MK | 3);
        assert_eq!(cpu.flags, orig_flags);

        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x010F);
        assert_eq!(cpu.read_v25_sfr(&mut bus, sfr::TMIC0), ic_bit::MK | 3);
        assert_eq!(cpu.flags, orig_flags);
    }

    #[test]
    fn v25_timers_priority_nesting_and_fint_work() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v25();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.sreg[seg::SS] = 0x2000;
        cpu.gpr[reg16::SP] = 0x0100;
        cpu.ip = 0x0100;
        cpu.set_flags(flag::IF);

        // IVT entries:
        // Vector 25 (INTP1, priority 2)        -> 0x0000:0x0200
        // Vector 30 (INTTU2 / TM1, priority 5) -> 0x0000:0x0300
        // Vector 24 (INTP0, priority 6)        -> 0x0000:0x0400
        bus.set_ivt(V25Irq::Intp1.vector(), 0x0000, 0x0200);
        bus.set_ivt(V25Irq::Timer2.vector(), 0x0000, 0x0300);
        bus.set_ivt(V25Irq::Intp0.vector(), 0x0000, 0x0400);

        // Main loop: NOPs at 0x0100..0x0140
        bus.load(0x0100, &[0x90; 64]);
        // ISR 25 (INTP1, prio 2): INC AX (0x40), FINT (0F 92), IRET (0xCF)
        bus.load(0x0200, &[0x40, 0x0F, 0x92, 0xCF]);
        // ISR 30 (TM1, prio 5): STI (0xFB), NOPs (allow INTP1 prio 2 to nest!), FINT (0F 92), IRET (0xCF)
        bus.load(0x0300, &[0xFB, 0x90, 0x90, 0x90, 0x90, 0x90, 0x90, 0x0F, 0x92, 0xCF]);
        // ISR 24 (INTP0, prio 6): INC BX (0x43), FINT (0F 92), IRET (0xCF)
        bus.load(0x0400, &[0x43, 0x0F, 0x92, 0xCF]);

        // Program TM1 (4 ticks * 6 = 24 cycles); timer group priority 5 comes from TMIC0.
        cpu.write_v25_sfr(&mut bus, sfr::MD1_LO, 4);
        cpu.write_v25_sfr(&mut bus, sfr::MD1_HI, 0);
        cpu.write_v25_sfr(&mut bus, sfr::TMIC0, ic_bit::MK | 5); // timer group priority 5
        cpu.write_v25_sfr(&mut bus, sfr::TMIC2, 0x07); // unmasked (inherits prio 5 from TMIC0)
        cpu.write_v25_sfr(&mut bus, sfr::TMC1, 0x80); // start TM1, fclk/6

        cpu.write_v25_sfr(&mut bus, sfr::EXIC1, 2); // unmasked, priority 2
        cpu.write_v25_sfr(&mut bus, sfr::EXIC0, 6); // unmasked, priority 6

        // Run until TM1 (prio 5) fires.
        for _ in 0..30 {
            cpu.step(&mut bus);
            if cpu.ip == 0x0300 {
                break;
            }
        }
        assert_eq!(cpu.ip, 0x0300);
        assert_eq!(cpu.ispr(), 1 << 5);

        // Queue lower-priority INTP0 (prio 6) and higher-priority INTP1 (prio 2).
        cpu.raise_v25_irq(V25Irq::Intp0);
        cpu.raise_v25_irq(V25Irq::Intp1);

        // Execute STI inside ISR 30; INTP1 (prio 2) MUST preempt ISR 30 after the 1-instruction
        // STI shadow, while INTP0 (prio 6) stays blocked until ISPR bit 5 clears.
        cpu.step(&mut bus); // STI
        cpu.step(&mut bus); // NOP (shadow)
        cpu.step(&mut bus); // Preempted by INTP1 (prio 2)!
        assert_eq!(cpu.ip, 0x0200);
        assert_eq!(cpu.ispr(), (1 << 5) | (1 << 2));
        assert_eq!(cpu.gpr[reg16::BX], 0); // prio 6 still blocked!

        cpu.step(&mut bus); // INC AX
        assert_eq!(cpu.gpr[reg16::AX], 1);
        cpu.step(&mut bus); // FINT -> clears highest-priority bit (bit 2)
        assert_eq!(cpu.ispr(), 1 << 5);
        cpu.step(&mut bus); // IRET back to ISR 30

        // Stop TM1 and mask TMIC2 so we cleanly finish ISR 30 and observe INTP0 (prio 6).
        cpu.write_v25_sfr(&mut bus, sfr::TMC1, 0x00);
        cpu.write_v25_sfr(&mut bus, sfr::TMIC2, ic_bit::MK | 7);

        for _ in 0..16 {
            cpu.step(&mut bus);
            if cpu.ip == 0x0400 {
                break;
            }
        }
        assert_eq!(cpu.ip, 0x0400);
        assert_eq!(cpu.ispr(), 1 << 6);
        cpu.step(&mut bus); // INC BX
        cpu.step(&mut bus); // FINT
        assert_eq!(cpu.ispr(), 0);
        assert_eq!(cpu.gpr[reg16::BX], 1);
    }

    #[test]
    fn v25_oneshot_timer0_and_md0_generate_inttu0_and_inttu1() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v25();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.ip = 0x0100;
        bus.load(0x0100, &[0x90; 64]);

        // One-shot mode (MOD=11): TM0 starts from MD0 (2 ticks * 12 = 24 cycles), MD0 counts down
        // from 2 ticks * 12 = 24 cycles independently. Keep MK=1 to inspect IF flags cleanly.
        cpu.write_v25_sfr(&mut bus, sfr::MD0_LO, 2);
        cpu.write_v25_sfr(&mut bus, sfr::MD0_HI, 0);
        cpu.write_v25_sfr(&mut bus, sfr::TMC0, 0xA3); // TS0=1, MS0=1, MOD=11, fclk/12

        for _ in 0..24 {
            cpu.step(&mut bus);
        }
        assert_ne!(cpu.read_v25_sfr(&mut bus, sfr::TMIC0) & ic_bit::IF, 0);
        assert_ne!(cpu.read_v25_sfr(&mut bus, sfr::TMIC1) & ic_bit::IF, 0);
        // Both one-shot start bits cleared automatically.
        assert_eq!(cpu.read_v25_sfr(&mut bus, sfr::TMC0) & 0xA0, 0);
    }

    #[test]
    fn v25_register_bank_interrupt_and_intp_edge_detection() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v35();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.sreg[seg::DS] = 0xFF00;
        cpu.ip = 0x0100;
        cpu.set_flags(flag::IF);
        bus.load(0x0100, &[0x90, 0x90]);

        // Set up Bank 3 (offset 3*32 = 0x60) for register-bank-switching INTP0 (priority 3).
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E62, 0x0250); // Vector PC (+0x02)
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E6C, 0x0000); // PS
        cpu.mem_write_u16(&mut bus, seg::DS, 0x0E7E, 0x4444); // AW
        bus.load(0x0250, &[0x0F, 0x92, 0x0F, 0x91]); // FINT; RETRBI

        cpu.write_v25_sfr(&mut bus, sfr::EXIC0, ic_bit::BK | 3); // unmasked, bank-switch, prio 3

        cpu.set_intp(0, true);
        cpu.step(&mut bus); // Services INTP0 via register bank 3
        assert_eq!(cpu.register_bank(), 3);
        assert_eq!(cpu.ip, 0x0250);
        assert_eq!(cpu.gpr[reg16::AX], 0x4444);
        assert_eq!(cpu.ispr(), 1 << 3);
        // Verify Save PSW (+0x04) and Save PC (+0x06) inside Bank 3 internal RAM.
        assert_eq!(cpu.v25.read_ram_u16(0x60 + 0x06), 0x0100);
        assert_ne!(cpu.v25.read_ram_u16(0x60 + 0x04) & flag::IF, 0);

        cpu.step(&mut bus); // FINT
        assert_eq!(cpu.ispr(), 0);
        cpu.step(&mut bus); // RETRBI
        assert_eq!(cpu.register_bank(), 7);
        assert_eq!(cpu.ip, 0x0100);
        assert!(cpu.has_flag(flag::IF));

        // Verify shared group priority: TMIC0=0x43 (MK=1, PR=3) + TMIC2=0x17 (MK=0, BK=1, PR=7)
        // must dispatch Timer2 at priority 3 (Bank 3), not Bank 7.
        cpu.write_v25_sfr(&mut bus, sfr::TMIC0, 0x43);
        cpu.write_v25_sfr(&mut bus, sfr::TMIC2, 0x17);
        cpu.raise_v25_irq(V25Irq::Timer2);
        cpu.step(&mut bus);
        assert_eq!(cpu.register_bank(), 3);
        assert_eq!(cpu.ip, 0x0250);
        assert_eq!(cpu.ispr(), 1 << 3);
        cpu.step(&mut bus); // FINT
        cpu.step(&mut bus); // RETRBI
        assert_eq!(cpu.register_bank(), 7);
        assert_eq!(cpu.ip, 0x0100);
        assert_eq!(cpu.ispr(), 0);

        // Verify secondary DMA and serial IRQs also inherit their primary group priority.
        cpu.write_v25_sfr(&mut bus, sfr::DIC0, ic_bit::MK | 2);
        cpu.write_v25_sfr(&mut bus, sfr::DIC1, 0x07);
        cpu.raise_v25_irq(V25Irq::Dma1);
        assert_eq!(cpu.v25_poll_pending_irq(), Some((V25Irq::Dma1, 2, false)));
        cpu.write_v25_sfr(&mut bus, sfr::DIC1, ic_bit::MK | 7);

        cpu.write_v25_sfr(&mut bus, sfr::SEIC0, ic_bit::MK | 4);
        cpu.write_v25_sfr(&mut bus, sfr::SRIC0, 0x07);
        cpu.raise_v25_irq(V25Irq::SerRx0);
        assert_eq!(cpu.v25_poll_pending_irq(), Some((V25Irq::SerRx0, 4, false)));
        cpu.write_v25_sfr(&mut bus, sfr::SRIC0, ic_bit::MK | 7);

        cpu.write_v25_sfr(&mut bus, sfr::SEIC1, ic_bit::MK | 1);
        cpu.write_v25_sfr(&mut bus, sfr::STIC1, 0x07);
        cpu.raise_v25_irq(V25Irq::SerTx1);
        assert_eq!(cpu.v25_poll_pending_irq(), Some((V25Irq::SerTx1, 1, false)));
        cpu.write_v25_sfr(&mut bus, sfr::STIC1, ic_bit::MK | 7);

        // Verify both-edge detection on INTP1 via INTM bits 5..=4 = 0b11.
        cpu.write_v25_sfr(&mut bus, sfr::INTM, 0b0011_0000);
        cpu.write_v25_sfr(&mut bus, sfr::EXIC1, ic_bit::MK | 4);
        cpu.set_intp(1, true);
        assert_ne!(cpu.read_v25_sfr(&mut bus, sfr::EXIC1) & ic_bit::IF, 0);
        cpu.write_v25_sfr(&mut bus, sfr::EXIC1, ic_bit::MK | 4); // clear IF
        cpu.set_intp(1, false);
        assert_ne!(cpu.read_v25_sfr(&mut bus, sfr::EXIC1) & ic_bit::IF, 0);
    }

    #[test]
    fn v25_parallel_io_ports_p0_p1_p2_and_pt_work() {
        let mut bus = V25TestBus::new();
        bus.port_in = [0x3C, 0x5A, 0x91, 0xE7];

        let mut cpu = V30::v25();
        cpu.sreg[seg::DS] = 0xFF00;

        // Default PM0..2 = 0xFF (all input): reads return Bus::read_port directly.
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F00), 0x3C);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F08), 0x5A);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F10), 0x91);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F38), 0xE7); // PT

        // Configure P0 low nibble input, high nibble output (PM0 = 0x0F), write P0 = 0xA5.
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0F01, 0x0F);
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0F02, 0x11); // PMC0
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0F00, 0xA5);

        assert_eq!(bus.port_writes, vec![(port::P0, 0xA5)]);
        assert_eq!(cpu.v25_port_latch(0), 0xA5);
        assert_eq!(cpu.v25_port_mode(0), 0x0F);
        assert_eq!(cpu.v25_port_ctrl(0), 0x11);
        // Mixed read: (0x3C & 0x0F) | (0xA5 & 0xF0) = 0xAC.
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F00), 0xAC);

        // PT is input-only: writes are ignored.
        cpu.mem_write_u8(&mut bus, seg::DS, 0x0F38, 0x00);
        assert_eq!(cpu.mem_read_u8(&mut bus, seg::DS, 0x0F38), 0xE7);
    }

    #[test]
    fn v25_stop_freezes_timers_and_wakes_on_intp() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v25();
        cpu.sreg[seg::CS] = 0x0000;
        cpu.sreg[seg::SS] = 0x1000;
        cpu.gpr[reg16::SP] = 0x0100;
        cpu.ip = 0x0100;
        cpu.set_flags(flag::IF);

        bus.set_ivt(V25Irq::Intp0.vector(), 0x0000, 0x0200);
        bus.load(0x0100, &[0x0F, 0x9E]); // STOP
        bus.load(0x0200, &[0x90]);

        // Start TM0 with 2 ticks * 6 = 12 cycles, unmasked.
        cpu.write_v25_sfr(&mut bus, sfr::MD0_LO, 2);
        cpu.write_v25_sfr(&mut bus, sfr::TMIC0, 1);
        cpu.write_v25_sfr(&mut bus, sfr::TMC0, 0x80);
        cpu.write_v25_sfr(&mut bus, sfr::EXIC0, 0);

        cpu.step(&mut bus); // STOP
        assert!(cpu.halted);
        assert!(cpu.is_stopped());

        // Step 50 cycles while stopped: timers stay frozen and TM0 does NOT fire.
        for _ in 0..50 {
            cpu.step(&mut bus);
        }
        assert!(cpu.is_stopped());
        assert_eq!(cpu.read_v25_sfr(&mut bus, sfr::TMIC0) & ic_bit::IF, 0);

        // External INTP0 wakes CPU out of STOP and enters vector 24.
        cpu.set_intp(0, true);
        cpu.step(&mut bus);
        assert!(!cpu.is_stopped());
        assert!(!cpu.halted);
        assert_eq!(cpu.ip, 0x0200);
    }

    #[test]
    fn v35_savestate_v2_roundtrip_and_v1_backward_compat() {
        let mut bus = V25TestBus::new();
        let mut cpu = V30::v35();
        cpu.gpr[reg16::AX] = 0x1234;
        cpu.sreg[seg::DS] = 0xFF00;
        cpu.write_v25_sfr(&mut bus, sfr::IDB, 0x80);
        cpu.write_v25_sfr(&mut bus, sfr::MD0_LO, 0x34);
        cpu.write_v25_sfr(&mut bus, sfr::MD0_HI, 0x12);
        cpu.write_v25_sfr(&mut bus, sfr::TMC0, 0x80);
        cpu.write_v25_ram(0x10, 0xAB);
        cpu.set_intp(2, true);
        cpu.v25_tick_timers(17);

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = V30::new();
        let mut rd = StateIo::load(bytes);
        restored.state(&mut rd);
        assert!(rd.failed().is_none());
        assert_eq!(restored, cpu);
        assert_eq!(restored.model(), Model::V35);
        assert_eq!(restored.idb(), 0x80);

        // Build a genuine V30C v1 savestate and confirm backward-compatible load.
        let mut v1_io = StateIo::save();
        v1_io.section(*b"V30C", 1, |io, _| {
            let mut tag = 1u8; // Model::V30
            tag.state(io);
            let mut gpr = [1u16, 2, 3, 4, 5, 6, 7, 8];
            gpr.state(io);
            let mut sreg = [0x10u16, 0x20, 0x30, 0x40];
            sreg.state(io);
            let mut ip = 0x0123u16;
            ip.state(io);
            let mut flags = flag::FIXED_ONE | flag::ZF;
            flags.state(io);
            let mut halted = false;
            halted.state(io);
            let mut irq_inhibit = false;
            irq_inhibit.state(io);
            let mut nmi_pending = false;
            nmi_pending.state(io);
            let mut cycles = 42u64;
            cycles.state(io);
            let mut prefetch = [0u8; 8];
            prefetch.state(io);
            let mut prefetch_cs = 0u16;
            prefetch_cs.state(io);
            let mut prefetch_ip = 0u16;
            prefetch_ip.state(io);
            let mut prefetch_pos = 0u8;
            prefetch_pos.state(io);
            let mut prefetch_len = 0u8;
            prefetch_len.state(io);
        });
        let v1_bytes = v1_io.into_bytes();

        let mut from_v1 = V30::v35();
        from_v1.set_idb(0x11);
        let mut rd_v1 = StateIo::load(v1_bytes);
        from_v1.state(&mut rd_v1);
        assert!(rd_v1.failed().is_none());
        assert_eq!(from_v1.model(), Model::V30);
        assert_eq!(from_v1.gpr, [1, 2, 3, 4, 5, 6, 7, 8]);
        assert_eq!(from_v1.sreg, [0x10, 0x20, 0x30, 0x40]);
        assert_eq!(from_v1.ip, 0x0123);
        assert_eq!(from_v1.cycles(), 42);
        assert_eq!(from_v1.idb(), 0xFF);
    }

    #[test]
    fn v35s_brkn_brks_and_iret_switch_software_guard_mode() {
        let key = 0x5Au8;
        let mut bus = V25TestBus::new();
        bus.op_xor = key;
        let mut cpu = V30::v35s();
        assert!(!cpu.is_8080_mode());
        assert_eq!(cpu.flags & flag::MD, 0);

        cpu.sreg[seg::CS] = 0x0000;
        cpu.sreg[seg::SS] = 0x0000;
        cpu.gpr[reg16::SP] = 0x2000;
        cpu.ip = 0x0400;

        // Vector 0x40 -> Normal (unencrypted) handler at 0x0000:0x0500
        bus.set_ivt(0x40, 0x0000, 0x0500);
        // Vector 0x41 -> Security (encrypted) handler at 0x0000:0x0600
        bus.set_ivt(0x41, 0x0000, 0x0600);

        // 0x0400 (Security mode, encrypted opcodes):
        //   BRKN 0x40 (0x63^key, 0x40)
        //   MOV AX, 0x9999 (0xB8^key, 0x99, 0x99)
        bus.ram[0x0400] = 0x63 ^ key;
        bus.ram[0x0401] = 0x40;
        bus.ram[0x0402] = 0xB8 ^ key;
        bus.ram[0x0403] = 0x99;
        bus.ram[0x0404] = 0x99;

        // 0x0500 (Normal mode, unencrypted opcodes):
        //   MOV BX, 0x1234 (0xBB, 0x34, 0x12)
        //   BRKS 0x41 (0xF1, 0x41)
        //   IRET (0xCF)
        bus.ram[0x0500] = 0xBB;
        bus.ram[0x0501] = 0x34;
        bus.ram[0x0502] = 0x12;
        bus.ram[0x0503] = 0xF1;
        bus.ram[0x0504] = 0x41;
        bus.ram[0x0505] = 0xCF;

        // 0x0600 (Security mode, encrypted opcodes):
        //   MOV CX, 0x5678 (0xB9^key, 0x78, 0x56)
        //   IRET (0xCF^key)
        bus.ram[0x0600] = 0xB9 ^ key;
        bus.ram[0x0601] = 0x78;
        bus.ram[0x0602] = 0x56;
        bus.ram[0x0603] = 0xCF ^ key;

        // 1. BRKN 0x40 -> enters Normal mode (MD=1) at 0x0500
        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x0500);
        assert_ne!(cpu.flags & flag::MD, 0);

        // 2. MOV BX, 0x1234 (unencrypted!)
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::BX], 0x1234);

        // 3. BRKS 0x41 -> enters Security mode (MD=0) at 0x0600
        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x0600);
        assert_eq!(cpu.flags & flag::MD, 0);

        // 4. MOV CX, 0x5678 (encrypted!)
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::CX], 0x5678);

        // 5. IRET -> returns to Normal mode (MD=1) at 0x0505
        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x0505);
        assert_ne!(cpu.flags & flag::MD, 0);

        // 6. IRET (unencrypted!) -> returns to Security mode (MD=0) at 0x0402
        cpu.step(&mut bus);
        assert_eq!(cpu.ip, 0x0402);
        assert_eq!(cpu.flags & flag::MD, 0);

        // 7. MOV AX, 0x9999 (encrypted!)
        cpu.step(&mut bus);
        assert_eq!(cpu.gpr[reg16::AX], 0x9999);

        // Savestate roundtrip preserves V35S model and MD flag.
        let mut io = StateIo::save();
        cpu.state(&mut io);
        let mut restored = V30::new();
        let mut rd = StateIo::load(io.into_bytes());
        restored.state(&mut rd);
        assert!(rd.failed().is_none());
        assert_eq!(restored.model(), Model::V35S);
        assert_eq!(restored.flags & flag::MD, 0);
    }
}
