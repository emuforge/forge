//! Idle loops: a loop that the program runs while it waits for an interrupt, skipped by whole
//! periods with the same result as running it.
//!
//! **What is proved before a skip.** From the state at the loop's head, the interpreter runs the
//! loop on a copy of the CPU, through a bus ([`Shadow`]) that keeps every write to itself and
//! reads only memory that the board declares plain ([`Bus::plain`]), until it is back at the head
//! with each register that it read before writing as it was. That is one *period*: one or more
//! turns of the loop. Each place that the period writes has to end as it was, but for
//! *counters*: places that it loads, adds a constant to and stores back. Each value carries
//! where it came from ([`Tag`]), and a value that comes from a counter may only be added to and
//! stored back where it came from, compared with a constant ([`Bound`]), or left in a register
//! that the period writes before it reads. No interrupt can be taken at any interrupt mask that
//! the period sets, and it touches no on-chip register. Then each period does what the one
//! before did, but for the counters, which grow by the same step each period, as long as each
//! comparison of a counter comes out as it did.
//!
//! **What a skip does.** With `m` whole periods left before the end of the run or the next timer
//! event (fewer if a comparison would change), it adds `m - 1` periods of cycles and steps to the
//! counters, and the interpreter runs the last one, which writes again every register that the
//! skipped ones would have left changed. Nothing else changes: registers, memory and cycles are
//! the interpreter's, bit for bit, at the end of every run. A proof is kept with what it read
//! (code, memory, registers) and checked again before a later skip at the same head.

use crate::{Bus, Plain, Sh2, sr};

/// Most instructions that one proof runs.
const STEPS: usize = 1024;
/// Most places that one period writes.
const WRITES: usize = 64;
/// Most proofs kept.
const PROOFS: usize = 4;
/// Times a kept proof does not hold at its head before it is made again.
const MISSES: u16 = 64;
/// Askings ignored after a proof failed at a head, at first and at most, doubling with each
/// failure there: when the loop did not come back to the state it began in (it may, from a later
/// turn), and when it cannot be proved.
const BACKOFF_NOT_YET: (u16, u16) = (4, 256);
const BACKOFF_NEVER: (u16, u16) = (16, 4096);
/// Proofs in a row tried again at once after [`Fail::Unsettled`].
const UNSETTLED: u8 = 2;
/// Most times a proof comes back to the head without closing a period.
const ARRIVALS: u32 = 20;

/// The registers of a proof: `R0..=R15`, then these.
const PR: u8 = 16;
const GBR: u8 = 17;
const MACH: u8 = 18;
const MACL: u8 = 19;
/// `SR.T`.
const T: u8 = 20;
/// `SR` but `T`: `M`, `Q`, `I3..I0`, `S`.
const SRX: u8 = 21;
/// Registers that can hold a counter's value.
const TAGGED: usize = 20;
const TAGGED_MASK: u32 = (1 << TAGGED) - 1;

/// Where a value came from: `size` bytes loaded at `addr` from memory as it was before the period,
/// plus `off`, modulo `2^(8 * size)`. `size == 0`: from nowhere that matters.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tag {
    addr: u32,
    size: u8,
    off: u32,
}

impl Tag {
    const NONE: Self = Self { addr: 0, size: 0, off: 0 };

    const fn is(self) -> bool {
        self.size != 0
    }
}

/// `size` bytes of memory at `addr`.
#[derive(Clone, Copy, Debug, Default)]
struct Cell {
    addr: u32,
    size: u8,
    value: u32,
    tag: Tag,
}

const fn overlaps(a: u32, a_size: u8, b: u32, b_size: u8) -> bool {
    a < b.wrapping_add(b_size as u32) && b < a.wrapping_add(a_size as u32)
}

const fn size_mask(size: u8) -> u32 {
    if size >= 4 { u32::MAX } else { (1 << (8 * size as u32)) - 1 }
}

/// A counter: `size` bytes at `addr` grow by `step` each period.
#[derive(Clone, Copy, Debug)]
struct Counter {
    addr: u32,
    size: u8,
    step: u32,
}

/// A counter that the period compares with a constant: the comparison gives the same `T` while
/// the counter's 32 bits plus `off`, ordered unsigned or signed ([`order`]), stay in `lo..=hi`.
#[derive(Clone, Copy, Debug)]
struct Bound {
    addr: u32,
    off: u32,
    signed: bool,
    lo: u32,
    hi: u32,
    step: u32,
}

/// `value` in an order where unsigned comparison gives the signed order when `signed`.
const fn order(value: u32, signed: bool) -> u32 {
    if signed { value ^ 0x8000_0000 } else { value }
}

/// A comparison seen in a proof: a counter's value `tag` (then `value`) against `with`.
#[derive(Clone, Copy, Debug)]
struct Compare {
    tag: Tag,
    value: u32,
    with: u32,
    signed: bool,
}

