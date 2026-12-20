//! Savestate serialization for [`Opl`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::tables::TREMOLO_PLACES;
use crate::{EnvState, Opl, OplVariant};

impl Stateful for Opl {
    /// Section `YOPL`, version 2.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"YOPL", 2, |io, version| self.state_as(io, version));
    }
}

impl Opl {
    /// What is in the section, in the layout of `version`.
    pub(crate) fn state_as(&mut self, io: &mut StateIo, version: u32) {
        let mut variant = self.variant as u8;
        variant.state(io);
        if io.loading() {
            match OplVariant::from_u8(variant) {
                Some(v) => self.variant = v,
                None => io.fail("OPL chip variant invalid"),
            }
        }
        self.addr0.state(io);
        self.addr1.state(io);
        self.wse.state(io);
        self.opl3_mode.state(io);
        self.four_op_mask.state(io);
        self.csm_enable.state(io);
        self.nts.state(io);
        self.csm_active.state(io);
        self.timer1_reload.state(io);
        self.timer1_counter.state(io);
        self.timer1_sub.state(io);
        self.timer2_reload.state(io);
        self.timer2_counter.state(io);
        self.timer2_sub.state(io);
        self.timer_ctrl.state(io);
        self.status_flags.state(io);
        self.am_depth.state(io);
        self.vib_depth.state(io);
        self.rhythm_mode.state(io);
        self.rhythm_keys.state(io);
        self.eg_clock.state(io);
        self.am_sub.state(io);
        self.am_place.state(io);
        self.vib_clock.state(io);
        self.noise_lfsr.state(io);

        for ch in &mut self.channels {
            ch.fnum.state(io);
            ch.block.state(io);
            ch.key_on.state(io);
            ch.feedback.state(io);
            ch.cnt.state(io);
            ch.pan_mask.state(io);
            for op in &mut ch.ops {
                op.am.state(io);
                op.vib.state(io);
                op.egt.state(io);
                op.ksr.state(io);
                op.mult.state(io);
                op.ksl.state(io);
                op.tl.state(io);
                op.ar.state(io);
                op.dr.state(io);
                op.sl.state(io);
                op.rr.state(io);
                op.waveform.state(io);
                op.phase.state(io);
                op.env_level.state(io);
                let mut st = op.env_state as u8;
                st.state(io);
                if io.loading() {
                    match EnvState::from_u8(st) {
                        Some(v) => op.env_state = v,
                        None => io.fail("OPL operator envelope state invalid"),
                    }
                }
                op.key_mask.state(io);
                op.out_prev.state(io);
                if version >= 2 {
                    op.keyed.state(io);
                } else if io.loading() {
                    // Version 1 took keys at once, and kept one bit less of the output.
                    op.keyed = op.key_mask != 0;
                    op.out_prev = op.out_prev.map(|v| v.clamp(-8_192, 8_191) * 2);
                }
            }
        }

        // Y8950 Delta-T ADPCM state.
        self.adpcm.ctrl1.state(io);
        self.adpcm.ctrl2.state(io);
        self.adpcm.playing.state(io);
        self.adpcm.repeat.state(io);
        self.adpcm.start_reg.state(io);
        self.adpcm.stop_reg.state(io);
        self.adpcm.delta_n.state(io);
        self.adpcm.level.state(io);
        self.adpcm.cur_addr.state(io);
        self.adpcm.end_addr.state(io);
        self.adpcm.low_nibble.state(io);
        self.adpcm.phase.state(io);
        self.adpcm.acc.state(io);
        self.adpcm.prev_acc.state(io);
        self.adpcm.step_size.state(io);

        if io.loading() {
            self.keys_written = true;
            let sane = self.am_place < TREMOLO_PLACES
                && self.am_sub < 64
                && self.timer1_sub < 4
                && self.timer2_sub < 16
                && self.noise_lfsr != 0
                && self.noise_lfsr < (1 << 23)
                && self.adpcm.step_size >= 127
                && self.adpcm.step_size <= 24576;
            if !sane {
                io.fail("OPL internal counter state invalid");
            }
        }
    }
}
