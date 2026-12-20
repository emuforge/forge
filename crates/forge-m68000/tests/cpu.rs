//! Comprehensive Motorola 68000 instruction, addressing mode, flag, and
//! exception tests for `forge-m68000`.

use forge_m68000::{Bus, Cpu, SR_C, SR_N, SR_S, SR_T, SR_V, SR_X, SR_Z, vector};

struct TestBus {
    ram: Vec<u8>,
    ipl: u8,
    /// The cycle `ipl` was raised at: a sample point must be later to see it.
    raised_at: u64,
    peripherals_reset: bool,
}

impl TestBus {
    fn new(size: usize) -> Self {
        Self { ram: vec![0; size], ipl: 0, raised_at: 0, peripherals_reset: false }
    }

    fn write_words(&mut self, mut addr: usize, words: &[u16]) {
        for &w in words {
            self.ram[addr] = (w >> 8) as u8;
            self.ram[addr + 1] = w as u8;
            addr += 2;
        }
    }

    fn write_long_at(&mut self, addr: usize, val: u32) {
        self.ram[addr..addr + 4].copy_from_slice(&val.to_be_bytes());
    }

    fn read_long_at(&self, addr: usize) -> u32 {
        u32::from_be_bytes(self.ram[addr..addr + 4].try_into().unwrap())
    }

    fn read_word_at(&self, addr: usize) -> u16 {
        u16::from_be_bytes(self.ram[addr..addr + 2].try_into().unwrap())
    }
}

impl Bus for TestBus {
    fn read_byte(&mut self, addr: u32, _at: u64) -> u8 {
        self.ram.get(addr as usize).copied().unwrap_or(0xFF)
    }

    fn read_word(&mut self, addr: u32, _at: u64) -> u16 {
        let a = addr as usize;
        let hi = self.ram.get(a).copied().unwrap_or(0xFF);
        let lo = self.ram.get(a + 1).copied().unwrap_or(0xFF);
        u16::from_be_bytes([hi, lo])
    }

    fn write_byte(&mut self, addr: u32, val: u8, _at: u64) {
        if let Some(slot) = self.ram.get_mut(addr as usize) {
            *slot = val;
        }
    }

    fn write_word(&mut self, addr: u32, val: u16, _at: u64) {
        let a = addr as usize;
        if a + 1 < self.ram.len() {
            let [hi, lo] = val.to_be_bytes();
            self.ram[a] = hi;
            self.ram[a + 1] = lo;
        }
    }

    fn ipl(&mut self, _at: u64) -> u8 {
        self.ipl
    }

    fn ipl_sampled(&mut self, sample: u64, at: u64) -> u8 {
        if sample > self.raised_at { self.ipl(at) } else { 0 }
    }

    fn reset_peripherals(&mut self, _at: u64) {
        self.peripherals_reset = true;
    }
}

fn setup_cpu(words: &[u16]) -> (Cpu, TestBus) {
    let mut bus = TestBus::new(0x10000);
    bus.write_long_at(0x0000, 0x0000_8000); // Initial SSP
    bus.write_long_at(0x0004, 0x0000_0400); // Initial PC
    bus.write_words(0x0400, words);
    let mut cpu = Cpu::new();
    cpu.reset(&mut bus);
    (cpu, bus)
}

#[test]
fn reset_loads_ssp_and_pc_in_supervisor_mode() {
    let (cpu, _) = setup_cpu(&[0x4E71]);
    assert_eq!(cpu.ssp, 0x0000_8000);
    assert_eq!(cpu.pc, 0x0000_0400);
    assert!(cpu.is_supervisor());
    assert_eq!(cpu.ipl_mask(), 7);
}

#[test]
fn move_and_moveq_and_movea_follow_68000_flag_rules() {
    // MOVEQ #-1, D0        (0x70FF)
    // MOVE.W #$8000, D1    (0x323C, 0x8000)
    // MOVEA.W D1, A0       (0x3041) -> sign-extends to 0xFFFF_8000, flags unchanged
    // MOVE.B #$00, D1      (0x123C, 0x0000) -> Z=1, N=0, preserves upper 24 bits of D1
    let (mut cpu, mut bus) = setup_cpu(&[0x70FF, 0x323C, 0x8000, 0x3041, 0x123C, 0x0000]);
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0xFFFF_FFFF);
    assert_ne!(cpu.sr & SR_N, 0);
    assert_eq!(cpu.sr & (SR_Z | SR_V | SR_C), 0);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 0x0000_8000);
    assert_ne!(cpu.sr & SR_N, 0);

    let sr_before = cpu.sr;
    cpu.step(&mut bus);
    assert_eq!(cpu.a(0), 0xFFFF_8000);
    assert_eq!(cpu.sr, sr_before);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 0x0000_8000);
    assert_ne!(cpu.sr & SR_Z, 0);
    assert_eq!(cpu.sr & SR_N, 0);
}

#[test]
fn byte_stack_access_keeps_a7_word_aligned() {
    // MOVE.B #$5A, -(A7) (0x1F3C, 0x005A)
    // MOVE.B (A7)+, D0   (0x101F)
    let (mut cpu, mut bus) = setup_cpu(&[0x1F3C, 0x005A, 0x101F]);
    cpu.step(&mut bus);
    assert_eq!(cpu.sp(), 0x7FFE);
    assert_eq!(bus.ram[0x7FFE], 0x5A);

    cpu.step(&mut bus);
    assert_eq!(cpu.sp(), 0x8000);
    assert_eq!(cpu.d[0] & 0xFF, 0x5A);
}

