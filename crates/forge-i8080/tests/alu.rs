//! Exhaustive Intel 8080 ALU and flag semantics verification.

use forge_i8080::flag::{AC, CY, MASK, ONE, P, S, Z};
use forge_i8080::{Bus, Cpu};

struct FlatBus {
    mem: [u8; 65536],
}

impl FlatBus {
    fn new() -> Self {
        Self { mem: [0; 65536] }
    }
}

impl Bus for FlatBus {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.mem[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.mem[usize::from(address)] = value;
    }
}

fn expected_szp(result: u8) -> u8 {
    let s = result & S;
    let z = if result == 0 { Z } else { 0 };
    let p = if result.count_ones().is_multiple_of(2) { P } else { 0 };
    s | z | p | ONE
}

#[test]
fn add_and_adc_exhaustive() {
    let mut bus = FlatBus::new();
    let mut cpu = Cpu::new();
    bus.mem[0] = 0x80; // ADD B
    bus.mem[1] = 0x88; // ADC B

    for a in 0u8..=255 {
        for b in 0u8..=255 {
            // ADD B (CY in should be ignored)
            for init_cy in [0u8, CY] {
                cpu.pc = 0;
                cpu.a = a;
                cpu.set_b(b);
                cpu.f = ONE | init_cy;
                assert_eq!(cpu.step(&mut bus), 4);

                let sum = u16::from(a) + u16::from(b);
                let res = sum as u8;
                let ac = if (a & 0x0F) + (b & 0x0F) > 0x0F { AC } else { 0 };
                let cy = if sum > 0xFF { CY } else { 0 };
                let expected_f = expected_szp(res) | ac | cy;
                assert_eq!(cpu.a, res, "ADD {a:#04x} + {b:#04x}");
                assert_eq!(cpu.f, expected_f, "ADD flags {a:#04x} + {b:#04x}");
                assert_eq!(cpu.f & !MASK, ONE);
            }

            // ADC B (both CY = 0 and CY = 1)
            for carry_in in 0u8..=1 {
                cpu.pc = 1;
                cpu.a = a;
                cpu.set_b(b);
                cpu.f = ONE | carry_in;
                assert_eq!(cpu.step(&mut bus), 4);

                let sum = u16::from(a) + u16::from(b) + u16::from(carry_in);
                let res = sum as u8;
                let ac = if (a & 0x0F) + (b & 0x0F) + carry_in > 0x0F { AC } else { 0 };
                let cy = if sum > 0xFF { CY } else { 0 };
                let expected_f = expected_szp(res) | ac | cy;
                assert_eq!(cpu.a, res, "ADC {a:#04x} + {b:#04x} + {carry_in}");
                assert_eq!(cpu.f, expected_f, "ADC flags {a:#04x} + {b:#04x} + {carry_in}");
                assert_eq!(cpu.f & !MASK, ONE);
            }
        }
    }
}

#[test]
fn sub_sbb_and_cmp_exhaustive() {
    let mut bus = FlatBus::new();
    let mut cpu = Cpu::new();
    bus.mem[0] = 0x90; // SUB B
    bus.mem[1] = 0x98; // SBB B
    bus.mem[2] = 0xB8; // CMP B

    for a in 0u8..=255 {
        for b in 0u8..=255 {
            // SUB B: AC is carry out of bit 3 of a + (!b) + 1 (no borrow from bit 4).
            cpu.pc = 0;
            cpu.a = a;
            cpu.set_b(b);
            cpu.f = ONE | CY;
            assert_eq!(cpu.step(&mut bus), 4);

            let res = a.wrapping_sub(b);
            let ac = if (a & 0x0F) + ((!b) & 0x0F) + 1 > 0x0F { AC } else { 0 };
            let cy = if u16::from(a) < u16::from(b) { CY } else { 0 };
            let expected_f = expected_szp(res) | ac | cy;
            assert_eq!(cpu.a, res, "SUB {a:#04x} - {b:#04x}");
            assert_eq!(cpu.f, expected_f, "SUB flags {a:#04x} - {b:#04x}");

            // CMP B: identical flags to SUB B, accumulator unchanged.
            cpu.pc = 2;
            cpu.a = a;
            cpu.set_b(b);
            cpu.f = ONE;
            assert_eq!(cpu.step(&mut bus), 4);
            assert_eq!(cpu.a, a, "CMP must preserve A");
            assert_eq!(cpu.f, expected_f, "CMP flags {a:#04x} - {b:#04x}");

            // SBB B: both carry_in = 0 and carry_in = 1.
            for carry_in in 0u8..=1 {
                cpu.pc = 1;
                cpu.a = a;
                cpu.set_b(b);
                cpu.f = ONE | carry_in;
                assert_eq!(cpu.step(&mut bus), 4);

                let res = a.wrapping_sub(b).wrapping_sub(carry_in);
                let ac = if (a & 0x0F) + ((!b) & 0x0F) + (1 - carry_in) > 0x0F { AC } else { 0 };
                let cy = if u16::from(a) < u16::from(b) + u16::from(carry_in) { CY } else { 0 };
                let expected_f = expected_szp(res) | ac | cy;
                assert_eq!(cpu.a, res, "SBB {a:#04x} - {b:#04x} - {carry_in}");
                assert_eq!(cpu.f, expected_f, "SBB flags {a:#04x} - {b:#04x} - {carry_in}");
            }
        }
    }
}

