//! Interrupts, reset and jams, cycle by cycle, against the rules of the NESdev Wiki's "CPU
//! interrupts" and "CPU power up state".
//!
//! Cycles are numbered from 1 at power on; the reset sequence is cycles 1 to 7, so the first
//! instruction starts in cycle 8. A line is "low from cycle n" when [`Bus::nmi`] or [`Bus::irq`]
//! says so at the end of cycle n and after.

use forge_6502::flag::{B, C, I, N, U, Z};
use forge_6502::{Bus, Cpu, Variant};

/// Where the program starts.
const START: u16 = 0x8000;
/// The NMI handler.
const NMI: u16 = 0x9000;
/// The IRQ and BRK handler.
const IRQ: u16 = 0xA000;

/// 64 KB of memory, a count of cycles, and the cycles in which each line is low.
struct Machine {
    memory: Vec<u8>,
    cycle: u64,
    /// The cycles in which `/NMI` is low: from the first of a pair up to, not with, the second.
    nmi: Vec<(u64, u64)>,
    /// The same for `/IRQ`.
    irq: Vec<(u64, u64)>,
    reads: Vec<u16>,
}

impl Bus for Machine {
    fn read(&mut self, address: u16) -> u8 {
        self.cycle += 1;
        self.reads.push(address);
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8) {
        self.cycle += 1;
        self.memory[usize::from(address)] = value;
    }

    fn nmi(&mut self) -> bool {
        self.nmi.iter().any(|&(from, to)| (from..to).contains(&self.cycle))
    }

    fn irq(&mut self) -> bool {
        self.irq.iter().any(|&(from, to)| (from..to).contains(&self.cycle))
    }
}

/// A processor after its reset, with `program` at [`START`], NOPs in both handlers, and the
/// lines low in the cycles given.
fn machine(program: &[u8], nmi: &[(u64, u64)], irq: &[(u64, u64)]) -> (Cpu, Machine) {
    let mut memory = vec![0xEA; 0x1_0000];
    memory[usize::from(START)..usize::from(START) + program.len()].copy_from_slice(program);
    for (vector, target) in [(0xFFFA, NMI), (0xFFFC, START), (0xFFFE, IRQ)] {
        memory[vector..vector + 2].copy_from_slice(&target.to_le_bytes());
    }
    let mut machine =
        Machine { memory, cycle: 0, nmi: nmi.to_vec(), irq: irq.to_vec(), reads: Vec::new() };
    let mut cpu = Cpu::new(Variant::Ricoh2A03);
    cpu.step(&mut machine);
    assert_eq!((cpu.pc, machine.cycle), (START, 7));
    (cpu, machine)
}

/// What an interrupt pushed: the return address and P.
fn pushed(cpu: &Cpu, machine: &Machine) -> (u16, u8) {
    let at = |offset: u8| machine.memory[0x100 + usize::from(cpu.s.wrapping_add(offset))];
    (u16::from_le_bytes([at(2), at(3)]), at(1))
}

/// Runs `steps` steps.
fn run(cpu: &mut Cpu, machine: &mut Machine, steps: usize) {
    for _ in 0..steps {
        cpu.step(machine);
    }
}

#[test]
fn an_nmi_edge_before_the_last_cycle_is_taken_after_the_instruction() {
    // NOP is cycles 8 and 9; its poll in cycle 9 sees the line as it was at the end of cycle 8.
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[(8, u64::MAX)], &[]);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, NMI);
    assert_eq!(pushed(&cpu, &machine), (START + 1, U | I));
    assert_eq!(machine.cycle, 16);
}

#[test]
fn an_nmi_edge_in_the_last_cycle_waits_for_the_next_instruction() {
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[(9, u64::MAX)], &[]);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, START + 2);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, NMI);
    assert_eq!(pushed(&cpu, &machine).0, START + 2);
}

#[test]
fn an_nmi_line_held_low_is_taken_once() {
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[(8, u64::MAX)], &[]);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, NMI);
    run(&mut cpu, &mut machine, 10);
    assert_eq!(cpu.pc, NMI + 10);
}

#[test]
fn an_irq_is_taken_only_while_i_is_clear() {
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA, 0xEA], &[], &[(0, u64::MAX)]);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, START + 2);
    cpu.p &= !I;
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine), (START + 3, U));
    assert_ne!(cpu.p & I, 0);
}

#[test]
fn an_irq_seen_at_the_end_of_the_next_to_last_cycle_is_taken_though_it_then_goes_away() {
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[], &[(8, 9)]);
    cpu.p &= !I;
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 1);
}

#[test]
fn an_irq_only_in_the_last_cycle_is_not_taken() {
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA, 0xEA], &[], &[(9, 10)]);
    cpu.p &= !I;
    run(&mut cpu, &mut machine, 3);
    assert_eq!(cpu.pc, START + 3);
}

