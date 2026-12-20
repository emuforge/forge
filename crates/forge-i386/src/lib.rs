//! Intel 386 CPU core, for any machine that has one.
//!
//! Written from Intel's *80386 Programmer's Reference Manual* (1986) and the *386 DX
//! Microprocessor* data sheet: the whole instruction set in its 16 and 32-bit forms, real mode,
//! and protected mode's segmentation, gates, privilege levels and exceptions, with the
//! manual's clock counts. `README.md` says what is left out.
//!
//! Instructions in memory that the board declares constant ([`Bus::code_is_constant`]) are
//! decoded once and kept. The arithmetic flags are kept as the values they follow from and
//! only worked out when something reads them.

#![forbid(unsafe_code)]

mod alu;
mod decode;
mod execute;
mod far;
mod spin;
mod state;
mod string;

#[cfg(test)]
mod tests;

use decode::Insn;

/// General register numbers, as the instruction encoding has them.
pub mod reg {
    /// `EAX`.
    pub const EAX: usize = 0;
    /// `ECX`.
    pub const ECX: usize = 1;
    /// `EDX`.
    pub const EDX: usize = 2;
    /// `EBX`.
    pub const EBX: usize = 3;
    /// `ESP`.
    pub const ESP: usize = 4;
    /// `EBP`.
    pub const EBP: usize = 5;
    /// `ESI`.
    pub const ESI: usize = 6;
    /// `EDI`.
    pub const EDI: usize = 7;
}

/// Segment register numbers, as the instruction encoding has them.
pub mod seg {
    /// `ES`.
    pub const ES: usize = 0;
    /// `CS`.
    pub const CS: usize = 1;
    /// `SS`.
    pub const SS: usize = 2;
    /// `DS`.
    pub const DS: usize = 3;
    /// `FS`.
    pub const FS: usize = 4;
    /// `GS`.
    pub const GS: usize = 5;
}

/// `EFLAGS` bits.
pub mod flag {
    /// Carry.
    pub const CF: u32 = 1 << 0;
    /// Parity of the result's low byte (set when even).
    pub const PF: u32 = 1 << 2;
    /// Carry out of bit 3.
    pub const AF: u32 = 1 << 4;
    /// Zero.
    pub const ZF: u32 = 1 << 6;
    /// Sign.
    pub const SF: u32 = 1 << 7;
    /// Single-step trap.
    pub const TF: u32 = 1 << 8;
    /// Interrupt enable.
    pub const IF: u32 = 1 << 9;
    /// String direction.
    pub const DF: u32 = 1 << 10;
    /// Overflow.
    pub const OF: u32 = 1 << 11;
    /// I/O privilege level (two bits).
    pub const IOPL: u32 = 3 << 12;
    /// Nested task.
    pub const NT: u32 = 1 << 14;
    /// Resume.
    pub const RF: u32 = 1 << 16;
    /// Virtual 8086 mode.
    pub const VM: u32 = 1 << 17;
}

/// What a board answers when the processor acknowledges a maskable interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acknowledge {
    /// The vector the interrupt controller puts on the bus.
    pub vector: u8,
    /// Whether `INTR` stays asserted after the acknowledge.
    pub still_asserted: bool,
}

/// The board's side of the processor: memory, I/O ports and interrupt acknowledge.
///
/// Addresses are physical and may be unaligned; words are little-endian. `at` is the cycle the
/// instruction ends at.
pub trait Bus {
    /// Reads a byte.
    fn read_u8(&mut self, addr: u32, at: u64) -> u8;

