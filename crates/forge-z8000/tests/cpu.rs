//! The processor runs short programs as the manual describes its instructions.

use forge_state::{StateIo, Stateful};
use forge_z8000::{Bus, C, Cpu, DA, NVIE, PV, S, SYSTEM, Z};

struct Ram(Vec<u8>);

impl Ram {
    /// A machine with `program` at address 0x100, started in system mode.
    fn with(program: &[u16]) -> (Self, Cpu) {
        let mut ram = Self(vec![0; 0x10000]);
        ram.put(2, &[SYSTEM, 0x100]);
        ram.put(0x100, program);
        let mut cpu = Cpu::new();
        cpu.reset(&mut ram);
        cpu.r[15] = 0x8000;
        (ram, cpu)
    }

    fn put(&mut self, at: usize, words: &[u16]) {
        for (i, w) in words.iter().enumerate() {
            self.0[at + 2 * i..][..2].copy_from_slice(&w.to_be_bytes());
        }
    }

    fn word(&self, at: usize) -> u16 {
        u16::from_be_bytes([self.0[at], self.0[at + 1]])
    }
}

impl Bus for Ram {
    fn fetch(&mut self, a: u16, _: u64) -> u16 {
        self.word(usize::from(a))
    }
    fn read_word(&mut self, a: u16, _: u64) -> u16 {
        self.word(usize::from(a))
    }
    fn write_word(&mut self, a: u16, v: u16, _: u64) {
        self.put(usize::from(a), &[v]);
    }
    fn write_byte(&mut self, a: u16, v: u8, _: u64) {
        self.0[usize::from(a)] = v;
    }
    fn plain(&self, _: u16) -> bool {
        true
    }
}

/// Runs `steps` instructions of `program` after `set`.
fn run(program: &[u16], steps: usize, set: impl FnOnce(&mut Cpu, &mut Ram)) -> (Cpu, Ram) {
    let (mut ram, mut cpu) = Ram::with(program);
    set(&mut cpu, &mut ram);
    for _ in 0..steps {
        cpu.step(&mut ram);
    }
    (cpu, ram)
}

const ARITHMETIC: u16 = C | Z | S | PV;

#[test]
fn a_reset_loads_the_status_and_the_program_counter() {
    let (_, cpu) = Ram::with(&[]);
    assert_eq!((cpu.pc, cpu.fcw(), cpu.r[15]), (0x100, SYSTEM, 0x8000));
}

#[test]
fn addition_and_subtraction_set_the_four_flags() {
    // ADD R1, #0x7FFF; SUB R1, R1; CP R2, #1
    let (cpu, _) = run(&[0x0101, 0x7FFF], 1, |c, _| c.r[1] = 1);
    assert_eq!((cpu.r[1], cpu.fcw() & ARITHMETIC, cpu.cycles()), (0x8000, S | PV, 7));
    let (cpu, _) = run(&[0x8311], 1, |c, _| c.r[1] = 5);
    assert_eq!((cpu.r[1], cpu.fcw() & ARITHMETIC, cpu.cycles()), (0, Z, 4));
    let (cpu, _) = run(&[0x0B02, 1], 1, |_, _| ());
    assert_eq!((cpu.r[2], cpu.fcw() & ARITHMETIC), (0, C | S));
}

#[test]
fn byte_registers_are_the_halves_of_the_first_eight() {
    // LDB RH1, #0x12; LDB RL1, #0x34; ADDB RH1, RL1
    let (cpu, _) = run(&[0xC112, 0xC934, 0x8091], 3, |_, _| ());
    assert_eq!(cpu.r[1], 0x4634);
}

