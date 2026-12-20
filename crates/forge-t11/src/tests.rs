use crate::{Bus, C, Cpu, N, PRIORITY, T, V, Z};
use forge_state::{StateIo, Stateful};

struct Machine {
    memory: Vec<u8>,
    lines: u8,
}

impl Bus for Machine {
    fn read_word(&mut self, a: u16, _at: u64) -> u16 {
        assert_eq!(a & 1, 0);
        let a = usize::from(a);
        u16::from_le_bytes([self.memory[a], self.memory[a + 1]])
    }
    fn write_word(&mut self, a: u16, v: u16, _at: u64) {
        assert_eq!(a & 1, 0);
        self.memory[usize::from(a)..][..2].copy_from_slice(&v.to_le_bytes());
    }
    fn write_byte(&mut self, a: u16, v: u8, _at: u64) {
        self.memory[usize::from(a)] = v;
    }
    fn interrupts(&mut self, _at: u64) -> u8 {
        self.lines
    }
}

/// A processor that starts at 100000 (octal), with `program` there.
fn machine(program: &[u16]) -> (Cpu, Machine) {
    let mut m = Machine { memory: vec![0; 0x1_0000], lines: 0 };
    for (i, &w) in program.iter().enumerate() {
        m.write_word(0x8000 + 2 * i as u16, w, 0);
    }
    (Cpu::new(0x36FF), m)
}

/// Runs one instruction with R0 = `r0`, R1 = `r1` and the carry `c`: R1, the codes and the time.
fn one(opcode: u16, r0: u16, r1: u16, c: u8) -> (u16, u8, u64) {
    let (mut cpu, mut m) = machine(&[opcode]);
    cpu.r[0] = r0;
    cpu.r[1] = r1;
    cpu.psw |= c;
    cpu.step(&mut m);
    (cpu.r[1], cpu.psw & 15, cpu.cycles())
}

#[test]
fn the_mode_register_chooses_the_start_and_the_stack_is_at_376() {
    for (mode, start) in [(0x0000, 0o140000), (0x2000, 0o100000), (0xA000, 0), (0xE000, 0o172000)] {
        let cpu = Cpu::new(mode);
        assert_eq!((cpu.r[7], cpu.r[6], cpu.psw), (start, 0o376, PRIORITY));
    }
}

#[test]
fn arithmetic_sets_overflow_and_carry_as_signed_and_unsigned_numbers_do() {
    // ADD R0,R1.
    assert_eq!(one(0o060001, 1, 0x7FFF, 0), (0x8000, N | V, 12));
    assert_eq!(one(0o060001, 1, 0xFFFF, 0), (0, Z | C, 12));
    // SUB R0,R1: the destination less the source.
    assert_eq!(one(0o160001, 1, 0x8000, 0), (0x7FFF, V, 12));
    assert_eq!(one(0o160001, 2, 1, 0), (0xFFFF, N | C, 12));
    // CMP R0,R1: the source less the destination.
    assert_eq!(one(0o020001, 1, 2, 0), (2, N | C, 12));
    assert_eq!(one(0o120001, 0x0180, 0x0201, 0), (0x0201, V, 12));
}

#[test]
fn single_operands_give_their_condition_codes() {
    let word = |digits: u16, v, c| {
        let (r, codes, _) = one(digits << 6 | 1, 0, v, c);
        (r, codes)
    };
    assert_eq!(word(0o050, 5, C), (0, Z));
    assert_eq!(word(0o051, 0x00FF, 0), (0xFF00, N | C));
    assert_eq!(word(0o052, 0x7FFF, C), (0x8000, N | V | C));
    assert_eq!(word(0o053, 0x8000, 0), (0x7FFF, V));
    assert_eq!(word(0o054, 0x8000, 0), (0x8000, N | V | C));
    assert_eq!(word(0o055, 0xFFFF, C), (0, Z | C));
    assert_eq!(word(0o056, 0, C), (0xFFFF, N | C));
    assert_eq!(word(0o060, 1, C), (0x8000, N | C));
    assert_eq!(word(0o060, 1, 0), (0, Z | V | C));
    assert_eq!(word(0o061, 0x4000, 0), (0x8000, N | V));
    assert_eq!(word(0o062, 0x8001, 0), (0xC000, N | C));
    assert_eq!(word(0o063, 0xC000, 0), (0x8000, N | C));
    assert_eq!(word(0o003, 0x80FF, 0), (0xFF80, N));
    // Bytes leave the register's other half alone.
    assert_eq!(one(0o105201, 0, 0x12FF, 0), (0x1200, Z, 12));
    assert_eq!(one(0o106301, 0, 0x1280, 0), (0x1200, Z | V | C, 12));
}

