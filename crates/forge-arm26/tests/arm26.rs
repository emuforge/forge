//! The processor against what the data sheets say, on programs written here as words.

use forge_arm26::{Arm26, Bus, FLAG_C, FLAG_F, FLAG_I, FLAG_N, FLAG_V, FLAG_Z, Timing, mode};
use forge_state::{StateIo, Stateful};

struct Ram {
    words: Vec<u32>,
    irq: bool,
    pure: bool,
}

impl Ram {
    fn new(program: &[u32]) -> Self {
        let mut words = vec![0; 0x1000];
        words[..program.len()].copy_from_slice(program);
        Self { words, irq: false, pure: true }
    }
}

impl Bus for Ram {
    fn read32(&mut self, addr: u32, _: u64) -> u32 {
        self.words[(addr as usize >> 2) & 0xFFF]
    }
    fn read8(&mut self, addr: u32, _: u64) -> u8 {
        self.words[(addr as usize >> 2) & 0xFFF].to_le_bytes()[addr as usize & 3]
    }
    fn write32(&mut self, addr: u32, val: u32, _: u64) {
        self.words[(addr as usize >> 2) & 0xFFF] = val;
    }
    fn write8(&mut self, addr: u32, val: u8, _: u64) {
        let w = &mut self.words[(addr as usize >> 2) & 0xFFF];
        let mut b = w.to_le_bytes();
        b[addr as usize & 3] = val;
        *w = u32::from_le_bytes(b);
    }
    fn irq(&self) -> bool {
        self.irq
    }
    fn irq_taken(&mut self) {
        self.irq = false;
    }
    fn read_is_pure(&self, _: u32) -> bool {
        self.pure
    }
}

/// Runs `program` for as many steps as it has words, from `setup`'s registers.
fn ran(program: &[u32], setup: impl Fn(&mut Arm26)) -> (Arm26, Ram) {
    let (mut cpu, mut ram) = (Arm26::default(), Ram::new(program));
    setup(&mut cpu);
    for _ in 0..program.len() {
        cpu.step(&mut ram);
    }
    (cpu, ram)
}

/// The clocks that the one instruction `op` takes with S, N and I cycles of 1, 100 and 250.
fn clocks(op: u32, setup: impl Fn(&mut Arm26)) -> u64 {
    let mut cpu =
        Arm26::new(Timing { s: 1, n: 100, i: 250, interrupt: 3, multiply: 16, status: 1 });
    setup(&mut cpu);
    cpu.step(&mut Ram::new(&[op]));
    cpu.cycles()
}

const FLAGS: u32 = FLAG_N | FLAG_Z | FLAG_C | FLAG_V;

#[test]
fn r15_reads_eight_ahead_with_the_status_bits_only_as_the_second_operand() {
    // MOV R0,R15; ADD R1,R15,#0
    let (cpu, _) = ran(&[0xE1A0_000F, 0xE28F_1000], |_| {});
    assert_eq!(cpu.r[0], 8 | FLAG_I | FLAG_F | mode::SVC);
    assert_eq!(cpu.r[1], 12);
}

#[test]
fn r15_is_twelve_ahead_when_stored_or_beside_a_shift_by_register() {
    // STR R15,[R1]; ADD R2,R15,R3,LSL R4
    let (cpu, ram) = ran(&[0xE581_F000, 0xE08F_2413], |c| c.r[1] = 0x100);
    assert_eq!(ram.words[0x40], 12 | FLAG_I | FLAG_F | mode::SVC);
    assert_eq!(cpu.r[2], 16);
}

#[test]
fn a_move_to_r15_restores_the_status_bits_only_with_s() {
    let set = |c: &mut Arm26| c.r[14] = 0x200 | FLAG_Z | FLAG_C | mode::IRQ;
    let (cpu, _) = ran(&[0xE1A0_F00E], set); // MOV PC,R14
    assert_eq!(cpu.r15(), 0x200 | FLAG_I | FLAG_F | mode::SVC);
    let (cpu, _) = ran(&[0xE1B0_F00E], set); // MOVS PC,R14
    assert_eq!(cpu.r15(), 0x200 | FLAG_Z | FLAG_C | mode::IRQ);
}

