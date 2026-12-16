//! Konami `052001` ("Konami-2") custom 6809-derived CPU instruction decoder and executor.

use crate::{Bus, Cpu, Ea, cc};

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
            0x3E | 0x3F => {
                // EXG (param bit 7 == 0) / TFR (param bit 7 == 1)
                let post = self.fetch8(bus);
                let extra = self.exec_konami_exgtfr(post);
                bus.idle(2 + extra);
                4 + extra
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
                // Unassigned / illegal
                bus.idle(1);
                2
            }
            0xB0 => {
                // ABX
                self.x = self.x.wrapping_add(u16::from(self.b));
                bus.idle(2);
                3
            }
            0xB1 => {
                // DAA
                self.alu_daa();
                bus.idle(1);
                2
            }
            0xB2 => {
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
            0xB3 => {
                // MUL
                self.alu_mul();
                bus.idle(10);
                11
            }
            0xB4 => {
                // LMUL: unsigned X * Y -> X (hi), Y (lo)
                self.alu_konami_lmul();
                bus.idle(21);
                22
            }
            0xB5 => {
                // DIVX: unsigned X / B -> X (quotient), B (remainder)
                self.alu_konami_divx();
                bus.idle(10);
                11
            }
            0xB6 => {
                // BMOVE: copy U bytes from [Y++] to [X++] (non-interruptible)
                let mut cycles: u32 = 2;
                while self.u != 0 {
                    let v = bus.read(self.y);
                    bus.write(self.x, v);
                    self.y = self.y.wrapping_add(1);
                    self.x = self.x.wrapping_add(1);
                    self.u = self.u.wrapping_sub(1);
                    cycles += 2;
                }
                cycles
            }
            0xB7 => {
                // MOVE: copy 1 byte from [Y++] to [X++], U -= 1
                let v = bus.read(self.y);
                bus.write(self.x, v);
                self.y = self.y.wrapping_add(1);
                self.x = self.x.wrapping_add(1);
                self.u = self.u.wrapping_sub(1);
                bus.idle(1);
                4
            }

            // Multi-bit 16-bit shifts/rotates ($B8..$C1):
            // Even opcodes shift/rotate D by immediate count (& 0x0F).
            // Odd opcodes shift/rotate 16-bit memory at indexed EA by A (& 0x0F).
            0xB8 => {
                let n = self.fetch8(bus);
                let (r, c) = self.exec_konami_shift16(bus, self.d(), 0, n);
                self.set_d(r);
                2 + c
            }
            0xB9 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let (r, c) = self.exec_konami_shift16(bus, v, 0, self.a);
                Self::write16(bus, ea.addr, r);
                5 + ea.cycles + c
            }
            0xBA => {
                let n = self.fetch8(bus);
                let (r, c) = self.exec_konami_shift16(bus, self.d(), 1, n);
                self.set_d(r);
                2 + c
            }
            0xBB => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let (r, c) = self.exec_konami_shift16(bus, v, 1, self.a);
                Self::write16(bus, ea.addr, r);
                5 + ea.cycles + c
            }
            0xBC => {
                let n = self.fetch8(bus);
                let (r, c) = self.exec_konami_shift16(bus, self.d(), 2, n);
                self.set_d(r);
                2 + c
            }
            0xBD => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let (r, c) = self.exec_konami_shift16(bus, v, 2, self.a);
                Self::write16(bus, ea.addr, r);
                5 + ea.cycles + c
            }
            0xBE => {
                let n = self.fetch8(bus);
                let (r, c) = self.exec_konami_shift16(bus, self.d(), 3, n);
                self.set_d(r);
                2 + c
            }
            0xBF => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let (r, c) = self.exec_konami_shift16(bus, v, 3, self.a);
                Self::write16(bus, ea.addr, r);
                5 + ea.cycles + c
            }
            0xC0 => {
                let n = self.fetch8(bus);
                let (r, c) = self.exec_konami_shift16(bus, self.d(), 4, n);
                self.set_d(r);
                2 + c
            }
            0xC1 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let (r, c) = self.exec_konami_shift16(bus, v, 4, self.a);
                Self::write16(bus, ea.addr, r);
                5 + ea.cycles + c
            }

            // 16-bit D and memory unary ops ($C2..$CB)
            0xC2 => {
                let r = self.alu_clr16();
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC3 => {
                let ea = self.ea_konami_indexed(bus);
                let r = self.alu_clr16();
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                5 + ea.cycles
            }
            0xC4 => {
                let r = self.alu_neg16(self.d());
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC5 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_neg16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xC6 => {
                let r = self.alu_inc16(self.d());
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC7 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_inc16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xC8 => {
                let r = self.alu_dec16(self.d());
                self.set_d(r);
                bus.idle(1);
                2
            }
            0xC9 => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                let r = self.alu_dec16(v);
                Self::write16(bus, ea.addr, r);
                bus.idle(1);
                7 + ea.cycles
            }
            0xCA => {
                self.set_nz16(self.d());
                bus.idle(1);
                2
            }
            0xCB => {
                let ea = self.ea_konami_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.set_nz16(v);
                bus.idle(1);
                5 + ea.cycles
            }

            // Absolute value ($CC..$CE)
            0xCC => {
                // ABSA
                if (self.a & 0x80) != 0 {
                    self.a = self.alu_neg8(self.a);
                } else {
                    self.set_nz8(self.a);
                    self.cc &= !cc::C;
                }
                bus.idle(1);
                2
            }
            0xCD => {
                // ABSB
                if (self.b & 0x80) != 0 {
                    self.b = self.alu_neg8(self.b);
                } else {
                    self.set_nz8(self.b);
                    self.cc &= !cc::C;
                }
                bus.idle(1);
                2
            }
            0xCE => {
                // ABSD
                let d = self.d();
                if (d & 0x8000) != 0 {
                    let r = self.alu_neg16(d);
                    self.set_d(r);
                } else {
                    self.set_nz16(d);
                    self.cc &= !cc::C;
                }
                bus.idle(1);
                2
            }

            // Block fills ($CF..$D0)
            0xCF => {
                // BSET: fill U bytes at [X++] with A (non-interruptible)
                let mut cycles: u32 = 2;
                while self.u != 0 {
                    bus.idle(1);
                    bus.write(self.x, self.a);
                    self.x = self.x.wrapping_add(1);
                    self.u = self.u.wrapping_sub(1);
                    cycles += 2;
                }
                cycles
            }
            0xD0 => {
                // BSETW / BSET2: fill U words at [X+=2] with D (non-interruptible)
                let mut cycles: u32 = 2;
                let d = self.d();
                while self.u != 0 {
                    bus.idle(1);
                    Self::write16(bus, self.x, d);
                    self.x = self.x.wrapping_add(2);
                    self.u = self.u.wrapping_sub(1);
                    cycles += 3;
                }
                cycles
            }

            // Reserved / unassigned ($D1..$FF)
            _ => {
                bus.idle(1);
                2
            }
        }
    }

    fn exec_konami_shift16(
        &mut self,
        bus: &mut impl Bus,
        mut val: u16,
        kind: u8,
        count: u8,
    ) -> (u16, u32) {
        let steps = count & 0x0F;
        for _ in 0..steps {
            val = match kind {
                0 => self.alu_lsr16(val),
                1 => self.alu_ror16(val),
                2 => self.alu_asr16(val),
                3 => self.alu_asl16(val),
                _ => self.alu_rol16(val),
            };
        }
        let extra = u32::from(steps);
        if extra != 0 {
            bus.idle(extra);
        }
        (val, extra)
    }

    #[inline]
    fn get_konami_idx_reg(&self, sel: u8) -> u16 {
        match sel {
            0x20 => self.x,
            0x30 => self.y,
            0x50 => self.u,
            0x60 => self.s,
            0x70 => self.pc,
            _ => 0,
        }
    }

    #[inline]
    fn set_konami_idx_reg(&mut self, sel: u8, val: u16) {
        match sel {
            0x20 => self.x = val,
            0x30 => self.y = val,
            0x50 => self.u = val,
            0x60 => {
                self.s = val;
                self.nmi_armed = true;
            }
            0x70 => self.pc = val,
            _ => {}
        }
    }

    /// Decode a Konami `052001` indexed addressing postbyte.
    ///
    /// Bit 3 (`0x08`) selects indirect addressing (`[...]`).
    /// The remaining bits (`post & 0xF7`) select the base register and offset mode:
    /// - `0x07` (`0x0F` indirect): 16-bit extended address (`>ext16`)
    /// - `0xC4` (`0xCC` indirect): 8-bit direct page address (`<dp`)
    /// - Bits `6..4` (`post & 0x70`) select the index register:
    ///   `0x20 = X`, `0x30 = Y`, `0x50 = U`, `0x60 = S`, `0x70 = PC`.
    /// - With bit 7 clear (`0x20..0x76`):
    ///   `0 = ,R+`, `1 = ,R++`, `2 = ,-R`, `3 = ,--R`, `4 = n8,R`, `5 = n16,R`, `6 = ,R`.
    ///   For `n8,PC` and `n16,PC`, the base `PC` is captured before fetching the offset bytes.
    /// - With bit 7 set (`0xA0..0xF7`):
    ///   `0 = A,R`, `1 = B,R`, `7 = D,R`.
    fn ea_konami_indexed(&mut self, bus: &mut impl Bus) -> Ea {
        let post = self.fetch8(bus);
        let indirect = (post & 0x08) != 0;
        let sel = post & 0x70;
        let (mut addr, mut extra) = match post & 0xF7 {
            0x07 => {
                let a = self.ea_extended(bus);
                bus.idle(1);
                (a, 3)
            }
            0xC4 => {
                let a = self.ea_direct(bus);
                bus.idle(1);
                (a, 2)
            }
            0x20 | 0x30 | 0x50 | 0x60 | 0x70 => {
                let base = self.get_konami_idx_reg(sel);
                self.set_konami_idx_reg(sel, base.wrapping_add(1));
                bus.idle(2);
                (base, 2)
            }
            0x21 | 0x31 | 0x51 | 0x61 | 0x71 => {
                let base = self.get_konami_idx_reg(sel);
                self.set_konami_idx_reg(sel, base.wrapping_add(2));
                bus.idle(3);
                (base, 3)
            }
            0x22 | 0x32 | 0x52 | 0x62 | 0x72 => {
                let base = self.get_konami_idx_reg(sel).wrapping_sub(1);
                self.set_konami_idx_reg(sel, base);
                bus.idle(2);
                (base, 2)
            }
            0x23 | 0x33 | 0x53 | 0x63 | 0x73 => {
                let base = self.get_konami_idx_reg(sel).wrapping_sub(2);
                self.set_konami_idx_reg(sel, base);
                bus.idle(3);
                (base, 3)
            }
            0x24 | 0x34 | 0x54 | 0x64 | 0x74 => {
                // Capture base before fetching the offset so PC-relative uses PC at offset byte.
                let base = self.get_konami_idx_reg(sel);
                let off = i16::from(self.fetch8(bus) as i8);
                bus.idle(2);
                (base.wrapping_add_signed(off), 3)
            }
            0x25 | 0x35 | 0x55 | 0x65 | 0x75 => {
                // Capture base before fetching the offset so PC-relative uses PC at offset word.
                let base = self.get_konami_idx_reg(sel);
                let off = self.fetch16(bus);
                bus.idle(2);
                (base.wrapping_add(off), 4)
            }
            0x26 | 0x36 | 0x56 | 0x66 | 0x76 => {
                let base = self.get_konami_idx_reg(sel);
                bus.idle(1);
                (base, 1)
            }
            0xA0 | 0xB0 | 0xD0 | 0xE0 | 0xF0 => {
                let off = i16::from(self.a as i8);
                bus.idle(2);
                (self.get_konami_idx_reg(sel).wrapping_add_signed(off), 2)
            }
            0xA1 | 0xB1 | 0xD1 | 0xE1 | 0xF1 => {
                let off = i16::from(self.b as i8);
                bus.idle(2);
                (self.get_konami_idx_reg(sel).wrapping_add_signed(off), 2)
            }
            0xA7 | 0xB7 | 0xD7 | 0xE7 | 0xF7 => {
                let off = self.d();
                bus.idle(2);
                (self.get_konami_idx_reg(sel).wrapping_add(off), 2)
            }
            _ => (0, 1),
        };

        if indirect {
            addr = Self::read16(bus, addr);
            bus.idle(1);
            extra += 3;
        }
        Ea { addr, cycles: extra }
    }

    /// Read a register for Konami `052001` `EXG`/`TFR` (`0=A, 1=D, 2=X, 3=Y, 4=DP, 5=U, 6=S, 7=PC`).
    ///
    /// On Konami `052001` silicon, code `0` reads `A` with fixed upper byte `0x10`, and code `1`
    /// reads full 16-bit `D` (while writes to code `1` update only `B`).
    fn konami_read_reg(&self, code: u8) -> u16 {
        match code & 0x07 {
            0 => 0x1000 | u16::from(self.a),
            1 => self.d(),
            2 => self.x,
            3 => self.y,
            4 => u16::from(self.dp),
            5 => self.u,
            6 => self.s,
            _ => self.pc,
        }
    }

    /// Write a register for Konami `052001` `EXG`/`TFR` (`0=A, 1=B, 2=X, 3=Y, 4=DP, 5=U, 6=S, 7=PC`).
    fn konami_write_reg(&mut self, code: u8, val: u16) {
        match code & 0x07 {
            0 => self.a = val as u8,
            1 => self.b = val as u8,
            2 => self.x = val,
            3 => self.y = val,
            4 => self.dp = val as u8,
            5 => self.u = val,
            6 => {
                self.s = val;
                self.nmi_armed = true;
            }
            _ => self.pc = val,
        }
    }

    /// Execute Konami `052001` `EXG`/`TFR`.
    ///
    /// Low nibble (`post & 0x07`) is source; high nibble (`(post >> 4) & 0x07`) is destination.
    /// Bit 7 (`post & 0x80`) selects `TFR` (`1`) vs `EXG` (`0`).
    fn exec_konami_exgtfr(&mut self, post: u8) -> u32 {
        let src = post & 0x07;
        let dst = (post >> 4) & 0x07;
        let src_val = self.konami_read_reg(src);
        let extra = if (post & 0x80) == 0 {
            let dst_val = self.konami_read_reg(dst);
            self.konami_write_reg(src, dst_val);
            1
        } else {
            0
        };
        self.konami_write_reg(dst, src_val);
        extra
    }
}
