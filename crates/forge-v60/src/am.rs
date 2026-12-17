//! NEC V60 / V70 addressing mode decoder and operand access helpers.
//!
//! Implements all 21 NEC V60/V70 addressing modes across `m = 0` and `m = 1`:
//! - `m = 0`:
//!   - `0x00..=0x1F`: `disp8[Rn]`
//!   - `0x20..=0x3F`: `disp16[Rn]`
//!   - `0x40..=0x5F`: `disp32[Rn]`
//!   - `0x60..=0x7F`: `[Rn]` (register indirect)
//!   - `0x80..=0x9F`: `[disp8[Rn]]` (8-bit disp deferred)
//!   - `0xA0..=0xBF`: `[disp16[Rn]]` (16-bit disp deferred)
//!   - `0xC0..=0xDF`: `[disp32[Rn]]` (32-bit disp deferred)
//!   - `0xE0..=0xEF`: Quick immediate (`0..=15`)
//!   - `0xF0`: `disp8[PC]`
//!   - `0xF1`: `disp16[PC]`
//!   - `0xF2`: `disp32[PC]`
//!   - `0xF3`: `addr32` (direct 32-bit)
//!   - `0xF4`: `imm` (immediate matching operand width)
//!   - `0xF5`: `addr16` (sign-extended direct 16-bit)
//!   - `0xF8`: `[disp8[PC]]` (PC-rel 8-bit deferred)
//!   - `0xF9`: `[disp16[PC]]` (PC-rel 16-bit deferred)
//!   - `0xFA`: `[disp32[PC]]` (PC-rel 32-bit deferred)
//!   - `0xFB`: `[addr32]` (direct 32-bit deferred)
//!   - `0xFC`: `[addr16]` (direct 16-bit deferred)
//! - `m = 1`:
//!   - `0x00..=0x1F`: `disp8_2[disp8_1[Rn]]` (8-bit double displacement)
//!   - `0x20..=0x3F`: `disp16_2[disp16_1[Rn]]` (16-bit double displacement)
//!   - `0x40..=0x5F`: `disp32_2[disp32_1[Rn]]` (32-bit double displacement)
//!   - `0x60..=0x7F`: `Rn` (register direct)
//!   - `0x80..=0x9F`: `[Rn]+` (auto-increment)
//!   - `0xA0..=0xBF`: `-[Rn]` (auto-decrement)
//!   - `0xC0..=0xDF`: `[Rx]` scaled index prefix followed by an `m = 0` base specifier
//!   - `0xE0..=0xEF`: Quick immediate (`0..=15`)
//!   - `0xF0..=0xF3`: PC/direct double-displacement modes
//!   - `0xF4`: `imm` (immediate matching operand width)

use crate::{Bus, V60};

/// Operand width in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Size {
    /// 8-bit byte (`.B`).
    B,
    /// 16-bit halfword (`.H`).
    H,
    /// 32-bit word / single-precision float (`.W` / `.S`).
    W,
    /// 64-bit doubleword / double-precision float (`.L`).
    L,
}

impl Size {
    #[inline]
    pub(crate) const fn bytes(self) -> u32 {
        match self {
            Self::B => 1,
            Self::H => 2,
            Self::W => 4,
            Self::L => 8,
        }
    }

    #[inline]
    pub(crate) const fn bits(self) -> u32 {
        self.bytes() * 8
    }

    #[inline]
    pub(crate) const fn mask(self) -> u32 {
        match self {
            Self::B => 0x0000_00FF,
            Self::H => 0x0000_FFFF,
            Self::W | Self::L => 0xFFFF_FFFF,
        }
    }

    #[inline]
    pub(crate) const fn sign_bit(self) -> u32 {
        match self {
            Self::B => 0x0000_0080,
            Self::H => 0x0000_8000,
            Self::W | Self::L => 0x8000_0000,
        }
    }
}

/// Decoded operand location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operand {
    /// General-purpose register `r[idx]` (or register pair `r[idx], r[(idx+1)&31]` for `.L`).
    Reg(usize),
    /// Memory effective address.
    Mem(u32),
    /// Immediate 64-bit value (zero-extended for quick imm, exact width for `0xF4`).
    Imm(u64),
}

