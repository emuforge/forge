//! Hitachi SH7604 on-chip peripherals mapped at `0xFFFF_FE00..=0xFFFF_FFFF`.
//!
//! Implements the SH7604 hardware modules used by arcade and console systems:
//! - INTC (Interrupt Controller: `IPRA`, `IPRB`, `VCRA..VCRD`, `VCRWDT`, `VCRDIV`,
//!   `VCRDMA0/1`, `ICR`);
//! - FRT (Free-Running Timer: `TIER`, `FTCSR`, `FRC`, `OCRA`, `OCRB`, `TCR`, `TOCR`, `FICR`)
//!   with deferred O(1) cycle accumulation and compare-match / overflow interrupts;
//! - WDT (Watchdog Timer: `WTCSR`, `WTCNT`, `RSTCSR`) with interval-timer interrupts;
//! - DIVU (32/32 and 64/32 signed hardware divider at `0xFFFF_FF00..=0xFFFF_FF1F`);
//! - DMAC (2-channel DMA controller `SAR0/1`, `DAR0/1`, `TCR0/1`, `CHCR0/1`, `VCRDMA0/1`, `DMAOR`);
//! - Cache control (`CCR`), bus state controller (`BCR1`, `BCR2`, `WCR`, `MCR`, `RTCSR`, `RTCNT`,
//!   `RTCOR`), standby (`SBYCR`), SCI, and UBC register state.

use crate::{Bus, Sh2};

/// FRT `TIER` bit: Input Capture Interrupt Enable.
pub(crate) const TIER_ICIE: u8 = 0x80;
/// FRT `TIER` bit: Output Compare A Interrupt Enable.
pub(crate) const TIER_OCIAE: u8 = 0x08;
/// FRT `TIER` bit: Output Compare B Interrupt Enable.
pub(crate) const TIER_OCIBE: u8 = 0x04;
/// FRT `TIER` bit: Timer Overflow Interrupt Enable.
pub(crate) const TIER_OVIE: u8 = 0x02;

/// FRT `FTCSR` bit: Input Capture Flag.
pub(crate) const FTCSR_ICF: u8 = 0x80;
/// FRT `FTCSR` bit: Output Compare A Flag.
pub(crate) const FTCSR_OCFA: u8 = 0x08;
/// FRT `FTCSR` bit: Output Compare B Flag.
pub(crate) const FTCSR_OCFB: u8 = 0x04;
/// FRT `FTCSR` bit: Timer Overflow Flag.
pub(crate) const FTCSR_OVF: u8 = 0x02;
/// FRT `FTCSR` bit: Counter Clear A (clears FRC on OCRA match).
pub(crate) const FTCSR_CCLRA: u8 = 0x01;

/// FRT `TOCR` bit: Output Compare Register Select (0 = OCRA, 1 = OCRB).
pub(crate) const TOCR_OCRS: u8 = 0x10;

/// WDT `WTCSR` bit: Overflow Flag.
pub(crate) const WTCSR_OVF: u8 = 0x80;
/// WDT `WTCSR` bit: Mode Select (0 = interval timer, 1 = watchdog).
pub(crate) const WTCSR_WT_IT: u8 = 0x40;
/// WDT `WTCSR` bit: Timer Enable.
pub(crate) const WTCSR_TME: u8 = 0x20;

/// DIVU `DVCR` bit: Overflow / divide-by-zero flag.
pub(crate) const DVCR_OVF: u32 = 0x0000_0001;
/// DIVU `DVCR` bit: Overflow interrupt enable.
pub(crate) const DVCR_OVFIE: u32 = 0x0000_0002;

/// DMAC `CHCR` bit: DMA Enable.
pub(crate) const CHCR_DE: u32 = 1 << 0;
/// DMAC `CHCR` bit: Transfer End.
pub(crate) const CHCR_TE: u32 = 1 << 1;
/// DMAC `CHCR` bit: Interrupt Enable.
pub(crate) const CHCR_IE: u32 = 1 << 2;
/// DMAC `CHCR` bit: Auto-Request Mode (1 = auto-request, 0 = external/module DREQ).
pub(crate) const CHCR_AR: u32 = 1 << 9;

/// DMAC `DMAOR` bit: DMA Master Enable.
pub(crate) const DMAOR_DME: u32 = 1 << 0;

/// WDT clock prescaler dividers indexed by `WTCSR[2:0]`.
pub(crate) const WDT_DIVIDERS: [u32; 8] = [2, 64, 128, 256, 512, 1024, 4096, 8192];

/// Single SH7604 DMAC channel state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DmaChannel {
    /// Source Address Register (`SAR`).
    pub sar: u32,
    /// Destination Address Register (`DAR`).
    pub dar: u32,
    /// Transfer Count Register (`TCR`, 24-bit; `0` means `0x0100_0000` transfers).
    pub tcr: u32,
    /// Channel Control Register (`CHCR`).
    pub chcr: u32,
    /// DMA Interrupt Vector Register (`VCRDMA`, low 7 bits used).
    pub vcrdma: u32,
    /// DMA Request/Response Selection Control Register (`DRCR`).
    pub drcr: u8,
}