#[test]
fn a_byte_moved_to_a_register_is_signed() {
    assert_eq!(one(0o110001, 0x0080, 0, 0), (0xFF80, N, 12));
    assert_eq!(one(0o110001, 0xFF7F, 0xFFFF, 0), (0x007F, 0, 12));
}

#[test]
fn operands_are_found_by_every_mode_and_each_adds_its_time() {
    // MOV source,(R5) for each mode of R1, then MOV R4,destination.
    let modes: [(u16, u64, u64, u16); 8] = [
        (0o01, 0, 0, 0x100),
        (0o11, 6, 9, 0x100),
        (0o21, 6, 9, 0x102),
        (0o31, 12, 15, 0x102),
        (0o41, 9, 12, 0x0FE),
        (0o51, 15, 18, 0x0FE),
        (0o61, 15, 18, 0x100),
        (0o71, 21, 24, 0x100),
    ];
    for (spec, read, write, after) in modes {
        let (mut cpu, mut m) = machine(&[0o010000 | spec << 6 | 5, 4]);
        cpu.r[1] = 0x100;
        for (a, v) in [(0xFE, 0x200), (0x100, 0x210), (0x104, 0x220)] {
            m.write_word(a, v, 0);
            m.write_word(v, v + 1, 0);
        }
        cpu.step(&mut m);
        let want = [0x100, 0x210, 0x210, 0x211, 0x200, 0x201, 0x220, 0x221];
        assert_eq!(cpu.r[5], want[usize::from(spec >> 3)], "{spec:o}");
        assert_eq!((cpu.r[1], cpu.cycles()), (after, 12 + read));

        let (mut cpu, mut m) = machine(&[0o010400 | spec, 4]);
        cpu.r[1] = 0x100;
        cpu.r[4] = 0xABCD;
        for (a, v) in [(0xFE, 0x200), (0x100, 0x210), (0x104, 0x220)] {
            m.write_word(a, v, 0);
        }
        cpu.step(&mut m);
        let at = [0, 0x100, 0x100, 0x210, 0xFE, 0x200, 0x104, 0x220][usize::from(spec >> 3)];
        assert_eq!(if at == 0 { cpu.r[1] } else { m.read_word(at, 0) }, 0xABCD, "{spec:o}");
        assert_eq!(cpu.cycles(), 12 + write);
    }
}

#[test]
fn bytes_step_by_one_but_on_the_stack_by_two() {
    let (mut cpu, mut m) = machine(&[0o112122, 0o112600]);
    (cpu.r[1], cpu.r[2], cpu.r[6]) = (0x101, 0x200, 0x300);
    m.memory[0x101] = 0x7E;
    cpu.step(&mut m);
    cpu.step(&mut m);
    assert_eq!((cpu.r[1], cpu.r[2], cpu.r[6], m.memory[0x200]), (0x102, 0x201, 0x302, 0x7E));
}

#[test]
fn jsr_links_a_register_and_rts_goes_back() {
    // JSR R5,@#110000 and there RTS R5.
    let (mut cpu, mut m) = machine(&[0o004537, 0o110000]);
    m.write_word(0o110000, 0o000205, 0);
    cpu.r[5] = 0x1234;
    cpu.step(&mut m);
    assert_eq!((cpu.r[7], cpu.r[5], cpu.cycles()), (0o110000, 0x8004, 30));
    cpu.step(&mut m);
    assert_eq!((cpu.r[7], cpu.r[5], cpu.r[6], cpu.cycles()), (0x8004, 0x1234, 0o376, 51));
}

