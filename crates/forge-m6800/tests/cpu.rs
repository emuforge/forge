//! Unit and integration tests for `forge-m6800` covering MC6800, MC6802, MC6808, MC6801,
//! MC6803, and Hitachi HD63701 variants, ALU/flags, 16-bit D ops, HD63701 bit ops, internal RAM,
//! 16-bit free-running timer/IRQ, external interrupts, the `CLI` delay, and `6800` savestates.

use forge_m6800::{Bus, Cpu, Variant, cc, tcsr, vector};
use forge_state::{StateIo, Stateful};

struct FlatBus {
    mem: Vec<u8>,
    port_in: [u8; 4],
    port_out: [u8; 4],
}

impl FlatBus {
    fn new() -> Self {
        Self { mem: vec![0; 0x1_0000], port_in: [0xFF; 4], port_out: [0; 4] }
    }

    fn set_vec(&mut self, vec_addr: u16, target: u16) {
        self.mem[usize::from(vec_addr)] = (target >> 8) as u8;
        self.mem[usize::from(vec_addr.wrapping_add(1))] = target as u8;
    }

    fn load(&mut self, addr: u16, bytes: &[u8]) {
        let start = usize::from(addr);
        self.mem[start..start + bytes.len()].copy_from_slice(bytes);
    }
}

impl Bus for FlatBus {
    fn read(&mut self, addr: u16) -> u8 {
        self.mem[usize::from(addr)]
    }

    fn write(&mut self, addr: u16, val: u8) {
        self.mem[usize::from(addr)] = val;
    }

    fn read_port(&mut self, port: u8) -> u8 {
        self.port_in[usize::from(port.saturating_sub(1)) & 3]
    }

    fn write_port(&mut self, port: u8, val: u8) {
        self.port_out[usize::from(port.saturating_sub(1)) & 3] = val;
    }
}

#[test]
fn base_6800_alu_flags_bcd_and_branches() {
    let mut bus = FlatBus::new();
    bus.set_vec(vector::RESET, 0x1000);
    // LDAA #$29; ADDA #$38 -> $61 with H=1; DAA -> $67; LDAB #$05; SBA -> $62;
    // LDAA #$7F; INCA -> $80 (N=1,V=1); BVS +2; CLRA; LDAB #$01
    bus.load(
        0x1000,
        &[
            0x86, 0x29, // LDAA #$29
            0x8B, 0x38, // ADDA #$38 (res=$61, H=1)
            0x19, // DAA -> $67
            0xC6, 0x05, // LDAB #$05
            0x10, // SBA -> $62
            0x86, 0x7F, // LDAA #$7F
            0x4C, // INCA -> $80 (N=1, V=1)
            0x29, 0x01, // BVS +1 (skip CLRA)
            0x4F, // CLRA (skipped)
            0xC6, 0x01, // LDAB #$01
        ],
    );

    let mut cpu = Cpu::new(Variant::M6808);
    cpu.reset(&mut bus);
    assert_eq!(cpu.pc, 0x1000);

    cpu.step(&mut bus); // LDAA #$29
    cpu.step(&mut bus); // ADDA #$38
    assert_eq!(cpu.a, 0x61);
    assert_ne!(cpu.cc & cc::H, 0);
    cpu.step(&mut bus); // DAA
    assert_eq!(cpu.a, 0x67);
    assert_eq!(cpu.cc & cc::C, 0);

    cpu.step(&mut bus); // LDAB #$05
    cpu.step(&mut bus); // SBA
    assert_eq!(cpu.a, 0x62);

    cpu.step(&mut bus); // LDAA #$7F
    cpu.step(&mut bus); // INCA
    assert_eq!(cpu.a, 0x80);
    assert_ne!(cpu.cc & cc::N, 0);
    assert_ne!(cpu.cc & cc::V, 0);

    cpu.step(&mut bus); // BVS +1
    assert_eq!(cpu.pc, 0x100E);
    cpu.step(&mut bus); // LDAB #$01
    assert_eq!(cpu.a, 0x80);
    assert_eq!(cpu.b, 0x01);
}

