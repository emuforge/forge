//! Comprehensive instruction, addressing mode, flag, I/O port, timer, and interrupt tests for
//! `forge-m6805`.

use forge_m6805::{Bus, Cpu, Model, cc, misc, port, tcr};

#[derive(Clone)]
struct TestBus {
    mem: [u8; 0x1000],
    port_in: [u8; 4],
    port_out: Vec<(u8, u8, u8, u64)>,
    irq: bool,
    timer_pin: bool,
    timer_edges_per_cycle: u32,
    adc: [u8; 8],
    last_at: Option<u64>,
    monotonic_ok: bool,
}

impl TestBus {
    fn new() -> Self {
        Self {
            mem: [0x9D; 0x1000], // NOP fill
            port_in: [0xFF; 4],
            port_out: Vec::new(),
            irq: false,
            timer_pin: true,
            timer_edges_per_cycle: 0,
            adc: [0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87],
            last_at: None,
            monotonic_ok: true,
        }
    }

    fn load(&mut self, addr: u16, bytes: &[u8]) {
        let start = usize::from(addr);
        self.mem[start..start + bytes.len()].copy_from_slice(bytes);
    }

    fn set_vector(&mut self, addr: u16, target: u16) {
        self.mem[usize::from(addr)] = (target >> 8) as u8;
        self.mem[usize::from(addr + 1)] = target as u8;
    }

    fn record_at(&mut self, at: u64) {
        if let Some(prev) = self.last_at
            && at < prev
        {
            self.monotonic_ok = false;
        }
        self.last_at = Some(at);
    }
}

impl Bus for TestBus {
    fn read(&mut self, address: u16, at: u64) -> u8 {
        self.record_at(at);
        self.mem[usize::from(address & 0x0FFF)]
    }

    fn write(&mut self, address: u16, value: u8, at: u64) {
        self.record_at(at);
        self.mem[usize::from(address & 0x0FFF)] = value;
    }

    fn read_port(&mut self, port_id: u8, at: u64) -> u8 {
        self.record_at(at);
        self.port_in[usize::from(port_id & 3)]
    }

    fn write_port(&mut self, port_id: u8, value: u8, ddr: u8, at: u64) {
        self.record_at(at);
        self.port_out.push((port_id, value, ddr, at));
    }

    fn irq(&mut self, at: u64) -> bool {
        self.record_at(at);
        self.irq
    }

    fn timer_pin(&mut self, at: u64) -> bool {
        self.record_at(at);
        self.timer_pin
    }

    fn timer_edges(&mut self, from: u64, to: u64) -> u32 {
        self.record_at(from);
        ((to - from) as u32) * self.timer_edges_per_cycle
    }

    fn read_adc(&mut self, channel: u8, at: u64) -> u8 {
        self.record_at(at);
        self.adc[usize::from(channel & 7)]
    }
}

#[test]
fn reset_vectors_and_model_parameters() {
    for (model, reset_vec, target, mask, ram_start, ram_size, sp_base) in [
        (Model::Mc6805P2, 0x07FE, 0x03C0, 0x07FF, 0x0040, 64, 0x60),
        (Model::Mc68705P3, 0x07FE, 0x0100, 0x07FF, 0x0010, 112, 0x40),
        (Model::Mc68705R3, 0x0FFE, 0x09AB, 0x0FFF, 0x0010, 112, 0x40),
        (Model::Mc68705U3, 0x0FFE, 0x0CDE, 0x0FFF, 0x0010, 112, 0x40),
    ] {
        assert_eq!(model.addr_mask(), mask);
        assert_eq!(model.ram_start(), ram_start);
        assert_eq!(model.ram_size(), ram_size);
        assert_eq!(model.sp_base(), sp_base);

        let mut bus = TestBus::new();
        // Set upper bits above address mask to verify reset masks PC properly.
        bus.set_vector(reset_vec, target | 0xF000);
        let mut cpu = Cpu::new(model);
        cpu.cc = cc::FIXED; // Clear I before reset
        cpu.sp = 0x70;
        cpu.ddr = [0xFF, 0xAA, 0x0F];
        cpu.reset(&mut bus);

        assert_eq!(cpu.pc, target);
        assert_eq!(cpu.sp, 0x7F);
        assert_eq!(cpu.cc & (cc::FIXED | cc::I), cc::FIXED | cc::I);
        assert_eq!(cpu.ddr, [0, 0, 0]);
        assert_eq!(cpu.tdr, 0xFF);
        assert_eq!(cpu.tcr, tcr::TIM);
        assert_eq!(cpu.prescaler, 0);
        assert!(bus.monotonic_ok);
    }

    // Verify P2 internal RAM excludes $0010..=$003F while P3 includes it.
    let mut p2 = Cpu::new(Model::Mc6805P2);
    p2.write_ram(0x0020, 0x55);
    p2.write_ram(0x0040, 0xAA);
    assert_eq!(p2.read_ram(0x0020), 0xFF);
    assert_eq!(p2.read_ram(0x0040), 0xAA);

    let mut p3 = Cpu::new(Model::Mc68705P3);
    p3.write_ram(0x0020, 0x55);
    assert_eq!(p3.read_ram(0x0020), 0x55);
}

