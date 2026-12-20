//! What NEC's manuals say of the instructions, the peripherals and the interrupts, with short
//! programs written here.

use forge_state::{StateIo, Stateful};

use crate::{Bus, Cpu, Port, flag, psw, reg};

/// 64 KiB of memory and what the pins did.
#[derive(Clone)]
struct Board {
    mem: Vec<u8>,
    pins: [u8; 5],
    written: Vec<(Port, u8)>,
    sent: Vec<(u8, u64)>,
    serial: u8,
    int2_every: u64,
    pure: bool,
}

impl Board {
    fn new(program: &[u8]) -> Self {
        let mut mem = vec![0; 0x1_0000];
        mem[..program.len()].copy_from_slice(program);
        Self {
            mem,
            pins: [0xFF; 5],
            written: Vec::new(),
            sent: Vec::new(),
            serial: 0,
            int2_every: 0,
            pure: true,
        }
    }

    fn at(mut self, addr: usize, bytes: &[u8]) -> Self {
        self.mem[addr..addr + bytes.len()].copy_from_slice(bytes);
        self
    }
}

impl Bus for Board {
    fn read(&mut self, addr: u16, _at: u64) -> u8 {
        self.mem[usize::from(addr)]
    }

    fn write(&mut self, addr: u16, val: u8, _at: u64) {
        self.mem[usize::from(addr)] = val;
    }

    fn read_port(&mut self, port: Port, _at: u64) -> u8 {
        self.pins[port as usize]
    }

    fn write_port(&mut self, port: Port, val: u8, _at: u64) {
        self.written.push((port, val));
    }

    fn serial_in(&mut self, _at: u64) -> bool {
        let bit = self.serial & 0x80 != 0;
        self.serial <<= 1;
        bit
    }

    fn serial_out(&mut self, val: u8, at: u64) {
        self.sent.push((val, at));
    }

    fn next_int2(&mut self, at: u64) -> u64 {
        match self.int2_every {
            0 => u64::MAX,
            n => (at / n + 1) * n,
        }
    }

    fn read_adc(&mut self, channel: u8) -> u8 {
        0x10 + channel
    }

    fn read_is_pure(&self, _addr: u16) -> bool {
        self.pure
    }
}

/// Runs `n` instructions of `program` from a reset with the stack at `4000`.
fn steps(program: &[u8], n: usize) -> (Cpu, Board) {
    steps_on(Board::new(program), n)
}

fn steps_on(mut board: Board, n: usize) -> (Cpu, Board) {
    let mut cpu = Cpu::new();
    cpu.sp = 0x4000;
    for _ in 0..n {
        cpu.step(&mut board);
    }
    (cpu, board)
}

#[test]
fn an_8_bit_sum_sets_zero_half_carry_and_carry() {
    // MVI A,F8; ADI A,08
    let (cpu, _) = steps(&[0x69, 0xF8, 0x46, 0x08], 2);
    assert_eq!((cpu.r[reg::A], cpu.psw), (0, psw::Z | psw::HC | psw::CY));
    assert_eq!(cpu.cycles(), 14);
    // MVI A,0F; ADI A,01
    let (cpu, _) = steps(&[0x69, 0x0F, 0x46, 0x01], 2);
    assert_eq!((cpu.r[reg::A], cpu.psw), (0x10, psw::HC));
}

#[test]
fn adinc_skips_the_next_instruction_when_nothing_carries() {
    // MVI A,n; ADINC A,1; MVI B,5
    let (cpu, _) = steps(&[0x69, 0x01, 0x26, 0x01, 0x6A, 0x05], 3);
    assert_eq!((cpu.r[reg::A], cpu.r[reg::B], cpu.pc), (2, 0, 6));
    let (cpu, _) = steps(&[0x69, 0xFF, 0x26, 0x01, 0x6A, 0x05], 3);
    assert_eq!((cpu.r[reg::A], cpu.r[reg::B], cpu.pc), (0, 5, 6));
}

