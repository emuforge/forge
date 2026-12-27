//! SH-4 Memory Management Unit (MMU): 64-entry UTLB and 4-entry ITLB.
//!
//! Follows Hitachi's *SH7750 Series Hardware Manual*, Chapter 3 (MMU).

/// Number of Unified TLB (UTLB) entries on SH-4.
pub const UTLB_ENTRIES: usize = 64;
/// Number of Instruction TLB (ITLB) entries on SH-4.
pub const ITLB_ENTRIES: usize = 4;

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
    /// Protection bit (`PR`).
    pub pr: u8,
    /// Cacheability (`C`).
    pub cacheable: bool,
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
    }

    /// Returns whether address translation is enabled (`MMUCR.AT == 1`).
    #[inline]
    #[must_use]
    pub const fn enabled(&self) -> bool {
        (self.mmucr & 1) != 0
    }
}
