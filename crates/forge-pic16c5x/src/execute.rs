//! Instruction decode and execution for all 33 Microchip PIC16C5X 12-bit baseline instructions
//! (DS30453 Table 8-2).

use crate::{Bus, Cpu, option, status};

/// Side effects and cycle count produced by executing a single 12-bit instruction.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ExecOutcome {
    /// Total instruction cycles taken by this instruction (`1` or `2`).
    pub cycles: u32,
    /// Whether `TMR0` was written during cycle 1 (triggers 2-cycle increment inhibit).
    pub tmr0_written: bool,
    /// Whether `CLRWDT` or `SLEEP` cleared the WDT during cycle 1.
    pub wdt_cleared: bool,
}

impl ExecOutcome {
    const ONE: Self = Self { cycles: 1, tmr0_written: false, wdt_cleared: false };
    const TWO: Self = Self { cycles: 2, tmr0_written: false, wdt_cleared: false };
}

impl Cpu {
    /// Sets or clears a single flag bit in `STATUS`.
    #[inline(always)]
    fn set_flag(&mut self, mask: u8, on: bool) {
        if on {
            self.status |= mask;
        } else {
            self.status &= !mask;
        }
    }

    /// Updates `STATUS.Z` from an 8-bit ALU result.
    #[inline(always)]
    fn update_z(&mut self, result: u8) {
        self.set_flag(status::Z, result == 0);
    }

    /// Stores `result` to `W` (`d == false`) or the resolved file register (`d == true`).
    /// Returns `(pcl_written, tmr0_written)`.
    #[inline(always)]
    fn store_dest(
        &mut self,
        bus: &mut impl Bus,
        resolved: Option<u8>,
        to_file: bool,
        result: u8,
    ) -> (bool, bool) {
        if to_file {
            self.write_file(bus, resolved, result)
        } else {
            self.w = result;
            (false, false)
        }
    }

