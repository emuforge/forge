//! Savestates: all of the CPU, with forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::{Cpu, Model, Timer};

impl Stateful for Cpu {
    /// It is a section of its own, `MC48`, version 1. After it has failed, another state has to
    /// be loaded.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"MC48", 1, |io, _| {
            let Self {
                a,
                pc,
                psw,
                f1,
                mb,
                ram,
                t,
                prescaler,
                timer,
                tf,
                ie,
                tie,
                timer_pending,
                in_interrupt,
                p1,
                p2,
                bus,
                model,
                cycles,
            } = self;
            a.state(io);
            pc.state(io);
            psw.state(io);
            f1.state(io);
            mb.state(io);
            io.bytes(ram);
            t.state(io);
            prescaler.state(io);
            let mut kind = *timer as u8;
            kind.state(io);
            *timer = match kind {
                1 => Timer::Timer,
                2 => Timer::Counter,
                _ => Timer::Stopped,
            };
            tf.state(io);
            ie.state(io);
            tie.state(io);
            timer_pending.state(io);
            in_interrupt.state(io);
            p1.state(io);
            p2.state(io);
            bus.state(io);
            let mut size = *model as u8;
            size.state(io);
            *model = match size {
                1 => Model::I8049,
                2 => Model::I8050,
                _ => Model::I8048,
            };
            cycles.state(io);
        });
    }
}
