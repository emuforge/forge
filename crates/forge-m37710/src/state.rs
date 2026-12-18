//! Savestate serialization (`M377` v1) for [`M37710`].

use forge_state::{StateIo, Stateful};

use crate::sfr::{SfrState, Timer};
use crate::{M37710, Variant};

impl Timer {
    fn state(&mut self, io: &mut StateIo) {
        self.reload.state(io);
        self.counter.state(io);
        self.mode.state(io);
        self.prescale_acc.state(io);
        self.running.state(io);
    }
}

impl SfrState {
    fn state(&mut self, io: &mut StateIo) {
        io.bytes(&mut self.port_latch);
        io.bytes(&mut self.port_dir);
        io.bytes(&mut self.adcon);
        for v in &mut self.ad_result {
            v.state(io);
        }
        io.bytes(&mut self.uart0);
        io.bytes(&mut self.uart1);
        self.tabsr.state(io);
        self.onsf.state(io);
        self.trgsr.state(io);
        self.udf.state(io);
        for t in &mut self.timers {
            t.state(io);
        }
        self.timer_cycles_acc.state(io);
        self.next_timer_event.state(io);
        self.wdt.state(io);
        self.wdcf.state(io);
        io.bytes(&mut self.pm);
        io.bytes(&mut self.icr);
        if io.loading() {
            self.recompute_pending_irq_mask();
        }
        io.bytes(&mut self.raw);
    }
}

impl Stateful for M37710 {
    /// Section `M377`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"M377", 1, |io, _| {
            let mut variant_tag: u8 = match self.variant {
                Variant::M37710 => 0,
                Variant::M37702 => 1,
            };
            variant_tag.state(io);
            if io.loading() {
                self.variant = match variant_tag {
                    0 => Variant::M37710,
                    1 => Variant::M37702,
                    _ => {
                        io.fail("invalid M37710 variant tag");
                        return;
                    }
                };
            }

            self.a.state(io);
            self.b.state(io);
            self.x.state(io);
            self.y.state(io);
            self.s.state(io);
            self.dpr.state(io);
            self.dt.state(io);
            self.pg.state(io);
            self.pc.state(io);
            self.p.state(io);
            self.ipl.state(io);
            self.cycles.state(io);
            self.waiting.state(io);
            self.stopped.state(io);
            self.internal_ram_enabled.state(io);
            io.bytes(&mut self.internal_ram);
            self.sfr.state(io);
        });
    }
}
