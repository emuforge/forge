//! Comprehensive integration test suite for `forge-m68020`.

use std::collections::HashMap;

use forge_m68020::{
    Bus, Cpu, Model, SR_C, SR_M, SR_N, SR_S, SR_T0, SR_T1, SR_V, SR_X, SR_Z, vector,
};
use forge_state::{StateIo, Stateful};

/// Sparse byte-addressed test bus supporting full 32-bit addresses, function codes,
/// vectored/autovectored IRQs, and peripheral reset tracking.
struct TestBus {
    mem: HashMap<u32, u8>,
    space_log: Vec<(bool, u8, u32)>,
    irq_level: u8,
    irq_vector: Option<u8>,
    reset_count: u32,
}

impl TestBus {
    fn new() -> Self {
        Self {
            mem: HashMap::new(),
            space_log: Vec::new(),
            irq_level: 0,
            irq_vector: None,
            reset_count: 0,
        }
    }

    fn write_words(&mut self, mut addr: u32, words: &[u16]) {
        for &w in words {
            self.write_u16(addr, w, 0);
            addr = addr.wrapping_add(2);
        }
    }

    fn set_vector(&mut self, vbr: u32, vec: u8, handler: u32) {
        self.write_u32(vbr.wrapping_add(u32::from(vec) * 4), handler, 0);
    }
}

impl Bus for TestBus {
    fn read_u8(&mut self, addr: u32, _at: u64) -> u8 {
        self.mem.get(&addr).copied().unwrap_or(0)
    }

    fn write_u8(&mut self, addr: u32, val: u8, _at: u64) {
        self.mem.insert(addr, val);
    }

    fn read_space_u8(&mut self, fc: u8, addr: u32, at: u64) -> u8 {
        self.space_log.push((false, fc, addr));
        self.read_u8(addr, at)
    }

    fn read_space_u16(&mut self, fc: u8, addr: u32, at: u64) -> u16 {
        self.space_log.push((false, fc, addr));
        self.read_u16(addr, at)
    }

    fn read_space_u32(&mut self, fc: u8, addr: u32, at: u64) -> u32 {
        self.space_log.push((false, fc, addr));
        self.read_u32(addr, at)
    }

    fn write_space_u8(&mut self, fc: u8, addr: u32, val: u8, at: u64) {
        self.space_log.push((true, fc, addr));
        self.write_u8(addr, val, at);
    }

    fn write_space_u16(&mut self, fc: u8, addr: u32, val: u16, at: u64) {
        self.space_log.push((true, fc, addr));
        self.write_u16(addr, val, at);
    }

    fn write_space_u32(&mut self, fc: u8, addr: u32, val: u32, at: u64) {
        self.space_log.push((true, fc, addr));
        self.write_u32(addr, val, at);
    }

    fn ipl(&mut self, _at: u64) -> u8 {
        self.irq_level
    }

    fn next_interrupt(&mut self, at: u64) -> u64 {
        if self.irq_level != 0 { at } else { u64::MAX }
    }

    fn acknowledge_irq(&mut self, _level: u8, _at: u64) -> Option<u8> {
        self.irq_vector
    }

    fn reset_peripherals(&mut self, _at: u64) {
        self.reset_count += 1;
    }
}

fn setup_cpu(model: Model, code_addr: u32, words: &[u16]) -> (Cpu, TestBus) {
    let mut bus = TestBus::new();
    bus.write_u32(0x0000_0000, 0x0001_0000, 0); // Initial ISP
    bus.write_u32(0x0000_0004, code_addr, 0); // Initial PC
    bus.write_words(code_addr, words);
    let mut cpu = Cpu::new(model);
    cpu.reset(&mut bus);
    (cpu, bus)
}

#[test]
fn reset_and_base_68000_alu_loop() {
    // Sum 1..=5 in D0 using DBRA:
    //   MOVEQ #0, D0         ; 0x7000
    //   MOVEQ #5, D1         ; 0x7205
    // loop:
    //   ADD.L D1, D0         ; 0xD081
    //   SUBQ.L #1, D1        ; 0x5381
    //   BNE.S loop (-4)      ; 0x66FA
    //   NOP                  ; 0x4E71
    let (mut cpu, mut bus) =
        setup_cpu(Model::Mc68020, 0x1000, &[0x7000, 0x7205, 0xD081, 0x5381, 0x66FA, 0x4E71]);
    assert_eq!(cpu.isp, 0x0001_0000);
    assert_eq!(cpu.a[7], 0x0001_0000);
    assert_eq!(cpu.pc, 0x1000);
    assert_eq!(cpu.sr, 0x2700);
    assert_eq!(cpu.vbr, 0);

    cpu.run_while(&mut bus, 10_000, |c| c.pc != 0x100C);
    assert_eq!(cpu.d[0], 15);
    assert_eq!(cpu.d[1], 0);
    assert_ne!(cpu.sr & SR_Z, 0);
}

#[test]
fn base_68000_bcd_movep_movem_shifts_and_reset_peripherals() {
    let mut bus = TestBus::new();
    // ABCD D1, D0 (0xC101); SBCD D2, D0 (0x8102); RESET (0x4E70)
    let (mut cpu, _) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    bus.write_words(0x1000, &[0xC101, 0x8102, 0x4E70]);
    cpu.pc = 0x1000;
    cpu.d[0] = 0x25;
    cpu.d[1] = 0x38;
    cpu.d[2] = 0x19;
    cpu.set_ccr(0);

    cpu.step(&mut bus); // 25 + 38 = 63 BCD
    assert_eq!(cpu.d[0] & 0xFF, 0x63);
    cpu.step(&mut bus); // 63 - 19 = 44 BCD
    assert_eq!(cpu.d[0] & 0xFF, 0x44);
    cpu.step(&mut bus); // RESET
    assert_eq!(bus.reset_count, 1);

    // MOVEP.L D0, (0, A0) = 0x01C8 0x0000; MOVEP.L (0, A0), D3 = 0x0748 0x0000
    bus.write_words(0x2000, &[0x01C8, 0x0000, 0x0748, 0x0000]);
    cpu.pc = 0x2000;
    cpu.a[0] = 0x4000;
    cpu.d[0] = 0x1234_5678;
    cpu.step(&mut bus);
    assert_eq!(bus.read_u8(0x4000, 0), 0x12);
    assert_eq!(bus.read_u8(0x4002, 0), 0x34);
    assert_eq!(bus.read_u8(0x4004, 0), 0x56);
    assert_eq!(bus.read_u8(0x4006, 0), 0x78);
    cpu.step(&mut bus);
    assert_eq!(cpu.d[3], 0x1234_5678);

    // MOVEM.L D0/A0, -(A0): mask bit 15 = D0, bit 7 = A0 -> 0x8080
    // On MC68020, A0 written is initial_a0 - 4.
    // MOVEM.L (A1)+, D4/A1: mask bit 4 = D4, bit 9 = A1 -> 0x0210
    // The value loaded into A1 is ignored: A1 ends at the post-incremented address.
    bus.write_words(0x2100, &[0x48E0, 0x8080, 0x4CD9, 0x0210]);
    cpu.pc = 0x2100;
    cpu.a[0] = 0x5010;
    cpu.d[0] = 0xAAAA_BBBB;
    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 0x5008);
    assert_eq!(bus.read_u32(0x5008, 0), 0xAAAA_BBBB);
    assert_eq!(bus.read_u32(0x500C, 0), 0x500C); // initial_a0 - 4 on MC68020

    bus.write_u32(0x6000, 0xDEAD_BEEF, 0);
    bus.write_u32(0x6004, 0x0000_7777, 0);
    cpu.a[1] = 0x6000;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[4], 0xDEAD_BEEF);
    assert_eq!(cpu.a[1], 0x6008);
}

