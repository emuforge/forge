//! 32-bit ARM instruction execution, ported from mGBA's `src/arm/isa-arm.c` and
//! `include/mgba/internal/arm/emitter-arm.h` (MPL-2.0).
//!
//! Copyright (c) 2013-2024 Jeffrey Pfau
//! This Source Code Form is subject to the terms of the Mozilla Public
//! License, v. 2.0. If a copy of the MPL was not distributed with this
//! file, You can obtain one at http://mozilla.org/MPL/2.0/.

use crate::{
    ARM_LR, ARM_PC, Arm7Tdmi, ArmArch, ArmBus, ExecutionMode, LsmDirection, PrivilegeMode,
    WORD_SIZE_ARM, WORD_SIZE_THUMB, borrow_from_sub, borrow_from_sub_carry, carry_from_add,
    overflow_add, overflow_sub, smul_wait_cycles, umul_wait_cycles,
};

const PSR_USER_MASK: u32 = 0xF000_0000;
const PSR_PRIV_MASK: u32 = 0x0000_00CF;
const PSR_STATE_MASK: u32 = 0x0000_0020;

/// Compact 1-byte decoded ARM instruction class (4 KiB table in L1 cache).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ArmOp {
    AluRegImm,
    AluRegReg,
    AluImm,
    Mul,
    Mla,
    Umull,
    Umlal,
    Smull,
    Smlal,
    Swp,
    Swpb,
    Mrs,
    MrsR,
    Msr,
    MsrR,
    MsrI,
    MsrRI,
    Bx,
    Bkpt,
    LdrImm,
    StrImm,
    LdrbImm,
    StrbImm,
    LdrtImm,
    StrtImm,
    LdrbtImm,
    StrbtImm,
    LdrReg,
    StrReg,
    LdrbReg,
    StrbReg,
    LdrtReg,
    StrtReg,
    LdrbtReg,
    StrbtReg,
    Ldrh,
    Strh,
    Ldrsb,
    Ldrsh,
    Ldm,
    Stm,
    B,
    Bl,
    Cdp,
    Mcr,
    Mrc,
    Ldc,
    Stc,
    Swi,
    Ill,
}

const fn build_arm_table() -> [ArmOp; 4096] {
    let mut table = [ArmOp::Ill; 4096];
    let mut idx = 0usize;
    while idx < 4096 {
        let row = idx >> 4;
        let sub = idx & 0xF;
        table[idx] = match row {
            0x00..=0x0F => match sub {
                0x9 => match row {
                    0x00 | 0x01 => ArmOp::Mul,
                    0x02 | 0x03 => ArmOp::Mla,
                    0x08 | 0x09 => ArmOp::Umull,
                    0x0A | 0x0B => ArmOp::Umlal,
                    0x0C | 0x0D => ArmOp::Smull,
                    0x0E | 0x0F => ArmOp::Smlal,
                    _ => ArmOp::Ill,
                },
                0xB => {
                    if (row & 1) != 0 {
                        ArmOp::Ldrh
                    } else {
                        ArmOp::Strh
                    }
                }
                0xD => {
                    if (row & 1) != 0 {
                        ArmOp::Ldrsb
                    } else {
                        ArmOp::Ill
                    }
                }
                0xF => {
                    if (row & 1) != 0 {
                        ArmOp::Ldrsh
                    } else {
                        ArmOp::Ill
                    }
                }
                _ => {
                    if (sub & 1) != 0 {
                        ArmOp::AluRegReg
                    } else {
                        ArmOp::AluRegImm
                    }
                }
            },
            0x10 => match sub {
                0x0 => ArmOp::Mrs,
                0x9 => ArmOp::Swp,
                0xB => ArmOp::Strh,
                _ => ArmOp::Ill,
            },
            0x12 => match sub {
                0x0 => ArmOp::Msr,
                0x1 => ArmOp::Bx,
                0x7 => ArmOp::Bkpt,
                0xB => ArmOp::Strh,
                _ => ArmOp::Ill,
            },
            0x14 => match sub {
                0x0 => ArmOp::MrsR,
                0x9 => ArmOp::Swpb,
                0xB => ArmOp::Strh,
                _ => ArmOp::Ill,
            },
            0x16 => match sub {
                0x0 => ArmOp::MsrR,
                0xB => ArmOp::Strh,
                _ => ArmOp::Ill,
            },
            0x11 | 0x13 | 0x15 | 0x17 | 0x18..=0x1F => match sub {
                0x9 => ArmOp::Ill,
                0xB => {
                    if (row & 1) != 0 {
                        ArmOp::Ldrh
                    } else {
                        ArmOp::Strh
                    }
                }
                0xD => {
                    if (row & 1) != 0 {
                        ArmOp::Ldrsb
                    } else {
                        ArmOp::Ill
                    }
                }
                0xF => {
                    if (row & 1) != 0 {
                        ArmOp::Ldrsh
                    } else {
                        ArmOp::Ill
                    }
                }
                _ => {
                    if (sub & 1) != 0 {
                        ArmOp::AluRegReg
                    } else {
                        ArmOp::AluRegImm
                    }
                }
            },
            0x20..=0x3F => match row {
                0x32 => ArmOp::MsrI,
                0x36 => ArmOp::MsrRI,
                _ => ArmOp::AluImm,
            },
            0x40..=0x5F => {
                let p = (row & 0x10) != 0;
                let b = (row & 0x04) != 0;
                let w = (row & 0x02) != 0;
                let l = (row & 0x01) != 0;
                if !p && w {
                    match (b, l) {
                        (false, false) => ArmOp::StrtImm,
                        (false, true) => ArmOp::LdrtImm,
                        (true, false) => ArmOp::StrbtImm,
                        (true, true) => ArmOp::LdrbtImm,
                    }
                } else {
                    match (b, l) {
                        (false, false) => ArmOp::StrImm,
                        (false, true) => ArmOp::LdrImm,
                        (true, false) => ArmOp::StrbImm,
                        (true, true) => ArmOp::LdrbImm,
                    }
                }
            }
            0x60..=0x7F => {
                if (sub & 1) != 0 {
                    ArmOp::Ill
                } else {
                    let p = (row & 0x10) != 0;
                    let b = (row & 0x04) != 0;
                    let w = (row & 0x02) != 0;
                    let l = (row & 0x01) != 0;
                    if !p && w {
                        match (b, l) {
                            (false, false) => ArmOp::StrtReg,
                            (false, true) => ArmOp::LdrtReg,
                            (true, false) => ArmOp::StrbtReg,
                            (true, true) => ArmOp::LdrbtReg,
                        }
                    } else {
                        match (b, l) {
                            (false, false) => ArmOp::StrReg,
                            (false, true) => ArmOp::LdrReg,
                            (true, false) => ArmOp::StrbReg,
                            (true, true) => ArmOp::LdrbReg,
                        }
                    }
                }
            }
            0x80..=0x9F => {
                if (row & 1) != 0 {
                    ArmOp::Ldm
                } else {
                    ArmOp::Stm
                }
            }
            0xA0..=0xAF => ArmOp::B,
            0xB0..=0xBF => ArmOp::Bl,
            0xC0..=0xDF => {
                if (row & 1) != 0 {
                    ArmOp::Ldc
                } else {
                    ArmOp::Stc
                }
            }
            0xE0..=0xEF => {
                if (sub & 1) == 0 {
                    ArmOp::Cdp
                } else if (row & 1) != 0 {
                    ArmOp::Mrc
                } else {
                    ArmOp::Mcr
                }
            }
            0xF0..=0xFF => ArmOp::Swi,
            _ => ArmOp::Ill,
        };
        idx += 1;
    }
    table
}

