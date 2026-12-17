//! Bit-string (`0x59`), character-string (`0x58`), BCD (`0x5A`), and bitfield (`0x5D`)
//! instruction implementations for [`V60`].

use crate::{Bus, V60, am::Size, psw};

impl V60 {
    /// Read a single bit at `(base_addr, signed_bit_offset)` in little-endian bit order.
    #[inline]
    fn read_bit<B: Bus>(&self, bus: &mut B, base: u32, bit_off: i32) -> bool {
        let byte_off = bit_off.div_euclid(8);
        let bit_idx = bit_off.rem_euclid(8) as u8;
        let addr = base.wrapping_add(byte_off as u32);
        (self.mem_read_u8(bus, addr) >> bit_idx) & 1 != 0
    }

    /// Write a single bit at `(base_addr, signed_bit_offset)` in little-endian bit order.
    #[inline]
    fn write_bit<B: Bus>(&self, bus: &mut B, base: u32, bit_off: i32, val: bool) {
        let byte_off = bit_off.div_euclid(8);
        let bit_idx = bit_off.rem_euclid(8) as u8;
        let addr = base.wrapping_add(byte_off as u32);
        let cur = self.mem_read_u8(bus, addr);
        let next = if val { cur | (1 << bit_idx) } else { cur & !(1 << bit_idx) };
        self.mem_write_u8(bus, addr, next);
    }