#[test]
fn unaligned_data_access_allowed_and_odd_pc_faults() {
    // MOVE.L #$11223344, ($3001).W  -> 0x21FC 0x1122 0x3344 0x3001
    // MOVE.L ($3001).W, D0          -> 0x2038 0x3001
    // MOVE.W ($3003).W, D1          -> 0x3238 0x3003
    // JMP ($4001).W                 -> 0x4EF8 0x4001 (sets PC odd)
    let (mut cpu, mut bus) = setup_cpu(
        Model::Mc68020,
        0x1000,
        &[0x21FC, 0x1122, 0x3344, 0x3001, 0x2038, 0x3001, 0x3238, 0x3003, 0x4EF8, 0x4001],
    );
    bus.set_vector(0, vector::ADDRESS_ERROR, 0x5000);
    bus.write_words(0x5000, &[0x4E71]); // NOP

    cpu.step(&mut bus); // MOVE.L to odd 0x3001
    assert_eq!(bus.read_u8(0x3001, 0), 0x11);
    assert_eq!(bus.read_u8(0x3004, 0), 0x44);

    cpu.step(&mut bus); // MOVE.L from odd 0x3001
    assert_eq!(cpu.d[0], 0x1122_3344);

    cpu.step(&mut bus); // MOVE.W from odd 0x3003
    assert_eq!(cpu.d[1] & 0xFFFF, 0x3344);

    cpu.step(&mut bus); // JMP to odd 0x4001
    assert_eq!(cpu.pc, 0x4001);

    cpu.step(&mut bus); // Prefetch at odd PC raises Address Error (vector 3, Format $A)
    assert_eq!(cpu.pc, 0x5000);
    let sp = cpu.sp();
    assert_eq!(bus.read_u16(sp + 6, 0), 0xA000 | (u16::from(vector::ADDRESS_ERROR) * 4));
    assert_eq!(bus.read_u32(sp + 16, 0), 0x4001);
}

#[test]
fn ea_scaled_brief_and_full_memory_indirect_modes() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);

    // 1. Brief extension word with scale *1, *2, *4, *8:
    //    LEA (4, A0, D0.L*4), A1 -> opcode 0x43F0, ext = 0(D) 000(D0) 1(L) 10(*4) 0(brief) 0x04 = 0x0C04
    //    LEA (-2, A0, D1.W*8), A2 -> opcode 0x45F0, ext = 0(D) 001(D1) 0(W) 11(*8) 0(brief) 0xFE = 0x16FE
    bus.write_words(0x1000, &[0x43F0, 0x0C04, 0x45F0, 0x16FE]);
    cpu.pc = 0x1000;
    cpu.a[0] = 0x2000;
    cpu.d[0] = 0x10;
    cpu.d[1] = 0xFFFF_FFFC; // word = -4
    cpu.step(&mut bus);
    assert_eq!(cpu.a[1], 0x2000 + 4 + 0x10 * 4);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[2], 0x2000u32.wrapping_sub(2).wrapping_sub(4 * 8));

    // 2. Full extension word: Pre-indexed memory indirect with word BD and word OD:
    //    MOVE.L ([$0010, A0, D0.L*4], $0020), D2
    //    opcode: MOVE.L (mode 6, reg 0), D2 -> 0x2430
    //    ext: D0(0000) L(1) *4(10) Full(1) BS=0 IS=0 BD=word(10) 0 I/IS=pre+wordOD(010)
    //       = 0b0000_1101_0010_0010 = 0x0D22
    //    bd = 0x0010, od = 0x0020
    bus.write_u32(0x2000 + 0x10 + 0x10 * 4, 0x7000, 0);
    bus.write_u32(0x7020, 0xCAFE_BABE, 0);
    bus.write_words(0x1100, &[0x2430, 0x0D22, 0x0010, 0x0020]);
    cpu.pc = 0x1100;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[2], 0xCAFE_BABE);

    // 3. Full extension word: Post-indexed memory indirect with long BD and long OD:
    //    MOVE.L ([$0000_0100, A0], D0.L*2, $0000_0008), D3
    //    ext: D0(0000) L(1) *2(01) Full(1) BS=0 IS=0 BD=long(11) 0 I/IS=post+longOD(111)
    //       = 0b0000_1011_0011_0111 = 0x0B37
    bus.write_u32(0x2100, 0x8000, 0);
    bus.write_u32(0x8000 + 0x10 * 2 + 8, 0x1357_2468, 0);
    bus.write_words(0x1200, &[0x2630, 0x0B37, 0x0000, 0x0100, 0x0000, 0x0008]);
    cpu.pc = 0x1200;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[3], 0x1357_2468);

    // 4. Suppressed base (BS=1) and suppressed index (IS=1) with memory indirect:
    //    MOVE.L ([$0000_9000]), D4
    //    ext: BS=1(0x80) IS=1(0x40) Full(0x100) BD=long(0x30) I/IS=ind+nullOD(0x01) = 0x01F1
    bus.write_u32(0x9000, 0xA000, 0);
    bus.write_u32(0xA000, 0xF00D_FACE, 0);
    bus.write_words(0x1300, &[0x2830, 0x01F1, 0x0000, 0x9000]);
    cpu.pc = 0x1300;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[4], 0xF00D_FACE);

    // 5. PC-relative memory indirect post-indexed:
    //    At 0x1400: MOVE.L ([$0020, PC], D0.L*4, $0004), D5
    //    opcode: 0x2A3B (mode 7 reg 3 -> D5)
    //    ext at 0x1402 -> base = 0x1402; ptr at 0x1422 -> points to 0xB000
    //    ext = D0(0000) L(1) *4(10) Full(1) BS=0 IS=0 BD=word(10) 0 I/IS=post+wordOD(110) = 0x0D26
    bus.write_u32(0x1422, 0xB000, 0);
    bus.write_u32(0xB000 + 0x10 * 4 + 4, 0xBEEF_4321, 0);
    bus.write_words(0x1400, &[0x2A3B, 0x0D26, 0x0020, 0x0004]);
    cpu.pc = 0x1400;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[5], 0xBEEF_4321);

    // 6. Zero-PC (ZPC: mode 7 reg 3, BS=1, IS=1, BD=long, no indirection):
    //    LEA ($0001_2345, ZPC), A3 -> opcode 0x47FB, ext = 0x01F0
    bus.write_words(0x1500, &[0x47FB, 0x01F0, 0x0001, 0x2345]);
    cpu.pc = 0x1500;
    cpu.step(&mut bus);
    assert_eq!(cpu.a[3], 0x0001_2345);
}

