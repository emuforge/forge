//! Versioned savestate serialization for [`V60`].

use forge_state::{StateIo, Stateful};

use crate::{Model, V60};

impl Model {
    const fn to_tag(self) -> u8 {
        match self {
            Self::V60 => 0,
            Self::V70 => 1,
        }
    }

    const fn from_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::V60),
            1 => Some(Self::V70),
            _ => None,
        }
    }
}

impl Stateful for V60 {
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() {
            self.flush_sp();
        }
        io.section(*b"V60C", 1, |io, _ver| {
            let mut tag = self.model.to_tag();
            tag.state(io);
            if io.loading() {
                if let Some(m) = Model::from_tag(tag) {
                    self.model = m;
                    self.addr_mask = m.addr_mask();
                } else {
                    io.fail("unknown V60 model tag");
                    return;
                }
            }

            self.r.state(io);
            self.pc.state(io);
            self.psw.state(io);
            self.preg.state(io);
            self.halted.state(io);
            self.nmi_pending.state(io);
            self.cycles.state(io);
        });
    }
}
