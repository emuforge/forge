use forge_state::{StateIo, Stateful};

use crate::decrypt::{
    BankedTableDecryptor, BitPermutationDecryptor, DecryptorConfig, FnDecryptor, IdentityDecryptor,
    OpcodeDecryptor, TableDecryptor, XorDecryptor, apply_bit_permutation, invert_bit_map,
    swap_pair_map,
};
use crate::{
    Bus, Config, Cpu, CustomOpAction, IllegalPolicy, TrapAction, TrapInfo, Variant, flag, vector,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessKind {
    FetchOpcode,
    FetchOperand,
    Read,
    Write,
    ReadIo,
    WriteIo,
    Vbl,
    Idle,
}

struct TestBus {
    mem: [u8; 0x10000],
    io_ports: [u8; 0x10000],
    log: Vec<(AccessKind, u16, u8)>,
    nmi_asserted: bool,
    irq_asserted: bool,
    nmi_on_cycle: Option<usize>,
    vbl_should_wait: bool,
    vbl_ready_flag: bool,
    vbl_calls: Vec<(u16, u8)>,
    custom_handler: Option<fn(TrapInfo) -> CustomOpAction>,
    illegal_handler: Option<fn(TrapInfo) -> TrapAction>,
    seen_traps: Vec<TrapInfo>,
    cycle_count: usize,
}

impl TestBus {
    fn new() -> Self {
        Self {
            mem: [0; 0x10000],
            io_ports: [0xFF; 0x10000],
            log: Vec::new(),
            nmi_asserted: false,
            irq_asserted: false,
            nmi_on_cycle: None,
            vbl_should_wait: false,
            vbl_ready_flag: true,
            vbl_calls: Vec::new(),
            custom_handler: None,
            illegal_handler: None,
            seen_traps: Vec::new(),
            cycle_count: 0,
        }
    }

    fn set_vec(&mut self, vec: u16, target: u16) {
        let [lo, hi] = target.to_le_bytes();
        self.mem[usize::from(vec)] = lo;
        self.mem[usize::from(vec.wrapping_add(1))] = hi;
    }

    fn load(&mut self, addr: u16, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            self.mem[usize::from(addr.wrapping_add(i as u16))] = b;
        }
    }

    fn load_encrypted_opcodes(
        &mut self,
        addr: u16,
        bytes: &[u8],
        opcode_offsets: &[usize],
        enc: impl Fn(u16, u8) -> u8,
    ) {
        for (i, &b) in bytes.iter().enumerate() {
            let a = addr.wrapping_add(i as u16);
            let stored = if opcode_offsets.contains(&i) { enc(a, b) } else { b };
            self.mem[usize::from(a)] = stored;
        }
    }
}

impl Bus for TestBus {
    fn read(&mut self, addr: u16) -> u8 {
        let v = self.mem[usize::from(addr)];
        self.log.push((AccessKind::Read, addr, v));
        self.cycle_count += 1;
        v
    }

    fn write(&mut self, addr: u16, value: u8) {
        self.mem[usize::from(addr)] = value;
        self.log.push((AccessKind::Write, addr, value));
        self.cycle_count += 1;
    }

    fn fetch_opcode(&mut self, addr: u16) -> u8 {
        let v = self.mem[usize::from(addr)];
        self.log.push((AccessKind::FetchOpcode, addr, v));
        self.cycle_count += 1;
        v
    }

    fn fetch_operand(&mut self, addr: u16) -> u8 {
        let v = self.mem[usize::from(addr)];
        self.log.push((AccessKind::FetchOperand, addr, v));
        self.cycle_count += 1;
        v
    }

    fn read_io(&mut self, addr: u16) -> u8 {
        let v = self.io_ports[usize::from(addr)];
        self.log.push((AccessKind::ReadIo, addr, v));
        self.cycle_count += 1;
        v
    }

    fn write_io(&mut self, addr: u16, value: u8) {
        self.io_ports[usize::from(addr)] = value;
        self.log.push((AccessKind::WriteIo, addr, value));
        self.cycle_count += 1;
    }

    fn vbl(&mut self, addr: u16, a: u8) -> bool {
        self.vbl_calls.push((addr, a));
        self.io_ports[usize::from(addr)] = 0;
        self.log.push((AccessKind::Vbl, addr, a));
        self.cycle_count += 1;
        self.vbl_should_wait
    }

    fn vbl_ready(&mut self) -> bool {
        self.vbl_ready_flag
    }

    fn deco_custom_op(&mut self, info: TrapInfo) -> CustomOpAction {
        self.seen_traps.push(info);
        if let Some(handler) = self.custom_handler {
            handler(info)
        } else {
            CustomOpAction::Default
        }
    }

    fn illegal_opcode(&mut self, info: TrapInfo) -> TrapAction {
        self.seen_traps.push(info);
        if let Some(handler) = self.illegal_handler { handler(info) } else { TrapAction::Default }
    }

    fn nmi(&mut self) -> bool {
        if let Some(c) = self.nmi_on_cycle { self.cycle_count >= c } else { self.nmi_asserted }
    }

    fn irq(&mut self) -> bool {
        self.irq_asserted
    }

    fn idle(&mut self) {
        self.log.push((AccessKind::Idle, 0, 0));
        self.cycle_count += 1;
    }
}

fn booted_cpu(bus: &mut TestBus, start: u16, config: Config) -> Cpu {
    bus.set_vec(vector::RESET, start);
    let mut cpu = Cpu::with_config(config);
    assert!(cpu.is_resetting());
    let cyc = cpu.step(bus);
    assert_eq!(cyc, 7);
    assert!(!cpu.is_resetting());
    bus.log.clear();
    cpu
}