#[test]
fn comparisons_skip_and_keep_the_accumulator() {
    // MVI A,n; op A,10; MVI B,1
    let skips = |op: u8, a: u8| {
        let (cpu, _) = steps(&[0x69, a, op, 0x10, 0x6A, 0x01], 3);
        assert_eq!(cpu.r[reg::A], a);
        cpu.r[reg::B] == 0
    };
    for a in [0x00, 0x0F, 0x10, 0x11, 0x30, 0xFF] {
        assert_eq!(skips(0x27, a), a > 0x10, "GTI {a:02x}");
        assert_eq!(skips(0x37, a), a < 0x10, "LTI {a:02x}");
        assert_eq!(skips(0x47, a), a & 0x10 != 0, "ONI {a:02x}");
        assert_eq!(skips(0x57, a), a & 0x10 == 0, "OFFI {a:02x}");
        assert_eq!(skips(0x67, a), a != 0x10, "NEI {a:02x}");
        assert_eq!(skips(0x77, a), a == 0x10, "EQI {a:02x}");
    }
}

#[test]
fn a_skipped_instruction_is_passed_whole_and_takes_its_fetch_time() {
    // SK Z after XRA A,A; then an instruction of each length; NOP.
    for (skipped, states) in [
        (&[0x00][..], 4),
        (&[0x6A, 0x01], 7),
        (&[0x14, 0x34, 0x12], 10),
        (&[0x60, 0xC1], 8),
        (&[0x74, 0x41, 0x12], 11),
        (&[0x70, 0x68, 0x34, 0x12], 14),
    ] {
        let mut program = vec![0x60, 0x91, 0x48, 0x0C];
        program.extend(skipped);
        let (mut cpu, mut board) = steps(&program, 2);
        assert!(cpu.psw & psw::SK != 0);
        let before = cpu.cycles();
        cpu.step(&mut board);
        assert_eq!(usize::from(cpu.pc), program.len(), "{skipped:02x?}");
        assert_eq!(cpu.cycles() - before, states, "{skipped:02x?}");
        assert_eq!((cpu.psw & psw::SK, cpu.pair(1)), (0, 0));
    }
}

#[test]
fn only_the_first_of_a_row_of_equal_loads_counts() {
    // MVI A,1; MVI A,2; MVI A,3
    let (cpu, _) = steps(&[0x69, 1, 0x69, 2, 0x69, 3], 3);
    assert_eq!((cpu.r[reg::A], cpu.pc, cpu.cycles()), (1, 6, 21));
    // LXI H,1234; MVI L,9; LXI H,5678
    let (cpu, _) = steps(&[0x34, 0x34, 0x12, 0x6F, 9, 0x34, 0x78, 0x56], 3);
    assert_eq!((cpu.pair(3), cpu.pc), (0x1234, 8));
    // MVI A,1; NOP; MVI A,2
    let (cpu, _) = steps(&[0x69, 1, 0x00, 0x69, 2], 3);
    assert_eq!(cpu.r[reg::A], 2);
}

#[test]
fn daa_corrects_every_sum_of_two_packed_decimals() {
    let bcd = |n: u8| ((n / 10) << 4) | (n % 10);
    for x in 0..100 {
        for y in 0..100 {
            // MVI A,x; ADI A,y; DAA
            let (cpu, _) = steps(&[0x69, bcd(x), 0x46, bcd(y), 0x61], 3);
            let sum = x + y;
            assert_eq!(cpu.r[reg::A], bcd(sum % 100), "{x}+{y}");
            assert_eq!(cpu.psw & psw::CY != 0, sum >= 100, "{x}+{y}");
        }
    }
}

#[test]
fn mul_and_div_work_on_the_extended_accumulator() {
    // MVI A,C8; MVI B,64; MUL B
    let (cpu, _) = steps(&[0x69, 200, 0x6A, 100, 0x48, 0x2E], 3);
    assert_eq!((cpu.ea, cpu.cycles()), (20_000, 14 + 32));
    // LXI EA,4E21; MVI B,64; DIV B
    let (cpu, _) = steps(&[0x44, 0x21, 0x4E, 0x6A, 100, 0x48, 0x3E], 3);
    assert_eq!((cpu.ea, cpu.r[reg::B], cpu.cycles()), (200, 1, 17 + 59));
}

