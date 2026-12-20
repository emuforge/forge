//! Comprehensive unit tests for [`Tms34010`] (TMS34010 and TMS34020).

use std::collections::HashMap;

use forge_state::{StateIo, Stateful};

use crate::{Bus, Tms34010, breg, control, dpyctl, hstctl, int_bit, io_reg, io_reg34020, st};

/// Sparse 16-bit word-addressed test memory bus (keyed by 16-bit-aligned bit address).
struct TestBus {
    mem: HashMap<u32, u16>,
    vram_base: u32,
    vram_end: u32,
    sr_reads: Vec<u32>,
    sr_writes: Vec<u32>,
    io_writes: Vec<(u16, u16)>,
}

impl TestBus {
    fn new() -> Self {
        Self {
            mem: HashMap::new(),
            vram_base: 0x0000_0000,
            vram_end: 0x0010_0000,
            sr_reads: Vec::new(),
            sr_writes: Vec::new(),
            io_writes: Vec::new(),
        }
    }

    fn load_words(&mut self, start_bit_addr: u32, words: &[u16]) {
        for (i, &w) in words.iter().enumerate() {
            self.mem.insert(start_bit_addr.wrapping_add((i as u32) * 16), w);
        }
    }

    fn write_vec(&mut self, vec_addr: u32, target: u32) {
        self.mem.insert(vec_addr, target as u16);
        self.mem.insert(vec_addr.wrapping_add(16), (target >> 16) as u16);
    }

    fn read_word(&self, bit_addr: u32) -> u16 {
        *self.mem.get(&(bit_addr & !0xF)).unwrap_or(&0)
    }
}

impl Bus for TestBus {
    fn read_u16(&mut self, addr: u32) -> u16 {
        *self.mem.get(&(addr & !0xF)).unwrap_or(&0)
    }

    fn write_u16(&mut self, addr: u32, val: u16) {
        self.mem.insert(addr & !0xF, val);
    }

    fn write_io(&mut self, reg: u16, val: u16) {
        self.io_writes.push((reg, val));
    }

    fn shiftreg_read(&mut self, addr: u32) -> bool {
        if addr >= self.vram_base && addr < self.vram_end {
            self.sr_reads.push(addr);
            true
        } else {
            false
        }
    }

    fn shiftreg_write(&mut self, addr: u32) -> bool {
        if addr >= self.vram_base && addr < self.vram_end {
            self.sr_writes.push(addr);
            true
        } else {
            false
        }
    }
}

#[test]
fn reset_and_basic_alu_complemented_immediates() {
    let mut bus = TestBus::new();
    bus.write_vec(0xFFFF_FFE0, 0x0100_0000);
    // Program at 0x0100_0000:
    // MOVI 100, A0       (0x09C0, 100)
    // ADDI 50, A0        (0x0B00, 50) -> 150
    // SUBI 30, A0        (0x0BE0, !30) -> 120
    // CMPI 120, A0       (0x0B40, !120) -> Z=1, C=0
    // ANDI 0x0F, A0      (0x0B80, !0x0F_lo, !0x0F_hi) -> 120 & 0x0F = 8
    // ADDK 32, A0        (0x1000 | (0 << 5) | 0) -> 40 (K=0 encodes 32!)
    // SUBK 10, A0        (0x1400 | (10 << 5) | 0) -> 30
    // MOVK 32, A1        (0x1800 | (0 << 5) | 1) -> A1 = 32
    // NEG A1             (0x03A1) -> -32, C=1
    // ABS A1             (0x0381) -> +32, N=0, V=0
    let inv30 = !(30u16);
    let inv120 = !(120u16);
    let inv0f = !(0x0000_000Fu32);
    bus.load_words(
        0x0100_0000,
        &[
            0x09C0,
            100,
            0x0B00,
            50,
            0x0BE0,
            inv30,
            0x0B40,
            inv120,
            0x0B80,
            inv0f as u16,
            (inv0f >> 16) as u16,
            0x1000,
            0x1400 | (10 << 5),
            0x1801,
            0x03A1,
            0x0381,
        ],
    );

    let mut cpu = Tms34010::new();
    cpu.reset(&mut bus);
    assert_eq!(cpu.pc, 0x0100_0000);
    assert_eq!(cpu.st, st::RESET);

    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 100);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 150);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 120);
    cpu.step(&mut bus);
    assert_ne!(cpu.st & st::Z, 0);
    assert_eq!(cpu.st & st::C, 0);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 8);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 40);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[0], 30);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[1], 32);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[1] as i32, -32);
    assert_ne!(cpu.st & st::C, 0);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[1], 32);
    assert_eq!(cpu.st & (st::N | st::V | st::Z), 0);
}

