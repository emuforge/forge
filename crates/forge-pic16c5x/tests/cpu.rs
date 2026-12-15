//! Integration and ISA tests for `forge-pic16c5x`.

use forge_pic16c5x::{Bus, Cpu, Variant, option, reg, status};

const W: bool = false;
const F: bool = true;

// Opcode encoding helpers matching DS30453 Table 8-2.
const fn op_nop() -> u16 {
    0x000
}
const fn op_option() -> u16 {
    0x002
}
const fn op_sleep() -> u16 {
    0x003
}
const fn op_clrwdt() -> u16 {
    0x004
}
const fn op_tris(port: u8) -> u16 {
    (port & 0x07) as u16
}
const fn op_movwf(f: u8) -> u16 {
    0x020 | (f & 0x1F) as u16
}
const fn op_clrw() -> u16 {
    0x040
}
const fn op_clrf(f: u8) -> u16 {
    0x060 | (f & 0x1F) as u16
}
const fn op_subwf(f: u8, d: bool) -> u16 {
    0x080 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_decf(f: u8, d: bool) -> u16 {
    0x0C0 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_iorwf(f: u8, d: bool) -> u16 {
    0x100 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_andwf(f: u8, d: bool) -> u16 {
    0x140 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_xorwf(f: u8, d: bool) -> u16 {
    0x180 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_addwf(f: u8, d: bool) -> u16 {
    0x1C0 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_movf(f: u8, d: bool) -> u16 {
    0x200 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_comf(f: u8, d: bool) -> u16 {
    0x240 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_incf(f: u8, d: bool) -> u16 {
    0x280 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_decfsz(f: u8, d: bool) -> u16 {
    0x2C0 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_rrf(f: u8, d: bool) -> u16 {
    0x300 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_rlf(f: u8, d: bool) -> u16 {
    0x340 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_swapf(f: u8, d: bool) -> u16 {
    0x380 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_incfsz(f: u8, d: bool) -> u16 {
    0x3C0 | if d { 0x020 } else { 0 } | (f & 0x1F) as u16
}
const fn op_bcf(f: u8, b: u8) -> u16 {
    0x400 | (((b & 0x07) as u16) << 5) | (f & 0x1F) as u16
}
const fn op_bsf(f: u8, b: u8) -> u16 {
    0x500 | (((b & 0x07) as u16) << 5) | (f & 0x1F) as u16
}
const fn op_btfsc(f: u8, b: u8) -> u16 {
    0x600 | (((b & 0x07) as u16) << 5) | (f & 0x1F) as u16
}
const fn op_btfss(f: u8, b: u8) -> u16 {
    0x700 | (((b & 0x07) as u16) << 5) | (f & 0x1F) as u16
}
const fn op_retlw(k: u8) -> u16 {
    0x800 | k as u16
}
const fn op_call(k: u8) -> u16 {
    0x900 | k as u16
}
const fn op_goto(k: u16) -> u16 {
    0xA00 | (k & 0x1FF)
}
const fn op_movlw(k: u8) -> u16 {
    0xC00 | k as u16
}
const fn op_iorlw(k: u8) -> u16 {
    0xD00 | k as u16
}
const fn op_andlw(k: u8) -> u16 {
    0xE00 | k as u16
}
const fn op_xorlw(k: u8) -> u16 {
    0xF00 | k as u16
}

struct TestBus {
    rom: [u16; 2048],
    port_a_in: u8,
    port_b_in: u8,
    port_c_in: u8,
    port_a_writes: Vec<u8>,
    port_b_writes: Vec<u8>,
    port_c_writes: Vec<u8>,
    t0cki_seq: Vec<bool>,
    t0cki_idx: usize,
}

impl Default for TestBus {
    fn default() -> Self {
        Self {
            rom: [0; 2048],
            port_a_in: 0x0F,
            port_b_in: 0xFF,
            port_c_in: 0xFF,
            port_a_writes: Vec::new(),
            port_b_writes: Vec::new(),
            port_c_writes: Vec::new(),
            t0cki_seq: Vec::new(),
            t0cki_idx: 0,
        }
    }
}

impl TestBus {
    fn load(&mut self, base: usize, program: &[u16]) {
        self.rom[base..base + program.len()].copy_from_slice(program);
    }
}

impl Bus for TestBus {
    fn read_rom(&mut self, addr: u16) -> u16 {
        self.rom[usize::from(addr)]
    }

    fn read_port_a(&mut self) -> u8 {
        self.port_a_in
    }

    fn write_port_a(&mut self, value: u8) {
        self.port_a_writes.push(value);
    }

    fn read_port_b(&mut self) -> u8 {
        self.port_b_in
    }

    fn write_port_b(&mut self, value: u8) {
        self.port_b_writes.push(value);
    }

    fn read_port_c(&mut self) -> u8 {
        self.port_c_in
    }

    fn write_port_c(&mut self, value: u8) {
        self.port_c_writes.push(value);
    }

    fn read_t0cki(&mut self) -> Option<bool> {
        if self.t0cki_seq.is_empty() {
            None
        } else {
            let level = self.t0cki_seq[self.t0cki_idx.min(self.t0cki_seq.len() - 1)];
            self.t0cki_idx += 1;
            Some(level)
        }
    }
}

fn new_at_zero(variant: Variant) -> Cpu {
    let mut cpu = Cpu::new(variant);
    cpu.pc = 0;
    cpu
}

#[test]
fn variant_properties_and_power_on_reset() {
    let cases = [
        (Variant::Pic16c54, 512, 0x1FF, 25, false, false, 0xE0),
        (Variant::Pic16c55, 512, 0x1FF, 24, true, false, 0xE0),
        (Variant::Pic16c56, 1024, 0x3FF, 25, false, false, 0xE0),
        (Variant::Pic16c57, 2048, 0x7FF, 72, true, true, 0x80),
        (Variant::Pic16c58, 2048, 0x7FF, 73, false, true, 0x80),
    ];

    for (variant, rom_words, reset_vec, ram_bytes, has_port_c, has_banked, fsr_fixed) in cases {
        assert_eq!(variant.rom_words(), rom_words);
        assert_eq!(variant.pc_mask(), reset_vec);
        assert_eq!(variant.reset_vector(), reset_vec);
        assert_eq!(variant.ram_bytes(), ram_bytes);
        assert_eq!(variant.has_port_c(), has_port_c);
        assert_eq!(variant.has_banked_ram(), has_banked);
        assert_eq!(variant.fsr_fixed_bits(), fsr_fixed);

        let cpu = Cpu::new(variant);
        assert_eq!(cpu.variant(), variant);
        assert_eq!(cpu.pc, reset_vec);
        assert_eq!(cpu.status, status::NOT_TO | status::NOT_PD);
        assert_eq!(cpu.fsr, fsr_fixed);
        assert_eq!(cpu.option, option::MASK);
        assert_eq!(cpu.tris_a, 0xFF);
        assert_eq!(cpu.tris_b, 0xFF);
        assert_eq!(cpu.tris_c, 0xFF);
        assert_eq!(cpu.cycles(), 0);
        assert!(!cpu.sleeping);
    }
}

#[test]
fn reset_vector_wrap_to_zero_on_all_variants() {
    for variant in [
        Variant::Pic16c54,
        Variant::Pic16c55,
        Variant::Pic16c56,
        Variant::Pic16c57,
        Variant::Pic16c58,
    ] {
        let mut bus = TestBus::default();
        bus.rom[usize::from(variant.reset_vector())] = op_nop();
        let mut cpu = Cpu::new(variant);
        assert_eq!(cpu.step(&mut bus), 1);
        assert_eq!(cpu.pc, 0x000);
    }
}

#[test]
fn literal_ops_movlw_iorlw_andlw_xorlw() {
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_movlw(0x00), // MOVLW does not affect Z
            op_iorlw(0x00), // Z = 1
            op_iorlw(0x35), // W = 0x35, Z = 0
            op_andlw(0xF0), // W = 0x30, Z = 0
            op_andlw(0x0F), // W = 0x00, Z = 1
            op_xorlw(0xAA), // W = 0xAA, Z = 0
            op_xorlw(0xAA), // W = 0x00, Z = 1
        ],
    );
    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.status = status::NOT_TO | status::NOT_PD | status::C | status::DC;

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x00);
    assert_eq!(cpu.status & status::Z, 0, "MOVLW must not affect Z");

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x00);
    assert_ne!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x35);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x30);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x00);
    assert_ne!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0xAA);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x00);
    assert_ne!(cpu.status & status::Z, 0);
    // C and DC must remain untouched throughout.
    assert_eq!(cpu.status & (status::C | status::DC), status::C | status::DC);
}

#[test]
fn byte_ops_movwf_clrw_clrf_movf_comf_incf_decf_swapf() {
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_movlw(0x3C),
            op_movwf(0x08),    // ram[0x08] = 0x3C, flags unchanged
            op_clrw(),         // W = 0, Z = 1
            op_movf(0x08, W),  // W = 0x3C, Z = 0
            op_swapf(0x08, F), // ram[0x08] = 0xC3, flags unchanged
            op_comf(0x08, W),  // W = 0x3C, Z = 0
            op_comf(0x09, F),  // ram[0x09] = 0xFF, Z = 0
            op_incf(0x09, F),  // ram[0x09] = 0x00, Z = 1
            op_decf(0x09, W),  // W = 0xFF, ram[0x09] = 0x00, Z = 0
            op_movf(0x09, F),  // ram[0x09] = 0x00, Z = 1
            op_clrf(0x08),     // ram[0x08] = 0x00, Z = 1
        ],
    );
    let mut cpu = new_at_zero(Variant::Pic16c54);

    assert_eq!(cpu.step(&mut bus), 1); // MOVLW 0x3C
    assert_eq!(cpu.step(&mut bus), 1); // MOVWF 0x08
    assert_eq!(cpu.read_ram(0x08), 0x3C);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // CLRW
    assert_eq!(cpu.w, 0);
    assert_ne!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // MOVF 0x08, W
    assert_eq!(cpu.w, 0x3C);
    assert_eq!(cpu.status & status::Z, 0);

    cpu.status |= status::Z;
    assert_eq!(cpu.step(&mut bus), 1); // SWAPF 0x08, F (must not touch Z!)
    assert_eq!(cpu.read_ram(0x08), 0xC3);
    assert_ne!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // COMF 0x08, W
    assert_eq!(cpu.w, 0x3C);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // COMF 0x09, F (~0x00 = 0xFF)
    assert_eq!(cpu.read_ram(0x09), 0xFF);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // INCF 0x09, F (0xFF -> 0x00)
    assert_eq!(cpu.read_ram(0x09), 0x00);
    assert_ne!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // DECF 0x09, W (0x00 - 1 = 0xFF)
    assert_eq!(cpu.w, 0xFF);
    assert_eq!(cpu.read_ram(0x09), 0x00);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // MOVF 0x09, F (tests 0 -> Z = 1)
    assert_ne!(cpu.status & status::Z, 0);

    cpu.status &= !status::Z;
    assert_eq!(cpu.step(&mut bus), 1); // CLRF 0x08
    assert_eq!(cpu.read_ram(0x08), 0x00);
    assert_ne!(cpu.status & status::Z, 0);
}

#[test]
fn logical_byte_ops_iorwf_andwf_xorwf() {
    let mut bus = TestBus::default();
    bus.load(0, &[op_iorwf(0x08, W), op_andwf(0x08, F), op_xorwf(0x08, F)]);
    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.w = 0x0F;
    cpu.write_ram(0x08, 0xA5);

    assert_eq!(cpu.step(&mut bus), 1); // W = 0x0F | 0xA5 = 0xAF
    assert_eq!(cpu.w, 0xAF);
    assert_eq!(cpu.status & status::Z, 0);

    assert_eq!(cpu.step(&mut bus), 1); // ram[0x08] = 0xAF & 0xA5 = 0xA5
    assert_eq!(cpu.read_ram(0x08), 0xA5);
    assert_eq!(cpu.status & status::Z, 0);

    cpu.w = 0xA5;
    assert_eq!(cpu.step(&mut bus), 1); // ram[0x08] = 0xA5 ^ 0xA5 = 0x00, Z = 1
    assert_eq!(cpu.read_ram(0x08), 0x00);
    assert_ne!(cpu.status & status::Z, 0);
}

#[test]
fn addwf_and_subwf_carry_digit_carry_and_zero_flags() {
    // ADDWF cases: (w, f, expected_res, c, dc, z)
    let add_cases = [
        (0x00u8, 0x00u8, 0x00u8, false, false, true),
        (0x08, 0x08, 0x10, false, true, false),
        (0xF0, 0x10, 0x00, true, false, true),
        (0xFF, 0x01, 0x00, true, true, true),
        (0x7F, 0x02, 0x81, false, true, false),
        (0x80, 0x85, 0x05, true, false, false),
    ];

    for (w, f_val, res, exp_c, exp_dc, exp_z) in add_cases {
        let mut bus = TestBus::default();
        bus.rom[0] = op_addwf(0x08, F);
        let mut cpu = new_at_zero(Variant::Pic16c54);
        cpu.w = w;
        cpu.write_ram(0x08, f_val);
        assert_eq!(cpu.step(&mut bus), 1);
        assert_eq!(cpu.read_ram(0x08), res);
        assert_eq!((cpu.status & status::C) != 0, exp_c, "ADDWF C for {w:#x}+{f_val:#x}");
        assert_eq!((cpu.status & status::DC) != 0, exp_dc, "ADDWF DC for {w:#x}+{f_val:#x}");
        assert_eq!((cpu.status & status::Z) != 0, exp_z, "ADDWF Z for {w:#x}+{f_val:#x}");
    }

    // SUBWF (f - W) cases: C and DC are active-high NOT-BORROW (DS30453).
    // (f, w, expected_res, c_not_borrow, dc_not_borrow, z)
    let sub_cases = [
        (0x03u8, 0x02u8, 0x01u8, true, true, false), // DS30453 example 1
        (0x02, 0x02, 0x00, true, true, true),        // DS30453 example 2
        (0x01, 0x02, 0xFF, false, false, false),     // DS30453 example 3
        (0x10, 0x01, 0x0F, true, false, false),      // overall no borrow, low nibble borrows
        (0x05, 0x12, 0xF3, false, true, false),      // overall borrows, low nibble no borrow
        (0x00, 0x00, 0x00, true, true, true),        // 0 - 0
        (0x00, 0xFF, 0x01, false, false, false),     // 0 - 0xFF
    ];

    for (f_val, w, res, exp_c, exp_dc, exp_z) in sub_cases {
        let mut bus = TestBus::default();
        bus.rom[0] = op_subwf(0x08, W);
        let mut cpu = new_at_zero(Variant::Pic16c54);
        cpu.w = w;
        cpu.write_ram(0x08, f_val);
        assert_eq!(cpu.step(&mut bus), 1);
        assert_eq!(cpu.w, res);
        assert_eq!(cpu.read_ram(0x08), f_val);
        assert_eq!((cpu.status & status::C) != 0, exp_c, "SUBWF C for {f_val:#x}-{w:#x}");
        assert_eq!((cpu.status & status::DC) != 0, exp_dc, "SUBWF DC for {f_val:#x}-{w:#x}");
        assert_eq!((cpu.status & status::Z) != 0, exp_z, "SUBWF Z for {f_val:#x}-{w:#x}");
    }
}

#[test]
fn rrf_and_rlf_rotate_through_carry_only() {
    let mut bus = TestBus::default();
    bus.load(0, &[op_rrf(0x08, F), op_rrf(0x08, W), op_rlf(0x09, F), op_rlf(0x09, W)]);
    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.write_ram(0x08, 0b1010_0101);
    cpu.write_ram(0x09, 0b1000_0001);
    cpu.status = status::NOT_TO | status::NOT_PD | status::Z | status::DC; // C = 0

    // RRF 0x08, F: 0b1010_0101 -> 0b0101_0010, C = 1
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.read_ram(0x08), 0b0101_0010);
    assert_ne!(cpu.status & status::C, 0);
    assert_eq!(cpu.status & (status::Z | status::DC), status::Z | status::DC);

    // RRF 0x08, W with C=1: 0b0101_0010 -> 0b1010_1001, C = 0
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0b1010_1001);
    assert_eq!(cpu.status & status::C, 0);

    // RLF 0x09, F with C=0: 0b1000_0001 -> 0b0000_0010, C = 1
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.read_ram(0x09), 0b0000_0010);
    assert_ne!(cpu.status & status::C, 0);

    // RLF 0x09, W with C=1: 0b0000_0010 -> 0b0000_0101, C = 0
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0b0000_0101);
    assert_eq!(cpu.status & status::C, 0);
    assert_eq!(cpu.status & (status::Z | status::DC), status::Z | status::DC);
}

