//! Savestates: all of the chip, with forge's [`Stateful`]. The samples that came out are not in a
//! state, and neither is which chip it is, which the machine gives to [`Psg::new`]; a state of the
//! other kind is refused.

use forge_state::{StateIo, Stateful};

use crate::{Kind, Psg, STEPS_PER_SAMPLE, SWING};

impl Kind {
    /// Its byte in a state.
    const fn byte(self) -> u8 {
        match self {
            Self::Ti => 0,
            Self::Sega => 1,
        }
    }
}

impl Stateful for Psg {
    /// It is a section of its own, `SN76`. After it has failed, another state has to be loaded.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"SN76", 1, |io, _| {
            let mut kind = self.kind.byte();
            let Self {
                kind: _,
                tone,
                volume,
                noise,
                latch,
                stereo,
                count,
                flip,
                shift,
                step,
                part,
                sum,
                out: _,
            } = self;
            kind.state(io);
            tone.state(io);
            volume.state(io);
            noise.state(io);
            latch.state(io);
            stereo.state(io);
            count.state(io);
            flip.state(io);
            shift.state(io);
            step.state(io);
            part.state(io);
            sum.state(io);
            if io.loading() {
                if kind != self.kind.byte() {
                    io.fail("the state is of the other SN76489");
                    return;
                }
                // The noise register is never 0: no shift leads there from another value.
                let widest = 1 << self.kind.noise_width();
                // A sum of at most four steps of the highest level.
                let most = 4 * (3 * SWING / 2 + SWING);
                let sane = self.tone.iter().all(|&t| t < 0x400)
                    && self.count.iter().all(|&c| c < 0x400)
                    && self.volume.iter().all(|&v| v < 16)
                    && self.noise < 8
                    && self.latch < 8
                    && self.flip < 8
                    && self.shift != 0
                    && u32::from(self.shift) < widest
                    && self.part < STEPS_PER_SAMPLE
                    && self.sum.iter().all(|s| s.abs() <= most);
                if !sane {
                    io.fail("the SN76489 has values that it cannot have");
                }
            }
        });
    }
}
