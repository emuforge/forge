//! Savestates: a loaded Signetics 2650 CPU continues identically to the saved one.

use forge_s2650::{Bus, Cpu, psu};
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
    io_state: u8,
    flag: bool,
}

impl Bus for Machine {
    fn read(&mut self, address: u16, _at: u64) -> u8 {
        self.memory[usize::from(address & 0x7FFF)]
    }

    fn write(&mut self, address: u16, value: u8, _at: u64) {
        self.memory[usize::from(address & 0x7FFF)] = value;
    }

    fn read_data(&mut self, at: u64) -> u8 {
        self.io_state ^ (at as u8)
    }

    fn write_data(&mut self, value: u8, _at: u64) {
        self.io_state = self.io_state.wrapping_add(value);
    }

    fn read_ctrl(&mut self, at: u64) -> u8 {
        self.io_state.rotate_left(1) ^ (at as u8)
    }

    fn write_ctrl(&mut self, value: u8, _at: u64) {
        self.io_state ^= value;
    }

    fn read_ext(&mut self, port: u8, at: u64) -> u8 {
        port ^ self.io_state ^ (at as u8)
    }

    fn write_ext(&mut self, port: u8, value: u8, _at: u64) {
        self.io_state = self.io_state.wrapping_add(port ^ value);
    }

    fn sense(&mut self, at: u64) -> bool {
        (at / 7) % 2 == 1
    }

    fn set_flag(&mut self, flag: bool, _at: u64) {
        self.flag = flag;
    }

    fn int(&mut self, at: u64) -> bool {
        (at / 32) % 5 == 2
    }

    fn int_vector(&mut self, at: u64) -> u8 {
        (at as u8) & 0x7F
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
    (0..0x8000)
        .map(|_| match random.next() as u8 {
            0x01 => 0x74, // CPSU
            0x02 => 0x40, // HALT
            byte => byte,
        })
        .collect()
}

fn record_states(random: &mut Random, steps: usize) -> Vec<Vec<u8>> {
    let mut machine = Machine { memory: random_memory(random), io_state: 0, flag: false };
    let mut cpu = Cpu::new();
    let mut states = Vec::new();
    for _ in 0..steps {
        states.push(save(&mut cpu));
        cpu.step(&mut machine);
    }
    states
}

#[test]
fn a_loaded_cpu_goes_on_as_the_one_that_was_saved() {
    let mut random = Random(0x2650_5678_9ABC_DEF1);
    let (mut halted, mut int_enabled, mut bank1) = (0usize, 0usize, 0usize);

    for _ in 0..30 {
        let mut machine = Machine { memory: random_memory(&mut random), io_state: 0, flag: false };
        let mut cpu = Cpu::new();
        let mut other = Cpu::new();
        load(&mut other, record_states(&mut random, 40).last().unwrap()).unwrap();

        for step in 0..250 {
            let state = save(&mut cpu);
            halted += usize::from(cpu.halted);
            int_enabled += usize::from((cpu.psu & psu::II) == 0);
            bank1 += usize::from(cpu.bank1());

            let mut fresh = Cpu::new();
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
            if step % 11 == 0 {
                let pc = usize::from(cpu.pc & 0x7FFF);
                machine.memory[pc] = 0x74; // CPSU
                let next = usize::from((cpu.pc & 0x6000) | ((cpu.pc + 1) & 0x1FFF));
                machine.memory[next] = psu::II;
            } else if step % 13 == 0 {
                machine.memory[usize::from(cpu.pc & 0x7FFF)] = 0x40; // HALT
            }
            cpu.step(&mut machine);
        }
    }

    assert!(
        halted > 50 && int_enabled > 50 && bank1 > 50,
        "coverage too low: halted={halted} int_enabled={int_enabled} bank1={bank1}"
    );
}

#[test]
fn a_damaged_state_is_refused_or_runs() {
    let mut random = Random(0x2650_1234_5555_AAA1);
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
                assert!(cpu.pc <= 0x7FFF);
                assert_eq!(cpu.psu & !psu::WRITABLE_MASK, 0);
                assert!(cpu.ras.iter().all(|&a| a <= 0x7FFF));
                if random.next().is_multiple_of(8) {
                    let mut machine =
                        Machine { memory: vec![value; 0x8000], io_state: 0, flag: false };
                    let until = cpu.cycles().saturating_add(60).min(u64::MAX - 1000);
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
    assert_eq!(io.shape_hash(), 4_968_055_635_847_112_983, "{}", io.shape());
}