#[test]
fn mul_l_and_div_l_32_and_64_bit() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    bus.set_vector(0, vector::ZERO_DIVIDE, 0x8000);

    // MULU.L D1, D0 (32->32): opcode 0x4C01, ext: Dl=0, S=0, Size=0, Dh=0 -> 0x0000
    bus.write_words(0x1000, &[0x4C01, 0x0000]);
    cpu.pc = 0x1000;
    cpu.d[0] = 0x0001_0000;
    cpu.d[1] = 0x0002_0000; // overflows 32 bits -> 0x0002_0000_0000
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0);
    assert_ne!(cpu.sr & SR_V, 0);
    assert_ne!(cpu.sr & SR_Z, 0);
    assert_eq!(cpu.sr & SR_C, 0);

    // MULU.L D1, D2:D0 (32->64): opcode 0x4C01, ext: Dl=0, S=0, Size=1, Dh=2 -> 0x0402
    bus.write_words(0x1010, &[0x4C01, 0x0402]);
    cpu.pc = 0x1010;
    cpu.d[0] = 0xFFFF_FFFF;
    cpu.d[1] = 0xFFFF_FFFF;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[2], 0xFFFF_FFFE);
    assert_eq!(cpu.d[0], 0x0000_0001);
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & SR_V, 0);

    // MULS.L D1, D2:D0 (32->64 signed): opcode 0x4C01, ext: Dl=0, S=1, Size=1, Dh=2 -> 0x0C02
    bus.write_words(0x1020, &[0x4C01, 0x0C02]);
    cpu.pc = 0x1020;
    cpu.d[0] = (-100_000i32) as u32;
    cpu.d[1] = 50_000;
    cpu.step(&mut bus);
    let prod = ((u64::from(cpu.d[2]) << 32) | u64::from(cpu.d[0])) as i64;
    assert_eq!(prod, -5_000_000_000i64);
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & SR_V, 0);

    // MULS.L D1, D0 (32->32 signed overflow): ext = 0x0800
    bus.write_words(0x1030, &[0x4C01, 0x0800]);
    cpu.pc = 0x1030;
    cpu.d[0] = 0x4000_0000;
    cpu.d[1] = 4;
    cpu.step(&mut bus);
    assert_ne!(cpu.sr & SR_V, 0);

    // DIVU.L D1, D2:D0 (64/32 unsigned): opcode 0x4C41, ext: Dq=0, S=0, Size=1, Dr=2 -> 0x0402
    bus.write_words(0x1040, &[0x4C41, 0x0402]);
    cpu.pc = 0x1040;
    let dvd: u64 = 10_000_000_007;
    cpu.d[2] = (dvd >> 32) as u32;
    cpu.d[0] = dvd as u32;
    cpu.d[1] = 10;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 1_000_000_000);
    assert_eq!(cpu.d[2], 7);
    assert_eq!(cpu.sr & (SR_V | SR_C | SR_N | SR_Z), 0);

    // DIVS.L D1, D2:D0 (64/32 signed negative dividend): ext = 0x0C02
    bus.write_words(0x1050, &[0x4C41, 0x0C02]);
    cpu.pc = 0x1050;
    let sdvd = (-10_000_000_007i64) as u64;
    cpu.d[2] = (sdvd >> 32) as u32;
    cpu.d[0] = sdvd as u32;
    cpu.d[1] = 10;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0] as i32, -1_000_000_000);
    assert_eq!(cpu.d[2] as i32, -7);
    assert_ne!(cpu.sr & SR_N, 0);

    // DIVSL.L D1, D2:D0 (32/32 signed with remainder): ext: Dq=0, S=1, Size=0, Dr=2 -> 0x0802
    bus.write_words(0x1060, &[0x4C41, 0x0802]);
    cpu.pc = 0x1060;
    cpu.d[0] = (-103i32) as u32;
    cpu.d[2] = 0x9999_9999; // ignored for 32/32 dividend, receives remainder
    cpu.d[1] = 10;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0] as i32, -10);
    assert_eq!(cpu.d[2] as i32, -3);

    // DIVS.L overflow (i64::MIN / -1): V=1, C=0, registers unchanged!
    bus.write_words(0x1070, &[0x4C41, 0x0C02]);
    cpu.pc = 0x1070;
    cpu.d[2] = 0x8000_0000;
    cpu.d[0] = 0x0000_0000;
    cpu.d[1] = 0xFFFF_FFFF;
    cpu.step(&mut bus);
    assert_ne!(cpu.sr & SR_V, 0);
    assert_eq!(cpu.sr & SR_C, 0);
    assert_eq!(cpu.d[2], 0x8000_0000);
    assert_eq!(cpu.d[0], 0x0000_0000);

    // DIVU.L divide by zero: takes Format $2 vector 5, registers unchanged!
    bus.write_words(0x1080, &[0x4C41, 0x0000]);
    cpu.pc = 0x1080;
    cpu.d[0] = 0x1234_5678;
    cpu.d[1] = 0;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x8000);
    assert_eq!(cpu.d[0], 0x1234_5678);
    let sp = cpu.sp();
    assert_eq!(bus.read_u32(sp + 2, 0), 0x1084); // next PC
    assert_eq!(bus.read_u16(sp + 6, 0), 0x2000 | (u16::from(vector::ZERO_DIVIDE) * 4));
    assert_eq!(bus.read_u32(sp + 8, 0), 0x1080); // instr address
}

