//! Instruction decoder and execution engine for [`V60`].

use crate::{
    Bus, V60,
    am::{Operand, Size},
    psw, reg, vector,
};

impl V60 {
    /// Execute one step (interrupt check, halt idle, or one instruction) and return cycles.
    pub(crate) fn step_inner<B: Bus>(&mut self, bus: &mut B) -> u32 {
        // 1. Non-maskable interrupt (highest priority, wakes HALT).
        if self.nmi_pending || bus.nmi_pending() {
            self.nmi_pending = false;
            bus.acknowledge_nmi();
            return self.interrupt_body(bus, vector::NMI);
        }

        // 2. Maskable external interrupt (when PSW.ID == 0, wakes HALT).
        if (self.psw & psw::ID) == 0 && bus.irq_pending() {
            let vec = bus.acknowledge_irq();
            return self.interrupt_body(bus, vec);
        }

        // 3. Idling while halted.
        if self.halted {
            return 4;
        }

        let inst_pc = self.pc;
        let opcode = self.fetch_u8(bus);

        match opcode {
            // Format V: HALT
            0x00 => {
                self.halted = true;
                4
            }
            // Format I: 2-operand (1 AM + 1 Reg, direction D in bit 7, M in bit 6 of byte 1)
            0x01..=0x3F => self.exec_fmt1(bus, opcode, inst_pc),
            // Format VII: DIV/DIVU/REM/REMU/SHL/SHA/ROT/ROTC (2 general AMs)
            0x40..=0x57 => self.exec_div_shift(bus, opcode, inst_pc),
            // Extended Format VII / Format II prefixes
            0x58 => self.exec_char_string(bus, inst_pc),
            0x59 => self.exec_bit_string(bus, inst_pc),
            0x5A => self.exec_decimal(bus, inst_pc),
            0x5B => self.exec_ext_5b(bus, inst_pc),
            0x5C | 0x5D => self.exec_bitfield(bus, inst_pc),
            0x5E => 4,
            0x5F => self.exec_fpu(bus, inst_pc),
            // Format IV: 8-bit conditional/unconditional branches
            0x60..=0x6F => {
                let disp = i32::from(self.fetch_u8(bus) as i8) as u32;
                let cond = opcode & 0x0F;
                if cond == 0x0A || (cond != 0x0B && self.eval_cc(cond)) {
                    self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                    8
                } else {
                    4
                }
            }
            // Format IV: 16-bit conditional/unconditional branches + BSR (0x7B)
            0x70..=0x7F => {
                let disp = i32::from(self.fetch_u16(bus) as i16) as u32;
                let cond = opcode & 0x0F;
                if cond == 0x0B {
                    // BSR disp16
                    self.push_u32(bus, self.pc);
                    self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                    10
                } else if cond == 0x0A || self.eval_cc(cond) {
                    self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                    8
                } else {
                    4
                }
            }
            // Format VII: two-AM mirror of Format I (0x80..=0xBF -> 0x00..=0x3F)
            0x80..=0xBF => self.exec_fmt7_two_am(bus, opcode & 0x3F, inst_pc),
            // CALL op1(AP), op2(target) (Format VII, 2 AMs)
            0xC0 => {
                let mbyte = self.fetch_u8(bus);
                let op1 = self.decode_am(bus, (mbyte & 0x80) != 0, Size::W, inst_pc);
                let op2 = self.decode_am(bus, (mbyte & 0x40) != 0, Size::W, inst_pc);
                let new_ap = self.operand_ea(op1);
                let target = self.operand_ea(op2) & self.addr_mask;
                self.push_u32(bus, self.r[reg::AP]);
                self.push_u32(bus, self.pc);
                self.r[reg::AP] = new_ap;
                self.pc = target;
                14
            }
            // Format VI: DBcc / TB
            0xC6 | 0xC7 => self.exec_dbcc(bus, opcode, inst_pc),
            // Format V: 0-operand instructions
            0xC8 => self.interrupt_body(bus, vector::BRK),
            0xC9 => {
                if self.flag(psw::OV) {
                    self.interrupt_body(bus, vector::BRKV)
                } else {
                    4
                }
            }
            0xCA => {
                // RSR: return from subroutine (BSR / JSR)
                self.pc = self.pop_u32(bus) & self.addr_mask;
                8
            }
            0xCB => {
                // TRAPFL: trap if OV or SAT is set
                if self.flag(psw::OV) || self.flag(psw::SAT) {
                    self.interrupt_body(bus, vector::TRAPFL)
                } else {
                    4
                }
            }
            0xCC => {
                // DISPOSE: restore SP from FP, pop saved FP
                self.r[reg::SP] = self.r[reg::FP];
                self.r[reg::FP] = self.pop_u32(bus);
                8
            }
            0xCD => 2, // NOP
            // Format III: 1-operand instructions (bit 0 = M)
            0xCE..=0xFF => self.exec_fmt3(bus, opcode, inst_pc),
            _ => self.interrupt_body(bus, vector::ILLEGAL),
        }
    }