#[test]
fn block_copies_c_plus_one_bytes_upwards() {
    // LXI H,1000; LXI D,2000; MVI C,2; BLOCK
    let program = [0x34, 0x00, 0x10, 0x24, 0x00, 0x20, 0x6B, 2, 0x31];
    let (cpu, board) = steps_on(Board::new(&program).at(0x1000, &[7, 8, 9, 10]), 6);
    assert_eq!(board.mem[0x2000..0x2004], [7, 8, 9, 0]);
    assert_eq!((cpu.pair(2), cpu.pair(3), cpu.r[reg::C]), (0x2003, 0x1003, 0xFF));
    assert_eq!(cpu.pc, 9);
}

#[test]
fn table_reads_the_word_behind_the_next_instruction() {
    // MVI A,2; TABLE; RET; DW 1111,2222
    let program = [0x69, 2, 0x48, 0xA8, 0xB8, 0x11, 0x11, 0x22, 0x22];
    assert_eq!(steps(&program, 2).0.pair(1), 0x2222);
}

#[test]
fn calls_stack_the_address_after_them_and_returns_take_it() {
    // CALL 0100; at 0100 RET
    let (mut cpu, mut board) = steps_on(Board::new(&[0x40, 0x00, 0x01]).at(0x100, &[0xB8]), 1);
    assert_eq!((cpu.pc, cpu.sp, cpu.cycles()), (0x100, 0x3FFE, 16));
    assert_eq!(board.mem[0x3FFE..0x4000], [0x03, 0x00]);
    cpu.step(&mut board);
    assert_eq!((cpu.pc, cpu.sp, cpu.cycles()), (3, 0x4000, 26));
    // CALT 81 goes by the table at 0080, CALF to 0800 and up.
    assert_eq!(steps_on(Board::new(&[0x81]).at(0x82, &[0x34, 0x12]), 1).0.pc, 0x1234);
    assert_eq!(steps(&[0x7A, 0xBC], 1).0.pc, 0x0ABC);
}

#[test]
fn exchanges_swap_the_register_sets() {
    let mut cpu = Cpu::new();
    let mut board = Board::new(&[0x10, 0x11, 0x50]);
    cpu.r = [1, 2, 3, 4, 5, 6, 7, 8];
    (cpu.ea, cpu.ea_alt) = (0x1234, 0x5678);
    cpu.step(&mut board);
    assert_eq!((cpu.r, cpu.ea), ([0, 0, 3, 4, 5, 6, 7, 8], 0x5678));
    cpu.step(&mut board);
    assert_eq!(cpu.r, [0; 8]);
    cpu.step(&mut board);
    assert_eq!((cpu.r, cpu.r_alt), ([0, 0, 0, 0, 0, 0, 7, 8], [1, 2, 3, 4, 5, 6, 0, 0]));
}

#[test]
fn the_top_256_bytes_are_on_the_chip_until_mm_turns_them_off() {
    // MVI A,55; LXI H,FF80; STAX H; MVI A,0 (after NOP); MOV MM,A; LDAX H
    let program = [0x69, 0x55, 0x34, 0x80, 0xFF, 0x3B, 0x69, 0x00, 0x4D, 0xD0, 0x2B];
    let (mut cpu, mut board) = steps(&program, 3);
    assert_eq!((cpu.ram[0x80], board.mem[0xFF80]), (0x55, 0));
    board.mem[0xFF80] = 0x77;
    for _ in 0..3 {
        cpu.step(&mut board);
    }
    assert_eq!(cpu.r[reg::A], 0x77);
}

#[test]
fn a_port_reads_its_pins_and_its_latch_as_its_mode_says() {
    // MVI A,0F; MOV MA,A; MVI B,0; MVI A,5A; MOV PA,A; MOV A,PA
    let program = [0x69, 0x0F, 0x4D, 0xD2, 0x69, 0x5A, 0x4D, 0xC0, 0x4C, 0xC0];
    let mut board = Board::new(&program);
    board.pins[0] = 0x33;
    let (cpu, board) = steps_on(board, 5);
    assert_eq!(cpu.r[reg::A], 0x53);
    assert_eq!(board.written.last(), Some(&(Port::A, 0x5F)));
}