#[test]
fn reset_sequence_and_power_up_state() {
    let mut bus = TestBus::new();
    bus.set_vec(vector::RESET, 0x8123);
    let mut cpu = Cpu::new();
    assert_eq!(cpu.s, 0x00);
    assert_eq!(cpu.p, flag::U | flag::I);
    assert_eq!(cpu.cycles(), 0);
    assert!(cpu.is_resetting());

    let cyc = cpu.step(&mut bus);
    assert_eq!(cyc, 7);
    assert_eq!(cpu.cycles(), 7);
    assert_eq!(cpu.pc, 0x8123);
    assert_eq!(cpu.s, 0xFD);
    assert_eq!(cpu.p, flag::U | flag::I);
    assert!(!cpu.is_resetting());
    assert!(!cpu.halted());
    assert!(!cpu.waiting_vbl());
}

#[test]
fn bus_separation_opcode_operand_data_and_rmw() {
    let mut bus = TestBus::new();
    bus.mem[0x1234] = 0x5A;
    bus.mem[0x0010] = 0x0F;
    // LDA $1234 ; STA $1235 ; INC $10
    bus.load(0x8000, &[0xAD, 0x34, 0x12, 0x8D, 0x35, 0x12, 0xE6, 0x10]);
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());

    // LDA $1234 (4 cycles)
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x5A);
    assert_eq!(
        bus.log,
        vec![
            (AccessKind::FetchOpcode, 0x8000, 0xAD),
            (AccessKind::FetchOperand, 0x8001, 0x34),
            (AccessKind::FetchOperand, 0x8002, 0x12),
            (AccessKind::Read, 0x1234, 0x5A),
        ]
    );
    bus.log.clear();

    // STA $1235 (4 cycles)
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(bus.mem[0x1235], 0x5A);
    assert_eq!(
        bus.log,
        vec![
            (AccessKind::FetchOpcode, 0x8003, 0x8D),
            (AccessKind::FetchOperand, 0x8004, 0x35),
            (AccessKind::FetchOperand, 0x8005, 0x12),
            (AccessKind::Write, 0x1235, 0x5A),
        ]
    );
    bus.log.clear();

    // INC $10 (5 cycles, including NMOS dummy write of unmodified 0x0F)
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(bus.mem[0x0010], 0x10);
    assert_eq!(
        bus.log,
        vec![
            (AccessKind::FetchOpcode, 0x8006, 0xE6),
            (AccessKind::FetchOperand, 0x8007, 0x10),
            (AccessKind::Read, 0x0010, 0x0F),
            (AccessKind::Write, 0x0010, 0x0F),
            (AccessKind::Write, 0x0010, 0x10),
        ]
    );
}

#[test]
fn addressing_modes_page_wrapping_and_crossing_penalties() {
    let mut bus = TestBus::new();
    // ZP,X wrap: $FE + X(4) = $02
    bus.mem[0x0002] = 0x33;
    // ZP,Y wrap: $FF + Y(2) = $01
    bus.mem[0x0001] = 0x77;
    // (ZP,X): base $FE + X(4) = $02 -> ptr at ($02,$03) = $2040
    bus.mem[0x0002] = 0x40;
    bus.mem[0x0003] = 0x20;
    bus.mem[0x2040] = 0xAB;
    // (ZP),Y wrap on pointer ($FF,$00) -> $30FE + Y(4) = $3102 (page cross!)
    bus.mem[0x00FF] = 0xFE;
    bus.mem[0x0000] = 0x30;
    bus.mem[0x3102] = 0xCD;
    // Abs,X without cross ($4000 + 4 = $4004) and with cross ($40FE + 4 = $4102)
    bus.mem[0x4004] = 0x11;
    bus.mem[0x4102] = 0x22;

    bus.load(
        0x8000,
        &[
            0xA2, 0x04, // LDX #$04 (2)
            0xA0, 0x02, // LDY #$02 (2)
            0xB5, 0xFE, // LDA $FE,X -> $02 -> 0x40 (4)
            0xB6, 0xFF, // LDX $FF,Y -> $01 -> 0x77 (4)
            0xA2, 0x04, // LDX #$04 (2)
            0xA1, 0xFE, // LDA ($FE,X) -> $2040 -> 0xAB (6)
            0xA0, 0x04, // LDY #$04 (2)
            0xB1, 0xFF, // LDA ($FF),Y -> $3102 -> 0xCD (6, page cross)
            0xBD, 0x00, 0x40, // LDA $4000,X -> $4004 -> 0x11 (4, no cross)
            0xBD, 0xFE, 0x40, // LDA $40FE,X -> $4102 -> 0x22 (5, cross)
        ],
    );

    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x40);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.x, 0x77);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.a, 0xAB);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.a, 0xCD);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x11);
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.a, 0x22);
}

#[test]
fn jmp_indirect_nmos_page_boundary_wrap_bug() {
    let mut bus = TestBus::new();
    bus.mem[0x20FF] = 0x34;
    bus.mem[0x2000] = 0x12; // NMOS wraps to $2000 instead of $2100
    bus.mem[0x2100] = 0x99;
    bus.load(0x8000, &[0x6C, 0xFF, 0x20]); // JMP ($20FF)

    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.pc, 0x1234);
}