#[test]
fn shifts_btst_lmo_mpy_div_mod() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    // BTST K, A0: test bit 7 => K = !7 & 31 = 24
    let btst_7 = 0x1C00 | (24 << 5);
    // SRA 4, A1: K = (32 - 4) & 31 = 28
    let sra_4 = 0x2801 | (28 << 5);
    // SRL 4, A2: K = 28
    let srl_4 = 0x2C02 | (28 << 5);
    // SLA 1, A3: K = 1
    let sla_1 = 0x2003 | (1 << 5);
    // LMO A4, A5: 0x6A00 | (4 << 5) | 5
    let lmo = 0x6A00 | (4 << 5) | 5;
    // MPYS A6, A8 (even Rd => A8=hi, A9=lo): 0x5C00 | (6 << 5) | 8
    let mpys = 0x5C00 | (6 << 5) | 8;
    // DIVS A6, A8 (even Rd => A8=quot, A9=rem): 0x5800 | (6 << 5) | 8
    let divs = 0x5800 | (6 << 5) | 8;
    // MODU A10, A11: 0x6E00 | (10 << 5) | 11
    let modu = 0x6E00 | (10 << 5) | 11;

    bus.load_words(code, &[btst_7, sra_4, srl_4, sla_1, lmo, mpys, divs, modu]);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    cpu.a[0] = 0x0000_0080;
    cpu.a[1] = 0x8000_0000;
    cpu.a[2] = 0x8000_0000;
    cpu.a[3] = 0x4000_0000; // SLA 1 overflows sign
    cpu.a[4] = 0x0010_0000; // bit 20 -> leading_zeros = 11
    cpu.a[6] = 0xFFFF_FFFC; // -4 (FS1=32 at reset)
    cpu.a[8] = 1000;
    cpu.a[10] = 7;
    cpu.a[11] = 25;

    cpu.step(&mut bus); // BTST 7 -> bit is 1 => Z=0
    assert_eq!(cpu.st & st::Z, 0);

    cpu.step(&mut bus); // SRA 4
    assert_eq!(cpu.a[1], 0xF800_0000);

    cpu.step(&mut bus); // SRL 4
    assert_eq!(cpu.a[2], 0x0800_0000);

    cpu.step(&mut bus); // SLA 1 -> 0x8000_0000, V=1, N=1
    assert_eq!(cpu.a[3], 0x8000_0000);
    assert_ne!(cpu.st & st::V, 0);
    assert_ne!(cpu.st & st::N, 0);

    cpu.step(&mut bus); // LMO
    assert_eq!(cpu.a[5], 11);
    assert_eq!(cpu.st & st::Z, 0);

    cpu.step(&mut bus); // MPYS (-4 * 1000 = -4000)
    assert_eq!(cpu.a[8], 0xFFFF_FFFF);
    assert_eq!(cpu.a[9] as i32, -4000);
    assert_ne!(cpu.st & st::N, 0);

    // Add 3 to dividend (-4000 + 3 = -3997), divide by -4 => quot = 999, rem = -1
    cpu.a[9] = (-3997i32) as u32;
    cpu.step(&mut bus); // DIVS
    assert_eq!(cpu.a[8] as i32, 999);
    assert_eq!(cpu.a[9] as i32, -1);

    cpu.step(&mut bus); // MODU 25 % 7 = 4
    assert_eq!(cpu.a[11], 4);
}

#[test]
fn arbitrary_bit_fields_setf_and_mmtm_mmfm() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    // SETF 21, 1 (sign-extended), F=0: 0x0540 | (1 << 5) | 21 = 0x0575
    // MOVE A0, *A1+, 0: 0x9000 | (0 << 5) | 1
    // MOVE *-A1, A2, 0: 0xA400 | (1 << 5) | 2
    // MMTM SP, A0, A2 (mask bit15=A0, bit13=A2 => 0xA000): 0x098F, 0xA000
    // MMFM SP, A3, A4 (mask bit3=A3, bit4=A4 => 0x0018): 0x09AF, 0x0018
    // Note: MMTM pushes A0 first (higher addr), then A2 (lower addr);
    // MMFM pops A4 first (from lowest addr = A2's value!), then A3 (A0's value!).
    bus.load_words(code, &[0x0575, 0x9001, 0xA422, 0x098F, 0xA000, 0x09AF, 0x0018]);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    cpu.sp = 0x0020_0000;
    // Write a 21-bit negative number (bit 20 = 1) at unaligned bit offset 13 (spans 3 words!)
    cpu.a[0] = 0x001A_BCDE;
    cpu.a[1] = 0x0001_000D;

    cpu.step(&mut bus); // SETF 21, 1, 0
    assert_eq!(cpu.field_size(0), 21);
    assert!(cpu.field_signed(0));

    cpu.step(&mut bus); // MOVE A0, *A1+, 0
    assert_eq!(cpu.a[1], 0x0001_000D + 21);

    cpu.step(&mut bus); // MOVE *-A1, A2, 0
    assert_eq!(cpu.a[1], 0x0001_000D);
    // Sign-extended 21-bit value 0x1ABCDE -> 0xFFFA_BCDE
    assert_eq!(cpu.a[2], 0xFFFA_BCDE);
    assert_ne!(cpu.st & st::N, 0);

    cpu.step(&mut bus); // MMTM SP, A0, A2
    assert_eq!(cpu.sp, 0x0020_0000 - 64);

    cpu.step(&mut bus); // MMFM SP, A3, A4
    assert_eq!(cpu.sp, 0x0020_0000);
    assert_eq!(cpu.a[4], 0xFFFA_BCDE); // popped first (top of stack = A2)
    assert_eq!(cpu.a[3], 0x001A_BCDE); // popped second (= A0)
}

#[test]
fn xy_arithmetic_flags_cpw_and_cvxyl() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    // CMPXY A0, A1 (0xE400 | (0 << 5) | 1)
    // CPW A1, A2   (0xE600 | (1 << 5) | 2)
    // CVXYL A1, A3 (0xE800 | (1 << 5) | 3)
    bus.load_words(code, &[0xE401, 0xE622, 0xE823]);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    // A0 = (Y=20, X=10), A1 = (Y=15, X=10)
    cpu.a[0] = (20 << 16) | 10;
    cpu.a[1] = (15 << 16) | 10;
    cpu.b[breg::WSTART] = (20 << 16) | 5;
    cpu.b[breg::WEND] = (40 << 16) | 25;
    cpu.b[breg::OFFSET] = 0x0010_0000;
    cpu.io[io_reg::PSIZE] = 8;
    // Pitch = 4096 bits (2^12) => CONVDP = LMO(4096) = 31 - 12 = 19
    cpu.io[io_reg::CONVDP] = 19;

    cpu.step(&mut bus); // CMPXY: X equal (N=1, V=0), Y less (C=1, Z=0)
    assert_ne!(cpu.st & st::N, 0);
    assert_eq!(cpu.st & st::V, 0);
    assert_ne!(cpu.st & st::C, 0);
    assert_eq!(cpu.st & st::Z, 0);

    cpu.step(&mut bus); // CPW: Y=15 < Ymin=20 => bit 7 (0x80), V=1
    assert_eq!(cpu.a[2], 0x0080);
    assert_ne!(cpu.st & st::V, 0);

    cpu.step(&mut bus); // CVXYL: 0x0010_0000 + 15*4096 + 10*8
    assert_eq!(cpu.a[3], 0x0010_0000 + 15 * 4096 + 80);
}