#[test]
fn m6800_vs_m6801_cpx_carry_flag_difference() {
    for (variant, expect_carry_changed) in [(Variant::M6800, false), (Variant::M6801, true)] {
        let mut bus = FlatBus::new();
        bus.set_vec(vector::RESET, 0x1000);
        bus.load(
            0x1000,
            &[
                0x0C, // CLC
                0xCE, 0x00, 0x10, // LDX #$0010
                0x8C, 0x00, 0x20, // CPX #$0020 (X < M -> borrow)
            ],
        );
        let mut cpu = Cpu::new(variant);
        cpu.reset(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        cpu.step(&mut bus);
        assert_ne!(cpu.cc & cc::N, 0);
        assert_eq!(cpu.cc & cc::Z, 0);
        assert_eq!((cpu.cc & cc::C) != 0, expect_carry_changed);
    }
}

#[test]
fn m6801_m6803_16bit_d_ops_mul_abx_pshx_pulx_lsrd_asld_brn_jsr_dir() {
    for variant in [Variant::M6801, Variant::M6803, Variant::Hd63701] {
        let mut bus = FlatBus::new();
        bus.set_vec(vector::RESET, 0x2000);
        // Place subroutine at direct address $0090 (in internal RAM) that does ADDD #$0010; RTS.
        bus.load(
            0x2000,
            &[
                0x8E, 0x00, 0xFF, // LDS #$00FF (top of internal RAM)
                0xCC, 0x12, 0x34, // LDD #$1234
                0xDD, 0x80, // STD $80 (internal RAM)
                0xC3, 0x00, 0xCC, // ADDD #$00CC -> $1300
                0x83, 0x01, 0x00, // SUBD #$0100 -> $1200
                0x04, // LSRD -> $0900, C=0
                0x05, // ASLD -> $1200, C=0
                0xCC, 0x80, 0x01, // LDD #$8001
                0x05, // ASLD -> $0002, C=1, V=1
                0x04, // LSRD -> $0001, C=0
                0x04, // LSRD -> $0000, Z=1, C=1, V=1
                0x86, 0x10, // LDAA #$10 (16)
                0xC6, 0x09, // LDAB #$09 (9)
                0x3D, // MUL -> D = 144 = $0090 (B=$90 -> bit7=1 -> C=1)
                0xCE, 0x10, 0x00, // LDX #$1000
                0x3A, // ABX -> X = $1090
                0x3C, // PSHX
                0xCE, 0x00, 0x00, // LDX #$0000
                0x38, // PULX -> X = $1090
                0x21, 0x10, // BRN +$10 (must NOT branch)
                0x9D, 0x90, // JSR $90 (direct JSR into internal RAM)
            ],
        );

        let mut cpu = Cpu::new(variant);
        cpu.reset(&mut bus);
        // Put subroutine `C3 00 10 39` (ADDD #$0010; RTS) in internal RAM at $0090..=$0093.
        cpu.internal_ram[0x10..0x14].copy_from_slice(&[0xC3, 0x00, 0x10, 0x39]);

        cpu.step(&mut bus); // LDS #$00FF
        cpu.step(&mut bus); // LDD #$1234
        assert_eq!(cpu.d(), 0x1234);
        assert_eq!((cpu.a, cpu.b), (0x12, 0x34));

        cpu.step(&mut bus); // STD $80
        assert_eq!(&cpu.internal_ram[0..2], &[0x12, 0x34]);

        cpu.step(&mut bus); // ADDD #$00CC
        assert_eq!(cpu.d(), 0x1300);

        cpu.step(&mut bus); // SUBD #$0100
        assert_eq!(cpu.d(), 0x1200);

        cpu.step(&mut bus); // LSRD
        assert_eq!(cpu.d(), 0x0900);
        assert_eq!(cpu.cc & cc::C, 0);

        cpu.step(&mut bus); // ASLD
        assert_eq!(cpu.d(), 0x1200);

        cpu.step(&mut bus); // LDD #$8001
        cpu.step(&mut bus); // ASLD -> $0002, C=1, V=1
        assert_eq!(cpu.d(), 0x0002);
        assert_ne!(cpu.cc & cc::C, 0);
        assert_ne!(cpu.cc & cc::V, 0);

        cpu.step(&mut bus); // LSRD -> $0001
        cpu.step(&mut bus); // LSRD -> $0000, Z=1, C=1
        assert_eq!(cpu.d(), 0x0000);
        assert_ne!(cpu.cc & cc::Z, 0);
        assert_ne!(cpu.cc & cc::C, 0);

        cpu.step(&mut bus); // LDAA #16
        cpu.step(&mut bus); // LDAB #9
        cpu.step(&mut bus); // MUL -> $0090, C=1
        assert_eq!(cpu.d(), 0x0090);
        assert_ne!(cpu.cc & cc::C, 0);

        cpu.step(&mut bus); // LDX #$1000
        cpu.step(&mut bus); // ABX -> $1090
        assert_eq!(cpu.x, 0x1090);

        cpu.step(&mut bus); // PSHX
        cpu.step(&mut bus); // LDX #0
        assert_eq!(cpu.x, 0);
        cpu.step(&mut bus); // PULX
        assert_eq!(cpu.x, 0x1090);

        let pc_before_brn = cpu.pc;
        cpu.step(&mut bus); // BRN +$10
        assert_eq!(cpu.pc, pc_before_brn + 2);

        cpu.step(&mut bus); // JSR $90
        assert_eq!(cpu.pc, 0x0090);
        cpu.step(&mut bus); // ADDD #$0010 -> $00A0
        assert_eq!(cpu.d(), 0x00A0);
        cpu.step(&mut bus); // RTS
        assert_eq!(cpu.pc, pc_before_brn + 4);
    }
}

#[test]
fn hd63701_aim_oim_eim_tim_xgdx_slp_and_illegal_trap() {
    let mut bus = FlatBus::new();
    bus.set_vec(vector::RESET, 0x3000);
    bus.set_vec(vector::IRQ, 0x4000);
    bus.set_vec(vector::TRAP, 0x5000);
    bus.load(
        0x3000,
        &[
            0x8E, 0x00, 0xFF, // LDS #$00FF
            0xCC, 0xAA, 0x55, // LDD #$AA55
            0xCE, 0x12, 0x34, // LDX #$1234
            0x18, // XGDX -> D=$1234, X=$AA55
            0x86, 0xF0, // LDAA #$F0
            0x97, 0x80, // STAA $80 (internal RAM = $F0)
            0x71, 0x3C, 0x80, // AIM #$3C, $80 -> $30
            0x72, 0x05, 0x80, // OIM #$05, $80 -> $35
            0x75, 0xFF, 0x80, // EIM #$FF, $80 -> $CA (N=1)
            0x7B, 0x0F, 0x80, // TIM #$0F, $80 -> $0A (non-destructive; mem stays $CA)
            0xCE, 0x00, 0x80, // LDX #$0080
            0x61, 0x0F, 0x00, // AIM #$0F, 0,X -> $0A
            0x62, 0x80, 0x00, // OIM #$80, 0,X -> $8A
            0x65, 0x8A, 0x00, // EIM #$8A, 0,X -> $00 (Z=1)
            0x6B, 0xFF, 0x00, // TIM #$FF, 0,X -> Z=1
            0x0E, // CLI
            0x1A, // SLP
            0x00, // Illegal opcode -> TRAP vector $5000
        ],
    );
    bus.load(0x4000, &[0x3B]); // RTI

    let mut cpu = Cpu::new(Variant::Hd63701);
    cpu.reset(&mut bus);

    cpu.step(&mut bus); // LDS
    cpu.step(&mut bus); // LDD
    cpu.step(&mut bus); // LDX
    cpu.step(&mut bus); // XGDX
    assert_eq!(cpu.d(), 0x1234);
    assert_eq!(cpu.x, 0xAA55);

    cpu.step(&mut bus); // LDAA #$F0
    cpu.step(&mut bus); // STAA $80
    cpu.step(&mut bus); // AIM DIR
    assert_eq!(cpu.internal_ram[0], 0x30);
    assert_eq!(cpu.cc & (cc::N | cc::Z | cc::V), 0);

    cpu.step(&mut bus); // OIM DIR
    assert_eq!(cpu.internal_ram[0], 0x35);

    cpu.step(&mut bus); // EIM DIR -> $CA
    assert_eq!(cpu.internal_ram[0], 0xCA);
    assert_ne!(cpu.cc & cc::N, 0);

    cpu.step(&mut bus); // TIM DIR -> non-destructive
    assert_eq!(cpu.internal_ram[0], 0xCA);
    assert_eq!(cpu.cc & cc::N, 0);
    assert_eq!(cpu.cc & cc::Z, 0);

    cpu.step(&mut bus); // LDX #$0080
    cpu.step(&mut bus); // AIM IDX -> $0A
    assert_eq!(cpu.internal_ram[0], 0x0A);
    cpu.step(&mut bus); // OIM IDX -> $8A
    assert_eq!(cpu.internal_ram[0], 0x8A);
    cpu.step(&mut bus); // EIM IDX -> $00
    assert_eq!(cpu.internal_ram[0], 0x00);
    assert_ne!(cpu.cc & cc::Z, 0);
    cpu.step(&mut bus); // TIM IDX -> Z=1
    assert_ne!(cpu.cc & cc::Z, 0);

    cpu.step(&mut bus); // CLI
    cpu.step(&mut bus); // SLP
    assert!(cpu.sleeping);

    let pc_after_slp = cpu.pc;
    cpu.step(&mut bus); // idle while sleeping
    assert!(cpu.sleeping);
    assert_eq!(cpu.pc, pc_after_slp);

    // Assert IRQ: wakes SLP and vectors to $4000.
    cpu.set_irq(true);
    cpu.step(&mut bus);
    assert!(!cpu.sleeping);
    assert_eq!(cpu.pc, 0x4000);
    cpu.set_irq(false);
    cpu.step(&mut bus); // RTI -> returns to pc_after_slp (opcode 0x00)
    assert_eq!(cpu.pc, pc_after_slp);

    // Illegal opcode 0x00 triggers HD63701 TRAP vector $5000.
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x5000);

    // Undocumented HD63701 opcodes 0x12 and 0x13 add mem[SP + 1] to X without trapping.
    bus.load(0x6000, &[0x12, 0x13]);
    cpu.pc = 0x6000;
    cpu.x = 0x1000;
    cpu.sp = 0x00FE;
    cpu.internal_ram[0x7F] = 0x25; // addr $00FF = SP + 1
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.x, 0x1025);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.x, 0x104A);
}

