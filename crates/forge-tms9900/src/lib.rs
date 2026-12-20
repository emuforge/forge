//! TI's TMS9900 family on 8-bit buses: the TMS9980A and the TMS9995.
//!
//! The sixteen registers are words in RAM at the workspace pointer. Single bits go in and out through
//! the communications register unit (CRU), which has addresses of its own. Sources: TI's data manuals
//! of the TMS9900, the TMS9980A and the TMS9995. `README.md` has the limits.
#![forbid(unsafe_code)]

mod state;
#[cfg(test)]
mod tests;

/// The status register's bits.
pub mod st {
    /// Greater, without signs.
    pub const LGT: u16 = 0x8000;
    /// Greater, with signs.
    pub const AGT: u16 = 0x4000;
    /// Equal.
    pub const EQ: u16 = 0x2000;
    /// Carry.
    pub const C: u16 = 0x1000;
    /// Overflow.
    pub const OV: u16 = 0x0800;
    /// Odd parity of a byte.
    pub const OP: u16 = 0x0400;
    /// An `XOP` runs.
    pub const X: u16 = 0x0200;
}
use st::{AGT, C, EQ, LGT, OP, OV, X};

/// No interrupt is asked for.
pub const NONE: u8 = 16;

/// What the processor is connected to. `at` is the cycle count when the instruction began.
pub trait Bus {
    /// Reads a byte.
    fn read(&mut self, address: u16, at: u64) -> u8;
    /// Writes a byte.
    fn write(&mut self, address: u16, value: u8, at: u64);
    /// Reads the CRU's bit `bit`, counted in bits.
    fn bit_in(&mut self, bit: u16, at: u64) -> bool;
    /// Writes the CRU's bit `bit`.
    fn bit_out(&mut self, bit: u16, value: bool, at: u64);
    /// The level that the interrupt pins ask for, or [`NONE`].
    fn level(&mut self, at: u64) -> u8;
    /// The first cycle from `at` where [`Bus::level`] can change by itself.
    fn next_level(&mut self, at: u64) -> u64 {
        at
    }
    /// An instruction for the machine: `IDLE` is 2, `RSET` 3, `CKON` 5, `CKOF` 6 and `LREX` 7.
    fn external(&mut self, _code: u8, _at: u64) {}
}

/// Which chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// 14 address lines, and the TMS9900's cycles with two more for each word.
    Tms9980a,
    /// 256 bytes of RAM, a timer, signed products and quotients, and fewer cycles.
    Tms9995,
}

/// The processor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cpu {
    variant: Variant,
    /// The workspace pointer, the program counter and the status.
    pub wp: u16,
    /// See [`Cpu::wp`].
    pub pc: u16,
    /// See [`Cpu::wp`].
    pub st: u16,
    /// `IDLE` waits.
    pub idle: bool,
    cycles: u64,
    /// The instruction after a change of workspaces cannot be interrupted.
    held: bool,
    /// The TMS9995's RAM, its flags, and its timer: start, count, and the part of a count.
    ram: [u8; 256],
    flags: u16,
    start: u16,
    count: u16,
    part: u32,
}

/// An operand: a word or a byte in memory.
#[derive(Clone, Copy)]
struct Place(u16);

impl Cpu {
    /// A processor before its reset.
    #[must_use]
    pub const fn new(variant: Variant) -> Self {
        Self {
            variant,
            wp: 0,
            pc: 0,
            st: 0,
            idle: false,
            cycles: 0,
            held: false,
            ram: [0; 256],
            flags: 0,
            start: 0,
            count: 0,
            part: 0,
        }
    }

    const fn is_9995(&self) -> bool {
        matches!(self.variant, Variant::Tms9995)
    }

    /// The cycles since power on: a 9980A's clocks, and four clocks each of a 9995.
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Sets the cycles.
    pub const fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// Adds cycles that the machine made the processor wait.
    pub const fn wait(&mut self, cycles: u64) {
        self.cycles += cycles;
    }