#[test]
fn fill_pixblt_clipping_transparency_pmask_and_line() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    // FILL XY (0x0FE0), PIXBLT B,XY (0x0FA0), LINE 0 (0xDF1A)
    bus.load_words(code, &[0x0FE0, 0x0FA0, 0xDF1A]);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    cpu.io[io_reg::PSIZE] = 8;
    // Pitch = 256 bits (32 pixels * 8 bpp) = 2^8 => CONVDP = LMO(256) = 31 - 8 = 23
    cpu.io[io_reg::CONVDP] = 23;
    cpu.io[io_reg::CONVSP] = 23;
    cpu.b[breg::OFFSET] = 0x0000_0000;
    // Window: X in [2..=5], Y in [1..=3]
    cpu.b[breg::WSTART] = (1 << 16) | 2;
    cpu.b[breg::WEND] = (3 << 16) | 5;
    // Active clipping (W=3)
    cpu.io[io_reg::CONTROL] = 3 << 6;
    // Fill [0..=7] x [0..=4] with color 0xAA, PMASK=0x0F (protect low nibble)
    cpu.io[io_reg::PMASK] = 0x000F;
    cpu.b[breg::DADDR] = 0;
    cpu.b[breg::DYDX] = (5 << 16) | 8;
    cpu.b[breg::COLOR1] = 0xAA;

    cpu.step(&mut bus); // FILL XY
    // (1, 1) is outside window -> still 0
    assert_eq!(cpu.read_field(&mut bus, 256 + 8, 8, false), 0x00);
    // (2, 1) is inside window -> 0xAA masked with !0x0F = 0xA0
    assert_eq!(cpu.read_field(&mut bus, 256 + 16, 8, false), 0xA0);
    // (6, 1) is outside window -> still 0
    assert_eq!(cpu.read_field(&mut bus, 256 + 48, 8, false), 0x00);

    // Now PIXBLT B,XY with transparency T=1 and COLOR1=0 (black foreground over 0xA0!)
    cpu.io[io_reg::PMASK] = 0x0000;
    cpu.io[io_reg::CONTROL] = (3 << 6) | control::T;
    // 1-bpp source bitmap at 0x0008_0000: bits 0b1010 (x=0 -> 0 transparent, x=1 -> 1 black)
    bus.load_words(0x0008_0000, &[0b0000_1010]);
    cpu.b[breg::SADDR] = 0x0008_0000;
    cpu.b[breg::SPTCH] = 16;
    cpu.b[breg::DADDR] = (1 << 16) | 2; // (2, 1)
    cpu.b[breg::DYDX] = (1 << 16) | 4; // 4x1
    cpu.b[breg::COLOR0] = 0xFF;
    cpu.b[breg::COLOR1] = 0x00; // black must still draw on 1-bits!

    cpu.step(&mut bus); // PIXBLT B,XY
    assert_eq!(cpu.read_field(&mut bus, 256 + 16, 8, false), 0xA0); // bit 0 = 0 -> transparent
    assert_eq!(cpu.read_field(&mut bus, 256 + 24, 8, false), 0x00); // bit 1 = 1 -> COLOR1=0
    assert_eq!(cpu.read_field(&mut bus, 256 + 32, 8, false), 0xA0); // bit 2 = 0 -> transparent
    assert_eq!(cpu.read_field(&mut bus, 256 + 40, 8, false), 0x00); // bit 3 = 1 -> COLOR1=0

    // Now LINE 0 from (0, 0) to (4, 2) with no windowing and COLOR1=0x55
    cpu.io[io_reg::CONTROL] = 0;
    cpu.b[breg::DADDR] = 0; // (0,0)
    cpu.b[breg::DYDX] = (2 << 16) | 4; // b=2, a=4
    cpu.b[breg::SADDR] = 0; // d = 2*2 - 4 = 0
    cpu.b[breg::COUNT] = 5;
    cpu.b[breg::INC1] = (1 << 16) | 1; // (+1, +1)
    cpu.b[breg::INC2] = 1; // (+1, 0)
    cpu.b[breg::COLOR1] = 0x55;

    cpu.step(&mut bus); // LINE 0
    for &(x, y) in &[(0u32, 0u32), (1, 1), (2, 1), (3, 2), (4, 2)] {
        assert_eq!(cpu.read_field(&mut bus, y * 256 + x * 8, 8, false), 0x55);
    }
}

