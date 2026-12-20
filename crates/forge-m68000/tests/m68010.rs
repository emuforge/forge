//! What the MC68010 does that the MC68000 does not.

use forge_m68000::{Bus, Cpu, SR_S, vector};
use forge_state::{StateIo, Stateful};

struct Ram {
    ram: Vec<u8>,
    ipl: u8,
    reads: Vec<u32>,
}

impl Ram {
    fn long(&mut self, addr: usize, v: u32) {
        self.ram[addr..addr + 4].copy_from_slice(&v.to_be_bytes());
    }

    fn word(&self, addr: u32) -> u16 {
        u16::from_be_bytes([self.ram[addr as usize], self.ram[addr as usize + 1]])
    }
}

impl Bus for Ram {
    fn read_byte(&mut self, addr: u32, _at: u64) -> u8 {
        self.reads.push(addr);
        self.ram[addr as usize]
    }
    fn read_word(&mut self, addr: u32, _at: u64) -> u16 {
        self.reads.push(addr);
        self.word(addr)
    }
    fn fetch_word(&mut self, addr: u32, _at: u64) -> u16 {
        self.word(addr)
    }
    fn write_byte(&mut self, addr: u32, val: u8, _at: u64) {
        self.ram[addr as usize] = val;
    }
    fn write_word(&mut self, addr: u32, val: u16, _at: u64) {
        self.ram[addr as usize..addr as usize + 2].copy_from_slice(&val.to_be_bytes());
    }
    fn ipl(&mut self, _at: u64) -> u8 {
        self.ipl
    }
}

fn machine(words: &[u16]) -> (Cpu, Ram) {
    let mut bus = Ram { ram: vec![0; 0x1_0000], ipl: 0, reads: Vec::new() };
    bus.long(0, 0x8000);
    bus.long(4, 0x400);
    for (i, w) in words.iter().enumerate() {
        bus.write_word(0x400 + 2 * i as u32, *w, 0);
    }
    let mut cpu = Cpu::new_68010();
    cpu.reset(&mut bus);
    bus.reads.clear();
    (cpu, bus)
}

/// The cycles the first instruction of `words` takes, with `set` run before it.
fn time(words: &[u16], set: impl Fn(&mut Cpu)) -> u64 {
    let (mut cpu, mut bus) = machine(words);
    cpu.a[0] = 0x2000;
    cpu.a[1] = 0x3000;
    set(&mut cpu);
    cpu.step(&mut bus)
}

#[test]
fn an_exception_goes_through_vbr_and_stacks_a_format_word_that_rte_takes_back() {
    // TRAP #3 at 0x400; its handler, at 0x1000, is an RTE.
    let (mut cpu, mut bus) = machine(&[0x4E43]);
    cpu.vbr = 0x6000;
    bus.long(0x6000 + 4 * usize::from(vector::TRAP_BASE + 3), 0x1000);
    bus.write_word(0x1000, 0x4E73, 0);
    assert_eq!(cpu.step(&mut bus), 38);
    assert_eq!((cpu.pc, cpu.ssp), (0x1000, 0x7FF8));
    assert_eq!(bus.word(0x7FFE), u16::from(vector::TRAP_BASE + 3) * 4);
    assert_eq!(bus.word(0x7FFC), 0x402);
    assert_eq!(cpu.step(&mut bus), 24);
    assert_eq!((cpu.pc, cpu.ssp), (0x402, 0x8000));
}

#[test]
fn an_unknown_frame_format_raises_a_format_error() {
    let (mut cpu, mut bus) = machine(&[0x4E73]);
    cpu.ssp = 0x7FF8;
    bus.write_word(0x7FFE, 0x5000, 0);
    bus.long(4 * usize::from(vector::FORMAT_ERROR), 0x1000);
    assert_eq!(cpu.step(&mut bus), 50);
    assert_eq!(cpu.pc, 0x1000);
}

