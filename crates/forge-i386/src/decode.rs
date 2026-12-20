//! Instruction decoding: from bytes to an [`Insn`] that the run loop can keep.
//!
//! Encodings, operand forms and clock counts are those of the *80386 Programmer's Reference
//! Manual*, chapter 17 and appendix A. Clocks that depend on the operands, the mode or a taken
//! branch are added when the instruction runs.

use crate::{Bus, Core, Fault, seg};

/// What an instruction does, by the form of its operands: `R` a register, `M` memory, `I` an
/// immediate; the destination comes first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Op {
    #[default]
    Undefined,
    ArithRR,
    ArithRM,
    ArithMR,
    ArithRI,
    ArithMI,
    TestRR,
    TestMR,
    TestRI,
    TestMI,
    MovRR,
    MovRM,
    MovMR,
    MovRI,
    MovMI,
    /// `MOVZX`, `MOVSX`: the source's size in `sub`'s low bits, bit 3 set for `MOVSX`.
    MovxR,
    MovxM,
    IncR,
    DecR,
    IncM,
    DecM,
    NotR,
    NotM,
    NegR,
    NegM,
    MulDivR,
    MulDivM,
    ImulR,
    ImulM,
    ImulRI,
    ImulMI,
    ShiftRI,
    ShiftMI,
    ShiftRC,
    ShiftMC,
    /// `SHLD` (`sub` 0), `SHRD` (1); the count is an immediate or, with `sub` bit 1, `CL`.
    ShiftDoubleR,
    ShiftDoubleM,
    PushR,
    PushI,
    PushM,
    PushSeg,
    PopR,
    PopM,
    PopSeg,
    PushAll,
    PopAll,
    PushFlags,
    PopFlags,
    XchgRR,
    XchgMR,
    Lea,
    LoadFar,
    MovSegR,
    MovSegM,
    MovRSeg,
    MovMSeg,
    Jcc,
    Jmp,
    Call,
    JmpR,
    JmpM,
    CallR,
    CallM,
    JmpFar,
    JmpFarM,
    CallFar,
    CallFarM,
    Ret,
    RetFar,
    Loop,
    JumpCxz,
    SetccR,
    SetccM,
    /// `BT`, `BTS`, `BTR`, `BTC` (`sub`) of a register operand, or of memory with an immediate.
    BitRR,
    BitRI,
    BitMR,
    BitMI,
    BitScanR,
    BitScanM,
    Movs,
    Cmps,
    Stos,
    Lods,
    Scas,
    Ins,
    Outs,
    In,
    Out,
    Int,
    Into,
    Iret,
    Cbw,
    Cwd,
    Nop,
    Hlt,
    Cmc,
    Clc,
    Stc,
    Cli,
    Sti,
    Cld,
    Std,
    Lahf,
    Sahf,
    Xlat,
    Enter,
    Leave,
    Bound,
    Arpl,
    DecimalAdjust,
    Aam,
    Aad,
    Wait,
    Escape,
    Group6,
    Group7,
    Lar,
    Lsl,
    Clts,
    MovFromControl,
    MovToControl,
}

/// The entry of the register file that is always 0: no base or index.
const NONE: u8 = 8;

/// A decoded instruction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Insn {
    pub imm: u32,
    /// The memory operand's displacement, or a far pointer's offset.
    pub disp: u32,
    pub op: Op,
    /// Operand size in bytes.
    pub size: u8,
    /// The operation within the group, a condition, or a segment register.
    pub sub: u8,
    /// The register operand (`reg`), and the one in the `r/m` field.
    pub r: u8,
    pub m: u8,
    pub base: u8,
    pub index: u8,
    pub scale: u8,
    pub seg: u8,
    /// 32-bit addressing.
    pub wide_addr: bool,
    pub clocks: u8,
    /// The manual's "m": the instruction's components, counted as clocks after a branch to it.
    pub parts: u8,
    pub len: u8,
    /// 0, or the repeat prefix: 1 `REP`/`REPE`, 2 `REPNE`.
    pub rep: u8,
}

/// Reads an instruction's bytes.
struct Reader<'a, B> {
    bus: &'a mut B,
    linear: u32,
    eip: u32,
    limit: u32,
    at: u64,
    len: u8,
}

