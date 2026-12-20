//! The block instructions: moves, comparisons, translation and I/O, once or until their count
//! register is 0.
//!
//! A repeated one stops between two turns for an interrupt or at the end of a run, with the program
//! counter on itself, and goes on from there. The first turn's start-up time is counted once.

use crate::{Bus, Cpu, PV, Z};

impl Cpu {
    /// Runs `turn` once, or until it says that the block is done (`start` cycles, and `each` for a
    /// turn). `once` takes `start + each` with its own `each`.
    #[inline(always)]
    fn block<B: Bus>(
        &mut self,
        bus: &mut B,
        repeat: bool,
        start: u64,
        each: u64,
        mut turn: impl FnMut(&mut Self, &mut B) -> bool,
    ) {
        if !self.repeating {
            self.cycles += start;
        }
        self.repeating = false;
        loop {
            self.cycles += each;
            if turn(self, bus) || !repeat {
                return;
            }
            if self.cycles >= self.until || self.wanted() != 0 {
                self.repeating = true;
                self.pc = self.pc.wrapping_sub(4);
                return;
            }
        }
    }

    /// Counts the count register down. Overflow says that it reached 0.
    #[inline(always)]
    fn counted(&mut self, r: u16) -> bool {
        let left = self.rw(r).wrapping_sub(1);
        self.set_rw(r, left);
        self.flags(PV, if left == 0 { PV } else { 0 });
        left == 0
    }

    #[inline(always)]
    fn move_by(&mut self, r: u16, by: u16) {
        self.set_rw(r, self.rw(r).wrapping_add(by));
    }

    /// `LDI`, `LDD`, `CPI`, `CPD`, `CPSI`, `CPSD` and their repeated forms, on bytes or words.
    pub(crate) fn strings<B: Bus, const WORD: bool>(&mut self, bus: &mut B, op: u16) {
        let word = self.next(bus);
        let (src, dst, r) = (op >> 4 & 15, word >> 4 & 15, word >> 8 & 15);
        let code = word & 15;
        let size = if WORD { 2u16 } else { 1 };
        let by = if op & 8 == 0 { size } else { size.wrapping_neg() };
        let read = |bus: &mut B, a: u16, at: u64| {
            if WORD { bus.read_word(a & !1, at) } else { u16::from(bus.read_byte(a, at)) }
        };
        match op & 7 {
            1 => self.block(bus, code & 8 == 0, 11, 9, |c, bus| {
                let v = read(bus, c.rw(src), c.cycles);
                let to = c.rw(dst);
                if WORD {
                    bus.write_word(to & !1, v, c.cycles);
                } else {
                    bus.write_byte(to, v as u8, c.cycles);
                }
                c.move_by(src, by);
                c.move_by(dst, by);
                c.counted(r)
            }),
            kind @ (0 | 2 | 4 | 6) => {
                let strings = kind & 2 != 0;
                let repeat = kind & 4 != 0;
                let each = if strings { 14 } else { 9 };
                self.block(bus, repeat, 11, each, |c, bus| {
                    let v = read(bus, c.rw(src), c.cycles);
                    let with = if strings {
                        let v = read(bus, c.rw(dst), c.cycles);
                        c.move_by(dst, by);
                        v
                    } else if WORD {
                        c.rw(dst)
                    } else {
                        u16::from(c.rb(dst))
                    };
                    if WORD {
                        c.sub16(with, v, false);
                    } else {
                        c.cmp8(with as u8, v as u8);
                    }
                    let found = c.condition(code);
                    c.flags(Z, if found { Z } else { 0 });
                    c.move_by(src, by);
                    c.counted(r) || found
                });
            }
            _ => self.cycles += 4,
        }
    }

    /// `TRIB`, `TRDB`, `TRTIB`, `TRTDB` and their repeated forms: bytes through a table.
    pub(crate) fn translate<B: Bus>(&mut self, bus: &mut B, op: u16) {
        let word = self.next(bus);
        let (dst, table, r) = (op >> 4 & 15, word >> 4 & 15, word >> 8 & 15);
        let by = if op & 8 == 0 { 1 } else { 0xFFFF };
        let test = op & 2 != 0;
        let repeat = op & 4 != 0;
        self.block(bus, repeat, 11, 14, |c, bus| {
            let a = c.rw(dst);
            let index = bus.read_byte(a, c.cycles);
            let v = bus.read_byte(c.rw(table).wrapping_add(u16::from(index)), c.cycles);
            c.set_rb(1, v);
            if !test {
                bus.write_byte(a, v, c.cycles);
            }
            c.move_by(dst, by);
            let done = c.counted(r);
            if test {
                c.flags(Z, if v == 0 { Z } else { 0 });
            }
            done || test && v != 0
        });
    }

    /// Operations 3A and 3B: `IN` and `OUT` with the port in the instruction, and the block I/O.
    pub(crate) fn port_block<B: Bus>(&mut self, bus: &mut B, op: u16) {
        if !self.privileged(bus, op) {
            return;
        }
        let word_wide = op & 0x100 != 0;
        let s = op >> 4 & 15;
        let special = op & 1 != 0;
        let word = self.next(bus);
        match op & 0xE {
            4 => {
                self.cycles += 12;
                if word_wide {
                    let v = bus.input(word, special, self.cycles);
                    self.set_rw(s, v);
                } else {
                    let v = bus.input_byte(word, special, self.cycles);
                    self.set_rb(s, v);
                }
            }
            6 => {
                self.cycles += 12;
                if word_wide {
                    bus.output(word, self.rw(s), special, self.cycles);
                } else {
                    bus.output_byte(word, self.rb(s), special, self.cycles);
                }
            }
            kind @ (0 | 2 | 8 | 0xA) => {
                let (dst, r) = (word >> 4 & 15, word >> 8 & 15);
                let size = if word_wide { 2u16 } else { 1 };
                let by = if kind & 8 == 0 { size } else { size.wrapping_neg() };
                let out = kind & 2 != 0;
                self.block(bus, word & 8 == 0, 11, 10, |c, bus| {
                    let (from, to, at) = (c.rw(s), c.rw(dst), c.cycles);
                    // The register that names the port stays.
                    match (out, word_wide) {
                        (false, true) => {
                            let v = bus.input(from, special, at);
                            bus.write_word(to & !1, v, at);
                        }
                        (false, false) => {
                            let v = bus.input_byte(from, special, at);
                            bus.write_byte(to, v, at);
                        }
                        (true, true) => {
                            let v = bus.read_word(from & !1, at);
                            bus.output(to, v, special, at);
                        }
                        (true, false) => {
                            let v = bus.read_byte(from, at);
                            bus.output_byte(to, v, special, at);
                        }
                    }
                    c.move_by(if out { s } else { dst }, by);
                    c.counted(r)
                });
            }
            _ => self.cycles += 4,
        }
    }
}
