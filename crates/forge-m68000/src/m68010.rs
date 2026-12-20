//! What the MC68010 does differently from the MC68000.
//!
//! The instructions are the 68000's, plus MOVEC, MOVES, RTD and MOVE from CCR; exception
//! vectors are found through `VBR`, and every stack frame has a format word. Most execution
//! times are the same: the differences are in a table by opcode, applied after the instruction.
//! A one-word instruction that a `DBcc` runs again goes into loop mode: both stay in the
//! prefetch queue, so each pass leaves out three program reads (12 clocks) and takes 4 more.
//!
//! Source: *M68000 8-/16-/32-Bit Microprocessors User's Manual* (M68000UM/AD), sections 6
//! (exceptions) and 9 (MC68010 execution times) and appendix A (loop mode); *M68000 Family
//! Programmer's Reference Manual* for the encodings.

use std::sync::LazyLock;

use crate::ea::{is_data_alterable_ea, is_memory_alterable_ea};
use crate::{AddressError, Bus, Cpu, Size, vector};

/// The opcode's time depends on what it did: [`Cpu::after_68010`] works it out.
const BY_OUTCOME: i8 = i8::MIN;

/// No `DBcc` is in loop mode.
pub(crate) const NO_LOOP: u32 = u32::MAX;

/// For each opcode, the clocks the MC68010 takes more (or fewer) than the MC68000.
pub(crate) struct Times([i8; 0x1_0000]);

impl std::fmt::Debug for Times {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Times")
    }
}

impl PartialEq for Times {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for Times {}

static TIMES: LazyLock<Box<Times>> = LazyLock::new(|| {
    let mut t = Box::new(Times([0; 0x1_0000]));
    for op in 0..=u16::MAX {
        t.0[usize::from(op)] = difference(op);
    }
    t
});

const fn difference(op: u16) -> i8 {
    let mode = (op >> 3) & 7;
    let reg = op & 7;
    let size = (op >> 6) & 3;
    let opmode = (op >> 6) & 7;
    let immediate = mode == 7 && reg == 4;
    match op >> 12 {
        0x0 if op & 0x0100 != 0 && mode == 1 => 0, // MOVEP
        0x0 if op & 0x0100 != 0 || op & 0x0F00 == 0x0800 => match (size, mode) {
            (0, _) => 0,
            (_, 0) => BY_OUTCOME,
            (2, _) => 2, // BCLR
            _ => 0,
        },
        // ORI, ANDI and EORI to CCR and SR, then the immediate long operations on Dn.
        0x0 if immediate => -4,
        0x0 if size == 2 && mode == 0 => -2,
        // MOVE.L to -(An).
        0x2 if opmode == 4 => 2,
        0x4 => match op & 0xFFC0 {
            0x40C0 => {
                if mode == 0 {
                    -2
                } else {
                    -4
                }
            } // MOVE SR,<ea>
            // CLR does not read what it clears.
            0x4200 | 0x4240 if mode != 0 => -4,
            0x4280 if mode != 0 => -8,
            0x4E40 => match op {
                0x4E60..=0x4E6F => 2, // MOVE USP
                0x4E70 => -2,         // RESET
                _ => 0,
            },
            _ if op & 0x01C0 == 0x0180 => -2, // CHK
            _ => 0,
        },
        0x5 if size == 3 && mode <= 1 => BY_OUTCOME, // DBcc, Scc Dn
        0x5 if size == 3 => -4,
        0x5 if mode == 1 && size != 2 => -4,
        0x6 if op & 0x0E00 != 0 => BY_OUTCOME,
        // Long operations between registers, or with an immediate.
        0x8 | 0xC if opmode == 2 && (mode == 0 || immediate) => -2,
        0x9 | 0xD if matches!(opmode, 2 | 7) && (mode <= 1 || immediate) => -2,
        0x9 | 0xD if opmode == 6 && mode == 0 => -2,
        0xB if opmode == 6 && mode == 0 => -2,
        _ => 0,
    }
}

/// Whether the one-word instruction `op` can run in loop mode (appendix A's table).
const fn loops(op: u16) -> bool {
    let mode = (op >> 3) & 7;
    let opmode = (op >> 6) & 7;
    let size = opmode & 3;
    let memory = mode >= 2 && mode <= 4;
    match op >> 12 {
        0x1..=0x3 => opmode >= 2 && opmode <= 4 && mode <= 4,
        0x4 => {
            memory
                && match op & 0x0F00 {
                    0x0000 | 0x0200 | 0x0400 | 0x0600 | 0x0A00 => size != 3,
                    0x0800 => size == 0,
                    _ => false,
                }
        }
        0x8 | 0xC => {
            if size == 3 {
                false
            } else {
                memory || (opmode == 4 && mode == 1)
            }
        }
        0x9 | 0xD => memory || (opmode >= 4 && opmode <= 6 && mode == 1),
        0xB => memory || (opmode >= 4 && opmode <= 6 && mode == 1),
        0xE => size == 3 && memory && op & 0x0800 == 0,
        _ => false,
    }
}

impl Cpu {
    /// Create a powered-on MC68010 in supervisor mode (`SR = 0x2700`).
    /// Call [`Cpu::reset`] once the bus is ready to load SSP and PC from vectors 0 and 1.
    #[must_use]
    pub fn new_68010() -> Self {
        Self { times: Some(&TIMES), ..Self::new() }
    }

