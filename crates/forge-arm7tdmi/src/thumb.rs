//! 16-bit Thumb instruction execution, ported from mGBA's `src/arm/isa-thumb.c` and
//! `include/mgba/internal/arm/emitter-thumb.h` (MPL-2.0).
//!
//! Copyright (c) 2013-2014 Jeffrey Pfau
//! This Source Code Form is subject to the terms of the Mozilla Public
//! License, v. 2.0. If a copy of the MPL was not distributed with this
//! file, You can obtain one at http://mozilla.org/MPL/2.0/.

use crate::{
    ARM_LR, ARM_PC, ARM_SP, Arm7Tdmi, ArmBus, ExecutionMode, LsmDirection, WORD_SIZE_THUMB,
    borrow_from_sub, borrow_from_sub_carry, carry_from_add, overflow_add, overflow_sub,
    smul_wait_cycles,
};

/// Compact 1-byte decoded Thumb instruction class (1 KiB table in L1 cache).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum ThumbOp {
    Lsl1,
    Lsr1,
    Asr1,
    Add3,
    Sub3,
    Add1,
    Sub1,
    Mov1,
    Cmp1,
    Add2,
    Sub2,
    And,
    Eor,
    Lsl2,
    Lsr2,
    Asr2,
    Adc,
    Sbc,
    Ror,
    Tst,
    Neg,
    Cmp2,
    Cmn,
    Orr,
    Mul,
    Bic,
    Mvn,
    Add4,
    Cmp3,
    Mov3,
    Bx,
    Ldr3,
    Str2,
    Strh2,
    Strb2,
    Ldrsb,
    Ldr2,
    Ldrh2,
    Ldrb2,
    Ldrsh,
    Str1,
    Ldr1,
    Strb1,
    Ldrb1,
    Strh1,
    Ldrh1,
    Str3,
    Ldr4,
    Add5,
    Add6,
    Add7,
    Sub4,
    Push,
    PushR,
    Pop,
    PopR,
    Bkpt,
    Stmia,
    Ldmia,
    BCond,
    Swi,
    B,
    Bl1,
    Bl2,
    Ill,
}

