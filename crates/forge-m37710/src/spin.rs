//! Wait loops: a short loop that only reads memory the board declares pure and comes back to
//! its start with the processor as it found it is passed many iterations at once.
//!
//! The processor is a function of its state, what it reads and its interrupt inputs. When a
//! branch goes back a short way, the loop from its target is run for real on a bus that watches
//! it ([`Watch`]): every external address it reads or fetches must be one for which
//! [`Bus::read_is_pure`] holds, and it must write nothing outside the chip and read no port or
//! A/D input; internal RAM and the SFRs are part of the state compared. If no interrupt is
//! taken and it comes back to its start with every register, the internal RAM and the SFRs as
//! they were, but for the cycle count and the timers' deferred cycles, the next iteration does
//! the same, and so does every one after it until something outside changes, which a board that
//! declares a range pure promises cannot happen within a run. Whole iterations are counted as
//! cycles up to the end of the run and short of the next timer event; the rest is stepped. An
//! inner loop that comes back to the same start several times before the state repeats is one
//! iteration.

use crate::{Bus, M37710};

/// The longest backward branch looked at, in bytes.
const MAX_BACK: u16 = 64;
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
    fn read_u8(&mut self, addr: u32) -> u8 {
        if !self.bus.read_is_pure(addr) {
            self.impure = true;
        }
        self.bus.read_u8(addr)
    }

    fn write_u8(&mut self, addr: u32, val: u8) {
        self.impure = true;
        self.bus.write_u8(addr, val);
    }

    fn read_port(&mut self, port: u8) -> u8 {
        self.impure = true;
        self.bus.read_port(port)
    }

    fn write_port(&mut self, port: u8, val: u8) {
        self.impure = true;
        self.bus.write_port(port, val);
    }

    fn read_adc(&mut self, channel: u8) -> u16 {
        self.impure = true;
        self.bus.read_adc(channel)
    }

    fn read_is_pure(&self, addr: u32) -> bool {
        self.bus.read_is_pure(addr)
    }
}

impl M37710 {
    /// Whether the instruction that started at `from` (in the same bank) branched back to a loop
    /// that is to be looked at.
    #[inline(always)]
    pub(crate) fn branched_back(&mut self, from: u16) -> bool {
        from.wrapping_sub(self.pc) < MAX_BACK
            && self.spin.wanted((u32::from(self.pg) << 16) | u32::from(self.pc))
    }