impl V60 {
    /// Decode one general addressing mode specifier byte (and its trailing extensions)
    /// using mode bit `m` (`false` = `m=0`, `true` = `m=1`) and `inst_pc` for PC-relative modes.
    pub(crate) fn decode_am<B: Bus>(
        &mut self,
        bus: &mut B,
        m: bool,
        size: Size,
        inst_pc: u32,
    ) -> Operand {
        let am = self.fetch_u8(bus);
        if m {
            self.decode_am_m1(bus, am, size, inst_pc)
        } else {
            self.decode_am_m0(bus, am, size, inst_pc)
        }
    }

    fn decode_am_m0<B: Bus>(&mut self, bus: &mut B, am: u8, size: Size, inst_pc: u32) -> Operand {
        let mod_hi = am >> 5;
        let reg = usize::from(am & 0x1F);
        match mod_hi {
            // 000: disp8[Rn]
            0 => {
                let d = i32::from(self.fetch_u8(bus) as i8) as u32;
                Operand::Mem(self.r[reg].wrapping_add(d))
            }
            // 001: disp16[Rn]
            1 => {
                let d = i32::from(self.fetch_u16(bus) as i16) as u32;
                Operand::Mem(self.r[reg].wrapping_add(d))
            }
            // 010: disp32[Rn]
            2 => {
                let d = self.fetch_u32(bus);
                Operand::Mem(self.r[reg].wrapping_add(d))
            }
            // 011: [Rn]
            3 => Operand::Mem(self.r[reg]),
            // 100: [disp8[Rn]]
            4 => {
                let d = i32::from(self.fetch_u8(bus) as i8) as u32;
                let ptr = self.r[reg].wrapping_add(d);
                Operand::Mem(self.mem_read_u32(bus, ptr))
            }
            // 101: [disp16[Rn]]
            5 => {
                let d = i32::from(self.fetch_u16(bus) as i16) as u32;
                let ptr = self.r[reg].wrapping_add(d);
                Operand::Mem(self.mem_read_u32(bus, ptr))
            }
            // 110: [disp32[Rn]]
            6 => {
                let d = self.fetch_u32(bus);
                let ptr = self.r[reg].wrapping_add(d);
                Operand::Mem(self.mem_read_u32(bus, ptr))
            }
            // 111: Quick immediate, PC-relative, Direct, Immediate
            _ => match am {
                0xE0..=0xEF => Operand::Imm(u64::from(am & 0x0F)),
                0xF0 => {
                    let d = i32::from(self.fetch_u8(bus) as i8) as u32;
                    Operand::Mem(inst_pc.wrapping_add(d))
                }
                0xF1 => {
                    let d = i32::from(self.fetch_u16(bus) as i16) as u32;
                    Operand::Mem(inst_pc.wrapping_add(d))
                }
                0xF2 => {
                    let d = self.fetch_u32(bus);
                    Operand::Mem(inst_pc.wrapping_add(d))
                }
                0xF3 => Operand::Mem(self.fetch_u32(bus)),
                0xF4 => Operand::Imm(self.fetch_imm(bus, size)),
                0xF5 => {
                    let a16 = i32::from(self.fetch_u16(bus) as i16) as u32;
                    Operand::Mem(a16)
                }
                0xF8 => {
                    let d = i32::from(self.fetch_u8(bus) as i8) as u32;
                    let ptr = inst_pc.wrapping_add(d);
                    Operand::Mem(self.mem_read_u32(bus, ptr))
                }
                0xF9 => {
                    let d = i32::from(self.fetch_u16(bus) as i16) as u32;
                    let ptr = inst_pc.wrapping_add(d);
                    Operand::Mem(self.mem_read_u32(bus, ptr))
                }
                0xFA => {
                    let d = self.fetch_u32(bus);
                    let ptr = inst_pc.wrapping_add(d);
                    Operand::Mem(self.mem_read_u32(bus, ptr))
                }
                0xFB => {
                    let ptr = self.fetch_u32(bus);
                    Operand::Mem(self.mem_read_u32(bus, ptr))
                }
                0xFC => {
                    let ptr = i32::from(self.fetch_u16(bus) as i16) as u32;
                    Operand::Mem(self.mem_read_u32(bus, ptr))
                }
                _ => Operand::Imm(0),
            },
        }
    }