impl<B: Bus> Reader<'_, B> {
    fn u8(&mut self) -> Result<u8, Fault> {
        let n = u32::from(self.len);
        if n >= 15 || self.eip.checked_add(n).is_none_or(|at| at > self.limit) {
            return Err(Fault::gp(0));
        }
        self.len += 1;
        Ok(self.bus.fetch_u8(self.linear.wrapping_add(n), self.at))
    }

    fn u16(&mut self) -> Result<u32, Fault> {
        let lo = self.u8()?;
        Ok(u32::from(u16::from_le_bytes([lo, self.u8()?])))
    }

    fn u32(&mut self) -> Result<u32, Fault> {
        let lo = self.u16()?;
        Ok(lo | (self.u16()? << 16))
    }

    /// An immediate of `size` bytes.
    fn imm(&mut self, size: u8) -> Result<u32, Fault> {
        match size {
            1 => Ok(u32::from(self.u8()?)),
            2 => self.u16(),
            _ => self.u32(),
        }
    }

    /// A byte immediate or displacement with its sign.
    fn signed(&mut self) -> Result<u32, Fault> {
        Ok(self.u8()? as i8 as u32)
    }
}

/// Reads the `ModR/M` byte, the `SIB` byte and the displacement into `i`; true for a memory
/// operand.
fn operand<B: Bus>(r: &mut Reader<'_, B>, i: &mut Insn, over: Option<u8>) -> Result<bool, Fault> {
    let byte = r.u8()?;
    i.parts += 1;
    let (mode, rm) = (byte >> 6, byte & 7);
    i.r = byte >> 3 & 7;
    i.m = rm;
    if mode == 3 {
        return Ok(false);
    }
    let mut stack = false;
    let mut full = mode == 2;
    if i.wide_addr {
        i.base = rm;
        if rm == 4 {
            let sib = r.u8()?;
            i.parts += 1;
            i.base = sib & 7;
            i.scale = sib >> 6;
            let index = sib >> 3 & 7;
            if index != 4 {
                i.index = index;
            }
        }
        if i.base == 5 && mode == 0 {
            i.base = NONE;
            full = true;
        }
        stack = i.base == 4 || i.base == 5;
    } else {
        (i.base, i.index) = match rm {
            0 => (3, 6),
            1 => (3, 7),
            2 => (5, 6),
            3 => (5, 7),
            4 => (6, NONE),
            5 => (7, NONE),
            6 => (5, NONE),
            _ => (3, NONE),
        };
        if rm == 6 && mode == 0 {
            i.base = NONE;
            full = true;
        }
        stack |= i.base == 5;
    }
    if full {
        i.disp = if i.wide_addr { r.u32()? } else { r.u16()? };
        i.parts += 1;
    } else if mode == 1 {
        i.disp = r.signed()?;
        i.parts += 1;
    }
    i.seg = over.unwrap_or(if stack { seg::SS as u8 } else { seg::DS as u8 });
    if i.base != NONE && i.index != NONE {
        // One more clock for an address of two registers.
        i.clocks += 1;
    }
    Ok(true)
}

impl Core {
    /// Decodes the instruction at `EIP`.
    #[cold]
    #[inline(never)]
    pub(crate) fn decode<B: Bus>(&self, bus: &mut B) -> Result<Insn, Fault> {
        let code = &self.s[seg::CS];
        let mut r = Reader {
            bus,
            linear: code.base.wrapping_add(self.eip),
            eip: self.eip,
            limit: code.limit,
            at: self.cycles,
            len: 0,
        };
        let mut i = Insn { base: NONE, index: NONE, wide_addr: code.big, ..Insn::default() };
        let mut wide = code.big;
        let mut over = None;
        let mut lock = false;
        let byte = loop {
            let byte = r.u8()?;
            i.parts += 1;
            match byte {
                0x26 => over = Some(seg::ES as u8),
                0x2e => over = Some(seg::CS as u8),
                0x36 => over = Some(seg::SS as u8),
                0x3e => over = Some(seg::DS as u8),
                0x64 => over = Some(seg::FS as u8),
                0x65 => over = Some(seg::GS as u8),
                0x66 => wide = !code.big,
                0x67 => i.wide_addr = !code.big,
                0xf0 => lock = true,
                0xf2 => i.rep = 2,
                0xf3 => i.rep = 1,
                _ => break byte,
            }
        };
        i.seg = over.unwrap_or(seg::DS as u8);
        let word = if wide { 4 } else { 2 };
        // Bit 0 of most opcodes picks the byte form or the full one.
        i.size = if byte & 1 == 0 { 1 } else { word };
        if byte == 0x0f {
            two_byte(&mut r, &mut i, over, word)?;
        } else {
            one_byte(&mut r, &mut i, over, word, byte)?;
        }
        if lock {
            let allowed = match i.op {
                Op::ArithMR | Op::ArithMI => i.sub != 7,
                Op::BitMR | Op::BitMI => i.sub != 0,
                Op::XchgMR | Op::NotM | Op::NegM | Op::IncM | Op::DecM => true,
                _ => false,
            };
            if !allowed {
                i.op = Op::Undefined;
            }
        }
        if !i.wide_addr {
            i.disp &= if matches!(i.op, Op::JmpFar | Op::CallFar) { u32::MAX } else { 0xffff };
        }
        i.len = r.len;
        Ok(i)
    }
}