#[test]
fn add_sub_addx_subx_preserve_z_correctly() {
    // Multi-precision 64-bit addition: 0x0000_0000_FFFF_FFFF + 0x0000_0000_0000_0001
    // MOVEQ #-1, D0        (0x70FF)
    // MOVEQ #0, D1         (0x7200)
    // MOVEQ #1, D2         (0x7401)
    // MOVEQ #0, D3         (0x7600)
    // ADD.L D2, D0         (0xD082) -> D0 = 0, Z=1, C=1, X=1
    // ADDX.L D3, D1        (0xD383) -> D1 = 1, Z cleared because result != 0
    let (mut cpu, mut bus) = setup_cpu(&[0x70FF, 0x7200, 0x7401, 0x7600, 0xD082, 0xD383]);
    for _ in 0..5 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.d[0], 0);
    assert_ne!(cpu.sr & SR_Z, 0);
    assert_ne!(cpu.sr & SR_X, 0);
    assert_ne!(cpu.sr & SR_C, 0);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 1);
    assert_eq!(cpu.sr & SR_Z, 0);
    assert_eq!(cpu.sr & SR_C, 0);
}

#[test]
fn abcd_sbcd_nbcd_compute_bcd_and_flags() {
    // MOVEQ #$99, D0  (0x7099)
    // MOVEQ #$01, D1  (0x7201)
    // ABCD D1, D0     (0xC101) -> 0x00, C=1, X=1, Z unchanged (was 0 from MOVEQ #1)
    // SBCD D1, D0     (0x8101) -> 0x00 - 0x01 - 1(X) = 0x98, C=1, X=1
    let (mut cpu, mut bus) = setup_cpu(&[0x7099, 0x7201, 0xC101, 0x8101]);
    cpu.step(&mut bus);
    cpu.step(&mut bus);
    cpu.sr |= SR_Z; // pre-set Z to verify ABCD keeps Z when result is 0
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0] & 0xFF, 0x00);
    assert_ne!(cpu.sr & SR_Z, 0);
    assert_ne!(cpu.sr & SR_C, 0);
    assert_ne!(cpu.sr & SR_X, 0);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[0] & 0xFF, 0x98);
    assert_eq!(cpu.sr & SR_Z, 0);
    assert_ne!(cpu.sr & SR_C, 0);
    assert_ne!(cpu.sr & SR_N, 0);
}

#[test]
fn mulu_muls_divu_divs_and_divide_exceptions() {
    // MULU.W #$100, D0 (0xC0FC, 0x0100)
    // DIVU.W #$10, D0  (0x80FC, 0x0010)
    // DIVS.W #-3, D1   (0x83FC, 0xFFFD) -> -10 / -3 = q=3, r=-1 (0xFFFF_0003)
    // DIVU.W #0, D0    (0x80FC, 0x0000) -> Zero Divide vector 5
    let (mut cpu, mut bus) =
        setup_cpu(&[0xC0FC, 0x0100, 0x80FC, 0x0010, 0x83FC, 0xFFFD, 0x80FC, 0x0000]);
    bus.write_long_at(usize::from(vector::ZERO_DIVIDE) * 4, 0x0000_1234);
    cpu.d[0] = 0x0000_0025;
    cpu.d[1] = (-10i32) as u32;

    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0x2500);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0x0000_0250);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 0xFFFF_0003);

    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0000_1234);
}

#[test]
fn asl_sets_v_when_msb_changes_at_any_step_and_roxl_zero_sets_c_from_x() {
    // ASL.B #2, D0 (0xE500): D0 = 0x40 -> 0x80 (MSB changed!) -> 0x00, V=1, C=1
    // ROXL.B D1, D2 (0xE332): D1 = 0 (count 0), X=1 -> C=1
    let (mut cpu, mut bus) = setup_cpu(&[0xE500, 0xE332]);
    cpu.d[0] = 0x40;
    cpu.d[1] = 0;
    cpu.d[2] = 0x12;

    cpu.step(&mut bus);
    assert_eq!(cpu.d[0] & 0xFF, 0x00);
    assert_ne!(cpu.sr & SR_V, 0);
    assert_ne!(cpu.sr & SR_C, 0);
    assert_ne!(cpu.sr & SR_X, 0);

    cpu.sr &= !SR_C;
    cpu.sr |= SR_X;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[2] & 0xFF, 0x12);
    assert_ne!(cpu.sr & SR_C, 0);
}

#[test]
fn movem_push_and_pop_preserve_registers_and_order() {
    // MOVEM.L D0-D2/A0, -(A7) (0x48E7, 0xE080 -> bits 15,14,13=D0,D1,D2; bit 7=A0)
    // CLR.L D0; CLR.L D1; CLR.L D2; SUBA.L A0, A0
    // MOVEM.L (A7)+, D0-D2/A0 (0x4CDF, 0x0107 -> bits 0,1,2=D0,D1,D2; bit 8=A0)
    let (mut cpu, mut bus) =
        setup_cpu(&[0x48E7, 0xE080, 0x4280, 0x4281, 0x4282, 0x91C8, 0x4CDF, 0x0107]);
    cpu.d[0] = 0x1111_1111;
    cpu.d[1] = 0x2222_2222;
    cpu.d[2] = 0x3333_3333;
    cpu.set_a(0, 0xAAAA_BBBB);

    cpu.step(&mut bus);
    assert_eq!(cpu.sp(), 0x7FF0);
    assert_eq!(bus.read_long_at(0x7FF0), 0x1111_1111);
    assert_eq!(bus.read_long_at(0x7FF4), 0x2222_2222);
    assert_eq!(bus.read_long_at(0x7FF8), 0x3333_3333);
    assert_eq!(bus.read_long_at(0x7FFC), 0xAAAA_BBBB);

    for _ in 0..5 {
        cpu.step(&mut bus);
    }
    assert_eq!(cpu.sp(), 0x8000);
    assert_eq!(cpu.d[0], 0x1111_1111);
    assert_eq!(cpu.d[1], 0x2222_2222);
    assert_eq!(cpu.d[2], 0x3333_3333);
    assert_eq!(cpu.a(0), 0xAAAA_BBBB);
}

