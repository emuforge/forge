//! Versioned savestate serialization for [`Tms34010`].

use forge_state::{StateIo, Stateful};

use crate::{Model, Tms34010};

impl Model {
    const fn to_tag(self) -> u8 {
        match self {
            Self::Tms34010 => 0,
            Self::Tms34020 => 1,
        }
    }

    const fn from_tag(tag: u8) -> Self {
        match tag {
            1 => Self::Tms34020,
            _ => Self::Tms34010,
        }
    }
}

impl Stateful for Tms34010 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"T340", 1, |io, _ver| {
            let mut model_tag = self.model.to_tag();
            model_tag.state(io);
            self.model = Model::from_tag(model_tag);

            self.a.state(io);
            self.b.state(io);
            self.sp.state(io);
            self.pc.state(io);
            self.st.state(io);
            self.io.state(io);
            self.irq1_line.state(io);
            self.irq2_line.state(io);
            self.nmi_pending.state(io);
            self.vram_color_latch.state(io);
            self.cycles.state(io);
            if io.loading() {
                self.spin = crate::spin::Spin::NONE;
            }
        });
    }
}
