//! MC68020 effective address (EA) decoding, evaluation, and cycle calculation.
//!
//! Supports all M68000 addressing modes plus MC68020 brief extension-word scaling
//! (`*1`, `*2`, `*4`, `*8`) and full extension-word modes (base/index suppression,
//! word/long base and outer displacements, pre-indexed and post-indexed memory
//! indirection, and PC-relative memory-indirect forms), following the *M68000 Family
//! Programmer's Reference Manual* (Section 2).

use crate::{Bus, Cpu, Size};

/// Resolved effective address target, ready for read and/or write without
/// re-evaluating side effects (such as `(An)+` or `-(An)`).
#[derive(Debug, Clone, Copy)]
pub(crate) enum ResolvedEa {
    DataReg(usize),
    AddrReg(usize),
    Memory(u32),
    ProgramMemory(u32),
    Immediate(u32),
}

impl Cpu {
    /// Decode and evaluate an effective address `(mode, reg)` for operand size `size`.
    /// Returns the resolved target and EA calculation cycles.
    #[inline(always)]
    pub(crate) fn resolve_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> (ResolvedEa, u64) {
        let r = usize::from(reg & 7);
        match mode & 7 {
            0 => (ResolvedEa::DataReg(r), 0),
            1 => (ResolvedEa::AddrReg(r), 0),
            2 => (ResolvedEa::Memory(self.a(r)), 2),
            3 => {
                // (An)+: byte access on A7 adjusts by 2 to keep stack aligned.
                let addr = self.a(r);
                let step = if matches!(size, Size::Byte) && r == 7 { 2 } else { size.bytes() };
                self.set_a(r, addr.wrapping_add(step));
                (ResolvedEa::Memory(addr), 2)
            }
            4 => {
                // -(An): byte access on A7 adjusts by 2.
                let step = if matches!(size, Size::Byte) && r == 7 { 2 } else { size.bytes() };
                let addr = self.a(r).wrapping_sub(step);
                self.set_a(r, addr);
                (ResolvedEa::Memory(addr), 2)
            }
            5 => {
                // (d16, An)
                let disp = self.fetch_word(bus) as i16 as i32 as u32;
                let addr = self.a(r).wrapping_add(disp);
                (ResolvedEa::Memory(addr), 2)
            }
            6 => {
                // (d8, An, Xn*scale) or MC68020 full extension word.
                let (addr, _indirect, cyc) = self.eval_ext_ea(bus, self.a(r), false);
                (ResolvedEa::Memory(addr), cyc)
            }
            7 => match r {
                0 => {
                    // (xxx).W (sign-extended 16-bit absolute address)
                    let addr = self.fetch_word(bus) as i16 as i32 as u32;
                    (ResolvedEa::Memory(addr), 2)
                }
                1 => {
                    // (xxx).L
                    let addr = self.fetch_long(bus);
                    (ResolvedEa::Memory(addr), 2)
                }
                2 => {
                    // (d16, PC): base is the address of the extension word.
                    let base = self.pc;
                    let disp = self.fetch_word(bus) as i16 as i32 as u32;
                    (ResolvedEa::ProgramMemory(base.wrapping_add(disp)), 2)
                }
                3 => {
                    // (d8, PC, Xn*scale) or PC-relative MC68020 full extension word.
                    let base = self.pc;
                    let (addr, indirect, cyc) = self.eval_ext_ea(bus, base, true);
                    let ea = if indirect {
                        ResolvedEa::Memory(addr)
                    } else {
                        ResolvedEa::ProgramMemory(addr)
                    };
                    (ea, cyc)
                }
                4 => {
                    // #imm
                    let val = match size {
                        Size::Byte => u32::from(self.fetch_word(bus) & 0x00FF),
                        Size::Word => u32::from(self.fetch_word(bus)),
                        Size::Long => self.fetch_long(bus),
                    };
                    (ResolvedEa::Immediate(val), 2)
                }
                _ => unreachable!("invalid EA reg for mode 7 should be rejected before resolve_ea"),
            },
            _ => unreachable!(),
        }
    }

