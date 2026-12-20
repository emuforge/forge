//! Decoded blocks: straight-line code from one address, up to an unconditional branch, an `SR`
//! write or [`MAX_OPS`] instructions. Conditional branches inside leave the block when taken.
//!
//! A delay slot is placed before its branch, which then needs no state between the two. Where
//! the slot changes what the branch depends on (`T`, its register, `PR`), the branch's condition
//! or target is latched first.

use crate::{Bus, Sh3, cache::NONE, exec::K};

/// Most instructions in a block.
pub const MAX_OPS: usize = 48;
/// A block ends once its instructions took this many cycles, so that each fits eight bits (an
/// instruction with its uncached fetches takes less than 120).
const MAX_CYCLES: u32 = 130;

/// One decoded instruction: what to do, its registers, the cycles of the block before it, and
/// an immediate, displacement or address.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    /// What to do.
    pub k: K,
    /// `Rn`, or the cycles a taken branch takes.
    pub n: u8,
    /// `Rm`, or a system register.
    pub m: u8,
    /// Cycles from the block's start to this instruction.
    pub cyc: u8,
    /// Immediate, displacement or address.
    pub imm: u32,
}

/// Where a block's instructions are.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    pc: u32,
    /// Index of the first in the arena.
    pub start: u32,
    /// How many.
    pub len: u8,
    /// Cache lines of code from `pc` to the first branch that may leave the block.
    pub lines: u8,
}

const SLOTS: usize = 1 << 15;
/// The arena is emptied when it grows past this.
const ARENA: usize = 1 << 20;

/// All decoded blocks and a direct-mapped table to find them by address.
#[derive(Clone, Debug, Default)]
pub struct Code {
    table: Vec<Block>,
    /// The instructions of every block.
    pub ops: Vec<Op>,
    /// For each of `ops`: the address of the instruction it came from.
    pub pcs: Vec<u32>,
    /// Every instruction stays an operation of its own, for the trace: otherwise `NOP`s are only
    /// counted, and a comparison joins the branch on it.
    pub apart: bool,
}

impl Code {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Forgets every block.
    pub(crate) fn clear(&mut self) {
        self.table.clear();
        self.ops.clear();
        self.pcs.clear();
    }

    /// The block that starts at `pc`.
    #[inline(always)]
    pub(crate) fn find(&self, pc: u32) -> Option<Block> {
        match self.table.get((pc >> 1) as usize & (SLOTS - 1)) {
            Some(b) if b.pc == pc => Some(*b),
            _ => None,
        }
    }

    fn insert(&mut self, b: Block) {
        if self.table.is_empty() {
            self.table = vec![Block { pc: NONE, start: 0, len: 0, lines: 0 }; SLOTS];
        }
        self.table[(b.pc >> 1) as usize & (SLOTS - 1)] = b;
    }
}

/// What an instruction's delay slot may not change before the branch reads it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Needs {
    Nothing,
    T,
    Reg(u8),
    Pr,
}

/// Builds one block.
struct Builder {
    ops: Vec<Op>,
    pcs: Vec<u32>,
    cyc: u32,
    pc: u32,
    /// The register that the instruction before loaded from memory.
    loaded: Option<u8>,
    /// The cycle the multiplier is done.
    product: u32,
    apart: bool,
}

impl Builder {
    fn push(&mut self, k: K, n: u8, m: u8, imm: u32, cycles: u32) {
        self.ops.push(Op { k, n, m, cyc: self.cyc.min(255) as u8, imm });
        self.pcs.push(self.pc);
        self.cyc += cycles;
    }

