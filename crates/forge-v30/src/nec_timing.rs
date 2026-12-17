//! Clock counts and the prefetch queue of the NEC V20, V30 and V33, as MAME 0.289 counts them.
//!
//! Follows MAME's `src/devices/cpu/nec` (`necinstr.hxx`, `necmacro.h`, `necpriv.ipp`,
//! `nec.cpp`; BSD-3-Clause, Bryan McPhail): each instruction's clocks per chip (`CLKS`), the
//! register or memory form (`CLKM`), the odd or even address of a word access (`CLKW`, `CLKR`),
//! the queue that hides or adds instruction fetch time (`do_prefetch`), and `REP` string
//! instructions that stop when the run's time is used up and go on in the next run
//! (`cont_rep`). The effective address costs nothing. The V30MZ, V25 and V35 keep their own
//! counts. MAME's `DIVU`/`DIV` (flags, overflow and the V33's stored quotient) and `AAM`/`AAD`
//! (always base 10) are followed too, in `execute.rs`.
//!
//! The clock tables and these algorithms are ported from MAME's files, whose licence asks for
//! this notice:
//!
//! ```text
//! Copyright Bryan McPhail
//!
//! Redistribution and use in source and binary forms, with or without
//! modification, are permitted provided that the following conditions are
//! met:
//!
//! 1. Redistributions of source code must retain the above copyright
//!    notice, this list of conditions and the following disclaimer.
//!
//! 2. Redistributions in binary form must reproduce the above copyright
//!    notice, this list of conditions and the following disclaimer in the
//!    documentation and/or other materials provided with the distribution.
//!
//! 3. Neither the name of the copyright holder nor the names of its
//!    contributors may be used to endorse or promote products derived from
//!    this software without specific prior written permission.
//!
//! THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS
//! IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED
//! TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A
//! PARTICULAR PURPOSE ARE DISCLAIMED.  IN NO EVENT SHALL THE COPYRIGHT
//! HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
//! SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED
//! TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR
//! PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF
//! LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING
//! NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//! ```

use crate::{Model, RepMode, RmLoc, V30, flag, reg16, seg};

/// Clocks for the V20, V30 and V33, in that order (MAME's `CLKS` argument order).
type Clk = [u32; 3];

/// Queue size and log2(clocks per byte) for V20 (4, 4), V30 (6, 2), and V33 (6, 1).
const PREFETCH: [(i32, u32); 3] = [(4, 2), (6, 1), (6, 0)];

/// Fixed clock counts `[V20, V30, V33]` for opcodes with no operand-dependent timing,
/// no prefetch reset, no `irq_inhibit` update, and no interrupt-raising path (`0` = dynamic).
const NEC_FIXED_CLK: [[u8; 3]; 256] = {
    let mut t = [[0u8; 3]; 256];
    let mut i = 0usize;
    while i < 256 {
        t[i] = match i as u8 {
            0x04
            | 0x0C
            | 0x14
            | 0x1C
            | 0x24
            | 0x2C
            | 0x34
            | 0x3C
            | 0x05
            | 0x0D
            | 0x15
            | 0x1D
            | 0x25
            | 0x2D
            | 0x35
            | 0x3D
            | 0x8D
            | 0xA8
            | 0xA9
            | 0xB0..=0xBF => [4, 4, 2],
            0x06 | 0x0E | 0x16 | 0x1E | 0x50..=0x57 | 0x9C => [12, 8, 3],
            0x07 | 0x17 | 0x1F | 0x58..=0x5F | 0x9D => [12, 8, 5],
            0x27 | 0x2F | 0x9E | 0x9F => [3, 3, 2],
            0x37 | 0x3F => [7, 7, 4],
            0x40..=0x4F
            | 0x66
            | 0x67
            | 0x98
            | 0xD8..=0xDF
            | 0xF5
            | 0xF8
            | 0xF9
            | 0xFA
            | 0xFC
            | 0xFD => [2, 2, 2],
            0x60 => [67, 35, 20],
            0x61 => [75, 43, 22],
            0x8F => [21, 21, 21],
            0x90..=0x97 | 0xD6 => [3, 3, 3],
            0x99 => [4, 4, 4],
            0x9B => [5, 5, 5],
            0xA0 => [10, 10, 5],
            0xA2 => [9, 9, 3],
            0xC9 => [8, 8, 8],
            0xD5 => [7, 7, 8],
            0xD7 | 0xE4 => [9, 9, 5],
            0xE6 | 0xEE => [8, 8, 3],
            0xEB => [12, 12, 12],
            0xEC => [8, 8, 5],
            _ => [0, 0, 0],
        };
        i += 1;
    }
    t
};