    fn decode_am_m1<B: Bus>(&mut self, bus: &mut B, am: u8, size: Size, inst_pc: u32) -> Operand {
        let mod_hi = am >> 5;
        let reg = usize::from(am & 0x1F);
        match mod_hi {
            // 000: disp8_2[disp8_1[Rn]] (double displacement 8-bit)
            0 => {
                let d1 = i32::from(self.fetch_u8(bus) as i8) as u32;
                let d2 = i32::from(self.fetch_u8(bus) as i8) as u32;
                let ptr = self.r[reg].wrapping_add(d1);
                Operand::Mem(self.mem_read_u32(bus, ptr).wrapping_add(d2))
            }
            // 001: disp16_2[disp16_1[Rn]] (double displacement 16-bit)
            1 => {
                let d1 = i32::from(self.fetch_u16(bus) as i16) as u32;
                let d2 = i32::from(self.fetch_u16(bus) as i16) as u32;
                let ptr = self.r[reg].wrapping_add(d1);
                Operand::Mem(self.mem_read_u32(bus, ptr).wrapping_add(d2))
            }
            // 010: disp32_2[disp32_1[Rn]] (double displacement 32-bit)
            2 => {
                let d1 = self.fetch_u32(bus);
                let d2 = self.fetch_u32(bus);
                let ptr = self.r[reg].wrapping_add(d1);
                Operand::Mem(self.mem_read_u32(bus, ptr).wrapping_add(d2))
            }
            // 011: Rn (register direct)
            3 => Operand::Reg(reg),
            // 100: [Rn]+ (auto-increment)
            4 => {
                let ea = self.r[reg];
                self.r[reg] = ea.wrapping_add(size.bytes());
                Operand::Mem(ea)
            }
            // 101: -[Rn] (auto-decrement)
            5 => {
                let ea = self.r[reg].wrapping_sub(size.bytes());
                self.r[reg] = ea;
                Operand::Mem(ea)
            }
            // 110: [Rx] scaled index prefix followed by an m=0 base AM byte
            6 => {
                let am2 = self.fetch_u8(bus);
                let base = self.decode_am_m0(bus, am2, size, inst_pc);
                let idx_off = self.r[reg].wrapping_mul(size.bytes());
                match base {
                    Operand::Mem(ea) => Operand::Mem(ea.wrapping_add(idx_off)),
                    Operand::Imm(v) => Operand::Mem((v as u32).wrapping_add(idx_off)),
                    Operand::Reg(r2) => Operand::Mem(self.r[r2].wrapping_add(idx_off)),
                }
            }
            // 111: Quick immediate, PC double-displacement (0xFC..=0xFE), Immediate
            _ => match am {
                0xE0..=0xEF => Operand::Imm(u64::from(am & 0x0F)),
                0xF4 => Operand::Imm(self.fetch_imm(bus, size)),
                0xFC => {
                    let d2 = i32::from(self.fetch_u8(bus) as i8) as u32;
                    let d1 = i32::from(self.fetch_u8(bus) as i8) as u32;
                    let ptr = inst_pc.wrapping_add(d2);
                    Operand::Mem(self.mem_read_u32(bus, ptr).wrapping_add(d1))
                }
                0xFD => {
                    let d2 = i32::from(self.fetch_u16(bus) as i16) as u32;
                    let d1 = i32::from(self.fetch_u16(bus) as i16) as u32;
                    let ptr = inst_pc.wrapping_add(d2);
                    Operand::Mem(self.mem_read_u32(bus, ptr).wrapping_add(d1))
                }
                0xFE => {
                    let d2 = self.fetch_u32(bus);
                    let d1 = self.fetch_u32(bus);
                    let ptr = inst_pc.wrapping_add(d2);
                    Operand::Mem(self.mem_read_u32(bus, ptr).wrapping_add(d1))
                }
                _ => Operand::Imm(0),
            },
        }
    }

