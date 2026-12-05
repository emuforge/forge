//! Runs SingleStepTests' `nes6502` set (<https://github.com/SingleStepTests/65x02>, MIT, Thomas
//! Harte and others, at 2f6980a2d95757486c7bee24355c360e40e2a224): 256 files of 10,000 cases, one
//! for each opcode, on [`Variant::Ricoh2A03`].
//!
//! It is not in the repository. `CHIP_TESTS` is the folder that has it as `65x02/nes6502/v1`.
//! Without that, these tests say so and pass. Run them in release, as they read 1.1 GB:
//!
//! ```sh
//! CHIP_TESTS=FOLDER cargo test --release -p forge-6502 --test single_step
//! ```
//!
//! With `CHIP_TESTS_LIST` set as well, every case that differs is printed.
//!
//! A case gives the registers and memory before and after one instruction, and every bus cycle
//! in its order: its address, its value and whether it reads or writes. This compares all of
//! them. A JAM opcode's case shows the first 11 cycles of the jammed processor, so a halted
//! processor is stepped until it has run as many.
//!
//! # Where the set is not the 2A03
//!
//! The set was made by an implementation, not measured on a 2A03 (its README). Where hardware
//! evidence differs, that decides, and the case is checked against it instead:
//!
//! - `$AB` (`LXA`): the set has A = X = (A OR $EE) AND the operand. blargg's `instr_test-v5`,
//!   whose checksums come from an NES, passes only with $FF for that constant, so A = X = the
//!   operand ([`hardware`]). Everything else in those cases, the cycles too, is the set's.

use std::path::Path;

use forge_6502::{Bus, Cpu, Variant};
use serde_json::Value;

/// One bus cycle: address, value, and whether it is a write.
type Cycle = (u16, u8, bool);

/// 64 KB of memory that records every cycle.
struct Machine {
    memory: Vec<u8>,
    cycles: Vec<Cycle>,
}

impl Bus for Machine {
    fn read(&mut self, address: u16) -> u8 {
        let value = self.memory[usize::from(address)];
        self.cycles.push((address, value, false));
        value
    }

    fn write(&mut self, address: u16, value: u8) {
        self.memory[usize::from(address)] = value;
        self.cycles.push((address, value, true));
    }
}

/// A bus that reads zeros, for the reset sequence before the cases.
struct Zeros;

impl Bus for Zeros {
    fn read(&mut self, _address: u16) -> u8 {
        0
    }

    fn write(&mut self, _address: u16, _value: u8) {}
}

/// The registers of a state, in the order `a`, `x`, `y`, `s`, `p`, `pc`.
fn registers(state: &Value) -> (u8, u8, u8, u8, u8, u16) {
    let byte = |name: &str| state[name].as_u64().expect("a register") as u8;
    let pc = state["pc"].as_u64().expect("pc") as u16;
    (byte("a"), byte("x"), byte("y"), byte("s"), byte("p"), pc)
}

/// The memory of a state.
fn ram(state: &Value) -> Vec<(u16, u8)> {
    let pair =
        |entry: &Value| (entry[0].as_u64().unwrap() as u16, entry[1].as_u64().unwrap() as u8);
    state["ram"].as_array().expect("ram").iter().map(pair).collect()
}

/// The registers that a case should end with on a 2A03: the set's, except where the module's
/// documentation lists a difference.
fn hardware(
    case: &Value,
    initial: (u8, u8, u8, u8, u8, u16),
    expected: (u8, u8, u8, u8, u8, u16),
) -> (u8, u8, u8, u8, u8, u16) {
    let pc = usize::from(initial.5);
    let memory = |address: usize| {
        ram(&case["initial"]).iter().find(|entry| usize::from(entry.0) == address).map(|e| e.1)
    };
    if memory(pc) != Some(0xAB) {
        return expected;
    }
    // LXA: A = X = the operand, with N and Z from it.
    let operand = memory((pc + 1) & 0xFFFF).expect("LXA's operand");
    let (_, _, y, s, p, pc) = expected;
    let nz = (operand & 0x80) | if operand == 0 { 0x02 } else { 0 };
    (operand, operand, y, s, (p & !0x82) | nz, pc)
}

