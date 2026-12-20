//! The instructions, with the data sheet's cycles of each.

use crate::{Arm26, Bus, FLAG_C, FLAG_I, FLAG_N, FLAG_V, FLAG_Z, FLAGS, PC_MASK, mode, vector};

/// For each condition, the flag nibbles (`NZCV`, as a bit number) where it holds.
const CONDITIONS: [u16; 16] = conditions();

const fn conditions() -> [u16; 16] {
    let mut table = [0u16; 16];
    let mut f = 0;
    while f < 16 {
        let (n, z, c, v) = (f & 8 != 0, f & 4 != 0, f & 2 != 0, f & 1 != 0);
        let holds = [
            z,
            !z,
            c,
            !c,
            n,
            !n,
            v,
            !v,
            c && !z,
            !c || z,
            n == v,
            n != v,
            !z && n == v,
            z || n != v,
            true,
            false,
        ];
        let mut i = 0;
        while i < 16 {
            if holds[i] {
                table[i] |= 1 << f;
            }
            i += 1;
        }
        f += 1;
    }
    table
}

/// `a + b + carry` with its carry out and signed overflow, as flag bits.
#[inline(always)]
const fn add(a: u32, b: u32, carry: u32) -> (u32, u32) {
    let wide = a as u64 + b as u64 + carry as u64;
    let d = wide as u32;
    let c = ((wide >> 32) as u32) << 29;
    let v = ((!(a ^ b) & (a ^ d)) >> 31) << 28;
    (d, c | v)
}

/// The `N` and `Z` flags of `d`.
#[inline(always)]
const fn nz(d: u32) -> u32 {
    (d & FLAG_N) | if d == 0 { FLAG_Z } else { 0 }
}

impl Arm26 {
    /// `Rn` as a first operand or base: `R15` gives the program counter alone, `ahead` bytes past
    /// the next instruction.
    #[inline(always)]
    fn rn(&self, n: u32, ahead: u32) -> u32 {
        let n = (n & 15) as usize;
        if n == 15 { self.pc.wrapping_add(ahead) & PC_MASK } else { self.r[n] }
    }

    /// `Rm`, or a stored register: `R15` gives the program counter with the status bits.
    #[inline(always)]
    fn rm(&self, n: u32, ahead: u32) -> u32 {
        let n = (n & 15) as usize;
        if n == 15 { (self.pc.wrapping_add(ahead) & PC_MASK) | self.psr } else { self.r[n] }
    }

    /// Writes the program counter, which refills the pipeline.
    #[inline(always)]
    fn jump(&mut self, to: u32) {
        self.pc = to & PC_MASK;
        self.cycles += self.costs.refill;
    }

    #[inline(always)]
    fn carry(&self) -> u32 {
        (self.psr >> 29) & 1
    }

    /// `Rm` shifted by a constant: the value and the shifter's carry out (0 or 1).
    #[inline(always)]
    fn shift_const(&self, op: u32) -> (u32, u32) {
        let v = self.rm(op, 4);
        let n = (op >> 7) & 31;
        if op & 0xFE0 == 0 {
            return (v, self.carry());
        }
        match (op >> 5) & 3 {
            0 => (v << n, (v >> (32 - n)) & 1),
            1 if n == 0 => (0, v >> 31),
            1 => (v >> n, (v >> (n - 1)) & 1),
            2 if n == 0 => (((v as i32) >> 31) as u32, v >> 31),
            2 => (((v as i32) >> n) as u32, (v >> (n - 1)) & 1),
            // ROR #0 is RRX.
            _ if n == 0 => ((self.carry() << 31) | (v >> 1), v & 1),
            _ => (v.rotate_right(n), (v >> (n - 1)) & 1),
        }
    }