#[test]
fn host_interface_shiftreg_scanline_irq_and_reti() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    let isr = 0x0100_1000u32;
    bus.write_vec(0xFFFF_FFE0, code);
    bus.write_vec(0xFFFF_FEA0, isr); // Trap 10 = Display Interrupt (DI)

    // Main: EINT (0x0D60), PIXT *A0, A1 (0xFA01), PIXT A1, *A0 (0xF820), NOP (0x0300)
    bus.load_words(code, &[0x0D60, 0xFA01, 0xF820, 0x0300]);
    // ISR: MOVK 7, A7 (0x1807 | (7 << 5)), RETI (0x0940)
    bus.load_words(isr, &[0x1807 | (7 << 5), 0x0940]);

    let mut cpu = Tms34010::new();
    cpu.reset(&mut bus);
    cpu.sp = 0x0020_0000;

    // Host interface write + auto-increment (HFS1:HFS0: 0=HSTADRL, 1=HSTADRH, 2=HSTDATA, 3=HSTCTL)
    cpu.host_write(&mut bus, 3, hstctl::INCW | hstctl::INCR);
    cpu.host_write(&mut bus, 0, 0x0000);
    cpu.host_write(&mut bus, 1, 0x0030);
    cpu.host_write(&mut bus, 2, 0x1234);
    cpu.host_write(&mut bus, 2, 0x5678);
    assert_eq!(bus.read_word(0x0030_0000), 0x1234);
    assert_eq!(bus.read_word(0x0030_0010), 0x5678);
    // Rewind and read back via host interface
    cpu.host_write(&mut bus, 0, 0x0000);
    cpu.host_write(&mut bus, 1, 0x0030);
    assert_eq!(cpu.host_read(&mut bus, 2), 0x1234);
    assert_eq!(cpu.host_read(&mut bus, 2), 0x5678);

    // Enable VRAM Shift Register Transfer (DPYCTL.SRT) and verify callbacks
    cpu.io[io_reg::DPYCTL] = dpyctl::SRT;
    cpu.a[0] = 0x0000_1000; // inside VRAM range [0..0x0010_0000)
    cpu.step(&mut bus); // EINT
    cpu.step(&mut bus); // PIXT *A0, A1 -> triggers shiftreg_read
    cpu.step(&mut bus); // PIXT A1, *A0 -> triggers shiftreg_write
    assert_eq!(bus.sr_reads, vec![0x0000_1000]);
    assert_eq!(bus.sr_writes, vec![0x0000_1000]);
    cpu.io[io_reg::DPYCTL] = 0;

    // Trigger Display Interrupt via scanline helper
    cpu.io[io_reg::DPYINT] = 100;
    cpu.io[io_reg::INTENB] = int_bit::DI;
    cpu.set_scanline(99);
    assert_eq!(cpu.io[io_reg::INTPEND] & int_bit::DI, 0);
    cpu.advance_scanline();
    assert_eq!(cpu.io[io_reg::VCOUNT], 100);
    assert_ne!(cpu.io[io_reg::INTPEND] & int_bit::DI, 0);

    // Next step takes DI trap to ISR
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, isr);
    assert_eq!(cpu.st & st::IE, 0);
    // Clear INTPEND.DI via write-0-to-clear (write !int_bit::DI to 0xC000_0120)
    cpu.write_field(&mut bus, 0xC000_0120, 16, u32::from(!int_bit::DI));
    assert_eq!(cpu.io[io_reg::INTPEND] & int_bit::DI, 0);

    cpu.step(&mut bus); // MOVK 7, A7
    assert_eq!(cpu.a[7], 7);
    cpu.step(&mut bus); // RETI
    assert_eq!(cpu.pc, code + 48);
    assert_ne!(cpu.st & st::IE, 0);
}

#[test]
fn tms34020_extensions_and_savestate_roundtrip() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    // REV A0 (0x0020)
    // RMO A1, A2 (0x7A00 | (1 << 5) | 2 = 0x7A22)
    // CMPK 5, A2 (0x3400 | (5 << 5) | 2 = 0x34A2)
    // VLCOL (0x0A00)
    // VFILL L (0x0A40)
    // CLIP (0x08F2)
    // BLMOVE 0,0 (0x00F0)
    bus.load_words(code, &[0x0020, 0x7A22, 0x34A2, 0x0A00, 0x0A40, 0x08F2, 0x00F0]);

    let mut cpu = Tms34010::tms34020();
    cpu.pc = code;
    cpu.a[1] = 0x0000_0020; // bit 5 -> RMO = 5
    cpu.io[io_reg::PSIZE] = 32;
    cpu.b[breg::COLOR1] = 0xDEAD_BEEF;
    cpu.b[breg::DADDR] = 0x0002_0000;
    cpu.b[breg::DPTCH] = 64;
    cpu.b[breg::DYDX] = (1 << 16) | 2;

    cpu.step(&mut bus); // REV -> 8
    assert_eq!(cpu.a[0], 8);
    cpu.step(&mut bus); // RMO -> 5
    assert_eq!(cpu.a[2], 5);
    cpu.step(&mut bus); // CMPK 5, A2 -> Z=1
    assert_ne!(cpu.st & st::Z, 0);
    cpu.step(&mut bus); // VLCOL
    cpu.step(&mut bus); // VFILL L (32 bpp)
    assert_eq!(cpu.read_field(&mut bus, 0x0002_0000, 32, false), 0xDEAD_BEEF);
    assert_eq!(cpu.read_field(&mut bus, 0x0002_0020, 32, false), 0xDEAD_BEEF);

    // CLIP test
    cpu.b[breg::WSTART] = (10 << 16) | 10;
    cpu.b[breg::WEND] = (20 << 16) | 20;
    cpu.b[breg::DADDR] = (5 << 16) | 5;
    cpu.b[breg::SADDR] = 0;
    cpu.b[breg::DYDX] = (10 << 16) | 10; // [5..=14] x [5..=14] clipped to [10..=14] (5x5)
    cpu.step(&mut bus); // CLIP
    assert_eq!(cpu.st & st::V, 0);
    assert_eq!(cpu.b[breg::DADDR], (10 << 16) | 10);
    assert_eq!(cpu.b[breg::SADDR], (5 << 16) | 5);
    assert_eq!(cpu.b[breg::DYDX], (5 << 16) | 5);

    // BLMOVE 64 bits from 0x0002_0000 to 0x0003_0000
    cpu.b[breg::SADDR] = 0x0002_0000;
    cpu.b[breg::DADDR] = 0x0003_0000;
    cpu.b[breg::DYDX] = 64;
    cpu.step(&mut bus); // BLMOVE
    assert_eq!(cpu.read_field(&mut bus, 0x0003_0000, 32, false), 0xDEAD_BEEF);
    assert_eq!(cpu.read_field(&mut bus, 0x0003_0020, 32, false), 0xDEAD_BEEF);

    // Savestate roundtrip
    let mut save_io = StateIo::save();
    cpu.state(&mut save_io);
    let bytes = save_io.into_bytes();

    let mut restored = Tms34010::new();
    let mut load_io = StateIo::load(bytes);
    restored.state(&mut load_io);
    assert!(load_io.failed().is_none());
    assert_eq!(restored, cpu);
}

