//! SH-4 cache control (`CCR`), Store Queues (`SQ0`/`SQ1`), 8 KiB Operand
//! Cache RAM (`OCRAM` at `0x7C00_0000` when `CCR.ORA == 1`), and per-32-byte
//! line self-modifying-code tracking for the decoded block cache.

/// Size of Operand Cache RAM (`OCRAM`) in bytes when `CCR.ORA` is enabled (8 KiB).
pub const OCRAM_LEN: usize = 8 * 1024;

/// Cache Control Register (`CCR`, `0xFF00_001C`) bit masks.
pub mod ccr {
    /// Operand cache enable.
    pub const OCE: u32 = 1 << 0;
    /// Write-through mode for P0/U0/P3.
    pub const WT: u32 = 1 << 1;
    /// Copy-back mode for P1.
    pub const CB: u32 = 1 << 2;
    /// Operand cache invalidation bit.
    pub const OCI: u32 = 1 << 3;
    /// Operand cache RAM mode (splits 16 KiB OC into 8 KiB cache + 8 KiB OCRAM).
    pub const ORA: u32 = 1 << 5;
    /// Operand cache index mode.
    pub const OIX: u32 = 1 << 7;
    /// Instruction cache enable.
    pub const ICE: u32 = 1 << 8;
    /// Instruction cache invalidation bit.
    pub const ICI: u32 = 1 << 11;
    /// Instruction cache index mode.
    pub const IIX: u32 = 1 << 15;
    /// Enhanced mode (SH7750R).
    pub const EMODE: u32 = 1 << 31;
    /// Persistent bits retained when writing `CCR` (`OCI` and `ICI` self-clear).
    pub const PERSIST: u32 = OCE | WT | CB | ORA | OIX | ICE | IIX | EMODE;
}

/// The SH-4's two 32-byte Store Queues (`SQ0`, `SQ1`) and area registers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoreQueues {
    /// Store Queue 0 (`addr bit 5 == 0`, 32 bytes).
    pub sq0: [u8; 32],
    /// Store Queue 1 (`addr bit 5 == 1`, 32 bytes).
    pub sq1: [u8; 32],
    /// Queue Address Control Register 0 (`0xFF00_0038`).
    pub qacr0: u32,
    /// Queue Address Control Register 1 (`0xFF00_003C`).
    pub qacr1: u32,
}

impl StoreQueues {
    /// Resets both store queues and area registers.
    pub fn reset(&mut self) {
        self.sq0 = [0; 32];
        self.sq1 = [0; 32];
        self.qacr0 = 0;
        self.qacr1 = 0;
    }

    /// Resolves the 29-bit physical burst destination address for a `PREF @addr`
    /// targeting Store Queue area `0xE000_0000..=0xE3FF_FFFF` when `MMUCR.AT == 0`.
    #[inline]
    #[must_use]
    pub const fn resolve_target(&self, addr: u32) -> (usize, u32) {
        let idx = ((addr >> 5) & 1) as usize;
        let qacr = if idx == 0 { self.qacr0 } else { self.qacr1 };
        let area = (qacr & 0x1C) << 24;
        let phys = (area | (addr & 0x03FF_FFE0)) & 0x1FFF_FFFF;
        (idx, phys)
    }

    /// Returns a reference to Store Queue `idx` (`0` or `1`).
    #[inline]
    #[must_use]
    pub const fn queue(&self, idx: usize) -> &[u8; 32] {
        if idx == 0 { &self.sq0 } else { &self.sq1 }
    }

    /// Returns a mutable reference to Store Queue `idx` (`0` or `1`).
    #[inline]
    #[must_use]
    pub const fn queue_mut(&mut self, idx: usize) -> &mut [u8; 32] {
        if idx == 0 { &mut self.sq0 } else { &mut self.sq1 }
    }

    /// Reads `size` (`1`, `2`, `4`, or `8`) little-endian bytes from the Store
    /// Queue addressed by `addr` (`0xE000_0000..=0xE3FF_FFFF`).
    #[inline]
    #[must_use]
    pub fn read_le(&self, addr: u32, size: u32) -> u64 {
        let q = self.queue(((addr >> 5) & 1) as usize);
        let off = (addr & 0x1F) as usize;
        match size {
            1 => u64::from(q[off]),
            2 => u64::from(u16::from_le_bytes([q[off & 30], q[(off & 30) + 1]])),
            4 => {
                let o = off & 28;
                u64::from(u32::from_le_bytes([q[o], q[o + 1], q[o + 2], q[o + 3]]))
            }
            _ => {
                let o = off & 24;
                u64::from_le_bytes([
                    q[o],
                    q[o + 1],
                    q[o + 2],
                    q[o + 3],
                    q[o + 4],
                    q[o + 5],
                    q[o + 6],
                    q[o + 7],
                ])
            }
        }
    }

    /// Writes `size` (`1`, `2`, `4`, or `8`) little-endian bytes into the Store
    /// Queue addressed by `addr` (`0xE000_0000..=0xE3FF_FFFF`).
    #[inline]
    pub fn write_le(&mut self, addr: u32, size: u32, val: u64) {
        let q = self.queue_mut(((addr >> 5) & 1) as usize);
        let off = (addr & 0x1F) as usize;
        match size {
            1 => q[off] = val as u8,
            2 => {
                let o = off & 30;
                q[o..o + 2].copy_from_slice(&(val as u16).to_le_bytes());
            }
            4 => {
                let o = off & 28;
                q[o..o + 4].copy_from_slice(&(val as u32).to_le_bytes());
            }
            _ => {
                let o = off & 24;
                q[o..o + 8].copy_from_slice(&val.to_le_bytes());
            }
        }
    }
}