#[test]
fn bitfield_register_all_eight_ops_and_wraparound() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);

    // Helper: ext word = (reg << 12) | (do_bit << 11) | (off << 6) | (dw_bit << 5) | width
    let bf_ext = |reg: u16, do_reg: bool, off: u16, dw_reg: bool, w: u16| -> u16 {
        ((reg & 7) << 12)
            | (u16::from(do_reg) << 11)
            | ((off & 31) << 6)
            | (u16::from(dw_reg) << 5)
            | (w & 31)
    };

    // 1. BFTST D0{4:8} -> 0xE8C0
    // 2. BFEXTU D0{4:8}, D1 -> 0xE9C0
    // 3. BFEXTS D0{4:8}, D2 -> 0xEBC0
    // 4. BFFFO D0{4:8}, D3 -> 0xEDC0
    // 5. BFCHG D0{28:8} (wraps across bit 31 -> bit 0!) -> 0xEAC0
    // 6. BFCLR D0{28:8} -> 0xECC0
    // 7. BFSET D0{28:8} -> 0xEEC0
    // 8. BFINS D4, D0{28:8} -> 0xEFC0
    bus.write_words(
        0x1000,
        &[
            0xE8C0,
            bf_ext(0, false, 4, false, 8),
            0xE9C0,
            bf_ext(1, false, 4, false, 8),
            0xEBC0,
            bf_ext(2, false, 4, false, 8),
            0xEDC0,
            bf_ext(3, false, 4, false, 8),
            0xEAC0,
            bf_ext(0, false, 28, false, 8),
            0xECC0,
            bf_ext(0, false, 28, false, 8),
            0xEEC0,
            bf_ext(0, false, 28, false, 8),
            0xEFC0,
            bf_ext(4, false, 28, false, 8),
        ],
    );

    cpu.pc = 0x1000;
    cpu.d[0] = 0x19A4_5678; // bits 4..11 = 0x9A (MSB=1, first 1 at index 0 -> offset 4)
    cpu.d[4] = 0x0000_00AB;

    // BFTST: 0x9A -> N=1, Z=0
    cpu.step(&mut bus);
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & SR_Z, 0);

    // BFEXTU -> D1 = 0x9A
    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 0x0000_009A);

    // BFEXTS -> D2 = sign-extended 0x9A = 0xFFFF_FF9A
    cpu.step(&mut bus);
    assert_eq!(cpu.d[2], 0xFFFF_FF9A);

    // BFFFO -> D3 = 4 (first 1 bit at offset 4)
    cpu.step(&mut bus);
    assert_eq!(cpu.d[3], 4);

    // BFCHG D0{28:8}: toggles nibbles at bits 28..31 (8->7) and 0..3 (1->E)
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0xE9A4_5677);

    // BFCLR D0{28:8}: clears nibbles at bits 28..31 and 0..3
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0x09A4_5670);

    // BFSET D0{28:8}: sets nibbles at bits 28..31 and 0..3
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0xF9A4_567F);

    // BFINS D4(0xAB), D0{28:8}: bits 28..31 = 0xA, bits 0..3 = 0xB
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0xB9A4_567A);
    assert_ne!(cpu.sr & SR_N, 0); // MSB of 0xAB is 1
    assert_eq!(cpu.sr & SR_Z, 0);

    // Dynamic negative offset + width=0 (meaning 32) on BFFFO all-zero -> offset + 32:
    bus.write_words(0x1100, &[0xEDC0, bf_ext(5, true, 6, true, 7)]);
    cpu.pc = 0x1100;
    cpu.d[0] = 0;
    cpu.d[6] = (-10i32) as u32;
    cpu.d[7] = 0; // width = 32
    cpu.step(&mut bus);
    assert_eq!(cpu.d[5] as i32, 22); // -10 + 32
    assert_ne!(cpu.sr & SR_Z, 0);
}

#[test]
fn bitfield_memory_five_byte_span_and_negative_offset() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);

    // 5 bytes at 0x3000..=0x3004:
    // Bit offset 7, width 32 (encoded as 0) spans bit 7 of 0x3000 through bit 6 of 0x3004!
    let data = [0x81u8, 0x23, 0x45, 0x67, 0x89];
    for (i, &b) in data.iter().enumerate() {
        bus.write_u8(0x3000 + i as u32, b, 0);
    }
    // Expected 32-bit field starting at bit 7 of 0x81_23_45_67_89:
    // top bit = bit 0 of 0x81 (1), then 0x23, 0x45, 0x67, then top 7 bits of 0x89 (0b1000_100)
    // = (0x81_23_45_67_89u64 << 7) >> 8 = 0x91_A2_B3_C4! Wait let's compute bit-exact:
    // 0x81 = 1000_0001 -> bit 7 is 1
    // 0x23 = 0010_0011 -> bits 8..15
    // 0x45 = 0100_0101 -> bits 16..23
    // 0x67 = 0110_0111 -> bits 24..31
    // 0x89 = 1000_1001 -> top 7 bits = 1000_100
    // Concatenated 32 bits: 1_0010001_1_0100010_1_0110011_1_1000100
    // Hex: 1001_0001 1010_0010 1011_0011 1100_0100 = 0x91A2_B3C4!
    let ext_32_at_7: u16 = (1 << 12) | (7 << 6); // Dn=D1, off=7, width=0(32)
    // BFEXTU (A0){7:32}, D1 -> opcode 0xE9D0 (mode 2 reg 0)
    // BFINS D2, (A0){7:32}  -> opcode 0xEFD0, ext with Dn=D2
    // BFFFO (A0){D3:D4}, D5 -> opcode 0xEDD0 (with negative D3 = -13!)
    let ext_ins: u16 = (2 << 12) | (7 << 6);
    let ext_neg_ffo: u16 = (5 << 12) | (1 << 11) | (3 << 6) | (1 << 5) | 4;

    bus.write_words(0x1000, &[0xE9D0, ext_32_at_7, 0xEFD0, ext_ins, 0xEDD0, ext_neg_ffo]);
    cpu.pc = 0x1000;
    cpu.a[0] = 0x3000;
    cpu.d[2] = 0x55AA_33CC;

    cpu.step(&mut bus); // BFEXTU 5-byte span
    assert_eq!(cpu.d[1], 0x91A2_B3C4);
    assert_ne!(cpu.sr & SR_N, 0);

    cpu.step(&mut bus); // BFINS 5-byte span
    // Surrounding bits (top 7 bits of 0x3000 = 0x80, LSB of 0x3004 = 1) must be preserved!
    assert_eq!(bus.read_u8(0x3000, 0) & 0xFE, 0x80);
    assert_eq!(bus.read_u8(0x3004, 0) & 0x01, 0x01);
    // Re-extract via BFEXTU to confirm exact roundtrip:
    cpu.pc = 0x1000;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 0x55AA_33CC);

    // Negative offset test: base A0 = 0x3002, offset = -13 bits -> byte 0x3000, bit 3!
    // Byte 0x3000 = 0x08 (0000_1000 -> bit 4 is 1, which is offset -12!), byte 0x3001 = 0x00.
    bus.write_u8(0x3000, 0x08, 0);
    bus.write_u8(0x3001, 0x00, 0);
    cpu.a[0] = 0x3002;
    cpu.d[3] = (-13i32) as u32;
    cpu.d[4] = 8;
    cpu.pc = 0x1008;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[5] as i32, -12); // first 1 bit is 1 bit after -13 -> -12
}

