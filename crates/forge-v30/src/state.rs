//! Versioned savestate serialization for [`V30`].

use forge_state::{StateIo, Stateful};

use crate::{Model, V30};

impl Model {
    const fn to_tag(self) -> u8 {
        match self {
            Self::V20 => 0,
            Self::V30 => 1,
            Self::V33 => 2,
            Self::V25 => 3,
            Self::V30mz => 4,
        }
    }

    const fn from_tag(tag: u8) -> Self {
        match tag {
            0 => Self::V20,
            1 => Self::V30,
            2 => Self::V33,
            3 => Self::V25,
            _ => Self::V30mz,
        }
    }
}

impl Stateful for V30 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"V30C", 1, |io, _| {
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
        });
    }
}
