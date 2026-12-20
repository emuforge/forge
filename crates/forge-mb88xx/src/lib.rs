//! Fujitsu's MB8840-series 4-bit microcontrollers, from Fujitsu's *MB8840 Series User's Manual*
//! (cited as "the manual").
//!
//! Time is counted in **machine cycles** of [`CLOCKS_PER_CYCLE`] clock periods since power on
//! ([`Cpu::cycles`]). A one-byte instruction takes one cycle and a two-byte one takes two. The
//! machine's ports are its [`Bus`]; each access names its cycle, and `at` never goes backward.
//!
//! Most instructions set the status flag ST, which conditional jumps and calls look at: it is 1
//! unless the manual's table gives a condition, and a jump or call that is not taken sets it again.
//!
//! ```
//! use forge_mb88xx::{Bus, Cpu, Model};
//!
//! struct Machine([u8; 0x800]);
//! impl Bus for Machine {
//!     fn program(&mut self, address: u16) -> u8 {
//!         self.0[usize::from(address)]
//!     }
//! }
//! let mut rom = [0; 0x800];
//! // LI 5; AI 4
//! rom[..2].copy_from_slice(&[0x95, 0x74]);
//! let mut cpu = Cpu::new(Model::Mb8841);
//! cpu.run(&mut Machine(rom), 2);
//! assert_eq!(cpu.a(), 9);
//! ```
#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Clock periods in a machine cycle.
pub const CLOCKS_PER_CYCLE: u64 = 6;
/// Machine cycles in a step of the timer on the internal clock.
const PRESCALER: u16 = 32;

/// Which chip of the series: they differ in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// 2 KB of ROM and 128 nibbles of RAM.
    Mb8841,
    /// 2 KB of ROM and 128 nibbles of RAM, in a 28-pin package.
    Mb8842,
    /// 1 KB of ROM and 64 nibbles of RAM.
    Mb8843,
    /// 1 KB of ROM and 64 nibbles of RAM, in a 28-pin package.
    Mb8844,
}

impl Model {
    const fn masks(self) -> (u16, u8) {
        match self {
            Self::Mb8841 | Self::Mb8842 => (0x7FF, 0x7F),
            Self::Mb8843 | Self::Mb8844 => (0x3FF, 0x3F),
        }
    }
}

/// What is around the chip.
pub trait Bus {
    /// The program ROM.
    fn program(&mut self, address: u16) -> u8;
    /// Port K's pins.
    fn read_k(&mut self, _at: u64) -> u8 {
        0xF
    }
    /// The pins of port R's nibble `n` (0 to 3), whose output latch holds `latch`.
    fn read_r(&mut self, _n: usize, latch: u8, _at: u64) -> u8 {
        latch
    }
    /// Port R's nibble `n` is written.
    fn write_r(&mut self, _n: usize, _value: u8, _at: u64) {}
    /// Port O's eight bits are written.
    fn write_o(&mut self, _value: u8, _at: u64) {}
    /// Port P is written.
    fn write_p(&mut self, _value: u8, _at: u64) {}
    /// The serial input pin.
    fn serial_in(&mut self, _at: u64) -> bool {
        false
    }
}

/// The external interrupt's, the timer's and the serial port's bits in the enable register.
const EXTERNAL: u8 = 4;
const TIMER: u8 = 2;
const SERIAL: u8 = 1;
/// The timer counts the internal clock.
const COUNTS: u8 = 0x80;
/// The serial port shifts with the internal clock.
const SHIFTS: u8 = 0x20;

/// The processor. Its state is plain data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    model: Model,
    rom_mask: u16,
    ram_mask: u8,
    pc: u16,
    a: u8,
    x: u8,
    y: u8,
    /// The serial buffer, and how many bits came into it.
    sb: u8,
    bits: u8,
    timer: u8,
    prescaler: u16,
    st: bool,
    zf: bool,
    cf: bool,
    /// The timer's overflow flag and the serial port's full flag.
    vf: bool,
    sf: bool,
    /// The external interrupt pin is low.
    pin: bool,
    /// The enable register that `EN` and `DIS` change.
    enabled: u8,
    pending: u8,
    serving: bool,
    stack: [u16; 4],
    sp: u8,
    o: u8,
    r: [u8; 4],
    ram: [u8; 128],
    cycles: u64,
}