    /// Evaluate a 4-bit V60/V70 condition code (`0..=15`).
    #[inline]
    pub(crate) fn eval_cc(&self, cc: u8) -> bool {
        let z = self.flag(psw::Z);
        let s = self.flag(psw::S);
        let ov = self.flag(psw::OV);
        let cy = self.flag(psw::CY);
        match cc & 0x0F {
            0x0 => ov,             // V
            0x1 => !ov,            // NV
            0x2 => cy,             // L / C
            0x3 => !cy,            // NL / NC
            0x4 => z,              // E / Z
            0x5 => !z,             // NE / NZ
            0x6 => cy || z,        // NH
            0x7 => !(cy || z),     // H
            0x8 => s,              // N
            0x9 => !s,             // P
            0xA => true,           // R (always)
            0xB => false,          // reserved / BSR / TB
            0xC => s != ov,        // LT
            0xD => s == ov,        // GE
            0xE => (s != ov) || z, // LE
            _ => (s == ov) && !z,  // GT
        }
    }

    /// Determine `(src_size, dst_size)` for two-operand opcodes `0x01..=0x3F`.
    const fn two_op_sizes(op: u8) -> (Size, Size) {
        match op {
            0x08 | 0x09 | 0x19 | 0x1C | 0x1F | 0x22 | 0x25 | 0x28 | 0x2B | 0x2E | 0x31 | 0x35
            | 0x38 | 0x3B => (Size::B, Size::B),
            0x0A | 0x0B => (Size::B, Size::H),
            0x0C | 0x0D => (Size::B, Size::W),
            0x0E | 0x13 | 0x1A | 0x1D | 0x20 | 0x23 | 0x26 | 0x29 | 0x2C | 0x2F | 0x32 | 0x36
            | 0x39 | 0x3C => (Size::H, Size::H),
            0x10 | 0x11 => (Size::H, Size::W),
            0x14 => (Size::H, Size::B),
            0x15 => (Size::W, Size::B),
            0x16 => (Size::W, Size::H),
            _ => (Size::W, Size::W),
        }
    }

    /// Execute Format I (`0x01..=0x3F`): Byte 1 = `D(7) | M(6) | 0(5) | reg(4..0)`, then `AM`.
    fn exec_fmt1<B: Bus>(&mut self, bus: &mut B, op: u8, inst_pc: u32) -> u32 {
        let spec = self.fetch_u8(bus);
        let dir = (spec & 0x80) != 0;
        let m = (spec & 0x40) != 0;
        let reg_op = Operand::Reg(usize::from(spec & 0x1F));
        let (sz1, sz2) = Self::two_op_sizes(op);
        let (op1, op2) = if !dir {
            let am_op = self.decode_am(bus, m, sz1, inst_pc);
            (am_op, reg_op)
        } else {
            let am_op = self.decode_am(bus, m, sz2, inst_pc);
            (reg_op, am_op)
        };
        self.exec_two_op(bus, op, op1, op2)
    }

    /// Execute Format VII two-AM mirror (`0x80..=0xBF`): Byte 1 = `M1(7) | M2(6)`, then `AM1`, `AM2`.
    fn exec_fmt7_two_am<B: Bus>(&mut self, bus: &mut B, op: u8, inst_pc: u32) -> u32 {
        let mbyte = self.fetch_u8(bus);
        let m1 = (mbyte & 0x80) != 0;
        let m2 = (mbyte & 0x40) != 0;
        let (sz1, sz2) = Self::two_op_sizes(op);
        let op1 = self.decode_am(bus, m1, sz1, inst_pc);
        let op2 = self.decode_am(bus, m2, sz2, inst_pc);
        self.exec_two_op(bus, op, op1, op2)
    }

