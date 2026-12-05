//! Savestates: a processor that is loaded goes on as the one that was saved.

use forge_6502::{Bus, Cpu, Variant};
use forge_state::{StateIo, Stateful};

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

/// 64 KB of memory, and interrupt lines that change with the time.
#[derive(Clone, PartialEq)]
struct Machine {
    memory: Vec<u8>,
    cycle: u64,
}

impl Bus for Machine {
    fn read(&mut self, address: u16) -> u8 {
        self.cycle += 1;
        self.memory[usize::from(address)]
    }

    fn write(&mut self, address: u16, value: u8) {
        self.cycle += 1;
        self.memory[usize::from(address)] = value;
    }

    fn nmi(&mut self) -> bool {
        self.cycle / 7 % 11 == 3
    }

    fn irq(&mut self) -> bool {
        self.cycle / 5 % 9 == 2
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

/// Random memory, with fewer JAM opcodes than random, and CLI more common.
fn machine(random: &mut Random) -> Machine {
    let memory = (0..0x1_0000)
        .map(|_| match random.next() as u8 {
            byte if byte & 0x1F == 0x12 || byte & 0x9F == 0x02 => 0x58,
            byte => byte,
        })
        .collect();
    Machine { memory, cycle: 0 }
}

#[test]
fn a_loaded_cpu_goes_on_as_the_one_that_was_saved() {
    let mut random = Random(0x1234_5678_9ABC_DEF1);
    let mut steps = 0;
    for round in 0..40 {
        let variant = if round % 2 == 0 { Variant::Ricoh2A03 } else { Variant::Nmos };
        let mut machine = machine(&mut random);
        let mut cpu = Cpu::new(variant);
        for _ in 0..300 {
            let state = save(&mut cpu);
            let mut loaded = Cpu::new(Variant::default());
            load(&mut loaded, &state).unwrap();
            assert_eq!(loaded, cpu);
            let (mut a, mut b) = (machine.clone(), machine.clone());
            let mut original = cpu.clone();
            for _ in 0..20 {
                original.step(&mut a);
                loaded.step(&mut b);
            }
            assert_eq!(loaded, original);
            assert!(a == b);
            cpu.step(&mut machine);
            steps += 1;
            if cpu.halted() {
                cpu.reset();
            }
        }
    }
    assert_eq!(steps, 12_000);
}

#[test]
fn a_damaged_state_is_refused_or_runs() {
    let mut random = Random(0x0F0F_1234_5555_AAA1);
    let mut machine = machine(&mut random);
    let mut cpu = Cpu::new(Variant::Nmos);
    let (mut refused, mut ran) = (0, 0);
    for _ in 0..12 {
        cpu.step(&mut machine);
        let state = save(&mut cpu);
        for length in 0..state.len() {
            assert!(load(&mut Cpu::new(Variant::Nmos), &state[..length]).is_err(), "{length}");
        }
        for at in 0..state.len() {
            for value in 0..=255 {
                let mut damaged = state.clone();
                damaged[at] = value;
                let mut loaded = Cpu::new(Variant::Nmos);
                if load(&mut loaded, &damaged).is_err() {
                    refused += 1;
                    continue;
                }
                ran += 1;
                if random.next().is_multiple_of(16) {
                    let mut machine = machine.clone();
                    for _ in 0..20 {
                        loaded.step(&mut machine);
                    }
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
    Cpu::new(Variant::default()).state(&mut io);
    assert_eq!(io.shape_hash(), 15776164689811908385, "{}", io.shape());
}
