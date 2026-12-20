//! Savestates.

use forge_state::{StateIo, Stateful};

use crate::Cpu;

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"9900", 1, |io, _| {
            self.wp.state(io);
            self.pc.state(io);
            self.st.state(io);
            self.idle.state(io);
            self.cycles.state(io);
            self.held.state(io);
            self.ram.state(io);
            self.flags.state(io);
            self.start.state(io);
            self.count.state(io);
            self.part.state(io);
            if io.loading() {
                (self.wp, self.pc) = (self.wp & 0xFFFE, self.pc & 0xFFFE);
                self.part &= 3;
            }
        });
    }
}
