//! Unit tests for the NEC V60 / V70 CPU core using authentic uPD70616 instruction encodings.

use forge_state::{StateIo, Stateful};

use crate::{Bus, V60, preg, psw, reg, vector};

struct TestBus {
    mem: Vec<u8>,
    io: [u8; 256],
    irq: bool,
    irq_vec: u8,
    nmi: bool,
    irq_acks: u32,
    nmi_acks: u32,
}

impl TestBus {
    fn new(size: usize) -> Self {
        Self {
            mem: vec![0; size],
            io: [0; 256],
            irq: false,
            irq_vec: 0x40,
            nmi: false,
            irq_acks: 0,
            nmi_acks: 0,
        }
    }

    fn load(&mut self, addr: u32, bytes: &[u8]) {
        let base = addr as usize;
        self.mem[base..base + bytes.len()].copy_from_slice(bytes);
    }

    fn write_u32_at(&mut self, addr: u32, val: u32) {
        let b = val.to_le_bytes();
        self.load(addr, &b);
    }

    fn read_u32_at(&self, addr: u32) -> u32 {
        let a = addr as usize;
        u32::from_le_bytes([self.mem[a], self.mem[a + 1], self.mem[a + 2], self.mem[a + 3]])
    }
}

impl Bus for TestBus {
    fn read_u8(&mut self, addr: u32) -> u8 {
        self.mem.get(addr as usize).copied().unwrap_or(0)
    }

    fn write_u8(&mut self, addr: u32, val: u8) {
        if let Some(slot) = self.mem.get_mut(addr as usize) {
            *slot = val;
        }
    }

    fn io_read_u8(&mut self, addr: u32) -> u8 {
        self.io[(addr as usize) & 0xFF]
    }

    fn io_write_u8(&mut self, addr: u32, val: u8) {
        self.io[(addr as usize) & 0xFF] = val;
    }

    fn irq_pending(&mut self) -> bool {
        self.irq
    }

    fn acknowledge_irq(&mut self) -> u8 {
        self.irq = false;
        self.irq_acks += 1;
        self.irq_vec
    }

    fn nmi_pending(&mut self) -> bool {
        self.nmi
    }

    fn acknowledge_nmi(&mut self) {
        self.nmi = false;
        self.nmi_acks += 1;
    }
}

/// Format I byte 1: `bit7=0 | m(bit6) | d(bit5) | reg(4..0)`.
const fn fmt1(m: bool, d: bool, r: u8) -> u8 {
    ((m as u8) << 6) | ((d as u8) << 5) | (r & 0x1F)
}

/// Format II / VII byte 1: `bit7=1 | m1(bit6) | m2(bit5) | subop(4..0)`.
const fn fmt2(m1: bool, m2: bool, subop: u8) -> u8 {
    0x80 | ((m1 as u8) << 6) | ((m2 as u8) << 5) | (subop & 0x1F)
}

#[test]
fn reset_state_and_boot_jmp_vector_decode() {
    let mut v60 = V60::new();
    assert_eq!(v60.pc, 0x00FF_FFF0);
    assert_eq!(v60.psw, 0x1000_0000);
    assert_eq!(v60.read_preg(preg::PIR), 0x0000_6000);
    assert_eq!(v60.read_preg(preg::SYCW), 0x0000_0070);
    assert_eq!(v60.read_preg(preg::TKCW), 0x0000_E000);

    let v70 = V60::v70();
    assert_eq!(v70.pc, 0xFFFF_FFF0);
    assert_eq!(v70.read_preg(preg::PIR), 0x0000_7000);

    // Authentic V60 boot JMP direct-32: `D6 F3 20 01 F0 00` -> PC = 0x00F0_0120.
    let mut bus = TestBus::new(0x1000);
    bus.load(0x0100, &[0xD6, 0xF3, 0x20, 0x01, 0xF0, 0x00]);
    v60.pc = 0x0100;
    v60.step(&mut bus);
    assert_eq!(v60.pc, 0x00F0_0120);
}

