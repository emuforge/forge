//! NEC uPD7810 / uPD78C10 8-bit microcontroller, written from NEC's public manuals under
//! MPL-2.0. What it rests on is in the crate's `README.md`.
//!
//! - **Time** is counted in CPU **states** ([`Cpu::cycles`]): one state is three clocks of the
//!   crystal ([`CLOCKS_PER_STATE`]), so a 12 MHz part runs four million states a second.
//! - **Registers:** `V A B C D E H L` and the 16-bit `EA`, twice ([`Cpu::r`], [`Cpu::r_alt`]),
//!   `SP`, `PC` and [`psw`]. `V` is the high byte of every working-register address.
//! - **Memory:** 64 KiB, the last 256 bytes of it on the chip.
//! - **On the chip:** two 8-bit timers, the 16-bit timer/event counter, the A/D converter, the
//!   serial interface, the ports and eleven interrupt sources in six priorities.
//! - A skipped instruction is fetched and takes its fetch time, as on the chip.
//!
//! The peripherals advance only when something can see them ([`Cpu::sync`]), and a loop that
//! only waits for an interrupt is passed whole iterations at a time (`spin.rs`), with the same
//! state at the end of every run as stepping it.
#![forbid(unsafe_code)]

mod alu;
mod execute;
mod io;
mod spin;
mod state;

pub use io::Io;
use spin::SpinCache;

/// Crystal clocks of one CPU state.
pub const CLOCKS_PER_STATE: u32 = 3;

/// The bits of the program status word.
pub mod psw {
    /// The result was zero.
    pub const Z: u8 = 0x40;
    /// The next instruction is skipped.
    pub const SK: u8 = 0x20;
    /// Carry or borrow out of bit 3.
    pub const HC: u8 = 0x10;
    /// The last instruction was `MVI A,byte`: another one now is passed over.
    pub const L1: u8 = 0x08;
    /// The last instruction was `MVI L,byte` or `LXI H,word`: another one now is passed over.
    pub const L0: u8 = 0x04;
    /// Carry or borrow out of the top bit.
    pub const CY: u8 = 0x01;
}

/// The index of each 8-bit register in [`Cpu::r`], as instructions name them.
pub mod reg {
    /// Vector register: the high byte of working-register addresses.
    pub const V: usize = 0;
    /// Accumulator.
    pub const A: usize = 1;
    /// Register `B`.
    pub const B: usize = 2;
    /// Register `C`.
    pub const C: usize = 3;
    /// Register `D`.
    pub const D: usize = 4;
    /// Register `E`.
    pub const E: usize = 5;
    /// Register `H`.
    pub const H: usize = 6;
    /// Register `L`.
    pub const L: usize = 7;
}

/// The interrupt and test flags, as `SKIT` and `SKNIT` number them.
pub mod flag {
    /// Non-maskable interrupt.
    pub const NMI: u8 = 0x00;
    /// Timer 0 reached `TM0`.
    pub const FT0: u8 = 0x01;
    /// Timer 1 reached `TM1`.
    pub const FT1: u8 = 0x02;
    /// Rising edge on `INT1`.
    pub const F1: u8 = 0x03;
    /// Falling edge on `INT2`.
    pub const F2: u8 = 0x04;
    /// `ECNT` reached `ETM0`.
    pub const FE0: u8 = 0x05;
    /// `ECNT` reached `ETM1`.
    pub const FE1: u8 = 0x06;
    /// Falling edge on `CI` or `TO`.
    pub const FEIN: u8 = 0x07;
    /// Four A/D conversions are done.
    pub const FAD: u8 = 0x08;
    /// The serial receiver has a character.
    pub const FSR: u8 = 0x09;
    /// The serial transmitter is empty.
    pub const FST: u8 = 0x0A;
    /// Serial parity, framing or overrun error.
    pub const ER: u8 = 0x0B;
    /// `ECNT` overflowed.
    pub const OV: u8 = 0x0C;
    /// Standby flag: power was applied.
    pub const SB: u8 = 0x14;
}

/// An I/O port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// Port A.
    A = 0,
    /// Port B.
    B = 1,
    /// Port C, whose pins are also the serial, timer and interrupt pins (`MCC`).
    C = 2,
    /// Port D: the address and data bus of a chip without its own ROM.
    D = 3,
    /// Port F: the high address byte of a chip without its own ROM.
    F = 4,
}

