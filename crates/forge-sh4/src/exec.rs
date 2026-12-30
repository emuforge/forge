//! SH-4 block executor and exact single-instruction stepper.
//!
//! Executes decoded blocks from [`crate::code::Code`] in a single dispatch loop
//! parameterized by zero-cost [`Mode`] (`Plain`, `Trace`, `Trial`), plus
//! [`Sh4::step_one`] for exact instruction-by-instruction execution with
//! architectural `in_delay_slot` / `delayed_pc` state.

use crate::{
    Bus, Sh4, TraceLine,
    cache::halfwords_32,
    code::{BLOCK_SELF_WORK_LOOP, Block, Code, Dec, block_mode, decode, is_slot_illegal, sys},
    exc, fpscr,
    mmu::MmuFault,
    sr,
};

/// Decoded SH-4 operation kind.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum K {
    // Integer ALU / data
    Mov,
    MovI,
    MovA,
    Add,
    AddI,
    AddC,
    AddV,
    Sub,
    SubC,
    SubV,
    Neg,
    NegC,
    And,
    AndI,
    Or,
    OrI,
    Xor,
    XorI,
    Not,
    Tst,
    TstI,
    SwapB,
    SwapW,
    Xtrct,
    ExtSB,
    ExtSW,
    ExtUB,
    ExtUW,
    CmpEq,
    CmpEqI,
    CmpHs,
    CmpGe,
    CmpHi,
    CmpGt,
    CmpPl,
    CmpPz,
    CmpStr,
    Dt,
    MovT,
    RotL,
    RotR,
    RotCL,
    RotCR,
    ShAL,
    ShAR,
    ShLL,
    ShLR,
    ShLLn,
    ShLRn,
    ShAD,
    ShLD,
    MulL,
    MulU,
    MulS,
    DMulU,
    DMulS,
    MacL,
    MacW,
    Div0U,
    Div0S,
    Div1,
    ClrT,
    SetT,
    ClrS,
    SetS,
    ClrMac,
    Nop,
    Pref,
    CacheOp,
    MovCa,
    Ldtlb,

    // Integer loads
    LdB,
    LdW,
    LdL,
    LdBP,
    LdWP,
    LdLP,
    LdBX,
    LdWX,
    LdLX,
    LdBG,
    LdWG,
    LdLG,
    LdWC,
    LdLC,

    // Integer stores
    StB,
    StW,
    StL,
    StBD,
    StWD,
    StLD,
    StBX,
    StWX,
    StLX,
    StBG,
    StWG,
    StLG,

    // GBR byte read-modify-write & TAS.B
    TstB,
    AndB,
    OrB,
    XorB,
    Tas,

    // Control / system registers
    Stc,
    StcM,
    Ldc,
    LdcM,
    LdcSr,
    LdcMSr,
    LdsFpscr,
    LdsMFpscr,

    // FPU arithmetic / compare / convert / vector / special
    FAddS,
    FAddD,
    FSubS,
    FSubD,
    FMulS,
    FMulD,
    FDivS,
    FDivD,
    FCmpEqS,
    FCmpEqD,
    FCmpGtS,
    FCmpGtD,
    FMac,
    FNeg,
    FAbs,
    FSqrtS,
    FSqrtD,
    FSrra,
    FLdi0,
    FLdi1,
    FSts,
    FLds,
    FloatS,
    FloatD,
    FTrcS,
    FTrcD,
    FCnvSd,
    FCnvDs,
    FIpr,
    FTrv,
    FSca,
    FSchg,
    FRchg,

    // FPU moves / loads / stores (32-bit SZ=0 and 64-bit SZ=1)
    FMovReg32,
    FMovReg64,
    FMovLoad32,
    FMovLoad64,
    FMovLoadPost32,
    FMovLoadPost64,
    FMovLoadIdx32,
    FMovLoadIdx64,
    FMovStore32,
    FMovStore64,
    FMovStorePre32,
    FMovStorePre64,
    FMovStoreIdx32,
    FMovStoreIdx64,

    // Control flow & delay-slot helpers
    Bt,
    Bf,
    Bts,
    Bfs,
    BtLatched,
    BfLatched,
    TstBt,
    TstBf,
    TstIBt,
    TstIBf,
    DtBf,
    CmpEqBt,
    CmpEqBf,
    CmpEqIBt,
    CmpEqIBf,
    CmpGtBt,
    CmpGtBf,
    CmpGeBt,
    CmpGeBf,
    CmpHiBt,
    CmpHiBf,
    CmpHsBt,
    CmpHsBf,
    CmpPzBt,
    CmpPzBf,
    CmpPlBt,
    CmpPlBf,
    FCmpEqSBt,
    FCmpEqSBf,
    FCmpGtSBt,
    FCmpGtSBf,
    Jmp,
    JmpReg,
    JmpLatched,
    Rts,
    Rte,
    RteSr,
    LatchT,
    LatchR,
    LatchPr,
    LatchSpc,
    SetPr,
    Trapa,
    Sleep,
    Illegal,
    SlotIllegal,
    FpuDisabled,
    SlotFpuDisabled,
    StepFallback,
    End,
}

/// How a decoded block exited.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Exited to a dynamic target, fallthrough, exception, or SMC invalidation.
    Other,
    /// Took a fixed-target branch that may form a tight spin loop.
    Loop,
}

/// Zero-cost execution mode selector for [`Sh4::exec`].
pub trait Mode {
    /// Emits a [`TraceLine`] before each architectural instruction.
    const TRACE: bool;
    /// Watches writes to detect whether a loop iteration mutated memory.
    const TRIAL: bool;
}

/// Normal fast execution.
pub struct Plain;
/// Instruction tracing execution.
pub struct Trace;
/// Idle-loop trial iteration execution.
pub struct Trial;

impl Mode for Plain {
    const TRACE: bool = false;
    const TRIAL: bool = false;
}
impl Mode for Trace {
    const TRACE: bool = true;
    const TRIAL: bool = false;
}
impl Mode for Trial {
    const TRACE: bool = false;
    const TRIAL: bool = true;
}

/// Whether `k` is a branch placed after its hoisted delay slot.
#[inline]
const fn is_delayed(k: K) -> bool {
    matches!(
        k,
        K::Bts
            | K::Bfs
            | K::BtLatched
            | K::BfLatched
            | K::Jmp
            | K::JmpReg
            | K::JmpLatched
            | K::Rts
            | K::Rte
    )
}

/// Precomputed direct-RAM fast-path parameters hoisted once per block in [`Sh4::exec`].
#[derive(Clone, Copy)]
struct RamFast {
    base: u32,
    area: u32,
    mask: usize,
    va_lo: u32,
    va_span: u32,
    sq_ok: bool,
}

impl Sh4 {
    /// Computes direct-RAM fast-path parameters valid for the current `MMUCR`/`SR`/`CCR` state.
    #[inline(always)]
    fn ram_fast<B: Bus>(&self, bus: &B) -> RamFast {
        let base = bus.ram_base();
        let area = bus.ram_area_size();
        let len = bus.ram().len();
        let mask = if len >= 8 && len.is_power_of_two() { len - 1 } else { 0 };
        let priv_md = (self.sr & sr::MD) != 0;
        let sq_ok = priv_md || (self.mmu.mmucr & crate::mmu::mmucr::SQMD) == 0;
        #[cfg(test)]
        if self.flat_mem {
            return RamFast { base, area, mask: 0, va_lo: 0, va_span: 0, sq_ok: false };
        }
        let (va_lo, va_span) = if mask == 0 {
            (0, 0)
        } else if self.mmu.enabled() {
            if priv_md { (0x8000_0000, 0x4000_0000) } else { (0, 0) }
        } else if self.cache.ocram_enabled() && base.saturating_add(area) > 0x1C00_0000 {
            (0x8000_0000, 0x4000_0000)
        } else {
            (0, 0xE000_0000)
        };
        RamFast { base, area, mask, va_lo, va_span, sq_ok }
    }