static ARM_TABLE: [ArmOp; 4096] = build_arm_table();

impl Arm7Tdmi {
    /// Fetch and execute one 32-bit ARM instruction.
    #[inline(always)]
    pub(crate) fn arm_step<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        let opcode = self.prefetch[0];
        self.prefetch[0] = self.prefetch[1];
        self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add(WORD_SIZE_ARM);
        self.prefetch[1] = bus.fetch32(self.gprs[ARM_PC] & self.active_mask);

        let cond = opcode >> 28;
        if cond != 0xE && !self.condition_met(cond) {
            self.cycles += 1 + self.active_seq_cycles32;
            return;
        }

        let idx = (((opcode >> 16) & 0xFF0) | ((opcode >> 4) & 0x00F)) as usize;
        let op = ARM_TABLE[idx];
        let mut cycles = 1 + self.active_seq_cycles32;

        match op {
            ArmOp::AluImm => {
                let rotate = (opcode & 0x0000_0F00) >> 7;
                let imm = opcode & 0xFF;
                if rotate == 0 {
                    self.shifter_operand = imm;
                    self.shifter_carry_out = self.cpsr.c();
                } else {
                    let val = imm.rotate_right(rotate);
                    self.shifter_operand = val;
                    self.shifter_carry_out = (val >> 31) != 0;
                }
                self.arm_alu(bus, opcode, false, &mut cycles);
            }
            ArmOp::AluRegImm => {
                let rm = (opcode & 0xF) as usize;
                let val = self.gprs[rm];
                let imm = (opcode >> 7) & 0x1F;
                match (opcode >> 5) & 3 {
                    0 => {
                        // LSL #imm
                        if imm == 0 {
                            self.shifter_operand = val;
                            self.shifter_carry_out = self.cpsr.c();
                        } else {
                            self.shifter_operand = val << imm;
                            self.shifter_carry_out = ((val >> (32 - imm)) & 1) != 0;
                        }
                    }
                    1 => {
                        // LSR #imm
                        if imm != 0 {
                            self.shifter_operand = val >> imm;
                            self.shifter_carry_out = ((val >> (imm - 1)) & 1) != 0;
                        } else {
                            self.shifter_operand = 0;
                            self.shifter_carry_out = (val >> 31) != 0;
                        }
                    }
                    2 => {
                        // ASR #imm
                        if imm != 0 {
                            self.shifter_operand = ((val as i32) >> imm) as u32;
                            self.shifter_carry_out = ((val >> (imm - 1)) & 1) != 0;
                        } else {
                            let sign = ((val as i32) >> 31) as u32;
                            self.shifter_carry_out = sign != 0;
                            self.shifter_operand = sign;
                        }
                    }
                    _ => {
                        // ROR #imm / RRX
                        if imm != 0 {
                            self.shifter_operand = val.rotate_right(imm);
                            self.shifter_carry_out = ((val >> (imm - 1)) & 1) != 0;
                        } else {
                            self.shifter_operand = (u32::from(self.cpsr.c()) << 31) | (val >> 1);
                            self.shifter_carry_out = (val & 1) != 0;
                        }
                    }
                }
                self.arm_alu(bus, opcode, false, &mut cycles);
            }
            ArmOp::AluRegReg => {
                let rm = (opcode & 0xF) as usize;
                let rs = ((opcode >> 8) & 0xF) as usize;
                self.cycles += 1;
                let mut val = self.gprs[rm];
                if rm == ARM_PC {
                    val = val.wrapping_add(4);
                }
                let shift = self.gprs[rs] & 0xFF;
                match (opcode >> 5) & 3 {
                    0 => {
                        // LSL Rs
                        if shift == 0 {
                            self.shifter_operand = val;
                            self.shifter_carry_out = self.cpsr.c();
                        } else if shift < 32 {
                            self.shifter_operand = val << shift;
                            self.shifter_carry_out = ((val >> (32 - shift)) & 1) != 0;
                        } else if shift == 32 {
                            self.shifter_operand = 0;
                            self.shifter_carry_out = (val & 1) != 0;
                        } else {
                            self.shifter_operand = 0;
                            self.shifter_carry_out = false;
                        }
                    }
                    1 => {
                        // LSR Rs
                        if shift == 0 {
                            self.shifter_operand = val;
                            self.shifter_carry_out = self.cpsr.c();
                        } else if shift < 32 {
                            self.shifter_operand = val >> shift;
                            self.shifter_carry_out = ((val >> (shift - 1)) & 1) != 0;
                        } else if shift == 32 {
                            self.shifter_operand = 0;
                            self.shifter_carry_out = (val >> 31) != 0;
                        } else {
                            self.shifter_operand = 0;
                            self.shifter_carry_out = false;
                        }
                    }
                    2 => {
                        // ASR Rs
                        if shift == 0 {
                            self.shifter_operand = val;
                            self.shifter_carry_out = self.cpsr.c();
                        } else if shift < 32 {
                            self.shifter_operand = ((val as i32) >> shift) as u32;
                            self.shifter_carry_out = ((val >> (shift - 1)) & 1) != 0;
                        } else if (self.gprs[rm] >> 31) != 0 {
                            self.shifter_operand = 0xFFFF_FFFF;
                            self.shifter_carry_out = true;
                        } else {
                            self.shifter_operand = 0;
                            self.shifter_carry_out = false;
                        }
                    }
                    _ => {
                        // ROR Rs
                        let rotate = shift & 0x1F;
                        if shift == 0 {
                            self.shifter_operand = val;
                            self.shifter_carry_out = self.cpsr.c();
                        } else if rotate != 0 {
                            self.shifter_operand = val.rotate_right(rotate);
                            self.shifter_carry_out = ((val >> (rotate - 1)) & 1) != 0;
                        } else {
                            self.shifter_operand = val;
                            self.shifter_carry_out = (val >> 31) != 0;
                        }
                    }
                }
                self.arm_alu(bus, opcode, true, &mut cycles);
            }
            ArmOp::Mul => {
                let rd = ((opcode >> 16) & 0xF) as usize;
                let rs = ((opcode >> 8) & 0xF) as usize;
                let rm = (opcode & 0xF) as usize;
                if rd != ARM_PC {
                    let wait = smul_wait_cycles(self.gprs[rs], 0);
                    cycles += bus.stall(self, wait);
                    let res = self.gprs[rm].wrapping_mul(self.gprs[rs]);
                    self.gprs[rd] = res;
                    if (opcode & (1 << 20)) != 0 {
                        self.cpsr.set_nzc(res, self.shifter_carry_out);
                    }
                }
                cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
            }
            ArmOp::Mla => {
                let rd = ((opcode >> 12) & 0xF) as usize;
                let rd_hi = ((opcode >> 16) & 0xF) as usize;
                let rs = ((opcode >> 8) & 0xF) as usize;
                let rm = (opcode & 0xF) as usize;
                if rd_hi != ARM_PC && rd != ARM_PC {
                    let wait = smul_wait_cycles(self.gprs[rs], 1);
                    cycles += bus.stall(self, wait);
                    let res = self.gprs[rm].wrapping_mul(self.gprs[rs]).wrapping_add(self.gprs[rd]);
                    self.gprs[rd_hi] = res;
                    if (opcode & (1 << 20)) != 0 {
                        self.cpsr.set_nzc(res, self.shifter_carry_out);
                    }
                }
                cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
            }
            ArmOp::Umull => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    let rd = ((opcode >> 12) & 0xF) as usize;
                    let rd_hi = ((opcode >> 16) & 0xF) as usize;
                    let rs = ((opcode >> 8) & 0xF) as usize;
                    let rm = (opcode & 0xF) as usize;
                    if rd_hi != ARM_PC && rd != ARM_PC {
                        let wait = umul_wait_cycles(self.gprs[rs], 1);
                        cycles += bus.stall(self, wait);
                        let d = u64::from(self.gprs[rm]) * u64::from(self.gprs[rs]);
                        let lo = d as u32;
                        let hi = (d >> 32) as u32;
                        self.gprs[rd] = lo;
                        self.gprs[rd_hi] = hi;
                        if (opcode & (1 << 20)) != 0 {
                            self.cpsr.set_n((hi >> 31) != 0);
                            self.cpsr.set_z((hi | lo) == 0);
                        }
                    }
                    cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
                }
            }
            ArmOp::Umlal => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    let rd = ((opcode >> 12) & 0xF) as usize;
                    let rd_hi = ((opcode >> 16) & 0xF) as usize;
                    let rs = ((opcode >> 8) & 0xF) as usize;
                    let rm = (opcode & 0xF) as usize;
                    if rd_hi != ARM_PC && rd != ARM_PC {
                        let wait = umul_wait_cycles(self.gprs[rs], 2);
                        cycles += bus.stall(self, wait);
                        let d = u64::from(self.gprs[rm]) * u64::from(self.gprs[rs])
                            + u64::from(self.gprs[rd]);
                        let lo = d as u32;
                        let hi = self.gprs[rd_hi].wrapping_add((d >> 32) as u32);
                        self.gprs[rd] = lo;
                        self.gprs[rd_hi] = hi;
                        if (opcode & (1 << 20)) != 0 {
                            self.cpsr.set_n((hi >> 31) != 0);
                            self.cpsr.set_z((hi | lo) == 0);
                        }
                    }
                    cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
                }
            }
            ArmOp::Smull => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    let rd = ((opcode >> 12) & 0xF) as usize;
                    let rd_hi = ((opcode >> 16) & 0xF) as usize;
                    let rs = ((opcode >> 8) & 0xF) as usize;
                    let rm = (opcode & 0xF) as usize;
                    if rd_hi != ARM_PC && rd != ARM_PC {
                        let wait = smul_wait_cycles(self.gprs[rs], 1);
                        cycles += bus.stall(self, wait);
                        let d = i64::from(self.gprs[rm] as i32) * i64::from(self.gprs[rs] as i32);
                        let lo = d as u32;
                        let hi = (d >> 32) as u32;
                        self.gprs[rd] = lo;
                        self.gprs[rd_hi] = hi;
                        if (opcode & (1 << 20)) != 0 {
                            self.cpsr.set_n((hi >> 31) != 0);
                            self.cpsr.set_z((hi | lo) == 0);
                        }
                    }
                    cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
                }
            }
            ArmOp::Smlal => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    let rd = ((opcode >> 12) & 0xF) as usize;
                    let rd_hi = ((opcode >> 16) & 0xF) as usize;
                    let rs = ((opcode >> 8) & 0xF) as usize;
                    let rm = (opcode & 0xF) as usize;
                    if rd_hi != ARM_PC && rd != ARM_PC {
                        let wait = smul_wait_cycles(self.gprs[rs], 2);
                        cycles += bus.stall(self, wait);
                        let d = (i64::from(self.gprs[rm] as i32) * i64::from(self.gprs[rs] as i32))
                            .wrapping_add(i64::from(self.gprs[rd]));
                        let lo = d as u32;
                        let hi = self.gprs[rd_hi].wrapping_add((d >> 32) as u32);
                        self.gprs[rd] = lo;
                        self.gprs[rd_hi] = hi;
                        if (opcode & (1 << 20)) != 0 {
                            self.cpsr.set_n((hi >> 31) != 0);
                            self.cpsr.set_z((hi | lo) == 0);
                        }
                    }
                    cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
                }
            }
            ArmOp::Swp => {
                let rm = (opcode & 0xF) as usize;
                let rd = ((opcode >> 12) & 0xF) as usize;
                let rn = ((opcode >> 16) & 0xF) as usize;
                let addr = self.gprs[rn];
                let d = bus.load32(self, addr, &mut cycles);
                bus.store32(self, addr, self.gprs[rm], &mut cycles);
                self.gprs[rd] = d;
            }
            ArmOp::Swpb => {
                let rm = (opcode & 0xF) as usize;
                let rd = ((opcode >> 12) & 0xF) as usize;
                let rn = ((opcode >> 16) & 0xF) as usize;
                let addr = self.gprs[rn];
                let d = bus.load8(self, addr, &mut cycles);
                bus.store8(self, addr, self.gprs[rm] as u8, &mut cycles);
                self.gprs[rd] = d;
            }
            ArmOp::Mrs => {
                let rd = ((opcode >> 12) & 0xF) as usize;
                self.gprs[rd] = self.cpsr.0;
            }
            ArmOp::MrsR => {
                let rd = ((opcode >> 12) & 0xF) as usize;
                self.gprs[rd] = self.spsr.0;
            }
            ArmOp::Msr => {
                let operand = self.gprs[(opcode & 0xF) as usize];
                self.arm_msr_cpsr(bus, opcode, operand);
            }
            ArmOp::MsrI => {
                let rotate = (opcode & 0x0000_0F00) >> 7;
                let operand = (opcode & 0xFF).rotate_right(rotate);
                self.arm_msr_cpsr(bus, opcode, operand);
            }
            ArmOp::MsrR => {
                let operand = self.gprs[(opcode & 0xF) as usize];
                self.arm_msr_spsr(opcode, operand);
            }
            ArmOp::MsrRI => {
                let rotate = (opcode & 0x0000_0F00) >> 7;
                let operand = (opcode & 0xFF).rotate_right(rotate);
                self.arm_msr_spsr(opcode, operand);
            }
            ArmOp::Bx => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    let rm = (opcode & 0xF) as usize;
                    let target = self.gprs[rm];
                    let mode =
                        if (target & 1) != 0 { ExecutionMode::Thumb } else { ExecutionMode::Arm };
                    self.set_mode(mode);
                    self.gprs[ARM_PC] = target & !1;
                    cycles += match self.execution_mode {
                        ExecutionMode::Thumb => self.write_pc_thumb(bus),
                        ExecutionMode::Arm => self.write_pc_arm(bus),
                    };
                }
            }
            ArmOp::Bkpt => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    let imm = (((opcode >> 4) & 0xFFF0) | (opcode & 0xF)) as u16;
                    bus.bkpt32(self, imm);
                    cycles = 0;
                }
            }
            ArmOp::LdrImm => {
                self.arm_load_store_mode2(bus, opcode, true, false, false, false, &mut cycles)
            }
            ArmOp::StrImm => {
                self.arm_load_store_mode2(bus, opcode, true, false, true, false, &mut cycles)
            }
            ArmOp::LdrbImm => {
                self.arm_load_store_mode2(bus, opcode, true, true, false, false, &mut cycles)
            }
            ArmOp::StrbImm => {
                self.arm_load_store_mode2(bus, opcode, true, true, true, false, &mut cycles)
            }
            ArmOp::LdrtImm => {
                self.arm_load_store_mode2(bus, opcode, true, false, false, true, &mut cycles)
            }
            ArmOp::StrtImm => {
                self.arm_load_store_mode2(bus, opcode, true, false, true, true, &mut cycles)
            }
            ArmOp::LdrbtImm => {
                self.arm_load_store_mode2(bus, opcode, true, true, false, true, &mut cycles)
            }
            ArmOp::StrbtImm => {
                self.arm_load_store_mode2(bus, opcode, true, true, true, true, &mut cycles)
            }
            ArmOp::LdrReg => {
                self.arm_load_store_mode2(bus, opcode, false, false, false, false, &mut cycles)
            }
            ArmOp::StrReg => {
                self.arm_load_store_mode2(bus, opcode, false, false, true, false, &mut cycles)
            }
            ArmOp::LdrbReg => {
                self.arm_load_store_mode2(bus, opcode, false, true, false, false, &mut cycles)
            }
            ArmOp::StrbReg => {
                self.arm_load_store_mode2(bus, opcode, false, true, true, false, &mut cycles)
            }
            ArmOp::LdrtReg => {
                self.arm_load_store_mode2(bus, opcode, false, false, false, true, &mut cycles)
            }
            ArmOp::StrtReg => {
                self.arm_load_store_mode2(bus, opcode, false, false, true, true, &mut cycles)
            }
            ArmOp::LdrbtReg => {
                self.arm_load_store_mode2(bus, opcode, false, true, false, true, &mut cycles)
            }
            ArmOp::StrbtReg => {
                self.arm_load_store_mode2(bus, opcode, false, true, true, true, &mut cycles)
            }
            ArmOp::Ldrh => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    self.arm_load_store_mode3(bus, opcode, 0, &mut cycles);
                }
            }
            ArmOp::Strh => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    self.arm_load_store_mode3(bus, opcode, 1, &mut cycles);
                }
            }
            ArmOp::Ldrsb => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    self.arm_load_store_mode3(bus, opcode, 2, &mut cycles);
                }
            }
            ArmOp::Ldrsh => {
                if self.arch == ArmArch::Armv3 {
                    bus.hit_illegal(self, opcode);
                } else {
                    self.arm_load_store_mode3(bus, opcode, 3, &mut cycles);
                }
            }
            ArmOp::Ldm => self.arm_ldm(bus, opcode, &mut cycles),
            ArmOp::Stm => self.arm_stm(bus, opcode, &mut cycles),
            ArmOp::B => {
                let offset = (((opcode << 8) as i32) >> 6) as u32;
                self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add(offset);
                cycles += self.write_pc_arm(bus);
            }
            ArmOp::Bl => {
                let offset = ((((opcode & 0x00FF_FFFF) << 8) as i32) >> 6) as u32;
                self.gprs[ARM_LR] = self.gprs[ARM_PC].wrapping_sub(WORD_SIZE_ARM);
                self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add(offset);
                cycles += self.write_pc_arm(bus);
            }
            ArmOp::Mrc => {
                let op1 = ((opcode >> 21) & 7) as u8;
                let op2 = ((opcode >> 5) & 7) as u8;
                let rd = ((opcode >> 12) & 0xF) as usize;
                let cp = ((opcode >> 8) & 0xF) as u8;
                let crn = ((opcode >> 16) & 0xF) as u8;
                let crm = (opcode & 0xF) as u8;
                if let Some(val) = bus.cp_mrc(self, cp, crn, crm, op1, op2) {
                    self.gprs[rd] = val;
                } else {
                    bus.hit_illegal(self, opcode);
                }
            }
            ArmOp::Mcr => {
                let op1 = ((opcode >> 21) & 7) as u8;
                let op2 = ((opcode >> 5) & 7) as u8;
                let rd = ((opcode >> 12) & 0xF) as usize;
                let cp = ((opcode >> 8) & 0xF) as u8;
                let crn = ((opcode >> 16) & 0xF) as u8;
                let crm = (opcode & 0xF) as u8;
                if !bus.cp_mcr(self, cp, crn, crm, op1, op2, self.gprs[rd]) {
                    bus.hit_illegal(self, opcode);
                }
            }
            ArmOp::Cdp => {
                let op1 = ((opcode >> 21) & 7) as u8;
                let op2 = ((opcode >> 5) & 7) as u8;
                let crd = ((opcode >> 12) & 0xF) as u8;
                let cp = ((opcode >> 8) & 0xF) as u8;
                let crn = ((opcode >> 16) & 0xF) as u8;
                let crm = (opcode & 0xF) as u8;
                if !bus.cp_cdp(self, cp, crn, crm, crd, op1, op2) {
                    bus.hit_illegal(self, opcode);
                }
            }
            ArmOp::Ldc | ArmOp::Stc => bus.hit_stub(self, opcode),
            ArmOp::Swi => bus.swi32(self, opcode & 0x00FF_FFFF),
            ArmOp::Ill => bus.hit_illegal(self, opcode),
        }

        self.cycles += cycles;
    }

    #[inline(always)]
    fn arm_alu<B: ArmBus + ?Sized>(
        &mut self,
        bus: &mut B,
        opcode: u32,
        reg_shift: bool,
        cycles: &mut i32,
    ) {
        let rd = ((opcode >> 12) & 0xF) as usize;
        let rn = ((opcode >> 16) & 0xF) as usize;
        let mut n = self.gprs[rn];
        if rn == ARM_PC && reg_shift {
            n = n.wrapping_add(WORD_SIZE_ARM);
        }
        let m = self.shifter_operand;
        let set_flags = (opcode & (1 << 20)) != 0;
        let alu_op = (opcode >> 21) & 0xF;

        let mut do_write = true;
        match alu_op {
            0x0 => {
                // AND
                let d = n & m;
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_neutral_s(bus, rd, d);
                }
            }
            0x1 => {
                // EOR
                let d = n ^ m;
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_neutral_s(bus, rd, d);
                }
            }
            0x2 => {
                // SUB
                let d = n.wrapping_sub(m);
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_sub_s(bus, rd, n, m, d);
                }
            }
            0x3 => {
                // RSB
                let d = m.wrapping_sub(n);
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_sub_s(bus, rd, m, n, d);
                }
            }
            0x4 => {
                // ADD
                let d = n.wrapping_add(m);
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_add_s(bus, rd, n, m, d);
                }
            }
            0x5 => {
                // ADC
                let d = n.wrapping_add(m).wrapping_add(u32::from(self.cpsr.c()));
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_add_s(bus, rd, n, m, d);
                }
            }
            0x6 => {
                // SBC
                let borrow = u32::from(!self.cpsr.c());
                let d = n.wrapping_sub(m).wrapping_sub(borrow);
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_sub_carry_s(bus, rd, n, m, d, borrow);
                }
            }
            0x7 => {
                // RSC
                let borrow = u32::from(!self.cpsr.c());
                let d = m.wrapping_sub(n).wrapping_sub(borrow);
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_sub_carry_s(bus, rd, m, n, d, borrow);
                }
            }
            0x8 => {
                // TST
                do_write = false;
                let d = n & m;
                self.arm_neutral_s(bus, rd, d);
            }
            0x9 => {
                // TEQ
                do_write = false;
                let d = n ^ m;
                self.arm_neutral_s(bus, rd, d);
            }
            0xA => {
                // CMP
                do_write = false;
                let d = n.wrapping_sub(m);
                self.arm_sub_s(bus, rd, n, m, d);
            }
            0xB => {
                // CMN
                do_write = false;
                let d = n.wrapping_add(m);
                self.arm_add_s(bus, rd, n, m, d);
            }
            0xC => {
                // ORR
                let d = n | m;
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_neutral_s(bus, rd, d);
                }
            }
            0xD => {
                // MOV
                let d = m;
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_neutral_s(bus, rd, d);
                }
            }
            0xE => {
                // BIC
                let d = n & !m;
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_neutral_s(bus, rd, d);
                }
            }
            _ => {
                // MVN
                let d = !m;
                self.gprs[rd] = d;
                if set_flags {
                    self.arm_neutral_s(bus, rd, d);
                }
            }
        }

        if do_write && rd == ARM_PC {
            *cycles += match self.execution_mode {
                ExecutionMode::Arm => self.write_pc_arm(bus),
                ExecutionMode::Thumb => self.write_pc_thumb(bus),
            };
        }
    }

    #[inline(always)]
    fn arm_add_s<B: ArmBus + ?Sized>(&mut self, bus: &mut B, rd: usize, m: u32, n: u32, d: u32) {
        if rd == ARM_PC && self.cpsr.priv_mode().has_spsr() {
            self.cpsr = self.spsr;
            self.read_cpsr(bus);
        } else {
            self.cpsr.set_nzcv(d, carry_from_add(m, n, d), overflow_add(m, n, d));
        }
    }

    #[inline(always)]
    fn arm_sub_s<B: ArmBus + ?Sized>(&mut self, bus: &mut B, rd: usize, m: u32, n: u32, d: u32) {
        if rd == ARM_PC && self.cpsr.priv_mode().has_spsr() {
            self.cpsr = self.spsr;
            self.read_cpsr(bus);
        } else {
            self.cpsr.set_nzcv(d, borrow_from_sub(m, n), overflow_sub(m, n, d));
        }
    }

    #[inline(always)]
    fn arm_sub_carry_s<B: ArmBus + ?Sized>(
        &mut self,
        bus: &mut B,
        rd: usize,
        m: u32,
        n: u32,
        d: u32,
        borrow: u32,
    ) {
        if rd == ARM_PC && self.cpsr.priv_mode().has_spsr() {
            self.cpsr = self.spsr;
            self.read_cpsr(bus);
        } else {
            self.cpsr.set_nzcv_preserve_q(
                d,
                borrow_from_sub_carry(m, n, borrow),
                overflow_sub(m, n, d),
            );
        }
    }

    #[inline(always)]
    fn arm_neutral_s<B: ArmBus + ?Sized>(&mut self, bus: &mut B, rd: usize, d: u32) {
        if rd == ARM_PC && self.cpsr.priv_mode().has_spsr() {
            self.cpsr = self.spsr;
            self.read_cpsr(bus);
        } else {
            self.cpsr.set_nzc(d, self.shifter_carry_out);
        }
    }

    #[inline]
    fn arm_msr_cpsr<B: ArmBus + ?Sized>(&mut self, bus: &mut B, opcode: u32, operand: u32) {
        let c = (opcode & 0x0001_0000) != 0;
        let f = (opcode & 0x0008_0000) != 0;
        let mask = if c { 0x0000_00FF } else { 0 } | if f { 0xFF00_0000 } else { 0 };
        if (mask & PSR_USER_MASK) != 0 {
            self.cpsr.0 = (self.cpsr.0 & !PSR_USER_MASK) | (operand & PSR_USER_MASK);
        }
        if self.arch != ArmArch::Armv3 && (mask & PSR_STATE_MASK) != 0 {
            self.cpsr.0 = (self.cpsr.0 & !PSR_STATE_MASK) | (operand & PSR_STATE_MASK);
        }
        if self.privilege_mode != PrivilegeMode::User && (mask & PSR_PRIV_MASK) != 0 {
            self.set_privilege_mode(PrivilegeMode::from_bits((operand & 0xF) | 0x10));
            self.cpsr.0 = (self.cpsr.0 & !PSR_PRIV_MASK) | (operand & PSR_PRIV_MASK);
        }
        self.read_cpsr(bus);
        if self.execution_mode == ExecutionMode::Thumb {
            self.prefetch[0] = 0x46C0; // mov r8, r8 (nop)
            self.prefetch[1] &= 0xFFFF;
            self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add(WORD_SIZE_THUMB);
        } else {
            self.prefetch[0] =
                bus.fetch32(self.gprs[ARM_PC].wrapping_sub(WORD_SIZE_ARM) & self.active_mask);
            self.prefetch[1] = bus.fetch32(self.gprs[ARM_PC] & self.active_mask);
        }
    }

    #[inline]
    fn arm_msr_spsr(&mut self, opcode: u32, operand: u32) {
        let c = (opcode & 0x0001_0000) != 0;
        let f = (opcode & 0x0008_0000) != 0;
        let mut mask = if c { 0x0000_00FF } else { 0 } | if f { 0xFF00_0000 } else { 0 };
        let allowed = if self.arch == ArmArch::Armv3 {
            PSR_USER_MASK | PSR_PRIV_MASK
        } else {
            PSR_USER_MASK | PSR_PRIV_MASK | PSR_STATE_MASK
        };
        mask &= allowed;
        self.spsr.0 = (self.spsr.0 & !mask) | (operand & mask) | 0x0000_0010;
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    fn arm_load_store_mode2<B: ArmBus + ?Sized>(
        &mut self,
        bus: &mut B,
        opcode: u32,
        is_imm: bool,
        is_byte: bool,
        is_store: bool,
        is_user_trans: bool,
        cycles: &mut i32,
    ) {
        let rn = ((opcode >> 16) & 0xF) as usize;
        let rd = ((opcode >> 12) & 0xF) as usize;
        let offset = if is_imm {
            opcode & 0xFFF
        } else {
            let rm = (opcode & 0xF) as usize;
            let val = self.gprs[rm];
            let shift = (opcode >> 7) & 0x1F;
            match (opcode >> 5) & 3 {
                0 => val << shift,
                1 => {
                    if shift != 0 {
                        val >> shift
                    } else {
                        0
                    }
                }
                2 => {
                    if shift != 0 {
                        ((val as i32) >> shift) as u32
                    } else {
                        ((val as i32) >> 31) as u32
                    }
                }
                _ => {
                    if shift != 0 {
                        val.rotate_right(shift)
                    } else {
                        (u32::from(self.cpsr.c()) << 31) | (val >> 1)
                    }
                }
            }
        };

        let pre = (opcode & (1 << 24)) != 0;
        let up = (opcode & (1 << 23)) != 0;
        let wb = !pre || (opcode & (1 << 21)) != 0;

        let base = self.gprs[rn];
        let indexed = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let address = if pre { indexed } else { base };

        if !is_store {
            if wb {
                self.gprs[rn] = indexed;
                if rn == ARM_PC {
                    *cycles += self.write_pc_arm(bus);
                }
            }
            let loaded = if is_user_trans {
                let priv_mode = self.privilege_mode;
                self.set_privilege_mode(PrivilegeMode::User);
                let val = if is_byte {
                    bus.load8(self, address, cycles)
                } else {
                    bus.load32(self, address, cycles)
                };
                self.set_privilege_mode(priv_mode);
                val
            } else if is_byte {
                bus.load8(self, address, cycles)
            } else {
                bus.load32(self, address, cycles)
            };
            self.gprs[rd] = loaded;
            *cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
            if rd == ARM_PC {
                *cycles += self.write_pc_arm(bus);
            }
        } else {
            let d = if is_user_trans {
                self.gprs[rd]
            } else if rd == ARM_PC {
                self.gprs[ARM_PC].wrapping_add(WORD_SIZE_ARM)
            } else {
                self.gprs[rd]
            };
            if is_user_trans {
                let priv_mode = self.privilege_mode;
                self.set_privilege_mode(PrivilegeMode::User);
                if is_byte {
                    bus.store8(self, address, d as u8, cycles);
                } else {
                    bus.store32(self, address, d, cycles);
                }
                self.set_privilege_mode(priv_mode);
            } else if is_byte {
                bus.store8(self, address, d as u8, cycles);
            } else {
                bus.store32(self, address, d, cycles);
            }
            *cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
            if wb {
                self.gprs[rn] = indexed;
                if rn == ARM_PC {
                    *cycles += self.write_pc_arm(bus);
                }
            }
        }
    }

    #[inline(always)]
    fn arm_load_store_mode3<B: ArmBus + ?Sized>(
        &mut self,
        bus: &mut B,
        opcode: u32,
        kind: u8,
        cycles: &mut i32,
    ) {
        let rn = ((opcode >> 16) & 0xF) as usize;
        let rd = ((opcode >> 12) & 0xF) as usize;
        let is_imm = (opcode & (1 << 22)) != 0;
        let offset = if is_imm {
            ((opcode & 0x0F00) >> 4) | (opcode & 0xF)
        } else {
            self.gprs[(opcode & 0xF) as usize]
        };
        let pre = (opcode & (1 << 24)) != 0;
        let up = (opcode & (1 << 23)) != 0;
        let wb = !pre || (opcode & (1 << 21)) != 0;

        let base = self.gprs[rn];
        let indexed = if up { base.wrapping_add(offset) } else { base.wrapping_sub(offset) };
        let address = if pre { indexed } else { base };

        if kind == 1 {
            // STRH
            let d = if rd == ARM_PC {
                self.gprs[ARM_PC].wrapping_add(WORD_SIZE_ARM)
            } else {
                self.gprs[rd]
            };
            bus.store16(self, address, d as u16, cycles);
            *cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
            if wb {
                self.gprs[rn] = indexed;
                if rn == ARM_PC {
                    *cycles += self.write_pc_arm(bus);
                }
            }
        } else {
            if wb {
                self.gprs[rn] = indexed;
                if rn == ARM_PC {
                    *cycles += self.write_pc_arm(bus);
                }
            }
            let val = match kind {
                0 => bus.load16(self, address, cycles),
                2 => (bus.load8(self, address, cycles) as i8) as i32 as u32,
                _ => {
                    let raw = bus.load16(self, address, cycles);
                    if (address & 1) != 0 {
                        (raw as i8) as i32 as u32
                    } else {
                        (raw as i16) as i32 as u32
                    }
                }
            };
            self.gprs[rd] = val;
            *cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
            if rd == ARM_PC {
                *cycles += self.write_pc_arm(bus);
            }
        }
    }

    #[inline(always)]
    fn arm_ldm<B: ArmBus + ?Sized>(&mut self, bus: &mut B, opcode: u32, cycles: &mut i32) {
        let rn = ((opcode >> 16) & 0xF) as usize;
        let rs = (opcode & 0xFFFF) as u16;
        let pre = (opcode & (1 << 24)) != 0;
        let up = (opcode & (1 << 23)) != 0;
        let s_bit = (opcode & (1 << 22)) != 0;
        let wb = (opcode & (1 << 21)) != 0;
        let dir = match (up, pre) {
            (true, false) => LsmDirection::Ia,
            (true, true) => LsmDirection::Ib,
            (false, false) => LsmDirection::Da,
            (false, true) => LsmDirection::Db,
        };

        let mut address = self.gprs[rn];
        let user_bank = s_bit && (rs & 0x8000) == 0 && rs != 0;
        let saved_priv = self.privilege_mode;
        if user_bank {
            self.set_privilege_mode(PrivilegeMode::User);
        }

        address = bus.load_multiple(self, address, rs, dir, cycles);

        if wb && (rs & (1 << rn)) == 0 {
            self.gprs[rn] = address;
        }

        if s_bit {
            if user_bank {
                self.set_privilege_mode(saved_priv);
            } else if self.cpsr.priv_mode().has_spsr() {
                self.cpsr = self.spsr;
                self.read_cpsr(bus);
            }
        }

        *cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
        if (rs & 0x8000) != 0 || rs == 0 {
            *cycles += match self.execution_mode {
                ExecutionMode::Thumb => self.write_pc_thumb(bus),
                ExecutionMode::Arm => self.write_pc_arm(bus),
            };
        }
    }

    #[inline(always)]
    fn arm_stm<B: ArmBus + ?Sized>(&mut self, bus: &mut B, opcode: u32, cycles: &mut i32) {
        let rn = ((opcode >> 16) & 0xF) as usize;
        let rs = (opcode & 0xFFFF) as u16;
        let pre = (opcode & (1 << 24)) != 0;
        let up = (opcode & (1 << 23)) != 0;
        let s_bit = (opcode & (1 << 22)) != 0;
        let wb = (opcode & (1 << 21)) != 0;
        let dir = match (up, pre) {
            (true, false) => LsmDirection::Ia,
            (true, true) => LsmDirection::Ib,
            (false, false) => LsmDirection::Da,
            (false, true) => LsmDirection::Db,
        };

        let mut address = self.gprs[rn];
        let saved_priv = self.privilege_mode;
        if s_bit {
            self.set_privilege_mode(PrivilegeMode::User);
        }

        address = bus.store_multiple(self, address, rs, dir, cycles);

        if wb {
            self.gprs[rn] = address;
        }

        if s_bit {
            self.set_privilege_mode(saved_priv);
        }

        *cycles += self.active_nonseq_cycles32 - self.active_seq_cycles32;
    }
}
