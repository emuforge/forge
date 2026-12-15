//! Comprehensive unit and integration tests for `forge-mcs51`.

use forge_mcs51::{Bus, CLOCKS_PER_CYCLE, Cpu, Model, ie, ip, psw, scon, sfr, t2con, tcon, tmod};

#[derive(Clone)]
struct Machine {
    code: Vec<u8>,
    xdata: Vec<u8>,
    port_in: [u8; 4],
    port_writes: Vec<(u8, u8, u64)>,
    serial_tx_log: Vec<u8>,
    int0_low: bool,
    int1_low: bool,
    t0_high: bool,
    t1_high: bool,
    t2_high: bool,
    t2ex_high: bool,
}

impl Machine {
    fn new() -> Self {
        Self {
            code: vec![0; 0x10000],
            xdata: vec![0; 0x10000],
            port_in: [0xFF; 4],
            port_writes: Vec::new(),
            serial_tx_log: Vec::new(),
            int0_low: false,
            int1_low: false,
            t0_high: true,
            t1_high: true,
            t2_high: true,
            t2ex_high: true,
        }
    }

    fn load(&mut self, addr: u16, bytes: &[u8]) {
        let start = usize::from(addr);
        self.code[start..start + bytes.len()].copy_from_slice(bytes);
    }
}

impl Bus for Machine {
    fn program(&mut self, address: u16, _at: u64) -> u8 {
        self.code[usize::from(address)]
    }

    fn read_external(&mut self, address: u16, _at: u64) -> u8 {
        self.xdata[usize::from(address)]
    }

    fn write_external(&mut self, address: u16, value: u8, _at: u64) {
        self.xdata[usize::from(address)] = value;
    }

    fn read_port(&mut self, port: u8, latch: u8, _at: u64) -> u8 {
        latch & self.port_in[usize::from(port)]
    }

    fn write_port(&mut self, port: u8, value: u8, at: u64) {
        self.port_writes.push((port, value, at));
    }

    fn int0(&mut self, _at: u64) -> bool {
        self.int0_low
    }

    fn int1(&mut self, _at: u64) -> bool {
        self.int1_low
    }

    fn t0(&mut self, _at: u64) -> bool {
        self.t0_high
    }

    fn t1(&mut self, _at: u64) -> bool {
        self.t1_high
    }

    fn t2(&mut self, _at: u64) -> bool {
        self.t2_high
    }

    fn t2ex(&mut self, _at: u64) -> bool {
        self.t2ex_high
    }

    fn serial_tx(&mut self, value: u8, _at: u64) {
        self.serial_tx_log.push(value);
    }
}

/// Datasheet machine-cycle count for every single MCS-51 opcode `0x00..=0xFF`.
#[rustfmt::skip]
const EXPECTED_CYCLES: [u32; 256] = [
    // x0 x1 x2 x3 x4 x5 x6 x7 x8 x9 xA xB xC xD xE xF
    1, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 0x
    2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 1x
    2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 2x
    2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 3x
    2, 2, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 4x
    2, 2, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 5x
    2, 2, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 6x
    2, 2, 2, 2, 1, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 7x
    2, 2, 2, 2, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, // 8x
    2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // 9x
    2, 2, 1, 2, 4, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, // Ax
    2, 2, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, // Bx
    2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // Cx
    2, 2, 1, 1, 1, 2, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, // Dx
    2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // Ex
    2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, // Fx
];

#[test]
fn all_256_opcodes_match_datasheet_machine_cycles() {
    for op in 0u16..=255 {
        let mut m = Machine::new();
        m.load(0x0100, &[op as u8, 0x30, 0x05]);
        let mut cpu = Cpu::new(Model::I8051);
        cpu.pc = 0x0100;
        cpu.ram[0x08] = 0x00;
        cpu.ram[0x09] = 0x02;
        cpu.sp = 0x09;
        let got = cpu.step(&mut m);
        assert_eq!(got, EXPECTED_CYCLES[usize::from(op)], "opcode 0x{op:02X}");
        assert_eq!(cpu.cycles(), u64::from(got));
        assert_eq!(cpu.osc_clocks(), u64::from(got) * CLOCKS_PER_CYCLE);
    }
}