#[test]
fn m6801_internal_ram_ramcr_ports_and_16bit_timer_interrupts() {
    let mut bus = FlatBus::new();
    bus.set_vec(vector::RESET, 0x1000);
    bus.set_vec(vector::OCF, 0x2000);
    bus.set_vec(vector::TOF, 0x2100);
    bus.set_vec(vector::ICF, 0x2200);
    bus.port_in[0] = 0x5A;

    // Program: set SP=$00FF, configure DDR1=$0F, write P1DR=$05, read P1DR, set OCR=$0040,
    // enable EOCI+ETOI+EICI ($1C in TCSR), CLI, then NOP loop.
    bus.load(
        0x1000,
        &[
            0x8E, 0x00, 0xFF, // LDS #$00FF
            0x86, 0x0F, // LDAA #$0F
            0x97, 0x00, // STAA DDR1 ($00)
            0x86, 0x05, // LDAA #$05
            0x97, 0x02, // STAA P1DR ($02)
            0x96, 0x02, // LDAA P1DR ($02) -> (0x05 & 0x0F) | (0x5A & 0xF0) = 0x55
            0xCC, 0x00, 0x40, // LDD #$0040
            0xDD, 0x0B, // STD OCR ($0B:$0C)
            0x86, 0x1E, // LDAA #(EICI|EOCI|ETOI|IEDG)
            0x97, 0x08, // STAA TCSR ($08)
            0x0E, // CLI
            0x01, // NOP
            0x20, 0xFD, // BRA -3 (loop on NOP)
        ],
    );
    // OCF handler at $2000: read TCSR, write OCR=$00FF to clear OCF, RTI
    bus.load(
        0x2000,
        &[
            0x96, 0x08, // LDAA TCSR
            0xCC, 0x00, 0xFF, // LDD #$00FF
            0xDD, 0x0B, // STD OCR (clears OCF)
            0x3B, // RTI
        ],
    );
    // TOF handler at $2100: read TCSR, read FRCH ($09) to clear TOF, RTI
    bus.load(0x2100, &[0x96, 0x08, 0x96, 0x09, 0x3B]);
    // ICF handler at $2200: read TCSR, read ICRH ($0D) to clear ICF, RTI
    bus.load(0x2200, &[0x96, 0x08, 0x96, 0x0D, 0x3B]);

    let mut cpu = Cpu::new(Variant::M6801);
    cpu.reset(&mut bus);

    // Step through port setup and verify Port 1 masking.
    for _ in 0..6 {
        cpu.step(&mut bus);
    }
    assert_eq!(bus.port_out[0], 0xF5);
    assert_eq!(cpu.a, 0x55);

    // Run until OCF fires and enters $2000.
    let mut saw_ocf = false;
    for _ in 0..40 {
        cpu.step(&mut bus);
        if cpu.pc == 0x2000 {
            saw_ocf = true;
            break;
        }
    }
    assert!(saw_ocf, "expected Output Compare IRQ at $2000");
    assert_ne!(cpu.tcsr & tcsr::OCF, 0);

    // Run through OCF handler (4 instructions) -> OCF cleared, RTI executed.
    for _ in 0..4 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.tcsr & tcsr::OCF, 0);

    // Trigger rising edge on TIN (IEDG=1) -> ICF fires and vectors to $2200.
    cpu.set_tin(true);
    assert_ne!(cpu.tcsr & tcsr::ICF, 0);
    assert_eq!(cpu.icr, cpu.counter);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x2200);
    for _ in 0..3 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.tcsr & tcsr::ICF, 0);

    // Preset counter to $FFF8 by writing FRCH ($09) -> overflow fires within 8 cycles.
    cpu.counter = 0xFFFC;
    let mut saw_tof = false;
    for _ in 0..10 {
        cpu.step(&mut bus);
        if cpu.pc == 0x2100 {
            saw_tof = true;
            break;
        }
    }
    assert!(saw_tof, "expected Timer Overflow IRQ at $2100");
    assert_ne!(cpu.tcsr & tcsr::TOF, 0);
    for _ in 0..3 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.tcsr & tcsr::TOF, 0);

    // Verify RAMCR bit 6 (RAME) toggles internal RAM vs external bus at $0080..=$00FF.
    bus.mem[0x0080] = 0xEE;
    cpu.internal_ram[0] = 0x11;
    cpu.ramcr = 0xC0; // RAME=1 -> reads internal RAM
    cpu.pc = 0x1800;
    bus.load(0x1800, &[0x96, 0x80, 0x86, 0x00, 0x97, 0x14, 0x96, 0x80]);
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x11);
    cpu.step(&mut bus); // LDAA #$00
    cpu.step(&mut bus); // STAA RAMCR (clears RAME)
    cpu.step(&mut bus); // LDAA $80 -> now reads external bus $EE
    assert_eq!(cpu.a, 0xEE);
}

