//! Decimal mode: the NMOS 6502 has it, and the 2A03 does not (wiki, "Status flags", D). The rules
//! are those of Bruce Clark's *Decimal Mode* (6502.org), appendix A.

use forge_6502::flag::{C, D, N, U, V, Z};
use forge_6502::{Bus, Cpu, Variant};

/// 64 KB of memory.
struct Machine {
    memory: Vec<u8>,
}

impl Bus for Machine {
    fn read(&mut self, address: u16) -> u8 {
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8) {
        self.memory[usize::from(address)] = value;
    }
}

/// Runs `opcode` with the immediate `value` on A = `a` and P = `p`, and gives A and P after it.
fn run(variant: Variant, opcode: u8, a: u8, value: u8, p: u8) -> (u8, u8) {
    let mut machine = Machine { memory: vec![0; 0x1_0000] };
    machine.memory[..2].copy_from_slice(&[opcode, value]);
    let mut cpu = Cpu::new(variant);
    cpu.step(&mut machine);
    (cpu.pc, cpu.a, cpu.p) = (0, a, p | U);
    cpu.step(&mut machine);
    (cpu.a, cpu.p)
}

/// A number from 0 to 99 in binary-coded decimal.
fn bcd(number: u32) -> u8 {
    (number / 10 * 16 + number % 10) as u8
}

#[test]
fn adc_of_valid_decimal_numbers_gives_their_decimal_sum_and_carry() {
    for a in 0..100 {
        for b in 0..100 {
            for carry in 0..2 {
                let sum = a + b + carry;
                let (result, p) = run(Variant::Nmos, 0x69, bcd(a), bcd(b), D | carry as u8);
                assert_eq!(
                    (result, p & C != 0),
                    (bcd(sum % 100), sum >= 100),
                    "{a} + {b} + {carry}"
                );
            }
        }
    }
}

#[test]
fn sbc_of_valid_decimal_numbers_gives_their_decimal_difference_and_borrow() {
    for a in 0..100i32 {
        for b in 0..100 {
            for carry in 0..2 {
                let difference = a - b - (1 - carry);
                let (result, p) =
                    run(Variant::Nmos, 0xE9, bcd(a as u32), bcd(b as u32), D | carry as u8);
                let wanted = bcd(difference.rem_euclid(100) as u32);
                assert_eq!(
                    (result, p & C != 0),
                    (wanted, difference >= 0),
                    "{a} - {b} - {}",
                    1 - carry
                );
            }
        }
    }
}

#[test]
fn decimal_adc_sets_z_from_the_binary_sum_and_n_before_the_high_digit_is_adjusted() {
    // $99 + $01 is $00 in decimal, but $9A in binary. The low digits give $10, so before the high
    // digit is adjusted the sum is $A0, which is negative, and -112 + 16 does not overflow.
    let (result, p) = run(Variant::Nmos, 0x69, 0x99, 0x01, D);
    assert_eq!((result, p & (N | V | Z | C)), (0x00, N | C));
}

#[test]
fn decimal_adc_sets_v_from_the_signed_sum_before_the_high_digit_is_adjusted() {
    // $79 + $01: the low digits give $10, so the high digits give $80 = 7 + 1 digits as signed
    // numbers, 112 + 16 = 128, which overflows.
    let (result, p) = run(Variant::Nmos, 0x69, 0x79, 0x01, D);
    assert_eq!((result, p & (N | V | Z | C)), (0x80, N | V));
}

#[test]
fn decimal_sbc_sets_its_flags_as_binary_sbc_does() {
    for (a, value, carry) in [(0x00, 0x01, C), (0x50, 0x25, C), (0x10, 0x99, 0), (0x80, 0x01, C)] {
        let (_, decimal) = run(Variant::Nmos, 0xE9, a, value, D | carry);
        let (_, binary) = run(Variant::Nmos, 0xE9, a, value, carry);
        assert_eq!(decimal & !D, binary, "{a:02x} - {value:02x}");
    }
}

#[test]
fn the_2a03_adds_in_binary_with_d_set() {
    assert_eq!(run(Variant::Ricoh2A03, 0x69, 0x09, 0x01, D), (0x0A, D | U));
    assert_eq!(run(Variant::Ricoh2A03, 0xE9, 0x10, 0x01, D | C), (0x0F, D | U | C));
}

#[test]
fn arr_in_decimal_adjusts_each_digit_as_64doc_says() {
    // A AND the value is $99; ROR with C clear gives $4C. Each digit of $99 plus its bit 0 is 10,
    // above 5: the low digit of $4C goes up by 6 to $2 and the high digit by 6, with C set. N is
    // the old C, Z is that of $4C, and V is set as bit 6 changed from $99 to $4C.
    let (result, p) = run(Variant::Nmos, 0x6B, 0xFF, 0x99, D);
    assert_eq!((result, p & (N | V | Z | C)), (0xA2, V | C));
    // The 2A03 does it in binary: C is bit 6 of $4C, and V is its bit 6 XOR bit 5.
    let (result, p) = run(Variant::Ricoh2A03, 0x6B, 0xFF, 0x99, D);
    assert_eq!((result, p & (N | V | Z | C)), (0x4C, V | C));
}