#[test]
fn alu_add_addc_subb_flags_and_parity() {
    let mut m = Machine::new();
    // ADD A, #0x0F -> 0x0F (AC=0, CY=0, OV=0, P=0 because 4 bits set)
    // ADD A, #0x01 -> 0x10 (AC=1, CY=0, OV=0, P=1 because 1 bit set)
    // ADD A, #0x70 -> 0x80 (AC=0, CY=0, OV=1 signed +16 + +112 = +128)
    // ADDC A, #0x80 -> 0x00 (CY=1, OV=1 signed -128 + -128 = -256)
    // ADDC A, #0x00 -> 0x01 (adds CY=1; CY=0, AC=0, OV=0, P=1)
    // SUBB A, #0x02 -> 0xFF (borrow: CY=1, AC=1, OV=0, P=0)
    // SUBB A, #0x7F -> 0x7F (0xFF - 0x7F - 1 = 0x7F; signed -1 - 127 - 1 = -129 -> OV=1)
    m.load(
        0,
        &[
            0x24, 0x0F, // ADD A, #0x0F
            0x24, 0x01, // ADD A, #0x01
            0x24, 0x70, // ADD A, #0x70
            0x34, 0x80, // ADDC A, #0x80
            0x34, 0x00, // ADDC A, #0x00
            0x94, 0x02, // SUBB A, #0x02
            0x94, 0x7F, // SUBB A, #0x7F
        ],
    );

    let mut cpu = Cpu::new(Model::I8051);
    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x0F);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), 0);

    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x10);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), psw::AC | psw::P);

    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x80);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), psw::OV | psw::P);

    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x00);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), psw::CY | psw::OV);

    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x01);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), psw::P);

    cpu.step(&mut m);
    assert_eq!(cpu.a, 0xFF);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), psw::CY | psw::AC);

    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x7F);
    assert_eq!(cpu.psw & (psw::CY | psw::AC | psw::OV | psw::P), psw::AC | psw::OV | psw::P);
}

#[test]
fn da_a_exhaustive_bcd_additions_and_carry_retention() {
    let mut m = Machine::new();
    // ADDC A, R0; DA A
    m.load(0, &[0x38, 0xD4]);

    for x in 0u8..100 {
        let bcd_x = ((x / 10) << 4) | (x % 10);
        for y in 0u8..100 {
            let bcd_y = ((y / 10) << 4) | (y % 10);
            for carry_in in [false, true] {
                let mut cpu = Cpu::new(Model::I8051);
                cpu.set_a(bcd_x);
                cpu.set_reg(0, bcd_y);
                if carry_in {
                    cpu.psw |= psw::CY;
                }
                cpu.step(&mut m); // ADDC A, R0
                cpu.step(&mut m); // DA A

                let sum = u16::from(x) + u16::from(y) + u16::from(carry_in);
                let expected_bcd = ((((sum % 100) / 10) as u8) << 4) | ((sum % 10) as u8);
                let expected_cy = sum >= 100;
                assert_eq!(cpu.a, expected_bcd, "{x} + {y} + {}", u8::from(carry_in));
                assert_eq!(
                    (cpu.psw & psw::CY) != 0,
                    expected_cy,
                    "CY mismatch for {x} + {y} + {}",
                    u8::from(carry_in)
                );
            }
        }
    }

    // Verify DA A never clears CY when CY was already set (e.g. A=0x05, CY=1 -> A=0x65, CY=1).
    let mut m2 = Machine::new();
    m2.load(0, &[0xD4]);
    let mut cpu = Cpu::new(Model::I8051);
    cpu.set_a(0x05);
    cpu.psw |= psw::CY;
    cpu.step(&mut m2);
    assert_eq!(cpu.a, 0x65);
    assert_ne!(cpu.psw & psw::CY, 0);
}