/// Runs a case on a copy of `booted`, and says what is different.
fn run_case(case: &Value, booted: &Cpu, machine: &mut Machine) -> Result<(), String> {
    let (initial, expected) = (&case["initial"], &case["final"]);
    let initial_ram = ram(initial);
    for &(address, value) in &initial_ram {
        machine.memory[usize::from(address)] = value;
    }
    machine.cycles.clear();
    let mut cpu = booted.clone();
    (cpu.a, cpu.x, cpu.y, cpu.s, cpu.p, cpu.pc) = registers(initial);
    let start = cpu.cycles();
    cpu.step(machine);
    let expected_cycles: Vec<Cycle> = case["cycles"]
        .as_array()
        .expect("cycles")
        .iter()
        .map(|cycle| {
            let address = cycle[0].as_u64().unwrap() as u16;
            let value = cycle[1].as_u64().unwrap() as u8;
            (address, value, cycle[2].as_str() == Some("write"))
        })
        .collect();
    while cpu.halted() && cpu.cycles() - start < expected_cycles.len() as u64 {
        cpu.step(machine);
    }

    let found = (cpu.a, cpu.x, cpu.y, cpu.s, cpu.p, cpu.pc);
    let wanted = hardware(case, registers(initial), registers(expected));
    let expected_ram = ram(expected);
    let mut result = Ok(());
    if found != wanted {
        result = Err(format!("registers (a, x, y, s, p, pc): {found:02x?}, and not {wanted:02x?}"));
    } else if machine.cycles != expected_cycles {
        let at = (0..).find(|&at| machine.cycles.get(at) != expected_cycles.get(at)).unwrap_or(0);
        result = Err(format!(
            "cycle {at} (of {}): {:04x?}, and not {:04x?}",
            expected_cycles.len(),
            machine.cycles.get(at),
            expected_cycles.get(at)
        ));
    } else if cpu.cycles() - start != machine.cycles.len() as u64 {
        result =
            Err(format!("{} cycles counted for {}", cpu.cycles() - start, machine.cycles.len()));
    } else if let Some(&(address, value)) =
        expected_ram.iter().find(|&&(address, value)| machine.memory[usize::from(address)] != value)
    {
        let found = machine.memory[usize::from(address)];
        result = Err(format!("memory at {address:04x}: {found:02x}, and not {value:02x}"));
    }

    // Leave the memory as it was for the next case.
    for &(address, _) in initial_ram.iter().chain(&expected_ram) {
        machine.memory[usize::from(address)] = 0;
    }
    for &(address, _, _) in &machine.cycles {
        machine.memory[usize::from(address)] = 0;
    }
    result
}

/// Runs the files of the opcodes in `opcodes`.
fn run_files(opcodes: std::ops::RangeInclusive<u8>) {
    let Some(folder) = std::env::var_os("CHIP_TESTS") else {
        println!("Not run: CHIP_TESTS is not set. It is the folder with 65x02/nes6502/v1.");
        return;
    };
    let folder = Path::new(&folder).join("65x02/nes6502/v1");
    if !folder.is_dir() {
        println!("Not run: {} is not there.", folder.display());
        return;
    }
    let mut booted = Cpu::new(Variant::Ricoh2A03);
    booted.step(&mut Zeros);
    let mut machine = Machine { memory: vec![0; 0x1_0000], cycles: Vec::new() };
    let (mut files, mut cases, mut failures) = (0, 0, Vec::new());
    let (first, last) = (*opcodes.start(), *opcodes.end());
    for opcode in opcodes {
        let path = folder.join(format!("{opcode:02x}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let file: Value = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let file = file.as_array().expect("a list of cases");
        assert_eq!(file.len(), 10_000, "cases in {}", path.display());
        files += 1;
        cases += file.len();
        let failed: Vec<(&str, String)> = file
            .iter()
            .filter_map(|case| {
                let name = case["name"].as_str().unwrap_or("?");
                run_case(case, &booted, &mut machine).err().map(|error| (name, error))
            })
            .collect();
        if let Some((name, error)) = failed.first() {
            failures.push(format!("{opcode:02x}: {} cases. {name}: {error}", failed.len()));
            if std::env::var_os("CHIP_TESTS_LIST").is_some() {
                for (name, error) in &failed {
                    println!("{name}: {error}");
                }
            }
        }
    }
    println!("{first:02x} to {last:02x}: {files} files, {cases} cases");
    assert!(
        failures.is_empty(),
        "{} files with cases that differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// One test for each group of files, so that they run beside each other.
macro_rules! groups {
    ($($name:ident: $opcodes:expr,)*) => {
        $(
            #[test]
            fn $name() {
                run_files($opcodes);
            }
        )*
    };
}

groups! {
    opcodes_00_to_1f_match_every_case: 0x00..=0x1F,
    opcodes_20_to_3f_match_every_case: 0x20..=0x3F,
    opcodes_40_to_5f_match_every_case: 0x40..=0x5F,
    opcodes_60_to_7f_match_every_case: 0x60..=0x7F,
    opcodes_80_to_9f_match_every_case: 0x80..=0x9F,
    opcodes_a0_to_bf_match_every_case: 0xA0..=0xBF,
    opcodes_c0_to_df_match_every_case: 0xC0..=0xDF,
    opcodes_e0_to_ff_match_every_case: 0xE0..=0xFF,
}
