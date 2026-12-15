//! Instruction decoding, bus cycles, and execution for all 256 Intel 8080 opcodes.
//!
//! Machine cycle and T-state counts follow the *Intel 8080 Microcomputer Systems User's Manual*
//! (September 1975), Table 2-3 ("Instruction Cycle Summary") and Section 4 ("Instruction Set").
//! Undocumented opcode aliases match Intel 8080A silicon behavior:
//! - `0x08`, `0x10`, `0x18`, `0x20`, `0x28`, `0x30`, `0x38` act as `NOP` (4 T-states).
//! - `0xCB` acts as `JMP a16` (10 T-states).
//! - `0xD9` acts as `RET` (10 T-states).
//! - `0xDD`, `0xED`, `0xFD` act as `CALL a16` (17 T-states).

use crate::flag::{self, CY};
use crate::{Bus, Cpu};

impl Cpu {
    /// Opcode fetch (M1 base: 4 T-states). Instructions whose M1 cycle has a 5th state add 1 in
    /// [`Cpu::execute`].
    #[inline(always)]
    pub(crate) fn fetch_opcode(&mut self, bus: &mut impl Bus) -> u8 {
        let op = bus.fetch(self.pc, self.cycles + 1);
        self.pc = self.pc.wrapping_add(1);
        self.cycles += 4;
        op
    }

    /// Memory read cycle (3 T-states).
    #[inline(always)]
    fn read(&mut self, bus: &mut impl Bus, address: u16) -> u8 {
        let value = bus.read(address, self.cycles + 1);
        self.cycles += 3;
        value
    }

    /// Memory write cycle (3 T-states).
    #[inline(always)]
    fn write(&mut self, bus: &mut impl Bus, address: u16, value: u8) {
        bus.write(address, value, self.cycles + 1);
        self.cycles += 3;
    }

    /// I/O port read cycle (3 T-states).
    #[inline(always)]
    fn input(&mut self, bus: &mut impl Bus, port: u8) -> u8 {
        let value = bus.input(port, self.cycles + 1);
        self.cycles += 3;
        value
    }

    /// I/O port write cycle (3 T-states).
    #[inline(always)]
    fn output(&mut self, bus: &mut impl Bus, port: u8, value: u8) {
        bus.output(port, value, self.cycles + 1);
        self.cycles += 3;
    }

    /// Reads an 8-bit immediate operand at `PC` and increments `PC` (3 T-states).
    #[inline(always)]
    fn immediate(&mut self, bus: &mut impl Bus) -> u8 {
        let value = self.read(bus, self.pc);
        self.pc = self.pc.wrapping_add(1);
        value
    }

    /// Reads a little-endian 16-bit immediate operand at `PC` and advances `PC` by 2 (6 T-states).
    #[inline(always)]
    fn immediate16(&mut self, bus: &mut impl Bus) -> u16 {
        let low = self.immediate(bus);
        let high = self.immediate(bus);
        u16::from_le_bytes([low, high])
    }

    /// Pushes a 16-bit word onto the stack (high byte at `SP - 1`, low byte at `SP - 2`; 6 T-states).
    #[inline(always)]
    fn push(&mut self, bus: &mut impl Bus, value: u16) {
        let [low, high] = value.to_le_bytes();
        self.sp = self.sp.wrapping_sub(1);
        self.write(bus, self.sp, high);
        self.sp = self.sp.wrapping_sub(1);
        self.write(bus, self.sp, low);
    }

    /// Pops a 16-bit word from the stack (low byte at `SP`, high byte at `SP + 1`; 6 T-states).
    #[inline(always)]
    fn pop(&mut self, bus: &mut impl Bus) -> u16 {
        let low = self.read(bus, self.sp);
        self.sp = self.sp.wrapping_add(1);
        let high = self.read(bus, self.sp);
        self.sp = self.sp.wrapping_add(1);
        u16::from_le_bytes([low, high])
    }

