//! The arithmetic and logic unit: what each operation does to its result and to the flags.
//!
//! Flags 3 and 5 (X and Y) are bits 3 and 5 of the result unless a comment says otherwise
//! (Young, 2.3). Each rule names its source.

use crate::Cpu;
use crate::flag::{C, H, N, PV, S, X, Y, Z};

/// S, Z, Y and X of a byte as a result: its bits 7, 5 and 3, and Z when it is 0 (Young, 2.3).
pub(crate) const SZXY: [u8; 256] = {
    let mut table = [0; 256];
    let mut value = 0;
    while value < 256 {
        let byte = value as u8;
        table[value] = (byte & (S | Y | X)) | if byte == 0 { Z } else { 0 };
        value += 1;
    }
    table
};

/// [`SZXY`] with the parity flag, set when the byte has an even number of 1 bits (Young, 2.3).
pub(crate) const SZXYP: [u8; 256] = {
    let mut table = SZXY;
    let mut value = 0;
    while value < 256 {
        if (value as u8).count_ones().is_multiple_of(2) {
            table[value] |= PV;
        }
        value += 1;
    }
    table
};

/// The parity flag of a byte: [`PV`] for an even number of 1 bits.
#[inline(always)]
pub(crate) fn parity(byte: u8) -> u8 {
    SZXYP[usize::from(byte)] & PV
}

impl Cpu {
    /// Sets the flags, and Q to them: an instruction that writes the flags (Banks, "SCF/CCF").
    #[inline(always)]
    pub(crate) fn set_f(&mut self, f: u8) {
        self.f = f;
        self.q = f;
    }

    /// The eight operations of `ADD`, `ADC`, `SUB`, `SBC`, `AND`, `XOR`, `OR` and `CP` (opcode
    /// bits 3 to 5), on A and `value`.
    #[inline(always)]
    pub(crate) fn alu(&mut self, operation: u8, value: u8) {
        match operation & 7 {
            0 => self.add8(value, 0),
            1 => self.add8(value, self.f & C),
            2 => self.a = self.sub8(value, 0),
            3 => self.a = self.sub8(value, self.f & C),
            4 => {
                // AND sets H (the manual's flag table; Young, 4.1, compares BIT with it).
                self.a &= value;
                self.set_f(SZXYP[usize::from(self.a)] | H);
            }
            5 => {
                self.a ^= value;
                self.set_f(SZXYP[usize::from(self.a)]);
            }
            6 => {
                self.a |= value;
                self.set_f(SZXYP[usize::from(self.a)]);
            }
            _ => {
                // CP takes flags 3 and 5 from the operand, not the result (z80test's z80flags,
                // and SingleStepTests).
                let _ = self.sub8(value, 0);
                self.f = (self.f & !(X | Y)) | (value & (X | Y));
                self.q = self.f;
            }
        }
    }

    /// A + `value` + `carry` into A. V is the signed overflow, H the carry out of bit 3.
    #[inline(always)]
    fn add8(&mut self, value: u8, carry: u8) {
        let a = self.a;
        let sum = u16::from(a) + u16::from(value) + u16::from(carry);
        let result = sum as u8;
        let overflow = ((a ^ result) & (value ^ result) & 0x80) >> 5;
        let f =
            SZXY[usize::from(result)] | ((a ^ value ^ result) & H) | overflow | (sum >> 8) as u8;
        self.a = result;
        self.set_f(f);
    }

    /// A − `value` − `carry`, which it returns, with the flags of a subtraction.
    #[inline(always)]
    pub(crate) fn sub8(&mut self, value: u8, carry: u8) -> u8 {
        let a = self.a;
        let difference = u16::from(a).wrapping_sub(u16::from(value)).wrapping_sub(u16::from(carry));
        let result = difference as u8;
        let overflow = ((a ^ value) & (a ^ result) & 0x80) >> 5;
        let borrow = (difference >> 8) as u8 & C;
        let f = SZXY[usize::from(result)] | ((a ^ value ^ result) & H) | overflow | N | borrow;
        self.set_f(f);
        result
    }