#[test]
fn extb_link_l_bcc_l_bsr_l_rtd_and_trapcc() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    bus.set_vector(0, vector::TRAPV, 0x7000);

    // EXTB.L D0 (0x49C0)
    // LINK.L A6, #-0x100 (0x480E, 0xFFFF, 0xFF00)
    // UNLK A6 (0x4E5E)
    // BSR.L +0x2000 (0x61FF, 0x0000, 0x2000) -> base_pc=0x100C, target=0x300C, ret=0x1010
    bus.write_words(0x1000, &[0x49C0, 0x480E, 0xFFFF, 0xFF00, 0x4E5E, 0x61FF, 0x0000, 0x2000]);
    // At 0x300C: RTD #8 (0x4E74, 0x0008)
    bus.write_words(0x300C, &[0x4E74, 0x0008]);
    // At 0x1010:
    //   TRAPEQ.W #$1234 (0x57FA, 0x1234) -> Z=0 so not taken, PC advances to 0x1014
    //   TRAPNE.L #$11223344 (0x56FB, 0x1122, 0x3344) -> Z=0 so TAKEN -> vector 7 Format $2!
    bus.write_words(0x1010, &[0x57FA, 0x1234, 0x56FB, 0x1122, 0x3344]);

    cpu.pc = 0x1000;
    cpu.d[0] = 0x1234_5680; // low byte = -128
    cpu.a[6] = 0xAAAA_BBBB;
    let init_sp = cpu.sp();

    cpu.step(&mut bus); // EXTB.L
    assert_eq!(cpu.d[0], 0xFFFF_FF80);
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus); // LINK.L A6, #-0x100
    assert_eq!(cpu.a[6], init_sp - 4);
    assert_eq!(cpu.sp(), init_sp - 4 - 0x100);
    assert_eq!(bus.read_u32(init_sp - 4, 0), 0xAAAA_BBBB);

    cpu.step(&mut bus); // UNLK A6
    assert_eq!(cpu.a[6], 0xAAAA_BBBB);
    assert_eq!(cpu.sp(), init_sp);

    cpu.step(&mut bus); // BSR.L
    assert_eq!(cpu.pc, 0x300C);
    assert_eq!(bus.read_u32(cpu.sp(), 0), 0x1010);

    cpu.step(&mut bus); // RTD #8
    assert_eq!(cpu.pc, 0x1010);
    assert_eq!(cpu.sp(), init_sp + 8);

    cpu.step(&mut bus); // TRAPEQ.W (false)
    assert_eq!(cpu.pc, 0x1014);

    cpu.step(&mut bus); // TRAPNE.L (true -> Format $2 vector 7)
    assert_eq!(cpu.pc, 0x7000);
    let sp = cpu.sp();
    assert_eq!(bus.read_u32(sp + 2, 0), 0x101A); // next PC past 32-bit operand
    assert_eq!(bus.read_u16(sp + 6, 0), 0x2000 | (u16::from(vector::TRAPV) * 4));
    assert_eq!(bus.read_u32(sp + 8, 0), 0x1014); // TRAPNE.L address
}

#[test]
fn chk_l_chk2_cmp2_cas_cas2_pack_unpk() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    bus.set_vector(0, vector::CHK, 0x9000);

    // Bounds at 0x4000: [-10, +10] as Word (0xFFF6, 0x000A)
    bus.write_u16(0x4000, (-10i16) as u16, 0);
    bus.write_u16(0x4002, 10, 0);

    // CMP2.W (A0), D0: opcode 0x02D0, ext 0x0000 (D0, CMP2)
    // CHK2.W (A0), A1: opcode 0x02D0, ext 0x9800 (A1, CHK2 -> sign-extends bounds to 32 bits!)
    bus.write_words(0x1000, &[0x02D0, 0x0000, 0x02D0, 0x9800]);
    cpu.pc = 0x1000;
    cpu.a[0] = 0x4000;
    cpu.d[0] = 10; // upper bound -> Z=1, C=0
    cpu.step(&mut bus);
    assert_ne!(cpu.sr & SR_Z, 0);
    assert_eq!(cpu.sr & SR_C, 0);

    // A1 = -11 -> out of bounds for [-10, +10] -> CHK2 traps with Format $2 vector 6!
    cpu.a[1] = (-11i32) as u32;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x9000);
    assert_ne!(cpu.sr & SR_C, 0);
    let sp = cpu.sp();
    assert_eq!(bus.read_u16(sp + 6, 0), 0x2000 | (u16::from(vector::CHK) * 4));
    assert_eq!(bus.read_u32(sp + 8, 0), 0x1004);

    // CHK.L D1, D0: opcode 0x4101 -> traps if D0 < 0 or D0 > D1
    bus.write_words(0x1100, &[0x4101]);
    cpu.pc = 0x1100;
    cpu.d[0] = 500_000;
    cpu.d[1] = 100_000;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x9000);
    assert_eq!(cpu.sr & SR_N, 0);

    // CAS.L D0, D1, (A0): opcode 0x0ED0, ext: Du=1 (0x0040), Dc=0 (0x0000) -> 0x0040
    bus.write_u32(0x4100, 0x1111_2222, 0);
    bus.write_words(0x1200, &[0x0ED0, 0x0040, 0x0ED0, 0x0040]);
    cpu.pc = 0x1200;
    cpu.a[0] = 0x4100;
    cpu.d[0] = 0x1111_2222;
    cpu.d[1] = 0x3333_4444;
    cpu.step(&mut bus); // matches -> writes D1 to memory
    assert_eq!(bus.read_u32(0x4100, 0), 0x3333_4444);
    assert_ne!(cpu.sr & SR_Z, 0);
    cpu.step(&mut bus); // mismatches -> loads memory (0x3333_4444) into D0
    assert_eq!(cpu.d[0], 0x3333_4444);
    assert_eq!(cpu.sr & SR_Z, 0);

    // CAS2.L D0:D1, D2:D3, (A0):(A1): opcode 0x0EFC
    // ext1: A0(0x8000) Du1=2(0x0080) Dc1=0 -> 0x8080
    // ext2: A1(0x9000) Du2=3(0x00C0) Dc2=1 -> 0x90C1
    bus.write_u32(0x4200, 0xAAAA_0001, 0);
    bus.write_u32(0x4204, 0xBBBB_0002, 0);
    bus.write_words(0x1300, &[0x0EFC, 0x8080, 0x90C1]);
    cpu.pc = 0x1300;
    cpu.a[0] = 0x4200;
    cpu.a[1] = 0x4204;
    cpu.d[0] = 0xAAAA_0001;
    cpu.d[1] = 0xBBBB_0002;
    cpu.d[2] = 0xCCCC_0003;
    cpu.d[3] = 0xDDDD_0004;
    cpu.step(&mut bus);
    assert_eq!(bus.read_u32(0x4200, 0), 0xCCCC_0003);
    assert_eq!(bus.read_u32(0x4204, 0), 0xDDDD_0004);
    assert_ne!(cpu.sr & SR_Z, 0);

    // PACK D1, D0, #$0000 (0x8141, 0x0000) & UNPK D0, D2, #$3030 (0x8580, 0x3030)
    bus.write_words(0x1400, &[0x8141, 0x0000, 0x8580, 0x3030]);
    cpu.pc = 0x1400;
    cpu.d[1] = 0x0000_3735; // ASCII "75"
    cpu.d[0] = 0;
    cpu.d[2] = 0;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0x75);
    cpu.step(&mut bus);
    assert_eq!(cpu.d[2], 0x3735);
}

