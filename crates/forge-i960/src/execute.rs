//! Decoding and the instructions: the REG, COBR, CTRL and MEM formats.

use super::{Bus, Cpu, IAC_ADDRESS, SP, pc};

/// Cycles of the instructions, by kind.
mod cost {
    pub const SIMPLE: u32 = 1;
    pub const MOVE: u32 = 2;
    pub const BRANCH: u32 = 1;
    pub const COMPARE_BRANCH: u32 = 4;
    pub const LINK: u32 = 5;
    pub const JUMP: u32 = 3;
    pub const LOAD: u32 = 4;
    pub const STORE: u32 = 2;
    pub const MULTIPLY: u32 = 5;
    pub const DIVIDE: u32 = 35;
    pub const CONTROL: u32 = 10;
    pub const CALL: u32 = 9;
    pub const RET: u32 = 7;
}

/// A 32-bit signed comparison or an unsigned one, as a condition code.
#[inline]
const fn compare(less: bool, equal: bool) -> u32 {
    if less {
        4
    } else if equal {
        2
    } else {
        1
    }
}

impl Cpu {
    #[inline]
    fn reg(&self, n: u32) -> u32 {
        self.regs[n as usize & 31]
    }

    #[inline]
    fn set(&mut self, n: u32, v: u32) {
        self.regs[n as usize & 31] = v;
    }

