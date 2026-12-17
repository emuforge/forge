//! Savestate serialization for [`MultiPcm`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{EnvState, MultiPcm};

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
                _ => io.fail("invalid MultiPCM envelope state tag"),
            }
        }
    }
}

impl Stateful for MultiPcm {
    /// Section `MPCM`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"MPCM", 1, |io, _| {
            self.cur_slot.state(io);
            self.cur_reg.state(io);
            self.banks.state(io);
            self.eg_clock.state(io);
            for ch in &mut self.channels {
                ch.regs.state(io);
                ch.sample_id.state(io);
                ch.header_dirty.state(io);
                ch.key_on.state(io);
                ch.playing.state(io);
                ch.is_12bit.state(io);
                ch.start_addr.state(io);
                ch.loop_start.state(io);
                ch.end_sample.state(io);
                ch.pos.state(io);
                ch.step.state(io);
                ch.octave.state(io);
                ch.fns.state(io);
                ch.pan.state(io);
                ch.tl_target.state(io);
                ch.tl_cur.state(io);
                ch.tl_interp.state(io);
                ch.damp.state(io);
                ch.ar.state(io);
                ch.d1r.state(io);
                ch.dl.state(io);
                ch.d2r.state(io);
                ch.rr.state(io);
                ch.rc.state(io);
                ch.env_state.state(io);
                ch.env_level.state(io);
                ch.lfo_freq.state(io);
                ch.vib_depth.state(io);
                ch.am_depth.state(io);
                ch.lfo_phase.state(io);
            }
        });
    }
}
