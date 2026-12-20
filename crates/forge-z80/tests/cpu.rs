//! What needs no downloaded tests: the reset, interrupts in each mode, NMI, `EI`'s delay, `HALT`
//! and how a halted CPU skips time, prefixes, wait states, and the T-state of each access.

use forge_z80::{Bus, Cpu, flag};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Access {
    Fetch(u16, u64),
    Read(u16, u64),
    Write(u16, u8, u64),
    Input(u16, u64),
    Output(u16, u8, u64),
    Acknowledge(u64),
}

/// 64 KB of memory, `/INT` low from `int_from` on (until an acknowledge, when `int_once`), and a
/// log of every access.
#[derive(Clone)]
struct Machine {
    memory: Vec<u8>,
    accesses: Vec<Access>,
    /// When `/INT` is asked for.
    samples: Vec<u64>,
    int_from: u64,
    int_once: bool,
    vector: u8,
    /// The wait states that each I/O write asks for.
    waits: u32,
    /// What [`Bus::next_interrupt`] answers: the true time, or `at` (no skipping).
    exact_next: bool,
    /// An I/O write of `value` moves `/INT` to `value` × 3 T-states after it, as a device that
    /// is told when to interrupt.
    output_sets_int: bool,
    /// The cycles where `/NMI` falls, in order; an I/O write to port $20 adds one `value` × 5
    /// T-states after it.
    nmi_falls: Vec<u64>,
    /// How many of them were reported.
    nmi_reported: usize,
    /// When a fall of `/NMI` is asked for.
    nmi_samples: Vec<u64>,
    /// What [`Bus::next_nmi`] answers: the true time, or `at` (no skipping).
    exact_next_nmi: bool,
}

impl Machine {
    fn new(program: &[u8]) -> Self {
        let mut memory = vec![0; 0x1_0000];
        memory[..program.len()].copy_from_slice(program);
        Self {
            memory,
            accesses: Vec::new(),
            samples: Vec::new(),
            int_from: u64::MAX,
            int_once: true,
            vector: 0xFF,
            waits: 0,
            exact_next: true,
            output_sets_int: false,
            nmi_falls: Vec::new(),
            nmi_reported: 0,
            nmi_samples: Vec::new(),
            exact_next_nmi: true,
        }
    }

    fn load(&mut self, address: u16, bytes: &[u8]) {
        let start = usize::from(address);
        self.memory[start..start + bytes.len()].copy_from_slice(bytes);
    }
}

impl Bus for Machine {
    fn fetch(&mut self, address: u16, at: u64) -> u8 {
        self.accesses.push(Access::Fetch(address, at));
        self.memory[usize::from(address)]
    }

    fn read(&mut self, address: u16, at: u64) -> u8 {
        self.accesses.push(Access::Read(address, at));
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, at: u64) {
        self.accesses.push(Access::Write(address, value, at));
        self.memory[usize::from(address)] = value;
    }

    fn input(&mut self, port: u16, at: u64) -> u8 {
        self.accesses.push(Access::Input(port, at));
        0x5A
    }

    fn output(&mut self, port: u16, value: u8, at: u64) -> u32 {
        self.accesses.push(Access::Output(port, value, at));
        if port & 0xFF == 0x20 {
            let fall = at + 5 * u64::from(value);
            let place = self.nmi_falls.partition_point(|&f| f <= fall);
            self.nmi_falls.insert(place.max(self.nmi_reported), fall);
        }
        if self.output_sets_int {
            self.int_from = at + 3 * u64::from(value);
        }
        self.waits
    }

    fn int(&mut self, at: u64) -> bool {
        self.samples.push(at);
        at >= self.int_from
    }

    fn next_interrupt(&mut self, at: u64) -> u64 {
        if self.exact_next { at.max(self.int_from) } else { at }
    }

    fn acknowledge(&mut self, at: u64) -> u8 {
        self.accesses.push(Access::Acknowledge(at));
        if self.int_once {
            self.int_from = u64::MAX;
        }
        self.vector
    }