#[test]
fn add_adc_sub_sbc_cmp_cpx_flags() {
    let mut bus = TestBus::new();

    // Exhaustive check of ADD/ADC H, N, Z, C across representative values including every nibble boundary.
    let samples = [0x00u8, 0x01, 0x07, 0x08, 0x0F, 0x10, 0x7F, 0x80, 0x8F, 0xF0, 0xFE, 0xFF];
    for &a in &samples {
        for &m in &samples {
            for carry_in in [false, true] {
                // ADD #$m (0xAB): ignores carry_in, sets H, N, Z, C.
                bus.load(0x0100, &[0xAB, m]);
                let mut cpu = Cpu::new(Model::Mc68705P3);
                cpu.pc = 0x0100;
                cpu.a = a;
                cpu.cc = cc::FIXED | cc::I | if carry_in { cc::C } else { 0 };
                assert_eq!(cpu.step(&mut bus), 2);
                let sum = u16::from(a) + u16::from(m);
                let res = sum as u8;
                assert_eq!(cpu.a, res);
                assert_eq!((cpu.cc & cc::H) != 0, (a & 0x0F) + (m & 0x0F) > 0x0F);
                assert_eq!((cpu.cc & cc::N) != 0, (res & 0x80) != 0);
                assert_eq!((cpu.cc & cc::Z) != 0, res == 0);
                assert_eq!((cpu.cc & cc::C) != 0, sum > 0xFF);
                assert_eq!(cpu.cc & cc::FIXED, cc::FIXED);

                // ADC #$m (0xA9): includes carry_in, sets H, N, Z, C.
                bus.load(0x0100, &[0xA9, m]);
                let mut cpu = Cpu::new(Model::Mc68705P3);
                cpu.pc = 0x0100;
                cpu.a = a;
                cpu.cc = cc::FIXED | cc::I | if carry_in { cc::C } else { 0 };
                assert_eq!(cpu.step(&mut bus), 2);
                let cin = u8::from(carry_in);
                let sum = u16::from(a) + u16::from(m) + u16::from(cin);
                let res = sum as u8;
                assert_eq!(cpu.a, res);
                assert_eq!((cpu.cc & cc::H) != 0, (a & 0x0F) + (m & 0x0F) + cin > 0x0F);
                assert_eq!((cpu.cc & cc::N) != 0, (res & 0x80) != 0);
                assert_eq!((cpu.cc & cc::Z) != 0, res == 0);
                assert_eq!((cpu.cc & cc::C) != 0, sum > 0xFF);

                // SUB #$m (0xA0): H must be preserved!
                for h_in in [false, true] {
                    bus.load(0x0100, &[0xA0, m]);
                    let mut cpu = Cpu::new(Model::Mc68705P3);
                    cpu.pc = 0x0100;
                    cpu.a = a;
                    cpu.cc = cc::FIXED | cc::I | if h_in { cc::H } else { 0 };
                    assert_eq!(cpu.step(&mut bus), 2);
                    let res = a.wrapping_sub(m);
                    assert_eq!(cpu.a, res);
                    assert_eq!((cpu.cc & cc::H) != 0, h_in);
                    assert_eq!((cpu.cc & cc::N) != 0, (res & 0x80) != 0);
                    assert_eq!((cpu.cc & cc::Z) != 0, res == 0);
                    assert_eq!((cpu.cc & cc::C) != 0, a < m);
                }

                // SBC #$m (0xA2): H must be preserved!
                bus.load(0x0100, &[0xA2, m]);
                let mut cpu = Cpu::new(Model::Mc68705P3);
                cpu.pc = 0x0100;
                cpu.a = a;
                cpu.cc = cc::FIXED | cc::I | cc::H | if carry_in { cc::C } else { 0 };
                assert_eq!(cpu.step(&mut bus), 2);
                let sub = u16::from(m) + u16::from(u8::from(carry_in));
                let res = u16::from(a).wrapping_sub(sub) as u8;
                assert_eq!(cpu.a, res);
                assert_ne!(cpu.cc & cc::H, 0);
                assert_eq!((cpu.cc & cc::N) != 0, (res & 0x80) != 0);
                assert_eq!((cpu.cc & cc::Z) != 0, res == 0);
                assert_eq!((cpu.cc & cc::C) != 0, u16::from(a) < sub);

                // CMP #$m (0xA1): A unchanged.
                bus.load(0x0100, &[0xA1, m]);
                let mut cpu = Cpu::new(Model::Mc68705P3);
                cpu.pc = 0x0100;
                cpu.a = a;
                assert_eq!(cpu.step(&mut bus), 2);
                let res = a.wrapping_sub(m);
                assert_eq!(cpu.a, a);
                assert_eq!((cpu.cc & cc::N) != 0, (res & 0x80) != 0);
                assert_eq!((cpu.cc & cc::Z) != 0, res == 0);
                assert_eq!((cpu.cc & cc::C) != 0, a < m);

                // CPX #$m (0xA3): X unchanged.
                bus.load(0x0100, &[0xA3, m]);
                let mut cpu = Cpu::new(Model::Mc68705P3);
                cpu.pc = 0x0100;
                cpu.x = a;
                assert_eq!(cpu.step(&mut bus), 2);
                let res = a.wrapping_sub(m);
                assert_eq!(cpu.x, a);
                assert_eq!((cpu.cc & cc::N) != 0, (res & 0x80) != 0);
                assert_eq!((cpu.cc & cc::Z) != 0, res == 0);
                assert_eq!((cpu.cc & cc::C) != 0, a < m);
            }
        }
    }
}