    /// The reset pin.
    pub fn reset(&mut self, bus: &mut impl Bus) {
        (self.idle, self.held, self.flags) = (false, true, 0);
        self.start = 0;
        self.st = 0;
        self.wp = self.get(bus, 0);
        self.pc = self.get(bus, 2) & self.mask();
        self.spend(if self.is_9995() { 14 } else { 26 });
    }

    const fn mask(&self) -> u16 {
        if self.is_9995() { 0xFFFE } else { 0x3FFE }
    }

    const fn spend(&mut self, cycles: u32) {
        self.cycles += cycles as u64;
    }

    /// Where the TMS9995's own RAM has the address.
    const fn inside(&self, address: u16) -> bool {
        self.is_9995() && matches!(address, 0xF000..=0xF0FB | 0xFFFC..=0xFFFF)
    }

    fn byte(&mut self, bus: &mut impl Bus, address: u16) -> u8 {
        if self.is_9995() {
            if self.inside(address) {
                return self.ram[usize::from(address & 0xFF)];
            }
            if let 0xFFFA | 0xFFFB = address {
                return self.count.to_be_bytes()[usize::from(address & 1)];
            }
            self.spend(1);
        }
        bus.read(if self.is_9995() { address } else { address & 0x3FFF }, self.cycles)
    }

    fn set_byte(&mut self, bus: &mut impl Bus, address: u16, value: u8) {
        if self.is_9995() {
            if self.inside(address) {
                self.ram[usize::from(address & 0xFF)] = value;
                return;
            }
            self.spend(1);
        }
        bus.write(if self.is_9995() { address } else { address & 0x3FFF }, value, self.cycles);
    }

    /// Reads a word. The cycles of an instruction count one for each word, so the second byte is
    /// what it takes more.
    fn get(&mut self, bus: &mut impl Bus, address: u16) -> u16 {
        let address = address & 0xFFFE;
        let word = u16::from_be_bytes([self.byte(bus, address), self.byte(bus, address | 1)]);
        self.second_byte(address);
        word
    }

    fn put(&mut self, bus: &mut impl Bus, address: u16, value: u16) {
        let address = address & 0xFFFE;
        if self.is_9995() && address == 0xFFFA {
            (self.start, self.count) = (value, value);
            return;
        }
        let [high, low] = value.to_be_bytes();
        self.set_byte(bus, address, high);
        self.set_byte(bus, address | 1, low);
        self.second_byte(address);
    }

    fn second_byte(&mut self, address: u16) {
        if !self.is_9995() {
            self.spend(2);
        } else if !self.inside(address) && address != 0xFFFA {
            self.cycles -= 1;
        }
    }

    const fn at_register(&self, n: u16) -> u16 {
        self.wp.wrapping_add(n * 2)
    }

    fn register(&mut self, bus: &mut impl Bus, n: u16) -> u16 {
        self.get(bus, self.at_register(n))
    }

    fn set_register(&mut self, bus: &mut impl Bus, n: u16, value: u16) {
        self.put(bus, self.at_register(n), value);
    }

    fn fetch(&mut self, bus: &mut impl Bus) -> u16 {
        let word = self.get(bus, self.pc);
        self.pc = self.pc.wrapping_add(2);
        word
    }

    /// Finds an operand from its six bits.
    fn place(&mut self, bus: &mut impl Bus, bits: u16, byte: bool) -> Place {
        let (way, n) = (bits >> 4 & 3, bits & 15);
        let quick = self.is_9995();
        match way {
            0 => Place(self.at_register(n)),
            1 => {
                self.spend(if quick { 1 } else { 4 });
                Place(self.register(bus, n))
            }
            2 => {
                let word = self.fetch(bus);
                if n == 0 {
                    self.spend(if quick { 1 } else { 8 });
                    Place(word)
                } else {
                    self.spend(if quick { 3 } else { 8 });
                    Place(word.wrapping_add(self.register(bus, n)))
                }
            }
            _ => {
                let at = self.register(bus, n);
                self.set_register(bus, n, at.wrapping_add(if byte { 1 } else { 2 }));
                self.spend(match (quick, byte) {
                    (true, _) => 3,
                    (_, true) => 6,
                    _ => 8,
                });
                Place(at)
            }
        }
    }