    fn nmi(&mut self, at: u64) -> bool {
        self.nmi_samples.push(at);
        let fell = self.nmi_falls.get(self.nmi_reported).is_some_and(|&fall| fall <= at);
        // All falls up to `at` are one latched edge.
        while self.nmi_falls.get(self.nmi_reported).is_some_and(|&fall| fall <= at) {
            self.nmi_reported += 1;
        }
        fell
    }

    fn next_nmi(&mut self, at: u64) -> u64 {
        match self.nmi_falls.get(self.nmi_reported) {
            Some(&fall) if self.exact_next_nmi => at.max(fall),
            Some(_) => at,
            None if self.exact_next_nmi => u64::MAX,
            None => at,
        }
    }
}

fn step(cpu: &mut Cpu, machine: &mut Machine) -> u64 {
    let start = cpu.cycles();
    cpu.step(machine);
    cpu.cycles() - start
}

#[test]
fn power_on_and_reset_give_the_documented_state() {
    let cpu = Cpu::new();
    assert_eq!((cpu.pc, cpu.i, cpu.r, cpu.im, cpu.iff1, cpu.iff2), (0, 0, 0, 0, false, false));
    assert_eq!((cpu.a, cpu.f, cpu.sp), (0xFF, 0xFF, 0xFFFF));
    assert_eq!((cpu.bc, cpu.de, cpu.hl, cpu.ix, cpu.iy), (0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF));
    assert_eq!(cpu.cycles(), 0);
    assert_eq!(Cpu::default(), cpu);

    let mut cpu = Cpu::new();
    // LD BC,$1234; IM 2; LD A,$55; LD I,A; LD R,A; EI; LD SP,$C000; HALT
    let mut machine = Machine::new(&[
        0x01, 0x34, 0x12, 0xED, 0x5E, 0x3E, 0x55, 0xED, 0x47, 0xED, 0x4F, 0xFB, 0x31, 0x00, 0xC0,
        0x76,
    ]);
    cpu.run(&mut machine, 100);
    assert!(cpu.halted && cpu.iff1 && cpu.im == 2);
    let cycles = cpu.cycles();
    cpu.reset();
    assert_eq!((cpu.pc, cpu.i, cpu.r, cpu.im, cpu.iff1, cpu.iff2), (0, 0, 0, 0, false, false));
    assert_eq!((cpu.a, cpu.f, cpu.sp, cpu.halted), (0xFF, 0xFF, 0xFFFF, false));
    assert_eq!(cpu.bc, 0x1234, "the other registers are kept");
    assert_eq!(cpu.cycles(), cycles, "time goes on");
}

#[test]
fn each_access_names_the_t_state_where_the_z80_samples_wait() {
    // LD A,($1234): fetch, two reads of nn, the read of the value. 13 T-states.
    let mut machine = Machine::new(&[0x3A, 0x34, 0x12]);
    let mut cpu = Cpu::new();
    assert_eq!(step(&mut cpu, &mut machine), 13);
    assert_eq!(
        machine.accesses,
        [Access::Fetch(0, 1), Access::Read(1, 5), Access::Read(2, 8), Access::Read(0x1234, 11)]
    );

    // PUSH BC after 4 T-states of NOP: a fetch of 5 T-states, then the high byte, then the low.
    let mut machine = Machine::new(&[0x00, 0xC5]);
    let mut cpu = Cpu::new();
    cpu.sp = 0x8000;
    cpu.bc = 0xABCD;
    cpu.run(&mut machine, 15);
    assert_eq!(cpu.cycles(), 15);
    assert_eq!(
        machine.accesses[1..],
        [Access::Fetch(1, 5), Access::Write(0x7FFF, 0xAB, 10), Access::Write(0x7FFE, 0xCD, 13)]
    );

    // OUT ($BE),A and IN A,($BF): the I/O access is in the automatic wait, the third T-state
    // of its cycle. The port's high byte is A.
    let mut machine = Machine::new(&[0x3E, 0x12, 0xD3, 0xBE, 0xDB, 0xBF]);
    let mut cpu = Cpu::new();
    cpu.run(&mut machine, 29);
    assert_eq!(cpu.cycles(), 29);
    assert_eq!(
        machine.accesses[2..],
        [
            Access::Fetch(2, 8),
            Access::Read(3, 12),
            Access::Output(0x12BE, 0x12, 16),
            Access::Fetch(4, 19),
            Access::Read(5, 23),
            Access::Input(0x12BF, 27),
        ]
    );
    assert_eq!(cpu.a, 0x5A);
}

