//! The SH7709S's on-chip modules.
//!
//! Interrupt controller, timer unit, DMA controller (auto-request transfers), I/O ports, the
//! cache control register, and what the bus state and clock controllers set for timing. The
//! registers of the other modules (serial, real-time clock, A/D, MMU, user break) hold what is
//! written and do nothing.

use crate::{
    Bus, Sh3,
    cache::{NONE, Timing, ccr, halfwords},
};

/// One 32-bit down counter of the timer unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Timer {
    /// Reload value.
    pub tcor: u32,
    /// The count at cycle `base`.
    pub tcnt: u32,
    /// Control: clock, underflow interrupt enable (bit 5), underflow flag (bit 8).
    pub tcr: u16,
    /// Running (`TSTR`).
    pub on: bool,
    /// The cycle `tcnt` is from.
    pub base: u64,
}

const UNIE: u16 = 1 << 5;
const UNF: u16 = 1 << 8;

impl Timer {
    const fn new() -> Self {
        Self { tcor: u32::MAX, tcnt: u32::MAX, tcr: 0, on: false, base: 0 }
    }

    /// CPU cycles a count, when a peripheral clock is `p` of them.
    fn div(&self, p: u64) -> u64 {
        match self.tcr & 7 {
            0 => 4 * p,
            1 => 16 * p,
            2 => 64 * p,
            3 => 256 * p,
            // The 16 kHz clock of the RTC and the external clock are not connected.
            _ => 1 << 40,
        }
    }

    /// Brings the count to cycle `now`.
    fn sync(&mut self, now: u64, p: u64) {
        if !self.on {
            self.base = now;
            return;
        }
        let div = self.div(p);
        let ticks = now.saturating_sub(self.base) / div;
        self.base += ticks * div;
        if ticks <= u64::from(self.tcnt) {
            self.tcnt -= ticks as u32;
        } else {
            let rest = (ticks - u64::from(self.tcnt) - 1) % (u64::from(self.tcor) + 1);
            self.tcnt = self.tcor - rest as u32;
            self.tcr |= UNF;
        }
    }

    /// The cycle of the next underflow that changes anything outside.
    fn next(&self, p: u64) -> u64 {
        if self.on && self.tcr & UNF == 0 {
            self.base + (u64::from(self.tcnt) + 1) * self.div(p)
        } else {
            u64::MAX
        }
    }
}

/// One DMA channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Dma {
    /// Source address.
    pub sar: u32,
    /// Destination address.
    pub dar: u32,
    /// Units left (24 bits).
    pub count: u32,
    /// Control.
    pub chcr: u32,
    /// The cycle the running transfer ends, 0 when none runs.
    pub done: u64,
}

const TE: u32 = 1 << 1;
/// Registers of the on-chip modules.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OnChip {
    /// External interrupt requests `IRQ0` to `IRQ5`, latched on their edges.
    pub irr0: u8,
    /// Interrupt priorities `IPRA` to `IPRE`.
    pub ipr: [u16; 5],
    /// Event code of the last interrupt, by priority.
    pub intevt: u32,
    /// Event code of the last interrupt, by source.
    pub intevt2: u32,
    /// Event code of the last exception.
    pub expevt: u32,
    /// Four times the operand of the last `TRAPA`.
    pub tra: u32,
    /// The timer unit.
    pub tmu: [Timer; 3],
    /// The DMA controller's channels.
    pub dma: [Dma; 4],
    /// Its operation register.
    pub dmaor: u16,
    /// Output latches of ports A to L and SC.
    pub ports: [u8; 12],
    /// Registers from `0xFFFF_FE80`, big-endian, that only hold their value.
    pub high: [u8; 0x180],
    /// Registers from `0x0400_0000`, big-endian, that only hold their value.
    pub low: [u8; 0x180],
    /// The next cycle a timer or DMA channel needs looking at (derived).
    pub(crate) next_event: u64,
    /// CPU cycles in a peripheral clock (derived from `FRQCR`).
    pub(crate) pclk: u64,
    /// The width of area 0 in bytes ([`Sh3::set_boot_width`]).
    pub(crate) boot_width: u32,
}

impl Default for OnChip {
    fn default() -> Self {
        Self::new()
    }
}

/// Offsets into [`OnChip::high`].
const FRQCR: usize = 0x100;
const WCR1: usize = 0xE4;
const WCR2: usize = 0xE6;
const BCR2: usize = 0xE2;
const MCR: usize = 0xE8;