#[test]
fn mul_ab_and_div_ab() {
    let mut m = Machine::new();
    // MUL AB (0xA4); DIV AB (0x84); DIV AB with B=0
    m.load(0, &[0xA4, 0x84, 0x84]);

    let mut cpu = Cpu::new(Model::I8051);
    cpu.set_a(0x25);
    cpu.b = 0x10;
    cpu.psw |= psw::CY;
    assert_eq!(cpu.step(&mut m), 4);
    // 0x25 * 0x10 = 0x0250 -> A = 0x50, B = 0x02, OV = 1, CY = 0
    assert_eq!((cpu.a, cpu.b), (0x50, 0x02));
    assert_eq!(cpu.psw & (psw::CY | psw::OV), psw::OV);

    // 0x50 / 0x02 = 0x28 rem 0x00, OV = 0, CY = 0
    assert_eq!(cpu.step(&mut m), 4);
    assert_eq!((cpu.a, cpu.b), (0x28, 0x00));
    assert_eq!(cpu.psw & (psw::CY | psw::OV), 0);

    // Divide by zero -> OV = 1, CY = 0
    assert_eq!(cpu.step(&mut m), 4);
    assert_eq!(cpu.psw & (psw::CY | psw::OV), psw::OV);
}

#[test]
fn register_banks_and_direct_vs_indirect_ram_8051_vs_8052() {
    let mut m = Machine::new();
    // Switch to bank 2 (PSW = 0x10), MOV R0, #0x90, MOV @R0, #0xAB, MOV A, @R0,
    // MOV direct 0x90 (P1), #0x55, MOV R1, @R0 (via MOV A, @R0; MOV R1, A)
    m.load(
        0,
        &[
            0x75,
            sfr::PSW,
            0x10, // MOV PSW, #0x10 (bank 2: 0x10..0x17)
            0x78,
            0x90, // MOV R0, #0x90
            0x76,
            0xAB, // MOV @R0, #0xAB (indirect write to 0x90)
            0x75,
            sfr::P1,
            0x55, // MOV P1, #0x55 (direct write to SFR 0x90)
            0xE6, // MOV A, @R0 (indirect read of 0x90)
            0xE5,
            sfr::P1, // MOV A, P1 (direct read of SFR 0x90)
        ],
    );

    // On 8051: indirect 0x90 is unimplemented (reads 0xFF, does not touch P1).
    let mut cpu51 = Cpu::new(Model::I8051);
    for _ in 0..5 {
        cpu51.step(&mut m);
    }
    assert_eq!(cpu51.ram[0x10], 0x90); // Bank 2 R0 lives at IRAM 0x10
    assert_eq!(cpu51.ports[1], 0x55);
    assert_eq!(cpu51.a, 0xFF);
    cpu51.step(&mut m);
    assert_eq!(cpu51.a, 0x55);

    // On 8052: indirect 0x90 accesses upper internal RAM, distinct from SFR P1 at 0x90!
    let mut cpu52 = Cpu::new(Model::I8052);
    for _ in 0..5 {
        cpu52.step(&mut m);
    }
    assert_eq!(cpu52.ram[0x90], 0xAB);
    assert_eq!(cpu52.ports[1], 0x55);
    assert_eq!(cpu52.a, 0xAB);
    cpu52.step(&mut m);
    assert_eq!(cpu52.a, 0x55);
}