#[test]
fn alu_logical_bit_compare_shifts_and_transfers() {
    let mut bus = TestBus::new();
    bus.mem[0x0010] = 0xC0; // bits 7 and 6 set
    bus.mem[0x0020] = 0x81;
    bus.load(
        0x8000,
        &[
            0xA9, 0x0F, // LDA #$0F
            0x09, 0xF0, // ORA #$F0 -> $FF (N=1, Z=0)
            0x29, 0x3C, // AND #$3C -> $3C
            0x49, 0xFF, // EOR #$FF -> $C3
            0x24, 0x10, // BIT $10 -> A&$C0 = $C0 != 0 -> N=1,V=1,Z=0
            0xA9, 0x01, // LDA #$01
            0x24, 0x10, // BIT $10 -> A&$C0 = 0 -> N=1,V=1,Z=1
            0x0A, // ASL A -> $02, C=0
            0x4A, // LSR A -> $01, C=0
            0x4A, // LSR A -> $00, C=1, Z=1
            0x2A, // ROL A -> $01, C=0
            0x38, // SEC
            0x6A, // ROR A -> $80, C=1, N=1
            0xAA, // TAX -> X=$80
            0xA8, // TAY -> Y=$80
            0xE8, // INX -> X=$81
            0x88, // DEY -> Y=$7F
            0xE0, 0x81, // CPX #$81 -> Z=1, C=1
            0xC0, 0x80, // CPY #$80 -> C=0, N=1 ($7F-$80=$FF)
            0x06, 0x20, // ASL $20 -> $02, C=1
            0xC6, 0x20, // DEC $20 -> $01
            0xE6, 0x20, // INC $20 -> $02
        ],
    );

    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x0F);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0xFF);
    assert_ne!(cpu.p & flag::N, 0);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x3C);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0xC3);
    cpu.step(&mut bus);
    assert_eq!(cpu.p & (flag::N | flag::V | flag::Z), flag::N | flag::V);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.p & (flag::N | flag::V | flag::Z), flag::N | flag::V | flag::Z);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x02);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x01);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x00);
    assert_eq!(cpu.p & (flag::C | flag::Z), flag::C | flag::Z);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x01);
    assert_eq!(cpu.p & flag::C, 0);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x80);
    assert_eq!(cpu.p & (flag::N | flag::C), flag::N | flag::C);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!((cpu.x, cpu.y), (0x81, 0x7F));
    cpu.step(&mut bus);
    assert_eq!(cpu.p & (flag::Z | flag::C), flag::Z | flag::C);
    cpu.step(&mut bus);
    assert_eq!(cpu.p & (flag::N | flag::C), flag::N);
    cpu.step(&mut bus);
    assert_eq!(bus.mem[0x0020], 0x02);
    assert_ne!(cpu.p & flag::C, 0);
    cpu.step(&mut bus);
    assert_eq!(bus.mem[0x0020], 0x01);
    cpu.step(&mut bus);
    assert_eq!(bus.mem[0x0020], 0x02);
}

#[test]
fn binary_adc_and_sbc_overflow_and_carry() {
    let mut bus = TestBus::new();
    bus.load(
        0x8000,
        &[
            0xD8, // CLD
            0x18, // CLC
            0xA9, 0x7F, // LDA #$7F (+127)
            0x69, 0x01, // ADC #$01 -> $80 (-128): V=1, N=1, C=0
            0x69, 0x80, // ADC #$80 -> $00: V=1, Z=1, C=1
            0xE9, 0x01, // SBC #$01 (C=1) -> $FF: C=0, N=1, V=0
            0x38, // SEC
            0xA9, 0x80, // LDA #$80 (-128)
            0xE9, 0x01, // SBC #$01 -> $7F (+127): V=1, C=1, N=0
        ],
    );
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    for _ in 0..4 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.a, 0x80);
    assert_eq!(cpu.p & (flag::V | flag::N | flag::C | flag::Z), flag::V | flag::N);

    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x00);
    assert_eq!(cpu.p & (flag::V | flag::N | flag::C | flag::Z), flag::V | flag::C | flag::Z);

    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0xFF);
    assert_eq!(cpu.p & (flag::V | flag::N | flag::C | flag::Z), flag::N);

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x7F);
    assert_eq!(cpu.p & (flag::V | flag::N | flag::C | flag::Z), flag::V | flag::C);
}

#[test]
fn bcd_decimal_mode_adc_and_sbc() {
    let mut bus = TestBus::new();
    bus.load(
        0x8000,
        &[
            0xF8, // SED
            0x18, // CLC
            0xA9, 0x12, // LDA #$12
            0x69, 0x34, // ADC #$34 -> $46, C=0
            0xA9, 0x99, // LDA #$99
            0x69, 0x01, // ADC #$01 -> $00, C=1, Z=0 (NMOS Z from binary $9A)
            0xA9, 0x58, // LDA #$58
            0x69, 0x46, // ADC #$46 (C=1) -> $05, C=1
            0x38, // SEC
            0xA9, 0x50, // LDA #$50
            0xE9, 0x05, // SBC #$05 -> $45, C=1
            0xA9, 0x00, // LDA #$00
            0xE9, 0x01, // SBC #$01 -> $99, C=0
            0x38, // SEC
            0xA9, 0x46, // LDA #$46
            0xE9, 0x12, // SBC #$12 -> $34, C=1
        ],
    );
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    for _ in 0..4 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.a, 0x46);
    assert_eq!(cpu.p & flag::C, 0);

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x00);
    assert_ne!(cpu.p & flag::C, 0);
    assert_eq!(cpu.p & flag::Z, 0); // NMOS binary sum $99+$01=$9A != 0

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x05);
    assert_ne!(cpu.p & flag::C, 0);

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x45);
    assert_ne!(cpu.p & flag::C, 0);

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x99);
    assert_eq!(cpu.p & flag::C, 0);

    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x34);
    assert_ne!(cpu.p & flag::C, 0);
}

#[test]
fn branches_cycle_counts_and_page_crossings() {
    let mut bus = TestBus::new();
    // Place branch at $80F8:
    // $80F8: SEC (2)
    // $80F9: BCC +2 (not taken: 2 cycles -> PC=$80FB)
    // $80FB: BCS +2 (taken, same page: 3 cycles -> PC=$80FF)
    // $80FF: BCS +1 (taken, crosses $8101 -> $8102, Wait: PC after fetch is $8101, same page!)
    // Better: put BCS +10 at $80FA so PC after fetch is $80FC, +10 = $8106 (page cross: 4 cycles!).
    bus.load(
        0x80F4,
        &[
            0x38, // $80F4: SEC
            0x90, 0x02, // $80F5: BCC +2 (not taken -> $80F7, 2 cyc)
            0xB0, 0x01, // $80F7: BCS +1 (taken same page -> $80FA, 3 cyc)
            0xEA, // $80F9: skipped
            0xB0, 0x0A, // $80FA: BCS +10 (taken cross page $80FC+10=$8106, 4 cyc)
        ],
    );
    let mut cpu = booted_cpu(&mut bus, 0x80F4, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 2); // SEC
    assert_eq!(cpu.step(&mut bus), 2); // BCC not taken
    assert_eq!(cpu.pc, 0x80F7);
    assert_eq!(cpu.step(&mut bus), 3); // BCS taken same page
    assert_eq!(cpu.pc, 0x80FA);
    assert_eq!(cpu.step(&mut bus), 4); // BCS taken page cross
    assert_eq!(cpu.pc, 0x8106);
}