impl Cpu {
    /// The chip at power on.
    #[must_use]
    pub const fn new(model: Model) -> Self {
        let (rom_mask, ram_mask) = model.masks();
        Self {
            model,
            rom_mask,
            ram_mask,
            pc: 0,
            a: 0,
            x: 0,
            y: 0,
            sb: 0,
            bits: 0,
            timer: 0,
            prescaler: 0,
            st: true,
            zf: false,
            cf: false,
            vf: false,
            sf: false,
            pin: false,
            enabled: 0,
            pending: 0,
            serving: false,
            stack: [0; 4],
            sp: 0,
            o: 0,
            r: [0; 4],
            ram: [0; 128],
            cycles: 0,
        }
    }

    /// Resets the processor; RAM and the port latches stay as they are.
    pub fn reset(&mut self) {
        *self = Self {
            ram: self.ram,
            o: self.o,
            r: self.r,
            pin: self.pin,
            cycles: self.cycles,
            ..Self::new(self.model)
        };
    }

    /// Which chip this is.
    #[must_use]
    pub const fn model(&self) -> Model {
        self.model
    }

    /// Machine cycles since power on.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Lets time pass without running, as when the chip is held in reset.
    pub fn skip_to(&mut self, at: u64) {
        self.cycles = self.cycles.max(at);
    }

    /// The accumulator.
    #[must_use]
    pub const fn a(&self) -> u8 {
        self.a
    }

    /// The program counter: five bits of page and six of address.
    #[must_use]
    pub const fn pc(&self) -> u16 {
        self.pc
    }

    /// The RAM, a nibble a byte.
    #[must_use]
    pub const fn ram(&self) -> &[u8; 128] {
        &self.ram
    }

    /// Sets the external interrupt input; a falling edge (`active` turning true) asks for it.
    pub fn set_irq(&mut self, active: bool) {
        if active && !self.pin {
            self.pending |= EXTERNAL;
        }
        self.pin = active;
    }

