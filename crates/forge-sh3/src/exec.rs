//! Runs one decoded block.
//!
//! Cycles are counted by the block: each instruction knows how many the ones before it took, so
//! only a wait (a cache miss, the bus) and the block's end touch the counter.

use crate::{
    Bus, Sh3, TraceLine,
    code::{Block, Code, sys},
    sr,
};

/// What a decoded instruction does. `n` and `m` are its registers, `i` its immediate.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum K {
    // Data
    Mov,
    MovI,
    Add,
    AddI,
    AddC,
    AddV,
    Sub,
    SubC,
    SubV,
    Neg,
    NegC,
    And,
    AndI,
    Or,
    OrI,
    Xor,
    XorI,
    Not,
    Tst,
    TstI,
    SwapB,
    SwapW,
    Xtrct,
    ExtSB,
    ExtSW,
    ExtUB,
    ExtUW,
    CmpEq,
    CmpEqI,
    CmpHs,
    CmpGe,
    CmpHi,
    CmpGt,
    CmpPl,
    CmpPz,
    CmpStr,
    Dt,
    MovT,
    RotL,
    RotR,
    RotCL,
    RotCR,
    ShAL,
    ShAR,
    ShLL,
    ShLR,
    ShLLn,
    ShLRn,
    ShAD,
    ShLD,
    MulL,
    MulU,
    MulS,
    DMulU,
    DMulS,
    MacL,
    MacW,
    Div0U,
    Div0S,
    Div1,
    ClrT,
    SetT,
    ClrS,
    SetS,
    ClrMac,
    Nop,
    Pref,
    // Loads: @(i, Rm), @Rm+, @(R0, Rm), @(i, GBR), @i
    LdB,
    LdW,
    LdL,
    LdBP,
    LdWP,
    LdLP,
    LdBX,
    LdWX,
    LdLX,
    LdBG,
    LdWG,
    LdLG,
    LdWC,
    LdLC,
    // Stores: @(i, Rn), @-Rn, @(R0, Rn), @(i, GBR)
    StB,
    StW,
    StL,
    StBD,
    StWD,
    StLD,
    StBX,
    StWX,
    StLX,
    StBG,
    StWG,
    StLG,
    // Read and write
    TstB,
    AndB,
    OrB,
    XorB,
    Tas,
    // System registers (`m`)
    Stc,
    StcM,
    Ldc,
    LdcM,
    LdcSr,
    LdcMSr,
    // Leaving the block, and what comes before a delay slot
    Bt,
    Bf,
    Bts,
    Bfs,
    BtLatched,
    BfLatched,
    // A comparison and the branch on it: bit 0 of `i` set when the branch has no delay slot
    TstBt,
    TstBf,
    TstIBt,
    TstIBf,
    DtBf,
    CmpEqBt,
    CmpEqBf,
    CmpGtBt,
    CmpGtBf,
    CmpHiBt,
    CmpHiBf,
    Jmp,
    JmpReg,
    JmpLatched,
    Rts,
    Rte,
    RteSr,
    LatchT,
    LatchR,
    LatchPr,
    SetPr,
    Trapa,
    Sleep,
    Illegal,
    SlotIllegal,
    // The next cache line of code, and the next block
    Line,
    End,
}

/// How a block ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Anything but the next.
    Other,
    /// A branch to a fixed address, which may close a loop.
    Loop,
}

/// What else a run of a block does.
pub trait Mode {
    /// Calls the trace before each instruction.
    const TRACE: bool;
    /// Notes whether a write to RAM changed anything.
    const TRIAL: bool;
}

/// Nothing else.
pub struct Plain;
/// An instruction trace.
pub struct Trace;
/// One turn of a loop that may only wait.
pub struct Trial;

impl Mode for Plain {
    const TRACE: bool = false;
    const TRIAL: bool = false;
}
impl Mode for Trace {
    const TRACE: bool = true;
    const TRIAL: bool = false;
}
impl Mode for Trial {
    const TRACE: bool = false;
    const TRIAL: bool = true;
}

