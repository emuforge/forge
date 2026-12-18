//! Spin loops: a short loop that only polls COP0 (`Cause`, `Status`) and counts, such as a wait
//! for an interrupt pin with interrupts off, is run many iterations at once.
//!
//! The result is the same as running each instruction: the loop is proven to compute the same
//! values every iteration (its only inputs are registers it does not write and COP0 registers
//! that change only on an interrupt pin, the timer or an exception), so its branch goes the same
//! way until the next such event. Counters (`ADDIU`/`DADDIU rx, rx, imm` whose register nothing
//! else in the loop reads) advance by the iterations skipped, and the cycles are counted. The
//! loop is never run past the timer's next match or the end of the run.

use crate::cop0::sext32;
use crate::{Bus, Mips3};

/// The longest loop looked at, in instructions (the delay slot included).
const MAX_LEN: usize = 16;
/// The most counters a loop may have.
const MAX_COUNTERS: usize = 4;

/// A loop proven to repeat itself until an event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SpinLoop {
    /// Instructions per iteration, the delay slot included.
    len: u64,
    /// `(register, increment, 64-bit)` of each counter.
    counters: [(u8, u64, bool); MAX_COUNTERS],
    n_counters: u8,
}

/// What the loop at the last backward branch is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Not looked at yet.
    #[default]
    Unknown,
    /// Runs as it is.
    No,
    /// Can be skipped ahead.
    Yes(SpinLoop),
}

/// What an instruction of a loop reads and writes.
enum Kind {
    /// Reads `reads` (0 = none), writes `write` (0 = nothing).
    Pure { reads: [u8; 2], write: u8 },
    /// `ADDIU`/`DADDIU rx, rx, imm`.
    Counter { reg: u8, inc: u64, wide: bool },
    /// The loop's own branch, reading `reads`.
    Branch { reads: [u8; 2] },
}

/// Classifies one instruction of a loop whose branch is at `branch` (an address offset in
/// instructions from the loop's start, `None` for others).
fn classify(op: u32, is_branch: bool) -> Option<Kind> {
    let rs = ((op >> 21) & 31) as u8;
    let rt = ((op >> 16) & 31) as u8;
    let rd = ((op >> 11) & 31) as u8;
    let imm = op as u16 as i16 as i64 as u64;
    let primary = op >> 26;
    if is_branch {
        return match primary {
            0x04 | 0x05 | 0x14 | 0x15 => Some(Kind::Branch { reads: [rs, rt] }),
            0x06 | 0x07 | 0x16 | 0x17 if rt == 0 => Some(Kind::Branch { reads: [rs, 0] }),
            0x01 if matches!(rt, 0x00..=0x03) => Some(Kind::Branch { reads: [rs, 0] }),
            _ => None,
        };
    }
    match primary {
        0x00 => {
            let funct = op & 0x3F;
            let reads = match funct {
                // Shifts by an amount: read rt.
                0x00 | 0x02 | 0x03 | 0x38 | 0x3A | 0x3B | 0x3C | 0x3E | 0x3F => [rt, 0],
                // Shifts by a register and the ALU operations that cannot trap.
                0x04 | 0x06 | 0x07 | 0x14 | 0x16 | 0x17 | 0x21 | 0x23 | 0x24 | 0x25 | 0x26
                | 0x27 | 0x2A | 0x2B | 0x2D | 0x2F => [rs, rt],
                _ => return None,
            };
            Some(Kind::Pure { reads, write: rd })
        }
        // ADDIU and DADDIU: a counter when the register adds to itself.
        0x09 | 0x19 if rs == rt && rt != 0 => {
            Some(Kind::Counter { reg: rt, inc: imm, wide: primary == 0x19 })
        }
        0x09 | 0x0A | 0x0B | 0x0C | 0x0D | 0x0E | 0x19 => {
            Some(Kind::Pure { reads: [rs, 0], write: rt })
        }
        0x0F => Some(Kind::Pure { reads: [0, 0], write: rt }),
        // MFC0/DMFC0 of Status (12) or Cause (13).
        0x10 if matches!(rs, 0x00 | 0x01) && matches!(rd, 12 | 13) => {
            Some(Kind::Pure { reads: [0, 0], write: rt })
        }
        _ => None,
    }
}

impl Mips3 {
    /// Notes a taken backward branch. Once the same one was taken twice in a row, a whole
    /// iteration ran between them, and the loop is looked at after the branch.
    #[inline(always)]
    pub(crate) fn note_back_branch(&mut self) {
        if self.cur_pc == self.spin_pc {
            self.spin_pending = self.spin_taken;
            self.spin_taken = true;
            if self.spin_pending {
                self.stop = 0;
            }
        } else {
            self.spin_pc = self.cur_pc;
            self.spin_taken = true;
            self.spin_verdict = Verdict::Unknown;
        }
    }

