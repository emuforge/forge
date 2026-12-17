//! Unit tests for the NEC V60 / V70 CPU core.

use std::collections::HashMap;

use forge_state::{StateIo, Stateful};

use crate::{Bus, Model, V60, preg, psw, reg, vector};

/// Sparse memory + I/O + IRQ test bus supporting full 32-bit V70 addresses.
#[derive(Default)]
struct TestBus {
    mem: HashMap<u32, u8>,
    io: HashMap<u32, u8>,
    irq: bool,
    irq_vec: u8,
    irq_acked: u32,
    nmi: bool,
    nmi_acked: u32,
}

impl TestBus {
    fn load(&mut self, base: u32, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            self.mem.insert(base.wrapping_add(i as u32), b);
        }
    }

    fn write_le32(&mut self, addr: u32, val: u32) {
        self.load(addr, &val.to_le_bytes());
    }

    fn read_le32(&self, addr: u32) -> u32 {
        let mut b = [0u8; 4];
        for (i, slot) in b.iter_mut().enumerate() {
            *slot = *self.mem.get(&addr.wrapping_add(i as u32)).unwrap_or(&0);
        }
        u32::from_le_bytes(b)
    }
}

impl Bus for TestBus {
    fn read_u8(&mut self, addr: u32) -> u8 {
        *self.mem.get(&addr).unwrap_or(&0)
    }

    fn write_u8(&mut self, addr: u32, val: u8) {
        self.mem.insert(addr, val);
    }

    fn io_read_u8(&mut self, addr: u32) -> u8 {
        *self.io.get(&addr).unwrap_or(&0xFF)
    }

    fn io_write_u8(&mut self, addr: u32, val: u8) {
        self.io.insert(addr, val);
    }

    fn irq_pending(&mut self) -> bool {
        self.irq
    }

    fn acknowledge_irq(&mut self) -> u8 {
        self.irq = false;
        self.irq_acked += 1;
        self.irq_vec
    }

    fn nmi_pending(&mut self) -> bool {
        self.nmi
    }

    fn acknowledge_nmi(&mut self) {
        self.nmi = false;
        self.nmi_acked += 1;
    }
}

/// Format I specifier byte: `D=0` (`am -> reg`), `M` bit, `reg`.
const fn f1_to_reg(m: bool, r: u8) -> u8 {
    ((m as u8) << 6) | (r & 0x1F)
}

/// Format I specifier byte: `D=1` (`reg -> am`), `M` bit, `reg`.
const fn f1_from_reg(m: bool, r: u8) -> u8 {
    0x80 | ((m as u8) << 6) | (r & 0x1F)
}

/// Format VII mode/subop byte: `M1(7) | M2(6) | subop(5..0)`.
const fn sub_m(m1: bool, m2: bool, subop: u8) -> u8 {
    ((m1 as u8) << 7) | ((m2 as u8) << 6) | (subop & 0x3F)
}

/// AM byte for register direct (`m = 1`).
const fn am_reg(r: u8) -> u8 {
    0x60 | (r & 0x1F)
}

/// AM byte for `[Rn]` register indirect (`m = 0`).
const fn am_ind(r: u8) -> u8 {
    0x60 | (r & 0x1F)
}

/// AM byte for quick immediate `0..=15` (`m = 0` or `m = 1`).
const fn am_qimm(v: u8) -> u8 {
    0xE0 | (v & 0x0F)
}

#[test]
fn v60_and_v70_reset_and_address_masking() {
    let mut v60 = V60::new();
    assert_eq!(v60.model(), Model::V60);
    assert_eq!(v60.pc, 0x00FF_FFF0);
    assert_eq!(v60.addr_mask(), 0x00FF_FFFF);
    assert_eq!(v60.read_preg(preg::PIR), 0x0000_6000);
    assert_eq!(v60.psw, psw::IS | psw::ID);

    let mut bus = TestBus::default();
    // Put NOP at 0x00FF_FFF0 and at 0x0000_0000; test V60 24-bit wraparound on memory read
    bus.write_le32(0x0000_1000, 0xCAFE_BABE);
    v60.r[1] = 0xAA00_1000; // upper byte 0xAA must be masked off on V60!
    // MOV.W [r1], r2 (Format I: op=0x0F, D=0, M=0, dst=r2, am=[r1])
    bus.load(0x00FF_FFF0, &[0x0F, f1_to_reg(false, 2), am_ind(1)]);
    v60.step(&mut bus);
    assert_eq!(v60.r[2], 0xCAFE_BABE);

    let mut v70 = V60::v70();
    assert_eq!(v70.model(), Model::V70);
    assert_eq!(v70.pc, 0xFFFF_FFF0);
    assert_eq!(v70.addr_mask(), 0xFFFF_FFFF);
    assert_eq!(v70.read_preg(preg::PIR), 0x0000_7000);

    // V70 preserves full 32-bit address 0xAA00_1000
    bus.write_le32(0xAA00_1000, 0x1234_5678);
    v70.r[1] = 0xAA00_1000;
    bus.load(0xFFFF_FFF0, &[0x0F, f1_to_reg(false, 2), am_ind(1)]);
    v70.step(&mut bus);
    assert_eq!(v70.r[2], 0x1234_5678);
}

