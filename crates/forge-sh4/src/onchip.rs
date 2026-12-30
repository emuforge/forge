//! SH-4 on-chip peripheral modules (`0xFF00_0000..=0xFFFF_FFFF` and Area 7
//! P2 alias `0x1F00_0000..=0x1FFF_FFFF`):
//! CCN, UBC, BSC, DMAC (4 channels), CPG, RTC, INTC, TMU (3 channels), and SCIF.
//!
//! Follows Hitachi's *SH7750 Series Hardware Manual*.

use std::collections::VecDeque;

use crate::{Bus, Sh4, exc};

/// TMU `TCR` bit 5: underflow interrupt enable (`UNIE`).
pub const TMU_UNIE: u16 = 1 << 5;
/// TMU `TCR` bit 8: underflow flag (`UNF`).
pub const TMU_UNF: u16 = 1 << 8;

/// DMAC `CHCR` bit 0: channel enable (`DE`).
pub const DMAC_DE: u32 = 1 << 0;
/// DMAC `CHCR` bit 1: transfer end (`TE`).
pub const DMAC_TE: u32 = 1 << 1;
/// DMAC `CHCR` bit 2: interrupt enable (`IE`).
pub const DMAC_IE: u32 = 1 << 2;

/// DMAC `DMAOR` bit 0: DMAC master enable (`DME`).
pub const DMAOR_DME: u32 = 1 << 0;
/// DMAC `DMAOR` bit 1: NMI flag (`NMIF`).
pub const DMAOR_NMIF: u32 = 1 << 1;
/// DMAC `DMAOR` bit 2: address error flag (`AE`).
pub const DMAOR_AE: u32 = 1 << 2;
/// DMAC `DMAOR` bit 15: on-demand data transfer mode (`DDT`).
pub const DMAOR_DDT: u32 = 1 << 15;

/// INTC `ICR` bit 7: IRL mode (`0` = 15-level encoded, `1` = 4 independent pins).
pub const ICR_IRLM: u16 = 1 << 7;

/// SCIF `SCFSR2` bit 6: transmit end (`TEND`).
pub const SCIF_TEND: u16 = 1 << 6;
/// SCIF `SCFSR2` bit 5: transmit FIFO data empty (`TDFE`).
pub const SCIF_TDFE: u16 = 1 << 5;
/// SCIF `SCFSR2` bit 1: receive FIFO data full (`RDF`).
pub const SCIF_RDF: u16 = 1 << 1;
/// SCIF `SCFSR2` bit 0: receive data ready (`DR`).
pub const SCIF_DR: u16 = 1 << 0;
/// SCIF `SCSCR2` bit 7: transmit interrupt enable (`TIE`).
pub const SCIF_TIE: u16 = 1 << 7;
/// SCIF `SCSCR2` bit 6: receive interrupt enable (`RIE`).
pub const SCIF_RIE: u16 = 1 << 6;

