//! Versioned savestate serialization for [`Adsp21xx`].

use forge_state::{StateIo, Stateful};

use crate::{Adsp21xx, ComputeRegs, LoopEntry, Model, StatusEntry};

impl Model {
    const fn to_tag(self) -> u8 {
        match self {
            Self::Adsp2105 => 0,
            Self::Adsp2115 => 1,
            Self::Adsp2101 => 2,
        }
    }

    const fn from_tag(tag: u8) -> Self {
        match tag {
            1 => Self::Adsp2115,
            2 => Self::Adsp2101,
            _ => Self::Adsp2105,
        }
    }
}

impl Stateful for ComputeRegs {
    fn state(&mut self, io: &mut StateIo) {
        self.ax0.state(io);
        self.ax1.state(io);
        self.ay0.state(io);
        self.ay1.state(io);
        self.af.state(io);
        self.ar.state(io);
        self.mx0.state(io);
        self.mx1.state(io);
        self.my0.state(io);
        self.my1.state(io);
        self.mf.state(io);
        self.mr0.state(io);
        self.mr1.state(io);
        self.mr2.state(io);
        self.si.state(io);
        let mut se = self.se as u8;
        se.state(io);
        self.se = se as i8;
        let mut sb = self.sb as u8;
        sb.state(io);
        self.sb = sb as i8;
        self.sr0.state(io);
        self.sr1.state(io);
    }
}

impl Stateful for LoopEntry {
    fn state(&mut self, io: &mut StateIo) {
        self.end_addr.state(io);
        self.cond.state(io);
    }
}

impl Stateful for StatusEntry {
    fn state(&mut self, io: &mut StateIo) {
        self.astat.state(io);
        self.mstat.state(io);
        self.imask.state(io);
    }
}

impl Stateful for Adsp21xx {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"AD21", 1, |io, _ver| {
            let mut model_tag = self.model.to_tag();
            model_tag.state(io);
            self.model = Model::from_tag(model_tag);

            self.banks[0].state(io);
            self.banks[1].state(io);
            self.i.state(io);
            self.m.state(io);
            self.l.state(io);
            self.pc.state(io);
            self.px.state(io);
            self.cntr.state(io);
            self.astat.state(io);
            self.mstat.state(io);
            self.imask.state(io);
            self.icntl.state(io);
            self.irq_latch.state(io);
            self.irq_lines.state(io);
            self.pmovlay.state(io);
            self.dmovlay.state(io);
            self.flag_pins.state(io);

            self.pc_stack.state(io);
            self.pc_sp.state(io);
            self.pc_overflow.state(io);
            self.count_stack.state(io);
            self.count_sp.state(io);
            self.count_overflow.state(io);
            for entry in &mut self.loop_stack {
                entry.state(io);
            }
            self.loop_sp.state(io);
            self.loop_overflow.state(io);
            for entry in &mut self.status_stack {
                entry.state(io);
            }
            self.status_sp.state(io);
            self.status_overflow.state(io);

            self.idle.state(io);
            if io.loading() {
                self.nop_loop = false;
                self.jump_back = false;
                self.forget_poll_loop();
            }
            self.trapped.state(io);

            self.periph.ctrl_regs.state(io);
            self.periph.timer_prescale.state(io);
            self.periph.sport1_accum.state(io);
            self.periph.tx1.state(io);
            self.periph.rx1.state(io);
            self.periph.tx1_active.state(io);
            self.periph.sport0_accum.state(io);
            self.periph.tx0.state(io);
            self.periph.rx0.state(io);
            self.periph.tx0_active.state(io);

            self.cycles.state(io);
            if io.loading() {
                self.recompute_sport_periods();
            }
        });
    }
}