    /// Resolve a control addressing mode (used by `LEA`, `PEA`, `JMP`, `JSR`, `MOVEM`,
    /// `CHK2`, `CMP2`, and `BF*`).
    /// Returns `Some((addr, is_program_space, cycles))`, or `None` if not a valid control mode.
    #[inline(always)]
    pub(crate) fn resolve_control_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
    ) -> Option<(u32, bool, u64)> {
        let r = usize::from(reg & 7);
        match mode & 7 {
            2 => Some((self.a(r), false, 2)),
            5 => {
                let disp = self.fetch_word(bus) as i16 as i32 as u32;
                Some((self.a(r).wrapping_add(disp), false, 2))
            }
            6 => {
                let (addr, _, cyc) = self.eval_ext_ea(bus, self.a(r), false);
                Some((addr, false, cyc))
            }
            7 => match r {
                0 => {
                    let addr = self.fetch_word(bus) as i16 as i32 as u32;
                    Some((addr, false, 2))
                }
                1 => {
                    let addr = self.fetch_long(bus);
                    Some((addr, false, 2))
                }
                2 => {
                    let base = self.pc;
                    let disp = self.fetch_word(bus) as i16 as i32 as u32;
                    Some((base.wrapping_add(disp), true, 2))
                }
                3 => {
                    let base = self.pc;
                    let (addr, indirect, cyc) = self.eval_ext_ea(bus, base, true);
                    Some((addr, !indirect, cyc))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// Evaluate a mode 6 (`An` indexed) or mode 7/3 (`PC` indexed) extension word.
    /// Returns `(effective_address, performed_memory_indirection, ea_cycles)`.
    #[inline(always)]
    fn eval_ext_ea<B: Bus>(&mut self, bus: &mut B, base: u32, is_pc_rel: bool) -> (u32, bool, u64) {
        let ext = self.fetch_word(bus);
        if ext & 0x0100 == 0 {
            // Brief format extension word: base + sign_ext(d8) + (Xn.W|L << scale).
            let disp = (ext as i8) as i32 as u32;
            let index = self.decode_index(ext);
            (base.wrapping_add(disp).wrapping_add(index), false, 4)
        } else {
            self.eval_full_ext_ea(bus, base, ext, is_pc_rel)
        }
    }

    /// Evaluate an MC68020 full-format extension word (bit 8 = 1).
    ///
    /// Extension word layout:
    /// - Bit 15: `D/A` (`0` = Dn, `1` = An)
    /// - Bits 14..12: `REG`
    /// - Bit 11: `W/L` (`0` = sign-extended word, `1` = long)
    /// - Bits 10..9: `SCALE` (`*1`, `*2`, `*4`, `*8`)
    /// - Bit 8: `1` (full format)
    /// - Bit 7: `BS` (base register suppress)
    /// - Bit 6: `IS` (index suppress)
    /// - Bits 5..4: `BD SIZE` (`01` = null, `10` = word, `11` = long)
    /// - Bits 2..0: `I/IS` (indirect / outer displacement selection)
    #[cold]
    fn eval_full_ext_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        base: u32,
        ext: u16,
        is_pc_rel: bool,
    ) -> (u32, bool, u64) {
        let base_val = if ext & 0x0080 != 0 { 0 } else { base };
        let index_suppressed = ext & 0x0040 != 0;
        let index_val = if index_suppressed { 0 } else { self.decode_index(ext) };

        let (bd, mut cyc) = match (ext >> 4) & 3 {
            2 => (self.fetch_word(bus) as i16 as i32 as u32, 6u64),
            3 => (self.fetch_long(bus), 8u64),
            _ => (0u32, 4u64),
        };

        let iis = ext & 7;
        if iis == 0 || (index_suppressed && iis >= 4) || iis == 4 {
            // No memory indirection: (bd, An/PC, Xn*scale) or (bd, An/PC).
            return (base_val.wrapping_add(bd).wrapping_add(index_val), false, cyc);
        }

        // Outer displacement size encoded in low 2 bits of I/IS:
        // 1 = null, 2 = word, 3 = long.
        let od = match iis & 3 {
            2 => {
                cyc += 4;
                self.fetch_word(bus) as i16 as i32 as u32
            }
            3 => {
                cyc += 6;
                self.fetch_long(bus)
            }
            _ => {
                cyc += 2;
                0
            }
        };

        let post_indexed = (iis & 4) != 0;
        if !post_indexed {
            // Memory indirect pre-indexed: ([bd, Base, Xn*scale], od)
            let ptr_addr = base_val.wrapping_add(bd).wrapping_add(index_val);
            let ptr = if is_pc_rel {
                self.read_program_u32(bus, ptr_addr)
            } else {
                self.read_u32(bus, ptr_addr)
            };
            (ptr.wrapping_add(od), true, cyc + 4)
        } else {
            // Memory indirect post-indexed: ([bd, Base], Xn*scale, od)
            let ptr_addr = base_val.wrapping_add(bd);
            let ptr = if is_pc_rel {
                self.read_program_u32(bus, ptr_addr)
            } else {
                self.read_u32(bus, ptr_addr)
            };
            (ptr.wrapping_add(index_val).wrapping_add(od), true, cyc + 4)
        }
    }

    /// Decode scaled index register value from bits 15..9 of an extension word.
    #[inline(always)]
    fn decode_index(&self, ext: u16) -> u32 {
        let xreg = usize::from((ext >> 12) & 7);
        let xraw = if ext & 0x8000 != 0 { self.a(xreg) } else { self.d[xreg] };
        let xval = if ext & 0x0800 != 0 { xraw } else { (xraw as i16) as i32 as u32 };
        let scale = u32::from((ext >> 9) & 3);
        xval.wrapping_shl(scale)
    }

    /// Read a value of size `size` from a resolved EA.
    #[inline(always)]
    pub(crate) fn read_ea<B: Bus>(&mut self, bus: &mut B, ea: ResolvedEa, size: Size) -> u32 {
        match ea {
            ResolvedEa::DataReg(r) => self.d[r] & size.mask(),
            ResolvedEa::AddrReg(r) => self.a(r) & size.mask(),
            ResolvedEa::Immediate(v) => v & size.mask(),
            ResolvedEa::Memory(addr) => match size {
                Size::Byte => u32::from(self.read_u8(bus, addr)),
                Size::Word => u32::from(self.read_u16(bus, addr)),
                Size::Long => self.read_u32(bus, addr),
            },
            ResolvedEa::ProgramMemory(addr) => match size {
                Size::Byte => u32::from(self.read_program_u8(bus, addr)),
                Size::Word => u32::from(self.read_program_u16(bus, addr)),
                Size::Long => self.read_program_u32(bus, addr),
            },
        }
    }

    /// Write a value of size `size` to a resolved EA.
    #[inline(always)]
    pub(crate) fn write_ea<B: Bus>(&mut self, bus: &mut B, ea: ResolvedEa, size: Size, val: u32) {
        match ea {
            ResolvedEa::DataReg(r) => {
                self.d[r] = (self.d[r] & !size.mask()) | (val & size.mask());
            }
            ResolvedEa::AddrReg(r) => {
                let v = match size {
                    Size::Word => (val as i16) as i32 as u32,
                    _ => val,
                };
                self.set_a(r, v);
            }
            ResolvedEa::Memory(addr) => match size {
                Size::Byte => self.write_u8(bus, addr, val as u8),
                Size::Word => self.write_u16(bus, addr, val as u16),
                Size::Long => self.write_u32(bus, addr, val),
            },
            ResolvedEa::ProgramMemory(_) => {
                unreachable!("cannot write to PC-relative program EA")
            }
            ResolvedEa::Immediate(_) => unreachable!("cannot write to immediate EA"),
        }
    }
}

/// True if `(mode, reg)` is a valid general source addressing mode for `size`.
#[inline(always)]
pub(crate) const fn is_valid_ea(mode: u8, reg: u8, size: Size) -> bool {
    match mode & 7 {
        0 => true,
        1 => !matches!(size, Size::Byte),
        2..=6 => true,
        7 => (reg & 7) <= 4,
        _ => false,
    }
}

/// True if `(mode, reg)` is a data addressing mode (all valid modes except `An`).
#[inline(always)]
pub(crate) const fn is_data_ea(mode: u8, reg: u8) -> bool {
    match mode & 7 {
        0 | 2..=6 => true,
        7 => (reg & 7) <= 4,
        _ => false,
    }
}

/// True if `(mode, reg)` is a data alterable addressing mode (excludes `An`, PC-relative, `#imm`).
#[inline(always)]
pub(crate) const fn is_data_alterable_ea(mode: u8, reg: u8) -> bool {
    match mode & 7 {
        0 | 2..=6 => true,
        7 => (reg & 7) <= 1,
        _ => false,
    }
}

/// True if `(mode, reg)` is a memory alterable addressing mode (excludes `Dn`, `An`, PC-relative, `#imm`).
#[inline(always)]
pub(crate) const fn is_memory_alterable_ea(mode: u8, reg: u8) -> bool {
    match mode & 7 {
        2..=6 => true,
        7 => (reg & 7) <= 1,
        _ => false,
    }
}

/// True if `(mode, reg)` is an alterable addressing mode for `size`.
#[inline(always)]
pub(crate) const fn is_alterable_ea(mode: u8, reg: u8, size: Size) -> bool {
    match mode & 7 {
        0 => true,
        1 => !matches!(size, Size::Byte),
        2..=6 => true,
        7 => (reg & 7) <= 1,
        _ => false,
    }
}

/// True if `(mode, reg)` is a control addressing mode (`(An)`, `(d16,An)`, indexed, abs, PC-rel).
#[inline(always)]
pub(crate) const fn is_control_ea(mode: u8, reg: u8) -> bool {
    match mode & 7 {
        2 | 5 | 6 => true,
        7 => (reg & 7) <= 3,
        _ => false,
    }
}

/// True if `(mode, reg)` is a control alterable addressing mode (excludes PC-relative).
#[inline(always)]
pub(crate) const fn is_control_alterable_ea(mode: u8, reg: u8) -> bool {
    match mode & 7 {
        2 | 5 | 6 => true,
        7 => (reg & 7) <= 1,
        _ => false,
    }
}
