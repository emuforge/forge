//! Savestate serialization for [`Ics2115`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{Ics2115, NUM_VOICES};

impl Stateful for Ics2115 {
    /// Section `I215`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"I215", 1, |io, _| {
            self.clock_hz.state(io);
            self.reg_select.state(io);
            self.active_osc.state(io);
            self.active_osc_count.state(io);
            self.irq_enable.state(io);
            self.timer_irq_pending.state(io);
            self.last_irq_line.state(io);

            for timer in &mut self.timers {
                timer.preset.state(io);
                timer.prescale.state(io);
                timer.prescale_cnt.state(io);
                timer.counter.state(io);
                timer.running.state(io);
            }

            for voice in &mut self.voices {
                voice.osc_conf.state(io);
                voice.osc_fc.state(io);
                voice.start.state(io);
                voice.end.state(io);
                voice.acc.state(io);
                voice.vincr.state(io);
                voice.vstart.state(io);
                voice.vend.state(io);
                voice.vol_acc.state(io);
                voice.vol_prescale_cnt.state(io);
                voice.pan.state(io);
                voice.vctl.state(io);
                voice.osc_ctl.state(io);
                voice.saddr.state(io);
            }

            if io.loading() {
                let sane = self.clock_hz > 0
                    && usize::from(self.active_osc) < NUM_VOICES
                    && usize::from(self.active_osc_count) < NUM_VOICES;
                if !sane {
                    io.fail("ICS2115 global state invalid");
                }
            }
        });
    }
}
