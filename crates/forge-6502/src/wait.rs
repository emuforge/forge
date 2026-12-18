//! Loops that wait, which a machine can pass at once ([`Cpu::waiting`], [`Cpu::pass_waits`]).
//!
//! A loop waits when one pass of it, from its start back to its start, leaves the processor as it
//! found it, but for its count of cycles: the registers and the flags are the same, and it wrote
//! nothing. When every read in the pass gives the same and changes nothing, and `/NMI` and `/IRQ`
//! stay as they are, the next pass does the same again: the processor is a function of its state,
//! what it reads and its interrupt inputs. It can only leave such a loop when one of those changes.
//! So a machine that knows for how many cycles they cannot change can run its own part of those
//! cycles without the processor and count whole passes here. The pass in which anything could
//! change is run as usual.
//!
//! [`Cpu::waiting`] finds such a pass by running the processor on a bus that only looks: it gives
//! what the machine promises for each read, refuses every write, and holds the interrupt inputs at
//! their levels of the last cycle. The instructions, their cycles and their polls are the same code
//! as [`Cpu::step`]'s.
//!
//! A machine that steps the processor itself can ask [`Cpu::branched_back`] after each step and
//! then [`Cpu::pass_wait`], which looks for a wait at the target of the jump back and counts the
//! whole passes that fit in the cycles it gives; loops found not to wait are left alone for a
//! while.

use crate::{Bus, Cpu};

/// The most bus cycles of a pass that is looked for.
const MOST: usize = 64;

/// The longest backward jump after which a wait is looked for, in bytes.
const MAX_BACK: u16 = 64;
/// The fewest cycles worth looking for a wait in: looking costs more than stepping a few.
const MIN_LEFT: u64 = 64;
/// Backward jumps to a loop that was not a wait before it is looked at again.
const RETRY: u16 = 1024;
/// Loops remembered as not waits.
const WAYS: usize = 8;

/// Loops found not to wait: derived, never saved, equal to any other. It changes only how often
/// [`Cpu::pass_wait`] looks, never what the processor does.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NotWaits {
    /// Start of each loop (`u32::MAX`: none), in the slot its address picks.
    head: [u32; WAYS],
    /// Backward jumps to it left before it is looked at again.
    wait: [u16; WAYS],
}

impl NotWaits {
    pub(crate) const NONE: Self = Self { head: [u32::MAX; WAYS], wait: [0; WAYS] };

    fn slot(head: u16) -> usize {
        usize::from(head ^ (head >> 3)) % WAYS
    }

    /// Whether the loop at `head` is to be looked at: not if it was found not to wait a short
    /// while ago.
    #[inline(always)]
    fn wanted(&mut self, head: u16) -> bool {
        let i = Self::slot(head);
        if self.head[i] == u32::from(head) && self.wait[i] != 0 {
            self.wait[i] -= 1;
            return false;
        }
        true
    }

    fn set_no(&mut self, head: u16) {
        let i = Self::slot(head);
        self.head[i] = u32::from(head);
        self.wait[i] = RETRY;
    }
}

impl PartialEq for NotWaits {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for NotWaits {}

/// One pass of a loop that waits: the addresses that it reads, cycle by cycle, and the processor
/// as the pass leaves it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wait {
    reads: [u16; MOST],
    cycles: u8,
    after: Cpu,
}

impl Wait {
    /// The addresses that a pass reads, in its order: one for each of its cycles.
    #[must_use]
    pub fn reads(&self) -> &[u16] {
        &self.reads[..usize::from(self.cycles)]
    }

    /// Bus cycles in a pass.
    #[must_use]
    pub fn cycles(&self) -> u64 {
        u64::from(self.cycles)
    }
}

/// The bus of a pass that is only looked at.
struct Looking<P> {
    peek: P,
    reads: [u16; MOST],
    cycles: usize,
    /// A write, a read that cannot be promised, or a pass too long for `reads`.
    refused: bool,
    nmi: bool,
    irq: bool,
}

impl<P: FnMut(u16) -> Option<u8>> Bus for Looking<P> {
    fn read(&mut self, address: u16) -> u8 {
        if self.cycles == MOST {
            self.refused = true;
            return 0;
        }
        self.reads[self.cycles] = address;
        self.cycles += 1;
        (self.peek)(address).unwrap_or_else(|| {
            self.refused = true;
            0
        })
    }

