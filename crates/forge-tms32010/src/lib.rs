//! Texas Instruments' TMS32010 (1983) and TMS320C15: a 16-bit signal processor with a 32-bit
//! accumulator, a multiplier, 4K words of program and a small data RAM of its own.
//!
//! Written from what TI's *TMS32010 User's Guide* says of the instructions and their times. A
//! cycle here is the chip's instruction cycle, four of its clocks.
//!
//! The two chips differ in their data RAM alone: [`Tms32010::new`] takes its size, 144 words or
//! 256.

#![forbid(unsafe_code)]

use forge_state::{StateIo, Stateful};

/// Words of data RAM in a TMS32010.
pub const RAM_32010: usize = 144;
/// Words of data RAM in a TMS320C15.
pub const RAM_320C15: usize = 256;

/// What is connected to the chip.
pub trait Bus {
    /// Reads port `port`, 0 to 7.
    fn input(&mut self, port: u8) -> u16;
    /// Writes port `port`, 0 to 7.
    fn output(&mut self, port: u8, v: u16);
    /// Whether the BIO pin is low, which `BIOZ` branches on.
    fn bio(&mut self) -> bool;
    /// Whether the INT pin is low.
    fn interrupt(&mut self) -> bool;
    /// Writes word `a` of the program, where that is RAM.
    fn write_program(&mut self, _a: u16, _v: u16) {}
}

/// The processor with its data RAM and its program.
#[derive(Clone, Debug)]
pub struct Tms32010 {
    program: Box<[u16; 0x1000]>,
    ram: [u16; 256],
    words: usize,
    /// The next instruction's address.
    pub pc: u16,
    /// The return addresses, the last one first.
    pub stack: [u16; 4],
    /// The accumulator.
    pub acc: i32,
    /// The product, and the multiplicand.
    pub p: i32,
    /// The multiplicand.
    pub t: u16,
    /// The auxiliary registers.
    pub ar: [u16; 2],
    /// Which auxiliary register indirect addresses use.
    pub arp: bool,
    /// The upper half of the data RAM is the direct addresses' page.
    pub dp: bool,
    /// An addition overflowed.
    pub ov: bool,
    /// Additions that overflow stay at the limit.
    pub ovm: bool,
    /// Interrupts are off.
    pub intm: bool,
    /// The instruction just run holds back an interrupt: `EINT`, or a multiplication.
    held: bool,
    /// Cycles since power on.
    pub cycles: u64,
}

impl Tms32010 {
    /// The chip after a reset, with `words` words of data RAM. A program shorter than 4K words is
    /// followed by `$FFFF`.
    #[must_use]
    pub fn new(program: &[u16], words: usize) -> Self {
        let mut rom = Box::new([0xFFFF; 0x1000]);
        let n = program.len().min(rom.len());
        rom[..n].copy_from_slice(&program[..n]);
        Self {
            program: rom,
            ram: [0; 256],
            words: words.min(256),
            pc: 0,
            stack: [0; 4],
            acc: 0,
            p: 0,
            t: 0,
            ar: [0; 2],
            arp: false,
            dp: false,
            ov: false,
            ovm: false,
            intm: true,
            held: false,
            cycles: 0,
        }
    }

    /// The RS pin: the program starts at 0 with interrupts off. The registers keep what they had.
    pub fn reset(&mut self) {
        self.pc = 0;
        self.intm = true;
        self.held = false;
    }

    /// The data RAM.
    #[must_use]
    pub fn ram(&self) -> &[u16] {
        &self.ram[..self.words]
    }

    /// The status register as `SST` stores it.
    #[must_use]
    pub const fn status(&self) -> u16 {
        (self.ov as u16) << 15
            | (self.ovm as u16) << 14
            | (self.intm as u16) << 13
            | 0x1EFE
            | (self.arp as u16) << 8
            | self.dp as u16
    }

