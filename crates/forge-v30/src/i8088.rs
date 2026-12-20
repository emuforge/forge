//! Intel 8086 and 8088: the first of the family, with a 16-bit and an 8-bit bus (Tatsumi's and
//! Gottlieb's games, early PCs), and the CPU of the 80186 (Leland's sound boards).
//!
//! Written from Intel's public *iAPX 86, 88 User's Manual* and 8088 data sheet. It is a core
//! of its own next to the NEC ones: it has none of their instructions, shift counts are not
//! masked, `PUSH SP` stores the decremented value, and the unassigned opcodes do what the
//! 8088's decoder makes of them (`0x60..=0x6F` are the conditional jumps again, `0x0F` is
//! `POP CS`, `0xD6` is `SALC`).
//!
//! **Clocks.** Each instruction takes the manual's clocks, with the manual's 4 clocks more for
//! each 16-bit memory operand that takes two bus cycles: every one on the 8088, and on the 8086
//! those at odd addresses. The manual's numbers hold when the instruction is already in the prefetch
//! queue, and the bus often cannot keep up, above all the 8088's: a 4-clock bus cycle brings it one
//! byte, and the 8086 two. The queue is therefore kept as fetched clocks, four or two for each byte
//! and no more than its four or six bytes: an instruction gives the bus unit the clocks in which it
//! does not use the bus itself, takes those of its own bytes, and waits for what is missing. A taken
//! jump empties the queue; the manual's clocks for it include the first fetch at the target.
//!
//! **The 80186** has the eight groups of instructions of `0x60..=0x6F`, `0xC0`, `0xC1`, `0xC8` and
//! `0xC9`, masks its shift counts to five bits, takes an interrupt of type 6 for the opcodes that it does
//! not know, and needs no clocks of their own for addresses. Its clocks are those of Intel's *80186
//! Hardware Reference Manual*, the middle of each range. Its timers, DMA and interrupt controller are
//! [`crate::i80186::Peripherals`].
//!
//! `WAIT` looks at the `TEST` pin through [`Bus::test_pin`].
//!
//! [`I8086::run`] counts the rounds of a loop that only waits (see [`Bus::read_is_pure`])
//! instead of running them, with the same registers, memory and clocks at the end.

use forge_state::{StateIo, Stateful};

use crate::{Bus, SZP8_TABLE, flag, reg16, seg};

/// Bits of `FLAGS` that read as one on the 8086 and 8088.
const FIXED: u16 = 0xF002;
/// Clocks of one bus cycle.
const BUS: i32 = 4;

/// Where an operand is: a register, or an offset in a segment (its base already shifted).
#[derive(Clone, Copy)]
enum Loc {
    Reg(u8),
    Mem { base: u32, off: u16 },
}

/// A repeat prefix.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rep {
    None,
    /// `F2`: while not equal, for the comparing ones.
    Ne,
    /// `F3`: while equal.
    E,
}

/// An Intel 8088.
pub type I8088 = I808x<false>;
/// An Intel 8086. Its words at even addresses are read and written at once
/// ([`Bus::read_u16`], [`Bus::write_u16`]).
pub type I8086 = I808x<true>;
/// The CPU of an Intel 80186.
pub type I80186 = I808x<true, true>;

/// An Intel 8086 (`WIDE`), 8088 or 80186 (`X186`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct I808x<const WIDE: bool, const X186: bool = false> {
    /// General-purpose registers (`AX`, `CX`, `DX`, `BX`, `SP`, `BP`, `SI`, `DI`).
    pub gpr: [u16; 8],
    /// Segment registers (`ES`, `CS`, `SS`, `DS`).
    pub sreg: [u16; 4],
    /// Instruction pointer.
    pub ip: u16,
    /// Flags, with the bits that always read as one.
    pub flags: u16,
    /// Stopped by `HLT` until an interrupt.
    pub halted: bool,
    /// `WAIT` waits for the `TEST` pin.
    waiting: bool,
    /// Interrupts wait one instruction (after `POP SS`, `MOV SS` and `STI`).
    inhibit: bool,
    /// An edge on `NMI` that was not taken yet.
    nmi: bool,
    cycles: u64,
    /// The prefetch queue in clocks of fetching, `0..=QUEUE_FULL`.
    queue: i32,
    /// A repeated string instruction goes on at `ip`, its start-up clocks already counted.
    in_rep: bool,
    /// Bytes of the instruction so far, its clocks, and its own bus cycles.
    len: i32,
    clk: i32,
    xfer: i32,
    /// Of an 80186's instruction: the clocks that its table does not have, and its ModR/M byte.
    extra: i32,
    modrm: u8,
    /// The instruction emptied the queue.
    flushed: bool,
    /// The loop last seen not to wait, and how many more of its rounds to leave it alone.
    no_spin: (u16, u16),
}

impl<const WIDE: bool, const X186: bool> Default for I808x<WIDE, X186> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const WIDE: bool, const X186: bool> I808x<WIDE, X186> {
    /// Clocks of fetching a byte, and those that a full prefetch queue stands for: four bytes of
    /// one bus cycle each, or six of half of one.
    const BYTE: i32 = if WIDE { 2 } else { 4 };
    const QUEUE_FULL: i32 = if WIDE { 12 } else { 16 };

