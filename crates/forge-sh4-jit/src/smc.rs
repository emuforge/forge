//! Two-level Self-Modifying Code (SMC) tracking bitmap for SH-4 Main RAM
//! (up to 16 MiB Dreamcast Main RAM at physical `0x0C00_0000`).
//!
//! - **Level 1 (`code_pages`):** 1 byte per 4 KiB page (`4,096` entries = 4 KiB,
//!   L1D-resident), checked inline by compiled RAM stores in 2 instructions.
//! - **Level 2 (`halfword_bitmap`):** 1 bit per 16-bit SH-4 instruction halfword
//!   (`131,072` x `u64` = 1 MiB) so data writes sharing a 4 KiB page with code
//!   avoid false invalidations while true SMC and external DMA writes stay exact.

/// Maximum tracked Main RAM size (16 MiB Dreamcast Main RAM).
pub const MAX_RAM_SIZE: usize = 16 * 1024 * 1024;
/// 4 KiB hardware page size for Level-1 SMC tracking.
pub const PAGE_SIZE: usize = 4096;
/// Shift to convert a RAM byte offset to a 4 KiB page index.
pub const PAGE_SHIFT: u32 = 12;
/// Number of 4 KiB pages in 16 MiB RAM (`4,096`).
pub const RAM_PAGES: usize = MAX_RAM_SIZE / PAGE_SIZE;
/// Number of `u64` words in the Level-2 per-halfword bitmap (`4,096 * 32 = 131,072`).
const HALFWORD_BITMAP_LEN: usize = (MAX_RAM_SIZE / 2) / 64;

/// Two-level SMC bitmap covering up to 16 MiB of SH-4 Main RAM.
pub struct SmcBitmap {
    /// Level 1: non-zero if any compiled block covers this 4 KiB RAM page.
    pub code_pages: Box<[u8; RAM_PAGES + 1]>,
    /// Level 2: 1 bit per 16-bit instruction halfword (`ram_off >> 1`).
    pub halfword_bitmap: Box<[u64; HALFWORD_BITMAP_LEN]>,
    /// Compiled block keys indexed by 4 KiB RAM page for targeted eviction.
    page_blocks: Vec<Vec<u64>>,
}

impl Default for SmcBitmap {
    fn default() -> Self {
        Self::new()
    }
}

impl SmcBitmap {
    /// Allocates an empty two-level SMC bitmap.
    #[must_use]
    pub fn new() -> Self {
        Self {
            code_pages: Box::new([0u8; RAM_PAGES + 1]),
            halfword_bitmap: vec![0u64; HALFWORD_BITMAP_LEN]
                .into_boxed_slice()
                .try_into()
                .expect("halfword bitmap size"),
            page_blocks: (0..RAM_PAGES).map(|_| Vec::new()).collect(),
        }
    }

    /// Clears all tracked pages and halfword bits.
    pub fn clear(&mut self) {
        self.code_pages.fill(0);
        self.halfword_bitmap.fill(0);
        for bucket in &mut self.page_blocks {
            bucket.clear();
        }
    }

    /// Marks the RAM byte range `[ram_off, ram_off + byte_len)` as containing
    /// compiled SH-4 instructions belonging to `block_key`.
    pub fn mark_block(&mut self, ram_off: u32, byte_len: u32, block_key: u64) {
        if byte_len == 0 {
            return;
        }
        let start = ram_off as usize;
        if start >= MAX_RAM_SIZE {
            return;
        }
        let end = start.saturating_add(byte_len as usize).min(MAX_RAM_SIZE);
        let first_page = start >> PAGE_SHIFT;
        let last_page = (end - 1) >> PAGE_SHIFT;
        for page in first_page..=last_page {
            self.code_pages[page] = 1;
            let bucket = &mut self.page_blocks[page];
            if !bucket.contains(&block_key) {
                bucket.push(block_key);
            }
        }

        let mut addr = start & !1;
        while addr < end {
            let hw = addr >> 1;
            self.halfword_bitmap[hw >> 6] |= 1u64 << (hw & 63);
            addr += 2;
        }
    }

    /// Returns `true` if any compiled SH-4 halfword overlaps `[ram_off, ram_off + len)`.
    #[inline]
    #[must_use]
    pub fn range_has_code(&self, ram_off: u32, len: u32) -> bool {
        if len == 0 {
            return false;
        }
        let start = ram_off as usize;
        if start >= MAX_RAM_SIZE {
            return false;
        }
        let end = start.saturating_add(len as usize).min(MAX_RAM_SIZE);
        let first_page = start >> PAGE_SHIFT;
        let last_page = (end - 1) >> PAGE_SHIFT;
        let mut any_page = false;
        for page in first_page..=last_page {
            if self.code_pages[page] != 0 {
                any_page = true;
                break;
            }
        }
        if !any_page {
            return false;
        }

        let first_hw = start >> 1;
        let last_hw = (end - 1) >> 1;
        for hw in first_hw..=last_hw {
            if (self.halfword_bitmap[hw >> 6] & (1u64 << (hw & 63))) != 0 {
                return true;
            }
        }
        false
    }

    /// Collects and clears all block keys covering the 4 KiB page(s) touched by
    /// `[ram_off, ram_off + len)`, resetting their L1/L2 bitmap bits.
    pub fn invalidate_range(&mut self, ram_off: u32, len: u32, out_keys: &mut Vec<u64>) {
        if len == 0 {
            return;
        }
        let start = ram_off as usize;
        if start >= MAX_RAM_SIZE {
            return;
        }
        let end = start.saturating_add(len as usize).min(MAX_RAM_SIZE);
        let first_page = start >> PAGE_SHIFT;
        let last_page = (end - 1) >> PAGE_SHIFT;

        for page in first_page..=last_page {
            if self.code_pages[page] == 0 {
                continue;
            }
            self.code_pages[page] = 0;
            let base_word = page * 32; // 2048 halfwords / 64 bits = 32 u64s per 4 KiB page
            for w in &mut self.halfword_bitmap[base_word..base_word + 32] {
                *w = 0;
            }
            out_keys.append(&mut self.page_blocks[page]);
        }
    }
}