#[test]
fn control_flow_dsjs_call_rets_jrcc_and_jacc() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    let sub = 0x0100_0200u32;
    // At code:
    //   0: MOVK 4, A0        (0x1800 | (4 << 5))
    //  16: ADDK 1, A1        (0x1001 | (1 << 5))
    //  32: DSJS A0, -2       (0x3C00 | (2 << 5) | 0) -> loops back to +16 four times!
    //  48: CALLA sub         (0x0D5F, sub_lo, sub_hi)
    //  96: CMPI 4, A1        (0x0B41, !4)
    // 128: JRZ +1            (0xCA01) -> skips next word to 160
    // 144: MOVK 9, A2        (0x1802 | (9 << 5)) (skipped)
    // 160: MOVK 1, A3        (0x1803 | (1 << 5))
    bus.load_words(
        code,
        &[
            0x1800 | (4 << 5),
            0x1001 | (1 << 5),
            0x3C00 | (2 << 5),
            0x0D5F,
            sub as u16,
            (sub >> 16) as u16,
            0x0B41,
            !(4u16),
            0xCA01,
            0x1802 | (9 << 5),
            0x1803 | (1 << 5),
        ],
    );
    // Subroutine at sub: ADDK 10, A4 (0x1004 | (10 << 5)), RETS 2 (0x0962 -> SP += 32)
    bus.load_words(sub, &[0x1004 | (10 << 5), 0x0962]);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    cpu.sp = 0x0020_0000;

    // Step through loop (1 MOVK + 4 * (ADDK + DSJS) = 9 instructions)
    for _ in 0..9 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.a[0], 0);
    assert_eq!(cpu.a[1], 4);
    assert_eq!(cpu.pc, code + 48);

    // CALLA -> sub -> ADDK -> RETS 2
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, sub);
    assert_eq!(cpu.sp, 0x0020_0000 - 32);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[4], 10);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, code + 96);
    assert_eq!(cpu.sp, 0x0020_0000 + 32); // popped 32 + 2*16

    // CMPI 4, A1 -> JRZ +1 -> MOVK 1, A3
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a[2], 0);
    assert_eq!(cpu.a[3], 1);
}

#[test]
fn pixblt_ppop_pick_violation_pixt_and_drav() {
    let mut bus = TestBus::new();
    let code = 0x0100_0000u32;
    // PIXBLT L,L (0x0F00), FILL XY (0x0FE0), FILL XY (0x0FE0), DRAV A0, A1 (0xF601), PIXT *A2, XY, A3 (0xF243)
    bus.load_words(code, &[0x0F00, 0x0FE0, 0x0FE0, 0xF601, 0xF243]);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    cpu.io[io_reg::PSIZE] = 8;
    cpu.io[io_reg::CONVDP] = 24; // pitch = 256 bits (32 pixels)
    cpu.io[io_reg::CONVSP] = 24;
    cpu.b[breg::OFFSET] = 0x0000_0000;

    // Seed src at 0x0004_0000 and dst at 0x0005_0000 for PPOP=17 (saturating add)
    cpu.write_field(&mut bus, 0x0004_0000, 8, 200);
    cpu.write_field(&mut bus, 0x0004_0008, 8, 10);
    cpu.write_field(&mut bus, 0x0005_0000, 8, 100);
    cpu.write_field(&mut bus, 0x0005_0008, 8, 20);
    cpu.io[io_reg::CONTROL] = 17 << 10; // PPOP = ADDS
    cpu.b[breg::SADDR] = 0x0004_0000;
    cpu.b[breg::SPTCH] = 16;
    cpu.b[breg::DADDR] = 0x0005_0000;
    cpu.b[breg::DPTCH] = 16;
    cpu.b[breg::DYDX] = (1 << 16) | 2;

    cpu.step(&mut bus); // PIXBLT L,L with saturating add
    assert_eq!(cpu.read_field(&mut bus, 0x0005_0000, 8, false), 255); // saturated!
    assert_eq!(cpu.read_field(&mut bus, 0x0005_0008, 8, false), 30);

    // W=1 (pick mode): intersects window -> V=1, does not write memory
    cpu.b[breg::WSTART] = (5 << 16) | 5;
    cpu.b[breg::WEND] = (10 << 16) | 10;
    cpu.io[io_reg::CONTROL] = 1 << 6;
    cpu.b[breg::DADDR] = (6 << 16) | 6;
    cpu.b[breg::DYDX] = (2 << 16) | 2;
    cpu.b[breg::COLOR1] = 0x77;
    cpu.step(&mut bus); // FILL XY (pick)
    assert_ne!(cpu.st & st::V, 0);
    assert_eq!(cpu.read_field(&mut bus, 6 * 256 + 6 * 8, 8, false), 0x00);

    // W=2 (window violation): extends outside window -> sets INTPEND.WV and V=1
    cpu.io[io_reg::CONTROL] = 2 << 6;
    cpu.b[breg::DADDR] = (9 << 16) | 9;
    cpu.b[breg::DYDX] = (3 << 16) | 3; // extends to (11,11) > (10,10)
    cpu.step(&mut bus); // FILL XY (violation)
    assert_ne!(cpu.st & st::V, 0);
    assert_ne!(cpu.io[io_reg::INTPEND] & int_bit::WV, 0);

    // DRAV A0, A1 with W=0, then read back via PIXT *A2, XY, A3
    cpu.io[io_reg::CONTROL] = 0;
    cpu.a[0] = (1 << 16) | 2; // step (+2, +1)
    cpu.a[1] = (2 << 16) | 3; // start (3, 2)
    cpu.a[2] = (2 << 16) | 3;
    cpu.b[breg::COLOR1] = 0x42;
    cpu.step(&mut bus); // DRAV
    assert_eq!(cpu.a[1], (3 << 16) | 5); // advanced to (5, 3)
    cpu.step(&mut bus); // PIXT *A2, XY, A3
    assert_eq!(cpu.a[3], 0x42);
}

