//! Memory, on-chip I/O register, shift-register, and bit-field access engine for [`Tms34010`].

use crate::{Bus, Tms34010, dpyctl, hstctl, int_bit, io_reg, io_reg34020};

impl Tms34010 {
    /// Returns `Some(reg_idx)` if `aligned_addr` falls in the on-chip I/O register window.
    #[inline(always)]
    const fn io_index(&self, aligned_addr: u32) -> Option<usize> {
        let mask = if self.model.is_34020() { !0x3FFu32 } else { !0x1FFu32 };
        if (aligned_addr & mask) == 0xC000_0000 {
            Some(((aligned_addr >> 4) & 0x3F) as usize)
        } else {
            None
        }
    }

    /// Read an on-chip I/O register by word index.
    #[inline]
    pub(crate) fn read_io_reg<B: Bus>(&mut self, bus: &mut B, reg: usize) -> u16 {
        if let Some(val) = bus.read_io(reg as u16) {
            return val;
        }
        if reg == io_reg::INTPEND {
            let mut pend = self.io[io_reg::INTPEND] & int_bit::MASK;
            if self.irq1_line {
                pend |= int_bit::X1;
            }
            if self.irq2_line {
                pend |= int_bit::X2;
            }
            return pend;
        }
        self.io[reg]
    }

    /// Write an on-chip I/O register by word index.
    #[inline]
    pub(crate) fn write_io_reg<B: Bus>(&mut self, bus: &mut B, reg: usize, val: u16) {
        match reg {
            io_reg::INTPEND => {
                // TMS34010/20 INTPEND is write-0-to-clear; writing 1 leaves bits unchanged.
                self.io[io_reg::INTPEND] &= val & int_bit::MASK;
                if self.irq1_line {
                    self.io[io_reg::INTPEND] |= int_bit::X1;
                }
                if self.irq2_line {
                    self.io[io_reg::INTPEND] |= int_bit::X2;
                }
            }
            io_reg::INTENB => {
                self.io[io_reg::INTENB] = val & int_bit::MASK;
            }
            io_reg::HSTCTLL => {
                self.io[io_reg::HSTCTLL] = val & 0x00FF;
                if (val & hstctl::INTIN) != 0 {
                    self.io[io_reg::INTPEND] |= int_bit::HI;
                }
            }
            io_reg::HSTCTLH => {
                self.io[io_reg::HSTCTLH] = val & 0xFF00;
                if (val & hstctl::NMI) != 0 {
                    self.nmi_pending = true;
                }
            }
            io_reg::CONTROL => {
                self.io[io_reg::CONTROL] = val;
                if self.model.is_34020() {
                    self.io[io_reg::CONTROL2] = val;
                }
            }
            io_reg::CONTROL2 if self.model.is_34020() => {
                self.io[io_reg::CONTROL2] = val;
                self.io[io_reg::CONTROL] = val;
            }
            io_reg::SETVCNT if self.model.is_34020() => {
                self.io[io_reg::SETVCNT] = val;
                self.io[io_reg34020::VCOUNT] = val;
            }
            io_reg::SETHCNT if self.model.is_34020() => {
                self.io[io_reg::SETHCNT] = val;
                self.io[io_reg34020::HCOUNT] = val;
            }
            _ => {
                self.io[reg] = val;
            }
        }
        bus.write_io(reg as u16, val);
    }

