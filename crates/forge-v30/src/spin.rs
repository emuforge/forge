//! Wait loops: a short loop that only reads memory the board declares pure and comes back to
//! its start with the processor as it found it is passed many iterations at once.
//!
//! The processor is a function of its state, what it reads and its inputs. When a jump goes
//! back a short way, one iteration from its target back to it is run for real on a bus that
//! watches it ([`Watch`]): every address it reads or fetches must be one for which
//! [`Bus::read_is_pure`] holds, and it must write nothing, do no I/O or port access, take no
//! DMA cycles, bus hold or interrupt, and run no `REP` (whose length depends on the time left
//! in the run). If it then finds the processor exactly as it was at the start (registers,
//! flags, prefetch queue, V25/V35 internal RAM, SFRs and timers), but for the cycle count and
//! the timers' deferred cycles, the next iteration does the same, and so does every one after
//! it until something outside changes, which a board that declares a range pure promises
//! cannot happen within a run. Whole iterations are then counted, as cycles, up to the end of
//! the run and short of the next V25/V35 timer event; the rest of the run is stepped. An inner
//! loop that comes back to the same start several times before the state repeats is one
//! iteration.

use crate::{Bus, V30};

/// The longest backward jump looked at, in bytes.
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

/// How [`V30::run`] steps this model.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunMode {
    /// V20/V30/V33: MAME's clocks, `REP` stopped by the time left.
    Nec,
    /// V25/V35: on-chip timers ticked after each step.
    V25,
    /// V30MZ and the rest: plain steps.
    Plain,
}

/// The bus of an iteration that is watched: every access goes to the board's bus as usual,
/// and anything that could make the next iteration differ is noted.
struct Watch<'a> {
    bus: &'a mut dyn Bus,
    impure: bool,
}

impl Watch<'_> {
    #[inline]
    fn check(&mut self, addr: u32) {
        if !self.bus.read_is_pure(addr) {
            self.impure = true;
        }
    }
}

impl Bus for Watch<'_> {
    fn read_u8(&mut self, addr: u32) -> u8 {
        self.check(addr);
        self.bus.read_u8(addr)
    }

    fn write_u8(&mut self, addr: u32, val: u8) {
        self.impure = true;
        self.bus.write_u8(addr, val);
    }

    fn read_u16(&mut self, addr: u32) -> u16 {
        self.check(addr);
        self.check((addr + 1) & 0xF_FFFF);
        self.bus.read_u16(addr)
    }

    fn write_u16(&mut self, addr: u32, val: u16) {
        self.impure = true;
        self.bus.write_u16(addr, val);
    }

    fn fetch_u8(&mut self, addr: u32) -> u8 {
        self.check(addr);
        self.bus.fetch_u8(addr)
    }

    fn fetch_op_u8(&mut self, addr: u32) -> u8 {
        self.check(addr);
        let op = self.bus.fetch_op_u8(addr);
        if matches!(op, 0xF2 | 0xF3 | 0x64 | 0x65) {
            self.impure = true;
        }
        op
    }

    fn fetch_u16(&mut self, addr: u32) -> u16 {
        self.check(addr);
        self.check((addr + 1) & 0xF_FFFF);
        self.bus.fetch_u16(addr)
    }

    fn read_port(&mut self, port: u8) -> u8 {
        self.impure = true;
        self.bus.read_port(port)
    }

    fn write_port(&mut self, port: u8, val: u8) {
        self.impure = true;
        self.bus.write_port(port, val);
    }

    fn in_u8(&mut self, port: u16) -> u8 {
        self.impure = true;
        self.bus.in_u8(port)
    }

    fn out_u8(&mut self, port: u16, val: u8) {
        self.impure = true;
        self.bus.out_u8(port, val);
    }

    fn in_u16(&mut self, port: u16) -> u16 {
        self.impure = true;
        self.bus.in_u16(port)
    }

    fn out_u16(&mut self, port: u16, val: u16) {
        self.impure = true;
        self.bus.out_u16(port, val);
    }

    fn poll_irq(&mut self) -> Option<u8> {
        self.bus.poll_irq()
    }

    fn ack_irq(&mut self, vec: u8) {
        self.impure = true;
        self.bus.ack_irq(vec);
    }

    fn poll_nmi(&mut self) -> bool {
        self.bus.poll_nmi()
    }

    fn ack_nmi(&mut self) {
        self.impure = true;
        self.bus.ack_nmi();
    }

    fn take_dma_cycles(&mut self) -> u32 {
        let n = self.bus.take_dma_cycles();
        if n != 0 {
            self.impure = true;
        }
        n
    }

    fn bus_hold(&mut self) -> bool {
        let hold = self.bus.bus_hold();
        if hold {
            self.impure = true;
        }
        hold
    }

    fn fpo(&mut self, group: u8, op: u8, ea: Option<u32>) {
        self.impure = true;
        self.bus.fpo(group, op, ea);
    }

    fn step_8080(&mut self, cpu: &mut V30) -> Option<u32> {
        self.impure = true;
        self.bus.step_8080(cpu)
    }

    fn should_prefetch_on_out(&self, port: u16, is_word: bool, exec_phys: u32) -> bool {
        self.bus.should_prefetch_on_out(port, is_word, exec_phys)
    }

    fn try_rep_stos(&mut self, dst_phys: u32, val: u16, word: bool, count: usize) -> bool {
        self.impure = true;
        self.bus.try_rep_stos(dst_phys, val, word, count)
    }

    fn try_rep_movs(&mut self, src_phys: u32, dst_phys: u32, word: bool, count: usize) -> bool {
        self.impure = true;
        self.bus.try_rep_movs(src_phys, dst_phys, word, count)
    }

    fn read_is_pure(&self, addr: u32) -> bool {
        self.bus.read_is_pure(addr)
    }
}

