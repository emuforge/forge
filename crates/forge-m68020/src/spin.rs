//! Wait loops: a short loop that only reads memory the board declares pure and comes back to
//! its start with the processor as it found it is passed many iterations at once.
//!
//! The processor is a function of its state, what it reads and its interrupt level. When a
//! branch goes back a short way, the loop from its target is run for real on a bus that watches
//! it ([`Watch`]): every address it reads or fetches must be one for which
//! [`Bus::read_is_pure`] holds, and every write must store, at an address for which
//! [`Bus::write_is_plain`] holds, the value already there (a watchdog kick into RAM, a stack
//! push of the same return address). It must take no interrupt and no other exception. If it
//! comes back to its start with every register as it was, but for the cycle count and the
//! cached time of the next interrupt check, the next iteration does the same, and so does every
//! one after it until something outside changes, which a board that declares a range pure
//! promises cannot happen before the end of the run or the next interrupt check. Whole
//! iterations are counted as cycles up to that point; the rest is stepped. An inner loop that
//! comes back to the same start several times before the state repeats is one iteration.

use crate::{Bus, Cpu};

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

/// The most data reads of a watched iteration.
const MAX_READS: usize = 16;

/// A counter in RAM that a wait loop steps: one `ADDQ`, `SUBQ`, `ADDI` or `SUBI` to memory, which
/// one `CMPI` of its size may also read.
#[derive(Clone, Copy)]
struct Counter {
    addr: u32,
    /// Bytes: 1, 2 or 4.
    len: u32,
    /// Its value before and after the watched iteration's write.
    old: u32,
    new: u32,
    /// The instruction that wrote it (0 until the step ends).
    ir: u16,
}

/// The bus of an iteration that is watched: every access goes to the board's bus as usual,
/// and anything that could make the next iteration differ is noted.
struct Watch<'a> {
    bus: &'a mut dyn Bus,
    impure: bool,
    interrupted: bool,
    /// Data reads `(address, bytes)`, to show that only the counter's own instruction reads it.
    reads: [(u32, u32); MAX_READS],
    /// The opcode and address of the instruction that made each read.
    readers: [(u16, u32); MAX_READS],
    n_reads: usize,
    counter: Option<Counter>,
}

impl Watch<'_> {
    #[inline]
    fn check(&mut self, addr: u32, len: u32) {
        if !self.bus.read_is_pure(addr) || !self.bus.read_is_pure(addr.wrapping_add(len - 1)) {
            self.impure = true;
        }
    }

    #[inline]
    fn check_read(&mut self, addr: u32, len: u32) {
        self.check(addr, len);
        if self.n_reads == MAX_READS {
            self.impure = true;
            return;
        }
        self.reads[self.n_reads] = (addr, len);
        self.n_reads += 1;
    }

    /// A write is harmless when it stores, into plain memory, what is already there; one write
    /// of another value may be a counter ([`Counter`]).
    #[inline]
    fn check_write(&mut self, addr: u32, len: u32, val: u32, at: u64) {
        let last = addr.wrapping_add(len - 1);
        if !self.bus.write_is_plain(addr) || !self.bus.write_is_plain(last) {
            self.impure = true;
            return;
        }
        let old = match len {
            1 => u32::from(self.bus.read_u8(addr, at)),
            2 => u32::from(self.bus.read_u16(addr, at)),
            _ => self.bus.read_u32(addr, at),
        };
        if old == val {
            return;
        }
        if self.counter.is_some() {
            self.impure = true;
            return;
        }
        self.counter = Some(Counter { addr, len, old, new: val, ir: 0 });
    }
}