/// What the chip is connected to. `at` is the state ([`Cpu::cycles`]) at which the instruction
/// making the access began.
pub trait Bus {
    /// Reads a byte outside the chip.
    fn read(&mut self, addr: u16, at: u64) -> u8;

    /// Fetches a byte of an instruction outside the chip.
    #[inline(always)]
    fn fetch(&mut self, addr: u16, at: u64) -> u8 {
        self.read(addr, at)
    }

    /// Writes a byte outside the chip.
    fn write(&mut self, addr: u16, val: u8, at: u64);

    /// The levels on a port's pins, for those that are inputs.
    #[inline(always)]
    fn read_port(&mut self, _port: Port, _at: u64) -> u8 {
        0xFF
    }

    /// A port's output pins changed or were written; pins that are inputs read high here.
    #[inline(always)]
    fn write_port(&mut self, _port: Port, _val: u8, _at: u64) {}

    /// The level on `RXD` when the chip samples a bit it clocks in itself.
    #[inline(always)]
    fn serial_in(&mut self, _at: u64) -> bool {
        true
    }

    /// A character was sent from `TXB`.
    #[inline(always)]
    fn serial_out(&mut self, _val: u8, _at: u64) {}

    /// The state at which the board lets `INT2` fall next, later than `at`; asked after each
    /// port write and after that edge. A board without a timed source there keeps the default, and
    /// calls [`Cpu::request`].
    #[inline(always)]
    fn next_int2(&mut self, _at: u64) -> u64 {
        u64::MAX
    }

    /// The A/D converter's result for input `channel` (`0..=7`).
    #[inline(always)]
    fn read_adc(&mut self, _channel: u8) -> u8 {
        0
    }

    /// Whether reading and fetching `addr` has no side effect and gives the same value until this
    /// CPU writes or its run ends. Waits are passed only in such memory (`spin.rs`).
    #[inline(always)]
    fn read_is_pure(&self, _addr: u16) -> bool {
        false
    }
}

/// The bus a reference points to: with `dyn-bus`, the CPU runs on `&mut dyn Bus`, so its code
/// is built once rather than once for each bus.
impl<T: Bus + ?Sized> Bus for &mut T {
    #[inline(always)]
    fn read(&mut self, addr: u16, at: u64) -> u8 {
        (**self).read(addr, at)
    }

    #[inline(always)]
    fn fetch(&mut self, addr: u16, at: u64) -> u8 {
        (**self).fetch(addr, at)
    }

    #[inline(always)]
    fn write(&mut self, addr: u16, val: u8, at: u64) {
        (**self).write(addr, val, at);
    }

    #[inline(always)]
    fn read_port(&mut self, port: Port, at: u64) -> u8 {
        (**self).read_port(port, at)
    }

    #[inline(always)]
    fn write_port(&mut self, port: Port, val: u8, at: u64) {
        (**self).write_port(port, val, at);
    }

    #[inline(always)]
    fn serial_in(&mut self, at: u64) -> bool {
        (**self).serial_in(at)
    }

    #[inline(always)]
    fn serial_out(&mut self, val: u8, at: u64) {
        (**self).serial_out(val, at);
    }

    #[inline(always)]
    fn next_int2(&mut self, at: u64) -> u64 {
        (**self).next_int2(at)
    }

    #[inline(always)]
    fn read_adc(&mut self, channel: u8) -> u8 {
        (**self).read_adc(channel)
    }

    #[inline(always)]
    fn read_is_pure(&self, addr: u16) -> bool {
        (**self).read_is_pure(addr)
    }
}