/// Picks the register or the memory form of an instruction, with its clocks.
#[inline]
fn pick(i: &mut Insn, memory: bool, reg_form: (Op, u8), mem_form: (Op, u8)) {
    let (op, clocks) = if memory { mem_form } else { reg_form };
    i.op = op;
    i.clocks += clocks;
}

fn one_byte<B: Bus>(
    r: &mut Reader<'_, B>,
    i: &mut Insn,
    over: Option<u8>,
    word: u8,
    byte: u8,
) -> Result<(), Fault> {
    let simple = |i: &mut Insn, op: Op, clocks: u8| {
        i.op = op;
        i.clocks += clocks;
    };
    match byte {
        0x00..=0x3f => {
            i.sub = byte >> 3;
            match byte & 7 {
                0 | 1 => {
                    let mem = operand(r, i, over)?;
                    let clocks = if i.sub == 7 { 5 } else { 7 };
                    pick(i, mem, (Op::ArithRR, 2), (Op::ArithMR, clocks));
                }
                2 | 3 => {
                    if operand(r, i, over)? {
                        simple(i, Op::ArithRM, 6);
                    } else {
                        // The register form has its destination in `m`.
                        std::mem::swap(&mut i.r, &mut i.m);
                        simple(i, Op::ArithRR, 2);
                    }
                }
                4 | 5 => {
                    i.imm = r.imm(i.size)?;
                    i.parts += 1;
                    simple(i, Op::ArithRI, 2);
                }
                _ if byte >= 0x20 => {
                    i.sub = match byte {
                        0x27 => 0,
                        0x2f => 1,
                        0x37 => 2,
                        _ => 3,
                    };
                    simple(i, Op::DecimalAdjust, 4);
                }
                6 => {
                    i.size = word;
                    simple(i, Op::PushSeg, 2);
                }
                _ => {
                    i.size = word;
                    simple(i, Op::PopSeg, 7);
                }
            }
        }
        0x40..=0x5f => {
            i.size = word;
            i.m = byte & 7;
            match byte >> 3 & 3 {
                0 => simple(i, Op::IncR, 2),
                1 => simple(i, Op::DecR, 2),
                2 => simple(i, Op::PushR, 2),
                _ => simple(i, Op::PopR, 4),
            }
        }
        0x60 | 0x61 => {
            i.size = word;
            if byte == 0x60 {
                simple(i, Op::PushAll, 18);
            } else {
                simple(i, Op::PopAll, 24);
            }
        }
        0x62 => {
            i.size = word;
            let mem = operand(r, i, over)?;
            pick(i, mem, (Op::Undefined, 0), (Op::Bound, 10));
        }
        0x63 => {
            i.size = 2;
            let mem = operand(r, i, over)?;
            i.sub = u8::from(mem);
            pick(i, mem, (Op::Arpl, 20), (Op::Arpl, 21));
        }
        0x68 | 0x6a => {
            i.size = word;
            i.imm = if byte == 0x6a { r.signed()? } else { r.imm(word)? };
            i.parts += 1;
            simple(i, Op::PushI, 2);
        }
        0x69 | 0x6b => {
            i.size = word;
            let mem = operand(r, i, over)?;
            i.imm = if byte == 0x6b { r.signed()? } else { r.imm(word)? };
            i.parts += 1;
            pick(i, mem, (Op::ImulRI, 0), (Op::ImulMI, 3));
        }
        0x6c | 0x6d => simple(i, Op::Ins, if i.rep == 0 { 9 } else { 0 }),
        0x6e | 0x6f => simple(i, Op::Outs, if i.rep == 0 { 8 } else { 0 }),
        0x70..=0x7f => {
            i.size = word;
            i.sub = byte & 15;
            i.imm = r.signed()?;
            i.parts += 1;
            simple(i, Op::Jcc, 3);
        }
        0x80..=0x83 => {
            let mem = operand(r, i, over)?;
            i.sub = i.r;
            i.imm = if byte == 0x83 { r.signed()? } else { r.imm(i.size)? };
            i.parts += 1;
            if i.size == 2 {
                i.imm &= 0xffff;
            }
            let clocks = if i.sub == 7 { 5 } else { 7 };
            pick(i, mem, (Op::ArithRI, 2), (Op::ArithMI, clocks));
        }
        0x84 | 0x85 => {
            let mem = operand(r, i, over)?;
            pick(i, mem, (Op::TestRR, 2), (Op::TestMR, 5));
        }
        0x86 | 0x87 => {
            let mem = operand(r, i, over)?;
            pick(i, mem, (Op::XchgRR, 3), (Op::XchgMR, 5));
        }
        0x88 | 0x89 => {
            let mem = operand(r, i, over)?;
            pick(i, mem, (Op::MovRR, 2), (Op::MovMR, 2));
        }
        0x8a | 0x8b => {
            if operand(r, i, over)? {
                simple(i, Op::MovRM, 4);
            } else {
                std::mem::swap(&mut i.r, &mut i.m);
                simple(i, Op::MovRR, 2);
            }
        }
        0x8c | 0x8e => {
            i.size = word;
            let mem = operand(r, i, over)?;
            i.sub = i.r;
            if byte == 0x8c {
                pick(i, mem, (Op::MovRSeg, 2), (Op::MovMSeg, 2));
            } else {
                pick(i, mem, (Op::MovSegR, 2), (Op::MovSegM, 5));
            }
            if i.sub > 5 || (byte == 0x8e && i.sub == 1) {
                i.op = Op::Undefined;
            }
        }
        0x8d => {
            i.size = word;
            let mem = operand(r, i, over)?;
            pick(i, mem, (Op::Undefined, 0), (Op::Lea, 2));
        }
        0x8f => {
            i.size = word;
            let mem = operand(r, i, over)?;
            pick(i, mem, (Op::PopR, 4), (Op::PopM, 5));
            if i.r != 0 {
                i.op = Op::Undefined;
            }
        }
        0x90 => simple(i, Op::Nop, 3),
        0x91..=0x97 => {
            i.size = word;
            i.m = byte & 7;
            simple(i, Op::XchgRR, 3);
        }
        0x98 | 0x99 => {
            i.size = word;
            if byte == 0x98 {
                simple(i, Op::Cbw, 3);
            } else {
                simple(i, Op::Cwd, 2);
            }
        }
        0x9a | 0xea => {
            i.size = word;
            i.disp = r.imm(word)?;
            i.imm = r.u16()?;
            i.parts += 1;
            if byte == 0x9a {
                simple(i, Op::CallFar, 17);
            } else {
                simple(i, Op::JmpFar, 12);
            }
        }
        0x9b => simple(i, Op::Wait, 6),
        0x9c | 0x9d => {
            i.size = word;
            if byte == 0x9c {
                simple(i, Op::PushFlags, 4);
            } else {
                simple(i, Op::PopFlags, 5);
            }
        }
        0x9e => simple(i, Op::Sahf, 3),
        0x9f => simple(i, Op::Lahf, 2),
        0xa0..=0xa3 => {
            i.disp = if i.wide_addr { r.u32()? } else { r.u16()? };
            i.parts += 1;
            if byte & 2 == 0 {
                simple(i, Op::MovRM, 4);
            } else {
                simple(i, Op::MovMR, 2);
            }
        }
        0xa4 | 0xa5 => simple(i, Op::Movs, if i.rep == 0 { 7 } else { 0 }),
        0xa6 | 0xa7 => simple(i, Op::Cmps, if i.rep == 0 { 10 } else { 0 }),
        0xa8 | 0xa9 => {
            i.imm = r.imm(i.size)?;
            i.parts += 1;
            simple(i, Op::TestRI, 2);
        }
        0xaa | 0xab => simple(i, Op::Stos, if i.rep == 0 { 4 } else { 0 }),
        0xac | 0xad => simple(i, Op::Lods, if i.rep == 0 { 5 } else { 0 }),
        0xae | 0xaf => simple(i, Op::Scas, if i.rep == 0 { 7 } else { 0 }),
        0xb0..=0xbf => {
            i.size = if byte & 8 == 0 { 1 } else { word };
            i.m = byte & 7;
            i.imm = r.imm(i.size)?;
            i.parts += 1;
            simple(i, Op::MovRI, 2);
        }
        0xc0 | 0xc1 | 0xd0..=0xd3 => {
            let mem = operand(r, i, over)?;
            i.sub = i.r;
            // Rotates through the carry take longer.
            let (reg, memory) = if matches!(i.sub, 2 | 3) { (9, 10) } else { (3, 7) };
            if byte & 0xfe == 0xd2 {
                pick(i, mem, (Op::ShiftRC, reg), (Op::ShiftMC, memory));
            } else {
                i.imm = 1;
                if byte < 0xd0 {
                    i.imm = u32::from(r.u8()?);
                    i.parts += 1;
                }
                pick(i, mem, (Op::ShiftRI, reg), (Op::ShiftMI, memory));
            }
        }
        0xc2 | 0xc3 | 0xca | 0xcb => {
            i.size = word;
            if byte & 1 == 0 {
                i.imm = r.u16()?;
                i.parts += 1;
            }
            if byte & 8 == 0 {
                simple(i, Op::Ret, 10);
            } else {
                simple(i, Op::RetFar, 18);
            }
        }
        0xc4 | 0xc5 => {
            i.size = word;
            let mem = operand(r, i, over)?;
            i.sub = if byte == 0xc4 { seg::ES as u8 } else { seg::DS as u8 };
            pick(i, mem, (Op::Undefined, 0), (Op::LoadFar, 7));
        }
        0xc6 | 0xc7 => {
            let mem = operand(r, i, over)?;
            i.imm = r.imm(i.size)?;
            i.parts += 1;
            pick(i, mem, (Op::MovRI, 2), (Op::MovMI, 2));
            if i.r != 0 {
                i.op = Op::Undefined;
            }
        }
        0xc8 => {
            i.size = word;
            i.imm = r.u16()?;
            i.sub = r.u8()? & 31;
            i.parts += 2;
            let clocks = match i.sub {
                0 => 10,
                1 => 12,
                n => 15 + 4 * (n - 1),
            };
            simple(i, Op::Enter, clocks);
        }
        0xc9 => {
            i.size = word;
            simple(i, Op::Leave, 4);
        }
        0xcc | 0xcd => {
            i.size = word;
            if byte == 0xcc {
                i.imm = 3;
                simple(i, Op::Int, 33);
            } else {
                i.imm = u32::from(r.u8()?);
                i.parts += 1;
                // A software interrupt that checks its gate's privilege, as INT 3 does too.
                simple(i, Op::Int, 37);
            }
        }
        0xce => {
            i.size = word;
            simple(i, Op::Into, 3);
        }
        0xcf => {
            i.size = word;
            simple(i, Op::Iret, 22);
        }
        0xd4 | 0xd5 => {
            i.imm = u32::from(r.u8()?);
            i.parts += 1;
            if byte == 0xd4 {
                simple(i, Op::Aam, 17);
            } else {
                simple(i, Op::Aad, 19);
            }
        }
        0xd7 => simple(i, Op::Xlat, 5),
        0xd8..=0xdf => {
            operand(r, i, over)?;
            simple(i, Op::Escape, 2);
        }
        0xe0..=0xe3 => {
            i.size = word;
            i.sub = byte & 3;
            i.imm = r.signed()?;
            i.parts += 1;
            if byte == 0xe3 {
                simple(i, Op::JumpCxz, 5);
            } else {
                simple(i, Op::Loop, 11);
            }
        }
        0xe4..=0xe7 => {
            i.imm = u32::from(r.u8()?);
            i.parts += 1;
            if byte & 2 == 0 {
                simple(i, Op::In, 6);
            } else {
                simple(i, Op::Out, 4);
            }
        }
        0xe8 | 0xe9 | 0xeb => {
            i.size = word;
            i.imm = if byte == 0xeb { r.signed()? } else { r.imm(word)? };
            i.parts += 1;
            simple(i, if byte == 0xe8 { Op::Call } else { Op::Jmp }, 7);
        }
        0xec..=0xef => {
            // `sub` 1: the port is in DX.
            i.sub = 1;
            if byte & 2 == 0 {
                simple(i, Op::In, 7);
            } else {
                simple(i, Op::Out, 5);
            }
        }
        0xf4 => simple(i, Op::Hlt, 5),
        0xf5 => simple(i, Op::Cmc, 2),
        0xf6 | 0xf7 => {
            let mem = operand(r, i, over)?;
            i.sub = i.r;
            match i.sub {
                0 | 1 => {
                    i.imm = r.imm(i.size)?;
                    i.parts += 1;
                    pick(i, mem, (Op::TestRI, 2), (Op::TestMI, 5));
                }
                2 => pick(i, mem, (Op::NotR, 2), (Op::NotM, 6)),
                3 => pick(i, mem, (Op::NegR, 2), (Op::NegM, 6)),
                _ => {
                    let reg = match (i.sub, i.size) {
                        (4 | 5, _) => 0,
                        (6, 1) => 14,
                        (6, 2) => 22,
                        (6, _) => 38,
                        (_, 1) => 19,
                        (_, 2) => 27,
                        _ => 43,
                    };
                    pick(i, mem, (Op::MulDivR, reg), (Op::MulDivM, reg + 3));
                }
            }
        }
        0xf8 => simple(i, Op::Clc, 2),
        0xf9 => simple(i, Op::Stc, 2),
        0xfa => simple(i, Op::Cli, 3),
        0xfb => simple(i, Op::Sti, 3),
        0xfc => simple(i, Op::Cld, 2),
        0xfd => simple(i, Op::Std, 2),
        0xfe | 0xff => {
            let mem = operand(r, i, over)?;
            let group = i.r;
            match group {
                0 => pick(i, mem, (Op::IncR, 2), (Op::IncM, 6)),
                1 => pick(i, mem, (Op::DecR, 2), (Op::DecM, 6)),
                _ if byte == 0xfe => i.op = Op::Undefined,
                2 => pick(i, mem, (Op::CallR, 7), (Op::CallM, 10)),
                3 => pick(i, mem, (Op::Undefined, 0), (Op::CallFarM, 22)),
                4 => pick(i, mem, (Op::JmpR, 7), (Op::JmpM, 10)),
                5 => pick(i, mem, (Op::Undefined, 0), (Op::JmpFarM, 31)),
                6 => pick(i, mem, (Op::PushR, 5), (Op::PushM, 5)),
                _ => i.op = Op::Undefined,
            }
        }
        _ => i.op = Op::Undefined,
    }
    Ok(())
}

