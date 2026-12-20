//! The Intel MCS-48 family (8048, 8049, 8035, 8039 and their kin), our own implementation, exact to
//! each machine cycle, and an assembler for it ([`asm`]).
//!
//! **What it rests on** is listed in the crate's `README.md`.
//!
//! # The contract with a machine
//!
//! - **Time** is counted in machine cycles since power on ([`Cpu::cycles`]): one is 15 periods of
//!   the crystal. An instruction takes one or two.
//! - **Every access names its cycle** (`at`). An access by the second cycle of an instruction (the
//!   data of `MOVX`, `IN`, `OUTL`, `INS`, `ANL` and `ORL` on a port) names the instruction's first
//!   cycle plus one, so a machine can catch its other chips up to it.
//! - **Program memory** is all the machine's: [`Bus::program`] gets the 12-bit address, and the
//!   machine decides whether it is the CPU's own ROM (below $400 on an 8048 with `/EA` high) or
//!   outside. The CPU never asks for an address above $FFF.
//! - **Interrupts:** `/INT` is a level, asked of [`Bus::int`] before each instruction while the
//!   external interrupt is enabled and no interrupt is being served. The timer's overflow is the
//!   CPU's own.
//! - **The counter** (`STRT CNT`) counts falls of `T1`: [`Bus::t1_falls`] says how many came in a
//!   span of cycles, so the line is not asked at each cycle.
//! - It allocates nothing, has no threads and no `unsafe`, and its state is plain data
//!   ([`forge_state::Stateful`]).
//!
//! ```
//! use forge_mcs48::{Bus, Cpu, Model};
//!
//! struct Machine {
//!     rom: Vec<u8>,
//! }
//!
//! impl Bus for Machine {
//!     fn program(&mut self, address: u16, _at: u64) -> u8 {
//!         self.rom[usize::from(address)]
//!     }
//! }
//!
//! let mut machine = Machine { rom: vec![0; 0x1000] };
//! machine.rom[..4].copy_from_slice(&[0x23, 0x42, 0x04, 0x02]); // MOV A,#$42, then JMP $002
//! let mut cpu = Cpu::new(Model::I8048);
//! cpu.run(&mut machine, 10);
//! assert_eq!((cpu.a, cpu.pc), (0x42, 2));
//! assert_eq!(cpu.cycles(), 10); // 2, then JMP 4 times.
//! ```
#![forbid(unsafe_code)]

pub mod asm;
mod state;

/// What the CPU is connected to. Every method gets the machine cycle of the access.
pub trait Bus {
    /// A byte of program memory: an opcode, an operand, or a byte that `MOVP` or `MOVP3` reads.
    fn program(&mut self, address: u16, at: u64) -> u8;
    /// A byte of program memory read as data: by `MOVP`, `MOVP3` and `JMPP`'s table. By default the
    /// same as [`Bus::program`]; a machine that watches what a program reads of another's (a
    /// console's own ROM) tells them apart here.
    fn program_data(&mut self, address: u16, at: u64) -> u8 {
        self.program(address, at)
    }
    /// `MOVX A,@Rr`: a read of external data memory, with `/RD` low.
    fn read_external(&mut self, _address: u8, _at: u64) -> u8 {
        0xFF
    }
    /// `MOVX @Rr,A`: a write of external data memory, with `/WR` low.
    fn write_external(&mut self, _address: u8, _value: u8, _at: u64) {}
    /// `IN A,P1` or `IN A,P2`: the pins of port 1 or 2. `latch` is what the CPU drives: a pin
    /// whose latch is 1 is pulled up weakly, and reads what a device drives (a quasi-bidirectional
    /// port), and a pin whose latch is 0 reads 0. The default reads the latch.
    fn input(&mut self, _port: u8, latch: u8, _at: u64) -> u8 {
        latch
    }
    /// A new value in port 1 or 2's latch (`OUTL`, `ANL`, `ORL`).
    fn output(&mut self, _port: u8, _value: u8, _at: u64) {}
    /// `INS A,BUS`: the data bus read as a port, with `/RD` low.
    fn bus_input(&mut self, _at: u64) -> u8 {
        0xFF
    }
    /// `OUTL BUS,A`, `ANL BUS` and `ORL BUS`: the data bus written as a port, with `/WR` low.
    fn bus_output(&mut self, _value: u8, _at: u64) {}
    /// `MOVD`, `ANLD` and `ORLD` on ports 4 to 7 (an 8243 expander): the four bits of `port` after
    /// the operation. `op` is 0 for a read, 1 for a write, 2 for OR and 3 for AND. A read returns
    /// the four bits.
    fn expander(&mut self, _port: u8, _op: u8, _value: u8, _at: u64) -> u8 {
        0x0F
    }
    /// An interrupt is taken (`serving` true), or `RETR` ends one (false). A machine that changes
    /// what the CPU sees with its own state, such as a bank of program memory, can keep it apart
    /// for the interrupt.
    fn interrupt_state(&mut self, _serving: bool, _at: u64) {}
    /// The `T0` pin: true when high.
    fn t0(&mut self, _at: u64) -> bool {
        true
    }
    /// The `T1` pin: true when high.
    fn t1(&mut self, _at: u64) -> bool {
        true
    }
    /// How many times `T1` fell after cycle `from` and at or before cycle `to`, for the counter.
    fn t1_falls(&mut self, _from: u64, _to: u64) -> u32 {
        0
    }
    /// The `/INT` pin at cycle `at`: true while it is held low.
    fn int(&mut self, _at: u64) -> bool {
        false
    }
}