#[test]
fn teqp_sets_the_status_bits_and_goes_on_and_user_mode_changes_only_the_flags() {
    // TEQP R15,#0 (user mode, interrupts on); MOV R0,R0; TEQP R15,#&08000003|flags
    let (cpu, _) = ran(&[0xE33F_F000, 0xE1A0_0000], |_| {});
    assert_eq!(cpu.r15(), 8);
    let (cpu, _) = ran(&[0xE33F_F000, 0xE33F_F4F8], |_| {});
    assert_eq!(cpu.r15(), 8 | FLAGS);
}

#[test]
fn each_mode_has_its_own_stack_and_link_and_fiq_its_own_r8_to_r12() {
    // TEQP R15,#mode, MOV R13,#n and MOV R8,#n in IRQ, FIQ and back in supervisor mode.
    let (cpu, _) =
        ran(&[0xE33F_F002, 0xE3A0_D022, 0xE33F_F001, 0xE3A0_D011, 0xE3A0_8088, 0xE33F_F003], |c| {
            c.r[13] = 0x33;
            c.r[8] = 8;
        });
    assert_eq!((cpu.r[13], cpu.r[8]), (0x33, 8));
}

#[test]
fn arithmetic_sets_carry_and_overflow_as_the_data_sheet_says() {
    let sub = |a, b| {
        let (cpu, _) = ran(&[0xE050_2001], |c| (c.r[0], c.r[1]) = (a, b)); // SUBS R2,R0,R1
        (cpu.r[2], cpu.psr & FLAGS)
    };
    assert_eq!(sub(5, 5), (0, FLAG_Z | FLAG_C));
    assert_eq!(sub(4, 5), (u32::MAX, FLAG_N));
    assert_eq!(sub(0x8000_0000, 1), (0x7FFF_FFFF, FLAG_C | FLAG_V));
    let (cpu, _) = ran(&[0xE090_2001], |c| (c.r[0], c.r[1]) = (0x7FFF_FFFF, 1)); // ADDS
    assert_eq!((cpu.r[2], cpu.psr & FLAGS), (0x8000_0000, FLAG_N | FLAG_V));
    // SUBS R2,R0,R1 borrows, then SBC R3,R0,R1 takes the borrow in.
    let (cpu, _) = ran(&[0xE050_2001, 0xE0C0_3001], |c| (c.r[0], c.r[1]) = (4, 5));
    assert_eq!(cpu.r[3], -2i32 as u32);
}

#[test]
fn shifts_by_32_and_more_and_rrx_give_the_right_value_and_carry() {
    let movs = |op: u32, v: u32, n: u32| {
        let (cpu, _) = ran(&[op], |c| (c.r[1], c.r[2]) = (v, n));
        (cpu.r[0], cpu.psr & FLAG_C != 0)
    };
    let (lsl, lsr, asr, ror) = (0xE1B0_0211, 0xE1B0_0231, 0xE1B0_0251, 0xE1B0_0271);
    assert_eq!(movs(lsl, 1, 32), (0, true));
    assert_eq!(movs(lsl, 1, 33), (0, false));
    assert_eq!(movs(lsr, 0x8000_0000, 32), (0, true));
    assert_eq!(movs(asr, 0x8000_0000, 200), (u32::MAX, true));
    assert_eq!(movs(ror, 0x8000_0001, 32), (0x8000_0001, true));
    assert_eq!(movs(ror, 0x0000_0001, 33), (0x8000_0000, true));
    assert_eq!(movs(0xE1B0_0021, 0x8000_0000, 0), (0, true)); // LSR #32
    assert_eq!(movs(0xE1B0_0061, 3, 0), (1, true)); // RRX
}