#[test]
fn addressing_modes_comprehensive() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.pc = 0x1000;
    cpu.r[1] = 0x2000; // base
    cpu.r[2] = 3; // index
    bus.write_le32(0x2008, 0x1111_2222); // disp8=8[r1]
    bus.write_le32(0x200C, 0x3333_4444); // [r2] * 4 + [r1] = 0x200C
    bus.write_le32(0x2010, 0x0000_3000); // pointer at 0x2010
    bus.write_le32(0x3004, 0x5555_6666); // disp8=4[disp8=0x10[r1]]
    bus.write_le32(0x4000, 0x7777_8888); // direct 32-bit

    let mut code = Vec::new();
    // 1. MOV.W #0xDEAD_BEEF (imm32), r3
    code.extend_from_slice(&[0x0F, f1_to_reg(false, 3), 0xF4]);
    code.extend_from_slice(&0xDEAD_BEEFu32.to_le_bytes());
    // 2. MOV.W #9 (quick imm), r4
    code.extend_from_slice(&[0x0F, f1_to_reg(false, 4), am_qimm(9)]);
    // 3. MOV.W 8[r1], r5
    code.extend_from_slice(&[0x0F, f1_to_reg(false, 5), 0x01, 8]);
    // 4. MOV.W [r2][r1] (scaled index: m=1, 0xC0|2, then m0 am=[r1]=0x61), r6
    code.extend_from_slice(&[0x0F, f1_to_reg(true, 6), 0xC2, am_ind(1)]);
    // 5. MOV.W 4[0x10[r1]] (double disp8: m=1, 0x00|1, d1=0x10, d2=4), r7
    code.extend_from_slice(&[0x0F, f1_to_reg(true, 7), 0x01, 0x10, 0x04]);
    // 6. MOV.W [r1]+ (auto-inc: m=1, 0x80|1), r8 -> reads 0x2000, r1 becomes 0x2004
    code.extend_from_slice(&[0x0F, f1_to_reg(true, 8), 0x81]);
    // 7. MOV.W -[r1] (auto-dec: m=1, 0xA0|1), r9 -> r1 becomes 0x2000, reads 0x2000
    code.extend_from_slice(&[0x0F, f1_to_reg(true, 9), 0xA1]);
    // 8. MOV.W direct 0x4000 (m=0, 0xF3), r10
    code.extend_from_slice(&[0x0F, f1_to_reg(false, 10), 0xF3]);
    code.extend_from_slice(&0x0000_4000u32.to_le_bytes());
    // 9. MOVA 0x10[PC] (m=0, 0xF0, disp=0x10), r11
    let mova_pc = 0x1000 + code.len() as u32;
    code.extend_from_slice(&[0x34, f1_to_reg(false, 11), 0xF0, 0x10]);

    bus.write_le32(0x2000, 0x9999_AAAA);
    bus.load(0x1000, &code);

    for _ in 0..9 {
        cpu.step(&mut bus);
    }

    assert_eq!(cpu.r[3], 0xDEAD_BEEF);
    assert_eq!(cpu.r[4], 9);
    assert_eq!(cpu.r[5], 0x1111_2222);
    assert_eq!(cpu.r[6], 0x3333_4444);
    assert_eq!(cpu.r[7], 0x5555_6666);
    assert_eq!(cpu.r[8], 0x9999_AAAA);
    assert_eq!(cpu.r[9], 0x9999_AAAA);
    assert_eq!(cpu.r[1], 0x2000);
    assert_eq!(cpu.r[10], 0x7777_8888);
    assert_eq!(cpu.r[11], mova_pc + 0x10);
}