impl Sh3 {
    #[inline(always)]
    fn ld4<B: Bus>(&mut self, bus: &mut B, addr: u32, cyc: u8) -> u32 {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        if let Some(&w) = bus.ram().as_chunks::<4>().0.get(off.rotate_right(2) as usize) {
            if self.cache.mru[(addr >> 4 & 0xFF) as usize] != addr >> 4 {
                self.load_line(addr, 4, cyc);
            }
            return u32::from_be_bytes(w);
        }
        self.read_slow(bus, addr, 4, cyc)
    }

    #[inline(always)]
    fn ld2<B: Bus>(&mut self, bus: &mut B, addr: u32, cyc: u8) -> u32 {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        if let Some(&w) = bus.ram().as_chunks::<2>().0.get(off.rotate_right(1) as usize) {
            if self.cache.mru[(addr >> 4 & 0xFF) as usize] != addr >> 4 {
                self.load_line(addr, 2, cyc);
            }
            return i32::from(i16::from_be_bytes(w)) as u32;
        }
        i32::from(self.read_slow(bus, addr, 2, cyc) as i16) as u32
    }

    #[inline(always)]
    fn ld1<B: Bus>(&mut self, bus: &mut B, addr: u32, cyc: u8) -> u32 {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        if let Some(&b) = bus.ram().get(off as usize) {
            if self.cache.mru[(addr >> 4 & 0xFF) as usize] != addr >> 4 {
                self.load_line(addr, 1, cyc);
            }
            return i32::from(b as i8) as u32;
        }
        i32::from(self.read_slow(bus, addr, 1, cyc) as i8) as u32
    }

    /// After a write to RAM: whether the block has to end because code was written over.
    #[inline(always)]
    fn stored<B: Bus>(&mut self, bus: &B, addr: u32, size: u32, cyc: u8) -> bool {
        if self.cache.mru_w[(addr >> 4 & 0xFF) as usize] != addr >> 4 {
            self.store_line(bus, addr, size, cyc);
            return self.code_stale;
        }
        false
    }

    #[inline(always)]
    fn st4<B: Bus, M: Mode>(&mut self, bus: &mut B, addr: u32, val: u32, cyc: u8) -> bool {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        let ram = bus.ram_mut().as_chunks_mut::<4>().0;
        if let Some(w) = ram.get_mut(off.rotate_right(2) as usize) {
            if M::TRIAL && *w != val.to_be_bytes() {
                self.spin.changed = true;
            }
            *w = val.to_be_bytes();
            return self.stored(bus, addr, 4, cyc);
        }
        self.write_slow(bus, addr, 4, val, cyc)
    }

    #[inline(always)]
    fn st2<B: Bus, M: Mode>(&mut self, bus: &mut B, addr: u32, val: u32, cyc: u8) -> bool {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        let ram = bus.ram_mut().as_chunks_mut::<2>().0;
        if let Some(w) = ram.get_mut(off.rotate_right(1) as usize) {
            let v = (val as u16).to_be_bytes();
            if M::TRIAL && *w != v {
                self.spin.changed = true;
            }
            *w = v;
            return self.stored(bus, addr, 2, cyc);
        }
        self.write_slow(bus, addr, 2, val, cyc)
    }

