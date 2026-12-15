//! Savestate serialization for [`Ym2612`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::fm::EnvState;
use crate::{ChipVariant, Ym2612};

impl Stateful for Ym2612 {
    /// Section `2612`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"2612", 1, |io, _| {
            let mut variant = self.variant as u8;
            variant.state(io);
            if io.loading() {
                match ChipVariant::from_u8(variant) {
                    Some(v) => self.variant = v,
                    None => io.fail("YM2612 chip variant invalid"),
                }
            }
            self.addr0.state(io);
            self.addr1.state(io);
            self.status.state(io);
            self.busy_clocks.state(io);
            self.lfo_enable.state(io);
            self.lfo_freq.state(io);
            self.lfo_cnt.state(io);
            self.lfo_step.state(io);
            self.timer_a_reload.state(io);
            self.timer_a_counter.state(io);
            self.timer_b_reload.state(io);
            self.timer_b_counter.state(io);
            self.timer_b_sub.state(io);
            self.timer_ctrl.state(io);
            self.csm_active.state(io);
            self.dac_data.state(io);
            self.dac_enable.state(io);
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
                ch.pan_l.state(io);
                ch.pan_r.state(io);
                ch.ams.state(io);
                ch.pms.state(io);
                for op in &mut ch.ops {
                    op.dt.state(io);
                    op.mul.state(io);
                    op.tl.state(io);
                    op.ks.state(io);
                    op.ar.state(io);
                    op.am_on.state(io);
                    op.dr.state(io);
                    op.sr.state(io);
                    op.sl.state(io);
                    op.rr.state(io);
                    op.ssg_eg.state(io);
                    op.ssg_invert.state(io);
                    op.ssg_hold.state(io);
                    op.phase.state(io);
                    op.env_level.state(io);
                    let mut st = op.env_state as u8;
                    st.state(io);
                    if io.loading() {
                        match EnvState::from_u8(st) {
                            Some(v) => op.env_state = v,
                            None => io.fail("YM2612 FM operator envelope state invalid"),
                        }
                    }
                    op.key_on.state(io);
                    op.out_prev.state(io);
                }
            }
            if io.loading() {
                if self.lfo_freq > 7 || self.lfo_step >= 128 || self.timer_b_sub >= 16 {
                    io.fail("YM2612 internal counter state invalid");
                } else {
                    self.recompute_all_phase_incs();
                }
            }
        });
    }
}