#[test]
fn bit_ops_and_skip_instructions_with_exact_cycles() {
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_bsf(0x08, 3),    // 0: ram[0x08] = 0x08 (1 cyc)
            op_bsf(0x08, 7),    // 1: ram[0x08] = 0x88 (1 cyc)
            op_bcf(0x08, 3),    // 2: ram[0x08] = 0x80 (1 cyc)
            op_btfsc(0x08, 7),  // 3: bit 7 is 1 -> no skip (1 cyc)
            op_btfsc(0x08, 3),  // 4: bit 3 is 0 -> skip addr 5 (2 cyc)
            op_movlw(0xEE),     // 5: SKIPPED
            op_btfss(0x08, 3),  // 6: bit 3 is 0 -> no skip (1 cyc)
            op_btfss(0x08, 7),  // 7: bit 7 is 1 -> skip addr 8 (2 cyc)
            op_movlw(0xDD),     // 8: SKIPPED
            op_decfsz(0x09, F), // 9: ram[0x09]: 2 -> 1 -> no skip (1 cyc)
            op_decfsz(0x09, F), // 10: ram[0x09]: 1 -> 0 -> skip addr 11 (2 cyc)
            op_movlw(0xCC),     // 11: SKIPPED
            op_incfsz(0x0A, F), // 12: ram[0x0A]: 0xFE -> 0xFF -> no skip (1 cyc)
            op_incfsz(0x0A, F), // 13: ram[0x0A]: 0xFF -> 0x00 -> skip addr 14 (2 cyc)
            op_movlw(0xBB),     // 14: SKIPPED
            op_movlw(0x77),     // 15: executed
        ],
    );
    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.write_ram(0x09, 2);
    cpu.write_ram(0x0A, 0xFE);

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.read_ram(0x08), 0x08);
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.read_ram(0x08), 0x88);
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.read_ram(0x08), 0x80);

    assert_eq!(cpu.step(&mut bus), 1); // BTFSC not taken
    assert_eq!(cpu.pc, 4);
    assert_eq!(cpu.step(&mut bus), 2); // BTFSC taken
    assert_eq!(cpu.pc, 6);

    assert_eq!(cpu.step(&mut bus), 1); // BTFSS not taken
    assert_eq!(cpu.pc, 7);
    assert_eq!(cpu.step(&mut bus), 2); // BTFSS taken
    assert_eq!(cpu.pc, 9);

    assert_eq!(cpu.step(&mut bus), 1); // DECFSZ 2->1
    assert_eq!(cpu.read_ram(0x09), 1);
    assert_eq!(cpu.pc, 10);
    assert_eq!(cpu.step(&mut bus), 2); // DECFSZ 1->0, skip
    assert_eq!(cpu.read_ram(0x09), 0);
    assert_eq!(cpu.pc, 12);
    assert_eq!(cpu.status & status::Z, 0, "DECFSZ must not set Z");

    assert_eq!(cpu.step(&mut bus), 1); // INCFSZ 0xFE->0xFF
    assert_eq!(cpu.read_ram(0x0A), 0xFF);
    assert_eq!(cpu.pc, 13);
    assert_eq!(cpu.step(&mut bus), 2); // INCFSZ 0xFF->0x00, skip
    assert_eq!(cpu.read_ram(0x0A), 0x00);
    assert_eq!(cpu.pc, 15);
    assert_eq!(cpu.status & status::Z, 0, "INCFSZ must not set Z");

    assert_eq!(cpu.step(&mut bus), 1); // MOVLW 0x77
    assert_eq!(cpu.w, 0x77);
}