    /// Execute `0x58`-prefixed character string instructions.
    ///
    /// Register convention:
    /// - `r[26]`: element count (length)
    /// - `r[27]`: fill or stop element (for `MOVCF*`, `MOVCS*`, `CMPCF*`, `CMPCS*`)
    /// - `r[28]`: destination count for fill variants, or matched element index for `SCHC*`/`SKPC*`
    ///
    /// `subop` bit 5 (`0x20`) selects halfword (`.H`) elements; clear selects byte (`.B`).
    pub(crate) fn exec_char_string<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x80) != 0;
        let m2 = (sub & 0x40) != 0;
        let half = (sub & 0x20) != 0;
        let op = sub & 0x1F;
        let sz = if half { Size::H } else { Size::B };
        let step = sz.bytes();

        let op1 = self.decode_am(bus, m1, sz, inst_pc);
        let op2 = self.decode_am(bus, m2, sz, inst_pc);

        let down = (op & 1) != 0;
        let count = self.r[26];
        let mut src_ea = self.operand_ea(op1);
        let mut dst_ea = self.operand_ea(op2);

        let read_elem = |cpu: &Self, bus: &mut B, addr: u32| -> u32 {
            if half {
                u32::from(cpu.mem_read_u16(bus, addr))
            } else {
                u32::from(cpu.mem_read_u8(bus, addr))
            }
        };
        let write_elem = |cpu: &Self, bus: &mut B, addr: u32, v: u32| {
            if half {
                cpu.mem_write_u16(bus, addr, v as u16);
            } else {
                cpu.mem_write_u8(bus, addr, v as u8);
            }
        };
        let advance = |addr: u32| -> u32 {
            if down { addr.wrapping_sub(step) } else { addr.wrapping_add(step) }
        };

        match op {
            // MOVCU / MOVCD
            0x00 | 0x01 => {
                for _ in 0..count {
                    let v = read_elem(self, bus, src_ea);
                    write_elem(self, bus, dst_ea, v);
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                }
                self.r[26] = 0;
                12u32.saturating_add(count.saturating_mul(4))
            }
            // MOVCFU / MOVCFD (move with fill up to r[28] destination elements)
            0x02 | 0x03 => {
                let dst_len = self.r[28];
                let fill = self.r[27] & sz.mask();
                let copy_n = count.min(dst_len);
                for _ in 0..copy_n {
                    let v = read_elem(self, bus, src_ea);
                    write_elem(self, bus, dst_ea, v);
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                }
                for _ in copy_n..dst_len {
                    write_elem(self, bus, dst_ea, fill);
                    dst_ea = advance(dst_ea);
                }
                self.r[26] = count.saturating_sub(copy_n);
                self.r[28] = 0;
                12u32.saturating_add(dst_len.saturating_mul(4))
            }
            // MOVCSU / MOVCSD (move until stop value r[27] encountered)
            0x04 | 0x05 => {
                let stop = self.r[27] & sz.mask();
                let mut moved = 0u32;
                let mut stopped = false;
                for _ in 0..count {
                    let v = read_elem(self, bus, src_ea);
                    if v == stop {
                        stopped = true;
                        break;
                    }
                    write_elem(self, bus, dst_ea, v);
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                    moved += 1;
                }
                self.r[26] = count - moved;
                self.r[28] = moved;
                self.set_flag(psw::Z, stopped);
                12u32.saturating_add(moved.saturating_mul(4))
            }
            // CMPCU / CMPCD
            0x08 | 0x09 => {
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                let mut i = 0u32;
                while i < count {
                    let s = read_elem(self, bus, src_ea);
                    let d = read_elem(self, bus, dst_ea);
                    if s != d {
                        self.set_cmp_flags(d, s, sz);
                        break;
                    }
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                    i += 1;
                }
                self.r[26] = count - i;
                self.r[28] = i;
                12u32.saturating_add(i.saturating_mul(4))
            }
            // CMPCFU / CMPCFD (compare with fill r[27] for shorter string)
            0x0A | 0x0B => {
                let dst_len = self.r[28];
                let fill = self.r[27] & sz.mask();
                let total = count.max(dst_len);
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                let mut i = 0u32;
                while i < total {
                    let s = if i < count {
                        let v = read_elem(self, bus, src_ea);
                        src_ea = advance(src_ea);
                        v
                    } else {
                        fill
                    };
                    let d = if i < dst_len {
                        let v = read_elem(self, bus, dst_ea);
                        dst_ea = advance(dst_ea);
                        v
                    } else {
                        fill
                    };
                    if s != d {
                        self.set_cmp_flags(d, s, sz);
                        break;
                    }
                    i += 1;
                }
                self.r[26] = count.saturating_sub(i);
                self.r[28] = dst_len.saturating_sub(i);
                12u32.saturating_add(i.saturating_mul(4))
            }
            // CMPCSU / CMPCSD (compare until stop value r[27])
            0x0C | 0x0D => {
                let stop = self.r[27] & sz.mask();
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                let mut i = 0u32;
                while i < count {
                    let s = read_elem(self, bus, src_ea);
                    let d = read_elem(self, bus, dst_ea);
                    if s != d {
                        self.set_cmp_flags(d, s, sz);
                        break;
                    }
                    if s == stop {
                        break;
                    }
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                    i += 1;
                }
                self.r[26] = count - i;
                self.r[28] = i;
                12u32.saturating_add(i.saturating_mul(4))
            }
            // SCHCU / SCHCD (search string at op1 for target value op2)
            0x10 | 0x11 => {
                let needle = self.read_op(bus, op2, sz);
                let mut found = false;
                let mut i = 0u32;
                while i < count {
                    let v = read_elem(self, bus, src_ea);
                    if v == needle {
                        found = true;
                        break;
                    }
                    src_ea = advance(src_ea);
                    i += 1;
                }
                self.r[26] = count - i;
                self.r[28] = i;
                self.set_flag(psw::Z, found);
                12u32.saturating_add(i.saturating_mul(4))
            }
            // SKPCU / SKPCD (skip string at op1 while elements equal op2)
            0x12 | 0x13 => {
                let skip_val = self.read_op(bus, op2, sz);
                let mut found_diff = false;
                let mut i = 0u32;
                while i < count {
                    let v = read_elem(self, bus, src_ea);
                    if v != skip_val {
                        found_diff = true;
                        break;
                    }
                    src_ea = advance(src_ea);
                    i += 1;
                }
                self.r[26] = count - i;
                self.r[28] = i;
                self.set_flag(psw::Z, found_diff);
                12u32.saturating_add(i.saturating_mul(4))
            }
            _ => 4,
        }
    }

    /// Execute `0x59`-prefixed bit-string instructions.
    ///
    /// Register convention:
    /// - `r[26]`: bit length
    /// - `r[27]`: source bit offset (signed)
    /// - `r[28]`: destination bit offset (signed), or matched offset distance on `SCH0BS*`/`SCH1BS*`
    pub(crate) fn exec_bit_string<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x80) != 0;
        let m2 = (sub & 0x40) != 0;
        let op = sub & 0x3F;

        let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
        let op2 = self.decode_am(bus, m2, Size::B, inst_pc);

        let src_base = self.operand_ea(op1);
        let dst_base = self.operand_ea(op2);
        let down = (op & 1) != 0;
        let delta: i32 = if down { -1 } else { 1 };
        let len = self.r[26];

        match op {
            // Bit-string transfer and bitwise combine ops
            0x00..=0x0F => {
                let mut s_off = self.r[27] as i32;
                let mut d_off = self.r[28] as i32;
                for _ in 0..len {
                    let sb = self.read_bit(bus, src_base, s_off);
                    let out = match op >> 1 {
                        0 => sb,                                        // MOVBSU / MOVBSD
                        1 => !sb,                                       // MOVNBSU / MOVNBSD
                        2 => self.read_bit(bus, dst_base, d_off) & sb,  // ANDBSU / ANDBSD
                        3 => self.read_bit(bus, dst_base, d_off) & !sb, // ANDNBSU / ANDNBSD
                        4 => self.read_bit(bus, dst_base, d_off) | sb,  // ORBSU / ORBSD
                        5 => self.read_bit(bus, dst_base, d_off) | !sb, // ORNBSU / ORNBSD
                        6 => self.read_bit(bus, dst_base, d_off) ^ sb,  // XORBSU / XORBSD
                        _ => !sb,                                       // NOTBSU / NOTBSD
                    };
                    self.write_bit(bus, dst_base, d_off, out);
                    s_off = s_off.wrapping_add(delta);
                    d_off = d_off.wrapping_add(delta);
                }
                self.r[26] = 0;
                self.r[27] = s_off as u32;
                self.r[28] = d_off as u32;
                14u32.saturating_add(len.saturating_mul(2))
            }
            // SCH0BSU / SCH0BSD / SCH1BSU / SCH1BSD
            0x10..=0x13 => {
                let want = (op & 2) != 0;
                let mut s_off = self.r[27] as i32;
                let mut found = false;
                let mut i = 0u32;
                while i < len {
                    if self.read_bit(bus, src_base, s_off) == want {
                        found = true;
                        break;
                    }
                    s_off = s_off.wrapping_add(delta);
                    i += 1;
                }
                self.r[26] = len - i;
                self.r[27] = s_off as u32;
                self.r[28] = i;
                self.write_op(bus, op2, Size::W, i);
                self.set_flag(psw::Z, found);
                14u32.saturating_add(i.saturating_mul(2))
            }
            _ => 4,
        }
    }

    /// Execute `0x5A`-prefixed packed/zoned BCD instructions (`ADDDC`, `SUBDC`,
    /// `SUBRDC`, `CVTDPZ`, `CVTZPD`).
    pub(crate) fn exec_decimal<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x80) != 0;
        let m2 = (sub & 0x40) != 0;
        let op = sub & 0x3F;

        match op {
            // ADDDC: packed 2-digit BCD dst = dst + src + CY
            0x00 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let s = self.read_op(bus, op1, Size::B) as u8;
                let d = self.read_op(bus, op2, Size::B) as u8;
                let (res, cy) = bcd_add(d, s, self.flag(psw::CY));
                self.write_op(bus, op2, Size::B, u32::from(res));
                self.set_flag(psw::CY, cy);
                if res != 0 {
                    self.set_flag(psw::Z, false);
                }
                10
            }
            // SUBDC: packed 2-digit BCD dst = dst - src - CY
            0x01 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let s = self.read_op(bus, op1, Size::B) as u8;
                let d = self.read_op(bus, op2, Size::B) as u8;
                let (res, borrow) = bcd_sub(d, s, self.flag(psw::CY));
                self.write_op(bus, op2, Size::B, u32::from(res));
                self.set_flag(psw::CY, borrow);
                if res != 0 {
                    self.set_flag(psw::Z, false);
                }
                10
            }
            // SUBRDC: packed 2-digit BCD dst = src - dst - CY
            0x02 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let s = self.read_op(bus, op1, Size::B) as u8;
                let d = self.read_op(bus, op2, Size::B) as u8;
                let (res, borrow) = bcd_sub(s, d, self.flag(psw::CY));
                self.write_op(bus, op2, Size::B, u32::from(res));
                self.set_flag(psw::CY, borrow);
                if res != 0 {
                    self.set_flag(psw::Z, false);
                }
                10
            }
            // CVTDPZ: packed 1-byte BCD -> 2-byte zoned ASCII decimal (0x30 zone)
            0x04 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::H, inst_pc);
                let s = self.read_op(bus, op1, Size::B) as u8;
                let lo = 0x30 | (s & 0x0F);
                let hi = 0x30 | ((s >> 4) & 0x0F);
                let zoned = u32::from(u16::from_le_bytes([lo, hi]));
                self.write_op(bus, op2, Size::H, zoned);
                self.set_flag(psw::Z, s == 0);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                8
            }
            // CVTZPD: 2-byte zoned decimal -> 1-byte packed BCD
            0x05 => {
                let op1 = self.decode_am(bus, m1, Size::H, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let z = self.read_op(bus, op1, Size::H) as u16;
                let [b0, b1] = z.to_le_bytes();
                let packed = ((b1 & 0x0F) << 4) | (b0 & 0x0F);
                self.write_op(bus, op2, Size::B, u32::from(packed));
                self.set_flag(psw::Z, packed == 0);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                8
            }
            _ => 4,
        }
    }

    /// Execute `0x5D`-prefixed bitfield extract/insert instructions (`EXTBFS`, `EXTBFU`,
    /// `EXTBFZ`, `INSBFR`, `INSBFL`).
    ///
    /// - `AM1`: base memory address of bitfield
    /// - `AM2`: 32-bit destination (`EXTBF*`) or source (`INSBF*`) word
    /// - `r[26]`: bitfield width (`1..=32`)
    /// - `r[27]`: signed bit offset from base address
    pub(crate) fn exec_bitfield<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x80) != 0;
        let m2 = (sub & 0x40) != 0;
        let op = sub & 0x3F;

        let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
        let op2 = self.decode_am(bus, m2, Size::W, inst_pc);

        let base = self.operand_ea(op1);
        let width = self.r[26].clamp(1, 32);
        let bit_off = self.r[27] as i32;

        match op {
            // EXTBFS: extract signed bitfield (sign-extended to 32 bits)
            0x00 => {
                let mut val = 0u32;
                for i in 0..width {
                    if self.read_bit(bus, base, bit_off.wrapping_add(i as i32)) {
                        val |= 1u32 << i;
                    }
                }
                let shift = 32 - width;
                let signed = ((val << shift) as i32 >> shift) as u32;
                self.write_op(bus, op2, Size::W, signed);
                self.set_flag(psw::Z, signed == 0);
                self.set_flag(psw::S, (signed & 0x8000_0000) != 0);
                self.set_flag(psw::OV, false);
                16
            }
            // EXTBFU / EXTBFZ: extract unsigned / zero-extended bitfield
            0x01 | 0x02 => {
                let mut val = 0u32;
                for i in 0..width {
                    if self.read_bit(bus, base, bit_off.wrapping_add(i as i32)) {
                        val |= 1u32 << i;
                    }
                }
                self.write_op(bus, op2, Size::W, val);
                self.set_flag(psw::Z, val == 0);
                self.set_flag(psw::S, (val & 0x8000_0000) != 0);
                self.set_flag(psw::OV, false);
                16
            }
            // INSBFR: insert low `width` bits of op2 into bitfield
            0x03 => {
                let val = self.read_op(bus, op2, Size::W);
                for i in 0..width {
                    self.write_bit(bus, base, bit_off.wrapping_add(i as i32), (val >> i) & 1 != 0);
                }
                16
            }
            // INSBFL: insert high `width` bits of op2 into bitfield
            0x04 => {
                let val = self.read_op(bus, op2, Size::W);
                let top_shift = 32 - width;
                for i in 0..width {
                    self.write_bit(
                        bus,
                        base,
                        bit_off.wrapping_add(i as i32),
                        (val >> (top_shift + i)) & 1 != 0,
                    );
                }
                16
            }
            _ => 4,
        }
    }
}

fn bcd_add(a: u8, b: u8, carry_in: bool) -> (u8, bool) {
    let mut lo = (a & 0x0F) + (b & 0x0F) + u8::from(carry_in);
    let mut c_lo = 0u8;
    if lo > 9 {
        lo -= 10;
        c_lo = 1;
    }
    let mut hi = (a >> 4) + (b >> 4) + c_lo;
    let cy = if hi > 9 {
        hi -= 10;
        true
    } else {
        false
    };
    (((hi & 0x0F) << 4) | (lo & 0x0F), cy)
}

fn bcd_sub(a: u8, b: u8, borrow_in: bool) -> (u8, bool) {
    let mut lo = i16::from(a & 0x0F) - i16::from(b & 0x0F) - i16::from(borrow_in);
    let mut b_lo = 0i16;
    if lo < 0 {
        lo += 10;
        b_lo = 1;
    }
    let mut hi = i16::from(a >> 4) - i16::from(b >> 4) - b_lo;
    let borrow = if hi < 0 {
        hi += 10;
        true
    } else {
        false
    };
    ((((hi as u8) & 0x0F) << 4) | ((lo as u8) & 0x0F), borrow)
}
