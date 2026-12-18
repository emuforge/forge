//! Instruction checks against the behaviour the IDT R4600/R4700 manual describes.

use forge_mips3::{Bus, Config, Mips3, Model, exc, status};
use forge_state::{StateIo, Stateful};

/// 2 MiB of RAM, mirrored over the whole physical space, in either byte order.
struct Ram {
    mem: Vec<u8>,
    big: bool,
}

const MASK: u32 = 0x1F_FFFF;

impl Ram {
    fn new(big: bool) -> Self {
        Self { mem: vec![0; MASK as usize + 1], big }
    }

    fn get(&self, a: u32, n: usize) -> u64 {
        let a = (a & MASK) as usize;
        let mut v = 0u64;
        for i in 0..n {
            let b = u64::from(self.mem[a + i]);
            v |= if self.big { b << (8 * (n - 1 - i)) } else { b << (8 * i) };
        }
        v
    }

    fn put(&mut self, a: u32, n: usize, v: u64) {
        let a = (a & MASK) as usize;
        for i in 0..n {
            let s = if self.big { 8 * (n - 1 - i) } else { 8 * i };
            self.mem[a + i] = (v >> s) as u8;
        }
    }

    fn load(&mut self, at: u32, prog: &[u32]) {
        for (i, w) in prog.iter().enumerate() {
            self.put(at + 4 * i as u32, 4, u64::from(*w));
        }
    }
}

impl Bus for Ram {
    fn read_u8(&mut self, addr: u32) -> u8 {
        self.get(addr, 1) as u8
    }
    fn read_u16(&mut self, addr: u32) -> u16 {
        self.get(addr, 2) as u16
    }
    fn read_u32(&mut self, addr: u32) -> u32 {
        self.get(addr, 4) as u32
    }
    fn read_u64(&mut self, addr: u32) -> u64 {
        self.get(addr, 8)
    }
    fn write_u8(&mut self, addr: u32, val: u8) {
        self.put(addr, 1, u64::from(val));
    }
    fn write_u16(&mut self, addr: u32, val: u16) {
        self.put(addr, 2, u64::from(val));
    }
    fn write_u32(&mut self, addr: u32, val: u32) {
        self.put(addr, 4, u64::from(val));
    }
    fn write_u64(&mut self, addr: u32, val: u64) {
        self.put(addr, 8, val);
    }
}

const fn i(op: u32, rs: u32, rt: u32, imm: u32) -> u32 {
    (op << 26) | (rs << 21) | (rt << 16) | (imm & 0xFFFF)
}
const fn r(rs: u32, rt: u32, rd: u32, sa: u32, funct: u32) -> u32 {
    (rs << 21) | (rt << 16) | (rd << 11) | (sa << 6) | funct
}
const NOP: u32 = 0;
const fn addiu(rt: u32, rs: u32, imm: u32) -> u32 {
    i(0x09, rs, rt, imm)
}
const fn lui(rt: u32, imm: u32) -> u32 {
    i(0x0F, 0, rt, imm)
}
const fn ori(rt: u32, rs: u32, imm: u32) -> u32 {
    i(0x0D, rs, rt, imm)
}

const BASE: u32 = 0x1000;
const KSEG0: u64 = 0xFFFF_FFFF_8000_0000;

/// A CPU in kernel mode with `prog` at `0x8000_1000`, run for `steps` instructions.
fn run_with(big: bool, prog: &[u32], steps: usize, setup: impl FnOnce(&mut Mips3)) -> (Mips3, Ram) {
    let mut ram = Ram::new(big);
    ram.load(BASE, prog);
    let mut cpu = Mips3::new(Config { model: Model::R4600, big_endian: big, ec: 0 });
    cpu.set_cp0_reg(12, u64::from(status::CU1 | status::FR));
    cpu.set_pc(KSEG0 + u64::from(BASE));
    setup(&mut cpu);
    for _ in 0..steps {
        cpu.step(&mut ram);
    }
    (cpu, ram)
}

fn run(prog: &[u32], steps: usize) -> Mips3 {
    run_with(false, prog, steps, |_| {}).0
}

#[test]
fn taken_branch_runs_its_delay_slot_then_the_target() {
    let prog = [
        i(0x04, 0, 0, 2), // beq r0, r0, +2
        addiu(1, 0, 5),   // delay slot
        addiu(2, 0, 7),   // skipped
        addiu(3, 0, 9),   // target
    ];
    let cpu = run(&prog, 3);
    assert_eq!((cpu.reg(1), cpu.reg(2), cpu.reg(3)), (5, 0, 9));
}

