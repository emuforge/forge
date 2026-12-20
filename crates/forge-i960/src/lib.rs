//! The Intel 80960KA, our own implementation from public documentation. It knows no machine.
//!
//! [`Cpu::run`] runs instructions up to a cycle; [`Cpu::step`] runs one, or enters an interrupt.
//! Its accesses go to a [`Bus`], 32 bits wide and little-endian.
//!
//! # What it rests on
//!
//! - The registers, the instruction formats and their opcodes, the addressing modes, the frames that
//!   calls and returns make, the initial memory image, the processor control block and the
//!   interrupt table are those of Intel's *i960 KA/KB Microprocessor Programmer's Reference Manual*.
//!   It was not at hand while this was written: it is what is known of it, checked as a closed box
//!   against MAME 0.289 running Namco's System FL (registers and cycles, instruction by instruction).
//! - No emulator's code was read.
//!
//! # Limits
//!
//! - No floating point (the KB's), no faults: an instruction that would fault does nothing more.
//! - The register cache is not kept: a call writes the caller's local registers to its frame at
//!   once, and a return reads them back.
//! - Of the interprocessor messages, those that post interrupts and store or reload the system's
//!   bases. The interrupt pins' vectors are the board's to set ([`Cpu::pin_vectors`]).
//! - A pin's interrupt waits in the interrupt table in memory until its priority is above the
//!   processor's.
//! - The cycles are those MAME 0.289 gives the instructions that System FL's games run.

mod execute;
mod state;

/// The processor's memory: 32 bits wide, little-endian.
pub trait Bus {
    /// A byte.
    fn read_u8(&mut self, addr: u32) -> u8;
    /// A little-endian half word.
    fn read_u16(&mut self, addr: u32) -> u16 {
        u16::from_le_bytes([self.read_u8(addr), self.read_u8(addr.wrapping_add(1))])
    }
    /// A little-endian word.
    fn read_u32(&mut self, addr: u32) -> u32 {
        u32::from(self.read_u16(addr)) | u32::from(self.read_u16(addr.wrapping_add(2))) << 16
    }
    /// Writes a byte.
    fn write_u8(&mut self, addr: u32, val: u8);
    /// Writes a half word.
    fn write_u16(&mut self, addr: u32, val: u16) {
        for (n, b) in (0..).zip(val.to_le_bytes()) {
            self.write_u8(addr.wrapping_add(n), b);
        }
    }
    /// Writes a word.
    fn write_u32(&mut self, addr: u32, val: u32) {
        self.write_u16(addr, val as u16);
        self.write_u16(addr.wrapping_add(2), (val >> 16) as u16);
    }
    /// An instruction word.
    fn fetch(&mut self, addr: u32) -> u32 {
        self.read_u32(addr)
    }
}

impl<B: Bus + ?Sized> Bus for &mut B {
    fn read_u8(&mut self, addr: u32) -> u8 {
        (**self).read_u8(addr)
    }
    fn read_u16(&mut self, addr: u32) -> u16 {
        (**self).read_u16(addr)
    }
    fn read_u32(&mut self, addr: u32) -> u32 {
        (**self).read_u32(addr)
    }
    fn write_u8(&mut self, addr: u32, val: u8) {
        (**self).write_u8(addr, val);
    }
    fn write_u16(&mut self, addr: u32, val: u16) {
        (**self).write_u16(addr, val);
    }
    fn write_u32(&mut self, addr: u32, val: u32) {
        (**self).write_u32(addr, val);
    }
    fn fetch(&mut self, addr: u32) -> u32 {
        (**self).fetch(addr)
    }
}

/// Bits of the process controls.
pub mod pc {
    /// Supervisor mode.
    pub const SUPERVISOR: u32 = 1 << 1;
    /// The processor is serving an interrupt.
    pub const INTERRUPTED: u32 = 1 << 13;
    /// The priority, 0 to 31.
    pub const PRIORITY_SHIFT: u32 = 16;
}

/// Where the interprocessor messages are written.
pub const IAC_ADDRESS: u32 = 0xFF00_0010;

