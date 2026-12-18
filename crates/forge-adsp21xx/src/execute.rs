//! 24-bit instruction decoder, register file routing, and hardware loop sequencer for [`Adsp21xx`].

use crate::{Adsp21xx, Bus, LoopEntry, icntl, imask, mstat};

impl Adsp21xx {
    /// Read a 4-bit data register (`dreg` `0x0..=0xF`, group 0) from the active register bank.
    #[inline]
    pub(crate) fn read_dreg(&self, reg: u8) -> u16 {
        let r = self.regs();
        match reg & 0xF {
            0x0 => r.ax0,
            0x1 => r.ax1,
            0x2 => r.mx0,
            0x3 => r.mx1,
            0x4 => r.ay0,
            0x5 => r.ay1,
            0x6 => r.my0,
            0x7 => r.my1,
            0x8 => r.si,
            0x9 => i16::from(r.se) as u16,
            0xA => r.ar,
            0xB => r.mr0,
            0xC => r.mr1,
            0xD => i16::from(r.mr2 as i8) as u16,
            0xE => r.sr0,
            _ => r.sr1,
        }
    }

    /// Write a 4-bit data register (`dreg` `0x0..=0xF`, group 0) in the active register bank.
    #[inline]
    pub(crate) fn write_dreg(&mut self, reg: u8, val: u16) {
        let r = self.regs_mut();
        match reg & 0xF {
            0x0 => r.ax0 = val,
            0x1 => r.ax1 = val,
            0x2 => r.mx0 = val,
            0x3 => r.mx1 = val,
            0x4 => r.ay0 = val,
            0x5 => r.ay1 = val,
            0x6 => r.my0 = val,
            0x7 => r.my1 = val,
            0x8 => r.si = val,
            0x9 => r.se = val as i8,
            0xA => r.ar = val,
            0xB => r.mr0 = val,
            0xC => r.mr1 = val,
            0xD => r.mr2 = val as u8,
            0xE => r.sr0 = val,
            _ => r.sr1 = val,
        }
    }

    /// Read a register from any of the 4 register groups (`grp` `0..=3`, `reg` `0..=15`).
    pub(crate) fn read_reg(&mut self, grp: u8, reg: u8) -> u16 {
        match grp & 3 {
            0 => self.read_dreg(reg),
            1 => match reg & 0xF {
                0..=3 => self.i[usize::from(reg & 3)],
                4..=7 => self.m[usize::from(reg & 3)],
                8..=11 => self.l[usize::from(reg & 3)],
                12 => self.pmovlay,
                13 => self.dmovlay,
                _ => 0,
            },
            2 => match reg & 0xF {
                0..=3 => self.i[4 + usize::from(reg & 3)],
                4..=7 => self.m[4 + usize::from(reg & 3)],
                8..=11 => self.l[4 + usize::from(reg & 3)],
                _ => 0,
            },
            _ => match reg & 0xF {
                0 => u16::from(self.astat),
                1 => u16::from(self.mstat),
                2 => u16::from(self.sstat()),
                3 => u16::from(self.imask),
                4 => u16::from(self.icntl),
                5 => self.cntr,
                6 => i16::from(self.regs().sb) as u16,
                7 => u16::from(self.px),
                8 => self.periph.rx0,
                9 => self.periph.tx0,
                10 => self.periph.rx1,
                11 => self.periph.tx1,
                14 => self.pop_pc(), // TOPPCSTACK read pops PC stack
                _ => 0,
            },
        }
    }

