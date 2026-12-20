//! Instruction decode and execution for [`Tms34010`] (TMS34010 and TMS34020 ISAs).

use crate::{Bus, Tms34010, breg, io_reg, st};

/// The conversion factor of a pitch: its leftmost one, and when a second power of two is in it, that
/// one's in bits 12..8.
const fn conversion(pitch: u32) -> u16 {
    if pitch == 0 {
        return 0;
    }
    let first = pitch.leading_zeros();
    let rest = pitch & !(0x8000_0000 >> first);
    let second = if rest == 0 { 0 } else { rest.leading_zeros() };
    (first | second << 8) as u16
}

impl Tms34010 {
    /// Update `N`, `C`, `Z`, `V` flags in `ST`.
    #[inline(always)]
    fn set_nczv(&mut self, n: bool, c: bool, z: bool, v: bool) {
        let mut s = self.st & !(st::N | st::C | st::Z | st::V);
        if n {
            s |= st::N;
        }
        if c {
            s |= st::C;
        }
        if z {
            s |= st::Z;
        }
        if v {
            s |= st::V;
        }
        self.st = s;
    }

    /// Update `N`, `Z`, and clear `V = 0` (used by register-load `MOVE`/`MOVB`).
    #[inline(always)]
    fn set_nz_clear_v(&mut self, val: u32) {
        let mut s = self.st & !(st::N | st::Z | st::V);
        if (val & 0x8000_0000) != 0 {
            s |= st::N;
        }
        if val == 0 {
            s |= st::Z;
        }
        self.st = s;
    }

    /// Update only `Z` (used by logical ops `AND`/`ANDI`/`ANDN`/`OR`/`ORI`/`XOR`/`XORI`/`NOT`).
    #[inline(always)]
    fn set_z(&mut self, z: bool) {
        if z {
            self.st |= st::Z;
        } else {
            self.st &= !st::Z;
        }
    }

    /// Perform 32-bit addition `dst + src + carry_in`, updating `N, C, Z, V`.
    #[inline]
    fn alu_add(&mut self, dst: u32, src: u32, carry_in: u32) -> u32 {
        let sum = u64::from(dst) + u64::from(src) + u64::from(carry_in);
        let res = sum as u32;
        let n = (res & 0x8000_0000) != 0;
        let c = sum > 0xFFFF_FFFF;
        let z = res == 0;
        let v = (((dst ^ res) & (src ^ res)) & 0x8000_0000) != 0;
        self.set_nczv(n, c, z, v);
        res
    }

    /// Perform 32-bit subtraction `dst - src - borrow_in` (`C = 1` on borrow), updating `N, C, Z, V`.
    #[inline]
    fn alu_sub(&mut self, dst: u32, src: u32, borrow_in: u32) -> u32 {
        let rhs = u64::from(src) + u64::from(borrow_in);
        let res = dst.wrapping_sub(src).wrapping_sub(borrow_in);
        let n = (res & 0x8000_0000) != 0;
        let c = u64::from(dst) < rhs;
        let z = res == 0;
        let v = (((dst ^ src) & (dst ^ res)) & 0x8000_0000) != 0;
        self.set_nczv(n, c, z, v);
        res
    }

    /// Evaluate a 4-bit `JRcc` / `JAcc` condition code (`0..=15`).
    #[inline]
    fn eval_cond(&self, cc: u16) -> bool {
        let n = (self.st & st::N) != 0;
        let c = (self.st & st::C) != 0;
        let z = (self.st & st::Z) != 0;
        let v = (self.st & st::V) != 0;
        match cc & 0xF {
            0x0 => true,           // UC
            0x1 => !n && !z,       // P
            0x2 => c || z,         // LS
            0x3 => !c && !z,       // HI
            0x4 => n != v,         // LT
            0x5 => n == v,         // GE
            0x6 => (n != v) || z,  // LE
            0x7 => (n == v) && !z, // GT
            0x8 => c,              // C / LO
            0x9 => !c,             // NC / HS
            0xA => z,              // EQ / Z
            0xB => !z,             // NE / NZ
            0xC => v,              // V
            0xD => !v,             // NV
            0xE => n,              // N
            _ => !n,               // NN
        }
    }

    /// Fetch and execute one instruction, returning its cycle count.
    pub(crate) fn execute_one<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let op = self.fetch_u16(bus);
        let top = op >> 12;

