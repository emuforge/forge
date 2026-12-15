//! Comprehensive instruction set, addressing mode, ALU, BCD, I/O, RAS, and interrupt tests for
//! the Signetics 2650 CPU.

use forge_s2650::{Bus, CLOCKS_PER_CYCLE, Cpu, psl, psu};

#[derive(Clone, Debug, PartialEq, Eq)]
struct TestBus {
    memory: Vec<u8>,
    data_in: u8,
    data_out: Vec<(u8, u64)>,
    ctrl_in: u8,
    ctrl_out: Vec<(u8, u64)>,
    ext_in: [u8; 256],
    ext_out: Vec<(u8, u8, u64)>,
    sense: bool,
    flag_log: Vec<(bool, u64)>,
    int_at: Option<u64>,
    int_line: bool,
    int_vector: u8,
    int_acks: Vec<u64>,
    last_at: Option<u64>,
    reads: Vec<(u16, u64)>,
}

impl TestBus {
    fn new() -> Self {
        Self {
            memory: vec![0; 0x8000],
            data_in: 0xFF,
            data_out: Vec::new(),
            ctrl_in: 0xFF,
            ctrl_out: Vec::new(),
            ext_in: [0xFF; 256],
            ext_out: Vec::new(),
            sense: false,
            flag_log: Vec::new(),
            int_at: None,
            int_line: false,
            int_vector: 0x03,
            int_acks: Vec::new(),
            last_at: None,
            reads: Vec::new(),
        }
    }

    fn load(&mut self, addr: u16, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            let a = (addr & 0x7FFF).wrapping_add(i as u16) & 0x7FFF;
            self.memory[usize::from(a)] = b;
        }
    }

    fn record_at(&mut self, at: u64) {
        if let Some(prev) = self.last_at {
            assert!(at >= prev, "non-monotonic bus timestamp: {at} < {prev}");
        }
        self.last_at = Some(at);
    }
}

impl Bus for TestBus {
    fn read(&mut self, address: u16, at: u64) -> u8 {
        assert!(address <= 0x7FFF, "15-bit address out of range: {address:#06x}");
        self.record_at(at);
        self.reads.push((address, at));
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, at: u64) {
        assert!(address <= 0x7FFF, "15-bit address out of range: {address:#06x}");
        self.record_at(at);
        self.memory[usize::from(address)] = value;
    }

    fn read_data(&mut self, at: u64) -> u8 {
        self.record_at(at);
        self.data_in
    }

    fn write_data(&mut self, value: u8, at: u64) {
        self.record_at(at);
        self.data_out.push((value, at));
    }

    fn read_ctrl(&mut self, at: u64) -> u8 {
        self.record_at(at);
        self.ctrl_in
    }

    fn write_ctrl(&mut self, value: u8, at: u64) {
        self.record_at(at);
        self.ctrl_out.push((value, at));
    }

    fn read_ext(&mut self, port: u8, at: u64) -> u8 {
        self.record_at(at);
        self.ext_in[usize::from(port)]
    }

    fn write_ext(&mut self, port: u8, value: u8, at: u64) {
        self.record_at(at);
        self.ext_out.push((port, value, at));
    }

    fn sense(&mut self, at: u64) -> bool {
        self.record_at(at);
        self.sense
    }

    fn set_flag(&mut self, flag: bool, at: u64) {
        self.record_at(at);
        self.flag_log.push((flag, at));
    }

    fn int(&mut self, at: u64) -> bool {
        if self.int_line {
            return true;
        }
        self.int_at.is_some_and(|t| at >= t)
    }

    fn next_interrupt(&mut self, at: u64) -> u64 {
        if self.int_line {
            return at;
        }
        match self.int_at {
            Some(t) if t >= at => t,
            Some(_) => at,
            None => u64::MAX,
        }
    }

    fn int_vector(&mut self, at: u64) -> u8 {
        self.record_at(at);
        self.int_acks.push(at);
        self.int_line = false;
        self.int_at = None;
        self.int_vector
    }
}

#[test]
fn power_on_and_reset_state() {
    assert_eq!(CLOCKS_PER_CYCLE, 3);
    let mut cpu = Cpu::new();
    assert_eq!(cpu.pc, 0);
    assert_eq!(cpu.psu, psu::II);
    assert_eq!(cpu.psl, 0);
    assert_eq!(cpu.sp(), 0);
    assert_eq!(cpu.cc(), 0);
    assert!(!cpu.halted);
    assert_eq!(cpu.cycles(), 0);

    cpu.r0 = 0x11;
    cpu.r1_bank0 = 0x22;
    cpu.r3_bank1 = 0x33;
    cpu.ras[0] = 0x1234;
    cpu.pc = 0x4567;
    cpu.psu = psu::F | 5;
    cpu.psl = psl::RS | psl::WC | psl::C;
    cpu.halted = true;

    cpu.reset();
    assert_eq!(cpu.pc, 0);
    assert_eq!(cpu.psu, psu::II);
    assert_eq!(cpu.psl, 0);
    assert!(!cpu.halted);
    // Hardware reset preserves general registers and RAS entries.
    assert_eq!(cpu.r0, 0x11);
    assert_eq!(cpu.r1_bank0, 0x22);
    assert_eq!(cpu.r3_bank1, 0x33);
    assert_eq!(cpu.ras[0], 0x1234);
}

