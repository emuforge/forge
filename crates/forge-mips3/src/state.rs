//! Savestates of [`Mips3`] through `forge-state`: section `MIP3`, version 1.

use forge_state::{StateIo, Stateful, state_struct};

use crate::Mips3;
use crate::cop0::{Cop0, TlbEntry};

state_struct!(TlbEntry { page_mask, entry_hi, entry_lo, global });

state_struct!(Cop0 {
    index,
    entry_lo0,
    entry_lo1,
    context,
    page_mask,
    wired,
    bad_vaddr,
    entry_hi,
    compare,
    status,
    cause,
    epc,
    prid,
    config,
    ll_addr,
    xcontext,
    ecc,
    cache_err,
    tag_lo,
    tag_hi,
    error_epc,
    random_base,
    count_base,
    count_half,
});

impl Stateful for Mips3 {
    /// Section `MIP3`, version 1. The configuration is the board's and is not saved.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"MIP3", 1, |io, _| {
            self.r.state(io);
            self.hi.state(io);
            self.lo.state(io);
            self.pc.state(io);
            self.npc.state(io);
            self.cur_pc.state(io);
            self.cur_delay.state(io);
            self.next_delay.state(io);
            self.cycles.state(io);
            self.hilo_ready.state(io);
            self.ll_bit.state(io);
            self.waiting.state(io);
            self.cp0.state(io);
            self.tlb.state(io);
            self.pins.state(io);
            self.timer_irq.state(io);
            self.fpr.state(io);
            self.fcr31.state(io);
        });
        if io.loading() {
            self.refresh_derived();
        }
    }
}
