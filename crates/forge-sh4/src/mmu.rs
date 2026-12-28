//! SH-4 Memory Management Unit (MMU): 64-entry UTLB and 4-entry ITLB.
//!
//! Follows Hitachi's *SH7750 Series Hardware Manual*, Chapter 3 (MMU).
//! Provides a zero-overhead fast path when `MMUCR.AT == 0`, full 1 KiB /
//! 4 KiB / 64 KiB / 1 MiB page translation, ASID and shared-page matching,
//! `LDTLB`, memory-mapped ITLB/UTLB address and data arrays
//! (`0xF200_0000..=0xF7FF_FFFF`), associative invalidation, and architectural
//! TLB miss / protection / initial-page-write exceptions.

use crate::exc;

/// Number of Unified TLB (UTLB) entries on SH-4.
pub const UTLB_ENTRIES: usize = 64;
/// Number of Instruction TLB (ITLB) entries on SH-4.
pub const ITLB_ENTRIES: usize = 4;

/// `MMUCR` bit definitions (`0xFF00_0010`).
pub mod mmucr {
    /// Address Translation enable (`1` = enabled).
    pub const AT: u32 = 1 << 0;
    /// TLB Invalidate (writing `1` clears all UTLB/ITLB valid bits; reads as `0`).
    pub const TI: u32 = 1 << 2;
    /// Single Virtual Memory mode (`1` = ignore ASID in privileged mode).
    pub const SV: u32 = 1 << 8;
    /// Store Queue Mode (`0` = user & priv, `1` = privileged only).
    pub const SQMD: u32 = 1 << 9;
    /// UTLB Replace Counter mask (bits 15:10).
    pub const URC_MASK: u32 = 0x3F << 10;
    /// UTLB Replace Boundary mask (bits 23:18).
    pub const URB_MASK: u32 = 0x3F << 18;
    /// ITLB LRU info mask (bits 31:26).
    pub const LRUI_MASK: u32 = 0x3F << 26;
    /// Writable bits in `MMUCR` (excluding write-only `TI`).
    pub const VALID: u32 = LRUI_MASK | URB_MASK | URC_MASK | SQMD | SV | AT;
}

/// Page-size virtual-address masks indexed by `SZ1:SZ0` (`0`=1K, `1`=4K, `2`=64K, `3`=1M).
const PAGE_VPN_MASKS: [u32; 4] = [0xFFFF_FC00, 0xFFFF_F000, 0xFFFF_0000, 0xFFF0_0000];

/// Result of an MMU fault to be converted into an architectural SH-4 exception.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MmuFault {
    /// `EXPEVT` code (`TLB_MISS_READ`, `TLB_MISS_WRITE`, `INITIAL_PAGE_WRITE`,
    /// `TLB_PROT_READ`, `TLB_PROT_WRITE`, `ADDR_ERR_READ`, `ADDR_ERR_WRITE`).
    pub expevt: u32,
    /// Faulting virtual address (loaded into `TEA` and `PTEH.VPN`).
    pub addr: u32,
    /// Exception vector offset from `VBR` (`0x400` for TLB miss, `0x100` otherwise).
    pub vector: u32,
}

/// Unified TLB entry (address array + data array 1 + PCMCIA data array 2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UtlbEntry {
    /// Virtual page number (`VPN`, bits 31:10).
    pub vpn: u32,
    /// Address space identifier (`ASID`, bits 7:0).
    pub asid: u8,
    /// Valid bit (`V`).
    pub valid: bool,
    /// Shared page bit (`SH`).
    pub shared: bool,
    /// Dirty bit (`D`).
    pub dirty: bool,
    /// Physical page number (`PPN`, bits 28:10).
    pub ppn: u32,
    /// Page size code (`SZ1:SZ0`: 0=1K, 1=4K, 2=64K, 3=1M).
    pub size: u8,
    /// Protection key (`PR`, 2 bits).
    pub pr: u8,
    /// Cacheability (`C`).
    pub cacheable: bool,
    /// Write-through (`WT`).
    pub write_through: bool,
    /// PCMCIA space / timing attributes (`PTEA` / data array 2).
    pub ptea: u8,
}

impl UtlbEntry {
    /// Returns the VPN mask for this entry's page size.
    #[inline]
    #[must_use]
    pub const fn vpn_mask(self) -> u32 {
        PAGE_VPN_MASKS[(self.size & 3) as usize]
    }