    /// Adds a conditional branch, joined with the comparison before it where there is a kind for
    /// both.
    fn branch(&mut self, k: K, taken: u8, target: u32) {
        use K::*;
        if !self.apart
            && let Some(last) = self.ops.last_mut()
        {
            let on_true = matches!(k, Bt | Bts);
            let joined = match (last.k, on_true) {
                (Tst, true) => TstBt,
                (Tst, false) => TstBf,
                (TstI, true) => TstIBt,
                (TstI, false) => TstIBf,
                (Dt, false) => DtBf,
                (CmpEq, true) => CmpEqBt,
                (CmpEq, false) => CmpEqBf,
                (CmpGt, true) => CmpGtBt,
                (CmpGt, false) => CmpGtBf,
                (CmpHi, true) => CmpHiBt,
                (CmpHi, false) => CmpHiBf,
                _ => End,
            };
            if joined != End && matches!(k, Bt | Bf | Bts | Bfs) {
                last.k = joined;
                if matches!(joined, TstIBt | TstIBf) {
                    last.n = last.imm as u8;
                }
                last.cyc = self.cyc as u8;
                last.imm = target | u32::from(taken == 3);
                self.cyc += 1;
                return;
            }
        }
        self.push(k, taken, 0, target, 1);
    }

    /// Adds an instruction of the program with what it waits for: a register that the
    /// instruction before it loads comes a cycle later, and the multiplier works on after its
    /// instruction has issued.
    fn instruction(&mut self, k: K, n: u8, m: u8, imm: u32, cycles: u32) {
        self.wait_for(|r| reads_reg(k, n, m, r));
        let mac = matches!(k, K::Stc | K::StcM | K::Ldc | K::LdcM)
            && matches!(m, sys::MACH | sys::MACL)
            || k == K::ClrMac;
        let takes = multiplier(k);
        if mac || takes > 0 {
            self.cyc += self.product.saturating_sub(self.cyc);
        }
        if takes > 0 {
            self.product = self.cyc + takes;
        }
        if k == K::Nop && !self.apart {
            self.cyc += cycles;
        } else {
            self.push(k, n, m, imm, cycles);
        }
        self.loaded = loads_reg(k, n);
    }

    /// Waits a cycle when the instruction before loaded a register that `reads` names.
    fn wait_for(&mut self, reads: impl Fn(u8) -> bool) {
        if self.loaded.take().is_some_and(reads) {
            self.cyc += 1;
        }
    }
}

/// Cycles from a multiplication's issue until its product can be read.
fn multiplier(k: K) -> u32 {
    use K::*;
    match k {
        MulU | MulS => 3,
        MulL | DMulU | DMulS | MacL | MacW => 5,
        _ => 0,
    }
}

/// The general register that `k` loads from memory.
fn loads_reg(k: K, n: u8) -> Option<u8> {
    use K::*;
    match k {
        LdB | LdW | LdL | LdBP | LdWP | LdLP | LdBX | LdWX | LdLX | LdWC | LdLC => Some(n),
        LdBG | LdWG | LdLG => Some(0),
        _ => None,
    }
}

/// Whether instruction `k` with fields `n` and `m` reads general register `r`.
fn reads_reg(k: K, n: u8, m: u8, r: u8) -> bool {
    use K::*;
    match k {
        Mov | Neg | NegC | Not | SwapB | SwapW | ExtSB | ExtSW | ExtUB | ExtUW | LdB | LdW
        | LdL | LdBP | LdWP | LdLP => m == r,
        LdBX | LdWX | LdLX => m == r || r == 0,
        MovI | MovT | ClrT | SetT | ClrS | SetS | ClrMac | Nop | Div0U | LdWC | LdLC | LdBG
        | LdWG | LdLG | Stc => false,
        AndI | OrI | XorI | TstI | CmpEqI | StBG | StWG | StLG | TstB | AndB | OrB | XorB => r == 0,
        StBX | StWX | StLX => n == r || m == r || r == 0,
        AddI | CmpPl | CmpPz | Dt | RotL | RotR | RotCL | RotCR | ShAL | ShAR | ShLL | ShLR
        | ShLLn | ShLRn | Pref | Tas | StcM | Ldc | LdcM | LdcSr | LdcMSr | JmpReg => n == r,
        _ => n == r || m == r,
    }
}

