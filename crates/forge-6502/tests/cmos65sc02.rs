//! Tests for `Variant::Cmos65sc02` (Atari Lynx's Mikey 65SC02 core).

use forge_6502::flag::{C, D, I, N, V, Z};
use forge_6502::{Bus, Cpu, Variant};
use forge_state::{StateIo, Stateful};

struct Ram {
    mem: [u8; 0x10000],
    writes: Vec<(u16, u8)>,
    irq: bool,
}

impl Ram {
    fn new(code: &[u8]) -> Self {
        let mut mem = [0u8; 0x10000];
        mem[0x0200..0x0200 + code.len()].copy_from_slice(code);
        mem[0xFFFC] = 0x00;
        mem[0xFFFD] = 0x02;
        Self { mem, writes: Vec::new(), irq: false }
    }
}

impl Bus for Ram {
    fn read(&mut self, address: u16) -> u8 {
        self.mem[usize::from(address)]
    }
    fn write(&mut self, address: u16, value: u8) {
        self.writes.push((address, value));
        self.mem[usize::from(address)] = value;
    }
    fn irq(&mut self) -> bool {
        self.irq
    }
}

fn boot(ram: &mut Ram) -> Cpu {
    let mut cpu = Cpu::new(Variant::Cmos65sc02);
    cpu.step(ram); // reset -> $0200
    assert_eq!(cpu.pc, 0x0200);
    cpu
}

#[test]
fn cmos_bra_phx_plx_phy_ply_inc_dec_a_stz() {
    // INC A, DEC A, LDX #$42, PHX, LDY #$77, PHY, LDX #$00, LDY #$00,
    // PLY, PLX, STZ $10, STZ $10,X, STZ $0400, STZ $0400,X, BRA +2, BRK, BRK, LDA #$99
    let code = [
        0x1A, // INC A (A=1)
        0x1A, // INC A (A=2)
        0x3A, // DEC A (A=1)
        0xA2, 0x42, // LDX #$42
        0xDA, // PHX
        0xA0, 0x77, // LDY #$77
        0x5A, // PHY
        0xA2, 0x00, // LDX #$00
        0xA0, 0x00, // LDY #$00
        0x7A, // PLY (Y=$77)
        0xFA, // PLX (X=$42)
        0x64, 0x10, // STZ $10
        0x74, 0x10, // STZ $10,X -> $52
        0x9C, 0x00, 0x04, // STZ $0400
        0x9E, 0x00, 0x04, // STZ $0400,X -> $0442
        0x80, 0x02, // BRA +2
        0x00, 0x00, // skipped
        0xA9, 0x99, // LDA #$99
    ];
    let mut ram = Ram::new(&code);
    ram.mem[0x0010] = 0xAA;
    ram.mem[0x0052] = 0xBB;
    ram.mem[0x0400] = 0xCC;
    ram.mem[0x0442] = 0xDD;
    let mut cpu = boot(&mut ram);
    for _ in 0..17 {
        cpu.step(&mut ram);
    }
    assert_eq!(cpu.a, 0x99);
    assert_eq!(cpu.x, 0x42);
    assert_eq!(cpu.y, 0x77);
    assert_eq!(ram.mem[0x0010], 0);
    assert_eq!(ram.mem[0x0052], 0);
    assert_eq!(ram.mem[0x0400], 0);
    assert_eq!(ram.mem[0x0442], 0);
}

#[test]
fn cmos_tsb_trb_bit_imm_and_zp_indirect() {
    // LDA #$0F, TSB $20, TRB $21, BIT #$C0 (must keep N=0, V=0!), LDA ($30), STA ($32)
    let code = [
        0xA9, 0x0F, // LDA #$0F
        0x04, 0x20, // TSB $20
        0x14, 0x21, // TRB $21
        0x89, 0xC0, // BIT #$C0 -> Z=1, N/V untouched
        0xB2, 0x30, // LDA ($30)
        0x92, 0x32, // STA ($32)
    ];
    let mut ram = Ram::new(&code);
    ram.mem[0x20] = 0xF0;
    ram.mem[0x21] = 0x3F;
    ram.mem[0x30] = 0x00;
    ram.mem[0x31] = 0x05;
    ram.mem[0x0500] = 0x5A;
    ram.mem[0x32] = 0x10;
    ram.mem[0x33] = 0x05;
    let mut cpu = boot(&mut ram);
    cpu.step(&mut ram); // LDA #$0F
    cpu.step(&mut ram); // TSB $20
    assert_eq!(ram.mem[0x20], 0xFF);
    assert_ne!(cpu.p & Z, 0); // 0x0F & 0xF0 == 0
    cpu.step(&mut ram); // TRB $21
    assert_eq!(ram.mem[0x21], 0x30);
    assert_eq!(cpu.p & Z, 0); // 0x0F & 0x3F != 0
    cpu.p &= !(N | V);
    cpu.step(&mut ram); // BIT #$C0
    assert_ne!(cpu.p & Z, 0);
    assert_eq!(cpu.p & (N | V), 0); // BIT #imm does NOT alter N or V
    cpu.step(&mut ram); // LDA ($30)
    assert_eq!(cpu.a, 0x5A);
    cpu.step(&mut ram); // STA ($32)
    assert_eq!(ram.mem[0x0510], 0x5A);
}

