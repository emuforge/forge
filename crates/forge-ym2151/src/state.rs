//! Savestate serialization for [`Ym2151`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::Ym2151;
use crate::fm::EnvState;

impl Stateful for Ym2151 {
    /// Section `2151`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"2151", 1, |io, _| {
            self.addr.state(io);
            self.status.state(io);
            self.test_reg.state(io);
            self.noise_en.state(io);
            self.noise_freq.state(io);
            self.noise_cnt.state(io);
            self.noise_lfsr.state(io);
            self.timer_a_reload.state(io);
            self.timer_a_counter.state(io);
            self.timer_b_reload.state(io);
            self.timer_b_counter.state(io);
            self.timer_b_sub.state(io);
            self.timer_ctrl.state(io);
            self.csm_active.state(io);
            self.lfo_freq.state(io);
            self.lfo_acc.state(io);
            self.lfo_step.state(io);
            self.lfo_wave.state(io);
            self.lfo_lfsr.state(io);
            self.amd.state(io);
            self.pmd.state(io);
            self.ct.state(io);
            self.eg_prescale.state(io);
            self.eg_clock.state(io);
            for ch in &mut self.channels {
                ch.kc.state(io);
                ch.kf.state(io);
                ch.algo.state(io);
                ch.feedback.state(io);
                ch.pan_r.state(io);
                ch.pan_l.state(io);
                ch.pms.state(io);
                ch.ams.state(io);
                for op in &mut ch.ops {
                    op.dt1.state(io);
                    op.mul.state(io);
                    op.tl.state(io);
                    op.ks.state(io);
                    op.ar.state(io);
                    op.ams_en.state(io);
                    op.d1r.state(io);
                    op.dt2.state(io);
                    op.d2r.state(io);
                    op.d1l.state(io);
                    op.rr.state(io);
                    op.phase.state(io);
                    op.env_level.state(io);
                    let mut st = op.env_state as u8;
                    st.state(io);
                    if io.loading() {
                        match EnvState::from_u8(st) {
                            Some(v) => op.env_state = v,
                            None => io.fail("YM2151 FM operator envelope state invalid"),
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