    /// `Rm` shifted by the low byte of `Rs`, which takes an internal cycle: `R15` is then
    /// 12 bytes ahead of the instruction.
    #[inline(always)]
    fn shift_reg(&self, op: u32) -> (u32, u32) {
        let v = self.rm(op, 8);
        let n = self.rn(op >> 8, 8) & 0xFF;
        if n == 0 {
            return (v, self.carry());
        }
        match ((op >> 5) & 3, n) {
            (0, 1..=31) => (v << n, (v >> (32 - n)) & 1),
            (0, 32) => (0, v & 1),
            (1, 1..=31) => (v >> n, (v >> (n - 1)) & 1),
            (1, 32) => (0, v >> 31),
            (2, 1..=31) => (((v as i32) >> n) as u32, (v >> (n - 1)) & 1),
            (2, _) => (((v as i32) >> 31) as u32, v >> 31),
            (3, _) => {
                let r = v.rotate_right(n & 31);
                (r, r >> 31)
            }
            _ => (0, 0),
        }
    }

    /// Runs the instruction at the program counter.
    #[inline(always)]
    pub(crate) fn exec<B: Bus>(&mut self, bus: &mut B) {
        let op = bus.fetch(self.pc);
        self.pc = self.pc.wrapping_add(4) & PC_MASK;
        let cond = op >> 28;
        if cond != 14 && CONDITIONS[cond as usize] >> (self.psr >> 28) & 1 == 0 {
            self.cycles += self.costs.s;
            return;
        }
        match (op >> 25) & 7 {
            0 => {
                if op & 0x10 == 0 {
                    let (b, c) = self.shift_const(op);
                    self.data(op, b, c, 4);
                } else if op & 0x80 == 0 {
                    self.cycles += self.costs.i;
                    let (b, c) = self.shift_reg(op);
                    self.data(op, b, c, 8);
                } else {
                    self.multiply_or_swap(bus, op);
                }
            }
            1 => {
                let n = (op >> 7) & 30;
                let b = (op & 0xFF).rotate_right(n);
                let c = if n == 0 { self.carry() } else { b >> 31 };
                self.data(op, b, c, 4);
            }
            2 => self.transfer(bus, op, op & 0xFFF),
            3 => {
                if op & 0x10 != 0 {
                    self.undefined();
                } else {
                    let off = self.shift_const(op).0;
                    self.transfer(bus, op, off);
                }
            }
            4 => self.block(bus, op),
            5 => {
                let here = self.pc.wrapping_sub(4);
                if op & 1 << 24 != 0 {
                    self.r[14] = self.pc | self.psr;
                }
                let to = self.pc.wrapping_add(4).wrapping_add((((op << 8) as i32) >> 6) as u32);
                self.cycles += self.costs.s;
                self.jump(to);
                self.spin.branched(here, self.pc);
            }
            _ => {
                if op >> 24 & 15 == 15 {
                    let clocks = self.costs.s + self.costs.refill;
                    self.enter(self.pc, mode::SVC, FLAG_I, vector::SWI, clocks);
                } else {
                    self.coprocessor(bus, op);
                }
            }
        }
    }

    /// `CDP`, `MCR` and `MRC`, if the board has a coprocessor that answers.
    #[inline(never)]
    fn coprocessor<B: Bus>(&mut self, bus: &mut B, op: u32) {
        let (load, transfer) = (op & 1 << 20 != 0, op & 0x10 != 0);
        let rd = ((op >> 12) & 15) as usize;
        let val = if transfer && !load { self.rm(rd as u32, 8) } else { 0 };
        let answer = if op >> 24 & 15 == 14 { bus.coprocessor(op, val) } else { None };
        let Some((val, clocks)) = answer else {
            self.undefined();
            return;
        };
        self.cycles += u64::from(clocks);
        self.look = true;
        if transfer && load {
            if rd == 15 {
                // An MRC to R15 sets the flags alone.
                self.psr = (self.psr & !FLAGS) | (val & FLAGS);
            } else {
                self.r[rd] = val;
            }
        }
    }

