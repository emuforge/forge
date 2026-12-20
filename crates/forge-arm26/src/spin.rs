//! Loops that only wait, passed by whole turns.
//!
//! A branch back to the same address twice in a row asks [`Arm26::pass_wait`]. The loop is run from
//! there on a copy of the processor with a bus that only looks ([`Watch`]). It is a wait when it
//! comes back to its start with every register and status bit as it was, having written
//! nothing and read only addresses whose value stands for the rest of the run
//! ([`Bus::read_is_pure`]). Each later turn then does the same, so whole turns up to the end of the
//! run are counted as cycles; what is left of the last one runs as usual.
//!
//! Registers may also count the turns, as programs do that draw random numbers from how long they
//! waited: when nothing in the turn touches them but additions and subtractions of constants to
//! themselves ([`only_counts`]), each turn adds the same to them and is otherwise as the first.

use crate::{Arm26, Bus};

/// Most instructions that one look runs.
const STEPS: u32 = 400;
/// Most times that an inner loop may come back to the start before the state repeats.
const ARRIVALS: u32 = 32;

/// The start of a loop that was no wait.
#[derive(Clone, Copy, Debug)]
struct Not {
    head: u32,
    /// Askings left to ignore.
    left: u32,
    /// Askings to ignore after the next failure.
    wait: u32,
}

const NONE: Not = Not { head: 1, left: 0, wait: 2 };

/// Idle-loop state: derived, never saved. Two compare equal, as it changes how fast a run goes
/// and never what it does.
#[derive(Clone, Debug)]
pub(crate) struct SpinState {
    /// Where the last backward branch went.
    head: u32,
    /// A backward branch went to `head` again.
    pub(crate) ask: bool,
    /// Never skip.
    pub(crate) off: bool,
    not: [Not; 16],
    next: usize,
}

impl Default for SpinState {
    fn default() -> Self {
        Self { head: 1, ask: false, off: false, not: [NONE; 16], next: 0 }
    }
}

impl SpinState {
    pub(crate) fn clear(&mut self) {
        *self = Self { off: self.off, ..Self::default() };
    }

    /// A branch from `from` went to `to`.
    #[inline(always)]
    pub(crate) fn branched(&mut self, from: u32, to: u32) {
        if to <= from {
            self.ask = to == self.head && !self.off;
            self.head = to;
        }
    }
}

impl PartialEq for SpinState {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for SpinState {}

/// A bus that passes on reads that have no effect and notes anything else.
struct Watch<'a, B: Bus> {
    bus: &'a mut B,
    broken: bool,
}

impl<B: Bus> Bus for Watch<'_, B> {
    #[inline]
    fn read32(&mut self, addr: u32, now: u64) -> u32 {
        if self.bus.read_is_pure(addr) {
            return self.bus.read32(addr, now);
        }
        self.broken = true;
        0
    }
    #[inline]
    fn read8(&mut self, addr: u32, now: u64) -> u8 {
        if self.bus.read_is_pure(addr & !3) {
            return self.bus.read8(addr, now);
        }
        self.broken = true;
        0
    }
    #[inline]
    fn write32(&mut self, _: u32, _: u32, _: u64) {
        self.broken = true;
    }
    #[inline]
    fn write8(&mut self, _: u32, _: u8, _: u64) {
        self.broken = true;
    }
    #[inline]
    fn fetch(&mut self, addr: u32) -> u32 {
        self.bus.fetch(addr)
    }
}

impl Arm26 {
    /// Counts whole turns of a waiting loop that starts here as cycles, up to `until`.
    #[inline(never)]
    pub(crate) fn pass_wait<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.spin.ask = false;
        let head = self.pc;
        let known = self.spin.not.iter().position(|e| e.head == head);
        if let Some(i) = known
            && self.spin.not[i].left > 0
        {
            self.spin.not[i].left -= 1;
            return;
        }
        if let Some(after) = self.turn(bus, head, until) {
            let turns = (until - self.cycles) / (after.cycles - self.cycles);
            for (r, after) in self.r.iter_mut().zip(after.r) {
                *r = r.wrapping_add(after.wrapping_sub(*r).wrapping_mul(turns as u32));
            }
            self.cycles += (after.cycles - self.cycles) * turns;
            if let Some(i) = known {
                self.spin.not[i] = NONE;
            }
            return;
        }
        let i = known.unwrap_or_else(|| {
            self.spin.next = (self.spin.next + 1) % self.spin.not.len();
            self.spin.not[self.spin.next] = Not { head, ..NONE };
            self.spin.next
        });
        let e = &mut self.spin.not[i];
        e.left = e.wait;
        e.wait = (e.wait * 2).min(1024);
    }

    /// The processor after one turn of the loop at `head`, when it is a wait.
    fn turn<B: Bus>(&self, bus: &mut B, head: u32, until: u64) -> Option<Self> {
        let mut cpu = self.clone();
        cpu.spin.off = true;
        let mut watch = Watch { bus, broken: false };
        let mut arrivals = 0;
        for _ in 0..STEPS {
            cpu.exec(&mut watch);
            // A turn that changes the interrupt masks or the mode is no wait.
            if watch.broken || (cpu.psr ^ self.psr) & !crate::FLAGS != 0 || cpu.cycles > until {
                return None;
            }
            if cpu.pc == head {
                if cpu.psr == self.psr {
                    let changed = (0..15).filter(|&i| cpu.r[i] != self.r[i]);
                    let counters = changed.fold(0, |bits, i| bits | 1 << i);
                    let alone = arrivals == 0 && self.only_counts(&mut watch, head, counters);
                    if counters == 0 || alone {
                        return Some(cpu);
                    }
                }
                arrivals += 1;
                if arrivals == ARRIVALS {
                    return None;
                }
            }
        }
        None
    }

    /// Whether the turn of the loop at `head` up to its first return uses the registers in
    /// `counters` (a bit each) only to add constants to them.
    fn only_counts<B: Bus>(&self, watch: &mut Watch<'_, B>, head: u32, counters: u32) -> bool {
        let mut cpu = self.clone();
        cpu.spin.off = true;
        for _ in 0..STEPS {
            if !leaves_alone(watch.fetch(cpu.pc), counters) {
                return false;
            }
            cpu.exec(watch);
            if cpu.pc == head {
                return true;
            }
        }
        false
    }
}

/// Whether the instruction `op` does not touch the registers in `counters`, or only adds a constant
/// to one of them without setting the flags.
fn leaves_alone(op: u32, counters: u32) -> bool {
    let reg = |at: u32| 1u32 << (op >> at & 15);
    let touched = match op >> 25 & 7 {
        0 => reg(0) | reg(8) | reg(12) | reg(16),
        1 => {
            let adds = matches!(op >> 20 & 0x1F, 0b0_0100 | 0b0_1000);
            if adds && reg(12) == reg(16) {
                return true;
            }
            reg(12) | reg(16)
        }
        2 => reg(12) | reg(16),
        3 => reg(0) | reg(12) | reg(16),
        4 => op & 0xFFFF | reg(16),
        5 => 1 << 14,
        _ => return false,
    };
    touched & counters == 0
}