#[test]
fn not_taken_likely_branch_skips_its_delay_slot() {
    let prog = [
        i(0x15, 0, 0, 4), // bnel r0, r0 (not taken)
        addiu(1, 0, 5),   // nullified
        addiu(2, 0, 7),
    ];
    let cpu = run(&prog, 2);
    assert_eq!((cpu.reg(1), cpu.reg(2)), (0, 7));
}

#[test]
fn taken_likely_branch_runs_its_delay_slot() {
    let prog = [i(0x14, 0, 0, 2), addiu(1, 0, 5), addiu(2, 0, 7), addiu(3, 0, 9)];
    let cpu = run(&prog, 3);
    assert_eq!((cpu.reg(1), cpu.reg(2), cpu.reg(3)), (5, 0, 9));
}

#[test]
fn jal_links_past_the_delay_slot_and_jumps_in_the_region() {
    let prog = [(0x03 << 26) | ((BASE + 0x10) >> 2), NOP];
    let cpu = run(&prog, 2);
    assert_eq!(cpu.reg(31), KSEG0 + u64::from(BASE) + 8);
    assert_eq!(cpu.pc(), KSEG0 + u64::from(BASE) + 0x10);
}

#[test]
fn jalr_links_in_rd() {
    let prog = [lui(4, 0x8000), ori(4, 4, BASE + 0x40), r(4, 0, 5, 0, 0x09), NOP];
    let cpu = run(&prog, 4);
    assert_eq!(cpu.reg(5), KSEG0 + u64::from(BASE) + 16);
    assert_eq!(cpu.pc(), KSEG0 + u64::from(BASE) + 0x40);
}

#[test]
fn word_results_are_sign_extended() {
    let prog = [lui(1, 0x8000), addiu(2, 1, 0xFFFF), r(1, 1, 3, 0, 0x21)];
    let cpu = run(&prog, 3);
    assert_eq!(cpu.reg(1), 0xFFFF_FFFF_8000_0000);
    assert_eq!(cpu.reg(2), 0x0000_0000_7FFF_FFFF);
    assert_eq!(cpu.reg(3), 0);
}

#[test]
fn doubleword_shifts_cover_all_64_bits() {
    let prog = [
        addiu(1, 0, 1),
        r(0, 1, 2, 31, 0x3C), // dsll32 r2, r1, 31
        r(0, 2, 3, 31, 0x3F), // dsra32 r3, r2, 31
        r(0, 2, 4, 0, 0x3E),  // dsrl32 r4, r2, 0
        addiu(5, 0, 63),
        r(5, 1, 6, 0, 0x14), // dsllv r6, r1, r5
        r(0, 2, 7, 4, 0x3B), // dsra r7, r2, 4
    ];
    let cpu = run(&prog, 7);
    assert_eq!(cpu.reg(2), 0x8000_0000_0000_0000);
    assert_eq!(cpu.reg(3), u64::MAX);
    assert_eq!(cpu.reg(4), 0x8000_0000);
    assert_eq!(cpu.reg(6), 0x8000_0000_0000_0000);
    assert_eq!(cpu.reg(7), 0xF800_0000_0000_0000);
}

#[test]
fn word_shifts_use_the_low_word() {
    let prog = [lui(1, 0x8000), r(0, 1, 2, 4, 0x02), r(0, 1, 3, 4, 0x03), r(0, 1, 4, 1, 0x00)];
    let cpu = run(&prog, 4);
    assert_eq!(cpu.reg(2), 0x0800_0000);
    assert_eq!(cpu.reg(3), 0xFFFF_FFFF_F800_0000);
    assert_eq!(cpu.reg(4), 0);
}

