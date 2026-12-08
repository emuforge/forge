//! Savestates for [`Riot`] using forge's [`Stateful`].

use forge_state::{StateIo, Stateful};

use crate::Riot;

impl Stateful for Riot {
    /// Section `RIOT`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"RIOT", 1, |io, _| {
            let Self {
                ram,
                port_a_out,
                ddr_a,
                port_a_in,
                port_b_out,
                ddr_b,
                port_b_in,
                timer,
                prescaler,
                sub,
                underflowed,
                underflow_this_cycle,
                timer_irq_flag,
                timer_irq_enable,
                pa7_positive_edge,
                pa7_irq_enable,
                pa7_irq_flag,
                pa7_prev,
            } = self;
            ram.state(io);
            port_a_out.state(io);
            ddr_a.state(io);
            port_a_in.state(io);
            port_b_out.state(io);
            ddr_b.state(io);
            port_b_in.state(io);
            timer.state(io);
            prescaler.state(io);
            sub.state(io);
            underflowed.state(io);
            underflow_this_cycle.state(io);
            timer_irq_flag.state(io);
            timer_irq_enable.state(io);
            pa7_positive_edge.state(io);
            pa7_irq_enable.state(io);
            pa7_irq_flag.state(io);
            pa7_prev.state(io);

            if io.loading() {
                if !matches!(*prescaler, 1 | 8 | 64 | 1024) {
                    io.fail("invalid RIOT prescaler");
                    *prescaler = 1;
                }
                if !*underflowed && (*sub == 0 || *sub > *prescaler) {
                    io.fail("invalid RIOT sub-counter");
                    *sub = 1;
                }
            }
        });
    }
}