    /// Reads 8-bit register or memory operand `M` (`0=B, 1=C, 2=D, 3=E, 4=H, 5=L, 6=M, 7=A`).
    #[inline(always)]
    fn read_reg(&mut self, bus: &mut impl Bus, reg: u8) -> u8 {
        match reg & 7 {
            0 => self.b(),
            1 => self.c(),
            2 => self.d(),
            3 => self.e(),
            4 => self.h(),
            5 => self.l(),
            6 => self.read(bus, self.hl),
            _ => self.a,
        }
    }

    /// Writes 8-bit register or memory operand `M` (`0=B, 1=C, 2=D, 3=E, 4=H, 5=L, 6=M, 7=A`).
    #[inline(always)]
    fn write_reg(&mut self, bus: &mut impl Bus, reg: u8, value: u8) {
        match reg & 7 {
            0 => self.set_b(value),
            1 => self.set_c(value),
            2 => self.set_d(value),
            3 => self.set_e(value),
            4 => self.set_h(value),
            5 => self.set_l(value),
            6 => self.write(bus, self.hl, value),
            _ => self.a = value,
        }
    }

    /// Reads register pair for `LXI`/`INX`/`DCX`/`DAD` (`0=BC, 1=DE, 2=HL, 3=SP`).
    #[inline(always)]
    const fn rp(&self, pair: u8) -> u16 {
        match pair & 3 {
            0 => self.bc,
            1 => self.de,
            2 => self.hl,
            _ => self.sp,
        }
    }

    /// Writes register pair for `LXI`/`INX`/`DCX` (`0=BC, 1=DE, 2=HL, 3=SP`).
    #[inline(always)]
    fn set_rp(&mut self, pair: u8, value: u16) {
        match pair & 3 {
            0 => self.bc = value,
            1 => self.de = value,
            2 => self.hl = value,
            _ => self.sp = value,
        }
    }

