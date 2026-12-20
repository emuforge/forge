//! Motorola 68000 instruction decoder and executor (groups `0x0..=0xF`).
//!
//! Instruction encodings and execution times follow the *M68000 Family
//! Programmer's Reference Manual* and *MC68000 User's Manual* (Section 8).

use crate::ea::{
    ResolvedEa, is_alterable_ea, is_data_alterable_ea, is_data_ea, is_memory_alterable_ea,
    is_valid_ea,
};
use crate::{AddressError, Bus, Cpu, SR_N, SR_V, Size, vector};

impl Cpu {
    /// Execute a single fetched 16-bit opcode `op`.
    /// Returns `Ok(true)` if the instruction itself triggered an exception
    /// (suppressing a simultaneous Trace exception on that step).
    pub(crate) fn execute_opcode<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
    ) -> Result<bool, AddressError> {
        match op >> 12 {
            0x0 => self.exec_group_0(bus, op),
            0x1 => self.exec_move::<B, 0>(bus, op),
            0x2 => self.exec_move::<B, 2>(bus, op),
            0x3 => self.exec_move::<B, 1>(bus, op),
            0x4 => self.exec_group_4(bus, op),
            0x5 => self.exec_group_5(bus, op),
            0x6 => self.exec_group_6(bus, op),
            0x7 => self.exec_group_7(bus, op),
            0x8 => self.exec_group_8(bus, op),
            0x9 => self.exec_group_9_d(bus, op, false),
            0xA => {
                self.pc = self.pc.wrapping_sub(2);
                self.take_exception(bus, vector::LINE_1010, 34);
                Ok(true)
            }
            0xB => self.exec_group_b(bus, op),
            0xC => self.exec_group_c(bus, op),
            0xD => self.exec_group_9_d(bus, op, true),
            0xE => self.exec_group_e(bus, op),
            0xF => {
                self.pc = self.pc.wrapping_sub(2);
                self.take_exception(bus, vector::LINE_1111, 34);
                Ok(true)
            }
            _ => unreachable!(),
        }
    }

    fn illegal<B: Bus>(&mut self, bus: &mut B) -> Result<bool, AddressError> {
        if self.is_68010()
            && let Some(done) = self.exec_68010(bus, self.current_ir)?
        {
            return Ok(done);
        }
        self.pc = self.pc.wrapping_sub(2);
        self.take_exception(bus, vector::ILLEGAL_INSTRUCTION, 34);
        Ok(true)
    }

    pub(crate) fn privilege_violation<B: Bus>(
        &mut self,
        bus: &mut B,
    ) -> Result<bool, AddressError> {
        self.pc = self.pc.wrapping_sub(2);
        self.take_exception(bus, vector::PRIVILEGE_VIOLATION, 34);
        Ok(true)
    }

    /// Group 0: Bit manipulation, MOVEP, Immediate ops (ORI/ANDI/SUBI/ADDI/EORI/CMPI).
    fn exec_group_0<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        // Bit 8 = 1: Dynamic bit operations or MOVEP.
        if op & 0x0100 != 0 {
            if mode == 1 {
                return self.exec_movep(bus, op);
            }
            let dn = usize::from((op >> 9) & 7);
            let bit_num = self.d[dn];
            return self.exec_bit_op(bus, (op >> 6) & 3, mode, reg, bit_num, false);
        }

        // Static bit operations: 0x0800..=0x08FF.
        if op & 0x0F00 == 0x0800 {
            let bit_op = (op >> 6) & 3;
            // Static BTST allows PC-relative modes, but NOT #imm (mode 7 reg 4).
            if bit_op == 0 {
                if !is_data_ea(mode, reg) || (mode == 7 && reg == 4) {
                    return self.illegal(bus);
                }
            } else if !is_data_alterable_ea(mode, reg) {
                return self.illegal(bus);
            }
            let bit_num = u32::from(self.fetch_word(bus)? & 0xFF);
            return self.exec_bit_op(bus, bit_op, mode, reg, bit_num, true);
        }

        // Immediate to CCR / SR (ORI, ANDI, EORI).
        if mode == 7 && reg == 4 {
            let kind = (op >> 9) & 7;
            let sz = (op >> 6) & 3;
            if matches!(kind, 0 | 1 | 5) && sz <= 1 {
                if sz == 1 && !self.is_supervisor() {
                    return self.privilege_violation(bus);
                }
                let imm = self.fetch_word(bus)?;
                if sz == 0 {
                    let ccr = self.ccr();
                    let next = match kind {
                        0 => ccr | (imm as u8),
                        1 => ccr & (imm as u8),
                        5 => ccr ^ (imm as u8),
                        _ => unreachable!(),
                    };
                    self.set_ccr(next);
                } else {
                    let sr = self.sr;
                    let next = match kind {
                        0 => sr | imm,
                        1 => sr & imm,
                        5 => sr ^ imm,
                        _ => unreachable!(),
                    };
                    self.set_sr(next);
                }
                self.add_cycles(20);
                return Ok(false);
            }
            return self.illegal(bus);
        }

        // ORI (0), ANDI (1), SUBI (2), ADDI (3), EORI (5), CMPI (6).
        let kind = (op >> 9) & 7;
        let size = match (op >> 6) & 3 {
            0 => Size::Byte,
            1 => Size::Word,
            2 => Size::Long,
            _ => return self.illegal(bus),
        };
        if !matches!(kind, 0 | 1 | 2 | 3 | 5 | 6) {
            return self.illegal(bus);
        }
        if !is_data_alterable_ea(mode, reg) {
            return self.illegal(bus);
        }

        let imm = match size {
            Size::Byte => u32::from(self.fetch_word(bus)? & 0x00FF),
            Size::Word => u32::from(self.fetch_word(bus)?),
            Size::Long => self.fetch_long(bus)?,
        };
        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
        let dst = self.read_ea(bus, ea, size)?;

        let is_reg = matches!(ea, ResolvedEa::DataReg(_));
        let base_cyc: u64 = match (kind, size, is_reg) {
            (6, Size::Long, true) => 14,
            (6, Size::Long, false) => 12,
            (6, _, true) => 8,
            (6, _, false) => 8,
            (_, Size::Long, true) => 16,
            (_, Size::Long, false) => 20,
            (_, _, true) => 8,
            (_, _, false) => 12,
        };

        match kind {
            0 => {
                let res = (dst | imm) & size.mask();
                self.set_nz_clear_vc(res, size);
                self.write_ea(bus, ea, size, res)?;
            }
            1 => {
                let res = (dst & imm) & size.mask();
                self.set_nz_clear_vc(res, size);
                self.write_ea(bus, ea, size, res)?;
            }
            2 => {
                let res = self.alu_sub(dst, imm, size, true);
                self.write_ea(bus, ea, size, res)?;
            }
            3 => {
                let res = self.alu_add(dst, imm, size);
                self.write_ea(bus, ea, size, res)?;
            }
            5 => {
                let res = (dst ^ imm) & size.mask();
                self.set_nz_clear_vc(res, size);
                self.write_ea(bus, ea, size, res)?;
            }
            6 => {
                let _ = self.alu_sub(dst, imm, size, false);
            }
            _ => unreachable!(),
        }

        self.add_cycles(base_cyc + ea_cyc);
        Ok(false)
    }

    #[inline(always)]
    fn exec_bit_op<B: Bus>(
        &mut self,
        bus: &mut B,
        bit_op: u16,
        mode: u8,
        reg: u8,
        bit_num: u32,
        is_static: bool,
    ) -> Result<bool, AddressError> {
        if bit_op == 0 {
            if !is_data_ea(mode, reg) {
                return self.illegal(bus);
            }
        } else if !is_data_alterable_ea(mode, reg) {
            return self.illegal(bus);
        }

        let is_reg = mode == 0;
        let size = if is_reg { Size::Long } else { Size::Byte };
        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
        let val = self.read_ea(bus, ea, size)?;
        let bit = if is_reg { bit_num & 31 } else { bit_num & 7 };
        let mask = 1u32 << bit;

        if val & mask == 0 {
            self.sr |= crate::SR_Z;
        } else {
            self.sr &= !crate::SR_Z;
        }

        match bit_op {
            0 => {}                                          // BTST
            1 => self.write_ea(bus, ea, size, val ^ mask)?,  // BCHG
            2 => self.write_ea(bus, ea, size, val & !mask)?, // BCLR
            3 => self.write_ea(bus, ea, size, val | mask)?,  // BSET
            _ => unreachable!(),
        }

        let extra: u64 = if is_static { 4 } else { 0 };
        // On a data register the manual gives maxima (marked *): BCHG and BSET take 6 and BCLR 8
        // for bits 0-15, 2 more for bits 16-31 (YACHT, the 68000 cycle table).
        let high: u64 = if bit >= 16 { 2 } else { 0 };
        let base: u64 = match (bit_op, is_reg) {
            (0, true) => 6,
            (0, false) => 4,
            (2, true) => 8 + high,
            (_, true) => 6 + high,
            (_, false) => 8,
        };
        self.add_cycles(base + extra + ea_cyc);
        Ok(false)
    }

    fn exec_movep<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let dn = usize::from((op >> 9) & 7);
        let an = usize::from(op & 7);
        let opmode = (op >> 6) & 3;
        let disp = self.fetch_word(bus)? as i16 as i32 as u32;
        let addr = self.a(an).wrapping_add(disp);

        match opmode {
            0 => {
                // MOVEP.W (d16,An), Dn
                let b0 = u16::from(self.read_byte(bus, addr));
                let b1 = u16::from(self.read_byte(bus, addr.wrapping_add(2)));
                let w = (b0 << 8) | b1;
                self.d[dn] = (self.d[dn] & 0xFFFF_0000) | u32::from(w);
                self.add_cycles(16);
            }
            1 => {
                // MOVEP.L (d16,An), Dn
                let b0 = u32::from(self.read_byte(bus, addr));
                let b1 = u32::from(self.read_byte(bus, addr.wrapping_add(2)));
                let b2 = u32::from(self.read_byte(bus, addr.wrapping_add(4)));
                let b3 = u32::from(self.read_byte(bus, addr.wrapping_add(6)));
                self.d[dn] = (b0 << 24) | (b1 << 16) | (b2 << 8) | b3;
                self.add_cycles(24);
            }
            2 => {
                // MOVEP.W Dn, (d16,An)
                let v = self.d[dn];
                self.write_byte(bus, addr, (v >> 8) as u8);
                self.write_byte(bus, addr.wrapping_add(2), v as u8);
                self.add_cycles(16);
            }
            3 => {
                // MOVEP.L Dn, (d16,An)
                let v = self.d[dn];
                self.write_byte(bus, addr, (v >> 24) as u8);
                self.write_byte(bus, addr.wrapping_add(2), (v >> 16) as u8);
                self.write_byte(bus, addr.wrapping_add(4), (v >> 8) as u8);
                self.write_byte(bus, addr.wrapping_add(6), v as u8);
                self.add_cycles(24);
            }
            _ => unreachable!(),
        }
        Ok(false)
    }

    /// Groups 1, 2, 3: MOVE and MOVEA (const-specialized on `SZ`: 0=Byte, 1=Word, 2=Long).
    fn exec_move<B: Bus, const SZ: u8>(
        &mut self,
        bus: &mut B,
        op: u16,
    ) -> Result<bool, AddressError> {
        let size = match SZ {
            0 => Size::Byte,
            1 => Size::Word,
            _ => Size::Long,
        };
        let src_mode = ((op >> 3) & 7) as u8;
        let src_reg = (op & 7) as u8;
        let dst_mode = ((op >> 6) & 7) as u8;
        let dst_reg = ((op >> 9) & 7) as u8;

        if !is_valid_ea(src_mode, src_reg, size) || !is_alterable_ea(dst_mode, dst_reg, size) {
            return self.illegal(bus);
        }

        let (src_ea, src_cyc) = self.resolve_ea(bus, src_mode, src_reg, size)?;
        let val = self.read_ea(bus, src_ea, size)?;

        if dst_mode == 1 {
            // MOVEA: sign-extend word, no flags modified.
            let v = match size {
                Size::Word => (val as i16) as i32 as u32,
                Size::Long => val,
                Size::Byte => unreachable!(),
            };
            self.set_a(usize::from(dst_reg), v);
            self.add_cycles(4 + src_cyc);
            return Ok(false);
        }

        let (dst_ea, mut dst_cyc) = self.resolve_ea(bus, dst_mode, dst_reg, size)?;
        // Pre-decrement destination on MOVE costs 2 cycles less than source -(An) (Table 8-2).
        if dst_mode == 4 {
            dst_cyc = dst_cyc.saturating_sub(2);
        }
        // MOVE.L writes the high word first, but to -(An) the low one.
        match dst_ea {
            ResolvedEa::Memory(addr) if size == Size::Long && dst_mode != 4 => {
                self.write_long(bus, addr, val)?;
            }
            _ => self.write_ea(bus, dst_ea, size, val)?,
        }
        self.set_nz_clear_vc(val, size);
        self.add_cycles(4 + src_cyc + dst_cyc);
        Ok(false)
    }

    /// Group 4: Miscellaneous instructions.
    fn exec_group_4<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        // CHK.W (bit 8 = 1, bits 7..6 = 10) and LEA (bit 8 = 1, bits 7..6 = 11).
        if op & 0x0100 != 0 {
            let sub = (op >> 6) & 3;
            if sub == 2 {
                // CHK.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let dn = usize::from((op >> 9) & 7);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                let bound = self.read_ea(bus, ea, Size::Word)? as i16;
                let val = self.d[dn] as i16;
                if val < 0 {
                    self.sr |= SR_N;
                    self.add_cycles(ea_cyc);
                    self.take_exception(bus, vector::CHK, 40);
                    return Ok(true);
                } else if val > bound {
                    self.sr &= !SR_N;
                    self.add_cycles(ea_cyc);
                    self.take_exception(bus, vector::CHK, 40);
                    return Ok(true);
                }
                self.add_cycles(10 + ea_cyc);
                return Ok(false);
            } else if sub == 3 {
                // LEA <ea>, An
                let Some((addr, ea_cyc)) = self.resolve_control_ea(bus, mode, reg)? else {
                    return self.illegal(bus);
                };
                let an = usize::from((op >> 9) & 7);
                self.set_a(an, addr);
                self.add_cycles(ea_cyc);
                return Ok(false);
            }
            return self.illegal(bus);
        }

        // Top nibble 4, bit 8 = 0: dispatch by bits 11..9.
        match (op >> 9) & 7 {
            0 => {
                // NEGX (size 0..=2) or MOVE from SR (size 3).
                match (op >> 6) & 3 {
                    3 => {
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        if self.is_68010() && !self.is_supervisor() {
                            return self.privilege_violation(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                        let sr = self.sr;
                        self.write_ea(bus, ea, Size::Word, u32::from(sr))?;
                        let base = if matches!(ea, ResolvedEa::DataReg(_)) { 6 } else { 8 };
                        self.add_cycles(base + ea_cyc);
                        Ok(false)
                    }
                    sz => {
                        let size = decode_size(sz);
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                        let val = self.read_ea(bus, ea, size)?;
                        let res = self.alu_subx(0, val, size);
                        self.write_ea(bus, ea, size, res)?;
                        self.add_cycles(unary_cycles(ea, size) + ea_cyc);
                        Ok(false)
                    }
                }
            }
            1 => {
                // CLR (size 0..=2); size 3 is illegal on MC68000.
                let sz = (op >> 6) & 3;
                if sz == 3 || !is_data_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(sz);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                // MC68000 CLR performs a dummy read of the destination before writing 0.
                if !self.is_68010() {
                    let _ = self.read_ea(bus, ea, size)?;
                }
                self.write_ea(bus, ea, size, 0)?;
                self.set_nz_clear_vc(0, size);
                self.add_cycles(unary_cycles(ea, size) + ea_cyc);
                Ok(false)
            }
            2 => {
                // NEG (size 0..=2) or MOVE to CCR (size 3).
                match (op >> 6) & 3 {
                    3 => {
                        if !is_data_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                        let val = self.read_ea(bus, ea, Size::Word)? as u8;
                        self.set_ccr(val);
                        self.add_cycles(12 + ea_cyc);
                        Ok(false)
                    }
                    sz => {
                        let size = decode_size(sz);
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                        let val = self.read_ea(bus, ea, size)?;
                        let res = self.alu_sub(0, val, size, true);
                        self.write_ea(bus, ea, size, res)?;
                        self.add_cycles(unary_cycles(ea, size) + ea_cyc);
                        Ok(false)
                    }
                }
            }
            3 => {
                // NOT (size 0..=2) or MOVE to SR (size 3, privileged).
                match (op >> 6) & 3 {
                    3 => {
                        if !is_data_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        if !self.is_supervisor() {
                            return self.privilege_violation(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                        let val = self.read_ea(bus, ea, Size::Word)? as u16;
                        self.set_sr(val);
                        self.add_cycles(12 + ea_cyc);
                        Ok(false)
                    }
                    sz => {
                        let size = decode_size(sz);
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                        let val = self.read_ea(bus, ea, size)?;
                        let res = (!val) & size.mask();
                        self.set_nz_clear_vc(res, size);
                        self.write_ea(bus, ea, size, res)?;
                        self.add_cycles(unary_cycles(ea, size) + ea_cyc);
                        Ok(false)
                    }
                }
            }
            4 => {
                // NBCD, SWAP, PEA, EXT, MOVEM (reg-to-mem).
                match (op >> 6) & 3 {
                    0 => {
                        // NBCD <ea>
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Byte)?;
                        let val = self.read_ea(bus, ea, Size::Byte)? as u8;
                        let res = self.alu_sbcd(0, val);
                        self.write_ea(bus, ea, Size::Byte, u32::from(res))?;
                        let base = if matches!(ea, ResolvedEa::DataReg(_)) { 6 } else { 8 };
                        self.add_cycles(base + ea_cyc);
                        Ok(false)
                    }
                    1 => {
                        if mode == 0 {
                            // SWAP Dn
                            let r = usize::from(reg);
                            let v = self.d[r].rotate_right(16);
                            self.d[r] = v;
                            self.set_nz_clear_vc(v, Size::Long);
                            self.add_cycles(4);
                            Ok(false)
                        } else {
                            // PEA <ea>
                            let Some((addr, ea_cyc)) = self.resolve_control_ea(bus, mode, reg)?
                            else {
                                return self.illegal(bus);
                            };
                            self.push_long(bus, addr)?;
                            self.add_cycles(8 + ea_cyc);
                            Ok(false)
                        }
                    }
                    2 => {
                        if mode == 0 {
                            // EXT.W Dn
                            let r = usize::from(reg);
                            let w = (self.d[r] as i8) as i16 as u16;
                            self.d[r] = (self.d[r] & 0xFFFF_0000) | u32::from(w);
                            self.set_nz_clear_vc(u32::from(w), Size::Word);
                            self.add_cycles(4);
                            Ok(false)
                        } else {
                            self.exec_movem_to_mem(bus, mode, reg, Size::Word)
                        }
                    }
                    3 => {
                        if mode == 0 {
                            // EXT.L Dn
                            let r = usize::from(reg);
                            let l = (self.d[r] as i16) as i32 as u32;
                            self.d[r] = l;
                            self.set_nz_clear_vc(l, Size::Long);
                            self.add_cycles(4);
                            Ok(false)
                        } else {
                            self.exec_movem_to_mem(bus, mode, reg, Size::Long)
                        }
                    }
                    _ => unreachable!(),
                }
            }
            5 => {
                // TST (size 0..=2), TAS (size 3, except 0x4AFC = ILLEGAL).
                if op == 0x4AFC {
                    return self.illegal(bus);
                }
                match (op >> 6) & 3 {
                    3 => {
                        // TAS <ea>
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Byte)?;
                        let val = self.read_ea(bus, ea, Size::Byte)?;
                        self.set_nz_clear_vc(val, Size::Byte);
                        self.write_ea(bus, ea, Size::Byte, val | 0x80)?;
                        let base = if matches!(ea, ResolvedEa::DataReg(_)) { 4 } else { 14 };
                        self.add_cycles(base + ea_cyc);
                        Ok(false)
                    }
                    sz => {
                        let size = decode_size(sz);
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                        let val = self.read_ea(bus, ea, size)?;
                        self.set_nz_clear_vc(val, size);
                        self.add_cycles(4 + ea_cyc);
                        Ok(false)
                    }
                }
            }
            6 => {
                // MOVEM (mem-to-reg): bits 7..6 must be 10 (W) or 11 (L).
                match (op >> 6) & 3 {
                    2 => self.exec_movem_from_mem(bus, mode, reg, Size::Word),
                    3 => self.exec_movem_from_mem(bus, mode, reg, Size::Long),
                    _ => self.illegal(bus),
                }
            }
            7 => match (op >> 6) & 3 {
                1 => match (op >> 4) & 3 {
                    0 => {
                        // TRAP #vector
                        let v = (op & 0xF) as u8;
                        self.take_exception(bus, vector::TRAP_BASE + v, 34);
                        self.irq_sample = Some(self.cycles - 6);
                        Ok(true)
                    }
                    1 => {
                        if op & 0x0008 == 0 {
                            // LINK An, #d16
                            let an = usize::from(op & 7);
                            let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                            let old_an = self.a(an);
                            self.push_long(bus, old_an)?;
                            let sp = self.sp();
                            self.set_a(an, sp);
                            self.set_sp(sp.wrapping_add(disp));
                            self.add_cycles(16);
                            Ok(false)
                        } else {
                            // UNLK An
                            let an = usize::from(op & 7);
                            let sp = self.a(an);
                            self.set_sp(sp);
                            let val = self.pop_long(bus)?;
                            self.set_a(an, val);
                            self.add_cycles(12);
                            Ok(false)
                        }
                    }
                    2 => {
                        // MOVE USP (privileged)
                        if !self.is_supervisor() {
                            return self.privilege_violation(bus);
                        }
                        let an = usize::from(op & 7);
                        if op & 0x0008 == 0 {
                            self.usp = self.a(an);
                        } else {
                            let u = self.usp;
                            self.set_a(an, u);
                        }
                        self.add_cycles(4);
                        Ok(false)
                    }
                    3 => match op & 0xF {
                        0 => {
                            // RESET (privileged)
                            if !self.is_supervisor() {
                                return self.privilege_violation(bus);
                            }
                            bus.reset_peripherals(self.cycles);
                            self.add_cycles(132);
                            Ok(false)
                        }
                        1 => {
                            // NOP
                            self.add_cycles(4);
                            Ok(false)
                        }
                        2 => {
                            // STOP #imm (privileged)
                            if !self.is_supervisor() {
                                return self.privilege_violation(bus);
                            }
                            let imm = self.fetch_word(bus)?;
                            self.set_sr(imm);
                            self.stopped = true;
                            self.add_cycles(4);
                            Ok(false)
                        }
                        3 => {
                            // RTE (privileged)
                            if !self.is_supervisor() {
                                return self.privilege_violation(bus);
                            }
                            if self.is_68010() {
                                return self.rte_68010(bus);
                            }
                            let sr = self.pop_word(bus)?;
                            let pc = self.pop_long(bus)?;
                            self.set_sr(sr);
                            self.pc = pc;
                            self.add_cycles(20);
                            Ok(false)
                        }
                        5 => {
                            // RTS
                            self.pc = self.pop_long(bus)?;
                            self.add_cycles(16);
                            Ok(false)
                        }
                        6 => {
                            // TRAPV
                            if self.sr & SR_V != 0 {
                                self.take_exception(bus, vector::TRAPV, 34);
                                Ok(true)
                            } else {
                                self.add_cycles(4);
                                Ok(false)
                            }
                        }
                        7 => {
                            // RTR
                            let ccr = self.pop_word(bus)? as u8;
                            let pc = self.pop_long(bus)?;
                            self.set_ccr(ccr);
                            self.pc = pc;
                            self.add_cycles(20);
                            Ok(false)
                        }
                        _ => self.illegal(bus),
                    },
                    _ => unreachable!(),
                },
                2 => {
                    // JSR <ea>
                    let Some((addr, _)) = self.resolve_control_ea(bus, mode, reg)? else {
                        return self.illegal(bus);
                    };
                    let ret = self.pc;
                    self.push_long(bus, ret)?;
                    self.pc = addr;
                    self.add_cycles(8 + jump_cycles(mode, reg));
                    Ok(false)
                }
                3 => {
                    // JMP <ea>
                    let Some((addr, _)) = self.resolve_control_ea(bus, mode, reg)? else {
                        return self.illegal(bus);
                    };
                    self.pc = addr;
                    self.add_cycles(jump_cycles(mode, reg));
                    Ok(false)
                }
                _ => self.illegal(bus),
            },
            _ => unreachable!(),
        }
    }

    fn exec_movem_to_mem<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> Result<bool, AddressError> {
        let mask = self.fetch_word(bus)?;
        let step = size.bytes();
        let mut count = 0u64;

        if mode == 4 {
            // -(An): mask bit 0 = A7, ..., bit 7 = A0, bit 8 = D7, ..., bit 15 = D0.
            // Snapshot An initial value in case An is itself in the mask (MC68000 rule).
            let an = usize::from(reg);
            let initial_an = self.a(an);
            let mut addr = initial_an;
            for bit in 0..16 {
                if mask & (1u16 << bit) != 0 {
                    addr = addr.wrapping_sub(step);
                    let r = 15 - bit;
                    let val = if r < 8 {
                        self.d[r]
                    } else if r - 8 == an {
                        initial_an
                    } else {
                        self.a(r - 8)
                    };
                    match size {
                        Size::Word => self.write_word(bus, addr, val as u16)?,
                        Size::Long => self.write_long_low_first(bus, addr, val)?,
                        Size::Byte => unreachable!(),
                    }
                    count += 1;
                }
            }
            self.set_a(an, addr);
            self.add_cycles(8 + count * if matches!(size, Size::Long) { 8 } else { 4 });
            Ok(false)
        } else {
            // Control alterable modes only (exclude PC-relative: mode 7 reg 2/3).
            if mode == 7 && reg >= 2 {
                return self.illegal(bus);
            }
            let Some((mut addr, ea_cyc)) = self.resolve_control_ea(bus, mode, reg)? else {
                return self.illegal(bus);
            };
            for bit in 0..16 {
                if mask & (1u16 << bit) != 0 {
                    let val = if bit < 8 { self.d[bit] } else { self.a(bit - 8) };
                    match size {
                        Size::Word => self.write_word(bus, addr, val as u16)?,
                        Size::Long => self.write_long(bus, addr, val)?,
                        Size::Byte => unreachable!(),
                    }
                    addr = addr.wrapping_add(step);
                    count += 1;
                }
            }
            self.add_cycles(4 + ea_cyc + count * if matches!(size, Size::Long) { 8 } else { 4 });
            Ok(false)
        }
    }

    fn exec_movem_from_mem<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> Result<bool, AddressError> {
        let mask = self.fetch_word(bus)?;
        let step = size.bytes();
        let mut count = 0u64;

        let (mut addr, ea_cyc, postinc) = if mode == 3 {
            let an = usize::from(reg);
            (self.a(an), 4, Some(an))
        } else {
            let Some((a, c)) = self.resolve_control_ea(bus, mode, reg)? else {
                return self.illegal(bus);
            };
            (a, c, None)
        };

        let is_program = mode == 7 && (reg == 2 || reg == 3);
        for bit in 0..16 {
            if mask & (1u16 << bit) != 0 {
                let val = match size {
                    Size::Word => {
                        let w = if is_program {
                            self.read_program_word(bus, addr)?
                        } else {
                            self.read_word(bus, addr)?
                        };
                        (w as i16) as i32 as u32
                    }
                    Size::Long => {
                        if is_program {
                            self.read_program_long(bus, addr)?
                        } else {
                            self.read_long(bus, addr)?
                        }
                    }
                    Size::Byte => unreachable!(),
                };
                if bit < 8 {
                    self.d[bit] = val;
                } else {
                    self.set_a(bit - 8, val);
                }
                addr = addr.wrapping_add(step);
                count += 1;
            }
        }
        // On 68000, MOVEM (An)+,<list> always writes back the final incremented An,
        // even when An is included in the register list.
        if let Some(an) = postinc {
            self.set_a(an, addr);
        }
        self.add_cycles(8 + ea_cyc + count * if matches!(size, Size::Long) { 8 } else { 4 });
        Ok(false)
    }

    /// Group 5: ADDQ, SUBQ, Scc, DBcc.
    fn exec_group_5<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;
        let sz = (op >> 6) & 3;

        if sz == 3 {
            let cc = ((op >> 8) & 0xF) as u8;
            if mode == 1 {
                // DBcc Dn, d16
                let dn = usize::from(reg);
                let base_pc = self.pc;
                let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                if self.test_cc(cc) {
                    self.add_cycles(12);
                } else {
                    let count = (self.d[dn] as u16).wrapping_sub(1);
                    self.d[dn] = (self.d[dn] & 0xFFFF_0000) | u32::from(count);
                    if count != 0xFFFF {
                        self.pc = base_pc.wrapping_add(disp);
                        self.add_cycles(10);
                    } else {
                        self.add_cycles(14);
                    }
                }
                return Ok(false);
            }
            // Scc <ea>
            if !is_data_alterable_ea(mode, reg) {
                return self.illegal(bus);
            }
            let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Byte)?;
            let cond = self.test_cc(cc);
            self.write_ea(bus, ea, Size::Byte, if cond { 0xFF } else { 0x00 })?;
            let base = match (matches!(ea, ResolvedEa::DataReg(_)), cond) {
                (true, true) => 6,
                (true, false) => 4,
                (false, _) => 8,
            };
            self.add_cycles(base + ea_cyc);
            return Ok(false);
        }

        // ADDQ / SUBQ
        let size = decode_size(sz);
        if !is_alterable_ea(mode, reg, size) {
            return self.illegal(bus);
        }
        let mut imm = u32::from((op >> 9) & 7);
        if imm == 0 {
            imm = 8;
        }
        let is_sub = (op & 0x0100) != 0;

        if mode == 1 {
            // ADDQ/SUBQ on An: always 32-bit, no flags modified.
            let an = usize::from(reg);
            let cur = self.a(an);
            let next = if is_sub { cur.wrapping_sub(imm) } else { cur.wrapping_add(imm) };
            self.set_a(an, next);
            self.add_cycles(8);
            return Ok(false);
        }

        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
        let dst = self.read_ea(bus, ea, size)?;
        let res =
            if is_sub { self.alu_sub(dst, imm, size, true) } else { self.alu_add(dst, imm, size) };
        self.write_ea(bus, ea, size, res)?;
        let base = match (matches!(ea, ResolvedEa::DataReg(_)), size) {
            (true, Size::Long) => 8,
            (true, _) => 4,
            (false, Size::Long) => 12,
            (false, _) => 8,
        };
        self.add_cycles(base + ea_cyc);
        Ok(false)
    }

    /// Group 6: Bcc, BRA, BSR.
    fn exec_group_6<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let cc = ((op >> 8) & 0xF) as u8;
        let disp8 = (op & 0xFF) as i8;
        let base_pc = self.pc;
        let (disp, is_word) = if disp8 == 0 {
            (self.fetch_word(bus)? as i16 as i32 as u32, true)
        } else {
            (disp8 as i32 as u32, false)
        };

        if cc == 1 {
            // BSR
            let ret = self.pc;
            self.push_long(bus, ret)?;
            self.pc = base_pc.wrapping_add(disp);
            self.add_cycles(18);
            return Ok(false);
        }

        let taken = cc == 0 || self.test_cc(cc);
        if taken {
            self.pc = base_pc.wrapping_add(disp);
            self.add_cycles(10);
        } else {
            self.add_cycles(if is_word { 12 } else { 8 });
        }
        Ok(false)
    }

    /// Group 7: MOVEQ.
    fn exec_group_7<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        if op & 0x0100 != 0 {
            return self.illegal(bus);
        }
        let dn = usize::from((op >> 9) & 7);
        let val = (op as i8) as i32 as u32;
        self.d[dn] = val;
        self.set_nz_clear_vc(val, Size::Long);
        self.add_cycles(4);
        Ok(false)
    }

    /// Group 8: OR, DIVU, DIVS, SBCD.
    fn exec_group_8<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let dn = usize::from((op >> 9) & 7);
        let opmode = (op >> 6) & 7;
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        match opmode {
            3 => {
                // DIVU.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                let divisor = self.read_ea(bus, ea, Size::Word)? as u16;
                self.irq_sample = Some(self.cycles + div_latch(mode, reg, ea_cyc));
                match self.alu_divu(self.d[dn], divisor) {
                    Some((res, cyc)) => {
                        let cyc = if self.is_68010() { 108 } else { cyc };
                        self.d[dn] = res;
                        self.add_cycles(cyc + ea_cyc);
                        Ok(false)
                    }
                    None => {
                        self.add_cycles(ea_cyc);
                        self.take_exception(bus, vector::ZERO_DIVIDE, 38);
                        Ok(true)
                    }
                }
            }
            7 => {
                // DIVS.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                let divisor = self.read_ea(bus, ea, Size::Word)? as u16;
                self.irq_sample = Some(self.cycles + div_latch(mode, reg, ea_cyc));
                match self.alu_divs(self.d[dn], divisor) {
                    Some((res, cyc)) => {
                        let cyc = if self.is_68010() { 122 } else { cyc };
                        self.d[dn] = res;
                        self.add_cycles(cyc + ea_cyc);
                        Ok(false)
                    }
                    None => {
                        self.add_cycles(ea_cyc);
                        self.take_exception(bus, vector::ZERO_DIVIDE, 38);
                        Ok(true)
                    }
                }
            }
            4 if mode <= 1 => {
                // SBCD Dy, Dx or SBCD -(Ay), -(Ax)
                let rx = dn;
                let ry = usize::from(reg);
                if mode == 0 {
                    let res = self.alu_sbcd(self.d[rx] as u8, self.d[ry] as u8);
                    self.d[rx] = (self.d[rx] & 0xFFFF_FF00) | u32::from(res);
                    self.add_cycles(6);
                } else {
                    let (src_ea, _) = self.resolve_ea(bus, 4, reg, Size::Byte)?;
                    let src = self.read_ea(bus, src_ea, Size::Byte)? as u8;
                    let (dst_ea, _) = self.resolve_ea(bus, 4, rx as u8, Size::Byte)?;
                    let dst = self.read_ea(bus, dst_ea, Size::Byte)? as u8;
                    let res = self.alu_sbcd(dst, src);
                    self.write_ea(bus, dst_ea, Size::Byte, u32::from(res))?;
                    self.add_cycles(18);
                }
                Ok(false)
            }
            0..=2 => {
                // OR <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let src = self.read_ea(bus, ea, size)?;
                let res = (self.d[dn] | src) & size.mask();
                self.d[dn] = (self.d[dn] & !size.mask()) | res;
                self.set_nz_clear_vc(res, size);
                let base = if matches!(size, Size::Long) && (mode == 0 || (mode == 7 && reg == 4)) {
                    8
                } else if matches!(size, Size::Long) {
                    6
                } else {
                    4
                };
                self.add_cycles(base + ea_cyc);
                Ok(false)
            }
            4..=6 => {
                // OR Dn, <ea>
                if !is_memory_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode - 4);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let dst = self.read_ea(bus, ea, size)?;
                let res = (dst | self.d[dn]) & size.mask();
                self.write_ea(bus, ea, size, res)?;
                self.set_nz_clear_vc(res, size);
                self.add_cycles(if matches!(size, Size::Long) { 12 } else { 8 } + ea_cyc);
                Ok(false)
            }
            _ => unreachable!(),
        }
    }

    /// Groups 9 (SUB/SUBA/SUBX) and D (ADD/ADDA/ADDX).
    fn exec_group_9_d<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        is_add: bool,
    ) -> Result<bool, AddressError> {
        let rx = usize::from((op >> 9) & 7);
        let opmode = (op >> 6) & 7;
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        match opmode {
            3 | 7 => {
                // ADDA / SUBA
                let size = if opmode == 3 { Size::Word } else { Size::Long };
                if !is_valid_ea(mode, reg, size) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let raw = self.read_ea(bus, ea, size)?;
                let src = match size {
                    Size::Word => (raw as i16) as i32 as u32,
                    Size::Long => raw,
                    Size::Byte => unreachable!(),
                };
                let cur = self.a(rx);
                let next = if is_add { cur.wrapping_add(src) } else { cur.wrapping_sub(src) };
                self.set_a(rx, next);
                let base = if matches!(size, Size::Word)
                    || mode == 0
                    || mode == 1
                    || (mode == 7 && reg == 4)
                {
                    8
                } else {
                    6
                };
                self.add_cycles(base + ea_cyc);
                Ok(false)
            }
            4..=6 if mode <= 1 => {
                // ADDX / SUBX
                let size = decode_size(opmode - 4);
                let ry = usize::from(reg);
                if mode == 0 {
                    let res = if is_add {
                        self.alu_addx(self.d[rx], self.d[ry], size)
                    } else {
                        self.alu_subx(self.d[rx], self.d[ry], size)
                    };
                    self.d[rx] = (self.d[rx] & !size.mask()) | (res & size.mask());
                    self.add_cycles(if matches!(size, Size::Long) { 8 } else { 4 });
                } else {
                    let (src_ea, _) = self.resolve_ea(bus, 4, reg, size)?;
                    let src = self.read_ea(bus, src_ea, size)?;
                    let (dst_ea, _) = self.resolve_ea(bus, 4, rx as u8, size)?;
                    let dst = self.read_ea(bus, dst_ea, size)?;
                    let res = if is_add {
                        self.alu_addx(dst, src, size)
                    } else {
                        self.alu_subx(dst, src, size)
                    };
                    self.write_ea(bus, dst_ea, size, res)?;
                    self.add_cycles(if matches!(size, Size::Long) { 30 } else { 18 });
                }
                Ok(false)
            }
            0..=2 => {
                // ADD / SUB <ea>, Dn
                let size = decode_size(opmode);
                if !is_valid_ea(mode, reg, size) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let src = self.read_ea(bus, ea, size)?;
                let res = if is_add {
                    self.alu_add(self.d[rx], src, size)
                } else {
                    self.alu_sub(self.d[rx], src, size, true)
                };
                self.d[rx] = (self.d[rx] & !size.mask()) | (res & size.mask());
                let base = if matches!(size, Size::Long) && (mode <= 1 || (mode == 7 && reg == 4)) {
                    8
                } else if matches!(size, Size::Long) {
                    6
                } else {
                    4
                };
                self.add_cycles(base + ea_cyc);
                Ok(false)
            }
            4..=6 => {
                // ADD / SUB Dn, <ea>
                let size = decode_size(opmode - 4);
                if !is_memory_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let dst = self.read_ea(bus, ea, size)?;
                let res = if is_add {
                    self.alu_add(dst, self.d[rx], size)
                } else {
                    self.alu_sub(dst, self.d[rx], size, true)
                };
                self.write_ea(bus, ea, size, res)?;
                self.add_cycles(if matches!(size, Size::Long) { 12 } else { 8 } + ea_cyc);
                Ok(false)
            }
            _ => unreachable!(),
        }
    }

    /// Group B: CMP, CMPA, EOR, CMPM.
    fn exec_group_b<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let rx = usize::from((op >> 9) & 7);
        let opmode = (op >> 6) & 7;
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        match opmode {
            0..=2 => {
                // CMP <ea>, Dn
                let size = decode_size(opmode);
                if !is_valid_ea(mode, reg, size) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let src = self.read_ea(bus, ea, size)?;
                let _ = self.alu_sub(self.d[rx], src, size, false);
                self.add_cycles(if matches!(size, Size::Long) { 6 } else { 4 } + ea_cyc);
                Ok(false)
            }
            3 | 7 => {
                // CMPA <ea>, An
                let size = if opmode == 3 { Size::Word } else { Size::Long };
                if !is_valid_ea(mode, reg, size) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let raw = self.read_ea(bus, ea, size)?;
                let src = match size {
                    Size::Word => (raw as i16) as i32 as u32,
                    Size::Long => raw,
                    Size::Byte => unreachable!(),
                };
                let _ = self.alu_sub(self.a(rx), src, Size::Long, false);
                self.add_cycles(6 + ea_cyc);
                Ok(false)
            }
            4..=6 if mode == 1 => {
                // CMPM (Ay)+, (Ax)+
                let size = decode_size(opmode - 4);
                let (src_ea, _) = self.resolve_ea(bus, 3, reg, size)?;
                let src = self.read_ea(bus, src_ea, size)?;
                let (dst_ea, _) = self.resolve_ea(bus, 3, rx as u8, size)?;
                let dst = self.read_ea(bus, dst_ea, size)?;
                let _ = self.alu_sub(dst, src, size, false);
                self.add_cycles(if matches!(size, Size::Long) { 20 } else { 12 });
                Ok(false)
            }
            4..=6 => {
                // EOR Dn, <ea>
                let size = decode_size(opmode - 4);
                if !is_data_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let dst = self.read_ea(bus, ea, size)?;
                let res = (dst ^ self.d[rx]) & size.mask();
                self.write_ea(bus, ea, size, res)?;
                self.set_nz_clear_vc(res, size);
                let base = match (matches!(ea, ResolvedEa::DataReg(_)), size) {
                    (true, Size::Long) => 8,
                    (true, _) => 4,
                    (false, Size::Long) => 12,
                    (false, _) => 8,
                };
                self.add_cycles(base + ea_cyc);
                Ok(false)
            }
            _ => unreachable!(),
        }
    }

    /// Group C: AND, MULU, MULS, ABCD, EXG.
    fn exec_group_c<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let rx = usize::from((op >> 9) & 7);
        let opmode = (op >> 6) & 7;
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        match opmode {
            3 => {
                // MULU.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                let src = self.read_ea(bus, ea, Size::Word)? as u16;
                self.irq_sample = Some(self.cycles + ea_cyc + 4);
                let dst = self.d[rx] as u16;
                let res = u32::from(dst) * u32::from(src);
                self.d[rx] = res;
                self.set_nz_clear_vc(res, Size::Long);
                // MC68000 MULU: 38 + 2 * popcount(src) cycles.
                let cyc = if self.is_68010() { 40 } else { 38 + 2 * u64::from(src.count_ones()) };
                self.add_cycles(cyc + ea_cyc);
                Ok(false)
            }
            7 => {
                // MULS.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                let src = self.read_ea(bus, ea, Size::Word)? as u16;
                self.irq_sample = Some(self.cycles + ea_cyc + 4);
                let dst = self.d[rx] as i16;
                let res = (i32::from(dst) * i32::from(src as i16)) as u32;
                self.d[rx] = res;
                self.set_nz_clear_vc(res, Size::Long);
                // MC68000 MULS: 38 + 2n cycles, n the 01 and 10 patterns in the 17 bits of the
                // source with a zero after its lowest bit.
                let transitions = (src ^ (src << 1)).count_ones();
                let cyc = if self.is_68010() { 42 } else { 38 + 2 * u64::from(transitions) };
                self.add_cycles(cyc + ea_cyc);
                Ok(false)
            }
            4 if mode <= 1 => {
                // ABCD Dy, Dx or ABCD -(Ay), -(Ax)
                let ry = usize::from(reg);
                if mode == 0 {
                    let res = self.alu_abcd(self.d[rx] as u8, self.d[ry] as u8);
                    self.d[rx] = (self.d[rx] & 0xFFFF_FF00) | u32::from(res);
                    self.add_cycles(6);
                } else {
                    let (src_ea, _) = self.resolve_ea(bus, 4, reg, Size::Byte)?;
                    let src = self.read_ea(bus, src_ea, Size::Byte)? as u8;
                    let (dst_ea, _) = self.resolve_ea(bus, 4, rx as u8, Size::Byte)?;
                    let dst = self.read_ea(bus, dst_ea, Size::Byte)? as u8;
                    let res = self.alu_abcd(dst, src);
                    self.write_ea(bus, dst_ea, Size::Byte, u32::from(res))?;
                    self.add_cycles(18);
                }
                Ok(false)
            }
            5 if mode == 0 => {
                // EXG Dx, Dy
                let ry = usize::from(reg);
                self.d.swap(rx, ry);
                self.add_cycles(6);
                Ok(false)
            }
            5 if mode == 1 => {
                // EXG Ax, Ay
                let ry = usize::from(reg);
                let vx = self.a(rx);
                let vy = self.a(ry);
                self.set_a(rx, vy);
                self.set_a(ry, vx);
                self.add_cycles(6);
                Ok(false)
            }
            6 if mode == 1 => {
                // EXG Dx, Ay
                let ry = usize::from(reg);
                let vx = self.d[rx];
                let vy = self.a(ry);
                self.d[rx] = vy;
                self.set_a(ry, vx);
                self.add_cycles(6);
                Ok(false)
            }
            0..=2 => {
                // AND <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let src = self.read_ea(bus, ea, size)?;
                let res = (self.d[rx] & src) & size.mask();
                self.d[rx] = (self.d[rx] & !size.mask()) | res;
                self.set_nz_clear_vc(res, size);
                let base = if matches!(size, Size::Long) && (mode == 0 || (mode == 7 && reg == 4)) {
                    8
                } else if matches!(size, Size::Long) {
                    6
                } else {
                    4
                };
                self.add_cycles(base + ea_cyc);
                Ok(false)
            }
            4..=6 => {
                // AND Dn, <ea>
                if !is_memory_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode - 4);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                let dst = self.read_ea(bus, ea, size)?;
                let res = (dst & self.d[rx]) & size.mask();
                self.write_ea(bus, ea, size, res)?;
                self.set_nz_clear_vc(res, size);
                self.add_cycles(if matches!(size, Size::Long) { 12 } else { 8 } + ea_cyc);
                Ok(false)
            }
            _ => unreachable!(),
        }
    }

    /// Group E: Shift and Rotate instructions (register and memory forms).
    fn exec_group_e<B: Bus>(&mut self, bus: &mut B, op: u16) -> Result<bool, AddressError> {
        let sz = (op >> 6) & 3;
        let is_left = (op & 0x0100) != 0;

        if sz == 3 {
            // Memory shift/rotate (word, count = 1).
            if op & 0x0800 != 0 {
                return self.illegal(bus);
            }
            let mode = ((op >> 3) & 7) as u8;
            let reg = (op & 7) as u8;
            if !is_memory_alterable_ea(mode, reg) {
                return self.illegal(bus);
            }
            let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
            let val = self.read_ea(bus, ea, Size::Word)?;
            let kind = (op >> 9) & 3;
            let res = self.apply_shift(kind, is_left, val, 1, Size::Word);
            self.write_ea(bus, ea, Size::Word, res)?;
            self.add_cycles(8 + ea_cyc);
            return Ok(false);
        }

        // Register shift/rotate.
        let size = decode_size(sz);
        let kind = (op >> 3) & 3;
        let reg = usize::from(op & 7);
        let count_field = (op >> 9) & 7;
        let count = if op & 0x0020 != 0 {
            self.d[usize::from(count_field)] & 63
        } else if count_field == 0 {
            8
        } else {
            u32::from(count_field)
        };

        let val = self.d[reg];
        let res = self.apply_shift(kind, is_left, val, count, size);
        self.d[reg] = (self.d[reg] & !size.mask()) | (res & size.mask());
        let base = if matches!(size, Size::Long) { 8 } else { 6 };
        self.add_cycles(base + 2 * u64::from(count));
        Ok(false)
    }

    fn apply_shift(&mut self, kind: u16, is_left: bool, val: u32, count: u32, size: Size) -> u32 {
        match (kind, is_left) {
            (0, true) => self.alu_asl(val, count, size),
            (0, false) => self.alu_asr(val, count, size),
            (1, true) => self.alu_lsl(val, count, size),
            (1, false) => self.alu_lsr(val, count, size),
            (2, true) => self.alu_roxl(val, count, size),
            (2, false) => self.alu_roxr(val, count, size),
            (3, true) => self.alu_rol(val, count, size),
            (3, false) => self.alu_ror(val, count, size),
            _ => unreachable!(),
        }
    }
}