#[test]
fn a_word_off_its_boundary_comes_rotated() {
    let (cpu, _) = ran(&[0xE591_0000], |c| c.r[1] = 1); // LDR R0,[R1]
    assert_eq!(cpu.r[0], 0xE591_0000u32.rotate_right(8));
}

#[test]
fn post_indexing_and_write_back_move_the_base_and_a_loaded_base_wins() {
    // STRB R0,[R1],#1; LDR R2,[R1,#3]!; LDR R3,[R3],#4
    let (cpu, ram) = ran(&[0xE4C1_0001, 0xE5B1_2003, 0xE493_3004], |c| {
        (c.r[0], c.r[1], c.r[3]) = (0xAB, 0x100, 0);
    });
    assert_eq!(ram.words[0x40], 0xAB);
    assert_eq!((cpu.r[1], cpu.r[2], cpu.r[3]), (0x104, 0, 0xE4C1_0001));
}

#[test]
fn block_transfers_go_upwards_in_memory_in_all_four_ways() {
    for (op, at, after) in [
        (0xE8A0_0006u32, 0x200, 0x208), // STMIA R0!,{R1,R2}
        (0xE9A0_0006, 0x204, 0x208),    // STMIB
        (0xE820_0006, 0x1FC, 0x1F8),    // STMDA
        (0xE920_0006, 0x1F8, 0x1F8),    // STMDB
    ] {
        let (cpu, ram) = ran(&[op], |c| (c.r[0], c.r[1], c.r[2]) = (0x200, 11, 22));
        assert_eq!((cpu.r[0], ram.words[at / 4], ram.words[at / 4 + 1]), (after, 11, 22));
    }
}

#[test]
fn a_stored_base_is_the_old_one_only_when_it_is_the_first() {
    let (_, ram) = ran(&[0xE8A1_0006], |c| (c.r[1], c.r[2]) = (0x200, 2)); // STMIA R1!,{R1,R2}
    assert_eq!(ram.words[0x80], 0x200);
    let (_, ram) = ran(&[0xE8A2_0006], |c| (c.r[1], c.r[2]) = (1, 0x200)); // STMIA R2!,{R1,R2}
    assert_eq!(ram.words[0x81], 0x208);
}

#[test]
fn the_s_bit_moves_the_user_banks_stack_and_link() {
    // STMIA R0,{R13,R14}^ in supervisor mode stores the user mode's, which are 0.
    let (cpu, ram) = ran(&[0xE8C0_6000], |c| {
        (c.r[0], c.r[13], c.r[14]) = (0x200, 5, 6);
    });
    assert_eq!((ram.words[0x80], ram.words[0x81]), (0, 0));
    assert_eq!((cpu.r[13], cpu.r[14], cpu.mode()), (5, 6, mode::SVC));
}

#[test]
fn an_irq_is_taken_between_instructions_and_returns_with_the_flags() {
    // 0: MOVS R0,#0 ... 18: SUBS PC,R14,#4
    let mut program = [0xE1A0_0000u32; 8];
    program[6] = 0xE25E_F004;
    let (mut cpu, mut ram) = (Arm26::default(), Ram::new(&program));
    (cpu.pc, cpu.psr) = (0x10, FLAG_Z | mode::USER);
    ram.irq = true;
    cpu.step(&mut ram);
    assert_eq!((cpu.pc, cpu.mode(), cpu.cycles()), (0x18, mode::IRQ, 3));
    assert_eq!((cpu.psr & FLAG_I != 0, cpu.r[14]), (true, 0x14 | FLAG_Z));
    cpu.step(&mut ram);
    assert_eq!(cpu.r15(), 0x10 | FLAG_Z);
}