impl Bus for Watch<'_> {
    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.check_read(addr, 1);
        self.bus.read_u8(addr, at)
    }

    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.check_read(addr, 2);
        self.bus.read_u16(addr, at)
    }

    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        self.check_read(addr, 4);
        self.bus.read_u32(addr, at)
    }

    fn write_u8(&mut self, addr: u32, val: u8, at: u64) {
        self.check_write(addr, 1, u32::from(val), at);
        self.bus.write_u8(addr, val, at);
    }

    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        self.check_write(addr, 2, u32::from(val), at);
        self.bus.write_u16(addr, val, at);
    }

    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        self.check_write(addr, 4, val, at);
        self.bus.write_u32(addr, val, at);
    }

    fn fetch_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.check(addr, 1);
        self.bus.fetch_u8(addr, at)
    }

    fn fetch_u16(&mut self, addr: u32, at: u64) -> u16 {
        self.check(addr, 2);
        self.bus.fetch_u16(addr, at)
    }

    fn fetch_u32(&mut self, addr: u32, at: u64) -> u32 {
        self.check(addr, 4);
        self.bus.fetch_u32(addr, at)
    }

    fn read_space_u8(&mut self, fc: u8, addr: u32, at: u64) -> u8 {
        self.impure = true;
        self.bus.read_space_u8(fc, addr, at)
    }

    fn read_space_u16(&mut self, fc: u8, addr: u32, at: u64) -> u16 {
        self.impure = true;
        self.bus.read_space_u16(fc, addr, at)
    }

    fn read_space_u32(&mut self, fc: u8, addr: u32, at: u64) -> u32 {
        self.impure = true;
        self.bus.read_space_u32(fc, addr, at)
    }

    fn write_space_u8(&mut self, fc: u8, addr: u32, val: u8, at: u64) {
        self.impure = true;
        self.bus.write_space_u8(fc, addr, val, at);
    }

    fn write_space_u16(&mut self, fc: u8, addr: u32, val: u16, at: u64) {
        self.impure = true;
        self.bus.write_space_u16(fc, addr, val, at);
    }

    fn write_space_u32(&mut self, fc: u8, addr: u32, val: u32, at: u64) {
        self.impure = true;
        self.bus.write_space_u32(fc, addr, val, at);
    }

    fn ipl(&mut self, at: u64) -> u8 {
        self.bus.ipl(at)
    }

    fn next_interrupt(&mut self, at: u64) -> u64 {
        self.bus.next_interrupt(at)
    }

    fn acknowledge_irq(&mut self, level: u8, at: u64) -> Option<u8> {
        self.interrupted = true;
        self.bus.acknowledge_irq(level, at)
    }

    fn reset_peripherals(&mut self, at: u64) {
        self.impure = true;
        self.bus.reset_peripherals(at);
    }

    fn wait_cycles(&mut self, addr: u32, at: u64) -> u64 {
        self.bus.wait_cycles(addr, at)
    }

    fn write_may_affect_ipl(&self, addr: u32) -> bool {
        self.bus.write_may_affect_ipl(addr)
    }

    fn read_is_pure(&self, addr: u32) -> bool {
        self.bus.read_is_pure(addr)
    }

    fn write_is_plain(&self, addr: u32) -> bool {
        self.bus.write_is_plain(addr)
    }
}

impl Cpu {
    /// Whether the instruction that started at `from` branched back to a loop that is to be looked
    /// at.
    #[inline(always)]
    pub(crate) fn branched_back(&mut self, from: u32) -> bool {
        from.wrapping_sub(self.pc) < MAX_BACK && self.spin.wanted(self.pc)
    }

    /// After a branch back to `PC` in a run that ends at `until`: watches the loop from here and,
    /// if it is a wait, passes its whole iterations short of `until` and the next interrupt
    /// check.
    #[cold]
    #[inline(never)]
    pub(crate) fn spin<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let head = self.pc;
        if self.stopped || self.nmi_pending || self.sr & crate::SR_TRACE_MASK != 0 {
            return;
        }
        if !bus.read_is_pure(head) {
            return;
        }
        let mut before = self.clone();
        let start = self.cycles;
        let mut watch = Watch {
            bus,
            impure: false,
            interrupted: false,
            reads: [(0, 0); MAX_READS],
            readers: [(0, 0); MAX_READS],
            n_reads: 0,
            counter: None,
        };
        let mut steps = 0u32;
        // `Some(true)`: a wait; `Some(false)`: not one; `None`: cut short by an interrupt or the
        // end of the run, so it is looked at again next time.
        let wait = loop {
            let (pc, first) = (self.pc, watch.n_reads);
            self.step_inner(&mut watch, Some(until));
            steps += 1;
            for reader in &mut watch.readers[first..watch.n_reads] {
                *reader = (self.current_ir, pc);
            }
            if let Some(c) = &mut watch.counter
                && c.ir == 0
            {
                c.ir = self.current_ir;
            }
            if self.cycles >= until || watch.interrupted {
                break None;
            }
            if watch.impure || self.stopped || steps == MAX_STEPS {
                break Some(false);
            }
            if self.pc == head {
                before.cycles = self.cycles;
                before.next_irq_check = self.next_irq_check;
                if before == *self {
                    break Some(true);
                }
            }
        };
        if wait != Some(true) {
            if wait == Some(false) {
                self.spin.set_no(head);
            }
            return;
        }
        let period = self.cycles - start;
        let limit = until.min(self.next_irq_check);
        if limit <= self.cycles {
            return;
        }
        let mut skip = (limit - self.cycles) / period;
        if let Some(c) = watch.counter {
            let n = watch.n_reads;
            let compare = compared_with(&c, &watch.reads[..n], &watch.readers[..n], watch.bus);
            let Some((room, step)) = counter_room(&c, &watch.reads[..n], compare) else {
                self.spin.set_no(head);
                return;
            };
            skip = skip.min(room);
            if skip == 0 {
                return;
            }
            let val = c.new.wrapping_add(step.wrapping_mul(skip as u32));
            match c.len {
                1 => watch.bus.write_u8(c.addr, val as u8, self.cycles),
                2 => watch.bus.write_u16(c.addr, val as u16, self.cycles),
                _ => watch.bus.write_u32(c.addr, val, self.cycles),
            }
        }
        self.cycles += skip * period;
    }
}