impl RepMode {
    const fn to_u8(self) -> u8 {
        match self {
            Self::None => 0,
            Self::RepNe => 1,
            Self::RepE => 2,
            Self::RepNc => 3,
            Self::RepC => 4,
        }
    }

    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::RepNe,
            2 => Self::RepE,
            3 => Self::RepNc,
            4 => Self::RepC,
            _ => Self::None,
        }
    }
}

impl V30 {
    /// The column of MAME's clock tables for this model: `Some(0)` V20, `Some(1)` V30,
    /// `Some(2)` V33; `None` for the models that keep their own counts.
    #[inline(always)]
    pub(crate) const fn nec_col(&self) -> Option<usize> {
        match self.model {
            Model::V20 => Some(0),
            Model::V30 => Some(1),
            Model::V33 => Some(2),
            _ => None,
        }
    }

    /// Whether the last ModR/M operand is a register.
    #[inline(always)]
    fn t_is_reg(&self) -> bool {
        matches!(self.t_loc, RmLoc::Reg(_))
    }

    /// Whether the last ModR/M memory operand's address is odd (MAME's `m_EA & 1`; segment
    /// bases are even).
    #[inline(always)]
    fn t_ea_odd(&self) -> bool {
        matches!(self.t_loc, RmLoc::Mem { off, .. } if off & 1 != 0)
    }

    /// `CLKM`: register or memory form.
    #[inline(always)]
    fn clkm(&self, col: usize, reg: Clk, mem: Clk) -> u32 {
        if self.t_is_reg() { reg[col] } else { mem[col] }
    }

    /// `CLKW`: a word at an odd or an even address.
    #[inline(always)]
    fn clkw(col: usize, addr: u16, odd: Clk, even: Clk) -> u32 {
        if addr & 1 != 0 { odd[col] } else { even[col] }
    }

    /// `CLKR`: `reg` clocks for a register, else as `CLKW` at the operand's address.
    #[inline(always)]
    fn clkr(&self, col: usize, odd: Clk, even: Clk, reg: u32) -> u32 {
        if self.t_is_reg() {
            reg
        } else if self.t_ea_odd() {
            odd[col]
        } else {
            even[col]
        }
    }

    /// MAME's `do_prefetch` after an instruction that ran `cycles` clocks (an interrupt taken
    /// before it not counted): each byte fetched beyond the queue takes the bus for a fetch,
    /// hidden in the instruction's own clocks while they last; clocks left over fill the queue.
    /// Returns the clocks added.
    #[inline(always)]
    pub(crate) fn nec_prefetch(&mut self, col: usize, cycles: u32) -> u32 {
        let (size, shift) = PREFETCH[col];
        let mut cur = cycles;
        let mut extra = 0u32;
        self.pf_count -= self.fetched as i32;
        if self.pf_count < 0 {
            let need = (-self.pf_count) as u32;
            self.pf_count = 0;
            let avail = cur.saturating_sub(1) >> shift;
            let hidden = need.min(avail);
            cur -= hidden << shift;
            extra = (need - hidden) << shift;
        }
        if self.pf_reset {
            self.pf_count = 0;
            self.pf_reset = false;
            return extra;
        }
        let room = (size - self.pf_count) as u32;
        let fill = (cur >> shift).min(room);
        self.pf_count += fill as i32;
        extra
    }