#[test]
fn logical_load_store_and_addressing_modes() {
    let mut bus = TestBus::new();

    // Test IX1 9-bit non-wrapping sum: offset $FF + X $FF = $01FE (NOT $00FE!).
    bus.mem[0x01FE] = 0xA5;
    bus.mem[0x00FE] = 0x11;
    // $0100: LDX #$FF ; LDA $FF,X ; AND #$0F ; ORA #$50 ; EOR #$FF ; BIT #$0F ; STA $20 ; STX $21
    bus.load(
        0x0100,
        &[
            0xAE, 0xFF, // LDX #$FF (2)
            0xE6, 0xFF, // LDA $FF,X -> reads $01FE = $A5 (5)
            0xA4, 0x0F, // AND #$0F -> $05 (2)
            0xAA, 0x50, // ORA #$50 -> $55 (2)
            0xA8, 0xFF, // EOR #$FF -> $AA (2)
            0xA5, 0x05, // BIT #$05 -> $AA & $05 = 0 -> Z=1, N=0, A still $AA (2)
            0xB7, 0x20, // STA $20 -> writes $AA, sets N=1, Z=0 (5)
            0xBF, 0x21, // STX $21 -> writes $FF, sets N=1, Z=0 (5)
        ],
    );

    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100;
    cpu.cc = cc::FIXED | cc::I | cc::C | cc::H;

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.x, 0xFF);
    assert_eq!(cpu.cc & (cc::N | cc::Z | cc::C | cc::H), cc::N | cc::C | cc::H);

    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.a, 0xA5);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.a, 0x05);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.a, 0x55);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.a, 0xAA);
    assert_ne!(cpu.cc & cc::N, 0);

    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.a, 0xAA);
    assert_eq!(cpu.cc & (cc::N | cc::Z | cc::C | cc::H), cc::Z | cc::C | cc::H);

    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.read_ram(0x20), 0xAA);
    assert_eq!(cpu.cc & (cc::N | cc::Z | cc::C | cc::H), cc::N | cc::C | cc::H);

    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.read_ram(0x21), 0xFF);

    // Test EXT (0xC6, 5 cycles), IX2 (0xD6, 6 cycles), IX (0xF6, 4 cycles), and stores.
    bus.mem[0x0345] = 0x33;
    bus.mem[0x0405] = 0x77;
    bus.load(
        0x0120,
        &[
            0xC6, 0x03, 0x45, // LDA $0345 (5)
            0xAE, 0x05, // LDX #$05 (2)
            0xD6, 0x04, 0x00, // LDA $0400,X -> $0405 = $77 (6)
            0xD7, 0x05, 0x00, // STA $0500,X -> $0505 = $77 (7)
            0xC7, 0x05, 0x10, // STA $0510 (6)
            0xAE, 0x20, // LDX #$20 (2)
            0xF6, // LDA ,X -> reads RAM $20 = $AA (4)
            0xE7, 0x02, // STA $02,X -> writes RAM $22 = $AA (6)
            0xF7, // STA ,X -> writes RAM $20 (5)
            0xFF, // STX ,X -> writes RAM $20 = $20 (5)
        ],
    );
    cpu.pc = 0x0120;
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.a, 0x33);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.a, 0x77);
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(bus.mem[0x0505], 0x77);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(bus.mem[0x0510], 0x77);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.a, 0xAA);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.read_ram(0x22), 0xAA);
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.read_ram(0x20), 0xAA);
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.read_ram(0x20), 0x20);
}

#[test]
fn rmw_operations_and_cycles_across_modes() {
    let mut bus = TestBus::new();

    // Test every RMW operation on A (0x4x, 4 cycles) and X (0x5x, 4 cycles).
    let mut run_a = |op: u8, a_in: u8, c_in: bool| -> (u8, u8, u32) {
        bus.load(0x0100, &[op]);
        let mut cpu = Cpu::new(Model::Mc68705P3);
        cpu.pc = 0x0100;
        cpu.a = a_in;
        cpu.cc = cc::FIXED | cc::I | if c_in { cc::C } else { 0 };
        let cyc = cpu.step(&mut bus);
        (cpu.a, cpu.cc, cyc)
    };

    // NEG
    let (res, f, cyc) = run_a(0x40, 0x00, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z));
    let (res, f, cyc) = run_a(0x40, 0x80, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x80, 4, cc::N | cc::C));
    let (res, f, cyc) = run_a(0x40, 0x01, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0xFF, 4, cc::N | cc::C));

    // COM: always sets C = 1.
    let (res, f, cyc) = run_a(0x43, 0xFF, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z | cc::C));
    let (res, f, cyc) = run_a(0x43, 0x55, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0xAA, 4, cc::N | cc::C));

    // LSR: N = 0 always.
    let (res, f, cyc) = run_a(0x44, 0x81, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x40, 4, cc::C));
    let (res, f, cyc) = run_a(0x44, 0x01, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z | cc::C));

    // ROR through carry.
    let (res, f, cyc) = run_a(0x46, 0x02, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x81, 4, cc::N));
    let (res, f, cyc) = run_a(0x46, 0x01, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z | cc::C));

    // ASR preserves sign bit.
    let (res, f, cyc) = run_a(0x47, 0x81, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0xC0, 4, cc::N | cc::C));
    let (res, f, cyc) = run_a(0x47, 0x40, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x20, 4, 0));

    // ASL
    let (res, f, cyc) = run_a(0x48, 0x80, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z | cc::C));
    let (res, f, cyc) = run_a(0x48, 0x40, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x80, 4, cc::N));

    // ROL through carry.
    let (res, f, cyc) = run_a(0x49, 0x80, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x01, 4, cc::C));

    // DEC / INC / TST / CLR preserve C.
    let (res, f, cyc) = run_a(0x4A, 0x00, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0xFF, 4, cc::N | cc::C));
    let (res, f, cyc) = run_a(0x4C, 0xFF, false);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z));
    let (res, f, cyc) = run_a(0x4D, 0x80, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x80, 4, cc::N | cc::C));
    let (res, f, cyc) = run_a(0x4F, 0x55, true);
    assert_eq!((res, cyc, f & (cc::N | cc::Z | cc::C)), (0x00, 4, cc::Z | cc::C));

    // Verify memory RMW & TST exact HMOS cycle counts:
    // DIR RMW = 6, DIR TST = 4; IX1 RMW = 7, IX1 TST = 5; IX RMW = 6, IX TST = 4; X RMW = 4.
    bus.load(
        0x0100,
        &[
            0x3C, 0x30, // INC $30 (6)
            0x3D, 0x30, // TST $30 (4)
            0x6C, 0x10, // INC $10,X (7)
            0x6D, 0x10, // TST $10,X (5)
            0x7C, // INC ,X (6)
            0x7D, // TST ,X (4)
            0x5C, // INCX (4)
            0x3F, 0x30, // CLR $30 (6)
        ],
    );
    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100;
    cpu.x = 0x20;
    cpu.write_ram(0x30, 0x05);
    cpu.write_ram(0x20, 0x7F);

    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.read_ram(0x30), 0x06);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.cc & (cc::N | cc::Z), 0);
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(cpu.read_ram(0x30), 0x07);
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.read_ram(0x20), 0x80);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_ne!(cpu.cc & cc::N, 0);
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.x, 0x21);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.read_ram(0x30), 0x00);
    assert_ne!(cpu.cc & cc::Z, 0);
}