/// When `op` compares register `r` with a constant, that constant and whether the order is
/// signed. `T` is then a function of where `r` lies against it: below, equal or above.
fn compares(op: u16, r: u8, cpu: &Sh2, tags: &[Tag; TAGGED]) -> Option<(u32, bool)> {
    let n = ((op >> 8) & 0x0F) as u8;
    let m = ((op >> 4) & 0x0F) as u8;
    match op >> 12 {
        0x2 if op & 0x000F == 0x8 && n == m => Some((0, false)),
        0x3 if matches!(op & 0x000F, 0x0 | 0x2 | 0x3 | 0x6 | 0x7) => {
            let other = if r == n { m } else { n };
            if tags[usize::from(other)].is() && other != r {
                return None;
            }
            Some((reg(cpu, other), matches!(op & 0x000F, 0x3 | 0x7)))
        }
        0x4 if matches!(op & 0x00FF, 0x11 | 0x15) => Some((0, true)),
        0x8 if n == 0x8 => Some((i32::from(op as u8 as i8) as u32, false)),
        _ => None,
    }
}

/// What a period was proved from, and what it does.
#[derive(Clone, Debug)]
struct Proof {
    head: u32,
    /// `SR` at the head; `T` counts only when the period reads it before writing it.
    sr: u32,
    /// Registers read before written, by the numbers above.
    live: u32,
    regs: [u32; TAGGED],
    /// The lowest interrupt mask in the period.
    min_imask: u8,
    cycles: u64,
    counters: Vec<Counter>,
    bounds: Vec<Bound>,
    /// Memory as the proof read it, and as it was where the period writes.
    inputs: Vec<Cell>,
    /// Places the period writes, which have to stay writable.
    writes: Vec<(u32, u8)>,
    code: Vec<(u32, u16)>,
    misses: u16,
}

/// A head where a proof failed.
#[derive(Clone, Copy)]
struct Failed {
    head: u32,
    /// Askings left to ignore.
    left: u16,
    /// Askings to ignore after the next failure.
    wait: u16,
    /// Proofs in a row that failed only because memory had not settled yet.
    unsettled: u8,
}

/// Why a proof failed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Fail {
    /// The loop cannot be skipped.
    Never,
    /// It came back to the head too often without closing a period.
    NotYet,
    /// The same, but once with every register as it began: memory changed in the first period
    /// (a flag set), so a proof begun a period later may close.
    Unsettled,
}

/// Idle-loop state of an [`Sh2`]: derived, never saved. A clone starts empty, and two compare
/// equal, as it changes how fast a run goes and never what it does.
pub(crate) struct SpinState {
    /// Where the last backward branch went.
    pub(crate) head: u32,
    /// A backward branch went to `head` again: try a skip at the next instruction boundary.
    pub(crate) ask: bool,
    /// No asking at `head` until a backward branch goes elsewhere.
    blocked: bool,
    /// Never skip ([`Sh2::set_idle_skip`]): a setting, kept by a reset and a clone.
    off: bool,
    proofs: Vec<Proof>,
    /// Heads where a proof failed.
    failed: [Failed; 32],
    next_failed: usize,
    /// Cycles skipped, for the tests.
    #[cfg(test)]
    pub(crate) skipped: u64,
}

impl SpinState {
    pub(crate) const fn new() -> Self {
        Self {
            head: 1,
            ask: false,
            blocked: false,
            off: false,
            proofs: Vec::new(),
            failed: [Failed { head: 1, left: 0, wait: 0, unsettled: 0 }; 32],
            next_failed: 0,
            #[cfg(test)]
            skipped: 0,
        }
    }

    pub(crate) fn clear(&mut self) {
        *self = Self { off: self.off, ..Self::new() };
    }
}

impl Clone for SpinState {
    fn clone(&self) -> Self {
        Self { off: self.off, ..Self::new() }
    }
}

impl PartialEq for SpinState {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for SpinState {}

impl core::fmt::Debug for SpinState {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SpinState")
    }
}

/// How a value moves through an instruction, for the tags.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Flow {
    /// Results carry no tag.
    None,
    /// Register `.1` becomes register `.0`.
    Copy(u8, u8),
    /// Register `.0` gets a constant added.
    Add(u8),
    /// `ADD Rm,Rn`: `(m, n)`.
    AddReg(u8, u8),
    /// Register `.0` is loaded.
    Load(u8),
    /// A load whose value only decides something (read, changed and written back, or tested).
    LoadUse,
    /// Register `.0` is stored (`T` and `SRX` store a value with no tag).
    Store(u8),
}

impl Flow {
    /// Registers that the flow reads.
    const fn reads(self) -> u32 {
        match self {
            Self::Copy(src, _) | Self::Store(src) => 1 << src,
            Self::Add(n) => 1 << n,
            Self::AddReg(m, n) => (1 << m) | (1 << n),
            Self::None | Self::Load(_) | Self::LoadUse => 0,
        }
    }
}

/// What an instruction reads, writes and touches.
#[derive(Clone, Copy)]
struct Fx {
    /// Registers whose value decides something: an address, a result with no tag, `T`, `SR`,
    /// a branch.
    uses: u32,
    /// Registers written with a result that carries no tag (and the flow's own).
    writes: u32,
    flow: Flow,
    loads: u8,
    stores: u8,
    /// A branch, which may not stand in a delay slot.
    branch: bool,
}

impl Fx {
    const fn new(uses: u32, writes: u32, flow: Flow) -> Self {
        Self { uses, writes, flow, loads: 0, stores: 0, branch: false }
    }

    const fn load(uses: u32, writes: u32, dst: u8) -> Self {
        Self { uses, writes, flow: Flow::Load(dst), loads: 1, stores: 0, branch: false }
    }