    /// Reads an operand; a byte comes in the upper half.
    fn load(&mut self, bus: &mut impl Bus, p: Place, byte: bool) -> u16 {
        if !byte {
            return self.get(bus, p.0);
        }
        if self.is_9995() {
            // A byte takes its one access, which the instruction's cycles have.
            let before = self.cycles;
            let v = self.byte(bus, p.0);
            self.cycles = before;
            return u16::from(v) << 8;
        }
        self.spend(2);
        u16::from(self.byte(bus, p.0)) << 8
    }

    fn store(&mut self, bus: &mut impl Bus, p: Place, byte: bool, value: u16) {
        if !byte {
            self.put(bus, p.0, value);
            return;
        }
        if self.is_9995() {
            let before = self.cycles;
            self.set_byte(bus, p.0, value.to_be_bytes()[0]);
            self.cycles = before;
            return;
        }
        self.spend(2);
        self.set_byte(bus, p.0, value.to_be_bytes()[0]);
    }

    fn flag(&mut self, bit: u16, on: bool) {
        self.st = if on { self.st | bit } else { self.st & !bit };
    }

    /// Compares two words.
    fn compare(&mut self, a: u16, b: u16) {
        self.flag(LGT, a > b);
        self.flag(AGT, a.cast_signed() > b.cast_signed());
        self.flag(EQ, a == b);
    }

    fn result(&mut self, value: u16, byte: bool) {
        self.compare(value, 0);
        if byte {
            self.flag(OP, (value >> 8).count_ones() & 1 != 0);
        }
    }

    fn add(&mut self, a: u16, b: u16) -> u16 {
        let (sum, carry) = a.overflowing_add(b);
        self.flag(C, carry);
        self.flag(OV, (a ^ sum) & (b ^ sum) & 0x8000 != 0);
        sum
    }

    fn subtract(&mut self, a: u16, b: u16) -> u16 {
        let rest = a.wrapping_sub(b);
        self.flag(C, a >= b);
        self.flag(OV, (a ^ b) & (a ^ rest) & 0x8000 != 0);
        rest
    }

    /// Changes the workspace and the program to the pair at `vector`.
    fn switch(&mut self, bus: &mut impl Bus, vector: u16) {
        let (wp, pc, st) = (self.wp, self.pc, self.st);
        self.wp = self.get(bus, vector) & 0xFFFE;
        self.set_register(bus, 15, st);
        self.set_register(bus, 14, pc);
        self.set_register(bus, 13, wp);
        self.pc = self.get(bus, vector.wrapping_add(2)) & self.mask();
    }

    /// The CRU's bits: the address that register 12 has, in bits.
    fn base(&mut self, bus: &mut impl Bus) -> u16 {
        let r = self.register(bus, 12);
        if self.is_9995() { r >> 1 } else { r >> 1 & 0xFFF }
    }

    fn bit_in(&mut self, bus: &mut impl Bus, bit: u16) -> bool {
        if self.is_9995() && bit & 0x7FF0 == 0x0F70 {
            return self.flags >> (bit & 15) & 1 != 0;
        }
        let bit = if self.is_9995() { bit & 0x7FFF } else { bit & 0x7FF };
        bus.bit_in(bit, self.cycles)
    }

    fn bit_out(&mut self, bus: &mut impl Bus, bit: u16, value: bool) {
        if self.is_9995() && bit & 0x7FF0 == 0x0F70 {
            let n = bit & 15;
            // Five of the flags say what the pins and the timer ask for.
            if !matches!(n, 2..=4) {
                self.flags = self.flags & !(1 << n) | u16::from(value) << n;
            }
            return;
        }
        let bit = if self.is_9995() { bit & 0x7FFF } else { bit & 0x7FF };
        bus.bit_out(bit, value, self.cycles);
    }