#[test]
fn bit_manipulation_and_brset_brclr_carry() {
    let mut bus = TestBus::new();

    for bit in 0..8u8 {
        let bset_op = 0x10 | (bit << 1);
        let bclr_op = 0x11 | (bit << 1);
        let brset_op = bit << 1;
        let brclr_op = 0x01 | (bit << 1);

        // BSET sets only `bit`, preserves CC, takes 7 cycles.
        bus.load(0x0100, &[bset_op, 0x30, bclr_op, 0x30]);
        let mut cpu = Cpu::new(Model::Mc68705P3);
        cpu.pc = 0x0100;
        cpu.cc = cc::FIXED | cc::I | cc::N | cc::Z;
        let saved_cc = cpu.cc;
        assert_eq!(cpu.step(&mut bus), 7);
        assert_eq!(cpu.read_ram(0x30), 1 << bit);
        assert_eq!(cpu.cc, saved_cc);

        // BCLR clears only `bit`, preserves CC, takes 7 cycles.
        assert_eq!(cpu.step(&mut bus), 7);
        assert_eq!(cpu.read_ram(0x30), 0);
        assert_eq!(cpu.cc, saved_cc);

        // BRSET when bit is 1 -> branches, C = 1, 10 cycles.
        bus.load(0x0100, &[brset_op, 0x30, 0x10]);
        cpu.pc = 0x0100;
        cpu.cc = cc::FIXED | cc::I;
        cpu.write_ram(0x30, 1 << bit);
        assert_eq!(cpu.step(&mut bus), 10);
        assert_eq!(cpu.pc, 0x0113);
        assert_ne!(cpu.cc & cc::C, 0);

        // BRSET when bit is 0 -> no branch, C = 0, 10 cycles.
        cpu.pc = 0x0100;
        cpu.cc = cc::FIXED | cc::I | cc::C;
        cpu.write_ram(0x30, !(1 << bit));
        assert_eq!(cpu.step(&mut bus), 10);
        assert_eq!(cpu.pc, 0x0103);
        assert_eq!(cpu.cc & cc::C, 0);

        // BRCLR when bit is 0 -> branches, C = 0, 10 cycles.
        bus.load(0x0100, &[brclr_op, 0x30, (-4i8) as u8]);
        cpu.pc = 0x0100;
        cpu.cc = cc::FIXED | cc::I | cc::C;
        cpu.write_ram(0x30, !(1 << bit));
        assert_eq!(cpu.step(&mut bus), 10);
        assert_eq!(cpu.pc, 0x00FF);
        assert_eq!(cpu.cc & cc::C, 0);

        // BRCLR when bit is 1 -> no branch, C = 1, 10 cycles!
        cpu.pc = 0x0100;
        cpu.cc = cc::FIXED | cc::I;
        cpu.write_ram(0x30, 1 << bit);
        assert_eq!(cpu.step(&mut bus), 10);
        assert_eq!(cpu.pc, 0x0103);
        assert_ne!(cpu.cc & cc::C, 0);
    }
}