#[test]
fn page_wrapping_fetch_relative_and_indirect() {
    // Sequential fetch wraps strictly within the current 8 KB page (page 1: 0x2000..=0x3FFF).
    let mut bus = TestBus::new();
    bus.memory[0x3FFF] = 0x05; // LODI,r1 imm (opcode at end of page 1)
    bus.memory[0x2000] = 0x7A; // immediate operand wrapped to start of page 1!
    bus.memory[0x4000] = 0xEE; // page 2 start (must NOT be fetched)

    let mut cpu = Cpu::new();
    cpu.pc = 0x3FFF;
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r1_bank0, 0x7A);
    assert_eq!(cpu.pc, 0x2001);
    assert_eq!(cpu.cc(), 1); // positive

    // Relative data wrap (positive & negative) within page 1.
    bus.memory[0x3FF0] = 0x0A; // LODR,r2 +0x15 (PC after fetch = 0x3FF2 -> 0x3FF2 + 0x15 = 0x2007)
    bus.memory[0x3FF1] = 0x15;
    bus.memory[0x2007] = 0x80; // negative value
    cpu.pc = 0x3FF0;
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.r2_bank0, 0x80);
    assert_eq!(cpu.cc(), 2); // negative

    // Negative relative wrap: PC=0x2000, LODR,r3 -4 (0x7C) -> PC after = 0x2002, 0x2002 - 4 = 0x3FFE.
    bus.memory[0x2000] = 0x0B; // LODR,r3
    bus.memory[0x2001] = 0x7C; // -4 in 7-bit signed
    bus.memory[0x3FFE] = 0x00;
    cpu.pc = 0x2000;
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.r3_bank0, 0x00);
    assert_eq!(cpu.cc(), 0); // zero

    // Indirect pointer wrapping across page 1 boundary (0x3FFF -> 0x2000), pointing to page 3!
    bus.memory[0x3FF0] = 0x08; // LODR,r0 *+0x0D (PC after = 0x3FF2, +0x0D = 0x3FFF)
    bus.memory[0x3FF1] = 0x80 | 0x0D; // indirect bit 7 set
    bus.memory[0x3FFF] = 0xE5; // bit 7 ignored -> 0x65 (page 3, offset 0x05xx)
    bus.memory[0x2000] = 0x42; // low byte wrapped to 0x2000 -> target 0x6542
    bus.memory[0x6542] = 0x3C;
    cpu.pc = 0x3FF0;
    assert_eq!(cpu.step(&mut bus), 5); // 3 base + 2 indirect
    assert_eq!(cpu.r0, 0x3C);
    assert_eq!(cpu.cc(), 1);
}

#[test]
fn register_banks_and_load_store_ops() {
    let mut bus = TestBus::new();
    // Bank 0: LODI r0=$10, LODI r1=$20, LODI r2=$80, LODI r3=$00
    // PPSL RS -> Bank 1: LODI r1=$55, STRZ r2 (r2' = r0 = $10), LODZ r1 (r0 = $55)
    // CPSL RS -> Bank 0: LODZ r0 (sets CC from r0), NOP (preserves CC)
    bus.load(
        0x0000,
        &[
            0x04,
            0x10, // LODI,r0 $10
            0x05,
            0x20, // LODI,r1 $20
            0x06,
            0x80, // LODI,r2 $80
            0x07,
            0x00, // LODI,r3 $00
            0x77,
            psl::RS, // PPSL RS
            0x05,
            0x55, // LODI,r1' $55
            0xC2, // STRZ r2' (r2' <- r0 = $10, sets CC=1)
            0x01, // LODZ r1' (r0 <- r1' = $55, sets CC=1)
            0x75,
            psl::RS, // CPSL RS
            0x00,    // LODZ r0 (sets CC from r0 = $55 -> CC=1)
            0xC0,    // NOP (must preserve CC)
        ],
    );

    let mut cpu = Cpu::new();
    for _ in 0..11 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.r0, 0x55);
    assert_eq!((cpu.r1_bank0, cpu.r2_bank0, cpu.r3_bank0), (0x20, 0x80, 0x00));
    assert_eq!((cpu.r1_bank1, cpu.r2_bank1, cpu.r3_bank1), (0x55, 0x10, 0x00));
    assert_eq!(cpu.cc(), 1);

    // Verify 0x00 (LODZ r0) updates CC for zero and negative, while 0xC0 (NOP) does not.
    cpu.r0 = 0x81;
    cpu.psl = psl::CC_EQ;
    bus.load(0x0100, &[0xC0, 0x00]);
    cpu.pc = 0x0100;
    assert_eq!(cpu.step(&mut bus), 2); // NOP
    assert_eq!(cpu.cc(), 0);
    assert_eq!(cpu.step(&mut bus), 2); // LODZ r0
    assert_eq!(cpu.cc(), 2);

    // STRR / STRA must NOT modify CC.
    bus.load(0x0200, &[0xC9, 0x10, 0xCE, 0x03, 0x00]); // STRR,r1 +16; STRA,r2 $0300
    cpu.pc = 0x0200;
    cpu.r1_bank0 = 0x00;
    cpu.r2_bank0 = 0x7F;
    cpu.psl = psl::CC_LT;
    assert_eq!(cpu.step(&mut bus), 3); // STRR
    assert_eq!(bus.memory[0x0212], 0x00);
    assert_eq!(cpu.cc(), 2); // unchanged
    assert_eq!(cpu.step(&mut bus), 4); // STRA
    assert_eq!(bus.memory[0x0300], 0x7F);
    assert_eq!(cpu.cc(), 2); // unchanged
}