    #[inline(always)]
    fn fast_r8<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        rf: RamFast,
        cyc: u8,
    ) -> Result<u8, MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = (va & 0x1FFF_FFFF).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                if let Some(&b) = bus.ram().get(off) {
                    return Ok(b);
                }
            }
        }
        self.mem_read_slow(bus, va, 1, self.cycles.wrapping_add(u64::from(cyc))).map(|v| v as u8)
    }

    #[inline(always)]
    fn fast_r16<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        rf: RamFast,
        cyc: u8,
    ) -> Result<u16, MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = ((va & 0x1FFF_FFFF) & !1).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                if let Some(s) = bus.ram().get(off..off + 2) {
                    return Ok(u16::from_le_bytes([s[0], s[1]]));
                }
            }
        }
        self.mem_read_slow(bus, va, 2, self.cycles.wrapping_add(u64::from(cyc))).map(|v| v as u16)
    }

    #[inline(always)]
    fn fast_r32<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        rf: RamFast,
        cyc: u8,
    ) -> Result<u32, MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = ((va & 0x1FFF_FFFF) & !3).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                if let Some(s) = bus.ram().get(off..off + 4) {
                    return Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
                }
            }
        }
        self.mem_read_slow(bus, va, 4, self.cycles.wrapping_add(u64::from(cyc))).map(|v| v as u32)
    }

    #[inline(always)]
    fn fast_r64<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        rf: RamFast,
        cyc: u8,
    ) -> Result<u64, MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = ((va & 0x1FFF_FFFF) & !3).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                if let Some(s) = bus.ram().get(off..off + 8) {
                    return Ok(u64::from_le_bytes([
                        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                    ]));
                }
            }
        }
        self.mem_read_slow(bus, va, 8, self.cycles.wrapping_add(u64::from(cyc)))
    }

    #[inline(always)]
    fn fast_w8<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u8,
        rf: &mut RamFast,
        cyc: u8,
    ) -> Result<(), MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = (va & 0x1FFF_FFFF).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                if let Some(slot) = bus.ram_mut().get_mut(off) {
                    if M::TRIAL && *slot != val {
                        self.spin.changed = true;
                    }
                    *slot = val;
                    self.invalidate_smc_ram(off as u32, 1);
                    return Ok(());
                }
            }
        }
        let r = self.mem_write_slow(
            bus,
            va,
            1,
            u64::from(val),
            self.cycles.wrapping_add(u64::from(cyc)),
        );
        *rf = self.ram_fast(bus);
        r
    }

    #[inline(always)]
    fn fast_w16<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u16,
        rf: &mut RamFast,
        cyc: u8,
    ) -> Result<(), MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = ((va & 0x1FFF_FFFF) & !1).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                let bytes = val.to_le_bytes();
                if let Some(s) = bus.ram_mut().get_mut(off..off + 2) {
                    if M::TRIAL && s != bytes {
                        self.spin.changed = true;
                    }
                    s.copy_from_slice(&bytes);
                    self.invalidate_smc_ram(off as u32, 2);
                    return Ok(());
                }
            }
        }
        let r = self.mem_write_slow(
            bus,
            va,
            2,
            u64::from(val),
            self.cycles.wrapping_add(u64::from(cyc)),
        );
        *rf = self.ram_fast(bus);
        r
    }

    #[inline(always)]
    fn fast_w32<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u32,
        rf: &mut RamFast,
        cyc: u8,
    ) -> Result<(), MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = ((va & 0x1FFF_FFFF) & !3).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                let bytes = val.to_le_bytes();
                if let Some(s) = bus.ram_mut().get_mut(off..off + 4) {
                    if M::TRIAL && s != bytes {
                        self.spin.changed = true;
                    }
                    s.copy_from_slice(&bytes);
                    self.invalidate_smc_ram(off as u32, 4);
                    return Ok(());
                }
            }
        }
        if (va & 0xFC00_0000) == 0xE000_0000 && rf.sq_ok {
            if M::TRIAL {
                self.spin.changed = true;
            }
            self.cache.sq.write_le(va, 4, u64::from(val));
            return Ok(());
        }
        let r = self.mem_write_slow(
            bus,
            va,
            4,
            u64::from(val),
            self.cycles.wrapping_add(u64::from(cyc)),
        );
        *rf = self.ram_fast(bus);
        r
    }

    #[inline(always)]
    fn fast_w64<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u64,
        rf: &mut RamFast,
        cyc: u8,
    ) -> Result<(), MmuFault> {
        if va.wrapping_sub(rf.va_lo) < rf.va_span {
            let raw_off = ((va & 0x1FFF_FFFF) & !3).wrapping_sub(rf.base);
            if raw_off < rf.area {
                let off = (raw_off as usize) & rf.mask;
                let bytes = val.to_le_bytes();
                if let Some(s) = bus.ram_mut().get_mut(off..off + 8) {
                    if M::TRIAL && s != bytes {
                        self.spin.changed = true;
                    }
                    s.copy_from_slice(&bytes);
                    self.invalidate_smc_ram(off as u32, 8);
                    return Ok(());
                }
            }
        }
        if (va & 0xFC00_0000) == 0xE000_0000 && rf.sq_ok {
            if M::TRIAL {
                self.spin.changed = true;
            }
            self.cache.sq.write_le(va, 8, val);
            return Ok(());
        }
        let r = self.mem_write_slow(bus, va, 8, val, self.cycles.wrapping_add(u64::from(cyc)));
        *rf = self.ram_fast(bus);
        r
    }

    /// Cold path for 32-byte line SMC invalidation after the L1 4 KiB page check hits.
    #[cold]
    #[inline(never)]
    fn invalidate_smc_lines(&mut self, off: u32, size: u32) {
        let line = (off >> 5) as usize;
        if let Some(&mask) = self.cache.code_lines.get(line)
            && (mask & halfwords_32(off, size)) != 0
        {
            self.drop_code();
            return;
        }
        let end_off = off.saturating_add(size.saturating_sub(1));
        let end_line = (end_off >> 5) as usize;
        if end_line > line {
            for l in (line + 1)..=end_line {
                if self.cache.code_lines.get(l).copied().unwrap_or(0) != 0 {
                    self.drop_code();
                    return;
                }
            }
        }
    }

    /// Fast inline SMC check for a write at RAM byte offset `off` (`< ram.len()`).
    #[inline(always)]
    fn invalidate_smc_ram(&mut self, off: u32, size: u32) {
        let page = (off >> 12) as usize;
        let hit0 = self.cache.code_pages.get(page).copied().unwrap_or(0) != 0;
        let hit1 = size > 4
            && (off & 0xFFF) > 0xFF8
            && self.cache.code_pages.get(page + 1).copied().unwrap_or(0) != 0;
        if hit0 || hit1 {
            self.invalidate_smc_lines(off, size);
        }
    }

    /// Marks decoded code stale if a write to physical range `[phys, phys+size)`
    /// overlaps any decoded RAM halfword.
    #[inline(always)]
    pub(crate) fn invalidate_smc_phys<B: Bus>(&mut self, bus: &B, phys: u32, size: u32) {
        if self.cache.code_pages.is_empty() {
            return;
        }
        let raw_off = phys.wrapping_sub(bus.ram_base());
        let ram_len = bus.ram().len() as u32;
        if ram_len == 0 || raw_off >= bus.ram_area_size() {
            return;
        }
        let off = if ram_len.is_power_of_two() { raw_off & (ram_len - 1) } else { raw_off };
        if off >= ram_len {
            return;
        }
        let page = (off >> 12) as usize;
        let end_off = off.saturating_add(size.saturating_sub(1));
        let end_page = (end_off >> 12) as usize;
        if page == end_page && self.cache.code_pages.get(page).copied().unwrap_or(0) == 0 {
            return;
        }
        self.invalidate_smc_lines(off, size);
    }

    // -------------------------------------------------------------------------
    // Memory Access Helpers (Little-Endian, OCRAM, SQ, MMU, On-Chip, RAM, Bus)
    // -------------------------------------------------------------------------

    #[inline(always)]
    pub(crate) fn mem_read_u8<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        at: u64,
    ) -> Result<u8, MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            return Ok(bus.read_u8(va, at));
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                return Ok(self.cache.read_ocram(va, 1) as u8);
            }
            let phys = va & 0x1FFF_FFFF;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram = bus.ram();
            if raw_off < bus.ram_area_size() && !ram.is_empty() {
                let off = if ram.len().is_power_of_two() {
                    (raw_off as usize) & (ram.len() - 1)
                } else {
                    raw_off as usize
                };
                if let Some(&b) = ram.get(off) {
                    return Ok(b);
                }
            }
            if phys >= 0x1F00_0000 {
                self.spin.limit = self.spin.limit.min(self.onchip.stable_until(phys));
                return Ok(self.onchip_read(bus, phys, 1, at) as u8);
            }
            self.spin.limit = self.spin.limit.min(bus.stable_until(phys, at));
            return Ok(bus.read_u8(phys, at));
        }
        self.mem_read_slow(bus, va, 1, at).map(|v| v as u8)
    }

    #[inline(always)]
    pub(crate) fn mem_read_u16<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        at: u64,
    ) -> Result<u16, MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            return Ok(bus.read_u16(va, at));
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                return Ok(self.cache.read_ocram(va, 2) as u16);
            }
            let phys = (va & 0x1FFF_FFFF) & !1;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram = bus.ram();
            if raw_off < bus.ram_area_size() && !ram.is_empty() {
                let off = if ram.len().is_power_of_two() {
                    (raw_off as usize) & (ram.len() - 1)
                } else {
                    raw_off as usize
                };
                if let Some(s) = ram.get(off..off.wrapping_add(2)) {
                    return Ok(u16::from_le_bytes([s[0], s[1]]));
                }
            }
            if phys >= 0x1F00_0000 {
                self.spin.limit = self.spin.limit.min(self.onchip.stable_until(phys));
                return Ok(self.onchip_read(bus, phys, 2, at) as u16);
            }
            self.spin.limit = self.spin.limit.min(bus.stable_until(phys, at));
            return Ok(bus.read_u16(phys, at));
        }
        self.mem_read_slow(bus, va, 2, at).map(|v| v as u16)
    }

    #[inline(always)]
    pub(crate) fn mem_read_u32<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        at: u64,
    ) -> Result<u32, MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            return Ok(bus.read_u32(va, at));
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                return Ok(self.cache.read_ocram(va, 4) as u32);
            }
            let phys = (va & 0x1FFF_FFFF) & !3;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram = bus.ram();
            if raw_off < bus.ram_area_size() && !ram.is_empty() {
                let off = if ram.len().is_power_of_two() {
                    (raw_off as usize) & (ram.len() - 1)
                } else {
                    raw_off as usize
                };
                if let Some(s) = ram.get(off..off.wrapping_add(4)) {
                    return Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
                }
            }
            if phys >= 0x1F00_0000 {
                self.spin.limit = self.spin.limit.min(self.onchip.stable_until(phys));
                return Ok(self.onchip_read(bus, phys, 4, at));
            }
            self.spin.limit = self.spin.limit.min(bus.stable_until(phys, at));
            return Ok(bus.read_u32(phys, at));
        }
        self.mem_read_slow(bus, va, 4, at).map(|v| v as u32)
    }

    #[inline(always)]
    pub(crate) fn mem_read_u64<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        at: u64,
    ) -> Result<u64, MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            return Ok(bus.read_u64(va, at));
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                return Ok(self.cache.read_ocram(va, 8));
            }
            let phys = (va & 0x1FFF_FFFF) & !3;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram = bus.ram();
            if raw_off < bus.ram_area_size() && !ram.is_empty() {
                let off = if ram.len().is_power_of_two() {
                    (raw_off as usize) & (ram.len() - 1)
                } else {
                    raw_off as usize
                };
                if let Some(s) = ram.get(off..off.wrapping_add(8)) {
                    return Ok(u64::from_le_bytes([
                        s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                    ]));
                }
            }
            if phys >= 0x1F00_0000 {
                self.spin.limit = self.spin.limit.min(self.onchip.stable_until(phys));
                let lo = u64::from(self.onchip_read(bus, phys, 4, at));
                let hi = u64::from(self.onchip_read(bus, phys.wrapping_add(4), 4, at));
                return Ok(lo | (hi << 32));
            }
            self.spin.limit = self.spin.limit.min(bus.stable_until(phys, at));
            return Ok(bus.read_u64(phys, at));
        }
        self.mem_read_slow(bus, va, 8, at)
    }

    #[cold]
    #[inline(never)]
    fn mem_read_slow<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        size: u32,
        at: u64,
    ) -> Result<u64, MmuFault> {
        // OCRAM bypasses MMU even when MMUCR.AT == 1.
        if self.cache.ocram_enabled() && (0x7C00_0000..0x8000_0000).contains(&va) {
            return Ok(self.cache.read_ocram(va, size));
        }
        if va >= 0xE000_0000 {
            let priv_mode = (self.sr & sr::MD) != 0;
            if (0xE000_0000..0xE400_0000).contains(&va) {
                if !priv_mode && (self.mmu.mmucr & crate::mmu::mmucr::SQMD) != 0 {
                    self.mmu.tea = va;
                    return Err(MmuFault { expevt: exc::ADDR_ERR_READ, addr: va, vector: 0x100 });
                }
                return Ok(self.cache.sq.read_le(va, size));
            }
            if !priv_mode && self.mmu.enabled() {
                self.mmu.tea = va;
                return Err(MmuFault { expevt: exc::ADDR_ERR_READ, addr: va, vector: 0x100 });
            }
            if va >= 0xFF00_0000 {
                self.spin.limit = self.spin.limit.min(self.onchip.stable_until(va));
                return Ok(u64::from(self.onchip_read(bus, va, size, at)));
            }
            if matches!(va >> 24, 0xF2 | 0xF3 | 0xF6 | 0xF7) {
                return Ok(u64::from(self.mmu.read_array(va)));
            }
            // IC/OC memory-mapped cache arrays (0xF0..0xF1, 0xF4..0xF5).
            return Ok(0);
        }

        let align_mask = if size == 8 { !3 } else { !(size - 1) };
        let phys = if self.mmu.enabled() {
            let priv_mode = (self.sr & sr::MD) != 0;
            self.mmu.translate_data(va, false, priv_mode)? & align_mask
        } else {
            (va & 0x1FFF_FFFF) & align_mask
        };

        if phys >= 0x1F00_0000 {
            self.spin.limit = self.spin.limit.min(self.onchip.stable_until(phys));
            if size == 8 {
                let lo = u64::from(self.onchip_read(bus, phys, 4, at));
                let hi = u64::from(self.onchip_read(bus, phys.wrapping_add(4), 4, at));
                return Ok(lo | (hi << 32));
            }
            return Ok(u64::from(self.onchip_read(bus, phys, size, at)));
        }
        let raw_off = phys.wrapping_sub(bus.ram_base());
        let ram = bus.ram();
        if raw_off < bus.ram_area_size() && !ram.is_empty() {
            let off = if ram.len().is_power_of_two() {
                (raw_off as usize) & (ram.len() - 1)
            } else {
                raw_off as usize
            };
            if let Some(s) = ram.get(off..off.wrapping_add(size as usize)) {
                return Ok(match size {
                    1 => u64::from(s[0]),
                    2 => u64::from(u16::from_le_bytes([s[0], s[1]])),
                    4 => u64::from(u32::from_le_bytes([s[0], s[1], s[2], s[3]])),
                    _ => u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]),
                });
            }
        }
        self.spin.limit = self.spin.limit.min(bus.stable_until(phys, at));
        Ok(match size {
            1 => u64::from(bus.read_u8(phys, at)),
            2 => u64::from(bus.read_u16(phys, at)),
            4 => u64::from(bus.read_u32(phys, at)),
            _ => bus.read_u64(phys, at),
        })
    }

    #[inline(always)]
    pub(crate) fn mem_write_u8<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u8,
        at: u64,
    ) -> Result<(), MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            bus.write_u8(va, val, at);
            return Ok(());
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                if M::TRIAL {
                    self.spin.changed = true;
                }
                self.cache.write_ocram(va, 1, u64::from(val));
                return Ok(());
            }
            let phys = va & 0x1FFF_FFFF;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram_area = bus.ram_area_size();
            if raw_off < ram_area {
                let ram = bus.ram_mut();
                if !ram.is_empty() {
                    let off = if ram.len().is_power_of_two() {
                        (raw_off as usize) & (ram.len() - 1)
                    } else {
                        raw_off as usize
                    };
                    if let Some(slot) = ram.get_mut(off) {
                        if M::TRIAL && *slot != val {
                            self.spin.changed = true;
                        }
                        *slot = val;
                        self.invalidate_smc_ram(off as u32, 1);
                        return Ok(());
                    }
                }
            }
            self.spin.changed = true;
            if phys >= 0x1F00_0000 {
                self.onchip_write(bus, phys, 1, u32::from(val), at);
                return Ok(());
            }
            bus.write_u8(phys, val, at);
            self.check_interrupts();
            return Ok(());
        }
        self.mem_write_slow(bus, va, 1, u64::from(val), at)
    }

    #[inline(always)]
    pub(crate) fn mem_write_u16<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u16,
        at: u64,
    ) -> Result<(), MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            bus.write_u16(va, val, at);
            return Ok(());
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                if M::TRIAL {
                    self.spin.changed = true;
                }
                self.cache.write_ocram(va, 2, u64::from(val));
                return Ok(());
            }
            let phys = (va & 0x1FFF_FFFF) & !1;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram_area = bus.ram_area_size();
            if raw_off < ram_area {
                let ram = bus.ram_mut();
                if !ram.is_empty() {
                    let off = if ram.len().is_power_of_two() {
                        (raw_off as usize) & (ram.len() - 1)
                    } else {
                        raw_off as usize
                    };
                    let bytes = val.to_le_bytes();
                    if let Some(s) = ram.get_mut(off..off.wrapping_add(2)) {
                        if M::TRIAL && s != bytes {
                            self.spin.changed = true;
                        }
                        s.copy_from_slice(&bytes);
                        self.invalidate_smc_ram(off as u32, 2);
                        return Ok(());
                    }
                }
            }
            self.spin.changed = true;
            if phys >= 0x1F00_0000 {
                self.onchip_write(bus, phys, 2, u32::from(val), at);
                return Ok(());
            }
            bus.write_u16(phys, val, at);
            self.check_interrupts();
            return Ok(());
        }
        self.mem_write_slow(bus, va, 2, u64::from(val), at)
    }

    #[inline(always)]
    pub(crate) fn mem_write_u32<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u32,
        at: u64,
    ) -> Result<(), MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            bus.write_u32(va, val, at);
            return Ok(());
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                if M::TRIAL {
                    self.spin.changed = true;
                }
                self.cache.write_ocram(va, 4, u64::from(val));
                return Ok(());
            }
            let phys = (va & 0x1FFF_FFFF) & !3;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram_area = bus.ram_area_size();
            if raw_off < ram_area {
                let ram = bus.ram_mut();
                if !ram.is_empty() {
                    let off = if ram.len().is_power_of_two() {
                        (raw_off as usize) & (ram.len() - 1)
                    } else {
                        raw_off as usize
                    };
                    let bytes = val.to_le_bytes();
                    if let Some(s) = ram.get_mut(off..off.wrapping_add(4)) {
                        if M::TRIAL && s != bytes {
                            self.spin.changed = true;
                        }
                        s.copy_from_slice(&bytes);
                        self.invalidate_smc_ram(off as u32, 4);
                        return Ok(());
                    }
                }
            }
            self.spin.changed = true;
            if phys >= 0x1F00_0000 {
                self.onchip_write(bus, phys, 4, val, at);
                return Ok(());
            }
            bus.write_u32(phys, val, at);
            self.check_interrupts();
            return Ok(());
        }
        if (va & 0xFC00_0000) == 0xE000_0000
            && ((self.sr & sr::MD) != 0 || (self.mmu.mmucr & crate::mmu::mmucr::SQMD) == 0)
        {
            if M::TRIAL {
                self.spin.changed = true;
            }
            self.cache.sq.write_le(va, 4, u64::from(val));
            return Ok(());
        }
        self.mem_write_slow(bus, va, 4, u64::from(val), at)
    }

    #[inline(always)]
    pub(crate) fn mem_write_u64<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        va: u32,
        val: u64,
        at: u64,
    ) -> Result<(), MmuFault> {
        #[cfg(test)]
        if self.flat_mem {
            bus.write_u64(va, val, at);
            return Ok(());
        }
        let mmu_on = self.mmu.enabled();
        let p1_p2 = (va & 0xC000_0000) == 0x8000_0000;
        if (p1_p2 && (!mmu_on || (self.sr & sr::MD) != 0)) || (!mmu_on && va < 0xE000_0000) {
            if !p1_p2 && (va & 0xFC00_0000) == 0x7C00_0000 && self.cache.ocram_enabled() {
                if M::TRIAL {
                    self.spin.changed = true;
                }
                self.cache.write_ocram(va, 8, val);
                return Ok(());
            }
            let phys = (va & 0x1FFF_FFFF) & !3;
            let raw_off = phys.wrapping_sub(bus.ram_base());
            let ram_area = bus.ram_area_size();
            if raw_off < ram_area {
                let ram = bus.ram_mut();
                if !ram.is_empty() {
                    let off = if ram.len().is_power_of_two() {
                        (raw_off as usize) & (ram.len() - 1)
                    } else {
                        raw_off as usize
                    };
                    let bytes = val.to_le_bytes();
                    if let Some(s) = ram.get_mut(off..off.wrapping_add(8)) {
                        if M::TRIAL && s != bytes {
                            self.spin.changed = true;
                        }
                        s.copy_from_slice(&bytes);
                        self.invalidate_smc_ram(off as u32, 8);
                        return Ok(());
                    }
                }
            }
            self.spin.changed = true;
            if phys >= 0x1F00_0000 {
                self.onchip_write(bus, phys, 4, val as u32, at);
                self.onchip_write(bus, phys.wrapping_add(4), 4, (val >> 32) as u32, at);
                return Ok(());
            }
            bus.write_u64(phys, val, at);
            self.check_interrupts();
            return Ok(());
        }
        if (va & 0xFC00_0000) == 0xE000_0000
            && ((self.sr & sr::MD) != 0 || (self.mmu.mmucr & crate::mmu::mmucr::SQMD) == 0)
        {
            if M::TRIAL {
                self.spin.changed = true;
            }
            self.cache.sq.write_le(va, 8, val);
            return Ok(());
        }
        self.mem_write_slow(bus, va, 8, val, at)
    }

    #[cold]
    #[inline(never)]
    fn mem_write_slow<B: Bus>(
        &mut self,
        bus: &mut B,
        va: u32,
        size: u32,
        val: u64,
        at: u64,
    ) -> Result<(), MmuFault> {
        self.spin.changed = true;
        if self.cache.ocram_enabled() && (0x7C00_0000..0x8000_0000).contains(&va) {
            self.cache.write_ocram(va, size, val);
            return Ok(());
        }
        if va >= 0xE000_0000 {
            let priv_mode = (self.sr & sr::MD) != 0;
            if (0xE000_0000..0xE400_0000).contains(&va) {
                if !priv_mode && (self.mmu.mmucr & crate::mmu::mmucr::SQMD) != 0 {
                    self.mmu.tea = va;
                    return Err(MmuFault { expevt: exc::ADDR_ERR_WRITE, addr: va, vector: 0x100 });
                }
                self.cache.sq.write_le(va, size, val);
                return Ok(());
            }
            if !priv_mode && self.mmu.enabled() {
                self.mmu.tea = va;
                return Err(MmuFault { expevt: exc::ADDR_ERR_WRITE, addr: va, vector: 0x100 });
            }
            if va >= 0xFF00_0000 {
                self.onchip_write(bus, va, size, val as u32, at);
                return Ok(());
            }
            match va >> 24 {
                0xF0 | 0xF1 => {
                    // Instruction cache array write -> invalidate decoded code.
                    self.drop_code();
                }
                0xF2 | 0xF3 | 0xF6 | 0xF7 => {
                    self.mmu.write_array(va, val as u32);
                    self.drop_code();
                }
                _ => {
                    // Operand cache arrays (0xF4..0xF5): coherent memory model.
                }
            }
            return Ok(());
        }

        let align_mask = if size == 8 { !3 } else { !(size - 1) };
        let phys = if self.mmu.enabled() {
            let priv_mode = (self.sr & sr::MD) != 0;
            self.mmu.translate_data(va, true, priv_mode)? & align_mask
        } else {
            (va & 0x1FFF_FFFF) & align_mask
        };

        if phys >= 0x1F00_0000 {
            if size == 8 {
                self.onchip_write(bus, phys, 4, val as u32, at);
                self.onchip_write(bus, phys.wrapping_add(4), 4, (val >> 32) as u32, at);
            } else {
                self.onchip_write(bus, phys, size, val as u32, at);
            }
            return Ok(());
        }
        let raw_off = phys.wrapping_sub(bus.ram_base());
        let ram_area = bus.ram_area_size();
        if raw_off < ram_area {
            let ram = bus.ram_mut();
            if !ram.is_empty() {
                let off = if ram.len().is_power_of_two() {
                    (raw_off as usize) & (ram.len() - 1)
                } else {
                    raw_off as usize
                };
                if let Some(s) = ram.get_mut(off..off.wrapping_add(size as usize)) {
                    match size {
                        1 => s[0] = val as u8,
                        2 => s.copy_from_slice(&(val as u16).to_le_bytes()),
                        4 => s.copy_from_slice(&(val as u32).to_le_bytes()),
                        _ => s.copy_from_slice(&val.to_le_bytes()),
                    }
                    self.invalidate_smc_ram(off as u32, size);
                    return Ok(());
                }
            }
        }
        match size {
            1 => bus.write_u8(phys, val as u8, at),
            2 => bus.write_u16(phys, val as u16, at),
            4 => bus.write_u32(phys, val as u32, at),
            _ => bus.write_u64(phys, val, at),
        }
        self.check_interrupts();
        Ok(())
    }

    /// Executes `PREF @addr`: flushes Store Queue 0 or 1 when `addr` is in
    /// `0xE000_0000..=0xE3FF_FFFF`; otherwise a no-op (never faults outside SQ).
    #[inline]
    pub(crate) fn exec_pref<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        at: u64,
    ) -> Result<(), MmuFault> {
        if !(0xE000_0000..0xE400_0000).contains(&addr) {
            return Ok(());
        }
        let idx = ((addr >> 5) & 1) as usize;
        let phys = if self.mmu.enabled() {
            let priv_mode = (self.sr & sr::MD) != 0;
            self.mmu.translate_sq(addr, priv_mode)?
        } else {
            self.cache.sq.resolve_target(addr).1
        };
        let data = *self.cache.sq.queue(idx);
        self.spin.changed = true;
        bus.store_queue_burst(phys, &data, at);
        self.invalidate_smc_phys(bus, phys, 32);
        self.check_interrupts();
        Ok(())
    }

    // -------------------------------------------------------------------------
    // System / Control Register Helpers & Multiply-Accumulate / Divide
    // -------------------------------------------------------------------------

    #[inline]
    fn get_sys(&self, s: u8) -> u32 {
        match s {
            sys::SR => self.sr,
            sys::GBR => self.gbr,
            sys::VBR => self.vbr,
            sys::SSR => self.ssr,
            sys::SPC => self.spc,
            sys::SGR => self.sgr,
            sys::DBR => self.dbr,
            sys::MACH => self.mach,
            sys::MACL => self.macl,
            sys::PR => self.pr,
            sys::FPUL => self.fpul,
            sys::FPSCR => self.fpscr,
            _ => self.r_bank[usize::from(s & 7)],
        }
    }

    #[inline]
    fn set_sys(&mut self, s: u8, v: u32) {
        match s {
            sys::SR => self.set_sr(v),
            sys::GBR => self.gbr = v,
            sys::VBR => self.vbr = v,
            sys::SSR => self.ssr = v,
            sys::SPC => self.spc = v,
            sys::SGR => self.sgr = v,
            sys::DBR => self.dbr = v,
            sys::MACH => self.mach = v,
            sys::MACL => self.macl = v,
            sys::PR => self.pr = v,
            sys::FPUL => self.fpul = v,
            sys::FPSCR => self.set_fpscr(v),
            _ => self.r_bank[usize::from(s & 7)] = v,
        }
    }

    #[inline]
    fn div1(&mut self, n: usize, m: usize) {
        let old_q = (self.sr & sr::Q) != 0;
        let mm = (self.sr & sr::M) != 0;
        let new_q_bit = (self.r[n] >> 31) != 0;
        let shifted = (self.r[n] << 1) | (self.sr & sr::T);
        let (res, carry) = if old_q == mm {
            shifted.overflowing_sub(self.r[m])
        } else {
            shifted.overflowing_add(self.r[m])
        };
        self.r[n] = res;
        let q = new_q_bit ^ mm ^ carry;
        let t = q == mm;
        self.sr = (self.sr & !(sr::Q | sr::T)) | if q { sr::Q } else { 0 } | u32::from(t);
    }

    #[inline]
    fn mac(&self) -> i64 {
        ((u64::from(self.mach) << 32) | u64::from(self.macl)) as i64
    }

    #[inline]
    fn set_mac(&mut self, v: i64) {
        self.mach = ((v as u64) >> 32) as u32;
        self.macl = v as u32;
    }

    #[inline]
    fn mac_l(&mut self, a: u32, b: u32) {
        let p = i128::from(a as i32) * i128::from(b as i32);
        if (self.sr & sr::S) != 0 {
            const MAX_48: i128 = (1i128 << 47) - 1;
            const MIN_48: i128 = -(1i128 << 47);
            let acc = i128::from(self.mac());
            let sum = (acc + p).clamp(MIN_48, MAX_48) as i64;
            self.set_mac(sum);
        } else {
            self.set_mac(self.mac().wrapping_add(p as i64));
        }
    }

    #[inline]
    fn mac_w(&mut self, a: u16, b: u16) {
        let p = i32::from(a as i16) * i32::from(b as i16);
        if (self.sr & sr::S) != 0 {
            let (v, over) = (self.macl as i32).overflowing_add(p);
            if over {
                self.mach |= 1;
                self.macl = if p < 0 { 0x8000_0000 } else { 0x7FFF_FFFF };
            } else {
                self.macl = v as u32;
            }
        } else {
            self.set_mac(self.mac().wrapping_add(i64::from(p)));
        }
    }

    /// Leaves the block at `pc`, adding `cyc` cycles.
    #[inline(always)]
    fn leave(&mut self, pc: u32, cyc: u32, exit: Exit) -> Exit {
        self.pc = pc;
        self.cycles = self.cycles.wrapping_add(u64::from(cyc));
        exit
    }

    /// Exits early if a store wrote over decoded instructions (unless only its
    /// hoisted delayed branch remains).
    #[cold]
    #[inline(never)]
    fn leave_stale(&mut self, code: &Code, i: usize) -> Option<Exit> {
        let pc = code.pcs[i];
        if code.ops.get(i + 1).is_some_and(|o| is_delayed(o.k)) && code.pcs[i + 1] < pc {
            return None;
        }
        let cyc = u32::from(code.ops[i].cyc) + 1;
        Some(self.leave(pc.wrapping_add(2), cyc, Exit::Other))
    }

    #[cold]
    #[inline(never)]
    fn trace(&self, code: &Code, i: usize, line: &mut dyn FnMut(TraceLine)) {
        use K::*;
        let (ops, pcs) = (&code.ops, &code.pcs);
        let o = &ops[i];
        if is_delayed(o.k)
            || matches!(
                o.k,
                End | LatchT | LatchR | LatchPr | LatchSpc | SetPr | RteSr | StepFallback
            )
        {
            return;
        }
        let mut t = TraceLine {
            pc: pcs[i],
            sr: self.sr,
            r: self.r,
            pr: self.pr,
            cycles: self.cycles.wrapping_add(u64::from(o.cyc)),
        };
        if let Some(next) = ops.get(i + 1)
            && is_delayed(next.k)
        {
            line(TraceLine { pc: pcs[i + 1], ..t });
            t.cycles = t.cycles.wrapping_add(1);
        }
        line(t);
    }

    /// Out-of-line entry point for `Trace` and `Trial` modes.
    #[inline(never)]
    pub(crate) fn exec_apart<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        code: &Code,
        block: Block,
        limit: u64,
        line: &mut dyn FnMut(TraceLine),
    ) -> Exit {
        self.exec::<B, M>(bus, code, block, limit, line)
    }

    /// Runs one decoded block from `code`.
    #[allow(clippy::too_many_lines)]
    #[inline(always)]
    pub(crate) fn exec<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        code: &Code,
        block: Block,
        limit: u64,
        line: &mut dyn FnMut(TraceLine),
    ) -> Exit {
        let first = block.start as usize;
        let ops = &code.ops[first..first + usize::from(block.len)];
        let self_work_loop = !M::TRACE && !M::TRIAL && (block.flags & BLOCK_SELF_WORK_LOOP) != 0;
        let mut rf = self.ram_fast(bus);

        macro_rules! try_mem {
            ($expr:expr, $idx:expr, $cyc:expr) => {
                match $expr {
                    Ok(v) => v,
                    Err(fault) => {
                        let fpc = code.fault_pcs[first + $idx];
                        self.cycles = self.cycles.wrapping_add(u64::from($cyc));
                        self.raise_exception(fault.expevt, fault.vector, fpc);
                        return Exit::Other;
                    }
                }
            };
        }

        macro_rules! check_stale {
            ($idx:expr) => {
                if self.code_stale
                    && let Some(e) = self.leave_stale(code, first + $idx)
                {
                    return e;
                }
            };
        }

        macro_rules! branch_loop {
            ($lbl:lifetime, $target:expr, $cyc:expr) => {{
                let target = $target;
                let cyc = $cyc;
                if self_work_loop && target == block.pc {
                    self.cycles = self.cycles.wrapping_add(u64::from(cyc));
                    if self.cycles < limit && !self.attention && !bus.needs_jit_invalidation() {
                        continue $lbl;
                    }
                    self.pc = target;
                    return Exit::Loop;
                }
                return self.leave(target, cyc, Exit::Loop);
            }};
        }

        macro_rules! fused {
            ($lbl:lifetime, $o:expr, $cond:expr, $taken:expr) => {{
                let cond = $cond;
                self.set_t(cond);
                if cond == $taken {
                    let target = $o.imm;
                    branch_loop!($lbl, target & !1, u32::from($o.cyc) + 2 + (target & 1));
                }
            }};
        }

        'block: loop {
            for (idx, o) in ops.iter().enumerate() {
                if M::TRACE {
                    self.trace(code, first + idx, line);
                }
                let n = usize::from(o.n & 15);
                let m = usize::from(o.m & 15);
                let i = o.imm;

                match o.k {
                    // Integer ALU
                    K::Mov => self.r[n] = self.r[m],
                    K::MovI | K::MovA => self.r[n] = i,
                    K::Add => self.r[n] = self.r[n].wrapping_add(self.r[m]),
                    K::AddI => self.r[n] = self.r[n].wrapping_add(i),
                    K::AddC => {
                        let t = u64::from(self.sr & sr::T);
                        let v = u64::from(self.r[n]) + u64::from(self.r[m]) + t;
                        self.r[n] = v as u32;
                        self.set_t((v >> 32) != 0);
                    }
                    K::AddV => {
                        let (v, over) = (self.r[n] as i32).overflowing_add(self.r[m] as i32);
                        self.r[n] = v as u32;
                        self.set_t(over);
                    }
                    K::Sub => self.r[n] = self.r[n].wrapping_sub(self.r[m]),
                    K::SubC => {
                        let t = u64::from(self.sr & sr::T);
                        let v =
                            u64::from(self.r[n]).wrapping_sub(u64::from(self.r[m])).wrapping_sub(t);
                        self.r[n] = v as u32;
                        self.set_t(((v >> 32) & 1) != 0);
                    }
                    K::SubV => {
                        let (v, over) = (self.r[n] as i32).overflowing_sub(self.r[m] as i32);
                        self.r[n] = v as u32;
                        self.set_t(over);
                    }
                    K::Neg => self.r[n] = self.r[m].wrapping_neg(),
                    K::NegC => {
                        let t = u64::from(self.sr & sr::T);
                        let v = 0u64.wrapping_sub(u64::from(self.r[m])).wrapping_sub(t);
                        self.r[n] = v as u32;
                        self.set_t(((v >> 32) & 1) != 0);
                    }
                    K::And => self.r[n] &= self.r[m],
                    K::AndI => self.r[0] &= i,
                    K::Or => self.r[n] |= self.r[m],
                    K::OrI => self.r[0] |= i,
                    K::Xor => self.r[n] ^= self.r[m],
                    K::XorI => self.r[0] ^= i,
                    K::Not => self.r[n] = !self.r[m],
                    K::Tst => self.set_t((self.r[n] & self.r[m]) == 0),
                    K::TstI => self.set_t((self.r[0] & i) == 0),
                    K::SwapB => {
                        let v = self.r[m];
                        self.r[n] = (v & 0xFFFF_0000) | ((v & 0xFF) << 8) | ((v >> 8) & 0xFF);
                    }
                    K::SwapW => self.r[n] = self.r[m].rotate_left(16),
                    K::Xtrct => self.r[n] = (self.r[m] << 16) | (self.r[n] >> 16),
                    K::ExtSB => self.r[n] = i32::from(self.r[m] as i8) as u32,
                    K::ExtSW => self.r[n] = i32::from(self.r[m] as i16) as u32,
                    K::ExtUB => self.r[n] = self.r[m] & 0xFF,
                    K::ExtUW => self.r[n] = self.r[m] & 0xFFFF,
                    K::CmpEq => self.set_t(self.r[n] == self.r[m]),
                    K::CmpEqI => self.set_t(self.r[0] == i),
                    K::CmpHs => self.set_t(self.r[n] >= self.r[m]),
                    K::CmpGe => self.set_t((self.r[n] as i32) >= (self.r[m] as i32)),
                    K::CmpHi => self.set_t(self.r[n] > self.r[m]),
                    K::CmpGt => self.set_t((self.r[n] as i32) > (self.r[m] as i32)),
                    K::CmpPl => self.set_t((self.r[n] as i32) > 0),
                    K::CmpPz => self.set_t((self.r[n] as i32) >= 0),
                    K::CmpStr => {
                        let x = (self.r[n] ^ self.r[m]).to_le_bytes();
                        self.set_t(x.contains(&0));
                    }
                    K::Dt => {
                        self.r[n] = self.r[n].wrapping_sub(1);
                        self.set_t(self.r[n] == 0);
                    }
                    K::MovT => self.r[n] = self.sr & sr::T,
                    K::RotL => {
                        let v = self.r[n].rotate_left(1);
                        self.r[n] = v;
                        self.set_t((v & 1) != 0);
                    }
                    K::RotR => {
                        let bit = (self.r[n] & 1) != 0;
                        self.r[n] = self.r[n].rotate_right(1);
                        self.set_t(bit);
                    }
                    K::RotCL => {
                        let v = self.r[n];
                        let t = self.sr & sr::T;
                        self.r[n] = (v << 1) | t;
                        self.set_t((v >> 31) != 0);
                    }
                    K::RotCR => {
                        let v = self.r[n];
                        let t = self.sr & sr::T;
                        self.r[n] = (v >> 1) | (t << 31);
                        self.set_t((v & 1) != 0);
                    }
                    K::ShAL | K::ShLL => {
                        let bit = (self.r[n] >> 31) != 0;
                        self.r[n] <<= 1;
                        self.set_t(bit);
                    }
                    K::ShAR => {
                        let bit = (self.r[n] & 1) != 0;
                        self.r[n] = ((self.r[n] as i32) >> 1) as u32;
                        self.set_t(bit);
                    }
                    K::ShLR => {
                        let bit = (self.r[n] & 1) != 0;
                        self.r[n] >>= 1;
                        self.set_t(bit);
                    }
                    K::ShLLn => self.r[n] <<= i & 31,
                    K::ShLRn => self.r[n] >>= i & 31,
                    K::ShAD => {
                        let (v, s) = (self.r[n], self.r[m]);
                        self.r[n] = if (s as i32) >= 0 {
                            v << (s & 31)
                        } else if (s & 31) == 0 {
                            ((v as i32) >> 31) as u32
                        } else {
                            ((v as i32) >> (32 - (s & 31))) as u32
                        };
                    }
                    K::ShLD => {
                        let (v, s) = (self.r[n], self.r[m]);
                        self.r[n] = if (s as i32) >= 0 {
                            v << (s & 31)
                        } else if (s & 31) == 0 {
                            0
                        } else {
                            v >> (32 - (s & 31))
                        };
                    }
                    K::MulL => self.macl = self.r[n].wrapping_mul(self.r[m]),
                    K::MulU => self.macl = (self.r[n] & 0xFFFF) * (self.r[m] & 0xFFFF),
                    K::MulS => {
                        let a = self.r[n] as i16;
                        let b = self.r[m] as i16;
                        self.macl = (i32::from(a) * i32::from(b)) as u32;
                    }
                    K::DMulU => {
                        let v = u64::from(self.r[n]) * u64::from(self.r[m]);
                        self.set_mac(v as i64);
                    }
                    K::DMulS => {
                        let v = i64::from(self.r[n] as i32) * i64::from(self.r[m] as i32);
                        self.set_mac(v);
                    }
                    K::MacL => {
                        let a = try_mem!(self.fast_r32(bus, self.r[n], rf, o.cyc), idx, o.cyc);
                        let rn_new = self.r[n].wrapping_add(4);
                        let rm_addr = if n == m { rn_new } else { self.r[m] };
                        let b = try_mem!(self.fast_r32(bus, rm_addr, rf, o.cyc), idx, o.cyc);
                        self.r[n] = rn_new;
                        self.r[m] = rm_addr.wrapping_add(4);
                        self.mac_l(a, b);
                    }
                    K::MacW => {
                        let a = try_mem!(self.fast_r16(bus, self.r[n], rf, o.cyc), idx, o.cyc);
                        let rn_new = self.r[n].wrapping_add(2);
                        let rm_addr = if n == m { rn_new } else { self.r[m] };
                        let b = try_mem!(self.fast_r16(bus, rm_addr, rf, o.cyc), idx, o.cyc);
                        self.r[n] = rn_new;
                        self.r[m] = rm_addr.wrapping_add(2);
                        self.mac_w(a, b);
                    }
                    K::Div0U => self.sr &= !(sr::Q | sr::M | sr::T),
                    K::Div0S => {
                        let a = self.r[n] >> 31;
                        let b = self.r[m] >> 31;
                        self.sr =
                            (self.sr & !(sr::Q | sr::M | sr::T)) | (a << 8) | (b << 9) | (a ^ b);
                    }
                    K::Div1 => self.div1(n, m),
                    K::ClrT => self.sr &= !sr::T,
                    K::SetT => self.sr |= sr::T,
                    K::ClrS => self.sr &= !sr::S,
                    K::SetS => self.sr |= sr::S,
                    K::ClrMac => {
                        self.mach = 0;
                        self.macl = 0;
                    }
                    K::Nop | K::CacheOp => {}
                    K::Pref => {
                        let at = self.cycles.wrapping_add(u64::from(o.cyc));
                        try_mem!(self.exec_pref(bus, self.r[n], at), idx, o.cyc);
                        check_stale!(idx);
                    }
                    K::MovCa => {
                        try_mem!(
                            self.fast_w32::<B, M>(bus, self.r[n], self.r[0], &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::Ldtlb => {
                        self.mmu.ldtlb();
                        self.drop_code();
                    }

                    // Integer loads (sign-extended for B and W)
                    K::LdB => {
                        let v = try_mem!(
                            self.fast_r8(bus, self.r[m].wrapping_add(i), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[n] = i32::from(v as i8) as u32;
                    }
                    K::LdW => {
                        let v = try_mem!(
                            self.fast_r16(bus, self.r[m].wrapping_add(i), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[n] = i32::from(v as i16) as u32;
                    }
                    K::LdL => {
                        let v = try_mem!(
                            self.fast_r32(bus, self.r[m].wrapping_add(i), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[n] = v;
                    }
                    K::LdBP => {
                        let a = self.r[m];
                        let v = try_mem!(self.fast_r8(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[m] = a.wrapping_add(1);
                        self.r[n] = i32::from(v as i8) as u32;
                    }
                    K::LdWP => {
                        let a = self.r[m];
                        let v = try_mem!(self.fast_r16(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[m] = a.wrapping_add(2);
                        self.r[n] = i32::from(v as i16) as u32;
                    }
                    K::LdLP => {
                        let a = self.r[m];
                        let v = try_mem!(self.fast_r32(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[m] = a.wrapping_add(4);
                        self.r[n] = v;
                    }
                    K::LdBX => {
                        let a = self.r[m].wrapping_add(self.r[0]);
                        let v = try_mem!(self.fast_r8(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[n] = i32::from(v as i8) as u32;
                    }
                    K::LdWX => {
                        let a = self.r[m].wrapping_add(self.r[0]);
                        let v = try_mem!(self.fast_r16(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[n] = i32::from(v as i16) as u32;
                    }
                    K::LdLX => {
                        let a = self.r[m].wrapping_add(self.r[0]);
                        let v = try_mem!(self.fast_r32(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[n] = v;
                    }
                    K::LdBG => {
                        let v = try_mem!(
                            self.fast_r8(bus, self.gbr.wrapping_add(i), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[0] = i32::from(v as i8) as u32;
                    }
                    K::LdWG => {
                        let v = try_mem!(
                            self.fast_r16(bus, self.gbr.wrapping_add(i), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[0] = i32::from(v as i16) as u32;
                    }
                    K::LdLG => {
                        let v = try_mem!(
                            self.fast_r32(bus, self.gbr.wrapping_add(i), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[0] = v;
                    }
                    K::LdWC => {
                        let v = try_mem!(self.fast_r16(bus, i, rf, o.cyc), idx, o.cyc);
                        self.r[n] = i32::from(v as i16) as u32;
                    }
                    K::LdLC => {
                        let v = try_mem!(self.fast_r32(bus, i, rf, o.cyc), idx, o.cyc);
                        self.r[n] = v;
                    }

                    // Integer stores
                    K::StB => {
                        try_mem!(
                            self.fast_w8::<B, M>(
                                bus,
                                self.r[n].wrapping_add(i),
                                self.r[m] as u8,
                                &mut rf,
                                o.cyc
                            ),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StW => {
                        try_mem!(
                            self.fast_w16::<B, M>(
                                bus,
                                self.r[n].wrapping_add(i),
                                self.r[m] as u16,
                                &mut rf,
                                o.cyc
                            ),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StL => {
                        try_mem!(
                            self.fast_w32::<B, M>(
                                bus,
                                self.r[n].wrapping_add(i),
                                self.r[m],
                                &mut rf,
                                o.cyc
                            ),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StBD => {
                        let v = self.r[m] as u8;
                        let a = self.r[n].wrapping_sub(1);
                        try_mem!(self.fast_w8::<B, M>(bus, a, v, &mut rf, o.cyc), idx, o.cyc);
                        self.r[n] = a;
                        check_stale!(idx);
                    }
                    K::StWD => {
                        let v = self.r[m] as u16;
                        let a = self.r[n].wrapping_sub(2);
                        try_mem!(self.fast_w16::<B, M>(bus, a, v, &mut rf, o.cyc), idx, o.cyc);
                        self.r[n] = a;
                        check_stale!(idx);
                    }
                    K::StLD => {
                        let v = self.r[m];
                        let a = self.r[n].wrapping_sub(4);
                        try_mem!(self.fast_w32::<B, M>(bus, a, v, &mut rf, o.cyc), idx, o.cyc);
                        self.r[n] = a;
                        check_stale!(idx);
                    }
                    K::StBX => {
                        let a = self.r[n].wrapping_add(self.r[0]);
                        try_mem!(
                            self.fast_w8::<B, M>(bus, a, self.r[m] as u8, &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StWX => {
                        let a = self.r[n].wrapping_add(self.r[0]);
                        try_mem!(
                            self.fast_w16::<B, M>(bus, a, self.r[m] as u16, &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StLX => {
                        let a = self.r[n].wrapping_add(self.r[0]);
                        try_mem!(
                            self.fast_w32::<B, M>(bus, a, self.r[m], &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StBG => {
                        try_mem!(
                            self.fast_w8::<B, M>(
                                bus,
                                self.gbr.wrapping_add(i),
                                self.r[0] as u8,
                                &mut rf,
                                o.cyc
                            ),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StWG => {
                        try_mem!(
                            self.fast_w16::<B, M>(
                                bus,
                                self.gbr.wrapping_add(i),
                                self.r[0] as u16,
                                &mut rf,
                                o.cyc
                            ),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::StLG => {
                        try_mem!(
                            self.fast_w32::<B, M>(
                                bus,
                                self.gbr.wrapping_add(i),
                                self.r[0],
                                &mut rf,
                                o.cyc
                            ),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }

                    // GBR byte RMW & TAS.B
                    K::TstB => {
                        let v = try_mem!(
                            self.fast_r8(bus, self.gbr.wrapping_add(self.r[0]), rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.set_t((u32::from(v) & i) == 0);
                    }
                    K::AndB | K::OrB | K::XorB => {
                        let a = self.gbr.wrapping_add(self.r[0]);
                        let v = try_mem!(self.fast_r8(bus, a, rf, o.cyc), idx, o.cyc);
                        let res = match o.k {
                            K::AndB => v & (i as u8),
                            K::OrB => v | (i as u8),
                            _ => v ^ (i as u8),
                        };
                        try_mem!(self.fast_w8::<B, M>(bus, a, res, &mut rf, o.cyc), idx, o.cyc);
                        check_stale!(idx);
                    }
                    K::Tas => {
                        let a = self.r[n];
                        let v = try_mem!(self.fast_r8(bus, a, rf, o.cyc), idx, o.cyc);
                        try_mem!(
                            self.fast_w8::<B, M>(bus, a, v | 0x80, &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.set_t(v == 0);
                        check_stale!(idx);
                    }

                    // Control & System registers
                    K::Stc => self.r[n] = self.get_sys(o.m),
                    K::StcM => {
                        let v = self.get_sys(o.m);
                        let a = self.r[n].wrapping_sub(4);
                        try_mem!(self.fast_w32::<B, M>(bus, a, v, &mut rf, o.cyc), idx, o.cyc);
                        self.r[n] = a;
                        check_stale!(idx);
                    }
                    K::Ldc | K::LdcSr | K::LdsFpscr => self.set_sys(o.m, self.r[n]),
                    K::LdcM | K::LdcMSr | K::LdsMFpscr => {
                        let a = self.r[n];
                        let v = try_mem!(self.fast_r32(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[n] = a.wrapping_add(4);
                        self.set_sys(o.m, v);
                    }

                    // FPU arithmetic & vector ops
                    K::FAddS => self.fadd_s(n, m),
                    K::FAddD => self.fadd_d(n, m),
                    K::FSubS => self.fsub_s(n, m),
                    K::FSubD => self.fsub_d(n, m),
                    K::FMulS => self.fmul_s(n, m),
                    K::FMulD => self.fmul_d(n, m),
                    K::FDivS => self.fdiv_s(n, m),
                    K::FDivD => self.fdiv_d(n, m),
                    K::FCmpEqS => self.fcmp_eq_s(n, m),
                    K::FCmpEqD => self.fcmp_eq_d(n, m),
                    K::FCmpGtS => self.fcmp_gt_s(n, m),
                    K::FCmpGtD => self.fcmp_gt_d(n, m),
                    K::FMac => self.fmac(n, m),
                    K::FNeg => self.fr[n] ^= 0x8000_0000,
                    K::FAbs => self.fr[n] &= 0x7FFF_FFFF,
                    K::FSqrtS => self.fsqrt_s(n),
                    K::FSqrtD => self.fsqrt_d(n),
                    K::FSrra => self.fsrra(n),
                    K::FLdi0 => self.fr[n] = 0x0000_0000,
                    K::FLdi1 => self.fr[n] = 0x3F80_0000,
                    K::FSts => self.fr[n] = self.fpul,
                    K::FLds => self.fpul = self.fr[n],
                    K::FloatS => self.float_s(n),
                    K::FloatD => self.float_d(n),
                    K::FTrcS => self.ftrc_s(n),
                    K::FTrcD => self.ftrc_d(n),
                    K::FCnvSd => self.fcnvsd(n),
                    K::FCnvDs => self.fcnvds(n),
                    K::FIpr => self.fipr(n * 4, m * 4),
                    K::FTrv => self.ftrv(n * 4),
                    K::FSca => self.fsca(n),
                    K::FSchg => self.fpscr ^= fpscr::SZ,
                    K::FRchg => self.set_fpscr(self.fpscr ^ fpscr::FR),

                    // FPU moves / loads / stores
                    K::FMovReg32 => self.fr[n] = self.fr[m],
                    K::FMovReg64 => {
                        let v = self.pair_mem_bits(m);
                        self.set_pair_mem_bits(n, v);
                    }
                    K::FMovLoad32 => {
                        let v = try_mem!(self.fast_r32(bus, self.r[m], rf, o.cyc), idx, o.cyc);
                        self.fr[n] = v;
                    }
                    K::FMovLoad64 => {
                        let v = try_mem!(self.fast_r64(bus, self.r[m], rf, o.cyc), idx, o.cyc);
                        self.set_pair_mem_bits(n, v);
                    }
                    K::FMovLoadPost32 => {
                        let a = self.r[m];
                        let v = try_mem!(self.fast_r32(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[m] = a.wrapping_add(4);
                        self.fr[n] = v;
                    }
                    K::FMovLoadPost64 => {
                        let a = self.r[m];
                        let v = try_mem!(self.fast_r64(bus, a, rf, o.cyc), idx, o.cyc);
                        self.r[m] = a.wrapping_add(8);
                        self.set_pair_mem_bits(n, v);
                    }
                    K::FMovLoadIdx32 => {
                        let a = self.r[m].wrapping_add(self.r[0]);
                        let v = try_mem!(self.fast_r32(bus, a, rf, o.cyc), idx, o.cyc);
                        self.fr[n] = v;
                    }
                    K::FMovLoadIdx64 => {
                        let a = self.r[m].wrapping_add(self.r[0]);
                        let v = try_mem!(self.fast_r64(bus, a, rf, o.cyc), idx, o.cyc);
                        self.set_pair_mem_bits(n, v);
                    }
                    K::FMovStore32 => {
                        try_mem!(
                            self.fast_w32::<B, M>(bus, self.r[n], self.fr[m], &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::FMovStore64 => {
                        let v = self.pair_mem_bits(m);
                        try_mem!(
                            self.fast_w64::<B, M>(bus, self.r[n], v, &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::FMovStorePre32 => {
                        let a = self.r[n].wrapping_sub(4);
                        try_mem!(
                            self.fast_w32::<B, M>(bus, a, self.fr[m], &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        self.r[n] = a;
                        check_stale!(idx);
                    }
                    K::FMovStorePre64 => {
                        let a = self.r[n].wrapping_sub(8);
                        let v = self.pair_mem_bits(m);
                        try_mem!(self.fast_w64::<B, M>(bus, a, v, &mut rf, o.cyc), idx, o.cyc);
                        self.r[n] = a;
                        check_stale!(idx);
                    }
                    K::FMovStoreIdx32 => {
                        let a = self.r[n].wrapping_add(self.r[0]);
                        try_mem!(
                            self.fast_w32::<B, M>(bus, a, self.fr[m], &mut rf, o.cyc),
                            idx,
                            o.cyc
                        );
                        check_stale!(idx);
                    }
                    K::FMovStoreIdx64 => {
                        let a = self.r[n].wrapping_add(self.r[0]);
                        let v = self.pair_mem_bits(m);
                        try_mem!(self.fast_w64::<B, M>(bus, a, v, &mut rf, o.cyc), idx, o.cyc);
                        check_stale!(idx);
                    }

                    // Control flow
                    K::Bt | K::Bts => {
                        if (self.sr & sr::T) != 0 {
                            branch_loop!('block, i, u32::from(o.cyc) + u32::from(o.n));
                        }
                    }
                    K::Bf | K::Bfs => {
                        if (self.sr & sr::T) == 0 {
                            branch_loop!('block, i, u32::from(o.cyc) + u32::from(o.n));
                        }
                    }
                    K::TstBt => fused!('block, o, (self.r[n] & self.r[m]) == 0, true),
                    K::TstBf => fused!('block, o, (self.r[n] & self.r[m]) == 0, false),
                    K::TstIBt => fused!('block, o, (self.r[0] & u32::from(o.n)) == 0, true),
                    K::TstIBf => fused!('block, o, (self.r[0] & u32::from(o.n)) == 0, false),
                    K::DtBf => {
                        self.r[n] = self.r[n].wrapping_sub(1);
                        fused!('block, o, self.r[n] == 0, false);
                    }
                    K::CmpEqBt => fused!('block, o, self.r[n] == self.r[m], true),
                    K::CmpEqBf => fused!('block, o, self.r[n] == self.r[m], false),
                    K::CmpEqIBt => {
                        fused!('block, o, self.r[0] == i32::from(o.n as i8) as u32, true)
                    }
                    K::CmpEqIBf => {
                        fused!('block, o, self.r[0] == i32::from(o.n as i8) as u32, false)
                    }
                    K::CmpGtBt => fused!('block, o, (self.r[n] as i32) > (self.r[m] as i32), true),
                    K::CmpGtBf => fused!('block, o, (self.r[n] as i32) > (self.r[m] as i32), false),
                    K::CmpGeBt => fused!('block, o, (self.r[n] as i32) >= (self.r[m] as i32), true),
                    K::CmpGeBf => {
                        fused!('block, o, (self.r[n] as i32) >= (self.r[m] as i32), false)
                    }
                    K::CmpHiBt => fused!('block, o, self.r[n] > self.r[m], true),
                    K::CmpHiBf => fused!('block, o, self.r[n] > self.r[m], false),
                    K::CmpHsBt => fused!('block, o, self.r[n] >= self.r[m], true),
                    K::CmpHsBf => fused!('block, o, self.r[n] >= self.r[m], false),
                    K::CmpPzBt => fused!('block, o, (self.r[n] as i32) >= 0, true),
                    K::CmpPzBf => fused!('block, o, (self.r[n] as i32) >= 0, false),
                    K::CmpPlBt => fused!('block, o, (self.r[n] as i32) > 0, true),
                    K::CmpPlBf => fused!('block, o, (self.r[n] as i32) > 0, false),
                    K::FCmpEqSBt => {
                        let dn = self.fpu_dn();
                        let a = crate::fpu::flush_f32(f32::from_bits(self.fr[n]), dn);
                        let b = crate::fpu::flush_f32(f32::from_bits(self.fr[m]), dn);
                        fused!('block, o, a == b, true);
                    }
                    K::FCmpEqSBf => {
                        let dn = self.fpu_dn();
                        let a = crate::fpu::flush_f32(f32::from_bits(self.fr[n]), dn);
                        let b = crate::fpu::flush_f32(f32::from_bits(self.fr[m]), dn);
                        fused!('block, o, a == b, false);
                    }
                    K::FCmpGtSBt => {
                        let dn = self.fpu_dn();
                        let a = crate::fpu::flush_f32(f32::from_bits(self.fr[n]), dn);
                        let b = crate::fpu::flush_f32(f32::from_bits(self.fr[m]), dn);
                        fused!('block, o, a > b, true);
                    }
                    K::FCmpGtSBf => {
                        let dn = self.fpu_dn();
                        let a = crate::fpu::flush_f32(f32::from_bits(self.fr[n]), dn);
                        let b = crate::fpu::flush_f32(f32::from_bits(self.fr[m]), dn);
                        fused!('block, o, a > b, false);
                    }
                    K::BtLatched => {
                        if self.latch != 0 {
                            branch_loop!('block, i, u32::from(o.cyc) + u32::from(o.n));
                        }
                    }
                    K::BfLatched => {
                        if self.latch == 0 {
                            branch_loop!('block, i, u32::from(o.cyc) + u32::from(o.n));
                        }
                    }
                    K::Jmp => branch_loop!('block, i, u32::from(o.cyc) + u32::from(o.m)),
                    K::JmpReg => {
                        let target = self.r[n].wrapping_add(i);
                        return self.leave(target, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                    }
                    K::JmpLatched => {
                        let target = self.latch;
                        return self.leave(target, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                    }
                    K::Rts => {
                        let target = self.pr;
                        return self.leave(target, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                    }
                    K::Rte => {
                        let target = self.spc;
                        return self.leave(target, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                    }
                    K::RteSr => {
                        self.set_sr(self.ssr);
                        rf = self.ram_fast(bus);
                    }
                    K::LatchT => self.latch = self.sr & sr::T,
                    K::LatchR => self.latch = self.r[n].wrapping_add(i),
                    K::LatchPr => self.latch = self.pr,
                    K::LatchSpc => self.latch = self.spc,
                    K::SetPr => self.pr = i,
                    K::Trapa => {
                        let trap_pc = code.pcs[first + idx];
                        self.cycles = self.cycles.wrapping_add(u64::from(o.cyc) + 1);
                        if bus.on_trap(i as u8, self) {
                            return Exit::Other;
                        }
                        self.onchip.tra = i << 2;
                        self.raise_exception(exc::TRAP, 0x100, trap_pc.wrapping_add(2));
                        return Exit::Other;
                    }
                    K::Sleep => {
                        self.halted = true;
                        self.check_interrupts();
                        return self.leave(i, u32::from(o.cyc) + 4, Exit::Other);
                    }
                    K::Illegal => {
                        self.cycles = self.cycles.wrapping_add(u64::from(o.cyc));
                        self.raise_exception(exc::ILLEGAL_GENERAL, 0x100, code.pcs[first + idx]);
                        return Exit::Other;
                    }
                    K::SlotIllegal => {
                        self.cycles = self.cycles.wrapping_add(u64::from(o.cyc));
                        self.raise_exception(exc::ILLEGAL_SLOT, 0x100, code.fault_pcs[first + idx]);
                        return Exit::Other;
                    }
                    K::FpuDisabled => {
                        self.cycles = self.cycles.wrapping_add(u64::from(o.cyc));
                        self.raise_exception(exc::FPU_DISABLED, 0x100, code.pcs[first + idx]);
                        return Exit::Other;
                    }
                    K::SlotFpuDisabled => {
                        self.cycles = self.cycles.wrapping_add(u64::from(o.cyc));
                        self.raise_exception(
                            exc::SLOT_FPU_DISABLED,
                            0x100,
                            code.fault_pcs[first + idx],
                        );
                        return Exit::Other;
                    }
                    K::StepFallback => {
                        self.pc = i;
                        self.cycles = self.cycles.wrapping_add(u64::from(o.cyc));
                        self.step_one(bus);
                        return Exit::Other;
                    }
                    K::End => return self.leave(i, u32::from(o.cyc), Exit::Other),
                }
            }
            break;
        }
        Exit::Other
    }

    // -------------------------------------------------------------------------
    // Exact Single-Instruction Stepper (used by Sh4::step & cross-page slots)
    // -------------------------------------------------------------------------

    /// Executes exactly one SH-4 instruction using architectural `in_delay_slot`
    /// and `delayed_pc` state, returning the cycles consumed.
    pub(crate) fn step_one<B: Bus>(&mut self, bus: &mut B) -> u64 {
        let start_cycles = self.cycles;

        // Sync timers if due.
        if self.cycles >= self.onchip.next_event {
            self.onchip.sync_tmu(self.cycles);
            self.check_interrupts();
        }

        // Interrupts cannot be taken inside a delay slot.
        if !self.in_delay_slot && self.take_interrupt(bus) {
            return self.cycles.wrapping_sub(start_cycles).max(1);
        }

        if self.halted {
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }

        if !self.in_delay_slot && bus.has_pc_hooks() && bus.on_pc_hook(self.pc, self) {
            self.cycles = self.cycles.wrapping_add(1);
            return 1;
        }

        let pc = self.pc;
        let was_in_slot = self.in_delay_slot;
        let was_rte_slot = self.rte_delay_slot;
        let fault_pc = if was_in_slot { pc.wrapping_sub(2) } else { pc };

        let Some((word, _phys)) = self.fetch_code(bus, pc, fault_pc, true) else {
            self.in_delay_slot = false;
            self.rte_delay_slot = false;
            return self.cycles.wrapping_sub(start_cycles).max(1);
        };
        self.rte_delay_slot = false;

        let mode = {
            let m = block_mode(self.sr, self.fpscr);
            let m = if was_rte_slot { (m & 0b0011) | 0b1000 } else { m };
            #[cfg(test)]
            let m = if self.flat_mem { (m & 0b0011) | 0b1000 } else { m };
            m
        };
        let dec = decode(word, pc, mode);

        if was_in_slot {
            // Check slot-illegal / slot-FPU-disabled instructions.
            match dec {
                Dec::Op(k, n, m, imm, cyc) if !is_slot_illegal(k) => {
                    let target = self.delayed_pc;
                    if let Err(fault) = self.exec_single_op(bus, k, n, m, imm, pc) {
                        self.in_delay_slot = false;
                        self.raise_exception(fault.expevt, fault.vector, fault_pc);
                    } else {
                        self.in_delay_slot = false;
                        self.pc = target;
                        self.cycles = self.cycles.wrapping_add(u64::from(cyc));
                    }
                }
                Dec::Last(K::FpuDisabled, _) => {
                    self.in_delay_slot = false;
                    self.raise_exception(exc::SLOT_FPU_DISABLED, 0x100, fault_pc);
                }
                _ => {
                    self.in_delay_slot = false;
                    self.raise_exception(exc::ILLEGAL_SLOT, 0x100, fault_pc);
                }
            }
            return self.cycles.wrapping_sub(start_cycles).max(1);
        }

        match dec {
            Dec::Op(k, n, m, imm, cyc) => {
                if let Err(fault) = self.exec_single_op(bus, k, n, m, imm, pc) {
                    self.raise_exception(fault.expevt, fault.vector, pc);
                } else {
                    self.pc = pc.wrapping_add(2);
                    self.cycles = self.cycles.wrapping_add(u64::from(cyc));
                }
            }
            Dec::Last(k, imm) => match k {
                K::Trapa => {
                    self.cycles = self.cycles.wrapping_add(1);
                    if !bus.on_trap(imm as u8, self) {
                        self.onchip.tra = imm << 2;
                        self.raise_exception(exc::TRAP, 0x100, pc.wrapping_add(2));
                    }
                }
                K::Sleep => {
                    self.halted = true;
                    self.pc = imm;
                    self.cycles = self.cycles.wrapping_add(4);
                    self.check_interrupts();
                }
                K::FpuDisabled => {
                    self.raise_exception(exc::FPU_DISABLED, 0x100, pc);
                }
                _ => {
                    self.raise_exception(exc::ILLEGAL_GENERAL, 0x100, pc);
                }
            },
            Dec::Cond(k, target) => {
                let take = if k == K::Bt { (self.sr & sr::T) != 0 } else { (self.sr & sr::T) == 0 };
                if take {
                    self.pc = target;
                    self.cycles = self.cycles.wrapping_add(3);
                } else {
                    self.pc = pc.wrapping_add(2);
                    self.cycles = self.cycles.wrapping_add(1);
                }
            }
            Dec::Delayed { k, n, imm, sets_pr, extra, .. } => {
                let take = match k {
                    K::Bts => (self.sr & sr::T) != 0,
                    K::Bfs => (self.sr & sr::T) == 0,
                    _ => true,
                };
                if !take {
                    // Untaken BT/S or BF/S does NOT execute its delay slot!
                    self.pc = pc.wrapping_add(2);
                    self.cycles = self.cycles.wrapping_add(1);
                } else {
                    let target = match k {
                        K::Bts | K::Bfs | K::Jmp => imm,
                        K::JmpReg => self.r[usize::from(n)].wrapping_add(imm),
                        K::Rts => self.pr,
                        K::Rte => {
                            let spc = self.spc;
                            self.rte_delay_slot = true;
                            self.set_sr(self.ssr);
                            spc
                        }
                        _ => imm,
                    };
                    if sets_pr {
                        self.pr = pc.wrapping_add(4);
                    }
                    self.delayed_pc = target;
                    self.in_delay_slot = true;
                    self.pc = pc.wrapping_add(2);
                    self.cycles = self.cycles.wrapping_add(u64::from(extra));
                }
            }
        }

        self.cycles.wrapping_sub(start_cycles).max(1)
    }

    /// Executes a single non-branch `Dec::Op` for [`Sh4::step_one`].
    #[allow(clippy::too_many_lines)]
    fn exec_single_op<B: Bus>(
        &mut self,
        bus: &mut B,
        k: K,
        rn: u8,
        rm: u8,
        i: u32,
        _pc: u32,
    ) -> Result<(), MmuFault> {
        let n = usize::from(rn & 15);
        let m = usize::from(rm & 15);
        let at = self.cycles;

        match k {
            K::Mov => self.r[n] = self.r[m],
            K::MovI | K::MovA => self.r[n] = i,
            K::Add => self.r[n] = self.r[n].wrapping_add(self.r[m]),
            K::AddI => self.r[n] = self.r[n].wrapping_add(i),
            K::AddC => {
                let t = u64::from(self.sr & sr::T);
                let v = u64::from(self.r[n]) + u64::from(self.r[m]) + t;
                self.r[n] = v as u32;
                self.set_t((v >> 32) != 0);
            }
            K::AddV => {
                let (v, over) = (self.r[n] as i32).overflowing_add(self.r[m] as i32);
                self.r[n] = v as u32;
                self.set_t(over);
            }
            K::Sub => self.r[n] = self.r[n].wrapping_sub(self.r[m]),
            K::SubC => {
                let t = u64::from(self.sr & sr::T);
                let v = u64::from(self.r[n]).wrapping_sub(u64::from(self.r[m])).wrapping_sub(t);
                self.r[n] = v as u32;
                self.set_t(((v >> 32) & 1) != 0);
            }
            K::SubV => {
                let (v, over) = (self.r[n] as i32).overflowing_sub(self.r[m] as i32);
                self.r[n] = v as u32;
                self.set_t(over);
            }
            K::Neg => self.r[n] = self.r[m].wrapping_neg(),
            K::NegC => {
                let t = u64::from(self.sr & sr::T);
                let v = 0u64.wrapping_sub(u64::from(self.r[m])).wrapping_sub(t);
                self.r[n] = v as u32;
                self.set_t(((v >> 32) & 1) != 0);
            }
            K::And => self.r[n] &= self.r[m],
            K::AndI => self.r[0] &= i,
            K::Or => self.r[n] |= self.r[m],
            K::OrI => self.r[0] |= i,
            K::Xor => self.r[n] ^= self.r[m],
            K::XorI => self.r[0] ^= i,
            K::Not => self.r[n] = !self.r[m],
            K::Tst => self.set_t((self.r[n] & self.r[m]) == 0),
            K::TstI => self.set_t((self.r[0] & i) == 0),
            K::SwapB => {
                let v = self.r[m];
                self.r[n] = (v & 0xFFFF_0000) | ((v & 0xFF) << 8) | ((v >> 8) & 0xFF);
            }
            K::SwapW => self.r[n] = self.r[m].rotate_left(16),
            K::Xtrct => self.r[n] = (self.r[m] << 16) | (self.r[n] >> 16),
            K::ExtSB => self.r[n] = i32::from(self.r[m] as i8) as u32,
            K::ExtSW => self.r[n] = i32::from(self.r[m] as i16) as u32,
            K::ExtUB => self.r[n] = self.r[m] & 0xFF,
            K::ExtUW => self.r[n] = self.r[m] & 0xFFFF,
            K::CmpEq => self.set_t(self.r[n] == self.r[m]),
            K::CmpEqI => self.set_t(self.r[0] == i),
            K::CmpHs => self.set_t(self.r[n] >= self.r[m]),
            K::CmpGe => self.set_t((self.r[n] as i32) >= (self.r[m] as i32)),
            K::CmpHi => self.set_t(self.r[n] > self.r[m]),
            K::CmpGt => self.set_t((self.r[n] as i32) > (self.r[m] as i32)),
            K::CmpPl => self.set_t((self.r[n] as i32) > 0),
            K::CmpPz => self.set_t((self.r[n] as i32) >= 0),
            K::CmpStr => {
                let x = (self.r[n] ^ self.r[m]).to_le_bytes();
                self.set_t(x.contains(&0));
            }
            K::Dt => {
                self.r[n] = self.r[n].wrapping_sub(1);
                self.set_t(self.r[n] == 0);
            }
            K::MovT => self.r[n] = self.sr & sr::T,
            K::RotL => {
                let v = self.r[n].rotate_left(1);
                self.r[n] = v;
                self.set_t((v & 1) != 0);
            }
            K::RotR => {
                let bit = (self.r[n] & 1) != 0;
                self.r[n] = self.r[n].rotate_right(1);
                self.set_t(bit);
            }
            K::RotCL => {
                let v = self.r[n];
                let t = self.sr & sr::T;
                self.r[n] = (v << 1) | t;
                self.set_t((v >> 31) != 0);
            }
            K::RotCR => {
                let v = self.r[n];
                let t = self.sr & sr::T;
                self.r[n] = (v >> 1) | (t << 31);
                self.set_t((v & 1) != 0);
            }
            K::ShAL | K::ShLL => {
                let bit = (self.r[n] >> 31) != 0;
                self.r[n] <<= 1;
                self.set_t(bit);
            }
            K::ShAR => {
                let bit = (self.r[n] & 1) != 0;
                self.r[n] = ((self.r[n] as i32) >> 1) as u32;
                self.set_t(bit);
            }
            K::ShLR => {
                let bit = (self.r[n] & 1) != 0;
                self.r[n] >>= 1;
                self.set_t(bit);
            }
            K::ShLLn => self.r[n] <<= i & 31,
            K::ShLRn => self.r[n] >>= i & 31,
            K::ShAD => {
                let (v, s) = (self.r[n], self.r[m]);
                self.r[n] = if (s as i32) >= 0 {
                    v << (s & 31)
                } else if (s & 31) == 0 {
                    ((v as i32) >> 31) as u32
                } else {
                    ((v as i32) >> (32 - (s & 31))) as u32
                };
            }
            K::ShLD => {
                let (v, s) = (self.r[n], self.r[m]);
                self.r[n] = if (s as i32) >= 0 {
                    v << (s & 31)
                } else if (s & 31) == 0 {
                    0
                } else {
                    v >> (32 - (s & 31))
                };
            }
            K::MulL => self.macl = self.r[n].wrapping_mul(self.r[m]),
            K::MulU => self.macl = (self.r[n] & 0xFFFF) * (self.r[m] & 0xFFFF),
            K::MulS => {
                self.macl = (i32::from(self.r[n] as i16) * i32::from(self.r[m] as i16)) as u32;
            }
            K::DMulU => self.set_mac((u64::from(self.r[n]) * u64::from(self.r[m])) as i64),
            K::DMulS => {
                self.set_mac(i64::from(self.r[n] as i32) * i64::from(self.r[m] as i32));
            }
            K::MacL => {
                let a = self.mem_read_u32(bus, self.r[n], at)?;
                let rn_new = self.r[n].wrapping_add(4);
                let rm_addr = if n == m { rn_new } else { self.r[m] };
                let b = self.mem_read_u32(bus, rm_addr, at)?;
                self.r[n] = rn_new;
                self.r[m] = rm_addr.wrapping_add(4);
                self.mac_l(a, b);
            }
            K::MacW => {
                let a = self.mem_read_u16(bus, self.r[n], at)?;
                let rn_new = self.r[n].wrapping_add(2);
                let rm_addr = if n == m { rn_new } else { self.r[m] };
                let b = self.mem_read_u16(bus, rm_addr, at)?;
                self.r[n] = rn_new;
                self.r[m] = rm_addr.wrapping_add(2);
                self.mac_w(a, b);
            }
            K::Div0U => self.sr &= !(sr::Q | sr::M | sr::T),
            K::Div0S => {
                let a = self.r[n] >> 31;
                let b = self.r[m] >> 31;
                self.sr = (self.sr & !(sr::Q | sr::M | sr::T)) | (a << 8) | (b << 9) | (a ^ b);
            }
            K::Div1 => self.div1(n, m),
            K::ClrT => self.sr &= !sr::T,
            K::SetT => self.sr |= sr::T,
            K::ClrS => self.sr &= !sr::S,
            K::SetS => self.sr |= sr::S,
            K::ClrMac => {
                self.mach = 0;
                self.macl = 0;
            }
            K::Nop | K::CacheOp => {}
            K::Pref => self.exec_pref(bus, self.r[n], at)?,
            K::MovCa => self.mem_write_u32::<B, Plain>(bus, self.r[n], self.r[0], at)?,
            K::Ldtlb => {
                self.mmu.ldtlb();
                self.drop_code();
            }

            // Loads
            K::LdB => {
                let v = self.mem_read_u8(bus, self.r[m].wrapping_add(i), at)?;
                self.r[n] = i32::from(v as i8) as u32;
            }
            K::LdW => {
                let v = self.mem_read_u16(bus, self.r[m].wrapping_add(i), at)?;
                self.r[n] = i32::from(v as i16) as u32;
            }
            K::LdL => self.r[n] = self.mem_read_u32(bus, self.r[m].wrapping_add(i), at)?,
            K::LdBP => {
                let a = self.r[m];
                let v = self.mem_read_u8(bus, a, at)?;
                self.r[m] = a.wrapping_add(1);
                self.r[n] = i32::from(v as i8) as u32;
            }
            K::LdWP => {
                let a = self.r[m];
                let v = self.mem_read_u16(bus, a, at)?;
                self.r[m] = a.wrapping_add(2);
                self.r[n] = i32::from(v as i16) as u32;
            }
            K::LdLP => {
                let a = self.r[m];
                let v = self.mem_read_u32(bus, a, at)?;
                self.r[m] = a.wrapping_add(4);
                self.r[n] = v;
            }
            K::LdBX => {
                let v = self.mem_read_u8(bus, self.r[m].wrapping_add(self.r[0]), at)?;
                self.r[n] = i32::from(v as i8) as u32;
            }
            K::LdWX => {
                let v = self.mem_read_u16(bus, self.r[m].wrapping_add(self.r[0]), at)?;
                self.r[n] = i32::from(v as i16) as u32;
            }
            K::LdLX => {
                self.r[n] = self.mem_read_u32(bus, self.r[m].wrapping_add(self.r[0]), at)?;
            }
            K::LdBG => {
                let v = self.mem_read_u8(bus, self.gbr.wrapping_add(i), at)?;
                self.r[0] = i32::from(v as i8) as u32;
            }
            K::LdWG => {
                let v = self.mem_read_u16(bus, self.gbr.wrapping_add(i), at)?;
                self.r[0] = i32::from(v as i16) as u32;
            }
            K::LdLG => self.r[0] = self.mem_read_u32(bus, self.gbr.wrapping_add(i), at)?,
            K::LdWC => {
                let v = self.mem_read_u16(bus, i, at)?;
                self.r[n] = i32::from(v as i16) as u32;
            }
            K::LdLC => self.r[n] = self.mem_read_u32(bus, i, at)?,

            // Stores
            K::StB => {
                self.mem_write_u8::<B, Plain>(bus, self.r[n].wrapping_add(i), self.r[m] as u8, at)?;
            }
            K::StW => {
                self.mem_write_u16::<B, Plain>(
                    bus,
                    self.r[n].wrapping_add(i),
                    self.r[m] as u16,
                    at,
                )?;
            }
            K::StL => {
                self.mem_write_u32::<B, Plain>(bus, self.r[n].wrapping_add(i), self.r[m], at)?;
            }
            K::StBD => {
                let v = self.r[m] as u8;
                let a = self.r[n].wrapping_sub(1);
                self.mem_write_u8::<B, Plain>(bus, a, v, at)?;
                self.r[n] = a;
            }
            K::StWD => {
                let v = self.r[m] as u16;
                let a = self.r[n].wrapping_sub(2);
                self.mem_write_u16::<B, Plain>(bus, a, v, at)?;
                self.r[n] = a;
            }
            K::StLD => {
                let v = self.r[m];
                let a = self.r[n].wrapping_sub(4);
                self.mem_write_u32::<B, Plain>(bus, a, v, at)?;
                self.r[n] = a;
            }
            K::StBX => {
                self.mem_write_u8::<B, Plain>(
                    bus,
                    self.r[n].wrapping_add(self.r[0]),
                    self.r[m] as u8,
                    at,
                )?;
            }
            K::StWX => {
                self.mem_write_u16::<B, Plain>(
                    bus,
                    self.r[n].wrapping_add(self.r[0]),
                    self.r[m] as u16,
                    at,
                )?;
            }
            K::StLX => {
                self.mem_write_u32::<B, Plain>(
                    bus,
                    self.r[n].wrapping_add(self.r[0]),
                    self.r[m],
                    at,
                )?;
            }
            K::StBG => {
                self.mem_write_u8::<B, Plain>(bus, self.gbr.wrapping_add(i), self.r[0] as u8, at)?;
            }
            K::StWG => {
                self.mem_write_u16::<B, Plain>(
                    bus,
                    self.gbr.wrapping_add(i),
                    self.r[0] as u16,
                    at,
                )?;
            }
            K::StLG => {
                self.mem_write_u32::<B, Plain>(bus, self.gbr.wrapping_add(i), self.r[0], at)?;
            }

            K::TstB => {
                let v = self.mem_read_u8(bus, self.gbr.wrapping_add(self.r[0]), at)?;
                self.set_t((u32::from(v) & i) == 0);
            }
            K::AndB | K::OrB | K::XorB => {
                let a = self.gbr.wrapping_add(self.r[0]);
                let v = self.mem_read_u8(bus, a, at)?;
                let res = match k {
                    K::AndB => v & (i as u8),
                    K::OrB => v | (i as u8),
                    _ => v ^ (i as u8),
                };
                self.mem_write_u8::<B, Plain>(bus, a, res, at)?;
            }
            K::Tas => {
                let a = self.r[n];
                let v = self.mem_read_u8(bus, a, at)?;
                self.mem_write_u8::<B, Plain>(bus, a, v | 0x80, at)?;
                self.set_t(v == 0);
            }

            K::Stc => self.r[n] = self.get_sys(rm),
            K::StcM => {
                let v = self.get_sys(rm);
                let a = self.r[n].wrapping_sub(4);
                self.mem_write_u32::<B, Plain>(bus, a, v, at)?;
                self.r[n] = a;
            }
            K::Ldc | K::LdcSr | K::LdsFpscr => self.set_sys(rm, self.r[n]),
            K::LdcM | K::LdcMSr | K::LdsMFpscr => {
                let a = self.r[n];
                let v = self.mem_read_u32(bus, a, at)?;
                self.r[n] = a.wrapping_add(4);
                self.set_sys(rm, v);
            }

            // FPU
            K::FAddS => self.fadd_s(n, m),
            K::FAddD => self.fadd_d(n, m),
            K::FSubS => self.fsub_s(n, m),
            K::FSubD => self.fsub_d(n, m),
            K::FMulS => self.fmul_s(n, m),
            K::FMulD => self.fmul_d(n, m),
            K::FDivS => self.fdiv_s(n, m),
            K::FDivD => self.fdiv_d(n, m),
            K::FCmpEqS => self.fcmp_eq_s(n, m),
            K::FCmpEqD => self.fcmp_eq_d(n, m),
            K::FCmpGtS => self.fcmp_gt_s(n, m),
            K::FCmpGtD => self.fcmp_gt_d(n, m),
            K::FMac => self.fmac(n, m),
            K::FNeg => self.fr[n] ^= 0x8000_0000,
            K::FAbs => self.fr[n] &= 0x7FFF_FFFF,
            K::FSqrtS => self.fsqrt_s(n),
            K::FSqrtD => self.fsqrt_d(n),
            K::FSrra => self.fsrra(n),
            K::FLdi0 => self.fr[n] = 0x0000_0000,
            K::FLdi1 => self.fr[n] = 0x3F80_0000,
            K::FSts => self.fr[n] = self.fpul,
            K::FLds => self.fpul = self.fr[n],
            K::FloatS => self.float_s(n),
            K::FloatD => self.float_d(n),
            K::FTrcS => self.ftrc_s(n),
            K::FTrcD => self.ftrc_d(n),
            K::FCnvSd => self.fcnvsd(n),
            K::FCnvDs => self.fcnvds(n),
            K::FIpr => self.fipr(n * 4, m * 4),
            K::FTrv => self.ftrv(n * 4),
            K::FSca => self.fsca(n),
            K::FSchg => self.fpscr ^= fpscr::SZ,
            K::FRchg => self.set_fpscr(self.fpscr ^ fpscr::FR),

            K::FMovReg32 => self.fr[n] = self.fr[m],
            K::FMovReg64 => {
                let v = self.pair_mem_bits(m);
                self.set_pair_mem_bits(n, v);
            }
            K::FMovLoad32 => self.fr[n] = self.mem_read_u32(bus, self.r[m], at)?,
            K::FMovLoad64 => {
                let v = self.mem_read_u64(bus, self.r[m], at)?;
                self.set_pair_mem_bits(n, v);
            }
            K::FMovLoadPost32 => {
                let a = self.r[m];
                let v = self.mem_read_u32(bus, a, at)?;
                self.r[m] = a.wrapping_add(4);
                self.fr[n] = v;
            }
            K::FMovLoadPost64 => {
                let a = self.r[m];
                let v = self.mem_read_u64(bus, a, at)?;
                self.r[m] = a.wrapping_add(8);
                self.set_pair_mem_bits(n, v);
            }
            K::FMovLoadIdx32 => {
                self.fr[n] = self.mem_read_u32(bus, self.r[m].wrapping_add(self.r[0]), at)?;
            }
            K::FMovLoadIdx64 => {
                let v = self.mem_read_u64(bus, self.r[m].wrapping_add(self.r[0]), at)?;
                self.set_pair_mem_bits(n, v);
            }
            K::FMovStore32 => self.mem_write_u32::<B, Plain>(bus, self.r[n], self.fr[m], at)?,
            K::FMovStore64 => {
                let v = self.pair_mem_bits(m);
                self.mem_write_u64::<B, Plain>(bus, self.r[n], v, at)?;
            }
            K::FMovStorePre32 => {
                let a = self.r[n].wrapping_sub(4);
                self.mem_write_u32::<B, Plain>(bus, a, self.fr[m], at)?;
                self.r[n] = a;
            }
            K::FMovStorePre64 => {
                let a = self.r[n].wrapping_sub(8);
                let v = self.pair_mem_bits(m);
                self.mem_write_u64::<B, Plain>(bus, a, v, at)?;
                self.r[n] = a;
            }
            K::FMovStoreIdx32 => {
                self.mem_write_u32::<B, Plain>(
                    bus,
                    self.r[n].wrapping_add(self.r[0]),
                    self.fr[m],
                    at,
                )?;
            }
            K::FMovStoreIdx64 => {
                let v = self.pair_mem_bits(m);
                self.mem_write_u64::<B, Plain>(bus, self.r[n].wrapping_add(self.r[0]), v, at)?;
            }

            _ => {}
        }
        Ok(())
    }
}