#[test]
fn swi_and_undefined_instructions_trap_to_supervisor_mode() {
    for (op, at) in [(0xEF00_0000u32, 8), (0xEE00_0110, 4)] {
        let (cpu, _) = ran(&[op], |c| c.psr = FLAG_C | mode::USER);
        assert_eq!((cpu.pc, cpu.mode(), cpu.r[14]), (at, mode::SVC, 4 | FLAG_C));
    }
}

#[test]
fn each_instruction_takes_the_cycles_of_the_data_sheet() {
    let (s, n, i) = (1, 100, 250);
    let nop = |_: &mut Arm26| {};
    assert_eq!(clocks(0xE1A0_0000, nop), s);
    assert_eq!(clocks(0x01A0_0000, nop), s, "a condition that does not hold");
    assert_eq!(clocks(0xE1A0_0110, nop), s + i, "a shift by register");
    assert_eq!(clocks(0xE1A0_F000, nop), 2 * s + n, "a move to R15");
    assert_eq!(clocks(0xE33F_F003, nop), s, "TEQP");
    assert_eq!(clocks(0xEA00_0000, nop), 2 * s + n);
    assert_eq!(clocks(0xE590_0000, nop), s + n + i);
    assert_eq!(clocks(0xE590_F000, nop), 2 * s + 2 * n + i);
    assert_eq!(clocks(0xE580_0000, nop), 2 * n);
    assert_eq!(clocks(0xE890_000E, nop), 3 * s + n + i);
    assert_eq!(clocks(0xE880_000E, nop), 2 * s + 2 * n);
    assert_eq!(clocks(0xE101_0090, nop), s + 2 * n + i, "SWP");
    assert_eq!(clocks(0xEF00_0000, nop), 2 * s + n);
    for (rs, m) in [(0, 1), (1, 1), (2, 2), (7, 2), (8, 3), (0x1FFF_FFFF, 15), (u32::MAX, 16)] {
        assert_eq!(clocks(0xE000_0291, |c| c.r[2] = rs), s + m * i, "MUL by {rs:#x}");
    }
}

/// A coprocessor 0 whose register 3 is what was last sent to its register 0, plus one.
struct Adder(Ram, u32);

impl Bus for Adder {
    fn read32(&mut self, addr: u32, now: u64) -> u32 {
        self.0.read32(addr, now)
    }
    fn read8(&mut self, addr: u32, now: u64) -> u8 {
        self.0.read8(addr, now)
    }
    fn write32(&mut self, addr: u32, val: u32, now: u64) {
        self.0.write32(addr, val, now);
    }
    fn write8(&mut self, addr: u32, val: u8, now: u64) {
        self.0.write8(addr, val, now);
    }
    fn coprocessor(&mut self, op: u32, val: u32) -> Option<(u32, u8)> {
        if op >> 8 & 15 != 0 {
            return None;
        }
        match (op >> 4 & 1, op >> 20 & 1) {
            (0, _) => self.1 += 1,
            (_, 0) => self.1 = val,
            _ => {}
        }
        Some((self.1, 2))
    }
}

#[test]
fn a_coprocessor_takes_and_gives_registers_and_others_trap() {
    // MCR p0,0,R6,c0,c0; CDP p0,0,c0,c0,c0; MRC p0,0,R7,c3,c3; CDP p1
    let mut bus = Adder(Ram::new(&[0xEE00_6010, 0xEE00_0000, 0xEE13_7013, 0xEE00_0100]), 0);
    let mut cpu = Arm26::default();
    cpu.r[6] = 41;
    for _ in 0..3 {
        cpu.step(&mut bus);
    }
    assert_eq!((cpu.r[7], cpu.pc, cpu.cycles()), (42, 12, 6));
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 4);
}

/// `LDR R0,[R1]; CMP R0,#0; BEQ` back: a wait for memory to change.
const WAIT: [u32; 3] = [0xE591_0000, 0xE350_0000, 0x0AFF_FFFC];