    /// Runs the instruction at the instruction pointer.
    pub(crate) fn execute<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let word = bus.fetch(self.ip);
        let op = word >> 24;
        match op {
            0x08..=0x1F => self.ctrl(bus, word, op),
            0x20..=0x3F => self.cobr(word, op),
            0x58..=0x7F => self.reg_format(bus, word, op),
            0x80..=0xFF => self.mem(bus, word, op),
            _ => {
                self.ip = self.ip.wrapping_add(4);
                cost::SIMPLE
            }
        }
    }

    fn ctrl<B: Bus>(&mut self, bus: &mut B, word: u32, op: u32) -> u32 {
        let target = self.ip.wrapping_add(((word << 8) as i32 >> 8) as u32 & !3);
        let next = self.ip.wrapping_add(4);
        match op {
            0x08 => self.ip = target,
            0x09 => {
                self.ip = next;
                self.call(bus, target);
                return cost::CALL;
            }
            0x0A => {
                self.ret(bus);
                return cost::RET;
            }
            0x0B => {
                self.regs[16 + 14] = next;
                self.ip = target;
                return cost::LINK;
            }
            0x10..=0x17 => {
                let mask = op & 7;
                let taken = if mask == 0 { self.cc() == 0 } else { self.cc() & mask != 0 };
                self.ip = if taken { target } else { next };
            }
            _ => self.ip = next,
        }
        cost::BRANCH
    }

    fn cobr(&mut self, word: u32, op: u32) -> u32 {
        let s1 = word >> 19 & 31;
        let s2 = word >> 14 & 31;
        let src1 = if word & 1 << 13 != 0 { s1 } else { self.reg(s1) };
        let src2 = self.reg(s2);
        let next = self.ip.wrapping_add(4);
        let target = self.ip.wrapping_add(((word << 19) as i32 >> 19) as u32 & !3);
        let mask = op & 7;
        let taken = match op {
            0x20..=0x27 => {
                // test*: the condition into src1's register.
                let t = if mask == 0 { self.cc() == 0 } else { self.cc() & mask != 0 };
                self.set(s1, u32::from(t));
                self.ip = next;
                return cost::SIMPLE;
            }
            0x30 | 0x37 => {
                let set = src2 >> (src1 & 31) & 1 != 0;
                self.set_cc(if set { 2 } else { 0 });
                set == (op == 0x37)
            }
            0x31..=0x36 => {
                self.set_cc(compare(src1 < src2, src1 == src2));
                self.cc() & mask != 0
            }
            0x38..=0x3F => {
                let (a, b) = (src1 as i32, src2 as i32);
                self.set_cc(compare(a < b, a == b));
                if mask == 0 { self.cc() == 0 } else { self.cc() & mask != 0 }
            }
            _ => false,
        };
        self.ip = if taken { target } else { next };
        cost::COMPARE_BRANCH
    }

    /// The effective address of a MEM instruction and its length.
    #[inline]
    fn address<B: Bus>(&self, bus: &mut B, word: u32) -> (u32, u32) {
        let abase = self.reg(word >> 14 & 31);
        if word & 1 << 12 == 0 {
            let offset = word & 0xFFF;
            return (if word & 1 << 13 != 0 { abase.wrapping_add(offset) } else { offset }, 4);
        }
        let index = || self.reg(word & 31) << (word >> 7 & 7);
        let mut disp = || bus.fetch(self.ip.wrapping_add(4));
        match word >> 10 & 15 {
            0x4 => (abase, 4),
            0x5 => (self.ip.wrapping_add(disp()).wrapping_add(8), 8),
            0x7 => (abase.wrapping_add(index()), 4),
            0xC => (disp(), 8),
            0xD => (abase.wrapping_add(disp()), 8),
            0xE => (index().wrapping_add(disp()), 8),
            0xF => (abase.wrapping_add(index()).wrapping_add(disp()), 8),
            _ => (0, 4),
        }
    }

    fn mem<B: Bus>(&mut self, bus: &mut B, word: u32, op: u32) -> u32 {
        let (ea, len) = self.address(bus, word);
        let next = self.ip.wrapping_add(len);
        let d = word >> 19 & 31;
        self.ip = next;
        match op {
            0x80 => self.set(d, u32::from(bus.read_u8(ea))),
            0x82 => bus.write_u8(ea, self.reg(d) as u8),
            0x84 => {
                self.ip = ea;
                return cost::JUMP;
            }
            0x85 => {
                self.set(d, next);
                self.ip = ea;
                return cost::LINK;
            }
            0x86 => {
                self.call(bus, ea);
                return cost::CALL;
            }
            0x88 => self.set(d, u32::from(bus.read_u16(ea))),
            0x8A => bus.write_u16(ea, self.reg(d) as u16),
            0x8C => {
                self.set(d, ea);
                return cost::SIMPLE;
            }
            0x90 => self.set(d, bus.read_u32(ea)),
            0x92 => bus.write_u32(ea, self.reg(d)),
            0x98 | 0xA0 | 0xB0 => {
                let n = match op {
                    0x98 => 2,
                    0xA0 => 3,
                    _ => 4,
                };
                for i in 0..n {
                    let v = bus.read_u32(ea.wrapping_add(i * 4));
                    self.set(d + i, v);
                }
                return cost::LOAD + n - 1;
            }
            0x9A | 0xA2 | 0xB2 => {
                let n = match op {
                    0x9A => 2,
                    0xA2 => 3,
                    _ => 4,
                };
                for i in 0..n {
                    bus.write_u32(ea.wrapping_add(i * 4), self.reg(d + i));
                }
                return cost::STORE + n - 1;
            }
            0xC0 => self.set(d, bus.read_u8(ea) as i8 as i32 as u32),
            0xC2 => bus.write_u8(ea, self.reg(d) as u8),
            0xC8 => self.set(d, bus.read_u16(ea) as i16 as i32 as u32),
            0xCA => bus.write_u16(ea, self.reg(d) as u16),
            _ => return cost::SIMPLE,
        }
        if op & 2 != 0 { cost::STORE } else { cost::LOAD }
    }

    fn reg_format<B: Bus>(&mut self, bus: &mut B, word: u32, op: u32) -> u32 {
        let code = op << 4 | word >> 7 & 15;
        let s1 = word & 31;
        let s2 = word >> 14 & 31;
        let d = word >> 19 & 31;
        let src1 = if word & 1 << 11 != 0 { s1 } else { self.reg(s1) };
        let src2 = if word & 1 << 12 != 0 { s2 } else { self.reg(s2) };
        self.ip = self.ip.wrapping_add(4);
        let bit = 1u32 << (src1 & 31);
        match code {
            0x580 => self.set(d, src2 ^ bit),
            0x581 => self.set(d, src2 & src1),
            0x582 => self.set(d, src2 & !src1),
            0x583 => self.set(d, src2 | bit),
            0x584 => self.set(d, !src2 & src1),
            0x586 => self.set(d, src2 ^ src1),
            0x587 => self.set(d, src2 | src1),
            0x588 => self.set(d, !(src2 | src1)),
            0x589 => self.set(d, !(src2 ^ src1)),
            0x58A => self.set(d, !src1),
            0x58B => self.set(d, src2 | !src1),
            0x58C => self.set(d, src2 & !bit),
            0x58D => self.set(d, !src2 | src1),
            0x58E => self.set(d, !(src2 & src1)),
            0x58F => self.set(d, if self.cc() & 2 != 0 { src2 | bit } else { src2 & !bit }),
            0x590 | 0x591 => self.set(d, src2.wrapping_add(src1)),
            0x592 | 0x593 => self.set(d, src2.wrapping_sub(src1)),
            0x598 => self.set(d, if src1 < 32 { src2 >> src1 } else { 0 }),
            0x59A => {
                let n = src1.min(32);
                let v = src2 as i32;
                let v = if n >= 32 {
                    0
                } else if v < 0 {
                    (v.wrapping_add((1 << n) - 1)) >> n
                } else {
                    v >> n
                };
                self.set(d, v as u32);
            }
            0x59B => self.set(d, ((src2 as i32) >> src1.min(31)) as u32),
            0x59C | 0x59E => self.set(d, if src1 < 32 { src2 << src1 } else { 0 }),
            0x59D => self.set(d, src2.rotate_left(src1 & 31)),
            0x5A0 | 0x5A4 | 0x5A6 => {
                self.set_cc(compare(src1 < src2, src1 == src2));
                match code {
                    0x5A4 => self.set(d, src2.wrapping_add(1)),
                    0x5A6 => self.set(d, src2.wrapping_sub(1)),
                    _ => return cost::SIMPLE,
                }
                return cost::MOVE;
            }
            0x5A1 | 0x5A5 | 0x5A7 => {
                let (a, b) = (src1 as i32, src2 as i32);
                self.set_cc(compare(a < b, a == b));
                match code {
                    0x5A5 => self.set(d, src2.wrapping_add(1)),
                    0x5A7 => self.set(d, src2.wrapping_sub(1)),
                    _ => return cost::SIMPLE,
                }
                return cost::MOVE;
            }
            0x5A2 => {
                if self.cc() & 4 == 0 {
                    self.set_cc(if src1 <= src2 { 2 } else { 1 });
                }
            }
            0x5A3 => {
                if self.cc() & 4 == 0 {
                    self.set_cc(if src1 as i32 <= src2 as i32 { 2 } else { 1 });
                }
            }
            0x5AC => {
                let same = (0..4).any(|n| (src1 >> (n * 8)) as u8 == (src2 >> (n * 8)) as u8);
                self.set_cc(if same { 2 } else { 0 });
            }
            0x5AE => self.set_cc(if src2 & bit != 0 { 2 } else { 0 }),
            0x5B0 | 0x5B2 => {
                let carry = u64::from(self.cc() >> 1 & 1);
                let b = if code == 0x5B0 { src1 } else { !src1 };
                let sum = u64::from(src2) + u64::from(b) + carry;
                let r = sum as u32;
                let overflow = (!(src2 ^ b) & (src2 ^ r)) >> 31;
                self.set_cc(((sum >> 32) as u32) << 1 | overflow);
                self.set(d, r);
            }
            0x5CC => {
                self.set(d, src1);
                return cost::MOVE;
            }
            0x5DC | 0x5EC | 0x5FC => {
                let n = match code {
                    0x5DC => 2,
                    0x5EC => 3,
                    _ => 4,
                };
                let literal = word & 1 << 11 != 0;
                let from: [u32; 4] = std::array::from_fn(|i| {
                    if literal { if i == 0 { src1 } else { 0 } } else { self.reg(s1 + i as u32) }
                });
                for (i, v) in (0..n).zip(from) {
                    self.set(d + i, v);
                }
                return cost::MOVE;
            }
            0x600..=0x602 => {
                // synmov, synmovl, synmovq: words from the address in src2 to the one in src1.
                let n = [1, 2, 4][(code - 0x600) as usize];
                let words: [u32; 4] = std::array::from_fn(|i| {
                    if (i as u32) < n { bus.read_u32(src2.wrapping_add(i as u32 * 4)) } else { 0 }
                });
                if src1 & !15 == IAC_ADDRESS & !15 {
                    self.message(bus, words);
                } else {
                    for i in 0..n {
                        bus.write_u32(src1.wrapping_add(i * 4), words[i as usize]);
                    }
                }
                self.set_cc(2);
                return [6, 8, 12][(code - 0x600) as usize];
            }
            0x610 => {
                let a = src1 & !3;
                let old = bus.read_u32(a);
                let mask = src2;
                bus.write_u32(a, self.reg(d) & mask | old & !mask);
                self.set(d, old);
                return cost::LOAD + cost::STORE;
            }
            0x612 => {
                let a = src1 & !3;
                let old = bus.read_u32(a);
                bus.write_u32(a, old.wrapping_add(src2));
                self.set(d, old);
                return cost::LOAD + cost::STORE;
            }
            0x640 | 0x641 => {
                let v = if code == 0x641 { src1 } else { !src1 };
                if v == 0 {
                    self.set(d, u32::MAX);
                    self.set_cc(0);
                } else {
                    self.set(d, 31 - v.leading_zeros());
                    self.set_cc(2);
                }
            }
            0x645 | 0x654 => {
                // modac, modtc: mask in src1, value in src2, the old into dst.
                let target = if code == 0x645 { &mut self.ac } else { &mut self.tc };
                let old = *target;
                *target = src2 & src1 | old & !src1;
                self.set(d, old);
                return cost::CONTROL;
            }
            0x655 => {
                // modpc: mask in src2; the new value in dst, which gets the old.
                let old = self.pc;
                self.pc = self.reg(d) & src2 | old & !src2;
                self.set(d, old);
                self.check = true;
                return cost::CONTROL;
            }
            0x650 => {
                let old = self.reg(d);
                self.set(d, src2 & src1 | old & !src1);
            }
            0x651 => {
                let width = src2.min(32);
                let mask = if width >= 32 { u32::MAX } else { (1 << width) - 1 };
                self.set(d, self.reg(d).checked_shr(src1).unwrap_or(0) & mask);
            }
            0x660 => return self.system_call(bus, src1),
            0x66B..=0x66F => {}
            0x670 => {
                let p = u64::from(src1) * u64::from(src2);
                self.set(d, p as u32);
                self.set(d + 1, (p >> 32) as u32);
                return cost::MULTIPLY;
            }
            0x671 => {
                if src1 != 0 {
                    let n = u64::from(src2) | u64::from(self.reg(s2 + 1)) << 32;
                    self.set(d, (n % u64::from(src1)) as u32);
                    self.set(d + 1, (n / u64::from(src1)) as u32);
                }
                return cost::DIVIDE;
            }
            0x701 | 0x741 => {
                self.set(d, src2.wrapping_mul(src1));
                return cost::MULTIPLY;
            }
            0x708 | 0x70B => {
                if src1 != 0 {
                    self.set(d, if code == 0x708 { src2 % src1 } else { src2 / src1 });
                }
                return cost::DIVIDE;
            }
            0x748 | 0x749 | 0x74B => {
                let (a, b) = (src1 as i32, src2 as i32);
                if a != 0 {
                    let v = match code {
                        0x748 => b.wrapping_rem(a),
                        0x74B => b.wrapping_div(a),
                        _ => {
                            let r = b.wrapping_rem(a);
                            if r != 0 && (r < 0) != (a < 0) { r + a } else { r }
                        }
                    };
                    self.set(d, v as u32);
                }
                return cost::DIVIDE;
            }
            _ => {}
        }
        cost::SIMPLE
    }

    /// `calls`: a procedure of the system procedure table, whose entry's low bits say whether
    /// it runs in supervisor mode on the supervisor stack.
    fn system_call<B: Bus>(&mut self, bus: &mut B, n: u32) -> u32 {
        let table = self.procedures(bus);
        let entry = bus.read_u32(table.wrapping_add(0x30 + (n & 0xFF) * 4));
        let supervisor = entry & 3 == 2 && self.pc & pc::SUPERVISOR == 0;
        let base = if supervisor { bus.read_u32(table.wrapping_add(12)) } else { self.regs[SP] };
        let frame = base.wrapping_add(63) & !63;
        let kind = if supervisor { 2 | (self.pc & 1) } else { 0 };
        self.frame(bus, frame, entry & !3, kind);
        if supervisor {
            self.pc |= pc::SUPERVISOR;
        }
        cost::CALL
    }

    /// The system procedure table, from the system address table's segment that the processor
    /// control block names.
    fn procedures<B: Bus>(&self, bus: &mut B) -> u32 {
        let selector = bus.read_u32(self.prcb.wrapping_add(0x24));
        bus.read_u32(self.sat.wrapping_add((selector >> 6) * 16 + 8))
    }

    /// An interprocessor message: its type in the first word's top byte.
    fn message<B: Bus>(&mut self, bus: &mut B, words: [u32; 4]) {
        match words[0] >> 24 {
            0x40 => self.post(bus, words[0] as u8),
            0x41 => self.check = true,
            0x80 => {
                bus.write_u32(words[1], self.sat);
                bus.write_u32(words[1].wrapping_add(4), self.prcb);
            }
            0x93 => {
                // Reinitialize: new bases and a new start, the registers as they are.
                self.sat = words[1];
                self.prcb = words[2];
                self.ip = words[3];
                self.check = true;
            }
            _ => {}
        }
    }
}
