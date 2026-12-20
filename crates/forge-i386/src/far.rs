//! Segment registers, transfers between code segments, interrupts and exceptions: real mode, and
//! protected mode with its descriptors, gates and privilege levels (the manual's chapters 5 to
//! 10). Hardware task switches and virtual 8086 mode are not emulated: an attempt stops the
//! processor ([`crate::Cpu::shut_down`]).

use crate::decode::{Insn, Op};
use crate::{Bus, Core, Fault, Segment, flag, reg, seg};

/// A descriptor and where it is.
#[derive(Clone, Copy)]
struct Descriptor {
    at: u32,
    low: u32,
    high: u32,
}

impl Descriptor {
    fn access(self) -> u8 {
        (self.high >> 8) as u8
    }

    fn present(self) -> bool {
        self.high & 0x8000 != 0
    }

    fn dpl(self) -> u8 {
        (self.high >> 13) as u8 & 3
    }

    /// A code or data segment rather than a system descriptor.
    fn is_segment(self) -> bool {
        self.high & 0x1000 != 0
    }

    fn is_code(self) -> bool {
        self.access() & 0x18 == 0x18
    }

    fn conforming(self) -> bool {
        self.access() & 0x1c == 0x1c
    }

    /// The system descriptor's type.
    fn kind(self) -> u8 {
        self.access() & 15
    }

    fn limit(self) -> u32 {
        let limit = self.low & 0xffff | self.high & 0xf_0000;
        if self.high & 0x0080_0000 != 0 { limit << 12 | 0xfff } else { limit }
    }

    fn segment(self, selector: u16) -> Segment {
        let mut s = Segment {
            base: self.low >> 16 | (self.high & 0xff) << 16 | self.high & 0xff00_0000,
            limit: self.limit(),
            selector,
            access: self.access(),
            big: self.high & 0x0040_0000 != 0,
            ..Segment::default()
        };
        s.set_lengths();
        s
    }

    /// A gate's target offset, for 386 gates (bit 3 of the type) and 286 ones.
    fn gate_offset(self) -> u32 {
        let low = self.low & 0xffff;
        if self.kind() & 8 != 0 { low | self.high & 0xffff_0000 } else { low }
    }

    fn gate_size(self) -> u8 {
        if self.kind() & 8 != 0 { 4 } else { 2 }
    }
}

/// A selector as an error code names it.
fn named(selector: u16) -> u32 {
    u32::from(selector & 0xfffc)
}

impl Core {
    /// Something that is not emulated was asked for.
    fn stop(&mut self) {
        self.shutdown = true;
        self.look();
    }

    fn descriptor<B: Bus>(
        &self,
        bus: &mut B,
        selector: u16,
        fault: fn(u32) -> Fault,
    ) -> Result<Descriptor, Fault> {
        let (base, limit) = if selector & 4 == 0 {
            (self.gdt.base, u32::from(self.gdt.limit))
        } else if self.ldt.access & 0x80 != 0 {
            (self.ldt.base, self.ldt.limit)
        } else {
            return Err(fault(named(selector)));
        };
        if u32::from(selector | 7) > limit {
            return Err(fault(named(selector)));
        }
        let at = base.wrapping_add(u32::from(selector & 0xfff8));
        let low = bus.read_u32(at, self.cycles);
        let high = bus.read_u32(at.wrapping_add(4), self.cycles);
        Ok(Descriptor { at, low, high })
    }

    /// The processor marks a descriptor that it loads as accessed.
    fn mark_accessed<B: Bus>(&self, bus: &mut B, d: Descriptor) -> Descriptor {
        if d.high & 0x100 == 0 {
            bus.write_u8(d.at.wrapping_add(5), d.access() | 1, self.cycles);
        }
        Descriptor { high: d.high | 0x100, ..d }
    }

