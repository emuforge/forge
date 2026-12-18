//! Instruction decoder and execution engine for the Mitsubishi M37710 / M37702 16-bit MCU.

use crate::{Bus, M37710, flag, vector};

/// Selects which of the two 16-bit accumulators (`A` or `B`) an instruction targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Acc {
    A,
    B,
}

/// Addressing mode selector for ALU / `MPY` / `DIV` instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AddrMode {
    DpIndX,
    SrS,
    Dp,
    DpIndLong,
    Imm,
    Abs,
    Long,
    DpIndY,
    DpInd,
    SrSIndY,
    DpX,
    DpIndLongY,
    AbsY,
    AbsX,
    LongX,
}

impl M37710 {
    /// Returns `true` if accumulator/memory operations are 8-bit (`flag::M == 1`).
    #[inline(always)]
    pub(crate) const fn flag_m(&self) -> bool {
        (self.p & flag::M) != 0
    }

    /// Returns `true` if index registers `X` and `Y` are 8-bit (`flag::X == 1`).
    #[inline(always)]
    pub(crate) const fn flag_x(&self) -> bool {
        (self.p & flag::X) != 0
    }

    /// Reads accumulator `A` or `B` (full 16-bit value).
    #[inline(always)]
    fn get_acc(&self, acc: Acc) -> u16 {
        match acc {
            Acc::A => self.a,
            Acc::B => self.b,
        }
    }

    /// Writes accumulator `A` or `B` respecting `flag::M` (preserves high byte when `M == 1`).
    #[inline(always)]
    fn set_acc_m(&mut self, acc: Acc, val: u16) {
        let is8 = self.flag_m();
        let slot = match acc {
            Acc::A => &mut self.a,
            Acc::B => &mut self.b,
        };
        if is8 {
            *slot = (*slot & 0xFF00) | (val & 0x00FF);
        } else {
            *slot = val;
        }
    }

    /// Writes full 16-bit accumulator `A` or `B` regardless of `flag::M`.
    #[inline(always)]
    fn set_acc16(&mut self, acc: Acc, val: u16) {
        match acc {
            Acc::A => self.a = val,
            Acc::B => self.b = val,
        }
    }

    /// Updates `N` and `Z` flags for an 8-bit or 16-bit value.
    #[inline(always)]
    fn set_nz(&mut self, val: u16, is8: bool) {
        self.p &= !(flag::N | flag::Z);
        if is8 {
            let v = val as u8;
            if v == 0 {
                self.p |= flag::Z;
            }
            if (v & 0x80) != 0 {
                self.p |= flag::N;
            }
        } else {
            if val == 0 {
                self.p |= flag::Z;
            }
            if (val & 0x8000) != 0 {
                self.p |= flag::N;
            }
        }
    }

    /// Reads `X` respecting `flag::X` (zero-extended 8-bit `XL` when `X == 1`, full 16-bit when `X == 0`).
    #[inline(always)]
    fn x_val(&self) -> u16 {
        if self.flag_x() { self.x & 0x00FF } else { self.x }
    }

    /// Reads `Y` respecting `flag::X` (zero-extended 8-bit `YL` when `X == 1`, full 16-bit when `X == 0`).
    #[inline(always)]
    fn y_val(&self) -> u16 {
        if self.flag_x() { self.y & 0x00FF } else { self.y }
    }

    /// Writes `X` respecting `flag::X` (preserves `XH` when `X == 1`, per Mitsubishi 7700 manual).
    #[inline(always)]
    fn set_x_m(&mut self, val: u16) {
        if self.flag_x() {
            self.x = (self.x & 0xFF00) | (val & 0x00FF);
        } else {
            self.x = val;
        }
    }

    /// Writes `Y` respecting `flag::X` (preserves `YH` when `X == 1`, per Mitsubishi 7700 manual).
    #[inline(always)]
    fn set_y_m(&mut self, val: u16) {
        if self.flag_x() {
            self.y = (self.y & 0xFF00) | (val & 0x00FF);
        } else {
            self.y = val;
        }
    }

    /// Updates `P`. Unlike the 65816, Mitsubishi 7700 preserves `XH` and `YH` when `X == 1`.
    #[inline(always)]
    fn set_p(&mut self, val: u8) {
        self.p = val;
    }

    #[inline(always)]
    fn pc_addr(&self) -> u32 {
        (u32::from(self.pg) << 16) | u32::from(self.pc)
    }

    #[inline(always)]
    fn fetch_u8(&mut self, bus: &mut impl Bus) -> u8 {
        let addr = self.pc_addr();
        self.pc = self.pc.wrapping_add(1);
        self.read_mem(bus, addr)
    }

