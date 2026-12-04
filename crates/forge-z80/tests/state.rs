//! Savestates: a CPU that is loaded goes on as the one that was saved.

use forge_state::{StateIo, Stateful};
use forge_z80::{Bus, Cpu};

/// Numbers that look random, and are the same each time (xorshift).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 16
    }
}

/// 64 KB of memory, and an `/INT` line that changes with the time.
#[derive(Clone, PartialEq)]
struct Machine {
    memory: Vec<u8>,
    ports: u8,
}

impl Bus for Machine {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.memory[usize::from(address)] = value;
    }

    fn input(&mut self, port: u16, at: u64) -> u8 {
        (port as u8) ^ (at as u8) ^ self.ports
    }

    fn output(&mut self, port: u16, value: u8, at: u64) -> u32 {
        self.ports = self.ports.wrapping_add(value ^ port as u8);
        (at % 3) as u32
    }

    fn int(&mut self, at: u64) -> bool {
        at / 64 % 5 == 2
    }

    fn acknowledge(&mut self, at: u64) -> u8 {
        at as u8
    }
}

fn save(cpu: &mut Cpu) -> Vec<u8> {
    let mut io = StateIo::save();
    cpu.state(&mut io);
    io.into_bytes()
}

fn load(cpu: &mut Cpu, state: &[u8]) -> Result<(), String> {
    let mut io = StateIo::load(state.to_vec());
    cpu.state(&mut io);
    io.failed().map_or(Ok(()), |why| Err(why.to_owned()))
}

/// Random memory, with EI, DD, FD and ED more common than they would be.
fn memory(random: &mut Random) -> Vec<u8> {
    (0..0x1_0000)
        .map(|_| match random.next() as u8 {
            0x01 => 0xFB,
            0x02 => 0xDD,
            0x03 => 0xFD,
            0x04 => 0xED,
            byte => byte,
        })
        .collect()
}

/// A CPU that has run for a while in random memory, with every state on the way.
fn run(random: &mut Random, steps: usize) -> Vec<Vec<u8>> {
    let mut machine = Machine { memory: memory(random), ports: 0 };
    let mut cpu = Cpu::new();
    let mut states = Vec::new();
    for step in 0..steps {
        states.push(save(&mut cpu));
        if step % 7 == 3 {
            cpu.nmi();
        }
        cpu.step(&mut machine);
    }
    states
}

#[test]
fn a_loaded_cpu_goes_on_as_the_one_that_was_saved() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let (mut halted, mut nmi, mut prefixed) = (0, 0, 0);
    for _ in 0..40 {
        let mut machine = Machine { memory: memory(&mut random), ports: 0 };
        let mut cpu = Cpu::new();
        cpu.im = 2;
        // It has the state of another program.
        let mut other = Cpu::new();
        load(&mut other, run(&mut random, 50).last().unwrap()).unwrap();
        for step in 0..300 {
            let state = save(&mut cpu);
            halted += usize::from(cpu.halted);
            nmi += usize::from(cpu.nmi_pending);
            let mut new = Cpu::new();
            load(&mut new, &state).unwrap();
            load(&mut other, &state).unwrap();
            assert!(new == cpu && other == cpu, "{cpu:?}");
            // A run of prefixes shows as a step that left PC after a DD or FD.
            let after_prefix =
                matches!(machine.memory[usize::from(cpu.pc.wrapping_sub(1))], 0xDD | 0xFD);
            prefixed += usize::from(after_prefix);
            for mut loaded in [new, other] {
                let (mut cpu, mut machines) = (cpu, [machine.clone(), machine.clone()]);
                let until = cpu.cycles() + 60;
                cpu.run(&mut machines[0], until);
                loaded.run(&mut machines[1], until);
                assert_eq!(loaded, cpu);
                assert!(machines[0] == machines[1]);
            }
            // It goes on in other memory, and is then loaded again.
            other.pc ^= 0x1234;
            other.step(&mut machine.clone());
            if step % 5 == 0 {
                // A run of prefixes, which leaves one for the next step.
                machine.memory[usize::from(cpu.pc)] = 0xDD;
                machine.memory[usize::from(cpu.pc.wrapping_add(1))] = 0xFD;
            } else if step % 13 == 0 {
                machine.memory[usize::from(cpu.pc)] = 0x76;
            }
            cpu.step(&mut machine);
            if step % 11 == 5 {
                cpu.nmi();
            }
        }
    }
    assert!(halted > 100 && nmi > 100 && prefixed > 100, "{halted} {nmi} {prefixed}");
}

#[test]
fn a_damaged_state_is_refused_or_runs() {
    let mut random = Random(0x0F0F_1234_5555_AAA1);
    let (mut refused, mut ran) = (0, 0);
    for state in run(&mut random, 12) {
        for length in 0..state.len() {
            assert!(load(&mut Cpu::new(), &state[..length]).is_err(), "{length}");
        }
        for at in 0..state.len() {
            for value in 0..=255 {
                let mut damaged = state.clone();
                damaged[at] = value;
                let mut cpu = Cpu::new();
                if load(&mut cpu, &damaged).is_err() {
                    refused += 1;
                    continue;
                }
                ran += 1;
                assert!(cpu.im <= 2);
                if random.next().is_multiple_of(8) {
                    let mut machine = Machine { memory: vec![value; 0x1_0000], ports: 0 };
                    let until = cpu.cycles().saturating_add(100).min(u64::MAX - 1000);
                    cpu.run(&mut machine, until);
                }
            }
        }
    }
    assert!(refused > 1000 && ran > 1000, "{refused} were refused and {ran} ran");
}

/// When this fails, what is in a state changed: give its section a new version, and still read
/// the one before.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Cpu::new().state(&mut io);
    assert_eq!(io.shape_hash(), 14579724717696602825, "{}", io.shape());
}
