//! Signetics 2650 instruction execution, addressing modes, and interrupt entry.
//!
//! Addressing rules, opcode map, and processor cycle counts follow the *Signetics 2650
//! Microprocessor Manual* (2650 / 2650A timing: 1 processor cycle = 3 clock periods).

use crate::{Bus, Cpu, alu, psl, psu};

/// Increments a 15-bit address within its current 8 KB page (bits 14..13 preserved, bits 12..0
/// wrap modulo `0x2000`).
#[inline(always)]
pub(crate) const fn page_inc(address: u16) -> u16 {
    (address & 0x6000) | (address.wrapping_add(1) & 0x1FFF)
}

/// Adds a 16-bit offset (signed or unsigned) to a 15-bit address, wrapping within the address's
/// current 8 KB page (bits 14..13 preserved).
#[inline(always)]
pub(crate) const fn page_add(address: u16, delta: u16) -> u16 {
    (address & 0x6000) | (address.wrapping_add(delta) & 0x1FFF)
}

/// Sign-extends the low 7 bits (bits 6..0) of a relative displacement byte to `u16`.
#[inline(always)]
pub(crate) const fn sext7(byte: u8) -> u16 {
    (((byte << 1) as i8) >> 1) as i16 as u16
}

impl Cpu {
    /// Fetches the opcode byte at `self.pc`, advancing `self.pc` within its current 8 KB page.
    #[inline(always)]
    pub(crate) fn fetch_opcode(&mut self, bus: &mut impl Bus, at: u64) -> u8 {
        let addr = self.pc & 0x7FFF;
        let byte = bus.fetch(addr, at);
        self.pc = page_inc(addr);
        byte
    }

    /// Fetches an operand byte at `self.pc`, advancing `self.pc` within its current 8 KB page.
    #[inline(always)]
    fn fetch_operand(&mut self, bus: &mut impl Bus, at: u64) -> u8 {
        let addr = self.pc & 0x7FFF;
        let byte = bus.read(addr, at);
        self.pc = page_inc(addr);
        byte
    }

    /// Reads a 15-bit big-endian indirect pointer at `ptr` and `page_inc(ptr)`, consuming 2
    /// processor cycles (`at` and `at + 1`). Bit 7 of the high byte is ignored (the 2650 supports
    /// single-level indirection only).
    #[inline(always)]
    fn read_indirect(&self, bus: &mut impl Bus, ptr: u16, at: u64) -> u16 {
        let hi = bus.read(ptr, at);
        let lo = bus.read(page_inc(ptr), at + 1);
        (u16::from(hi & 0x7F) << 8) | u16::from(lo)
    }

    /// Pushes `address` onto the 8-level Return Address Stack (`RAS[SP] = address`, then
    /// `SP = (SP + 1) & 7`).
    #[inline(always)]
    fn push_ras(&mut self, address: u16) {
        let sp = usize::from(self.psu & psu::SP_MASK);
        self.ras[sp] = address & 0x7FFF;
        let next_sp = ((sp + 1) & 7) as u8;
        self.psu = (self.psu & !psu::SP_MASK) | next_sp;
    }

    /// Pops a 15-bit address from the 8-level Return Address Stack (`SP = (SP - 1) & 7`, then
    /// reads `RAS[SP]`).
    #[inline(always)]
    fn pop_ras(&mut self) -> u16 {
        let sp = (self.psu & psu::SP_MASK).wrapping_sub(1) & 7;
        self.psu = (self.psu & !psu::SP_MASK) | sp;
        self.ras[usize::from(sp)] & 0x7FFF
    }

    /// Reads `PSU` with the live external `Sense` input pin sampled into bit 7.
    #[inline(always)]
    fn sample_psu(&self, bus: &mut impl Bus, at: u64) -> u8 {
        let sense = u8::from(bus.sense(at)) << 7;
        (self.psu & psu::WRITABLE_MASK) | sense
    }

