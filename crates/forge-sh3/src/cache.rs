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
    /// One read of up to the bus width.
    pub single: [u32; 8],
    /// One write of up to the bus width.
    pub write: [u32; 8],
    /// Idle time after a read before another area is accessed.
    pub turn: [u32; 8],
    /// The bus width in bytes.
    pub width: [u32; 8],
    /// Filling a cache line.
    pub fill: [u32; 8],
    /// Writing a line back.
    pub back: [u32; 8],
    /// What has to pass after a read before the next access to the area (SDRAM's precharge).
    pub rest: [u32; 8],
    /// The same after a write (with SDRAM's write recovery).
    pub rest_write: [u32; 8],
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
    /// For each line of main RAM, a bit for each halfword that decoded blocks were made from
    /// (derived).
    pub(crate) code_lines: Vec<u8>,
    /// The cycle the external bus is free: write-backs and buffered writes go on after the
    /// instruction that caused them.
    pub(crate) bus_free: u64,
    /// Lines filled so far, for the idle skip (derived).
    pub(crate) misses: u64,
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
            bus_free: 0,
            misses: 0,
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
    #[inline]
    fn writes_back(&self, addr: u32) -> bool {
        if addr >> 29 == 4 { self.ccr & ccr::CB != 0 } else { self.ccr & ccr::WT == 0 }
    }

    /// The time of reading `size` bytes at `addr` past the cache.
    #[inline]
    pub(crate) fn uncached(&self, addr: u32, size: u32) -> u32 {
        let area = ((addr >> 26) & 7) as usize;
        self.timing.single[area] * size.div_ceil(self.timing.width[area].max(1))
    }

    /// The time of writing them.
    #[inline]
    pub(crate) fn uncached_write(&self, addr: u32, size: u32) -> u32 {
        let area = ((addr >> 26) & 7) as usize;
        self.timing.write[area] * size.div_ceil(self.timing.width[area].max(1))
    }

    /// The time of one unit of a DMA transfer: a read and a write. What the destination has to
    /// recover from passes while the source is read.
    pub(crate) fn dma_unit(&self, from: u32, to: u32, size: u32) -> u64 {
        let (a, b) = ((from >> 26 & 7) as usize, (to >> 26 & 7) as usize);
        let read = self.uncached(from, size);
        let t = &self.timing;
        let wait = if a == b {
            t.rest[a] + t.rest_write[b]
        } else {
            t.turn[a] + t.rest_write[b].saturating_sub(read + t.turn[a])
        };
        u64::from(read + wait + self.uncached_write(to, size))
    }

    /// Reads past the cache at cycle `at`: how long the CPU waits.
    pub(crate) fn bus_read(&mut self, addr: u32, size: u32, at: u64) -> u64 {
        let area = ((addr >> 26) & 7) as usize;
        let done = at.max(self.bus_free) + u64::from(self.uncached(addr, size));
        self.bus_free = done + u64::from(self.timing.rest[area]);
        done - at
    }

    /// Writes past the cache at cycle `at`. The write waits in a buffer, so the CPU waits only for
    /// the bus to be free.
    pub(crate) fn bus_write(&mut self, addr: u32, size: u32, at: u64) -> u64 {
        let area = ((addr >> 26) & 7) as usize;
        let start = at.max(self.bus_free);
        let time = self.uncached_write(addr, size) + self.timing.rest_write[area];
        self.bus_free = start + u64::from(time);
        start - at
    }

    /// One access at cycle `at` that the tables did not answer: how long the CPU waits. The tables
    /// are brought up to date.
    #[inline]
    pub(crate) fn access(&mut self, addr: u32, size: u32, write: bool, at: u64) -> u64 {
        let line = (addr & 0x1FFF_FFFF) >> 4;
        let set = (line & 0xFF) as usize;
        let back = self.writes_back(addr);
        if self.cached(addr)
            && (!write || back)
            && let Some(way) = self.tags[set].iter().position(|&t| t == line)
        {
            self.order[set] = TOUCH[usize::from(self.order[set])][way];
            if write {
                self.dirty[set] |= 1 << way;
            }
            self.mru[set] = addr >> 4;
            let dirty = back && self.dirty[set] & 1 << way != 0;
            self.mru_w[set] = if dirty { addr >> 4 } else { NONE };
            return 0;
        }
        self.miss(addr, size, write, at)
    }

    #[cold]
    #[inline(never)]
    fn miss(&mut self, addr: u32, size: u32, write: bool, at: u64) -> u64 {
        if !self.cached(addr) || write && !self.writes_back(addr) {
            // Written through: a line that the cache holds is up to date either way.
            return if write {
                self.bus_write(addr, size, at)
            } else {
                self.bus_read(addr, size, at)
            };
        }
        self.misses += 1;
        let line = (addr & 0x1FFF_FFFF) >> 4;
        let area = ((addr >> 26) & 7) as usize;
        let set = (line & 0xFF) as usize;
        let way = usize::from(self.order[set] & 3);
        let done = at.max(self.bus_free) + u64::from(self.timing.fill[area]);
        self.bus_free = done + u64::from(self.timing.rest[area]);
        if self.dirty[set] & 1 << way != 0 {
            // The old line waits in the write-back buffer until the new one is in.
            let old = ((self.tags[set][way] >> 22) & 7) as usize;
            self.bus_free += u64::from(self.timing.back[old] + self.timing.rest_write[old]);
        }
        self.dirty[set] = self.dirty[set] & !(1 << way) | u8::from(write) << way;
        self.tags[set][way] = line;
        self.order[set] = TOUCH[usize::from(self.order[set])][way];
        self.mru[set] = addr >> 4;
        self.mru_w[set] = if write { addr >> 4 } else { NONE };
        done - at
    }
}