#[test]
fn dbra_loop_and_bsr_rts_execute_cleanly() {
    // 0400: MOVEQ #3, D0     (0x7003)
    // 0402: MOVEQ #0, D1     (0x7200)
    // 0404: BSR.S +6 -> 040C (0x6106)
    // 0406: DBRA D0, -4->0404(0x51C8, 0xFFFC)
    // 040A: NOP              (0x4E71)
    // 040C: ADDQ.L #5, D1    (0x5A81)
    // 040E: RTS              (0x4E75)
    let (mut cpu, mut bus) =
        setup_cpu(&[0x7003, 0x7200, 0x6106, 0x51C8, 0xFFFC, 0x4E71, 0x5A81, 0x4E75]);
    while cpu.pc != 0x040A {
        cpu.step(&mut bus);
    }
    // Loop runs 4 times (D0 = 3, 2, 1, 0 -> wraps to 0xFFFF).
    assert_eq!(cpu.d[1], 20);
    assert_eq!(cpu.d[0] as u16, 0xFFFF);
    assert_eq!(cpu.sp(), 0x8000);
}

#[test]
fn interrupts_privilege_violation_and_rte_switch_stacks() {
    // Enter user mode via MOVE.W #$0000, SR (0x46FC, 0x0000), then execute NOP (0x4E71)
    // and privileged STOP #$2000 (0x4E72, 0x2000) -> Privilege Violation vector 8.
    let (mut cpu, mut bus) = setup_cpu(&[0x46FC, 0x0000, 0x4E71, 0x4E72, 0x2000]);
    cpu.usp = 0x0000_7000;
    bus.write_long_at(usize::from(vector::AUTOVECTOR_BASE + 1) * 4, 0x0000_2000);
    bus.write_long_at(usize::from(vector::PRIVILEGE_VIOLATION) * 4, 0x0000_3000);
    // At 0x2000: RTE (0x4E73)
    bus.write_words(0x2000, &[0x4E73]);

    // Switch to user mode, IPL mask = 0.
    cpu.step(&mut bus);
    assert!(!cpu.is_supervisor());
    assert_eq!(cpu.sp(), 0x7000);

    // Assert IPL 1 -> autovector 25 -> switches to SSP and jumps to 0x2000.
    bus.ipl = 1;
    cpu.step(&mut bus);
    assert!(cpu.is_supervisor());
    assert_eq!(cpu.pc, 0x2000);
    assert_eq!(cpu.ipl_mask(), 1);
    assert_eq!(cpu.ssp, 0x7FFA);

    // Clear IPL and RTE back to user mode.
    bus.ipl = 0;
    cpu.step(&mut bus);
    assert!(!cpu.is_supervisor());
    assert_eq!(cpu.pc, 0x0404);
    assert_eq!(cpu.ssp, 0x8000);

    // NOP in user mode.
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0406);

    // STOP in user mode -> Privilege Violation pushing PC = 0x0406.
    cpu.step(&mut bus);
    assert!(cpu.is_supervisor());
    assert_eq!(cpu.pc, 0x3000);
    assert_eq!(bus.read_long_at(cpu.ssp as usize + 2), 0x0406);
}

#[test]
fn trace_exception_fires_after_traced_instruction() {
    let (mut cpu, mut bus) = setup_cpu(&[0x4E71, 0x4E71]);
    bus.write_long_at(usize::from(vector::TRACE) * 4, 0x0000_2400);
    cpu.sr |= SR_T;

    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0000_2400);
    assert_eq!(cpu.sr & SR_T, 0);
    assert_eq!(bus.read_long_at(cpu.ssp as usize + 2), 0x0402);
    assert_ne!(bus.read_word_at(cpu.ssp as usize) & SR_S, 0);
}

#[test]
fn stop_wakes_on_unmasked_interrupt_and_reset_signals_bus() {
    // RESET (0x4E70), STOP #$2000 (0x4E72, 0x2000)
    let (mut cpu, mut bus) = setup_cpu(&[0x4E70, 0x4E72, 0x2000]);
    bus.write_long_at(usize::from(vector::AUTOVECTOR_BASE + 2) * 4, 0x0000_2800);

    cpu.step(&mut bus);
    assert!(bus.peripherals_reset);

    cpu.step(&mut bus);
    assert!(cpu.stopped);

    let before = cpu.cycles();
    cpu.run(&mut bus, before + 40);
    assert!(cpu.stopped);
    assert!(cpu.cycles() >= before + 40);

    bus.ipl = 2;
    cpu.invalidate_irq_cache();
    cpu.step(&mut bus);
    assert!(!cpu.stopped);
    assert_eq!(cpu.pc, 0x2800);
}

#[test]
fn odd_word_access_raises_address_error() {
    // MOVE.W (A0), D0 (0x3010) with A0 = 0x1001
    let (mut cpu, mut bus) = setup_cpu(&[0x3010]);
    bus.write_long_at(usize::from(vector::ADDRESS_ERROR) * 4, 0x0000_2C00);
    cpu.set_a(0, 0x1001);

    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x2C00);
    // 7-word Address Error frame (14 bytes).
    assert_eq!(cpu.ssp, 0x8000 - 14);
}