#[test]
fn stack_jsr_rts_php_plp_and_brk_rti() {
    let mut bus = TestBus::new();
    bus.set_vec(vector::IRQ, 0x9000);
    // Main at $8000:
    // JSR $8100 ; BRK #$00 ; LDA #$99
    bus.load(0x8000, &[0x20, 0x00, 0x81, 0x00, 0x55, 0xA9, 0x99]);
    // Sub at $8100:
    // LDA #$42 ; PHA ; PHP ; LDA #$00 ; PLP ; PLA ; RTS
    bus.load(0x8100, &[0xA9, 0x42, 0x48, 0x08, 0xA9, 0x00, 0x28, 0x68, 0x60]);
    // IRQ/BRK handler at $9000:
    // LDX #$EE ; RTI
    bus.load(0x9000, &[0xA2, 0xEE, 0x40]);

    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 6); // JSR $8100
    assert_eq!(cpu.pc, 0x8100);
    assert_eq!(cpu.s, 0xFB);

    assert_eq!(cpu.step(&mut bus), 2); // LDA #$42
    assert_eq!(cpu.step(&mut bus), 3); // PHA
    assert_eq!(cpu.step(&mut bus), 3); // PHP
    // Verify pushed P has B and U set
    assert_eq!(
        bus.mem[0x0100 | usize::from(cpu.s.wrapping_add(1))] & (flag::B | flag::U),
        flag::B | flag::U
    );
    assert_eq!(cpu.step(&mut bus), 2); // LDA #$00
    assert_eq!(cpu.step(&mut bus), 4); // PLP (B cleared, U kept)
    assert_eq!(cpu.p & (flag::B | flag::U), flag::U);
    assert_eq!(cpu.step(&mut bus), 4); // PLA
    assert_eq!(cpu.a, 0x42);
    assert_eq!(cpu.step(&mut bus), 6); // RTS -> $8003
    assert_eq!(cpu.pc, 0x8003);
    assert_eq!(cpu.s, 0xFD);

    assert_eq!(cpu.step(&mut bus), 7); // BRK -> $9000 (pushes $8005, P|B|U)
    assert_eq!(cpu.pc, 0x9000);
    assert_ne!(cpu.p & flag::I, 0);
    assert_eq!(cpu.step(&mut bus), 2); // LDX #$EE
    assert_eq!(cpu.x, 0xEE);
    assert_eq!(cpu.step(&mut bus), 6); // RTI -> $8005
    assert_eq!(cpu.pc, 0x8005);
    assert_eq!(cpu.step(&mut bus), 2); // LDA #$99
    assert_eq!(cpu.a, 0x99);
}

#[test]
fn nmi_edge_detection_and_irq_cli_delay() {
    let mut bus = TestBus::new();
    bus.set_vec(vector::NMI, 0xA000);
    bus.set_vec(vector::IRQ, 0xB000);
    // Main: CLI ; NOP ; NOP
    bus.load(0x8000, &[0x58, 0xEA, 0xEA]);
    // IRQ handler: INX ; RTI
    bus.load(0xB000, &[0xE8, 0x40]);
    // NMI handler: INY ; RTI
    bus.load(0xA000, &[0xC8, 0x40]);

    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    // Assert IRQ while I=1
    bus.irq_asserted = true;
    // CLI clears I, but polls using old I=1 so IRQ must NOT fire immediately after CLI.
    assert_eq!(cpu.step(&mut bus), 2); // CLI
    assert_eq!(cpu.pc, 0x8001);
    assert_eq!(cpu.step(&mut bus), 2); // NOP runs before IRQ is taken!
    assert_eq!(cpu.pc, 0x8002);
    assert_eq!(cpu.step(&mut bus), 7); // Now IRQ sequence fires -> $B000
    assert_eq!(cpu.pc, 0xB000);
    bus.irq_asserted = false;
    cpu.step(&mut bus); // INX
    cpu.step(&mut bus); // RTI -> $8002
    assert_eq!(cpu.x, 1);
    assert_eq!(cpu.pc, 0x8002);

    // Assert NMI continuously: edge triggers exactly once.
    bus.nmi_asserted = true;
    cpu.step(&mut bus); // NOP at $8002 samples rising edge of nmi_asserted
    assert_eq!(cpu.step(&mut bus), 7); // NMI fires -> $A000
    assert_eq!(cpu.pc, 0xA000);
    cpu.step(&mut bus); // INY
    cpu.step(&mut bus); // RTI -> $8003
    assert_eq!(cpu.y, 1);
    // Still asserted -> must NOT re-trigger
    bus.load(0x8003, &[0xEA, 0xEA]);
    cpu.step(&mut bus); // NOP
    cpu.step(&mut bus); // NOP (no second NMI)
    assert_eq!(cpu.pc, 0x8005);

    // Release and re-assert -> triggers a second NMI.
    bus.nmi_asserted = false;
    bus.load(0x8005, &[0xEA, 0xEA]);
    cpu.step(&mut bus); // NOP samples nmi=false
    bus.nmi_asserted = true;
    cpu.step(&mut bus); // NOP samples nmi=true (new edge)
    assert_eq!(cpu.step(&mut bus), 7); // Second NMI!
    assert_eq!(cpu.pc, 0xA000);

    // One-shot trigger_nmi()
    cpu.step(&mut bus); // INY -> y=2
    cpu.step(&mut bus); // RTI
    bus.nmi_asserted = false;
    cpu.trigger_nmi();
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(cpu.pc, 0xA000);
}