    /// A CPU as after `RESET`: at `FFFF:0000`, with everything else zero.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            gpr: [0; 8],
            sreg: [0, 0xFFFF, 0, 0],
            ip: 0,
            flags: FIXED,
            halted: false,
            waiting: false,
            inhibit: false,
            nmi: false,
            cycles: 0,
            queue: 0,
            in_rep: false,
            len: 0,
            clk: 0,
            xfer: 0,
            extra: 0,
            modrm: 0,
            flushed: false,
            no_spin: (0, 0),
        }
    }

    /// `RESET`; the clock count goes on.
    pub fn reset(&mut self) {
        let cycles = self.cycles;
        *self = Self::new();
        self.cycles = cycles;
    }

    /// Clocks since the CPU was made.
    #[inline]
    #[must_use]
    pub const fn cycles(&self) -> u64 {
        self.cycles
    }

    /// Whether it does nothing until an interrupt or, after `WAIT`, the `TEST` pin.
    #[must_use]
    pub const fn waits(&self) -> bool {
        self.halted || self.waiting
    }

    /// Sets the clock count.
    pub fn set_cycles(&mut self, cycles: u64) {
        self.cycles = cycles;
    }

    /// Passes `clocks` without running, as with `READY` or `RESET` held.
    #[inline]
    pub fn idle(&mut self, clocks: u64) {
        self.cycles += clocks;
    }

    /// A rising edge on `NMI`.
    #[inline]
    pub fn raise_nmi(&mut self) {
        self.nmi = true;
    }

    /// The 20-bit address of the next instruction.
    #[inline]
    #[must_use]
    pub fn pc(&self) -> u32 {
        (u32::from(self.sreg[seg::CS]) << 4).wrapping_add(u32::from(self.ip)) & 0xF_FFFF
    }

    /// Runs until [`I8088::cycles`] is at least `until`: whole instructions, and whole rounds of
    /// a repeated string instruction. [`Bus::stop_run`] ends it sooner.
    #[cfg(not(feature = "dyn-bus"))]
    #[inline]
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.run_body(bus, until);
    }

    /// Runs until [`I8088::cycles`] is at least `until`: whole instructions, and whole rounds of
    /// a repeated string instruction. [`Bus::stop_run`] ends it sooner.
    #[cfg(feature = "dyn-bus")]
    pub fn run<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let mut bus: &mut dyn Bus = bus;
        self.run_body(&mut bus, until);
    }

    /// Runs one instruction, or enters an interrupt.
    pub fn step<B: Bus>(&mut self, bus: &mut B) {
        let until = self.cycles + 1;
        self.step_until(bus, until);
    }

    fn run_body<B: Bus>(&mut self, bus: &mut B, until: u64) {
        while self.cycles < until {
            let before = self.ip;
            self.step_until(bus, until);
            if bus.stop_run() {
                return;
            }
            if std::mem::take(&mut self.waiting) && !self.wants(bus) && self.cycles < until {
                // The pin changes only between runs.
                self.cycles += (until - self.cycles).div_ceil(5) * 5;
                return;
            }
            if self.halted && !self.nmi {
                if bus.poll_irq().is_none() || self.flags & flag::IF == 0 {
                    self.cycles = self.cycles.max(until);
                }
            } else if self.flushed && self.ip < before && before - self.ip < 64 {
                self.try_spin(bus, until);
            }
        }
    }

    /// Whether an interrupt would be taken.
    fn wants<B: Bus>(&self, bus: &mut B) -> bool {
        self.nmi || self.flags & flag::IF != 0 && bus.poll_irq().is_some()
    }

    /// At the start of a loop: counts its rounds when it only waits.
    #[inline]
    fn try_spin<B: Bus>(&mut self, bus: &mut B, until: u64) {
        if self.no_spin.0 == self.ip && self.no_spin.1 > 0 {
            self.no_spin.1 -= 1;
            return;
        }
        self.spin(bus, until);
    }

    #[cold]
    #[inline(never)]
    fn spin<B: Bus>(&mut self, bus: &mut B, until: u64) {
        if self.cycles + 400 >= until || self.nmi || !bus.read_is_pure(self.pc()) {
            return;
        }
        let start = self.clone();
        let mut watch = Watch { bus, pure: true };
        // One round for real, of at most 24 instructions, watched.
        for _ in 0..24 {
            self.step_until(&mut watch, until);
            if !watch.pure || self.halted || self.cycles >= until {
                break;
            }
            if self.ip == start.ip {
                let same = Self { cycles: self.cycles, ..start.clone() };
                if *self == same {
                    let period = self.cycles - start.cycles;
                    self.cycles += (until - 1 - self.cycles) / period * period;
                    return;
                }
                break;
            }
        }
        self.no_spin = (start.ip, 1024);
    }

    #[inline(always)]
    fn begin(&mut self) {
        self.len = 0;
        self.clk = 0;
        self.xfer = 0;
        if X186 {
            self.extra = 0;
            self.modrm = 0xC0;
        }
        self.flushed = false;
    }

    #[inline(always)]
    fn step_until<B: Bus>(&mut self, bus: &mut B, until: u64) {
        self.begin();
        if self.inhibit {
            self.inhibit = false;
        } else if self.nmi {
            self.nmi = false;
            self.interrupt(bus, 2, 50);
            self.finish();
            return;
        } else if self.flags & flag::IF != 0
            && let Some(vec) = bus.poll_irq()
        {
            bus.ack_irq(vec);
            self.interrupt(bus, vec, if X186 { 42 } else { 61 });
            self.finish();
            return;
        }
        if self.halted {
            self.cycles += 1;
            return;
        }
        let trap = self.flags & flag::TF != 0;
        self.execute(bus, until);
        self.finish();
        if trap {
            self.begin();
            self.interrupt(bus, 1, 50);
            self.finish();
        }
    }

    /// Adds the instruction's clocks and what it waited for its own bytes.
    #[inline(always)]
    fn finish(&mut self) {
        let ready = self.queue + self.clk - BUS * self.xfer - Self::BYTE * self.len;
        let wait = if ready < 0 { -ready } else { 0 };
        self.queue = if self.flushed { BUS } else { ready.clamp(0, Self::QUEUE_FULL) };
        self.cycles += (self.clk + wait) as u64;
    }

    #[inline(always)]
    fn fetch<B: Bus>(&mut self, bus: &mut B) -> u8 {
        let v = bus.fetch_u8(self.pc());
        self.ip = self.ip.wrapping_add(1);
        self.len += 1;
        v
    }

    #[inline(always)]
    fn fetch16<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let lo = self.fetch(bus);
        let hi = self.fetch(bus);
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn fetch_i8<B: Bus>(&mut self, bus: &mut B) -> u16 {
        self.fetch(bus) as i8 as u16
    }

    #[inline(always)]
    fn rd8<B: Bus>(&mut self, bus: &mut B, base: u32, off: u16) -> u8 {
        self.xfer += 1;
        bus.read_u8((base + u32::from(off)) & 0xF_FFFF)
    }

    #[inline(always)]
    fn wr8<B: Bus>(&mut self, bus: &mut B, base: u32, off: u16, v: u8) {
        self.xfer += 1;
        bus.write_u8((base + u32::from(off)) & 0xF_FFFF, v);
    }

    #[inline(always)]
    fn odd_word(&mut self) {
        self.clk += BUS;
        if X186 {
            self.extra += BUS;
        }
    }

    /// A word that takes two bus cycles takes four clocks more than the manual's count.
    #[inline(always)]
    fn rd16<B: Bus>(&mut self, bus: &mut B, base: u32, off: u16) -> u16 {
        if WIDE && off & 1 == 0 {
            self.xfer += 1;
            return bus.read_u16((base + u32::from(off)) & 0xF_FFFF);
        }
        self.odd_word();
        let lo = self.rd8(bus, base, off);
        let hi = self.rd8(bus, base, off.wrapping_add(1));
        u16::from_le_bytes([lo, hi])
    }

    #[inline(always)]
    fn wr16<B: Bus>(&mut self, bus: &mut B, base: u32, off: u16, v: u16) {
        if WIDE && off & 1 == 0 {
            self.xfer += 1;
            bus.write_u16((base + u32::from(off)) & 0xF_FFFF, v);
            return;
        }
        self.odd_word();
        let [lo, hi] = v.to_le_bytes();
        self.wr8(bus, base, off, lo);
        self.wr8(bus, base, off.wrapping_add(1), hi);
    }

    #[inline(always)]
    fn base(&self, s: usize) -> u32 {
        u32::from(self.sreg[s]) << 4
    }

    #[inline(always)]
    fn r8(&self, i: u8) -> u8 {
        let w = self.gpr[usize::from(i & 3)];
        if i & 4 == 0 { w as u8 } else { (w >> 8) as u8 }
    }

    #[inline(always)]
    fn set_r8(&mut self, i: u8, v: u8) {
        let r = &mut self.gpr[usize::from(i & 3)];
        *r = if i & 4 == 0 {
            (*r & 0xFF00) | u16::from(v)
        } else {
            (*r & 0x00FF) | (u16::from(v) << 8)
        };
    }

    #[inline(always)]
    fn r16(&self, i: u8) -> u16 {
        self.gpr[usize::from(i & 7)]
    }

    #[inline(always)]
    fn push<B: Bus>(&mut self, bus: &mut B, v: u16) {
        let sp = self.gpr[reg16::SP].wrapping_sub(2);
        self.gpr[reg16::SP] = sp;
        let base = self.base(seg::SS);
        self.wr16(bus, base, sp, v);
    }

    #[inline(always)]
    fn pop<B: Bus>(&mut self, bus: &mut B) -> u16 {
        let sp = self.gpr[reg16::SP];
        let base = self.base(seg::SS);
        let v = self.rd16(bus, base, sp);
        self.gpr[reg16::SP] = sp.wrapping_add(2);
        v
    }

    #[inline(always)]
    fn jump(&mut self, ip: u16) {
        self.ip = ip;
        self.flushed = true;
    }

    fn interrupt<B: Bus>(&mut self, bus: &mut B, vec: u8, clocks: i32) {
        self.halted = false;
        self.in_rep = false;
        self.clk += clocks;
        let flags = self.flags;
        self.push(bus, flags);
        self.flags &= !(flag::IF | flag::TF);
        let at = u16::from(vec) * 4;
        let ip = self.rd16(bus, 0, at);
        let cs = self.rd16(bus, 0, at + 2);
        self.call_far(bus, cs, ip);
    }

    #[inline(always)]
    fn call_far<B: Bus>(&mut self, bus: &mut B, cs: u16, ip: u16) {
        let (old_cs, old_ip) = (self.sreg[seg::CS], self.ip);
        self.push(bus, old_cs);
        self.push(bus, old_ip);
        self.sreg[seg::CS] = cs;
        self.jump(ip);
    }

    /// Decodes a ModR/M byte's operand, adding the clocks of its address.
    #[inline(always)]
    fn operand<B: Bus>(&mut self, bus: &mut B, modrm: u8, over: Option<usize>) -> Loc {
        if X186 {
            self.modrm = modrm;
        }
        let rm = modrm & 7;
        let md = modrm >> 6;
        if md == 3 {
            return Loc::Reg(rm);
        }
        let g = &self.gpr;
        let (bx, bp, si, di) = (g[reg16::BX], g[reg16::BP], g[reg16::SI], g[reg16::DI]);
        let (ea, s, clocks) = match rm {
            0 => (bx.wrapping_add(si), seg::DS, 7),
            1 => (bx.wrapping_add(di), seg::DS, 8),
            2 => (bp.wrapping_add(si), seg::SS, 8),
            3 => (bp.wrapping_add(di), seg::SS, 7),
            4 => (si, seg::DS, 5),
            5 => (di, seg::DS, 5),
            6 if md == 0 => (0, seg::DS, 2),
            6 => (bp, seg::SS, 5),
            _ => (bx, seg::DS, 5),
        };
        let (disp, more) = match md {
            0 if rm == 6 => (self.fetch16(bus), 4),
            0 => (0, 0),
            1 => (self.fetch_i8(bus), 4),
            _ => (self.fetch16(bus), 4),
        };
        self.clk += clocks + more;
        Loc::Mem { base: self.base(over.unwrap_or(s)), off: ea.wrapping_add(disp) }
    }

    /// Adds `reg` clocks for a register operand or `mem` for one in memory.
    #[inline(always)]
    fn cost(&mut self, loc: Loc, reg: i32, mem: i32) {
        self.clk += if matches!(loc, Loc::Reg(_)) { reg } else { mem };
    }

    #[inline(always)]
    fn get8<B: Bus>(&mut self, bus: &mut B, loc: Loc, reg: i32, mem: i32) -> u8 {
        self.cost(loc, reg, mem);
        match loc {
            Loc::Reg(r) => self.r8(r),
            Loc::Mem { base, off } => self.rd8(bus, base, off),
        }
    }

    #[inline(always)]
    fn get16<B: Bus>(&mut self, bus: &mut B, loc: Loc, reg: i32, mem: i32) -> u16 {
        self.cost(loc, reg, mem);
        match loc {
            Loc::Reg(r) => self.r16(r),
            Loc::Mem { base, off } => self.rd16(bus, base, off),
        }
    }

    #[inline(always)]
    fn put8<B: Bus>(&mut self, bus: &mut B, loc: Loc, v: u8) {
        match loc {
            Loc::Reg(r) => self.set_r8(r, v),
            Loc::Mem { base, off } => self.wr8(bus, base, off, v),
        }
    }

    #[inline(always)]
    fn put16<B: Bus>(&mut self, bus: &mut B, loc: Loc, v: u16) {
        match loc {
            Loc::Reg(r) => self.gpr[usize::from(r & 7)] = v,
            Loc::Mem { base, off } => self.wr16(bus, base, off, v),
        }
    }

    #[inline(always)]
    fn set_arith(&mut self, f: u16) {
        const ARITH: u16 = flag::CF | flag::PF | flag::AF | flag::ZF | flag::SF | flag::OF;
        self.flags = (self.flags & !ARITH) | f;
    }

    #[inline(always)]
    fn put_flag(&mut self, bit: u16, on: bool) {
        self.flags = if on { self.flags | bit } else { self.flags & !bit };
    }

    /// One of the eight operations of `0x00..=0x3F` and `0x80..=0x83`, on bytes.
    #[inline(always)]
    fn alu8(&mut self, op: u8, a: u8, b: u8) -> u8 {
        let cf = self.flags & flag::CF;
        let (w, over) = match op & 7 {
            0 | 2 => {
                let w = u16::from(a) + u16::from(b) + if op & 7 == 2 { cf } else { 0 };
                (w, (a ^ w as u8) & (b ^ w as u8))
            }
            3 | 5 | 7 => {
                let c = if op & 7 == 3 { cf } else { 0 };
                let w = u16::from(a).wrapping_sub(u16::from(b)).wrapping_sub(c);
                (w, (a ^ b) & (a ^ w as u8))
            }
            1 => return self.logic8(a | b),
            4 => return self.logic8(a & b),
            _ => return self.logic8(a ^ b),
        };
        let r = w as u8;
        self.set_arith(
            SZP8_TABLE[usize::from(r)]
                | (u16::from(a ^ b ^ r) & flag::AF)
                | ((w >> 8) & flag::CF)
                | if over & 0x80 != 0 { flag::OF } else { 0 },
        );
        r
    }

    #[inline(always)]
    fn logic8(&mut self, r: u8) -> u8 {
        self.set_arith(SZP8_TABLE[usize::from(r)]);
        r
    }

    #[inline(always)]
    fn szp16(r: u16) -> u16 {
        (SZP8_TABLE[usize::from(r as u8)] & flag::PF)
            | if r == 0 { flag::ZF } else { 0 }
            | if r & 0x8000 != 0 { flag::SF } else { 0 }
    }

    /// [`Self::alu8`] on words.
    #[inline(always)]
    fn alu16(&mut self, op: u8, a: u16, b: u16) -> u16 {
        let cf = u32::from(self.flags & flag::CF);
        let (w, over) = match op & 7 {
            0 | 2 => {
                let w = u32::from(a) + u32::from(b) + if op & 7 == 2 { cf } else { 0 };
                (w, (a ^ w as u16) & (b ^ w as u16))
            }
            3 | 5 | 7 => {
                let c = if op & 7 == 3 { cf } else { 0 };
                let w = u32::from(a).wrapping_sub(u32::from(b)).wrapping_sub(c);
                (w, (a ^ b) & (a ^ w as u16))
            }
            1 => return self.logic16(a | b),
            4 => return self.logic16(a & b),
            _ => return self.logic16(a ^ b),
        };
        let r = w as u16;
        self.set_arith(
            Self::szp16(r)
                | ((a ^ b ^ r) & flag::AF)
                | ((w >> 16) as u16 & flag::CF)
                | if over & 0x8000 != 0 { flag::OF } else { 0 },
        );
        r
    }

    #[inline(always)]
    fn logic16(&mut self, r: u16) -> u16 {
        self.set_arith(Self::szp16(r));
        r
    }

    /// `INC` (`up`) or `DEC`, which leave the carry alone.
    #[inline(always)]
    fn step8(&mut self, v: u8, up: bool) -> u8 {
        let cf = self.flags & flag::CF;
        let r = self.alu8(if up { 0 } else { 5 }, v, 1);
        self.flags = (self.flags & !flag::CF) | cf;
        r
    }

    #[inline(always)]
    fn step16(&mut self, v: u16, up: bool) -> u16 {
        let cf = self.flags & flag::CF;
        let r = self.alu16(if up { 0 } else { 5 }, v, 1);
        self.flags = (self.flags & !flag::CF) | cf;
        r
    }

    /// A shift or rotate (`D0..=D3`) of a `bits`-wide value; only the 80186 masks the count.
    fn shift(&mut self, op: u8, v: u16, count: u8, bits: u32) -> u16 {
        let count = if X186 { count & 31 } else { count };
        if count == 0 {
            return v;
        }
        let top = 1u32 << (bits - 1);
        let mask = (top << 1) - 1;
        let mut r = u32::from(v);
        let mut cf = self.flags & flag::CF != 0;
        let mut over = false;
        for _ in 0..count {
            let was = r;
            let (high, low, old) = (r & top != 0, r & 1 != 0, u32::from(cf));
            cf = if op & 1 == 0 { high } else { low };
            r = match op & 7 {
                0 => (r << 1) | u32::from(high),
                1 => (r >> 1) | (u32::from(low) * top),
                2 => (r << 1) | old,
                3 => (r >> 1) | (old * top),
                4 => r << 1,
                5 => r >> 1,
                // Not in the manual: the 8086 sets every bit, the 80186 shifts left.
                6 if X186 => r << 1,
                6 => mask,
                _ => (r >> 1) | (r & top),
            } & mask;
            over = (was ^ r) & top != 0;
        }
        if op & 7 >= 4 {
            let f = if bits == 8 { SZP8_TABLE[r as usize] } else { Self::szp16(r as u16) };
            self.set_arith(f);
        }
        let known = X186 || op & 7 != 6;
        self.put_flag(flag::CF, cf && known);
        self.put_flag(flag::OF, over && known);
        r as u16
    }

    #[inline(always)]
    fn condition(&self, op: u8) -> bool {
        let f = self.flags;
        let less = (f & flag::SF != 0) != (f & flag::OF != 0);
        let set = match (op >> 1) & 7 {
            0 => f & flag::OF != 0,
            1 => f & flag::CF != 0,
            2 => f & flag::ZF != 0,
            3 => f & (flag::CF | flag::ZF) != 0,
            4 => f & flag::SF != 0,
            5 => f & flag::PF != 0,
            6 => less,
            _ => f & flag::ZF != 0 || less,
        };
        set != (op & 1 != 0)
    }

    #[inline(always)]
    fn short_jump<B: Bus>(&mut self, bus: &mut B, taken: bool, yes: i32, no: i32) {
        let d = self.fetch_i8(bus);
        if taken {
            self.clk += yes;
            self.jump(self.ip.wrapping_add(d));
        } else {
            self.clk += no;
        }
    }

    /// The far pointer of `LDS`, `LES`, far `JMP` and far `CALL`. A register operand has no
    /// address: the 8088 uses a stale one, which no program relies on.
    #[inline(always)]
    fn far_operand<B: Bus>(&mut self, bus: &mut B, loc: Loc) -> (u16, u16) {
        let Loc::Mem { base, off } = loc else {
            return (0, 0);
        };
        let a = self.rd16(bus, base, off);
        (a, self.rd16(bus, base, off.wrapping_add(2)))
    }

    /// `POP` and `IRET` into the flags.
    #[inline(always)]
    fn set_flags(&mut self, v: u16) {
        self.flags = (v & 0x0FD5) | FIXED;
    }

    #[inline(always)]
    fn execute<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let start = self.ip;
        let cx = self.gpr[reg16::CX] as u8;
        let mut over = None;
        let mut rep = Rep::None;
        let op = loop {
            let op = self.fetch(bus);
            match op {
                0x26 | 0x2E | 0x36 | 0x3E => over = Some(usize::from((op >> 3) & 3)),
                0xF0 | 0xF1 => {}
                0xF2 => rep = Rep::Ne,
                0xF3 => rep = Rep::E,
                _ => break op,
            }
            self.clk += 2;
            if X186 {
                self.extra += 2;
            }
        };
        if X186 && self.execute_186(bus, op, over, rep, start, until) {
            return;
        }
        match op {
            0x06 | 0x0E | 0x16 | 0x1E => {
                self.clk += 10;
                let v = self.sreg[usize::from(op >> 3)];
                self.push(bus, v);
            }
            0x07 | 0x0F | 0x17 | 0x1F => {
                self.clk += 8;
                let s = usize::from(op >> 3);
                self.sreg[s] = self.pop(bus);
                self.inhibit = true;
                self.flushed |= s == seg::CS;
            }
            0x27 | 0x2F => {
                self.clk += 4;
                self.daa_das(op == 0x2F);
            }
            0x37 | 0x3F => {
                self.clk += 8;
                self.aaa_aas(op == 0x3F);
            }
            0x00..=0x3F => self.alu_forms(bus, op, over),
            0x40..=0x4F => {
                self.clk += 2;
                let r = usize::from(op & 7);
                self.gpr[r] = self.step16(self.gpr[r], op < 0x48);
            }
            0x50..=0x57 => {
                self.clk += 11;
                let v = self.r16(op);
                let v = if op == 0x54 { v.wrapping_sub(2) } else { v };
                self.push(bus, v);
            }
            0x58..=0x5F => {
                self.clk += 8;
                let v = self.pop(bus);
                self.gpr[usize::from(op & 7)] = v;
            }
            0x60..=0x7F => {
                let taken = self.condition(op);
                self.short_jump(bus, taken, 16, 4);
            }
            0x80..=0x83 => {
                let m = self.fetch(bus);
                let alu = (m >> 3) & 7;
                let loc = self.operand(bus, m, over);
                let mem = if alu == 7 { 10 } else { 17 };
                if op & 1 == 0 {
                    let e = self.get8(bus, loc, 4, mem);
                    let b = self.fetch(bus);
                    let v = self.alu8(alu, e, b);
                    if alu != 7 {
                        self.put8(bus, loc, v);
                    }
                } else {
                    let e = self.get16(bus, loc, 4, mem);
                    let b = if op == 0x81 { self.fetch16(bus) } else { self.fetch_i8(bus) };
                    let v = self.alu16(alu, e, b);
                    if alu != 7 {
                        self.put16(bus, loc, v);
                    }
                }
            }
            0x84..=0x8B => {
                let m = self.fetch(bus);
                let reg = (m >> 3) & 7;
                let loc = self.operand(bus, m, over);
                match op {
                    0x84 => {
                        let e = self.get8(bus, loc, 3, 9);
                        self.logic8(e & self.r8(reg));
                    }
                    0x85 => {
                        let e = self.get16(bus, loc, 3, 9);
                        self.logic16(e & self.r16(reg));
                    }
                    0x86 => {
                        let e = self.get8(bus, loc, 4, 17);
                        self.put8(bus, loc, self.r8(reg));
                        self.set_r8(reg, e);
                    }
                    0x87 => {
                        let e = self.get16(bus, loc, 4, 17);
                        self.put16(bus, loc, self.r16(reg));
                        self.gpr[usize::from(reg)] = e;
                    }
                    0x88 => {
                        self.cost(loc, 2, 9);
                        self.put8(bus, loc, self.r8(reg));
                    }
                    0x89 => {
                        self.cost(loc, 2, 9);
                        self.put16(bus, loc, self.r16(reg));
                    }
                    0x8A => {
                        let v = self.get8(bus, loc, 2, 8);
                        self.set_r8(reg, v);
                    }
                    _ => self.gpr[usize::from(reg)] = self.get16(bus, loc, 2, 8),
                }
            }
            0x8C => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                self.cost(loc, 2, 9);
                self.put16(bus, loc, self.sreg[usize::from((m >> 3) & 3)]);
            }
            0x8D => {
                let m = self.fetch(bus);
                self.clk += 2;
                if let Loc::Mem { off, .. } = self.operand(bus, m, over) {
                    self.gpr[usize::from((m >> 3) & 7)] = off;
                }
            }
            0x8E => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                let s = usize::from((m >> 3) & 3);
                self.sreg[s] = self.get16(bus, loc, 2, 8);
                self.inhibit = true;
                self.flushed |= s == seg::CS;
            }
            0x8F => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                self.cost(loc, 8, 17);
                let v = self.pop(bus);
                self.put16(bus, loc, v);
            }
            0x90..=0x97 => {
                self.clk += 3;
                self.gpr.swap(0, usize::from(op & 7));
            }
            0x98 => {
                self.clk += 2;
                self.gpr[0] = self.gpr[0] as i8 as u16;
            }
            0x99 => {
                self.clk += 5;
                self.gpr[reg16::DX] = if self.gpr[0] & 0x8000 != 0 { 0xFFFF } else { 0 };
            }
            0x9A => {
                let ip = self.fetch16(bus);
                let cs = self.fetch16(bus);
                self.clk += 28;
                self.call_far(bus, cs, ip);
            }
            0x9B => {
                // It looks at the pin every 5 clocks, and interrupts come in between.
                if bus.test_pin() {
                    self.clk += 3;
                } else {
                    self.clk += 5;
                    self.waiting = true;
                    self.ip = start;
                }
            }
            0x9C => {
                self.clk += 10;
                let f = self.flags;
                self.push(bus, f);
            }
            0x9D => {
                self.clk += 8;
                let f = self.pop(bus);
                self.set_flags(f);
            }
            0x9E => {
                self.clk += 4;
                self.set_flags((self.flags & 0xFF00) | u16::from(self.r8(4)));
            }
            0x9F => {
                self.clk += 4;
                self.set_r8(4, self.flags as u8);
            }
            0xA0..=0xA3 => {
                let off = self.fetch16(bus);
                let base = self.base(over.unwrap_or(seg::DS));
                self.clk += 10;
                match op {
                    0xA0 => {
                        let v = self.rd8(bus, base, off);
                        self.set_r8(0, v);
                    }
                    0xA1 => self.gpr[0] = self.rd16(bus, base, off),
                    0xA2 => self.wr8(bus, base, off, self.gpr[0] as u8),
                    _ => self.wr16(bus, base, off, self.gpr[0]),
                }
            }
            0xA8 => {
                self.clk += 4;
                let b = self.fetch(bus);
                self.logic8(self.r8(0) & b);
            }
            0xA9 => {
                self.clk += 4;
                let b = self.fetch16(bus);
                self.logic16(self.gpr[0] & b);
            }
            0xA4..=0xAF => self.string(bus, op, over, rep, start, until),
            0xB0..=0xB7 => {
                self.clk += 4;
                let v = self.fetch(bus);
                self.set_r8(op & 7, v);
            }
            0xB8..=0xBF => {
                self.clk += 4;
                self.gpr[usize::from(op & 7)] = self.fetch16(bus);
            }
            0xC0..=0xC3 | 0xC8..=0xCB => {
                let n = if op & 1 == 0 { self.fetch16(bus) } else { 0 };
                // Near, near with a count, far, far with a count.
                self.clk += match (op & 8, op & 1) {
                    (0, 1) => 16,
                    (0, _) => 20,
                    (_, 1) => 26,
                    _ => 25,
                };
                let ip = self.pop(bus);
                if op & 8 != 0 {
                    self.sreg[seg::CS] = self.pop(bus);
                }
                self.gpr[reg16::SP] = self.gpr[reg16::SP].wrapping_add(n);
                self.jump(ip);
            }
            0xC4 | 0xC5 => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                self.clk += 16;
                let (off, s) = self.far_operand(bus, loc);
                self.gpr[usize::from((m >> 3) & 7)] = off;
                self.sreg[if op == 0xC4 { seg::ES } else { seg::DS }] = s;
            }
            0xC6 | 0xC7 => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                self.cost(loc, 4, 10);
                if op == 0xC6 {
                    let v = self.fetch(bus);
                    self.put8(bus, loc, v);
                } else {
                    let v = self.fetch16(bus);
                    self.put16(bus, loc, v);
                }
            }
            0xCC => self.interrupt(bus, 3, 52),
            0xCD => {
                let v = self.fetch(bus);
                self.interrupt(bus, v, 51);
            }
            0xCE => {
                if self.flags & flag::OF != 0 {
                    self.interrupt(bus, 4, 53);
                } else {
                    self.clk += 4;
                }
            }
            0xCF => {
                self.clk += 32;
                let ip = self.pop(bus);
                self.sreg[seg::CS] = self.pop(bus);
                let f = self.pop(bus);
                self.set_flags(f);
                self.jump(ip);
            }
            0xD0..=0xD3 => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                let (n, reg, mem) = if op & 2 == 0 {
                    (1, 2, 15)
                } else {
                    let n = self.r8(1);
                    (n, 8 + 4 * i32::from(n), 20 + 4 * i32::from(n))
                };
                if op & 1 == 0 {
                    let e = self.get8(bus, loc, reg, mem);
                    let v = self.shift(m >> 3, u16::from(e), n, 8);
                    self.put8(bus, loc, v as u8);
                } else {
                    let e = self.get16(bus, loc, reg, mem);
                    let v = self.shift(m >> 3, e, n, 16);
                    self.put16(bus, loc, v);
                }
            }
            0xD4 => {
                let b = self.fetch(bus);
                self.clk += 83;
                let al = self.r8(0);
                if let Some(high) = al.checked_div(b) {
                    self.set_r8(4, high);
                    self.set_r8(0, al % b);
                    self.logic8(al % b);
                } else {
                    self.interrupt(bus, 0, 51);
                }
            }
            0xD5 => {
                let b = self.fetch(bus);
                self.clk += 60;
                let v = self.r8(4).wrapping_mul(b).wrapping_add(self.r8(0));
                self.gpr[0] = u16::from(v);
                self.logic8(v);
            }
            0xD6 => {
                self.clk += 3;
                self.set_r8(0, if self.flags & flag::CF != 0 { 0xFF } else { 0 });
            }
            0xD7 => {
                self.clk += 11;
                let off = self.gpr[reg16::BX].wrapping_add(u16::from(self.r8(0)));
                let base = self.base(over.unwrap_or(seg::DS));
                let v = self.rd8(bus, base, off);
                self.set_r8(0, v);
            }
            0xD8..=0xDF => {
                // Nothing answers the escape: the CPU reads the operand and goes on.
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                self.get16(bus, loc, 2, 8);
            }
            0xE0..=0xE3 => {
                if op != 0xE3 {
                    self.gpr[reg16::CX] = self.gpr[reg16::CX].wrapping_sub(1);
                }
                let cx = self.gpr[reg16::CX];
                let zf = self.flags & flag::ZF != 0;
                match op {
                    0xE0 => self.short_jump(bus, cx != 0 && !zf, 19, 5),
                    0xE1 => self.short_jump(bus, cx != 0 && zf, 18, 6),
                    0xE2 => self.short_jump(bus, cx != 0, 17, 5),
                    _ => self.short_jump(bus, cx == 0, 18, 6),
                }
            }
            0xE4..=0xE7 | 0xEC..=0xEF => {
                let port = if op < 0xE8 {
                    self.clk += 10;
                    u16::from(self.fetch(bus))
                } else {
                    self.clk += 8;
                    self.gpr[reg16::DX]
                };
                let word = i32::from(op & 1);
                self.xfer += 1 + word;
                self.clk += BUS * word;
                match op & 3 {
                    0 => {
                        let v = bus.in_u8(port);
                        self.set_r8(0, v);
                    }
                    1 => self.gpr[0] = bus.in_u16(port),
                    2 => bus.out_u8(port, self.gpr[0] as u8),
                    _ => bus.out_u16(port, self.gpr[0]),
                }
            }
            0xE8 => {
                let d = self.fetch16(bus);
                self.clk += 19;
                let ip = self.ip;
                self.push(bus, ip);
                self.jump(ip.wrapping_add(d));
            }
            0xE9 => {
                let d = self.fetch16(bus);
                self.clk += 15;
                self.jump(self.ip.wrapping_add(d));
            }
            0xEA => {
                let ip = self.fetch16(bus);
                self.sreg[seg::CS] = self.fetch16(bus);
                self.clk += 15;
                self.jump(ip);
            }
            0xEB => self.short_jump(bus, true, 15, 15),
            0xF4 => {
                self.clk += 2;
                self.halted = true;
            }
            0xF5 => {
                self.clk += 2;
                self.flags ^= flag::CF;
            }
            0xF6 | 0xF7 => self.group3(bus, op, over),
            0xF8..=0xFD => {
                self.clk += 2;
                let bit = [flag::CF, flag::IF, flag::DF][usize::from((op - 0xF8) >> 1)];
                self.put_flag(bit, op & 1 != 0);
                self.inhibit = op == 0xFB;
            }
            0xFE | 0xFF => self.group5(bus, op, over),
            // The prefixes, taken above.
            0xF0..=0xF3 => {}
        }
        if X186 && !matches!(op, 0xA4..=0xA7 | 0xAA..=0xAF) {
            self.clk = self.extra + self.clocks_186(op, cx & 31);
        }
    }

    /// The eight operations between a register and an operand, and with an immediate.
    #[inline(always)]
    fn alu_forms<B: Bus>(&mut self, bus: &mut B, op: u8, over: Option<usize>) {
        let alu = op >> 3;
        let cmp = alu == 7;
        match op & 7 {
            form @ 0..=3 => {
                let m = self.fetch(bus);
                let reg = (m >> 3) & 7;
                let loc = self.operand(bus, m, over);
                // A compare only reads; the others write memory after it.
                let mem = if form < 2 && !cmp { 16 } else { 9 };
                if form & 1 == 0 {
                    let e = self.get8(bus, loc, 3, mem);
                    let r = self.r8(reg);
                    let v = if form == 0 { self.alu8(alu, e, r) } else { self.alu8(alu, r, e) };
                    match (cmp, form) {
                        (true, _) => {}
                        (_, 0) => self.put8(bus, loc, v),
                        _ => self.set_r8(reg, v),
                    }
                } else {
                    let e = self.get16(bus, loc, 3, mem);
                    let r = self.r16(reg);
                    let v = if form == 1 { self.alu16(alu, e, r) } else { self.alu16(alu, r, e) };
                    match (cmp, form) {
                        (true, _) => {}
                        (_, 1) => self.put16(bus, loc, v),
                        _ => self.gpr[usize::from(reg)] = v,
                    }
                }
            }
            4 => {
                let b = self.fetch(bus);
                self.clk += 4;
                let v = self.alu8(alu, self.r8(0), b);
                if !cmp {
                    self.set_r8(0, v);
                }
            }
            _ => {
                let b = self.fetch16(bus);
                self.clk += 4;
                let v = self.alu16(alu, self.gpr[0], b);
                if !cmp {
                    self.gpr[0] = v;
                }
            }
        }
    }

    fn daa_das(&mut self, sub: bool) {
        let al = self.r8(0);
        let (cf, af) = (self.flags & flag::CF != 0, self.flags & flag::AF != 0);
        let low = al & 0x0F > 9 || af;
        let high = al > if af { 0x9F } else { 0x99 } || cf;
        let by = if low { 0x06 } else { 0 } + if high { 0x60 } else { 0 };
        let v = if sub { al.wrapping_sub(by) } else { al.wrapping_add(by) };
        self.set_r8(0, v);
        self.logic8(v);
        self.put_flag(flag::AF, low);
        self.put_flag(flag::CF, high);
    }

    fn aaa_aas(&mut self, sub: bool) {
        let (al, ah) = (self.r8(0), self.r8(4));
        let adjust = al & 0x0F > 9 || self.flags & flag::AF != 0;
        let (al, ah) = match (adjust, sub) {
            (false, _) => (al, ah),
            (true, false) => (al.wrapping_add(6), ah.wrapping_add(1)),
            (true, true) => (al.wrapping_sub(6), ah.wrapping_sub(1)),
        };
        self.set_r8(0, al & 0x0F);
        self.set_r8(4, ah);
        self.put_flag(flag::AF | flag::CF, adjust);
    }

    /// `F6` and `F7`: test, not, negate, multiply and divide.
    fn group3<B: Bus>(&mut self, bus: &mut B, op: u8, over: Option<usize>) {
        let m = self.fetch(bus);
        let loc = self.operand(bus, m, over);
        let kind = (m >> 3) & 7;
        let word = op & 1 != 0;
        match (kind, word) {
            (0 | 1, true) => {
                let e = self.get16(bus, loc, 5, 11);
                let b = self.fetch16(bus);
                self.logic16(e & b);
            }
            (0 | 1, false) => {
                let e = self.get8(bus, loc, 5, 11);
                let b = self.fetch(bus);
                self.logic8(e & b);
            }
            (2 | 3, true) => {
                let e = self.get16(bus, loc, 3, 16);
                let v = if kind == 2 { !e } else { self.alu16(5, 0, e) };
                self.put16(bus, loc, v);
            }
            (2 | 3, false) => {
                let e = self.get8(bus, loc, 3, 16);
                let v = if kind == 2 { !e } else { self.alu8(5, 0, e) };
                self.put8(bus, loc, v);
            }
            (4 | 5, true) => {
                let e = self.get16(bus, loc, 0, 6);
                let a = self.gpr[0];
                let (wide, big) = if kind == 4 {
                    self.clk += 118;
                    let w = u32::from(a) * u32::from(e);
                    (w, w > 0xFFFF)
                } else {
                    self.clk += 128 + i32::from(e >> 15) * 10;
                    let w = i32::from(a as i16) * i32::from(e as i16);
                    (w as u32, w != i32::from(w as i16))
                };
                // The multiply adds once for each bit set.
                self.clk += a.count_ones() as i32;
                self.gpr[0] = wide as u16;
                self.gpr[reg16::DX] = (wide >> 16) as u16;
                self.logic16((wide >> 16) as u16);
                self.put_flag(flag::CF | flag::OF, big);
            }
            (4 | 5, false) => {
                let e = self.get8(bus, loc, 0, 6);
                let a = self.r8(0);
                let (wide, big) = if kind == 4 {
                    self.clk += 70;
                    let w = u16::from(a) * u16::from(e);
                    (w, w > 0xFF)
                } else {
                    self.clk += 80 + i32::from(e >> 7) * 10;
                    let w = i16::from(a as i8) * i16::from(e as i8);
                    (w as u16, w != i16::from(w as i8))
                };
                self.clk += a.count_ones() as i32;
                self.gpr[0] = wide;
                self.logic8((wide >> 8) as u8);
                self.put_flag(flag::CF | flag::OF, big);
            }
            (_, true) => {
                let e = self.get16(bus, loc, 0, 6);
                if !self.divide16(e, kind == 7) {
                    self.interrupt(bus, 0, 51);
                }
            }
            (_, false) => {
                let e = self.get8(bus, loc, 0, 6);
                if !self.divide8(e, kind == 7) {
                    self.interrupt(bus, 0, 51);
                }
            }
        }
    }

    /// Divides `AX`; false is a divide error.
    fn divide8(&mut self, by: u8, signed: bool) -> bool {
        self.clk += if signed { 106 } else { 85 };
        if by == 0 {
            return false;
        }
        let a = self.gpr[0];
        let (q, r) = if signed {
            let (a, by) = (i32::from(a as i16), i32::from(by as i8));
            let (q, r) = (a / by, a % by);
            if q.abs() > 0x7F {
                return false;
            }
            (q as u8, r as u8)
        } else {
            let q = a / u16::from(by);
            if q > 0xFF {
                return false;
            }
            (q as u8, (a % u16::from(by)) as u8)
        };
        self.set_r8(0, q);
        self.set_r8(4, r);
        true
    }

    /// Divides `DX:AX`; false is a divide error.
    fn divide16(&mut self, by: u16, signed: bool) -> bool {
        self.clk += if signed { 174 } else { 153 };
        if by == 0 {
            return false;
        }
        let a = (u32::from(self.gpr[reg16::DX]) << 16) | u32::from(self.gpr[0]);
        let (q, r) = if signed {
            let (a, by) = (i64::from(a as i32), i64::from(by as i16));
            let (q, r) = (a / by, a % by);
            if q.abs() > 0x7FFF {
                return false;
            }
            (q as u16, r as u16)
        } else {
            let q = a / u32::from(by);
            if q > 0xFFFF {
                return false;
            }
            (q as u16, (a % u32::from(by)) as u16)
        };
        self.gpr[0] = q;
        self.gpr[reg16::DX] = r;
        true
    }

    /// `FE` and `FF`: increment, decrement, indirect call and jump, push.
    fn group5<B: Bus>(&mut self, bus: &mut B, op: u8, over: Option<usize>) {
        let m = self.fetch(bus);
        let loc = self.operand(bus, m, over);
        let kind = (m >> 3) & 7;
        match (op, kind) {
            (0xFE, 0 | 1) => {
                let e = self.get8(bus, loc, 3, 15);
                let v = self.step8(e, kind == 0);
                self.put8(bus, loc, v);
            }
            (_, 0 | 1) => {
                let e = self.get16(bus, loc, 3, 15);
                let v = self.step16(e, kind == 0);
                self.put16(bus, loc, v);
            }
            (_, 2) => {
                let to = self.get16(bus, loc, 16, 21);
                let ip = self.ip;
                self.push(bus, ip);
                self.jump(to);
            }
            (_, 3) => {
                self.clk += 37;
                let (ip, cs) = self.far_operand(bus, loc);
                self.call_far(bus, cs, ip);
            }
            (_, 4) => {
                let to = self.get16(bus, loc, 11, 18);
                self.jump(to);
            }
            (_, 5) => {
                self.clk += 24;
                let (ip, cs) = self.far_operand(bus, loc);
                self.sreg[seg::CS] = cs;
                self.jump(ip);
            }
            _ => {
                let v = self.get16(bus, loc, 11, 16);
                let v = if matches!(loc, Loc::Reg(4)) { v.wrapping_sub(2) } else { v };
                self.push(bus, v);
            }
        }
    }

    /// A string instruction, with its repeats up to `until`.
    #[inline]
    fn string<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u8,
        over: Option<usize>,
        rep: Rep,
        start: u16,
        until: u64,
    ) {
        let (once, first, each) = match op >> 1 {
            0x36 | 0x37 => (14, 8, 8),
            0x52 if X186 => (14, 8, 8),
            0x53 if X186 => (22, 5, 22),
            0x55 if X186 => (10, 6, 9),
            0x56 if X186 => (12, 6, 11),
            _ if X186 => (15, 5, 15),
            0x52 => (18, 9, 17),
            0x53 => (22, 9, 22),
            0x55 => (11, 9, 10),
            0x56 => (12, 9, 13),
            _ => (15, 9, 15),
        };
        if rep == Rep::None {
            self.clk += once;
            self.string_once(bus, op, over);
            return;
        }
        if self.in_rep {
            // Its bytes were fetched and its start-up clocks counted when it began.
            self.len = 0;
            self.clk = 0;
            self.in_rep = false;
        } else {
            self.clk += first;
        }
        while self.gpr[reg16::CX] != 0 {
            self.gpr[reg16::CX] -= 1;
            self.clk += each;
            self.string_once(bus, op, over);
            if matches!(op >> 1, 0x53 | 0x57) && (self.flags & flag::ZF != 0) != (rep == Rep::E) {
                return;
            }
            if self.gpr[reg16::CX] != 0 && self.cycles + self.clk as u64 >= until {
                self.in_rep = true;
                self.ip = start;
                return;
            }
        }
    }

    #[inline(always)]
    fn string_once<B: Bus>(&mut self, bus: &mut B, op: u8, over: Option<usize>) {
        let word = op & 1 != 0;
        let n = if word { 2 } else { 1 };
        let d = if self.flags & flag::DF != 0 { 0u16.wrapping_sub(n) } else { n };
        let src = self.base(over.unwrap_or(seg::DS));
        let dst = self.base(seg::ES);
        let (si, di) = (self.gpr[reg16::SI], self.gpr[reg16::DI]);
        // MOVS, CMPS and LODS read at SI; all but LODS use DI.
        let kind = op >> 1;
        if matches!(kind, 0x36 | 0x37) {
            return self.port_string(bus, op, src, dst, d);
        }
        let loads = matches!(kind, 0x52 | 0x53 | 0x56);
        if loads {
            self.gpr[reg16::SI] = si.wrapping_add(d);
        }
        if kind != 0x56 {
            self.gpr[reg16::DI] = di.wrapping_add(d);
        }
        if word {
            let a = if loads { self.rd16(bus, src, si) } else { self.gpr[0] };
            match kind {
                0x52 | 0x55 => self.wr16(bus, dst, di, a),
                0x56 => self.gpr[0] = a,
                _ => {
                    let b = self.rd16(bus, dst, di);
                    self.alu16(7, a, b);
                }
            }
        } else {
            let a = if loads { self.rd8(bus, src, si) } else { self.r8(0) };
            match kind {
                0x52 | 0x55 => self.wr8(bus, dst, di, a),
                0x56 => self.set_r8(0, a),
                _ => {
                    let b = self.rd8(bus, dst, di);
                    self.alu8(7, a, b);
                }
            }
        }
    }
}

