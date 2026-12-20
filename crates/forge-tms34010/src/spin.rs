//! Passes wait loops: a short loop that comes back with the same registers, having only read plain
//! memory, does the same until something outside the processor changes.

use crate::Tms34010;

/// How far back a jump may go, in bits, and how often a loop may come back changed before it is
/// taken for one that works.
const REACH: u32 = 16 * 16;
const TRIES: u8 = 3;

/// The loop that the processor may be waiting in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Spin {
    /// Where it starts, and the registers there the last time.
    start: u32,
    regs: [u32; 32],
    /// The cycle of that time.
    at: u64,
    changed: u8,
    /// Since then something was written, or read that is more than memory.
    pub(crate) worked: bool,
}

impl Spin {
    pub(crate) const NONE: Self = Self { start: 1, regs: [0; 32], at: 0, changed: 0, worked: true };
}

impl Tms34010 {
    /// Called when a jump has gone back from `from` to `self.pc` with `left` cycles of the run after it.
    /// Returns how many of them whole turns of the loop fill, if it is a wait.
    #[inline]
    pub(crate) fn pass_wait(&mut self, from: u32, left: u32) -> u32 {
        if from - self.pc > REACH {
            return 0;
        }
        if self.spin.start == self.pc && self.spin.changed >= TRIES {
            return 0;
        }
        self.look_at_wait(self.cycles, left)
    }

    fn look_at_wait(&mut self, now: u64, left: u32) -> u32 {
        let mut regs = [0; 32];
        regs[..15].copy_from_slice(&self.a);
        regs[15..30].copy_from_slice(&self.b);
        regs[30] = self.sp;
        regs[31] = self.st;
        let s = &mut self.spin;
        let again = s.start == self.pc;
        let turn = now.wrapping_sub(s.at);
        if again && !s.worked && s.regs == regs && turn > 0 {
            s.at = now;
            let turns = u64::from(left) / turn;
            return (turns * turn) as u32;
        }
        s.changed = if again { s.changed + 1 } else { 0 };
        (s.start, s.regs, s.at, s.worked) = (self.pc, regs, now, false);
        0
    }

    /// Something outside may have changed: a loop has to show again that it waits.
    #[inline]
    pub(crate) fn forget_wait(&mut self) {
        self.spin.worked = true;
        self.spin.changed = 0;
    }
}