#[test]
fn mov_direct_direct_order_xch_xchd_movc_movx() {
    let mut m = Machine::new();
    m.code[0x0305] = 0x77; // Table entry for MOVC @A+DPTR
    m.xdata[0x1234] = 0x88;
    m.xdata[0x3344] = 0x99;

    m.load(
        0,
        &[
            0x75,
            0x30,
            0x42, // MOV 0x30, #0x42
            0x85,
            0x30,
            0x31, // MOV 0x31, 0x30 (src=0x30, dst=0x31!)
            0x74,
            0xAB, // MOV A, #0xAB
            0x78,
            0x31, // MOV R0, #0x31
            0xD6, // XCHD A, @R0 -> A=0xA2, [0x31]=0x4B
            0xC5,
            0x31, // XCH A, 0x31 -> A=0x4B, [0x31]=0xA2
            0x90,
            0x03,
            0x00, // MOV DPTR, #0x0300
            0x74,
            0x05, // MOV A, #0x05
            0x93, // MOVC A, @A+DPTR -> A=0x77
            0x90,
            0x12,
            0x34, // MOV DPTR, #0x1234
            0xE0, // MOVX A, @DPTR -> A=0x88
            0xA3, // INC DPTR -> DPTR=0x1235
            0xF0, // MOVX @DPTR, A -> xdata[0x1235]=0x88
            0x75,
            sfr::P2,
            0x33, // MOV P2, #0x33
            0x79,
            0x44, // MOV R1, #0x44
            0xE3, // MOVX A, @R1 -> xdata[0x3344]=0x99
            0x04, // INC A -> 0x9A
            0xF3, // MOVX @R1, A -> xdata[0x3344]=0x9A
            // MOVC A, @A+PC (at PC=0x0024, next PC=0x0025; A=0x01 -> reads 0x0026)
            0x74,
            0x01, // MOV A, #0x01
            0x83, // MOVC A, @A+PC
            0x00, // NOP (offset +0)
            0xCC, // data byte at offset +1
        ],
    );

    let mut cpu = Cpu::new(Model::I8051);
    for _ in 0..20 {
        cpu.step(&mut m);
    }
    assert_eq!(cpu.ram[0x30], 0x42);
    assert_eq!(cpu.ram[0x31], 0xA2);
    assert_eq!(cpu.dptr(), 0x1235);
    assert_eq!(m.xdata[0x1235], 0x88);
    assert_eq!(m.xdata[0x3344], 0x9A);
    assert_eq!(cpu.a, 0xCC);
}

#[test]
fn bit_addressable_ram_sfr_and_port_rmw_latch_vs_pin() {
    let mut m = Machine::new();
    // External circuit pulls P1.0 low, while P1 latch starts at 0xFF.
    m.port_in[1] = 0xFE;

    m.load(
        0,
        &[
            0xD2,
            0x03, // SETB 0x03 (RAM 0x20 bit 3)
            0xA2,
            0x03, // MOV C, 0x03 -> CY=1
            0x92,
            0x08, // MOV 0x08, C (RAM 0x21 bit 0 = 1)
            0xB2,
            0x03, // CPL 0x03 (RAM 0x20 bit 3 = 0)
            0xB0,
            0x08, // ANL C, /0x08 -> CY = 1 & !1 = 0
            0xA0,
            0x03, // ORL C, /0x03 -> CY = 0 | !0 = 1
            // Pin read vs latch read on P1:
            0xE5,
            sfr::P1, // MOV A, P1 -> reads pin (0xFE)
            0xB2,
            0x91, // CPL P1.1 (RMW reads latch 0xFF, NOT pin 0xFE -> writes 0xFD!)
            0x10,
            0x90,
            0x02, // JBC P1.0, +2 (RMW reads latch 0xFD -> bit 0 is 1! clears P1.0 -> 0xFC and jumps)
            0x74,
            0xEE, // skipped
            0x74,
            0x77, // executed
        ],
    );

    let mut cpu = Cpu::new(Model::I8051);
    for _ in 0..7 {
        cpu.step(&mut m);
    }
    assert_eq!(cpu.ram[0x20], 0x00);
    assert_eq!(cpu.ram[0x21], 0x01);
    assert_ne!(cpu.psw & psw::CY, 0);
    assert_eq!(cpu.a, 0xFE);

    cpu.step(&mut m); // CPL P1.1 -> latch becomes 0xFD (bit 0 preserved as 1!)
    assert_eq!(cpu.ports[1], 0xFD);

    cpu.step(&mut m); // JBC P1.0 -> sees bit 0 = 1 in latch, clears bit 0 -> 0xFC, branches!
    assert_eq!(cpu.ports[1], 0xFC);

    cpu.step(&mut m); // MOV A, #0x77
    assert_eq!(cpu.a, 0x77);
}

