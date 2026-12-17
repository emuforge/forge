//! MC68020 bitfield instructions (`BFTST`, `BFEXTU`, `BFCHG`, `BFEXTS`, `BFCLR`,
//! `BFFFO`, `BFSET`, `BFINS`).
//!
//! Operates on both data registers (modulo-32 offset with wrap-around from LSB back
//! to MSB) and memory operands (arbitrary signed 32-bit bit offset from MSB of the
//! base byte, width `1..=32` spanning up to 5 bytes), following the *M68000 Family
//! Programmer's Reference Manual* (M68000PM/AD).

use crate::ea::{is_control_alterable_ea, is_control_ea};
use crate::{Bus, Cpu, ExecOutcome, SR_C, SR_N, SR_V, SR_Z};

impl Cpu {
    /// Execute a Group E bitfield instruction (`0xE8C0..=0xEFFF`).
    pub(crate) fn exec_bitfield<B: Bus>(&mut self, bus: &mut B, op: u16) -> ExecOutcome {
        let bf_type = (op >> 8) & 7;
        let mode = ((op >> 3) & 7) as u8;
        let reg = (op & 7) as u8;

        let is_modify = matches!(bf_type, 2 | 4 | 6 | 7);
        let valid_ea = if mode == 0 {
            true
        } else if is_modify {
            is_control_alterable_ea(mode, reg)
        } else {
            is_control_ea(mode, reg)
        };
        if !valid_ea {
            return self.illegal(bus);
        }

        let ext = self.fetch_word(bus);
        let reg_dn = usize::from((ext >> 12) & 7);

        let offset: i32 = if ext & 0x0800 != 0 {
            self.d[usize::from((ext >> 6) & 7)] as i32
        } else {
            i32::from((ext >> 6) & 31)
        };

        let raw_width =
            if ext & 0x0020 != 0 { self.d[usize::from(ext & 7)] & 31 } else { u32::from(ext & 31) };
        let width = if raw_width == 0 { 32 } else { raw_width };

        if mode == 0 {
            self.exec_bitfield_reg(bf_type, usize::from(reg), reg_dn, offset, width);
        } else {
            let Some((ea_addr, is_prog, ea_cyc)) = self.resolve_control_ea(bus, mode, reg) else {
                return self.illegal(bus);
            };
            self.exec_bitfield_mem(bus, bf_type, ea_addr, is_prog, reg_dn, offset, width, ea_cyc);
        }
        ExecOutcome::Normal
    }

    /// Execute a bitfield instruction targeting a data register `Dn` (modulo-32 wrap).
    fn exec_bitfield_reg(
        &mut self,
        bf_type: u16,
        ea_reg: usize,
        reg_dn: usize,
        offset: i32,
        width: u32,
    ) {
        let off = (offset as u32) & 31;
        let shift = 32 - width;
        let top_mask = u32::MAX << shift;

        let rotated = self.d[ea_reg].rotate_left(off);
        let orig_top = rotated & top_mask;

        match bf_type {
            0 => {
                // BFTST
                self.set_bf_flags(orig_top);
                self.add_cycles(6);
            }
            1 => {
                // BFEXTU
                self.set_bf_flags(orig_top);
                self.d[reg_dn] = orig_top >> shift;
                self.add_cycles(8);
            }
            2 => {
                // BFCHG
                self.set_bf_flags(orig_top);
                self.d[ea_reg] = (rotated ^ top_mask).rotate_right(off);
                self.add_cycles(12);
            }
            3 => {
                // BFEXTS
                self.set_bf_flags(orig_top);
                self.d[reg_dn] = ((orig_top as i32) >> shift) as u32;
                self.add_cycles(8);
            }
            4 => {
                // BFCLR
                self.set_bf_flags(orig_top);
                self.d[ea_reg] = (rotated & !top_mask).rotate_right(off);
                self.add_cycles(12);
            }
            5 => {
                // BFFFO
                self.set_bf_flags(orig_top);
                let first_one = if orig_top == 0 { width } else { orig_top.leading_zeros() };
                self.d[reg_dn] = (offset as u32).wrapping_add(first_one);
                self.add_cycles(18);
            }
            6 => {
                // BFSET
                self.set_bf_flags(orig_top);
                self.d[ea_reg] = (rotated | top_mask).rotate_right(off);
                self.add_cycles(12);
            }
            7 => {
                // BFINS
                let ins_top = self.d[reg_dn].wrapping_shl(shift);
                self.set_bf_flags(ins_top);
                let new_rot = (rotated & !top_mask) | ins_top;
                self.d[ea_reg] = new_rot.rotate_right(off);
                self.add_cycles(10);
            }
            _ => unreachable!(),
        }
    }

