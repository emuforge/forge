//! HuC6280 instruction execution.
//!
//! Implements all 256 opcodes: WDC 65C02 base, HuC6280 extensions (`ST0`/`ST1`/`ST2`, `TAM`/`TMA`,
//! `SXY`/`SAX`/`SAY`, `CLA`/`CLX`/`CLY`, `CSL`/`CSH`, `SET` + T-flag memory ALU mode, `BSR`,
//! `TST`, block transfers `TII`/`TDD`/`TIN`/`TIA`/`TAI`, `RMB`/`SMB`/`BBR`/`BBS`), and undefined
//! NOPs.

use crate::{ExecBus, Huc6280, flag, vector};

/// ALU operation kind for `ORA`, `AND`, `EOR`, `ADC`, and `SBC`.
#[derive(Clone, Copy)]
enum AluOp {
    Ora,
    And,
    Eor,
    Adc,
    Sbc,
}

/// Block transfer direction mode.
#[derive(Clone, Copy)]
enum BlockMode {
    /// `TII`: increment src, increment dst.
    Tii,
    /// `TDD`: decrement src, decrement dst.
    Tdd,
    /// `TIN`: increment src, fixed dst.
    Tin,
    /// `TIA`: increment src, alternate dst (`dst`, `dst+1`).
    Tia,
    /// `TAI`: alternate src (`src`, `src+1`), increment dst.
    Tai,
}

impl Huc6280 {
    #[inline(always)]
    fn fetch<B: ExecBus>(&mut self, bus: &mut B) -> u8 {
        bus.fetch_byte(self)
    }

    #[inline(always)]
    fn fetch16<B: ExecBus>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn read_zp<B: ExecBus>(&mut self, bus: &mut B, zp: u8) -> u8 {
        self.read_logical_exec(bus, 0x2000 | u16::from(zp))
    }

    #[inline(always)]
    fn write_zp<B: ExecBus>(&mut self, bus: &mut B, zp: u8, val: u8) {
        self.write_logical_exec(bus, 0x2000 | u16::from(zp), val);
    }