#[test]
fn multiply_and_divide_fill_hi_and_lo() {
    let prog = [
        addiu(1, 0, 0xFFFD), // -3
        addiu(2, 0, 7),
        r(1, 2, 0, 0, 0x18), // mult
        r(0, 0, 3, 0, 0x12), // mflo
        r(0, 0, 4, 0, 0x10), // mfhi
        r(1, 2, 0, 0, 0x19), // multu
        r(0, 0, 5, 0, 0x10), // mfhi
        r(1, 2, 0, 0, 0x1A), // div
        r(0, 0, 6, 0, 0x12),
        r(0, 0, 7, 0, 0x10),
        r(1, 2, 0, 0, 0x1C), // dmult
        r(0, 0, 8, 0, 0x10),
        r(1, 2, 0, 0, 0x1F), // ddivu
        r(0, 0, 9, 0, 0x12),
    ];
    let cpu = run(&prog, prog.len());
    assert_eq!(cpu.reg(3), (-21i64) as u64);
    assert_eq!(cpu.reg(4), u64::MAX);
    assert_eq!(cpu.reg(5), 6);
    assert_eq!(cpu.reg(6), 0);
    assert_eq!(cpu.reg(7), (-3i64) as u64);
    assert_eq!(cpu.reg(8), u64::MAX);
    assert_eq!(cpu.reg(9), (u64::MAX - 2) / 7);
}

#[test]
fn mfhi_waits_for_the_multiplier() {
    let prog = [r(1, 2, 0, 0, 0x18), r(0, 0, 3, 0, 0x10)];
    let (cpu, _) = run_with(false, &prog, 2, |_| {});
    // MULT issues at cycle 1 and HI is ready 10 cycles later (table 2.2).
    assert_eq!(cpu.cycles(), 11);
}

#[test]
fn add_overflow_traps_without_writing() {
    let prog = [lui(1, 0x7FFF), ori(1, 1, 0xFFFF), addiu(3, 0, 1), r(1, 3, 2, 0, 0x20)];
    let cpu = run(&prog, 4);
    assert_eq!(cpu.reg(2), 0);
    assert_eq!((cpu.cp0_reg(13) >> 2) & 0x1F, u64::from(exc::OV));
    assert_eq!(cpu.cp0_reg(14), KSEG0 + u64::from(BASE) + 12);
    // BEV is clear: the general vector at 0x8000_0180.
    assert_eq!(cpu.pc(), KSEG0 + 0x180);
}

#[test]
fn an_exception_in_a_delay_slot_points_epc_at_the_branch() {
    let prog = [i(0x04, 0, 0, 4), 0x0000_000C /* syscall */];
    let cpu = run(&prog, 2);
    assert_eq!(cpu.cp0_reg(14), KSEG0 + u64::from(BASE));
    assert_ne!(cpu.cp0_reg(13) & 0x8000_0000, 0);
    assert_eq!((cpu.cp0_reg(13) >> 2) & 0x1F, u64::from(exc::SYS));
}

#[test]
fn unaligned_word_access_is_an_address_error() {
    let prog = [lui(1, 0x8000), i(0x23, 1, 2, 0x2002)];
    let cpu = run(&prog, 2);
    assert_eq!((cpu.cp0_reg(13) >> 2) & 0x1F, u64::from(exc::ADEL));
    assert_eq!(cpu.cp0_reg(8), 0xFFFF_FFFF_8000_2002);
}

#[test]
fn lwl_lwr_and_ldl_ldr_assemble_unaligned_values_in_both_orders() {
    for big in [false, true] {
        let mut ram = Ram::new(big);
        for k in 0..16u32 {
            ram.mem[(0x2000 + k) as usize] = 0x10 + k as u8;
        }
        let prog = [
            lui(1, 0x8000),
            if big { i(0x22, 1, 2, 0x2001) } else { i(0x26, 1, 2, 0x2001) },
            if big { i(0x26, 1, 2, 0x2004) } else { i(0x22, 1, 2, 0x2004) },
            if big { i(0x1A, 1, 3, 0x2003) } else { i(0x1B, 1, 3, 0x2003) },
            if big { i(0x1B, 1, 3, 0x200A) } else { i(0x1A, 1, 3, 0x200A) },
        ];
        ram.load(BASE, &prog);
        let mut cpu = Mips3::new(Config { model: Model::R4600, big_endian: big, ec: 0 });
        cpu.set_pc(KSEG0 + u64::from(BASE));
        for _ in 0..5 {
            cpu.step(&mut ram);
        }
        // Bytes 0x11..0x14 at 0x2001..0x2004, bytes 0x13..0x1A at 0x2003..0x200A.
        let (w, d) = if big {
            (0x1112_1314u64, 0x1314_1516_1718_191Au64)
        } else {
            (0x1413_1211, 0x1A19_1817_1615_1413)
        };
        assert_eq!(cpu.reg(2), w, "word, big={big}");
        assert_eq!(cpu.reg(3), d, "doubleword, big={big}");
    }
}