/// Dreamcast SH7091 Processor Version Register (`PVR`, `0xFF00_0030`).
pub const SH7091_PVR: u32 = 0x0402_05C1;
/// SH7750 Product Register (`PRR`, `0xFF00_0040`).
pub const SH7091_PRR: u32 = 0x0000_0100;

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

    /// CPU cycles per TMU tick for a peripheral clock divider `pclk_div`
    /// (`4` on Dreamcast: 200 MHz CPU / 50 MHz PCLK).
    #[inline]
    #[must_use]
    pub const fn cpu_cycles_per_tick(self, pclk_div: u64) -> u64 {
        match self.tcr & 7 {
            0 => 4 * pclk_div,
            1 => 16 * pclk_div,
            2 => 64 * pclk_div,
            3 => 256 * pclk_div,
            4 => 1024 * pclk_div,
            // RTC / external clocks are not driven on Dreamcast.
            _ => 1 << 40,
        }
    }

    /// Advances this timer by `elapsed` CPU cycles. Returns `true` if `UNF`
    /// became set during this step.
    pub fn advance(&mut self, elapsed: u64, pclk_div: u64) -> bool {
        let div = self.cpu_cycles_per_tick(pclk_div);
        let total = u64::from(self.cycle_accum).saturating_add(elapsed);
        let ticks = total / div;
        self.cycle_accum = (total % div) as u32;
        if ticks == 0 {
            return false;
        }
        if ticks <= u64::from(self.tcnt) {
            self.tcnt -= ticks as u32;
            false
        } else {
            let period = u64::from(self.tcor) + 1;
            let rem = (ticks - u64::from(self.tcnt) - 1) % period;
            self.tcnt = self.tcor.wrapping_sub(rem as u32);
            let was_set = (self.tcr & TMU_UNF) != 0;
            self.tcr |= TMU_UNF;
            !was_set
        }
    }

    /// Computes the next CPU cycle at which this channel will underflow,
    /// assuming `now` is the last synced cycle.
    #[inline]
    #[must_use]
    pub fn next_underflow_cycle(self, now: u64, pclk_div: u64) -> u64 {
        if (self.tcr & TMU_UNF) != 0 {
            return u64::MAX;
        }
        let div = self.cpu_cycles_per_tick(pclk_div);
        let ticks = u64::from(self.tcnt) + 1;
        let cycles_needed = ticks.saturating_mul(div).saturating_sub(u64::from(self.cycle_accum));
        now.saturating_add(cycles_needed.max(1))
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
        self.scfsr2 = SCIF_TEND | SCIF_TDFE;
        self.scfcr2 = 0;
        self.scsptr2 = 0;
        self.sclsr2 = 0;
        self.rx_fifo.clear();
        self.tx_fifo.clear();
    }

    /// Pushes a received byte into `rx_fifo` (up to 16 bytes) and updates flags.
    pub fn push_rx(&mut self, byte: u8) {
        if self.rx_fifo.len() < 16 {
            self.rx_fifo.push_back(byte);
            self.scfsr2 |= SCIF_RDF | SCIF_DR;
        } else {
            self.sclsr2 |= 1; // ORER overrun
        }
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
    /// Wait control register 1 (`WCR1`).
    pub wcr1: u32,
    /// Wait control register 2 (`WCR2`).
    pub wcr2: u32,
    /// Wait control register 3 (`WCR3`).
    pub wcr3: u32,
    /// Memory control register (`MCR`).
    pub mcr: u32,
    /// Port control register A (`PCTRA`).
    pub pctra: u32,
    /// Port A output data latch (`PDTRA`).
    pub pdtra: u16,
    /// External Port A pin mask (bits set to 1 are driven externally when configured as input,
    /// e.g. Dreamcast video cable straps on pins 8 and 9 = `0x0300`).
    pub pdtra_ext_mask: u16,
    /// External Port A pin levels for bits selected by [`Self::pdtra_ext_mask`].
    pub pdtra_ext_val: u16,
    /// When `true`, Port A pins 0 and 1 share a wired net (open-drain/coupled
    /// board trace used on Dreamcast hardware).
    pub pdtra_coupled_01: bool,
    /// Port control register B (`PCTRB`).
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
    /// Interrupt priority register A (`IPRA`).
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

    // Additional SH7750 on-chip registers (CPG, BSC, UBC, RTC)
    pub(crate) frqcr: u16,
    pub(crate) stbcr: u8,
    pub(crate) stbcr2: u8,
    pub(crate) wtcnt: u8,
    pub(crate) wtcsr: u8,
    pub(crate) pcr: u16,
    pub(crate) rtcsr: u16,
    pub(crate) rtcnt: u16,
    pub(crate) rtcor: u16,
    pub(crate) gpioic: u16,
    pub(crate) basra: u8,
    pub(crate) basrb: u8,
    pub(crate) ubc_bara: u32,
    pub(crate) ubc_bamra: u8,
    pub(crate) ubc_bbra: u16,
    pub(crate) ubc_barb: u32,
    pub(crate) ubc_bamrb: u8,
    pub(crate) ubc_bbrb: u16,
    pub(crate) ubc_bdrb: u32,
    pub(crate) ubc_bdmrb: u32,
    pub(crate) ubc_brcr: u16,
    pub(crate) rtc_regs: [u8; 0x40],

    // Derived scheduling state (recomputed on reset/state load)
    /// CPU cycle at which TMU channels were last synchronized.
    pub(crate) tmu_last_sync: u64,
    /// Earliest CPU cycle at which a TMU underflow can occur.
    pub(crate) next_event: u64,
    /// CPU cycles per peripheral clock (`PCLK`), derived from `FRQCR` (default 4).
    pub(crate) pclk_div: u64,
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
            pdtra_ext_mask: 0,
            pdtra_ext_val: 0,
            pdtra_coupled_01: false,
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
            frqcr: 0x0E1A, // CPU 200 MHz, Bus 100 MHz, PCLK 50 MHz (ratio 4)
            stbcr: 0,
            stbcr2: 0,
            wtcnt: 0,
            wtcsr: 0,
            pcr: 0,
            rtcsr: 0,
            rtcnt: 0,
            rtcor: 0,
            gpioic: 0,
            basra: 0,
            basrb: 0,
            ubc_bara: 0,
            ubc_bamra: 0,
            ubc_bbra: 0,
            ubc_barb: 0,
            ubc_bamrb: 0,
            ubc_bbrb: 0,
            ubc_bdrb: 0,
            ubc_bdmrb: 0,
            ubc_brcr: 0,
            rtc_regs: [0; 0x40],
            tmu_last_sync: 0,
            next_event: u64::MAX,
            pclk_div: 4,
        };
        s.scif.reset();
        s
    }

    /// Resets all on-chip peripherals to power-on defaults.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Updates derived `pclk_div` from `FRQCR` (SH7750 Hardware Manual Table 10.3).
    pub(crate) fn update_pclk_div(&mut self) {
        // FRQCR bits [8:6] = IFC (CPU div: 1, 1/2, 1/3, 1/4, 1/6, 1/8),
        // bits [2:0] = PFC (PCLK div: 1/2, 1/3, 1/4, 1/6, 1/8).
        let ifc_table = [1u64, 2, 3, 4, 6, 8, 1, 1];
        let pfc_table = [2u64, 3, 4, 6, 8, 2, 2, 2];
        let ifc = ifc_table[((self.frqcr >> 6) & 7) as usize];
        let pfc = pfc_table[(self.frqcr & 7) as usize];
        self.pclk_div = (pfc / ifc).max(1);
    }

    /// Synchronizes all running TMU channels to CPU cycle `now` and recomputes
    /// `next_event`. Returns `true` if any TMU channel newly underflowed.
    pub fn sync_tmu(&mut self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.tmu_last_sync);
        self.tmu_last_sync = now;
        let mut underflowed = false;
        if elapsed > 0 && (self.tmu_tstr & 7) != 0 {
            for (ch, timer) in self.tmu.iter_mut().enumerate() {
                if (self.tmu_tstr & (1 << ch)) != 0 && timer.advance(elapsed, self.pclk_div) {
                    underflowed = true;
                }
            }
        }
        self.recompute_next_event(now);
        underflowed
    }

    /// Recomputes `next_event` across all enabled TMU channels.
    pub(crate) fn recompute_next_event(&mut self, now: u64) {
        let mut next = u64::MAX;
        for (ch, timer) in self.tmu.iter().enumerate() {
            if (self.tmu_tstr & (1 << ch)) != 0 {
                next = next.min(timer.next_underflow_cycle(now, self.pclk_div));
            }
        }
        self.next_event = next;
    }

    /// Resolves the highest-priority pending interrupt across external `IRL`
    /// pins and on-chip peripherals (TMU, DMAC, SCIF).
    ///
    /// Returns `Some((priority, intevt))` where `priority` is `1..=15`.
    #[must_use]
    pub fn pending_interrupt(&self, irl: u8) -> Option<(u32, u32)> {
        let mut best_prio = 0u32;
        let mut best_evt = 0u32;

        let mut offer = |prio: u32, evt: u32| {
            if prio > best_prio {
                best_prio = prio;
                best_evt = evt;
            }
        };

        // 1. External IRL[3:0] (active low; 15 = no external IRQ).
        let irl = irl & 0xF;
        if (self.icr & ICR_IRLM) == 0 {
            if irl < 15 {
                let prio = u32::from(15 - irl);
                offer(prio, exc::irl_intevt(irl));
            }
        } else {
            // Individual pin mode (IRLM = 1): IRL0..IRL3 active low.
            if (irl & 1) == 0 {
                offer(13, 0x240);
            } else if (irl & 2) == 0 {
                offer(10, 0x2A0);
            } else if (irl & 4) == 0 {
                offer(7, 0x300);
            } else if (irl & 8) == 0 {
                offer(4, 0x360);
            }
        }

        // 2. TMU0..TMU2 underflow interrupts (IPRA bits 15:12, 11:8, 7:4).
        const TMU_EVTS: [u32; 3] = [exc::INT_TMU0, exc::INT_TMU1, exc::INT_TMU2];
        for (ch, timer) in self.tmu.iter().enumerate() {
            if (timer.tcr & (TMU_UNF | TMU_UNIE)) == (TMU_UNF | TMU_UNIE) {
                let prio = u32::from((self.ipra >> (12 - ch * 4)) & 0xF);
                offer(prio, TMU_EVTS[ch]);
            }
        }

        // 3. DMAC ch0..ch3 transfer end interrupts (IPRC bits 11:8).
        let dmac_prio = u32::from((self.iprc >> 8) & 0xF);
        if dmac_prio > 0 {
            const DMAC_EVTS: [u32; 4] = [
                exc::INT_DMAC_DMTE0,
                exc::INT_DMAC_DMTE1,
                exc::INT_DMAC_DMTE2,
                exc::INT_DMAC_DMTE3,
            ];
            for (ch, d) in self.dmac.iter().enumerate() {
                if (d.chcr & (DMAC_TE | DMAC_IE)) == (DMAC_TE | DMAC_IE) {
                    offer(dmac_prio, DMAC_EVTS[ch]);
                }
            }
        }

        // 4. SCIF RXI / TXI interrupts (IPRC bits 7:4).
        let scif_prio = u32::from((self.iprc >> 4) & 0xF);
        if scif_prio > 0 {
            if (self.scif.scscr2 & SCIF_RIE) != 0 && (self.scif.scfsr2 & SCIF_RDF) != 0 {
                offer(scif_prio, exc::INT_SCIF_RXI);
            }
            if (self.scif.scscr2 & SCIF_TIE) != 0 && (self.scif.scfsr2 & SCIF_TDFE) != 0 {
                offer(scif_prio, exc::INT_SCIF_TXI);
            }
        }

        (best_prio > 0).then_some((best_prio, best_evt))
    }

    /// Cycle up to which an on-chip register read at `addr` stays unchanged.
    #[inline]
    pub(crate) fn stable_until(&self, addr: u32) -> u64 {
        let off = addr & 0x00FF_FFFF;
        // TMU TCNT registers change continuously while running; RFCR increments.
        if matches!(off, 0x00D8_000C | 0x00D8_0018 | 0x00D8_0024 | 0x0080_0028) {
            0
        } else {
            self.next_event
        }
    }
}

