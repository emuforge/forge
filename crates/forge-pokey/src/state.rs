//! Savestates for [`Pokey`] using forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{DIV_15K, DIV_64K, POLY4, POLY5, POLY9, POLY17, Pokey};

/// The place of a counter of `bits` bits that holds `value`, in its sequence of `period`.
fn place(value: u32, bits: u32, tap: u32, period: u32) -> u32 {
    let mut s = (1u32 << bits) - 1;
    for at in 0..period {
        if s == value {
            return at;
        }
        s = (s >> 1) | (((s ^ (s >> tap)) & 1) << (bits - 1));
    }
    0
}

impl Pokey {
    /// Version 1 kept the counters' bits, one countdown for each channel and a pot prescaler.
    fn state_v1(&mut self, io: &mut StateIo) {
        for c in &mut self.ch {
            c.audf.state(io);
            c.audc.state(io);
            let mut counter = 0u8;
            counter.state(io);
            c.left = u32::from(counter) + 1;
            c.out.state(io);
            c.hp_latch.state(io);
        }
        for r in [
            &mut self.audctl,
            &mut self.irqen,
            &mut self.irqst,
            &mut self.skctl,
            &mut self.skstat,
            &mut self.kbcode,
        ] {
            r.state(io);
        }
        let (mut div, mut poly4, mut poly5, mut poly17) = ([0u8; 2], 0u8, 0u8, 0u32);
        div[0].state(io);
        div[1].state(io);
        poly4.state(io);
        poly5.state(io);
        poly17.state(io);
        (self.div64, self.div15) = (u32::from(div[0]), u32::from(div[1]));
        self.poly4 = place(u32::from(poly4), 4, 1, POLY4);
        self.poly5 = place(u32::from(poly5), 5, 2, POLY5);
        (self.poly9, self.poly17) = if self.audctl & 0x80 != 0 {
            (place(poly17, 9, 5, POLY9), 0)
        } else {
            (0, place(poly17, 17, 5, POLY17))
        };
        self.pot_target.state(io);
        self.pot_latch.state(io);
        self.pot_counter.state(io);
        0u8.state(io);
        self.allpot.state(io);
        self.pot_scanning.state(io);
        self.sample_accum.state(io);
        0i32.state(io);
        (self.sample_sum, self.level, self.pending) = (0.0, 0.0, 0);
    }
}

impl Stateful for Pokey {
    /// Section `POKY`, version 2: the polynomial counters are places in their sequences.
    fn state(&mut self, io: &mut StateIo) {
        self.settle();
        io.section(*b"POKY", 2, |io, version| {
            if version < 2 {
                self.state_v1(io);
            } else {
                for c in &mut self.ch {
                    c.audf.state(io);
                    c.audc.state(io);
                    c.left.state(io);
                    c.out.state(io);
                    c.hp_latch.state(io);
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
                self.poly9.state(io);
                self.poly17.state(io);
                self.pot_target.state(io);
                self.pot_latch.state(io);
                self.pot_counter.state(io);
                self.allpot.state(io);
                self.pot_scanning.state(io);
                self.pending.state(io);
                self.sample_accum.state(io);
                self.sample_sum.state(io);
                self.level.state(io);
            }
            if io.loading() {
                // Whatever the bytes say, every count stays in its range.
                self.div64 = self.div64.clamp(1, DIV_64K);
                self.div15 = self.div15.clamp(1, DIV_15K);
                self.poly4 %= POLY4;
                self.poly5 %= POLY5;
                self.poly9 %= POLY9;
                self.poly17 %= POLY17;
                self.sample_accum %= self.divider;
                for c in &mut self.ch {
                    c.left = c.left.clamp(1, 0x1_0007);
                }
                self.heard = 0;
                self.plan();
                self.pending = self.pending.min(self.until - 1);
            }
        });
    }
}
