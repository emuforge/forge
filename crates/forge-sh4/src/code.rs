//! Decoded SH-4 straight-line code blocks.
//!
//! Direct-mapped table keyed by `(pc, mode, asid)` where `mode` packs
//! `(FPSCR.PR, FPSCR.SZ, SR.FD, SR.MD)`. Blocks end on unconditional branches,
//! `SR` or `FPSCR` writes, `FSCHG`, `LDTLB`, `TRAPA`, `SLEEP`, illegal/FPU-
//! disabled traps, MMU page boundaries (when `MMUCR.AT == 1`), or [`MAX_OPS`].
//!
//! Delay slots are hoisted before their branch instruction using target/flag
//! latches (`LatchT`, `LatchR`, `LatchPr`, `LatchSpc`) when the slot writes
//! something the branch depends on. Setting `Code::apart = true` keeps every
//! instruction separate without NOP elision or comparison-branch fusion for
//! single-step testing and tracing.

use crate::{Bus, Sh4, exec::K, fpscr, sr};

/// Maximum instructions decoded into a single block.
pub const MAX_OPS: usize = 48;
/// Direct-mapped block table size (32K entries).
const SLOTS: usize = 1 << 15;
/// Arena cap before resetting the block cache.
const ARENA: usize = 1 << 20;
/// Sentinel PC value for an empty block slot.
const NONE_PC: u32 = u32::MAX;

/// System and control register identifiers stored in [`Op::m`].
pub mod sys {
    /// `SR` (control, privileged).
    pub const SR: u8 = 0;
    /// `GBR` (control, user).
    pub const GBR: u8 = 1;
    /// `VBR` (control, privileged).
    pub const VBR: u8 = 2;
    /// `SSR` (control, privileged).
    pub const SSR: u8 = 3;
    /// `SPC` (control, privileged).
    pub const SPC: u8 = 4;
    /// `SGR` (control, privileged, `STC` only).
    pub const SGR: u8 = 5;
    /// `DBR` (control, privileged).
    pub const DBR: u8 = 6;
    /// `MACH` (system).
    pub const MACH: u8 = 7;
    /// `MACL` (system).
    pub const MACL: u8 = 8;
    /// `PR` (system).
    pub const PR: u8 = 9;
    /// `FPUL` (system, FPU).
    pub const FPUL: u8 = 10;
    /// `FPSCR` (system, FPU).
    pub const FPSCR: u8 = 11;
    /// `R0_BANK..R7_BANK` (`16..=23`, control, privileged).
    pub const BANK: u8 = 16;
}

/// One decoded SH-4 operation.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    /// Operation kind.
    pub k: K,
    /// `Rn`, or branch taken cycle cost.
    pub n: u8,
    /// `Rm`, or system/control register code from [`sys`].
    pub m: u8,
    /// Cycles elapsed from the start of the block before this op.
    pub cyc: u8,
    /// Immediate, displacement, branch target, or constant address.
    pub imm: u32,
}

/// Block flag: block contains a `DT` counter decrement and branches back to its own `pc`
/// (guaranteed non-idle work loop eligible for inline re-entry inside `Sh4::exec`).
pub(crate) const BLOCK_SELF_WORK_LOOP: u8 = 1 << 0;

/// Metadata for a cached decoded block.
#[derive(Clone, Copy, Debug)]
pub struct Block {
    pub(crate) pc: u32,
    mode: u8,
    asid: u8,
    /// Starting index in [`Code::ops`].
    pub start: u32,
    /// Number of operations in the block.
    pub len: u8,
    /// Derived block execution hints (e.g. [`BLOCK_SELF_WORK_LOOP`]).
    pub(crate) flags: u8,
}

/// Direct-mapped decoded block cache and flat operation arena.
#[derive(Clone, Debug, Default)]
pub struct Code {
    table: Vec<Block>,
    /// Flat arena of decoded operations.
    pub ops: Vec<Op>,
    /// Virtual PC corresponding to each entry in `ops`.
    pub pcs: Vec<u32>,
    /// Fault-restart PC for each entry in `ops` (differs from `pcs[i]` for
    /// hoisted delay-slot instructions, where an exception saves the branch PC).
    pub fault_pcs: Vec<u32>,
    /// When true, keeps every instruction distinct (no NOP elision or fusion).
    pub apart: bool,
}

impl Code {
    /// Creates an empty block cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Discards all cached decoded blocks while retaining allocated table and arena buffers.
    pub fn clear(&mut self) {
        if !self.table.is_empty() {
            self.table.fill(Block { pc: NONE_PC, mode: 0, asid: 0, start: 0, len: 0, flags: 0 });
        }
        self.ops.clear();
        self.pcs.clear();
        self.fault_pcs.clear();
    }