    /// Decode a V60/V70 bit addressing mode (`m`, `am` byte) into `(byte_base_addr, signed_bit_offset)`.
    /// Per uPD70616 Programmer's Reference Manual Section 6.2.
    pub(crate) fn decode_bit_am<B: Bus>(
        &mut self,
        bus: &mut B,
        m: bool,
        inc_bytes: u32,
        inst_pc: u32,
    ) -> (u32, i32) {
        let am = self.fetch_u8(bus);
        let mod_hi = am >> 5;
        let reg = usize::from(am & 0x1F);
        if !m {
            match mod_hi {
                0 => (self.r[reg], i32::from(self.fetch_u8(bus) as i8)),
                1 => (self.r[reg], i32::from(self.fetch_u16(bus) as i16)),
                2 => (self.r[reg], self.fetch_u32(bus) as i32),
                3 => (self.r[reg], 0),
                4 => {
                    let d = i32::from(self.fetch_u8(bus) as i8) as u32;
                    (self.mem_read_u32(bus, self.r[reg].wrapping_add(d)), 0)
                }
                5 => {
                    let d = i32::from(self.fetch_u16(bus) as i16) as u32;
                    (self.mem_read_u32(bus, self.r[reg].wrapping_add(d)), 0)
                }
                6 => {
                    let d = self.fetch_u32(bus);
                    (self.mem_read_u32(bus, self.r[reg].wrapping_add(d)), 0)
                }
                _ => match am {
                    0xF0 => (inst_pc, i32::from(self.fetch_u8(bus) as i8)),
                    0xF1 => (inst_pc, i32::from(self.fetch_u16(bus) as i16)),
                    0xF2 => (inst_pc, self.fetch_u32(bus) as i32),
                    0xF3 => (self.fetch_u32(bus), 0),
                    0xF8 => {
                        let d = i32::from(self.fetch_u8(bus) as i8) as u32;
                        (self.mem_read_u32(bus, inst_pc.wrapping_add(d)), 0)
                    }
                    0xF9 => {
                        let d = i32::from(self.fetch_u16(bus) as i16) as u32;
                        (self.mem_read_u32(bus, inst_pc.wrapping_add(d)), 0)
                    }
                    0xFA => {
                        let d = self.fetch_u32(bus);
                        (self.mem_read_u32(bus, inst_pc.wrapping_add(d)), 0)
                    }
                    0xFB => {
                        let ptr = self.fetch_u32(bus);
                        (self.mem_read_u32(bus, ptr), 0)
                    }
                    _ => (0, 0),
                },
            }
        } else {
            match mod_hi {
                0 => {
                    let d2 = i32::from(self.fetch_u8(bus) as i8) as u32;
                    let d1 = i32::from(self.fetch_u8(bus) as i8);
                    (self.mem_read_u32(bus, self.r[reg].wrapping_add(d2)), d1)
                }
                1 => {
                    let d2 = i32::from(self.fetch_u16(bus) as i16) as u32;
                    let d1 = i32::from(self.fetch_u16(bus) as i16);
                    (self.mem_read_u32(bus, self.r[reg].wrapping_add(d2)), d1)
                }
                2 => {
                    let d2 = self.fetch_u32(bus);
                    let d1 = self.fetch_u32(bus) as i32;
                    (self.mem_read_u32(bus, self.r[reg].wrapping_add(d2)), d1)
                }
                3 => (self.r[reg], 0),
                4 => {
                    let ea = self.r[reg];
                    self.r[reg] = ea.wrapping_add(inc_bytes);
                    (ea, 0)
                }
                5 => {
                    let ea = self.r[reg].wrapping_sub(inc_bytes);
                    self.r[reg] = ea;
                    (ea, 0)
                }
                6 => {
                    let am2 = self.fetch_u8(bus);
                    let base = self.decode_am_m0(bus, am2, Size::B, inst_pc);
                    (self.operand_ea(base), self.r[reg] as i32)
                }
                _ => match am {
                    0xFC => {
                        let d2 = i32::from(self.fetch_u8(bus) as i8) as u32;
                        let d1 = i32::from(self.fetch_u8(bus) as i8);
                        (self.mem_read_u32(bus, inst_pc.wrapping_add(d2)), d1)
                    }
                    0xFD => {
                        let d2 = i32::from(self.fetch_u16(bus) as i16) as u32;
                        let d1 = i32::from(self.fetch_u16(bus) as i16);
                        (self.mem_read_u32(bus, inst_pc.wrapping_add(d2)), d1)
                    }
                    0xFE => {
                        let d2 = self.fetch_u32(bus);
                        let d1 = self.fetch_u32(bus) as i32;
                        (self.mem_read_u32(bus, inst_pc.wrapping_add(d2)), d1)
                    }
                    _ => (0, 0),
                },
            }
        }
    }