    /// Whether this is an MC68010.
    #[inline(always)]
    #[must_use]
    pub const fn is_68010(&self) -> bool {
        self.times.is_some()
    }

    /// Corrects the time of `op`, which ran from `pc` at cycle `begin` without an exception.
    #[inline]
    pub(crate) fn after_68010(&mut self, times: &'static Times, op: u16, pc: u32, begin: u64) {
        let d = times.0[usize::from(op)];
        if d == BY_OUTCOME {
            self.by_outcome(op, pc, begin);
        } else {
            self.cycles = self.cycles.wrapping_add_signed(i64::from(d));
        }
        self.last_op = op;
    }

    fn by_outcome(&mut self, op: u16, pc: u32, begin: u64) {
        let took = self.cycles - begin;
        let target = match op >> 12 {
            // A bit of a data register: the same time for every bit.
            0x0 => {
                let fetch = if op & 0x0100 == 0 { 4 } else { 0 };
                fetch + if op & 0x00C0 == 0x0080 { 10 } else { 8 }
            }
            // A branch not taken.
            0x6 => match took {
                8 => 6,
                12 => 10,
                _ => return,
            },
            _ if op & 0x0038 == 0 => 4, // Scc Dn
            // DBcc.
            _ => {
                let again = self.pc == pc.wrapping_sub(2);
                let looping = self.loop_at == pc;
                self.loop_at = if again && loops(self.last_op) { pc } else { NO_LOOP };
                match took {
                    12 => 10,
                    14 => 16 - if looping { 8 } else { 0 },
                    _ if again && looping => 2,
                    _ => return,
                }
            }
        };
        self.cycles = begin + target;
    }

    /// The format word that ends a four-word exception frame.
    pub(crate) fn push_format<B: Bus>(&mut self, bus: &mut B, vec: u8) {
        self.loop_at = NO_LOOP;
        self.push_word_raw(bus, u16::from(vec) * 4);
    }

    /// An address error's 29-word frame (format 8), with what the manual names in it.
    pub(crate) fn address_error_68010<B: Bus>(&mut self, bus: &mut B, err: AddressError) {
        self.loop_at = NO_LOOP;
        let old_sr = self.sr;
        let function =
            if old_sr & crate::SR_S != 0 { 4 } else { 0 } | if err.program { 2 } else { 1 };
        let special = function
            | if err.write { 0 } else { 0x0100 }
            | if err.program { 0x2000 } else { 0x1000 };
        self.stopped = false;
        self.sr = (self.sr & !crate::SR_T) | crate::SR_S;
        for _ in 0..22 {
            self.push_word_raw(bus, 0);
        }
        self.push_long_raw(bus, err.addr);
        self.push_word_raw(bus, special);
        self.push_word_raw(bus, 0x8000 | (u16::from(vector::ADDRESS_ERROR) * 4));
        self.push_long_raw(bus, self.pc);
        self.push_word_raw(bus, old_sr);
        self.enter(bus, vector::ADDRESS_ERROR);
        self.add_cycles(126);
        self.next_irq_check = self.cycles;
    }

    /// RTE: the frame's format says how much of it there is.
    pub(crate) fn rte_68010<B: Bus>(&mut self, bus: &mut B) -> Result<bool, AddressError> {
        let sp = self.ssp;
        let sr = self.read_word(bus, sp)?;
        let pc = self.read_long(bus, sp.wrapping_add(2))?;
        let size = match self.read_word(bus, sp.wrapping_add(6))? >> 12 {
            0 => 8,
            8 => 58,
            _ => {
                self.pc = self.pc.wrapping_sub(2);
                self.take_exception(bus, vector::FORMAT_ERROR, 46);
                return Ok(true);
            }
        };
        self.ssp = sp.wrapping_add(size);
        self.set_sr(sr);
        self.pc = pc;
        self.add_cycles(24);
        Ok(false)
    }