    /// Computes the table index for `(pc, mode)`.
    #[inline(always)]
    const fn slot_index(pc: u32, mode: u8) -> usize {
        (((pc >> 1) ^ ((mode as u32) << 13)) as usize) & (SLOTS - 1)
    }

    /// Looks up a cached block for `(pc, mode, asid)`.
    #[inline(always)]
    pub(crate) fn find(&self, pc: u32, mode: u8, asid: u8) -> Option<Block> {
        let idx = Self::slot_index(pc, mode);
        match self.table.get(idx) {
            Some(&b) if b.pc == pc && b.mode == mode && b.asid == asid => Some(b),
            _ => None,
        }
    }

    fn insert(&mut self, b: Block) {
        if self.table.is_empty() {
            self.table =
                vec![Block { pc: NONE_PC, mode: 0, asid: 0, start: 0, len: 0, flags: 0 }; SLOTS];
        }
        self.table[Self::slot_index(b.pc, b.mode)] = b;
    }
}

/// Packs `(FPSCR.PR, FPSCR.SZ, SR.FD, SR.MD)` into a 4-bit block key.
#[inline(always)]
pub(crate) const fn block_mode(sr_val: u32, fpscr_val: u32) -> u8 {
    let pr = ((fpscr_val & fpscr::PR) != 0) as u8;
    let sz = (((fpscr_val & fpscr::SZ) != 0) as u8) << 1;
    let fd = (((sr_val & sr::FD) != 0) as u8) << 2;
    let md = (((sr_val & sr::MD) != 0) as u8) << 3;
    pr | sz | fd | md
}

/// What a delayed branch depends on that its delay slot must not clobber.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Needs {
    Nothing,
    T,
    Reg(u8),
    Pr,
    Spc,
}

/// Single-instruction decode classification.
pub(crate) enum Dec {
    /// Normal instruction that falls through to `pc + 2`.
    Op(K, u8, u8, u32, u32),
    /// Block-terminating non-delayed instruction (`SLEEP`, `TRAPA`, `Illegal`, `FpuDisabled`).
    Last(K, u32),
    /// Conditional branch without a delay slot (`BT`, `BF`).
    Cond(K, u32),
    /// Branch with a delay slot (`BRA`, `BSR`, `BRAF`, `BSRF`, `JMP`, `JSR`, `RTS`, `RTE`, `BT/S`, `BF/S`).
    Delayed { k: K, n: u8, imm: u32, needs: Needs, sets_pr: bool, extra: u32 },
}

struct Builder {
    ops: Vec<Op>,
    pcs: Vec<u32>,
    fault_pcs: Vec<u32>,
    cyc: u32,
    pc: u32,
    fault_pc: u32,
    apart: bool,
}

impl Builder {
    fn push(&mut self, k: K, n: u8, m: u8, imm: u32, cycles: u32) {
        self.ops.push(Op { k, n, m, cyc: self.cyc.min(255) as u8, imm });
        self.pcs.push(self.pc);
        self.fault_pcs.push(self.fault_pc);
        self.cyc += cycles;
    }

    fn branch(&mut self, k: K, taken: u8, target: u32) {
        use K::*;
        if !self.apart
            && let Some(last) = self.ops.last_mut()
            && matches!(k, Bt | Bf | Bts | Bfs)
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
                (CmpEqI, true) => CmpEqIBt,
                (CmpEqI, false) => CmpEqIBf,
                (CmpGt, true) => CmpGtBt,
                (CmpGt, false) => CmpGtBf,
                (CmpGe, true) => CmpGeBt,
                (CmpGe, false) => CmpGeBf,
                (CmpHi, true) => CmpHiBt,
                (CmpHi, false) => CmpHiBf,
                (CmpHs, true) => CmpHsBt,
                (CmpHs, false) => CmpHsBf,
                (CmpPz, true) => CmpPzBt,
                (CmpPz, false) => CmpPzBf,
                (CmpPl, true) => CmpPlBt,
                (CmpPl, false) => CmpPlBf,
                (FCmpEqS, true) => FCmpEqSBt,
                (FCmpEqS, false) => FCmpEqSBf,
                (FCmpGtS, true) => FCmpGtSBt,
                (FCmpGtS, false) => FCmpGtSBf,
                _ => End,
            };
            if joined != End {
                last.k = joined;
                if matches!(joined, TstIBt | TstIBf | CmpEqIBt | CmpEqIBf) {
                    last.n = last.imm as u8;
                }
                last.cyc = self.cyc.min(255) as u8;
                // Bit 0 encodes whether the branch had no delay slot (3 cycles) vs delayed (2 cycles).
                last.imm = target | u32::from(taken == 3);
                self.cyc += 1;
                return;
            }
        }
        self.push(k, taken, 0, target, 1);
    }

    fn instruction(&mut self, k: K, n: u8, m: u8, imm: u32, cycles: u32) {
        if k == K::Nop && !self.apart {
            self.cyc += cycles;
        } else {
            self.push(k, n, m, imm, cycles);
        }
    }
}