#[test]
fn alu_mul_div_shifts_caxi_rvbit_rvbyt() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.pc = 0x1000;
    cpu.r[0] = 0x10;
    cpu.r[1] = 0xFFFF_FFF0; // -16
    cpu.r[2] = 0x0000_0005;
    cpu.r[3] = 0x1234_5678;
    cpu.r[4] = 0x0000_00B4; // 0b1011_0100 -> reverse_bits = 0b0010_1101 = 0x2D

    let code: &[u8] = &[
        // 1. ADD.W r2, r1 -> -16 + 5 = -11 (0xFFFF_FFF5), S=1, Z=0, CY=0, OV=0
        0x1E,
        f1_to_reg(true, 1),
        am_reg(2),
        // 2. MUL.W r2, r1 -> -11 * 5 = -55 (0xFFFF_FFC9)
        0x3A,
        f1_to_reg(true, 1),
        am_reg(2),
        // 3. DIV.W r2, r1 -> -55 / 5 = -11
        0x42,
        sub_m(true, true, 0),
        am_reg(2),
        am_reg(1),
        // 4. REM.W #3 (qimm), r1 -> -11 % 3 = -2 (0xFFFF_FFFE)
        0x48,
        sub_m(false, true, 0),
        am_qimm(3),
        am_reg(1),
        // 5. SHL.W #-4 (imm8 = 0xFC), r3 -> 0x0123_4567
        0x4E,
        sub_m(false, true, 0),
        0xF4,
        0xFC,
        am_reg(3),
        // 6. SHA.W #-1 (imm8 = 0xFF), r1 -> -2 >> 1 = -1 (0xFFFF_FFFF)
        0x51,
        sub_m(false, true, 0),
        0xF4,
        0xFF,
        am_reg(1),
        // 7. RVBIT r4, r5 -> 0x2D
        0x08,
        f1_to_reg(true, 5),
        am_reg(4),
        // 8. RVBYT r3, r6 -> 0x0123_4567 swap_bytes = 0x6745_2301
        0x18,
        f1_to_reg(true, 6),
        am_reg(3),
        // 9. MULUX r2(=5), r7(=0x8000_0000) -> 64-bit 0x0000_0002_8000_0000 in r7(lo), r8(hi)
        0x5B,
        sub_m(true, true, 0x05),
        am_reg(2),
        am_reg(7),
        // 10. DIVUX r2(=5), r7:r8 -> quotient=0x8000_0000 in r7, remainder=0 in r8
        0x5B,
        sub_m(true, true, 0x07),
        am_reg(2),
        am_reg(7),
        // 11. CAXI #7 (qimm), r9 (r9 == r0 == 0x10 -> r9 becomes 7)
        0x3F,
        f1_to_reg(false, 9),
        am_qimm(7),
    ];
    cpu.r[7] = 0x8000_0000;
    cpu.r[9] = 0x10;
    bus.load(0x1000, code);

    for _ in 0..8 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.r[1], 0xFFFF_FFFF);
    assert_eq!(cpu.r[3], 0x0123_4567);
    assert_eq!(cpu.r[5] & 0xFF, 0x2D);
    assert_eq!(cpu.r[6], 0x6745_2301);

    cpu.step(&mut bus); // MULUX
    assert_eq!(cpu.r[7], 0x8000_0000);
    assert_eq!(cpu.r[8], 0x0000_0002);

    cpu.step(&mut bus); // DIVUX
    assert_eq!(cpu.r[7], 0x8000_0000);
    assert_eq!(cpu.r[8], 0);

    cpu.step(&mut bus); // CAXI
    assert_eq!(cpu.r[9], 7);
    assert!(cpu.flag(psw::Z));
}