#[test]
fn two_level_stack_call_retlw_overflow_and_underflow() {
    let mut bus = TestBus::default();
    bus.rom[0x010] = op_call(0x50); // push 0x011 -> [0x011, 0x000]
    bus.rom[0x050] = op_call(0x80); // push 0x051 -> [0x051, 0x011]
    bus.rom[0x080] = op_call(0xA0); // push 0x081 -> [0x081, 0x051] (0x011 lost!)
    bus.rom[0x0A0] = op_retlw(0x11); // pop 0x081 -> [0x051, 0x051]
    bus.rom[0x081] = op_retlw(0x22); // pop 0x051 -> [0x051, 0x051]
    bus.rom[0x051] = op_retlw(0x33); // pop 0x051 again (Level 2 repeats!)

    let mut cpu = Cpu::new(Variant::Pic16c54);
    cpu.pc = 0x010;

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!((cpu.pc, cpu.stack), (0x050, [0x011, 0x000]));

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!((cpu.pc, cpu.stack), (0x080, [0x051, 0x011]));

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!((cpu.pc, cpu.stack), (0x0A0, [0x081, 0x051]));

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!((cpu.pc, cpu.w, cpu.stack), (0x081, 0x11, [0x051, 0x051]));

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!((cpu.pc, cpu.w, cpu.stack), (0x051, 0x22, [0x051, 0x051]));

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!((cpu.pc, cpu.w, cpu.stack), (0x051, 0x33, [0x051, 0x051]));
}

