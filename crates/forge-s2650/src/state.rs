//! Savestates: all of the Signetics 2650 CPU state, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, psu};

impl Stateful for Cpu {
    /// Serializes the CPU in section `2650`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"2650", 1, |io, _| {
            let Self {
                r0,
                r1_bank0,
                r2_bank0,
                r3_bank0,
                r1_bank1,
                r2_bank1,
                r3_bank1,
                pc,
                ras,
                psu,
                psl,
                halted,
                cycles,
            } = self;
            r0.state(io);
            r1_bank0.state(io);
            r2_bank0.state(io);
            r3_bank0.state(io);
            r1_bank1.state(io);
            r2_bank1.state(io);
            r3_bank1.state(io);
            pc.state(io);
            ras.state(io);
            psu.state(io);
            psl.state(io);
            halted.state(io);
            cycles.state(io);
            if io.loading() {
                if *pc > 0x7FFF {
                    io.fail("the 2650 program counter exceeds 15 bits");
                }
                if (*psu & !psu::WRITABLE_MASK) != 0 {
                    io.fail("the 2650 PSU has invalid non-writable bits set");
                }
                if ras.iter().any(|&addr| addr > 0x7FFF) {
                    io.fail("the 2650 return address stack contains an address exceeding 15 bits");
                }
            }
        });
    }
}