#[inline(always)]
fn decode_size(bits: u16) -> Size {
    match bits & 3 {
        0 => Size::Byte,
        1 => Size::Word,
        2 => Size::Long,
        _ => unreachable!(),
    }
}

#[inline(always)]
fn unary_cycles(ea: ResolvedEa, size: Size) -> u64 {
    match (matches!(ea, ResolvedEa::DataReg(_)), size) {
        (true, Size::Long) => 6,
        (true, _) => 4,
        (false, Size::Long) => 12,
        (false, _) => 8,
    }
}

/// `JMP`'s cycles for control addressing mode `mode`/`reg` (M68000 User's Manual, JMP/JSR
/// timing table): (An) 8; (d16,An), (xxx).W and (d16,PC) 10; (xxx).L 12; (d8,An,Xn) and
/// (d8,PC,Xn) 14. `JSR` takes 8 more.
const fn jump_cycles(mode: u8, reg: u8) -> u64 {
    match (mode & 7, reg & 7) {
        (2, _) => 8,
        (6, _) | (7, 3) => 14,
        (7, 1) => 12,
        _ => 10,
    }
}

/// Cycles from the start of DIVU or DIVS to where it latches the interrupt level: the end of its
/// last bus cycle, or of the one before when the divisor is an immediate.
#[inline(always)]
const fn div_latch(mode: u8, reg: u8, ea_cycles: u64) -> u64 {
    if mode == 7 && reg == 4 { ea_cycles } else { ea_cycles + 4 }
}