#[test]
fn format1_and_format2_mov_add_sub_cmp_shift_mul_div() {
    let mut cpu = V60::new();
    let mut bus = TestBus::new(0x2000);
    cpu.pc = 0x0100;

    let mut code = Vec::new();
    // MOV.W #0x12345678, R1  (op=2D, fmt1(m=0, d=1 -> mod is src, reg is dst), am=F4, imm32)
    code.extend_from_slice(&[0x2D, fmt1(false, true, 1), 0xF4]);
    code.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    // MOV.W #10, R2 (quick imm 0xEA)
    code.extend_from_slice(&[0x2D, fmt1(false, true, 2), 0xEA]);
    // ADD.W R2, R1 (op=84, fmt1(m=1, d=0 -> R2 is src, am=R1 is dst), am=0x61)
    code.extend_from_slice(&[0x84, fmt1(true, false, 2), 0x61]);
    // SUB.W #5, R1 (op=AC, fmt1(m=0, d=1), am=0xE5)
    code.extend_from_slice(&[0xAC, fmt1(false, true, 1), 0xE5]);
    // MUL.W #3, R2 (op=85, fmt1(m=0, d=1), am=0xE3) -> R2 = 30
    code.extend_from_slice(&[0x85, fmt1(false, true, 2), 0xE3]);
    // DIVU.W #7, R2 (op=B5, fmt1(m=0, d=1), am=0xE7) -> R2 = 4
    code.extend_from_slice(&[0xB5, fmt1(false, true, 2), 0xE7]);
    // SHL.W #4, R2 (op=AD, fmt1(m=0, d=1), am=0xE4) -> R2 = 64
    code.extend_from_slice(&[0xAD, fmt1(false, true, 2), 0xE4]);
    // MOV.W R2, /0x0500 (Format II: op=2D, fmt2(m1=1, m2=0, 0), am1=0x62 [R2], am2=0xF3, 0x0500)
    code.extend_from_slice(&[0x2D, fmt2(true, false, 0), 0x62, 0xF3]);
    code.extend_from_slice(&0x0000_0500u32.to_le_bytes());

    bus.load(0x0100, &code);
    for _ in 0..8 {
        cpu.step(&mut bus);
    }

    assert_eq!(cpu.r[1], 0x1234_5678 + 10 - 5);
    assert_eq!(cpu.r[2], 64);
    assert_eq!(bus.read_u32_at(0x0500), 64);
}

#[test]
fn branches_bsr_jsr_rsr_call_ret_prepare_dispose_dbcc_and_pushm_popm() {
    let mut cpu = V60::new();
    let mut bus = TestBus::new(0x4000);
    cpu.r[reg::SP] = 0x2000;
    cpu.pc = 0x0100;

    // 0x0100: MOV.W #5, R0 (3 bytes)
    // 0x0103: INC.W R1 (0xDD, 0x61) (2 bytes)
    // 0x0105: DBNZ R0, -2 (0xC7, subop=2 -> (2<<5)|0 = 0x40, disp16 = -2) (4 bytes)
    // 0x0109: BSR +0x00F7 -> 0x0200 (0x48, 0xF7, 0x00) (3 bytes)
    // 0x010C: HALT (0x00)
    let mut main_code = Vec::new();
    main_code.extend_from_slice(&[0x2D, fmt1(false, true, 0), 0xE5]); // R0 = 5
    main_code.extend_from_slice(&[0xDD, 0x61]); // INC.W R1
    main_code.extend_from_slice(&[0xC7, 0x40]); // DBNZ R0, -2
    main_code.extend_from_slice(&(-2i16).to_le_bytes());
    main_code.extend_from_slice(&[0x48]); // BSR 0x0200 (0x0200 - 0x0109 = 0x00F7)
    main_code.extend_from_slice(&(0x00F7i16).to_le_bytes());
    main_code.push(0x00); // HALT
    bus.load(0x0100, &main_code);

    // Subroutine at 0x0200:
    //   PREPARE #8 (0xDE, 0xE8)
    //   PUSHM #0x8000_0003 (PSW, R1, R0) -> 0xEC, 0xF4, imm32
    //   MOV.W #0, R0
    //   MOV.W #0, R1
    //   POPM #0x8000_0003 -> 0xE4, 0xF4, imm32
    //   DISPOSE (0xCC)
    //   RSR (0xCA)
    let mut sub_code = Vec::new();
    sub_code.extend_from_slice(&[0xDE, 0xE8]);
    sub_code.extend_from_slice(&[0xEC, 0xF4]);
    sub_code.extend_from_slice(&0x8000_0003u32.to_le_bytes());
    sub_code.extend_from_slice(&[0x2D, fmt1(false, true, 0), 0xE0]);
    sub_code.extend_from_slice(&[0x2D, fmt1(false, true, 1), 0xE0]);
    sub_code.extend_from_slice(&[0xE4, 0xF4]);
    sub_code.extend_from_slice(&0x8000_0003u32.to_le_bytes());
    sub_code.push(0xCC);
    sub_code.push(0xCA);
    bus.load(0x0200, &sub_code);

    cpu.run(&mut bus, 400);
    assert!(cpu.halted);
    assert_eq!(cpu.r[0], 0);
    assert_eq!(cpu.r[1], 5);
    assert_eq!(cpu.r[reg::SP], 0x2000);
}