#[test]
fn wait_states_of_an_output_lengthen_its_cycle_and_move_what_comes_after() {
    // OUT ($7F),A; LD ($8000),A
    let program = [0xD3, 0x7F, 0x32, 0x00, 0x80];
    let mut machine = Machine::new(&program);
    let mut cpu = Cpu::new();
    cpu.run(&mut machine, 24);
    let plain = machine.accesses.clone();
    assert_eq!(cpu.cycles(), 24);

    let mut machine = Machine::new(&program);
    machine.waits = 5;
    let mut cpu = Cpu::new();
    assert_eq!(step(&mut cpu, &mut machine), 11 + 5);
    assert_eq!(step(&mut cpu, &mut machine), 13);
    assert_eq!(machine.accesses[..3], plain[..3], "the output itself is at the same T-state");
    assert_eq!(machine.accesses[2], Access::Output(0xFF7F, 0xFF, 9));
    let moved: Vec<Access> = plain[3..]
        .iter()
        .map(|access| match *access {
            Access::Fetch(address, at) => Access::Fetch(address, at + 5),
            Access::Read(address, at) => Access::Read(address, at + 5),
            Access::Write(address, value, at) => Access::Write(address, value, at + 5),
            other => other,
        })
        .collect();
    assert_eq!(machine.accesses[3..], moved);

    // OTIR repeats with the waits in each of its outputs: 21 + 2 and 16 + 2.
    let mut machine = Machine::new(&[0xED, 0xB3]);
    machine.waits = 2;
    let mut cpu = Cpu::new();
    cpu.bc = 0x0240;
    cpu.hl = 0x9000;
    assert_eq!(step(&mut cpu, &mut machine), 23);
    assert_eq!(step(&mut cpu, &mut machine), 18);
    assert_eq!((cpu.bc, cpu.pc), (0x0040, 2));
}

#[test]
fn int_is_sampled_in_the_last_t_state_of_each_instruction() {
    // NOP (4), LD A,n (7), INC HL (6)
    let mut machine = Machine::new(&[0x00, 0x3E, 0x00, 0x23, 0x00]);
    // A bus that cannot say when `/INT` can next go low, so that `run` samples at every
    // instruction, as `step` does.
    machine.exact_next = false;
    let mut cpu = Cpu::new();
    cpu.iff1 = true;
    cpu.run(&mut machine, 17);
    cpu.step(&mut machine);
    // The first is at 0, as if an instruction had ended there.
    assert_eq!(machine.samples, [0, 3, 10, 16]);
}

#[test]
fn an_interrupt_in_mode_1_calls_0038_in_13_t_states() {
    let mut machine = Machine::new(&[0x00, 0x00]);
    machine.int_from = 0;
    let mut cpu = Cpu::new();
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.im = 1;
    cpu.sp = 0x8000;
    // The first step samples /INT as if an instruction had ended at T-state 0.
    assert_eq!(step(&mut cpu, &mut machine), 13);
    assert_eq!((cpu.pc, cpu.sp, cpu.wz, cpu.r), (0x0038, 0x7FFE, 0x0038, 1));
    assert!(!cpu.iff1 && !cpu.iff2);
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x00, 0x00]);
    assert_eq!(
        machine.accesses,
        [Access::Acknowledge(3), Access::Write(0x7FFF, 0x00, 8), Access::Write(0x7FFE, 0x00, 11)]
    );
}

