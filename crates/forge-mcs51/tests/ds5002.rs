//! The DS5002FP's memory map, timed access and watchdog.

use forge_mcs51::{Bus, Cpu, Model, ds5002};
use forge_state::{StateIo, Stateful};

#[derive(Default)]
struct Board {
    code: Vec<u8>,
    byte_wide: Vec<(u16, Option<u8>)>,
    expanded: Vec<(u16, Option<u8>)>,
}

impl Bus for Board {
    fn program(&mut self, address: u16, _at: u64) -> u8 {
        self.code.get(usize::from(address)).copied().unwrap_or(0)
    }
    fn read_external(&mut self, address: u16, _at: u64) -> u8 {
        self.expanded.push((address, None));
        0xEE
    }
    fn write_external(&mut self, address: u16, value: u8, _at: u64) {
        self.expanded.push((address, Some(value)));
    }
    fn read_byte_wide(&mut self, address: u16, _at: u64) -> u8 {
        self.byte_wide.push((address, None));
        0xBB
    }
    fn write_byte_wide(&mut self, address: u16, value: u8, _at: u64) {
        self.byte_wide.push((address, Some(value)));
    }
    fn pins_unused(&self) -> bool {
        true
    }
}

/// Runs `code` from a power on with `mcon`, one instruction at a time.
fn run(mcon: u8, code: &[u8], steps: usize) -> (Cpu, Board) {
    let mut board = Board { code: code.to_vec(), ..Board::default() };
    let mut cpu = Cpu::new_ds5002(mcon, 0, 0x80);
    for _ in 0..steps {
        cpu.step(&mut board);
    }
    (cpu, board)
}

#[test]
fn movx_reaches_the_byte_wide_ram_only_between_partition_and_range() {
    // MOV DPTR, #address; MOVX A, @DPTR with the partition at 1000 and the range 32 KiB.
    for (address, inside) in [(0x0FFF, false), (0x1000, true), (0x7FFF, true), (0x8000, false)] {
        let [hi, lo] = u16::to_be_bytes(address);
        let (cpu, board) = run(0x19, &[0x90, hi, lo, 0xE0], 2);
        assert_eq!(cpu.a, if inside { 0xBB } else { 0xEE }, "{address:04X}");
        assert_eq!(board.byte_wide.len(), usize::from(inside));
        assert_eq!(board.expanded.len(), usize::from(!inside));
    }
}

#[test]
fn the_partition_changes_only_in_a_timed_access() {
    let plain = [0x75, 0xC6, 0x50];
    let (cpu, _) = run(0x19, &plain, 1);
    assert_eq!(cpu.ds5002.mcon, 0x19);
    let timed = [0x75, 0xC7, 0xAA, 0x75, 0xC7, 0x55, 0x75, 0xC6, 0x50];
    let (cpu, _) = run(0x19, &timed, 3);
    assert_eq!(cpu.ds5002.mcon, 0x59, "the range and the lock stay");
    assert!(cpu.ds5002.is_external(0x4FFF) && !cpu.ds5002.is_external(0x5000));
}

#[test]
fn a_board_is_told_when_the_next_instruction_leaves_the_chip() {
    let (cpu, _) = run(0x19, &[0x90, 0x80, 0x00], 1);
    assert!(cpu.is_external_movx(0xE0) && cpu.is_external_movx(0xF0));
    assert!(!cpu.is_external_movx(0x00));
    let (cpu, _) = run(0x19, &[0x90, 0x20, 0x00], 1);
    assert!(!cpu.is_external_movx(0xE0));
}

#[test]
fn the_watchdog_resets_a_program_that_enabled_and_forgot_it() {
    // AA and 55 to TA, EWT in PCON, then SJMP to itself.
    let code = [0x75, 0xC7, 0xAA, 0x75, 0xC7, 0x55, 0x75, 0x87, 0x04, 0x80, 0xFE];
    let mut board = Board { code: code.to_vec(), ..Board::default() };
    let mut cpu = Cpu::new_ds5002(0x19, 0, 0x80);
    cpu.run(&mut board, 120_000);
    assert_eq!((cpu.pc, cpu.pcon & ds5002::pcon::WTR), (9, 0));
    while cpu.pc == 9 {
        cpu.step(&mut board);
    }
    assert!((122_880..122_890).contains(&cpu.cycles()));
    assert_eq!((cpu.pc, cpu.pcon & ds5002::pcon::WTR), (0, ds5002::pcon::WTR));
}

#[test]
fn timers_run_the_same_with_and_without_looking_at_the_pins() {
    struct Pins(Board);
    impl Bus for Pins {
        fn program(&mut self, address: u16, at: u64) -> u8 {
            self.0.program(address, at)
        }
    }
    // TMOD = 21 (timer 1 reloads, timer 0 counts 16 bits), both running, then INC A; SJMP.
    let code = [0x75, 0x89, 0x21, 0x75, 0x8D, 0xF0, 0x75, 0x88, 0x50, 0x04, 0x80, 0xFD];
    let board = || Board { code: code.to_vec(), ..Board::default() };
    let (mut a, mut b) = (Cpu::new_ds5002(0x19, 0, 0x80), Cpu::new_ds5002(0x19, 0, 0x80));
    a.run(&mut board(), 70_000);
    b.run(&mut Pins(board()), 70_000);
    assert_eq!(a, b);
}

#[test]
fn a_state_keeps_the_chips_own_registers() {
    let timed = [0x75, 0xC7, 0xAA, 0x75, 0xC7, 0x55, 0x75, 0xC6, 0x50];
    let (mut cpu, _) = run(0x19, &timed, 3);
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let mut loaded = Cpu::new(Model::I8051);
    let mut io = StateIo::load(io.into_bytes());
    loaded.state(&mut io);
    assert!(io.failed().is_none());
    assert_eq!(loaded, cpu);
}

/// When this fails, what is in a state changed: bump the section version and keep reading v1.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Cpu::new_ds5002(0x19, 0, 0x80).state(&mut io);
    assert_eq!(io.shape_hash(), 17_830_987_051_689_197_494, "{}", io.shape());
}