#[test]
fn absolute_data_indexing_auto_inc_dec_and_post_indexed_indirect() {
    let mut bus = TestBus::new();
    // Run on page 2 (0x4000..=0x5FFF) to verify direct absolute stays on page 2.
    let mut cpu = Cpu::new();
    cpu.pc = 0x4000;
    cpu.r1_bank0 = 0x04;
    cpu.r2_bank0 = 0x10;
    cpu.r3_bank0 = 0x20;

    // 1. LODA direct non-indexed (IC=00): LODA,r2 $0100 -> page 2 -> 0x4100
    bus.memory[0x4100] = 0x33;
    bus.load(0x4000, &[0x0E, 0x01, 0x00]);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.r2_bank0, 0x33);
    assert_eq!(cpu.cc(), 1);

    // 2. LODA auto-increment indexed (IC=01, bit 6..5 = 01 -> 0x20):
    //    opcode 0x0D (reg_field=1 -> R1 is index, target becomes R0!).
    //    R1 increments 0x04 -> 0x05 BEFORE indexing 0x4200 + 5 = 0x4205.
    bus.memory[0x4205] = 0x99;
    bus.load(0x4003, &[0x0D, 0x22, 0x00]);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.r1_bank0, 0x05);
    assert_eq!(cpu.r0, 0x99);
    assert_eq!(cpu.cc(), 2);

    // 3. STRA auto-decrement indexed (IC=10 -> 0x40):
    //    opcode 0xCD (reg_field=1 -> R1 decrements 0x05 -> 0x04, stores R0 to 0x4204, CC unchanged!).
    cpu.psl = psl::CC_EQ;
    bus.load(0x4006, &[0xCD, 0x42, 0x00]);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.r1_bank0, 0x04);
    assert_eq!(bus.memory[0x4204], 0x99);
    assert_eq!(cpu.cc(), 0); // STRA does not alter CC

    // 4. Post-indexed indirect + page wrap on indexing (IC=11 -> 0x60, I=1 -> 0x80 => 0xE0):
    //    opcode 0x0F (reg_field=3 -> R3=0x20 index-only, target=R0).
    //    Indirect pointer at current page 2 + 0x0300 = 0x4300 points to 0x7FF0 (page 3!).
    //    Adding R3=0x20 wraps within page 3: (0x7FF0 & 0x6000) | ((0x7FF0 + 0x20) & 0x1FFF) = 0x6010!
    bus.memory[0x4300] = 0x7F;
    bus.memory[0x4301] = 0xF0;
    bus.memory[0x6010] = 0x5A;
    bus.load(0x4009, &[0x0F, 0xE3, 0x00]);
    assert_eq!(cpu.step(&mut bus), 6); // 4 base + 2 indirect
    assert_eq!(cpu.r3_bank0, 0x20); // unmodified by IC=11
    assert_eq!(cpu.r0, 0x5A);
    assert_eq!(cpu.cc(), 1);
}

#[test]
fn add_sub_wc_borrow_ovf_idc_and_multibyte() {
    let mut bus = TestBus::new();
    let mut cpu = Cpu::new();

    // ADD without carry (WC=0): 0x7F + 0x01 = 0x80 -> CC=LT, OVF=1, IDC=1, C=0
    cpu.r0 = 0x7F;
    cpu.psl = psl::C; // C=1 must be ignored when WC=0
    bus.load(0x0000, &[0x84, 0x01]); // ADDI,r0 $01
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0x80);
    assert_eq!(cpu.psl, psl::CC_LT | psl::IDC | psl::OVF);

    // 16-bit addition with WC=1: 0x12FF + 0x0002 = 0x1301
    cpu.r1_bank0 = 0xFF; // low
    cpu.r2_bank0 = 0x12; // high
    cpu.psl = psl::WC; // C=0, WC=1
    bus.load(0x0002, &[0x85, 0x02, 0x86, 0x00]); // ADDI,r1 $02; ADDI,r2 $00
    cpu.step(&mut bus);
    assert_eq!(cpu.r1_bank0, 0x01);
    assert_ne!(cpu.psl & psl::C, 0);
    assert_ne!(cpu.psl & psl::IDC, 0);
    cpu.step(&mut bus);
    assert_eq!(cpu.r2_bank0, 0x13);
    assert_eq!(cpu.psl & psl::C, 0);

    // SUB without carry (WC=0): inverted borrow semantics (C=1 means NO borrow, C=0 means borrow).
    // 0x05 - 0x03 = 0x02 -> C=1, IDC=1, OVF=0, CC=GT
    cpu.r0 = 0x05;
    cpu.psl = 0; // WC=0, C=0 ignored
    bus.load(0x0006, &[0xA4, 0x03]); // SUBI,r0 $03
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0x02);
    assert_eq!(cpu.psl, psl::CC_GT | psl::IDC | psl::C);

    // 0x03 - 0x05 = 0xFE -> C=0 (borrow), IDC=0 (low borrow), OVF=0, CC=LT
    cpu.r0 = 0x03;
    bus.load(0x0008, &[0xA4, 0x05]);
    cpu.step(&mut bus);
    assert_eq!(cpu.r0, 0xFE);
    assert_eq!(cpu.psl, psl::CC_LT);

    // Signed overflow on SUB: 0x80 (-128) - 0x01 (+1) = 0x7F (+127) -> OVF=1, C=1, IDC=0, CC=GT
    cpu.r0 = 0x80;
    bus.load(0x000A, &[0xA4, 0x01]);
    cpu.step(&mut bus);
    assert_eq!(cpu.r0, 0x7F);
    assert_eq!(cpu.psl, psl::CC_GT | psl::OVF | psl::C);

    // 16-bit subtraction with WC=1: 0x0201 - 0x0105 = 0x00FC
    // Initialize C=1 (no borrow in) with WC=1.
    cpu.r1_bank0 = 0x01; // low
    cpu.r2_bank0 = 0x02; // high
    cpu.psl = psl::WC | psl::C;
    bus.load(0x000C, &[0xA5, 0x05, 0xA6, 0x01]); // SUBI,r1 $05; SUBI,r2 $01
    cpu.step(&mut bus);
    assert_eq!(cpu.r1_bank0, 0xFC);
    assert_eq!(cpu.psl & psl::C, 0); // borrow generated
    cpu.step(&mut bus);
    assert_eq!(cpu.r2_bank0, 0x00); // 0x02 - 0x01 - borrow(1) = 0x00
    assert_ne!(cpu.psl & psl::C, 0); // no final borrow
    assert_eq!(cpu.cc(), 0);
}

