//! Effective address (EA) decoding, evaluation, and cycle calculation.
//!
//! Addressing modes and EA calculation times follow the *MC68000 User's Manual*,
//! Table 8-1 ("Effective Address Calculation Times").

use crate::{AddressError, Bus, Cpu, Size};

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
    /// Returns the resolved target and the EA calculation cycles from Table 8-1.
    #[inline(always)]
    pub(crate) fn resolve_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
        size: Size,
    ) -> Result<(ResolvedEa, u64), AddressError> {
        let r = usize::from(reg & 7);
        let long_extra: u64 = if matches!(size, Size::Long) { 4 } else { 0 };
        match mode & 7 {
            0 => Ok((ResolvedEa::DataReg(r), 0)),
            1 => Ok((ResolvedEa::AddrReg(r), 0)),
            2 => Ok((ResolvedEa::Memory(self.a(r)), 4 + long_extra)),
            3 => {
                // (An)+: byte access on A7 adjusts by 2 to keep stack aligned.
                let addr = self.a(r);
                let step = if matches!(size, Size::Byte) && r == 7 { 2 } else { size.bytes() };
                self.set_a(r, addr.wrapping_add(step));
                Ok((ResolvedEa::Memory(addr), 4 + long_extra))
            }
            4 => {
                // -(An): byte access on A7 adjusts by 2.
                let step = if matches!(size, Size::Byte) && r == 7 { 2 } else { size.bytes() };
                let addr = self.a(r).wrapping_sub(step);
                self.set_a(r, addr);
                Ok((ResolvedEa::Memory(addr), 6 + long_extra))
            }
            5 => {
                // (d16, An)
                let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                let addr = self.a(r).wrapping_add(disp);
                Ok((ResolvedEa::Memory(addr), 8 + long_extra))
            }
            6 => {
                // (d8, An, Xn)
                let ext = self.fetch_word(bus)?;
                let addr = self.calc_indexed_ea(self.a(r), ext);
                Ok((ResolvedEa::Memory(addr), 10 + long_extra))
            }
            7 => match r {
                0 => {
                    // (xxx).W (sign-extended 16-bit absolute address)
                    let addr = self.fetch_word(bus)? as i16 as i32 as u32;
                    Ok((ResolvedEa::Memory(addr), 8 + long_extra))
                }
                1 => {
                    // (xxx).L
                    let addr = self.fetch_long(bus)?;
                    Ok((ResolvedEa::Memory(addr), 12 + long_extra))
                }
                2 => {
                    // (d16, PC): base is the address of the extension word (Program Space FC=010/110).
                    let base = self.pc;
                    let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                    Ok((ResolvedEa::ProgramMemory(base.wrapping_add(disp)), 8 + long_extra))
                }
                3 => {
                    // (d8, PC, Xn): base is the address of the extension word (Program Space FC=010/110).
                    let base = self.pc;
                    let ext = self.fetch_word(bus)?;
                    let addr = self.calc_indexed_ea(base, ext);
                    Ok((ResolvedEa::ProgramMemory(addr), 10 + long_extra))
                }
                4 => {
                    // #imm
                    let val = match size {
                        Size::Byte => u32::from(self.fetch_word(bus)? & 0x00FF),
                        Size::Word => u32::from(self.fetch_word(bus)?),
                        Size::Long => self.fetch_long(bus)?,
                    };
                    Ok((ResolvedEa::Immediate(val), 4 + long_extra))
                }
                _ => unreachable!("invalid EA reg for mode 7 should be rejected before resolve_ea"),
            },
            _ => unreachable!(),
        }
    }

    /// Resolve a control addressing mode (used by `LEA`, `PEA`, `JMP`, `JSR`, `MOVEM`).
    /// Returns `None` if `(mode, reg)` is not a valid control mode.
    #[inline(always)]
    pub(crate) fn resolve_control_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        mode: u8,
        reg: u8,
    ) -> Result<Option<(u32, u64)>, AddressError> {
        let r = usize::from(reg & 7);
        match mode & 7 {
            2 => Ok(Some((self.a(r), 4))),
            5 => {
                let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                Ok(Some((self.a(r).wrapping_add(disp), 8)))
            }
            6 => {
                let ext = self.fetch_word(bus)?;
                Ok(Some((self.calc_indexed_ea(self.a(r), ext), 12)))
            }
            7 => match r {
                0 => {
                    let addr = self.fetch_word(bus)? as i16 as i32 as u32;
                    Ok(Some((addr, 8)))
                }
                1 => {
                    let addr = self.fetch_long(bus)?;
                    Ok(Some((addr, 12)))
                }
                2 => {
                    let base = self.pc;
                    let disp = self.fetch_word(bus)? as i16 as i32 as u32;
                    Ok(Some((base.wrapping_add(disp), 8)))
                }
                3 => {
                    let base = self.pc;
                    let ext = self.fetch_word(bus)?;
                    Ok(Some((self.calc_indexed_ea(base, ext), 12)))
                }
                _ => Ok(None),
            },
            _ => Ok(None),
        }
    }

    /// Compute brief extension word address: `base + sign_ext(d8) + Xn(.W or .L)`.
    #[inline(always)]
    fn calc_indexed_ea(&self, base: u32, ext: u16) -> u32 {
        let disp = (ext as i8) as i32 as u32;
        let xreg = usize::from((ext >> 12) & 7);
        let xval = if ext & 0x8000 != 0 { self.a(xreg) } else { self.d[xreg] };
        let index = if ext & 0x0800 != 0 { xval } else { (xval as i16) as i32 as u32 };
        base.wrapping_add(disp).wrapping_add(index)
    }

    /// Read a value of size `size` from a resolved EA.
    #[inline(always)]
    pub(crate) fn read_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        ea: ResolvedEa,
        size: Size,
    ) -> Result<u32, AddressError> {
        match ea {
            ResolvedEa::DataReg(r) => Ok(self.d[r] & size.mask()),
            ResolvedEa::AddrReg(r) => Ok(self.a(r) & size.mask()),
            ResolvedEa::Immediate(v) => Ok(v & size.mask()),
            ResolvedEa::Memory(addr) => match size {
                Size::Byte => Ok(u32::from(self.read_byte(bus, addr))),
                Size::Word => Ok(u32::from(self.read_word(bus, addr)?)),
                Size::Long => self.read_long(bus, addr),
            },
            ResolvedEa::ProgramMemory(addr) => match size {
                Size::Byte => Ok(u32::from(self.read_program_byte(bus, addr))),
                Size::Word => Ok(u32::from(self.read_program_word(bus, addr)?)),
                Size::Long => self.read_program_long(bus, addr),
            },
        }
    }

    /// Write a value of size `size` to a resolved EA: a long's low word first, as after a read
    /// of the same address.
    #[inline(always)]
    pub(crate) fn write_ea<B: Bus>(
        &mut self,
        bus: &mut B,
        ea: ResolvedEa,
        size: Size,
        val: u32,
    ) -> Result<(), AddressError> {
        match ea {
            ResolvedEa::DataReg(r) => {
                self.d[r] = (self.d[r] & !size.mask()) | (val & size.mask());
                Ok(())
            }
            ResolvedEa::AddrReg(r) => {
                // Writes to address registers always sign-extend word values to 32 bits.
                let v = match size {
                    Size::Word => (val as i16) as i32 as u32,
                    _ => val,
                };
                self.set_a(r, v);
                Ok(())
            }
            ResolvedEa::Memory(addr) => match size {
                Size::Byte => {
                    self.write_byte(bus, addr, val as u8);
                    Ok(())
                }
                Size::Word => self.write_word(bus, addr, val as u16),
                Size::Long => self.write_long_low_first(bus, addr, val),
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
        1 => !matches!(size, Size::Byte), // An cannot be accessed as Byte.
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
