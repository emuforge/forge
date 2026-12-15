//! Hitachi HD6309 instruction decoder and executor (6809 emulation mode + HD6309 native mode).

use crate::{Bus, Cpu, Ea, cc, md, vector};

impl Cpu {
    /// Execute one HD6309 instruction (starting from an opcode fetch).
    pub(crate) fn step_hd6309(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.fetch_opcode8(bus);
        match op {
            0x10 => {
                let op2 = self.fetch_opcode8(bus);
                self.exec_hd6309_page2(bus, op2)
            }
            0x11 => {
                let op3 = self.fetch_opcode8(bus);
                self.exec_hd6309_page3(bus, op3)
            }
            _ => self.exec_hd6309_page1(bus, op),
        }
    }

    // ---- HD6309 indexed addressing ----

    pub(crate) fn ea_hd6309_indexed(&mut self, bus: &mut impl Bus) -> Ea {
        let post = self.fetch8(bus);
        let native = self.is_native();

        if (post & 0x80) == 0 {
            let rr = (post >> 5) & 3;
            let off = ((post as i8) << 3) >> 3;
            let addr = self.get_idx_reg(rr).wrapping_add_signed(i16::from(off));
            let extra = u32::from(!native);
            if extra > 0 {
                bus.idle(extra);
            }
            return Ea { addr, cycles: extra };
        }

        // HD6309 W-relative indexed modes (distinct postbytes).
        match post {
            0x8F => {
                // ,W (0 extra cycles)
                return Ea { addr: self.w(), cycles: 0 };
            }
            0x90 => {
                // [,W] (+3 cycles)
                let ptr = self.w();
                let addr = Self::read16(bus, ptr);
                bus.idle(1);
                return Ea { addr, cycles: 3 };
            }
            0xAF => {
                // n16,W (+2 native / +4 emu)
                let off = self.fetch16(bus);
                let addr = self.w().wrapping_add(off);
                let idle = if native { 0 } else { 2 };
                if idle > 0 {
                    bus.idle(idle);
                }
                return Ea { addr, cycles: 2 + idle };
            }
            0xB0 => {
                // [n16,W]
                let off = self.fetch16(bus);
                let ptr = self.w().wrapping_add(off);
                let addr = Self::read16(bus, ptr);
                let idle = if native { 1 } else { 3 };
                bus.idle(idle);
                return Ea { addr, cycles: 4 + idle };
            }
            0xCF => {
                // ,W++
                let base = self.w();
                self.set_w(base.wrapping_add(2));
                let extra = if native { 1 } else { 3 };
                bus.idle(extra);
                return Ea { addr: base, cycles: extra };
            }
            0xD0 => {
                // [,W++]
                let base = self.w();
                self.set_w(base.wrapping_add(2));
                let addr = Self::read16(bus, base);
                let idle = if native { 2 } else { 4 };
                bus.idle(idle);
                return Ea { addr, cycles: 2 + idle };
            }
            0xEF => {
                // ,--W
                let addr = self.w().wrapping_sub(2);
                self.set_w(addr);
                let extra = if native { 1 } else { 3 };
                bus.idle(extra);
                return Ea { addr, cycles: extra };
            }
            0xF0 => {
                // [,--W]
                let ptr = self.w().wrapping_sub(2);
                self.set_w(ptr);
                let addr = Self::read16(bus, ptr);
                let idle = if native { 2 } else { 4 };
                bus.idle(idle);
                return Ea { addr, cycles: 2 + idle };
            }
            _ => {}
        }

        let rr = (post >> 5) & 3;
        let indirect = (post & 0x10) != 0;
        let mode = post & 0x0F;

        let (mut addr, mut extra) = match mode {
            0x00 => {
                // ,R+
                let base = self.get_idx_reg(rr);
                self.set_idx_reg(rr, base.wrapping_add(1));
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                (base, idle)
            }
            0x01 => {
                // ,R++
                let base = self.get_idx_reg(rr);
                self.set_idx_reg(rr, base.wrapping_add(2));
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                (base, idle)
            }
            0x02 => {
                // ,-R
                let base = self.get_idx_reg(rr).wrapping_sub(1);
                self.set_idx_reg(rr, base);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                (base, idle)
            }
            0x03 => {
                // ,--R
                let base = self.get_idx_reg(rr).wrapping_sub(2);
                self.set_idx_reg(rr, base);
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                (base, idle)
            }
            0x04 => {
                // ,R
                (self.get_idx_reg(rr), 0)
            }
            0x05 => {
                // B,R
                let off = i16::from(self.b as i8);
                let a = self.get_idx_reg(rr).wrapping_add_signed(off);
                let idle = 1;
                bus.idle(idle);
                (a, idle)
            }
            0x06 => {
                // A,R
                let off = i16::from(self.a as i8);
                let a = self.get_idx_reg(rr).wrapping_add_signed(off);
                let idle = 1;
                bus.idle(idle);
                (a, idle)
            }
            0x07 => {
                // E,R (HD6309)
                let off = i16::from(self.e as i8);
                let a = self.get_idx_reg(rr).wrapping_add_signed(off);
                let idle = 1;
                bus.idle(idle);
                (a, idle)
            }
            0x08 => {
                // n8,R
                let off = i16::from(self.fetch8(bus) as i8);
                (self.get_idx_reg(rr).wrapping_add_signed(off), 1)
            }
            0x09 => {
                // n16,R
                let off = self.fetch16(bus);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                (self.get_idx_reg(rr).wrapping_add(off), 2 + idle)
            }
            0x0A => {
                // F,R (HD6309)
                let off = i16::from(self.f as i8);
                let a = self.get_idx_reg(rr).wrapping_add_signed(off);
                let idle = 1;
                bus.idle(idle);
                (a, idle)
            }
            0x0B => {
                // D,R
                let off = self.d();
                let idle = if native { 2 } else { 4 };
                bus.idle(idle);
                (self.get_idx_reg(rr).wrapping_add(off), idle)
            }
            0x0C => {
                // n8,PC
                let off = i16::from(self.fetch8(bus) as i8);
                (self.pc.wrapping_add_signed(off), 1)
            }
            0x0D => {
                // n16,PC
                let off = self.fetch16(bus);
                let idle = if native { 1 } else { 3 };
                bus.idle(idle);
                (self.pc.wrapping_add(off), 2 + idle)
            }
            0x0E => {
                // W,R (HD6309)
                let off = self.w();
                let idle = if native { 2 } else { 4 };
                bus.idle(idle);
                (self.get_idx_reg(rr).wrapping_add(off), idle)
            }
            _ => {
                // 0x0F with indirect -> [nnnn] extended indirect
                let a = self.fetch16(bus);
                (a, 2)
            }
        };

        if indirect {
            addr = Self::read16(bus, addr);
            bus.idle(1);
            extra += 3;
        }
        Ea { addr, cycles: extra }
    }

