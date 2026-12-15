//! Unit tests for Zilog Z180 / Hitachi HD64180 extended `ED` instructions and savestate
//! compatibility.

use forge_state::{StateIo, Stateful};
use forge_z80::{Bus, Cpu, flag};

#[derive(Clone)]
struct Z180Bus {
    mem: Vec<u8>,
    io_in: [u8; 256],
    io_reads: Vec<u16>,
    io_writes: Vec<(u16, u8)>,
    int_line: bool,
}

impl Z180Bus {
    fn new(program: &[u8]) -> Self {
        let mut mem = vec![0; 0x1_0000];
        mem[..program.len()].copy_from_slice(program);
        Self { mem, io_in: [0; 256], io_reads: Vec::new(), io_writes: Vec::new(), int_line: false }
    }
}

impl Bus for Z180Bus {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.mem[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.mem[usize::from(address)] = value;
    }

    fn input(&mut self, port: u16, _at: u64) -> u8 {
        self.io_reads.push(port);
        self.io_in[usize::from(port & 0xFF)]
    }

    fn output(&mut self, port: u16, value: u8, _at: u64) -> u32 {
        self.io_writes.push((port, value));
        0
    }

    fn int(&mut self, _at: u64) -> bool {
        self.int_line
    }
}

#[test]
fn in0_and_out0_drive_zero_high_address_byte_and_set_flags() {
    let mut bus = Z180Bus::new(&[
        0xED, 0x00, 0x42, // IN0 B,($42)
        0xED, 0x08, 0x43, // IN0 C,($43)
        0xED, 0x38, 0x44, // IN0 A,($44)
        0xED, 0x30, 0x45, // IN0 (flags only),($45)
        0xED, 0x01, 0x50, // OUT0 ($50),B
        0xED, 0x39, 0x51, // OUT0 ($51),A
        0xED, 0x31, 0x52, // OUT0 ($52),0
    ]);
    bus.io_in[0x42] = 0x80; // negative, odd parity
    bus.io_in[0x43] = 0x00; // zero, even parity
    bus.io_in[0x44] = 0x33; // positive, even parity (4 bits)
    bus.io_in[0x45] = 0x00;

    let mut cpu = Cpu::new_z180();
    cpu.a = 0xFF;
    cpu.bc = 0xABCD;
    cpu.f = flag::C | flag::N | flag::H;

    cpu.step(&mut bus); // IN0 B,($42)
    assert_eq!((cpu.bc >> 8) as u8, 0x80);
    assert_eq!(
        cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C),
        flag::S | flag::C
    );

    cpu.step(&mut bus); // IN0 C,($43)
    assert_eq!(cpu.bc as u8, 0x00);
    assert_eq!(
        cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C),
        flag::Z | flag::PV | flag::C
    );

    cpu.step(&mut bus); // IN0 A,($44)
    assert_eq!(cpu.a, 0x33);
    assert_eq!(
        cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C),
        flag::PV | flag::C
    );

    let saved_regs = (cpu.a, cpu.bc, cpu.de, cpu.hl);
    cpu.step(&mut bus); // IN0 flags-only,($45)
    assert_eq!((cpu.a, cpu.bc, cpu.de, cpu.hl), saved_regs);
    assert_ne!(cpu.f & flag::Z, 0);

    let flags_before_out = cpu.f;
    cpu.step(&mut bus); // OUT0 ($50),B
    cpu.step(&mut bus); // OUT0 ($51),A
    cpu.step(&mut bus); // OUT0 ($52),0
    assert_eq!(cpu.f, flags_before_out);

    assert_eq!(bus.io_reads, vec![0x0042, 0x0043, 0x0044, 0x0045]);
    assert_eq!(bus.io_writes, vec![(0x0050, 0x80), (0x0051, 0x33), (0x0052, 0x00)]);
}

