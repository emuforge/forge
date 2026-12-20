//! Savestates.

use forge_state::{StateIo, Stateful};

use crate::{Port, Via};

impl Stateful for Port {
    fn state(&mut self, io: &mut StateIo) {
        self.out.state(io);
        self.direction.state(io);
        self.pins.state(io);
        self.latch.state(io);
        self.c1.state(io);
        self.c2.state(io);
        self.c2_out.state(io);
        self.pulse.state(io);
    }
}

impl Stateful for Via {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6522", 1, |io, _| {
            self.a.state(io);
            self.b.state(io);
            self.t1.state(io);
            self.t1_load.state(io);
            self.t1_latch.state(io);
            self.t1_armed.state(io);
            self.pb7.state(io);
            self.t2.state(io);
            self.t2_load.state(io);
            self.t2_low.state(io);
            self.t2_armed.state(io);
            self.shift.state(io);
            self.bits.state(io);
            self.until.state(io);
            self.clock.state(io);
            self.data.state(io);
            self.acr.state(io);
            self.pcr.state(io);
            self.flags.state(io);
            self.enabled.state(io);
            if io.loading() {
                self.bits = self.bits.min(8);
                self.until = self.until.min(0x200);
            }
        });
    }
}