#[test]
fn all_relative_branches_including_bil_bih() {
    let mut bus = TestBus::new();

    let cases: &[(u8, u8, bool, bool)] = &[
        (0x20, 0, false, true),      // BRA
        (0x21, 0, false, false),     // BRN
        (0x22, 0, false, true),      // BHI (C=0,Z=0)
        (0x22, cc::C, false, false), // BHI (C=1)
        (0x22, cc::Z, false, false), // BHI (Z=1)
        (0x23, cc::Z, false, true),  // BLS (Z=1)
        (0x23, 0, false, false),     // BLS (C=0,Z=0)
        (0x24, 0, false, true),      // BCC
        (0x24, cc::C, false, false), // BCC
        (0x25, cc::C, false, true),  // BCS
        (0x25, 0, false, false),     // BCS
        (0x26, 0, false, true),      // BNE
        (0x26, cc::Z, false, false), // BNE
        (0x27, cc::Z, false, true),  // BEQ
        (0x27, 0, false, false),     // BEQ
        (0x28, 0, false, true),      // BHCC
        (0x28, cc::H, false, false), // BHCC
        (0x29, cc::H, false, true),  // BHCS
        (0x29, 0, false, false),     // BHCS
        (0x2A, 0, false, true),      // BPL
        (0x2A, cc::N, false, false), // BPL
        (0x2B, cc::N, false, true),  // BMI
        (0x2B, 0, false, false),     // BMI
        (0x2C, 0, false, true),      // BMC (I=0)
        (0x2C, cc::I, false, false), // BMC (I=1)
        (0x2D, cc::I, false, true),  // BMS (I=1)
        (0x2D, 0, false, false),     // BMS (I=0)
        (0x2E, cc::I, true, true),   // BIL (/INT low)
        (0x2E, cc::I, false, false), // BIL (/INT high)
        (0x2F, cc::I, false, true),  // BIH (/INT high)
        (0x2F, cc::I, true, false),  // BIH (/INT low)
    ];

    for &(op, flags, irq_low, expect_branch) in cases {
        bus.irq = irq_low;
        bus.load(0x0100, &[op, 0x20]);
        let mut cpu = Cpu::new(Model::Mc68705P3);
        cpu.pc = 0x0100;
        cpu.cc = cc::FIXED | flags;
        // Keep I=1 if irq_low so BIL/BIH actually executes rather than taking INT.
        if irq_low {
            cpu.cc |= cc::I;
        }
        assert_eq!(cpu.step(&mut bus), 4, "op={op:#04X}");
        let expected_pc = if expect_branch { 0x0122 } else { 0x0102 };
        assert_eq!(cpu.pc, expected_pc, "op={op:#04X} flags={flags:#04X} irq={irq_low}");
    }
}

#[test]
fn control_jumps_subroutines_and_stack_wrapping() {
    let mut bus = TestBus::new();

    // Test TAX, TXA, CLC, SEC, CLI, SEI, RSP, NOP (all 2 cycles).
    bus.load(0x0100, &[0x97, 0x99, 0x98, 0x9A, 0x9B, 0x9C, 0x9D, 0x9F]);
    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100;
    cpu.a = 0x42;
    cpu.sp = 0x55;
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.x, 0x42);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_ne!(cpu.cc & cc::C, 0);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.cc & cc::C, 0);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.cc & cc::I, 0);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_ne!(cpu.cc & cc::I, 0);
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.sp, 0x7F);
    assert_eq!(cpu.step(&mut bus), 2);
    cpu.a = 0;
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.a, 0x42);

    // Test BSR (8), JSR DIR (7), EXT (8), IX2 (9), IX1 (8), IX (7), RTS (6), and JMP cycles.
    bus.load(
        0x0100,
        &[
            0xAD, 0x0E, // BSR +14 -> $0110 (8)
            0xCD, 0x01, 0x10, // JSR $0110 (8)
            0xDD, 0x01, 0x00, // JSR $0100,X (9)
            0xED, 0x00, // JSR $00,X (8) -> $0010 (internal RAM!)
            0xFD, // JSR ,X (7) -> $0010
            0xBD, 0x10, // JSR $10 (7) -> $0010
            0xCC, 0x02, 0x00, // JMP $0200 (4)
        ],
    );
    bus.load(0x0110, &[0x81]); // RTS (6)
    bus.load(
        0x0200,
        &[
            0xBC, 0x10, // JMP $10 (3)
            0xDC, 0x02, 0x00, // JMP $0200,X (5)
            0xEC, 0x00, // JMP $00,X (4)
            0xFC, // JMP ,X (3)
        ],
    );
    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.write_ram(0x10, 0x81); // RTS in internal RAM!
    cpu.pc = 0x0100;
    cpu.x = 0x10;

    // BSR -> $0110, return addr $0102 pushed as PCL at $7F, PCH at $7E.
    assert_eq!(cpu.step(&mut bus), 8);
    assert_eq!(cpu.pc, 0x0110);
    assert_eq!(cpu.sp, 0x7D);
    assert_eq!(cpu.read_ram(0x7F), 0x02);
    assert_eq!(cpu.read_ram(0x7E), 0x01);
    assert_eq!(cpu.step(&mut bus), 6); // RTS
    assert_eq!(cpu.pc, 0x0102);
    assert_eq!(cpu.sp, 0x7F);

    // JSR EXT (8) + RTS (6)
    assert_eq!(cpu.step(&mut bus), 8);
    assert_eq!(cpu.pc, 0x0110);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.pc, 0x0105);

    // JSR IX2 (9) + RTS (6)
    assert_eq!(cpu.step(&mut bus), 9);
    assert_eq!(cpu.pc, 0x0110);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.pc, 0x0108);

    // JSR IX1 into internal RAM ($0010) (8) + RTS from internal RAM (6)
    assert_eq!(cpu.step(&mut bus), 8);
    assert_eq!(cpu.pc, 0x0010);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.pc, 0x010A);

    // JSR IX (7) + RTS (6)
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(cpu.pc, 0x0010);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.pc, 0x010B);

    // JSR DIR (7) + RTS (6)
    assert_eq!(cpu.step(&mut bus), 7);
    assert_eq!(cpu.pc, 0x0010);
    assert_eq!(cpu.step(&mut bus), 6);
    assert_eq!(cpu.pc, 0x010D);

    // JMP EXT (4)
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.pc, 0x0200);
    // JMP DIR (3)
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x0010);
    // JMP IX2 (5)
    cpu.pc = 0x0202;
    assert_eq!(cpu.step(&mut bus), 5);
    assert_eq!(cpu.pc, 0x0210);
    // JMP IX1 (4)
    cpu.pc = 0x0205;
    assert_eq!(cpu.step(&mut bus), 4);
    assert_eq!(cpu.pc, 0x0010);
    // JMP IX (3)
    cpu.pc = 0x0207;
    assert_eq!(cpu.step(&mut bus), 3);
    assert_eq!(cpu.pc, 0x0010);

    // Verify stack pointer wraps at $60..=$7F on Mc6805P2 and $40..=$7F on Mc68705P3.
    bus.load(0x0100, &[0xAD, (-2i8) as u8]); // BSR $0100 (pushes 2 bytes repeatedly)
    let mut p2 = Cpu::new(Model::Mc6805P2);
    p2.pc = 0x0100;
    p2.sp = 0x60;
    p2.step(&mut bus);
    assert_eq!(p2.sp, 0x7E); // $60 -> $7F -> $7E

    let mut p3 = Cpu::new(Model::Mc68705P3);
    p3.pc = 0x0100;
    p3.sp = 0x40;
    p3.step(&mut bus);
    assert_eq!(p3.sp, 0x7E); // $40 -> $7F -> $7E
}

