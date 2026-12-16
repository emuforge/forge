//! The instructions: the bus cycles of each, in the chip's order, and what they do.
//!
//! An instruction is made of machine cycles (the manual, "CPU Timing" and the M-cycle and
//! T-state counts of every instruction in its chapter "Z80 Instruction Description"):
//!
//! - an opcode fetch, 4 T-states, sometimes 5 or 6 with internal ones after it: [`Cpu::fetch_opcode`];
//! - a memory read or write, 3 T-states, sometimes with internal ones after it: [`Cpu::read`],
//!   [`Cpu::write`];
//! - an I/O read or write, 4 T-states with its automatic wait: [`Cpu::input`], [`Cpu::output`];
//! - internal T-states, which only move the time.
//!
//! The internal T-states sit where SingleStepTests' z80 set shows them, which agrees with the
//! manual's counts per M-cycle. MEMPTR's value after each instruction is the one in that set, and
//! z80test's z80memptr checks it on hardware.
//!
//! `IDX` selects the register that stands for HL: 0 for HL, 1 for IX (after `DD`), 2 for IY (after
//! `FD`). With 1 or 2, H and L are IXH and IXL (or IYH and IYL), and `(HL)` is `(IX+d)`, except
//! that an instruction that uses `(IX+d)` uses the real H and L (Young, 3.2).

use crate::alu::{SZXY, SZXYP, parity};
use crate::flag::{C, H, N, PV, S, X, Y, Z};
use crate::{Bus, Cpu};

impl Cpu {
    /// An opcode fetch: an M1 cycle of 4 T-states that counts in R (Young, 6.1).
    #[inline(always)]
    pub(crate) fn fetch_opcode(&mut self, bus: &mut impl Bus) -> u8 {
        let op = bus.fetch(self.pc, self.cycles + 1);
        self.pc = self.pc.wrapping_add(1);
        if self.waits {
            self.cycles += u64::from(bus.refresh(self.cycles + 3));
        }
        self.cycles += 4;
        self.count_refresh(1);
        op
    }

    /// A memory read, 3 T-states.
    #[inline(always)]
    pub(crate) fn read(&mut self, bus: &mut impl Bus, address: u16) -> u8 {
        let value = bus.read(address, self.cycles + 1);
        self.cycles += 3;
        if self.waits {
            self.cycles += u64::from(bus.memory_waits());
        }
        value
    }

    /// A memory write, 3 T-states.
    #[inline(always)]
    pub(crate) fn write(&mut self, bus: &mut impl Bus, address: u16, value: u8) {
        bus.write(address, value, self.cycles + 1);
        self.cycles += 3;
        if self.waits {
            self.cycles += u64::from(bus.memory_waits());
        }
    }

    /// An I/O read, 4 T-states with the automatic wait (the manual, "Input or Output Cycles").
    #[inline(always)]
    fn input(&mut self, bus: &mut impl Bus, port: u16) -> u8 {
        let value = bus.input(port, self.cycles + 2);
        self.cycles += 4;
        value
    }

    /// An I/O write, 4 T-states with the automatic wait, and the waits that the device asks for
    /// with `/WAIT` after it (the manual, "Input or Output Cycles": the CPU samples `/WAIT` in
    /// the automatic wait and adds wait states while it is low).
    #[inline(always)]
    fn output(&mut self, bus: &mut impl Bus, port: u16, value: u8) {
        let waits = bus.output(port, value, self.cycles + 2);
        self.cycles += 4 + u64::from(waits);
    }

    /// The byte after the opcode, read at PC.
    #[inline(always)]
    fn immediate(&mut self, bus: &mut impl Bus) -> u8 {
        let value = self.read(bus, self.pc);
        self.pc = self.pc.wrapping_add(1);
        value
    }

    /// Two bytes after the opcode, low first.
    #[inline(always)]
    fn immediate16(&mut self, bus: &mut impl Bus) -> u16 {
        let low = self.immediate(bus);
        let high = self.immediate(bus);
        u16::from_le_bytes([low, high])
    }

    /// Pushes a word: the high byte first, at SP − 1 (the manual, `PUSH qq`).
    #[inline(always)]
    pub(crate) fn push(&mut self, bus: &mut impl Bus, value: u16) {
        let [low, high] = value.to_le_bytes();
        self.sp = self.sp.wrapping_sub(1);
        self.write(bus, self.sp, high);
        self.sp = self.sp.wrapping_sub(1);
        self.write(bus, self.sp, low);
    }

    /// Pops a word: the low byte first.
    #[inline(always)]
    fn pop(&mut self, bus: &mut impl Bus) -> u16 {
        let low = self.read(bus, self.sp);
        self.sp = self.sp.wrapping_add(1);
        let high = self.read(bus, self.sp);
        self.sp = self.sp.wrapping_add(1);
        u16::from_le_bytes([low, high])
    }