    /// Loads a data or stack segment register. `extra` is what protected mode adds to the
    /// instruction's clocks.
    pub(crate) fn load_segment<B: Bus>(
        &mut self,
        bus: &mut B,
        n: u8,
        selector: u16,
        extra: u64,
    ) -> Result<(), Fault> {
        let slot = usize::from(n & 7);
        if !self.protected() {
            let s = &mut self.s[slot];
            s.selector = selector;
            s.base = u32::from(selector) << 4;
            return Ok(());
        }
        if slot == seg::SS {
            self.s[slot] = self.stack_segment(bus, selector, self.cpl, Fault::gp)?;
        } else if selector & 0xfffc == 0 {
            self.s[slot] = Segment { selector, ..Segment::default() };
        } else {
            let d = self.descriptor(bus, selector, Fault::gp)?;
            let rpl = selector as u8 & 3;
            let readable = d.is_segment() && d.access() & 0x0a != 8;
            let level_ok = d.conforming() || (d.dpl() >= rpl && d.dpl() >= self.cpl);
            if !readable || !level_ok {
                return Err(Fault::gp(named(selector)));
            }
            if !d.present() {
                return Err(Fault::np(named(selector)));
            }
            self.s[slot] = self.mark_accessed(bus, d).segment(selector);
        }
        self.cycles += extra;
        Ok(())
    }

    /// A descriptor that `SS` may hold at privilege level `cpl`.
    fn stack_segment<B: Bus>(
        &self,
        bus: &mut B,
        selector: u16,
        cpl: u8,
        fault: fn(u32) -> Fault,
    ) -> Result<Segment, Fault> {
        if selector & 0xfffc == 0 {
            return Err(fault(0));
        }
        let d = self.descriptor(bus, selector, fault)?;
        if selector as u8 & 3 != cpl || d.dpl() != cpl || d.access() & 0x1a != 0x12 {
            return Err(fault(named(selector)));
        }
        if !d.present() {
            return Err(Fault::ss(named(selector)));
        }
        Ok(self.mark_accessed(bus, d).segment(selector))
    }

    /// Puts `vals` on the stack `(ss, sp)` one below the other; the stack pointer after it.
    fn push_frame<B: Bus>(
        &self,
        bus: &mut B,
        ss: &Segment,
        mut sp: u32,
        size: u8,
        vals: &[u32],
    ) -> Result<u32, Fault> {
        let keep = if ss.big { 0 } else { 0xffff_0000 };
        for &val in vals {
            sp = sp & keep | sp.wrapping_sub(u32::from(size)) & !keep;
            let off = sp & !keep;
            if !ss.allows(off, u32::from(size), true) {
                return Err(Fault::ss(0));
            }
            let at = ss.base.wrapping_add(off);
            if size == 4 {
                bus.write_u32(at, val, self.cycles);
            } else {
                bus.write_u16(at, val as u16, self.cycles);
            }
        }
        Ok(sp)
    }

    /// The task state segment's stack for an inner privilege level.
    fn inner_stack<B: Bus>(&self, bus: &mut B, level: u8) -> Result<(Segment, u32), Fault> {
        let wide = self.task.access & 8 != 0;
        let at = if wide { 4 + 8 * u32::from(level) } else { 2 + 4 * u32::from(level) };
        let end = if wide { at + 5 } else { at + 3 };
        if end > self.task.limit || self.task.access & 0x80 == 0 {
            return Err(Fault::ts(named(self.task.selector)));
        }
        let at = self.task.base.wrapping_add(at);
        let (sp, ss) = if wide {
            (bus.read_u32(at, self.cycles), bus.read_u16(at.wrapping_add(4), self.cycles))
        } else {
            let sp = u32::from(bus.read_u16(at, self.cycles));
            (sp, bus.read_u16(at.wrapping_add(2), self.cycles))
        };
        Ok((self.stack_segment(bus, ss, level, Fault::ts)?, sp))
    }

    /// Loads `CS:EIP` with a code segment at privilege level `cpl`.
    fn enter_code<B: Bus>(
        &mut self,
        bus: &mut B,
        d: Descriptor,
        selector: u16,
        eip: u32,
        cpl: u8,
    ) -> Result<(), Fault> {
        if !d.present() {
            return Err(Fault::np(named(selector)));
        }
        if eip > d.limit() {
            return Err(Fault::gp(0));
        }
        let selector = selector & 0xfffc | u16::from(cpl);
        self.s[seg::CS] = self.mark_accessed(bus, d).segment(selector);
        self.cpl = cpl;
        self.eip = eip;
        self.taken = 0xff;
        Ok(())
    }

