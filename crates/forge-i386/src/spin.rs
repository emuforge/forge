//! Wait loops: a short loop that only reads memory the board declares pure and comes back to its
//! start with the processor as it found it is passed many iterations at once.
//!
//! The processor is a function of its state, what it reads and its interrupt inputs, and those
//! inputs change only between runs. When a branch goes back a short way, the loop from its
//! target is run for real on a bus that watches it ([`Watch`]): every address it reads or
//! fetches must be one for which [`Bus::read_is_pure`] holds, and every write must store, at
//! an address for which [`Bus::write_is_plain`] holds, the value already there. If it
//! comes back to its start with the whole state as it was but for the cycle count, the next
//! iteration does the same, and so does every one after it until the run ends. Whole iterations
//! short of that are counted as cycles; the rest is stepped.

use crate::{Acknowledge, Bus, Cpu};

/// The longest backward branch looked at, in bytes.
const MAX_BACK: u32 = 96;
/// The most instructions of a watched iteration (an inner loop's passes included).
const MAX_STEPS: u32 = 48;
/// Backward branches to a loop that was not a wait before it is looked at again: the first time
/// (an interrupt may have ended a wait), and the most after it was not one several times on.
const RETRY: u16 = 8;
const MAX_RETRY: u16 = 1024;
/// Loops remembered as not waits.
const WAYS: usize = 16;

/// Loops found not to be waits: derived, never saved.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpinCache {
    /// Start of each loop, in the slot its address picks.
    head: [u32; WAYS],
    /// Backward branches to it left before it is looked at again.
    wait: [u16; WAYS],
    /// The `wait` that the next finding gives it.
    next: [u16; WAYS],
}

impl SpinCache {
    pub(crate) const NONE: Self =
        Self { head: [u32::MAX; WAYS], wait: [0; WAYS], next: [RETRY; WAYS] };

    #[inline(always)]
    fn slot(head: u32) -> usize {
        (head ^ (head >> 4)) as usize % WAYS
    }

    /// Whether a branch from `from` to `to` closes a loop that is to be looked at: not if it was
    /// found not to wait a short while ago.
    #[inline(always)]
    pub(crate) fn back(&mut self, from: u32, to: u32) -> bool {
        if from.wrapping_sub(to) >= MAX_BACK {
            return false;
        }
        let i = Self::slot(to);
        if self.head[i] == to && self.wait[i] != 0 {
            self.wait[i] -= 1;
            return false;
        }
        true
    }

    fn set_no(&mut self, head: u32) {
        let i = Self::slot(head);
        if self.head[i] != head {
            self.head[i] = head;
            self.next[i] = RETRY;
        }
        self.wait[i] = self.next[i];
        self.next[i] = (self.next[i] * 2).min(MAX_RETRY);
    }

    fn set_yes(&mut self, head: u32) {
        let i = Self::slot(head);
        if self.head[i] == head {
            self.next[i] = RETRY;
        }
    }
}

/// The bus of an iteration that is watched: every access goes to the board's bus as usual, and
/// anything that could make the next iteration differ is noted.
struct Watch<'a> {
    bus: &'a mut dyn Bus,
    impure: bool,
}

impl Watch<'_> {
    #[inline]
    fn check(&mut self, addr: u32, len: u32) {
        if !self.bus.read_is_pure(addr) || !self.bus.read_is_pure(addr.wrapping_add(len - 1)) {
            self.impure = true;
        }
    }

    /// A write is harmless when it stores, into plain memory, what is already there.
    #[inline]
    fn check_write(&mut self, addr: u32, len: u32, same: impl FnOnce(&mut dyn Bus) -> bool) {
        let plain =
            self.bus.write_is_plain(addr) && self.bus.write_is_plain(addr.wrapping_add(len - 1));
        if !plain || !same(self.bus) {
            self.impure = true;
        }
    }
}

impl Bus for Watch<'_> {
    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.check(addr, 1);
        self.bus.read_u8(addr, at)
    }

    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.check(addr, 2);
        self.bus.read_u16(addr, at)
    }

    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        self.check(addr, 4);
        self.bus.read_u32(addr, at)
    }

    fn write_u8(&mut self, addr: u32, val: u8, at: u64) {
        self.check_write(addr, 1, |bus| bus.read_u8(addr, at) == val);
        self.bus.write_u8(addr, val, at);
    }

    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        self.check_write(addr, 2, |bus| bus.read_u16(addr, at) == val);
        self.bus.write_u16(addr, val, at);
    }

    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        self.check_write(addr, 4, |bus| bus.read_u32(addr, at) == val);
        self.bus.write_u32(addr, val, at);
    }

    fn fetch_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.check(addr, 1);
        self.bus.fetch_u8(addr, at)
    }

    fn code_is_constant(&self, addr: u32) -> bool {
        self.bus.code_is_constant(addr)
    }

    fn port_read(&mut self, port: u16, size: u8, at: u64) -> u32 {
        self.impure = true;
        self.bus.port_read(port, size, at)
    }

    fn port_write(&mut self, port: u16, size: u8, val: u32, at: u64) {
        self.impure = true;
        self.bus.port_write(port, size, val, at);
    }

    fn acknowledge_irq(&mut self, at: u64) -> Acknowledge {
        self.impure = true;
        self.bus.acknowledge_irq(at)
    }

    fn read_is_pure(&self, addr: u32) -> bool {
        self.bus.read_is_pure(addr)
    }

    fn write_is_plain(&self, addr: u32) -> bool {
        self.bus.write_is_plain(addr)
    }
}

impl Cpu {
    /// After a branch back to `EIP` in a run that ends at `until`: watches the loop from here and,
    /// if it is a wait, passes its whole iterations short of `until`.
    #[cold]
    #[inline(never)]
    pub(crate) fn pass<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let head = self.core.eip;
        if !bus.read_is_pure(self.linear_ip()) {
            self.spin.set_no(head);
            return;
        }
        let mut before = self.core;
        let mut start = self.core.cycles;
        let mut watch = Watch { bus, impure: false };
        for _ in 0..MAX_STEPS {
            if self.core.cycles >= until || self.core.attention {
                // Cut short, so it is looked at again next time.
                return;
            }
            self.one(&mut watch, until);
            if watch.impure {
                break;
            }
            if self.core.eip == head {
                before.cycles = self.core.cycles;
                if before == self.core {
                    self.spin.set_yes(head);
                    let period = self.core.cycles - start;
                    if let Some(left) = until.checked_sub(self.core.cycles) {
                        self.core.cycles += left / period * period;
                    }
                    return;
                }
                // The first pass may settle registers and flags that the next leaves alone.
                before = self.core;
                start = self.core.cycles;
            }
        }
        self.spin.set_no(head);
    }
}