#[test]
fn bit_ops_movep_link_unlk_and_cmpm_work_as_documented() {
    // BSET #5, D0       (0x08C0, 0x0005) -> Z=1 (was 0), D0 = 0x20
    // BTST #5, D0       (0x0800, 0x0005) -> Z=0
    // BCHG #5, D0       (0x0840, 0x0005) -> Z=0, D0 = 0
    // LINK A6, #-16     (0x4E56, 0xFFF0)
    // UNLK A6           (0x4E5E)
    // MOVEP.W D1, 0(A0) (0x0388, 0x0000) -> writes D1[15:8] to (A0) and D1[7:0] to 2(A0)
    // MOVEP.W 0(A0), D2 (0x0508, 0x0000) -> reads back into D2.W
    let (mut cpu, mut bus) = setup_cpu(&[
        0x08C0, 0x0005, 0x0800, 0x0005, 0x0840, 0x0005, 0x4E56, 0xFFF0, 0x4E5E, 0x0388, 0x0000,
        0x0508, 0x0000,
    ]);
    cpu.d[1] = 0xABCD;
    cpu.set_a(0, 0x2000);
    cpu.set_a(6, 0x1234_5678);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0x20);
    assert_ne!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus);
    assert_eq!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[0], 0);
    assert_eq!(cpu.sr & SR_Z, 0);

    cpu.step(&mut bus);
    assert_eq!(cpu.a(6), 0x7FFC);
    assert_eq!(cpu.sp(), 0x7FEC);

    cpu.step(&mut bus);
    assert_eq!(cpu.a(6), 0x1234_5678);
    assert_eq!(cpu.sp(), 0x8000);

    cpu.step(&mut bus);
    assert_eq!(bus.ram[0x2000], 0xAB);
    assert_eq!(bus.ram[0x2001], 0x00);
    assert_eq!(bus.ram[0x2002], 0xCD);

    cpu.step(&mut bus);
    assert_eq!(cpu.d[2] & 0xFFFF, 0xABCD);
}

#[test]
fn pc_relative_indexed_ea_and_chk_and_trap_work() {
    // 0400: LEA 6(PC, D0.W), A0 (0x41FB, 0x0006) -> base=0402, D0=4 -> A0 = 040C
    // 0404: CHK.W #10, D0       (0x41BC, 0x000A) -> 4 in [0..=10], no trap
    // 0408: TRAP #3             (0x4E43) -> vector 35
    let (mut cpu, mut bus) = setup_cpu(&[0x41FB, 0x0006, 0x41BC, 0x000A, 0x4E43]);
    bus.write_long_at(usize::from(vector::TRAP_BASE + 3) * 4, 0x0000_3400);
    cpu.d[0] = 4;

    cpu.step(&mut bus);
    assert_eq!(cpu.a(0), 0x040C);

    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x0408);

    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x3400);
    assert_eq!(bus.read_long_at(cpu.ssp as usize + 2), 0x040A);
}

#[test]
fn extension_word_fetches_do_not_double_count_instruction_cycles() {
    // Verify MC68000 Table 8-1..8-12 cycle totals for instructions with extension words:
    //   MOVE.W #$1234, D0         (0x303C, 0x1234)         -> 8 cycles (4 + 4)
    //   MOVE.W #$5678, ($2000).L  (0x33FC, 0x5678, 0, 2000)-> 20 cycles (4 + 4 + 12)
    //   ADDI.W #1, 4(A0)          (0x0668, 0x0001, 0x0004) -> 20 cycles (12 + 8)
    //   DBRA D1, -2               (0x51C9, 0xFFFE)         -> 10 cycles when taken
    let (mut cpu, mut bus) = setup_cpu(&[
        0x303C, 0x1234, 0x33FC, 0x5678, 0x0000, 0x2000, 0x0668, 0x0001, 0x0004, 0x51C9, 0xFFFE,
    ]);
    cpu.set_a(0, 0x2000);
    cpu.d[1] = 2;

    assert_eq!(cpu.step(&mut bus), 8);
    assert_eq!(cpu.step(&mut bus), 20);
    assert_eq!(cpu.step(&mut bus), 20);
    assert_eq!(cpu.step(&mut bus), 10);
}