/// On-chip SH7604 peripheral register block (`0xFFFF_FE00..=0xFFFF_FFFF`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peripherals {
    // INTC
    /// Interrupt Priority Level Setting Register A (`0xFFFF_FEE2`).
    pub ipra: u16,
    /// Interrupt Priority Level Setting Register B (`0xFFFF_FE60`).
    pub iprb: u16,
    /// Vector Number Setting Register A (`0xFFFF_FE62`, SCI ERI/RXI).
    pub vcra: u16,
    /// Vector Number Setting Register B (`0xFFFF_FE64`, SCI TXI/TEI).
    pub vcrb: u16,
    /// Vector Number Setting Register C (`0xFFFF_FE66`, FRT ICI/OCI).
    pub vcrc: u16,
    /// Vector Number Setting Register D (`0xFFFF_FE68`, FRT OVI).
    pub vcrd: u16,
    /// Vector Number Setting Register WDT (`0xFFFF_FEE4`, WDT ITI / BSC CMI).
    pub vcrwdt: u16,
    /// Interrupt Control Register (`0xFFFF_FEE0`).
    pub icr: u16,

    // FRT (Free-Running Timer)
    /// Timer Interrupt Enable Register (`0xFFFF_FE10`).
    pub tier: u8,
    /// Free-Running Timer Control/Status Register (`0xFFFF_FE11`).
    pub ftcsr: u8,
    /// Free-Running Counter (`0xFFFF_FE12..=0xFFFF_FE13`).
    pub frc: u16,
    /// Output Compare Register A (`0xFFFF_FE14..=0xFFFF_FE15` when `TOCR.OCRS == 0`).
    pub ocra: u16,
    /// Output Compare Register B (`0xFFFF_FE14..=0xFFFF_FE15` when `TOCR.OCRS == 1`).
    pub ocrb: u16,
    /// Timer Control Register (`0xFFFF_FE16`).
    pub tcr: u8,
    /// Timer Output Compare Control Register (`0xFFFF_FE17`).
    pub tocr: u8,
    /// Input Capture Register (`0xFFFF_FE18..=0xFFFF_FE19`).
    pub ficr: u16,
    /// CPU cycle timestamp of the last FRT synchronization.
    pub(crate) frt_last_cycle: u64,
    /// Sub-prescaler remainder cycles accumulated for FRT.
    pub(crate) frt_frac: u32,

    // WDT (Watchdog Timer)
    /// Watchdog Timer Control/Status Register (`0xFFFF_FE80`).
    pub wtcsr: u8,
    /// Watchdog Timer Counter (`0xFFFF_FE81`).
    pub wtcnt: u8,
    /// Reset Control/Status Register (`0xFFFF_FE83`).
    pub rstcsr: u8,
    /// CPU cycle timestamp of the last WDT synchronization.
    pub(crate) wdt_last_cycle: u64,
    /// Sub-prescaler remainder cycles accumulated for WDT.
    pub(crate) wdt_frac: u32,

    // DIVU (Hardware Divider Unit)
    /// Divisor Register (`0xFFFF_FF00`).
    pub dvsr: u32,
    /// Dividend / Remainder High Register (`0xFFFF_FF10` / `0xFFFF_FF18`).
    pub dvdnth: u32,
    /// Dividend / Quotient Low Register (`0xFFFF_FF04` / `0xFFFF_FF14` / `0xFFFF_FF1C`).
    pub dvdntl: u32,
    /// Division Control Register (`0xFFFF_FF08`).
    pub dvcr: u32,
    /// Division Interrupt Vector Register (`0xFFFF_FF0C`).
    pub vcrdiv: u32,

    // DMAC (2-channel DMA Controller)
    /// DMA Channels 0 and 1.
    pub dma: [DmaChannel; 2],
    /// DMA Operation Register (`0xFFFF_FFB0`).
    pub dmaor: u32,

    // Cache, Standby, Bus State Controller, SCI, and UBC
    /// Standby Control Register (`0xFFFF_FE91`).
    pub sbycr: u8,
    /// Cache Control Register (`0xFFFF_FE92`).
    pub ccr: u8,
    /// Bus Control Register 1 (`0xFFFF_FFE0`).
    pub bcr1: u32,
    /// Bus Control Register 2 (`0xFFFF_FFE4`).
    pub bcr2: u32,
    /// Wait Control Register (`0xFFFF_FFE8`).
    pub wcr: u32,
    /// Individual Memory Control Register (`0xFFFF_FFEC`).
    pub mcr: u32,
    /// Refresh Timer Control/Status Register (`0xFFFF_FFF0`).
    pub rtcsr: u32,
    /// Refresh Timer Counter (`0xFFFF_FFF4`).
    pub rtcnt: u32,
    /// Refresh Time Constant Register (`0xFFFF_FFF8`).
    pub rtcor: u32,
    /// Serial Communication Interface registers (`SMR`, `BRR`, `SCR`, `TDR`, `SSR`, `RDR`).
    pub sci: [u8; 6],
    /// User Break Controller registers (`0xFFFF_FF40..=0xFFFF_FF7F`, 16 x 32-bit words).
    pub ubc: [u32; 16],
}

impl Default for Peripherals {
    fn default() -> Self {
        Self::new()
    }
}

impl Peripherals {
    /// Creates a freshly reset SH7604 on-chip peripheral block.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            ipra: 0,
            iprb: 0,
            vcra: 0,
            vcrb: 0,
            vcrc: 0,
            vcrd: 0,
            vcrwdt: 0,
            icr: 0,

            tier: 0x01,
            ftcsr: 0x00,
            frc: 0x0000,
            ocra: 0xFFFF,
            ocrb: 0xFFFF,
            tcr: 0x00,
            tocr: 0xE0,
            ficr: 0x0000,
            frt_last_cycle: 0,
            frt_frac: 0,

            wtcsr: 0x18,
            wtcnt: 0x00,
            rstcsr: 0x1F,
            wdt_last_cycle: 0,
            wdt_frac: 0,

            dvsr: 0,
            dvdnth: 0,
            dvdntl: 0,
            dvcr: 0,
            vcrdiv: 0,

            dma: [
                DmaChannel { sar: 0, dar: 0, tcr: 0, chcr: 0, vcrdma: 0, drcr: 0 },
                DmaChannel { sar: 0, dar: 0, tcr: 0, chcr: 0, vcrdma: 0, drcr: 0 },
            ],
            dmaor: 0,