    const fn store(uses: u32, writes: u32, src: u8) -> Self {
        Self { uses, writes, flow: Flow::Store(src), loads: 0, stores: 1, branch: false }
    }

    const fn branch(uses: u32, writes: u32) -> Self {
        Self { uses, writes, flow: Flow::None, loads: 0, stores: 0, branch: true }
    }
}

const fn b(r: u8) -> u32 {
    1 << r
}

/// The effects of `op`, or `None` for an instruction that a proof does not take (exceptions,
/// `SLEEP`, `RTE`, `TAS.B`, `MAC`, `VBR`, loads to `SR`, and anything illegal). It follows
/// `execute.rs` arm by arm.
fn fx(op: u16) -> Option<Fx> {
    let n = ((op >> 8) & 0x0F) as u8;
    let m = ((op >> 4) & 0x0F) as u8;
    let (bn, bm) = (b(n), b(m));
    let none = Flow::None;
    Some(match op >> 12 {
        0x0 => match op & 0x000F {
            0x2 => match op & 0x00F0 {
                0x00 => Fx::new(b(T) | b(SRX), bn, none),
                0x10 => Fx::new(0, 0, Flow::Copy(GBR, n)),
                _ => return None,
            },
            0x3 => match op & 0x00F0 {
                0x00 => Fx::branch(bn, b(PR)),
                0x20 => Fx::branch(bn, 0),
                _ => return None,
            },
            0x4..=0x6 => Fx::store(b(0) | bn, 0, m),
            0x7 => Fx::new(bn | bm, b(MACL), none),
            0x8 => match op {
                0x0008 | 0x0018 => Fx::new(0, b(T), none),
                0x0028 => Fx::new(0, b(MACH) | b(MACL), none),
                _ => return None,
            },
            0x9 => match op & 0x00F0 {
                0x00 if n == 0 => Fx::new(0, 0, none),
                0x10 if n == 0 => Fx::new(b(SRX), b(T) | b(SRX), none),
                0x20 => Fx::new(b(T), bn, none),
                _ => return None,
            },
            0xA => match op & 0x00F0 {
                0x00 => Fx::new(0, 0, Flow::Copy(MACH, n)),
                0x10 => Fx::new(0, 0, Flow::Copy(MACL, n)),
                0x20 => Fx::new(0, 0, Flow::Copy(PR, n)),
                _ => return None,
            },
            0xB if op == 0x000B => Fx::branch(b(PR), 0),
            0xC..=0xE => Fx::load(b(0) | bm, 0, n),
            _ => return None,
        },
        0x1 => Fx::store(bn, 0, m),
        0x2 => match op & 0x000F {
            0x0..=0x2 => Fx::store(bn, 0, m),
            0x4..=0x6 => Fx::store(bn, bn, m),
            0x7 => Fx::new(bn | bm | b(SRX), b(T) | b(SRX), none),
            0x8 | 0xC => Fx::new(bn | bm, b(T), none),
            0x9..=0xB | 0xD => Fx::new(bn | bm, bn, none),
            0xE | 0xF => Fx::new(bn | bm, b(MACL), none),
            _ => return None,
        },
        0x3 => match op & 0x000F {
            0x0 | 0x2 | 0x3 | 0x6 | 0x7 => Fx::new(bn | bm, b(T), none),
            0x4 => Fx::new(bn | bm | b(T) | b(SRX), bn | b(T) | b(SRX), none),
            0x5 | 0xD => Fx::new(bn | bm, b(MACH) | b(MACL), none),
            0x8 => Fx::new(bn | bm, bn, none),
            0xA | 0xE => Fx::new(bn | bm | b(T), bn | b(T), none),
            0xB | 0xF => Fx::new(bn | bm, bn | b(T), none),
            0xC => Fx::new(0, 0, Flow::AddReg(m, n)),
            _ => return None,
        },
        0x4 => match op & 0x00FF {
            0x00 | 0x01 | 0x04 | 0x05 | 0x20 | 0x21 => Fx::new(bn, bn | b(T), none),
            0x24 | 0x25 => Fx::new(bn | b(T), bn | b(T), none),
            0x08 | 0x09 | 0x18 | 0x19 | 0x28 | 0x29 => Fx::new(bn, bn, none),
            0x10 => Fx::new(bn, bn | b(T), none),
            0x11 | 0x15 => Fx::new(bn, b(T), none),
            0x02 => Fx::store(bn, bn, MACH),
            0x12 => Fx::store(bn, bn, MACL),
            0x22 => Fx::store(bn, bn, PR),
            0x13 => Fx::store(bn, bn, GBR),
            0x03 => Fx { uses: bn | b(T) | b(SRX), ..Fx::store(bn, bn, T) },
            0x06 => Fx::load(bn, bn, MACH),
            0x16 => Fx::load(bn, bn, MACL),
            0x26 => Fx::load(bn, bn, PR),
            0x17 => Fx::load(bn, bn, GBR),
            0x07 => Fx { loads: 1, flow: Flow::LoadUse, ..Fx::new(bn, bn | b(T) | b(SRX), none) },
            0x0A => Fx::new(0, 0, Flow::Copy(n, MACH)),
            0x1A => Fx::new(0, 0, Flow::Copy(n, MACL)),
            0x2A => Fx::new(0, 0, Flow::Copy(n, PR)),
            0x1E => Fx::new(0, 0, Flow::Copy(n, GBR)),
            0x0E => Fx::new(bn, b(T) | b(SRX), none),
            0x0B => Fx::branch(bn, b(PR)),
            0x2B => Fx::branch(bn, 0),
            _ => return None,
        },
        0x5 => Fx::load(bm, 0, n),
        0x6 => match op & 0x000F {
            0x0..=0x2 => Fx::load(bm, 0, n),
            0x3 => Fx::new(0, 0, Flow::Copy(m, n)),
            0x4..=0x6 => Fx::load(bm, bm, n),
            0xA => Fx::new(bm | b(T), bn | b(T), none),
            _ => Fx::new(bm, bn, none),
        },
        0x7 => Fx::new(0, 0, Flow::Add(n)),
        0x8 => match n {
            0x0 | 0x1 => Fx::store(bm, 0, 0),
            0x4 | 0x5 => Fx::load(bm, 0, 0),
            0x8 => Fx::new(b(0), b(T), none),
            0x9 | 0xB | 0xD | 0xF => Fx::branch(b(T), 0),
            _ => return None,
        },
        0x9 | 0xD => Fx::load(0, 0, n),
        0xA => Fx::branch(0, 0),
        0xB => Fx::branch(0, b(PR)),
        0xC => match n {
            0x0..=0x2 => Fx::store(b(GBR), 0, 0),
            0x4..=0x6 => Fx::load(b(GBR), 0, 0),
            0x7 => Fx::new(0, b(0), none),
            0x8 => Fx::new(b(0), b(T), none),
            0x9..=0xB => Fx::new(b(0), b(0), none),
            0xC => Fx { loads: 1, flow: Flow::LoadUse, ..Fx::new(b(0) | b(GBR), b(T), none) },
            0xD..=0xF => {
                Fx { loads: 1, stores: 1, flow: Flow::LoadUse, ..Fx::new(b(0) | b(GBR), 0, none) }
            }
            _ => return None,
        },
        0xE => Fx::new(0, bn, none),
        _ => return None,
    })
}

