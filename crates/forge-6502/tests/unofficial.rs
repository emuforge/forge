//! Unofficial opcodes whose result differs between the 2A03 and other NMOS 6502s.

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

/// Runs `opcode` with the immediate `value` on A = `a` and X = `x`, and gives A and X after it.
fn run(variant: Variant, opcode: u8, a: u8, x: u8, value: u8) -> (u8, u8) {
    let mut machine = Machine { memory: vec![0; 0x1_0000] };
    machine.memory[..2].copy_from_slice(&[opcode, value]);
    let mut cpu = Cpu::new(variant);
    cpu.step(&mut machine);
    (cpu.pc, cpu.a, cpu.x) = (0, a, x);
    cpu.step(&mut machine);
    (cpu.a, cpu.x)
}

#[test]
fn lxa_on_the_2a03_loads_its_operand_into_a_and_x() {
    // blargg's instr_test-v5, 03-immediate, whose checksums come from an NES.
    for (a, value) in [(0x00, 0xFF), (0x00, 0x11), (0x81, 0x7F), (0xFF, 0x40)] {
        assert_eq!(run(Variant::Ricoh2A03, 0xAB, a, 0x5A, value), (value, value), "{a:02x}");
    }
}

#[test]
fn lxa_on_the_nmos_6502_ors_a_with_ee_first() {
    // 64doc, $AB.
    assert_eq!(run(Variant::Nmos, 0xAB, 0x00, 0x5A, 0xFF), (0xEE, 0xEE));
    assert_eq!(run(Variant::Nmos, 0xAB, 0x11, 0x5A, 0xFF), (0xFF, 0xFF));
}

#[test]
fn ane_ors_a_with_ee_and_ands_x_and_its_operand() {
    // 64doc, $8B; no measurement pins the constant on the 2A03.
    for variant in [Variant::Ricoh2A03, Variant::Nmos] {
        assert_eq!(run(variant, 0x8B, 0x00, 0xFF, 0xFF), (0xEE, 0xFF));
        assert_eq!(run(variant, 0x8B, 0x11, 0x0F, 0xFF), (0x0F, 0x0F));
    }
}
