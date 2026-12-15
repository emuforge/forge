//! Savestate serialization for [`Ym2203`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::fm::EnvState;
use crate::{Prescaler, Ym2203};

impl Stateful for Ym2203 {
    /// Section `2203`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"2203", 1, |io, _| {
            self.ssg.state(io);
            self.addr.state(io);
            self.status.state(io);
            self.port_a_in.state(io);
            self.port_b_in.state(io);
            let mut pre = self.prescaler as u8;
            pre.state(io);
            if io.loading() {
                match Prescaler::from_u8(pre) {
                    Some(v) => self.prescaler = v,
                    None => io.fail("YM2203 prescaler state invalid"),
                }
            }
            self.timer_a_reload.state(io);
            self.timer_a_counter.state(io);
            self.timer_b_reload.state(io);
            self.timer_b_counter.state(io);
            self.timer_b_sub.state(io);
            self.timer_ctrl.state(io);
            self.csm_active.state(io);
            self.ch2_slot_fnums.state(io);
            self.ch2_slot_blocks.state(io);
            self.ch2_slot_latches.state(io);
            self.eg_prescale.state(io);
            self.eg_clock.state(io);
            for ch in &mut self.fm {
                ch.fnum.state(io);
                ch.block.state(io);
                ch.freq_latch.state(io);
                ch.algo.state(io);
                ch.feedback.state(io);
                for op in &mut ch.ops {
                    op.dt.state(io);
                    op.mul.state(io);
                    op.tl.state(io);
                    op.ks.state(io);
                    op.ar.state(io);
                    op.dr.state(io);
                    op.sr.state(io);
                    op.sl.state(io);
                    op.rr.state(io);
                    op.ssg_eg.state(io);
                    op.ssg_invert.state(io);
                    op.phase.state(io);
                    op.env_level.state(io);
                    let mut st = op.env_state as u8;
                    st.state(io);
                    if io.loading() {
                        match EnvState::from_u8(st) {
                            Some(v) => op.env_state = v,
                            None => io.fail("YM2203 FM operator envelope state invalid"),
                        }
                    }
                    op.key_on.state(io);
                    op.out_prev.state(io);
                }
            }
            if io.loading() {
                self.recompute_all_phase_incs();
            }
        });
    }
}