#[test]
fn logic_and_compare_signed_vs_unsigned() {
    let mut bus = TestBus::new();
    let mut cpu = Cpu::new();
    cpu.r0 = 0xAA;
    cpu.r1_bank0 = 0x55;
    cpu.psl = psl::C | psl::IDC | psl::OVF; // must be preserved by EOR/AND/IOR/COM

    // EORZ r1 -> 0xFF (LT), ANDI r0 $0F -> 0x0F (GT), IORI r0 $F0 -> 0xFF (LT), EORZ r0 -> 0x00 (EQ)
    bus.load(0x0000, &[0x21, 0x44, 0x0F, 0x64, 0xF0, 0x20]);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0xFF);
    assert_eq!(cpu.psl, psl::CC_LT | psl::C | psl::IDC | psl::OVF);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0x0F);
    assert_eq!(cpu.psl, psl::CC_GT | psl::C | psl::IDC | psl::OVF);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0xFF);
    assert_eq!(cpu.psl, psl::CC_LT | psl::C | psl::IDC | psl::OVF);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0x00);
    assert_eq!(cpu.psl, psl::CC_EQ | psl::C | psl::IDC | psl::OVF);

    // Compare: 0xFF vs 0x01
    // COM=0 (signed): -1 < +1 -> CC=LT (2)
    // COM=1 (unsigned): 255 > 1 -> CC=GT (1)
    cpu.r0 = 0xFF;
    cpu.r1_bank0 = 0x01;
    cpu.psl = psl::C; // COM=0
    bus.load(
        0x0006,
        &[
            0xE1, // COMZ r1 (signed)
            0x77,
            psl::COM, // PPSL COM
            0xE1,     // COMZ r1 (unsigned)
            0xE4,
            0xFF, // COMI,r0 $FF (equal)
        ],
    );
    cpu.step(&mut bus);
    assert_eq!(cpu.cc(), 2);
    assert_eq!(cpu.r0, 0xFF); // unchanged
    assert_ne!(cpu.psl & psl::C, 0); // unchanged

    cpu.step(&mut bus); // PPSL COM
    cpu.step(&mut bus); // COMZ r1 unsigned
    assert_eq!(cpu.cc(), 1);

    cpu.step(&mut bus); // COMI,r0 $FF
    assert_eq!(cpu.cc(), 0);
}

#[test]
fn rotates_with_and_without_carry() {
    let mut bus = TestBus::new();
    let mut cpu = Cpu::new();

    // WC=0: circular rotate; C, IDC, OVF preserved!
    cpu.r1_bank0 = 0x81;
    cpu.psl = psl::C | psl::IDC | psl::OVF; // WC=0
    bus.load(0x0000, &[0xD1, 0x51]); // RRL,r1; RRR,r1
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r1_bank0, 0x03);
    assert_eq!(cpu.psl, psl::CC_GT | psl::C | psl::IDC | psl::OVF);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r1_bank0, 0x81);
    assert_eq!(cpu.psl, psl::CC_LT | psl::C | psl::IDC | psl::OVF);

    // WC=1: 9-bit rotate through C; IDC = bit 5 of result; OVF = bit 7 polarity change.
    // RRL on 0x90 (1001_0000) with C=1 -> res=0x21 (0010_0001), new C=1, bit5=1 -> IDC=1, bit7 1->0 -> OVF=1
    cpu.r2_bank0 = 0x90;
    cpu.psl = psl::WC | psl::C;
    bus.load(0x0002, &[0xD2, 0x52]); // RRL,r2; RRR,r2
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r2_bank0, 0x21);
    assert_eq!(cpu.psl, psl::CC_GT | psl::IDC | psl::WC | psl::OVF | psl::C);

    // RRR on 0x21 (0010_0001) with C=1 -> res=0x90 (1001_0000), new C=1, bit5=0 -> IDC=0, bit7 0->1 -> OVF=1
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r2_bank0, 0x90);
    assert_eq!(cpu.psl, psl::CC_LT | psl::WC | psl::OVF | psl::C);
}

#[test]
fn dar_bcd_addition_and_subtraction_exhaustive() {
    let mut bus = TestBus::new();

    // Exhaustive 2-digit packed BCD addition (00..=99 + 00..=99):
    // Standard 2650 BCD addition sequence: ADDI,r0 $66; ADDZ r1; DAR,r0.
    bus.load(0x0000, &[0x84, 0x66, 0x81, 0x94]);
    for a in 0u8..100 {
        let a_bcd = ((a / 10) << 4) | (a % 10);
        for b in 0u8..100 {
            let b_bcd = ((b / 10) << 4) | (b % 10);
            bus.last_at = None;
            let mut cpu = Cpu::new();
            cpu.r0 = a_bcd;
            cpu.r1_bank0 = b_bcd;
            assert_eq!(cpu.step(&mut bus), 2); // ADDI $66
            assert_eq!(cpu.step(&mut bus), 2); // ADDZ r1
            let pre_c = cpu.psl & psl::C;
            let pre_idc = cpu.psl & psl::IDC;
            let pre_ovf = cpu.psl & psl::OVF;
            assert_eq!(cpu.step(&mut bus), 3); // DAR,r0
            let total = a + b;
            let expected = (((total % 100) / 10) << 4) | (total % 10);
            assert_eq!(cpu.r0, expected, "BCD add {a:02} + {b:02}");
            assert_eq!(cpu.psl & psl::C, pre_c, "DAR must preserve C");
            assert_eq!(cpu.psl & psl::IDC, pre_idc, "DAR must preserve IDC");
            assert_eq!(cpu.psl & psl::OVF, pre_ovf, "DAR must preserve OVF");
            assert_eq!((cpu.psl & psl::C) != 0, total >= 100);
        }
    }

    // Exhaustive 2-digit packed BCD subtraction (00..=99 - 00..=99):
    // Standard 2650 BCD subtraction sequence: SUBZ r1; DAR,r0.
    bus.load(0x0100, &[0xA1, 0x94]);
    for a in 0u8..100 {
        let a_bcd = ((a / 10) << 4) | (a % 10);
        for b in 0u8..100 {
            let b_bcd = ((b / 10) << 4) | (b % 10);
            bus.last_at = None;
            let mut cpu = Cpu::new();
            cpu.pc = 0x0100;
            cpu.r0 = a_bcd;
            cpu.r1_bank0 = b_bcd;
            cpu.step(&mut bus); // SUBZ r1
            cpu.step(&mut bus); // DAR,r0
            let diff = (i16::from(a) - i16::from(b)).rem_euclid(100) as u8;
            let expected = ((diff / 10) << 4) | (diff % 10);
            assert_eq!(cpu.r0, expected, "BCD sub {a:02} - {b:02}");
            assert_eq!((cpu.psl & psl::C) != 0, a >= b);
        }
    }
}