    #[cold]
    fn undefined(&mut self) {
        let clocks = self.costs.s + self.costs.refill + self.costs.i;
        self.enter(self.pc, mode::SVC, FLAG_I, vector::UNDEFINED, clocks);
    }

    /// Data processing: 1S, and a refill when it writes `R15`.
    #[inline(always)]
    fn data(&mut self, op: u32, b: u32, shift_carry: u32, ahead: u32) {
        self.cycles += self.costs.s;
        let a = self.rn(op >> 16, ahead);
        let old = self.psr;
        // The logical operations take C from the shifter and leave V.
        let logic = (shift_carry << 29) | (old & FLAG_V);
        let (d, cv) = match (op >> 21) & 15 {
            0 | 8 => (a & b, logic),
            1 | 9 => (a ^ b, logic),
            2 | 10 => add(a, !b, 1),
            3 => add(b, !a, 1),
            4 | 11 => add(a, b, 0),
            5 => add(a, b, (old >> 29) & 1),
            6 => add(a, !b, (old >> 29) & 1),
            7 => add(b, !a, (old >> 29) & 1),
            12 => (a | b, logic),
            13 => (b, logic),
            14 => (a & !b, logic),
            _ => (!b, logic),
        };
        let rd = ((op >> 12) & 15) as usize;
        let test = op & 0x0180_0000 == 0x0100_0000;
        if op & 1 << 20 != 0 {
            if rd == 15 {
                self.set_psr(d);
                if test {
                    self.cycles += self.costs.status;
                }
            } else {
                self.psr = (old & !FLAGS) | nz(d) | (cv & (FLAG_C | FLAG_V));
            }
        }
        if !test {
            if rd == 15 {
                self.jump(d);
            } else {
                self.r[rd] = d;
            }
        }
    }

    /// `MUL`, `MLA` (1S, and an internal cycle for each two bits of `Rs` that the Booth
    /// multiplier goes through, 1 to 16) and `SWP` (1S + 2N + 1I).
    #[inline(never)]
    fn multiply_or_swap<B: Bus>(&mut self, bus: &mut B, op: u32) {
        match op & 0x0FC0_00F0 {
            0x90 => {
                let rs = self.rn(op >> 8, 4);
                let acc = if op & 1 << 21 != 0 { self.rn(op >> 12, 4) } else { 0 };
                let d = self.rm(op, 4).wrapping_mul(rs).wrapping_add(acc);
                let steps = ((32 - rs.leading_zeros()) / 2 + 1).min(self.costs.multiply);
                self.cycles += self.costs.s + u64::from(steps) * self.costs.i;
                let rd = ((op >> 16) & 15) as usize;
                if rd != 15 {
                    self.r[rd] = d;
                }
                if op & 1 << 20 != 0 {
                    self.psr = (self.psr & !(FLAG_N | FLAG_Z)) | nz(d);
                }
            }
            _ if op & 0x0FB0_0FF0 == 0x0100_0090 => {
                self.cycles += self.costs.s + 2 * self.costs.n + self.costs.i;
                let now = self.cycles;
                let (addr, src) = (self.rn(op >> 16, 4), self.rm(op, 4));
                let d = if op & 1 << 22 != 0 {
                    let d = u32::from(bus.read8(addr, now));
                    bus.write8(addr, src as u8, now);
                    d
                } else {
                    let d = bus.read32(addr & !3, now).rotate_right((addr & 3) * 8);
                    bus.write32(addr & !3, src, now);
                    d
                };
                self.look = true;
                let rd = ((op >> 12) & 15) as usize;
                if rd != 15 {
                    self.r[rd] = d;
                }
            }
            _ => self.undefined(),
        }
    }