#[test]
fn a_wait_is_passed_with_the_same_state_as_running_it() {
    for until in 1000..1020 {
        let states = [true, false].map(|skip| {
            let (mut cpu, mut ram) = (Arm26::default(), Ram::new(&WAIT));
            cpu.r[1] = 0x100;
            cpu.set_idle_skip(skip);
            cpu.run(&mut ram, until);
            cpu.run(&mut ram, until + 777);
            ram.words[0x40] = 1;
            cpu.run(&mut ram, until + 790);
            cpu
        });
        assert_eq!(states[0], states[1], "until {until}");
        assert!(states[0].pc >= 12);
    }
}

#[test]
fn a_loop_that_counts_or_reads_a_port_is_not_passed() {
    let count = [0xE280_0001, 0xE350_0C01, 0x1AFF_FFFC]; // ADD R0,#1; CMP R0,#&100; BNE
    for (program, pure) in [(count, true), (WAIT, false)] {
        let (mut cpu, mut ram) = (Arm26::default(), Ram::new(&program));
        ram.pure = pure;
        let mut plain = cpu.clone();
        plain.set_idle_skip(false);
        cpu.r[1] = 0x100;
        plain.r[1] = 0x100;
        cpu.run(&mut ram, 900);
        plain.run(&mut ram, 900);
        assert_eq!(cpu, plain);
    }
}

#[test]
fn a_savestate_holds_the_whole_processor_in_this_layout() {
    let (mut cpu, _) = ran(&[0xE33F_F001, 0xE3A0_8088, 0xE3A0_D011], |c| c.r[13] = 7);
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let saved = io.into_bytes();
    let mut other = Arm26::default();
    let mut io = StateIo::load(saved.clone());
    other.state(&mut io);
    assert_eq!(io.failed(), None);
    assert_eq!((other.r, other.r15(), other.cycles()), (cpu.r, cpu.r15(), cpu.cycles()));
    let mut io = StateIo::save();
    other.state(&mut io);
    assert_eq!(io.into_bytes(), saved);
    let mut io = StateIo::probe();
    cpu.state(&mut io);
    // 15 registers, the PC and the status, the banked ones and the 64-bit cycle count.
    assert_eq!(io.shape(), format!("AR26v1{{{}8,}}", "4,".repeat(15 + 2 + 8 + 5)));
}

#[test]
fn a_jump_through_a_table_drops_the_low_bits_or_rounds_up_where_it_is_told_to() {
    // LDR R15,[R0]; the table's word is 10E.
    let program = [0xE590_F000, 0x10E];
    for (up, to) in [(false, 0x10C), (true, 0x110)] {
        let mut cpu = Arm26::default();
        cpu.r[0] = 4;
        cpu.set_round_up_jumps(up);
        cpu.step(&mut Ram::new(&program));
        assert_eq!(cpu.pc, to);
    }
}

#[test]
fn a_wait_that_counts_its_turns_is_passed_with_the_count() {
    // ADD R2,R2,#8; SUB R3,R3,#1; LDR R1,[R4]; TEQ R1,R0; BEQ, as Data East's games wait.
    let wait = [0xE282_2008, 0xE243_3001, 0xE594_1000, 0xE131_0000, 0x0AFF_FFFA];
    // The same with the count in what is compared: ADD R0,R0,#8, which is no wait.
    let uses = [0xE280_0008, 0xE243_3001, 0xE594_1000, 0xE131_0000, 0x1AFF_FFFA];
    for program in [wait, uses] {
        for until in [50, 1_000, 99_991] {
            let states = [true, false].map(|skip| {
                let (mut cpu, mut ram) = (Arm26::default(), Ram::new(&program));
                cpu.r[4] = 0x100;
                ram.words[0x40] = if program == uses { 0x4000 } else { 0 };
                cpu.set_idle_skip(skip);
                cpu.run(&mut ram, until);
                ram.words[0x40] = 1;
                cpu.run(&mut ram, until + 9);
                cpu
            });
            assert_eq!(states[0], states[1], "until {until}");
        }
    }
}