#[test]
fn status_word_sense_flag_and_mask_tests() {
    let mut bus = TestBus::new();
    let mut cpu = Cpu::new();
    bus.sense = true;

    // SPSU reads Sense=1 | II=1 (0xA0), sets CC=LT (2)
    // PPSU F -> sets Flag pin true
    // CPSU II | F -> clears II and F, sets Flag pin false
    // LPSU (with R0=0xFF) -> masks to WRITABLE_MASK (0x67), sets Flag pin true
    // TPSU 0xC0 (S | F) -> both 1 -> CC=EQ (0)
    // TPSL 0xFF -> not all 1 -> CC=LT (2)
    // TMI,r1 0x0A -> all set -> CC=EQ (0)
    bus.load(
        0x0000,
        &[
            0x12, // SPSU
            0x76,
            psu::F, // PPSU F
            0x74,
            psu::F | psu::II, // CPSU F|II
            0x04,
            0xFF, // LODI,r0 $FF
            0x92, // LPSU
            0xB4,
            psu::S | psu::F, // TPSU S|F
            0xB5,
            0xFF, // TPSL $FF
            0x05,
            0x2B, // LODI,r1 $2B
            0xF5,
            0x0A, // TMI,r1 $0A
            0xF5,
            0x0E, // TMI,r1 $0E (bit 2 is 0 -> CC=LT)
        ],
    );

    assert_eq!(cpu.step(&mut bus), 2); // SPSU
    assert_eq!(cpu.r0, psu::S | psu::II);
    assert_eq!(cpu.cc(), 2);

    assert_eq!(cpu.step(&mut bus), 3); // PPSU F
    assert_eq!(cpu.psu, psu::F | psu::II);

    assert_eq!(cpu.step(&mut bus), 3); // CPSU F|II
    assert_eq!(cpu.psu, 0);

    cpu.step(&mut bus); // LODI,r0 $FF
    assert_eq!(cpu.step(&mut bus), 2); // LPSU
    assert_eq!(cpu.psu, psu::WRITABLE_MASK);
    assert_eq!(cpu.psu & (psu::S | psu::UNUSED_MASK), 0);

    assert_eq!(cpu.step(&mut bus), 3); // TPSU S|F
    assert_eq!(cpu.cc(), 0);

    assert_eq!(cpu.step(&mut bus), 3); // TPSL $FF
    assert_eq!(cpu.cc(), 2);

    cpu.step(&mut bus); // LODI,r1 $2B
    assert_eq!(cpu.step(&mut bus), 3); // TMI,r1 $0A
    assert_eq!(cpu.cc(), 0);
    assert_eq!(cpu.step(&mut bus), 3); // TMI,r1 $0E
    assert_eq!(cpu.cc(), 2);

    assert_eq!(bus.flag_log.iter().map(|&(f, _)| f).collect::<Vec<_>>(), vec![true, false, true]);

    // SPSL stores old PSL into R0 and updates CC from that byte.
    cpu.psl = psl::CC_LT | psl::C; // 0x81 (negative -> CC remains LT)
    bus.load(0x0100, &[0x13, 0x93]); // SPSL; LPSL
    cpu.pc = 0x0100;
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0x81);
    assert_eq!(cpu.cc(), 2);

    // SPSL when PSL is 0x01 (positive): R0 gets 0x01, PSL.CC becomes GT (0x41).
    cpu.psl = psl::C;
    cpu.pc = 0x0100;
    cpu.step(&mut bus);
    assert_eq!(cpu.r0, 0x01);
    assert_eq!(cpu.psl, psl::CC_GT | psl::C);
}