    /// Core semantics for all two-operand instructions (`0x01..=0x3F` / `0x81..=0xBF`).
    fn exec_two_op<B: Bus>(&mut self, bus: &mut B, op: u8, op1: Operand, op2: Operand) -> u32 {
        match op {
            // LDTASK / STTASK (minimal task-register load/store)
            0x01 => {
                let v = self.read_op(bus, op1, Size::W);
                self.write_preg(crate::preg::TR, v);
                16
            }
            0x02 => {
                let v = self.read_preg(crate::preg::TR);
                self.write_op(bus, op2, Size::W, v);
                16
            }
            // RVBIT: reverse 8 bits of byte
            0x08 => {
                let v = (self.read_op(bus, op1, Size::B) as u8).reverse_bits();
                self.write_op(bus, op2, Size::B, u32::from(v));
                self.set_logic_flags(u32::from(v), Size::B);
                6
            }
            // MOV.B / MOV.H / MOV.W
            0x09 => {
                let v = self.read_op(bus, op1, Size::B);
                self.write_op(bus, op2, Size::B, v);
                4
            }
            0x0E => {
                let v = self.read_op(bus, op1, Size::H);
                self.write_op(bus, op2, Size::H, v);
                4
            }
            0x0F => {
                let v = self.read_op(bus, op1, Size::W);
                self.write_op(bus, op2, Size::W, v);
                4
            }
            // MOVSB.H / MOVZB.H / MOVSB.W / MOVZB.W / MOVSH.W / MOVZH.W
            0x0A => {
                let v = i16::from(self.read_op(bus, op1, Size::B) as i8) as u16;
                self.write_op(bus, op2, Size::H, u32::from(v));
                4
            }
            0x0B => {
                let v = self.read_op(bus, op1, Size::B) & 0xFF;
                self.write_op(bus, op2, Size::H, v);
                4
            }
            0x0C => {
                let v = i32::from(self.read_op(bus, op1, Size::B) as i8) as u32;
                self.write_op(bus, op2, Size::W, v);
                4
            }
            0x0D => {
                let v = self.read_op(bus, op1, Size::B) & 0xFF;
                self.write_op(bus, op2, Size::W, v);
                4
            }
            0x10 => {
                let v = i32::from(self.read_op(bus, op1, Size::H) as i16) as u32;
                self.write_op(bus, op2, Size::W, v);
                4
            }
            0x11 => {
                let v = self.read_op(bus, op1, Size::H) & 0xFFFF;
                self.write_op(bus, op2, Size::W, v);
                4
            }
            // LDPR src_val, preg_idx
            0x12 => {
                let val = self.read_op(bus, op1, Size::W);
                let idx = match op2 {
                    Operand::Reg(r) => r,
                    _ => self.read_op(bus, op2, Size::W) as usize,
                };
                self.write_preg(idx, val);
                10
            }
            // UPDPSW.H mask, value (updates low 16 bits of PSW)
            0x13 => {
                let mask = self.read_op(bus, op1, Size::H) & 0xFFFF;
                let val = self.read_op(bus, op2, Size::H) & 0xFFFF;
                let next = (self.psw & !mask) | (val & mask);
                self.set_psw(next);
                8
            }
            // MOVT.HB / MOVT.WB / MOVT.WH (truncate with overflow check)
            0x14 => {
                let s = self.read_op(bus, op1, Size::H) as i16;
                let t = s as i8;
                self.write_op(bus, op2, Size::B, u32::from(t as u8));
                self.set_flag(psw::OV, i16::from(t) != s);
                4
            }
            0x15 => {
                let s = self.read_op(bus, op1, Size::W) as i32;
                let t = s as i8;
                self.write_op(bus, op2, Size::B, u32::from(t as u8));
                self.set_flag(psw::OV, i32::from(t) != s);
                4
            }
            0x16 => {
                let s = self.read_op(bus, op1, Size::W) as i32;
                let t = s as i16;
                self.write_op(bus, op2, Size::H, u32::from(t as u16));
                self.set_flag(psw::OV, i32::from(t) != s);
                4
            }
            // STPR preg_idx, dst
            0x17 => {
                let idx = match op1 {
                    Operand::Reg(r) => r,
                    _ => self.read_op(bus, op1, Size::W) as usize,
                };
                let val = self.read_preg(idx);
                self.write_op(bus, op2, Size::W, val);
                10
            }
            // RVBYT: reverse 4 bytes of 32-bit word
            0x18 => {
                let v = self.read_op(bus, op1, Size::W).swap_bytes();
                self.write_op(bus, op2, Size::W, v);
                self.set_logic_flags(v, Size::W);
                6
            }
            // CMP.B / H / W (dst - src)
            0x19 => self.do_cmp(bus, op1, op2, Size::B),
            0x1A => self.do_cmp(bus, op1, op2, Size::H),
            0x1B => self.do_cmp(bus, op1, op2, Size::W),
            // ADD.B / H / W
            0x1C => self.do_add(bus, op1, op2, Size::B, false),
            0x1D => self.do_add(bus, op1, op2, Size::H, false),
            0x1E => self.do_add(bus, op1, op2, Size::W, false),
            // ADDC.B / H / W
            0x1F => self.do_add(bus, op1, op2, Size::B, true),
            0x20 => self.do_add(bus, op1, op2, Size::H, true),
            0x21 => self.do_add(bus, op1, op2, Size::W, true),
            // SUB.B / H / W
            0x22 => self.do_sub(bus, op1, op2, Size::B, false),
            0x23 => self.do_sub(bus, op1, op2, Size::H, false),
            0x24 => self.do_sub(bus, op1, op2, Size::W, false),
            // SUBC.B / H / W
            0x25 => self.do_sub(bus, op1, op2, Size::B, true),
            0x26 => self.do_sub(bus, op1, op2, Size::H, true),
            0x27 => self.do_sub(bus, op1, op2, Size::W, true),
            // AND.B / H / W
            0x28 => self.do_bitwise(bus, op1, op2, Size::B, BitOp::And),
            0x29 => self.do_bitwise(bus, op1, op2, Size::H, BitOp::And),
            0x2A => self.do_bitwise(bus, op1, op2, Size::W, BitOp::And),
            // OR.B / H / W
            0x2B => self.do_bitwise(bus, op1, op2, Size::B, BitOp::Or),
            0x2C => self.do_bitwise(bus, op1, op2, Size::H, BitOp::Or),
            0x2D => self.do_bitwise(bus, op1, op2, Size::W, BitOp::Or),
            // XOR.B / H / W
            0x2E => self.do_bitwise(bus, op1, op2, Size::B, BitOp::Xor),
            0x2F => self.do_bitwise(bus, op1, op2, Size::H, BitOp::Xor),
            0x30 => self.do_bitwise(bus, op1, op2, Size::W, BitOp::Xor),
            // TEST.B / H / W (dst & src, discard result)
            0x31 => self.do_bitwise(bus, op1, op2, Size::B, BitOp::Test),
            0x32 => self.do_bitwise(bus, op1, op2, Size::H, BitOp::Test),
            0x33 => self.do_bitwise(bus, op1, op2, Size::W, BitOp::Test),
            // MOVA: move effective address of op1 into op2
            0x34 => {
                let ea = self.operand_ea(op1);
                self.write_op(bus, op2, Size::W, ea);
                4
            }
            // XCH.B / H / W
            0x35 => self.do_xch(bus, op1, op2, Size::B),
            0x36 => self.do_xch(bus, op1, op2, Size::H),
            0x37 => self.do_xch(bus, op1, op2, Size::W),
            // MUL.B / H / W (signed)
            0x38 => self.do_mul(bus, op1, op2, Size::B, true),
            0x39 => self.do_mul(bus, op1, op2, Size::H, true),
            0x3A => self.do_mul(bus, op1, op2, Size::W, true),
            // MULU.B / H / W (unsigned)
            0x3B => self.do_mul(bus, op1, op2, Size::B, false),
            0x3C => self.do_mul(bus, op1, op2, Size::H, false),
            0x3D => self.do_mul(bus, op1, op2, Size::W, false),
            // UPDPSW.W mask, value (updates all 32 bits of PSW)
            0x3E => {
                let mask = self.read_op(bus, op1, Size::W);
                let val = self.read_op(bus, op2, Size::W);
                let next = (self.psw & !mask) | (val & mask);
                self.set_psw(next);
                12
            }
            // CAXI src, dst (Compare and Exchange Interlocked against r[0])
            0x3F => {
                let src = self.read_op(bus, op1, Size::W);
                let dst = self.read_op(bus, op2, Size::W);
                let expected = self.r[0];
                self.set_cmp_flags(dst, expected, Size::W);
                if dst == expected {
                    self.write_op(bus, op2, Size::W, src);
                } else {
                    self.r[0] = dst;
                }
                16
            }
            _ => 4,
        }
    }