#[test]
fn movx_movy_trap_status_and_34020_extensions() {
    let mut bus = TestBus::new();

    // Verify MOVX (0xEC00) and MOVY (0xEE00) on TMS34010.
    let code = 0x0001_0000u32;
    bus.write_u16(code, 0xEC01); // MOVX A0, A1
    bus.write_u16(code + 16, 0xEE02); // MOVY A0, A2
    bus.write_u16(code + 32, 0x0905); // TRAP 5

    // Install TRAP 5 vector (vector index 5 -> 0xFFFF_FFE0 - 5*32 = 0xFFFF_FF40).
    let trap_handler = 0x0002_0000u32;
    bus.write_u16(0xFFFF_FF40, trap_handler as u16);
    bus.write_u16(0xFFFF_FF50, (trap_handler >> 16) as u16);

    let mut cpu = Tms34010::new();
    cpu.pc = code;
    cpu.sp = 0x0004_0000;
    cpu.st = st::IE | st::Z | 0x0028; // non-default field sizes + IE set
    cpu.a[0] = 0x1234_5678;
    cpu.a[1] = 0xAAAA_BBBB;
    cpu.a[2] = 0xCCCC_DDDD;

    cpu.step(&mut bus); // MOVX A0, A1
    assert_eq!(cpu.a[1], 0xAAAA_5678);
    cpu.step(&mut bus); // MOVY A0, A2
    assert_eq!(cpu.a[2], 0x1234_DDDD);
    cpu.step(&mut bus); // TRAP 5
    assert_eq!(cpu.pc, trap_handler);
    assert_eq!(cpu.st, st::RESET);

    // Verify TMS34020 interleaved I/O registers (io_reg34020), RPIX, BLMOVE and ADDXYI.
    let mut cpu20 = Tms34010::tms34020();
    cpu20.pc = 0x0003_0000;
    cpu20.io[io_reg::PSIZE] = 8;
    cpu20.io[io_reg::CONTROL] = control::T; // transparency enabled
    cpu20.a[0] = 0x0000_00AB;
    cpu20.a[1] = 0x0005_0003;

    // 0x0280: RPIX A0
    // 0x0C01: ADDXYI 0x0002_0004, A1
    // 0x00F2: BLMOVE 1, 0
    bus.write_u16(0x0003_0000, 0x0280);
    bus.write_u16(0x0003_0010, 0x0C01);
    bus.write_u16(0x0003_0020, 0x0004);
    bus.write_u16(0x0003_0030, 0x0002);
    bus.write_u16(0x0003_0040, 0x00F2);

    // Seed source bytes [0x11, 0x00] and destination bytes [0xFF, 0xFF] for BLMOVE.
    cpu20.write_field(&mut bus, 0x0005_0000, 8, 0x11);
    cpu20.write_field(&mut bus, 0x0005_0008, 8, 0x00);
    cpu20.write_field(&mut bus, 0x0006_0000, 8, 0xFF);
    cpu20.write_field(&mut bus, 0x0006_0008, 8, 0xFF);
    cpu20.b[breg::SADDR] = 0x0005_0000;
    cpu20.b[breg::DADDR] = 0x0006_0000;
    cpu20.b[breg::DYDX] = 16; // 16 bits = 2 bytes

    cpu20.step(&mut bus); // RPIX A0
    assert_eq!(cpu20.a[0], 0xABAB_ABAB);

    cpu20.step(&mut bus); // ADDXYI
    assert_eq!(cpu20.a[1], 0x0007_0007);

    cpu20.step(&mut bus); // BLMOVE 1, 0: a plain copy, transparency or not
    assert_eq!(cpu20.read_field(&mut bus, 0x0006_0000, 8, false), 0x11);
    assert_eq!(cpu20.read_field(&mut bus, 0x0006_0008, 8, false), 0x00);

    // Verify TMS34020 VCOUNT lives at io_reg34020::VCOUNT (28) when advancing scanlines.
    cpu20.io[io_reg34020::VTOTAL] = 288;
    cpu20.set_scanline(20);
    assert_eq!(cpu20.io[io_reg34020::VCOUNT], 20);
    cpu20.advance_scanline();
    assert_eq!(cpu20.io[io_reg34020::VCOUNT], 21);
}