    fn enter_code_real(&mut self, selector: u16, eip: u32) -> Result<(), Fault> {
        self.branch(eip)?;
        let s = &mut self.s[seg::CS];
        s.selector = selector;
        s.base = u32::from(selector) << 4;
        Ok(())
    }

    /// A code descriptor that a direct far jump or call may name.
    fn same_level_code(&self, d: Descriptor, selector: u16) -> bool {
        let rpl = selector as u8 & 3;
        d.is_code()
            && if d.conforming() {
                d.dpl() <= self.cpl
            } else {
                rpl <= self.cpl && d.dpl() == self.cpl
            }
    }

    /// The call gate `d`'s target: descriptor, selector, offset.
    fn through_gate<B: Bus>(
        &self,
        bus: &mut B,
        d: Descriptor,
        selector: u16,
    ) -> Result<(Descriptor, u16, u32), Fault> {
        if d.dpl() < self.cpl || d.dpl() < selector as u8 & 3 {
            return Err(Fault::gp(named(selector)));
        }
        if !d.present() {
            return Err(Fault::np(named(selector)));
        }
        let to = (d.low >> 16) as u16;
        if to & 0xfffc == 0 {
            return Err(Fault::gp(0));
        }
        let target = self.descriptor(bus, to, Fault::gp)?;
        if !target.is_code() || target.dpl() > self.cpl {
            return Err(Fault::gp(named(to)));
        }
        Ok((target, to, d.gate_offset()))
    }

    pub(crate) fn far_jump<B: Bus>(
        &mut self,
        bus: &mut B,
        selector: u16,
        off: u32,
        extra: u64,
    ) -> Result<(), Fault> {
        if !self.protected() {
            return self.enter_code_real(selector, off);
        }
        if selector & 0xfffc == 0 {
            return Err(Fault::gp(0));
        }
        let d = self.descriptor(bus, selector, Fault::gp)?;
        self.cycles += extra;
        if d.is_segment() {
            if !self.same_level_code(d, selector) {
                return Err(Fault::gp(named(selector)));
            }
            return self.enter_code(bus, d, selector, off, self.cpl);
        }
        match d.kind() {
            4 | 12 => {
                let (target, to, off) = self.through_gate(bus, d, selector)?;
                if !target.conforming() && target.dpl() != self.cpl {
                    return Err(Fault::gp(named(to)));
                }
                self.cycles += 18;
                self.enter_code(bus, target, to, off, self.cpl)
            }
            1 | 5 | 9 => {
                self.stop();
                Ok(())
            }
            _ => Err(Fault::gp(named(selector))),
        }
    }

    pub(crate) fn far_call<B: Bus>(
        &mut self,
        bus: &mut B,
        selector: u16,
        off: u32,
        size: u8,
        extra: u64,
    ) -> Result<(), Fault> {
        let old = u32::from(self.s[seg::CS].selector);
        let back = self.eip;
        let ss = self.s[seg::SS];
        let sp = self.r[reg::ESP];
        if !self.protected() {
            if off > self.s[seg::CS].limit {
                return Err(Fault::gp(0));
            }
            let sp = self.push_frame(bus, &ss, sp, size, &[old, back])?;
            self.enter_code_real(selector, off)?;
            self.r[reg::ESP] = sp;
            return Ok(());
        }
        if selector & 0xfffc == 0 {
            return Err(Fault::gp(0));
        }
        let d = self.descriptor(bus, selector, Fault::gp)?;
        self.cycles += extra;
        if d.is_segment() {
            if !self.same_level_code(d, selector) {
                return Err(Fault::gp(named(selector)));
            }
            let sp = self.push_frame(bus, &ss, sp, size, &[old, back])?;
            self.enter_code(bus, d, selector, off, self.cpl)?;
            self.r[reg::ESP] = sp;
            return Ok(());
        }
        match d.kind() {
            4 | 12 => {
                let (target, to, off) = self.through_gate(bus, d, selector)?;
                let size = d.gate_size();
                if target.conforming() || target.dpl() == self.cpl {
                    self.cycles += 18;
                    let sp = self.push_frame(bus, &ss, sp, size, &[old, back])?;
                    self.enter_code(bus, target, to, off, self.cpl)?;
                    self.r[reg::ESP] = sp;
                    return Ok(());
                }
                // To an inner level: its own stack, with the caller's parameters copied.
                let level = target.dpl();
                let (inner, inner_sp) = self.inner_stack(bus, level)?;
                let count = (d.high & 31) as usize;
                let mut frame = [0; 35];
                frame[0] = u32::from(ss.selector);
                frame[1] = sp;
                for (n, val) in frame[2..2 + count].iter_mut().enumerate() {
                    let depth = (count - 1 - n) as u32 * u32::from(size);
                    *val = if size == 4 {
                        self.peek::<4, B>(bus, depth)?
                    } else {
                        self.peek::<2, B>(bus, depth)?
                    };
                }
                frame[2 + count] = old;
                frame[3 + count] = back;
                self.cycles += 52 + 4 * count as u64;
                let sp = self.push_frame(bus, &inner, inner_sp, size, &frame[..4 + count])?;
                self.enter_code(bus, target, to, off, level)?;
                self.s[seg::SS] = inner;
                self.r[reg::ESP] = sp;
                Ok(())
            }
            1 | 5 | 9 => {
                self.stop();
                Ok(())
            }
            _ => Err(Fault::gp(named(selector))),
        }
    }