#[test]
fn paging_for_goto_call_and_pcl_write_on_pic16c57() {
    let mut bus = TestBus::default();
    // On PIC16C57 (2048 words, 4 pages of 512 words):
    // Page 0: 0x000..=0x1FF, Page 1: 0x200..=0x3FF, Page 2: 0x400..=0x5FF, Page 3: 0x600..=0x7FF.
    // Set PA1=1, PA0=0 (Page 2 = 0x400) and GOTO 0x155 -> 0x555 (bit 8 preserved by GOTO).
    bus.rom[0x000] = op_bsf(reg::STATUS, 6); // PA1 = 1
    bus.rom[0x001] = op_goto(0x155); // PC -> 0x555
    // At 0x555, set PA0=1 too (Page 3 = 0x600) and CALL 0x42 -> 0x642 (bit 8 cleared!).
    bus.rom[0x555] = op_bsf(reg::STATUS, 5); // PA0 = 1
    bus.rom[0x556] = op_call(0x42); // push 0x557, PC -> 0x642
    // At 0x642, RETLW 0x99 -> returns to full 11-bit PC 0x557 even though PA=3!
    bus.rom[0x642] = op_retlw(0x99);
    // At 0x557, write PCL = 0x77 with PA=3 -> PC becomes 0x677 (bit 8 cleared, PA1:PA0 loaded!).
    bus.rom[0x557] = op_movlw(0x77);
    bus.rom[0x558] = op_movwf(reg::PCL);

    let mut cpu = new_at_zero(Variant::Pic16c57);
    assert_eq!(cpu.step(&mut bus), 1); // BSF STATUS, PA1
    assert_eq!(cpu.step(&mut bus), 2); // GOTO 0x155
    assert_eq!(cpu.pc, 0x555);

    assert_eq!(cpu.step(&mut bus), 1); // BSF STATUS, PA0
    assert_eq!(cpu.step(&mut bus), 2); // CALL 0x42
    assert_eq!(cpu.pc, 0x642);
    assert_eq!(cpu.stack[0], 0x557);

    assert_eq!(cpu.step(&mut bus), 2); // RETLW 0x99
    assert_eq!(cpu.pc, 0x557);
    assert_eq!(cpu.w, 0x99);

    assert_eq!(cpu.step(&mut bus), 1); // MOVLW 0x77
    assert_eq!(cpu.step(&mut bus), 2); // MOVWF PCL (2 cycles!)
    assert_eq!(cpu.pc, 0x677);
}

#[test]
fn computed_jump_table_with_addwf_pcl() {
    let mut bus = TestBus::default();
    // Subroutine at 0x020: ADDWF PCL, F; RETLW 0x10; RETLW 0x20; RETLW 0x30; RETLW 0x40
    bus.load(0x000, &[op_movlw(2), op_call(0x20), op_movwf(0x08)]);
    bus.load(
        0x020,
        &[op_addwf(reg::PCL, F), op_retlw(0x10), op_retlw(0x20), op_retlw(0x30), op_retlw(0x40)],
    );

    let mut cpu = new_at_zero(Variant::Pic16c54);
    assert_eq!(cpu.step(&mut bus), 1); // MOVLW 2
    assert_eq!(cpu.step(&mut bus), 2); // CALL 0x20
    assert_eq!(cpu.pc, 0x020);
    assert_eq!(cpu.step(&mut bus), 2); // ADDWF PCL, F (reads PCL=0x21, +2 = 0x23)
    assert_eq!(cpu.pc, 0x023);
    assert_eq!(cpu.step(&mut bus), 2); // RETLW 0x30
    assert_eq!((cpu.pc, cpu.w), (0x002, 0x30));
    assert_eq!(cpu.step(&mut bus), 1); // MOVWF 0x08
    assert_eq!(cpu.read_ram(0x08), 0x30);
}

#[test]
fn status_read_only_to_and_pd_bits_and_clrf_status() {
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_movlw(0xE7),
            op_movwf(reg::STATUS), // attempts to clear /TO and /PD (bits 4:3)
            op_bcf(reg::STATUS, 4),
            op_bcf(reg::STATUS, 3),
            op_clrf(reg::STATUS), // clears PA2..0, sets Z=1, preserves /TO and /PD
        ],
    );
    let mut cpu = new_at_zero(Variant::Pic16c54);
    assert_eq!(cpu.status, status::NOT_TO | status::NOT_PD);

    cpu.step(&mut bus); // MOVLW 0xE7
    cpu.step(&mut bus); // MOVWF STATUS
    assert_eq!(cpu.status, 0xFF, "/TO and /PD must remain 1");

    cpu.step(&mut bus); // BCF STATUS, 4
    cpu.step(&mut bus); // BCF STATUS, 3
    assert_eq!(cpu.status & (status::NOT_TO | status::NOT_PD), status::NOT_TO | status::NOT_PD);

    cpu.step(&mut bus); // CLRF STATUS
    assert_eq!(
        cpu.status,
        status::NOT_TO | status::NOT_PD | status::Z,
        "CLRF STATUS must clear PA2:PA0, preserve /TO and /PD, and set Z"
    );
}

