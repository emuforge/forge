//! Savestates: all of the Intel 8080 CPU state, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, flag};

impl Stateful for Cpu {
    /// Serializes the CPU in section `8080`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"8080", 1, |io, _| {
            let Self {
                a,
                f,
                bc,
                de,
                hl,
                sp,
                pc,
                inte,
                ei_delay,
                halted,
                int_pending,
                int_opcode,
                cycles,
                // Which chip it is belongs to the machine.
                i8085: _,
                masks: _,
                rst75: _,
                before_trap: _,
            } = self;
            a.state(io);
            f.state(io);
            bc.state(io);
            de.state(io);
            hl.state(io);
            sp.state(io);
            pc.state(io);
            inte.state(io);
            ei_delay.state(io);
            halted.state(io);
            int_pending.state(io);
            int_opcode.state(io);
            cycles.state(io);
            if io.loading() && (*f & !flag::MASK) != flag::ONE {
                io.fail("the 8080 status word has invalid fixed flag bits");
            }
        });
        if self.i8085 {
            io.section(*b"8085", 1, |io, _| {
                self.masks.state(io);
                self.rst75.state(io);
                self.masks &= 7;
                let mut before = self.before_trap.map_or(2, u8::from);
                before.state(io);
                self.before_trap = (before < 2).then_some(before == 1);
            });
        }
    }
}