    /// The timer of the TMS9995 counts every fourth cycle.
    fn tick(&mut self, cycles: u64) {
        if self.flags & 3 != 2 || self.start == 0 {
            return;
        }
        self.part += cycles as u32;
        while self.part >= 4 {
            self.part -= 4;
            self.count = self.count.wrapping_sub(1);
            if self.count == 0 {
                self.count = self.start;
                self.flags |= 8;
            }
        }
    }

    /// Runs whole instructions until `until`.
    pub fn run(&mut self, bus: &mut impl Bus, until: u64) {
        while self.cycles < until {
            if self.idle && self.flags & 2 == 0 {
                let at = self.cycles;
                if bus.level(at) == NONE {
                    let next = bus.next_level(at).clamp(at + 1, until);
                    // It looks at its pins every other cycle.
                    self.cycles = at + (next - at).next_multiple_of(2);
                    continue;
                }
            }
            self.step(bus);
        }
    }

    /// Runs an instruction, or takes an interrupt.
    pub fn step(&mut self, bus: &mut impl Bus) {
        let before = self.cycles;
        if !std::mem::take(&mut self.held) && self.interrupt(bus) {
            self.tick(self.cycles - before);
            return;
        }
        if self.idle {
            self.spend(2);
        } else {
            let op = self.fetch(bus);
            self.execute(bus, op);
        }
        self.tick(self.cycles - before);
    }

    fn interrupt(&mut self, bus: &mut impl Bus) -> bool {
        let mut level = bus.level(self.cycles);
        if self.is_9995() && self.flags & 8 != 0 {
            level = level.min(3);
        }
        if level > (self.st & 15) as u8 {
            return false;
        }
        if level == 3 && self.is_9995() {
            self.flags &= !8;
        }
        self.idle = false;
        self.switch(bus, u16::from(level) * 4);
        self.st = u16::from(level.saturating_sub(1));
        // The TMS9995 has an instruction less to wait for.
        self.held = true;
        self.spend(if self.is_9995() { 14 } else { 22 });
        true
    }

    fn execute(&mut self, bus: &mut impl Bus, op: u16) {
        match op {
            0x4000.. => self.two(bus, op),
            0x2000..0x4000 => self.one_register(bus, op),
            0x1000..0x2000 => self.jump(bus, op),
            0x0800..0x0C00 => self.shift(bus, op),
            0x0400..0x0800 => self.single(bus, op),
            0x0200..0x0400 => self.control(bus, op),
            0x0180..0x0200 if self.is_9995() => self.signed(bus, op),
            0x0080..0x00A0 if self.is_9995() => {
                let value = self.register(bus, op & 15);
                if op & 0x10 == 0 {
                    self.st = value;
                    self.spend(5);
                } else {
                    self.wp = value & 0xFFFE;
                    self.spend(4);
                }
            }
            // Other codes do nothing.
            _ => self.spend(6),
        }
    }

    /// Two operands in memory.
    fn two(&mut self, bus: &mut impl Bus, op: u16) {
        let byte = op & 0x1000 != 0;
        let from = self.place(bus, op & 0x3F, byte);
        let a = self.load(bus, from, byte);
        let to = self.place(bus, op >> 6 & 0x3F, byte);
        let quick = self.is_9995();
        self.spend(if !quick {
            14
        } else if op >> 13 == 6 {
            3
        } else {
            4
        });
        // The TMS9995 does not read what a move overwrites.
        let b = if op >> 13 == 6 && quick { 0 } else { self.load(bus, to, byte) };
        let value = match op >> 13 {
            2 => b & !a,
            3 => self.subtract(b, a),
            4 => {
                self.compare(a, b);
                if byte {
                    self.flag(OP, (a >> 8).count_ones() & 1 != 0);
                }
                return;
            }
            5 => self.add(a, b),
            6 => a,
            _ => a | b,
        };
        self.result(value, byte);
        self.store(bus, to, byte, value);
    }