    /// Execute `0x40..=0x57` (`DIV`, `DIVU`, `REM`, `REMU`, `SHL`, `SHA`, `ROT`, `ROTC`).
    fn exec_div_shift<B: Bus>(&mut self, bus: &mut B, opcode: u8, inst_pc: u32) -> u32 {
        let mbyte = self.fetch_u8(bus);
        let m1 = (mbyte & 0x80) != 0;
        let m2 = (mbyte & 0x40) != 0;
        let sz = match (opcode - 0x40) % 3 {
            0 => Size::B,
            1 => Size::H,
            _ => Size::W,
        };
        let is_shift = opcode >= 0x4C;
        let op1 = self.decode_am(bus, m1, if is_shift { Size::B } else { sz }, inst_pc);
        let op2 = self.decode_am(bus, m2, sz, inst_pc);

        match opcode {
            0x40..=0x42 => self.do_div_rem(bus, op1, op2, sz, true, false),
            0x43..=0x45 => self.do_div_rem(bus, op1, op2, sz, false, false),
            0x46..=0x48 => self.do_div_rem(bus, op1, op2, sz, true, true),
            0x49..=0x4B => self.do_div_rem(bus, op1, op2, sz, false, true),
            0x4C..=0x4E => self.do_shift(bus, op1, op2, sz, ShiftKind::Shl),
            0x4F..=0x51 => self.do_shift(bus, op1, op2, sz, ShiftKind::Sha),
            0x52..=0x54 => self.do_shift(bus, op1, op2, sz, ShiftKind::Rot),
            0x55..=0x57 => self.do_shift(bus, op1, op2, sz, ShiftKind::Rotc),
            _ => 4,
        }
    }