    /// A string instruction (`0x6C..=0x6F`, `0xA4..=0xA7`, `0xAA..=0xAF`) with MAME's clocks,
    /// `prefix` the clocks of its segment prefixes. With a `REP` prefix it costs 2 clocks more
    /// and repeats while `CW` and its condition allow and `icount`, the time left in the run, is
    /// not used up; stopped early, it goes on at the next step (`do_rep*`, `cont_rep`).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn nec_string<B: crate::Bus>(
        &mut self,
        bus: &mut B,
        col: usize,
        opcode: u8,
        rep: RepMode,
        seg_override: Option<usize>,
        start_ip: u16,
        prefix: u32,
        icount: i64,
    ) -> u32 {
        if rep == RepMode::None {
            return prefix + self.nec_string_once(bus, col, opcode, seg_override);
        }
        let rep_ip = self.ip;
        let clk = self.nec_rep_loop(bus, col, opcode, rep, seg_override, prefix, icount);
        self.nec_rep_finish(opcode, rep, seg_override, start_ip, rep_ip);
        clk
    }

    /// Goes on with a `REP` that ran out of time in the run before.
    pub(crate) fn nec_rep_resume<B: crate::Bus>(
        &mut self,
        bus: &mut B,
        col: usize,
        icount: i64,
    ) -> u32 {
        let opcode = self.rep_op;
        let rep = RepMode::from_u8(self.rep_mode);
        let seg_override = self.rep_seg.checked_sub(1).map(usize::from);
        let start_ip = self.ip;
        let rep_ip = self.rep_ip;
        self.rep_op = 0;
        self.t_int = 0;
        self.ip = rep_ip;
        let clk = self.nec_rep_loop(bus, col, opcode, rep, seg_override, 0, icount);
        self.nec_rep_finish(opcode, rep, seg_override, start_ip, rep_ip);
        clk
    }

    /// The repeat loop of MAME's `do_repnc`/`do_repc`/`do_repne`/`do_repe`.
    #[allow(clippy::too_many_arguments)]
    fn nec_rep_loop<B: crate::Bus>(
        &mut self,
        bus: &mut B,
        col: usize,
        opcode: u8,
        rep: RepMode,
        seg_override: Option<usize>,
        prefix: u32,
        icount: i64,
    ) -> u32 {
        let mut clk = prefix + 2;
        let compares = opcode & 0x86 == 0x86;
        let mut c = self.gpr[reg16::CX];
        if c != 0 {
            loop {
                clk += self.nec_string_once(bus, col, opcode, seg_override);
                c -= 1;
                let cond = match rep {
                    RepMode::RepNc => !self.has_flag(flag::CF),
                    RepMode::RepC => self.has_flag(flag::CF),
                    RepMode::RepNe => !compares || !self.has_flag(flag::ZF),
                    RepMode::RepE => !compares || self.has_flag(flag::ZF),
                    RepMode::None => false,
                };
                if c == 0 || !cond || icount - i64::from(clk) <= 0 {
                    break;
                }
            }
        }
        self.gpr[reg16::CX] = c;
        clk
    }

    /// After the loop: a `REP` that may go on is stopped at its first byte (so an interrupt
    /// returns to it) and remembered (`m_rep_params`).
    fn nec_rep_finish(
        &mut self,
        opcode: u8,
        rep: RepMode,
        seg_override: Option<usize>,
        start_ip: u16,
        rep_ip: u16,
    ) {
        let compares = opcode & 0x86 == 0x86;
        let zf = self.has_flag(flag::ZF);
        let more = self.gpr[reg16::CX] != 0
            && match rep {
                RepMode::RepNc => !self.has_flag(flag::CF),
                RepMode::RepC => self.has_flag(flag::CF),
                RepMode::RepNe => !(zf && compares),
                RepMode::RepE => !(!zf && compares),
                RepMode::None => false,
            };
        if more {
            self.rep_op = opcode;
            self.rep_mode = rep.to_u8();
            self.rep_seg = seg_override.map_or(0, |s| s as u8 + 1);
            self.rep_ip = rep_ip;
            self.ip = start_ip;
        }
    }

    /// One string operation and its clocks (`i_insb` .. `i_scasw`). Source `DS0` (or the
    /// prefix), destination `DS1`.
    fn nec_string_once<B: crate::Bus>(
        &mut self,
        bus: &mut B,
        col: usize,
        opcode: u8,
        seg_override: Option<usize>,
    ) -> u32 {
        let word = opcode & 1 != 0;
        let d = self.str_step(word);
        let src = seg_override.unwrap_or(seg::DS);
        let si = self.gpr[reg16::SI];
        let di = self.gpr[reg16::DI];
        match opcode {
            0x6C | 0x6D => {
                let port = self.r16(reg16::DX);
                if word {
                    let v = bus.in_u16(port);
                    self.mem_write_u16(bus, seg::ES, di, v);
                } else {
                    let v = bus.in_u8(port);
                    self.mem_write_u8(bus, seg::ES, di, v);
                }
                self.gpr[reg16::DI] = di.wrapping_add(d);
                if word { [18, 10, 8][col] } else { 8 }
            }
            0x6E | 0x6F => {
                let port = self.r16(reg16::DX);
                if word {
                    let v = self.mem_read_u16(bus, src, si);
                    bus.out_u16(port, v);
                } else {
                    let v = self.mem_read_u8(bus, src, si);
                    bus.out_u8(port, v);
                }
                self.gpr[reg16::SI] = si.wrapping_add(d);
                if word { [18, 10, 8][col] } else { 8 }
            }
            0xA4 | 0xA5 => {
                if word {
                    let v = self.mem_read_u16(bus, src, si);
                    self.mem_write_u16(bus, seg::ES, di, v);
                } else {
                    let v = self.mem_read_u8(bus, src, si);
                    self.mem_write_u8(bus, seg::ES, di, v);
                }
                self.gpr[reg16::SI] = si.wrapping_add(d);
                self.gpr[reg16::DI] = di.wrapping_add(d);
                if word { [16, 16, 10][col] } else { [8, 8, 6][col] }
            }
            0xA6 | 0xA7 => {
                if word {
                    let a = self.mem_read_u16(bus, src, si);
                    let b = self.mem_read_u16(bus, seg::ES, di);
                    let _ = self.sub16(a, b, 0);
                } else {
                    let a = self.mem_read_u8(bus, src, si);
                    let b = self.mem_read_u8(bus, seg::ES, di);
                    let _ = self.sub8(a, b, 0);
                }
                self.gpr[reg16::SI] = si.wrapping_add(d);
                self.gpr[reg16::DI] = di.wrapping_add(d);
                14
            }
            0xAA | 0xAB => {
                if word {
                    self.mem_write_u16(bus, seg::ES, di, self.r16(reg16::AX));
                } else {
                    self.mem_write_u8(bus, seg::ES, di, self.r8(0));
                }
                self.gpr[reg16::DI] = di.wrapping_add(d);
                if word { Self::clkw(col, di, [8, 8, 5], [8, 4, 3]) } else { [4, 4, 3][col] }
            }
            0xAC | 0xAD => {
                if word {
                    let v = self.mem_read_u16(bus, src, si);
                    self.set_r16(reg16::AX, v);
                } else {
                    let v = self.mem_read_u8(bus, src, si);
                    self.set_r8(0, v);
                }
                self.gpr[reg16::SI] = si.wrapping_add(d);
                if word { Self::clkw(col, si, [8, 8, 5], [8, 4, 3]) } else { [4, 4, 3][col] }
            }
            _ => {
                // 0xAE / 0xAF: SCAS.
                if word {
                    let b = self.mem_read_u16(bus, seg::ES, di);
                    let _ = self.sub16(self.r16(reg16::AX), b, 0);
                } else {
                    let b = self.mem_read_u8(bus, seg::ES, di);
                    let _ = self.sub8(self.r8(0), b, 0);
                }
                self.gpr[reg16::DI] = di.wrapping_add(d);
                if word { Self::clkw(col, di, [8, 8, 5], [8, 4, 3]) } else { [4, 4, 3][col] }
            }
        }
    }

    #[inline(always)]
    fn str_step(&self, word: bool) -> u16 {
        let step = if word { 2u16 } else { 1u16 };
        if self.has_flag(flag::DF) { step.wrapping_neg() } else { step }
    }

    /// The clocks of a finished non-string instruction `opcode` (prefixes not counted), from
    /// what it recorded as it ran (`t_*`), plus MAME's other effects of the instruction on the
    /// queue (`CHANGE_PC`) and on interrupts (`m_no_interrupt`).
    #[inline(always)]
    pub(crate) fn nec_op_clocks(&mut self, col: usize, opcode: u8) -> u32 {
        let fixed = NEC_FIXED_CLK[usize::from(opcode)][col];
        if fixed != 0 { u32::from(fixed) } else { self.nec_op_clocks_dynamic(col, opcode) }
    }

    #[allow(clippy::too_many_lines, clippy::match_same_arms)]
    fn nec_op_clocks_dynamic(&mut self, col: usize, opcode: u8) -> u32 {
        let reg_op = self.t_reg;
        let c = match opcode {
            // ALU r/m, r and r, r/m.
            0x00 | 0x08 | 0x10 | 0x18 | 0x20 | 0x28 | 0x30 => {
                self.clkm(col, [2, 2, 2], [16, 16, 7])
            }
            0x38 | 0x02 | 0x0A | 0x12 | 0x1A | 0x22 | 0x2A | 0x32 | 0x3A => {
                self.clkm(col, [2, 2, 2], [11, 11, 6])
            }
            0x01 | 0x09 | 0x11 | 0x19 | 0x21 | 0x29 | 0x31 => {
                self.clkr(col, [24, 24, 11], [24, 16, 7], 2)
            }
            0x39 | 0x03 | 0x0B | 0x13 | 0x1B | 0x23 | 0x2B | 0x33 | 0x3B => {
                self.clkr(col, [15, 15, 8], [15, 11, 6], 2)
            }
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => [4, 4, 2][col],
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => [4, 4, 2][col],
            0x06 | 0x0E | 0x16 | 0x1E => [12, 8, 3][col],
            0x07 | 0x17 | 0x1F => [12, 8, 5][col],
            0x0F => self.nec_0f_clocks(col),
            0x27 | 0x2F => [3, 3, 2][col],
            0x37 | 0x3F => [7, 7, 4][col],
            0x40..=0x4F => 2,
            0x50..=0x57 => [12, 8, 3][col],
            0x58..=0x5F => [12, 8, 5][col],
            0x60 => [67, 35, 20][col],
            0x61 => [75, 43, 22][col],
            0x62 => 20,
            0x68 => Self::clkw(col, self.gpr[reg16::SP], [12, 12, 5], [12, 8, 5]),
            0x69 => self.clkm(col, [42, 42, 12], [52, 48, 16]),
            0x6A => Self::clkw(col, self.gpr[reg16::SP], [11, 11, 5], [11, 7, 3]),
            0x6B => self.clkm(col, [34, 34, 12], [44, 40, 16]),
            0x70..=0x7F => {
                // `JMP`: the queue is emptied whether or not the branch is taken.
                self.pf_reset = true;
                // A taken branch returns before `CLKS(4,4,3)`: it costs the table alone.
                if self.t_taken { [10, 10, 3][col] } else { [4, 4, 3][col] }
            }
            0x80 | 0x82 => {
                if self.t_is_reg() {
                    [4, 4, 2][col]
                } else if reg_op == 7 {
                    [13, 13, 6][col]
                } else {
                    [18, 18, 7][col]
                }
            }
            0x81 | 0x83 => {
                let odd = self.t_ea_odd();
                if self.t_is_reg() {
                    [4, 4, 2][col]
                } else if reg_op == 7 {
                    if odd { [17, 17, 8][col] } else { [17, 13, 6][col] }
                } else if odd {
                    [26, 26, 11][col]
                } else {
                    [26, 18, 7][col]
                }
            }
            0x84 => self.clkm(col, [2, 2, 2], [10, 10, 6]),
            0x85 => self.clkr(col, [14, 14, 8], [14, 10, 6], 2),
            0x86 => self.clkm(col, [3, 3, 3], [16, 18, 8]),
            0x87 => self.clkr(col, [24, 24, 12], [24, 16, 8], 3),
            0x88 => self.clkm(col, [2, 2, 2], [9, 9, 3]),
            0x89 => self.clkr(col, [13, 13, 5], [13, 9, 3], 2),
            0x8A => self.clkm(col, [2, 2, 2], [11, 11, 5]),
            0x8B => self.clkr(col, [15, 15, 7], [15, 11, 5], 2),
            0x8C => {
                if reg_op < 4 {
                    self.clkr(col, [14, 14, 5], [14, 10, 3], 2)
                } else {
                    0
                }
            }
            0x8D => [4, 4, 2][col],
            0x8E => {
                // Any segment register load holds interrupts off for one instruction.
                self.irq_inhibit = true;
                self.clkr(col, [15, 15, 7], [15, 11, 5], 2)
            }
            0x8F => 21,
            0x90..=0x97 => 3,
            0x98 => 2,
            0x99 => 4,
            0x9A => {
                self.pf_reset = true;
                Self::clkw(col, self.gpr[reg16::SP], [29, 29, 13], [29, 21, 9])
            }
            0x9B => 5,
            0x9C => [12, 8, 3][col],
            0x9D => [12, 8, 5][col],
            0x9E | 0x9F => [3, 3, 2][col],
            0xA0 => [10, 10, 5][col],
            0xA1 => Self::clkw(col, self.t_addr, [14, 14, 7], [14, 10, 5]),
            0xA2 => [9, 9, 3][col],
            0xA3 => Self::clkw(col, self.t_addr, [13, 13, 5], [13, 9, 3]),
            0xA8 | 0xA9 => [4, 4, 2][col],
            0xB0..=0xBF => [4, 4, 2][col],
            0xC0 | 0xD2 => self.clkm(col, [7, 7, 2], [19, 19, 6]) + self.shift_extra(),
            0xC1 | 0xD3 => self.clkm(col, [7, 7, 2], [27, 19, 6]) + self.shift_extra(),
            0xC2 => {
                self.pf_reset = true;
                [24, 24, 10][col]
            }
            0xC3 => {
                self.pf_reset = true;
                [19, 19, 10][col]
            }
            0xC4 | 0xC5 => Self::clkw(col, u16::from(self.t_ea_odd()), [26, 26, 14], [26, 18, 10]),
            0xC6 => {
                if self.t_is_reg() {
                    4
                } else {
                    11
                }
            }
            0xC7 => {
                if self.t_is_reg() {
                    4
                } else {
                    15
                }
            }
            0xC8 => 23 + 16 * self.t_count.saturating_sub(1),
            0xC9 => 8,
            0xCA => {
                self.pf_reset = true;
                [32, 32, 16][col]
            }
            0xCB => {
                self.pf_reset = true;
                [29, 29, 16][col]
            }
            0xCC | 0xCD => [50, 50, 24][col],
            0xCE => {
                if self.t_int != 0 {
                    [52, 52, 26][col]
                } else {
                    3
                }
            }
            0xCF => {
                // `IRET` runs `i_popf` as well.
                self.pf_reset = true;
                [39, 39, 19][col] + [12, 8, 5][col]
            }
            // SHL, SHR and SHRA by one add their count's clock (`SHL_BYTE(1)` and so on); the rotates
            // do not.
            0xD0 => self.clkm(col, [6, 6, 2], [16, 16, 7]) + self.shift_by_one(),
            0xD1 => self.clkm(col, [6, 6, 2], [24, 16, 7]) + self.shift_by_one(),
            0xD4 => [15, 15, 12][col],
            0xD5 => [7, 7, 8][col],
            0xD6 => 3,
            0xD7 => [9, 9, 5][col],
            // MAME has no `FPO2` (`0x66`, `0x67`: `i_invalid`); the V30 has it, as `FPO1`.
            0xD8..=0xDF | 0x66 | 0x67 => 2,
            0xE0 | 0xE1 => {
                if self.t_taken {
                    [14, 14, 6][col]
                } else {
                    [5, 5, 3][col]
                }
            }
            0xE2 | 0xE3 => {
                if self.t_taken {
                    [13, 13, 6][col]
                } else {
                    [5, 5, 3][col]
                }
            }
            0xE4 => [9, 9, 5][col],
            0xE5 => Self::clkw(col, self.t_addr, [13, 13, 7], [13, 9, 5]),
            0xE6 => [8, 8, 3][col],
            0xE7 => Self::clkw(col, self.t_addr, [12, 12, 5], [12, 8, 3]),
            0xE8 => {
                self.pf_reset = true;
                24
            }
            0xE9 => {
                self.pf_reset = true;
                15
            }
            0xEA => {
                self.pf_reset = true;
                27
            }
            0xEB => 12,
            0xEC => [8, 8, 5][col],
            0xED => Self::clkw(col, self.gpr[reg16::DX], [12, 12, 7], [12, 8, 5]),
            0xEE => [8, 8, 3][col],
            0xEF => Self::clkw(col, self.gpr[reg16::DX], [12, 12, 5], [12, 8, 3]),
            // `HLT` costs nothing: it ends the run.
            0xF4 => 0,
            0xF5 | 0xF8 | 0xF9 | 0xFA | 0xFC | 0xFD => 2,
            0xFB => {
                // `EI` does not hold interrupts off.
                self.irq_inhibit = false;
                2
            }
            0xF6 => match reg_op {
                0 => self.reg_mem(4, 11),
                2 | 3 => self.reg_mem(2, 16),
                4 => self.clkm(col, [30, 30, 8], [36, 36, 12]),
                5 => self.clkm(col, [47, 47, 8], [57, 53, 12]),
                6 => self.clkm(col, [25, 25, 11], [35, 31, 15]),
                7 => self.clkm(col, [43, 43, 17], [53, 49, 20]),
                _ => 0,
            },
            0xF7 => match reg_op {
                0 => self.reg_mem(4, 11),
                2 | 3 => self.reg_mem(2, 16),
                4 => self.clkm(col, [30, 30, 12], [36, 36, 16]),
                5 => self.clkm(col, [47, 47, 12], [57, 53, 16]),
                6 => self.clkm(col, [25, 25, 19], [35, 31, 23]),
                7 => self.clkm(col, [43, 43, 24], [53, 49, 28]),
                _ => 0,
            },
            0xFE => match reg_op {
                0 | 1 => self.clkm(col, [2, 2, 2], [16, 16, 7]),
                _ => 0,
            },
            0xFF => match reg_op {
                0 | 1 => self.clkm(col, [2, 2, 2], [24, 16, 7]),
                2 => {
                    self.pf_reset = true;
                    self.reg_mem(16, 20)
                }
                3 => {
                    self.pf_reset = true;
                    self.reg_mem(16, 26)
                }
                4 => {
                    self.pf_reset = true;
                    13
                }
                5 => {
                    self.pf_reset = true;
                    15
                }
                6 => 4,
                _ => 0,
            },
            // Invalid opcodes (`i_invalid`).
            _ => 10,
        };
        c + self.t_int
    }

    #[inline(always)]
    fn reg_mem(&self, reg: u32, mem: u32) -> u32 {
        if self.t_is_reg() { reg } else { mem }
    }

    /// The count's clock of `SHL`, `SHR` and `SHRA` by one (`/4`, `/5`, `/7`).
    #[inline(always)]
    fn shift_by_one(&self) -> u32 {
        u32::from(matches!(self.t_reg, 4 | 5 | 7))
    }

    /// One clock for each step of a shift or rotate by a count (`SHLA`, `/6`, does nothing).
    #[inline(always)]
    fn shift_extra(&self) -> u32 {
        if self.t_reg == 6 { 0 } else { self.t_count }
    }

    /// Clocks of the `0x0F` instructions (`i_pre_nec`).
    fn nec_0f_clocks(&mut self, col: usize) -> u32 {
        let digits = u32::from(self.r8(1)).div_ceil(2);
        match self.t_op2 {
            0x10 | 0x11 => [3, 3, 4][col],
            0x12 | 0x13 => [5, 5, 4][col],
            0x14..=0x17 => 4,
            0x18 | 0x19 => 4,
            0x1A | 0x1B => [6, 6, 4][col],
            0x1C..=0x1F => [5, 5, 4][col],
            0x20 | 0x22 => [7, 7, 2][col] + digits * [19, 19, 18][col],
            0x26 => [7, 7, 2][col] + digits * [19, 19, 14][col],
            0x28 => self.clkm(col, [13, 13, 9], [28, 28, 15]),
            0x2A => self.clkm(col, [17, 17, 13], [32, 32, 19]),
            0x31 => {
                if self.gpr[reg16::DI] & 1 != 0 {
                    [113, 113, 77][col]
                } else {
                    [113, 117, 69][col]
                }
            }
            0x33 => {
                if self.gpr[reg16::SI] & 1 != 0 {
                    [59, 59, 63][col]
                } else {
                    [59, 55, 62][col]
                }
            }
            0x39 => {
                if self.gpr[reg16::DI] & 1 != 0 {
                    [103, 103, 77][col]
                } else {
                    [103, 87, 69][col]
                }
            }
            0x3B => {
                if self.gpr[reg16::SI] & 1 != 0 {
                    [52, 52, 63][col]
                } else {
                    [52, 44, 62][col]
                }
            }
            0xE0 | 0xF0 => 12,
            0xFF => {
                // `BRKEM` (`nec_brk`): its `PUSHF` as well, but on the V33 it does nothing.
                self.pf_reset = true;
                50 + [12, 8, 0][col]
            }
            _ => 0,
        }
    }

    /// Whether this is `SHLA` (`/6` of the shift group), which MAME leaves undone on the V20,
    /// V30 and V33.
    #[inline(always)]
    pub(crate) fn nec_shla(&self, op: usize) -> bool {
        op == 6 && self.nec_col().is_some()
    }

    /// `DIVU`/`DIV` as MAME's `DIVUB`, `DIVB`, `DIVUW` and `DIVW` do them (`necmacro.h`): a zero
    /// divisor clears CY and V and raises INT 0; signed quotients past +-0x7F (+-0x7FFF)
    /// overflow; the V20 and V30 set CY and V when the quotient fits and clear them when it does
    /// not; the V33 stores the truncated quotient even when it overflows.
    pub(crate) fn nec_div<B: crate::Bus>(
        &mut self,
        bus: &mut B,
        col: usize,
        divisor: u16,
        word: bool,
        signed: bool,
    ) {
        if divisor == 0 {
            self.put_flag(flag::CF, false);
            self.put_flag(flag::OF, false);
            self.interrupt(bus, 0);
            return;
        }
        let ax = self.r16(reg16::AX);
        let dx = self.r16(reg16::DX);
        let (quot, rem, overflow) = match (word, signed) {
            (false, false) => {
                let (q, r) = (i64::from(ax / divisor), i64::from(ax % divisor));
                (q, r, q > 0xFF)
            }
            (false, true) => {
                let (n, d) = (i64::from(ax as i16), i64::from(divisor as u8 as i8));
                let q = n / d;
                (q, n % d, !(-0x7F..=0x7F).contains(&q))
            }
            (true, false) => {
                let n = (u32::from(dx) << 16) | u32::from(ax);
                let d = u32::from(divisor);
                let q = i64::from(n / d);
                (q, i64::from(n % d), q > 0xFFFF)
            }
            (true, true) => {
                let n = i64::from(((u32::from(dx) << 16) | u32::from(ax)) as i32);
                let d = i64::from(divisor as i16);
                let q = n / d;
                (q, n % d, !(-0x7FFF..=0x7FFF).contains(&q))
            }
        };
        if col < 2 {
            self.put_flag(flag::CF, !overflow);
            self.put_flag(flag::OF, !overflow);
        }
        if overflow {
            self.interrupt(bus, 0);
        }
        if !overflow || col == 2 {
            if word {
                self.set_r16(reg16::AX, quot as u16);
                self.set_r16(reg16::DX, rem as u16);
            } else {
                self.set_r8(0, quot as u8);
                self.set_r8(4, rem as u8);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Bus;

    struct Ram(Vec<u8>);

    impl Bus for Ram {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.0[addr as usize & 0xF_FFFF]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            self.0[addr as usize & 0xF_FFFF] = val;
        }
    }

    fn boot(model: Model, code: &[u8]) -> (V30, Ram) {
        let mut ram = Ram(vec![0; 1 << 20]);
        ram.0[..code.len()].copy_from_slice(code);
        let mut cpu = V30::with_model(model);
        cpu.sreg = [0, 0, 0, 0];
        cpu.gpr[reg16::SP] = 0x8000;
        (cpu, ram)
    }

    /// One instruction's own clocks, without the queue.
    fn clocks(model: Model, code: &[u8], setup: impl FnOnce(&mut V30)) -> u32 {
        let (mut cpu, mut ram) = boot(model, code);
        setup(&mut cpu);
        cpu.exec_instruction(&mut ram, 0, i64::MAX)
    }

    #[test]
    fn register_and_memory_forms_and_word_parity_follow_mame() {
        // MOV AW,BW; MOV AW,[BW]; MOV [BW],AW (`i_mov_r16w`, `i_mov_wr16`).
        assert_eq!(clocks(Model::V30, &[0x8B, 0xC3], |_| {}), 2);
        assert_eq!(clocks(Model::V30, &[0x8B, 0x07], |c| c.gpr[reg16::BX] = 0x100), 11);
        assert_eq!(clocks(Model::V30, &[0x8B, 0x07], |c| c.gpr[reg16::BX] = 0x101), 15);
        assert_eq!(clocks(Model::V30, &[0x89, 0x07], |c| c.gpr[reg16::BX] = 0x100), 9);
        assert_eq!(clocks(Model::V20, &[0x89, 0x07], |c| c.gpr[reg16::BX] = 0x100), 13);
        assert_eq!(clocks(Model::V33, &[0x89, 0x07], |c| c.gpr[reg16::BX] = 0x100), 3);
        // A segment prefix costs 2.
        assert_eq!(clocks(Model::V30, &[0x26, 0x8B, 0x07], |c| c.gpr[reg16::BX] = 0x100), 13);
    }

    #[test]
    fn branches_calls_and_multiplies_follow_mame() {
        // SHR CW,1 is 6 plus its count's clock; ROL CW,1 is 6.
        assert_eq!(clocks(Model::V30, &[0xD1, 0xE9], |_| {}), 7);
        assert_eq!(clocks(Model::V30, &[0xD1, 0xC1], |_| {}), 6);
        let jz = [0x74, 0x10];
        assert_eq!(clocks(Model::V30, &jz, |c| c.flags |= flag::ZF), 10);
        assert_eq!(clocks(Model::V30, &jz, |c| c.flags &= !flag::ZF), 4);
        assert_eq!(clocks(Model::V33, &jz, |c| c.flags |= flag::ZF), 3);
        assert_eq!(clocks(Model::V30, &[0xE8, 0x00, 0x01], |_| {}), 24);
        assert_eq!(clocks(Model::V30, &[0xF6, 0xE1], |_| {}), 30); // MULU CL
        assert_eq!(clocks(Model::V30, &[0xD3, 0xE0], |c| c.set_r8(1, 5)), 7 + 5); // SHL AW,CL
        // INT 21h: `nec_interrupt`'s PUSHF (8) and the instruction's 50.
        assert_eq!(clocks(Model::V30, &[0xCD, 0x21], |_| {}), 58);
    }

    #[test]
    fn rep_string_costs_two_and_each_iteration() {
        let (mut cpu, mut ram) = boot(Model::V30, &[0xF3, 0xA5]); // REP MOVSW
        cpu.gpr[reg16::SI] = 0x100;
        cpu.gpr[reg16::DI] = 0x200;
        cpu.gpr[reg16::CX] = 5;
        assert_eq!(cpu.exec_instruction(&mut ram, 0, i64::MAX), 2 + 5 * 16);
        assert_eq!((cpu.gpr[reg16::CX], cpu.ip), (0, 2));
    }

    #[test]
    fn rep_stops_when_the_run_ends_and_goes_on_in_the_next() {
        let (mut cpu, mut ram) = boot(Model::V30, &[0xF3, 0xAB]); // REP STOSW, even DI: 4 each
        cpu.gpr[reg16::DI] = 0x200;
        cpu.gpr[reg16::CX] = 10;
        assert_eq!(cpu.run(&mut ram, 10), 10);
        assert_eq!((cpu.gpr[reg16::CX], cpu.ip), (8, 0));
        // Resumed: 2 more for the restart and 4 for each of the 8 left.
        assert_eq!(cpu.run(&mut ram, 34), 34);
        assert_eq!((cpu.gpr[reg16::CX], cpu.ip), (0, 2));
    }

    #[test]
    fn prefetch_queue_adds_fetch_time_only_when_it_is_empty() {
        // MOV AW,1234h from an empty queue: 4 clocks, 3 bytes, one fetch hidden: 4 + 2 * 2.
        let (mut cpu, mut ram) = boot(Model::V30, &[0xB8, 0x34, 0x12]);
        assert_eq!(cpu.step(&mut ram), 8);
        // After MULU CL (30 clocks) has filled the queue, the same costs 4.
        let (mut cpu, mut ram) = boot(Model::V30, &[0xF6, 0xE1, 0xB8, 0x34, 0x12]);
        assert_eq!(cpu.step(&mut ram), 30);
        assert_eq!(cpu.step(&mut ram), 4);
    }

    #[test]
    fn hlt_uses_up_the_run() {
        let (mut cpu, mut ram) = boot(Model::V30, &[0xF4]);
        assert_eq!(cpu.run(&mut ram, 100), 100 + 2);
        assert!(cpu.halted);
        assert_eq!(cpu.run(&mut ram, 50), 50);
    }

    #[test]
    fn v30mz_keeps_its_own_counts() {
        assert_eq!(clocks(Model::V30mz, &[0x8B, 0xC3], |_| {}), 1);
        assert_eq!(clocks(Model::V30mz, &[0xE8, 0x00, 0x01], |_| {}), 5);
    }
}