#[test]
fn jumps_calls_cjne_djnz_and_stack() {
    let mut m = Machine::new();
    // Main at 0x0000:
    //   0x0000: ACALL 0x0120 (page 0, a10..8 = 001 -> opcode 0x31, lo = 0x20)
    //   0x0002: LCALL 0x1234
    //   0x0005: MOV R2, #3
    //   0x0007: INC A
    //   0x0008: DJNZ R2, -3 (back to 0x0007)
    //   0x000A: CJNE A, #5, +2 (A=3 < 5 -> CY=1, jump to 0x000F)
    //   0x000D: MOV A, #0xEE (skipped)
    //   0x000F: MOV DPTR, #0x0200
    //   0x0012: JMP @A+DPTR (jumps to 0x0203)
    m.load(
        0x0000,
        &[
            0x31, 0x20, // ACALL 0x0120
            0x12, 0x12, 0x34, // LCALL 0x1234
            0x7A, 0x03, // MOV R2, #3
            0x04, // INC A
            0xDA, 0xFD, // DJNZ R2, -3
            0xB4, 0x05, 0x02, // CJNE A, #5, +2
            0x74, 0xEE, // skipped
            0x90, 0x02, 0x00, // MOV DPTR, #0x0200
            0x73, // JMP @A+DPTR
        ],
    );
    // Sub at 0x0120: PUSH ACC; MOV A, #0x99; POP ACC; RET
    m.load(0x0120, &[0xC0, sfr::ACC, 0x74, 0x99, 0xD0, sfr::ACC, 0x22]);
    // Sub at 0x1234: AJMP 0x1340 (in 0x1000..0x17FF block, a10..8=011 -> opcode 0x61, lo=0x40)
    m.load(0x1234, &[0x61, 0x40]);
    m.load(0x1340, &[0x22]); // RET
    // Landing at 0x0203: MOV B, #0x5A
    m.load(0x0203, &[0x75, sfr::B, 0x5A]);

    let mut cpu = Cpu::new(Model::I8051);
    for _ in 0..20 {
        cpu.step(&mut m);
    }
    assert_eq!(cpu.a, 3);
    assert_eq!(cpu.b, 0x5A);
    assert_ne!(cpu.psw & psw::CY, 0);
    assert_eq!(cpu.sp, 0x07);
}