/// The immediate of the one `CMPI` of the counter's size, to memory, that reads the counter
/// besides its own instruction, if there is one.
fn compared_with(
    c: &Counter,
    reads: &[(u32, u32)],
    readers: &[(u16, u32)],
    bus: &mut dyn Bus,
) -> Option<u32> {
    let size = (c.len / 2).min(2) as u16;
    let mut found = None;
    for (&read, &(op, pc)) in reads.iter().zip(readers) {
        let memory = matches!((op >> 3) & 7, 2 | 5 | 6 | 7);
        if read != (c.addr, c.len) || op == c.ir || op & 0xFF00 != 0x0C00 || !memory {
            continue;
        }
        if (op >> 6) & 3 != size || found.is_some() || !bus.read_is_pure(pc.wrapping_add(2)) {
            return None;
        }
        let at = pc.wrapping_add(2);
        found = Some(match c.len {
            1 => u32::from(bus.fetch_u16(at, 0) & 0xFF),
            2 => u32::from(bus.fetch_u16(at, 0)),
            _ => bus.fetch_u32(at, 0),
        });
    }
    found
}

/// For a counter that a wait loop steps: how many more iterations keep the flags its instruction
/// sets as they were in the watched one (no carry, overflow, sign change or zero), and the step.
/// With `compare`, the immediate of a `CMPI` that also reads it, they keep that comparison's flags
/// too: no value from before the watched write on comes to it or to it plus half the range.
/// `None` when it is not a counter: not one `ADDQ`, `SUBQ`, `ADDI` or `SUBI` of its size to
/// memory, or read by any other access.
fn counter_room(c: &Counter, reads: &[(u32, u32)], compare: Option<u32>) -> Option<(u64, u32)> {
    let size = match c.len {
        1 => 0,
        2 => 1,
        _ => 2,
    };
    let op = c.ir;
    let memory = matches!((op >> 3) & 7, 2 | 5 | 6 | 7);
    let quick = op & 0xF000 == 0x5000;
    let immediate = matches!(op & 0xFF00, 0x0400 | 0x0600);
    if !memory || !(quick || immediate) || (op >> 6) & 3 != size {
        return None;
    }
    let end = c.addr.wrapping_add(c.len);
    let overlapping = reads.iter().filter(|&&(a, l)| a < end && c.addr < a.wrapping_add(l));
    if overlapping.count() != 1 + usize::from(compare.is_some())
        || !reads.contains(&(c.addr, c.len))
    {
        return None;
    }
    let bits = 8 * c.len;
    let modulus = 1u64 << bits;
    let half = modulus / 2;
    let step = (u64::from(c.new) + modulus - u64::from(c.old)) % modulus;
    let (old, new) = (u64::from(c.old), u64::from(c.new));
    let lo = old & !(half - 1);
    let hi = lo + half - 1;
    if !(lo..=hi).contains(&new) {
        return None;
    }
    let mut room = if step < half {
        (hi - new) / step
    } else {
        let floor = lo.max(1);
        if new < floor {
            return None;
        }
        (new - floor) / (modulus - step)
    };
    if let Some(imm) = compare {
        for edge in [u64::from(imm), (u64::from(imm) + half) % modulus] {
            let left = if step < half {
                match old.cmp(&edge) {
                    std::cmp::Ordering::Less => ((edge - 1 - old) / step).saturating_sub(1),
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => u64::MAX,
                }
            } else {
                let down = modulus - step;
                match old.cmp(&edge) {
                    std::cmp::Ordering::Greater => ((old - edge - 1) / down).saturating_sub(1),
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Less => u64::MAX,
                }
            };
            room = room.min(left);
        }
    }
    Some((room, step as u32))
}