    /// Returns whether this entry matches `va` and `asid` (with `ignore_asid`
    /// set when `MMUCR.SV == 1 && SR.MD == 1`).
    #[inline]
    #[must_use]
    pub const fn matches(self, va: u32, asid: u8, ignore_asid: bool) -> bool {
        if !self.valid {
            return false;
        }
        let mask = self.vpn_mask();
        if (va & mask) != (self.vpn & mask) {
            return false;
        }
        self.shared || ignore_asid || self.asid == asid
    }

    /// Translates virtual address `va` using this entry into a 29-bit physical address.
    #[inline]
    #[must_use]
    pub const fn translate(self, va: u32) -> u32 {
        let mask = self.vpn_mask();
        ((self.ppn & mask) | (va & !mask)) & 0x1FFF_FFFF
    }

    /// Encodes the UTLB Address Array word (`0xF600_0000`).
    #[inline]
    #[must_use]
    pub const fn addr_array_word(self) -> u32 {
        (self.vpn & 0xFFFF_FC00)
            | (if self.dirty { 1 << 9 } else { 0 })
            | (if self.valid { 1 << 8 } else { 0 })
            | (self.asid as u32)
    }

    /// Encodes the UTLB Data Array 1 word (`0xF700_0000`, same format as `PTEL`).
    #[inline]
    #[must_use]
    pub const fn data1_word(self) -> u32 {
        let sz1 = (((self.size >> 1) & 1) as u32) << 7;
        let sz0 = ((self.size & 1) as u32) << 4;
        (self.ppn & 0x1FFF_FC00)
            | (if self.valid { 1 << 8 } else { 0 })
            | sz1
            | (((self.pr & 3) as u32) << 5)
            | sz0
            | (if self.cacheable { 1 << 3 } else { 0 })
            | (if self.dirty { 1 << 2 } else { 0 })
            | (if self.shared { 1 << 1 } else { 0 })
            | (self.write_through as u32)
    }

    /// Decodes a `PTEL` / Data Array 1 word into this entry's attribute fields.
    #[inline]
    pub fn set_from_data1(&mut self, val: u32) {
        self.ppn = val & 0x1FFF_FC00;
        self.valid = (val & (1 << 8)) != 0;
        self.size = (((val >> 6) & 2) | ((val >> 4) & 1)) as u8;
        self.pr = ((val >> 5) & 3) as u8;
        self.cacheable = (val & (1 << 3)) != 0;
        self.dirty = (val & (1 << 2)) != 0;
        self.shared = (val & (1 << 1)) != 0;
        self.write_through = (val & 1) != 0;
    }
}

/// Instruction TLB entry (cached copy of a UTLB entry).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ItlbEntry {
    /// Virtual page number (`VPN`).
    pub vpn: u32,
    /// Address space identifier (`ASID`).
    pub asid: u8,
    /// Valid bit (`V`).
    pub valid: bool,
    /// Shared page bit (`SH`).
    pub shared: bool,
    /// Physical page number (`PPN`).
    pub ppn: u32,
    /// Page size code (`SZ1:SZ0`).
    pub size: u8,
    /// Protection bit (`PR`: 0 = priv only, 1 = priv & user).
    pub pr: u8,
    /// Cacheability (`C`).
    pub cacheable: bool,
}

impl ItlbEntry {
    /// Returns the VPN mask for this entry's page size.
    #[inline]
    #[must_use]
    pub const fn vpn_mask(self) -> u32 {
        PAGE_VPN_MASKS[(self.size & 3) as usize]
    }

    /// Returns whether this entry matches `va` and `asid`.
    #[inline]
    #[must_use]
    pub const fn matches(self, va: u32, asid: u8, ignore_asid: bool) -> bool {
        if !self.valid {
            return false;
        }
        let mask = self.vpn_mask();
        if (va & mask) != (self.vpn & mask) {
            return false;
        }
        self.shared || ignore_asid || self.asid == asid
    }

    /// Translates `va` using this ITLB entry into a 29-bit physical address.
    #[inline]
    #[must_use]
    pub const fn translate(self, va: u32) -> u32 {
        let mask = self.vpn_mask();
        ((self.ppn & mask) | (va & !mask)) & 0x1FFF_FFFF
    }

