//! Comprehensive Intel 8080 instruction, timing, I/O, interrupt, HALT, and run-equivalence tests.

use forge_i8080::flag::{AC, CY, ONE, P, S, Z};
use forge_i8080::{Bus, Cpu};

#[derive(Clone, PartialEq, Eq, Debug)]
struct Machine {
    mem: Vec<u8>,
    in_ports: [u8; 256],
    out_log: Vec<(u8, u8, u64)>,
    in_log: Vec<(u8, u64)>,
    access_times: Vec<u64>,
    int_at: Option<u64>,
    int_opcode: u8,
    int_acked: bool,
}

impl Machine {
    fn new() -> Self {
        Self {
            mem: vec![0; 0x10000],
            in_ports: [0xFF; 256],
            out_log: Vec::new(),
            in_log: Vec::new(),
            access_times: Vec::new(),
            int_at: None,
            int_opcode: 0xFF,
            int_acked: false,
        }
    }

    fn load(&mut self, addr: u16, bytes: &[u8]) {
        for (i, &b) in bytes.iter().enumerate() {
            self.mem[usize::from(addr.wrapping_add(i as u16))] = b;
        }
    }
}

impl Bus for Machine {
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.access_times.push(at);
        self.mem[usize::from(address)]
    }

    fn read(&mut self, address: u16, at: u64) -> u8 {
        self.access_times.push(at);
        self.mem[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, at: u64) {
        self.access_times.push(at);
        self.mem[usize::from(address)] = value;
    }

    fn input(&mut self, port: u8, at: u64) -> u8 {
        self.access_times.push(at);
        self.in_log.push((port, at));
        self.in_ports[usize::from(port)]
    }

    fn output(&mut self, port: u8, value: u8, at: u64) {
        self.access_times.push(at);
        self.out_log.push((port, value, at));
    }

    fn int(&mut self, at: u64) -> bool {
        if self.int_acked {
            return false;
        }
        self.int_at.is_some_and(|t| at >= t)
    }

    fn next_interrupt(&mut self, at: u64) -> u64 {
        if self.int_acked {
            return u64::MAX;
        }
        match self.int_at {
            Some(t) if t >= at => t,
            Some(_) => at,
            None => u64::MAX,
        }
    }

    fn acknowledge(&mut self, at: u64) -> u8 {
        self.access_times.push(at);
        self.int_acked = true;
        self.int_opcode
    }
}

/// Exact Intel 8080A User's Manual T-state table for all 256 opcodes (untaken branch timing for
/// conditional `Rcc` / `Ccc`).
#[rustfmt::skip]
const CYCLES_UNTAKEN: [u32; 256] = [
//  0   1   2   3   4   5   6   7   8   9   A   B   C   D   E   F
    4, 10,  7,  5,  5,  5,  7,  4,  4, 10,  7,  5,  5,  5,  7,  4, // 0x00
    4, 10,  7,  5,  5,  5,  7,  4,  4, 10,  7,  5,  5,  5,  7,  4, // 0x10
    4, 10, 16,  5,  5,  5,  7,  4,  4, 10, 16,  5,  5,  5,  7,  4, // 0x20
    4, 10, 13,  5, 10, 10, 10,  4,  4, 10, 13,  5,  5,  5,  7,  4, // 0x30
    5,  5,  5,  5,  5,  5,  7,  5,  5,  5,  5,  5,  5,  5,  7,  5, // 0x40
    5,  5,  5,  5,  5,  5,  7,  5,  5,  5,  5,  5,  5,  5,  7,  5, // 0x50
    5,  5,  5,  5,  5,  5,  7,  5,  5,  5,  5,  5,  5,  5,  7,  5, // 0x60
    7,  7,  7,  7,  7,  7,  7,  7,  5,  5,  5,  5,  5,  5,  7,  5, // 0x70
    4,  4,  4,  4,  4,  4,  7,  4,  4,  4,  4,  4,  4,  4,  7,  4, // 0x80
    4,  4,  4,  4,  4,  4,  7,  4,  4,  4,  4,  4,  4,  4,  7,  4, // 0x90
    4,  4,  4,  4,  4,  4,  7,  4,  4,  4,  4,  4,  4,  4,  7,  4, // 0xA0
    4,  4,  4,  4,  4,  4,  7,  4,  4,  4,  4,  4,  4,  4,  7,  4, // 0xB0
    5, 10, 10, 10, 11, 11,  7, 11,  5, 10, 10, 10, 11, 17,  7, 11, // 0xC0
    5, 10, 10, 10, 11, 11,  7, 11,  5, 10, 10, 10, 11, 17,  7, 11, // 0xD0
    5, 10, 10, 18, 11, 11,  7, 11,  5,  5, 10,  4, 11, 17,  7, 11, // 0xE0
    5, 10, 10,  4, 11, 11,  7, 11,  5,  5, 10,  4, 11, 17,  7, 11, // 0xF0
];