    #[inline(always)]
    fn read_zp16<B: ExecBus>(&mut self, bus: &mut B, zp: u8) -> u16 {
        let lo = self.read_zp(bus, zp);
        let hi = self.read_zp(bus, zp.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn push<B: ExecBus>(&mut self, bus: &mut B, val: u8) {
        self.write_logical_exec(bus, 0x2100 | u16::from(self.s), val);
        self.s = self.s.wrapping_sub(1);
    }

    #[inline(always)]
    fn pop<B: ExecBus>(&mut self, bus: &mut B) -> u8 {
        self.s = self.s.wrapping_add(1);
        self.read_logical_exec(bus, 0x2100 | u16::from(self.s))
    }

    #[inline(always)]
    fn set_nz(&mut self, val: u8) {
        self.p =
            (self.p & !(flag::N | flag::Z)) | (val & flag::N) | if val == 0 { flag::Z } else { 0 };
    }

    /// Services a hardware interrupt (NMI, TIQ, IRQ1, or IRQ2). Takes 8 CPU cycles.
    pub(crate) fn service_interrupt<B: ExecBus>(&mut self, bus: &mut B, vec: u16) -> u32 {
        let [lo, hi] = self.pc.to_le_bytes();
        self.push(bus, hi);
        self.push(bus, lo);
        // Hardware interrupts push P with B = 0 and T = 0.
        self.push(bus, self.p & !(flag::B | flag::T));
        self.p = (self.p & !(flag::D | flag::T)) | flag::I;
        bus.acknowledge(vec);
        let vlo = self.read_logical_exec(bus, vec);
        let vhi = self.read_logical_exec(bus, vec.wrapping_add(1));
        self.pc = u16::from_le_bytes([vlo, vhi]);
        8
    }

    #[inline(always)]
    fn addr_zp_ind<B: ExecBus>(&mut self, bus: &mut B) -> u16 {
        let zp = self.fetch(bus);
        self.read_zp16(bus, zp)
    }

    #[inline(always)]
    fn addr_zp_x_ind<B: ExecBus>(&mut self, bus: &mut B) -> u16 {
        let zp = self.fetch(bus).wrapping_add(self.x);
        self.read_zp16(bus, zp)
    }

    #[inline(always)]
    fn addr_zp_ind_y<B: ExecBus>(&mut self, bus: &mut B) -> u16 {
        let zp = self.fetch(bus);
        self.read_zp16(bus, zp).wrapping_add(u16::from(self.y))
    }

    #[inline(always)]
    fn alu_adc(&mut self, lhs: u8, rhs: u8) -> (u8, u32) {
        let carry = u16::from(self.p & flag::C);
        if self.p & flag::D == 0 {
            let sum = u16::from(lhs) + u16::from(rhs) + carry;
            let res = sum as u8;
            let overflow = (!(lhs ^ rhs) & (lhs ^ res) & 0x80) != 0;
            self.p = (self.p & !(flag::C | flag::V))
                | if sum > 0xFF { flag::C } else { 0 }
                | if overflow { flag::V } else { 0 };
            self.set_nz(res);
            (res, 0)
        } else {
            // HuC6280 BCD addition: +1 cycle, N and Z from final BCD result; V is unchanged.
            let mut lo = (lhs & 0x0F) + (rhs & 0x0F) + (carry as u8);
            let mut hi = (lhs >> 4) + (rhs >> 4);
            if lo > 9 {
                lo = (lo + 6) & 0x0F;
                hi += 1;
            }
            let mut c_out = false;
            if hi > 9 {
                hi = (hi + 6) & 0x0F;
                c_out = true;
            }
            let res = (hi << 4) | lo;
            self.p = (self.p & !flag::C) | if c_out { flag::C } else { 0 };
            self.set_nz(res);
            (res, 1)
        }
    }

    #[inline(always)]
    fn alu_sbc(&mut self, lhs: u8, rhs: u8) -> (u8, u32) {
        let borrow = u16::from((self.p & flag::C) ^ 1);
        if self.p & flag::D == 0 {
            let diff = u16::from(lhs).wrapping_sub(u16::from(rhs)).wrapping_sub(borrow);
            let res = diff as u8;
            let overflow = ((lhs ^ rhs) & (lhs ^ res) & 0x80) != 0;
            self.p = (self.p & !(flag::C | flag::V))
                | if diff < 0x100 { flag::C } else { 0 }
                | if overflow { flag::V } else { 0 };
            self.set_nz(res);
            (res, 0)
        } else {
            // HuC6280 BCD subtraction: +1 cycle, N and Z from final BCD result; V is unchanged.
            let mut lo = i16::from(lhs & 0x0F) - i16::from(rhs & 0x0F) - i16::from(borrow as u8);
            let mut hi = i16::from(lhs >> 4) - i16::from(rhs >> 4);
            if lo < 0 {
                lo -= 6;
                hi -= 1;
            }
            let c_out = hi >= 0;
            if hi < 0 {
                hi -= 6;
            }
            let res = (((hi as u8) & 0x0F) << 4) | ((lo as u8) & 0x0F);
            self.p = (self.p & !flag::C) | if c_out { flag::C } else { 0 };
            self.set_nz(res);
            (res, 1)
        }
    }

    #[inline(always)]
    fn do_alu<B: ExecBus>(&mut self, bus: &mut B, op: AluOp, rhs: u8, t_active: bool) -> u32 {
        match op {
            AluOp::Ora => {
                if t_active {
                    let lhs = self.read_zp(bus, self.x);
                    let res = lhs | rhs;
                    self.write_zp(bus, self.x, res);
                    self.set_nz(res);
                    3
                } else {
                    self.a |= rhs;
                    self.set_nz(self.a);
                    0
                }
            }
            AluOp::And => {
                if t_active {
                    let lhs = self.read_zp(bus, self.x);
                    let res = lhs & rhs;
                    self.write_zp(bus, self.x, res);
                    self.set_nz(res);
                    3
                } else {
                    self.a &= rhs;
                    self.set_nz(self.a);
                    0
                }
            }
            AluOp::Eor => {
                if t_active {
                    let lhs = self.read_zp(bus, self.x);
                    let res = lhs ^ rhs;
                    self.write_zp(bus, self.x, res);
                    self.set_nz(res);
                    3
                } else {
                    self.a ^= rhs;
                    self.set_nz(self.a);
                    0
                }
            }
            AluOp::Adc => {
                if t_active {
                    let lhs = self.read_zp(bus, self.x);
                    let (res, extra) = self.alu_adc(lhs, rhs);
                    self.write_zp(bus, self.x, res);
                    3 + extra
                } else {
                    let (res, extra) = self.alu_adc(self.a, rhs);
                    self.a = res;
                    extra
                }
            }
            AluOp::Sbc => {
                let (res, extra) = self.alu_sbc(self.a, rhs);
                self.a = res;
                extra
            }
        }
    }

    #[inline(always)]
    fn cmp(&mut self, reg: u8, val: u8) {
        let diff = reg.wrapping_sub(val);
        self.p = (self.p & !flag::C) | if reg >= val { flag::C } else { 0 };
        self.set_nz(diff);
    }

    #[inline(always)]
    fn branch<B: ExecBus>(&mut self, bus: &mut B, cond: bool) -> u32 {
        let rel = self.fetch(bus) as i8;
        if cond {
            self.pc = self.pc.wrapping_add_signed(i16::from(rel));
            4
        } else {
            2
        }
    }

    #[inline(always)]
    fn do_asl(&mut self, val: u8) -> u8 {
        self.p = (self.p & !flag::C) | (val >> 7);
        let res = val << 1;
        self.set_nz(res);
        res
    }

    #[inline(always)]
    fn do_lsr(&mut self, val: u8) -> u8 {
        self.p = (self.p & !flag::C) | (val & 1);
        let res = val >> 1;
        self.set_nz(res);
        res
    }

    #[inline(always)]
    fn do_rol(&mut self, val: u8) -> u8 {
        let c = self.p & flag::C;
        self.p = (self.p & !flag::C) | (val >> 7);
        let res = (val << 1) | c;
        self.set_nz(res);
        res
    }

    #[inline(always)]
    fn do_ror(&mut self, val: u8) -> u8 {
        let c = self.p & flag::C;
        self.p = (self.p & !flag::C) | (val & 1);
        let res = (val >> 1) | (c << 7);
        self.set_nz(res);
        res
    }

    #[inline(always)]
    fn do_bit(&mut self, val: u8) {
        self.p = (self.p & !(flag::N | flag::V | flag::Z))
            | (val & (flag::N | flag::V))
            | if self.a & val == 0 { flag::Z } else { 0 };
    }

    #[inline(always)]
    fn do_tst(&mut self, imm: u8, val: u8) {
        self.p = (self.p & !(flag::N | flag::V | flag::Z))
            | (val & (flag::N | flag::V))
            | if imm & val == 0 { flag::Z } else { 0 };
    }

    #[inline(always)]
    fn do_tsb(&mut self, val: u8) -> u8 {
        self.do_bit(val);
        val | self.a
    }

    #[inline(always)]
    fn do_trb(&mut self, val: u8) -> u8 {
        self.do_bit(val);
        val & !self.a
    }

    fn do_block<B: ExecBus>(&mut self, bus: &mut B, mode: BlockMode) -> u32 {
        // HuC6280 pushes Y, A, X onto the stack before fetching src, dst, len.
        let (y, a, x) = (self.y, self.a, self.x);
        self.push(bus, y);
        self.push(bus, a);
        self.push(bus, x);

        let mut src = self.fetch16(bus);
        let mut dst = self.fetch16(bus);
        let len_raw = self.fetch16(bus);
        let len = if len_raw == 0 { 0x1_0000u32 } else { u32::from(len_raw) };

        let mut alt = 0u16;
        for _ in 0..len {
            let s_addr = match mode {
                BlockMode::Tai => src.wrapping_add(alt),
                _ => src,
            };
            let d_addr = match mode {
                BlockMode::Tia => dst.wrapping_add(alt),
                _ => dst,
            };
            let byte = self.read_logical_exec(bus, s_addr);
            self.write_logical_exec(bus, d_addr, byte);

            match mode {
                BlockMode::Tii => {
                    src = src.wrapping_add(1);
                    dst = dst.wrapping_add(1);
                }
                BlockMode::Tdd => {
                    src = src.wrapping_sub(1);
                    dst = dst.wrapping_sub(1);
                }
                BlockMode::Tin => {
                    src = src.wrapping_add(1);
                }
                BlockMode::Tia => {
                    src = src.wrapping_add(1);
                    alt ^= 1;
                }
                BlockMode::Tai => {
                    alt ^= 1;
                    dst = dst.wrapping_add(1);
                }
            }
        }

        self.x = self.pop(bus);
        self.a = self.pop(bus);
        self.y = self.pop(bus);

        17 + 6 * len
    }

    /// Executes one HuC6280 instruction and returns `(cpu_cycles, opcode)`.
    #[inline(always)]
    pub(crate) fn execute_one<B: ExecBus>(&mut self, bus: &mut B) -> (u32, u8) {
        let opcode = self.fetch(bus);
        let t_active = (self.p & flag::T) != 0;
        // Every instruction except SET ($F4) clears the T flag.
        if opcode != 0xF4 {
            self.p &= !flag::T;
        }

        let cycles = match opcode {
            // --- Control / Interrupts / Stack ---
            0x00 => {
                // BRK: skips signature byte, pushes PC, pushes P|B (with T=0), sets I, clears D.
                let _sig = self.fetch(bus);
                let [lo, hi] = self.pc.to_le_bytes();
                self.push(bus, hi);
                self.push(bus, lo);
                self.push(bus, (self.p & !flag::T) | flag::B);
                self.p = (self.p & !(flag::D | flag::T)) | flag::I;
                let vlo = self.read_logical_exec(bus, vector::IRQ2);
                let vhi = self.read_logical_exec(bus, vector::IRQ2.wrapping_add(1));
                self.pc = u16::from_le_bytes([vlo, vhi]);
                8
            }
            0x08 => {
                // PHP: pushes P with B=1 (T already cleared above).
                self.push(bus, self.p | flag::B);
                3
            }
            0x28 => {
                // PLP: restores P with B=0.
                self.p = self.pop(bus) & !flag::B;
                4
            }
            0x48 => {
                let a = self.a;
                self.push(bus, a);
                3
            }
            0x68 => {
                let val = self.pop(bus);
                self.a = val;
                self.set_nz(val);
                4
            }
            0x5A => {
                let y = self.y;
                self.push(bus, y);
                3
            }
            0x7A => {
                let val = self.pop(bus);
                self.y = val;
                self.set_nz(val);
                4
            }
            0xDA => {
                let x = self.x;
                self.push(bus, x);
                3
            }
            0xFA => {
                let val = self.pop(bus);
                self.x = val;
                self.set_nz(val);
                4
            }
            0x40 => {
                // RTI
                self.p = self.pop(bus) & !flag::B;
                let lo = self.pop(bus);
                let hi = self.pop(bus);
                self.pc = u16::from_le_bytes([lo, hi]);
                7
            }
            0x60 => {
                // RTS
                let lo = self.pop(bus);
                let hi = self.pop(bus);
                self.pc = u16::from_le_bytes([lo, hi]).wrapping_add(1);
                7
            }
            0x20 => {
                // JSR abs
                let target = self.fetch16(bus);
                let ret = self.pc.wrapping_sub(1);
                let [lo, hi] = ret.to_le_bytes();
                self.push(bus, hi);
                self.push(bus, lo);
                self.pc = target;
                7
            }
            0x44 => {
                // BSR rel
                let rel = self.fetch(bus) as i8;
                let ret = self.pc.wrapping_sub(1);
                let [lo, hi] = ret.to_le_bytes();
                self.push(bus, hi);
                self.push(bus, lo);
                self.pc = self.pc.wrapping_add_signed(i16::from(rel));
                8
            }
            0x4C => {
                // JMP abs
                self.pc = self.fetch16(bus);
                4
            }
            0x6C => {
                // JMP (abs) - 65C02/HuC6280 has no page-wrap bug
                let ptr = self.fetch16(bus);
                let lo = self.read_logical_exec(bus, ptr);
                let hi = self.read_logical_exec(bus, ptr.wrapping_add(1));
                self.pc = u16::from_le_bytes([lo, hi]);
                7
            }
            0x7C => {
                // JMP (abs,X)
                let ptr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let lo = self.read_logical_exec(bus, ptr);
                let hi = self.read_logical_exec(bus, ptr.wrapping_add(1));
                self.pc = u16::from_le_bytes([lo, hi]);
                7
            }

            // --- HuC6280 special instructions ---
            0x03 => {
                // ST0 #imm
                let imm = self.fetch(bus);
                bus.write_vdc(0, imm);
                4
            }
            0x13 => {
                // ST1 #imm
                let imm = self.fetch(bus);
                bus.write_vdc(2, imm);
                4
            }
            0x23 => {
                // ST2 #imm
                let imm = self.fetch(bus);
                bus.write_vdc(3, imm);
                4
            }
            0x43 => {
                // TMA #imm
                let mask = self.fetch(bus);
                if mask == 0 {
                    self.a = self.mpr_latch;
                } else {
                    let mut val = 0u8;
                    for (i, &bank) in self.mpr.iter().enumerate() {
                        if (mask >> i) & 1 != 0 {
                            val |= bank;
                        }
                    }
                    self.mpr_latch = val;
                    self.a = val;
                }
                4
            }
            0x53 => {
                // TAM #imm
                let mask = self.fetch(bus);
                if mask != 0 {
                    for (i, bank) in self.mpr.iter_mut().enumerate() {
                        if (mask >> i) & 1 != 0 {
                            *bank = self.a;
                        }
                    }
                    self.mpr_latch = self.a;
                }
                5
            }
            0x02 => {
                // SXY
                core::mem::swap(&mut self.x, &mut self.y);
                3
            }
            0x22 => {
                // SAX
                core::mem::swap(&mut self.a, &mut self.x);
                3
            }
            0x42 => {
                // SAY
                core::mem::swap(&mut self.a, &mut self.y);
                3
            }
            0x62 => {
                // CLA
                self.a = 0;
                2
            }
            0x82 => {
                // CLX
                self.x = 0;
                2
            }
            0xC2 => {
                // CLY
                self.y = 0;
                2
            }
            0x54 => {
                // CSL
                self.high_speed = false;
                3
            }
            0xD4 => {
                // CSH
                self.high_speed = true;
                3
            }
            0xF4 => {
                // SET
                self.p |= flag::T;
                2
            }
            0x73 => self.do_block(bus, BlockMode::Tii),
            0xC3 => self.do_block(bus, BlockMode::Tdd),
            0xD3 => self.do_block(bus, BlockMode::Tin),
            0xE3 => self.do_block(bus, BlockMode::Tia),
            0xF3 => self.do_block(bus, BlockMode::Tai),

            // --- TST ---
            0x83 => {
                let imm = self.fetch(bus);
                let zp = self.fetch(bus);
                let val = self.read_zp(bus, zp);
                self.do_tst(imm, val);
                7
            }
            0x93 => {
                let imm = self.fetch(bus);
                let addr = self.fetch16(bus);
                let val = self.read_logical_exec(bus, addr);
                self.do_tst(imm, val);
                8
            }
            0xA3 => {
                let imm = self.fetch(bus);
                let zp = self.fetch(bus).wrapping_add(self.x);
                let val = self.read_zp(bus, zp);
                self.do_tst(imm, val);
                7
            }
            0xB3 => {
                let imm = self.fetch(bus);
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let val = self.read_logical_exec(bus, addr);
                self.do_tst(imm, val);
                8
            }

            // --- Flags ---
            0x18 => {
                self.p &= !flag::C;
                2
            }
            0x38 => {
                self.p |= flag::C;
                2
            }
            0x58 => {
                self.p &= !flag::I;
                2
            }
            0x78 => {
                self.p |= flag::I;
                2
            }
            0xB8 => {
                self.p &= !flag::V;
                2
            }
            0xD8 => {
                self.p &= !flag::D;
                2
            }
            0xF8 => {
                self.p |= flag::D;
                2
            }

            // --- Transfers ---
            0xAA => {
                self.x = self.a;
                self.set_nz(self.x);
                2
            }
            0xA8 => {
                self.y = self.a;
                self.set_nz(self.y);
                2
            }
            0xBA => {
                self.x = self.s;
                self.set_nz(self.x);
                2
            }
            0x8A => {
                self.a = self.x;
                self.set_nz(self.a);
                2
            }
            0x9A => {
                self.s = self.x;
                2
            }
            0x98 => {
                self.a = self.y;
                self.set_nz(self.a);
                2
            }

            // --- Branches ---
            0x10 => self.branch(bus, self.p & flag::N == 0),
            0x30 => self.branch(bus, self.p & flag::N != 0),
            0x50 => self.branch(bus, self.p & flag::V == 0),
            0x70 => self.branch(bus, self.p & flag::V != 0),
            0x80 => self.branch(bus, true),
            0x90 => self.branch(bus, self.p & flag::C == 0),
            0xB0 => self.branch(bus, self.p & flag::C != 0),
            0xD0 => self.branch(bus, self.p & flag::Z == 0),
            0xF0 => self.branch(bus, self.p & flag::Z != 0),

            // --- BBR0..7 and BBS0..7 ---
            0x0F | 0x1F | 0x2F | 0x3F | 0x4F | 0x5F | 0x6F | 0x7F => {
                let bit = (opcode >> 4) & 7;
                let zp = self.fetch(bus);
                let rel = self.fetch(bus) as i8;
                let val = self.read_zp(bus, zp);
                if (val >> bit) & 1 == 0 {
                    self.pc = self.pc.wrapping_add_signed(i16::from(rel));
                    8
                } else {
                    6
                }
            }
            0x8F | 0x9F | 0xAF | 0xBF | 0xCF | 0xDF | 0xEF | 0xFF => {
                let bit = (opcode >> 4) & 7;
                let zp = self.fetch(bus);
                let rel = self.fetch(bus) as i8;
                let val = self.read_zp(bus, zp);
                if (val >> bit) & 1 != 0 {
                    self.pc = self.pc.wrapping_add_signed(i16::from(rel));
                    8
                } else {
                    6
                }
            }

            // --- RMB0..7 and SMB0..7 ---
            0x07 | 0x17 | 0x27 | 0x37 | 0x47 | 0x57 | 0x67 | 0x77 => {
                let bit = (opcode >> 4) & 7;
                let zp = self.fetch(bus);
                let val = self.read_zp(bus, zp) & !(1 << bit);
                self.write_zp(bus, zp, val);
                7
            }
            0x87 | 0x97 | 0xA7 | 0xB7 | 0xC7 | 0xD7 | 0xE7 | 0xF7 => {
                let bit = (opcode >> 4) & 7;
                let zp = self.fetch(bus);
                let val = self.read_zp(bus, zp) | (1 << bit);
                self.write_zp(bus, zp, val);
                7
            }

            // --- ORA ---
            0x09 => {
                let v = self.fetch(bus);
                2 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x05 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x15 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x0D => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x1D => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x19 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x12 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x01 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }
            0x11 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Ora, v, t_active)
            }

            // --- AND ---
            0x29 => {
                let v = self.fetch(bus);
                2 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x25 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x35 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x2D => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x3D => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x39 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x32 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x21 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::And, v, t_active)
            }
            0x31 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::And, v, t_active)
            }

            // --- EOR ---
            0x49 => {
                let v = self.fetch(bus);
                2 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x45 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x55 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x4D => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x5D => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x59 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x52 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x41 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }
            0x51 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Eor, v, t_active)
            }

            // --- ADC ---
            0x69 => {
                let v = self.fetch(bus);
                2 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x65 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x75 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x6D => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x7D => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x79 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x72 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x61 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }
            0x71 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Adc, v, t_active)
            }

            // --- SBC (never uses T-flag) ---
            0xE9 => {
                let v = self.fetch(bus);
                2 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xE5 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xF5 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                4 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xED => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xFD => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xF9 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                5 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xF2 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xE1 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Sbc, v, false)
            }
            0xF1 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                7 + self.do_alu(bus, AluOp::Sbc, v, false)
            }

            // --- CMP ---
            0xC9 => {
                let v = self.fetch(bus);
                self.cmp(self.a, v);
                2
            }
            0xC5 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.cmp(self.a, v);
                4
            }
            0xD5 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                self.cmp(self.a, v);
                4
            }
            0xCD => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.a, v);
                5
            }
            0xDD => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.a, v);
                5
            }
            0xD9 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.a, v);
                5
            }
            0xD2 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.a, v);
                7
            }
            0xC1 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.a, v);
                7
            }
            0xD1 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.a, v);
                7
            }

            // --- CPX / CPY ---
            0xE0 => {
                let v = self.fetch(bus);
                self.cmp(self.x, v);
                2
            }
            0xE4 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.cmp(self.x, v);
                4
            }
            0xEC => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.x, v);
                5
            }
            0xC0 => {
                let v = self.fetch(bus);
                self.cmp(self.y, v);
                2
            }
            0xC4 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.cmp(self.y, v);
                4
            }
            0xCC => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.cmp(self.y, v);
                5
            }

            // --- LDA ---
            0xA9 => {
                let v = self.fetch(bus);
                self.a = v;
                self.set_nz(v);
                2
            }
            0xA5 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.a = v;
                self.set_nz(v);
                4
            }
            0xB5 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                self.a = v;
                self.set_nz(v);
                4
            }
            0xAD => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.a = v;
                self.set_nz(v);
                5
            }
            0xBD => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                self.a = v;
                self.set_nz(v);
                5
            }
            0xB9 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                self.a = v;
                self.set_nz(v);
                5
            }
            0xB2 => {
                let addr = self.addr_zp_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                self.a = v;
                self.set_nz(v);
                7
            }
            0xA1 => {
                let addr = self.addr_zp_x_ind(bus);
                let v = self.read_logical_exec(bus, addr);
                self.a = v;
                self.set_nz(v);
                7
            }
            0xB1 => {
                let addr = self.addr_zp_ind_y(bus);
                let v = self.read_logical_exec(bus, addr);
                self.a = v;
                self.set_nz(v);
                7
            }

            // --- LDX / LDY ---
            0xA2 => {
                let v = self.fetch(bus);
                self.x = v;
                self.set_nz(v);
                2
            }
            0xA6 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.x = v;
                self.set_nz(v);
                4
            }
            0xB6 => {
                let zp = self.fetch(bus).wrapping_add(self.y);
                let v = self.read_zp(bus, zp);
                self.x = v;
                self.set_nz(v);
                4
            }
            0xAE => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.x = v;
                self.set_nz(v);
                5
            }
            0xBE => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                let v = self.read_logical_exec(bus, addr);
                self.x = v;
                self.set_nz(v);
                5
            }
            0xA0 => {
                let v = self.fetch(bus);
                self.y = v;
                self.set_nz(v);
                2
            }
            0xA4 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.y = v;
                self.set_nz(v);
                4
            }
            0xB4 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                self.y = v;
                self.set_nz(v);
                4
            }
            0xAC => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.y = v;
                self.set_nz(v);
                5
            }
            0xBC => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                self.y = v;
                self.set_nz(v);
                5
            }

            // --- STA ---
            0x85 => {
                let zp = self.fetch(bus);
                self.write_zp(bus, zp, self.a);
                4
            }
            0x95 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                self.write_zp(bus, zp, self.a);
                4
            }
            0x8D => {
                let addr = self.fetch16(bus);
                self.write_logical_exec(bus, addr, self.a);
                5
            }
            0x9D => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                self.write_logical_exec(bus, addr, self.a);
                5
            }
            0x99 => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.y));
                self.write_logical_exec(bus, addr, self.a);
                5
            }
            0x92 => {
                let addr = self.addr_zp_ind(bus);
                self.write_logical_exec(bus, addr, self.a);
                7
            }
            0x81 => {
                let addr = self.addr_zp_x_ind(bus);
                self.write_logical_exec(bus, addr, self.a);
                7
            }
            0x91 => {
                let addr = self.addr_zp_ind_y(bus);
                self.write_logical_exec(bus, addr, self.a);
                7
            }

            // --- STX / STY / STZ ---
            0x86 => {
                let zp = self.fetch(bus);
                self.write_zp(bus, zp, self.x);
                4
            }
            0x96 => {
                let zp = self.fetch(bus).wrapping_add(self.y);
                self.write_zp(bus, zp, self.x);
                4
            }
            0x8E => {
                let addr = self.fetch16(bus);
                self.write_logical_exec(bus, addr, self.x);
                5
            }
            0x84 => {
                let zp = self.fetch(bus);
                self.write_zp(bus, zp, self.y);
                4
            }
            0x94 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                self.write_zp(bus, zp, self.y);
                4
            }
            0x8C => {
                let addr = self.fetch16(bus);
                self.write_logical_exec(bus, addr, self.y);
                5
            }
            0x64 => {
                let zp = self.fetch(bus);
                self.write_zp(bus, zp, 0);
                4
            }
            0x74 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                self.write_zp(bus, zp, 0);
                4
            }
            0x9C => {
                let addr = self.fetch16(bus);
                self.write_logical_exec(bus, addr, 0);
                5
            }
            0x9E => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                self.write_logical_exec(bus, addr, 0);
                5
            }

            // --- BIT / TSB / TRB ---
            0x89 => {
                // HuC6280 BIT #imm updates N, V, and Z (unlike WDC 65C02).
                let imm = self.fetch(bus);
                self.do_bit(imm);
                2
            }
            0x24 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                self.do_bit(v);
                4
            }
            0x34 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                self.do_bit(v);
                4
            }
            0x2C => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                self.do_bit(v);
                5
            }
            0x3C => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                self.do_bit(v);
                5
            }
            0x04 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                let res = self.do_tsb(v);
                self.write_zp(bus, zp, res);
                6
            }
            0x0C => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                let res = self.do_tsb(v);
                self.write_logical_exec(bus, addr, res);
                7
            }
            0x14 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                let res = self.do_trb(v);
                self.write_zp(bus, zp, res);
                6
            }
            0x1C => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                let res = self.do_trb(v);
                self.write_logical_exec(bus, addr, res);
                7
            }

            // --- INC / DEC ---
            0x1A => {
                self.a = self.a.wrapping_add(1);
                self.set_nz(self.a);
                2
            }
            0x3A => {
                self.a = self.a.wrapping_sub(1);
                self.set_nz(self.a);
                2
            }
            0xE8 => {
                self.x = self.x.wrapping_add(1);
                self.set_nz(self.x);
                2
            }
            0xCA => {
                self.x = self.x.wrapping_sub(1);
                self.set_nz(self.x);
                2
            }
            0xC8 => {
                self.y = self.y.wrapping_add(1);
                self.set_nz(self.y);
                2
            }
            0x88 => {
                self.y = self.y.wrapping_sub(1);
                self.set_nz(self.y);
                2
            }
            0xE6 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp).wrapping_add(1);
                self.write_zp(bus, zp, v);
                self.set_nz(v);
                6
            }
            0xF6 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp).wrapping_add(1);
                self.write_zp(bus, zp, v);
                self.set_nz(v);
                6
            }
            0xEE => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr).wrapping_add(1);
                self.write_logical_exec(bus, addr, v);
                self.set_nz(v);
                7
            }
            0xFE => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr).wrapping_add(1);
                self.write_logical_exec(bus, addr, v);
                self.set_nz(v);
                7
            }
            0xC6 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp).wrapping_sub(1);
                self.write_zp(bus, zp, v);
                self.set_nz(v);
                6
            }
            0xD6 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp).wrapping_sub(1);
                self.write_zp(bus, zp, v);
                self.set_nz(v);
                6
            }
            0xCE => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr).wrapping_sub(1);
                self.write_logical_exec(bus, addr, v);
                self.set_nz(v);
                7
            }
            0xDE => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr).wrapping_sub(1);
                self.write_logical_exec(bus, addr, v);
                self.set_nz(v);
                7
            }

            // --- ASL / LSR / ROL / ROR ---
            0x0A => {
                self.a = self.do_asl(self.a);
                2
            }
            0x06 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                let r = self.do_asl(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x16 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                let r = self.do_asl(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x0E => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_asl(v);
                self.write_logical_exec(bus, addr, r);
                7
            }
            0x1E => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_asl(v);
                self.write_logical_exec(bus, addr, r);
                7
            }

            0x4A => {
                self.a = self.do_lsr(self.a);
                2
            }
            0x46 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                let r = self.do_lsr(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x56 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                let r = self.do_lsr(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x4E => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_lsr(v);
                self.write_logical_exec(bus, addr, r);
                7
            }
            0x5E => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_lsr(v);
                self.write_logical_exec(bus, addr, r);
                7
            }

            0x2A => {
                self.a = self.do_rol(self.a);
                2
            }
            0x26 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                let r = self.do_rol(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x36 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                let r = self.do_rol(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x2E => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_rol(v);
                self.write_logical_exec(bus, addr, r);
                7
            }
            0x3E => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_rol(v);
                self.write_logical_exec(bus, addr, r);
                7
            }

            0x6A => {
                self.a = self.do_ror(self.a);
                2
            }
            0x66 => {
                let zp = self.fetch(bus);
                let v = self.read_zp(bus, zp);
                let r = self.do_ror(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x76 => {
                let zp = self.fetch(bus).wrapping_add(self.x);
                let v = self.read_zp(bus, zp);
                let r = self.do_ror(v);
                self.write_zp(bus, zp, r);
                6
            }
            0x6E => {
                let addr = self.fetch16(bus);
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_ror(v);
                self.write_logical_exec(bus, addr, r);
                7
            }
            0x7E => {
                let addr = self.fetch16(bus).wrapping_add(u16::from(self.x));
                let v = self.read_logical_exec(bus, addr);
                let r = self.do_ror(v);
                self.write_logical_exec(bus, addr, r);
                7
            }

            // --- NOP and undefined opcodes (1-byte, 2-cycle NOPs on HuC6280) ---
            _ => 2,
        };
        (cycles, opcode)
    }
}
