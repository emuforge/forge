//! The instruction set: first opcodes, and the second ones after `48`, `4C`, `4D`, `60`, `64`,
//! `70` and `74`. Each arm gives the instruction's states.

use crate::alu::stores;
use crate::reg::{A, B, C, H, L, V};
use crate::{Bus, Cpu, psw};

/// The bytes of the instruction starting `op`, and the states its fetch takes when skipped:
/// four for an opcode byte and three for each of the others.
const fn skipped(op: u8) -> (u16, u32) {
    match op {
        // LXI, CALL, JMP, and the working register operations with an immediate.
        0x04 | 0x14 | 0x24 | 0x34 | 0x44 | 0x40 | 0x54 => (3, 10),
        0x05 | 0x15 | 0x25 | 0x35 | 0x45 | 0x55 | 0x65 | 0x75 | 0x71 => (3, 10),
        // LDAW, STAW, INRW, DCRW, the immediates, MVIX, JRE, BIT, MVI, CALF, LDAX and STAX
        // with a displacement.
        0x01 | 0x20 | 0x30 | 0x63 => (2, 7),
        0x07 | 0x16 | 0x17 | 0x26 | 0x27 | 0x36 | 0x37 => (2, 7),
        0x46 | 0x47 | 0x56 | 0x57 | 0x66 | 0x67 | 0x76 | 0x77 => (2, 7),
        0x49..=0x4B | 0x4E | 0x4F | 0x58..=0x5F | 0x68..=0x6F | 0x78..=0x7F => (2, 7),
        0xAB | 0xAF | 0xBB | 0xBF => (2, 7),
        _ => (1, 4),
    }
}

/// [`skipped`] for an instruction of two opcode bytes.
const fn skipped2(op: u8, op2: u8) -> (u16, u32) {
    match op {
        0x48 if matches!(op2, 0x8B | 0x8F | 0x9B | 0x9F) => (3, 11),
        0x64 => (3, 11),
        0x70 if op2 < 0x40 || matches!(op2, 0x68..=0x7F) => (4, 14),
        0x74 if op2 < 0x80 || op2 & 7 == 0 => (3, 11),
        _ => (2, 8),
    }
}

impl Cpu {
    /// Runs the instruction at `PC`, or passes over it when the one before said so.
    #[inline(always)]
    pub(crate) fn execute(&mut self, bus: &mut impl Bus) {
        let op = self.imm8(bus);
        if self.psw & (psw::SK | psw::L0 | psw::L1) != 0 && self.passed_over(bus, op) {
            return;
        }
        let states = self.first(bus, op);
        self.cycles += u64::from(states);
    }

    /// The instruction after a skip, or a repeated load of `A`, `L` or `HL`: whether only its
    /// fetch happens.
    #[cold]
    #[inline(never)]
    fn passed_over(&mut self, bus: &mut impl Bus, op: u8) -> bool {
        if self.psw & psw::SK != 0 {
            self.psw &= !(psw::SK | psw::L0 | psw::L1);
            let (bytes, states) = if matches!(op, 0x48 | 0x4C | 0x4D | 0x60 | 0x64 | 0x70 | 0x74) {
                let op2 = self.imm8(bus);
                let (bytes, states) = skipped2(op, op2);
                (bytes - 1, states)
            } else {
                skipped(op)
            };
            self.pc = self.pc.wrapping_add(bytes - 1);
            self.cycles += u64::from(states);
            return true;
        }
        let (repeats, states) = match op {
            0x69 => (self.psw & psw::L1 != 0, 7),
            0x6F => (self.psw & psw::L0 != 0, 7),
            0x34 => (self.psw & psw::L0 != 0, 10),
            _ => (false, 0),
        };
        if repeats {
            self.pc = self.pc.wrapping_add(if op == 0x34 { 2 } else { 1 });
            self.cycles += states;
        } else {
            self.psw &= !(psw::L0 | psw::L1);
        }
        repeats
    }

    /// The address of the working register named by the next byte.
    #[inline(always)]
    fn wa(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.imm8(bus);
        u16::from_be_bytes([self.r[V], lo])
    }