    /// Copies fields from a matching [`UtlbEntry`].
    #[inline]
    #[must_use]
    pub const fn from_utlb(u: UtlbEntry) -> Self {
        Self {
            vpn: u.vpn,
            asid: u.asid,
            valid: u.valid,
            shared: u.shared,
            ppn: u.ppn,
            size: u.size,
            pr: (u.pr >> 1) & 1,
            cacheable: u.cacheable,
        }
    }

    /// Encodes the ITLB Address Array word (`0xF200_0000`).
    #[inline]
    #[must_use]
    pub const fn addr_array_word(self) -> u32 {
        (self.vpn & 0xFFFF_FC00) | (if self.valid { 1 << 8 } else { 0 }) | (self.asid as u32)
    }

    /// Encodes the ITLB Data Array 1 word (`0xF300_0000`).
    #[inline]
    #[must_use]
    pub const fn data1_word(self) -> u32 {
        let sz1 = (((self.size >> 1) & 1) as u32) << 7;
        let sz0 = ((self.size & 1) as u32) << 4;
        (self.ppn & 0x1FFF_FC00)
            | (if self.valid { 1 << 8 } else { 0 })
            | sz1
            | (((self.pr & 1) as u32) << 6)
            | sz0
            | (if self.cacheable { 1 << 3 } else { 0 })
            | (if self.shared { 1 << 1 } else { 0 })
    }

    /// Decodes an ITLB Data Array 1 word into this entry.
    #[inline]
    pub fn set_from_data1(&mut self, val: u32) {
        self.ppn = val & 0x1FFF_FC00;
        self.valid = (val & (1 << 8)) != 0;
        self.size = (((val >> 6) & 2) | ((val >> 4) & 1)) as u8;
        self.pr = ((val >> 6) & 1) as u8;
        self.cacheable = (val & (1 << 3)) != 0;
        self.shared = (val & (1 << 1)) != 0;
    }
}

/// SH-4 MMU registers and translation buffers.
#[derive(Clone, Debug)]
pub struct MmuState {
    /// Page Table Entry High (`PTEH`, `0xFF00_0000`).
    pub pteh: u32,
    /// Page Table Entry Low (`PTEL`, `0xFF00_0004`).
    pub ptel: u32,
    /// Translation Table Base (`TTB`, `0xFF00_0008`).
    pub ttb: u32,
    /// TLB Exception Address (`TEA`, `0xFF00_000C`).
    pub tea: u32,
    /// MMU Control Register (`MMUCR`, `0xFF00_0010`).
    pub mmucr: u32,
    /// Page Table Entry Assistance (`PTEA`, `0xFF00_0034`).
    pub ptea: u32,
    /// 64-entry Unified TLB.
    pub utlb: [UtlbEntry; UTLB_ENTRIES],
    /// 4-entry Instruction TLB.
    pub itlb: [ItlbEntry; ITLB_ENTRIES],
    /// ITLB Data Array 2 (`PTEA` copy for each ITLB entry).
    pub(crate) itlb_ptea: [u8; ITLB_ENTRIES],
    /// Simple round-robin replacement pointer for ITLB refills.
    pub(crate) itlb_next: u8,
    /// Monotonic generation bumped on any TLB/MMUCR mapping change (for JIT invalidation).
    pub epoch: u64,
    /// Generation bumped only on full/array TLB invalidations (not single-entry `LDTLB`).
    pub full_epoch: u64,
    /// `(vpn & mask, mask)` of the previous valid UTLB entry overwritten by the last `LDTLB`.
    pub ldtlb_old: (u32, u32),
    /// `(vpn & mask, mask)` of the new valid UTLB entry installed by the last `LDTLB`.
    pub ldtlb_new: (u32, u32),
    /// Index (`0..64`) of the most recently matched UTLB entry (MRU fast path).
    pub(crate) last_utlb_hit: u8,
}

impl Default for MmuState {
    fn default() -> Self {
        Self::new()
    }
}