#[test]
fn branches_subroutines_ras_wrap_and_indexed_branches() {
    let mut bus = TestBus::new();
    let mut cpu = Cpu::new();

    // Untaken indirect branch must NOT read indirect pointer and costs 3 cycles.
    cpu.psl = psl::CC_EQ;
    bus.load(0x0000, &[0x19, 0x80 | 0x10]); // BCTR,gt *+16 (untaken)
    bus.reads.clear();
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x0002);
    assert_eq!(bus.reads.len(), 2); // only opcode + disp

    // BCFR,gt (condition false -> taken!) jumps to 0x0010
    bus.load(0x0002, &[0x99, 0x0C]); // PC after=0x0004, +0x0C = 0x0010
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x0010);

    // BCTA,un to page 2 (0x4500)
    bus.load(0x0010, &[0x1F, 0x45, 0x00]);
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x4500);

    // BIRR / BDRR loop without modifying CC.
    cpu.r1_bank0 = 0xFE;
    cpu.psl = psl::CC_EQ;
    // 0x4500: BIRR,r1 -2 (0x7E) -> loops while r1 becomes 0xFF, exits when r1 becomes 0x00.
    bus.load(0x4500, &[0xD9, 0x7E]);
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!((cpu.r1_bank0, cpu.pc, cpu.cc()), (0xFF, 0x4500, 0));
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!((cpu.r1_bank0, cpu.pc, cpu.cc()), (0x00, 0x4502, 0));

    // BDRR,r2 -2: r2 starts at 2 -> 1 (branch), 0 (fall through).
    cpu.r2_bank0 = 2;
    bus.load(0x4502, &[0xFA, 0x7E]);
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!((cpu.r2_bank0, cpu.pc), (1, 0x4502));
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!((cpu.r2_bank0, cpu.pc), (0, 0x4504));

    // ZBRR negative offset (-2 -> 0x1FFE) and ZBSR indirect to page 3 (0x6123).
    bus.load(0x4504, &[0x9B, 0x7E]); // ZBRR -2 -> 0x1FFE
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x1FFE);

    bus.memory[0x0010] = 0x61;
    bus.memory[0x0011] = 0x23;
    bus.load(0x1FFE, &[0xBB, 0x90]); // ZBSR *$10 (indirect! PC after = 0x0000!)
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.pc, 0x6123);
    assert_eq!(cpu.sp(), 1);
    assert_eq!(cpu.ras[0], 0x0000);

    // BXA / BSXA using R3 with 13-bit page wrap on target page.
    cpu.r3_bank0 = 0x20;
    bus.load(0x6123, &[0xBF, 0x3F, 0xF0]); // BSXA $3FF0 -> (0x3FF0 + 0x20) in page 1 = 0x2010
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x2010);
    assert_eq!(cpu.sp(), 2);
    assert_eq!(cpu.ras[1], 0x6126);

    // BXA indirect + R3
    bus.memory[0x0020] = 0x40;
    bus.memory[0x0021] = 0x10;
    bus.load(0x2010, &[0x9F, 0x80, 0x20]); // BXA *$0020 -> 0x4010 + 0x20 = 0x4030
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.pc, 0x4030);

    // 8-level RAS push/pop & wraparound test.
    bus.last_at = None;
    let mut cpu2 = Cpu::new();
    for i in 0..9u16 {
        let addr = 0x0100 + i * 4;
        let next = 0x0100 + (i + 1) * 4;
        bus.load(addr, &[0x3F, (next >> 8) as u8, next as u8]); // BSTA,un next
    }
    cpu2.pc = 0x0100;
    for i in 0..9u8 {
        assert_eq!(cpu2.step(&mut bus), 3);
        assert_eq!(cpu2.sp(), (i + 1) & 7);
    }
    // 9th push overwrote slot 0 with 0x0123 and wrapped SP to 1.
    assert_eq!(cpu2.sp(), 1);
    assert_eq!(cpu2.ras[0], 0x0123);
    // RETC,un pops slot 0 -> SP=0, PC=0x0123; another RETC,un wraps SP to 7 -> pops slot 7 (0x011F).
    bus.load(0x0124, &[0x17]);
    bus.load(0x0123, &[0x17]);
    assert_eq!(cpu2.step(&mut bus), 3);
    assert_eq!((cpu2.sp(), cpu2.pc), (0, 0x0123));
    assert_eq!(cpu2.step(&mut bus), 3);
    assert_eq!((cpu2.sp(), cpu2.pc), (7, 0x011F));
}

#[test]
fn io_instructions_data_ctrl_and_ext() {
    let mut bus = TestBus::new();
    bus.data_in = 0x84;
    bus.ctrl_in = 0x00;
    bus.ext_in[0x5A] = 0x37;

    bus.load(
        0x0000,
        &[
            0x71, // REDD,r1 -> 0x84 (CC=LT)
            0xF1, // WRTD,r1 -> writes 0x84 (CC unchanged)
            0x32, // REDC,r2 -> 0x00 (CC=EQ)
            0xB2, // WRTC,r2 -> writes 0x00 (CC unchanged)
            0x57, 0x5A, // REDE,r3 $5A -> 0x37 (CC=GT)
            0xD7, 0xA5, // WRTE,r3 $A5 -> writes (0xA5, 0x37) (CC unchanged)
        ],
    );

    let mut cpu = Cpu::new();
    assert_eq!(cpu.step(&mut bus), 2); // REDD
    assert_eq!((cpu.r1_bank0, cpu.cc()), (0x84, 2));
    assert_eq!(cpu.step(&mut bus), 2); // WRTD
    assert_eq!(bus.data_out, vec![(0x84, 3)]);
    assert_eq!(cpu.cc(), 2);

    assert_eq!(cpu.step(&mut bus), 2); // REDC
    assert_eq!((cpu.r2_bank0, cpu.cc()), (0x00, 0));
    assert_eq!(cpu.step(&mut bus), 2); // WRTC
    assert_eq!(bus.ctrl_out, vec![(0x00, 7)]);
    assert_eq!(cpu.cc(), 0);

    assert_eq!(cpu.step(&mut bus), 3); // REDE
    assert_eq!((cpu.r3_bank0, cpu.cc()), (0x37, 1));
    assert_eq!(cpu.step(&mut bus), 3); // WRTE
    assert_eq!(bus.ext_out, vec![(0xA5, 0x37, 13)]);
    assert_eq!(cpu.cc(), 1);
}