/// Which chip of the family. They differ in the size of their RAM.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Model {
    /// 8048 or 8035: 64 bytes of RAM.
    #[default]
    I8048,
    /// 8049 or 8039: 128 bytes of RAM.
    I8049,
    /// 8050 or 8040: 256 bytes of RAM.
    I8050,
    /// 8741A, a UPI-41: a slave of another processor, with two bytes between them ([`Upi`]) in
    /// place of the bus, and 64 bytes of RAM.
    I8741,
    /// 8742: the same with 128 bytes of RAM.
    I8742,
}

impl Model {
    /// The bytes of RAM.
    #[must_use]
    pub const fn ram(self) -> usize {
        match self {
            Self::I8048 | Self::I8741 => 64,
            Self::I8049 | Self::I8742 => 128,
            Self::I8050 => 256,
        }
    }

    /// Whether it is a UPI-41.
    #[must_use]
    pub const fn is_upi(self) -> bool {
        matches!(self, Self::I8741 | Self::I8742)
    }
}

/// The bits of a UPI-41's status as its master reads it ([`Cpu::master_read`]). Bits 4 to 7 are the
/// program's (`MOV STS,A`).
pub mod sts {
    /// The output buffer is full: the master has not read it yet.
    pub const OBF: u8 = 0x01;
    /// The input buffer is full: the program has not read it yet.
    pub const IBF: u8 = 0x02;
    /// Flag 0.
    pub const F0: u8 = 0x04;
    /// Flag 1: the address line of the master's last write (1 for a command).
    pub const F1: u8 = 0x08;
}

/// What a UPI-41 has between itself and its master.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Upi {
    /// What the master wrote last.
    pub input: u8,
    /// What the program wrote last for the master.
    pub output: u8,
    /// The master wrote, and the program has not read it.
    pub ibf: bool,
    /// The program wrote, and the master has not read it.
    pub obf: bool,
    /// Bits 4 to 7 of the status, the program's own.
    pub user: u8,
    /// A write of the master's is waiting for the interrupt that it makes.
    pub pending: bool,
    /// `EN FLAGS`: pin 4 of port 2 gives OBF, and pin 5 the inverse of IBF, where their latches
    /// are 1.
    pub flags_on_port: bool,
}