    /// Runs whole instructions until the cycle `until` is reached or passed.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            self.step(bus);
        }
    }

    /// Takes a waiting interrupt, or runs one instruction.
    pub fn step(&mut self, bus: &mut impl Bus) {
        let due = self.pending & self.enabled & (EXTERNAL | TIMER | SERIAL);
        if due != 0 && !self.serving {
            self.take_interrupt(bus, due);
            return;
        }
        let op = self.fetch(bus);
        self.execute(bus, op);
    }

    #[cold]
    fn take_interrupt(&mut self, bus: &mut impl Bus, due: u8) {
        let (cause, vector) = if due & EXTERNAL != 0 {
            (EXTERNAL, 2)
        } else if due & TIMER != 0 {
            (TIMER, 4)
        } else {
            (SERIAL, 6)
        };
        self.pending &= !cause;
        self.serving = true;
        let flags = u16::from(self.st) << 15 | u16::from(self.zf) << 14 | u16::from(self.cf) << 13;
        self.push(self.pc | flags);
        self.pc = vector;
        self.st = true;
        self.pass(bus, 3);
    }

    #[inline(always)]
    fn fetch(&mut self, bus: &mut impl Bus) -> u8 {
        let op = bus.program(self.pc & self.rom_mask);
        self.pc = (self.pc + 1) & 0x7FF;
        self.pass(bus, 1);
        op
    }

    #[inline(always)]
    fn pass(&mut self, bus: &mut impl Bus, cycles: u16) {
        self.cycles += u64::from(cycles);
        if self.enabled & (COUNTS | SHIFTS) != 0 {
            self.run_peripherals(bus, cycles);
        }
    }

    fn run_peripherals(&mut self, bus: &mut impl Bus, cycles: u16) {
        // A bit a cycle, the least significant first, until four are there.
        if self.enabled & SHIFTS != 0 {
            for _ in 0..cycles.min(u16::from(4 - self.bits)) {
                self.sb = self.sb >> 1 | u8::from(bus.serial_in(self.cycles)) << 3;
                self.bits += 1;
                if self.bits == 4 {
                    self.sf = true;
                    self.pending |= SERIAL;
                }
            }
        }
        if self.enabled & COUNTS != 0 {
            self.prescaler += cycles;
            if self.prescaler >= PRESCALER {
                self.prescaler -= PRESCALER;
                self.timer = self.timer.wrapping_add(1);
                if self.timer == 0 {
                    self.vf = true;
                    self.pending |= TIMER;
                }
            }
        }
    }

    fn push(&mut self, value: u16) {
        self.stack[usize::from(self.sp)] = value;
        self.sp = (self.sp + 1) & 3;
    }

    fn pop(&mut self) -> u16 {
        self.sp = self.sp.wrapping_sub(1) & 3;
        self.stack[usize::from(self.sp)]
    }

    #[inline(always)]
    fn m(&mut self) -> &mut u8 {
        &mut self.ram[usize::from((self.x << 4 | self.y) & self.ram_mask)]
    }

    /// Loads A, with the zero flag.
    fn load(&mut self, value: u8) {
        self.a = value & 15;
        self.zf = self.a == 0;
        self.st = true;
    }

    /// A five-bit result goes to A, its fifth bit to the carry, and its complement to ST.
    fn arithmetic(&mut self, value: u8) {
        self.a = value & 15;
        self.zf = self.a == 0;
        self.cf = value & 16 != 0;
        self.st = !self.cf;
    }

    /// A logical result goes to A; ST is 0 when it is zero.
    fn logic(&mut self, value: u8) {
        self.a = value & 15;
        self.zf = self.a == 0;
        self.st = !self.zf;
    }

    fn compare(&mut self, left: u8, right: u8) {
        self.cf = left < right;
        self.zf = left == right;
        self.st = !self.zf;
    }

    /// A step up or down of a nibble: ST is 0 when it wraps.
    fn count(&mut self, value: u8, up: bool) -> u8 {
        let new = if up { value + 1 } else { value.wrapping_sub(1) } & 15;
        self.zf = new == 0;
        self.st = new != if up { 0 } else { 15 };
        new
    }

    fn write_r(&mut self, bus: &mut impl Bus, n: usize, value: u8) {
        self.r[n] = value & 15;
        bus.write_r(n, value & 15, self.cycles);
    }

    fn read_r(&mut self, bus: &mut impl Bus, n: usize) -> u8 {
        bus.read_r(n, self.r[n], self.cycles) & 15
    }

    fn change_r(&mut self, bus: &mut impl Bus, n: usize, bit: u8, on: bool) {
        let old = self.read_r(bus, n);
        self.write_r(bus, n, if on { old | 1 << bit } else { old & !(1 << bit) });
    }

    #[allow(clippy::too_many_lines)]
    fn execute(&mut self, bus: &mut impl Bus, op: u8) {
        let low = op & 15;
        let bit = op & 3;
        // The exceptions below clear it.
        let taken = self.st;
        self.st = true;
        match op {
            0x00 => {}
            // OUTO: the carry chooses the nibble of port O.
            0x01 => {
                self.o = if self.cf { self.o & 0x0F | self.a << 4 } else { self.o & 0xF0 | self.a };
                bus.write_o(self.o, self.cycles);
            }
            0x02 => bus.write_p(self.a, self.cycles),
            0x03 => self.write_r(bus, usize::from(self.y & 3), self.a),
            0x04 => self.y = self.a,
            0x05 => self.timer = self.timer & 0x0F | self.a << 4,
            0x06 => self.timer = self.timer & 0xF0 | self.a,
            0x07 => (self.sb, self.bits) = (self.a, 0),
            0x08 => self.y = self.count(self.y, true),
            0x09 => {
                let m = *self.m();
                *self.m() = self.count(m, true);
            }
            0x0A => {
                *self.m() = self.a;
                self.y = self.count(self.y, true);
            }
            0x0B => {
                let m = *self.m();
                *self.m() = self.a;
                self.load(m);
            }
            0x0C => self.arithmetic(self.a << 1 | u8::from(self.cf)),
            0x0D => {
                let m = *self.m();
                self.load(m);
            }
            0x0E => {
                let m = *self.m();
                self.arithmetic(self.a + m + u8::from(self.cf));
            }
            0x0F => {
                let m = *self.m();
                self.logic(self.a & m);
            }
            // DAA and DAS leave a carry that was set.
            0x10 | 0x11 => {
                if self.cf || self.a > 9 {
                    let sum = self.a + if op == 0x10 { 6 } else { 10 };
                    self.cf |= sum > 15;
                    self.a = sum & 15;
                }
                self.zf = self.a == 0;
                self.st = !self.cf;
            }
            0x12 => {
                let k = bus.read_k(self.cycles);
                self.load(k);
            }
            0x13 => {
                let r = self.read_r(bus, usize::from(self.y & 3));
                self.load(r);
            }
            0x14 => self.load(self.y),
            0x15 => self.load(self.timer >> 4),
            0x16 => self.load(self.timer),
            0x17 => self.load(self.sb),
            0x18 => self.y = self.count(self.y, false),
            0x19 => {
                let m = *self.m();
                *self.m() = self.count(m, false);
            }
            0x1A => {
                *self.m() = self.a;
                self.y = self.count(self.y, false);
            }
            0x1B => {
                let x = self.x;
                self.x = self.a & 7;
                self.load(x);
            }
            0x1C => {
                self.arithmetic(self.a >> 1 | u8::from(self.cf) << 3 | (self.a & 1) << 4);
            }
            0x1D => *self.m() = self.a,
            0x1E => {
                let m = *self.m();
                self.arithmetic(m.wrapping_sub(self.a).wrapping_sub(u8::from(self.cf)) & 31);
            }
            0x1F => {
                let m = *self.m();
                self.logic(self.a | m);
            }
            0x20 | 0x22 => self.change_r(bus, usize::from(self.y >> 2), self.y & 3, op == 0x20),
            0x21 => self.cf = true,
            0x23 => self.cf = false,
            0x24 => {
                let r = self.read_r(bus, usize::from(self.y >> 2));
                self.st = r >> (self.y & 3) & 1 == 0;
            }
            0x25 => self.st = !self.pin,
            0x26 => self.st = !std::mem::take(&mut self.vf),
            // The port takes the next four bits once its flag was looked at.
            0x27 => {
                self.st = !self.sf;
                if std::mem::take(&mut self.sf) {
                    self.bits = 0;
                }
            }
            0x28 => self.st = !self.cf,
            0x29 => self.st = !self.zf,
            0x2A => {
                *self.m() = self.sb;
                self.zf = self.sb == 0;
            }
            0x2B => {
                (self.sb, self.bits) = (*self.m(), 0);
                self.zf = self.sb == 0;
            }
            0x2C => self.pc = self.pop() & 0x7FF,
            // NEG leaves the zero flag.
            0x2D => {
                self.a = self.a.wrapping_neg() & 15;
                self.st = self.a != 0;
            }
            0x2E => {
                let m = *self.m();
                self.compare(m, self.a);
            }
            0x2F => {
                let m = *self.m();
                self.logic(self.a ^ m);
            }
            0x30..=0x33 => *self.m() |= 1 << bit,
            0x34..=0x37 => *self.m() &= !(1 << bit),
            0x38..=0x3B => self.st = *self.m() >> bit & 1 == 0,
            0x3C => {
                let p = self.pop();
                self.pc = p & 0x7FF;
                (self.st, self.zf, self.cf) =
                    (p >> 15 & 1 != 0, p >> 14 & 1 != 0, p >> 13 & 1 != 0);
                self.serving = false;
            }
            // JPA: a page from the program and an address from A.
            0x3D => self.pc = u16::from(self.fetch(bus) & 31) << 6 | u16::from(self.a) << 2,
            // What it starts runs from its second cycle.
            0x3E => {
                let on = self.fetch(bus) & !self.enabled;
                let was = std::mem::replace(&mut self.enabled, on);
                if on & (COUNTS | SHIFTS) != 0 {
                    self.run_peripherals(bus, 1);
                }
                self.enabled |= was;
            }
            0x3F => {
                let off = self.fetch(bus);
                self.enabled &= !off;
            }
            0x40..=0x43 => self.change_r(bus, 0, bit, true),
            0x44..=0x47 => self.change_r(bus, 0, bit, false),
            0x48..=0x4B => {
                let r = self.read_r(bus, 2);
                self.st = r >> bit & 1 == 0;
            }
            0x4C..=0x4F => self.st = self.a >> bit & 1 == 0,
            0x50..=0x53 => {
                let m = std::mem::replace(&mut self.ram[usize::from(bit)], self.a);
                self.load(m);
            }
            0x54..=0x57 => {
                self.y = std::mem::replace(&mut self.ram[usize::from(bit) + 4], self.y);
                self.zf = self.y == 0;
            }
            0x58..=0x5F => {
                self.x = op & 7;
                self.zf = self.x == 0;
            }
            // CALL and JPL: 11 bits of address, when ST was 1.
            0x60..=0x6F => {
                let to = u16::from(op & 7) << 8 | u16::from(self.fetch(bus));
                if taken {
                    if op < 0x68 {
                        self.push(self.pc);
                    }
                    self.pc = to;
                }
            }
            0x70..=0x7F => self.arithmetic(self.a + low),
            0x80..=0x8F => {
                self.y = low;
                self.zf = low == 0;
            }
            0x90..=0x9F => self.load(low),
            0xA0..=0xAF => self.compare(low, self.y),
            0xB0..=0xBF => self.compare(low, self.a),
            // JMP: within the page of the next instruction, when ST was 1.
            0xC0..=0xFF => {
                if taken {
                    self.pc = self.pc & 0x7C0 | u16::from(op & 0x3F);
                }
            }
        }
    }
}

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"MB88", 1, |io, _| {
            self.pc.state(io);
            self.a.state(io);
            self.x.state(io);
            self.y.state(io);
            self.sb.state(io);
            self.bits.state(io);
            self.timer.state(io);
            self.prescaler.state(io);
            self.st.state(io);
            self.zf.state(io);
            self.cf.state(io);
            self.vf.state(io);
            self.sf.state(io);
            self.pin.state(io);
            self.enabled.state(io);
            self.pending.state(io);
            self.serving.state(io);
            self.stack.state(io);
            self.sp.state(io);
            self.o.state(io);
            self.r.state(io);
            self.ram.state(io);
            self.cycles.state(io);
            if io.loading() {
                (self.a, self.x, self.y, self.sp) =
                    (self.a & 15, self.x & 7, self.y & 15, self.sp & 3);
                self.bits = self.bits.min(4);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Board {
        rom: Vec<u8>,
        k: u8,
        o: u8,
        p: u8,
        r: [u8; 4],
    }

    impl Bus for Board {
        fn program(&mut self, address: u16) -> u8 {
            self.rom[usize::from(address)]
        }
        fn read_k(&mut self, _at: u64) -> u8 {
            self.k
        }
        fn write_r(&mut self, n: usize, value: u8, _at: u64) {
            self.r[n] = value;
        }
        fn write_o(&mut self, value: u8, _at: u64) {
            self.o = value;
        }
        fn write_p(&mut self, value: u8, _at: u64) {
            self.p = value;
        }
    }

    fn board(program: &[u8]) -> (Cpu, Board) {
        let mut rom = vec![0; 0x800];
        rom[..program.len()].copy_from_slice(program);
        (Cpu::new(Model::Mb8841), Board { rom, k: 0, o: 0, p: 0, r: [0; 4] })
    }

    #[test]
    fn an_addition_that_carries_clears_the_status_that_jumps_look_at() {
        // LI 9; AI 8; JMP 10h; JMP 20h
        let (mut c, mut b) = board(&[0x99, 0x78, 0xD0, 0xE0]);
        c.run(&mut b, 2);
        assert_eq!((c.a, c.cf, c.st), (1, true, false));
        c.run(&mut b, 3);
        assert_eq!(c.pc, 3, "not taken, and ST is 1 again");
        c.run(&mut b, 4);
        assert_eq!(c.pc, 0x20);
    }

    #[test]
    fn port_o_is_written_a_nibble_at_a_time_by_the_carry() {
        // LI 5; OUTO; SETC; LI 10; OUTO; OUTP
        let (mut c, mut b) = board(&[0x95, 0x01, 0x21, 0x9A, 0x01, 0x02]);
        c.run(&mut b, 6);
        assert_eq!((b.o, b.p), (0xA5, 0xA));
    }

    #[test]
    fn set_and_reset_r_take_the_port_and_the_bit_from_y() {
        // LYI 13; SETR; TSTR; LYI 12; SETR; LYI 13; RSTR
        let (mut c, mut b) = board(&[0x8D, 0x20, 0x24, 0x8C, 0x20, 0x8D, 0x22]);
        c.run(&mut b, 3);
        assert_eq!((b.r[3], c.st), (2, false));
        c.run(&mut b, 7);
        assert_eq!(b.r[3], 1);
    }

    #[test]
    fn a_call_returns_behind_its_two_bytes_and_lasts_two_cycles() {
        // CALL 123h
        let (mut c, mut b) = board(&[0x61, 0x23]);
        b.rom[0x123] = 0x2C;
        c.run(&mut b, 2);
        assert_eq!((c.pc, c.cycles()), (0x123, 2));
        c.run(&mut b, 3);
        assert_eq!(c.pc, 2);
    }

    #[test]
    fn decimal_addition_carries_a_ten() {
        // LI 7; ST; LI 6; ADC; DAA
        let (mut c, mut b) = board(&[0x97, 0x1D, 0x96, 0x0E, 0x10]);
        c.run(&mut b, 5);
        assert_eq!((c.a, c.cf, c.st), (3, true, false));
    }

    #[test]
    fn the_timer_counts_every_32_cycles_and_its_interrupt_keeps_the_flags() {
        // LI 15; TATH; TATL; EN 82h; SETC
        let (mut c, mut b) = board(&[0x9F, 0x05, 0x06, 0x3E, 0x82, 0x21]);
        // At 4: RSTC; RTI
        c.pc = 0x10;
        b.rom.copy_within(0..6, 0x10);
        b.rom[..16].fill(0);
        b.rom[4..6].copy_from_slice(&[0x23, 0x3C]);
        while c.pc != 4 {
            c.step(&mut b);
        }
        assert!(c.vf && c.serving);
        // The second cycle of EN is the first that counts.
        assert_eq!(c.cycles(), 4 + 32 + 3);
        c.step(&mut b);
        assert!(!c.cf);
        c.step(&mut b);
        assert!(c.cf && !c.serving);
    }

    #[test]
    fn four_cycles_fill_the_serial_buffer_and_ask_for_one_interrupt() {
        // LI 15; TAS; EN 20h; five NOPs; TSA; TSTS
        let (mut c, mut b) = board(&[0x9F, 0x07, 0x3E, 0x20, 0, 0, 0, 0, 0, 0x17, 0x27]);
        c.run(&mut b, 6);
        assert_eq!((c.sf, c.sb), (false, 1));
        c.run(&mut b, 10);
        assert_eq!((c.sf, c.a, c.pending), (true, 0, SERIAL));
        c.run(&mut b, 11);
        assert_eq!((c.sf, c.st), (false, false));
    }

    #[test]
    fn the_external_interrupt_is_taken_once_for_each_falling_edge() {
        let (mut c, mut b) = board(&[0x3E, 0x04]);
        b.rom[0] = 0x3E;
        c.run(&mut b, 2);
        c.set_irq(true);
        c.set_irq(true);
        c.step(&mut b);
        assert_eq!(c.pc, 2);
        assert_eq!(c.pending, 0);
    }

    #[test]
    fn a_saved_chip_goes_on_the_same() {
        let (mut a, mut b) = board(&[0x9F, 0x05, 0x3E, 0x82, 0x08, 0x0A, 0xC4]);
        a.run(&mut b, 1_000);
        let mut io = StateIo::save();
        a.state(&mut io);
        let mut c = Cpu::new(Model::Mb8841);
        let mut io = StateIo::load(io.into_bytes());
        c.state(&mut io);
        assert_eq!(io.failed(), None);
        a.run(&mut b, 5_000);
        c.run(&mut b, 5_000);
        assert_eq!(a, c);
    }
}