/// A bus for a proof: writes stay here, and only plain memory is read.
struct Shadow<'a, B: Bus> {
    bus: &'a mut B,
    at: u64,
    writes: [Cell; WRITES],
    n_writes: usize,
    /// Memory as it was, as the proof read it (with repeats).
    inputs: Vec<Cell>,
    /// The instruction words of the period (with repeats).
    code: Vec<(u32, u16)>,
    loads: u8,
    stores: u8,
    load_tag: Tag,
    store_tag: Tag,
    fail: bool,
}

impl<'a, B: Bus> Shadow<'a, B> {
    fn new(bus: &'a mut B, at: u64) -> Self {
        Self {
            bus,
            at,
            writes: [Cell::default(); WRITES],
            n_writes: 0,
            inputs: Vec::new(),
            code: Vec::new(),
            loads: 0,
            stores: 0,
            load_tag: Tag::NONE,
            store_tag: Tag::NONE,
            fail: false,
        }
    }

    fn readable(&self, addr: u32, size: u8) -> bool {
        let last = addr.wrapping_add(u32::from(size) - 1);
        self.bus.plain(addr) != Plain::No && self.bus.plain(last) != Plain::No
    }

    fn writable(&self, addr: u32, size: u8) -> bool {
        let last = addr.wrapping_add(u32::from(size) - 1);
        self.bus.plain(addr) == Plain::ReadWrite && self.bus.plain(last) == Plain::ReadWrite
    }

    /// Memory as it was, which the proof reads.
    fn read_through(&mut self, addr: u32, size: u8) -> u32 {
        let at = self.at;
        match size {
            1 => u32::from(self.bus.read_u8(addr, at)),
            2 => u32::from(self.bus.read_u16(addr, at)),
            _ => self.bus.read_u32(addr, at),
        }
    }

    fn load(&mut self, addr: u32, size: u8) -> u32 {
        self.loads += 1;
        if addr & (u32::from(size) - 1) != 0 {
            self.fail = true;
            return 0;
        }
        for w in &self.writes[..self.n_writes] {
            if overlaps(w.addr, w.size, addr, size) {
                if w.addr == addr && w.size == size {
                    self.load_tag = w.tag;
                    return w.value;
                }
                self.fail = true;
                return 0;
            }
        }
        if !self.readable(addr, size) {
            self.fail = true;
            return 0;
        }
        let value = self.read_through(addr, size);
        self.inputs.push(Cell { addr, size, value, tag: Tag::NONE });
        self.load_tag = Tag { addr, size, off: 0 };
        value
    }

    fn store(&mut self, addr: u32, size: u8, value: u32) {
        self.stores += 1;
        if addr & (u32::from(size) - 1) != 0 || !self.writable(addr, size) {
            self.fail = true;
            return;
        }
        let value = value & size_mask(size);
        let tag = self.store_tag;
        for w in &mut self.writes[..self.n_writes] {
            if overlaps(w.addr, w.size, addr, size) {
                if w.addr == addr && w.size == size {
                    w.value = value;
                    w.tag = tag;
                } else {
                    self.fail = true;
                }
                return;
            }
        }
        if self.n_writes == WRITES {
            self.fail = true;
            return;
        }
        self.writes[self.n_writes] = Cell { addr, size, value, tag };
        self.n_writes += 1;
    }