#[test]
fn bitfields_bit_strings_char_strings_and_bcd() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.pc = 0x1000;

    // 1. Bitfields: INSBFR then EXTBFS / EXTBFU across byte boundary (offset 5, width 6)
    cpu.r[1] = 0x2000; // base address
    cpu.r[2] = 0x0000_0035; // 6-bit value 0b110101 (-11 signed, 53 unsigned)
    cpu.r[26] = 6; // width
    cpu.r[27] = 5; // bit offset

    // 2. Bit strings: MOVBSU 8 bits from 0x2000+5 to 0x2010+3, then ORBSU and SCH1BSU
    cpu.r[5] = 0x2010;
    // 3. Char strings: MOVCU "HELLO" from 0x2100 -> 0x2200, SCHCU for 'L'
    bus.load(0x2100, b"HELLO");
    cpu.r[6] = 0x2100;
    cpu.r[7] = 0x2200;

    let code: &[u8] = &[
        // INSBFR [r1], r2 (0x5D, sub=0x03, m1=0, m2=1)
        0x5D,
        sub_m(false, true, 0x03),
        am_ind(1),
        am_reg(2),
        // EXTBFS [r1], r3 -> -11 (0xFFFF_FFF5)
        0x5D,
        sub_m(false, true, 0x00),
        am_ind(1),
        am_reg(3),
        // EXTBFU [r1], r4 -> 53 (0x35)
        0x5D,
        sub_m(false, true, 0x01),
        am_ind(1),
        am_reg(4),
        // MOVBSU [r1], [r5] (copies 6 bits from (0x2000,5) to (0x2010,3))
        0x59,
        sub_m(false, false, 0x00),
        am_ind(1),
        am_ind(5),
        // SCH1BSU [r5], r8 (searches from bit 0 of 0x2010 for first '1' bit -> index 3)
        0x59,
        sub_m(false, true, 0x12),
        am_ind(5),
        am_reg(8),
        // MOVCU [r6], [r7] (copies 5 bytes "HELLO")
        0x58,
        sub_m(false, false, 0x00),
        am_ind(6),
        am_ind(7),
        // SCHCU [r7], #'L' (finds 'L' at index 2)
        0x58,
        sub_m(false, false, 0x10),
        am_ind(7),
        0xF4,
        b'L',
        // ADDDC #0x27, r10(=0x38) -> BCD 38 + 27 = 65 (0x65), CY=0
        0x5A,
        sub_m(false, true, 0x00),
        0xF4,
        0x27,
        am_reg(10),
        // CVTDPZ r10(=0x65), r11 -> zoned LE 0x3635 ("56" in LE: low='5'=0x35, high='6'=0x36)
        0x5A,
        sub_m(true, true, 0x04),
        am_reg(10),
        am_reg(11),
        // CVTZPD r11, r12 -> packed 0x65
        0x5A,
        sub_m(true, true, 0x05),
        am_reg(11),
        am_reg(12),
    ];
    bus.load(0x1000, code);

    cpu.step(&mut bus); // INSBFR
    cpu.step(&mut bus); // EXTBFS
    cpu.step(&mut bus); // EXTBFU
    assert_eq!(cpu.r[3], (-11i32) as u32);
    assert_eq!(cpu.r[4], 53);

    cpu.r[26] = 6;
    cpu.r[27] = 5;
    cpu.r[28] = 3;
    cpu.step(&mut bus); // MOVBSU

    cpu.r[26] = 16;
    cpu.r[27] = 0;
    cpu.step(&mut bus); // SCH1BSU
    assert!(cpu.flag(psw::Z));
    assert_eq!(cpu.r[8], 3);

    cpu.r[26] = 5;
    cpu.step(&mut bus); // MOVCU
    assert_eq!([0, 1, 2, 3, 4].map(|i| bus.read_u8(0x2200 + i)), *b"HELLO");

    cpu.r[26] = 5;
    cpu.step(&mut bus); // SCHCU
    assert!(cpu.flag(psw::Z));
    assert_eq!(cpu.r[28], 2);

    cpu.r[10] = 0x38;
    cpu.set_flag(psw::CY, false);
    cpu.step(&mut bus); // ADDDC
    assert_eq!(cpu.r[10] & 0xFF, 0x65);
    assert!(!cpu.flag(psw::CY));

    cpu.step(&mut bus); // CVTDPZ
    assert_eq!(cpu.r[11] & 0xFFFF, 0x3635);

    cpu.step(&mut bus); // CVTZPD
    assert_eq!(cpu.r[12] & 0xFF, 0x65);
}

#[test]
fn ieee754_floating_point_single_double_and_conversions() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.pc = 0x1000;
    cpu.r[1] = 1.5_f32.to_bits();
    cpu.r[2] = 2.25_f32.to_bits();
    // Double in r4:r5 = 10.0_f64, r6:r7 = 4.0_f64
    let d1 = 10.0_f64.to_bits();
    let d2 = 4.0_f64.to_bits();
    cpu.r[4] = d1 as u32;
    cpu.r[5] = (d1 >> 32) as u32;
    cpu.r[6] = d2 as u32;
    cpu.r[7] = (d2 >> 32) as u32;

    let code: &[u8] = &[
        // 1. ADDF.S r1(1.5), r2(2.25) -> r2 = 3.75
        0x5F,
        sub_m(true, true, 0x08),
        am_reg(1),
        am_reg(2),
        // 2. MULF.S r1(1.5), r2(3.75) -> r2 = 5.625
        0x5F,
        sub_m(true, true, 0x0A),
        am_reg(1),
        am_reg(2),
        // 3. SCLF.S #2 (qimm), r2(5.625) -> r2 = 22.5
        0x5F,
        sub_m(false, true, 0x04),
        am_qimm(2),
        am_reg(2),
        // 4. CVT.SW r2(22.5), r3 (TKCW=0xE0 -> round-to-nearest-even -> 22)
        0x5F,
        sub_m(true, true, 0x21),
        am_reg(2),
        am_reg(3),
        // 5. DIVF.L r6:r7(4.0), r4:r5(10.0) -> r4:r5 = 2.5
        0x5F,
        sub_m(true, true, 0x1B),
        am_reg(6),
        am_reg(4),
        // 6. CVT.LS r4:r5(2.5), r8 -> 2.5_f32
        0x5F,
        sub_m(true, true, 0x25),
        am_reg(4),
        am_reg(8),
        // 7. NEGF.S r8(2.5), r9 -> -2.5_f32
        0x5F,
        sub_m(true, true, 0x02),
        am_reg(8),
        am_reg(9),
        // 8. ABSF.S r9(-2.5), r10 -> 2.5_f32
        0x5F,
        sub_m(true, true, 0x03),
        am_reg(9),
        am_reg(10),
        // 9. CMPF.S r10(2.5), r8(2.5) -> Z=1, S=0, OV=0, CY=0
        0x5F,
        sub_m(true, true, 0x00),
        am_reg(10),
        am_reg(8),
    ];
    bus.load(0x1000, code);

    for _ in 0..9 {
        cpu.step(&mut bus);
    }

    assert_eq!(f32::from_bits(cpu.r[2]), 22.5_f32);
    assert_eq!(cpu.r[3], 22);
    let r45 = u64::from(cpu.r[4]) | (u64::from(cpu.r[5]) << 32);
    assert_eq!(f64::from_bits(r45), 2.5_f64);
    assert_eq!(f32::from_bits(cpu.r[8]), 2.5_f32);
    assert_eq!(f32::from_bits(cpu.r[9]), -2.5_f32);
    assert_eq!(f32::from_bits(cpu.r[10]), 2.5_f32);
    assert!(cpu.flag(psw::Z) && !cpu.flag(psw::S) && !cpu.flag(psw::OV) && !cpu.flag(psw::CY));
}

