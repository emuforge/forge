//! Savestates of [`Arm26`].

use forge_state::{StateIo, Stateful};

use crate::Arm26;

impl Stateful for Arm26 {
    /// Section `AR26`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"AR26", 1, |io, _| {
            self.r.state(io);
            self.pc.state(io);
            self.psr.state(io);
            for b in &mut self.bank_hi {
                b.state(io);
            }
            self.bank_mid.state(io);
            self.cycles.state(io);
        });
        if io.loading() {
            self.look = true;
            self.spin.clear();
        }
    }
}
