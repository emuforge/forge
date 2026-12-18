//! The integer instructions (manual appendix A) and the decode of the coprocessor ones.

use crate::cop0::sext32;
use crate::{Bus, Mips3, exc, status};

#[inline(always)]
const fn rs(op: u32) -> usize {
    ((op >> 21) & 31) as usize
}
#[inline(always)]
const fn rt(op: u32) -> usize {
    ((op >> 16) & 31) as usize
}
#[inline(always)]
const fn rd(op: u32) -> usize {
    ((op >> 11) & 31) as usize
}
#[inline(always)]
const fn sa(op: u32) -> u32 {
    (op >> 6) & 31
}
#[inline(always)]
const fn simm(op: u32) -> u64 {
    op as u16 as i16 as i64 as u64
}
#[inline(always)]
const fn uimm(op: u32) -> u64 {
    (op & 0xFFFF) as u64
}

impl Mips3 {
    #[inline(always)]
    pub(crate) fn execute<B: Bus>(&mut self, bus: &mut B, op: u32) {
        match op >> 26 {
            0x00 => self.exec_special(op),
            0x01 => self.exec_regimm(op),
            0x02 => self.jump(op, false),
            0x03 => self.jump(op, true),
            0x04 => self.branch(self.r[rs(op)] == self.r[rt(op)], op),
            0x05 => self.branch(self.r[rs(op)] != self.r[rt(op)], op),
            0x06 => self.branch(self.r[rs(op)] as i64 <= 0, op),
            0x07 => self.branch(self.r[rs(op)] as i64 > 0, op),
            0x08 => {
                let a = self.r[rs(op)] as i32;
                match a.checked_add(op as u16 as i16 as i32) {
                    Some(v) => self.r[rt(op)] = v as i64 as u64,
                    None => self.exception(exc::OV),
                }
            }
            0x09 => self.r[rt(op)] = sext32(self.r[rs(op)].wrapping_add(simm(op))),
            0x0A => self.r[rt(op)] = u64::from((self.r[rs(op)] as i64) < simm(op) as i64),
            0x0B => self.r[rt(op)] = u64::from(self.r[rs(op)] < simm(op)),
            0x0C => self.r[rt(op)] = self.r[rs(op)] & uimm(op),
            0x0D => self.r[rt(op)] = self.r[rs(op)] | uimm(op),
            0x0E => self.r[rt(op)] = self.r[rs(op)] ^ uimm(op),
            0x0F => self.r[rt(op)] = sext32(uimm(op) << 16),
            0x10 => self.exec_cop0(op),
            0x11 => self.exec_cop1(op),
            0x12 | 0x13 => self.cop_unusable((op >> 26) & 3),
            0x14 => self.branch_likely(self.r[rs(op)] == self.r[rt(op)], op),
            0x15 => self.branch_likely(self.r[rs(op)] != self.r[rt(op)], op),
            0x16 => self.branch_likely(self.r[rs(op)] as i64 <= 0, op),
            0x17 => self.branch_likely(self.r[rs(op)] as i64 > 0, op),
            0x18 => {
                let a = self.r[rs(op)] as i64;
                match a.checked_add(simm(op) as i64) {
                    Some(v) => self.r[rt(op)] = v as u64,
                    None => self.exception(exc::OV),
                }
            }
            0x19 => self.r[rt(op)] = self.r[rs(op)].wrapping_add(simm(op)),
            0x1A => self.ldl_ldr(bus, op, true),
            0x1B => self.ldl_ldr(bus, op, false),
            0x20 => {
                if let Some(v) = self.load8(bus, op) {
                    self.r[rt(op)] = v as i8 as i64 as u64;
                }
            }
            0x21 => {
                if let Some(v) = self.load16(bus, op) {
                    self.r[rt(op)] = v as i16 as i64 as u64;
                }
            }
            0x22 => self.lwl_lwr(bus, op, true),
            0x23 => {
                if let Some(v) = self.load32(bus, op) {
                    self.r[rt(op)] = v as i32 as i64 as u64;
                }
            }
            0x24 => {
                if let Some(v) = self.load8(bus, op) {
                    self.r[rt(op)] = u64::from(v);
                }
            }
            0x25 => {
                if let Some(v) = self.load16(bus, op) {
                    self.r[rt(op)] = u64::from(v);
                }
            }
            0x26 => self.lwl_lwr(bus, op, false),
            0x27 => {
                if let Some(v) = self.load32(bus, op) {
                    self.r[rt(op)] = u64::from(v);
                }
            }
            0x28 => {
                let v = self.r[rt(op)] as u8;
                if let Some(p) = self.data_addr::<true>(op, 0) {
                    bus.write_u8(p, v);
                }
            }
            0x29 => {
                let v = self.r[rt(op)] as u16;
                if let Some(p) = self.data_addr::<true>(op, 1) {
                    bus.write_u16(p, v);
                }
            }
            0x2A => self.swl_swr(bus, op, true),
            0x2B => {
                let v = self.r[rt(op)] as u32;
                if let Some(p) = self.data_addr::<true>(op, 3) {
                    bus.write_u32(p, v);
                }
            }
            0x2C => self.sdl_sdr(bus, op, true),
            0x2D => self.sdl_sdr(bus, op, false),
            0x2E => self.swl_swr(bus, op, false),
            // CACHE: the caches are not modelled.
            0x2F => {
                if !self.kernel && self.cp0.status & status::CU0 == 0 {
                    self.cop_unusable(0);
                }
            }
            0x30 => {
                // LL
                if let Some(p) = self.data_addr::<false>(op, 3) {
                    let v = bus.read_u32(p);
                    self.r[rt(op)] = v as i32 as i64 as u64;
                    self.ll_bit = true;
                    self.cp0.ll_addr = p >> 4;
                }
            }
            0x31 => self.lwc1(bus, op),
            0x32 | 0x36 | 0x3A | 0x3E => self.cop_unusable(2),
            0x34 => {
                // LLD
                if let Some(p) = self.data_addr::<false>(op, 7) {
                    self.r[rt(op)] = bus.read_u64(p);
                    self.ll_bit = true;
                    self.cp0.ll_addr = p >> 4;
                }
            }
            0x35 => self.ldc1(bus, op),
            0x37 => {
                if let Some(p) = self.data_addr::<false>(op, 7) {
                    self.r[rt(op)] = bus.read_u64(p);
                }
            }
            0x38 => {
                // SC
                let ok = self.ll_bit;
                let v = self.r[rt(op)] as u32;
                if let Some(p) = self.data_addr::<true>(op, 3) {
                    if ok {
                        bus.write_u32(p, v);
                    }
                    self.r[rt(op)] = u64::from(ok);
                }
            }
            0x39 => self.swc1(bus, op),
            0x3C => {
                // SCD
                let ok = self.ll_bit;
                let v = self.r[rt(op)];
                if let Some(p) = self.data_addr::<true>(op, 7) {
                    if ok {
                        bus.write_u64(p, v);
                    }
                    self.r[rt(op)] = u64::from(ok);
                }
            }
            0x3D => self.sdc1(bus, op),
            0x3F => {
                let v = self.r[rt(op)];
                if let Some(p) = self.data_addr::<true>(op, 7) {
                    bus.write_u64(p, v);
                }
            }
            _ => self.reserved(),
        }
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn reserved(&mut self) {
        self.exception(exc::RI);
    }

    /// Effective address of a load or store, checked for alignment (`align` is size - 1) and
    /// translated.
    #[inline(always)]
    pub(crate) fn data_addr<const STORE: bool>(&mut self, op: u32, align: u64) -> Option<u32> {
        let vaddr = self.r[rs(op)].wrapping_add(simm(op));
        if vaddr & align != 0 {
            self.address_error(vaddr, STORE);
            return None;
        }
        self.translate::<STORE>(vaddr)
    }

    #[inline(always)]
    fn load8<B: Bus>(&mut self, bus: &mut B, op: u32) -> Option<u8> {
        let p = self.data_addr::<false>(op, 0)?;
        Some(bus.read_u8(p))
    }

    #[inline(always)]
    fn load16<B: Bus>(&mut self, bus: &mut B, op: u32) -> Option<u16> {
        let p = self.data_addr::<false>(op, 1)?;
        Some(bus.read_u16(p))
    }

    #[inline(always)]
    fn load32<B: Bus>(&mut self, bus: &mut B, op: u32) -> Option<u32> {
        let p = self.data_addr::<false>(op, 3)?;
        Some(bus.read_u32(p))
    }

    /// Byte offset within a word counted from the most significant end, whatever the order.
    #[inline(always)]
    const fn be_offset(&self, vaddr: u64, size_mask: u64) -> u32 {
        let b = (vaddr & size_mask) as u32;
        if self.config.big_endian { b } else { size_mask as u32 - b }
    }

    fn lwl_lwr<B: Bus>(&mut self, bus: &mut B, op: u32, left: bool) {
        let vaddr = self.r[rs(op)].wrapping_add(simm(op));
        let Some(p) = self.translate::<false>(vaddr) else {
            return;
        };
        let w = bus.read_u32(p & !3);
        let b = self.be_offset(vaddr, 3);
        let reg = self.r[rt(op)] as u32;
        let v = if left {
            let keep = (1u32 << (8 * b)).wrapping_sub(1);
            (reg & keep) | (w << (8 * b))
        } else {
            let shift = 8 * (3 - b);
            let keep = !(u32::MAX >> shift);
            (reg & keep) | (w >> shift)
        };
        self.r[rt(op)] = v as i32 as i64 as u64;
    }

    fn swl_swr<B: Bus>(&mut self, bus: &mut B, op: u32, left: bool) {
        let vaddr = self.r[rs(op)].wrapping_add(simm(op));
        let Some(p) = self.translate::<true>(vaddr) else {
            return;
        };
        let p = p & !3;
        let w = bus.read_u32(p);
        let b = self.be_offset(vaddr, 3);
        let reg = self.r[rt(op)] as u32;
        let v = if left {
            let keep = !(u32::MAX >> (8 * b));
            (w & keep) | (reg >> (8 * b))
        } else {
            let shift = 8 * (3 - b);
            let keep = (1u32 << shift).wrapping_sub(1);
            (w & keep) | (reg << shift)
        };
        bus.write_u32(p, v);
    }

    fn ldl_ldr<B: Bus>(&mut self, bus: &mut B, op: u32, left: bool) {
        let vaddr = self.r[rs(op)].wrapping_add(simm(op));
        let Some(p) = self.translate::<false>(vaddr) else {
            return;
        };
        let d = bus.read_u64(p & !7);
        let b = self.be_offset(vaddr, 7);
        let reg = self.r[rt(op)];
        self.r[rt(op)] = if left {
            let keep = 1u64.checked_shl(8 * b).map_or(u64::MAX, |x| x - 1);
            (reg & keep) | (d << (8 * b))
        } else {
            let shift = 8 * (7 - b);
            let keep = !(u64::MAX >> shift);
            (reg & keep) | (d >> shift)
        };
    }

    fn sdl_sdr<B: Bus>(&mut self, bus: &mut B, op: u32, left: bool) {
        let vaddr = self.r[rs(op)].wrapping_add(simm(op));
        let Some(p) = self.translate::<true>(vaddr) else {
            return;
        };
        let p = p & !7;
        let d = bus.read_u64(p);
        let b = self.be_offset(vaddr, 7);
        let reg = self.r[rt(op)];
        let v = if left {
            let keep = !(u64::MAX >> (8 * b));
            (d & keep) | (reg >> (8 * b))
        } else {
            let shift = 8 * (7 - b);
            let keep = 1u64.checked_shl(shift).map_or(u64::MAX, |x| x - 1);
            (d & keep) | (reg << shift)
        };
        bus.write_u64(p, v);
    }

    /// A branch: the delay slot runs, then the target if `taken`.
    #[inline(always)]
    fn branch(&mut self, taken: bool, op: u32) {
        if taken {
            self.npc = self.pc.wrapping_add(simm(op) << 2);
            if self.npc <= self.cur_pc {
                self.note_back_branch();
            }
        } else {
            self.note_not_taken();
        }
        self.next_delay = true;
    }

    /// A branch likely: the delay slot runs only if `taken`.
    #[inline(always)]
    fn branch_likely(&mut self, taken: bool, op: u32) {
        if taken {
            self.npc = self.pc.wrapping_add(simm(op) << 2);
            self.next_delay = true;
            if self.npc <= self.cur_pc {
                self.note_back_branch();
            }
        } else {
            self.note_not_taken();
            self.pc = self.npc;
            self.npc = self.npc.wrapping_add(4);
        }
    }

    #[inline(always)]
    fn jump(&mut self, op: u32, link: bool) {
        if link {
            self.r[31] = self.cur_pc.wrapping_add(8);
        }
        self.npc = (self.pc & !0x0FFF_FFFF) | u64::from((op & 0x03FF_FFFF) << 2);
        self.next_delay = true;
    }

    fn exec_regimm(&mut self, op: u32) {
        let v = self.r[rs(op)] as i64;
        let link = self.cur_pc.wrapping_add(8);
        match rt(op) {
            0x00 => self.branch(v < 0, op),
            0x01 => self.branch(v >= 0, op),
            0x02 => self.branch_likely(v < 0, op),
            0x03 => self.branch_likely(v >= 0, op),
            0x08 => self.trap_if(v >= simm(op) as i64),
            0x09 => self.trap_if(v as u64 >= simm(op)),
            0x0A => self.trap_if(v < simm(op) as i64),
            0x0B => self.trap_if((v as u64) < simm(op)),
            0x0C => self.trap_if(v as u64 == simm(op)),
            0x0E => self.trap_if(v as u64 != simm(op)),
            0x10 => {
                self.r[31] = link;
                self.branch(v < 0, op);
            }
            0x11 => {
                self.r[31] = link;
                self.branch(v >= 0, op);
            }
            0x12 => {
                self.r[31] = link;
                self.branch_likely(v < 0, op);
            }
            0x13 => {
                self.r[31] = link;
                self.branch_likely(v >= 0, op);
            }
            _ => self.reserved(),
        }
    }

    #[inline(always)]
    fn trap_if(&mut self, cond: bool) {
        if cond {
            self.exception(exc::TR);
        }
    }

    #[inline(always)]
    fn exec_special(&mut self, op: u32) {
        let (s, t, d) = (rs(op), rt(op), rd(op));
        let a = self.r[s];
        let b = self.r[t];
        match op & 0x3F {
            0x00 => self.r[d] = sext32(b << sa(op)),
            0x02 => self.r[d] = sext32(u64::from(b as u32 >> sa(op))),
            0x03 => self.r[d] = ((b as i32) >> sa(op)) as i64 as u64,
            0x04 => self.r[d] = sext32(b << (a & 31)),
            0x06 => self.r[d] = sext32(u64::from(b as u32 >> (a & 31))),
            0x07 => self.r[d] = ((b as i32) >> (a & 31)) as i64 as u64,
            0x08 => {
                self.npc = a;
                self.next_delay = true;
            }
            0x09 => {
                self.r[d] = self.cur_pc.wrapping_add(8);
                self.npc = a;
                self.next_delay = true;
            }
            0x0C => self.exception(exc::SYS),
            0x0D => self.exception(exc::BP),
            0x0F => {}
            0x10 => {
                self.hilo_wait(true);
                self.r[d] = self.hi;
            }
            0x11 => self.hi = a,
            0x12 => {
                self.hilo_wait(false);
                self.r[d] = self.lo;
            }
            0x13 => self.lo = a,
            0x14 => self.r[d] = b << (a & 63),
            0x16 => self.r[d] = b >> (a & 63),
            0x17 => self.r[d] = ((b as i64) >> (a & 63)) as u64,
            0x18 => {
                let p = i64::from(a as i32) * i64::from(b as i32);
                self.set_hilo(sext32((p >> 32) as u64), sext32(p as u64), 0);
            }
            0x19 => {
                let p = u64::from(a as u32) * u64::from(b as u32);
                self.set_hilo(sext32(p >> 32), sext32(p), 0);
            }
            0x1A => {
                let (n, m) = (a as i32, b as i32);
                let (q, r) = if m == 0 {
                    (if n < 0 { 1 } else { -1 }, n)
                } else {
                    (n.wrapping_div(m), n.wrapping_rem(m))
                };
                self.set_hilo(r as i64 as u64, q as i64 as u64, 1);
            }
            0x1B => {
                let (n, m) = (a as u32, b as u32);
                let (q, r) = n.checked_div(m).map_or((u32::MAX, n), |q| (q, n % m));
                self.set_hilo(sext32(u64::from(r)), sext32(u64::from(q)), 1);
            }
            0x1C => {
                let p = i128::from(a as i64) * i128::from(b as i64);
                self.set_hilo((p >> 64) as u64, p as u64, 2);
            }
            0x1D => {
                let p = u128::from(a) * u128::from(b);
                self.set_hilo((p >> 64) as u64, p as u64, 2);
            }
            0x1E => {
                let (n, m) = (a as i64, b as i64);
                let (q, r) = if m == 0 {
                    (if n < 0 { 1 } else { -1 }, n)
                } else {
                    (n.wrapping_div(m), n.wrapping_rem(m))
                };
                self.set_hilo(r as u64, q as u64, 3);
            }
            0x1F => {
                let (q, r) = a.checked_div(b).map_or((u64::MAX, a), |q| (q, a % b));
                self.set_hilo(r, q, 3);
            }
            0x20 => match (a as i32).checked_add(b as i32) {
                Some(v) => self.r[d] = v as i64 as u64,
                None => self.exception(exc::OV),
            },
            0x21 => self.r[d] = sext32(a.wrapping_add(b)),
            0x22 => match (a as i32).checked_sub(b as i32) {
                Some(v) => self.r[d] = v as i64 as u64,
                None => self.exception(exc::OV),
            },
            0x23 => self.r[d] = sext32(a.wrapping_sub(b)),
            0x24 => self.r[d] = a & b,
            0x25 => self.r[d] = a | b,
            0x26 => self.r[d] = a ^ b,
            0x27 => self.r[d] = !(a | b),
            0x2A => self.r[d] = u64::from((a as i64) < (b as i64)),
            0x2B => self.r[d] = u64::from(a < b),
            0x2C => match (a as i64).checked_add(b as i64) {
                Some(v) => self.r[d] = v as u64,
                None => self.exception(exc::OV),
            },
            0x2D => self.r[d] = a.wrapping_add(b),
            0x2E => match (a as i64).checked_sub(b as i64) {
                Some(v) => self.r[d] = v as u64,
                None => self.exception(exc::OV),
            },
            0x2F => self.r[d] = a.wrapping_sub(b),
            0x30 => self.trap_if((a as i64) >= (b as i64)),
            0x31 => self.trap_if(a >= b),
            0x32 => self.trap_if((a as i64) < (b as i64)),
            0x33 => self.trap_if(a < b),
            0x34 => self.trap_if(a == b),
            0x36 => self.trap_if(a != b),
            0x38 => self.r[d] = b << sa(op),
            0x3A => self.r[d] = b >> sa(op),
            0x3B => self.r[d] = ((b as i64) >> sa(op)) as u64,
            0x3C => self.r[d] = b << (sa(op) + 32),
            0x3E => self.r[d] = b >> (sa(op) + 32),
            0x3F => self.r[d] = ((b as i64) >> (sa(op) + 32)) as u64,
            _ => self.reserved(),
        }
    }

    /// Writes `HI`/`LO` and when they are ready: `kind` 0 `MULT`, 1 `DIV`, 2 `DMULT`, 3 `DDIV`.
    #[inline(always)]
    fn set_hilo(&mut self, hi: u64, lo: u64, kind: usize) {
        self.hi = hi;
        self.lo = lo;
        let lat = self.config.model.muldiv_cycles()[kind & 3];
        self.hilo_ready = self.cycles + u64::from(lat);
    }

    /// The `MFHI`/`MFLO` interlock (table 2.2).
    #[inline(always)]
    fn hilo_wait(&mut self, _hi: bool) {
        if self.cycles < self.hilo_ready {
            self.cycles = self.hilo_ready;
        }
    }

    fn exec_cop0(&mut self, op: u32) {
        if !self.kernel && self.cp0.status & status::CU0 == 0 {
            self.cop_unusable(0);
            return;
        }
        match rs(op) {
            0x00 => self.r[rt(op)] = sext32(self.read_cp0(rd(op))),
            0x01 => self.r[rt(op)] = self.read_cp0(rd(op)),
            0x04 => {
                let v = sext32(self.r[rt(op)]);
                self.write_cp0(rd(op), v);
            }
            0x05 => {
                let v = self.r[rt(op)];
                self.write_cp0(rd(op), v);
            }
            0x10..=0x1F => match op & 0x3F {
                0x01 => self.tlbr(),
                0x02 => self.tlbwi(),
                0x06 => self.tlbwr(),
                0x08 => self.tlbp(),
                0x18 => self.eret(),
                0x20 => {
                    self.waiting = true;
                    self.refresh_stop();
                }
                _ => self.reserved(),
            },
            _ => self.reserved(),
        }
    }
}