    /// `INC`: C is kept, V is set when the value was $7F.
    #[inline(always)]
    pub(crate) fn inc8(&mut self, value: u8) -> u8 {
        let result = value.wrapping_add(1);
        let overflow = if value == 0x7F { PV } else { 0 };
        let f = (self.f & C) | SZXY[usize::from(result)] | ((value ^ result) & H) | overflow;
        self.set_f(f);
        result
    }

    /// `DEC`: C is kept, N set, V set when the value was $80.
    #[inline(always)]
    pub(crate) fn dec8(&mut self, value: u8) -> u8 {
        let result = value.wrapping_sub(1);
        let overflow = if value == 0x80 { PV } else { 0 };
        let f = (self.f & C) | SZXY[usize::from(result)] | ((value ^ result) & H) | overflow | N;
        self.set_f(f);
        result
    }

    /// The rotates of A (`RLCA`, `RRCA`, `RLA`, `RRA`, opcode bits 3 and 4): S, Z and P/V are
    /// kept, H and N cleared, flags 3 and 5 from the new A (z80test's z80flags).
    #[inline(always)]
    pub(crate) fn rotate_a(&mut self, operation: u8) {
        let a = self.a;
        let (result, carry) = match operation & 3 {
            0 => (a.rotate_left(1), a >> 7),
            1 => (a.rotate_right(1), a & 1),
            2 => (a << 1 | (self.f & C), a >> 7),
            _ => (a >> 1 | (self.f & C) << 7, a & 1),
        };
        self.a = result;
        self.set_f((self.f & (S | Z | PV)) | (result & (X | Y)) | carry);
    }

    /// The `CB` shifts and rotates (opcode bits 3 to 5): `RLC`, `RRC`, `RL`, `RR`, `SLA`, `SRA`,
    /// `SLL` (which shifts a 1 in: Young, 3.1) and `SRL`. The flags are those of the result, with
    /// H and N cleared and C the bit shifted out.
    #[inline(always)]
    pub(crate) fn shift(&mut self, operation: u8, value: u8) -> u8 {
        let carry_in = self.f & C;
        let (result, carry) = match operation & 7 {
            0 => (value.rotate_left(1), value >> 7),
            1 => (value.rotate_right(1), value & 1),
            2 => (value << 1 | carry_in, value >> 7),
            3 => (value >> 1 | carry_in << 7, value & 1),
            4 => (value << 1, value >> 7),
            5 => (value >> 1 | (value & 0x80), value & 1),
            6 => (value << 1 | 1, value >> 7),
            _ => (value >> 1, value & 1),
        };
        self.set_f(SZXYP[usize::from(result)] | carry);
        result
    }

    /// `BIT bit,value` (Young, 4.1): Z and P/V set when the bit is 0, S when it is bit 7 and set,
    /// H set, N cleared, C kept. Flags 3 and 5 come from `xy`, which the caller chooses: the
    /// value for a register, MEMPTR's high byte for `(HL)`, and the address's high byte for
    /// `(IX+d)`.
    #[inline(always)]
    pub(crate) fn bit(&mut self, bit: u8, value: u8, xy: u8) {
        let tested = value & (1 << bit);
        let zero = if tested == 0 { Z | PV } else { 0 };
        self.set_f((self.f & C) | H | (tested & S) | zero | (xy & (X | Y)));
    }

    /// `ADD HL,rr` and its IX and IY forms (Young, 4.6): S, Z and P/V are kept; H, C and
    /// flags 3 and 5 come from the high byte's addition; N is cleared.
    #[inline(always)]
    pub(crate) fn add16(&mut self, left: u16, right: u16) -> u16 {
        let sum = u32::from(left) + u32::from(right);
        let carries = (u32::from(left) ^ u32::from(right) ^ sum) >> 8;
        let f = (self.f & (S | Z | PV))
            | ((sum >> 8) as u8 & (X | Y))
            | (carries as u8 & H)
            | (sum >> 16) as u8;
        self.set_f(f);
        sum as u16
    }