/// The bits of the program status word ([`Cpu::psw`]).
pub mod psw {
    /// Carry.
    pub const CY: u8 = 0x80;
    /// Auxiliary carry, out of bit 3.
    pub const AC: u8 = 0x40;
    /// Flag 0, for the program.
    pub const F0: u8 = 0x20;
    /// The register bank: 0 has R0 to R7 at RAM 0 to 7, 1 at 24 to 31.
    pub const BS: u8 = 0x10;
    /// Always reads 1.
    pub const ONE: u8 = 0x08;
    /// The stack pointer: which of the 8 pairs of bytes at RAM 8 to 23 the next call uses.
    pub const SP: u8 = 0x07;
}

/// The timer and counter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Timer {
    /// Stopped (`STOP TCNT`, and at reset).
    #[default]
    Stopped,
    /// Counting machine cycles, one in 32 (`STRT T`).
    Timer,
    /// Counting falls of `T1` (`STRT CNT`).
    Counter,
}

/// The CPU.
#[derive(Clone, Debug)]
pub struct Cpu {
    /// The accumulator.
    pub a: u8,
    /// The program counter: 12 bits. Bit 11 is changed only by `JMP` and `CALL` (from the memory
    /// bank flag) and by returns.
    pub pc: u16,
    /// The program status word ([`psw`]). Bit 3 is always 1 when read.
    pub psw: u8,
    /// Flag 1, for the program.
    pub f1: bool,
    /// The memory bank flag (`SEL MB0`, `SEL MB1`): bit 11 of the address of a `JMP` or `CALL`,
    /// outside an interrupt.
    pub mb: bool,
    /// The RAM inside the chip, with the registers and the stack in it.
    pub ram: [u8; 256],
    /// The timer and counter's value (`MOV A,T`).
    pub t: u8,
    /// The timer's prescaler: machine cycles since its last count, 0 to 31.
    pub prescaler: u8,
    /// What the timer counts.
    pub timer: Timer,
    /// The timer flag, set by an overflow and cleared by `JTF`.
    pub tf: bool,
    /// The external interrupt is enabled (`EN I`).
    pub ie: bool,
    /// The timer's interrupt is enabled (`EN TCNTI`).
    pub tie: bool,
    /// An overflow is waiting for the timer's interrupt.
    pub timer_pending: bool,
    /// An interrupt is being served: no other is taken until `RETR`, and `JMP` and `CALL` stay in
    /// bank 0.
    pub in_interrupt: bool,
    /// Port 1's latch.
    pub p1: u8,
    /// Port 2's latch.
    pub p2: u8,
    /// What the data bus holds as a port (`OUTL BUS,A`).
    pub bus: u8,
    /// A UPI-41's buffers.
    pub upi: Upi,
    model: Model,
    cycles: u64,
}

impl Cpu {
    /// A CPU after reset: PC, PSW (but bit 3), the memory bank flag, the timer and the interrupts at
    /// zero, the ports and bus high.
    #[must_use]
    pub fn new(model: Model) -> Self {
        Self {
            a: 0,
            pc: 0,
            psw: psw::ONE,
            f1: false,
            mb: false,
            ram: [0; 256],
            t: 0,
            prescaler: 0,
            timer: Timer::Stopped,
            tf: false,
            ie: false,
            tie: false,
            timer_pending: false,
            in_interrupt: false,
            p1: 0xFF,
            p2: 0xFF,
            bus: 0xFF,
            upi: Upi::default(),
            model,
            cycles: 0,
        }
    }

    /// The reset pin: as [`Cpu::new`], with the RAM and the time kept.
    pub fn reset(&mut self) {
        let (ram, cycles) = (self.ram, self.cycles);
        *self = Self { ram, cycles, ..Self::new(self.model) };
    }

    /// Which chip it is.
    #[must_use]
    pub fn model(&self) -> Model {
        self.model
    }

    /// Machine cycles since power on.
    #[must_use]
    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    /// The program status word as `MOV A,PSW` reads it.
    #[must_use]
    pub fn read_psw(&self) -> u8 {
        self.psw | psw::ONE
    }

    /// The RAM address of register `r` (0 to 7) in the selected bank.
    #[must_use]
    pub fn register_address(&self, r: u8) -> usize {
        usize::from(r & 7) + if self.psw & psw::BS != 0 { 24 } else { 0 }
    }