/// Returns a flag byte that makes conditional code `cc` (`0..=7`) evaluate to `taken`.
fn flags_for_condition(cc: u8, taken: bool) -> u8 {
    let bit = match cc & 7 {
        0 | 1 => Z,
        2 | 3 => CY,
        4 | 5 => P,
        _ => S,
    };
    let want_set = ((cc & 1) != 0) == taken;
    ONE | if want_set { bit } else { 0 }
}

#[test]
fn all_256_opcodes_exact_cycle_counts_and_monotonic_timestamps() {
    for op in 0u8..=255 {
        let is_cond = matches!(op & 0xC7, 0xC0 | 0xC2 | 0xC4);
        let cc = (op >> 3) & 7;

        // Untaken (or unconditional) case.
        let mut machine = Machine::new();
        machine.load(0x1000, &[op, 0x34, 0x12]);
        let mut cpu = Cpu::new();
        cpu.pc = 0x1000;
        cpu.sp = 0x8000;
        cpu.hl = 0x4000;
        cpu.f = if is_cond { flags_for_condition(cc, false) } else { ONE };
        let cycles = cpu.step(&mut machine);
        assert_eq!(
            cycles,
            CYCLES_UNTAKEN[usize::from(op)],
            "opcode {op:#04x} untaken cycle count mismatch"
        );
        assert!(
            machine.access_times.windows(2).all(|w| w[0] <= w[1]),
            "opcode {op:#04x} produced non-monotonic bus timestamps: {:?}",
            machine.access_times
        );

        // Taken case for conditional branches.
        if is_cond {
            let mut machine = Machine::new();
            machine.load(0x1000, &[op, 0x34, 0x12]);
            machine.load(0x8000, &[0x78, 0x56]); // return address on stack
            let mut cpu = Cpu::new();
            cpu.pc = 0x1000;
            cpu.sp = 0x8000;
            cpu.f = flags_for_condition(cc, true);
            let cycles = cpu.step(&mut machine);
            let expected_taken = match op & 0xC7 {
                0xC0 => 11, // Rcc taken
                0xC2 => 10, // Jcc taken
                0xC4 => 17, // Ccc taken
                _ => unreachable!(),
            };
            assert_eq!(cycles, expected_taken, "opcode {op:#04x} taken cycle count mismatch");
            match op & 0xC7 {
                0xC0 => assert_eq!(cpu.pc, 0x5678, "Rcc {op:#04x} failed to pop PC"),
                0xC2 => assert_eq!(cpu.pc, 0x1234, "Jcc {op:#04x} failed to jump"),
                0xC4 => {
                    assert_eq!(cpu.pc, 0x1234, "Ccc {op:#04x} failed to call");
                    assert_eq!(cpu.sp, 0x7FFE);
                    assert_eq!((machine.mem[0x7FFE], machine.mem[0x7FFF]), (0x03, 0x10));
                }
                _ => unreachable!(),
            }
        }
    }
}