    /// An operand in memory and one in a register, or a count.
    fn one_register(&mut self, bus: &mut impl Bus, op: u16) {
        let quick = self.is_9995();
        let n = op >> 6 & 15;
        let few = matches!(op >> 10, 0xC | 0xD) && (1..=8).contains(&n);
        let from = self.place(bus, op & 0x3F, few);
        match op >> 10 {
            0x8 | 0x9 => {
                let a = self.load(bus, from, false);
                let b = self.register(bus, n);
                let b = if op & 0x400 == 0 { b } else { !b };
                self.flag(EQ, a & b == a);
                self.spend(if quick { 4 } else { 14 });
            }
            0xA => {
                let a = self.load(bus, from, false);
                let value = self.register(bus, n) ^ a;
                self.result(value, false);
                self.set_register(bus, n, value);
                self.spend(if quick { 4 } else { 14 });
            }
            0xB => {
                self.switch(bus, 0x40 + n * 4);
                self.set_register(bus, 11, from.0);
                self.flag(X, true);
                self.held = true;
                self.spend(if quick { 15 } else { 36 });
            }
            0xC => self.bits_out(bus, from, n, few),
            0xD => self.bits_in(bus, from, n, few),
            0xE => {
                let a = self.load(bus, from, false);
                let product = u32::from(a) * u32::from(self.register(bus, n));
                self.set_register(bus, n, (product >> 16) as u16);
                self.set_register(bus, n + 1, product as u16);
                self.spend(if quick { 23 } else { 52 });
            }
            _ => {
                let a = self.load(bus, from, false);
                let high = self.register(bus, n);
                if a <= high {
                    self.flag(OV, true);
                    self.spend(if quick { 6 } else { 16 });
                    return;
                }
                let whole = u32::from(high) << 16 | u32::from(self.register(bus, n + 1));
                let (part, rest) = (whole / u32::from(a), whole % u32::from(a));
                self.flag(OV, false);
                self.set_register(bus, n, part as u16);
                self.set_register(bus, n + 1, rest as u16);
                // Each bit of the quotient that is zero takes two cycles less.
                self.spend(if quick { 28 } else { 92 + part.count_ones() * 2 });
            }
        }
    }

    fn bits_out(&mut self, bus: &mut impl Bus, from: Place, n: u16, few: bool) {
        let count = if n == 0 { 16 } else { n };
        let value = self.load(bus, from, few);
        self.compare(value, 0);
        if few {
            self.flag(OP, (value >> 8).count_ones() & 1 != 0);
        }
        let bits = if few { value >> 8 } else { value };
        let base = self.base(bus);
        for i in 0..count {
            self.bit_out(bus, base.wrapping_add(i), bits >> i & 1 != 0);
        }
        self.spend(if self.is_9995() { 9 } else { 20 } + 2 * u32::from(count));
    }

    fn bits_in(&mut self, bus: &mut impl Bus, to: Place, n: u16, few: bool) {
        let count = if n == 0 { 16 } else { n };
        let base = self.base(bus);
        let mut value = 0;
        for i in 0..count {
            value |= u16::from(self.bit_in(bus, base.wrapping_add(i))) << i;
        }
        let value = if few { value << 8 } else { value };
        self.compare(value, 0);
        if few {
            self.flag(OP, (value >> 8).count_ones() & 1 != 0);
        }
        self.store(bus, to, few, value);
        self.spend(match (self.is_9995(), n) {
            (true, 1..=8) => 19 + u32::from(n),
            (true, _) => 27 + u32::from(count),
            (_, 0) => 60,
            (_, 1..=7) => 42,
            (_, 8) => 44,
            _ => 58,
        });
    }

