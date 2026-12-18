//! Wait loops: a short loop that only reads memory the board declares pure and comes back to
//! its start with the processor as it found it is passed many iterations at once.
//!
//! The processor is a function of its state, what it reads and its interrupt inputs. When a
//! branch goes back a short way, the loop from its target is run for real on a bus that watches
//! it ([`Watch`]): every address it reads or fetches must be one for which
//! [`Bus::read_is_pure`] holds, and it must write nothing, do no I/O and take no interrupt. If it
//! comes back to its start with every register as it was (`PSW` and the privileged registers
//! too), but for the cycle count, the next iteration does the same, and so does every one
//! after it until something outside changes, which a board that declares a range pure promises
//! cannot happen within the cycles it lets the CPU run. Whole iterations are then counted as
//! cycles up to that limit; the rest is stepped. An inner loop that comes back to the same start
//! several times before the state repeats is one iteration.

use crate::{Bus, V60};

/// The longest backward branch looked at, in bytes.
const MAX_BACK: u32 = 64;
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
    interrupted: bool,
}

impl Watch<'_> {
    #[inline]
    fn check(&mut self, addr: u32, len: u32) {
        if !self.bus.read_is_pure(addr) || !self.bus.read_is_pure(addr.wrapping_add(len - 1)) {
            self.impure = true;
        }
    }
}

impl Bus for Watch<'_> {
    fn read_u8(&mut self, addr: u32) -> u8 {
        self.check(addr, 1);
        self.bus.read_u8(addr)
    }

    fn write_u8(&mut self, addr: u32, val: u8) {
        self.impure = true;
        self.bus.write_u8(addr, val);
    }

    fn read_u16(&mut self, addr: u32) -> u16 {
        self.check(addr, 2);
        self.bus.read_u16(addr)
    }

    fn read_u32(&mut self, addr: u32) -> u32 {
        self.check(addr, 4);
        self.bus.read_u32(addr)
    }

    fn write_u16(&mut self, addr: u32, val: u16) {
        self.impure = true;
        self.bus.write_u16(addr, val);
    }

    fn write_u32(&mut self, addr: u32, val: u32) {
        self.impure = true;
        self.bus.write_u32(addr, val);
    }

    fn io_read_u8(&mut self, addr: u32) -> u8 {
        self.impure = true;
        self.bus.io_read_u8(addr)
    }

    fn io_read_u16(&mut self, addr: u32) -> u16 {
        self.impure = true;
        self.bus.io_read_u16(addr)
    }

    fn io_read_u32(&mut self, addr: u32) -> u32 {
        self.impure = true;
        self.bus.io_read_u32(addr)
    }

    fn io_write_u8(&mut self, addr: u32, val: u8) {
        self.impure = true;
        self.bus.io_write_u8(addr, val);
    }

    fn io_write_u16(&mut self, addr: u32, val: u16) {
        self.impure = true;
        self.bus.io_write_u16(addr, val);
    }

    fn io_write_u32(&mut self, addr: u32, val: u32) {
        self.impure = true;
        self.bus.io_write_u32(addr, val);
    }

    fn irq_pending(&mut self) -> bool {
        self.bus.irq_pending()
    }

    fn acknowledge_irq(&mut self) -> u8 {
        self.interrupted = true;
        self.bus.acknowledge_irq()
    }

    fn nmi_pending(&mut self) -> bool {
        self.bus.nmi_pending()
    }

    fn acknowledge_nmi(&mut self) {
        self.interrupted = true;
        self.bus.acknowledge_nmi();
    }

    fn read_is_pure(&self, addr: u32) -> bool {
        self.bus.read_is_pure(addr)
    }
}

impl V60 {
    /// Whether the instruction that began at `from` branched back to a loop that
    /// [`V60::pass_wait`] is to look at. A board that steps the CPU asks this after each step.
    #[inline(always)]
    pub fn branched_back(&mut self, from: u32) -> bool {
        from.wrapping_sub(self.pc) < MAX_BACK && self.spin.wanted(self.pc)
    }