    /// The address that a one-byte load or store names in its low three bits, `n` bytes wide:
    /// `BC`, `DE`, `HL`, `DE+`, `HL+`, `DE-`, `HL-`.
    #[inline(always)]
    fn rpa(&mut self, mode: u8, n: u16) -> u16 {
        let (rp, step) = match mode & 7 {
            1 => (1, 0),
            2 => (2, 0),
            3 => (3, 0),
            4 => (2, n),
            5 => (3, n),
            6 => (2, n.wrapping_neg()),
            _ => (3, n.wrapping_neg()),
        };
        let addr = self.pair(rp);
        if step != 0 {
            self.set_pair(rp, addr.wrapping_add(step));
        }
        addr
    }

    /// The indexed addresses: `DE+byte`, `HL+A`, `HL+B`, `HL+EA`, `HL+byte`.
    #[inline(always)]
    fn rpa_index(&mut self, bus: &mut impl Bus, mode: u8) -> u16 {
        match mode & 7 {
            3 => {
                let d = self.imm8(bus);
                self.pair(2).wrapping_add(u16::from(d))
            }
            4 => self.pair(3).wrapping_add(u16::from(self.r[A])),
            5 => self.pair(3).wrapping_add(u16::from(self.r[B])),
            6 => self.pair(3).wrapping_add(self.ea),
            _ => {
                let d = self.imm8(bus);
                self.pair(3).wrapping_add(u16::from(d))
            }
        }
    }

    #[inline(always)]
    fn alu_a(&mut self, op: u8, y: u8) {
        let x = self.r[A];
        let res = self.alu8(op, x, y);
        if stores(op) {
            self.r[A] = res;
        }
    }

    /// A working register with an immediate: `ANIW` and `ORIW` write back.
    #[inline(always)]
    fn alu_wi(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        let addr = self.wa(bus);
        let y = self.imm8(bus);
        let x = self.rd(bus, addr);
        let res = self.alu8(op, x, y);
        if stores(op) {
            self.wr(bus, addr, res);
            19
        } else {
            13
        }
    }

    fn call(&mut self, bus: &mut impl Bus, to: u16) {
        self.push16(bus, self.pc);
        self.pc = to;
    }