/// What only the 80186 has.
impl<const WIDE: bool, const X186: bool> I808x<WIDE, X186> {
    /// An instruction that the 8086 does not have or does otherwise; false for the others.
    #[inline]
    fn execute_186<B: Bus>(
        &mut self,
        bus: &mut B,
        op: u8,
        over: Option<usize>,
        rep: Rep,
        start: u16,
        until: u64,
    ) -> bool {
        match op {
            0x60 => {
                let sp = self.gpr[reg16::SP];
                for r in 0..8 {
                    let v = if r == reg16::SP { sp } else { self.gpr[r] };
                    self.push(bus, v);
                }
                self.clk = 36;
            }
            0x61 => {
                for r in (0..8).rev() {
                    let v = self.pop(bus);
                    if r != reg16::SP {
                        self.gpr[r] = v;
                    }
                }
                self.clk = 51;
            }
            0x62 => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                let (low, high) = self.far_operand(bus, loc);
                let v = self.r16(m >> 3) as i16;
                if v < low as i16 || v > high as i16 {
                    self.ip = start;
                    self.interrupt(bus, 5, 0);
                }
                self.clk = 34;
            }
            0x68 | 0x6A => {
                let v = if op == 0x68 { self.fetch16(bus) } else { self.fetch_i8(bus) };
                self.push(bus, v);
                self.clk = 10;
            }
            0x69 | 0x6B => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                let a = self.get16(bus, loc, 0, 0);
                let b = if op == 0x69 { self.fetch16(bus) } else { self.fetch_i8(bus) };
                let w = i32::from(a as i16) * i32::from(b as i16);
                self.gpr[usize::from((m >> 3) & 7)] = w as u16;
                self.put_flag(flag::CF | flag::OF, w != i32::from(w as i16));
                self.clk = if op == 0x69 { 30 } else { 23 };
                self.cost(loc, 0, 6);
            }
            0x6C..=0x6F => {
                self.string(bus, op, over, rep, start, until);
                return true;
            }
            0xC0 | 0xC1 => {
                let m = self.fetch(bus);
                let loc = self.operand(bus, m, over);
                if op == 0xC0 {
                    let e = self.get8(bus, loc, 0, 0);
                    let n = self.fetch(bus);
                    let v = self.shift(m >> 3, u16::from(e), n, 8);
                    self.put8(bus, loc, v as u8);
                    self.clk = 5 + i32::from(n & 31);
                } else {
                    let e = self.get16(bus, loc, 0, 0);
                    let n = self.fetch(bus);
                    let v = self.shift(m >> 3, e, n, 16);
                    self.put16(bus, loc, v);
                    self.clk = 5 + i32::from(n & 31);
                }
                self.cost(loc, 0, 12);
            }
            0xC8 => {
                let size = self.fetch16(bus);
                let level = self.fetch(bus) & 31;
                let mut bp = self.gpr[reg16::BP];
                self.push(bus, bp);
                let frame = self.gpr[reg16::SP];
                for _ in 1..level {
                    bp = bp.wrapping_sub(2);
                    let base = self.base(seg::SS);
                    let v = self.rd16(bus, base, bp);
                    self.push(bus, v);
                }
                if level > 0 {
                    self.push(bus, frame);
                }
                self.gpr[reg16::BP] = frame;
                self.gpr[reg16::SP] = self.gpr[reg16::SP].wrapping_sub(size);
                self.clk = match level {
                    0 => 15,
                    1 => 25,
                    n => 22 + 16 * i32::from(n - 1),
                };
            }
            0xC9 => {
                self.gpr[reg16::SP] = self.gpr[reg16::BP];
                self.gpr[reg16::BP] = self.pop(bus);
                self.clk = 8;
            }
            0x0F | 0x63..=0x67 | 0xD6 | 0xF1 => {
                self.ip = start;
                self.interrupt(bus, 6, 0);
                self.clk = 47;
            }
            _ => return false,
        }
        self.clk += self.extra;
        true
    }

    /// `INS` and `OUTS`.
    fn port_string<B: Bus>(&mut self, bus: &mut B, op: u8, src: u32, dst: u32, d: u16) {
        let port = self.gpr[reg16::DX];
        let (si, di) = (self.gpr[reg16::SI], self.gpr[reg16::DI]);
        self.xfer += 1;
        match op {
            0x6C => {
                let v = bus.in_u8(port);
                self.wr8(bus, dst, di, v);
            }
            0x6D => {
                let v = bus.in_u16(port);
                self.wr16(bus, dst, di, v);
            }
            0x6E => {
                let v = self.rd8(bus, src, si);
                bus.out_u8(port, v);
            }
            _ => {
                let v = self.rd16(bus, src, si);
                bus.out_u16(port, v);
            }
        }
        let at = if op < 0x6E { reg16::DI } else { reg16::SI };
        self.gpr[at] = self.gpr[at].wrapping_add(d);
    }

    /// The manual's clocks of an instruction that it shares with the 8086, from its ModR/M byte, whether
    /// it jumped, and `CL`.
    #[inline(always)]
    fn clocks_186(&self, op: u8, cl: u8) -> i32 {
        let m = self.modrm;
        let memory = m < 0xC0;
        let kind = m >> 3 & 7;
        let pick = |reg: i32, mem: i32| if memory { mem } else { reg };
        match op {
            0x27 | 0x2F => 4,
            0x37 => 8,
            0x3F => 7,
            0x06 | 0x0E | 0x16 | 0x1E => 9,
            0x07 | 0x17 | 0x1F => 8,
            0x00..=0x3F if op & 4 == 0 => pick(3, 10),
            0x00..=0x3F => 3 + i32::from(op & 1),
            0x40..=0x4F => 3,
            0x50..=0x5F => 10,
            0x70..=0x7F => {
                if self.flushed {
                    13
                } else {
                    4
                }
            }
            0x80..=0x83 if kind == 7 => pick(3, 10),
            0x80..=0x83 => pick(4, 16),
            0x84 | 0x85 => pick(3, 10),
            0x86 | 0x87 => pick(4, 17),
            0x88 | 0x89 => pick(2, 12),
            0x8A | 0x8B | 0x8E => pick(2, 9),
            0x8C => pick(2, 11),
            0x8D => 6,
            0x8F => pick(10, 20),
            0x90..=0x97 => 3,
            0x98 | 0x9F => 2,
            0x99 => 4,
            0x9A => 23,
            0x9B => 6,
            0x9C => 9,
            0x9D => 8,
            0x9E => 3,
            0xA0 | 0xA1 => 8,
            0xA2 | 0xA3 => 9,
            0xA8 | 0xA9 | 0xB0..=0xBF => {
                3 + i32::from(if op < 0xB0 { op & 1 } else { op >> 3 & 1 })
            }
            0xC2 => 18,
            0xC3 => 16,
            0xC4 | 0xC5 => 18,
            0xC6 | 0xC7 => pick(3, 12),
            0xCA => 25,
            0xCB => 22,
            0xCC => 45,
            0xCD => 47,
            0xCE => {
                if self.flushed {
                    48
                } else {
                    4
                }
            }
            0xCF => 28,
            0xD0 | 0xD1 => pick(2, 15),
            0xD2 | 0xD3 => pick(5, 17) + i32::from(cl),
            0xD4 => 19,
            0xD5 => 15,
            0xD7 => 11,
            0xD8..=0xDF => 6,
            0xE0..=0xE3 => {
                if self.flushed {
                    16
                } else {
                    6
                }
            }
            0xE4 | 0xE5 => 10,
            0xE6 | 0xE7 => 9,
            0xEC | 0xED => 8,
            0xEE | 0xEF => 7,
            0xE8 => 15,
            0xE9..=0xEB => 14,
            0xF6 | 0xF7 => {
                let word = op & 1 != 0;
                match kind {
                    0 | 1 => pick(4, 10),
                    2 | 3 => pick(3, 10),
                    _ => {
                        let (byte, wide) =
                            [(27, 36), (27, 36), (29, 38), (48, 57)][usize::from(kind & 3)];
                        (if word { wide } else { byte }) + pick(0, 6)
                    }
                }
            }
            0xFE | 0xFF => match kind {
                0 | 1 => pick(3, 15),
                2 => pick(13, 19),
                3 => 38,
                4 => pick(11, 17),
                5 => 26,
                _ => pick(10, 16),
            },
            _ => 2,
        }
    }
}