#[test]
fn halt_vectored_interrupts_and_rete() {
    let mut bus = TestBus::new();
    // 0x0000: CPSU II (enable interrupts); HALT; LODI,r0 $77
    bus.load(0x0000, &[0x74, psu::II, 0x40, 0x04, 0x77]);
    // Direct interrupt vector 0x03 -> ISR at 0x0003? Let's use vector 0x20 -> 0x0020.
    // 0x0020: LODI,r1 $AA; RETE,gt (false since CC=LT -> must NOT return or clear II!); RETE,un
    bus.load(0x0020, &[0x05, 0xAA, 0x35, 0x37]);

    let mut cpu = Cpu::new();
    assert_eq!(cpu.step(&mut bus), 3); // CPSU II
    assert_eq!(cpu.psu & psu::II, 0);
    assert_eq!(cpu.step(&mut bus), 2); // HALT
    assert!(cpu.halted);
    assert_eq!(cpu.pc, 0x0003);

    // While halted with no interrupt, advances 1 cycle per step.
    assert_eq!(cpu.step(&mut bus), 1);
    assert!(cpu.halted);
    assert_eq!(cpu.cycles(), 6);

    // Trigger direct interrupt with vector 0x20.
    bus.int_line = true;
    bus.int_vector = 0x20;
    assert_eq!(cpu.step(&mut bus), 3); // direct vectored interrupt
    assert!(!cpu.halted);
    assert_ne!(cpu.psu & psu::II, 0);
    assert_eq!(cpu.sp(), 1);
    assert_eq!(cpu.ras[0], 0x0003);
    assert_eq!(cpu.pc, 0x0020);
    assert_eq!(bus.int_acks, vec![6]);

    // Inside ISR: LODI,r1 $AA (CC=LT)
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r1_bank0, 0xAA);
    assert_eq!(cpu.cc(), 2);

    // RETE,gt (false!): must NOT return and must NOT clear II.
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x0023);
    assert_ne!(cpu.psu & psu::II, 0);
    assert_eq!(cpu.sp(), 1);

    // RETE,un: returns to 0x0003 and clears II!
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x0003);
    assert_eq!(cpu.psu & psu::II, 0);
    assert_eq!(cpu.sp(), 0);

    // Back in main code: LODI,r0 $77.
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.r0, 0x77);

    // Indirect interrupt vector (bit 7 set: 0x80 | 0x7E = 0xFE -> reads pointer at 0x1FFE..0x1FFF -> page 2!).
    bus.memory[0x1FFE] = 0x43;
    bus.memory[0x1FFF] = 0x21;
    bus.int_line = true;
    bus.int_vector = 0xFE;
    assert_eq!(cpu.step(&mut bus), 5); // 3 base + 2 indirect
    assert_eq!(cpu.pc, 0x4321);
    assert_eq!(cpu.ras[0], 0x0005);
    assert_ne!(cpu.psu & psu::II, 0);

    // Interrupt while II=1 must be ignored.
    bus.int_line = true;
    bus.memory[0x4321] = 0xC0; // NOP
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.pc, 0x4322);
}

#[test]
fn run_matches_step_with_halt_skip_and_interrupts() {
    let mut bus_run = TestBus::new();
    // 0x0000: CPSU II; HALT; LODI,r0 $42; WRTD,r0; HALT
    bus_run.load(0x0000, &[0x74, psu::II, 0x40, 0x04, 0x42, 0xF0, 0x40]);
    // ISR at 0x0030: LODI,r2 $99; RETE,un
    bus_run.load(0x0030, &[0x06, 0x99, 0x37]);
    bus_run.int_at = Some(50);
    bus_run.int_vector = 0x30;

    let mut bus_step = bus_run.clone();
    let mut cpu_run = Cpu::new();
    let mut cpu_step = Cpu::new();

    cpu_run.run(&mut bus_run, 120);
    while cpu_step.cycles() < 120 {
        cpu_step.step(&mut bus_step);
    }

    assert_eq!(cpu_run, cpu_step);
    assert_eq!(bus_run, bus_step);
    assert_eq!(cpu_run.r0, 0x42);
    assert_eq!(cpu_run.r2_bank0, 0x99);
    assert!(cpu_run.halted);
    assert_eq!(cpu_run.cycles(), 120);
}