/// The processor.
#[derive(Clone, Debug)]
pub struct Cpu {
    /// The local registers r0 to r15 (r0 the previous frame pointer, r1 the stack pointer, r2 the
    /// return address) and the globals g0 to g15 (g15 the frame pointer).
    pub regs: [u32; 32],
    /// The address of the next instruction.
    pub ip: u32,
    /// The arithmetic controls: the condition code in bits 0 to 2.
    pub ac: u32,
    /// The process controls ([`pc`]).
    pub pc: u32,
    /// The trace controls.
    pub tc: u32,
    /// The system address table and the processor control block.
    pub sat: u32,
    /// The processor control block.
    pub prcb: u32,
    /// The vectors of the four interrupt pins, a byte each, the first pin's lowest.
    pub pin_vectors: u32,
    /// The pins' levels, bit n for pin n, and those that rose since they were last looked at.
    pins: u8,
    edges: u8,
    /// An interrupt may be waiting: look at the pins and the table before the next instruction.
    check: bool,
    cycles: u64,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

/// The frame pointer, the stack pointer, the previous frame pointer and the return address.
const FP: usize = 31;
const SP: usize = 1;
const PFP: usize = 0;
const RIP: usize = 2;

impl Cpu {
    /// A processor before its reset.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            regs: [0; 32],
            ip: 0,
            ac: 0,
            pc: 0,
            tc: 0,
            sat: 0,
            prcb: 0,
            pin_vectors: 0,
            pins: 0,
            edges: 0,
            check: false,
            cycles: 0,
        }
    }

    /// Cycles run since power on.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Moves the cycle count, for a machine that changes the clock or skips time.
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// The reset: the initial memory image at address 0 gives the system address table, the
    /// processor control block and the first instruction; the interrupt stack is the first frame.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) {
        self.sat = bus.read_u32(0);
        self.prcb = bus.read_u32(4);
        self.ip = bus.read_u32(12);
        self.start(bus);
    }

    fn start<B: Bus>(&mut self, bus: &mut B) {
        let stack = bus.read_u32(self.prcb.wrapping_add(0x18));
        self.regs = [0; 32];
        self.regs[FP] = stack;
        self.regs[SP] = stack.wrapping_add(64);
        self.ac = 0;
        self.pc = 31 << pc::PRIORITY_SHIFT | pc::INTERRUPTED | pc::SUPERVISOR;
        self.tc = 0;
        self.check = true;
    }

    /// Sets interrupt pin `n` (0 to 3). A rising level posts the pin's vector.
    pub fn set_pin(&mut self, n: usize, level: bool) {
        let bit = 1 << n;
        if level && self.pins & bit == 0 {
            self.edges |= bit;
            self.check = true;
        }
        if level {
            self.pins |= bit;
        } else {
            self.pins &= !bit;
        }
    }

    /// The current priority.
    #[must_use]
    pub const fn priority(&self) -> u32 {
        self.pc >> pc::PRIORITY_SHIFT & 31
    }

    /// The interrupt table.
    fn table<B: Bus>(&self, bus: &mut B) -> u32 {
        bus.read_u32(self.prcb.wrapping_add(0x14))
    }

    /// Posts vector `vector` in the interrupt table, to be served when its priority is above the
    /// processor's.
    pub fn post<B: Bus>(&mut self, bus: &mut B, vector: u8) {
        let table = self.table(bus);
        let priority = u32::from(vector >> 3);
        let pending = bus.read_u32(table);
        bus.write_u32(table, pending | 1 << priority);
        let word = table.wrapping_add(4 + u32::from(vector >> 5) * 4);
        let bits = bus.read_u32(word);
        bus.write_u32(word, bits | 1 << (vector & 31));
        self.check = true;
    }

    /// Posts the pins that rose, and serves the highest pending interrupt if its priority is
    /// above the processor's. Returns the cycles taken.
    fn interrupts<B: Bus>(&mut self, bus: &mut B) -> u32 {
        self.check = false;
        let edges = std::mem::take(&mut self.edges);
        for n in 0..4 {
            if edges >> n & 1 != 0 {
                self.post(bus, (self.pin_vectors >> (n * 8)) as u8);
            }
        }
        let table = self.table(bus);
        let pending = bus.read_u32(table);
        if pending == 0 {
            return 0;
        }
        let priority = 31 - pending.leading_zeros();
        if priority != 31 && priority <= self.priority() {
            return 0;
        }
        let word = table.wrapping_add(4 + priority / 4 * 4);
        let bits = bus.read_u32(word);
        let shift = priority % 4 * 8;
        let byte = (bits >> shift) as u8;
        if byte == 0 {
            bus.write_u32(table, pending & !(1 << priority));
            self.check = true;
            return 0;
        }
        let low = 7 - byte.leading_zeros();
        let left = bits & !(1 << (shift + low));
        bus.write_u32(word, left);
        if (left >> shift) as u8 == 0 {
            bus.write_u32(table, pending & !(1 << priority));
        }
        self.enter(bus, (priority * 8 + low) as u8);
        // Another may wait at a lower priority.
        self.check = true;
        INTERRUPT_CYCLES
    }

    /// Enters the procedure of interrupt `vector`, on the interrupt stack unless one is served
    /// already. Its record, the process and arithmetic controls and the vector, lies just below
    /// the new frame.
    fn enter<B: Bus>(&mut self, bus: &mut B, vector: u8) {
        let table = self.table(bus);
        let handler =
            bus.read_u32(table.wrapping_add(0x24 + (u32::from(vector).wrapping_sub(8)) * 4));
        let base = if self.pc & pc::INTERRUPTED != 0 {
            self.regs[SP]
        } else {
            bus.read_u32(self.prcb.wrapping_add(0x18))
        };
        let frame = base.wrapping_add(16 + 63) & !63;
        bus.write_u32(frame.wrapping_sub(16), self.pc);
        bus.write_u32(frame.wrapping_sub(12), self.ac);
        bus.write_u32(frame.wrapping_sub(8), u32::from(vector));
        self.frame(bus, frame, handler & !3, 7);
        self.pc = self.pc & !(31 << pc::PRIORITY_SHIFT)
            | u32::from(vector >> 3) << pc::PRIORITY_SHIFT
            | pc::INTERRUPTED
            | pc::SUPERVISOR;
    }

    /// A new frame at `frame` for a procedure at `target`; `kind` is the return's.
    fn frame<B: Bus>(&mut self, bus: &mut B, frame: u32, target: u32, kind: u32) {
        self.regs[RIP] = self.ip;
        let old = self.regs[FP];
        for (n, &r) in (0..).zip(&self.regs[..16]) {
            bus.write_u32(old.wrapping_add(n * 4), r);
        }
        self.regs[PFP] = old & !15 | kind;
        self.regs[FP] = frame;
        self.regs[SP] = frame.wrapping_add(64);
        self.ip = target;
    }

    /// A local call: the new frame is at the stack pointer, rounded up to 64 bytes.
    fn call<B: Bus>(&mut self, bus: &mut B, target: u32) {
        let frame = self.regs[SP].wrapping_add(63) & !63;
        self.frame(bus, frame, target, 0);
    }

    /// A return, by the kind in the previous frame pointer's low bits.
    fn ret<B: Bus>(&mut self, bus: &mut B) {
        let pfp = self.regs[PFP];
        let fp = self.regs[FP];
        match pfp & 7 {
            7 | 1 => {
                let (pc, ac) =
                    (bus.read_u32(fp.wrapping_sub(16)), bus.read_u32(fp.wrapping_sub(12)));
                self.ac = ac;
                if self.pc & pc::SUPERVISOR != 0 {
                    self.pc = pc;
                }
                self.check = true;
            }
            2 | 3 if self.pc & pc::SUPERVISOR != 0 => {
                self.pc = self.pc & !pc::SUPERVISOR & !1 | (pfp & 1);
            }
            _ => {}
        }
        let back = pfp & !15;
        for n in 0..16u32 {
            self.regs[n as usize] = bus.read_u32(back.wrapping_add(n * 4));
        }
        self.regs[FP] = back;
        self.ip = self.regs[RIP];
    }

    /// The condition code.
    #[inline]
    const fn cc(&self) -> u32 {
        self.ac & 7
    }

    #[inline]
    fn set_cc(&mut self, cc: u32) {
        self.ac = self.ac & !7 | cc;
    }

    /// Runs one instruction, or enters an interrupt. Returns its cycles.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> u32 {
        if self.check {
            let taken = self.interrupts(bus);
            if taken != 0 {
                self.cycles += u64::from(taken);
                return taken;
            }
        }
        let c = self.execute(bus);
        self.cycles += u64::from(c);
        c
    }

    /// Runs until cycle `until`.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until);
    }

    #[inline(never)]
    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        while self.cycles < until {
            self.step(bus);
        }
    }
}

/// Cycles to enter an interrupt.
const INTERRUPT_CYCLES: u32 = 9;
