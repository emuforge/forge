//! Konami `052001` ("Konami-2") custom 6809-derived CPU instruction decoder and executor.

use crate::{Bus, Cpu, Ea, cc, vector};

impl Cpu {
    /// Execute one Konami `052001` instruction (starting from an opcode fetch through
    /// [`Bus::fetch_opcode`]).
    #[allow(clippy::too_many_lines)]
    pub(crate) fn step_konami(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.fetch_opcode8(bus);
        match op {
            // $00..$07: Reserved / NOP
            0x00..=0x07 => {
                bus.idle(1);
                2
            }

            // LEA ($08..$0B)
            0x08 => {
                let ea = self.ea_konami_indexed(bus);
                self.x = ea.addr;
                self.cc = (self.cc & !cc::Z) | if self.x == 0 { cc::Z } else { 0 };
                bus.idle(2);
                4 + ea.cycles
            }
            0x09 => {
                let ea = self.ea_konami_indexed(bus);
                self.y = ea.addr;
                self.cc = (self.cc & !cc::Z) | if self.y == 0 { cc::Z } else { 0 };
                bus.idle(2);
                4 + ea.cycles
            }
            0x0A => {
                let ea = self.ea_konami_indexed(bus);
                self.u = ea.addr;
                bus.idle(2);
                4 + ea.cycles
            }
            0x0B => {
                let ea = self.ea_konami_indexed(bus);
                self.s = ea.addr;
                self.nmi_armed = true;
                bus.idle(2);
                4 + ea.cycles
            }

            // Stack push/pull ($0C..$0F)
            0x0C => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_pshs(bus, mask);
                bus.idle(3);
                5 + bytes
            }
            0x0D => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_pshu(bus, mask);
                bus.idle(3);
                5 + bytes
            }
            0x0E => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_puls(bus, mask);
                bus.idle(3);
                5 + bytes
            }
            0x0F => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_pulu(bus, mask);
                bus.idle(3);
                5 + bytes
            }

            // 8-bit A/B loads and ALU ($10..$37)
            0x10 => {
                let v = self.fetch8(bus);
                self.a = v;
                self.set_nz8(v);
                2
            }
            0x11 => {
                let v = self.fetch8(bus);
                self.b = v;
                self.set_nz8(v);
                2
            }
            0x12 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.a = v;
                self.set_nz8(v);
                3 + ea.cycles
            }
            0x13 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.b = v;
                self.set_nz8(v);
                3 + ea.cycles
            }
            0x14 => {
                let v = self.fetch8(bus);
                self.a = self.alu_add8(self.a, v, 0);
                2
            }
            0x15 => {
                let v = self.fetch8(bus);
                self.b = self.alu_add8(self.b, v, 0);
                2
            }
            0x16 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.a = self.alu_add8(self.a, v, 0);
                3 + ea.cycles
            }
            0x17 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.b = self.alu_add8(self.b, v, 0);
                3 + ea.cycles
            }
            0x18 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_add8(self.a, v, c);
                2
            }
            0x19 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_add8(self.b, v, c);
                2
            }
            0x1A => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_add8(self.a, v, c);
                3 + ea.cycles
            }
            0x1B => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_add8(self.b, v, c);
                3 + ea.cycles
            }
            0x1C => {
                let v = self.fetch8(bus);
                self.a = self.alu_sub8(self.a, v, 0);
                2
            }
            0x1D => {
                let v = self.fetch8(bus);
                self.b = self.alu_sub8(self.b, v, 0);
                2
            }
            0x1E => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.a = self.alu_sub8(self.a, v, 0);
                3 + ea.cycles
            }
            0x1F => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.b = self.alu_sub8(self.b, v, 0);
                3 + ea.cycles
            }
            0x20 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_sub8(self.a, v, c);
                2
            }
            0x21 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_sub8(self.b, v, c);
                2
            }
            0x22 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_sub8(self.a, v, c);
                3 + ea.cycles
            }
            0x23 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_sub8(self.b, v, c);
                3 + ea.cycles
            }
            0x24 => {
                let v = self.fetch8(bus);
                self.a &= v;
                self.set_nz8(self.a);
                2
            }
            0x25 => {
                let v = self.fetch8(bus);
                self.b &= v;
                self.set_nz8(self.b);
                2
            }
            0x26 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.a &= v;
                self.set_nz8(self.a);
                3 + ea.cycles
            }
            0x27 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.b &= v;
                self.set_nz8(self.b);
                3 + ea.cycles
            }
            0x28 => {
                let v = self.fetch8(bus);
                self.set_nz8(self.a & v);
                2
            }
            0x29 => {
                let v = self.fetch8(bus);
                self.set_nz8(self.b & v);
                2
            }
            0x2A => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.set_nz8(self.a & v);
                3 + ea.cycles
            }
            0x2B => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.set_nz8(self.b & v);
                3 + ea.cycles
            }
            0x2C => {
                let v = self.fetch8(bus);
                self.a ^= v;
                self.set_nz8(self.a);
                2
            }
            0x2D => {
                let v = self.fetch8(bus);
                self.b ^= v;
                self.set_nz8(self.b);
                2
            }
            0x2E => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.a ^= v;
                self.set_nz8(self.a);
                3 + ea.cycles
            }
            0x2F => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.b ^= v;
                self.set_nz8(self.b);
                3 + ea.cycles
            }
            0x30 => {
                let v = self.fetch8(bus);
                self.a |= v;
                self.set_nz8(self.a);
                2
            }
            0x31 => {
                let v = self.fetch8(bus);
                self.b |= v;
                self.set_nz8(self.b);
                2
            }
            0x32 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.a |= v;
                self.set_nz8(self.a);
                3 + ea.cycles
            }
            0x33 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.b |= v;
                self.set_nz8(self.b);
                3 + ea.cycles
            }
            0x34 => {
                let v = self.fetch8(bus);
                let _ = self.alu_sub8(self.a, v, 0);
                2
            }
            0x35 => {
                let v = self.fetch8(bus);
                let _ = self.alu_sub8(self.b, v, 0);
                2
            }
            0x36 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let _ = self.alu_sub8(self.a, v, 0);
                3 + ea.cycles
            }
            0x37 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let _ = self.alu_sub8(self.b, v, 0);
                3 + ea.cycles
            }

            // SETLINE, STA, STB, ANDCC, ORCC, EXG, TFR ($38..$3F)
            0x38 => {
                // SETLINE #imm
                let v = self.fetch8(bus);
                bus.set_line(v);
                2
            }
            0x39 => {
                // SETLINE idx
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                bus.set_line(v);
                3 + ea.cycles
            }
            0x3A => {
                let ea = self.ea_konami_indexed(bus);
                self.set_nz8(self.a);
                bus.write(ea.addr, self.a);
                3 + ea.cycles
            }
            0x3B => {
                let ea = self.ea_konami_indexed(bus);
                self.set_nz8(self.b);
                bus.write(ea.addr, self.b);
                3 + ea.cycles
            }
            0x3C => {
                let imm = self.fetch8(bus);
                self.cc &= imm;
                bus.idle(1);
                3
            }
            0x3D => {
                let imm = self.fetch8(bus);
                self.cc |= imm;
                bus.idle(1);
                3
            }
            0x3E => {
                let post = self.fetch8(bus);
                self.exec_konami_exg(post);
                bus.idle(4);
                6
            }
            0x3F => {
                let post = self.fetch8(bus);
                self.exec_konami_tfr(post);
                bus.idle(3);
                5
            }

            // 16-bit loads, compares, add/sub, stores ($40..$5C)
            0x40 => {
                let v = self.fetch16(bus);
                self.set_d(v);
                self.set_nz16(v);
                3
            }
            0x41 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.set_d(v);
                self.set_nz16(v);
                4 + ea.cycles
            }
            0x42 => {
                let v = self.fetch16(bus);
                self.x = v;
                self.set_nz16(v);
                3
            }
            0x43 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.x = v;
                self.set_nz16(v);
                4 + ea.cycles
            }
            0x44 => {
                let v = self.fetch16(bus);
                self.y = v;
                self.set_nz16(v);
                3
            }
            0x45 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.y = v;
                self.set_nz16(v);
                4 + ea.cycles
            }
            0x46 => {
                let v = self.fetch16(bus);
                self.u = v;
                self.set_nz16(v);
                3
            }
            0x47 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.u = v;
                self.set_nz16(v);
                4 + ea.cycles
            }
            0x48 => {
                let v = self.fetch16(bus);
                self.s = v;
                self.nmi_armed = true;
                self.set_nz16(v);
                3
            }
            0x49 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.s = v;
                self.nmi_armed = true;
                self.set_nz16(v);
                4 + ea.cycles
            }
            0x4A => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.d(), v, 0);
                bus.idle(1);
                4
            }
            0x4B => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let _ = self.alu_sub16(self.d(), v, 0);
                bus.idle(1);
                5 + ea.cycles
            }
            0x4C => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.x, v, 0);
                bus.idle(1);
                4
            }
            0x4D => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let _ = self.alu_sub16(self.x, v, 0);
                bus.idle(1);
                5 + ea.cycles
            }
            0x4E => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.y, v, 0);
                bus.idle(1);
                4
            }
            0x4F => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let _ = self.alu_sub16(self.y, v, 0);
                bus.idle(1);
                5 + ea.cycles
            }
            0x50 => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.u, v, 0);
                bus.idle(1);
                4
            }
            0x51 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let _ = self.alu_sub16(self.u, v, 0);
                bus.idle(1);
                5 + ea.cycles
            }
            0x52 => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.s, v, 0);
                bus.idle(1);
                4
            }
            0x53 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let _ = self.alu_sub16(self.s, v, 0);
                bus.idle(1);
                5 + ea.cycles
            }
            0x54 => {
                let v = self.fetch16(bus);
                let r = self.alu_add16(self.d(), v, 0);
                self.set_d(r);
                bus.idle(1);
                4
            }
            0x55 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_add16(self.d(), v, 0);
                self.set_d(r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x56 => {
                let v = self.fetch16(bus);
                let r = self.alu_sub16(self.d(), v, 0);
                self.set_d(r);
                bus.idle(1);
                4
            }
            0x57 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_sub16(self.d(), v, 0);
                self.set_d(r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x58 => {
                let ea = self.ea_konami_indexed(bus);
                let d = self.d();
                self.set_nz16(d);
                Self::write16(bus, ea.addr, d);
                4 + ea.cycles
            }
            0x59 => {
                let ea = self.ea_konami_indexed(bus);
                self.set_nz16(self.x);
                Self::write16(bus, ea.addr, self.x);
                4 + ea.cycles
            }
            0x5A => {
                let ea = self.ea_konami_indexed(bus);
                self.set_nz16(self.y);
                Self::write16(bus, ea.addr, self.y);
                4 + ea.cycles
            }
            0x5B => {
                let ea = self.ea_konami_indexed(bus);
                self.set_nz16(self.u);
                Self::write16(bus, ea.addr, self.u);
                4 + ea.cycles
            }
            0x5C => {
                let ea = self.ea_konami_indexed(bus);
                self.set_nz16(self.s);
                Self::write16(bus, ea.addr, self.s);
                4 + ea.cycles
            }
            0x5D..=0x5F => {
                bus.idle(1);
                2
            }

            // Branches ($60..$7F):
            // $60..$67: short even conditions (BRA, BHI, BCC, BNE, BVC, BPL, BGE, BGT)
            // $68..$6F: long even conditions
            // $70..$77: short odd conditions (BRN, BLS, BCS, BEQ, BVS, BMI, BLT, BLE)
            // $78..$7F: long odd conditions
            0x60..=0x67 => {
                let cond = (op & 0x07) << 1;
                let off = i16::from(self.fetch8(bus) as i8);
                if self.eval_branch(cond) {
                    self.pc = self.pc.wrapping_add_signed(off);
                }
                bus.idle(1);
                3
            }
            0x68..=0x6F => {
                let cond = (op & 0x07) << 1;
                let off = self.fetch16(bus);
                if self.eval_branch(cond) {
                    self.pc = self.pc.wrapping_add(off);
                    bus.idle(2);
                    5
                } else {
                    bus.idle(1);
                    4
                }
            }
            0x70..=0x77 => {
                let cond = ((op & 0x07) << 1) | 1;
                let off = i16::from(self.fetch8(bus) as i8);
                if self.eval_branch(cond) {
                    self.pc = self.pc.wrapping_add_signed(off);
                }
                bus.idle(1);
                3
            }
            0x78..=0x7F => {
                let cond = ((op & 0x07) << 1) | 1;
                let off = self.fetch16(bus);
                if self.eval_branch(cond) {
                    self.pc = self.pc.wrapping_add(off);
                    bus.idle(2);
                    5
                } else {
                    bus.idle(1);
                    4
                }
            }

            // 8-bit unary & shifts, RTS, RTI ($80..$A2)
            0x80 => {
                self.a = self.alu_clr8();
                bus.idle(1);
                2
            }
            0x81 => {
                self.b = self.alu_clr8();
                bus.idle(1);
                2
            }
            0x82 => {
                let ea = self.ea_konami_indexed(bus);
                let _ = bus.read(ea.addr);
                let r = self.alu_clr8();
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x83 => {
                self.a = self.alu_com8(self.a);
                bus.idle(1);
                2
            }
            0x84 => {
                self.b = self.alu_com8(self.b);
                bus.idle(1);
                2
            }
            0x85 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_com8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x86 => {
                self.a = self.alu_neg8(self.a);
                bus.idle(1);
                2
            }
            0x87 => {
                self.b = self.alu_neg8(self.b);
                bus.idle(1);
                2
            }
            0x88 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_neg8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x89 => {
                self.a = self.alu_inc8(self.a);
                bus.idle(1);
                2
            }
            0x8A => {
                self.b = self.alu_inc8(self.b);
                bus.idle(1);
                2
            }
            0x8B => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_inc8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x8C => {
                self.a = self.alu_dec8(self.a);
                bus.idle(1);
                2
            }
            0x8D => {
                self.b = self.alu_dec8(self.b);
                bus.idle(1);
                2
            }
            0x8E => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_dec8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x8F => {
                // RTS
                self.pc = self.pull_s16(bus);
                bus.idle(2);
                5
            }
            0x90 => {
                self.set_nz8(self.a);
                bus.idle(1);
                2
            }
            0x91 => {
                self.set_nz8(self.b);
                bus.idle(1);
                2
            }
            0x92 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                self.set_nz8(v);
                bus.idle(1);
                4 + ea.cycles
            }
            0x93 => {
                self.a = self.alu_lsr8(self.a);
                bus.idle(1);
                2
            }
            0x94 => {
                self.b = self.alu_lsr8(self.b);
                bus.idle(1);
                2
            }
            0x95 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_lsr8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x96 => {
                self.a = self.alu_ror8(self.a);
                bus.idle(1);
                2
            }
            0x97 => {
                self.b = self.alu_ror8(self.b);
                bus.idle(1);
                2
            }
            0x98 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_ror8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x99 => {
                self.a = self.alu_asr8(self.a);
                bus.idle(1);
                2
            }
            0x9A => {
                self.b = self.alu_asr8(self.b);
                bus.idle(1);
                2
            }
            0x9B => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_asr8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x9C => {
                self.a = self.alu_asl8(self.a);
                bus.idle(1);
                2
            }
            0x9D => {
                self.b = self.alu_asl8(self.b);
                bus.idle(1);
                2
            }
            0x9E => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_asl8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0x9F => {
                // RTI
                self.exec_rti(bus)
            }
            0xA0 => {
                self.a = self.alu_rol8(self.a);
                bus.idle(1);
                2
            }
            0xA1 => {
                self.b = self.alu_rol8(self.b);
                bus.idle(1);
                2
            }
            0xA2 => {
                let ea = self.ea_konami_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_rol8(v);
                bus.write(ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }

            // 16-bit memory shifts ($A3..$A7)
            0xA3 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_lsr16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xA4 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_ror16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xA5 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_asr16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xA6 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_asl16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xA7 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_rol16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }

            // Jumps, calls, loop instructions, arithmetic & block ops ($A8..$D4)
            0xA8 => {
                // JMP idx
                let ea = self.ea_konami_indexed(bus);
                self.pc = ea.addr;
                bus.idle(1);
                3 + ea.cycles
            }
            0xA9 => {
                // JSR idx
                let ea = self.ea_konami_indexed(bus);
                self.push_s16(bus, self.pc);
                self.pc = ea.addr;
                bus.idle(2);
                6 + ea.cycles
            }
            0xAA => {
                // BSR rel8
                let off = i16::from(self.fetch8(bus) as i8);
                self.push_s16(bus, self.pc);
                self.pc = self.pc.wrapping_add_signed(off);
                bus.idle(2);
                6
            }
            0xAB => {
                // LBSR rel16
                let off = self.fetch16(bus);
                self.push_s16(bus, self.pc);
                self.pc = self.pc.wrapping_add(off);
                bus.idle(3);
                8
            }
            0xAC => {
                // DECBJNZ rel8
                let off = i16::from(self.fetch8(bus) as i8);
                self.b = self.alu_dec8(self.b);
                if self.b != 0 {
                    self.pc = self.pc.wrapping_add_signed(off);
                }
                bus.idle(1);
                3
            }
            0xAD => {
                // DECXJNZ rel8
                let off = i16::from(self.fetch8(bus) as i8);
                self.x = self.alu_dec16(self.x);
                if self.x != 0 {
                    self.pc = self.pc.wrapping_add_signed(off);
                }
                bus.idle(2);
                4
            }
            0xAE => {
                // NOP
                bus.idle(1);
                2
            }
            0xAF => {
                // ABX
                self.x = self.x.wrapping_add(u16::from(self.b));
                bus.idle(2);
                3
            }
            0xB0 => {
                // DAA
                self.alu_daa();
                bus.idle(1);
                2
            }
            0xB1 => {
                // SEX
                self.a = if (self.b & 0x80) != 0 { 0xFF } else { 0x00 };
                self.cc &= !(cc::N | cc::Z);
                if (self.a & 0x80) != 0 {
                    self.cc |= cc::N;
                }
                if self.d() == 0 {
                    self.cc |= cc::Z;
                }
                bus.idle(1);
                2
            }
            0xB2 => {
                // MUL
                self.alu_mul();
                bus.idle(10);
                11
            }
            0xB3 => {
                // LMUL: unsigned X * Y -> X (hi), Y (lo)
                self.alu_konami_lmul();
                bus.idle(22);
                23
            }
            0xB4 => {
                // DIVX: unsigned X / B -> X (quotient), B (remainder)
                self.alu_konami_divx();
                bus.idle(18);
                19
            }
            0xB5 => {
                // BMOVE: copy U bytes from [Y++] to [X++]
                let mut cycles: u32 = 2;
                bus.idle(1);
                while self.u != 0 {
                    let v = bus.read(self.y);
                    bus.write(self.x, v);
                    self.y = self.y.wrapping_add(1);
                    self.x = self.x.wrapping_add(1);
                    self.u = self.u.wrapping_sub(1);
                    bus.idle(1);
                    cycles += 3;
                    if self.u != 0 && self.has_pending_interrupt() {
                        self.pc = self.pc.wrapping_sub(1);
                        break;
                    }
                }
                cycles
            }
            0xB6 => {
                // MOVE: copy 1 byte from [Y++] to [X++], U -= 1
                let v = bus.read(self.y);
                bus.write(self.x, v);
                self.y = self.y.wrapping_add(1);
                self.x = self.x.wrapping_add(1);
                self.u = self.u.wrapping_sub(1);
                bus.idle(1);
                4
            }

            // Multi-bit 16-bit D shifts/rotates ($B7..$C0)
            0xB7 => {
                let n = self.fetch8(bus);
                let c = self.exec_konami_shift_d(bus, 0, n);
                2 + c
            }
            0xB8 => {
                let ea = self.ea_konami_indexed(bus);
                let n = bus.read(ea.addr);
                let c = self.exec_konami_shift_d(bus, 0, n);
                3 + ea.cycles + c
            }
            0xB9 => {
                let n = self.fetch8(bus);
                let c = self.exec_konami_shift_d(bus, 1, n);
                2 + c
            }
            0xBA => {
                let ea = self.ea_konami_indexed(bus);
                let n = bus.read(ea.addr);
                let c = self.exec_konami_shift_d(bus, 1, n);
                3 + ea.cycles + c
            }
            0xBB => {
                let n = self.fetch8(bus);
                let c = self.exec_konami_shift_d(bus, 2, n);
                2 + c
            }
            0xBC => {
                let ea = self.ea_konami_indexed(bus);
                let n = bus.read(ea.addr);
                let c = self.exec_konami_shift_d(bus, 2, n);
                3 + ea.cycles + c
            }
            0xBD => {
                let n = self.fetch8(bus);
                let c = self.exec_konami_shift_d(bus, 3, n);
                2 + c
            }
            0xBE => {
                let ea = self.ea_konami_indexed(bus);
                let n = bus.read(ea.addr);
                let c = self.exec_konami_shift_d(bus, 3, n);
                3 + ea.cycles + c
            }
            0xBF => {
                let n = self.fetch8(bus);
                let c = self.exec_konami_shift_d(bus, 4, n);
                2 + c
            }
            0xC0 => {
                let ea = self.ea_konami_indexed(bus);
                let n = bus.read(ea.addr);
                let c = self.exec_konami_shift_d(bus, 4, n);
                3 + ea.cycles + c
            }

            // 16-bit D and memory unary ops ($C1..$CA)
            0xC1 => {
                let r = self.alu_clr16();
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC2 => {
                let ea = self.ea_konami_indexed(bus);
                let r = self.alu_clr16();
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0xC3 => {
                let r = self.alu_neg16(self.d());
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC4 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_neg16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xC5 => {
                let r = self.alu_inc16(self.d());
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC6 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_inc16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xC7 => {
                let r = self.alu_dec16(self.d());
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC8 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_dec16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xC9 => {
                self.set_nz16(self.d());
                bus.idle(1);
                2
            }
            0xCA => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.set_nz16(v);
                bus.idle(1);
                5 + ea.cycles
            }

            // Absolute value ($CB..$CD)
            0xCB => {
                // ABSA
                if (self.a & 0x80) != 0 {
                    self.a = self.alu_neg8(self.a);
                } else {
                    self.set_nz8(self.a);
                }
                bus.idle(1);
                2
            }
            0xCC => {
                // ABSB
                if (self.b & 0x80) != 0 {
                    self.b = self.alu_neg8(self.b);
                } else {
                    self.set_nz8(self.b);
                }
                bus.idle(1);
                2
            }
            0xCD => {
                // ABSD
                let d = self.d();
                if (d & 0x8000) != 0 {
                    let r = self.alu_neg16(d);
                    self.set_d(r);
                } else {
                    self.set_nz16(d);
                }
                bus.idle(1);
                2
            }

            // Block fills ($CE..$CF)
            0xCE => {
                // BSET: fill U bytes at [X++] with A
                let mut cycles: u32 = 2;
                bus.idle(1);
                while self.u != 0 {
                    bus.write(self.x, self.a);
                    self.x = self.x.wrapping_add(1);
                    self.u = self.u.wrapping_sub(1);
                    bus.idle(1);
                    cycles += 2;
                    if self.u != 0 && self.has_pending_interrupt() {
                        self.pc = self.pc.wrapping_sub(1);
                        break;
                    }
                }
                cycles
            }
            0xCF => {
                // BSET2: fill U words at [X+=2] with D
                let mut cycles: u32 = 2;
                let d = self.d();
                bus.idle(1);
                while self.u != 0 {
                    Self::write16(bus, self.x, d);
                    self.x = self.x.wrapping_add(2);
                    self.u = self.u.wrapping_sub(1);
                    bus.idle(1);
                    cycles += 3;
                    if self.u != 0 && self.has_pending_interrupt() {
                        self.pc = self.pc.wrapping_sub(1);
                        break;
                    }
                }
                cycles
            }

            // Interrupts & wait ($D0..$D4)
            0xD0 => self.service_interrupt(bus, vector::SWI, true, cc::I | cc::F),
            0xD1 => self.service_interrupt(bus, vector::SWI2, true, 0),
            0xD2 => self.service_interrupt(bus, vector::SWI3, true, 0),
            0xD3 => {
                let imm = self.fetch8(bus);
                self.cc &= imm;
                self.push_entire(bus);
                self.cwai = true;
                bus.idle(6);
                20
            }
            0xD4 => {
                self.sync = true;
                bus.idle(1);
                2
            }

            // Reserved ($D5..$FF)
            _ => {
                bus.idle(1);
                2
            }
        }
    }

    fn exec_konami_shift_d(&mut self, bus: &mut impl Bus, kind: u8, count: u8) -> u32 {
        let mut d = self.d();
        let steps = count & 0x1F;
        for _ in 0..steps {
            d = match kind {
                0 => self.alu_lsr16(d),
                1 => self.alu_ror16(d),
                2 => self.alu_asr16(d),
                3 => self.alu_asl16(d),
                _ => self.alu_rol16(d),
            };
        }
        self.set_d(d);
        let extra = u32::from(steps).max(1);
        bus.idle(extra);
        extra
    }

    /// Decode a Konami `052001` indexed addressing postbyte.
    ///
    /// Bit 7 (`0x80`): indirect (`[...]`).
    /// Bits 6..5: register selector (`0 = X`, `1 = Y`, `2 = U`, `3 = S`).
    /// Bit 3 (`0x08`) = 1: register-indexed (`0=,R`, `1=,R+`, `2=,R++`, `3=,-R`, `4=,--R`,
    ///   `5=n8,R`, `6=n16,R`, `7=A,R`).
    /// Bit 3 (`0x08`) = 0: accumulator/PC/direct/extended (`0=B,R`, `1=D,R`, `2=n8,PC`,
    ///   `3=n16,PC`, `4=<dp`, `5=>ext`, `6=X,R`, `7=Y,R`).
    fn ea_konami_indexed(&mut self, bus: &mut impl Bus) -> Ea {
        let post = self.fetch8(bus);
        let indirect = (post & 0x80) != 0;
        let rr = (post >> 5) & 3;
        let (mut addr, mut extra) = if (post & 0x08) != 0 {
            match post & 0x07 {
                0 => (self.get_idx_reg(rr), 0),
                1 => {
                    let base = self.get_idx_reg(rr);
                    self.set_idx_reg(rr, base.wrapping_add(1));
                    bus.idle(1);
                    (base, 1)
                }
                2 => {
                    let base = self.get_idx_reg(rr);
                    self.set_idx_reg(rr, base.wrapping_add(2));
                    bus.idle(2);
                    (base, 2)
                }
                3 => {
                    let base = self.get_idx_reg(rr).wrapping_sub(1);
                    self.set_idx_reg(rr, base);
                    bus.idle(1);
                    (base, 1)
                }
                4 => {
                    let base = self.get_idx_reg(rr).wrapping_sub(2);
                    self.set_idx_reg(rr, base);
                    bus.idle(2);
                    (base, 2)
                }
                5 => {
                    let off = i16::from(self.fetch8(bus) as i8);
                    (self.get_idx_reg(rr).wrapping_add_signed(off), 1)
                }
                6 => {
                    let off = self.fetch16(bus);
                    bus.idle(1);
                    (self.get_idx_reg(rr).wrapping_add(off), 3)
                }
                _ => {
                    let off = i16::from(self.a as i8);
                    bus.idle(1);
                    (self.get_idx_reg(rr).wrapping_add_signed(off), 1)
                }
            }
        } else {
            match post & 0x07 {
                0 => {
                    let off = i16::from(self.b as i8);
                    bus.idle(1);
                    (self.get_idx_reg(rr).wrapping_add_signed(off), 1)
                }
                1 => {
                    let off = self.d();
                    bus.idle(2);
                    (self.get_idx_reg(rr).wrapping_add(off), 2)
                }
                2 => {
                    let off = i16::from(self.fetch8(bus) as i8);
                    (self.pc.wrapping_add_signed(off), 1)
                }
                3 => {
                    let off = self.fetch16(bus);
                    bus.idle(1);
                    (self.pc.wrapping_add(off), 3)
                }
                4 => {
                    let a = self.ea_direct(bus);
                    (a, 1)
                }
                5 => {
                    let a = self.ea_extended(bus);
                    (a, 2)
                }
                6 => {
                    let off = self.x;
                    bus.idle(1);
                    (self.get_idx_reg(rr).wrapping_add(off), 1)
                }
                _ => {
                    let off = self.y;
                    bus.idle(1);
                    (self.get_idx_reg(rr).wrapping_add(off), 1)
                }
            }
        };

        if indirect {
            addr = Self::read16(bus, addr);
            bus.idle(1);
            extra += 3;
        }
        Ea { addr, cycles: extra }
    }

    fn konami_read_reg(&self, code: u8) -> u16 {
        match code & 0x0F {
            0 => u16::from(self.a),
            1 => u16::from(self.b),
            2 => self.x,
            3 => self.y,
            4 => self.s,
            5 => self.u,
            6 => self.d(),
            7 => self.pc,
            8 => u16::from(self.dp),
            9 => u16::from(self.cc),
            _ => 0,
        }
    }

    fn konami_write_reg(&mut self, code: u8, val: u16) {
        match code & 0x0F {
            0 => self.a = val as u8,
            1 => self.b = val as u8,
            2 => self.x = val,
            3 => self.y = val,
            4 => {
                self.s = val;
                self.nmi_armed = true;
            }
            5 => self.u = val,
            6 => self.set_d(val),
            7 => self.pc = val,
            8 => self.dp = val as u8,
            9 => self.cc = val as u8,
            _ => {}
        }
    }

    fn exec_konami_tfr(&mut self, post: u8) {
        let src = (post >> 4) & 0x0F;
        let dst = post & 0x0F;
        let v = self.konami_read_reg(src);
        self.konami_write_reg(dst, v);
    }

    fn exec_konami_exg(&mut self, post: u8) {
        let r1 = (post >> 4) & 0x0F;
        let r2 = post & 0x0F;
        let v1 = self.konami_read_reg(r1);
        let v2 = self.konami_read_reg(r2);
        self.konami_write_reg(r1, v2);
        self.konami_write_reg(r2, v1);
    }
}