    // ---- HD6309 TFR / EXG / Inter-Register helpers ----

    fn hd6309_is_reg16(code: u8) -> bool {
        (code & 0x0F) < 8
    }

    fn hd6309_is_zero(code: u8) -> bool {
        matches!(code & 0x0F, 0x0C | 0x0D)
    }

    fn hd6309_read_reg16(&self, code: u8) -> u16 {
        match code & 0x0F {
            0x0 => self.d(),
            0x1 => self.x,
            0x2 => self.y,
            0x3 => self.u,
            0x4 => self.s,
            0x5 => self.pc,
            0x6 => self.w(),
            0x7 => self.v,
            0x8 => u16::from(self.a),
            0x9 => u16::from(self.b),
            0xA => u16::from(self.cc),
            0xB => u16::from(self.dp),
            0xC | 0xD => 0,
            0xE => u16::from(self.e),
            _ => u16::from(self.f),
        }
    }

    fn hd6309_write_reg16(&mut self, code: u8, val: u16) {
        match code & 0x0F {
            0x0 => self.set_d(val),
            0x1 => self.x = val,
            0x2 => self.y = val,
            0x3 => self.u = val,
            0x4 => {
                self.s = val;
                self.nmi_armed = true;
            }
            0x5 => self.pc = val,
            0x6 => self.set_w(val),
            0x7 => self.v = val,
            0x8 => self.a = val as u8,
            0x9 => self.b = val as u8,
            0xA => self.cc = val as u8,
            0xB => self.dp = val as u8,
            0xC | 0xD => {}
            0xE => self.e = val as u8,
            _ => self.f = val as u8,
        }
    }

    fn hd6309_read_reg8(&self, code: u8) -> u8 {
        match code & 0x0F {
            0x0 => self.b,
            0x1 => self.x as u8,
            0x2 => self.y as u8,
            0x3 => self.u as u8,
            0x4 => self.s as u8,
            0x5 => self.pc as u8,
            0x6 => self.f,
            0x7 => self.v as u8,
            0x8 => self.a,
            0x9 => self.b,
            0xA => self.cc,
            0xB => self.dp,
            0xC | 0xD => 0,
            0xE => self.e,
            _ => self.f,
        }
    }

    fn hd6309_write_reg8(&mut self, code: u8, val: u8) {
        match code & 0x0F {
            0x0 => self.set_d(u16::from(val)),
            0x1 => self.x = u16::from(val),
            0x2 => self.y = u16::from(val),
            0x3 => self.u = u16::from(val),
            0x4 => {
                self.s = u16::from(val);
                self.nmi_armed = true;
            }
            0x5 => self.pc = u16::from(val),
            0x6 => self.set_w(u16::from(val)),
            0x7 => self.v = u16::from(val),
            0x8 => self.a = val,
            0x9 => self.b = val,
            0xA => self.cc = val,
            0xB => self.dp = val,
            0xC | 0xD => {}
            0xE => self.e = val,
            _ => self.f = val,
        }
    }

    fn exec_hd6309_tfr(&mut self, post: u8) {
        let src = (post >> 4) & 0x0F;
        let dst = post & 0x0F;
        if Self::hd6309_is_reg16(dst) {
            let v = self.hd6309_read_reg16(src);
            self.hd6309_write_reg16(dst, v);
        } else {
            let v = self.hd6309_read_reg8(src);
            self.hd6309_write_reg8(dst, v);
        }
    }

    fn exec_hd6309_exg(&mut self, post: u8) {
        let r1 = (post >> 4) & 0x0F;
        let r2 = post & 0x0F;
        let v1_16 = self.hd6309_read_reg16(r1);
        let v2_16 = self.hd6309_read_reg16(r2);
        let v1_8 = self.hd6309_read_reg8(r1);
        let v2_8 = self.hd6309_read_reg8(r2);

        if Self::hd6309_is_reg16(r1) {
            self.hd6309_write_reg16(r1, v2_16);
        } else {
            self.hd6309_write_reg8(r1, v2_8);
        }
        if Self::hd6309_is_reg16(r2) {
            self.hd6309_write_reg16(r2, v1_16);
        } else {
            self.hd6309_write_reg8(r2, v1_8);
        }
    }

    /// Execute HD6309 inter-register operation (`ADDR`, `ADCR`, `SUBR`, `SBCR`, `ANDR`, `ORR`, `EORR`, `CMPR`).
    fn exec_hd6309_inter_reg(&mut self, op: u8, post: u8) {
        let r1 = (post >> 4) & 0x0F;
        let r2 = post & 0x0F;
        let is_16 = if Self::hd6309_is_zero(r2) {
            Self::hd6309_is_reg16(r1)
        } else {
            Self::hd6309_is_reg16(r2)
        };

        if is_16 {
            let rhs = self.hd6309_read_reg16(r1);
            let lhs = self.hd6309_read_reg16(r2);
            let c = u16::from((self.cc & cc::C) != 0);
            let res = match op {
                0x30 => self.alu_add16(lhs, rhs, 0),
                0x31 => self.alu_add16(lhs, rhs, c),
                0x32 => self.alu_sub16(lhs, rhs, 0),
                0x33 => self.alu_sub16(lhs, rhs, c),
                0x34 => {
                    let r = lhs & rhs;
                    self.set_nz16(r);
                    r
                }
                0x35 => {
                    let r = lhs | rhs;
                    self.set_nz16(r);
                    r
                }
                0x36 => {
                    let r = lhs ^ rhs;
                    self.set_nz16(r);
                    r
                }
                _ => {
                    let _ = self.alu_sub16(lhs, rhs, 0);
                    return;
                }
            };
            self.hd6309_write_reg16(r2, res);
        } else {
            let rhs = self.hd6309_read_reg8(r1);
            let lhs = self.hd6309_read_reg8(r2);
            let c = u8::from((self.cc & cc::C) != 0);
            let res = match op {
                0x30 => self.alu_add8(lhs, rhs, 0),
                0x31 => self.alu_add8(lhs, rhs, c),
                0x32 => self.alu_sub8(lhs, rhs, 0),
                0x33 => self.alu_sub8(lhs, rhs, c),
                0x34 => {
                    let r = lhs & rhs;
                    self.set_nz8(r);
                    r
                }
                0x35 => {
                    let r = lhs | rhs;
                    self.set_nz8(r);
                    r
                }
                0x36 => {
                    let r = lhs ^ rhs;
                    self.set_nz8(r);
                    r
                }
                _ => {
                    let _ = self.alu_sub8(lhs, rhs, 0);
                    return;
                }
            };
            self.hd6309_write_reg8(r2, res);
        }
    }

    // ---- HD6309 Bit Manipulation helpers ----