    #[inline(always)]
    fn first(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        match op {
            0x00 => 4,
            0x01 => {
                let addr = self.wa(bus);
                self.r[A] = self.rd(bus, addr);
                10
            }
            0x63 => {
                let addr = self.wa(bus);
                self.wr(bus, addr, self.r[A]);
                10
            }
            0x02 => {
                self.sp = self.sp.wrapping_add(1);
                7
            }
            0x03 => {
                self.sp = self.sp.wrapping_sub(1);
                7
            }
            0x12 | 0x22 | 0x32 => {
                let rp = usize::from(op >> 4);
                self.set_pair(rp, self.pair(rp).wrapping_add(1));
                7
            }
            0x13 | 0x23 | 0x33 => {
                let rp = usize::from(op >> 4);
                self.set_pair(rp, self.pair(rp).wrapping_sub(1));
                7
            }
            0xA8 => {
                self.ea = self.ea.wrapping_add(1);
                7
            }
            0xA9 => {
                self.ea = self.ea.wrapping_sub(1);
                7
            }
            0x04 => {
                self.sp = self.imm16(bus);
                10
            }
            0x14 | 0x24 => {
                let val = self.imm16(bus);
                self.set_pair(usize::from(op >> 4), val);
                10
            }
            0x34 => {
                let val = self.imm16(bus);
                self.set_pair(3, val);
                self.psw |= psw::L0;
                10
            }
            0x44 => {
                self.ea = self.imm16(bus);
                10
            }
            0x05 | 0x15 | 0x25 | 0x35 | 0x45 | 0x55 | 0x65 | 0x75 => {
                // ANIW ORIW GTIW LTIW ONIW OFFIW NEIW EQIW
                self.alu_wi(bus, (op >> 4) * 2 + 1)
            }
            0x07 | 0x17 | 0x27 | 0x37 | 0x47 | 0x57 | 0x67 | 0x77 => {
                let y = self.imm8(bus);
                self.alu_a((op >> 4) * 2 + 1, y);
                7
            }
            0x16 | 0x26 | 0x36 | 0x46 | 0x56 | 0x66 | 0x76 => {
                let y = self.imm8(bus);
                self.alu_a((op >> 4) * 2, y);
                7
            }
            0x08 => {
                self.r[A] = (self.ea >> 8) as u8;
                4
            }
            0x09 => {
                self.r[A] = self.ea as u8;
                4
            }
            0x0A..=0x0F => {
                self.r[A] = self.r[usize::from(op & 7)];
                4
            }
            0x18 => {
                self.ea = self.ea & 0x00FF | u16::from(self.r[A]) << 8;
                4
            }
            0x19 => {
                self.ea = self.ea & 0xFF00 | u16::from(self.r[A]);
                4
            }
            0x1A..=0x1F => {
                self.r[usize::from(op & 7)] = self.r[A];
                4
            }
            0x10 => {
                self.swap_alt(V, A);
                std::mem::swap(&mut self.ea, &mut self.ea_alt);
                4
            }
            0x11 => {
                self.swap_alt(B, L);
                4
            }
            0x50 => {
                self.swap_alt(H, L);
                4
            }
            0x20 => {
                let addr = self.wa(bus);
                let val = self.rd(bus, addr);
                let res = self.inr(val);
                self.wr(bus, addr, res);
                16
            }
            0x30 => {
                let addr = self.wa(bus);
                let val = self.rd(bus, addr);
                let res = self.dcr(val);
                self.wr(bus, addr, res);
                16
            }
            0x21 => {
                self.pc = self.pair(1);
                4
            }
            0x29..=0x2F => {
                let addr = self.rpa(op, 1);
                self.r[A] = self.rd(bus, addr);
                7
            }
            0x39..=0x3F => {
                let addr = self.rpa(op, 1);
                self.wr(bus, addr, self.r[A]);
                7
            }
            0xAB..=0xAF => {
                let addr = self.rpa_index(bus, op);
                self.r[A] = self.rd(bus, addr);
                13
            }
            0xBB..=0xBF => {
                let addr = self.rpa_index(bus, op);
                self.wr(bus, addr, self.r[A]);
                13
            }
            0x31 => {
                // BLOCK copies one byte and repeats until `C` borrows.
                let from = self.rpa(5, 1);
                let to = self.rpa(4, 1);
                let val = self.rd(bus, from);
                self.wr(bus, to, val);
                self.r[C] = self.r[C].wrapping_sub(1);
                if self.r[C] != 0xFF {
                    self.pc = self.pc.wrapping_sub(1);
                }
                13
            }
            0x40 => {
                let to = self.imm16(bus);
                self.call(bus, to);
                16
            }
            0x78..=0x7F => {
                let lo = self.imm8(bus);
                self.call(bus, u16::from_be_bytes([op & 7 | 8, lo]));
                13
            }
            0x80..=0x9F => {
                let to = self.rd16(bus, 0x80 + u16::from(op & 31) * 2);
                self.call(bus, to);
                16
            }
            0x41..=0x43 => {
                let r = usize::from(op & 3);
                self.r[r] = self.inr(self.r[r]);
                4
            }
            0x51..=0x53 => {
                let r = usize::from(op & 3);
                self.r[r] = self.dcr(self.r[r]);
                4
            }
            0x48 => self.prefix_48(bus),
            0x49..=0x4B => {
                let val = self.imm8(bus);
                self.wr(bus, self.pair(usize::from(op & 3)), val);
                10
            }
            0x4C => {
                let sr = self.imm8(bus) & 0x3F;
                self.r[A] = self.read_sr(bus, sr);
                10
            }
            0x4D => {
                let sr = self.imm8(bus) & 0x3F;
                self.write_sr(bus, sr, self.r[A]);
                10
            }
            0x4E | 0x4F => {
                let d = self.imm8(bus);
                let hi = if op == 0x4F { 0xFF } else { 0 };
                self.pc = self.pc.wrapping_add(u16::from_be_bytes([hi, d]));
                10
            }
            0x54 => {
                self.pc = self.imm16(bus);
                10
            }
            0x58..=0x5F => {
                let addr = self.wa(bus);
                let val = self.rd(bus, addr);
                self.skip_if(val >> (op & 7) & 1 != 0);
                10
            }
            0x60 => {
                let op2 = self.imm8(bus);
                let r = usize::from(op2 & 7);
                let alu = op2 >> 3 & 15;
                if op2 & 0x80 != 0 {
                    self.alu_a(alu, self.r[r]);
                } else {
                    let res = self.alu8(alu, self.r[r], self.r[A]);
                    if stores(alu) {
                        self.r[r] = res;
                    }
                }
                8
            }
            0x61 => {
                self.r[A] = self.daa(self.r[A]);
                4
            }
            0x62 => {
                self.pc = self.pop16(bus);
                self.psw = self.pop8(bus);
                13
            }
            0x64 => {
                let op2 = self.imm8(bus);
                let y = self.imm8(bus);
                let sr = op2 & 7 | op2 >> 4 & 8;
                let alu = op2 >> 3 & 15;
                if alu == 0 {
                    self.write_sr(bus, sr, y);
                    return 14;
                }
                let x = self.read_sr(bus, sr);
                let res = self.alu8(alu, x, y);
                if stores(alu) {
                    self.write_sr(bus, sr, res);
                    20
                } else {
                    14
                }
            }
            0x68 | 0x6A..=0x6E => {
                self.r[usize::from(op & 7)] = self.imm8(bus);
                7
            }
            0x69 => {
                self.r[A] = self.imm8(bus);
                self.psw |= psw::L1;
                7
            }
            0x6F => {
                self.r[L] = self.imm8(bus);
                self.psw |= psw::L0;
                7
            }
            0x70 => self.prefix_70(bus),
            0x71 => {
                let addr = self.wa(bus);
                let val = self.imm8(bus);
                self.wr(bus, addr, val);
                13
            }
            0x72 => {
                let ie = self.ie;
                self.enter(bus, 0x0060);
                self.ie = ie;
                16
            }
            0x74 => self.prefix_74(bus),
            0xA0..=0xA3 => {
                let val = self.pop16(bus);
                self.set_pair(usize::from(op & 3), val);
                10
            }
            0xA4 => {
                self.ea = self.pop16(bus);
                10
            }
            0xA5..=0xA7 => {
                self.ea = self.pair(usize::from(op & 3));
                4
            }
            0xB0..=0xB3 => {
                self.push16(bus, self.pair(usize::from(op & 3)));
                13
            }
            0xB4 => {
                self.push16(bus, self.ea);
                13
            }
            0xB5..=0xB7 => {
                self.set_pair(usize::from(op & 3), self.ea);
                4
            }
            0xAA => {
                self.ie = true;
                self.ei_shadow = true;
                self.refresh();
                4
            }
            0xBA => {
                self.ie = false;
                self.refresh();
                4
            }
            0xB8 => {
                self.pc = self.pop16(bus);
                10
            }
            0xB9 => {
                self.pc = self.pop16(bus);
                self.psw |= psw::SK;
                10
            }
            0xC0..=0xFF => {
                let d = ((op << 2) as i8 >> 2) as u16;
                self.pc = self.pc.wrapping_add(d);
                10
            }
            // Not assigned.
            0x06 | 0x28 | 0x38 | 0x73 => 4,
        }
    }