    fn write(&mut self, _address: u16, _value: u8) {
        self.refused = true;
    }

    fn nmi(&mut self) -> bool {
        self.nmi
    }

    fn irq(&mut self) -> bool {
        self.irq
    }
}

impl Cpu {
    /// Whether the next steps are a pass of a loop that waits: from PC back to PC, at most 64 bus
    /// cycles, they read only what `peek` gives, write nothing, take no interrupt while `/NMI` and
    /// `/IRQ` stay at their levels of the last cycle, and leave the processor as it is, but for
    /// its count of cycles and the inputs of its next poll, which a pass overwrites before it polls
    /// ([`Cpu::read`]). `peek` gives what a read of an address gives, without changing anything,
    /// or `None` when the machine cannot promise that every read of it gives that.
    ///
    /// It is not one while an interrupt, a reset or a jam is next, or an NMI edge waits.
    pub fn waiting(&self, peek: impl FnMut(u16) -> Option<u8>) -> Option<Wait> {
        if self.resetting || self.jammed || self.interrupt || self.nmi_edge {
            return None;
        }
        let mut bus = Looking {
            peek,
            reads: [0; MOST],
            cycles: 0,
            refused: false,
            nmi: self.nmi_line,
            irq: self.irq_line,
        };
        let mut after = self.clone();
        loop {
            after.step(&mut bus);
            if bus.refused || after.interrupt || after.jammed {
                return None;
            }
            if after.pc == self.pc {
                break;
            }
        }
        let same = Cpu {
            cycles: self.cycles,
            poll_nmi: self.poll_nmi,
            poll_irq: self.poll_irq,
            ..after.clone()
        };
        (same == *self).then_some(Wait { reads: bus.reads, cycles: bus.cycles as u8, after })
    }

    /// Counts `passes` passes of a wait that [`Cpu::waiting`] found, as if the processor had run
    /// them. The machine has run its own part of their cycles, every read gave what it promised,
    /// and `/NMI` and `/IRQ` stayed in all of them as they were before. The processor is as a pass
    /// leaves it, with its cycles counted.
    pub fn pass_waits(&mut self, wait: &Wait, passes: u64) {
        if passes == 0 {
            return;
        }
        let cycles = self.cycles.wrapping_add(passes * wait.cycles());
        self.clone_from(&wait.after);
        self.cycles = cycles;
    }

    /// Whether the step that began at `from` jumped back a short way, to a loop that
    /// [`Cpu::pass_wait`] is to look at. A machine that steps the processor asks this after each
    /// step.
    #[inline(always)]
    pub fn branched_back(&mut self, from: u16) -> bool {
        from.wrapping_sub(self.pc) < MAX_BACK && self.not_waits.wanted(self.pc)
    }

