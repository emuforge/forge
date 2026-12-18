//! Wait loops: a short loop that only reads memory the board declares pure and comes back to
//! its start with the processor as it found it is passed many iterations at once.
//!
//! The processor is a function of its state, what it reads and its interrupt inputs, which the
//! board sets between steps. A board that steps the CPU asks [`Cpu::branched_back`] after each
//! step; when it holds, [`Cpu::pass_wait`] runs the loop from the branch's target once for real
//! on a bus that watches it ([`Watch`]). It is a wait when every address it reads or fetches is
//! one for which [`Bus::read_is_pure`] holds, it writes nothing, no interrupt is due, and it
//! comes back to its start with every register as it was, but for the cycle count. The next
//! iteration then does the same, and so does every one after it until something outside
//! changes, which a board that declares a range pure promises cannot happen within the cycles it
//! gives. Whole iterations are counted as cycles up to that limit; the board steps the rest. An
//! inner loop that comes back to the same start several times before the state repeats is one
//! iteration.

use crate::{Bus, Cpu};

/// The longest backward branch looked at, in bytes.
const MAX_BACK: u16 = 64;
/// The fewest cycles worth looking for a wait in: watching an iteration costs more than
/// stepping a few.
const MIN_LEFT: u32 = 64;
/// The most instructions of a watched iteration (an inner loop's passes included).
const MAX_STEPS: u32 = 32;
/// Backward branches to a loop that was not a wait before it is looked at again.
const RETRY: u16 = 1024;
/// Loops remembered as not waits.
const WAYS: usize = 8;

/// Loops found not to be waits: derived, never saved, equal to any other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpinCache {
    /// Start of each loop (`u32::MAX`: none), in the slot its address picks.
    head: [u32; WAYS],
    /// Backward branches to it left before it is looked at again.
    wait: [u16; WAYS],
}

impl SpinCache {
    pub(crate) const NONE: Self = Self { head: [u32::MAX; WAYS], wait: [0; WAYS] };

    /// Whether the loop starting at `head` is to be looked at: not if it was found not to wait
    /// a short while ago.
    #[inline(always)]
    pub(crate) fn wanted(&mut self, head: u32) -> bool {
        let i = ((head ^ (head >> 3)) as usize) % WAYS;
        if self.head[i] == head && self.wait[i] != 0 {
            self.wait[i] -= 1;
            return false;
        }
        true
    }

    fn set_no(&mut self, head: u32) {
        let i = ((head ^ (head >> 3)) as usize) % WAYS;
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

/// The bus of an iteration that is watched: every access goes to the board's bus as usual,
/// and anything that could make the next iteration differ is noted.
struct Watch<'a> {
    bus: &'a mut dyn Bus,
    impure: bool,
}

impl Bus for Watch<'_> {
    fn read(&mut self, addr: u16) -> u8 {
        if !self.bus.read_is_pure(addr) {
            self.impure = true;
        }
        self.bus.read(addr)
    }

    fn fetch(&mut self, addr: u16) -> u8 {
        if !self.bus.read_is_pure(addr) {
            self.impure = true;
        }
        self.bus.fetch(addr)
    }

    fn write(&mut self, addr: u16, val: u8) {
        self.impure = true;
        self.bus.write(addr, val);
    }

    fn idle(&mut self, cycles: u32) {
        self.bus.idle(cycles);
    }

    fn read_is_pure(&self, addr: u16) -> bool {
        self.bus.read_is_pure(addr)
    }
}

impl Cpu {
    /// Whether the instruction that began at `from` branched back to a loop that
    /// [`Cpu::pass_wait`] is to look at. A board that wants its waits passed asks this after
    /// each step.
    #[inline(always)]
    pub fn branched_back(&mut self, from: u16) -> bool {
        from.wrapping_sub(self.pc) < MAX_BACK && self.spin.wanted(u32::from(self.pc))
    }

