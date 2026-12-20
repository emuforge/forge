//! The processor's savestate.

use forge_state::{StateIo, Stateful};

use crate::Cpu;

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"Z800", 1, |io, _| {
            self.r.state(io);
            self.pc.state(io);
            self.fcw.state(io);
            self.other_sp.state(io);
            self.psap.state(io);
            self.refresh.state(io);
            self.halted.state(io);
            self.repeating.state(io);
            self.lines.state(io);
            self.cycles.state(io);
        });
        if io.loading() {
            self.spin.clear();
        }
    }
}