    fn swap_alt(&mut self, first: usize, last: usize) {
        self.r[first..=last].swap_with_slice(&mut self.r_alt[first..=last]);
    }

    /// The register that a shift, `MUL` or `DIV` names in its low two bits: `A`, `B` or `C`.
    fn r2(op: u8) -> usize {
        usize::from(op & 3)
    }

    #[inline(never)]
    fn prefix_48(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.imm8(bus);
        match op {
            0x01..=0x03 | 0x21..=0x23 | 0x31..=0x33 | 0x05..=0x07 | 0x25..=0x27 | 0x35..=0x37 => {
                let r = Self::r2(op);
                let fill = op & 0x30 == 0x30 && self.cy();
                self.r[r] = self.shift8(self.r[r], op & 4 != 0, fill);
                if op < 0x10 {
                    self.skip_if(self.cy());
                }
                8
            }
            0xA0 | 0xA4 | 0xB0 | 0xB4 => {
                let fill = op & 0x10 != 0 && self.cy();
                self.ea = self.shift16(self.ea, op & 4 != 0, fill);
                8
            }
            0x0A..=0x0C | 0x1A..=0x1C => {
                let bit = match op & 7 {
                    2 => psw::CY,
                    3 => psw::HC,
                    _ => psw::Z,
                };
                self.skip_if((self.psw & bit != 0) == (op & 0x10 == 0));
                8
            }
            0x28 => {
                self.pc = self.ea;
                8
            }
            0x29 => {
                self.call(bus, self.pair(1));
                17
            }
            0x2A | 0x2B => {
                self.set_cy(op & 1 != 0);
                8
            }
            0x2D..=0x2F => {
                self.ea = u16::from(self.r[A]) * u16::from(self.r[Self::r2(op)]);
                32
            }
            0x3D..=0x3F => {
                let r = Self::r2(op);
                let by = u16::from(self.r[r]);
                if by == 0 {
                    self.r[r] = self.ea as u8;
                    self.ea = 0xFFFF;
                } else {
                    self.r[r] = (self.ea % by) as u8;
                    self.ea /= by;
                }
                59
            }
            0x38 | 0x39 => {
                // Digits turn through `A`'s low one.
                let addr = self.pair(3);
                let (m, a) = (self.rd(bus, addr), self.r[A]);
                let (m, digit) = if op == 0x38 {
                    (m << 4 | a & 15, m >> 4)
                } else {
                    (m >> 4 | a << 4, m & 15)
                };
                self.wr(bus, addr, m);
                self.r[A] = a & 0xF0 | digit;
                17
            }
            0x3A => {
                self.r[A] = self.r[A].wrapping_neg();
                8
            }
            0x3B | 0xBB => {
                self.halted = true;
                self.refresh();
                12
            }
            0x40..=0x7F => {
                let set = self.test_flag(bus, op & 0x1F);
                self.skip_if(set == (op & 0x20 == 0));
                8
            }
            0x82..=0x85 => {
                let addr = self.rpa(op, 2);
                self.ea = self.rd16(bus, addr);
                14
            }
            0x92..=0x95 => {
                let addr = self.rpa(op, 2);
                self.wr16(bus, addr, self.ea);
                14
            }
            0x8B..=0x8F => {
                let addr = self.rpa_index(bus, op);
                self.ea = self.rd16(bus, addr);
                20
            }
            0x9B..=0x9F => {
                let addr = self.rpa_index(bus, op);
                self.wr16(bus, addr, self.ea);
                20
            }
            0xA8 => {
                // TABLE: the word `A` bytes past the one-byte instruction that follows.
                let addr = self.pc.wrapping_add(1).wrapping_add(u16::from(self.r[A]));
                let val = self.rd16(bus, addr);
                self.set_pair(1, val);
                17
            }
            0xC0 | 0xC1 => {
                self.ea = self.read_ecnt(bus, op & 1 != 0);
                14
            }
            0xD2 | 0xD3 => {
                self.write_etm(bus, usize::from(op & 1), self.ea);
                14
            }
            _ => 8,
        }
    }

