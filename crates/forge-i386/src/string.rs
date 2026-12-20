//! String instructions and their repeat prefixes.

use crate::decode::{Insn, Op};
use crate::{Bus, Core, Fault, flag, reg, seg};

impl Core {
    /// A string instruction. A repeated one that reaches `until` stops between two elements with
    /// `EIP` still on it and goes on in the next run; an interrupt is taken there too.
    pub(crate) fn string<const N: usize, B: Bus>(
        &mut self,
        bus: &mut B,
        i: &Insn,
        until: u64,
    ) -> Result<(), Fault> {
        if matches!(i.op, Op::Ins | Op::Outs) {
            self.port_check(bus, self.r[reg::EDX] as u16, N as u8)?;
        }
        if i.rep == 0 {
            return self.element::<N, B>(bus, i);
        }
        let compares = matches!(i.op, Op::Cmps | Op::Scas);
        // The manual's clocks: one part for the instruction and one for each element.
        let (start, each) = match i.op {
            Op::Movs => (5, 4),
            Op::Cmps => (5, 9),
            Op::Stos => (5, 5),
            Op::Lods => (5, 6),
            Op::Scas => (5, 8),
            Op::Ins => (7, 6),
            _ => (6, 5),
        };
        if !self.in_rep {
            self.cycles += start;
        }
        self.in_rep = false;
        let count_mask = if i.wide_addr { u32::MAX } else { 0xffff };
        loop {
            let cx = self.r[reg::ECX];
            if cx & count_mask == 0 {
                return Ok(());
            }
            if self.cycles >= until {
                self.eip = self.eip_before(i);
                self.in_rep = true;
                return Ok(());
            }
            self.element::<N, B>(bus, i)?;
            self.r[reg::ECX] = cx & !count_mask | cx.wrapping_sub(1) & count_mask;
            self.cycles += each;
            if compares && self.zf() != (i.rep == 1) {
                return Ok(());
            }
        }
    }

    #[inline(always)]
    fn element<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let addr = if i.wide_addr { u32::MAX } else { 0xffff };
        let (from, to) = (self.r[reg::ESI] & addr, self.r[reg::EDI] & addr);
        let es = seg::ES as u8;
        let (mut source, mut dest) = (false, false);
        match i.op {
            Op::Movs => {
                let val = self.rd::<N, B>(bus, i.seg, from)?;
                self.wr::<N, B>(bus, es, to, val)?;
                (source, dest) = (true, true);
            }
            Op::Cmps => {
                let a = self.rd::<N, B>(bus, i.seg, from)?;
                let b = self.rd::<N, B>(bus, es, to)?;
                self.sub::<N>(a, b, 0);
                (source, dest) = (true, true);
            }
            Op::Stos => {
                self.wr::<N, B>(bus, es, to, self.rd_reg::<N>(0))?;
                dest = true;
            }
            Op::Lods => {
                let val = self.rd::<N, B>(bus, i.seg, from)?;
                self.wr_reg::<N>(0, val);
                source = true;
            }
            Op::Scas => {
                let b = self.rd::<N, B>(bus, es, to)?;
                self.sub::<N>(self.rd_reg::<N>(0), b, 0);
                dest = true;
            }
            Op::Ins => {
                let at = self.place::<N>(es, to)?;
                let val = bus.port_read(self.r[reg::EDX] as u16, N as u8, self.cycles);
                self.store::<N, B>(bus, at, val);
                dest = true;
            }
            _ => {
                let val = self.rd::<N, B>(bus, i.seg, from)?;
                bus.port_write(self.r[reg::EDX] as u16, N as u8, val, self.cycles);
                source = true;
            }
        }
        let by = if self.sys & flag::DF == 0 { N as u32 } else { (N as u32).wrapping_neg() };
        if source {
            let r = self.r[reg::ESI];
            self.r[reg::ESI] = r & !addr | r.wrapping_add(by) & addr;
        }
        if dest {
            let r = self.r[reg::EDI];
            self.r[reg::EDI] = r & !addr | r.wrapping_add(by) & addr;
        }
        Ok(())
    }
}
