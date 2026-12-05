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

use crate::{Bus, Cpu};

/// The most bus cycles of a pass that is looked for.
const MOST: usize = 64;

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
