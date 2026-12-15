//! Savestate serialization for [`Ymz280b`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{SampleMode, Ymz280b};

impl Stateful for Ymz280b {
    /// Section `Y280`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"Y280", 1, |io, _| {
            self.addr.state(io);
            self.status.state(io);
            self.irq_mask.state(io);
            self.key_on_enable.state(io);
            self.irq_enable.state(io);
            self.mem_enable.state(io);
            self.mem_addr.state(io);

            for ch in &mut self.channels {
                ch.fn_reg.state(io);
                ch.key_on.state(io);
                let mut mode = ch.mode as u8;
                mode.state(io);
                if io.loading() {
                    match SampleMode::from_u8(mode) {
                        Some(m) => ch.mode = m,
                        None => io.fail("YMZ280B channel sample mode invalid"),
                    }
                }
                ch.loop_enable.state(io);
                ch.volume.state(io);
                ch.pan.state(io);
                ch.start_addr.state(io);
                ch.loop_start.state(io);
                ch.loop_end.state(io);
                ch.end_addr.state(io);
                ch.playing.state(io);
                ch.cur_addr.state(io);
                ch.low_nibble.state(io);
                ch.phase.state(io);
                ch.signal.state(io);
                ch.step_size.state(io);
                ch.prev_sample.state(io);
                ch.cur_sample.state(io);
                ch.loop_signal.state(io);
                ch.loop_step.state(io);
                ch.loop_state_saved.state(io);
            }

            if io.loading() {
                let sane = self.channels.iter().all(|ch| {
                    ch.pan <= 15
                        && ch.step_size >= 127
                        && ch.step_size <= 24576
                        && ch.loop_step >= 127
                        && ch.loop_step <= 24576
                        && ch.phase < 0x1_0000
                });
                if !sane {
                    io.fail("YMZ280B channel internal state invalid");
                }
            }
        });
    }
}
