//! Toshiba TLCS-90 instruction fetch, decode, execution, and interrupt dispatch.

use crate::alu;
use crate::{Bus, Cpu, flag, vector};

impl Cpu {
    /// Reads one byte from memory, routing internal I/O (`0xFFC0..=0xFFFF`) and
    /// internal RAM (`0xFEC0..=0xFFBF` when enabled) before falling through to `bus`.
    #[inline]
    pub(crate) fn read8(&mut self, addr: u16, bus: &mut impl Bus) -> u8 {
        if addr >= 0xFFC0 {
            self.read_sfr(addr, bus)
        } else if self.internal_ram_enabled && addr >= 0xFEC0 {
            self.internal_ram[usize::from(addr - 0xFEC0)]
        } else {
            bus.read(addr)
        }
    }

    /// Writes one byte to memory, routing internal I/O (`0xFFC0..=0xFFFF`) and
    /// internal RAM (`0xFEC0..=0xFFBF` when enabled) before falling through to `bus`.
    #[inline]
    pub(crate) fn write8(&mut self, addr: u16, val: u8, bus: &mut impl Bus) {
        if addr >= 0xFFC0 {
            self.write_sfr(addr, val, bus);
        } else if self.internal_ram_enabled && addr >= 0xFEC0 {
            self.internal_ram[usize::from(addr - 0xFEC0)] = val;
        } else {
            bus.write(addr, val);
        }
    }

    /// Reads one byte of the current instruction's memory operand (`ea_bank` applied).
    #[inline]
    fn read_ea8(&mut self, addr: u16, bus: &mut impl Bus) -> u8 {
        if self.ea_bank == 0 {
            self.read8(addr, bus)
        } else {
            bus.read_far((u32::from(self.ea_bank) << 16) | u32::from(addr))
        }
    }

    /// Writes one byte of the current instruction's memory operand (`ea_bank` applied).
    #[inline]
    fn write_ea8(&mut self, addr: u16, val: u8, bus: &mut impl Bus) {
        if self.ea_bank == 0 {
            self.write8(addr, val, bus);
        } else {
            bus.write_far((u32::from(self.ea_bank) << 16) | u32::from(addr), val);
        }
    }

    /// Reads a little-endian 16-bit memory operand; its second byte stays in the same bank.
    #[inline]
    fn read_ea16(&mut self, addr: u16, bus: &mut impl Bus) -> u16 {
        let lo = self.read_ea8(addr, bus);
        let hi = self.read_ea8(addr.wrapping_add(1), bus);
        u16::from_le_bytes([lo, hi])
    }

    /// Writes a little-endian 16-bit memory operand; its second byte stays in the same bank.
    #[inline]
    fn write_ea16(&mut self, addr: u16, val: u16, bus: &mut impl Bus) {
        let [lo, hi] = val.to_le_bytes();
        self.write_ea8(addr, lo, bus);
        self.write_ea8(addr.wrapping_add(1), hi, bus);
    }

    /// Fetches one instruction/immediate byte at `self.pc` and increments `self.pc`.
    #[inline]
    fn fetch8(&mut self, bus: &mut impl Bus) -> u8 {
        let addr = self.pc;
        self.pc = self.pc.wrapping_add(1);
        if addr >= 0xFFC0 {
            self.read_sfr(addr, bus)
        } else if self.internal_ram_enabled && addr >= 0xFEC0 {
            self.internal_ram[usize::from(addr - 0xFEC0)]
        } else {
            bus.fetch(addr)
        }
    }