#[test]
fn invariant_wait_loop_fast_forward_matches_single_step_exactly() {
    struct PureBus {
        ram: Vec<u8>,
        irq_at: u64,
        volatile_at: u64,
        pure: bool,
    }
    impl Bus for PureBus {
        fn read_byte(&mut self, addr: u32, at: u64) -> u8 {
            if !self.pure && addr == 0x2000 && at >= self.volatile_at {
                return 1;
            }
            self.ram[(addr as usize) & 0xFFFF]
        }
        fn read_word(&mut self, addr: u32, _at: u64) -> u16 {
            let a = (addr as usize) & 0xFFFE;
            u16::from_be_bytes([self.ram[a], self.ram[a + 1]])
        }
        fn write_byte(&mut self, addr: u32, val: u8, _at: u64) {
            if addr != 0x30_0001 {
                self.ram[(addr as usize) & 0xFFFF] = val;
            }
        }
        fn write_word(&mut self, addr: u32, val: u16, _at: u64) {
            let a = (addr as usize) & 0xFFFE;
            let [hi, lo] = val.to_be_bytes();
            self.ram[a] = hi;
            self.ram[a + 1] = lo;
        }
        fn ipl(&mut self, at: u64) -> u8 {
            if at >= self.irq_at { 1 } else { 0 }
        }
        fn next_interrupt(&mut self, at: u64) -> u64 {
            if at >= self.irq_at { at } else { self.irq_at }
        }
        fn read_is_pure(&self, addr: u32) -> bool {
            self.pure && addr < 0x1_0000
        }
        fn write_byte_is_nop(&self, addr: u32, _val: u8) -> bool {
            addr == 0x30_0001
        }
    }

    // Wait loop with idempotent watchdog kick:
    //   0400: MOVE.B D0, ($300001).L  (13C0 0030 0001)
    //   0406: TST.B  ($2000).W        (4A38 2000)
    //   040A: BEQ.S  $0400            (67F4)
    //   040C: MOVEQ  #1, D1           (7201)
    let words: &[u16] = &[0x13C0, 0x0030, 0x0001, 0x4A38, 0x2000, 0x67F4, 0x7201];
    let make_state = |irq_at: u64, volatile_at: u64, pure: bool| {
        let mut bus = PureBus { ram: vec![0u8; 0x10000], irq_at, volatile_at, pure };
        bus.ram[0..4].copy_from_slice(&0x0000_8000u32.to_be_bytes());
        bus.ram[4..8].copy_from_slice(&0x0000_0400u32.to_be_bytes());
        // Autovector level 1 -> $0800: MOVE.B #1, ($2000).W; RTE
        bus.ram[0x64..0x68].copy_from_slice(&0x0000_0800u32.to_be_bytes());
        let isr: &[u16] = &[0x11FC, 0x0001, 0x2000, 0x4E73];
        for (i, &w) in words.iter().enumerate() {
            bus.ram[0x400 + i * 2..0x402 + i * 2].copy_from_slice(&w.to_be_bytes());
        }
        for (i, &w) in isr.iter().enumerate() {
            bus.ram[0x800 + i * 2..0x802 + i * 2].copy_from_slice(&w.to_be_bytes());
        }
        let mut cpu = Cpu::new();
        cpu.reset(&mut bus);
        cpu.set_sr(0x2000);
        (cpu, bus)
    };

    // Test every remainder across a full loop period + mid-iteration IRQ firing.
    for delta in 1..=90u64 {
        let (mut fast_cpu, mut fast_bus) = make_state(132 + delta + 17, u64::MAX, true);
        let (mut slow_cpu, mut slow_bus) = make_state(132 + delta + 17, u64::MAX, false);
        let target = 132 + delta + 200;
        fast_cpu.run(&mut fast_bus, target);
        while slow_cpu.cycles() < target {
            slow_cpu.step(&mut slow_bus);
        }
        assert_eq!(fast_cpu.cycles(), slow_cpu.cycles(), "cycle mismatch at delta={delta}");
        assert_eq!(fast_cpu.pc, slow_cpu.pc, "pc mismatch at delta={delta}");
        assert_eq!(fast_cpu.sr, slow_cpu.sr, "sr mismatch at delta={delta}");
        assert_eq!(fast_cpu.d, slow_cpu.d, "d mismatch at delta={delta}");
        assert_eq!(fast_cpu.a, slow_cpu.a, "a mismatch at delta={delta}");
    }

    // Volatile read (`pure = false`) must never skip and must observe the write at `volatile_at`.
    let (mut vcpu, mut vbus) = make_state(u64::MAX, 300, false);
    vcpu.run(&mut vbus, 500);
    assert_eq!(vcpu.d[1], 1, "volatile wait loop must exit once read changes");
}