#[test]
fn undocumented_opcode_aliases_match_8080_hardware() {
    // Undocumented NOPs: 0x08, 0x10, 0x18, 0x20, 0x28, 0x30, 0x38
    for &op in &[0x08u8, 0x10, 0x18, 0x20, 0x28, 0x30, 0x38] {
        let mut machine = Machine::new();
        machine.load(0x0100, &[op]);
        let mut cpu = Cpu::new();
        cpu.pc = 0x0100;
        cpu.a = 0x42;
        cpu.f = ONE | CY | Z;
        assert_eq!(cpu.step(&mut machine), 4);
        assert_eq!(cpu.pc, 0x0101);
        assert_eq!(cpu.a, 0x42);
        assert_eq!(cpu.f, ONE | CY | Z);
    }

    // 0xCB -> JMP a16 (10 T-states)
    let mut machine = Machine::new();
    machine.load(0x0100, &[0xCB, 0xAD, 0xDE]);
    let mut cpu = Cpu::new();
    cpu.pc = 0x0100;
    assert_eq!(cpu.step(&mut machine), 10);
    assert_eq!(cpu.pc, 0xDEAD);

    // 0xD9 -> RET (10 T-states)
    machine.load(0x0200, &[0xD9]);
    machine.load(0x3000, &[0xEF, 0xBE]);
    cpu.pc = 0x0200;
    cpu.sp = 0x3000;
    assert_eq!(cpu.step(&mut machine), 10);
    assert_eq!(cpu.pc, 0xBEEF);
    assert_eq!(cpu.sp, 0x3002);

    // 0xDD, 0xED, 0xFD -> CALL a16 (17 T-states)
    for &op in &[0xDDu8, 0xED, 0xFD] {
        let mut machine = Machine::new();
        machine.load(0x0400, &[op, 0x56, 0x34]);
        let mut cpu = Cpu::new();
        cpu.pc = 0x0400;
        cpu.sp = 0x5000;
        assert_eq!(cpu.step(&mut machine), 17);
        assert_eq!(cpu.pc, 0x3456);
        assert_eq!(cpu.sp, 0x4FFE);
        assert_eq!((machine.mem[0x4FFE], machine.mem[0x4FFF]), (0x03, 0x04));
    }
}

#[test]
fn data_transfers_stack_wraparound_and_psw_normalization() {
    let mut machine = Machine::new();
    let mut cpu = Cpu::new();

    // SHLD / LHLD at 0xFFFF wraps to 0x0000
    machine.load(0x0100, &[0x22, 0xFF, 0xFF, 0x21, 0x00, 0x00, 0x2A, 0xFF, 0xFF]);
    cpu.pc = 0x0100;
    cpu.hl = 0xCAFE;
    assert_eq!(cpu.step(&mut machine), 16); // SHLD 0xFFFF
    assert_eq!((machine.mem[0xFFFF], machine.mem[0x0000]), (0xFE, 0xCA));
    assert_eq!(cpu.step(&mut machine), 10); // LXI H, 0x0000
    assert_eq!(cpu.hl, 0x0000);
    assert_eq!(cpu.step(&mut machine), 16); // LHLD 0xFFFF
    assert_eq!(cpu.hl, 0xCAFE);

    // XTHL with SP = 0xFFFF wraps to 0x0000
    machine.load(0x0200, &[0xE3]);
    machine.mem[0xFFFF] = 0x34;
    machine.mem[0x0000] = 0x12;
    cpu.pc = 0x0200;
    cpu.sp = 0xFFFF;
    cpu.hl = 0xABCD;
    assert_eq!(cpu.step(&mut machine), 18);
    assert_eq!(cpu.hl, 0x1234);
    assert_eq!((machine.mem[0xFFFF], machine.mem[0x0000]), (0xCD, 0xAB));

    // PUSH PSW / POP PSW normalizes fixed bits (bit 1 = 1, bits 3 & 5 = 0)
    machine.load(0x0300, &[0xF5, 0xF1]); // PUSH PSW; POP PSW
    cpu.pc = 0x0300;
    cpu.sp = 0x0000; // tests SP wraparound 0x0000 -> 0xFFFE
    cpu.a = 0x77;
    cpu.f = 0xFF; // intentionally unnormalized
    assert_eq!(cpu.step(&mut machine), 11);
    assert_eq!(cpu.sp, 0xFFFE);
    assert_eq!(machine.mem[0xFFFF], 0x77);
    assert_eq!(machine.mem[0xFFFE], 0xD7); // 0xFF & 0xD5 | 0x02 == 0xD7

    // Corrupt stack flags to 0x28 (bits 3 & 5 set, bit 1 clear) and POP PSW
    machine.mem[0xFFFE] = 0x28;
    machine.mem[0xFFFF] = 0x99;
    assert_eq!(cpu.step(&mut machine), 10);
    assert_eq!(cpu.sp, 0x0000);
    assert_eq!(cpu.a, 0x99);
    assert_eq!(cpu.f, ONE);

    // XCHG, SPHL, PCHL, INX/DCX wraparound (no flags changed)
    machine.load(0x0400, &[0xEB, 0xF9, 0x03, 0x0B, 0xE9]);
    cpu.pc = 0x0400;
    cpu.de = 0x2222;
    cpu.hl = 0x3333;
    cpu.bc = 0xFFFF;
    cpu.f = ONE | CY | S | Z | P | AC;
    assert_eq!(cpu.step(&mut machine), 4); // XCHG
    assert_eq!((cpu.de, cpu.hl), (0x3333, 0x2222));
    assert_eq!(cpu.step(&mut machine), 5); // SPHL
    assert_eq!(cpu.sp, 0x2222);
    assert_eq!(cpu.step(&mut machine), 5); // INX B -> 0x0000
    assert_eq!(cpu.bc, 0x0000);
    assert_eq!(cpu.f, ONE | CY | S | Z | P | AC);
    assert_eq!(cpu.step(&mut machine), 5); // DCX B -> 0xFFFF
    assert_eq!(cpu.bc, 0xFFFF);
    assert_eq!(cpu.f, ONE | CY | S | Z | P | AC);
    assert_eq!(cpu.step(&mut machine), 5); // PCHL
    assert_eq!(cpu.pc, 0x2222);
}