        match top {
            0x0 => self.exec_group_0(bus, op),
            0x1 => self.exec_group_1(op),
            0x2 => self.exec_group_2(op),
            0x3 => self.exec_group_3(op),
            0x4 | 0x5 => self.exec_group_4_5(op),
            0x6 | 0x7 => self.exec_group_6_7(bus, op),
            0x8..=0xB => self.exec_group_8_b(bus, op),
            0xC => self.exec_jump_cond(bus, op),
            0xD => self.exec_group_d(bus, op),
            0xE | 0xF => self.exec_group_e_f(bus, op),
            _ => unreachable!(),
        }
    }

    /// Group `0x0000..=0x0FFF`: control, unary, immediate ALU, `SETF`, `MMTM`/`MMFM`, `PIXBLT`/`FILL`.
    fn exec_group_0<B: Bus>(&mut self, bus: &mut B, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rd = (op & 0x000F) as usize;

        match op & 0xFFE0 {
            0x0020 => {
                // REV Rd
                self.set_reg(b_file, rd, self.model.revision_id());
                1
            }
            0x0040 if self.model.is_34020() => {
                // IDLE: waits here for an interrupt.
                self.pc = self.pc.wrapping_sub(16);
                1
            }
            0x0080 if self.model.is_34020() => 0, // MWAIT: the memory is never behind here
            0x00E0 if self.model.is_34020() => self.exec_blmove(bus),
            0x0100 => 1, // EMU
            0x0120 => {
                // EXGPC Rd
                let next_pc = self.pc;
                self.pc = self.reg(b_file, rd) & !0xF;
                self.set_reg(b_file, rd, next_pc);
                2
            }
            0x0140 => {
                // GETPC Rd
                self.set_reg(b_file, rd, self.pc);
                1
            }
            0x0160 => {
                // JUMP Rs
                self.pc = self.reg(b_file, rd) & !0xF;
                2
            }
            0x0180 => {
                // GETST Rd
                self.set_reg(b_file, rd, self.st);
                1
            }
            0x01A0 => {
                // PUTST Rs
                self.st = self.reg(b_file, rd) & st::VALID_MASK;
                3
            }
            0x01C0 => {
                // POPST
                self.st = self.pop_u32(bus) & st::VALID_MASK;
                5
            }
            0x01E0 => {
                // PUSHST
                self.push_u32(bus, self.st);
                3
            }
            0x0240 if self.model.is_34020() => {
                // SETCSP: CONVSP from SPTCH
                self.io[io_reg::CONVSP] = conversion(self.b[breg::SPTCH]);
                4
            }
            0x0260 if self.model.is_34020() => {
                // SETCDP: CONVDP from DPTCH
                self.io[io_reg::CONVDP] = conversion(self.b[breg::DPTCH]);
                4
            }
            0x02E0 if self.model.is_34020() => {
                // SETCMP: CONVMP from MPTCH, the same register as INC1
                self.io[io_reg::CONVMP] = conversion(self.b[breg::INC1]);
                4
            }
            0x02A0 if self.model.is_34020() => {
                // EXGPS Rd: PSIZE and Rd change places
                let size = self.reg(b_file, rd) as u16;
                self.set_reg(b_file, rd, u32::from(self.io[io_reg::PSIZE]));
                self.io[io_reg::PSIZE] = size;
                2
            }
            0x02C0 if self.model.is_34020() => {
                // GETPS Rd
                self.set_reg(b_file, rd, u32::from(self.io[io_reg::PSIZE]));
                2
            }
            0x0280 if self.model.is_34020() => {
                // TMS34020 RPIX Rd: replicate low PSIZE-bit pixel across all 32 bits of Rd.
                let v = self.reg(b_file, rd);
                let res = match self.pixel_size() {
                    1 => {
                        if (v & 1) != 0 {
                            0xFFFF_FFFF
                        } else {
                            0
                        }
                    }
                    2 => (v & 0x3).wrapping_mul(0x5555_5555),
                    4 => (v & 0xF).wrapping_mul(0x1111_1111),
                    8 => (v & 0xFF).wrapping_mul(0x0101_0101),
                    16 => (v & 0xFFFF).wrapping_mul(0x0001_0001),
                    _ => v,
                };
                self.set_reg(b_file, rd, res);
                2
            }
            0x0300 => 1, // NOP
            0x0320 => {
                // CLRC
                self.st &= !st::C;
                1
            }
            0x0340 => {
                // MOVB @SAddr, @DAddr
                let saddr = self.fetch_u32(bus);
                let daddr = self.fetch_u32(bus);
                let v = self.read_field(bus, saddr, 8, false);
                self.write_field(bus, daddr, 8, v);
                6
            }
            0x0360 => {
                // DINT
                self.st &= !st::IE;
                3
            }
            0x0380 => {
                // ABS Rd
                let v = self.reg(b_file, rd) as i32;
                let (res, ovf) = if v == i32::MIN {
                    (0x8000_0000u32, true)
                } else {
                    (v.wrapping_abs() as u32, false)
                };
                self.set_reg(b_file, rd, res);
                let mut s = self.st & !(st::N | st::Z | st::V);
                if v > 0 || v == i32::MIN {
                    // N is the sign of 0 - Rd.
                    s |= st::N;
                }
                if res == 0 {
                    s |= st::Z;
                }
                if ovf {
                    s |= st::V;
                }
                self.st = s;
                1
            }
            0x03A0 => {
                // NEG Rd
                let v = self.reg(b_file, rd);
                let res = self.alu_sub(0, v, 0);
                self.set_reg(b_file, rd, res);
                1
            }
            0x03C0 => {
                // NEGB Rd
                let v = self.reg(b_file, rd);
                let cin = u32::from((self.st & st::C) != 0);
                let res = self.alu_sub(0, v, cin);
                self.set_reg(b_file, rd, res);
                1
            }
            0x03E0 => {
                // NOT Rd
                let res = !self.reg(b_file, rd);
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                1
            }
            0x0500 | 0x0700 => {
                // SEXT Rd, F
                let field = u8::from((op & 0x0200) != 0);
                let width = self.field_size(field);
                let v = self.reg(b_file, rd);
                let res = if width < 32 {
                    let shift = 32 - width;
                    ((v << shift) as i32 >> shift) as u32
                } else {
                    v
                };
                self.set_reg(b_file, rd, res);
                let mut s = self.st & !(st::N | st::Z);
                if (res & 0x8000_0000) != 0 {
                    s |= st::N;
                }
                if res == 0 {
                    s |= st::Z;
                }
                self.st = s;
                3
            }
            0x0520 | 0x0720 => {
                // ZEXT Rd, F
                let field = u8::from((op & 0x0200) != 0);
                let width = self.field_size(field);
                let v = self.reg(b_file, rd);
                let mask = if width == 32 { u32::MAX } else { (1u32 << width) - 1 };
                let res = v & mask;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                1
            }
            0x0540 | 0x0560 | 0x0740 | 0x0760 => {
                // SETF FS, FE, F
                let field = u8::from((op & 0x0200) != 0);
                let desc = u32::from(op & 0x003F);
                if field == 0 {
                    self.st = (self.st & !0x3F) | desc;
                    1
                } else {
                    self.st = (self.st & !(0x3F << 6)) | (desc << 6);
                    2
                }
            }
            0x0580 | 0x0780 => {
                // MOVE Rs, @DAddr, F
                let field = u8::from((op & 0x0200) != 0);
                let daddr = self.fetch_u32(bus);
                let val = self.reg(b_file, rd);
                let width = self.field_size(field);
                self.write_field(bus, daddr, width, val);
                3
            }
            0x05A0 | 0x07A0 => {
                // MOVE @SAddr, Rd, F
                let field = u8::from((op & 0x0200) != 0);
                let saddr = self.fetch_u32(bus);
                let width = self.field_size(field);
                let signed = self.field_signed(field);
                let val = self.read_field(bus, saddr, width, signed);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                5
            }
            0x05C0 | 0x07C0 => {
                // MOVE @SAddr, @DAddr, F
                let field = u8::from((op & 0x0200) != 0);
                let saddr = self.fetch_u32(bus);
                let daddr = self.fetch_u32(bus);
                let width = self.field_size(field);
                let val = self.read_field(bus, saddr, width, false);
                self.write_field(bus, daddr, width, val);
                7
            }
            0x05E0 => {
                // MOVB Rs, @DAddr
                let daddr = self.fetch_u32(bus);
                let val = self.reg(b_file, rd);
                self.write_field(bus, daddr, 8, val);
                1
            }
            0x07E0 => {
                // MOVB @SAddr, Rd
                let saddr = self.fetch_u32(bus);
                let val = self.read_field(bus, saddr, 8, true);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                5
            }
            0x0600..=0x06E0 | 0x0820 if self.model.is_34020() => {
                // CEXEC and CMOV*: a coprocessor's command, for which no board here has one.
                let _command = self.fetch_u32(bus);
                4
            }
            0x0800 if self.model.is_34020() => {
                // TRAPL: the trap's number is the next word
                let n = i32::from(self.fetch_u16(bus) as i16);
                self.push_u32(bus, self.pc);
                self.push_u32(bus, self.st);
                self.st = st::RESET;
                let vector = 0xFFFF_FFE0u32.wrapping_sub((n as u32) << 5);
                self.pc = self.read_u32_aligned(bus, vector) & !0xF;
                16
            }
            0x0840 if self.model.is_34020() => self.exec_pixblt_b_l(bus), // VBLT B, L
            0x08E0 if self.model.is_34020() => self.exec_clip(),
            0x0900 => {
                // TRAP N
                let n = u32::from(op & 0x1F);
                self.take_trap(bus, n);
                16
            }
            0x0920 => {
                // CALL Rs
                let target = self.reg(b_file, rd) & !0xF;
                self.push_u32(bus, self.pc);
                self.pc = target;
                3
            }
            0x0940 => {
                // RETI
                self.st = self.pop_u32(bus) & st::VALID_MASK;
                self.pc = self.pop_u32(bus) & !0xF;
                11
            }
            0x0960 => {
                // RETS [N]
                let n = u32::from(op & 0x1F);
                self.pc = self.pop_u32(bus) & !0xF;
                self.sp = self.sp.wrapping_add(n << 4);
                7
            }
            0x0980 => {
                // MMTM Rd, reglist (bit 15 = R0, bit 0 = R15; pre-decrement by 32)
                let mask = self.fetch_u16(bus);
                let mut addr = self.reg(b_file, rd);
                // N is the sign of 0 - Rd.
                self.st = self.st & !st::N | addr.wrapping_neg() & st::N;
                let mut count = 0u32;
                for i in 0..16usize {
                    if (mask & (0x8000u16 >> i)) != 0 {
                        addr = addr.wrapping_sub(32);
                        let val = self.reg(b_file, i);
                        self.write_field(bus, addr, 32, val);
                        count += 1;
                    }
                }
                self.set_reg(b_file, rd, addr);
                2 + count * 4
            }
            0x09A0 => {
                // MMFM Rs, reglist (bit 15 = R15, bit 0 = R0; post-increment by 32)
                let mask = self.fetch_u16(bus);
                let mut addr = self.reg(b_file, rd);
                let mut count = 0u32;
                for i in (0..16usize).rev() {
                    if (mask & (1u16 << i)) != 0 {
                        let val = self.read_field(bus, addr, 32, false);
                        addr = addr.wrapping_add(32);
                        self.set_reg(b_file, i, val);
                        count += 1;
                    }
                }
                // Write back updated pointer unless Rd itself was loaded from memory.
                if (mask & (1u16 << rd)) == 0 {
                    self.set_reg(b_file, rd, addr);
                }
                3 + count * 4
            }
            0x09C0 => {
                // MOVI IW, Rd
                let imm = i32::from(self.fetch_u16(bus) as i16) as u32;
                self.set_reg(b_file, rd, imm);
                self.set_nz_clear_v(imm);
                2
            }
            0x09E0 => {
                // MOVI IL, Rd
                let imm = self.fetch_u32(bus);
                self.set_reg(b_file, rd, imm);
                self.set_nz_clear_v(imm);
                3
            }
            0x0A00 if self.model.is_34020() => {
                // VLCOL
                self.vram_color_latch = self.b[breg::COLOR1];
                2
            }
            0x0A20 if self.model.is_34020() => self.exec_pfill_xy(bus),
            0x0A40 if self.model.is_34020() => self.exec_fill_l(bus, self.vram_color_latch),
            0x0A60 | 0x0A80 if self.model.is_34020() => {
                // CVMXYL Rd (OFFSET is not added to a mask's address) and CVDXYL Rd
                let mask = op & 0x0080 == 0;
                let conv = self.io[if mask { io_reg::CONVMP } else { io_reg::CONVDP }];
                let lin = self.xy_to_linear(self.b[breg::DADDR], conv);
                self.set_reg(b_file, rd, if mask { lin - self.b[breg::OFFSET] } else { lin });
                2
            }
            0x0EE0 if self.model.is_34020() => self.exec_fill_xy(bus, self.b[breg::COLOR1]), // TFILL XY
            0x0B00 => {
                // ADDI IW, Rd
                let imm = i32::from(self.fetch_u16(bus) as i16) as u32;
                let dst = self.reg(b_file, rd);
                let res = self.alu_add(dst, imm, 0);
                self.set_reg(b_file, rd, res);
                2
            }
            0x0B20 => {
                // ADDI IL, Rd
                let imm = self.fetch_u32(bus);
                let dst = self.reg(b_file, rd);
                let res = self.alu_add(dst, imm, 0);
                self.set_reg(b_file, rd, res);
                3
            }
            0x0B40 => {
                // CMPI IW, Rd (stream holds ~IW)
                let raw = i32::from(self.fetch_u16(bus) as i16) as u32;
                let imm = !raw;
                let dst = self.reg(b_file, rd);
                let _ = self.alu_sub(dst, imm, 0);
                2
            }
            0x0B60 => {
                // CMPI IL, Rd (stream holds ~IL)
                let imm = !self.fetch_u32(bus);
                let dst = self.reg(b_file, rd);
                let _ = self.alu_sub(dst, imm, 0);
                3
            }
            0x0B80 => {
                // ANDI IL, Rd (stream holds ~IL)
                let imm = !self.fetch_u32(bus);
                let res = self.reg(b_file, rd) & imm;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                3
            }
            0x0BA0 => {
                // ORI IL, Rd
                let imm = self.fetch_u32(bus);
                let res = self.reg(b_file, rd) | imm;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                3
            }
            0x0BC0 => {
                // XORI IL, Rd
                let imm = self.fetch_u32(bus);
                let res = self.reg(b_file, rd) ^ imm;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                3
            }
            0x0BE0 => {
                // SUBI IW, Rd (stream holds ~IW)
                let raw = i32::from(self.fetch_u16(bus) as i16) as u32;
                let imm = !raw;
                let dst = self.reg(b_file, rd);
                let res = self.alu_sub(dst, imm, 0);
                self.set_reg(b_file, rd, res);
                2
            }
            0x0C00 if self.model.is_34020() => {
                // TMS34020 ADDXYI IL, Rd
                let imm = self.fetch_u32(bus);
                let dst = self.reg(b_file, rd);
                let rx = (dst as u16).wrapping_add(imm as u16);
                let ry = ((dst >> 16) as u16).wrapping_add((imm >> 16) as u16);
                self.set_reg(b_file, rd, u32::from(rx) | (u32::from(ry) << 16));
                self.set_nczv(rx == 0, (ry & 0x8000) != 0, ry == 0, (rx & 0x8000) != 0);
                1
            }
            0x0D00 => {
                // SUBI IL, Rd (stream holds ~IL)
                let imm = !self.fetch_u32(bus);
                let dst = self.reg(b_file, rd);
                let res = self.alu_sub(dst, imm, 0);
                self.set_reg(b_file, rd, res);
                3
            }
            0x0D20 => {
                // CALLR disp16 (0x0D3F)
                let disp = i32::from(self.fetch_u16(bus) as i16);
                self.push_u32(bus, self.pc);
                self.pc = self.pc.wrapping_add((disp << 4) as u32) & !0xF;
                3
            }
            0x0D40 => {
                // CALLA addr32 (0x0D5F)
                let target = self.fetch_u32(bus) & !0xF;
                self.push_u32(bus, self.pc);
                self.pc = target;
                4
            }
            0x0D60 => {
                // EINT
                self.st |= st::IE;
                3
            }
            0x0D80 => {
                // DSJ Rd, disp16
                let disp = i32::from(self.fetch_u16(bus) as i16);
                let val = self.reg(b_file, rd).wrapping_sub(1);
                self.set_reg(b_file, rd, val);
                if val != 0 {
                    self.pc = self.pc.wrapping_add((disp << 4) as u32) & !0xF;
                    3
                } else {
                    2
                }
            }
            0x0DA0 => {
                // DSJEQ Rd, disp16
                let disp = i32::from(self.fetch_u16(bus) as i16);
                if (self.st & st::Z) != 0 {
                    let val = self.reg(b_file, rd).wrapping_sub(1);
                    self.set_reg(b_file, rd, val);
                    if val != 0 {
                        self.pc = self.pc.wrapping_add((disp << 4) as u32) & !0xF;
                        return 3;
                    }
                }
                2
            }
            0x0DC0 => {
                // DSJNE Rd, disp16
                let disp = i32::from(self.fetch_u16(bus) as i16);
                if (self.st & st::Z) == 0 {
                    let val = self.reg(b_file, rd).wrapping_sub(1);
                    self.set_reg(b_file, rd, val);
                    if val != 0 {
                        self.pc = self.pc.wrapping_add((disp << 4) as u32) & !0xF;
                        return 3;
                    }
                }
                2
            }
            0x0DE0 => {
                // SETC
                self.st |= st::C;
                1
            }
            0x0F00 => self.exec_pixblt_l_l(bus),
            0x0F20 => self.exec_pixblt_l_xy(bus),
            0x0F40 => self.exec_pixblt_xy_l(bus),
            0x0F60 => self.exec_pixblt_xy_xy(bus),
            0x0F80 => self.exec_pixblt_b_l(bus),
            0x0FA0 => self.exec_pixblt_b_xy(bus),
            0x0FC0 => self.exec_fill_l(bus, self.b[breg::COLOR1]),
            0x0FE0 => self.exec_fill_xy(bus, self.b[breg::COLOR1]),
            _ => {
                // Illegal opcode -> Trap 30
                self.take_trap(bus, 30);
                16
            }
        }
    }

    /// Group `0x1000..=0x1FFF`: `ADDK`, `SUBK`, `MOVK`, `BTST K`.
    fn exec_group_1(&mut self, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rd = (op & 0x000F) as usize;
        let raw_k = u32::from((op >> 5) & 0x1F);
        let k = if raw_k == 0 { 32 } else { raw_k };

        match (op >> 10) & 3 {
            0 => {
                // ADDK K, Rd
                let dst = self.reg(b_file, rd);
                let res = self.alu_add(dst, k, 0);
                self.set_reg(b_file, rd, res);
            }
            1 => {
                // SUBK K, Rd
                let dst = self.reg(b_file, rd);
                let res = self.alu_sub(dst, k, 0);
                self.set_reg(b_file, rd, res);
            }
            2 => {
                // MOVK K, Rd (no flags affected)
                self.set_reg(b_file, rd, k);
            }
            _ => {
                // BTST K, Rd (bit index is ~raw_k & 31)
                let bit = (!raw_k) & 31;
                let dst = self.reg(b_file, rd);
                self.set_z(((dst >> bit) & 1) == 0);
            }
        }
        1
    }

    /// Group `0x2000..=0x2FFF`: Immediate shifts `SLA K`, `SLL K`, `SRA K`, `SRL K`.
    fn exec_group_2(&mut self, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rd = (op & 0x000F) as usize;
        let raw_k = u32::from((op >> 5) & 0x1F);
        let val = self.reg(b_file, rd);

        match (op >> 10) & 3 {
            0 => {
                let res = self.do_sla(val, raw_k);
                self.set_reg(b_file, rd, res);
                return 3;
            }
            1 => {
                let res = self.do_sll(val, raw_k);
                self.set_reg(b_file, rd, res);
            }
            2 => {
                let shift = (32u32.wrapping_sub(raw_k)) & 31;
                let res = self.do_sra(val, shift);
                self.set_reg(b_file, rd, res);
            }
            _ => {
                let shift = (32u32.wrapping_sub(raw_k)) & 31;
                let res = self.do_srl(val, shift);
                self.set_reg(b_file, rd, res);
            }
        }
        1
    }

    /// Group `0x3000..=0x3FFF`: `RL K`, 34020 `CMPK K`, `DSJS +D` / `DSJS -D`.
    fn exec_group_3(&mut self, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rd = (op & 0x000F) as usize;
        let raw_k = u32::from((op >> 5) & 0x1F);

        match (op >> 10) & 3 {
            0 => {
                // RL K, Rd
                let val = self.reg(b_file, rd);
                let res = self.do_rl(val, raw_k);
                self.set_reg(b_file, rd, res);
                1
            }
            1 => {
                // TMS34020 CMPK K, Rd
                if self.model.is_34020() {
                    let k = if raw_k == 0 { 32 } else { raw_k };
                    let dst = self.reg(b_file, rd);
                    let _ = self.alu_sub(dst, k, 0);
                }
                1
            }
            2 => {
                // DSJS Rd, +D
                let val = self.reg(b_file, rd).wrapping_sub(1);
                self.set_reg(b_file, rd, val);
                if val != 0 {
                    self.pc = self.pc.wrapping_add(raw_k << 4) & !0xF;
                    2
                } else {
                    3
                }
            }
            _ => {
                // DSJS Rd, -D
                let val = self.reg(b_file, rd).wrapping_sub(1);
                self.set_reg(b_file, rd, val);
                if val != 0 {
                    self.pc = self.pc.wrapping_sub(raw_k << 4) & !0xF;
                    2
                } else {
                    3
                }
            }
        }
    }

    /// Groups `0x4000..=0x5FFF`: Register-to-register ALU, logical, `MOVE`, `DIVS`/`DIVU`, `MPYS`/`MPYU`.
    fn exec_group_4_5(&mut self, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rs = ((op >> 5) & 0xF) as usize;
        let rd = (op & 0xF) as usize;
        let src = self.reg(b_file, rs);
        let dst = self.reg(b_file, rd);

        match (op >> 9) & 0xF {
            0x0 => {
                let res = self.alu_add(dst, src, 0);
                self.set_reg(b_file, rd, res);
                1
            }
            0x1 => {
                let cin = u32::from((self.st & st::C) != 0);
                let res = self.alu_add(dst, src, cin);
                self.set_reg(b_file, rd, res);
                1
            }
            0x2 => {
                let res = self.alu_sub(dst, src, 0);
                self.set_reg(b_file, rd, res);
                1
            }
            0x3 => {
                let cin = u32::from((self.st & st::C) != 0);
                let res = self.alu_sub(dst, src, cin);
                self.set_reg(b_file, rd, res);
                1
            }
            0x4 => {
                let _ = self.alu_sub(dst, src, 0);
                1
            }
            0x5 => {
                // BTST Rs, Rd (direct bit index Rs[4:0])
                let bit = src & 31;
                self.set_z(((dst >> bit) & 1) == 0);
                1
            }
            0x6 => {
                // MOVE Rs, Rd (same file)
                self.set_reg(b_file, rd, src);
                self.set_nz_clear_v(src);
                1
            }
            0x7 => {
                // MOVE Rs, Rd (cross-file: R=0 A->B, R=1 B->A)
                self.set_reg(!b_file, rd, src);
                self.set_nz_clear_v(src);
                1
            }
            0x8 => {
                let res = dst & src;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                1
            }
            0x9 => {
                let res = dst & !src;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                1
            }
            0xA => {
                let res = dst | src;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                1
            }
            0xB => {
                let res = dst ^ src;
                self.set_reg(b_file, rd, res);
                self.set_z(res == 0);
                1
            }
            0xC => self.exec_divs(b_file, src, rd),
            0xD => self.exec_divu(b_file, src, rd),
            0xE => self.exec_mpys(b_file, src, rd),
            _ => self.exec_mpyu(b_file, src, rd),
        }
    }

    /// Signed divide `DIVS Rs, Rd` (even Rd: 64-bit `(Rd:Rd+1) / Rs -> quot:Rd, rem:Rd+1`; odd Rd: 32-bit).
    fn exec_divs(&mut self, b_file: bool, src: u32, rd: usize) -> u32 {
        let divisor = i64::from(src as i32);
        if divisor == 0 {
            self.st |= st::V;
            return 40;
        }
        let even = (rd & 1) == 0;
        let dividend = if even {
            let hi = i64::from(self.reg(b_file, rd) as i32);
            let lo = u64::from(self.reg(b_file, rd + 1));
            ((hi as u64) << 32 | lo) as i64
        } else {
            i64::from(self.reg(b_file, rd) as i32)
        };

        if dividend == i64::MIN && divisor == -1 {
            self.st |= st::V;
            return 40;
        }
        let quot = dividend / divisor;
        let rem = dividend % divisor;
        if quot < i64::from(i32::MIN) || quot > i64::from(i32::MAX) {
            self.st |= st::V;
            return 40;
        }

        let q32 = (quot as i32) as u32;
        self.set_reg(b_file, rd, q32);
        if even {
            self.set_reg(b_file, rd + 1, (rem as i32) as u32);
        }
        let mut s = self.st & !(st::N | st::Z | st::V);
        if (q32 & 0x8000_0000) != 0 {
            s |= st::N;
        }
        if q32 == 0 {
            s |= st::Z;
        }
        self.st = s;
        if even { 40 } else { 39 }
    }

    /// Unsigned divide `DIVU Rs, Rd`.
    fn exec_divu(&mut self, b_file: bool, src: u32, rd: usize) -> u32 {
        let divisor = u64::from(src);
        if divisor == 0 {
            self.st |= st::V;
            return 37;
        }
        let even = (rd & 1) == 0;
        let dividend = if even {
            let hi = u64::from(self.reg(b_file, rd));
            let lo = u64::from(self.reg(b_file, rd + 1));
            (hi << 32) | lo
        } else {
            u64::from(self.reg(b_file, rd))
        };

        let quot = dividend / divisor;
        let rem = dividend % divisor;
        if quot > u64::from(u32::MAX) {
            self.st |= st::V;
            return 37;
        }

        let q32 = quot as u32;
        self.set_reg(b_file, rd, q32);
        if even {
            self.set_reg(b_file, rd + 1, rem as u32);
        }
        self.st &= !st::V;
        self.set_z(q32 == 0);
        37
    }

    /// Signed multiply `MPYS Rs, Rd` (Rs sign-extended from `FS1` bits).
    fn exec_mpys(&mut self, b_file: bool, src: u32, rd: usize) -> u32 {
        let fs1 = self.field_size(1);
        let s_ext = if fs1 < 32 {
            let shift = 32 - fs1;
            ((src << shift) as i32 >> shift) as i64
        } else {
            i64::from(src as i32)
        };
        let d_val = i64::from(self.reg(b_file, rd) as i32);
        let prod = s_ext.wrapping_mul(d_val);
        let even = (rd & 1) == 0;
        if even {
            self.set_reg(b_file, rd, ((prod as u64) >> 32) as u32);
            self.set_reg(b_file, rd + 1, prod as u32);
        } else {
            self.set_reg(b_file, rd, prod as u32);
        }
        let mut s = self.st & !(st::N | st::Z);
        if prod < 0 {
            s |= st::N;
        }
        if prod == 0 {
            s |= st::Z;
        }
        self.st = s;
        20
    }

    /// Unsigned multiply `MPYU Rs, Rd` (Rs zero-extended from `FS1` bits).
    fn exec_mpyu(&mut self, b_file: bool, src: u32, rd: usize) -> u32 {
        let fs1 = self.field_size(1);
        let mask = if fs1 == 32 { u32::MAX } else { (1u32 << fs1) - 1 };
        let s_val = u64::from(src & mask);
        let d_val = u64::from(self.reg(b_file, rd));
        let prod = s_val.wrapping_mul(d_val);
        let even = (rd & 1) == 0;
        if even {
            self.set_reg(b_file, rd, (prod >> 32) as u32);
            self.set_reg(b_file, rd + 1, prod as u32);
        } else {
            self.set_reg(b_file, rd, prod as u32);
        }
        self.set_z(prod == 0);
        21
    }

    /// Groups `0x6000..=0x7FFF`: Register shifts, `LMO`, `MODS`, `MODU`, and 34020 `RMO`/`SWAPF`.
    fn exec_group_6_7<B: Bus>(&mut self, bus: &mut B, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rs = ((op >> 5) & 0xF) as usize;
        let rd = (op & 0xF) as usize;
        let src = self.reg(b_file, rs);
        let dst = self.reg(b_file, rd);

        match (op >> 9) & 0xF {
            0x0 => {
                let res = self.do_sla(dst, src & 31);
                self.set_reg(b_file, rd, res);
                3
            }
            0x1 => {
                let res = self.do_sll(dst, src & 31);
                self.set_reg(b_file, rd, res);
                1
            }
            0x2 => {
                let shift = (32u32.wrapping_sub(src & 31)) & 31;
                let res = self.do_sra(dst, shift);
                self.set_reg(b_file, rd, res);
                1
            }
            0x3 => {
                let shift = (32u32.wrapping_sub(src & 31)) & 31;
                let res = self.do_srl(dst, shift);
                self.set_reg(b_file, rd, res);
                1
            }
            0x4 => {
                let res = self.do_rl(dst, src & 31);
                self.set_reg(b_file, rd, res);
                1
            }
            0x5 => {
                // LMO Rs, Rd (bit 31 -> 0, bit 0 -> 31; if 0 -> 0 with Z=1)
                if src == 0 {
                    self.set_reg(b_file, rd, 0);
                    self.set_z(true);
                } else {
                    self.set_reg(b_file, rd, src.leading_zeros());
                    self.set_z(false);
                }
                1
            }
            0x6 => {
                // MODS Rs, Rd
                let s = src as i32;
                let d = dst as i32;
                if s == 0 {
                    self.st |= st::V;
                } else {
                    let rem = if d == i32::MIN && s == -1 { 0 } else { d % s };
                    let r32 = rem as u32;
                    self.set_reg(b_file, rd, r32);
                    let mut flags = self.st & !(st::N | st::Z | st::V);
                    if rem < 0 {
                        flags |= st::N;
                    }
                    if rem == 0 {
                        flags |= st::Z;
                    }
                    self.st = flags;
                }
                40
            }
            0x7 => {
                // MODU Rs, Rd
                if src == 0 {
                    self.st |= st::V;
                } else {
                    let rem = dst % src;
                    self.set_reg(b_file, rd, rem);
                    self.st &= !st::V;
                    self.set_z(rem == 0);
                }
                35
            }
            0xD if self.model.is_34020() => {
                // RMO Rs, Rd (Rightmost One: bit 0 -> 0, bit 31 -> 31; 0 -> 0 with Z=1)
                if src == 0 {
                    self.set_reg(b_file, rd, 0);
                    self.set_z(true);
                } else {
                    self.set_reg(b_file, rd, src.trailing_zeros());
                    self.set_z(false);
                }
                1
            }
            0xF if self.model.is_34020() => {
                // SWAPF *Rs, Rd, 0: field and register change places
                let width = self.field_size(0);
                let old = self.read_field(bus, src, width, self.field_signed(0));
                self.write_field(bus, src, width, dst);
                self.set_reg(b_file, rd, old);
                self.set_nz_clear_v(old);
                7
            }
            _ => 1,
        }
    }

    /// Groups `0x8000..=0xBFFF`: Indirect, post-inc, pre-dec, and indexed `MOVE` and `MOVB`.
    fn exec_group_8_b<B: Bus>(&mut self, bus: &mut B, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rs = ((op >> 5) & 0xF) as usize;
        let rd = (op & 0xF) as usize;
        let field = u8::from((op & 0x0200) != 0);
        let width = self.field_size(field);
        let signed = self.field_signed(field);

        match (op >> 9) & 0x3F {
            // 0x8xxx: indirect (*reg) & MOVB *reg
            0x00 | 0x01 => {
                // MOVE Rs, *Rd, F
                let val = self.reg(b_file, rs);
                let addr = self.reg(b_file, rd);
                self.write_field(bus, addr, width, val);
                1
            }
            0x02 | 0x03 => {
                // MOVE *Rs, Rd, F
                let addr = self.reg(b_file, rs);
                let val = self.read_field(bus, addr, width, signed);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                3
            }
            0x04 | 0x05 => {
                // MOVE *Rs, *Rd, F
                let sa = self.reg(b_file, rs);
                let da = self.reg(b_file, rd);
                let val = self.read_field(bus, sa, width, false);
                self.write_field(bus, da, width, val);
                4
            }
            0x06 => {
                // MOVB Rs, *Rd
                let val = self.reg(b_file, rs);
                let addr = self.reg(b_file, rd);
                self.write_field(bus, addr, 8, val);
                1
            }
            0x07 => {
                // MOVB *Rs, Rd (sign-extended)
                let addr = self.reg(b_file, rs);
                let val = self.read_field(bus, addr, 8, true);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                3
            }

            // 0x9xxx: post-increment (*reg+) & MOVB *Rs, *Rd
            0x08 | 0x09 => {
                // MOVE Rs, *Rd+, F
                let val = self.reg(b_file, rs);
                let addr = self.reg(b_file, rd);
                self.write_field(bus, addr, width, val);
                self.set_reg(b_file, rd, addr.wrapping_add(width));
                1
            }
            0x0A | 0x0B => {
                // MOVE *Rs+, Rd, F
                let addr = self.reg(b_file, rs);
                let val = self.read_field(bus, addr, width, signed);
                self.set_reg(b_file, rs, addr.wrapping_add(width));
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                3
            }
            0x0C | 0x0D => {
                // MOVE *Rs+, *Rd+, F
                let sa = self.reg(b_file, rs);
                let val = self.read_field(bus, sa, width, false);
                self.set_reg(b_file, rs, sa.wrapping_add(width));
                let da = self.reg(b_file, rd);
                self.write_field(bus, da, width, val);
                self.set_reg(b_file, rd, da.wrapping_add(width));
                4
            }
            0x0E => {
                // MOVB *Rs, *Rd
                let sa = self.reg(b_file, rs);
                let da = self.reg(b_file, rd);
                let val = self.read_field(bus, sa, 8, false);
                self.write_field(bus, da, 8, val);
                4
            }

            // 0xAxxx: pre-decrement (*-reg) & indexed MOVB reg <-> *reg(off)
            0x10 | 0x11 => {
                // MOVE Rs, *-Rd, F
                let val = self.reg(b_file, rs);
                let addr = self.reg(b_file, rd).wrapping_sub(width);
                self.set_reg(b_file, rd, addr);
                self.write_field(bus, addr, width, val);
                2
            }
            0x12 | 0x13 => {
                // MOVE *-Rs, Rd, F
                let addr = self.reg(b_file, rs).wrapping_sub(width);
                self.set_reg(b_file, rs, addr);
                let val = self.read_field(bus, addr, width, signed);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                4
            }
            0x14 | 0x15 => {
                // MOVE *-Rs, *-Rd, F
                let sa = self.reg(b_file, rs).wrapping_sub(width);
                self.set_reg(b_file, rs, sa);
                let val = self.read_field(bus, sa, width, false);
                let da = self.reg(b_file, rd).wrapping_sub(width);
                self.set_reg(b_file, rd, da);
                self.write_field(bus, da, width, val);
                4
            }
            0x16 => {
                // MOVB Rs, *Rd(offset)
                let off = i32::from(self.fetch_u16(bus) as i16) as u32;
                let val = self.reg(b_file, rs);
                let addr = self.reg(b_file, rd).wrapping_add(off);
                self.write_field(bus, addr, 8, val);
                3
            }
            0x17 => {
                // MOVB *Rs(offset), Rd (sign-extended)
                let off = i32::from(self.fetch_u16(bus) as i16) as u32;
                let addr = self.reg(b_file, rs).wrapping_add(off);
                let val = self.read_field(bus, addr, 8, true);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                5
            }

            // 0xBxxx: indexed (*reg(offset)) & MOVB *Rs(off1), *Rd(off2)
            0x18 | 0x19 => {
                // MOVE Rs, *Rd(offset), F
                let off = i32::from(self.fetch_u16(bus) as i16) as u32;
                let val = self.reg(b_file, rs);
                let addr = self.reg(b_file, rd).wrapping_add(off);
                self.write_field(bus, addr, width, val);
                3
            }
            0x1A | 0x1B => {
                // MOVE *Rs(offset), Rd, F
                let off = i32::from(self.fetch_u16(bus) as i16) as u32;
                let addr = self.reg(b_file, rs).wrapping_add(off);
                let val = self.read_field(bus, addr, width, signed);
                self.set_reg(b_file, rd, val);
                self.set_nz_clear_v(val);
                5
            }
            0x1C | 0x1D => {
                // MOVE *Rs(off1), *Rd(off2), F
                let off1 = i32::from(self.fetch_u16(bus) as i16) as u32;
                let off2 = i32::from(self.fetch_u16(bus) as i16) as u32;
                let sa = self.reg(b_file, rs).wrapping_add(off1);
                let da = self.reg(b_file, rd).wrapping_add(off2);
                let val = self.read_field(bus, sa, width, false);
                self.write_field(bus, da, width, val);
                5
            }
            0x1E => {
                // MOVB *Rs(off1), *Rd(off2)
                let off1 = i32::from(self.fetch_u16(bus) as i16) as u32;
                let off2 = i32::from(self.fetch_u16(bus) as i16) as u32;
                let sa = self.reg(b_file, rs).wrapping_add(off1);
                let da = self.reg(b_file, rd).wrapping_add(off2);
                let val = self.read_field(bus, sa, 8, false);
                self.write_field(bus, da, 8, val);
                5
            }
            _ => 1,
        }
    }

    /// Group `0xC000..=0xCFFF`: `JRcc` (short/long relative) and `JAcc` (absolute).
    fn exec_jump_cond<B: Bus>(&mut self, bus: &mut B, op: u16) -> u32 {
        let cc = (op >> 8) & 0xF;
        let disp8 = (op & 0xFF) as u8;
        let taken = self.eval_cond(cc);

        match disp8 {
            0x00 => {
                // JRcc disp16 (long relative)
                let disp16 = i32::from(self.fetch_u16(bus) as i16);
                if taken {
                    self.pc = self.pc.wrapping_add((disp16 << 4) as u32) & !0xF;
                    3
                } else {
                    2
                }
            }
            0x80 => {
                // JAcc addr32 (absolute)
                let addr = self.fetch_u32(bus) & !0xF;
                if taken {
                    self.pc = addr;
                    3
                } else {
                    4
                }
            }
            _ => {
                // JRcc disp8 (short relative)
                if taken {
                    let disp = i32::from(disp8 as i8);
                    self.pc = self.pc.wrapping_add((disp << 4) as u32) & !0xF;
                    2
                } else {
                    1
                }
            }
        }
    }

    /// Group `0xD000..=0xDFFF`: `MOVE *Rs(off), *Rd+`, `MOVE @SAddr, *Rd+`, `EXGF`, `LINE`, 34020 `FLINE`/`CEXEC`.
    fn exec_group_d<B: Bus>(&mut self, bus: &mut B, op: u16) -> u32 {
        if op == 0xDF1A {
            return self.exec_line(bus, false);
        }
        if op == 0xDF9A {
            return self.exec_line(bus, true);
        }
        if self.model.is_34020() && op & 0xFF60 == 0xDE00 {
            // FLINE 0 and 1
            return self.exec_line(bus, op & 0x80 != 0);
        }

        let b_file = (op & 0x0010) != 0;
        let rs = ((op >> 5) & 0xF) as usize;
        let rd = (op & 0xF) as usize;

        match op & 0xFE00 {
            0xD000 | 0xD200 => {
                // MOVE *Rs(offset), *Rd+, F
                let field = u8::from((op & 0x0200) != 0);
                let width = self.field_size(field);
                let off = i32::from(self.fetch_u16(bus) as i16) as u32;
                let sa = self.reg(b_file, rs).wrapping_add(off);
                let val = self.read_field(bus, sa, width, false);
                let da = self.reg(b_file, rd);
                self.write_field(bus, da, width, val);
                self.set_reg(b_file, rd, da.wrapping_add(width));
                5
            }
            0xD400 | 0xD600 => {
                let field = u8::from((op & 0x0200) != 0);
                if (op & 0x0100) == 0 {
                    // MOVE @SAddr, *Rd+, F (0xD400..0xD41F / 0xD600..0xD61F)
                    let width = self.field_size(field);
                    let sa = self.fetch_u32(bus);
                    let val = self.read_field(bus, sa, width, false);
                    let da = self.reg(b_file, rd);
                    self.write_field(bus, da, width, val);
                    self.set_reg(b_file, rd, da.wrapping_add(width));
                    6
                } else {
                    // EXGF Rd, F (0xD500..0xD51F / 0xD700..0xD71F)
                    let old_rd = self.reg(b_file, rd) & 0x3F;
                    if field == 0 {
                        let old_f = self.st & 0x3F;
                        self.st = (self.st & !0x3F) | old_rd;
                        self.set_reg(b_file, rd, old_f);
                    } else {
                        let old_f = (self.st >> 6) & 0x3F;
                        self.st = (self.st & !(0x3F << 6)) | (old_rd << 6);
                        self.set_reg(b_file, rd, old_f);
                    }
                    1
                }
            }
            0xD800 if self.model.is_34020() => {
                // TMS34020 CEXEC L (consume 32-bit cmd)
                let _cmd = self.fetch_u32(bus);
                4
            }
            _ => 1,
        }
    }

    /// Groups `0xE000..=0xFFFF`: XY arithmetic, `CPW`, `CVXYL`, `MOVX`, `MOVY`, `PIXT`, `DRAV`.
    fn exec_group_e_f<B: Bus>(&mut self, bus: &mut B, op: u16) -> u32 {
        let b_file = (op & 0x0010) != 0;
        let rs = ((op >> 5) & 0xF) as usize;
        let rd = (op & 0xF) as usize;
        let src = self.reg(b_file, rs);
        let dst = self.reg(b_file, rd);

        match (op >> 9) & 0xF {
            0x0 => {
                // ADDXY Rs, Rd
                let rx = (dst as u16).wrapping_add(src as u16);
                let ry = ((dst >> 16) as u16).wrapping_add((src >> 16) as u16);
                self.set_reg(b_file, rd, u32::from(rx) | (u32::from(ry) << 16));
                self.set_nczv(rx == 0, (ry & 0x8000) != 0, ry == 0, (rx & 0x8000) != 0);
                1
            }
            0x1 => {
                // SUBXY Rs, Rd
                let dx = dst as u16;
                let dy = (dst >> 16) as u16;
                let sx = src as u16;
                let sy = (src >> 16) as u16;
                let rx = dx.wrapping_sub(sx);
                let ry = dy.wrapping_sub(sy);
                self.set_reg(b_file, rd, u32::from(rx) | (u32::from(ry) << 16));
                self.set_nczv(
                    rx == 0,
                    (dy as i16) < (sy as i16),
                    ry == 0,
                    (dx as i16) < (sx as i16),
                );
                1
            }
            0x2 => {
                // CMPXY Rs, Rd
                let dx = dst as u16;
                let dy = (dst >> 16) as u16;
                let sx = src as u16;
                let sy = (src >> 16) as u16;
                self.set_nczv(
                    dx == sx,
                    (dy as i16) < (sy as i16),
                    dy == sy,
                    (dx as i16) < (sx as i16),
                );
                1
            }
            0x3 => {
                // CPW Rs, Rd
                let code = self.compute_cpw(src);
                self.set_reg(b_file, rd, code);
                if code != 0 {
                    self.st |= st::V;
                } else {
                    self.st &= !st::V;
                }
                1
            }
            0x4 => {
                // CVXYL Rs, Rd
                let lin = self.xy_to_linear(src, self.io[io_reg::CONVDP]);
                self.set_reg(b_file, rd, lin);
                3
            }
            0x5 if self.model.is_34020() => {
                // CVSXYL Rs, Rd
                let lin = self.xy_to_linear(src, self.io[io_reg::CONVSP]);
                self.set_reg(b_file, rd, lin);
                3
            }
            0x6 => {
                // MOVX Rs, Rd (0xEC00)
                self.set_reg(b_file, rd, (dst & 0xFFFF_0000) | (src & 0x0000_FFFF));
                1
            }
            0x7 => {
                // MOVY Rs, Rd (0xEE00)
                self.set_reg(b_file, rd, (dst & 0x0000_FFFF) | (src & 0xFFFF_0000));
                1
            }
            0x8 => self.exec_pixt(bus, 0, b_file, rs, rd),
            0x9 => self.exec_pixt(bus, 1, b_file, rs, rd),
            0xA => self.exec_pixt(bus, 2, b_file, rs, rd),
            0xB => self.exec_drav(bus, b_file, rs, rd),
            0xC => self.exec_pixt(bus, 4, b_file, rs, rd),
            0xD => self.exec_pixt(bus, 5, b_file, rs, rd),
            0xE => self.exec_pixt(bus, 6, b_file, rs, rd),
            _ => 1,
        }
    }

    /// Shift Left Arithmetic (`SLA`): updates `N, C, Z, V`.
    #[inline]
    fn do_sla(&mut self, val: u32, count: u32) -> u32 {
        let k = count & 31;
        if k == 0 {
            self.set_nczv((val & 0x8000_0000) != 0, false, val == 0, false);
            return val;
        }
        let res = val << k;
        let c = ((val >> (32 - k)) & 1) != 0;
        let top = (val as i32) >> (31 - k);
        let v = top != 0 && top != -1;
        self.set_nczv((res & 0x8000_0000) != 0, c, res == 0, v);
        res
    }

    /// Shift Left Logical (`SLL`): updates `C, Z`.
    #[inline]
    fn do_sll(&mut self, val: u32, count: u32) -> u32 {
        let k = count & 31;
        let (res, c) = if k == 0 { (val, false) } else { (val << k, ((val >> (32 - k)) & 1) != 0) };
        let mut s = self.st & !(st::C | st::Z);
        if c {
            s |= st::C;
        }
        if res == 0 {
            s |= st::Z;
        }
        self.st = s;
        res
    }

    /// Shift Right Arithmetic (`SRA`): updates `N, C, Z`.
    #[inline]
    fn do_sra(&mut self, val: u32, count: u32) -> u32 {
        let k = count & 31;
        let (res, c) = if k == 0 {
            (val, false)
        } else {
            (((val as i32) >> k) as u32, ((val >> (k - 1)) & 1) != 0)
        };
        let mut s = self.st & !(st::N | st::C | st::Z);
        if (res & 0x8000_0000) != 0 {
            s |= st::N;
        }
        if c {
            s |= st::C;
        }
        if res == 0 {
            s |= st::Z;
        }
        self.st = s;
        res
    }

    /// Shift Right Logical (`SRL`): updates `C, Z`.
    #[inline]
    fn do_srl(&mut self, val: u32, count: u32) -> u32 {
        let k = count & 31;
        let (res, c) = if k == 0 { (val, false) } else { (val >> k, ((val >> (k - 1)) & 1) != 0) };
        let mut s = self.st & !(st::C | st::Z);
        if c {
            s |= st::C;
        }
        if res == 0 {
            s |= st::Z;
        }
        self.st = s;
        res
    }

    /// Rotate Left (`RL`): updates `C, Z`.
    #[inline]
    fn do_rl(&mut self, val: u32, count: u32) -> u32 {
        let k = count & 31;
        let (res, c) = if k == 0 {
            (val, false)
        } else {
            let r = val.rotate_left(k);
            (r, (r & 1) != 0)
        };
        let mut s = self.st & !(st::C | st::Z);
        if c {
            s |= st::C;
        }
        if res == 0 {
            s |= st::Z;
        }
        self.st = s;
        res
    }
}