#[test]
fn an_address_error_stacks_29_words_and_rte_takes_them_back() {
    // MOVE.W (A0),D0 with an odd A0.
    let (mut cpu, mut bus) = machine(&[0x3010]);
    bus.long(4 * usize::from(vector::ADDRESS_ERROR), 0x1000);
    bus.write_word(0x1000, 0x4E73, 0);
    cpu.a[0] = 0x2001;
    assert_eq!(cpu.step(&mut bus), 126);
    assert_eq!(cpu.ssp, 0x8000 - 58);
    assert_eq!(bus.word(cpu.ssp + 6), 0x800C);
    assert_eq!(bus.word(cpu.ssp + 12), 0x2001);
    cpu.step(&mut bus);
    assert_eq!(cpu.ssp, 0x8000);
}

#[test]
fn movec_rtd_and_move_from_ccr_work_and_are_illegal_on_a_68000() {
    // MOVEC D0,VBR; MOVEC VBR,A2; MOVE CCR,D1; RTD #4.
    let code = [0x4E7B, 0x0801, 0x4E7A, 0xA801, 0x42C1, 0x4E74, 0x0004];
    let (mut cpu, mut bus) = machine(&code);
    cpu.d[0] = 0x1234_5678;
    cpu.sr |= 5;
    assert_eq!(cpu.step(&mut bus), 10);
    assert_eq!(cpu.step(&mut bus), 12);
    assert_eq!(cpu.a[2], 0x1234_5678);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.d[1], 5);
    cpu.ssp = 0x7000;
    bus.long(0x7000, 0x500);
    assert_eq!(cpu.step(&mut bus), 16);
    assert_eq!((cpu.pc, cpu.ssp), (0x500, 0x7008));

    let (_, mut bus) = machine(&code);
    bus.long(4 * usize::from(vector::ILLEGAL_INSTRUCTION), 0x1000);
    let mut old = Cpu::new();
    old.reset(&mut bus);
    old.step(&mut bus);
    assert_eq!(old.pc, 0x1000);
}

#[test]
fn moves_goes_both_ways() {
    // MOVES.W D3,(A0); MOVES.W (A0)+,D4.
    let (mut cpu, mut bus) = machine(&[0x0E50, 0x3800, 0x0E58, 0x4000]);
    cpu.a[0] = 0x2000;
    cpu.d[3] = 0xBEEF;
    cpu.step(&mut bus);
    assert_eq!(bus.word(0x2000), 0xBEEF);
    cpu.step(&mut bus);
    assert_eq!((cpu.d[4], cpu.a[0]), (0xBEEF, 0x2002));
}

#[test]
fn move_from_sr_is_privileged() {
    let (mut cpu, mut bus) = machine(&[0x40C0]);
    bus.long(4 * usize::from(vector::PRIVILEGE_VIOLATION), 0x1000);
    cpu.sr &= !SR_S;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x1000);
}

#[test]
fn clr_does_not_read_what_it_clears() {
    let (mut cpu, mut bus) = machine(&[0x4250]);
    cpu.a[0] = 0x2000;
    assert_eq!(cpu.step(&mut bus), 8);
    assert!(bus.reads.is_empty());
}

#[test]
fn execution_times_are_the_manuals() {
    for (code, cycles) in [
        (&[0x2100][..], 14),     // MOVE.L D0,-(A0)
        (&[0x2080], 12),         // MOVE.L D0,(A0)
        (&[0x0680, 0, 1], 14),   // ADDI.L #1,D0
        (&[0x0C80, 0, 1], 12),   // CMPI.L #1,D0
        (&[0xD081], 6),          // ADD.L D1,D0
        (&[0xC0C1], 40),         // MULU D1,D0
        (&[0xC1C1], 42),         // MULS D1,D0
        (&[0x4290], 12),         // CLR.L (A0)
        (&[0x40C0], 4),          // MOVE SR,D0
        (&[0x0890, 0], 18),      // BCLR #0,(A0)
        (&[0x0880, 20], 14),     // BCLR #20,D0
        (&[0x08C0, 3], 12),      // BSET #3,D0
        (&[0x6604], 6),          // BNE.S not taken
        (&[0x6600, 4], 10),      // BNE.W not taken
        (&[0x6704], 10),         // BEQ.S taken
        (&[0x5248], 4),          // ADDQ.W #1,A0
        (&[0x50C0], 4),          // ST D0
        (&[0x027C, 0xFFFF], 16), // ANDI #,SR
        (&[0x50C8, 0x0010], 10), // DBT
        (&[0x51C8, 0x0010], 16), // DBF, counter 0
        (&[0x4E70], 130),        // RESET
    ] {
        let t = time(code, |c| c.sr |= 4);
        assert_eq!(t, cycles, "{:04X}", code[0]);
    }
    assert_eq!(time(&[0x80C1], |c| c.d[1] = 3), 108); // DIVU D1,D0
    assert_eq!(time(&[0x81C1], |c| c.d[1] = 3), 122); // DIVS D1,D0
}