const fn build_thumb_table() -> [ThumbOp; 1024] {
    let mut table = [ThumbOp::Ill; 1024];
    let mut idx = 0usize;
    while idx < 1024 {
        table[idx] = match idx {
            0x000..=0x01F => ThumbOp::Lsl1,
            0x020..=0x03F => ThumbOp::Lsr1,
            0x040..=0x05F => ThumbOp::Asr1,
            0x060..=0x067 => ThumbOp::Add3,
            0x068..=0x06F => ThumbOp::Sub3,
            0x070..=0x077 => ThumbOp::Add1,
            0x078..=0x07F => ThumbOp::Sub1,
            0x080..=0x09F => ThumbOp::Mov1,
            0x0A0..=0x0BF => ThumbOp::Cmp1,
            0x0C0..=0x0DF => ThumbOp::Add2,
            0x0E0..=0x0FF => ThumbOp::Sub2,
            0x100 => ThumbOp::And,
            0x101 => ThumbOp::Eor,
            0x102 => ThumbOp::Lsl2,
            0x103 => ThumbOp::Lsr2,
            0x104 => ThumbOp::Asr2,
            0x105 => ThumbOp::Adc,
            0x106 => ThumbOp::Sbc,
            0x107 => ThumbOp::Ror,
            0x108 => ThumbOp::Tst,
            0x109 => ThumbOp::Neg,
            0x10A => ThumbOp::Cmp2,
            0x10B => ThumbOp::Cmn,
            0x10C => ThumbOp::Orr,
            0x10D => ThumbOp::Mul,
            0x10E => ThumbOp::Bic,
            0x10F => ThumbOp::Mvn,
            0x110..=0x113 => ThumbOp::Add4,
            0x114..=0x117 => ThumbOp::Cmp3,
            0x118..=0x11B => ThumbOp::Mov3,
            0x11C..=0x11D => ThumbOp::Bx,
            0x11E..=0x11F => ThumbOp::Ill,
            0x120..=0x13F => ThumbOp::Ldr3,
            0x140..=0x147 => ThumbOp::Str2,
            0x148..=0x14F => ThumbOp::Strh2,
            0x150..=0x157 => ThumbOp::Strb2,
            0x158..=0x15F => ThumbOp::Ldrsb,
            0x160..=0x167 => ThumbOp::Ldr2,
            0x168..=0x16F => ThumbOp::Ldrh2,
            0x170..=0x177 => ThumbOp::Ldrb2,
            0x178..=0x17F => ThumbOp::Ldrsh,
            0x180..=0x19F => ThumbOp::Str1,
            0x1A0..=0x1BF => ThumbOp::Ldr1,
            0x1C0..=0x1DF => ThumbOp::Strb1,
            0x1E0..=0x1FF => ThumbOp::Ldrb1,
            0x200..=0x21F => ThumbOp::Strh1,
            0x220..=0x23F => ThumbOp::Ldrh1,
            0x240..=0x25F => ThumbOp::Str3,
            0x260..=0x27F => ThumbOp::Ldr4,
            0x280..=0x29F => ThumbOp::Add5,
            0x2A0..=0x2BF => ThumbOp::Add6,
            0x2C0..=0x2C1 => ThumbOp::Add7,
            0x2C2..=0x2C3 => ThumbOp::Sub4,
            0x2D0..=0x2D3 => ThumbOp::Push,
            0x2D4..=0x2D7 => ThumbOp::PushR,
            0x2F0..=0x2F3 => ThumbOp::Pop,
            0x2F4..=0x2F7 => ThumbOp::PopR,
            0x2F8..=0x2FB => ThumbOp::Bkpt,
            0x300..=0x31F => ThumbOp::Stmia,
            0x320..=0x33F => ThumbOp::Ldmia,
            0x340..=0x377 => ThumbOp::BCond,
            0x378..=0x37B => ThumbOp::Ill,
            0x37C..=0x37F => ThumbOp::Swi,
            0x380..=0x39F => ThumbOp::B,
            0x3A0..=0x3BF => ThumbOp::Ill,
            0x3C0..=0x3DF => ThumbOp::Bl1,
            0x3E0..=0x3FF => ThumbOp::Bl2,
            _ => ThumbOp::Ill,
        };
        idx += 1;
    }
    table
}

static THUMB_TABLE: [ThumbOp; 1024] = build_thumb_table();