    /// `LDR` (1S + 1N + 1I) and `STR` (2N), word and byte.
    #[inline(always)]
    fn transfer<B: Bus>(&mut self, bus: &mut B, op: u32, off: u32) {
        let rn = ((op >> 16) & 15) as usize;
        let base = self.rn(op >> 16, 4);
        let moved = if op & 1 << 23 != 0 { base.wrapping_add(off) } else { base.wrapping_sub(off) };
        let pre = op & 1 << 24 != 0;
        let addr = if pre { moved } else { base };
        // Post-indexing always writes the base back; its W bit asks for a user-mode access.
        let write_back = (!pre || op & 1 << 21 != 0) && rn != 15;
        let rd = ((op >> 12) & 15) as usize;
        self.look = true;
        if op & 1 << 20 != 0 {
            self.cycles += self.costs.ldr;
            let now = self.cycles;
            let d = if op & 1 << 22 != 0 {
                u32::from(bus.read8(addr, now))
            } else {
                // A word off its boundary comes rotated, the addressed byte lowest.
                bus.read32(addr & !3, now).rotate_right((addr & 3) * 8)
            };
            if write_back {
                self.r[rn] = moved;
            }
            if rd == 15 {
                self.jump(d.wrapping_add(self.costs.jump_round));
            } else {
                self.r[rd] = d;
            }
        } else {
            self.cycles += self.costs.str;
            let now = self.cycles;
            let d = self.rm(rd as u32, 8);
            if op & 1 << 22 != 0 {
                bus.write8(addr, d as u8, now);
            } else {
                bus.write32(addr & !3, d, now);
            }
            if write_back {
                self.r[rn] = moved;
            }
        }
    }

    /// `LDM` (nS + 1N + 1I) and `STM` ((n - 1)S + 2N).
    #[inline(never)]
    fn block<B: Bus>(&mut self, bus: &mut B, op: u32) {
        let rn = ((op >> 16) & 15) as usize;
        let base = self.rn(op >> 16, 4);
        let list = op & 0xFFFF;
        let count = list.count_ones();
        let bytes = count * 4;
        let up = op & 1 << 23 != 0;
        let before = op & 1 << 24 != 0;
        // Registers go to rising addresses, the lowest first, whichever way the base moves.
        let moved = if up { base.wrapping_add(bytes) } else { base.wrapping_sub(bytes) };
        let low = if up { base } else { moved };
        let mut addr = (if before == up { low.wrapping_add(4) } else { low }) & !3;
        let write_back = op & 1 << 21 != 0 && rn != 15;
        let s = op & 1 << 22 != 0;
        let load = op & 1 << 20 != 0;
        // S without a load of R15 moves the user bank's registers.
        let user = s && !(load && list & 0x8000 != 0) && self.psr & 3 != mode::USER;
        let own = self.psr & 3;
        self.look = true;
        if load {
            self.cycles += u64::from(count) * self.costs.s + self.costs.n + self.costs.i;
            let now = self.cycles;
            if write_back {
                self.r[rn] = moved;
            }
            if user {
                self.set_mode(mode::USER);
            }
            let mut left = list & 0x7FFF;
            while left != 0 {
                self.r[left.trailing_zeros() as usize] = bus.read32(addr, now);
                addr = addr.wrapping_add(4);
                left &= left - 1;
            }
            if user {
                self.set_mode(own);
            }
            if list & 0x8000 != 0 {
                let d = bus.read32(addr, now);
                if s {
                    self.set_psr(d);
                }
                self.jump(d);
            }
        } else {
            self.cycles += u64::from(count.max(1) - 1) * self.costs.s + 2 * self.costs.n;
            let now = self.cycles;
            if user {
                self.set_mode(mode::USER);
            }
            let mut left = list;
            let mut first = true;
            while left != 0 {
                let d = self.rm(left.trailing_zeros(), 8);
                bus.write32(addr, d, now);
                addr = addr.wrapping_add(4);
                left &= left - 1;
                // The base is written back after the first transfer: a base stored later in
                // the list is the new one.
                if first && write_back && !user {
                    self.r[rn] = moved;
                }
                first = false;
            }
            if user {
                self.set_mode(own);
                if write_back {
                    self.r[rn] = moved;
                }
            }
        }
    }
}