#[test]
fn srt_subword_write_does_not_clobber_shiftreg() {
    struct SrtBus {
        vram: Vec<u16>,
        shiftreg: [u16; 16],
        reads: Vec<u32>,
        writes: Vec<u32>,
        code: Vec<u16>,
    }

    impl Bus for SrtBus {
        fn read_u16(&mut self, addr: u32) -> u16 {
            if addr >= 0x0100_0000 {
                let idx = ((addr - 0x0100_0000) >> 4) as usize;
                return self.code.get(idx).copied().unwrap_or(0);
            }
            let idx = (addr >> 4) as usize;
            self.vram.get(idx).copied().unwrap_or(0)
        }

        fn write_u16(&mut self, addr: u32, val: u16) {
            if addr < 0x0040_0000 {
                let idx = (addr >> 4) as usize;
                if let Some(slot) = self.vram.get_mut(idx) {
                    *slot = val;
                }
            }
        }

        fn shiftreg_read(&mut self, addr: u32) -> bool {
            if addr < 0x0040_0000 {
                self.reads.push(addr);
                let base = (addr >> 4) as usize;
                self.shiftreg.copy_from_slice(&self.vram[base..base + 16]);
                true
            } else {
                false
            }
        }

        fn shiftreg_write(&mut self, addr: u32) -> bool {
            if addr < 0x0040_0000 {
                self.writes.push(addr);
                let base = (addr >> 4) as usize;
                self.vram[base..base + 16].copy_from_slice(&self.shiftreg);
                true
            } else {
                false
            }
        }
    }

    let mut bus = SrtBus {
        vram: vec![0xBEEF; 64],
        shiftreg: [0x1234; 16],
        reads: Vec::new(),
        writes: Vec::new(),
        // FILL L (0x0FC0)
        code: vec![0x0FC0],
    };
    // Blank row 0 in VRAM; rows 1..3 hold non-zero stale pixels.
    bus.vram[0..16].fill(0x0000);

    let mut cpu = Tms34010::new();
    cpu.io[io_reg::DPYCTL] = dpyctl::SRT;
    cpu.io[io_reg::PSIZE] = 8;
    cpu.io[io_reg::CONTROL] = 0;

    // Load blank row 0 into shift register via 8-bit read.
    let _ = cpu.read_pixel(&mut bus, 0x0000_0000, 8);
    assert_eq!(bus.reads, vec![0x0000_0000]);
    assert_eq!(bus.shiftreg, [0x0000; 16]);

    // Write an 8-bit pixel to row 1 while SRT=1: must NOT trigger shiftreg_read on row 1.
    cpu.write_pixel_linear(&mut bus, 0x0000_0100, 0xFF, 8, true);
    assert_eq!(bus.reads, vec![0x0000_0000]);
    assert_eq!(bus.writes, vec![0x0000_0100]);
    assert_eq!(&bus.vram[16..32], &[0x0000; 16]);

    // Execute FILL L across rows 2..3 with PSIZE=8 and non-zero PPOP while SRT=1.
    cpu.pc = 0x0100_0000;
    cpu.io[io_reg::CONTROL] = 1 << 10; // PPOP != 0 to exercise non-fast path too
    cpu.b[breg::DADDR] = 0x0000_0200;
    cpu.b[breg::DPTCH] = 0x0000_0100;
    cpu.b[breg::DYDX] = (2 << 16) | 1;
    cpu.b[breg::COLOR1] = 0xFF;
    cpu.step(&mut bus);

    assert_eq!(bus.reads, vec![0x0000_0000]);
    assert_eq!(bus.writes, vec![0x0000_0100, 0x0000_0200, 0x0000_0300]);
    assert_eq!(&bus.vram[32..64], &[0x0000; 32]);
}

#[test]
fn the_34020_s_own_instructions_are_at_their_opcodes() {
    let mut bus = TestBus::new();
    let mut cpu = Tms34010::tms34020();
    cpu.pc = 0x0003_0000;
    cpu.io[io_reg::PSIZE] = 8;
    cpu.io[io_reg::INTENB] = int_bit::DI;
    cpu.b[breg::SPTCH] = 0x1000;
    cpu.b[breg::OFFSET] = 0x0010_0000;
    cpu.a[1] = 0x0002_0003;
    cpu.a[2] = 0x0005_0000;
    cpu.a[3] = 0x1234;
    cpu.st = cpu.st & !0x3F | 16;
    bus.write_u16(0x0005_0000, 0x7777);
    // MWAIT; SETCSP; CVSXYL A1, A0; GETPS A4; SWAPF *A2, A3, 0; IDLE
    bus.load_words(0x0003_0000, &[0x0080, 0x0251, 0xEA20, 0x02C4, 0x7E43, 0x0040]);
    for _ in 0..5 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.a[0], 0x0010_0000 + 2 * 0x1000 + 3 * 8);
    assert_eq!(cpu.a[4], 8);
    assert_eq!((cpu.a[3], bus.read_u16(0x0005_0000)), (0x7777, 0x1234));
    let waits = cpu.pc;
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, waits);
}

#[test]
fn a_wait_loop_is_passed_to_the_same_state_as_one_that_is_run() {
    struct Waiting {
        memory: TestBus,
        pure: bool,
        reads: u32,
    }
    impl Bus for Waiting {
        fn has_pure_reads(&self) -> bool {
            self.pure
        }
        fn read_is_pure(&self, _addr: u32) -> bool {
            true
        }
        fn read_u16(&mut self, addr: u32) -> u16 {
            self.reads += 1;
            self.memory.read_u16(addr)
        }
        fn write_u16(&mut self, addr: u32, val: u16) {
            self.memory.write_u16(addr, val);
        }
    }
    let run = |pure: bool| {
        let mut bus = Waiting { memory: TestBus::new(), pure, reads: 0 };
        // MOVE *A0, A1, 0; JREQ back to it; ADDK 1, A2; JR back to the start.
        bus.memory.load_words(0x0003_0000, &[0x8401, 0xCAFE, 0x1022, 0xC0FC]);
        let mut cpu = Tms34010::new();
        cpu.pc = 0x0003_0000;
        cpu.a[0] = 0x0005_0000;
        cpu.st = cpu.st & !0x3F | 16;
        let mut took = 0;
        for turn in 0..40 {
            took += cpu.run(&mut bus, 997);
            bus.write_u16(0x0005_0000, u16::from(turn % 3 == 1));
        }
        (cpu.a, cpu.pc, cpu.st, cpu.cycles(), took, bus.reads)
    };
    let (slow, fast) = (run(false), run(true));
    assert_eq!((slow.0, slow.1, slow.2, slow.3, slow.4), (fast.0, fast.1, fast.2, fast.3, fast.4));
    assert!(fast.5 < slow.5 * 2 / 3, "{} reads instead of {}", fast.5, slow.5);
}

/// A bus of 16 KiW that counts the writes of each word.
struct CountingBus {
    mem: Vec<u16>,
    writes: Vec<u32>,
}

impl Bus for CountingBus {
    fn read_u16(&mut self, addr: u32) -> u16 {
        self.mem[(addr >> 4) as usize & 0x3FFF]
    }
    fn write_u16(&mut self, addr: u32, val: u16) {
        self.mem[(addr >> 4) as usize & 0x3FFF] = val;
        self.writes[(addr >> 4) as usize & 0x3FFF] += 1;
    }
}