#[test]
fn decryptor_bit_permutation_and_presets() {
    // Verify swap_pair_map and invert_bit_map across all 256 bytes
    let map = [3, 0, 7, 1, 6, 2, 5, 4];
    let inv = invert_bit_map(map);
    for b in 0u8..=255 {
        let enc = apply_bit_permutation(b, map, 0x5A);
        let dec = apply_bit_permutation(enc ^ 0x5A, inv, 0);
        assert_eq!(dec, b);
    }

    // DECO 222 swaps bits 5 and 6 (self-inverse)
    let d222 = DecryptorConfig::deco222();
    assert_eq!(d222.decrypt(0x8000, 0xA9), 0xC9); // bit 5=1, bit 6=0 -> bit 5=0, bit 6=1
    assert_eq!(d222.decrypt(0x8000, 0xC9), 0xA9);
    let tbl = d222.to_table(0x8000);
    assert_eq!(tbl[0xC9], 0xA9);

    // DECO 222 range-limited: ROM encrypted, RAM unencrypted
    let mut bus = TestBus::new();
    let cfg = Config::encrypted_6502(DecryptorConfig::deco222_range(0x8000, 0xFFFF));
    // ROM at $8000: LDA #$55 ; JMP $0200 (opcodes encrypted with bit 5/6 swap, operands raw!)
    bus.load_encrypted_opcodes(0x8000, &[0xA9, 0x55, 0x4C, 0x00, 0x02], &[0, 2], |_, op| {
        apply_bit_permutation(op, swap_pair_map(5, 6), 0)
    });
    // RAM at $0200: ADC #$10 (unencrypted!)
    bus.load(0x0200, &[0x18, 0x69, 0x10]);

    let mut cpu = booted_cpu(&mut bus, 0x8000, cfg);
    cpu.step(&mut bus); // LDA #$55 from encrypted ROM
    assert_eq!(cpu.a, 0x55);
    cpu.step(&mut bus); // JMP $0200
    assert_eq!(cpu.pc, 0x0200);
    cpu.step(&mut bus); // CLC from unencrypted RAM
    cpu.step(&mut bus); // ADC #$10 from unencrypted RAM
    assert_eq!(cpu.a, 0x65);
}

#[test]
fn decryptor_traits_table_banked_xor_and_closure() {
    // IdentityDecryptor
    assert_eq!(IdentityDecryptor.decrypt(0x1234, 0xA9), 0xA9);

    // XorDecryptor with range
    let xor = XorDecryptor::with_range(0xA5, 0x8000, 0x8FFF);
    assert_eq!(xor.decrypt(0x8000, 0xA9 ^ 0xA5), 0xA9);
    assert_eq!(xor.decrypt(0x9000, 0xA9), 0xA9);

    // BitPermutationDecryptor
    let bp = BitPermutationDecryptor::swap_bits(5, 6);
    assert_eq!(bp.decrypt(0x0000, 0xC9), 0xA9);
    assert_eq!(bp.table()[0xC9], 0xA9);

    // DECO C10707 & Pocket Gal presets
    let c107 = DecryptorConfig::deco_c10707(0x20);
    assert_eq!(c107.decrypt(0x8000, 0xC9 ^ 0x40), 0xA9); // swap(5,6) moves xor bit 6 -> bit 5
    let pgal = DecryptorConfig::deco_pocket_gal(0x00);
    assert_eq!(
        pgal.decrypt(0x8000, apply_bit_permutation(0xA9, [0, 1, 2, 3, 7, 6, 5, 4], 0)),
        0xA9
    );

    // AddressBitSwap: only odd addresses encrypted
    let addr_swap = DecryptorConfig::address_bit_swap(0x0001, 0x0001, swap_pair_map(5, 6), 0x0F);
    assert_eq!(addr_swap.decrypt(0x8000, 0xEA), 0xEA);
    let enc_odd = apply_bit_permutation(0xEA ^ 0x0F, swap_pair_map(5, 6), 0);
    assert_eq!(addr_swap.decrypt(0x8001, enc_odd), 0xEA);

    // TableDecryptor (DECO Cassette LUT) via step_with_decryptor
    let mut bus = TestBus::new();
    let table_dec = TableDecryptor::from_fn(|b| b.wrapping_sub(0x13));
    // LDA #$77 ($A9) at $8000 stored as $A9+$13=$BC; operand $77 stays raw!
    bus.load(0x8000, &[0xA9u8.wrapping_add(0x13), 0x77]);
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step_with_decryptor(&mut bus, &table_dec), 2);
    assert_eq!(cpu.a, 0x77);

    // BankedTableDecryptor<2>: selects table by bit 0 of address (A0)
    let t0 = TableDecryptor::from_fn(|b| b ^ 0x11).table;
    let t1 = TableDecryptor::from_fn(|b| b ^ 0x22).table;
    let banked = BankedTableDecryptor::new([t0, t1], 0x0001, 0);
    // $8002 (even -> t0): INX ($E8 ^ $11); $8003 (odd -> t1): INX ($E8 ^ $22)
    bus.load(0x8002, &[0xE8 ^ 0x11, 0xE8 ^ 0x22]);
    cpu.x = 0;
    cpu.step_with_decryptor(&mut bus, &banked);
    cpu.step_with_decryptor(&mut bus, &banked);
    assert_eq!(cpu.x, 2);

    // FnDecryptor closure
    let fn_dec = FnDecryptor(|addr, raw| raw ^ (addr as u8));
    // $8004: LDY #$33 ($A0 ^ $04)
    bus.load(0x8004, &[0xA0 ^ 0x04, 0x33]);
    cpu.step_with_decryptor(&mut bus, &fn_dec);
    assert_eq!(cpu.y, 0x33);
}