#[test]
fn timers_0_and_1_modes_0_to_3_and_counter_mode() {
    // Mode 0 (13-bit), Mode 1 (16-bit), Mode 2 (8-bit auto-reload)
    let mut m = Machine::new(); // all NOPs (1 cycle each)
    let mut cpu = Cpu::new(Model::I8051);

    // Timer 0 Mode 0: TL0=0x1F, TH0=0xFF -> 1 machine cycle overflows to 0x00/0x00 and sets TF0.
    cpu.tmod = 0x00;
    cpu.tl0 = 0x1F;
    cpu.th0 = 0xFF;
    cpu.tcon = tcon::TR0;
    cpu.step(&mut m);
    assert_eq!((cpu.th0, cpu.tl0 & 0x1F), (0x00, 0x00));
    assert_ne!(cpu.tcon & tcon::TF0, 0);

    // Timer 0 Mode 1 (16-bit): 0xFFFE -> 2 cycles to overflow.
    cpu.reset();
    cpu.tmod = 0x01;
    cpu.th0 = 0xFF;
    cpu.tl0 = 0xFE;
    cpu.tcon = tcon::TR0;
    cpu.step(&mut m);
    assert_eq!(cpu.tcon & tcon::TF0, 0);
    cpu.step(&mut m);
    assert_eq!((cpu.th0, cpu.tl0), (0x00, 0x00));
    assert_ne!(cpu.tcon & tcon::TF0, 0);

    // Timer 0 Mode 2 (8-bit auto-reload): TL0=0xFE, TH0=0x80 -> 2 cycles -> TL0=0x80, TF0=1.
    cpu.reset();
    cpu.tmod = 0x02;
    cpu.th0 = 0x80;
    cpu.tl0 = 0xFE;
    cpu.tcon = tcon::TR0;
    cpu.step(&mut m);
    cpu.step(&mut m);
    assert_eq!(cpu.tl0, 0x80);
    assert_ne!(cpu.tcon & tcon::TF0, 0);

    // Timer 0 Mode 3 (split): TL0 uses TR0/TF0, TH0 uses TR1/TF1, Timer 1 still counts without TF1.
    cpu.reset();
    cpu.tmod = 0x23; // T1 mode 2, T0 mode 3
    cpu.tl0 = 0xFF;
    cpu.th0 = 0xFE;
    cpu.tl1 = 0xFF;
    cpu.th1 = 0x55;
    cpu.tcon = tcon::TR0 | tcon::TR1;
    cpu.step(&mut m);
    assert_ne!(cpu.tcon & tcon::TF0, 0);
    assert_eq!(cpu.tcon & tcon::TF1, 0); // TH0 is now 0xFF; T1 overflowed without setting TF1!
    assert_eq!(cpu.tl1, 0x55);
    cpu.step(&mut m);
    assert_ne!(cpu.tcon & tcon::TF1, 0); // Now TH0 overflowed and set TF1.

    // External counter mode on Timer 1 (C/T1 = 1) with GATE1 = 1.
    cpu.reset();
    cpu.tmod = tmod::GATE1 | tmod::CT1 | 0x10; // T1 mode 1, counter, gated by /INT1 high
    cpu.tcon = tcon::TR1;
    m.t1_high = true;
    m.int1_low = false; // pin high -> gate open
    cpu.step(&mut m);
    assert_eq!(cpu.tl1, 0);
    m.t1_high = false; // falling edge -> count 1!
    cpu.step(&mut m);
    assert_eq!(cpu.tl1, 1);
    m.t1_high = true;
    cpu.step(&mut m);
    m.int1_low = true; // gate closed!
    m.t1_high = false; // falling edge ignored while gate closed
    cpu.step(&mut m);
    assert_eq!(cpu.tl1, 1);
}

#[test]
fn timer2_8052_reload_capture_and_baud_modes() {
    let mut m = Machine::new();
    let mut cpu = Cpu::new(Model::I8052);

    // 1. Auto-reload mode (CP/RL2 = 0): overflow reloads RCAP2H:RCAP2L and sets TF2.
    cpu.rcap2h = 0x12;
    cpu.rcap2l = 0x34;
    cpu.th2 = 0xFF;
    cpu.tl2 = 0xFF;
    cpu.t2con = t2con::TR2;
    cpu.step(&mut m);
    assert_eq!((cpu.th2, cpu.tl2), (0x12, 0x34));
    assert_ne!(cpu.t2con & t2con::TF2, 0);

    // 2. Capture mode (CP/RL2 = 1, EXEN2 = 1): T2EX falling edge captures TH2:TL2 -> RCAP2 and sets EXF2.
    cpu.reset();
    cpu.th2 = 0xAB;
    cpu.tl2 = 0xCD;
    cpu.t2con = t2con::CPRL2 | t2con::EXEN2;
    m.t2ex_high = false; // falling edge from reset prev_t2ex=true
    cpu.step(&mut m);
    assert_eq!((cpu.rcap2h, cpu.rcap2l), (0xAB, 0xCD));
    assert_ne!(cpu.t2con & t2con::EXF2, 0);

    // 3. Baud-rate generator mode (RCLK = 1): clocks 6 ticks per machine cycle, reloads without TF2.
    cpu.reset();
    cpu.rcap2h = 0xFE;
    cpu.rcap2l = 0x00;
    cpu.th2 = 0xFF;
    cpu.tl2 = 0xFC; // 4 ticks to overflow, then +2 ticks -> 0xFE02
    cpu.t2con = t2con::RCLK | t2con::TR2;
    cpu.step(&mut m);
    assert_eq!((cpu.th2, cpu.tl2), (0xFE, 0x02));
    assert_eq!(cpu.t2con & t2con::TF2, 0);
}