    /// HL, IX or IY.
    #[inline(always)]
    fn index<const IDX: u8>(&self) -> u16 {
        match IDX {
            0 => self.hl,
            1 => self.ix,
            _ => self.iy,
        }
    }

    /// Sets HL, IX or IY.
    #[inline(always)]
    fn set_index<const IDX: u8>(&mut self, value: u16) {
        match IDX {
            0 => self.hl = value,
            1 => self.ix = value,
            _ => self.iy = value,
        }
    }

    /// The register of an opcode's 3-bit field: B, C, D, E, H, L, -, A. H and L are IXH and IXL
    /// with `IDX` 1 (Young, 3.2). Field 6, `(HL)`, is not a register.
    #[inline(always)]
    fn reg<const IDX: u8>(&self, field: u8) -> u8 {
        match field & 7 {
            0 => (self.bc >> 8) as u8,
            1 => self.bc as u8,
            2 => (self.de >> 8) as u8,
            3 => self.de as u8,
            4 => (self.index::<IDX>() >> 8) as u8,
            5 => self.index::<IDX>() as u8,
            _ => self.a,
        }
    }

    /// Sets the register of an opcode's 3-bit field, as [`Cpu::reg`] reads it.
    #[inline(always)]
    fn set_reg<const IDX: u8>(&mut self, field: u8, value: u8) {
        let value16 = u16::from(value);
        match field & 7 {
            0 => self.bc = (self.bc & 0x00FF) | value16 << 8,
            1 => self.bc = (self.bc & 0xFF00) | value16,
            2 => self.de = (self.de & 0x00FF) | value16 << 8,
            3 => self.de = (self.de & 0xFF00) | value16,
            4 => self.set_index::<IDX>((self.index::<IDX>() & 0x00FF) | value16 << 8),
            5 => self.set_index::<IDX>((self.index::<IDX>() & 0xFF00) | value16),
            _ => self.a = value,
        }
    }

    /// The register pair of an opcode's bits 4 and 5: BC, DE, HL (or IX, IY), SP.
    #[inline(always)]
    fn pair<const IDX: u8>(&self, field: u8) -> u16 {
        match field & 3 {
            0 => self.bc,
            1 => self.de,
            2 => self.index::<IDX>(),
            _ => self.sp,
        }
    }

    /// Sets the register pair of an opcode's bits 4 and 5.
    #[inline(always)]
    fn set_pair<const IDX: u8>(&mut self, field: u8, value: u16) {
        match field & 3 {
            0 => self.bc = value,
            1 => self.de = value,
            2 => self.set_index::<IDX>(value),
            _ => self.sp = value,
        }
    }

    /// The address of `(HL)`, or of `(IX+d)`: the displacement is read, then 5 internal
    /// T-states add it, and MEMPTR takes the address (Young, 4.1).
    #[inline(always)]
    fn address<const IDX: u8>(&mut self, bus: &mut impl Bus) -> u16 {
        if IDX == 0 {
            return self.hl;
        }
        let displacement = self.immediate(bus) as i8;
        self.cycles += 5;
        let address = self.index::<IDX>().wrapping_add_signed(i16::from(displacement));
        self.wz = address;
        address
    }

    /// The condition of an opcode's bits 3 to 5: NZ, Z, NC, C, PO, PE, P, M.
    #[inline(always)]
    fn condition(&self, field: u8) -> bool {
        let f = self.f;
        match field & 7 {
            0 => f & Z == 0,
            1 => f & Z != 0,
            2 => f & C == 0,
            3 => f & C != 0,
            4 => f & PV == 0,
            5 => f & PV != 0,
            6 => f & S == 0,
            _ => f & S != 0,
        }
    }

    /// A relative jump: 5 internal T-states, and MEMPTR takes the target.
    #[inline(always)]
    fn jump_relative(&mut self, displacement: u8) {
        self.cycles += 5;
        self.pc = self.pc.wrapping_add_signed(i16::from(displacement as i8));
        self.wz = self.pc;
    }