impl V30 {
    /// Whether the step that began at `from` (in this code segment) jumped back to a loop that is
    /// to be looked at.
    #[inline(always)]
    pub(crate) fn jumped_back(&mut self, from: u16) -> bool {
        from.wrapping_sub(self.ip) < MAX_BACK
            && self.spin.wanted((u32::from(self.sreg[crate::seg::CS]) << 16) | u32::from(self.ip))
    }

    /// After a jump back to `CS:IP` with `left` cycles left in the run: watches the loop from here
    /// and, if it is a wait, passes its whole iterations that fit. Returns the cycles run.
    #[cold]
    #[inline(never)]
    pub(crate) fn spin<B: Bus>(&mut self, bus: &mut B, mode: RunMode, left: u32) -> u32 {
        let cs = self.sreg[crate::seg::CS];
        let head = (u32::from(cs) << 16) | u32::from(self.ip);
        if self.halted
            || self.rep_op != 0
            || self.irq_inhibit
            || self.prefetch_len != 0
            || !bus.read_is_pure(Self::phys(cs, self.ip))
        {
            return 0;
        }
        let mut before = self.clone();
        let mut watch = Watch { bus, impure: false };
        let mut spent = 0u32;
        let mut steps = 0u32;
        // `Some(true)`: a wait; `Some(false)`: not one; `None`: cut short by an interrupt or the end
        // of the run, so it is looked at again next time.
        let wait = loop {
            let enabled = self.has_flag(crate::flag::IF);
            let ran = match mode {
                RunMode::Nec => self.step_inner(&mut watch, 0, left - spent),
                RunMode::V25 => {
                    let ran = self.step_inner(&mut watch, 0, u32::MAX);
                    self.v25_tick_timers(ran);
                    ran
                }
                RunMode::Plain => self.step_inner(&mut watch, 0, u32::MAX),
            };
            self.cycles = self.cycles.wrapping_add(u64::from(ran));
            spent = spent.saturating_add(ran);
            steps += 1;
            if spent >= left || (enabled && !self.has_flag(crate::flag::IF)) {
                break None;
            }
            if watch.impure || self.halted || steps == MAX_STEPS {
                break Some(false);
            }
            if self.ip == (head as u16) && self.sreg[crate::seg::CS] == cs {
                before.cycles = self.cycles;
                before.v25.timer_accum = self.v25.timer_accum;
                // Set to 0 at the start of each instruction before it is read.
                before.fetched = self.fetched;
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
        let period = spent;
        let mut room = left - spent;
        if mode == RunMode::V25 && !self.v25.stopped && self.v25.timers_active {
            // Stay short of the next timer event, where the timers change and may interrupt.
            room = room.min(self.v25.next_timer_event - self.v25.timer_accum - 1);
        }
        let skip = room / period * period;
        if skip != 0 {
            self.cycles = self.cycles.wrapping_add(u64::from(skip));
            if mode == RunMode::V25 {
                self.v25_tick_timers(skip);
            }
        }
        spent + skip
    }
}

#[cfg(test)]
mod tests {
    use crate::{Bus, Model, V30, flag};

    /// 1 MiB of RAM; `pure` says whether its reads may be declared pure.
    struct Ram {
        mem: Vec<u8>,
        pure: bool,
        reads: u64,
        irq: Option<u8>,
    }

    impl Ram {
        fn new(pure: bool) -> Self {
            Self { mem: vec![0; 1 << 20], pure, reads: 0, irq: None }
        }

        fn load(&mut self, addr: u32, bytes: &[u8]) {
            let a = addr as usize;
            self.mem[a..a + bytes.len()].copy_from_slice(bytes);
        }
    }

    impl Bus for Ram {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.reads += 1;
            self.mem[addr as usize]
        }

        fn write_u8(&mut self, addr: u32, val: u8) {
            self.mem[addr as usize] = val;
        }

        fn poll_irq(&mut self) -> Option<u8> {
            self.irq
        }

        fn ack_irq(&mut self, _vec: u8) {
            self.irq = None;
        }

        fn read_is_pure(&self, _addr: u32) -> bool {
            self.pure
        }
    }

    /// Two machines, one that may pass waits and one that steps every instruction.
    fn pair(model: Model, code: &[u8]) -> [(V30, Ram); 2] {
        [true, false].map(|pure| {
            let mut cpu = V30::with_model(model);
            cpu.sreg = [0, 0, 0, 0];
            cpu.ip = 0x0100;
            cpu.gpr[4] = 0x1000;
            let mut ram = Ram::new(pure);
            ram.load(0x0100, code);
            (cpu, ram)
        })
    }

    fn run_both(m: &mut [(V30, Ram); 2], budget: u32) {
        for (cpu, ram) in m.iter_mut() {
            cpu.run(ram, budget);
            // A V25/V35 never clears it, and nothing reads it there.
            cpu.fetched = 0;
        }
        assert_eq!(m[0].0, m[1].0);
        assert_eq!(m[0].0.cycles(), m[1].0.cycles());
    }

    /// `CMP BYTE [0200h], 0 / JE $-7 / MOV AL, 55h / HLT`.
    const POLL: [u8; 10] = [0x80, 0x3E, 0x00, 0x02, 0x00, 0x74, 0xF9, 0xB0, 0x55, 0xF4];

    #[test]
    fn poll_is_passed_and_left_when_memory_changes() {
        for model in [Model::V33, Model::V35, Model::V30mz] {
            let mut m = pair(model, &POLL);
            for _ in 0..5 {
                run_both(&mut m, 1000);
            }
            assert!(m[0].1.reads * 10 < m[1].1.reads, "{model:?} passed the loop");
            for (_, ram) in m.iter_mut() {
                ram.mem[0x200] = 1;
            }
            for _ in 0..3 {
                run_both(&mut m, 1000);
            }
            assert!(m[0].0.halted);
            assert_eq!(m[0].0.r8(0), 0x55);
        }
    }

    #[test]
    fn poll_is_left_when_an_interrupt_comes() {
        for model in [Model::V33, Model::V35] {
            let mut m = pair(model, &POLL);
            for (cpu, ram) in m.iter_mut() {
                cpu.set_flags(cpu.flags | flag::IF);
                // Vector 20h: INC BX / IRET.
                ram.load(0x80, &[0x00, 0x03, 0x00, 0x00]);
                ram.load(0x300, &[0x43, 0xCF]);
            }
            run_both(&mut m, 997);
            for (_, ram) in m.iter_mut() {
                ram.irq = Some(0x20);
            }
            run_both(&mut m, 13);
            run_both(&mut m, 1000);
            assert_eq!(m[0].0.gpr[3], 1, "{model:?} took the interrupt once");
        }
    }

    #[test]
    fn wait_with_an_inner_loop_is_passed() {
        // INC AL / AND AL, 3 / JNZ $-4 / CMP BYTE [0200h], 0 / JE $-11 / HLT: the inner loop
        // comes back to the same start four times before the state repeats.
        let code =
            [0xFE, 0xC0, 0x24, 0x03, 0x75, 0xFA, 0x80, 0x3E, 0x00, 0x02, 0x00, 0x74, 0xF3, 0xF4];
        let mut m = pair(Model::V35, &code);
        for _ in 0..8 {
            run_both(&mut m, 999);
        }
        assert!(m[0].1.reads * 10 < m[1].1.reads, "the wait was passed");
        for (_, ram) in m.iter_mut() {
            ram.mem[0x200] = 1;
        }
        run_both(&mut m, 999);
        assert!(m[0].0.halted);
    }

    #[test]
    fn counted_loop_is_stepped() {
        // MOV CX, 1000 / DEC CX / JNZ $-3 / HLT.
        let code = [0xB9, 0xE8, 0x03, 0x49, 0x75, 0xFD, 0xF4];
        let mut m = pair(Model::V33, &code);
        for _ in 0..40 {
            run_both(&mut m, 500);
        }
        assert!(m[0].0.halted);
        assert_eq!(m[0].0.gpr[1], 0);
    }

    #[test]
    fn writing_loop_is_stepped() {
        // INC BYTE [0200h] / JMP $-6.
        let code = [0xFE, 0x06, 0x00, 0x02, 0xEB, 0xFA];
        let mut m = pair(Model::V35, &code);
        for _ in 0..10 {
            run_both(&mut m, 777);
        }
        assert_eq!(m[0].1.mem[0x200], m[1].1.mem[0x200]);
        assert_ne!(m[0].1.mem[0x200], 0);
    }

    #[test]
    fn v35_timer_interrupt_comes_at_the_same_cycle() {
        // DS = FFF0h (the SFRs at FFF00h): TM0 = MD0 = 100h, TMIC0 unmasked, TMC0 started;
        // STI; JMP $. Timer 0's handler (vector 28): INC BX / FINT / IRET.
        let code = [
            0xB8, 0xF0, 0xFF, // MOV AX, FFF0h
            0x8E, 0xD8, // MOV DS, AX
            0xC7, 0x06, 0x80, 0x00, 0x00, 0x01, // MOV WORD [80h], 100h
            0xC7, 0x06, 0x82, 0x00, 0x00, 0x01, // MOV WORD [82h], 100h
            0xC6, 0x06, 0x9C, 0x00, 0x07, // MOV BYTE [9Ch], 07h
            0xC6, 0x06, 0x90, 0x00, 0x80, // MOV BYTE [90h], 80h
            0xFB, // STI
            0xEB, 0xFE, // JMP $
        ];
        let mut m = pair(Model::V35, &code);
        for (_, ram) in m.iter_mut() {
            ram.load(28 * 4, &[0x00, 0x03, 0x00, 0x00]);
            ram.load(0x300, &[0x43, 0x0F, 0x92, 0xCF]);
        }
        for _ in 0..40 {
            run_both(&mut m, 1234);
        }
        assert!(m[0].0.gpr[3] > 10, "the timer interrupted {} times", m[0].0.gpr[3]);
        assert!(m[0].1.reads * 4 < m[1].1.reads, "the wait was passed between interrupts");
    }
}
