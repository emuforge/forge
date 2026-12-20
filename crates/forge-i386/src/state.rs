//! Savestates: section `I386` version 1. The flags are kept as `EFLAGS`, and nothing derived is
//! kept.

use forge_state::{StateIo, Stateful};

use crate::{Core, Cpu, Segment, Table};

impl Stateful for Segment {
    fn state(&mut self, io: &mut StateIo) {
        self.selector.state(io);
        self.base.state(io);
        self.limit.state(io);
        self.access.state(io);
        self.big.state(io);
        if io.loading() {
            self.set_lengths();
        }
    }
}

impl Stateful for Table {
    fn state(&mut self, io: &mut StateIo) {
        self.base.state(io);
        self.limit.state(io);
    }
}

impl Stateful for Core {
    fn state(&mut self, io: &mut StateIo) {
        for r in &mut self.r[..8] {
            r.state(io);
        }
        self.eip.state(io);
        let mut flags = self.eflags();
        flags.state(io);
        for s in &mut self.s[..6] {
            s.state(io);
        }
        self.ldt.state(io);
        self.task.state(io);
        self.gdt.state(io);
        self.idt.state(io);
        for v in [&mut self.cr0, &mut self.cr2, &mut self.cr3] {
            v.state(io);
        }
        self.dr.state(io);
        self.tr67.state(io);
        self.cpl.state(io);
        self.intr.state(io);
        self.nmi.state(io);
        self.in_nmi.state(io);
        self.halted.state(io);
        self.shutdown.state(io);
        self.shadow.state(io);
        self.in_rep.state(io);
        self.taken.state(io);
        self.cycles.state(io);
        if io.loading() {
            self.set_eflags(flags);
        }
    }
}

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"I386", 1, |io, _| self.core.state(io));
    }
}