    fn jump(&mut self, bus: &mut impl Bus, op: u16) {
        let by = (op as u8).cast_signed();
        let is = |bits: u16| self.st & bits != 0;
        let taken = match op >> 8 & 15 {
            0 => true,
            1 => !is(AGT | EQ),
            2 => !is(LGT) || is(EQ),
            3 => is(EQ),
            4 => is(LGT | EQ),
            5 => is(AGT),
            6 => !is(EQ),
            7 => !is(C),
            8 => is(C),
            9 => !is(OV),
            0xA => !is(LGT | EQ),
            0xB => is(LGT) && !is(EQ),
            0xC => is(OP),
            n => {
                let bit = self.base(bus).wrapping_add_signed(i16::from(by));
                if n == 0xF {
                    let on = self.bit_in(bus, bit);
                    self.flag(EQ, on);
                } else {
                    self.bit_out(bus, bit, n == 0xD);
                }
                self.spend(if self.is_9995() { 8 } else { 12 });
                return;
            }
        };
        if taken {
            self.pc = self.pc.wrapping_add_signed(i16::from(by) * 2);
        }
        self.spend(if self.is_9995() { 3 } else { 8 + u32::from(taken) * 2 });
    }

    fn shift(&mut self, bus: &mut impl Bus, op: u16) {
        let n = op & 15;
        let mut count = op >> 4 & 15;
        let by_register = count == 0;
        if by_register {
            count = self.register(bus, 0) & 15;
            count = if count == 0 { 16 } else { count };
        }
        let was = self.register(bus, n);
        let wide = u32::from(was);
        let (value, carry) = match op >> 8 & 3 {
            0 => {
                let v = i32::from(was.cast_signed());
                ((v >> count) as u16, v >> (count - 1) & 1 != 0)
            }
            1 => ((wide >> count) as u16, wide >> (count - 1) & 1 != 0),
            2 => {
                // The sign has to stay the same all the way.
                let left = (wide << count) as u16;
                let top = u32::MAX << (31 - count);
                let signs = (wide << 16) & top;
                self.flag(OV, signs != 0 && signs != top);
                (left, wide << count & 0x1_0000 != 0)
            }
            _ => {
                let v = was.rotate_right(u32::from(count));
                (v, v & 0x8000 != 0)
            }
        };
        self.flag(C, carry);
        self.result(value, false);
        self.set_register(bus, n, value);
        let count = u32::from(count);
        self.spend(match (self.is_9995(), by_register) {
            (true, true) => 7 + count,
            (true, false) => 5 + count,
            (_, true) => 20 + 2 * count,
            (_, false) => 12 + 2 * count,
        });
    }

    /// One operand in memory.
    fn single(&mut self, bus: &mut impl Bus, op: u16) {
        let at = self.place(bus, op & 0x3F, false);
        let quick = self.is_9995();
        let cost = |slow: u32, fast: u32| if quick { fast } else { slow };
        match op >> 6 & 15 {
            0x0 => {
                self.switch(bus, at.0);
                self.held = true;
                self.spend(cost(26, 11));
            }
            0x1 => {
                self.pc = at.0 & 0xFFFE;
                self.spend(cost(8, 3));
            }
            0x2 => {
                let op = self.load(bus, at, false);
                self.spend(cost(8, 2));
                self.execute(bus, op);
            }
            0x3 | 0xC => {
                // The TMS9900 reads the word that it overwrites.
                if !quick {
                    self.load(bus, at, false);
                }
                self.store(bus, at, false, if op & 0x200 != 0 { 0xFFFF } else { 0 });
                self.spend(cost(10, 3));
            }
            0xA => {
                self.set_register(bus, 11, self.pc);
                self.pc = at.0 & 0xFFFE;
                self.spend(cost(12, 5));
            }
            0xB => {
                let v = self.load(bus, at, false);
                self.store(bus, at, false, v.swap_bytes());
                self.spend(cost(10, 13));
            }
            n => {
                let v = self.load(bus, at, false);
                let value = match n {
                    0x4 => self.subtract(0, v),
                    0x5 => !v,
                    0x6 => self.add(v, 1),
                    0x7 => self.add(v, 2),
                    0x8 => self.add(v, 0xFFFF),
                    0x9 => self.add(v, 0xFFFE),
                    _ => {
                        // ABS compares what was there, and writes only what changes.
                        self.compare(v, 0);
                        self.flag(OV, v == 0x8000);
                        self.flag(C, false);
                        if v & 0x8000 == 0 {
                            self.spend(cost(12, 3));
                            return;
                        }
                        self.store(bus, at, false, v.wrapping_neg());
                        self.spend(cost(14, 3));
                        return;
                    }
                };
                self.result(value, false);
                self.store(bus, at, false, value);
                self.spend(if n == 4 { cost(12, 3) } else { cost(10, 3) });
            }
        }
    }

