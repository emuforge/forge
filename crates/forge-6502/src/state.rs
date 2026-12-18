//! Savestates: all of the processor, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::flag::{B, U};
use crate::{Cpu, Variant};

impl Stateful for Cpu {
    /// It is a section of its own, `6502`, version 1. After it has failed, another state has to
    /// be loaded.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"6502", 1, |io, _| {
            let Self {
                a,
                x,
                y,
                s,
                p,
                pc,
                variant,
                cycles,
                nmi_line,
                nmi_edge,
                irq_line,
                poll_nmi,
                poll_irq,
                interrupt,
                resetting,
                jammed,
                not_waits: _,
            } = self;
            a.state(io);
            x.state(io);
            y.state(io);
            s.state(io);
            p.state(io);
            pc.state(io);
            let mut kind = match variant {
                Variant::Nmos => 0u8,
                Variant::Ricoh2A03 => 1,
                Variant::Cmos65sc02 => 2,
            };
            kind.state(io);
            cycles.state(io);
            nmi_line.state(io);
            nmi_edge.state(io);
            irq_line.state(io);
            poll_nmi.state(io);
            poll_irq.state(io);
            interrupt.state(io);
            resetting.state(io);
            jammed.state(io);
            if io.loading() {
                *variant = match kind {
                    0 => Variant::Nmos,
                    1 => Variant::Ricoh2A03,
                    2 => Variant::Cmos65sc02,
                    _ => {
                        io.fail("the 6502 has no variant of this number");
                        *variant
                    }
                };
                // Bits 4 and 5 are not registers (wiki, "Status flags").
                *p = (*p & !B) | U;
            }
        });
    }
}
