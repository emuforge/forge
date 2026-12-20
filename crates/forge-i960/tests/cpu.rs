//! The processor on a flat memory.

use forge_i960::{Bus, Cpu};

struct Flat(Vec<u8>);

impl Bus for Flat {
    fn read_u8(&mut self, addr: u32) -> u8 {
        self.0[addr as usize & 0xF_FFFF]
    }
    fn write_u8(&mut self, addr: u32, val: u8) {
        self.0[addr as usize & 0xF_FFFF] = val;
    }
}

impl Flat {
    fn put(&mut self, at: u32, words: &[u32]) {
        for (n, w) in (0..).zip(words) {
            let a = (at + n * 4) as usize;
            self.0[a..a + 4].copy_from_slice(&w.to_le_bytes());
        }
    }
    fn word(&self, at: u32) -> u32 {
        let a = at as usize;
        u32::from_le_bytes(self.0[a..a + 4].try_into().unwrap())
    }
}

/// A machine whose program starts at 0x1000, its control block at 0x100 and its interrupt stack at
/// 0x8000, with the interrupt table at 0x400.
fn machine(program: &[u32]) -> (Cpu, Flat) {
    let mut m = Flat(vec![0; 0x10_0000]);
    m.put(0, &[0, 0x100, 0, 0x1000]);
    m.put(0x100 + 0x14, &[0x400, 0x8000]);
    m.put(0x1000, program);
    let mut cpu = Cpu::new();
    cpu.reset(&mut m);
    (cpu, m)
}

#[test]
fn the_reset_takes_its_bases_and_first_frame_from_the_initial_memory_image() {
    let (cpu, _) = machine(&[]);
    assert_eq!((cpu.ip, cpu.prcb, cpu.regs[31], cpu.regs[1]), (0x1000, 0x100, 0x8000, 0x8040));
    assert_eq!(cpu.priority(), 31);
}

#[test]
fn a_compare_and_decrement_loop_runs_while_zero_is_below_the_count() {
    // lda 3,g0; loop: cmpdeco 0,g0,g0; bl loop.
    let (mut cpu, mut m) = machine(&[0x8C80_0003, 0x5A84_0B00, 0x14FF_FFFC]);
    for _ in 0..9 {
        cpu.step(&mut m);
    }
    assert_eq!((cpu.regs[16], cpu.ip, cpu.ac & 7), (u32::MAX, 0x100C, 2));
}

#[test]
fn a_call_saves_the_locals_in_the_callers_frame_and_a_return_brings_them_back() {
    // lda 7,r3; call +8; (return here) ; target: lda 9,r3; ret
    let (mut cpu, mut m) = machine(&[0x8C18_0007, 0x0900_0008, 0, 0x8C18_0009, 0x0A00_0000]);
    cpu.step(&mut m);
    cpu.step(&mut m);
    assert_eq!(cpu.ip, 0x100C);
    assert_eq!(cpu.regs[31], 0x8040);
    assert_eq!(m.word(0x8000 + 3 * 4), 7);
    cpu.step(&mut m);
    assert_eq!(cpu.regs[3], 9);
    cpu.step(&mut m);
    assert_eq!((cpu.ip, cpu.regs[3], cpu.regs[31]), (0x1008, 7, 0x8000));
}

#[test]
fn a_pin_interrupts_only_above_the_current_priority_and_returns_to_where_it_was() {
    // modpc with mask 0x1F0000: priority 0. Then a loop: b . ; the handler at 0x2000: ret.
    let (mut cpu, mut m) =
        machine(&[0x8C80_0000, 0x8C88_3000, 0x001F_0000, 0x6584_4A80, 0x0800_0000]);
    m.put(0x2000, &[0x0A00_0000]);
    m.put(0x400 + 0x24 + (0xF0 - 8) * 4, &[0x2000]);
    cpu.pin_vectors = 0xF0;
    cpu.set_pin(0, true);
    for _ in 0..2 {
        cpu.step(&mut m);
    }
    assert_eq!(cpu.ip, 0x100C, "priority 31 holds it off");
    cpu.step(&mut m);
    assert_eq!(cpu.priority(), 0);
    cpu.step(&mut m);
    assert_eq!(cpu.ip, 0x2000);
    assert_eq!(cpu.priority(), 30);
    cpu.step(&mut m);
    assert_eq!((cpu.ip, cpu.priority()), (0x1010, 0));
}
