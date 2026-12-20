use super::*;
use reg::{IOF, IR1};

struct Ram(Vec<u32>);

impl Bus for Ram {
    fn read(&mut self, a: u32) -> u32 {
        self.0.get(a as usize).copied().unwrap_or(0)
    }
    fn write(&mut self, a: u32, v: u32) {
        if let Some(w) = self.0.get_mut(a as usize) {
            *w = v;
        }
    }
}

/// The chip with `program` from word 0 on, after `steps` instructions.
fn run(program: &[u32], steps: usize) -> (Tms320c31, Ram) {
    let mut ram = Ram(vec![0; 0x1000]);
    ram.0[..program.len()].copy_from_slice(program);
    let mut c = Tms320c31::new();
    c.r[SP] = 0x800;
    for _ in 0..steps {
        c.step(&mut ram);
    }
    (c, ram)
}

const fn ldi(v: u16, r: u32) -> u32 {
    0x0860_0000 | r << 16 | v as u32
}

#[test]
fn a_boot_table_of_bytes_is_put_together_and_started() {
    let mut words = vec![8, 0, 0, 0];
    for w in [0x1234u32, 2, 0x100, 0xDEAD_BEEF, 0x0C80_0000, 1, 0x80_9800, 7, 0] {
        words.extend(w.to_le_bytes().map(u32::from));
    }
    let mut ram = Ram(vec![0; 0x1000]);
    ram.0[0x400..0x400 + words.len()].copy_from_slice(&words);
    let mut c = Tms320c31::new();
    c.boot(&mut ram, 0x400);
    assert_eq!((c.pc, ram.0[0x100], c.ram[0]), (0x100, 0xDEAD_BEEF, 7));
}

#[test]
fn integers_have_their_flags_only_in_the_first_eight_registers() {
    // LDI 5,R0; SUBI 5,R0; LDI 1,AR0
    let (c, _) = run(&[ldi(5, 0), 0x1860_0005, ldi(1, 8)], 3);
    assert_eq!((c.r[0], c.r[8], c.r[ST] & 0x1F), (0, 1, st::Z));
    // LDI 1,R0; SUBI 2,R0
    let (c, _) = run(&[ldi(1, 0), 0x1860_0002], 2);
    assert_eq!((c.r[0], c.r[ST] & 0x1F), (u32::MAX, st::N | st::C));
}

#[test]
fn a_block_is_repeated_once_more_than_its_count() {
    // LDI 4,RC; RPTB 3; ADDI 1,R0 (at 2); ADDI 1,R1 (at 3); LDI 9,R2
    let program = [ldi(4, 27), 0x6400_0003, 0x0260_0001, 0x0261_0001, ldi(9, 2)];
    let (c, _) = run(&program, 2 + 10 + 1);
    assert_eq!((c.r[0], c.r[1], c.r[2]), (5, 5, 9));
    // RPTS 3; ADDI 1,R0
    let (c, _) = run(&[0x13E0_0003, 0x0260_0001, ldi(9, 2)], 1 + 4 + 1);
    assert_eq!((c.r[0], c.r[2]), (4, 9));
}

#[test]
fn a_delayed_branch_runs_the_three_after_it() {
    // BRD 6; three times ADDI 1,R0; two LDI 0,R0; LDI 9,R1 (at 6)
    let one = 0x0260_0001;
    let (c, _) = run(&[0x6100_0006, one, one, one, ldi(0, 0), ldi(0, 0), ldi(9, 1)], 2);
    assert_eq!((c.r[0], c.r[1], c.pc), (3, 9, 7));
}

#[test]
fn a_circular_buffer_wraps_at_its_length() {
    let mut c = Tms320c31::new();
    c.r[BK] = 6;
    c.r[AR0] = 0x104;
    // *AR0++(1)%
    let seen: Vec<u32> = (0..4).map(|_| c.indirect(0x30, 1)).collect();
    assert_eq!(seen, [0x104, 0x105, 0x100, 0x101]);
    // *AR0--(IR1)%
    (c.r[AR0], c.r[IR1]) = (0x101, 3);
    c.indirect(0xB8, 1);
    assert_eq!(c.r[AR0], 0x104);
}

#[test]
fn a_bit_reversed_step_carries_downwards() {
    assert_eq!(reversed(0x100, 8), 0x108);
    assert_eq!(reversed(0x108, 8), 0x104);
    assert_eq!(reversed(0x104, 8), 0x10C);
}

#[test]
fn floats_are_loaded_multiplied_and_stored() {
    // LDF 1.5,R0; MPYF -2.0,R0; STF R0,@$200; FIX R0,R1
    let program = [0x0760_0400, 0x0A60_0800, 0x1420_0200, 0x0501_0000];
    let (c, ram) = run(&program, 4);
    assert_eq!(ram.0[0x200], 0x01C0_0000);
    assert_eq!(c.r[1] as i32, -3);
}

#[test]
fn a_product_and_a_sum_are_taken_at_once() {
    let mut ram = Ram(vec![0; 0x1000]);
    // MPYI3 *AR0,*AR1,R0 || ADDI3 R4,R5,R2
    ram.0[0] = 0x8800_0000 | 4 << 19 | 5 << 16 | 0xC0 << 8 | 0xC1;
    (ram.0[0x100], ram.0[0x200]) = (6, 7);
    let mut c = Tms320c31::new();
    (c.r[8], c.r[9], c.r[4], c.r[5]) = (0x100, 0x200, 30, 12);
    c.step(&mut ram);
    assert_eq!((c.r[0], c.r[2]), (42, 42));
}

#[test]
fn an_interrupt_runs_the_branch_in_its_place_and_returns() {
    let mut ram = Ram(vec![0x0C80_0000; 0x1000]);
    let mut c = Tms320c31::new();
    c.r[SP] = 0x800;
    c.r[IE] = 1 << line::TINT0;
    c.r[ST] = st::GIE;
    // BR $300; RETI
    c.ram[(VECTORS + line::TINT0 - INSIDE) as usize] = 0x6000_0300;
    ram.0[0x300] = 0x7800_0000;
    c.step(&mut ram);
    c.interrupt(line::TINT0);
    c.step(&mut ram);
    assert_eq!((c.pc, c.r[ST] & st::GIE, ram.0[0x801]), (0x300, 0, 1));
    c.step(&mut ram);
    assert_eq!((c.pc, c.r[ST] & st::GIE, c.r[IF]), (1, st::GIE, 0));
}

#[test]
fn idle_waits_for_an_interrupt_that_is_wanted() {
    let mut ram = Ram(vec![0; 0x1000]);
    ram.0[0] = 0x0600_0000;
    let mut c = Tms320c31::new();
    c.r[IE] = 1 << line::DINT;
    c.run(&mut ram, 100);
    assert_eq!((c.pc, c.cycles, c.waits()), (1, 100, true));
    c.interrupt(line::INT0);
    assert!(c.waits());
    c.interrupt(line::DINT);
    assert!(!c.waits());
}

#[test]
fn a_savestate_goes_on_like_the_original() {
    let program = [ldi(3, 8), 0x0260_0007, 0x0B80_0000, 0x6E22_FFFB, 0x6000_0001];
    let (mut a, mut ram) = run(&program, 5);
    a.r[IOF] = 0x88;
    let mut io = StateIo::save();
    a.state(&mut io);
    let mut b = Tms320c31::new();
    b.state(&mut StateIo::load(io.into_bytes()));
    for _ in 0..20 {
        a.step(&mut ram);
        b.step(&mut ram);
    }
    assert_eq!((a.r, a.exp, a.pc, a.cycles), (b.r, b.exp, b.pc, b.cycles));
}