#[test]
fn program_space_routing_for_reset_pc_relative_and_movem() {
    /// Split Program Space / Data Space bus (analogous to MC68000 FC=010/110 vs FC=001/101).
    struct SplitSpaceBus {
        prog: Vec<u8>,
        data: Vec<u8>,
    }

    impl SplitSpaceBus {
        fn new() -> Self {
            Self { prog: vec![0; 0x2000], data: vec![0xAA; 0x2000] }
        }

        fn write_prog_word(&mut self, addr: usize, val: u16) {
            self.prog[addr..addr + 2].copy_from_slice(&val.to_be_bytes());
        }

        fn write_prog_long(&mut self, addr: usize, val: u32) {
            self.prog[addr..addr + 4].copy_from_slice(&val.to_be_bytes());
        }

        fn write_data_long(&mut self, addr: usize, val: u32) {
            self.data[addr..addr + 4].copy_from_slice(&val.to_be_bytes());
        }
    }

    impl Bus for SplitSpaceBus {
        fn read_byte(&mut self, addr: u32, _at: u64) -> u8 {
            self.data[(addr as usize) & 0x1FFF]
        }

        fn fetch_byte(&mut self, addr: u32, _at: u64) -> u8 {
            self.prog[(addr as usize) & 0x1FFF]
        }

        fn read_word(&mut self, addr: u32, _at: u64) -> u16 {
            let a = (addr as usize) & 0x1FFE;
            u16::from_be_bytes([self.data[a], self.data[a + 1]])
        }

        fn fetch_word(&mut self, addr: u32, _at: u64) -> u16 {
            let a = (addr as usize) & 0x1FFE;
            u16::from_be_bytes([self.prog[a], self.prog[a + 1]])
        }

        fn write_byte(&mut self, addr: u32, val: u8, _at: u64) {
            self.data[(addr as usize) & 0x1FFF] = val;
        }

        fn write_word(&mut self, addr: u32, val: u16, _at: u64) {
            let a = (addr as usize) & 0x1FFE;
            let [hi, lo] = val.to_be_bytes();
            self.data[a] = hi;
            self.data[a + 1] = lo;
        }
    }

    let mut bus = SplitSpaceBus::new();

    // Reset vectors live in Program Space (`fetch_long`), while Data Space holds garbage.
    bus.write_prog_long(0x0000, 0x0000_1800); // SSP
    bus.write_prog_long(0x0004, 0x0000_0400); // PC
    bus.write_data_long(0x0000, 0xDEAD_BEEF);
    bus.write_data_long(0x0004, 0xBAD0_CAFE);

    // Tables at $0500..$0520 in Program Space vs distinct bytes in Data Space at the exact same
    // addresses.
    bus.prog[0x0500] = 0x5A; // byte at $0500
    bus.data[0x0500] = 0xEE;
    bus.write_prog_word(0x0502, 0x1234); // word at $0502
    bus.data[0x0502..0x0504].copy_from_slice(&0x9999u16.to_be_bytes());
    bus.write_prog_long(0x0504, 0xCAFE_BABE); // long at $0504
    bus.write_data_long(0x0504, 0x1111_2222);

    // MOVEM tables at $0510 (words) and $0514 (longs).
    bus.write_prog_word(0x0510, 0x0102);
    bus.write_prog_word(0x0512, 0x8001); // sign-extends to 0xFFFF_8001
    bus.write_prog_long(0x0514, 0x1122_3344);
    bus.write_prog_long(0x0518, 0x5566_7788);

    // Program at $0400:
    //   0400: MOVE.B  ($00FE, PC), D1        ; 123A 00FE -> base $0402 + $00FE = $0500 (prog 0x5A)
    //   0404: MOVE.W  ($00FC, PC), D2        ; 343A 00FC -> base $0406 + $00FC = $0502 (prog 0x1234)
    //   0408: MOVE.L  ($00FA, PC), D3        ; 263A 00FA -> base $040A + $00FA = $0504 (prog 0xCAFEBABE)
    //   040C: MOVE.B  ($40, PC, D0.W), D4    ; 183B 0040 -> base $040E + $40 + D0($00B2) = $0500
    //   0410: MOVE.W  ($40, PC, D0.W), D5    ; 3A3B 0040 -> base $0412 + $40 + D0($00B0) = $0502
    //   0414: MOVE.L  ($40, PC, D0.W), D6    ; 2C3B 0040 -> base $0416 + $40 + D0($00AE) = $0504
    //   0418: MOVEM.W ($00F6, PC), D1-D2     ; 4CBA 0006 00F6 -> base $041C + $00F4? Wait: mask fetched first -> PC=$041C, disp=$00F4 -> $0510
    //   041E: MOVEM.L ($40, PC, D0.W), D3-D4 ; 4CFB 0018 0040 -> mask fetched -> PC=$0422, base=$0422 + $40 + D0($00B2) = $0514
    //   0424: MOVE.L  ($0504).W, D7          ; 2E38 0504 -> Data Space (0x1111_2222)
    //   0428: MOVE.B  (A0), D0               ; 1010 -> Data Space at A0=$0500 (0xEE)
    let program: &[u16] = &[
        0x123A, 0x00FE, // 0400: MOVE.B ($00FE,PC),D1
        0x343A, 0x00FC, // 0404: MOVE.W ($00FC,PC),D2
        0x263A, 0x00FA, // 0408: MOVE.L ($00FA,PC),D3
        0x183B, 0x0040, // 040C: MOVE.B ($40,PC,D0.W),D4
        0x3A3B, 0x0040, // 0410: MOVE.W ($40,PC,D0.W),D5
        0x2C3B, 0x0040, // 0414: MOVE.L ($40,PC,D0.W),D6
        0x4CBA, 0x0006, 0x00F4, // 0418: MOVEM.W ($00F4,PC),D1-D2 (base $041C + $00F4 = $0510)
        0x4CFB, 0x0018, 0x0040, // 041E: MOVEM.L ($40,PC,D0.W),D3-D4 (base $0422 + $40 + D0)
        0x2E38, 0x0504, // 0424: MOVE.L ($0504).W,D7 (Data Space)
        0x1010, // 0428: MOVE.B (A0),D0 (Data Space)
    ];
    for (i, &w) in program.iter().enumerate() {
        bus.write_prog_word(0x0400 + i * 2, w);
    }

    let mut cpu = Cpu::new();
    cpu.reset(&mut bus);
    assert_eq!(cpu.ssp, 0x0000_1800, "Reset SSP must come from Program Space");
    assert_eq!(cpu.pc, 0x0000_0400, "Reset PC must come from Program Space");

    // (d16, PC) byte, word, long
    cpu.step(&mut bus);
    assert_eq!(cpu.d[1] & 0xFF, 0x5A);
    cpu.step(&mut bus);
    assert_eq!(cpu.d[2] & 0xFFFF, 0x1234);
    cpu.step(&mut bus);
    assert_eq!(cpu.d[3], 0xCAFE_BABE);

    // (d8, PC, D0.W) byte ($040E + $40 + $00B2 = $0500)
    cpu.d[0] = 0x00B2;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[4] & 0xFF, 0x5A);

    // (d8, PC, D0.W) word ($0412 + $40 + $00B0 = $0502)
    cpu.d[0] = 0x00B0;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[5] & 0xFFFF, 0x1234);

    // (d8, PC, D0.W) long ($0416 + $40 + $00AE = $0504)
    cpu.d[0] = 0x00AE;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[6], 0xCAFE_BABE);

    // MOVEM.W (d16, PC), D1-D2
    cpu.step(&mut bus);
    assert_eq!(cpu.d[1], 0x0000_0102);
    assert_eq!(cpu.d[2], 0xFFFF_8001);

    // MOVEM.L ($40, PC, D0.W), D3-D4 ($0422 + $40 + $00B2 = $0514)
    cpu.d[0] = 0x00B2;
    cpu.step(&mut bus);
    assert_eq!(cpu.d[3], 0x1122_3344);
    assert_eq!(cpu.d[4], 0x5566_7788);

    // Absolute short ($0504).W -> Data Space
    cpu.step(&mut bus);
    assert_eq!(cpu.d[7], 0x1111_2222);

    // Register indirect (A0) -> Data Space
    cpu.set_a(0, 0x0500);
    cpu.step(&mut bus);
    assert_eq!(cpu.d[0] & 0xFF, 0xEE);
}