    /// After a branch back to `PC`, with `left` cycles that the board lets the CPU run before
    /// anything outside may change: watches the loop from here and, if it is a wait, passes its
    /// whole iterations that fit. Returns the cycles run, the watched iteration included (0 when
    /// nothing ran). [`V60::run`] does this itself; a board that steps the CPU calls it after a
    /// step for which [`V60::branched_back`] holds.
    #[cold]
    #[inline(never)]
    pub fn pass_wait<B: Bus>(&mut self, bus: &mut B, left: u32) -> u32 {
        let head = self.pc;
        if left == 0 || self.halted || self.nmi_pending {
            return 0;
        }
        if !bus.read_is_pure(head) {
            return 0;
        }
        let mut before = self.clone();
        let mut watch = Watch { bus, impure: false, interrupted: false };
        let mut spent = 0u32;
        let mut steps = 0u32;
        // `Some(true)`: a wait; `Some(false)`: not one; `None`: cut short by an interrupt or the
        // end of the time given, so it is looked at again next time.
        let wait = loop {
            let ran = self.step_inner(&mut watch);
            self.cycles = self.cycles.wrapping_add(u64::from(ran));
            spent = spent.saturating_add(ran);
            steps += 1;
            if spent >= left || watch.interrupted {
                break None;
            }
            if watch.impure || self.halted || steps == MAX_STEPS {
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
                self.spin.set_no(head);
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
    use crate::{Bus, V60, psw};

    /// 64 KiB of RAM; `pure` says whether its reads may be declared pure.
    struct Ram {
        mem: Vec<u8>,
        pure: bool,
        reads: u64,
        irq: bool,
    }

    impl Bus for Ram {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.reads += 1;
            self.mem[addr as usize & 0xFFFF]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            self.mem[addr as usize & 0xFFFF] = val;
        }

        fn irq_pending(&mut self) -> bool {
            self.irq
        }

        fn acknowledge_irq(&mut self) -> u8 {
            self.irq = false;
            0x50
        }

        fn read_is_pure(&self, _addr: u32) -> bool {
            self.pure
        }
    }

    /// `CMP.W R0, /0500h / BE $-7 / HALT` at 100h.
    const POLL: [u8; 10] = [0xBC, 0x00, 0xF3, 0x00, 0x05, 0x00, 0x00, 0x64, 0xF9, 0x00];

    fn pair(code: &[u8]) -> [(V60, Ram); 2] {
        [true, false].map(|pure| {
            let mut cpu = V60::new();
            cpu.pc = 0x100;
            cpu.r[31] = 0x8000;
            let mut ram = Ram { mem: vec![0; 0x1_0000], pure, reads: 0, irq: false };
            ram.mem[0x100..0x100 + code.len()].copy_from_slice(code);
            (cpu, ram)
        })
    }

    fn run_both(m: &mut [(V60, Ram); 2], budget: u32) {
        for (cpu, ram) in m.iter_mut() {
            cpu.run(ram, budget);
        }
        assert_eq!(m[0].0, m[1].0);
        assert_eq!(m[0].0.cycles(), m[1].0.cycles());
    }

    #[test]
    fn poll_is_passed_and_left_when_memory_changes() {
        let mut m = pair(&POLL);
        for _ in 0..5 {
            run_both(&mut m, 1001);
        }
        assert!(m[0].1.reads * 10 < m[1].1.reads, "the wait was passed");
        for (_, ram) in m.iter_mut() {
            ram.mem[0x500] = 1;
        }
        run_both(&mut m, 1001);
        assert!(m[0].0.halted);
    }

    #[test]
    fn poll_is_left_when_an_interrupt_comes() {
        let mut m = pair(&POLL);
        for (cpu, ram) in m.iter_mut() {
            cpu.set_psw(cpu.psw | psw::IE);
            // Vector 50h at SBR 0: a handler at 300h that branches to itself.
            ram.mem[0x140..0x144].copy_from_slice(&0x300u32.to_le_bytes());
            ram.mem[0x300..0x302].copy_from_slice(&[0x6A, 0x00]);
        }
        run_both(&mut m, 997);
        for (_, ram) in m.iter_mut() {
            ram.irq = true;
        }
        run_both(&mut m, 13);
        run_both(&mut m, 500);
        assert_eq!(m[0].0.pc, 0x300);
    }

    #[test]
    fn counted_loop_is_stepped() {
        // DEC.W R1 / BNE $-2 / HALT, with R1 = 1000.
        let mut m = pair(&[0xD5, 0x61, 0x65, 0xFE, 0x00]);
        for (cpu, _) in m.iter_mut() {
            cpu.r[1] = 1000;
        }
        for _ in 0..40 {
            run_both(&mut m, 500);
        }
        assert!(m[0].0.halted);
        assert_eq!(m[0].0.r[1], 0);
    }

    #[test]
    fn pass_wait_stops_where_stepping_would() {
        // A board that steps the CPU gives it the cycles until its next event.
        let mut m = pair(&POLL);
        for (i, (cpu, ram)) in m.iter_mut().enumerate() {
            let mut left = 5000u32;
            while left > 0 {
                let pc = cpu.pc;
                let ran = cpu.step(ram);
                left = left.saturating_sub(ran);
                if i == 0 && left > 0 && cpu.branched_back(pc) {
                    left -= cpu.pass_wait(ram, left);
                }
            }
        }
        assert_eq!(m[0].0, m[1].0);
        assert!(m[0].1.reads * 10 < m[1].1.reads);
    }
}