#[test]
fn call_prepare_dispose_ret_pushm_popm_and_dbcc() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.pc = 0x1000;
    cpu.r[reg::SP] = 0x8000;
    cpu.r[reg::FP] = 0x7777;
    cpu.r[reg::AP] = 0x6666;
    cpu.r[1] = 0x1111_1111;
    cpu.r[2] = 0x2222_2222;
    cpu.r[3] = 0x2000; // callee address
    cpu.r[4] = 0x7FF0; // new AP

    // Caller at 0x1000:
    // CALL [r4], [r3] (0xC0, m1=0, m2=0, am1=[r4], am2=[r3])
    // Loop at return site: DBR r5, -3 (0xC7, subop=2 (R) | r5 = 0x45, disp16 = 0)
    bus.load(0x1000, &[0xC0, sub_m(false, false, 0), am_ind(4), am_ind(3), 0xCD]);

    // Callee at 0x2000:
    // 1. PREPARE #16 (0xF4, 0xF4, 16u32 LE)
    // 2. PUSHM #0x06 (r1, r2) (0xF0, am_qimm(6))
    // 3. MOV.W #0, r1; MOV.W #0, r2
    // 4. POPM #0x06 (0xF2, am_qimm(6))
    // 5. DISPOSE (0xCC)
    // 6. RET #0 (0xF6, am_qimm(0))
    let mut callee = Vec::new();
    callee.extend_from_slice(&[0xF4, 0xF4]);
    callee.extend_from_slice(&16u32.to_le_bytes());
    callee.extend_from_slice(&[0xF0, am_qimm(6)]);
    callee.extend_from_slice(&[0x0F, f1_to_reg(false, 1), am_qimm(0)]);
    callee.extend_from_slice(&[0x0F, f1_to_reg(false, 2), am_qimm(0)]);
    callee.extend_from_slice(&[0xF2, am_qimm(6)]);
    callee.push(0xCC);
    callee.extend_from_slice(&[0xF6, am_qimm(0)]);
    bus.load(0x2000, &callee);

    cpu.step(&mut bus); // CALL
    assert_eq!(cpu.pc, 0x2000);
    assert_eq!(cpu.r[reg::AP], 0x7FF0);

    cpu.step(&mut bus); // PREPARE #16
    assert_eq!(cpu.r[reg::FP], 0x8000 - 12); // AP + PC + FP pushed = 12 bytes
    assert_eq!(cpu.r[reg::SP], 0x8000 - 28); // 16 bytes local frame

    for _ in 0..6 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.pc, 0x1004);
    assert_eq!(cpu.r[reg::SP], 0x8000);
    assert_eq!(cpu.r[reg::FP], 0x7777);
    assert_eq!(cpu.r[reg::AP], 0x6666);
    assert_eq!(cpu.r[1], 0x1111_1111);
    assert_eq!(cpu.r[2], 0x2222_2222);

    // Test DBR loop counting down 4 times
    cpu.pc = 0x3000;
    cpu.r[5] = 4;
    cpu.r[6] = 0;
    // 0x3000: INC.W r6 (0xD5, am_reg(6))
    // 0x3002: DBR r5, -2 (0xC7, (2<<5)|5 = 0x45, disp16 = -2 = 0xFFFE)
    bus.load(0x3000, &[0xD5, am_reg(6), 0xC7, 0x45, 0xFE, 0xFF]);
    for _ in 0..8 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.r[5], 0);
    assert_eq!(cpu.r[6], 4);
    assert_eq!(cpu.pc, 0x3006);
}

