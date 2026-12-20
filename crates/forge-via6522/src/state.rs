//! Savestates.

use forge_state::{StateIo, Stateful};

use crate::{Port, Via6522};

impl Stateful for Port {
    fn state(&mut self, io: &mut StateIo) {
        self.out.state(io);
        self.ddr.state(io);
        self.pins.state(io);
        self.latch.state(io);
        self.c1.state(io);
        self.c2_in.state(io);
        self.c2_out.state(io);
        self.pulse.state(io);
    }
}

impl Stateful for Via6522 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6522", 1, |io, _| {
            self.a.state(io);
            self.b.state(io);
            self.pcr.state(io);
            self.acr.state(io);
            self.ifr.state(io);
            self.ier.state(io);
            self.t1.state(io);
            self.t1_latch.state(io);
            self.t1_armed.state(io);
            self.t2.state(io);
            self.t2_latch.state(io);
            self.t2_armed.state(io);
            self.pb7.state(io);
            self.sr.state(io);
            self.shifts.state(io);
            self.shift_in.state(io);
            self.shift_clock.state(io);
            self.shift_level.state(io);
        });
    }
}
