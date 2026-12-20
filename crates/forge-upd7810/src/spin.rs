//! Waits: a short loop that only reads memory the board declares pure and comes back to its
//! start with the processor as it found it is passed many iterations at once.
//!
//! After a branch a short way back, the loop is run once for real on a bus that watches it. If it
//! wrote nothing, touched no special register, took no interrupt and left every register and the
//! memory on the chip as they were, the next iteration does the same until a peripheral or the
//! board changes something. Whole iterations are counted as cycles up to the next event and the
//! end of the run; the rest is stepped.

use crate::{Bus, Cpu, Port};

/// The longest branch back looked at, in bytes.
pub(crate) const MAX_BACK: u16 = 64;
/// The most instructions of a watched iteration.
const MAX_STEPS: u32 = 32;
/// Branches back to a loop that was not a wait before it is looked at again.
const RETRY: u16 = 1024;
const WAYS: usize = 8;

/// Loops found not to be waits: derived, never saved, equal to any other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpinCache {
    head: [u16; WAYS],
    wait: [u16; WAYS],
    /// An instruction read or wrote a special register: the loop is not a plain wait.
    pub(crate) touched: bool,
}

impl SpinCache {
    pub(crate) const NONE: Self = Self { head: [0; WAYS], wait: [0; WAYS], touched: false };

    const fn slot(head: u16) -> usize {
        (head ^ head >> 3) as usize % WAYS
    }

    /// Whether the loop at `head` is to be looked at.
    #[inline(always)]
    pub(crate) fn wanted(&mut self, head: u16) -> bool {
        let i = Self::slot(head);
        if self.head[i] == head && self.wait[i] != 0 {
            self.wait[i] -= 1;
            return false;
        }
        true
    }

    fn set_no(&mut self, head: u16) {
        let i = Self::slot(head);
        self.head[i] = head;
        self.wait[i] = RETRY;
    }
}

impl PartialEq for SpinCache {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for SpinCache {}

/// The board's bus, noting what could make the next iteration differ.
struct Watch<'a> {
    bus: &'a mut dyn Bus,
    impure: bool,
}

impl Bus for Watch<'_> {
    fn read(&mut self, addr: u16, at: u64) -> u8 {
        self.impure |= !self.bus.read_is_pure(addr);
        self.bus.read(addr, at)
    }

    fn fetch(&mut self, addr: u16, at: u64) -> u8 {
        self.impure |= !self.bus.read_is_pure(addr);
        self.bus.fetch(addr, at)
    }

    fn write(&mut self, addr: u16, val: u8, at: u64) {
        self.impure = true;
        self.bus.write(addr, val, at);
    }

    fn read_port(&mut self, port: Port, at: u64) -> u8 {
        self.bus.read_port(port, at)
    }

    fn write_port(&mut self, port: Port, val: u8, at: u64) {
        self.bus.write_port(port, val, at);
    }

    fn serial_in(&mut self, at: u64) -> bool {
        self.bus.serial_in(at)
    }

    fn serial_out(&mut self, val: u8, at: u64) {
        self.bus.serial_out(val, at);
    }

    fn next_int2(&mut self, at: u64) -> u64 {
        self.bus.next_int2(at)
    }

    fn read_adc(&mut self, channel: u8) -> u8 {
        self.bus.read_adc(channel)
    }
}

impl Cpu {
    /// After a branch back to `PC`: watches the loop from here and passes its whole iterations
    /// that fit before `until` and the next event.
    #[cold]
    #[inline(never)]
    pub(crate) fn pass_wait(&mut self, bus: &mut impl Bus, until: u64) {
        let head = self.pc;
        // An event within the loop changes the peripherals: looked at again after it.
        let limit = until.min(self.next_event);
        if self.halted || self.pending || self.cycles >= limit {
            return;
        }
        let mut before = self.clone();
        self.spin.touched = false;
        let mut watch = Watch { bus, impure: false };
        for _ in 0..MAX_STEPS {
            self.step(&mut watch);
            if self.cycles >= limit || self.pending {
                return;
            }
            if watch.impure || self.spin.touched || self.halted {
                break;
            }
            if self.pc == head {
                let spent = self.cycles - before.cycles;
                before.cycles = self.cycles;
                if before == *self {
                    // Stay short of the event: the step that reaches it is run.
                    self.cycles += (limit - 1 - self.cycles) / spent * spent;
                    return;
                }
                before.cycles -= spent;
            }
        }
        self.spin.set_no(head);
    }
}