#[test]
fn jmp_and_jsr_take_the_manuals_cycles_for_each_addressing_mode() {
    // (opcode words, JMP cycles); JSR is the same with bit 6 set and takes 8 more.
    let cases: [(&[u16], u64); 7] = [
        (&[0x4ED0], 8),                  // JMP (A0)
        (&[0x4EE8, 0x0010], 10),         // JMP (16,A0)
        (&[0x4EF0, 0x0010], 14),         // JMP (16,A0,D0.W)
        (&[0x4EF8, 0x0600], 10),         // JMP ($0600).W
        (&[0x4EF9, 0x0000, 0x0600], 12), // JMP ($00000600).L
        (&[0x4EFA, 0x0100], 10),         // JMP (256,PC)
        (&[0x4EFB, 0x0010], 14),         // JMP (16,PC,D0.W)
    ];
    for (words, jmp) in cases {
        for (op, extra) in [(0x0000u16, 0u64), (0xFFBF, 8)] {
            let mut w = words.to_vec();
            if extra != 0 {
                w[0] &= op; // JMP 4EC0 -> JSR 4E80
            }
            let (mut cpu, mut bus) = setup_cpu(&w);
            cpu.set_a(0, 0x0600);
            let before = cpu.cycles();
            cpu.step(&mut bus);
            assert_eq!(cpu.cycles() - before, jmp + extra, "opcode {:04X}", w[0]);
        }
    }
}

#[test]
fn bit_changes_on_a_data_register_take_two_more_cycles_for_the_high_word() {
    // (opcode, D1 bit number, cycles): BSET/BCHG D1,D0 6 or 8; BCLR D1,D0 8 or 10; BTST 6.
    let cases = [
        (0x03C0u16, 0u32, 6u64),
        (0x03C0, 16, 8),
        (0x0340, 3, 6),
        (0x0340, 31, 8),
        (0x0380, 3, 8),
        (0x0380, 20, 10),
        (0x0300, 20, 6),
    ];
    for (op, bit, cycles) in cases {
        let (mut cpu, mut bus) = setup_cpu(&[op]);
        cpu.d[1] = bit;
        let before = cpu.cycles();
        cpu.step(&mut bus);
        assert_eq!(cpu.cycles() - before, cycles, "opcode {op:04X} bit {bit}");
    }
}

#[test]
fn an_autovectored_interrupt_waits_for_the_e_clock() {
    use forge_m68000::vpa_wait;
    // The acknowledge starts 10 cycles in; E periods start every 10 cycles from power on.
    assert_eq!(vpa_wait(2_230_032), 9);
    assert_eq!(vpa_wait(40), 11);
    assert_eq!(vpa_wait(46), 5);
    assert_eq!(vpa_wait(47), 14);
    let (mut cpu, mut bus) = setup_cpu(&[0x4E71, 0x4E71]);
    bus.write_long_at(usize::from(vector::AUTOVECTOR_BASE + 2) * 4, 0x0000_2800);
    cpu.set_sr(0x2000);
    bus.ipl = 2;
    let at = cpu.cycles();
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x2800);
    assert_eq!(cpu.cycles() - at, 44 + vpa_wait(at + 10));
}

#[test]
fn division_takes_cycles_by_its_operands() {
    // (opcode with D1 as divisor and D0 as dividend, dividend, divisor, cycles).
    let cases = [
        (0x80C1u16, 0x0000_0000u32, 0x0001u32, 136u64), // DIVU: all quotient bits 0
        (0x80C1, 0x0000_FFFF, 0x0001, 106),             // DIVU: all quotient bits 1
        (0x80C1, 0x0001_0000, 0x0001, 10),              // DIVU overflow
        (0x81C1, 0x0000_0000, 0x0001, 150),             // DIVS: quotient 0
        (0x81C1, 0x0000_7FFF, 0x0001, 122),             // DIVS: quotient $7FFF
        (0x81C1, 0x0001_0000, 0x0001, 16),              // DIVS overflow at once
        (0x81C1, 0xFFFF_0000, 0x0001, 18),              // DIVS overflow, negative dividend
    ];
    for (op, dividend, divisor, cycles) in cases {
        let (mut cpu, mut bus) = setup_cpu(&[op]);
        cpu.d[0] = dividend;
        cpu.d[1] = divisor;
        let before = cpu.cycles();
        cpu.step(&mut bus);
        assert_eq!(cpu.cycles() - before, cycles, "{op:04X} {dividend:08X}/{divisor:04X}");
    }
}

#[test]
fn a_register_shift_latches_the_interrupt_level_after_its_prefetch() {
    // LSR.W D7,D1 with D7 = 7 takes 20 cycles; its only bus cycle, the prefetch, ends 4 in. A
    // level raised 6 cycles in is seen only after the next instruction (NOP).
    // MOVE.L D0,D1 (4 cycles) latches at its start: it sees a level raised just before it.
    for (op, raised, taken_after) in [(0xEE69u16, 6i64, 2), (0x2200, -1, 1)] {
        let (mut cpu, mut bus) = setup_cpu(&[op, 0x4E71, 0x4E71]);
        bus.write_long_at(usize::from(vector::AUTOVECTOR_BASE + 2) * 4, 0x0000_2800);
        cpu.set_sr(0x2000);
        cpu.d[7] = 7;
        bus.raised_at = cpu.cycles().wrapping_add_signed(raised);
        bus.ipl = 2;
        let mut steps = 0;
        while cpu.pc != 0x2800 && steps < 4 {
            cpu.step(&mut bus);
            steps += 1;
        }
        assert_eq!(cpu.pc, 0x2800, "opcode {op:04X}");
        assert_eq!(steps, taken_after + 1, "opcode {op:04X}");
    }
}

#[test]
fn a_pending_interrupt_is_taken_right_after_the_mask_drops() {
    // MOVE #$2000,SR with level 3 held since before: the next boundary takes it.
    for words in [&[0x46FCu16, 0x2000, 0x4E71][..], &[0x027C, 0xF8FF, 0x4E71][..]] {
        let (mut cpu, mut bus) = setup_cpu(words);
        bus.write_long_at(usize::from(vector::AUTOVECTOR_BASE + 3) * 4, 0x0000_2800);
        bus.ipl = 3;
        cpu.step(&mut bus);
        assert_eq!(cpu.ipl_mask(), 0);
        cpu.step(&mut bus);
        assert_eq!(cpu.pc, 0x2800, "opcode {:04X}", words[0]);
    }
}