#[test]
fn a_decimal_adjust_follows_the_operation_before_it() {
    // ADDB RL0, RL1; DAB RL0
    let (cpu, _) = run(&[0x8098, 0xB080], 2, |c, _| (c.r[0], c.r[1]) = (0x58, 0x67));
    assert_eq!((cpu.r[0], cpu.fcw() & C), (0x25, C));
    // A half carry alone adds 6: 29 and 37 are 66.
    let (cpu, _) = run(&[0x8098, 0xB080], 2, |c, _| (c.r[0], c.r[1]) = (0x29, 0x37));
    assert_eq!((cpu.r[0], cpu.fcw() & C), (0x66, 0));
    // SUBB RL0, RL1; DAB RL0
    let (cpu, _) = run(&[0x8298, 0xB080], 2, |c, _| (c.r[0], c.r[1]) = (0x25, 0x67));
    assert_eq!((cpu.r[0], cpu.fcw() & (C | DA)), (0x58, C | DA));
}

#[test]
fn products_and_quotients_fill_register_pairs() {
    // MULT RR2, R4; DIV RR2, R4
    let (cpu, _) = run(&[0x9942], 1, |c, _| (c.r[3], c.r[4]) = (300, (-7i16) as u16));
    assert_eq!(u32::from(cpu.r[2]) << 16 | u32::from(cpu.r[3]), (-2100i32) as u32);
    let (cpu, _) = run(&[0x9B42], 1, |c, _| {
        (c.r[2], c.r[3], c.r[4]) = (0xFFFF, (-2101i16) as u16, 300);
    });
    assert_eq!((cpu.r[2] as i16, cpu.r[3] as i16), (-1, -7));
    // Division by zero leaves the registers and sets Z and P/V.
    let (cpu, _) = run(&[0x9B42], 1, |c, _| c.r[3] = 9);
    assert_eq!((cpu.r[3], cpu.fcw() & ARITHMETIC), (9, Z | PV));
}

#[test]
fn shifts_go_left_for_positive_counts_and_right_for_negative_ones() {
    // SLA R1, #2; SRA R1, #2; SRL R1, #4; SLLL RR2, #8
    let (cpu, _) = run(&[0xB319, 2], 1, |c, _| c.r[1] = 0x3001);
    assert_eq!((cpu.r[1], cpu.fcw() & (C | PV)), (0xC004, PV));
    let (cpu, _) = run(&[0xB319, 0xFFFE], 1, |c, _| c.r[1] = 0x8006);
    assert_eq!((cpu.r[1], cpu.fcw() & (C | PV)), (0xE001, C));
    let (cpu, _) = run(&[0xB311, 0xFFFC], 1, |c, _| c.r[1] = 0x8006);
    assert_eq!(cpu.r[1], 0x0800);
    let (cpu, _) = run(&[0xB325, 8], 1, |c, _| (c.r[2], c.r[3]) = (0x0012, 0x3456));
    assert_eq!((cpu.r[2], cpu.r[3]), (0x1234, 0x5600));
}

#[test]
fn jumps_go_by_words_from_the_next_instruction() {
    // JR +2 words; CALR back; DJNZ R1
    let (cpu, _) = run(&[0xE802], 1, |_, _| ());
    assert_eq!(cpu.pc, 0x106);
    let (cpu, ram) = run(&[0xD002], 1, |_, _| ());
    assert_eq!((cpu.pc, ram.word(0x7FFE)), (0xFE, 0x102));
    let (cpu, _) = run(&[0xF181], 2, |c, _| c.r[1] = 2);
    assert_eq!((cpu.pc, cpu.r[1]), (0x102, 0));
}

#[test]
fn a_block_move_ends_with_its_count_at_zero() {
    // LDIR @R2, @R1, R3
    let (cpu, ram) = run(&[0xBB11, 0x0320], 3, |c, m| {
        (c.r[1], c.r[2], c.r[3]) = (0x200, 0x300, 3);
        m.put(0x200, &[1, 2, 3]);
    });
    assert_eq!((ram.word(0x300), ram.word(0x304), cpu.r[3]), (1, 3, 0));
    assert_eq!((cpu.pc, cpu.cycles(), cpu.fcw() & PV), (0x104, 11 + 27, PV));
}