    /// Reads a word.
    #[inline(always)]
    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        let lo = self.read_u8(addr, at);
        u16::from_le_bytes([lo, self.read_u8(addr.wrapping_add(1), at)])
    }

    /// Reads a doubleword.
    #[inline(always)]
    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        let lo = self.read_u16(addr, at);
        u32::from(lo) | (u32::from(self.read_u16(addr.wrapping_add(2), at)) << 16)
    }

    /// Writes a byte.
    fn write_u8(&mut self, addr: u32, val: u8, at: u64);

    /// Writes a word.
    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        self.write_u8(addr, val as u8, at);
        self.write_u8(addr.wrapping_add(1), (val >> 8) as u8, at);
    }

    /// Writes a doubleword.
    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        self.write_u16(addr, val as u16, at);
        self.write_u16(addr.wrapping_add(2), (val >> 16) as u16, at);
    }

    /// Reads a byte of an instruction.
    #[inline(always)]
    fn fetch_u8(&mut self, addr: u32, at: u64) -> u8 {
        self.read_u8(addr, at)
    }

    /// True if the byte at `addr` can never change (ROM), so that an instruction there may be
    /// decoded once and kept. Asked of an instruction's first and last bytes. `false` by default.
    #[inline(always)]
    fn code_is_constant(&self, _addr: u32) -> bool {
        false
    }

    /// Reads `size` bytes (1, 2 or 4) from an I/O port. Nothing answers by default.
    fn port_read(&mut self, _port: u16, _size: u8, _at: u64) -> u32 {
        u32::MAX
    }

    /// Writes `size` bytes (1, 2 or 4) to an I/O port.
    fn port_write(&mut self, _port: u16, _size: u8, _val: u32, _at: u64) {}

    /// The processor takes the maskable interrupt asserted with [`Cpu::set_irq`].
    fn acknowledge_irq(&mut self, at: u64) -> Acknowledge;

    /// True if reading or fetching `addr` has no side effect and gives the same value until this
    /// CPU writes it or the run ends: ROM, and RAM that nothing else writes while this CPU
    /// runs. It lets [`Cpu::run`] pass wait loops at once (`src/spin.rs`); `false` (the default)
    /// keeps every instruction stepped.
    #[inline(always)]
    fn read_is_pure(&self, _addr: u32) -> bool {
        false
    }

    /// True if writing `addr` only stores the value (plain RAM). `false` by default.
    #[inline(always)]
    fn write_is_plain(&self, _addr: u32) -> bool {
        false
    }
}

/// So that the processor can run on `&mut dyn Bus` (the `dyn-bus` feature).
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read_u8(&mut self, addr: u32, at: u64) -> u8 {
        (**self).read_u8(addr, at)
    }

    #[inline(always)]
    fn read_u16(&mut self, addr: u32, at: u64) -> u16 {
        (**self).read_u16(addr, at)
    }

    #[inline(always)]
    fn read_u32(&mut self, addr: u32, at: u64) -> u32 {
        (**self).read_u32(addr, at)
    }

    #[inline(always)]
    fn write_u8(&mut self, addr: u32, val: u8, at: u64) {
        (**self).write_u8(addr, val, at);
    }

    #[inline(always)]
    fn write_u16(&mut self, addr: u32, val: u16, at: u64) {
        (**self).write_u16(addr, val, at);
    }

    #[inline(always)]
    fn write_u32(&mut self, addr: u32, val: u32, at: u64) {
        (**self).write_u32(addr, val, at);
    }

    #[inline(always)]
    fn fetch_u8(&mut self, addr: u32, at: u64) -> u8 {
        (**self).fetch_u8(addr, at)
    }

    #[inline(always)]
    fn code_is_constant(&self, addr: u32) -> bool {
        (**self).code_is_constant(addr)
    }

    fn port_read(&mut self, port: u16, size: u8, at: u64) -> u32 {
        (**self).port_read(port, size, at)
    }

    fn port_write(&mut self, port: u16, size: u8, val: u32, at: u64) {
        (**self).port_write(port, size, val, at);
    }

    fn acknowledge_irq(&mut self, at: u64) -> Acknowledge {
        (**self).acknowledge_irq(at)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u32) -> bool {
        (**self).read_is_pure(addr)
    }

    #[inline(always)]
    fn write_is_plain(&self, addr: u32) -> bool {
        (**self).write_is_plain(addr)
    }
}