    #[inline(never)]
    fn prefix_70(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.imm8(bus);
        match op {
            0x0E | 0x1E | 0x2E | 0x3E => {
                let addr = self.imm16(bus);
                let val = if op < 0x10 { self.sp } else { self.pair(usize::from(op >> 4)) };
                self.wr16(bus, addr, val);
                20
            }
            0x0F | 0x1F | 0x2F | 0x3F => {
                let addr = self.imm16(bus);
                let val = self.rd16(bus, addr);
                if op < 0x10 {
                    self.sp = val;
                } else {
                    self.set_pair(usize::from(op >> 4), val);
                }
                20
            }
            0x41..=0x43 => {
                self.ea = self.alu16(0x8, self.ea, u16::from(self.r[Self::r2(op)]));
                11
            }
            0x61..=0x63 => {
                self.ea = self.alu16(0xC, self.ea, u16::from(self.r[Self::r2(op)]));
                11
            }
            0x68..=0x6F => {
                let addr = self.imm16(bus);
                self.r[usize::from(op & 7)] = self.rd(bus, addr);
                17
            }
            0x78..=0x7F => {
                let addr = self.imm16(bus);
                self.wr(bus, addr, self.r[usize::from(op & 7)]);
                17
            }
            0x88..=0xFF if op & 7 != 0 => {
                let addr = self.rpa(op, 1);
                let y = self.rd(bus, addr);
                self.alu_a(op >> 3 & 15, y);
                11
            }
            _ => 8,
        }
    }

    #[inline(never)]
    fn prefix_74(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.imm8(bus);
        let alu = op >> 3 & 15;
        if op < 0x80 {
            let y = self.imm8(bus);
            let r = usize::from(op & 7);
            let res = self.alu8(alu, self.r[r], y);
            if stores(alu) {
                self.r[r] = res;
            }
            return 11;
        }
        match op & 7 {
            0 => {
                let addr = self.wa(bus);
                let y = self.rd(bus, addr);
                self.alu_a(alu, y);
                14
            }
            5..=7 => {
                let res = self.alu16(alu, self.ea, self.pair(usize::from(op & 3)));
                if stores(alu) {
                    self.ea = res;
                }
                11
            }
            _ => 8,
        }
    }
}
