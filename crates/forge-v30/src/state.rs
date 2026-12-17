//! Versioned savestate serialization for [`V30`].

use forge_state::{StateIo, Stateful};

use crate::{Model, V30, v25::V25State};

impl Model {
    const fn to_tag(self) -> u8 {
        match self {
            Self::V20 => 0,
            Self::V30 => 1,
            Self::V33 => 2,
            Self::V25 => 3,
            Self::V30mz => 4,
            Self::V35 => 5,
            Self::V25S => 6,
            Self::V35S => 7,
        }
    }

    const fn from_tag(tag: u8) -> Self {
        match tag {
            0 => Self::V20,
            1 => Self::V30,
            2 => Self::V33,
            3 => Self::V25,
            5 => Self::V35,
            6 => Self::V25S,
            7 => Self::V35S,
            _ => Self::V30mz,
        }
    }
}

impl Stateful for V30 {
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() && self.model.is_v25_family() {
            self.v25_flush_active_bank();
            self.v25_flush_timers();
        }
        io.section(*b"V30C", 3, |io, ver| {
            let mut model_tag = self.model.to_tag();
            model_tag.state(io);
            self.model = Model::from_tag(model_tag);

            self.gpr.state(io);
            self.sreg.state(io);
            self.ip.state(io);
            self.flags.state(io);
            self.halted.state(io);
            self.irq_inhibit.state(io);
            self.nmi_pending.state(io);
            self.cycles.state(io);
            self.prefetch.state(io);
            self.prefetch_cs.state(io);
            self.prefetch_ip.state(io);
            self.prefetch_pos.state(io);
            self.prefetch_len.state(io);

            if ver >= 2 {
                self.v25.internal_ram.state(io);
                self.v25.sfr.state(io);
                self.v25.tm0.state(io);
                self.v25.md0.state(io);
                self.v25.tm1.state(io);
                self.v25.md1.state(io);
                self.v25.tm0_prescale.state(io);
                self.v25.md0_prescale.state(io);
                self.v25.tm1_prescale.state(io);
                self.v25.tb_cycles.state(io);
                self.v25.intp_level.state(io);
                self.v25.stopped.state(io);
            } else {
                self.v25 = V25State::new();
            }
            if io.loading() {
                self.v25.timer_accum = 0;
                self.v25.refresh_caches();
                self.refresh_model_caches();
            }
            if ver >= 3 {
                let mut pf_count = self.pf_count as u32;
                pf_count.state(io);
                self.pf_count = pf_count as i32;
                self.pf_reset.state(io);
                self.rep_op.state(io);
                self.rep_mode.state(io);
                self.rep_seg.state(io);
                self.rep_ip.state(io);
            } else {
                self.pf_count = 0;
                self.pf_reset = false;
                self.rep_op = 0;
            }
        });
    }
}