/// A processor with `code` at 0x3_F000, pitches of 512 bits and noise up to there.
fn blitter(code: u16, psize: u16) -> (Tms34010, CountingBus) {
    let mut noise = 0x1234_5678u32;
    let mem = (0..0x4000)
        .map(|_| {
            noise = noise.wrapping_mul(0x0019_660D).wrapping_add(0x3C6E_F35F);
            // A third of the nibbles are 0, for the transparent pixels.
            let word = (noise >> 16) as u16;
            (0..4).fold(0, |w, n| {
                let nibble = word >> (n * 4) & 15;
                w | if nibble < 5 { 0 } else { nibble } << (n * 4)
            })
        })
        .collect();
    let mut bus = CountingBus { mem, writes: vec![0; 0x4000] };
    bus.mem[0x3F00] = code;
    let mut cpu = Tms34010::new();
    cpu.pc = 0x3_F000;
    cpu.io[io_reg::PSIZE] = psize;
    cpu.io[io_reg::CONVSP] = 22;
    cpu.io[io_reg::CONVDP] = 22;
    cpu.b[breg::SPTCH] = 512;
    cpu.b[breg::DPTCH] = 512;
    (cpu, bus)
}

#[test]
fn a_pixblt_writes_each_word_once() {
    let (mut cpu, mut bus) = blitter(0x0F00, 8);
    cpu.b[breg::SADDR] = 0x1000;
    cpu.b[breg::DADDR] = 0x4008;
    cpu.b[breg::DYDX] = 2 << 16 | 6;
    let from: Vec<u32> =
        (0..6).map(|n| cpu.read_field(&mut bus, 0x1000 + n * 8, 8, false)).collect();
    cpu.step(&mut bus);
    let to: Vec<u32> = (0..6).map(|n| cpu.read_field(&mut bus, 0x4008 + n * 8, 8, false)).collect();
    assert_eq!(from, to);
    assert_eq!(bus.writes[0x400..0x405], [1, 1, 1, 1, 0]);
    assert_eq!(bus.writes.iter().sum::<u32>(), 8);
}

/// The pixel at bit address `addr` of `mem`.
fn pixel(mem: &[u16], addr: u32, psize: u32) -> u16 {
    let word = mem[(addr >> 4) as usize & 0x3FFF] >> (addr & 15);
    if psize == 16 { word } else { word & ((1 << psize) - 1) }
}

#[test]
fn blits_and_fills_in_words_do_what_they_do_pixel_by_pixel() {
    for psize in [1, 2, 4, 8, 16] {
        for control in 0..64u16 {
            let (t, pbh, pbv) = (control & 1 != 0, control & 2 != 0, control & 4 != 0);
            let window = control & 8 != 0;
            // Apart, or over each other: to the right, and by less than a word.
            let over = [0, 0x300, 2, 1][usize::from(control >> 4)];
            for code in [0x0F00, 0x0F20, 0x0F40, 0x0F60, 0x0FC0, 0x0FE0] {
                let (mut cpu, mut bus) = blitter(code, psize as u16);
                let (dx, dy) = (21i32, 3i32);
                let fill = code >= 0x0FC0;
                // Fills know no direction, and a window cuts only what is drawn to X and Y.
                let (back, up) = (pbh && !fill, pbv && !fill);
                let to_xy = matches!(code, 0x0F20 | 0x0F60 | 0x0FE0);
                let cut = window && to_xy;
                cpu.io[io_reg::CONTROL] = if t { control::T } else { 0 }
                    | if pbh { control::PBH } else { 0 }
                    | if pbv { control::PBV } else { 0 }
                    | if window { 3 << 6 } else { 0 };
                let (sx, sy, tx, ty) = if over == 0 {
                    (31, 20, 37, 60)
                } else {
                    (31, 20, 31 + over % 64, 20 + over / 64)
                };
                let at = |x: i32, y: i32| (y * 512 + x * psize as i32) as u32;
                let xy = |x: i32, y: i32| (y as u32) << 16 | x as u32;
                // Going left or up, a linear address is the one behind the first pixel.
                let end = i32::from(back);
                cpu.b[breg::SADDR] =
                    if matches!(code, 0x0F40 | 0x0F60) { xy(sx, sy) } else { at(sx + end, sy) };
                cpu.b[breg::DADDR] = if to_xy { xy(tx, ty) } else { at(tx + end, ty) };
                cpu.b[breg::DYDX] = xy(dx, dy);
                cpu.b[breg::WSTART] = xy(tx - 9, ty - 1);
                cpu.b[breg::WEND] = xy(tx + 12, ty + 1);
                cpu.b[breg::COLOR1] = 0xA5A5_A5A5;

                let mut want = bus.mem.clone();
                for row in 0..dy {
                    let row = if up { -row } else { row };
                    for col in 0..dx {
                        let col = if back { -col } else { col };
                        let (x, y) = (tx + col, ty + row);
                        let inside =
                            (tx - 9..=tx + 12).contains(&x) && (ty - 1..=ty + 1).contains(&y);
                        let colour = if fill {
                            0xA5A5 & if psize == 16 { 0xFFFF } else { (1 << psize) - 1 }
                        } else {
                            pixel(&want, at(sx + col, sy + row), psize)
                        };
                        if cut && !inside || t && colour == 0 {
                            continue;
                        }
                        let place = at(x, y);
                        let word = &mut want[(place >> 4) as usize];
                        let mask = if psize == 16 { 0xFFFF } else { (1u16 << psize) - 1 };
                        *word = *word & !(mask << (place & 15)) | colour << (place & 15);
                    }
                }
                cpu.step(&mut bus);
                assert!(bus.mem == want, "{code:04X}, {psize} bits, case {control:02X}");
            }
        }
    }
}