impl Sh3 {
    /// Decodes the block at `PC` and enters it in the table.
    #[cold]
    #[inline(never)]
    pub(crate) fn translate<B: Bus>(&mut self, bus: &mut B, code: &mut Code) -> Block {
        if code.ops.len() > ARENA {
            code.clear();
        }
        let start_pc = self.pc;
        let cached = self.cache.cached(start_pc);
        let per_fetch = if cached { 0 } else { self.cache.uncached(start_pc, 4) };
        let mut b = Builder {
            ops: Vec::new(),
            pcs: Vec::new(),
            cyc: 0,
            pc: start_pc,
            loaded: None,
            product: 0,
            apart: code.apart,
        };
        let mut pc = start_pc;
        let mut end;
        let mut lines = 0u32;
        let mut left = false;
        let mut count = 0;
        loop {
            b.pc = pc;
            if cached && (pc & 15 == 0 || pc == start_pc) {
                if left {
                    b.push(K::Line, 0, 0, pc >> 4, 0);
                } else {
                    lines += 1;
                }
            }
            if !cached && (pc & 3 == 0 || pc == start_pc) {
                b.cyc += per_fetch;
            }
            let op = self.fetch(bus, pc);
            end = pc.wrapping_add(2);
            count += 1;
            match decode(op, pc) {
                Dec::Op(k, n, m, imm, cycles) => {
                    let ends = ends_block(k);
                    b.instruction(k, n, m, imm, cycles);
                    pc = pc.wrapping_add(2);
                    if ends {
                        b.push(K::End, 0, 0, pc, 0);
                        break;
                    }
                }
                Dec::Last(k, imm) => {
                    b.push(k, 0, 0, imm, 0);
                    break;
                }
                Dec::Cond(k, target) => {
                    b.loaded = None;
                    b.branch(k, 3, target);
                    pc = pc.wrapping_add(2);
                    left = true;
                }
                Dec::Delayed { k, n, imm, needs, sets_pr, extra } => {
                    let slot_pc = pc.wrapping_add(2);
                    if !cached && slot_pc & 3 == 0 {
                        b.cyc += per_fetch;
                    }
                    if cached && slot_pc & 15 == 0 {
                        if left {
                            b.push(K::Line, 0, 0, slot_pc >> 4, 0);
                        } else {
                            lines += 1;
                        }
                    }
                    let slot = decode(self.fetch(bus, slot_pc), slot_pc);
                    end = slot_pc.wrapping_add(2);
                    let Dec::Op(sk, sn, sm, simm, scyc) = slot else {
                        b.push(K::SlotIllegal, 0, 0, 0, 0);
                        break;
                    };
                    if matches!(sk, K::Illegal) {
                        b.push(K::SlotIllegal, 0, 0, 0, 0);
                        break;
                    }
                    let clash = match needs {
                        Needs::Nothing => false,
                        Needs::T => writes_t(sk),
                        Needs::Reg(r) => writes_reg(sk, sn, sm, r),
                        Needs::Pr => matches!(sk, K::Ldc | K::LdcM) && sm == sys::PR,
                    };
                    let mut k = k;
                    b.wait_for(|r| reads_reg(k, n, 0, r) && k == K::JmpReg);
                    if clash {
                        match needs {
                            Needs::T => {
                                b.push(K::LatchT, 0, 0, 0, 0);
                                k = if k == K::Bts { K::BtLatched } else { K::BfLatched };
                            }
                            Needs::Reg(r) => {
                                b.push(K::LatchR, r, 0, imm, 0);
                                k = K::JmpLatched;
                            }
                            Needs::Pr => {
                                b.push(K::LatchPr, 0, 0, 0, 0);
                                k = K::JmpLatched;
                            }
                            Needs::Nothing => {}
                        }
                    }
                    if sets_pr {
                        b.push(K::SetPr, 0, 0, pc.wrapping_add(4), 0);
                    }
                    if k == K::Rte {
                        b.push(K::RteSr, 0, 0, 0, 0);
                    }
                    b.pc = slot_pc;
                    b.instruction(sk, sn, sm, simm, scyc);
                    b.pc = pc;
                    if matches!(k, K::Bts | K::Bfs | K::BtLatched | K::BfLatched) {
                        b.branch(k, 2, imm);
                        pc = pc.wrapping_add(4);
                        left = true;
                        count += 1;
                    } else {
                        b.push(k, n, extra as u8, imm, extra);
                        break;
                    }
                }
            }
            if count >= MAX_OPS || b.cyc >= MAX_CYCLES {
                b.pc = pc;
                b.push(K::End, 0, 0, pc, 0);
                break;
            }
        }
        // A write to any of these halfwords throws the code away.
        let first = (start_pc & 0x1FFF_FFFF).wrapping_sub(bus.ram_base());
        let len = bus.ram().len();
        if (first as usize) < len {
            if self.cache.code_lines.is_empty() {
                self.cache.code_lines = vec![0; len / 16];
            }
            for i in (0..end.wrapping_sub(start_pc)).step_by(2) {
                if let Some(c) = self.cache.code_lines.get_mut((first + i) as usize >> 4) {
                    *c |= 1 << ((first + i) >> 1 & 7);
                }
                self.cache.mru_w[(start_pc.wrapping_add(i) >> 4 & 0xFF) as usize] = NONE;
            }
        }
        let block = Block {
            pc: start_pc,
            start: code.ops.len() as u32,
            len: b.ops.len() as u8,
            lines: lines as u8,
        };
        code.ops.extend_from_slice(&b.ops);
        code.pcs.extend_from_slice(&b.pcs);
        code.insert(block);
        block
    }

