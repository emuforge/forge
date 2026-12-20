//! Instruction execution for all 255 Intel MCS-51 opcodes (plus reserved `0xA5`).

use crate::{Bus, Cpu, Model, psw};

impl Cpu {
    /// Decodes and executes a single opcode, returning its exact machine-cycle count
    /// (`1`, `2`, or `4`).
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        match op {
            // 0x00..0x0F
            0x00 => 1, // NOP
            0x01 | 0x21 | 0x41 | 0x61 | 0x81 | 0xA1 | 0xC1 | 0xE1 => {
                // AJMP addr11
                let lo = self.fetch_pc(bus);
                let addr11 = (u16::from(op & 0xE0) << 3) | u16::from(lo);
                self.pc = (self.pc & 0xF800) | addr11;
                2
            }
            0x02 => {
                // LJMP addr16
                let hi = self.fetch_pc(bus);
                let lo = self.fetch_pc(bus);
                self.pc = (u16::from(hi) << 8) | u16::from(lo);
                2
            }
            0x03 => {
                // RR A
                self.set_a(self.a.rotate_right(1));
                1
            }
            0x04 => {
                // INC A
                self.set_a(self.a.wrapping_add(1));
                1
            }
            0x05 => {
                // INC direct (RMW)
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true).wrapping_add(1);
                self.write_direct(bus, addr, val);
                1
            }
            0x06 | 0x07 => {
                // INC @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr).wrapping_add(1);
                self.write_indirect(addr, val);
                1
            }
            0x08..=0x0F => {
                // INC Rn
                let r = op & 7;
                let val = self.reg(r).wrapping_add(1);
                self.set_reg(r, val);
                1
            }