#[test]
fn swi_irq_timer_stack_frame_rti_and_priority() {
    let mut bus = TestBus::new();
    bus.set_vector(0x07F8, 0x0300); // TIMER
    bus.set_vector(0x07FA, 0x0400); // INT
    bus.set_vector(0x07FC, 0x0500); // SWI
    bus.load(0x0100, &[0x83]); // SWI
    bus.load(0x0500, &[0xA6, 0x99, 0x80]); // LDA #$99 ; RTI

    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100;
    cpu.a = 0x12;
    cpu.x = 0x34;
    cpu.cc = cc::FIXED | cc::H | cc::C; // I = 0
    // SWI executes even if I = 1, let's test with I = 0 first and verify stack frame.
    assert_eq!(cpu.step(&mut bus), 11);
    assert_eq!(cpu.pc, 0x0500);
    assert_eq!(cpu.sp, 0x7A); // 5 bytes pushed: $7F..$7B
    assert_eq!(cpu.cc & cc::I, cc::I);

    // Verify exact Motorola M6805 stack push order: PCL, PCH, X, A, CC.
    assert_eq!(cpu.read_ram(0x7F), 0x01); // PCL (return addr = $0101)
    assert_eq!(cpu.read_ram(0x7E), 0x01); // PCH
    assert_eq!(cpu.read_ram(0x7D), 0x34); // X
    assert_eq!(cpu.read_ram(0x7C), 0x12); // A
    assert_eq!(cpu.read_ram(0x7B), cc::FIXED | cc::H | cc::C); // saved CC

    // Clobber A in handler, then RTI restores CC, A, X, PC.
    assert_eq!(cpu.step(&mut bus), 2);
    assert_eq!(cpu.a, 0x99);
    assert_eq!(cpu.step(&mut bus), 9); // RTI
    assert_eq!(cpu.pc, 0x0101);
    assert_eq!(cpu.a, 0x12);
    assert_eq!(cpu.x, 0x34);
    assert_eq!(cpu.cc, cc::FIXED | cc::H | cc::C);
    assert_eq!(cpu.sp, 0x7F);

    // Priority test: when both external INT and TIMER IRQ are pending and CC.I == 0, INT wins!
    bus.irq = true;
    cpu.tcr = tcr::TIR; // TIR = 1, TIM = 0
    cpu.cc = cc::FIXED; // I = 0
    cpu.pc = 0x0150;
    assert_eq!(cpu.step(&mut bus), 11);
    assert_eq!(cpu.pc, 0x0400); // External INT vector won over Timer!

    // Now clear INT, re-enable interrupts -> Timer IRQ runs!
    bus.irq = false;
    cpu.cc = cc::FIXED; // I = 0
    assert_eq!(cpu.step(&mut bus), 11);
    assert_eq!(cpu.pc, 0x0300); // Timer vector!

    // Test R3/U3 vector addresses ($0FF8 Timer / INT2, $0FFA INT, $0FFC SWI) and MISC register.
    let mut r3 = Cpu::new(Model::Mc68705R3);
    bus.set_vector(0x0FF8, 0x0A00);
    bus.set_vector(0x0FFA, 0x0B00);
    bus.set_vector(0x0FFC, 0x0C00);
    bus.load(
        0x0A00,
        &[
            0xB6, 0x0A, // LDA MISC -> bit 7 (INT2_REQ) set, bit 6 (INT2_MASK) clear
            0xA6, 0x80, // LDA #$80 -> writing 1 to bit 7 preserves INT2_REQ
            0xB7, 0x0A, // STA MISC
            0xA6, 0x40, // LDA #$40 -> writing 0 to bit 7 clears INT2_REQ, sets INT2_MASK
            0xB7, 0x0A, // STA MISC
            0xB6, 0x0B, // LDA PCR -> $FF
        ],
    );
    r3.cc = cc::FIXED; // I = 0
    r3.misc = 0x3F; // INT2_MASK = 0
    r3.trigger_int2();
    assert_eq!(r3.step(&mut bus), 11);
    assert_eq!(r3.pc, 0x0A00);
    r3.step(&mut bus); // LDA MISC
    assert_eq!(r3.a & (misc::INT2_REQ | misc::INT2_MASK), misc::INT2_REQ);
    r3.step(&mut bus); // LDA #$80
    r3.step(&mut bus); // STA MISC
    assert_ne!(r3.misc & misc::INT2_REQ, 0);
    r3.step(&mut bus); // LDA #$40
    r3.step(&mut bus); // STA MISC
    assert_eq!(r3.misc & (misc::INT2_REQ | misc::INT2_MASK), misc::INT2_MASK);
    r3.step(&mut bus); // LDA PCR
    assert_eq!(r3.a, 0xFF);
}