/// Bitmask of halfwords within a 32-byte cache line touched by a `size`-byte
/// access at offset `addr`.
#[inline]
#[must_use]
pub const fn halfwords_32(addr: u32, size: u32) -> u16 {
    let first = (addr >> 1) & 15;
    let end = (addr & 31) + size - 1;
    let last = (if end > 31 { 31 } else { end }) >> 1;
    (0xFFFFu32 >> (15 - last) & (0xFFFFu32 << first)) as u16
}

/// SH-4 cache control state, Store Queues, Operand Cache RAM, and SMC line map.
#[derive(Clone, Debug)]
pub struct CacheState {
    /// Cache Control Register (`CCR`).
    pub ccr: u32,
    /// Two 32-byte Store Queues and `QACR0`/`QACR1`.
    pub sq: StoreQueues,
    /// 8 KiB Operand Cache RAM mapped at `0x7C00_0000..=0x7FFF_FFFF` when `CCR.ORA == 1`.
    pub ocram: Vec<u8>,
    /// Derived L1 4 KiB page filter: non-zero if any decoded instruction resides
    /// in the corresponding 4 KiB physical RAM page.
    pub(crate) code_pages: Vec<u8>,
    /// Derived per-32-byte-line halfword bitmask of decoded instructions in RAM
    /// (indexed by `(phys - ram_base) >> 5`, 16 halfwords per 32-byte line).
    pub(crate) code_lines: Vec<u16>,
}

impl Default for CacheState {
    fn default() -> Self {
        Self::new()
    }
}

impl CacheState {
    /// Creates a reset [`CacheState`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            ccr: 0,
            sq: StoreQueues::default(),
            ocram: vec![0; OCRAM_LEN],
            code_pages: Vec::new(),
            code_lines: Vec::new(),
        }
    }

    /// Resets cache control, store queues, OCRAM, and SMC tracking.
    pub fn reset(&mut self) {
        self.ccr = 0;
        self.sq.reset();
        self.ocram.fill(0);
        self.code_pages.clear();
        self.code_lines.clear();
    }

    /// Whether Operand Cache RAM (`0x7C00_0000`) is enabled (`CCR.ORA == 1`).
    #[inline]
    #[must_use]
    pub const fn ocram_enabled(&self) -> bool {
        (self.ccr & ccr::ORA) != 0
    }

    /// Translates an address in `0x7C00_0000..=0x7FFF_FFFF` to an 8 KiB OCRAM
    /// byte offset.
    ///
    /// Per the SH7750 Hardware Manual (section 4.4.4), OCRAM is split into two
    /// 4 KiB banks: bits `[11:0]` select the byte within a 4 KiB bank, and
    /// bit `12` (or bit `13` when `CCR.OIX == 1`, though standard mode uses bit
    /// `12` / `0x1000`) selects the bank. Mirroring `addr & 0x1FFF` covers the
    /// full contiguous 8 KiB window `0x7C00_0000..=0x7C00_1FFF` and its mirrors.
    #[inline]
    #[must_use]
    pub const fn ocram_offset(addr: u32) -> usize {
        (addr as usize) & (OCRAM_LEN - 1)
    }

    /// Reads `size` (`1`, `2`, `4`, or `8`) little-endian bytes from OCRAM.
    #[inline]
    #[must_use]
    pub fn read_ocram(&self, addr: u32, size: u32) -> u64 {
        let off = Self::ocram_offset(addr);
        let mem = &self.ocram;
        match size {
            1 => u64::from(mem[off]),
            2 => {
                let o = off & (OCRAM_LEN - 2);
                u64::from(u16::from_le_bytes([mem[o], mem[o + 1]]))
            }
            4 => {
                let o = off & (OCRAM_LEN - 4);
                u64::from(u32::from_le_bytes([mem[o], mem[o + 1], mem[o + 2], mem[o + 3]]))
            }
            _ => {
                let o = off & (OCRAM_LEN - 8);
                u64::from_le_bytes([
                    mem[o],
                    mem[o + 1],
                    mem[o + 2],
                    mem[o + 3],
                    mem[o + 4],
                    mem[o + 5],
                    mem[o + 6],
                    mem[o + 7],
                ])
            }
        }
    }

    /// Writes `size` (`1`, `2`, `4`, or `8`) little-endian bytes into OCRAM.
    #[inline]
    pub fn write_ocram(&mut self, addr: u32, size: u32, val: u64) {
        let off = Self::ocram_offset(addr);
        let mem = &mut self.ocram;
        match size {
            1 => mem[off] = val as u8,
            2 => {
                let o = off & (OCRAM_LEN - 2);
                mem[o..o + 2].copy_from_slice(&(val as u16).to_le_bytes());
            }
            4 => {
                let o = off & (OCRAM_LEN - 4);
                mem[o..o + 4].copy_from_slice(&(val as u32).to_le_bytes());
            }
            _ => {
                let o = off & (OCRAM_LEN - 8);
                mem[o..o + 8].copy_from_slice(&val.to_le_bytes());
            }
        }
    }

    /// Writes `CCR`, returning `true` if decoded instructions should be dropped
    /// (on `ICI`, `ICE`, or `ORA` transitions).
    pub fn write_ccr(&mut self, val: u32) -> bool {
        let old = self.ccr;
        let new = val & ccr::PERSIST;
        self.ccr = new;
        (val & ccr::ICI) != 0 || ((old ^ new) & (ccr::ICE | ccr::ORA)) != 0
    }
}