    /// Evaluates whether a 2-bit condition field `cond` (`0..=3`) is true for `RETC`/`RETE`/
    /// `BCTR`/`BCTA`/`BSTR`/`BSTA` (`3` is unconditional).
    #[inline(always)]
    const fn cond_true(&self, cond: u8) -> bool {
        cond == 3 || ((self.psl & psl::CC_MASK) >> psl::CC_SHIFT) == cond
    }

    /// Evaluates whether a 2-bit condition field `cond` (`0..=2`) is false for `BCFR`/`BCFA`/
    /// `BSFR`/`BSFA`.
    #[inline(always)]
    const fn cond_false(&self, cond: u8) -> bool {
        ((self.psl & psl::CC_MASK) >> psl::CC_SHIFT) != cond
    }

    /// Resolves a relative data operand address (`LODR`, `STRR`, `EORR`, `ANDR`, `IORR`, `ADDR`,
    /// `SUBR`, `COMR`), returning `(effective_address, extra_cycles)`.
    ///
    /// Base instruction timing is 3 processor cycles (1 opcode + 1 disp + 1 data access), plus 2
    /// cycles when indirect (`disp_byte & 0x80 != 0`).
    #[inline(always)]
    fn resolve_relative_data(&mut self, bus: &mut impl Bus, start: u64) -> (u16, u64) {
        let disp = self.fetch_operand(bus, start + 1);
        let base = page_add(self.pc, sext7(disp));
        if (disp & 0x80) != 0 {
            let ea = self.read_indirect(bus, base, start + 2);
            (ea, 2)
        } else {
            (base, 0)
        }
    }

    /// Resolves an absolute data operand address (`LODA`, `STRA`, `EORA`, `ANDA`, `IORA`, `ADDA`,
    /// `SUBA`, `COMA`), returning `(target_or_source_reg, effective_address, extra_cycles)`.
    ///
    /// - Direct address uses the current 8 KB page (`PC[14:13]`) + 13-bit operand offset.
    /// - If indirect (`hi & 0x80 != 0`), reads a 15-bit pointer first (post-indexed indirection),
    ///   adding 2 processor cycles.
    /// - If indexed (`ic = (hi >> 5) & 3 != 0`), register `op & 3` is the index register (updated
    ///   before indexing for `ic == 1` auto-inc or `ic == 2` auto-dec, without modifying `CC` or
    ///   flags), added within the base address's 8 KB page, and the target/source register becomes
    ///   `R0`.
    #[inline(always)]
    fn resolve_absolute_data(&mut self, bus: &mut impl Bus, op: u8, start: u64) -> (u8, u16, u64) {
        let hi = self.fetch_operand(bus, start + 1);
        let lo = self.fetch_operand(bus, start + 2);
        let addr13 = (u16::from(hi & 0x1F) << 8) | u16::from(lo);
        let mut ea = (self.pc & 0x6000) | addr13;
        let extra = if (hi & 0x80) != 0 {
            ea = self.read_indirect(bus, ea, start + 3);
            2
        } else {
            0
        };
        let ic = (hi >> 5) & 0x03;
        let reg_field = op & 3;
        if ic == 0 {
            (reg_field, ea, extra)
        } else {
            let idx = match ic {
                1 => {
                    let v = self.reg(reg_field).wrapping_add(1);
                    self.set_reg(reg_field, v);
                    v
                }
                2 => {
                    let v = self.reg(reg_field).wrapping_sub(1);
                    self.set_reg(reg_field, v);
                    v
                }
                _ => self.reg(reg_field),
            };
            ea = page_add(ea, u16::from(idx));
            (0, ea, extra)
        }
    }

    /// Executes a relative branch or subroutine call (`BCTR`, `BCFR`, `BRNR`, `BIRR`, `BDRR`,
    /// `BSTR`, `BSFR`, `BSNR`).
    ///
    /// Base timing is 3 processor cycles, plus 2 cycles when taken and indirect.
    #[inline(always)]
    fn branch_relative(
        &mut self,
        bus: &mut impl Bus,
        start: u64,
        take: bool,
        subroutine: bool,
    ) -> u64 {
        let disp = self.fetch_operand(bus, start + 1);
        if !take {
            return 3;
        }
        let mut target = page_add(self.pc, sext7(disp));
        let extra = if (disp & 0x80) != 0 {
            target = self.read_indirect(bus, target, start + 2);
            2
        } else {
            0
        };
        if subroutine {
            self.push_ras(self.pc);
        }
        self.pc = target;
        3 + extra
    }