#[test]
fn banked_ram_and_indirect_addressing_on_pic16c57_and_58() {
    let mut bus = TestBus::default();
    // Write distinct values to 0x12 in all 4 banks via FSR<6:5>, plus common 0x08,
    // and read back via INDF.
    bus.load(
        0,
        &[
            op_movlw(0x12),
            op_movwf(reg::FSR), // Bank 0, ptr 0x12
            op_movlw(0xB0),
            op_movwf(reg::INDF), // Bank 0 [0x12] = 0xB0
            op_movlw(0x32),
            op_movwf(reg::FSR), // Bank 1, ptr 0x12
            op_movlw(0xB1),
            op_movwf(reg::INDF), // Bank 1 [0x32] = 0xB1
            op_movlw(0x52),
            op_movwf(reg::FSR), // Bank 2, ptr 0x12
            op_movlw(0xB2),
            op_movwf(0x12), // Direct write in Bank 2 -> [0x52] = 0xB2
            op_movlw(0x72),
            op_movwf(reg::FSR), // Bank 3, ptr 0x12
            op_movlw(0xB3),
            op_movwf(0x12), // Direct write in Bank 3 -> [0x72] = 0xB3
            op_movlw(0x99),
            op_movwf(0x08), // Common GPR 0x08 written while in Bank 3
            op_movlw(0x00),
            op_movwf(reg::FSR), // Bank 0, ptr 0x00 (INDF self-reference!)
            op_movlw(0xAA),
            op_movwf(reg::INDF),   // Indirect write to INDF -> no-op
            op_movf(reg::INDF, W), // Indirect read of INDF -> 0x00, Z = 1
        ],
    );

    let mut cpu = new_at_zero(Variant::Pic16c57);
    for _ in 0..23 {
        cpu.step(&mut bus);
    }

    assert_eq!(cpu.read_ram(0x12), 0xB0);
    assert_eq!(cpu.read_ram(0x32), 0xB1);
    assert_eq!(cpu.read_ram(0x52), 0xB2);
    assert_eq!(cpu.read_ram(0x72), 0xB3);
    // Common GPR 0x08 is mirrored across all banks.
    assert_eq!(cpu.read_ram(0x08), 0x99);
    assert_eq!(cpu.read_ram(0x28), 0x99);
    assert_eq!(cpu.read_ram(0x68), 0x99);
    // Indirect read of INDF returned 0 and set Z.
    assert_eq!(cpu.w, 0x00);
    assert_ne!(cpu.status & status::Z, 0);
    assert_eq!(cpu.fsr, 0x80, "PIC16C57 FSR bit 7 is always 1");
}

#[test]
fn unbanked_fsr_and_reg07_gpr_on_pic16c54_vs_portc_on_pic16c55() {
    // On PIC16C54: FSR bits 7..5 are fixed 111 (0xE0), and 0x07 is a GPR.
    let mut bus54 = TestBus::default();
    bus54.load(
        0,
        &[
            op_movlw(0x15),
            op_movwf(reg::FSR),
            op_movlw(0x5A),
            op_movwf(0x07), // GPR 0x07 on PIC16C54
            op_movf(0x07, W),
            op_movlw(0x00),
            op_tris(7), // TRIS 7 ignored on PIC16C54
        ],
    );
    let mut cpu54 = new_at_zero(Variant::Pic16c54);
    for _ in 0..7 {
        cpu54.step(&mut bus54);
    }
    assert_eq!(cpu54.fsr, 0xF5);
    assert_eq!(cpu54.w, 0x00);
    assert_eq!(cpu54.read_ram(0x07), 0x5A);
    assert!(bus54.port_c_writes.is_empty());

    // On PIC16C55: 0x07 is PORTC!
    let mut bus55 = TestBus { port_c_in: 0x3C, ..Default::default() };
    bus55.load(
        0,
        &[
            op_movlw(0x0F), // RC7..4 output, RC3..0 input
            op_tris(7),
            op_movlw(0xA5),
            op_movwf(reg::PORTC),   // Drives 0xA0 on output pins
            op_movf(reg::PORTC, W), // Reads 0xA0 (latch) | 0x0C (input pins) = 0xAC
        ],
    );
    let mut cpu55 = new_at_zero(Variant::Pic16c55);
    for _ in 0..5 {
        cpu55.step(&mut bus55);
    }
    assert_eq!(cpu55.port_c, 0xA5);
    assert_eq!(cpu55.port_c_output(), 0xA0);
    assert_eq!(bus55.port_c_writes, vec![0x00, 0xA0]);
    assert_eq!(cpu55.w, 0xAC);
}

#[test]
fn port_a_and_b_tris_masks_and_rmw_behavior() {
    // Upper 4 bits must be masked off on Port A reads.
    let mut bus = TestBus { port_a_in: 0xFF, port_b_in: 0xC3, ..Default::default() };
    bus.load(
        0,
        &[
            // Before TRIS (all inputs): writing PORTB updates latch only, no bus write.
            op_movlw(0x55),
            op_movwf(reg::PORTB),
            // Set TRISB = 0xF0 (RB7..4 inputs, RB3..0 outputs): outputs 0x05 immediately.
            op_movlw(0xF0),
            op_tris(6),
            // RMW: BSF PORTB, 1 reads pins (0xC0 | 0x05 = 0xC5), sets bit 1 -> 0xC7 latch,
            // drives 0x07 on output pins!
            op_bsf(reg::PORTB, 1),
            // Port A: TRISA = 0x03 (RA3:2 output, RA1:0 input), write 0xFF -> drives 0x0C.
            op_movlw(0x03),
            op_tris(5),
            op_movlw(0xFF),
            op_movwf(reg::PORTA),
            // Read PORTA: output bits (RA3:2) = 11, input bits (RA1:0) = 11, upper 4 bits = 0.
            op_movf(reg::PORTA, W),
        ],
    );

    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.step(&mut bus); // MOVLW 0x55
    cpu.step(&mut bus); // MOVWF PORTB
    assert_eq!(cpu.port_b, 0x55);
    assert!(bus.port_b_writes.is_empty(), "all-input port must not drive bus");

    cpu.step(&mut bus); // MOVLW 0xF0
    cpu.step(&mut bus); // TRIS 6
    assert_eq!(bus.port_b_writes, vec![0x05]);

    cpu.step(&mut bus); // BSF PORTB, 1 (RMW!)
    assert_eq!(cpu.port_b, 0xC7);
    assert_eq!(bus.port_b_writes, vec![0x05, 0x07]);

    for _ in 0..5 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.port_a, 0x0F);
    assert_eq!(cpu.port_a_output(), 0x0C);
    assert_eq!(bus.port_a_writes, vec![0x00, 0x0C]);
    assert_eq!(cpu.w, 0x0F);
}