#[test]
fn an_interrupt_in_mode_2_reads_its_address_at_i_and_the_whole_byte_on_the_bus() {
    let mut machine = Machine::new(&[0x00]);
    machine.load(0x3FFF, &[0x34, 0x12]);
    machine.int_from = 3;
    // An odd byte: Young (7.1) found that its bit 0 is used.
    machine.vector = 0xFF;
    let mut cpu = Cpu::new();
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.im = 2;
    cpu.i = 0x3F;
    cpu.sp = 0x8000;
    assert_eq!(step(&mut cpu, &mut machine), 4);
    assert_eq!(step(&mut cpu, &mut machine), 19);
    assert_eq!((cpu.pc, cpu.wz, cpu.r), (0x1234, 0x1234, 2));
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x01, 0x00]);
    assert_eq!(
        machine.accesses[1..],
        [
            Access::Acknowledge(7),
            Access::Write(0x7FFF, 0x00, 12),
            Access::Write(0x7FFE, 0x01, 15),
            Access::Read(0x3FFF, 18),
            Access::Read(0x4000, 21),
        ]
    );
}

#[test]
fn an_interrupt_in_mode_0_runs_the_rst_on_the_bus_in_13_t_states() {
    let mut machine = Machine::new(&[0x00]);
    machine.int_from = 3;
    machine.vector = 0xD7; // RST $10
    let mut cpu = Cpu::new();
    cpu.iff1 = true;
    cpu.sp = 0x8000;
    cpu.step(&mut machine);
    assert_eq!(step(&mut cpu, &mut machine), 13);
    assert_eq!((cpu.pc, cpu.r), (0x0010, 2));
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x01, 0x00], "PC is not moved by the byte");
}

#[test]
fn an_nmi_calls_0066_in_11_t_states_and_retn_restores_iff1() {
    let mut machine = Machine::new(&[0xFB, 0x00, 0x00]);
    machine.load(0x0066, &[0xED, 0x45]); // RETN
    let mut cpu = Cpu::new();
    cpu.sp = 0x8000;
    cpu.step(&mut machine); // EI
    cpu.nmi();
    // An NMI is taken right after EI (Banks, "NMI during EI Anomaly").
    assert_eq!(step(&mut cpu, &mut machine), 11);
    assert_eq!((cpu.pc, cpu.wz, cpu.r, cpu.iff1, cpu.iff2), (0x0066, 0x0066, 2, false, true));
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x01, 0x00]);
    assert_eq!(machine.accesses[1], Access::Fetch(1, 5), "an opcode fetch whose byte is ignored");
    assert_eq!(step(&mut cpu, &mut machine), 14);
    assert_eq!((cpu.pc, cpu.iff1, cpu.iff2), (1, true, true));
    assert!(machine.samples.is_empty(), "INT was not asked for while IFF1 was clear or after EI");
}

#[test]
fn ei_holds_off_an_interrupt_until_the_next_instruction_has_run() {
    // EI; EI; NOP; NOP
    let mut machine = Machine::new(&[0xFB, 0xFB, 0x00, 0x00]);
    machine.int_from = 0;
    let mut cpu = Cpu::new();
    cpu.im = 1;
    cpu.sp = 0x8000;
    cpu.step(&mut machine);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, 2, "not after either EI");
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, 3, "but after the instruction after the last EI");
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, 0x0038);
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x03, 0x00]);
}

#[test]
fn an_interrupt_after_ld_a_i_clears_the_parity_flag_that_it_set() {
    // LD A,I with IFF2 set gives P/V 1; taken at once, the interrupt clears it.
    let mut machine = Machine::new(&[0xED, 0x57, 0x00]);
    machine.int_from = 0;
    let mut cpu = Cpu::new();
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.ei = true;
    cpu.im = 1;
    cpu.sp = 0x8000;
    cpu.step(&mut machine);
    assert!(cpu.p && cpu.f & flag::PV != 0);
    cpu.step(&mut machine);
    assert_eq!(cpu.pc, 0x0038);
    assert_eq!(cpu.f & flag::PV, 0);

    // Without the interrupt, it stays.
    let mut machine = Machine::new(&[0xED, 0x57, 0x00]);
    let mut cpu = Cpu::new();
    cpu.iff2 = true;
    cpu.run(&mut machine, 13);
    assert!(!cpu.p && cpu.f & flag::PV != 0);
}