#[test]
fn in_and_out_ports() {
    let mut machine = Machine::new();
    machine.in_ports[0x03] = 0xA7;
    machine.load(0x0000, &[0xDB, 0x03, 0xD3, 0x04]); // IN 3; OUT 4

    let mut cpu = Cpu::new();
    assert_eq!(cpu.step(&mut machine), 10);
    assert_eq!(cpu.a, 0xA7);
    assert_eq!(machine.in_log, vec![(0x03, 8)]); // fetch(4) + imm(3) + T2 of IN(+1) = 8

    assert_eq!(cpu.step(&mut machine), 10);
    assert_eq!(machine.out_log, vec![(0x04, 0xA7, 18)]);
}

#[test]
fn ei_delay_di_and_halt_interrupt_flow() {
    // 1. EI followed by RET completes RET before taking a pending interrupt.
    let mut machine = Machine::new();
    // 0x0100: EI; RET
    machine.load(0x0100, &[0xFB, 0xC9]);
    // Return address on stack = 0x0200
    machine.load(0x2000, &[0x00, 0x02]);
    // 0x0008 (RST 1 handler): MVI A, 0x55; RET
    machine.load(0x0008, &[0x3E, 0x55, 0xC9]);

    let mut cpu = Cpu::new();
    cpu.pc = 0x0100;
    cpu.sp = 0x2000;
    cpu.rst(1); // Latch RST 1 before EI

    assert_eq!(cpu.step(&mut machine), 4); // EI
    assert!(cpu.inte);
    assert!(cpu.ei_delay);
    assert!(cpu.int_pending);

    assert_eq!(cpu.step(&mut machine), 10); // RET executes before interrupt!
    assert_eq!(cpu.pc, 0x0200);
    assert_eq!(cpu.sp, 0x2002);
    assert!(!cpu.ei_delay);

    assert_eq!(cpu.step(&mut machine), 11); // Now RST 1 is taken!
    assert_eq!(cpu.pc, 0x0008);
    assert!(!cpu.inte);
    assert!(!cpu.int_pending);
    assert_eq!(cpu.sp, 0x2000);
    assert_eq!((machine.mem[0x2000], machine.mem[0x2001]), (0x00, 0x02));

    // 2. EI followed by DI cancels interrupt recognition.
    let mut machine = Machine::new();
    machine.load(0x0100, &[0xFB, 0xF3, 0x00]); // EI; DI; NOP
    let mut cpu = Cpu::new();
    cpu.pc = 0x0100;
    cpu.rst(2);
    cpu.step(&mut machine); // EI
    cpu.step(&mut machine); // DI
    cpu.step(&mut machine); // NOP (interrupt stays pending because INTE == 0)
    assert_eq!(cpu.pc, 0x0103);
    assert!(!cpu.inte);
    assert!(cpu.int_pending);

    // 3. Space Invaders style mid-screen RST 1 (0x0008) and vblank RST 2 (0x0010) with HLT wakeup.
    let mut machine = Machine::new();
    // Main loop at 0x0100: EI; HLT; EI; HLT; JMP 0x0100
    machine.load(0x0100, &[0xFB, 0x76, 0xFB, 0x76, 0xC3, 0x00, 0x01]);
    // RST 1 (0x0008): INR B; RET
    machine.load(0x0008, &[0x04, 0xC9]);
    // RST 2 (0x0010): INR C; RET
    machine.load(0x0010, &[0x0C, 0xC9]);

    let mut cpu = Cpu::new();
    cpu.pc = 0x0100;
    cpu.sp = 0x2400;

    assert_eq!(cpu.step(&mut machine), 4); // EI
    assert_eq!(cpu.step(&mut machine), 7); // HLT
    assert!(cpu.halted);
    assert_eq!(cpu.pc, 0x0102);

    // Mid-screen RST 1 arrives while halted.
    cpu.rst(1);
    assert_eq!(cpu.step(&mut machine), 11); // Wakes from HLT, enters 0x0008
    assert!(!cpu.halted);
    assert_eq!(cpu.pc, 0x0008);
    cpu.step(&mut machine); // INR B
    cpu.step(&mut machine); // RET -> returns to 0x0102
    assert_eq!((cpu.b(), cpu.pc), (1, 0x0102));

    cpu.step(&mut machine); // EI
    cpu.step(&mut machine); // HLT
    assert!(cpu.halted);

    // Vblank RST 2 arrives while halted.
    cpu.rst(2);
    assert_eq!(cpu.step(&mut machine), 11); // Wakes from HLT, enters 0x0010
    cpu.step(&mut machine); // INR C
    cpu.step(&mut machine); // RET -> returns to 0x0104
    assert_eq!((cpu.c(), cpu.pc), (1, 0x0104));
}