/// An exception on its way to its handler: the vector in bits 0-7, bit 8 set with an error code,
/// and the error code in bits 16-31.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Fault(u32);

impl Fault {
    /// Divide error.
    const DE: Self = Self(0);
    /// `BOUND` range exceeded.
    const BR: Self = Self(5);
    /// Undefined opcode.
    const UD: Self = Self(6);
    /// No coprocessor.
    const NM: Self = Self(7);

    const fn with_code(vector: u32, code: u32) -> Self {
        Self(vector | 0x100 | ((code & 0xffff) << 16))
    }

    /// Invalid task state segment.
    const fn ts(code: u32) -> Self {
        Self::with_code(10, code)
    }

    /// Segment not present.
    const fn np(code: u32) -> Self {
        Self::with_code(11, code)
    }

    /// Stack fault.
    const fn ss(code: u32) -> Self {
        Self::with_code(12, code)
    }

    /// General protection.
    const fn gp(code: u32) -> Self {
        Self::with_code(13, code)
    }

    const fn vector(self) -> u8 {
        self.0 as u8
    }

    const fn code(self) -> Option<u32> {
        if self.0 & 0x100 != 0 { Some(self.0 >> 16) } else { None }
    }
}

/// A segment register with the descriptor it holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Segment {
    base: u32,
    limit: u32,
    /// Bytes from offset 0 that may be read: 0 when the segment needs the full check.
    readable: u64,
    /// Bytes from offset 0 that may be written: 0 when the segment needs the full check.
    writable: u64,
    selector: u16,
    /// The descriptor's access byte; 0 for a null selector.
    access: u8,
    /// The descriptor's D/B bit: 32-bit code or stack.
    big: bool,
}

impl Segment {
    fn set_lengths(&mut self) {
        let len = u64::from(self.limit) + 1;
        let usable = self.access & 0x90 == 0x90;
        let code = self.access & 8 != 0;
        let down = !code && self.access & 4 != 0;
        let bit1 = self.access & 2 != 0;
        self.readable = if usable && !down && (!code || bit1) { len } else { 0 };
        self.writable = if usable && !down && !code && bit1 { len } else { 0 };
    }

    /// The cold check behind [`Segment::readable`] and [`Segment::writable`]: expand-down data
    /// segments hold offsets above their limit.
    fn allows(&self, off: u32, len: u32, write: bool) -> bool {
        if self.access & 0x90 != 0x90 {
            return false;
        }
        let code = self.access & 8 != 0;
        let bit1 = self.access & 2 != 0;
        if (code && (write || !bit1)) || (write && !bit1) {
            return false;
        }
        let last = u64::from(off) + u64::from(len) - 1;
        if !code && self.access & 4 != 0 {
            let top = if self.big { 0xffff_ffff } else { 0xffff };
            off > self.limit && last <= top
        } else {
            last <= u64::from(self.limit)
        }
    }
}

/// A descriptor table register.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Table {
    base: u32,
    limit: u16,
}

/// The processor's state, without what is derived from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Core {
    /// The eight general registers; entry 8 is always 0 and stands for "no register" in an
    /// address. Sixteen entries so that a masked index needs no check.
    r: [u32; 16],
    eip: u32,
    /// The segment registers (two spare entries, for the same reason).
    s: [Segment; 8],
    /// `ZF` is set when this is 0.
    fz: u32,
    /// `SF` is bit 31.
    fs: u32,
    /// `PF` is the parity of the low byte.
    fp: u32,
    /// `CF` is bit 31; `OF` is bit 31 xor bit 30 (the carries out of and into the top bit).
    cv: u32,
    /// `AF` is bit 3.
    fa: u32,
    /// The other `EFLAGS` bits.
    sys: u32,
    cr0: u32,
    cr2: u32,
    cr3: u32,
    dr: [u32; 8],
    tr67: [u32; 2],
    gdt: Table,
    idt: Table,
    ldt: Segment,
    task: Segment,
    /// Current privilege level.
    cpl: u8,
    /// `INTR` as the board drives it.
    intr: bool,
    nmi: bool,
    /// An NMI handler runs, up to its `IRET`.
    in_nmi: bool,
    halted: bool,
    /// Stopped for good by a fault while a double fault was delivered, or by something
    /// that is not emulated.
    shutdown: bool,
    /// Interrupts wait one more instruction (`STI`, `MOV SS`, `POP SS`).
    shadow: bool,
    /// A repeated string instruction is under way, cut by the end of a run.
    in_rep: bool,
    /// 0xff after a taken branch: the next instruction's components count as clocks.
    taken: u8,
    /// The run loop has something to look at before the next instruction.
    attention: bool,
    cycles: u64,
}

