//! Motorola MC68020 instruction decoder and executor (groups `0x0..=0xF`).
//!
//! Covers the full M68000 base ISA plus all MC68020 / MC68EC020 instructions,
//! following the *M68000 Family Programmer's Reference Manual* (M68000PM/AD)
//! and *MC68020 32-Bit Microprocessor User's Manual* (MC68020UM/AD).

use crate::ea::{
    ResolvedEa, is_alterable_ea, is_control_ea, is_data_alterable_ea, is_data_ea,
    is_memory_alterable_ea, is_valid_ea,
};
use crate::{Bus, CACR_VALID_MASK, Cpu, ExecOutcome, SR_C, SR_N, SR_V, SR_Z, Size, vector};

impl Cpu {
    /// Execute a single fetched 16-bit opcode `op`.
    pub(crate) fn execute_opcode<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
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
                self.pc = self.instr_pc;
                self.take_format0_exception(bus, vector::LINE_1010, 26);
                ExecOutcome::Exception
            }
            0xB => self.exec_group_b(bus, op),
            0xC => self.exec_group_c(bus, op),
            0xD => self.exec_group_9_d(bus, op, true),
            0xE => self.exec_group_e(bus, op),
            0xF => {
                self.pc = self.instr_pc;
                self.take_format0_exception(bus, vector::LINE_1111, 26);
                ExecOutcome::Exception
            }
            _ => unreachable!(),
        }
    }

    #[cold]
    pub(crate) fn illegal<B: Bus>(&mut self, bus: &mut B) -> ExecOutcome {
        self.pc = self.instr_pc;
        self.take_format0_exception(bus, vector::ILLEGAL_INSTRUCTION, 26);
        ExecOutcome::Exception
    }

    #[cold]
    fn privilege_violation<B: Bus>(&mut self, bus: &mut B) -> ExecOutcome {
        self.pc = self.instr_pc;
        self.take_format0_exception(bus, vector::PRIVILEGE_VIOLATION, 26);
        ExecOutcome::Exception
    }

    /// Group 0: Bit ops, MOVEP, Immediate ops, CHK2/CMP2, CAS/CAS2, MOVES, CALLM/RTM.
    fn exec_group_0<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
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
            if bit_op == 0 {
                if !is_data_ea(mode, reg) || (mode == 7 && reg == 4) {
                    return self.illegal(bus);
                }
            } else if !is_data_alterable_ea(mode, reg) {
                return self.illegal(bus);
            }
            let bit_num = u32::from(self.fetch_word(bus) & 0xFF);
            return self.exec_bit_op(bus, bit_op, mode, reg, bit_num, true);
        }

        let kind = (op >> 9) & 7;
        let sz = (op >> 6) & 3;

        // MC68020 Group 0 extensions when bits 7..6 == 11 (sz == 3).
        if sz == 3 {
            return match kind {
                0 => self.exec_chk2_cmp2(bus, mode, reg, Size::Byte),
                1 => self.exec_chk2_cmp2(bus, mode, reg, Size::Word),
                2 => self.exec_chk2_cmp2(bus, mode, reg, Size::Long),
                // CALLM / RTM: rarely used module call/return; trap cleanly as illegal.
                3 => self.illegal(bus),
                5 => self.exec_cas(bus, mode, reg, Size::Byte),
                6 if mode == 7 && reg == 4 => self.exec_cas2(bus, Size::Word),
                6 => self.exec_cas(bus, mode, reg, Size::Word),
                7 if mode == 7 && reg == 4 => self.exec_cas2(bus, Size::Long),
                7 => self.exec_cas(bus, mode, reg, Size::Long),
                _ => self.illegal(bus),
            };
        }

        // MOVES (0x0E00..=0x0EBF, privileged).
        if kind == 7 {
            return self.exec_moves(bus, mode, reg, decode_size(sz));
        }

        // Immediate to CCR / SR (ORI, ANDI, EORI).
        if mode == 7 && reg == 4 {
            if matches!(kind, 0 | 1 | 5) && sz <= 1 {
                if sz == 1 && !self.is_supervisor() {
                    return self.privilege_violation(bus);
                }
                let imm = self.fetch_word(bus);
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
                self.add_cycles(12);
                return ExecOutcome::Normal;
            }
            return self.illegal(bus);
        }

        // ORI (0), ANDI (1), SUBI (2), ADDI (3), EORI (5), CMPI (6).
        let size = decode_size(sz);
        if !matches!(kind, 0 | 1 | 2 | 3 | 5 | 6) {
            return self.illegal(bus);
        }
        // On MC68020, CMPI permits PC-relative addressing modes as well as data alterable.
        if kind == 6 {
            if !is_data_ea(mode, reg) || (mode == 7 && reg == 4) {
                return self.illegal(bus);
            }
        } else if !is_data_alterable_ea(mode, reg) {
            return self.illegal(bus);
        }

        let imm = match size {
            Size::Byte => u32::from(self.fetch_word(bus) & 0x00FF),
            Size::Word => u32::from(self.fetch_word(bus)),
            Size::Long => self.fetch_long(bus),
        };
        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
        let dst = self.read_ea(bus, ea, size);
        let is_reg = matches!(ea, ResolvedEa::DataReg(_));

        match kind {
            0 => {
                let res = (dst | imm) & size.mask();
                self.set_nz_clear_vc(res, size);
                self.write_ea(bus, ea, size, res);
            }
            1 => {
                let res = (dst & imm) & size.mask();
                self.set_nz_clear_vc(res, size);
                self.write_ea(bus, ea, size, res);
            }
            2 => {
                let res = self.alu_sub(dst, imm, size, true);
                self.write_ea(bus, ea, size, res);
            }
            3 => {
                let res = self.alu_add(dst, imm, size);
                self.write_ea(bus, ea, size, res);
            }
            5 => {
                let res = (dst ^ imm) & size.mask();
                self.set_nz_clear_vc(res, size);
                self.write_ea(bus, ea, size, res);
            }
            6 => {
                let _ = self.alu_sub(dst, imm, size, false);
            }
            _ => unreachable!(),
        }

        let base_cyc: u64 = if is_reg { 4 } else { 8 };
        self.add_cycles(base_cyc + ea_cyc);
        ExecOutcome::Normal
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
    ) -> ExecOutcome {
        if bit_op == 0 {
            if !is_data_ea(mode, reg) {
                return self.illegal(bus);
            }
        } else if !is_data_alterable_ea(mode, reg) {
            return self.illegal(bus);
        }

        let is_reg = mode == 0;
        let size = if is_reg { Size::Long } else { Size::Byte };
        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
        let val = self.read_ea(bus, ea, size);
        let bit = if is_reg { bit_num & 31 } else { bit_num & 7 };
        let mask = 1u32 << bit;

        if val & mask == 0 {
            self.sr |= SR_Z;
        } else {
            self.sr &= !SR_Z;
        }

        match bit_op {
            0 => {}
            1 => self.write_ea(bus, ea, size, val ^ mask),
            2 => self.write_ea(bus, ea, size, val & !mask),
            3 => self.write_ea(bus, ea, size, val | mask),
            _ => unreachable!(),
        }

        let base = if is_reg { 4 } else { 6 } + if is_static { 2 } else { 0 };
        self.add_cycles(base + ea_cyc);
        ExecOutcome::Normal
    }

    fn exec_movep<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        let dn = usize::from((op >> 9) & 7);
        let an = usize::from(op & 7);
        let opmode = (op >> 6) & 3;
        let disp = self.fetch_word(bus) as i16 as i32 as u32;
        let addr = self.a(an).wrapping_add(disp);

        match opmode {
            0 => {
                let b0 = u16::from(self.read_u8(bus, addr));
                let b1 = u16::from(self.read_u8(bus, addr.wrapping_add(2)));
                let w = (b0 << 8) | b1;
                self.d[dn] = (self.d[dn] & 0xFFFF_0000) | u32::from(w);
                self.add_cycles(12);
            }
            1 => {
                let b0 = u32::from(self.read_u8(bus, addr));
                let b1 = u32::from(self.read_u8(bus, addr.wrapping_add(2)));
                let b2 = u32::from(self.read_u8(bus, addr.wrapping_add(4)));
                let b3 = u32::from(self.read_u8(bus, addr.wrapping_add(6)));
                self.d[dn] = (b0 << 24) | (b1 << 16) | (b2 << 8) | b3;
                self.add_cycles(18);
            }
            2 => {
                let v = self.d[dn];
                self.write_u8(bus, addr, (v >> 8) as u8);
                self.write_u8(bus, addr.wrapping_add(2), v as u8);
                self.add_cycles(12);
            }
            3 => {
                let v = self.d[dn];
                self.write_u8(bus, addr, (v >> 24) as u8);
                self.write_u8(bus, addr.wrapping_add(2), (v >> 16) as u8);
                self.write_u8(bus, addr.wrapping_add(4), (v >> 8) as u8);
                self.write_u8(bus, addr.wrapping_add(6), v as u8);
                self.add_cycles(18);
            }
            _ => unreachable!(),
        }
        ExecOutcome::Normal
    }

    /// `CHK2` / `CMP2 <ea>, Rn`.
    fn exec_chk2_cmp2<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> ExecOutcome {
        if !is_control_ea(mode, reg) {
            return self.illegal(bus);
        }
        let ext = self.fetch_word(bus);
        let Some((addr, is_prog, ea_cyc)) = self.resolve_control_ea(bus, mode, reg) else {
            return self.illegal(bus);
        };
        let is_addr_reg = (ext & 0x8000) != 0;
        let rn = usize::from((ext >> 12) & 7);
        let is_chk = (ext & 0x0800) != 0;

        let read_bound = |cpu: &mut Self, bus: &mut B, a: u32| -> u32 {
            match (size, is_prog) {
                (Size::Byte, false) => u32::from(cpu.read_u8(bus, a)),
                (Size::Word, false) => u32::from(cpu.read_u16(bus, a)),
                (Size::Long, false) => cpu.read_u32(bus, a),
                (Size::Byte, true) => u32::from(cpu.read_program_u8(bus, a)),
                (Size::Word, true) => u32::from(cpu.read_program_u16(bus, a)),
                (Size::Long, true) => cpu.read_program_u32(bus, a),
            }
        };

        let raw_lo = read_bound(self, bus, addr);
        let raw_hi = read_bound(self, bus, addr.wrapping_add(size.bytes()));

        // Address register comparisons sign-extend byte/word bounds to 32 bits.
        let (val, lo, hi, cmp_mask) = if is_addr_reg {
            let sign_ext = |v: u32| match size {
                Size::Byte => (v as i8) as i32 as u32,
                Size::Word => (v as i16) as i32 as u32,
                Size::Long => v,
            };
            (self.a(rn), sign_ext(raw_lo), sign_ext(raw_hi), 0xFFFF_FFFFu32)
        } else {
            let m = size.mask();
            (self.d[rn] & m, raw_lo & m, raw_hi & m, m)
        };

        let on_bound = val == lo || val == hi;
        let in_bounds = (val.wrapping_sub(lo) & cmp_mask) <= (hi.wrapping_sub(lo) & cmp_mask);

        self.sr &= !(SR_Z | SR_C);
        if on_bound {
            self.sr |= SR_Z;
        }
        if !in_bounds {
            self.sr |= SR_C;
        }

        if is_chk && !in_bounds {
            self.add_cycles(ea_cyc);
            self.take_format2_exception(bus, vector::CHK, self.instr_pc, 28);
            return ExecOutcome::Exception;
        }

        self.add_cycles(16 + ea_cyc);
        ExecOutcome::Normal
    }

    /// `CAS Dc, Du, <ea>`.
    fn exec_cas<B: Bus>(&mut self, bus: &mut B, mode: u8, reg: u8, size: Size) -> ExecOutcome {
        if !is_memory_alterable_ea(mode, reg) {
            return self.illegal(bus);
        }
        let ext = self.fetch_word(bus);
        let dc = usize::from(ext & 7);
        let du = usize::from((ext >> 6) & 7);
        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
        let dest = self.read_ea(bus, ea, size);
        let _ = self.alu_sub(dest, self.d[dc], size, false);
        if self.sr & SR_Z != 0 {
            let update = self.d[du];
            self.write_ea(bus, ea, size, update);
        } else {
            let m = size.mask();
            self.d[dc] = (self.d[dc] & !m) | (dest & m);
        }
        self.add_cycles(14 + ea_cyc);
        ExecOutcome::Normal
    }

    /// `CAS2 Dc1:Dc2, Du1:Du2, (Rn1):(Rn2)`.
    fn exec_cas2<B: Bus>(&mut self, bus: &mut B, size: Size) -> ExecOutcome {
        let ext1 = self.fetch_word(bus);
        let ext2 = self.fetch_word(bus);

        let r1 = usize::from((ext1 >> 12) & 7);
        let addr1 = if ext1 & 0x8000 != 0 { self.a(r1) } else { self.d[r1] };
        let du1 = usize::from((ext1 >> 6) & 7);
        let dc1 = usize::from(ext1 & 7);

        let r2 = usize::from((ext2 >> 12) & 7);
        let addr2 = if ext2 & 0x8000 != 0 { self.a(r2) } else { self.d[r2] };
        let du2 = usize::from((ext2 >> 6) & 7);
        let dc2 = usize::from(ext2 & 7);

        let (v1, v2) = match size {
            Size::Word => {
                (u32::from(self.read_u16(bus, addr1)), u32::from(self.read_u16(bus, addr2)))
            }
            Size::Long => (self.read_u32(bus, addr1), self.read_u32(bus, addr2)),
            Size::Byte => unreachable!(),
        };

        let _ = self.alu_sub(v1, self.d[dc1], size, false);
        let mut matched = (self.sr & SR_Z) != 0;
        if matched {
            let _ = self.alu_sub(v2, self.d[dc2], size, false);
            matched = (self.sr & SR_Z) != 0;
        }

        if matched {
            let u1 = self.d[du1];
            let u2 = self.d[du2];
            match size {
                Size::Word => {
                    self.write_u16(bus, addr1, u1 as u16);
                    self.write_u16(bus, addr2, u2 as u16);
                }
                Size::Long => {
                    self.write_u32(bus, addr1, u1);
                    self.write_u32(bus, addr2, u2);
                }
                Size::Byte => unreachable!(),
            }
        } else {
            let m = size.mask();
            self.d[dc1] = (self.d[dc1] & !m) | (v1 & m);
            self.d[dc2] = (self.d[dc2] & !m) | (v2 & m);
        }

        self.add_cycles(26);
        ExecOutcome::Normal
    }

    /// `MOVES` (Move Address Space, privileged).
    fn exec_moves<B: Bus>(&mut self, bus: &mut B, mode: u8, reg: u8, size: Size) -> ExecOutcome {
        if !is_memory_alterable_ea(mode, reg) {
            return self.illegal(bus);
        }
        if !self.is_supervisor() {
            return self.privilege_violation(bus);
        }
        let ext = self.fetch_word(bus);
        let is_addr_reg = (ext & 0x8000) != 0;
        let rn = usize::from((ext >> 12) & 7);
        let to_mem = (ext & 0x0800) != 0;

        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
        let ResolvedEa::Memory(addr) = ea else {
            return self.illegal(bus);
        };

        if to_mem {
            let fc = self.dfc;
            let val = if is_addr_reg { self.a(rn) } else { self.d[rn] };
            self.write_space(bus, fc, addr, size, val);
        } else {
            let fc = self.sfc;
            let val = self.read_space(bus, fc, addr, size);
            if is_addr_reg {
                let v = match size {
                    Size::Byte => (val as i8) as i32 as u32,
                    Size::Word => (val as i16) as i32 as u32,
                    Size::Long => val,
                };
                self.set_a(rn, v);
            } else {
                let m = size.mask();
                self.d[rn] = (self.d[rn] & !m) | (val & m);
            }
        }

        self.add_cycles(8 + ea_cyc);
        ExecOutcome::Normal
    }

    /// Groups 1, 2, 3: MOVE and MOVEA (const-specialized on `SZ`: 0=Byte, 1=Word, 2=Long).
    fn exec_move<B: Bus, const SZ: u8>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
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

        let (src_ea, src_cyc) = self.resolve_ea(bus, src_mode, src_reg, size);
        let val = self.read_ea(bus, src_ea, size);

        if dst_mode == 1 {
            let v = match size {
                Size::Word => (val as i16) as i32 as u32,
                Size::Long => val,
                Size::Byte => unreachable!(),
            };
            self.set_a(usize::from(dst_reg), v);
            self.add_cycles(2 + src_cyc);
            return ExecOutcome::Normal;
        }

        let (dst_ea, dst_cyc) = self.resolve_ea(bus, dst_mode, dst_reg, size);
        self.write_ea(bus, dst_ea, size, val);
        self.set_nz_clear_vc(val, size);
        self.add_cycles(2 + src_cyc + dst_cyc);
        ExecOutcome::Normal
    }

    /// Group 4: Miscellaneous instructions, long MUL/DIV, MOVEC, RTD, EXTB.L, LINK.L, CHK.L.
    fn exec_group_4<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        // Bit 8 = 1: EXTB.L, CHK.L, CHK.W, LEA.
        if op & 0x0100 != 0 {
            if op & 0xFFF8 == 0x49C0 {
                // EXTB.L Dn
                let r = usize::from(reg);
                let l = (self.d[r] as i8) as i32 as u32;
                self.d[r] = l;
                self.set_nz_clear_vc(l, Size::Long);
                self.add_cycles(4);
                return ExecOutcome::Normal;
            }
            let sub = (op >> 6) & 3;
            match sub {
                0 => {
                    // CHK.L <ea>, Dn
                    if !is_data_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let dn = usize::from((op >> 9) & 7);
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Long);
                    let bound = self.read_ea(bus, ea, Size::Long) as i32;
                    let val = self.d[dn] as i32;
                    if val < 0 {
                        self.sr |= SR_N;
                        self.add_cycles(ea_cyc);
                        self.take_format2_exception(bus, vector::CHK, self.instr_pc, 28);
                        return ExecOutcome::Exception;
                    } else if val > bound {
                        self.sr &= !SR_N;
                        self.add_cycles(ea_cyc);
                        self.take_format2_exception(bus, vector::CHK, self.instr_pc, 28);
                        return ExecOutcome::Exception;
                    }
                    self.add_cycles(8 + ea_cyc);
                    return ExecOutcome::Normal;
                }
                2 => {
                    // CHK.W <ea>, Dn
                    if !is_data_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let dn = usize::from((op >> 9) & 7);
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                    let bound = self.read_ea(bus, ea, Size::Word) as i16;
                    let val = self.d[dn] as i16;
                    if val < 0 {
                        self.sr |= SR_N;
                        self.add_cycles(ea_cyc);
                        self.take_format2_exception(bus, vector::CHK, self.instr_pc, 28);
                        return ExecOutcome::Exception;
                    } else if val > bound {
                        self.sr &= !SR_N;
                        self.add_cycles(ea_cyc);
                        self.take_format2_exception(bus, vector::CHK, self.instr_pc, 28);
                        return ExecOutcome::Exception;
                    }
                    self.add_cycles(8 + ea_cyc);
                    return ExecOutcome::Normal;
                }
                3 => {
                    // LEA <ea>, An
                    let Some((addr, _, ea_cyc)) = self.resolve_control_ea(bus, mode, reg) else {
                        return self.illegal(bus);
                    };
                    let an = usize::from((op >> 9) & 7);
                    self.set_a(an, addr);
                    self.add_cycles(2 + ea_cyc);
                    return ExecOutcome::Normal;
                }
                _ => return self.illegal(bus),
            }
        }

        // Top nibble 4, bit 8 = 0: dispatch by bits 11..9.
        match (op >> 9) & 7 {
            0 => match (op >> 6) & 3 {
                3 => {
                    // MOVE SR, <ea> (privileged on MC68020).
                    if !is_data_alterable_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    if !self.is_supervisor() {
                        return self.privilege_violation(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                    let sr = self.sr;
                    self.write_ea(bus, ea, Size::Word, u32::from(sr));
                    self.add_cycles(4 + ea_cyc);
                    ExecOutcome::Normal
                }
                sz => {
                    // NEGX
                    let size = decode_size(sz);
                    if !is_data_alterable_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                    let val = self.read_ea(bus, ea, size);
                    let res = self.alu_subx(0, val, size);
                    self.write_ea(bus, ea, size, res);
                    self.add_cycles(unary_cycles(ea) + ea_cyc);
                    ExecOutcome::Normal
                }
            },
            1 => match (op >> 6) & 3 {
                3 => {
                    // MOVE CCR, <ea> (unprivileged, MC68010/68020).
                    if !is_data_alterable_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                    let ccr = u32::from(self.ccr());
                    self.write_ea(bus, ea, Size::Word, ccr);
                    self.add_cycles(4 + ea_cyc);
                    ExecOutcome::Normal
                }
                sz => {
                    // CLR (MC68020 does not perform a dummy read).
                    let size = decode_size(sz);
                    if !is_data_alterable_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                    self.write_ea(bus, ea, size, 0);
                    self.set_nz_clear_vc(0, size);
                    self.add_cycles(unary_cycles(ea) + ea_cyc);
                    ExecOutcome::Normal
                }
            },
            2 => match (op >> 6) & 3 {
                3 => {
                    // MOVE <ea>, CCR
                    if !is_data_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                    let val = self.read_ea(bus, ea, Size::Word) as u8;
                    self.set_ccr(val);
                    self.add_cycles(4 + ea_cyc);
                    ExecOutcome::Normal
                }
                sz => {
                    // NEG
                    let size = decode_size(sz);
                    if !is_data_alterable_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                    let val = self.read_ea(bus, ea, size);
                    let res = self.alu_sub(0, val, size, true);
                    self.write_ea(bus, ea, size, res);
                    self.add_cycles(unary_cycles(ea) + ea_cyc);
                    ExecOutcome::Normal
                }
            },
            3 => match (op >> 6) & 3 {
                3 => {
                    // MOVE <ea>, SR (privileged)
                    if !is_data_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    if !self.is_supervisor() {
                        return self.privilege_violation(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                    let val = self.read_ea(bus, ea, Size::Word) as u16;
                    self.set_sr(val);
                    self.add_cycles(8 + ea_cyc);
                    ExecOutcome::Normal
                }
                sz => {
                    // NOT
                    let size = decode_size(sz);
                    if !is_data_alterable_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                    let val = self.read_ea(bus, ea, size);
                    let res = (!val) & size.mask();
                    self.set_nz_clear_vc(res, size);
                    self.write_ea(bus, ea, size, res);
                    self.add_cycles(unary_cycles(ea) + ea_cyc);
                    ExecOutcome::Normal
                }
            },
            4 => match (op >> 6) & 3 {
                0 => {
                    if mode == 1 {
                        // LINK.L An, #d32
                        let an = usize::from(reg);
                        let disp = self.fetch_long(bus);
                        let old_an = self.a(an);
                        self.push_u32(bus, old_an);
                        let sp = self.sp();
                        self.set_a(an, sp);
                        self.set_sp(sp.wrapping_add(disp));
                        self.add_cycles(8);
                        ExecOutcome::Normal
                    } else {
                        // NBCD <ea>
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Byte);
                        let val = self.read_ea(bus, ea, Size::Byte) as u8;
                        let res = self.alu_sbcd(0, val);
                        self.write_ea(bus, ea, Size::Byte, u32::from(res));
                        self.add_cycles(6 + ea_cyc);
                        ExecOutcome::Normal
                    }
                }
                1 => match mode {
                    0 => {
                        // SWAP Dn
                        let r = usize::from(reg);
                        let v = self.d[r].rotate_right(16);
                        self.d[r] = v;
                        self.set_nz_clear_vc(v, Size::Long);
                        self.add_cycles(4);
                        ExecOutcome::Normal
                    }
                    1 => {
                        // BKPT #vector (without breakpoint acknowledge hardware, traps as Illegal).
                        self.illegal(bus)
                    }
                    _ => {
                        // PEA <ea>
                        let Some((addr, _, ea_cyc)) = self.resolve_control_ea(bus, mode, reg)
                        else {
                            return self.illegal(bus);
                        };
                        self.push_u32(bus, addr);
                        self.add_cycles(6 + ea_cyc);
                        ExecOutcome::Normal
                    }
                },
                2 => {
                    if mode == 0 {
                        // EXT.W Dn
                        let r = usize::from(reg);
                        let w = (self.d[r] as i8) as i16 as u16;
                        self.d[r] = (self.d[r] & 0xFFFF_0000) | u32::from(w);
                        self.set_nz_clear_vc(u32::from(w), Size::Word);
                        self.add_cycles(4);
                        ExecOutcome::Normal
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
                        ExecOutcome::Normal
                    } else {
                        self.exec_movem_to_mem(bus, mode, reg, Size::Long)
                    }
                }
                _ => unreachable!(),
            },
            5 => {
                if op == 0x4AFC {
                    return self.illegal(bus);
                }
                match (op >> 6) & 3 {
                    3 => {
                        // TAS <ea>
                        if !is_data_alterable_ea(mode, reg) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Byte);
                        let val = self.read_ea(bus, ea, Size::Byte);
                        self.set_nz_clear_vc(val, Size::Byte);
                        self.write_ea(bus, ea, Size::Byte, val | 0x80);
                        let base = if matches!(ea, ResolvedEa::DataReg(_)) { 4 } else { 12 };
                        self.add_cycles(base + ea_cyc);
                        ExecOutcome::Normal
                    }
                    sz => {
                        // TST <ea>: MC68020 allows all valid EAs (including An for .W/.L, PC-rel, #imm).
                        let size = decode_size(sz);
                        if !is_valid_ea(mode, reg, size) {
                            return self.illegal(bus);
                        }
                        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                        let val = self.read_ea(bus, ea, size);
                        self.set_nz_clear_vc(val, size);
                        self.add_cycles(2 + ea_cyc);
                        ExecOutcome::Normal
                    }
                }
            }
            6 => match (op >> 6) & 3 {
                0 => {
                    // MULU.L / MULS.L <ea>, Dl or Dh:Dl
                    if !is_data_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let ext = self.fetch_word(bus);
                    let dl = usize::from((ext >> 12) & 7);
                    let signed = (ext & 0x0800) != 0;
                    let is_64 = (ext & 0x0400) != 0;
                    let dh = usize::from(ext & 7);
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Long);
                    let src = self.read_ea(bus, ea, Size::Long);
                    if signed {
                        self.alu_muls_l(src, dl, dh, is_64);
                    } else {
                        self.alu_mulu_l(src, dl, dh, is_64);
                    }
                    self.add_cycles(40 + ea_cyc);
                    ExecOutcome::Normal
                }
                1 => {
                    // DIVU.L / DIVUL.L / DIVS.L / DIVSL.L
                    if !is_data_ea(mode, reg) {
                        return self.illegal(bus);
                    }
                    let ext = self.fetch_word(bus);
                    let dq = usize::from((ext >> 12) & 7);
                    let signed = (ext & 0x0800) != 0;
                    let is_64 = (ext & 0x0400) != 0;
                    let dr = usize::from(ext & 7);
                    let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Long);
                    let divisor = self.read_ea(bus, ea, Size::Long);
                    let res = if signed {
                        self.alu_divs_l(divisor, dq, dr, is_64)
                    } else {
                        self.alu_divu_l(divisor, dq, dr, is_64)
                    };
                    match res {
                        Ok(()) => {
                            self.add_cycles(if is_64 { 88 } else { 76 } + ea_cyc);
                            ExecOutcome::Normal
                        }
                        Err(()) => {
                            self.add_cycles(ea_cyc);
                            self.take_format2_exception(
                                bus,
                                vector::ZERO_DIVIDE,
                                self.instr_pc,
                                28,
                            );
                            ExecOutcome::Exception
                        }
                    }
                }
                2 => self.exec_movem_from_mem(bus, mode, reg, Size::Word),
                3 => self.exec_movem_from_mem(bus, mode, reg, Size::Long),
                _ => unreachable!(),
            },
            7 => match (op >> 6) & 3 {
                1 => match (op >> 4) & 3 {
                    0 => {
                        // TRAP #vector (Format $0, PC = next instruction).
                        let v = (op & 0xF) as u8;
                        self.take_format0_exception(bus, vector::TRAP_BASE + v, 24);
                        ExecOutcome::Exception
                    }
                    1 => {
                        if op & 0x0008 == 0 {
                            // LINK.W An, #d16
                            let an = usize::from(op & 7);
                            let disp = self.fetch_word(bus) as i16 as i32 as u32;
                            let old_an = self.a(an);
                            self.push_u32(bus, old_an);
                            let sp = self.sp();
                            self.set_a(an, sp);
                            self.set_sp(sp.wrapping_add(disp));
                            self.add_cycles(6);
                            ExecOutcome::Normal
                        } else {
                            // UNLK An
                            let an = usize::from(op & 7);
                            let sp = self.a(an);
                            self.set_sp(sp);
                            let val = self.pop_u32(bus);
                            self.set_a(an, val);
                            self.add_cycles(6);
                            ExecOutcome::Normal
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
                        ExecOutcome::Normal
                    }
                    3 => match op & 0xF {
                        0 => {
                            // RESET (privileged)
                            if !self.is_supervisor() {
                                return self.privilege_violation(bus);
                            }
                            bus.reset_peripherals(self.cycles);
                            self.add_cycles(132);
                            ExecOutcome::Normal
                        }
                        1 => {
                            // NOP
                            self.add_cycles(2);
                            ExecOutcome::Normal
                        }
                        2 => {
                            // STOP #imm (privileged)
                            if !self.is_supervisor() {
                                return self.privilege_violation(bus);
                            }
                            let imm = self.fetch_word(bus);
                            self.set_sr(imm);
                            self.stopped = true;
                            self.add_cycles(4);
                            ExecOutcome::Normal
                        }
                        3 => self.exec_rte(bus),
                        4 => {
                            // RTD #d16
                            let disp = self.fetch_word(bus) as i16 as i32 as u32;
                            let ret = self.pop_u32(bus);
                            self.set_sp(self.sp().wrapping_add(disp));
                            self.pc = ret;
                            self.add_cycles(10);
                            ExecOutcome::FlowChanged
                        }
                        5 => {
                            // RTS
                            self.pc = self.pop_u32(bus);
                            self.add_cycles(10);
                            ExecOutcome::FlowChanged
                        }
                        6 => {
                            // TRAPV (Format $2 on MC68020)
                            if self.sr & SR_V != 0 {
                                self.take_format2_exception(bus, vector::TRAPV, self.instr_pc, 28);
                                ExecOutcome::Exception
                            } else {
                                self.add_cycles(4);
                                ExecOutcome::Normal
                            }
                        }
                        7 => {
                            // RTR
                            let ccr = self.pop_u16(bus) as u8;
                            let pc = self.pop_u32(bus);
                            self.set_ccr(ccr);
                            self.pc = pc;
                            self.add_cycles(12);
                            ExecOutcome::FlowChanged
                        }
                        0xA | 0xB => self.exec_movec(bus, op & 1 != 0),
                        _ => self.illegal(bus),
                    },
                    _ => unreachable!(),
                },
                2 => {
                    // JSR <ea>
                    let Some((addr, _, ea_cyc)) = self.resolve_control_ea(bus, mode, reg) else {
                        return self.illegal(bus);
                    };
                    let ret = self.pc;
                    self.push_u32(bus, ret);
                    self.pc = addr;
                    self.add_cycles(6 + ea_cyc);
                    ExecOutcome::FlowChanged
                }
                3 => {
                    // JMP <ea>
                    let Some((addr, _, ea_cyc)) = self.resolve_control_ea(bus, mode, reg) else {
                        return self.illegal(bus);
                    };
                    self.pc = addr;
                    self.add_cycles(4 + ea_cyc);
                    ExecOutcome::FlowChanged
                }
                _ => self.illegal(bus),
            },
            _ => unreachable!(),
        }
    }

    /// `RTE` (privileged): decode MC68020 stack frame formats `$0`, `$1`, `$2`, `$9`, `$A`, `$B`.
    fn exec_rte<B: Bus>(&mut self, bus: &mut B) -> ExecOutcome {
        if !self.is_supervisor() {
            return self.privilege_violation(bus);
        }
        // Unwind any Format $1 throwaway frames (capped against corrupted stack loops).
        for _ in 0..16 {
            let sp = self.sp();
            let new_sr = self.read_u16(bus, sp);
            let new_pc = self.read_u32(bus, sp.wrapping_add(2));
            let fv = self.read_u16(bus, sp.wrapping_add(6));
            let frame_bytes: u32 = match fv >> 12 {
                0x0 => 8,
                0x1 => {
                    self.set_sp(sp.wrapping_add(8));
                    self.set_sr(new_sr);
                    self.add_cycles(12);
                    continue;
                }
                0x2 => 12,
                0x9 => 20,
                0xA => 32,
                0xB => 92,
                _ => {
                    self.pc = self.instr_pc;
                    self.take_format0_exception(bus, vector::FORMAT_ERROR, 26);
                    return ExecOutcome::Exception;
                }
            };
            self.set_sp(sp.wrapping_add(frame_bytes));
            self.set_sr(new_sr);
            self.pc = new_pc;
            self.add_cycles(20);
            return ExecOutcome::FlowChanged;
        }
        self.pc = self.instr_pc;
        self.take_format0_exception(bus, vector::FORMAT_ERROR, 26);
        ExecOutcome::Exception
    }

    /// `MOVEC Rc, Rn` (`to_ctrl == false`) or `MOVEC Rn, Rc` (`to_ctrl == true`), privileged.
    fn exec_movec<B: Bus>(&mut self, bus: &mut B, to_ctrl: bool) -> ExecOutcome {
        if !self.is_supervisor() {
            return self.privilege_violation(bus);
        }
        let ext = self.fetch_word(bus);
        let is_addr = (ext & 0x8000) != 0;
        let rn = usize::from((ext >> 12) & 7);
        let ctrl = ext & 0x0FFF;

        if to_ctrl {
            let val = if is_addr { self.a(rn) } else { self.d[rn] };
            match ctrl {
                0x000 => self.sfc = (val & 7) as u8,
                0x001 => self.dfc = (val & 7) as u8,
                0x002 => self.cacr = val & CACR_VALID_MASK,
                0x800 => {
                    self.usp = val;
                    self.sync_a7();
                }
                0x801 => self.vbr = val,
                0x802 => self.caar = val,
                0x803 => {
                    self.msp = val;
                    self.sync_a7();
                }
                0x804 => {
                    self.isp = val;
                    self.sync_a7();
                }
                _ => return self.illegal(bus),
            }
        } else {
            let val = match ctrl {
                0x000 => u32::from(self.sfc),
                0x001 => u32::from(self.dfc),
                0x002 => self.cacr,
                0x800 => self.usp,
                0x801 => self.vbr,
                0x802 => self.caar,
                0x803 => self.msp,
                0x804 => self.isp,
                _ => return self.illegal(bus),
            };
            if is_addr {
                self.set_a(rn, val);
            } else {
                self.d[rn] = val;
            }
        }
        self.add_cycles(10);
        ExecOutcome::Normal
    }

    fn exec_movem_to_mem<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> ExecOutcome {
        let mask = self.fetch_word(bus);
        let step = size.bytes();
        let mut count = 0u64;

        if mode == 4 {
            // -(An): mask bit 0 = A7, ..., bit 7 = A0, bit 8 = D7, ..., bit 15 = D0.
            // MC68020 rule: if An is in the mask, the value written is initial_an - step.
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
                        initial_an.wrapping_sub(step)
                    } else {
                        self.a(r - 8)
                    };
                    match size {
                        Size::Word => self.write_u16(bus, addr, val as u16),
                        Size::Long => self.write_u32(bus, addr, val),
                        Size::Byte => unreachable!(),
                    }
                    count += 1;
                }
            }
            self.set_a(an, addr);
            self.add_cycles(6 + count * 4);
            ExecOutcome::Normal
        } else {
            if mode == 7 && reg >= 2 {
                return self.illegal(bus);
            }
            let Some((mut addr, _, ea_cyc)) = self.resolve_control_ea(bus, mode, reg) else {
                return self.illegal(bus);
            };
            for bit in 0..16 {
                if mask & (1u16 << bit) != 0 {
                    let val = if bit < 8 { self.d[bit] } else { self.a(bit - 8) };
                    match size {
                        Size::Word => self.write_u16(bus, addr, val as u16),
                        Size::Long => self.write_u32(bus, addr, val),
                        Size::Byte => unreachable!(),
                    }
                    addr = addr.wrapping_add(step);
                    count += 1;
                }
            }
            self.add_cycles(4 + ea_cyc + count * 4);
            ExecOutcome::Normal
        }
    }

    fn exec_movem_from_mem<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> ExecOutcome {
        let mask = self.fetch_word(bus);
        let step = size.bytes();
        let mut count = 0u64;

        let (mut addr, is_prog, ea_cyc, postinc) = if mode == 3 {
            let an = usize::from(reg);
            (self.a(an), false, 2, Some(an))
        } else {
            let Some((a, p, c)) = self.resolve_control_ea(bus, mode, reg) else {
                return self.illegal(bus);
            };
            (a, p, c, None)
        };

        for bit in 0..16 {
            if mask & (1u16 << bit) != 0 {
                let val = match size {
                    Size::Word => {
                        let w = if is_prog {
                            self.read_program_u16(bus, addr)
                        } else {
                            self.read_u16(bus, addr)
                        };
                        (w as i16) as i32 as u32
                    }
                    Size::Long => {
                        if is_prog {
                            self.read_program_u32(bus, addr)
                        } else {
                            self.read_u32(bus, addr)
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
        // MC68020 rule: if An is in the loaded register list, the loaded memory value
        // is kept instead of being overwritten by the post-incremented address.
        if let Some(an) = postinc
            && mask & (1u16 << (8 + an)) == 0
        {
            self.set_a(an, addr);
        }
        self.add_cycles(6 + ea_cyc + count * 4);
        ExecOutcome::Normal
    }

    /// Group 5: ADDQ, SUBQ, Scc, DBcc, TRAPcc.
    fn exec_group_5<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;
        let sz = (op >> 6) & 3;

        if sz == 3 {
            let cc = ((op >> 8) & 0xF) as u8;
            if mode == 1 {
                // DBcc Dn, d16
                let dn = usize::from(reg);
                let base_pc = self.pc;
                let disp = self.fetch_word(bus) as i16 as i32 as u32;
                if self.test_cc(cc) {
                    self.add_cycles(6);
                    return ExecOutcome::Normal;
                }
                let count = (self.d[dn] as u16).wrapping_sub(1);
                self.d[dn] = (self.d[dn] & 0xFFFF_0000) | u32::from(count);
                if count != 0xFFFF {
                    self.pc = base_pc.wrapping_add(disp);
                    self.add_cycles(6);
                    return ExecOutcome::FlowChanged;
                }
                self.add_cycles(8);
                return ExecOutcome::Normal;
            }
            if mode == 7 && matches!(reg, 2..=4) {
                // TRAPcc (.W / .L / no operand)
                match reg {
                    2 => {
                        let _ = self.fetch_word(bus);
                    }
                    3 => {
                        let _ = self.fetch_long(bus);
                    }
                    4 => {}
                    _ => unreachable!(),
                }
                if self.test_cc(cc) {
                    self.take_format2_exception(bus, vector::TRAPV, self.instr_pc, 28);
                    return ExecOutcome::Exception;
                }
                self.add_cycles(4);
                return ExecOutcome::Normal;
            }
            // Scc <ea>
            if !is_data_alterable_ea(mode, reg) {
                return self.illegal(bus);
            }
            let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Byte);
            let cond = self.test_cc(cc);
            self.write_ea(bus, ea, Size::Byte, if cond { 0xFF } else { 0x00 });
            self.add_cycles(4 + ea_cyc);
            return ExecOutcome::Normal;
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
            let an = usize::from(reg);
            let cur = self.a(an);
            let next = if is_sub { cur.wrapping_sub(imm) } else { cur.wrapping_add(imm) };
            self.set_a(an, next);
            self.add_cycles(2);
            return ExecOutcome::Normal;
        }

        let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
        let dst = self.read_ea(bus, ea, size);
        let res =
            if is_sub { self.alu_sub(dst, imm, size, true) } else { self.alu_add(dst, imm, size) };
        self.write_ea(bus, ea, size, res);
        let base = if matches!(ea, ResolvedEa::DataReg(_)) { 2 } else { 6 };
        self.add_cycles(base + ea_cyc);
        ExecOutcome::Normal
    }

    /// Group 6: Bcc, BRA, BSR (.B, .W, and MC68020 .L when disp8 == 0xFF).
    fn exec_group_6<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        let cc = ((op >> 8) & 0xF) as u8;
        let disp8 = (op & 0xFF) as i8;
        let base_pc = self.pc;
        let disp = match disp8 {
            0 => self.fetch_word(bus) as i16 as i32 as u32,
            -1 => self.fetch_long(bus),
            d => d as i32 as u32,
        };

        if cc == 1 {
            // BSR (.B / .W / .L)
            let ret = self.pc;
            self.push_u32(bus, ret);
            self.pc = base_pc.wrapping_add(disp);
            self.add_cycles(8);
            return ExecOutcome::FlowChanged;
        }

        let taken = cc == 0 || self.test_cc(cc);
        if taken {
            self.pc = base_pc.wrapping_add(disp);
            self.add_cycles(6);
            ExecOutcome::FlowChanged
        } else {
            self.add_cycles(4);
            ExecOutcome::Normal
        }
    }

    /// Group 7: MOVEQ.
    fn exec_group_7<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        if op & 0x0100 != 0 {
            return self.illegal(bus);
        }
        let dn = usize::from((op >> 9) & 7);
        let val = (op as i8) as i32 as u32;
        self.d[dn] = val;
        self.set_nz_clear_vc(val, Size::Long);
        self.add_cycles(2);
        ExecOutcome::Normal
    }

    /// Group 8: OR, DIVU.W, DIVS.W, SBCD, PACK, UNPK.
    fn exec_group_8<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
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
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                let divisor = self.read_ea(bus, ea, Size::Word) as u16;
                match self.alu_divu_w(self.d[dn], divisor) {
                    Some(res) => {
                        self.d[dn] = res;
                        self.add_cycles(44 + ea_cyc);
                        ExecOutcome::Normal
                    }
                    None => {
                        self.add_cycles(ea_cyc);
                        self.take_format2_exception(bus, vector::ZERO_DIVIDE, self.instr_pc, 28);
                        ExecOutcome::Exception
                    }
                }
            }
            7 => {
                // DIVS.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                let divisor = self.read_ea(bus, ea, Size::Word) as u16;
                match self.alu_divs_w(self.d[dn], divisor) {
                    Some(res) => {
                        self.d[dn] = res;
                        self.add_cycles(56 + ea_cyc);
                        ExecOutcome::Normal
                    }
                    None => {
                        self.add_cycles(ea_cyc);
                        self.take_format2_exception(bus, vector::ZERO_DIVIDE, self.instr_pc, 28);
                        ExecOutcome::Exception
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
                    self.add_cycles(4);
                } else {
                    let (src_ea, _) = self.resolve_ea(bus, 4, reg, Size::Byte);
                    let src = self.read_ea(bus, src_ea, Size::Byte) as u8;
                    let (dst_ea, _) = self.resolve_ea(bus, 4, rx as u8, Size::Byte);
                    let dst = self.read_ea(bus, dst_ea, Size::Byte) as u8;
                    let res = self.alu_sbcd(dst, src);
                    self.write_ea(bus, dst_ea, Size::Byte, u32::from(res));
                    self.add_cycles(12);
                }
                ExecOutcome::Normal
            }
            5 if mode <= 1 => {
                // PACK Dy, Dx, #adj or PACK -(Ay), -(Ax), #adj
                let adj = self.fetch_word(bus);
                let rx = dn;
                let ry = usize::from(reg);
                if mode == 0 {
                    let packed = Self::alu_pack(self.d[ry] as u16, adj);
                    self.d[rx] = (self.d[rx] & 0xFFFF_FF00) | u32::from(packed);
                    self.add_cycles(6);
                } else {
                    let src_addr = self.a(ry).wrapping_sub(2);
                    self.set_a(ry, src_addr);
                    let src = self.read_u16(bus, src_addr);
                    let packed = Self::alu_pack(src, adj);
                    let step = if rx == 7 { 2 } else { 1 };
                    let dst_addr = self.a(rx).wrapping_sub(step);
                    self.set_a(rx, dst_addr);
                    self.write_u8(bus, dst_addr, packed);
                    self.add_cycles(12);
                }
                ExecOutcome::Normal
            }
            6 if mode <= 1 => {
                // UNPK Dy, Dx, #adj or UNPK -(Ay), -(Ax), #adj
                let adj = self.fetch_word(bus);
                let rx = dn;
                let ry = usize::from(reg);
                if mode == 0 {
                    let unpacked = Self::alu_unpk(self.d[ry] as u8, adj);
                    self.d[rx] = (self.d[rx] & 0xFFFF_0000) | u32::from(unpacked);
                    self.add_cycles(8);
                } else {
                    let step = if ry == 7 { 2 } else { 1 };
                    let src_addr = self.a(ry).wrapping_sub(step);
                    self.set_a(ry, src_addr);
                    let src = self.read_u8(bus, src_addr);
                    let unpacked = Self::alu_unpk(src, adj);
                    let dst_addr = self.a(rx).wrapping_sub(2);
                    self.set_a(rx, dst_addr);
                    self.write_u16(bus, dst_addr, unpacked);
                    self.add_cycles(12);
                }
                ExecOutcome::Normal
            }
            0..=2 => {
                // OR <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let src = self.read_ea(bus, ea, size);
                let res = (self.d[dn] | src) & size.mask();
                self.d[dn] = (self.d[dn] & !size.mask()) | res;
                self.set_nz_clear_vc(res, size);
                self.add_cycles(2 + ea_cyc);
                ExecOutcome::Normal
            }
            4..=6 => {
                // OR Dn, <ea>
                if !is_memory_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode - 4);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let dst = self.read_ea(bus, ea, size);
                let res = (dst | self.d[dn]) & size.mask();
                self.write_ea(bus, ea, size, res);
                self.set_nz_clear_vc(res, size);
                self.add_cycles(6 + ea_cyc);
                ExecOutcome::Normal
            }
            _ => unreachable!(),
        }
    }

    /// Groups 9 (SUB/SUBA/SUBX) and D (ADD/ADDA/ADDX).
    fn exec_group_9_d<B: Bus>(&mut self, bus: &mut B, op: u16, is_add: bool) -> ExecOutcome {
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
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let raw = self.read_ea(bus, ea, size);
                let src = match size {
                    Size::Word => (raw as i16) as i32 as u32,
                    Size::Long => raw,
                    Size::Byte => unreachable!(),
                };
                let cur = self.a(rx);
                let next = if is_add { cur.wrapping_add(src) } else { cur.wrapping_sub(src) };
                self.set_a(rx, next);
                self.add_cycles(2 + ea_cyc);
                ExecOutcome::Normal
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
                    self.add_cycles(2);
                } else {
                    let (src_ea, _) = self.resolve_ea(bus, 4, reg, size);
                    let src = self.read_ea(bus, src_ea, size);
                    let (dst_ea, _) = self.resolve_ea(bus, 4, rx as u8, size);
                    let dst = self.read_ea(bus, dst_ea, size);
                    let res = if is_add {
                        self.alu_addx(dst, src, size)
                    } else {
                        self.alu_subx(dst, src, size)
                    };
                    self.write_ea(bus, dst_ea, size, res);
                    self.add_cycles(12);
                }
                ExecOutcome::Normal
            }
            0..=2 => {
                // ADD / SUB <ea>, Dn
                let size = decode_size(opmode);
                if !is_valid_ea(mode, reg, size) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let src = self.read_ea(bus, ea, size);
                let res = if is_add {
                    self.alu_add(self.d[rx], src, size)
                } else {
                    self.alu_sub(self.d[rx], src, size, true)
                };
                self.d[rx] = (self.d[rx] & !size.mask()) | (res & size.mask());
                self.add_cycles(2 + ea_cyc);
                ExecOutcome::Normal
            }
            4..=6 => {
                // ADD / SUB Dn, <ea>
                let size = decode_size(opmode - 4);
                if !is_memory_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let dst = self.read_ea(bus, ea, size);
                let res = if is_add {
                    self.alu_add(dst, self.d[rx], size)
                } else {
                    self.alu_sub(dst, self.d[rx], size, true)
                };
                self.write_ea(bus, ea, size, res);
                self.add_cycles(6 + ea_cyc);
                ExecOutcome::Normal
            }
            _ => unreachable!(),
        }
    }

    /// Group B: CMP, CMPA, EOR, CMPM.
    fn exec_group_b<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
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
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let src = self.read_ea(bus, ea, size);
                let _ = self.alu_sub(self.d[rx], src, size, false);
                self.add_cycles(2 + ea_cyc);
                ExecOutcome::Normal
            }
            3 | 7 => {
                // CMPA <ea>, An
                let size = if opmode == 3 { Size::Word } else { Size::Long };
                if !is_valid_ea(mode, reg, size) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let raw = self.read_ea(bus, ea, size);
                let src = match size {
                    Size::Word => (raw as i16) as i32 as u32,
                    Size::Long => raw,
                    Size::Byte => unreachable!(),
                };
                let _ = self.alu_sub(self.a(rx), src, Size::Long, false);
                self.add_cycles(4 + ea_cyc);
                ExecOutcome::Normal
            }
            4..=6 if mode == 1 => {
                // CMPM (Ay)+, (Ax)+
                let size = decode_size(opmode - 4);
                let (src_ea, _) = self.resolve_ea(bus, 3, reg, size);
                let src = self.read_ea(bus, src_ea, size);
                let (dst_ea, _) = self.resolve_ea(bus, 3, rx as u8, size);
                let dst = self.read_ea(bus, dst_ea, size);
                let _ = self.alu_sub(dst, src, size, false);
                self.add_cycles(8);
                ExecOutcome::Normal
            }
            4..=6 => {
                // EOR Dn, <ea>
                let size = decode_size(opmode - 4);
                if !is_data_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let dst = self.read_ea(bus, ea, size);
                let res = (dst ^ self.d[rx]) & size.mask();
                self.write_ea(bus, ea, size, res);
                self.set_nz_clear_vc(res, size);
                let base = if matches!(ea, ResolvedEa::DataReg(_)) { 2 } else { 6 };
                self.add_cycles(base + ea_cyc);
                ExecOutcome::Normal
            }
            _ => unreachable!(),
        }
    }

    /// Group C: AND, MULU.W, MULS.W, ABCD, EXG.
    fn exec_group_c<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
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
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                let src = self.read_ea(bus, ea, Size::Word) as u16;
                let dst = self.d[rx] as u16;
                let res = u32::from(dst) * u32::from(src);
                self.d[rx] = res;
                self.set_nz_clear_vc(res, Size::Long);
                self.add_cycles(26 + ea_cyc);
                ExecOutcome::Normal
            }
            7 => {
                // MULS.W <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
                let src = self.read_ea(bus, ea, Size::Word) as u16;
                let dst = self.d[rx] as i16;
                let res = (i32::from(dst) * i32::from(src as i16)) as u32;
                self.d[rx] = res;
                self.set_nz_clear_vc(res, Size::Long);
                self.add_cycles(26 + ea_cyc);
                ExecOutcome::Normal
            }
            4 if mode <= 1 => {
                // ABCD Dy, Dx or ABCD -(Ay), -(Ax)
                let ry = usize::from(reg);
                if mode == 0 {
                    let res = self.alu_abcd(self.d[rx] as u8, self.d[ry] as u8);
                    self.d[rx] = (self.d[rx] & 0xFFFF_FF00) | u32::from(res);
                    self.add_cycles(4);
                } else {
                    let (src_ea, _) = self.resolve_ea(bus, 4, reg, Size::Byte);
                    let src = self.read_ea(bus, src_ea, Size::Byte) as u8;
                    let (dst_ea, _) = self.resolve_ea(bus, 4, rx as u8, Size::Byte);
                    let dst = self.read_ea(bus, dst_ea, Size::Byte) as u8;
                    let res = self.alu_abcd(dst, src);
                    self.write_ea(bus, dst_ea, Size::Byte, u32::from(res));
                    self.add_cycles(12);
                }
                ExecOutcome::Normal
            }
            5 if mode == 0 => {
                // EXG Dx, Dy
                let ry = usize::from(reg);
                self.d.swap(rx, ry);
                self.add_cycles(2);
                ExecOutcome::Normal
            }
            5 if mode == 1 => {
                // EXG Ax, Ay
                let ry = usize::from(reg);
                let vx = self.a(rx);
                let vy = self.a(ry);
                self.set_a(rx, vy);
                self.set_a(ry, vx);
                self.add_cycles(2);
                ExecOutcome::Normal
            }
            6 if mode == 1 => {
                // EXG Dx, Ay
                let ry = usize::from(reg);
                let vx = self.d[rx];
                let vy = self.a(ry);
                self.d[rx] = vy;
                self.set_a(ry, vx);
                self.add_cycles(2);
                ExecOutcome::Normal
            }
            0..=2 => {
                // AND <ea>, Dn
                if !is_data_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let src = self.read_ea(bus, ea, size);
                let res = (self.d[rx] & src) & size.mask();
                self.d[rx] = (self.d[rx] & !size.mask()) | res;
                self.set_nz_clear_vc(res, size);
                self.add_cycles(2 + ea_cyc);
                ExecOutcome::Normal
            }
            4..=6 => {
                // AND Dn, <ea>
                if !is_memory_alterable_ea(mode, reg) {
                    return self.illegal(bus);
                }
                let size = decode_size(opmode - 4);
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size);
                let dst = self.read_ea(bus, ea, size);
                let res = (dst & self.d[rx]) & size.mask();
                self.write_ea(bus, ea, size, res);
                self.set_nz_clear_vc(res, size);
                self.add_cycles(6 + ea_cyc);
                ExecOutcome::Normal
            }
            _ => unreachable!(),
        }
    }

    /// Group E: Shift, Rotate, and MC68020 Bitfield instructions.
    fn exec_group_e<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        let sz = (op >> 6) & 3;
        let is_left = (op & 0x0100) != 0;

        if sz == 3 {
            if op & 0x0800 != 0 {
                return self.exec_bitfield(bus, op);
            }
            // Memory shift/rotate (word, count = 1).
            let mode = ((op >> 3) & 7) as u8;
            let reg = (op & 7) as u8;
            if !is_memory_alterable_ea(mode, reg) {
                return self.illegal(bus);
            }
            let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word);
            let val = self.read_ea(bus, ea, Size::Word);
            let kind = (op >> 9) & 3;
            let res = self.apply_shift(kind, is_left, val, 1, Size::Word);
            self.write_ea(bus, ea, Size::Word, res);
            self.add_cycles(6 + ea_cyc);
            return ExecOutcome::Normal;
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
        self.add_cycles(4 + u64::from(count != 0) * 2);
        ExecOutcome::Normal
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
fn unary_cycles(ea: ResolvedEa) -> u64 {
    if matches!(ea, ResolvedEa::DataReg(_)) { 2 } else { 6 }
}