#[test]
fn cmos_rmw_does_not_perform_dummy_write() {
    let mut ram = Ram::new(&[0xEE, 0x00, 0x05]); // INC $0500
    ram.mem[0x0500] = 0x10;
    let mut cpu = boot(&mut ram);
    ram.writes.clear();
    cpu.step(&mut ram);
    assert_eq!(ram.writes, vec![(0x0500, 0x11)]);
}

#[test]
fn cmos_jmp_indirect_page_cross_and_jmp_indirect_x() {
    let mut ram = Ram::new(&[0x6C, 0xFF, 0x03]); // JMP ($03FF)
    ram.mem[0x03FF] = 0x34;
    ram.mem[0x0400] = 0x12; // CMOS reads $0400, NOT $0300
    ram.mem[0x0300] = 0x99;
    let mut cpu = boot(&mut ram);
    let c0 = cpu.cycles();
    cpu.step(&mut ram);
    assert_eq!(cpu.pc, 0x1234);
    assert_eq!(cpu.cycles() - c0, 6);

    // JMP ($0500,X)
    let mut ram2 = Ram::new(&[0xA2, 0x04, 0x7C, 0x00, 0x05]);
    ram2.mem[0x0504] = 0x78;
    ram2.mem[0x0505] = 0x56;
    let mut cpu2 = boot(&mut ram2);
    cpu2.step(&mut ram2); // LDX #$04
    let c1 = cpu2.cycles();
    cpu2.step(&mut ram2); // JMP ($0500,X)
    assert_eq!(cpu2.pc, 0x5678);
    assert_eq!(cpu2.cycles() - c1, 6);
}

#[test]
fn cmos_decimal_mode_sets_adjusted_nz_and_adds_one_cycle() {
    // SED, CLC, LDA #$99, ADC #$01 -> A=$00, C=1, Z=1, N=0, 3 cycles (2+1)
    let mut ram = Ram::new(&[0xF8, 0x18, 0xA9, 0x99, 0x69, 0x01, 0xE9, 0x01]);
    let mut cpu = boot(&mut ram);
    cpu.step(&mut ram); // SED
    cpu.step(&mut ram); // CLC
    cpu.step(&mut ram); // LDA #$99
    let c0 = cpu.cycles();
    cpu.step(&mut ram); // ADC #$01
    assert_eq!(cpu.cycles() - c0, 3);
    assert_eq!(cpu.a, 0x00);
    assert_ne!(cpu.p & C, 0);
    assert_ne!(cpu.p & Z, 0);
    assert_eq!(cpu.p & N, 0);

    // SBC #$01 with C=1 -> $00 - $01 = $99, C=0, Z=0, N=1, 3 cycles
    let c1 = cpu.cycles();
    cpu.step(&mut ram);
    assert_eq!(cpu.cycles() - c1, 3);
    assert_eq!(cpu.a, 0x99);
    assert_eq!(cpu.p & C, 0);
    assert_eq!(cpu.p & Z, 0);
    assert_ne!(cpu.p & N, 0);
}

#[test]
fn cmos_brk_and_irq_clear_decimal_flag() {
    let mut ram = Ram::new(&[0xF8, 0x00, 0xEA]); // SED, BRK
    ram.mem[0xFFFE] = 0x00;
    ram.mem[0xFFFF] = 0x03;
    let mut cpu = boot(&mut ram);
    cpu.step(&mut ram); // SED
    assert_ne!(cpu.p & D, 0);
    cpu.step(&mut ram); // BRK
    assert_eq!(cpu.pc, 0x0300);
    assert_eq!(cpu.p & D, 0);
    assert_ne!(cpu.p & I, 0);
    // Pushed P on stack must still have D set
    let pushed_p = ram.mem[0x0100 + usize::from(cpu.s.wrapping_add(1))];
    assert_ne!(pushed_p & D, 0);
}

#[test]
fn cmos_undefined_opcodes_are_nops_not_jams_and_state_round_trips() {
    // 1-byte 1-cycle NOP ($03), 2-byte 2-cycle NOP ($02), 3-byte 8-cycle NOP ($5C), LDA #$55
    let mut ram = Ram::new(&[0x03, 0x02, 0xFF, 0x5C, 0x11, 0x22, 0xA9, 0x55]);
    let mut cpu = boot(&mut ram);
    let c0 = cpu.cycles();
    cpu.step(&mut ram);
    assert_eq!(cpu.cycles() - c0, 1);
    assert!(!cpu.halted());
    let c1 = cpu.cycles();
    cpu.step(&mut ram);
    assert_eq!(cpu.cycles() - c1, 2);
    let c2 = cpu.cycles();
    cpu.step(&mut ram);
    assert_eq!(cpu.cycles() - c2, 8);
    cpu.step(&mut ram);
    assert_eq!(cpu.a, 0x55);

    // State round-trip preserves Variant::Cmos65sc02
    let mut io = StateIo::save();
    cpu.state(&mut io);
    assert!(io.failed().is_none());
    let bytes = io.into_bytes();

    let mut loaded = Cpu::new(Variant::Ricoh2A03);
    let mut io = StateIo::load(bytes);
    loaded.state(&mut io);
    assert!(io.failed().is_none());
    assert_eq!(loaded.variant(), Variant::Cmos65sc02);
    assert_eq!(loaded, cpu);
}