#[cfg(test)]
mod tests {
    use crate::{Bus, Cpu, Model};

    /// 64 KiB of RAM; `pure` says whether it may be declared pure and plain.
    struct Ram {
        mem: Vec<u8>,
        pure: bool,
        reads: u64,
        level: u8,
    }

    impl Bus for Ram {
        fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
            self.reads += 1;
            self.mem[addr as usize & 0xFFFF]
        }

        fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
            self.mem[addr as usize & 0xFFFF] = val;
        }

        fn ipl(&mut self, _at: u64) -> u8 {
            self.level
        }

        fn next_interrupt(&mut self, at: u64) -> u64 {
            if self.level != 0 { at } else { u64::MAX }
        }

        fn read_is_pure(&self, _addr: u32) -> bool {
            self.pure
        }

        fn write_is_plain(&self, _addr: u32) -> bool {
            self.pure
        }
    }

    fn pair(code: &[u16]) -> [(Cpu, Ram); 2] {
        [true, false].map(|pure| {
            let mut cpu = Cpu::new(Model::Mc68ec020);
            cpu.pc = 0x100;
            cpu.set_sr(0x2000);
            cpu.set_sp(0x8000);
            let mut ram = Ram { mem: vec![0; 0x1_0000], pure, reads: 0, level: 0 };
            for (i, w) in code.iter().enumerate() {
                ram.mem[0x100 + 2 * i..0x102 + 2 * i].copy_from_slice(&w.to_be_bytes());
            }
            (cpu, ram)
        })
    }

    fn run_both(m: &mut [(Cpu, Ram); 2], cycles: u64) {
        for (cpu, ram) in m.iter_mut() {
            let until = cpu.cycles() + cycles;
            cpu.run(ram, until);
        }
        assert_eq!(m[0].0, m[1].0);
        assert_eq!(m[0].0.cycles(), m[1].0.cycles());
    }

    /// `TST.B $500 / BEQ $100 / MOVEQ #1, D0 / BRA *`.
    const POLL: [u16; 6] = [0x4A39, 0x0000, 0x0500, 0x67F8, 0x7001, 0x60FE];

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
        assert_eq!(m[0].0.d[0], 1);
    }

    #[test]
    fn poll_is_left_when_an_interrupt_comes() {
        let mut m = pair(&POLL);
        for (_, ram) in m.iter_mut() {
            // Autovector 25 (level 1) at 64h: ADDQ.L #1, D1 / BRA *.
            ram.mem[0x64..0x68].copy_from_slice(&0x300u32.to_be_bytes());
            ram.mem[0x300..0x304].copy_from_slice(&[0x52, 0x81, 0x60, 0xFE]);
        }
        run_both(&mut m, 997);
        for (_, ram) in m.iter_mut() {
            ram.level = 1;
        }
        m[0].0.invalidate_irq_cache();
        m[1].0.invalidate_irq_cache();
        run_both(&mut m, 500);
        assert_eq!(m[0].0.d[1], 1);
    }

    #[test]
    fn loop_storing_the_same_value_is_passed() {
        // MOVE.B #$FF, $600 / TST.B $500 / BEQ $100 / MOVEQ #1, D0 / BRA *.
        let code = [0x13FC, 0x00FF, 0x0000, 0x0600, 0x4A39, 0x0000, 0x0500, 0x67F0, 0x7001, 0x60FE];
        let mut m = pair(&code);
        for _ in 0..5 {
            run_both(&mut m, 1003);
        }
        assert!(m[0].1.reads * 5 < m[1].1.reads, "the wait was passed");
        assert_eq!(m[0].1.mem[0x600], 0xFF);
    }

    #[test]
    fn idle_counter_is_stepped_with_the_wait() {
        // ADDQ.L #1, $600 / TST.W $500 / BEQ $100 / MOVEQ #1, D0 / BRA *.
        let code = [0x52B9, 0x0000, 0x0600, 0x4A79, 0x0000, 0x0500, 0x67F2, 0x7001, 0x60FE];
        let mut m = pair(&code);
        for (_, ram) in m.iter_mut() {
            // Near the sign boundary, so that the step is cut short there once.
            ram.mem[0x600..0x604].copy_from_slice(&0x7FFF_FF00u32.to_be_bytes());
        }
        for _ in 0..20 {
            run_both(&mut m, 1001);
            assert_eq!(m[0].1.mem[0x600..0x604], m[1].1.mem[0x600..0x604]);
        }
        assert!(m[0].1.reads * 5 < m[1].1.reads, "the wait was passed");
        for (_, ram) in m.iter_mut() {
            ram.mem[0x501] = 1;
        }
        run_both(&mut m, 1001);
        assert_eq!(m[0].1.mem[0x600..0x604], m[1].1.mem[0x600..0x604]);
        assert_eq!(m[0].0.d[0], 1);
    }

    #[test]
    fn counter_read_elsewhere_is_stepped() {
        // ADDQ.W #1, $600 / CMPI.W #$100, $600 / BNE $100 / MOVEQ #1, D0 / BRA *.
        let code = [0x5279, 0x0000, 0x0600, 0x0C79, 0x0100, 0x0000, 0x0600, 0x66F0, 0x7001, 0x60FE];
        let mut m = pair(&code);
        for _ in 0..30 {
            run_both(&mut m, 1000);
        }
        assert_eq!(m[0].1.mem[0x600..0x602], [0x01, 0x00]);
        assert_eq!(m[0].0.d[0], 1);
    }

    #[test]
    fn counter_that_ends_the_loop_at_zero_is_exact() {
        // SUBQ.B #1, $600 / BNE $100 / MOVEQ #1, D0 / BRA *, from 200.
        let mut m = pair(&[0x5339, 0x0000, 0x0600, 0x66F8, 0x7001, 0x60FE]);
        for (_, ram) in m.iter_mut() {
            ram.mem[0x600] = 200;
        }
        for _ in 0..20 {
            run_both(&mut m, 500);
            assert_eq!(m[0].1.mem[0x600], m[1].1.mem[0x600]);
        }
        assert_eq!(m[0].1.mem[0x600], 0);
        assert_eq!(m[0].0.d[0], 1);
    }

    #[test]
    fn counter_compared_with_a_limit_is_passed_and_stops_at_it() {
        // ADDQ.L #1, $600 / CMPI.L #$4000, $600 / BCS $100 / MOVEQ #1, D0 / BRA *.
        let code = [
            0x52B9, 0x0000, 0x0600, 0x0CB9, 0x0000, 0x4000, 0x0000, 0x0600, 0x65EE, 0x7001, 0x60FE,
        ];
        let mut m = pair(&code);
        for _ in 0..500 {
            run_both(&mut m, 1001);
            assert_eq!(m[0].1.mem[0x600..0x604], m[1].1.mem[0x600..0x604]);
        }
        assert!(m[0].1.reads * 5 < m[1].1.reads, "the wait was passed");
        assert_eq!(m[0].1.mem[0x600..0x604], 0x4000u32.to_be_bytes());
        assert_eq!(m[0].0.d[0], 1);
    }

    #[test]
    fn counter_compared_near_the_sign_edge_is_exact() {
        // ADDQ.W #1, $600 / CMPI.W #$7FF0, $600 / BLT $100 / MOVEQ #1, D0 / BRA *, from $7F00.
        let code = [0x5279, 0x0000, 0x0600, 0x0C79, 0x7FF0, 0x0000, 0x0600, 0x6DF0, 0x7001, 0x60FE];
        let mut m = pair(&code);
        for (_, ram) in m.iter_mut() {
            ram.mem[0x600..0x602].copy_from_slice(&0x7F00u16.to_be_bytes());
        }
        for _ in 0..30 {
            run_both(&mut m, 331);
            assert_eq!(m[0].1.mem[0x600..0x602], m[1].1.mem[0x600..0x602]);
        }
        assert_eq!(m[0].1.mem[0x600..0x602], 0x7FF0u16.to_be_bytes());
        assert_eq!(m[0].0.d[0], 1);
    }

    #[test]
    fn counted_loop_is_stepped() {
        // MOVE.W #1000, D0 / DBF D0, * / MOVEQ #1, D1 / BRA *.
        let mut m = pair(&[0x303C, 0x03E8, 0x51C8, 0xFFFE, 0x7201, 0x60FE]);
        for _ in 0..40 {
            run_both(&mut m, 500);
        }
        assert_eq!(m[0].0.d[1], 1);
    }
}