    #[inline(always)]
    fn st1<B: Bus, M: Mode>(&mut self, bus: &mut B, addr: u32, val: u32, cyc: u8) -> bool {
        let off = (addr & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        if let Some(b) = bus.ram_mut().get_mut(off as usize) {
            if M::TRIAL && *b != val as u8 {
                self.spin.changed = true;
            }
            *b = val as u8;
            return self.stored(bus, addr, 1, cyc);
        }
        self.write_slow(bus, addr, 1, val, cyc)
    }

    /// Reads outside main RAM: on-chip registers, ROM, the board. Misaligned reads, which an SH-3
    /// refuses with an address error, use the aligned address.
    #[cold]
    #[inline(never)]
    fn read_slow<B: Bus>(&mut self, bus: &mut B, addr: u32, size: u32, cyc: u8) -> u32 {
        let addr = addr & !(size - 1);
        let phys = addr & 0x1FFF_FFFF;
        let at = self.cycles + u64::from(cyc);
        if addr >= 0xE000_0000 || phys >> 26 == 1 {
            self.spin.limit = self.spin.limit.min(self.on.stable_until(addr, at));
            self.cycles += 4;
            return self.on_read(bus, addr, size, at);
        }
        let off = phys.wrapping_sub(bus.ram_base());
        if (off as usize) < bus.ram().len() {
            // A misaligned address in main RAM.
            return match size {
                4 => self.ld4(bus, addr, cyc),
                _ => self.ld2(bus, addr, cyc) & 0xFFFF,
            };
        }
        if bus.is_rom(phys) {
            if self.cache.mru[(addr >> 4 & 0xFF) as usize] != addr >> 4 {
                self.load_line(addr, size, cyc);
            }
        } else {
            self.spin.limit = self.spin.limit.min(bus.stable_until(phys, at));
            self.cycles += self.cache.bus_read(phys, size, at);
        }
        bus.read(phys, size, at)
    }

    /// Writes outside main RAM; whether the block has to end.
    #[cold]
    #[inline(never)]
    fn write_slow<B: Bus>(&mut self, bus: &mut B, addr: u32, size: u32, val: u32, cyc: u8) -> bool {
        let addr = addr & !(size - 1);
        let phys = addr & 0x1FFF_FFFF;
        let at = self.cycles + u64::from(cyc);
        self.spin.changed = true;
        if addr >= 0xE000_0000 || phys >> 26 == 1 {
            self.cycles += 4;
            self.on_write(bus, addr, size, val, at);
            return self.code_stale;
        }
        let off = phys.wrapping_sub(bus.ram_base()) as usize;
        if off < bus.ram().len() {
            // A misaligned address in main RAM.
            return match size {
                4 => self.st4::<B, Trial>(bus, addr, val, cyc),
                _ => self.st2::<B, Trial>(bus, addr, val, cyc),
            };
        }
        self.cycles += self.cache.bus_write(phys, size, at);
        bus.write(phys, size, val, at);
        false
    }

    fn get_sys(&self, s: u8) -> u32 {
        match s {
            sys::SR => self.sr(),
            sys::GBR => self.gbr,
            sys::VBR => self.vbr,
            sys::SSR => self.ssr,
            sys::SPC => self.spc,
            sys::MACH => self.mach,
            sys::MACL => self.macl,
            sys::PR => self.pr,
            _ => self.bank[usize::from(s & 7)],
        }
    }

    fn set_sys(&mut self, s: u8, v: u32) {
        match s {
            sys::SR => self.set_sr(v),
            sys::GBR => self.gbr = v,
            sys::VBR => self.vbr = v,
            sys::SSR => self.ssr = v,
            sys::SPC => self.spc = v,
            sys::MACH => self.mach = v,
            sys::MACL => self.macl = v,
            sys::PR => self.pr = v,
            _ => self.bank[usize::from(s & 7)] = v,
        }
    }

    #[inline]
    fn div1(&mut self, n: usize, m: usize) {
        let old_q = self.srx & sr::Q != 0;
        let mm = self.srx & sr::M != 0;
        let q = self.r[n] >> 31 != 0;
        let v = self.r[n] << 1 | self.t;
        let (res, carry) =
            if old_q == mm { v.overflowing_sub(self.r[m]) } else { v.overflowing_add(self.r[m]) };
        self.r[n] = res;
        let q = q ^ mm ^ carry;
        self.srx = self.srx & !sr::Q | if q { sr::Q } else { 0 };
        self.t = u32::from(q == mm);
    }

    #[inline]
    fn mac(&self) -> i64 {
        (u64::from(self.mach) << 32 | u64::from(self.macl)) as i64
    }

    #[inline]
    fn set_mac(&mut self, v: i64) {
        self.mach = (v as u64 >> 32) as u32;
        self.macl = v as u32;
    }

    fn mac_l(&mut self, a: u32, b: u32) {
        let p = i64::from(a as i32) * i64::from(b as i32);
        if self.srx & sr::S != 0 {
            // 48-bit saturation.
            let acc = self.mac() << 16 >> 16;
            const MAX: i64 = (1 << 47) - 1;
            self.set_mac(acc.saturating_add(p).clamp(-MAX - 1, MAX));
        } else {
            self.set_mac(self.mac().wrapping_add(p));
        }
    }

    fn mac_w(&mut self, a: u32, b: u32) {
        let p = i32::from(a as i16) * i32::from(b as i16);
        if self.srx & sr::S != 0 {
            let (v, over) = (self.macl as i32).overflowing_add(p);
            if over {
                self.mach |= 1;
                self.macl = if p < 0 { 0x8000_0000 } else { 0x7FFF_FFFF };
            } else {
                self.macl = v as u32;
            }
        } else {
            self.set_mac(self.mac().wrapping_add(i64::from(p)));
        }
    }

    /// Leaves the block at `pc`, `cyc` cycles after its start.
    #[inline(always)]
    fn leave(&mut self, pc: u32, cyc: u32, exit: Exit) -> Exit {
        self.pc = pc;
        self.cycles += u64::from(cyc);
        exit
    }

    /// Leaves the block after instruction `i`, which wrote over code; when only the branch of its
    /// delay slot is left, goes on (`None`).
    #[cold]
    #[inline(never)]
    fn leave_stale(&mut self, code: &Code, i: usize) -> Option<Exit> {
        let pc = code.pcs[i];
        // A delay slot comes before its branch here, and after it in memory.
        if code.ops.get(i + 1).is_some_and(|o| is_delayed(o.k)) && code.pcs[i + 1] < pc {
            return None;
        }
        let cyc = u32::from(code.ops[i].cyc) + 1;
        Some(self.leave(pc.wrapping_add(2), cyc, Exit::Other))
    }

    #[cold]
    #[inline(never)]
    fn trace(&self, code: &Code, i: usize, line: &mut dyn FnMut(TraceLine)) {
        use K::*;
        let (ops, pcs) = (&code.ops, &code.pcs);
        let o = &ops[i];
        if is_delayed(o.k) || matches!(o.k, Line | End | LatchT | LatchR | LatchPr | SetPr | RteSr)
        {
            return;
        }
        let mut t = TraceLine {
            pc: pcs[i],
            sr: self.sr(),
            r: self.r,
            cycles: self.cycles + u64::from(o.cyc),
        };
        if let Some(next) = ops.get(i + 1)
            && is_delayed(next.k)
        {
            line(TraceLine { pc: pcs[i + 1], ..t });
            t.cycles += 1;
        }
        line(t);
    }

    /// [`Sh3::exec`] for the rare modes, once in the program and not in each loop that uses it.
    #[inline(never)]
    pub(crate) fn exec_apart<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        code: &Code,
        block: Block,
        line: &mut dyn FnMut(TraceLine),
    ) -> Exit {
        self.exec::<B, M>(bus, code, block, line)
    }