#[test]
fn tmr0_internal_clock_prescaler_and_two_cycle_inhibit() {
    let mut bus = TestBus::default();
    // T0CS = 0 (internal), PSA = 1 (prescaler on WDT -> TMR0 is 1:1).
    bus.load(
        0,
        &[
            op_movlw(option::PSA), // 0: OPTION = 0x08 (T0CS=0, PSA=1 -> 1:1)
            op_option(),           // 1: cycle 2 ends -> TMR0 increments 0 -> 1
            op_movlw(0x10),        // 2: cycle 3 ends -> TMR0 increments 1 -> 2
            op_movwf(reg::TMR0),   // 3: writes TMR0 = 0x10, inhibit = 2
            op_movf(reg::TMR0, W), // 4: reads 0x10; end of cycle inhibit 2 -> 1
            op_movf(reg::TMR0, W), // 5: reads 0x10; end of cycle inhibit 1 -> 0
            op_nop(),              // 6: end of cycle TMR0 increments 0x10 -> 0x11
            op_movf(reg::TMR0, W), // 7: reads 0x11; end of cycle TMR0 increments 0x11 -> 0x12
        ],
    );

    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.step(&mut bus); // MOVLW
    cpu.step(&mut bus); // OPTION -> T0CS=0 now active, ticks 0 -> 1
    assert_eq!(cpu.tmr0, 1);

    cpu.step(&mut bus); // MOVLW 0x10 -> ticks 1 -> 2
    assert_eq!(cpu.tmr0, 2);

    cpu.step(&mut bus); // MOVWF TMR0 -> TMR0 = 0x10, inhibit = 2
    assert_eq!(cpu.tmr0, 0x10);
    assert_eq!(cpu.tmr0_inhibit(), 2);

    cpu.step(&mut bus); // Inhibit cycle 1
    assert_eq!(cpu.w, 0x10);
    assert_eq!(cpu.tmr0, 0x10);
    assert_eq!(cpu.tmr0_inhibit(), 1);

    cpu.step(&mut bus); // Inhibit cycle 2
    assert_eq!(cpu.w, 0x10);
    assert_eq!(cpu.tmr0, 0x10);
    assert_eq!(cpu.tmr0_inhibit(), 0);

    cpu.step(&mut bus); // First uninhibited cycle -> 0x11
    assert_eq!(cpu.tmr0, 0x11);

    cpu.step(&mut bus); // Reads 0x11, then ticks to 0x12
    assert_eq!(cpu.w, 0x11);
    assert_eq!(cpu.tmr0, 0x12);
}

#[test]
fn tmr0_prescaler_rates_and_clear_on_write() {
    let mut bus = TestBus::default();
    // T0CS = 0, PSA = 0 (prescaler on TMR0), PS = 001 (1:4).
    bus.load(
        0,
        &[
            op_movlw(0x01),     // 0: T0CS=0, PSA=0, PS=001 (1:4)
            op_option(),        // 1: prescaler ticks 0 -> 1
            op_nop(),           // 2: prescaler 1 -> 2
            op_nop(),           // 3: prescaler 2 -> 3
            op_nop(),           // 4: prescaler 3 -> 0, TMR0 0 -> 1
            op_nop(),           // 5: prescaler 0 -> 1
            op_clrf(reg::TMR0), // 6: clears TMR0 AND clears prescaler (1 -> 0), inhibit = 2
            op_nop(),           // 7: inhibit 2 -> 1 (prescaler stays 0)
            op_nop(),           // 8: inhibit 1 -> 0 (prescaler stays 0)
            op_nop(),           // 9: prescaler 0 -> 1
            op_nop(),           // 10: prescaler 1 -> 2
            op_nop(),           // 11: prescaler 2 -> 3
            op_nop(),           // 12: prescaler 3 -> 0, TMR0 0 -> 1
        ],
    );

    let mut cpu = new_at_zero(Variant::Pic16c54);
    for _ in 0..5 {
        cpu.step(&mut bus);
    }
    assert_eq!((cpu.tmr0, cpu.prescaler), (1, 0));

    cpu.step(&mut bus); // prescaler = 1
    assert_eq!(cpu.prescaler, 1);

    cpu.step(&mut bus); // CLRF TMR0 -> clears prescaler, inhibit = 2
    assert_eq!((cpu.tmr0, cpu.prescaler, cpu.tmr0_inhibit()), (0, 0, 2));

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!((cpu.tmr0, cpu.prescaler, cpu.tmr0_inhibit()), (0, 0, 0));

    for _ in 0..3 {
        cpu.step(&mut bus);
    }
    assert_eq!((cpu.tmr0, cpu.prescaler), (0, 3));

    cpu.step(&mut bus);
    assert_eq!((cpu.tmr0, cpu.prescaler), (1, 0));

    // Also test maximum 1:256 prescaler (PS = 111) to verify no u8 wrap bug.
    let mut cpu2 = new_at_zero(Variant::Pic16c54);
    cpu2.option = 0x07; // T0CS=0, PSA=0, PS=111 (1:256)
    let mut nop_bus = TestBus::default();
    cpu2.run(&mut nop_bus, 255);
    assert_eq!((cpu2.tmr0, cpu2.prescaler), (0, 255));
    cpu2.step(&mut nop_bus);
    assert_eq!((cpu2.tmr0, cpu2.prescaler), (1, 0));
}

#[test]
fn tmr0_external_t0cki_rising_and_falling_edges() {
    // Push-style via Cpu::set_t0cki
    let mut cpu = new_at_zero(Variant::Pic16c54);
    // T0CS = 1 (external), T0SE = 0 (rising), PSA = 1 (1:1).
    cpu.option = option::T0CS | option::PSA;
    cpu.set_t0cki(false);
    assert_eq!(cpu.tmr0, 0);
    cpu.set_t0cki(true); // rising -> +1
    assert_eq!(cpu.tmr0, 1);
    cpu.set_t0cki(false); // falling -> ignored
    assert_eq!(cpu.tmr0, 1);
    cpu.set_t0cki(true); // rising -> +1
    assert_eq!(cpu.tmr0, 2);

    // Switch to falling edge (T0SE = 1) with 1:2 prescaler (PSA = 0, PS = 000).
    cpu.option = option::T0CS | option::T0SE;
    cpu.prescaler = 0;
    cpu.set_t0cki(false); // falling #1 -> prescaler = 1
    assert_eq!((cpu.tmr0, cpu.prescaler), (2, 1));
    cpu.set_t0cki(true); // rising -> ignored
    assert_eq!((cpu.tmr0, cpu.prescaler), (2, 1));
    cpu.set_t0cki(false); // falling #2 -> TMR0 = 3, prescaler = 0
    assert_eq!((cpu.tmr0, cpu.prescaler), (3, 0));

    // Pull-style via Bus::read_t0cki
    let mut bus =
        TestBus { t0cki_seq: vec![false, true, false, true, false], ..Default::default() };
    let mut cpu_pull = new_at_zero(Variant::Pic16c54);
    cpu_pull.option = option::T0CS | option::PSA; // rising edge, 1:1
    cpu_pull.run(&mut bus, 5);
    assert_eq!(cpu_pull.tmr0, 2);
}