/// Entries of the decoded instruction cache.
const CACHE: usize = 1 << 14;

#[derive(Clone, Copy)]
struct Entry {
    key: u64,
    insn: Insn,
}

/// An Intel 386.
#[derive(Clone)]
pub struct Cpu {
    core: Core,
    /// Decoded instructions from constant memory, by linear address: derived, never saved.
    cache: Box<[Entry; CACHE]>,
    spin: spin::SpinCache,
    idle_skip: bool,
}

impl std::fmt::Debug for Cpu {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.core.fmt(f)
    }
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// A processor after `RESET`.
    #[must_use]
    pub fn new() -> Self {
        let blank = Entry { key: u64::MAX, insn: Insn::default() };
        let cache: Box<[Entry]> = vec![blank; CACHE].into_boxed_slice();
        let Ok(cache) = cache.try_into() else { unreachable!("the cache has its own length") };
        Self { core: Core::reset(), cache, spin: spin::SpinCache::NONE, idle_skip: true }
    }

    /// Asserts `RESET`. The cycle count goes on, and so does the `INTR` level.
    pub fn reset(&mut self) {
        let (cycles, intr) = (self.core.cycles, self.core.intr);
        self.core = Core::reset();
        self.core.cycles = cycles;
        self.core.intr = intr;
    }

    /// Forgets the decoded instructions, for a board whose constant memory was replaced.
    pub fn forget_code(&mut self) {
        for e in self.cache.iter_mut() {
            e.key = u64::MAX;
        }
        self.spin = spin::SpinCache::NONE;
    }

    /// Whether wait loops are passed at once (the default) or every instruction is run. Both give
    /// the same state at the end of every run.
    pub fn set_idle_skip(&mut self, on: bool) {
        self.idle_skip = on;
    }

    /// Drives the maskable interrupt line, between runs.
    pub fn set_irq(&mut self, asserted: bool) {
        self.core.intr = asserted;
        self.core.look();
    }

    /// Whether the maskable interrupt line is asserted.
    #[must_use]
    pub fn irq(&self) -> bool {
        self.core.intr
    }

    /// Latches a non-maskable interrupt.
    pub fn nmi(&mut self) {
        self.core.nmi = true;
        self.core.look();
    }

    /// Cycles run since power on.
    #[must_use]
    pub fn cycles(&self) -> u64 {
        self.core.cycles
    }

    /// Sets the cycle count.
    pub fn set_cycles(&mut self, cycles: u64) {
        self.core.cycles = cycles;
    }

    /// The instruction pointer, an offset into the code segment.
    #[must_use]
    pub fn eip(&self) -> u32 {
        self.core.eip
    }

    /// The linear address of the next instruction.
    #[must_use]
    pub fn linear_ip(&self) -> u32 {
        self.core.s[seg::CS].base.wrapping_add(self.core.eip)
    }

    /// A general register ([`reg`]).
    #[must_use]
    pub fn reg(&self, n: usize) -> u32 {
        self.core.r[n & 7]
    }

    /// Sets a general register ([`reg`]).
    pub fn set_reg(&mut self, n: usize, val: u32) {
        self.core.r[n & 7] = val;
    }

    /// A segment register's selector ([`seg`]).
    #[must_use]
    pub fn selector(&self, n: usize) -> u16 {
        self.core.s[n & 7].selector
    }

    /// `EFLAGS`.
    #[must_use]
    pub fn eflags(&self) -> u32 {
        self.core.eflags()
    }

    /// `CR0`.
    #[must_use]
    pub fn cr0(&self) -> u32 {
        self.core.cr0
    }

    /// Whether the processor waits in `HLT`.
    #[must_use]
    pub fn halted(&self) -> bool {
        self.core.halted
    }

    /// Whether the processor has shut down, which only a reset ends.
    #[must_use]
    pub fn shut_down(&self) -> bool {
        self.core.shutdown
    }

    /// Runs until the cycle count reaches `until`, an instruction at a time.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until);
    }

    /// Runs one instruction, or takes one interrupt.
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        let until = self.core.cycles + 1;
        if self.core.attention {
            self.attend(bus, until);
        } else {
            self.one(bus, until);
        }
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        while self.core.cycles < until {
            if self.core.attention {
                self.attend(bus, until);
                continue;
            }
            let from = self.core.eip;
            self.one(bus, until);
            if self.core.taken != 0 && self.idle_skip && self.spin.back(from, self.core.eip) {
                self.pass(bus, until);
            }
        }
    }

    /// Runs the instruction at `EIP`.
    #[inline(always)]
    fn one<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let code = &self.core.s[seg::CS];
        let linear = code.base.wrapping_add(self.core.eip);
        let key = u64::from(linear) | (u64::from(code.big) << 32);
        let entry = &self.cache[linear as usize & (CACHE - 1)];
        let insn = if entry.key == key {
            entry.insn
        } else {
            match self.core.decode(bus) {
                Ok(insn) => {
                    let last = linear.wrapping_add(u32::from(insn.len) - 1);
                    if bus.code_is_constant(linear) && bus.code_is_constant(last) {
                        self.cache[linear as usize & (CACHE - 1)] = Entry { key, insn };
                    }
                    insn
                }
                Err(fault) => {
                    self.core.raise(bus, fault);
                    return;
                }
            }
        };
        self.core.begin(&insn);
        if let Err(fault) = self.core.execute(bus, &insn, until) {
            self.core.eip = self.core.eip_before(&insn);
            self.core.raise(bus, fault);
        }
    }

    /// What the run loop does when an interrupt, a halt or the trap flag wants a look.
    #[cold]
    #[inline(never)]
    fn attend<B: Bus>(&mut self, bus: &mut B, until: u64) {
        if self.core.shutdown {
            self.core.cycles = self.core.cycles.max(until);
            return;
        }
        if self.core.shadow {
            self.core.shadow = false;
        } else if self.core.nmi && !self.core.in_nmi {
            self.core.nmi = false;
            self.core.in_nmi = true;
            self.core.halted = false;
            self.core.hardware_interrupt(bus, 2);
            return;
        } else if self.core.intr && self.core.sys & flag::IF != 0 {
            let ack = bus.acknowledge_irq(self.core.cycles);
            self.core.intr = ack.still_asserted;
            self.core.halted = false;
            self.core.hardware_interrupt(bus, ack.vector);
            return;
        }
        if self.core.halted {
            self.core.cycles = self.core.cycles.max(until);
            return;
        }
        let trap = self.core.sys & flag::TF != 0;
        self.core.look();
        self.one(bus, until);
        if trap && !self.core.shutdown {
            self.core.dr[6] |= 1 << 14;
            self.core.hardware_interrupt(bus, 1);
        }
    }
}

