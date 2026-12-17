//! Hitachi SH-2 16-bit instruction decoder and executor.
//!
//! Implements the complete SH-2 (SH7604) instruction set per the Hitachi *SH-1/SH-2
//! Programming Manual*, including delay-slot semantics, 64-bit and saturating `MAC.W`/`MAC.L`,
//! `DIV0U`/`DIV0S`/`DIV1`, `TAS.B`, `TRAPA`, `SLEEP`, and `RTE`.

use crate::{Bus, Sh2, sr, vector};

impl Sh2 {
    /// Executes one fetched 16-bit SH-2 opcode at `instr_pc`.
    ///
    /// Returns `Ok(cycles)` on normal completion (so a delay slot may commit `self.delay_pc`),
    /// or `Err(cycles)` if an exception was taken (so `self.pc` already points to the handler).
    #[inline]
    pub(crate) fn execute_opcode<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        instr_pc: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        let n = usize::from((op >> 8) & 0x0F);
        let m = usize::from((op >> 4) & 0x0F);
        let pc_plus_4 = instr_pc.wrapping_add(4);

        match op >> 12 {
            0x0 => self.exec_group_0(bus, op, n, m, instr_pc, pc_plus_4, in_delay_slot),
            0x1 => {
                // MOV.L Rm, @(disp*4, Rn)
                let disp = u32::from(op & 0x0F) << 2;
                let addr = self.r[n].wrapping_add(disp);
                self.write_u32_internal(bus, addr, self.r[m]);
                Ok(1)
            }
            0x2 => self.exec_group_2(bus, op, n, m, instr_pc, in_delay_slot),
            0x3 => self.exec_group_3(bus, op, n, m, instr_pc, in_delay_slot),
            0x4 => self.exec_group_4(bus, op, n, m, instr_pc, pc_plus_4, in_delay_slot),
            0x5 => {
                // MOV.L @(disp*4, Rm), Rn
                let disp = u32::from(op & 0x0F) << 2;
                let addr = self.r[m].wrapping_add(disp);
                self.r[n] = self.read_u32_internal(bus, addr);
                Ok(1)
            }
            0x6 => self.exec_group_6(bus, op, n, m),
            0x7 => {
                // ADD #imm, Rn
                let imm = i32::from((op & 0xFF) as i8) as u32;
                self.r[n] = self.r[n].wrapping_add(imm);
                Ok(1)
            }
            0x8 => self.exec_group_8(bus, op, m, instr_pc, pc_plus_4, in_delay_slot),
            0x9 => {
                // MOV.W @(disp*2, PC), Rn
                let disp = u32::from(op & 0xFF) << 1;
                let addr = pc_plus_4.wrapping_add(disp);
                self.r[n] = i32::from(self.read_u16_internal(bus, addr) as i16) as u32;
                Ok(1)
            }
            0xA => {
                // BRA disp12 (delayed branch)
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                let disp = i32::from(((op & 0x0FFF) << 4) as i16 >> 4) as u32;
                self.set_delay_branch(pc_plus_4.wrapping_add(disp << 1));
                Ok(2)
            }
            0xB => {
                // BSR disp12 (delayed branch with link)
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                let disp = i32::from(((op & 0x0FFF) << 4) as i16 >> 4) as u32;
                self.pr = pc_plus_4;
                self.set_delay_branch(pc_plus_4.wrapping_add(disp << 1));
                Ok(2)
            }
            0xC => self.exec_group_c(bus, op, instr_pc, pc_plus_4, in_delay_slot),
            0xD => {
                // MOV.L @(disp*4, PC), Rn
                let disp = u32::from(op & 0xFF) << 2;
                let addr = (pc_plus_4 & !3).wrapping_add(disp);
                self.r[n] = self.read_u32_internal(bus, addr);
                Ok(1)
            }
            0xE => {
                // MOV #imm, Rn
                self.r[n] = i32::from((op & 0xFF) as i8) as u32;
                Ok(1)
            }
            _ => {
                // 0xFxxx is unimplemented on SH-2.
                self.raise_illegal(bus, instr_pc, in_delay_slot)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_group_0<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        n: usize,
        m: usize,
        instr_pc: u32,
        pc_plus_4: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        match op & 0x000F {
            0x2 => match op & 0x00F0 {
                0x00 => {
                    // STC SR, Rn
                    self.r[n] = self.sr;
                    Ok(1)
                }
                0x10 => {
                    // STC GBR, Rn
                    self.r[n] = self.gbr;
                    Ok(1)
                }
                0x20 => {
                    // STC VBR, Rn
                    self.r[n] = self.vbr;
                    Ok(1)
                }
                _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
            },
            0x3 => match op & 0x00F0 {
                0x00 => {
                    // BSRF Rm (field in bits 11..8)
                    if in_delay_slot {
                        return self.raise_slot_illegal(bus, instr_pc);
                    }
                    self.pr = pc_plus_4;
                    self.set_delay_branch(pc_plus_4.wrapping_add(self.r[n]));
                    Ok(2)
                }
                0x20 => {
                    // BRAF Rm (field in bits 11..8)
                    if in_delay_slot {
                        return self.raise_slot_illegal(bus, instr_pc);
                    }
                    self.set_delay_branch(pc_plus_4.wrapping_add(self.r[n]));
                    Ok(2)
                }
                _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
            },
            0x4 => {
                // MOV.B Rm, @(R0, Rn)
                let addr = self.r[0].wrapping_add(self.r[n]);
                self.write_u8_internal(bus, addr, self.r[m] as u8);
                Ok(1)
            }
            0x5 => {
                // MOV.W Rm, @(R0, Rn)
                let addr = self.r[0].wrapping_add(self.r[n]);
                self.write_u16_internal(bus, addr, self.r[m] as u16);
                Ok(1)
            }
            0x6 => {
                // MOV.L Rm, @(R0, Rn)
                let addr = self.r[0].wrapping_add(self.r[n]);
                self.write_u32_internal(bus, addr, self.r[m]);
                Ok(1)
            }
            0x7 => {
                // MUL.L Rm, Rn
                self.macl = self.r[n].wrapping_mul(self.r[m]);
                Ok(2)
            }
            0x8 => match op {
                0x0008 => {
                    // CLRT
                    self.sr &= !sr::T;
                    Ok(1)
                }
                0x0018 => {
                    // SETT
                    self.sr |= sr::T;
                    Ok(1)
                }
                0x0028 => {
                    // CLRMAC
                    self.mach = 0;
                    self.macl = 0;
                    Ok(1)
                }
                _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
            },
            0x9 => match op & 0x00F0 {
                0x00 if n == 0 => {
                    // NOP
                    Ok(1)
                }
                0x10 if n == 0 => {
                    // DIV0U
                    self.sr &= !(sr::M | sr::Q | sr::T);
                    Ok(1)
                }
                0x20 => {
                    // MOVT Rn
                    self.r[n] = self.sr & sr::T;
                    Ok(1)
                }
                _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
            },
            0xA => match op & 0x00F0 {
                0x00 => {
                    // STS MACH, Rn
                    self.r[n] = self.mach;
                    Ok(1)
                }
                0x10 => {
                    // STS MACL, Rn
                    self.r[n] = self.macl;
                    Ok(1)
                }
                0x20 => {
                    // STS PR, Rn
                    self.r[n] = self.pr;
                    Ok(1)
                }
                _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
            },
            0xB => match op {
                0x000B => {
                    // RTS (delayed branch)
                    if in_delay_slot {
                        return self.raise_slot_illegal(bus, instr_pc);
                    }
                    self.set_delay_branch(self.pr);
                    Ok(2)
                }
                0x001B => {
                    // SLEEP
                    self.sleeping = true;
                    Ok(3)
                }
                0x002B => {
                    // RTE (delayed branch; pops PC then SR)
                    if in_delay_slot {
                        return self.raise_slot_illegal(bus, instr_pc);
                    }
                    let target = self.read_u32_internal(bus, self.r[15]);
                    self.r[15] = self.r[15].wrapping_add(4);
                    let new_sr = self.read_u32_internal(bus, self.r[15]);
                    self.r[15] = self.r[15].wrapping_add(4);
                    self.sr = new_sr & sr::VALID_MASK;
                    self.set_delay_branch(target);
                    Ok(4)
                }
                _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
            },
            0xC => {
                // MOV.B @(R0, Rm), Rn
                let addr = self.r[0].wrapping_add(self.r[m]);
                self.r[n] = i32::from(self.read_u8_internal(bus, addr) as i8) as u32;
                Ok(1)
            }
            0xD => {
                // MOV.W @(R0, Rm), Rn
                let addr = self.r[0].wrapping_add(self.r[m]);
                self.r[n] = i32::from(self.read_u16_internal(bus, addr) as i16) as u32;
                Ok(1)
            }
            0xE => {
                // MOV.L @(R0, Rm), Rn
                let addr = self.r[0].wrapping_add(self.r[m]);
                self.r[n] = self.read_u32_internal(bus, addr);
                Ok(1)
            }
            0xF => {
                // MAC.L @Rm+, @Rn+
                let rn_val = i64::from(self.read_u32_internal(bus, self.r[n]) as i32);
                self.r[n] = self.r[n].wrapping_add(4);
                let rm_val = i64::from(self.read_u32_internal(bus, self.r[m]) as i32);
                self.r[m] = self.r[m].wrapping_add(4);

                let prod = i128::from(rn_val) * i128::from(rm_val);
                let mac = (((u64::from(self.mach)) << 32) | u64::from(self.macl)) as i64;
                if (self.sr & sr::S) != 0 {
                    // 48-bit signed saturation.
                    const MAX_48: i128 = 0x0000_7FFF_FFFF_FFFF;
                    const MIN_48: i128 = -0x0000_8000_0000_0000;
                    let sum = (i128::from(mac) + prod).clamp(MIN_48, MAX_48) as i64;
                    self.mach = ((sum as u64) >> 32) as u32;
                    self.macl = sum as u32;
                } else {
                    let sum = (i128::from(mac) + prod) as u64;
                    self.mach = (sum >> 32) as u32;
                    self.macl = sum as u32;
                }
                Ok(3)
            }
            _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
        }
    }

    fn exec_group_2<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        n: usize,
        m: usize,
        instr_pc: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        match op & 0x000F {
            0x0 => {
                // MOV.B Rm, @Rn
                self.write_u8_internal(bus, self.r[n], self.r[m] as u8);
                Ok(1)
            }
            0x1 => {
                // MOV.W Rm, @Rn
                self.write_u16_internal(bus, self.r[n], self.r[m] as u16);
                Ok(1)
            }
            0x2 => {
                // MOV.L Rm, @Rn
                self.write_u32_internal(bus, self.r[n], self.r[m]);
                Ok(1)
            }
            0x4 => {
                // MOV.B Rm, @-Rn
                let val = self.r[m] as u8;
                self.r[n] = self.r[n].wrapping_sub(1);
                self.write_u8_internal(bus, self.r[n], val);
                Ok(1)
            }
            0x5 => {
                // MOV.W Rm, @-Rn
                let val = self.r[m] as u16;
                self.r[n] = self.r[n].wrapping_sub(2);
                self.write_u16_internal(bus, self.r[n], val);
                Ok(1)
            }
            0x6 => {
                // MOV.L Rm, @-Rn
                let val = self.r[m];
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], val);
                Ok(1)
            }
            0x7 => {
                // DIV0S Rm, Rn
                let q = (self.r[n] & 0x8000_0000) != 0;
                let m_bit = (self.r[m] & 0x8000_0000) != 0;
                self.set_q(q);
                self.set_m(m_bit);
                self.set_t(q != m_bit);
                Ok(1)
            }
            0x8 => {
                // TST Rm, Rn
                self.set_t((self.r[n] & self.r[m]) == 0);
                Ok(1)
            }
            0x9 => {
                // AND Rm, Rn
                self.r[n] &= self.r[m];
                Ok(1)
            }
            0xA => {
                // XOR Rm, Rn
                self.r[n] ^= self.r[m];
                Ok(1)
            }
            0xB => {
                // OR Rm, Rn
                self.r[n] |= self.r[m];
                Ok(1)
            }
            0xC => {
                // CMP/STR Rm, Rn
                let diff = self.r[n] ^ self.r[m];
                let hit = (diff & 0x0000_00FF) == 0
                    || (diff & 0x0000_FF00) == 0
                    || (diff & 0x00FF_0000) == 0
                    || (diff & 0xFF00_0000) == 0;
                self.set_t(hit);
                Ok(1)
            }
            0xD => {
                // XTRCT Rm, Rn
                self.r[n] = (self.r[m] << 16) | (self.r[n] >> 16);
                Ok(1)
            }
            0xE => {
                // MULU.W Rm, Rn
                self.macl = (self.r[n] & 0xFFFF).wrapping_mul(self.r[m] & 0xFFFF);
                Ok(2)
            }
            0xF => {
                // MULS.W Rm, Rn
                let a = i32::from(self.r[n] as i16);
                let b = i32::from(self.r[m] as i16);
                self.macl = a.wrapping_mul(b) as u32;
                Ok(2)
            }
            _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
        }
    }

    fn exec_group_3<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        n: usize,
        m: usize,
        instr_pc: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        match op & 0x000F {
            0x0 => {
                // CMP/EQ Rm, Rn
                self.set_t(self.r[n] == self.r[m]);
                Ok(1)
            }
            0x2 => {
                // CMP/HS Rm, Rn (unsigned >=)
                self.set_t(self.r[n] >= self.r[m]);
                Ok(1)
            }
            0x3 => {
                // CMP/GE Rm, Rn (signed >=)
                self.set_t((self.r[n] as i32) >= (self.r[m] as i32));
                Ok(1)
            }
            0x4 => {
                // DIV1 Rm, Rn
                self.exec_div1(n, m);
                Ok(1)
            }
            0x5 => {
                // DMULU.L Rm, Rn
                let p = u64::from(self.r[n]) * u64::from(self.r[m]);
                self.mach = (p >> 32) as u32;
                self.macl = p as u32;
                Ok(3)
            }
            0x6 => {
                // CMP/HI Rm, Rn (unsigned >)
                self.set_t(self.r[n] > self.r[m]);
                Ok(1)
            }
            0x7 => {
                // CMP/GT Rm, Rn (signed >)
                self.set_t((self.r[n] as i32) > (self.r[m] as i32));
                Ok(1)
            }
            0x8 => {
                // SUB Rm, Rn
                self.r[n] = self.r[n].wrapping_sub(self.r[m]);
                Ok(1)
            }
            0xA => {
                // SUBC Rm, Rn
                let t = u32::from((self.sr & sr::T) != 0);
                let (d1, b1) = self.r[n].overflowing_sub(self.r[m]);
                let (d2, b2) = d1.overflowing_sub(t);
                self.r[n] = d2;
                self.set_t(b1 || b2);
                Ok(1)
            }
            0xB => {
                // SUBV Rm, Rn
                let (res, ovf) = (self.r[n] as i32).overflowing_sub(self.r[m] as i32);
                self.r[n] = res as u32;
                self.set_t(ovf);
                Ok(1)
            }
            0xC => {
                // ADD Rm, Rn
                self.r[n] = self.r[n].wrapping_add(self.r[m]);
                Ok(1)
            }
            0xD => {
                // DMULS.L Rm, Rn
                let p = i64::from(self.r[n] as i32) * i64::from(self.r[m] as i32);
                self.mach = ((p as u64) >> 32) as u32;
                self.macl = p as u32;
                Ok(3)
            }
            0xE => {
                // ADDC Rm, Rn
                let t = u32::from((self.sr & sr::T) != 0);
                let (s1, c1) = self.r[n].overflowing_add(self.r[m]);
                let (s2, c2) = s1.overflowing_add(t);
                self.r[n] = s2;
                self.set_t(c1 || c2);
                Ok(1)
            }
            0xF => {
                // ADDV Rm, Rn
                let (res, ovf) = (self.r[n] as i32).overflowing_add(self.r[m] as i32);
                self.r[n] = res as u32;
                self.set_t(ovf);
                Ok(1)
            }
            _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn exec_group_4<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        n: usize,
        m: usize,
        instr_pc: u32,
        pc_plus_4: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        if (op & 0x000F) == 0xF {
            // MAC.W @Rm+, @Rn+
            let rn_val = i32::from(self.read_u16_internal(bus, self.r[n]) as i16);
            self.r[n] = self.r[n].wrapping_add(2);
            let rm_val = i32::from(self.read_u16_internal(bus, self.r[m]) as i16);
            self.r[m] = self.r[m].wrapping_add(2);
            let prod = i64::from(rn_val) * i64::from(rm_val);

            if (self.sr & sr::S) != 0 {
                // 32-bit signed saturation in MACL, MACH bit 0 set on overflow.
                let sum = i64::from(self.macl as i32) + prod;
                if sum > i64::from(i32::MAX) {
                    self.macl = 0x7FFF_FFFF;
                    self.mach |= 1;
                } else if sum < i64::from(i32::MIN) {
                    self.macl = 0x8000_0000;
                    self.mach |= 1;
                } else {
                    self.macl = sum as i32 as u32;
                }
            } else {
                let mac = (((u64::from(self.mach)) << 32) | u64::from(self.macl)) as i64;
                let sum = mac.wrapping_add(prod) as u64;
                self.mach = (sum >> 32) as u32;
                self.macl = sum as u32;
            }
            return Ok(3);
        }

        match op & 0x00FF {
            0x00 => {
                // SHLL Rn
                self.set_t((self.r[n] & 0x8000_0000) != 0);
                self.r[n] <<= 1;
                Ok(1)
            }
            0x01 => {
                // SHLR Rn
                self.set_t((self.r[n] & 1) != 0);
                self.r[n] >>= 1;
                Ok(1)
            }
            0x02 => {
                // STS.L MACH, @-Rn
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], self.mach);
                Ok(2)
            }
            0x03 => {
                // STC.L SR, @-Rn
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], self.sr);
                Ok(2)
            }
            0x04 => {
                // ROTL Rn
                let bit = self.r[n] >> 31;
                self.set_t(bit != 0);
                self.r[n] = (self.r[n] << 1) | bit;
                Ok(1)
            }
            0x05 => {
                // ROTR Rn
                let bit = self.r[n] & 1;
                self.set_t(bit != 0);
                self.r[n] = (self.r[n] >> 1) | (bit << 31);
                Ok(1)
            }
            0x06 => {
                // LDS.L @Rm+, MACH
                self.mach = self.read_u32_internal(bus, self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                Ok(2)
            }
            0x07 => {
                // LDC.L @Rm+, SR
                let val = self.read_u32_internal(bus, self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                self.sr = val & sr::VALID_MASK;
                Ok(3)
            }
            0x08 => {
                // SHLL2 Rn
                self.r[n] <<= 2;
                Ok(1)
            }
            0x09 => {
                // SHLR2 Rn
                self.r[n] >>= 2;
                Ok(1)
            }
            0x0A => {
                // LDS Rm, MACH
                self.mach = self.r[n];
                Ok(1)
            }
            0x0B => {
                // JSR @Rm
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                self.pr = pc_plus_4;
                self.set_delay_branch(self.r[n]);
                Ok(2)
            }
            0x0E => {
                // LDC Rm, SR
                self.sr = self.r[n] & sr::VALID_MASK;
                Ok(1)
            }
            0x10 => {
                // DT Rn
                self.r[n] = self.r[n].wrapping_sub(1);
                self.set_t(self.r[n] == 0);
                Ok(1)
            }
            0x11 => {
                // CMP/PZ Rn
                self.set_t((self.r[n] as i32) >= 0);
                Ok(1)
            }
            0x12 => {
                // STS.L MACL, @-Rn
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], self.macl);
                Ok(2)
            }
            0x13 => {
                // STC.L GBR, @-Rn
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], self.gbr);
                Ok(2)
            }
            0x15 => {
                // CMP/PL Rn
                self.set_t((self.r[n] as i32) > 0);
                Ok(1)
            }
            0x16 => {
                // LDS.L @Rm+, MACL
                self.macl = self.read_u32_internal(bus, self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                Ok(2)
            }
            0x17 => {
                // LDC.L @Rm+, GBR
                self.gbr = self.read_u32_internal(bus, self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                Ok(3)
            }
            0x18 => {
                // SHLL8 Rn
                self.r[n] <<= 8;
                Ok(1)
            }
            0x19 => {
                // SHLR8 Rn
                self.r[n] >>= 8;
                Ok(1)
            }
            0x1A => {
                // LDS Rm, MACL
                self.macl = self.r[n];
                Ok(1)
            }
            0x1B => {
                // TAS.B @Rn
                let addr = self.r[n];
                let byte = self.read_u8_internal(bus, addr);
                self.set_t(byte == 0);
                self.write_u8_internal(bus, addr, byte | 0x80);
                Ok(4)
            }
            0x1E => {
                // LDC Rm, GBR
                self.gbr = self.r[n];
                Ok(1)
            }
            0x20 => {
                // SHAL Rn
                self.set_t((self.r[n] & 0x8000_0000) != 0);
                self.r[n] <<= 1;
                Ok(1)
            }
            0x21 => {
                // SHAR Rn
                self.set_t((self.r[n] & 1) != 0);
                self.r[n] = ((self.r[n] as i32) >> 1) as u32;
                Ok(1)
            }
            0x22 => {
                // STS.L PR, @-Rn
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], self.pr);
                Ok(2)
            }
            0x23 => {
                // STC.L VBR, @-Rn
                self.r[n] = self.r[n].wrapping_sub(4);
                self.write_u32_internal(bus, self.r[n], self.vbr);
                Ok(2)
            }
            0x24 => {
                // ROTCL Rn
                let old_t = self.sr & sr::T;
                self.set_t((self.r[n] & 0x8000_0000) != 0);
                self.r[n] = (self.r[n] << 1) | old_t;
                Ok(1)
            }
            0x25 => {
                // ROTCR Rn
                let old_t = self.sr & sr::T;
                self.set_t((self.r[n] & 1) != 0);
                self.r[n] = (self.r[n] >> 1) | (old_t << 31);
                Ok(1)
            }
            0x26 => {
                // LDS.L @Rm+, PR
                self.pr = self.read_u32_internal(bus, self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                Ok(2)
            }
            0x27 => {
                // LDC.L @Rm+, VBR
                self.vbr = self.read_u32_internal(bus, self.r[n]);
                self.r[n] = self.r[n].wrapping_add(4);
                Ok(3)
            }
            0x28 => {
                // SHLL16 Rn
                self.r[n] <<= 16;
                Ok(1)
            }
            0x29 => {
                // SHLR16 Rn
                self.r[n] >>= 16;
                Ok(1)
            }
            0x2A => {
                // LDS Rm, PR
                self.pr = self.r[n];
                Ok(1)
            }
            0x2B => {
                // JMP @Rm
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                self.set_delay_branch(self.r[n]);
                Ok(2)
            }
            0x2E => {
                // LDC Rm, VBR
                self.vbr = self.r[n];
                Ok(1)
            }
            _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
        }
    }

    fn exec_group_6<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        n: usize,
        m: usize,
    ) -> Result<u64, u64> {
        match op & 0x000F {
            0x0 => {
                // MOV.B @Rm, Rn
                self.r[n] = i32::from(self.read_u8_internal(bus, self.r[m]) as i8) as u32;
                Ok(1)
            }
            0x1 => {
                // MOV.W @Rm, Rn
                self.r[n] = i32::from(self.read_u16_internal(bus, self.r[m]) as i16) as u32;
                Ok(1)
            }
            0x2 => {
                // MOV.L @Rm, Rn
                self.r[n] = self.read_u32_internal(bus, self.r[m]);
                Ok(1)
            }
            0x3 => {
                // MOV Rm, Rn
                self.r[n] = self.r[m];
                Ok(1)
            }
            0x4 => {
                // MOV.B @Rm+, Rn
                let v = i32::from(self.read_u8_internal(bus, self.r[m]) as i8) as u32;
                self.r[m] = self.r[m].wrapping_add(1);
                self.r[n] = v;
                Ok(1)
            }
            0x5 => {
                // MOV.W @Rm+, Rn
                let v = i32::from(self.read_u16_internal(bus, self.r[m]) as i16) as u32;
                self.r[m] = self.r[m].wrapping_add(2);
                self.r[n] = v;
                Ok(1)
            }
            0x6 => {
                // MOV.L @Rm+, Rn
                let v = self.read_u32_internal(bus, self.r[m]);
                self.r[m] = self.r[m].wrapping_add(4);
                self.r[n] = v;
                Ok(1)
            }
            0x7 => {
                // NOT Rm, Rn
                self.r[n] = !self.r[m];
                Ok(1)
            }
            0x8 => {
                // SWAP.B Rm, Rn
                let v = self.r[m];
                self.r[n] = (v & 0xFFFF_0000) | ((v & 0x00FF) << 8) | ((v >> 8) & 0x00FF);
                Ok(1)
            }
            0x9 => {
                // SWAP.W Rm, Rn
                self.r[n] = self.r[m].rotate_right(16);
                Ok(1)
            }
            0xA => {
                // NEGC Rm, Rn
                let t = u32::from((self.sr & sr::T) != 0);
                let (d1, b1) = 0u32.overflowing_sub(self.r[m]);
                let (d2, b2) = d1.overflowing_sub(t);
                self.r[n] = d2;
                self.set_t(b1 || b2);
                Ok(1)
            }
            0xB => {
                // NEG Rm, Rn
                self.r[n] = 0u32.wrapping_sub(self.r[m]);
                Ok(1)
            }
            0xC => {
                // EXTU.B Rm, Rn
                self.r[n] = self.r[m] & 0x0000_00FF;
                Ok(1)
            }
            0xD => {
                // EXTU.W Rm, Rn
                self.r[n] = self.r[m] & 0x0000_FFFF;
                Ok(1)
            }
            0xE => {
                // EXTS.B Rm, Rn
                self.r[n] = i32::from(self.r[m] as i8) as u32;
                Ok(1)
            }
            0xF => {
                // EXTS.W Rm, Rn
                self.r[n] = i32::from(self.r[m] as i16) as u32;
                Ok(1)
            }
            _ => unreachable!(),
        }
    }

    fn exec_group_8<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        m: usize,
        instr_pc: u32,
        pc_plus_4: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        match (op >> 8) & 0x0F {
            0x0 => {
                // MOV.B R0, @(disp, Rm)
                let addr = self.r[m].wrapping_add(u32::from(op & 0x0F));
                self.write_u8_internal(bus, addr, self.r[0] as u8);
                Ok(1)
            }
            0x1 => {
                // MOV.W R0, @(disp*2, Rm)
                let addr = self.r[m].wrapping_add(u32::from(op & 0x0F) << 1);
                self.write_u16_internal(bus, addr, self.r[0] as u16);
                Ok(1)
            }
            0x4 => {
                // MOV.B @(disp, Rm), R0
                let addr = self.r[m].wrapping_add(u32::from(op & 0x0F));
                self.r[0] = i32::from(self.read_u8_internal(bus, addr) as i8) as u32;
                Ok(1)
            }
            0x5 => {
                // MOV.W @(disp*2, Rm), R0
                let addr = self.r[m].wrapping_add(u32::from(op & 0x0F) << 1);
                self.r[0] = i32::from(self.read_u16_internal(bus, addr) as i16) as u32;
                Ok(1)
            }
            0x8 => {
                // CMP/EQ #imm, R0
                let imm = i32::from((op & 0xFF) as i8) as u32;
                self.set_t(self.r[0] == imm);
                Ok(1)
            }
            0x9 => {
                // BT disp8 (no delay slot)
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                if (self.sr & sr::T) != 0 {
                    let disp = i32::from((op & 0xFF) as i8) as u32;
                    self.pc = pc_plus_4.wrapping_add(disp << 1);
                    Ok(3)
                } else {
                    Ok(1)
                }
            }
            0xB => {
                // BF disp8 (no delay slot)
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                if (self.sr & sr::T) == 0 {
                    let disp = i32::from((op & 0xFF) as i8) as u32;
                    self.pc = pc_plus_4.wrapping_add(disp << 1);
                    Ok(3)
                } else {
                    Ok(1)
                }
            }
            0xD => {
                // BT/S disp8 (delayed branch if taken)
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                if (self.sr & sr::T) != 0 {
                    let disp = i32::from((op & 0xFF) as i8) as u32;
                    self.set_delay_branch(pc_plus_4.wrapping_add(disp << 1));
                    Ok(2)
                } else {
                    Ok(1)
                }
            }
            0xF => {
                // BF/S disp8 (delayed branch if taken)
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                if (self.sr & sr::T) == 0 {
                    let disp = i32::from((op & 0xFF) as i8) as u32;
                    self.set_delay_branch(pc_plus_4.wrapping_add(disp << 1));
                    Ok(2)
                } else {
                    Ok(1)
                }
            }
            _ => self.raise_illegal(bus, instr_pc, in_delay_slot),
        }
    }

    fn exec_group_c<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
        instr_pc: u32,
        pc_plus_4: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        let imm = u32::from(op & 0xFF);
        match (op >> 8) & 0x0F {
            0x0 => {
                // MOV.B R0, @(disp, GBR)
                self.write_u8_internal(bus, self.gbr.wrapping_add(imm), self.r[0] as u8);
                Ok(1)
            }
            0x1 => {
                // MOV.W R0, @(disp*2, GBR)
                self.write_u16_internal(bus, self.gbr.wrapping_add(imm << 1), self.r[0] as u16);
                Ok(1)
            }
            0x2 => {
                // MOV.L R0, @(disp*4, GBR)
                self.write_u32_internal(bus, self.gbr.wrapping_add(imm << 2), self.r[0]);
                Ok(1)
            }
            0x3 => {
                // TRAPA #imm
                if in_delay_slot {
                    return self.raise_slot_illegal(bus, instr_pc);
                }
                self.take_exception_raw(bus, imm as u8, instr_pc.wrapping_add(2), None);
                Err(8)
            }
            0x4 => {
                // MOV.B @(disp, GBR), R0
                let v = self.read_u8_internal(bus, self.gbr.wrapping_add(imm));
                self.r[0] = i32::from(v as i8) as u32;
                Ok(1)
            }
            0x5 => {
                // MOV.W @(disp*2, GBR), R0
                let v = self.read_u16_internal(bus, self.gbr.wrapping_add(imm << 1));
                self.r[0] = i32::from(v as i16) as u32;
                Ok(1)
            }
            0x6 => {
                // MOV.L @(disp*4, GBR), R0
                self.r[0] = self.read_u32_internal(bus, self.gbr.wrapping_add(imm << 2));
                Ok(1)
            }
            0x7 => {
                // MOVA @(disp*4, PC), R0
                self.r[0] = (pc_plus_4 & !3).wrapping_add(imm << 2);
                Ok(1)
            }
            0x8 => {
                // TST #imm, R0
                self.set_t((self.r[0] & imm) == 0);
                Ok(1)
            }
            0x9 => {
                // AND #imm, R0
                self.r[0] &= imm;
                Ok(1)
            }
            0xA => {
                // XOR #imm, R0
                self.r[0] ^= imm;
                Ok(1)
            }
            0xB => {
                // OR #imm, R0
                self.r[0] |= imm;
                Ok(1)
            }
            0xC => {
                // TST.B #imm, @(R0, GBR)
                let addr = self.r[0].wrapping_add(self.gbr);
                let byte = self.read_u8_internal(bus, addr);
                self.set_t((byte & (imm as u8)) == 0);
                Ok(3)
            }
            0xD => {
                // AND.B #imm, @(R0, GBR)
                let addr = self.r[0].wrapping_add(self.gbr);
                let byte = self.read_u8_internal(bus, addr);
                self.write_u8_internal(bus, addr, byte & (imm as u8));
                Ok(3)
            }
            0xE => {
                // XOR.B #imm, @(R0, GBR)
                let addr = self.r[0].wrapping_add(self.gbr);
                let byte = self.read_u8_internal(bus, addr);
                self.write_u8_internal(bus, addr, byte ^ (imm as u8));
                Ok(3)
            }
            0xF => {
                // OR.B #imm, @(R0, GBR)
                let addr = self.r[0].wrapping_add(self.gbr);
                let byte = self.read_u8_internal(bus, addr);
                self.write_u8_internal(bus, addr, byte | (imm as u8));
                Ok(3)
            }
            _ => unreachable!(),
        }
    }

    /// Executes one non-restoring division step (`DIV1 Rm, Rn`).
    #[inline]
    fn exec_div1(&mut self, n: usize, m: usize) {
        let old_q = (self.sr & sr::Q) != 0;
        let m_flag = (self.sr & sr::M) != 0;
        let t_flag = (self.sr & sr::T) != 0;

        let mut q = (self.r[n] & 0x8000_0000) != 0;
        self.r[n] = (self.r[n] << 1) | u32::from(t_flag);

        let tmp0 = self.r[n];
        if !old_q {
            if !m_flag {
                let (res, borrow) = tmp0.overflowing_sub(self.r[m]);
                self.r[n] = res;
                q ^= borrow;
            } else {
                let (res, carry) = tmp0.overflowing_add(self.r[m]);
                self.r[n] = res;
                q = !(q ^ carry);
            }
        } else if !m_flag {
            let (res, carry) = tmp0.overflowing_add(self.r[m]);
            self.r[n] = res;
            q ^= carry;
        } else {
            let (res, borrow) = tmp0.overflowing_sub(self.r[m]);
            self.r[n] = res;
            q = !(q ^ borrow);
        }

        self.set_q(q);
        self.set_t(q == m_flag);
    }

    #[inline(always)]
    fn set_delay_branch(&mut self, target: u32) {
        self.delay_pc = target;
        self.in_delay_slot = true;
    }

    #[cold]
    #[inline(never)]
    fn raise_slot_illegal<B: Bus>(&mut self, bus: &mut B, instr_pc: u32) -> Result<u64, u64> {
        self.in_delay_slot = false;
        self.take_exception_raw(bus, vector::SLOT_ILLEGAL, instr_pc.wrapping_sub(2), None);
        Err(5)
    }

    #[cold]
    #[inline(never)]
    fn raise_illegal<B: Bus>(
        &mut self,
        bus: &mut B,
        instr_pc: u32,
        in_delay_slot: bool,
    ) -> Result<u64, u64> {
        if in_delay_slot {
            self.raise_slot_illegal(bus, instr_pc)
        } else {
            self.take_exception_raw(bus, vector::GENERAL_ILLEGAL, instr_pc, None);
            Err(5)
        }
    }
}