/// `TM0 = 50` on phi12, timer 0 unmasked, interrupts on, then a jump to itself.
const TIMER: [u8; 18] = [
    0x69, 50, 0x4D, 0xDA, // MVI A,50; MOV TM0,A
    0x64, 0x05, 0x00, 0x64, 0x07, 0xFD, // MVI MKH,0; MVI MKL,FD
    0x69, 0xE0, 0x4D, 0xCD, // MVI A,E0; MOV TMM,A
    0xAA, 0xFF, 0x00, 0x00, // EI; JR $
];

#[test]
fn timer_0_interrupts_every_tm0_ticks_of_twelve_clocks() {
    // At 0008: INRW 80; EI; RETI
    let mut board = Board::new(&[0x54, 0x00, 0x01]).at(0x100, &TIMER);
    board.mem[8..12].copy_from_slice(&[0x20, 0x80, 0xAA, 0x62]);

    let mut cpu = Cpu::new();
    cpu.sp = 0x4000;
    cpu.r[reg::V] = 0xFF;
    cpu.run(&mut board, 100);
    let from = cpu.ram[0x80];
    let start = cpu.cycles();
    while cpu.cycles() < start + 4000 {
        cpu.run(&mut board, start + 4000);
    }
    assert_eq!(cpu.ram[0x80] - from, 20);
}

#[test]
fn a_wait_passed_at_once_ends_as_one_that_is_stepped() {
    // At 0100: the timer as above, then LDAW 80; JR back to it. 0008: INRW 80; EI; RETI
    let mut board = Board::new(&[0x54, 0x00, 0x01]).at(0x100, &TIMER[..15]);
    board = board.at(0x10F, &[0x01, 0x80, 0x00, 0xFC]).at(0x08, &[0x20, 0x80, 0xAA, 0x62]);
    let run = |pure: bool, stride: u64| {
        let mut board = board.clone();
        board.pure = pure;
        let mut cpu = Cpu::new();
        cpu.sp = 0x4000;
        cpu.r[reg::V] = 0xFF;
        let mut until = 0;
        while until < 20_000 {
            until += stride;
            cpu.run(&mut board, until);
        }
        cpu
    };
    for stride in [7, 100, 333, 20_000] {
        let (passed, stepped) = (run(true, stride), run(false, stride));
        assert!(passed.ram[0x80] > 90);
        assert!(passed == stepped, "{stride}");
    }
}

#[test]
fn an_interrupt_waits_for_the_instruction_after_ei() {
    // MVI MKL,F7 (INT1 on its own); EI; NOP; NOP
    let (mut cpu, mut board) = steps(&[0x64, 0x07, 0xF7, 0xAA, 0x00, 0x00], 1);
    cpu.request(flag::F1);
    cpu.step(&mut board);
    cpu.step(&mut board);
    assert_eq!(cpu.pc, 5);
    cpu.step(&mut board);
    assert_eq!((cpu.pc, cpu.ie), (0x10, false));
    assert_eq!(board.mem[0x3FFD..0x4000], [0x05, 0x00, 0x00]);
    // The only source of its vector: acknowledged.
    assert_eq!(cpu.io.irr & 1 << flag::F1, 0);
}

#[test]
fn a_shared_vector_leaves_the_request_to_skit() {
    // MVI MKL,E7 (INT1 and INT2); EI; NOP. At 0010: SKIT F1; NOP; SKIT F2; NOP
    let board = Board::new(&[0x64, 0x07, 0xE7, 0xAA, 0x00, 0x00]);
    let (mut cpu, mut board) = steps_on(board.at(0x10, &[0x48, 0x43, 0x00, 0x48, 0x44]), 3);
    cpu.request(flag::F2);
    cpu.step(&mut board);
    assert_eq!((cpu.pc, cpu.io.irr & 1 << flag::F2 != 0), (0x10, true));
    cpu.step(&mut board);
    assert_eq!(cpu.psw & psw::SK, 0);
    cpu.step(&mut board);
    cpu.step(&mut board);
    assert!(cpu.psw & psw::SK != 0 && cpu.io.irr & 1 << flag::F2 == 0);
}