#[test]
fn halt_runs_nops_until_an_interrupt_and_returns_after_itself() {
    // EI; HALT
    let mut machine = Machine::new(&[0xFB, 0x76]);
    machine.int_from = 41;
    machine.exact_next = false;
    let mut cpu = Cpu::new();
    cpu.im = 1;
    cpu.sp = 0x8000;
    cpu.step(&mut machine);
    cpu.step(&mut machine);
    assert!(cpu.halted);
    assert_eq!((cpu.pc, cpu.cycles(), cpu.r), (2, 8, 2));
    // NOPs of 4 T-states; INT is sampled in the last T-state of HALT and of each: 7, 11, ...,
    // 39, 43.
    let mut nops = 0;
    while cpu.halted {
        assert_eq!(step(&mut cpu, &mut machine), if machine.int_from == 41 { 4 } else { 13 });
        nops += 1;
    }
    assert_eq!(nops, 10, "nine NOPs, then the interrupt");
    assert_eq!((cpu.pc, cpu.r), (0x0038, 2 + 9 + 1));
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x02, 0x00], "the address after HALT");
    assert_eq!(*machine.samples.last().unwrap(), 43);
    assert_eq!(machine.accesses.len(), 2 + 3, "the NOPs are not shown to the bus");
}

/// Runs a halted CPU to `until` in steps of `chunk`, with or without skipping, and returns it.
fn halted_run(
    int_from: u64,
    iff1: bool,
    exact_next: bool,
    until: u64,
    chunk: u64,
) -> (Cpu, Machine) {
    // HALT; then at $0038: INC A; EI; RET
    let mut machine = Machine::new(&[0x76]);
    machine.load(0x0038, &[0x3C, 0xFB, 0xC9]);
    machine.int_from = int_from;
    machine.int_once = true;
    machine.exact_next = exact_next;
    let mut cpu = Cpu::new();
    cpu.im = 1;
    cpu.sp = 0x8000;
    cpu.iff1 = iff1;
    cpu.iff2 = iff1;
    cpu.r = 0x7E;
    let mut time = 0;
    while time < until {
        time = (time + chunk).min(until);
        cpu.run(&mut machine, time);
    }
    (cpu, machine)
}

#[test]
fn a_halted_cpu_that_skips_to_the_next_interrupt_ends_as_one_that_runs_every_nop() {
    let mut skipped_any = false;
    for int_from in
        [0, 1, 3, 4, 5, 6, 7, 8, 9, 37, 38, 39, 40, 41, 1000, 1001, 1002, 1003, u64::MAX]
    {
        for iff1 in [true, false] {
            for until in [1, 4, 5, 39, 40, 41, 44, 1003, 5000] {
                for chunk in [1, 3, 7, 4096] {
                    let (stepped, stepped_machine) =
                        halted_run(int_from, iff1, false, until, chunk);
                    let (skipped, skipped_machine) = halted_run(int_from, iff1, true, until, chunk);
                    let case =
                        format!("INT from {int_from}, IFF1 {iff1}, until {until} by {chunk}");
                    assert_eq!(skipped, stepped, "{case}");
                    assert_eq!(skipped_machine.accesses, stepped_machine.accesses, "{case}");
                    assert_eq!(skipped_machine.memory, stepped_machine.memory, "{case}");
                    skipped_any |= skipped_machine.samples.len() < stepped_machine.samples.len();
                }
            }
        }
    }
    assert!(skipped_any);
}

