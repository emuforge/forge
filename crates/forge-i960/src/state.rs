//! The savestate (`I960`, version 1).

use forge_state::{StateIo, Stateful};

use super::Cpu;

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"I960", 1, |io, _| {
            self.regs.state(io);
            self.ip.state(io);
            self.ac.state(io);
            self.pc.state(io);
            self.tc.state(io);
            self.sat.state(io);
            self.prcb.state(io);
            self.pin_vectors.state(io);
            self.pins.state(io);
            self.edges.state(io);
            self.check.state(io);
            self.cycles.state(io);
        });
    }
}