impl Arm7Tdmi {
    /// Fetch and execute one 16-bit Thumb instruction.
    #[inline(always)]
    pub(crate) fn thumb_step<B: ArmBus + ?Sized>(&mut self, bus: &mut B) {
        let opcode = self.prefetch[0];
        self.prefetch[0] = self.prefetch[1];
        self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add(WORD_SIZE_THUMB);
        self.prefetch[1] = u32::from(bus.fetch16(self.gprs[ARM_PC] & self.active_mask));

        let op = THUMB_TABLE[((opcode >> 6) & 0x3FF) as usize];
        let mut cycles = 1 + self.active_seq_cycles16;

        match op {
            ThumbOp::Lsl1 => {
                let imm = (opcode >> 6) & 0x1F;
                let rd = (opcode & 7) as usize;
                let rm = ((opcode >> 3) & 7) as usize;
                let val = self.gprs[rm];
                let d = if imm == 0 {
                    val
                } else {
                    self.cpsr.set_c(((val >> (32 - imm)) & 1) != 0);
                    val << imm
                };
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Lsr1 => {
                let imm = (opcode >> 6) & 0x1F;
                let rd = (opcode & 7) as usize;
                let rm = ((opcode >> 3) & 7) as usize;
                let val = self.gprs[rm];
                let d = if imm == 0 {
                    self.cpsr.set_c((val >> 31) != 0);
                    0
                } else {
                    self.cpsr.set_c(((val >> (imm - 1)) & 1) != 0);
                    val >> imm
                };
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Asr1 => {
                let imm = (opcode >> 6) & 0x1F;
                let rd = (opcode & 7) as usize;
                let rm = ((opcode >> 3) & 7) as usize;
                let val = self.gprs[rm];
                let d = if imm == 0 {
                    let sign = (val >> 31) != 0;
                    self.cpsr.set_c(sign);
                    if sign { 0xFFFF_FFFF } else { 0 }
                } else {
                    self.cpsr.set_c(((val >> (imm - 1)) & 1) != 0);
                    ((val as i32) >> imm) as u32
                };
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Add3 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let m = self.gprs[rn];
                let n = self.gprs[rm];
                let d = m.wrapping_add(n);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, carry_from_add(m, n, d), overflow_add(m, n, d));
            }
            ThumbOp::Sub3 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let m = self.gprs[rn];
                let n = self.gprs[rm];
                let d = m.wrapping_sub(n);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, borrow_from_sub(m, n), overflow_sub(m, n, d));
            }
            ThumbOp::Add1 => {
                let imm = (opcode >> 6) & 7;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let m = self.gprs[rn];
                let d = m.wrapping_add(imm);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, carry_from_add(m, imm, d), overflow_add(m, imm, d));
            }
            ThumbOp::Sub1 => {
                let imm = (opcode >> 6) & 7;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let m = self.gprs[rn];
                let d = m.wrapping_sub(imm);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, borrow_from_sub(m, imm), overflow_sub(m, imm, d));
            }
            ThumbOp::Mov1 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = opcode & 0xFF;
                self.gprs[rd] = imm;
                self.cpsr.set_nz(imm);
            }
            ThumbOp::Cmp1 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = opcode & 0xFF;
                let m = self.gprs[rd];
                let d = m.wrapping_sub(imm);
                self.cpsr.set_nzcv(d, borrow_from_sub(m, imm), overflow_sub(m, imm, d));
            }
            ThumbOp::Add2 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = opcode & 0xFF;
                let m = self.gprs[rd];
                let d = m.wrapping_add(imm);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, carry_from_add(m, imm, d), overflow_add(m, imm, d));
            }
            ThumbOp::Sub2 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = opcode & 0xFF;
                let m = self.gprs[rd];
                let d = m.wrapping_sub(imm);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, borrow_from_sub(m, imm), overflow_sub(m, imm, d));
            }
            ThumbOp::And => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d = self.gprs[rd] & self.gprs[rn];
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Eor => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d = self.gprs[rd] ^ self.gprs[rn];
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Lsl2 => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rs = self.gprs[rn] & 0xFF;
                if rs != 0 {
                    let val = self.gprs[rd];
                    if rs < 32 {
                        self.cpsr.set_c(((val >> (32 - rs)) & 1) != 0);
                        self.gprs[rd] = val << rs;
                    } else {
                        self.cpsr.set_c(rs == 32 && (val & 1) != 0);
                        self.gprs[rd] = 0;
                    }
                }
                cycles += 1;
                self.cpsr.set_nz(self.gprs[rd]);
            }
            ThumbOp::Lsr2 => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rs = self.gprs[rn] & 0xFF;
                if rs != 0 {
                    let val = self.gprs[rd];
                    if rs < 32 {
                        self.cpsr.set_c(((val >> (rs - 1)) & 1) != 0);
                        self.gprs[rd] = val >> rs;
                    } else {
                        self.cpsr.set_c(rs == 32 && (val >> 31) != 0);
                        self.gprs[rd] = 0;
                    }
                }
                cycles += 1;
                self.cpsr.set_nz(self.gprs[rd]);
            }
            ThumbOp::Asr2 => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rs = self.gprs[rn] & 0xFF;
                if rs != 0 {
                    let val = self.gprs[rd];
                    if rs < 32 {
                        self.cpsr.set_c(((val >> (rs - 1)) & 1) != 0);
                        self.gprs[rd] = ((val as i32) >> rs) as u32;
                    } else {
                        let sign = (val >> 31) != 0;
                        self.cpsr.set_c(sign);
                        self.gprs[rd] = if sign { 0xFFFF_FFFF } else { 0 };
                    }
                }
                cycles += 1;
                self.cpsr.set_nz(self.gprs[rd]);
            }
            ThumbOp::Adc => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d0 = self.gprs[rd];
                let n = self.gprs[rn];
                let res = d0.wrapping_add(n).wrapping_add(u32::from(self.cpsr.c()));
                self.gprs[rd] = res;
                self.cpsr.set_nzcv(res, carry_from_add(d0, n, res), overflow_add(d0, n, res));
            }
            ThumbOp::Sbc => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d0 = self.gprs[rd];
                let n = self.gprs[rn];
                let borrow = u32::from(!self.cpsr.c());
                let res = d0.wrapping_sub(n).wrapping_sub(borrow);
                self.gprs[rd] = res;
                self.cpsr.set_nzcv_preserve_q(
                    res,
                    borrow_from_sub_carry(d0, n, borrow),
                    overflow_sub(d0, n, res),
                );
            }
            ThumbOp::Ror => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rs = self.gprs[rn] & 0xFF;
                if rs != 0 {
                    let val = self.gprs[rd];
                    let r4 = rs & 0x1F;
                    if r4 > 0 {
                        self.cpsr.set_c(((val >> (r4 - 1)) & 1) != 0);
                        self.gprs[rd] = val.rotate_right(r4);
                    } else {
                        self.cpsr.set_c((val >> 31) != 0);
                    }
                }
                cycles += 1;
                self.cpsr.set_nz(self.gprs[rd]);
            }
            ThumbOp::Tst => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                self.cpsr.set_nz(self.gprs[rd] & self.gprs[rn]);
            }
            ThumbOp::Neg => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let n = self.gprs[rn];
                let d = 0u32.wrapping_sub(n);
                self.gprs[rd] = d;
                self.cpsr.set_nzcv(d, borrow_from_sub(0, n), overflow_sub(0, n, d));
            }
            ThumbOp::Cmp2 => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let m = self.gprs[rd];
                let n = self.gprs[rn];
                let d = m.wrapping_sub(n);
                self.cpsr.set_nzcv(d, borrow_from_sub(m, n), overflow_sub(m, n, d));
            }
            ThumbOp::Cmn => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let m = self.gprs[rd];
                let n = self.gprs[rn];
                let d = m.wrapping_add(n);
                self.cpsr.set_nzcv(d, carry_from_add(m, n, d), overflow_add(m, n, d));
            }
            ThumbOp::Orr => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d = self.gprs[rd] | self.gprs[rn];
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Mul => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let wait = smul_wait_cycles(self.gprs[rd], 0);
                cycles += bus.stall(self, wait);
                let d = self.gprs[rd].wrapping_mul(self.gprs[rn]);
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Bic => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d = self.gprs[rd] & !self.gprs[rn];
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Mvn => {
                let rd = (opcode & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let d = !self.gprs[rn];
                self.gprs[rd] = d;
                self.cpsr.set_nz(d);
            }
            ThumbOp::Add4 => {
                let rd = ((opcode & 7) | ((opcode >> 4) & 8)) as usize;
                let rm = ((opcode >> 3) & 0xF) as usize;
                self.gprs[rd] = self.gprs[rd].wrapping_add(self.gprs[rm]);
                if rd == ARM_PC {
                    cycles += self.write_pc_thumb(bus);
                }
            }
            ThumbOp::Cmp3 => {
                let rd = ((opcode & 7) | ((opcode >> 4) & 8)) as usize;
                let rm = ((opcode >> 3) & 0xF) as usize;
                let m = self.gprs[rd];
                let n = self.gprs[rm];
                let d = m.wrapping_sub(n);
                self.cpsr.set_nzcv(d, borrow_from_sub(m, n), overflow_sub(m, n, d));
            }
            ThumbOp::Mov3 => {
                let rd = ((opcode & 7) | ((opcode >> 4) & 8)) as usize;
                let rm = ((opcode >> 3) & 0xF) as usize;
                self.gprs[rd] = self.gprs[rm];
                if rd == ARM_PC {
                    cycles += self.write_pc_thumb(bus);
                }
            }
            ThumbOp::Bx => {
                let rm = ((opcode >> 3) & 0xF) as usize;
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
            ThumbOp::Ldr3 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = (opcode & 0xFF) << 2;
                let addr = (self.gprs[ARM_PC] & 0xFFFF_FFFC).wrapping_add(imm);
                self.gprs[rd] = bus.load32(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Str2 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                bus.store32(self, addr, self.gprs[rd], &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Strh2 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                bus.store16(self, addr, self.gprs[rd] as u16, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Strb2 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                bus.store8(self, addr, self.gprs[rd] as u8, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldrsb => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                self.gprs[rd] = (bus.load8(self, addr, &mut cycles) as i8) as i32 as u32;
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldr2 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                self.gprs[rd] = bus.load32(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldrh2 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                self.gprs[rd] = bus.load16(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldrb2 => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                self.gprs[rd] = bus.load8(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldrsh => {
                let rm = ((opcode >> 6) & 7) as usize;
                let rn = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rn].wrapping_add(self.gprs[rm]);
                let raw = bus.load16(self, addr, &mut cycles);
                self.gprs[rd] = if (addr & 1) != 0 {
                    (raw as i8) as i32 as u32
                } else {
                    (raw as i16) as i32 as u32
                };
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Str1 => {
                let imm = ((opcode >> 6) & 0x1F) << 2;
                let rm = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rm].wrapping_add(imm);
                bus.store32(self, addr, self.gprs[rd], &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldr1 => {
                let imm = ((opcode >> 6) & 0x1F) << 2;
                let rm = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rm].wrapping_add(imm);
                self.gprs[rd] = bus.load32(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Strb1 => {
                let imm = (opcode >> 6) & 0x1F;
                let rm = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rm].wrapping_add(imm);
                bus.store8(self, addr, self.gprs[rd] as u8, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldrb1 => {
                let imm = (opcode >> 6) & 0x1F;
                let rm = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rm].wrapping_add(imm);
                self.gprs[rd] = bus.load8(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Strh1 => {
                let imm = ((opcode >> 6) & 0x1F) << 1;
                let rm = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rm].wrapping_add(imm);
                bus.store16(self, addr, self.gprs[rd] as u16, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldrh1 => {
                let imm = ((opcode >> 6) & 0x1F) << 1;
                let rm = ((opcode >> 3) & 7) as usize;
                let rd = (opcode & 7) as usize;
                let addr = self.gprs[rm].wrapping_add(imm);
                self.gprs[rd] = bus.load16(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Str3 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = (opcode & 0xFF) << 2;
                let addr = self.gprs[ARM_SP].wrapping_add(imm);
                bus.store32(self, addr, self.gprs[rd], &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Ldr4 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = (opcode & 0xFF) << 2;
                let addr = self.gprs[ARM_SP].wrapping_add(imm);
                self.gprs[rd] = bus.load32(self, addr, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
            }
            ThumbOp::Add5 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = (opcode & 0xFF) << 2;
                self.gprs[rd] = (self.gprs[ARM_PC] & 0xFFFF_FFFC).wrapping_add(imm);
            }
            ThumbOp::Add6 => {
                let rd = ((opcode >> 8) & 7) as usize;
                let imm = (opcode & 0xFF) << 2;
                self.gprs[rd] = self.gprs[ARM_SP].wrapping_add(imm);
            }
            ThumbOp::Add7 => {
                self.gprs[ARM_SP] = self.gprs[ARM_SP].wrapping_add((opcode & 0x7F) << 2);
            }
            ThumbOp::Sub4 => {
                self.gprs[ARM_SP] = self.gprs[ARM_SP].wrapping_sub((opcode & 0x7F) << 2);
            }
            ThumbOp::Push => {
                let rs = (opcode & 0xFF) as u16;
                let addr =
                    bus.store_multiple(self, self.gprs[ARM_SP], rs, LsmDirection::Db, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
                self.gprs[ARM_SP] = addr;
            }
            ThumbOp::PushR => {
                let rs = ((opcode & 0xFF) | (1 << ARM_LR)) as u16;
                let addr =
                    bus.store_multiple(self, self.gprs[ARM_SP], rs, LsmDirection::Db, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
                self.gprs[ARM_SP] = addr;
            }
            ThumbOp::Pop => {
                let rs = (opcode & 0xFF) as u16;
                let addr =
                    bus.load_multiple(self, self.gprs[ARM_SP], rs, LsmDirection::Ia, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
                self.gprs[ARM_SP] = addr;
            }
            ThumbOp::PopR => {
                let rs = ((opcode & 0xFF) | (1 << ARM_PC)) as u16;
                let addr =
                    bus.load_multiple(self, self.gprs[ARM_SP], rs, LsmDirection::Ia, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
                self.gprs[ARM_SP] = addr;
                cycles += self.write_pc_thumb(bus);
            }
            ThumbOp::Bkpt => {
                bus.bkpt16(self, (opcode & 0xFF) as u8);
                cycles = 0;
            }
            ThumbOp::Stmia => {
                let rn = ((opcode >> 8) & 7) as usize;
                let rs = (opcode & 0xFF) as u16;
                let addr =
                    bus.store_multiple(self, self.gprs[rn], rs, LsmDirection::Ia, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
                self.gprs[rn] = addr;
            }
            ThumbOp::Ldmia => {
                let rn = ((opcode >> 8) & 7) as usize;
                let rs = (opcode & 0xFF) as u16;
                let addr =
                    bus.load_multiple(self, self.gprs[rn], rs, LsmDirection::Ia, &mut cycles);
                cycles += self.active_nonseq_cycles16 - self.active_seq_cycles16;
                if rs == 0 {
                    cycles += self.write_pc_thumb(bus);
                }
                if (rs & (1 << rn)) == 0 {
                    self.gprs[rn] = addr;
                }
            }
            ThumbOp::BCond => {
                let cond = (opcode >> 8) & 0xF;
                if self.condition_met(cond) {
                    let imm = (opcode as i8) as i32;
                    self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add((imm << 1) as u32);
                    cycles += self.write_pc_thumb(bus);
                }
            }
            ThumbOp::Swi => bus.swi16(self, (opcode & 0xFF) as u8),
            ThumbOp::B => {
                let imm = ((opcode & 0x07FF) << 5) as i16;
                self.gprs[ARM_PC] = self.gprs[ARM_PC].wrapping_add((i32::from(imm) >> 4) as u32);
                cycles += self.write_pc_thumb(bus);
            }
            ThumbOp::Bl1 => {
                let imm = ((opcode & 0x07FF) << 5) as i16;
                self.gprs[ARM_LR] = self.gprs[ARM_PC].wrapping_add((i32::from(imm) << 7) as u32);
            }
            ThumbOp::Bl2 => {
                let imm = (opcode & 0x07FF) << 1;
                let pc = self.gprs[ARM_PC];
                self.gprs[ARM_PC] = self.gprs[ARM_LR].wrapping_add(imm);
                self.gprs[ARM_LR] = pc.wrapping_sub(1);
                cycles += self.write_pc_thumb(bus);
            }
            ThumbOp::Ill => bus.hit_illegal(self, opcode),
        }

        self.cycles += cycles;
    }
}