    /// Executes an absolute branch or subroutine call (`BCTA`, `BCFA`, `BRNA`, `BIRA`, `BDRA`,
    /// `BSTA`, `BSFA`, `BSNA`).
    ///
    /// Base timing is 3 processor cycles, plus 2 cycles when taken and indirect.
    #[inline(always)]
    fn branch_absolute(
        &mut self,
        bus: &mut impl Bus,
        start: u64,
        take: bool,
        subroutine: bool,
    ) -> u64 {
        let hi = self.fetch_operand(bus, start + 1);
        let lo = self.fetch_operand(bus, start + 2);
        if !take {
            return 3;
        }
        let mut target = (u16::from(hi & 0x7F) << 8) | u16::from(lo);
        let extra = if (hi & 0x80) != 0 {
            target = self.read_indirect(bus, target, start + 3);
            2
        } else {
            0
        };
        if subroutine {
            self.push_ras(self.pc);
        }
        self.pc = target;
        3 + extra
    }

    /// Executes a zero-page relative branch or subroutine call (`ZBRR`, `ZBSR`).
    ///
    /// Relative to address `0x0000` in page 0 (`0x0000..=0x007F` or `0x1F80..=0x1FFF`), with
    /// optional single-level indirection across all 4 pages.
    #[inline(always)]
    fn branch_zero_page(&mut self, bus: &mut impl Bus, start: u64, subroutine: bool) -> u64 {
        let disp = self.fetch_operand(bus, start + 1);
        let mut target = sext7(disp) & 0x1FFF;
        let extra = if (disp & 0x80) != 0 {
            target = self.read_indirect(bus, target, start + 2);
            2
        } else {
            0
        };
        if subroutine {
            self.push_ras(self.pc);
        }
        self.pc = target;
        3 + extra
    }

    /// Executes an indexed absolute branch or subroutine call (`BXA`, `BSXA`), unconditionally
    /// adding `R3` (unsigned 8-bit) within the target address's 8 KB page after optional
    /// indirection.
    #[inline(always)]
    fn branch_indexed_absolute(&mut self, bus: &mut impl Bus, start: u64, subroutine: bool) -> u64 {
        let hi = self.fetch_operand(bus, start + 1);
        let lo = self.fetch_operand(bus, start + 2);
        let mut target = (u16::from(hi & 0x7F) << 8) | u16::from(lo);
        let extra = if (hi & 0x80) != 0 {
            target = self.read_indirect(bus, target, start + 3);
            2
        } else {
            0
        };
        target = page_add(target, u16::from(self.reg(3)));
        if subroutine {
            self.push_ras(self.pc);
        }
        self.pc = target;
        3 + extra
    }

    /// Accepts a vectored hardware interrupt: clears `halted`, sets `PSU.II = 1`, pushes `PC` onto
    /// `RAS`, reads the 8-bit vector via `Bus::int_vector`, and jumps using zero-page relative
    /// (direct or indirect) addressing.
    ///
    /// Takes 3 processor cycles (or 5 if the vector byte has bit 7 set for indirection), matching
    /// an internal `ZBSR` sequence.
    pub(crate) fn take_interrupt(&mut self, bus: &mut impl Bus) {
        let start = self.cycles;
        self.halted = false;
        self.psu |= psu::II;
        self.push_ras(self.pc);
        let vector = bus.int_vector(start);
        let mut target = sext7(vector) & 0x1FFF;
        let extra = if (vector & 0x80) != 0 {
            target = self.read_indirect(bus, target, start + 1);
            2
        } else {
            0
        };
        self.pc = target;
        self.cycles += 3 + extra;
    }