impl Core {
    fn reset() -> Self {
        // The data sheet's state after RESET: CS's hidden base puts the first fetch at
        // FFFFFFF0h, and the other segments are 64 KiB at 0.
        let mut plain = Segment { limit: 0xffff, access: 0x93, ..Segment::default() };
        plain.set_lengths();
        let code = Segment { base: 0xffff_0000, selector: 0xf000, ..plain };
        let mut s = [plain; 8];
        s[seg::CS] = code;
        let mut r = [0; 16];
        // DH identifies the 386, DL its stepping (D1, as on later 386DX parts).
        r[reg::EDX] = 0x0308;
        let system = |access| Segment { limit: 0xffff, access, ..Segment::default() };
        let mut core = Self {
            r,
            eip: 0xfff0,
            s,
            fz: 1,
            fs: 0,
            fp: 1,
            cv: 0,
            fa: 0,
            sys: 0,
            cr0: 0,
            cr2: 0,
            cr3: 0,
            dr: [0; 8],
            tr67: [0; 2],
            gdt: Table { base: 0, limit: 0xffff },
            idt: Table { base: 0, limit: 0x3ff },
            ldt: system(0x82),
            task: system(0x8b),
            cpl: 0,
            intr: false,
            nmi: false,
            in_nmi: false,
            halted: false,
            shutdown: false,
            shadow: false,
            in_rep: false,
            taken: 0,
            attention: false,
            cycles: 0,
        };
        core.set_eflags(0);
        core
    }