    fn fetch<B: Bus>(&mut self, bus: &mut B, pc: u32) -> u16 {
        let phys = pc & 0x1FFF_FFFE;
        let off = phys.wrapping_sub(bus.ram_base()) as usize;
        match bus.ram().get(off..off.wrapping_add(2)) {
            Some(b) => u16::from_be_bytes([b[0], b[1]]),
            None => bus.read(phys, 2, self.cycles) as u16,
        }
    }
}

/// Numbers of the system and control registers in [`Op::m`].
pub mod sys {
    /// `SR`.
    pub const SR: u8 = 0;
    /// `GBR`.
    pub const GBR: u8 = 1;
    /// `VBR`.
    pub const VBR: u8 = 2;
    /// `SSR`.
    pub const SSR: u8 = 3;
    /// `SPC`.
    pub const SPC: u8 = 4;
    /// `MACH`.
    pub const MACH: u8 = 5;
    /// `MACL`.
    pub const MACL: u8 = 6;
    /// `PR`.
    pub const PR: u8 = 7;
    /// `R0_BANK`; the other seven follow.
    pub const BANK: u8 = 8;
}

/// A decoded instruction.
enum Dec {
    /// Goes on to the next one: kind, `n`, `m`, immediate, cycles.
    Op(K, u8, u8, u32, u32),
    /// Ends the block by itself.
    Last(K, u32),
    /// A conditional branch without a delay slot.
    Cond(K, u32),
    /// A branch with a delay slot; `extra` is its cycles.
    Delayed { k: K, n: u8, imm: u32, needs: Needs, sets_pr: bool, extra: u32 },
}

fn ends_block(k: K) -> bool {
    matches!(k, K::LdcSr | K::LdcMSr | K::Illegal)
}

fn writes_t(k: K) -> bool {
    use K::*;
    matches!(
        k,
        AddC | AddV
            | SubC
            | SubV
            | NegC
            | Tst
            | TstI
            | CmpEq
            | CmpEqI
            | CmpHs
            | CmpGe
            | CmpHi
            | CmpGt
            | CmpPl
            | CmpPz
            | CmpStr
            | Dt
            | RotL
            | RotR
            | RotCL
            | RotCR
            | ShAL
            | ShAR
            | ShLL
            | ShLR
            | Div0U
            | Div0S
            | Div1
            | ClrT
            | SetT
            | TstB
            | Tas
            | LdcSr
            | LdcMSr
    )
}

