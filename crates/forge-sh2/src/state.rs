//! Versioned savestate serialization for [`Sh2`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{Sh2, sr};

impl Stateful for Sh2 {
    /// Section `SH2\0`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() {
            self.sync_timers();
        }
        io.section(*b"SH2\0", 1, |io, _| {
            self.r.state(io);
            self.pc.state(io);
            self.delay_pc.state(io);
            self.in_delay_slot.state(io);
            self.pr.state(io);
            self.gbr.state(io);
            self.vbr.state(io);
            self.sr.state(io);
            self.mach.state(io);
            self.macl.state(io);
            self.sleeping.state(io);
            self.nmi_pending.state(io);
            self.ext_irl.state(io);
            self.cycles.state(io);
            self.internal_ram.state(io);

            // On-chip SH7604 peripherals.
            self.periph.ipra.state(io);
            self.periph.iprb.state(io);
            self.periph.vcra.state(io);
            self.periph.vcrb.state(io);
            self.periph.vcrc.state(io);
            self.periph.vcrd.state(io);
            self.periph.vcrwdt.state(io);
            self.periph.icr.state(io);

            self.periph.tier.state(io);
            self.periph.ftcsr.state(io);
            self.periph.frc.state(io);
            self.periph.ocra.state(io);
            self.periph.ocrb.state(io);
            self.periph.tcr.state(io);
            self.periph.tocr.state(io);
            self.periph.ficr.state(io);
            self.periph.frt_last_cycle.state(io);
            self.periph.frt_frac.state(io);

            self.periph.wtcsr.state(io);
            self.periph.wtcnt.state(io);
            self.periph.rstcsr.state(io);
            self.periph.wdt_last_cycle.state(io);
            self.periph.wdt_frac.state(io);

            self.periph.dvsr.state(io);
            self.periph.dvdnth.state(io);
            self.periph.dvdntl.state(io);
            self.periph.dvcr.state(io);
            self.periph.vcrdiv.state(io);

            for ch in &mut self.periph.dma {
                ch.sar.state(io);
                ch.dar.state(io);
                ch.tcr.state(io);
                ch.chcr.state(io);
                ch.vcrdma.state(io);
                ch.drcr.state(io);
            }
            self.periph.dmaor.state(io);

            self.periph.sbycr.state(io);
            self.periph.ccr.state(io);
            self.periph.bcr1.state(io);
            self.periph.bcr2.state(io);
            self.periph.wcr.state(io);
            self.periph.mcr.state(io);
            self.periph.rtcsr.state(io);
            self.periph.rtcnt.state(io);
            self.periph.rtcor.state(io);
            self.periph.sci.state(io);
            self.periph.ubc.state(io);

            if io.loading() {
                let frt_div = self.periph.frt_divider();
                let wdt_div = self.periph.wdt_divider();
                let sane = (self.sr & !sr::VALID_MASK) == 0
                    && self.ext_irl <= 15
                    && (frt_div == 0 || self.periph.frt_frac < frt_div)
                    && self.periph.wdt_frac < wdt_div
                    && self.periph.frt_last_cycle <= self.cycles
                    && self.periph.wdt_last_cycle <= self.cycles;
                if !sane {
                    io.fail("SH-2 savestate invariants violated");
                } else {
                    self.refresh_periph_caches();
                    self.spin.clear();
                }
            }
        });
    }
}