    /// Works out whether the run loop has to look before the next instruction.
    fn look(&mut self) {
        self.attention = self.halted
            || self.shutdown
            || self.shadow
            || (self.nmi && !self.in_nmi)
            || (self.intr && self.sys & flag::IF != 0)
            || self.sys & flag::TF != 0;
    }

    /// Protected mode is on.
    #[inline(always)]
    fn protected(&self) -> bool {
        self.cr0 & 1 != 0
    }

    /// Moves `EIP` past `i` and counts its clocks, with the components of an instruction that was
    /// branched to.
    #[inline(always)]
    fn begin(&mut self, i: &Insn) {
        self.eip = self.eip.wrapping_add(u32::from(i.len));
        self.cycles += u64::from(i.clocks) + u64::from(i.parts & self.taken);
        self.taken = 0;
    }

    #[inline(always)]
    fn eip_before(&self, i: &Insn) -> u32 {
        self.eip.wrapping_sub(u32::from(i.len))
    }

    /// Reads register `n` in its `N` byte form.
    #[inline(always)]
    fn rd_reg<const N: usize>(&self, n: u8) -> u32 {
        match N {
            1 => (self.r[(n & 3) as usize] >> ((n & 4) << 1)) & 0xff,
            2 => self.r[(n & 15) as usize] & 0xffff,
            _ => self.r[(n & 15) as usize],
        }
    }

    /// Writes register `n` in its `N` byte form, which keeps the rest of the register.
    #[inline(always)]
    fn wr_reg<const N: usize>(&mut self, n: u8, val: u32) {
        match N {
            1 => {
                let shift = (n & 4) << 1;
                let r = &mut self.r[(n & 3) as usize];
                *r = (*r & !(0xff << shift)) | ((val & 0xff) << shift);
            }
            2 => {
                let r = &mut self.r[(n & 15) as usize];
                *r = (*r & 0xffff_0000) | (val & 0xffff);
            }
            _ => self.r[(n & 15) as usize] = val,
        }
    }

    /// The offset of `i`'s memory operand.
    #[inline(always)]
    fn offset(&self, i: &Insn) -> u32 {
        let off = self.r[(i.base & 15) as usize]
            .wrapping_add(self.r[(i.index & 15) as usize] << (i.scale & 3))
            .wrapping_add(i.disp);
        if i.wide_addr { off } else { off & 0xffff }
    }

    /// The linear address of `len` bytes at `off`, when [`Segment::readable`] or
    /// [`Segment::writable`] did not settle it.
    #[cold]
    #[inline(never)]
    fn checked(&self, seg: u8, off: u32, len: u32, write: bool) -> Result<u32, Fault> {
        let s = &self.s[(seg & 7) as usize];
        if s.allows(off, len, write) {
            Ok(s.base.wrapping_add(off))
        } else if usize::from(seg) == seg::SS {
            Err(Fault::ss(0))
        } else {
            Err(Fault::gp(0))
        }
    }