impl MmuState {
    /// Creates a reset [`MmuState`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            pteh: 0,
            ptel: 0,
            ttb: 0,
            tea: 0,
            mmucr: 0,
            ptea: 0,
            utlb: [UtlbEntry::default(); UTLB_ENTRIES],
            itlb: [ItlbEntry::default(); ITLB_ENTRIES],
            itlb_ptea: [0; ITLB_ENTRIES],
            itlb_next: 0,
            epoch: 0,
            full_epoch: 0,
            ldtlb_old: (0, 0),
            ldtlb_new: (0, 0),
            last_utlb_hit: 0,
        }
    }

    /// Resets MMU control registers and invalidates all TLB entries.
    pub fn reset(&mut self) {
        self.pteh = 0;
        self.ptel = 0;
        self.ttb = 0;
        self.tea = 0;
        self.mmucr = 0;
        self.ptea = 0;
        self.itlb_ptea = [0; ITLB_ENTRIES];
        self.itlb_next = 0;
        self.invalidate_all();
    }

    /// Invalidates all UTLB and ITLB entries (`MMUCR.TI`).
    pub fn invalidate_all(&mut self) {
        for entry in &mut self.utlb {
            entry.valid = false;
        }
        for entry in &mut self.itlb {
            entry.valid = false;
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.full_epoch = self.full_epoch.wrapping_add(1);
    }

    /// Returns whether address translation is enabled (`MMUCR.AT == 1`).
    #[inline]
    #[must_use]
    pub const fn enabled(&self) -> bool {
        (self.mmucr & mmucr::AT) != 0
    }

    /// Writes `MMUCR`, handling the write-only `TI` invalidation bit.
    pub fn write_mmucr(&mut self, val: u32) {
        let old = self.mmucr;
        if (val & mmucr::TI) != 0 {
            self.invalidate_all();
        }
        self.mmucr = val & mmucr::VALID;
        if ((old ^ self.mmucr) & (mmucr::AT | mmucr::SV)) != 0 {
            self.epoch = self.epoch.wrapping_add(1);
            self.full_epoch = self.full_epoch.wrapping_add(1);
        }
    }

    /// Current `ASID` from `PTEH[7:0]`.
    #[inline]
    #[must_use]
    pub const fn asid(&self) -> u8 {
        (self.pteh & 0xFF) as u8
    }

    /// Current `URC` (UTLB replace counter, `0..64`) from `MMUCR[15:10]`.
    #[inline]
    #[must_use]
    pub const fn urc(&self) -> usize {
        ((self.mmucr >> 10) & 0x3F) as usize
    }

    /// Advances `MMUCR.URC` on a TLB miss, wrapping at `URB` when `URB != 0`.
    pub fn bump_urc(&mut self) {
        let urb = (self.mmucr >> 18) & 0x3F;
        let mut urc = ((self.mmucr >> 10) & 0x3F) + 1;
        if urb != 0 && urc >= urb {
            urc = 0;
        } else {
            urc &= 0x3F;
        }
        self.mmucr = (self.mmucr & !mmucr::URC_MASK) | (urc << 10);
    }

    /// Executes the SH-4 `LDTLB` instruction: loads `PTEH`, `PTEL`, and `PTEA`
    /// into `UTLB[MMUCR.URC]`.
    pub fn ldtlb(&mut self) {
        let idx = self.urc();
        let e = &mut self.utlb[idx];
        self.ldtlb_old = if e.valid {
            let mask = e.vpn_mask();
            (e.vpn & mask, mask)
        } else {
            (0, 0)
        };
        e.vpn = self.pteh & 0xFFFF_FC00;
        e.asid = (self.pteh & 0xFF) as u8;
        e.set_from_data1(self.ptel);
        e.ptea = (self.ptea & 0xF) as u8;
        self.ldtlb_new = if e.valid {
            let mask = e.vpn_mask();
            (e.vpn & mask, mask)
        } else {
            (0, 0)
        };
        self.epoch = self.epoch.wrapping_add(1);
    }

    /// Records `TEA` and `PTEH.VPN` for an MMU exception.
    #[inline]
    fn record_fault(&mut self, va: u32, expevt: u32, vector: u32) -> MmuFault {
        self.tea = va;
        self.pteh = (va & 0xFFFF_FC00) | (self.pteh & 0xFF);
        MmuFault { expevt, addr: va, vector }
    }

    /// Translates an instruction fetch address `va` when `MMUCR.AT == 1`.
    pub fn translate_fetch(&mut self, va: u32, priv_mode: bool) -> Result<u32, MmuFault> {
        // P1/P2/P3/P4 access from user mode -> instruction address error.
        if !priv_mode && va >= 0x8000_0000 {
            self.tea = va;
            return Err(MmuFault { expevt: exc::ADDR_ERR_READ, addr: va, vector: 0x100 });
        }
        // P1/P2 are unmapped fixed regions.
        if (0x8000_0000..0xC000_0000).contains(&va) {
            return Ok(va & 0x1FFF_FFFF);
        }
        // P4 cannot execute instructions normally (address error).
        if va >= 0xE000_0000 {
            self.tea = va;
            return Err(MmuFault { expevt: exc::ADDR_ERR_READ, addr: va, vector: 0x100 });
        }
        let asid = self.asid();
        let ignore_asid = priv_mode && (self.mmucr & mmucr::SV) != 0;

        // 1. Check 4-entry ITLB.
        for &entry in &self.itlb {
            if entry.matches(va, asid, ignore_asid) {
                if !priv_mode && entry.pr == 0 {
                    return Err(self.record_fault(va, exc::TLB_PROT_READ, 0x100));
                }
                return Ok(entry.translate(va));
            }
        }

        // 2. ITLB miss -> search 64-entry UTLB and refill ITLB.
        for &u in &self.utlb {
            if u.matches(va, asid, ignore_asid) {
                let it = ItlbEntry::from_utlb(u);
                let slot = usize::from(self.itlb_next) & (ITLB_ENTRIES - 1);
                self.itlb[slot] = it;
                self.itlb_ptea[slot] = u.ptea;
                self.itlb_next = self.itlb_next.wrapping_add(1) & 3;
                if !priv_mode && it.pr == 0 {
                    return Err(self.record_fault(va, exc::TLB_PROT_READ, 0x100));
                }
                return Ok(it.translate(va));
            }
        }

        // 3. UTLB miss -> ITLB miss exception (VBR + 0x400).
        self.bump_urc();
        Err(self.record_fault(va, exc::TLB_MISS_READ, 0x400))
    }

    /// Probes instruction fetch translation for `va` without mutating `TEA`,
    /// `PTEH`, or `MMUCR.URC` on miss/fault (refilling ITLB from UTLB on hit).
    ///
    /// Used by `forge-sh4-jit` to avoid cloning [`MmuState`] on every block lookup.
    pub fn probe_fetch(&mut self, va: u32, priv_mode: bool) -> Option<u32> {
        if !priv_mode && va >= 0x8000_0000 {
            return None;
        }
        if (0x8000_0000..0xC000_0000).contains(&va) {
            return Some(va & 0x1FFF_FFFF);
        }
        if va >= 0xE000_0000 {
            return None;
        }
        let asid = self.asid();
        let ignore_asid = priv_mode && (self.mmucr & mmucr::SV) != 0;

        for &entry in &self.itlb {
            if entry.matches(va, asid, ignore_asid) {
                if !priv_mode && entry.pr == 0 {
                    return None;
                }
                return Some(entry.translate(va));
            }
        }
        for &u in &self.utlb {
            if u.matches(va, asid, ignore_asid) {
                let it = ItlbEntry::from_utlb(u);
                let slot = usize::from(self.itlb_next) & (ITLB_ENTRIES - 1);
                self.itlb[slot] = it;
                self.itlb_ptea[slot] = u.ptea;
                self.itlb_next = self.itlb_next.wrapping_add(1) & 3;
                if !priv_mode && it.pr == 0 {
                    return None;
                }
                return Some(it.translate(va));
            }
        }
        None
    }

    /// Translates a data read or write virtual address `va` when `MMUCR.AT == 1`.
    ///
    /// Caller has already handled P4 (`>= 0xE000_0000`) and OCRAM (`0x7C00_0000..=0x7FFF_FFFF`
    /// when `CCR.ORA == 1`).
    pub fn translate_data(
        &mut self,
        va: u32,
        is_write: bool,
        priv_mode: bool,
    ) -> Result<u32, MmuFault> {
        if !priv_mode && va >= 0x8000_0000 {
            self.tea = va;
            let expevt = if is_write { exc::ADDR_ERR_WRITE } else { exc::ADDR_ERR_READ };
            return Err(MmuFault { expevt, addr: va, vector: 0x100 });
        }
        if (0x8000_0000..0xC000_0000).contains(&va) {
            return Ok(va & 0x1FFF_FFFF);
        }
        let asid = self.asid();
        let ignore_asid = priv_mode && (self.mmucr & mmucr::SV) != 0;

        // Check MRU UTLB slot first before scanning all 64 entries.
        let mru = usize::from(self.last_utlb_hit & 63);
        let u_mru = self.utlb[mru];
        if u_mru.matches(va, asid, ignore_asid) {
            if is_write {
                let allowed = if priv_mode { (u_mru.pr & 1) != 0 } else { u_mru.pr == 3 };
                if !allowed {
                    return Err(self.record_fault(va, exc::TLB_PROT_WRITE, 0x100));
                }
                if !u_mru.dirty {
                    return Err(self.record_fault(va, exc::INITIAL_PAGE_WRITE, 0x100));
                }
            } else {
                let allowed = priv_mode || (u_mru.pr & 2) != 0;
                if !allowed {
                    return Err(self.record_fault(va, exc::TLB_PROT_READ, 0x100));
                }
            }
            return Ok(u_mru.translate(va));
        }

        for (idx, &u) in self.utlb.iter().enumerate() {
            if u.matches(va, asid, ignore_asid) {
                self.last_utlb_hit = idx as u8;
                if is_write {
                    let allowed = if priv_mode { (u.pr & 1) != 0 } else { u.pr == 3 };
                    if !allowed {
                        return Err(self.record_fault(va, exc::TLB_PROT_WRITE, 0x100));
                    }
                    if !u.dirty {
                        return Err(self.record_fault(va, exc::INITIAL_PAGE_WRITE, 0x100));
                    }
                } else {
                    let allowed = priv_mode || (u.pr & 2) != 0;
                    if !allowed {
                        return Err(self.record_fault(va, exc::TLB_PROT_READ, 0x100));
                    }
                }
                return Ok(u.translate(va));
            }
        }

        self.bump_urc();
        let expevt = if is_write { exc::TLB_MISS_WRITE } else { exc::TLB_MISS_READ };
        Err(self.record_fault(va, expevt, 0x400))
    }

    /// Read-only UTLB lookup for a 4 KiB-aligned Main RAM page (`size >= 1`, i.e.,
    /// 4 KiB / 64 KiB / 1 MiB) suitable for caching in a 4 KiB-indexed software TLB.
    ///
    /// Returns `Some((phys_page_4k, can_write))` where `can_write` is `true` only if
    /// the entry grants write permission in `priv_mode` AND has `dirty == true`.
    /// Returns `None` for 1 KiB pages, TLB misses, or unreadable entries.
    #[must_use]
    pub fn lookup_ram_page_4k(&self, va: u32, priv_mode: bool) -> Option<(u32, bool)> {
        if !priv_mode && va >= 0x8000_0000 {
            return None;
        }
        if (0x8000_0000..0xC000_0000).contains(&va) || va >= 0xE000_0000 {
            return None;
        }
        let asid = self.asid();
        let ignore_asid = priv_mode && (self.mmucr & mmucr::SV) != 0;
        let mru = self.utlb[usize::from(self.last_utlb_hit & 63)];
        if mru.matches(va, asid, ignore_asid) {
            if mru.size == 0 {
                return None;
            }
            let can_read = priv_mode || (mru.pr & 2) != 0;
            if !can_read {
                return None;
            }
            let can_write = mru.dirty && if priv_mode { (mru.pr & 1) != 0 } else { mru.pr == 3 };
            return Some((mru.translate(va) & !0xFFF, can_write));
        }
        for &u in &self.utlb {
            if u.matches(va, asid, ignore_asid) {
                if u.size == 0 {
                    return None; // Never cache 1 KiB pages in a 4 KiB soft-TLB
                }
                let can_read = priv_mode || (u.pr & 2) != 0;
                if !can_read {
                    return None;
                }
                let can_write = u.dirty && if priv_mode { (u.pr & 1) != 0 } else { u.pr == 3 };
                return Some((u.translate(va) & !0xFFF, can_write));
            }
        }
        None
    }

    /// Translates a Store Queue `PREF @va` (`0xE000_0000..=0xE3FF_FFFF`) target
    /// through UTLB when `MMUCR.AT == 1` (SH7750 Hardware Manual section 4.5.3).
    pub fn translate_sq(&mut self, va: u32, priv_mode: bool) -> Result<u32, MmuFault> {
        if !priv_mode && (self.mmucr & mmucr::SQMD) != 0 {
            self.tea = va;
            return Err(MmuFault { expevt: exc::ADDR_ERR_WRITE, addr: va, vector: 0x100 });
        }
        let asid = self.asid();
        let ignore_asid = priv_mode && (self.mmucr & mmucr::SV) != 0;
        for &u in &self.utlb {
            if u.matches(va, asid, ignore_asid) {
                let allowed = if priv_mode { (u.pr & 1) != 0 } else { u.pr == 3 };
                if !allowed {
                    return Err(self.record_fault(va, exc::TLB_PROT_WRITE, 0x100));
                }
                if !u.dirty {
                    return Err(self.record_fault(va, exc::INITIAL_PAGE_WRITE, 0x100));
                }
                return Ok(u.translate(va) & !0x1F);
            }
        }
        self.bump_urc();
        Err(self.record_fault(va, exc::TLB_MISS_WRITE, 0x400))
    }

    /// Reads from memory-mapped ITLB / UTLB arrays (`0xF200_0000..=0xF7FF_FFFF`).
    #[must_use]
    pub fn read_array(&self, addr: u32) -> u32 {
        match addr >> 24 {
            0xF2 => {
                let e = ((addr >> 8) & 3) as usize;
                self.itlb[e].addr_array_word()
            }
            0xF3 => {
                let e = ((addr >> 8) & 3) as usize;
                if (addr & 0x0080_0000) == 0 {
                    self.itlb[e].data1_word()
                } else {
                    u32::from(self.itlb_ptea[e])
                }
            }
            0xF6 => {
                let e = ((addr >> 8) & 63) as usize;
                self.utlb[e].addr_array_word()
            }
            0xF7 => {
                let e = ((addr >> 8) & 63) as usize;
                if (addr & 0x0080_0000) == 0 {
                    self.utlb[e].data1_word()
                } else {
                    u32::from(self.utlb[e].ptea)
                }
            }
            _ => 0,
        }
    }

    /// Writes to memory-mapped ITLB / UTLB arrays (`0xF200_0000..=0xF7FF_FFFF`).
    pub fn write_array(&mut self, addr: u32, val: u32) {
        match addr >> 24 {
            0xF2 => {
                if (addr & 0x80) != 0 {
                    // Associative ITLB address write.
                    let vpn = val & 0xFFFF_FC00;
                    let asid = (val & 0xFF) as u8;
                    let valid = (val & (1 << 8)) != 0;
                    for entry in &mut self.itlb {
                        let mask = entry.vpn_mask();
                        if entry.valid
                            && (entry.vpn & mask) == (vpn & mask)
                            && (entry.shared || entry.asid == asid)
                        {
                            entry.valid = valid;
                        }
                    }
                } else {
                    let e = ((addr >> 8) & 3) as usize;
                    self.itlb[e].vpn = val & 0xFFFF_FC00;
                    self.itlb[e].valid = (val & (1 << 8)) != 0;
                    self.itlb[e].asid = (val & 0xFF) as u8;
                }
            }
            0xF3 => {
                let e = ((addr >> 8) & 3) as usize;
                if (addr & 0x0080_0000) == 0 {
                    self.itlb[e].set_from_data1(val);
                } else {
                    self.itlb_ptea[e] = (val & 0xF) as u8;
                }
            }
            0xF6 => {
                if (addr & 0x80) != 0 {
                    // Associative UTLB (and ITLB) address write.
                    let vpn = val & 0xFFFF_FC00;
                    let asid = (val & 0xFF) as u8;
                    let valid = (val & (1 << 8)) != 0;
                    let dirty = (val & (1 << 9)) != 0;
                    for entry in &mut self.utlb {
                        let mask = entry.vpn_mask();
                        if entry.valid
                            && (entry.vpn & mask) == (vpn & mask)
                            && (entry.shared || entry.asid == asid)
                        {
                            entry.valid = valid;
                            entry.dirty = dirty;
                        }
                    }
                    for entry in &mut self.itlb {
                        let mask = entry.vpn_mask();
                        if entry.valid
                            && (entry.vpn & mask) == (vpn & mask)
                            && (entry.shared || entry.asid == asid)
                        {
                            entry.valid = valid;
                        }
                    }
                } else {
                    let e = ((addr >> 8) & 63) as usize;
                    self.utlb[e].vpn = val & 0xFFFF_FC00;
                    self.utlb[e].dirty = (val & (1 << 9)) != 0;
                    self.utlb[e].valid = (val & (1 << 8)) != 0;
                    self.utlb[e].asid = (val & 0xFF) as u8;
                }
            }
            0xF7 => {
                let e = ((addr >> 8) & 63) as usize;
                if (addr & 0x0080_0000) == 0 {
                    self.utlb[e].set_from_data1(val);
                } else {
                    self.utlb[e].ptea = (val & 0xF) as u8;
                }
            }
            _ => {}
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.full_epoch = self.full_epoch.wrapping_add(1);
    }
}