/// A program that keeps moving its interrupt with `OUT`, and an IM 1 handler that does too, run
/// by [`Cpu::run`] in chunks of `chunk`, or by [`Cpu::step`] at every instruction.
fn moving_interrupts(chunk: Option<u64>, until: u64, exact_next: bool) -> (Cpu, Machine) {
    // IM 1; EI; then: INC A; OUT ($10),A; NOP; NOP; NOP; JR back to INC A.
    let mut machine =
        Machine::new(&[0xED, 0x56, 0xFB, 0x3C, 0xD3, 0x10, 0x00, 0x00, 0x00, 0x18, 0xF8]);
    // At $0038: INC B; LD A,B; OUT ($11),A; EI; RET
    machine.load(0x0038, &[0x04, 0x78, 0xD3, 0x11, 0xFB, 0xC9]);
    machine.output_sets_int = true;
    machine.exact_next = exact_next;
    let mut cpu = Cpu::new();
    cpu.sp = 0x8000;
    cpu.bc = 0;
    match chunk {
        Some(chunk) => {
            let mut time = 0;
            while time < until {
                time = (time + chunk).min(until);
                cpu.run(&mut machine, time);
            }
        }
        None => {
            while cpu.cycles() < until {
                cpu.step(&mut machine);
            }
        }
    }
    (cpu, machine)
}

#[test]
fn a_running_cpu_that_samples_int_only_when_it_can_be_low_ends_as_one_that_samples_it_always() {
    for until in [1, 50, 333, 5000, 40_000] {
        let (stepped, stepped_machine) = moving_interrupts(None, until, true);
        for chunk in [1, 7, 64, 1000, 1 << 20] {
            for exact_next in [true, false] {
                let (run, run_machine) = moving_interrupts(Some(chunk), until, exact_next);
                let case = format!("until {until} by {chunk}, exact {exact_next}");
                assert_eq!(run, stepped, "{case}");
                assert_eq!(run_machine.accesses, stepped_machine.accesses, "{case}");
                assert_eq!(run_machine.memory, stepped_machine.memory, "{case}");
                // Without an exact answer it asks as often as before.
                if !exact_next {
                    assert_eq!(run_machine.samples, stepped_machine.samples, "{case}");
                }
            }
        }
    }
    let (_, stepped) = moving_interrupts(None, 40_000, true);
    let (cpu, run) = moving_interrupts(Some(1 << 20), 40_000, true);
    assert!(cpu.bc >> 8 >= 10, "{} interrupts were taken", cpu.bc >> 8);
    assert!(
        run.samples.len() * 2 < stepped.samples.len(),
        "{} of {}",
        run.samples.len(),
        stepped.samples.len()
    );
}

/// A board whose lines a device pulled before the run, and which knows of no later change.
struct Pulled {
    ram: Vec<u8>,
    int: bool,
    nmi: bool,
}

impl Bus for Pulled {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.ram[usize::from(address)]
    }
    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.ram[usize::from(address)] = value;
    }
    fn input(&mut self, _port: u16, _at: u64) -> u8 {
        0xFF
    }
    fn output(&mut self, _port: u16, _value: u8, _at: u64) -> u32 {
        0
    }
    fn int(&mut self, _at: u64) -> bool {
        self.int
    }
    fn next_interrupt(&mut self, _at: u64) -> u64 {
        u64::MAX
    }
    fn nmi(&mut self, _at: u64) -> bool {
        std::mem::take(&mut self.nmi)
    }
    fn next_nmi(&mut self, _at: u64) -> u64 {
        u64::MAX
    }
}

#[test]
fn a_halted_cpu_takes_an_interrupt_that_came_before_its_run() {
    for (int, nmi, handler) in [(true, false, 0x38), (false, true, 0x66)] {
        let mut bus = Pulled { ram: vec![0; 0x10000], int: false, nmi: false };
        // LD SP,8000h; IM 1; EI; HALT, and JR to itself in each handler.
        bus.ram[..7].copy_from_slice(&[0x31, 0x00, 0x80, 0xED, 0x56, 0xFB, 0x76]);
        for at in [0x38, 0x66] {
            bus.ram[at..at + 2].copy_from_slice(&[0x18, 0xFE]);
        }
        let mut cpu = Cpu::new();
        cpu.run(&mut bus, 200);
        assert!(cpu.halted);
        (bus.int, bus.nmi) = (int, nmi);
        cpu.run(&mut bus, 400);
        assert_eq!((cpu.halted, cpu.pc), (false, handler));
    }
}

