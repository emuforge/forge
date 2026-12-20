//! What each instruction does.
//!
//! An instruction that faults leaves the registers and memory as they were: memory is checked
//! before flags and registers change, and the run loop puts `EIP` back.

use crate::alu::{extend, mask};
use crate::decode::{Insn, Op};
use crate::{Bus, Core, Fault, flag, reg, seg};

/// Calls a method in its 1, 2 or 4 byte form.
macro_rules! sized {
    ($self:ident.$method:ident($i:ident $(, $arg:expr)*)) => {
        match $i.size {
            4 => $self.$method::<4, B>($($arg),*),
            1 => $self.$method::<1, B>($($arg),*),
            _ => $self.$method::<2, B>($($arg),*),
        }
    };
}

/// As [`sized!`] for methods that touch registers only.
macro_rules! sized_reg {
    ($self:ident.$method:ident($i:ident $(, $arg:expr)*)) => {
        match $i.size {
            4 => $self.$method::<4>($($arg),*),
            1 => $self.$method::<1>($($arg),*),
            _ => $self.$method::<2>($($arg),*),
        }
    };
}

/// As [`worded!`] for methods that touch registers only.
macro_rules! worded_reg {
    ($self:ident.$method:ident($i:ident $(, $arg:expr)*)) => {
        if $i.size == 4 {
            $self.$method::<4>($($arg),*)
        } else {
            $self.$method::<2>($($arg),*)
        }
    };
}

/// As [`sized!`] for operands that have no byte form.
macro_rules! worded {
    ($self:ident.$method:ident($i:ident $(, $arg:expr)*)) => {
        if $i.size == 4 {
            $self.$method::<4, B>($($arg),*)
        } else {
            $self.$method::<2, B>($($arg),*)
        }
    };
}

impl Core {
    /// Runs `i`, which [`Core::begin`] has passed. `until` cuts a repeated string instruction.
    #[inline(always)]
    pub(crate) fn execute<B: Bus>(
        &mut self,
        bus: &mut B,
        i: &Insn,
        until: u64,
    ) -> Result<(), Fault> {
        match i.op {
            Op::MovRR => {
                sized_reg!(self.mov_rr(i, i));
                Ok(())
            }
            Op::MovRM => sized!(self.mov_rm(i, bus, i)),
            Op::MovMR => sized!(self.mov_mr(i, bus, i)),
            Op::MovRI => {
                sized_reg!(self.mov_ri(i, i));
                Ok(())
            }
            Op::MovMI => sized!(self.mov_mi(i, bus, i)),
            Op::ArithRR => {
                sized_reg!(self.arith_rr(i, i));
                Ok(())
            }
            Op::ArithRM => sized!(self.arith_rm(i, bus, i)),
            Op::ArithMR => sized!(self.arith_mr(i, bus, i)),
            Op::ArithRI => {
                sized_reg!(self.arith_ri(i, i));
                Ok(())
            }
            Op::ArithMI => sized!(self.arith_mi(i, bus, i)),
            Op::Jcc => {
                if self.condition(i.sub) {
                    self.cycles += 4;
                    self.jump(i)
                } else {
                    Ok(())
                }
            }
            Op::Jmp => self.jump(i),
            Op::Call => worded!(self.call(i, bus, i)),
            Op::Ret => worded!(self.ret(i, bus, i)),
            Op::TestRR => {
                sized_reg!(self.test_rr(i, i));
                Ok(())
            }
            Op::TestMR => sized!(self.test_mr(i, bus, i)),
            Op::TestRI => {
                sized_reg!(self.test_ri(i, i));
                Ok(())
            }
            Op::TestMI => sized!(self.test_mi(i, bus, i)),
            Op::IncR => {
                sized_reg!(self.inc_r(i, i));
                Ok(())
            }
            Op::DecR => {
                sized_reg!(self.dec_r(i, i));
                Ok(())
            }
            Op::PushR => worded!(self.push(i, bus, self.r[(i.m & 7) as usize])),
            Op::PopR => worded!(self.pop_r(i, bus, i)),
            Op::PushI => worded!(self.push(i, bus, i.imm)),
            Op::PushM => worded!(self.push_m(i, bus, i)),
            Op::Lea => {
                let off = self.offset(i);
                worded_reg!(self.wr_reg(i, i.r, off));
                Ok(())
            }
            Op::MovxR => {
                let val = match i.sub & 7 {
                    1 => self.rd_reg::<1>(i.m),
                    _ => self.rd_reg::<2>(i.m),
                };
                self.movx(i, val);
                Ok(())
            }
            Op::MovxM => {
                let off = self.offset(i);
                let val = match i.sub & 7 {
                    1 => self.rd::<1, B>(bus, i.seg, off)?,
                    _ => self.rd::<2, B>(bus, i.seg, off)?,
                };
                self.movx(i, val);
                Ok(())
            }
            Op::ShiftRI => {
                sized_reg!(self.shift_r(i, i, i.imm));
                Ok(())
            }
            Op::ShiftRC => {
                sized_reg!(self.shift_r(i, i, self.r[reg::ECX]));
                Ok(())
            }
            _ => self.execute_more(bus, i, until),
        }
    }