#[test]
fn wai_nmi_swi_and_mc6802_internal_ram() {
    let mut bus = FlatBus::new();
    bus.set_vec(vector::RESET, 0x1000);
    bus.set_vec(vector::NMI, 0x2000);
    bus.set_vec(vector::SWI, 0x2100);
    bus.load(
        0x1000,
        &[
            0x8E, 0x00, 0x7F, // LDS #$007F (MC6802 internal RAM)
            0x86, 0x42, // LDAA #$42
            0x3E, // WAI
            0x3F, // SWI
        ],
    );
    bus.load(0x2000, &[0x4C, 0x3B]); // INCA; RTI
    bus.load(0x2100, &[0xC6, 0x99, 0x3B]); // LDAB #$99; RTI

    let mut cpu = Cpu::new(Variant::M6802);
    cpu.reset(&mut bus);
    cpu.step(&mut bus); // LDS
    cpu.step(&mut bus); // LDAA #$42
    cpu.step(&mut bus); // WAI (pushes frame into MC6802 internal RAM)
    assert!(cpu.wai);
    assert_eq!(cpu.sp, 0x0078);
    // Frame was written to MC6802 internal RAM, not external bus.
    assert_eq!(bus.mem[0x007F], 0);
    assert_ne!(cpu.internal_ram[0x7F], 0);

    // Rising edge on NMI wakes WAI without pushing a second frame.
    cpu.set_nmi(true);
    cpu.step(&mut bus);
    assert!(!cpu.wai);
    assert_eq!(cpu.pc, 0x2000);
    assert_eq!(cpu.sp, 0x0078);

    cpu.step(&mut bus); // INCA -> $43 (overwritten by RTI? Wait: RTI restores A=$42!)
    cpu.step(&mut bus); // RTI
    assert_eq!(cpu.a, 0x42);
    assert_eq!(cpu.pc, 0x1006);

    cpu.step(&mut bus); // SWI -> $2100
    assert_eq!(cpu.pc, 0x2100);
    cpu.step(&mut bus); // LDAB #$99
    assert_eq!(cpu.b, 0x99);
}