#[test]
fn interrupts_nmi_halt_fast_forward_stack_banking_and_io() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();

    // Configure SBR = 0x0001_0000, ISP = 0x9000, L0SP = 0xA000
    cpu.write_preg(preg::SBR, 0x0001_0000);
    cpu.write_preg(preg::ISP, 0x9000);
    cpu.write_preg(preg::L0SP, 0xA000);
    // Switch to L0SP and enable IRQs (IS=0, ID=0)
    cpu.set_psw(0);
    assert_eq!(cpu.r[reg::SP], 0xA000);

    // Vector 0x20 -> IRQ handler at 0x4000; Vector 0x02 -> NMI handler at 0x5000
    bus.write_le32(0x0001_0000 + 0x20 * 4, 0x4000);
    bus.write_le32(0x0001_0000 + u32::from(vector::NMI) * 4, 0x5000);

    // Main program at 0x1000: OUT.W r1 -> port 0x200, IN.W port 0x200 -> r2, HALT, NOP
    cpu.pc = 0x1000;
    cpu.r[1] = 0xABCD_1234;
    let mut main_code = Vec::new();
    // OUT.W r1, #0x200 (0x5B, sub=0x0D, m1=1, m2=0, am1=reg(1), am2=imm32(0x200))
    main_code.extend_from_slice(&[0x5B, sub_m(true, false, 0x0D), am_reg(1), 0xF4]);
    main_code.extend_from_slice(&0x0000_0200u32.to_le_bytes());
    // IN.W #0x200, r2 (0x5B, sub=0x0A, m1=0, m2=1, am1=imm32(0x200), am2=reg(2))
    main_code.extend_from_slice(&[0x5B, sub_m(false, true, 0x0A), 0xF4]);
    main_code.extend_from_slice(&0x0000_0200u32.to_le_bytes());
    main_code.push(am_reg(2));
    // HALT (0x00), NOP (0xCD)
    main_code.extend_from_slice(&[0x00, 0xCD]);
    bus.load(0x1000, &main_code);

    // IRQ handler at 0x4000: MOV.W #1, r10; RETIU #0 (0xF8, am_qimm(0))
    bus.load(0x4000, &[0x0F, f1_to_reg(false, 10), am_qimm(1), 0xF8, am_qimm(0)]);
    // NMI handler at 0x5000: MOV.W #2, r11; RETIS #0 (0xFA, am_qimm(0))
    bus.load(0x5000, &[0x0F, f1_to_reg(false, 11), am_qimm(2), 0xFA, am_qimm(0)]);

    cpu.step(&mut bus); // OUT.W
    cpu.step(&mut bus); // IN.W
    assert_eq!(cpu.r[2], 0xABCD_1234);

    cpu.step(&mut bus); // HALT
    assert!(cpu.halted);

    // Fast-forward 1000 cycles while halted
    let before = cpu.cycles();
    assert_eq!(cpu.run(&mut bus, 1000), 1000);
    assert_eq!(cpu.cycles() - before, 1000);
    assert!(cpu.halted);

    // Assert external IRQ vector 0x20: wakes CPU, switches to ISP, runs handler, RETIU restores L0SP
    bus.irq = true;
    bus.irq_vec = 0x20;
    cpu.step(&mut bus); // IRQ entry
    assert!(!cpu.halted);
    assert_eq!(bus.irq_acked, 1);
    assert_eq!(cpu.pc, 0x4000);
    assert_eq!(cpu.r[reg::SP], 0x9000 - 8); // switched to ISP and pushed PSW + PC
    assert!(cpu.flag(psw::IS) && cpu.flag(psw::ID));

    cpu.step(&mut bus); // MOV.W #1, r10
    cpu.step(&mut bus); // RETIU #0
    assert_eq!(cpu.r[10], 1);
    assert_eq!(cpu.r[reg::SP], 0xA000); // back on L0SP!
    assert!(!cpu.flag(psw::IS) && !cpu.flag(psw::ID));

    // Disable IRQs via PSW.ID=1, verify IRQ is masked while NMI still fires
    cpu.set_flag(psw::ID, true);
    bus.irq = true;
    cpu.step(&mut bus); // executes NOP, IRQ stayed masked
    assert_eq!(bus.irq_acked, 1);

    cpu.raise_nmi();
    cpu.step(&mut bus); // NMI entry
    assert_eq!(cpu.pc, 0x5000);
    cpu.step(&mut bus); // MOV.W #2, r11
    cpu.step(&mut bus); // RETIS #0
    assert_eq!(cpu.r[11], 2);
}

