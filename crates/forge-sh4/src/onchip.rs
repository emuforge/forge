//! SH-4 on-chip peripheral modules (`0xFF00_0000..=0xFFFF_FFFF`):
//! CCN, UBC, BSC, DMAC (4 channels), CPG, RTC, INTC, TMU (3 channels), and SCIF.

use std::collections::VecDeque;

/// One SH-4 DMAC channel (`0..4`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DmacChannel {
    /// Source Address Register (`SARn`).
    pub sar: u32,
    /// Destination Address Register (`DARn`).
    pub dar: u32,
    /// DMA Transfer Count Register (`DMATCRn`).
    pub dmatcr: u32,
    /// DMA Channel Control Register (`CHCRn`).
    pub chcr: u32,
}

/// One SH-4 Timer Unit (TMU) channel (`0..3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TmuChannel {
    /// Timer Constant Register (`TCORn`, reload value on underflow).
    pub tcor: u32,
    /// Timer Counter (`TCNTn`, counts down to underflow).
    pub tcnt: u32,
    /// Timer Control Register (`TCRn`).
    pub tcr: u16,
    /// Accumulated fractional CPU cycles before the next prescaled tick.
    pub cycle_accum: u32,
}

impl Default for TmuChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl TmuChannel {
    /// Creates a reset TMU channel (`TCOR = TCNT = 0xFFFF_FFFF`, `TCR = 0`).
    #[must_use]
    pub const fn new() -> Self {
        Self { tcor: 0xFFFF_FFFF, tcnt: 0xFFFF_FFFF, tcr: 0, cycle_accum: 0 }
    }
}

/// SH-4 Serial Communication Interface with FIFO (`SCIF`, `0xFFE8_0000`).
#[derive(Clone, Debug, Default)]
pub struct ScifState {
    /// Serial mode register (`SCSMR2`).
    pub scsmr2: u16,
    /// Bit rate register (`SCBRR2`).
    pub scbrr2: u8,
    /// Serial control register (`SCSCR2`).
    pub scscr2: u16,
    /// Serial status register (`SCFSR2`).
    pub scfsr2: u16,
    /// FIFO control register (`SCFCR2`).
    pub scfcr2: u16,
    /// Serial port register (`SCSPTR2`).
    pub scsptr2: u16,
    /// Line status register (`SCLSR2`).
    pub sclsr2: u16,
    /// Receive FIFO (16 bytes).
    pub rx_fifo: VecDeque<u8>,
    /// Transmit FIFO (16 bytes).
    pub tx_fifo: VecDeque<u8>,
}

impl ScifState {
    /// Resets SCIF registers and clears FIFOs.
    pub fn reset(&mut self) {
        self.scsmr2 = 0;
        self.scbrr2 = 0xFF;
        self.scscr2 = 0;
        self.scfsr2 = 0x0060; // TEND | TDFE
        self.scfcr2 = 0;
        self.scsptr2 = 0;
        self.sclsr2 = 0;
        self.rx_fifo.clear();
        self.tx_fifo.clear();
    }
}

/// Complete SH-4 on-chip peripheral register state.
#[derive(Clone, Debug)]
pub struct OnChip {
    // CCN exception registers
    /// Trap immediate register (`TRA`, `0xFF00_0020`).
    pub tra: u32,
    /// Exception event register (`EXPEVT`, `0xFF00_0024`).
    pub expevt: u32,
    /// Interrupt event register (`INTEVT`, `0xFF00_0028`).
    pub intevt: u32,

    // BSC registers
    /// Bus control register 1 (`BCR1`).
    pub bcr1: u32,
    /// Bus control register 2 (`BCR2`).
    pub bcr2: u16,
    /// Wait control registers (`WCR1..3`).
    pub wcr1: u32,
    /// Wait control register 2 (`WCR2`).
    pub wcr2: u32,
    /// Wait control register 3 (`WCR3`).
    pub wcr3: u32,
    /// Memory control register (`MCR`).
    pub mcr: u32,
    /// Port control/data registers (`PCTRA`, `PDTRA`, `PCTRB`, `PDTRB`).
    pub pctra: u32,
    /// Port A data register (`PDTRA`, used for Dreamcast cable detection).
    pub pdtra: u16,
    /// Port B control register (`PCTRB`).
    pub pctrb: u32,
    /// Port B data register (`PDTRB`).
    pub pdtrb: u16,
    /// Refresh counter (`RFCR`).
    pub rfcr: u16,

    // DMAC registers
    /// 4 DMA channels.
    pub dmac: [DmacChannel; 4],
    /// DMA operation register (`DMAOR`).
    pub dmaor: u32,

    // INTC registers
    /// Interrupt control register (`ICR`).
    pub icr: u16,
    /// Interrupt priority registers (`IPRA`, `IPRB`, `IPRC`).
    pub ipra: u16,
    /// Interrupt priority register B (`IPRB`).
    pub iprb: u16,
    /// Interrupt priority register C (`IPRC`).
    pub iprc: u16,

    // TMU registers
    /// Timer output control register (`TOCR`).
    pub tmu_tocr: u8,
    /// Timer start register (`TSTR`, bits 2:0 start channels 2:0).
    pub tmu_tstr: u8,
    /// 3 timer channels.
    pub tmu: [TmuChannel; 3],
    /// Channel 2 input capture register (`TCPR2`).
    pub tmu_tcpr2: u32,

    // SCIF
    /// Serial Communication Interface with FIFO (`SCIF`).
    pub scif: ScifState,
}

impl Default for OnChip {
    fn default() -> Self {
        Self::new()
    }
}

impl OnChip {
    /// Creates a reset [`OnChip`] state.
    #[must_use]
    pub fn new() -> Self {
        let mut s = Self {
            tra: 0,
            expevt: 0,
            intevt: 0,
            bcr1: 0,
            bcr2: 0x3FFC,
            wcr1: 0x7777_7777,
            wcr2: 0xFFFE_EFFF,
            wcr3: 0x0777_7777,
            mcr: 0,
            pctra: 0,
            pdtra: 0,
            pctrb: 0,
            pdtrb: 0,
            rfcr: 0,
            dmac: [DmacChannel::default(); 4],
            dmaor: 0,
            icr: 0,
            ipra: 0,
            iprb: 0,
            iprc: 0,
            tmu_tocr: 0,
            tmu_tstr: 0,
            tmu: [TmuChannel::new(); 3],
            tmu_tcpr2: 0,
            scif: ScifState::default(),
        };
        s.scif.reset();
        s
    }

    /// Resets all on-chip peripherals to power-on defaults.
    pub fn reset(&mut self) {
        *self = Self::new();
    }
}