    /// The opcodes that only the MC68010 has; `None` is an illegal one.
    #[cold]
    pub(crate) fn exec_68010<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u16,
    ) -> Result<Option<bool>, AddressError> {
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;
        match op {
            // RTD #d16
            0x4E74 => {
                let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                self.pc = self.pop_long(bus)?;
                self.set_sp(self.sp().wrapping_add(disp));
                self.add_cycles(16);
                Ok(Some(false))
            }
            // MOVEC
            0x4E7A | 0x4E7B => {
                if !self.is_supervisor() {
                    return self.privilege_violation(bus).map(Some);
                }
                let ext = self.fetch_word(bus)?;
                let r = usize::from(ext >> 12);
                if op == 0x4E7A {
                    let v = match ext & 0xFFF {
                        0x000 => u32::from(self.sfc),
                        0x001 => u32::from(self.dfc),
                        0x800 => self.usp,
                        0x801 => self.vbr,
                        _ => return self.not_movec(bus),
                    };
                    if r < 8 {
                        self.d[r] = v
                    } else {
                        self.set_a(r - 8, v)
                    }
                    self.add_cycles(12);
                } else {
                    let v = if r < 8 { self.d[r] } else { self.a(r - 8) };
                    match ext & 0xFFF {
                        0x000 => self.sfc = (v & 7) as u8,
                        0x001 => self.dfc = (v & 7) as u8,
                        0x800 => self.usp = v,
                        0x801 => self.vbr = v,
                        _ => return self.not_movec(bus),
                    }
                    self.add_cycles(10);
                }
                Ok(Some(false))
            }
            // MOVE CCR,<ea>
            0x42C0..=0x42FF if is_data_alterable_ea(mode, reg) => {
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, Size::Word)?;
                let ccr = u32::from(self.ccr());
                self.write_ea(bus, ea, Size::Word, ccr)?;
                self.add_cycles(if mode == 0 { 4 } else { 4 + ea_cyc });
                Ok(Some(false))
            }
            // MOVES: the function code pins have nothing to choose here.
            0x0E00..=0x0EBF if is_memory_alterable_ea(mode, reg) => {
                if !self.is_supervisor() {
                    return self.privilege_violation(bus).map(Some);
                }
                let ext = self.fetch_word(bus)?;
                let r = usize::from(ext >> 12);
                let size = match (op >> 6) & 3 {
                    0 => Size::Byte,
                    1 => Size::Word,
                    _ => Size::Long,
                };
                let (ea, ea_cyc) = self.resolve_ea(bus, mode, reg, size)?;
                if ext & 0x0800 != 0 {
                    let v = if r < 8 { self.d[r] } else { self.a(r - 8) };
                    self.write_ea(bus, ea, size, v & size.mask())?;
                } else {
                    let v = self.read_ea(bus, ea, size)?;
                    if r < 8 {
                        self.d[r] = (self.d[r] & !size.mask()) | v;
                    } else {
                        let v = match size {
                            Size::Byte => v as i8 as i32 as u32,
                            Size::Word => v as i16 as i32 as u32,
                            Size::Long => v,
                        };
                        self.set_a(r - 8, v);
                    }
                }
                self.add_cycles(14 + ea_cyc);
                Ok(Some(false))
            }
            _ => Ok(None),
        }
    }

    fn not_movec<B: Bus>(&mut self, bus: &mut B) -> Result<Option<bool>, AddressError> {
        self.pc = self.pc.wrapping_sub(4);
        self.take_exception(bus, vector::ILLEGAL_INSTRUCTION, 34);
        Ok(Some(true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manuals_loopable_instructions_loop_and_others_do_not() {
        // MOVE.W (A0)+,(A1)+; MOVE.L D0,(A0)+; CLR.W (A0)+; CMPM.W (A0)+,(A1)+; ADD.W (A0)+,D0.
        for op in [0x32D8, 0x20C0, 0x4258, 0xB348, 0xD058] {
            assert!(loops(op), "{op:04X}");
        }
        // NOP; MOVE.W (A0)+,D0; MOVE.W (2,A0),(A1)+; MOVEQ; ADD.W D1,D0; DIVU (A0),D0.
        for op in [0x4E71, 0x3018, 0x32E8, 0x7000, 0xD041, 0x80D0] {
            assert!(!loops(op), "{op:04X}");
        }
    }
}