#[test]
fn logical_ops_exhaustive_including_8080_ana_ac_rule() {
    let mut bus = FlatBus::new();
    let mut cpu = Cpu::new();
    bus.mem[0] = 0xA0; // ANA B
    bus.mem[1] = 0xA8; // XRA B
    bus.mem[2] = 0xB0; // ORA B

    for a in 0u8..=255 {
        for b in 0u8..=255 {
            // ANA B: CY = 0, AC = bit 3 of (a | b) on Intel 8080.
            cpu.pc = 0;
            cpu.a = a;
            cpu.set_b(b);
            cpu.f = ONE | CY | AC;
            assert_eq!(cpu.step(&mut bus), 4);
            let res = a & b;
            let ac = if ((a | b) & 0x08) != 0 { AC } else { 0 };
            assert_eq!(cpu.a, res);
            assert_eq!(cpu.f, expected_szp(res) | ac, "ANA {a:#04x} & {b:#04x}");

            // XRA B: CY = 0, AC = 0.
            cpu.pc = 1;
            cpu.a = a;
            cpu.set_b(b);
            cpu.f = ONE | CY | AC;
            assert_eq!(cpu.step(&mut bus), 4);
            let res = a ^ b;
            assert_eq!(cpu.a, res);
            assert_eq!(cpu.f, expected_szp(res), "XRA {a:#04x} ^ {b:#04x}");

            // ORA B: CY = 0, AC = 0.
            cpu.pc = 2;
            cpu.a = a;
            cpu.set_b(b);
            cpu.f = ONE | CY | AC;
            assert_eq!(cpu.step(&mut bus), 4);
            let res = a | b;
            assert_eq!(cpu.a, res);
            assert_eq!(cpu.f, expected_szp(res), "ORA {a:#04x} | {b:#04x}");
        }
    }
}

#[test]
fn inr_and_dcr_exhaustive() {
    let mut bus = FlatBus::new();
    let mut cpu = Cpu::new();
    bus.mem[0] = 0x04; // INR B
    bus.mem[1] = 0x05; // DCR B

    for v in 0u8..=255 {
        for cy in [0u8, CY] {
            // INR B: preserves CY, AC = (v & 0x0F) == 0x0F.
            cpu.pc = 0;
            cpu.set_b(v);
            cpu.f = ONE | cy;
            assert_eq!(cpu.step(&mut bus), 5);
            let res = v.wrapping_add(1);
            let ac = if (v & 0x0F) == 0x0F { AC } else { 0 };
            assert_eq!(cpu.b(), res);
            assert_eq!(cpu.f, expected_szp(res) | ac | cy, "INR {v:#04x}");

            // DCR B: preserves CY, AC = (v & 0x0F) != 0.
            cpu.pc = 1;
            cpu.set_b(v);
            cpu.f = ONE | cy;
            assert_eq!(cpu.step(&mut bus), 5);
            let res = v.wrapping_sub(1);
            let ac = if (v & 0x0F) != 0 { AC } else { 0 };
            assert_eq!(cpu.b(), res);
            assert_eq!(cpu.f, expected_szp(res) | ac | cy, "DCR {v:#04x}");
        }
    }
}