#[test]
fn a_one_word_loop_runs_in_loop_mode_after_its_first_pass() {
    // loop: MOVE.W (A0)+,(A1)+; DBF D0,loop.
    let (mut cpu, mut bus) = machine(&[0x32D8, 0x51C8, 0xFFFC]);
    cpu.a[0] = 0x2000;
    cpu.a[1] = 0x3000;
    cpu.d[0] = 3;
    let mut pass = || cpu.step(&mut bus) + cpu.step(&mut bus);
    assert_eq!([pass(), pass(), pass(), pass()], [22, 14, 14, 20]);

    // NOP cannot loop.
    let (mut cpu, mut bus) = machine(&[0x4E71, 0x51C8, 0xFFFC]);
    cpu.d[0] = 3;
    let mut pass = || cpu.step(&mut bus) + cpu.step(&mut bus);
    assert_eq!([pass(), pass(), pass()], [14, 14, 14]);
}

#[test]
fn an_interrupt_ends_loop_mode() {
    let (mut cpu, mut bus) = machine(&[0x32D8, 0x51C8, 0xFFFC]);
    bus.long(4 * 28, 0x1000);
    bus.write_word(0x1000, 0x4E73, 0);
    cpu.a[0] = 0x2000;
    cpu.a[1] = 0x3000;
    cpu.d[0] = 9;
    cpu.set_sr(0x2000);
    for _ in 0..4 {
        cpu.step(&mut bus);
    }
    bus.ipl = 4;
    cpu.invalidate_irq_cache();
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x1000);
    bus.ipl = 0;
    cpu.step(&mut bus);
    assert_eq!(cpu.step(&mut bus) + cpu.step(&mut bus), 22);
    assert_eq!(cpu.step(&mut bus) + cpu.step(&mut bus), 14);
}

#[test]
fn run_and_step_take_the_same_time() {
    let code = [0x32D8, 0x51C8, 0xFFFC, 0x4250, 0xD081, 0x60F4];
    let (mut a, mut bus_a) = machine(&code);
    a.a[0] = 0x2000;
    a.a[1] = 0x3000;
    let (mut b, mut bus_b) = (a.clone(), machine(&code).1);
    a.run(&mut bus_a, 5000);
    while b.cycles() < 5000 {
        b.step(&mut bus_b);
    }
    assert_eq!((a.cycles(), a.pc, a.d, a.a), (b.cycles(), b.pc, b.d, b.a));
}

#[test]
fn a_saved_68010_goes_on_alike() {
    let (mut cpu, mut bus) = machine(&[0x32D8, 0x51C8, 0xFFFC]);
    cpu.a[0] = 0x2000;
    cpu.a[1] = 0x3000;
    cpu.d[0] = 9;
    cpu.vbr = 0x100;
    for _ in 0..5 {
        cpu.step(&mut bus);
    }
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let mut other = Cpu::new_68010();
    let mut io = StateIo::load(io.into_bytes());
    other.state(&mut io);
    assert!(io.failed().is_none());
    assert_eq!(other.vbr, 0x100);
    assert_eq!(other.step(&mut bus), cpu.clone().step(&mut bus));
}