    fn fetch(&mut self, addr: u32) -> u16 {
        if addr >= 0xC000_0000 || addr & 1 != 0 || !self.readable(addr, 2) {
            self.fail = true;
            return 0x0009;
        }
        self.bus.fetch_u16(addr, self.at)
    }
}

impl<B: Bus> Bus for Shadow<'_, B> {
    fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
        self.load(addr, 1) as u8
    }

    fn read_u16(&mut self, addr: u32, _at: u64) -> u16 {
        self.load(addr, 2) as u16
    }

    fn read_u32(&mut self, addr: u32, _at: u64) -> u32 {
        self.load(addr, 4)
    }

    fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
        self.store(addr, 1, u32::from(val));
    }

    fn write_u16(&mut self, addr: u32, val: u16, _at: u64) {
        self.store(addr, 2, u32::from(val));
    }

    fn write_u32(&mut self, addr: u32, val: u32, _at: u64) {
        self.store(addr, 4, val);
    }

    fn fetch_u16(&mut self, addr: u32, _at: u64) -> u16 {
        self.fetch(addr)
    }

    fn fetch_internal_ram(&mut self, _addr: u32, _ram: &[u8; 4096], _at: u64) -> Option<u16> {
        self.fail = true;
        Some(0x0009)
    }

    fn dma_read_u8(&mut self, _addr: u32, _at: u64) -> u8 {
        self.fail = true;
        0
    }

    fn dma_read_u16(&mut self, _addr: u32, _at: u64) -> u16 {
        self.fail = true;
        0
    }

    fn dma_read_u32(&mut self, _addr: u32, _at: u64) -> u32 {
        self.fail = true;
        0
    }

    fn irq_level(&self) -> u8 {
        self.bus.irq_level()
    }

    fn irq_vector(&mut self, level: u8) -> u8 {
        self.fail = true;
        crate::vector::AUTOVECTOR_BASE + (level >> 1)
    }

    fn ack_irq(&mut self, _level: u8, _vector: u8, _at: u64) {
        self.fail = true;
    }
}

/// Register `r` of a proof, by the numbers above.
fn reg(cpu: &Sh2, r: u8) -> u32 {
    match r {
        0..=15 => cpu.r[usize::from(r)],
        PR => cpu.pr,
        GBR => cpu.gbr,
        MACH => cpu.mach,
        MACL => cpu.macl,
        T => cpu.sr & sr::T,
        _ => cpu.sr & !sr::T,
    }
}

/// The bits set in `mask`, lowest first.
fn bits(mut mask: u32) -> impl Iterator<Item = u8> {
    core::iter::from_fn(move || {
        if mask == 0 {
            return None;
        }
        let r = mask.trailing_zeros() as u8;
        mask &= mask - 1;
        Some(r)
    })
}

/// What an arrival at the head shows.
enum Verdict {
    Proof(Box<Proof>),
    NotYet,
    /// Every register as it began, but not memory.
    Unsettled,
    Never,
}

impl Sh2 {
    /// Notes a backward branch to `target`: the second one in a row asks for a skip.
    #[inline(always)]
    pub(crate) fn note_back(&mut self, target: u32) {
        if target == self.spin.head {
            if !self.spin.blocked {
                // Taken up at the next boundary by the run loop's event check (`event_cold`),
                // which keeps the hot loop as it is.
                self.spin.ask = true;
                self.next_event_cycle = 0;
            }
        } else {
            self.spin.head = target;
            self.spin.blocked = self.spin.off;
        }
    }

    /// Whether [`Sh2::run`] skips idle loops (on by default). Off, it runs every instruction;
    /// both give the same state at the end of every run.
    pub fn set_idle_skip(&mut self, on: bool) {
        self.spin.off = !on;
        self.spin.blocked |= !on;
        self.spin.ask &= on;
    }

    /// The highest interrupt level that is pending, or 16 for an NMI.
    fn pending_level<B: Bus>(&self, bus: &B) -> u8 {
        if self.nmi_pending {
            return 16;
        }
        bus.irq_level().min(15).max(self.ext_irl).max(self.internal_irq_level)
    }

    /// The run loop's event check: a timer event that is due, or an asking for a skip
    /// ([`Sh2::note_back`]), which set `next_event_cycle` to 0. A skip leaves at least one period
    /// before `until` and the next event, so the run loop goes on as it would have.
    #[cold]
    #[inline(never)]
    pub(crate) fn event_cold<B: Bus>(&mut self, bus: &mut B, until: u64) {
        let ask = self.spin.ask;
        if ask {
            self.next_event_cycle = self.periph.next_timer_event();
        }
        if self.cycles >= self.next_event_cycle {
            self.sync_timers();
        }
        if !ask {
            return;
        }
        if self.in_delay_slot {
            // Ask again at the boundary after the slot.
            self.next_event_cycle = 0;
            return;
        }
        if self.irq_check && self.has_pending_interrupt(bus) {
            self.spin.ask = false;
            return;
        }
        self.skip_idle(bus, until);
    }