impl Sh4 {
    /// Reads an SH-4 on-chip peripheral register at `addr` (either P4
    /// `0xFF00_0000..=0xFFFF_FFFF` or Area 7 P2 alias `0x1F00_0000..=0x1FFF_FFFF`).
    /// Evaluates SH-4 BSC `PDTRA` (`0xFF80_0030`) per the SH7750 Hardware Manual:
    /// - Output pins (`PCTRA[2*i] == 1`) return the output latch bit from `pdtra`.
    /// - Input pins (`PCTRA[2*i] == 0`) selected by `pdtra_ext_mask` return `pdtra_ext_val`.
    /// - Other input pins return `1` when internal pull-up is enabled (`PCTRA[2*i+1] == 0`)
    ///   and `0` when pull-up is disabled (`PCTRA[2*i+1] == 1`).
    /// - When `pdtra_coupled_01` is set, pins 0 and 1 share a single coupled net.
    fn read_pdtra(&self) -> u16 {
        let pctra = self.onchip.pctra;
        let out = self.onchip.pdtra;
        let ext_mask = self.onchip.pdtra_ext_mask;
        let ext_val = self.onchip.pdtra_ext_val;
        let mut res = 0u16;
        for i in 0..16u32 {
            let bit = 1u16 << i;
            let cfg = (pctra >> (i * 2)) & 3;
            let val = if (cfg & 1) != 0 {
                (out & bit) != 0
            } else if (ext_mask & bit) != 0 {
                (ext_val & bit) != 0
            } else {
                // SH7750 PCTRA: bit 2*i+1 == 0 enables internal pull-up (reads high).
                (cfg & 2) == 0
            };
            if val {
                res |= bit;
            }
        }
        if self.onchip.pdtra_coupled_01 {
            let c0 = pctra & 3;
            let c1 = (pctra >> 2) & 3;
            let out0 = (c0 & 1) != 0;
            let out1 = (c1 & 1) != 0;
            let wire = if (out0 && (out & 1) == 0) || (out1 && (out & 2) == 0) {
                false
            } else if (out0 && (out & 1) != 0) || (out1 && (out & 2) != 0) {
                true
            } else {
                // Both inputs: high if either has its internal pull-up enabled (PUP == 0).
                (c0 & 2) == 0 || (c1 & 2) == 0
            };
            res = (res & !3) | if wire { 3 } else { 0 };
        }
        res
    }