    /// An instruction without a prefix, or with `DD` or `FD` (`IDX`), whose opcode was fetched.
    /// `q` is the previous instruction's Q.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn execute<const IDX: u8>(&mut self, bus: &mut impl Bus, op: u8, q: u8) {
        match op {
            0x00 => {}
            // LD rr,nn
            0x01 | 0x11 | 0x21 | 0x31 => {
                let value = self.immediate16(bus);
                self.set_pair::<IDX>(op >> 4, value);
            }
            // LD (BC),A and LD (DE),A: MEMPTR is A and the low byte of the address + 1.
            0x02 | 0x12 => {
                let address = if op == 0x02 { self.bc } else { self.de };
                self.write(bus, address, self.a);
                self.wz = u16::from(self.a) << 8 | (address.wrapping_add(1) & 0xFF);
            }
            // LD A,(BC) and LD A,(DE): MEMPTR is the address + 1.
            0x0A | 0x1A => {
                let address = if op == 0x0A { self.bc } else { self.de };
                self.a = self.read(bus, address);
                self.wz = address.wrapping_add(1);
            }
            // INC rr and DEC rr: the opcode fetch takes 6 T-states.
            0x03 | 0x13 | 0x23 | 0x33 => {
                self.cycles += 2;
                let value = self.pair::<IDX>(op >> 4).wrapping_add(1);
                self.set_pair::<IDX>(op >> 4, value);
            }
            0x0B | 0x1B | 0x2B | 0x3B => {
                self.cycles += 2;
                let value = self.pair::<IDX>(op >> 4).wrapping_sub(1);
                self.set_pair::<IDX>(op >> 4, value);
            }
            // INC (HL) and DEC (HL): the read has an internal T-state after it.
            0x34 | 0x35 => {
                let address = self.address::<IDX>(bus);
                let value = self.read(bus, address);
                self.cycles += 1;
                let result = if op == 0x34 { self.inc8(value) } else { self.dec8(value) };
                self.write(bus, address, result);
            }
            // INC r and DEC r
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x3C => {
                let result = self.inc8(self.reg::<IDX>(op >> 3));
                self.set_reg::<IDX>(op >> 3, result);
            }
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x3D => {
                let result = self.dec8(self.reg::<IDX>(op >> 3));
                self.set_reg::<IDX>(op >> 3, result);
            }
            // LD (HL),n. With (IX+d), n is read before the address is added, in 2 internal
            // T-states after it.
            0x36 => {
                if IDX == 0 {
                    let value = self.immediate(bus);
                    self.write(bus, self.hl, value);
                } else {
                    let displacement = self.immediate(bus) as i8;
                    let value = self.immediate(bus);
                    self.cycles += 2;
                    let address = self.index::<IDX>().wrapping_add_signed(i16::from(displacement));
                    self.wz = address;
                    self.write(bus, address, value);
                }
            }
            // LD r,n
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x3E => {
                let value = self.immediate(bus);
                self.set_reg::<IDX>(op >> 3, value);
            }
            // RLCA, RRCA, RLA, RRA
            0x07 | 0x0F | 0x17 | 0x1F => self.rotate_a(op >> 3),
            0x08 => {
                let af = u16::from(self.a) << 8 | u16::from(self.f);
                [self.a, self.f] = self.af_alt.to_be_bytes();
                self.af_alt = af;
            }
            // ADD HL,rr: 7 internal T-states. MEMPTR is HL + 1 (Young, 4.1).
            0x09 | 0x19 | 0x29 | 0x39 => {
                let left = self.index::<IDX>();
                let result = self.add16(left, self.pair::<IDX>(op >> 4));
                self.set_index::<IDX>(result);
                self.wz = left.wrapping_add(1);
                self.cycles += 7;
            }
            // DJNZ: the opcode fetch takes 5 T-states.
            0x10 => {
                self.cycles += 1;
                let displacement = self.immediate(bus);
                let b = ((self.bc >> 8) as u8).wrapping_sub(1);
                self.bc = (self.bc & 0x00FF) | u16::from(b) << 8;
                if b != 0 {
                    self.jump_relative(displacement);
                }
            }
            0x18 => {
                let displacement = self.immediate(bus);
                self.jump_relative(displacement);
            }
            // JR NZ, Z, NC, C
            0x20 | 0x28 | 0x30 | 0x38 => {
                let displacement = self.immediate(bus);
                if self.condition((op >> 3) & 3) {
                    self.jump_relative(displacement);
                }
            }
            // LD (nn),HL and LD HL,(nn): MEMPTR is nn + 1.
            0x22 => {
                let address = self.immediate16(bus);
                let [low, high] = self.index::<IDX>().to_le_bytes();
                self.write(bus, address, low);
                self.write(bus, address.wrapping_add(1), high);
                self.wz = address.wrapping_add(1);
            }
            0x2A => {
                let address = self.immediate16(bus);
                let low = self.read(bus, address);
                let high = self.read(bus, address.wrapping_add(1));
                self.set_index::<IDX>(u16::from_le_bytes([low, high]));
                self.wz = address.wrapping_add(1);
            }
            0x27 => self.daa(),
            // CPL: H and N set; flags 3 and 5 from the new A.
            0x2F => {
                self.a = !self.a;
                self.set_f((self.f & (S | Z | PV | C)) | H | N | (self.a & (X | Y)));
            }
            // LD (nn),A: MEMPTR is A and the low byte of nn + 1. LD A,(nn): nn + 1.
            0x32 => {
                let address = self.immediate16(bus);
                self.write(bus, address, self.a);
                self.wz = u16::from(self.a) << 8 | (address.wrapping_add(1) & 0xFF);
            }
            0x3A => {
                let address = self.immediate16(bus);
                self.a = self.read(bus, address);
                self.wz = address.wrapping_add(1);
            }
            // SCF and CCF. After DD or FD, the prefix was the instruction before, and it wrote no
            // flags (Banks, "SCF/CCF", the 2026 update).
            0x37 | 0x3F => self.scf_ccf(op == 0x3F, if IDX == 0 { q } else { 0 }),
            // HALT: PC stays after it, and NOPs run until an interrupt (the manual, "HALT
            // Exit"); the address pushed then is the one after HALT (Young, 5.4).
            0x76 => self.halted = true,
            // LD r,(HL) and LD (HL),r use the real H and L with (IX+d).
            0x46 | 0x4E | 0x56 | 0x5E | 0x66 | 0x6E | 0x7E => {
                let address = self.address::<IDX>(bus);
                let value = self.read(bus, address);
                self.set_reg::<0>(op >> 3, value);
            }
            0x70..=0x75 | 0x77 => {
                let address = self.address::<IDX>(bus);
                self.write(bus, address, self.reg::<0>(op));
            }
            // LD r,r'
            0x40..=0x7F => {
                let value = self.reg::<IDX>(op);
                self.set_reg::<IDX>(op >> 3, value);
            }
            // ALU A,(HL) and ALU A,r
            0x86 | 0x8E | 0x96 | 0x9E | 0xA6 | 0xAE | 0xB6 | 0xBE => {
                let address = self.address::<IDX>(bus);
                let value = self.read(bus, address);
                self.alu(op >> 3, value);
            }
            0x80..=0xBF => self.alu(op >> 3, self.reg::<IDX>(op)),
            // RET cc: the opcode fetch takes 5 T-states.
            0xC0 | 0xC8 | 0xD0 | 0xD8 | 0xE0 | 0xE8 | 0xF0 | 0xF8 => {
                self.cycles += 1;
                if self.condition(op >> 3) {
                    self.pc = self.pop(bus);
                    self.wz = self.pc;
                }
            }
            // POP rr. POP AF writes no Q (Banks, "SCF/CCF").
            0xC1 | 0xD1 | 0xE1 => {
                let value = self.pop(bus);
                self.set_pair::<IDX>(op >> 4, value);
            }
            0xF1 => [self.a, self.f] = self.pop(bus).to_be_bytes(),
            // JP cc,nn and JP nn: MEMPTR is nn whether or not it jumps.
            0xC2 | 0xCA | 0xD2 | 0xDA | 0xE2 | 0xEA | 0xF2 | 0xFA => {
                let address = self.immediate16(bus);
                self.wz = address;
                if self.condition(op >> 3) {
                    self.pc = address;
                }
            }
            0xC3 => {
                self.pc = self.immediate16(bus);
                self.wz = self.pc;
            }
            // CALL cc,nn and CALL nn: the high byte of nn is read in 4 T-states when it calls.
            0xC4 | 0xCC | 0xD4 | 0xDC | 0xE4 | 0xEC | 0xF4 | 0xFC | 0xCD => {
                let address = self.immediate16(bus);
                self.wz = address;
                if op == 0xCD || self.condition(op >> 3) {
                    self.cycles += 1;
                    self.push(bus, self.pc);
                    self.pc = address;
                }
            }
            // PUSH rr: the opcode fetch takes 5 T-states.
            0xC5 | 0xD5 | 0xE5 => {
                self.cycles += 1;
                let value = self.pair::<IDX>(op >> 4);
                self.push(bus, value);
            }
            0xF5 => {
                self.cycles += 1;
                self.push(bus, u16::from(self.a) << 8 | u16::from(self.f));
            }
            // ALU A,n
            0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                let value = self.immediate(bus);
                self.alu(op >> 3, value);
            }
            // RST p: the opcode fetch takes 5 T-states.
            0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                self.cycles += 1;
                self.push(bus, self.pc);
                self.pc = u16::from(op & 0x38);
                self.wz = self.pc;
            }
            0xC9 => {
                self.pc = self.pop(bus);
                self.wz = self.pc;
            }
            0xCB => {
                if IDX == 0 {
                    self.cb_prefixed(bus);
                } else {
                    self.index_cb::<IDX>(bus);
                }
            }
            // OUT (n),A: the port is A × 256 + n (Young, 4.4); MEMPTR is A and the low byte of
            // n + 1.
            0xD3 => {
                let low = self.immediate(bus);
                let port = u16::from(self.a) << 8 | u16::from(low);
                self.output(bus, port, self.a);
                self.wz = u16::from(self.a) << 8 | u16::from(low.wrapping_add(1));
            }
            // IN A,(n): MEMPTR is the port + 1.
            0xDB => {
                let low = self.immediate(bus);
                let port = u16::from(self.a) << 8 | u16::from(low);
                self.a = self.input(bus, port);
                self.wz = port.wrapping_add(1);
            }
            0xD9 => {
                std::mem::swap(&mut self.bc, &mut self.bc_alt);
                std::mem::swap(&mut self.de, &mut self.de_alt);
                std::mem::swap(&mut self.hl, &mut self.hl_alt);
            }
            0xDD => self.index_prefixed(bus, 1),
            // EX (SP),HL: read low and high, an internal T-state, write high and low, and 2
            // internal T-states. MEMPTR is the new HL.
            0xE3 => {
                let low = self.read(bus, self.sp);
                let high = self.read(bus, self.sp.wrapping_add(1));
                self.cycles += 1;
                let [old_low, old_high] = self.index::<IDX>().to_le_bytes();
                self.write(bus, self.sp.wrapping_add(1), old_high);
                self.write(bus, self.sp, old_low);
                self.cycles += 2;
                let value = u16::from_le_bytes([low, high]);
                self.set_index::<IDX>(value);
                self.wz = value;
            }
            // JP (HL): MEMPTR is kept.
            0xE9 => self.pc = self.index::<IDX>(),
            // EX DE,HL is not changed by DD or FD (Young, 3.2).
            0xEB => std::mem::swap(&mut self.de, &mut self.hl),
            0xED => self.ed_prefixed(bus),
            0xF3 => {
                self.iff1 = false;
                self.iff2 = false;
            }
            0xFB => {
                self.iff1 = true;
                self.iff2 = true;
                self.ei = true;
            }
            // LD SP,HL: the opcode fetch takes 6 T-states.
            0xF9 => {
                self.cycles += 2;
                self.sp = self.index::<IDX>();
            }
            0xFD => self.index_prefixed(bus, 2),
        }
    }

    /// After a `DD` (`index` 1) or `FD` (2) prefix: the next opcode is fetched. A further `DD` or
    /// `FD` replaces this one, `ED` drops it, and any other opcode runs with IX or IY in place of
    /// HL (Young, 3.7).
    pub(crate) fn index_prefixed(&mut self, bus: &mut impl Bus, index: u8) {
        let op = self.fetch_opcode(bus);
        match op {
            0xDD => self.prefix = 1,
            0xFD => self.prefix = 2,
            0xED => self.ed_prefixed(bus),
            _ if index == 1 => self.execute::<1>(bus, op, 0),
            _ => self.execute::<2>(bus, op, 0),
        }
    }

    /// The `CB` instructions: shifts and rotates, `BIT`, `RES` and `SET`. With `(HL)`, the read
    /// has an internal T-state after it, and `BIT` takes flags 3 and 5 from MEMPTR's high byte
    /// (Young, 4.1).
    pub(crate) fn cb_prefixed(&mut self, bus: &mut impl Bus) {
        let op = self.fetch_opcode(bus);
        let field = op & 7;
        let bit = (op >> 3) & 7;
        if field == 6 {
            let value = self.read(bus, self.hl);
            self.cycles += 1;
            let result = match op >> 6 {
                0 => self.shift(bit, value),
                1 => {
                    self.bit(bit, value, (self.wz >> 8) as u8);
                    return;
                }
                2 => value & !(1 << bit),
                _ => value | 1 << bit,
            };
            self.write(bus, self.hl, result);
        } else {
            let value = self.reg::<0>(field);
            let result = match op >> 6 {
                0 => self.shift(bit, value),
                1 => {
                    self.bit(bit, value, value);
                    return;
                }
                2 => value & !(1 << bit),
                _ => value | 1 << bit,
            };
            self.set_reg::<0>(field, result);
        }
    }

    /// `DD CB d op` and `FD CB d op`: d and op are memory reads, not opcode fetches, so R counts
    /// 2 (Young, 6.1); 2 internal T-states follow op. The value at (IX+d) is read with an internal
    /// T-state after it. Every operation but `BIT` writes it back, and also into the register of
    /// op's low 3 bits, the real one, unless they are 6 (Young, 3.5). `BIT` takes flags 3 and 5
    /// from the address's high byte (Young, 4.1).
    fn index_cb<const IDX: u8>(&mut self, bus: &mut impl Bus) {
        let displacement = self.immediate(bus) as i8;
        let op = self.immediate(bus);
        self.cycles += 2;
        let address = self.index::<IDX>().wrapping_add_signed(i16::from(displacement));
        self.wz = address;
        let value = self.read(bus, address);
        self.cycles += 1;
        let bit = (op >> 3) & 7;
        let result = match op >> 6 {
            0 => self.shift(bit, value),
            1 => {
                self.bit(bit, value, (address >> 8) as u8);
                return;
            }
            2 => value & !(1 << bit),
            _ => value | 1 << bit,
        };
        self.write(bus, address, result);
        if op & 7 != 6 {
            self.set_reg::<0>(op, result);
        }
    }

    /// The `ED` instructions. Those that Young (3.4) does not list do nothing, like two NOPs.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn ed_prefixed(&mut self, bus: &mut impl Bus) {
        let op = self.fetch_opcode(bus);
        if self.z180 && self.ed_z180(bus, op) {
            return;
        }
        match op {
            0x40..=0x7F => match op & 7 {
                // IN r,(C): the flags of the value, H and N cleared, C kept; ED 70 only sets the
                // flags (Young, 3.4 and 7.1). MEMPTR is BC + 1.
                0 => {
                    let value = self.input(bus, self.bc);
                    self.wz = self.bc.wrapping_add(1);
                    self.set_f((self.f & C) | SZXYP[usize::from(value)]);
                    if op != 0x70 {
                        self.set_reg::<0>(op >> 3, value);
                    }
                }
                // OUT (C),r. ED 71 writes 0 (Young, 3.4), as an NMOS Z80 does; CMOS Z80s are
                // said to write $FF, which this core does not.
                1 => {
                    let value = if op == 0x71 { 0 } else { self.reg::<0>(op >> 3) };
                    self.output(bus, self.bc, value);
                    self.wz = self.bc.wrapping_add(1);
                }
                // SBC HL,rr and ADC HL,rr: 7 internal T-states, MEMPTR is HL + 1.
                2 => {
                    let left = self.hl;
                    let right = self.pair::<0>(op >> 4);
                    self.hl =
                        if op & 8 == 0 { self.sbc16(left, right) } else { self.adc16(left, right) };
                    self.wz = left.wrapping_add(1);
                    self.cycles += 7;
                }
                // LD (nn),rr and LD rr,(nn): MEMPTR is nn + 1.
                3 => {
                    let address = self.immediate16(bus);
                    if op & 8 == 0 {
                        let [low, high] = self.pair::<0>(op >> 4).to_le_bytes();
                        self.write(bus, address, low);
                        self.write(bus, address.wrapping_add(1), high);
                    } else {
                        let low = self.read(bus, address);
                        let high = self.read(bus, address.wrapping_add(1));
                        self.set_pair::<0>(op >> 4, u16::from_le_bytes([low, high]));
                    }
                    self.wz = address.wrapping_add(1);
                }
                // NEG, and its copies (Young, 3.4).
                4 => {
                    let value = self.a;
                    self.a = 0;
                    self.a = self.sub8(value, 0);
                }
                // RETN, RETI and their copies: all copy IFF2 to IFF1 (Young, 3.4 and 5.3).
                5 => {
                    self.iff1 = self.iff2;
                    self.pc = self.pop(bus);
                    self.wz = self.pc;
                }
                // IM 0, 0 (ED 4E and 6E: Young, 3.4), 1 and 2.
                6 => self.im = [0, 0, 1, 2][usize::from((op >> 3) & 3)],
                _ => match op {
                    // LD I,A and LD R,A: the opcode fetch takes 5 T-states.
                    0x47 => {
                        self.cycles += 1;
                        self.i = self.a;
                    }
                    0x4F => {
                        self.cycles += 1;
                        self.r = self.a;
                    }
                    // LD A,I and LD A,R: P/V is IFF2 (Young, 5.3), R as this instruction left it
                    // (Young, 6.1).
                    0x57 | 0x5F => {
                        self.cycles += 1;
                        self.a = if op == 0x57 { self.i } else { self.r };
                        let iff2 = if self.iff2 { PV } else { 0 };
                        self.set_f((self.f & C) | SZXY[usize::from(self.a)] | iff2);
                        self.p = true;
                    }
                    // RRD and RLD: read, 4 internal T-states, write. MEMPTR is HL + 1.
                    0x67 | 0x6F => {
                        let value = self.read(bus, self.hl);
                        self.cycles += 4;
                        let a = self.a;
                        let result = if op == 0x67 {
                            self.a = (a & 0xF0) | (value & 0x0F);
                            (a << 4) | (value >> 4)
                        } else {
                            self.a = (a & 0xF0) | (value >> 4);
                            (value << 4) | (a & 0x0F)
                        };
                        self.write(bus, self.hl, result);
                        self.set_f((self.f & C) | SZXYP[usize::from(self.a)]);
                        self.wz = self.hl.wrapping_add(1);
                    }
                    _ => {}
                },
            },
            0xA0..=0xA3 | 0xA8..=0xAB | 0xB0..=0xB3 | 0xB8..=0xBB => self.block(bus, op),
            _ => {}
        }
    }

    /// Zilog Z180 / Hitachi HD64180 extended `ED` instructions (Z180 CPU User Manual UM0050).
    /// Returns `true` if `op` was handled as a Z180-specific instruction.
    fn ed_z180(&mut self, bus: &mut impl Bus, op: u8) -> bool {
        match op {
            // IN0 r,(n): A15..A8 = 0x00, A7..A0 = n; flags from input byte, C preserved.
            // ED 30 updates flags without storing into a register.
            0x00 | 0x08 | 0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {
                let port = u16::from(self.immediate(bus));
                let value = self.input(bus, port);
                self.wz = port.wrapping_add(1);
                self.set_f((self.f & C) | SZXYP[usize::from(value)]);
                if op != 0x30 {
                    self.set_reg::<0>(op >> 3, value);
                }
                true
            }
            // OUT0 (n),r: A15..A8 = 0x00, A7..A0 = n; flags unaffected.
            // ED 31 outputs 0x00.
            0x01 | 0x09 | 0x11 | 0x19 | 0x21 | 0x29 | 0x31 | 0x39 => {
                let port = u16::from(self.immediate(bus));
                let value = if op == 0x31 { 0 } else { self.reg::<0>(op >> 3) };
                self.output(bus, port, value);
                self.wz = port.wrapping_add(1);
                true
            }
            // TST r / TST (HL): non-destructive A & operand; flags identical to AND.
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                let value =
                    if op == 0x34 { self.read(bus, self.hl) } else { self.reg::<0>(op >> 3) };
                self.set_f(SZXYP[usize::from(self.a & value)] | H);
                true
            }
            // TST n: non-destructive A & n; flags identical to AND.
            0x64 => {
                let value = self.immediate(bus);
                self.set_f(SZXYP[usize::from(self.a & value)] | H);
                true
            }
            // TSTIO n: non-destructive IN(0x00:C) & n; flags identical to AND.
            0x74 => {
                let mask = self.immediate(bus);
                let port = u16::from(self.bc as u8);
                let value = self.input(bus, port);
                self.wz = port.wrapping_add(1);
                self.set_f(SZXYP[usize::from(value & mask)] | H);
                true
            }
            // MLT ss (BC, DE, HL, SP): unsigned high * low -> 16-bit ss; flags unaffected.
            // 17 T-states total (ED 4 + op 4 + 9 internal).
            0x4C | 0x5C | 0x6C | 0x7C => {
                let val = self.pair::<0>(op >> 4);
                let product = u16::from((val >> 8) as u8) * u16::from(val as u8);
                self.set_pair::<0>(op >> 4, product);
                self.cycles += 9;
                true
            }
            // SLP: enter low-power sleep mode until RESET, NMI, or enabled maskable interrupt.
            0x76 => {
                self.halted = true;
                true
            }
            // OTIM (0x83), OTDM (0x8B), OTIMR (0x93), OTDMR (0x9B):
            // Output (HL) to port 0x00:C, inc/dec HL and C, dec B, repeat while B != 0.
            0x83 | 0x8B | 0x93 | 0x9B => {
                let down = (op & 8) != 0;
                let repeats = (op & 0x10) != 0;
                let step = if down { 0xFFFFu16 } else { 1 };
                let value = self.read(bus, self.hl);
                let c = self.bc as u8;
                let port = u16::from(c);
                self.output(bus, port, value);
                self.hl = self.hl.wrapping_add(step);
                let next_c = c.wrapping_add(step as u8);
                let next_b = self.dec8((self.bc >> 8) as u8);
                self.bc = (u16::from(next_b) << 8) | u16::from(next_c);
                self.wz = u16::from(next_c);
                if repeats && next_b != 0 {
                    self.cycles += 2;
                    self.pc = self.pc.wrapping_sub(2);
                    self.wz = self.pc.wrapping_add(1);
                }
                true
            }
            _ => false,
        }
    }

    /// The block instructions: `LDI`, `CPI`, `INI`, `OUTI` (`op` bits 0 and 1), counting down
    /// with bit 3, and repeating with bit 4. A repeat takes 5 more internal T-states and moves
    /// PC back to the instruction (Young, 4.5); then MEMPTR is that address + 1, and flags 3 and
    /// 5 are bits 11 and 13 of it (Banks, "Interrupted block instructions").
    fn block(&mut self, bus: &mut impl Bus, op: u8) {
        let down = op & 8 != 0;
        let repeats = op & 0x10 != 0;
        let step = if down { 0xFFFF } else { 1 };
        let again = match op & 3 {
            // LDI: write with 2 internal T-states after it. Flags (Young, 4.2): with n = the
            // byte + A, flag 5 is bit 1 of n and flag 3 bit 3; H and N cleared; P/V is BC ≠ 0.
            0 => {
                let value = self.read(bus, self.hl);
                self.write(bus, self.de, value);
                self.cycles += 2;
                self.hl = self.hl.wrapping_add(step);
                self.de = self.de.wrapping_add(step);
                self.bc = self.bc.wrapping_sub(1);
                let n = value.wrapping_add(self.a);
                let more = if self.bc != 0 { PV } else { 0 };
                self.set_f((self.f & (S | Z | C)) | (n & X) | ((n << 4) & Y) | more);
                self.bc != 0
            }
            // CPI: 5 internal T-states after the read. Flags (Young, 4.2): S, Z and H of
            // A − byte; with n = A − byte − H, flag 5 is bit 1 of n and flag 3 bit 3; N set, C
            // kept, P/V is BC ≠ 0. MEMPTR counts with HL. It repeats while BC ≠ 0 and A ≠ byte.
            1 => {
                let value = self.read(bus, self.hl);
                self.cycles += 5;
                self.hl = self.hl.wrapping_add(step);
                self.wz = self.wz.wrapping_add(step);
                self.bc = self.bc.wrapping_sub(1);
                let difference = self.a.wrapping_sub(value);
                let half = (self.a ^ value ^ difference) & H;
                let n = difference.wrapping_sub(half >> 4);
                let more = if self.bc != 0 { PV } else { 0 };
                let f = (self.f & C)
                    | (SZXY[usize::from(difference)] & (S | Z))
                    | half
                    | N
                    | more
                    | (n & X)
                    | ((n << 4) & Y);
                self.set_f(f);
                self.bc != 0 && difference != 0
            }
            // INI: the second opcode fetch takes 5 T-states, then the port BC is read (before
            // B counts down: Young, 4.4) and the byte written to (HL). MEMPTR is BC ± 1, BC as it
            // was read.
            2 => {
                self.cycles += 1;
                let value = self.input(bus, self.bc);
                self.wz = self.bc.wrapping_add(step);
                let b = ((self.bc >> 8) as u8).wrapping_sub(1);
                self.bc = (self.bc & 0x00FF) | u16::from(b) << 8;
                self.write(bus, self.hl, value);
                self.hl = self.hl.wrapping_add(step);
                let c = (self.bc as u8).wrapping_add(step as u8);
                self.block_io_flags(value, c);
                b != 0
            }
            // OUTI: the second opcode fetch takes 5 T-states, then (HL) is read, B counts down
            // and the byte is written to the port BC (Young, 4.4). MEMPTR is the new BC ± 1.
            _ => {
                self.cycles += 1;
                let value = self.read(bus, self.hl);
                let b = ((self.bc >> 8) as u8).wrapping_sub(1);
                self.bc = (self.bc & 0x00FF) | u16::from(b) << 8;
                self.output(bus, self.bc, value);
                self.wz = self.bc.wrapping_add(step);
                self.hl = self.hl.wrapping_add(step);
                self.block_io_flags(value, self.hl as u8);
                b != 0
            }
        };
        if repeats && again {
            self.cycles += 5;
            self.pc = self.pc.wrapping_sub(2);
            self.wz = self.pc.wrapping_add(1);
            let xy = (self.pc >> 8) as u8 & (X | Y);
            let mut f = (self.f & !(X | Y)) | xy;
            if op & 2 != 0 {
                f = self.repeated_io_flags(f);
            }
            self.set_f(f);
        }
    }

    /// The flags of `INI` and `OUTI` (Young, 4.3, found by Ramsoft): S, Z, flags 3 and 5 of the
    /// new B; N is bit 7 of the byte; with k = the byte + `other` (C ± 1 for `INI`, the new L
    /// for `OUTI`), H and C are set when k > 255, and P/V is the parity of (k & 7) ^ B.
    fn block_io_flags(&mut self, value: u8, other: u8) {
        let b = (self.bc >> 8) as u8;
        let k = u16::from(value) + u16::from(other);
        let carry = if k > 0xFF { H | C } else { 0 };
        let f = SZXY[usize::from(b)] | ((value >> 6) & N) | carry | parity((k as u8 & 7) ^ b);
        self.set_f(f);
    }

    /// How a repeat of `INIR` and `OTIR` changes P/V and H more (Banks, "INxR / OTxR
    /// interrupted"): with C set, P/V flips with the parity of (B ∓ 1) & 7 (− when bit 7 of the
    /// byte, which is N, is set) and H is whether B's low nibble is 0 (or $F); with C clear, P/V
    /// flips with the parity of B & 7. A flip happens for odd parity.
    fn repeated_io_flags(&self, f: u8) -> u8 {
        let b = (self.bc >> 8) as u8;
        if f & C != 0 {
            let (other, half) = if f & N != 0 {
                (b.wrapping_sub(1), b & 0x0F == 0x00)
            } else {
                (b.wrapping_add(1), b & 0x0F == 0x0F)
            };
            let f = (f ^ parity(other & 7) ^ PV) & !H;
            if half { f | H } else { f }
        } else {
            f ^ parity(b & 7) ^ PV
        }
    }
}
