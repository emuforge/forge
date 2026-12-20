//! Loops that only wait, passed by whole turns.
//!
//! A jump back to the same address twice in a row asks [`Cpu::pass_wait`]. The loop is run from there
//! on a copy of the processor with a bus that only looks ([`Watch`]). It is a wait when it comes
//! back to its start with every register and flag as it was, having written nothing and read only
//! addresses whose value stands for the rest of the run ([`Bus::plain`]). Each later turn then does
//! the same, so whole turns up to the end of the run are counted as cycles; what is left of the last
//! one runs as usual. Interrupt lines change only between runs.

use crate::{Bus, Cpu, Interrupt};

/// Most instructions that one look runs.
const STEPS: u32 = 200;
/// Most times that an inner loop may come back to the start before the state repeats.
const ARRIVALS: u32 = 16;

/// The start of a loop that was no wait, and for how many askings to ignore it.
#[derive(Clone, Copy, Debug)]
struct Not {
    head: u16,
    left: u32,
    wait: u32,
}

/// No loop starts at an odd address.
const NONE: Not = Not { head: 1, left: 0, wait: 2 };

/// Idle-loop state: derived, never saved. Two compare equal, as it changes how fast a run goes
/// and never what it does.
#[derive(Clone, Debug)]
pub(crate) struct SpinState {
    /// Where the last jump back went.
    head: u16,
    /// A jump back went to `head` again.
    pub(crate) ask: bool,
    /// Never skip.
    pub(crate) off: bool,
    not: [Not; 8],
    next: usize,
}

impl Default for SpinState {
    fn default() -> Self {
        Self { head: 1, ask: false, off: false, not: [NONE; 8], next: 0 }
    }
}

impl SpinState {
    pub(crate) fn clear(&mut self) {
        *self = Self { off: self.off, ..Self::default() };
    }

    /// A jump from `from` went to `to`.
    #[inline(always)]
    pub(crate) fn branched(&mut self, from: u16, to: u16) {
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
    fn fetch(&mut self, address: u16, at: u64) -> u16 {
        self.bus.fetch(address, at)
    }
    #[inline]
    fn read_word(&mut self, address: u16, at: u64) -> u16 {
        if self.bus.plain(address) {
            return self.bus.read_word(address, at);
        }
        self.broken = true;
        0
    }
    #[inline]
    fn read_byte(&mut self, address: u16, at: u64) -> u8 {
        if self.bus.plain(address) {
            return self.bus.read_byte(address, at);
        }
        self.broken = true;
        0
    }
    #[inline]
    fn write_word(&mut self, _: u16, _: u16, _: u64) {
        self.broken = true;
    }
    #[inline]
    fn write_byte(&mut self, _: u16, _: u8, _: u64) {
        self.broken = true;
    }
    fn input(&mut self, _: u16, _: bool, _: u64) -> u16 {
        self.broken = true;
        0
    }
    fn output(&mut self, _: u16, _: u16, _: bool, _: u64) {
        self.broken = true;
    }
    fn acknowledge(&mut self, _: Interrupt, _: u64) -> u16 {
        self.broken = true;
        0
    }
}

impl Cpu {
    /// Counts whole turns of a waiting loop that starts here as cycles, up to `until`.
    #[inline(never)]
    pub(crate) fn pass_wait<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.spin.ask = false;
        if self.wanted() != 0 || self.cycles >= until {
            return;
        }
        let head = self.pc;
        let known = self.spin.not.iter().position(|e| e.head == head);
        if let Some(i) = known
            && self.spin.not[i].left > 0
        {
            self.spin.not[i].left -= 1;
            return;
        }
        if let Some(turn) = self.turn(bus, head, until) {
            self.cycles += (until - self.cycles) / turn * turn;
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

    /// The cycles of one turn of the loop at `head`, when it is a wait.
    fn turn<B: Bus>(&self, bus: &mut B, head: u16, until: u64) -> Option<u64> {
        let mut cpu = self.clone();
        cpu.spin.off = true;
        let mut watch = Watch { bus, broken: false };
        let mut arrivals = 0;
        for _ in 0..STEPS {
            cpu.exec(&mut watch);
            if watch.broken || cpu.halted || cpu.fcw >> 8 != self.fcw >> 8 || cpu.cycles > until {
                return None;
            }
            if cpu.pc == head {
                if cpu.r == self.r && cpu.fcw == self.fcw && cpu.other_sp == self.other_sp {
                    return Some(cpu.cycles - self.cycles);
                }
                arrivals += 1;
                if arrivals == ARRIVALS {
                    return None;
                }
            }
        }
        None
    }
}