    /// Executes one decoded Signetics 2650 opcode fetched at cycle `start`, returning the total
    /// number of processor cycles elapsed for the instruction.
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, op: u8, start: u64) -> u64 {
        let r = op & 3;
        match op {
            // --- Load (0x00..0x0F) ---
            // LODZ r (0x00..0x03): R0 <- Rr, set CC (2 cycles)
            0x00..=0x03 => {
                let val = self.reg(r);
                self.r0 = val;
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // LODI r (0x04..0x07): Rr <- imm, set CC (2 cycles)
            0x04..=0x07 => {
                let val = self.fetch_operand(bus, start + 1);
                self.set_reg(r, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // LODR r (0x08..0x0B): Rr <- mem[rel], set CC (3 + indirect cycles)
            0x08..=0x0B => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                self.set_reg(r, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                3 + extra
            }
            // LODA r (0x0C..0x0F): Rtarget <- mem[abs], set CC (4 + indirect cycles)
            0x0C..=0x0F => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                self.set_reg(target, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                4 + extra
            }

            // --- Status Store / Return / Branch Condition True (0x10..0x1F) ---
            // 0x10, 0x11: Unassigned on 2650/2650A (NOP, 2 cycles)
            0x10 | 0x11 => 2,
            // SPSU (0x12): R0 <- PSU (with live Sense in bit 7), set CC (2 cycles)
            0x12 => {
                let val = self.sample_psu(bus, start + 1);
                self.r0 = val;
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // SPSL (0x13): R0 <- PSL, then set CC from value stored into R0 (2 cycles)
            0x13 => {
                let val = self.psl;
                self.r0 = val;
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // RETC,v (0x14..0x17): Return from Subroutine Conditional (3 cycles)
            0x14..=0x17 => {
                if self.cond_true(r) {
                    self.pc = self.pop_ras();
                }
                3
            }
            // BCTR,v (0x18..0x1B): Branch on Condition True, Relative (3 + indirect cycles)
            0x18..=0x1B => {
                let take = self.cond_true(r);
                self.branch_relative(bus, start, take, false)
            }
            // BCTA,v (0x1C..0x1F): Branch on Condition True, Absolute (3 + indirect cycles)
            0x1C..=0x1F => {
                let take = self.cond_true(r);
                self.branch_absolute(bus, start, take, false)
            }

            // --- Exclusive OR (0x20..0x2F) ---
            // EORZ r (0x20..0x23): R0 <- R0 ^ Rr, set CC (2 cycles)
            0x20..=0x23 => {
                let res = self.r0 ^ self.reg(r);
                self.r0 = res;
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                2
            }
            // EORI r (0x24..0x27): Rr <- Rr ^ imm, set CC (2 cycles)
            0x24..=0x27 => {
                let imm = self.fetch_operand(bus, start + 1);
                let res = self.reg(r) ^ imm;
                self.set_reg(r, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                2
            }
            // EORR r (0x28..0x2B): Rr <- Rr ^ mem[rel], set CC (3 + indirect cycles)
            0x28..=0x2B => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                let res = self.reg(r) ^ val;
                self.set_reg(r, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                3 + extra
            }
            // EORA r (0x2C..0x2F): Rtarget <- Rtarget ^ mem[abs], set CC (4 + indirect cycles)
            0x2C..=0x2F => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                let res = self.reg(target) ^ val;
                self.set_reg(target, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                4 + extra
            }

            // --- Read Control / RETE / Branch Subroutine Condition True (0x30..0x3F) ---
            // REDC r (0x30..0x33): Rr <- read_ctrl, set CC (2 cycles)
            0x30..=0x33 => {
                let val = bus.read_ctrl(start + 1);
                self.set_reg(r, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // RETE,v (0x34..0x37): Return on Condition True and Enable Interrupts (3 cycles)
            0x34..=0x37 => {
                if self.cond_true(r) {
                    self.pc = self.pop_ras();
                    self.psu &= !psu::II;
                }
                3
            }
            // BSTR,v (0x38..0x3B): Branch to Subroutine on Condition True, Relative
            0x38..=0x3B => {
                let take = self.cond_true(r);
                self.branch_relative(bus, start, take, true)
            }
            // BSTA,v (0x3C..0x3F): Branch to Subroutine on Condition True, Absolute
            0x3C..=0x3F => {
                let take = self.cond_true(r);
                self.branch_absolute(bus, start, take, true)
            }

            // --- HALT and Logical AND (0x40..0x4F) ---
            // HALT (0x40): Enter Wait State (2 cycles)
            0x40 => {
                self.halted = true;
                2
            }
            // ANDZ r (0x41..0x43): R0 <- R0 & Rr, set CC (2 cycles)
            0x41..=0x43 => {
                let res = self.r0 & self.reg(r);
                self.r0 = res;
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                2
            }
            // ANDI r (0x44..0x47): Rr <- Rr & imm, set CC (2 cycles)
            0x44..=0x47 => {
                let imm = self.fetch_operand(bus, start + 1);
                let res = self.reg(r) & imm;
                self.set_reg(r, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                2
            }
            // ANDR r (0x48..0x4B): Rr <- Rr & mem[rel], set CC (3 + indirect cycles)
            0x48..=0x4B => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                let res = self.reg(r) & val;
                self.set_reg(r, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                3 + extra
            }
            // ANDA r (0x4C..0x4F): Rtarget <- Rtarget & mem[abs], set CC (4 + indirect cycles)
            0x4C..=0x4F => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                let res = self.reg(target) & val;
                self.set_reg(target, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                4 + extra
            }

            // --- RRR / REDE / Branch Register Non-Zero (0x50..0x5F) ---
            // RRR r (0x50..0x53): Rotate Register Right (2 cycles)
            0x50..=0x53 => {
                let (res, new_psl) = alu::rrr(self.reg(r), self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                2
            }
            // REDE r (0x54..0x57): Read Extended I/O port imm into Rr, set CC (3 cycles)
            0x54..=0x57 => {
                let port = self.fetch_operand(bus, start + 1);
                let val = bus.read_ext(port, start + 2);
                self.set_reg(r, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                3
            }
            // BRNR r (0x58..0x5B): Branch on Register Non-Zero, Relative
            0x58..=0x5B => {
                let take = self.reg(r) != 0;
                self.branch_relative(bus, start, take, false)
            }
            // BRNA r (0x5C..0x5F): Branch on Register Non-Zero, Absolute
            0x5C..=0x5F => {
                let take = self.reg(r) != 0;
                self.branch_absolute(bus, start, take, false)
            }

            // --- Inclusive OR (0x60..0x6F) ---
            // IORZ r (0x60..0x63): R0 <- R0 | Rr, set CC (2 cycles)
            0x60..=0x63 => {
                let res = self.r0 | self.reg(r);
                self.r0 = res;
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                2
            }
            // IORI r (0x64..0x67): Rr <- Rr | imm, set CC (2 cycles)
            0x64..=0x67 => {
                let imm = self.fetch_operand(bus, start + 1);
                let res = self.reg(r) | imm;
                self.set_reg(r, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                2
            }
            // IORR r (0x68..0x6B): Rr <- Rr | mem[rel], set CC (3 + indirect cycles)
            0x68..=0x6B => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                let res = self.reg(r) | val;
                self.set_reg(r, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                3 + extra
            }
            // IORA r (0x6C..0x6F): Rtarget <- Rtarget | mem[abs], set CC (4 + indirect cycles)
            0x6C..=0x6F => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                let res = self.reg(target) | val;
                self.set_reg(target, res);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(res));
                4 + extra
            }

            // --- REDD / CPSU / CPSL / PPSU / PPSL / BSNR / BSNA (0x70..0x7F) ---
            // REDD r (0x70..0x73): Read Data I/O port into Rr, set CC (2 cycles)
            0x70..=0x73 => {
                let val = bus.read_data(start + 1);
                self.set_reg(r, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // CPSU (0x74): Clear Program Status Upper with mask (3 cycles)
            0x74 => {
                let mask = self.fetch_operand(bus, start + 1);
                self.psu &= !(mask & psu::WRITABLE_MASK);
                if (mask & psu::F) != 0 {
                    bus.set_flag(false, start + 2);
                }
                3
            }
            // CPSL (0x75): Clear Program Status Lower with mask (3 cycles)
            0x75 => {
                let mask = self.fetch_operand(bus, start + 1);
                self.psl &= !mask;
                3
            }
            // PPSU (0x76): Preset Program Status Upper with mask (3 cycles)
            0x76 => {
                let mask = self.fetch_operand(bus, start + 1);
                self.psu |= mask & psu::WRITABLE_MASK;
                if (mask & psu::F) != 0 {
                    bus.set_flag(true, start + 2);
                }
                3
            }
            // PPSL (0x77): Preset Program Status Lower with mask (3 cycles)
            0x77 => {
                let mask = self.fetch_operand(bus, start + 1);
                self.psl |= mask;
                3
            }
            // BSNR r (0x78..0x7B): Branch to Subroutine on Register Non-Zero, Relative
            0x78..=0x7B => {
                let take = self.reg(r) != 0;
                self.branch_relative(bus, start, take, true)
            }
            // BSNA r (0x7C..0x7F): Branch to Subroutine on Register Non-Zero, Absolute
            0x7C..=0x7F => {
                let take = self.reg(r) != 0;
                self.branch_absolute(bus, start, take, true)
            }

            // --- Add (0x80..0x8F) ---
            // ADDZ r (0x80..0x83): R0 <- R0 + Rr [+ C if WC] (2 cycles)
            0x80..=0x83 => {
                let (res, new_psl) = alu::add(self.r0, self.reg(r), self.psl);
                self.r0 = res;
                self.psl = new_psl;
                2
            }
            // ADDI r (0x84..0x87): Rr <- Rr + imm [+ C if WC] (2 cycles)
            0x84..=0x87 => {
                let imm = self.fetch_operand(bus, start + 1);
                let (res, new_psl) = alu::add(self.reg(r), imm, self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                2
            }
            // ADDR r (0x88..0x8B): Rr <- Rr + mem[rel] [+ C if WC] (3 + indirect cycles)
            0x88..=0x8B => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                let (res, new_psl) = alu::add(self.reg(r), val, self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                3 + extra
            }
            // ADDA r (0x8C..0x8F): Rtarget <- Rtarget + mem[abs] [+ C if WC] (4 + indirect cycles)
            0x8C..=0x8F => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                let (res, new_psl) = alu::add(self.reg(target), val, self.psl);
                self.set_reg(target, res);
                self.psl = new_psl;
                4 + extra
            }

            // --- Status Load / DAR / BCFR / ZBRR / BCFA / BXA (0x90..0x9F) ---
            // 0x90, 0x91: Unassigned (NOP, 2 cycles)
            0x90 | 0x91 => 2,
            // LPSU (0x92): PSU <- R0 (writable bits only), update Flag output (2 cycles)
            0x92 => {
                self.psu = self.r0 & psu::WRITABLE_MASK;
                bus.set_flag((self.psu & psu::F) != 0, start + 1);
                2
            }
            // LPSL (0x93): PSL <- R0 (2 cycles)
            0x93 => {
                self.psl = self.r0;
                2
            }
            // DAR r (0x94..0x97): Decimal Adjust Register (3 cycles)
            0x94..=0x97 => {
                let (res, new_psl) = alu::dar(self.reg(r), self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                3
            }
            // BCFR,v (0x98..0x9A): Branch on Condition False, Relative
            0x98..=0x9A => {
                let take = self.cond_false(r);
                self.branch_relative(bus, start, take, false)
            }
            // ZBRR (0x9B): Zero-Page Branch Relative Unconditional
            0x9B => self.branch_zero_page(bus, start, false),
            // BCFA,v (0x9C..0x9E): Branch on Condition False, Absolute
            0x9C..=0x9E => {
                let take = self.cond_false(r);
                self.branch_absolute(bus, start, take, false)
            }
            // BXA (0x9F): Branch Indexed Absolute (indexed by R3)
            0x9F => self.branch_indexed_absolute(bus, start, false),

            // --- Subtract (0xA0..0xAF) ---
            // SUBZ r (0xA0..0xA3): R0 <- R0 - Rr [- !C if WC] (2 cycles)
            0xA0..=0xA3 => {
                let (res, new_psl) = alu::sub(self.r0, self.reg(r), self.psl);
                self.r0 = res;
                self.psl = new_psl;
                2
            }
            // SUBI r (0xA4..0xA7): Rr <- Rr - imm [- !C if WC] (2 cycles)
            0xA4..=0xA7 => {
                let imm = self.fetch_operand(bus, start + 1);
                let (res, new_psl) = alu::sub(self.reg(r), imm, self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                2
            }
            // SUBR r (0xA8..0xAB): Rr <- Rr - mem[rel] [- !C if WC] (3 + indirect cycles)
            0xA8..=0xAB => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                let (res, new_psl) = alu::sub(self.reg(r), val, self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                3 + extra
            }
            // SUBA r (0xAC..0xAF): Rtarget <- Rtarget - mem[abs] [- !C if WC] (4 + indirect cycles)
            0xAC..=0xAF => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                let (res, new_psl) = alu::sub(self.reg(target), val, self.psl);
                self.set_reg(target, res);
                self.psl = new_psl;
                4 + extra
            }

            // --- WRTC / TPSU / TPSL / BSFR / ZBSR / BSFA / BSXA (0xB0..0xBF) ---
            // WRTC r (0xB0..0xB3): Write Control I/O port from Rr (2 cycles)
            0xB0..=0xB3 => {
                bus.write_ctrl(self.reg(r), start + 1);
                2
            }
            // TPSU (0xB4): Test Program Status Upper against imm mask (3 cycles)
            0xB4 => {
                let mask = self.fetch_operand(bus, start + 1);
                let val = self.sample_psu(bus, start + 2);
                self.psl = alu::with_cc(self.psl, alu::cc_from_test(val, mask));
                3
            }
            // TPSL (0xB5): Test Program Status Lower against imm mask (3 cycles)
            0xB5 => {
                let mask = self.fetch_operand(bus, start + 1);
                self.psl = alu::with_cc(self.psl, alu::cc_from_test(self.psl, mask));
                3
            }
            // 0xB6, 0xB7: Unassigned (NOP, 2 cycles)
            0xB6 | 0xB7 => 2,
            // BSFR,v (0xB8..0xBA): Branch to Subroutine on Condition False, Relative
            0xB8..=0xBA => {
                let take = self.cond_false(r);
                self.branch_relative(bus, start, take, true)
            }
            // ZBSR (0xBB): Zero-Page Branch to Subroutine Relative Unconditional
            0xBB => self.branch_zero_page(bus, start, true),
            // BSFA,v (0xBC..0xBE): Branch to Subroutine on Condition False, Absolute
            0xBC..=0xBE => {
                let take = self.cond_false(r);
                self.branch_absolute(bus, start, take, true)
            }
            // BSXA (0xBF): Branch to Subroutine Indexed Absolute (indexed by R3)
            0xBF => self.branch_indexed_absolute(bus, start, true),

            // --- NOP and Store (0xC0..0xCF) ---
            // NOP (0xC0): No Operation (2 cycles)
            0xC0 => 2,
            // STRZ r (0xC1..0xC3): Rr <- R0, set CC (2 cycles)
            0xC1..=0xC3 => {
                let val = self.r0;
                self.set_reg(r, val);
                self.psl = alu::with_cc(self.psl, alu::cc_from_value(val));
                2
            }
            // 0xC4..0xC7: Unassigned (no Store Immediate, NOP, 2 cycles)
            0xC4..=0xC7 => 2,
            // STRR r (0xC8..0xCB): mem[rel] <- Rr, CC unchanged (3 + indirect cycles)
            0xC8..=0xCB => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                bus.write(ea, self.reg(r), start + 2 + extra);
                3 + extra
            }
            // STRA r (0xCC..0xCF): mem[abs] <- Rsrc, CC unchanged (4 + indirect cycles)
            0xCC..=0xCF => {
                let (src, ea, extra) = self.resolve_absolute_data(bus, op, start);
                bus.write(ea, self.reg(src), start + 3 + extra);
                4 + extra
            }

            // --- RRL / WRTE / BIRR / BIRA (0xD0..0xDF) ---
            // RRL r (0xD0..0xD3): Rotate Register Left (2 cycles)
            0xD0..=0xD3 => {
                let (res, new_psl) = alu::rrl(self.reg(r), self.psl);
                self.set_reg(r, res);
                self.psl = new_psl;
                2
            }
            // WRTE r (0xD4..0xD7): Write Extended I/O port imm from Rr (3 cycles)
            0xD4..=0xD7 => {
                let port = self.fetch_operand(bus, start + 1);
                bus.write_ext(port, self.reg(r), start + 2);
                3
            }
            // BIRR r (0xD8..0xDB): Increment Rr (no CC change), branch rel if != 0
            0xD8..=0xDB => {
                let next = self.reg(r).wrapping_add(1);
                self.set_reg(r, next);
                self.branch_relative(bus, start, next != 0, false)
            }
            // BIRA r (0xDC..0xDF): Increment Rr (no CC change), branch abs if != 0
            0xDC..=0xDF => {
                let next = self.reg(r).wrapping_add(1);
                self.set_reg(r, next);
                self.branch_absolute(bus, start, next != 0, false)
            }

            // --- Compare (0xE0..0xEF) ---
            // COMZ r (0xE0..0xE3): Compare R0 with Rr, set CC (2 cycles)
            0xE0..=0xE3 => {
                self.psl = alu::compare_cc(self.r0, self.reg(r), self.psl);
                2
            }
            // COMI r (0xE4..0xE7): Compare Rr with imm, set CC (2 cycles)
            0xE4..=0xE7 => {
                let imm = self.fetch_operand(bus, start + 1);
                self.psl = alu::compare_cc(self.reg(r), imm, self.psl);
                2
            }
            // COMR r (0xE8..0xEB): Compare Rr with mem[rel], set CC (3 + indirect cycles)
            0xE8..=0xEB => {
                let (ea, extra) = self.resolve_relative_data(bus, start);
                let val = bus.read(ea, start + 2 + extra);
                self.psl = alu::compare_cc(self.reg(r), val, self.psl);
                3 + extra
            }
            // COMA r (0xEC..0xEF): Compare Rtarget with mem[abs], set CC (4 + indirect cycles)
            0xEC..=0xEF => {
                let (target, ea, extra) = self.resolve_absolute_data(bus, op, start);
                let val = bus.read(ea, start + 3 + extra);
                self.psl = alu::compare_cc(self.reg(target), val, self.psl);
                4 + extra
            }

            // --- WRTD / TMI / BDRR / BDRA (0xF0..0xFF) ---
            // WRTD r (0xF0..0xF3): Write Data I/O port from Rr (2 cycles)
            0xF0..=0xF3 => {
                bus.write_data(self.reg(r), start + 1);
                2
            }
            // TMI r (0xF4..0xF7): Test Register Under Mask Immediate, set CC (3 cycles)
            0xF4..=0xF7 => {
                let mask = self.fetch_operand(bus, start + 1);
                let val = self.reg(r);
                self.psl = alu::with_cc(self.psl, alu::cc_from_test(val, mask));
                3
            }
            // BDRR r (0xF8..0xFB): Decrement Rr (no CC change), branch rel if != 0
            0xF8..=0xFB => {
                let next = self.reg(r).wrapping_sub(1);
                self.set_reg(r, next);
                self.branch_relative(bus, start, next != 0, false)
            }
            // BDRA r (0xFC..0xFF): Decrement Rr (no CC change), branch abs if != 0
            0xFC..=0xFF => {
                let next = self.reg(r).wrapping_sub(1);
                self.set_reg(r, next);
                self.branch_absolute(bus, start, next != 0, false)
            }
        }
    }
}
