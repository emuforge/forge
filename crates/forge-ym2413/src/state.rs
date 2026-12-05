//! Savestates: all of the chip, with forge's [`Stateful`]. The samples that came out are not in a
//! state, and neither are the built-in instruments, which the machine gives to [`Opll::new`], the
//! tables, which are made again, or what [`Opll::set_muted`] set.

use forge_state::{StateIo, Stateful, state_enum, state_struct};

use crate::tables::TREMOLO_PLACES;
use crate::{Eg, Op, Opll};

state_enum!(Eg { Damp, Attack, Decay, Sustain });
state_struct!(Op { phase, env, eg, key });

impl Stateful for Opll {
    /// It is a section of its own, `OPLL`. After it has failed, another state has to be loaded.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"OPLL", 1, |io, _| {
            let Self {
                patches: _,
                tables: _,
                address,
                user,
                rhythm,
                test,
                fnum,
                key,
                instrument,
                ops,
                feedback,
                counter,
                am,
                noise,
                sample,
                muted: _,
                out: _,
                derived: _,
            } = self;
            address.state(io);
            user.state(io);
            rhythm.state(io);
            test.state(io);
            fnum.state(io);
            key.state(io);
            instrument.state(io);
            ops.state(io);
            feedback.state(io);
            counter.state(io);
            am.state(io);
            noise.state(io);
            sample.state(io);
            if io.loading() {
                // A modulator's output halved fits in 12 bits; the noise register is never 0.
                let sane = self.rhythm < 0x40
                    && self.key.iter().all(|&k| k < 0x40)
                    && self.ops.iter().all(|op| op.env < 128 && op.phase < 1 << 19)
                    && self.feedback.iter().flatten().all(|f| (-2048..2048).contains(f))
                    && self.am < TREMOLO_PLACES
                    && self.noise != 0
                    && self.noise < 1 << 23;
                if !sane {
                    io.fail("the YM2413 has values that it cannot have");
                }
            }
        });
    }
}