    /// The instructions that run less often.
    #[inline(never)]
    fn execute_more<B: Bus>(&mut self, bus: &mut B, i: &Insn, until: u64) -> Result<(), Fault> {
        match i.op {
            Op::IncM | Op::DecM | Op::NotM | Op::NegM => return sized!(self.unary_m(i, bus, i)),
            Op::NotR | Op::NegR => sized_reg!(self.unary_r(i, i)),
            Op::ShiftMI => return sized!(self.shift_m(i, bus, i, i.imm)),
            Op::ShiftMC => return sized!(self.shift_m(i, bus, i, self.r[reg::ECX])),
            Op::ShiftDoubleR | Op::ShiftDoubleM => {
                return worded!(self.shift_double_rm(i, bus, i));
            }
            Op::MulDivR | Op::MulDivM => return sized!(self.mul_div(i, bus, i)),
            Op::ImulR | Op::ImulM | Op::ImulRI | Op::ImulMI => {
                return worded!(self.imul(i, bus, i));
            }
            Op::XchgRR => sized_reg!(self.xchg_rr(i, i)),
            Op::XchgMR => return sized!(self.xchg_mr(i, bus, i)),
            Op::JmpR | Op::JmpM | Op::CallR | Op::CallM => {
                return worded!(self.jump_indirect(i, bus, i));
            }
            Op::Loop => {
                let count = if i.wide_addr {
                    self.r[reg::ECX] = self.r[reg::ECX].wrapping_sub(1);
                    self.r[reg::ECX]
                } else {
                    let cx = self.r[reg::ECX].wrapping_sub(1);
                    self.wr_reg::<2>(1, cx);
                    cx & 0xffff
                };
                let go = match i.sub {
                    0 => !self.zf(),
                    1 => self.zf(),
                    _ => true,
                };
                if count != 0 && go {
                    return self.jump(i);
                }
            }
            Op::JumpCxz => {
                let cx = self.r[reg::ECX];
                if (if i.wide_addr { cx } else { cx & 0xffff }) == 0 {
                    self.cycles += 4;
                    return self.jump(i);
                }
            }
            Op::SetccR => self.wr_reg::<1>(i.m, u32::from(self.condition(i.sub))),
            Op::SetccM => {
                let val = u32::from(self.condition(i.sub));
                return self.wr::<1, B>(bus, i.seg, self.offset(i), val);
            }
            Op::BitRR | Op::BitRI => worded_reg!(self.bit_r(i, i)),
            Op::BitMR | Op::BitMI => return worded!(self.bit_m(i, bus, i)),
            Op::BitScanR | Op::BitScanM => return worded!(self.bit_scan(i, bus, i)),
            Op::PushSeg => {
                let val = u32::from(self.s[(i.sub & 7) as usize].selector);
                return worded!(self.push(i, bus, val));
            }
            Op::PopSeg => {
                let sel = worded!(self.peek(i, bus, 0))?;
                self.load_segment(bus, i.sub, sel as u16, 14)?;
                self.r[reg::ESP] = self.sp_by(u32::from(i.size));
                self.after_stack_load(i.sub);
            }
            Op::PopM => return worded!(self.pop_m(i, bus, i)),
            Op::PushAll => return worded!(self.push_all(i, bus)),
            Op::PopAll => return worded!(self.pop_all(i, bus)),
            Op::PushFlags => {
                let val = self.eflags() & !(flag::RF | flag::VM);
                return worded!(self.push(i, bus, val));
            }
            Op::PopFlags => {
                let val = worded!(self.pop(i, bus))?;
                self.load_flags(val, i.size);
            }
            Op::MovSegR => {
                self.load_segment(bus, i.sub, self.r[(i.m & 7) as usize] as u16, 16)?;
                self.after_stack_load(i.sub);
            }
            Op::MovSegM => {
                let sel = self.rd::<2, B>(bus, i.seg, self.offset(i))?;
                self.load_segment(bus, i.sub, sel as u16, 14)?;
                self.after_stack_load(i.sub);
            }
            Op::MovRSeg => {
                let val = u32::from(self.s[(i.sub & 7) as usize].selector);
                worded_reg!(self.wr_reg(i, i.m, val));
            }
            Op::MovMSeg => {
                let val = u32::from(self.s[(i.sub & 7) as usize].selector);
                return self.wr::<2, B>(bus, i.seg, self.offset(i), val);
            }
            Op::LoadFar => {
                let off = self.offset(i);
                let val = worded!(self.rd(i, bus, i.seg, off))?;
                let sel = self.rd::<2, B>(bus, i.seg, off.wrapping_add(u32::from(i.size)))?;
                self.load_segment(bus, i.sub, sel as u16, 15)?;
                worded_reg!(self.wr_reg(i, i.r, val));
            }
            Op::JmpFar => return self.far_jump(bus, i.imm as u16, i.disp, 15),
            Op::CallFar => return self.far_call(bus, i.imm as u16, i.disp, i.size, 17),
            Op::JmpFarM | Op::CallFarM => {
                let off = self.offset(i);
                let to = worded!(self.rd(i, bus, i.seg, off))?;
                let sel = self.rd::<2, B>(bus, i.seg, off.wrapping_add(u32::from(i.size)))? as u16;
                if i.op == Op::CallFarM {
                    return self.far_call(bus, sel, to, i.size, 16);
                }
                if !self.protected() {
                    self.cycles += 12;
                }
                return self.far_jump(bus, sel, to, 0);
            }
            Op::RetFar => return self.far_return(bus, i.size, i.imm),
            Op::Iret => return self.interrupt_return(bus, i.size),
            Op::Int => return self.software_interrupt(bus, i.imm as u8),
            Op::Into => {
                if self.of() != 0 {
                    self.cycles += 32;
                    return self.software_interrupt(bus, 4);
                }
            }
            Op::Movs | Op::Cmps | Op::Stos | Op::Lods | Op::Scas | Op::Ins | Op::Outs => {
                return sized!(self.string(i, bus, i, until));
            }
            Op::In => {
                let port = if i.sub == 1 { self.r[reg::EDX] as u16 } else { i.imm as u16 };
                self.port_check(bus, port, i.size)?;
                let val = bus.port_read(port, i.size, self.cycles);
                sized_reg!(self.wr_reg(i, 0, val));
            }
            Op::Out => {
                let port = if i.sub == 1 { self.r[reg::EDX] as u16 } else { i.imm as u16 };
                self.port_check(bus, port, i.size)?;
                let val = sized_reg!(self.rd_reg(i, 0));
                bus.port_write(port, i.size, val, self.cycles);
            }
            Op::Cbw => {
                if i.size == 4 {
                    self.r[0] = extend::<2>(self.r[0]);
                } else {
                    let val = extend::<1>(self.r[0]);
                    self.wr_reg::<2>(0, val);
                }
            }
            Op::Cwd => {
                if i.size == 4 {
                    self.r[reg::EDX] = (self.r[0] as i32 >> 31) as u32;
                } else {
                    let val = (extend::<2>(self.r[0]) as i32 >> 31) as u32;
                    self.wr_reg::<2>(2, val);
                }
            }
            Op::Nop => {}
            Op::Hlt => {
                if self.protected() && self.cpl != 0 {
                    return Err(Fault::gp(0));
                }
                self.halted = true;
                self.look();
            }
            Op::Cmc => self.set_cf(self.cf() ^ 1),
            Op::Clc => self.set_cf(0),
            Op::Stc => self.set_cf(1),
            Op::Cli | Op::Sti => {
                if self.protected() && u32::from(self.cpl) > self.iopl() {
                    return Err(Fault::gp(0));
                }
                if i.op == Op::Cli {
                    self.sys &= !flag::IF;
                } else {
                    // The instruction after STI runs before an interrupt is taken.
                    self.shadow |= self.sys & flag::IF == 0;
                    self.sys |= flag::IF;
                }
                self.look();
            }
            Op::Cld => self.sys &= !flag::DF,
            Op::Std => self.sys |= flag::DF,
            Op::Lahf => {
                let val = self.eflags();
                self.wr_reg::<1>(4, val);
            }
            Op::Sahf => {
                let val = self.eflags() & !0xd5 | self.rd_reg::<1>(4) & 0xd5;
                self.set_eflags(val);
            }
            Op::Xlat => {
                let off = self.r[reg::EBX].wrapping_add(self.r[0] & 0xff);
                let off = if i.wide_addr { off } else { off & 0xffff };
                let val = self.rd::<1, B>(bus, i.seg, off)?;
                self.wr_reg::<1>(0, val);
            }
            Op::Enter => return worded!(self.enter(i, bus, i)),
            Op::Leave => return worded!(self.leave(i, bus)),
            Op::Bound => {
                let off = self.offset(i);
                let low = worded!(self.rd(i, bus, i.seg, off))?;
                let high = worded!(self.rd(i, bus, i.seg, off.wrapping_add(u32::from(i.size))))?;
                let (val, low, high) = if i.size == 4 {
                    (self.r[(i.r & 7) as usize] as i32, low as i32, high as i32)
                } else {
                    let val = extend::<2>(self.r[(i.r & 7) as usize]) as i32;
                    (val, extend::<2>(low) as i32, extend::<2>(high) as i32)
                };
                if val < low || val > high {
                    return Err(Fault::BR);
                }
            }
            Op::DecimalAdjust => self.decimal_adjust(i.sub),
            Op::Aam => {
                let by = i.imm & 0xff;
                if by == 0 {
                    return Err(Fault::DE);
                }
                let al = self.r[0] & 0xff;
                self.wr_reg::<2>(0, ((al / by) << 8) | (al % by));
                self.set_szp::<1>(al % by);
            }
            Op::Aad => {
                let ax = self.r[0];
                let al = (ax & 0xff).wrapping_add((ax >> 8 & 0xff) * (i.imm & 0xff)) & 0xff;
                self.wr_reg::<2>(0, al);
                self.set_szp::<1>(al);
            }
            Op::Wait => {
                // MP and TS together.
                if self.cr0 & 0xa == 0xa {
                    return Err(Fault::NM);
                }
            }
            Op::Escape => {
                // EM or TS; without either, nothing answers for the missing coprocessor.
                if self.cr0 & 0xc != 0 {
                    return Err(Fault::NM);
                }
            }
            Op::Arpl | Op::Group6 | Op::Group7 | Op::Lar | Op::Lsl => {
                return self.system_group(bus, i);
            }
            Op::Clts => {
                self.privileged()?;
                self.cr0 &= !8;
            }
            Op::MovFromControl => {
                self.privileged()?;
                self.r[(i.m & 7) as usize] = match (i.sub, i.r) {
                    (0, 0) => self.cr0,
                    (0, 2) => self.cr2,
                    (0, _) => self.cr3,
                    (1, n) => self.dr[(n & 7) as usize],
                    (_, n) => self.tr67[(n & 1) as usize],
                };
            }
            Op::MovToControl => {
                self.privileged()?;
                let val = self.r[(i.m & 7) as usize];
                match (i.sub, i.r) {
                    (0, 0) => self.set_cr0(val),
                    (0, 2) => self.cr2 = val,
                    (0, _) => self.cr3 = val,
                    (1, n) => self.dr[(n & 7) as usize] = val,
                    (_, n) => self.tr67[(n & 1) as usize] = val,
                }
            }
            _ => return Err(Fault::UD),
        }
        Ok(())
    }