impl OnChip {
    /// Registers at power-on.
    #[must_use]
    pub fn new() -> Self {
        let mut s = Self {
            irr0: 0,
            ipr: [0; 5],
            intevt: 0,
            intevt2: 0,
            expevt: 0,
            tra: 0,
            tmu: [Timer::new(); 3],
            dma: [Dma::default(); 4],
            dmaor: 0,
            ports: [0; 12],
            high: [0; 0x180],
            low: [0; 0x180],
            next_event: u64::MAX,
            pclk: 4,
            boot_width: 4,
        };
        s.high[FRQCR..FRQCR + 2].copy_from_slice(&0x0102u16.to_be_bytes());
        s.high[BCR2..BCR2 + 2].copy_from_slice(&0x3FF0u16.to_be_bytes());
        s.high[WCR2..WCR2 + 2].copy_from_slice(&0xFFFFu16.to_be_bytes());
        s
    }

    fn high16(&self, at: usize) -> u32 {
        u32::from(u16::from_be_bytes([self.high[at], self.high[at + 1]]))
    }

    /// What the bus state and clock controllers' registers make accesses take, in CPU cycles.
    ///
    /// Ordinary memory takes two bus cycles and its area's waits (`WCR2`) an access, as often as the bus
    /// width (`BCR2`, pins for area 0) asks for. SDRAM (areas 2 and 3, `MCR`): a read takes the
    /// row-to-column delay, the CAS latency and a cycle a longword; a write the delay and a cycle a
    /// longword; the write recovery and the precharge come before the next access. `WCR1` gives
    /// the idle cycles after a read before another area.
    pub(crate) fn timing(&self) -> Timing {
        let frqcr = self.high16(FRQCR);
        let mul = [1, 2, 4, 4, 3, 6, 1, 1][((frqcr >> 13 & 4) | (frqcr >> 4 & 3)) as usize];
        let div = [1, 2, 4, 4, 3, 3, 3, 3][((frqcr >> 12 & 4) | (frqcr >> 2 & 3)) as usize];
        let ratio = (mul / div).max(1);
        let wcr2 = self.high16(WCR2);
        let waits = |f: u32| [0, 1, 2, 3, 4, 6, 8, 10][(f & 7) as usize];
        let bcr2 = self.high16(BCR2);
        let width = |f: u32| [4, 1, 2, 4][(f & 3) as usize];
        let mcr = self.high16(MCR);
        let (tpc, rcd, trwl) = ((mcr >> 14 & 3) + 1, (mcr >> 12 & 3) + 1, (mcr >> 10 & 3) + 1);
        let cas = (wcr2 >> 5 & 3).max(1);
        let mut t = Timing { width: [4; 8], ..Timing::default() };
        t.width[0] = self.boot_width;
        for (area, w) in [(0, 0), (1, 0), (4, 7), (5, 10), (6, 13)] {
            t.single[area] = (2 + waits(wcr2 >> w)) * ratio;
        }
        for (area, w) in [(4, 8), (5, 10), (6, 12)] {
            t.width[area] = width(bcr2 >> w);
        }
        for a in [0, 1, 4, 5, 6] {
            t.fill[a] = t.single[a] * (16 / t.width[a]);
            t.back[a] = t.fill[a];
            t.write[a] = t.single[a];
        }
        let wcr1 = self.high16(WCR1);
        for (a, w) in [(0, 0), (2, 4), (3, 6), (4, 8), (5, 10), (6, 12)] {
            t.turn[a] = (wcr1 >> w & 3) * ratio;
        }
        for a in [2, 3] {
            t.single[a] = (rcd + cas + 1) * ratio;
            t.fill[a] = (rcd + cas + 4) * ratio;
            t.write[a] = (rcd + 1) * ratio;
            t.back[a] = (rcd + 4) * ratio;
            t.rest[a] = tpc * ratio;
            t.rest_write[a] = (trwl + tpc) * ratio;
        }
        t
    }

    fn update_clock(&mut self) {
        let frqcr = self.high16(FRQCR);
        let div = |f: u32| [1u64, 2, 4, 4, 3, 3, 3, 3][f as usize];
        let i = div((frqcr >> 12 & 4) | (frqcr >> 2 & 3));
        let p = div((frqcr >> 11 & 4) | (frqcr & 3));
        self.pclk = (p / i).max(1);
    }