    fn peek_sized<B: Bus>(&self, bus: &mut B, size: u8, n: u32) -> Result<u32, Fault> {
        if size == 4 { self.peek::<4, B>(bus, 4 * n) } else { self.peek::<2, B>(bus, 2 * n) }
    }

    /// The code segment a far return or `IRET` goes back to, and its privilege level.
    fn return_code<B: Bus>(&self, bus: &mut B, selector: u16) -> Result<(Descriptor, u8), Fault> {
        if selector & 0xfffc == 0 {
            return Err(Fault::gp(0));
        }
        let d = self.descriptor(bus, selector, Fault::gp)?;
        let rpl = selector as u8 & 3;
        let level_ok = if d.conforming() { d.dpl() <= rpl } else { d.dpl() == rpl };
        if rpl < self.cpl || !d.is_code() || !level_ok {
            return Err(Fault::gp(named(selector)));
        }
        Ok((d, rpl))
    }

    /// Returns to an outer privilege level: its stack from the stack (from item `n` on), and data
    /// segments that it may not use cleared.
    fn return_outward<B: Bus>(
        &mut self,
        bus: &mut B,
        code: (Descriptor, u16, u32, u8),
        size: u8,
        n: u32,
        release: u32,
    ) -> Result<(), Fault> {
        let (d, selector, eip, level) = code;
        let depth = n * u32::from(size) + release;
        let (sp, ss) = if size == 4 {
            (self.peek::<4, B>(bus, depth)?, self.peek::<4, B>(bus, depth + 4)?)
        } else {
            (self.peek::<2, B>(bus, depth)?, self.peek::<2, B>(bus, depth + 2)?)
        };
        let outer = self.stack_segment(bus, ss as u16, level, Fault::gp)?;
        self.enter_code(bus, d, selector, eip, level)?;
        self.s[seg::SS] = outer;
        self.r[reg::ESP] = sp.wrapping_add(release);
        for n in [seg::ES, seg::DS, seg::FS, seg::GS] {
            let s = &mut self.s[n];
            if s.access & 0x1c != 0x1c && s.access >> 5 & 3 < level {
                *s = Segment::default();
            }
        }
        Ok(())
    }

    pub(crate) fn far_return<B: Bus>(
        &mut self,
        bus: &mut B,
        size: u8,
        release: u32,
    ) -> Result<(), Fault> {
        let eip = self.peek_sized(bus, size, 0)?;
        let selector = self.peek_sized(bus, size, 1)? as u16;
        let used = 2 * u32::from(size) + release;
        if !self.protected() {
            self.enter_code_real(selector, eip)?;
            self.r[reg::ESP] = self.sp_by(used);
            return Ok(());
        }
        let (d, level) = self.return_code(bus, selector)?;
        if level == self.cpl {
            self.cycles += 14;
            self.enter_code(bus, d, selector, eip, level)?;
            self.r[reg::ESP] = self.sp_by(used);
            Ok(())
        } else {
            self.cycles += 50;
            self.return_outward(bus, (d, selector, eip, level), size, 2, release)
        }
    }

