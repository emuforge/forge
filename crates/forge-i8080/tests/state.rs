//! Savestates: a loaded Intel 8080 CPU continues identically to the saved one.

use forge_i8080::flag::{MASK, ONE};
use forge_i8080::{Bus, Cpu};
use forge_state::{StateIo, Stateful};

/// Deterministic xorshift PRNG.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 16
    }
}

#[derive(Clone, PartialEq, Eq)]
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

    fn input(&mut self, port: u8, at: u64) -> u8 {
        port ^ (at as u8) ^ self.ports
    }

    fn output(&mut self, port: u8, value: u8, _at: u64) {
        self.ports = self.ports.wrapping_add(value ^ port);
    }

    fn int(&mut self, at: u64) -> bool {
        (at / 64) % 5 == 2
    }

    fn acknowledge(&mut self, at: u64) -> u8 {
        // Supply an RST vector on INTA.
        0xC7 | (((at as u8) & 7) << 3)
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

fn random_memory(random: &mut Random) -> Vec<u8> {
    (0..0x1_0000)
        .map(|_| match random.next() as u8 {
            0x01 => 0xFB, // EI
            0x02 => 0x76, // HLT
            byte => byte,
        })
        .collect()
}

fn record_states(random: &mut Random, steps: usize) -> Vec<Vec<u8>> {
    let mut machine = Machine { memory: random_memory(random), ports: 0 };
    let mut cpu = Cpu::new();
    let mut states = Vec::new();
    for step in 0..steps {
        states.push(save(&mut cpu));
        if step % 9 == 4 {
            cpu.rst((step & 7) as u8);
        }
        cpu.step(&mut machine);
    }
    states
}

#[test]
fn a_loaded_cpu_goes_on_as_the_one_that_was_saved() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let (mut halted, mut pending, mut ei_delayed) = (0usize, 0usize, 0usize);

    for _ in 0..30 {
        let mut machine = Machine { memory: random_memory(&mut random), ports: 0 };
        let mut cpu = Cpu::new();
        let mut other = Cpu::new();
        load(&mut other, record_states(&mut random, 40).last().unwrap()).unwrap();

        for step in 0..250 {
            let state = save(&mut cpu);
            halted += usize::from(cpu.halted);
            pending += usize::from(cpu.int_pending);
            ei_delayed += usize::from(cpu.ei_delay);

            let mut fresh = Cpu::new();
            load(&mut fresh, &state).unwrap();
            load(&mut other, &state).unwrap();
            assert_eq!(fresh, cpu);
            assert_eq!(other, cpu);

            for mut loaded in [fresh, other] {
                let (mut reference, mut machines) = (cpu, [machine.clone(), machine.clone()]);
                let until = reference.cycles() + 60;
                reference.run(&mut machines[0], until);
                loaded.run(&mut machines[1], until);
                assert_eq!(loaded, reference);
                assert!(machines[0] == machines[1]);
            }

            other.pc ^= 0x1234;
            other.step(&mut machine.clone());
            if step % 11 == 0 {
                machine.memory[usize::from(cpu.pc)] = 0xFB; // EI
            } else if step % 13 == 0 {
                machine.memory[usize::from(cpu.pc)] = 0x76; // HLT
            }
            cpu.step(&mut machine);
            if step % 7 == 3 {
                cpu.rst((step & 7) as u8);
            }
        }
    }

    assert!(
        halted > 50 && pending > 50 && ei_delayed > 50,
        "coverage too low: halted={halted} pending={pending} ei_delayed={ei_delayed}"
    );
}

#[test]
fn a_damaged_state_is_refused_or_runs() {
    let mut random = Random(0x0F0F_1234_5555_AAA1);
    let (mut refused, mut ran) = (0usize, 0usize);

    for state in record_states(&mut random, 12) {
        for length in 0..state.len() {
            assert!(load(&mut Cpu::new(), &state[..length]).is_err(), "len={length}");
        }
        for at in 0..state.len() {
            for value in 0..=255u8 {
                let mut damaged = state.clone();
                damaged[at] = value;
                let mut cpu = Cpu::new();
                if load(&mut cpu, &damaged).is_err() {
                    refused += 1;
                    continue;
                }
                ran += 1;
                assert_eq!(cpu.f & !MASK, ONE);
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

/// When this fails, what is in a state changed: bump the section version and keep reading v1.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Cpu::new().state(&mut io);
    assert_eq!(io.shape_hash(), 4_687_483_335_138_285_185, "{}", io.shape());
}