    /// The highest pending interrupt: its level and event codes (`INTEVT`, `INTEVT2`).
    pub(crate) fn pending(&self) -> Option<(u32, u32, u32)> {
        let mut best = (0, 0, 0);
        let mut offer = |level: u16, code: u32, by_level: bool| {
            let level = u32::from(level & 15);
            if level > best.0 {
                let event = if by_level { 0x200 + (15 - level) * 0x20 } else { code };
                best = (level, event, code);
            }
        };
        for n in 0..6u32 {
            if self.irr0 & 1 << n != 0 {
                let ipr = if n < 4 { self.ipr[2] >> (n * 4) } else { self.ipr[3] >> ((n - 4) * 4) };
                offer(ipr, 0x600 + n * 0x20, true);
            }
        }
        for (n, d) in (0u32..).zip(&self.dma) {
            if d.chcr & (TE | 4) == TE | 4 {
                offer(self.ipr[4] >> 12, 0x800 + n * 0x20, true);
            }
        }
        for (n, t) in (0u32..).zip(&self.tmu) {
            if t.tcr & (UNF | UNIE) == UNF | UNIE {
                offer(self.ipr[0] >> (12 - n * 4), 0x400 + n * 0x20, false);
            }
        }
        (best.0 > 0).then_some(best)
    }

    /// Brings timers and DMA flags to cycle `now`, and finds the next event.
    pub(crate) fn sync(&mut self, now: u64) {
        let mut next = u64::MAX;
        for t in &mut self.tmu {
            t.sync(now, self.pclk);
            next = next.min(t.next(self.pclk));
        }
        for d in &mut self.dma {
            if d.done != 0 {
                if d.done <= now {
                    d.done = 0;
                    d.chcr |= TE;
                } else {
                    next = next.min(d.done);
                }
            }
        }
        self.next_event = next;
    }

    /// The cycle up to which the register at `addr` keeps its value by itself.
    pub(crate) fn stable_until(&self, addr: u32, _at: u64) -> u64 {
        let a = addr & 0x1FFF_FFFF;
        let timer = addr >= 0xFFFF_FE94 && matches!((addr - 0xFFFF_FE94) % 12, 4..=7);
        let port = (0x0400_0120..0x0400_0138).contains(&a);
        if timer && addr < 0xFFFF_FEBC || port { 0 } else { self.next_event }
    }
}

/// The byte, word or longword of `size` bytes at `at` in `regs`.
fn get(regs: &[u8], at: usize, size: u32) -> u32 {
    regs.get(at..at + size as usize).map_or(0, |b| b.iter().fold(0, |v, &b| v << 8 | u32::from(b)))
}

fn put(regs: &mut [u8], at: usize, size: u32, val: u32) {
    if let Some(b) = regs.get_mut(at..at + size as usize) {
        b.copy_from_slice(&val.to_be_bytes()[4 - size as usize..]);
    }
}

impl Sh3 {
    /// Recomputes everything derived from the registers.
    pub(crate) fn refresh(&mut self) {
        self.on.update_clock();
        self.cache.timing = self.on.timing();
        self.cache.forget();
        self.cache.code_lines.clear();
        self.on.sync(self.cycles);
        self.check_interrupts();
        self.drop_code();
    }

    /// Brings timers and DMA to cycle `at`, which may raise an interrupt.
    fn sync_at(&mut self, at: u64) {
        if at >= self.on.next_event {
            self.check_interrupts();
        }
        self.on.sync(at);
    }