fn two_byte<B: Bus>(
    r: &mut Reader<'_, B>,
    i: &mut Insn,
    over: Option<u8>,
    word: u8,
) -> Result<(), Fault> {
    let byte = r.u8()?;
    i.parts += 1;
    i.size = word;
    let (reg, mem);
    match byte {
        0x00 => {
            let memory = operand(r, i, over)?;
            i.sub = i.r;
            // SLDT, STR, LLDT, LTR, VERR, VERW
            (reg, mem) = match i.sub {
                0 => ((Op::Group6, 2), (Op::Group6, 2)),
                1 => ((Op::Group6, 23), (Op::Group6, 27)),
                2 => ((Op::Group6, 20), (Op::Group6, 24)),
                3 => ((Op::Group6, 23), (Op::Group6, 27)),
                4 => ((Op::Group6, 10), (Op::Group6, 11)),
                5 => ((Op::Group6, 15), (Op::Group6, 16)),
                _ => ((Op::Undefined, 0), (Op::Undefined, 0)),
            };
            pick(i, memory, reg, mem);
            i.rep = u8::from(memory);
        }
        0x01 => {
            let memory = operand(r, i, over)?;
            i.sub = i.r;
            // SGDT, SIDT, LGDT, LIDT, SMSW, LMSW
            (reg, mem) = match i.sub {
                0 | 1 => ((Op::Undefined, 0), (Op::Group7, 9)),
                2 | 3 => ((Op::Undefined, 0), (Op::Group7, 11)),
                4 => ((Op::Group7, 2), (Op::Group7, 3)),
                6 => ((Op::Group7, 10), (Op::Group7, 13)),
                _ => ((Op::Undefined, 0), (Op::Undefined, 0)),
            };
            pick(i, memory, reg, mem);
            i.rep = u8::from(memory);
        }
        0x02 | 0x03 => {
            let memory = operand(r, i, over)?;
            i.rep = u8::from(memory);
            let op = if byte == 2 { Op::Lar } else { Op::Lsl };
            let clocks = if byte == 2 { 15 } else { 20 };
            pick(i, memory, (op, clocks), (op, clocks + 1));
        }
        0x06 => {
            i.op = Op::Clts;
            i.clocks = 5;
        }
        0x20..=0x24 | 0x26 => {
            // Always a register operand, whatever the mode bits say.
            let modrm = r.u8()?;
            i.parts += 1;
            i.r = modrm >> 3 & 7;
            i.m = modrm & 7;
            i.sub = byte & 5;
            i.op = if byte & 2 == 0 { Op::MovFromControl } else { Op::MovToControl };
            i.clocks = match (byte, i.r) {
                (0x20, _) => 6,
                (0x22, 0) => 10,
                (0x22, 2) => 4,
                (0x22, _) => 5,
                (0x21 | 0x23, 0..=3) => 22,
                (0x21, _) => 14,
                (0x23, _) => 16,
                _ => 12,
            };
            let exists = match i.sub {
                0 => matches!(i.r, 0 | 2 | 3),
                1 => true,
                _ => i.r >= 6,
            };
            if !exists {
                i.op = Op::Undefined;
            }
        }
        0x80..=0x8f => {
            i.sub = byte & 15;
            i.imm = r.imm(word)?;
            i.parts += 1;
            i.op = Op::Jcc;
            i.clocks = 3;
        }
        0x90..=0x9f => {
            i.size = 1;
            let memory = operand(r, i, over)?;
            i.sub = byte & 15;
            pick(i, memory, (Op::SetccR, 4), (Op::SetccM, 5));
        }
        0xa0 | 0xa8 => {
            i.sub = byte >> 3 & 1 | 4;
            i.op = Op::PushSeg;
            i.clocks = 2;
        }
        0xa1 | 0xa9 => {
            i.sub = byte >> 3 & 1 | 4;
            i.op = Op::PopSeg;
            i.clocks = 7;
        }
        0xa3 | 0xab | 0xb3 | 0xbb => {
            let memory = operand(r, i, over)?;
            i.sub = byte >> 3 & 3;
            if i.sub == 0 {
                pick(i, memory, (Op::BitRR, 3), (Op::BitMR, 12));
            } else {
                pick(i, memory, (Op::BitRR, 6), (Op::BitMR, 13));
            }
        }
        0xba => {
            let memory = operand(r, i, over)?;
            i.sub = i.r & 3;
            i.imm = u32::from(r.u8()?);
            i.parts += 1;
            if i.sub == 0 {
                pick(i, memory, (Op::BitRI, 3), (Op::BitMI, 6));
            } else {
                pick(i, memory, (Op::BitRI, 6), (Op::BitMI, 8));
            }
            if i.r < 4 {
                i.op = Op::Undefined;
            }
        }
        0xa4 | 0xa5 | 0xac | 0xad => {
            let memory = operand(r, i, over)?;
            i.sub = byte >> 3 & 1 | (byte & 1) << 1;
            if byte & 1 == 0 {
                i.imm = u32::from(r.u8()?);
                i.parts += 1;
            }
            pick(i, memory, (Op::ShiftDoubleR, 3), (Op::ShiftDoubleM, 7));
        }
        0xaf => {
            let memory = operand(r, i, over)?;
            pick(i, memory, (Op::ImulR, 0), (Op::ImulM, 3));
        }
        0xb2 | 0xb4 | 0xb5 => {
            let memory = operand(r, i, over)?;
            i.sub = byte & 7;
            pick(i, memory, (Op::Undefined, 0), (Op::LoadFar, 7));
        }
        0xb6 | 0xb7 | 0xbe | 0xbf => {
            let memory = operand(r, i, over)?;
            i.sub = byte & 8 | 1 << (byte & 1);
            pick(i, memory, (Op::MovxR, 3), (Op::MovxM, 6));
        }
        0xbc | 0xbd => {
            let memory = operand(r, i, over)?;
            i.sub = byte & 1;
            pick(i, memory, (Op::BitScanR, 10), (Op::BitScanM, 10));
        }
        _ => i.op = Op::Undefined,
    }
    Ok(())
}