    /// Executes an already-fetched opcode (with the base 4 T-states of M1 already accounted for).
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, op: u8) {
        match op {
            // NOP and undocumented NOP aliases (4 T-states).
            0x00 | 0x08 | 0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 => {}

            // LXI B/D/H/SP, d16 (10 T-states: 4 + 3 + 3).
            0x01 | 0x11 | 0x21 | 0x31 => {
                let value = self.immediate16(bus);
                self.set_rp(op >> 4, value);
            }

            // STAX B / STAX D (7 T-states: 4 + 3).
            0x02 => self.write(bus, self.bc, self.a),
            0x12 => self.write(bus, self.de, self.a),

            // SHLD a16 (16 T-states: 4 + 3 + 3 + 3 + 3).
            0x22 => {
                let addr = self.immediate16(bus);
                self.write(bus, addr, self.l());
                self.write(bus, addr.wrapping_add(1), self.h());
            }

            // STA a16 (13 T-states: 4 + 3 + 3 + 3).
            0x32 => {
                let addr = self.immediate16(bus);
                self.write(bus, addr, self.a);
            }

            // INX B/D/H/SP (5 T-states: M1 has 5 states; no flags affected).
            0x03 | 0x13 | 0x23 | 0x33 => {
                self.cycles += 1;
                let pair = op >> 4;
                let value = self.rp(pair).wrapping_add(1);
                self.set_rp(pair, value);
            }

            // INR r (5 T-states) / INR M (10 T-states: 4 + 3 + 3).
            0x04 | 0x0C | 0x14 | 0x1C | 0x24 | 0x2C | 0x34 | 0x3C => {
                let reg = (op >> 3) & 7;
                if reg != 6 {
                    self.cycles += 1;
                }
                let value = self.read_reg(bus, reg);
                let result = self.inr(value);
                self.write_reg(bus, reg, result);
            }

            // DCR r (5 T-states) / DCR M (10 T-states: 4 + 3 + 3).
            0x05 | 0x0D | 0x15 | 0x1D | 0x25 | 0x2D | 0x35 | 0x3D => {
                let reg = (op >> 3) & 7;
                if reg != 6 {
                    self.cycles += 1;
                }
                let value = self.read_reg(bus, reg);
                let result = self.dcr(value);
                self.write_reg(bus, reg, result);
            }

            // MVI r, d8 (7 T-states) / MVI M, d8 (10 T-states).
            0x06 | 0x0E | 0x16 | 0x1E | 0x26 | 0x2E | 0x36 | 0x3E => {
                let reg = (op >> 3) & 7;
                let value = self.immediate(bus);
                self.write_reg(bus, reg, value);
            }

            // RLC, RRC, RAL, RAR (4 T-states).
            0x07 | 0x0F | 0x17 | 0x1F => {
                self.rotate_a(op >> 3);
            }

            // DAA (4 T-states).
            0x27 => self.daa(),

            // CMA (4 T-states; no flags affected).
            0x2F => self.a = !self.a,

            // STC (4 T-states; CY = 1 only).
            0x37 => self.f = flag::normalize(self.f | CY),

            // CMC (4 T-states; CY = !CY only).
            0x3F => self.f = flag::normalize(self.f ^ CY),

            // DAD B/D/H/SP (10 T-states: M1(4) + 2 internal 3-state cycles).
            0x09 | 0x19 | 0x29 | 0x39 => {
                let value = self.rp(op >> 4);
                self.dad(value);
                self.cycles += 6;
            }

            // LDAX B / LDAX D (7 T-states: 4 + 3).
            0x0A => self.a = self.read(bus, self.bc),
            0x1A => self.a = self.read(bus, self.de),

            // LHLD a16 (16 T-states: 4 + 3 + 3 + 3 + 3).
            0x2A => {
                let addr = self.immediate16(bus);
                let low = self.read(bus, addr);
                let high = self.read(bus, addr.wrapping_add(1));
                self.hl = u16::from_le_bytes([low, high]);
            }

            // LDA a16 (13 T-states: 4 + 3 + 3 + 3).
            0x3A => {
                let addr = self.immediate16(bus);
                self.a = self.read(bus, addr);
            }

            // DCX B/D/H/SP (5 T-states: M1 has 5 states; no flags affected).
            0x0B | 0x1B | 0x2B | 0x3B => {
                self.cycles += 1;
                let pair = op >> 4;
                let value = self.rp(pair).wrapping_sub(1);
                self.set_rp(pair, value);
            }

            // HLT (7 T-states: M1(4) + M2 halt-enter(3)).
            0x76 => {
                self.cycles += 3;
                self.halted = true;
            }

            // MOV dst, src (5 T-states for r,r; 7 T-states for r,M or M,r).
            0x40..=0x7F => {
                let dst = (op >> 3) & 7;
                let src = op & 7;
                if dst != 6 && src != 6 {
                    self.cycles += 1;
                }
                let value = self.read_reg(bus, src);
                self.write_reg(bus, dst, value);
            }

            // ALU r (4 T-states) / ALU M (7 T-states).
            0x80..=0xBF => {
                let value = self.read_reg(bus, op & 7);
                self.alu(op >> 3, value);
            }

            // Conditional RET: RNZ, RZ, RNC, RC, RPO, RPE, RP, RM (5 untaken / 11 taken).
            0xC0 | 0xC8 | 0xD0 | 0xD8 | 0xE0 | 0xE8 | 0xF0 | 0xF8 => {
                self.cycles += 1;
                if self.condition(op >> 3) {
                    self.pc = self.pop(bus);
                }
            }

            // POP B, D, H, PSW (10 T-states: 4 + 3 + 3).
            0xC1 | 0xD1 | 0xE1 | 0xF1 => {
                let value = self.pop(bus);
                match (op >> 4) & 3 {
                    0 => self.bc = value,
                    1 => self.de = value,
                    2 => self.hl = value,
                    _ => self.set_psw(value),
                }
            }

            // Conditional JMP: JNZ, JZ, JNC, JC, JPO, JPE, JP, JM (10 T-states always).
            0xC2 | 0xCA | 0xD2 | 0xDA | 0xE2 | 0xEA | 0xF2 | 0xFA => {
                let addr = self.immediate16(bus);
                if self.condition(op >> 3) {
                    self.pc = addr;
                }
            }

            // Unconditional JMP (0xC3) and undocumented alias (0xCB) (10 T-states).
            0xC3 | 0xCB => {
                self.pc = self.immediate16(bus);
            }

            // Conditional CALL: CNZ, CZ, CNC, CC, CPO, CPE, CP, CM (11 untaken / 17 taken).
            0xC4 | 0xCC | 0xD4 | 0xDC | 0xE4 | 0xEC | 0xF4 | 0xFC => {
                self.cycles += 1;
                let addr = self.immediate16(bus);
                if self.condition(op >> 3) {
                    self.push(bus, self.pc);
                    self.pc = addr;
                }
            }

            // PUSH B, D, H, PSW (11 T-states: 5 + 3 + 3).
            0xC5 | 0xD5 | 0xE5 | 0xF5 => {
                self.cycles += 1;
                let value = match (op >> 4) & 3 {
                    0 => self.bc,
                    1 => self.de,
                    2 => self.hl,
                    _ => self.psw(),
                };
                self.push(bus, value);
            }

            // Immediate ALU: ADI, ACI, SUI, SBI, ANI, XRI, ORI, CPI (7 T-states: 4 + 3).
            0xC6 | 0xCE | 0xD6 | 0xDE | 0xE6 | 0xEE | 0xF6 | 0xFE => {
                let value = self.immediate(bus);
                self.alu(op >> 3, value);
            }

            // RST 0..7 (11 T-states: 5 + 3 + 3).
            0xC7 | 0xCF | 0xD7 | 0xDF | 0xE7 | 0xEF | 0xF7 | 0xFF => {
                self.cycles += 1;
                self.push(bus, self.pc);
                self.pc = u16::from(op & 0x38);
            }

            // Unconditional RET (0xC9) and undocumented alias (0xD9) (10 T-states: 4 + 3 + 3).
            0xC9 | 0xD9 => {
                self.pc = self.pop(bus);
            }

            // Unconditional CALL (0xCD) and undocumented aliases (0xDD, 0xED, 0xFD) (17 T-states).
            0xCD | 0xDD | 0xED | 0xFD => {
                self.cycles += 1;
                let addr = self.immediate16(bus);
                self.push(bus, self.pc);
                self.pc = addr;
            }

            // OUT d8 (10 T-states: 4 + 3 + 3).
            0xD3 => {
                let port = self.immediate(bus);
                self.output(bus, port, self.a);
            }

            // IN d8 (10 T-states: 4 + 3 + 3).
            0xDB => {
                let port = self.immediate(bus);
                self.a = self.input(bus, port);
            }

            // XTHL (18 T-states: M1(4) + R(3) + R(3) + W(3) + W(3) + 2 internal).
            0xE3 => {
                let low = self.read(bus, self.sp);
                let high = self.read(bus, self.sp.wrapping_add(1));
                let [old_l, old_h] = self.hl.to_le_bytes();
                self.write(bus, self.sp.wrapping_add(1), old_h);
                self.write(bus, self.sp, old_l);
                self.cycles += 2;
                self.hl = u16::from_le_bytes([low, high]);
            }

            // PCHL (5 T-states: M1 has 5 states).
            0xE9 => {
                self.cycles += 1;
                self.pc = self.hl;
            }

            // XCHG (4 T-states).
            0xEB => {
                core::mem::swap(&mut self.de, &mut self.hl);
            }

            // DI (4 T-states).
            0xF3 => {
                self.inte = false;
            }

            // SPHL (5 T-states: M1 has 5 states).
            0xF9 => {
                self.cycles += 1;
                self.sp = self.hl;
            }

            // EI (4 T-states: enables interrupts after the next instruction completes).
            0xFB => {
                self.inte = true;
                self.ei_delay = true;
            }
        }
    }
}
