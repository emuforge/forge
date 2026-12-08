//! Savestates for [`Pokey`] using forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Channel, DIV_15K, DIV_64K, Pokey};

impl Stateful for Channel {
    fn state(&mut self, io: &mut StateIo) {
        self.audf.state(io);
        self.audc.state(io);
        self.counter.state(io);
        self.out.state(io);
        self.hp_latch.state(io);
    }
}

impl Stateful for Pokey {
    /// Section `POKY`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"POKY", 1, |io, _| {
            for c in &mut self.ch {
                c.state(io);
            }
            self.audctl.state(io);
            self.irqen.state(io);
            self.irqst.state(io);
            self.skctl.state(io);
            self.skstat.state(io);
            self.kbcode.state(io);
            self.div64.state(io);
            self.div15.state(io);
            self.poly4.state(io);
            self.poly5.state(io);
            self.poly17.state(io);
            self.pot_target.state(io);
            self.pot_latch.state(io);
            self.pot_counter.state(io);
            self.pot_sub.state(io);
            self.allpot.state(io);
            self.pot_scanning.state(io);
            self.sample_accum.state(io);
            self.sample_sum.state(io);

            if io.loading() {
                if self.div64 == 0 || self.div64 > DIV_64K {
                    self.div64 = DIV_64K;
                }
                if self.div15 == 0 || self.div15 > DIV_15K {
                    self.div15 = DIV_15K;
                }
                if self.poly4 == 0 {
                    self.poly4 = 0x0F;
                }
                if self.poly5 == 0 {
                    self.poly5 = 0x1F;
                }
                if self.poly17 == 0 {
                    self.poly17 = 0x1FFFF;
                }
            }
        });
    }
}