#[test]
fn a_halted_cpu_passes_a_long_wait_in_one_step() {
    // The interrupt starts at 4,000,000,004 and INC A ends at 4,000,000,021.
    let (cpu, machine) = halted_run(4_000_000_001, true, true, 4_000_000_020, 4_000_000_020);
    assert_eq!(cpu.pc, 0x0039, "INC A of the handler ran");
    assert!(machine.samples.len() < 10, "{} samples", machine.samples.len());
    // R counts the NOPs: (4,000,000,001 + 1) / 4 of them, then HALT, the interrupt and INC A.
    let nops = (4_000_000_001u64 - 4).div_ceil(4);
    assert_eq!(u64::from(cpu.r & 0x7F), (0x7E + 1 + nops + 1 + 1) % 128);
}

#[test]
fn a_run_of_dd_and_fd_prefixes_ends_with_the_last_one_and_takes_no_interrupt() {
    // FD DD 00 21 00 10 is NOP NOP NOP LD HL,$1000 (Young, 3.7); DD FD 21 00 10 is LD IY,$1000.
    let mut machine =
        Machine::new(&[0xFD, 0xDD, 0x00, 0x21, 0x00, 0x10, 0xDD, 0xFD, 0x21, 0x00, 0x10]);
    let mut cpu = Cpu::new();
    cpu.run(&mut machine, 22);
    assert_eq!((cpu.hl, cpu.ix, cpu.iy, cpu.pc, cpu.r), (0x1000, 0xFFFF, 0xFFFF, 6, 4));
    cpu.iff1 = true;
    machine.int_from = 0;
    // As after EI, so that the prefixes start without an interrupt.
    cpu.ei = true;
    cpu.step(&mut machine);
    assert_eq!((cpu.pc, cpu.iy), (8, 0xFFFF), "the replaced prefix is a step of its own");
    cpu.step(&mut machine);
    assert_eq!((cpu.pc, cpu.iy, cpu.r), (11, 0x1000, 7), "no interrupt after a prefix");
    assert!(machine.samples.is_empty());

    // Memory full of DD returns from a run.
    let mut machine = Machine::new(&[0xDD; 0x1_0000]);
    let mut cpu = Cpu::new();
    cpu.run(&mut machine, 1000);
    assert_eq!(cpu.cycles(), 1000);
}

#[test]
fn r_counts_7_bits_of_m1_cycles_and_keeps_bit_7() {
    // LD A,$FE; LD R,A; NOP; NOP; CB 00 (RLC B); DD 21 nn; LD A,R
    let mut machine = Machine::new(&[
        0x3E, 0xFE, 0xED, 0x4F, 0x00, 0x00, 0xCB, 0x00, 0xDD, 0x21, 0x00, 0x00, 0xED, 0x5F,
    ]);
    let mut cpu = Cpu::new();
    for _ in 0..7 {
        cpu.step(&mut machine);
    }
    assert_eq!(cpu.a, 0x80 | ((0x7E + 2 + 2 + 2 + 2) & 0x7F));
}