    /// At an instruction boundary with no interrupt pending, skips whole periods of the idle loop
    /// at `PC` (the module's docs). Whether it did.
    #[cold]
    #[inline(never)]
    pub(crate) fn skip_idle<B: Bus>(&mut self, bus: &mut B, until: u64) -> bool {
        self.spin.ask = false;
        let head = self.spin.head;
        if self.pc != head || self.sleeping || self.in_delay_slot {
            return false;
        }
        let limit = until.min(self.next_event_cycle);
        if limit <= self.cycles {
            return false;
        }
        if let Some(i) = self.spin.proofs.iter().position(|p| p.head == head) {
            let mut proof = self.spin.proofs.swap_remove(i);
            if self.holds(&proof, bus) {
                proof.misses = 0;
                let done = self.apply(bus, limit, &proof);
                self.spin.proofs.push(proof);
                return done;
            }
            proof.misses += 1;
            if proof.misses < MISSES {
                self.spin.proofs.push(proof);
                return false;
            }
        }
        if let Some(f) = self.spin.failed.iter_mut().find(|f| f.head == head && f.left > 0) {
            f.left -= 1;
            self.spin.blocked = true;
            return false;
        }
        match self.prove(bus) {
            Ok(proof) => {
                if let Some(f) = self.spin.failed.iter_mut().find(|f| f.head == head) {
                    f.unsettled = 0;
                }
                if self.spin.proofs.len() == PROOFS {
                    self.spin.proofs.remove(0);
                }
                let done = self.apply(bus, limit, &proof);
                self.spin.proofs.push(proof);
                done
            }
            Err(fail) => {
                let at = self.spin.failed.iter().position(|f| f.head == head);
                let i = at.unwrap_or(self.spin.next_failed);
                if at.is_none() {
                    self.spin.next_failed = (self.spin.next_failed + 1) % self.spin.failed.len();
                    self.spin.failed[i] = Failed { head, left: 0, wait: 0, unsettled: 0 };
                }
                let f = &mut self.spin.failed[i];
                if fail == Fail::Unsettled && f.unsettled < UNSETTLED {
                    // Try again at the next asking, from a later turn.
                    f.unsettled += 1;
                    return false;
                }
                f.unsettled = 0;
                let (first, most) =
                    if fail == Fail::Never { BACKOFF_NEVER } else { BACKOFF_NOT_YET };
                f.wait =
                    if at.is_some() { f.wait.saturating_mul(2).clamp(first, most) } else { first };
                f.left = f.wait;
                self.spin.blocked = true;
                false
            }
        }
    }

    /// Adds `m - 1` periods of `proof`, with `m` the whole periods before `limit`, and fewer when
    /// a counter would leave a [`Bound`] in a skipped period.
    fn apply<B: Bus>(&mut self, bus: &mut B, limit: u64, proof: &Proof) -> bool {
        let cycles = proof.cycles;
        let mut k = ((limit - self.cycles) / cycles).saturating_sub(1);
        let at = self.cycles;
        for b in &proof.bounds {
            let u = order(bus.read_u32(b.addr, at).wrapping_add(b.off), b.signed);
            let d = b.step as i32;
            let turns = if d > 0 {
                b.hi.saturating_sub(u) / d.unsigned_abs()
            } else {
                u.saturating_sub(b.lo) / d.unsigned_abs()
            };
            k = k.min(u64::from(turns) + 1);
        }
        if k == 0 {
            return false;
        }
        for c in &proof.counters {
            let add = (k as u32).wrapping_mul(c.step);
            match c.size {
                1 => {
                    let v = bus.read_u8(c.addr, at).wrapping_add(add as u8);
                    bus.write_u8(c.addr, v, at);
                }
                2 => {
                    let v = bus.read_u16(c.addr, at).wrapping_add(add as u16);
                    bus.write_u16(c.addr, v, at);
                }
                _ => {
                    let v = bus.read_u32(c.addr, at).wrapping_add(add);
                    bus.write_u32(c.addr, v, at);
                }
            }
        }
        self.cycles += k * cycles;
        #[cfg(test)]
        {
            self.spin.skipped += k * cycles;
        }
        true
    }

    /// Whether `proof` holds now: the same registers, code and memory, and no interrupt that its
    /// masks would let in.
    fn holds<B: Bus>(&self, proof: &Proof, bus: &mut B) -> bool {
        let t = if proof.live & b(T) != 0 { 0 } else { sr::T };
        if (self.sr ^ proof.sr) & !t != 0 {
            return false;
        }
        if bits(proof.live & TAGGED_MASK).any(|r| reg(self, r) != proof.regs[usize::from(r)]) {
            return false;
        }
        if self.pending_level(bus) > proof.min_imask {
            return false;
        }
        let at = self.cycles;
        let readable = |bus: &B, addr: u32, size: u8| {
            bus.plain(addr) != Plain::No
                && bus.plain(addr.wrapping_add(u32::from(size) - 1)) != Plain::No
        };
        let writable = |bus: &B, addr: u32, size: u8| {
            bus.plain(addr) == Plain::ReadWrite
                && bus.plain(addr.wrapping_add(u32::from(size) - 1)) == Plain::ReadWrite
        };
        for &(addr, word) in &proof.code {
            if !readable(bus, addr, 2) || bus.fetch_u16(addr, at) != word {
                return false;
            }
        }
        for c in &proof.inputs {
            if !readable(bus, c.addr, c.size) {
                return false;
            }
            let v = match c.size {
                1 => u32::from(bus.read_u8(c.addr, at)),
                2 => u32::from(bus.read_u16(c.addr, at)),
                _ => bus.read_u32(c.addr, at),
            };
            if v != c.value {
                return false;
            }
        }
        if !proof.writes.iter().all(|&(addr, size)| writable(bus, addr, size)) {
            return false;
        }
        proof.bounds.iter().all(|b| {
            let u = order(bus.read_u32(b.addr, at).wrapping_add(b.off), b.signed);
            (b.lo..=b.hi).contains(&u)
        })
    }

