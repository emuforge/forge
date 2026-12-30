//! Exact idle-loop skipping for [`crate::Sh4`].
//!
//! When a fixed-target backward branch returns to the same `PC` twice in a row,
//! one trial iteration is executed in [`crate::exec::Trial`] mode. If that turn
//! restores every architectural register (including both integer banks and both
//! FPU banks), mutates no memory, triggers no interrupt or code invalidation,
//! and reads only stable memory / registers whose owner reported `stable_until`,
//! whole iterations are added directly to `cycles` up to the earliest external
//! or timer deadline.

use crate::{Bus, Sh4, code::Code, exec::Trial};

/// Maximum decoded blocks allowed in a single trial iteration.
const BLOCKS: usize = 24;
/// Number of non-idle loop heads remembered before retrying.
const KEPT: usize = 64;
/// Backoff count for active loops.
const PASS: u8 = 200;

/// Derived idle-loop tracker (not saved in savestates).
#[derive(Clone, Debug)]
pub(crate) struct Spin {
    pub(crate) enabled: bool,
    head: u32,
    busy: [(u32, u8); KEPT],
    /// Set if any write mutated RAM or targeted MMIO / Store Queues / OCRAM.
    pub(crate) changed: bool,
    /// Earliest cycle at which a polled non-RAM register may change value.
    pub(crate) limit: u64,
}

impl Spin {
    pub(crate) const fn new() -> Self {
        Self { enabled: true, head: 1, busy: [(1, 0); KEPT], changed: false, limit: 0 }
    }

    pub(crate) fn reset(&mut self) {
        self.head = 1;
        self.busy = [(1, 0); KEPT];
        self.changed = false;
        self.limit = 0;
    }
}

/// Complete architectural register snapshot checked across one trial iteration.
#[derive(PartialEq, Eq)]
struct Regs {
    r: [u32; 16],
    r_bank: [u32; 8],
    fr: [u32; 16],
    xf: [u32; 16],
    rest: [u32; 13],
}

impl Sh4 {
    #[inline]
    fn spin_regs(&self) -> Regs {
        Regs {
            r: self.r,
            r_bank: self.r_bank,
            fr: self.fr,
            xf: self.xf,
            rest: [
                self.pr, self.gbr, self.vbr, self.ssr, self.spc, self.sgr, self.dbr, self.mach,
                self.macl, self.sr, self.fpscr, self.fpul, self.latch,
            ],
        }
    }

    /// Invoked after a backward fixed-target branch to `self.pc`.
    #[inline]
    pub(crate) fn try_spin<B: Bus>(&mut self, bus: &mut B, code: &mut Code, until: u64) {
        let head = self.pc;
        let slot = &mut self.spin.busy[((head >> 1) as usize) % KEPT];
        if slot.0 == head && slot.1 > 0 {
            slot.1 -= 1;
            return;
        }
        if self.spin.head != head {
            self.spin.head = head;
            return;
        }
        if !self.spin_turn(bus, code, until) {
            self.spin.busy[((head >> 1) as usize) % KEPT] = (head, PASS);
        }
        self.spin.head = 1;
    }

    /// Runs one trial iteration and skips whole identical turns. Returns `false`
    /// if the loop did observable work and should back off.
    #[cold]
    #[inline(never)]
    fn spin_turn<B: Bus>(&mut self, bus: &mut B, code: &mut Code, until: u64) -> bool {
        let head = self.pc;
        let before = self.spin_regs();
        let start = self.cycles;
        self.spin.changed = false;
        self.spin.limit = u64::MAX;

        for _ in 0..BLOCKS {
            if self.cycles >= until.min(self.onchip.next_event)
                || self.attention
                || self.halted
                || self.in_delay_slot
            {
                return true;
            }
            if bus.has_pc_hooks() && bus.on_pc_hook(self.pc, self) {
                return false;
            }
            let mut rf = self.ram_fast(bus);
            self.run_block::<B, Trial>(bus, code, &mut rf, until, &mut |_| {});
            if self.spin.changed {
                return false;
            }
            if self.pc == head {
                break;
            }
        }

        if self.pc != head || self.spin_regs() != before {
            return false;
        }
        if self.attention || self.halted || self.in_delay_slot {
            return true;
        }
        let turn = self.cycles.saturating_sub(start);
        if turn == 0 {
            return false;
        }
        let end = until.min(self.onchip.next_event).min(self.spin.limit);
        let skip = end.saturating_sub(self.cycles) / turn * turn;
        self.cycles = self.cycles.wrapping_add(skip);
        true
    }
}