/// The processor and everything on the chip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    /// `V A B C D E H L` ([`reg`]).
    pub r: [u8; 8],
    /// The other register set (`EXA`, `EXX`, `EXH`).
    pub r_alt: [u8; 8],
    /// Extended accumulator.
    pub ea: u16,
    /// The other extended accumulator.
    pub ea_alt: u16,
    /// Stack pointer.
    pub sp: u16,
    /// Program counter.
    pub pc: u16,
    /// Program status word ([`psw`]).
    pub psw: u8,
    /// Interrupts are enabled (`EI`).
    pub ie: bool,
    /// The instruction before was `EI`: no maskable interrupt before the next one has run.
    ei_shadow: bool,
    /// `HLT` or `STOP` waits for an interrupt request.
    halted: bool,
    /// The 256 bytes at `FF00`.
    pub ram: [u8; 256],
    /// The peripherals.
    pub io: Io,
    cycles: u64,
    /// The state at which the peripherals have to be looked at next: derived.
    next_event: u64,
    /// An interrupt can be taken once `ei_shadow` allows it: derived.
    pending: bool,
    spin: SpinCache,
}

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// A chip at power on, with registers that the manual leaves undefined at zero.
    #[must_use]
    pub fn new() -> Self {
        let mut cpu = Self {
            r: [0; 8],
            r_alt: [0; 8],
            ea: 0,
            ea_alt: 0,
            sp: 0,
            pc: 0,
            psw: 0,
            ie: false,
            ei_shadow: false,
            halted: false,
            ram: [0; 256],
            io: Io::new(),
            cycles: 0,
            next_event: u64::MAX,
            pending: false,
            spin: SpinCache::NONE,
        };
        cpu.refresh();
        cpu
    }

    /// Resets the chip: the program starts at `0000` with interrupts disabled, every source
    /// masked and the ports as inputs. Registers and memory keep their contents.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.psw = 0;
        self.ie = false;
        self.ei_shadow = false;
        self.halted = false;
        self.io.reset(self.cycles);
        self.refresh();
    }

    /// States run since power on.
    #[inline(always)]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Whether `HLT` or `STOP` waits for an interrupt request.
    #[must_use]
    pub const fn halted(&self) -> bool {
        self.halted
    }

    /// The register pair `B C` (1), `D E` (2) or `H L` (3).
    #[inline(always)]
    #[must_use]
    pub const fn pair(&self, rp: usize) -> u16 {
        let i = (rp & 3) * 2;
        u16::from_be_bytes([self.r[i], self.r[i + 1]])
    }

    /// Sets a register pair ([`Cpu::pair`]).
    #[inline(always)]
    pub const fn set_pair(&mut self, rp: usize, val: u16) {
        let i = (rp & 3) * 2;
        let [hi, lo] = val.to_be_bytes();
        self.r[i] = hi;
        self.r[i + 1] = lo;
    }

    /// Requests the non-maskable interrupt (a falling edge on `NMI`).
    pub fn nmi(&mut self) {
        self.request(flag::NMI);
    }

    /// Requests a maskable interrupt ([`flag`]), as its pin's active edge does (`F1` rising,
    /// `F2` falling).
    pub fn request(&mut self, flag: u8) {
        self.io.irr |= 1 << flag;
        self.refresh();
    }

    /// Runs instructions until [`Cpu::cycles`] is `until` or later.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        #[cfg(feature = "dyn-bus")]
        {
            let mut bus: &mut dyn Bus = bus;
            self.run_body(&mut bus, until);
        }
        #[cfg(not(feature = "dyn-bus"))]
        self.run_body(bus, until);
    }

    #[inline(never)]
    fn run_body(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            let from = self.pc;
            self.step_one(bus);
            if from.wrapping_sub(self.pc) < spin::MAX_BACK && self.spin.wanted(self.pc) {
                self.pass_wait(bus, until);
            }
            if self.halted {
                // Nothing but a peripheral can end the wait within a run.
                let to = self.next_event.min(until);
                if to > self.cycles {
                    self.cycles = to;
                    self.tick(bus);
                }
            }
        }
    }

    /// Runs one instruction, or enters an interrupt.
    pub fn step(&mut self, bus: &mut impl Bus) {
        self.step_one(bus);
    }

    #[inline(always)]
    fn step_one(&mut self, bus: &mut impl Bus) {
        if self.pending && self.take_interrupt(bus) {
            self.tick(bus);
            return;
        }
        if self.halted {
            self.cycles += 4;
        } else {
            self.ei_shadow = false;
            self.execute(bus);
        }
        self.tick(bus);
    }

    /// Lets the peripherals catch up when one of them has something to say.
    #[inline(always)]
    fn tick(&mut self, bus: &mut impl Bus) {
        if self.cycles >= self.next_event {
            self.sync(bus);
        }
    }

    /// Interrupt requests that no mask holds back.
    fn waiting(&self) -> u32 {
        self.io.irr & !self.io.masked() & 0x07FF
    }

    /// Brings the derived `pending` and `next_event` up to date.
    pub(crate) fn refresh(&mut self) {
        let waiting = self.waiting();
        self.pending = waiting & 1 != 0 || (waiting != 0 && (self.ie || self.halted));
        self.next_event = self.io.next_event();
    }

    /// Enters the waiting interrupt of the highest priority; `false` when it has to wait.
    #[cold]
    #[inline(never)]
    fn take_interrupt(&mut self, bus: &mut impl Bus) -> bool {
        let waiting = self.waiting();
        // `HLT` ends with any request, and goes on when interrupts are disabled.
        self.halted = false;
        if waiting & 1 == 0 && (!self.ie || self.ei_shadow) {
            if !self.ie {
                self.refresh();
            }
            return false;
        }
        let (vector, group) = match waiting {
            w if w & 0x001 != 0 => (0x0004, 0x001),
            w if w & 0x006 != 0 => (0x0008, 0x006),
            w if w & 0x018 != 0 => (0x0010, 0x018),
            w if w & 0x060 != 0 => (0x0018, 0x060),
            w if w & 0x180 != 0 => (0x0020, 0x180),
            _ => (0x0028, 0x600),
        };
        // A source that shares its vector with another unmasked one keeps its request, which
        // the program tells apart with `SKIT`; alone it is acknowledged.
        let unmasked = group & !self.io.masked();
        if unmasked.count_ones() == 1 {
            self.io.irr &= !unmasked;
        }
        self.enter(bus, vector);
        self.cycles += 16;
        self.refresh();
        true
    }

    /// Stacks `PSW` and `PC` and goes to `vector` with interrupts disabled.
    pub(crate) fn enter(&mut self, bus: &mut impl Bus, vector: u16) {
        self.push8(bus, self.psw);
        self.push16(bus, self.pc);
        self.psw &= !(psw::SK | psw::L0 | psw::L1);
        self.ie = false;
        self.pc = vector;
    }

    #[inline(always)]
    pub(crate) fn rd(&mut self, bus: &mut impl Bus, addr: u16) -> u8 {
        if addr >= 0xFF00 && self.io.ram_enabled() {
            self.ram[usize::from(addr & 0xFF)]
        } else {
            bus.read(addr, self.cycles)
        }
    }

    #[inline(always)]
    pub(crate) fn wr(&mut self, bus: &mut impl Bus, addr: u16, val: u8) {
        if addr >= 0xFF00 && self.io.ram_enabled() {
            self.ram[usize::from(addr & 0xFF)] = val;
        } else {
            bus.write(addr, val, self.cycles);
        }
    }

    #[inline(always)]
    pub(crate) fn rd16(&mut self, bus: &mut impl Bus, addr: u16) -> u16 {
        let lo = self.rd(bus, addr);
        u16::from_le_bytes([lo, self.rd(bus, addr.wrapping_add(1))])
    }

    #[inline(always)]
    pub(crate) fn wr16(&mut self, bus: &mut impl Bus, addr: u16, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.wr(bus, addr, lo);
        self.wr(bus, addr.wrapping_add(1), hi);
    }

    #[inline(always)]
    pub(crate) fn imm8(&mut self, bus: &mut impl Bus) -> u8 {
        let pc = self.pc;
        self.pc = pc.wrapping_add(1);
        if pc >= 0xFF00 && self.io.ram_enabled() {
            self.ram[usize::from(pc & 0xFF)]
        } else {
            bus.fetch(pc, self.cycles)
        }
    }

    #[inline(always)]
    pub(crate) fn imm16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.imm8(bus);
        u16::from_le_bytes([lo, self.imm8(bus)])
    }

    #[inline(always)]
    pub(crate) fn push8(&mut self, bus: &mut impl Bus, val: u8) {
        self.sp = self.sp.wrapping_sub(1);
        self.wr(bus, self.sp, val);
    }

    #[inline(always)]
    pub(crate) fn push16(&mut self, bus: &mut impl Bus, val: u16) {
        let [lo, hi] = val.to_le_bytes();
        self.push8(bus, hi);
        self.push8(bus, lo);
    }

    #[inline(always)]
    pub(crate) fn pop8(&mut self, bus: &mut impl Bus) -> u8 {
        let val = self.rd(bus, self.sp);
        self.sp = self.sp.wrapping_add(1);
        val
    }

    #[inline(always)]
    pub(crate) fn pop16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.pop8(bus);
        u16::from_le_bytes([lo, self.pop8(bus)])
    }
}

#[cfg(test)]
mod tests;