#[test]
fn deco16_vbl_transfer_and_blocking_wait_mode() {
    // 1. Default non-blocking VBL ($8F lo hi): writes 0 to I/O addr in 4 cycles.
    let mut bus = TestBus::new();
    bus.io_ports[0x2400] = 0xAA;
    bus.load(0x8000, &[0xA9, 0x77, 0x8F, 0x00, 0x24, 0xEA]); // LDA #$77 ; VBL $2400 ; NOP
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(bus.io_ports[0x2400], 0x00);
    assert_eq!(bus.vbl_calls, vec![(0x2400, 0x77)]);
    assert!(!cpu.waiting_vbl());
    assert_eq!(cpu.pc, 0x8005);

    // 2. Blocking VBL wait mode: stalls until vbl_ready() becomes true.
    let mut bus = TestBus::new();
    bus.vbl_should_wait = true;
    bus.vbl_ready_flag = false;
    bus.load(0x8000, &[0x8F, 0x10, 0x30, 0xA9, 0x42]); // VBL $3010 ; LDA #$42
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 4);
    assert!(cpu.waiting_vbl());
    assert_eq!(cpu.pc, 0x8003);

    // While vbl_ready == false, step consumes 1 idle cycle and stays waiting
    assert_eq!(cpu.step(&mut bus), 1);
    assert_eq!(cpu.step(&mut bus), 1);
    assert!(cpu.waiting_vbl());
    assert_eq!(cpu.pc, 0x8003);

    // Release VBL -> resumes immediately and executes LDA #$42
    bus.vbl_ready_flag = true;
    assert_eq!(cpu.step(&mut bus), 2);
    assert!(!cpu.waiting_vbl());
    assert_eq!(cpu.a, 0x42);
    assert_eq!(cpu.pc, 0x8005);

    // 3. Interrupt wakes CPU from waiting_vbl
    let mut bus = TestBus::new();
    bus.set_vec(vector::NMI, 0x9000);
    bus.vbl_should_wait = true;
    bus.vbl_ready_flag = false;
    bus.load(0x8000, &[0x8F, 0x00, 0x10]);
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    cpu.step(&mut bus);
    assert!(cpu.waiting_vbl());
    cpu.trigger_nmi();
    assert_eq!(cpu.step(&mut bus), 7);
    assert!(!cpu.waiting_vbl());
    assert_eq!(cpu.pc, 0x9000);
}

#[test]
fn deco16_custom_io_opcodes_and_trap_vectoring() {
    // Default $67 (I/O write) and $87 (I/O read)
    let mut bus = TestBus::new();
    bus.io_ports[0x0012] = 0x80;
    bus.load(0x8000, &[0xA9, 0x5C, 0x67, 0x10, 0x87, 0x12]); // LDA #$5C ; U67 $10 ; U87 $12
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    cpu.step(&mut bus);
    assert_eq!(cpu.step(&mut bus), 3); // $67
    assert_eq!(bus.io_ports[0x0010], 0x5C);
    assert_eq!(cpu.step(&mut bus), 3); // $87
    assert_eq!(cpu.a, 0x80);
    assert_eq!(cpu.p & (flag::N | flag::Z), flag::N);

    // Custom hook on $3F, $BB, $0B, $2B, $4B returning Complete and Vector($FFF0)
    let mut bus = TestBus::new();
    bus.set_vec(vector::TRAP, 0xC000);
    bus.load(0x8000, &[0xBB, 0x77, 0x3F, 0xEA]); // $BB imm ; $3F (traps to $FFF0) ; NOP
    bus.load(0xC000, &[0xA2, 0x55, 0x40]); // LDX #$55 ; RTI
    bus.custom_handler = Some(|info| match info.opcode {
        0xBB => CustomOpAction::Complete { set_a: Some(0x99), extra_bytes: 1, extra_cycles: 2 },
        0x3F => CustomOpAction::Vector(vector::TRAP),
        _ => CustomOpAction::Default,
    });
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    // $BB: 1 opcode + 1 extra_byte + 2 extra_cycles = 4 cycles
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0x99);
    assert_eq!(cpu.pc, 0x8002);

    // $3F -> traps to $FFF0 ($C000) in 7 cycles
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(cpu.pc, 0xC000);
    cpu.step(&mut bus); // LDX #$55
    cpu.step(&mut bus); // RTI -> returns to $8003
    assert_eq!(cpu.x, 0x55);
    assert_eq!(cpu.pc, 0x8003);
}

#[test]
fn illegal_opcode_policies_and_bus_trap_actions() {
    // 1. IllegalPolicy::TrapVector ($FFF0)
    let mut bus = TestBus::new();
    bus.set_vec(vector::TRAP, 0xD000);
    bus.load(0x8000, &[0x02, 0xEA]); // $02 illegal -> trap $FFF0
    bus.load(0xD000, &[0xA9, 0x33, 0x40]); // LDA #$33 ; RTI
    let cfg = Config::deco16().with_illegal_policy(IllegalPolicy::TrapVector);
    let mut cpu = booted_cpu(&mut bus, 0x8000, cfg);
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(cpu.pc, 0xD000);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x33);
    assert_eq!(cpu.pc, 0x8001);

    // 2. IllegalPolicy::Halt and recovery via reset()
    let mut bus = TestBus::new();
    bus.load(0x8000, &[0x02]);
    let cfg = Config::deco16().with_illegal_policy(IllegalPolicy::Halt);
    let mut cpu = booted_cpu(&mut bus, 0x8000, cfg);
    cpu.step(&mut bus);
    assert!(cpu.halted());
    assert_eq!(cpu.step(&mut bus), 1); // Stays halted, 1 cycle per step
    cpu.reset();
    assert_eq!(cpu.step(&mut bus), 7);
    assert!(!cpu.halted());
    assert_eq!(cpu.pc, 0x8000);

    // 3. Custom Bus::illegal_opcode TrapAction::Nop and TrapAction::Handled
    let mut bus = TestBus::new();
    bus.load(0x8000, &[0x02, 0x12, 0xAA, 0xBB, 0xEA]);
    bus.illegal_handler = Some(|info| match info.opcode {
        0x02 => TrapAction::Nop { cycles: 4 },
        0x12 => TrapAction::Handled { extra_bytes: 2, extra_cycles: 1 },
        _ => TrapAction::Default,
    });
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.step(&mut bus), 4); // $02 as 4-cycle NOP
    assert_eq!(cpu.pc, 0x8001);
    assert_eq!(cpu.step(&mut bus), 4); // $12: 1 opcode + 2 extra_bytes + 1 extra_cycle
    assert_eq!(cpu.pc, 0x8004);
}