#[test]
fn daa_all_1024_states_and_all_bcd_additions() {
    let mut bus = FlatBus::new();
    let mut cpu = Cpu::new();
    bus.mem[0] = 0x27; // DAA

    // 1. Exhaustive check over all 1,024 (A, AC, CY) inputs against the two-step Intel 8080 manual spec.
    for a in 0u8..=255 {
        for init_ac in [false, true] {
            for init_cy in [false, true] {
                cpu.pc = 0;
                cpu.a = a;
                cpu.f = ONE | if init_ac { AC } else { 0 } | if init_cy { CY } else { 0 };
                assert_eq!(cpu.step(&mut bus), 4);

                let mut corr = 0u8;
                let mut exp_cy = init_cy;
                if (a & 0x0F) > 9 || init_ac {
                    corr |= 0x06;
                }
                if a > 0x99 || init_cy {
                    corr |= 0x60;
                    exp_cy = true;
                }
                let exp_a = a.wrapping_add(corr);
                let exp_ac = ((a & 0x0F) + (corr & 0x0F)) > 0x0F;
                let exp_f =
                    expected_szp(exp_a) | if exp_ac { AC } else { 0 } | if exp_cy { CY } else { 0 };
                assert_eq!(cpu.a, exp_a, "DAA A={a:#04x} AC={init_ac} CY={init_cy}");
                assert_eq!(cpu.f, exp_f, "DAA flags A={a:#04x} AC={init_ac} CY={init_cy}");
            }
        }
    }

    // 2. Every valid packed-BCD addition: 00..=99 + 00..=99 + (0..=1) followed by DAA.
    bus.mem[0] = 0x88; // ADC B
    bus.mem[1] = 0x27; // DAA
    for x in 0u8..100 {
        let bcd_x = ((x / 10) << 4) | (x % 10);
        for y in 0u8..100 {
            let bcd_y = ((y / 10) << 4) | (y % 10);
            for c in 0u8..=1 {
                cpu.pc = 0;
                cpu.a = bcd_x;
                cpu.set_b(bcd_y);
                cpu.f = ONE | c;
                cpu.step(&mut bus); // ADC B
                cpu.step(&mut bus); // DAA

                let total = x + y + c;
                let exp_bcd = (((total % 100) / 10) << 4) | (total % 10);
                let exp_cy = if total >= 100 { CY } else { 0 };
                assert_eq!(cpu.a, exp_bcd, "BCD {x:02} + {y:02} + {c}");
                assert_eq!(cpu.f & CY, exp_cy, "BCD CY {x:02} + {y:02} + {c}");
            }
        }
    }
}

#[test]
fn rotates_dad_cma_stc_cmc_preserve_unaffected_flags() {
    let mut bus = FlatBus::new();
    let mut cpu = Cpu::new();
    let base_flags = S | Z | AC | P | ONE;

    // RLC (0x07)
    bus.mem[0] = 0x07;
    cpu.pc = 0;
    cpu.a = 0x85;
    cpu.f = base_flags;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x0B);
    assert_eq!(cpu.f, base_flags | CY);

    // RRC (0x0F)
    bus.mem[0] = 0x0F;
    cpu.pc = 0;
    cpu.a = 0x02;
    cpu.f = base_flags | CY;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x01);
    assert_eq!(cpu.f, base_flags);

    // RAL (0x17)
    bus.mem[0] = 0x17;
    cpu.pc = 0;
    cpu.a = 0x40;
    cpu.f = base_flags | CY;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x81);
    assert_eq!(cpu.f, base_flags);

    // RAR (0x1F)
    bus.mem[0] = 0x1F;
    cpu.pc = 0;
    cpu.a = 0x01;
    cpu.f = base_flags;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x00);
    assert_eq!(cpu.f, base_flags | CY);

    // CMA (0x2F): touches no flags at all
    bus.mem[0] = 0x2F;
    cpu.pc = 0;
    cpu.a = 0x5A;
    cpu.f = base_flags | CY;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0xA5);
    assert_eq!(cpu.f, base_flags | CY);

    // STC (0x37) and CMC (0x3F)
    bus.mem[0] = 0x37;
    bus.mem[1] = 0x3F;
    bus.mem[2] = 0x3F;
    cpu.pc = 0;
    cpu.f = base_flags;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.f, base_flags | CY);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.f, base_flags);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.f, base_flags | CY);

    // DAD B (0x09): affects CY only, 10 T-states
    bus.mem[0] = 0x09;
    cpu.pc = 0;
    cpu.hl = 0x8000;
    cpu.bc = 0x8001;
    cpu.f = base_flags;
    assert_eq!(cpu.step(&mut bus), 10);
    assert_eq!(cpu.hl, 0x0001);
    assert_eq!(cpu.f, base_flags | CY);

    cpu.pc = 0;
    cpu.hl = 0x1234;
    cpu.bc = 0x1111;
    cpu.f = base_flags | CY;
    assert_eq!(cpu.step(&mut bus), 10);
    assert_eq!(cpu.hl, 0x2345);
    assert_eq!(cpu.f, base_flags);
}
