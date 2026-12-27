//! SH-4 cache control (`CCR`), Store Queues (`SQ0`/`SQ1`), and 8 KiB Operand
//! Cache RAM (`OCRAM` at `0x7C00_0000` when `CCR.ORA == 1`).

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
    /// targeting Store Queue area `0xE000_0000..=0xE3FF_FFFF`.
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
    pub const fn queue_mut(&mut self, idx: usize) -> &mut [u8; 32] {
        if idx == 0 { &mut self.sq0 } else { &mut self.sq1 }
    }
}

/// SH-4 cache control state, Store Queues, and Operand Cache RAM.
#[derive(Clone, Debug)]
pub struct CacheState {
    /// Cache Control Register (`CCR`).
    pub ccr: u32,
    /// Two 32-byte Store Queues and `QACR0`/`QACR1`.
    pub sq: StoreQueues,
    /// 8 KiB Operand Cache RAM mapped at `0x7C00_0000..=0x7FFF_FFFF` when `CCR.ORA == 1`.
    pub ocram: Vec<u8>,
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
        Self { ccr: 0, sq: StoreQueues::default(), ocram: vec![0; OCRAM_LEN] }
    }

    /// Resets cache control, store queues, and OCRAM.
    pub fn reset(&mut self) {
        self.ccr = 0;
        self.sq.reset();
        self.ocram.fill(0);
    }

    /// Whether Operand Cache RAM (`0x7C00_0000`) is enabled (`CCR.ORA == 1`).
    #[inline]
    #[must_use]
    pub const fn ocram_enabled(&self) -> bool {
        (self.ccr & ccr::ORA) != 0
    }
}