    pub(crate) fn interrupt_return<B: Bus>(&mut self, bus: &mut B, size: u8) -> Result<(), Fault> {
        if self.protected() && self.sys & flag::NT != 0 {
            self.stop();
            return Ok(());
        }
        let eip = self.peek_sized(bus, size, 0)?;
        let selector = self.peek_sized(bus, size, 1)? as u16;
        let flags = self.peek_sized(bus, size, 2)?;
        if !self.protected() {
            self.enter_code_real(selector, eip)?;
            self.r[reg::ESP] = self.sp_by(3 * u32::from(size));
        } else {
            if size == 4 && flags & flag::VM != 0 && self.cpl == 0 {
                self.stop();
                return Ok(());
            }
            let (d, level) = self.return_code(bus, selector)?;
            if level == self.cpl {
                self.cycles += 16;
                self.enter_code(bus, d, selector, eip, level)?;
                self.r[reg::ESP] = self.sp_by(3 * u32::from(size));
            } else {
                self.cycles += 60;
                let was = self.cpl;
                self.return_outward(bus, (d, selector, eip, level), size, 3, 0)?;
                // The flags follow the level that the instruction ran at.
                self.cpl = was;
                self.load_flags(flags, size);
                self.cpl = level;
                self.in_nmi = false;
                self.look();
                return Ok(());
            }
        }
        self.load_flags(flags, size);
        self.in_nmi = false;
        self.look();
        Ok(())
    }

    /// Goes to the handler of `vector`. `software` checks the gate's privilege, and `external`
    /// marks the error codes of a fault on the way.
    fn deliver<B: Bus>(
        &mut self,
        bus: &mut B,
        vector: u8,
        software: bool,
        code: Option<u32>,
    ) -> Result<(), Fault> {
        self.in_rep = false;
        let external = u32::from(!software);
        let flags = self.eflags();
        let old = u32::from(self.s[seg::CS].selector);
        let back = self.eip;
        let ss = self.s[seg::SS];
        let sp = self.r[reg::ESP];
        if !self.protected() {
            let at = u32::from(vector) * 4;
            if at + 3 > u32::from(self.idt.limit) {
                return Err(Fault::gp(0));
            }
            let entry = bus.read_u32(self.idt.base.wrapping_add(at), self.cycles);
            let sp = self.push_frame(bus, &ss, sp, 2, &[flags, old, back])?;
            self.enter_code_real((entry >> 16) as u16, entry & 0xffff)?;
            self.r[reg::ESP] = sp;
            self.sys &= !(flag::IF | flag::TF);
            self.look();
            return Ok(());
        }
        let at = u32::from(vector) * 8;
        let name = at | 2 | external;
        if at + 7 > u32::from(self.idt.limit) {
            return Err(Fault::gp(name));
        }
        let at = self.idt.base.wrapping_add(at);
        let low = bus.read_u32(at, self.cycles);
        let gate = Descriptor { at, low, high: bus.read_u32(at.wrapping_add(4), self.cycles) };
        if gate.is_segment() || !matches!(gate.kind(), 5 | 6 | 7 | 14 | 15) {
            return Err(Fault::gp(name));
        }
        if software && gate.dpl() < self.cpl {
            return Err(Fault::gp(name));
        }
        if !gate.present() {
            return Err(Fault::np(name));
        }
        if gate.kind() == 5 {
            self.stop();
            return Ok(());
        }
        let selector = (gate.low >> 16) as u16;
        if selector & 0xfffc == 0 {
            return Err(Fault::gp(external));
        }
        let d = self.descriptor(bus, selector, Fault::gp)?;
        if !d.is_code() || d.dpl() > self.cpl {
            return Err(Fault::gp(named(selector) | external));
        }
        let size = gate.gate_size();
        let mut frame = [u32::from(ss.selector), sp, flags, old, back, code.unwrap_or(0)];
        let end = if code.is_some() { 6 } else { 5 };
        if d.conforming() || d.dpl() == self.cpl {
            let sp = self.push_frame(bus, &ss, sp, size, &frame[2..end])?;
            self.enter_code(bus, d, selector, gate.gate_offset(), self.cpl)?;
            self.r[reg::ESP] = sp;
        } else {
            let level = d.dpl();
            let (inner, inner_sp) = self.inner_stack(bus, level)?;
            frame[0] &= 0xffff;
            let sp = self.push_frame(bus, &inner, inner_sp, size, &frame[..end])?;
            self.enter_code(bus, d, selector, gate.gate_offset(), level)?;
            self.s[seg::SS] = inner;
            self.r[reg::ESP] = sp;
            self.cycles += 40;
        }
        self.sys &= !(flag::TF | flag::NT | flag::RF);
        if gate.kind() & 1 == 0 {
            self.sys &= !flag::IF;
        }
        self.look();
        Ok(())
    }