    pub(crate) fn onchip_read<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        size: u32,
        at: u64,
    ) -> u32 {
        let off = addr & 0x00FF_FFFF;
        match off {
            // CCN (0xFF00_0000)
            0x0000_0000 => self.mmu.pteh,
            0x0000_0004 => self.mmu.ptel,
            0x0000_0008 => self.mmu.ttb,
            0x0000_000C => self.mmu.tea,
            0x0000_0010 => self.mmu.mmucr,
            0x0000_0014 => u32::from(self.onchip.basra),
            0x0000_0018 => u32::from(self.onchip.basrb),
            0x0000_001C => self.cache.ccr,
            0x0000_0020 => self.onchip.tra,
            0x0000_0024 => self.onchip.expevt,
            0x0000_0028 => self.onchip.intevt,
            0x0000_0030 => SH7091_PVR,
            0x0000_0034 => self.mmu.ptea,
            0x0000_0038 => self.cache.sq.qacr0,
            0x0000_003C => self.cache.sq.qacr1,
            0x0000_0040 => SH7091_PRR,
            0x0000_0044 => 0,

            // UBC (0xFF20_0000)
            0x0020_0000 => self.onchip.ubc_bara,
            0x0020_0004 => u32::from(self.onchip.ubc_bamra),
            0x0020_0008 => u32::from(self.onchip.ubc_bbra),
            0x0020_000C => self.onchip.ubc_barb,
            0x0020_0010 => u32::from(self.onchip.ubc_bamrb),
            0x0020_0014 => u32::from(self.onchip.ubc_bbrb),
            0x0020_0018 => self.onchip.ubc_bdrb,
            0x0020_001C => self.onchip.ubc_bdmrb,
            0x0020_0020 => u32::from(self.onchip.ubc_brcr),

            // BSC (0xFF80_0000)
            0x0080_0000 => self.onchip.bcr1,
            0x0080_0004 => u32::from(self.onchip.bcr2),
            0x0080_0008 => self.onchip.wcr1,
            0x0080_000C => self.onchip.wcr2,
            0x0080_0010 => self.onchip.wcr3,
            0x0080_0014 => self.onchip.mcr,
            0x0080_0018 => u32::from(self.onchip.pcr),
            0x0080_001C => u32::from(self.onchip.rtcsr),
            0x0080_0020 => u32::from(self.onchip.rtcnt),
            0x0080_0024 => u32::from(self.onchip.rtcor),
            0x0080_0028 => {
                self.onchip.rfcr = self.onchip.rfcr.wrapping_add(1) & 0x03FF;
                u32::from(self.onchip.rfcr)
            }
            0x0080_002C => self.onchip.pctra,
            0x0080_0030 => u32::from(self.read_pdtra()),
            0x0080_0040 => self.onchip.pctrb,
            0x0080_0044 => u32::from(self.onchip.pdtrb),
            0x0080_0048 => u32::from(self.onchip.gpioic),

            // DMAC (0xFFA0_0000)
            0x00A0_0000..=0x00A0_003F => {
                let ch = ((off - 0x00A0_0000) >> 4) as usize;
                let reg = (off >> 2) & 3;
                bus.sync_dmac(ch, &mut self.onchip.dmac[ch]);
                let d = &self.onchip.dmac[ch];
                match reg {
                    0 => d.sar,
                    1 => d.dar,
                    2 => d.dmatcr,
                    _ => d.chcr,
                }
            }
            0x00A0_0040 => self.onchip.dmaor,

            // CPG (0xFFC0_0000)
            0x00C0_0000 => u32::from(self.onchip.frqcr),
            0x00C0_0004 => u32::from(self.onchip.stbcr),
            0x00C0_0008 => u32::from(self.onchip.wtcnt),
            0x00C0_000C => u32::from(self.onchip.wtcsr),
            0x00C0_0010 => u32::from(self.onchip.stbcr2),

            // On-chip RTC (0xFFC8_0000)
            0x00C8_0000..=0x00C8_003F => {
                let idx = (off - 0x00C8_0000) as usize;
                match size {
                    1 => u32::from(self.onchip.rtc_regs[idx]),
                    2 if idx + 1 < 0x40 => u32::from(u16::from_le_bytes([
                        self.onchip.rtc_regs[idx],
                        self.onchip.rtc_regs[idx + 1],
                    ])),
                    _ => u32::from(self.onchip.rtc_regs[idx]),
                }
            }

            // INTC (0xFFD0_0000)
            0x00D0_0000 => u32::from(self.onchip.icr),
            0x00D0_0004 => u32::from(self.onchip.ipra),
            0x00D0_0008 => u32::from(self.onchip.iprb),
            0x00D0_000C => u32::from(self.onchip.iprc),

            // TMU (0xFFD8_0000)
            0x00D8_0000 => u32::from(self.onchip.tmu_tocr),
            0x00D8_0004 => u32::from(self.onchip.tmu_tstr),
            0x00D8_0008..=0x00D8_002B => {
                if self.onchip.sync_tmu(at) {
                    self.check_interrupts();
                }
                let rel = off - 0x00D8_0008;
                let ch = (rel / 12) as usize;
                let reg = rel % 12;
                let t = &self.onchip.tmu[ch];
                match reg {
                    0 => t.tcor,
                    4 => t.tcnt,
                    _ => u32::from(t.tcr),
                }
            }
            0x00D8_002C => self.onchip.tmu_tcpr2,

            // SCIF (0xFFE8_0000)
            0x00E8_0000 => u32::from(self.onchip.scif.scsmr2),
            0x00E8_0004 => u32::from(self.onchip.scif.scbrr2),
            0x00E8_0008 => u32::from(self.onchip.scif.scscr2),
            0x00E8_0010 => u32::from(self.onchip.scif.scfsr2 | SCIF_TEND | SCIF_TDFE),
            0x00E8_0014 => {
                let b = self.onchip.scif.rx_fifo.pop_front().unwrap_or(0);
                if self.onchip.scif.rx_fifo.is_empty() {
                    self.onchip.scif.scfsr2 &= !(SCIF_RDF | SCIF_DR);
                }
                u32::from(b)
            }
            0x00E8_0018 => u32::from(self.onchip.scif.scfcr2),
            0x00E8_001C => {
                let rx = (self.onchip.scif.rx_fifo.len().min(16)) as u32;
                let tx = (self.onchip.scif.tx_fifo.len().min(16)) as u32;
                (tx << 8) | rx
            }
            0x00E8_0020 => u32::from(self.onchip.scif.scsptr2),
            0x00E8_0024 => u32::from(self.onchip.scif.sclsr2),

            _ => 0,
        }
    }

    /// Writes an SH-4 on-chip peripheral register at `addr`.
    pub(crate) fn onchip_write<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        size: u32,
        val: u32,
        at: u64,
    ) {
        let off = addr & 0x00FF_FFFF;
        match off {
            // CCN (0xFF00_0000)
            0x0000_0000 => {
                let old_asid = self.mmu.asid();
                self.mmu.pteh = val & 0xFFFF_FCFF;
                if self.mmu.enabled() && self.mmu.asid() != old_asid {
                    self.check_interrupts();
                }
            }
            0x0000_0004 => self.mmu.ptel = val & 0x1FFF_FDFF,
            0x0000_0008 => self.mmu.ttb = val,
            0x0000_000C => self.mmu.tea = val,
            0x0000_0010 => {
                let old_at = self.mmu.enabled();
                let old_sv = (self.mmu.mmucr & crate::mmu::mmucr::SV) != 0;
                let ti = (val & crate::mmu::mmucr::TI) != 0;
                self.mmu.write_mmucr(val);
                let new_sv = (self.mmu.mmucr & crate::mmu::mmucr::SV) != 0;
                if ti || old_at != self.mmu.enabled() || old_sv != new_sv {
                    self.drop_code();
                }
            }
            0x0000_0014 => self.onchip.basra = val as u8,
            0x0000_0018 => self.onchip.basrb = val as u8,
            0x0000_001C => {
                if self.cache.write_ccr(val) {
                    self.drop_code();
                }
            }
            0x0000_0020 => self.onchip.tra = val & 0x03FC,
            0x0000_0024 => self.onchip.expevt = val & 0x0FFF,
            0x0000_0028 => self.onchip.intevt = val & 0x0FFF,
            0x0000_0034 => self.mmu.ptea = val & 0xF,
            0x0000_0038 => self.cache.sq.qacr0 = val & 0x1C,
            0x0000_003C => self.cache.sq.qacr1 = val & 0x1C,

            // UBC (0xFF20_0000)
            0x0020_0000 => self.onchip.ubc_bara = val,
            0x0020_0004 => self.onchip.ubc_bamra = val as u8,
            0x0020_0008 => self.onchip.ubc_bbra = val as u16,
            0x0020_000C => self.onchip.ubc_barb = val,
            0x0020_0010 => self.onchip.ubc_bamrb = val as u8,
            0x0020_0014 => self.onchip.ubc_bbrb = val as u16,
            0x0020_0018 => self.onchip.ubc_bdrb = val,
            0x0020_001C => self.onchip.ubc_bdmrb = val,
            0x0020_0020 => self.onchip.ubc_brcr = val as u16,

            // BSC (0xFF80_0000)
            0x0080_0000 => self.onchip.bcr1 = val,
            0x0080_0004 => self.onchip.bcr2 = val as u16,
            0x0080_0008 => self.onchip.wcr1 = val,
            0x0080_000C => self.onchip.wcr2 = val,
            0x0080_0010 => self.onchip.wcr3 = val,
            0x0080_0014 => self.onchip.mcr = val,
            0x0080_0018 => self.onchip.pcr = val as u16,
            0x0080_001C => self.onchip.rtcsr = val as u16,
            0x0080_0020 => self.onchip.rtcnt = val as u16,
            0x0080_0024 => self.onchip.rtcor = val as u16,
            0x0080_0028 => self.onchip.rfcr = val as u16,
            0x0080_002C => self.onchip.pctra = val,
            0x0080_0030 => self.onchip.pdtra = val as u16,
            0x0080_0040 => self.onchip.pctrb = val,
            0x0080_0044 => self.onchip.pdtrb = val as u16,
            0x0080_0048 => self.onchip.gpioic = val as u16,
            // SDMR2 / SDMR3 SDRAM mode writes (0xFF90_0000..=0xFF97_FFFF)
            0x0090_0000..=0x0097_FFFF => {}

            // DMAC (0xFFA0_0000)
            0x00A0_0000..=0x00A0_003F => {
                let ch = ((off - 0x00A0_0000) >> 4) as usize;
                let reg = (off >> 2) & 3;
                bus.sync_dmac(ch, &mut self.onchip.dmac[ch]);
                match reg {
                    0 => self.onchip.dmac[ch].sar = val,
                    1 => self.onchip.dmac[ch].dar = val,
                    2 => self.onchip.dmac[ch].dmatcr = val & 0x00FF_FFFF,
                    _ => {
                        // TE (bit 1) can only be cleared by writing 0.
                        let old_te = self.onchip.dmac[ch].chcr & DMAC_TE;
                        self.onchip.dmac[ch].chcr = (val & !DMAC_TE) | (old_te & val & DMAC_TE);
                    }
                }
                bus.on_dmac_write(ch, reg, val);
                if reg == 3 {
                    self.maybe_start_dmac(bus, ch, at);
                }
                self.check_interrupts();
            }
            0x00A0_0040 => {
                // AE and NMIF can only be cleared by writing 0.
                let sticky = self.onchip.dmaor & (DMAOR_AE | DMAOR_NMIF);
                self.onchip.dmaor = (val & 0xFFFF & !(DMAOR_AE | DMAOR_NMIF)) | (sticky & val);
                for ch in 0..4 {
                    self.maybe_start_dmac(bus, ch, at);
                }
                self.check_interrupts();
            }

            // CPG (0xFFC0_0000)
            0x00C0_0000 => {
                self.onchip.sync_tmu(at);
                self.onchip.frqcr = val as u16;
                self.onchip.update_pclk_div();
                self.onchip.recompute_next_event(at);
            }
            0x00C0_0004 => self.onchip.stbcr = val as u8,
            0x00C0_0008 => {
                if size == 1 || (val >> 8) == 0x5A {
                    self.onchip.wtcnt = val as u8;
                }
            }
            0x00C0_000C => {
                if size == 1 || (val >> 8) == 0xA5 {
                    self.onchip.wtcsr = val as u8;
                }
            }
            0x00C0_0010 => self.onchip.stbcr2 = val as u8,

            // On-chip RTC (0xFFC8_0000)
            0x00C8_0000..=0x00C8_003F => {
                let idx = (off - 0x00C8_0000) as usize;
                self.onchip.rtc_regs[idx] = val as u8;
                if size >= 2 && idx + 1 < 0x40 {
                    self.onchip.rtc_regs[idx + 1] = (val >> 8) as u8;
                }
            }

            // INTC (0xFFD0_0000)
            0x00D0_0000 => {
                self.onchip.icr = val as u16;
                self.check_interrupts();
            }
            0x00D0_0004 => {
                self.onchip.ipra = val as u16;
                self.check_interrupts();
            }
            0x00D0_0008 => {
                self.onchip.iprb = val as u16;
                self.check_interrupts();
            }
            0x00D0_000C => {
                self.onchip.iprc = val as u16;
                self.check_interrupts();
            }

            // TMU (0xFFD8_0000)
            0x00D8_0000 => self.onchip.tmu_tocr = (val as u8) & 1,
            0x00D8_0004 => {
                self.onchip.sync_tmu(at);
                self.onchip.tmu_tstr = (val as u8) & 7;
                self.onchip.recompute_next_event(at);
                self.check_interrupts();
            }
            0x00D8_0008..=0x00D8_002B => {
                self.onchip.sync_tmu(at);
                let rel = off - 0x00D8_0008;
                let ch = (rel / 12) as usize;
                let reg = rel % 12;
                let t = &mut self.onchip.tmu[ch];
                match reg {
                    0 => t.tcor = val,
                    4 => {
                        t.tcnt = val;
                        t.cycle_accum = 0;
                    }
                    _ => {
                        // UNF (bit 8) can only be cleared by writing 0.
                        let v = val as u16;
                        t.tcr = (v & !TMU_UNF) | (t.tcr & v & TMU_UNF);
                    }
                }
                self.onchip.recompute_next_event(at);
                self.check_interrupts();
            }
            0x00D8_002C => self.onchip.tmu_tcpr2 = val,

            // SCIF (0xFFE8_0000)
            0x00E8_0000 => self.onchip.scif.scsmr2 = val as u16,
            0x00E8_0004 => self.onchip.scif.scbrr2 = val as u8,
            0x00E8_0008 => {
                self.onchip.scif.scscr2 = val as u16;
                self.check_interrupts();
            }
            0x00E8_000C => {
                bus.scif_tx(val as u8);
            }
            0x00E8_0010 => {
                // Status flags cleared by writing 0; TEND/TDFE remain set while ready.
                self.onchip.scif.scfsr2 =
                    (self.onchip.scif.scfsr2 & (val as u16)) | SCIF_TEND | SCIF_TDFE;
                self.check_interrupts();
            }
            0x00E8_0018 => {
                let v = val as u16;
                self.onchip.scif.scfcr2 = v;
                if (v & (1 << 1)) != 0 {
                    self.onchip.scif.rx_fifo.clear();
                    self.onchip.scif.scfsr2 &= !(SCIF_RDF | SCIF_DR);
                }
                if (v & (1 << 2)) != 0 {
                    self.onchip.scif.tx_fifo.clear();
                }
            }
            0x00E8_0020 => self.onchip.scif.scsptr2 = val as u16,
            0x00E8_0024 => self.onchip.scif.sclsr2 &= val as u16,

            _ => {}
        }
    }

    /// Checks whether DMAC channel `ch` is ready to run an auto-request
    /// transfer or notify the board for DDT / external DMA (e.g., Dreamcast CH2).
    fn maybe_start_dmac<B: Bus>(&mut self, bus: &mut B, ch: usize, at: u64) {
        let dmaor = self.onchip.dmaor;
        if (dmaor & DMAOR_DME) == 0 || (dmaor & (DMAOR_AE | DMAOR_NMIF)) != 0 {
            return;
        }
        let d = self.onchip.dmac[ch];
        if (d.chcr & (DMAC_DE | DMAC_TE)) != DMAC_DE {
            return;
        }
        let rs = (d.chcr >> 8) & 0xF;
        if rs != 4 {
            // External DREQ / DDT burst channel (e.g. Dreamcast HOLLY CH2 TA DMA, RS=2).
            // Per SH7750 Manual Section 14.3.3/14.4.4, RS=0100 (auto-request) executes
            // internally even when DMAOR.DDT == 1.
            bus.on_dmac_trigger(ch, self, at);
            return;
        }
        // Auto-request memory-to-memory transfer (RS = 0100).
        let unit: u32 = match (d.chcr >> 4) & 7 {
            0 => 8,
            1 => 1,
            2 => 2,
            3 => 4,
            4 => 32,
            _ => 4,
        };
        let step = |mode: u32| -> u32 {
            match mode & 3 {
                1 => unit,
                2 => unit.wrapping_neg(),
                _ => 0,
            }
        };
        let ds = step(d.chcr >> 12);
        let dd = step(d.chcr >> 14);
        let count = if d.dmatcr == 0 { 1 << 24 } else { d.dmatcr };
        let mut sar = d.sar;
        let mut dar = d.dar;
        for _ in 0..count {
            let sp = sar & 0x1FFF_FFFF;
            let dp = dar & 0x1FFF_FFFF;
            match unit {
                1 => {
                    let v = bus.read_u8(sp, at);
                    bus.write_u8(dp, v, at);
                }
                2 => {
                    let v = bus.read_u16(sp, at);
                    bus.write_u16(dp, v, at);
                }
                4 => {
                    let v = bus.read_u32(sp, at);
                    bus.write_u32(dp, v, at);
                }
                8 => {
                    let v = bus.read_u64(sp, at);
                    bus.write_u64(dp, v, at);
                }
                _ => {
                    let mut buf = [0u8; 32];
                    for (idx, chunk) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                        let w = bus.read_u32(sp.wrapping_add((idx as u32) * 4), at);
                        *chunk = w.to_le_bytes();
                    }
                    bus.store_queue_burst(dp, &buf, at);
                }
            }
            self.invalidate_smc_phys(bus, dp, unit);
            sar = sar.wrapping_add(ds);
            dar = dar.wrapping_add(dd);
        }
        let d_mut = &mut self.onchip.dmac[ch];
        d_mut.sar = sar;
        d_mut.dar = dar;
        d_mut.dmatcr = 0;
        d_mut.chcr |= DMAC_TE;
        self.check_interrupts();
    }
}