    /// Execute `0x5B`-prefixed instructions: `TEST1`/`SET1`/`CLR1`/`NOT1`, `MULX`/`MULUX`,
    /// `DIVX`/`DIVUX`, `IN.B/H/W`, `OUT.B/H/W`, `CHKAR`/`CHKAW`/`CHKAE`.
    fn exec_ext_5b<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x80) != 0;
        let m2 = (sub & 0x40) != 0;
        let op = sub & 0x3F;

        match op {
            // TEST1 / SET1 / CLR1 / NOT1
            0x00..=0x03 => {
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::W, inst_pc);
                let bit_idx = self.read_op(bus, op1, Size::W);
                match op2 {
                    Operand::Reg(idx) => {
                        let mask = 1u32 << (bit_idx & 31);
                        let old = (self.r[idx] & mask) != 0;
                        self.set_flag(psw::Z, !old);
                        match op {
                            0x01 => self.r[idx] |= mask,
                            0x02 => self.r[idx] &= !mask,
                            0x03 => self.r[idx] ^= mask,
                            _ => {}
                        }
                    }
                    Operand::Mem(ea) => {
                        let byte_addr = ea.wrapping_add((bit_idx as i32).div_euclid(8) as u32);
                        let mask = 1u8 << ((bit_idx as i32).rem_euclid(8) as u8);
                        let cur = self.mem_read_u8(bus, byte_addr);
                        let old = (cur & mask) != 0;
                        self.set_flag(psw::Z, !old);
                        match op {
                            0x01 => self.mem_write_u8(bus, byte_addr, cur | mask),
                            0x02 => self.mem_write_u8(bus, byte_addr, cur & !mask),
                            0x03 => self.mem_write_u8(bus, byte_addr, cur ^ mask),
                            _ => {}
                        }
                    }
                    Operand::Imm(v) => {
                        let old = ((v >> (bit_idx & 31)) & 1) != 0;
                        self.set_flag(psw::Z, !old);
                    }
                }
                8
            }
            // MULX: 32x32 -> 64-bit signed multiply
            0x04 => {
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::W, inst_pc);
                let s = i64::from(self.read_op(bus, op1, Size::W) as i32);
                let d = i64::from(self.read_op(bus, op2, Size::W) as i32);
                let prod = (d * s) as u64;
                self.write_op_u64(bus, op2, prod);
                self.set_flag(psw::Z, prod == 0);
                self.set_flag(psw::S, (prod >> 63) != 0);
                self.set_flag(psw::OV, false);
                18
            }
            // MULUX: 32x32 -> 64-bit unsigned multiply
            0x05 => {
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::W, inst_pc);
                let s = u64::from(self.read_op(bus, op1, Size::W));
                let d = u64::from(self.read_op(bus, op2, Size::W));
                let prod = d * s;
                self.write_op_u64(bus, op2, prod);
                self.set_flag(psw::Z, prod == 0);
                self.set_flag(psw::S, (prod >> 63) != 0);
                self.set_flag(psw::OV, false);
                18
            }
            // DIVX: 64 / 32 -> (32-bit signed quotient, 32-bit remainder)
            0x06 => {
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::L, inst_pc);
                let divisor = i64::from(self.read_op(bus, op1, Size::W) as i32);
                if divisor == 0 {
                    return self.interrupt_body(bus, vector::ZERO_DIVIDE);
                }
                let dividend = self.read_op_u64(bus, op2) as i64;
                if dividend == i64::MIN && divisor == -1 {
                    self.set_flag(psw::OV, true);
                    return 30;
                }
                let q = dividend / divisor;
                let r = dividend % divisor;
                let ov = q < i64::from(i32::MIN) || q > i64::from(i32::MAX);
                let packed = u64::from(q as u32) | (u64::from(r as u32) << 32);
                self.write_op_u64(bus, op2, packed);
                self.set_flag(psw::Z, (q as u32) == 0);
                self.set_flag(psw::S, (q as i32) < 0);
                self.set_flag(psw::OV, ov);
                30
            }
            // DIVUX: 64 / 32 -> (32-bit unsigned quotient, 32-bit remainder)
            0x07 => {
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::L, inst_pc);
                let divisor = u64::from(self.read_op(bus, op1, Size::W));
                if divisor == 0 {
                    return self.interrupt_body(bus, vector::ZERO_DIVIDE);
                }
                let dividend = self.read_op_u64(bus, op2);
                let q = dividend / divisor;
                let r = dividend % divisor;
                let ov = q > u64::from(u32::MAX);
                let packed = u64::from(q as u32) | (u64::from(r as u32) << 32);
                self.write_op_u64(bus, op2, packed);
                self.set_flag(psw::Z, (q as u32) == 0);
                self.set_flag(psw::S, ((q as u32) & 0x8000_0000) != 0);
                self.set_flag(psw::OV, ov);
                30
            }
            // IN.B / IN.H / IN.W (op1 = I/O port address, op2 = destination)
            0x08..=0x0A => {
                let sz = match op {
                    0x08 => Size::B,
                    0x09 => Size::H,
                    _ => Size::W,
                };
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let op2 = self.decode_am(bus, m2, sz, inst_pc);
                let port = self.operand_ea(op1) & self.addr_mask;
                let val = match sz {
                    Size::B => u32::from(bus.io_read_u8(port)),
                    Size::H => u32::from(bus.io_read_u16(port)),
                    _ => bus.io_read_u32(port),
                };
                self.write_op(bus, op2, sz, val);
                10
            }
            // OUT.B / OUT.H / OUT.W (op1 = source value, op2 = I/O port address)
            0x0B..=0x0D => {
                let sz = match op {
                    0x0B => Size::B,
                    0x0C => Size::H,
                    _ => Size::W,
                };
                let op1 = self.decode_am(bus, m1, sz, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::W, inst_pc);
                let val = self.read_op(bus, op1, sz);
                let port = self.operand_ea(op2) & self.addr_mask;
                match sz {
                    Size::B => bus.io_write_u8(port, val as u8),
                    Size::H => bus.io_write_u16(port, val as u16),
                    _ => bus.io_write_u32(port, val),
                }
                10
            }
            // CHKAR / CHKAW / CHKAE (real-mode access check: always permitted)
            0x10..=0x12 => {
                let _op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let _op2 = self.decode_am(bus, m2, Size::W, inst_pc);
                self.set_flag(psw::Z, false);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                8
            }
            _ => 4,
        }
    }

    /// Execute Format VI (`0xC6` = `DBcc` 0..7, `0xC7` = `DBcc` 8..15 / `TB`).
    fn exec_dbcc<B: Bus>(&mut self, bus: &mut B, opcode: u8, inst_pc: u32) -> u32 {
        let spec = self.fetch_u8(bus);
        let disp = i32::from(self.fetch_u16(bus) as i16) as u32;
        let reg_idx = usize::from(spec & 0x1F);
        let cc = ((opcode & 1) << 3) | (spec >> 5);
        if cc == 0x0B {
            // TB: test register == 0 and branch (no decrement)
            if self.r[reg_idx] == 0 {
                self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                8
            } else {
                4
            }
        } else {
            // DBcc: decrement register; branch if register != 0 && cc holds
            self.r[reg_idx] = self.r[reg_idx].wrapping_sub(1);
            if self.r[reg_idx] != 0 && self.eval_cc(cc) {
                self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                8
            } else {
                4
            }
        }
    }

    /// Execute Format III (`0xCE..=0xFF`, 1 general AM operand, bit 0 = `M`).
    fn exec_fmt3<B: Bus>(&mut self, bus: &mut B, opcode: u8, inst_pc: u32) -> u32 {
        let m = (opcode & 1) != 0;
        let base = opcode & 0xFE;
        match base {
            // TASI: test and set interlocked (byte)
            0xCE => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                let val = self.read_op(bus, op, Size::B);
                self.set_flag(psw::Z, val == 0);
                self.set_flag(psw::S, (val & 0x80) != 0);
                self.set_flag(psw::OV, false);
                self.write_op(bus, op, Size::B, 0xFF);
                12
            }
            // INC.B / H / W (CY unchanged)
            0xD0 => self.do_inc_dec(bus, m, Size::B, inst_pc, true),
            0xD2 => self.do_inc_dec(bus, m, Size::H, inst_pc, true),
            0xD4 => self.do_inc_dec(bus, m, Size::W, inst_pc, true),
            // DEC.B / H / W (CY unchanged)
            0xD6 => self.do_inc_dec(bus, m, Size::B, inst_pc, false),
            0xD8 => self.do_inc_dec(bus, m, Size::H, inst_pc, false),
            0xDA => self.do_inc_dec(bus, m, Size::W, inst_pc, false),
            // NEG.B / H / W
            0xDC => self.do_neg(bus, m, Size::B, inst_pc),
            0xDE => self.do_neg(bus, m, Size::H, inst_pc),
            0xE0 => self.do_neg(bus, m, Size::W, inst_pc),
            // NOT.B / H / W
            0xE2 => self.do_not(bus, m, Size::B, inst_pc),
            0xE4 => self.do_not(bus, m, Size::H, inst_pc),
            0xE6 => self.do_not(bus, m, Size::W, inst_pc),
            // JMP
            0xE8 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                self.pc = self.operand_ea(op) & self.addr_mask;
                6
            }
            // JSR
            0xEA => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let target = self.operand_ea(op) & self.addr_mask;
                self.push_u32(bus, self.pc);
                self.pc = target;
                10
            }
            // PUSH (32-bit)
            0xEC => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let val = self.read_op(bus, op, Size::W);
                self.push_u32(bus, val);
                6
            }
            // POP (32-bit)
            0xEE => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let val = self.pop_u32(bus);
                self.write_op(bus, op, Size::W, val);
                6
            }
            // PUSHM (32-bit register bitmask, r0..r31)
            0xF0 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let mask = self.read_op(bus, op, Size::W);
                let mut count = 0u32;
                for i in 0..32usize {
                    if (mask >> i) & 1 != 0 {
                        let val = self.r[i];
                        self.push_u32(bus, val);
                        count += 1;
                    }
                }
                6 + count * 2
            }
            // POPM (32-bit register bitmask, r31..r0)
            0xF2 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let mask = self.read_op(bus, op, Size::W);
                let mut count = 0u32;
                for i in (0..32usize).rev() {
                    if (mask >> i) & 1 != 0 {
                        let val = self.pop_u32(bus);
                        self.r[i] = val;
                        count += 1;
                    }
                }
                6 + count * 2
            }
            // PREPARE frame_size
            0xF4 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let frame = self.read_op(bus, op, Size::W);
                self.push_u32(bus, self.r[reg::FP]);
                self.r[reg::FP] = self.r[reg::SP];
                self.r[reg::SP] = self.r[reg::SP].wrapping_sub(frame);
                10
            }
            // RET arg_bytes
            0xF6 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let adj = self.read_op(bus, op, Size::W);
                let ret_pc = self.pop_u32(bus) & self.addr_mask;
                let old_ap = self.pop_u32(bus);
                self.r[reg::SP] = self.r[reg::SP].wrapping_add(adj);
                self.r[reg::AP] = old_ap;
                self.pc = ret_pc;
                12
            }
            // RETIU / RETIS arg_bytes
            0xF8 | 0xFA => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let adj = self.read_op(bus, op, Size::W);
                let ret_pc = self.pop_u32(bus) & self.addr_mask;
                let old_psw = self.pop_u32(bus);
                self.r[reg::SP] = self.r[reg::SP].wrapping_add(adj);
                self.set_psw(old_psw);
                self.pc = ret_pc;
                18
            }
            // GETPSW dst
            0xFC => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let psw_val = self.psw;
                self.write_op(bus, op, Size::W, psw_val);
                6
            }
            // TRAP n (software trap -> vector 0x30 + (n & 0xF))
            0xFE => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                let n = (self.read_op(bus, op, Size::B) & 0x0F) as u8;
                self.interrupt_body(bus, vector::TRAP_BASE + n)
            }
            _ => 4,
        }
    }

    #[inline]
    pub(crate) fn set_cmp_flags(&mut self, dst: u32, src: u32, sz: Size) {
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let d = dst & mask;
        let s = src & mask;
        let res = d.wrapping_sub(s) & mask;
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, ((d ^ s) & (d ^ res) & sign) != 0);
        self.set_flag(psw::CY, d < s);
    }

    #[inline]
    fn set_logic_flags(&mut self, res: u32, sz: Size) {
        let v = res & sz.mask();
        self.set_flag(psw::Z, v == 0);
        self.set_flag(psw::S, (v & sz.sign_bit()) != 0);
        self.set_flag(psw::OV, false);
    }

    fn do_cmp<B: Bus>(&mut self, bus: &mut B, op1: Operand, op2: Operand, sz: Size) -> u32 {
        let s = self.read_op(bus, op1, sz);
        let d = self.read_op(bus, op2, sz);
        self.set_cmp_flags(d, s, sz);
        4
    }

    fn do_add<B: Bus>(
        &mut self,
        bus: &mut B,
        op1: Operand,
        op2: Operand,
        sz: Size,
        with_carry: bool,
    ) -> u32 {
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let s = self.read_op(bus, op1, sz) & mask;
        let d = self.read_op(bus, op2, sz) & mask;
        let cin = u64::from(with_carry && self.flag(psw::CY));
        let sum = u64::from(d) + u64::from(s) + cin;
        let res = (sum as u32) & mask;
        self.write_op(bus, op2, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, ((d ^ res) & (s ^ res) & sign) != 0);
        self.set_flag(psw::CY, sum > u64::from(mask));
        4
    }

    fn do_sub<B: Bus>(
        &mut self,
        bus: &mut B,
        op1: Operand,
        op2: Operand,
        sz: Size,
        with_borrow: bool,
    ) -> u32 {
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let s = self.read_op(bus, op1, sz) & mask;
        let d = self.read_op(bus, op2, sz) & mask;
        let bin = i64::from(with_borrow && self.flag(psw::CY));
        let diff = i64::from(d) - i64::from(s) - bin;
        let res = (diff as u32) & mask;
        self.write_op(bus, op2, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, ((d ^ s) & (d ^ res) & sign) != 0);
        self.set_flag(psw::CY, diff < 0);
        4
    }

    fn do_bitwise<B: Bus>(
        &mut self,
        bus: &mut B,
        op1: Operand,
        op2: Operand,
        sz: Size,
        kind: BitOp,
    ) -> u32 {
        let s = self.read_op(bus, op1, sz);
        let d = self.read_op(bus, op2, sz);
        let res = match kind {
            BitOp::And | BitOp::Test => d & s,
            BitOp::Or => d | s,
            BitOp::Xor => d ^ s,
        };
        if !matches!(kind, BitOp::Test) {
            self.write_op(bus, op2, sz, res);
        }
        self.set_logic_flags(res, sz);
        4
    }

    fn do_xch<B: Bus>(&mut self, bus: &mut B, op1: Operand, op2: Operand, sz: Size) -> u32 {
        let a = self.read_op(bus, op1, sz);
        let b = self.read_op(bus, op2, sz);
        self.write_op(bus, op1, sz, b);
        self.write_op(bus, op2, sz, a);
        6
    }

    fn do_mul<B: Bus>(
        &mut self,
        bus: &mut B,
        op1: Operand,
        op2: Operand,
        sz: Size,
        signed: bool,
    ) -> u32 {
        let s = self.read_op(bus, op1, sz);
        let d = self.read_op(bus, op2, sz);
        let (res, ov) = if signed {
            let (ds, ss) = match sz {
                Size::B => (i64::from(d as i8), i64::from(s as i8)),
                Size::H => (i64::from(d as i16), i64::from(s as i16)),
                _ => (i64::from(d as i32), i64::from(s as i32)),
            };
            let prod = ds * ss;
            let trunc = (prod as u32) & sz.mask();
            let sext = match sz {
                Size::B => i64::from(trunc as i8),
                Size::H => i64::from(trunc as i16),
                _ => i64::from(trunc as i32),
            };
            (trunc, prod != sext)
        } else {
            let prod = u64::from(d & sz.mask()) * u64::from(s & sz.mask());
            ((prod as u32) & sz.mask(), prod > u64::from(sz.mask()))
        };
        self.write_op(bus, op2, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sz.sign_bit()) != 0);
        self.set_flag(psw::OV, ov);
        14
    }

    fn do_div_rem<B: Bus>(
        &mut self,
        bus: &mut B,
        op1: Operand,
        op2: Operand,
        sz: Size,
        signed: bool,
        is_rem: bool,
    ) -> u32 {
        let s = self.read_op(bus, op1, sz) & sz.mask();
        if s == 0 {
            return self.interrupt_body(bus, vector::ZERO_DIVIDE);
        }
        let d = self.read_op(bus, op2, sz) & sz.mask();
        let (res, ov) = if signed {
            let (ds, ss, min_val) = match sz {
                Size::B => (i64::from(d as i8), i64::from(s as i8), i64::from(i8::MIN)),
                Size::H => (i64::from(d as i16), i64::from(s as i16), i64::from(i16::MIN)),
                _ => (i64::from(d as i32), i64::from(s as i32), i64::from(i32::MIN)),
            };
            if ds == min_val && ss == -1 {
                let out = if is_rem { 0 } else { (min_val as u32) & sz.mask() };
                (out, true)
            } else {
                let out = if is_rem { ds % ss } else { ds / ss };
                ((out as u32) & sz.mask(), false)
            }
        } else {
            let out = if is_rem { d % s } else { d / s };
            (out & sz.mask(), false)
        };
        self.write_op(bus, op2, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sz.sign_bit()) != 0);
        self.set_flag(psw::OV, ov);
        22
    }

    fn do_shift<B: Bus>(
        &mut self,
        bus: &mut B,
        op1: Operand,
        op2: Operand,
        sz: Size,
        kind: ShiftKind,
    ) -> u32 {
        let count = i32::from(self.read_op(bus, op1, Size::B) as i8);
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let bits = sz.bits();
        let val = self.read_op(bus, op2, sz) & mask;

        let (res, cy, ov) = match kind {
            ShiftKind::Shl => {
                if count == 0 {
                    (val, false, false)
                } else if count > 0 {
                    let n = count as u32;
                    if n <= bits {
                        let out_cy = ((val >> (bits - n)) & 1) != 0;
                        let r = if n == bits { 0 } else { (val << n) & mask };
                        (r, out_cy, false)
                    } else {
                        (0, false, false)
                    }
                } else {
                    let n = (-count) as u32;
                    if n <= bits {
                        let out_cy = ((val >> (n - 1)) & 1) != 0;
                        let r = if n == bits { 0 } else { (val >> n) & mask };
                        (r, out_cy, false)
                    } else {
                        (0, false, false)
                    }
                }
            }
            ShiftKind::Sha => {
                if count == 0 {
                    (val, false, false)
                } else if count > 0 {
                    let n = count as u32;
                    let mut cur = val;
                    let mut out_cy = false;
                    let mut overflow = false;
                    let orig_sign = (cur & sign) != 0;
                    for _ in 0..n.min(bits + 1) {
                        out_cy = (cur & sign) != 0;
                        cur = (cur << 1) & mask;
                        if ((cur & sign) != 0) != orig_sign {
                            overflow = true;
                        }
                    }
                    (cur, out_cy, overflow)
                } else {
                    let n = (-count) as u32;
                    let s_ext: i32 = match sz {
                        Size::B => i32::from(val as i8),
                        Size::H => i32::from(val as i16),
                        _ => val as i32,
                    };
                    if n >= bits {
                        let neg = s_ext < 0;
                        (if neg { mask } else { 0 }, neg, false)
                    } else {
                        let out_cy = ((val >> (n - 1)) & 1) != 0;
                        let r = ((s_ext >> n) as u32) & mask;
                        (r, out_cy, false)
                    }
                }
            }
            ShiftKind::Rot => {
                if count == 0 {
                    (val, false, false)
                } else if count > 0 {
                    let n = (count as u32) % bits;
                    let r = if n == 0 { val } else { ((val << n) | (val >> (bits - n))) & mask };
                    (r, (r & 1) != 0, false)
                } else {
                    let n = ((-count) as u32) % bits;
                    let r = if n == 0 { val } else { ((val >> n) | (val << (bits - n))) & mask };
                    (r, (r & sign) != 0, false)
                }
            }
            ShiftKind::Rotc => {
                let mut cur = val;
                let mut carry = self.flag(psw::CY);
                if count > 0 {
                    let steps = (count as u32) % (bits + 1);
                    for _ in 0..steps {
                        let next_c = (cur & sign) != 0;
                        cur = ((cur << 1) | u32::from(carry)) & mask;
                        carry = next_c;
                    }
                } else if count < 0 {
                    let steps = ((-count) as u32) % (bits + 1);
                    for _ in 0..steps {
                        let next_c = (cur & 1) != 0;
                        cur = (cur >> 1) | if carry { sign } else { 0 };
                        carry = next_c;
                    }
                }
                (cur, carry, false)
            }
        };

        self.write_op(bus, op2, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, ov);
        self.set_flag(psw::CY, cy);
        8
    }

    fn do_inc_dec<B: Bus>(
        &mut self,
        bus: &mut B,
        m: bool,
        sz: Size,
        inst_pc: u32,
        is_inc: bool,
    ) -> u32 {
        let op = self.decode_am(bus, m, sz, inst_pc);
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let old = self.read_op(bus, op, sz) & mask;
        let (res, ov) = if is_inc {
            let r = old.wrapping_add(1) & mask;
            (r, old == (sign - 1))
        } else {
            let r = old.wrapping_sub(1) & mask;
            (r, old == sign)
        };
        self.write_op(bus, op, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, ov);
        4
    }

    fn do_neg<B: Bus>(&mut self, bus: &mut B, m: bool, sz: Size, inst_pc: u32) -> u32 {
        let op = self.decode_am(bus, m, sz, inst_pc);
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let old = self.read_op(bus, op, sz) & mask;
        let res = 0u32.wrapping_sub(old) & mask;
        self.write_op(bus, op, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, old == sign);
        self.set_flag(psw::CY, old != 0);
        4
    }

    fn do_not<B: Bus>(&mut self, bus: &mut B, m: bool, sz: Size, inst_pc: u32) -> u32 {
        let op = self.decode_am(bus, m, sz, inst_pc);
        let res = (!self.read_op(bus, op, sz)) & sz.mask();
        self.write_op(bus, op, sz, res);
        self.set_logic_flags(res, sz);
        4
    }
}

enum BitOp {
    And,
    Or,
    Xor,
    Test,
}

enum ShiftKind {
    Shl,
    Sha,
    Rot,
    Rotc,
}