#[test]
fn two_level_priority_interrupts_nesting_and_ie_inhibit() {
    let mut m = Machine::new();

    // Reset vector jumps over interrupt vectors to main at 0x0100.
    m.load(0x0000, &[0x02, 0x01, 0x00]);
    // Main at 0x0100:
    //   MOV IE, #(EA | EX0 | ET0)  -> sets int_inhibit for the following instruction!
    //   MOV A, #0x11               -> MUST execute before any interrupt fires
    //   NOP
    //   SJMP -2
    m.load(0x0100, &[0x75, sfr::IE, ie::EA | ie::EX0 | ie::ET0, 0x74, 0x11, 0x00, 0x80, 0xFE]);
    // Low-priority Timer 0 ISR at 0x000B:
    //   MOV R0, #0xAA
    //   NOP   (while here, high-priority Ext0 preempts!)
    //   MOV R1, #0xBB
    //   RETI
    m.load(0x000B, &[0x78, 0xAA, 0x00, 0x79, 0xBB, 0x32]);
    // High-priority Ext0 ISR at 0x0003:
    //   MOV R2, #0xCC
    //   RETI
    m.load(0x0003, &[0x7A, 0xCC, 0x32]);

    let mut cpu = Cpu::new(Model::I8051);
    cpu.ip = ip::PX0; // Ext0 is high priority; Timer 0 is low priority.
    cpu.tcon = tcon::TF0 | tcon::IT0; // Timer 0 pending, Ext0 edge-triggered.

    // Step 0: LJMP 0x0100
    cpu.step(&mut m);
    assert_eq!(cpu.pc, 0x0100);

    // Step 1: MOV IE, #... sets int_inhibit.
    cpu.step(&mut m);
    assert_eq!(cpu.pc, 0x0103);
    assert!(cpu.int_inhibit);

    // Step 2: MOV A, #0x11 executes BEFORE interrupt due to 1-instruction inhibit!
    cpu.step(&mut m);
    assert_eq!(cpu.a, 0x11);
    assert_eq!(cpu.pc, 0x0105);
    assert!(!cpu.in_low_int);

    // Step 3: Now low-priority Timer 0 interrupt is taken (2 cycles, TF0 auto-cleared).
    assert_eq!(cpu.step(&mut m), 2);
    assert_eq!(cpu.pc, 0x000B);
    assert!(cpu.in_low_int);
    assert!(!cpu.in_high_int);
    assert_eq!(cpu.tcon & tcon::TF0, 0);

    // Step 4: MOV R0, #0xAA inside low-priority ISR; assert falling edge on /INT0.
    m.int0_low = true;
    cpu.step(&mut m);
    assert_eq!(cpu.reg(0), 0xAA);
    assert_ne!(cpu.tcon & tcon::IE0, 0);

    // Step 5: High-priority Ext0 preempts low-priority Timer 0 ISR!
    assert_eq!(cpu.step(&mut m), 2);
    assert_eq!(cpu.pc, 0x0003);
    assert!(cpu.in_high_int);
    assert!(cpu.in_low_int);
    assert_eq!(cpu.tcon & tcon::IE0, 0); // auto-cleared because IT0=1

    // Step 6: MOV R2, #0xCC
    m.int0_low = false;
    cpu.step(&mut m);
    assert_eq!(cpu.reg(2), 0xCC);

    // Step 7: RETI from high-priority ISR returns to low-priority ISR (still in_low_int!).
    cpu.step(&mut m);
    assert_eq!(cpu.pc, 0x000D);
    assert!(!cpu.in_high_int);
    assert!(cpu.in_low_int);

    // Step 8..10: NOP, MOV R1, #0xBB, RETI back to main at 0x0105.
    cpu.step(&mut m);
    cpu.step(&mut m);
    assert_eq!(cpu.reg(1), 0xBB);
    cpu.step(&mut m);
    assert_eq!(cpu.pc, 0x0105);
    assert!(!cpu.in_high_int);
    assert!(!cpu.in_low_int);
}