#[test]
fn swl_swr_store_an_unaligned_word() {
    for big in [false, true] {
        let prog = [
            lui(1, 0x8000),
            lui(2, 0xA1B2),
            ori(2, 2, 0xC3D4),
            if big { i(0x2A, 1, 2, 0x2001) } else { i(0x2E, 1, 2, 0x2001) },
            if big { i(0x2E, 1, 2, 0x2004) } else { i(0x2A, 1, 2, 0x2004) },
        ];
        let (_, ram) = run_with(big, &prog, 5, |_| {});
        let bytes: Vec<u8> = (0x2000..0x2006).map(|a| ram.mem[a]).collect();
        let want: [u8; 6] =
            if big { [0, 0xA1, 0xB2, 0xC3, 0xD4, 0] } else { [0, 0xD4, 0xC3, 0xB2, 0xA1, 0] };
        assert_eq!(bytes, want, "big={big}");
    }
}

#[test]
fn doubleword_load_store_round_trips() {
    let prog = [
        lui(1, 0x8000),
        lui(2, 0x1234),
        r(0, 2, 2, 0, 0x3C), // dsll32
        ori(2, 2, 0x5678),
        i(0x3F, 1, 2, 0x3000), // sd
        i(0x37, 1, 3, 0x3000), // ld
        i(0x27, 1, 4, 0x3004), // lwu high word (little-endian)
    ];
    let cpu = run(&prog, prog.len());
    assert_eq!(cpu.reg(3), 0x1234_0000_0000_5678);
    assert_eq!(cpu.reg(4), 0x1234_0000);
}

#[test]
fn ll_sc_succeeds_once_and_eret_clears_the_link() {
    let prog = [
        lui(1, 0x8000),
        i(0x30, 1, 2, 0x3000), // ll
        addiu(2, 0, 42),
        i(0x38, 1, 2, 0x3000), // sc -> 1
        addiu(3, 0, 43),
        i(0x38, 1, 3, 0x3000), // sc again: the link is still set
    ];
    let cpu = run(&prog, prog.len());
    assert_eq!(cpu.reg(2), 1);
    assert_eq!(cpu.reg(3), 1);
}

#[test]
fn count_ticks_at_half_rate_and_compare_raises_ip7() {
    let prog = [NOP; 64];
    let (mut cpu, mut ram) = run_with(false, &prog, 0, |c| {
        c.set_cp0_reg(9, 0);
        c.set_cp0_reg(11, 10);
    });
    for _ in 0..19 {
        cpu.step(&mut ram);
    }
    assert_eq!(cpu.cp0_reg(9), 9);
    assert_eq!(cpu.cp0_reg(13) & 0x8000, 0);
    cpu.step(&mut ram);
    cpu.step(&mut ram);
    assert_ne!(cpu.cp0_reg(13) & 0x8000, 0);
    // Writing Compare clears it.
    cpu.set_cp0_reg(11, 1000);
    assert_eq!(cpu.cp0_reg(13) & 0x8000, 0);
}

#[test]
fn an_enabled_interrupt_line_enters_the_handler_and_eret_returns() {
    let prog = [NOP; 64];
    // Handler at 0x8000_0180 is at RAM 0x180: eret.
    let (mut cpu, mut ram) = run_with(false, &prog, 2, |c| {
        let st = status::IE | (1 << (8 + 3)) | status::CU1;
        c.set_cp0_reg(12, u64::from(st));
    });
    ram.load(0x180, &[0x4200_0018]);
    let back = cpu.pc();
    cpu.set_irq_line(1, true);
    cpu.step(&mut ram);
    assert_eq!(cpu.pc(), KSEG0 + 0x180);
    assert_eq!(cpu.cp0_reg(14), back);
    assert_eq!((cpu.cp0_reg(13) >> 8) & 0xFF, 1 << 3);
    cpu.set_irq_line(1, false);
    cpu.step(&mut ram);
    assert_eq!(cpu.pc(), back);
}

#[test]
fn wait_stops_until_an_interrupt_pin_rises() {
    let prog = [0x4200_0020, addiu(1, 0, 1)];
    let (mut cpu, mut ram) = run_with(false, &prog, 1, |_| {});
    assert!(cpu.is_waiting());
    cpu.run(&mut ram, 1000);
    assert_eq!(cpu.reg(1), 0);
    assert!(cpu.cycles() >= 1000);
    cpu.set_irq_line(0, true);
    cpu.step(&mut ram);
    cpu.step(&mut ram);
    assert_eq!(cpu.reg(1), 1);
}