            sbycr: 0x00,
            ccr: 0x00,
            bcr1: 0x03F0,
            bcr2: 0x00FC,
            wcr: 0xAAFF,
            mcr: 0x0000,
            rtcsr: 0x0000,
            rtcnt: 0x0000,
            rtcor: 0x0000,
            sci: [0x00, 0xFF, 0x00, 0xFF, 0x84, 0x00],
            ubc: [0; 16],
        }
    }

    /// Returns the FRT prescaler divisor (`8`, `32`, `128`), or `0` if external clock selected.
    #[inline]
    pub(crate) const fn frt_divider(&self) -> u32 {
        match self.tcr & 0x03 {
            0 => 8,
            1 => 32,
            2 => 128,
            _ => 0,
        }
    }

    /// Returns the WDT prescaler divisor from `WTCSR[2:0]`.
    #[inline]
    pub(crate) const fn wdt_divider(&self) -> u32 {
        WDT_DIVIDERS[(self.wtcsr & 0x07) as usize]
    }

    /// Advances the FRT up to `now` in O(1) time without looping per cycle.
    pub(crate) fn sync_frt(&mut self, now: u64) {
        if now <= self.frt_last_cycle {
            return;
        }
        let delta = now - self.frt_last_cycle;
        self.frt_last_cycle = now;

        let div = self.frt_divider();
        if div == 0 {
            return;
        }
        let total = u128::from(delta) + u128::from(self.frt_frac);
        let ticks = (total / u128::from(div)) as u64;
        self.frt_frac = (total % u128::from(div)) as u32;
        if ticks == 0 {
            return;
        }

        let old_frc = u64::from(self.frc);
        let ocra = u64::from(self.ocra);
        let ocrb = u64::from(self.ocrb);
        let cclra = (self.ftcsr & FTCSR_CCLRA) != 0;

        if !cclra {
            // Free-running modulo 65536.
            if ticks >= 0x1_0000 {
                self.ftcsr |= FTCSR_OCFA | FTCSR_OCFB | FTCSR_OVF;
            } else {
                let end = old_frc + ticks;
                if end >= 0x1_0000 {
                    self.ftcsr |= FTCSR_OVF;
                }
                if crossed_compare(old_frc, ticks, ocra, 0x1_0000) {
                    self.ftcsr |= FTCSR_OCFA;
                }
                if crossed_compare(old_frc, ticks, ocrb, 0x1_0000) {
                    self.ftcsr |= FTCSR_OCFB;
                }
            }
            self.frc = ((old_frc + ticks) & 0xFFFF) as u16;
        } else {
            // Clear on OCRA match: when FRC reaches OCRA, OCFA is set and the next tick wraps to 0.
            let mut rem = ticks;
            let mut cur = old_frc;

            // If FRC started strictly above OCRA, it must first count through 0xFFFF -> 0.
            if cur > ocra {
                let to_wrap = 0x1_0000 - cur;
                if rem < to_wrap {
                    if ocrb > cur && ocrb <= cur + rem {
                        self.ftcsr |= FTCSR_OCFB;
                    }
                    self.frc = (cur + rem) as u16;
                    return;
                }
                if ocrb > cur {
                    self.ftcsr |= FTCSR_OCFB;
                }
                self.ftcsr |= FTCSR_OVF;
                rem -= to_wrap;
                cur = 0;
                if ocrb == 0 {
                    self.ftcsr |= FTCSR_OCFB;
                }
                if ocra == 0 {
                    self.ftcsr |= FTCSR_OCFA;
                }
            }

            // Now cur <= ocra. Period from 0 to OCRA and back to 0 is (ocra + 1) ticks.
            let period = ocra + 1;
            let to_ocra = ocra - cur;
            if rem < to_ocra {
                if ocrb > cur && ocrb <= cur + rem {
                    self.ftcsr |= FTCSR_OCFB;
                }
                self.frc = (cur + rem) as u16;
                return;
            }

            // Reaches OCRA at least once.
            self.ftcsr |= FTCSR_OCFA;
            if ocrb > cur && ocrb <= ocra {
                self.ftcsr |= FTCSR_OCFB;
            }
            if ocra == 0xFFFF && rem > to_ocra {
                self.ftcsr |= FTCSR_OVF;
            }

            // Advance into the repeating [0..=ocra] cycle.
            let after_first = rem - to_ocra;
            if after_first == 0 {
                self.frc = ocra as u16;
            } else {
                // Step 1 after hitting OCRA wraps FRC to 0.
                let pos_in_cycles = after_first - 1;
                if pos_in_cycles >= period {
                    if ocrb <= ocra {
                        self.ftcsr |= FTCSR_OCFB;
                    }
                    if ocra == 0xFFFF {
                        self.ftcsr |= FTCSR_OVF;
                    }
                }
                let final_frc = pos_in_cycles % period;
                if ocrb <= final_frc || (pos_in_cycles >= period && ocrb <= ocra) {
                    self.ftcsr |= FTCSR_OCFB;
                }
                self.frc = final_frc as u16;
            }
        }
    }

    /// Advances the WDT up to `now` in O(1) time.
    pub(crate) fn sync_wdt(&mut self, now: u64) {
        if now <= self.wdt_last_cycle {
            return;
        }
        let delta = now - self.wdt_last_cycle;
        self.wdt_last_cycle = now;

        if (self.wtcsr & WTCSR_TME) == 0 {
            self.wdt_frac = 0;
            return;
        }
        let div = self.wdt_divider();
        let total = u128::from(delta) + u128::from(self.wdt_frac);
        let ticks = (total / u128::from(div)) as u64;
        self.wdt_frac = (total % u128::from(div)) as u32;
        if ticks == 0 {
            return;
        }
        let next = u64::from(self.wtcnt) + ticks;
        if next >= 256 {
            if (self.wtcsr & WTCSR_WT_IT) == 0 {
                self.wtcsr |= WTCSR_OVF;
            } else {
                self.rstcsr |= 0x80; // WOVF in watchdog mode
            }
        }
        self.wtcnt = (next & 0xFF) as u8;
    }

    /// Computes the earliest CPU cycle at which an unflagged, enabled FRT or WDT interrupt can fire.
    pub(crate) fn next_timer_event(&self) -> u64 {
        let mut next = u64::MAX;

        // FRT event prediction.
        let frt_pri = ((self.iprb >> 8) & 0x0F) as u8;
        let frt_div = self.frt_divider();
        if frt_pri > 0 && frt_div > 0 {
            let need_ocfa = (self.tier & TIER_OCIAE) != 0 && (self.ftcsr & FTCSR_OCFA) == 0;
            let need_ocfb = (self.tier & TIER_OCIBE) != 0 && (self.ftcsr & FTCSR_OCFB) == 0;
            let need_ovf = (self.tier & TIER_OVIE) != 0 && (self.ftcsr & FTCSR_OVF) == 0;
            let mut min_ticks = u64::MAX;
            let cur = u64::from(self.frc);
            if need_ocfa {
                let target = u64::from(self.ocra);
                let dt = if target > cur { target - cur } else { 0x1_0000 - cur + target };
                min_ticks = min_ticks.min(dt.max(1));
            }
            if need_ocfb {
                let target = u64::from(self.ocrb);
                let dt = if target > cur { target - cur } else { 0x1_0000 - cur + target };
                min_ticks = min_ticks.min(dt.max(1));
            }
            if need_ovf {
                let dt = 0x1_0000 - cur;
                min_ticks = min_ticks.min(dt.max(1));
            }
            if min_ticks != u64::MAX {
                let cycles_needed = min_ticks
                    .saturating_mul(u64::from(frt_div))
                    .saturating_sub(u64::from(self.frt_frac));
                next = next.min(self.frt_last_cycle.saturating_add(cycles_needed.max(1)));
            }
        }

        // WDT event prediction (interval timer mode).
        let wdt_pri = ((self.ipra >> 4) & 0x0F) as u8;
        if wdt_pri > 0
            && (self.wtcsr & WTCSR_TME) != 0
            && (self.wtcsr & WTCSR_WT_IT) == 0
            && (self.wtcsr & WTCSR_OVF) == 0
        {
            let ticks = 256u64 - u64::from(self.wtcnt);
            let div = u64::from(self.wdt_divider());
            let cycles_needed = ticks.saturating_mul(div).saturating_sub(u64::from(self.wdt_frac));
            next = next.min(self.wdt_last_cycle.saturating_add(cycles_needed.max(1)));
        }

        next
    }

    /// Returns the highest-priority pending on-chip peripheral interrupt as `(priority, vector)`.
    /// Returns `(0, 0)` when no on-chip interrupt is pending.
    #[must_use]
    pub(crate) fn highest_internal_irq(&self) -> (u8, u8) {
        let mut best_pri = 0u8;
        let mut best_vec = 0u8;

        // DIVU overflow interrupt.
        if (self.dvcr & (DVCR_OVF | DVCR_OVFIE)) == (DVCR_OVF | DVCR_OVFIE) {
            let pri = ((self.ipra >> 12) & 0x0F) as u8;
            if pri > best_pri {
                best_pri = pri;
                best_vec = (self.vcrdiv & 0x7F) as u8;
            }
        }

        // DMAC channel 0 and channel 1 interrupts.
        if (self.dmaor & DMAOR_DME) != 0 {
            let pri = ((self.ipra >> 8) & 0x0F) as u8;
            if pri > best_pri {
                if (self.dma[0].chcr & (CHCR_TE | CHCR_IE)) == (CHCR_TE | CHCR_IE) {
                    best_pri = pri;
                    best_vec = (self.dma[0].vcrdma & 0x7F) as u8;
                } else if (self.dma[1].chcr & (CHCR_TE | CHCR_IE)) == (CHCR_TE | CHCR_IE) {
                    best_pri = pri;
                    best_vec = (self.dma[1].vcrdma & 0x7F) as u8;
                }
            }
        }

        // WDT interval timer interrupt.
        if (self.wtcsr & WTCSR_WT_IT) == 0 && (self.wtcsr & WTCSR_OVF) != 0 {
            let pri = ((self.ipra >> 4) & 0x0F) as u8;
            if pri > best_pri {
                best_pri = pri;
                best_vec = ((self.vcrwdt >> 8) & 0x7F) as u8;
            }
        }

        // FRT interrupts (ICI > OCI > OVI).
        let frt_pri = ((self.iprb >> 8) & 0x0F) as u8;
        if frt_pri > best_pri {
            if (self.tier & TIER_ICIE) != 0 && (self.ftcsr & FTCSR_ICF) != 0 {
                best_pri = frt_pri;
                best_vec = ((self.vcrc >> 8) & 0x7F) as u8;
            } else if ((self.tier & TIER_OCIAE) != 0 && (self.ftcsr & FTCSR_OCFA) != 0)
                || ((self.tier & TIER_OCIBE) != 0 && (self.ftcsr & FTCSR_OCFB) != 0)
            {
                best_pri = frt_pri;
                best_vec = (self.vcrc & 0x7F) as u8;
            } else if (self.tier & TIER_OVIE) != 0 && (self.ftcsr & FTCSR_OVF) != 0 {
                best_pri = frt_pri;
                best_vec = ((self.vcrd >> 8) & 0x7F) as u8;
            }
        }

        (best_pri, best_vec)
    }

    /// Executes a 32-by-32 signed division (triggered by writing `DVDNT`).
    fn exec_div32(&mut self, dividend_u32: u32) {
        let dividend = i64::from(dividend_u32 as i32);
        let divisor = i64::from(self.dvsr as i32);
        if divisor == 0 {
            self.dvcr |= DVCR_OVF;
            self.dvdntl = if dividend >= 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
            self.dvdnth = dividend_u32;
            return;
        }
        if dividend == i64::from(i32::MIN) && divisor == -1 {
            self.dvcr |= DVCR_OVF;
            self.dvdntl = 0x7FFF_FFFF;
            self.dvdnth = 0;
            return;
        }
        let q = (dividend / divisor) as i32 as u32;
        let r = (dividend % divisor) as i32 as u32;
        self.dvdntl = q;
        self.dvdnth = r;
    }

    /// Executes a 64-by-32 signed division (triggered by writing `DVDNTL`).
    fn exec_div64(&mut self, dvdntl_u32: u32) {
        let dividend = (((u64::from(self.dvdnth)) << 32) | u64::from(dvdntl_u32)) as i64;
        let divisor = i64::from(self.dvsr as i32);
        if divisor == 0 {
            self.dvcr |= DVCR_OVF;
            self.dvdntl = if dividend >= 0 { 0x7FFF_FFFF } else { 0x8000_0000 };
            return;
        }
        if dividend == i64::MIN && divisor == -1 {
            self.dvcr |= DVCR_OVF;
            self.dvdntl = 0x7FFF_FFFF;
            self.dvdnth = 0;
            return;
        }
        let q = dividend / divisor;
        let r = dividend % divisor;
        if q > i64::from(i32::MAX) {
            self.dvcr |= DVCR_OVF;
            self.dvdntl = 0x7FFF_FFFF;
            self.dvdnth = r as i32 as u32;
        } else if q < i64::from(i32::MIN) {
            self.dvcr |= DVCR_OVF;
            self.dvdntl = 0x8000_0000;
            self.dvdnth = r as i32 as u32;
        } else {
            self.dvdntl = q as i32 as u32;
            self.dvdnth = r as i32 as u32;
        }
    }
}