    /// Runs one instruction, or takes an interrupt, and gives its cycles.
    #[inline]
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        let cycles = if !self.intm && !std::mem::take(&mut self.held) && bus.interrupt() {
            self.intm = true;
            self.push(self.pc);
            self.pc = 2;
            2
        } else {
            let op = self.next();
            self.execute(op, bus)
        };
        self.cycles += u64::from(cycles);
        cycles
    }

    #[inline(always)]
    fn next(&mut self) -> u16 {
        let v = self.program[usize::from(self.pc & 0xFFF)];
        self.pc = (self.pc + 1) & 0xFFF;
        v
    }

    fn push(&mut self, v: u16) {
        let [a, b, c, _] = self.stack;
        self.stack = [v & 0xFFF, a, b, c];
    }

    fn pop(&mut self) -> u16 {
        let [v, a, b, c] = self.stack;
        self.stack = [a, b, c, c];
        v
    }

    /// The data address of `op`. The auxiliary register changes after it was used, and only its
    /// lower nine bits count.
    #[inline(always)]
    fn address(&mut self, op: u16) -> u8 {
        if op & 0x80 == 0 {
            return (op & 0x7F) as u8 | u8::from(self.dp) << 7;
        }
        let n = usize::from(self.arp);
        let r = self.ar[n];
        self.step_ar(n, op);
        if op & 0x08 == 0 {
            self.arp = op & 1 != 0;
        }
        r as u8
    }

    #[inline(always)]
    fn step_ar(&mut self, n: usize, op: u16) {
        let r = self.ar[n];
        let changed = match op & 0x30 {
            0x20 => r.wrapping_add(1),
            0x10 => r.wrapping_sub(1),
            _ => return,
        };
        self.ar[n] = r & 0xFE00 | changed & 0x1FF;
    }

    #[inline(always)]
    fn at(&self, a: u8) -> u16 {
        if usize::from(a) < self.words { self.ram[usize::from(a)] } else { 0 }
    }

    #[inline(always)]
    fn store(&mut self, a: u8, v: u16) {
        if usize::from(a) < self.words {
            self.ram[usize::from(a)] = v;
        }
    }

    #[inline(always)]
    fn read(&mut self, op: u16) -> u16 {
        let a = self.address(op);
        self.at(a)
    }

    #[inline(always)]
    fn sum(&mut self, (v, over): (i32, bool)) {
        self.acc = v;
        if over {
            self.ov = true;
            if self.ovm {
                // The sum has the wrong sign.
                self.acc = if v < 0 { i32::MAX } else { i32::MIN };
            }
        }
    }

    #[inline(always)]
    fn add(&mut self, v: i32) {
        self.sum(self.acc.overflowing_add(v));
    }

    #[inline(always)]
    fn sub(&mut self, v: i32) {
        self.sum(self.acc.overflowing_sub(v));
    }

    fn jump(&mut self, taken: bool) -> u32 {
        let to = self.next();
        if taken {
            self.pc = to & 0xFFF;
        }
        2
    }

    #[inline(always)]
    fn multiply(&mut self, v: i16) {
        self.p = i32::from(self.t as i16) * i32::from(v);
        self.held = true;
    }

    fn execute(&mut self, op: u16, bus: &mut impl Bus) -> u32 {
        let shifted = |v: u16| i32::from(v as i16) << (op >> 8 & 15);
        match op >> 8 {
            // ADD, SUB, LAC
            0x00..=0x0F => {
                let v = self.read(op);
                self.add(shifted(v));
            }
            0x10..=0x1F => {
                let v = self.read(op);
                self.sub(shifted(v));
            }
            0x20..=0x2F => self.acc = shifted(self.read(op)),
            // SAR: a register that is its own address is stored as it is after its change.
            0x30 | 0x31 => {
                let a = self.address(op);
                self.store(a, self.ar[usize::from(op >> 8 & 1)]);
            }
            // LAR: what is loaded wins over the change.
            0x38 | 0x39 => {
                let v = self.read(op);
                self.ar[usize::from(op >> 8 & 1)] = v;
            }
            // IN, OUT
            0x40..=0x47 => {
                let a = self.address(op);
                let v = bus.input((op >> 8 & 7) as u8);
                self.store(a, v);
                return 2;
            }
            0x48..=0x4F => {
                let v = self.read(op);
                bus.output((op >> 8 & 7) as u8, v);
                return 2;
            }
            // SACL, SACH
            0x50 => {
                let a = self.address(op);
                self.store(a, self.acc as u16);
            }
            0x58..=0x5F => {
                let a = self.address(op);
                self.store(a, ((self.acc << (op >> 8 & 7)) >> 16) as u16);
            }
            // ADDH, ADDS, SUBH, SUBS
            0x60 => {
                let v = self.read(op);
                self.add(i32::from(v) << 16);
            }
            0x61 => {
                let v = self.read(op);
                self.add(i32::from(v));
            }
            0x62 => {
                let v = self.read(op);
                self.sub(i32::from(v) << 16);
            }
            0x63 => {
                let v = self.read(op);
                self.sub(i32::from(v));
            }
            // SUBC, a division's step
            0x64 => {
                let v = i32::from(self.read(op)) << 15;
                let (rest, over) = self.acc.overflowing_sub(v);
                self.ov |= over;
                self.acc = if rest >= 0 { (rest << 1) + 1 } else { self.acc << 1 };
            }
            // ZALH, ZALS
            0x65 => self.acc = i32::from(self.read(op)) << 16,
            0x66 => self.acc = i32::from(self.read(op)),
            // TBLR, TBLW: the program counter goes over the stack, whose last entry is lost.
            0x67 | 0x7D => {
                let word = self.acc as u16 & 0xFFF;
                let a = self.address(op);
                if op >> 8 == 0x67 {
                    self.store(a, self.program[usize::from(word)]);
                } else {
                    bus.write_program(word, self.at(a));
                }
                self.stack[3] = self.stack[2];
                return 3;
            }
            // MAR, with LARP
            0x68 => {
                self.address(op);
            }
            // DMOV
            0x69 => {
                let a = self.address(op);
                self.store(a.wrapping_add(1), self.at(a));
            }
            // LT, LTD, LTA
            0x6A => self.t = self.read(op),
            0x6B => {
                let a = self.address(op);
                self.t = self.at(a);
                self.store(a.wrapping_add(1), self.t);
                self.add(self.p);
            }
            0x6C => {
                self.t = self.read(op);
                self.add(self.p);
            }
            // MPY
            0x6D => {
                let v = self.read(op);
                self.multiply(v as i16);
            }
            // LDPK, LDP
            0x6E => self.dp = op & 1 != 0,
            0x6F => self.dp = self.read(op) & 1 != 0,
            // LARK
            0x70 | 0x71 => self.ar[usize::from(op >> 8 & 1)] = op & 0xFF,
            // XOR, AND, OR: the upper half counts as 0.
            0x78 => self.acc ^= i32::from(self.read(op)),
            0x79 => self.acc &= i32::from(self.read(op)),
            0x7A => self.acc |= i32::from(self.read(op)),
            // LST leaves the interrupts as they are, and its own address's ARP loses.
            0x7B => {
                let v = self.read(op);
                self.ov = v & 0x8000 != 0;
                self.ovm = v & 0x4000 != 0;
                self.arp = v & 0x0100 != 0;
                self.dp = v & 1 != 0;
            }
            // SST stores in the upper page.
            0x7C => {
                let v = self.status();
                let a = if op & 0x80 == 0 { op as u8 | 0x80 } else { self.address(op) };
                self.store(a, v);
            }
            // LACK
            0x7E => self.acc = i32::from(op & 0xFF),
            0x7F => return self.control(op),
            // MPYK, with thirteen bits
            0x80..=0x9F => self.multiply((op << 3) as i16 >> 3),
            // BANZ
            0xF4 => {
                let n = usize::from(self.arp);
                let taken = self.ar[n] & 0x1FF != 0;
                self.step_ar(n, 0x10);
                return self.jump(taken);
            }
            // BV
            0xF5 => {
                let taken = std::mem::take(&mut self.ov);
                return self.jump(taken);
            }
            // BIOZ
            0xF6 => {
                let taken = bus.bio();
                return self.jump(taken);
            }
            // CALL
            0xF8 => {
                let to = self.next();
                self.push(self.pc);
                self.pc = to & 0xFFF;
                return 2;
            }
            // B, BLZ, BLEZ, BGZ, BGEZ, BNZ, BZ
            0xF9 => return self.jump(true),
            0xFA => return self.jump(self.acc < 0),
            0xFB => return self.jump(self.acc <= 0),
            0xFC => return self.jump(self.acc > 0),
            0xFD => return self.jump(self.acc >= 0),
            0xFE => return self.jump(self.acc != 0),
            0xFF => return self.jump(self.acc == 0),
            _ => {}
        }
        1
    }

    /// The instructions without an operand.
    fn control(&mut self, op: u16) -> u32 {
        match op & 0xFF {
            0x81 => self.intm = true,
            0x82 => {
                self.intm = false;
                self.held = true;
            }
            // ABS
            0x88 => {
                if self.acc < 0 {
                    self.acc =
                        if self.ovm { self.acc.saturating_neg() } else { self.acc.wrapping_neg() };
                }
            }
            0x89 => self.acc = 0,
            0x8A => self.ovm = false,
            0x8B => self.ovm = true,
            // CALA, RET
            0x8C => {
                self.push(self.pc);
                self.pc = self.acc as u16 & 0xFFF;
                return 2;
            }
            0x8D => {
                self.pc = self.pop();
                return 2;
            }
            // PAC, APAC, SPAC
            0x8E => self.acc = self.p,
            0x8F => self.add(self.p),
            0x90 => self.sub(self.p),
            // PUSH, POP
            0x9C => {
                self.push(self.acc as u16);
                return 2;
            }
            0x9D => {
                self.acc = i32::from(self.pop());
                return 2;
            }
            _ => {}
        }
        1
    }
}

impl Stateful for Tms32010 {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"T320", 1, |io, _| {
            self.ram.state(io);
            self.pc.state(io);
            self.stack.state(io);
            self.acc.state(io);
            self.p.state(io);
            self.t.state(io);
            self.ar.state(io);
            self.arp.state(io);
            self.dp.state(io);
            self.ov.state(io);
            self.ovm.state(io);
            self.intm.state(io);
            self.held.state(io);
            self.cycles.state(io);
            if io.loading() {
                self.pc &= 0xFFF;
            }
        });
    }
}

#[cfg(test)]
mod tests;