    /// `INT n`, `INT 3` and `INTO`.
    pub(crate) fn software_interrupt<B: Bus>(
        &mut self,
        bus: &mut B,
        vector: u8,
    ) -> Result<(), Fault> {
        if self.protected() {
            self.cycles += 22;
        }
        self.deliver(bus, vector, true, None)
    }

    /// An interrupt from outside, or the single-step trap.
    pub(crate) fn hardware_interrupt<B: Bus>(&mut self, bus: &mut B, vector: u8) {
        self.cycles += if self.protected() { 59 } else { 37 };
        if let Err(fault) = self.deliver(bus, vector, false, None) {
            self.raise(bus, fault);
        }
    }

    /// Takes an exception. One in the delivery of another is a double fault, and one in that stops
    /// the processor.
    #[cold]
    #[inline(never)]
    pub(crate) fn raise<B: Bus>(&mut self, bus: &mut B, fault: Fault) {
        let contributory = |f: Fault| matches!(f.vector(), 0 | 10..=13);
        self.cycles += if self.protected() { 59 } else { 37 };
        let mut now = fault;
        loop {
            // Real mode's handlers get no error code.
            let code = if self.protected() { now.code() } else { None };
            let Err(next) = self.deliver(bus, now.vector(), false, code) else { return };
            if now.vector() == 8 {
                self.shutdown = true;
                self.look();
                return;
            }
            now =
                if contributory(now) && contributory(next) { Fault::with_code(8, 0) } else { next };
        }
    }

    /// The manual's check of an I/O instruction above `IOPL`: the task's permission bitmap.
    pub(crate) fn port_check<B: Bus>(
        &mut self,
        bus: &mut B,
        port: u16,
        size: u8,
    ) -> Result<(), Fault> {
        if !self.protected() {
            self.cycles += 6;
            return Ok(());
        }
        if u32::from(self.cpl) <= self.iopl() {
            return Ok(());
        }
        self.cycles += 20;
        if self.task.access & 0x88 != 0x88 || self.task.limit < 0x67 {
            return Err(Fault::gp(0));
        }
        let map = u32::from(bus.read_u16(self.task.base.wrapping_add(0x66), self.cycles));
        let at = map + u32::from(port >> 3);
        if at + 1 > self.task.limit {
            return Err(Fault::gp(0));
        }
        let bits = u32::from(bus.read_u16(self.task.base.wrapping_add(at), self.cycles));
        let wanted = ((1 << size) - 1) << (port & 7);
        if bits & wanted != 0 { Err(Fault::gp(0)) } else { Ok(()) }
    }

