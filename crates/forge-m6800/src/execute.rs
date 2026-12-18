//! Instruction decode, addressing modes, and ALU operations for the M6800 / M6801 / M6803 /
//! HD63701 microprocessor family.

use crate::{Bus, Cpu, cc, vector};

impl Cpu {
    #[inline]
    pub(crate) fn fetch8(&mut self, bus: &mut impl Bus) -> u8 {
        let v = self.mem_fetch(bus, self.pc);
        self.pc = self.pc.wrapping_add(1);
        v
    }

    #[inline]
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = u16::from(self.fetch8(bus));
        let lo = u16::from(self.fetch8(bus));
        (hi << 8) | lo
    }

    #[inline]
    fn push8(&mut self, bus: &mut impl Bus, val: u8) {
        self.mem_write(bus, self.sp, val);
        self.sp = self.sp.wrapping_sub(1);
    }

    #[inline]
    fn pull8(&mut self, bus: &mut impl Bus) -> u8 {
        self.sp = self.sp.wrapping_add(1);
        self.mem_read(bus, self.sp)
    }

    #[inline]
    fn push16(&mut self, bus: &mut impl Bus, val: u16) {
        self.push8(bus, val as u8);
        self.push8(bus, (val >> 8) as u8);
    }

    #[inline]
    fn pull16(&mut self, bus: &mut impl Bus) -> u16 {
        let hi = u16::from(self.pull8(bus));
        let lo = u16::from(self.pull8(bus));
        (hi << 8) | lo
    }

    pub(crate) fn push_interrupt_frame(&mut self, bus: &mut impl Bus) {
        self.push16(bus, self.pc);
        self.push16(bus, self.x);
        self.push8(bus, self.a);
        self.push8(bus, self.b);
        self.push8(bus, self.cc | cc::FIXED);
    }

    #[inline]
    pub(crate) fn flag(&self, mask: u8) -> bool {
        (self.cc & mask) != 0
    }

    #[inline]
    fn set_flag(&mut self, mask: u8, val: bool) {
        if val {
            self.cc |= mask;
        } else {
            self.cc &= !mask;
        }
    }

    #[inline]
    fn set_nz(&mut self, val: u8) {
        self.set_flag(cc::N, (val & 0x80) != 0);
        self.set_flag(cc::Z, val == 0);
    }

    #[inline]
    fn set_nz16(&mut self, val: u16) {
        self.set_flag(cc::N, (val & 0x8000) != 0);
        self.set_flag(cc::Z, val == 0);
    }

    #[inline]
    fn alu_add(&mut self, lhs: u8, rhs: u8, carry: u8) -> u8 {
        let sum = u16::from(lhs) + u16::from(rhs) + u16::from(carry);
        let res = sum as u8;
        self.set_flag(cc::H, ((lhs ^ rhs ^ res) & 0x10) != 0);
        self.set_nz(res);
        self.set_flag(cc::V, ((!(lhs ^ rhs)) & (lhs ^ res) & 0x80) != 0);
        self.set_flag(cc::C, sum > 0xFF);
        res
    }

    #[inline]
    fn alu_sub(&mut self, lhs: u8, rhs: u8, borrow: u8) -> u8 {
        let diff = u16::from(lhs).wrapping_sub(u16::from(rhs)).wrapping_sub(u16::from(borrow));
        let res = diff as u8;
        self.set_nz(res);
        self.set_flag(cc::V, ((lhs ^ rhs) & (lhs ^ res) & 0x80) != 0);
        self.set_flag(cc::C, (diff & 0x0100) != 0);
        res
    }

    #[inline]
    fn alu_add16(&mut self, lhs: u16, rhs: u16) -> u16 {
        let sum = u32::from(lhs) + u32::from(rhs);
        let res = sum as u16;
        self.set_nz16(res);
        self.set_flag(cc::V, ((!(lhs ^ rhs)) & (lhs ^ res) & 0x8000) != 0);
        self.set_flag(cc::C, sum > 0xFFFF);
        res
    }

    #[inline]
    fn alu_sub16(&mut self, lhs: u16, rhs: u16) -> u16 {
        let diff = u32::from(lhs).wrapping_sub(u32::from(rhs));
        let res = diff as u16;
        self.set_nz16(res);
        self.set_flag(cc::V, ((lhs ^ rhs) & (lhs ^ res) & 0x8000) != 0);
        self.set_flag(cc::C, (diff & 0x1_0000) != 0);
        res
    }

    #[inline]
    fn alu_cpx(&mut self, m: u16) {
        let diff = u32::from(self.x).wrapping_sub(u32::from(m));
        let res = diff as u16;
        self.set_nz16(res);
        self.set_flag(cc::V, ((self.x ^ m) & (self.x ^ res) & 0x8000) != 0);
        // MC6801/MC6803/HD63701 update C on CPX; original MC6800/MC6802/MC6808 leave C unchanged.
        if self.variant.has_6801_isa() {
            self.set_flag(cc::C, (diff & 0x1_0000) != 0);
        }
    }

    #[inline]
    fn alu_neg(&mut self, val: u8) -> u8 {
        let res = 0u8.wrapping_sub(val);
        self.set_nz(res);
        self.set_flag(cc::V, res == 0x80);
        self.set_flag(cc::C, res != 0);
        res
    }

    #[inline]
    fn alu_com(&mut self, val: u8) -> u8 {
        let res = !val;
        self.set_nz(res);
        self.set_flag(cc::V, false);
        self.set_flag(cc::C, true);
        res
    }

    #[inline]
    fn alu_lsr(&mut self, val: u8) -> u8 {
        let c = (val & 0x01) != 0;
        let res = val >> 1;
        self.set_flag(cc::N, false);
        self.set_flag(cc::Z, res == 0);
        self.set_flag(cc::C, c);
        self.set_flag(cc::V, c);
        res
    }

    #[inline]
    fn alu_ror(&mut self, val: u8) -> u8 {
        let old_c = if self.flag(cc::C) { 0x80 } else { 0 };
        let new_c = (val & 0x01) != 0;
        let res = (val >> 1) | old_c;
        self.set_nz(res);
        self.set_flag(cc::C, new_c);
        self.set_flag(cc::V, self.flag(cc::N) ^ new_c);
        res
    }

    #[inline]
    fn alu_asr(&mut self, val: u8) -> u8 {
        let new_c = (val & 0x01) != 0;
        let res = (val >> 1) | (val & 0x80);
        self.set_nz(res);
        self.set_flag(cc::C, new_c);
        self.set_flag(cc::V, self.flag(cc::N) ^ new_c);
        res
    }

    #[inline]
    fn alu_asl(&mut self, val: u8) -> u8 {
        let new_c = (val & 0x80) != 0;
        let res = val << 1;
        self.set_nz(res);
        self.set_flag(cc::C, new_c);
        self.set_flag(cc::V, self.flag(cc::N) ^ new_c);
        res
    }

    #[inline]
    fn alu_rol(&mut self, val: u8) -> u8 {
        let old_c = u8::from(self.flag(cc::C));
        let new_c = (val & 0x80) != 0;
        let res = (val << 1) | old_c;
        self.set_nz(res);
        self.set_flag(cc::C, new_c);
        self.set_flag(cc::V, self.flag(cc::N) ^ new_c);
        res
    }

    #[inline]
    fn alu_dec(&mut self, val: u8) -> u8 {
        let res = val.wrapping_sub(1);
        self.set_nz(res);
        self.set_flag(cc::V, res == 0x7F);
        res
    }

    #[inline]
    fn alu_inc(&mut self, val: u8) -> u8 {
        let res = val.wrapping_add(1);
        self.set_nz(res);
        self.set_flag(cc::V, res == 0x80);
        res
    }

    #[inline]
    fn alu_tst(&mut self, val: u8) {
        self.set_nz(val);
        self.set_flag(cc::V, false);
        self.set_flag(cc::C, false);
    }

    #[inline]
    fn alu_clr(&mut self) -> u8 {
        self.set_flag(cc::N, false);
        self.set_flag(cc::Z, true);
        self.set_flag(cc::V, false);
        self.set_flag(cc::C, false);
        0
    }

    #[inline]
    fn alu_daa(&mut self) {
        let msn = self.a & 0xF0;
        let lsn = self.a & 0x0F;
        let mut adj = 0u8;
        if lsn > 9 || self.flag(cc::H) {
            adj |= 0x06;
        }
        if msn > 0x80 && lsn > 9 {
            adj |= 0x60;
        }
        if msn > 0x90 || self.flag(cc::C) {
            adj |= 0x60;
        }
        let sum = u16::from(self.a) + u16::from(adj);
        self.a = sum as u8;
        self.set_nz(self.a);
        if sum > 0xFF {
            self.set_flag(cc::C, true);
        }
    }

    #[inline]
    fn branch(&mut self, bus: &mut impl Bus, cond: bool) -> u32 {
        let rel = self.fetch8(bus) as i8;
        if cond {
            self.pc = self.pc.wrapping_add(i16::from(rel) as u16);
        }
        if self.variant.has_6801_isa() { 3 } else { 4 }
    }

    #[inline]
    fn ea_dir(&mut self, bus: &mut impl Bus) -> u16 {
        u16::from(self.fetch8(bus))
    }

    #[inline]
    fn ea_idx(&mut self, bus: &mut impl Bus) -> u16 {
        let off = u16::from(self.fetch8(bus));
        self.x.wrapping_add(off)
    }

    #[inline]
    fn ea_ext(&mut self, bus: &mut impl Bus) -> u16 {
        self.fetch16(bus)
    }

    /// Triggers an illegal opcode trap on HD63701 (`$FFEE`), or acts as a 2-cycle NOP on 6800/6801.
    fn illegal_opcode(&mut self, bus: &mut impl Bus) -> u32 {
        if self.variant.is_hd63701() {
            // HD63701 pushes the address of the illegal opcode (PC - 1) and vectors through $FFEE.
            self.pc = self.pc.wrapping_sub(1);
            self.push_interrupt_frame(bus);
            self.cc |= cc::I;
            self.pc = self.mem_read16(bus, vector::TRAP);
            12
        } else {
            2
        }
    }

    /// Executes a fetched opcode and returns E-clock cycles consumed.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn execute_op(&mut self, op: u8, bus: &mut impl Bus) -> u32 {
        let is_6801 = self.variant.has_6801_isa();
        let is_63701 = self.variant.is_hd63701();

        match op {
            // 0x00..=0x1F: Inherent, flag, 16-bit D shift, and HD63701 extensions
            0x01 => {
                // NOP
                if is_63701 { 1 } else { 2 }
            }
            0x04 if is_6801 => {
                // LSRD (6801/6803/HD63701)
                let d = self.d();
                let c = (d & 0x0001) != 0;
                let res = d >> 1;
                self.set_d(res);
                self.set_flag(cc::N, false);
                self.set_flag(cc::Z, res == 0);
                self.set_flag(cc::C, c);
                self.set_flag(cc::V, c);
                if is_63701 { 1 } else { 3 }
            }
            0x05 if is_6801 => {
                // ASLD / LSLD (6801/6803/HD63701)
                let d = self.d();
                let c = (d & 0x8000) != 0;
                let res = d << 1;
                self.set_d(res);
                self.set_nz16(res);
                self.set_flag(cc::C, c);
                self.set_flag(cc::V, self.flag(cc::N) ^ c);
                if is_63701 { 1 } else { 3 }
            }
            0x06 => {
                // TAP
                self.cc = self.a | cc::FIXED;
                if is_63701 { 1 } else { 2 }
            }
            0x07 => {
                // TPA
                self.a = self.cc | cc::FIXED;
                if is_63701 { 1 } else { 2 }
            }
            0x08 => {
                // INX
                self.x = self.x.wrapping_add(1);
                self.set_flag(cc::Z, self.x == 0);
                if is_63701 {
                    1
                } else if is_6801 {
                    3
                } else {
                    4
                }
            }
            0x09 => {
                // DEX
                self.x = self.x.wrapping_sub(1);
                self.set_flag(cc::Z, self.x == 0);
                if is_63701 {
                    1
                } else if is_6801 {
                    3
                } else {
                    4
                }
            }
            0x0A => {
                // CLV
                self.set_flag(cc::V, false);
                if is_63701 { 1 } else { 2 }
            }
            0x0B => {
                // SEV
                self.set_flag(cc::V, true);
                if is_63701 { 1 } else { 2 }
            }
            0x0C => {
                // CLC
                self.set_flag(cc::C, false);
                if is_63701 { 1 } else { 2 }
            }
            0x0D => {
                // SEC
                self.set_flag(cc::C, true);
                if is_63701 { 1 } else { 2 }
            }
            0x0E => {
                // CLI
                self.cli_delay = self.flag(cc::I);
                self.set_flag(cc::I, false);
                if is_63701 { 1 } else { 2 }
            }
            0x0F => {
                // SEI
                self.set_flag(cc::I, true);
                if is_63701 { 1 } else { 2 }
            }
            0x10 => {
                // SBA
                self.a = self.alu_sub(self.a, self.b, 0);
                if is_63701 { 1 } else { 2 }
            }
            0x11 => {
                // CBA
                let _ = self.alu_sub(self.a, self.b, 0);
                if is_63701 { 1 } else { 2 }
            }
            0x12 | 0x13 if is_63701 => {
                // HD63701 undocumented `undoc1`/`undoc2` (MAME m6801.cpp, BSD-3-Clause,
                // Aaron Giles): X += mem[SP + 1], no flags affected, 4 cycles.
                let v = self.mem_read(bus, self.sp.wrapping_add(1));
                self.x = self.x.wrapping_add(u16::from(v));
                4
            }
            0x16 => {
                // TAB
                self.b = self.a;
                self.set_nz(self.b);
                self.set_flag(cc::V, false);
                if is_63701 { 1 } else { 2 }
            }
            0x17 => {
                // TBA
                self.a = self.b;
                self.set_nz(self.a);
                self.set_flag(cc::V, false);
                if is_63701 { 1 } else { 2 }
            }
            0x18 if is_63701 => {
                // XGDX (HD63701): exchange D and X, no flags affected.
                let old_d = self.d();
                self.set_d(self.x);
                self.x = old_d;
                2
            }
            0x19 => {
                // DAA
                self.alu_daa();
                2
            }
            0x1A if is_63701 => {
                // SLP (HD63701): enter low-power sleep mode until an interrupt occurs.
                self.sleeping = true;
                4
            }
            0x1B => {
                // ABA
                self.a = self.alu_add(self.a, self.b, 0);
                if is_63701 { 1 } else { 2 }
            }

            // 0x20..=0x2F: Branches
            0x20 => self.branch(bus, true),             // BRA
            0x21 if is_6801 => self.branch(bus, false), // BRN (6801/6803/HD63701)
            0x22 => self.branch(bus, !self.flag(cc::C) && !self.flag(cc::Z)), // BHI
            0x23 => self.branch(bus, self.flag(cc::C) || self.flag(cc::Z)), // BLS
            0x24 => self.branch(bus, !self.flag(cc::C)), // BCC / BHS
            0x25 => self.branch(bus, self.flag(cc::C)), // BCS / BLO
            0x26 => self.branch(bus, !self.flag(cc::Z)), // BNE
            0x27 => self.branch(bus, self.flag(cc::Z)), // BEQ
            0x28 => self.branch(bus, !self.flag(cc::V)), // BVC
            0x29 => self.branch(bus, self.flag(cc::V)), // BVS
            0x2A => self.branch(bus, !self.flag(cc::N)), // BPL
            0x2B => self.branch(bus, self.flag(cc::N)), // BMI
            0x2C => self.branch(bus, self.flag(cc::N) == self.flag(cc::V)), // BGE
            0x2D => self.branch(bus, self.flag(cc::N) != self.flag(cc::V)), // BLT
            0x2E => self.branch(bus, !self.flag(cc::Z) && (self.flag(cc::N) == self.flag(cc::V))), // BGT
            0x2F => self.branch(bus, self.flag(cc::Z) || (self.flag(cc::N) != self.flag(cc::V))), // BLE

            // 0x30..=0x3F: Stack, MUL, ABX, and system control
            0x30 => {
                // TSX
                self.x = self.sp.wrapping_add(1);
                if is_63701 {
                    1
                } else if is_6801 {
                    3
                } else {
                    4
                }
            }
            0x31 => {
                // INS
                self.sp = self.sp.wrapping_add(1);
                if is_63701 {
                    1
                } else if is_6801 {
                    3
                } else {
                    4
                }
            }
            0x32 => {
                // PULA
                self.a = self.pull8(bus);
                if is_63701 { 3 } else { 4 }
            }
            0x33 => {
                // PULB
                self.b = self.pull8(bus);
                if is_63701 { 3 } else { 4 }
            }
            0x34 => {
                // DES
                self.sp = self.sp.wrapping_sub(1);
                if is_63701 {
                    1
                } else if is_6801 {
                    3
                } else {
                    4
                }
            }
            0x35 => {
                // TXS
                self.sp = self.x.wrapping_sub(1);
                if is_63701 {
                    1
                } else if is_6801 {
                    3
                } else {
                    4
                }
            }
            0x36 => {
                // PSHA
                self.push8(bus, self.a);
                if is_6801 { 3 } else { 4 }
            }
            0x37 => {
                // PSHB
                self.push8(bus, self.b);
                if is_6801 { 3 } else { 4 }
            }
            0x38 if is_6801 => {
                // PULX (6801/6803/HD63701)
                self.x = self.pull16(bus);
                if is_63701 { 4 } else { 5 }
            }
            0x39 => {
                // RTS
                self.pc = self.pull16(bus);
                5
            }
            0x3A if is_6801 => {
                // ABX (6801/6803/HD63701): X = X + unsigned(B), no flags affected.
                self.x = self.x.wrapping_add(u16::from(self.b));
                if is_63701 { 1 } else { 3 }
            }
            0x3B => {
                // RTI
                self.cc = self.pull8(bus) | cc::FIXED;
                self.b = self.pull8(bus);
                self.a = self.pull8(bus);
                self.x = self.pull16(bus);
                self.pc = self.pull16(bus);
                10
            }
            0x3C if is_6801 => {
                // PSHX (6801/6803/HD63701)
                self.push16(bus, self.x);
                4
            }
            0x3D if is_6801 => {
                // MUL (6801/6803/HD63701): D = A * B (unsigned); C = bit 7 of B.
                let prod = u16::from(self.a) * u16::from(self.b);
                self.set_d(prod);
                self.set_flag(cc::C, (self.b & 0x80) != 0);
                if is_63701 { 7 } else { 10 }
            }
            0x3E => {
                // WAI
                self.push_interrupt_frame(bus);
                self.wai = true;
                9
            }
            0x3F => {
                // SWI
                self.push_interrupt_frame(bus);
                self.cc |= cc::I;
                self.pc = self.mem_read16(bus, vector::SWI);
                12
            }

            // 0x40..=0x4F: Unary ops on A
            0x40 => {
                self.a = self.alu_neg(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x43 => {
                self.a = self.alu_com(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x44 => {
                self.a = self.alu_lsr(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x46 => {
                self.a = self.alu_ror(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x47 => {
                self.a = self.alu_asr(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x48 => {
                self.a = self.alu_asl(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x49 => {
                self.a = self.alu_rol(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x4A => {
                self.a = self.alu_dec(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x4C => {
                self.a = self.alu_inc(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x4D => {
                self.alu_tst(self.a);
                if is_63701 { 1 } else { 2 }
            }
            0x4F => {
                self.a = self.alu_clr();
                if is_63701 { 1 } else { 2 }
            }

            // 0x50..=0x5F: Unary ops on B
            0x50 => {
                self.b = self.alu_neg(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x53 => {
                self.b = self.alu_com(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x54 => {
                self.b = self.alu_lsr(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x56 => {
                self.b = self.alu_ror(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x57 => {
                self.b = self.alu_asr(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x58 => {
                self.b = self.alu_asl(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x59 => {
                self.b = self.alu_rol(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x5A => {
                self.b = self.alu_dec(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x5C => {
                self.b = self.alu_inc(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x5D => {
                self.alu_tst(self.b);
                if is_63701 { 1 } else { 2 }
            }
            0x5F => {
                self.b = self.alu_clr();
                if is_63701 { 1 } else { 2 }
            }

            // HD63701 bit-manipulation immediate-to-memory ops (IDX: 0x61/62/65/6B, DIR: 0x71/72/75/7B)
            // Operand order in memory: opcode, imm8, offset8.
            0x61 | 0x62 | 0x65 | 0x6B if is_63701 => {
                let imm = self.fetch8(bus);
                let ea = self.ea_idx(bus);
                let v = self.mem_read(bus, ea);
                let res = match op {
                    0x61 => {
                        let r = v & imm;
                        self.mem_write(bus, ea, r);
                        r
                    }
                    0x62 => {
                        let r = v | imm;
                        self.mem_write(bus, ea, r);
                        r
                    }
                    0x65 => {
                        let r = v ^ imm;
                        self.mem_write(bus, ea, r);
                        r
                    }
                    _ => v & imm, // 0x6B TIM: non-destructive test
                };
                self.set_nz(res);
                self.set_flag(cc::V, false);
                if op == 0x6B { 5 } else { 7 }
            }
            0x71 | 0x72 | 0x75 | 0x7B if is_63701 => {
                let imm = self.fetch8(bus);
                let ea = self.ea_dir(bus);
                let v = self.mem_read(bus, ea);
                let res = match op {
                    0x71 => {
                        let r = v & imm;
                        self.mem_write(bus, ea, r);
                        r
                    }
                    0x72 => {
                        let r = v | imm;
                        self.mem_write(bus, ea, r);
                        r
                    }
                    0x75 => {
                        let r = v ^ imm;
                        self.mem_write(bus, ea, r);
                        r
                    }
                    _ => v & imm, // 0x7B TIM: non-destructive test
                };
                self.set_nz(res);
                self.set_flag(cc::V, false);
                if op == 0x7B { 4 } else { 6 }
            }

            // 0x60..=0x6F: Indexed unary ops and JMP
            0x60 | 0x63 | 0x64 | 0x66 | 0x67 | 0x68 | 0x69 | 0x6A | 0x6C | 0x6D | 0x6E | 0x6F => {
                let ea = self.ea_idx(bus);
                self.exec_mem_unary(op & 0x0F, ea, true, bus)
            }

            // 0x70..=0x7F: Extended unary ops and JMP
            0x70 | 0x73 | 0x74 | 0x76 | 0x77 | 0x78 | 0x79 | 0x7A | 0x7C | 0x7D | 0x7E | 0x7F => {
                let ea = self.ea_ext(bus);
                self.exec_mem_unary(op & 0x0F, ea, false, bus)
            }

            // 0x80..=0xBF: Accumulator A, SUBD, CPX, LDS, STS, BSR/JSR
            0x80..=0xBF => self.exec_group_a(op, bus),

            // 0xC0..=0xFF: Accumulator B, ADDD, LDD, STD, LDX, STX
            0xC0..=0xFF => self.exec_group_b(op, bus),

            _ => self.illegal_opcode(bus),
        }
    }

    fn exec_mem_unary(&mut self, lo: u8, ea: u16, indexed: bool, bus: &mut impl Bus) -> u32 {
        let base_cyc = if indexed { if self.variant.has_6801_isa() { 6 } else { 7 } } else { 6 };
        match lo {
            0x00 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_neg(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x03 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_com(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x04 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_lsr(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x06 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_ror(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x07 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_asr(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x08 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_asl(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x09 => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_rol(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x0A => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_dec(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x0C => {
                let v = self.mem_read(bus, ea);
                let r = self.alu_inc(v);
                self.mem_write(bus, ea, r);
                base_cyc
            }
            0x0D => {
                let v = self.mem_read(bus, ea);
                self.alu_tst(v);
                if self.variant.is_hd63701() { 4 } else { base_cyc }
            }
            0x0E => {
                self.pc = ea;
                if indexed { if self.variant.has_6801_isa() { 3 } else { 4 } } else { 3 }
            }
            _ => {
                // 0x0F: CLR
                let r = self.alu_clr();
                self.mem_write(bus, ea, r);
                if self.variant.is_hd63701() { 5 } else { base_cyc }
            }
        }
    }

    fn exec_group_a(&mut self, op: u8, bus: &mut impl Bus) -> u32 {
        let mode = (op >> 4) & 3; // 0=IMM, 1=DIR, 2=IDX, 3=EXT
        let lo = op & 0x0F;
        let is_6801 = self.variant.has_6801_isa();

        match lo {
            0x03 => {
                // SUBD (6801/6803/HD63701)
                if !is_6801 {
                    return self.illegal_opcode(bus);
                }
                let (m, cyc) = match mode {
                    0 => (self.fetch16(bus), 4),
                    1 => {
                        let ea = self.ea_dir(bus);
                        (self.mem_read16(bus, ea), 5)
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        (self.mem_read16(bus, ea), 6)
                    }
                    _ => {
                        let ea = self.ea_ext(bus);
                        (self.mem_read16(bus, ea), 6)
                    }
                };
                let res = self.alu_sub16(self.d(), m);
                self.set_d(res);
                return cyc;
            }
            0x07 => {
                // STAA (DIR/IDX/EXT)
                let (ea, cyc) = match mode {
                    1 => (self.ea_dir(bus), if is_6801 { 3 } else { 4 }),
                    2 => (self.ea_idx(bus), if is_6801 { 4 } else { 6 }),
                    3 => (self.ea_ext(bus), if is_6801 { 4 } else { 5 }),
                    _ => return self.illegal_opcode(bus),
                };
                self.set_nz(self.a);
                self.set_flag(cc::V, false);
                self.mem_write(bus, ea, self.a);
                return cyc;
            }
            0x0C => {
                // CPX
                let (m, cyc) = match mode {
                    0 => (self.fetch16(bus), if is_6801 { 4 } else { 3 }),
                    1 => {
                        let ea = self.ea_dir(bus);
                        (self.mem_read16(bus, ea), if is_6801 { 5 } else { 4 })
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        (self.mem_read16(bus, ea), 6)
                    }
                    _ => {
                        let ea = self.ea_ext(bus);
                        (self.mem_read16(bus, ea), if is_6801 { 6 } else { 5 })
                    }
                };
                self.alu_cpx(m);
                return cyc;
            }
            0x0D => {
                // BSR (0x8D) / JSR DIR (0x9D on 6801+) / JSR IDX (0xAD) / JSR EXT (0xBD)
                return match mode {
                    0 => {
                        let rel = self.fetch8(bus) as i8;
                        self.push16(bus, self.pc);
                        self.pc = self.pc.wrapping_add(i16::from(rel) as u16);
                        if is_6801 { 6 } else { 8 }
                    }
                    1 if is_6801 => {
                        let ea = self.ea_dir(bus);
                        self.push16(bus, self.pc);
                        self.pc = ea;
                        5
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        self.push16(bus, self.pc);
                        self.pc = ea;
                        if is_6801 { 6 } else { 8 }
                    }
                    3 => {
                        let ea = self.ea_ext(bus);
                        self.push16(bus, self.pc);
                        self.pc = ea;
                        if is_6801 { 6 } else { 9 }
                    }
                    _ => self.illegal_opcode(bus),
                };
            }
            0x0E => {
                // LDS
                let (v, cyc) = match mode {
                    0 => (self.fetch16(bus), 3),
                    1 => {
                        let ea = self.ea_dir(bus);
                        (self.mem_read16(bus, ea), 4)
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        (self.mem_read16(bus, ea), if is_6801 { 5 } else { 6 })
                    }
                    _ => {
                        let ea = self.ea_ext(bus);
                        (self.mem_read16(bus, ea), 5)
                    }
                };
                self.sp = v;
                self.set_nz16(v);
                self.set_flag(cc::V, false);
                return cyc;
            }
            0x0F => {
                // STS (DIR/IDX/EXT)
                let (ea, cyc) = match mode {
                    1 => (self.ea_dir(bus), if is_6801 { 4 } else { 5 }),
                    2 => (self.ea_idx(bus), if is_6801 { 5 } else { 7 }),
                    3 => (self.ea_ext(bus), if is_6801 { 5 } else { 6 }),
                    _ => return self.illegal_opcode(bus),
                };
                self.set_nz16(self.sp);
                self.set_flag(cc::V, false);
                self.mem_write16(bus, ea, self.sp);
                return cyc;
            }
            _ => {}
        }

        let (m, cyc) = match mode {
            0 => (self.fetch8(bus), 2),
            1 => {
                let ea = self.ea_dir(bus);
                (self.mem_read(bus, ea), 3)
            }
            2 => {
                let ea = self.ea_idx(bus);
                (self.mem_read(bus, ea), if is_6801 { 4 } else { 5 })
            }
            _ => {
                let ea = self.ea_ext(bus);
                (self.mem_read(bus, ea), 4)
            }
        };

        match lo {
            0x00 => self.a = self.alu_sub(self.a, m, 0), // SUBA
            0x01 => {
                let _ = self.alu_sub(self.a, m, 0); // CMPA
            }
            0x02 => {
                let c = u8::from(self.flag(cc::C));
                self.a = self.alu_sub(self.a, m, c); // SBCA
            }
            0x04 => {
                self.a &= m; // ANDA
                self.set_nz(self.a);
                self.set_flag(cc::V, false);
            }
            0x05 => {
                let r = self.a & m; // BITA
                self.set_nz(r);
                self.set_flag(cc::V, false);
            }
            0x06 => {
                self.a = m; // LDAA
                self.set_nz(self.a);
                self.set_flag(cc::V, false);
            }
            0x08 => {
                self.a ^= m; // EORA
                self.set_nz(self.a);
                self.set_flag(cc::V, false);
            }
            0x09 => {
                let c = u8::from(self.flag(cc::C));
                self.a = self.alu_add(self.a, m, c); // ADCA
            }
            0x0A => {
                self.a |= m; // ORAA
                self.set_nz(self.a);
                self.set_flag(cc::V, false);
            }
            0x0B => self.a = self.alu_add(self.a, m, 0), // ADDA
            _ => {}
        }
        cyc
    }

    fn exec_group_b(&mut self, op: u8, bus: &mut impl Bus) -> u32 {
        let mode = (op >> 4) & 3; // 0=IMM, 1=DIR, 2=IDX, 3=EXT
        let lo = op & 0x0F;
        let is_6801 = self.variant.has_6801_isa();

        match lo {
            0x03 => {
                // ADDD (6801/6803/HD63701)
                if !is_6801 {
                    return self.illegal_opcode(bus);
                }
                let (m, cyc) = match mode {
                    0 => (self.fetch16(bus), 4),
                    1 => {
                        let ea = self.ea_dir(bus);
                        (self.mem_read16(bus, ea), 5)
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        (self.mem_read16(bus, ea), 6)
                    }
                    _ => {
                        let ea = self.ea_ext(bus);
                        (self.mem_read16(bus, ea), 6)
                    }
                };
                let res = self.alu_add16(self.d(), m);
                self.set_d(res);
                return cyc;
            }
            0x07 => {
                // STAB (DIR/IDX/EXT)
                let (ea, cyc) = match mode {
                    1 => (self.ea_dir(bus), if is_6801 { 3 } else { 4 }),
                    2 => (self.ea_idx(bus), if is_6801 { 4 } else { 6 }),
                    3 => (self.ea_ext(bus), if is_6801 { 4 } else { 5 }),
                    _ => return self.illegal_opcode(bus),
                };
                self.set_nz(self.b);
                self.set_flag(cc::V, false);
                self.mem_write(bus, ea, self.b);
                return cyc;
            }
            0x0C => {
                // LDD (6801/6803/HD63701)
                if !is_6801 {
                    return self.illegal_opcode(bus);
                }
                let (v, cyc) = match mode {
                    0 => (self.fetch16(bus), 3),
                    1 => {
                        let ea = self.ea_dir(bus);
                        (self.mem_read16(bus, ea), 4)
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        (self.mem_read16(bus, ea), 5)
                    }
                    _ => {
                        let ea = self.ea_ext(bus);
                        (self.mem_read16(bus, ea), 5)
                    }
                };
                self.set_d(v);
                self.set_nz16(v);
                self.set_flag(cc::V, false);
                return cyc;
            }
            0x0D => {
                // STD (6801/6803/HD63701: DIR/IDX/EXT)
                if !is_6801 || mode == 0 {
                    return self.illegal_opcode(bus);
                }
                let (ea, cyc) = match mode {
                    1 => (self.ea_dir(bus), 4),
                    2 => (self.ea_idx(bus), 5),
                    _ => (self.ea_ext(bus), 5),
                };
                let d = self.d();
                self.set_nz16(d);
                self.set_flag(cc::V, false);
                self.mem_write16(bus, ea, d);
                return cyc;
            }
            0x0E => {
                // LDX
                let (v, cyc) = match mode {
                    0 => (self.fetch16(bus), 3),
                    1 => {
                        let ea = self.ea_dir(bus);
                        (self.mem_read16(bus, ea), 4)
                    }
                    2 => {
                        let ea = self.ea_idx(bus);
                        (self.mem_read16(bus, ea), if is_6801 { 5 } else { 6 })
                    }
                    _ => {
                        let ea = self.ea_ext(bus);
                        (self.mem_read16(bus, ea), 5)
                    }
                };
                self.x = v;
                self.set_nz16(v);
                self.set_flag(cc::V, false);
                return cyc;
            }
            0x0F => {
                // STX (DIR/IDX/EXT)
                let (ea, cyc) = match mode {
                    1 => (self.ea_dir(bus), if is_6801 { 4 } else { 5 }),
                    2 => (self.ea_idx(bus), if is_6801 { 5 } else { 7 }),
                    3 => (self.ea_ext(bus), if is_6801 { 5 } else { 6 }),
                    _ => return self.illegal_opcode(bus),
                };
                self.set_nz16(self.x);
                self.set_flag(cc::V, false);
                self.mem_write16(bus, ea, self.x);
                return cyc;
            }
            _ => {}
        }

        let (m, cyc) = match mode {
            0 => (self.fetch8(bus), 2),
            1 => {
                let ea = self.ea_dir(bus);
                (self.mem_read(bus, ea), 3)
            }
            2 => {
                let ea = self.ea_idx(bus);
                (self.mem_read(bus, ea), if is_6801 { 4 } else { 5 })
            }
            _ => {
                let ea = self.ea_ext(bus);
                (self.mem_read(bus, ea), 4)
            }
        };

        match lo {
            0x00 => self.b = self.alu_sub(self.b, m, 0), // SUBB
            0x01 => {
                let _ = self.alu_sub(self.b, m, 0); // CMPB
            }
            0x02 => {
                let c = u8::from(self.flag(cc::C));
                self.b = self.alu_sub(self.b, m, c); // SBCB
            }
            0x04 => {
                self.b &= m; // ANDB
                self.set_nz(self.b);
                self.set_flag(cc::V, false);
            }
            0x05 => {
                let r = self.b & m; // BITB
                self.set_nz(r);
                self.set_flag(cc::V, false);
            }
            0x06 => {
                self.b = m; // LDAB
                self.set_nz(self.b);
                self.set_flag(cc::V, false);
            }
            0x08 => {
                self.b ^= m; // EORB
                self.set_nz(self.b);
                self.set_flag(cc::V, false);
            }
            0x09 => {
                let c = u8::from(self.flag(cc::C));
                self.b = self.alu_add(self.b, m, c); // ADCB
            }
            0x0A => {
                self.b |= m; // ORAB
                self.set_nz(self.b);
                self.set_flag(cc::V, false);
            }
            0x0B => self.b = self.alu_add(self.b, m, 0), // ADDB
            _ => {}
        }
        cyc
    }
}