#[test]
fn nmi_comes_with_interrupts_disabled_and_before_the_others() {
    let (mut cpu, mut board) = steps(&[0x64, 0x07, 0x00, 0xAA, 0x00, 0x00], 3);
    cpu.request(flag::F1);
    cpu.nmi();
    cpu.step(&mut board);
    assert_eq!((cpu.pc, cpu.ie), (4, false));
    let (mut cpu, mut board) = steps(&[0x00, 0x00], 1);
    cpu.nmi();
    cpu.step(&mut board);
    assert_eq!(cpu.pc, 4);
}

#[test]
fn hlt_ends_with_a_request_even_with_interrupts_disabled() {
    // MVI MKL,F7; HLT; NOP
    let (mut cpu, mut board) = steps(&[0x64, 0x07, 0xF7, 0x48, 0x3B, 0x00], 2);
    cpu.run(&mut board, 1000);
    assert!(cpu.halted() && cpu.cycles() == 1000);
    cpu.request(flag::F1);
    cpu.step(&mut board);
    assert_eq!((cpu.halted(), cpu.pc), (false, 6));
}

#[test]
fn the_serial_interface_clocks_eight_bits_in_top_bit_first() {
    // MVI SML,0E is not needed in the I/O mode: MVI A,6A; MOV SMH,A (TSK IOE RXE, 24 clocks a bit)
    let mut board = Board::new(&[0x69, 0x6A, 0x4D, 0xC9, 0xFF]);
    board.serial = 0xA6;
    let (mut cpu, mut board) = steps_on(board, 2);
    let from = cpu.cycles();
    cpu.run(&mut board, from + 60);
    cpu.sync(&mut board);
    assert_eq!(cpu.io.irr & 1 << flag::FSR, 0);
    cpu.run(&mut board, from + 64);
    cpu.sync(&mut board);
    assert_eq!((cpu.io.rxb, cpu.io.irr & 1 << flag::FSR != 0), (0xA6, true));
}

#[test]
fn a_sent_character_is_out_after_its_bits() {
    // MVI A,26; MOV SMH,A (IOE TXE); MVI A,5A after NOP; MOV TXB,A; JR $
    let (mut cpu, mut board) =
        steps(&[0x69, 0x26, 0x4D, 0xC9, 0x00, 0x69, 0x5A, 0x4D, 0xD8, 0xFF], 5);
    let from = cpu.cycles();
    cpu.run(&mut board, from + 100);
    cpu.sync(&mut board);
    // Seven data bits without `SML`.
    assert_eq!(board.sent, [(0x5A, from + 56)]);
    assert!(cpu.io.irr & 1 << flag::FST != 0);
}

#[test]
fn a_character_that_was_not_read_is_an_overrun() {
    let (mut cpu, _) = steps(&[0x69, 0x08, 0x4D, 0xC9], 1);
    cpu.serial_receive(1);
    assert_eq!(cpu.io.irr & 1 << flag::FSR, 0, "the receiver is off");
    cpu.io.smh = 0x08;
    cpu.serial_receive(1);
    assert_eq!(cpu.io.irr & 1 << flag::ER, 0);
    cpu.serial_receive(2);
    assert!(cpu.io.irr & 1 << flag::ER != 0);
}