#[test]
fn an_nmi_takes_seven_cycles_and_reads_pc_twice_without_moving_it() {
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[(8, u64::MAX)], &[]);
    cpu.step(&mut machine);
    machine.reads.clear();
    cpu.step(&mut machine);
    assert_eq!(machine.cycle, 16);
    assert_eq!(machine.reads, [START + 1, START + 1, 0xFFFA, 0xFFFB]);
}

#[test]
fn a_taken_branch_in_its_page_does_not_poll_in_its_last_cycle() {
    // BNE +0 is cycles 8 to 10; it polls in cycle 9 (seeing cycle 8), and not in cycle 10.
    let (mut cpu, mut machine) = machine(&[0xD0, 0x00, 0xEA], &[], &[(9, u64::MAX)]);
    cpu.p &= !(I | Z);
    cpu.step(&mut machine);
    assert_eq!((cpu.pc, machine.cycle), (START + 2, 10));
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, START + 3);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 3);
}

#[test]
fn a_three_cycle_instruction_that_is_not_a_branch_polls_in_its_last_cycle() {
    // LDA $00 is cycles 8 to 10, like the branch above, and takes the same IRQ at once.
    let (mut cpu, mut machine) = machine(&[0xA5, 0x00, 0xEA], &[], &[(9, u64::MAX)]);
    cpu.p &= !I;
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 2);
}

#[test]
fn an_irq_seen_by_the_first_poll_of_a_taken_branch_is_taken_after_it() {
    let (mut cpu, mut machine) = machine(&[0xD0, 0x00, 0xEA], &[], &[(8, 9)]);
    cpu.p &= !(I | Z);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 2);
}

#[test]
fn a_taken_branch_to_another_page_polls_before_it_fixes_pch() {
    // BNE -128 from $8002 goes to $7F82: cycles 8 to 11, with a poll in cycle 11 that sees 10.
    let (mut cpu, mut machine) = machine(&[0xD0, 0x80], &[], &[(10, u64::MAX)]);
    cpu.p &= !(I | Z);
    cpu.step(&mut machine);
    assert_eq!((cpu.pc, machine.cycle), (0x7F82, 11));
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, 0x7F82);
}

#[test]
fn a_taken_branch_to_another_page_does_not_see_an_irq_of_its_last_cycle() {
    let (mut cpu, mut machine) = machine(&[0xD0, 0x80], &[], &[(11, u64::MAX)]);
    cpu.p &= !(I | Z);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, 0x7F83);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
}

#[test]
fn a_branch_that_is_not_taken_polls_in_its_last_cycle() {
    let (mut cpu, mut machine) = machine(&[0xF0, 0x10, 0xEA], &[], &[(8, u64::MAX)]);
    cpu.p &= !(I | Z);
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 2);
}

#[test]
fn an_nmi_in_the_first_four_cycles_of_brk_takes_the_nmi_vector_with_b_pushed() {
    // BRK is cycles 8 to 14; the vector is chosen after cycle 11, the push of PCL.
    for first in 8..=11 {
        let (mut cpu, mut machine) = machine(&[0x00, 0x00], &[(first, u64::MAX)], &[]);
        cpu.step(&mut machine);
        assert_eq!(cpu.pc, NMI, "NMI from cycle {first}");
        assert_eq!(pushed(&cpu, &machine), (START + 2, U | B | I), "NMI from cycle {first}");
        // The NMI was handled: the handler runs on.
        run(&mut cpu, &mut machine, 3);
        assert_eq!(cpu.pc, NMI + 3);
    }
}

#[test]
fn an_nmi_after_the_fourth_cycle_of_brk_follows_the_first_instruction_of_its_handler() {
    let (mut cpu, mut machine) = machine(&[0x00, 0x00], &[(12, u64::MAX)], &[]);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine), (START + 2, U | B | I));
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ + 1);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, NMI);
    assert_eq!(pushed(&cpu, &machine).0, IRQ + 1);
}

#[test]
fn an_nmi_in_the_first_four_cycles_of_an_irq_takes_the_nmi_vector_with_b_clear() {
    // The NOP polls the IRQ in cycle 9; the IRQ's sequence is cycles 10 to 16.
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[(13, u64::MAX)], &[(0, u64::MAX)]);
    cpu.p &= !I;
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, NMI);
    assert_eq!(pushed(&cpu, &machine), (START + 1, U));
}

#[test]
fn the_interrupt_sequence_does_not_poll() {
    // The first NMI is polled in cycle 9 and runs in cycles 10 to 16. The second edge, at the
    // end of cycle 15, would be taken after an instruction; it waits for one of the handler.
    let (mut cpu, mut machine) = machine(&[0xEA, 0xEA], &[(8, 10), (15, u64::MAX)], &[]);
    run(&mut cpu, &mut machine, 2);
    assert_eq!((cpu.pc, machine.cycle), (NMI, 16));
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, NMI + 1);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, NMI);
    assert_eq!(pushed(&cpu, &machine).0, NMI + 1);
}