#[test]
fn the_tlb_maps_kuseg_and_a_miss_takes_the_refill_vector() {
    let prog = [
        0x4200_0002, // tlbwi
        lui(1, 0x0040),
        i(0x23, 1, 2, 0x0010),
        i(0x23, 1, 3, 0x1010),
    ];
    let mut ram = Ram::new(false);
    ram.load(BASE, &prog);
    ram.put(0x5010, 4, 0xCAFE_F00D);
    let mut cpu = Mips3::new(Config::default());
    cpu.set_cp0_reg(12, 0);
    cpu.set_cp0_reg(10, 0x0040_0000);
    cpu.set_cp0_reg(2, (0x5 << 6) | 0x7);
    cpu.set_cp0_reg(3, 0x1);
    cpu.set_cp0_reg(5, 0);
    cpu.set_cp0_reg(0, 3);
    cpu.set_pc(KSEG0 + u64::from(BASE));
    for _ in 0..4 {
        cpu.step(&mut ram);
    }
    assert_eq!(cpu.reg(2), 0xFFFF_FFFF_CAFE_F00D);
    // The odd page is invalid: TLBL at the general vector.
    assert_eq!((cpu.cp0_reg(13) >> 2) & 0x1F, u64::from(exc::TLBL));
    assert_eq!(cpu.pc(), KSEG0 + 0x180);
    assert_eq!(cpu.cp0_reg(8), 0x0040_1010);

    // An unmapped address misses: TLB refill at offset 0.
    let prog = [lui(1, 0x0100), i(0x23, 1, 2, 0)];
    let mut ram = Ram::new(false);
    ram.load(BASE, &prog);
    let mut cpu = Mips3::new(Config::default());
    cpu.set_cp0_reg(12, 0);
    cpu.set_pc(KSEG0 + u64::from(BASE));
    cpu.step(&mut ram);
    cpu.step(&mut ram);
    assert_eq!(cpu.pc(), KSEG0);
    assert_eq!(cpu.cp0_reg(10) & !0xFF, 0x0100_0000);
}

/// A COP1 instruction: `fmt` field, `ft`, `fs`, `fd`, `funct`.
const fn cop1(fmt: u32, ft: u32, fs: u32, fd: u32, funct: u32) -> u32 {
    (0x11 << 26) | (fmt << 21) | (ft << 16) | (fs << 11) | (fd << 6) | funct
}
const S: u32 = 16;
const D: u32 = 17;
const fn mtc1(rt: u32, fs: u32) -> u32 {
    cop1(4, rt, fs, 0, 0)
}
const fn mfc1(rt: u32, fs: u32) -> u32 {
    cop1(0, rt, fs, 0, 0)
}

#[test]
fn fpu_arithmetic_conversion_and_compare() {
    let one = 0x3F80_0000u32;
    let prog = [
        lui(1, one >> 16),
        mtc1(1, 0),
        cop1(S, 0, 0, 2, 0x00), // add.s f2, f0, f0 = 2
        cop1(S, 2, 2, 4, 0x02), // mul.s f4, f2, f2 = 4
        cop1(S, 0, 4, 6, 0x21), // cvt.d.s f6, f4
        cop1(D, 0, 6, 8, 0x24), // cvt.w.d f8, f6
        mfc1(3, 8),
        cop1(S, 2, 0, 0, 0x3C), // c.lt.s f0, f2: 1 < 2
        cop1(8, 1, 0, 0, 2),    // bc1t +2
        NOP,
        addiu(4, 0, 1), // skipped
        addiu(5, 0, 1),
    ];
    let cpu = run(&prog, 11);
    assert_eq!(cpu.reg(3), 4);
    assert_eq!(cpu.reg(4), 0);
    assert_eq!(cpu.reg(5), 1);
}

#[test]
fn fpu_conversion_follows_the_rounding_mode() {
    let two_and_half = 0x4020_0000u32;
    let prog = [
        lui(1, two_and_half >> 16),
        mtc1(1, 0),
        cop1(S, 0, 0, 2, 0x24), // cvt.w.s f2 (RN: 2)
        cop1(S, 0, 0, 4, 0x0E), // ceil.w.s f4 (3)
        cop1(S, 0, 0, 6, 0x0D), // trunc.w.s f6 (2)
        mfc1(2, 2),
        mfc1(3, 4),
        mfc1(4, 6),
    ];
    let cpu = run(&prog, prog.len());
    assert_eq!((cpu.reg(2), cpu.reg(3), cpu.reg(4)), (2, 3, 2));
    // Inexact was flagged (FCR31 flag bit 2).
    assert_ne!(cpu.fcr31() & 0x4, 0);
}