#[test]
fn interrupts_use_psw_ie_and_retis_restores_context() {
    let mut cpu = V60::new();
    let mut bus = TestBus::new(0x4000);
    cpu.r[reg::SP] = 0x2000;
    cpu.write_preg(preg::SBR, 0x1000);
    bus.write_u32_at(0x1000 + 0x40 * 4, 0x0300); // IRQ vector 0x40 -> 0x0300
    bus.write_u32_at(0x1000 + u32::from(vector::NMI) * 4, 0x0340);

    // Main at 0x0100:
    //   UPDPSW.W #IE, #IE (0x13, fmt2(m1=0,m2=0,0), 0xF4, IE, 0xF4, IE)
    //   NOP (0xCD), HALT (0x00)
    let mut code = vec![0x13, fmt2(false, false, 0), 0xF4];
    code.extend_from_slice(&psw::IE.to_le_bytes());
    code.push(0xF4);
    code.extend_from_slice(&psw::IE.to_le_bytes());
    code.extend_from_slice(&[0xCD, 0x00]);
    bus.load(0x0100, &code);

    // IRQ handler at 0x0300: MOV.W #7, R5; RETIS #0 (0xFA, 0xE0)
    bus.load(0x0300, &[0x2D, fmt1(false, true, 5), 0xE7, 0xFA, 0xE0]);

    cpu.pc = 0x0100;
    bus.irq = true;
    // Before UPDPSW.W, IE == 0 so IRQ must not fire yet.
    cpu.step(&mut bus);
    assert_eq!(bus.irq_acks, 0);
    assert_ne!(cpu.psw & psw::IE, 0);

    // Next step takes IRQ 0x40, sets IE=0, enters 0x0300.
    cpu.step(&mut bus);
    assert_eq!(bus.irq_acks, 1);
    assert_eq!(cpu.pc, 0x0300);
    assert_eq!(cpu.psw & psw::IE, 0);

    // Execute handler and RETIS #0.
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.r[5], 7);
    assert_ne!(cpu.psw & psw::IE, 0);
    assert_eq!(cpu.r[reg::SP], 0x2000);
}

#[test]
fn fpu_strings_bitfields_and_savestate_roundtrip() {
    let mut cpu = V60::new();
    let mut bus = TestBus::new(0x4000);
    cpu.pc = 0x0100;
    cpu.r[1] = 2.5f32.to_bits();
    cpu.r[2] = 1.5f32.to_bits();

    // ADDF.S R1, R2 (0x5C, fmt2(m1=1, m2=1, 0x18), 0x61, 0x62) -> R2 = 4.0f32
    // CVT.SW R2, R3 (0x5F, fmt2(m1=1, m2=1, 0x01), 0x62, 0x63) -> R3 = 4
    // MOVCU.B [R4], #4, [R5], #4 (0x58, fmt2(m1=0, m2=0, 0x08), 0x64, 0x04, 0x65, 0x04)
    // INSBFR R6, @[R7], #4 (0x5D, fmt2(m1=1, m2=0, 0x18), 0x66, 0x67, 0x04)
    // EXTBFZ @[R7], #4, R8 (0x5D, fmt2(m1=0, m2=1, 0x09), 0x67, 0x04, 0x68)
    cpu.r[4] = 0x0500;
    cpu.r[5] = 0x0600;
    cpu.r[6] = 0x0000_000A;
    cpu.r[7] = 0x0700;
    bus.load(0x0500, b"TEST");
    bus.load(
        0x0100,
        &[
            0x5C,
            fmt2(true, true, 0x18),
            0x61,
            0x62,
            0x5F,
            fmt2(true, true, 0x01),
            0x62,
            0x63,
            0x58,
            fmt2(false, false, 0x08),
            0x64,
            0x04,
            0x65,
            0x04,
            0x5D,
            fmt2(true, false, 0x18),
            0x66,
            0x67,
            0x04,
            0x5D,
            fmt2(false, true, 0x09),
            0x67,
            0x04,
            0x68,
        ],
    );

    for _ in 0..5 {
        cpu.step(&mut bus);
    }

    assert_eq!(f32::from_bits(cpu.r[2]), 4.0);
    assert_eq!(cpu.r[3], 4);
    assert_eq!(&bus.mem[0x0600..0x0604], b"TEST");
    assert_eq!(cpu.r[8], 0x0A);

    // Savestate roundtrip
    let mut save = StateIo::save();
    cpu.state(&mut save);
    let bytes = save.into_bytes();

    let mut restored = V60::new();
    let mut load = StateIo::load(bytes);
    restored.state(&mut load);
    assert!(load.failed().is_none());
    assert_eq!(restored.pc, cpu.pc);
    assert_eq!(restored.r, cpu.r);
    assert_eq!(restored.psw, cpu.psw);
    assert_eq!(restored.preg, cpu.preg);
}