#[test]
fn movec_moves_move_from_ccr_and_privilege_checks() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    bus.set_vector(0, vector::PRIVILEGE_VIOLATION, 0xA000);
    bus.set_vector(0, vector::ILLEGAL_INSTRUCTION, 0xB000);

    // MOVEC D0, VBR (0x4E7B, 0x0801)
    // MOVEC D1, CACR (0x4E7B, 0x1002) -> bits 3..2 self-clear, bits 1..0 stick
    // MOVEC CACR, D2 (0x4E7A, 0x2002)
    // MOVEC D3, SFC (0x4E7B, 0x3000)
    // MOVEC D4, DFC (0x4E7B, 0x4001)
    // MOVES.L D5, (A0) (0x0E90, 0x5800) -> writes with DFC
    // MOVES.L (A0), D6 (0x0E90, 0x6000) -> reads with SFC
    bus.write_words(
        0x1000,
        &[
            0x4E7B, 0x0801, 0x4E7B, 0x1002, 0x4E7A, 0x2002, 0x4E7B, 0x3000, 0x4E7B, 0x4001, 0x0E90,
            0x5800, 0x0E90, 0x6000,
        ],
    );
    cpu.pc = 0x1000;
    cpu.d[0] = 0x0002_0000;
    cpu.d[1] = 0xFFFF_FFFF; // CACR masks to 0x3
    cpu.d[3] = 0x0000_0005; // SFC = 5
    cpu.d[4] = 0x0000_0002; // DFC = 2
    cpu.d[5] = 0xCAFE_0123;
    cpu.a[0] = 0x5000;

    for _ in 0..7 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.vbr, 0x0002_0000);
    assert_eq!(cpu.cacr, 0x3);
    assert_eq!(cpu.d[2], 0x3);
    assert_eq!(cpu.sfc, 5);
    assert_eq!(cpu.dfc, 2);
    assert_eq!(cpu.d[6], 0xCAFE_0123);
    assert_eq!(bus.space_log, vec![(true, 2, 0x5000), (false, 5, 0x5000)]);

    // In User mode: MOVE CCR, D0 (0x42C0) succeeds, MOVE SR, D0 (0x40C0) raises Privilege Violation!
    bus.set_vector(0x0002_0000, vector::PRIVILEGE_VIOLATION, 0xA000);
    bus.write_words(0x1100, &[0x42C0, 0x40C0]);
    cpu.pc = 0x1100;
    cpu.set_sr(SR_X | SR_Z | SR_C); // S=0 (user mode)
    cpu.d[0] = 0xFFFF_FFFF;

    cpu.step(&mut bus); // MOVE CCR, D0 -> allowed in user mode
    assert_eq!(cpu.d[0], 0xFFFF_0015);
    cpu.step(&mut bus); // MOVE SR, D0 -> privileged on MC68020!
    assert_eq!(cpu.pc, 0xA000);
    assert!(cpu.is_supervisor());

    // Invalid control register in MOVEC traps as Illegal Instruction via VBR:
    bus.set_vector(0x0002_0000, vector::ILLEGAL_INSTRUCTION, 0xB000);
    bus.write_words(0x1200, &[0x4E7A, 0x0FFF]);
    cpu.pc = 0x1200;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0xB000);
}

#[test]
fn vbr_format1_throwaway_interrupt_and_rte_all_formats() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    let vbr = 0x0003_0000;
    cpu.vbr = vbr;
    cpu.msp = 0x0001_8000;
    cpu.isp = 0x0001_4000;
    cpu.usp = 0x0001_2000;

    // Set up Master mode (S=1, M=1, IPM=2) and trigger externally vectored level-4 IRQ (vec 64):
    bus.set_vector(vbr, 64, 0x6000);
    bus.write_words(0x6000, &[0x4E73]); // RTE
    bus.write_words(0x1000, &[0x4E71]); // NOP

    cpu.set_sr(SR_S | SR_M | 0x0200);
    assert_eq!(cpu.a[7], 0x0001_8000);
    bus.irq_level = 4;
    bus.irq_vector = Some(64);
    cpu.invalidate_irq_cache();

    cpu.step(&mut bus); // Takes IRQ 4 -> Format $0 on MSP, Format $1 throwaway on ISP!
    assert_eq!(cpu.pc, 0x6000);
    assert_eq!(cpu.sr, SR_S | 0x0400); // M cleared, IPM=4
    assert_eq!(cpu.msp, 0x0001_8000 - 8);
    assert_eq!(cpu.isp, 0x0001_4000 - 8);
    assert_eq!(cpu.a[7], cpu.isp);
    // Verify Format $0 on MSP and Format $1 on ISP:
    assert_eq!(bus.read_u16(cpu.msp + 6, 0), 64 * 4);
    assert_eq!(bus.read_u16(cpu.isp + 6, 0), 0x1000 | (64 * 4));

    // Clear IRQ line and execute RTE: must pop Format $1 from ISP, switch to MSP, pop Format $0!
    bus.irq_level = 0;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x1000);
    assert_eq!(cpu.sr, SR_S | SR_M | 0x0200);
    assert_eq!(cpu.isp, 0x0001_4000);
    assert_eq!(cpu.msp, 0x0001_8000);
    assert_eq!(cpu.a[7], 0x0001_8000);

    // Test RTE decoding Format $9 (20B), Format $A (32B), Format $B (92B), and Format Error on $3:
    bus.set_vector(vbr, vector::FORMAT_ERROR, 0xC000);
    for &(fmt, size) in &[(0x9u16, 20u32), (0xA, 32), (0xB, 92)] {
        let base_sp = 0x0001_6000;
        cpu.set_sr(SR_S);
        cpu.set_sp(base_sp - size);
        bus.write_u16(base_sp - size, SR_S | SR_Z, 0);
        bus.write_u32(base_sp - size + 2, 0x2222, 0);
        bus.write_u16(base_sp - size + 6, fmt << 12, 0);
        cpu.pc = 0x6000; // RTE
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x2222);
        assert_eq!(cpu.sp(), base_sp);
        assert_eq!(cpu.sr, SR_S | SR_Z);
    }

    // Invalid format $3 -> Format Error (vector 14), PC in frame = RTE address (0x6000):
    cpu.set_sr(SR_S);
    cpu.set_sp(0x0001_6000);
    bus.write_u16(0x0001_6000, SR_S, 0);
    bus.write_u32(0x0001_6002, 0x2222, 0);
    bus.write_u16(0x0001_6006, 0x3000, 0);
    cpu.pc = 0x6000;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0xC000);
    assert_eq!(bus.read_u32(cpu.sp() + 2, 0), 0x6000);
}