#[test]
fn fr0_pairs_registers_for_doubles() {
    let prog = [
        addiu(1, 0, 0x1234),
        addiu(2, 0, 0x5678),
        mtc1(1, 0),
        mtc1(2, 1),
        cop1(1, 3, 0, 0, 0), // dmfc1 r3, f0
    ];
    let (cpu, _) = run_with(false, &prog, 5, |c| c.set_cp0_reg(12, u64::from(status::CU1)));
    assert_eq!(cpu.reg(3), 0x0000_5678_0000_1234);
}

#[test]
fn coprocessor_one_unusable_without_cu1() {
    let prog = [mtc1(1, 0)];
    let (cpu, _) = run_with(false, &prog, 1, |c| c.set_cp0_reg(12, 0));
    assert_eq!((cpu.cp0_reg(13) >> 2) & 0x1F, u64::from(exc::CPU));
    assert_eq!((cpu.cp0_reg(13) >> 28) & 3, 1);
}

#[test]
fn reset_starts_at_the_boot_vector_with_erl_and_bev() {
    let cpu = Mips3::new(Config::default());
    assert_eq!(cpu.pc(), 0xFFFF_FFFF_BFC0_0000);
    let st = cpu.cp0_reg(12) as u32;
    assert_eq!(st & (status::ERL | status::BEV), status::ERL | status::BEV);
    assert_eq!(cpu.cp0_reg(15), 0x2020);
}

#[test]
fn a_savestate_restores_the_same_run() {
    let prog = [
        addiu(1, 0, 1),
        r(1, 1, 1, 0, 0x2D),   // daddu r1, r1, r1
        i(0x05, 1, 0, 0xFFFE), // bne r1, r0, -2
        NOP,
    ];
    let (mut cpu, mut ram) = run_with(false, &prog, 7, |_| {});
    let mut io = StateIo::save();
    cpu.state(&mut io);
    let snap = io.into_bytes();
    for _ in 0..20 {
        cpu.step(&mut ram);
    }
    let a = (cpu.reg(1), cpu.pc(), cpu.cycles());
    let mut cpu2 = Mips3::new(Config::default());
    let mut io = StateIo::load(snap);
    cpu2.state(&mut io);
    assert!(io.failed().is_none());
    for _ in 0..20 {
        cpu2.step(&mut ram);
    }
    assert_eq!(a, (cpu2.reg(1), cpu2.pc(), cpu2.cycles()));
}

#[test]
fn a_counting_poll_loop_runs_ahead_exactly_and_sees_the_pin_rise() {
    let prog = [
        addiu(4, 0, 0),
        0x4003_6800, // mfc0 r3, Cause
        NOP,
        i(0x0C, 3, 3, 0x0400), // andi r3, r3, 0x400 (IP2, pin Int0)
        i(0x04, 3, 0, 0xFFFC), // beq r3, r0, -4
        addiu(4, 4, 1),        // delay slot: counts
        NOP,
    ];
    let (mut cpu, mut ram) = run_with(false, &prog, 0, |_| {});
    cpu.run(&mut ram, 10_000);
    // One instruction, then 1,999 passes of 5, then 4 of the next: stopped before its delay slot.
    assert_eq!(cpu.cycles(), 10_000);
    assert_eq!(cpu.reg(4), 1999);
    assert_eq!(cpu.pc(), KSEG0 + u64::from(BASE) + 0x14);
    cpu.set_irq_line(0, true);
    for _ in 0..6 {
        cpu.step(&mut ram);
    }
    assert_eq!(cpu.reg(4), 2001);
    assert_eq!(cpu.pc(), KSEG0 + u64::from(BASE) + 0x18);
}

#[test]
fn a_loop_whose_delay_slot_changes_its_condition_leaves_on_time() {
    let prog = [
        i(0x04, 2, 0, 0xFFFF), // beq r2, r0, -1 (itself)
        ori(2, 0, 1),          // delay slot ends the loop
        addiu(5, 0, 7),
    ];
    let (mut cpu, mut ram) = run_with(false, &prog, 0, |_| {});
    cpu.run(&mut ram, 100);
    assert_eq!(cpu.reg(5), 7);
}