#[test]
fn dec_inc_cy_flag_and_isp_independence() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    cpu.r[reg::SP] = 0x0DF0;
    cpu.r[1] = 0; // DEC.W R1 -> 0xFFFF_FFFF, sets CY
    cpu.r[2] = 0xFFFF_FFFF; // INC.W R2 -> 0, sets CY
    cpu.r[3] = 0x0FF0; // value to store into ISP via LDPR

    // 1. DEC.W R1: opcode 0xD5 (Format III, m=1), mod=0x61 (reg 1)
    // 2. INC.W R2: opcode 0xDD (Format III, m=1), mod=0x62 (reg 2)
    // 3. LDPR R3, ISP (preg 0): opcode 0x12, fmt1(m=1, d=0, reg=3) -> 0x43, op2 = mod 0x60 (regID 0)
    // 4. STPR ISP (preg 0), R4: opcode 0x02, fmt1(m=1, d=0, reg=0) -> 0x40, op2 = mod 0x64 (R4)
    bus.load(
        0x0100,
        &[
            0xD5, 0x61, // DEC.W R1
            0xDD, 0x62, // INC.W R2
            0x12, 0x43, 0x60, // LDPR R3, ISP (0)
            0x02, 0x40, 0x64, // STPR ISP (0), R4
        ],
    );

    cpu.step(&mut bus);
    assert_eq!(cpu.r[1], 0xFFFF_FFFF);
    assert!(cpu.flag(psw::CY), "DEC.W 0 must set CY");

    cpu.set_flag(psw::CY, false);
    cpu.step(&mut bus);
    assert_eq!(cpu.r[2], 0);
    assert!(cpu.flag(psw::CY), "INC.W 0xFFFF_FFFF must set CY");

    cpu.step(&mut bus);
    assert_eq!(cpu.preg[preg::ISP], 0x0FF0);
    assert_eq!(cpu.r[reg::SP], 0x0DF0, "LDPR ISP must not clobber R31/SP");

    cpu.step(&mut bus);
    assert_eq!(cpu.r[4], 0x0FF0, "STPR ISP must read ISP into R4");
}

#[test]
fn ldtask_and_sttask_move_tkcw_level_stack_pointers_and_registers() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    cpu.set_psw(cpu.psw | psw::IS);
    // SYCW bit 8: L0SP is part of the task context.
    cpu.write_preg(preg::SYCW, 0x0000_0170);
    cpu.r[0] = 0x2000;
    bus.write_u32_at(0x2000, 0x0000_E001); // TKCW
    bus.write_u32_at(0x2004, 0x0000_8000); // L0SP
    bus.write_u32_at(0x2008, 0x11); // R0
    bus.write_u32_at(0x200C, 0x22); // R1
    bus.write_u32_at(0x2010, 0x33); // R2
    bus.load(
        0x0100,
        &[
            0x01, 0x20, 0xF4, 0x07, 0x00, 0x00, 0x00, // LDTASK #7, R0
            0xFC, 0xF4, 0x06, 0x00, 0x00, 0x00, // STTASK #6
        ],
    );

    cpu.step(&mut bus);
    assert_eq!(cpu.read_preg(preg::TR), 0x2000);
    assert_eq!(cpu.read_preg(preg::TKCW), 0x0000_E001);
    assert_eq!(cpu.psw & psw::IS, 0, "LDTASK runs the task on its level stack");
    assert_eq!(cpu.r[reg::SP], 0x8000, "SP is the loaded L0SP");
    assert_eq!(&cpu.r[0..3], &[0x11, 0x22, 0x33]);

    cpu.r[1] = 0x44;
    cpu.r[reg::SP] = 0x7FF0;
    cpu.step(&mut bus);
    assert_eq!(bus.read_u32_at(0x2000), 0x0000_E001, "STTASK leaves TKCW alone");
    assert_eq!(bus.read_u32_at(0x2004), 0x7FF0);
    assert_eq!(bus.read_u32_at(0x2008), 0x44);
    assert_eq!(bus.read_u32_at(0x200C), 0x33);
}