#[test]
fn trace_t0_change_of_flow_and_aline_fline_via_vbr() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    let vbr = 0x0004_0000;
    cpu.vbr = vbr;
    bus.set_vector(vbr, vector::TRACE, 0x7000);
    bus.set_vector(vbr, vector::LINE_1010, 0x7100);
    bus.set_vector(vbr, vector::LINE_1111, 0x7200);

    // NOP (0x4E71) -> sequential, does NOT trigger T0 trace!
    // BRA.S +4 (0x6004) -> change of flow, triggers T0 trace (Format $2)!
    bus.write_words(0x1000, &[0x4E71, 0x6004]);
    cpu.pc = 0x1000;
    cpu.set_sr(SR_S | SR_T0);

    cpu.step(&mut bus); // NOP: no trace
    assert_eq!(cpu.pc, 0x1002);
    cpu.step(&mut bus); // BRA.S: takes trace!
    assert_eq!(cpu.pc, 0x7000);
    assert_eq!(bus.read_u32(cpu.sp() + 2, 0), 0x1008); // branched PC
    assert_eq!(bus.read_u32(cpu.sp() + 8, 0), 0x1002); // BRA instruction addr

    // T1 trace fires even on NOP:
    cpu.pc = 0x1000;
    cpu.set_sr(SR_S | SR_T1);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x7000);

    // A-line and F-line dispatch via VBR:
    bus.write_words(0x2000, &[0xA123, 0xF456]);
    cpu.pc = 0x2000;
    cpu.set_sr(SR_S);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x7100);
    cpu.pc = 0x2002;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x7200);
}

#[test]
fn mc68ec020_24bit_masking_vs_mc68020_32bit() {
    // Write to 0xAA00_2000: on MC68EC020 it aliases to 0x0000_2000; on MC68020 it stays at 0xAA00_2000.
    // MOVE.L #$DEADBEEF, (A0) -> 0x20BC 0xDEAD 0xBEEF
    let (mut ec, mut ec_bus) = setup_cpu(Model::Mc68ec020, 0x1000, &[0x20BC, 0xDEAD, 0xBEEF]);
    assert_eq!(ec.addr_mask(), 0x00FF_FFFF);
    ec.a[0] = 0xAA00_2000;
    ec.step(&mut ec_bus);
    assert_eq!(ec_bus.read_u32(0x0000_2000, 0), 0xDEAD_BEEF);
    assert_eq!(ec_bus.read_u32(0xAA00_2000, 0), 0);

    let (mut full, mut full_bus) = setup_cpu(Model::Mc68020, 0x1000, &[0x20BC, 0xDEAD, 0xBEEF]);
    assert_eq!(full.addr_mask(), 0xFFFF_FFFF);
    full.a[0] = 0xAA00_2000;
    full.step(&mut full_bus);
    assert_eq!(full_bus.read_u32(0xAA00_2000, 0), 0xDEAD_BEEF);
    assert_eq!(full_bus.read_u32(0x0000_2000, 0), 0);
}

#[test]
fn mid_execution_savestate_roundtrip_matches_uninterrupted_run() {
    // Program computing factorial(6) = 720 in D0:
    //   MOVEQ #1, D0    ; 0x7001
    //   MOVEQ #6, D1    ; 0x7206
    // loop:
    //   MULU.L D1, D0   ; 0x4C01, 0x0000
    //   SUBQ.L #1, D1   ; 0x5381
    //   BNE.S loop (-8) ; 0x66F8
    //   NOP             ; 0x4E71
    let prog = [0x7001, 0x7206, 0x4C01, 0x0000, 0x5381, 0x66F8, 0x4E71];

    let (mut ref_cpu, mut ref_bus) = setup_cpu(Model::Mc68ec020, 0x1000, &prog);
    ref_cpu.run(&mut ref_bus, 500);

    let (mut cpu, mut bus) = setup_cpu(Model::Mc68ec020, 0x1000, &prog);
    cpu.run(&mut bus, 150);

    let mut save_io = StateIo::save();
    cpu.state(&mut save_io);
    let bytes = save_io.into_bytes();

    let mut restored = Cpu::new(Model::Mc68020);
    let mut load_io = StateIo::load(bytes);
    restored.state(&mut load_io);
    assert!(load_io.failed().is_none());

    restored.run(&mut bus, 500);
    assert_eq!(restored.d[0], 720);
    assert_eq!(restored, ref_cpu);
}

#[test]
fn mc68020_tst_cmpi_pc_rel_and_pack_unpk_memory() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);

    // TST.L A0 (0x4A88)
    // TST.W #$8000 (0x4A7C, 0x8000)
    // CMPI.W #$1234, ($16, PC) (0x0C7A, 0x1234, 0x0016) -> base PC at ext = 0x100A -> reads 0x1020!
    // PACK -(A1), -(A0), #$0000 (0x8149, 0x0000)
    // UNPK -(A0), -(A2), #$3030 (0x8588, 0x3030)
    bus.write_words(
        0x1000,
        &[0x4A88, 0x4A7C, 0x8000, 0x0C7A, 0x1234, 0x0016, 0x8149, 0x0000, 0x8588, 0x3030],
    );
    bus.write_u16(0x1020, 0x1234, 0);
    bus.write_u16(0x4000, 0x3932, 0); // ASCII "92"

    cpu.pc = 0x1000;
    cpu.a[0] = 0x0000_0000;
    cpu.step(&mut bus); // TST.L A0 -> Z=1
    assert_ne!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus); // TST.W #$8000 -> N=1, Z=0
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus); // CMPI.W #$1234, (6, PC) -> equal -> Z=1
    assert_ne!(cpu.sr & SR_Z, 0);

    cpu.a[1] = 0x4002;
    cpu.a[0] = 0x4101;
    cpu.a[2] = 0x4202;
    cpu.step(&mut bus); // PACK -(A1), -(A0), #0
    assert_eq!(cpu.a[1], 0x4000);
    assert_eq!(cpu.a[0], 0x4100);
    assert_eq!(bus.read_u8(0x4100, 0), 0x92);

    cpu.a[0] = 0x4101;
    cpu.step(&mut bus); // UNPK -(A0), -(A2), #$3030
    assert_eq!(cpu.a[0], 0x4100);
    assert_eq!(cpu.a[2], 0x4200);
    assert_eq!(bus.read_u16(0x4200, 0), 0x3932);
}

#[test]
fn bitfield_memory_chg_clr_set_tst_exts_and_pcrel() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);

    // Memory at 0x3000: 0x0F, 0xF0
    // Field at offset 4, width 8 is 0xFF (spanning nibble of 0x3000 and nibble of 0x3001).
    bus.write_u8(0x3000, 0x0F, 0);
    bus.write_u8(0x3001, 0xF0, 0);
    let ext = |dn: u16, off: u16, w: u16| -> u16 { (dn << 12) | (off << 6) | (w & 31) };

    // BFTST (A0){4:8}      -> 0xE8D0
    // BFEXTS (A0){4:8}, D0 -> 0xEBD0
    // BFCLR (A0){4:8}      -> 0xECD0
    // BFSET (A0){4:8}      -> 0xEED0
    // BFCHG (A0){4:8}      -> 0xEAD0
    bus.write_words(
        0x1000,
        &[
            0xE8D0,
            ext(0, 4, 8),
            0xEBD0,
            ext(0, 4, 8),
            0xECD0,
            ext(0, 4, 8),
            0xEED0,
            ext(0, 4, 8),
            0xEAD0,
            ext(0, 4, 8),
        ],
    );
    cpu.pc = 0x1000;
    cpu.a[0] = 0x3000;

    cpu.step(&mut bus); // BFTST -> 0xFF -> N=1, Z=0
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus); // BFEXTS -> 0xFFFF_FFFF
    assert_eq!(cpu.d[0], 0xFFFF_FFFF);

    cpu.step(&mut bus); // BFCLR -> clears middle byte -> 0x00, 0x00
    assert_eq!(bus.read_u8(0x3000, 0), 0x00);
    assert_eq!(bus.read_u8(0x3001, 0), 0x00);
    assert_ne!(cpu.sr & SR_N, 0); // flags from original value 0xFF

    cpu.step(&mut bus); // BFSET -> sets middle byte -> 0x0F, 0xF0
    assert_eq!(bus.read_u8(0x3000, 0), 0x0F);
    assert_eq!(bus.read_u8(0x3001, 0), 0xF0);
    assert_ne!(cpu.sr & SR_Z, 0); // original value was 0

    cpu.step(&mut bus); // BFCHG -> flips 0xFF back to 0x00
    assert_eq!(bus.read_u8(0x3000, 0), 0x00);
    assert_eq!(bus.read_u8(0x3001, 0), 0x00);
}

