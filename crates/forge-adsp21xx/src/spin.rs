//! Polling loops: a short loop that only moves registers, computes on them and jumps back (such
//! as a wait for an autobuffer's index register to pass a mark) is run many iterations at once.
//!
//! The proof is a fixed point, with no reading of what the instructions mean: the loop's body
//! touches only registers, so one iteration is a function of the register state. When an
//! iteration ends in the same state as the one before it, every later one does too, until a
//! peripheral event or an interrupt changes a register from outside. The loop is run in whole
//! iterations up to the next timer or SPORT event and the end of the run, with the peripherals
//! ticked as each cycle would tick them. Tracking starts again with each run, since the host
//! and an external serial clock change registers between runs.

use crate::{Adsp21xx, Bus, ComputeRegs, LoopEntry};

/// The longest loop looked at, in instructions.
const MAX_LEN: u16 = 8;

/// The registers a polling loop's body can change.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Snapshot {
    banks: [ComputeRegs; 2],
    i: [u16; 8],
    m: [u16; 8],
    l: [u16; 8],
    px: u8,
    cntr: u16,
    astat: u8,
    mstat: u8,
}

/// What is known of the loop at the last backward jump. A cache: it compares equal to any
/// other, so that two processors in the same state are equal whatever they watched.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SpinTrack {
    /// The address of the backward jump that just ran.
    pub(crate) from: u16,
    /// The jump's address and target, while it is the same loop.
    jump: u16,
    target: u16,
    /// Whether the body is registers only (`None` until looked at).
    plain: Option<bool>,
    /// The state after the last iteration.
    last: Option<Snapshot>,
}

/// Whether `op` touches only registers (and is no jump, call, loop or mode change).
fn register_only(op: u32) -> bool {
    match (op >> 16) & 0xFF {
        // NOP.
        0x00 => op == 0,
        // Register move, but not into the status, mask, counter or stack registers.
        0x0D => (op >> 10) & 3 != 3,
        // Conditional ALU/MAC on registers.
        0x20..=0x27 => true,
        // Load a data register with an immediate.
        0x40..=0x4F => true,
        _ => false,
    }
}

impl PartialEq for SpinTrack {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for SpinTrack {}

impl SpinTrack {
    /// Nothing watched.
    pub(crate) const NONE: Self = Self { from: 0, jump: 0, target: 0, plain: None, last: None };
}

impl Adsp21xx {
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            banks: self.banks,
            i: self.i,
            m: self.m,
            l: self.l,
            px: self.px,
            cntr: self.cntr,
            astat: self.astat,
            mstat: self.mstat,
        }
    }

    /// After a backward jump from `jump` to `self.pc`: runs whole iterations of the loop when
    /// its last iteration changed nothing. Returns the cycles run.
    #[cold]
    #[inline(never)]
    pub(crate) fn run_poll_loop<B: Bus>(&mut self, bus: &mut B, jump: u16, remaining: u32) -> u32 {
        let target = self.pc;
        if self.spin.jump != jump || self.spin.target != target {
            self.spin = SpinTrack { from: jump, jump, target, plain: None, last: None };
            return 0;
        }
        if (self.irq_latch & self.imask) != 0 || (self.irq_lines != 0 && self.imask != 0) {
            self.spin.last = None;
            return 0;
        }
        let plain = match self.spin.plain {
            Some(p) => p,
            None => {
                let p = self.loop_is_plain(bus, target, jump);
                self.spin.plain = Some(p);
                p
            }
        };
        if !plain {
            return 0;
        }
        let now = self.snapshot();
        if self.spin.last != Some(now) {
            self.spin.last = Some(now);
            return 0;
        }
        let len = u32::from(jump - target) + 1;
        let n = (remaining.min(self.cycles_until_next_peripheral_event()) / len) * len;
        if n == 0 {
            return 0;
        }
        self.tick_peripherals(bus, n);
        self.cycles = self.cycles.wrapping_add(u64::from(n));
        self.spin.last = None;
        n
    }

    /// Whether the loop from `target` to the jump at `jump` touches only registers and ends no
    /// hardware `DO` loop.
    fn loop_is_plain<B: Bus>(&self, bus: &mut B, target: u16, jump: u16) -> bool {
        if jump < target || jump - target >= MAX_LEN {
            return false;
        }
        let active = &self.loop_stack[..usize::from(self.loop_sp.min(4))];
        if active.iter().any(|e: &LoopEntry| (target..=jump).contains(&e.end_addr)) {
            return false;
        }
        (target..jump).all(|a| register_only(bus.read_pm(a) & 0x00FF_FFFF))
    }

    /// Forgets the loop: a new run starts, and registers may have changed from outside.
    #[inline]
    pub(crate) fn forget_poll_loop(&mut self) {
        let from = self.spin.from;
        self.spin = SpinTrack { from, ..SpinTrack::NONE };
    }
}
