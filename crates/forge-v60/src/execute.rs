//! Instruction decoder and execution engine for [`V60`], implementing the authentic
//! NEC uPD70616 (V60) / uPD70632 (V70) instruction encoding per the 1986 NEC
//! *uPD70616 Programmer's Reference Manual*.

use crate::{
    Bus, V60,
    am::{Operand, Size},
    preg, psw, reg, vector,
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

        // 2. Maskable external interrupt (when PSW.IE == 1, wakes HALT).
        if (self.psw & psw::IE) != 0 && bus.irq_pending() {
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
            // Format V: CLRTLBA (clear all TLB entries)
            0x10 => 8,
            // Format IV: BSR disp16
            0x48 => {
                let disp = i32::from(self.fetch_u16(bus) as i16) as u32;
                self.push_u32(bus, self.pc);
                self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                10
            }
            // Format VII / Format II extended prefixes (0x58..=0x5F)
            0x58 => self.exec_char_string(bus, false, inst_pc),
            0x59 => self.exec_decimal(bus, inst_pc),
            0x5A => self.exec_char_string(bus, true, inst_pc),
            0x5B => self.exec_bit_string(bus, inst_pc),
            0x5C => self.exec_fpu_s(bus, inst_pc),
            0x5D => self.exec_bitfield(bus, inst_pc),
            0x5E => self.exec_fpu_l(bus, inst_pc),
            0x5F => self.exec_fpu_cvt(bus, inst_pc),
            // Format IV: 8-bit conditional/unconditional branches (0x6A = BR disp8)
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
            // Format IV: 16-bit conditional/unconditional branches (0x7A = BR disp16)
            0x70..=0x7F => {
                let disp = i32::from(self.fetch_u16(bus) as i16) as u32;
                let cond = opcode & 0x0F;
                if cond == 0x0A || (cond != 0x0B && self.eval_cc(cond)) {
                    self.pc = inst_pc.wrapping_add(disp) & self.addr_mask;
                    8
                } else {
                    4
                }
            }
            // Format VI: DBcc / TB (`cc = ((spec >> 5) << 1) | (opcode & 1)`)
            0xC6 | 0xC7 => self.exec_dbcc(bus, opcode, inst_pc),
            // Format V: 0-operand instructions
            0xC8 => self.exception_body(bus, vector::BRK, (u32::from(vector::BRK) << 16) | 4),
            0xC9 => {
                if self.flag(psw::OV) {
                    self.exception_body(bus, vector::BRKV, (u32::from(vector::BRKV) << 16) | 4)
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
                    self.exception_body(bus, vector::TRAPFL, (u32::from(vector::TRAPFL) << 16) | 4)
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
            // Format III: 1-operand instructions (0xD0..=0xFF, bit 0 = M)
            0xD0..=0xFF => self.exec_fmt3(bus, opcode, inst_pc),
            // Format I / Format II two-operand instructions
            _ => self.exec_fmt1_or_2(bus, opcode, inst_pc),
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
            0xA => true,           // R / T (always)
            0xB => false,          // F (never) / TB
            0xC => s != ov,        // LT
            0xD => s == ov,        // GE
            0xE => (s != ov) || z, // LE
            _ => (s == ov) && !z,  // GT
        }
    }

    /// Determine `(src_size, dst_size)` for Format I/II two-operand opcodes.
    const fn two_op_sizes(op: u8) -> Option<(Size, Size)> {
        match op {
            // Byte -> Byte
            0x08 | 0x09 | 0x20 | 0x21 | 0x38 | 0x39 | 0x41 | 0x47 | 0x4B | 0x50 | 0x51 | 0x80
            | 0x81 | 0x88 | 0x89 | 0x90 | 0x91 | 0x98 | 0x99 | 0xA0 | 0xA1 | 0xA8 | 0xA9 | 0xB0
            | 0xB1 | 0xB8 | 0xB9 => Some((Size::B, Size::B)),
            // Byte -> Halfword
            0x0A | 0x0B | 0x8B | 0x9B | 0xAB | 0xBB => Some((Size::B, Size::H)),
            // Byte -> Word
            0x0C | 0x0D | 0x40 | 0x8D | 0x9D | 0xAD | 0xBD => Some((Size::B, Size::W)),
            // Halfword -> Byte
            0x19 => Some((Size::H, Size::B)),
            // Halfword -> Halfword
            0x1B | 0x22 | 0x23 | 0x3A | 0x3B | 0x43 | 0x52 | 0x53 | 0x82 | 0x83 | 0x8A | 0x92
            | 0x93 | 0x9A | 0xA2 | 0xA3 | 0xAA | 0xB2 | 0xB3 | 0xBA => Some((Size::H, Size::H)),
            // Halfword -> Word
            0x1C | 0x1D | 0x42 => Some((Size::H, Size::W)),
            // Word -> Byte
            0x29 | 0x4D | 0x4E | 0x4F => Some((Size::W, Size::B)),
            // Word -> Halfword
            0x2B => Some((Size::W, Size::H)),
            // Word -> Word
            0x01 | 0x02 | 0x03 | 0x04 | 0x12 | 0x13 | 0x14 | 0x24 | 0x25 | 0x2C | 0x2D | 0x3C
            | 0x3D | 0x44 | 0x45 | 0x49 | 0x4A | 0x4C | 0x54 | 0x55 | 0x84 | 0x85 | 0x87 | 0x8C
            | 0x94 | 0x95 | 0x97 | 0x9C | 0xA4 | 0xA5 | 0xA7 | 0xAC | 0xB4 | 0xB5 | 0xB7 | 0xBC => {
                Some((Size::W, Size::W))
            }
            // Word -> Doubleword (64-bit)
            0x05 | 0x15 | 0x86 | 0x96 | 0xA6 | 0xB6 => Some((Size::W, Size::L)),
            // Doubleword -> Doubleword (MOV.D)
            0x3F => Some((Size::L, Size::L)),
            _ => None,
        }
    }

    /// Execute a Format I (`byte1.bit7 == 0`) or Format II (`byte1.bit7 == 1`) two-operand
    /// instruction per Section 6 of the NEC uPD70616 Programmer's Reference Manual.
    fn exec_fmt1_or_2<B: Bus>(&mut self, bus: &mut B, op: u8, inst_pc: u32) -> u32 {
        let Some((sz1, sz2)) = Self::two_op_sizes(op) else {
            return self.exception_body(
                bus,
                vector::ILLEGAL,
                (u32::from(vector::ILLEGAL) << 16) | 4,
            );
        };
        let spec = self.fetch_u8(bus);
        let (op1, op2) = if (spec & 0x80) == 0 {
            // Format I: bit 6 = m, bit 5 = d, bits 4..0 = reg.
            // d == 0: reg is source (op1), mod is destination (op2).
            // d == 1: mod is source (op1), reg is destination (op2).
            let m = (spec & 0x40) != 0;
            let d = (spec & 0x20) != 0;
            let reg = usize::from(spec & 0x1F);
            let reg_op = Operand::Reg(reg);
            if !d {
                let before = self.r[reg];
                let am_op = self.decode_am(bus, m, sz2, inst_pc);
                // A source register is read before the destination's auto-increment or
                // -decrement of the same register: System 32 programs fill a table with each
                // slot's own address by `MOV.H Rn, [Rn+]`.
                let src = if self.r[reg] != before
                    && sz1 != Size::L
                    && !matches!(op, 0x41 | 0x43 | 0x45 | 0x4C)
                {
                    Operand::Imm(u64::from(before))
                } else {
                    reg_op
                };
                (src, am_op)
            } else {
                let am_op = self.decode_am(bus, m, sz1, inst_pc);
                (am_op, reg_op)
            }
        } else {
            // Format II: bit 6 = m1 (first operand), bit 5 = m2 (second operand).
            let m1 = (spec & 0x40) != 0;
            let m2 = (spec & 0x20) != 0;
            let a1 = self.decode_am(bus, m1, sz1, inst_pc);
            let before = if let Operand::Reg(r) = a1 { self.r[r] } else { 0 };
            let a2 = self.decode_am(bus, m2, sz2, inst_pc);
            // As in Format I, a register source keeps its value from before the second
            // operand's auto-increment or -decrement.
            let a1 = match a1 {
                Operand::Reg(r)
                    if self.r[r] != before
                        && sz1 != Size::L
                        && !matches!(op, 0x41 | 0x43 | 0x45 | 0x4C) =>
                {
                    Operand::Imm(u64::from(before))
                }
                other => other,
            };
            (a1, a2)
        };
        self.exec_two_op(bus, op, op1, op2)
    }

    /// Core semantics for all Format I/II two-operand instructions.
    fn exec_two_op<B: Bus>(&mut self, bus: &mut B, op: u8, op1: Operand, op2: Operand) -> u32 {
        match op {
            // LDTASK list, TCBptr (0x01): the task control block holds TKCW, then the level
            // stack pointers that SYCW bits 8..=11 select (L0SP..L3SP), then the listed
            // registers. The task runs on its level stack, so PSW.IS is cleared first.
            0x01 => {
                let list = self.read_op(bus, op1, Size::W);
                let mut tcb = self.read_op(bus, op2, Size::W);
                self.set_psw(self.psw & !psw::IS);
                self.write_preg(preg::TR, tcb);
                let tkcw = self.mem_read_u32(bus, tcb);
                self.write_preg(preg::TKCW, tkcw);
                tcb = tcb.wrapping_add(4);
                let sycw = self.read_preg(preg::SYCW);
                for level in 0..4usize {
                    if sycw & (0x100 << level) != 0 {
                        self.preg[preg::L0SP + level] = self.mem_read_u32(bus, tcb);
                        tcb = tcb.wrapping_add(4);
                    }
                }
                self.r[reg::SP] = self.preg[Self::active_sp_slot(self.psw)];
                for i in 0..31usize {
                    if (list >> i) & 1 != 0 {
                        self.r[i] = self.mem_read_u32(bus, tcb);
                        tcb = tcb.wrapping_add(4);
                    }
                }
                24
            }
            // STPR regID, dst (0x02)
            0x02 => {
                let idx = match op1 {
                    Operand::Reg(r) => r,
                    _ => self.read_op(bus, op1, Size::W) as usize,
                };
                let val = self.read_preg(idx);
                self.write_op(bus, op2, Size::W, val);
                10
            }
            // GETRA va, dst (0x03) — physical mode returns masked address
            0x03 => {
                let va = self.read_op(bus, op1, Size::W) & self.addr_mask;
                self.write_op(bus, op2, Size::W, va);
                8
            }
            // GETPTE / GETATE / UPDPTE / UPDATE (0x04, 0x05, 0x14, 0x15)
            0x04 => {
                self.write_op(bus, op2, Size::W, 0);
                8
            }
            0x05 => {
                self.write_op_u64(bus, op2, 0);
                8
            }
            0x14 | 0x15 => 8,
            // RVBIT src.b, dst.b (0x08)
            0x08 => {
                let v = (self.read_op(bus, op1, Size::B) as u8).reverse_bits();
                self.write_op(bus, op2, Size::B, u32::from(v));
                self.set_logic_flags(u32::from(v), Size::B);
                6
            }
            // MOV.B (0x09) / MOV.H (0x1B) / MOV.W (0x2D) / MOV.D (0x3F)
            0x09 => {
                let v = self.read_op(bus, op1, Size::B);
                self.write_op(bus, op2, Size::B, v);
                4
            }
            0x1B => {
                let v = self.read_op(bus, op1, Size::H);
                self.write_op(bus, op2, Size::H, v);
                4
            }
            0x2D => {
                let v = self.read_op(bus, op1, Size::W);
                self.write_op(bus, op2, Size::W, v);
                4
            }
            0x3F => {
                let v = self.read_op_u64(bus, op1);
                self.write_op_u64(bus, op2, v);
                6
            }
            // MOVS.BH (0x0A) / MOVZ.BH (0x0B) / MOVS.BW (0x0C) / MOVZ.BW (0x0D)
            // MOVS.HW (0x1C) / MOVZ.HW (0x1D)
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
            0x1C => {
                let v = i32::from(self.read_op(bus, op1, Size::H) as i16) as u32;
                self.write_op(bus, op2, Size::W, v);
                4
            }
            0x1D => {
                let v = self.read_op(bus, op1, Size::H) & 0xFFFF;
                self.write_op(bus, op2, Size::W, v);
                4
            }
            // LDPR src.w, regID.w (0x12). A memory source loads its effective address: System 32
            // boot code loads SBR from a direct-address operand that names its vector table.
            0x12 => {
                let val = match op1 {
                    Operand::Mem(ea) => ea,
                    _ => self.read_op(bus, op1, Size::W),
                };
                let idx = match op2 {
                    Operand::Reg(r) => r,
                    _ => self.read_op(bus, op2, Size::W) as usize,
                };
                self.write_preg(idx, val);
                10
            }
            // UPDPSW.W newPSW, mask (0x13)
            0x13 => {
                let new_val = self.read_op(bus, op1, Size::W);
                let mask = self.read_op(bus, op2, Size::W);
                let next = (self.psw & !mask) | (new_val & mask);
                self.set_psw(next);
                12
            }
            // MOVT.HB (0x19) / MOVT.WB (0x29) / MOVT.WH (0x2B)
            0x19 => {
                let s = self.read_op(bus, op1, Size::H) as i16;
                let t = s as i8;
                self.write_op(bus, op2, Size::B, u32::from(t as u8));
                self.set_flag(psw::OV, i16::from(t) != s);
                4
            }
            0x29 => {
                let s = self.read_op(bus, op1, Size::W) as i32;
                let t = s as i8;
                self.write_op(bus, op2, Size::B, u32::from(t as u8));
                self.set_flag(psw::OV, i32::from(t) != s);
                4
            }
            0x2B => {
                let s = self.read_op(bus, op1, Size::W) as i32;
                let t = s as i16;
                self.write_op(bus, op2, Size::H, u32::from(t as u16));
                self.set_flag(psw::OV, i32::from(t) != s);
                4
            }
            // IN.B (0x20) / IN.H (0x22) / IN.W (0x24): op1 = port addr, op2 = dst
            0x20 | 0x22 | 0x24 => {
                let sz = match op {
                    0x20 => Size::B,
                    0x22 => Size::H,
                    _ => Size::W,
                };
                let port = self.operand_ea(op1) & self.addr_mask;
                let val = match sz {
                    Size::B => u32::from(bus.io_read_u8(port)),
                    Size::H => u32::from(bus.io_read_u16(port)),
                    _ => bus.io_read_u32(port),
                };
                self.write_op(bus, op2, sz, val);
                10
            }
            // OUT.B (0x21) / OUT.H (0x23) / OUT.W (0x25): op1 = src, op2 = port addr
            0x21 | 0x23 | 0x25 => {
                let sz = match op {
                    0x21 => Size::B,
                    0x23 => Size::H,
                    _ => Size::W,
                };
                let val = self.read_op(bus, op1, sz);
                let port = self.operand_ea(op2) & self.addr_mask;
                match sz {
                    Size::B => bus.io_write_u8(port, val as u8),
                    Size::H => bus.io_write_u16(port, val as u16),
                    _ => bus.io_write_u32(port, val),
                }
                10
            }
            // RVBYT src.w, dst.w (0x2C)
            0x2C => {
                let v = self.read_op(bus, op1, Size::W).swap_bytes();
                self.write_op(bus, op2, Size::W, v);
                self.set_logic_flags(v, Size::W);
                6
            }
            // NOT.B (0x38) / NOT.H (0x3A) / NOT.W (0x3C): dst = !src
            0x38 => self.do_not(bus, op1, op2, Size::B),
            0x3A => self.do_not(bus, op1, op2, Size::H),
            0x3C => self.do_not(bus, op1, op2, Size::W),
            // NEG.B (0x39) / NEG.H (0x3B) / NEG.W (0x3D): dst = -src
            0x39 => self.do_neg(bus, op1, op2, Size::B),
            0x3B => self.do_neg(bus, op1, op2, Size::H),
            0x3D => self.do_neg(bus, op1, op2, Size::W),
            // MOVEA.B (0x40) / MOVEA.H (0x42) / MOVEA.W (0x44)
            0x40 | 0x42 | 0x44 => {
                let ea = self.operand_ea(op1);
                self.write_op(bus, op2, Size::W, ea);
                4
            }
            // XCH.B (0x41) / XCH.H (0x43) / XCH.W (0x45)
            0x41 => self.do_xch(bus, op1, op2, Size::B),
            0x43 => self.do_xch(bus, op1, op2, Size::H),
            0x45 => self.do_xch(bus, op1, op2, Size::W),
            // SETF cond.b, dst.b (0x47)
            0x47 => {
                let cc = (self.read_op(bus, op1, Size::B) & 0x0F) as u8;
                let res = u32::from(self.eval_cc(cc));
                self.write_op(bus, op2, Size::B, res);
                6
            }
            // CALL target, arg (0x49)
            0x49 => {
                let target = self.operand_ea(op1) & self.addr_mask;
                let new_ap = self.operand_ea(op2);
                self.push_u32(bus, self.r[reg::AP]);
                self.r[reg::AP] = new_ap;
                self.push_u32(bus, self.pc);
                self.pc = target;
                14
            }
            // UPDPSW.H newPSW, mask (0x4A): updates low 16 bits of PSW only
            0x4A => {
                let new_val = self.read_op(bus, op1, Size::W) & 0xFFFF;
                let mask = self.read_op(bus, op2, Size::W) & 0xFFFF;
                let next = (self.psw & !mask) | (new_val & mask);
                self.set_psw(next);
                8
            }
            // CHLVL level.b, arg.b (0x4B)
            0x4B => {
                let level = (self.read_op(bus, op1, Size::B) & 3) as u8;
                let arg = self.read_op(bus, op2, Size::B) & 0xFF;
                let vec = vector::CHLVL_BASE + level;
                let old_psw = self.psw;
                let ret_pc = self.pc;
                let new_psw = (old_psw & !(psw::EL_MASK | psw::TE | psw::TP | psw::AE | psw::EM))
                    | (u32::from(level) << psw::EL_SHIFT);
                self.set_psw(new_psw);
                self.push_u32(bus, arg);
                self.push_u32(bus, (u32::from(vec) << 16) | 8);
                self.push_u32(bus, old_psw);
                self.push_u32(bus, ret_pc);
                let entry = self.preg[preg::SBR].wrapping_add(u32::from(vec) * 4);
                self.pc = self.mem_read_u32(bus, entry) & self.addr_mask;
                28
            }
            // CAXI Rn, dst (0x4C): flags <- dst - Rn; if Z==1 { dst <- R28 } else { Rn <- dst }
            0x4C => {
                let expected = self.read_op(bus, op1, Size::W);
                let dst = self.read_op(bus, op2, Size::W);
                self.set_cmp_flags(dst, expected, Size::W);
                if dst == expected {
                    let replacement = self.r[28];
                    self.write_op(bus, op2, Size::W, replacement);
                } else {
                    self.write_op(bus, op1, Size::W, dst);
                }
                16
            }
            // CHKAR / CHKAW / CHKAE (0x4D..=0x4F): physical mode always grants access
            0x4D..=0x4F => {
                self.set_flag(psw::Z, false);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                8
            }
            // REM.B/H/W (0x50, 0x52, 0x54) & REMU.B/H/W (0x51, 0x53, 0x55)
            0x50 => self.do_div_rem(bus, op1, op2, Size::B, true, true),
            0x52 => self.do_div_rem(bus, op1, op2, Size::H, true, true),
            0x54 => self.do_div_rem(bus, op1, op2, Size::W, true, true),
            0x51 => self.do_div_rem(bus, op1, op2, Size::B, false, true),
            0x53 => self.do_div_rem(bus, op1, op2, Size::H, false, true),
            0x55 => self.do_div_rem(bus, op1, op2, Size::W, false, true),
            // ADD.B/H/W (0x80, 0x82, 0x84)
            0x80 => self.do_add(bus, op1, op2, Size::B, false),
            0x82 => self.do_add(bus, op1, op2, Size::H, false),
            0x84 => self.do_add(bus, op1, op2, Size::W, false),
            // MUL.B/H/W (0x81, 0x83, 0x85)
            0x81 => self.do_mul(bus, op1, op2, Size::B, true),
            0x83 => self.do_mul(bus, op1, op2, Size::H, true),
            0x85 => self.do_mul(bus, op1, op2, Size::W, true),
            // MULX (0x86): 32x32 -> 64-bit signed
            0x86 => {
                let s = i64::from(self.read_op(bus, op1, Size::W) as i32);
                let d = i64::from(self.read_op(bus, op2, Size::W) as i32);
                let prod = (d * s) as u64;
                self.write_op_u64(bus, op2, prod);
                self.set_flag(psw::Z, prod == 0);
                self.set_flag(psw::S, (prod >> 63) != 0);
                self.set_flag(psw::OV, false);
                18
            }
            // TEST1 (0x87)
            0x87 => self.do_bit1(bus, op1, op2, 0),
            // OR.B/H/W (0x88, 0x8A, 0x8C)
            0x88 => self.do_bitwise(bus, op1, op2, Size::B, BitOp::Or),
            0x8A => self.do_bitwise(bus, op1, op2, Size::H, BitOp::Or),
            0x8C => self.do_bitwise(bus, op1, op2, Size::W, BitOp::Or),
            // ROT.B/H/W (0x89, 0x8B, 0x8D)
            0x89 => self.do_shift(bus, op1, op2, Size::B, ShiftKind::Rot),
            0x8B => self.do_shift(bus, op1, op2, Size::H, ShiftKind::Rot),
            0x8D => self.do_shift(bus, op1, op2, Size::W, ShiftKind::Rot),
            // ADDC.B/H/W (0x90, 0x92, 0x94)
            0x90 => self.do_add(bus, op1, op2, Size::B, true),
            0x92 => self.do_add(bus, op1, op2, Size::H, true),
            0x94 => self.do_add(bus, op1, op2, Size::W, true),
            // MULU.B/H/W (0x91, 0x93, 0x95)
            0x91 => self.do_mul(bus, op1, op2, Size::B, false),
            0x93 => self.do_mul(bus, op1, op2, Size::H, false),
            0x95 => self.do_mul(bus, op1, op2, Size::W, false),
            // MULUX (0x96): 32x32 -> 64-bit unsigned
            0x96 => {
                let s = u64::from(self.read_op(bus, op1, Size::W));
                let d = u64::from(self.read_op(bus, op2, Size::W));
                let prod = d * s;
                self.write_op_u64(bus, op2, prod);
                self.set_flag(psw::Z, prod == 0);
                self.set_flag(psw::S, (prod >> 63) != 0);
                self.set_flag(psw::OV, false);
                18
            }
            // SET1 (0x97)
            0x97 => self.do_bit1(bus, op1, op2, 1),
            // SUBC.B/H/W (0x98, 0x9A, 0x9C)
            0x98 => self.do_sub(bus, op1, op2, Size::B, true),
            0x9A => self.do_sub(bus, op1, op2, Size::H, true),
            0x9C => self.do_sub(bus, op1, op2, Size::W, true),
            // ROTC.B/H/W (0x99, 0x9B, 0x9D)
            0x99 => self.do_shift(bus, op1, op2, Size::B, ShiftKind::Rotc),
            0x9B => self.do_shift(bus, op1, op2, Size::H, ShiftKind::Rotc),
            0x9D => self.do_shift(bus, op1, op2, Size::W, ShiftKind::Rotc),
            // AND.B/H/W (0xA0, 0xA2, 0xA4)
            0xA0 => self.do_bitwise(bus, op1, op2, Size::B, BitOp::And),
            0xA2 => self.do_bitwise(bus, op1, op2, Size::H, BitOp::And),
            0xA4 => self.do_bitwise(bus, op1, op2, Size::W, BitOp::And),
            // DIV.B/H/W (0xA1, 0xA3, 0xA5)
            0xA1 => self.do_div_rem(bus, op1, op2, Size::B, true, false),
            0xA3 => self.do_div_rem(bus, op1, op2, Size::H, true, false),
            0xA5 => self.do_div_rem(bus, op1, op2, Size::W, true, false),
            // DIVX (0xA6): 64 / 32 signed -> (q32, r32)
            0xA6 => {
                let divisor = i64::from(self.read_op(bus, op1, Size::W) as i32);
                if divisor == 0 {
                    return self.exception_body(
                        bus,
                        vector::ZERO_DIVIDE,
                        (u32::from(vector::ZERO_DIVIDE) << 16) | 4,
                    );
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
            // CLR1 (0xA7)
            0xA7 => self.do_bit1(bus, op1, op2, 2),
            // SUB.B/H/W (0xA8, 0xAA, 0xAC)
            0xA8 => self.do_sub(bus, op1, op2, Size::B, false),
            0xAA => self.do_sub(bus, op1, op2, Size::H, false),
            0xAC => self.do_sub(bus, op1, op2, Size::W, false),
            // SHL.B/H/W (0xA9, 0xAB, 0xAD)
            0xA9 => self.do_shift(bus, op1, op2, Size::B, ShiftKind::Shl),
            0xAB => self.do_shift(bus, op1, op2, Size::H, ShiftKind::Shl),
            0xAD => self.do_shift(bus, op1, op2, Size::W, ShiftKind::Shl),
            // XOR.B/H/W (0xB0, 0xB2, 0xB4)
            0xB0 => self.do_bitwise(bus, op1, op2, Size::B, BitOp::Xor),
            0xB2 => self.do_bitwise(bus, op1, op2, Size::H, BitOp::Xor),
            0xB4 => self.do_bitwise(bus, op1, op2, Size::W, BitOp::Xor),
            // DIVU.B/H/W (0xB1, 0xB3, 0xB5)
            0xB1 => self.do_div_rem(bus, op1, op2, Size::B, false, false),
            0xB3 => self.do_div_rem(bus, op1, op2, Size::H, false, false),
            0xB5 => self.do_div_rem(bus, op1, op2, Size::W, false, false),
            // DIVUX (0xB6): 64 / 32 unsigned -> (q32, r32)
            0xB6 => {
                let divisor = u64::from(self.read_op(bus, op1, Size::W));
                if divisor == 0 {
                    return self.exception_body(
                        bus,
                        vector::ZERO_DIVIDE,
                        (u32::from(vector::ZERO_DIVIDE) << 16) | 4,
                    );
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
            // NOT1 (0xB7)
            0xB7 => self.do_bit1(bus, op1, op2, 3),
            // CMP.B/H/W (0xB8, 0xBA, 0xBC): computes op2 - op1
            0xB8 => self.do_cmp(bus, op1, op2, Size::B),
            0xBA => self.do_cmp(bus, op1, op2, Size::H),
            0xBC => self.do_cmp(bus, op1, op2, Size::W),
            // SHA.B/H/W (0xB9, 0xBB, 0xBD)
            0xB9 => self.do_shift(bus, op1, op2, Size::B, ShiftKind::Sha),
            0xBB => self.do_shift(bus, op1, op2, Size::H, ShiftKind::Sha),
            0xBD => self.do_shift(bus, op1, op2, Size::W, ShiftKind::Sha),
            _ => 4,
        }
    }

    /// Execute `TEST1` (0), `SET1` (1), `CLR1` (2), `NOT1` (3).
    /// Sets `CY` and `Z` from the old bit state (`Z = 1` when old bit was `0`, `CY = old`).
    fn do_bit1<B: Bus>(&mut self, bus: &mut B, op1: Operand, op2: Operand, kind: u8) -> u32 {
        let bit_idx = self.read_op(bus, op1, Size::W);
        let old = match op2 {
            Operand::Reg(idx) => {
                let mask = 1u32 << (bit_idx & 31);
                let prev = (self.r[idx] & mask) != 0;
                match kind {
                    1 => self.r[idx] |= mask,
                    2 => self.r[idx] &= !mask,
                    3 => self.r[idx] ^= mask,
                    _ => {}
                }
                prev
            }
            Operand::Mem(ea) => {
                let byte_addr = ea.wrapping_add((bit_idx as i32).div_euclid(8) as u32);
                let mask = 1u8 << ((bit_idx as i32).rem_euclid(8) as u8);
                let cur = self.mem_read_u8(bus, byte_addr);
                let prev = (cur & mask) != 0;
                match kind {
                    1 => self.mem_write_u8(bus, byte_addr, cur | mask),
                    2 => self.mem_write_u8(bus, byte_addr, cur & !mask),
                    3 => self.mem_write_u8(bus, byte_addr, cur ^ mask),
                    _ => {}
                }
                prev
            }
            Operand::Imm(v) => ((v >> (bit_idx & 31)) & 1) != 0,
        };
        self.set_flag(psw::Z, !old);
        self.set_flag(psw::CY, old);
        8
    }

    /// Execute Format VI (`0xC6` / `0xC7`: `DBcc` and `TB`).
    /// Condition code is `((spec >> 5) << 1) | (opcode & 1)`; `0x0B` (`C7` subop 5) is `TB`.
    fn exec_dbcc<B: Bus>(&mut self, bus: &mut B, opcode: u8, inst_pc: u32) -> u32 {
        let spec = self.fetch_u8(bus);
        let disp = i32::from(self.fetch_u16(bus) as i16) as u32;
        let reg_idx = usize::from(spec & 0x1F);
        let cc = ((spec >> 5) << 1) | (opcode & 1);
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

    /// Execute Format III (`0xD0..=0xFF`, 1 general AM operand, bit 0 = `M`).
    fn exec_fmt3<B: Bus>(&mut self, bus: &mut B, opcode: u8, inst_pc: u32) -> u32 {
        let m = (opcode & 1) != 0;
        let base = opcode & 0xFE;
        match base {
            // DEC.B / H / W (0xD0/1, 0xD2/3, 0xD4/5)
            0xD0 => self.do_inc_dec(bus, m, Size::B, inst_pc, false),
            0xD2 => self.do_inc_dec(bus, m, Size::H, inst_pc, false),
            0xD4 => self.do_inc_dec(bus, m, Size::W, inst_pc, false),
            // JMP (0xD6/7)
            0xD6 => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                self.pc = self.operand_ea(op) & self.addr_mask;
                6
            }
            // INC.B / H / W (0xD8/9, 0xDA/B, 0xDC/D)
            0xD8 => self.do_inc_dec(bus, m, Size::B, inst_pc, true),
            0xDA => self.do_inc_dec(bus, m, Size::H, inst_pc, true),
            0xDC => self.do_inc_dec(bus, m, Size::W, inst_pc, true),
            // PREPARE frame_size (0xDE/F)
            0xDE => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let frame = self.read_op(bus, op, Size::W);
                self.push_u32(bus, self.r[reg::FP]);
                self.r[reg::FP] = self.r[reg::SP];
                self.r[reg::SP] = self.r[reg::SP].wrapping_sub(frame);
                10
            }
            // TASI dst.b (0xE0/1): flags <- dst - 0xFF, dst <- 0xFF
            0xE0 => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                let val = self.read_op(bus, op, Size::B);
                self.set_cmp_flags(val, 0xFF, Size::B);
                self.write_op(bus, op, Size::B, 0xFF);
                12
            }
            // RET arg_bytes (0xE2/3)
            0xE2 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let adj = self.read_op(bus, op, Size::W);
                let ret_pc = self.pop_u32(bus) & self.addr_mask;
                let old_ap = self.pop_u32(bus);
                self.r[reg::SP] = self.r[reg::SP].wrapping_add(adj);
                self.r[reg::AP] = old_ap;
                self.pc = ret_pc;
                12
            }
            // POPM list.w (0xE4/5): scans LSB (R0) to MSB (bit 31 = PSW low halfword)
            0xE4 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let mask = self.read_op(bus, op, Size::W);
                let mut count = 0u32;
                for i in 0..31usize {
                    if (mask >> i) & 1 != 0 {
                        let val = self.pop_u32(bus);
                        self.r[i] = val;
                        count += 1;
                    }
                }
                if (mask & 0x8000_0000) != 0 {
                    let val = self.pop_u32(bus);
                    let next = (self.psw & 0xFFFF_0000) | (val & 0x0000_FFFF);
                    self.set_psw(next);
                    count += 1;
                }
                6 + count * 2
            }
            // POP dst.w (0xE6/7)
            0xE6 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let val = self.pop_u32(bus);
                self.write_op(bus, op, Size::W, val);
                6
            }
            // JSR target (0xE8/9)
            0xE8 => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                let target = self.operand_ea(op) & self.addr_mask;
                self.push_u32(bus, self.pc);
                self.pc = target;
                10
            }
            // RETIU count.h (0xEA/B)
            0xEA => {
                let op = self.decode_am(bus, m, Size::H, inst_pc);
                let adj = self.read_op(bus, op, Size::H);
                let ret_pc = self.pop_u32(bus) & self.addr_mask;
                let old_psw = self.pop_u32(bus);
                self.r[reg::SP] = self.r[reg::SP].wrapping_add(adj);
                self.set_psw(old_psw);
                self.pc = ret_pc;
                18
            }
            // PUSHM list.w (0xEC/D): scans MSB (bit 31 = PSW) down to LSB (R0)
            0xEC => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let mask = self.read_op(bus, op, Size::W);
                let mut count = 0u32;
                if (mask & 0x8000_0000) != 0 {
                    let val = self.psw;
                    self.push_u32(bus, val);
                    count += 1;
                }
                for i in (0..31usize).rev() {
                    if (mask >> i) & 1 != 0 {
                        let val = self.r[i];
                        self.push_u32(bus, val);
                        count += 1;
                    }
                }
                6 + count * 2
            }
            // PUSH src.w (0xEE/F)
            0xEE => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let val = self.read_op(bus, op, Size::W);
                self.push_u32(bus, val);
                6
            }
            // TEST.B / H / W (0xF0/1, 0xF2/3, 0xF4/5): flags <- src - 0
            0xF0 => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                let v = self.read_op(bus, op, Size::B);
                self.set_cmp_flags(v, 0, Size::B);
                4
            }
            0xF2 => {
                let op = self.decode_am(bus, m, Size::H, inst_pc);
                let v = self.read_op(bus, op, Size::H);
                self.set_cmp_flags(v, 0, Size::H);
                4
            }
            0xF4 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let v = self.read_op(bus, op, Size::W);
                self.set_cmp_flags(v, 0, Size::W);
                4
            }
            // GETPSW dst.w (0xF6/7)
            0xF6 => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let psw_val = self.psw;
                self.write_op(bus, op, Size::W, psw_val);
                6
            }
            // TRAP cond&vector.b (0xF8/9): bits 7..4 = condition code, bits 3..0 = vector (48 + n)
            0xF8 => {
                let op = self.decode_am(bus, m, Size::B, inst_pc);
                let arg = self.read_op(bus, op, Size::B) as u8;
                let cond = (arg >> 4) & 0x0F;
                let n = arg & 0x0F;
                if self.eval_cc(cond) {
                    let vec = vector::TRAP_BASE + n;
                    self.exception_body(bus, vec, (u32::from(vec) << 16) | 4)
                } else {
                    4
                }
            }
            // RETIS count.h (0xFA/B)
            0xFA => {
                let op = self.decode_am(bus, m, Size::H, inst_pc);
                let adj = self.read_op(bus, op, Size::H);
                let ret_pc = self.pop_u32(bus) & self.addr_mask;
                let old_psw = self.pop_u32(bus);
                self.r[reg::SP] = self.r[reg::SP].wrapping_add(adj);
                self.set_psw(old_psw);
                self.pc = ret_pc;
                18
            }
            // STTASK list.w (0xFC/D): stores the SYCW-selected level stack pointers and the
            // listed registers into the task control block at TR, after its TKCW word.
            0xFC => {
                let op = self.decode_am(bus, m, Size::W, inst_pc);
                let list = self.read_op(bus, op, Size::W);
                self.flush_sp();
                let mut tcb = self.read_preg(preg::TR).wrapping_add(4);
                let sycw = self.read_preg(preg::SYCW);
                for level in 0..4usize {
                    if sycw & (0x100 << level) != 0 {
                        let sp = self.preg[preg::L0SP + level];
                        self.mem_write_u32(bus, tcb, sp);
                        tcb = tcb.wrapping_add(4);
                    }
                }
                for i in 0..31usize {
                    if (list >> i) & 1 != 0 {
                        let val = self.r[i];
                        self.mem_write_u32(bus, tcb, val);
                        tcb = tcb.wrapping_add(4);
                    }
                }
                24
            }
            // CLRTLB va (0xFE/F)
            0xFE => {
                let _op = self.decode_am(bus, m, Size::W, inst_pc);
                8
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
            BitOp::And => d & s,
            BitOp::Or => d | s,
            BitOp::Xor => d ^ s,
        };
        self.write_op(bus, op2, sz, res);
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
            return self.exception_body(
                bus,
                vector::ZERO_DIVIDE,
                (u32::from(vector::ZERO_DIVIDE) << 16) | 4,
            );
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
        let (res, ov, cy) = if is_inc {
            let r = old.wrapping_add(1) & mask;
            (r, old == (sign - 1), old == mask)
        } else {
            let r = old.wrapping_sub(1) & mask;
            (r, old == sign, old == 0)
        };
        self.write_op(bus, op, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, ov);
        self.set_flag(psw::CY, cy);
        4
    }

    fn do_neg<B: Bus>(&mut self, bus: &mut B, op1: Operand, op2: Operand, sz: Size) -> u32 {
        let mask = sz.mask();
        let sign = sz.sign_bit();
        let old = self.read_op(bus, op1, sz) & mask;
        let res = 0u32.wrapping_sub(old) & mask;
        self.write_op(bus, op2, sz, res);
        self.set_flag(psw::Z, res == 0);
        self.set_flag(psw::S, (res & sign) != 0);
        self.set_flag(psw::OV, old == sign);
        self.set_flag(psw::CY, old != 0);
        4
    }

    fn do_not<B: Bus>(&mut self, bus: &mut B, op1: Operand, op2: Operand, sz: Size) -> u32 {
        let res = (!self.read_op(bus, op1, sz)) & sz.mask();
        self.write_op(bus, op2, sz, res);
        self.set_logic_flags(res, sz);
        4
    }
}

enum BitOp {
    And,
    Or,
    Xor,
}

enum ShiftKind {
    Shl,
    Sha,
    Rot,
    Rotc,
}