    /// Runs the loop at `PC` on a copy of the CPU until it proves a period, or [`Fail`]s.
    fn prove<B: Bus>(&self, bus: &mut B) -> Result<Proof, Fail> {
        let head = self.pc;
        let pending = self.pending_level(bus);
        let mut cpu = self.clone();
        let mut sh = Shadow::new(bus, self.cycles);
        let mut tags = [Tag::NONE; TAGGED];
        let (mut live, mut written) = (0u32, 0u32);
        let mut min_imask = self.imask();
        let mut arrivals = 0;
        let mut unsettled = false;
        if pending > min_imask {
            return Err(Fail::Never);
        }
        let mut used = Used::default();
        let mut cmps: Vec<Compare> = Vec::new();
        for _ in 0..STEPS {
            let op = sh.fetch(cpu.pc);
            if sh.fail {
                return Err(Fail::Never);
            }
            sh.code.push((cpu.pc, op));
            let fx = fx(op).ok_or(Fail::Never)?;
            if fx.branch && cpu.in_delay_slot {
                return Err(Fail::Never);
            }
            live |= (fx.uses | fx.flow.reads()) & !written;
            for r in bits(fx.uses & TAGGED_MASK) {
                let tag = tags[usize::from(r)];
                if !tag.is() {
                    continue;
                }
                if let Some((with, signed)) = compares(op, r, &cpu, &tags)
                    && tag.size == 4
                    && cmps.len() < 16
                {
                    cmps.push(Compare { tag, value: reg(&cpu, r), with, signed });
                    continue;
                }
                if !used.note(tag) {
                    return Err(Fail::Never);
                }
            }
            sh.store_tag = match fx.flow {
                Flow::Store(src) if usize::from(src) < TAGGED => tags[usize::from(src)],
                _ => Tag::NONE,
            };
            let (old_m, old_n, tag_m, tag_n) = match fx.flow {
                Flow::AddReg(m, n) => {
                    let (tm, tn) = (tags[usize::from(m)], tags[usize::from(n)]);
                    if tm.is() && tn.is() && !(used.note(tm) && used.note(tn)) {
                        return Err(Fail::Never);
                    }
                    (reg(&cpu, m), reg(&cpu, n), tm, tn)
                }
                Flow::Add(n) => (0, reg(&cpu, n), Tag::NONE, tags[usize::from(n)]),
                Flow::Copy(src, _) => (0, 0, tags[usize::from(src)], Tag::NONE),
                _ => (0, 0, Tag::NONE, Tag::NONE),
            };
            sh.loads = 0;
            sh.stores = 0;
            cpu.exec_one(&mut sh);
            if sh.fail || sh.loads != fx.loads || sh.stores != fx.stores || cpu.sleeping {
                return Err(Fail::Never);
            }
            for r in bits(fx.writes & TAGGED_MASK) {
                tags[usize::from(r)] = Tag::NONE;
            }
            written |= fx.writes;
            match fx.flow {
                Flow::Copy(_, dst) => {
                    tags[usize::from(dst)] = tag_m;
                    written |= b(dst);
                }
                Flow::Add(n) => {
                    let mut t = tag_n;
                    t.off = t.off.wrapping_add(reg(&cpu, n).wrapping_sub(old_n));
                    tags[usize::from(n)] = if t.is() { t } else { Tag::NONE };
                    written |= b(n);
                }
                Flow::AddReg(_, n) => {
                    tags[usize::from(n)] = match (tag_m.is(), tag_n.is()) {
                        (true, false) => Tag { off: tag_m.off.wrapping_add(old_n), ..tag_m },
                        (false, true) => Tag { off: tag_n.off.wrapping_add(old_m), ..tag_n },
                        _ => Tag::NONE,
                    };
                    written |= b(n);
                }
                Flow::Load(dst) => {
                    if usize::from(dst) < TAGGED {
                        tags[usize::from(dst)] = sh.load_tag;
                    }
                    written |= b(dst);
                }
                Flow::LoadUse => {
                    if !used.note(sh.load_tag) {
                        return Err(Fail::Never);
                    }
                }
                Flow::None | Flow::Store(_) => {}
            }
            min_imask = min_imask.min(cpu.imask());
            if pending > min_imask {
                return Err(Fail::Never);
            }
            if cpu.pc != head || cpu.in_delay_slot {
                continue;
            }
            match self.fixed(&cpu, &mut sh, &tags, live, used.list(), &cmps) {
                Verdict::NotYet => {
                    arrivals += 1;
                    if arrivals == ARRIVALS {
                        return Err(if unsettled { Fail::Unsettled } else { Fail::NotYet });
                    }
                }
                Verdict::Never => return Err(Fail::Never),
                Verdict::Unsettled => {
                    unsettled = true;
                    arrivals += 1;
                    if arrivals == ARRIVALS {
                        return Err(Fail::Unsettled);
                    }
                }
                Verdict::Proof(mut proof) => {
                    proof.min_imask = min_imask;
                    return Ok(*proof);
                }
            }
        }
        Err(Fail::Never)
    }

