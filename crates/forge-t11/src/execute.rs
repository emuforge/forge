//! The instructions.

use crate::{Bus, C, Cpu, N, T, V, Z, times};

/// Where an operand is.
#[derive(Clone, Copy)]
enum Place {
    Register(usize),
    Memory(u16),
}

/// The condition codes N and Z of a word.
#[inline(always)]
const fn nz(v: u16) -> u8 {
    (if v & 0x8000 != 0 { N } else { 0 }) | (if v == 0 { Z } else { 0 })
}

/// The condition codes N and Z of a byte.
#[inline(always)]
const fn nz8(v: u8) -> u8 {
    (if v & 0x80 != 0 { N } else { 0 }) | (if v == 0 { Z } else { 0 })
}

#[inline(always)]
const fn flag(on: bool, bit: u8) -> u8 {
    if on { bit } else { 0 }
}

/// An operation on one operand, for words and bytes, whose bits are in the low end of a word.
#[derive(Clone, Copy)]
enum One {
    Clr,
    Com,
    Inc,
    Dec,
    Neg,
    Adc,
    Sbc,
    Ror,
    Rol,
    Asr,
    Asl,
}

impl Cpu {
    /// Sets the condition codes that `mask` covers.
    #[inline(always)]
    fn codes(&mut self, mask: u8, v: u8) {
        self.psw = self.psw & !mask | v;
    }

