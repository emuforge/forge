//! Savestate serialization for [`Cpu`] and its configuration using [`forge_state::Stateful`].

use forge_state::{StateIo, Stateful};

use crate::flag::{B, U};
use crate::{Config, Cpu, IllegalPolicy, Variant};

impl Stateful for Variant {
    fn state(&mut self, io: &mut StateIo) {
        let mut kind = match self {
            Self::Deco16 => 0u8,
            Self::Deco16Rockwell => 1,
            Self::Encrypted6502 => 2,
        };
        kind.state(io);
        if io.loading() {
            *self = match kind {
                0 => Self::Deco16,
                1 => Self::Deco16Rockwell,
                2 => Self::Encrypted6502,
                _ => {
                    io.fail("unknown DECO16 CPU variant");
                    *self
                }
            };
        }
    }
}

impl Stateful for IllegalPolicy {
    fn state(&mut self, io: &mut StateIo) {
        let mut kind = match self {
            Self::Nop => 0u8,
            Self::TrapVector => 1,
            Self::Halt => 2,
        };
        kind.state(io);
        if io.loading() {
            *self = match kind {
                0 => Self::Nop,
                1 => Self::TrapVector,
                2 => Self::Halt,
                _ => {
                    io.fail("unknown DECO16 illegal-opcode policy");
                    *self
                }
            };
        }
    }
}

impl Stateful for Config {
    fn state(&mut self, io: &mut StateIo) {
        let Self {
            variant,
            rockwell_bit_ops,
            vbl_opcode,
            deco16_custom_ops,
            trap_vector,
            illegal_policy,
            decryptor,
        } = self;
        variant.state(io);
        rockwell_bit_ops.state(io);
        vbl_opcode.state(io);
        deco16_custom_ops.state(io);
        trap_vector.state(io);
        illegal_policy.state(io);
        decryptor.state(io);
    }
}

impl Stateful for Cpu {
    /// Serializes the full DECO16 CPU state in section `DE16`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"DE16", 1, |io, _| {
            let Self {
                a,
                x,
                y,
                s,
                p,
                pc,
                config,
                cycles,
                nmi_line,
                nmi_edge,
                irq_line,
                poll_nmi,
                poll_irq,
                interrupt,
                resetting,
                halted,
                waiting_vbl,
            } = self;
            a.state(io);
            x.state(io);
            y.state(io);
            s.state(io);
            p.state(io);
            pc.state(io);
            config.state(io);
            cycles.state(io);
            nmi_line.state(io);
            nmi_edge.state(io);
            irq_line.state(io);
            poll_nmi.state(io);
            poll_irq.state(io);
            interrupt.state(io);
            resetting.state(io);
            halted.state(io);
            waiting_vbl.state(io);
            if io.loading() {
                // Keep architectural 6502 status invariants: U (bit 5) = 1, B (bit 4) = 0.
                *p = (*p & !B) | U;
            }
        });
    }
}
