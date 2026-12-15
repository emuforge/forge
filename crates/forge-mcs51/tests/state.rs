//! Savestates: a loaded Intel MCS-51 CPU continues identically to the saved one.

use forge_mcs51::{Bus, Cpu, Model, ie, psw};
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
    code: Vec<u8>,
    xdata: Vec<u8>,
    port_acc: u8,
}

impl Bus for Machine {
    fn program(&mut self, address: u16, _at: u64) -> u8 {
        self.code[usize::from(address)]
    }

    fn read_external(&mut self, address: u16, _at: u64) -> u8 {
        self.xdata[usize::from(address)]
    }

    fn write_external(&mut self, address: u16, value: u8, _at: u64) {
        self.xdata[usize::from(address)] = value;
    }

    fn read_port(&mut self, port: u8, latch: u8, at: u64) -> u8 {
        latch & (port.wrapping_add(at as u8) ^ self.port_acc | 0x0F)
    }

    fn write_port(&mut self, port: u8, value: u8, _at: u64) {
        self.port_acc = self.port_acc.wrapping_add(value ^ port);
    }

    fn int0(&mut self, at: u64) -> bool {
        (at / 32) % 7 == 3
    }

    fn t0(&mut self, at: u64) -> bool {
        (at & 2) == 0
    }

    fn t2(&mut self, at: u64) -> bool {
        (at & 4) == 0
    }

    fn t2ex(&mut self, at: u64) -> bool {
        (at & 8) == 0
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

fn random_bytes(random: &mut Random, len: usize) -> Vec<u8> {
    (0..len).map(|_| random.next() as u8).collect()
}

fn record_states(random: &mut Random, model: Model, steps: usize) -> Vec<Vec<u8>> {
    let mut machine = Machine {
        code: random_bytes(random, 0x10000),
        xdata: random_bytes(random, 0x10000),
        port_acc: 0,
    };
    let mut cpu = Cpu::new(model);
    cpu.ie = ie::EA | ie::EX0 | ie::ET0 | ie::ET2;
    let mut states = Vec::new();
    for _ in 0..steps {
        states.push(save(&mut cpu));
        cpu.step(&mut machine);
    }
    states
}

#[test]
fn a_loaded_cpu_goes_on_as_the_one_that_was_saved() {
    let mut random = Random(0x5151_8051_8052_0001);

    for model in [Model::I8031, Model::I8051, Model::I8751, Model::I8052] {
        let mut machine = Machine {
            code: random_bytes(&mut random, 0x10000),
            xdata: random_bytes(&mut random, 0x10000),
            port_acc: 0,
        };
        let mut cpu = Cpu::new(model);
        cpu.ie = ie::EA | ie::EX0 | ie::ET0 | ie::ET1 | ie::ES | ie::ET2;
        let mut other = Cpu::new(Model::I8051);
        load(&mut other, record_states(&mut random, model, 20).last().unwrap()).unwrap();

        for step in 0..80 {
            let state = save(&mut cpu);

            let mut fresh = Cpu::new(Model::I8051);
            load(&mut fresh, &state).unwrap();
            load(&mut other, &state).unwrap();
            assert_eq!(fresh, cpu);
            assert_eq!(other, cpu);

            for mut loaded in [fresh, other] {
                let (mut reference, mut machines) = (cpu, [machine.clone(), machine.clone()]);
                let until = reference.cycles() + 40;
                reference.run(&mut machines[0], until);
                loaded.run(&mut machines[1], until);
                assert_eq!(loaded, reference);
                assert!(machines[0] == machines[1]);
            }

            other.pc ^= 0x1234;
            other.step(&mut machine.clone());
            if step % 15 == 5 {
                cpu.receive_serial((step as u8).wrapping_mul(17));
            }
            cpu.step(&mut machine);
        }
    }
}

#[test]
fn a_damaged_state_is_refused_or_runs() {
    let mut random = Random(0x8052_1234_ABCD_EF01);
    let (mut refused, mut ran) = (0usize, 0usize);

    for state in record_states(&mut random, Model::I8052, 4) {
        for length in 0..state.len() {
            assert!(load(&mut Cpu::new(Model::I8051), &state[..length]).is_err(), "len={length}");
        }
        // Mutate header, model, registers, flags, and cycle counter regions.
        for at in (0..40).chain(state.len().saturating_sub(24)..state.len()) {
            for value in [0u8, 1, 2, 3, 4, 0x55, 0xAA, 0xFF] {
                let mut damaged = state.clone();
                damaged[at] = value;
                let mut cpu = Cpu::new(Model::I8051);
                if load(&mut cpu, &damaged).is_err() {
                    refused += 1;
                    continue;
                }
                ran += 1;
                assert_eq!(cpu.psw & psw::P, (cpu.a.count_ones() as u8) & 1);
                let mut machine =
                    Machine { code: vec![value; 0x10000], xdata: vec![0; 0x10000], port_acc: 0 };
                let until = cpu.cycles().saturating_add(40).min(u64::MAX - 1000);
                cpu.run(&mut machine, until);
            }
        }
    }

    assert!(refused > 20 && ran > 20, "{refused} were refused and {ran} ran");
}

/// When this fails, what is in a state changed: bump the section version and keep reading v1.
#[test]
fn the_layout_of_a_state_is_the_one_of_its_version() {
    let mut io = StateIo::probe();
    Cpu::new(Model::I8051).state(&mut io);
    assert_eq!(io.shape_hash(), 5_966_944_413_544_072_218, "{}", io.shape());
}
