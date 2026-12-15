//! Versioned savestate serialization for [`Huc6280`] and [`Timer`].

use forge_state::{StateIo, Stateful};

use crate::{Huc6280, Timer};

impl Stateful for Timer {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"TIMR", 1, |io, _| {
            self.reload.state(io);
            self.counter.state(io);
            self.enabled.state(io);
            self.prescaler.state(io);
        });
    }
}

impl Stateful for Huc6280 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"H628", 1, |io, _| {
            self.a.state(io);
            self.x.state(io);
            self.y.state(io);
            self.s.state(io);
            self.p.state(io);
            self.pc.state(io);
            self.mpr.state(io);
            self.mpr_latch.state(io);
            self.high_speed.state(io);
            self.timer.state(io);
            self.irq_disable.state(io);
            self.tiq_pending.state(io);
            self.io_buffer.state(io);
            self.nmi_pending.state(io);
            self.prev_irq_inhibit.state(io);
        });
    }
}