/// Whether instruction `k` with fields `n` and `m` may write general register `r`.
fn writes_reg(k: K, n: u8, m: u8, r: u8) -> bool {
    use K::*;
    match k {
        // Only read registers, write memory or system registers.
        StB | StW | StL | StBX | StWX | StLX | StBG | StWG | StLG | Nop | Pref | Tst | TstI
        | CmpEq | CmpEqI | CmpHs | CmpGe | CmpHi | CmpGt | CmpPl | CmpPz | CmpStr | MulL | MulU
        | MulS | DMulU | DMulS | Div0U | Div0S | ClrT | SetT | ClrS | SetS | ClrMac | TstB
        | AndB | OrB | XorB | Tas | Ldc => false,
        LdBP | LdWP | LdLP | MacL | MacW => n == r || m == r,
        LdBG | LdWG | LdLG | AndI | OrI | XorI => r == 0,
        LdcSr | LdcMSr => true,
        _ => n == r,
    }
}

/// Decodes the instruction `op` at `pc`.
#[allow(clippy::too_many_lines)]
fn decode(op: u16, pc: u32) -> Dec {
    use K::*;
    let n = ((op >> 8) & 15) as u8;
    let m = ((op >> 4) & 15) as u8;
    let d4 = u32::from(op & 15);
    let i8s = i32::from(op as i8) as u32;
    let i8u = u32::from(op & 0xFF);
    let d12 = ((i32::from(op) << 20) >> 19) as u32;
    let one = |k: K| Dec::Op(k, n, m, 0, 1);
    let cyc = |k: K, c: u32| Dec::Op(k, n, m, 0, c);
    let illegal = Dec::Op(Illegal, 0, 0, 0, 0);
    let branch8 = pc.wrapping_add(4).wrapping_add(i8s << 1);
    let branch12 = pc.wrapping_add(4).wrapping_add(d12);
    match op >> 12 {
        0x0 => match op & 15 {
            0x2 => {
                let s = match m {
                    0 => sys::SR,
                    1 => sys::GBR,
                    2 => sys::VBR,
                    3 => sys::SSR,
                    4 => sys::SPC,
                    8..=15 => m,
                    _ => return illegal,
                };
                Dec::Op(Stc, n, s, 0, 1)
            }
            0x3 => match m {
                0 => Dec::Delayed {
                    k: JmpReg,
                    n,
                    imm: pc.wrapping_add(4),
                    needs: Needs::Reg(n),
                    sets_pr: true,
                    extra: 2,
                },
                2 => Dec::Delayed {
                    k: JmpReg,
                    n,
                    imm: pc.wrapping_add(4),
                    needs: Needs::Reg(n),
                    sets_pr: false,
                    extra: 2,
                },
                8 => one(Pref),
                _ => illegal,
            },
            0x4 => one(StBX),
            0x5 => one(StWX),
            0x6 => one(StLX),
            0x7 => cyc(MulL, 2),
            0x8 => match (op >> 4) & 0xFF {
                0 => one(ClrT),
                1 => one(SetT),
                2 => one(ClrMac),
                3 => one(Nop), // LDTLB: the TLB is not emulated
                4 => one(ClrS),
                5 => one(SetS),
                _ => illegal,
            },
            0x9 => match (op >> 4) & 0xFF {
                0 => one(Nop),
                1 => one(Div0U),
                _ if m == 2 => one(MovT),
                _ => illegal,
            },
            0xA => match m {
                0 => Dec::Op(Stc, n, sys::MACH, 0, 1),
                1 => Dec::Op(Stc, n, sys::MACL, 0, 1),
                2 => Dec::Op(Stc, n, sys::PR, 0, 1),
                _ => illegal,
            },
            0xB => match (op >> 4) & 0xFF {
                0 => Dec::Delayed {
                    k: Rts,
                    n: 0,
                    imm: 0,
                    needs: Needs::Pr,
                    sets_pr: false,
                    extra: 2,
                },
                1 => Dec::Last(Sleep, pc.wrapping_add(2)),
                2 => Dec::Delayed {
                    k: Rte,
                    n: 0,
                    imm: 0,
                    needs: Needs::Nothing,
                    sets_pr: false,
                    extra: 4,
                },
                _ => illegal,
            },
            0xC => one(LdBX),
            0xD => one(LdWX),
            0xE => one(LdLX),
            0xF => cyc(MacL, 2),
            _ => illegal,
        },
        0x1 => Dec::Op(StL, n, m, d4 << 2, 1),
        0x2 => match op & 15 {
            0x0 => one(StB),
            0x1 => one(StW),
            0x2 => one(StL),
            0x4 => one(StBD),
            0x5 => one(StWD),
            0x6 => one(StLD),
            0x7 => one(Div0S),
            0x8 => one(Tst),
            0x9 => one(And),
            0xA => one(Xor),
            0xB => one(Or),
            0xC => one(CmpStr),
            0xD => one(Xtrct),
            0xE => one(MulU),
            0xF => one(MulS),
            _ => illegal,
        },
        0x3 => match op & 15 {
            0x0 => one(CmpEq),
            0x2 => one(CmpHs),
            0x3 => one(CmpGe),
            0x4 => one(Div1),
            0x5 => cyc(DMulU, 2),
            0x6 => one(CmpHi),
            0x7 => one(CmpGt),
            0x8 => one(Sub),
            0xA => one(SubC),
            0xB => one(SubV),
            0xC => one(Add),
            0xD => cyc(DMulS, 2),
            0xE => one(AddC),
            0xF => one(AddV),
            _ => illegal,
        },
        0x4 => decode_4(op, n, m),
        0x5 => Dec::Op(LdL, n, m, d4 << 2, 1),
        0x6 => match op & 15 {
            0x0 => one(LdB),
            0x1 => one(LdW),
            0x2 => one(LdL),
            0x3 => one(Mov),
            0x4 => one(LdBP),
            0x5 => one(LdWP),
            0x6 => one(LdLP),
            0x7 => one(Not),
            0x8 => one(SwapB),
            0x9 => one(SwapW),
            0xA => one(NegC),
            0xB => one(Neg),
            0xC => one(ExtUB),
            0xD => one(ExtUW),
            0xE => one(ExtSB),
            _ => one(ExtSW),
        },
        0x7 => Dec::Op(AddI, n, 0, i8s, 1),
        0x8 => match n {
            0x0 => Dec::Op(StB, m, 0, d4, 1),
            0x1 => Dec::Op(StW, m, 0, d4 << 1, 1),
            0x4 => Dec::Op(LdB, 0, m, d4, 1),
            0x5 => Dec::Op(LdW, 0, m, d4 << 1, 1),
            0x8 => Dec::Op(CmpEqI, 0, 0, i8s, 1),
            0x9 => Dec::Cond(Bt, branch8),
            0xB => Dec::Cond(Bf, branch8),
            0xD => Dec::Delayed {
                k: Bts,
                n: 0,
                imm: branch8,
                needs: Needs::T,
                sets_pr: false,
                extra: 1,
            },
            0xF => Dec::Delayed {
                k: Bfs,
                n: 0,
                imm: branch8,
                needs: Needs::T,
                sets_pr: false,
                extra: 1,
            },
            _ => illegal,
        },
        0x9 => Dec::Op(LdWC, n, 0, pc.wrapping_add(4).wrapping_add(i8u << 1), 1),
        0xA | 0xB => Dec::Delayed {
            k: Jmp,
            n: 0,
            imm: branch12,
            needs: Needs::Nothing,
            sets_pr: op >> 12 == 0xB,
            extra: 2,
        },
        0xC => match n {
            0x0 => Dec::Op(StBG, 0, 0, i8u, 1),
            0x1 => Dec::Op(StWG, 0, 0, i8u << 1, 1),
            0x2 => Dec::Op(StLG, 0, 0, i8u << 2, 1),
            0x3 => Dec::Last(Trapa, i8u << 2),
            0x4 => Dec::Op(LdBG, 0, 0, i8u, 1),
            0x5 => Dec::Op(LdWG, 0, 0, i8u << 1, 1),
            0x6 => Dec::Op(LdLG, 0, 0, i8u << 2, 1),
            0x7 => Dec::Op(MovI, 0, 0, (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2), 1),
            0x8 => Dec::Op(TstI, 0, 0, i8u, 1),
            0x9 => Dec::Op(AndI, 0, 0, i8u, 1),
            0xA => Dec::Op(XorI, 0, 0, i8u, 1),
            0xB => Dec::Op(OrI, 0, 0, i8u, 1),
            0xC => Dec::Op(TstB, 0, 0, i8u, 3),
            0xD => Dec::Op(AndB, 0, 0, i8u, 3),
            0xE => Dec::Op(XorB, 0, 0, i8u, 3),
            _ => Dec::Op(OrB, 0, 0, i8u, 3),
        },
        0xD => Dec::Op(LdLC, n, 0, (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2), 1),
        0xE => Dec::Op(MovI, n, 0, i8s, 1),
        _ => illegal,
    }
}