#[test]
fn a_fall_of_nmi_from_the_bus_is_taken_after_the_instruction_in_which_it_is_sampled() {
    // LD A,1 (7 T-states); LD A,2; then at $0066: HALT.
    let mut machine = Machine::new(&[0x3E, 0x01, 0x3E, 0x02]);
    machine.load(0x0066, &[0x76]);
    machine.nmi_falls = vec![5];
    let mut cpu = Cpu::new();
    cpu.sp = 0x8000;
    cpu.iff1 = true;
    cpu.iff2 = true;
    cpu.run(&mut machine, 30);
    // Sampled at 6, the last T-state of LD A,1: so LD A,2 never runs.
    assert_eq!(cpu.a, 0x01);
    assert!(cpu.halted);
    assert_eq!(machine.memory[0x7FFE..0x8000], [0x02, 0x00], "the return address");
    assert!(!cpu.iff1 && cpu.iff2, "IFF1 cleared, IFF2 kept");
}

#[test]
fn a_fall_that_the_bus_reports_is_taken_once() {
    // At $0066: INC B; RETN. The program loops: JR $0000.
    let mut machine = Machine::new(&[0x18, 0xFE]);
    machine.load(0x0066, &[0x04, 0xED, 0x45]);
    machine.nmi_falls = vec![20, 21, 400];
    let mut cpu = Cpu::new();
    cpu.sp = 0x8000;
    cpu.bc = 0;
    cpu.run(&mut machine, 1000);
    assert_eq!(cpu.bc >> 8, 2, "two falls close together are one latched edge");
}

/// A loop that keeps asking for a fall of `/NMI` with `OUT ($20)`, and an NMI handler that asks
/// for the next one, with `/INT` moving too; run by [`Cpu::run`] in chunks, or stepped.
fn moving_nmis(chunk: Option<u64>, until: u64, exact: bool) -> (Cpu, Machine) {
    // IM 1; EI; then: INC A; OUT ($20),A; OUT ($10),A; HALT; JR back to INC A.
    let mut machine =
        Machine::new(&[0xED, 0x56, 0xFB, 0x3C, 0xD3, 0x20, 0xD3, 0x10, 0x76, 0x18, 0xF8]);
    // At $0038: INC C; EI; RET. At $0066: INC B; LD A,B; OUT ($20),A; RETN.
    machine.load(0x0038, &[0x0C, 0xFB, 0xC9]);
    machine.load(0x0066, &[0x04, 0x78, 0xD3, 0x20, 0xED, 0x45]);
    machine.output_sets_int = true;
    machine.exact_next = exact;
    machine.exact_next_nmi = exact;
    let mut cpu = Cpu::new();
    cpu.sp = 0x8000;
    cpu.bc = 0;
    match chunk {
        Some(chunk) => {
            let mut time = 0;
            while time < until {
                time = (time + chunk).min(until);
                cpu.run(&mut machine, time);
            }
        }
        None => {
            while cpu.cycles() < until {
                cpu.step(&mut machine);
            }
        }
    }
    (cpu, machine)
}

#[test]
fn a_cpu_that_asks_for_nmi_only_when_it_can_fall_ends_as_one_that_asks_always() {
    for until in [1, 50, 333, 5000, 40_000] {
        let (stepped, stepped_machine) = moving_nmis(None, until, true);
        for chunk in [1, 7, 64, 1000, 1 << 20] {
            for exact in [true, false] {
                let (run, run_machine) = moving_nmis(Some(chunk), until, exact);
                let case = format!("until {until} by {chunk}, exact {exact}");
                assert_eq!(run, stepped, "{case}");
                assert_eq!(run_machine.accesses, stepped_machine.accesses, "{case}");
                assert_eq!(run_machine.memory, stepped_machine.memory, "{case}");
            }
        }
    }
    let (_, stepped) = moving_nmis(None, 40_000, true);
    let (cpu, run) = moving_nmis(Some(1 << 20), 40_000, true);
    assert!(cpu.bc >> 8 >= 10, "{} NMIs were taken", cpu.bc >> 8);
    assert!(cpu.bc & 0xFF >= 5, "{} interrupts were taken", cpu.bc & 0xFF);
    // The program writes to a port every few instructions, so it asks often either way.
    assert!(
        run.nmi_samples.len() < stepped.nmi_samples.len(),
        "{} of {}",
        run.nmi_samples.len(),
        stepped.nmi_samples.len()
    );
}