#[test]
fn savestate_roundtrip() {
    let mut cpu = V60::v70();
    cpu.pc = 0x0012_3456;
    cpu.r[0] = 0xAAAA_BBBB;
    cpu.r[15] = 0x1234_5678;
    cpu.r[reg::SP] = 0x0000_9990;
    cpu.write_preg(preg::SBR, 0x000F_0000);
    cpu.write_preg(preg::L0SP, 0x0008_0000);
    cpu.write_preg(preg::SYCW, 0x0000_0055);
    cpu.set_psw(psw::IS | psw::Z | psw::CY);
    cpu.halted = true;
    cpu.nmi_pending = true;

    let mut save_io = StateIo::save();
    cpu.state(&mut save_io);
    assert_eq!(save_io.failed(), None);
    let bytes = save_io.into_bytes();

    let mut loaded = V60::new(); // deliberately start with different model (V60)
    let mut load_io = StateIo::load(bytes);
    loaded.state(&mut load_io);
    assert_eq!(load_io.failed(), None);

    assert_eq!(loaded.model(), Model::V70);
    assert_eq!(loaded.addr_mask(), 0xFFFF_FFFF);
    assert_eq!(loaded.pc, cpu.pc);
    assert_eq!(loaded.r, cpu.r);
    assert_eq!(loaded.psw, cpu.psw);
    assert_eq!(loaded.read_preg(preg::SBR), 0x000F_0000);
    assert_eq!(loaded.read_preg(preg::L0SP), 0x0008_0000);
    assert_eq!(loaded.read_preg(preg::SYCW), 0x0000_0055);
    assert_eq!(loaded.halted, cpu.halted);
    assert_eq!(loaded.nmi_pending, cpu.nmi_pending);
    assert_eq!(loaded.cycles(), cpu.cycles());
}

#[test]
fn bit_ops_tasi_reg_to_mem_sign_ext_rotc_and_system_regs() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.pc = 0x1000;
    cpu.r[1] = 0x2000; // memory scratch base
    cpu.r[2] = 0x0000_0085; // -123 as i8
    cpu.r[3] = 0xAABB_CCDD;

    let mut code = Vec::new();
    // 1. MOV.W r3 -> [r1] (D=1: f1_from_reg(false, 3), am=[r1])
    code.extend_from_slice(&[0x0F, f1_from_reg(false, 3), am_ind(1)]);
    // 2. MOVSB.W r2, r4 -> 0xFFFF_FF85
    code.extend_from_slice(&[0x0C, f1_to_reg(true, 4), am_reg(2)]);
    // 3. MOVZB.W r2, r5 -> 0x0000_0085
    code.extend_from_slice(&[0x0D, f1_to_reg(true, 5), am_reg(2)]);
    // 4. SET1 #9 (qimm), [r1] -> sets bit 9 (byte 1 bit 1) at 0x2000; old bit 9 of 0xCCDD is 0 -> Z=1
    code.extend_from_slice(&[0x5B, sub_m(false, false, 0x01), am_qimm(9), am_ind(1)]);
    // 5. TEST1 #9, [r1] -> now bit 9 is 1 -> Z=0
    code.extend_from_slice(&[0x5B, sub_m(false, false, 0x00), am_qimm(9), am_ind(1)]);
    // 6. NOT1 #9, [r1] -> clears bit 9 back to 0
    code.extend_from_slice(&[0x5B, sub_m(false, false, 0x03), am_qimm(9), am_ind(1)]);
    // 7. TASI 4[r1] (byte at 0x2004 starts 0 -> Z=1, written 0xFF)
    code.extend_from_slice(&[0xCE, 0x01, 0x04]);
    // 8. LDPR r3, SBR (preg 5) via Format I: op=0x12, D=0, M=1, dst=5, am=reg(3)
    code.extend_from_slice(&[0x12, f1_to_reg(true, preg::SBR as u8), am_reg(3)]);
    // 9. STPR SBR (preg 5), r6 via Format I: op=0x17, D=0, M=1, dst=6, am=reg(5)
    code.extend_from_slice(&[0x17, f1_to_reg(true, 6), am_reg(preg::SBR as u8)]);
    // 10. UPDPSW.H #0x000F, #0x0008 (set CY=1, clear Z/S/OV) via Format VII 0x93
    code.extend_from_slice(&[0x93, sub_m(false, false, 0), am_qimm(0xF), am_qimm(0x8)]);
    // 11. ROTC.B #1, r7(=0x80) with CY=1 -> r7_lo = 0x01, CY=1
    code.extend_from_slice(&[0x55, sub_m(false, true, 0), am_qimm(1), am_reg(7)]);
    // 12. GETPSW r8 (0xFD, am_reg(8))
    code.extend_from_slice(&[0xFD, am_reg(8)]);
    // 13. CHKAR [r1], r0 (0x5B, sub=0x10)
    code.extend_from_slice(&[0x5B, sub_m(false, true, 0x10), am_ind(1), am_reg(0)]);

    cpu.r[7] = 0x0000_0080;
    bus.load(0x1000, &code);

    cpu.step(&mut bus); // MOV.W r3 -> [r1]
    assert_eq!(bus.read_le32(0x2000), 0xAABB_CCDD);

    cpu.step(&mut bus); // MOVSB.W
    cpu.step(&mut bus); // MOVZB.W
    assert_eq!(cpu.r[4], 0xFFFF_FF85);
    assert_eq!(cpu.r[5], 0x0000_0085);

    cpu.step(&mut bus); // SET1
    assert!(cpu.flag(psw::Z));
    assert_eq!(bus.read_le32(0x2000), 0xAABB_CEDD);

    cpu.step(&mut bus); // TEST1
    assert!(!cpu.flag(psw::Z));

    cpu.step(&mut bus); // NOT1
    assert_eq!(bus.read_le32(0x2000), 0xAABB_CCDD);

    cpu.step(&mut bus); // TASI
    assert!(cpu.flag(psw::Z));
    assert_eq!(bus.read_u8(0x2004), 0xFF);

    cpu.step(&mut bus); // LDPR
    cpu.step(&mut bus); // STPR
    assert_eq!(cpu.r[6], 0xAABB_CCDD);

    cpu.step(&mut bus); // UPDPSW.H
    assert!(cpu.flag(psw::CY));
    assert!(!cpu.flag(psw::Z));

    cpu.step(&mut bus); // ROTC.B
    assert_eq!(cpu.r[7] & 0xFF, 0x01);
    assert!(cpu.flag(psw::CY));

    cpu.step(&mut bus); // GETPSW
    assert_eq!(cpu.r[8], cpu.psw);

    cpu.step(&mut bus); // CHKAR
    assert!(!cpu.flag(psw::Z) && !cpu.flag(psw::CY));
}