            // 0x10..0x1F
            0x10 => {
                // JBC bit, rel (RMW latch read)
                let bit = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                if self.read_bit(bus, bit, true) {
                    self.write_bit(bus, bit, false);
                    self.branch_rel(rel);
                }
                2
            }
            0x11 | 0x31 | 0x51 | 0x71 | 0x91 | 0xB1 | 0xD1 | 0xF1 => {
                // ACALL addr11
                let lo = self.fetch_pc(bus);
                let addr11 = (u16::from(op & 0xE0) << 3) | u16::from(lo);
                self.push16(self.pc);
                self.pc = (self.pc & 0xF800) | addr11;
                2
            }
            0x12 => {
                // LCALL addr16
                let hi = self.fetch_pc(bus);
                let lo = self.fetch_pc(bus);
                self.push16(self.pc);
                self.pc = (u16::from(hi) << 8) | u16::from(lo);
                2
            }
            0x13 => {
                // RRC A
                let old_cy = (self.psw & psw::CY) != 0;
                let new_cy = (self.a & 0x01) != 0;
                let res = (self.a >> 1) | if old_cy { 0x80 } else { 0x00 };
                self.set_cy(new_cy);
                self.set_a(res);
                1
            }
            0x14 => {
                // DEC A
                self.set_a(self.a.wrapping_sub(1));
                1
            }
            0x15 => {
                // DEC direct (RMW)
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true).wrapping_sub(1);
                self.write_direct(bus, addr, val);
                1
            }
            0x16 | 0x17 => {
                // DEC @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr).wrapping_sub(1);
                self.write_indirect(addr, val);
                1
            }
            0x18..=0x1F => {
                // DEC Rn
                let r = op & 7;
                let val = self.reg(r).wrapping_sub(1);
                self.set_reg(r, val);
                1
            }

            // 0x20..0x2F
            0x20 => {
                // JB bit, rel (pin read)
                let bit = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                if self.read_bit(bus, bit, false) {
                    self.branch_rel(rel);
                }
                2
            }
            0x22 => {
                // RET
                self.pc = self.pop16();
                2
            }
            0x23 => {
                // RL A
                self.set_a(self.a.rotate_left(1));
                1
            }
            0x24 => {
                // ADD A, #data
                let imm = self.fetch_pc(bus);
                self.alu_add(imm, false);
                1
            }
            0x25 => {
                // ADD A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.alu_add(val, false);
                1
            }
            0x26 | 0x27 => {
                // ADD A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.alu_add(val, false);
                1
            }
            0x28..=0x2F => {
                // ADD A, Rn
                let val = self.reg(op & 7);
                self.alu_add(val, false);
                1
            }

            // 0x30..0x3F
            0x30 => {
                // JNB bit, rel (pin read)
                let bit = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                if !self.read_bit(bus, bit, false) {
                    self.branch_rel(rel);
                }
                2
            }
            0x32 => {
                // RETI
                self.pc = self.pop16();
                if self.in_high_int {
                    self.in_high_int = false;
                } else {
                    self.in_low_int = false;
                }
                self.int_inhibit = true;
                2
            }
            0x33 => {
                // RLC A
                let old_cy = u8::from((self.psw & psw::CY) != 0);
                let new_cy = (self.a & 0x80) != 0;
                let res = (self.a << 1) | old_cy;
                self.set_cy(new_cy);
                self.set_a(res);
                1
            }
            0x34 => {
                // ADDC A, #data
                let imm = self.fetch_pc(bus);
                self.alu_add(imm, (self.psw & psw::CY) != 0);
                1
            }
            0x35 => {
                // ADDC A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.alu_add(val, (self.psw & psw::CY) != 0);
                1
            }
            0x36 | 0x37 => {
                // ADDC A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.alu_add(val, (self.psw & psw::CY) != 0);
                1
            }
            0x38..=0x3F => {
                // ADDC A, Rn
                let val = self.reg(op & 7);
                self.alu_add(val, (self.psw & psw::CY) != 0);
                1
            }

            // 0x40..0x4F
            0x40 => {
                // JC rel
                let rel = self.fetch_pc(bus) as i8;
                if (self.psw & psw::CY) != 0 {
                    self.branch_rel(rel);
                }
                2
            }
            0x42 => {
                // ORL direct, A (RMW)
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true) | self.a;
                self.write_direct(bus, addr, val);
                1
            }
            0x43 => {
                // ORL direct, #data (RMW)
                let addr = self.fetch_pc(bus);
                let imm = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true) | imm;
                self.write_direct(bus, addr, val);
                2
            }
            0x44 => {
                // ORL A, #data
                let imm = self.fetch_pc(bus);
                self.set_a(self.a | imm);
                1
            }
            0x45 => {
                // ORL A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.set_a(self.a | val);
                1
            }
            0x46 | 0x47 => {
                // ORL A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.set_a(self.a | val);
                1
            }
            0x48..=0x4F => {
                // ORL A, Rn
                let val = self.reg(op & 7);
                self.set_a(self.a | val);
                1
            }

            // 0x50..0x5F
            0x50 => {
                // JNC rel
                let rel = self.fetch_pc(bus) as i8;
                if (self.psw & psw::CY) == 0 {
                    self.branch_rel(rel);
                }
                2
            }
            0x52 => {
                // ANL direct, A (RMW)
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true) & self.a;
                self.write_direct(bus, addr, val);
                1
            }
            0x53 => {
                // ANL direct, #data (RMW)
                let addr = self.fetch_pc(bus);
                let imm = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true) & imm;
                self.write_direct(bus, addr, val);
                2
            }
            0x54 => {
                // ANL A, #data
                let imm = self.fetch_pc(bus);
                self.set_a(self.a & imm);
                1
            }
            0x55 => {
                // ANL A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.set_a(self.a & val);
                1
            }
            0x56 | 0x57 => {
                // ANL A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.set_a(self.a & val);
                1
            }
            0x58..=0x5F => {
                // ANL A, Rn
                let val = self.reg(op & 7);
                self.set_a(self.a & val);
                1
            }

            // 0x60..0x6F
            0x60 => {
                // JZ rel
                let rel = self.fetch_pc(bus) as i8;
                if self.a == 0 {
                    self.branch_rel(rel);
                }
                2
            }
            0x62 => {
                // XRL direct, A (RMW)
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true) ^ self.a;
                self.write_direct(bus, addr, val);
                1
            }
            0x63 => {
                // XRL direct, #data (RMW)
                let addr = self.fetch_pc(bus);
                let imm = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, true) ^ imm;
                self.write_direct(bus, addr, val);
                2
            }
            0x64 => {
                // XRL A, #data
                let imm = self.fetch_pc(bus);
                self.set_a(self.a ^ imm);
                1
            }
            0x65 => {
                // XRL A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.set_a(self.a ^ val);
                1
            }
            0x66 | 0x67 => {
                // XRL A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.set_a(self.a ^ val);
                1
            }
            0x68..=0x6F => {
                // XRL A, Rn
                let val = self.reg(op & 7);
                self.set_a(self.a ^ val);
                1
            }

            // 0x70..0x7F
            0x70 => {
                // JNZ rel
                let rel = self.fetch_pc(bus) as i8;
                if self.a != 0 {
                    self.branch_rel(rel);
                }
                2
            }
            0x72 => {
                // ORL C, bit (pin read)
                let bit = self.fetch_pc(bus);
                if self.read_bit(bus, bit, false) {
                    self.set_cy(true);
                }
                2
            }
            0x73 => {
                // JMP @A+DPTR
                self.pc = self.dptr().wrapping_add(u16::from(self.a));
                2
            }
            0x74 => {
                // MOV A, #data
                let imm = self.fetch_pc(bus);
                self.set_a(imm);
                1
            }
            0x75 => {
                // MOV direct, #data
                let addr = self.fetch_pc(bus);
                let imm = self.fetch_pc(bus);
                self.write_direct(bus, addr, imm);
                2
            }
            0x76 | 0x77 => {
                // MOV @Ri, #data
                let imm = self.fetch_pc(bus);
                let addr = self.reg(op & 1);
                self.write_indirect(addr, imm);
                1
            }
            0x78..=0x7F => {
                // MOV Rn, #data
                let imm = self.fetch_pc(bus);
                self.set_reg(op & 7, imm);
                1
            }

            // 0x80..0x8F
            0x80 => {
                // SJMP rel
                let rel = self.fetch_pc(bus) as i8;
                self.branch_rel(rel);
                2
            }
            0x82 => {
                // ANL C, bit (pin read)
                let bit = self.fetch_pc(bus);
                if !self.read_bit(bus, bit, false) {
                    self.set_cy(false);
                }
                2
            }
            0x83 => {
                // MOVC A, @A+PC
                let addr = self.pc.wrapping_add(u16::from(self.a));
                let val = bus.program_data(addr, self.cycles + 1);
                self.set_a(val);
                2
            }
            0x84 => {
                // DIV AB (4 machine cycles)
                self.alu_div_ab();
                4
            }
            0x85 => {
                // MOV direct_dst, direct_src (byte order: src first, dst second)
                let src = self.fetch_pc(bus);
                let dst = self.fetch_pc(bus);
                let val = self.read_direct(bus, src, false);
                self.write_direct(bus, dst, val);
                2
            }
            0x86 | 0x87 => {
                // MOV direct, @Ri
                let dst = self.fetch_pc(bus);
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.write_direct(bus, dst, val);
                2
            }
            0x88..=0x8F => {
                // MOV direct, Rn
                let dst = self.fetch_pc(bus);
                let val = self.reg(op & 7);
                self.write_direct(bus, dst, val);
                2
            }

            // 0x90..0x9F
            0x90 => {
                // MOV DPTR, #data16 (big-endian immediate)
                self.dph = self.fetch_pc(bus);
                self.dpl = self.fetch_pc(bus);
                2
            }
            0x92 => {
                // MOV bit, C (RMW)
                let bit = self.fetch_pc(bus);
                let cy = (self.psw & psw::CY) != 0;
                self.write_bit(bus, bit, cy);
                2
            }
            0x93 => {
                // MOVC A, @A+DPTR
                let addr = self.dptr().wrapping_add(u16::from(self.a));
                let val = bus.program_data(addr, self.cycles + 1);
                self.set_a(val);
                2
            }
            0x94 => {
                // SUBB A, #data
                let imm = self.fetch_pc(bus);
                self.alu_subb(imm);
                1
            }
            0x95 => {
                // SUBB A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.alu_subb(val);
                1
            }
            0x96 | 0x97 => {
                // SUBB A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.alu_subb(val);
                1
            }
            0x98..=0x9F => {
                // SUBB A, Rn
                let val = self.reg(op & 7);
                self.alu_subb(val);
                1
            }

            // 0xA0..0xAF
            0xA0 => {
                // ORL C, /bit (pin read)
                let bit = self.fetch_pc(bus);
                if !self.read_bit(bus, bit, false) {
                    self.set_cy(true);
                }
                2
            }
            0xA2 => {
                // MOV C, bit (pin read)
                let bit = self.fetch_pc(bus);
                let val = self.read_bit(bus, bit, false);
                self.set_cy(val);
                1
            }
            0xA3 => {
                // INC DPTR (2 machine cycles)
                let next = self.dptr().wrapping_add(1);
                self.set_dptr(next);
                2
            }
            0xA4 => {
                // MUL AB (4 machine cycles)
                self.alu_mul_ab();
                4
            }
            0xA5 => {
                // Reserved opcode on Intel MCS-51; behaves as a 1-byte, 1-cycle NOP.
                1
            }
            0xA6 | 0xA7 => {
                // MOV @Ri, direct
                let src = self.fetch_pc(bus);
                let val = self.read_direct(bus, src, false);
                let addr = self.reg(op & 1);
                self.write_indirect(addr, val);
                2
            }
            0xA8..=0xAF => {
                // MOV Rn, direct
                let src = self.fetch_pc(bus);
                let val = self.read_direct(bus, src, false);
                self.set_reg(op & 7, val);
                2
            }

            // 0xB0..0xBF
            0xB0 => {
                // ANL C, /bit (pin read)
                let bit = self.fetch_pc(bus);
                if self.read_bit(bus, bit, false) {
                    self.set_cy(false);
                }
                2
            }
            0xB2 => {
                // CPL bit (RMW)
                let bit = self.fetch_pc(bus);
                let val = self.read_bit(bus, bit, true);
                self.write_bit(bus, bit, !val);
                1
            }
            0xB3 => {
                // CPL C
                self.psw ^= psw::CY;
                1
            }
            0xB4 => {
                // CJNE A, #data, rel
                let imm = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                self.cjne(self.a, imm, rel);
                2
            }
            0xB5 => {
                // CJNE A, direct, rel
                let addr = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                let val = self.read_direct(bus, addr, false);
                self.cjne(self.a, val, rel);
                2
            }
            0xB6 | 0xB7 => {
                // CJNE @Ri, #data, rel
                let imm = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.cjne(val, imm, rel);
                2
            }
            0xB8..=0xBF => {
                // CJNE Rn, #data, rel
                let imm = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                let val = self.reg(op & 7);
                self.cjne(val, imm, rel);
                2
            }

            // 0xC0..0xCF
            0xC0 => {
                // PUSH direct
                let addr = self.fetch_pc(bus);
                self.sp = self.sp.wrapping_add(1);
                let val = self.read_direct(bus, addr, false);
                self.write_indirect(self.sp, val);
                2
            }
            0xC2 => {
                // CLR bit (RMW)
                let bit = self.fetch_pc(bus);
                self.write_bit(bus, bit, false);
                1
            }
            0xC3 => {
                // CLR C
                self.set_cy(false);
                1
            }
            0xC4 => {
                // SWAP A
                self.set_a(self.a.rotate_left(4));
                1
            }
            0xC5 => {
                // XCH A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                let old_a = self.a;
                self.write_direct(bus, addr, old_a);
                self.set_a(val);
                1
            }
            0xC6 | 0xC7 => {
                // XCH A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                let old_a = self.a;
                self.write_indirect(addr, old_a);
                self.set_a(val);
                1
            }
            0xC8..=0xCF => {
                // XCH A, Rn
                let r = op & 7;
                let val = self.reg(r);
                let old_a = self.a;
                self.set_reg(r, old_a);
                self.set_a(val);
                1
            }

            // 0xD0..0xDF
            0xD0 => {
                // POP direct
                let addr = self.fetch_pc(bus);
                let val = self.pop();
                self.write_direct(bus, addr, val);
                2
            }
            0xD2 => {
                // SETB bit (RMW)
                let bit = self.fetch_pc(bus);
                self.write_bit(bus, bit, true);
                1
            }
            0xD3 => {
                // SETB C
                self.set_cy(true);
                1
            }
            0xD4 => {
                // DA A
                self.alu_da_a();
                1
            }
            0xD5 => {
                // DJNZ direct, rel (RMW)
                let addr = self.fetch_pc(bus);
                let rel = self.fetch_pc(bus) as i8;
                let val = self.read_direct(bus, addr, true).wrapping_sub(1);
                self.write_direct(bus, addr, val);
                if val != 0 {
                    self.branch_rel(rel);
                }
                2
            }
            0xD6 | 0xD7 => {
                // XCHD A, @Ri
                let addr = self.reg(op & 1);
                let mem = self.read_indirect(addr);
                let new_a = (self.a & 0xF0) | (mem & 0x0F);
                let new_mem = (mem & 0xF0) | (self.a & 0x0F);
                self.write_indirect(addr, new_mem);
                self.set_a(new_a);
                1
            }
            0xD8..=0xDF => {
                // DJNZ Rn, rel
                let rel = self.fetch_pc(bus) as i8;
                let r = op & 7;
                let val = self.reg(r).wrapping_sub(1);
                self.set_reg(r, val);
                if val != 0 {
                    self.branch_rel(rel);
                }
                2
            }

            // 0xE0..0xEF
            0xE0 => {
                // MOVX A, @DPTR
                let (addr, at) = (self.dptr(), self.cycles + 1);
                let val = if self.model == Model::Ds5002 {
                    self.ds5002_movx_read(bus, addr, at)
                } else {
                    bus.read_external(addr, at)
                };
                self.set_a(val);
                2
            }
            0xE2 | 0xE3 => {
                // MOVX A, @Ri
                let addr = self.reg(op & 1);
                let at = self.cycles + 1;
                let val = if self.model == Model::Ds5002 {
                    self.ds5002_movx_read(bus, self.movx_ri_address(addr), at)
                } else {
                    bus.read_external_r(addr, self.ports[2], at)
                };
                self.set_a(val);
                2
            }
            0xE4 => {
                // CLR A
                self.set_a(0);
                1
            }
            0xE5 => {
                // MOV A, direct
                let addr = self.fetch_pc(bus);
                let val = self.read_direct(bus, addr, false);
                self.set_a(val);
                1
            }
            0xE6 | 0xE7 => {
                // MOV A, @Ri
                let addr = self.reg(op & 1);
                let val = self.read_indirect(addr);
                self.set_a(val);
                1
            }
            0xE8..=0xEF => {
                // MOV A, Rn
                let val = self.reg(op & 7);
                self.set_a(val);
                1
            }

            // 0xF0..0xFF
            0xF0 => {
                // MOVX @DPTR, A
                let (addr, at) = (self.dptr(), self.cycles + 1);
                if self.model == Model::Ds5002 {
                    self.ds5002_movx_write(bus, addr, self.a, at);
                } else {
                    bus.write_external(addr, self.a, at);
                }
                2
            }
            0xF2 | 0xF3 => {
                // MOVX @Ri, A
                let addr = self.reg(op & 1);
                let at = self.cycles + 1;
                if self.model == Model::Ds5002 {
                    self.ds5002_movx_write(bus, self.movx_ri_address(addr), self.a, at);
                } else {
                    bus.write_external_r(addr, self.ports[2], self.a, at);
                }
                2
            }
            0xF4 => {
                // CPL A
                self.set_a(!self.a);
                1
            }
            0xF5 => {
                // MOV direct, A
                let addr = self.fetch_pc(bus);
                self.write_direct(bus, addr, self.a);
                1
            }
            0xF6 | 0xF7 => {
                // MOV @Ri, A
                let addr = self.reg(op & 1);
                self.write_indirect(addr, self.a);
                1
            }
            0xF8..=0xFF => {
                // MOV Rn, A
                self.set_reg(op & 7, self.a);
                1
            }
        }
    }

    #[inline(always)]
    fn set_cy(&mut self, value: bool) {
        if value {
            self.psw |= psw::CY;
        } else {
            self.psw &= !psw::CY;
        }
    }

    #[inline(always)]
    fn set_flag(&mut self, mask: u8, value: bool) {
        if value {
            self.psw |= mask;
        } else {
            self.psw &= !mask;
        }
    }

    #[inline(always)]
    fn branch_rel(&mut self, rel: i8) {
        self.pc = self.pc.wrapping_add_signed(i16::from(rel));
    }

    #[inline(always)]
    fn cjne(&mut self, lhs: u8, rhs: u8, rel: i8) {
        self.set_cy(lhs < rhs);
        if lhs != rhs {
            self.branch_rel(rel);
        }
    }

    fn alu_add(&mut self, rhs: u8, carry_in: bool) {
        let a = self.a;
        let cin = u16::from(carry_in);
        let sum = u16::from(a) + u16::from(rhs) + cin;
        let res = sum as u8;
        let cy = sum > 0xFF;
        let ac = (a & 0x0F) + (rhs & 0x0F) + (cin as u8) > 0x0F;
        let ov = (!(a ^ rhs) & (a ^ res) & 0x80) != 0;

        self.set_flag(psw::CY, cy);
        self.set_flag(psw::AC, ac);
        self.set_flag(psw::OV, ov);
        self.set_a(res);
    }

    fn alu_subb(&mut self, rhs: u8) {
        let a = self.a;
        let cin = u16::from((self.psw & psw::CY) != 0);
        let sub = u16::from(rhs) + cin;
        let res = (u16::from(a).wrapping_sub(sub)) as u8;
        let cy = u16::from(a) < sub;
        let ac = (a & 0x0F) < (rhs & 0x0F) + (cin as u8);
        let ov = ((a ^ rhs) & (a ^ res) & 0x80) != 0;

        self.set_flag(psw::CY, cy);
        self.set_flag(psw::AC, ac);
        self.set_flag(psw::OV, ov);
        self.set_a(res);
    }

    fn alu_da_a(&mut self) {
        let mut a = self.a;
        let mut cy = (self.psw & psw::CY) != 0;
        let ac = (self.psw & psw::AC) != 0;

        if (a & 0x0F) > 9 || ac {
            let (next, c) = a.overflowing_add(0x06);
            a = next;
            cy |= c;
        }
        if (a >> 4) > 9 || cy {
            let (next, c) = a.overflowing_add(0x60);
            a = next;
            cy |= c;
        }

        self.set_cy(cy);
        self.set_a(a);
    }

    fn alu_mul_ab(&mut self) {
        let product = u16::from(self.a) * u16::from(self.b);
        self.b = (product >> 8) as u8;
        self.set_flag(psw::CY, false);
        self.set_flag(psw::OV, self.b != 0);
        self.set_a(product as u8);
    }

    fn alu_div_ab(&mut self) {
        self.set_flag(psw::CY, false);
        if let Some(q) = self.a.checked_div(self.b) {
            let r = self.a % self.b;
            self.set_flag(psw::OV, false);
            self.b = r;
            self.set_a(q);
        } else {
            let old_a = self.a;
            self.set_flag(psw::OV, true);
            self.b = old_a;
            self.set_a(0xFF);
        }
    }
}