    /// Register `r` (0 to 7) of the selected bank.
    #[must_use]
    pub fn register(&self, r: u8) -> u8 {
        self.ram[self.register_address(r)]
    }

    /// The stack pointer (0 to 7).
    #[must_use]
    pub fn sp(&self) -> u8 {
        self.psw & psw::SP
    }

    /// A UPI-41's master reads: the output buffer, or with `status` (its address line high) the
    /// status ([`sts`]). Reading the buffer empties it.
    pub fn master_read(&mut self, status: bool) -> u8 {
        let u = &mut self.upi;
        if !status {
            u.obf = false;
            return u.output;
        }
        u.user
            | if u.obf { sts::OBF } else { 0 }
            | if u.ibf { sts::IBF } else { 0 }
            | if self.psw & psw::F0 != 0 { sts::F0 } else { 0 }
            | if self.f1 { sts::F1 } else { 0 }
    }

    /// A UPI-41's master writes data, or with `command` (its address line high) a command. The
    /// address line becomes flag 1.
    pub fn master_write(&mut self, command: bool, value: u8) {
        self.upi.input = value;
        self.upi.ibf = true;
        self.upi.pending = true;
        self.f1 = command;
    }

    /// What the pins of port 2 of a UPI-41 drive: its latch, with the flags after `EN FLAGS`.
    #[must_use]
    pub fn port_2(&self) -> u8 {
        let u = &self.upi;
        let low = u8::from(!u.obf) << 4 | u8::from(u.ibf) << 5;
        if u.flags_on_port { self.p2 & !low } else { self.p2 }
    }

