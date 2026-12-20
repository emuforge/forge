//! Decoding and the instructions, but for the block ones ([`crate::block`]).
//!
//! The first word's top two bits choose the addressing: 0 is immediate (with a field of 0) or
//! indirect through a register, 1 a direct address (a field of 0) or one indexed by a register, 2
//! registers, and 3 the compact instructions. Cycle counts are in the order register, immediate,
//! indirect, direct, indexed.

use crate::{Bus, C, Cpu, NVIE, PV, S, SYSTEM, VIE, Z};

/// Cycles of an instruction for each kind of source: register, immediate, indirect, direct, indexed.
type Times = [u8; 5];
/// Cycles for each kind of memory operand: indirect, direct, indexed.
type MemTimes = [u8; 3];

const ALU: Times = [4, 7, 7, 9, 10];
const ALU_L: Times = [8, 14, 14, 15, 16];

impl Cpu {
    #[inline(always)]
    fn time(&mut self, cycles: u8) {
        self.cycles += u64::from(cycles);
    }

    /// The next word of the program.
    #[inline(always)]
    pub(crate) fn next<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let word = bus.fetch(self.pc, self.cycles);
        self.pc = self.pc.wrapping_add(2);
        word
    }

    #[inline(always)]
    fn next_long<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let high = self.next(bus);
        u32::from(high) << 16 | u32::from(self.next(bus))
    }

    /// Byte register `n`: RH0 to RH7, then RL0 to RL7.
    #[inline(always)]
    pub(crate) fn rb(&self, n: u16) -> u8 {
        let r = self.r[usize::from(n & 7)];
        if n & 8 == 0 { (r >> 8) as u8 } else { r as u8 }
    }

    #[inline(always)]
    pub(crate) fn set_rb(&mut self, n: u16, v: u8) {
        let r = &mut self.r[usize::from(n & 7)];
        *r = if n & 8 == 0 { *r & 0x00FF | u16::from(v) << 8 } else { *r & 0xFF00 | u16::from(v) };
    }

    #[inline(always)]
    pub(crate) fn rw(&self, n: u16) -> u16 {
        self.r[usize::from(n & 15)]
    }

    #[inline(always)]
    pub(crate) fn set_rw(&mut self, n: u16, v: u16) {
        self.r[usize::from(n & 15)] = v;
    }

    /// Long register RR`n` (`n` even).
    #[inline(always)]
    fn rl(&self, n: u16) -> u32 {
        let n = usize::from(n & 14);
        u32::from(self.r[n]) << 16 | u32::from(self.r[n + 1])
    }

    #[inline(always)]
    fn set_rl(&mut self, n: u16, v: u32) {
        let n = usize::from(n & 14);
        self.r[n] = (v >> 16) as u16;
        self.r[n + 1] = v as u16;
    }

    /// Quadruple register RQ`n` (`n` a multiple of 4).
    fn rq(&self, n: u16) -> u64 {
        u64::from(self.rl(n & 12)) << 32 | u64::from(self.rl(n & 12 | 2))
    }

    fn set_rq(&mut self, n: u16, v: u64) {
        self.set_rl(n & 12, (v >> 32) as u32);
        self.set_rl(n & 12 | 2, v as u32);
    }

    #[inline(always)]
    fn read_long<B: Bus>(&mut self, bus: &mut B, a: u16) -> u32 {
        let high = bus.read_word(a & !1, self.cycles);
        u32::from(high) << 16 | u32::from(bus.read_word(a.wrapping_add(2) & !1, self.cycles))
    }

    #[inline(always)]
    fn write_long<B: Bus>(&mut self, bus: &mut B, a: u16, v: u32) {
        bus.write_word(a & !1, (v >> 16) as u16, self.cycles);
        bus.write_word(a.wrapping_add(2) & !1, v as u16, self.cycles);
    }

    /// The address of a memory operand, with its cycles. `mode` is 0 or 1.
    #[inline(always)]
    fn address<B: Bus>(&mut self, bus: &mut B, mode: u16, field: u16, t: MemTimes) -> u16 {
        if mode == 0 {
            self.time(t[0]);
            return self.rw(field);
        }
        let base = self.next(bus);
        if field == 0 {
            self.time(t[1]);
            base
        } else {
            self.time(t[2]);
            base.wrapping_add(self.rw(field))
        }
    }

    #[inline(always)]
    fn src8<B: Bus>(&mut self, bus: &mut B, mode: u16, field: u16, t: Times) -> u8 {
        if mode == 2 {
            self.time(t[0]);
            self.rb(field)
        } else if mode == 0 && field == 0 {
            self.time(t[1]);
            self.next(bus) as u8
        } else {
            let a = self.address(bus, mode, field, [t[2], t[3], t[4]]);
            bus.read_byte(a, self.cycles)
        }
    }

    #[inline(always)]
    fn src16<B: Bus>(&mut self, bus: &mut B, mode: u16, field: u16, t: Times) -> u16 {
        if mode == 2 {
            self.time(t[0]);
            self.rw(field)
        } else if mode == 0 && field == 0 {
            self.time(t[1]);
            self.next(bus)
        } else {
            let a = self.address(bus, mode, field, [t[2], t[3], t[4]]);
            bus.read_word(a & !1, self.cycles)
        }
    }

    #[inline(always)]
    fn src32<B: Bus>(&mut self, bus: &mut B, mode: u16, field: u16, t: Times) -> u32 {
        if mode == 2 {
            self.time(t[0]);
            self.rl(field)
        } else if mode == 0 && field == 0 {
            self.time(t[1]);
            self.next_long(bus)
        } else {
            let a = self.address(bus, mode, field, [t[2], t[3], t[4]]);
            self.read_long(bus, a)
        }
    }

    /// Changes a byte in a register or in memory.
    #[inline(always)]
    fn modify8<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u16,
        field: u16,
        t: [u8; 4],
        change: impl FnOnce(&mut Self, u8) -> u8,
    ) {
        if mode == 2 {
            self.time(t[0]);
            let v = change(self, self.rb(field));
            self.set_rb(field, v);
        } else {
            let a = self.address(bus, mode, field, [t[1], t[2], t[3]]);
            let v = bus.read_byte(a, self.cycles);
            let v = change(self, v);
            bus.write_byte(a, v, self.cycles);
        }
    }

    /// Changes a word in a register or in memory.
    #[inline(always)]
    fn modify16<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u16,
        field: u16,
        t: [u8; 4],
        change: impl FnOnce(&mut Self, u16) -> u16,
    ) {
        if mode == 2 {
            self.time(t[0]);
            let v = change(self, self.rw(field));
            self.set_rw(field, v);
        } else {
            let a = self.address(bus, mode, field, [t[1], t[2], t[3]]) & !1;
            let v = bus.read_word(a, self.cycles);
            let v = change(self, v);
            bus.write_word(a, v, self.cycles);
        }
    }

    /// Whether condition `code` holds (the manual's table).
    #[inline(always)]
    pub(crate) fn condition(&self, code: u16) -> bool {
        let f = self.fcw;
        let (c, z, v) = (f & C != 0, f & Z != 0, f & PV != 0);
        let less = (f & S != 0) != v;
        let on = match code & 7 {
            0 => false,
            1 => less,
            2 => z || less,
            3 => c || z,
            4 => v,
            5 => f & S != 0,
            6 => z,
            _ => c,
        };
        on != (code & 8 != 0)
    }

    /// Goes to `to`, noting a branch back for the idle loops.
    #[inline(always)]
    fn jump(&mut self, to: u16) {
        self.spin.branched(self.pc, to);
        self.pc = to & !1;
    }

    fn push(&mut self, bus: &mut impl Bus, through: u16, v: u16) {
        let sp = self.rw(through).wrapping_sub(2);
        self.set_rw(through, sp);
        bus.write_word(sp & !1, v, self.cycles);
    }

    fn pop(&mut self, bus: &mut impl Bus, through: u16) -> u16 {
        let sp = self.rw(through);
        self.set_rw(through, sp.wrapping_add(2));
        bus.read_word(sp & !1, self.cycles)
    }

    /// A trap for `op`: its first word is what the stack gets with the status.
    #[cold]
    pub(crate) fn trap(&mut self, bus: &mut impl Bus, op: u16, entry: u16, pc: u16) {
        self.enter(bus, op, entry, pc);
        self.cycles += 33;
    }

    /// Whether the processor may run the privileged instruction `op`; it traps in normal mode.
    #[inline(always)]
    pub(crate) fn privileged(&mut self, bus: &mut impl Bus, op: u16) -> bool {
        if self.fcw & SYSTEM != 0 {
            return true;
        }
        self.trap(bus, op, 0x08, self.pc);
        false
    }

    /// Runs the instruction at the program counter.
    #[inline(always)]
    pub(crate) fn exec<B: Bus>(&mut self, bus: &mut B) {
        let op = self.next(bus);
        let mode = op >> 14;
        let (s, d) = (op >> 4 & 15, op & 15);
        if mode == 3 {
            self.compact(bus, op);
            return;
        }
        match op >> 8 & 0x3F {
            0x00 => {
                let v = self.src8(bus, mode, s, ALU);
                let r = self.add8(self.rb(d), v, false);
                self.set_rb(d, r);
            }
            0x01 => {
                let v = self.src16(bus, mode, s, ALU);
                let r = self.add16(self.rw(d), v, false);
                self.set_rw(d, r);
            }
            0x02 => {
                let v = self.src8(bus, mode, s, ALU);
                let r = self.sub8(self.rb(d), v, false);
                self.set_rb(d, r);
            }
            0x03 => {
                let v = self.src16(bus, mode, s, ALU);
                let r = self.sub16(self.rw(d), v, false);
                self.set_rw(d, r);
            }
            0x04 => {
                let v = self.src8(bus, mode, s, ALU);
                let r = self.logic8(self.rb(d) | v);
                self.set_rb(d, r);
            }
            0x05 => {
                let v = self.src16(bus, mode, s, ALU);
                let r = self.logic16(self.rw(d) | v);
                self.set_rw(d, r);
            }
            0x06 => {
                let v = self.src8(bus, mode, s, ALU);
                let r = self.logic8(self.rb(d) & v);
                self.set_rb(d, r);
            }
            0x07 => {
                let v = self.src16(bus, mode, s, ALU);
                let r = self.logic16(self.rw(d) & v);
                self.set_rw(d, r);
            }
            0x08 => {
                let v = self.src8(bus, mode, s, ALU);
                let r = self.logic8(self.rb(d) ^ v);
                self.set_rb(d, r);
            }
            0x09 => {
                let v = self.src16(bus, mode, s, ALU);
                let r = self.logic16(self.rw(d) ^ v);
                self.set_rw(d, r);
            }
            0x0A => {
                let v = self.src8(bus, mode, s, ALU);
                self.cmp8(self.rb(d), v);
            }
            0x0B => {
                let v = self.src16(bus, mode, s, ALU);
                self.sub16(self.rw(d), v, false);
            }
            0x0C => self.one_byte(bus, mode, op),
            0x0D => self.one_word(bus, mode, op),
            0x0E | 0x0F => self.extended(bus, op),
            0x10 => {
                let v = self.src32(bus, mode, s, ALU_L);
                self.sub32(self.rl(d), v);
            }
            0x11 => {
                // PUSHL: the destination's pointer is the upper field.
                let v = match mode {
                    2 => {
                        self.time(12);
                        self.rl(d)
                    }
                    _ => {
                        let a = self.address(bus, mode, d, [20, 21, 21]);
                        self.read_long(bus, a)
                    }
                };
                self.push(bus, s, v as u16);
                self.push(bus, s, (v >> 16) as u16);
            }
            0x12 => {
                let v = self.src32(bus, mode, s, ALU_L);
                let r = self.sub32(self.rl(d), v);
                self.set_rl(d, r);
            }
            0x13 => {
                let v = match mode {
                    2 => {
                        self.time(9);
                        self.rw(d)
                    }
                    _ => {
                        let a = self.address(bus, mode, d, [13, 14, 14]);
                        bus.read_word(a & !1, self.cycles)
                    }
                };
                self.push(bus, s, v);
            }
            0x14 => {
                let v = self.src32(bus, mode, s, [5, 11, 11, 12, 13]);
                self.set_rl(d, v);
            }
            0x15 => {
                let a = if mode == 2 {
                    self.time(12);
                    0
                } else {
                    self.address(bus, mode, d, [19, 23, 23])
                };
                let high = self.pop(bus, s);
                let v = u32::from(high) << 16 | u32::from(self.pop(bus, s));
                if mode == 2 {
                    self.set_rl(d, v);
                } else {
                    self.write_long(bus, a, v);
                }
            }
            0x16 => {
                let v = self.src32(bus, mode, s, ALU_L);
                let r = self.add32(self.rl(d), v);
                self.set_rl(d, r);
            }
            0x17 => {
                let a = if mode == 2 {
                    self.time(8);
                    0
                } else {
                    self.address(bus, mode, d, [12, 16, 16])
                };
                let v = self.pop(bus, s);
                if mode == 2 {
                    self.set_rw(d, v);
                } else {
                    bus.write_word(a & !1, v, self.cycles);
                }
            }
            0x18 => {
                let v = self.src32(bus, mode, s, [0, 0, 0, 1, 2]);
                let a = self.rq(d) as u32;
                // Shift and add: 7 cycles more for each bit set in the multiplicand's magnitude.
                let ones = (a as i32).unsigned_abs().count_ones();
                self.cycles += if v == 0 { 30 } else { 282 + 7 * u64::from(ones) };
                let r = self.multl(a, v);
                self.set_rq(d, r);
            }
            0x19 => {
                let v = self.src16(bus, mode, s, [0, 0, 0, 1, 2]);
                let a = self.rl(d) as u16;
                // Seen on MAME 0.289: a multiplier of 0 ends it early.
                self.time(if v == 0 { 18 } else { 70 });
                let r = self.mult(a, v);
                self.set_rl(d, r);
            }
            0x1A => {
                let v = self.src32(bus, mode, s, [0, 0, 0, 1, 2]);
                let a = self.rq(d) as i64;
                let r = self.divide(a, i64::from(v as i32), 32);
                self.cycles += match (r, v) {
                    (Some(_), _) => 744,
                    (None, 0) => 30,
                    _ => 51,
                };
                if let Some((q, r)) = r {
                    self.set_rq(d, u64::from(r as u32) << 32 | u64::from(q as u32));
                }
            }
            0x1B => {
                let v = self.src16(bus, mode, s, [0, 0, 0, 1, 2]);
                let a = i64::from(self.rl(d) as i32);
                let r = self.divide(a, i64::from(v as i16), 16);
                self.time(match (r, v) {
                    (Some(_), _) => 107,
                    (None, 0) => 13,
                    _ => 25,
                });
                if let Some((q, r)) = r {
                    self.set_rl(d, u32::from(r as u16) << 16 | u32::from(q as u16));
                }
            }
            0x1C => self.many(bus, mode, op),
            0x1D if mode != 2 => {
                let a = self.address(bus, mode, s, [11, 14, 15]);
                self.write_long(bus, a, self.rl(d));
            }
            0x1E => match mode {
                2 => {
                    if self.condition(d) {
                        self.time(10);
                        self.pc = self.pop(bus, 15) & !1;
                    } else {
                        self.time(7);
                    }
                }
                0 => {
                    if self.condition(d) {
                        self.time(10);
                        self.jump(self.rw(s));
                    } else {
                        self.time(7);
                    }
                }
                _ => {
                    let a = self.address(bus, mode, s, [0, 7, 8]);
                    if self.condition(d) {
                        self.jump(a);
                    }
                }
            },
            0x1F if mode != 2 => {
                let a = self.address(bus, mode, s, [10, 12, 13]);
                self.push(bus, 15, self.pc);
                self.pc = a & !1;
            }
            0x20 => {
                let v = self.src8(bus, mode, s, [3, 7, 7, 9, 10]);
                self.set_rb(d, v);
            }
            0x21 => {
                let v = self.src16(bus, mode, s, [3, 7, 7, 9, 10]);
                self.set_rw(d, v);
            }
            0x22 => self.bit_byte(bus, mode, op, |_, v, m| v & !m),
            0x23 => self.bit_word(bus, mode, op, |_, v, m| v & !m),
            0x24 => self.bit_byte(bus, mode, op, |_, v, m| v | m),
            0x25 => self.bit_word(bus, mode, op, |_, v, m| v | m),
            0x26 => {
                let (v, bit) = if mode == 0 && s == 0 {
                    let word = self.next(bus);
                    self.time(10);
                    (self.rb(word >> 8), self.rw(d))
                } else {
                    (self.src8(bus, mode, s, [4, 0, 8, 10, 11]), d)
                };
                self.flags(Z, if v >> (bit & 7) & 1 == 0 { Z } else { 0 });
            }
            0x27 => {
                let (v, bit) = if mode == 0 && s == 0 {
                    let word = self.next(bus);
                    self.time(10);
                    (self.rw(word >> 8), self.rw(d))
                } else {
                    (self.src16(bus, mode, s, [4, 0, 8, 10, 11]), d)
                };
                self.flags(Z, if v >> (bit & 15) & 1 == 0 { Z } else { 0 });
            }
            0x28 => {
                let n = d as u8 + 1;
                self.modify8(bus, mode, s, [4, 11, 13, 14], |c, v| c.inc8(v, n));
            }
            0x29 => self.modify16(bus, mode, s, [4, 11, 13, 14], |c, v| c.inc16(v, d + 1)),
            0x2A => {
                let n = d as u8 + 1;
                self.modify8(bus, mode, s, [4, 11, 13, 14], |c, v| c.dec8(v, n));
            }
            0x2B => self.modify16(bus, mode, s, [4, 11, 13, 14], |c, v| c.dec16(v, d + 1)),
            0x2C => {
                let mine = self.rb(d);
                let mut other = 0;
                self.modify8(bus, mode, s, [6, 12, 15, 16], |_, v| {
                    other = v;
                    mine
                });
                self.set_rb(d, other);
            }
            0x2D => {
                let mine = self.rw(d);
                let mut other = 0;
                self.modify16(bus, mode, s, [6, 12, 15, 16], |_, v| {
                    other = v;
                    mine
                });
                self.set_rw(d, other);
            }
            0x2E if mode != 2 => {
                let a = self.address(bus, mode, s, [8, 11, 12]);
                bus.write_byte(a, self.rb(d), self.cycles);
            }
            0x2F if mode != 2 => {
                let a = self.address(bus, mode, s, [8, 11, 12]);
                bus.write_word(a & !1, self.rw(d), self.cycles);
            }
            0x2E => {
                self.time(5);
                if self.condition(d) {
                    self.set_rb(s, self.rb(s) | 1);
                }
            }
            0x2F => {
                self.time(5);
                if self.condition(d) {
                    self.set_rw(s, self.rw(s) | 1);
                }
            }
            _ => match mode {
                0 => self.based(bus, op),
                1 => self.indexed(bus, op),
                _ => self.registers(bus, op),
            },
        }
    }

    /// `LDB` immediate, `CALR`, `JR`, `DJNZ` and `DBJNZ`.
    #[inline(always)]
    fn compact<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let field = op >> 8 & 15;
        match op >> 12 & 3 {
            0 => {
                self.time(5);
                self.set_rb(field, op as u8);
            }
            1 => {
                self.time(10);
                self.push(bus, 15, self.pc);
                // A signed displacement that is taken away.
                let by = ((op << 4) as i16 >> 3) as u16;
                self.pc = self.pc.wrapping_sub(by);
            }
            2 => {
                self.time(6);
                if self.condition(field) {
                    let by = (i16::from(op as u8 as i8) * 2) as u16;
                    self.jump(self.pc.wrapping_add(by));
                }
            }
            _ => {
                self.time(11);
                let left = if op & 0x80 != 0 {
                    let v = self.rw(field).wrapping_sub(1);
                    self.set_rw(field, v);
                    v
                } else {
                    let v = self.rb(field).wrapping_sub(1);
                    self.set_rb(field, v);
                    u16::from(v)
                };
                if left != 0 {
                    self.pc = self.pc.wrapping_sub((op & 0x7F) * 2);
                }
            }
        }
    }

    /// `COMB`, `CPB`, `NEGB`, `TESTB`, `LDB` immediate to memory, `TSETB`, `CLRB`, and with a
    /// register `LDCTLB`.
    fn one_byte<B: Bus>(&mut self, bus: &mut B, mode: u16, op: u16) {
        let s = op >> 4 & 15;
        match op & 15 {
            0 => self.modify8(bus, mode, s, [7, 12, 15, 16], |c, v| c.logic8(!v)),
            1 if mode == 2 => {
                self.time(7);
                self.set_rb(s, (self.fcw & 0xFC) as u8);
            }
            1 => {
                let a = self.address(bus, mode, s, [11, 14, 15]);
                let im = self.next(bus) as u8;
                let v = bus.read_byte(a, self.cycles);
                self.cmp8(v, im);
            }
            2 => self.modify8(bus, mode, s, [7, 12, 15, 16], Self::neg8),
            4 => {
                let v = if mode == 2 {
                    self.time(7);
                    self.rb(s)
                } else {
                    let a = self.address(bus, mode, s, [8, 11, 12]);
                    bus.read_byte(a, self.cycles)
                };
                self.logic8(v);
            }
            5 if mode != 2 => {
                let a = self.address(bus, mode, s, [11, 14, 15]);
                let im = self.next(bus) as u8;
                bus.write_byte(a, im, self.cycles);
            }
            6 => self.modify8(bus, mode, s, [7, 11, 14, 15], |c, v| {
                c.flags(S, if v & 0x80 != 0 { S } else { 0 });
                0xFF
            }),
            8 if mode == 2 => {
                self.time(7);
                self.set_rb(s, 0);
            }
            8 => {
                let a = self.address(bus, mode, s, [8, 11, 12]);
                bus.write_byte(a, 0, self.cycles);
            }
            9 if mode == 2 => {
                self.time(7);
                let flags = u16::from(self.rb(s)) & 0xFC;
                self.flags(0xFC, flags);
            }
            _ => self.time(4),
        }
    }

    /// As [`Cpu::one_byte`], for words; with a register also `SETFLG`, `RESFLG`, `COMFLG` and `NOP`.
    fn one_word<B: Bus>(&mut self, bus: &mut B, mode: u16, op: u16) {
        let s = op >> 4 & 15;
        match op & 15 {
            0 => self.modify16(bus, mode, s, [7, 12, 15, 16], |c, v| c.logic16(!v)),
            1 if mode == 2 => {
                self.time(7);
                self.fcw |= op & 0xF0;
            }
            1 => {
                let a = self.address(bus, mode, s, [11, 14, 15]);
                let im = self.next(bus);
                let v = bus.read_word(a & !1, self.cycles);
                self.sub16(v, im, false);
            }
            2 => self.modify16(bus, mode, s, [7, 12, 15, 16], Self::neg16),
            3 if mode == 2 => {
                self.time(7);
                self.fcw &= !(op & 0xF0);
            }
            4 => {
                let v = if mode == 2 {
                    self.time(7);
                    self.rw(s)
                } else {
                    let a = self.address(bus, mode, s, [8, 11, 12]);
                    bus.read_word(a & !1, self.cycles)
                };
                self.logic16(v);
            }
            5 if mode == 2 => {
                self.time(7);
                self.fcw ^= op & 0xF0;
            }
            5 => {
                let a = self.address(bus, mode, s, [11, 14, 15]);
                let im = self.next(bus);
                bus.write_word(a & !1, im, self.cycles);
            }
            6 => self.modify16(bus, mode, s, [7, 11, 14, 15], |c, v| {
                c.flags(S, if v & 0x8000 != 0 { S } else { 0 });
                0xFFFF
            }),
            7 => self.time(7),
            8 if mode == 2 => {
                self.time(7);
                self.set_rw(s, 0);
            }
            8 => {
                let a = self.address(bus, mode, s, [8, 11, 12]);
                bus.write_word(a & !1, 0, self.cycles);
            }
            9 if mode == 0 => {
                self.time(12);
                let im = self.next(bus);
                self.push(bus, s, im);
            }
            _ => self.time(4),
        }
    }

    /// `TESTL` and `LDM`.
    fn many<B: Bus>(&mut self, bus: &mut B, mode: u16, op: u16) {
        let s = op >> 4 & 15;
        match op & 15 {
            8 => {
                let v = if mode == 2 {
                    self.time(13);
                    self.rl(s)
                } else {
                    let a = self.address(bus, mode, s, [13, 16, 17]);
                    self.read_long(bus, a)
                };
                self.flags(Z | S, crate::alu::zs32(v));
            }
            kind @ (1 | 9) if mode != 2 => {
                let word = self.next(bus);
                let (first, count) = (word >> 8 & 15, word & 15);
                let mut a = self.address(bus, mode, s, [11, 14, 15]) & !1;
                for n in first..=first + count {
                    if kind == 1 {
                        let v = bus.read_word(a, self.cycles);
                        self.set_rw(n, v);
                    } else {
                        bus.write_word(a, self.rw(n), self.cycles);
                    }
                    a = a.wrapping_add(2);
                }
                self.cycles += 3 * (u64::from(count) + 1);
            }
            _ => self.time(4),
        }
    }

    /// `SETB` and `RESB`: a bit by its number or by a register's.
    fn bit_byte<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u16,
        op: u16,
        change: impl FnOnce(&mut Self, u8, u8) -> u8,
    ) {
        let (s, d) = (op >> 4 & 15, op & 15);
        if mode == 0 && s == 0 {
            let to = self.next(bus) >> 8;
            self.time(10);
            let v = change(self, self.rb(to), 1 << (self.rw(d) & 7));
            self.set_rb(to, v);
        } else {
            self.modify8(bus, mode, s, [4, 11, 13, 14], |c, v| change(c, v, 1 << (d & 7)));
        }
    }

    /// `SET` and `RES`.
    fn bit_word<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u16,
        op: u16,
        change: impl FnOnce(&mut Self, u16, u16) -> u16,
    ) {
        let (s, d) = (op >> 4 & 15, op & 15);
        if mode == 0 && s == 0 {
            let to = self.next(bus) >> 8;
            self.time(10);
            let v = change(self, self.rw(to), 1 << (self.rw(d) & 15));
            self.set_rw(to, v);
        } else {
            self.modify16(bus, mode, s, [4, 11, 13, 14], |c, v| change(c, v, 1 << d));
        }
    }

    /// An extended instruction traps unless the EPA bit says a coprocessor is there.
    fn extended(&mut self, bus: &mut impl Bus, op: u16) {
        if self.fcw & crate::EPA == 0 {
            self.trap(bus, op, 0x04, self.pc);
        } else {
            self.time(14);
        }
    }

    /// Addressing mode 0, operations 30 to 3F: a register and a displacement, or with a register
    /// field of 0 the program counter and one (`LDR`, `LDAR`); `LDPS` and I/O.
    fn based<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let (s, d) = (op >> 4 & 15, op & 15);
        let o = op >> 8 & 15;
        match o {
            0..=5 | 7 => {
                let by = self.next(bus);
                let a = if s == 0 { self.pc } else { self.rw(s) }.wrapping_add(by);
                self.time(match o {
                    0..=3 => 14,
                    4 => 15,
                    _ => 17,
                });
                self.move_at(bus, o, a, d, s == 0);
            }
            9 => {
                if self.privileged(bus, op) {
                    self.time(12);
                    self.load_status(bus, self.rw(s));
                }
            }
            0xA | 0xB => self.port_block(bus, op),
            0xC..=0xF => {
                if !self.privileged(bus, op) {
                    return;
                }
                self.time(10);
                let port = self.rw(s);
                match o {
                    0xC => {
                        let v = bus.input_byte(port, false, self.cycles);
                        self.set_rb(d, v);
                    }
                    0xD => {
                        let v = bus.input(port, false, self.cycles);
                        self.set_rw(d, v);
                    }
                    0xE => bus.output_byte(port, self.rb(d), false, self.cycles),
                    _ => bus.output(port, self.rw(d), false, self.cycles),
                }
            }
            _ => self.time(4),
        }
    }

    /// The loads and stores that the based and the indexed modes share. `program` reads the
    /// program's space.
    fn move_at<B: Bus>(&mut self, bus: &mut B, o: u16, a: u16, d: u16, program: bool) {
        match o {
            0 if program => {
                let word = bus.fetch(a & !1, self.cycles);
                self.set_rb(d, if a & 1 == 0 { (word >> 8) as u8 } else { word as u8 });
            }
            0 => {
                let v = bus.read_byte(a, self.cycles);
                self.set_rb(d, v);
            }
            1 => {
                let v = if program {
                    bus.fetch(a & !1, self.cycles)
                } else {
                    bus.read_word(a & !1, self.cycles)
                };
                self.set_rw(d, v);
            }
            2 => bus.write_byte(a, self.rb(d), self.cycles),
            3 => bus.write_word(a & !1, self.rw(d), self.cycles),
            4 => self.set_rw(d, a),
            5 => {
                let v = if program {
                    u32::from(bus.fetch(a & !1, self.cycles)) << 16
                        | u32::from(bus.fetch(a.wrapping_add(2) & !1, self.cycles))
                } else {
                    self.read_long(bus, a)
                };
                self.set_rl(d, v);
            }
            _ => self.write_long(bus, a, self.rl(d)),
        }
    }

    /// Addressing mode 1, operations 70 to 7F: a register and an index register, `LDA`, and the
    /// control instructions.
    fn indexed<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let (s, d) = (op >> 4 & 15, op & 15);
        let o = op >> 8 & 15;
        match o {
            0..=5 | 7 => {
                let index = self.next(bus) >> 8;
                let by = self.rw(index);
                let a = self.rw(s).wrapping_add(by);
                self.time(match o {
                    0..=3 => 14,
                    4 => 15,
                    _ => 17,
                });
                self.move_at(bus, o, a, d, false);
            }
            6 => {
                let a = self.address(bus, 1, s, [0, 12, 13]);
                self.set_rw(d, a);
            }
            9 => {
                if self.privileged(bus, op) {
                    let a = self.address(bus, 1, s, [0, 16, 17]);
                    self.load_status(bus, a);
                }
            }
            0xA => {
                if self.privileged(bus, op) {
                    self.time(8);
                    self.halted = true;
                }
            }
            0xB => {
                if !self.privileged(bus, op) {
                    return;
                }
                match op & 0xFF {
                    0x00 => {
                        self.time(13);
                        self.pop(bus, 15);
                        let fcw = self.pop(bus, 15);
                        let pc = self.pop(bus, 15);
                        self.set_fcw(fcw);
                        self.pc = pc & !1;
                    }
                    // MSET and MRES: no other processor listens.
                    0x08 | 0x09 => self.time(5),
                    // MBIT: /MI is high.
                    0x0A => {
                        self.time(7);
                        self.flags(S, 0);
                    }
                    _ => {
                        // MREQ: the request is not granted.
                        self.cycles += 12 + 7 * u64::from(self.rw(s));
                        self.set_rw(s, 0);
                        self.flags(Z | S, 0);
                    }
                }
            }
            0xC => {
                if self.privileged(bus, op) {
                    self.time(7);
                    // A bit of 0 chooses the interrupt: bit 1 the vectored, bit 0 the other.
                    let chosen =
                        if op & 2 == 0 { VIE } else { 0 } | if op & 1 == 0 { NVIE } else { 0 };
                    self.fcw = if op & 4 != 0 { self.fcw | chosen } else { self.fcw & !chosen };
                }
            }
            0xD => {
                if self.privileged(bus, op) {
                    self.time(7);
                    self.control(d, s);
                }
            }
            0xF => {
                self.enter(bus, op, 0x0C, self.pc);
                self.time(33);
            }
            _ => self.time(4),
        }
    }

    /// `LDPS`.
    fn load_status<B: Bus>(&mut self, bus: &mut B, a: u16) {
        let fcw = bus.read_word(a & !1, self.cycles);
        let pc = bus.read_word(a.wrapping_add(2) & !1, self.cycles);
        self.set_fcw(fcw);
        self.pc = pc & !1;
    }

    /// `LDCTL`: bit 3 of `which` writes the control register.
    fn control(&mut self, which: u16, with: u16) {
        let v = self.rw(with);
        match which {
            2 => self.set_rw(with, self.fcw),
            3 => self.set_rw(with, self.refresh),
            5 => self.set_rw(with, self.psap),
            7 => self.set_rw(with, self.other_sp),
            0xA => self.set_fcw(v),
            0xB => self.refresh = v & !1,
            0xD => self.psap = v & 0xFF00,
            0xF => self.other_sp = v,
            _ => {}
        }
    }

    /// Addressing mode 2, operations B0 to BF: what only works on registers, and the blocks.
    fn registers<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let (s, d) = (op >> 4 & 15, op & 15);
        match op >> 8 & 15 {
            0 => {
                self.time(5);
                let r = self.dab(self.rb(s));
                self.set_rb(s, r);
            }
            1 => {
                self.time(11);
                match d {
                    0 => self.set_rw(s, i16::from(self.rw(s) as u8 as i8) as u16),
                    7 => {
                        let low = self.rq(s) as u32 as i32;
                        self.set_rq(s, i64::from(low) as u64);
                    }
                    _ => {
                        let low = self.rl(s) as u16 as i16;
                        self.set_rl(s, i32::from(low) as u32);
                    }
                }
            }
            2 => self.shift_bytes(bus, op),
            3 => self.shift_words(bus, op),
            4 => {
                self.time(5);
                let r = self.add8(self.rb(d), self.rb(s), self.fcw & C != 0);
                self.set_rb(d, r);
            }
            5 => {
                self.time(5);
                let r = self.add16(self.rw(d), self.rw(s), self.fcw & C != 0);
                self.set_rw(d, r);
            }
            6 => {
                self.time(5);
                let r = self.sub8(self.rb(d), self.rb(s), self.fcw & C != 0);
                self.set_rb(d, r);
            }
            7 => {
                self.time(5);
                let r = self.sub16(self.rw(d), self.rw(s), self.fcw & C != 0);
                self.set_rw(d, r);
            }
            8 => self.translate(bus, op),
            0xA => self.strings::<B, false>(bus, op),
            0xB => self.strings::<B, true>(bus, op),
            0xC => {
                // RRDB: digits go right, from the link's low one through the source.
                self.time(9);
                let (link, src) = (self.rb(d), self.rb(s));
                self.set_rb(s, src >> 4 | link << 4);
                let link = self.rb(d) & 0xF0 | src & 0x0F;
                self.set_rb(d, link);
                self.flags(Z | S, crate::alu::zs8(link));
            }
            0xD => {
                self.time(5);
                self.set_rw(s, d);
            }
            0xE => {
                self.time(9);
                let (link, src) = (self.rb(d), self.rb(s));
                self.set_rb(s, src << 4 | link & 0x0F);
                let link = self.rb(d) & 0xF0 | src >> 4;
                self.set_rb(d, link);
                self.flags(Z | S, crate::alu::zs8(link));
            }
            _ => self.time(4),
        }
    }

    /// The count of a shift: the next word, or the register it names.
    fn shift_count<B: Bus>(&mut self, bus: &mut B, by_register: bool) -> i16 {
        let word = self.next(bus);
        let count = if by_register { self.rw(word >> 8) as i16 } else { word as i16 };
        self.cycles +=
            if by_register { 15 } else { 13 } + 3 * u64::from(count.unsigned_abs().min(32));
        count
    }

    fn shift_bytes<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let s = op >> 4 & 15;
        if op & 1 == 0 {
            let twice = op & 2 != 0;
            self.time(if twice { 7 } else { 6 });
            let r = self.rotate8(self.rb(s), op >> 2 & 3, twice);
            self.set_rb(s, r);
            return;
        }
        // An immediate byte count is the second word's low byte.
        let count = self.shift_count(bus, op & 2 != 0) as i8;
        let r = self.shift(u32::from(self.rb(s)) << 24, 8, i16::from(count), op & 8 != 0);
        self.set_rb(s, (r >> 24) as u8);
    }

    fn shift_words<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let s = op >> 4 & 15;
        if op & 1 == 0 {
            let twice = op & 2 != 0;
            self.time(if twice { 7 } else { 6 });
            let r = self.rotate16(self.rw(s), op >> 2 & 3, twice);
            self.set_rw(s, r);
            return;
        }
        let count = self.shift_count(bus, op & 2 != 0);
        let arithmetic = op & 8 != 0;
        if op & 4 == 0 {
            let r = self.shift(u32::from(self.rw(s)) << 16, 16, count, arithmetic);
            self.set_rw(s, (r >> 16) as u16);
        } else {
            let r = self.shift(self.rl(s), 32, count, arithmetic);
            self.set_rl(s, r);
        }
    }
}
