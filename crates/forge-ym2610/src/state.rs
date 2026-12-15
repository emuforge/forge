//! Savestate serialization for [`Ym2610`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::Ym2610;
use crate::fm::EnvState;

impl Stateful for Ym2610 {
    /// Section `2610`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"2610", 1, |io, _| {
            self.ssg.state(io);
            self.addr_a.state(io);
            self.addr_b.state(io);
            self.status0.state(io);
            self.status1.state(io);
            self.flag_mask.state(io);
            self.timer_a_reload.state(io);
            self.timer_a_counter.state(io);
            self.timer_b_reload.state(io);
            self.timer_b_counter.state(io);
            self.timer_b_sub.state(io);
            self.timer_ctrl.state(io);
            self.ch2_slot_fnums.state(io);
            self.ch2_slot_blocks.state(io);
            self.ch2_slot_latches.state(io);
            self.lfo_enable.state(io);
            self.lfo_freq.state(io);
            self.lfo_cnt.state(io);
            self.lfo_step.state(io);
            self.eg_prescale.state(io);
            self.eg_clock.state(io);
            self.adpcm_a_div.state(io);
            self.adpcm_a_tl.state(io);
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
                    op.phase.state(io);
                    op.env_level.state(io);
                    let mut st = op.env_state as u8;
                    st.state(io);
                    if io.loading() {
                        match EnvState::from_u8(st) {
                            Some(v) => op.env_state = v,
                            None => io.fail("YM2610 FM operator envelope state invalid"),
                        }
                    }
                    op.key_on.state(io);
                    op.out_prev.state(io);
                }
            }
            for ch in &mut self.adpcm_a {
                ch.playing.state(io);
                ch.pan_l.state(io);
                ch.pan_r.state(io);
                ch.level.state(io);
                ch.start_reg.state(io);
                ch.end_reg.state(io);
                ch.cur_addr.state(io);
                ch.end_addr.state(io);
                ch.low_nibble.state(io);
                ch.acc.state(io);
                ch.step_idx.state(io);
                ch.sample.state(io);
            }
            let b = &mut self.adpcm_b;
            b.playing.state(io);
            b.repeat.state(io);
            b.pan_l.state(io);
            b.pan_r.state(io);
            b.start_reg.state(io);
            b.end_reg.state(io);
            b.delta_n.state(io);
            b.level.state(io);
            b.cur_addr.state(io);
            b.end_addr.state(io);
            b.low_nibble.state(io);
            b.phase.state(io);
            b.acc.state(io);
            b.prev_acc.state(io);
            b.step_size.state(io);
            if io.loading() {
                self.recompute_all_phase_incs();
                self.adpcm_a_active = 0;
                for (i, ch) in self.adpcm_a.iter().enumerate() {
                    if ch.playing || ch.sample != 0 {
                        self.adpcm_a_active |= 1 << i;
                    }
                }
            }
        });
    }
}