/// Runs one round of a loop for real and says whether it only read what nothing else changes.
struct Watch<'a, B: Bus> {
    bus: &'a mut B,
    pure: bool,
}

impl<B: Bus> Bus for Watch<'_, B> {
    fn read_u8(&mut self, addr: u32) -> u8 {
        self.pure &= self.bus.read_is_pure(addr);
        self.bus.read_u8(addr)
    }
    fn write_u8(&mut self, addr: u32, val: u8) {
        self.pure = false;
        self.bus.write_u8(addr, val);
    }
    fn fetch_u8(&mut self, addr: u32) -> u8 {
        self.pure &= self.bus.read_is_pure(addr);
        self.bus.fetch_u8(addr)
    }
    fn read_u16(&mut self, addr: u32) -> u16 {
        self.pure &= self.bus.read_is_pure(addr);
        self.bus.read_u16(addr)
    }
    fn write_u16(&mut self, addr: u32, val: u16) {
        self.pure = false;
        self.bus.write_u16(addr, val);
    }
    fn test_pin(&mut self) -> bool {
        self.pure = false;
        self.bus.test_pin()
    }
    fn in_u8(&mut self, port: u16) -> u8 {
        self.pure = false;
        self.bus.in_u8(port)
    }
    fn out_u8(&mut self, port: u16, val: u8) {
        self.pure = false;
        self.bus.out_u8(port, val);
    }
    fn poll_irq(&mut self) -> Option<u8> {
        self.bus.poll_irq()
    }
    fn ack_irq(&mut self, vec: u8) {
        self.pure = false;
        self.bus.ack_irq(vec);
    }
}