    #[inline(always)]
    fn fetch_u16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch_u8(bus);
        let hi = self.fetch_u8(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn fetch_u24(&mut self, bus: &mut impl Bus) -> u32 {
        let lo = self.fetch_u8(bus);
        let mid = self.fetch_u8(bus);
        let hi = self.fetch_u8(bus);
        u32::from(lo) | (u32::from(mid) << 8) | (u32::from(hi) << 16)
    }

    #[inline(always)]
    fn fetch_m(&mut self, bus: &mut impl Bus) -> u16 {
        if self.flag_m() { u16::from(self.fetch_u8(bus)) } else { self.fetch_u16(bus) }
    }

    #[inline(always)]
    fn fetch_x(&mut self, bus: &mut impl Bus) -> u16 {
        if self.flag_x() { u16::from(self.fetch_u8(bus)) } else { self.fetch_u16(bus) }
    }

    #[inline(always)]
    fn read_u16(&mut self, bus: &mut impl Bus, addr: u32) -> u16 {
        let lo = self.read_mem(bus, addr);
        let hi = self.read_mem(bus, (addr.wrapping_add(1)) & 0x00FF_FFFF);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn read_u16_bank0(&mut self, bus: &mut impl Bus, addr: u16) -> u16 {
        let lo = self.read_mem(bus, u32::from(addr));
        let hi = self.read_mem(bus, u32::from(addr.wrapping_add(1)));
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn read_u24_bank0(&mut self, bus: &mut impl Bus, addr: u16) -> u32 {
        let lo = self.read_mem(bus, u32::from(addr));
        let mid = self.read_mem(bus, u32::from(addr.wrapping_add(1)));
        let hi = self.read_mem(bus, u32::from(addr.wrapping_add(2)));
        u32::from(lo) | (u32::from(mid) << 8) | (u32::from(hi) << 16)
    }

    #[inline(always)]
    fn read_m(&mut self, bus: &mut impl Bus, addr: u32) -> u16 {
        if self.flag_m() { u16::from(self.read_mem(bus, addr)) } else { self.read_u16(bus, addr) }
    }

    #[inline(always)]
    fn write_m(&mut self, bus: &mut impl Bus, addr: u32, val: u16) {
        if self.flag_m() {
            self.write_mem(bus, addr, val as u8);
        } else {
            self.write_mem(bus, addr, val as u8);
            self.write_mem(bus, (addr.wrapping_add(1)) & 0x00FF_FFFF, (val >> 8) as u8);
        }
    }

    #[inline(always)]
    fn read_x(&mut self, bus: &mut impl Bus, addr: u32) -> u16 {
        if self.flag_x() { u16::from(self.read_mem(bus, addr)) } else { self.read_u16(bus, addr) }
    }

    #[inline(always)]
    fn write_x(&mut self, bus: &mut impl Bus, addr: u32, val: u16) {
        if self.flag_x() {
            self.write_mem(bus, addr, val as u8);
        } else {
            self.write_mem(bus, addr, val as u8);
            self.write_mem(bus, (addr.wrapping_add(1)) & 0x00FF_FFFF, (val >> 8) as u8);
        }
    }

    #[inline(always)]
    pub(crate) fn push_u8(&mut self, bus: &mut impl Bus, val: u8) {
        let sp = u32::from(self.s);
        self.write_mem(bus, sp, val);
        self.s = self.s.wrapping_sub(1);
    }

    #[inline(always)]
    pub(crate) fn push_u16(&mut self, bus: &mut impl Bus, val: u16) {
        self.push_u8(bus, (val >> 8) as u8);
        self.push_u8(bus, val as u8);
    }

    #[inline(always)]
    pub(crate) fn pull_u8(&mut self, bus: &mut impl Bus) -> u8 {
        self.s = self.s.wrapping_add(1);
        let sp = u32::from(self.s);
        self.read_mem(bus, sp)
    }

    #[inline(always)]
    pub(crate) fn pull_u16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.pull_u8(bus);
        let hi = self.pull_u8(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn push_m(&mut self, bus: &mut impl Bus, val: u16) {
        if self.flag_m() {
            self.push_u8(bus, val as u8);
        } else {
            self.push_u16(bus, val);
        }
    }

    #[inline(always)]
    fn pull_m(&mut self, bus: &mut impl Bus) -> u16 {
        if self.flag_m() { u16::from(self.pull_u8(bus)) } else { self.pull_u16(bus) }
    }

    #[inline(always)]
    fn push_x(&mut self, bus: &mut impl Bus, val: u16) {
        if self.flag_x() {
            self.push_u8(bus, val as u8);
        } else {
            self.push_u16(bus, val);
        }
    }

    #[inline(always)]
    fn pull_x(&mut self, bus: &mut impl Bus) -> u16 {
        if self.flag_x() { u16::from(self.pull_u8(bus)) } else { self.pull_u16(bus) }
    }

    // ---- Effective Address Computations ----

    #[inline(always)]
    fn ea_dp(&mut self, bus: &mut impl Bus) -> u32 {
        let off = u16::from(self.fetch_u8(bus));
        u32::from(self.dpr.wrapping_add(off))
    }

    #[inline(always)]
    fn ea_dp_x(&mut self, bus: &mut impl Bus) -> u32 {
        let off = u16::from(self.fetch_u8(bus));
        u32::from(self.dpr.wrapping_add(off).wrapping_add(self.x_val()))
    }

    #[inline(always)]
    fn ea_dp_y(&mut self, bus: &mut impl Bus) -> u32 {
        let off = u16::from(self.fetch_u8(bus));
        u32::from(self.dpr.wrapping_add(off).wrapping_add(self.y_val()))
    }

    #[inline(always)]
    fn ea_dp_ind(&mut self, bus: &mut impl Bus) -> u32 {
        let dp = self.ea_dp(bus) as u16;
        let ptr = self.read_u16_bank0(bus, dp);
        (u32::from(self.dt) << 16) | u32::from(ptr)
    }

    #[inline(always)]
    fn ea_dp_ind_x(&mut self, bus: &mut impl Bus) -> u32 {
        let dp = self.ea_dp_x(bus) as u16;
        let ptr = self.read_u16_bank0(bus, dp);
        (u32::from(self.dt) << 16) | u32::from(ptr)
    }

    #[inline(always)]
    fn ea_dp_ind_y(&mut self, bus: &mut impl Bus) -> u32 {
        let dp = self.ea_dp(bus) as u16;
        let ptr = self.read_u16_bank0(bus, dp);
        let base = (u32::from(self.dt) << 16) | u32::from(ptr);
        base.wrapping_add(u32::from(self.y_val())) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn ea_dp_ind_long(&mut self, bus: &mut impl Bus) -> u32 {
        let dp = self.ea_dp(bus) as u16;
        self.read_u24_bank0(bus, dp)
    }

    #[inline(always)]
    fn ea_dp_ind_long_y(&mut self, bus: &mut impl Bus) -> u32 {
        let base = self.ea_dp_ind_long(bus);
        base.wrapping_add(u32::from(self.y_val())) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn ea_sr_s(&mut self, bus: &mut impl Bus) -> u32 {
        let off = u16::from(self.fetch_u8(bus));
        u32::from(self.s.wrapping_add(off))
    }

    #[inline(always)]
    fn ea_sr_s_ind_y(&mut self, bus: &mut impl Bus) -> u32 {
        let sr = self.ea_sr_s(bus) as u16;
        let ptr = self.read_u16_bank0(bus, sr);
        let base = (u32::from(self.dt) << 16) | u32::from(ptr);
        base.wrapping_add(u32::from(self.y_val())) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn ea_abs(&mut self, bus: &mut impl Bus) -> u32 {
        let addr = self.fetch_u16(bus);
        (u32::from(self.dt) << 16) | u32::from(addr)
    }

    #[inline(always)]
    fn ea_abs_x(&mut self, bus: &mut impl Bus) -> u32 {
        let base = self.ea_abs(bus);
        base.wrapping_add(u32::from(self.x_val())) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn ea_abs_y(&mut self, bus: &mut impl Bus) -> u32 {
        let base = self.ea_abs(bus);
        base.wrapping_add(u32::from(self.y_val())) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn ea_long(&mut self, bus: &mut impl Bus) -> u32 {
        self.fetch_u24(bus)
    }

    #[inline(always)]
    fn ea_long_x(&mut self, bus: &mut impl Bus) -> u32 {
        self.fetch_u24(bus).wrapping_add(u32::from(self.x_val())) & 0x00FF_FFFF
    }

    /// Reads an operand according to `mode` and returns `(value, base_cycles)`.
    fn read_operand(&mut self, bus: &mut impl Bus, mode: AddrMode) -> (u16, u32) {
        let extra = u32::from(!self.flag_m());
        match mode {
            AddrMode::Imm => (self.fetch_m(bus), 2 + extra),
            AddrMode::Dp => {
                let ea = self.ea_dp(bus);
                (self.read_m(bus, ea), 3 + extra)
            }
            AddrMode::DpX => {
                let ea = self.ea_dp_x(bus);
                (self.read_m(bus, ea), 4 + extra)
            }
            AddrMode::DpInd => {
                let ea = self.ea_dp_ind(bus);
                (self.read_m(bus, ea), 5 + extra)
            }
            AddrMode::DpIndX => {
                let ea = self.ea_dp_ind_x(bus);
                (self.read_m(bus, ea), 6 + extra)
            }
            AddrMode::DpIndY => {
                let ea = self.ea_dp_ind_y(bus);
                (self.read_m(bus, ea), 5 + extra)
            }
            AddrMode::DpIndLong => {
                let ea = self.ea_dp_ind_long(bus);
                (self.read_m(bus, ea), 6 + extra)
            }
            AddrMode::DpIndLongY => {
                let ea = self.ea_dp_ind_long_y(bus);
                (self.read_m(bus, ea), 6 + extra)
            }
            AddrMode::SrS => {
                let ea = self.ea_sr_s(bus);
                (self.read_m(bus, ea), 4 + extra)
            }
            AddrMode::SrSIndY => {
                let ea = self.ea_sr_s_ind_y(bus);
                (self.read_m(bus, ea), 7 + extra)
            }
            AddrMode::Abs => {
                let ea = self.ea_abs(bus);
                (self.read_m(bus, ea), 4 + extra)
            }
            AddrMode::AbsX => {
                let ea = self.ea_abs_x(bus);
                (self.read_m(bus, ea), 4 + extra)
            }
            AddrMode::AbsY => {
                let ea = self.ea_abs_y(bus);
                (self.read_m(bus, ea), 4 + extra)
            }
            AddrMode::Long => {
                let ea = self.ea_long(bus);
                (self.read_m(bus, ea), 5 + extra)
            }
            AddrMode::LongX => {
                let ea = self.ea_long_x(bus);
                (self.read_m(bus, ea), 5 + extra)
            }
        }
    }

    /// Computes effective address for a store mode (`STA`/`STB`) and returns `(ea, cycles)`.
    fn store_ea(&mut self, bus: &mut impl Bus, mode: AddrMode) -> (u32, u32) {
        let extra = u32::from(!self.flag_m());
        match mode {
            AddrMode::Dp => (self.ea_dp(bus), 3 + extra),
            AddrMode::DpX => (self.ea_dp_x(bus), 4 + extra),
            AddrMode::DpInd => (self.ea_dp_ind(bus), 5 + extra),
            AddrMode::DpIndX => (self.ea_dp_ind_x(bus), 6 + extra),
            AddrMode::DpIndY => (self.ea_dp_ind_y(bus), 6 + extra),
            AddrMode::DpIndLong => (self.ea_dp_ind_long(bus), 6 + extra),
            AddrMode::DpIndLongY => (self.ea_dp_ind_long_y(bus), 6 + extra),
            AddrMode::SrS => (self.ea_sr_s(bus), 4 + extra),
            AddrMode::SrSIndY => (self.ea_sr_s_ind_y(bus), 7 + extra),
            AddrMode::Abs => (self.ea_abs(bus), 4 + extra),
            AddrMode::AbsX => (self.ea_abs_x(bus), 5 + extra),
            AddrMode::AbsY => (self.ea_abs_y(bus), 5 + extra),
            AddrMode::Long => (self.ea_long(bus), 5 + extra),
            AddrMode::LongX => (self.ea_long_x(bus), 5 + extra),
            AddrMode::Imm => unreachable!(),
        }
    }

    /// Maps the low 5 bits of a 65816/7700 ALU opcode to its [`AddrMode`].
    #[inline]
    fn decode_alu_mode(low5: u8) -> Option<AddrMode> {
        match low5 {
            0x01 => Some(AddrMode::DpIndX),
            0x03 => Some(AddrMode::SrS),
            0x05 => Some(AddrMode::Dp),
            0x07 => Some(AddrMode::DpIndLong),
            0x09 => Some(AddrMode::Imm),
            0x0D => Some(AddrMode::Abs),
            0x0F => Some(AddrMode::Long),
            0x11 => Some(AddrMode::DpIndY),
            0x12 => Some(AddrMode::DpInd),
            0x13 => Some(AddrMode::SrSIndY),
            0x15 => Some(AddrMode::DpX),
            0x17 => Some(AddrMode::DpIndLongY),
            0x19 => Some(AddrMode::AbsY),
            0x1D => Some(AddrMode::AbsX),
            0x1F => Some(AddrMode::LongX),
            _ => None,
        }
    }

    // ---- ALU Operations ----

    fn op_ora(&mut self, acc: Acc, val: u16) {
        let res = self.get_acc(acc) | val;
        self.set_acc_m(acc, res);
        self.set_nz(res, self.flag_m());
    }

    fn op_and(&mut self, acc: Acc, val: u16) {
        let res = self.get_acc(acc) & val;
        self.set_acc_m(acc, res);
        self.set_nz(res, self.flag_m());
    }

    fn op_eor(&mut self, acc: Acc, val: u16) {
        let res = self.get_acc(acc) ^ val;
        self.set_acc_m(acc, res);
        self.set_nz(res, self.flag_m());
    }

    fn op_adc(&mut self, acc: Acc, val: u16) {
        let carry_in = u32::from((self.p & flag::C) != 0);
        let decimal = (self.p & flag::D) != 0;
        if self.flag_m() {
            let a = u32::from(self.get_acc(acc) as u8);
            let b = u32::from(val as u8);
            let (res, carry_out, overflow) = if decimal {
                let mut lo = (a & 0x0F) + (b & 0x0F) + carry_in;
                if lo > 9 {
                    lo += 6;
                }
                let mut sum =
                    (a & 0xF0) + (b & 0xF0) + (if lo > 0x0F { 0x10 } else { 0 }) + (lo & 0x0F);
                let ov = ((!(a ^ b)) & (a ^ sum) & 0x80) != 0;
                if sum > 0x9F {
                    sum += 0x60;
                }
                (sum & 0xFF, sum > 0xFF, ov)
            } else {
                let sum = a + b + carry_in;
                let ov = ((!(a ^ b)) & (a ^ sum) & 0x80) != 0;
                (sum & 0xFF, sum > 0xFF, ov)
            };
            self.set_acc_m(acc, res as u16);
            self.p &= !(flag::C | flag::V);
            if carry_out {
                self.p |= flag::C;
            }
            if overflow {
                self.p |= flag::V;
            }
            self.set_nz(res as u16, true);
        } else {
            let a = u32::from(self.get_acc(acc));
            let b = u32::from(val);
            let (res, carry_out, overflow) = if decimal {
                let mut c = carry_in;
                let mut out = 0u32;
                let mut ov = false;
                for nib in 0..4 {
                    let shift = nib * 4;
                    let da = (a >> shift) & 0x0F;
                    let db = (b >> shift) & 0x0F;
                    let mut s = da + db + c;
                    if nib == 3 {
                        let tmp = (a & 0xF000) + (b & 0xF000) + (c << 12);
                        ov = ((!(a ^ b)) & (a ^ tmp) & 0x8000) != 0;
                    }
                    if s > 9 {
                        s += 6;
                    }
                    c = u32::from(s > 0x0F);
                    out |= (s & 0x0F) << shift;
                }
                (out, c != 0, ov)
            } else {
                let sum = a + b + carry_in;
                let ov = ((!(a ^ b)) & (a ^ sum) & 0x8000) != 0;
                (sum & 0xFFFF, sum > 0xFFFF, ov)
            };
            self.set_acc_m(acc, res as u16);
            self.p &= !(flag::C | flag::V);
            if carry_out {
                self.p |= flag::C;
            }
            if overflow {
                self.p |= flag::V;
            }
            self.set_nz(res as u16, false);
        }
    }

    fn op_sbc(&mut self, acc: Acc, val: u16) {
        let carry_in = u32::from((self.p & flag::C) != 0);
        let decimal = (self.p & flag::D) != 0;
        if self.flag_m() {
            let a = u32::from(self.get_acc(acc) as u8);
            let b = u32::from(val as u8);
            let inv_b = b ^ 0xFF;
            let bin = a + inv_b + carry_in;
            let overflow = ((!(a ^ inv_b)) & (a ^ bin) & 0x80) != 0;
            let (res, carry_out) = if decimal {
                let mut lo = (a & 0x0F).wrapping_sub(b & 0x0F).wrapping_sub(1 - carry_in);
                let mut borrow = 0u32;
                if (lo as i32) < 0 {
                    lo = lo.wrapping_sub(6) & 0x0F;
                    borrow = 1;
                }
                let mut hi = (a >> 4).wrapping_sub(b >> 4).wrapping_sub(borrow);
                let cout = (hi as i32) >= 0;
                if !cout {
                    hi = hi.wrapping_sub(6) & 0x0F;
                }
                (((hi & 0x0F) << 4) | (lo & 0x0F), cout)
            } else {
                (bin & 0xFF, bin > 0xFF)
            };
            self.set_acc_m(acc, res as u16);
            self.p &= !(flag::C | flag::V);
            if carry_out {
                self.p |= flag::C;
            }
            if overflow {
                self.p |= flag::V;
            }
            self.set_nz(res as u16, true);
        } else {
            let a = u32::from(self.get_acc(acc));
            let b = u32::from(val);
            let inv_b = b ^ 0xFFFF;
            let bin = a + inv_b + carry_in;
            let overflow = ((!(a ^ inv_b)) & (a ^ bin) & 0x8000) != 0;
            let (res, carry_out) = if decimal {
                let mut borrow = 1 - carry_in;
                let mut out = 0u32;
                for nib in 0..4 {
                    let shift = nib * 4;
                    let da = (a >> shift) & 0x0F;
                    let db = (b >> shift) & 0x0F;
                    let mut diff = (da as i32) - (db as i32) - (borrow as i32);
                    if diff < 0 {
                        diff += 10;
                        borrow = 1;
                    } else {
                        borrow = 0;
                    }
                    out |= ((diff as u32) & 0x0F) << shift;
                }
                (out, borrow == 0)
            } else {
                (bin & 0xFFFF, bin > 0xFFFF)
            };
            self.set_acc_m(acc, res as u16);
            self.p &= !(flag::C | flag::V);
            if carry_out {
                self.p |= flag::C;
            }
            if overflow {
                self.p |= flag::V;
            }
            self.set_nz(res as u16, false);
        }
    }

    fn op_cmp(&mut self, lhs: u16, rhs: u16, is8: bool) {
        self.p &= !flag::C;
        if is8 {
            let a = lhs as u8;
            let b = rhs as u8;
            if a >= b {
                self.p |= flag::C;
            }
            self.set_nz(u16::from(a.wrapping_sub(b)), true);
        } else {
            if lhs >= rhs {
                self.p |= flag::C;
            }
            self.set_nz(lhs.wrapping_sub(rhs), false);
        }
    }

    fn op_asl_val(&mut self, val: u16) -> u16 {
        let is8 = self.flag_m();
        self.p &= !flag::C;
        let res = if is8 {
            if (val & 0x80) != 0 {
                self.p |= flag::C;
            }
            (val << 1) & 0x00FF
        } else {
            if (val & 0x8000) != 0 {
                self.p |= flag::C;
            }
            val << 1
        };
        self.set_nz(res, is8);
        res
    }

    fn op_lsr_val(&mut self, val: u16) -> u16 {
        let is8 = self.flag_m();
        self.p &= !flag::C;
        if (val & 1) != 0 {
            self.p |= flag::C;
        }
        let res = if is8 { (val & 0x00FF) >> 1 } else { val >> 1 };
        self.set_nz(res, is8);
        res
    }

    fn op_rol_val(&mut self, val: u16) -> u16 {
        let is8 = self.flag_m();
        let cin = u16::from((self.p & flag::C) != 0);
        self.p &= !flag::C;
        let res = if is8 {
            if (val & 0x80) != 0 {
                self.p |= flag::C;
            }
            ((val << 1) | cin) & 0x00FF
        } else {
            if (val & 0x8000) != 0 {
                self.p |= flag::C;
            }
            (val << 1) | cin
        };
        self.set_nz(res, is8);
        res
    }

    fn op_ror_val(&mut self, val: u16) -> u16 {
        let is8 = self.flag_m();
        let cin = (self.p & flag::C) != 0;
        self.p &= !flag::C;
        if (val & 1) != 0 {
            self.p |= flag::C;
        }
        let res = if is8 {
            ((val & 0x00FF) >> 1) | if cin { 0x80 } else { 0 }
        } else {
            (val >> 1) | if cin { 0x8000 } else { 0 }
        };
        self.set_nz(res, is8);
        res
    }

    fn op_rla(&mut self, acc: Acc, count: u8) {
        let shift = u32::from(count & 0x0F);
        let is8 = self.flag_m();
        let res = if is8 {
            let v = self.get_acc(acc) as u8;
            u16::from(v.rotate_left(shift & 7))
        } else {
            self.get_acc(acc).rotate_left(shift)
        };
        self.set_acc_m(acc, res);
        self.set_nz(res, is8);
    }

    // ---- Hardware Multiply / Divide ----

    fn op_mpy(&mut self, operand: u16, signed: bool) {
        self.p &= !flag::C;
        if self.flag_m() {
            // M=1 (8-bit mode): 8-bit AL * 8-bit operand -> 16-bit product in B_lo (high) : A_lo (low).
            let prod: u16 = if signed {
                (i16::from(self.a as i8) * i16::from(operand as i8)) as u16
            } else {
                u16::from(self.a as u8) * u16::from(operand as u8)
            };
            self.a = (self.a & 0xFF00) | (prod & 0x00FF);
            self.b = (self.b & 0xFF00) | ((prod >> 8) & 0x00FF);
            self.set_nz(prod, false);
        } else {
            let prod: u32 = if signed {
                (i32::from(self.a as i16) * i32::from(operand as i16)) as u32
            } else {
                u32::from(self.a) * u32::from(operand)
            };
            self.a = (prod & 0xFFFF) as u16;
            self.b = (prod >> 16) as u16;
            self.p &= !(flag::N | flag::Z);
            if prod == 0 {
                self.p |= flag::Z;
            }
            if (prod & 0x8000_0000) != 0 {
                self.p |= flag::N;
            }
        }
    }

    fn op_div(&mut self, bus: &mut impl Bus, operand: u16, signed: bool) -> u32 {
        if self.flag_m() {
            let den = operand as u8;
            if den == 0 {
                return self.take_exception_vector(bus, vector::ZERO_DIV);
            }
            // M=1 (8-bit mode): 16-bit dividend is (B_lo << 8) | A_lo -> Q in A_lo, R in B_lo.
            let num_u16 = ((self.b & 0x00FF) << 8) | (self.a & 0x00FF);
            if signed {
                let num = i32::from(num_u16 as i16);
                let d = i32::from(den as i8);
                let q = num / d;
                let r = num % d;
                self.a = (self.a & 0xFF00) | (q as u16 & 0x00FF);
                self.b = (self.b & 0xFF00) | (r as u16 & 0x00FF);
                self.p &= !flag::V;
                if q < i32::from(i8::MIN) || q > i32::from(i8::MAX) {
                    self.p |= flag::V;
                }
                self.set_nz(self.a, true);
            } else {
                let num = u32::from(num_u16);
                let d = u32::from(den);
                let q = num / d;
                let r = num % d;
                self.a = (self.a & 0xFF00) | (q as u16 & 0x00FF);
                self.b = (self.b & 0xFF00) | (r as u16 & 0x00FF);
                self.p &= !flag::V;
                if q > 0xFF {
                    self.p |= flag::V;
                }
                self.set_nz(self.a, true);
            }
            18
        } else {
            if operand == 0 {
                return self.take_exception_vector(bus, vector::ZERO_DIV);
            }
            let num_u32 = (u32::from(self.b) << 16) | u32::from(self.a);
            if signed {
                let num = num_u32 as i32;
                let d = i32::from(operand as i16);
                if num == i32::MIN && d == -1 {
                    self.a = 0;
                    self.b = 0;
                    self.p |= flag::V;
                    self.set_nz(0, false);
                } else {
                    let q = num / d;
                    let r = num % d;
                    self.a = q as u16;
                    self.b = r as u16;
                    self.p &= !flag::V;
                    if q < i32::from(i16::MIN) || q > i32::from(i16::MAX) {
                        self.p |= flag::V;
                    }
                    self.set_nz(self.a, false);
                }
            } else {
                let d = u32::from(operand);
                let q = num_u32 / d;
                let r = num_u32 % d;
                self.a = q as u16;
                self.b = r as u16;
                self.p &= !flag::V;
                if q > 0xFFFF {
                    self.p |= flag::V;
                }
                self.set_nz(self.a, false);
            }
            24
        }
    }

    // ---- Bit Operations (SEB / CLB / BBS / BBC) ----

    fn op_seb(&mut self, bus: &mut impl Bus, ea: u32) -> u32 {
        let mask = self.fetch_m(bus);
        let val = self.read_m(bus, ea) | mask;
        self.write_m(bus, ea, val);
        if self.flag_m() { 5 } else { 7 }
    }

    fn op_clb(&mut self, bus: &mut impl Bus, ea: u32) -> u32 {
        let mask = self.fetch_m(bus);
        let val = self.read_m(bus, ea) & !mask;
        self.write_m(bus, ea, val);
        if self.flag_m() { 5 } else { 7 }
    }

    fn op_bbs(&mut self, bus: &mut impl Bus, ea: u32) -> u32 {
        let mask = self.fetch_m(bus);
        let rel = self.fetch_u8(bus) as i8;
        let val = self.read_m(bus, ea);
        if (val & mask) == mask {
            self.pc = self.pc.wrapping_add(rel as i16 as u16);
            if self.flag_m() { 7 } else { 9 }
        } else if self.flag_m() {
            5
        } else {
            7
        }
    }

    fn op_bbc(&mut self, bus: &mut impl Bus, ea: u32) -> u32 {
        let mask = self.fetch_m(bus);
        let rel = self.fetch_u8(bus) as i8;
        let val = self.read_m(bus, ea);
        if (val & mask) == 0 {
            self.pc = self.pc.wrapping_add(rel as i16 as u16);
            if self.flag_m() { 7 } else { 9 }
        } else if self.flag_m() {
            5
        } else {
            7
        }
    }

    fn op_branch(&mut self, bus: &mut impl Bus, cond: bool) -> u32 {
        let rel = self.fetch_u8(bus) as i8;
        if cond {
            self.pc = self.pc.wrapping_add(rel as i16 as u16);
            3
        } else {
            2
        }
    }

    // ---- Interrupt / Exception Entry ----

    /// Pushes the 5-byte Mitsubishi 7700 interrupt stack frame (`PG`, `PCH`, `PCL`, `PSH`, `PSL`),
    /// sets `I = 1`, clears `D`, sets `PG = 0`, and loads `PC` from `vector_addr` in Bank 0.
    pub(crate) fn take_exception_vector(&mut self, bus: &mut impl Bus, vector_addr: u16) -> u32 {
        self.waiting = false;
        self.push_u8(bus, self.pg);
        self.push_u16(bus, self.pc);
        self.push_u8(bus, self.ipl & 0x07);
        self.push_u8(bus, self.p);
        self.p |= flag::I;
        self.p &= !flag::D;
        self.pg = 0;
        self.pc = self.read_u16_bank0(bus, vector_addr);
        8
    }

    /// Checks for and dispatches the highest-priority pending maskable interrupt if `I == 0`
    /// and a request has `ILVL > self.ipl`. Returns `Some(cycles)` if taken.
    #[inline(always)]
    pub(crate) fn service_pending_irq(&mut self, bus: &mut impl Bus) -> Option<u32> {
        if self.sfr.pending_irq_mask == 0 || (self.p & flag::I) != 0 {
            return None;
        }
        let (icr_idx, ilvl) = self.sfr.highest_pending_irq(self.ipl)?;
        // Clear pending IR flag in the selected ICR.
        self.sfr.clear_irq_idx(icr_idx);
        let vec = crate::sfr::icr_index_to_vector(icr_idx);
        let cycles = self.take_exception_vector(bus, vec);
        self.ipl = ilvl;
        Some(cycles)
    }

    // ---- Main Instruction Step ----

    /// Fetches and executes one instruction (including any `0x42` / `0x89` prefixes) and returns
    /// the cycle count consumed.
    pub(crate) fn execute_one(&mut self, bus: &mut impl Bus) -> u32 {
        let op = self.fetch_u8(bus);
        match op {
            0x42 => {
                let op2 = self.fetch_u8(bus);
                if op2 == 0x89 {
                    let op3 = self.fetch_u8(bus);
                    self.execute_prefix_89(bus, op3, true) + 2
                } else {
                    self.execute_prefix_42(bus, op2) + 1
                }
            }
            0x89 => {
                let op2 = self.fetch_u8(bus);
                self.execute_prefix_89(bus, op2, false) + 1
            }
            _ => self.execute_base(bus, op, Acc::A),
        }
    }

    /// Executes an instruction prefixed with `0x42` (Accumulator `B` selection + `XAB`).
    fn execute_prefix_42(&mut self, bus: &mut impl Bus, op: u8) -> u32 {
        match op {
            0x28 => {
                // XAB: Exchange A and B.
                core::mem::swap(&mut self.a, &mut self.b);
                self.set_nz(self.a, self.flag_m());
                4
            }
            _ => self.execute_base(bus, op, Acc::B),
        }
    }

    /// Executes an instruction prefixed with `0x89` (or `0x42 0x89` when `b_prefix == true`).
    fn execute_prefix_89(&mut self, bus: &mut impl Bus, op: u8, b_prefix: bool) -> u32 {
        let acc = if b_prefix { Acc::B } else { Acc::A };
        let group = op >> 5;
        let low5 = op & 0x1F;

        // MPY (group 0: 0x01..0x1F) / MPYS (group 2: 0x41..0x5F, or b_prefix + group 0)
        // DIV (group 1: 0x21..0x3F) / DIVS (group 3: 0x61..0x7F, or b_prefix + group 1)
        if let Some(mode) = Self::decode_alu_mode(low5) {
            match (group, b_prefix) {
                (0, false) => {
                    let (val, base) = self.read_operand(bus, mode);
                    self.op_mpy(val, false);
                    return base + if self.flag_m() { 10 } else { 16 };
                }
                (0, true) | (2, _) => {
                    // Note: 0x89 0x49 is RLA #imm (1 byte when M=1, 2 bytes when M=0).
                    if op == 0x49 {
                        let count = self.fetch_m(bus) as u8;
                        self.op_rla(acc, count);
                        return 4;
                    }
                    let (val, base) = self.read_operand(bus, mode);
                    self.op_mpy(val, true);
                    return base + if self.flag_m() { 12 } else { 18 };
                }
                (1, false) => {
                    let (val, base) = self.read_operand(bus, mode);
                    return base + self.op_div(bus, val, false);
                }
                (1, true) | (3, _) => {
                    let (val, base) = self.read_operand(bus, mode);
                    return base + self.op_div(bus, val, true);
                }
                _ => {}
            }
        }

        match op {
            // EXTS: sign-extend low 8 bits of A (or B) to 16 bits.
            0x08 => {
                let v = (self.get_acc(acc) as i8) as i16 as u16;
                self.set_acc16(acc, v);
                self.set_nz(v, false);
                3
            }
            // EXTZ: zero-extend low 8 bits of A (or B) to 16 bits.
            0x18 => {
                let v = self.get_acc(acc) & 0x00FF;
                self.set_acc16(acc, v);
                self.set_nz(v, false);
                3
            }
            // XAB: exchange A and B.
            0x28 => {
                core::mem::swap(&mut self.a, &mut self.b);
                self.set_nz(self.a, self.flag_m());
                4
            }
            // PHB / PLB / LDB #imm aliases under 0x89.
            0x48 => {
                self.push_m(bus, self.b);
                if self.flag_m() { 3 } else { 4 }
            }
            0x68 => {
                let v = self.pull_m(bus);
                self.set_acc_m(Acc::B, v);
                self.set_nz(v, self.flag_m());
                if self.flag_m() { 4 } else { 5 }
            }
            0xA9 => {
                let v = self.fetch_m(bus);
                self.set_acc_m(Acc::B, v);
                self.set_nz(v, self.flag_m());
                if self.flag_m() { 2 } else { 3 }
            }
            // LDT #imm8: Load Data Bank Register DT.
            0xC2 => {
                self.dt = self.fetch_u8(bus);
                3
            }
            // Bit operations reachable under 0x89 as well.
            0x04 => {
                let ea = self.ea_dp(bus);
                self.op_seb(bus, ea)
            }
            0x0C => {
                let ea = self.ea_abs(bus);
                self.op_seb(bus, ea) + 1
            }
            0x14 => {
                let ea = self.ea_dp(bus);
                self.op_clb(bus, ea)
            }
            0x1C => {
                let ea = self.ea_abs(bus);
                self.op_clb(bus, ea) + 1
            }
            0x24 => {
                let ea = self.ea_dp(bus);
                self.op_bbs(bus, ea)
            }
            0x2C => {
                let ea = self.ea_abs(bus);
                self.op_bbs(bus, ea) + 1
            }
            0x34 => {
                let ea = self.ea_dp(bus);
                self.op_bbc(bus, ea)
            }
            0x3C => {
                let ea = self.ea_abs(bus);
                self.op_bbc(bus, ea) + 1
            }
            // CLM / SEM aliases under 0x89.
            0xD8 => {
                self.p &= !flag::M;
                2
            }
            0xF8 => {
                self.p |= flag::M;
                2
            }
            _ => 2,
        }
    }

    /// Executes the primary 256-entry Mitsubishi 7700 opcode table targeting accumulator `acc`.
    fn execute_base(&mut self, bus: &mut impl Bus, op: u8, acc: Acc) -> u32 {
        // Fast decode for the 8 regular ALU/Load/Store groups (ORA/AND/EOR/ADC/STA/LDA/CMP/SBC).
        let group = op >> 5;
        let low5 = op & 0x1F;
        if let Some(mode) = Self::decode_alu_mode(low5) {
            if group == 4 {
                // STA / STB (0x89 is handled as prefix before reaching here).
                if mode != AddrMode::Imm {
                    let (ea, cyc) = self.store_ea(bus, mode);
                    let val = self.get_acc(acc);
                    self.write_m(bus, ea, val);
                    return cyc;
                }
            } else {
                let (val, cyc) = self.read_operand(bus, mode);
                match group {
                    0 => self.op_ora(acc, val),
                    1 => self.op_and(acc, val),
                    2 => self.op_eor(acc, val),
                    3 => self.op_adc(acc, val),
                    5 => {
                        self.set_acc_m(acc, val);
                        self.set_nz(val, self.flag_m());
                    }
                    6 => self.op_cmp(self.get_acc(acc), val, self.flag_m()),
                    7 => self.op_sbc(acc, val),
                    _ => unreachable!(),
                }
                return cyc;
            }
        }

        let extra_m = u32::from(!self.flag_m());
        let extra_x = u32::from(!self.flag_x());

        match op {
            // ---- BRK / RLA / NOP ----
            0x00 => {
                let _sig = self.fetch_u8(bus);
                self.take_exception_vector(bus, vector::BRK)
            }
            0x02 => {
                let count = self.fetch_u8(bus);
                self.op_rla(acc, count);
                4
            }
            0xEA => 2, // NOP

            // ---- Bit Manipulation (SEB / CLB / BBS / BBC) ----
            0x04 => {
                let ea = self.ea_dp(bus);
                self.op_seb(bus, ea)
            }
            0x0C => {
                let ea = self.ea_abs(bus);
                self.op_seb(bus, ea) + 1
            }
            0x14 => {
                let ea = self.ea_dp(bus);
                self.op_clb(bus, ea)
            }
            0x1C => {
                let ea = self.ea_abs(bus);
                self.op_clb(bus, ea) + 1
            }
            0x24 => {
                let ea = self.ea_dp(bus);
                self.op_bbs(bus, ea)
            }
            0x2C => {
                let ea = self.ea_abs(bus);
                self.op_bbs(bus, ea) + 1
            }
            0x34 => {
                let ea = self.ea_dp(bus);
                self.op_bbc(bus, ea)
            }
            0x3C => {
                let ea = self.ea_abs(bus);
                self.op_bbc(bus, ea) + 1
            }

            // ---- LDM (Load Immediate directly to Memory) ----
            0x64 => {
                let ea = self.ea_dp(bus);
                let val = self.fetch_m(bus);
                self.write_m(bus, ea, val);
                4 + extra_m
            }
            0x74 => {
                let ea = self.ea_dp_x(bus);
                let val = self.fetch_m(bus);
                self.write_m(bus, ea, val);
                5 + extra_m
            }
            0x9C => {
                let ea = self.ea_abs(bus);
                let val = self.fetch_m(bus);
                self.write_m(bus, ea, val);
                5 + extra_m
            }
            0x9E => {
                let ea = self.ea_abs_x(bus);
                let val = self.fetch_m(bus);
                self.write_m(bus, ea, val);
                6 + extra_m
            }

            // ---- Shifts / Rotates / INC / DEC ----
            0x0A => {
                let v = self.op_asl_val(self.get_acc(acc));
                self.set_acc_m(acc, v);
                2
            }
            0x06 => {
                let ea = self.ea_dp(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_asl_val(v);
                self.write_m(bus, ea, r);
                5 + extra_m * 2
            }
            0x16 => {
                let ea = self.ea_dp_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_asl_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x0E => {
                let ea = self.ea_abs(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_asl_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x1E => {
                let ea = self.ea_abs_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_asl_val(v);
                self.write_m(bus, ea, r);
                7 + extra_m * 2
            }

            0x2A => {
                let v = self.op_rol_val(self.get_acc(acc));
                self.set_acc_m(acc, v);
                2
            }
            0x26 => {
                let ea = self.ea_dp(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_rol_val(v);
                self.write_m(bus, ea, r);
                5 + extra_m * 2
            }
            0x36 => {
                let ea = self.ea_dp_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_rol_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x2E => {
                let ea = self.ea_abs(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_rol_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x3E => {
                let ea = self.ea_abs_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_rol_val(v);
                self.write_m(bus, ea, r);
                7 + extra_m * 2
            }

            0x4A => {
                let v = self.op_lsr_val(self.get_acc(acc));
                self.set_acc_m(acc, v);
                2
            }
            0x46 => {
                let ea = self.ea_dp(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_lsr_val(v);
                self.write_m(bus, ea, r);
                5 + extra_m * 2
            }
            0x56 => {
                let ea = self.ea_dp_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_lsr_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x4E => {
                let ea = self.ea_abs(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_lsr_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x5E => {
                let ea = self.ea_abs_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_lsr_val(v);
                self.write_m(bus, ea, r);
                7 + extra_m * 2
            }

            0x6A => {
                let v = self.op_ror_val(self.get_acc(acc));
                self.set_acc_m(acc, v);
                2
            }
            0x66 => {
                let ea = self.ea_dp(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_ror_val(v);
                self.write_m(bus, ea, r);
                5 + extra_m * 2
            }
            0x76 => {
                let ea = self.ea_dp_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_ror_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x6E => {
                let ea = self.ea_abs(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_ror_val(v);
                self.write_m(bus, ea, r);
                6 + extra_m * 2
            }
            0x7E => {
                let ea = self.ea_abs_x(bus);
                let v = self.read_m(bus, ea);
                let r = self.op_ror_val(v);
                self.write_m(bus, ea, r);
                7 + extra_m * 2
            }

            0x1A => {
                // DEC A / DEC B (Mitsubishi 7700 swaps 0x1A/0x3A relative to 65C02/65816).
                let r = self.get_acc(acc).wrapping_sub(1);
                self.set_acc_m(acc, r);
                self.set_nz(r, self.flag_m());
                2
            }
            0x3A => {
                // INC A / INC B (Mitsubishi 7700 swaps 0x1A/0x3A relative to 65C02/65816).
                let r = self.get_acc(acc).wrapping_add(1);
                self.set_acc_m(acc, r);
                self.set_nz(r, self.flag_m());
                2
            }
            0xC6 => {
                let ea = self.ea_dp(bus);
                let r = self.read_m(bus, ea).wrapping_sub(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                5 + extra_m * 2
            }
            0xD6 => {
                let ea = self.ea_dp_x(bus);
                let r = self.read_m(bus, ea).wrapping_sub(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                6 + extra_m * 2
            }
            0xCE => {
                let ea = self.ea_abs(bus);
                let r = self.read_m(bus, ea).wrapping_sub(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                6 + extra_m * 2
            }
            0xDE => {
                let ea = self.ea_abs_x(bus);
                let r = self.read_m(bus, ea).wrapping_sub(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                7 + extra_m * 2
            }
            0xE6 => {
                let ea = self.ea_dp(bus);
                let r = self.read_m(bus, ea).wrapping_add(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                5 + extra_m * 2
            }
            0xF6 => {
                let ea = self.ea_dp_x(bus);
                let r = self.read_m(bus, ea).wrapping_add(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                6 + extra_m * 2
            }
            0xEE => {
                let ea = self.ea_abs(bus);
                let r = self.read_m(bus, ea).wrapping_add(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                6 + extra_m * 2
            }
            0xFE => {
                let ea = self.ea_abs_x(bus);
                let r = self.read_m(bus, ea).wrapping_add(1);
                self.write_m(bus, ea, r);
                self.set_nz(r, self.flag_m());
                7 + extra_m * 2
            }

            // ---- Index Loads / Stores / Compares / Inc / Dec ----
            0xA2 => {
                let v = self.fetch_x(bus);
                self.set_x_m(v);
                self.set_nz(v, self.flag_x());
                2 + extra_x
            }
            0xA6 => {
                let ea = self.ea_dp(bus);
                let v = self.read_x(bus, ea);
                self.set_x_m(v);
                self.set_nz(v, self.flag_x());
                3 + extra_x
            }
            0xB6 => {
                let ea = self.ea_dp_y(bus);
                let v = self.read_x(bus, ea);
                self.set_x_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }
            0xAE => {
                let ea = self.ea_abs(bus);
                let v = self.read_x(bus, ea);
                self.set_x_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }
            0xBE => {
                let ea = self.ea_abs_y(bus);
                let v = self.read_x(bus, ea);
                self.set_x_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }

            0xA0 => {
                let v = self.fetch_x(bus);
                self.set_y_m(v);
                self.set_nz(v, self.flag_x());
                2 + extra_x
            }
            0xA4 => {
                let ea = self.ea_dp(bus);
                let v = self.read_x(bus, ea);
                self.set_y_m(v);
                self.set_nz(v, self.flag_x());
                3 + extra_x
            }
            0xB4 => {
                let ea = self.ea_dp_x(bus);
                let v = self.read_x(bus, ea);
                self.set_y_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }
            0xAC => {
                let ea = self.ea_abs(bus);
                let v = self.read_x(bus, ea);
                self.set_y_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }
            0xBC => {
                let ea = self.ea_abs_x(bus);
                let v = self.read_x(bus, ea);
                self.set_y_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }

            0x86 => {
                let ea = self.ea_dp(bus);
                self.write_x(bus, ea, self.x);
                3 + extra_x
            }
            0x96 => {
                let ea = self.ea_dp_y(bus);
                self.write_x(bus, ea, self.x);
                4 + extra_x
            }
            0x8E => {
                let ea = self.ea_abs(bus);
                self.write_x(bus, ea, self.x);
                4 + extra_x
            }

            0x84 => {
                let ea = self.ea_dp(bus);
                self.write_x(bus, ea, self.y);
                3 + extra_x
            }
            0x94 => {
                let ea = self.ea_dp_x(bus);
                self.write_x(bus, ea, self.y);
                4 + extra_x
            }
            0x8C => {
                let ea = self.ea_abs(bus);
                self.write_x(bus, ea, self.y);
                4 + extra_x
            }

            0xE0 => {
                let v = self.fetch_x(bus);
                self.op_cmp(self.x, v, self.flag_x());
                2 + extra_x
            }
            0xE4 => {
                let ea = self.ea_dp(bus);
                let v = self.read_x(bus, ea);
                self.op_cmp(self.x, v, self.flag_x());
                3 + extra_x
            }
            0xEC => {
                let ea = self.ea_abs(bus);
                let v = self.read_x(bus, ea);
                self.op_cmp(self.x, v, self.flag_x());
                4 + extra_x
            }

            0xC0 => {
                let v = self.fetch_x(bus);
                self.op_cmp(self.y, v, self.flag_x());
                2 + extra_x
            }
            0xC4 => {
                let ea = self.ea_dp(bus);
                let v = self.read_x(bus, ea);
                self.op_cmp(self.y, v, self.flag_x());
                3 + extra_x
            }
            0xCC => {
                let ea = self.ea_abs(bus);
                let v = self.read_x(bus, ea);
                self.op_cmp(self.y, v, self.flag_x());
                4 + extra_x
            }

            0xE8 => {
                let next = self.x.wrapping_add(1);
                self.set_x_m(next);
                self.set_nz(self.x, self.flag_x());
                2
            }
            0xCA => {
                let next = self.x.wrapping_sub(1);
                self.set_x_m(next);
                self.set_nz(self.x, self.flag_x());
                2
            }
            0xC8 => {
                let next = self.y.wrapping_add(1);
                self.set_y_m(next);
                self.set_nz(self.y, self.flag_x());
                2
            }
            0x88 => {
                let next = self.y.wrapping_sub(1);
                self.set_y_m(next);
                self.set_nz(self.y, self.flag_x());
                2
            }

            // ---- Branches ----
            0x10 => self.op_branch(bus, (self.p & flag::N) == 0),
            0x30 => self.op_branch(bus, (self.p & flag::N) != 0),
            0x50 => self.op_branch(bus, (self.p & flag::V) == 0),
            0x70 => self.op_branch(bus, (self.p & flag::V) != 0),
            0x90 => self.op_branch(bus, (self.p & flag::C) == 0),
            0xB0 => self.op_branch(bus, (self.p & flag::C) != 0),
            0xD0 => self.op_branch(bus, (self.p & flag::Z) == 0),
            0xF0 => self.op_branch(bus, (self.p & flag::Z) != 0),
            0x80 => self.op_branch(bus, true),
            0x82 => {
                let rel = self.fetch_u16(bus);
                self.pc = self.pc.wrapping_add(rel);
                4
            }

            // ---- Jumps & Subroutines ----
            0x4C => {
                self.pc = self.fetch_u16(bus);
                3
            }
            0x5C => {
                let target = self.fetch_u24(bus);
                self.pc = (target & 0xFFFF) as u16;
                self.pg = (target >> 16) as u8;
                4
            }
            0x6C => {
                let ptr = self.fetch_u16(bus);
                self.pc = self.read_u16_bank0(bus, ptr);
                5
            }
            0x7C => {
                let ptr = self.fetch_u16(bus).wrapping_add(self.x_val());
                let addr = (u32::from(self.pg) << 16) | u32::from(ptr);
                self.pc = self.read_u16(bus, addr);
                6
            }
            0xDC => {
                let ptr = self.fetch_u16(bus);
                let target = self.read_u24_bank0(bus, ptr);
                self.pc = (target & 0xFFFF) as u16;
                self.pg = (target >> 16) as u8;
                6
            }
            0x20 => {
                // JSR abs: Mitsubishi 7700 pushes PC pointing to the next instruction (no -1).
                let target = self.fetch_u16(bus);
                self.push_u16(bus, self.pc);
                self.pc = target;
                6
            }
            0x22 => {
                // JSL long: pushes PG then PC of next instruction (no -1).
                let target = self.fetch_u24(bus);
                self.push_u8(bus, self.pg);
                self.push_u16(bus, self.pc);
                self.pc = (target & 0xFFFF) as u16;
                self.pg = (target >> 16) as u8;
                8
            }
            0xFC => {
                // JSR (abs,X): pushes PC of next instruction (no -1).
                let ptr = self.fetch_u16(bus).wrapping_add(self.x_val());
                self.push_u16(bus, self.pc);
                let addr = (u32::from(self.pg) << 16) | u32::from(ptr);
                self.pc = self.read_u16(bus, addr);
                8
            }
            0x60 => {
                // RTS: Mitsubishi 7700 restores PC directly (no +1).
                self.pc = self.pull_u16(bus);
                6
            }
            0x6B => {
                // RTL: Mitsubishi 7700 restores PC directly then PG (no +1).
                let ret = self.pull_u16(bus);
                self.pg = self.pull_u8(bus);
                self.pc = ret;
                6
            }
            0x40 => {
                // RTI: 5-byte Mitsubishi 7700 stack frame (PSL, PSH/IPL, PCL, PCH, PG).
                let psl = self.pull_u8(bus);
                let psh = self.pull_u8(bus);
                let pc = self.pull_u16(bus);
                let pg = self.pull_u8(bus);
                self.set_p(psl);
                self.ipl = psh & 0x07;
                self.pc = pc;
                self.pg = pg;
                7
            }

            // ---- Stack Operations ----
            0x08 => {
                // PHP: Push 11-bit Processor Status (PSH/IPL high byte, then PSL low byte).
                self.push_u8(bus, self.ipl & 0x07);
                self.push_u8(bus, self.p);
                4
            }
            0x28 => {
                // PLP: Pull 11-bit Processor Status (PSL low byte, then PSH/IPL high byte).
                let psl = self.pull_u8(bus);
                let psh = self.pull_u8(bus);
                self.set_p(psl);
                self.ipl = psh & 0x07;
                5
            }
            0x48 => {
                self.push_m(bus, self.get_acc(acc));
                3 + extra_m
            }
            0x68 => {
                let v = self.pull_m(bus);
                self.set_acc_m(acc, v);
                self.set_nz(v, self.flag_m());
                4 + extra_m
            }
            0xDA => {
                self.push_x(bus, self.x);
                3 + extra_x
            }
            0xFA => {
                let v = self.pull_x(bus);
                self.set_x_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }
            0x5A => {
                self.push_x(bus, self.y);
                3 + extra_x
            }
            0x7A => {
                let v = self.pull_x(bus);
                self.set_y_m(v);
                self.set_nz(v, self.flag_x());
                4 + extra_x
            }
            0x0B => {
                self.push_u16(bus, self.dpr);
                4
            }
            0x2B => {
                self.dpr = self.pull_u16(bus);
                self.set_nz(self.dpr, false);
                5
            }
            0x4B => {
                self.push_u8(bus, self.pg);
                3
            }
            0x8B => {
                self.push_u8(bus, self.dt);
                3
            }
            0xAB => {
                self.dt = self.pull_u8(bus);
                self.set_nz(u16::from(self.dt), true);
                4
            }
            0xF4 => {
                let v = self.fetch_u16(bus);
                self.push_u16(bus, v);
                5
            }
            0xD4 => {
                let dp = self.ea_dp(bus) as u16;
                let v = self.read_u16_bank0(bus, dp);
                self.push_u16(bus, v);
                6
            }
            0x62 => {
                let rel = self.fetch_u16(bus);
                let target = self.pc.wrapping_add(rel);
                self.push_u16(bus, target);
                6
            }

            // ---- Multi-register PSH (0xEB) & PUL (0xFB) ----
            0xEB => {
                let mask = self.fetch_u8(bus);
                let mut cyc = 3u32;
                if (mask & 0x80) != 0 {
                    self.push_u8(bus, self.ipl & 0x07);
                    self.push_u8(bus, self.p);
                    cyc += 2;
                }
                if (mask & 0x40) != 0 {
                    self.push_u8(bus, self.pg);
                    cyc += 1;
                }
                if (mask & 0x20) != 0 {
                    self.push_u8(bus, self.dt);
                    cyc += 1;
                }
                if (mask & 0x10) != 0 {
                    self.push_u16(bus, self.dpr);
                    cyc += 2;
                }
                if (mask & 0x08) != 0 {
                    self.push_x(bus, self.y);
                    cyc += 1 + extra_x;
                }
                if (mask & 0x04) != 0 {
                    self.push_x(bus, self.x);
                    cyc += 1 + extra_x;
                }
                if (mask & 0x02) != 0 {
                    self.push_m(bus, self.b);
                    cyc += 1 + extra_m;
                }
                if (mask & 0x01) != 0 {
                    self.push_m(bus, self.a);
                    cyc += 1 + extra_m;
                }
                cyc
            }
            0xFB => {
                let mask = self.fetch_u8(bus);
                let mut cyc = 4u32;
                if (mask & 0x01) != 0 {
                    let v = self.pull_m(bus);
                    self.set_acc_m(Acc::A, v);
                    cyc += 1 + extra_m;
                }
                if (mask & 0x02) != 0 {
                    let v = self.pull_m(bus);
                    self.set_acc_m(Acc::B, v);
                    cyc += 1 + extra_m;
                }
                if (mask & 0x04) != 0 {
                    let v = self.pull_x(bus);
                    self.set_x_m(v);
                    cyc += 1 + extra_x;
                }
                if (mask & 0x08) != 0 {
                    let v = self.pull_x(bus);
                    self.set_y_m(v);
                    cyc += 1 + extra_x;
                }
                if (mask & 0x10) != 0 {
                    self.dpr = self.pull_u16(bus);
                    cyc += 2;
                }
                if (mask & 0x20) != 0 {
                    self.dt = self.pull_u8(bus);
                    cyc += 1;
                }
                // Bit 6 (PG) is not restored by PUL on Mitsubishi 7700.
                if (mask & 0x80) != 0 {
                    let psl = self.pull_u8(bus);
                    let psh = self.pull_u8(bus);
                    self.set_p(psl);
                    self.ipl = psh & 0x07;
                    cyc += 2;
                }
                cyc
            }

            // ---- Register Transfers ----
            0xAA => {
                // TAX / TBX
                let v = self.get_acc(acc);
                self.set_x_m(v);
                self.set_nz(self.x, self.flag_x());
                2
            }
            0x8A => {
                // TXA / TXB
                let v = self.x_val();
                self.set_acc_m(acc, v);
                self.set_nz(self.get_acc(acc), self.flag_m());
                2
            }
            0xA8 => {
                // TAY / TBY
                let v = self.get_acc(acc);
                self.set_y_m(v);
                self.set_nz(self.y, self.flag_x());
                2
            }
            0x98 => {
                // TYA / TYB
                let v = self.y_val();
                self.set_acc_m(acc, v);
                self.set_nz(self.get_acc(acc), self.flag_m());
                2
            }
            0x9B => {
                // TXY
                let v = self.x_val();
                self.set_y_m(v);
                self.set_nz(self.y, self.flag_x());
                2
            }
            0xBB => {
                // TYX
                let v = self.y_val();
                self.set_x_m(v);
                self.set_nz(self.x, self.flag_x());
                2
            }
            0xBA => {
                // TSX
                self.set_x_m(self.s);
                self.set_nz(self.x, self.flag_x());
                2
            }
            0x9A => {
                // TXS
                self.s = self.x_val();
                2
            }
            0x1B => {
                // TAS / TBS (Transfer 16-bit A/B -> S)
                self.s = self.get_acc(acc);
                2
            }
            0x3B => {
                // TSA / TSB (Transfer 16-bit S -> A/B)
                self.set_acc16(acc, self.s);
                self.set_nz(self.s, false);
                2
            }
            0x5B => {
                // TAD / TBD (Transfer 16-bit A/B -> DPR)
                self.dpr = self.get_acc(acc);
                self.set_nz(self.dpr, false);
                2
            }
            0x7B => {
                // TDA / TDB (Transfer 16-bit DPR -> A/B)
                self.set_acc16(acc, self.dpr);
                self.set_nz(self.dpr, false);
                2
            }

            // ---- Flag Manipulation ----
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
                // CLM: clear M flag (16-bit accumulator/memory).
                self.p &= !flag::M;
                2
            }
            0xF8 => {
                // SEM: set M flag (8-bit accumulator/memory).
                self.p |= flag::M;
                2
            }
            0xC2 => {
                // CLP #imm8: clear PS low-byte bits.
                let mask = self.fetch_u8(bus);
                let next = self.p & !mask;
                self.set_p(next);
                3
            }
            0xE2 => {
                // SEP #imm8: set PS low-byte bits.
                let mask = self.fetch_u8(bus);
                let next = self.p | mask;
                self.set_p(next);
                3
            }

            // ---- Block Moves (MVP / MVN) ----
            // Mitsubishi 7700: A (or A_lo when M=1) is exact byte count; 0 transfers nothing.
            0x44 | 0x54 => {
                let dst_bank = self.fetch_u8(bus);
                let src_bank = self.fetch_u8(bus);
                self.dt = dst_bank;
                let rem = if self.flag_m() { self.a & 0x00FF } else { self.a };
                if rem == 0 {
                    return 6;
                }
                let src = (u32::from(src_bank) << 16) | u32::from(self.x_val());
                let dst = (u32::from(dst_bank) << 16) | u32::from(self.y_val());
                let byte = self.read_mem(bus, src);
                self.write_mem(bus, dst, byte);

                if op == 0x54 {
                    // MVN: increment X and Y.
                    self.set_x_m(self.x.wrapping_add(1));
                    self.set_y_m(self.y.wrapping_add(1));
                } else {
                    // MVP: decrement X and Y.
                    self.set_x_m(self.x.wrapping_sub(1));
                    self.set_y_m(self.y.wrapping_sub(1));
                }
                let next_rem = rem.wrapping_sub(1);
                self.set_acc_m(Acc::A, next_rem);
                if next_rem != 0 {
                    // Loop back to re-execute block move for next byte.
                    self.pc = self.pc.wrapping_sub(3);
                }
                7
            }

            // ---- Power / Wait States ----
            0xCB => {
                // WIT: wait for interrupt.
                self.waiting = true;
                3
            }
            0xDB => {
                // STP: stop oscillator until reset.
                self.stopped = true;
                3
            }

            _ => 2,
        }
    }
}