    /// Write a register in any of the 4 register groups (`grp` `0..=3`, `reg` `0..=15`).
    pub(crate) fn write_reg(&mut self, grp: u8, reg: u8, val: u16) {
        match grp & 3 {
            0 => self.write_dreg(reg, val),
            1 => match reg & 0xF {
                0..=3 => self.i[usize::from(reg & 3)] = val & 0x3FFF,
                4..=7 => self.m[usize::from(reg & 3)] = val & 0x3FFF,
                8..=11 => self.l[usize::from(reg & 3)] = val & 0x3FFF,
                12 => self.pmovlay = val,
                13 => self.dmovlay = val,
                _ => {}
            },
            2 => match reg & 0xF {
                0..=3 => self.i[4 + usize::from(reg & 3)] = val & 0x3FFF,
                4..=7 => self.m[4 + usize::from(reg & 3)] = val & 0x3FFF,
                8..=11 => self.l[4 + usize::from(reg & 3)] = val & 0x3FFF,
                _ => {}
            },
            _ => match reg & 0xF {
                0 => self.astat = val as u8,
                1 => self.mstat = (val as u8) & mstat::MASK,
                2 => {} // SSTAT is read-only
                3 => self.imask = (val as u8) & imask::MASK,
                4 => self.icntl = (val as u8) & icntl::MASK,
                5 => {
                    // Loading CNTR pushes previous CNTR onto the Count stack.
                    self.push_count(self.cntr);
                    self.cntr = val & 0x3FFF;
                }
                6 => {
                    // Sign-extend 5-bit SB.
                    let sb = (((val as u8) << 3) as i8) >> 3;
                    self.regs_mut().sb = sb;
                }
                7 => self.px = val as u8,
                8 => self.periph.rx0 = val,
                9 => {
                    self.periph.tx0 = val;
                    self.periph.tx0_active = true;
                }
                10 => self.periph.rx1 = val,
                11 => {
                    self.periph.tx1 = val;
                    self.periph.tx1_active = true;
                }
                12 => {
                    // IFC: bits 5..0 clear pending IRQs; bits 13..8 force IRQs.
                    let clear = (val as u8) & imask::MASK;
                    let force = ((val >> 8) as u8) & imask::MASK;
                    self.irq_latch = (self.irq_latch & !clear) | force;
                }
                13 => {
                    // OWRCNTR: overwrite CNTR without pushing onto the Count stack.
                    self.cntr = val & 0x3FFF;
                }
                14 => self.push_pc(val), // TOPPCSTACK write pushes PC stack
                _ => {}
            },
        }
    }