#[test]
fn tst_reg_mem_imm_and_tstio_are_non_destructive() {
    let mut bus = Z180Bus::new(&[
        0xED, 0x04, // TST B
        0xED, 0x34, // TST (HL)
        0xED, 0x64, 0x0F, // TST $0F
        0xED, 0x74, 0x81, // TSTIO $81
    ]);
    bus.mem[0x2000] = 0x00;
    bus.io_in[0x25] = 0x83; // 0x83 & 0x81 = 0x81 (S=1, Z=0, PV=1 even parity)

    let mut cpu = Cpu::new_z180();
    cpu.a = 0xA5;
    cpu.bc = 0x7725; // B=0x77, C=0x25
    cpu.hl = 0x2000;
    cpu.f = flag::C | flag::N;

    cpu.step(&mut bus); // TST B: 0xA5 & 0x77 = 0x25 (3 bits -> odd parity -> PV=0)
    assert_eq!(cpu.a, 0xA5);
    assert_eq!(cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C), flag::H);

    cpu.step(&mut bus); // TST (HL): 0xA5 & 0x00 = 0x00 (Z=1, PV=1, H=1)
    assert_eq!(cpu.a, 0xA5);
    assert_eq!(
        cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C),
        flag::Z | flag::H | flag::PV
    );

    cpu.step(&mut bus); // TST $0F: 0xA5 & 0x0F = 0x05 (2 bits -> PV=1, H=1)
    assert_eq!(cpu.a, 0xA5);
    assert_eq!(
        cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C),
        flag::H | flag::PV
    );

    cpu.step(&mut bus); // TSTIO $81 on port 0x0025 (A15..A8 must be 0x00, ignoring B=0x77)
    assert_eq!(cpu.a, 0xA5);
    assert_eq!(bus.io_reads, vec![0x0025]);
    assert_eq!(
        cpu.f & (flag::S | flag::Z | flag::H | flag::PV | flag::N | flag::C),
        flag::S | flag::H | flag::PV
    );
}

#[test]
fn mlt_multiplies_all_four_register_pairs_without_affecting_flags() {
    let mut bus = Z180Bus::new(&[
        0xED, 0x4C, // MLT BC
        0xED, 0x5C, // MLT DE
        0xED, 0x6C, // MLT HL
        0xED, 0x7C, // MLT SP
    ]);
    let mut cpu = Cpu::new_z180();
    cpu.bc = 0x1020; // 16 * 32 = 512 = 0x0200
    cpu.de = 0xFFFF; // 255 * 255 = 65025 = 0xFE01
    cpu.hl = 0x00AA; // 0 * 170 = 0
    cpu.sp = 0x1234; // 18 * 52 = 936 = 0x03A8
    cpu.f = flag::S | flag::Z | flag::C;

    let start_cycles = cpu.cycles();
    cpu.step(&mut bus);
    assert_eq!(cpu.bc, 0x0200);
    assert_eq!(cpu.cycles() - start_cycles, 17);

    cpu.step(&mut bus);
    assert_eq!(cpu.de, 0xFE01);

    cpu.step(&mut bus);
    assert_eq!(cpu.hl, 0x0000);

    cpu.step(&mut bus);
    assert_eq!(cpu.sp, 0x03A8);

    assert_eq!(cpu.f, flag::S | flag::Z | flag::C);
}

#[test]
fn otim_otdm_otimr_otdmr_update_hl_c_b_and_flags() {
    // Test OTIM and OTDM single-step, then OTIMR and OTDMR repeating.
    let mut bus = Z180Bus::new(&[
        0xED, 0x83, // OTIM
        0xED, 0x8B, // OTDM
        0xED, 0x93, // OTIMR
        0xED, 0x9B, // OTDMR
    ]);
    bus.mem[0x1000..0x1004].copy_from_slice(&[0x11, 0x22, 0x33, 0x44]);

    let mut cpu = Cpu::new_z180();
    cpu.hl = 0x1000;
    cpu.bc = 0x0220; // B=2, C=0x20
    cpu.f = flag::C;

    cpu.step(&mut bus); // OTIM: out(0x0020, 0x11), HL=0x1001, C=0x21, B=1
    assert_eq!(cpu.hl, 0x1001);
    assert_eq!(cpu.bc, 0x0121);
    assert_eq!(cpu.f & (flag::Z | flag::N | flag::C), flag::N | flag::C);

    cpu.step(&mut bus); // OTDM: out(0x0021, 0x22), HL=0x1000, C=0x20, B=0 (Z=1)
    assert_eq!(cpu.hl, 0x1000);
    assert_eq!(cpu.bc, 0x0020);
    assert_eq!(cpu.f & (flag::Z | flag::N | flag::C), flag::Z | flag::N | flag::C);

    // OTIMR with B=3 starting at HL=0x1000, C=0x30.
    cpu.bc = 0x0330;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0004); // repeated
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0004); // repeated
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0006); // done
    assert_eq!(cpu.hl, 0x1003);
    assert_eq!(cpu.bc, 0x0033);
    assert_ne!(cpu.f & flag::Z, 0);

    // OTDMR with B=2 starting at HL=0x1003, C=0x40.
    cpu.bc = 0x0240;
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0006);
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0008);
    assert_eq!(cpu.hl, 0x1001);
    assert_eq!(cpu.bc, 0x003E);
    assert_ne!(cpu.f & flag::Z, 0);

    assert_eq!(
        bus.io_writes,
        vec![
            (0x0020, 0x11),
            (0x0021, 0x22),
            (0x0030, 0x11),
            (0x0031, 0x22),
            (0x0032, 0x33),
            (0x0040, 0x44),
            (0x003F, 0x33),
        ]
    );
}

