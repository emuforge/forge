//! Savestate serialization for [`Cpu`] via `forge-state`.

use forge_state::{StateIo, Stateful};

use crate::{Cpu, SR_VALID_MASK, latch_point};

impl Stateful for Cpu {
    /// Section `M68K`, version 2 (version 1 has no interrupt sample point), and on an MC68010
    /// `M010`, version 1.
    fn state(&mut self, io: &mut StateIo) {
        if !io.loading() && self.irq_sample_deferred {
            self.irq_sample = latch_point(self.current_ir, self.irq_sample_begin, self.cycles);
            self.irq_sample_deferred = false;
        }
        io.section(*b"M68K", 2, |io, v| {
            let Self {
                d,
                a,
                usp,
                ssp,
                pc,
                sr,
                stopped,
                prev_ipl,
                nmi_pending,
                cycles,
                next_irq_check,
                current_ir,
                loop_dirty,
                irq_sample,
                irq_sample_begin,
                irq_sample_deferred,
                ..
            } = self;
            d.state(io);
            a.state(io);
            usp.state(io);
            ssp.state(io);
            pc.state(io);
            sr.state(io);
            stopped.state(io);
            prev_ipl.state(io);
            nmi_pending.state(io);
            cycles.state(io);
            current_ir.state(io);
            let mut sample = irq_sample.unwrap_or(u64::MAX);
            if v >= 2 {
                sample.state(io);
            }
            if io.loading() {
                *irq_sample = (sample != u64::MAX).then_some(sample);
                *irq_sample_begin = 0;
                *irq_sample_deferred = false;
                if *sr & !SR_VALID_MASK != 0 {
                    io.fail("MC68000 status register has invalid bits set");
                }
                if *prev_ipl > 7 {
                    io.fail("MC68000 IPL level exceeds 7");
                }
                *next_irq_check = *cycles;
                *loop_dirty = true;
            }
        });
        if self.is_68010() {
            io.section(*b"M010", 1, |io, _| {
                self.vbr.state(io);
                self.sfc.state(io);
                self.dfc.state(io);
                self.loop_at.state(io);
                self.last_op.state(io);
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn m68000_state_roundtrip_preserves_every_field() {
        let mut cpu = Cpu::new();
        cpu.d = [1, 2, 3, 4, 5, 6, 7, 8];
        cpu.a = [10, 20, 30, 40, 50, 60, 70];
        cpu.usp = 0x10_F000;
        cpu.ssp = 0x10_FF00;
        cpu.pc = 0x00_0400;
        cpu.sr = 0x271F;
        cpu.stopped = true;
        cpu.prev_ipl = 3;
        cpu.nmi_pending = true;
        cpu.cycles = 123_456;
        cpu.current_ir = 0x4E71;

        let mut io = StateIo::save();
        cpu.state(&mut io);
        let bytes = io.into_bytes();

        let mut restored = Cpu::new();
        let mut io = StateIo::load(bytes);
        restored.state(&mut io);
        assert!(io.failed().is_none(), "load failed: {:?}", io.failed());
        assert_eq!(cpu.d, restored.d);
        assert_eq!(cpu.a, restored.a);
        assert_eq!(cpu.usp, restored.usp);
        assert_eq!(cpu.ssp, restored.ssp);
        assert_eq!(cpu.pc, restored.pc);
        assert_eq!(cpu.sr, restored.sr);
        assert_eq!(cpu.stopped, restored.stopped);
        assert_eq!(cpu.prev_ipl, restored.prev_ipl);
        assert_eq!(cpu.nmi_pending, restored.nmi_pending);
        assert_eq!(cpu.cycles, restored.cycles);
        assert_eq!(cpu.current_ir, restored.current_ir);
    }
}