#[test]
fn state_roundtrip_and_damaged_state_rejection() {
    let mut bus = FlatBus::new();
    bus.set_vec(vector::RESET, 0x1000);
    bus.load(
        0x1000,
        &[
            0x8E, 0x00, 0xFF, // LDS #$00FF
            0xCC, 0x12, 0x34, // LDD #$1234
            0xCE, 0x56, 0x78, // LDX #$5678
            0x3D, // MUL
            0xC3, 0x01, 0x02, // ADDD #$0102
            0x20, 0xFB, // BRA -5
        ],
    );

    let mut cpu = Cpu::new(Variant::Hd63701);
    cpu.reset(&mut bus);
    cpu.internal_ram[0x15] = 0xAB;
    cpu.ocr = 0x1234;
    cpu.tcsr = tcsr::EOCI | tcsr::IEDG;
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.step(&mut bus);

    let mut save = StateIo::save();
    cpu.state(&mut save);
    let bytes = save.into_bytes();

    let mut restored = Cpu::new(Variant::M6800);
    let mut load = StateIo::load(bytes.clone());
    restored.state(&mut load);
    assert_eq!(load.failed(), None);
    assert_eq!(restored, cpu);

    // Continue executing both CPUs and confirm bit-exact lockstep.
    let mut bus2 = FlatBus::new();
    bus2.mem.copy_from_slice(&bus.mem);
    for _ in 0..20 {
        assert_eq!(cpu.step(&mut bus), restored.step(&mut bus2));
        assert_eq!(cpu, restored);
    }

    // Truncated state fails cleanly.
    let mut short = StateIo::load(bytes[..bytes.len() - 4].to_vec());
    restored.state(&mut short);
    assert!(short.failed().is_some());

    // Invalid variant byte fails cleanly.
    let mut bad_variant = bytes;
    bad_variant[16] = 0xFE; // First byte after 16-byte section header ("6800", version, len)
    let mut bad_io = StateIo::load(bad_variant);
    restored.state(&mut bad_io);
    assert!(bad_io.failed().is_some());
}

#[test]
fn state_layout_hash_is_pinned() {
    let mut io = StateIo::probe();
    Cpu::new(Variant::M6800).state(&mut io);
    assert_eq!(io.shape_hash(), 17_081_925_971_810_848_760, "{}", io.shape());
}

#[test]
fn cli_runs_the_next_instruction_before_a_pending_irq() {
    let mut bus = FlatBus::new();
    bus.set_vec(vector::RESET, 0x1000);
    bus.set_vec(vector::IRQ, 0x2000);
    bus.load(0x1000, &[0x8E, 0x01, 0xFF, 0x0E, 0x86, 0x42, 0x01]); // LDS; CLI; LDAA #$42; NOP
    let mut cpu = Cpu::new(Variant::M6802);
    cpu.reset(&mut bus);
    cpu.set_irq(true);
    cpu.step(&mut bus); // LDS (I set since reset)
    cpu.step(&mut bus); // CLI
    cpu.step(&mut bus); // LDAA #$42 runs before the interrupt
    assert_eq!((cpu.a, cpu.pc), (0x42, 0x1006));
    cpu.step(&mut bus); // the interrupt
    assert_eq!(cpu.pc, 0x2000);
}
