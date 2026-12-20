//! Loops that only wait: skipped by whole turns with the same result as running them.
//!
//! A loop is tried when a branch back to a fixed address goes to the same place twice in a row.
//! One more turn is then run with every write watched. The loop only waits when that turn
//! brought back every register, wrote to memory only what was there already, missed the cache
//! nowhere, took no interrupt, and read only memory (which nothing but this CPU changes during a
//! run) and registers whose owner says until when they keep their value. Each further turn then
//! does the same in the same time, until the earliest of the end of the run, the next timer or
//! DMA event, and the first such register's change. Whole turns up to there are added to the
//! cycle count; the rest is run.

use crate::{Bus, Sh3, code::Code, exec::Trial};

/// Most blocks in one turn.
const BLOCKS: usize = 24;
/// Loops that turned out to do something, and how many branches back to them to let pass.
const KEPT: usize = 64;
const PASS: u8 = 200;

/// What the skip remembers; nothing of it changes results.
#[derive(Clone, Debug)]
pub(crate) struct Spin {
    pub(crate) enabled: bool,
    /// The head of the last loop seen.
    head: u32,
    /// Heads not worth trying, with the turns left until they are tried again.
    busy: [(u32, u8); KEPT],
    /// A write changed memory, or left RAM.
    pub(crate) changed: bool,
    /// The earliest cycle a register read in the trial may change.
    pub(crate) limit: u64,
}

impl Spin {
    pub(crate) const fn new() -> Self {
        Self { enabled: true, head: 1, busy: [(1, 0); KEPT], changed: false, limit: 0 }
    }
}

/// The registers that a turn has to bring back.
type Regs = ([u32; 16], [u32; 8], [u32; 10]);

impl Sh3 {
    fn regs(&self) -> Regs {
        let rest = [
            self.pr, self.gbr, self.vbr, self.ssr, self.spc, self.mach, self.macl, self.t,
            self.srx, self.latch,
        ];
        (self.r, self.bank, rest)
    }

    /// Called after a branch back to `PC`.
    #[inline]
    pub(crate) fn try_spin<B: Bus>(&mut self, bus: &mut B, code: &mut Code, until: u64) {
        let head = self.pc;
        let slot = &mut self.spin.busy[(head >> 1) as usize % KEPT];
        if slot.0 == head && slot.1 > 0 {
            slot.1 -= 1;
            return;
        }
        if self.spin.head != head {
            self.spin.head = head;
            return;
        }
        if !self.spin_turn(bus, code, until) {
            self.spin.busy[(head >> 1) as usize % KEPT] = (head, PASS);
        }
        self.spin.head = 1;
    }

    /// Runs one turn and skips the ones like it; `false` when it did something.
    #[cold]
    #[inline(never)]
    fn spin_turn<B: Bus>(&mut self, bus: &mut B, code: &mut Code, until: u64) -> bool {
        let head = self.pc;
        let before = self.regs();
        let (start, misses) = (self.cycles, self.cache.misses);
        self.spin.changed = false;
        self.spin.limit = u64::MAX;
        for _ in 0..BLOCKS {
            // What the run loop would do between blocks.
            if self.cycles >= until.min(self.on.next_event)
                || self.attention
                || self.cache.bus_free > self.cycles
            {
                return true;
            }
            self.run_block::<B, Trial>(bus, code, &mut |_| {});
            if self.spin.changed {
                return false;
            }
            if self.pc == head {
                break;
            }
        }
        if self.pc != head || self.regs() != before {
            return false;
        }
        if self.attention || self.cache.misses != misses || self.cache.bus_free > self.cycles {
            return true;
        }
        let turn = self.cycles - start;
        let end = until.min(self.on.next_event).min(self.spin.limit);
        self.cycles += end.saturating_sub(self.cycles) / turn * turn;
        true
    }
}