    /// Reads `N` bytes at a linear address that [`Core::place`] gave.
    #[inline(always)]
    fn load<const N: usize, B: Bus>(&self, bus: &mut B, at: u32) -> u32 {
        match N {
            1 => u32::from(bus.read_u8(at, self.cycles)),
            2 => u32::from(bus.read_u16(at, self.cycles)),
            _ => bus.read_u32(at, self.cycles),
        }
    }

    #[inline(always)]
    fn mov_rr<const N: usize>(&mut self, i: &Insn) {
        self.wr_reg::<N>(i.m, self.rd_reg::<N>(i.r));
    }

    #[inline(always)]
    fn mov_rm<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let val = self.rd::<N, B>(bus, i.seg, self.offset(i))?;
        self.wr_reg::<N>(i.r, val);
        Ok(())
    }

    #[inline(always)]
    fn mov_mr<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        self.wr::<N, B>(bus, i.seg, self.offset(i), self.rd_reg::<N>(i.r))
    }

    #[inline(always)]
    fn mov_ri<const N: usize>(&mut self, i: &Insn) {
        self.wr_reg::<N>(i.m, i.imm);
    }

    #[inline(always)]
    fn mov_mi<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        self.wr::<N, B>(bus, i.seg, self.offset(i), i.imm)
    }

    #[inline(always)]
    fn movx(&mut self, i: &Insn, val: u32) {
        let val = match i.sub {
            9 => extend::<1>(val),
            10 => extend::<2>(val),
            _ => val,
        };
        worded_reg!(self.wr_reg(i, i.r, val));
    }

    #[inline(always)]
    fn arith_rr<const N: usize>(&mut self, i: &Insn) {
        let r = self.arith::<N>(i.sub, self.rd_reg::<N>(i.m), self.rd_reg::<N>(i.r));
        if i.sub != 7 {
            self.wr_reg::<N>(i.m, r);
        }
    }

    #[inline(always)]
    fn arith_ri<const N: usize>(&mut self, i: &Insn) {
        let r = self.arith::<N>(i.sub, self.rd_reg::<N>(i.m), i.imm);
        if i.sub != 7 {
            self.wr_reg::<N>(i.m, r);
        }
    }

    #[inline(always)]
    fn arith_rm<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let b = self.rd::<N, B>(bus, i.seg, self.offset(i))?;
        let r = self.arith::<N>(i.sub, self.rd_reg::<N>(i.r), b);
        if i.sub != 7 {
            self.wr_reg::<N>(i.r, r);
        }
        Ok(())
    }

    #[inline(always)]
    fn arith_mem<const N: usize, B: Bus>(
        &mut self,
        bus: &mut B,
        i: &Insn,
        b: u32,
    ) -> Result<(), Fault> {
        let off = self.offset(i);
        if i.sub == 7 {
            let a = self.rd::<N, B>(bus, i.seg, off)?;
            self.sub::<N>(a, b, 0);
        } else {
            let at = self.place::<N>(i.seg, off)?;
            let a = self.load::<N, B>(bus, at);
            let r = self.arith::<N>(i.sub, a, b);
            self.store::<N, B>(bus, at, r);
        }
        Ok(())
    }

    #[inline(always)]
    fn arith_mr<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        self.arith_mem::<N, B>(bus, i, self.rd_reg::<N>(i.r))
    }

    #[inline(always)]
    fn arith_mi<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        self.arith_mem::<N, B>(bus, i, i.imm)
    }

    #[inline(always)]
    fn test_rr<const N: usize>(&mut self, i: &Insn) {
        self.logic::<N>(self.rd_reg::<N>(i.m) & self.rd_reg::<N>(i.r));
    }

    #[inline(always)]
    fn test_ri<const N: usize>(&mut self, i: &Insn) {
        self.logic::<N>(self.rd_reg::<N>(i.m) & i.imm);
    }

    #[inline(always)]
    fn test_mr<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let a = self.rd::<N, B>(bus, i.seg, self.offset(i))?;
        self.logic::<N>(a & self.rd_reg::<N>(i.r));
        Ok(())
    }

    #[inline(always)]
    fn test_mi<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let a = self.rd::<N, B>(bus, i.seg, self.offset(i))?;
        self.logic::<N>(a & i.imm);
        Ok(())
    }

    #[inline(always)]
    fn inc_r<const N: usize>(&mut self, i: &Insn) {
        let r = self.inc::<N>(self.rd_reg::<N>(i.m));
        self.wr_reg::<N>(i.m, r);
    }

    #[inline(always)]
    fn dec_r<const N: usize>(&mut self, i: &Insn) {
        let r = self.dec::<N>(self.rd_reg::<N>(i.m));
        self.wr_reg::<N>(i.m, r);
    }

    #[inline(always)]
    fn unary<const N: usize>(&mut self, op: Op, a: u32) -> u32 {
        match op {
            Op::IncM => self.inc::<N>(a),
            Op::DecM => self.dec::<N>(a),
            Op::NotM | Op::NotR => !a & mask::<N>(),
            _ => self.sub::<N>(0, a, 0),
        }
    }

    fn unary_r<const N: usize>(&mut self, i: &Insn) {
        let r = self.unary::<N>(i.op, self.rd_reg::<N>(i.m));
        self.wr_reg::<N>(i.m, r);
    }

    fn unary_m<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let at = self.place::<N>(i.seg, self.offset(i))?;
        let a = self.load::<N, B>(bus, at);
        let r = self.unary::<N>(i.op, a);
        self.store::<N, B>(bus, at, r);
        Ok(())
    }

    #[inline]
    fn shift_r<const N: usize>(&mut self, i: &Insn, count: u32) {
        let r = self.shift::<N>(i.sub, self.rd_reg::<N>(i.m), count);
        self.wr_reg::<N>(i.m, r);
    }

    fn shift_m<const N: usize, B: Bus>(
        &mut self,
        bus: &mut B,
        i: &Insn,
        count: u32,
    ) -> Result<(), Fault> {
        let at = self.place::<N>(i.seg, self.offset(i))?;
        let a = self.load::<N, B>(bus, at);
        let r = self.shift::<N>(i.sub, a, count);
        self.store::<N, B>(bus, at, r);
        Ok(())
    }

    fn shift_double_rm<const N: usize, B: Bus>(
        &mut self,
        bus: &mut B,
        i: &Insn,
    ) -> Result<(), Fault> {
        let count = if i.sub & 2 == 0 { i.imm } else { self.r[reg::ECX] };
        let left = i.sub & 1 == 0;
        let b = self.rd_reg::<N>(i.r);
        if i.op == Op::ShiftDoubleR {
            let r = self.shift_double::<N>(left, self.rd_reg::<N>(i.m), b, count);
            self.wr_reg::<N>(i.m, r);
        } else {
            let at = self.place::<N>(i.seg, self.offset(i))?;
            let a = self.load::<N, B>(bus, at);
            let r = self.shift_double::<N>(left, a, b, count);
            self.store::<N, B>(bus, at, r);
        }
        Ok(())
    }

    fn mul_div<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let val = if i.op == Op::MulDivR {
            self.rd_reg::<N>(i.m)
        } else {
            self.rd::<N, B>(bus, i.seg, self.offset(i))?
        };
        self.multiply_divide::<N>(i.sub, val)
    }

    fn imul<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let val = if matches!(i.op, Op::ImulR | Op::ImulRI) {
            self.rd_reg::<N>(i.m)
        } else {
            self.rd::<N, B>(bus, i.seg, self.offset(i))?
        };
        let r = if matches!(i.op, Op::ImulR | Op::ImulM) {
            self.multiply_signed::<N>(self.rd_reg::<N>(i.r), val)
        } else {
            self.multiply_signed::<N>(val, i.imm)
        };
        self.wr_reg::<N>(i.r, r);
        Ok(())
    }

    fn xchg_rr<const N: usize>(&mut self, i: &Insn) {
        let (a, b) = (self.rd_reg::<N>(i.m), self.rd_reg::<N>(i.r));
        self.wr_reg::<N>(i.m, b);
        self.wr_reg::<N>(i.r, a);
    }

    fn xchg_mr<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let at = self.place::<N>(i.seg, self.offset(i))?;
        let a = self.load::<N, B>(bus, at);
        self.store::<N, B>(bus, at, self.rd_reg::<N>(i.r));
        self.wr_reg::<N>(i.r, a);
        Ok(())
    }

    /// Goes `i.imm` from the next instruction.
    #[inline(always)]
    fn jump(&mut self, i: &Insn) -> Result<(), Fault> {
        let to = self.eip.wrapping_add(i.imm);
        self.branch(if i.size == 4 { to } else { to & 0xffff })
    }

    #[inline(always)]
    fn call<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let sp = self.r[reg::ESP];
        self.push::<N, B>(bus, self.eip)?;
        let gone = self.jump(i);
        if gone.is_err() {
            self.r[reg::ESP] = sp;
        }
        gone
    }

    #[inline(always)]
    fn ret<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let to = self.peek::<N, B>(bus, 0)?;
        self.branch(to)?;
        self.r[reg::ESP] = self.sp_by(N as u32 + i.imm);
        Ok(())
    }

    fn jump_indirect<const N: usize, B: Bus>(
        &mut self,
        bus: &mut B,
        i: &Insn,
    ) -> Result<(), Fault> {
        let to = if matches!(i.op, Op::JmpR | Op::CallR) {
            self.rd_reg::<N>(i.m)
        } else {
            self.rd::<N, B>(bus, i.seg, self.offset(i))?
        };
        if matches!(i.op, Op::CallR | Op::CallM) {
            if to > self.s[seg::CS].limit {
                return Err(Fault::gp(0));
            }
            self.push::<N, B>(bus, self.eip)?;
        }
        self.branch(to)
    }

    #[inline(always)]
    fn pop_r<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let val = self.pop::<N, B>(bus)?;
        self.wr_reg::<N>(i.m, val);
        Ok(())
    }

    #[inline(always)]
    fn push_m<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let val = self.rd::<N, B>(bus, i.seg, self.offset(i))?;
        self.push::<N, B>(bus, val)
    }

    fn pop_m<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        // An address made from ESP uses its value after the pop.
        let sp = self.r[reg::ESP];
        let val = self.pop::<N, B>(bus)?;
        let done = self.wr::<N, B>(bus, i.seg, self.offset(i), val);
        if done.is_err() {
            self.r[reg::ESP] = sp;
        }
        done
    }

    fn push_all<const N: usize, B: Bus>(&mut self, bus: &mut B) -> Result<(), Fault> {
        let sp = self.r[reg::ESP];
        for n in 0..8 {
            let val = if n == reg::ESP { sp } else { self.r[n] };
            if let Err(fault) = self.push::<N, B>(bus, val) {
                self.r[reg::ESP] = sp;
                return Err(fault);
            }
        }
        Ok(())
    }

    fn pop_all<const N: usize, B: Bus>(&mut self, bus: &mut B) -> Result<(), Fault> {
        let mut vals = [0; 8];
        for (n, val) in vals.iter_mut().enumerate() {
            *val = self.peek::<N, B>(bus, (n * N) as u32)?;
        }
        self.r[reg::ESP] = self.sp_by(8 * N as u32);
        for n in (0..8u8).filter(|&n| usize::from(n) != reg::ESP) {
            self.wr_reg::<N>(n, vals[usize::from(7 - n)]);
        }
        Ok(())
    }

    fn enter<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let (sp, mut bp) = (self.r[reg::ESP], self.r[reg::EBP]);
        let mut go = || -> Result<(), Fault> {
            self.push::<N, B>(bus, bp)?;
            let frame = self.r[reg::ESP];
            for _ in 1..i.sub {
                bp = bp.wrapping_sub(N as u32);
                let val = self.rd::<N, B>(bus, seg::SS as u8, self.stack_off(bp))?;
                self.push::<N, B>(bus, val)?;
            }
            if i.sub > 0 {
                self.push::<N, B>(bus, frame)?;
            }
            self.wr_reg::<N>(reg::EBP as u8, frame);
            self.r[reg::ESP] = self.sp_by(i.imm.wrapping_neg());
            Ok(())
        };
        let done = go();
        if done.is_err() {
            self.r[reg::ESP] = sp;
        }
        done
    }

    fn leave<const N: usize, B: Bus>(&mut self, bus: &mut B) -> Result<(), Fault> {
        let sp = self.r[reg::ESP];
        let bp = self.r[reg::EBP];
        self.r[reg::ESP] = if self.s[seg::SS].big { bp } else { sp & 0xffff_0000 | bp & 0xffff };
        match self.pop::<N, B>(bus) {
            Ok(val) => self.wr_reg::<N>(reg::EBP as u8, val),
            Err(fault) => {
                self.r[reg::ESP] = sp;
                return Err(fault);
            }
        }
        Ok(())
    }

    /// `BT`, `BTS`, `BTR`, `BTC` on `val`.
    #[inline]
    fn bit_op(&mut self, op: u8, val: u32, bit: u32) -> u32 {
        self.set_cf(val >> bit & 1);
        match op & 3 {
            0 => val,
            1 => val | 1 << bit,
            2 => val & !(1 << bit),
            _ => val ^ 1 << bit,
        }
    }

    fn bit_r<const N: usize>(&mut self, i: &Insn) {
        let bit = if i.op == Op::BitRR { self.r[(i.r & 7) as usize] } else { i.imm };
        let r = self.bit_op(i.sub, self.rd_reg::<N>(i.m), bit & (8 * N as u32 - 1));
        self.wr_reg::<N>(i.m, r);
    }

    fn bit_m<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let mut off = self.offset(i);
        let bit = if i.op == Op::BitMR {
            // The register's bit offset is signed and reaches past the operand.
            let bit = extend::<N>(self.rd_reg::<N>(i.r));
            let shift = if N == 4 { 5 } else { 4 };
            off = off.wrapping_add(((bit as i32 >> shift) * N as i32) as u32);
            if !i.wide_addr {
                off &= 0xffff;
            }
            bit
        } else {
            i.imm
        };
        let bit = bit & (8 * N as u32 - 1);
        if i.sub == 0 {
            let val = self.rd::<N, B>(bus, i.seg, off)?;
            self.bit_op(0, val, bit);
        } else {
            let at = self.place::<N>(i.seg, off)?;
            let val = self.load::<N, B>(bus, at);
            let r = self.bit_op(i.sub, val, bit);
            self.store::<N, B>(bus, at, r);
        }
        Ok(())
    }

    fn bit_scan<const N: usize, B: Bus>(&mut self, bus: &mut B, i: &Insn) -> Result<(), Fault> {
        let val = if i.op == Op::BitScanR {
            self.rd_reg::<N>(i.m)
        } else {
            self.rd::<N, B>(bus, i.seg, self.offset(i))?
        };
        self.set_zf(val == 0);
        if val != 0 {
            // Three clocks for each bit passed over.
            let (n, passed) = if i.sub == 0 {
                (val.trailing_zeros(), val.trailing_zeros())
            } else {
                let n = 31 - val.leading_zeros();
                (n, 8 * N as u32 - 1 - n)
            };
            self.cycles += 3 * u64::from(passed);
            self.wr_reg::<N>(i.r, n);
        }
        Ok(())
    }

    /// `MOV SS` and `POP SS` hold interrupts off for one instruction, so that `ESP` can follow.
    fn after_stack_load(&mut self, segment: u8) {
        if usize::from(segment) == seg::SS {
            self.shadow = true;
            self.look();
        }
    }

    /// `POPF`: protected mode keeps `IOPL` above level 0 and `IF` above `IOPL`.
    pub(crate) fn load_flags(&mut self, val: u32, size: u8) {
        let old = self.eflags();
        let mut keep = flag::VM | flag::RF;
        if size == 2 {
            keep |= 0xffff_0000;
        }
        if self.protected() {
            if self.cpl != 0 {
                keep |= flag::IOPL;
            }
            if u32::from(self.cpl) > self.iopl() {
                keep |= flag::IF;
            }
        }
        self.set_eflags(old & keep | val & !keep);
    }

    #[inline(always)]
    pub(crate) fn iopl(&self) -> u32 {
        self.sys >> 12 & 3
    }

    fn privileged(&self) -> Result<(), Fault> {
        if self.protected() && self.cpl != 0 { Err(Fault::gp(0)) } else { Ok(()) }
    }

    /// `CR0`'s PE, MP, EM and TS. Paging is not emulated: turning it on stops the processor
    /// ([`crate::Cpu::shut_down`]).
    pub(crate) fn set_cr0(&mut self, val: u32) {
        self.cr0 = val & 0x8000_001f;
        if val >> 31 != 0 {
            self.shutdown = true;
            self.look();
        }
    }
}