/// Returns `true` if advancing `cur` by `ticks` modulo `modulus` hits `target` (exclusive of `cur`,
/// inclusive of `cur + ticks`).
#[inline]
const fn crossed_compare(cur: u64, ticks: u64, target: u64, modulus: u64) -> bool {
    let dist = if target > cur { target - cur } else { modulus - cur + target };
    ticks >= dist
}

impl Sh2 {
    /// Synchronizes deferred FRT and WDT counters to `self.cycles` and refreshes cached IRQ/event
    /// state.
    pub fn sync_timers(&mut self) {
        let now = self.cycles;
        self.periph.sync_frt(now);
        self.periph.sync_wdt(now);
        self.refresh_periph_caches();
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn sync_timers_cold(&mut self) {
        // An asking for an idle-loop skip (`note_back`) is dropped here, outside `Sh2::run`.
        self.spin.ask = false;
        self.sync_timers();
    }

    /// Recomputes cached `internal_irq_level` and `next_event_cycle` from peripheral state.
    #[inline]
    pub(crate) fn refresh_periph_caches(&mut self) {
        self.irq_check = true;
        let (pri, _) = self.periph.highest_internal_irq();
        self.internal_irq_level = pri;
        self.next_event_cycle = self.periph.next_timer_event();
    }

    /// Triggers an FRT input capture event at the current CPU cycle: copies `FRC` into `FICR`,
    /// sets `FTCSR.ICF`, and updates cached interrupt state.
    pub fn trigger_frt_input_capture(&mut self) {
        self.sync_timers();
        self.periph.ficr = self.periph.frc;
        self.periph.ftcsr |= FTCSR_ICF;
        self.refresh_periph_caches();
    }

    /// Executes one transfer unit on DMAC channel `ch` (`0` or `1`) using `bus` (for external DREQ
    /// transfers when `CHCR.AR == 0` or single-stepping). Returns `true` if a transfer was performed.
    pub fn dma_step_channel<B: Bus>(&mut self, bus: &mut B, ch: usize) -> bool {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.dma_step_channel_body(&mut bus, ch)
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.dma_step_channel_body(bus, ch)
    }

    #[cfg_attr(not(feature = "dyn-bus"), inline(always))]
    #[cfg_attr(feature = "dyn-bus", inline(never))]
    fn dma_step_channel_body<B: Bus>(&mut self, bus: &mut B, ch: usize) -> bool {
        let ch = ch & 1;
        if (self.periph.dmaor & DMAOR_DME) == 0 {
            return false;
        }
        let chcr = self.periph.dma[ch].chcr;
        if (chcr & CHCR_DE) == 0 || (chcr & CHCR_TE) != 0 {
            return false;
        }
        self.dma_transfer_unit(bus, ch);
        self.refresh_periph_caches();
        true
    }

    /// Runs any enabled auto-request DMAC channel (`DMAOR.DME == 1 && CHCR.DE == 1 && CHCR.TE == 0
    /// && CHCR.AR == 1`) to completion (capped at `max_units` transfers to prevent infinite loops
    /// if `TCR == 0` with huge counts).
    pub(crate) fn run_auto_dma<B: Bus>(&mut self, bus: &mut B) {
        if (self.periph.dmaor & DMAOR_DME) == 0 {
            return;
        }
        for ch in 0..2 {
            loop {
                let chcr = self.periph.dma[ch].chcr;
                if (chcr & CHCR_DE) == 0 || (chcr & CHCR_TE) != 0 || (chcr & CHCR_AR) == 0 {
                    break;
                }
                self.dma_transfer_unit(bus, ch);
            }
        }
        self.refresh_periph_caches();
    }

    fn dma_transfer_unit<B: Bus>(&mut self, bus: &mut B, ch: usize) {
        let chcr = self.periph.dma[ch].chcr;
        let ts = (chcr >> 10) & 0x03;
        let sm = (chcr >> 12) & 0x03;
        let dm = (chcr >> 14) & 0x03;

        let mut sar = self.periph.dma[ch].sar;
        let mut dar = self.periph.dma[ch].dar;
        let mut tcr = self.periph.dma[ch].tcr & 0x00FF_FFFF;
        if tcr == 0 {
            tcr = 0x0100_0000;
        }

        let step_addr = |addr: u32, mode: u32, size: u32| -> u32 {
            match mode {
                1 => addr.wrapping_add(size),
                2 => addr.wrapping_sub(size),
                _ => addr,
            }
        };

        match ts {
            0 => {
                // 8-bit byte transfer.
                let v = self.dma_read_u8_internal(bus, sar);
                self.write_u8_internal(bus, dar, v);
                sar = step_addr(sar, sm, 1);
                dar = step_addr(dar, dm, 1);
                tcr = tcr.saturating_sub(1);
                self.cycles = self.cycles.wrapping_add(2);
            }
            1 => {
                // 16-bit word transfer.
                let v = self.dma_read_u16_internal(bus, sar);
                self.write_u16_internal(bus, dar, v);
                sar = step_addr(sar, sm, 2);
                dar = step_addr(dar, dm, 2);
                tcr = tcr.saturating_sub(1);
                self.cycles = self.cycles.wrapping_add(2);
            }
            2 => {
                // 32-bit longword transfer.
                let v = self.dma_read_u32_internal(bus, sar);
                self.write_u32_internal(bus, dar, v);
                sar = step_addr(sar, sm, 4);
                dar = step_addr(dar, dm, 4);
                tcr = tcr.saturating_sub(1);
                self.cycles = self.cycles.wrapping_add(2);
            }
            _ => {
                // 16-byte (4 x 32-bit longword) burst transfer.
                let count = tcr.min(4);
                for _ in 0..count {
                    let v = self.dma_read_u32_internal(bus, sar);
                    self.write_u32_internal(bus, dar, v);
                    sar = step_addr(sar, sm, 4);
                    dar = step_addr(dar, dm, 4);
                    tcr = tcr.saturating_sub(1);
                }
                self.cycles = self.cycles.wrapping_add(u64::from(count) * 2);
            }
        }

        self.periph.dma[ch].sar = sar;
        self.periph.dma[ch].dar = dar;
        self.periph.dma[ch].tcr = tcr & 0x00FF_FFFF;
        if tcr == 0 {
            self.periph.dma[ch].chcr |= CHCR_TE;
        }
    }

    /// Reads an 8-bit on-chip peripheral register at `addr` (`0xFFFF_FE00..=0xFFFF_FFFF`).
    pub(crate) fn periph_read_u8(&mut self, addr: u32) -> u8 {
        let reg = addr & 0x1FF;
        match reg {
            0x00..=0x05 => self.periph.sci[reg as usize],
            0x10 => self.periph.tier | 0x01,
            0x11 => {
                self.sync_timers();
                self.periph.ftcsr
            }
            0x12 => {
                self.sync_timers();
                (self.periph.frc >> 8) as u8
            }
            0x13 => {
                self.sync_timers();
                self.periph.frc as u8
            }
            0x14 => {
                let ocr = if (self.periph.tocr & TOCR_OCRS) != 0 {
                    self.periph.ocrb
                } else {
                    self.periph.ocra
                };
                (ocr >> 8) as u8
            }
            0x15 => {
                let ocr = if (self.periph.tocr & TOCR_OCRS) != 0 {
                    self.periph.ocrb
                } else {
                    self.periph.ocra
                };
                ocr as u8
            }
            0x16 => self.periph.tcr,
            0x17 => self.periph.tocr | 0xE0,
            0x18 => (self.periph.ficr >> 8) as u8,
            0x19 => self.periph.ficr as u8,
            0x60 => (self.periph.iprb >> 8) as u8,
            0x61 => self.periph.iprb as u8,
            0x62 => (self.periph.vcra >> 8) as u8,
            0x63 => self.periph.vcra as u8,
            0x64 => (self.periph.vcrb >> 8) as u8,
            0x65 => self.periph.vcrb as u8,
            0x66 => (self.periph.vcrc >> 8) as u8,
            0x67 => self.periph.vcrc as u8,
            0x68 => (self.periph.vcrd >> 8) as u8,
            0x69 => self.periph.vcrd as u8,
            0x71 => self.periph.dma[0].drcr,
            0x72 => self.periph.dma[1].drcr,
            0x80 => {
                self.sync_timers();
                self.periph.wtcsr | 0x18
            }
            0x81 => {
                self.sync_timers();
                self.periph.wtcnt
            }
            0x83 => self.periph.rstcsr | 0x1F,
            0x91 => self.periph.sbycr,
            0x92 => self.periph.ccr,
            0xE0 => (self.periph.icr >> 8) as u8,
            0xE1 => self.periph.icr as u8,
            0xE2 => (self.periph.ipra >> 8) as u8,
            0xE3 => self.periph.ipra as u8,
            0xE4 => (self.periph.vcrwdt >> 8) as u8,
            0xE5 => self.periph.vcrwdt as u8,
            0x100..=0x1FF => {
                let word = self.periph_read_u32(addr & !3);
                let shift = (3 - (addr & 3)) * 8;
                ((word >> shift) & 0xFF) as u8
            }
            _ => 0,
        }
    }

    /// Reads a 16-bit big-endian on-chip peripheral register at `addr`.
    pub(crate) fn periph_read_u16(&mut self, addr: u32) -> u16 {
        let reg = addr & 0x1FF;
        match reg {
            0x12 => {
                self.sync_timers();
                self.periph.frc
            }
            0x14 => {
                if (self.periph.tocr & TOCR_OCRS) != 0 {
                    self.periph.ocrb
                } else {
                    self.periph.ocra
                }
            }
            0x18 => self.periph.ficr,
            0x60 => self.periph.iprb,
            0x62 => self.periph.vcra,
            0x64 => self.periph.vcrb,
            0x66 => self.periph.vcrc,
            0x68 => self.periph.vcrd,
            0xE0 => self.periph.icr,
            0xE2 => self.periph.ipra,
            0xE4 => self.periph.vcrwdt,
            0x100..=0x1FF => {
                let word = self.periph_read_u32(addr & !3);
                if (addr & 2) == 0 { (word >> 16) as u16 } else { word as u16 }
            }
            _ => {
                let hi = self.periph_read_u8(addr);
                let lo = self.periph_read_u8(addr.wrapping_add(1));
                u16::from_be_bytes([hi, lo])
            }
        }
    }

    /// Reads a 32-bit big-endian on-chip peripheral register at `addr`.
    pub(crate) fn periph_read_u32(&mut self, addr: u32) -> u32 {
        let reg = addr & 0x1FC;
        match reg {
            0x100 => self.periph.dvsr,
            0x104 => self.periph.dvdntl,
            0x108 => self.periph.dvcr,
            0x10C => self.periph.vcrdiv,
            0x110 | 0x118 => self.periph.dvdnth,
            0x114 | 0x11C => self.periph.dvdntl,
            0x140..=0x17C => self.periph.ubc[((reg - 0x140) >> 2) as usize],
            0x180 => self.periph.dma[0].sar,
            0x184 => self.periph.dma[0].dar,
            0x188 => self.periph.dma[0].tcr,
            0x18C => self.periph.dma[0].chcr,
            0x190 => self.periph.dma[1].sar,
            0x194 => self.periph.dma[1].dar,
            0x198 => self.periph.dma[1].tcr,
            0x19C => self.periph.dma[1].chcr,
            0x1A0 => self.periph.dma[0].vcrdma,
            0x1A8 => self.periph.dma[1].vcrdma,
            0x1B0 => self.periph.dmaor,
            0x1E0 => self.periph.bcr1,
            0x1E4 => self.periph.bcr2,
            0x1E8 => self.periph.wcr,
            0x1EC => self.periph.mcr,
            0x1F0 => self.periph.rtcsr,
            0x1F4 => self.periph.rtcnt,
            0x1F8 => self.periph.rtcor,
            _ if reg >= 0x100 => 0,
            _ => {
                let hi = self.periph_read_u16(addr);
                let lo = self.periph_read_u16(addr.wrapping_add(2));
                (u32::from(hi) << 16) | u32::from(lo)
            }
        }
    }

    /// Writes an 8-bit on-chip peripheral register at `addr`.
    pub(crate) fn periph_write_u8<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u8) {
        let reg = addr & 0x1FF;
        match reg {
            0x00..=0x05 => {
                self.periph.sci[reg as usize] = val;
            }
            0x10 => {
                self.sync_timers();
                self.periph.tier = (val & 0x8E) | 0x01;
                self.refresh_periph_caches();
            }
            0x11 => {
                self.sync_timers();
                // Bits 7, 3, 2, 1 are write-0-to-clear; bit 0 is CCLRA.
                self.periph.ftcsr = (self.periph.ftcsr & (val & 0x8E)) | (val & FTCSR_CCLRA);
                self.refresh_periph_caches();
            }
            0x12 => {
                self.sync_timers();
                self.periph.frc = (self.periph.frc & 0x00FF) | (u16::from(val) << 8);
                self.refresh_periph_caches();
            }
            0x13 => {
                self.sync_timers();
                self.periph.frc = (self.periph.frc & 0xFF00) | u16::from(val);
                self.refresh_periph_caches();
            }
            0x14 => {
                self.sync_timers();
                let target = if (self.periph.tocr & TOCR_OCRS) != 0 {
                    &mut self.periph.ocrb
                } else {
                    &mut self.periph.ocra
                };
                *target = (*target & 0x00FF) | (u16::from(val) << 8);
                self.refresh_periph_caches();
            }
            0x15 => {
                self.sync_timers();
                let target = if (self.periph.tocr & TOCR_OCRS) != 0 {
                    &mut self.periph.ocrb
                } else {
                    &mut self.periph.ocra
                };
                *target = (*target & 0xFF00) | u16::from(val);
                self.refresh_periph_caches();
            }
            0x16 => {
                self.sync_timers();
                self.periph.tcr = val & 0x83;
                self.periph.frt_frac = 0;
                self.refresh_periph_caches();
            }
            0x17 => {
                self.periph.tocr = (val & 0x13) | 0xE0;
            }
            0x60 => {
                self.periph.iprb = (self.periph.iprb & 0x00FF) | (u16::from(val) << 8);
                self.refresh_periph_caches();
            }
            0x61 => {
                // Low byte of IPRB is reserved (always 0 on SH7604).
                self.periph.iprb &= 0xFF00;
            }
            0x62 => self.periph.vcra = (self.periph.vcra & 0x00FF) | (u16::from(val & 0x7F) << 8),
            0x63 => self.periph.vcra = (self.periph.vcra & 0xFF00) | u16::from(val & 0x7F),
            0x64 => self.periph.vcrb = (self.periph.vcrb & 0x00FF) | (u16::from(val & 0x7F) << 8),
            0x65 => self.periph.vcrb = (self.periph.vcrb & 0xFF00) | u16::from(val & 0x7F),
            0x66 => {
                self.periph.vcrc = (self.periph.vcrc & 0x00FF) | (u16::from(val & 0x7F) << 8);
            }
            0x67 => {
                self.periph.vcrc = (self.periph.vcrc & 0xFF00) | u16::from(val & 0x7F);
            }
            0x68 => {
                self.periph.vcrd = (self.periph.vcrd & 0x00FF) | (u16::from(val & 0x7F) << 8);
            }
            0x69 => {
                self.periph.vcrd = (self.periph.vcrd & 0xFF00) | u16::from(val & 0x7F);
            }
            0x71 => self.periph.dma[0].drcr = val & 0x03,
            0x72 => self.periph.dma[1].drcr = val & 0x03,
            0x91 => self.periph.sbycr = val,
            0x92 => {
                // Writing bit 4 (CP = cache purge) self-clears.
                self.periph.ccr = val & !0x10;
            }
            0xE0 => self.periph.icr = (self.periph.icr & 0x00FF) | (u16::from(val & 0x01) << 8),
            0xE1 => self.periph.icr = (self.periph.icr & 0xFF00) | u16::from(val & 0x01),
            0xE2 => {
                self.periph.ipra = (self.periph.ipra & 0x00FF) | (u16::from(val) << 8);
                self.refresh_periph_caches();
            }
            0xE3 => {
                self.periph.ipra = (self.periph.ipra & 0xFF00) | u16::from(val & 0xF0);
                self.refresh_periph_caches();
            }
            0xE4 => {
                self.periph.vcrwdt = (self.periph.vcrwdt & 0x00FF) | (u16::from(val & 0x7F) << 8);
            }
            0xE5 => {
                self.periph.vcrwdt = (self.periph.vcrwdt & 0xFF00) | u16::from(val & 0x7F);
            }
            0x100..=0x1FF => {
                let aligned = addr & !3;
                let shift = (3 - (addr & 3)) * 8;
                let mask = !(0xFFu32 << shift);
                let cur = self.periph_read_u32(aligned);
                let next = (cur & mask) | (u32::from(val) << shift);
                self.periph_write_u32(bus, aligned, next);
            }
            _ => {}
        }
    }