    fn exec_hd6309_bit_mem(&mut self, bus: &mut impl Bus, op: u8, imm: u8, addr: u16) {
        let v = bus.read(addr);
        match op & 0x0F {
            0x01 => {
                // OIM
                let r = v | imm;
                self.set_nz8(r);
                bus.write(addr, r);
            }
            0x02 => {
                // AIM
                let r = v & imm;
                self.set_nz8(r);
                bus.write(addr, r);
            }
            0x05 => {
                // EIM
                let r = v ^ imm;
                self.set_nz8(r);
                bus.write(addr, r);
            }
            _ => {
                // TIM (0x0B): test only, no writeback
                let r = v & imm;
                self.set_nz8(r);
            }
        }
    }

    fn exec_hd6309_bit_transfer(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        let post = self.fetch8(bus);
        let reg_sel = (post >> 6) & 3;
        if reg_sel == 3 {
            return self.trigger_trap(bus, md::ILLEGAL);
        }
        let rbit = (post >> 3) & 7;
        let mbit = post & 7;
        let addr = self.ea_direct(bus);

        let reg_val = match reg_sel {
            0 => self.cc,
            1 => self.a,
            _ => self.b,
        };
        let mem_val = bus.read(addr);
        let rb = (reg_val >> rbit) & 1;
        let mb = (mem_val >> mbit) & 1;

        match op {
            0x30..=0x36 => {
                let new_bit = match op {
                    0x30 => rb & mb,       // BAND
                    0x31 => rb & (mb ^ 1), // BIAND
                    0x32 => rb | mb,       // BOR
                    0x33 => rb | (mb ^ 1), // BIOR
                    0x34 => rb ^ mb,       // BEOR
                    0x35 => rb ^ (mb ^ 1), // BIEOR
                    _ => mb,               // LDBT (0x36)
                };
                let updated = (reg_val & !(1 << rbit)) | (new_bit << rbit);
                match reg_sel {
                    0 => self.cc = updated,
                    1 => self.a = updated,
                    _ => self.b = updated,
                }
                let idle = if self.is_native() { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            _ => {
                // STBT (0x37): mem[mbit] = reg[rbit]
                let updated = (mem_val & !(1 << mbit)) | (rb << mbit);
                bus.write(addr, updated);
                let idle = if self.is_native() { 1 } else { 2 };
                bus.idle(idle);
                6 + idle
            }
        }
    }

    // ---- HD6309 TFM (Transfer Memory) ----

    fn tfm_read_reg(&self, code: u8) -> Option<u16> {
        match code {
            0 => Some(self.d()),
            1 => Some(self.x),
            2 => Some(self.y),
            3 => Some(self.u),
            4 => Some(self.s),
            _ => None,
        }
    }

    fn tfm_write_reg(&mut self, code: u8, val: u16) {
        match code {
            0 => self.set_d(val),
            1 => self.x = val,
            2 => self.y = val,
            3 => self.u = val,
            4 => {
                self.s = val;
                self.nmi_armed = true;
            }
            _ => {}
        }
    }

    fn exec_hd6309_tfm(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        let post = self.fetch8(bus);
        let r0 = (post >> 4) & 0x0F;
        let r1 = post & 0x0F;
        let (Some(mut src), Some(mut dst)) = (self.tfm_read_reg(r0), self.tfm_read_reg(r1)) else {
            return self.trigger_trap(bus, md::ILLEGAL);
        };

        let mut count = self.w();
        bus.idle(3);
        let mut cycles: u32 = 6;

        while count != 0 {
            let val = bus.read(src);
            bus.write(dst, val);
            match op {
                0x38 => {
                    src = src.wrapping_add(1);
                    dst = dst.wrapping_add(1);
                }
                0x39 => {
                    src = src.wrapping_sub(1);
                    dst = dst.wrapping_sub(1);
                }
                0x3A => {
                    src = src.wrapping_add(1);
                }
                _ => {
                    dst = dst.wrapping_add(1);
                }
            }
            count = count.wrapping_sub(1);
            self.tfm_write_reg(r0, src);
            self.tfm_write_reg(r1, dst);
            self.set_w(count);
            bus.idle(1);
            cycles += 3;

            if count != 0 && self.has_pending_interrupt() {
                // Rewind PC to the `0x11 0x3x post` TFM instruction so RTI resumes it.
                self.pc = self.pc.wrapping_sub(3);
                break;
            }
        }
        cycles
    }

    // ---- HD6309 Page 1 ----

    #[allow(clippy::too_many_lines)]
    fn exec_hd6309_page1(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        let native = self.is_native();
        match op {
            // Direct page memory ops ($00..$0F)
            0x00 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_neg8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x01 | 0x02 | 0x05 | 0x0B => {
                let imm = self.fetch8(bus);
                let a = self.ea_direct(bus);
                self.exec_hd6309_bit_mem(bus, op, imm, a);
                let base = if op == 0x0B { 4 } else { 5 };
                let idle = u32::from(!native) + 1;
                bus.idle(idle);
                base + idle
            }
            0x03 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_com8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x04 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_lsr8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x06 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_ror8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x07 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_asr8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x08 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_asl8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x09 => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_rol8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x0A => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_dec8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x0C => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                let r = self.alu_inc8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }
            0x0D => {
                let a = self.ea_direct(bus);
                let v = bus.read(a);
                self.set_nz8(v);
                let idle = if native { 1 } else { 3 };
                bus.idle(idle);
                3 + idle
            }
            0x0E => {
                let a = self.ea_direct(bus);
                self.pc = a;
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x0F => {
                let a = self.ea_direct(bus);
                let _ = bus.read(a);
                let r = self.alu_clr8();
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle
            }

            // Control & misc ($12..$1F)
            0x12 => {
                // NOP
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x13 => {
                // SYNC
                self.sync = true;
                bus.idle(1);
                2
            }
            0x14 => {
                // SEXW (HD6309): sign-extend W into D
                let w = self.w();
                let d = if (w & 0x8000) != 0 { 0xFFFF } else { 0x0000 };
                self.set_d(d);
                self.cc &= !(cc::N | cc::Z);
                if (w & 0x8000) != 0 {
                    self.cc |= cc::N;
                }
                if w == 0 {
                    self.cc |= cc::Z;
                }
                bus.idle(3);
                4
            }
            0x16 => {
                // LBRA rel16
                let off = self.fetch16(bus);
                self.pc = self.pc.wrapping_add(off);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                3 + idle
            }
            0x17 => {
                // LBSR rel16
                let off = self.fetch16(bus);
                self.push_s16(bus, self.pc);
                self.pc = self.pc.wrapping_add(off);
                let idle = if native { 2 } else { 4 };
                bus.idle(idle);
                5 + idle
            }
            0x19 => {
                // DAA
                self.alu_daa();
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x1A => {
                // ORCC #imm
                let imm = self.fetch8(bus);
                self.cc |= imm;
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x1C => {
                // ANDCC #imm
                let imm = self.fetch8(bus);
                self.cc &= imm;
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x1D => {
                // SEX
                self.a = if (self.b & 0x80) != 0 { 0xFF } else { 0x00 };
                self.cc &= !(cc::N | cc::Z);
                if (self.a & 0x80) != 0 {
                    self.cc |= cc::N;
                }
                if self.d() == 0 {
                    self.cc |= cc::Z;
                }
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x1E => {
                // EXG
                let post = self.fetch8(bus);
                self.exec_hd6309_exg(post);
                let idle = if native { 3 } else { 6 };
                bus.idle(idle);
                2 + idle
            }
            0x1F => {
                // TFR
                let post = self.fetch8(bus);
                self.exec_hd6309_tfr(post);
                let idle = if native { 2 } else { 4 };
                bus.idle(idle);
                2 + idle
            }

            // Short branches ($20..$2F)
            0x20..=0x2F => {
                let off = i16::from(self.fetch8(bus) as i8);
                if self.eval_branch(op) {
                    self.pc = self.pc.wrapping_add_signed(off);
                }
                bus.idle(1);
                3
            }

            // LEA, PSH/PUL, RTS, ABX, RTI, CWAI, MUL, SWI ($30..$3F)
            0x30 => {
                let ea = self.ea_hd6309_indexed(bus);
                self.x = ea.addr;
                self.cc = (self.cc & !cc::Z) | if self.x == 0 { cc::Z } else { 0 };
                bus.idle(2);
                4 + ea.cycles
            }
            0x31 => {
                let ea = self.ea_hd6309_indexed(bus);
                self.y = ea.addr;
                self.cc = (self.cc & !cc::Z) | if self.y == 0 { cc::Z } else { 0 };
                bus.idle(2);
                4 + ea.cycles
            }
            0x32 => {
                let ea = self.ea_hd6309_indexed(bus);
                self.s = ea.addr;
                self.nmi_armed = true;
                bus.idle(2);
                4 + ea.cycles
            }
            0x33 => {
                let ea = self.ea_hd6309_indexed(bus);
                self.u = ea.addr;
                bus.idle(2);
                4 + ea.cycles
            }
            0x34 => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_pshs(bus, mask);
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                2 + idle + bytes
            }
            0x35 => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_puls(bus, mask);
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                2 + idle + bytes
            }
            0x36 => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_pshu(bus, mask);
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                2 + idle + bytes
            }
            0x37 => {
                let mask = self.fetch8(bus);
                let bytes = self.exec_pulu(bus, mask);
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                2 + idle + bytes
            }
            0x39 => {
                // RTS
                self.pc = self.pull_s16(bus);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                3 + idle
            }
            0x3A => {
                // ABX
                self.x = self.x.wrapping_add(u16::from(self.b));
                let idle = if native { 0 } else { 2 };
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x3B => {
                // RTI
                self.exec_rti(bus)
            }
            0x3C => {
                // CWAI #imm
                let imm = self.fetch8(bus);
                self.cc &= imm;
                self.push_entire(bus);
                self.cwai = true;
                let extra = if native { 8 } else { 6 };
                bus.idle(extra);
                2 + extra + if native { 14 } else { 12 }
            }
            0x3D => {
                // MUL
                self.alu_mul();
                let idle = if native { 9 } else { 10 };
                bus.idle(idle);
                1 + idle
            }
            0x3F => {
                // SWI
                self.service_interrupt(bus, vector::SWI, true, cc::I | cc::F)
            }

            // Inherent A ops ($40..$4F)
            0x40 => {
                self.a = self.alu_neg8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x43 => {
                self.a = self.alu_com8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x44 => {
                self.a = self.alu_lsr8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x46 => {
                self.a = self.alu_ror8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x47 => {
                self.a = self.alu_asr8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x48 => {
                self.a = self.alu_asl8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x49 => {
                self.a = self.alu_rol8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x4A => {
                self.a = self.alu_dec8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x4C => {
                self.a = self.alu_inc8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x4D => {
                self.set_nz8(self.a);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x4F => {
                self.a = self.alu_clr8();
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }

            // Inherent B ops ($50..$5F)
            0x50 => {
                self.b = self.alu_neg8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x53 => {
                self.b = self.alu_com8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x54 => {
                self.b = self.alu_lsr8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x56 => {
                self.b = self.alu_ror8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x57 => {
                self.b = self.alu_asr8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x58 => {
                self.b = self.alu_asl8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x59 => {
                self.b = self.alu_rol8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x5A => {
                self.b = self.alu_dec8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x5C => {
                self.b = self.alu_inc8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x5D => {
                self.set_nz8(self.b);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }
            0x5F => {
                self.b = self.alu_clr8();
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                1 + idle
            }

            // Indexed memory ops ($60..$6F)
            0x60 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_neg8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x61 | 0x62 | 0x65 | 0x6B => {
                let imm = self.fetch8(bus);
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_hd6309_bit_mem(bus, op, imm, ea.addr);
                let base = if op == 0x6B { 4 } else { 5 };
                let idle = u32::from(!native) + 1;
                bus.idle(idle);
                base + idle + ea.cycles
            }
            0x63 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_com8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x64 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_lsr8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x66 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_ror8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x67 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_asr8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x68 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_asl8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x69 => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_rol8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x6A => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_dec8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x6C => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                let r = self.alu_inc8(v);
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }
            0x6D => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = bus.read(ea.addr);
                self.set_nz8(v);
                let idle = if native { 1 } else { 3 };
                bus.idle(idle);
                3 + idle + ea.cycles
            }
            0x6E => {
                let ea = self.ea_hd6309_indexed(bus);
                self.pc = ea.addr;
                bus.idle(1);
                3 + ea.cycles
            }
            0x6F => {
                let ea = self.ea_hd6309_indexed(bus);
                let _ = bus.read(ea.addr);
                let r = self.alu_clr8();
                bus.write(ea.addr, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                4 + idle + ea.cycles
            }

            // Extended memory ops ($70..$7F)
            0x70 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_neg8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x71 | 0x72 | 0x75 | 0x7B => {
                let imm = self.fetch8(bus);
                let a = self.ea_extended(bus);
                self.exec_hd6309_bit_mem(bus, op, imm, a);
                let base = if op == 0x7B { 5 } else { 6 };
                let idle = u32::from(!native) + 1;
                bus.idle(idle);
                base + idle
            }
            0x73 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_com8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x74 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_lsr8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x76 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_ror8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x77 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_asr8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x78 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_asl8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x79 => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_rol8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x7A => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_dec8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x7C => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                let r = self.alu_inc8(v);
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }
            0x7D => {
                let a = self.ea_extended(bus);
                let v = bus.read(a);
                self.set_nz8(v);
                let idle = if native { 1 } else { 3 };
                bus.idle(idle);
                4 + idle
            }
            0x7E => {
                let a = self.ea_extended(bus);
                self.pc = a;
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                3 + idle
            }
            0x7F => {
                let a = self.ea_extended(bus);
                let _ = bus.read(a);
                let r = self.alu_clr8();
                bus.write(a, r);
                let idle = if native { 1 } else { 2 };
                bus.idle(idle);
                5 + idle
            }

            // Register A / D / X / BSR / JSR ($80..$BF)
            0x80 => {
                let v = self.fetch8(bus);
                self.a = self.alu_sub8(self.a, v, 0);
                2
            }
            0x81 => {
                let v = self.fetch8(bus);
                let _ = self.alu_sub8(self.a, v, 0);
                2
            }
            0x82 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_sub8(self.a, v, c);
                2
            }
            0x83 => {
                let v = self.fetch16(bus);
                let res = self.alu_sub16(self.d(), v, 0);
                self.set_d(res);
                bus.idle(1);
                4
            }
            0x84 => {
                let v = self.fetch8(bus);
                self.a &= v;
                self.set_nz8(self.a);
                2
            }
            0x85 => {
                let v = self.fetch8(bus);
                self.set_nz8(self.a & v);
                2
            }
            0x86 => {
                let v = self.fetch8(bus);
                self.a = v;
                self.set_nz8(self.a);
                2
            }
            0x88 => {
                let v = self.fetch8(bus);
                self.a ^= v;
                self.set_nz8(self.a);
                2
            }
            0x89 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_add8(self.a, v, c);
                2
            }
            0x8A => {
                let v = self.fetch8(bus);
                self.a |= v;
                self.set_nz8(self.a);
                2
            }
            0x8B => {
                let v = self.fetch8(bus);
                self.a = self.alu_add8(self.a, v, 0);
                2
            }
            0x8C => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.x, v, 0);
                bus.idle(1);
                4
            }
            0x8D => {
                // BSR rel8
                let off = i16::from(self.fetch8(bus) as i8);
                self.push_s16(bus, self.pc);
                self.pc = self.pc.wrapping_add_signed(off);
                let idle = if native { 2 } else { 3 };
                bus.idle(idle);
                4 + idle
            }
            0x8E => {
                let v = self.fetch16(bus);
                self.x = v;
                self.set_nz16(v);
                3
            }

            // Direct A / D / X / JSR ($90..$9F)
            0x90..=0x9F => {
                let a = self.ea_direct(bus);
                self.exec_group_a_mem(bus, op & 0x0F, a, 2)
            }
            // Indexed A / D / X / JSR ($A0..$AF)
            0xA0..=0xAF => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_group_a_mem(bus, op & 0x0F, ea.addr, 2 + ea.cycles)
            }
            // Extended A / D / X / JSR ($B0..$BF)
            0xB0..=0xBF => {
                let a = self.ea_extended(bus);
                self.exec_group_a_mem(bus, op & 0x0F, a, 3)
            }

            // Register B / D / U / LDQ ($C0..$CF)
            0xC0 => {
                let v = self.fetch8(bus);
                self.b = self.alu_sub8(self.b, v, 0);
                2
            }
            0xC1 => {
                let v = self.fetch8(bus);
                let _ = self.alu_sub8(self.b, v, 0);
                2
            }
            0xC2 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_sub8(self.b, v, c);
                2
            }
            0xC3 => {
                let v = self.fetch16(bus);
                let res = self.alu_add16(self.d(), v, 0);
                self.set_d(res);
                bus.idle(1);
                4
            }
            0xC4 => {
                let v = self.fetch8(bus);
                self.b &= v;
                self.set_nz8(self.b);
                2
            }
            0xC5 => {
                let v = self.fetch8(bus);
                self.set_nz8(self.b & v);
                2
            }
            0xC6 => {
                let v = self.fetch8(bus);
                self.b = v;
                self.set_nz8(self.b);
                2
            }
            0xC8 => {
                let v = self.fetch8(bus);
                self.b ^= v;
                self.set_nz8(self.b);
                2
            }
            0xC9 => {
                let v = self.fetch8(bus);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_add8(self.b, v, c);
                2
            }
            0xCA => {
                let v = self.fetch8(bus);
                self.b |= v;
                self.set_nz8(self.b);
                2
            }
            0xCB => {
                let v = self.fetch8(bus);
                self.b = self.alu_add8(self.b, v, 0);
                2
            }
            0xCC => {
                let v = self.fetch16(bus);
                self.set_d(v);
                self.set_nz16(v);
                3
            }
            0xCD => {
                // LDQ #imm32 (HD6309)
                let hi = self.fetch16(bus);
                let lo = self.fetch16(bus);
                let q = (u32::from(hi) << 16) | u32::from(lo);
                self.set_q(q);
                self.set_nz32(q);
                5
            }
            0xCE => {
                let v = self.fetch16(bus);
                self.u = v;
                self.set_nz16(v);
                3
            }

            // Direct B / D / U ($D0..$DF)
            0xD0..=0xDF => {
                let a = self.ea_direct(bus);
                self.exec_group_b_mem(bus, op & 0x0F, a, 2)
            }
            // Indexed B / D / U ($E0..$EF)
            0xE0..=0xEF => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_group_b_mem(bus, op & 0x0F, ea.addr, 2 + ea.cycles)
            }
            // Extended B / D / U ($F0..$FF)
            0xF0..=0xFF => {
                let a = self.ea_extended(bus);
                self.exec_group_b_mem(bus, op & 0x0F, a, 3)
            }

            // Illegal opcode trap ($FFF0)
            _ => self.trigger_trap(bus, md::ILLEGAL),
        }
    }

    fn exec_group_a_mem(&mut self, bus: &mut impl Bus, lo: u8, addr: u16, base: u32) -> u32 {
        let native = self.is_native();
        let extra = u32::from(!native);
        match lo {
            0x0 => {
                let v = bus.read(addr);
                self.a = self.alu_sub8(self.a, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x1 => {
                let v = bus.read(addr);
                let _ = self.alu_sub8(self.a, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x2 => {
                let v = bus.read(addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_sub8(self.a, v, c);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x3 => {
                let v = Self::read16(bus, addr);
                let res = self.alu_sub16(self.d(), v, 0);
                self.set_d(res);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x4 => {
                let v = bus.read(addr);
                self.a &= v;
                self.set_nz8(self.a);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x5 => {
                let v = bus.read(addr);
                self.set_nz8(self.a & v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x6 => {
                let v = bus.read(addr);
                self.a = v;
                self.set_nz8(self.a);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x7 => {
                self.set_nz8(self.a);
                bus.write(addr, self.a);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x8 => {
                let v = bus.read(addr);
                self.a ^= v;
                self.set_nz8(self.a);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x9 => {
                let v = bus.read(addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.a = self.alu_add8(self.a, v, c);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xA => {
                let v = bus.read(addr);
                self.a |= v;
                self.set_nz8(self.a);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xB => {
                let v = bus.read(addr);
                self.a = self.alu_add8(self.a, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xC => {
                let v = Self::read16(bus, addr);
                let _ = self.alu_sub16(self.x, v, 0);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0xD => {
                // JSR
                self.push_s16(bus, self.pc);
                self.pc = addr;
                bus.idle(2 + extra);
                base + 4 + extra
            }
            0xE => {
                let v = Self::read16(bus, addr);
                self.x = v;
                self.set_nz16(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            _ => {
                // STX
                self.set_nz16(self.x);
                Self::write16(bus, addr, self.x);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
        }
    }

    fn exec_group_b_mem(&mut self, bus: &mut impl Bus, lo: u8, addr: u16, base: u32) -> u32 {
        let native = self.is_native();
        let extra = u32::from(!native);
        match lo {
            0x0 => {
                let v = bus.read(addr);
                self.b = self.alu_sub8(self.b, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x1 => {
                let v = bus.read(addr);
                let _ = self.alu_sub8(self.b, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x2 => {
                let v = bus.read(addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_sub8(self.b, v, c);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x3 => {
                let v = Self::read16(bus, addr);
                let res = self.alu_add16(self.d(), v, 0);
                self.set_d(res);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x4 => {
                let v = bus.read(addr);
                self.b &= v;
                self.set_nz8(self.b);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x5 => {
                let v = bus.read(addr);
                self.set_nz8(self.b & v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x6 => {
                let v = bus.read(addr);
                self.b = v;
                self.set_nz8(self.b);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x7 => {
                self.set_nz8(self.b);
                bus.write(addr, self.b);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x8 => {
                let v = bus.read(addr);
                self.b ^= v;
                self.set_nz8(self.b);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x9 => {
                let v = bus.read(addr);
                let c = u8::from((self.cc & cc::C) != 0);
                self.b = self.alu_add8(self.b, v, c);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xA => {
                let v = bus.read(addr);
                self.b |= v;
                self.set_nz8(self.b);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xB => {
                let v = bus.read(addr);
                self.b = self.alu_add8(self.b, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xC => {
                let v = Self::read16(bus, addr);
                self.set_d(v);
                self.set_nz16(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            0xD => {
                let d = self.d();
                self.set_nz16(d);
                Self::write16(bus, addr, d);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            0xE => {
                let v = Self::read16(bus, addr);
                self.u = v;
                self.set_nz16(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            _ => {
                self.set_nz16(self.u);
                Self::write16(bus, addr, self.u);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
        }
    }

    // ---- HD6309 Page 2 ($10 prefix) ----

    #[allow(clippy::too_many_lines)]
    fn exec_hd6309_page2(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        let native = self.is_native();
        match op {
            // Long conditional branches ($10 $21..$2F)
            0x21..=0x2F => {
                let off = self.fetch16(bus);
                if self.eval_branch(op) {
                    self.pc = self.pc.wrapping_add(off);
                    let idle = if native { 1 } else { 2 };
                    bus.idle(idle);
                    4 + idle
                } else {
                    bus.idle(1);
                    5
                }
            }

            // Inter-register ALU ops ($10 $30..$37)
            0x30..=0x37 => {
                let post = self.fetch8(bus);
                self.exec_hd6309_inter_reg(op, post);
                bus.idle(1);
                4
            }

            // Stack W ops ($10 $38..$3B)
            0x38 => {
                // PSHSW
                self.push_s16(bus, self.w());
                bus.idle(2);
                6
            }
            0x39 => {
                // PULSW
                let w = self.pull_s16(bus);
                self.set_w(w);
                bus.idle(2);
                6
            }
            0x3A => {
                // PSHUW
                self.push_u16(bus, self.w());
                bus.idle(2);
                6
            }
            0x3B => {
                // PULUW
                let w = self.pull_u16(bus);
                self.set_w(w);
                bus.idle(2);
                6
            }

            // SWI2 ($10 $3F)
            0x3F => self.service_interrupt(bus, vector::SWI2, true, 0),

            // Inherent D ops ($10 $40..$4F)
            0x40 => {
                let r = self.alu_neg16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x43 => {
                let r = self.alu_com16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x44 => {
                let r = self.alu_lsr16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x46 => {
                let r = self.alu_ror16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x47 => {
                let r = self.alu_asr16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x48 => {
                let r = self.alu_asl16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x49 => {
                let r = self.alu_rol16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4A => {
                let r = self.alu_dec16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4C => {
                let r = self.alu_inc16(self.d());
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4D => {
                self.set_nz16(self.d());
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4F => {
                let r = self.alu_clr16();
                self.set_d(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }

            // Inherent W ops ($10 $53..$5F)
            0x53 => {
                let r = self.alu_com16(self.w());
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x54 => {
                let r = self.alu_lsr16(self.w());
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x56 => {
                let r = self.alu_ror16(self.w());
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x59 => {
                let r = self.alu_rol16(self.w());
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5A => {
                let r = self.alu_dec16(self.w());
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5C => {
                let r = self.alu_inc16(self.w());
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5D => {
                self.set_nz16(self.w());
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5F => {
                let r = self.alu_clr16();
                self.set_w(r);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }

            // Immediate 16-bit W/D/Y ops ($10 $80..$8E)
            0x80 => {
                let v = self.fetch16(bus);
                let r = self.alu_sub16(self.w(), v, 0);
                self.set_w(r);
                bus.idle(1);
                5
            }
            0x81 => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.w(), v, 0);
                bus.idle(1);
                5
            }
            0x82 => {
                let v = self.fetch16(bus);
                let c = u16::from((self.cc & cc::C) != 0);
                let r = self.alu_sub16(self.d(), v, c);
                self.set_d(r);
                bus.idle(1);
                5
            }
            0x83 => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.d(), v, 0);
                bus.idle(1);
                5
            }
            0x84 => {
                let v = self.fetch16(bus);
                let r = self.d() & v;
                self.set_d(r);
                self.set_nz16(r);
                bus.idle(1);
                5
            }
            0x85 => {
                let v = self.fetch16(bus);
                self.set_nz16(self.d() & v);
                bus.idle(1);
                5
            }
            0x86 => {
                let v = self.fetch16(bus);
                self.set_w(v);
                self.set_nz16(v);
                4
            }
            0x88 => {
                let v = self.fetch16(bus);
                let r = self.d() ^ v;
                self.set_d(r);
                self.set_nz16(r);
                bus.idle(1);
                5
            }
            0x89 => {
                let v = self.fetch16(bus);
                let c = u16::from((self.cc & cc::C) != 0);
                let r = self.alu_add16(self.d(), v, c);
                self.set_d(r);
                bus.idle(1);
                5
            }
            0x8A => {
                let v = self.fetch16(bus);
                let r = self.d() | v;
                self.set_d(r);
                self.set_nz16(r);
                bus.idle(1);
                5
            }
            0x8B => {
                let v = self.fetch16(bus);
                let r = self.alu_add16(self.w(), v, 0);
                self.set_w(r);
                bus.idle(1);
                5
            }
            0x8C => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.y, v, 0);
                bus.idle(1);
                5
            }
            0x8E => {
                let v = self.fetch16(bus);
                self.y = v;
                self.set_nz16(v);
                4
            }

            // Direct / Indexed / Extended W/D/Y ($10 $90..$BF)
            0x90..=0x9F => {
                let a = self.ea_direct(bus);
                self.exec_page2_mem(bus, op & 0x0F, a, 3)
            }
            0xA0..=0xAF => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_page2_mem(bus, op & 0x0F, ea.addr, 3 + ea.cycles)
            }
            0xB0..=0xBF => {
                let a = self.ea_extended(bus);
                self.exec_page2_mem(bus, op & 0x0F, a, 4)
            }

            // LDS / STS / LDQ / STQ ($10 $CE..$FF)
            0xCE => {
                let v = self.fetch16(bus);
                self.s = v;
                self.nmi_armed = true;
                self.set_nz16(v);
                4
            }
            0xDC => {
                let a = self.ea_direct(bus);
                self.exec_ldq_mem(bus, a, 3)
            }
            0xDD => {
                let a = self.ea_direct(bus);
                self.exec_stq_mem(bus, a, 3)
            }
            0xDE => {
                let a = self.ea_direct(bus);
                let v = Self::read16(bus, a);
                self.s = v;
                self.nmi_armed = true;
                self.set_nz16(v);
                bus.idle(1);
                6
            }
            0xDF => {
                let a = self.ea_direct(bus);
                self.set_nz16(self.s);
                Self::write16(bus, a, self.s);
                bus.idle(1);
                6
            }
            0xEC => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_ldq_mem(bus, ea.addr, 3 + ea.cycles)
            }
            0xED => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_stq_mem(bus, ea.addr, 3 + ea.cycles)
            }
            0xEE => {
                let ea = self.ea_hd6309_indexed(bus);
                let v = Self::read16(bus, ea.addr);
                self.s = v;
                self.nmi_armed = true;
                self.set_nz16(v);
                bus.idle(1);
                6 + ea.cycles
            }
            0xEF => {
                let ea = self.ea_hd6309_indexed(bus);
                self.set_nz16(self.s);
                Self::write16(bus, ea.addr, self.s);
                bus.idle(1);
                6 + ea.cycles
            }
            0xFC => {
                let a = self.ea_extended(bus);
                self.exec_ldq_mem(bus, a, 4)
            }
            0xFD => {
                let a = self.ea_extended(bus);
                self.exec_stq_mem(bus, a, 4)
            }
            0xFE => {
                let a = self.ea_extended(bus);
                let v = Self::read16(bus, a);
                self.s = v;
                self.nmi_armed = true;
                self.set_nz16(v);
                bus.idle(1);
                7
            }
            0xFF => {
                let a = self.ea_extended(bus);
                self.set_nz16(self.s);
                Self::write16(bus, a, self.s);
                bus.idle(1);
                7
            }

            _ => self.trigger_trap(bus, md::ILLEGAL),
        }
    }

    fn exec_page2_mem(&mut self, bus: &mut impl Bus, lo: u8, addr: u16, base: u32) -> u32 {
        let extra = u32::from(!self.is_native());
        match lo {
            0x0 => {
                let v = Self::read16(bus, addr);
                let r = self.alu_sub16(self.w(), v, 0);
                self.set_w(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x1 => {
                let v = Self::read16(bus, addr);
                let _ = self.alu_sub16(self.w(), v, 0);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x2 => {
                let v = Self::read16(bus, addr);
                let c = u16::from((self.cc & cc::C) != 0);
                let r = self.alu_sub16(self.d(), v, c);
                self.set_d(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x3 => {
                let v = Self::read16(bus, addr);
                let _ = self.alu_sub16(self.d(), v, 0);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x4 => {
                let v = Self::read16(bus, addr);
                let r = self.d() & v;
                self.set_d(r);
                self.set_nz16(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x5 => {
                let v = Self::read16(bus, addr);
                self.set_nz16(self.d() & v);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x6 => {
                let v = Self::read16(bus, addr);
                self.set_w(v);
                self.set_nz16(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            0x7 => {
                let w = self.w();
                self.set_nz16(w);
                Self::write16(bus, addr, w);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            0x8 => {
                let v = Self::read16(bus, addr);
                let r = self.d() ^ v;
                self.set_d(r);
                self.set_nz16(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x9 => {
                let v = Self::read16(bus, addr);
                let c = u16::from((self.cc & cc::C) != 0);
                let r = self.alu_add16(self.d(), v, c);
                self.set_d(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0xA => {
                let v = Self::read16(bus, addr);
                let r = self.d() | v;
                self.set_d(r);
                self.set_nz16(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0xB => {
                let v = Self::read16(bus, addr);
                let r = self.alu_add16(self.w(), v, 0);
                self.set_w(r);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0xC => {
                let v = Self::read16(bus, addr);
                let _ = self.alu_sub16(self.y, v, 0);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0xE => {
                let v = Self::read16(bus, addr);
                self.y = v;
                self.set_nz16(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            0xF => {
                self.set_nz16(self.y);
                Self::write16(bus, addr, self.y);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 2 + extra
            }
            _ => self.trigger_trap(bus, md::ILLEGAL),
        }
    }

    fn exec_ldq_mem(&mut self, bus: &mut impl Bus, addr: u16, base: u32) -> u32 {
        let hi = Self::read16(bus, addr);
        let lo = Self::read16(bus, addr.wrapping_add(2));
        let q = (u32::from(hi) << 16) | u32::from(lo);
        self.set_q(q);
        self.set_nz32(q);
        bus.idle(1);
        base + 5
    }

    fn exec_stq_mem(&mut self, bus: &mut impl Bus, addr: u16, base: u32) -> u32 {
        let q = self.q();
        self.set_nz32(q);
        Self::write16(bus, addr, (q >> 16) as u16);
        Self::write16(bus, addr.wrapping_add(2), q as u16);
        bus.idle(1);
        base + 5
    }

    // ---- HD6309 Page 3 ($11 prefix) ----

    #[allow(clippy::too_many_lines)]
    fn exec_hd6309_page3(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        let native = self.is_native();
        match op {
            // Bit transfers ($11 $30..$37)
            0x30..=0x37 => self.exec_hd6309_bit_transfer(bus, op),

            // TFM block transfers ($11 $38..$3B)
            0x38..=0x3B => self.exec_hd6309_tfm(bus, op),

            // BITMD #imm ($11 $3C)
            0x3C => {
                let imm = self.fetch8(bus);
                let tested = self.md & imm & (md::DIV0 | md::ILLEGAL);
                self.cc = (self.cc & !cc::Z) | if tested == 0 { cc::Z } else { 0 };
                self.md &= !(imm & (md::DIV0 | md::ILLEGAL));
                bus.idle(1);
                4
            }

            // LDMD #imm ($11 $3D)
            0x3D => {
                let imm = self.fetch8(bus);
                self.md =
                    (self.md & (md::DIV0 | md::ILLEGAL)) | (imm & (md::NATIVE | md::FIRQ_MODE));
                bus.idle(2);
                5
            }

            // SWI3 ($11 $3F)
            0x3F => self.service_interrupt(bus, vector::SWI3, true, 0),

            // Inherent E ops ($11 $43..$4F)
            0x43 => {
                self.e = self.alu_com8(self.e);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4A => {
                self.e = self.alu_dec8(self.e);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4C => {
                self.e = self.alu_inc8(self.e);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4D => {
                self.set_nz8(self.e);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x4F => {
                self.e = self.alu_clr8();
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }

            // Inherent F ops ($11 $53..$5F)
            0x53 => {
                self.f = self.alu_com8(self.f);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5A => {
                self.f = self.alu_dec8(self.f);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5C => {
                self.f = self.alu_inc8(self.f);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5D => {
                self.set_nz8(self.f);
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }
            0x5F => {
                self.f = self.alu_clr8();
                let idle = u32::from(!native);
                if idle > 0 {
                    bus.idle(idle);
                }
                2 + idle
            }

            // Immediate E / CMPU / CMPS / DIVD / DIVQ / MULD ($11 $80..$8F)
            0x80 => {
                let v = self.fetch8(bus);
                self.e = self.alu_sub8(self.e, v, 0);
                3
            }
            0x81 => {
                let v = self.fetch8(bus);
                let _ = self.alu_sub8(self.e, v, 0);
                3
            }
            0x83 => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.u, v, 0);
                bus.idle(1);
                5
            }
            0x86 => {
                let v = self.fetch8(bus);
                self.e = v;
                self.set_nz8(v);
                3
            }
            0x8B => {
                let v = self.fetch8(bus);
                self.e = self.alu_add8(self.e, v, 0);
                3
            }
            0x8C => {
                let v = self.fetch16(bus);
                let _ = self.alu_sub16(self.s, v, 0);
                bus.idle(1);
                5
            }
            0x8D => {
                let v = self.fetch8(bus);
                if self.alu_divd(v).is_err() {
                    return self.trigger_trap(bus, md::DIV0);
                }
                bus.idle(22);
                25
            }
            0x8E => {
                let v = self.fetch16(bus);
                if self.alu_divq(v).is_err() {
                    return self.trigger_trap(bus, md::DIV0);
                }
                bus.idle(30);
                34
            }
            0x8F => {
                let v = self.fetch16(bus);
                self.alu_muld(v);
                bus.idle(24);
                28
            }

            // Direct / Indexed / Extended E / CMPU / CMPS / DIVD / DIVQ / MULD ($11 $90..$BF)
            0x90..=0x9F => {
                let a = self.ea_direct(bus);
                self.exec_page3_e_mem(bus, op & 0x0F, a, 3)
            }
            0xA0..=0xAF => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_page3_e_mem(bus, op & 0x0F, ea.addr, 3 + ea.cycles)
            }
            0xB0..=0xBF => {
                let a = self.ea_extended(bus);
                self.exec_page3_e_mem(bus, op & 0x0F, a, 4)
            }

            // Immediate F ops ($11 $C0..$CB)
            0xC0 => {
                let v = self.fetch8(bus);
                self.f = self.alu_sub8(self.f, v, 0);
                3
            }
            0xC1 => {
                let v = self.fetch8(bus);
                let _ = self.alu_sub8(self.f, v, 0);
                3
            }
            0xC6 => {
                let v = self.fetch8(bus);
                self.f = v;
                self.set_nz8(v);
                3
            }
            0xCB => {
                let v = self.fetch8(bus);
                self.f = self.alu_add8(self.f, v, 0);
                3
            }

            // Direct / Indexed / Extended F ops ($11 $D0..$FF)
            0xD0..=0xDF => {
                let a = self.ea_direct(bus);
                self.exec_page3_f_mem(bus, op & 0x0F, a, 3)
            }
            0xE0..=0xEF => {
                let ea = self.ea_hd6309_indexed(bus);
                self.exec_page3_f_mem(bus, op & 0x0F, ea.addr, 3 + ea.cycles)
            }
            0xF0..=0xFF => {
                let a = self.ea_extended(bus);
                self.exec_page3_f_mem(bus, op & 0x0F, a, 4)
            }

            _ => self.trigger_trap(bus, md::ILLEGAL),
        }
    }

    fn exec_page3_e_mem(&mut self, bus: &mut impl Bus, lo: u8, addr: u16, base: u32) -> u32 {
        let extra = u32::from(!self.is_native());
        match lo {
            0x0 => {
                let v = bus.read(addr);
                self.e = self.alu_sub8(self.e, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x1 => {
                let v = bus.read(addr);
                let _ = self.alu_sub8(self.e, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x3 => {
                let v = Self::read16(bus, addr);
                let _ = self.alu_sub16(self.u, v, 0);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0x6 => {
                let v = bus.read(addr);
                self.e = v;
                self.set_nz8(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x7 => {
                self.set_nz8(self.e);
                bus.write(addr, self.e);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xB => {
                let v = bus.read(addr);
                self.e = self.alu_add8(self.e, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xC => {
                let v = Self::read16(bus, addr);
                let _ = self.alu_sub16(self.s, v, 0);
                bus.idle(1 + extra);
                base + 3 + extra
            }
            0xD => {
                let v = bus.read(addr);
                if self.alu_divd(v).is_err() {
                    return self.trigger_trap(bus, md::DIV0);
                }
                bus.idle(23);
                base + 24
            }
            0xE => {
                let v = Self::read16(bus, addr);
                if self.alu_divq(v).is_err() {
                    return self.trigger_trap(bus, md::DIV0);
                }
                bus.idle(31);
                base + 33
            }
            0xF => {
                let v = Self::read16(bus, addr);
                self.alu_muld(v);
                bus.idle(25);
                base + 27
            }
            _ => self.trigger_trap(bus, md::ILLEGAL),
        }
    }

    fn exec_page3_f_mem(&mut self, bus: &mut impl Bus, lo: u8, addr: u16, base: u32) -> u32 {
        let extra = u32::from(!self.is_native());
        match lo {
            0x0 => {
                let v = bus.read(addr);
                self.f = self.alu_sub8(self.f, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x1 => {
                let v = bus.read(addr);
                let _ = self.alu_sub8(self.f, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x6 => {
                let v = bus.read(addr);
                self.f = v;
                self.set_nz8(v);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0x7 => {
                self.set_nz8(self.f);
                bus.write(addr, self.f);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            0xB => {
                let v = bus.read(addr);
                self.f = self.alu_add8(self.f, v, 0);
                if extra > 0 {
                    bus.idle(extra);
                }
                base + 1 + extra
            }
            _ => self.trigger_trap(bus, md::ILLEGAL),
        }
    }
}
