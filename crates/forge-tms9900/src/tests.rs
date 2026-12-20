use forge_state::{StateIo, Stateful};

use crate::st::{AGT, C, EQ, LGT, OP, OV};
use crate::{Bus, Cpu, NONE, Variant};

struct Bench {
    ram: Vec<u8>,
    bits: Vec<(u16, bool)>,
    level: u8,
}

impl Bus for Bench {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.ram[usize::from(address)]
    }
    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.ram[usize::from(address)] = value;
    }
    fn bit_in(&mut self, bit: u16, _at: u64) -> bool {
        bit & 1 != 0
    }
    fn bit_out(&mut self, bit: u16, value: bool, _at: u64) {
        self.bits.push((bit, value));
    }
    fn level(&mut self, _at: u64) -> u8 {
        self.level
    }
}

/// A processor at 0x100 with its workspace at 0x200 and `program` there.
fn bench(variant: Variant, program: &[u16]) -> (Cpu, Bench) {
    let mut b = Bench { ram: vec![0; 0x1_0000], bits: Vec::new(), level: NONE };
    for (i, word) in [0x0200_u16, 0x0100].iter().enumerate() {
        b.ram[i * 2..][..2].copy_from_slice(&word.to_be_bytes());
    }
    for (i, word) in program.iter().enumerate() {
        b.ram[0x100 + i * 2..][..2].copy_from_slice(&word.to_be_bytes());
    }
    let mut cpu = Cpu::new(variant);
    cpu.reset(&mut b);
    (cpu, b)
}

fn register(b: &Bench, n: usize) -> u16 {
    u16::from_be_bytes([b.ram[0x200 + n * 2], b.ram[0x201 + n * 2]])
}

#[test]
fn registers_are_words_at_the_workspace_pointer() {
    // LI R1,>1234; MOV R1,R2; MOVB R1,R3; SWPB R2.
    let (mut cpu, mut b) = bench(Variant::Tms9980a, &[0x0201, 0x1234, 0xC081, 0xD0C1, 0x06C2]);
    (0..4).for_each(|_| cpu.step(&mut b));
    assert_eq!((register(&b, 1), register(&b, 2), register(&b, 3)), (0x1234, 0x3412, 0x1200));
    // >12 has two bits.
    assert_eq!(cpu.st & OP, 0);
}

#[test]
fn sums_and_comparisons_set_the_status() {
    // AI R1,1 with the largest number, and with -1.
    for (from, want) in [(0x7FFF, LGT | OV), (0xFFFF, EQ | C), (0x0001, LGT | AGT)] {
        let (mut cpu, mut b) = bench(Variant::Tms9995, &[0x0201, from, 0x0221, 1]);
        cpu.step(&mut b);
        cpu.step(&mut b);
        assert_eq!(cpu.st, want, "{from:04X}");
    }
}

#[test]
fn a_left_shift_overflows_when_the_sign_changes_on_the_way() {
    for (from, over) in [(0x2000, false), (0x4000, true), (0xC000, false), (0xA000, true)] {
        let (mut cpu, mut b) = bench(Variant::Tms9980a, &[0x0201, from, 0x0A11]);
        cpu.step(&mut b);
        cpu.step(&mut b);
        assert_eq!((register(&b, 1), cpu.st & OV != 0), (from << 1, over), "{from:04X}");
    }
}

#[test]
fn an_interrupt_changes_the_workspace_and_rtwp_comes_back() {
    let (mut cpu, mut b) = bench(Variant::Tms9980a, &[0x0300, 4, 0x1000, 0x1000]);
    // Level 2 has its vector at 8; RTWP is at >300.
    b.ram[8..12].copy_from_slice(&[0x02, 0x80, 0x03, 0x00]);
    b.ram[0x300..0x302].copy_from_slice(&[0x03, 0x80]);
    b.level = 2;
    cpu.step(&mut b);
    cpu.step(&mut b);
    assert_eq!((cpu.wp, cpu.pc, cpu.st), (0x280, 0x300, 1));
    b.level = NONE;
    cpu.step(&mut b);
    assert_eq!((cpu.wp, cpu.pc, cpu.st), (0x200, 0x104, 4));
}

#[test]
fn the_crus_bits_go_out_lowest_first() {
    // LI R12,>0020; LI R1,>0500; LDCR R1,3; SBO 4.
    let (mut cpu, mut b) =
        bench(Variant::Tms9995, &[0x020C, 0x0020, 0x0201, 0x0500, 0x30C1, 0x1D04]);
    (0..4).for_each(|_| cpu.step(&mut b));
    assert_eq!(b.bits, [(0x10, true), (0x11, false), (0x12, true), (0x14, true)]);
}

#[test]
fn products_and_quotients_take_two_registers() {
    // LI R1,>1234; LI R2,>0100; MPY R1,R2; DIV R1,R2.
    let program = [0x0201, 0x1234, 0x0202, 0x0100, 0x3881, 0x3C81];
    let (mut cpu, mut b) = bench(Variant::Tms9980a, &program);
    (0..3).for_each(|_| cpu.step(&mut b));
    assert_eq!((register(&b, 2), register(&b, 3)), (0x12, 0x3400));
    cpu.step(&mut b);
    assert_eq!((register(&b, 2), register(&b, 3), cpu.st & OV), (0x100, 0, 0));
}

#[test]
fn the_tms9980a_takes_two_more_cycles_for_each_word() {
    // A R1,R2 has 14 cycles on the TMS9900 and reaches four words.
    let (mut cpu, mut b) = bench(Variant::Tms9980a, &[0xA081]);
    let before = cpu.cycles();
    cpu.step(&mut b);
    assert_eq!(cpu.cycles() - before, 22);
}

#[test]
fn the_tms9995_has_ram_inside() {
    // LWPI >F000; LI R1,>ABCD; MOV @>F002,@>0300.
    let program = [0x02E0, 0xF000, 0x0201, 0xABCD, 0xC820, 0xF002, 0x0300];
    let (mut cpu, mut b) = bench(Variant::Tms9995, &program);
    (0..3).for_each(|_| cpu.step(&mut b));
    assert_eq!((&b.ram[0x300..0x302], b.ram[0xF002]), (&[0xAB, 0xCD][..], 0));
}

#[test]
fn the_saved_layout_is_the_first_one() {
    let (mut cpu, _) = bench(Variant::Tms9995, &[]);
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let mut back = Cpu::new(Variant::Tms9995);
    back.state(&mut StateIo::load(io.into_bytes()));
    assert_eq!(cpu, back);
    let mut probe = StateIo::probe();
    cpu.state(&mut probe);
    assert_eq!(probe.shape_hash(), 0xDE6C_32A9_1315_469A);
}