#[test]
fn the_event_counter_clears_at_etm1_and_sets_both_flags() {
    // LXI EA,10; DMOV ETM0,EA; LXI EA,100; DMOV ETM1,EA; MVI A,0C; MOV ETMM,A; JR $
    let program = [0x44, 10, 0, 0x48, 0xD2, 0x44, 100, 0, 0x48, 0xD3, 0x69, 0x0C, 0x4D, 0xCC, 0xFF];
    let (mut cpu, mut board) = steps(&program, 6);
    let from = cpu.cycles();
    cpu.run(&mut board, from + 4 * 50);
    cpu.sync(&mut board);
    let flags = 1 << flag::FE0 | 1 << flag::FE1;
    assert_eq!(cpu.io.irr & flags, 1 << flag::FE0);
    cpu.run(&mut board, from + 4 * 250);
    cpu.sync(&mut board);
    assert_eq!(cpu.io.irr & flags, flags);
    assert!((50..=56).contains(&cpu.io.ecnt), "{}", cpu.io.ecnt);
}

#[test]
fn the_converter_scans_four_inputs_and_then_raises_its_flag() {
    // MVI A,18; MOV ANM,A (inputs 4 to 7, 144 states each); JR $
    let (mut cpu, mut board) = steps(&[0x69, 0x18, 0x4D, 0xC8, 0xFF], 2);
    let from = cpu.cycles();
    cpu.run(&mut board, from + 4 * 144 - 20);
    cpu.sync(&mut board);
    assert_eq!(cpu.io.irr & 1 << flag::FAD, 0);
    cpu.run(&mut board, from + 4 * 144);
    cpu.sync(&mut board);
    assert!(cpu.io.irr & 1 << flag::FAD != 0);
    assert_eq!(cpu.io.cr, [0x14, 0x15, 0x16, 0x17]);
}

#[test]
fn int2_falls_when_the_board_said_it_would() {
    // MVI MKL,EF; EI; MOV PA,A; JR $. At 0010: INRW 80; EI; RETI
    let board = Board::new(&[0x64, 0x07, 0xEF, 0x54, 0x00, 0x01]);
    let mut board = board.at(0x10, &[0x20, 0x80, 0xAA, 0x62]).at(0x100, &[0xAA, 0x4D, 0xC0, 0xFF]);
    board.int2_every = 500;
    let mut cpu = Cpu::new();
    cpu.sp = 0x4000;
    cpu.r[reg::V] = 0xFF;
    cpu.run(&mut board, 10_100);
    assert_eq!(cpu.ram[0x80], 20);
}

/// A program that keeps the timers, the serial interface and interrupts busy.
fn busy() -> (Cpu, Board) {
    let mut board = Board::new(&[0x54, 0x00, 0x01]).at(0x08, &[0x20, 0x80, 0xAA, 0x62]);
    board = board.at(0x100, &TIMER[..15]);
    // LDAW 80; MOV PA,A; MUL B; ADD A,C; MOV C,A; SKIT FT1; JRE -12
    board = board.at(0x10F, &[0x01, 0x80, 0x4D, 0xC0, 0x48, 0x2E, 0x60, 0xC3, 0x1B, 0x48, 0x42]);
    board = board.at(0x11A, &[0xF4, 0xF3]);
    let mut cpu = Cpu::new();
    cpu.sp = 0x4000;
    cpu.r[reg::V] = 0xFF;
    cpu.r[reg::B] = 7;
    (cpu, board)
}

#[test]
fn a_loaded_state_goes_on_as_the_saved_one() {
    let (mut cpu, mut board) = busy();
    cpu.run(&mut board, 12_345);
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let bytes = io.into_bytes();
    let mut copy = Cpu::new();
    let mut io = StateIo::load(bytes.clone());
    copy.state(&mut io);
    assert_eq!(io.failed(), None);
    assert!(copy == cpu);
    let mut other = board.clone();
    cpu.run(&mut board, 50_000);
    copy.run(&mut other, 50_000);
    assert!(copy == cpu && board.mem == other.mem);
    // A cut state is refused.
    let mut io = StateIo::load(bytes[..bytes.len() - 9].to_vec());
    Cpu::new().state(&mut io);
    assert!(io.failed().is_some());
}

#[test]
fn the_savestate_layout_is_version_1() {
    let mut io = StateIo::probe();
    Cpu::new().state(&mut io);
    assert_eq!(io.shape_hash(), 1_307_527_008_436_816_427, "{}", io.shape());
}