    /// After a branch back to `PC`, with `left` cycles that the board lets the CPU run before
    /// anything outside may change (it would step while fewer than `left` have run): watches the
    /// loop from here and, if it is a wait, passes its whole iterations that fit. Returns the
    /// cycles run, the watched iteration included (0 when nothing ran).
    #[cold]
    #[inline(never)]
    pub fn pass_wait(&mut self, bus: &mut impl Bus, left: u32) -> u32 {
        let head = self.pc;
        if left < MIN_LEFT || self.cwai || self.sync || !bus.read_is_pure(head) {
            return 0;
        }
        let mut before = self.clone();
        let mut watch = Watch { bus, impure: false };
        let mut spent = 0u32;
        let mut steps = 0u32;
        // `Some(true)`: a wait; `Some(false)`: not one; `None`: cut short by an interrupt or the
        // end of the time given, so it is looked at again next time.
        let wait = loop {
            if self.nmi_latched
                || (self.firq_line && self.cc & crate::cc::F == 0)
                || (self.irq_line && self.cc & crate::cc::I == 0)
            {
                break None;
            }
            spent += self.step(&mut watch);
            steps += 1;
            if spent >= left {
                break None;
            }
            if watch.impure || self.cwai || self.sync || steps == MAX_STEPS {
                break Some(false);
            }
            if self.pc == head {
                before.cycles = self.cycles;
                if before == *self {
                    break Some(true);
                }
            }
        };
        if wait != Some(true) {
            if wait == Some(false) {
                self.spin.set_no(u32::from(head));
            }
            return spent;
        }
        let skip = (left - spent) / spent * spent;
        self.cycles = self.cycles.wrapping_add(u64::from(skip));
        spent + skip
    }
}

#[cfg(test)]
mod tests {
    use crate::{Bus, Cpu};

    /// 64 KiB of RAM; `pure` says whether it may be declared pure.
    struct Ram {
        mem: Vec<u8>,
        pure: bool,
        reads: u64,
    }

    impl Bus for Ram {
        fn read(&mut self, addr: u16) -> u8 {
            self.reads += 1;
            self.mem[usize::from(addr)]
        }

        fn write(&mut self, addr: u16, val: u8) {
            self.mem[usize::from(addr)] = val;
        }

        fn read_is_pure(&self, _addr: u16) -> bool {
            self.pure
        }
    }

    fn pair(code: &[u8]) -> [(Cpu, Ram); 2] {
        [true, false].map(|pure| {
            let mut ram = Ram { mem: vec![0; 0x1_0000], pure, reads: 0 };
            ram.mem[0x100..0x100 + code.len()].copy_from_slice(code);
            ram.mem[0xFFFE..].copy_from_slice(&[0x01, 0x00]);
            // IRQ handler at 300h: INC $0400 / RTI.
            ram.mem[0xFFF8..0xFFFA].copy_from_slice(&[0x03, 0x00]);
            ram.mem[0x300..0x304].copy_from_slice(&[0x7C, 0x04, 0x00, 0x3B]);
            let mut cpu = Cpu::new();
            cpu.reset(&mut ram);
            cpu.s = 0x8000;
            cpu.cc = 0;
            (cpu, ram)
        })
    }

    /// Steps as a board does, the first machine passing its waits.
    fn run_both(m: &mut [(Cpu, Ram); 2], left: u32) {
        for (i, (cpu, ram)) in m.iter_mut().enumerate() {
            let mut spent = 0;
            while spent < left {
                let pc = cpu.pc;
                spent += cpu.step(ram);
                if i == 0 && spent < left && cpu.branched_back(pc) {
                    spent += cpu.pass_wait(ram, left - spent);
                }
            }
        }
        assert_eq!(m[0].0, m[1].0);
        assert_eq!(m[0].1.mem, m[1].1.mem);
    }

    /// `LDA $0200 / BEQ $0100 / LDB #$55 / BRA *`.
    const POLL: [u8; 9] = [0xB6, 0x02, 0x00, 0x27, 0xFB, 0xC6, 0x55, 0x20, 0xFE];

    #[test]
    fn poll_is_passed_and_left_when_memory_changes() {
        let mut m = pair(&POLL);
        for _ in 0..5 {
            run_both(&mut m, 1001);
        }
        assert!(m[0].1.reads * 10 < m[1].1.reads, "the wait was passed");
        for (_, ram) in m.iter_mut() {
            ram.mem[0x200] = 1;
        }
        run_both(&mut m, 1001);
        assert_eq!(m[0].0.b, 0x55);
    }

    #[test]
    fn poll_is_left_when_an_interrupt_comes() {
        let mut m = pair(&POLL);
        run_both(&mut m, 997);
        for (cpu, _) in m.iter_mut() {
            cpu.set_irq(true);
        }
        run_both(&mut m, 30);
        for (cpu, _) in m.iter_mut() {
            cpu.set_irq(false);
        }
        run_both(&mut m, 500);
        assert_eq!(m[0].1.mem[0x400], 1);
    }

    #[test]
    fn counted_loop_is_stepped() {
        // LDX #1000 / LEAX -1,X / BNE * - 2 / LDB #$55 / BRA *.
        let mut m = pair(&[0x8E, 0x03, 0xE8, 0x30, 0x1F, 0x26, 0xFC, 0xC6, 0x55, 0x20, 0xFE]);
        for _ in 0..40 {
            run_both(&mut m, 500);
        }
        assert_eq!(m[0].0.b, 0x55);
    }
}