#[test]
fn user_mode_m1_interrupt_throwaway_stop_wake_and_nmi() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    let vbr = 0x0005_0000;
    cpu.vbr = vbr;
    cpu.usp = 0x0001_1000;
    cpu.isp = 0x0001_3000;
    cpu.msp = 0x0001_5000;

    // Autovectored level-3 IRQ = vector 27, level-7 NMI = vector 31.
    bus.set_vector(vbr, vector::AUTOVECTOR_BASE + 3, 0x6000);
    bus.set_vector(vbr, vector::AUTOVECTOR_BASE + 7, 0x6100);
    bus.write_words(0x6000, &[0x4E73]); // RTE
    bus.write_words(0x6100, &[0x4E73]); // RTE

    // User mode with M=1 (S=0, M=1, IPM=0): interrupt pushes Format $0 on MSP (with S=0, M=1),
    // clears M, pushes Format $1 on ISP (with S=1, M=1), and RTE returns all the way to USP!
    cpu.set_sr(SR_M);
    assert_eq!(cpu.a[7], 0x0001_1000);
    bus.irq_level = 3;
    bus.irq_vector = None;
    cpu.invalidate_irq_cache();

    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x6000);
    assert_eq!(cpu.sr, SR_S | 0x0300);
    assert_eq!(cpu.msp, 0x0001_5000 - 8);
    assert_eq!(cpu.isp, 0x0001_3000 - 8);
    assert_eq!(bus.read_u16(cpu.msp, 0), SR_M); // original user SR on MSP
    assert_eq!(bus.read_u16(cpu.isp, 0), SR_S | SR_M | 0x0300); // S=1, M=1 in throwaway

    bus.irq_level = 0;
    cpu.step(&mut bus); // RTE unwinds ISP -> MSP -> restores User mode USP!
    assert_eq!(cpu.pc, 0x1000);
    assert_eq!(cpu.sr, SR_M);
    assert_eq!(cpu.a[7], 0x0001_1000);
    assert_eq!(cpu.msp, 0x0001_5000);
    assert_eq!(cpu.isp, 0x0001_3000);

    // STOP #$2700 (masks levels 1..6), then level-7 NMI edge wakes CPU!
    bus.write_words(0x1000, &[0x4E72, 0x2700]);
    cpu.set_sr(SR_S);
    cpu.step(&mut bus);
    assert!(cpu.stopped);
    assert_eq!(cpu.sr, 0x2700);

    // Level 6 is masked while stopped:
    bus.irq_level = 6;
    cpu.invalidate_irq_cache();
    cpu.step(&mut bus);
    assert!(cpu.stopped);

    // Rising edge to level 7 (NMI) wakes CPU even with IPM=7:
    bus.irq_level = 7;
    cpu.invalidate_irq_cache();
    cpu.step(&mut bus);
    assert!(!cpu.stopped);
    assert_eq!(cpu.pc, 0x6100);
}

#[test]
fn bkpt_callm_rtm_bra_l_backward_and_cas2_mismatch() {
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68020, 0x1000, &[]);
    bus.set_vector(0, vector::ILLEGAL_INSTRUCTION, 0x8000);

    // BKPT #3 (0x484B), RTM D0 (0x06C0), CALLM #0, (A0) (0x06D0) all trap cleanly as Illegal:
    for &op in &[0x484Bu16, 0x06C0, 0x06D0] {
        bus.write_words(0x1000, &[op]);
        cpu.pc = 0x1000;
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x8000);
    }

    // BRA.L backward (-0x10000): 0x60FF, 0xFFFF, 0x0000 -> base_pc = 0x0002_0002 -> target 0x0001_0002
    bus.write_words(0x0002_0000, &[0x60FF, 0xFFFF, 0x0000]);
    cpu.pc = 0x0002_0000;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0001_0002);

    // CAS2.W mismatch leaves memory untouched and updates Dc1/Dc2:
    bus.write_u16(0x4000, 0x1111, 0);
    bus.write_u16(0x4002, 0x2222, 0);
    bus.write_words(0x1200, &[0x0CFC, 0x8080, 0x90C1]);
    cpu.pc = 0x1200;
    cpu.a[0] = 0x4000;
    cpu.a[1] = 0x4002;
    cpu.d[0] = 0x1111; // matches mem1
    cpu.d[1] = 0x9999; // mismatches mem2
    cpu.d[2] = 0xAAAA;
    cpu.d[3] = 0xBBBB;
    cpu.step(&mut bus);
    assert_eq!(bus.read_u16(0x4000, 0), 0x1111); // untouched!
    assert_eq!(bus.read_u16(0x4002, 0), 0x2222); // untouched!
    assert_eq!(cpu.d[0] & 0xFFFF, 0x1111);
    assert_eq!(cpu.d[1] & 0xFFFF, 0x2222);
    assert_eq!(cpu.sr & SR_Z, 0);
}

#[test]
fn movem_save_and_restore_of_all_registers_returns_the_stack() {
    // An interrupt handler's MOVEM.L D0-A7,-(A7) / MOVEM.L (A7)+,D0-A7 pair leaves A7 where it
    // was: the pushed A7 is initial-4 (MC68020) and the restore ignores it, ending at initial.
    let (mut cpu, mut bus) = setup_cpu(Model::Mc68ec020, 0x1000, &[0x48E7, 0xFFFF, 0x4CDF, 0xFFFF]);
    cpu.set_sp(0x8000);
    for (i, d) in cpu.d.iter_mut().enumerate() {
        *d = 0x1111_1111 * i as u32;
    }
    cpu.step(&mut bus);
    assert_eq!(cpu.sp(), 0x8000 - 64);
    assert_eq!(bus.read_u32(0x8000 - 4, 0), 0x8000 - 4);
    cpu.d = [0; 8];
    cpu.step(&mut bus);
    assert_eq!(cpu.sp(), 0x8000);
    assert_eq!(cpu.d[7], 0x7777_7777);
}
