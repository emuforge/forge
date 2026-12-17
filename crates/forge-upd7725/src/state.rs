//! Versioned savestate serialization for [`Upd7725`].

use forge_state::{StateIo, Stateful};

use crate::{Flags, Model, Upd7725};

impl Model {
    const fn to_tag(self) -> u8 {
        match self {
            Self::Upd7725 => 0,
            Self::Upd96050 => 1,
        }
    }

    const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::Upd7725),
            1 => Some(Self::Upd96050),
            _ => None,
        }
    }
}

impl Stateful for Flags {
    fn state(&mut self, io: &mut StateIo) {
        let mut packed = self.to_u8();
        packed.state(io);
        if io.loading() {
            *self = Self::from_u8(packed);
        }
    }
}

impl Stateful for Upd7725 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"7725", 1, |io, _ver| {
            let mut tag = self.model.to_tag();
            tag.state(io);
            if io.loading() {
                if let Some(m) = Model::from_tag(tag) {
                    if self.model != m {
                        self.model = m;
                        self.prg.resize(m.prg_words(), 0);
                        self.drom.resize(m.drom_words(), 0);
                        self.dram.resize(m.dram_words(), 0);
                    }
                } else {
                    io.fail("unknown Upd7725 model tag");
                    return;
                }
            }

            self.pc.state(io);
            self.stack.state(io);
            self.sp.state(io);
            self.rp.state(io);
            self.dp.state(io);
            self.a.state(io);
            self.b.state(io);
            self.flaga.state(io);
            self.flagb.state(io);
            self.tr.state(io);
            self.trb.state(io);
            self.k.state(io);
            self.l.state(io);
            self.m.state(io);
            self.n.state(io);
            self.dr.state(io);
            self.sr.state(io);
            self.si.state(io);
            self.so.state(io);
            self.siack.state(io);
            self.soack.state(io);
            self.cycles.state(io);

            // Save Data RAM words (immutable PRG/DROM are preserved across loads).
            let expected = self.model.dram_words();
            self.dram.state(io);
            if io.loading() && self.dram.len() != expected {
                self.dram.resize(expected, 0);
            }
        });
    }
}