#[test]
fn remaining_relative_absolute_alu_and_subroutine_variants() {
    let mut bus = TestBus::new();
    let mut cpu = Cpu::new();

    // Verify EORR/EORA, ANDR/ANDA, IORR/IORA, ADDR/ADDA, SUBR/SUBA, COMR/COMA and auto-inc on R0.
    bus.memory[0x0020] = 0x0F;
    bus.memory[0x0030] = 0xF0;
    bus.memory[0x0041] = 0x55; // base 0x0040 + auto-inc R0 (0 -> 1)
    bus.memory[0x0050] = 0x10;
    bus.memory[0x0060] = 0x05;

    cpu.r0 = 0x00;
    cpu.r1_bank0 = 0xAA;
    bus.load(
        0x0000,
        &[
            0x29, 0x1E, // EORR,r1 +$1E -> mem[$0020]=$0F => r1 = $A5
            0x4D, 0x00, 0x30, // ANDA,r1 $0030 ($F0) => r1 = $A0
            0x69, 0x19, // IORR,r1 +$19 -> mem[$0020]=$0F => r1 = $AF
            0x0C, 0x20,
            0x40, // LODA,r0 $0040,r0+ (IC=01, r0: 0->1, loads mem[$0041]=$55 into r0)
            0x8C, 0x00, 0x50, // ADDA,r0 $0050 ($10) => r0 = $65
            0xAC, 0x00, 0x60, // SUBA,r0 $0060 ($05) => r0 = $60
            0xEC, 0x00, 0x60, // COMA,r0 $0060 ($05) => $60 > $05 -> CC=GT (1)
        ],
    );
    assert_eq!(cpu.step(&mut bus), 3); // EORR
    assert_eq!(cpu.r1_bank0, 0xA5);
    assert_eq!(cpu.step(&mut bus), 4); // ANDA
    assert_eq!(cpu.r1_bank0, 0xA0);
    assert_eq!(cpu.step(&mut bus), 3); // IORR
    assert_eq!(cpu.r1_bank0, 0xAF);
    assert_eq!(cpu.step(&mut bus), 4); // LODA auto-inc r0
    assert_eq!(cpu.r0, 0x55);
    assert_eq!(cpu.step(&mut bus), 4); // ADDA
    assert_eq!(cpu.r0, 0x65);
    assert_eq!(cpu.step(&mut bus), 4); // SUBA
    assert_eq!(cpu.r0, 0x60);
    assert_eq!(cpu.step(&mut bus), 4); // COMA
    assert_eq!(cpu.cc(), 1);

    // Verify BIRA, BDRA, BRNR, BRNA, BSTR, BSFR, BSFA, BSNR, BSNA, RETC false, and bank-1 BXA.
    cpu.pc = 0x0200;
    cpu.r1_bank0 = 0xFE;
    cpu.r2_bank0 = 0x01;
    cpu.psl = psl::CC_EQ;
    bus.load(
        0x0200,
        &[
            0xDD, 0x02, 0x06, // BIRA,r1 $0206 (r1: FE->FF !=0 -> taken!)
            0xC0, 0xC0, 0xC0, // skipped
            0xFE, 0x02, 0x20, // BDRA,r2 $0220 (r2: 1->0 ==0 -> not taken!)
            0x59, 0x02, // BRNR,r1 +2 (r1=FF !=0 -> jumps to 0x020D)
            0xC0, 0xC0, // skipped
            0x38, 0x04, // BSTR,eq +4 (CC=EQ -> calls 0x0213, pushes 0x020F)
            0xB9, 0x06, // BSFR,gt +6 (CC=EQ != GT -> calls 0x0217, pushes 0x0211)
            0x40, // HALT at 0x0211
            0xC0, // 0x0212
            0x15, // 0x0213: RETC,gt (false -> does not pop)
            0x17, // 0x0214: RETC,un (pops 0x020F)
            0xC0, 0xC0, // 0x0215..0x0216
            0x7D, 0x02,
            0x20, // 0x0217: BSNA,r1 $0220 (r1=FF !=0 -> calls 0x0220, pushes 0x021A)
            0x17, // 0x021A: RETC,un (pops 0x0211)
        ],
    );
    bus.load(0x0220, &[0x17]); // RETC,un (pops 0x021A)

    cpu.step(&mut bus); // BIRA taken -> 0x0206
    assert_eq!((cpu.r1_bank0, cpu.pc), (0xFF, 0x0206));
    cpu.step(&mut bus); // BDRA not taken -> 0x0209
    assert_eq!((cpu.r2_bank0, cpu.pc), (0x00, 0x0209));
    cpu.step(&mut bus); // BRNR taken -> 0x020D
    assert_eq!(cpu.pc, 0x020D);
    cpu.step(&mut bus); // BSTR taken -> 0x0213
    assert_eq!((cpu.pc, cpu.sp()), (0x0213, 1));
    cpu.step(&mut bus); // RETC,gt false -> 0x0214, SP still 1
    assert_eq!((cpu.pc, cpu.sp()), (0x0214, 1));
    cpu.step(&mut bus); // RETC,un -> 0x020F, SP=0
    assert_eq!((cpu.pc, cpu.sp()), (0x020F, 0));
    cpu.step(&mut bus); // BSFR,gt taken -> 0x0217, SP=1
    assert_eq!((cpu.pc, cpu.sp()), (0x0217, 1));
    cpu.step(&mut bus); // BSNA,r1 taken -> 0x0220, SP=2
    assert_eq!((cpu.pc, cpu.sp()), (0x0220, 2));
    cpu.step(&mut bus); // RETC,un -> 0x021A, SP=1
    assert_eq!((cpu.pc, cpu.sp()), (0x021A, 1));
    cpu.step(&mut bus); // RETC,un -> 0x0211, SP=0
    assert_eq!((cpu.pc, cpu.sp()), (0x0211, 0));

    // BXA uses bank 1's R3' when PSL.RS == 1.
    cpu.r3_bank0 = 0x01;
    cpu.r3_bank1 = 0x10;
    cpu.psl = psl::RS;
    cpu.pc = 0x0300;
    bus.load(0x0300, &[0x9F, 0x20, 0x00]); // BXA $2000 + R3'($10) = $2010
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x2010);
}

#[test]
fn unassigned_opcodes_behave_as_two_cycle_nop_and_all_256_opcodes_are_monotonic() {
    for &op in &[0x10u8, 0x11, 0x90, 0x91, 0xB6, 0xB7, 0xC4, 0xC5, 0xC6, 0xC7] {
        let mut bus = TestBus::new();
        bus.memory[0x0100] = op;
        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.r0 = 0x55;
        cpu.psl = psl::CC_LT | psl::C;
        assert_eq!(cpu.step(&mut bus), 2);
        assert_eq!(cpu.pc, 0x0101);
        assert_eq!(cpu.r0, 0x55);
        assert_eq!(cpu.psl, psl::CC_LT | psl::C);
    }

    // Smoke-test all 256 opcodes (both direct and indirect operand bytes) for monotonic timestamps
    // and valid 15-bit PC / PSU invariants.
    for op in 0..=255u8 {
        for operand in [0x04u8, 0x84u8, 0xE4u8] {
            let mut bus = TestBus::new();
            bus.memory[0x0010] = op;
            bus.memory[0x0011] = operand;
            bus.memory[0x0012] = 0x20;
            let mut cpu = Cpu::new();
            cpu.pc = 0x0010;
            cpu.r0 = 0x12;
            cpu.r1_bank0 = 0x34;
            cpu.r2_bank0 = 0x56;
            cpu.r3_bank0 = 0x78;
            let cycles = cpu.step(&mut bus);
            assert!((2..=6).contains(&cycles), "op={op:#04x} cycles={cycles}");
            assert!(cpu.pc <= 0x7FFF);
            assert_eq!(cpu.psu & !psu::WRITABLE_MASK, 0);
            assert!(cpu.ras.iter().all(|&a| a <= 0x7FFF));
        }
    }
}
