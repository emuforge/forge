//! Savestates of [`Sh3`]: section `SH3\0`.

use forge_state::{StateIo, Stateful};

use crate::{Sh3, onchip::OnChip, sr};

impl Stateful for OnChip {
    fn state(&mut self, io: &mut StateIo) {
        self.irr0.state(io);
        self.ipr.state(io);
        self.intevt.state(io);
        self.intevt2.state(io);
        self.expevt.state(io);
        self.tra.state(io);
        for t in &mut self.tmu {
            t.tcor.state(io);
            t.tcnt.state(io);
            t.tcr.state(io);
            t.on.state(io);
            t.base.state(io);
        }
        for d in &mut self.dma {
            d.sar.state(io);
            d.dar.state(io);
            d.count.state(io);
            d.chcr.state(io);
            d.done.state(io);
        }
        self.dmaor.state(io);
        self.ports.state(io);
        self.high.state(io);
        self.low.state(io);
    }
}

impl Stateful for Sh3 {
    /// Section `SH3\0`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"SH3\0", 1, |io, _| {
            self.r.state(io);
            self.bank.state(io);
            self.pc.state(io);
            self.pr.state(io);
            self.gbr.state(io);
            self.vbr.state(io);
            self.ssr.state(io);
            self.spc.state(io);
            self.mach.state(io);
            self.macl.state(io);
            self.t.state(io);
            self.srx.state(io);
            self.sleeping.state(io);
            self.cycles.state(io);
            self.latch.state(io);
            self.on.state(io);
            self.cache.tags.state(io);
            self.cache.order.state(io);
            self.cache.dirty.state(io);
            self.cache.ccr.state(io);
            self.cache.bus_free.state(io);
            if io.loading() {
                let sane = self.t <= 1
                    && self.srx & !(sr::VALID & !sr::T) == 0
                    && self.on.tmu.iter().all(|t| t.base <= self.cycles + 1024);
                if !sane {
                    io.fail("SH-3 state out of range");
                    return;
                }
                self.refresh();
            }
        });
    }
}
