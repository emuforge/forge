//! Character-string (`0x58`/`0x5A`), decimal (`0x59`), bit-string (`0x5B`), and bitfield (`0x5D`)
//! Format VII instruction implementations for [`V60`], following the NEC uPD70616 Programmer's
//! Reference Manual.

use crate::{Bus, V60, am::Size, psw};

impl V60 {
    /// Decode a Format VII 8-bit length / pattern extension byte:
    /// bit 7 == 1 selects register `r[ext & 0x1F]`, bit 7 == 0 selects immediate `ext & 0x7F`.
    #[inline]
    fn fetch_fmt7_len<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let ext = self.fetch_u8(bus);
        if (ext & 0x80) != 0 { self.r[usize::from(ext & 0x1F)] } else { u32::from(ext & 0x7F) }
    }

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

    /// Execute `0x58` (`.B`) or `0x5A` (`.H`) Format VIIa / VIIb character string instructions.
    pub(crate) fn exec_char_string<B: Bus>(
        &mut self,
        bus: &mut B,
        half: bool,
        inst_pc: u32,
    ) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x40) != 0;
        let m2 = (sub & 0x20) != 0;
        let op = sub & 0x1F;
        let sz = if half { Size::H } else { Size::B };
        let step = sz.bytes();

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

        // Format VIIb: SCHCU/SCHCD/SKPCU/SKPCD (`0x18..=0x1B`): mod1, len1, mod2
        if (0x18..=0x1B).contains(&op) {
            let op1 = self.decode_am(bus, m1, sz, inst_pc);
            let slen = self.fetch_fmt7_len(bus);
            let op2 = self.decode_am(bus, m2, sz, inst_pc);
            let needle = self.read_op(bus, op2, sz);
            let down = (op & 1) != 0;
            let is_skip = (op & 2) != 0;
            let mut src_ea = self.operand_ea(op1);
            // The operand names the lowest element; the descending forms start at the last one
            // (System 32 programs find the top of a list stack with SKPCD).
            if down && slen > 0 {
                src_ea = src_ea.wrapping_add((slen - 1) * step);
            }
            let mut found = false;
            let mut i = 0u32;
            while i < slen {
                let v = read_elem(self, bus, src_ea);
                if (!is_skip && v == needle) || (is_skip && v != needle) {
                    found = true;
                    break;
                }
                src_ea = if down { src_ea.wrapping_sub(step) } else { src_ea.wrapping_add(step) };
                i += 1;
            }
            self.r[28] = src_ea;
            self.r[27] = i;
            self.set_flag(psw::Z, !found);
            return 12u32.saturating_add(i.saturating_mul(4));
        }

        // Format VIIa: mod1, len1, mod2, len2
        let op1 = self.decode_am(bus, m1, sz, inst_pc);
        let slen = self.fetch_fmt7_len(bus);
        let op2 = self.decode_am(bus, m2, sz, inst_pc);
        let dlen = self.fetch_fmt7_len(bus);

        let down = (op & 1) != 0 && op >= 0x08;
        let advance = |addr: u32| -> u32 {
            if down { addr.wrapping_sub(step) } else { addr.wrapping_add(step) }
        };
        let mut src_ea = self.operand_ea(op1);
        let mut dst_ea = self.operand_ea(op2);

        match op {
            // CMPC (0x00)
            0x00 => {
                let n = slen.min(dlen);
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                let mut i = 0u32;
                while i < n {
                    let s = read_elem(self, bus, src_ea);
                    let d = read_elem(self, bus, dst_ea);
                    if s != d {
                        self.set_cmp_flags(d, s, sz);
                        break;
                    }
                    src_ea = src_ea.wrapping_add(step);
                    dst_ea = dst_ea.wrapping_add(step);
                    i += 1;
                }
                self.r[28] = src_ea;
                self.r[27] = dst_ea;
                12u32.saturating_add(i.saturating_mul(4))
            }
            // CMPCF (0x01, fill char in R26)
            0x01 => {
                let fill = self.r[26] & sz.mask();
                let total = slen.max(dlen);
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                let mut i = 0u32;
                while i < total {
                    let s = if i < slen {
                        let v = read_elem(self, bus, src_ea);
                        src_ea = src_ea.wrapping_add(step);
                        v
                    } else {
                        fill
                    };
                    let d = if i < dlen {
                        let v = read_elem(self, bus, dst_ea);
                        dst_ea = dst_ea.wrapping_add(step);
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
                self.r[28] = src_ea;
                self.r[27] = dst_ea;
                12u32.saturating_add(i.saturating_mul(4))
            }
            // CMPCS (0x02, stop char in R26)
            0x02 => {
                let stop = self.r[26] & sz.mask();
                let n = slen.min(dlen);
                self.set_flag(psw::Z, true);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                self.set_flag(psw::CY, false);
                let mut i = 0u32;
                while i < n {
                    let s = read_elem(self, bus, src_ea);
                    let d = read_elem(self, bus, dst_ea);
                    if s != d {
                        self.set_cmp_flags(d, s, sz);
                        break;
                    }
                    src_ea = src_ea.wrapping_add(step);
                    dst_ea = dst_ea.wrapping_add(step);
                    i += 1;
                    if s == stop {
                        break;
                    }
                }
                self.r[28] = src_ea;
                self.r[27] = dst_ea;
                12u32.saturating_add(i.saturating_mul(4))
            }
            // MOVCU (0x08) / MOVCD (0x09). Both operands name the lowest element; the descending
            // form moves the last element first (System 32 programs copy a table with MOVCD
            // to just above a pointer they set one instruction before).
            0x08 | 0x09 => {
                let n = slen.min(dlen);
                if down && n > 0 {
                    src_ea = src_ea.wrapping_add((n - 1) * step);
                    dst_ea = dst_ea.wrapping_add((n - 1) * step);
                }
                for _ in 0..n {
                    let v = read_elem(self, bus, src_ea);
                    write_elem(self, bus, dst_ea, v);
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                }
                self.r[28] = src_ea;
                self.r[27] = dst_ea;
                12u32.saturating_add(n.saturating_mul(4))
            }
            // MOVCFU (0x0A) / MOVCFD (0x0B, fill char in R26)
            0x0A | 0x0B => {
                let fill = self.r[26] & sz.mask();
                let copy_n = slen.min(dlen);
                if down {
                    // Lowest elements named as for MOVCD: the fill at the top goes first.
                    let mut d = dst_ea.wrapping_add(dlen.saturating_sub(1) * step);
                    for _ in copy_n..dlen {
                        write_elem(self, bus, d, fill);
                        d = d.wrapping_sub(step);
                    }
                    let mut s = src_ea.wrapping_add(copy_n.saturating_sub(1) * step);
                    for _ in 0..copy_n {
                        let v = read_elem(self, bus, s);
                        write_elem(self, bus, d, v);
                        s = s.wrapping_sub(step);
                        d = d.wrapping_sub(step);
                    }
                    self.r[28] = s;
                    self.r[27] = d;
                    return 12u32.saturating_add(dlen.saturating_mul(4));
                }
                for _ in 0..copy_n {
                    let v = read_elem(self, bus, src_ea);
                    write_elem(self, bus, dst_ea, v);
                    src_ea = advance(src_ea);
                    dst_ea = advance(dst_ea);
                }
                for _ in copy_n..dlen {
                    write_elem(self, bus, dst_ea, fill);
                    dst_ea = advance(dst_ea);
                }
                self.r[28] = src_ea;
                self.r[27] = dst_ea;
                12u32.saturating_add(dlen.saturating_mul(4))
            }
            // MOVCS (0x0C, stop char in R26)
            0x0C => {
                let stop = self.r[26] & sz.mask();
                let n = slen.min(dlen);
                let mut moved = 0u32;
                let mut stopped = false;
                for _ in 0..n {
                    let v = read_elem(self, bus, src_ea);
                    write_elem(self, bus, dst_ea, v);
                    src_ea = src_ea.wrapping_add(step);
                    dst_ea = dst_ea.wrapping_add(step);
                    moved += 1;
                    if v == stop {
                        stopped = true;
                        break;
                    }
                }
                self.r[28] = src_ea;
                self.r[27] = dst_ea;
                self.set_flag(psw::Z, stopped);
                12u32.saturating_add(moved.saturating_mul(4))
            }
            _ => 4,
        }
    }

    /// Execute `0x59`-prefixed Format VIIc decimal instructions (`ADDDC`, `SUBDC`,
    /// `SUBRDC`, `CVTD.PZ`, `CVTD.ZP`).
    pub(crate) fn exec_decimal<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x40) != 0;
        let m2 = (sub & 0x20) != 0;
        let op = sub & 0x1F;

        match op {
            // ADDDC (0x00): mod1, mod2, pat
            0x00 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let _pat = self.fetch_fmt7_len(bus);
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
            // SUBDC (0x01)
            0x01 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let _pat = self.fetch_fmt7_len(bus);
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
            // SUBRDC (0x02)
            0x02 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let _pat = self.fetch_fmt7_len(bus);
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
            // CVTD.PZ (0x10): packed 1-byte BCD -> 2-byte zoned decimal using pat upper nibble
            0x10 => {
                let op1 = self.decode_am(bus, m1, Size::B, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::H, inst_pc);
                let pat = (self.fetch_fmt7_len(bus) as u8) & 0xF0;
                let s = self.read_op(bus, op1, Size::B) as u8;
                let lo = pat | ((s >> 4) & 0x0F);
                let hi = pat | (s & 0x0F);
                let zoned = u32::from(u16::from_le_bytes([lo, hi]));
                self.write_op(bus, op2, Size::H, zoned);
                self.set_flag(psw::Z, s == 0);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                8
            }
            // CVTD.ZP (0x18): 2-byte zoned decimal -> 1-byte packed BCD
            0x18 => {
                let op1 = self.decode_am(bus, m1, Size::H, inst_pc);
                let op2 = self.decode_am(bus, m2, Size::B, inst_pc);
                let _pat = self.fetch_fmt7_len(bus);
                let z = self.read_op(bus, op1, Size::H) as u16;
                let [b0, b1] = z.to_le_bytes();
                let packed = ((b0 & 0x0F) << 4) | (b1 & 0x0F);
                self.write_op(bus, op2, Size::B, u32::from(packed));
                self.set_flag(psw::Z, packed == 0);
                self.set_flag(psw::S, false);
                self.set_flag(psw::OV, false);
                8
            }
            _ => 4,
        }
    }

    /// Execute `0x5B`-prefixed Format VIIb bit-string instructions (`SCH0BS*`, `SCH1BS*`,
    /// `MOVBS*`, `NOTBS*`, `ANDBS*`, `ANDNBS*`, `ORBS*`, `ORNBS*`, `XORBS*`, `XORNBS*`).
    pub(crate) fn exec_bit_string<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x40) != 0;
        let m2 = (sub & 0x20) != 0;
        let op = sub & 0x1F;

        let (src_base, mut s_off) = self.decode_bit_am(bus, m1, 1, inst_pc);
        let len = self.fetch_fmt7_len(bus);
        let down = (op & 1) != 0;
        let delta: i32 = if down { -1 } else { 1 };

        // SCH0BSU (0x00), SCH0BSD (0x01), SCH1BSU (0x02), SCH1BSD (0x03)
        if op <= 0x03 {
            let op2 = self.decode_am(bus, m2, Size::W, inst_pc);
            let want = (op & 2) != 0;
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
            self.write_op(bus, op2, Size::W, i);
            self.set_flag(psw::Z, !found);
            return 14u32.saturating_add(i.saturating_mul(2));
        }

        // Bit-string transfer & bitwise ops (`0x08..=0x1B`): second operand is bit address.
        let (dst_base, mut d_off) = self.decode_bit_am(bus, m2, 1, inst_pc);
        for _ in 0..len {
            let sb = self.read_bit(bus, src_base, s_off);
            let out = match op & !1 {
                0x08 => sb,                                        // MOVBSU/D
                0x0A => !sb,                                       // NOTBSU/D
                0x10 => self.read_bit(bus, dst_base, d_off) & sb,  // ANDBSU/D
                0x12 => self.read_bit(bus, dst_base, d_off) & !sb, // ANDNBSU/D
                0x14 => self.read_bit(bus, dst_base, d_off) | sb,  // ORBSU/D
                0x16 => self.read_bit(bus, dst_base, d_off) | !sb, // ORNBSU/D
                0x18 => self.read_bit(bus, dst_base, d_off) ^ sb,  // XORBSU/D
                0x1A => self.read_bit(bus, dst_base, d_off) ^ !sb, // XORNBSU/D
                _ => sb,
            };
            self.write_bit(bus, dst_base, d_off, out);
            s_off = s_off.wrapping_add(delta);
            d_off = d_off.wrapping_add(delta);
        }
        14u32.saturating_add(len.saturating_mul(2))
    }

    /// Execute `0x5D`-prefixed Format VIIb/VIIc bitfield instructions (`CMPBFS/Z/L`,
    /// `EXTBFS/Z/L`, `INSBFR/L`).
    pub(crate) fn exec_bitfield<B: Bus>(&mut self, bus: &mut B, inst_pc: u32) -> u32 {
        let sub = self.fetch_u8(bus);
        let m1 = (sub & 0x40) != 0;
        let m2 = (sub & 0x20) != 0;
        let op = sub & 0x1F;

        match op {
            // INSBFR (0x18) / INSBFL (0x19): Format VIIc: src.w, bdst, blen
            0x18 | 0x19 => {
                let op1 = self.decode_am(bus, m1, Size::W, inst_pc);
                let (dst_base, bit_off) = self.decode_bit_am(bus, m2, 4, inst_pc);
                let width = self.fetch_fmt7_len(bus).min(32);
                let val = self.read_op(bus, op1, Size::W);
                if width > 0 {
                    let shift_base = if op == 0x19 { 32 - width } else { 0 };
                    for i in 0..width {
                        self.write_bit(
                            bus,
                            dst_base,
                            bit_off.wrapping_add(i as i32),
                            (val >> (shift_base + i)) & 1 != 0,
                        );
                    }
                }
                16
            }
            // CMPBFS/Z/L (0x00..=0x02) and EXTBFS/Z/L (0x08..=0x0A): Format VIIb: bsrc, blen, op2
            0x00..=0x02 | 0x08..=0x0A => {
                let (src_base, bit_off) = self.decode_bit_am(bus, m1, 4, inst_pc);
                let width = self.fetch_fmt7_len(bus).min(32);
                let op2 = self.decode_am(bus, m2, Size::W, inst_pc);
                let mut raw = 0u32;
                for i in 0..width {
                    if self.read_bit(bus, src_base, bit_off.wrapping_add(i as i32)) {
                        raw |= 1u32 << i;
                    }
                }
                let val = if width == 0 {
                    0
                } else {
                    match op & 3 {
                        0 => {
                            // Signed (right-justified, sign-extended)
                            let sh = 32 - width;
                            ((raw << sh) as i32 >> sh) as u32
                        }
                        1 => raw,                 // Zero-extended (right-justified)
                        _ => raw << (32 - width), // Left-justified
                    }
                };
                if op < 0x08 {
                    // CMPBF*: compare op2 - extracted bitfield
                    let d = self.read_op(bus, op2, Size::W);
                    self.set_cmp_flags(d, val, Size::W);
                } else {
                    // EXTBF*
                    self.write_op(bus, op2, Size::W, val);
                    self.set_flag(psw::Z, val == 0);
                    self.set_flag(psw::S, (val & 0x8000_0000) != 0);
                    self.set_flag(psw::OV, false);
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