    /// Execute a bitfield instruction targeting memory (arbitrary signed offset, up to 5 bytes).
    #[cold]
    #[allow(clippy::too_many_arguments)]
    fn exec_bitfield_mem<B: Bus>(
        &mut self,
        bus: &mut B,
        bf_type: u16,
        ea_addr: u32,
        is_prog: bool,
        reg_dn: usize,
        offset: i32,
        width: u32,
        ea_cyc: u64,
    ) {
        let byte_off = (offset >> 3) as u32;
        let bit_off = (offset & 7) as u32;
        let start_addr = ea_addr.wrapping_add(byte_off);
        let num_bytes = (bit_off + width).div_ceil(8);
        let shift = 32 - width;
        let top_mask = u32::MAX << shift;

        let mut buf: u64 = 0;
        for i in 0..num_bytes {
            let addr = start_addr.wrapping_add(i);
            let b = if is_prog { self.read_program_u8(bus, addr) } else { self.read_u8(bus, addr) };
            buf |= u64::from(b) << (56 - 8 * i);
        }

        let top32 = ((buf << bit_off) >> 32) as u32;
        let orig_top = top32 & top_mask;
        let field_mask64 = (u64::from(top_mask) << 32) >> bit_off;

        let write_back = |cpu: &mut Self, bus: &mut B, new_buf: u64| {
            for i in 0..num_bytes {
                let b = (new_buf >> (56 - 8 * i)) as u8;
                cpu.write_u8(bus, start_addr.wrapping_add(i), b);
            }
        };

        match bf_type {
            0 => {
                // BFTST
                self.set_bf_flags(orig_top);
                self.add_cycles(10 + ea_cyc);
            }
            1 => {
                // BFEXTU
                self.set_bf_flags(orig_top);
                self.d[reg_dn] = orig_top >> shift;
                self.add_cycles(12 + ea_cyc);
            }
            2 => {
                // BFCHG
                self.set_bf_flags(orig_top);
                write_back(self, bus, buf ^ field_mask64);
                self.add_cycles(16 + ea_cyc);
            }
            3 => {
                // BFEXTS
                self.set_bf_flags(orig_top);
                self.d[reg_dn] = ((orig_top as i32) >> shift) as u32;
                self.add_cycles(12 + ea_cyc);
            }
            4 => {
                // BFCLR
                self.set_bf_flags(orig_top);
                write_back(self, bus, buf & !field_mask64);
                self.add_cycles(16 + ea_cyc);
            }
            5 => {
                // BFFFO
                self.set_bf_flags(orig_top);
                let first_one = if orig_top == 0 { width } else { orig_top.leading_zeros() };
                self.d[reg_dn] = (offset as u32).wrapping_add(first_one);
                self.add_cycles(24 + ea_cyc);
            }
            6 => {
                // BFSET
                self.set_bf_flags(orig_top);
                write_back(self, bus, buf | field_mask64);
                self.add_cycles(16 + ea_cyc);
            }
            7 => {
                // BFINS
                let ins_top = self.d[reg_dn].wrapping_shl(shift);
                self.set_bf_flags(ins_top);
                let ins64 = (u64::from(ins_top) << 32) >> bit_off;
                let new_buf = (buf & !field_mask64) | (ins64 & field_mask64);
                write_back(self, bus, new_buf);
                self.add_cycles(14 + ea_cyc);
            }
            _ => unreachable!(),
        }
    }

    /// Update `N` and `Z` from MSB-aligned bitfield value `top_bits`, clearing `V` and `C`.
    #[inline(always)]
    fn set_bf_flags(&mut self, top_bits: u32) {
        self.sr &= !(SR_N | SR_Z | SR_V | SR_C);
        if top_bits == 0 {
            self.sr |= SR_Z;
        }
        if top_bits & 0x8000_0000 != 0 {
            self.sr |= SR_N;
        }
    }
}