    fn fetch_imm<B: Bus>(&mut self, bus: &mut B, size: Size) -> u64 {
        match size {
            Size::B => u64::from(self.fetch_u8(bus)),
            Size::H => u64::from(self.fetch_u16(bus)),
            Size::W => u64::from(self.fetch_u32(bus)),
            Size::L => {
                let lo = self.fetch_u32(bus);
                let hi = self.fetch_u32(bus);
                u64::from(lo) | (u64::from(hi) << 32)
            }
        }
    }

    /// Read an operand value of width `size` (zero-extended in the low bits of `u32`).
    #[inline]
    pub(crate) fn read_op<B: Bus>(&self, bus: &mut B, op: Operand, size: Size) -> u32 {
        match op {
            Operand::Reg(idx) => self.r[idx] & size.mask(),
            Operand::Mem(ea) => match size {
                Size::B => u32::from(self.mem_read_u8(bus, ea)),
                Size::H => u32::from(self.mem_read_u16(bus, ea)),
                Size::W | Size::L => self.mem_read_u32(bus, ea),
            },
            Operand::Imm(v) => (v as u32) & size.mask(),
        }
    }

    /// Write an operand value of width `size` (preserving upper bits of a register for `.B`/`.H`).
    #[inline]
    pub(crate) fn write_op<B: Bus>(&mut self, bus: &mut B, op: Operand, size: Size, val: u32) {
        match op {
            Operand::Reg(idx) => match size {
                Size::B => self.r[idx] = (self.r[idx] & 0xFFFF_FF00) | (val & 0xFF),
                Size::H => self.r[idx] = (self.r[idx] & 0xFFFF_0000) | (val & 0xFFFF),
                Size::W | Size::L => self.r[idx] = val,
            },
            Operand::Mem(ea) => match size {
                Size::B => self.mem_write_u8(bus, ea, val as u8),
                Size::H => self.mem_write_u16(bus, ea, val as u16),
                Size::W | Size::L => self.mem_write_u32(bus, ea, val),
            },
            Operand::Imm(_) => {}
        }
    }

    /// Read a 64-bit operand (register pair `r[idx]` low / `r[(idx+1)&31]` high, memory, or imm64).
    #[inline]
    pub(crate) fn read_op_u64<B: Bus>(&self, bus: &mut B, op: Operand) -> u64 {
        match op {
            Operand::Reg(idx) => {
                let lo = self.r[idx];
                let hi = self.r[(idx + 1) & 31];
                u64::from(lo) | (u64::from(hi) << 32)
            }
            Operand::Mem(ea) => self.mem_read_u64(bus, ea),
            Operand::Imm(v) => v,
        }
    }

    /// Write a 64-bit operand (register pair `r[idx]` low / `r[(idx+1)&31]` high, or memory).
    #[inline]
    pub(crate) fn write_op_u64<B: Bus>(&mut self, bus: &mut B, op: Operand, val: u64) {
        match op {
            Operand::Reg(idx) => {
                self.r[idx] = val as u32;
                self.r[(idx + 1) & 31] = (val >> 32) as u32;
            }
            Operand::Mem(ea) => self.mem_write_u64(bus, ea, val),
            Operand::Imm(_) => {}
        }
    }

    /// Resolve an operand's effective address (used by `MOVA`, `JMP`, `JSR`, `CALL`,
    /// string, and bitfield instructions).
    #[inline]
    pub(crate) fn operand_ea(&self, op: Operand) -> u32 {
        match op {
            Operand::Mem(ea) => ea,
            Operand::Reg(idx) => self.r[idx],
            Operand::Imm(v) => v as u32,
        }
    }
}