#[test]
fn rockwell_rmb_smb_bbr_bbs_all_32_opcodes() {
    let mut bus = TestBus::new();
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16_rockwell());

    // Test all 8 SMB0..SMB7 and RMB0..RMB7
    for bit in 0u8..8 {
        let smb_op = 0x87 + (bit << 4);
        let rmb_op = 0x07 + (bit << 4);
        bus.mem[0x0040] = 0x00;
        let orig_p = cpu.p;
        cpu.pc = 0x8000;
        bus.load(0x8000, &[smb_op, 0x40, rmb_op, 0x40]);

        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(bus.mem[0x0040], 1u8 << bit);
        assert_eq!(cpu.p, orig_p, "SMB{bit} must not affect flags");

        assert_eq!(cpu.step(&mut bus), 5);
        assert_eq!(bus.mem[0x0040], 0x00);
        assert_eq!(cpu.p, orig_p, "RMB{bit} must not affect flags");
    }

    // Test all 8 BBR0..BBR7 and BBS0..BBS7 (not taken, taken same-page, taken cross-page)
    for bit in 0u8..8 {
        let bbr_op = 0x0F + (bit << 4);
        let bbs_op = 0x8F + (bit << 4);
        let mask = 1u8 << bit;

        // Bit clear: BBR taken (same page: 6 cyc), BBS not taken (5 cyc)
        bus.mem[0x0050] = !mask;
        cpu.pc = 0x8000;
        bus.load(0x8000, &[bbs_op, 0x50, 0x05, bbr_op, 0x50, 0x04]);
        assert_eq!(cpu.step(&mut bus), 5); // BBS not taken
        assert_eq!(cpu.pc, 0x8003);
        assert_eq!(cpu.step(&mut bus), 6); // BBR taken same page
        assert_eq!(cpu.pc, 0x800A);

        // Bit set: BBR not taken (5 cyc), BBS taken cross-page (7 cyc)
        bus.mem[0x0050] = mask;
        cpu.pc = 0x80F9;
        bus.load(0x80F9, &[bbr_op, 0x50, 0x05, bbs_op, 0x50, 0x08]);
        assert_eq!(cpu.step(&mut bus), 5); // BBR not taken -> $80FC
        assert_eq!(cpu.pc, 0x80FC);
        assert_eq!(cpu.step(&mut bus), 7); // BBS taken cross-page ($80FF + 8 = $8107)
        assert_eq!(cpu.pc, 0x8107);
    }

    // Verify VBL precedence over BBS0 when both rockwell_bit_ops and vbl_opcode are enabled
    let mut bus2 = TestBus::new();
    let cfg = Config::deco16_rockwell().with_vbl_opcode(true);
    bus2.mem[0x0010] = 0x02; // bit 1 set
    bus2.load(0x8000, &[0x8F, 0x00, 0x20, 0x9F, 0x10, 0x04]); // VBL $2000 ; BBS1 $10,+4
    let mut cpu2 = booted_cpu(&mut bus2, 0x8000, cfg);
    assert_eq!(cpu2.step(&mut bus2), 4); // VBL took precedence over BBS0
    assert_eq!(bus2.vbl_calls, vec![(0x2000, 0x00)]);
    assert_eq!(cpu2.step(&mut bus2), 6); // BBS1 still works!
    assert_eq!(cpu2.pc, 0x800A);
}

#[test]
fn savestate_roundtrip_determinism_and_error_handling() {
    let configs = [
        Config::deco16(),
        Config::deco16_rockwell()
            .with_decryptor(DecryptorConfig::xor_in_range(0x5A, 0x8000, 0xFFFF)),
        Config::encrypted_6502(DecryptorConfig::deco222_range(0x8000, 0xFFFF))
            .with_illegal_policy(IllegalPolicy::TrapVector)
            .with_trap_vector(0xFFF0),
        Config::deco16()
            .with_decryptor(DecryptorConfig::address_bit_swap(
                0x0001,
                0x0001,
                swap_pair_map(5, 6),
                0x33,
            ))
            .with_illegal_policy(IllegalPolicy::Halt),
    ];

    // Shape probe consistency across different configs/values
    let probe_shape = |mut cpu: Cpu| {
        let mut io = StateIo::probe();
        cpu.state(&mut io);
        assert!(io.failed().is_none());
        (io.shape().to_owned(), io.shape_hash())
    };
    let baseline = probe_shape(Cpu::with_config(configs[0]));
    for cfg in &configs {
        let mut cpu = Cpu::with_config(*cfg);
        cpu.a = 0xAB;
        cpu.x = 0xCD;
        cpu.y = 0xEF;
        cpu.s = 0xF0;
        cpu.p = flag::N | flag::C | flag::U;
        cpu.pc = 0x9123;
        cpu.cycles = 12_345;
        cpu.waiting_vbl = true;
        assert_eq!(probe_shape(cpu.clone()), baseline);

        let mut save_io = StateIo::save();
        cpu.state(&mut save_io);
        let bytes = save_io.into_bytes();

        let mut restored = Cpu::new();
        let mut load_io = StateIo::load(bytes);
        restored.state(&mut load_io);
        assert_eq!(load_io.failed(), None);
        assert_eq!(restored, cpu);
    }

    // Mid-program snapshot determinism test
    let mut bus = TestBus::new();
    let enc = |_: u16, op: u8| apply_bit_permutation(op, swap_pair_map(5, 6), 0);
    // Program: sum 1..=5 in BCD using a loop
    // $8000: F8       SED
    // $8001: 18       CLC
    // $8002: A9 00    LDA #$00
    // $8004: A2 05    LDX #$05
    // $8006: 86 10    STX $10
    // $8008: 65 10    ADC $10
    // $800A: CA       DEX
    // $800B: D0 F9    BNE $8006
    // $800D: 67 04    U67 $04 (write BCD sum $15 to I/O port 4)
    let prog =
        [0xF8, 0x18, 0xA9, 0x00, 0xA2, 0x05, 0x86, 0x10, 0x65, 0x10, 0xCA, 0xD0, 0xF9, 0x67, 0x04];
    bus.load_encrypted_opcodes(0x8000, &prog, &[0, 1, 2, 4, 6, 8, 10, 11, 13], enc);

    let cfg = Config::deco16().with_decryptor(DecryptorConfig::deco222());
    let mut cpu = booted_cpu(&mut bus, 0x8000, cfg);
    for _ in 0..10 {
        cpu.step(&mut bus);
    }
    // Snapshot CPU and RAM mid-loop
    let mut sio = StateIo::save();
    cpu.state(&mut sio);
    let snap = sio.into_bytes();
    let mem_snap = bus.mem;
    let io_snap = bus.io_ports;

    // Run to completion
    while cpu.pc != 0x800F {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.a, 0x15); // 5+4+3+2+1 = 15 in BCD!
    assert_eq!(bus.io_ports[0x0004], 0x15);
    let expected_cpu = cpu.clone();
    let expected_mem = bus.mem;

    // Restore and replay
    bus.mem = mem_snap;
    bus.io_ports = io_snap;
    let mut replayed = Cpu::new();
    let mut lio = StateIo::load(snap);
    replayed.state(&mut lio);
    assert_eq!(lio.failed(), None);
    while replayed.pc != 0x800F {
        replayed.step(&mut bus);
    }
    assert_eq!(replayed, expected_cpu);
    assert_eq!(bus.mem, expected_mem);
    assert_eq!(bus.io_ports[0x0004], 0x15);

    // Corrupt section tag fails cleanly
    let mut bad = StateIo::save();
    bad.section(*b"XXXX", 1, |io, _| 0u8.state(io));
    let mut target = Cpu::new();
    let mut lio = StateIo::load(bad.into_bytes());
    target.state(&mut lio);
    assert!(lio.failed().is_some());

    // Loading a state with B=1, U=0 enforces architectural invariant (U=1, B=0)
    let mut raw_cpu = Cpu::with_config(Config::deco16());
    raw_cpu.p = flag::B; // invalid internal state
    let mut sio = StateIo::save();
    raw_cpu.state(&mut sio);
    let mut fixed = Cpu::new();
    let mut lio = StateIo::load(sio.into_bytes());
    fixed.state(&mut lio);
    assert_eq!(lio.failed(), None);
    assert_eq!(fixed.p & (flag::B | flag::U), flag::U);
}

