//! The SH7709S cache as a timing model: 16 KiB for instructions and data together, 4 ways of 256
//! sets of 16-byte lines, least recently used line replaced, write-back or write-through.
//!
//! Only tags are kept. Memory itself is always up to date, so programs see coherent memory
//! whatever they do with the cache; what a hit, a miss or an uncached access costs follows the
//! bus state controller's registers ([`Timing`]).
//!
//! Two tables answer the common case with one compare: for each set, the line used last
//! ([`Cache::mru`]), and the same line when it can be written with nothing more to do
//! ([`Cache::mru_w`]: already dirty, and holding no decoded code).

use crate::{Bus, Sh3};

/// No line: not a possible line number (28 bits).
pub const NONE: u32 = u32::MAX;

/// `CCR` bits.
pub mod ccr {
    /// Cache enable.
    pub const CE: u32 = 1;
    /// Write-through in `P0`/`U0`/`P3`.
    pub const WT: u32 = 1 << 1;
    /// Write-back in `P1`.
    pub const CB: u32 = 1 << 2;
    /// Flush (reads as 0).
    pub const CF: u32 = 1 << 3;
}

/// CPU cycles of bus accesses to each 64 MiB area, from the bus state controller.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Timing {
    /// One access of up to the bus width.
    pub single: [u32; 8],
    /// The bus width in bytes.
    pub width: [u32; 8],
    /// Filling a cache line.
    pub fill: [u32; 8],
    /// Writing a line back.
    pub back: [u32; 8],
}

/// Cache tags and replacement state.
#[derive(Clone, Debug)]
pub struct Cache {
    /// Physical line number in each way of each set, [`NONE`] when empty.
    pub(crate) tags: [[u32; 4]; 256],
    /// Ways of each set from least to most recently used, two bits each from bit 0.
    pub(crate) order: [u8; 256],
    /// Which ways hold written data.
    pub(crate) dirty: [u8; 256],
    /// `CCR`.
    pub(crate) ccr: u32,
    /// The line (address over 16, as the program gave it) used last in each set (derived).
    pub(crate) mru: [u32; 256],
    /// The same when a write to it needs nothing but the write (derived).
    pub(crate) mru_w: [u32; 256],
    /// Lines of main RAM that decoded blocks were made from (derived).
    pub(crate) code_lines: Vec<u8>,
    /// Misses and uncached accesses so far, for the idle skip (derived).
    pub(crate) events: u64,
    /// Costs (derived from the bus state controller).
    pub(crate) timing: Timing,
}

/// Ways 0, 1, 2, 3 from least to most recently used.
const ORDER: u8 = 0b11_10_01_00;

impl Default for Cache {
    fn default() -> Self {
        Self::new()
    }
}

impl Cache {
    /// An empty cache, switched off.
    #[must_use]
    pub fn new() -> Self {
        Self {
            tags: [[NONE; 4]; 256],
            order: [ORDER; 256],
            dirty: [0; 256],
            ccr: 0,
            mru: [NONE; 256],
            mru_w: [NONE; 256],
            code_lines: Vec::new(),
            events: 0,
            timing: Timing::default(),
        }
    }

    /// Forgets the one-compare tables.
    pub(crate) fn forget(&mut self) {
        self.mru = [NONE; 256];
        self.mru_w = [NONE; 256];
    }

    /// Empties the cache without writing anything back, as `CCR.CF` does.
    pub(crate) fn flush(&mut self) {
        self.tags = [[NONE; 4]; 256];
        self.order = [ORDER; 256];
        self.dirty = [0; 256];
        self.forget();
    }

    /// Whether accesses to `addr` go through the cache.
    #[inline]
    pub(crate) fn cached(&self, addr: u32) -> bool {
        self.ccr & ccr::CE != 0 && addr >> 29 != 5
    }

    /// Whether writes to `addr` stay in the cache.
    fn writes_back(&self, addr: u32) -> bool {
        if addr >> 29 == 4 { self.ccr & ccr::CB != 0 } else { self.ccr & ccr::WT == 0 }
    }

    /// Makes `way` the most recently used of `set`.
    #[inline]
    fn touch(&mut self, set: usize, way: u8) {
        let order = self.order[set];
        let mut out = 0u8;
        let mut shift = 0;
        for i in 0..4 {
            let w = (order >> (i * 2)) & 3;
            if w != way {
                out |= w << shift;
                shift += 2;
            }
        }
        self.order[set] = out | way << 6;
    }

    /// The cost of reading or writing `size` bytes at `addr` past the cache.
    #[inline]
    pub(crate) fn uncached(&self, addr: u32, size: u32) -> u32 {
        let area = ((addr >> 26) & 7) as usize;
        self.timing.single[area] * size.div_ceil(self.timing.width[area].max(1))
    }

    /// One access that the tables did not answer: its cost, and the tables brought up to date.
    pub(crate) fn access(&mut self, addr: u32, size: u32, write: bool) -> u32 {
        self.events += 1;
        if !self.cached(addr) {
            // Writes to a line that the cache holds are not seen by it; programs flush first.
            return self.uncached(addr, size);
        }
        let line = (addr & 0x1FFF_FFFF) >> 4;
        let area = ((addr >> 26) & 7) as usize;
        let set = (line & 0xFF) as usize;
        let back = self.writes_back(addr);
        let mut cost = 0;
        let way = match self.tags[set].iter().position(|&t| t == line) {
            Some(w) => {
                self.events -= 1;
                w as u8
            }
            None if write && !back => {
                return self.uncached(addr, size);
            }
            None => {
                let w = self.order[set] & 3;
                cost += self.timing.fill[area];
                if self.dirty[set] & 1 << w != 0 {
                    let old = ((self.tags[set][usize::from(w)] >> 22) & 7) as usize;
                    cost += self.timing.back[old];
                    self.dirty[set] &= !(1 << w);
                }
                self.tags[set][usize::from(w)] = line;
                w
            }
        };
        self.touch(set, way);
        if write {
            if back {
                self.dirty[set] |= 1 << way;
            } else {
                cost += self.uncached(addr, size);
            }
        }
        let virt = addr >> 4;
        self.mru[set] = virt;
        self.mru_w[set] = if self.dirty[set] & 1 << way != 0 && back { virt } else { NONE };
        cost
    }
}

impl Sh3 {
    /// Charges fetching code from `line` (address over 16).
    #[cold]
    #[inline(never)]
    pub(crate) fn fetch_line(&mut self, line: u32) {
        if self.cache.cached(line << 4) {
            let cost = self.cache.access(line << 4, 4, false);
            self.cycles += u64::from(cost);
        }
    }

    /// Charges a read of main RAM or ROM that the tables did not answer.
    #[cold]
    #[inline(never)]
    pub(crate) fn load_line(&mut self, addr: u32, size: u32) {
        let cost = self.cache.access(addr, size, false);
        self.cycles += u64::from(cost);
    }

    /// Charges a write to main RAM that the tables did not answer, and finds writes to code.
    #[cold]
    #[inline(never)]
    pub(crate) fn store_line<B: Bus>(&mut self, bus: &B, addr: u32, size: u32) {
        let cost = self.cache.access(addr, size, true);
        self.cycles += u64::from(cost);
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base()) >> 4;
        if self.cache.code_lines.get(off as usize).is_some_and(|&c| c != 0) {
            self.code_stale = true;
            self.cache.mru_w[(addr >> 4 & 0xFF) as usize] = NONE;
        }
    }
}