    /// Notes a branch not taken: if it was the loop's, the loop was left.
    #[inline(always)]
    pub(crate) fn note_not_taken(&mut self) {
        if self.cur_pc == self.spin_pc {
            self.spin_taken = false;
        }
    }

    /// Forgets the loop (an exception or `ERET` moved execution).
    pub(crate) fn forget_spin(&mut self) {
        self.spin_pc = u64::MAX;
        self.spin_verdict = Verdict::Unknown;
        self.spin_pending = false;
        self.spin_taken = false;
    }

    /// Skips whole iterations of the loop whose branch just ran, up to `until` and the timer.
    #[cold]
    #[inline(never)]
    pub(crate) fn spin_skip<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.spin_pending = false;
        if self.int_pending || self.waiting || !self.next_delay {
            return;
        }
        if self.spin_verdict == Verdict::Unknown {
            self.spin_verdict = self.analyze(bus);
        }
        let Verdict::Yes(lp) = self.spin_verdict else {
            return;
        };
        let stop = until.min(self.timer_cycle);
        if stop <= self.cycles {
            return;
        }
        let k = (stop - self.cycles) / lp.len;
        if k == 0 {
            return;
        }
        for &(reg, inc, wide) in &lp.counters[..usize::from(lp.n_counters)] {
            let r = usize::from(reg);
            let v = self.r[r].wrapping_add(inc.wrapping_mul(k));
            self.r[r] = if wide { v } else { sext32(v) };
        }
        self.cycles += k * lp.len;
    }

    /// Proves the loop from the branch target to the branch and its delay slot repeats itself.
    fn analyze<B: Bus>(&mut self, bus: &mut B) -> Verdict {
        let head = self.npc;
        let branch = self.cur_pc;
        // Only unmapped kernel code is read here, so that looking cannot fault.
        let unmapped = |a: u64| a.wrapping_sub(0xFFFF_FFFF_8000_0000) < 0x4000_0000;
        if !self.kernel || !unmapped(head) || !unmapped(branch) || head > branch {
            return Verdict::No;
        }
        let body = ((branch - head) / 4) as usize + 1;
        if body + 1 > MAX_LEN {
            return Verdict::No;
        }
        let phys = |a: u64| (a.wrapping_sub(0xFFFF_FFFF_8000_0000) as u32) & 0x1FFF_FFFF;
        // One iteration from here: the delay slot, then the loop from its start to the branch.
        let mut ops = [0u32; MAX_LEN];
        ops[0] = bus.fetch_u32(phys(branch + 4));
        for (i, op) in ops[1..=body].iter_mut().enumerate() {
            *op = bus.fetch_u32(phys(head + 4 * i as u64));
        }
        let len = body + 1;
        let mut kinds: [Option<Kind>; MAX_LEN] = Default::default();
        let mut written = 0u32;
        let mut counted = 0u32;
        for (i, &op) in ops[..len].iter().enumerate() {
            let Some(kind) = classify(op, i == len - 1) else {
                return Verdict::No;
            };
            match kind {
                Kind::Pure { write, .. } => written |= 1 << write,
                Kind::Counter { reg, .. } => {
                    if counted & (1 << reg) != 0 {
                        return Verdict::No;
                    }
                    counted |= 1 << reg;
                }
                Kind::Branch { .. } => {}
            }
            kinds[i] = Some(kind);
        }
        written &= !1;
        if written & counted != 0 {
            return Verdict::No;
        }
        // Every read is of a register the loop does not write, or one written earlier in the
        // same iteration; counters are read by nothing but themselves.
        let mut defined = 0u32;
        let mut lp = SpinLoop { len: len as u64, ..SpinLoop::default() };
        for kind in kinds[..len].iter().flatten() {
            let reads = match *kind {
                Kind::Pure { reads, .. } | Kind::Branch { reads } => reads,
                Kind::Counter { reg, inc, wide } => {
                    if usize::from(lp.n_counters) == MAX_COUNTERS {
                        return Verdict::No;
                    }
                    lp.counters[usize::from(lp.n_counters)] = (reg, inc, wide);
                    lp.n_counters += 1;
                    continue;
                }
            };
            for r in reads {
                let bit = 1u32 << r;
                if r != 0 && (counted & bit != 0 || (written & bit != 0 && defined & bit == 0)) {
                    return Verdict::No;
                }
            }
            if let Kind::Pure { write, .. } = *kind {
                defined |= 1 << write;
            }
        }
        Verdict::Yes(lp)
    }
}