    /// `ARPL`, `LAR`, `LSL` and the two groups of system instructions. `rep` says whether the
    /// operand is in memory.
    pub(crate) fn system_group<B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let off = self.offset(i);
        let in_memory = if i.op == Op::Arpl { i.sub != 0 } else { i.rep != 0 };
        let m = i.m;
        let word = |core: &Self, bus: &mut B| {
            if in_memory { core.rd::<2, B>(bus, i.seg, off) } else { Ok(core.rd_reg::<2>(m)) }
        };
        let put = |core: &mut Self, bus: &mut B, val: u32| {
            if in_memory {
                core.wr::<2, B>(bus, i.seg, off, val)
            } else {
                core.wr_reg::<2>(m, val);
                Ok(())
            }
        };
        let only_protected = i.op != Op::Group7;
        if only_protected && !self.protected() {
            return Err(Fault::UD);
        }
        match i.op {
            Op::Arpl => {
                let val = word(self, bus)?;
                let rpl = self.rd_reg::<2>(i.r) & 3;
                let raise = val & 3 < rpl;
                if raise {
                    put(self, bus, val & !3 | rpl)?;
                }
                self.set_zf(raise);
            }
            Op::Lar | Op::Lsl => {
                let selector = word(self, bus)? as u16;
                let found = self.visible(bus, selector).filter(|d| {
                    d.is_segment()
                        || match d.kind() {
                            1..=3 | 9 | 11 => true,
                            4 | 5 | 12 => i.op == Op::Lar,
                            _ => false,
                        }
                });
                if let Some(d) = found {
                    let val = if i.op == Op::Lar { d.high & 0x00f0_ff00 } else { d.limit() };
                    if i.size == 4 {
                        self.wr_reg::<4>(i.r, val);
                    } else {
                        self.wr_reg::<2>(i.r, val);
                    }
                }
                self.set_zf(found.is_some());
            }
            Op::Group6 => match i.sub {
                0 => put(self, bus, u32::from(self.ldt.selector))?,
                1 => put(self, bus, u32::from(self.task.selector))?,
                2 | 3 => {
                    if self.cpl != 0 {
                        return Err(Fault::gp(0));
                    }
                    let selector = word(self, bus)? as u16;
                    self.load_system(bus, selector, i.sub == 2)?;
                }
                _ => {
                    let selector = word(self, bus)? as u16;
                    let ok = self.visible(bus, selector).is_some_and(|d| {
                        let access = d.access();
                        d.is_segment()
                            && if i.sub == 4 { access & 0x0a != 8 } else { access & 0x0a == 2 }
                    });
                    self.set_zf(ok);
                }
            },
            _ => match i.sub {
                0 | 1 => {
                    let t = if i.sub == 0 { self.gdt } else { self.idt };
                    self.wr::<2, B>(bus, i.seg, off, u32::from(t.limit))?;
                    self.wr::<4, B>(bus, i.seg, off.wrapping_add(2), t.base)?;
                }
                2 | 3 => {
                    if self.protected() && self.cpl != 0 {
                        return Err(Fault::gp(0));
                    }
                    let limit = self.rd::<2, B>(bus, i.seg, off)? as u16;
                    let base = self.rd::<4, B>(bus, i.seg, off.wrapping_add(2))?;
                    // The 16-bit form loads 24 bits of base.
                    let base = if i.size == 4 { base } else { base & 0x00ff_ffff };
                    let t = if i.sub == 2 { &mut self.gdt } else { &mut self.idt };
                    (t.base, t.limit) = (base, limit);
                }
                4 => put(self, bus, self.cr0)?,
                _ => {
                    if self.protected() && self.cpl != 0 {
                        return Err(Fault::gp(0));
                    }
                    // LMSW sets PE but cannot clear it.
                    let val = word(self, bus)?;
                    self.set_cr0(self.cr0 & !0xe | val & 0xf);
                }
            },
        }
        Ok(())
    }

    /// The descriptor `selector` names, if the current level and the selector's may see it.
    fn visible<B: Bus>(&self, bus: &mut B, selector: u16) -> Option<Descriptor> {
        if selector & 0xfffc == 0 {
            return None;
        }
        let d = self.descriptor(bus, selector, Fault::gp).ok()?;
        let level_ok = d.dpl() >= self.cpl && d.dpl() >= selector as u8 & 3;
        (d.conforming() || level_ok).then_some(d)
    }

    /// `LLDT` (`local`) and `LTR`.
    fn load_system<B: Bus>(
        &mut self,
        bus: &mut B,
        selector: u16,
        local: bool,
    ) -> Result<(), Fault> {
        if selector & 0xfffc == 0 {
            if local {
                self.ldt = Segment { selector, ..Segment::default() };
                return Ok(());
            }
            return Err(Fault::gp(0));
        }
        if selector & 4 != 0 {
            return Err(Fault::gp(named(selector)));
        }
        let d = self.descriptor(bus, selector, Fault::gp)?;
        let kind_ok = if local { d.kind() == 2 } else { matches!(d.kind(), 1 | 9) };
        if d.is_segment() || !kind_ok {
            return Err(Fault::gp(named(selector)));
        }
        if !d.present() {
            return Err(Fault::np(named(selector)));
        }
        if local {
            self.ldt = d.segment(selector);
        } else {
            // The task is marked busy.
            bus.write_u8(d.at.wrapping_add(5), d.access() | 2, self.cycles);
            self.task = Descriptor { high: d.high | 0x200, ..d }.segment(selector);
        }
        Ok(())
    }
}