impl<const WIDE: bool, const X186: bool> Stateful for I808x<WIDE, X186> {
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"I088", 1, |io, _| {
            self.gpr.state(io);
            self.sreg.state(io);
            self.ip.state(io);
            self.flags.state(io);
            self.halted.state(io);
            self.inhibit.state(io);
            self.nmi.state(io);
            self.in_rep.state(io);
            self.cycles.state(io);
            self.queue.state(io);
        });
        if io.loading() {
            self.queue = self.queue.clamp(0, Self::QUEUE_FULL);
            self.begin();
            self.no_spin = (0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram {
        mem: Vec<u8>,
        pure: bool,
    }

    impl Bus for Ram {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.mem[addr as usize]
        }
        fn write_u8(&mut self, addr: u32, val: u8) {
            self.mem[addr as usize] = val;
        }
        fn read_is_pure(&self, _addr: u32) -> bool {
            self.pure
        }
    }

    /// A CPU at 0000:0100 with `code` there and its stack at 0x8000.
    fn at(code: &[u8]) -> (I8088, Ram) {
        let mut ram = Ram { mem: vec![0; 1 << 20], pure: false };
        ram.mem[0x100..0x100 + code.len()].copy_from_slice(code);
        let mut cpu = I8088::new();
        cpu.sreg = [0; 4];
        cpu.ip = 0x100;
        cpu.gpr[reg16::SP] = 0x8000;
        (cpu, ram)
    }

    /// The clocks of one instruction that was already in the queue.
    fn time(code: &[u8]) -> u64 {
        let (mut cpu, mut ram) = at(code);
        cpu.queue = I8088::QUEUE_FULL;
        cpu.step(&mut ram);
        cpu.cycles()
    }

    #[test]
    fn it_starts_at_ffff0_and_takes_the_far_jump_there() {
        let mut ram = Ram { mem: vec![0; 1 << 20], pure: false };
        ram.mem[0xF_FFF0..0xF_FFF5].copy_from_slice(&[0xEA, 0x00, 0xA0, 0x00, 0x00]);
        let mut cpu = I8088::new();
        cpu.step(&mut ram);
        assert_eq!(cpu.pc(), 0xA000);
    }

    #[test]
    fn a_stream_of_short_instructions_waits_for_the_bus() {
        // A NOP takes 3 clocks, but its byte takes a 4-clock bus cycle.
        let (mut cpu, mut ram) = at(&[0x90; 64]);
        for _ in 0..8 {
            cpu.step(&mut ram);
        }
        let before = cpu.cycles();
        for _ in 0..10 {
            cpu.step(&mut ram);
        }
        assert_eq!(cpu.cycles() - before, 40);
    }

    #[test]
    fn a_full_queue_hides_the_fetches_of_what_follows() {
        // MUL leaves the bus free for over 70 clocks: four NOPs after it run at 3 clocks.
        let (mut cpu, mut ram) = at(&[0xF6, 0xE3, 0x90, 0x90, 0x90, 0x90]);
        cpu.step(&mut ram);
        let before = cpu.cycles();
        for _ in 0..4 {
            cpu.step(&mut ram);
        }
        assert_eq!(cpu.cycles() - before, 12);
    }

    #[test]
    fn a_loop_to_itself_takes_17_clocks_a_round() {
        let (mut cpu, mut ram) = at(&[0xE2, 0xFE]);
        cpu.gpr[reg16::CX] = 100;
        cpu.step(&mut ram);
        let before = cpu.cycles();
        for _ in 0..10 {
            cpu.step(&mut ram);
        }
        assert_eq!(cpu.cycles() - before, 170);
    }

    #[test]
    fn a_word_in_memory_costs_four_clocks_more_than_a_byte() {
        assert_eq!(time(&[0x8A, 0x04]), 13); // MOV AL,[SI]: 8 and 5
        assert_eq!(time(&[0x8B, 0x04]), 17); // MOV AX,[SI]
        assert_eq!(time(&[0x01, 0x04]), 29); // ADD [SI],AX: 16 and 5, two words
    }

    #[test]
    fn push_sp_stores_the_new_value() {
        let (mut cpu, mut ram) = at(&[0x54]);
        cpu.step(&mut ram);
        assert_eq!(ram.read_u16(0x7FFE), 0x7FFE);
    }

    #[test]
    fn shift_counts_are_not_masked() {
        let (mut cpu, mut ram) = at(&[0xD3, 0xE0]); // SHL AX,CL
        cpu.gpr[0] = 0xFFFF;
        cpu.gpr[reg16::CX] = 33;
        cpu.queue = I8088::QUEUE_FULL;
        cpu.step(&mut ram);
        assert_eq!(cpu.gpr[0], 0);
        assert_eq!(cpu.cycles(), 8 + 4 * 33);
    }

    #[test]
    fn rotates_go_through_the_carry_only_when_they_say_so() {
        let run = |modrm: u8, cf: bool| {
            let (mut cpu, mut ram) = at(&[0xD0, modrm]);
            cpu.gpr[0] = 0x81;
            cpu.put_flag(flag::CF, cf);
            cpu.step(&mut ram);
            (cpu.gpr[0], cpu.flags & flag::CF != 0)
        };
        assert_eq!(run(0xC0, false), (0x03, true)); // ROL
        assert_eq!(run(0xC8, false), (0xC0, true)); // ROR
        assert_eq!(run(0xD0, false), (0x02, true)); // RCL
        assert_eq!(run(0xD8, true), (0xC0, true)); // RCR
        assert_eq!(run(0xF8, false), (0xC0, true)); // SAR
    }

    #[test]
    fn decimal_adjust_carries_into_the_high_digit() {
        let (mut cpu, mut ram) = at(&[0x04, 0x27, 0x27]); // ADD AL,27h; DAA
        cpu.gpr[0] = 0x95;
        cpu.step(&mut ram);
        cpu.step(&mut ram);
        assert_eq!(cpu.gpr[0], 0x22);
        assert_ne!(cpu.flags & flag::CF, 0);
    }

    #[test]
    fn a_nonmaskable_interrupt_is_taken_once_and_returns() {
        let (mut cpu, mut ram) = at(&[0x90, 0x90]);
        ram.write_u16(8, 0x200);
        ram.mem[0x200] = 0xCF;
        cpu.raise_nmi();
        cpu.step(&mut ram);
        assert_eq!(cpu.pc(), 0x200);
        cpu.step(&mut ram);
        assert_eq!(cpu.pc(), 0x100);
        cpu.step(&mut ram);
        assert_eq!(cpu.pc(), 0x101);
    }

    #[test]
    fn a_repeated_move_stops_and_goes_on_without_paying_twice() {
        let setup = || {
            let (mut cpu, mut ram) = at(&[0xF3, 0xA5]); // REP MOVSW
            cpu.gpr[reg16::CX] = 50;
            cpu.gpr[reg16::SI] = 0x1000;
            cpu.gpr[reg16::DI] = 0x2000;
            for i in 0..100 {
                ram.mem[0x1000 + i] = i as u8;
            }
            (cpu, ram)
        };
        let (mut whole, mut a) = setup();
        whole.step_until(&mut a, u64::MAX);
        let (mut parts, mut b) = setup();
        while parts.ip != 0x102 {
            let until = parts.cycles() + 60;
            parts.step_until(&mut b, until);
        }
        assert_eq!(a.mem[0x2000..0x2064], b.mem[0x2000..0x2064]);
        assert_eq!(whole.cycles(), parts.cycles());
        // Each round is 17 clocks and 4 for each of its two words.
        assert_eq!(whole.cycles(), 2 + 9 + 50 * 25);
    }

    #[test]
    fn an_interrupted_repeat_goes_on_afterwards() {
        let (mut cpu, mut ram) = at(&[0xF3, 0xAA, 0xF4]); // REP STOSB; HLT
        ram.write_u16(8, 0x200);
        ram.mem[0x200] = 0xCF;
        cpu.gpr[0] = 0x55;
        cpu.gpr[reg16::CX] = 30;
        cpu.gpr[reg16::DI] = 0x3000;
        cpu.run(&mut ram, 100);
        cpu.raise_nmi();
        cpu.run(&mut ram, 5000);
        assert!(cpu.halted);
        assert_eq!(ram.mem[0x3000..0x301E], [0x55; 30]);
        assert_eq!(ram.mem[0x301E], 0);
    }

    #[test]
    fn a_wait_loop_is_counted_with_the_same_clocks_and_registers() {
        // wait: CMP AX,[1000h]; JE wait
        let code = [0x3B, 0x06, 0x00, 0x10, 0x74, 0xFA];
        let mut ends = Vec::new();
        for pure in [false, true] {
            let (mut cpu, mut ram) = at(&code);
            ram.pure = pure;
            for until in [777, 20_000, 81_407] {
                cpu.run(&mut ram, until);
            }
            cpu.no_spin = (0, 0);
            ends.push(cpu);
        }
        assert_eq!(ends[0], ends[1]);
    }

    #[test]
    fn divide_errors_take_the_vector_at_zero() {
        let (mut cpu, mut ram) = at(&[0xF6, 0xF3]); // DIV BL, with BL 0
        ram.write_u16(0, 0x300);
        cpu.step(&mut ram);
        assert_eq!(cpu.pc(), 0x300);
    }

    #[test]
    fn a_saved_cpu_goes_on_as_it_was() {
        let (mut cpu, _) = at(&[]);
        cpu.gpr[3] = 0x1234;
        cpu.cycles = 99;
        cpu.queue = 7;
        cpu.nmi = true;
        let mut io = StateIo::save();
        cpu.state(&mut io);
        let mut other = I8088::new();
        let mut io = StateIo::load(io.into_bytes());
        other.state(&mut io);
        assert_eq!(io.failed(), None);
        assert_eq!(cpu, other);
    }

    /// A bus that counts its words and has a `TEST` pin.
    struct Words {
        mem: Vec<u8>,
        words: u32,
        test: bool,
    }

    impl Bus for Words {
        fn read_u8(&mut self, addr: u32) -> u8 {
            self.mem[addr as usize]
        }
        fn write_u8(&mut self, addr: u32, val: u8) {
            self.mem[addr as usize] = val;
        }
        fn read_u16(&mut self, addr: u32) -> u16 {
            self.words += 1;
            u16::from_le_bytes([self.mem[addr as usize], self.mem[addr as usize + 1]])
        }
        fn test_pin(&mut self) -> bool {
            self.test
        }
    }

    fn wide(code: &[u8]) -> (I8086, Words) {
        let mut ram = Words { mem: vec![0; 1 << 20], words: 0, test: false };
        ram.mem[0x100..0x100 + code.len()].copy_from_slice(code);
        let mut cpu = I8086::new();
        cpu.sreg = [0; 4];
        cpu.ip = 0x100;
        cpu.queue = I8086::QUEUE_FULL;
        (cpu, ram)
    }

    /// Runs `code` on an 80186 for `steps`, with `AX` 1234, `BX` 2000 and `SP` 800. Gives its clocks.
    fn set(code: &[u8], steps: usize) -> (I80186, Words, u64) {
        let (_, mut ram) = wide(code);
        let mut cpu = I80186::new();
        cpu.sreg = [0; 4];
        cpu.ip = 0x100;
        cpu.queue = I80186::QUEUE_FULL;
        (cpu.gpr[0], cpu.gpr[reg16::BX], cpu.gpr[reg16::SP]) = (0x1234, 0x2000, 0x800);
        for _ in 0..steps {
            cpu.step(&mut ram);
        }
        let clocks = cpu.cycles();
        (cpu, ram, clocks)
    }

    #[test]
    fn an_80186_has_its_own_instructions_and_clocks() {
        // SHL AX,4; IMUL CX,AX,10h; PUSH 5678h; ENTER 8,0; LEAVE; POP DX.
        let code =
            [0xC1, 0xE0, 4, 0x69, 0xC8, 0x10, 0, 0x68, 0x78, 0x56, 0xC8, 8, 0, 0, 0xC9, 0x5A];
        let (cpu, _, clocks) = set(&code, 6);
        assert_eq!((cpu.gpr[0], cpu.gpr[reg16::CX], cpu.gpr[reg16::DX]), (0x2340, 0x3400, 0x5678));
        assert_eq!(cpu.gpr[reg16::SP], 0x800);
        assert_eq!(clocks, 9 + 30 + 10 + 15 + 8 + 10);
        // MOV [BX],AX; ADD AX,[BX]; MOV CL,21h; SHR AX,CL with the count masked to 1.
        let (cpu, ram, clocks) = set(&[0x89, 0x07, 0x03, 0x07, 0xB1, 0x21, 0xD3, 0xE8], 4);
        assert_eq!((cpu.gpr[0], ram.mem[0x2000]), (0x1234, 0x34));
        assert_eq!(clocks, 12 + 10 + 3 + 6);
    }

    #[test]
    fn an_80186_takes_interrupt_6_for_an_opcode_it_does_not_know() {
        let (cpu, ram, _) = set(&[0x0F, 0x05], 1);
        assert_eq!(cpu.gpr[reg16::SP], 0x7FA);
        assert_eq!(ram.mem[0x7FA..0x7FC], [0, 1]);
    }

    #[test]
    fn pusha_and_popa_leave_every_register_but_sp_as_it_was() {
        let (cpu, _, clocks) = set(&[0x60, 0xB8, 1, 0, 0x61], 3);
        assert_eq!((cpu.gpr[0], cpu.gpr[reg16::SP]), (0x1234, 0x800));
        assert_eq!(clocks, 36 + 4 + 51);
    }

    #[test]
    fn an_8086_reads_a_word_at_an_even_address_at_once() {
        // MOV BX,[1000h] and MOV BX,[1001h]: 8 clocks and 6 for the address, then 4 more.
        let (mut cpu, mut ram) = wide(&[0x8B, 0x1E, 0x00, 0x10]);
        cpu.step(&mut ram);
        assert_eq!((cpu.cycles(), ram.words), (14, 1));
        let (mut cpu, mut ram) = wide(&[0x8B, 0x1E, 0x01, 0x10]);
        cpu.step(&mut ram);
        assert_eq!((cpu.cycles(), ram.words), (18, 0));
    }

    #[test]
    fn a_wait_lasts_until_the_test_pin_is_active() {
        let (mut cpu, mut ram) = wide(&[0x9B, 0x40]); // WAIT; INC AX
        cpu.run(&mut ram, 1000);
        assert_eq!((cpu.ip, cpu.cycles(), cpu.gpr[0]), (0x100, 1000, 0));
        ram.test = true;
        cpu.run(&mut ram, 1005);
        assert_eq!((cpu.ip, cpu.cycles(), cpu.gpr[0]), (0x102, 1005, 1));
    }
}