#[test]
fn wdt_clrwdt_sleep_and_wakeup_resets() {
    // 1. WDT normal timeout with 1:2 prescaler (PSA=1, PS=001) and CLRWDT.
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_movlw(option::PSA | 0x01), // 0: PSA=1, PS=001 (WDT 1:2)
            op_option(),                  // 1
            op_nop(),                     // 2
            op_clrwdt(),                  // 3: clears WDT & prescaler, sets /TO=1, /PD=1
            op_goto(4),                   // 4: spin until WDT reset
        ],
    );
    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.set_wdt_enabled(true);
    cpu.set_wdt_period(5);

    cpu.step(&mut bus); // MOVLW (wdt=1)
    cpu.step(&mut bus); // OPTION (wdt=2)
    cpu.step(&mut bus); // NOP (wdt=3)
    cpu.step(&mut bus); // CLRWDT -> resets wdt=0, prescaler=0
    assert_eq!(cpu.wdt_counter(), 0);
    assert_eq!(cpu.prescaler, 0);
    assert_eq!(cpu.status & (status::NOT_TO | status::NOT_PD), status::NOT_TO | status::NOT_PD);

    // WDT period = 5, prescaler 1:2 -> timeout after 10 cycles.
    // GOTO 4 takes 2 cycles per step -> 5 steps = 10 cycles.
    for _ in 0..4 {
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 4);
    }
    cpu.step(&mut bus); // 10th cycle triggers WDT timeout!
    assert_eq!(cpu.pc, Variant::Pic16c54.reset_vector());
    assert_eq!(cpu.status & status::NOT_TO, 0, "WDT timeout clears /TO");
    assert_ne!(cpu.status & status::NOT_PD, 0, "Normal WDT timeout preserves /PD=1");
    assert_eq!(cpu.option, option::MASK);

    // 2. SLEEP followed by WDT wake-up reset.
    let mut bus2 = TestBus::default();
    bus2.load(
        0,
        &[
            op_movlw(option::PSA), // PSA=1, PS=000 (WDT 1:1)
            op_option(),
            op_sleep(),
            op_movlw(0xFF), // must NOT execute during sleep
        ],
    );
    let mut cpu2 = new_at_zero(Variant::Pic16c54);
    cpu2.set_wdt_enabled(true);
    cpu2.set_wdt_period(4);

    cpu2.step(&mut bus2);
    cpu2.step(&mut bus2);
    cpu2.step(&mut bus2); // SLEEP
    assert!(cpu2.sleeping);
    assert_eq!(cpu2.status & (status::NOT_TO | status::NOT_PD), status::NOT_TO);
    assert_eq!(cpu2.wdt_counter(), 0);

    for _ in 0..3 {
        assert_eq!(cpu2.step(&mut bus2), 1);
        assert!(cpu2.sleeping);
    }
    assert_eq!(cpu2.step(&mut bus2), 1); // 4th sleep cycle -> WDT wake-up reset!
    assert!(!cpu2.sleeping);
    assert_eq!(cpu2.pc, Variant::Pic16c54.reset_vector());
    assert_eq!(
        cpu2.status & (status::NOT_TO | status::NOT_PD),
        0,
        "WDT wake-up from SLEEP clears both /TO and /PD"
    );

    // 3. SLEEP followed by /MCLR reset().
    let mut bus3 = TestBus::default();
    bus3.rom[0] = op_sleep();
    let mut cpu3 = new_at_zero(Variant::Pic16c54);
    cpu3.step(&mut bus3);
    assert!(cpu3.sleeping);
    cpu3.reset();
    assert!(!cpu3.sleeping);
    assert_eq!(cpu3.pc, Variant::Pic16c54.reset_vector());
    assert_eq!(
        cpu3.status & (status::NOT_TO | status::NOT_PD),
        status::NOT_TO,
        "/MCLR wake-up from SLEEP leaves /TO=1 and /PD=0"
    );
}

#[test]
fn indirect_loop_fills_ram_and_run_matches_step() {
    // Program: fill RAM 0x10..=0x17 with values 8, 7, ..., 1 using FSR/INDF + DECFSZ.
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_movlw(0x10),     // 0: start ptr = 0x10
            op_movwf(reg::FSR), // 1
            op_movlw(8),        // 2: count = 8
            op_movwf(0x08),     // 3: ram[0x08] = count
            // loop (addr 4):
            op_movf(0x08, W),     // 4: W = count
            op_movwf(reg::INDF),  // 5: *FSR = W
            op_incf(reg::FSR, F), // 6: FSR++
            op_decfsz(0x08, F),   // 7: if --count == 0 skip GOTO
            op_goto(4),           // 8: loop
            op_goto(9),           // 9: done halt loop
        ],
    );

    let mut cpu_step = new_at_zero(Variant::Pic16c56);
    while cpu_step.pc != 9 {
        cpu_step.step(&mut bus);
    }
    let total_cycles = cpu_step.cycles();

    for i in 0..8u8 {
        assert_eq!(cpu_step.read_ram(0x10 + i), 8 - i);
    }

    // Verify Cpu::run reaches the exact same state at total_cycles.
    let mut cpu_run = new_at_zero(Variant::Pic16c56);
    cpu_run.run(&mut bus, total_cycles);
    assert_eq!(cpu_step, cpu_run);
}