    /// Decodes and executes one 12-bit instruction word `op` (`0x000..=0xFFF`).
    ///
    /// `self.pc` must already point to the instruction following `op`.
    pub(crate) fn execute(&mut self, bus: &mut impl Bus, op: u16) -> ExecOutcome {
        let f = (op & 0x01F) as u8;
        let to_file = (op & 0x020) != 0;

        match op {
            // 0x000: NOP (and unimplemented 0x001, 0x008..=0x01F)
            0x000 | 0x001 | 0x008..=0x01F => ExecOutcome::ONE,

            // 0x002: OPTION - load OPTION register from W (6 bits)
            0x002 => {
                self.option = self.w & option::MASK;
                ExecOutcome::ONE
            }

            // 0x003: SLEEP - clear WDT (and prescaler if PSA=1), set /TO=1, /PD=0, halt
            0x003 => {
                self.wdt_counter = 0;
                if (self.option & option::PSA) != 0 {
                    self.prescaler = 0;
                }
                self.status = (self.status | status::NOT_TO) & !status::NOT_PD;
                self.sleeping = true;
                ExecOutcome { cycles: 1, tmr0_written: false, wdt_cleared: true }
            }

            // 0x004: CLRWDT - clear WDT (and prescaler if PSA=1), set /TO=1, /PD=1
            0x004 => {
                self.wdt_counter = 0;
                if (self.option & option::PSA) != 0 {
                    self.prescaler = 0;
                }
                self.status |= status::NOT_TO | status::NOT_PD;
                ExecOutcome { cycles: 1, tmr0_written: false, wdt_cleared: true }
            }

            // 0x005: TRIS 5 (TRISA)
            0x005 => {
                self.tris_a = self.w;
                bus.write_port_a(self.port_a_output());
                ExecOutcome::ONE
            }

            // 0x006: TRIS 6 (TRISB)
            0x006 => {
                self.tris_b = self.w;
                bus.write_port_b(self.port_b_output());
                ExecOutcome::ONE
            }

            // 0x007: TRIS 7 (TRISC on PIC16C55/57; no-op on PIC16C54/56/58)
            0x007 => {
                if self.variant.has_port_c() {
                    self.tris_c = self.w;
                    bus.write_port_c(self.port_c_output());
                }
                ExecOutcome::ONE
            }

            // 0x020..=0x03F: MOVWF f - move W to f (no flags)
            0x020..=0x03F => {
                let resolved = self.resolve_file_addr(f);
                let (pcl, tmr0) = self.write_file(bus, resolved, self.w);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x040..=0x05F: CLRW - clear W (Z=1)
            0x040..=0x05F => {
                self.w = 0;
                self.status |= status::Z;
                ExecOutcome::ONE
            }

            // 0x060..=0x07F: CLRF f - clear f (Z=1)
            0x060..=0x07F => {
                let resolved = self.resolve_file_addr(f);
                let (pcl, tmr0) = self.write_file(bus, resolved, 0);
                self.status |= status::Z;
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x080..=0x0BF: SUBWF f, d - f - W (C, DC, Z; C/DC are not-borrow)
            0x080..=0x0BF => {
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved);
                let w = self.w;
                let diff = u16::from(val) + u16::from(!w) + 1;
                let low = (val & 0x0F) + ((!w) & 0x0F) + 1;
                let res = diff as u8;
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.set_flag(status::C, diff > 0xFF);
                self.set_flag(status::DC, low > 0x0F);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x0C0..=0x0FF: DECF f, d - f - 1 (Z)
            0x0C0..=0x0FF => {
                let resolved = self.resolve_file_addr(f);
                let res = self.read_file(bus, resolved).wrapping_sub(1);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x100..=0x13F: IORWF f, d - W | f (Z)
            0x100..=0x13F => {
                let resolved = self.resolve_file_addr(f);
                let res = self.w | self.read_file(bus, resolved);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x140..=0x17F: ANDWF f, d - W & f (Z)
            0x140..=0x17F => {
                let resolved = self.resolve_file_addr(f);
                let res = self.w & self.read_file(bus, resolved);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x180..=0x1BF: XORWF f, d - W ^ f (Z)
            0x180..=0x1BF => {
                let resolved = self.resolve_file_addr(f);
                let res = self.w ^ self.read_file(bus, resolved);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x1C0..=0x1FF: ADDWF f, d - W + f (C, DC, Z)
            0x1C0..=0x1FF => {
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved);
                let w = self.w;
                let sum = u16::from(w) + u16::from(val);
                let low = (w & 0x0F) + (val & 0x0F);
                let res = sum as u8;
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.set_flag(status::C, sum > 0xFF);
                self.set_flag(status::DC, low > 0x0F);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x200..=0x23F: MOVF f, d - move f to d (Z)
            0x200..=0x23F => {
                let resolved = self.resolve_file_addr(f);
                let res = self.read_file(bus, resolved);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x240..=0x27F: COMF f, d - ~f (Z)
            0x240..=0x27F => {
                let resolved = self.resolve_file_addr(f);
                let res = !self.read_file(bus, resolved);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x280..=0x2BF: INCF f, d - f + 1 (Z)
            0x280..=0x2BF => {
                let resolved = self.resolve_file_addr(f);
                let res = self.read_file(bus, resolved).wrapping_add(1);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.update_z(res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x2C0..=0x2FF: DECFSZ f, d - decrement f, skip if 0 (no flags)
            0x2C0..=0x2FF => {
                let resolved = self.resolve_file_addr(f);
                let res = self.read_file(bus, resolved).wrapping_sub(1);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                let skipped = res == 0;
                if skipped {
                    self.pc = self.pc.wrapping_add(1) & self.variant.pc_mask();
                }
                ExecOutcome {
                    cycles: if pcl || skipped { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x300..=0x33F: RRF f, d - rotate right f through Carry (C only)
            0x300..=0x33F => {
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved);
                let old_c = (self.status & status::C) != 0;
                let new_c = (val & 0x01) != 0;
                let res = (val >> 1) | if old_c { 0x80 } else { 0 };
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.set_flag(status::C, new_c);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x340..=0x37F: RLF f, d - rotate left f through Carry (C only)
            0x340..=0x37F => {
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved);
                let old_c = (self.status & status::C) != 0;
                let new_c = (val & 0x80) != 0;
                let res = (val << 1) | u8::from(old_c);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                self.set_flag(status::C, new_c);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x380..=0x3BF: SWAPF f, d - swap nibbles of f (no flags)
            0x380..=0x3BF => {
                let resolved = self.resolve_file_addr(f);
                let res = self.read_file(bus, resolved).rotate_left(4);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x3C0..=0x3FF: INCFSZ f, d - increment f, skip if 0 (no flags)
            0x3C0..=0x3FF => {
                let resolved = self.resolve_file_addr(f);
                let res = self.read_file(bus, resolved).wrapping_add(1);
                let (pcl, tmr0) = self.store_dest(bus, resolved, to_file, res);
                let skipped = res == 0;
                if skipped {
                    self.pc = self.pc.wrapping_add(1) & self.variant.pc_mask();
                }
                ExecOutcome {
                    cycles: if pcl || skipped { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x400..=0x4FF: BCF f, b - clear bit b in f (no flags)
            0x400..=0x4FF => {
                let bit = ((op >> 5) & 0x07) as u8;
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved) & !(1u8 << bit);
                let (pcl, tmr0) = self.write_file(bus, resolved, val);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x500..=0x5FF: BSF f, b - set bit b in f (no flags)
            0x500..=0x5FF => {
                let bit = ((op >> 5) & 0x07) as u8;
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved) | (1u8 << bit);
                let (pcl, tmr0) = self.write_file(bus, resolved, val);
                ExecOutcome {
                    cycles: if pcl { 2 } else { 1 },
                    tmr0_written: tmr0,
                    wdt_cleared: false,
                }
            }

            // 0x600..=0x6FF: BTFSC f, b - bit test f, skip if clear (no flags)
            0x600..=0x6FF => {
                let bit = ((op >> 5) & 0x07) as u8;
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved);
                if (val & (1u8 << bit)) == 0 {
                    self.pc = self.pc.wrapping_add(1) & self.variant.pc_mask();
                    ExecOutcome::TWO
                } else {
                    ExecOutcome::ONE
                }
            }

            // 0x700..=0x7FF: BTFSS f, b - bit test f, skip if set (no flags)
            0x700..=0x7FF => {
                let bit = ((op >> 5) & 0x07) as u8;
                let resolved = self.resolve_file_addr(f);
                let val = self.read_file(bus, resolved);
                if (val & (1u8 << bit)) != 0 {
                    self.pc = self.pc.wrapping_add(1) & self.variant.pc_mask();
                    ExecOutcome::TWO
                } else {
                    ExecOutcome::ONE
                }
            }

            // 0x800..=0x8FF: RETLW k - return with literal k in W (2 cycles, no flags)
            0x800..=0x8FF => {
                self.w = (op & 0xFF) as u8;
                self.pc = self.pop_stack();
                ExecOutcome::TWO
            }

            // 0x900..=0x9FF: CALL k - push PC, clear PC<8>, load PA1:PA0 and k (2 cycles)
            0x900..=0x9FF => {
                self.push_stack(self.pc);
                let page = u16::from((self.status >> 5) & 0x03) << 9;
                self.pc = (page | (op & 0x0FF)) & self.variant.pc_mask();
                ExecOutcome::TWO
            }

            // 0xA00..=0xBFF: GOTO k - load PA1:PA0 and 9-bit k into PC (2 cycles)
            0xA00..=0xBFF => {
                let page = u16::from((self.status >> 5) & 0x03) << 9;
                self.pc = (page | (op & 0x1FF)) & self.variant.pc_mask();
                ExecOutcome::TWO
            }

            // 0xC00..=0xCFF: MOVLW k - move literal k to W (no flags)
            0xC00..=0xCFF => {
                self.w = (op & 0xFF) as u8;
                ExecOutcome::ONE
            }

            // 0xD00..=0xDFF: IORLW k - W | k (Z)
            0xD00..=0xDFF => {
                self.w |= (op & 0xFF) as u8;
                self.update_z(self.w);
                ExecOutcome::ONE
            }

            // 0xE00..=0xEFF: ANDLW k - W & k (Z)
            0xE00..=0xEFF => {
                self.w &= (op & 0xFF) as u8;
                self.update_z(self.w);
                ExecOutcome::ONE
            }

            // 0xF00..=0xFFF: XORLW k - W ^ k (Z)
            0xF00..=0xFFF => {
                self.w ^= (op & 0xFF) as u8;
                self.update_z(self.w);
                ExecOutcome::ONE
            }

            _ => unreachable!("opcode masked to 12 bits"),
        }
    }
}