#[test]
fn serial_and_timer2_interrupt_vectors() {
    let mut m = Machine::new();
    // Serial ISR at 0x0023: MOV A, SBUF; CLR RI (0x98); RETI
    m.load(0x0023, &[0xE5, sfr::SBUF, 0xC2, 0x98, 0x32]);
    // Timer 2 ISR at 0x002B: MOV B, #0x7E; CLR TF2 (0xCF); RETI
    m.load(0x002B, &[0x75, sfr::B, 0x7E, 0xC2, 0xCF, 0x32]);

    let mut cpu = Cpu::new(Model::I8052);
    cpu.scon = scon::REN;
    cpu.ie = ie::EA | ie::ES | ie::ET2;
    cpu.receive_serial(0x5C);
    cpu.t2con = t2con::TF2;

    // Serial has higher fixed polling priority than Timer 2.
    cpu.step(&mut m);
    assert_eq!(cpu.pc, 0x0023);
    cpu.step(&mut m); // MOV A, SBUF
    cpu.step(&mut m); // CLR RI
    cpu.step(&mut m); // RETI (sets int_inhibit)
    assert_eq!(cpu.a, 0x5C);
    assert_eq!(cpu.scon & scon::RI, 0);

    // One instruction runs in main after RETI before Timer 2 fires.
    cpu.step(&mut m); // NOP at 0x0000
    assert_eq!(cpu.pc, 0x0001);

    // Now Timer 2 vector 0x002B fires.
    cpu.step(&mut m);
    assert_eq!(cpu.pc, 0x002B);
    cpu.step(&mut m); // MOV B, #0x7E
    cpu.step(&mut m); // CLR TF2
    cpu.step(&mut m); // RETI
    assert_eq!(cpu.b, 0x7E);
    assert_eq!(cpu.t2con & t2con::TF2, 0);
}

#[test]
fn run_matches_step_exactly() {
    let mut m1 = Machine::new();
    // Small loop exercising ALU, bit ops, jumps, MUL, and ports.
    m1.load(
        0,
        &[
            0x74,
            0x07, // MOV A, #7
            0x75,
            sfr::B,
            0x09, // MOV B, #9
            0xA4, // MUL AB
            0x24,
            0x13, // ADD A, #0x13
            0xD4, // DA A
            0xF5,
            sfr::P0, // MOV P0, A
            0x80,
            0xF4, // SJMP 0
        ],
    );
    let mut m2 = m1.clone();

    let mut c1 = Cpu::new(Model::I8051);
    let mut c2 = Cpu::new(Model::I8051);

    c1.run(&mut m1, 100);
    while c2.cycles() < 100 {
        c2.step(&mut m2);
    }

    assert_eq!(c1, c2);
    assert_eq!(m1.port_writes, m2.port_writes);
}
