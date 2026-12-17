//! Savestate serialization for [`Ymf271`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{EnvState, Ymf271};

impl Stateful for EnvState {
    fn state(&mut self, io: &mut StateIo) {
        let mut tag = match self {
            Self::Off => 0u8,
            Self::Attack => 1u8,
            Self::Decay1 => 2u8,
            Self::Decay2 => 3u8,
            Self::Release => 4u8,
        };
        tag.state(io);
        if io.loading() {
            match tag {
                0 => *self = Self::Off,
                1 => *self = Self::Attack,
                2 => *self = Self::Decay1,
                3 => *self = Self::Decay2,
                4 => *self = Self::Release,
                _ => io.fail("invalid YMF271 envelope state tag"),
            }
        }
    }
}

impl Stateful for Ymf271 {
    /// Section `Y271`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"Y271", 1, |io, _| {
            self.addr_latch.state(io);
            self.status.state(io);
            self.pcm_end_flags.state(io);
            self.timer_a_reload.state(io);
            self.timer_a_counter.state(io);
            self.timer_b_reload.state(io);
            self.timer_b_counter.state(io);
            self.timer_b_sub.state(io);
            self.timer_ctrl.state(io);
            self.ext_addr.state(io);
            self.ext_read.state(io);
            self.ext_data.state(io);
            self.eg_clock.state(io);
            for g in &mut self.groups {
                g.sync.state(io);
                g.pfm.state(io);
            }
            for s in &mut self.slots {
                s.key_on.state(io);
                s.ext_en.state(io);
                s.ext_out.state(io);
                s.lfo_freq.state(io);
                s.lfo_wave.state(io);
                s.pms.state(io);
                s.ams.state(io);
                s.lfo_phase.state(io);
                s.dt.state(io);
                s.mul.state(io);
                s.tl.state(io);
                s.ks.state(io);
                s.ar.state(io);
                s.d1r.state(io);
                s.d2r.state(io);
                s.d1l.state(io);
                s.rr.state(io);
                s.fns.state(io);
                s.block.state(io);
                s.feedback.state(io);
                s.waveform.state(io);
                s.acc_on.state(io);
                s.algorithm.state(io);
                s.ch_level.state(io);
                s.phase.state(io);
                s.phase_inc.state(io);
                s.env_state.state(io);
                s.env_level.state(io);
                s.out_prev.state(io);
                s.acc_reg.state(io);
            }
            for p in &mut self.pcm {
                p.start_addr.state(io);
                p.end_addr.state(io);
                p.loop_addr.state(io);
                p.is_12bit.state(io);
                p.loop_en.state(io);
                p.alt_loop.state(io);
                p.ctrl.state(io);
                p.pos.state(io);
                p.reverse.state(io);
                p.active.state(io);
                p.fns.state(io);
                p.block.state(io);
                p.has_own_pitch.state(io);
            }
        });
    }
}
