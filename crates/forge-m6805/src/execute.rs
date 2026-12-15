//! HMOS M6805 instruction decoder and execution engine.
//!
//! Cycle counts match the HMOS columns of the *Motorola M6805 HMOS / M146805 CMOS Family
//! Microcomputer / Microprocessor User's Manual* (M6805UM).

use crate::{Bus, Cpu, alu, cc};

impl Cpu {
    /// Executes one decoded opcode `op` whose opcode fetch occupied 1 cycle starting at `start`.
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, op: u8, start: u64) {
        let mask = self.model.addr_mask();
        match op {
            // 0x00..=0x0F: BRSET n, dir, rel (even) / BRCLR n, dir, rel (odd) - 10 cycles.
            0x00..=0x0F => {
                let bit = (op >> 1) & 7;
                let is_clr = (op & 1) != 0;
                let dir = u16::from(self.fetch_operand(bus));
                let rel = self.fetch_operand(bus) as i8;
                let val = self.read_byte(bus, dir);
                let tested = (val & (1u8 << bit)) != 0;
                alu::set_c(&mut self.cc, tested);
                if tested != is_clr {
                    self.pc = self.pc.wrapping_add(rel as u16) & mask;
                }
                self.finish_cycles(bus, start, 10);
            }

            // 0x10..=0x1F: BSET n, dir (even) / BCLR n, dir (odd) - 7 cycles.
            0x10..=0x1F => {
                let bit = (op >> 1) & 7;
                let is_clr = (op & 1) != 0;
                let dir = u16::from(self.fetch_operand(bus));
                let val = self.read_byte(bus, dir);
                let new_val = if is_clr { val & !(1u8 << bit) } else { val | (1u8 << bit) };
                self.tick_to(bus, start + 6);
                self.write_byte(bus, dir, new_val);
            }

            // 0x20..=0x2F: Relative branches - 4 cycles (taken or untaken).
            0x20..=0x2F => {
                let rel = self.fetch_operand(bus) as i8;
                let take = match op {
                    0x20 => true,                               // BRA
                    0x21 => false,                              // BRN
                    0x22 => (self.cc & (cc::C | cc::Z)) == 0,   // BHI
                    0x23 => (self.cc & (cc::C | cc::Z)) != 0,   // BLS
                    0x24 => (self.cc & cc::C) == 0,             // BCC / BHS
                    0x25 => (self.cc & cc::C) != 0,             // BCS / BLO
                    0x26 => (self.cc & cc::Z) == 0,             // BNE
                    0x27 => (self.cc & cc::Z) != 0,             // BEQ
                    0x28 => (self.cc & cc::H) == 0,             // BHCC
                    0x29 => (self.cc & cc::H) != 0,             // BHCS
                    0x2A => (self.cc & cc::N) == 0,             // BPL
                    0x2B => (self.cc & cc::N) != 0,             // BMI
                    0x2C => (self.cc & cc::I) == 0,             // BMC
                    0x2D => (self.cc & cc::I) != 0,             // BMS
                    0x2E => self.sample_irq(bus, self.cycles),  // BIL (/INT low)
                    0x2F => !self.sample_irq(bus, self.cycles), // BIH (/INT high)
                    _ => unreachable!(),
                };
                if take {
                    self.pc = self.pc.wrapping_add(rel as u16) & mask;
                }
                self.finish_cycles(bus, start, 4);
            }

            // 0x30..=0x3F: Direct Read-Modify-Write (6 cycles; TST 0x3D is 4 cycles).
            0x30..=0x3F => {
                if !is_rmw_low(op & 0x0F) {
                    self.finish_cycles(bus, start, 2);
                    return;
                }
                let dir = u16::from(self.fetch_operand(bus));
                self.exec_rmw_mem(bus, op & 0x0F, dir, start, 6, 4);
            }

            // 0x40..=0x4F: Inherent A Read-Modify-Write (4 cycles).
            0x40..=0x4F => {
                if !is_rmw_low(op & 0x0F) {
                    self.finish_cycles(bus, start, 2);
                    return;
                }
                self.a = self.apply_rmw(op & 0x0F, self.a);
                self.finish_cycles(bus, start, 4);
            }

            // 0x50..=0x5F: Inherent X Read-Modify-Write (4 cycles).
            0x50..=0x5F => {
                if !is_rmw_low(op & 0x0F) {
                    self.finish_cycles(bus, start, 2);
                    return;
                }
                self.x = self.apply_rmw(op & 0x0F, self.x);
                self.finish_cycles(bus, start, 4);
            }

            // 0x60..=0x6F: Indexed 8-bit offset Read-Modify-Write (7 cycles; TST 0x6D is 5 cycles).
            0x60..=0x6F => {
                if !is_rmw_low(op & 0x0F) {
                    self.finish_cycles(bus, start, 2);
                    return;
                }
                let offset = self.fetch_operand(bus);
                let ea = (u16::from(offset) + u16::from(self.x)) & mask;
                self.exec_rmw_mem(bus, op & 0x0F, ea, start, 7, 5);
            }

            // 0x70..=0x7F: Indexed no-offset Read-Modify-Write (6 cycles; TST 0x7D is 4 cycles).
            0x70..=0x7F => {
                if !is_rmw_low(op & 0x0F) {
                    self.finish_cycles(bus, start, 2);
                    return;
                }
                let ea = u16::from(self.x);
                self.exec_rmw_mem(bus, op & 0x0F, ea, start, 6, 4);
            }

            // 0x80..=0x9F: Control and Inherent instructions.
            0x80 => {
                // RTI - 9 cycles: pull CC, A, X, PCH, PCL.
                self.tick_to(bus, start + 4);
                self.cc = self.pull(bus) | cc::FIXED;
                self.a = self.pull(bus);
                self.x = self.pull(bus);
                let pch = self.pull(bus);
                let pcl = self.pull(bus);
                self.pc = u16::from_be_bytes([pch, pcl]) & mask;
            }
            0x81 => {
                // RTS - 6 cycles: pull PCH, PCL.
                self.tick_to(bus, start + 4);
                let pch = self.pull(bus);
                let pcl = self.pull(bus);
                self.pc = u16::from_be_bytes([pch, pcl]) & mask;
            }
            0x83 => {
                // SWI - 11 cycles: push PCL, PCH, X, A, CC; set I = 1; load SWI vector.
                let vec = self.model.vec_swi();
                self.enter_interrupt(bus, vec, start);
            }
            0x97 => {
                // TAX - 2 cycles.
                self.x = self.a;
                self.finish_cycles(bus, start, 2);
            }
            0x98 => {
                // CLC - 2 cycles.
                self.cc = (self.cc & !cc::C) | cc::FIXED;
                self.finish_cycles(bus, start, 2);
            }
            0x99 => {
                // SEC - 2 cycles.
                self.cc = (self.cc | cc::C) | cc::FIXED;
                self.finish_cycles(bus, start, 2);
            }
            0x9A => {
                // CLI - 2 cycles.
                self.cc = (self.cc & !cc::I) | cc::FIXED;
                self.finish_cycles(bus, start, 2);
            }
            0x9B => {
                // SEI - 2 cycles.
                self.cc = (self.cc | cc::I) | cc::FIXED;
                self.finish_cycles(bus, start, 2);
            }
            0x9C => {
                // RSP - 2 cycles.
                self.sp = 0x7F;
                self.finish_cycles(bus, start, 2);
            }
            0x9D => {
                // NOP - 2 cycles.
                self.finish_cycles(bus, start, 2);
            }
            0x9F => {
                // TXA - 2 cycles.
                self.a = self.x;
                self.finish_cycles(bus, start, 2);
            }
            0x82 | 0x84..=0x96 | 0x9E => {
                // Unimplemented opcodes on HMOS M6805: treat safely as 2-cycle NOP.
                self.finish_cycles(bus, start, 2);
            }

            // 0xA0..=0xAF: Immediate (2 cycles) and BSR (0xAD, 8 cycles).
            0xA0..=0xAF => match op & 0x0F {
                0x07 | 0x0C | 0x0F => {
                    // STA/JMP/STX have no immediate form.
                    self.finish_cycles(bus, start, 2);
                }
                0x0D => {
                    // BSR rel - 8 cycles: push PCL, PCH; PC += rel.
                    let rel = self.fetch_operand(bus) as i8;
                    let ret = self.pc;
                    self.tick_to(bus, start + 6);
                    self.push(bus, ret as u8);
                    self.push(bus, (ret >> 8) as u8);
                    self.pc = ret.wrapping_add(rel as u16) & mask;
                }
                low => {
                    let imm = self.fetch_operand(bus);
                    self.apply_reg_read(low, imm);
                    self.finish_cycles(bus, start, 2);
                }
            },

            // 0xB0..=0xBF: Direct (read=4, write=5, JMP=3, JSR=7).
            0xB0..=0xBF => {
                let ea = u16::from(self.fetch_operand(bus));
                self.exec_reg_mem(bus, op & 0x0F, ea, start, 4, 5, 3, 7);
            }

            // 0xC0..=0xCF: Extended (read=5, write=6, JMP=4, JSR=8).
            0xC0..=0xCF => {
                let hi = self.fetch_operand(bus);
                let lo = self.fetch_operand(bus);
                let ea = u16::from_be_bytes([hi, lo]) & mask;
                self.exec_reg_mem(bus, op & 0x0F, ea, start, 5, 6, 4, 8);
            }

            // 0xD0..=0xDF: Indexed 16-bit offset (read=6, write=7, JMP=5, JSR=9).
            0xD0..=0xDF => {
                let hi = self.fetch_operand(bus);
                let lo = self.fetch_operand(bus);
                let base = u16::from_be_bytes([hi, lo]);
                let ea = base.wrapping_add(u16::from(self.x)) & mask;
                self.exec_reg_mem(bus, op & 0x0F, ea, start, 6, 7, 5, 9);
            }

            // 0xE0..=0xEF: Indexed 8-bit offset (read=5, write=6, JMP=4, JSR=8).
            0xE0..=0xEF => {
                let offset = self.fetch_operand(bus);
                let ea = (u16::from(offset) + u16::from(self.x)) & mask;
                self.exec_reg_mem(bus, op & 0x0F, ea, start, 5, 6, 4, 8);
            }

            // 0xF0..=0xFF: Indexed no-offset (read=4, write=5, JMP=3, JSR=7).
            0xF0..=0xFF => {
                let ea = u16::from(self.x);
                self.exec_reg_mem(bus, op & 0x0F, ea, start, 4, 5, 3, 7);
            }
        }
    }

    /// Executes a memory-targeted RMW or `TST` instruction.
    #[inline(always)]
    fn exec_rmw_mem(
        &mut self,
        bus: &mut impl Bus,
        low: u8,
        ea: u16,
        start: u64,
        rmw_cycles: u64,
        tst_cycles: u64,
    ) {
        if low == 0x0D {
            // TST: read only, no write-back.
            self.tick_to(bus, start + tst_cycles - 1);
            let val = self.read_byte(bus, ea);
            alu::tst(&mut self.cc, val);
            return;
        }
        if low == 0x0F {
            // CLR: writes 0, sets N=0 Z=1, C unchanged.
            let res = alu::clr(&mut self.cc);
            self.tick_to(bus, start + rmw_cycles - 1);
            self.write_byte(bus, ea, res);
            return;
        }
        let val = self.read_byte(bus, ea);
        let res = self.apply_rmw(low, val);
        self.tick_to(bus, start + rmw_cycles - 1);
        self.write_byte(bus, ea, res);
    }

    /// Applies an RMW operation `low` to `value`, updating `CC` and returning the new value.
    #[inline(always)]
    fn apply_rmw(&mut self, low: u8, value: u8) -> u8 {
        match low {
            0x00 => alu::neg(&mut self.cc, value),
            0x03 => alu::com(&mut self.cc, value),
            0x04 => alu::lsr(&mut self.cc, value),
            0x06 => alu::ror(&mut self.cc, value),
            0x07 => alu::asr(&mut self.cc, value),
            0x08 => alu::asl(&mut self.cc, value),
            0x09 => alu::rol(&mut self.cc, value),
            0x0A => alu::dec(&mut self.cc, value),
            0x0C => alu::inc(&mut self.cc, value),
            0x0D => {
                alu::tst(&mut self.cc, value);
                value
            }
            0x0F => alu::clr(&mut self.cc),
            _ => unreachable!(),
        }
    }

    /// Executes a register/memory instruction (`0xB0..=0xFF`) with effective address `ea`.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn exec_reg_mem(
        &mut self,
        bus: &mut impl Bus,
        low: u8,
        ea: u16,
        start: u64,
        read_cycles: u64,
        write_cycles: u64,
        jmp_cycles: u64,
        jsr_cycles: u64,
    ) {
        match low {
            0x07 => {
                // STA
                alu::set_nz(&mut self.cc, self.a);
                self.tick_to(bus, start + write_cycles - 1);
                self.write_byte(bus, ea, self.a);
            }
            0x0C => {
                // JMP
                self.pc = ea & self.model.addr_mask();
                self.finish_cycles(bus, start, jmp_cycles);
            }
            0x0D => {
                // JSR: push PCL, PCH; PC = EA.
                let ret = self.pc;
                self.tick_to(bus, start + jsr_cycles - 2);
                self.push(bus, ret as u8);
                self.push(bus, (ret >> 8) as u8);
                self.pc = ea & self.model.addr_mask();
            }
            0x0F => {
                // STX
                alu::set_nz(&mut self.cc, self.x);
                self.tick_to(bus, start + write_cycles - 1);
                self.write_byte(bus, ea, self.x);
            }
            _ => {
                self.tick_to(bus, start + read_cycles - 1);
                let val = self.read_byte(bus, ea);
                self.apply_reg_read(low, val);
            }
        }
    }

    /// Applies a register/memory read ALU operation (`low` in `0x0..=0xE`, excluding `7,C,D,F`).
    #[inline(always)]
    fn apply_reg_read(&mut self, low: u8, val: u8) {
        match low {
            0x00 => self.a = alu::sub(&mut self.cc, self.a, val), // SUB
            0x01 => {
                let _ = alu::sub(&mut self.cc, self.a, val); // CMP
            }
            0x02 => self.a = alu::sbc(&mut self.cc, self.a, val), // SBC
            0x03 => {
                let _ = alu::sub(&mut self.cc, self.x, val); // CPX
            }
            0x04 => {
                self.a &= val; // AND
                alu::set_nz(&mut self.cc, self.a);
            }
            0x05 => {
                alu::set_nz(&mut self.cc, self.a & val); // BIT
            }
            0x06 => {
                self.a = val; // LDA
                alu::set_nz(&mut self.cc, self.a);
            }
            0x08 => {
                self.a ^= val; // EOR
                alu::set_nz(&mut self.cc, self.a);
            }
            0x09 => self.a = alu::adc(&mut self.cc, self.a, val), // ADC
            0x0A => {
                self.a |= val; // ORA
                alu::set_nz(&mut self.cc, self.a);
            }
            0x0B => self.a = alu::add(&mut self.cc, self.a, val), // ADD
            0x0E => {
                self.x = val; // LDX
                alu::set_nz(&mut self.cc, self.x);
            }
            _ => unreachable!(),
        }
    }

    /// Enters an interrupt (`SWI`, external `INT`, or `TIMER`/`INT2`), taking 11 cycles from
    /// `start`.
    ///
    /// Stack frame push order: `PCL`, `PCH`, `X`, `A`, `CC`. Then sets `CC.I = 1` and loads
    /// the big-endian vector from `[vec, vec + 1]` masked to the model's address width.
    pub(crate) fn enter_interrupt(&mut self, bus: &mut impl Bus, vector: u16, start: u64) {
        let mask = self.model.addr_mask();
        let pc = self.pc & mask;
        let saved_cc = self.cc | cc::FIXED;
        self.tick_to(bus, start + 4);
        self.push(bus, pc as u8);
        self.push(bus, (pc >> 8) as u8);
        self.push(bus, self.x);
        self.push(bus, self.a);
        self.push(bus, saved_cc);
        self.cc = saved_cc | cc::I;
        let hi = self.read_byte(bus, vector);
        let lo = self.read_byte(bus, vector.wrapping_add(1) & mask);
        self.pc = u16::from_be_bytes([hi, lo]) & mask;
    }

    /// Advances the CPU and timer to `start + total`.
    #[inline(always)]
    fn finish_cycles(&mut self, bus: &mut impl Bus, start: u64, total: u64) {
        self.tick_to(bus, start + total);
    }
}

/// Returns true if low nibble `low` is a valid RMW/TST operation in columns `0x30..=0x7F`.
#[inline(always)]
const fn is_rmw_low(low: u8) -> bool {
    matches!(low, 0x00 | 0x03 | 0x04 | 0x06 | 0x07 | 0x08 | 0x09 | 0x0A | 0x0C | 0x0D | 0x0F)
}