    /// Reads an on-chip register.
    pub(crate) fn on_read<B: Bus>(&mut self, bus: &mut B, addr: u32, size: u32, at: u64) -> u32 {
        if addr >= 0xE000_0000 {
            return match addr {
                0xFFFF_FE92 => self.on.tmu.iter().rev().fold(0, |v, t| v << 1 | u32::from(t.on)),
                0xFFFF_FE94..=0xFFFF_FEB7 => {
                    self.sync_at(at);
                    let t = &self.on.tmu[((addr - 0xFFFF_FE94) / 12) as usize];
                    match (addr - 0xFFFF_FE94) % 12 {
                        0 => t.tcor,
                        4 => t.tcnt,
                        _ => u32::from(t.tcr),
                    }
                }
                0xFFFF_FEE2 => u32::from(self.on.ipr[0]),
                0xFFFF_FEE4 => u32::from(self.on.ipr[1]),
                0xFFFF_FFD0 => self.on.tra,
                0xFFFF_FFD4 => self.on.expevt,
                0xFFFF_FFD8 => self.on.intevt,
                0xFFFF_FFEC => self.cache.ccr,
                0xFFFF_FE80.. => get(&self.on.high, (addr - 0xFFFF_FE80) as usize, size),
                // Cache and TLB arrays.
                _ => 0,
            };
        }
        let a = (addr & 0x03FF_FFFF) as usize;
        match a {
            0x00 => self.on.intevt2,
            0x04 | 0x05 => u32::from(self.on.irr0),
            0x16 | 0x18 | 0x1A => u32::from(self.on.ipr[(a - 0x16) / 2 + 2]),
            0x20..=0x5F => {
                self.sync_at(at);
                let d = &self.on.dma[(a - 0x20) / 16];
                let v = [d.sar, d.dar, d.count, d.chcr][(a & 15) / 4];
                v >> ((4 - size) * 8 - (a as u32 & 3) * 8)
            }
            0x60 => u32::from(self.on.dmaor),
            0x120..=0x137 if a & 1 == 0 => u32::from(bus.port_read((a - 0x120) / 2, at)),
            _ => get(&self.on.low, a, size),
        }
    }

    /// Writes an on-chip register.
    pub(crate) fn on_write<B: Bus>(
        &mut self,
        bus: &mut B,
        addr: u32,
        size: u32,
        val: u32,
        at: u64,
    ) {
        self.check_interrupts();
        if addr >= 0xE000_0000 {
            match addr {
                0xFFFF_FE92 => {
                    self.on.sync(at);
                    for (n, t) in self.on.tmu.iter_mut().enumerate() {
                        t.on = val & 1 << n != 0;
                    }
                    self.on.sync(at);
                }
                0xFFFF_FE94..=0xFFFF_FEB7 => {
                    self.on.sync(at);
                    let t = &mut self.on.tmu[((addr - 0xFFFF_FE94) / 12) as usize];
                    match (addr - 0xFFFF_FE94) % 12 {
                        0 => t.tcor = val,
                        4 => t.tcnt = val,
                        _ => {
                            // The flag is cleared by writing 0, and never set by the program.
                            let v = val as u16;
                            t.tcr = v & 0xFF | t.tcr & v & UNF;
                        }
                    }
                    self.on.sync(at);
                }
                0xFFFF_FEE2 => self.on.ipr[0] = val as u16,
                0xFFFF_FEE4 => self.on.ipr[1] = val as u16,
                0xFFFF_FFD0 => self.on.tra = val,
                0xFFFF_FFD4 => self.on.expevt = val,
                0xFFFF_FFD8 => self.on.intevt = val,
                0xFFFF_FFEC => {
                    if val & ccr::CF != 0 {
                        self.cache.flush();
                    }
                    let new = val & !ccr::CF;
                    // Whether code comes through the cache is part of its decoded cycles.
                    if (new ^ self.cache.ccr) & ccr::CE != 0 {
                        self.drop_code();
                    }
                    self.cache.ccr = new;
                    self.cache.forget();
                }
                0xFFFF_FE80.. => {
                    put(&mut self.on.high, (addr - 0xFFFF_FE80) as usize, size, val);
                    if matches!(addr, 0xFFFF_FF60..=0xFFFF_FF69 | 0xFFFF_FF80) {
                        self.on.sync(at);
                        self.on.update_clock();
                        let t = self.on.timing();
                        if t != self.cache.timing {
                            self.cache.timing = t;
                            self.drop_code();
                        }
                        self.on.sync(at);
                    }
                }
                // Address array: a write without "associative" sets a line's tag and bits; the
                // games only use it to clear lines.
                0xF000_0000..=0xF0FF_FFFF => self.cache_array(addr, val),
                _ => {}
            }
            return;
        }
        let a = (addr & 0x03FF_FFFF) as usize;
        match a {
            0x04 | 0x05 => self.on.irr0 &= val as u8,
            0x16 | 0x18 | 0x1A => self.on.ipr[(a - 0x16) / 2 + 2] = val as u16,
            0x20..=0x5F => {
                self.on.sync(at);
                let ch = (a - 0x20) / 16;
                let d = &mut self.on.dma[ch];
                match (a & 15) / 4 {
                    0 => d.sar = val,
                    1 => d.dar = val,
                    2 => d.count = val & 0xFF_FFFF,
                    _ => d.chcr = val & !TE | d.chcr & val & TE,
                }
                self.dma_start(bus, ch, at);
            }
            0x60 => {
                self.on.sync(at);
                self.on.dmaor = val as u16;
                for ch in 0..4 {
                    self.dma_start(bus, ch, at);
                }
            }
            0x120..=0x137 if a & 1 == 0 => {
                let port = (a - 0x120) / 2;
                self.on.ports[port] = val as u8;
                bus.port_write(port, val as u8, at);
            }
            _ => put(&mut self.on.low, a, size, val),
        }
    }