#[test]
fn a_whole_run_and_single_turns_of_a_block_are_the_same() {
    let program = [0xBB11, 0x0320, 0xE8FF];
    let set = |c: &mut Cpu| (c.r[1], c.r[2], c.r[3]) = (0x200, 0x300, 40);
    let (mut a, mut x) = Ram::with(&program);
    set(&mut x);
    x.run(&mut a, 600);
    let (mut b, mut y) = Ram::with(&program);
    set(&mut y);
    while y.cycles() < 600 {
        y.step(&mut b);
    }
    assert_eq!((x.r, x.cycles(), a.0), (y.r, y.cycles(), b.0));
}

#[test]
fn an_interrupt_saves_the_status_and_returns() {
    // EI NVI; NOP; NOP, and the handler: IRET
    let (mut ram, mut cpu) = Ram::with(&[0x7C06, 0x8D07, 0x8D07]);
    cpu.psap = 0x400;
    ram.put(0x418, &[SYSTEM, 0x500]);
    ram.put(0x500, &[0x7B00]);
    cpu.set_nvi(true);
    cpu.step(&mut ram);
    assert_eq!(cpu.fcw() & NVIE, NVIE);
    cpu.step(&mut ram);
    cpu.set_nvi(false);
    assert_eq!((cpu.pc, cpu.fcw(), cpu.r[15]), (0x500, SYSTEM, 0x7FFA));
    assert_eq!((ram.word(0x7FFE), ram.word(0x7FFC)), (0x102, SYSTEM | NVIE));
    cpu.step(&mut ram);
    assert_eq!((cpu.pc, cpu.fcw(), cpu.r[15]), (0x102, SYSTEM | NVIE, 0x8000));
}

#[test]
fn normal_mode_has_its_own_stack_and_traps_on_privileged_instructions() {
    // HALT in normal mode
    let (mut ram, mut cpu) = Ram::with(&[0x7A00]);
    ram.put(0x8, &[SYSTEM, 0x600]);
    cpu.other_sp = 0x9000;
    cpu.set_fcw(0);
    assert_eq!(cpu.r[15], 0x9000);
    cpu.step(&mut ram);
    assert_eq!((cpu.pc, cpu.r[15], ram.word(0x7FFA)), (0x600, 0x7FFA, 0x7A00));
}

#[test]
fn a_passed_wait_ends_as_if_it_had_run() {
    // TEST 0x2000; JR Z, -4 words
    let program = [0x4D04, 0x2000, 0xE6FD, 0xE8FF];
    let (mut a, mut x) = Ram::with(&program);
    let (mut b, mut y) = Ram::with(&program);
    y.set_plain(true);
    for until in [1000, 1003, 5000] {
        x.run(&mut a, until);
        y.run(&mut b, until);
        assert_eq!(x, y);
    }
    a.put(0x2000, &[1]);
    b.put(0x2000, &[1]);
    x.run(&mut a, 9000);
    y.run(&mut b, 9000);
    assert_eq!((x.pc, &x), (0x106, &y));
}

#[test]
fn a_savestate_holds_the_whole_processor() {
    let (mut ram, mut cpu) = Ram::with(&[0xBB11, 0x0320]);
    cpu.r[3] = 9;
    cpu.run(&mut ram, 30);
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let bytes = io.into_bytes();
    assert_eq!(bytes.len(), 16 + 32 + 10 + 2 + 2 + 8);
    let mut other = Cpu::new();
    let mut io = StateIo::load(bytes);
    other.state(&mut io);
    assert!(io.failed().is_none());
    cpu.run(&mut ram, 500);
    let mut again = ram.0.clone();
    std::mem::swap(&mut ram.0, &mut again);
    other.run(&mut ram, 500);
    assert_eq!(other, cpu);
}