impl Sh4 {
    /// Decodes a straight-line block starting at `self.pc` and inserts it into `code`.
    ///
    /// Returns `None` if fetching the very first instruction raised an MMU/address
    /// exception (which has already been delivered to `self`).
    #[cold]
    #[inline(never)]
    pub(crate) fn translate<B: Bus>(&mut self, bus: &mut B, code: &mut Code) -> Option<Block> {
        if code.ops.len() > ARENA {
            code.clear();
        }
        let start_pc = self.pc;
        let mode = block_mode(self.sr, self.fpscr);
        let mmu_on = self.mmu.enabled();
        let asid = if mmu_on { self.mmu.asid() } else { 0 };
        let translated_region =
            mmu_on && (start_pc < 0x8000_0000 || (0xC000_0000..0xE000_0000).contains(&start_pc));
        let start_page = start_pc & !0x3FF;

        let mut b = Builder {
            ops: Vec::new(),
            pcs: Vec::new(),
            fault_pcs: Vec::new(),
            cyc: 0,
            pc: start_pc,
            fault_pc: start_pc,
            apart: code.apart,
        };
        let mut pc = start_pc;
        let mut count = 0usize;
        let mut phys_fetched: Vec<u32> = Vec::new();

        loop {
            if translated_region && (pc & !0x3FF) != start_page {
                b.pc = pc;
                b.fault_pc = pc;
                b.push(K::End, 0, 0, pc, 0);
                break;
            }
            let Some((op_word, phys)) = self.fetch_code(bus, pc, pc, count == 0) else {
                if count == 0 {
                    // Exception already delivered for start_pc.
                    return None;
                }
                // Stop block before faulting fetch; next block will fetch `pc` and fault cleanly.
                b.pc = pc;
                b.fault_pc = pc;
                b.push(K::End, 0, 0, pc, 0);
                break;
            };
            phys_fetched.push(phys);
            b.pc = pc;
            b.fault_pc = pc;
            count += 1;

            match decode(op_word, pc, mode) {
                Dec::Op(k, n, m, imm, cycles) => {
                    let ends = ends_block(k);
                    b.instruction(k, n, m, imm, cycles);
                    pc = pc.wrapping_add(2);
                    if ends {
                        b.pc = pc;
                        b.fault_pc = pc;
                        b.push(K::End, 0, 0, pc, 0);
                        break;
                    }
                }
                Dec::Last(k, imm) => {
                    b.push(k, 0, 0, imm, 0);
                    break;
                }
                Dec::Cond(k, target) => {
                    b.branch(k, 3, target);
                    pc = pc.wrapping_add(2);
                }
                Dec::Delayed { k, n, imm, needs, sets_pr, extra } => {
                    let slot_pc = pc.wrapping_add(2);
                    if translated_region && (slot_pc & !0x3FF) != start_page {
                        // Cross-page delay slot: end before branch if we already
                        // have ops, or execute via single-step fallback.
                        if count > 1 {
                            b.push(K::End, 0, 0, pc, 0);
                            break;
                        }
                        b.push(K::StepFallback, 0, 0, pc, 0);
                        break;
                    }
                    let Some((slot_word, slot_phys)) =
                        self.fetch_code(bus, slot_pc, pc, count == 1)
                    else {
                        if count == 1 {
                            return None;
                        }
                        b.push(K::End, 0, 0, pc, 0);
                        break;
                    };
                    phys_fetched.push(slot_phys);
                    // For RTE, SSR may change SR.MD / SR.FD before the delay slot.
                    // In practice RTE delay slots are simple register/NOP ops, so
                    // decode with privileged/FPU-enabled mode unless it's illegal.
                    let slot_mode = if k == K::Rte { (mode & 0b0011) | 0b1000 } else { mode };
                    let slot_dec = decode(slot_word, slot_pc, slot_mode);
                    let Dec::Op(sk, sn, sm, simm, scyc) = slot_dec else {
                        match slot_dec {
                            Dec::Last(K::FpuDisabled, _) => {
                                b.push(K::SlotFpuDisabled, 0, 0, 0, 0);
                            }
                            _ => {
                                b.push(K::SlotIllegal, 0, 0, 0, 0);
                            }
                        }
                        break;
                    };
                    if is_slot_illegal(sk) {
                        b.push(K::SlotIllegal, 0, 0, 0, 0);
                        break;
                    }
                    let clash = match needs {
                        Needs::Nothing => false,
                        Needs::T => writes_t(sk),
                        Needs::Reg(r) => writes_reg(sk, sn, sm, r),
                        Needs::Pr => matches!(sk, K::Ldc | K::LdcM) && sm == sys::PR,
                        Needs::Spc => matches!(sk, K::Ldc | K::LdcM) && sm == sys::SPC,
                    };
                    let mut bk = k;
                    if clash {
                        match needs {
                            Needs::T => {
                                b.push(K::LatchT, 0, 0, 0, 0);
                                bk = if bk == K::Bts { K::BtLatched } else { K::BfLatched };
                            }
                            Needs::Reg(r) => {
                                b.push(K::LatchR, r, 0, imm, 0);
                                bk = K::JmpLatched;
                            }
                            Needs::Pr => {
                                b.push(K::LatchPr, 0, 0, 0, 0);
                                bk = K::JmpLatched;
                            }
                            Needs::Spc => {
                                b.push(K::LatchSpc, 0, 0, 0, 0);
                                bk = K::JmpLatched;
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
                    b.fault_pc = pc; // Any fault in delay slot reports branch PC!
                    b.instruction(sk, sn, sm, simm, scyc);
                    b.pc = pc;
                    b.fault_pc = pc;
                    if matches!(bk, K::Bts | K::Bfs | K::BtLatched | K::BfLatched) {
                        if sk == K::Nop && !b.apart {
                            b.branch(bk, 2, imm);
                        } else {
                            b.push(bk, 2, 0, imm, 1);
                        }
                        pc = pc.wrapping_add(4);
                        count += 1;
                        if ends_block(sk) {
                            b.pc = pc;
                            b.fault_pc = pc;
                            b.push(K::End, 0, 0, pc, 0);
                            break;
                        }
                    } else {
                        b.push(bk, n, extra as u8, imm, extra);
                        break;
                    }
                }
            }
            if count >= MAX_OPS || b.cyc >= 200 {
                b.pc = pc;
                b.fault_pc = pc;
                b.push(K::End, 0, 0, pc, 0);
                break;
            }
        }

        // Register all fetched RAM halfwords in the L1 4 KiB page filter and 32B line SMC map.
        let ram_base = bus.ram_base();
        let ram_len = bus.ram().len();
        let ram_area = bus.ram_area_size();
        if ram_len > 0 {
            if self.cache.code_pages.len() < ram_len / 4096 {
                self.cache.code_pages.resize(ram_len / 4096, 0);
            }
            if self.cache.code_lines.len() < ram_len / 32 {
                self.cache.code_lines.resize(ram_len / 32, 0);
            }
            let mask = if ram_len.is_power_of_two() { ram_len - 1 } else { usize::MAX };
            for &phys in &phys_fetched {
                let raw_off = phys.wrapping_sub(ram_base);
                if raw_off < ram_area {
                    let off = (raw_off as usize) & mask;
                    if off < ram_len {
                        self.cache.code_pages[off >> 12] = 1;
                        self.cache.code_lines[off >> 5] |= 1 << ((off >> 1) & 15);
                    }
                }
            }
        }

        let mut flags = 0u8;
        if !b.apart && !bus.pc_may_hook(start_pc) {
            let has_work = b.ops.iter().any(|o| {
                matches!(
                    o.k,
                    K::Dt
                        | K::DtBf
                        | K::LdBP
                        | K::LdWP
                        | K::LdLP
                        | K::FMovLoadPost32
                        | K::FMovLoadPost64
                        | K::MacL
                        | K::MacW
                        | K::StBD
                        | K::StWD
                        | K::StLD
                        | K::FMovStorePre32
                        | K::FMovStorePre64
                        | K::FTrv
                )
            });
            let jumps_self = b.ops.iter().any(|o| {
                matches!(
                    o.k,
                    K::Bt
                        | K::Bf
                        | K::Bts
                        | K::Bfs
                        | K::BtLatched
                        | K::BfLatched
                        | K::DtBf
                        | K::TstBt
                        | K::TstBf
                        | K::TstIBt
                        | K::TstIBf
                        | K::CmpEqBt
                        | K::CmpEqBf
                        | K::CmpEqIBt
                        | K::CmpEqIBf
                        | K::CmpGtBt
                        | K::CmpGtBf
                        | K::CmpGeBt
                        | K::CmpGeBf
                        | K::CmpHiBt
                        | K::CmpHiBf
                        | K::CmpHsBt
                        | K::CmpHsBf
                        | K::CmpPzBt
                        | K::CmpPzBf
                        | K::CmpPlBt
                        | K::CmpPlBf
                        | K::FCmpEqSBt
                        | K::FCmpEqSBf
                        | K::FCmpGtSBt
                        | K::FCmpGtSBf
                        | K::Jmp
                ) && (o.imm & !1) == start_pc
            });
            if has_work && jumps_self {
                flags |= BLOCK_SELF_WORK_LOOP;
            }
        }

        let block = Block {
            pc: start_pc,
            mode,
            asid,
            start: code.ops.len() as u32,
            len: b.ops.len() as u8,
            flags,
        };
        code.ops.extend_from_slice(&b.ops);
        code.pcs.extend_from_slice(&b.pcs);
        code.fault_pcs.extend_from_slice(&b.fault_pcs);
        code.insert(block);
        Some(block)
    }

    /// Fetches a 16-bit instruction at virtual `pc`, translating through ITLB
    /// when `MMUCR.AT == 1`. Returns `(opcode, phys_addr)`, or `None` on fault.
    ///
    /// When `deliver_fault` is `true`, delivers the exception saving `fault_pc`
    /// in `SPC` (for delay-slot fetches, `fault_pc` is the preceding branch PC
    /// per Hitachi SH7750 Hardware Manual section 5.4).
    pub(crate) fn fetch_code<B: Bus>(
        &mut self,
        bus: &mut B,
        pc: u32,
        fault_pc: u32,
        deliver_fault: bool,
    ) -> Option<(u16, u32)> {
        #[cfg(test)]
        if self.flat_mem {
            return Some((bus.read_u16(pc, self.cycles), pc));
        }
        if (pc & 1) != 0 {
            if deliver_fault {
                self.mmu.tea = pc;
                self.raise_exception(crate::exc::ADDR_ERR_READ, 0x100, fault_pc);
            }
            return None;
        }
        let phys = if self.mmu.enabled() {
            let priv_mode = (self.sr & sr::MD) != 0 || self.rte_delay_slot;
            if priv_mode && (pc & 0xC000_0000) == 0x8000_0000 {
                pc & 0x1FFF_FFFF
            } else if deliver_fault {
                match self.mmu.translate_fetch(pc, priv_mode) {
                    Ok(p) => p,
                    Err(fault) => {
                        self.raise_exception(fault.expevt, fault.vector, fault_pc);
                        return None;
                    }
                }
            } else {
                self.mmu.probe_fetch(pc, priv_mode)?
            }
        } else {
            pc & 0x1FFF_FFFF
        };
        let raw_off = phys.wrapping_sub(bus.ram_base());
        let ram = bus.ram();
        let word = if raw_off < bus.ram_area_size() && !ram.is_empty() {
            let off = if ram.len().is_power_of_two() {
                (raw_off as usize) & (ram.len() - 1)
            } else {
                raw_off as usize
            };
            match ram.get(off..off.wrapping_add(2)) {
                Some(b) => u16::from_le_bytes([b[0], b[1]]),
                None => bus.read_u16(phys, self.cycles),
            }
        } else {
            bus.read_u16(phys, self.cycles)
        };
        Some((word, phys))
    }
}

/// Whether instruction `k` ends a decoded block immediately after executing.
pub(crate) fn ends_block(k: K) -> bool {
    matches!(
        k,
        K::LdcSr
            | K::LdcMSr
            | K::LdsFpscr
            | K::LdsMFpscr
            | K::FSchg
            | K::Ldtlb
            | K::Illegal
            | K::FpuDisabled
    )
}

/// Whether instruction `k` is prohibited in a branch delay slot.
pub(crate) fn is_slot_illegal(k: K) -> bool {
    matches!(k, K::Illegal | K::LdWC | K::LdLC | K::MovA)
}

/// Whether instruction `k` writes `SR.T`.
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
            | FCmpEqS
            | FCmpEqD
            | FCmpGtS
            | FCmpGtD
    )
}

/// Whether instruction `k` with fields `(n, m)` may modify general register `r`.
fn writes_reg(k: K, n: u8, m: u8, r: u8) -> bool {
    use K::*;
    match k {
        StB | StW | StL | StBX | StWX | StLX | StBG | StWG | StLG | MovCa | Nop | Pref
        | CacheOp | Ldtlb | Tst | TstI | CmpEq | CmpEqI | CmpHs | CmpGe | CmpHi | CmpGt | CmpPl
        | CmpPz | CmpStr | MulL | MulU | MulS | DMulU | DMulS | Div0U | Div0S | ClrT | SetT
        | ClrS | SetS | ClrMac | TstB | AndB | OrB | XorB | Tas | Ldc | LdsFpscr | FAddS
        | FAddD | FSubS | FSubD | FMulS | FMulD | FDivS | FDivD | FCmpEqS | FCmpEqD | FCmpGtS
        | FCmpGtD | FMac | FNeg | FAbs | FSqrtS | FSqrtD | FSrra | FLdi0 | FLdi1 | FSts | FLds
        | FloatS | FloatD | FTrcS | FTrcD | FCnvSd | FCnvDs | FIpr | FTrv | FSca | FSchg
        | FRchg | FMovReg32 | FMovReg64 | FMovLoad32 | FMovLoad64 | FMovLoadIdx32
        | FMovLoadIdx64 | FMovStore32 | FMovStore64 | FMovStoreIdx32 | FMovStoreIdx64 => false,
        LdBP | LdWP | LdLP | MacL | MacW => n == r || m == r,
        FMovLoadPost32 | FMovLoadPost64 => m == r,
        FMovStorePre32 | FMovStorePre64 | StBD | StWD | StLD | StcM | LdcM | LdsMFpscr => n == r,
        LdBG | LdWG | LdLG | AndI | OrI | XorI | MovA => r == 0,
        LdcSr | LdcMSr => true, // Bank swap can change R0..R7!
        _ => n == r,
    }
}

/// Decodes a 16-bit SH-4 instruction `op` at virtual `pc` under packed `mode`
/// (`bit 0 = PR`, `bit 1 = SZ`, `bit 2 = FD`, `bit 3 = MD`).
#[allow(clippy::too_many_lines)]
pub(crate) fn decode(op: u16, pc: u32, mode: u8) -> Dec {
    use K::*;
    let n = ((op >> 8) & 15) as u8;
    let m = ((op >> 4) & 15) as u8;
    let d4 = u32::from(op & 15);
    let i8s = i32::from(op as i8) as u32;
    let i8u = u32::from(op & 0xFF);
    let d12 = ((i32::from(op) << 20) >> 19) as u32;
    let pr = (mode & 1) != 0;
    let sz = (mode & 2) != 0;
    let fd = (mode & 4) != 0;
    let priv_mode = (mode & 8) != 0;

    let one = |k: K| Dec::Op(k, n, m, 0, 1);
    let cyc = |k: K, c: u32| Dec::Op(k, n, m, 0, c);
    let illegal = Dec::Last(Illegal, 0);
    let branch8 = pc.wrapping_add(4).wrapping_add(i8s << 1);
    let branch12 = pc.wrapping_add(4).wrapping_add(d12);

    match op >> 12 {
        0x0 => match op & 15 {
            // On Hitachi SH7091 (Dreamcast) silicon, opcode 0x0000 executes as a
            // 1-cycle no-op in both normal and delay-slot execution rather than
            // trapping (relied upon by Metrowerks CodeWarrior `__ptmf_scall`
            // `jmp @r3; .word 0x0000` stubs in retail Dreamcast titles).
            0x0 if op == 0x0000 => one(Nop),
            0x2 => {
                let s = match m {
                    0 => sys::SR,
                    1 => sys::GBR,
                    2 => sys::VBR,
                    3 => sys::SSR,
                    4 => sys::SPC,
                    8..=15 => sys::BANK + (m & 7),
                    _ => return illegal,
                };
                if s != sys::GBR && !priv_mode {
                    return illegal;
                }
                Dec::Op(Stc, n, s, 0, 1)
            }
            0x3 => match m {
                0x0 => Dec::Delayed {
                    k: JmpReg,
                    n,
                    imm: pc.wrapping_add(4),
                    needs: Needs::Reg(n),
                    sets_pr: true,
                    extra: 2,
                },
                0x2 => Dec::Delayed {
                    k: JmpReg,
                    n,
                    imm: pc.wrapping_add(4),
                    needs: Needs::Reg(n),
                    sets_pr: false,
                    extra: 2,
                },
                0x8 => one(Pref),
                0x9..=0xB => one(CacheOp), // OCBI / OCBP / OCBWB
                0xC => one(MovCa),         // MOVCA.L R0, @Rn
                _ => illegal,
            },
            0x4 => one(StBX),
            0x5 => one(StWX),
            0x6 => one(StLX),
            0x7 => cyc(MulL, 2),
            0x8 => match (op >> 4) & 0xFF {
                0x00 => one(ClrT),
                0x01 => one(SetT),
                0x02 => one(ClrMac),
                0x03 => {
                    if !priv_mode {
                        return illegal;
                    }
                    one(Ldtlb)
                }
                0x04 => one(ClrS),
                0x05 => one(SetS),
                _ => illegal,
            },
            0x9 => match (op >> 4) & 0xFF {
                0x00 => one(Nop),
                0x01 => one(Div0U),
                _ if m == 2 => one(MovT),
                _ => illegal,
            },
            0xA => match m {
                0x0 => Dec::Op(Stc, n, sys::MACH, 0, 1),
                0x1 => Dec::Op(Stc, n, sys::MACL, 0, 1),
                0x2 => Dec::Op(Stc, n, sys::PR, 0, 1),
                0x3 => {
                    if !priv_mode {
                        return illegal;
                    }
                    Dec::Op(Stc, n, sys::SGR, 0, 1)
                }
                0x5 => {
                    if fd {
                        return Dec::Last(FpuDisabled, 0);
                    }
                    Dec::Op(Stc, n, sys::FPUL, 0, 1)
                }
                0x6 => {
                    if fd {
                        return Dec::Last(FpuDisabled, 0);
                    }
                    Dec::Op(Stc, n, sys::FPSCR, 0, 1)
                }
                0xF => {
                    if !priv_mode {
                        return illegal;
                    }
                    Dec::Op(Stc, n, sys::DBR, 0, 1)
                }
                _ => illegal,
            },
            0xB => match (op >> 4) & 0xFF {
                0x00 => Dec::Delayed {
                    k: Rts,
                    n: 0,
                    imm: 0,
                    needs: Needs::Pr,
                    sets_pr: false,
                    extra: 2,
                },
                0x01 => {
                    if !priv_mode {
                        return illegal;
                    }
                    Dec::Last(Sleep, pc.wrapping_add(2))
                }
                0x02 => {
                    if !priv_mode {
                        return illegal;
                    }
                    Dec::Delayed {
                        k: Rte,
                        n: 0,
                        imm: 0,
                        needs: Needs::Spc,
                        sets_pr: false,
                        extra: 4,
                    }
                }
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
        0x4 => decode_4(op, n, m, fd, priv_mode),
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
                extra: 2,
            },
            0xF => Dec::Delayed {
                k: Bfs,
                n: 0,
                imm: branch8,
                needs: Needs::T,
                sets_pr: false,
                extra: 2,
            },
            _ => illegal,
        },
        0x9 => Dec::Op(LdWC, n, 0, pc.wrapping_add(4).wrapping_add(i8u << 1), 1),
        0xA | 0xB => Dec::Delayed {
            k: Jmp,
            n: 0,
            imm: branch12,
            needs: Needs::Nothing,
            sets_pr: (op >> 12) == 0xB,
            extra: 2,
        },
        0xC => match n {
            0x0 => Dec::Op(StBG, 0, 0, i8u, 1),
            0x1 => Dec::Op(StWG, 0, 0, i8u << 1, 1),
            0x2 => Dec::Op(StLG, 0, 0, i8u << 2, 1),
            0x3 => Dec::Last(Trapa, i8u),
            0x4 => Dec::Op(LdBG, 0, 0, i8u, 1),
            0x5 => Dec::Op(LdWG, 0, 0, i8u << 1, 1),
            0x6 => Dec::Op(LdLG, 0, 0, i8u << 2, 1),
            0x7 => Dec::Op(MovA, 0, 0, (pc.wrapping_add(4) & !3).wrapping_add(i8u << 2), 1),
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
        0xF => decode_fpu(op, n, m, pr, sz, fd),
        _ => illegal,
    }
}

/// Decodes the `0100_nnnn_xxxx_xxxx` group.
fn decode_4(op: u16, n: u8, m: u8, fd: bool, priv_mode: bool) -> Dec {
    use K::*;
    let illegal = Dec::Last(Illegal, 0);
    let one = |k: K| Dec::Op(k, n, m, 0, 1);
    let jump =
        |sets_pr| Dec::Delayed { k: JmpReg, n, imm: 0, needs: Needs::Reg(n), sets_pr, extra: 2 };

    match op & 15 {
        0xC => return one(ShAD),
        0xD => return one(ShLD),
        0xF => return Dec::Op(MacW, n, m, 0, 2),
        // LDC Rm,ctl / LDC.L @Rm+,ctl / STC.L ctl,@-Rn
        0xE | 0x7 | 0x3 => {
            let s = match m {
                0 => sys::SR,
                1 => sys::GBR,
                2 => sys::VBR,
                3 => sys::SSR,
                4 => sys::SPC,
                8..=15 => sys::BANK + (m & 7),
                _ => return illegal,
            };
            if s != sys::GBR && !priv_mode {
                return illegal;
            }
            return match (op & 15, s) {
                (0xE, sys::SR) => Dec::Op(LdcSr, n, s, 0, 4),
                (0xE, _) => Dec::Op(Ldc, n, s, 0, 1),
                (0x7, sys::SR) => Dec::Op(LdcMSr, n, s, 0, 6),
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

        // STS.L / STC.L (SGR, DBR)
        0x02 => Dec::Op(StcM, n, sys::MACH, 0, 1),
        0x12 => Dec::Op(StcM, n, sys::MACL, 0, 1),
        0x22 => Dec::Op(StcM, n, sys::PR, 0, 1),
        0x32 => {
            if !priv_mode {
                return illegal;
            }
            Dec::Op(StcM, n, sys::SGR, 0, 1)
        }
        0x52 => {
            if fd {
                return Dec::Last(FpuDisabled, 0);
            }
            Dec::Op(StcM, n, sys::FPUL, 0, 1)
        }
        0x62 => {
            if fd {
                return Dec::Last(FpuDisabled, 0);
            }
            Dec::Op(StcM, n, sys::FPSCR, 0, 1)
        }
        0xF2 => {
            if !priv_mode {
                return illegal;
            }
            Dec::Op(StcM, n, sys::DBR, 0, 1)
        }

        // LDS.L / LDC.L (DBR)
        0x06 => Dec::Op(LdcM, n, sys::MACH, 0, 1),
        0x16 => Dec::Op(LdcM, n, sys::MACL, 0, 1),
        0x26 => Dec::Op(LdcM, n, sys::PR, 0, 1),
        0x56 => {
            if fd {
                return Dec::Last(FpuDisabled, 0);
            }
            Dec::Op(LdcM, n, sys::FPUL, 0, 1)
        }
        0x66 => {
            if fd {
                return Dec::Last(FpuDisabled, 0);
            }
            Dec::Op(LdsMFpscr, n, sys::FPSCR, 0, 1)
        }
        0xF6 => {
            if !priv_mode {
                return illegal;
            }
            Dec::Op(LdcM, n, sys::DBR, 0, 1)
        }

        // LDS / LDC (DBR)
        0x0A => Dec::Op(Ldc, n, sys::MACH, 0, 1),
        0x1A => Dec::Op(Ldc, n, sys::MACL, 0, 1),
        0x2A => Dec::Op(Ldc, n, sys::PR, 0, 1),
        0x5A => {
            if fd {
                return Dec::Last(FpuDisabled, 0);
            }
            Dec::Op(Ldc, n, sys::FPUL, 0, 1)
        }
        0x6A => {
            if fd {
                return Dec::Last(FpuDisabled, 0);
            }
            Dec::Op(LdsFpscr, n, sys::FPSCR, 0, 1)
        }
        0xFA => {
            if !priv_mode {
                return illegal;
            }
            Dec::Op(Ldc, n, sys::DBR, 0, 1)
        }

        0x0B => jump(true),  // JSR @Rn
        0x2B => jump(false), // JMP @Rn
        _ => illegal,
    }
}

/// Decodes the `1111_nnnn_mmmm_xxxx` SH-4 FPU group.
fn decode_fpu(op: u16, n: u8, m: u8, pr: bool, sz: bool, fd: bool) -> Dec {
    use K::*;
    if fd {
        return Dec::Last(FpuDisabled, 0);
    }
    let illegal = Dec::Last(Illegal, 0);
    let one = |k: K| Dec::Op(k, n, m, 0, 1);

    match op & 15 {
        0x0 => one(if pr { FAddD } else { FAddS }),
        0x1 => one(if pr { FSubD } else { FSubS }),
        0x2 => one(if pr { FMulD } else { FMulS }),
        0x3 => Dec::Op(if pr { FDivD } else { FDivS }, n, m, 0, if pr { 23 } else { 10 }),
        0x4 => one(if pr { FCmpEqD } else { FCmpEqS }),
        0x5 => one(if pr { FCmpGtD } else { FCmpGtS }),
        0x6 => one(if sz { FMovLoadIdx64 } else { FMovLoadIdx32 }),
        0x7 => one(if sz { FMovStoreIdx64 } else { FMovStoreIdx32 }),
        0x8 => one(if sz { FMovLoad64 } else { FMovLoad32 }),
        0x9 => one(if sz { FMovLoadPost64 } else { FMovLoadPost32 }),
        0xA => one(if sz { FMovStore64 } else { FMovStore32 }),
        0xB => one(if sz { FMovStorePre64 } else { FMovStorePre32 }),
        0xC => one(if sz { FMovReg64 } else { FMovReg32 }),
        0xD => match m {
            0x0 => one(FSts),
            0x1 => one(FLds),
            0x2 => one(if pr { FloatD } else { FloatS }),
            0x3 => one(if pr { FTrcD } else { FTrcS }),
            0x4 => one(FNeg),
            0x5 => one(FAbs),
            0x6 => Dec::Op(if pr { FSqrtD } else { FSqrtS }, n, m, 0, if pr { 22 } else { 9 }),
            0x7 => {
                if pr {
                    illegal
                } else {
                    Dec::Op(FSrra, n, 0, 0, 3)
                }
            }
            0x8 => one(FLdi0),
            0x9 => one(FLdi1),
            0xA => {
                if pr {
                    one(FCnvSd)
                } else {
                    illegal
                }
            }
            0xB => {
                if pr {
                    one(FCnvDs)
                } else {
                    illegal
                }
            }
            0xE => {
                if pr {
                    illegal
                } else {
                    Dec::Op(FIpr, (n >> 2) & 3, n & 3, 0, 4)
                }
            }
            0xF => match n {
                0x3 => one(FSchg),
                0xB => one(FRchg),
                _ if (n & 1) == 0 && !pr => Dec::Op(FSca, n, 0, 0, 4),
                _ if (n & 3) == 1 && !pr => Dec::Op(FTrv, (n >> 2) & 3, 0, 0, 4),
                _ => illegal,
            },
            _ => illegal,
        },
        0xE => {
            if pr {
                illegal
            } else {
                one(FMac)
            }
        }
        _ => illegal,
    }
}