#[test]
fn ldpr_memory_source_loads_its_address() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    bus.write_u32_at(0x8000, 0x1234_5678);
    // LDPR /0x8000, SBR (both operands general modes, m=0): 12 80 F3 <addr32> E5
    bus.load(0x0100, &[0x12, 0x80, 0xF3, 0x00, 0x80, 0x00, 0x00, 0xE5]);
    cpu.step(&mut bus);
    assert_eq!(cpu.preg[preg::SBR], 0x8000);
}

#[test]
fn movcd_names_lowest_element_and_moves_last_first() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    bus.load(0x8000, &[1, 0, 2, 0, 3, 0, 4, 0]);
    // MOVCD.H /0x8000, #3, /0x8002, #3: an overlapping move up by one element.
    bus.load(
        0x0100,
        &[0x5A, 0x09, 0xF3, 0x00, 0x80, 0x00, 0x00, 0x03, 0xF3, 0x02, 0x80, 0x00, 0x00, 0x03],
    );
    cpu.step(&mut bus);
    assert_eq!(&bus.mem[0x8000..0x8008], &[1, 0, 1, 0, 2, 0, 3, 0]);
}

#[test]
fn ldtask_and_sttask_use_tkcw_and_sycw_selected_stacks() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    cpu.set_psw(0); // level 0, on L0SP
    cpu.preg[preg::SYCW] = 0x0970; // L0SP and L3SP are part of the task context
    for (i, v) in [0xE000u32, 0x3000, 0x4000, 0x11, 0x22].iter().enumerate() {
        bus.write_u32_at(0x9000 + 4 * i as u32, *v);
    }
    // LDTASK #0x8001 (R0, R15), #0x9000
    bus.load(0x0100, &[0x01, 0x80, 0xF4, 0x01, 0x80, 0x00, 0x00, 0xF4, 0x00, 0x90, 0x00, 0x00]);
    // STTASK #0x8001
    bus.load(0x010C, &[0xFC, 0xF4, 0x01, 0x80, 0x00, 0x00]);
    cpu.step(&mut bus);
    assert_eq!(cpu.preg[preg::TR], 0x9000);
    assert_eq!(cpu.preg[preg::TKCW], 0xE000);
    assert_eq!(cpu.preg[preg::L0SP], 0x3000);
    assert_eq!(cpu.preg[preg::L3SP], 0x4000);
    assert_eq!((cpu.r[0], cpu.r[15]), (0x11, 0x22));
    assert_eq!(cpu.r[reg::SP], 0x3000, "running at level 0 on L0SP");
    cpu.r[15] = 0x33;
    cpu.step(&mut bus);
    assert_eq!(bus.read_u32_at(0x9000), 0xE000);
    assert_eq!(bus.read_u32_at(0x9010), 0x33);
}

#[test]
fn skpcd_starts_at_the_last_element() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    bus.load(0x8000, &[0x11, 0x11, 0x22, 0x22, 0xFF, 0xFF, 0xFF, 0xFF]);
    // SKPCD.H /0x8000, #4, #0xFFFF
    bus.load(0x0100, &[0x5A, 0x1B, 0xF3, 0x00, 0x80, 0x00, 0x00, 0x04, 0xF4, 0xFF, 0xFF]);
    cpu.step(&mut bus);
    assert_eq!(cpu.r[28], 0x8002, "first element that is not 0xFFFF, from the top");
    assert!(!cpu.flag(psw::Z));
}

#[test]
fn register_source_is_read_before_destination_autoincrement() {
    let mut bus = TestBus::new(0x10000);
    let mut cpu = V60::new();
    cpu.pc = 0x0100;
    cpu.r[11] = 0x8000;
    // MOV.H R11, [R11+] (Format I, m=1, d=0, reg 11; mod 0x8B = [R11]+), twice
    bus.load(0x0100, &[0x1B, 0x4B, 0x8B, 0x1B, 0x4B, 0x8B]);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(&bus.mem[0x8000..0x8004], &[0x00, 0x80, 0x02, 0x80], "each slot holds its address");
    assert_eq!(cpu.r[11], 0x8004);
}