    /// Fetches a little-endian 16-bit immediate at `self.pc`.
    #[inline]
    fn fetch16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.fetch8(bus);
        let hi = self.fetch8(bus);
        u16::from_le_bytes([lo, hi])
    }

    /// Reads a little-endian 16-bit value from `addr`.
    #[inline]
    fn read16(&mut self, addr: u16, bus: &mut impl Bus) -> u16 {
        let lo = self.read8(addr, bus);
        let hi = self.read8(addr.wrapping_add(1), bus);
        u16::from_le_bytes([lo, hi])
    }

    /// Writes a little-endian 16-bit value to `addr`.
    #[inline]
    fn write16(&mut self, addr: u16, val: u16, bus: &mut impl Bus) {
        let [lo, hi] = val.to_le_bytes();
        self.write8(addr, lo, bus);
        self.write8(addr.wrapping_add(1), hi, bus);
    }

    /// Pushes a 16-bit value onto the stack (`SP -= 2`, high byte at `SP+1`, low byte at `SP`).
    #[inline]
    fn push16(&mut self, val: u16, bus: &mut impl Bus) {
        let [lo, hi] = val.to_le_bytes();
        self.sp = self.sp.wrapping_sub(1);
        self.write8(self.sp, hi, bus);
        self.sp = self.sp.wrapping_sub(1);
        self.write8(self.sp, lo, bus);
    }

    /// Pops a 16-bit value from the stack (`low` at `SP`, `high` at `SP+1`, `SP += 2`).
    #[inline]
    fn pop16(&mut self, bus: &mut impl Bus) -> u16 {
        let lo = self.read8(self.sp, bus);
        self.sp = self.sp.wrapping_add(1);
        let hi = self.read8(self.sp, bus);
        self.sp = self.sp.wrapping_add(1);
        u16::from_le_bytes([lo, hi])
    }

    /// Reads an 8-bit register by 3-bit TLCS-90 code (`0=B, 1=C, 2=D, 3=E, 4=H, 5=L, 6=A`).
    #[inline]
    fn get_r8(&self, r: u8) -> u8 {
        match r & 7 {
            0 => self.b,
            1 => self.c,
            2 => self.d,
            3 => self.e,
            4 => self.h,
            5 => self.l,
            6 => self.a,
            _ => 0,
        }
    }

    /// Writes an 8-bit register by 3-bit TLCS-90 code (`0=B, 1=C, 2=D, 3=E, 4=H, 5=L, 6=A`).
    #[inline]
    fn set_r8(&mut self, r: u8, val: u8) {
        match r & 7 {
            0 => self.b = val,
            1 => self.c = val,
            2 => self.d = val,
            3 => self.e = val,
            4 => self.h = val,
            5 => self.l = val,
            6 => self.a = val,
            _ => {}
        }
    }

    /// Reads a 16-bit general register `rr` (`0=BC, 1=DE, 2=HL, 4=IX, 5=IY, 6=SP`).
    #[inline]
    fn get_r16(&self, rr: u8) -> u16 {
        match rr & 7 {
            0 => self.bc(),
            1 => self.de(),
            2 => self.hl(),
            4 => self.ix,
            5 => self.iy,
            6 => self.sp,
            _ => 0,
        }
    }

    /// Writes a 16-bit general register `rr` (`0=BC, 1=DE, 2=HL, 4=IX, 5=IY, 6=SP`).
    #[inline]
    fn set_r16(&mut self, rr: u8, val: u16) {
        match rr & 7 {
            0 => self.set_bc(val),
            1 => self.set_de(val),
            2 => self.set_hl(val),
            4 => self.ix = val,
            5 => self.iy = val,
            6 => self.sp = val,
            _ => {}
        }
    }

    /// Reads a 16-bit stack register `qq` (`0=BC, 1=DE, 2=HL, 4=IX, 5=IY, 6=AF`).
    #[inline]
    fn get_qq(&self, qq: u8) -> u16 {
        match qq & 7 {
            0 => self.bc(),
            1 => self.de(),
            2 => self.hl(),
            4 => self.ix,
            5 => self.iy,
            6 => self.af(),
            _ => 0,
        }
    }

    /// Writes a 16-bit stack register `qq` (`0=BC, 1=DE, 2=HL, 4=IX, 5=IY, 6=AF`).
    ///
    /// Per the Toshiba TLCS-90 User's Manual, `POP AF` restores `A` and condition flags
    /// while leaving the `I` (interrupt enable, bit 5) flag unchanged.
    #[inline]
    fn set_qq_pop(&mut self, qq: u8, val: u16) {
        match qq & 7 {
            0 => self.set_bc(val),
            1 => self.set_de(val),
            2 => self.set_hl(val),
            4 => self.ix = val,
            5 => self.iy = val,
            6 => {
                self.a = (val >> 8) as u8;
                self.f = (self.f & flag::I) | ((val as u8) & !flag::I);
            }
            _ => {}
        }
    }

    /// Vectors to an interrupt (or `SWI`): pushes `PC`, pushes `AF` (with current `I` bit),
    /// clears `I`, clears `halted`, and loads `PC = target`.
    #[inline]
    fn take_interrupt(&mut self, target: u16, bus: &mut impl Bus) -> u32 {
        self.halted = false;
        self.ei_delay = false;
        self.push16(self.pc, bus);
        self.push16(self.af(), bus);
        self.f &= !flag::I;
        self.pc = target;
        18
    }

    /// Executes one TLCS-90 instruction (or takes one pending interrupt / idles while halted),
    /// advances internal timers and the watchdog, and returns the elapsed CPU states
    /// (`1 state = 2 oscillator clocks`).
    pub fn step(&mut self, bus: &mut impl Bus) -> u32 {
        // 1. Non-maskable interrupt (NMI, vector 0x0018).
        if self.nmi_pending {
            self.nmi_pending = false;
            let states = self.take_interrupt(vector::NMI, bus);
            self.cycles = self.cycles.wrapping_add(u64::from(states));
            self.tick_peripherals(states);
            return states;
        }

        // 2. Watchdog interrupt (INTWD, vector 0x0020).
        if self.wdt_pending {
            self.wdt_pending = false;
            let states = self.take_interrupt(vector::INTWD, bus);
            self.cycles = self.cycles.wrapping_add(u64::from(states));
            self.tick_peripherals(states);
            return states;
        }

        // 3. Maskable interrupts (INT0..INTTX, vectors 0x0028..=0x0080).
        if (self.f & flag::I) != 0
            && !self.ei_delay
            && let Some(vec) = self.take_pending_maskable_irq()
        {
            let states = self.take_interrupt(vec, bus);
            self.cycles = self.cycles.wrapping_add(u64::from(states));
            self.tick_peripherals(states);
            return states;
        }

        // 4. HALT idle state.
        if self.halted {
            self.ei_delay = false;
            let states = 2;
            self.cycles = self.cycles.wrapping_add(u64::from(states));
            self.tick_peripherals(states);
            return states;
        }

        // 5. Fetch and execute one instruction.
        self.ei_delay = false;
        let op = self.fetch8(bus);
        let states = self.exec_primary(op, bus);
        self.cycles = self.cycles.wrapping_add(u64::from(states));
        self.tick_peripherals(states);
        states
    }

    /// Executes a primary opcode (`0x00..=0xFF`).
    fn exec_primary(&mut self, op: u8, bus: &mut impl Bus) -> u32 {
        match op {
            // --- 0x00..=0x0F: Control, Exchange, Flag, INCX/DECX ---
            0x00 => 2, // NOP
            0x01 => {
                // HALT
                self.halted = true;
                4
            }
            0x02 => {
                // DI
                self.f &= !flag::I;
                2
            }
            0x03 => {
                // EI (takes effect after the following instruction)
                self.f |= flag::I;
                self.ei_delay = true;
                2
            }
            0x07 => {
                // INCX (0xFF00+n): increment if H == 1
                let n = self.fetch8(bus);
                if (self.f & flag::H) != 0 {
                    let ea = 0xFF00 | u16::from(n);
                    let val = self.read8(ea, bus);
                    let (res, new_f) = alu::inc8(val, self.f);
                    self.f = new_f;
                    self.write8(ea, res, bus);
                    10
                } else {
                    6
                }
            }
            0x08 => {
                // EX DE, HL
                core::mem::swap(&mut self.d, &mut self.h);
                core::mem::swap(&mut self.e, &mut self.l);
                2
            }
            0x09 => {
                // EX AF, AF' (preserves I flag bit 5)
                core::mem::swap(&mut self.a, &mut self.a_alt);
                let i_bit = self.f & flag::I;
                let cur = self.f & !flag::I;
                let alt = self.f_alt & !flag::I;
                self.f = i_bit | alt;
                self.f_alt = cur;
                2
            }
            0x0A => {
                // EXX
                core::mem::swap(&mut self.b, &mut self.b_alt);
                core::mem::swap(&mut self.c, &mut self.c_alt);
                core::mem::swap(&mut self.d, &mut self.d_alt);
                core::mem::swap(&mut self.e, &mut self.e_alt);
                core::mem::swap(&mut self.h, &mut self.h_alt);
                core::mem::swap(&mut self.l, &mut self.l_alt);
                2
            }
            0x0B => {
                // DAA A
                let (res, new_f) = alu::daa(self.a, self.f);
                self.a = res;
                self.f = new_f;
                4
            }
            0x0C => {
                // RCF: C=0, H=0, N=0
                self.f &= !(flag::C | flag::H | flag::N);
                2
            }
            0x0D => {
                // SCF: C=1, H=0, N=0
                self.f = (self.f & !(flag::H | flag::N)) | flag::C;
                2
            }
            0x0E => {
                // CCF: H <- old C, N <- 0, C <- !old C
                let old_c = (self.f & flag::C) != 0;
                self.f &= !(flag::H | flag::N | flag::C);
                if old_c {
                    self.f |= flag::H;
                } else {
                    self.f |= flag::C;
                }
                2
            }
            0x0F => {
                // DECX (0xFF00+n): decrement if H == 1
                let n = self.fetch8(bus);
                if (self.f & flag::H) != 0 {
                    let ea = 0xFF00 | u16::from(n);
                    let val = self.read8(ea, bus);
                    let (res, new_f) = alu::dec8(val, self.f);
                    self.f = new_f;
                    self.write8(ea, res, bus);
                    10
                } else {
                    6
                }
            }

            // --- 0x10..=0x1F: Unary ALU, MUL/DIV, ADD IX/IY/SP, LDAR, DJNZ, JP/JRL/CALL/CALR/RET/RETI ---
            0x10 => {
                // CPL A: A <- !A, H=1, N=1
                self.a = !self.a;
                self.f |= flag::H | flag::N;
                2
            }
            0x11 => {
                // NEG A: A <- 0 - A
                let (res, new_f) = alu::sub8(0, self.a, false, self.f);
                self.a = res;
                self.f = new_f;
                2
            }
            0x12 => {
                // MUL HL, n
                let n = self.fetch8(bus);
                self.exec_mul(n);
                16
            }
            0x13 => {
                // DIV HL, n
                let n = self.fetch8(bus);
                self.exec_div(n);
                22
            }
            0x14 => {
                // ADD IX, mn
                let mn = self.fetch16(bus);
                let (res, new_f) = alu::add16(self.ix, mn, self.f);
                self.ix = res;
                self.f = new_f;
                8
            }
            0x15 => {
                // ADD IY, mn
                let mn = self.fetch16(bus);
                let (res, new_f) = alu::add16(self.iy, mn, self.f);
                self.iy = res;
                self.f = new_f;
                8
            }
            0x16 => {
                // ADD SP, mn
                let mn = self.fetch16(bus);
                let (res, new_f) = alu::add16(self.sp, mn, self.f);
                self.sp = res;
                self.f = new_f;
                8
            }
            0x17 => {
                // LDAR HL, $+2+d16 (PC_after_fetch - 1 + d16)
                let d16 = self.fetch16(bus);
                let base = self.pc.wrapping_sub(1);
                self.set_hl(base.wrapping_add(d16));
                8
            }
            0x18 => {
                // DJNZ $+2+d8 (B)
                let d = self.fetch8(bus) as i8 as i16 as u16;
                self.b = self.b.wrapping_sub(1);
                if self.b != 0 {
                    self.pc = self.pc.wrapping_add(d);
                    10
                } else {
                    6
                }
            }
            0x19 => {
                // DJNZ BC, $+2+d8
                let d = self.fetch8(bus) as i8 as i16 as u16;
                let bc = self.bc().wrapping_sub(1);
                self.set_bc(bc);
                if bc != 0 {
                    self.pc = self.pc.wrapping_add(d);
                    10
                } else {
                    6
                }
            }
            0x1A => {
                // JP mn
                self.pc = self.fetch16(bus);
                8
            }
            0x1B => {
                // JRL $+2+d16 (PC_after_fetch - 1 + d16)
                let d16 = self.fetch16(bus);
                self.pc = self.pc.wrapping_sub(1).wrapping_add(d16);
                8
            }
            0x1C => {
                // CALL mn
                let target = self.fetch16(bus);
                self.push16(self.pc, bus);
                self.pc = target;
                14
            }
            0x1D => {
                // CALR $+2+d16 (pushes $+3, jumps to $+2+d16)
                let d16 = self.fetch16(bus);
                let ret_addr = self.pc;
                self.push16(ret_addr, bus);
                self.pc = ret_addr.wrapping_sub(1).wrapping_add(d16);
                16
            }
            0x1E => {
                // RET
                self.pc = self.pop16(bus);
                10
            }
            0x1F => {
                // RETI: pops AF (restoring all flags including I), then pops PC
                let af = self.pop16(bus);
                self.a = (af >> 8) as u8;
                self.f = af as u8;
                self.pc = self.pop16(bus);
                14
            }

            // --- 0x20..=0x2F: 8-bit loads with A ---
            0x20..=0x26 => {
                // LD A, r
                self.a = self.get_r8(op);
                2
            }
            0x27 => {
                // LD A, (0xFF00+n)
                let n = self.fetch8(bus);
                self.a = self.read8(0xFF00 | u16::from(n), bus);
                6
            }
            0x28..=0x2E => {
                // LD r, A
                self.set_r8(op, self.a);
                2
            }
            0x2F => {
                // LD (0xFF00+n), A
                let n = self.fetch8(bus);
                self.write8(0xFF00 | u16::from(n), self.a, bus);
                6
            }

            // --- 0x30..=0x3F: 8-bit & 16-bit immediate loads ---
            0x30..=0x36 => {
                // LD r, n
                let n = self.fetch8(bus);
                self.set_r8(op, n);
                4
            }
            0x37 => {
                // LD (0xFF00+n), m
                let n = self.fetch8(bus);
                let m = self.fetch8(bus);
                self.write8(0xFF00 | u16::from(n), m, bus);
                8
            }
            0x38..=0x3A | 0x3C..=0x3E => {
                // LD rr, mn
                let mn = self.fetch16(bus);
                self.set_r16(op, mn);
                6
            }
            0x3F => {
                // LDW (0xFF00+n), mn
                let n = self.fetch8(bus);
                let mn = self.fetch16(bus);
                self.write16(0xFF00 | u16::from(n), mn, bus);
                12
            }

            // --- 0x40..=0x4F: 16-bit loads with HL ---
            0x40..=0x42 | 0x44..=0x46 => {
                // LD HL, rr
                let val = self.get_r16(op);
                self.set_hl(val);
                2
            }
            0x47 => {
                // LD HL, (0xFF00+n)
                let n = self.fetch8(bus);
                let val = self.read16(0xFF00 | u16::from(n), bus);
                self.set_hl(val);
                8
            }
            0x48..=0x4A | 0x4C..=0x4E => {
                // LD rr, HL
                let val = self.hl();
                self.set_r16(op, val);
                2
            }
            0x4F => {
                // LD (0xFF00+n), HL
                let n = self.fetch8(bus);
                let val = self.hl();
                self.write16(0xFF00 | u16::from(n), val, bus);
                8
            }

            // --- 0x50..=0x5F: PUSH / POP ---
            0x50..=0x52 | 0x54..=0x56 => {
                // PUSH qq
                let val = self.get_qq(op);
                self.push16(val, bus);
                8
            }
            0x58..=0x5A | 0x5C..=0x5E => {
                // POP qq
                let val = self.pop16(bus);
                self.set_qq_pop(op, val);
                8
            }

            // --- 0x60..=0x6F: 8-bit ALU on A with direct or immediate ---
            0x60..=0x67 => {
                // ALU A, (0xFF00+n)
                let n = self.fetch8(bus);
                let val = self.read8(0xFF00 | u16::from(n), bus);
                let (res, new_f, wb) = alu::alu8(op, self.a, val, self.f);
                self.f = new_f;
                if wb {
                    self.a = res;
                }
                6
            }
            0x68..=0x6F => {
                // ALU A, n
                let n = self.fetch8(bus);
                let (res, new_f, wb) = alu::alu8(op, self.a, n, self.f);
                self.f = new_f;
                if wb {
                    self.a = res;
                }
                4
            }

            // --- 0x70..=0x7F: 16-bit ALU on HL with direct or immediate ---
            0x70..=0x77 => {
                // ALU HL, (0xFF00+n)
                let n = self.fetch8(bus);
                let val = self.read16(0xFF00 | u16::from(n), bus);
                let (res, new_f, wb) = alu::alu16(op, self.hl(), val, self.f);
                self.f = new_f;
                if wb {
                    self.set_hl(res);
                }
                8
            }
            0x78..=0x7F => {
                // ALU HL, mn
                let mn = self.fetch16(bus);
                let (res, new_f, wb) = alu::alu16(op, self.hl(), mn, self.f);
                self.f = new_f;
                if wb {
                    self.set_hl(res);
                }
                8
            }

            // --- 0x80..=0x8F: 8-bit INC / DEC ---
            0x80..=0x86 => {
                // INC r
                let val = self.get_r8(op);
                let (res, new_f) = alu::inc8(val, self.f);
                self.f = new_f;
                self.set_r8(op, res);
                2
            }
            0x87 => {
                // INC (0xFF00+n)
                let n = self.fetch8(bus);
                let ea = 0xFF00 | u16::from(n);
                let val = self.read8(ea, bus);
                let (res, new_f) = alu::inc8(val, self.f);
                self.f = new_f;
                self.write8(ea, res, bus);
                8
            }
            0x88..=0x8E => {
                // DEC r
                let val = self.get_r8(op);
                let (res, new_f) = alu::dec8(val, self.f);
                self.f = new_f;
                self.set_r8(op, res);
                2
            }
            0x8F => {
                // DEC (0xFF00+n)
                let n = self.fetch8(bus);
                let ea = 0xFF00 | u16::from(n);
                let val = self.read8(ea, bus);
                let (res, new_f) = alu::dec8(val, self.f);
                self.f = new_f;
                self.write8(ea, res, bus);
                8
            }

            // --- 0x90..=0x9F: 16-bit INC / DEC / INCW / DECW ---
            0x90..=0x92 | 0x94..=0x96 => {
                // INC rr (flags unaffected)
                let val = self.get_r16(op).wrapping_add(1);
                self.set_r16(op, val);
                4
            }
            0x97 => {
                // INCW (0xFF00+n)
                let n = self.fetch8(bus);
                let ea = 0xFF00 | u16::from(n);
                let val = self.read16(ea, bus);
                let (res, new_f) = alu::inc16_mem(val, self.f);
                self.f = new_f;
                self.write16(ea, res, bus);
                12
            }
            0x98..=0x9A | 0x9C..=0x9E => {
                // DEC rr (flags unaffected)
                let val = self.get_r16(op).wrapping_sub(1);
                self.set_r16(op, val);
                4
            }
            0x9F => {
                // DECW (0xFF00+n)
                let n = self.fetch8(bus);
                let ea = 0xFF00 | u16::from(n);
                let val = self.read16(ea, bus);
                let (res, new_f) = alu::dec16_mem(val, self.f);
                self.f = new_f;
                self.write16(ea, res, bus);
                12
            }

            // --- 0xA0..=0xAF: Accumulator rotates & BIT b, (0xFF00+n) ---
            0xA0 => {
                // RLCA
                let c = (self.a & 0x80) != 0;
                self.a = self.a.rotate_left(1);
                self.f = (self.f & !(flag::H | flag::N | flag::C)) | if c { flag::C } else { 0 };
                2
            }
            0xA1 => {
                // RRCA
                let c = (self.a & 0x01) != 0;
                self.a = self.a.rotate_right(1);
                self.f = (self.f & !(flag::H | flag::N | flag::C)) | if c { flag::C } else { 0 };
                2
            }
            0xA2 => {
                // RLA
                let old_c = (self.f & flag::C) != 0;
                let new_c = (self.a & 0x80) != 0;
                self.a = (self.a << 1) | u8::from(old_c);
                self.f =
                    (self.f & !(flag::H | flag::N | flag::C)) | if new_c { flag::C } else { 0 };
                2
            }
            0xA3 => {
                // RRA
                let old_c = (self.f & flag::C) != 0;
                let new_c = (self.a & 0x01) != 0;
                self.a = (self.a >> 1) | (u8::from(old_c) << 7);
                self.f =
                    (self.f & !(flag::H | flag::N | flag::C)) | if new_c { flag::C } else { 0 };
                2
            }
            0xA4..=0xA7 => {
                // SLAA, SRAA, SLLA, SRLA: C takes the bit shifted out; SLA and SLL both clear bit 0,
                // SRA keeps bit 7, SRL clears it.
                let a = self.a;
                let (res, c) = match op {
                    0xA4 | 0xA6 => (a << 1, a & 0x80 != 0),
                    0xA5 => ((a & 0x80) | (a >> 1), a & 0x01 != 0),
                    _ => (a >> 1, a & 0x01 != 0),
                };
                self.a = res;
                self.f = (self.f & !(flag::H | flag::N | flag::C)) | if c { flag::C } else { 0 };
                2
            }
            0xA8..=0xAF => {
                // BIT b, (0xFF00+n)
                let n = self.fetch8(bus);
                let val = self.read8(0xFF00 | u16::from(n), bus);
                self.f = alu::bit_flags(op & 7, val, self.f);
                6
            }

            // --- 0xB0..=0xBF: RES / SET b, (0xFF00+n) ---
            0xB0..=0xB7 => {
                // RES b, (0xFF00+n)
                let n = self.fetch8(bus);
                let ea = 0xFF00 | u16::from(n);
                let val = self.read8(ea, bus) & !(1u8 << (op & 7));
                self.write8(ea, val, bus);
                8
            }
            0xB8..=0xBF => {
                // SET b, (0xFF00+n)
                let n = self.fetch8(bus);
                let ea = 0xFF00 | u16::from(n);
                let val = self.read8(ea, bus) | (1u8 << (op & 7));
                self.write8(ea, val, bus);
                8
            }

            // --- 0xC0..=0xCF: JR cc, $+2+d8 ---
            0xC0..=0xCF => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                if alu::eval_cc(self.f, op & 0x0F) {
                    self.pc = self.pc.wrapping_add(d);
                    8
                } else {
                    4
                }
            }

            // --- 0xE0..=0xE7, 0xF0..=0xF3: Source memory prefixes ---
            0xE0..=0xE7 | 0xF0..=0xF3 => {
                let (ea, extra) = self.resolve_src_ea(op, bus);
                self.ea_bank = match op {
                    0xE4 | 0xF0 => self.bx,
                    0xE5 | 0xF1 => self.by,
                    _ => 0,
                };
                let op2 = self.fetch8(bus);
                extra + self.exec_src(ea, op2, bus)
            }

            // --- 0xE8..=0xEF, 0xF4..=0xF7: Destination / address memory prefixes ---
            0xE8..=0xEF | 0xF4..=0xF7 => {
                let (ea, extra) = self.resolve_dst_ea(op, bus);
                self.ea_bank = match op {
                    0xEC | 0xF4 => self.bx,
                    0xED | 0xF5 => self.by,
                    _ => 0,
                };
                let op2 = self.fetch8(bus);
                extra + self.exec_dst(ea, op2, bus)
            }

            // --- 0xF8..=0xFE: Register prefixes ---
            0xF8..=0xFE => {
                let g = op & 7;
                let op2 = self.fetch8(bus);
                self.exec_reg(g, op2, bus)
            }

            // --- 0xFF: SWI (Software Interrupt, vector 0x0010) ---
            0xFF => self.take_interrupt(vector::SWI, bus),

            // Unused / undefined opcodes act as 2-state NOPs.
            _ => 2,
        }
    }

    /// Resolves effective address and addressing overhead states for a `src` memory prefix
    /// (`0xE0..=0xE7`, `0xF0..=0xF3`).
    #[inline]
    fn resolve_src_ea(&mut self, prefix: u8, bus: &mut impl Bus) -> (u16, u32) {
        match prefix {
            0xE0 => (self.bc(), 0),
            0xE1 => (self.de(), 0),
            0xE2 => (self.hl(), 0),
            0xE3 => (self.fetch16(bus), 4),
            0xE4 => (self.ix, 0),
            0xE5 => (self.iy, 0),
            0xE6 => (self.sp, 0),
            0xE7 => (0xFF00 | u16::from(self.fetch8(bus)), 2),
            0xF0 => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                (self.ix.wrapping_add(d), 2)
            }
            0xF1 => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                (self.iy.wrapping_add(d), 2)
            }
            0xF2 => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                (self.sp.wrapping_add(d), 2)
            }
            // 0xF3: (HL+A) where A is sign-extended 8-bit (-128..=+127).
            _ => (self.hl().wrapping_add(self.a as i8 as i16 as u16), 2),
        }
    }

    /// Resolves effective address and addressing overhead states for a `dst` memory prefix
    /// (`0xE8..=0xEF`, `0xF4..=0xF7`).
    #[inline]
    fn resolve_dst_ea(&mut self, prefix: u8, bus: &mut impl Bus) -> (u16, u32) {
        match prefix {
            0xE8 => (self.bc(), 0),
            0xE9 => (self.de(), 0),
            0xEA => (self.hl(), 0),
            0xEB => (self.fetch16(bus), 4),
            0xEC => (self.ix, 0),
            0xED => (self.iy, 0),
            0xEE => (self.sp, 0),
            0xEF => (0xFF00 | u16::from(self.fetch8(bus)), 2),
            0xF4 => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                (self.ix.wrapping_add(d), 2)
            }
            0xF5 => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                (self.iy.wrapping_add(d), 2)
            }
            0xF6 => {
                let d = self.fetch8(bus) as i8 as i16 as u16;
                (self.sp.wrapping_add(d), 2)
            }
            // 0xF7: (HL+A) where A is sign-extended 8-bit (-128..=+127).
            _ => (self.hl().wrapping_add(self.a as i8 as i16 as u16), 2),
        }
    }

    /// Executes the 2nd opcode byte after a `src` memory prefix (`ea` is the effective address).
    fn exec_src(&mut self, ea: u16, op2: u8, bus: &mut impl Bus) -> u32 {
        match op2 {
            0x10 => {
                // RLD (ea)
                let old = self.read_ea8(ea, bus);
                let new_mem = (old << 4) | (self.a & 0x0F);
                self.a = (self.a & 0xF0) | (old >> 4);
                self.write_ea8(ea, new_mem, bus);
                self.set_rld_rrd_flags();
                12
            }
            0x11 => {
                // RRD (ea)
                let old = self.read_ea8(ea, bus);
                let new_mem = (old >> 4) | ((self.a & 0x0F) << 4);
                self.a = (self.a & 0xF0) | (old & 0x0F);
                self.write_ea8(ea, new_mem, bus);
                self.set_rld_rrd_flags();
                12
            }
            0x12 => {
                // MUL HL, (ea)
                let val = self.read_ea8(ea, bus);
                self.exec_mul(val);
                18
            }
            0x13 => {
                // DIV HL, (ea)
                let val = self.read_ea8(ea, bus);
                self.exec_div(val);
                24
            }
            0x14 => {
                // ADD IX, (ea)
                let val = self.read_ea16(ea, bus);
                let (res, new_f) = alu::add16(self.ix, val, self.f);
                self.ix = res;
                self.f = new_f;
                10
            }
            0x15 => {
                // ADD IY, (ea)
                let val = self.read_ea16(ea, bus);
                let (res, new_f) = alu::add16(self.iy, val, self.f);
                self.iy = res;
                self.f = new_f;
                10
            }
            0x16 => {
                // ADD SP, (ea)
                let val = self.read_ea16(ea, bus);
                let (res, new_f) = alu::add16(self.sp, val, self.f);
                self.sp = res;
                self.f = new_f;
                10
            }
            0x18..=0x1F => {
                // TSET b, (ea): test bit b -> Z, then set bit b
                let b = op2 & 7;
                let val = self.read_ea8(ea, bus);
                self.f = alu::bit_flags(b, val, self.f);
                self.write_ea8(ea, val | (1u8 << b), bus);
                10
            }
            0x28..=0x2E => {
                // LD r, (ea)
                let val = self.read_ea8(ea, bus);
                self.set_r8(op2, val);
                6
            }
            0x48..=0x4A | 0x4C..=0x4E => {
                // LD rr, (ea)
                let val = self.read_ea16(ea, bus);
                self.set_r16(op2, val);
                8
            }
            0x50..=0x52 | 0x54..=0x56 => {
                // EX (ea), rr
                let mem_val = self.read_ea16(ea, bus);
                let reg_val = self.get_r16(op2);
                self.write_ea16(ea, reg_val, bus);
                self.set_r16(op2, mem_val);
                14
            }
            0x60..=0x67 => {
                // ALU A, (ea)
                let val = self.read_ea8(ea, bus);
                let (res, new_f, wb) = alu::alu8(op2, self.a, val, self.f);
                self.f = new_f;
                if wb {
                    self.a = res;
                }
                6
            }
            0x68..=0x6F => {
                // ALU (ea), n
                let n = self.fetch8(bus);
                let val = self.read_ea8(ea, bus);
                let (res, new_f, wb) = alu::alu8(op2, val, n, self.f);
                self.f = new_f;
                if wb {
                    self.write_ea8(ea, res, bus);
                    10
                } else {
                    8
                }
            }
            0x70..=0x77 => {
                // ALU HL, (ea)
                let val = self.read_ea16(ea, bus);
                let (res, new_f, wb) = alu::alu16(op2, self.hl(), val, self.f);
                self.f = new_f;
                if wb {
                    self.set_hl(res);
                }
                8
            }
            0x87 => {
                // INC (ea)
                let val = self.read_ea8(ea, bus);
                let (res, new_f) = alu::inc8(val, self.f);
                self.f = new_f;
                self.write_ea8(ea, res, bus);
                8
            }
            0x8F => {
                // DEC (ea)
                let val = self.read_ea8(ea, bus);
                let (res, new_f) = alu::dec8(val, self.f);
                self.f = new_f;
                self.write_ea8(ea, res, bus);
                8
            }
            0x97 => {
                // INCW (ea)
                let val = self.read_ea16(ea, bus);
                let (res, new_f) = alu::inc16_mem(val, self.f);
                self.f = new_f;
                self.write_ea16(ea, res, bus);
                12
            }
            0x9F => {
                // DECW (ea)
                let val = self.read_ea16(ea, bus);
                let (res, new_f) = alu::dec16_mem(val, self.f);
                self.f = new_f;
                self.write_ea16(ea, res, bus);
                12
            }
            0xA0..=0xA7 => {
                // RLC/RRC/RL/RR/SLA/SRA/SLL/SRL (ea)
                let val = self.read_ea8(ea, bus);
                let (res, new_f) = alu::shift_rot(op2, val, self.f);
                self.f = new_f;
                self.write_ea8(ea, res, bus);
                8
            }
            0xA8..=0xAF => {
                // BIT b, (ea)
                let val = self.read_ea8(ea, bus);
                self.f = alu::bit_flags(op2 & 7, val, self.f);
                6
            }
            0xB0..=0xB7 => {
                // RES b, (ea)
                let val = self.read_ea8(ea, bus) & !(1u8 << (op2 & 7));
                self.write_ea8(ea, val, bus);
                8
            }
            0xB8..=0xBF => {
                // SET b, (ea)
                let val = self.read_ea8(ea, bus) | (1u8 << (op2 & 7));
                self.write_ea8(ea, val, bus);
                8
            }
            _ => 4,
        }
    }

    /// Executes the 2nd opcode byte after a `dst` / address memory prefix (`ea`).
    fn exec_dst(&mut self, ea: u16, op2: u8, bus: &mut impl Bus) -> u32 {
        match op2 {
            0x20..=0x26 => {
                // LD (ea), r
                let val = self.get_r8(op2);
                self.write_ea8(ea, val, bus);
                6
            }
            0x37 => {
                // LD (ea), n
                let n = self.fetch8(bus);
                self.write_ea8(ea, n, bus);
                8
            }
            0x38..=0x3A | 0x3C..=0x3E => {
                // LDA rr, ea
                self.set_r16(op2, ea);
                6
            }
            0x3F => {
                // LDW (ea), mn
                let mn = self.fetch16(bus);
                self.write_ea16(ea, mn, bus);
                12
            }
            0x40..=0x42 | 0x44..=0x46 => {
                // LD (ea), rr
                let val = self.get_r16(op2);
                self.write_ea16(ea, val, bus);
                8
            }
            0x68..=0x6F => {
                // ALU (ea), n
                let n = self.fetch8(bus);
                let val = self.read_ea8(ea, bus);
                let (res, new_f, wb) = alu::alu8(op2, val, n, self.f);
                self.f = new_f;
                if wb {
                    self.write_ea8(ea, res, bus);
                    10
                } else {
                    8
                }
            }
            0xC0..=0xCF => {
                // JP cc, ea
                if alu::eval_cc(self.f, op2 & 0x0F) {
                    self.pc = ea;
                    8
                } else {
                    6
                }
            }
            0xD0..=0xDF => {
                // CALL cc, ea
                if alu::eval_cc(self.f, op2 & 0x0F) {
                    self.push16(self.pc, bus);
                    self.pc = ea;
                    14
                } else {
                    6
                }
            }
            _ => 4,
        }
    }

    /// Executes the 2nd opcode byte after a `reg` prefix (`0xF8 + g`, `g = 0..=6`).
    fn exec_reg(&mut self, g: u8, op2: u8, bus: &mut impl Bus) -> u32 {
        match op2 {
            0x12 => {
                // MUL HL, g
                let val = self.get_r8(g);
                self.exec_mul(val);
                16
            }
            0x13 => {
                // DIV HL, g
                let val = self.get_r8(g);
                self.exec_div(val);
                22
            }
            0x14 if g != 3 => {
                // ADD IX, gg
                let val = self.get_r16(g);
                let (res, new_f) = alu::add16(self.ix, val, self.f);
                self.ix = res;
                self.f = new_f;
                8
            }
            0x15 if g != 3 => {
                // ADD IY, gg
                let val = self.get_r16(g);
                let (res, new_f) = alu::add16(self.iy, val, self.f);
                self.iy = res;
                self.f = new_f;
                8
            }
            0x16 if g != 3 => {
                // ADD SP, gg
                let val = self.get_r16(g);
                let (res, new_f) = alu::add16(self.sp, val, self.f);
                self.sp = res;
                self.f = new_f;
                8
            }
            0x18..=0x1F => {
                // TSET b, g
                let b = op2 & 7;
                let val = self.get_r8(g);
                self.f = alu::bit_flags(b, val, self.f);
                self.set_r8(g, val | (1u8 << b));
                6
            }
            0x30..=0x36 => {
                // LD r, g (r = op2 & 7, g = prefix & 7)
                let val = self.get_r8(g);
                self.set_r8(op2, val);
                4
            }
            0x38..=0x3A | 0x3C..=0x3E if g != 3 => {
                // LD rr, gg (rr = op2 & 7, gg = prefix & 7)
                let val = self.get_r16(g);
                self.set_r16(op2, val);
                6
            }
            0x58..=0x5F if g == 6 => {
                // Block transfer / search instructions (prefix 0xFE)
                self.exec_block(op2, bus)
            }
            0x60..=0x67 => {
                // ALU A, g
                let val = self.get_r8(g);
                let (res, new_f, wb) = alu::alu8(op2, self.a, val, self.f);
                self.f = new_f;
                if wb {
                    self.a = res;
                }
                4
            }
            0x68..=0x6F => {
                // ALU g, n
                let n = self.fetch8(bus);
                let val = self.get_r8(g);
                let (res, new_f, wb) = alu::alu8(op2, val, n, self.f);
                self.f = new_f;
                if wb {
                    self.set_r8(g, res);
                }
                6
            }
            0x70..=0x77 if g != 3 => {
                // ALU HL, gg
                let val = self.get_r16(g);
                let (res, new_f, wb) = alu::alu16(op2, self.hl(), val, self.f);
                self.f = new_f;
                if wb {
                    self.set_hl(res);
                }
                8
            }
            0xA0..=0xA7 => {
                // RLC/RRC/RL/RR/SLA/SRA/SLL/SRL g
                let val = self.get_r8(g);
                let (res, new_f) = alu::shift_rot(op2, val, self.f);
                self.f = new_f;
                self.set_r8(g, res);
                4
            }
            0xA8..=0xAF => {
                // BIT b, g
                let val = self.get_r8(g);
                self.f = alu::bit_flags(op2 & 7, val, self.f);
                4
            }
            0xB0..=0xB7 => {
                // RES b, g
                let val = self.get_r8(g) & !(1u8 << (op2 & 7));
                self.set_r8(g, val);
                4
            }
            0xB8..=0xBF => {
                // SET b, g
                let val = self.get_r8(g) | (1u8 << (op2 & 7));
                self.set_r8(g, val);
                4
            }
            0xD0..=0xDF if g == 6 => {
                // RET cc (prefix 0xFE)
                if alu::eval_cc(self.f, op2 & 0x0F) {
                    self.pc = self.pop16(bus);
                    14
                } else {
                    6
                }
            }
            _ => 4,
        }
    }

    /// Executes `LDI`, `LDIR`, `LDD`, `LDDR`, `CPI`, `CPIR`, `CPD`, `CPDR` (`0xFE 0x58..=0x5F`).
    fn exec_block(&mut self, op2: u8, bus: &mut impl Bus) -> u32 {
        match op2 {
            // LDI (0x58), LDIR (0x59), LDD (0x5A), LDDR (0x5B)
            0x58..=0x5B => {
                let dec = (op2 & 0x02) != 0;
                let repeat = (op2 & 0x01) != 0;
                let hl = self.hl();
                let de = self.de();
                let val = self.read8(hl, bus);
                self.write8(de, val, bus);
                if dec {
                    self.set_hl(hl.wrapping_sub(1));
                    self.set_de(de.wrapping_sub(1));
                } else {
                    self.set_hl(hl.wrapping_add(1));
                    self.set_de(de.wrapping_add(1));
                }
                let bc = self.bc().wrapping_sub(1);
                self.set_bc(bc);
                // H=0, N=0, V=(BC != 0); S, Z, I, X, C preserved.
                self.f &= !(flag::H | flag::V | flag::N);
                if bc != 0 {
                    self.f |= flag::V;
                    if repeat {
                        self.pc = self.pc.wrapping_sub(2);
                        return 18;
                    }
                }
                14
            }
            // CPI (0x5C), CPIR (0x5D), CPD (0x5E), CPDR (0x5F)
            0x5C..=0x5F => {
                let dec = (op2 & 0x02) != 0;
                let repeat = (op2 & 0x01) != 0;
                let hl = self.hl();
                let val = self.read8(hl, bus);
                let res = self.a.wrapping_sub(val);
                if dec {
                    self.set_hl(hl.wrapping_sub(1));
                } else {
                    self.set_hl(hl.wrapping_add(1));
                }
                let bc = self.bc().wrapping_sub(1);
                self.set_bc(bc);
                // S, Z, H from A - val; V = (BC != 0); N = 1; I, X, C preserved.
                let mut f = (self.f & (flag::I | flag::X | flag::C)) | flag::N;
                if (res & 0x80) != 0 {
                    f |= flag::S;
                }
                if res == 0 {
                    f |= flag::Z;
                }
                if (self.a & 0x0F) < (val & 0x0F) {
                    f |= flag::H;
                }
                if bc != 0 {
                    f |= flag::V;
                }
                self.f = f;
                if repeat && bc != 0 && res != 0 {
                    self.pc = self.pc.wrapping_sub(2);
                    return 18;
                }
                14
            }
            _ => 4,
        }
    }

    /// Unsigned 8x8 -> 16 multiply: `HL <- L * src`. Flags unaffected.
    #[inline]
    fn exec_mul(&mut self, src: u8) {
        let prod = u16::from(self.l) * u16::from(src);
        self.set_hl(prod);
    }

    /// Unsigned 16/8 -> 8q:8r divide: `L <- HL / src`, `H <- HL % src`.
    /// Sets `V = 1` on division by zero or quotient overflow (`H >= src`), else `V = 0`.
    #[inline]
    fn exec_div(&mut self, src: u8) {
        if src == 0 || self.h >= src {
            self.f |= flag::V;
        } else {
            let dividend = self.hl();
            let divisor = u16::from(src);
            self.l = (dividend / divisor) as u8;
            self.h = (dividend % divisor) as u8;
            self.f &= !flag::V;
        }
    }

    /// Updates `S`, `Z`, `H = 0`, `V = even parity(A)`, `N = 0` after `RLD` / `RRD`.
    #[inline]
    fn set_rld_rrd_flags(&mut self) {
        let mut f = self.f & (flag::I | flag::X | flag::C);
        if (self.a & 0x80) != 0 {
            f |= flag::S;
        }
        if self.a == 0 {
            f |= flag::Z;
        }
        if alu::even_parity8(self.a) {
            f |= flag::V;
        }
        self.f = f;
    }
}