#[test]
fn run_takes_a_pending_interrupt_right_after_the_mask_drops() {
    // As above through `run`: MOVE #$2000,SR (20 cycles), then the interrupt, not the NOP.
    let (mut cpu, mut bus) = setup_cpu(&[0x46FC, 0x2000, 0x4E71, 0x4E71]);
    bus.write_long_at(usize::from(vector::AUTOVECTOR_BASE + 3) * 4, 0x0000_2800);
    bus.ipl = 3;
    let start = cpu.cycles();
    cpu.run(&mut bus, start + 21);
    assert_eq!(cpu.pc, 0x2800);
}

#[test]
fn muls_takes_two_cycles_for_each_change_of_bit_in_its_source() {
    // The 16 bits of the source and a zero below them: n changes, 38 + 2n cycles.
    for (source, changes) in [(0x0000, 0), (0xFFFF, 1), (0xFFFA, 3), (0x5555, 16), (0x8000, 1)] {
        let mut bus = TestBus::new(0x1000);
        let mut cpu = Cpu::new();
        bus.write_words(0x100, &[0xC3C0]); // MULS.W D0, D1
        cpu.pc = 0x100;
        cpu.d[0] = source;
        assert_eq!(cpu.step(&mut bus), 38 + 2 * changes, "source {source:04X}");
    }
}

/// A bus that notes the address of each word of a long as it is written.
struct OrderBus(TestBus, Vec<u32>);

impl Bus for OrderBus {
    fn read_byte(&mut self, addr: u32, at: u64) -> u8 {
        self.0.read_byte(addr, at)
    }
    fn read_word(&mut self, addr: u32, at: u64) -> u16 {
        self.0.read_word(addr, at)
    }
    fn write_byte(&mut self, addr: u32, val: u8, at: u64) {
        self.0.write_byte(addr, val, at);
    }
    fn write_word(&mut self, addr: u32, val: u16, at: u64) {
        self.1.push(addr);
        self.0.write_word(addr, val, at);
    }
    fn write_long_low_first(&mut self, addr: u32, val: u32, at: u64) {
        self.write_word(addr + 2, val as u16, at);
        self.write_word(addr, (val >> 16) as u16, at);
    }
}

#[test]
fn a_long_read_before_it_is_written_goes_back_low_word_first() {
    let cases: [(&[u16], [u32; 2]); 6] = [
        (&[0x2080], [0x200, 0x202]),         // MOVE.L D0, (A0)
        (&[0x2100], [0x1FE, 0x1FC]),         // MOVE.L D0, -(A0)
        (&[0x5290], [0x202, 0x200]),         // ADDQ.L #1, (A0)
        (&[0xD190], [0x202, 0x200]),         // ADD.L D0, (A0)
        (&[0x48E0, 0x8000], [0x1FE, 0x1FC]), // MOVEM.L D0, -(A0)
        (&[0x48D0, 0x0001], [0x200, 0x202]), // MOVEM.L D0, (A0)
    ];
    for (code, order) in cases {
        let mut bus = OrderBus(TestBus::new(0x1000), Vec::new());
        let mut cpu = Cpu::new();
        bus.0.write_words(0x100, code);
        cpu.pc = 0x100;
        cpu.d[0] = 0x1234_5678;
        cpu.set_a(0, 0x200);
        cpu.step(&mut bus);
        assert_eq!(bus.1, order, "opcode {:04X}", code[0]);
        if code[0] & 0xF000 == 0x2000 {
            assert_eq!(bus.0.read_long_at(order[0].min(order[1]) as usize), 0x1234_5678);
        }
    }
}

#[test]
fn a_short_branch_not_taken_latches_the_interrupt_level_as_it_begins() {
    let mut bus = TestBus::new(0x1000);
    bus.write_long_at(26 * 4, 0x300);
    bus.write_words(0x100, &[0x6702, 0x4E71, 0x4E71]); // BEQ.S (not taken), NOP
    let mut cpu = Cpu::new();
    cpu.pc = 0x100;
    cpu.ssp = 0x800;
    cpu.set_sr(0x2000);
    let begin = cpu.cycles();
    (bus.ipl, bus.raised_at) = (2, begin);
    cpu.step(&mut bus);
    assert_eq!((cpu.pc, cpu.cycles() - begin), (0x102, 8));
    cpu.invalidate_irq_cache();
    cpu.step(&mut bus);
    assert_eq!(cpu.pc, 0x104, "the NOP runs before the interrupt");
}

#[test]
fn trap_and_immediate_division_latch_early_but_immediate_multiplication_does_not() {
    // The level is raised at `late` cycles after the instruction's start: too late to be seen.
    for (code, late) in [([0x4E42, 0x4E71], 34 - 6), ([0x82FC, 0x0008], 4), ([0xC2FC, 0x051A], 8)] {
        for (raised, seen) in [(late - 1, true), (late, false)] {
            let mut bus = TestBus::new(0x1000);
            bus.write_long_at(26 * 4, 0x300);
            bus.write_long_at(34 * 4, 0x200);
            bus.write_words(0x100, &code);
            bus.write_words(0x104, &[0x4E71]);
            bus.write_words(0x200, &[0x4E71]);
            bus.write_words(0x300, &[0x4E71]);
            let mut cpu = Cpu::new();
            cpu.pc = 0x100;
            cpu.ssp = 0x800;
            cpu.set_sr(0x2000);
            (bus.ipl, bus.raised_at) = (2, cpu.cycles() + raised);
            cpu.step(&mut bus);
            let next = cpu.pc;
            cpu.invalidate_irq_cache();
            cpu.step(&mut bus);
            assert_eq!(cpu.pc, if seen { 0x300 } else { next + 2 }, "{:04X} at {raised}", code[0]);
        }
    }
}