    /// Runs until the cycle `until` is reached or passed.
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        while self.cycles < until {
            self.step(bus);
        }
    }

    /// Takes an interrupt that is waiting, or runs one instruction. True when an interrupt was
    /// taken.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> bool {
        if !self.in_interrupt {
            // The external interrupt comes first (the manual, "Interrupts").
            let external = if self.model.is_upi() {
                self.ie && std::mem::take(&mut self.upi.pending)
            } else {
                self.ie && bus.int(self.cycles)
            };
            if external {
                self.interrupt(bus, 3);
                return true;
            }
            if self.timer_pending && self.tie {
                self.timer_pending = false;
                self.interrupt(bus, 7);
                return true;
            }
        }
        self.execute(bus);
        false
    }

    fn interrupt<B: Bus>(&mut self, bus: &mut B, vector: u16) {
        self.push();
        self.pc = vector;
        self.in_interrupt = true;
        bus.interrupt_state(true, self.cycles);
        self.advance(bus, 2);
    }

    /// Moves the time on, and the timer or counter with it.
    fn advance<B: Bus>(&mut self, bus: &mut B, cycles: u64) {
        let from = self.cycles;
        self.cycles += cycles;
        let counts = match self.timer {
            Timer::Stopped => 0,
            Timer::Timer => {
                let total = u32::from(self.prescaler) + cycles as u32;
                self.prescaler = (total % 32) as u8;
                total / 32
            }
            Timer::Counter => bus.t1_falls(from, self.cycles),
        };
        for _ in 0..counts {
            self.t = self.t.wrapping_add(1);
            if self.t == 0 {
                self.tf = true;
                if self.tie {
                    self.timer_pending = true;
                }
            }
        }
    }

    fn push(&mut self) {
        let at = 8 + 2 * usize::from(self.sp());
        self.ram[at] = self.pc as u8;
        self.ram[at + 1] = (self.psw & 0xF0) | ((self.pc >> 8) as u8 & 0x0F);
        self.psw = (self.psw & !psw::SP) | ((self.sp() + 1) & 7);
    }

    /// Pops the program counter; with `psw`, the upper half of the PSW too.
    fn pop(&mut self, psw: bool) {
        let sp = self.sp().wrapping_sub(1) & 7;
        self.psw = (self.psw & !psw::SP) | sp;
        let at = 8 + 2 * usize::from(sp);
        let high = self.ram[at + 1];
        self.pc = u16::from(self.ram[at]) | (u16::from(high & 0x0F) << 8);
        if psw {
            self.psw = (self.psw & 0x0F) | (high & 0xF0);
        }
    }

    fn fetch<B: Bus>(&mut self, bus: &mut B, at: u64) -> u8 {
        let byte = bus.program(self.pc, at);
        self.pc = (self.pc & 0x800) | (self.pc.wrapping_add(1) & 0x7FF);
        byte
    }

    fn ram_mask(&self) -> u8 {
        (self.model.ram() - 1) as u8
    }

    fn reg(&mut self, r: u8) -> &mut u8 {
        let at = self.register_address(r);
        &mut self.ram[at]
    }

    /// The RAM byte that `@R0` or `@R1` points at.
    fn indirect(&mut self, r: u8) -> &mut u8 {
        let at = usize::from(self.register(r & 1) & self.ram_mask());
        &mut self.ram[at]
    }

    fn carry(&self) -> bool {
        self.psw & psw::CY != 0
    }

    fn set(&mut self, bit: u8, on: bool) {
        if on {
            self.psw |= bit;
        } else {
            self.psw &= !bit;
        }
    }

    fn add(&mut self, value: u8, with_carry: bool) {
        let c = u8::from(with_carry && self.carry());
        let sum = u16::from(self.a) + u16::from(value) + u16::from(c);
        let half = (self.a & 0x0F) + (value & 0x0F) + c;
        self.set(psw::CY, sum > 0xFF);
        self.set(psw::AC, half > 0x0F);
        self.a = sum as u8;
    }

    /// A conditional jump: the target is in the page of its second byte. Kept out of line: rustc
    /// 1.100.0 and 1.100.1 at `opt-level` 1 and above, inlining it into cab-vector's sound board,
    /// send a `JNZ` at 0x5C3 to page 0 (cab-vector's test
    /// `a_conditional_jump_stays_in_the_page_of_its_second_byte`).
    #[inline(never)]
    fn jump_if<B: Bus>(&mut self, bus: &mut B, at: u64, condition: bool) {
        let page = self.pc & 0xF00;
        let target = self.fetch(bus, at);
        if condition {
            self.pc = page | u16::from(target);
        }
    }

    /// Bit 11 of a `JMP` or `CALL`'s target.
    fn bank(&self) -> u16 {
        if self.mb && !self.in_interrupt { 0x800 } else { 0 }
    }

    /// The codes that a UPI-41 has in place of the bus's and the memory banks' (the UPI-41A user's
    /// manual, "Instruction Set"). Returns the cycles.
    fn execute_upi<B: Bus>(&mut self, bus: &mut B, op: u8, t: u64) -> u64 {
        match op {
            0x02 => {
                // OUT DBB,A
                self.upi.output = self.a;
                self.upi.obf = true;
            }
            0x22 => {
                // IN A,DBB
                self.a = self.upi.input;
                self.upi.ibf = false;
            }
            0x86 => {
                // JOBF
                let full = self.upi.obf;
                self.jump_if(bus, t + 1, full);
                return 2;
            }
            0xD6 => {
                // JNIBF
                let empty = !self.upi.ibf;
                self.jump_if(bus, t + 1, empty);
                return 2;
            }
            // MOV STS,A
            0x90 => self.upi.user = self.a & 0xF0,
            // EN FLAGS
            0xF5 => self.upi.flags_on_port = true,
            // EN DMA, whose request and acknowledge pins are not given out, and codes that the manual
            // does not list.
            _ => {}
        }
        1
    }

    fn execute<B: Bus>(&mut self, bus: &mut B) {
        let t = self.cycles;
        let op = self.fetch(bus, t);
        let r = op & 7;
        let cycles = match op {
            0x00 => 1, // NOP
            0x02 | 0x08 | 0x22 | 0x75 | 0x80 | 0x81 | 0x86 | 0x88 | 0x90 | 0x91 | 0x98 | 0xD6
            | 0xE5 | 0xF5
                if self.model.is_upi() =>
            {
                self.execute_upi(bus, op, t)
            }
            0x02 => {
                // OUTL BUS,A
                self.bus = self.a;
                bus.bus_output(self.a, t + 1);
                2
            }
            0x03 => {
                let v = self.fetch(bus, t + 1);
                self.add(v, false);
                2
            }
            0x04 | 0x24 | 0x44 | 0x64 | 0x84 | 0xA4 | 0xC4 | 0xE4 => {
                // JMP
                let low = self.fetch(bus, t + 1);
                self.pc = self.bank() | (u16::from(op >> 5) << 8) | u16::from(low);
                2
            }
            0x05 => {
                self.ie = true;
                1
            }
            0x07 => {
                self.a = self.a.wrapping_sub(1);
                1
            }
            0x08 => {
                // INS A,BUS
                self.a = bus.bus_input(t + 1);
                2
            }
            0x09 | 0x0A => {
                // IN A,Pp
                let port = op & 3;
                let latch = if port == 1 { self.p1 } else { self.p2 };
                self.a = bus.input(port, latch, t + 1);
                2
            }
            0x0C..=0x0F => {
                // MOVD A,Pp
                self.a = bus.expander(op & 3, 0, 0, t + 1) & 0x0F;
                2
            }
            0x10 | 0x11 => {
                let m = self.indirect(op);
                *m = m.wrapping_add(1);
                1
            }
            0x12 | 0x32 | 0x52 | 0x72 | 0x92 | 0xB2 | 0xD2 | 0xF2 => {
                // JBb
                let bit = self.a & (1 << (op >> 5)) != 0;
                self.jump_if(bus, t + 1, bit);
                2
            }
            0x13 => {
                let v = self.fetch(bus, t + 1);
                self.add(v, true);
                2
            }
            0x14 | 0x34 | 0x54 | 0x74 | 0x94 | 0xB4 | 0xD4 | 0xF4 => {
                // CALL
                let low = self.fetch(bus, t + 1);
                let target = self.bank() | (u16::from(op >> 5) << 8) | u16::from(low);
                self.push();
                self.pc = target;
                2
            }
            0x15 => {
                self.ie = false;
                1
            }
            0x16 => {
                // JTF
                let tf = std::mem::take(&mut self.tf);
                self.jump_if(bus, t + 1, tf);
                2
            }
            0x17 => {
                self.a = self.a.wrapping_add(1);
                1
            }
            0x18..=0x1F => {
                let v = self.reg(r);
                *v = v.wrapping_add(1);
                1
            }
            0x20 | 0x21 => {
                let a = self.a;
                let m = self.indirect(op);
                self.a = std::mem::replace(m, a);
                1
            }
            0x23 => {
                self.a = self.fetch(bus, t + 1);
                2
            }
            0x25 => {
                self.tie = true;
                1
            }
            0x26 => {
                let t0 = bus.t0(t);
                self.jump_if(bus, t + 1, !t0);
                2
            }
            0x27 => {
                self.a = 0;
                1
            }
            0x28..=0x2F => {
                let a = self.a;
                let v = self.reg(r);
                self.a = std::mem::replace(v, a);
                1
            }
            0x30 | 0x31 => {
                // XCHD A,@Rr
                let a = self.a;
                let m = self.indirect(op);
                let old = *m;
                *m = (old & 0xF0) | (a & 0x0F);
                self.a = (a & 0xF0) | (old & 0x0F);
                1
            }
            0x35 => {
                self.tie = false;
                self.timer_pending = false;
                1
            }
            0x36 => {
                let t0 = bus.t0(t);
                self.jump_if(bus, t + 1, t0);
                2
            }
            0x37 => {
                self.a = !self.a;
                1
            }
            0x39 | 0x3A => {
                // OUTL Pp,A
                self.write_port(bus, op & 3, self.a, t + 1);
                2
            }
            0x3C..=0x3F => {
                bus.expander(op & 3, 1, self.a & 0x0F, t + 1);
                2
            }
            0x40 | 0x41 => {
                self.a |= *self.indirect(op);
                1
            }
            0x42 => {
                self.a = self.t;
                1
            }
            0x43 => {
                self.a |= self.fetch(bus, t + 1);
                2
            }
            0x45 => {
                self.timer = Timer::Counter;
                1
            }
            0x46 => {
                let t1 = bus.t1(t);
                self.jump_if(bus, t + 1, !t1);
                2
            }
            0x47 => {
                self.a = self.a.rotate_left(4);
                1
            }
            0x48..=0x4F => {
                self.a |= self.register(r);
                1
            }
            0x50 | 0x51 => {
                self.a &= *self.indirect(op);
                1
            }
            0x53 => {
                self.a &= self.fetch(bus, t + 1);
                2
            }
            0x55 => {
                // STRT T: the prescaler starts again.
                self.timer = Timer::Timer;
                self.prescaler = 0;
                1
            }
            0x56 => {
                let t1 = bus.t1(t);
                self.jump_if(bus, t + 1, t1);
                2
            }
            0x57 => {
                // DA A
                if self.a & 0x0F > 9 || self.psw & psw::AC != 0 {
                    let (sum, over) = self.a.overflowing_add(6);
                    self.a = sum;
                    if over {
                        self.psw |= psw::CY;
                    }
                }
                if self.a >> 4 > 9 || self.carry() {
                    self.a = self.a.wrapping_add(0x60);
                    self.psw |= psw::CY;
                }
                1
            }
            0x58..=0x5F => {
                self.a &= self.register(r);
                1
            }
            0x60 | 0x61 => {
                let v = *self.indirect(op);
                self.add(v, false);
                1
            }
            0x62 => {
                self.t = self.a;
                1
            }
            0x65 => {
                self.timer = Timer::Stopped;
                1
            }
            0x67 => {
                // RRC A
                let c = self.carry();
                self.set(psw::CY, self.a & 1 != 0);
                self.a = (self.a >> 1) | if c { 0x80 } else { 0 };
                1
            }
            0x68..=0x6F => {
                let v = self.register(r);
                self.add(v, false);
                1
            }
            0x70 | 0x71 => {
                let v = *self.indirect(op);
                self.add(v, true);
                1
            }
            0x75 => 1, // ENT0 CLK: the clock on T0, which no machine here reads.
            0x76 => {
                let f1 = self.f1;
                self.jump_if(bus, t + 1, f1);
                2
            }
            0x77 => {
                self.a = self.a.rotate_right(1);
                1
            }
            0x78..=0x7F => {
                let v = self.register(r);
                self.add(v, true);
                1
            }
            0x80 | 0x81 => {
                // MOVX A,@Rr
                let address = self.register(op & 1);
                self.a = bus.read_external(address, t + 1);
                2
            }
            0x83 => {
                self.pop(false);
                2
            }
            0x85 => {
                self.psw &= !psw::F0;
                1
            }
            0x86 => {
                let int = bus.int(t);
                self.jump_if(bus, t + 1, int);
                2
            }
            0x88 => {
                let v = self.bus | self.fetch(bus, t + 1);
                self.bus = v;
                bus.bus_output(v, t + 1);
                2
            }
            0x89 | 0x8A => {
                let port = op & 3;
                let v = self.latch(port) | self.fetch(bus, t + 1);
                self.write_port(bus, port, v, t + 1);
                2
            }
            0x8C..=0x8F => {
                bus.expander(op & 3, 2, self.a & 0x0F, t + 1);
                2
            }
            0x90 | 0x91 => {
                // MOVX @Rr,A
                let address = self.register(op & 1);
                bus.write_external(address, self.a, t + 1);
                2
            }
            0x93 => {
                self.pop(true);
                if self.in_interrupt {
                    bus.interrupt_state(false, t + 1);
                }
                self.in_interrupt = false;
                2
            }
            0x95 => {
                self.psw ^= psw::F0;
                1
            }
            0x96 => {
                let nz = self.a != 0;
                self.jump_if(bus, t + 1, nz);
                2
            }
            0x97 => {
                self.psw &= !psw::CY;
                1
            }
            0x98 => {
                let v = self.bus & self.fetch(bus, t + 1);
                self.bus = v;
                bus.bus_output(v, t + 1);
                2
            }
            0x99 | 0x9A => {
                let port = op & 3;
                let v = self.latch(port) & self.fetch(bus, t + 1);
                self.write_port(bus, port, v, t + 1);
                2
            }
            0x9C..=0x9F => {
                bus.expander(op & 3, 3, self.a & 0x0F, t + 1);
                2
            }
            0xA0 | 0xA1 => {
                *self.indirect(op) = self.a;
                1
            }
            0xA3 => {
                // MOVP A,@A: in the page of the next instruction.
                let address = (self.pc & 0xF00) | u16::from(self.a);
                self.a = bus.program_data(address, t + 1);
                2
            }
            0xA5 => {
                self.f1 = false;
                1
            }
            0xA7 => {
                self.psw ^= psw::CY;
                1
            }
            0xA8..=0xAF => {
                *self.reg(r) = self.a;
                1
            }
            0xB0 | 0xB1 => {
                let v = self.fetch(bus, t + 1);
                *self.indirect(op) = v;
                2
            }
            0xB3 => {
                // JMPP @A
                let address = (self.pc & 0xF00) | u16::from(self.a);
                let low = bus.program_data(address, t + 1);
                self.pc = (self.pc & 0xF00) | u16::from(low);
                2
            }
            0xB5 => {
                self.f1 = !self.f1;
                1
            }
            0xB6 => {
                let f0 = self.psw & psw::F0 != 0;
                self.jump_if(bus, t + 1, f0);
                2
            }
            0xB8..=0xBF => {
                let v = self.fetch(bus, t + 1);
                *self.reg(r) = v;
                2
            }
            0xC5 => {
                self.psw &= !psw::BS;
                1
            }
            0xC6 => {
                let z = self.a == 0;
                self.jump_if(bus, t + 1, z);
                2
            }
            0xC7 => {
                self.a = self.read_psw();
                1
            }
            0xC8..=0xCF => {
                let v = self.reg(r);
                *v = v.wrapping_sub(1);
                1
            }
            0xD0 | 0xD1 => {
                self.a ^= *self.indirect(op);
                1
            }
            0xD3 => {
                self.a ^= self.fetch(bus, t + 1);
                2
            }
            0xD5 => {
                self.psw |= psw::BS;
                1
            }
            0xD7 => {
                self.psw = self.a | psw::ONE;
                1
            }
            0xD8..=0xDF => {
                self.a ^= self.register(r);
                1
            }
            0xE3 => {
                // MOVP3 A,@A: page 3 of the current 2 KB bank.
                let address = (self.pc & 0x800) | 0x300 | u16::from(self.a);
                self.a = bus.program_data(address, t + 1);
                2
            }
            0xE5 => {
                self.mb = false;
                1
            }
            0xE6 => {
                let nc = !self.carry();
                self.jump_if(bus, t + 1, nc);
                2
            }
            0xE7 => {
                self.a = self.a.rotate_left(1);
                1
            }
            0xE8..=0xEF => {
                // DJNZ Rr
                let v = self.reg(r);
                *v = v.wrapping_sub(1);
                let nz = *v != 0;
                self.jump_if(bus, t + 1, nz);
                2
            }
            0xF0 | 0xF1 => {
                self.a = *self.indirect(op);
                1
            }
            0xF5 => {
                self.mb = true;
                1
            }
            0xF6 => {
                let c = self.carry();
                self.jump_if(bus, t + 1, c);
                2
            }
            0xF7 => {
                // RLC A
                let c = self.carry();
                self.set(psw::CY, self.a & 0x80 != 0);
                self.a = (self.a << 1) | u8::from(c);
                1
            }
            0xF8..=0xFF => {
                self.a = self.register(r);
                1
            }
            // The codes that the manual does not list run as one cycle that does nothing.
            _ => 1,
        };
        self.advance(bus, cycles);
    }

    fn latch(&self, port: u8) -> u8 {
        if port == 1 { self.p1 } else { self.p2 }
    }

    fn write_port<B: Bus>(&mut self, bus: &mut B, port: u8, value: u8, at: u64) {
        if port == 1 {
            self.p1 = value;
        } else {
            self.p2 = value;
        }
        bus.output(port, value, at);
    }
}