    /// After a branch back to `PG:PC` with `left` cycles left in the run: watches the loop from
    /// here and, if it is a wait, passes its whole iterations that fit. Returns the cycles run.
    #[cold]
    #[inline(never)]
    pub(crate) fn spin(&mut self, bus: &mut impl Bus, left: u32) -> u32 {
        let head = (u32::from(self.pg) << 16) | u32::from(self.pc);
        if self.waiting || self.stopped || !bus.read_is_pure(head) {
            return 0;
        }
        let mut before = self.clone();
        let mut watch = Watch { bus, impure: false };
        let mut spent = 0u32;
        let mut steps = 0u32;
        // `Some(true)`: a wait; `Some(false)`: not one; `None`: cut short by an interrupt or the
        // end of the run, so it is looked at again next time.
        let wait = loop {
            if let Some(irq_cyc) = self.service_pending_irq(&mut watch) {
                spent = spent.saturating_add(irq_cyc);
                self.cycles = self.cycles.wrapping_add(u64::from(irq_cyc));
                self.sfr.add_cycles(irq_cyc);
                break None;
            }
            let cyc = self.execute_one(&mut watch);
            spent = spent.saturating_add(cyc);
            self.cycles = self.cycles.wrapping_add(u64::from(cyc));
            self.sfr.add_cycles(cyc);
            steps += 1;
            if spent >= left {
                break None;
            }
            if watch.impure || self.waiting || self.stopped || steps == MAX_STEPS {
                break Some(false);
            }
            if (u32::from(self.pg) << 16) | u32::from(self.pc) == head {
                before.cycles = self.cycles;
                before.sfr.timer_cycles_acc = self.sfr.timer_cycles_acc;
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
        let mut room = left - spent;
        let to_timer = self.sfr.cycles_to_next_timer();
        if to_timer != crate::NO_TIMER_EVENT {
            // Stay short of the next timer event, where the timers change and may interrupt.
            room = room.min(to_timer - 1);
        }
        let skip = room / spent * spent;
        if skip != 0 {
            self.cycles = self.cycles.wrapping_add(u64::from(skip));
            self.sfr.add_cycles(skip);
        }
        spent + skip
    }
}

#[cfg(test)]
mod tests {
    use crate::{Bus, M37710, Variant, flag};

    /// 64 KiB of external memory; `pure` says whether it may be declared pure.
    struct Ram {
        mem: Vec<u8>,
        pure: bool,
        reads: u64,
    }

    impl Bus for Ram {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.reads += 1;
            self.mem[addr as usize & 0xFFFF]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            self.mem[addr as usize & 0xFFFF] = val;
        }

        fn read_is_pure(&self, _addr: u32) -> bool {
            self.pure
        }
    }

    fn pair(code: &[u8]) -> [(M37710, Ram); 2] {
        [true, false].map(|pure| {
            let mut cpu = M37710::new(Variant::M37702);
            cpu.pc = 0xC000;
            cpu.p = flag::M | flag::X | flag::I;
            let mut ram = Ram { mem: vec![0; 0x1_0000], pure, reads: 0 };
            ram.mem[0xC000..0xC000 + code.len()].copy_from_slice(code);
            (cpu, ram)
        })
    }

    fn run_both(m: &mut [(M37710, Ram); 2], cycles: u32) {
        for (cpu, ram) in m.iter_mut() {
            cpu.run(ram, cycles);
        }
        assert_eq!(m[0].0, m[1].0);
        assert_eq!(m[0].0.cycles, m[1].0.cycles);
    }

    #[test]
    fn internal_ram_poll_is_passed_and_left_when_it_changes() {
        // LDA $85 / BEQ $C000 / LDA #$55 / BRA *.
        let mut m = pair(&[0xA5, 0x85, 0xF0, 0xFC, 0xA9, 0x55, 0x80, 0xFE]);
        for _ in 0..5 {
            run_both(&mut m, 1001);
        }
        assert!(m[0].1.reads * 10 < m[1].1.reads, "the wait was passed");
        for (cpu, _) in m.iter_mut() {
            cpu.internal_ram[0x85 - 0x80] = 1;
        }
        run_both(&mut m, 1001);
        assert_eq!(m[0].0.a & 0xFF, 0x55);
    }

    #[test]
    fn external_poll_is_left_when_the_board_writes() {
        // LDA $2000 / BEQ $C000 / LDA #$55 / BRA *.
        let mut m = pair(&[0xAD, 0x00, 0x20, 0xF0, 0xFB, 0xA9, 0x55, 0x80, 0xFE]);
        for _ in 0..5 {
            run_both(&mut m, 997);
        }
        assert!(m[0].1.reads * 10 < m[1].1.reads, "the wait was passed");
        for (_, ram) in m.iter_mut() {
            ram.mem[0x2000] = 1;
        }
        run_both(&mut m, 997);
        assert_eq!(m[0].0.a & 0xFF, 0x55);
    }

    #[test]
    fn counted_loop_is_stepped() {
        // LDX #200 / DEX / BNE $C002 / LDA #$55 / BRA *.
        let mut m = pair(&[0xA2, 0xC8, 0xCA, 0xD0, 0xFD, 0xA9, 0x55, 0x80, 0xFE]);
        for _ in 0..20 {
            run_both(&mut m, 100);
        }
        assert_eq!(m[0].0.a & 0xFF, 0x55);
    }
}
