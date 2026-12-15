//! Savestates: a loaded M6805 MCU continues identically to the saved one.

use forge_m6805::{Bus, Cpu, Model, cc, tcr};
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
    mem: Vec<u8>,
    port_state: u8,
}

impl Bus for Machine {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.mem[usize::from(address & 0x0FFF)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.mem[usize::from(address & 0x0FFF)] = value;
    }

    fn read_port(&mut self, port: u8, at: u64) -> u8 {
        port ^ (at as u8) ^ self.port_state
    }

    fn write_port(&mut self, port: u8, value: u8, ddr: u8, _at: u64) {
        self.port_state = self.port_state.wrapping_add(value ^ ddr ^ port);
    }

    fn irq(&mut self, at: u64) -> bool {
        (at / 48) % 5 == 2
    }

    fn timer_pin(&mut self, at: u64) -> bool {
        (at / 16).is_multiple_of(2)
    }

    fn timer_edges(&mut self, from: u64, to: u64) -> u32 {
        ((to - from) / 4) as u32
    }

    fn read_adc(&mut self, channel: u8, at: u64) -> u8 {
        channel.wrapping_mul(17) ^ (at as u8)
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
    (0..0x1000)
        .map(|_| match random.next() as u8 {
            0x01 => 0x9A, // CLI
            0x02 => 0x83, // SWI
            byte => byte,
        })
        .collect()
}

fn record_states(random: &mut Random, model: Model, steps: usize) -> Vec<Vec<u8>> {
    let mut machine = Machine { mem: random_memory(random), port_state: 0 };
    let mut cpu = Cpu::new(model);
    cpu.reset(&mut machine);
    let mut states = Vec::new();
    for step in 0..steps {
        states.push(save(&mut cpu));
        if step % 9 == 4 {
            cpu.trigger_irq();
        }
        if step % 11 == 5 {
            cpu.trigger_int2();
        }
        cpu.step(&mut machine);
    }
    states
}

#[test]
fn a_loaded_cpu_goes_on_as_the_one_that_was_saved() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let models = [Model::Mc6805P2, Model::Mc68705P3, Model::Mc68705R3, Model::Mc68705U3];

    for &model in &models {
        for _ in 0..8 {
            let mut machine = Machine { mem: random_memory(&mut random), port_state: 0 };
            let mut cpu = Cpu::new(model);
            cpu.reset(&mut machine);
            let mut other = Cpu::new(Model::Mc68705P3);
            load(&mut other, record_states(&mut random, model, 20).last().unwrap()).unwrap();

            for step in 0..80 {
                let state = save(&mut cpu);

                let mut fresh = Cpu::new(Model::Mc6805P2);
                load(&mut fresh, &state).unwrap();
                load(&mut other, &state).unwrap();
                assert_eq!(fresh, cpu);
                assert_eq!(other, cpu);

                for mut loaded in [fresh, other.clone()] {
                    let (mut reference, mut machines) =
                        (cpu.clone(), [machine.clone(), machine.clone()]);
                    let until = reference.cycles() + 60;
                    reference.run(&mut machines[0], until);
                    loaded.run(&mut machines[1], until);
                    assert_eq!(loaded, reference);
                    assert!(machines[0] == machines[1]);
                }

                other.pc ^= 0x0055;
                other.step(&mut machine.clone());
                if step % 7 == 3 {
                    cpu.trigger_irq();
                }
                if step % 13 == 4 {
                    cpu.pulse_timer(3);
                }
                cpu.step(&mut machine);
            }
        }
    }
}

#[test]
fn a_damaged_state_is_refused_or_runs() {
    let mut random = Random(0x0F0F_1234_5555_AAA1);
    let (mut refused, mut ran) = (0usize, 0usize);

    for state in record_states(&mut random, Model::Mc68705P3, 6) {
        for length in 0..state.len() {
            assert!(
                load(&mut Cpu::new(Model::Mc68705P3), &state[..length]).is_err(),
                "len={length}"
            );
        }
        for at in 0..state.len() {
            for value in (0..=255u8).step_by(5) {
                let mut damaged = state.clone();
                damaged[at] = value;
                let mut cpu = Cpu::new(Model::Mc68705P3);
                if load(&mut cpu, &damaged).is_err() {
                    refused += 1;
                    continue;
                }
                ran += 1;
                assert_eq!(cpu.cc & cc::FIXED, cc::FIXED);
                assert_eq!(cpu.pc & !cpu.model().addr_mask(), 0);
                assert_eq!(cpu.sp, cpu.model().normalize_sp(cpu.sp));
                assert_eq!(cpu.tcr & tcr::PSC, 0);
                assert!(cpu.prescaler <= 0x7F);
                if random.next().is_multiple_of(8) {
                    let mut machine = Machine { mem: vec![value; 0x1000], port_state: 0 };
                    let until = cpu.cycles().saturating_add(100).min(u64::MAX - 1000);
                    cpu.run(&mut machine, until);
                }
            }
        }
    }

    assert!(refused > 200 && ran > 200, "{refused} were refused and {ran} ran");
}

/// When this fails, what is in a state changed: bump the section version and keep reading v1.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Cpu::new(Model::Mc68705P3).state(&mut io);
    assert_eq!(io.shape_hash(), 10_972_928_745_048_490_535, "{}", io.shape());
}