#[test]
fn the_lines_choose_level_and_vector_and_rti_returns() {
    for (lines, level, vector) in [(8, 6, 0o114), (4, 5, 0o134), (2, 4, 0o64), (1, 4, 0o70)] {
        let (mut cpu, mut m) = machine(&[0o000240, 0o000240]);
        m.write_word(vector, 0x9000, 0);
        m.write_word(vector + 2, 0o340, 0);
        m.write_word(0x9000, 0o000002, 0);
        m.lines = lines;
        cpu.psw = level << 5;
        cpu.step(&mut m);
        assert_eq!(cpu.r[7], 0x8002, "its own level does not interrupt");
        cpu.psw = (level - 1) << 5 | C;
        cpu.step(&mut m);
        assert_eq!((cpu.r[7], cpu.psw, cpu.cycles()), (0x9000, PRIORITY, 18 + 114));
        cpu.step(&mut m);
        assert_eq!((cpu.r[7], cpu.psw, cpu.r[6]), (0x8002, (level - 1) << 5 | C, 0o376));
    }
}

#[test]
fn wait_stands_still_until_an_interrupt() {
    let (mut cpu, mut m) = machine(&[0o000001]);
    cpu.psw = 0;
    m.write_word(0o70, 0x9000, 0);
    cpu.run(&mut m, 1000);
    assert_eq!((cpu.r[7], cpu.cycles()), (0x8002, 1000));
    m.lines = 1;
    cpu.run(&mut m, 1001);
    assert_eq!(cpu.r[7], 0x9000);
}

#[test]
fn what_is_no_instruction_traps() {
    // MUL, JMP R1, EMT, TRAP, BPT, IOT.
    for (opcode, vector) in [
        (0o070001, 0o10),
        (0o000101, 4),
        (0o104001, 0o30),
        (0o104401, 0o34),
        (0o000003, 0o14),
        (0o000004, 0o20),
    ] {
        let (mut cpu, mut m) = machine(&[opcode]);
        m.write_word(vector, 0x9000, 0);
        cpu.step(&mut m);
        assert_eq!((cpu.r[7], m.read_word(cpu.r[6], 0)), (0x9000, 0x8002), "{opcode:o}");
    }
    let (mut cpu, mut m) = machine(&[0]);
    cpu.step(&mut m);
    assert_eq!(cpu.r[7], 0x8004, "HALT goes on at the restart address");
}

#[test]
fn the_trace_trap_comes_after_one_instruction() {
    // RTT to a status word with T, then an INC that runs before the trap.
    let (mut cpu, mut m) = machine(&[0o000006, 0o005201, 0o005201]);
    cpu.r[6] = 0x200;
    m.write_word(0x200, 0x8002, 0);
    m.write_word(0x202, u16::from(T), 0);
    m.write_word(0o14, 0x9000, 0);
    cpu.step(&mut m);
    cpu.step(&mut m);
    cpu.step(&mut m);
    assert_eq!((cpu.r[7], cpu.r[1], m.read_word(cpu.r[6], 0)), (0x9000, 1, 0x8004));
}

#[test]
fn a_savestate_brings_everything_back() {
    let (mut cpu, mut m) = machine(&[0o005201, 0o000777]);
    cpu.run(&mut m, 500);
    let mut save = StateIo::save();
    cpu.state(&mut save);
    let mut other = Cpu::new(0);
    let mut load = StateIo::load(save.into_bytes());
    other.state(&mut load);
    assert!(load.failed().is_none());
    assert_eq!(cpu, other);
}

#[test]
fn the_state_layout_is_the_recorded_one() {
    let mut io = StateIo::probe();
    Cpu::new(0).state(&mut io);
    assert_eq!(io.shape_hash(), 167224484479010855, "{}", io.shape());
}