#[test]
fn run_matches_step_exactly_with_halted_skip_and_bus_interrupt() {
    for int_at in [10u64, 15, 25, 26, 27, 28, 60, 100] {
        let mut m_step = Machine::new();
        // 0x0000: LXI SP, 0x2000; EI; HLT; MVI A, 0x99; HLT
        m_step.load(0x0000, &[0x31, 0x00, 0x20, 0xFB, 0x76, 0x3E, 0x99, 0x76]);
        // 0x0010 (RST 2): MVI B, 0x42; RET
        m_step.load(0x0010, &[0x06, 0x42, 0xC9]);
        m_step.int_at = Some(int_at);
        m_step.int_opcode = 0xD7; // RST 2

        let mut m_run = m_step.clone();
        let mut cpu_step = Cpu::new();
        let mut cpu_run = Cpu::new();

        while cpu_step.cycles() < 200 {
            cpu_step.step(&mut m_step);
        }
        cpu_run.run(&mut m_run, 200);

        assert_eq!(cpu_run, cpu_step, "CPU mismatch for int_at={int_at}");
        assert_eq!(m_run.mem, m_step.mem, "memory mismatch for int_at={int_at}");
        assert_eq!(m_run.int_acked, m_step.int_acked, "ack mismatch for int_at={int_at}");
        assert_eq!(cpu_run.b(), 0x42);
        assert_eq!(cpu_run.a, 0x99);
    }
}

#[test]
fn reset_clears_pc_and_control_bits_but_preserves_registers() {
    let mut cpu = Cpu::new();
    cpu.a = 0x12;
    cpu.f = ONE | CY | S;
    cpu.bc = 0x3456;
    cpu.de = 0x789A;
    cpu.hl = 0xBCDE;
    cpu.sp = 0xF000;
    cpu.pc = 0x1234;
    cpu.inte = true;
    cpu.ei_delay = true;
    cpu.halted = true;
    cpu.rst(3);

    cpu.reset();
    assert_eq!(cpu.pc, 0x0000);
    assert!(!cpu.inte);
    assert!(!cpu.ei_delay);
    assert!(!cpu.halted);
    assert!(!cpu.int_pending);
    assert_eq!(cpu.a, 0x12);
    assert_eq!(cpu.f, ONE | CY | S);
    assert_eq!(cpu.bc, 0x3456);
    assert_eq!(cpu.de, 0x789A);
    assert_eq!(cpu.hl, 0xBCDE);
    assert_eq!(cpu.sp, 0xF000);
}