#[test]
fn nmi_hijacks_brk_and_config_helpers_work() {
    let mut bus = TestBus::new();
    bus.set_vec(vector::NMI, 0xA100);
    bus.set_vec(vector::IRQ, 0xB100);
    // BRK at $8000; assert NMI right on cycle 3 (during BRK's push of PC high/low)
    bus.load(0x8000, &[0x00, 0x00]);
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::deco16());
    assert_eq!(cpu.config().variant, Variant::Deco16);
    bus.cycle_count = 0;
    bus.nmi_on_cycle = Some(2);

    assert_eq!(cpu.step(&mut bus), 7);
    // NMI hijacked BRK -> jumped to NMI vector with B flag still pushed on stack!
    assert_eq!(cpu.pc, 0xA100);
    let pushed_p = bus.mem[0x0100 | usize::from(cpu.s.wrapping_add(1))];
    assert_ne!(pushed_p & flag::B, 0);

    // Verify config_mut, set_decryptor, TableDecryptor::identity, and Variant values
    cpu.set_decryptor(DecryptorConfig::xor(0xAA));
    assert_eq!(cpu.config().decryptor, DecryptorConfig::xor(0xAA));
    cpu.config_mut().variant = Variant::Encrypted6502;
    assert_eq!(cpu.config().variant, Variant::Encrypted6502);
    let ident_tbl = TableDecryptor::identity();
    for b in 0u8..=255 {
        assert_eq!(ident_tbl.decrypt(0x8000, b), b);
    }
}

#[test]
fn txs_preserves_flags_and_all_store_modes_work() {
    let mut bus = TestBus::new();
    bus.load(
        0x8000,
        &[
            0xA2, 0x00, // LDX #$00 (Z=1)
            0xA9, 0x80, // LDA #$80 (N=1, Z=0)
            0x9A, // TXS -> S=$00, must NOT set Z or clear N!
            0xBA, // TSX -> X=$00, sets Z=1, N=0
            0xA2, 0x55, // LDX #$55
            0xA0, 0x02, // LDY #$02
            0x96, 0x10, // STX $10,Y -> $0012 = $55
            0x94, 0x20, // STY $20,X -> $0075 = $02
            0x8E, 0x00, 0x03, // STX $0300 = $55
            0x8C, 0x01, 0x03, // STY $0301 = $02
            0x99, 0x00, 0x04, // STA $0400,Y -> $0402 = $80
            0x9D, 0x00, 0x05, // STA $0500,X -> $0555 = $80
        ],
    );
    let mut cpu = booted_cpu(&mut bus, 0x8000, Config::default());
    cpu.step(&mut bus); // LDX #0
    cpu.step(&mut bus); // LDA #$80
    let p_before_txs = cpu.p;
    cpu.step(&mut bus); // TXS
    assert_eq!(cpu.s, 0x00);
    assert_eq!(cpu.p, p_before_txs);
    cpu.step(&mut bus); // TSX
    assert_eq!(cpu.x, 0x00);
    assert_eq!(cpu.p & (flag::N | flag::Z), flag::Z);
    for _ in 0..8 {
        cpu.step(&mut bus);
    }
    assert_eq!(bus.mem[0x0012], 0x55);
    assert_eq!(bus.mem[0x0075], 0x02);
    assert_eq!(bus.mem[0x0300], 0x55);
    assert_eq!(bus.mem[0x0301], 0x02);
    assert_eq!(bus.mem[0x0402], 0x80);
    assert_eq!(bus.mem[0x0555], 0x80);
}