    /// Whether `cpu`, back at the head, closes a period begun at `self` (the module's docs).
    fn fixed<B: Bus>(
        &self,
        cpu: &Sh2,
        sh: &mut Shadow<'_, B>,
        tags: &[Tag; TAGGED],
        live: u32,
        used: &[(u32, u8)],
        cmps: &[Compare],
    ) -> Verdict {
        let t = if live & b(T) != 0 { 0 } else { sr::T };
        if (cpu.sr ^ self.sr) & !t != 0 {
            return Verdict::NotYet;
        }
        let all = sh.writes;
        let writes = &all[..sh.n_writes];
        let own = |w: &Cell| w.tag.is() && w.tag.addr == w.addr && w.tag.size == w.size;
        // Only a counter's value changes from one period to the next: every other value comes
        // from registers and memory that are the same at the start of each.
        let mut counters = Vec::new();
        for w in writes.iter().filter(|w| own(w)) {
            let step = w.tag.off & size_mask(w.size);
            if step != 0 {
                counters.push(Counter { addr: w.addr, size: w.size, step });
            }
        }
        let counted = |a: u32, s: u8| counters.iter().any(|k| overlaps(k.addr, k.size, a, s));
        for r in bits(live & TAGGED_MASK) {
            let tag = tags[usize::from(r)];
            if reg(cpu, r) != reg(self, r) || (tag.is() && counted(tag.addr, tag.size)) {
                return Verdict::NotYet;
            }
        }
        if used.iter().any(|&(a, s)| counted(a, s)) {
            return Verdict::NotYet;
        }
        let mut inputs: Vec<Cell> = Vec::new();
        for w in writes {
            if own(w) {
                continue;
            }
            if w.tag.is() && counted(w.tag.addr, w.tag.size) {
                // A copy of a counter: what it held before is never read, and the period that
                // the interpreter runs after a skip writes it again.
                if sh.inputs.iter().any(|c| overlaps(c.addr, c.size, w.addr, w.size)) {
                    return Verdict::NotYet;
                }
                continue;
            }
            let was = sh.read_through(w.addr, w.size);
            if w.value != was {
                return Verdict::Unsettled;
            }
            inputs.push(Cell { addr: w.addr, size: w.size, value: was, tag: Tag::NONE });
        }
        let mut code = sh.code.clone();
        code.sort_unstable();
        code.dedup_by_key(|c| c.0);
        if writes.iter().any(|w| code.iter().any(|&(a, _)| overlaps(a, 2, w.addr, w.size))) {
            return Verdict::Never;
        }
        inputs.extend(sh.inputs.iter().filter(|c| !counted(c.addr, c.size)));
        inputs.sort_unstable_by_key(|c| (c.addr, c.size));
        inputs.dedup_by_key(|c| (c.addr, c.size));
        let mut bounds = Vec::new();
        for c in cmps {
            let t = c.tag;
            if !counted(t.addr, t.size) {
                continue;
            }
            let Some(k) = counters.iter().find(|k| k.addr == t.addr && k.size == t.size) else {
                return Verdict::NotYet;
            };
            let (v, w) = (order(c.value, c.signed), order(c.with, c.signed));
            let (lo, hi) = match v.cmp(&w) {
                core::cmp::Ordering::Less => (0, w - 1),
                core::cmp::Ordering::Equal => (w, w),
                core::cmp::Ordering::Greater => (w + 1, u32::MAX),
            };
            bounds.push(Bound { addr: t.addr, off: t.off, signed: c.signed, lo, hi, step: k.step });
        }
        let mut regs = [0u32; TAGGED];
        for (r, v) in regs.iter_mut().enumerate() {
            *v = reg(self, r as u8);
        }
        Verdict::Proof(Box::new(Proof {
            head: self.pc,
            sr: self.sr,
            live,
            regs,
            min_imask: 0,
            cycles: cpu.cycles - self.cycles,
            counters,
            bounds,
            inputs,
            writes: writes.iter().map(|w| (w.addr, w.size)).collect(),
            code,
            misses: 0,
        }))
    }
}

/// Places whose values a proof used to decide something.
struct Used {
    list: [(u32, u8); 128],
    n: usize,
}

impl Default for Used {
    fn default() -> Self {
        Self { list: [(0, 0); 128], n: 0 }
    }
}

impl Used {
    /// Notes `tag`'s place; `false` when the list is full.
    fn note(&mut self, tag: Tag) -> bool {
        if !tag.is() || self.list[..self.n].contains(&(tag.addr, tag.size)) {
            return true;
        }
        if self.n == self.list.len() {
            return false;
        }
        self.list[self.n] = (tag.addr, tag.size);
        self.n += 1;
        true
    }

    fn list(&self) -> &[(u32, u8)] {
        &self.list[..self.n]
    }
}

#[cfg(test)]
mod tests;