#[test]
fn ports_and_ddr_semantics() {
    let mut bus = TestBus::new();
    bus.port_in = [0xA5, 0x3C, 0xFF, 0x69];

    // Write latch while DDRA=0 (input), read back external pins, then enable lower nibble output,
    // verify mixed readback and write_port notifications, and verify DDRA reads back $FF.
    bus.load(
        0x0100,
        &[
            0xA6, 0x5A, // LDA #$5A
            0xB7, 0x00, // STA PORTA (latch=$5A, ddr=$00 -> driven $FF)
            0xB6, 0x00, // LDA PORTA (all inputs -> reads ext $A5)
            0xA6, 0x0F, // LDA #$0F
            0xB7, 0x04, // STA DDRA (lower nibble outputs -> driven $FA)
            0xB6, 0x00, // LDA PORTA -> (0x5A & 0x0F) | (0xA5 & 0xF0) = 0xAA
            0xB6, 0x04, // LDA DDRA -> write-only reads $FF
            0xA6, 0xFF, // LDA #$FF
            0xB7, 0x06, // STA DDRC (on P3 masked to $0F)
            0xA6, 0x05, // LDA #$05
            0xB7, 0x02, // STA PORTC -> upper 4 bits read as 1 ($F5)
            0xB6, 0x02, // LDA PORTC -> $F5
            0xB6, 0x03, // LDA PORTD -> unused on P3 ($FF)
        ],
    );

    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100;
    cpu.step(&mut bus); // LDA #$5A
    cpu.step(&mut bus); // STA PORTA
    assert_eq!(
        bus.port_out.last().copied().map(|(p, v, d, _)| (p, v, d)),
        Some((port::A, 0xFF, 0x00))
    );
    cpu.step(&mut bus); // LDA PORTA
    assert_eq!(cpu.a, 0xA5);
    cpu.step(&mut bus); // LDA #$0F
    cpu.step(&mut bus); // STA DDRA
    assert_eq!(
        bus.port_out.last().copied().map(|(p, v, d, _)| (p, v, d)),
        Some((port::A, 0xFA, 0x0F))
    );
    cpu.step(&mut bus); // LDA PORTA
    assert_eq!(cpu.a, 0xAA);
    cpu.step(&mut bus); // LDA DDRA
    assert_eq!(cpu.a, 0xFF);
    cpu.step(&mut bus); // LDA #$FF
    cpu.step(&mut bus); // STA DDRC
    assert_eq!(cpu.ddr[2], 0x0F);
    cpu.step(&mut bus); // LDA #$05
    cpu.step(&mut bus); // STA PORTC
    cpu.step(&mut bus); // LDA PORTC
    assert_eq!(cpu.a, 0xF5);
    cpu.step(&mut bus); // LDA PORTD
    assert_eq!(cpu.a, 0xFF);

    // On R3: 8-bit Port C, input-only Port D, and A/D converter ACR/ARR.
    bus.load(
        0x0100,
        &[
            0xA6, 0xFF, // LDA #$FF
            0xB7, 0x06, // STA DDRC (full 8-bit on R3)
            0xA6, 0x42, // LDA #$42
            0xB7, 0x02, // STA PORTC
            0xB6, 0x02, // LDA PORTC -> $42
            0xB6, 0x03, // LDA PORTD -> $69
            0xA6, 0x03, // LDA #$03 (ADC channel 3)
            0xB7, 0x0E, // STA ACR
            0xB6, 0x0E, // LDA ACR -> $83 (bit 7 complete set)
            0xB6, 0x0F, // LDA ARR -> bus.adc[3] = $43
        ],
    );
    let mut r3 = Cpu::new(Model::Mc68705R3);
    r3.pc = 0x0100;
    r3.step(&mut bus);
    r3.step(&mut bus);
    assert_eq!(r3.ddr[2], 0xFF);
    r3.step(&mut bus);
    r3.step(&mut bus);
    r3.step(&mut bus);
    assert_eq!(r3.a, 0x42);
    r3.step(&mut bus);
    assert_eq!(r3.a, 0x69);
    r3.step(&mut bus);
    r3.step(&mut bus);
    r3.step(&mut bus);
    assert_eq!(r3.a, 0x83);
    r3.step(&mut bus);
    assert_eq!(r3.a, 0x43);
}