#[test]
fn branches_bsr_rsr_traps_and_zero_divide() {
    let mut cpu = V60::v70();
    let mut bus = TestBus::default();
    cpu.write_preg(preg::SBR, 0x0001_0000);
    cpu.r[reg::SP] = 0x8000;
    bus.write_le32(0x0001_0000 + u32::from(vector::ZERO_DIVIDE) * 4, 0x5000);
    bus.write_le32(0x0001_0000 + u32::from(vector::TRAP_BASE + 3) * 4, 0x6000);

    // 0x1000: CMP.W #5, r1(=5) -> Z=1
    // 0x1003: BE +4 (0x64, 0x04) -> jumps to 0x1007 (skips 0x1005..0x1006)
    // 0x1007: BSR +0x0100 (0x7B, 0x00, 0x01) -> calls 0x1107, pushes 0x100A
    // 0x100A: TRAP #3 (0xFE, am_qimm(3)) -> vector 0x33 -> 0x6000
    // 0x1107: MOV.W #0xA, r9; RSR (0xCA)
    // 0x6000: DIV.W #0, r9 -> Zero Divide -> 0x5000
    cpu.pc = 0x1000;
    cpu.r[1] = 5;
    bus.load(
        0x1000,
        &[
            0x1B,
            f1_to_reg(false, 1),
            am_qimm(5),
            0x64,
            0x04,
            0xCD,
            0xCD,
            0x7B,
            0x00,
            0x01,
            0xFE,
            am_qimm(3),
        ],
    );
    bus.load(0x1107, &[0x0F, f1_to_reg(false, 9), am_qimm(0xA), 0xCA]);
    bus.load(0x6000, &[0x42, sub_m(false, true, 0), am_qimm(0), am_reg(9)]);

    cpu.step(&mut bus); // CMP.W
    assert!(cpu.flag(psw::Z));
    cpu.step(&mut bus); // BE +4
    assert_eq!(cpu.pc, 0x1007);
    cpu.step(&mut bus); // BSR +0x100
    assert_eq!(cpu.pc, 0x1107);
    cpu.step(&mut bus); // MOV.W
    cpu.step(&mut bus); // RSR
    assert_eq!(cpu.r[9], 0xA);
    assert_eq!(cpu.pc, 0x100A);
    cpu.step(&mut bus); // TRAP #3
    assert_eq!(cpu.pc, 0x6000);
    cpu.step(&mut bus); // DIV.W #0 -> ZERO_DIVIDE
    assert_eq!(cpu.pc, 0x5000);
}