    /// Fetch and execute one 24-bit instruction, then advance hardware `DO ... UNTIL` loops.
    pub(crate) fn execute_one<B: Bus>(&mut self, bus: &mut B) {
        let exec_pc = self.pc & 0x3FFF;
        let op = bus.read_pm(exec_pc) & 0x00FF_FFFF;
        let next_pc = exec_pc.wrapping_add(1) & 0x3FFF;
        self.pc = next_pc;

        let mut branched = false;
        let top_byte = ((op >> 16) & 0xFF) as u8;

        match top_byte {
            // Type 1: ALU/MAC + Dual DM & PM Read (bits 23..22 = 11)
            // Bits 21..20 = PM dest (AY0, AY1, MY0, MY1); bits 19..18 = DM dest (AX0, AX1, MX0, MX1).
            0xC0..=0xFF => {
                let dreg_pm = 4 + ((op >> 20) & 3) as u8; // AY0, AY1, MY0, MY1
                let dreg_dm = ((op >> 18) & 3) as u8; // AX0, AX1, MX0, MX1
                let amf = ((op >> 13) & 0x1F) as u8;
                let yop = ((op >> 11) & 3) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let i_pm = 4 + ((op >> 6) & 3) as usize;
                let m_pm = 4 + ((op >> 4) & 3) as usize;
                let i_dm = ((op >> 2) & 3) as usize;
                let m_dm = (op & 3) as usize;

                // Read both memories and perform ALU/MAC using pre-load register values.
                let dm_addr = self.dag_addr_and_modify(i_dm, m_dm);
                let pm_addr = self.dag_addr_and_modify(i_pm, m_pm);
                let dm_val = self.read_dm_mem(bus, dm_addr);
                let pm_word = bus.read_pm(pm_addr) & 0x00FF_FFFF;

                self.exec_alu_mac(false, amf, yop, xop);
                self.write_dreg(dreg_dm, dm_val);
                self.write_dreg(dreg_pm, (pm_word >> 8) as u16);
                self.px = (pm_word & 0xFF) as u8;
            }

            // Type 2: Immediate Data Memory Write DM(I, M) = imm16 (bits 23..21 = 101)
            0xA0..=0xBF => {
                let dag = usize::from(((op >> 20) & 1) as u8) * 4;
                let data = ((op >> 4) & 0xFFFF) as u16;
                let i_idx = dag + ((op >> 2) & 3) as usize;
                let m_idx = dag + (op & 3) as usize;
                let addr = self.dag_addr_and_modify(i_idx, m_idx);
                self.write_dm_mem(bus, addr, data);
            }

            // Type 3: Direct Data Memory Read/Write DM(addr14) (bits 23..21 = 100)
            0x80..=0x9F => {
                let is_write = ((op >> 20) & 1) != 0;
                let grp = ((op >> 18) & 3) as u8;
                let addr = ((op >> 4) & 0x3FFF) as u16;
                let reg = (op & 0xF) as u8;
                if is_write {
                    let val = self.read_reg(grp, reg);
                    self.write_dm_mem(bus, addr, val);
                } else {
                    let val = self.read_dm_mem(bus, addr);
                    self.write_reg(grp, reg, val);
                }
            }

            // Type 4: ALU/MAC + Indirect DM Read/Write (bits 23..21 = 011)
            0x60..=0x7F => {
                let dag = usize::from(((op >> 20) & 1) as u8) * 4;
                let is_write = ((op >> 19) & 1) != 0;
                let z_fb = ((op >> 18) & 1) != 0;
                let amf = ((op >> 13) & 0x1F) as u8;
                let yop = ((op >> 11) & 3) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let dreg = ((op >> 4) & 0xF) as u8;
                let i_idx = dag + ((op >> 2) & 3) as usize;
                let m_idx = dag + (op & 3) as usize;

                let addr = self.dag_addr_and_modify(i_idx, m_idx);
                if is_write {
                    let out_val = self.read_dreg(dreg);
                    self.exec_alu_mac(z_fb, amf, yop, xop);
                    self.write_dm_mem(bus, addr, out_val);
                } else {
                    let in_val = self.read_dm_mem(bus, addr);
                    self.exec_alu_mac(z_fb, amf, yop, xop);
                    self.write_dreg(dreg, in_val);
                }
            }

            // Type 5: ALU/MAC + Indirect PM Read/Write (bits 23..20 = 0101)
            0x50..=0x5F => {
                let is_write = ((op >> 19) & 1) != 0;
                let z_fb = ((op >> 18) & 1) != 0;
                let amf = ((op >> 13) & 0x1F) as u8;
                let yop = ((op >> 11) & 3) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let dreg = ((op >> 4) & 0xF) as u8;
                let i_idx = 4 + ((op >> 2) & 3) as usize;
                let m_idx = 4 + (op & 3) as usize;

                let addr = self.dag_addr_and_modify(i_idx, m_idx);
                if is_write {
                    let out_val = self.read_dreg(dreg);
                    let pm_word = (u32::from(out_val) << 8) | u32::from(self.px);
                    self.exec_alu_mac(z_fb, amf, yop, xop);
                    bus.write_pm(addr, pm_word);
                } else {
                    let pm_word = bus.read_pm(addr) & 0x00FF_FFFF;
                    self.exec_alu_mac(z_fb, amf, yop, xop);
                    self.write_dreg(dreg, (pm_word >> 8) as u16);
                    self.px = (pm_word & 0xFF) as u8;
                }
            }

            // Type 6: Load DREG Immediate (bits 23..20 = 0100)
            0x40..=0x4F => {
                let data = ((op >> 4) & 0xFFFF) as u16;
                let dreg = (op & 0xF) as u8;
                self.write_dreg(dreg, data);
            }

            // Type 7: Load Non-DREG Immediate (bits 23..20 = 0011)
            0x30..=0x3F => {
                let grp = ((op >> 18) & 3) as u8;
                let data = ((op >> 4) & 0x3FFF) as u16;
                let reg = (op & 0xF) as u8;
                self.write_reg(grp, reg, data);
            }

            // Type 8: ALU/MAC + Internal DREG Move (bits 23..19 = 00101; bits 7..4 = dst, 3..0 = src)
            0x28..=0x2F => {
                let z_fb = ((op >> 18) & 1) != 0;
                let amf = ((op >> 13) & 0x1F) as u8;
                let yop = ((op >> 11) & 3) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let dst = ((op >> 4) & 0xF) as u8;
                let src = (op & 0xF) as u8;

                let src_val = self.read_dreg(src);
                self.exec_alu_mac(z_fb, amf, yop, xop);
                self.write_dreg(dst, src_val);
            }

            // Type 9: Conditional ALU/MAC (bits 23..19 = 00100)
            0x20..=0x27 => {
                let z_fb = ((op >> 18) & 1) != 0;
                let amf = ((op >> 13) & 0x1F) as u8;
                let yop = ((op >> 11) & 3) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let cond = (op & 0xF) as u8;
                if self.eval_cond(cond) {
                    self.exec_alu_mac(z_fb, amf, yop, xop);
                }
            }

            // Type 10: Conditional Direct JUMP / CALL (bits 23..19 = 00011)
            0x18..=0x1F => {
                let is_call = ((op >> 18) & 1) != 0;
                let addr = ((op >> 4) & 0x3FFF) as u16;
                let cond = (op & 0xF) as u8;
                if self.eval_cond(cond) {
                    if is_call {
                        self.push_pc(next_pc);
                    }
                    self.pc = addr;
                    branched = true;
                    if !is_call && addr <= exec_pc {
                        self.jump_back = true;
                        self.spin.from = exec_pc;
                    }
                }
            }

            // Type 11: DO addr14 UNTIL term (bits 23..18 = 000101)
            0x14..=0x17 => {
                let end_addr = ((op >> 4) & 0x3FFF) as u16;
                let term = (op & 0xF) as u8;
                self.push_pc(next_pc);
                self.push_loop(LoopEntry { end_addr, cond: term });
            }

            // Type 12: Shift + Indirect DM Read/Write (bits 23..17 = 0001 001)
            0x12 | 0x13 => {
                let dag = usize::from(((op >> 16) & 1) as u8) * 4;
                let is_write = ((op >> 15) & 1) != 0;
                let sf = ((op >> 11) & 0xF) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let dreg = ((op >> 4) & 0xF) as u8;
                let i_idx = dag + ((op >> 2) & 3) as usize;
                let m_idx = dag + (op & 3) as usize;

                let addr = self.dag_addr_and_modify(i_idx, m_idx);
                if is_write {
                    let out_val = self.read_dreg(dreg);
                    self.exec_shift(sf, xop, None);
                    self.write_dm_mem(bus, addr, out_val);
                } else {
                    let in_val = self.read_dm_mem(bus, addr);
                    self.exec_shift(sf, xop, None);
                    self.write_dreg(dreg, in_val);
                }
            }

            // Type 13: Shift + Indirect PM Read/Write (bits 23..16 = 0001 0001)
            0x11 => {
                let is_write = ((op >> 15) & 1) != 0;
                let sf = ((op >> 11) & 0xF) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let dreg = ((op >> 4) & 0xF) as u8;
                let i_idx = 4 + ((op >> 2) & 3) as usize;
                let m_idx = 4 + (op & 3) as usize;

                let addr = self.dag_addr_and_modify(i_idx, m_idx);
                if is_write {
                    let out_val = self.read_dreg(dreg);
                    let pm_word = (u32::from(out_val) << 8) | u32::from(self.px);
                    self.exec_shift(sf, xop, None);
                    bus.write_pm(addr, pm_word);
                } else {
                    let pm_word = bus.read_pm(addr) & 0x00FF_FFFF;
                    self.exec_shift(sf, xop, None);
                    self.write_dreg(dreg, (pm_word >> 8) as u16);
                    self.px = (pm_word & 0xFF) as u8;
                }
            }

            // Type 14: Shift + Internal DREG Move (bits 23..15 = 0001 0000 0; bits 7..4 = dst, 3..0 = src)
            0x10 => {
                let sf = ((op >> 11) & 0xF) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let dst = ((op >> 4) & 0xF) as u8;
                let src = (op & 0xF) as u8;

                let src_val = self.read_dreg(src);
                self.exec_shift(sf, xop, None);
                self.write_dreg(dst, src_val);
            }

            // Type 15: Shift Immediate (bits 23..15 = 0000 1111 0)
            0x0F => {
                let sf = ((op >> 11) & 0xF) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let exp = (op & 0xFF) as i8;
                self.exec_shift(sf, xop, Some(exp));
            }

            // Type 16: Conditional Shift (bits 23..15 = 0000 1110 0)
            0x0E => {
                let sf = ((op >> 11) & 0xF) as u8;
                let xop = ((op >> 8) & 7) as u8;
                let cond = (op & 0xF) as u8;
                if self.eval_cond(cond) {
                    self.exec_shift(sf, xop, None);
                }
            }

            // Type 17: Internal Register-to-Register Move (all groups, bits 23..12 = 0000 1101 0000)
            // Bits 11..10 = dgp, 9..8 = sgp, 7..4 = dst, 3..0 = src.
            0x0D => {
                let dgp = ((op >> 10) & 3) as u8;
                let sgp = ((op >> 8) & 3) as u8;
                let dst = ((op >> 4) & 0xF) as u8;
                let src = (op & 0xF) as u8;
                let val = self.read_reg(sgp, src);
                self.write_reg(dgp, dst, val);
            }

            // Type 18: Mode Control (ENA / DIS, bits 23..16 = 0000 1100)
            0x0C => {
                self.apply_mode_pair(((op >> 14) & 3) as u8, mstat::TIMER);
                self.apply_mode_pair(((op >> 12) & 3) as u8, mstat::M_MODE);
                self.apply_mode_pair(((op >> 10) & 3) as u8, mstat::AR_SAT);
                self.apply_mode_pair(((op >> 8) & 3) as u8, mstat::AV_LATCH);
                self.apply_mode_pair(((op >> 6) & 3) as u8, mstat::BIT_REV);
                self.apply_mode_pair(((op >> 4) & 3) as u8, mstat::SEC_REG);
                self.apply_mode_pair(((op >> 2) & 3) as u8, mstat::GO_MODE);
            }

            // Type 19: Conditional Indirect JUMP / CALL (I4..I7)
            0x0B => {
                let i_idx = 4 + ((op >> 6) & 3) as usize;
                let is_call = ((op >> 4) & 1) != 0;
                let cond = (op & 0xF) as u8;
                if self.eval_cond(cond) {
                    let target = self.i[i_idx] & 0x3FFF;
                    if is_call {
                        self.push_pc(next_pc);
                    }
                    self.pc = target;
                    branched = true;
                }
            }

            // Type 20: Conditional Return (RTS / RTI)
            0x0A => {
                let is_rti = ((op >> 4) & 1) != 0;
                let cond = (op & 0xF) as u8;
                if self.eval_cond(cond) {
                    self.pc = self.pop_pc();
                    if is_rti {
                        self.pop_status();
                    }
                    branched = true;
                }
            }

            // Type 21: MODIFY (Ix, My)
            0x09 => {
                let dag = usize::from(((op >> 4) & 1) as u8) * 4;
                let i_idx = dag + ((op >> 2) & 3) as usize;
                let m_idx = dag + (op & 3) as usize;
                let _ = self.dag_modify(i_idx, m_idx);
            }

            // Type 23: DIVQ X
            0x07 => {
                let xop = ((op >> 8) & 7) as u8;
                self.exec_divq(xop);
            }

            // Type 24: DIVS Y, X
            0x06 => {
                let yop = ((op >> 11) & 3) as u8;
                let xop = ((op >> 8) & 7) as u8;
                self.exec_divs(yop, xop);
            }

            // Type 25: IF MV SAT MR
            0x05 => {
                self.exec_sat_mr();
            }

            // Type 26: Stack Control (PUSH/POP STS, POP CNTR, POP LOOP, POP PC)
            0x04 => {
                if (op & 0x10) != 0 {
                    let _ = self.pop_pc();
                }
                if (op & 0x08) != 0 {
                    self.pop_loop();
                }
                if (op & 0x04) != 0 {
                    self.cntr = self.pop_count();
                }
                match op & 0x03 {
                    0x02 => self.push_status(),
                    0x03 => self.pop_status(),
                    _ => {}
                }
            }

            // Type 28/29: TRAP
            0x03 => {
                self.trapped = true;
            }

            // Type 31: IDLE (0x02_8000) and Flag Out control (0x02_00xx)
            0x02 => {
                if (op & 0x8000) != 0 {
                    self.idle = true;
                } else {
                    let old = self.flag_pins;
                    self.apply_flag_pair(((op >> 4) & 3) as u8, 1 << 2);
                    self.apply_flag_pair(((op >> 2) & 3) as u8, 1 << 1);
                    self.apply_flag_pair((op & 3) as u8, 1 << 0);
                    if self.flag_pins != old {
                        bus.flag_out(self.flag_pins);
                    }
                }
            }

            // Type 30: NOP (0x00_0000) and reserved
            _ => {}
        }

        // Zero-overhead hardware DO ... UNTIL loop check at end-of-loop address.
        if !branched {
            while self.loop_sp > 0 {
                let top = self.loop_stack[usize::from(self.loop_sp - 1)];
                if exec_pc != top.end_addr {
                    break;
                }
                let term_code = top.cond;
                if self.eval_term(term_code) {
                    // Loop terminates: pop loop stack, PC stack, and Count stack if CE.
                    self.pop_loop();
                    let _ = self.pop_pc();
                    if (term_code & 0xF) == 0xE {
                        self.cntr = self.pop_count();
                    }
                } else {
                    // Continue loop: jump back to start address on top of PC stack.
                    self.pc = self.peek_pc();
                    self.nop_loop = op == 0 && self.pc == exec_pc && (term_code & 0xF) == 0xE;
                    break;
                }
            }
        }
    }

    #[inline]
    fn apply_mode_pair(&mut self, pair: u8, bit: u8) {
        match pair {
            0b10 => self.mstat &= !bit,
            0b11 => self.mstat |= bit,
            _ => {}
        }
    }

    #[inline]
    fn apply_flag_pair(&mut self, pair: u8, bit: u8) {
        match pair {
            0b01 => self.flag_pins ^= bit,
            0b10 => self.flag_pins &= !bit,
            0b11 => self.flag_pins |= bit,
            _ => {}
        }
    }
}