    fn control(&mut self, bus: &mut impl Bus, op: u16) {
        let quick = self.is_9995();
        let cost = |slow: u32, fast: u32| if quick { fast } else { slow };
        let n = op & 15;
        match op >> 5 & 15 {
            0x0 => {
                let value = self.fetch(bus);
                self.result(value, false);
                self.set_register(bus, n, value);
                self.spend(cost(12, 3));
            }
            k @ 0x1..=0x3 => {
                let a = self.register(bus, n);
                let b = self.fetch(bus);
                let value = match k {
                    1 => self.add(a, b),
                    2 => a & b,
                    _ => a | b,
                };
                self.result(value, false);
                self.set_register(bus, n, value);
                self.spend(cost(14, 4));
            }
            0x4 => {
                let a = self.register(bus, n);
                let b = self.fetch(bus);
                self.compare(a, b);
                self.spend(cost(14, 4));
            }
            0x5 | 0x6 => {
                let value = if op & 0x40 == 0 { self.wp } else { self.st };
                self.set_register(bus, n, value);
                self.spend(cost(8, 3));
            }
            0x7 => {
                self.wp = self.fetch(bus) & 0xFFFE;
                self.spend(cost(10, 4));
            }
            0x8 => {
                let value = self.fetch(bus);
                self.st = self.st & !15 | value & 15;
                self.spend(cost(16, 5));
            }
            0xC => {
                self.st = self.register(bus, 15);
                self.pc = self.register(bus, 14) & 0xFFFE;
                self.wp = self.register(bus, 13) & 0xFFFE;
                self.spend(cost(14, 6));
            }
            code => {
                match code {
                    0xA => self.idle = true,
                    0xB => self.st &= !15,
                    _ => {}
                }
                bus.external((code & 7) as u8, self.cycles);
                self.spend(cost(12, 7));
            }
        }
    }

    /// `DIVS` and `MPYS`, with the registers 0 and 1.
    fn signed(&mut self, bus: &mut impl Bus, op: u16) {
        let at = self.place(bus, op & 0x3F, false);
        let a = i32::from(self.load(bus, at, false).cast_signed());
        let high = self.register(bus, 0);
        if op & 0x40 != 0 {
            let product = i32::from(high.cast_signed()) * a;
            self.set_register(bus, 0, (product >> 16) as u16);
            self.set_register(bus, 1, product as u16);
            self.flag(LGT, product != 0);
            self.flag(AGT, product > 0);
            self.flag(EQ, product == 0);
            self.spend(25);
            return;
        }
        let whole = (u32::from(high) << 16 | u32::from(self.register(bus, 1))).cast_signed();
        let part = whole.checked_div(a).and_then(|q| i16::try_from(q).ok());
        self.flag(OV, part.is_none());
        let Some(part) = part else {
            self.spend(10);
            return;
        };
        self.set_register(bus, 0, part.cast_unsigned());
        self.set_register(bus, 1, (whole % a) as u16);
        self.result(part.cast_unsigned(), false);
        self.spend(33);
    }
}