/// `TOUCH[order][way]`: the order once `way` is the most recently used.
static TOUCH: [[u8; 4]; 256] = {
    let mut t = [[0; 4]; 256];
    let mut order = 0;
    while order < 256 {
        let mut way = 0;
        while way < 4 {
            let (mut out, mut shift, mut i) = (0, 0, 0);
            while i < 4 {
                let w = (order >> (i * 2)) & 3;
                if w != way && shift < 6 {
                    out |= w << shift;
                    shift += 2;
                }
                i += 1;
            }
            t[order][way] = (out | way << 6) as u8;
            way += 1;
        }
        order += 1;
    }
    t
};

/// The halfwords of a line that `size` bytes at `addr` touch, a bit each.
pub(crate) fn halfwords(addr: u32, size: u32) -> u8 {
    let first = addr >> 1 & 7;
    let last = ((addr & 15) + size - 1).min(15) >> 1;
    (0xFFu32 >> (7 - last) & 0xFF << first) as u8
}

impl Sh3 {
    /// Charges fetching code from `line` (address over 16), `cyc` cycles into the block.
    #[inline(never)]
    pub(crate) fn fetch_line(&mut self, line: u32, cyc: u8) {
        if self.cache.cached(line << 4) {
            let at = self.cycles + u64::from(cyc);
            self.cycles += self.cache.access(line << 4, 4, false, at);
        }
    }

    /// Charges a read of main RAM or ROM that the tables did not answer.
    #[inline(never)]
    pub(crate) fn load_line(&mut self, addr: u32, size: u32, cyc: u8) {
        let at = self.cycles + u64::from(cyc);
        self.cycles += self.cache.access(addr, size, false, at);
    }

    /// Charges a write to main RAM that the tables did not answer, and finds writes to code.
    #[inline(never)]
    pub(crate) fn store_line<B: Bus>(&mut self, bus: &B, addr: u32, size: u32, cyc: u8) {
        let at = self.cycles + u64::from(cyc);
        self.cycles += self.cache.access(addr, size, true, at);
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        let code = self.cache.code_lines.get(off as usize >> 4).copied().unwrap_or(0);
        if code != 0 {
            // Every write to this line comes here.
            self.cache.mru_w[(addr >> 4 & 0xFF) as usize] = NONE;
            if code & halfwords(off, size) != 0 {
                self.drop_code();
            }
        }
    }
}