    /// Writes a 16-bit big-endian on-chip peripheral register at `addr`.
    pub(crate) fn periph_write_u16<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        let reg = addr & 0x1FF;
        match reg {
            0x12 => {
                self.sync_timers();
                self.periph.frc = val;
                self.refresh_periph_caches();
            }
            0x14 => {
                self.sync_timers();
                if (self.periph.tocr & TOCR_OCRS) != 0 {
                    self.periph.ocrb = val;
                } else {
                    self.periph.ocra = val;
                }
                self.refresh_periph_caches();
            }
            0x60 => {
                self.periph.iprb = val & 0xFF00;
                self.refresh_periph_caches();
            }
            0x62 => self.periph.vcra = val & 0x7F7F,
            0x64 => self.periph.vcrb = val & 0x7F7F,
            0x66 => self.periph.vcrc = val & 0x7F7F,
            0x68 => self.periph.vcrd = val & 0x7F00,
            0x80 => {
                // SH7604 WDT password-protected 16-bit write:
                // high byte 0xA5 writes WTCSR, high byte 0x5A writes WTCNT.
                self.sync_timers();
                let hi = (val >> 8) as u8;
                let lo = val as u8;
                if hi == 0xA5 {
                    let prev_ovf = self.periph.wtcsr & WTCSR_OVF;
                    let new_ovf = prev_ovf & (lo & WTCSR_OVF);
                    self.periph.wtcsr = (lo & 0x67) | new_ovf | 0x18;
                    if (self.periph.wtcsr & WTCSR_TME) == 0 {
                        self.periph.wtcnt = 0;
                        self.periph.wdt_frac = 0;
                    }
                    self.refresh_periph_caches();
                } else if hi == 0x5A {
                    self.periph.wtcnt = lo;
                    self.periph.wdt_frac = 0;
                    self.refresh_periph_caches();
                }
            }
            0x82 => {
                // SH7604 RSTCSR password-protected 16-bit write.
                let hi = (val >> 8) as u8;
                let lo = val as u8;
                if hi == 0xA5 {
                    if (lo & 0x80) == 0 {
                        self.periph.rstcsr &= !0x80;
                    }
                } else if hi == 0x5A {
                    self.periph.rstcsr = (self.periph.rstcsr & 0x80) | (lo & 0x60) | 0x1F;
                }
            }
            0xE0 => self.periph.icr = val & 0x0101,
            0xE2 => {
                self.periph.ipra = val & 0xFFF0;
                self.refresh_periph_caches();
            }
            0xE4 => self.periph.vcrwdt = val & 0x7F7F,
            0x100..=0x1FF => {
                let aligned = addr & !3;
                let cur = self.periph_read_u32(aligned);
                let next = if (addr & 2) == 0 {
                    (cur & 0x0000_FFFF) | (u32::from(val) << 16)
                } else {
                    (cur & 0xFFFF_0000) | u32::from(val)
                };
                self.periph_write_u32(bus, aligned, next);
            }
            _ => {
                let [hi, lo] = val.to_be_bytes();
                self.periph_write_u8(bus, addr, hi);
                self.periph_write_u8(bus, addr.wrapping_add(1), lo);
            }
        }
    }

    /// Writes a 32-bit big-endian on-chip peripheral register at `addr`.
    pub(crate) fn periph_write_u32<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u32) {
        let reg = addr & 0x1FC;
        match reg {
            0x100 => self.periph.dvsr = val,
            0x104 => {
                self.periph.exec_div32(val);
                self.refresh_periph_caches();
            }
            0x108 => {
                self.periph.dvcr = val & (DVCR_OVF | DVCR_OVFIE);
                self.refresh_periph_caches();
            }
            0x10C => self.periph.vcrdiv = val & 0x0000_FFFF,
            0x110 | 0x118 => self.periph.dvdnth = val,
            0x114 => {
                self.periph.exec_div64(val);
                self.refresh_periph_caches();
            }
            0x11C => self.periph.dvdntl = val,
            0x140..=0x17C => self.periph.ubc[((reg - 0x140) >> 2) as usize] = val,
            0x180 => self.periph.dma[0].sar = val,
            0x184 => self.periph.dma[0].dar = val,
            0x188 => self.periph.dma[0].tcr = val & 0x00FF_FFFF,
            0x18C => {
                // TE is write-0-to-clear.
                let te = self.periph.dma[0].chcr & CHCR_TE & val;
                self.periph.dma[0].chcr = (val & !CHCR_TE) | te;
                self.run_auto_dma(bus);
            }
            0x190 => self.periph.dma[1].sar = val,
            0x194 => self.periph.dma[1].dar = val,
            0x198 => self.periph.dma[1].tcr = val & 0x00FF_FFFF,
            0x19C => {
                let te = self.periph.dma[1].chcr & CHCR_TE & val;
                self.periph.dma[1].chcr = (val & !CHCR_TE) | te;
                self.run_auto_dma(bus);
            }
            0x1A0 => self.periph.dma[0].vcrdma = val & 0x0000_FFFF,
            0x1A8 => self.periph.dma[1].vcrdma = val & 0x0000_FFFF,
            0x1B0 => {
                // AE and NMIF are write-0-to-clear.
                let sticky = self.periph.dmaor & 0x06 & val;
                self.periph.dmaor = (val & 0x09) | sticky;
                self.run_auto_dma(bus);
            }
            0x1E0 => self.periph.bcr1 = val & 0xFFFF,
            0x1E4 => self.periph.bcr2 = val & 0xFFFF,
            0x1E8 => self.periph.wcr = val & 0xFFFF,
            0x1EC => self.periph.mcr = val & 0xFFFF,
            0x1F0 => self.periph.rtcsr = val & 0xFFFF,
            0x1F4 => self.periph.rtcnt = val & 0xFF,
            0x1F8 => self.periph.rtcor = val & 0xFF,
            _ if reg >= 0x100 => {}
            _ => {
                self.periph_write_u16(bus, addr, (val >> 16) as u16);
                self.periph_write_u16(bus, addr.wrapping_add(2), val as u16);
            }
        }
    }
}