    /// Reads `N` bytes at `seg:off`.
    #[inline(always)]
    fn rd<const N: usize, B: Bus>(&self, bus: &mut B, seg: u8, off: u32) -> Result<u32, Fault> {
        let s = &self.s[(seg & 7) as usize];
        let at = if u64::from(off) + N as u64 <= s.readable {
            s.base.wrapping_add(off)
        } else {
            self.checked(seg, off, N as u32, false)?
        };
        Ok(match N {
            1 => u32::from(bus.read_u8(at, self.cycles)),
            2 => u32::from(bus.read_u16(at, self.cycles)),
            _ => bus.read_u32(at, self.cycles),
        })
    }

    /// The linear address of `N` bytes at `seg:off` that are about to be written.
    #[inline(always)]
    fn place<const N: usize>(&self, seg: u8, off: u32) -> Result<u32, Fault> {
        let s = &self.s[(seg & 7) as usize];
        if u64::from(off) + N as u64 <= s.writable {
            Ok(s.base.wrapping_add(off))
        } else {
            self.checked(seg, off, N as u32, true)
        }
    }

    #[inline(always)]
    fn store<const N: usize, B: Bus>(&self, bus: &mut B, at: u32, val: u32) {
        match N {
            1 => bus.write_u8(at, val as u8, self.cycles),
            2 => bus.write_u16(at, val as u16, self.cycles),
            _ => bus.write_u32(at, val, self.cycles),
        }
    }

    /// Writes `N` bytes at `seg:off`.
    #[inline(always)]
    fn wr<const N: usize, B: Bus>(
        &self,
        bus: &mut B,
        seg: u8,
        off: u32,
        val: u32,
    ) -> Result<(), Fault> {
        let at = self.place::<N>(seg, off)?;
        self.store::<N, B>(bus, at, val);
        Ok(())
    }

    /// `ESP` or `SP` moved by `by`, as the stack segment's size says.
    #[inline(always)]
    fn sp_by(&self, by: u32) -> u32 {
        let sp = self.r[reg::ESP];
        if self.s[seg::SS].big {
            sp.wrapping_add(by)
        } else {
            (sp & 0xffff_0000) | (sp.wrapping_add(by) & 0xffff)
        }
    }

    /// The stack offset a stack pointer value names.
    #[inline(always)]
    fn stack_off(&self, sp: u32) -> u32 {
        if self.s[seg::SS].big { sp } else { sp & 0xffff }
    }

    #[inline(always)]
    fn push<const N: usize, B: Bus>(&mut self, bus: &mut B, val: u32) -> Result<(), Fault> {
        let sp = self.sp_by((N as u32).wrapping_neg());
        self.wr::<N, B>(bus, seg::SS as u8, self.stack_off(sp), val)?;
        self.r[reg::ESP] = sp;
        Ok(())
    }

    /// The `N` bytes `depth` bytes above the top of the stack.
    #[inline(always)]
    fn peek<const N: usize, B: Bus>(&self, bus: &mut B, depth: u32) -> Result<u32, Fault> {
        let sp = self.sp_by(depth);
        self.rd::<N, B>(bus, seg::SS as u8, self.stack_off(sp))
    }

    #[inline(always)]
    fn pop<const N: usize, B: Bus>(&mut self, bus: &mut B) -> Result<u32, Fault> {
        let val = self.peek::<N, B>(bus, 0)?;
        self.r[reg::ESP] = self.sp_by(N as u32);
        Ok(val)
    }

    /// Goes to `eip` in the same code segment: a taken branch.
    #[inline(always)]
    fn branch(&mut self, eip: u32) -> Result<(), Fault> {
        if eip > self.s[seg::CS].limit {
            return Err(Fault::gp(0));
        }
        self.eip = eip;
        self.taken = 0xff;
        Ok(())
    }
}