/// The `0100nnnnxxxxxxxx` group.
fn decode_4(op: u16, n: u8, m: u8) -> Dec {
    use K::*;
    let illegal = Dec::Op(Illegal, 0, 0, 0, 0);
    let one = |k: K| Dec::Op(k, n, m, 0, 1);
    let jump =
        |sets_pr| Dec::Delayed { k: JmpReg, n, imm: 0, needs: Needs::Reg(n), sets_pr, extra: 2 };
    match op & 15 {
        0xC => return one(ShAD),
        0xD => return one(ShLD),
        0xF => return one(MacW),
        // LDC Rm,ctl / LDC.L @Rm+,ctl / STC.L ctl,@-Rn
        0xE | 0x7 | 0x3 => {
            let s = match m {
                0 => sys::SR,
                1 => sys::GBR,
                2 => sys::VBR,
                3 => sys::SSR,
                4 => sys::SPC,
                8..=15 => m,
                _ => return illegal,
            };
            return match (op & 15, s) {
                (0xE, sys::SR) => Dec::Op(LdcSr, n, s, 0, 5),
                (0xE, _) => Dec::Op(Ldc, n, s, 0, 1),
                (0x7, sys::SR) => Dec::Op(LdcMSr, n, s, 0, 7),
                (0x7, _) => Dec::Op(LdcM, n, s, 0, 1),
                (_, sys::BANK..) => Dec::Op(StcM, n, s, 0, 2),
                _ => Dec::Op(StcM, n, s, 0, 1),
            };
        }
        _ => {}
    }
    match op & 0xFF {
        0x00 => one(ShLL),
        0x01 => one(ShLR),
        0x04 => one(RotL),
        0x05 => one(RotR),
        0x08 => Dec::Op(ShLLn, n, 0, 2, 1),
        0x09 => Dec::Op(ShLRn, n, 0, 2, 1),
        0x10 => one(Dt),
        0x11 => one(CmpPz),
        0x15 => one(CmpPl),
        0x18 => Dec::Op(ShLLn, n, 0, 8, 1),
        0x19 => Dec::Op(ShLRn, n, 0, 8, 1),
        0x1B => Dec::Op(Tas, n, 0, 0, 4),
        0x20 => one(ShAL),
        0x21 => one(ShAR),
        0x24 => one(RotCL),
        0x25 => one(RotCR),
        0x28 => Dec::Op(ShLLn, n, 0, 16, 1),
        0x29 => Dec::Op(ShLRn, n, 0, 16, 1),
        0x02 => Dec::Op(StcM, n, sys::MACH, 0, 1),
        0x12 => Dec::Op(StcM, n, sys::MACL, 0, 1),
        0x22 => Dec::Op(StcM, n, sys::PR, 0, 1),
        0x06 => Dec::Op(LdcM, n, sys::MACH, 0, 1),
        0x16 => Dec::Op(LdcM, n, sys::MACL, 0, 1),
        0x26 => Dec::Op(LdcM, n, sys::PR, 0, 1),
        0x0A => Dec::Op(Ldc, n, sys::MACH, 0, 1),
        0x1A => Dec::Op(Ldc, n, sys::MACL, 0, 1),
        0x2A => Dec::Op(Ldc, n, sys::PR, 0, 1),
        0x0B => jump(true),
        0x2B => jump(false),
        _ => illegal,
    }
}