    /// Finds the operand that the six bits `spec` name. `BYTE` ones move a register by 1, but
    /// for the stack pointer and the program counter.
    #[inline(always)]
    fn place<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, spec: u16) -> Place {
        let n = usize::from(spec & 7);
        let step = if BYTE && n < 6 { 1 } else { 2 };
        Place::Memory(match spec >> 3 & 7 {
            0 => return Place::Register(n),
            1 => self.r[n],
            2 => {
                let a = self.r[n];
                self.r[n] = a.wrapping_add(step);
                a
            }
            3 => {
                let a = self.r[n];
                self.r[n] = a.wrapping_add(2);
                bus.read_word(a & !1, self.cycles)
            }
            4 => {
                self.r[n] = self.r[n].wrapping_sub(step);
                self.r[n]
            }
            5 => {
                self.r[n] = self.r[n].wrapping_sub(2);
                bus.read_word(self.r[n] & !1, self.cycles)
            }
            6 => {
                let offset = self.fetch(bus);
                self.r[n].wrapping_add(offset)
            }
            _ => {
                let offset = self.fetch(bus);
                bus.read_word(self.r[n].wrapping_add(offset) & !1, self.cycles)
            }
        })
    }

    #[inline(always)]
    fn read<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, p: Place) -> u16 {
        match p {
            Place::Register(n) if BYTE => self.r[n] & 0xFF,
            Place::Register(n) => self.r[n],
            Place::Memory(a) if BYTE => u16::from(bus.read_byte(a, self.cycles)),
            Place::Memory(a) => bus.read_word(a & !1, self.cycles),
        }
    }

    /// Writes an operand. A byte leaves the other half of a register alone.
    #[inline(always)]
    fn write<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, p: Place, v: u16) {
        match p {
            Place::Register(n) if BYTE => self.r[n] = self.r[n] & 0xFF00 | v & 0xFF,
            Place::Register(n) => self.r[n] = v,
            Place::Memory(a) if BYTE => bus.write_byte(a, v as u8, self.cycles),
            Place::Memory(a) => bus.write_word(a & !1, v, self.cycles),
        }
    }

    /// The source operand of a double operand instruction, with its time.
    #[inline(always)]
    fn source<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, opcode: u16) -> u16 {
        let spec = opcode >> 6 & 0o77;
        let p = self.place::<B, BYTE>(bus, spec);
        let v = self.read::<B, BYTE>(bus, p);
        self.cycles += times::READ[usize::from(spec >> 3)];
        v
    }

    /// The time of a destination that is written, and of the operation.
    #[inline(always)]
    fn took(&mut self, opcode: u16) {
        self.cycles += times::BASE + times::WRITE[usize::from(opcode >> 3 & 7)];
    }

    /// The same for a destination that is only read.
    #[inline(always)]
    fn looked(&mut self, opcode: u16) {
        self.cycles += times::BASE + times::READ[usize::from(opcode >> 3 & 7)];
    }

    #[inline(always)]
    fn branch(&mut self, opcode: u16, when: bool) {
        if when {
            let offset = (opcode as u8 as i8 as i16 as u16) << 1;
            self.r[7] = self.r[7].wrapping_add(offset);
        }
        self.cycles += times::BASE;
    }

    /// Runs the instruction `opcode`, whose fetch is over.
    #[inline]
    pub(crate) fn execute<B: Bus>(&mut self, bus: &mut B, opcode: u16) {
        match opcode >> 12 {
            0o01 => self.mov::<B, false>(bus, opcode),
            0o11 => self.mov::<B, true>(bus, opcode),
            0o02 => self.cmp::<B, false>(bus, opcode),
            0o12 => self.cmp::<B, true>(bus, opcode),
            0o03 => self.logic::<B, false>(bus, opcode, |s, d| (s & d, false)),
            0o13 => self.logic::<B, true>(bus, opcode, |s, d| (s & d, false)),
            0o04 => self.logic::<B, false>(bus, opcode, |s, d| (!s & d, true)),
            0o14 => self.logic::<B, true>(bus, opcode, |s, d| (!s & d, true)),
            0o05 => self.logic::<B, false>(bus, opcode, |s, d| (s | d, true)),
            0o15 => self.logic::<B, true>(bus, opcode, |s, d| (s | d, true)),
            0o06 => {
                let s = self.source::<B, false>(bus, opcode);
                let p = self.place::<B, false>(bus, opcode);
                let d = self.read::<B, false>(bus, p);
                let (v, carry) = d.overflowing_add(s);
                let over = (!(s ^ d) & (s ^ v)) & 0x8000 != 0;
                self.codes(0xF, nz(v) | flag(over, V) | flag(carry, C));
                self.write::<B, false>(bus, p, v);
                self.took(opcode);
            }
            0o16 => {
                let s = self.source::<B, false>(bus, opcode);
                let p = self.place::<B, false>(bus, opcode);
                let d = self.read::<B, false>(bus, p);
                let (v, borrow) = d.overflowing_sub(s);
                let over = ((s ^ d) & (d ^ v)) & 0x8000 != 0;
                self.codes(0xF, nz(v) | flag(over, V) | flag(borrow, C));
                self.write::<B, false>(bus, p, v);
                self.took(opcode);
            }
            0o00 | 0o10 => self.single(bus, opcode),
            0o07 => match opcode >> 9 & 7 {
                4 => {
                    let s = self.r[usize::from(opcode >> 6 & 7)];
                    let p = self.place::<B, false>(bus, opcode);
                    let v = self.read::<B, false>(bus, p) ^ s;
                    self.codes(N | Z | V, nz(v));
                    self.write::<B, false>(bus, p, v);
                    self.took(opcode);
                }
                7 => {
                    let n = usize::from(opcode >> 6 & 7);
                    self.r[n] = self.r[n].wrapping_sub(1);
                    if self.r[n] != 0 {
                        self.r[7] = self.r[7].wrapping_sub((opcode & 0o77) << 1);
                    }
                    self.cycles += times::SOB;
                }
                _ => self.trap(bus, 0o10),
            },
            _ => self.trap(bus, 0o10),
        }
    }

    #[inline(always)]
    fn mov<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, opcode: u16) {
        let v = self.source::<B, BYTE>(bus, opcode);
        let p = self.place::<B, BYTE>(bus, opcode);
        if BYTE {
            self.codes(N | Z | V, nz8(v as u8));
            if let Place::Register(n) = p {
                // The sign fills the register.
                self.r[n] = v as u8 as i8 as u16;
            } else {
                self.write::<B, true>(bus, p, v);
            }
        } else {
            self.codes(N | Z | V, nz(v));
            self.write::<B, false>(bus, p, v);
        }
        self.took(opcode);
    }

    #[inline(always)]
    fn cmp<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, opcode: u16) {
        let s = self.source::<B, BYTE>(bus, opcode);
        let p = self.place::<B, BYTE>(bus, opcode);
        let d = self.read::<B, BYTE>(bus, p);
        // The operands as the high bits of words: one rule for both sizes.
        let up = if BYTE { 8 } else { 0 };
        let (s, d) = (s << up, d << up);
        let (v, borrow) = s.overflowing_sub(d);
        let over = ((s ^ d) & (s ^ v)) & 0x8000 != 0;
        self.codes(0xF, nz(v) | flag(over, V) | flag(borrow, C));
        self.looked(opcode);
    }

    /// `BIT`, `BIC` and `BIS`: `f` gives the result, and whether it is written.
    #[inline(always)]
    fn logic<B: Bus, const BYTE: bool>(
        &mut self,
        bus: &mut B,
        opcode: u16,
        f: impl Fn(u16, u16) -> (u16, bool),
    ) {
        let s = self.source::<B, BYTE>(bus, opcode);
        let p = self.place::<B, BYTE>(bus, opcode);
        let d = self.read::<B, BYTE>(bus, p);
        let (v, written) = f(s, d);
        self.codes(N | Z | V, if BYTE { nz8(v as u8) } else { nz(v) });
        if written {
            self.write::<B, BYTE>(bus, p, v);
            self.took(opcode);
        } else {
            self.looked(opcode);
        }
    }

    /// The opcodes whose top digit is 0 but for bit 15: branches, single operands and the rest.
    fn single<B: Bus>(&mut self, bus: &mut B, opcode: u16) {
        let p = self.psw;
        let (c, v, z, n) = (p & C != 0, p & V != 0, p & Z != 0, p & N != 0);
        match opcode >> 8 {
            0x00 => self.control(bus, opcode),
            0x01 => self.branch(opcode, true),
            0x02 => self.branch(opcode, !z),
            0x03 => self.branch(opcode, z),
            0x04 => self.branch(opcode, n == v),
            0x05 => self.branch(opcode, n != v),
            0x06 => self.branch(opcode, !z && n == v),
            0x07 => self.branch(opcode, z || n != v),
            0x80 => self.branch(opcode, !n),
            0x81 => self.branch(opcode, n),
            0x82 => self.branch(opcode, !c && !z),
            0x83 => self.branch(opcode, c || z),
            0x84 => self.branch(opcode, !v),
            0x85 => self.branch(opcode, v),
            0x86 => self.branch(opcode, !c),
            0x87 => self.branch(opcode, c),
            0x88 => self.trap(bus, 0o30),
            0x89 => self.trap(bus, 0o34),
            0x08 | 0x09 => self.jsr(bus, opcode),
            _ if opcode & 0x8000 == 0 => match opcode >> 6 {
                0o050 => self.one::<B, false>(bus, opcode, One::Clr),
                0o051 => self.one::<B, false>(bus, opcode, One::Com),
                0o052 => self.one::<B, false>(bus, opcode, One::Inc),
                0o053 => self.one::<B, false>(bus, opcode, One::Dec),
                0o054 => self.one::<B, false>(bus, opcode, One::Neg),
                0o055 => self.one::<B, false>(bus, opcode, One::Adc),
                0o056 => self.one::<B, false>(bus, opcode, One::Sbc),
                0o057 => self.tst::<B, false>(bus, opcode),
                0o060 => self.one::<B, false>(bus, opcode, One::Ror),
                0o061 => self.one::<B, false>(bus, opcode, One::Rol),
                0o062 => self.one::<B, false>(bus, opcode, One::Asr),
                0o063 => self.one::<B, false>(bus, opcode, One::Asl),
                0o067 => {
                    let p = self.place::<B, false>(bus, opcode);
                    let _ = self.read::<B, false>(bus, p);
                    self.codes(Z | V, flag(!n, Z));
                    self.write::<B, false>(bus, p, if n { 0xFFFF } else { 0 });
                    self.took(opcode);
                }
                _ => self.trap(bus, 0o10),
            },
            _ => match opcode >> 6 & 0o777 {
                0o050 => self.one::<B, true>(bus, opcode, One::Clr),
                0o051 => self.one::<B, true>(bus, opcode, One::Com),
                0o052 => self.one::<B, true>(bus, opcode, One::Inc),
                0o053 => self.one::<B, true>(bus, opcode, One::Dec),
                0o054 => self.one::<B, true>(bus, opcode, One::Neg),
                0o055 => self.one::<B, true>(bus, opcode, One::Adc),
                0o056 => self.one::<B, true>(bus, opcode, One::Sbc),
                0o057 => self.tst::<B, true>(bus, opcode),
                0o060 => self.one::<B, true>(bus, opcode, One::Ror),
                0o061 => self.one::<B, true>(bus, opcode, One::Rol),
                0o062 => self.one::<B, true>(bus, opcode, One::Asr),
                0o063 => self.one::<B, true>(bus, opcode, One::Asl),
                0o064 => {
                    let p = self.place::<B, true>(bus, opcode);
                    let v = self.read::<B, true>(bus, p) as u8;
                    // The trace bit cannot be set this way.
                    self.psw = self.psw & T | v & !T;
                    self.cycles += times::MTPS + times::READ[usize::from(opcode >> 3 & 7)];
                }
                0o067 => {
                    let v = self.psw;
                    let p = self.place::<B, true>(bus, opcode);
                    self.codes(N | Z | V, nz8(v));
                    if let Place::Register(n) = p {
                        self.r[n] = v as i8 as u16;
                    } else {
                        self.write::<B, true>(bus, p, u16::from(v));
                    }
                    self.took(opcode);
                }
                _ => self.trap(bus, 0o10),
            },
        }
    }

    /// Opcodes 000000 to 000377.
    fn control<B: Bus>(&mut self, bus: &mut B, opcode: u16) {
        match opcode {
            0o000 => self.halt(bus),
            0o001 => {
                self.waiting = true;
                self.cycles += times::BASE;
            }
            0o002 | 0o006 => {
                let pc = self.pop(bus) & !1;
                self.psw = self.pop(bus) as u8;
                self.r[7] = pc;
                if opcode == 0o002 {
                    // After RTI the trace trap comes at once, after RTT an instruction later.
                    self.trace = self.psw & T != 0;
                    self.cycles += times::RTI;
                } else {
                    self.cycles += times::RTT;
                }
            }
            0o003 => self.trap(bus, 0o14),
            0o004 => self.trap(bus, 0o20),
            0o005 => {
                bus.clear(self.cycles);
                self.cycles += times::RESET;
            }
            0o007 => {
                // The processor's type: 4 is the T-11.
                self.r[0] = 4;
                self.cycles += times::BASE;
            }
            0o100..=0o177 => {
                let mode = usize::from(opcode >> 3 & 7);
                if let Place::Memory(a) = self.place::<B, false>(bus, opcode) {
                    self.r[7] = a & !1;
                    self.cycles += times::JMP[mode];
                } else {
                    self.trap(bus, 4);
                }
            }
            0o200..=0o207 => {
                let n = usize::from(opcode & 7);
                self.r[7] = self.r[n];
                self.r[n] = self.pop(bus);
                self.r[7] &= !1;
                self.cycles += times::RTS;
            }
            0o240..=0o277 => {
                let bits = opcode as u8 & 0xF;
                if opcode & 0o20 != 0 {
                    self.psw |= bits;
                } else {
                    self.psw &= !bits;
                }
                self.cycles += times::FLAGS;
            }
            0o300..=0o377 => {
                let p = self.place::<B, false>(bus, opcode);
                let v = self.read::<B, false>(bus, p).swap_bytes();
                self.codes(0xF, nz8(v as u8));
                self.write::<B, false>(bus, p, v);
                self.took(opcode);
            }
            _ => self.trap(bus, 0o10),
        }
    }

    fn jsr<B: Bus>(&mut self, bus: &mut B, opcode: u16) {
        let mode = usize::from(opcode >> 3 & 7);
        if let Place::Memory(a) = self.place::<B, false>(bus, opcode) {
            let n = usize::from(opcode >> 6 & 7);
            self.push(bus, self.r[n]);
            self.r[n] = self.r[7];
            self.r[7] = a & !1;
            self.cycles += times::JSR[mode];
        } else {
            self.trap(bus, 4);
        }
    }

    #[inline(always)]
    fn tst<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, opcode: u16) {
        let p = self.place::<B, BYTE>(bus, opcode);
        let v = self.read::<B, BYTE>(bus, p);
        self.codes(0xF, if BYTE { nz8(v as u8) } else { nz(v) });
        self.looked(opcode);
    }

    #[inline(always)]
    fn one<B: Bus, const BYTE: bool>(&mut self, bus: &mut B, opcode: u16, op: One) {
        let p = self.place::<B, BYTE>(bus, opcode);
        let old = self.read::<B, BYTE>(bus, p);
        let (mask, top) = if BYTE { (0xFF, 0x80) } else { (0xFFFF, 0x8000) };
        let carry = self.psw & C;
        let c = u16::from(carry);
        // The result, V and C. Shifts have V where N and C differ.
        let (v, over, out) = match op {
            One::Clr => (0, Some(false), false),
            One::Com => (!old, Some(false), true),
            One::Inc => (old.wrapping_add(1), Some(old == top - 1), carry != 0),
            One::Dec => (old.wrapping_sub(1), Some(old == top), carry != 0),
            One::Neg => (old.wrapping_neg(), Some(old == top), old != 0),
            One::Adc => {
                (old.wrapping_add(c), Some(old == top - 1 && c == 1), old == mask && c == 1)
            }
            One::Sbc => (old.wrapping_sub(c), Some(old == top && c == 1), old == 0 && c == 1),
            One::Ror => (old >> 1 | if c == 1 { top } else { 0 }, None, old & 1 != 0),
            One::Rol => (old << 1 | c, None, old & top != 0),
            One::Asr => (old >> 1 | old & top, None, old & 1 != 0),
            One::Asl => (old << 1, None, old & top != 0),
        };
        let v = v & mask;
        let sign = v & top != 0;
        let over = over.unwrap_or(sign != out);
        self.codes(0xF, flag(sign, N) | flag(v == 0, Z) | flag(over, V) | flag(out, C));
        self.write::<B, BYTE>(bus, p, v);
        self.took(opcode);
    }
}