#[test]
fn timer_prescaler_modes_tir_and_irq() {
    let mut bus = TestBus::new();

    // Test all 8 prescaler divide ratios (2^0 .. 2^7) in internal mode.
    for ps in 0..8u8 {
        let div = 1u64 << ps;
        let mut cpu = Cpu::new(Model::Mc68705P3);
        cpu.pc = 0x0100; // NOPs (2 cycles each)
        cpu.tdr = 3;
        cpu.tcr = tcr::TIM | ps; // internal clock, IRQ masked
        cpu.prescaler = 0;

        // Run for 3 * div cycles (use multiples of 2 cycles).
        let target = 3 * div;
        let run_cycles = if target.is_multiple_of(2) { target } else { target + 1 };
        cpu.run(&mut bus, run_cycles);
        assert_ne!(cpu.tcr & tcr::TIR, 0, "ps={ps} should have set TIR");
        assert_eq!(cpu.tdr, 3u8.wrapping_sub((run_cycles / div) as u8), "ps={ps}");
    }

    // Verify TIR is NOT set on 0x00 -> 0xFF, only on 0x01 -> 0x00.
    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100; // NOP (2 cycles)
    cpu.tdr = 0x00;
    cpu.tcr = tcr::TIM; // ps=0 (div=1), TIR=0
    cpu.step(&mut bus); // 2 cycles: 0x00 -> 0xFF -> 0xFE
    assert_eq!(cpu.tdr, 0xFE);
    assert_eq!(cpu.tcr & tcr::TIR, 0);

    // Verify PSC clears prescaler, reads back 0, and TIR write-1 leaves unchanged / write-0 clears.
    bus.load(
        0x0100,
        &[
            0xA6, 0xCC, // LDA #$CC (TIR=1, TIM=1, PSC=1, PS=4)
            0xB7, 0x09, // STA TCR
            0xB6, 0x09, // LDA TCR
            0xA6, 0x44, // LDA #$44 (TIR=0 -> clears TIR)
            0xB7, 0x09, // STA TCR
            0xB6, 0x09, // LDA TCR
        ],
    );
    let mut cpu = Cpu::new(Model::Mc68705P3);
    cpu.pc = 0x0100;
    cpu.tcr = tcr::TIR | tcr::TIM;
    cpu.prescaler = 0x37;
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.prescaler, 0);
    assert_ne!(cpu.tcr & tcr::TIR, 0); // Writing 1 to bit 7 kept TIR set.
    assert_eq!(cpu.tcr & tcr::PSC, 0); // PSC always reads 0.
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0xC4);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    assert_eq!(cpu.tcr & tcr::TIR, 0); // Writing 0 cleared TIR.
    cpu.step(&mut bus);
    assert_eq!(cpu.a, 0x44);

    // Gated internal mode (TIN=0, TIE=1): stops when timer_pin=false, runs when true.
    let mut cpu = Cpu::new(Model::Mc68705P3);
    bus.load(0x0100, &[0x9D; 16]);
    cpu.pc = 0x0100;
    cpu.tdr = 10;
    cpu.tcr = tcr::TIM | tcr::TIE;
    bus.timer_pin = false;
    cpu.step(&mut bus); // 2 cycles gated off
    assert_eq!(cpu.tdr, 10);
    bus.timer_pin = true;
    cpu.step(&mut bus); // 2 cycles gated on
    assert_eq!(cpu.tdr, 8);

    // Stopped mode (TIN=1, TIE=0): never clocks.
    cpu.tcr = tcr::TIM | tcr::TIN;
    cpu.step(&mut bus);
    assert_eq!(cpu.tdr, 8);

    // External clock mode (TIN=1, TIE=1): counts Bus::timer_edges and Cpu::pulse_timer.
    cpu.tcr = tcr::TIM | tcr::TIN | tcr::TIE;
    bus.timer_edges_per_cycle = 1;
    cpu.step(&mut bus); // 2 cycles * 1 edge/cycle = 2 decrements
    assert_eq!(cpu.tdr, 6);
    bus.timer_edges_per_cycle = 0;
    cpu.pulse_timer(6); // 6 -> 0 sets TIR
    assert_eq!(cpu.tdr, 0);
    assert_ne!(cpu.tcr & tcr::TIR, 0);
}

#[test]
fn all_256_opcodes_never_panic_and_run_matches_step() {
    let mut bus = TestBus::new();
    bus.set_vector(0x07FC, 0x0200);
    for op in 0..=255u8 {
        bus.load(0x0100, &[op, 0x20, 0x02]);
        let mut cpu = Cpu::new(Model::Mc68705P3);
        cpu.pc = 0x0100;
        let cyc = cpu.step(&mut bus);
        assert!((2..=11).contains(&cyc), "op={op:#04X} returned unexpected cycles={cyc}");
    }

    // Verify Cpu::run produces identical state to calling Cpu::step in a loop.
    let mut bus1 = TestBus::new();
    bus1.set_vector(0x07FE, 0x0100);
    bus1.load(
        0x0100,
        &[
            0xA6,
            0x01, // LDA #$01
            0xAB,
            0x03, // ADD #$03
            0xB7,
            0x20, // STA $20
            0x3C,
            0x20, // INC $20
            0x20,
            (-8i8) as u8, // BRA $0102
        ],
    );
    let mut bus2 = bus1.clone();
    let mut cpu1 = Cpu::new(Model::Mc68705P3);
    let mut cpu2 = Cpu::new(Model::Mc68705P3);
    cpu1.reset(&mut bus1);
    cpu2.reset(&mut bus2);

    cpu1.run(&mut bus1, 200);
    while cpu2.cycles() < 200 {
        cpu2.step(&mut bus2);
    }
    assert_eq!(cpu1, cpu2);
    assert!(bus1.monotonic_ok);
}