#[test]
fn cli_lets_an_irq_in_only_after_the_next_instruction() {
    let (mut cpu, mut machine) = machine(&[0x58, 0xEA, 0xEA], &[], &[(0, u64::MAX)]);
    cpu.step(&mut machine);
    assert_eq!(cpu.p & I, 0);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, START + 2);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 2);
}

#[test]
fn sei_lets_in_an_irq_that_its_poll_saw_and_the_handler_finds_i_pushed_set() {
    let (mut cpu, mut machine) = machine(&[0x78, 0xEA], &[], &[(0, u64::MAX)]);
    cpu.p &= !I;
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine), (START + 1, U | I));
}

#[test]
fn plp_that_clears_i_lets_an_irq_in_only_after_the_next_instruction() {
    let (mut cpu, mut machine) = machine(&[0x28, 0xEA, 0xEA], &[], &[(0, u64::MAX)]);
    machine.memory[0x1FE] = 0x00;
    cpu.step(&mut machine);
    assert_eq!(cpu.p, U);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, START + 2);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine).0, START + 2);
}

#[test]
fn plp_that_sets_i_lets_in_an_irq_that_its_poll_saw() {
    let (mut cpu, mut machine) = machine(&[0x28, 0xEA], &[], &[(0, u64::MAX)]);
    cpu.p &= !I;
    machine.memory[0x1FE] = I;
    run(&mut cpu, &mut machine, 2);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine), (START + 1, U | I));
}

#[test]
fn rti_that_clears_i_lets_a_waiting_irq_in_at_once() {
    let (mut cpu, mut machine) = machine(&[0x40], &[], &[(0, u64::MAX)]);
    // P, then PC = $8100.
    machine.memory[0x1FE] = C;
    machine.memory[0x1FF] = 0x00;
    machine.memory[0x100] = 0x81;
    cpu.step(&mut machine);
    assert_eq!((cpu.pc, cpu.p), (0x8100, U | C));
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, IRQ);
    assert_eq!(pushed(&cpu, &machine), (0x8100, U | C));
}

#[test]
fn power_on_runs_the_reset_sequence_with_reads_of_the_stack() {
    let mut machine = Machine {
        memory: vec![0; 0x1_0000],
        cycle: 0,
        nmi: Vec::new(),
        irq: Vec::new(),
        reads: Vec::new(),
    };
    machine.memory[0xFFFC..0xFFFE].copy_from_slice(&[0x34, 0x12]);
    let mut cpu = Cpu::new(Variant::Ricoh2A03);
    assert_eq!((cpu.a, cpu.x, cpu.y, cpu.s, cpu.p), (0, 0, 0, 0, U | I));
    cpu.step(&mut machine);
    assert_eq!(machine.reads, [0x0000, 0x0000, 0x0100, 0x01FF, 0x01FE, 0xFFFC, 0xFFFD]);
    assert_eq!((cpu.pc, cpu.s, cpu.p, cpu.cycles()), (0x1234, 0xFD, U | I, 7));
}

#[test]
fn the_reset_button_lowers_s_by_three_sets_i_and_keeps_the_rest() {
    let (mut cpu, mut machine) = machine(&[0xEA], &[], &[]);
    (cpu.a, cpu.x, cpu.y, cpu.s, cpu.p) = (1, 2, 3, 0x80, U | N | C);
    let stack = machine.memory[0x17E..=0x180].to_vec();
    cpu.reset();
    machine.reads.clear();
    cpu.step(&mut machine);
    assert_eq!(machine.reads.len(), 7);
    assert_eq!((cpu.a, cpu.x, cpu.y, cpu.s, cpu.p, cpu.pc), (1, 2, 3, 0x7D, U | N | I | C, START));
    assert_eq!(machine.memory[0x17E..=0x180], stack);
}

#[test]
fn a_jam_stops_the_processor_until_a_reset() {
    let (mut cpu, mut machine) = machine(&[0x02], &[(0, u64::MAX)], &[(0, u64::MAX)]);
    cpu.p &= !I;
    machine.reads.clear();
    cpu.step(&mut machine);
    assert!(cpu.halted());
    assert_eq!(machine.reads, [START, START + 1, 0xFFFF, 0xFFFE, 0xFFFE]);
    run(&mut cpu, &mut machine, 10);
    assert_eq!((cpu.pc, machine.cycle), (START + 1, 22));
    assert_eq!(machine.reads[5..], [0xFFFF; 10]);
    cpu.reset();
    cpu.step(&mut machine);
    assert!(!cpu.halted());
    assert_eq!(cpu.pc, START);
}