    /// Runs `ops` from the first to where the block is left.
    #[allow(clippy::too_many_lines)]
    #[inline(always)]
    pub(crate) fn exec<B: Bus, M: Mode>(
        &mut self,
        bus: &mut B,
        code: &Code,
        block: Block,
        line: &mut dyn FnMut(TraceLine),
    ) -> Exit {
        let first = block.start as usize;
        macro_rules! stale {
            ($i:expr) => {
                if let Some(e) = self.leave_stale(code, first + $i) {
                    return e;
                }
            };
        }
        macro_rules! fused {
            ($o:expr, $t:expr, $taken:expr) => {{
                let t = $t;
                self.t = u32::from(t);
                if t == $taken {
                    let target = $o.imm;
                    let cyc = u32::from($o.cyc) + 2 + (target & 1);
                    return self.leave(target & !1, cyc, Exit::Loop);
                }
            }};
        }
        for (idx, o) in code.ops[first..first + usize::from(block.len)].iter().enumerate() {
            if M::TRACE {
                self.trace(code, first + idx, line);
            }
            let n = usize::from(o.n & 15);
            let m = usize::from(o.m & 15);
            let i = o.imm;
            match o.k {
                K::Mov => self.r[n] = self.r[m],
                K::MovI => self.r[n] = i,
                K::Add => self.r[n] = self.r[n].wrapping_add(self.r[m]),
                K::AddI => self.r[n] = self.r[n].wrapping_add(i),
                K::AddC => {
                    let v = u64::from(self.r[n]) + u64::from(self.r[m]) + u64::from(self.t);
                    self.r[n] = v as u32;
                    self.t = (v >> 32) as u32;
                }
                K::AddV => {
                    let (v, o) = (self.r[n] as i32).overflowing_add(self.r[m] as i32);
                    self.r[n] = v as u32;
                    self.t = u32::from(o);
                }
                K::Sub => self.r[n] = self.r[n].wrapping_sub(self.r[m]),
                K::SubC => {
                    let v = u64::from(self.r[n])
                        .wrapping_sub(u64::from(self.r[m]))
                        .wrapping_sub(u64::from(self.t));
                    self.r[n] = v as u32;
                    self.t = (v >> 32) as u32 & 1;
                }
                K::SubV => {
                    let (v, o) = (self.r[n] as i32).overflowing_sub(self.r[m] as i32);
                    self.r[n] = v as u32;
                    self.t = u32::from(o);
                }
                K::Neg => self.r[n] = self.r[m].wrapping_neg(),
                K::NegC => {
                    let v = 0u64.wrapping_sub(u64::from(self.r[m])).wrapping_sub(u64::from(self.t));
                    self.r[n] = v as u32;
                    self.t = (v >> 32) as u32 & 1;
                }
                K::And => self.r[n] &= self.r[m],
                K::AndI => self.r[0] &= i,
                K::Or => self.r[n] |= self.r[m],
                K::OrI => self.r[0] |= i,
                K::Xor => self.r[n] ^= self.r[m],
                K::XorI => self.r[0] ^= i,
                K::Not => self.r[n] = !self.r[m],
                K::Tst => self.t = u32::from(self.r[n] & self.r[m] == 0),
                K::TstI => self.t = u32::from(self.r[0] & i == 0),
                K::SwapB => {
                    let v = self.r[m];
                    self.r[n] = v & 0xFFFF_0000 | (v & 0xFF) << 8 | v >> 8 & 0xFF;
                }
                K::SwapW => self.r[n] = self.r[m].rotate_left(16),
                K::Xtrct => self.r[n] = self.r[m] << 16 | self.r[n] >> 16,
                K::ExtSB => self.r[n] = i32::from(self.r[m] as i8) as u32,
                K::ExtSW => self.r[n] = i32::from(self.r[m] as i16) as u32,
                K::ExtUB => self.r[n] = self.r[m] & 0xFF,
                K::ExtUW => self.r[n] = self.r[m] & 0xFFFF,
                K::CmpEq => self.t = u32::from(self.r[n] == self.r[m]),
                K::CmpEqI => self.t = u32::from(self.r[0] == i),
                K::CmpHs => self.t = u32::from(self.r[n] >= self.r[m]),
                K::CmpGe => self.t = u32::from(self.r[n] as i32 >= self.r[m] as i32),
                K::CmpHi => self.t = u32::from(self.r[n] > self.r[m]),
                K::CmpGt => self.t = u32::from(self.r[n] as i32 > self.r[m] as i32),
                K::CmpPl => self.t = u32::from(self.r[n] as i32 > 0),
                K::CmpPz => self.t = u32::from(self.r[n] as i32 >= 0),
                K::CmpStr => {
                    let x = (self.r[n] ^ self.r[m]).to_be_bytes();
                    self.t = u32::from(x.contains(&0));
                }
                K::Dt => {
                    self.r[n] = self.r[n].wrapping_sub(1);
                    self.t = u32::from(self.r[n] == 0);
                }
                K::MovT => self.r[n] = self.t,
                K::RotL => {
                    self.r[n] = self.r[n].rotate_left(1);
                    self.t = self.r[n] & 1;
                }
                K::RotR => {
                    self.t = self.r[n] & 1;
                    self.r[n] = self.r[n].rotate_right(1);
                }
                K::RotCL => {
                    let v = self.r[n];
                    self.r[n] = v << 1 | self.t;
                    self.t = v >> 31;
                }
                K::RotCR => {
                    let v = self.r[n];
                    self.r[n] = v >> 1 | self.t << 31;
                    self.t = v & 1;
                }
                K::ShAL | K::ShLL => {
                    self.t = self.r[n] >> 31;
                    self.r[n] <<= 1;
                }
                K::ShAR => {
                    self.t = self.r[n] & 1;
                    self.r[n] = (self.r[n] as i32 >> 1) as u32;
                }
                K::ShLR => {
                    self.t = self.r[n] & 1;
                    self.r[n] >>= 1;
                }
                K::ShLLn => self.r[n] <<= i & 31,
                K::ShLRn => self.r[n] >>= i & 31,
                K::ShAD => {
                    let (v, s) = (self.r[n], self.r[m]);
                    self.r[n] = if s as i32 >= 0 {
                        v << (s & 31)
                    } else if s & 31 == 0 {
                        (v as i32 >> 31) as u32
                    } else {
                        (v as i32 >> (32 - (s & 31))) as u32
                    };
                }
                K::ShLD => {
                    let (v, s) = (self.r[n], self.r[m]);
                    self.r[n] = if s as i32 >= 0 {
                        v << (s & 31)
                    } else if s & 31 == 0 {
                        0
                    } else {
                        v >> (32 - (s & 31))
                    };
                }
                K::MulL => self.macl = self.r[n].wrapping_mul(self.r[m]),
                K::MulU => self.macl = (self.r[n] & 0xFFFF) * (self.r[m] & 0xFFFF),
                K::MulS => {
                    let (a, b) = (self.r[n] as i16, self.r[m] as i16);
                    self.macl = (i32::from(a) * i32::from(b)) as u32;
                }
                K::DMulU => {
                    let v = u64::from(self.r[n]) * u64::from(self.r[m]);
                    self.set_mac(v as i64);
                }
                K::DMulS => {
                    let v = i64::from(self.r[n] as i32) * i64::from(self.r[m] as i32);
                    self.set_mac(v);
                }
                K::MacL => {
                    let a = self.ld4(bus, self.r[n], o.cyc);
                    self.r[n] = self.r[n].wrapping_add(4);
                    let b = self.ld4(bus, self.r[m], o.cyc);
                    self.r[m] = self.r[m].wrapping_add(4);
                    self.mac_l(a, b);
                }
                K::MacW => {
                    let a = self.ld2(bus, self.r[n], o.cyc);
                    self.r[n] = self.r[n].wrapping_add(2);
                    let b = self.ld2(bus, self.r[m], o.cyc);
                    self.r[m] = self.r[m].wrapping_add(2);
                    self.mac_w(a, b);
                }
                K::Div0U => {
                    self.srx &= !(sr::Q | sr::M);
                    self.t = 0;
                }
                K::Div0S => {
                    let (a, b) = (self.r[n] >> 31, self.r[m] >> 31);
                    self.srx = self.srx & !(sr::Q | sr::M) | a << 8 | b << 9;
                    self.t = a ^ b;
                }
                K::Div1 => self.div1(n, m),
                K::ClrT => self.t = 0,
                K::SetT => self.t = 1,
                K::ClrS => self.srx &= !sr::S,
                K::SetS => self.srx |= sr::S,
                K::ClrMac => {
                    self.mach = 0;
                    self.macl = 0;
                }
                K::Nop => {}
                K::Pref => {
                    let a = self.r[n];
                    if self.cache.mru[(a >> 4 & 0xFF) as usize] != a >> 4 && a < 0xE000_0000 {
                        // Filled while the program goes on: the line is in, nothing is charged.
                        let c = self.cycles;
                        self.load_line(a, 4, o.cyc);
                        self.cycles = c;
                    }
                }

                K::LdB => self.r[n] = self.ld1(bus, self.r[m].wrapping_add(i), o.cyc),
                K::LdW => self.r[n] = self.ld2(bus, self.r[m].wrapping_add(i), o.cyc),
                K::LdL => self.r[n] = self.ld4(bus, self.r[m].wrapping_add(i), o.cyc),
                K::LdBP => {
                    let a = self.r[m];
                    let v = self.ld1(bus, a, o.cyc);
                    self.r[m] = a.wrapping_add(1);
                    self.r[n] = v;
                }
                K::LdWP => {
                    let a = self.r[m];
                    let v = self.ld2(bus, a, o.cyc);
                    self.r[m] = a.wrapping_add(2);
                    self.r[n] = v;
                }
                K::LdLP => {
                    let a = self.r[m];
                    let v = self.ld4(bus, a, o.cyc);
                    self.r[m] = a.wrapping_add(4);
                    self.r[n] = v;
                }
                K::LdBX => self.r[n] = self.ld1(bus, self.r[m].wrapping_add(self.r[0]), o.cyc),
                K::LdWX => self.r[n] = self.ld2(bus, self.r[m].wrapping_add(self.r[0]), o.cyc),
                K::LdLX => self.r[n] = self.ld4(bus, self.r[m].wrapping_add(self.r[0]), o.cyc),
                K::LdBG => self.r[0] = self.ld1(bus, self.gbr.wrapping_add(i), o.cyc),
                K::LdWG => self.r[0] = self.ld2(bus, self.gbr.wrapping_add(i), o.cyc),
                K::LdLG => self.r[0] = self.ld4(bus, self.gbr.wrapping_add(i), o.cyc),
                K::LdWC => self.r[n] = self.ld2(bus, i, o.cyc),
                K::LdLC => self.r[n] = self.ld4(bus, i, o.cyc),

                K::StB => {
                    if self.st1::<B, M>(bus, self.r[n].wrapping_add(i), self.r[m], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StW => {
                    if self.st2::<B, M>(bus, self.r[n].wrapping_add(i), self.r[m], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StL => {
                    if self.st4::<B, M>(bus, self.r[n].wrapping_add(i), self.r[m], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StBD => {
                    let (a, v) = (self.r[n].wrapping_sub(1), self.r[m]);
                    self.r[n] = a;
                    if self.st1::<B, M>(bus, a, v, o.cyc) {
                        stale!(idx);
                    }
                }
                K::StWD => {
                    let (a, v) = (self.r[n].wrapping_sub(2), self.r[m]);
                    self.r[n] = a;
                    if self.st2::<B, M>(bus, a, v, o.cyc) {
                        stale!(idx);
                    }
                }
                K::StLD => {
                    let (a, v) = (self.r[n].wrapping_sub(4), self.r[m]);
                    self.r[n] = a;
                    if self.st4::<B, M>(bus, a, v, o.cyc) {
                        stale!(idx);
                    }
                }
                K::StBX => {
                    let a = self.r[n].wrapping_add(self.r[0]);
                    if self.st1::<B, M>(bus, a, self.r[m], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StWX => {
                    let a = self.r[n].wrapping_add(self.r[0]);
                    if self.st2::<B, M>(bus, a, self.r[m], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StLX => {
                    let a = self.r[n].wrapping_add(self.r[0]);
                    if self.st4::<B, M>(bus, a, self.r[m], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StBG => {
                    if self.st1::<B, M>(bus, self.gbr.wrapping_add(i), self.r[0], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StWG => {
                    if self.st2::<B, M>(bus, self.gbr.wrapping_add(i), self.r[0], o.cyc) {
                        stale!(idx);
                    }
                }
                K::StLG => {
                    if self.st4::<B, M>(bus, self.gbr.wrapping_add(i), self.r[0], o.cyc) {
                        stale!(idx);
                    }
                }

                K::TstB => {
                    let v = self.ld1(bus, self.gbr.wrapping_add(self.r[0]), o.cyc);
                    self.t = u32::from(v & i == 0);
                }
                K::AndB | K::OrB | K::XorB => {
                    let a = self.gbr.wrapping_add(self.r[0]);
                    let v = self.ld1(bus, a, o.cyc);
                    let v = match o.k {
                        K::AndB => v & i,
                        K::OrB => v | i,
                        _ => v ^ i,
                    };
                    if self.st1::<B, M>(bus, a, v, o.cyc) {
                        stale!(idx);
                    }
                }
                K::Tas => {
                    let a = self.r[n];
                    let v = self.ld1(bus, a, o.cyc);
                    self.t = u32::from(v & 0xFF == 0);
                    if self.st1::<B, M>(bus, a, v | 0x80, o.cyc) {
                        stale!(idx);
                    }
                }

                K::Stc => self.r[n] = self.get_sys(o.m),
                K::StcM => {
                    let v = self.get_sys(o.m);
                    let a = self.r[n].wrapping_sub(4);
                    self.r[n] = a;
                    if self.st4::<B, M>(bus, a, v, o.cyc) {
                        stale!(idx);
                    }
                }
                K::Ldc | K::LdcSr => self.set_sys(o.m, self.r[n]),
                K::LdcM | K::LdcMSr => {
                    let a = self.r[n];
                    let v = self.ld4(bus, a, o.cyc);
                    self.r[n] = a.wrapping_add(4);
                    self.set_sys(o.m, v);
                }

                K::Bt | K::Bts => {
                    if self.t != 0 {
                        return self.leave(i, u32::from(o.cyc) + u32::from(o.n), Exit::Loop);
                    }
                }
                K::Bf | K::Bfs => {
                    if self.t == 0 {
                        return self.leave(i, u32::from(o.cyc) + u32::from(o.n), Exit::Loop);
                    }
                }
                K::TstBt => fused!(o, self.r[n] & self.r[m] == 0, true),
                K::TstBf => fused!(o, self.r[n] & self.r[m] == 0, false),
                K::TstIBt => fused!(o, self.r[0] & u32::from(o.n) == 0, true),
                K::TstIBf => fused!(o, self.r[0] & u32::from(o.n) == 0, false),
                K::DtBf => {
                    self.r[n] = self.r[n].wrapping_sub(1);
                    fused!(o, self.r[n] == 0, false);
                }
                K::CmpEqBt => fused!(o, self.r[n] == self.r[m], true),
                K::CmpEqBf => fused!(o, self.r[n] == self.r[m], false),
                K::CmpGtBt => fused!(o, self.r[n] as i32 > self.r[m] as i32, true),
                K::CmpGtBf => fused!(o, self.r[n] as i32 > self.r[m] as i32, false),
                K::CmpHiBt => fused!(o, self.r[n] > self.r[m], true),
                K::CmpHiBf => fused!(o, self.r[n] > self.r[m], false),
                K::BtLatched => {
                    if self.latch != 0 {
                        return self.leave(i, u32::from(o.cyc) + u32::from(o.n), Exit::Loop);
                    }
                }
                K::BfLatched => {
                    if self.latch == 0 {
                        return self.leave(i, u32::from(o.cyc) + u32::from(o.n), Exit::Loop);
                    }
                }
                K::Jmp => return self.leave(i, u32::from(o.cyc) + u32::from(o.m), Exit::Loop),
                K::JmpReg => {
                    let pc = self.r[n].wrapping_add(i);
                    return self.leave(pc, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                }
                K::JmpLatched => {
                    let pc = self.latch;
                    return self.leave(pc, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                }
                K::Rts => {
                    let pc = self.pr;
                    return self.leave(pc, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                }
                K::Rte => {
                    let pc = self.spc;
                    return self.leave(pc, u32::from(o.cyc) + u32::from(o.m), Exit::Other);
                }
                K::RteSr => self.set_sr(self.ssr),
                K::LatchT => self.latch = self.t,
                K::LatchR => self.latch = self.r[n].wrapping_add(i),
                K::LatchPr => self.latch = self.pr,
                K::SetPr => self.pr = i,
                K::Trapa => {
                    self.on.tra = i;
                    self.cycles += u64::from(o.cyc) + 1;
                    self.exception(0x160, code.pcs[first + idx].wrapping_add(2));
                    return Exit::Other;
                }
                K::Sleep => {
                    self.sleeping = true;
                    self.check_interrupts();
                    return self.leave(i, u32::from(o.cyc) + 4, Exit::Other);
                }
                K::Illegal => {
                    self.cycles += u64::from(o.cyc);
                    self.exception(0x180, code.pcs[first + idx]);
                    return Exit::Other;
                }
                K::SlotIllegal => {
                    self.cycles += u64::from(o.cyc);
                    self.exception(0x1A0, code.pcs[first + idx]);
                    return Exit::Other;
                }
                K::Line => {
                    if self.cache.mru[(i & 0xFF) as usize] != i {
                        self.fetch_line(i, o.cyc);
                    }
                }
                K::End => return self.leave(i, u32::from(o.cyc), Exit::Other),
            }
        }
        Exit::Other
    }
}

/// Whether `k` is a branch whose delay slot has run before it.
fn is_delayed(k: K) -> bool {
    use K::*;
    matches!(k, Bts | Bfs | BtLatched | BfLatched | Jmp | JmpReg | JmpLatched | Rts | Rte)
}