    /// `ADC HL,rr` (Young, 4.6): S, H, flags 3 and 5 from the high byte, Z from all 16 bits,
    /// V the signed overflow, N cleared.
    #[inline(always)]
    pub(crate) fn adc16(&mut self, left: u16, right: u16) -> u16 {
        let sum = u32::from(left) + u32::from(right) + u32::from(self.f & C);
        let result = sum as u16;
        let overflow = ((u32::from(left) ^ sum) & (u32::from(right) ^ sum) & 0x8000) >> 13;
        let carries = (u32::from(left) ^ u32::from(right) ^ sum) >> 8;
        let high = (result >> 8) as u8;
        let f = (high & (S | X | Y))
            | if result == 0 { Z } else { 0 }
            | (carries as u8 & H)
            | overflow as u8
            | (sum >> 16) as u8;
        self.set_f(f);
        result
    }

    /// `SBC HL,rr`: as [`Cpu::adc16`] for a subtraction, with N set.
    #[inline(always)]
    pub(crate) fn sbc16(&mut self, left: u16, right: u16) -> u16 {
        let difference =
            u32::from(left).wrapping_sub(u32::from(right)).wrapping_sub(u32::from(self.f & C));
        let result = difference as u16;
        let overflow =
            ((u32::from(left) ^ u32::from(right)) & (u32::from(left) ^ difference) & 0x8000) >> 13;
        let carries = (u32::from(left) ^ u32::from(right) ^ difference) >> 8;
        let high = (result >> 8) as u8;
        let f = (high & (S | X | Y))
            | if result == 0 { Z } else { 0 }
            | (carries as u8 & H)
            | overflow as u8
            | N
            | ((difference >> 16) as u8 & C);
        self.set_f(f);
        result
    }

    /// `DAA` (Young, 4.7, the tables found by Stefano Donati): the correction is 6 when H is set
    /// or the low nibble is above 9, and $60 more when C is set or A is above $99; it is added,
    /// or subtracted after a subtraction (N). C becomes 1 when $60 was in it. H is the carry or
    /// borrow out of bit 3 of that step. N is kept.
    pub(crate) fn daa(&mut self) {
        let a = self.a;
        let low = a & 0x0F;
        let mut correction = 0;
        let mut carry = self.f & C;
        if self.f & H != 0 || low > 9 {
            correction |= 0x06;
        }
        if carry != 0 || a > 0x99 {
            correction |= 0x60;
            carry = C;
        }
        let subtract = self.f & N;
        let (result, half) = if subtract == 0 {
            (a.wrapping_add(correction), if low > 9 { H } else { 0 })
        } else {
            (a.wrapping_sub(correction), if self.f & H != 0 && low < 6 { H } else { 0 })
        };
        self.a = result;
        self.set_f(SZXYP[usize::from(result)] | half | subtract | carry);
    }

    /// `SCF` (`ccf` false) and `CCF` (`ccf` true): H is the old C for `CCF` and cleared for `SCF`,
    /// N cleared. Flags 3 and 5 are those of A, or'ed with the old flags 3 and 5 when the
    /// instruction before wrote no flags: (Q ^ F) | A on a Zilog NMOS Z80 (Banks, "SCF/CCF";
    /// z80test's z80ccf, recorded on one). `q` is the previous instruction's Q.
    pub(crate) fn scf_ccf(&mut self, ccf: bool, q: u8) {
        let f = self.f;
        let xy = ((q ^ f) | self.a) & (X | Y);
        let carry_and_half = if ccf { ((f & C) << 4) | ((f & C) ^ C) } else { C };
        self.set_f((f & (S | Z | PV)) | xy | carry_and_half);
    }
}