#[test]
fn indirect_access_to_sfrs_pcl_tmr0_and_portb() {
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            // Indirect write to TMR0 via INDF sets 2-cycle inhibit and clears prescaler.
            op_movlw(0x00),      // 0: T0CS=0, PSA=0, PS=000 (1:2)
            op_option(),         // 1: prescaler ticks 0 -> 1
            op_movlw(reg::TMR0), // 2: prescaler 1 -> 0, TMR0 -> 1
            op_movwf(reg::FSR),  // 3: FSR = 0xE1; prescaler 0 -> 1
            op_movlw(0x42),      // 4: prescaler 1 -> 0, TMR0 -> 2
            op_movwf(reg::INDF), // 5: writes TMR0 = 0x42, clears prescaler, inhibit = 2
            // Indirect write to PORTB via INDF
            op_movlw(0x00),       // 6: inhibit 2 -> 1
            op_tris(6),           // 7: inhibit 1 -> 0, PORTB output enabled
            op_movlw(reg::PORTB), // 8: prescaler 0 -> 1
            op_movwf(reg::FSR),   // 9: FSR = 0xE6
            op_movlw(0x9A),       // 10
            op_movwf(reg::INDF),  // 11: writes PORTB = 0x9A
            // Indirect write to PCL via INDF jumps and takes 2 cycles.
            op_movlw(reg::PCL),  // 12
            op_movwf(reg::FSR),  // 13
            op_movlw(0x50),      // 14
            op_movwf(reg::INDF), // 15: writes PCL = 0x50 -> PC = 0x050 (2 cycles!)
        ],
    );

    let mut cpu = new_at_zero(Variant::Pic16c54);
    for _ in 0..6 {
        cpu.step(&mut bus);
    }
    assert_eq!((cpu.tmr0, cpu.prescaler, cpu.tmr0_inhibit()), (0x42, 0, 2));

    for _ in 0..6 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.port_b, 0x9A);
    assert_eq!(bus.port_b_writes, vec![0x00, 0x9A]);

    cpu.step(&mut bus); // MOVLW PCL
    cpu.step(&mut bus); // MOVWF FSR
    cpu.step(&mut bus); // MOVLW 0x50
    assert_eq!(cpu.step(&mut bus), 2); // MOVWF INDF -> writes PCL (2 cycles!)
    assert_eq!(cpu.pc, 0x050);
}

#[test]
fn incfsz_tmr0_skip_consumes_one_inhibit_cycle_during_skip() {
    let mut bus = TestBus::default();
    bus.load(
        0,
        &[
            op_movlw(option::PSA),   // 0: T0CS=0, PSA=1 (1:1)
            op_option(),             // 1
            op_movlw(0xFF),          // 2
            op_movwf(reg::TMR0),     // 3: TMR0 = 0xFF, inhibit = 2
            op_incfsz(reg::TMR0, F), // 4: TMR0 -> 0x00, skip! cyc1 sets inhibit=2, cyc2 -> inhibit=1
            op_movlw(0xEE),          // 5: SKIPPED
            op_nop(),                // 6: inhibit 1 -> 0 (TMR0 stays 0x00)
            op_nop(),                // 7: uninhibited -> TMR0 increments 0x00 -> 0x01
        ],
    );

    let mut cpu = new_at_zero(Variant::Pic16c54);
    for _ in 0..4 {
        cpu.step(&mut bus);
    }
    assert_eq!((cpu.tmr0, cpu.tmr0_inhibit()), (0xFF, 2));

    assert_eq!(cpu.step(&mut bus), 2); // INCFSZ TMR0, F (skips addr 5)
    assert_eq!((cpu.pc, cpu.tmr0, cpu.tmr0_inhibit()), (6, 0x00, 1));

    assert_eq!(cpu.step(&mut bus), 1); // NOP (inhibit 1 -> 0)
    assert_eq!((cpu.tmr0, cpu.tmr0_inhibit()), (0x00, 0));

    assert_eq!(cpu.step(&mut bus), 1); // NOP (TMR0 -> 1)
    assert_eq!(cpu.tmr0, 0x01);
}

#[test]
fn pic16c56_page_crossing_and_pic16c58_73b_ram() {
    // PIC16C56: 1024 words (0x000..=0x3FF). Sequential PC crosses 0x1FF -> 0x200 without wrap.
    let mut bus56 = TestBus::default();
    bus56.rom[0x1FF] = op_nop();
    bus56.rom[0x200] = op_bsf(reg::STATUS, 5); // PA0 = 1
    bus56.rom[0x201] = op_bsf(reg::STATUS, 6); // PA1 = 1 (ignored by 10-bit PC mask)
    bus56.rom[0x202] = op_goto(0x015); // PC -> 0x215
    let mut cpu56 = Cpu::new(Variant::Pic16c56);
    cpu56.pc = 0x1FF;
    assert_eq!(cpu56.step(&mut bus56), 1);
    assert_eq!(cpu56.pc, 0x200);
    cpu56.step(&mut bus56);
    cpu56.step(&mut bus56);
    assert_eq!(cpu56.step(&mut bus56), 2);
    assert_eq!(cpu56.pc, 0x215);

    // PIC16C58: 73 bytes RAM (0x07 is global GPR, no Port C, 4 banks of 16 bytes at 0x10..=0x1F).
    let mut bus58 = TestBus::default();
    bus58.load(
        0,
        &[
            op_movlw(0x60), // Bank 3
            op_movwf(reg::FSR),
            op_movlw(0x73),
            op_movwf(0x07), // Global GPR 0x07 (not Port C!)
            op_movlw(0x3F),
            op_movwf(0x1F), // Bank 3 top byte (0x7F)
            op_tris(7),     // Ignored on PIC16C58
        ],
    );
    let mut cpu58 = new_at_zero(Variant::Pic16c58);
    for _ in 0..7 {
        cpu58.step(&mut bus58);
    }
    assert_eq!(cpu58.read_ram(0x07), 0x73);
    assert_eq!(cpu58.read_ram(0x67), 0x73); // Mirrored across banks
    assert_eq!(cpu58.read_ram(0x7F), 0x3F);
    assert_eq!(cpu58.read_ram(0x1F), 0x00); // Bank 0 untouched
    assert!(bus58.port_c_writes.is_empty());
}

#[test]
fn reset_vs_power_on_reset_and_unimplemented_opcodes() {
    let mut bus = TestBus::default();
    // Upper bits (> 12-bit) in ROM words must be masked off; 0x001 and 0x01F act as NOP.
    bus.load(0, &[0xF001, 0xA01F, 0xF000 | op_movlw(0x55)]);
    let mut cpu = new_at_zero(Variant::Pic16c54);
    cpu.write_ram(0x08, 0xAB);
    cpu.status = status::PA0 | status::NOT_TO | status::C; // /TO=1, /PD=0, PA0=1, C=1

    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.w, 0x55);

    // Normal /MCLR reset clears PA2:PA0, resets PC/OPTION/TRIS, preserves RAM, W, /TO, /PD, cycles.
    let saved_cycles = cpu.cycles();
    cpu.reset();
    assert_eq!(cpu.pc, Variant::Pic16c54.reset_vector());
    assert_eq!(cpu.status, status::NOT_TO | status::C);
    assert_eq!(cpu.read_ram(0x08), 0xAB);
    assert_eq!(cpu.w, 0x55);
    assert_eq!(cpu.cycles(), saved_cycles);

    // Power-on reset clears RAM and W, restores /TO=1 and /PD=1, preserves cycles & variant.
    cpu.power_on_reset();
    assert_eq!(cpu.pc, Variant::Pic16c54.reset_vector());
    assert_eq!(cpu.status, status::NOT_TO | status::NOT_PD);
    assert_eq!(cpu.read_ram(0x08), 0x00);
    assert_eq!(cpu.w, 0x00);
    assert_eq!(cpu.cycles(), saved_cycles);
}