    /// After a jump back, with `left` cycles that the machine would still step the processor
    /// (it steps while fewer than `left` have run) and in which it promises that `/NMI`, `/IRQ`
    /// and every read that `peek` answers stay as they are: if [`Cpu::waiting`] finds a wait,
    /// counts the whole passes that fit ([`Cpu::pass_waits`]) and returns their cycles. 0 when
    /// none were counted, or when fewer than 64 cycles are left; a loop that is not a wait is looked
    /// at again only after 1,024 more jumps back to it.
    pub fn pass_wait(&mut self, left: u64, peek: impl FnMut(u16) -> Option<u8>) -> u64 {
        if left < MIN_LEFT || self.resetting || self.jammed || self.interrupt || self.nmi_edge {
            return 0;
        }
        let head = self.pc;
        let Some(wait) = self.waiting(peek) else {
            self.not_waits.set_no(head);
            return 0;
        };
        let passes = left / wait.cycles();
        self.pass_waits(&wait, passes);
        passes * wait.cycles()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Variant;
    use crate::flag::I;

    /// 64 KiB of memory, with interrupt inputs that stay as they are set.
    struct Memory {
        bytes: Vec<u8>,
        reads: Vec<u16>,
        nmi: bool,
        irq: bool,
    }

    impl Bus for Memory {
        fn read(&mut self, address: u16) -> u8 {
            self.reads.push(address);
            self.bytes[usize::from(address)]
        }
        fn write(&mut self, address: u16, value: u8) {
            self.bytes[usize::from(address)] = value;
        }
        fn nmi(&mut self) -> bool {
            self.nmi
        }
        fn irq(&mut self) -> bool {
            self.irq
        }
    }

    /// A processor at `pc` after one instruction there, with the code at `pc`.
    fn at(pc: u16, code: &[u8], p: u8, nmi: bool, irq: bool) -> (Cpu, Memory) {
        let mut bytes = vec![0xEA; 0x10000];
        for (offset, &byte) in code.iter().enumerate() {
            bytes[usize::from(pc.wrapping_add(offset as u16))] = byte;
        }
        let mut memory = Memory { bytes, reads: Vec::new(), nmi, irq };
        let mut cpu = Cpu::new(Variant::Ricoh2A03);
        cpu.resetting = false;
        cpu.pc = pc;
        cpu.p = p;
        cpu.nmi_line = nmi;
        cpu.irq_line = irq;
        // The first pass, as a machine runs it before it looks for a wait.
        cpu.step(&mut memory);
        (cpu, memory)
    }

    /// A machine that steps until `target`, passing waits or not.
    fn run_to(cpu: &mut Cpu, memory: &mut Memory, target: u64, pass: bool) {
        while cpu.cycles() < target {
            let from = cpu.pc;
            cpu.step(memory);
            if pass && cpu.cycles() < target && cpu.branched_back(from) {
                let bytes = &memory.bytes;
                cpu.pass_wait(target - cpu.cycles(), |a| Some(bytes[usize::from(a)]));
            }
        }
    }

    #[test]
    fn pass_wait_leaves_the_processor_as_stepping_does() {
        // LDA $0200; BEQ back; LDX #$55; JMP *. An IRQ handler at $9000: INC $0201; RTI. A
        // countdown: LDY #200; DEY; BNE back, before the poll.
        let code = [0xA0, 200, 0x88, 0xD0, 0xFD, 0xAD, 0x00, 0x02, 0xF0, 0xFB, 0xA2, 0x55];
        let (mut base, _) = at(0x8000, &[0xEA], 0x24, false, false);
        base.pc = 0x8000;
        let mut machines = [(base.clone(), true), (base, false)].map(|(cpu, pass)| {
            let mut bytes = vec![0xEA; 0x10000];
            bytes[0x8000..0x8000 + code.len()].copy_from_slice(&code);
            bytes[0x800C..0x800F].copy_from_slice(&[0x4C, 0x0C, 0x80]);
            bytes[0x9000..0x9004].copy_from_slice(&[0xEE, 0x01, 0x02, 0x40]);
            bytes[0xFFFE..].copy_from_slice(&[0x00, 0x90]);
            (cpu, Memory { bytes, reads: Vec::new(), nmi: false, irq: false }, pass)
        });
        let mut target = 0;
        for slice in 0..30u64 {
            target += 997;
            for (cpu, memory, pass) in &mut machines {
                memory.reads.clear();
                if slice == 10 {
                    cpu.p &= !I;
                    memory.irq = true;
                }
                if slice == 11 {
                    memory.irq = false;
                }
                if slice == 20 {
                    memory.bytes[0x200] = 1;
                }
                run_to(cpu, memory, target, *pass);
            }
            assert_eq!(machines[0].0, machines[1].0, "slice {slice}");
            assert_eq!(machines[0].1.bytes, machines[1].1.bytes, "slice {slice}");
            if slice == 5 {
                assert!(machines[0].1.reads.len() * 10 < machines[1].1.reads.len());
            }
        }
        assert_eq!(machines[0].0.x, 0x55);
        assert_ne!(machines[0].1.bytes[0x201], 0);
    }

    #[test]
    fn passes_that_are_counted_leave_the_processor_as_passes_that_run() {
        let cases: [(u16, &[u8], u8, bool, bool); 12] = [
            // LDA a; BMI back. LDA d; BNE back (with an IRQ that I masks). BIT a; BMI back, over a
            // page.
            (0x8000, &[0xAD, 0x34, 0x12, 0x30, 0xFB], 0x24, false, false),
            (0x8000, &[0xA5, 0x10, 0xD0, 0xFC], 0x24, false, true),
            (0x80FC, &[0x2C, 0x34, 0x12, 0x30, 0xFB], 0x24, true, false),
            (0x8123, &[0x4C, 0x23, 0x81], 0x24, false, false),
            (0x0300, &[0x4C, 0x00, 0x03], 0x24, true, true),
            (0xC000, &[0xD0, 0xFE], 0x24, false, false),
            (0xC000, &[0xF0, 0xFE], 0x26, false, true),
            (0xC0FE, &[0x10, 0xFE], 0x24, false, false),
            (0xC0FF, &[0x30, 0xFE], 0xA4, true, false),
            (0xFFFF, &[0x50, 0xFE], 0x24, false, false),
            (0xC000, &[0x70, 0xFE], 0x64, false, true),
            (0xC000, &[0x90, 0xFE], 0x20, false, false),
        ];
        for (pc, code, p, nmi, irq) in cases {
            let (mut passed, mut memory) = at(pc, code, p, nmi, irq);
            // `/IRQ` as it changed in the last cycle, which the poll has not seen yet: it does not
            // matter when I masks it, or when it went high.
            if p & I != 0 || !irq {
                passed.poll_irq = !irq;
            }
            let wait = passed.waiting(|a| Some(memory.bytes[usize::from(a)])).expect("a wait");
            let mut run = passed.clone();
            let start = run.pc;
            let pass = |cpu: &mut Cpu, memory: &mut Memory| {
                cpu.step(memory);
                while cpu.pc != start {
                    cpu.step(memory);
                }
            };
            for passes in 0..5 {
                memory.reads.clear();
                pass(&mut run, &mut memory);
                assert_eq!(memory.reads, wait.reads(), "the reads at {pc:04X}");
                passed.pass_waits(&wait, 1);
                assert_eq!(passed, run, "{passes} passes at {pc:04X}");
            }
            passed.pass_waits(&wait, 7);
            (0..7).for_each(|_| pass(&mut run, &mut memory));
            assert_eq!(passed, run, "7 passes at once at {pc:04X}");
        }
    }

    #[test]
    fn no_wait_is_found_where_the_next_step_could_do_something_else() {
        fn all(memory: &Memory) -> impl FnMut(u16) -> Option<u8> + '_ {
            |a| Some(memory.bytes[usize::from(a)])
        }
        // A branch whose condition fails, a loop that counts, JMP elsewhere, a loop that writes,
        // and one that calls.
        let codes: [(&[u8], u8); 5] = [
            (&[0xD0, 0xFE], 0x26),
            (&[0xE8, 0xD0, 0xFD], 0x24),
            (&[0x4C, 0, 0x90], 0x24),
            (&[0x8D, 0x00, 0x03, 0x4C, 0x00, 0x80], 0x24),
            (&[0x20, 0x06, 0x80, 0x4C, 0x00, 0x80, 0x60], 0x24),
        ];
        for (code, p) in codes {
            let (mut cpu, memory) = at(0x8000, code, p, false, false);
            cpu.pc = 0x8000;
            assert_eq!(cpu.waiting(all(&memory)), None, "{code:02X?}");
        }
        // An IRQ that I does not mask: the step after the pass takes it, and without it found yet,
        // the level still rules the wait out.
        let (mut cpu, memory) = at(0x8000, &[0x4C, 0, 0x80], 0x20, false, true);
        assert_eq!(cpu.waiting(all(&memory)), None);
        cpu.interrupt = false;
        assert_eq!(cpu.waiting(all(&memory)), None);
        // An NMI edge that waits.
        let (mut cpu, memory) = at(0x8000, &[0x4C, 0, 0x80], 0x24, false, false);
        assert!(cpu.waiting(all(&memory)).is_some());
        cpu.nmi_edge = true;
        assert_eq!(cpu.waiting(all(&memory)), None);
        // A read that the machine cannot promise: the address's high byte, or a branch's read of
        // the next opcode.
        for (code, unsure) in [(&[0x4C, 0, 0x80][..], 0x8002), (&[0xD0, 0xFE], 0x8002)] {
            let (mut cpu, memory) = at(0x8000, code, 0x24, false, false);
            cpu.pc = 0x8000;
            assert!(cpu.waiting(all(&memory)).is_some());
            let peek = |a: u16| (a != unsure).then(|| memory.bytes[usize::from(a)]);
            assert_eq!(cpu.waiting(peek), None, "{code:02X?}");
        }
    }
}