    /// Read a 16-bit word at 16-bit-aligned bit address `addr` for instruction fetch or host
    /// access (does not trigger `DPYCTL.SRT` shift-register transfer).
    #[inline(always)]
    pub(crate) fn read_word_mem<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let aligned = addr & !0xF;
        if let Some(reg) = self.io_index(aligned) {
            return self.read_io_reg(bus, reg);
        }
        bus.read_u16(aligned)
    }

    /// Write a 16-bit word at 16-bit-aligned bit address `addr` for host access (does not
    /// trigger `DPYCTL.SRT`).
    #[inline(always)]
    pub(crate) fn write_word_mem<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        let aligned = addr & !0xF;
        if let Some(reg) = self.io_index(aligned) {
            self.write_io_reg(bus, reg, val);
            return;
        }
        bus.write_u16(aligned, val);
    }

    /// Read a 16-bit word on a CPU data cycle, honoring on-chip I/O and `DPYCTL.SRT`.
    #[inline(always)]
    pub(crate) fn read_word_data<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u16 {
        let aligned = addr & !0xF;
        if let Some(reg) = self.io_index(aligned) {
            return self.read_io_reg(bus, reg);
        }
        if (self.io[io_reg::DPYCTL] & dpyctl::SRT) != 0 && bus.shiftreg_read(aligned) {
            return 0;
        }
        bus.read_u16(aligned)
    }

    /// Write a 16-bit word on a CPU data cycle, honoring on-chip I/O and `DPYCTL.SRT`.
    #[inline(always)]
    pub(crate) fn write_word_data<B: Bus>(&mut self, bus: &mut B, addr: u32, val: u16) {
        let aligned = addr & !0xF;
        if let Some(reg) = self.io_index(aligned) {
            self.write_io_reg(bus, reg, val);
            return;
        }
        if (self.io[io_reg::DPYCTL] & dpyctl::SRT) != 0 && bus.shiftreg_write(aligned) {
            return;
        }
        bus.write_u16(aligned, val);
    }

    /// Fetch the next 16-bit instruction word at `PC` and advance `PC` by 16 bits.
    #[inline(always)]
    pub(crate) fn fetch_u16<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let w = self.read_word_mem(bus, self.pc);
        self.pc = self.pc.wrapping_add(16);
        w
    }

    /// Fetch the next 32-bit little-endian immediate/address at `PC` and advance `PC` by 32 bits.
    #[inline(always)]
    pub(crate) fn fetch_u32<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let lo = u32::from(self.fetch_u16(bus));
        let hi = u32::from(self.fetch_u16(bus));
        lo | (hi << 16)
    }

    /// Read a 32-bit little-endian value at 16-bit-aligned bit address `addr`.
    #[inline(always)]
    pub(crate) fn read_u32_aligned<B: Bus>(&mut self, bus: &mut B, addr: u32) -> u32 {
        let base = addr & !0xF;
        let lo = u32::from(self.read_word_data(bus, base));
        let hi = u32::from(self.read_word_data(bus, base.wrapping_add(16)));
        lo | (hi << 16)
    }

    /// Push a 32-bit value onto the stack (`SP -= 32; *SP = val`).
    #[inline]
    pub(crate) fn push_u32<B: Bus>(&mut self, bus: &mut B, val: u32) {
        self.sp = self.sp.wrapping_sub(32);
        self.write_field(bus, self.sp, 32, val);
    }

    /// Pop a 32-bit value from the stack (`val = *SP; SP += 32`).
    #[inline]
    pub(crate) fn pop_u32<B: Bus>(&mut self, bus: &mut B) -> u32 {
        let val = self.read_field(bus, self.sp, 32, false);
        self.sp = self.sp.wrapping_add(32);
        val
    }

    /// Read an arbitrary bit-aligned field of `width` bits (`1..=32`) starting at `bit_addr`,
    /// optionally sign-extending to 32 bits.
    #[inline]
    pub fn read_field<B: Bus>(
        &mut self,
        bus: &mut B,
        bit_addr: u32,
        width: u32,
        signed: bool,
    ) -> u32 {
        debug_assert!((1..=32).contains(&width));
        let offset = bit_addr & 15;
        let base = bit_addr & !15;

        let raw = if offset == 0 && width == 16 {
            u32::from(self.read_word_data(bus, base))
        } else if offset == 0 && width == 32 {
            let lo = u32::from(self.read_word_data(bus, base));
            let hi = u32::from(self.read_word_data(bus, base.wrapping_add(16)));
            lo | (hi << 16)
        } else {
            let mask = if width == 32 { u32::MAX } else { (1u32 << width) - 1 };
            let end = offset + width;
            if end <= 16 {
                let w0 = u32::from(self.read_word_data(bus, base));
                (w0 >> offset) & mask
            } else if end <= 32 {
                let w0 = u32::from(self.read_word_data(bus, base));
                let w1 = u32::from(self.read_word_data(bus, base.wrapping_add(16)));
                let combined = w0 | (w1 << 16);
                (combined >> offset) & mask
            } else {
                let w0 = u64::from(self.read_word_data(bus, base));
                let w1 = u64::from(self.read_word_data(bus, base.wrapping_add(16)));
                let w2 = u64::from(self.read_word_data(bus, base.wrapping_add(32)));
                let combined = w0 | (w1 << 16) | (w2 << 32);
                ((combined >> offset) as u32) & mask
            }
        };

        if signed && width < 32 {
            let shift = 32 - width;
            ((raw << shift) as i32 >> shift) as u32
        } else {
            raw
        }
    }

    /// Write a partial or full 16-bit word on a CPU data cycle.
    ///
    /// When `DPYCTL.SRT` is set, VRAM write cycles execute a shift-register-to-memory
    /// transfer directly without a read-modify-write cycle (which would erroneously trigger
    /// `shiftreg_read` and clobber the shift register with destination VRAM).
    #[inline(always)]
    fn write_masked_word<B: Bus>(&mut self, bus: &mut B, aligned: u32, mask: u16, val: u16) {
        if mask == 0xFFFF {
            self.write_word_data(bus, aligned, val);
        } else if mask != 0 {
            if (self.io[io_reg::DPYCTL] & dpyctl::SRT) != 0
                && self.io_index(aligned).is_none()
                && bus.shiftreg_write(aligned)
            {
                return;
            }
            let old = self.read_word_data(bus, aligned);
            self.write_word_data(bus, aligned, (old & !mask) | val);
        }
    }

    /// Write an arbitrary bit-aligned field of `width` bits (`1..=32`) starting at `bit_addr`.
    #[inline]
    pub fn write_field<B: Bus>(&mut self, bus: &mut B, bit_addr: u32, width: u32, val: u32) {
        debug_assert!((1..=32).contains(&width));
        let offset = bit_addr & 15;
        let base = bit_addr & !15;

        if offset == 0 && width == 16 {
            self.write_word_data(bus, base, val as u16);
            return;
        }
        if offset == 0 && width == 32 {
            self.write_word_data(bus, base, val as u16);
            self.write_word_data(bus, base.wrapping_add(16), (val >> 16) as u16);
            return;
        }

        let mask64 = if width == 32 { 0xFFFF_FFFFu64 } else { (1u64 << width) - 1 };
        let shifted_mask = mask64 << offset;
        let shifted_val = (u64::from(val) & mask64) << offset;

        self.write_masked_word(bus, base, shifted_mask as u16, shifted_val as u16);

        let end = offset + width;
        if end > 16 {
            self.write_masked_word(
                bus,
                base.wrapping_add(16),
                (shifted_mask >> 16) as u16,
                (shifted_val >> 16) as u16,
            );
        }

        if end > 32 {
            self.write_masked_word(
                bus,
                base.wrapping_add(32),
                (shifted_mask >> 32) as u16,
                (shifted_val >> 32) as u16,
            );
        }
    }
}