    /// A write to the cache's address array: invalidates or marks the line it names.
    fn cache_array(&mut self, addr: u32, val: u32) {
        let set = (addr >> 4 & 0xFF) as usize;
        let way = (addr >> 12 & 3) as usize;
        let tag = (val & 0x1FFF_FC00) >> 4 | set as u32 & 0xFF;
        let ways = if addr & 8 != 0 {
            // Associative: only the way that holds the address.
            (0..4).find(|&w| self.cache.tags[set][w] == tag).map_or(0..0, |w| w..w + 1)
        } else {
            way..way + 1
        };
        for w in ways {
            let valid = val & 1 != 0;
            self.cache.tags[set][w] = if valid { tag } else { NONE };
            let dirty = u8::from(valid && val & 2 != 0);
            self.cache.dirty[set] = self.cache.dirty[set] & !(1 << w) | dirty << w;
        }
        self.cache.mru[set] = NONE;
        self.cache.mru_w[set] = NONE;
    }

    /// Runs channel `ch` when its registers ask for an auto-request transfer. The data moves at
    /// once; the end flag comes when the transfer would end.
    fn dma_start<B: Bus>(&mut self, bus: &mut B, ch: usize, at: u64) {
        let d = self.on.dma[ch];
        let ready = d.chcr & (TE | 1) == 1 && d.done == 0 && self.on.dmaor & 7 == 1;
        if ready && d.chcr >> 8 & 15 == 4 {
            let unit = [1u32, 2, 4, 16][(d.chcr >> 3 & 3) as usize];
            let step = |mode: u32| match mode & 3 {
                1 => unit,
                2 => unit.wrapping_neg(),
                _ => 0,
            };
            let (ds, dd) = (step(d.chcr >> 12), step(d.chcr >> 14));
            let units = if d.count == 0 { 1 << 24 } else { d.count };
            let (mut sar, mut dar) = (d.sar, d.dar);
            for _ in 0..units {
                let part = unit.min(4);
                for k in (0..unit).step_by(4) {
                    let v = self.dma_read(bus, sar.wrapping_add(k), part, at);
                    self.dma_write(bus, dar.wrapping_add(k), part, v, at);
                }
                sar = sar.wrapping_add(ds);
                dar = dar.wrapping_add(dd);
            }
            let cycles = u64::from(units) * self.cache.dma_unit(d.sar, d.dar, unit);
            let d = &mut self.on.dma[ch];
            (d.sar, d.dar, d.count, d.done) = (sar, dar, 0, at.max(self.cache.bus_free) + cycles);
            if d.chcr & 1 << 5 != 0 {
                // Burst mode keeps the bus.
                self.cache.bus_free = d.done;
            }
        }
        self.on.sync(at);
    }

    fn dma_read<B: Bus>(&mut self, bus: &mut B, addr: u32, size: u32, at: u64) -> u32 {
        let phys = addr & 0x1FFF_FFFF;
        let off = phys.wrapping_sub(bus.ram_base()) as usize;
        match bus.ram().get(off..off.wrapping_add(size as usize)) {
            Some(b) => b.iter().fold(0, |v, &b| v << 8 | u32::from(b)),
            None => bus.read(phys, size, at),
        }
    }

    fn dma_write<B: Bus>(&mut self, bus: &mut B, addr: u32, size: u32, val: u32, at: u64) {
        let phys = addr & 0x1FFF_FFFF;
        let off = phys.wrapping_sub(bus.ram_base()) as usize;
        match bus.ram_mut().get_mut(off..off.wrapping_add(size as usize)) {
            Some(b) => {
                b.copy_from_slice(&val.to_be_bytes()[4 - size as usize..]);
                let code = self.cache.code_lines.get(off >> 4).copied().unwrap_or(0);
                if code & halfwords(off as u32, size) != 0 {
                    self.drop_code();
                }
            }
            None => bus.write(phys, size, val, at),
        }
    }
}