#[test]
fn slp_halts_until_interrupt_and_resumes_after_slp() {
    let mut bus = Z180Bus::new(&[
        0xED, 0x76, // SLP
        0x3E, 0x99, // LD A,$99
    ]);
    bus.mem[0x0038] = 0xC9; // IM 1 handler: RET

    let mut cpu = Cpu::new_z180();
    cpu.im = 1;
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.sp = 0x4000;

    cpu.step(&mut bus); // SLP
    assert!(cpu.halted);
    assert_eq!(cpu.pc, 0x0002);

    cpu.step(&mut bus); // stays asleep
    assert!(cpu.halted);
    assert_eq!(cpu.pc, 0x0002);

    bus.int_line = true;
    cpu.step(&mut bus); // wakes and enters IM 1 handler at $0038
    assert!(!cpu.halted);
    assert_eq!(cpu.pc, 0x0038);
    bus.int_line = false;

    cpu.step(&mut bus); // RET -> returns to $0002
    assert_eq!(cpu.pc, 0x0002);
    cpu.step(&mut bus); // LD A,$99
    assert_eq!(cpu.a, 0x99);
}

#[test]
fn default_z80_preserves_undocumented_ed_neg_im1_and_nops() {
    let mut bus = Z180Bus::new(&[
        0xED, 0x4C, // Standard Z80: undocumented NEG (not MLT BC)
        0xED, 0x76, // Standard Z80: undocumented IM 1 (not SLP)
        0xED, 0x00, // Standard Z80: NOP (not IN0 B,(n))
        0x3E, 0x55, // LD A,$55
    ]);
    let mut cpu = Cpu::new();
    assert!(!cpu.is_z180());
    cpu.a = 0x05;
    cpu.bc = 0x0203;
    cpu.im = 0;

    cpu.step(&mut bus); // NEG
    assert_eq!(cpu.a, 0xFB);
    assert_eq!(cpu.bc, 0x0203);

    cpu.step(&mut bus); // IM 1
    assert_eq!(cpu.im, 1);
    assert!(!cpu.halted);

    cpu.step(&mut bus); // ED 00 -> 2-byte NOP
    assert_eq!(cpu.pc, 0x0006);
    assert!(bus.io_reads.is_empty());

    cpu.step(&mut bus); // LD A,$55
    assert_eq!(cpu.a, 0x55);
}

#[test]
fn z180_state_roundtrip_cross_load_and_v2_layout_hash() {
    let mut z180 = Cpu::new_z180();
    z180.a = 0x42;
    z180.bc = 0x1234;
    z180.pc = 0x0100;

    // Save Z180 (section Z80 v2) and load into a default Cpu::new(): z180 mode must be restored.
    let mut save = StateIo::save();
    z180.state(&mut save);
    let bytes_v2 = save.into_bytes();

    let mut restored = Cpu::new();
    let mut load = StateIo::load(bytes_v2);
    restored.state(&mut load);
    assert_eq!(load.failed(), None);
    assert!(restored.is_z180());
    assert_eq!(restored, z180);

    // Save standard Z80 (section Z80 v1) and load into a Z180 Cpu: z180 mode resets to false.
    let mut z80 = Cpu::new();
    z80.a = 0x77;
    let mut save_v1 = StateIo::save();
    z80.state(&mut save_v1);
    let bytes_v1 = save_v1.into_bytes();

    let mut into_z180 = Cpu::new_z180();
    let mut load_v1 = StateIo::load(bytes_v1);
    into_z180.state(&mut load_v1);
    assert_eq!(load_v1.failed(), None);
    assert!(!into_z180.is_z180());
    assert_eq!(into_z180, z80);

    // Pin Z80 v2 layout hash.
    let mut probe = StateIo::probe();
    Cpu::new_z180().state(&mut probe);
    assert_eq!(probe.shape_hash(), 6_327_902_174_588_402_363, "{}", probe.shape());
}
